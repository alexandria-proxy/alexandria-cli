mod file;
mod parse;
pub mod route;

use std::net::IpAddr;

use reqwest::header::HeaderValue;
use url::Url;

use crate::sub::hwid;

pub(crate) use file::{alt, cfg_file, sys_dir};
pub use file::{dir, file_err, init};
use parse::ip_list;

const doh_url_def: &str = "https://cloudflare-dns.com/dns-query";
const doh_ips_def: &str = "1.1.1.1,1.0.0.1,2606:4700:4700::1111,2606:4700:4700::1001";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum sort {
    #[default]
    default,
    ping,
    name,
}

impl sort {
    pub fn parse(val: &str) -> Option<Self> {
        match val {
            "default" => Some(Self::default),
            "ping" => Some(Self::ping),
            "name" => Some(Self::name),
            _ => None,
        }
    }

    fn txt(self) -> &'static str {
        match self {
            Self::default => "default",
            Self::ping => "ping",
            Self::name => "name",
        }
    }
}

#[derive(Clone, Debug)]
pub struct frag {
    pub on: bool,
    pub packets: String,
    pub length: String,
    pub interval: String,
}

#[derive(Clone, Debug)]
pub struct subs {
    pub auto: bool,
    pub interval_h: u16,
    pub tmo_s: u16,
    pub hwid: bool,
    pub hwid_os: HeaderValue,
    pub hwid_model: HeaderValue,
    pub ua: String,
}

#[derive(Clone, Debug)]
pub struct logs {
    pub on: bool,
    pub daemon: bool,
    pub xray: bool,
    pub sbox: bool,
    pub max_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct cfg {
    pub mode: String,
    pub kill_switch: Option<bool>,
    pub autostart: bool,
    pub auto_fast: bool,
    pub sort: sort,
    pub socks_port: u16,
    pub prefer_ip: String,
    pub ping_proto: String,
    pub frag: frag,
    pub mux: bool,
    pub mux_conc: u16,
    pub sniff: bool,
    pub sys_proxy: bool,
    pub local_dns: bool,
    pub json_dns: bool,
    pub resolve_srv: bool,
    pub subs: subs,
    pub tun_stack: String,
    pub tun_dns: Option<IpAddr>,
    pub tun_cfg: String,
    pub logs: logs,
    pub doh_url: Url,
    pub doh_ips: Vec<IpAddr>,
    pub doh_force: bool,
}

impl Default for cfg {
    fn default() -> Self {
        Self {
            mode: "proxy".to_owned(),
            kill_switch: None,
            autostart: false,
            auto_fast: false,
            sort: sort::default,
            socks_port: 10808,
            prefer_ip: "auto".to_owned(),
            ping_proto: "tcp".to_owned(),
            frag: frag {
                on: false,
                packets: "tlshello".to_owned(),
                length: "10-20".to_owned(),
                interval: "10-20".to_owned(),
            },
            mux: false,
            mux_conc: 8,
            sniff: true,
            sys_proxy: false,
            local_dns: false,
            json_dns: false,
            resolve_srv: false,
            subs: subs {
                auto: false,
                interval_h: 1,
                tmo_s: 9,
                hwid: false,
                hwid_os: HeaderValue::from_static(hwid::dev_os()),
                hwid_model: HeaderValue::from_static("Alexandria"),
                ua: String::new(),
            },
            tun_stack: "mixed".to_owned(),
            tun_dns: Some(IpAddr::from([1, 1, 1, 1])),
            tun_cfg: "default".to_owned(),
            logs: logs {
                on: true,
                daemon: true,
                xray: true,
                sbox: true,
                max_bytes: 200 << 20,
            },
            doh_url: Url::parse(doh_url_def).expect("valid default DoH URL"),
            doh_ips: ip_list(doh_ips_def).expect("valid default bootstrap addresses"),
            doh_force: true,
        }
    }
}

impl cfg {
    pub(crate) fn guard(&self, sys: bool) -> bool {
        self.kill_switch.unwrap_or(sys && cfg!(target_os = "linux"))
    }
}
