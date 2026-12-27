use std::collections::HashMap;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use percent_encoding::percent_decode_str;
use serde_json::Value;
use url::{Host, Url};

pub struct link {
    pub proto: &'static str,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub method: String,
    pub pass: String,
    pub aid: i64,
    pub scy: String,
    q: HashMap<String, String>,
}

impl link {
    fn new(proto: &'static str, host: String, port: u16) -> Self {
        Self {
            proto,
            name: host.clone(),
            host,
            port,
            user: String::new(),
            method: String::new(),
            pass: String::new(),
            aid: 0,
            scy: String::new(),
            q: HashMap::new(),
        }
    }

    pub fn parse(raw: &str) -> Result<Self, &'static str> {
        let raw = raw.trim();
        let (scheme, rest) = raw.split_once("://").unwrap_or(("", ""));
        match scheme {
            "vless" => parse_url(raw, "vless", "invalid VLESS link"),
            "trojan" => parse_url(raw, "trojan", "invalid Trojan link"),
            "vmess" => parse_vmess(rest),
            "ss" => parse_ss(rest),
            _ => Err("unsupported share-link protocol"),
        }
    }

    pub fn get(&self, key: &str) -> &str {
        self.q.get(key).map_or("", String::as_str)
    }

    pub fn label(&self) -> String {
        label(self.proto, self.get("type"), self.get("security"))
    }
}

pub fn label(proto: &str, net: &str, sec: &str) -> String {
    let mut tag = proto.to_ascii_lowercase();
    if !net.is_empty() {
        tag.push_str(" / ");
        tag.push_str(&norm_net(net));
    }
    if !sec.is_empty() && sec != "none" {
        tag.push_str(" / ");
        tag.push_str(&sec.to_ascii_lowercase());
    }
    tag
}

pub fn norm_net(net: &str) -> String {
    let net = net.to_ascii_lowercase();
    match net.as_str() {
        "h2" | "h3" => "http".to_owned(),
        "splithttp" => "xhttp".to_owned(),
        "raw" => "tcp".to_owned(),
        _ => net,
    }
}

fn host(url: &Url) -> Option<String> {
    match url.host()? {
        Host::Domain(name) => Some(name.to_owned()),
        Host::Ipv4(addr) => Some(addr.to_string()),
        Host::Ipv6(addr) => Some(addr.to_string()),
    }
}

fn pct(raw: &str) -> String {
    percent_decode_str(raw).decode_utf8_lossy().into_owned()
}

fn parse_url(raw: &str, proto: &'static str, err: &'static str) -> Result<link, &'static str> {
    let url = Url::parse(raw).map_err(|_| err)?;
    let mut ln = link::new(proto, host(&url).ok_or(err)?, url.port().unwrap_or(0));
    if let Some(name) = url.fragment().filter(|name| !name.is_empty()) {
        ln.name = pct(name);
    }
    ln.user = pct(url.username());
    for (key, val) in url.query_pairs() {
        ln.q.entry(key.into_owned())
            .or_insert_with(|| val.into_owned());
    }
    Ok(ln)
}

fn parse_vmess(raw: &str) -> Result<link, &'static str> {
    let txt = b64(raw).ok_or("invalid VMess link")?;
    let json: Value = serde_json::from_str(&txt).map_err(|_| "invalid VMess JSON")?;
    let host = strval(&json["add"]);
    if host.is_empty() {
        return Err("invalid VMess JSON");
    }

    let mut ln = link::new("vmess", host.to_owned(), port(&json["port"]));
    let name = strval(&json["ps"]);
    if !name.is_empty() {
        ln.name = name.to_owned();
    }
    ln.user = strval(&json["id"]).to_owned();
    ln.aid = intval(&json["aid"]);
    ln.scy = strval(&json["scy"]).to_owned();
    for (dst, src) in [
        ("type", "net"),
        ("security", "tls"),
        ("headerType", "type"),
        ("host", "host"),
        ("path", "path"),
        ("sni", "sni"),
        ("alpn", "alpn"),
        ("fp", "fp"),
    ] {
        ln.q.insert(dst.to_owned(), strval(&json[src]).to_owned());
    }
    Ok(ln)
}

fn parse_ss(raw: &str) -> Result<link, &'static str> {
    let err = "invalid Shadowsocks link";
    let (body, name) = raw.split_once('#').unwrap_or((raw, ""));
    let dec;
    let (auth, addr) = if let Some((auth, addr)) = body.rsplit_once('@') {
        dec = b64(auth);
        (
            dec.as_deref()
                .filter(|txt| txt.contains(':'))
                .unwrap_or(auth),
            addr,
        )
    } else {
        dec = b64(body.split('?').next().unwrap_or(body));
        dec.as_deref()
            .and_then(|txt| txt.rsplit_once('@'))
            .ok_or(err)?
    };
    let (method, pass) = auth.split_once(':').unwrap_or((auth, ""));
    let addr = addr.split('?').next().unwrap_or(addr);
    let url = Url::parse(&format!("ss://{addr}")).map_err(|_| err)?;
    let mut ln = link::new(
        "shadowsocks",
        host(&url).ok_or(err)?,
        url.port().unwrap_or(0),
    );
    if !name.is_empty() {
        ln.name = pct(name);
    }
    ln.method = method.to_owned();
    ln.pass = pass.to_owned();
    Ok(ln)
}

pub(crate) fn strval(val: &Value) -> &str {
    val.as_str().unwrap_or("")
}

pub(crate) fn port(val: &Value) -> u16 {
    u16::try_from(intval(val)).unwrap_or(0)
}

fn intval(val: &Value) -> i64 {
    match val {
        Value::String(txt) => txt.parse().unwrap_or(0),
        Value::Number(num) => num
            .as_i64()
            .unwrap_or_else(|| num.as_f64().unwrap_or(0.0) as i64),
        _ => 0,
    }
}

pub(crate) fn b64(raw: &str) -> Option<String> {
    let txt: String = raw
        .chars()
        .filter(|ch| !matches!(ch, '\n' | '\r' | ' ' | '\t'))
        .collect();
    [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
        .iter()
        .find_map(|enc| String::from_utf8(enc.decode(&txt).ok()?).ok())
}
