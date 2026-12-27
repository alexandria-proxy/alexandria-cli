use std::ffi::{CStr, CString};
use std::io;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio::time::timeout;

use super::if_idx;
use crate::diag::{lvl, ring, src};

#[derive(PartialEq, Eq)]
struct rt {
    fam: &'static str,
    dst: String,
    gw: String,
    dev: String,
}

pub(in crate::eng) struct fib {
    name: CString,
    base: Vec<rt>,
    logs: Arc<Mutex<ring>>,
}

impl fib {
    pub(in crate::eng) async fn save(name: &CStr, logs: &Arc<Mutex<ring>>) -> Result<Self, String> {
        let (base, old) = tokio::try_join!(rts("0", false), rts("1", false))
            .map_err(|err| format!("read TUN routes: {err}"))?;
        if old.iter().any(|rt| !rt.dev.starts_with("lo")) {
            return Err("Xray TUN requires FIB 1 to be free of external routes".to_owned());
        }
        Ok(Self {
            name: name.to_owned(),
            base,
            logs: Arc::clone(logs),
        })
    }

    pub(in crate::eng) async fn clean(mut self) {
        if if_idx(&self.name) != 0 {
            let name = self.name.to_str().expect("ASCII TUN name");
            let _ = run("/sbin/resolvconf", &["-d", name]).await;
            if let Err(err) = run("/sbin/ifconfig", &[name, "destroy"]).await {
                self.warn(&format!("remove TUN interface {name}: {err}"))
                    .await;
            }
        }
        if let Ok(cur) = rts("0", false).await {
            self.base.extend(cur);
        }
        let left = match rts("1", true).await {
            Ok(left) => left,
            Err(err) => {
                self.warn(&format!("read FIB 1 after TUN shutdown: {err}"))
                    .await;
                return;
            }
        };
        for rt in left.iter().filter(|rt| self.base.contains(rt)) {
            let dst = if let Some((addr, zone)) = rt.dst.split_once('%') {
                zone.split_once('/')
                    .map_or_else(|| addr.to_owned(), |(_, pfx)| format!("{addr}/{pfx}"))
            } else {
                rt.dst.clone()
            };
            let mut args = vec!["-n", rt.fam, "delete", "-fib", "1", &dst];
            if rt.gw.starts_with("link#") {
                args.extend(["-ifp", &rt.dev]);
            }
            if let Err(err) = run("/sbin/route", &args).await {
                self.warn(&format!("remove TUN route {} from FIB 1: {err}", rt.dst))
                    .await;
            }
        }
    }

    async fn warn(&self, msg: &str) {
        self.logs.lock().await.push(src::daemon, lvl::warn, msg);
    }
}

async fn rts(num: &str, static_only: bool) -> io::Result<Vec<rt>> {
    let data = run("/usr/bin/netstat", &["--libxo", "json", "-nrW", "-F", num]).await?;
    let val: Value = serde_json::from_slice(&data)?;
    let fams = val["statistics"]["route-information"]["route-table"]["rt-family"]
        .as_array()
        .ok_or_else(|| io::Error::other("missing routing table"))?;
    let mut out = Vec::new();
    for tab in fams {
        let fam = match tab["address-family"].as_str() {
            Some("Internet") => "-4",
            Some("Internet6") => "-6",
            _ => continue,
        };
        let Some(ents) = tab["rt-entry"].as_array() else {
            continue;
        };
        for ent in ents {
            let dst = rt_txt(ent, "destination")?;
            let gw = rt_txt(ent, "gateway")?;
            let dev = rt_txt(ent, "interface-name")?;
            if static_only && !rt_txt(ent, "flags")?.contains('S') {
                continue;
            }
            if !static_only || !dev.starts_with("lo") {
                out.push(rt {
                    fam,
                    dst: dst.to_owned(),
                    gw: gw.to_owned(),
                    dev: dev.to_owned(),
                });
            }
        }
    }
    Ok(out)
}

fn rt_txt<'a>(ent: &'a Value, key: &str) -> io::Result<&'a str> {
    ent[key]
        .as_str()
        .filter(|txt| !txt.is_empty())
        .ok_or_else(|| io::Error::other(format!("missing route {key}")))
}

async fn run(bin: &str, args: &[&str]) -> io::Result<Vec<u8>> {
    let res = timeout(
        Duration::from_secs(3),
        Command::new(bin)
            .args(args)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    if res.status.success() {
        return Ok(res.stdout);
    }
    let err = String::from_utf8_lossy(&res.stderr);
    Err(io::Error::other(format!("{} {}", res.status, err.trim())))
}
