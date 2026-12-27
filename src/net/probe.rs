use std::collections::HashMap;
use std::net::IpAddr;
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::net::{TcpStream, lookup_host};
use tokio::process::Command;
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::sub::cache::{srv, sub};

const par: usize = 32;
const tmo: Duration = Duration::from_secs(2);

pub(crate) async fn last(srv: &srv, proto: &str) -> bool {
    !srv.host.is_empty()
        && timeout(tmo, one(&srv.host, srv.port, proto == "icmp"))
            .await
            .is_ok_and(|ms| ms.is_some())
}

pub(crate) async fn run(subs: &mut [sub], idxs: &[usize], proto: &str) {
    let icmp = proto == "icmp";
    if !round(subs, idxs, icmp).await {
        round(subs, idxs, !icmp).await;
    }
}

async fn round(subs: &mut [sub], idxs: &[usize], icmp: bool) -> bool {
    let mut jobs: HashMap<_, Vec<_>> = HashMap::new();
    for &si in idxs {
        for (idx, srv) in subs[si].srvs.iter_mut().enumerate() {
            srv.ping_ms = -1;
            if !srv.host.is_empty() && (icmp || srv.port != 0) {
                let port = if icmp { 0 } else { srv.port };
                jobs.entry((srv.host.clone(), port))
                    .or_default()
                    .push((si, idx));
            }
        }
    }
    let mut jobs = jobs.into_iter();
    let mut tasks = JoinSet::new();
    let mut any = false;
    loop {
        while tasks.len() < par {
            let Some(((host, port), idxs)) = jobs.next() else {
                break;
            };
            tasks.spawn(async move {
                let ms = timeout(tmo, one(&host, port, icmp))
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or(-1);
                (idxs, ms)
            });
        }
        match tasks.join_next().await {
            Some(Ok((idxs, ms))) => {
                for (si, idx) in idxs {
                    subs[si].srvs[idx].ping_ms = ms;
                }
                any |= ms > 0;
            }
            Some(Err(_)) => {}
            None => break,
        }
    }
    any
}

async fn one(host: &str, port: u16, icmp: bool) -> Option<i32> {
    let host = host.trim_matches(['[', ']']);
    if icmp {
        let mut addrs = lookup_host((host, 0)).await.ok()?;
        let first = addrs.next()?.ip();
        let addr = if first.is_ipv4() {
            first
        } else {
            addrs
                .map(|addr| addr.ip())
                .find(IpAddr::is_ipv4)
                .unwrap_or(first)
        };
        return echo(addr).await;
    }
    let at = Instant::now();
    TcpStream::connect((host, port)).await.ok()?;
    Some(i32::try_from(at.elapsed().as_millis()).ok()?.max(1))
}

async fn echo(addr: IpAddr) -> Option<i32> {
    let exe = if cfg!(any(target_os = "macos", target_os = "freebsd")) && addr.is_ipv6() {
        "ping6"
    } else {
        "ping"
    };
    let out = Command::new(exe)
        .args(["-n", "-c", "1", &addr.to_string()])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let out = String::from_utf8_lossy(&out.stdout);
    let ms: f64 = out
        .split_once("time")?
        .1
        .trim_start_matches(['=', '<', ' '])
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    Some((ms.round() as i32).max(1))
}
