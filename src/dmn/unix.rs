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
#[cfg(target_os = "linux")]
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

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
    #[cfg(target_os = "linux")]
    let managed = svc && std::env::var_os("ALEXANDRIA_FIREWALL").is_some();
    #[cfg(target_os = "linux")]
    let vpn_path = dirs.run.join("vpn.sock");
    #[cfg(target_os = "linux")]
    if svc && !managed && crate::svc::fw_enabled()? {
        return delegate(&vpn_path, boot).await;
    }
    let _lock = lock(&dirs.run)?;
    let cfg = cfg::load(&dirs.cfg)
        .inspect_err(|_| {
            #[cfg(target_os = "linux")]
            if managed {
                let _ = net::guard::block();
            }
        })
        .map_err(io::Error::other)?;
    let guarded = cfg.guard(dirs.sys);
    if guarded && !(cfg!(target_os = "linux") && svc && dirs.sys) {
        return Err(io::Error::other(
            "kill switch requires the Linux system service",
        ));
    }
    #[cfg(target_os = "linux")]
    let fw_fd = guarded.then(net::guard::watch).transpose()?;
    #[cfg(target_os = "linux")]
    if svc {
        net::guard::boot(guarded)?;
        if guarded {
            net::guard::prep()?;
            let (uid, _) = crate::eng::nobody()
                .ok_or_else(|| io::Error::other("cannot find the nobody account for Xray"))?;
            net::guard::live(uid)?;
        }
    }
    let boot = boot || cfg.autostart;
    #[cfg(target_os = "linux")]
    let boot = boot && !managed;
    #[cfg(target_os = "linux")]
    let vpn = if managed {
        clear_sock(&vpn_path)?;
        let ln = UnixListener::bind(&vpn_path)?;
        let file = sock(vpn_path);
        fs::set_permissions(&file.0, fs::Permissions::from_mode(0o600))?;
        Some((ln, file))
    } else {
        None
    };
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
    } else {
        fs::set_permissions(&_sock.0, fs::Permissions::from_mode(0o600))?;
    }

    let st = Arc::new(state::new(
        dirs,
        cfg,
        boot,
        guarded,
        #[cfg(target_os = "linux")]
        !managed,
    ));
    #[cfg(target_os = "linux")]
    if svc {
        crate::svc::ready()?;
    }
    let stop = stop();
    tokio::pin!(stop);
    let mut tasks = JoinSet::new();
    let mut tick = interval(Duration::from_secs(1));
    let mut watch = JoinSet::new();
    let (net_tx, mut net_rx) = watch::channel(false);
    #[cfg(target_os = "linux")]
    let watch_boot = boot || managed;
    #[cfg(not(target_os = "linux"))]
    let watch_boot = boot;
    let mut net_task = tokio::spawn(net::watch(net_tx, watch_boot));
    let mut net_on = true;
    let mut net_open = true;
    let mut auto = JoinSet::new();
    let mut fw = JoinSet::<io::Result<()>>::new();
    #[cfg(target_os = "linux")]
    if let Some(fd) = fw_fd {
        let st = Arc::clone(&st);
        fw.spawn(async move {
            loop {
                net::guard::changed(&fd).await?;
                st.fw_changed();
            }
        });
    }
    #[cfg(target_os = "linux")]
    let mut mgr = JoinSet::new();
    #[cfg(target_os = "linux")]
    if let Some((ln, file)) = vpn {
        let st = Arc::clone(&st);
        let rx = net_rx.clone();
        mgr.spawn(async move {
            let _file = file;
            vpn_loop(ln, st, rx).await;
        });
    }
    #[cfg(target_os = "linux")]
    if guarded {
        let st = Arc::clone(&st);
        auto.spawn(async move { st.base().await });
    }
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
            res = fw.join_next(), if !fw.is_empty() => {
                break res.expect("firewall monitor").map_err(io::Error::other).and_then(|res| res);
            }
            _ = auto.join_next(), if !auto.is_empty() => {}
        }
    };
    st.close();
    #[cfg(target_os = "linux")]
    mgr.shutdown().await;
    net_task.abort();
    fw.shutdown().await;
    watch.shutdown().await;
    auto.shutdown().await;
    st.stop().await;
    tasks.shutdown().await;
    res
}

#[cfg(target_os = "linux")]
async fn delegate(path: &Path, boot: bool) -> io::Result<()> {
    let mut io = UnixStream::connect(path).await?;
    io.write_u8(u8::from(boot)).await?;
    if io.read_u8().await? != 1 {
        return Err(io::Error::other("cannot start VPN in firewall service"));
    }
    crate::svc::ready()?;
    tokio::select! {
        res = stop() => {
            res?;
            io.shutdown().await?;
            if io.read_u8().await? == 1 { Ok(()) } else { Err(io::Error::other("cannot stop VPN")) }
        }
        res = io.read_u8() => {
            res?;
            Err(io::Error::other("VPN control channel closed"))
        }
    }
}

#[cfg(target_os = "linux")]
async fn vpn_loop(ln: UnixListener, st: Arc<state>, rx: watch::Receiver<bool>) {
    while let Ok((mut io, _)) = ln.accept().await {
        if !io.peer_cred().is_ok_and(|peer| peer.uid() == 0) {
            continue;
        }
        let Ok(Ok(boot @ 0..=1)) = tokio::time::timeout(Duration::from_secs(3), io.read_u8()).await
        else {
            continue;
        };
        if let Err(err) = st.vpn(true, boot == 1).await {
            st.log(lvl::warn, &err).await;
            let _ = io.write_u8(0).await;
            continue;
        }
        let ready = *rx.borrow();
        let st2 = Arc::clone(&st);
        let task = tokio::spawn(async move { st2.net(ready).await });
        if io.write_u8(1).await.is_ok() {
            let _ = io.read_u8().await;
        }
        let res = st.vpn(false, false).await;
        task.abort();
        let _ = task.await;
        let _ = io.write_u8(u8::from(res.is_ok())).await;
        if let Err(err) = res {
            st.log(lvl::warn, &err).await;
        }
    }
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
