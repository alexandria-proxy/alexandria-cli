pub mod cache;
pub(crate) mod hwid;
pub mod link;
pub mod pick;
pub mod sub_https;

use std::collections::HashMap;

use chrono::{DateTime, SecondsFormat, Utc};
use reqwest::header::{HeaderMap, HeaderValue, USER_AGENT};
use serde_json::{Value, value::RawValue};
use url::Url;

use self::cache::{srv, sub};
use self::link::{b64, label, port, strval};
use self::sub_https::sub_resp;
use crate::cfg::cfg;

pub async fn fetch(cfg: &cfg, url: &str, hdrs: &HeaderMap) -> Result<sub, String> {
    let url = url.trim();
    let mut hdrs = hdrs.clone();
    let ua = if cfg.subs.ua.is_empty() {
        def_ua()
    } else {
        cfg.subs.ua.clone()
    };
    let ua = HeaderValue::from_str(&ua).map_err(|_| "invalid subscription user agent")?;
    hdrs.insert(USER_AGENT, ua);
    hwid::add(&mut hdrs, &cfg.subs);
    let resp = sub_https::fetch(cfg, url, &hdrs).await?;
    parse(url, resp).map_err(str::to_owned)
}

pub async fn refresh(cfg: &cfg, old: &mut sub, hdrs: &HeaderMap) -> Result<(), String> {
    let mut new = fetch(cfg, &old.url, hdrs).await?;
    merge(old, &mut new);
    *old = new;
    Ok(())
}

pub fn parse(url: &str, resp: sub_resp) -> Result<sub, &'static str> {
    let srvs = parse_body(&resp.body);
    if srvs.is_empty() {
        return Err("no servers found in the response");
    }
    let hdrs = &resp.hdrs;
    let mut name = b64_hdr(hdr(hdrs, "profile-title"));
    if name.is_empty() {
        name = Url::parse(url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
            .unwrap_or_default();
    }

    let (used, total, expires) = usage(hdr(hdrs, "subscription-userinfo"));
    let auto_up = hdr(hdrs, "profile-update-interval")
        .trim()
        .parse::<i64>()
        .ok()
        .and_then(|hours| hours.checked_mul(3_600_000_000_000))
        .unwrap_or(0);
    Ok(sub {
        name,
        url: url.to_owned(),
        updated: stamp(Utc::now()),
        auto_up,
        used,
        total,
        expires,
        note: b64_hdr(hdr(hdrs, "announce")),
        support_url: hdr(hdrs, "support-url").trim().to_owned(),
        announce_url: hdr(hdrs, "announce-url").trim().to_owned(),
        srvs,
    })
}

pub fn parse_body(body: &[u8]) -> Vec<srv> {
    let txt = String::from_utf8_lossy(body);
    let txt = txt.trim_start_matches('\u{feff}').trim();
    if txt.starts_with(['[', '{']) {
        let srvs = parse_json(txt);
        if !srvs.is_empty() {
            return srvs;
        }
    }
    let dec = b64(txt);
    let txt = dec
        .as_deref()
        .filter(|val| val.contains("://"))
        .unwrap_or(txt);
    txt.lines()
        .filter_map(|line| {
            let raw = line.trim();
            let ln = link::link::parse(raw).ok()?;
            Some(srv {
                proto: ln.label(),
                name: ln.name,
                host: ln.host,
                port: ln.port,
                ping_ms: 0,
                raw: raw.to_owned(),
            })
        })
        .collect()
}

fn parse_json(txt: &str) -> Vec<srv> {
    if txt.starts_with('[') {
        return serde_json::from_str::<Vec<Box<RawValue>>>(txt)
            .unwrap_or_default()
            .iter()
            .filter_map(|raw| xray_srv(raw.get()))
            .collect();
    }
    xray_srv(txt).into_iter().collect()
}

fn xray_srv(raw: &str) -> Option<srv> {
    let json: Value = serde_json::from_str(raw).ok()?;
    let ob = json["outbounds"].as_array()?.iter().find(|ob| {
        matches!(
            strval(&ob["protocol"]),
            "vless" | "vmess" | "trojan" | "shadowsocks"
        )
    })?;
    let cfg = &ob["settings"];
    let srv = cfg["vnext"].get(0).or_else(|| cfg["servers"].get(0));
    let (host, port) = srv.map_or(("", 0), |srv| (strval(&srv["address"]), port(&srv["port"])));
    let name = json["remarks"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(host);
    let stream = &ob["streamSettings"];
    Some(srv {
        name: name.to_owned(),
        proto: label(
            strval(&ob["protocol"]),
            strval(&stream["network"]),
            strval(&stream["security"]),
        ),
        host: host.to_owned(),
        port,
        ping_ms: 0,
        raw: raw.to_owned(),
    })
}

fn hdr<'a>(hdrs: &'a HeaderMap, key: &str) -> &'a str {
    hdrs.get(key)
        .and_then(|val| std::str::from_utf8(val.as_bytes()).ok())
        .unwrap_or("")
}

fn b64_hdr(txt: &str) -> String {
    txt.strip_prefix("base64:")
        .and_then(b64)
        .unwrap_or_else(|| txt.to_owned())
}

fn stamp(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

fn usage(txt: &str) -> (i64, i64, Option<String>) {
    let (mut up, mut down, mut total, mut exp) = (0_i64, 0_i64, 0_i64, None);
    for pair in txt.split(';') {
        let Some((key, val)) = pair.trim().split_once('=') else {
            continue;
        };
        let Ok(val) = val.trim().parse::<i64>() else {
            continue;
        };
        match key.trim() {
            "upload" => up = val,
            "download" => down = val,
            "total" => total = val,
            "expire" if val > 0 => exp = DateTime::from_timestamp_secs(val).map(stamp),
            _ => {}
        }
    }
    (up.saturating_add(down), total, exp)
}

pub(crate) fn def_ua() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        arch => arch,
    };
    format!("Alexandria/{} ({os}; {arch})", env!("CARGO_PKG_VERSION"))
}

pub(crate) fn merge(old: &sub, new: &mut sub) {
    let mut ping = HashMap::new();
    for srv in &old.srvs {
        if srv.ping_ms != 0 {
            ping.insert(srv.raw.as_str(), srv.ping_ms);
        }
    }
    for srv in &mut new.srvs {
        if srv.ping_ms == 0
            && let Some(&ms) = ping.get(srv.raw.as_str())
        {
            srv.ping_ms = ms;
        }
    }
}
