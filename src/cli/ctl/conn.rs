use std::time::Duration;

use chrono::Utc;

use super::{call, call_opt, err, json, proto, size, txt};
use crate::cli::inv;
use crate::ipc::{self, call_err, dirs, req, resp};

pub(super) async fn conn(inv: &inv, dirs: &dirs) -> Result<u8, String> {
    let mode = if inv.on("tun") {
        Some("tun")
    } else if inv.on("proxy") {
        Some("proxy")
    } else {
        None
    };
    let req = || req::conn {
        mode: mode.map(str::to_owned),
        arg: inv.args.first().cloned(),
        best: inv.on("best"),
    };
    let res = ipc::call(dirs, req()).await;
    #[cfg(target_os = "linux")]
    let res = if matches!(&res, Err(call_err::remote(msg)) if dirs.sys && msg == ipc::vpn_off) {
        Err(call_err::down)
    } else {
        res
    };
    let out = match res {
        Err(call_err::down) if dirs.sys => {
            crate::svc::ensure(dirs).await?;
            call(dirs, req()).await?
        }
        out => out.map_err(|err| err.to_string())?,
    };
    let resp::stat { st } = out else {
        return proto();
    };
    if inv.on("verbose") {
        println!("conn  {}  {}", st.mode, txt(&st.name));
    }
    println!("{}", proxy(&st));
    Ok(0)
}

fn proxy(st: &ipc::stat) -> String {
    if st.http.is_empty() {
        format!("socks {}", st.socks)
    } else {
        format!("socks {}  http {}", st.socks, st.http)
    }
}

pub(super) async fn stat(inv: &inv, dirs: &dirs) -> Result<u8, String> {
    if !inv.on("watch") {
        return stat_once(inv, dirs).await;
    }
    let stop = crate::dmn::stop();
    tokio::pin!(stop);
    loop {
        tokio::select! {
            res = &mut stop => {
                res.map_err(|err| err.to_string())?;
                return Ok(130);
            }
            res = stat_once(inv, dirs) => { res?; }
        }
        tokio::select! {
            res = &mut stop => {
                res.map_err(|err| err.to_string())?;
                return Ok(130);
            }
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    }
}

async fn stat_once(inv: &inv, dirs: &dirs) -> Result<u8, String> {
    let st = match call_opt(dirs, req::stat).await? {
        None => ipc::stat::default(),
        Some(resp::stat { st }) => *st,
        Some(_) => return proto(),
    };
    if inv.on("quiet") {
    } else if inv.on("json") {
        json(&st)?;
    } else if st.connected {
        let secs = Utc::now().timestamp().saturating_sub(st.since).max(0);
        println!("conn       {}  {}", st.mode, uptime(secs));
        if st.server != 0 {
            println!(
                "server     {{{}}} {}  {}",
                st.server,
                txt(&st.name),
                txt(&st.protocol)
            );
            println!("sub        {}", txt(&st.sub));
        }
        println!("proxy      {}", proxy(&st));
        if st.kill_switch {
            println!("firewall   on");
        }
        if st.up_total > 0 || st.down_total > 0 {
            let down = size(st.down_rate.min(i64::MAX as u64) as i64);
            let up = size(st.up_rate.min(i64::MAX as u64) as i64);
            let total = size(
                st.up_total
                    .saturating_add(st.down_total)
                    .min(i64::MAX as u64) as i64,
            );
            println!("traffic    ↓ {down}/s  ↑ {up}/s  {total} total");
        }
    } else {
        println!("dconn");
        if st.kill_switch {
            println!("firewall   on");
        }
        if !st.error.is_empty() {
            err(&st.error);
        }
    }
    Ok(if st.connected { 0 } else { 3 })
}

fn uptime(secs: i64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    format!("{h:02}:{m:02}:{s:02}")
}
