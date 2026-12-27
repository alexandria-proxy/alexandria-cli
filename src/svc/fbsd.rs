use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::Stdio;

use tokio::process::Command;

use super::admin::{caller, cmd, elev, exe, lock, wait};
use super::bsd::{ctl_uid, uid_key};
use super::file::{conf_dir, trusted};
use super::uninstall::remove_file;
use crate::{cfg, ipc::dirs};

const path: &str = "/usr/local/etc/rc.d/alexandria";
const ctl: &str = "/usr/sbin/sysrc";
const rcvar: &str = "alexandria_enable";
const head: &str = "#!/bin/sh

# PROVIDE: alexandria
# REQUIRE: FILESYSTEMS
# KEYWORD: shutdown

. /etc/rc.subr

name=alexandria
rcvar=alexandria_enable
command=/usr/sbin/daemon
pidfile=/var/run/alexandria.pid
start_cmd=alexandria_start

alexandria_start()
{
    [ -n \"$rc_pid\" ] && return 0
    umask 077
    /usr/sbin/daemon -c -f -S -P \"$pidfile\" /usr/bin/env -u ALEXANDRIA_DIR ";
const tail: &str = " -daemon -service
}

load_rc_config \"$name\"
: \"${alexandria_enable:=NO}\"
run_rc_command \"$1\"
";

pub async fn run(dirs: &dirs, arg: &str, verb: bool) -> Result<u8, String> {
    if !dirs.sys {
        return Err("svc requires the system configuration directory".to_owned());
    }
    let res = match arg {
        "stat" => {
            let on = matches!(read()?, Some(ref txt) if ours(txt)) && rc_status("enabled").await?;
            println!("{}", if on { "on" } else { "off" });
            return Ok(0);
        }
        "on" => ensure(dirs).await.map(|()| true),
        "off" if read()?.is_some() => admin(dirs, false).await.map(|()| true),
        "off" => Ok(false),
        _ => unreachable!(),
    };
    if res.map_err(|err| format!("svc {arg}: {err}"))? && verb {
        println!("svc {arg}");
    }
    Ok(0)
}

pub(crate) async fn ensure(dirs: &dirs) -> Result<(), String> {
    if !dirs.sys {
        return Err("daemon is not running".to_owned());
    }
    admin(dirs, true).await?;
    wait(dirs, true).await
}

async fn admin(dirs: &dirs, on: bool) -> Result<(), String> {
    own(read()?)?;
    if unsafe { libc::geteuid() } == 0 {
        return change(dirs, on).await;
    }
    elev(
        "/usr/local/bin/doas",
        &["svc", if on { "on" } else { "off" }],
    )
    .await
}

async fn change(dirs: &dirs, on: bool) -> Result<(), String> {
    let _lock = lock().map_err(|err| format!("service lock: {err}"))?;
    let exists = own(read()?)?;
    if !on {
        if exists {
            stop().await?;
            cmd(ctl, &[&format!("{rcvar}=NO")]).await?;
            fs::remove_file(path).map_err(|err| format!("{path}: {err}"))?;
        }
        return Ok(());
    }
    if Path::new("/etc/rc.d/alexandria").symlink_metadata().is_ok() {
        return Err("/etc/rc.d/alexandria belongs to another installation".to_owned());
    }
    if !exists {
        let txt = script(&exe()?, caller().await?)?;
        let dir = Path::new(path).parent().expect("rc.d directory");
        mk_dir(dir, 0o755).map_err(|err| format!("{}: {err}", dir.display()))?;
        mk_dir(&dirs.cfg, 0o755).map_err(|err| format!("{}: {err}", dirs.cfg.display()))?;
        conf_dir(&dirs.cfg).map_err(|err| err.to_string())?;
        cfg::init(&dirs.cfg).map_err(|err| err.to_string())?;
        write(dir, &txt).map_err(|err| format!("{path}: {err}"))?;
    }
    cmd(ctl, &[&format!("{rcvar}=YES")]).await?;
    if !rc_status("status").await?
        && let Err(err) = cmd(path, &["start"]).await
        && !rc_status("status").await?
    {
        return Err(err);
    }
    Ok(())
}

async fn stop() -> Result<(), String> {
    if rc_status("status").await? {
        cmd(path, &["onestop"]).await?;
    }
    Ok(())
}

pub(super) async fn purge() -> Result<(), String> {
    if Path::new("/etc/rc.d/alexandria").symlink_metadata().is_ok() {
        return Err("/etc/rc.d/alexandria belongs to another installation".to_owned());
    }
    if own(read()?)? {
        stop().await?;
    }
    cmd(ctl, &["-x", rcvar]).await?;
    remove_file(Path::new(path))?;
    remove_file(Path::new("/var/run/alexandria.pid"))
}

async fn rc_status(arg: &str) -> Result<bool, String> {
    let res = Command::new(path)
        .arg(arg)
        .stdout(Stdio::null())
        .status()
        .await
        .map_err(|err| format!("{path}: {err}"))?;
    match res.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!("{path} {arg} exited with {res}")),
    }
}

fn read() -> Result<Option<String>, String> {
    let res = match trusted(Path::new(path)) {
        Ok(()) => match fs::symlink_metadata(path) {
            Ok(st) if st.is_file() && st.mode() & 0o111 != 0 => fs::read_to_string(path).map(Some),
            Ok(_) => Ok(Some(String::new())),
            Err(err) => Err(err),
        },
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => Ok(Some(String::new())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    };
    res.map_err(|err| format!("{path}: {err}"))
}

fn own(txt: Option<String>) -> Result<bool, String> {
    match txt {
        None => Ok(false),
        Some(txt) if ours(&txt) => Ok(true),
        Some(_) => Err(format!("{path} belongs to another installation")),
    }
}

fn script(exe: &Path, uid: u32) -> Result<String, String> {
    let exe = exe
        .to_str()
        .filter(|s| s.starts_with('/') && !s.chars().any(char::is_control))
        .ok_or("invalid executable path for rc.d")?;
    let exe = exe.replace('\'', "'\\''");
    Ok(format!("{head}{uid_key}={uid} '{exe}'{tail}"))
}

fn ours(txt: &str) -> bool {
    let Some((uid, exe)) = txt
        .strip_prefix(head)
        .and_then(|txt| txt.strip_suffix(tail))
        .and_then(|txt| txt.strip_prefix(uid_key))
        .and_then(|txt| txt.strip_prefix('='))
        .and_then(|txt| txt.split_once(" '"))
    else {
        return false;
    };
    let Some(exe) = exe.strip_suffix('\'') else {
        return false;
    };
    let exe = exe.replace("'\\''", "'");
    uid.parse::<u32>()
        .ok()
        .filter(|&uid| uid != u32::MAX)
        .and_then(|uid| script(Path::new(&exe), uid).ok())
        .is_some_and(|own| own == txt)
}

fn write(dir: &Path, txt: &str) -> io::Result<()> {
    let mut fl = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o600))
        .tempfile_in(dir)?;
    fl.write_all(txt.as_bytes())?;
    fl.as_file()
        .set_permissions(Permissions::from_mode(0o755))?;
    fl.as_file().sync_all()?;
    fl.persist_noclobber(path)?;
    Ok(())
}

fn mk_dir(dir: &Path, mode: u32) -> io::Result<()> {
    match trusted(dir) {
        Ok(()) if dir.is_dir() => Ok(()),
        Ok(()) => Err(io::Error::from(io::ErrorKind::NotADirectory)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let parent = dir.parent().ok_or(err)?;
            mk_dir(parent, 0o755)?;
            match DirBuilder::new().mode(0o700).create(dir) {
                Ok(()) => fs::set_permissions(dir, Permissions::from_mode(mode)),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => trusted(dir),
                Err(err) => Err(err),
            }
        }
        Err(err) => Err(err),
    }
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
    mk_dir(&dirs.cache, 0o700)?;
    if fs::symlink_metadata(&dirs.cache)?.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "service cache must be private",
        ));
    }
    mk_dir(&dirs.run, 0o751)
}
