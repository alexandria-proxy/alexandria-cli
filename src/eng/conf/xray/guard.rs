use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use serde_json::{Value, json};

use super::{frag_tag, metrics_in, metrics_out, take_obj, xray_ip};
use crate::cfg::cfg;
use crate::net::guard::{addr_mark, direct_mark, doh, doh_dev, ep, valid_addr};
use crate::sub::{link::port, sub_https};

const profile_err: &str = "kill switch: unsupported Xray outbound or routing";

pub(crate) fn guard(
    val: &mut Value,
    cfg: &cfg,
    dns: &[IpAddr],
    probe: Option<u16>,
    tun: bool,
) -> Result<bool, String> {
    let obs = val["outbounds"].as_array().ok_or(profile_err)?;
    let first = obs.first().ok_or(profile_err)?;
    if !proxy(first) || (!cfg.local_dns && val.get("dns").is_some()) {
        return Err("kill switch: Xray requires a VPN outbound and managed DNS".to_owned());
    }
    let mut tags = vec![metrics_out];
    for ob in obs {
        if !(proxy(ob) || matches!(ob["protocol"].as_str(), Some("blackhole" | "freedom"))) {
            return Err(profile_err.to_owned());
        }
        if let Some(tag) = ob["tag"].as_str().filter(|tag| !tag.is_empty()) {
            if tags.contains(&tag) {
                return Err(profile_err.to_owned());
            }
            if tag != frag_tag {
                tags.push(tag);
            }
        }
    }
    if val.as_object().is_some_and(|obj| {
        obj.iter().any(|(key, val)| {
            [
                "api",
                "reverse",
                "observatory",
                "burstObservatory",
                "fakedns",
            ]
            .iter()
            .any(|name| key.eq_ignore_ascii_case(name))
                && !val.is_null()
        })
    }) || unsafe_opt(val)
        || val["routing"]["balancers"]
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
    let dup_vpn_tag = tags.contains(&"alexandria-vpn");
    let direct = val["routing"]["rules"].as_array().is_some_and(|rules| {
        rules.iter().any(|rule| {
            obs.iter()
                .any(|ob| ob["protocol"] == "freedom" && ob["tag"] == rule["outboundTag"])
        })
    });
    let ins = val["inbounds"].as_array_mut().ok_or(profile_err)?;
    let mut socks = false;
    for ib in ins.iter_mut() {
        match ib["protocol"].as_str() {
            Some("socks" | "http") if ib["listen"] == "127.0.0.1" => {
                socks |= ib["protocol"] == "socks";
                if ib["sniffing"]["enabled"] == true {
                    ib["sniffing"]["routeOnly"] = json!(true);
                }
            }
            Some("dokodemo-door") if ib["tag"] == metrics_in && ib["listen"] == "127.0.0.1" => {}
            _ => return Err("kill switch: Xray requires loopback proxy inbounds".to_owned()),
        }
    }
    if !socks {
        return Err("kill switch: Xray requires a loopback SOCKS inbound".to_owned());
    }
    if tun {
        tun_in(val)?;
    }
    if let Some(port) = probe {
        let tag = "alexandria-health";
        let ins = val["inbounds"].as_array_mut().expect("validated inbounds");
        if ins.iter().any(|ib| ib["tag"] == tag) {
            return Err(profile_err.to_owned());
        }
        ins.push(json!({
            "tag": tag, "listen": "127.0.0.1", "port": port, "protocol": "socks"
        }));
        let ob = &mut val["outbounds"][0];
        if ob["tag"].as_str().is_none_or(str::is_empty) {
            let tag = "alexandria-vpn";
            if dup_vpn_tag {
                return Err(profile_err.to_owned());
            }
            ob["tag"] = json!(tag);
        }
        let health = json!({ "inboundTag": [tag], "outboundTag": ob["tag"] });
        if val["routing"]["rules"].is_null() {
            val["routing"]["rules"] = json!([]);
        }
        val["routing"]["rules"]
            .as_array_mut()
            .ok_or(profile_err)?
            .insert(0, health);
    }
    if dns.is_empty() {
        val.as_object_mut().expect("Xray config").remove("dns");
    } else {
        let servers: Vec<_> = dns.iter().map(ToString::to_string).collect();
        val["dns"] = json!({ "servers": servers, "useSystemHosts": true });
    }
    let obs = val["outbounds"]
        .as_array_mut()
        .expect("validated outbounds");
    for ob in obs {
        if proxy(ob) && probe.is_none() {
            *ob = json!({ "protocol": "blackhole", "tag": ob["tag"] });
        } else if ob["protocol"] == "freedom" && ob["tag"] != frag_tag {
            if !ob["sendThrough"].is_null() || !ob["proxySettings"].is_null() {
                return Err(profile_err.to_owned());
            }
            let obj = ob.as_object_mut().ok_or(profile_err)?;
            let mut ss = take_obj(obj, "streamSettings");
            let mut opt = take_obj(&mut ss, "sockopt");
            let mut fs = take_obj(obj, "settings");
            if fs
                .get("redirect")
                .is_some_and(|val| !val.is_null() && val != "")
                || opt
                    .get("dialerProxy")
                    .is_some_and(|val| !val.is_null() && val != "")
            {
                return Err(profile_err.to_owned());
            }
            opt.insert("mark".to_owned(), json!(direct_mark as i32));
            if fs
                .get("domainStrategy")
                .and_then(Value::as_str)
                .is_none_or(|s| s.eq_ignore_ascii_case("AsIs"))
                && opt
                    .get("domainStrategy")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.eq_ignore_ascii_case("AsIs"))
            {
                fs.insert("domainStrategy".to_owned(), json!(xray_ip(cfg)));
            }
            ss.insert("sockopt".to_owned(), Value::Object(opt));
            ob["streamSettings"] = Value::Object(ss);
            ob["settings"] = Value::Object(fs);
        }
    }
    Ok(direct)
}

fn tun_in(val: &mut Value) -> Result<(), String> {
    let tag = "alexandria-tun";
    let ins = val["inbounds"].as_array_mut().expect("validated inbounds");
    if ins.iter().any(|ib| ib["tag"] == tag) {
        return Err(profile_err.to_owned());
    }
    let mut ib = ins
        .iter()
        .find(|ib| ib["protocol"] == "socks")
        .expect("validated SOCKS inbound")
        .clone();
    let src = ib["tag"].as_str().unwrap_or("").to_owned();
    ib["listen"] = json!(super::super::tun_host);
    ib["tag"] = json!(tag);
    let mut opts = take_obj(ib.as_object_mut().expect("SOCKS inbound"), "settings");
    opts.insert("udp".to_owned(), json!(true));
    opts.insert("ip".to_owned(), json!(super::super::tun_host));
    ib["settings"] = Value::Object(opts);
    ins.push(ib);
    if let Some(rules) = val["routing"]["rules"].as_array_mut() {
        for rule in rules {
            if let Some(tags) = rule.get_mut("inboundTag").and_then(Value::as_array_mut) {
                if tags.iter().any(|val| val == tag) {
                    return Err(profile_err.to_owned());
                }
                if tags.iter().any(|val| val == &src) {
                    tags.push(json!(tag));
                }
            }
        }
    }
    Ok(())
}

fn unsafe_opt(val: &Value) -> bool {
    match val {
        Value::Array(ls) => ls.iter().any(unsafe_opt),
        Value::Object(obj) => obj.iter().any(|(key, val)| {
            (key.eq_ignore_ascii_case("mark") && !val.is_null() && val.as_i64() != Some(0))
                || (["customSockopt", "script"]
                    .iter()
                    .any(|name| key.eq_ignore_ascii_case(name))
                    && !val.is_null())
                || unsafe_opt(val)
        }),
        _ => false,
    }
}

pub(crate) async fn endpoints(
    val: &mut Value,
    cfg: &cfg,
    attempt: usize,
) -> Result<Vec<ep>, String> {
    let obs = val["outbounds"].as_array_mut().ok_or(profile_err)?;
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
                    let ips = lookup(cfg, &host)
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
        mark_sock(ob, addr_mark)?;
        if let Some(host) = host_hint {
            names(ob, &host);
        }
    }
    if let Some(frag) = obs.iter_mut().find(|ob| ob["tag"] == frag_tag) {
        mark_sock(frag, addr_mark)?;
    }
    Ok(eps)
}

async fn lookup(cfg: &cfg, host: &str) -> Result<Vec<IpAddr>, String> {
    let mut err = "missing bootstrap addresses".to_owned();
    for ep in doh(cfg) {
        let addr = ep.addr.ip();
        let dev = match doh_dev(addr) {
            Ok(dev) => dev,
            Err(error) => {
                err = error.to_string();
                continue;
            }
        };
        match sub_https::lookup_via(cfg, host, Duration::from_secs(3), &dev, addr).await {
            Ok(ips) => return Ok(ips),
            Err(error) => err = error,
        }
    }
    Err(err)
}

fn mark_sock(ob: &mut Value, mark: u32) -> Result<(), String> {
    let obj = ob.as_object_mut().ok_or(profile_err)?;
    let mut ss = take_obj(obj, "streamSettings");
    let mut opt = take_obj(&mut ss, "sockopt");
    opt.insert("mark".to_owned(), json!(mark as i32));
    ss.insert("sockopt".to_owned(), Value::Object(opt));
    obj.insert("streamSettings".to_owned(), Value::Object(ss));
    Ok(())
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

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::process::Command;

    use super::*;

    #[test]
    fn direct_rules() {
        let rules = json!([
            { "type": "field", "domain": ["full:blocked.test"], "outboundTag": "block" },
            { "type": "field", "domain": ["domain:test", "regexp:^local\\."], "outboundTag": "direct" },
            { "type": "field", "ip": ["geoip:private"], "outboundTag": "direct" }
        ]);
        let val = json!({
            "inbounds": [{
                "tag": "socks", "listen": "127.0.0.1", "port": 1080, "protocol": "socks",
                "settings": { "udp": true }, "sniffing": { "enabled": true, "destOverride": ["http", "tls"] }
            }],
            "outbounds": [
                {"tag": "vpn", "protocol": "vless", "settings": {"vnext": [{
                    "address": "192.0.2.1", "port": 443, "users": [{"id": "00000000-0000-4000-8000-000000000001", "encryption": "none"}]
                }]}},
                {"tag": "direct", "protocol": "freedom"},
                {"tag": "block", "protocol": "blackhole"}
            ],
            "routing": { "domainStrategy": "IPIfNonMatch", "rules": rules }
        });
        for probe in [None, Some(1082)] {
            let mut cfg = val.clone();
            assert!(
                guard(
                    &mut cfg,
                    &super::cfg::default(),
                    &["192.168.58.2".parse().unwrap(), "fd00::53".parse().unwrap()],
                    probe,
                    true,
                )
                .unwrap()
            );
            assert_eq!(
                cfg["outbounds"][1]["streamSettings"]["sockopt"]["mark"],
                direct_mark as i32
            );
            assert_eq!(cfg["inbounds"][0]["sniffing"]["routeOnly"], true);
            assert_eq!(cfg["inbounds"][0]["listen"], "127.0.0.1");
            assert_eq!(cfg["inbounds"][1]["listen"], "::1");
            assert_eq!(cfg["dns"]["servers"], json!(["192.168.58.2", "fd00::53"]));
            if probe.is_some() {
                assert_eq!(cfg["routing"]["rules"][0]["outboundTag"], "vpn");
                assert_eq!(
                    &cfg["routing"]["rules"].as_array().unwrap()[1..],
                    rules.as_array().unwrap()
                );
                assert_eq!(cfg["outbounds"][0]["protocol"], "vless");
            } else {
                assert_eq!(cfg["routing"]["rules"], rules);
                assert_eq!(cfg["outbounds"][0]["protocol"], "blackhole");
            }
            if let Some(bin) = std::env::var_os("ALEXANDRIA_XRAY_VERIFY") {
                let mut fl = tempfile::Builder::new().suffix(".json").tempfile().unwrap();
                fl.write_all(serde_json::to_string(&cfg).unwrap().as_bytes())
                    .unwrap();
                let mut cmd = Command::new(&bin);
                if let Some(dir) = std::path::Path::new(&bin).parent() {
                    cmd.env("XRAY_LOCATION_ASSET", dir);
                }
                let out = cmd
                    .args(["run", "-test", "-c"])
                    .arg(fl.path())
                    .output()
                    .unwrap();
                assert!(
                    out.status.success(),
                    "{}",
                    String::from_utf8_lossy(&out.stdout)
                );
            }
        }
        let mut val = val;
        val["outbounds"][0]["streamSettings"]["sockopt"]["mark"] = json!(direct_mark as i32);
        assert!(guard(&mut val, &cfg::default(), &[], Some(1082), false).is_err());
    }

    #[test]
    fn tun_inbound_tag() {
        let mut val = json!({
            "inbounds": [{ "protocol": "socks", "tag": "client", "listen": "127.0.0.1", "port": 1080 }],
            "routing": { "rules": [
                { "inboundTag": ["client"], "outboundTag": "direct" },
                { "inboundTag": ["other"], "outboundTag": "vpn" }
            ]}
        });
        tun_in(&mut val).unwrap();
        assert_eq!(
            val["routing"]["rules"],
            json!([
                { "inboundTag": ["client", "alexandria-tun"], "outboundTag": "direct" },
                { "inboundTag": ["other"], "outboundTag": "vpn" }
            ])
        );
    }
}
