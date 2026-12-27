use std::sync::atomic::Ordering;

use chrono::Utc;
use tokio::sync::watch;

use super::last::{find, hash, sid};
use super::{link, state};
use crate::cfg::{cfg, sort};
use crate::diag::lvl;
use crate::eng;
use crate::ipc::{resp, stat};
use crate::net::probe;
use crate::sub::{cache as sub_cache, pick};

#[cfg(target_os = "linux")]
use crate::net::guard;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

impl state {
    pub(super) fn new_conn(&self) -> watch::Receiver<()> {
        self.cancel.send_replace(());
        self.cancel.subscribe()
    }

    pub(in crate::dmn) async fn net(&self, ready: bool) {
        let want = self.want.lock().await;
        let Some(mode) = want.clone() else {
            return;
        };
        let mut cancel = self.new_conn();
        drop(want);
        if ready {
            let _ = self.conn(cancel, &mode, None, false, true).await;
        } else {
            tokio::select! {
                biased;
                _ = cancel.changed() => {}
                mut link = self.link.lock() => {
                    if let Err(err) = link.stop(self.guarded).await {
                        self.log(lvl::warn, &err).await;
                    }
                    #[cfg(target_os = "linux")]
                    {
                        link.retry = None;
                    }
                    self.set_status(stat::default(), None).await;
                    self.log(lvl::info, "waiting for the network").await;
                }
            }
        }
    }

    pub(super) async fn conn(
        &self,
        mut cancel: watch::Receiver<()>,
        mode: &str,
        arg: Option<&str>,
        best: bool,
        auto: bool,
    ) -> Result<resp, String> {
        if self.closed.load(Ordering::Relaxed) {
            return Err("daemon is stopping".to_owned());
        }
        let mut link = tokio::select! {
            biased;
            _ = cancel.changed() => return Err("connection cancelled".to_owned()),
            link = self.link.lock() => link,
        };
        #[cfg(target_os = "linux")]
        {
            link.retry = None;
        }
        let mut cancelled = false;
        let res = tokio::select! {
            biased;
            _ = cancel.changed() => {
                cancelled = true;
                Err("connection cancelled".to_owned())
            }
            res = self.connect(&mut link, mode, arg, best, auto) => res,
        };
        if let Err(msg) = &res {
            if cancelled || !self.status.lock().await.0.connected {
                if let Err(err) = link.stop(self.guarded).await {
                    self.log(lvl::warn, &err).await;
                }
                #[cfg(target_os = "linux")]
                if self.guarded && !cancelled {
                    link.retry = Some(Instant::now() + Duration::from_secs(5));
                }
                let error = if cancelled {
                    String::new()
                } else {
                    msg.clone()
                };
                self.set_status(
                    stat {
                        error,
                        ..stat::default()
                    },
                    None,
                )
                .await;
            }
            self.log(lvl::warn, msg).await;
        }
        res
    }

    async fn connect(
        &self,
        link: &mut link,
        mode: &str,
        arg: Option<&str>,
        best: bool,
        auto: bool,
    ) -> Result<resp, String> {
        let cfg = cfg::load(&self.dirs.cfg).map_err(|err| err.to_string())?;
        if cfg.guard(self.dirs.sys) != self.guarded {
            return Err("restart the service to apply the kill_switch setting".to_owned());
        }
        self.logs.lock().await.cfg(cfg.logs.clone());
        let order = if best || auto { sort::ping } else { cfg.sort };
        let last = self.last();
        if auto || self.guarded || self.status.lock().await.0.mode == "tun" {
            self.set_status(stat::default(), None).await;
            link.stop(self.guarded).await?;
        }
        let mut tried = None;
        if auto
            && (self.guarded || !cfg.auto_fast)
            && let Some(id) = &last
        {
            let subs = self.snap()?;
            if let Some(row) = find(&subs, id)
                && (self.guarded || probe::last(row.srv, &cfg.ping_proto).await)
            {
                match self.one(link, &cfg, mode, &subs[row.si], row).await {
                    Ok(resp) => return Ok(resp),
                    Err(err) => {
                        self.log(lvl::warn, &format!("server {{{}}}: {err}", row.num))
                            .await
                    }
                }
                tried = Some(id);
            }
        }
        let subs = {
            let _wr = self.wr.lock().await;
            let mut subs = self.snap()?;
            let idxs: Vec<_> = if best {
                let idx = match arg {
                    Some(arg) => pick::find_sub(&subs, arg).map_err(|err| err.to_string())?,
                    None => subs
                        .iter()
                        .position(|sub| last.as_ref().is_some_and(|id| id.sub == hash(&sub.url)))
                        .unwrap_or(0),
                };
                (idx < subs.len()).then_some(idx).into_iter().collect()
            } else {
                (0..subs.len()).collect()
            };
            let ranked = best || (arg.is_none() && order == sort::ping);
            if !self.guarded && (ranked || subs.iter().all(|sub| sub.srvs.is_empty())) {
                self.refresh(&cfg, &mut subs, &idxs).await;
                if ranked {
                    probe::run(&mut subs, &idxs, &cfg.ping_proto).await;
                }
                if let Err(err) = sub_cache::save(&self.dirs.cache, &subs) {
                    self.log(lvl::warn, &err.to_string()).await;
                }
            }
            (subs, idxs)
        };
        let (subs, idxs) = subs;
        let rows = if let Some(arg) = arg.filter(|_| !best) {
            vec![pick::find_srv(&subs, arg).map_err(|err| err.to_string())?]
        } else {
            pick::tries(&subs, order)
                .into_iter()
                .filter(|row| !best || idxs.contains(&row.si))
                .collect()
        };
        let mut err = if self.guarded && subs.iter().all(|sub| sub.srvs.is_empty()) {
            "no cached VPN servers; add a subscription before enabling the service".to_owned()
        } else {
            "no working server".to_owned()
        };
        for row in rows {
            let sub = &subs[row.si];
            if tried.is_some_and(|id| sid::new(sub, row.srv) == *id) {
                continue;
            }
            match self.one(link, &cfg, mode, sub, row).await {
                Ok(resp) => return Ok(resp),
                Err(msg) => {
                    err = msg;
                    self.log(lvl::warn, &format!("server {{{}}}: {err}", row.num))
                        .await;
                }
            }
        }
        Err(err)
    }

    async fn one(
        &self,
        link: &mut link,
        cfg: &cfg,
        mode: &str,
        sub: &sub_cache::sub,
        row: pick::row<'_>,
    ) -> Result<resp, String> {
        if self.guarded {
            link.stop(self.guarded).await?;
        }
        let spec = {
            let _wr = if self.guarded {
                Some(self.wr.lock().await)
            } else {
                None
            };
            eng::spec::new(
                &self.dirs,
                cfg,
                &row.srv.raw,
                mode == "tun",
                &self.logs,
                self.guarded,
                #[cfg(target_os = "linux")]
                link.attempt,
            )
            .await?
        };
        self.set_status(stat::default(), None).await;
        if !self.guarded {
            link.stop(false).await?;
        }
        if let Err(msg) = link.sess.start(&spec, &self.logs).await {
            if let Err(err) = link.stop(self.guarded).await {
                self.log(lvl::warn, &err).await;
            }
            return Err(msg);
        }
        #[cfg(target_os = "linux")]
        if self.guarded {
            let idx = if mode == "tun" {
                let idx = guard::tun_idx().ok_or("kill switch: TUN interface did not start")?;
                guard::open(idx, spec.direct).map_err(|err| err.to_string())?;
                Some(idx)
            } else {
                None
            };
            link.health = Some(super::health {
                socks: spec.socks,
                idx,
                direct: spec.direct,
                fail: 0,
                next: Instant::now(),
            });
        }
        let id = sid::new(sub, row.srv);
        let st = stat {
            connected: true,
            kill_switch: self.guarded,
            mode: mode.to_owned(),
            server: row.num,
            name: row.srv.name.clone(),
            protocol: row.srv.label(),
            sub: sub.name.clone(),
            since: Utc::now().timestamp(),
            socks: format!("127.0.0.1:{}", spec.socks),
            http: spec
                .http
                .map(|port| format!("127.0.0.1:{port}"))
                .unwrap_or_default(),
            ..stat::default()
        };
        link.metrics = spec
            .metrics
            .and_then(|port| eng::meter::new(port, !row.srv.is_json()));
        if let Err(err) = self.save_last(&id).await {
            self.log(lvl::warn, &format!("cannot save last server: {err}"))
                .await;
        }
        self.set_status(st.clone(), Some(id)).await;
        self.log(
            lvl::info,
            &format!("connected: {mode}, server {{{}}}", row.num),
        )
        .await;
        Ok(resp::stat { st: Box::new(st) })
    }

    pub(in crate::dmn) async fn tick(&self) {
        let Ok(mut link) = self.link.try_lock() else {
            return;
        };
        let check = link.sess.check();
        #[cfg(target_os = "linux")]
        let check = if self.guarded && check.is_ok() {
            guard_check(link.health.as_mut()).await
        } else {
            check
        };
        if let Err(error) = check {
            if let Err(err) = link.stop(self.guarded).await {
                self.log(lvl::warn, &err).await;
            }
            #[cfg(target_os = "linux")]
            if self.guarded {
                link.retry = Some(Instant::now() + Duration::from_secs(1));
            }
            self.log(lvl::warn, &error).await;
            self.set_status(
                stat {
                    error,
                    ..stat::default()
                },
                None,
            )
            .await;
        }
        if let Some(metrics) = &mut link.metrics {
            metrics.poll().await;
            metrics.apply(&mut self.status.lock().await.0);
        }
        #[cfg(target_os = "linux")]
        if link.retry.is_some_and(|at| Instant::now() >= at) {
            link.retry = None;
            link.attempt = link.attempt.wrapping_add(1);
            drop(link);
            self.net(true).await;
        }
    }
}

#[cfg(target_os = "linux")]
async fn guard_check(health: Option<&mut super::health>) -> Result<(), String> {
    if !guard::armed().map_err(|err| err.to_string())? {
        return Err("VPN firewall rules are missing".to_owned());
    }
    let Some(health) = health else { return Ok(()) };
    if health.idx.is_some_and(|idx| guard::tun_idx() != Some(idx)) {
        return Err("TUN interface disappeared".to_owned());
    }
    let now = Instant::now();
    if now < health.next {
        return Ok(());
    }
    health.next = now
        + Duration::from_secs(if health.direct || health.fail > 0 {
            1
        } else {
            5
        });
    if eng::vpn_ok(health.socks).await {
        health.fail = 0;
        if health.direct {
            guard::renew().map_err(|err| err.to_string())?;
        }
    } else {
        if health.direct && health.fail == 0 {
            guard::revoke().map_err(|err| err.to_string())?;
        }
        health.fail += 1;
        if health.fail == 3 {
            return Err("VPN health check failed".to_owned());
        }
        health.next = now + Duration::from_secs(1);
    }
    Ok(())
}
