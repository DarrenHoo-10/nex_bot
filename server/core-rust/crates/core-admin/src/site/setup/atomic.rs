//! Prepare complete siblings. No final path is populated before its
//! contents, ownership and mode have been established and flushed.
use super::*;
use std::fs::{File, OpenOptions};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, fchown};

struct Pending(PathBuf, bool);
impl Drop for Pending {
    fn drop(&mut self) {
        if self.0.as_os_str().is_empty() {
            return;
        }
        if self.1 {
            let _ = fs::remove_dir_all(&self.0);
        } else {
            let _ = fs::remove_file(&self.0);
        }
    }
}
fn sibling(target: &Path) -> Result<PathBuf> {
    objects::parents(target)?;
    let dir = target.parent().ok_or("parent")?;
    Ok(dir.join(format!(".install-{}", Uuid::new_v4())))
}

fn attributes(f: &File, uid: u32, gid: Option<u32>, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        fchown(f, Some(uid), gid).map_err(|_| "owner")?;
        f.set_permissions(fs::Permissions::from_mode(mode))
            .map_err(|_| "permissions")?;
    }
    #[cfg(not(unix))]
    let _ = (f, uid, gid, mode);
    point("after attributes")
}

fn sync(f: &File) -> Result<()> {
    #[cfg(unix)]
    crate::switch::files::full_sync(f).map_err(|_| "full sync")?;
    #[cfg(not(unix))]
    f.sync_all().map_err(|_| "sync")?;
    point("after sync")
}

fn commit(tmp: Pending, target: &Path) -> Result<()> {
    objects::parents(target)?;
    if !matches!(fs::symlink_metadata(target),Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
        return Err("target appeared during installation".into());
    }
    point("before rename")?;
    // Same parent, no cross-device copy. macOS mv -n refuses to
    // replace an existing name, including files created during preflight.
    #[cfg(target_os = "macos")]
    if !std::process::Command::new("/bin/mv")
        .env_clear()
        .arg("-n")
        .arg(&tmp.0)
        .arg(target)
        .status()
        .is_ok_and(|s| s.success())
        || tmp.0.try_exists().map_err(|_| "rename")?
    {
        return Err("exclusive rename".into());
    }
    #[cfg(not(target_os = "macos"))]
    fs::rename(&tmp.0, target).map_err(|_| "rename")?;
    // After a successful rename the old name is no longer ours.
    let mut tmp = tmp;
    tmp.0.clear();
    point("after rename")?;
    #[cfg(unix)]
    crate::switch::files::sync_dir(target.parent().ok_or("parent")?).map_err(|_| "parent sync")?;
    point("after parent sync")
}

pub(super) fn publish(target: &Path, uid: u32, mode: u32, bytes: &[u8]) -> Result<()> {
    let path = sibling(target)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    let handle = options.open(&path).map_err(|_| "temporary file")?;
    let tmp = Pending(path, false);
    let mut f = handle;
    point("after temporary create")?;
    let (head, tail) = bytes.split_at(bytes.len() / 2);
    f.write_all(head).map_err(|_| "write")?;
    point("partial write")?;
    f.write_all(tail).map_err(|_| "write")?;
    attributes(&f, uid, None, mode)?;
    sync(&f)?;
    drop(f);
    commit(tmp, target)
}

pub(crate) fn directory(
    target: &Path,
    uid: u32,
    gid: Option<u32>,
    mode: u32,
    init: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let path = sibling(target)?;
    #[cfg(not(unix))]
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(&path).map_err(|_| "temporary directory")?;
    let tmp = Pending(path, true);
    point("after mkdir")?;
    #[cfg(unix)]
    {
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&tmp.0)
            .map_err(|_| "directory handle")?;
        attributes(&dir, uid, gid, mode)?;
    }
    #[cfg(not(unix))]
    let _ = (uid, gid, mode);
    init(&tmp.0)?;
    point("after directory initialization")?;
    #[cfg(unix)]
    sync(&File::open(&tmp.0).map_err(|_| "directory handle")?)?;
    commit(tmp, target)
}

#[cfg(unix)]
pub(super) fn legacy_search(target: &Path) -> Result<bool> {
    check_node(target, true, GUI, 0o700)?;
    let output = std::process::Command::new("/bin/ls")
        .env_clear()
        .arg("-lde")
        .arg(target)
        .output()
        .map_err(|_| "legacy ACL inspect")?;
    if !output.status.success() {
        return Err("legacy ACL inspect".into());
    }
    let text = String::from_utf8(output.stdout).map_err(|_| "legacy ACL output")?;
    super::groups::parse_legacy_acl(&text)
}
#[cfg(not(unix))]
pub(super) fn legacy_search(_target: &Path) -> Result<bool> {
    Ok(true)
}
pub(super) fn repair_legacy(target: &Path) -> Result<()> {
    #[cfg(unix)]
    if !legacy_search(target)? {
        if !std::process::Command::new("/bin/chmod")
            .env_clear()
            .args(["+a", "user:_nex_edge allow search"])
            .arg(target)
            .status()
            .is_ok_and(|s| s.success())
            || !legacy_search(target)?
        {
            return Err("legacy socket directory ACL".into());
        }
        crate::switch::files::sync_dir(target).map_err(|_| "legacy ACL sync")?;
    }
    #[cfg(not(unix))]
    let _ = target;
    Ok(())
}
