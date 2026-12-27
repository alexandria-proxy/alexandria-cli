use std::fmt::Write as _;
use std::fs;
use std::io::{self, Seek, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::cfg::cfg;

const table: &str = "alexandria";
const owner: &str = "alexandria kill switch";
const addr_mark: u32 = 0xa1730001;
const dns_mark: u32 = 0xa1730002;
pub(crate) const direct_mark: u32 = 0xa1730003;
pub(crate) const tun_name: &str = "alexandria-tun";
const tools: [&str; 2] = ["/usr/bin", "/usr/sbin"];
const rule_mark: &str = "0xa1730000/0xffff0000";
const rule_proto: &str = "243";
const rules: [(&str, &[&str]); 2] = [("8900", &["lookup", "main"]), ("8901", &["unreachable"])];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ep {
    pub addr: SocketAddr,
    pub proto: &'static str,
}

pub(crate) fn boot(on: bool) -> io::Result<()> {
    if !on {
        return clear();
    }
    block()?;
    let list = nft_list(&nft_bin()?, "flowtables")?;
    if list.iter().any(|obj| obj.get("flowtable").is_some()) {
        return Err(io::Error::other(
            "kill switch requires flow offload to be disabled",
        ));
    }
    Ok(())
}

pub(crate) fn block() -> io::Result<()> {
    install(&ruleset(None))
}

pub(crate) fn clear() -> io::Result<()> {
    let Some(nft) = bin("nft")? else {
        return Ok(());
    };
    if !installed(&nft)? {
        return Ok(());
    }
    if let Some(bin) = bin("ip")? {
        for fam in ["-4", "-6"] {
            for (pref, act) in rules {
                ip_rule(&bin, fam, pref, act, false)?;
            }
        }
    }
    run_nft(&nft, &format!("destroy table inet {table}\n"))
}

pub(crate) fn prep() -> io::Result<()> {
    let bin = bin("ip")?.ok_or_else(|| io::Error::other("kill switch requires iproute2"))?;
    for fam in ["-4", "-6"] {
        for (pref, act) in rules {
            ip_rule(&bin, fam, pref, act, true)?;
        }
    }
    Ok(())
}

pub(crate) fn allow(vpn: &[ep], dns: &[ep], uid: u32) -> io::Result<()> {
    let cgroup = fs::read_to_string("/proc/self/cgroup")?;
    let path = cgroup
        .lines()
        .find_map(|ln| ln.strip_prefix("0::/"))
        .filter(|path| !path.is_empty() && path.bytes().all(path_byte))
        .ok_or_else(|| io::Error::other("kill switch requires a dedicated cgroup v2 service"))?;
    let level = path.split('/').count();
    let scope = format!("socket cgroupv2 level {level} \"{path}\"");
    let mut batch = ruleset(Some((&scope, uid)));
    for (name, eps) in [("vpn", vpn), ("dns", dns)] {
        for ep in eps {
            let fam = if ep.addr.is_ipv4() { 4 } else { 6 };
            writeln!(
                batch,
                "add element inet {table} {name}{fam} {{ {} . {} . {} }}",
                ep.addr.ip(),
                ep.proto,
                ep.addr.port()
            )
            .expect("String write");
        }
    }
    install(&batch)
}

pub(crate) fn doh(cfg: &cfg) -> Vec<ep> {
    let port = cfg.doh_url.port_or_known_default().unwrap_or(443);
    let ips = match cfg.doh_url.host() {
        Some(url::Host::Ipv4(addr)) => vec![addr.into()],
        Some(url::Host::Ipv6(addr)) => vec![addr.into()],
        _ => cfg.doh_ips.clone(),
    };
    ips.into_iter()
        .filter(|addr| valid_addr(*addr))
        .map(|addr| ep {
            addr: SocketAddr::new(addr, port),
            proto: "tcp",
        })
        .collect()
}

pub(crate) fn valid_addr(addr: IpAddr) -> bool {
    !addr.is_unspecified()
        && !addr.is_loopback()
        && !addr.is_multicast()
        && match addr {
            IpAddr::V4(addr) => !addr.is_broadcast(),
            IpAddr::V6(addr) => addr.to_ipv4_mapped().is_none(),
        }
}

pub(crate) fn tun_idx() -> Option<u32> {
    let idx = unsafe { libc::if_nametoindex(c"alexandria-tun".as_ptr()) };
    (idx != 0).then_some(idx)
}

pub(crate) fn open(idx: u32, direct: bool) -> io::Result<()> {
    let batch = format!(
        "add element inet {table} tun_if {{ {idx} }}\n{}",
        if direct { lease_rules() } else { String::new() }
    );
    nft(&batch)
}

pub(crate) fn renew() -> io::Result<()> {
    nft(&lease_rules())
}

pub(crate) fn revoke() -> io::Result<()> {
    nft(&format!("flush set inet {table} alive\n"))
}

pub(crate) fn armed() -> io::Result<bool> {
    installed(&nft_bin()?)
}

fn lease_rules() -> String {
    format!(
        "flush set inet {table} alive\nadd element inet {table} alive {{ {direct_mark:#x} timeout 3s }}\n"
    )
}

fn path_byte(ch: u8) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, b'/' | b'.' | b'-' | b'_' | b'@')
}

fn ruleset(scope_uid: Option<(&str, u32)>) -> String {
    let mut out = format!(
        "destroy table inet {table}
add table inet {table} {{ comment \"{owner}\"; }}
add set inet {table} tun_if {{ type iface_index; }}
add set inet {table} alive {{ type mark; flags timeout; }}
add chain inet {table} route_out {{ type route hook output priority mangle; policy accept; }}
"
    );
    for (name, hook) in [
        ("rx", "input"),
        ("tx", "output"),
        ("transit", "forward"),
        ("eg", "postrouting"),
    ] {
        writeln!(
            out,
            "add chain inet {table} {name} {{ type filter hook {hook} priority 10; policy drop; }}"
        )
        .expect("String write");
        if name != "transit" {
            let iface = if name == "rx" { "iif" } else { "oif" };
            rule(&mut out, name, &format!("{iface}name \"lo\" accept"));
            rule(&mut out, name, &format!("{iface} @tun_if accept"));
        }
    }
    rule(&mut out, "transit", "oif @tun_if accept");
    rule(&mut out, "transit", "iif @tun_if accept");
    for (name, mark, skuid) in [
        ("vpn", addr_mark, scope_uid.map(|(_, uid)| uid)),
        ("dns", dns_mark, scope_uid.map(|_| 0)),
    ] {
        for (fam, proto) in [(4, "ip"), (6, "ip6")] {
            writeln!(
                out,
                "add set inet {table} {name}{fam} {{ type ipv{fam}_addr . inet_proto . inet_service; }}"
            )
            .expect("String write");
            if let (Some((scope, _)), Some(uid)) = (scope_uid, skuid) {
                let dst = format!("{proto} daddr . meta l4proto . th dport @{name}{fam}");
                let src = format!("{proto} saddr . meta l4proto . th sport @{name}{fam}");
                let sock = format!("meta skuid {uid} {scope}");
                rule(
                    &mut out,
                    "route_out",
                    &format!("meta l4proto {{ tcp, udp }} {dst} {sock} meta mark set {mark:#x}"),
                );
                rule(
                    &mut out,
                    "tx",
                    &format!(
                        "meta l4proto {{ tcp, udp }} {dst} {sock} meta mark {mark:#x} ct mark set {mark:#x} accept"
                    ),
                );
                rule(
                    &mut out,
                    "eg",
                    &format!(
                        "meta l4proto {{ tcp, udp }} {dst} meta mark {mark:#x} ct mark {mark:#x} accept"
                    ),
                );
                rule(
                    &mut out,
                    "rx",
                    &format!(
                        "meta l4proto {{ tcp, udp }} {src} ct direction reply ct mark {mark:#x} accept"
                    ),
                );
            }
        }
    }
    if let Some((scope, _)) = scope_uid {
        rule(
            &mut out,
            "tx",
            &format!("meta skuid 0 {scope} meta mark @alive ct mark set {direct_mark:#x} accept"),
        );
        rule(
            &mut out,
            "eg",
            &format!("meta mark @alive ct mark {direct_mark:#x} accept"),
        );
        rule(&mut out, "rx", "ct direction reply ct mark @alive accept");
        rule(
            &mut out,
            "rx",
            &format!(
                "meta l4proto {{ {}, {} }} ct state related ct mark {{ {addr_mark:#x}, {dns_mark:#x} }} accept",
                libc::IPPROTO_ICMP,
                libc::IPPROTO_ICMPV6,
            ),
        );
    }
    for (chain, port, port6, nd) in [
        (
            "rx",
            "67 udp dport 68",
            "547 udp dport 546",
            "nd-router-advert, nd-neighbor-solicit, nd-neighbor-advert",
        ),
        (
            "tx",
            "68 udp dport 67",
            "546 udp dport 547",
            "nd-router-solicit, nd-neighbor-solicit, nd-neighbor-advert",
        ),
        (
            "eg",
            "68 udp dport 67",
            "546 udp dport 547",
            "nd-router-solicit, nd-neighbor-solicit, nd-neighbor-advert",
        ),
    ] {
        rule(
            &mut out,
            chain,
            &format!("meta nfproto ipv4 udp sport {port} accept"),
        );
        rule(
            &mut out,
            chain,
            &format!("meta nfproto ipv6 udp sport {port6} accept"),
        );
        rule(
            &mut out,
            chain,
            &format!("ip6 hoplimit 255 icmpv6 type {{ {nd} }} accept"),
        );
    }
    out
}

fn rule(out: &mut String, chain: &str, body: &str) {
    writeln!(out, "add rule inet {table} {chain} {body}").expect("String write");
}

fn ip_rule(bin: &Path, fam: &str, pref: &str, act: &[&str], on: bool) -> io::Result<()> {
    let data = output(Command::new(bin).args([fam, "-j", "rule", "show", "pref", pref]))?;
    let list: Vec<Value> = serde_json::from_slice(&data)?;
    let ours = list
        .iter()
        .filter(|val| {
            val["fwmark"] == "0xa1730000"
                && val["fwmask"] == "0xffff0000"
                && val["protocol"] == rule_proto
                && val["src"] == "all"
                && if let [_, name] = act {
                    val["table"] == *name
                } else {
                    val["action"] == act[0]
                }
        })
        .count();
    if on && list.len() != ours {
        return Err(io::Error::other(format!(
            "kill switch: routing priority {pref} is already in use"
        )));
    }
    let n = if on { usize::from(ours == 0) } else { ours };
    for _ in 0..n {
        output(
            Command::new(bin)
                .args([
                    fam,
                    "rule",
                    if on { "add" } else { "del" },
                    "pref",
                    pref,
                    "fwmark",
                    rule_mark,
                ])
                .args(act)
                .args(["protocol", rule_proto]),
        )?;
    }
    Ok(())
}

fn bin(name: &str) -> io::Result<Option<PathBuf>> {
    for dir in tools {
        match crate::svc::trust_exe(&Path::new(dir).join(name)) {
            Ok(path) => return Ok(Some(path)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Ok(None)
}

fn nft(batch: &str) -> io::Result<()> {
    run_nft(&nft_bin()?, batch)
}

fn nft_bin() -> io::Result<PathBuf> {
    bin("nft")?.ok_or_else(|| io::Error::other("kill switch requires nftables"))
}

fn nft_list(bin: &Path, what: &str) -> io::Result<Vec<Value>> {
    #[derive(serde::Deserialize)]
    struct list {
        nftables: Vec<Value>,
    }
    let data = output(Command::new(bin).args(["-j", "list", what]))?;
    Ok(serde_json::from_slice::<list>(&data)?.nftables)
}

fn installed(bin: &Path) -> io::Result<bool> {
    let list = nft_list(bin, "tables")?;
    let obj = list
        .iter()
        .map(|obj| &obj["table"])
        .find(|obj| obj["family"] == "inet" && obj["name"] == table);
    match obj {
        Some(obj) if obj["comment"] == owner => Ok(true),
        Some(_) => Err(io::Error::other(format!(
            "nftables table {table} is already in use"
        ))),
        None => Ok(false),
    }
}

fn install(batch: &str) -> io::Result<()> {
    let bin = nft_bin()?;
    installed(&bin)?;
    run_nft(&bin, batch)
}

fn run_nft(bin: &Path, batch: &str) -> io::Result<()> {
    let mut fd = tempfile::tempfile()?;
    fd.write_all(batch.as_bytes())?;
    fd.rewind()?;
    output(Command::new(bin).args(["-f", "-"]).stdin(Stdio::from(fd))).map(|_| ())
}

fn output(cmd: &mut Command) -> io::Result<Vec<u8>> {
    let res = cmd.output()?;
    if res.status.success() {
        Ok(res.stdout)
    } else {
        let err = String::from_utf8_lossy(&res.stderr);
        let msg = err
            .lines()
            .find(|ln| !ln.trim().is_empty())
            .map_or_else(|| res.status.to_string(), |ln| ln.trim().to_owned());
        Err(io::Error::other(format!(
            "kill switch: {}: {msg}",
            cmd.get_program().to_string_lossy(),
        )))
    }
}
