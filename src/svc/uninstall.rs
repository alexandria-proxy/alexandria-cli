use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use crate::ipc::dirs;

use super::admin::{elev, lock, lock_path};
#[cfg(target_os = "freebsd")]
use super::fbsd as os;
use super::file::trusted;
#[cfg(target_os = "linux")]
use super::linux as os;
#[cfg(target_os = "macos")]
use super::mac as os;

const app_dir: &str = "/usr/local/lib/alexandria";
const bin_link: &str = "/usr/local/bin/alexandria-cli";

pub async fn uninstall(dirs: &dirs) -> Result<(), String> {
    if !dirs.sys {
        return Err("uninstall requires the system configuration directory".to_owned());
    }
    if unsafe { libc::geteuid() } != 0 {
        #[cfg(target_os = "linux")]
        let doas = "/usr/bin/doas";
        #[cfg(target_os = "freebsd")]
        let doas = "/usr/local/bin/doas";
        #[cfg(target_os = "macos")]
        let doas = os::doas()?;
        return elev(doas, &["uninstall"]).await;
    }

    let _lock = lock().map_err(|err| format!("service lock: {err}"))?;
    let app = Path::new(app_dir);
    let mut paths = Vec::new();
    for path in [dirs.cfg.as_path(), &dirs.cache, &dirs.run, app] {
        if let Some(dir) = checked_dir(path).map_err(|err| format!("{}: {err}", path.display()))? {
            paths.push(dir);
        }
    }

    os::purge().await?;
    let _dmn = idle(&dirs.run)?;
    #[cfg(target_os = "linux")]
    {
        crate::net::guard::clear().map_err(|err| err.to_string())?;
        os::purge_group(dirs).await?;
    }
    let bin = Path::new(bin_link);
    let linked = fs::read_link(bin).is_ok_and(|dst| dst == app.join("alexandria-cli"));
    if linked {
        let dir = bin.parent().expect("binary directory");
        trusted(dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    }
    for path in paths {
        match fs::remove_dir_all(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("{}: {err}", path.display())),
        }
    }
    if linked {
        remove_file(bin)?;
    }
    remove_file(Path::new(lock_path))
}

fn checked_dir(path: &Path) -> io::Result<Option<PathBuf>> {
    let st = match fs::symlink_metadata(path) {
        Ok(st) => st,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let unsafe_dir = || io::Error::other("directory is not protected by root ownership");
    if !st.is_dir() || st.uid() != 0 || st.mode() & 0o022 != 0 {
        return Err(unsafe_dir());
    }
    let dir = fs::canonicalize(path.parent().expect("system directory parent"))?;
    let par = fs::symlink_metadata(&dir)?;
    if !par.is_dir() || par.uid() != 0 || (par.mode() & 0o022 != 0 && par.mode() & 0o1000 == 0) {
        return Err(unsafe_dir());
    }
    trusted(dir.parent().expect("system directory ancestor"))?;
    Ok(Some(
        dir.join(path.file_name().expect("system directory name")),
    ))
}

fn idle(dir: &Path) -> Result<Option<File>, String> {
    let path = dir.join("control.lock");
    let fl = match OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(fl) => fl,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("{}: {err}", path.display())),
    };
    let st = fl.metadata().map_err(|err| err.to_string())?;
    if !st.is_file() || st.uid() != 0 {
        return Err(format!("{}: invalid daemon lock", path.display()));
    }
    match fl.try_lock() {
        Ok(()) => Ok(Some(fl)),
        Err(TryLockError::WouldBlock) => {
            Err("stop the running daemon before uninstalling".to_owned())
        }
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}

pub(super) fn remove_file(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}
