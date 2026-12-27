use std::fs::{self, DirBuilder, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, chown};
use std::path::{Path, PathBuf};

use crate::cfg::{self, cfg_file};

pub(crate) fn trust_exe(path: &Path) -> io::Result<PathBuf> {
    let path = fs::canonicalize(path)?;
    trusted(&path)?;
    let st = fs::metadata(&path)?;
    if !st.is_file() || st.mode() & 0o111 == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected an executable file",
        ));
    }
    Ok(path)
}

pub(super) fn trusted(path: &Path) -> io::Result<()> {
    for part in path.ancestors() {
        let st = fs::symlink_metadata(part)?;
        if st.uid() != 0 || st.mode() & 0o022 != 0 || st.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is not protected by root ownership", part.display()),
            ));
        }
    }
    Ok(())
}

pub(super) fn conf_dir(dir: &Path) -> io::Result<()> {
    trusted(dir)?;
    let path = dir.join(cfg_file);
    match fs::symlink_metadata(&path) {
        Ok(st) if st.is_file() && st.mode() & 0o022 == 0 => {}
        Ok(_) => {
            return Err(io::Error::other(format!(
                "{}: unsafe settings file",
                path.display()
            )));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    for item in ["subscriptions", "route", "tun.custom.json", "bin"] {
        let path = dir.join(item);
        match trusted(&path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            res => res?,
        }
    }
    Ok(())
}

pub(super) fn init_cfg(dir: &Path, uid: u32) -> io::Result<()> {
    if !dir.try_exists()? {
        trusted(dir.parent().expect("system configuration parent"))?;
        match DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => fs::set_permissions(dir, Permissions::from_mode(0o755))?,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    conf_dir(dir)?;
    cfg::init(dir).map_err(io::Error::other)?;
    let path = dir.join(cfg_file);
    if uid != 0 && fs::symlink_metadata(&path)?.uid() == 0 {
        chown(path, Some(uid), None)?;
    }
    Ok(())
}
