#[cfg(any(target_os = "freebsd", target_os = "macos"))]
pub(crate) use bsd::{ctl_uid, sock_acl};
#[cfg(target_os = "freebsd")]
pub use fbsd::run;
#[cfg(target_os = "freebsd")]
pub(crate) use fbsd::{check, ensure};
pub(crate) use file::trust_exe;
#[cfg(target_os = "linux")]
pub(crate) use linux::{check, ensure, fw_enabled, ready, sock_acl};
#[cfg(target_os = "linux")]
pub use linux::{firewall, run};
#[cfg(target_os = "macos")]
pub use mac::run;
#[cfg(target_os = "macos")]
pub(crate) use mac::{check, ensure};
pub use uninstall::uninstall;

pub async fn init_cfg(dir: &std::path::Path) -> Result<(), String> {
    if dir == crate::cfg::sys_dir() && unsafe { libc::geteuid() } == 0 {
        let _lock = admin::lock().map_err(|err| format!("service lock: {err}"))?;
        return file::init_cfg(dir, admin::caller().await?).map_err(|err| err.to_string());
    }
    crate::cfg::init(dir).map_err(|err| err.to_string())
}

mod admin;
#[cfg(any(target_os = "freebsd", target_os = "macos"))]
mod bsd;
#[cfg(target_os = "freebsd")]
mod fbsd;
mod file;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(any(test, target_os = "macos"))]
mod plist;
mod uninstall;

#[cfg(not(target_os = "linux"))]
pub fn firewall(_: &crate::ipc::dirs) -> std::io::Result<()> {
    Err(std::io::Error::other("kill switch requires Linux"))
}
