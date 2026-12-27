use std::collections::HashSet;
use std::fs;

use reqwest::header::HeaderMap;
use tokio::task::JoinSet;

use super::last::hash;
use super::state;
use crate::cfg::cfg;
use crate::diag::lvl;
use crate::ipc::resp;
use crate::net::probe;
use crate::sub::{self, cache as sub_cache, pick};

impl state {
    pub(super) fn snap(&self) -> Result<Vec<sub_cache::sub>, String> {
        sub_cache::snap(&self.dirs.cfg, &self.dirs.cache).map_err(|err| err.to_string())
    }

    pub(super) async fn refresh(&self, cfg: &cfg, subs: &mut [sub_cache::sub], idxs: &[usize]) {
        let mut idxs = idxs.iter();
        let mut jobs = JoinSet::new();
        loop {
            while jobs.len() < 8 {
                let Some(&idx) = idxs.next() else {
                    break;
                };
                let cfg = cfg.clone();
                let url = subs[idx].url.clone();
                jobs.spawn(async move { (idx, sub::fetch(&cfg, &url, &HeaderMap::new()).await) });
            }
            match jobs.join_next().await {
                Some(Ok((idx, Ok(mut new)))) => {
                    sub::merge(&subs[idx], &mut new);
                    subs[idx] = new;
                }
                Some(Ok((idx, Err(err)))) => {
                    self.log(lvl::warn, &format!("subscription {{{}}}: {err}", idx + 1))
                        .await
                }
                Some(Err(_)) => {}
                None => break,
            }
        }
    }

    pub(super) async fn probe(&self, args: &[String]) -> Result<resp, String> {
        let _wr = self.wr.lock().await;
        self.net_needed().await?;
        let cfg = cfg::load(&self.dirs.cfg).map_err(|err| err.to_string())?;
        let mut subs = self.snap()?;
        let mut idxs = Vec::new();
        let mut errs = Vec::new();
        if args.is_empty() {
            idxs.extend(0..subs.len());
        } else {
            let mut seen = HashSet::new();
            for arg in args {
                match pick::find_sub(&subs, arg) {
                    Ok(idx) if seen.insert(idx) => idxs.push(idx),
                    Ok(_) => {}
                    Err(err) => errs.push(format!("subscription: {err}")),
                }
            }
        }
        if !idxs.is_empty() {
            probe::run(&mut subs, &idxs, &cfg.ping_proto).await;
            sub_cache::save(&self.dirs.cache, &subs).map_err(|err| err.to_string())?;
        }
        let cur = self.cur(&subs).await;
        Ok(resp::probe {
            subs,
            idxs,
            errs,
            cur,
        })
    }

    pub(super) async fn up(&self, url: &str, add: bool) -> Result<resp, String> {
        let url = url.trim();
        if url.chars().any(char::is_control) {
            return Err("invalid subscription URL".to_owned());
        }
        let _wr = self.wr.lock().await;
        self.net_needed().await?;
        let cfg = cfg::load(&self.dirs.cfg).map_err(|err| err.to_string())?;
        let mut subs = self.snap()?;
        let idx = subs.iter().position(|sub| sub.url == url);
        if idx.is_none() && !add {
            return Err("subscription not found".to_owned());
        }
        let mut new = sub::fetch(&cfg, url, &HeaderMap::new()).await?;
        let out = resp::sub {
            name: new.name.clone(),
            nsrv: new.srvs.len(),
        };
        if let Some(idx) = idx {
            sub::merge(&subs[idx], &mut new);
            subs[idx] = new;
        } else {
            subs.push(new);
        }
        sub_cache::save(&self.dirs.cache, &subs).map_err(|err| err.to_string())?;
        if idx.is_none() {
            sub_cache::edit_url(&self.dirs.cfg, url, true).map_err(|err| err.to_string())?;
        }
        self.log(lvl::info, "subscription refreshed").await;
        Ok(out)
    }

    async fn net_needed(&self) -> Result<(), String> {
        if self.guarded && self.status.lock().await.0.mode != "tun" {
            return Err("connect in TUN mode first".to_owned());
        }
        Ok(())
    }

    pub(super) async fn rm(&self, url: &str) -> Result<resp, String> {
        let _wr = self.wr.lock().await;
        let mut subs = self.snap()?;
        if !subs.iter().any(|sub| sub.url == url) {
            return Err("subscription not found".to_owned());
        }
        sub_cache::edit_url(&self.dirs.cfg, url, false).map_err(|err| err.to_string())?;
        if self.last().is_some_and(|id| id.sub == hash(url))
            && let Err(err) = fs::remove_file(self.dirs.cache.join("last.json"))
        {
            self.log(lvl::warn, &format!("cannot clear last server: {err}"))
                .await;
        }
        subs.retain(|sub| sub.url != url);
        if let Err(err) = sub_cache::save(&self.dirs.cache, &subs) {
            self.log(
                lvl::warn,
                &format!("cannot prune subscription cache: {err}"),
            )
            .await;
        }
        self.log(lvl::info, "subscription removed").await;
        Ok(resp::ack)
    }
}
