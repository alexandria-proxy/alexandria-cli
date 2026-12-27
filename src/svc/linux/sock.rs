use std::env;
use std::ffi::CString;
use std::fs::{self, Permissions};
use std::io;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::path::Path;

use crate::ipc::dirs;
use crate::svc::file::conf_dir;

pub(super) const ctl_uid: &str = "ALEXANDRIA_CTL_UID";

pub(crate) fn check(dirs: &dirs) -> io::Result<()> {
    if !dirs.sys || unsafe { libc::geteuid() } != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "service mode requires root and system directories",
        ));
    }
    let st = fs::symlink_metadata(&dirs.run)?;
    if st.gid() != unsafe { libc::getegid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unexpected service runtime group",
        ));
    }
    conf_dir(&dirs.cfg)
}

pub(crate) fn ready() -> io::Result<()> {
    let dst = env::var_os("NOTIFY_SOCKET").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "missing systemd notification socket",
        )
    })?;
    let addr = if let Some(raw) = dst.as_bytes().strip_prefix(b"@") {
        SocketAddr::from_abstract_name(raw)?
    } else {
        SocketAddr::from_pathname(dst)?
    };
    UnixDatagram::unbound()?.send_to_addr(b"READY=1", &addr)?;
    Ok(())
}

pub(crate) fn sock_acl(sock: &Path) -> io::Result<()> {
    let uid = env::var(ctl_uid)
        .ok()
        .and_then(|val| val.parse::<u32>().ok())
        .filter(|&uid| uid != u32::MAX)
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid service control UID")
        })?;
    fs::set_permissions(sock, Permissions::from_mode(0o660))?;
    if uid == 0 {
        return Ok(());
    }
    set_acl(sock, uid)
}

fn set_acl(sock: &Path, uid: u32) -> io::Result<()> {
    const user_obj: u16 = 0x01;
    const user: u16 = 0x02;
    const group_obj: u16 = 0x04;
    const mask: u16 = 0x10;
    const other: u16 = 0x20;
    const rw: u16 = 0o6;
    const na: u32 = u32::MAX;
    let mut acl = 2u32.to_le_bytes().to_vec();
    for (tag, perm, id) in [
        (user_obj, rw, na),
        (user, rw, uid),
        (group_obj, rw, na),
        (mask, rw, na),
        (other, 0, na),
    ] {
        acl.extend(tag.to_le_bytes());
        acl.extend(perm.to_le_bytes());
        acl.extend(id.to_le_bytes());
    }
    let path = CString::new(sock.as_os_str().as_bytes())?;
    let rc = unsafe {
        libc::setxattr(
            path.as_ptr(),
            c"system.posix_acl_access".as_ptr(),
            acl.as_ptr().cast(),
            acl.len(),
            0,
        )
    };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_acl() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.sock");
        let _ln = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let uid = unsafe { libc::geteuid() };
        if let Err(err) = set_acl(&path, uid) {
            assert_eq!(err.kind(), io::ErrorKind::Unsupported);
            return;
        }
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o660);
        let cpath = CString::new(path.as_os_str().as_bytes()).unwrap();
        let mut acl = [0u8; 64];
        let n = unsafe {
            libc::getxattr(
                cpath.as_ptr(),
                c"system.posix_acl_access".as_ptr(),
                acl.as_mut_ptr().cast(),
                acl.len(),
            )
        };
        assert_eq!(n, 44);
        assert_eq!(
            &acl[12..20],
            &[&[2, 0, 6, 0], uid.to_le_bytes().as_slice()].concat()
        );
        assert_eq!(&acl[36..40], &[0x20, 0, 0, 0]);
    }
}
