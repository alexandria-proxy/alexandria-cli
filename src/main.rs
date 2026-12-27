use std::env;
use std::path::Path;
use std::process::ExitCode;

use alexandria_cli::{
    cfg::{self, route},
    cli::{self, act, ctl, inv, program},
    diag, dmn, ipc, svc,
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let argv: Result<Vec<_>, _> = env::args_os()
        .skip(1)
        .map(|arg| arg.into_string())
        .collect();
    let Ok(argv) = argv else {
        diag(&format!(
            "arguments must be valid UTF-8. Try '{program} -help'."
        ));
        return ExitCode::from(2);
    };
    match cli::parse(&argv) {
        Ok(act::help(help)) => print!("{help}"),
        Ok(act::ver) => {
            println!("{program} {}", env!("CARGO_PKG_VERSION"));
            println!("License MPL-2.0 <https://mozilla.org/MPL/2.0/>.");
            println!("This is free software: you are free to change and redistribute it.");
            println!("There is NO WARRANTY, to the extent permitted by law.");
        }
        Ok(act::run(inv)) => match run(&inv).await {
            Ok(code) => return ExitCode::from(code),
            Err(err) => {
                diag(&err);
                return ExitCode::FAILURE;
            }
        },
        Err(err) => {
            diag(&err.to_string());
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}

fn diag(msg: &str) {
    eprintln!("{program}: {}", diag::clean(msg));
}

async fn run(inv: &inv) -> Result<u8, String> {
    let dirs = ipc::dirs::new(inv.val("dir").map(Path::new));
    let dir = &dirs.cfg;
    if inv.on("init-config") {
        return cfg::init(dir).map(|()| 0).map_err(|err| err.to_string());
    }
    if inv.on("firewall") {
        return svc::firewall(&dirs)
            .map(|()| 0)
            .map_err(|err| err.to_string());
    }
    if inv.on("daemon") {
        return dmn::run(dirs, inv.on("autoconnect"), inv.on("service"))
            .await
            .map(|()| 0)
            .map_err(|err| format!("daemon: {err}"));
    }
    if let ["svc", cmd] = inv.cmd() {
        return svc::run(&dirs, cmd, inv.on("verbose")).await;
    }
    if inv.cmd() == ["uninstall"] {
        svc::uninstall(&dirs).await?;
        println!("Uninstalled alexandria-cli");
        return Ok(0);
    }
    if inv.cmd() == ["route", "path"] {
        println!("{}", dir.join("route").display());
        return Ok(0);
    }
    if inv.cmd() == ["route", "ls"] {
        let data = route::load(dir).map_err(|err| err.to_string())?;
        if inv.on("json") {
            let json = serde_json::to_string_pretty(&data).map_err(|err| err.to_string())?;
            println!("{json}");
        } else {
            for entry in data.entries {
                println!("{entry}");
            }
            for item in data.bad {
                let path = dir.join("route");
                diag(&format!(
                    "{}:{}: not a CIDR, IP or domain",
                    path.display(),
                    item.ln
                ));
            }
        }
        return Ok(0);
    }

    let cfg = cfg::cfg::load(dir).map_err(|err| err.to_string())?;
    if let Some(code) = ctl::run(inv, &dirs, &cfg).await? {
        return Ok(code);
    }
    let cmd = inv.cmd().join(" ");
    let ctx = if cmd.is_empty() { "daemon" } else { &cmd };
    Err(format!("{ctx}: not implemented in the Rust port yet"))
}
