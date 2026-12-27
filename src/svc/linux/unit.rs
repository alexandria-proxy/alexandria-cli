use std::fs::{self, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

use tempfile::Builder;

use super::group;
use super::sock::ctl_uid;
use crate::svc::file::trusted;

pub(super) const unit_path: &str = "/etc/systemd/system/alexandria.service";
pub(super) const fw_path: &str = "/etc/systemd/system/alexandria-firewall.service";

pub(super) fn read_unit() -> io::Result<Option<String>> {
    read(unit_path)
}

pub(super) fn read(path: &str) -> io::Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(st) if st.is_file() && st.uid() == 0 && st.mode() & 0o022 == 0 => {
            fs::read_to_string(path).map(Some)
        }
        Ok(_) => Ok(Some(String::new())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

pub(super) fn ours(txt: &Option<String>) -> bool {
    txt.as_deref().is_some_and(our_unit)
}

pub(super) fn our_unit(txt: &str) -> bool {
    let uid = format!("Environment={ctl_uid}=");
    txt.lines().any(|ln| {
        ln.strip_prefix(&uid)
            .is_some_and(|uid| uid.parse::<u32>().is_ok())
    }) && txt
        .lines()
        .any(|ln| ln.starts_with("ExecStart=\"") && ln.ends_with("\" -daemon -service"))
        && txt.lines().any(|ln| ln == "RuntimeDirectory=alexandria")
}

pub(super) fn unit(exe: &Path, uid: u32) -> Result<String, String> {
    let exe = quote(exe)?;
    Ok(format!(
        "[Unit]\nDescription=Alexandria proxy\nAfter=alexandria-firewall.service\n\n\
[Service]\nType=notify\nNotifyAccess=main\nUser=root\nGroup={group}\nUMask=0077\n\
Environment={ctl_uid}={uid}\nUnsetEnvironment=ALEXANDRIA_DIR ALEXANDRIA_FIREWALL\n\
RuntimeDirectory=alexandria\nRuntimeDirectoryMode=0751\nRuntimeDirectoryPreserve=yes\n\
CacheDirectory=alexandria\nCacheDirectoryMode=0700\n\
ExecStart=\"{exe}\" -daemon -service\n\
KillMode=mixed\nTimeoutStartSec=15s\nRestart=on-failure\nRestartSec=1s\n\n\
[Install]\nWantedBy=multi-user.target\n"
    ))
}

pub(super) fn fw_unit(exe: &Path, uid: u32) -> Result<String, String> {
    let exe = quote(exe)?;
    Ok(format!(
        "[Unit]\nDescription=VPN traffic filter\nDefaultDependencies=no\n\
After=local-fs.target nftables.service firewalld.service\nWants=network-pre.target\n\
Before=network-pre.target NetworkManager.service systemd-networkd.service iwd.service dhcpcd.service networking.service\n\n\
[Service]\nType=notify\nNotifyAccess=main\nUser=root\nGroup={group}\nUMask=0077\n\
Environment={ctl_uid}={uid}\nEnvironment=ALEXANDRIA_FIREWALL=1\nUnsetEnvironment=ALEXANDRIA_DIR\n\
RuntimeDirectory=alexandria\nRuntimeDirectoryMode=0751\nRuntimeDirectoryPreserve=yes\n\
CacheDirectory=alexandria\nCacheDirectoryMode=0700\n\
ExecStart=\"{exe}\" -daemon -service\n\
KillMode=mixed\nTimeoutStartSec=15s\nRestart=on-failure\nRestartSec=1s\n\n\
[Install]\nWantedBy=multi-user.target\n\
RequiredBy=NetworkManager.service systemd-networkd.service iwd.service dhcpcd.service networking.service\n"
    ))
}

pub(super) fn our_fw(txt: &str) -> bool {
    txt.lines().any(|ln| ln == "Description=VPN traffic filter")
        && (fw_daemon(txt)
            || txt
                .lines()
                .any(|ln| ln.starts_with("ExecStart=\"") && ln.ends_with("\" -firewall")))
}

pub(super) fn fw_daemon(txt: &str) -> bool {
    our_unit(txt)
        && txt
            .lines()
            .any(|ln| ln == "Environment=ALEXANDRIA_FIREWALL=1")
}

pub(super) fn unit_uid(txt: &str) -> Option<u32> {
    let uid = format!("Environment={ctl_uid}=");
    txt.lines()
        .find_map(|ln| ln.strip_prefix(&uid)?.parse().ok())
}

fn quote(exe: &Path) -> Result<String, String> {
    let exe = exe
        .to_str()
        .filter(|txt| !txt.chars().any(char::is_control))
        .ok_or("invalid executable path for systemd")?;
    Ok(exe
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$"))
}

pub(super) fn write_unit(txt: &str) -> io::Result<()> {
    write(unit_path, txt)
}

pub(super) fn write(path: &str, txt: &str) -> io::Result<()> {
    put(path, txt, false)
}

pub(super) fn replace(path: &str, txt: &str) -> io::Result<()> {
    put(path, txt, true)
}

fn put(path: &str, txt: &str, replace: bool) -> io::Result<()> {
    let path = Path::new(path);
    let dir = path.parent().expect("systemd directory");
    trusted(dir)?;
    let mut fl = Builder::new()
        .permissions(Permissions::from_mode(0o644))
        .tempfile_in(dir)?;
    fl.write_all(txt.as_bytes())?;
    fl.as_file().sync_all()?;
    if replace {
        fl.persist(path)?;
    } else {
        fl.persist_noclobber(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::env;

    use super::*;
    use crate::svc::linux::{fw_name, name};

    #[test]
    fn svc_unit() {
        let txt = unit(Path::new("/usr/bin/true"), 1000).unwrap();
        assert!(our_unit(&txt));
        assert!(!our_unit(
            "[Service]\nExecStart=/usr/bin/alexandria-cli --daemon --service\n"
        ));
        assert!(!txt.lines().any(|ln| ln.starts_with('#')));
        assert!(!txt.contains("network-online.target"));
        assert!(txt.contains("Type=notify\n"));
        let fw = fw_unit(Path::new("/usr/bin/true"), 1000).unwrap();
        assert!(our_fw(&fw));
        assert!(fw.contains("Before=network-pre.target "));
        assert!(fw.contains("RequiredBy=NetworkManager.service systemd-networkd.service "));
        if let Some(bin) = env::var_os("ALEXANDRIA_SYSTEMD_VERIFY") {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(name);
            let fw_file = dir.path().join(fw_name);
            fs::write(&path, txt).unwrap();
            fs::write(&fw_file, fw).unwrap();
            let out = std::process::Command::new(bin)
                .args(["verify", "--man=no"])
                .arg(path)
                .arg(fw_file)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}
