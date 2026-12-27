mod sbox;
mod xray;

use std::net::IpAddr;

#[cfg(target_os = "linux")]
const tun_host: &str = "::1";

#[cfg(target_os = "linux")]
pub(crate) use sbox::guarded;
pub use sbox::sbox;
#[cfg(target_os = "linux")]
pub(crate) use xray::guard::{endpoints, guard};
pub(crate) use xray::http_port;
pub use xray::{metrics_port, socks_port, xray};

pub(crate) fn split_route(bypass: &[String]) -> (Vec<String>, Vec<String>) {
    let (mut cidrs, mut hosts) = (Vec::new(), Vec::new());
    for val in bypass.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if let Ok(addr) = val.parse::<IpAddr>() {
            let bits = if addr.is_ipv4() { 32 } else { 128 };
            cidrs.push(format!("{addr}/{bits}"));
        } else if val.contains('/') {
            cidrs.push(val.to_owned());
        } else {
            hosts.push(val.to_owned());
        }
    }
    (cidrs, hosts)
}
