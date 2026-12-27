use std::env;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;
use tokio::time::{Instant, sleep, timeout};

use super::file::trust_exe;
use crate::ipc::{self, call_err, dirs, req, resp};

#[cfg(target_os = "linux")]
pub(super) const lock_path: &str = "/run/alexandria-admin.lock";
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
pub(super) const lock_path: &str = "/var/run/alexandria-admin.lock";

pub(super) fn lock() -> io::Result<File> {
    loop {
        let fl = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(lock_path)?;
        let st = fl.metadata()?;
        if !st.is_file() || st.uid() != 0 || st.mode() & 0o7777 != 0o600 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unsafe administrative lock",
            ));
        }
        fl.lock()?;
        // An uninstall may have removed the lock while this caller waited.
        match fs::symlink_metadata(lock_path) {
            Ok(cur) if (cur.dev(), cur.ino()) == (st.dev(), st.ino()) => return Ok(fl),
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
}

pub(super) fn exe() -> Result<PathBuf, String> {
    let path = env::current_exe().map_err(|err| err.to_string())?;
    trust_exe(&path).map_err(|_| {
        "install alexandria-cli in a root-owned system directory before enabling the service"
            .to_owned()
    })
}

pub(super) async fn caller() -> Result<u32, String> {
    let Ok(user) = env::var("DOAS_USER") else {
        return Ok(0);
    };
    let txt = cmd("/usr/bin/id", &["-u", "--", &user]).await?;
    txt.trim()
        .parse()
        .map_err(|_| "invalid invoking user ID".to_owned())
}

pub(super) async fn cmd(bin: &str, args: &[&str]) -> Result<String, String> {
    let res = Command::new(bin)
        .args(args)
        .output()
        .await
        .map_err(|err| format!("{bin}: {err}"))?;
    if res.status.success() {
        return Ok(String::from_utf8_lossy(&res.stdout).into_owned());
    }
    let err = String::from_utf8_lossy(&res.stderr);
    if err.trim().is_empty() {
        Err(format!("{bin} exited with {}", res.status))
    } else {
        Err(format!("{bin}: {}", err.trim()))
    }
}

pub(super) async fn wait(dirs: &dirs, retry_io: bool) -> Result<(), String> {
    timeout(Duration::from_secs(8), async {
        let end = Instant::now() + Duration::from_secs(6);
        loop {
            match ipc::call(dirs, req::hello).await {
                Ok(resp::ack) => return Ok(()),
                Ok(_) => return Err("incompatible daemon protocol".to_owned()),
                Err(err)
                    if Instant::now() < end
                        && (matches!(err, call_err::down)
                            || retry_io && matches!(err, call_err::io(_))) =>
                {
                    sleep(Duration::from_millis(100)).await;
                }
                Err(err) => return Err(err.to_string()),
            }
        }
    })
    .await
    .map_err(|_| "service control socket did not become ready".to_owned())?
}

pub(super) async fn elev(bin: impl AsRef<std::ffi::OsStr>, args: &[&str]) -> Result<(), String> {
    let exe = exe()?;
    let out = Command::new(bin)
        .arg(exe)
        .args(args)
        .env_remove("ALEXANDRIA_DIR")
        .stdin(Stdio::inherit())
        .output()
        .await
        .map_err(|err| format!("doas: {err}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(if err.trim().is_empty() {
            format!("doas exited with {}", out.status)
        } else {
            let err = err.trim().trim_start_matches("alexandria-cli: ");
            err.strip_prefix(&format!("{}: ", args.join(" ")))
                .unwrap_or(err)
                .to_owned()
        });
    }
    Ok(())
}
