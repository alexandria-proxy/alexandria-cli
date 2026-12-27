mod fmt;

use std::collections::HashSet;
use std::io::{self, BufRead};

use super::{call, call_opt, err, proto, txt};
use crate::cli::{arg_err, inv, program};
use crate::ipc::{call_err, dirs, req, resp};
use crate::sub::cache::{self as sub_cache, sub};
use crate::sub::pick;

pub(super) use fmt::{ls, sub_ls};

pub(super) async fn list(dirs: &dirs, live: bool) -> Result<(Vec<sub>, usize), String> {
    match call_opt(dirs, req::ls).await? {
        Some(resp::ls { subs, cur }) => Ok((subs, cur)),
        Some(_) => proto(),
        None if live => Err(call_err::down.to_string()),
        None => sub_cache::snap(&dirs.cfg, &dirs.cache)
            .map(|subs| (subs, 0))
            .map_err(|err| err.to_string()),
    }
}

pub(super) fn idxs(subs: &[sub], args: &[String]) -> (Vec<usize>, bool) {
    if args.is_empty() {
        return ((0..subs.len()).collect(), false);
    }
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    let mut bad = false;
    for arg in args {
        match pick::find_sub(subs, arg) {
            Ok(idx) if seen.insert(idx) => ids.push(idx),
            Ok(_) => {}
            Err(e) => {
                err(&format!("subscription: {e}"));
                bad = true;
            }
        }
    }
    (ids, bad)
}

pub(super) async fn add(inv: &inv, dirs: &dirs) -> Result<u8, String> {
    let mut urls = Vec::new();
    for arg in &inv.args {
        if arg == "-" {
            let stdin = io::stdin();
            for ln in stdin.lock().lines() {
                let ln = ln.map_err(|err| err.to_string())?;
                let ln = ln.trim();
                if !ln.is_empty() && !ln.starts_with('#') {
                    urls.push(ln.to_owned());
                }
            }
        } else {
            urls.push(arg.clone());
        }
    }
    if urls.is_empty() {
        err(&arg_err::new(&[program, "sub", "add"], "missing operand").to_string());
        return Ok(2);
    }
    let mut bad = false;
    for url in urls {
        match call(dirs, req::add { url }).await {
            Ok(resp::sub { name, nsrv }) => {
                if inv.on("verbose") {
                    println!("added '{}' ({nsrv} servers)", txt(&name));
                }
            }
            Ok(_) => return proto(),
            Err(e) => {
                err(&format!("sub add: {e}"));
                bad = true;
            }
        }
    }
    Ok(bad.into())
}

pub(super) async fn edit(inv: &inv, dirs: &dirs, cmd: &str) -> Result<u8, String> {
    let (subs, _) = list(dirs, true).await?;
    let (idxs, mut bad) = idxs(&subs, &inv.args);
    for idx in idxs {
        let sub = &subs[idx];
        let url = sub.url.clone();
        let req = if cmd == "up" {
            req::up { url }
        } else {
            req::rm { url }
        };
        match call(dirs, req).await {
            Ok(resp::sub { name, nsrv }) if cmd == "up" => {
                if inv.on("verbose") {
                    println!("updated '{}' ({nsrv} servers)", txt(&name));
                }
            }
            Ok(resp::ack) if cmd == "rm" => {
                if inv.on("verbose") {
                    println!("removed '{}'", txt(&sub.name));
                }
            }
            Ok(_) => return proto(),
            Err(e) => {
                err(&format!("sub {cmd} {{{}}}: {e}", idx + 1));
                bad = true;
            }
        }
    }
    Ok(bad.into())
}
