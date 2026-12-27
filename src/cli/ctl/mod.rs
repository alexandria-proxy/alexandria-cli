mod conn;
mod log;
mod sub;

use serde::Serialize;

use crate::cfg::{cfg, sort};
use crate::cli::{inv, program};
use crate::diag;
use crate::ipc::{self, call_err, dirs, req, resp};
use crate::sub::pick;

pub async fn run(inv: &inv, dirs: &dirs, cfg: &cfg) -> Result<Option<u8>, String> {
    let code = match inv.cmd() {
        ["conn"] => conn::conn(inv, dirs).await?,
        ["stat"] => conn::stat(inv, dirs).await?,
        ["dconn"] => {
            if let Some(resp) = call_opt(dirs, req::dconn).await? {
                ack(resp)?;
                if inv.on("verbose") {
                    println!("dconn");
                }
            }
            0
        }
        ["ls"] => {
            let (subs, cur) = sub::list(dirs, false).await?;
            let (idxs, bad) = sub::idxs(&subs, &inv.args);
            let order = inv
                .val("sort")
                .map_or(cfg.sort, |val| sort::parse(val).unwrap_or_default());
            let rows = pick::rows(&subs, order, inv.on("reverse"), inv.on("unique"));
            sub::ls(inv, &subs, &idxs, &rows, cur)?;
            bad.into()
        }
        ["ping"] => {
            let req = req::probe {
                args: inv.args.clone(),
            };
            let resp::probe {
                subs,
                idxs,
                errs,
                cur,
            } = call(dirs, req).await?
            else {
                return proto();
            };
            for msg in &errs {
                err(msg);
            }
            let rows = pick::rows(&subs, sort::ping, false, false);
            sub::ls(inv, &subs, &idxs, &rows, cur)?;
            (!errs.is_empty()).into()
        }
        ["sub", "ls"] | ["sub", "info"] => {
            let (subs, _) = sub::list(dirs, false).await?;
            let (idxs, bad) = sub::idxs(&subs, &inv.args);
            sub::sub_ls(inv, &subs, &idxs)?;
            bad.into()
        }
        ["sub", "add"] => sub::add(inv, dirs).await?,
        ["sub", cmd @ ("up" | "rm")] => sub::edit(inv, dirs, cmd).await?,
        ["logs"] => log::logs(inv, dirs).await?,
        _ => return Ok(None),
    };
    Ok(Some(code))
}

fn err(msg: &str) {
    eprintln!("{program}: {}", diag::clean(msg));
}

fn proto<T>() -> Result<T, String> {
    Err(call_err::proto.to_string())
}

fn ack(resp: resp) -> Result<(), String> {
    if matches!(resp, resp::ack) {
        Ok(())
    } else {
        proto()
    }
}

async fn call(dirs: &dirs, req: req) -> Result<resp, String> {
    ipc::call(dirs, req).await.map_err(|err| err.to_string())
}

async fn call_opt(dirs: &dirs, req: req) -> Result<Option<resp>, String> {
    match ipc::call(dirs, req).await {
        Ok(resp) => Ok(Some(resp)),
        Err(call_err::down) => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

fn txt(val: &str) -> String {
    val.replace(char::is_control, " ")
}

fn json(val: &impl Serialize) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string_pretty(val).map_err(|err| err.to_string())?
    );
    Ok(())
}

fn size(n: i64) -> String {
    for (unit, base) in [("tb", 1 << 40), ("gb", 1 << 30), ("mb", 1 << 20)] {
        if n >= base {
            let val = format!("{:.1}", n as f64 / base as f64);
            return format!("{}{unit}", val.trim_end_matches(".0"));
        }
    }
    format!("{}kb", n / (1 << 10))
}
