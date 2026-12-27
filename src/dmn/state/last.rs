use std::{fs, io};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::state;
use crate::sub::{cache as sub_cache, link, pick};

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct sid {
    pub(super) sub: [u8; 32],
    srv: [u8; 32],
}

#[derive(Deserialize, Serialize)]
struct saved {
    #[serde(flatten)]
    id: sid,
    #[serde(default)]
    mode: String,
}

impl sid {
    pub(super) fn new(sub: &sub_cache::sub, srv: &sub_cache::srv) -> Self {
        let raw = srv.raw.trim();
        let mut norm = None;
        if let Some(raw) = raw.strip_prefix("vmess://")
            && let Some(txt) = link::b64(raw)
            && let Ok(serde_json::Value::Object(mut map)) = serde_json::from_str(&txt)
        {
            map.remove("ps");
            norm = serde_json::to_string(&map).ok();
        }
        let key = norm.as_deref().unwrap_or_else(|| {
            if raw.starts_with('{') {
                raw
            } else {
                raw.split_once('#').map_or(raw, |(val, _)| val)
            }
        });
        Self {
            sub: hash(&sub.url),
            srv: hash(key),
        }
    }
}

pub(super) fn hash(s: &str) -> [u8; 32] {
    Sha256::digest(s.as_bytes()).into()
}

impl state {
    pub(super) fn last(&self) -> Option<sid> {
        self.saved().map(|last| last.id)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn last_mode(&self) -> Option<String> {
        self.saved()
            .map(|last| last.mode)
            .filter(|mode| matches!(mode.as_str(), "tun" | "proxy"))
    }

    fn saved(&self) -> Option<saved> {
        let data = fs::read(self.dirs.cache.join("last.json")).ok()?;
        serde_json::from_slice(&data).ok()
    }

    pub(super) async fn save_last(&self, id: &sid, mode: &str) -> io::Result<()> {
        let _wr = self.wr.lock().await;
        let urls = sub_cache::load_urls(&self.dirs.cfg).map_err(io::Error::other)?;
        if !urls.iter().any(|url| hash(url) == id.sub) {
            return Ok(());
        }
        let path = self.dirs.cache.join("last.json");
        let data = serde_json::to_vec(&saved {
            id: id.clone(),
            mode: mode.to_owned(),
        })
        .map_err(io::Error::other)?;
        sub_cache::write(&self.dirs.cache, &path, &data)
    }
}

pub(super) fn cur(subs: &[sub_cache::sub], id: &sid) -> usize {
    find(subs, id).map_or(0, |row| row.num)
}

pub(super) fn find<'a>(subs: &'a [sub_cache::sub], id: &sid) -> Option<pick::row<'a>> {
    pick::all(subs).find(|row| {
        let sub = &subs[row.si];
        hash(&sub.url) == id.sub && sid::new(sub, row.srv) == *id
    })
}
