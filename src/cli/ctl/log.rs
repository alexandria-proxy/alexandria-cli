use std::time::Duration;

use super::{call_opt, proto};
use crate::cli::inv;
use crate::diag::{filt, line};
use crate::ipc::{call_err, dirs, req, resp};

pub(super) async fn logs(inv: &inv, dirs: &dirs) -> Result<u8, String> {
    let filt = filt::parse(&inv.args);
    let n: usize = inv.val("lines").and_then(|v| v.parse().ok()).unwrap_or(50);
    let Some((lines, mut seq)) = get_logs(dirs, 0).await? else {
        return if inv.on("follow") {
            Err(call_err::down.to_string())
        } else {
            Ok(0)
        };
    };
    let lines: Vec<_> = lines.iter().filter(|ln| filt.has(ln)).collect();
    let skip = if n == 0 {
        0
    } else {
        lines.len().saturating_sub(n)
    };
    for ln in &lines[skip..] {
        println!("{ln}");
    }
    if !inv.on("follow") {
        return Ok(0);
    }
    let stop = crate::dmn::stop();
    tokio::pin!(stop);
    loop {
        let out = tokio::select! {
            res = &mut stop => { res.map_err(|err| err.to_string())?; return Ok(130); }
            res = async {
                tokio::time::sleep(Duration::from_millis(700)).await;
                get_logs(dirs, seq).await
            } => res?,
        };
        match out {
            Some((lines, next)) if next >= seq => {
                for ln in lines.iter().filter(|ln| filt.has(ln)) {
                    println!("{ln}");
                }
                seq = next;
            }
            _ => seq = 0,
        }
    }
}

async fn get_logs(dirs: &dirs, seq: u64) -> Result<Option<(Vec<line>, u64)>, String> {
    match call_opt(dirs, req::logs { seq }).await? {
        Some(resp::logs { lines, seq }) => Ok(Some((lines, seq))),
        Some(_) => proto(),
        None => Ok(None),
    }
}
