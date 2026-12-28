//! CutoverSpec.owner_ref is the installed G root file. Neither a
//! directory owner nor the owner of an incoming file identifies G.
use super::*;
use crate::site::legacy_env;

#[derive(Clone, Copy)]
pub(in crate::switch) struct Owners {
    #[cfg(unix)]
    controller: u32,
    #[cfg(unix)]
    edge: u32,
}

impl Owners {
    pub(in crate::switch) fn installed(root: &Path) -> Result<Self> {
        if ![mode::PRODUCTION, mode::DRILL]
            .iter()
            .any(|base| root == Path::new(base).join("control"))
        {
            return Err(Failure::Permission);
        }
        let edge = legacy_env::system_uid("_nex_edge").ok_or(Failure::Permission)?;
        let work = legacy_env::system_uid("_nex_work").ok_or(Failure::Permission)?;
        if [0, 501, work].contains(&edge) {
            return Err(Failure::Permission);
        }
        Ok(Self {
            #[cfg(unix)]
            controller: 0,
            #[cfg(unix)]
            edge,
        })
    }

    pub(super) fn check(
        self,
        root: &Path,
        batch: &Path,
        config: &Path,
        owner: &Path,
    ) -> Result<()> {
        let inventory = root.join("inventory");
        let pins = inventory.join("service-keys.json");
        if !config.is_absolute() || config.parent() != root.parent() || batch.parent() != Some(root)
        {
            return Err(Failure::Permission);
        }
        #[cfg(unix)]
        let public = batch.join("public");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let dir = config.symlink_metadata().map_err(|_| Failure::Permission)?;
            if !dir.is_dir()
                || dir.uid() != self.controller
                || dir.mode() & 0o022 != 0
                || [root, inventory.as_path(), batch, public.as_path()]
                    .iter()
                    .any(|d| !legacy_env::private(d, true, Some(self.controller)))
                || [
                    &pins,
                    &public.join(PROOF),
                    &public.join(SOURCE),
                    &public.join("inputs.json"),
                ]
                .iter()
                .any(|p| !legacy_env::private(p, false, Some(self.controller)))
                || !legacy_env::private(&config.join("edge.json"), false, Some(self.edge))
            {
                return Err(Failure::Permission);
            }
        }
        // The same canonical, root-only installation inventory is checked
        // at preflight. Revisit it on replay and status without re-reading
        // live user data or relying on any writable G-supplied digest.
        let record: Value = files::json(&pins)?;
        let expected = record["sha256"]["root"]
            .as_str()
            .filter(|v| valid_hash(v))
            .ok_or(Failure::InvalidConfig)?;
        if record["version"] != 1
            || digest(&serde_json::to_vec_pretty(&record).map_err(|_| Failure::InvalidConfig)?)
                != files::hash(&pins)?
        {
            return Err(Failure::Stale);
        }
        self.verify(owner, 32, expected, false)
    }

    pub(in crate::switch) fn gateway_config(self, path: &Path, expected: &[u8]) -> Result<()> {
        self.verify(path, expected.len() as u64, &digest(expected), false)
    }

    pub(super) fn inventory(self, path: &Path, len: u64, hash: &str) -> Result<()> {
        if !(1..=MAX).contains(&len) {
            return Err(Failure::InvalidConfig);
        }
        self.verify(path, len, hash, true)
    }

    fn verify(self, path: &Path, len: u64, expected: &str, _readonly: bool) -> Result<()> {
        files::private(path, false)?;
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(path).map_err(|_| Failure::Permission)?;
        let meta = file.metadata().map_err(|_| Failure::Permission)?;
        if !meta.is_file() || meta.len() != len {
            return Err(Failure::Stale);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let mode = meta.mode() & 0o7777;
            if meta.nlink() != 1
                || meta.uid() != self.edge
                || !(mode == 0o600 || _readonly && mode == 0o400)
            {
                return Err(Failure::Permission);
            }
        }
        // The descriptor belongs to a different UID. Bound the read even
        // if the file grows after fstat, and never retain key material.
        let mut bytes = zeroize::Zeroizing::new(Vec::with_capacity(len as usize));
        file.take(len + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Failure::Permission)?;
        if bytes.len() as u64 != len || digest(&bytes) != expected {
            return Err(Failure::Stale);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let end = path.symlink_metadata().map_err(|_| Failure::Permission)?;
            let identity = |m: &fs::Metadata| {
                (
                    m.dev(),
                    m.ino(),
                    m.uid(),
                    m.mode(),
                    m.nlink(),
                    m.len(),
                    m.ctime(),
                    m.ctime_nsec(),
                )
            };
            if identity(&meta) != identity(&end) {
                return Err(Failure::Stale);
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(in crate::switch) fn fixture(root: &Path) -> Self {
        #[cfg(unix)]
        let uid = nix::unistd::geteuid().as_raw();
        let key = [77; 32];
        let pins = root.join("inventory");
        files::directory(&pins).unwrap();
        let record = json!({"version":1,"sha256":{"root":digest(&key)}});
        write(
            &pins.join("service-keys.json"),
            &serde_json::to_vec_pretty(&record).unwrap(),
        )
        .unwrap();
        write(&root.parent().unwrap().join("config/edge-root.bin"), &key).unwrap();
        Self {
            #[cfg(unix)]
            controller: uid,
            #[cfg(unix)]
            edge: uid,
        }
    }

    #[cfg(all(unix, test))]
    pub(in crate::switch) fn other_edge(self) -> Self {
        Self {
            edge: self.edge.wrapping_add(1),
            ..self
        }
    }
}
