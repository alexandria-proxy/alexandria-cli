use std::fmt::Write as _;
use std::sync::LazyLock;

use reqwest::header::{HeaderMap, HeaderValue};
use sha2::{Digest, Sha256};

use crate::cfg::subs;

const hwid_hdr: &str = "x-hwid";
const os_hdr: &str = "x-device-os";
const model_hdr: &str = "x-device-model";

static id: LazyLock<HeaderValue> = LazyLock::new(|| {
    let raw = mach_id()
        .or_else(mac_list)
        .or_else(|| {
            hostname::get()
                .ok()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    let mut sha = Sha256::new();
    sha.update(b"alexandria:");
    sha.update(raw.trim().to_lowercase());
    let sum = sha.finalize();
    let mut hex = String::with_capacity(32);
    for byte in &sum[..16] {
        write!(hex, "{byte:02x}").expect("write HWID into string");
    }
    HeaderValue::from_str(&hex).expect("hex HWID")
});

pub(crate) fn add(hdrs: &mut HeaderMap, opts: &subs) {
    for key in [hwid_hdr, os_hdr, model_hdr] {
        hdrs.remove(key);
    }
    if opts.hwid {
        let mut val = id.clone();
        val.set_sensitive(true);
        hdrs.insert(hwid_hdr, val);
        hdrs.insert(os_hdr, opts.hwid_os.clone());
        hdrs.insert(model_hdr, opts.hwid_model.clone());
    }
}

pub(crate) fn dev_os() -> &'static str {
    match std::env::consts::OS {
        "linux" => "Linux",
        "freebsd" => "FreeBSD",
        "macos" => "MacOS",
        _ => unreachable!("unsupported operating system"),
    }
}

#[cfg(target_os = "linux")]
fn mach_id() -> Option<String> {
    [
        "/etc/machine-id",
        "/var/lib/dbus/machine-id",
        "/sys/class/dmi/id/product_uuid",
        "/sys/class/dmi/id/board_serial",
    ]
    .into_iter()
    .find_map(|path| {
        let raw = std::fs::read_to_string(path).ok()?;
        let val = raw.trim();
        (!matches!(val, "" | "None" | "0")).then(|| val.to_owned())
    })
}

#[cfg(target_os = "macos")]
fn mach_id() -> Option<String> {
    let out = std::process::Command::new("/usr/sbin/ioreg")
        .args(["-rd1", "-c", "IOPlatformExpertDevice"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    std::str::from_utf8(&out.stdout)
        .ok()?
        .lines()
        .find_map(|ln| {
            let (key, val) = ln.split_once('=')?;
            let val = val.trim().trim_matches('"');
            (key.contains("IOPlatformUUID") && !val.is_empty()).then(|| val.to_owned())
        })
}

#[cfg(target_os = "freebsd")]
fn mach_id() -> Option<String> {
    None
}

fn mac_list() -> Option<String> {
    const virt: &[&str] = &[
        "docker", "br-", "virbr", "veth", "vmnet", "vboxnet", "tun", "tap", "wg", "utun", "zt",
        "ham", "lo",
    ];
    let mut macs: Vec<_> = getifs::interfaces()
        .ok()?
        .into_iter()
        .filter(|iface| {
            let name = iface.name().to_lowercase();
            !iface.flags().contains(getifs::Flags::LOOPBACK)
                && !virt.iter().any(|pfx| name.starts_with(pfx))
        })
        .filter_map(|iface| iface.hardware_addr().map(mac_txt))
        .collect();
    macs.sort_unstable();
    (!macs.is_empty()).then(|| macs.join(","))
}

fn mac_txt(addr: &getifs::HardwareAddr) -> String {
    let mut txt = String::new();
    for (idx, byte) in addr.as_bytes().iter().enumerate() {
        if idx != 0 {
            txt.push(':');
        }
        write!(txt, "{byte:02x}").expect("write MAC into string");
    }
    txt
}
