use std::env;
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{PermissionsExt, chown};
use std::path::Path;

pub(super) const uid_key: &str = "ALEXANDRIA_CTL_UID";

pub(crate) fn ctl_uid() -> io::Result<u32> {
    env::var(uid_key)
        .ok()
        .and_then(|val| val.parse::<u32>().ok())
        .filter(|&uid| uid != u32::MAX)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid service control UID"))
}

pub(crate) fn sock_acl(sock: &Path) -> io::Result<()> {
    fs::set_permissions(sock, Permissions::from_mode(0o600))?;
    chown(sock, Some(ctl_uid()?), None)
}
