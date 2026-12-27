use serde_json::{Value, json};

use crate::cfg::cfg;

const loopback: &str = "127.0.0.1";

pub fn sbox(cfg: &cfg, socks: u16, bypass: &[String]) -> Value {
    build(cfg, socks, bypass, false)
}

#[cfg(target_os = "linux")]
pub(crate) fn guarded(cfg: &cfg, socks: u16, bypass: &[String]) -> Value {
    use crate::net::guard::{direct_mark, tun_name};

    let mut val = build(cfg, socks, bypass, true);
    val["inbounds"][0]["interface_name"] = json!(tun_name);
    val["inbounds"][0]["address"] = json!(["172.19.0.1/30", "fd8a:f05b:3be6::1/126"]);
    val["outbounds"][1]["routing_mark"] = json!(direct_mark);
    val["outbounds"][1]["domain_resolver"]["server"] = json!("dns-remote");
    let (_, hosts) = super::split_route(bypass);
    if !hosts.is_empty() {
        val["dns"]["servers"]
            .as_array_mut()
            .expect("DNS servers")
            .push(json!({
                "type": "fakeip", "tag": "dns-bypass",
                "inet4_range": "198.18.0.0/15", "inet6_range": "fd8a:f05b:3be6:1::/64"
            }));
        val["dns"]["rules"] = json!([{
            "domain_suffix": hosts, "query_type": ["A", "AAAA"], "action": "route", "server": "dns-bypass"
        }]);
    }
    val
}

fn build(cfg: &cfg, socks: u16, bypass: &[String], guarded: bool) -> Value {
    let ip = match cfg.prefer_ip.as_str() {
        "ipv4" => "ipv4_only",
        "ipv6" => "ipv6_only",
        _ => "prefer_ipv4",
    };
    let res = json!({ "server": "dns-local", "strategy": ip });
    let mut rules = if guarded {
        vec![
            json!({ "action": "sniff" }),
            json!({ "action": "hijack-dns", "protocol": "dns" }),
        ]
    } else {
        vec![json!({
            "outbound": "direct", "process_name": ["xray", "sing-box"]
        })]
    };

    let (cidrs, hosts) = super::split_route(bypass);
    if !cidrs.is_empty() {
        rules.push(json!({ "outbound": "direct", "ip_cidr": cidrs }));
    }
    if !hosts.is_empty() {
        rules.push(json!({ "outbound": "direct", "domain_suffix": hosts }));
    }
    if !guarded {
        rules.push(json!({ "action": "sniff" }));
    }

    let mut dns = vec![json!({ "type": "local", "tag": "dns-local" })];
    let dns_final = if let Some(addr) = cfg.tun_dns {
        dns.push(json!({
            "type": "tcp", "tag": "dns-remote", "server": addr.to_string(), "detour": "proxy"
        }));
        if !guarded {
            rules.push(json!({ "action": "hijack-dns", "protocol": "dns" }));
        }
        "dns-remote"
    } else {
        "dns-local"
    };

    json!({
        "log": { "level": "warn" },
        "inbounds": [{
            "type": "tun", "tag": "tun-in", "address": ["172.19.0.1/30"], "mtu": 1500,
            "auto_route": true, "strict_route": true, "stack": cfg.tun_stack
        }],
        "outbounds": [
            {
                "type": "socks", "tag": "proxy", "server": loopback, "server_port": socks,
                "udp_fragment": true, "domain_resolver": res
            },
            { "type": "direct", "tag": "direct", "domain_resolver": res }
        ],
        "route": { "auto_detect_interface": true, "final": "proxy", "rules": rules },
        "dns": { "servers": dns, "final": dns_final, "strategy": ip }
    })
}
