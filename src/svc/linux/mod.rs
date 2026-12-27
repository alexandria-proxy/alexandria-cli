mod sock;
mod unit;

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use tokio::process::Command;

use crate::cfg;
use crate::ipc::dirs;

use super::admin::{caller, cmd, elev, exe, lock, wait};
use super::file::{conf_dir, init_cfg, trusted};
pub(crate) use sock::{check, ready, sock_acl};
use unit::{
    fw_daemon, fw_path, fw_unit, our_fw, our_unit, ours, read_unit, unit, unit_path, unit_uid,
    write_unit,
};

const name: &str = "alexandria.service";
const fw_name: &str = "alexandria-firewall.service";
const group: &str = "alexandria";
const ctl: &str = "/usr/bin/systemctl";

pub async fn run(dirs: &dirs, cmd: &str, verb: bool) -> Result<u8, String> {
    if !dirs.sys {
        return Err("svc requires the system configuration directory".to_owned());
    }
    let res = match cmd {
        "stat" => {
            let txt = read_unit().map_err(|err| err.to_string())?;
            println!("{}", if ours(&txt) { "on" } else { "off" });
            return Ok(0);
        }
        "on" => ensure(dirs).await.map(|()| true),
        "off" => {
            if ours(&read_unit().map_err(|err| err.to_string())?) {
                admin(dirs, false).await.map(|()| true)
            } else {
                Ok(false)
            }
        }
        _ => unreachable!(),
    };
    if res.map_err(|err| format!("svc {cmd}: {err}"))? && verb {
        println!("svc {cmd}");
    }
    Ok(0)
}

pub(crate) async fn ensure(dirs: &dirs) -> Result<(), String> {
    if !dirs.sys {
        return Err("daemon is not running".to_owned());
    }
    admin(dirs, true).await?;
    wait(dirs, false).await
}

async fn admin(dirs: &dirs, on: bool) -> Result<(), String> {
    if !Path::new("/run/systemd/system").is_dir() {
        return Err("systemd is unavailable".to_owned());
    }
    let txt = read_unit().map_err(|err| err.to_string())?;
    if txt.is_some() && !ours(&txt) {
        return Err(format!("{unit_path} belongs to another installation"));
    }
    if unsafe { libc::geteuid() } == 0 {
        return change(dirs, on).await;
    }
    elev("/usr/bin/doas", &["svc", if on { "on" } else { "off" }]).await
}

async fn change(dirs: &dirs, on: bool) -> Result<(), String> {
    let _lock = lock().map_err(|err| format!("service lock: {err}"))?;
    let txt = read_unit().map_err(|err| err.to_string())?;
    match (on, txt) {
        (_, Some(txt)) if !our_unit(&txt) => {
            Err(format!("{unit_path} belongs to another installation"))
        }
        (true, Some(txt)) => {
            enable_fw(dirs, &txt).await?;
            cmd(ctl, &["enable", "--now", name]).await.map(|_| ())
        }
        (true, None) => install(dirs).await,
        (false, Some(txt)) => {
            if !fw_enabled().map_err(|err| err.to_string())? {
                enable_fw(dirs, &txt).await?;
            }
            remove().await
        }
        (false, None) => Ok(()),
    }
}

async fn chk_unit(unit: &str) -> Result<(), String> {
    let frag = cmd(ctl, &["show", "--property=FragmentPath", "--value", unit]).await?;
    if !frag.trim().is_empty() {
        return Err(format!("{unit} already exists at {}", frag.trim()));
    }
    Ok(())
}

async fn remove() -> Result<(), String> {
    cmd(ctl, &["disable", "--now", name]).await?;
    fs::remove_file(unit_path).map_err(|err| format!("{unit_path}: {err}"))?;
    cmd(ctl, &["daemon-reload"]).await.map(|_| ())
}

pub(super) async fn purge() -> Result<(), String> {
    let fw = read_fw()?;
    match read_unit().map_err(|err| err.to_string())? {
        Some(txt) if !our_unit(&txt) => {
            return Err(format!("{unit_path} belongs to another installation"));
        }
        Some(_) => remove().await?,
        None if Path::new("/run/systemd/system").is_dir() => chk_unit(name).await?,
        None => {}
    }
    if fw.is_some() {
        cmd(ctl, &["disable", "--now", fw_name]).await?;
        fs::remove_file(fw_path).map_err(|err| format!("{fw_path}: {err}"))?;
        cmd(ctl, &["daemon-reload"]).await?;
    }
    Ok(())
}

pub(super) async fn purge_group(dirs: &dirs) -> Result<(), String> {
    let marker = dirs.cfg.join(".svc-group");
    match trusted(&marker) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("{}: {err}", marker.display())),
    }
    if !marker.is_file() {
        return Err(format!(
            "{}: invalid service group record",
            marker.display()
        ));
    }
    let saved =
        fs::read_to_string(&marker).map_err(|err| format!("{}: {err}", marker.display()))?;
    if let Some(entry) = group_entry().await?
        && entry == saved
        && entry.trim_end().ends_with(':')
    {
        cmd(&group_tool("groupdel"), &[group]).await?;
    }
    Ok(())
}

async fn install(dirs: &dirs) -> Result<(), String> {
    let exe = exe()?;
    chk_unit(name).await?;
    let uid = caller().await?;
    let txt = unit(&exe, uid)?;
    let dir = &dirs.cfg;
    init_cfg(dir, uid).map_err(|err| err.to_string())?;
    if group_entry().await?.is_none() {
        cmd(&group_tool("groupadd"), &["--system", group]).await?;
        let entry = group_entry()
            .await?
            .ok_or("cannot find the service group")?;
        let mut fl = tempfile::NamedTempFile::new_in(dir).map_err(|err| err.to_string())?;
        fl.write_all(entry.as_bytes())
            .map_err(|err| err.to_string())?;
        fl.as_file().sync_all().map_err(|err| err.to_string())?;
        fl.persist(dir.join(".svc-group"))
            .map_err(|err| err.to_string())?;
    }
    write_unit(&txt).map_err(|err| format!("{unit_path}: {err}"))?;
    cmd(ctl, &["daemon-reload"]).await?;
    enable_fw(dirs, &txt).await?;
    cmd(ctl, &["enable", "--now", name]).await.map(|_| ())
}

pub fn firewall(dirs: &dirs) -> io::Result<()> {
    if !dirs.sys || unsafe { libc::geteuid() } != 0 {
        return Err(io::Error::other(
            "firewall setup requires root and system directories",
        ));
    }
    let cfg =
        conf_dir(&dirs.cfg).and_then(|()| cfg::cfg::load(&dirs.cfg).map_err(io::Error::other));
    match cfg {
        Ok(cfg) => crate::net::guard::boot(cfg.guard(true)),
        Err(err) => {
            crate::net::guard::block()?;
            Err(err)
        }
    }
}

fn read_fw() -> Result<Option<String>, String> {
    match unit::read(fw_path).map_err(|err| err.to_string())? {
        Some(txt) if !our_fw(&txt) => Err(format!("{fw_path} belongs to another installation")),
        txt => Ok(txt),
    }
}

pub(crate) fn fw_enabled() -> io::Result<bool> {
    unit::read(fw_path).map(|txt| txt.is_some_and(|txt| fw_daemon(&txt)))
}

async fn enable_fw(dirs: &dirs, txt: &str) -> Result<(), String> {
    conf_dir(&dirs.cfg).map_err(|err| err.to_string())?;
    let on = cfg::cfg::load(&dirs.cfg)
        .map_err(|err| err.to_string())?
        .guard(true);
    let fw = read_fw()?;
    if !on && fw.is_none() {
        return Ok(());
    }
    let new = fw.as_ref().is_none_or(|fw| !fw_daemon(fw));
    let old = !txt.lines().any(|ln| ln == "RuntimeDirectoryPreserve=yes");
    let changed = crate::net::guard::armed().unwrap_or(false) != on;
    if new || old || changed {
        cmd(ctl, &["stop", name]).await?;
    }
    if old || new {
        let uid = unit_uid(txt).ok_or("invalid service control UID")?;
        if old {
            let txt = unit(&exe()?, uid)?;
            unit::replace(unit_path, &txt).map_err(|err| format!("{unit_path}: {err}"))?;
        }
        if new {
            let txt = fw_unit(&exe()?, uid)?;
            if fw.is_some() {
                unit::replace(fw_path, &txt)
            } else {
                chk_unit(fw_name).await?;
                unit::write(fw_path, &txt)
            }
            .map_err(|err| format!("{fw_path}: {err}"))?;
        }
        cmd(ctl, &["daemon-reload"]).await?;
    }
    if (new || changed) && fw.is_some() {
        cmd(ctl, &["restart", fw_name]).await?;
    }
    cmd(ctl, &["enable", "--now", fw_name]).await?;
    Ok(())
}

fn group_tool(tool: &str) -> String {
    let path = format!("/usr/sbin/{tool}");
    if Path::new(&path).exists() {
        path
    } else {
        format!("/usr/bin/{tool}")
    }
}

async fn group_entry() -> Result<Option<String>, String> {
    let out = Command::new("/usr/bin/getent")
        .args(["group", group])
        .output()
        .await
        .map_err(|err| format!("getent group: {err}"))?;
    match out.status.code() {
        Some(0) => String::from_utf8(out.stdout)
            .map(Some)
            .map_err(|err| format!("getent group: {err}")),
        Some(2) => Ok(None),
        _ => Err(format!("getent group exited with {}", out.status)),
    }
}
