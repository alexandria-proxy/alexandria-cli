use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};

use tokio::net::UnixStream;
use tokio::time::timeout;

use super::frame::{conn_tmo, exchange};
use super::{call_err, dirs, req, resp};

pub(crate) fn chk_dir(dirs: &dirs, shared: bool) -> io::Result<()> {
    let st = fs::symlink_metadata(&dirs.run)?;
    let mode = st.permissions().mode() & 0o7777;
    let ok = if shared {
        dirs.sys && st.uid() == 0 && mode == 0o751
    } else {
        st.uid() == unsafe { libc::geteuid() } && mode == 0o700
    };
    if !st.is_dir() || !ok {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe runtime directory ownership or permissions",
        ));
    }
    Ok(())
}

pub(crate) async fn call(dirs: &dirs, req: req) -> Result<resp, call_err> {
    let path = dirs.sock();
    let st = fs::symlink_metadata(&dirs.run).map_err(conn_err)?;
    let shared = dirs.sys && st.uid() == 0 && st.mode() & 0o7777 == 0o751;
    chk_dir(dirs, shared).map_err(conn_err)?;
    let sock = fs::symlink_metadata(&path).map_err(conn_err)?;
    let uid_sock = cfg!(any(target_os = "freebsd", target_os = "macos")) && shared;
    let mode = if shared && !uid_sock { 0o660 } else { 0o600 };
    if !sock.file_type().is_socket()
        || (!uid_sock && sock.uid() != st.uid())
        || (shared && !uid_sock && sock.gid() != st.gid())
        || sock.mode() & 0o7777 != mode
    {
        return Err(call_err::io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe control socket ownership or permissions",
        )));
    }
    let io = timeout(conn_tmo, UnixStream::connect(path))
        .await
        .map_err(|_| call_err::io(io::Error::from(io::ErrorKind::TimedOut)))?
        .map_err(conn_err)?;
    if io.peer_cred().map_err(call_err::io)?.uid() != st.uid() {
        return Err(call_err::io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unexpected control peer user",
        )));
    }
    exchange(io, req).await
}

fn conn_err(err: io::Error) -> call_err {
    if matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    ) {
        call_err::down
    } else {
        call_err::io(err)
    }
}
