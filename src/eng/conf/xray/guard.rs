use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use serde_json::{Value, json};

use super::{frag_tag, metrics_out, take_obj};
use crate::cfg::cfg;
use crate::net::guard::{ep, valid_addr};
use crate::sub::{link::port, sub_https};

const profile_err: &str = "kill switch: unsupported Xray outbound or routing";

pub(crate) async fn endpoints(
    val: &mut Value,
    cfg: &cfg,
    attempt: usize,
) -> Result<Vec<ep>, String> {
    let obs = val["outbounds"].as_array().ok_or(profile_err)?;
    let first = obs.first().ok_or(profile_err)?;
    if !proxy(first) || cfg.local_dns || val.get("dns").is_some() {
        return Err("kill switch: Xray requires a VPN outbound and tunnel-managed DNS".to_owned());
    }

    let mut tags = vec![metrics_out];
    for ob in obs {
        if proxy(ob) || ob["protocol"] == "blackhole" {
            if let Some(tag) = ob["tag"].as_str() {
                tags.push(tag);
            }
        } else if ob["protocol"] != "freedom"
            || (ob["tag"] == frag_tag && ob["settings"]["fragment"].is_null())
        {
            return Err(profile_err.to_owned());
        }
    }
    if val["routing"]["balancers"]
        .as_array()
        .is_some_and(|ls| !ls.is_empty())
        || val["routing"]["rules"].as_array().is_some_and(|rules| {
            rules.iter().any(|rule| {
                !rule["outboundTag"]
                    .as_str()
                    .is_some_and(|tag| tags.contains(&tag))
            })
        })
    {
        return Err(profile_err.to_owned());
    }
    let obs = val["outbounds"]
        .as_array_mut()
        .expect("validated outbounds");
    obs.retain(|ob| proxy(ob) || ob["protocol"] == "blackhole" || ob["tag"] == frag_tag);

    let mut eps = Vec::new();
    for ob in obs.iter_mut().filter(|ob| proxy(ob)) {
        let proto = ob["protocol"].as_str().ok_or(profile_err)?;
        let key = if matches!(proto, "vless" | "vmess") {
            "vnext"
        } else {
            "servers"
        };
        let ss = &ob["streamSettings"];
        if !ob["sendThrough"].is_null()
            || !ob["proxySettings"].is_null()
            || !ss["sockopt"]["interface"].is_null()
            || !ss["sockopt"]["mark"].is_null()
            || !ss["sockopt"]["customSockopt"].is_null()
            || ss["sockopt"]["dialerProxy"]
                .as_str()
                .is_some_and(|tag| tag != frag_tag)
            || ["xhttpSettings", "splithttpSettings"]
                .into_iter()
                .any(|key| {
                    !ss[key]["downloadSettings"].is_null()
                        || !ss[key]["extra"]["downloadSettings"].is_null()
                })
        {
            return Err(profile_err.to_owned());
        }
        let protos: &[&str] = match (proto, ss["network"].as_str().unwrap_or("tcp")) {
            ("shadowsocks", "tcp" | "raw") | (_, "xhttp" | "splithttp") => &["tcp", "udp"],
            (_, "kcp" | "mkcp" | "quic" | "hysteria2") => &["udp"],
            (_, "tcp" | "raw" | "ws" | "grpc" | "http" | "h2" | "httpupgrade") => &["tcp"],
            _ => return Err(profile_err.to_owned()),
        };
        let ls = ob["settings"][key].as_array_mut().ok_or(profile_err)?;
        if ls.is_empty() {
            return Err(profile_err.to_owned());
        }
        let mut host_hint = None;
        for dst in ls.iter_mut() {
            let host = dst["address"].as_str().ok_or(profile_err)?.to_owned();
            let port = port(&dst["port"]);
            if port == 0 {
                return Err(profile_err.to_owned());
            }
            let addr = match host.parse::<IpAddr>() {
                Ok(addr) if valid_addr(addr) => addr,
                Ok(_) => return Err("kill switch: invalid VPN endpoint address".to_owned()),
                Err(_) => {
                    if host_hint.as_ref().is_some_and(|hint| hint != &host) {
                        return Err(
                            "kill switch: multiple host names on one Xray outbound".to_owned()
                        );
                    }
                    host_hint = Some(host.clone());
                    let ips = sub_https::lookup(cfg, &host, Duration::from_secs(3))
                        .await
                        .map_err(|err| format!("kill switch: VPN endpoint DoH: {err}"))?;
                    let ips: Vec<_> = ips
                        .into_iter()
                        .filter(|ip| {
                            valid_addr(*ip)
                                && match cfg.prefer_ip.as_str() {
                                    "ipv4" => ip.is_ipv4(),
                                    "ipv6" => ip.is_ipv6(),
                                    _ => true,
                                }
                        })
                        .collect();
                    if ips.is_empty() {
                        return Err("kill switch: no usable VPN endpoint address".to_owned());
                    }
                    ips[attempt % ips.len()]
                }
            };
            dst["address"] = json!(addr.to_string());
            for proto in protos {
                let dst = ep {
                    addr: SocketAddr::new(addr, port),
                    proto,
                };
                if !eps.contains(&dst) {
                    eps.push(dst);
                }
            }
        }
        if let Some(host) = host_hint {
            names(ob, &host);
        }
    }
    Ok(eps)
}

fn proxy(ob: &Value) -> bool {
    matches!(
        ob["protocol"].as_str(),
        Some("vless" | "vmess" | "trojan" | "shadowsocks")
    )
}

fn names(ob: &mut Value, host: &str) {
    let Some(ss) = ob["streamSettings"].as_object_mut() else {
        return;
    };
    let keys = match ss.get("security").and_then(Value::as_str) {
        Some("tls") => Some("tlsSettings"),
        Some("reality") => Some("realitySettings"),
        _ => None,
    };
    if let Some(key) = keys {
        let mut sec = take_obj(ss, key);
        if sec
            .get("serverName")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            sec.insert("serverName".to_owned(), json!(host));
        }
        ss.insert(key.to_owned(), Value::Object(sec));
    }
    let key = match ss.get("network").and_then(Value::as_str) {
        Some("ws") => "wsSettings",
        Some("httpupgrade") => "httpupgradeSettings",
        Some("xhttp") => "xhttpSettings",
        Some("splithttp") => "splithttpSettings",
        _ => return,
    };
    let mut opt = take_obj(ss, key);
    if opt
        .get("host")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
        && opt
            .get("headers")
            .and_then(Value::as_object)
            .is_none_or(|hdrs| hdrs.keys().all(|name| !name.eq_ignore_ascii_case("host")))
    {
        opt.insert("host".to_owned(), json!(host));
    }
    ss.insert(key.to_owned(), Value::Object(opt));
}
