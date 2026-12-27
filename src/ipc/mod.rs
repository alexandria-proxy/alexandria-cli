use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{cfg, diag, sub::cache::sub};

pub(crate) const ver: u8 = 1;
#[cfg(target_os = "linux")]
pub(crate) const vpn_off: &str = "VPN service is stopped";

pub struct dirs {
    pub cfg: PathBuf,
    pub cache: PathBuf,
    pub run: PathBuf,
    pub(crate) sys: bool,
}

impl dirs {
    pub fn new(alt: Option<&Path>) -> Self {
        if let Some(cfg) = cfg::alt(alt) {
            return Self {
                cache: cfg.join("cache"),
                run: cfg.join("run"),
                cfg,
                sys: false,
            };
        }
        let cfg = cfg::dir(None);
        #[cfg(target_os = "linux")]
        let run = PathBuf::from("/run/alexandria");
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        let run = PathBuf::from("/var/run/alexandria");
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        let cache = PathBuf::from("/var/cache/alexandria");
        #[cfg(target_os = "macos")]
        let cache = PathBuf::from("/Library/Caches/Alexandria");
        Self {
            cfg,
            cache,
            run,
            sys: true,
        }
    }

    pub(crate) fn sock(&self) -> PathBuf {
        self.run.join("control.sock")
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "cmd")]
pub(crate) enum req {
    hello,
    stat,
    conn {
        mode: Option<String>,
        arg: Option<String>,
        best: bool,
    },
    dconn,
    ls,
    probe {
        args: Vec<String>,
    },
    add {
        url: String,
    },
    up {
        url: String,
    },
    rm {
        url: String,
    },
    logs {
        seq: u64,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type")]
pub(crate) enum resp {
    ack,
    stat {
        #[serde(flatten)]
        st: Box<stat>,
    },
    ls {
        subs: Vec<sub>,
        #[serde(default)]
        cur: usize,
    },
    probe {
        subs: Vec<sub>,
        idxs: Vec<usize>,
        errs: Vec<String>,
        cur: usize,
    },
    sub {
        name: String,
        nsrv: usize,
    },
    logs {
        lines: Vec<diag::line>,
        seq: u64,
    },
    err {
        msg: String,
    },
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct stat {
    pub connected: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub kill_switch: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mode: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub server: usize,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub protocol: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sub: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub since: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub socks: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub http: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub up_rate: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub down_rate: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub up_total: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub down_total: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

fn is_zero<T: Default + PartialEq>(n: &T) -> bool {
    *n == T::default()
}

#[derive(Serialize, Deserialize)]
pub(crate) struct pkt<T> {
    pub ver: u8,
    #[serde(flatten)]
    pub msg: T,
}

impl<T> pkt<T> {
    pub fn new(msg: T) -> Self {
        Self { ver, msg }
    }
}

pub(crate) enum call_err {
    down,
    io(io::Error),
    remote(String),
    proto,
}

impl fmt::Display for call_err {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::down => out.write_str("daemon is not running"),
            Self::io(err) => write!(out, "control channel: {err}"),
            Self::remote(msg) => out.write_str(msg),
            Self::proto => out.write_str("incompatible daemon protocol"),
        }
    }
}

mod frame;
mod unix;

pub(crate) use frame::{read, req_max, resp_max, write};
pub(crate) use unix::{call, chk_dir};
