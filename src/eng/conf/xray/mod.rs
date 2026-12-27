#[cfg(target_os = "linux")]
pub(crate) mod guard;
mod stream;

use std::net::IpAddr;
use std::time::Duration;

use serde_json::{Value, json};

use crate::cfg::cfg;
use crate::sub::link::{link, port, strval};

use self::stream::stream;

const loopback: &str = "127.0.0.1";
const frag_tag: &str = "fragment";
const metrics_in: &str = "metrics_in";
const metrics_out: &str = "metrics_out";
const user_lvl: u8 = 8;

pub async fn xray(
    raw: &str,
    cfg: &cfg,
    mport: Option<u16>,
    pin: bool,
) -> Result<Value, &'static str> {
    if raw.trim_start().starts_with('{') {
        return retune(raw, cfg, pin).await;
    }
    let ln = link::parse(raw)?;
    let mut ob = proxy(&ln);
    tune(&mut ob, cfg, pin).await?;

    let mut obs = vec![ob];
    if cfg.frag.on {
        obs.push(frag(cfg));
    }
    obs.push(json!({
        "tag": "direct", "protocol": "freedom",
        "settings": { "domainStrategy": xray_ip(cfg) },
    }));
    obs.push(json!({ "tag": "block", "protocol": "blackhole" }));

    let mut ins = vec![
        json!({
            "tag": "socks", "listen": loopback, "port": cfg.socks_port, "protocol": "socks",
            "settings": { "udp": true, "auth": "noauth" }, "sniffing": sniff(cfg)
        }),
        json!({
            "tag": "http", "listen": loopback, "port": cfg.socks_port + 1,
            "protocol": "http", "sniffing": sniff(cfg)
        }),
    ];
    let mut rules = Vec::new();
    let mut out = json!({ "log": { "loglevel": "warning" }, "outbounds": obs });
    if cfg.local_dns {
        out["dns"] = local_dns();
    }
    if let Some(port) = mport.filter(|&port| port != 0) {
        ins.push(json!({
            "tag": metrics_in, "listen": loopback, "port": port, "protocol": "dokodemo-door",
            "settings": { "address": loopback }
        }));
        rules.push(json!({ "inboundTag": [metrics_in], "outboundTag": metrics_out }));
        out["stats"] = json!({});
        out["metrics"] = json!({ "tag": metrics_out });
        out["policy"] = json!({
            "levels": {
                "0": { "statsUserUplink": true, "statsUserDownlink": true },
                "8": { "connIdle": 300, "downlinkOnly": 1, "handshake": 4, "uplinkOnly": 1 }
            },
            "system": {
                "statsInboundUplink": true, "statsInboundDownlink": true,
                "statsOutboundUplink": true, "statsOutboundDownlink": true
            }
        });
    }
    out["inbounds"] = json!(ins);
    out["routing"] = json!({ "domainStrategy": "IPIfNonMatch", "rules": rules });
    Ok(out)
}

async fn retune(raw: &str, cfg: &cfg, pin: bool) -> Result<Value, &'static str> {
    let val: Value = serde_json::from_str(raw).map_err(|_| "invalid Xray JSON")?;
    let Value::Object(mut obj) = val else {
        return Err("invalid Xray config");
    };
    if let Some(log) = obj.get_mut("log").and_then(Value::as_object_mut) {
        log.remove("access");
        log.remove("error");
    }
    if cfg.local_dns {
        obj.insert("dns".to_owned(), local_dns());
    } else if !cfg.json_dns {
        obj.remove("dns");
    }

    let mut obs = take_arr(&mut obj, "outbounds");
    obs.retain(|ob| ob["tag"].as_str() != Some(frag_tag));
    if let Some(ob) = obs.first_mut().filter(|ob| ob.is_object()) {
        tune(ob, cfg, pin).await?;
    }
    if cfg.frag.on {
        obs.push(frag(cfg));
    }
    obj.insert("outbounds".to_owned(), json!(obs));

    let mut ins = take_arr(&mut obj, "inbounds");
    for ib in &mut ins {
        let port = match strval(&ib["protocol"]) {
            "socks" => cfg.socks_port,
            "http" => cfg.socks_port + 1,
            _ => continue,
        };
        ib["listen"] = json!(loopback);
        ib["port"] = json!(port);
        ib["sniffing"] = sniff(cfg);
    }
    obj.insert("inbounds".to_owned(), json!(ins));
    Ok(Value::Object(obj))
}

fn take_arr(obj: &mut serde_json::Map<String, Value>, key: &str) -> Vec<Value> {
    if let Some(Value::Array(arr)) = obj.remove(key) {
        return arr;
    }
    Vec::new()
}

fn xray_ip(cfg: &cfg) -> &str {
    match cfg.prefer_ip.as_str() {
        "ipv4" => "UseIPv4",
        "ipv6" => "UseIPv6",
        _ => "UseIP",
    }
}

fn local_dns() -> Value {
    json!({ "servers": ["localhost"], "queryStrategy": "UseIP" })
}

fn sniff(cfg: &cfg) -> Value {
    json!({ "enabled": cfg.sniff, "destOverride": ["http", "tls", "quic"] })
}

fn frag(cfg: &cfg) -> Value {
    json!({
        "tag": frag_tag, "protocol": "freedom",
        "settings": {
            "domainStrategy": "AsIs",
            "fragment": {
                "packets": cfg.frag.packets, "length": cfg.frag.length,
                "interval": cfg.frag.interval
            }
        },
        "streamSettings": { "sockopt": { "tcpKeepAliveIdle": 100, "tcpNoDelay": true } }
    })
}

async fn tune(ob: &mut Value, cfg: &cfg, pin: bool) -> Result<(), &'static str> {
    let obj = ob.as_object_mut().expect("Xray outbound object");
    if cfg.mux {
        obj.insert(
            "mux".to_owned(),
            json!({
                "enabled": true, "concurrency": cfg.mux_conc, "xudpConcurrency": cfg.mux_conc
            }),
        );
    } else {
        obj.remove("mux");
    }

    let mut ss = take_obj(obj, "streamSettings");
    let mut sock = take_obj(&mut ss, "sockopt");
    if cfg.frag.on {
        sock.insert("dialerProxy".to_owned(), json!(frag_tag));
    } else {
        sock.remove("dialerProxy");
    }
    if !sock.is_empty() {
        ss.insert("sockopt".to_owned(), Value::Object(sock));
    }
    if !ss.is_empty() {
        obj.insert("streamSettings".to_owned(), Value::Object(ss));
    }
    if (pin || cfg.resolve_srv)
        && let Err(err) = pin_srv(ob, cfg).await
        && pin
    {
        return Err(err);
    }
    Ok(())
}

fn take_obj(obj: &mut serde_json::Map<String, Value>, key: &str) -> serde_json::Map<String, Value> {
    if let Some(Value::Object(obj)) = obj.remove(key) {
        return obj;
    }
    serde_json::Map::new()
}

async fn pin_srv(ob: &mut Value, cfg: &cfg) -> Result<(), &'static str> {
    let Some(settings) = ob.get_mut("settings").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let Some(ep) = ["vnext", "servers"].into_iter().find(|key| {
        settings
            .get(*key)
            .and_then(|val| val.get(0))
            .is_some_and(Value::is_object)
    }) else {
        return Ok(());
    };

    let ep = &mut settings.get_mut(ep).expect("outbound endpoint")[0];
    let host = strval(&ep["address"]);
    if host.is_empty() || host.parse::<IpAddr>().is_ok() {
        return Ok(());
    }
    let host = host.to_owned();
    let err = "can't resolve the server";
    let addrs = tokio::time::timeout(Duration::from_secs(4), tokio::net::lookup_host((&*host, 0)))
        .await
        .map_err(|_| err)?
        .map_err(|_| err)?;
    let addr = addrs
        .map(|addr| addr.ip())
        .find(|addr| match cfg.prefer_ip.as_str() {
            "ipv4" => addr.is_ipv4(),
            "ipv6" => addr.is_ipv6(),
            _ => true,
        })
        .ok_or(err)?;
    ep["address"] = json!(addr.to_string());

    if let Some(ss) = ob.get_mut("streamSettings").and_then(Value::as_object_mut) {
        let key = match ss.get("security").and_then(Value::as_str) {
            Some("tls") => "tlsSettings",
            Some("reality") => "realitySettings",
            _ => return Ok(()),
        };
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
    Ok(())
}

fn proxy(ln: &link) -> Value {
    let mut ob = json!({ "tag": "proxy", "protocol": ln.proto });
    let mut ep = json!({ "address": ln.host, "port": ln.port });
    let sec = match ln.proto {
        "vless" => {
            let mut user = json!({
                "id": ln.user, "encryption": def(ln.get("encryption"), "none"), "level": user_lvl
            });
            put(&mut user, "flow", ln.get("flow"));
            ep["users"] = json!([user]);
            ob["settings"] = json!({ "vnext": [ep] });
            "none"
        }
        "vmess" => {
            ep["users"] = json!([{
                "id": ln.user, "alterId": ln.aid, "security": def(&ln.scy, "auto"), "level": user_lvl
            }]);
            ob["settings"] = json!({ "vnext": [ep] });
            "none"
        }
        "trojan" => {
            ep["password"] = json!(ln.user);
            put(&mut ep, "flow", ln.get("flow"));
            ob["settings"] = json!({ "servers": [ep] });
            "tls"
        }
        "shadowsocks" => {
            ep["method"] = json!(ln.method);
            ep["password"] = json!(ln.pass);
            ob["settings"] = json!({ "servers": [ep] });
            return ob;
        }
        _ => unreachable!("supported protocols are selected by the link parser"),
    };
    ob["streamSettings"] = stream(ln, sec);
    ob
}

fn def<'a>(val: &'a str, fallback: &'a str) -> &'a str {
    if val.is_empty() { fallback } else { val }
}

fn put(obj: &mut Value, key: &str, val: &str) {
    if !val.is_empty() {
        obj[key] = json!(val);
    }
}

pub fn socks_port(xcfg: &Value) -> Option<u16> {
    let ins = xcfg["inbounds"].as_array()?;
    ins.iter()
        .filter(|ib| ib["protocol"] == "socks")
        .chain(ins)
        .map(|ib| port(&ib["port"]))
        .find(|&port| port != 0)
}

pub(crate) fn http_port(xcfg: &Value) -> Option<u16> {
    xcfg["inbounds"]
        .as_array()?
        .iter()
        .filter(|ib| ib["protocol"] == "http")
        .map(|ib| port(&ib["port"]))
        .find(|&port| port != 0)
}

pub fn metrics_port(xcfg: &Value) -> Option<u16> {
    let ins = xcfg["inbounds"].as_array()?;
    ins.iter()
        .filter(|ib| ib["tag"] == metrics_in)
        .map(|ib| port(&ib["port"]))
        .find(|&port| port != 0)
}
