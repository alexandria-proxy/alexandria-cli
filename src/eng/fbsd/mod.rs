pub(super) mod fib;

use std::ffi::{CStr, CString};
use std::io;
use std::mem::size_of_val;
use std::net::SocketAddr;

use getifs::ipnet::IpNet;
use serde_json::{Value, json};

use super::conf::split_route;
use crate::cfg::cfg;

const tun_tag: &str = "tun-in";
const dns_tag: &str = "dns-out";
const def_rts: [&str; 4] = ["0.0.0.0/1", "128.0.0.0/1", "::/1", "8000::/1"];

pub(super) fn chk_fib() -> Result<(), String> {
    let mut fibs: libc::c_int = 0;
    let mut len = size_of_val(&fibs);
    let res = unsafe {
        libc::sysctlbyname(
            c"net.fibs".as_ptr(),
            (&raw mut fibs).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if res != 0 {
        return Err(format!("net.fibs: {}", io::Error::last_os_error()));
    }
    if fibs < 2 {
        return Err("Xray TUN requires net.fibs=2 or higher in /boot/loader.conf".to_owned());
    }
    Ok(())
}

pub(super) fn if_idx(name: &CStr) -> u32 {
    unsafe { libc::if_nametoindex(name.as_ptr()) }
}

pub(super) fn tun_cfg(
    cfg: &cfg,
    socks: u16,
    custom: Option<Value>,
    bypass: &[String],
) -> Result<(CString, Vec<IpNet>, Value), String> {
    let name = (100..1000)
        .map(|idx| CString::new(format!("tun{idx}")).expect("TUN name"))
        .find(|name| if_idx(name) == 0)
        .ok_or("no available TUN interface")?;
    let name_txt = name.to_str().expect("ASCII TUN name");
    if let Some(mut val) = custom {
        let err = "tun.custom.json: expected one Xray TUN inbound with automatic routes";
        let ins = val["inbounds"].as_array_mut().ok_or(err)?;
        let mut tuns = ins.iter_mut().filter(|ib| ib["protocol"] == "tun");
        let tun = tuns.next().ok_or(err)?;
        if tuns.next().is_some() {
            return Err(err.to_owned());
        }
        let rts = tun["settings"]["autoSystemRoutingTable"]
            .as_array()
            .filter(|rts| !rts.is_empty())
            .ok_or(err)?;
        let nets = rts
            .iter()
            .map(|rt| rt.as_str()?.parse::<IpNet>().ok().map(|net| net.trunc()))
            .collect::<Option<Vec<_>>>()
            .ok_or("tun.custom.json: invalid Xray TUN route")?;
        tun["settings"]["name"] = json!(name_txt);
        tun["settings"]["autoOutboundsInterface"] = json!("auto");
        if !val["log"].is_object() {
            val["log"] = json!({});
        }
        if !matches!(
            val["log"]["loglevel"].as_str(),
            Some("debug" | "info" | "warning")
        ) {
            val["log"]["loglevel"] = json!("warning");
        }
        return Ok((name, nets, val));
    }

    let mut obs = vec![
        json!({
            "tag": "proxy", "protocol": "socks",
            "settings": { "servers": [{ "address": "127.0.0.1", "port": socks }] }
        }),
        json!({
            "tag": "direct", "protocol": "freedom",
            "settings": { "finalRules": [{ "action": "allow" }] }
        }),
    ];
    let mut rules = Vec::new();
    let mut dns = Value::Null;
    if let Some(addr) = cfg.tun_dns {
        let srv = SocketAddr::new(addr, 53);
        dns = json!({ "servers": [format!("tcp://{srv}")], "queryStrategy": "UseIP" });
        obs.push(json!({
            "tag": dns_tag, "protocol": "dns",
            "settings": { "address": addr.to_string(), "port": 53, "network": "tcp" }
        }));
        rules.push(json!({
            "type": "field", "inboundTag": [tun_tag], "ip": ["169.254.10.1/32"],
            "port": 53, "outboundTag": dns_tag
        }));
    }
    let (ips, hosts) = split_route(bypass);
    if !ips.is_empty() {
        rules.push(json!({ "type": "field", "ip": ips, "outboundTag": "direct" }));
    }
    if !hosts.is_empty() {
        let hosts: Vec<_> = hosts.iter().map(|host| format!("domain:{host}")).collect();
        rules.push(json!({ "type": "field", "domain": hosts, "outboundTag": "direct" }));
    }
    let mut val = json!({
        "log": { "loglevel": "warning" },
        "inbounds": [{
            "tag": tun_tag, "protocol": "tun",
            "settings": {
                "name": name_txt, "mtu": 1500, "gateway": ["169.254.10.1/30"],
                "autoSystemRoutingTable": def_rts, "autoOutboundsInterface": "auto",
                "autoSystemDnsToGateway": cfg.tun_dns.is_some()
            },
            "sniffing": { "enabled": true, "destOverride": ["http", "tls", "quic"], "routeOnly": true }
        }],
        "outbounds": obs,
        "routing": { "domainStrategy": "AsIs", "rules": rules }
    });
    if !dns.is_null() {
        val["dns"] = dns;
    }
    let nets = def_rts
        .iter()
        .map(|rt| rt.parse().expect("default TUN route"))
        .collect();
    Ok((name, nets, val))
}

pub(super) fn routed(name: &CStr, nets: &[IpNet]) -> io::Result<bool> {
    let idx = if_idx(name);
    if idx == 0 {
        return Ok(false);
    }
    let rts = getifs::route_table_by_filter(|rt| rt.index() == idx)?;
    Ok(nets
        .iter()
        .all(|net| rts.iter().any(|rt| rt.destination() == *net)))
}
