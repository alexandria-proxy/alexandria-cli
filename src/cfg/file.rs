use std::collections::HashMap;
use std::env;
use std::error::Error;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use super::cfg;
use crate::sub::def_ua;

pub(crate) const cfg_file: &str = "config.conf";

#[derive(Debug)]
pub struct file_err {
    path: PathBuf,
    ln: Option<usize>,
    msg: String,
}

impl file_err {
    pub(crate) fn read(path: &Path, err: io::Error) -> Self {
        Self {
            path: path.to_owned(),
            ln: None,
            msg: err.to_string(),
        }
    }

    pub(crate) fn at(path: &Path, ln: usize, msg: impl Into<String>) -> Self {
        Self {
            path: path.to_owned(),
            ln: Some(ln),
            msg: msg.into(),
        }
    }
}

impl fmt::Display for file_err {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.path.display())?;
        if let Some(ln) = self.ln {
            write!(out, ":{ln}")?;
        }
        write!(out, ": {}", self.msg)
    }
}

impl Error for file_err {}

pub(crate) fn alt(alt_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = alt_dir.filter(|path| !path.as_os_str().is_empty()) {
        return Some(path.to_owned());
    }
    env::var_os("ALEXANDRIA_DIR")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

pub fn dir(alt_dir: Option<&Path>) -> PathBuf {
    alt(alt_dir).unwrap_or_else(|| sys_dir().to_owned())
}

pub(crate) fn sys_dir() -> &'static Path {
    #[cfg(target_os = "linux")]
    return Path::new("/etc/alexandria");

    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    return Path::new("/usr/local/etc/alexandria");
}

pub fn init(dir: &Path) -> Result<(), file_err> {
    let path = dir.join(cfg_file);
    write_def(dir, &path).map_err(|err| file_err::read(&path, err))
}

fn write_def(dir: &Path, path: &Path) -> io::Result<()> {
    if path.try_exists()? {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    let mut tmp = {
        use std::os::unix::fs::PermissionsExt;
        tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o644))
            .tempfile_in(dir)?
    };
    #[cfg(not(unix))]
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    let cfg = cfg::default();
    let guard = cfg.guard(dir == sys_dir());
    let ips = cfg
        .doh_ips
        .iter()
        .map(IpAddr::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let dns = cfg
        .tun_dns
        .map_or_else(|| "off".to_owned(), |ip| ip.to_string());
    let mut vals = HashMap::from([
        ("mode", cfg.mode),
        ("kill_switch", guard.to_string()),
        ("autostart", cfg.autostart.to_string()),
        ("autoconn_fastest", cfg.auto_fast.to_string()),
        ("sort", cfg.sort.txt().to_owned()),
        ("socks_port", cfg.socks_port.to_string()),
        ("prefer_ip", cfg.prefer_ip),
        ("ping_proto", cfg.ping_proto),
        ("frag", cfg.frag.on.to_string()),
        ("frag_packets", cfg.frag.packets),
        ("frag_length", cfg.frag.length),
        ("frag_interval", cfg.frag.interval),
        ("mux", cfg.mux.to_string()),
        ("mux_conc", cfg.mux_conc.to_string()),
        ("sniff", cfg.sniff.to_string()),
        ("sys_proxy", cfg.sys_proxy.to_string()),
        ("dns_local", cfg.local_dns.to_string()),
        ("dns_json", cfg.json_dns.to_string()),
        ("dns_resolve", cfg.resolve_srv.to_string()),
        ("subs_auto", cfg.subs.auto.to_string()),
        ("subs_interval", cfg.subs.interval_h.to_string()),
        ("subs_timeout", cfg.subs.tmo_s.to_string()),
        ("subs_hwid", cfg.subs.hwid.to_string()),
        (
            "subs_hwid_os",
            cfg.subs.hwid_os.to_str().expect("default OS").to_owned(),
        ),
        (
            "subs_hwid_model",
            cfg.subs
                .hwid_model
                .to_str()
                .expect("default model")
                .to_owned(),
        ),
        ("subs_ua", def_ua()),
        ("tun_stack", cfg.tun_stack),
        ("tun_dns", dns),
        ("tun_config", cfg.tun_cfg),
        ("logs", cfg.logs.on.to_string()),
        ("logs_daemon", cfg.logs.daemon.to_string()),
        ("logs_xray", cfg.logs.xray.to_string()),
        ("logs_singbox", cfg.logs.sbox.to_string()),
        ("logs_max", format!("{}b", cfg.logs.max_bytes)),
        ("doh_url", cfg.doh_url.to_string()),
        ("doh_bootstrap", ips),
        ("use_doh_force", cfg.doh_force.to_string()),
    ]);
    for ln in include_str!("config.conf.in").lines() {
        if let Some(key) = ln.strip_suffix('=') {
            let val = vals
                .remove(key)
                .ok_or_else(|| io::Error::other(format!("invalid default config key {key}")))?;
            writeln!(tmp, "{key}={val}")?;
        } else {
            writeln!(tmp, "{ln}")?;
        }
    }
    if !vals.is_empty() {
        return Err(io::Error::other("missing entries in the default config"));
    }
    tmp.as_file().sync_all()?;
    match tmp.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err.error),
    }
}

impl cfg {
    pub fn load(dir: &Path) -> Result<Self, file_err> {
        let path = dir.join(cfg_file);
        match fs::read(&path) {
            Ok(data) => Self::parse(&path, &data),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(file_err::read(&path, err)),
        }
    }
}
