use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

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
    for item in [
        "config.conf",
        "subscriptions",
        "route",
        "tun.custom.json",
        "bin",
    ] {
        let path = dir.join(item);
        match trusted(&path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            res => res?,
        }
    }
    Ok(())
}
