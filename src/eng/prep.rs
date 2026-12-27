use std::env;
use std::fs;
use std::io::{self, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tempfile::NamedTempFile;
use tokio::sync::Mutex;

use super::bind;
use super::conf;
use super::root;
use crate::cfg::{cfg, route};
use crate::diag::{lvl, ring, src};
use crate::ipc::dirs;

pub(super) struct tun_spec {
    pub bin: PathBuf,
    pub cfg: NamedTempFile,
    #[cfg(target_os = "freebsd")]
    pub name: std::ffi::CString,
    #[cfg(target_os = "freebsd")]
    pub nets: Vec<getifs::ipnet::IpNet>,
}

pub(crate) struct spec {
    pub(super) bin: PathBuf,
    pub(super) cfg: Vec<u8>,
    pub(super) tun: Option<tun_spec>,
    pub socks: u16,
    pub http: Option<u16>,
    pub metrics: Option<u16>,
    pub guarded: bool,
    #[cfg(target_os = "linux")]
    pub direct: bool,
}

impl spec {
    pub async fn new(
        dirs: &dirs,
        cfg: &cfg,
        raw: &str,
        tun: bool,
        logs: &Mutex<ring>,
        guarded: bool,
        #[cfg(target_os = "linux")] attempt: usize,
    ) -> Result<Self, String> {
        if tun && !root() {
            return Err("tun mode needs the daemon to run as root".to_owned());
        }
        #[cfg(target_os = "freebsd")]
        if tun {
            super::fbsd::chk_fib()?;
        }
        let bin = bin(dirs, "xray")?;
        let port = mport(cfg.socks_port).map_err(|err| format!("metrics port: {err}"))?;
        #[cfg(target_os = "linux")]
        let xcfg = if guarded {
            let (uid, _) = super::nobody().ok_or("cannot find the nobody account for Xray")?;
            let mut opts = cfg.clone();
            opts.resolve_srv = false;
            let mut val = conf::xray(raw, &opts, Some(port), false).await?;
            if val["inbounds"].as_array().is_none_or(|ls| {
                !ls.iter()
                    .any(|ib| ib["protocol"] == "socks" && ib["listen"] == "127.0.0.1")
            }) {
                return Err("kill switch: Xray requires a loopback SOCKS inbound".to_owned());
            }
            let dns = crate::net::guard::doh(cfg);
            crate::net::guard::allow(&[], &dns, uid).map_err(|err| err.to_string())?;
            let eps = conf::endpoints(&mut val, cfg, attempt).await?;
            crate::net::guard::allow(&eps, &[], uid).map_err(|err| err.to_string())?;
            val
        } else {
            conf::xray(raw, cfg, Some(port), tun).await?
        };
        #[cfg(not(target_os = "linux"))]
        let xcfg = conf::xray(raw, cfg, Some(port), tun).await?;
        let socks = conf::socks_port(&xcfg).ok_or("missing SOCKS inbound")?;
        let http = conf::http_port(&xcfg);
        let metrics = conf::metrics_port(&xcfg);
        #[cfg(target_os = "linux")]
        let mut direct = false;
        let tun = if tun {
            let custom = tun_custom(dirs, cfg, logs).await?;
            if guarded && (cfg.tun_dns.is_none() || custom.is_some()) {
                return Err(
                    "kill switch requires generated TUN configuration and a tunnel DNS server"
                        .to_owned(),
                );
            }
            let bypass = if custom.is_none() {
                let routes = route::load(&dirs.cfg).map_err(|err| err.to_string())?;
                for bad in routes.bad {
                    logs.lock().await.push(
                        src::daemon,
                        lvl::warn,
                        &format!("route line {}: invalid entry", bad.ln),
                    );
                }
                routes.entries
            } else {
                Vec::new()
            };
            #[cfg(target_os = "freebsd")]
            let tcfg = {
                let (name, nets, val) = super::fbsd::tun_cfg(cfg, socks, custom, &bypass)?;
                tun_spec {
                    bin: bin.clone(),
                    cfg: tun_file(dirs, &val)?,
                    name,
                    nets,
                }
            };
            #[cfg(not(target_os = "freebsd"))]
            let tcfg = {
                #[cfg(target_os = "linux")]
                let custom = if guarded {
                    if crate::net::guard::tun_idx().is_some() {
                        return Err("kill switch: TUN interface is already in use".to_owned());
                    }
                    direct = !bypass.is_empty();
                    Some(conf::guarded(cfg, socks, &bypass))
                } else {
                    custom
                };
                let val = custom.unwrap_or_else(|| conf::sbox(cfg, socks, &bypass));
                tun_spec {
                    bin: self::bin(dirs, "sing-box")?,
                    cfg: tun_file(dirs, &val)?,
                }
            };
            Some(tcfg)
        } else {
            None
        };
        let cfg = serde_json::to_vec(&xcfg).map_err(|err| err.to_string())?;
        Ok(Self {
            bin,
            cfg,
            tun,
            socks,
            http,
            metrics,
            guarded,
            #[cfg(target_os = "linux")]
            direct,
        })
    }
}

fn mport(socks: u16) -> io::Result<u16> {
    let mut skipped = Vec::new();
    loop {
        let ln = TcpListener::bind((bind, 0))?;
        let port = ln.local_addr()?.port();
        if port != socks && port != socks + 1 {
            return Ok(port);
        }
        skipped.push(ln);
    }
}

async fn tun_custom(dirs: &dirs, cfg: &cfg, logs: &Mutex<ring>) -> Result<Option<Value>, String> {
    let path = dirs.cfg.join("tun.custom.json");
    let mut custom = None;
    if cfg.tun_cfg == "custom" {
        match fs::read_to_string(&path) {
            Ok(txt) if !txt.trim().is_empty() => {
                let mut val: Value = serde_json::from_str(&txt)
                    .map_err(|err| format!("{}: {err}", path.display()))?;
                if !val.is_object() {
                    return Err(format!("{}: expected a JSON object", path.display()));
                }
                if let Some(log) = val.get_mut("log").and_then(Value::as_object_mut) {
                    log.remove("output");
                    #[cfg(target_os = "freebsd")]
                    {
                        log.remove("access");
                        log.remove("error");
                    }
                }
                if let Some(exp) = val.get_mut("experimental").and_then(Value::as_object_mut) {
                    exp.remove("cache_file");
                }
                custom = Some(val);
            }
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                return Err(format!("{}: {err}", path.display()));
            }
            _ => logs.lock().await.push(
                src::daemon,
                lvl::warn,
                "tun.custom.json is missing or empty, using the default",
            ),
        }
    }
    Ok(custom)
}

fn tun_file(dirs: &dirs, val: &Value) -> Result<NamedTempFile, String> {
    let mut file = tempfile::Builder::new()
        .suffix(".json")
        .tempfile_in(&dirs.run)
        .map_err(|err| format!("TUN config: {err}"))?;
    serde_json::to_writer(&mut file, val).map_err(|err| format!("TUN config: {err}"))?;
    file.flush().map_err(|err| format!("TUN config: {err}"))?;
    Ok(file)
}

fn bin(dirs: &dirs, name: &str) -> Result<PathBuf, String> {
    let exe = env::current_exe().ok();
    let near = exe
        .as_deref()
        .and_then(Path::parent)
        .into_iter()
        .map(Path::to_path_buf);
    let path = env::var_os("PATH").unwrap_or_default();
    near.chain([dirs.cfg.join("bin")])
        .chain(env::split_paths(&path))
        .map(|dir| dir.join(name))
        .find_map(|path| {
            if dirs.sys && root() {
                return crate::svc::trust_exe(&path).ok();
            }
            fs::metadata(&path)
                .is_ok_and(|st| {
                    if st.permissions().mode() & 0o111 == 0 {
                        return false;
                    }
                    st.is_file()
                })
                .then_some(path)
        })
        .ok_or_else(|| format!("{name} engine not found"))
}
