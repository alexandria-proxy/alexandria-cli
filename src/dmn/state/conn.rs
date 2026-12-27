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
            #[cfg(target_os = "linux")]
            if self.guarded && ready {
                drop(want);
                self.base().await;
            }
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
                    if let Err(err) = link.pause(self.guarded).await {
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
                if let Err(err) = link.pause(self.guarded).await {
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
            link.pause(self.guarded).await?;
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
                Some(link.attempt),
            )
            .await?
        };
        self.set_status(stat::default(), None).await;
        #[cfg(target_os = "linux")]
        if self.guarded {
            self.start_guarded(link, &spec, mode).await?;
            if !eng::vpn_start(spec.probe.expect("VPN health port")).await {
                link.off()?;
                return Err("connection check failed".to_owned());
            }
        }
        if !self.guarded {
            link.stop(false).await?;
            if let Err(msg) = link.sess.start(&spec, &self.logs).await {
                let _ = link.stop(false).await;
                return Err(msg);
            }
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
        #[cfg(target_os = "linux")]
        if let Some(socks) = spec.probe {
            link.health = Some(super::health {
                socks,
                st: st.clone(),
                id: id.clone(),
                next: Instant::now() + Duration::from_secs(5),
            });
        }
        if let Err(err) = self.save_last(&id, mode).await {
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

    #[cfg(target_os = "linux")]
    async fn start_guarded(
        &self,
        link: &mut link,
        spec: &eng::spec,
        mode: &str,
    ) -> Result<(), String> {
        link.stop(true).await?;
        if mode == "tun" && guard::tun_idx().is_some() {
            return Err("kill switch: TUN interface is already in use".to_owned());
        }
        guard::allow(&spec.eps, &[]).map_err(|err| err.to_string())?;
        let res = async {
            link.sess.start(spec, &self.logs).await?;
            if mode == "tun" {
                let idx = guard::tun_idx().ok_or("kill switch: TUN interface did not start")?;
                guard::open(idx).map_err(|err| err.to_string())?;
                link.idx = Some(idx);
            }
            Ok(())
        }
        .await;
        if res.is_err() {
            if let Err(err) = link.stop(true).await {
                self.log(lvl::warn, &err).await;
            }
        } else {
            link.up = true;
            link.direct = spec.direct;
        }
        res
    }

    #[cfg(target_os = "linux")]
    pub(in crate::dmn) async fn base(&self) {
        let mut link = self.link.lock().await;
        if !link.up
            && !self.closed.load(Ordering::Relaxed)
            && let Err(err) = self.start_base(&mut link).await
        {
            self.log(lvl::warn, &err).await;
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) async fn start_base(&self, link: &mut link) -> Result<(), String> {
        let cfg = cfg::load(&self.dirs.cfg).map_err(|err| err.to_string())?;
        let mode = self.last_mode().unwrap_or_else(|| cfg.mode.clone());
        let subs = self.snap()?;
        let last = self.last();
        let first = last.as_ref().and_then(|id| find(&subs, id));
        let rows = first
            .into_iter()
            .chain(pick::all(&subs).filter(|row| first.is_none_or(|first| first.num != row.num)));
        for raw in rows.map(|row| row.srv.raw.as_str()).chain(std::iter::once(
            "vless://00000000-0000-4000-8000-000000000000@192.0.2.1:443",
        )) {
            match eng::spec::new(&self.dirs, &cfg, raw, mode == "tun", &self.logs, true, None).await
            {
                Ok(spec) if spec.direct => return self.start_guarded(link, &spec, &mode).await,
                Ok(_) => return Ok(()),
                Err(err) => self.log(lvl::warn, &err).await,
            }
        }
        Err("kill switch: failed to load direct routes".to_owned())
    }

    pub(in crate::dmn) async fn tick(&self) {
        let Ok(mut link) = self.link.try_lock() else {
            return;
        };
        let check = link.sess.check();
        #[cfg(target_os = "linux")]
        let check = if self.guarded && check.is_ok() {
            guard_check(link.idx, self.fw_dirty.swap(false, Ordering::Relaxed))
        } else {
            check
        };
        if let Err(error) = check {
            if let Err(err) = link.stop(self.guarded).await {
                self.log(lvl::warn, &err).await;
            }
            #[cfg(target_os = "linux")]
            if self.guarded {
                if let Err(err) = self.start_base(&mut link).await {
                    self.log(lvl::warn, &err).await;
                }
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
        #[cfg(target_os = "linux")]
        if let Some(health) = link.health.as_mut()
            && Instant::now() >= health.next
        {
            let ok = eng::vpn_ok(health.socks).await;
            health.next = Instant::now() + Duration::from_secs(if ok { 5 } else { 1 });
            let was = self.status.lock().await.0.connected;
            if ok && !was {
                health.st.since = Utc::now().timestamp();
                self.set_status(health.st.clone(), Some(health.id.clone()))
                    .await;
                self.log(lvl::info, "VPN connection restored").await;
            } else if !ok && was {
                let error = "VPN health check failed";
                self.set_status(
                    stat {
                        error: error.to_owned(),
                        ..stat::default()
                    },
                    None,
                )
                .await;
                self.log(lvl::warn, error).await;
            }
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
fn guard_check(idx: Option<u32>, dirty: bool) -> Result<(), String> {
    if dirty && !guard::armed().map_err(|err| err.to_string())? {
        guard::boot(true).map_err(|err| err.to_string())?;
        let (uid, _) = eng::nobody().ok_or("cannot find the nobody account for Xray")?;
        guard::live(uid).map_err(|err| err.to_string())?;
        return Err("VPN firewall rules were removed".to_owned());
    }
    if idx.is_some_and(|idx| guard::tun_idx() != Some(idx)) {
        return Err("TUN interface disappeared".to_owned());
    }
    Ok(())
}
