//! Record the actual root-installed Node and runner entries with the same
//! pre-stop release as the runtime inputs. Status can only compare this pin.
use super::*;
use std::{
    fs,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};

fn load(base: &Path, name: &str, owner: u32) -> Result<(Node, Value)> {
    let path = base.join(name);
    for p in path.ancestors().skip(1) {
        let m = p.symlink_metadata().map_err(|_| Failure::Permission)?;
        if !m.is_dir() || p.starts_with(base) && (m.uid() != owner || m.mode() & 0o022 != 0) {
            return Err(Failure::Permission);
        }
    }
    let mut f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|_| Failure::Permission)?;
    let meta = f.metadata().map_err(|_| Failure::Permission)?;
    let required = if name == NODE { 0o005 } else { 0o004 };
    if !meta.is_file()
        || meta.len() == 0
        || meta.uid() != owner
        || meta.nlink() != 1
        || meta.mode() & 0o7022 != 0
        || meta.mode() & required != required
    {
        return Err(Failure::Permission);
    }
    let sha = files::hash_stream(&mut f)?;
    let m = path.symlink_metadata().map_err(|_| Failure::Permission)?;
    let stamp = |m: &fs::Metadata| (m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec());
    if stamp(&m) != stamp(&meta) {
        return Err(Failure::Stale);
    }
    Ok((
        Node {
            dev: m.dev(),
            ino: m.ino(),
        },
        json!([name, stamp(&m), sha]),
    ))
}

fn record(root: &Path, s: &State, preflight: bool, owner: u32) -> Result<Node> {
    let base = root.parent().ok_or(Failure::Permission)?;
    let dir = root.join(s.cut_id.to_string());
    let pin = dir.join("workspace-runner-inputs.json");
    let (image, node) = load(base, NODE, owner)?;
    let (_, pi) = load(base, PI, owner)?;
    let (_, pdf) = load(base, PDF, owner)?;
    let binding = json!([
        s.cut_id,
        s.cut_epoch,
        s.boot,
        s.wid,
        s.release,
        node,
        pi,
        pdf
    ]);
    if preflight
        && s.next == Step::Preflight
        && !s.switched
        && s.rollback_id.is_none()
        && !files::armed(&pin)?
        && !files::armed(&dir.join("runtime-inputs.json"))?
    {
        files::save(&pin, &binding)?;
    }
    if !legacy_env::private(&pin, false, Some(owner))
        || files::hash(&pin)? != digest(binding.to_string().as_bytes())
    {
        return Err(Failure::Stale);
    }
    Ok(image)
}

pub(super) fn pin(root: &Path, s: &State, preflight: bool) -> Result<Node> {
    record(root, s, preflight, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    #[test]
    fn status_never_creates_replaces_or_adopts_a_runner_pin() {
        let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let root = base.join("control");
        files::directory(&root).unwrap();
        let owner = root.metadata().unwrap().uid();
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"test"), 1).unwrap();
        s.next = Step::Preflight;
        let batch = files::generation(&root, &s).unwrap();
        for path in [NODE, PI, PDF] {
            let file = base.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, path).unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(record(&root, &s, false, owner).is_err());
        record(&root, &s, true, owner).unwrap();
        s.next = Step::Complete;
        record(&root, &s, false, owner).unwrap();
        let mut changed = s.clone();
        changed.release = digest(b"other");
        assert!(record(&root, &changed, false, owner).is_err());
        let pdf = base.join(PDF);
        fs::write(&pdf, "altered").unwrap();
        assert!(record(&root, &s, false, owner).is_err());
        fs::rename(&pdf, base.join("copy")).unwrap();
        symlink(base.join("copy"), &pdf).unwrap();
        assert!(record(&root, &s, false, owner).is_err());
        assert!(files::armed(&batch.join("workspace-runner-inputs.json")).unwrap());
    }
}
