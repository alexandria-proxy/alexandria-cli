use std::env;
use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use super::admin::{caller, cmd, elev, exe, lock, wait};
use super::bsd::ctl_uid;
use super::file::{conf_dir, trust_exe, trusted};
use super::plist;
use crate::cfg;
use crate::ipc::dirs;

const ctl: &str = "/bin/launchctl";
const target: &str = "system/org.alexandria.daemon";
const path: &str = "/Library/LaunchDaemons/org.alexandria.daemon.plist";

pub async fn run(dirs: &dirs, cmd: &str, verb: bool) -> Result<u8, String> {
    if !dirs.sys {
        return Err("svc requires the system configuration directory".to_owned());
    }
    let changed = match cmd {
        "stat" => {
            let txt = read().map_err(|err| err.to_string())?;
            println!(
                "{}",
                if txt.as_deref().is_some_and(plist::ours) {
                    "on"
                } else {
                    "off"
                }
            );
            return Ok(0);
        }
        "on" => ensure(dirs).await.map(|()| true),
        "off" if read().map_err(|err| err.to_string())?.is_some() => {
            admin(dirs, false).await.map(|()| true)
        }
        "off" => Ok(false),
        _ => unreachable!(),
    };
    if changed.map_err(|err| format!("svc {cmd}: {err}"))? && verb {
        println!("svc {cmd}");
    }
    Ok(0)
}

pub(crate) async fn ensure(dirs: &dirs) -> Result<(), String> {
    admin(dirs, true).await?;
    wait(dirs, true).await
}

async fn admin(dirs: &dirs, on: bool) -> Result<(), String> {
    own(read().map_err(|err| err.to_string())?)?;
    if unsafe { libc::geteuid() } == 0 {
        return change(dirs, on).await;
    }
    elev(doas()?, &["svc", if on { "on" } else { "off" }]).await
}

async fn change(dirs: &dirs, on: bool) -> Result<(), String> {
    let _lock = lock().map_err(|err| format!("service lock: {err}"))?;
    let exists = own(read().map_err(|err| err.to_string())?)?;
    let loaded = cmd(ctl, &["print", target]).await.is_ok();
    if !on {
        if exists {
            remove(loaded).await?;
        }
        return Ok(());
    }
    if !exists {
        if loaded {
            return Err(format!("{target} belongs to another installation"));
        }
        let txt = plist::make(&exe()?, caller().await?)?;
        mk_dir(&dirs.cfg, 0o755).map_err(|err| err.to_string())?;
        conf_dir(&dirs.cfg).map_err(|err| err.to_string())?;
        cfg::init(&dirs.cfg).map_err(|err| err.to_string())?;
        write(&txt).map_err(|err| format!("{path}: {err}"))?;
    }
    cmd(ctl, &["enable", target]).await?;
    if loaded {
        cmd(ctl, &["kickstart", target]).await.map(|_| ())
    } else {
        cmd(ctl, &["bootstrap", "system", path]).await.map(|_| ())
    }
}

async fn remove(loaded: bool) -> Result<(), String> {
    if loaded {
        cmd(ctl, &["bootout", target]).await?;
    }
    fs::remove_file(path).map_err(|err| format!("{path}: {err}"))
}

pub(super) async fn purge() -> Result<(), String> {
    let exists = own(read().map_err(|err| err.to_string())?)?;
    let loaded = cmd(ctl, &["print", target]).await.is_ok();
    if exists {
        remove(loaded).await?;
    } else if loaded {
        return Err(format!("{target} belongs to another installation"));
    }
    Ok(())
}

fn read() -> io::Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(st) if st.is_file() && st.uid() == 0 && st.mode() & 0o022 == 0 => {
            fs::read_to_string(path).map(Some)
        }
        Ok(_) => Ok(Some(String::new())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn own(txt: Option<String>) -> Result<bool, String> {
    match txt {
        None => Ok(false),
        Some(txt) if plist::ours(&txt) => Ok(true),
        Some(_) => Err(format!("{path} belongs to another installation")),
    }
}

fn write(txt: &str) -> io::Result<()> {
    let dst = Path::new(path);
    let dir = dst.parent().expect("launchd directory");
    trusted(dir)?;
    let mut fl = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o644))
        .tempfile_in(dir)?;
    fl.write_all(txt.as_bytes())?;
    fl.as_file().sync_all()?;
    fl.persist_noclobber(dst)?;
    Ok(())
}

pub(super) fn doas() -> Result<PathBuf, String> {
    let paths = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&paths)
        .filter_map(|dir| trust_exe(&dir.join("doas")).ok())
        .find(|bin| fs::metadata(bin).is_ok_and(|st| st.mode() & 0o4000 != 0))
        .ok_or_else(|| "cannot find a root-owned doas executable in PATH".to_owned())
}

fn mk_dir(dir: &Path, mode: u32) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(st) if st.is_dir() => trusted(&fs::canonicalize(dir)?),
        Ok(_) => Err(io::Error::other(format!(
            "{} is not a directory",
            dir.display()
        ))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let parent = dir
                .parent()
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
            mk_dir(parent, 0o755)?;
            DirBuilder::new().mode(0o700).create(dir)?;
            fs::set_permissions(dir, Permissions::from_mode(mode))
        }
        Err(err) => Err(err),
    }
}

fn cache_dir(dir: &Path) -> io::Result<()> {
    let base = dir.parent().expect("cache directory parent");
    let parent = base.parent().expect("cache directory ancestor");
    trusted(&fs::canonicalize(parent)?)?;
    if !base.is_dir() {
        mk_dir(base, 0o755)?;
    }
    let st = fs::symlink_metadata(base)?;
    if !st.is_dir() || st.uid() != 0 || (st.mode() & 0o022 != 0 && st.mode() & 0o1000 == 0) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe service cache parent",
        ));
    }
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }
    let st = fs::symlink_metadata(dir)?;
    if !st.is_dir() || st.uid() != 0 || st.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "service cache must be private",
        ));
    }
    Ok(())
}

pub(crate) fn check(dirs: &dirs) -> io::Result<()> {
    if !dirs.sys || unsafe { libc::geteuid() } != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "service mode requires root and system directories",
        ));
    }
    ctl_uid()?;
    conf_dir(&dirs.cfg)?;
    cache_dir(&dirs.cache)?;
    mk_dir(&dirs.run, 0o751)
}
