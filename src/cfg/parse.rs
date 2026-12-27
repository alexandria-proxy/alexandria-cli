use std::collections::HashSet;
use std::net::IpAddr;
use std::path::Path;

use reqwest::header::HeaderValue;
use url::{Host, Url};

use super::{cfg, doh_url_def, file_err, sort};

impl cfg {
    pub fn parse(path: &Path, data: &[u8]) -> Result<Self, file_err> {
        let mut cfg = Self::default();
        let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
        let mut keys = HashSet::new();
        let mut url_ln = 0;
        let mut ips_ln = 0;

        for (idx, ln) in data.split(|byte| *byte == b'\n').enumerate() {
            let num = idx + 1;
            let ln = std::str::from_utf8(ln)
                .map_err(|_| file_err::at(path, num, "expected UTF-8"))?
                .trim();
            if ln.is_empty() || ln.starts_with('#') {
                continue;
            }
            if ln.chars().any(|c| c.is_control() && c != '\t') {
                return Err(file_err::at(path, num, "unexpected control character"));
            }
            let (key, val) = ln
                .split_once('=')
                .ok_or_else(|| file_err::at(path, num, "expected key=value"))?;
            let key = key.trim();
            let val = val.trim();
            if !keys.insert(key) {
                return Err(file_err::at(path, num, "duplicate setting"));
            }
            if !key
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
                || key.is_empty()
            {
                return Err(file_err::at(
                    path,
                    num,
                    "expected a snake_case setting name",
                ));
            }
            let key_err = |msg| file_err::at(path, num, format!("{key}: {msg}"));

            match key {
                "doh_url" => url_ln = num,
                "doh_bootstrap" => ips_ln = num,
                _ => {}
            }
            cfg.set(key, val).map_err(key_err)?;
        }

        if ips_ln == 0 && cfg.doh_url.as_str() != doh_url_def {
            cfg.doh_ips.clear();
        }
        if cfg.doh_force
            && matches!(cfg.doh_url.host(), Some(Host::Domain(_)))
            && cfg.doh_ips.is_empty()
        {
            return Err(file_err::at(
                path,
                if ips_ln > 0 { ips_ln } else { url_ln },
                "doh_bootstrap: specify at least one IP address in strict DoH mode",
            ));
        }
        Ok(cfg)
    }

    fn set(&mut self, key: &str, val: &str) -> Result<(), &'static str> {
        match key {
            "mode" => self.mode = choice(val, &["proxy", "tun"], "expected proxy or tun")?,
            "kill_switch" => self.kill_switch = Some(boolval(val)?),
            "autostart" => self.autostart = boolval(val)?,
            "autoconn_fastest" => self.auto_fast = boolval(val)?,
            "sort" => self.sort = sort::parse(val).ok_or("expected default, ping or name")?,
            "socks_port" => self.socks_port = num(val, 1, 65534, "expected port 1-65534")?,
            "prefer_ip" => {
                self.prefer_ip = choice(
                    val,
                    &["auto", "ipv4", "ipv6"],
                    "expected auto, ipv4 or ipv6",
                )?;
            }
            "ping_proto" => {
                self.ping_proto = choice(val, &["tcp", "icmp"], "expected tcp or icmp")?
            }
            "frag" => self.frag.on = boolval(val)?,
            "frag_packets" => {
                self.frag.packets = choice(
                    val,
                    &["tlshello", "1-1", "1-3"],
                    "expected tlshello, 1-1 or 1-3",
                )?;
            }
            "frag_length" => self.frag.length = range(val)?,
            "frag_interval" => self.frag.interval = range(val)?,
            "mux" => self.mux = boolval(val)?,
            "mux_conc" => self.mux_conc = num(val, 1, 1024, "expected 1-1024")?,
            "sniff" => self.sniff = boolval(val)?,
            "sys_proxy" => self.sys_proxy = boolval(val)?,
            "dns_local" => self.local_dns = boolval(val)?,
            "dns_json" => self.json_dns = boolval(val)?,
            "dns_resolve" => self.resolve_srv = boolval(val)?,
            "subs_auto" => self.subs.auto = boolval(val)?,
            "subs_interval" => {
                self.subs.interval_h = num(
                    val.strip_suffix(['h', 'H']).unwrap_or(val),
                    1,
                    168,
                    "expected 1-168 hours",
                )?;
            }
            "subs_timeout" => {
                self.subs.tmo_s = num(
                    val.strip_suffix(['s', 'S']).unwrap_or(val),
                    1,
                    60,
                    "expected 1-60 seconds",
                )?;
            }
            "subs_hwid" => self.subs.hwid = boolval(val)?,
            "subs_hwid_os" => self.subs.hwid_os = hwid_hdr(val)?,
            "subs_hwid_model" => self.subs.hwid_model = hwid_hdr(val)?,
            "subs_ua" => self.subs.ua = val.to_owned(),
            "tun_stack" => {
                self.tun_stack = choice(
                    val,
                    &["mixed", "system", "gvisor"],
                    "expected mixed, system or gvisor",
                )?;
            }
            "tun_dns" => {
                self.tun_dns = if boolval(val) == Ok(false) {
                    None
                } else {
                    Some(val.parse().map_err(|_| "expected off or an IP address")?)
                };
            }
            "tun_config" => {
                self.tun_cfg = choice(val, &["default", "custom"], "expected default or custom")?;
            }
            "logs" => self.logs.on = boolval(val)?,
            "logs_daemon" => self.logs.daemon = boolval(val)?,
            "logs_xray" => self.logs.xray = boolval(val)?,
            "logs_singbox" => self.logs.sbox = boolval(val)?,
            "logs_max" => {
                self.logs.max_bytes = size(val).ok_or("expected a size like 200mb, or 0")?
            }
            "doh_url" => self.doh_url = doh_url(val)?,
            "doh_bootstrap" => self.doh_ips = ip_list(val)?,
            "use_doh_force" => self.doh_force = boolval(val)?,
            _ => return Err("unknown setting"),
        }
        Ok(())
    }
}

fn hwid_hdr(val: &str) -> Result<HeaderValue, &'static str> {
    if val.is_empty() || val.chars().any(char::is_control) {
        return Err("invalid device header value");
    }
    let mut hdr =
        HeaderValue::from_bytes(val.as_bytes()).map_err(|_| "invalid device header value")?;
    hdr.set_sensitive(true);
    Ok(hdr)
}

fn boolval(val: &str) -> Result<bool, &'static str> {
    match val.to_ascii_lowercase().as_str() {
        "true" | "on" | "yes" | "1" => Ok(true),
        "false" | "off" | "no" | "0" => Ok(false),
        _ => Err("expected true or false"),
    }
}

fn choice(val: &str, choices: &[&str], msg: &'static str) -> Result<String, &'static str> {
    let val = val.to_ascii_lowercase();
    choices.contains(&val.as_str()).then_some(val).ok_or(msg)
}

fn num(val: &str, low: u16, high: u16, msg: &'static str) -> Result<u16, &'static str> {
    val.parse()
        .ok()
        .filter(|n| (low..=high).contains(n))
        .ok_or(msg)
}

fn range(val: &str) -> Result<String, &'static str> {
    let valid = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if let Some((start, end)) = val.split_once('-') {
        if valid(start) && valid(end) {
            return Ok(val.to_owned());
        }
    } else if valid(val) {
        return Ok(val.to_owned());
    }
    Err("expected N or N-M")
}

fn size(val: &str) -> Option<u64> {
    let val = val.to_ascii_lowercase();
    if matches!(val.as_str(), "unlimited" | "off" | "none") {
        return Some(0);
    }
    let split = val
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(val.len());
    let amount: f64 = val[..split].parse().ok()?;
    let scale = match val[split..].trim() {
        "b" => 1,
        "k" | "kb" | "kib" => 1 << 10,
        "" | "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        "t" | "tb" | "tib" => 1_u64 << 40,
        _ => return None,
    };
    let bytes = amount * scale as f64;
    (bytes < (1_u64 << 63) as f64).then_some(bytes as u64)
}

fn doh_url(val: &str) -> Result<Url, &'static str> {
    let invalid = "expected an HTTPS URL without credentials or fragment";
    let url = Url::parse(val).map_err(|_| invalid)?;
    if url.scheme() != "https"
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid);
    }
    Ok(url)
}

pub(super) fn ip_list(val: &str) -> Result<Vec<IpAddr>, &'static str> {
    if val.is_empty() {
        return Ok(Vec::new());
    }
    val.split(',')
        .map(|part| {
            part.trim()
                .parse()
                .map_err(|_| "expected comma-separated IP addresses")
        })
        .collect()
}
