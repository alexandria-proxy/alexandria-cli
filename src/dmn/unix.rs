use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::UnixListener;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::interval;

use super::peer::{peer_max, serve};
use super::{state::state, stop};
use crate::cfg::cfg;
use crate::diag::lvl;
use crate::ipc::{self, dirs};
use crate::net;

pub async fn run(dirs: dirs, boot: bool, svc: bool) -> io::Result<()> {
    if svc {
        crate::svc::check(&dirs)?;
    } else {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dirs.run)?;
    }
    ipc::chk_dir(&dirs, svc)?;
    let _lock = lock(&dirs.run)?;
    let cfg = cfg::load(&dirs.cfg).map_err(io::Error::other)?;
    let guarded = cfg.guard(dirs.sys);
    if guarded && !(cfg!(target_os = "linux") && svc && dirs.sys) {
        return Err(io::Error::other(
            "kill switch requires the Linux system service",
        ));
    }
    #[cfg(target_os = "linux")]
    if svc {
        net::guard::boot(guarded)?;
        if guarded {
            net::guard::prep()?;
        }
    }
    let boot = boot || cfg.autostart;
    let path = dirs.sock();
    clear_sock(&path)?;
    let ln = UnixListener::bind(&path)?;
    let _sock = sock(path);
    #[cfg(any(target_os = "freebsd", target_os = "macos"))]
    let uid = if svc {
        Some(crate::svc::ctl_uid()?)
    } else {
        None
    };
    if svc {
        crate::svc::sock_acl(&_sock.0)?;
        #[cfg(target_os = "linux")]
        crate::svc::ready()?;
    } else {
        fs::set_permissions(&_sock.0, fs::Permissions::from_mode(0o600))?;
    }

    let st = Arc::new(state::new(dirs, cfg, boot, guarded));
    let stop = stop();
    tokio::pin!(stop);
    let mut tasks = JoinSet::new();
    let mut tick = interval(Duration::from_secs(1));
    let mut watch = JoinSet::new();
    let (net_tx, mut net_rx) = watch::channel(false);
    let mut net_task = tokio::spawn(net::watch(net_tx, boot));
    let mut net_on = true;
    let mut net_open = true;
    let mut auto = JoinSet::new();
    let res = loop {
        tokio::select! {
            err = &mut stop => {
                break err;
            }
            res = ln.accept(), if tasks.len() < peer_max => {
                let (mut io, _) = match res {
                    Ok(io) => io,
                    Err(err) => break Err(err),
                };
                #[cfg(any(target_os = "freebsd", target_os = "macos"))]
                if uid.is_some_and(|uid| !io.peer_cred().is_ok_and(|peer| peer.uid() == 0 || peer.uid() == uid)) {
                    continue;
                }
                let st = Arc::clone(&st);
                tasks.spawn(async move { serve(&mut io, &st).await });
            }
            _ = tasks.join_next(), if !tasks.is_empty() => {}
            _ = tick.tick(), if watch.is_empty() => {
                let st = Arc::clone(&st);
                watch.spawn(async move { st.tick().await });
            }
            _ = watch.join_next(), if !watch.is_empty() => {}
            chg = net_rx.changed(), if net_open => {
                net_open = chg.is_ok();
                if net_open {
                    let ready = *net_rx.borrow_and_update();
                    let st = Arc::clone(&st);
                    auto.spawn(async move { st.net(ready).await });
                }
            }
            res = &mut net_task, if net_on => {
                net_on = false;
                if let Ok(Err(err)) = res {
                    st.log(lvl::warn, &format!("network monitor: {err}")).await;
                }
            }
            _ = auto.join_next(), if !auto.is_empty() => {}
        }
    };
    st.close();
    net_task.abort();
    watch.shutdown().await;
    auto.shutdown().await;
    st.stop().await;
    tasks.shutdown().await;
    res
}

fn lock(dir: &Path) -> io::Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join("control.lock"))?;
    match f.try_lock() {
        Ok(()) => Ok(f),
        Err(TryLockError::WouldBlock) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "daemon already running",
        )),
        Err(TryLockError::Error(err)) => Err(err),
    }
}

fn clear_sock(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(stat) if stat.file_type().is_socket() => fs::remove_file(path),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "control socket path is occupied",
        )),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

struct sock(PathBuf);

impl Drop for sock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
