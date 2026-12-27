use chrono::{DateTime, Local};
use serde::Serialize;

use super::super::{err, json, size, txt};
use crate::cli::inv;
use crate::sub::{cache::sub, pick};

#[derive(Serialize)]
struct srv_out<'a> {
    num: usize,
    name: &'a str,
    protocol: String,
    host: &'a str,
    port: u16,
    ping_ms: i32,
    json: bool,
    current: bool,
}

impl<'a> From<&pick::row<'a>> for srv_out<'a> {
    fn from(row: &pick::row<'a>) -> Self {
        let srv = row.srv;
        Self {
            num: row.num,
            name: &srv.name,
            protocol: srv.label(),
            host: &srv.host,
            port: srv.port,
            ping_ms: srv.ping_ms,
            json: srv.is_json(),
            current: false,
        }
    }
}

#[derive(Serialize)]
struct sub_out<'a> {
    num: usize,
    name: &'a str,
    url: &'a str,
    used_bytes: i64,
    total_bytes: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    expires: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    updated: String,
    servers: Vec<srv_out<'a>>,
    #[serde(skip_serializing_if = "String::is_empty")]
    autoupdate: String,
    #[serde(skip_serializing_if = "str::is_empty")]
    note: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    support: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    announce: &'a str,
}

impl<'a> sub_out<'a> {
    fn new(idx: usize, sub: &'a sub, info: bool) -> Self {
        Self {
            num: idx + 1,
            name: &sub.name,
            url: &sub.url,
            used_bytes: sub.used,
            total_bytes: sub.total,
            expires: day(sub),
            updated: date(&sub.updated, "%Y-%m-%d %H:%M"),
            servers: Vec::new(),
            autoupdate: if info {
                hours(sub.auto_up)
            } else {
                String::new()
            },
            note: if info { &sub.note } else { "" },
            support: if info { &sub.support_url } else { "" },
            announce: if info { &sub.announce_url } else { "" },
        }
    }
}

pub(in crate::cli::ctl) fn ls(
    inv: &inv,
    subs: &[sub],
    idxs: &[usize],
    rows: &[Vec<pick::row<'_>>],
    cur: usize,
) -> Result<(), String> {
    let out: Vec<_> = idxs
        .iter()
        .map(|&idx| {
            let mut out = sub_out::new(idx, &subs[idx], false);
            out.servers = rows[idx]
                .iter()
                .map(|row| {
                    let mut out = srv_out::from(row);
                    out.current = row.num == cur;
                    out
                })
                .collect();
            out
        })
        .collect();
    if inv.on("json") {
        return json(&out);
    }
    if subs.is_empty() {
        err("no subscriptions");
    }
    let numw = out
        .iter()
        .flat_map(|sub| &sub.servers)
        .map(|srv| srv.num.to_string().len() + 2)
        .max()
        .unwrap_or(0);
    let namew = out
        .iter()
        .flat_map(|sub| &sub.servers)
        .map(|srv| srv.name.chars().count())
        .max()
        .unwrap_or(0);
    let protow = out
        .iter()
        .flat_map(|sub| &sub.servers)
        .map(|srv| srv.protocol.len())
        .max()
        .unwrap_or(0);
    for (pos, item) in out.iter().enumerate() {
        if pos != 0 {
            println!();
        }
        println!("{}{}", txt(item.name), meta(&subs[idxs[pos]]));
        if item.servers.is_empty() {
            println!("  (no servers)");
        }
        for srv in &item.servers {
            let num = format!("{{{}}}", srv.num);
            let mark = if srv.current { '*' } else { ' ' };
            let gap = " ".repeat(numw - num.len() + 2);
            let ms = match srv.ping_ms {
                ms if ms < 0 => "dead".to_owned(),
                0 => "—".to_owned(),
                ms => format!("{ms}ms"),
            };
            println!(
                "{num}{mark}{gap}{:namew$}  {:protow$}  {ms:>5}",
                txt(srv.name),
                srv.protocol
            );
        }
    }
    Ok(())
}

pub(in crate::cli::ctl) fn sub_ls(inv: &inv, subs: &[sub], idxs: &[usize]) -> Result<(), String> {
    let info = inv.cmd() == ["sub", "info"];
    if inv.on("json") {
        let out: Vec<_> = idxs
            .iter()
            .map(|&idx| sub_out::new(idx, &subs[idx], info))
            .collect();
        return json(&out);
    }
    if subs.is_empty() && !info {
        err("no subscriptions");
    }
    let numw = subs.len().to_string().len() + 2;
    let namew = subs
        .iter()
        .map(|sub| sub.name.chars().count())
        .max()
        .unwrap_or(0);
    let cntw = subs
        .iter()
        .map(|sub| sub.srvs.len().to_string().len())
        .max()
        .unwrap_or(0);
    for (pos, &idx) in idxs.iter().enumerate() {
        let sub = &subs[idx];
        let n = sub.srvs.len();
        if info {
            if pos != 0 {
                println!();
            }
            for (key, val) in [
                ("name", txt(&sub.name)),
                ("url", txt(&sub.url)),
                ("servers", n.to_string()),
                ("used", usage(sub)),
                ("expires", day(sub)),
                ("updated", date(&sub.updated, "%Y-%m-%d %H:%M")),
                ("autoupdate", hours(sub.auto_up)),
                ("note", txt(&sub.note)),
                ("support", txt(&sub.support_url)),
                ("announce", txt(&sub.announce_url)),
            ] {
                if !val.is_empty() {
                    println!("{key:10}  {val}");
                }
            }
        } else {
            let num = format!("{{{}}}", idx + 1);
            println!(
                "{num:numw$}  {:namew$}  {n:>cntw$} servers{}",
                txt(&sub.name),
                meta(sub)
            );
        }
    }
    Ok(())
}

fn date(val: &str, fmt: &str) -> String {
    DateTime::parse_from_rfc3339(val)
        .map(|t| t.with_timezone(&Local).format(fmt).to_string())
        .unwrap_or_default()
}

fn day(sub: &sub) -> String {
    sub.expires
        .as_deref()
        .map_or_else(String::new, |val| date(val, "%Y-%m-%d"))
}

fn hours(ns: i64) -> String {
    if ns <= 0 {
        return String::new();
    }
    let h = ns / 3_600_000_000_000;
    if h >= 24 && h % 24 == 0 {
        format!("{}d", h / 24)
    } else {
        format!("{h}h")
    }
}

fn usage(sub: &sub) -> String {
    if sub.used <= 0 && sub.total <= 0 {
        return String::new();
    }
    let total = if sub.total > 0 {
        size(sub.total)
    } else {
        "∞".to_owned()
    };
    format!("{} (of {total})", size(sub.used))
}

fn meta(sub: &sub) -> String {
    let mut out = String::new();
    let used = usage(sub);
    if !used.is_empty() {
        out.push_str(&format!("  {used}"));
    }
    let day = day(sub);
    if !day.is_empty() {
        out.push_str(&format!("  expires {day}"));
    }
    out
}
