use std::collections::VecDeque;
use std::fmt;
use std::sync::LazyLock;

use chrono::{DateTime, Local, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::cfg::logs;

const ring_max: usize = 2000;

static ansi_re: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)")
        .expect("valid ANSI pattern")
});
static url_re: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:https?|vless|vmess|trojan|ss)://[^\s<>"']+"#).expect("valid URL pattern")
});
static xtime_re: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[0-9]{4}/[0-9]{2}/[0-9]{2} [0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]+)? ")
        .expect("valid Xray timestamp pattern")
});
static xray_re: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[(Debug|Info|Warning|Error)\] ").expect("valid Xray log pattern")
});
static sbox_re: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(TRACE|DEBUG|INFO|WARN|ERROR|FATAL|PANIC)\[[0-9]+\] (?:\[[0-9]+ [^\]]*\] )?")
        .expect("valid sing-box log pattern")
});

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum src {
    daemon,
    xray,
    #[serde(rename = "sing-box")]
    sbox,
}

impl src {
    pub(crate) fn txt(self) -> &'static str {
        match self {
            Self::daemon => "daemon",
            Self::xray => "xray",
            Self::sbox => "sing-box",
        }
    }

    fn on(self, cfg: &logs) -> bool {
        cfg.on
            && match self {
                Self::daemon => cfg.daemon,
                Self::xray => cfg.xray,
                Self::sbox => cfg.sbox,
            }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum lvl {
    info,
    warn,
    #[serde(rename = "error")]
    err,
}

impl lvl {
    fn txt(self) -> &'static str {
        match self {
            Self::info => "info",
            Self::warn => "warn",
            Self::err => "error",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct line {
    pub at: i64,
    pub seq: u64,
    pub src: src,
    pub lvl: lvl,
    pub text: String,
}

impl fmt::Display for line {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let at = DateTime::from_timestamp_secs(self.at)
            .map(|at| at.with_timezone(&Local).format("%H:%M:%S").to_string())
            .unwrap_or_default();
        let lvl = if self.lvl == lvl::err {
            "err"
        } else {
            self.lvl.txt()
        };
        write!(out, "{at}  {:8}  {lvl}: {}", self.src.txt(), self.text)
    }
}

pub struct ring {
    lines: VecDeque<line>,
    seq: u64,
    cfg: logs,
}

impl ring {
    pub fn new(cfg: logs) -> Self {
        Self {
            lines: VecDeque::new(),
            seq: 0,
            cfg,
        }
    }

    pub fn cfg(&mut self, cfg: logs) {
        self.cfg = cfg;
    }

    pub fn push(&mut self, src: src, lvl: lvl, txt: &str) {
        let txt = clean(txt.trim_end());
        if txt.trim().is_empty() || !src.on(&self.cfg) {
            return;
        }
        if self.lines.len() == ring_max {
            self.lines.pop_front();
        }
        self.seq += 1;
        self.lines.push_back(line {
            at: Utc::now().timestamp(),
            seq: self.seq,
            src,
            lvl,
            text: txt,
        });
    }

    pub fn core(&mut self, src: src, txt: &str) {
        for line in txt.lines() {
            let line = ansi_re.replace_all(line, "");
            let line = xtime_re.replace(&line, "");
            let (lvl, txt) = core_line(&line);
            self.push(src, lvl, txt);
        }
    }

    pub fn since(&self, seq: u64) -> (Vec<line>, u64) {
        (
            self.lines
                .iter()
                .filter(|ln| ln.seq > seq)
                .cloned()
                .collect(),
            self.seq,
        )
    }

    pub fn clear(&mut self) {
        self.lines.clear();
    }
}

pub fn clean(txt: &str) -> String {
    let txt = ansi_re.replace_all(txt, "");
    url_re
        .replace_all(&txt, "[redacted URL]")
        .replace(char::is_control, " ")
}

fn core_line(txt: &str) -> (lvl, &str) {
    if let Some(cap) = xray_re.captures(txt).or_else(|| sbox_re.captures(txt)) {
        let lvl = match cap.get(1).map(|cap| cap.as_str()) {
            Some("Warning" | "WARN") => lvl::warn,
            Some("Error" | "ERROR" | "FATAL" | "PANIC") => lvl::err,
            _ => lvl::info,
        };
        return (lvl, &txt[cap.get(0).expect("matched log prefix").end()..]);
    }
    let low = txt.to_lowercase();
    let lvl = if ["error", "failed", "fatal"]
        .iter()
        .any(|word| low.contains(word))
    {
        lvl::err
    } else if low.contains("warn") {
        lvl::warn
    } else {
        lvl::info
    };
    (lvl, txt)
}

#[derive(Default)]
pub struct filt {
    srcs: Vec<src>,
    lvls: Vec<lvl>,
    terms: Vec<String>,
    nots: Vec<String>,
}

impl filt {
    pub fn parse(args: &[String]) -> Self {
        let mut f = Self::default();
        for arg in args.iter().map(|arg| arg.to_lowercase()) {
            match arg.as_str() {
                "daemon" => f.srcs.push(src::daemon),
                "xray" => f.srcs.push(src::xray),
                "sing-box" | "singbox" => f.srcs.push(src::sbox),
                "info" => f.lvls.push(lvl::info),
                "warn" => f.lvls.push(lvl::warn),
                "error" | "err" => f.lvls.push(lvl::err),
                _ => {
                    let neg = arg.trim_start_matches(['-', '!']);
                    if neg == arg {
                        f.terms.push(arg);
                    } else if !neg.is_empty() {
                        f.nots.push(neg.to_owned());
                    }
                }
            }
        }
        f
    }

    pub fn has(&self, ln: &line) -> bool {
        if (!self.srcs.is_empty() && !self.srcs.contains(&ln.src))
            || (!self.lvls.is_empty() && !self.lvls.contains(&ln.lvl))
        {
            return false;
        }
        let txt = format!("{} {} {}", ln.src.txt(), ln.lvl.txt(), ln.text).to_lowercase();
        self.terms.iter().all(|term| txt.contains(term))
            && self.nots.iter().all(|term| !txt.contains(term))
    }
}
