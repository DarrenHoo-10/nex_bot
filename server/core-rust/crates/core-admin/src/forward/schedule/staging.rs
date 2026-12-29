use super::super::{
    progress::valid_hex,
    wire::{Binding, Failure, Result},
};
use crate::switch::files;
use serde::{Deserialize, Serialize};
use std::{
    fmt, fs,
    io::Write,
    path::{Component, Path, PathBuf},
};
use uuid::Uuid;

const MARKER_FILENAME: &str = ".nex-forward-stage-owned-v1";
const TEMP_SUBDIR: &str = ".tmp";
const MARKER_VERSION: u8 = 1;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StageMarker {
    version: u8,
    workspace_key: String,
    generation: String,
    target_wid: Uuid,
    batch_id: String,
    payload_digest: String,
}

/// Controller-owned private root directory for persisted batch/snapshot
/// staging artifacts. Paths are always derived deterministically from verified
/// `(workspace_key, generation, batch_id)` and never supplied by external
/// clients or persisted in `ProgressStore`.
#[derive(Clone)]
pub(crate) struct StageRoot {
    root: PathBuf,
}

impl fmt::Debug for StageRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StageRoot").finish_non_exhaustive()
    }
}

/// Newly created temporary private directory passed to `SyncDriver::prepare_batch`.
/// Removed automatically unless atomically published into a `BatchStageDir`.
pub(crate) struct PendingStageDir {
    path: PathBuf,
    published: bool,
}

impl fmt::Debug for PendingStageDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingStageDir")
            .field("published", &self.published)
            .finish_non_exhaustive()
    }
}

impl PendingStageDir {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PendingStageDir {
    fn drop(&mut self) {
        if !self.published {
            let _ = remove_owned_tree_if_safe(&self.path);
        }
    }
}

/// Persisted private directory for a staged batch located deterministically at
/// `<staging_root>/<workspace_key>/<generation>/<batch_id>` with a verified
/// non-sensitive ownership marker.
#[derive(Clone)]
pub(crate) struct BatchStageDir {
    path: PathBuf,
    workspace_key: String,
    generation: String,
    batch_id: String,
    payload_digest: String,
}

impl fmt::Debug for BatchStageDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BatchStageDir")
            .field("workspace_key", &self.workspace_key)
            .field("generation", &self.generation)
            .field("batch_id", &self.batch_id)
            .finish_non_exhaustive()
    }
}

impl BatchStageDir {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn batch_id(&self) -> &str {
        &self.batch_id
    }

    pub(crate) fn payload_digest(&self) -> &str {
        &self.payload_digest
    }
}

fn reject_unsafe_root_path(path: &Path) -> Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(Failure::Permission);
    }
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        let lower = name.to_ascii_lowercase();
        if lower == "core.db" || lower == "runtime.db" {
            return Err(Failure::Permission);
        }
    }
    for file_name in ["core.db", "runtime.db"] {
        if path.join(file_name).symlink_metadata().is_ok() {
            return Err(Failure::Permission);
        }
    }
    Ok(())
}

fn ensure_private_dir(path: &Path) -> Result<()> {
    files::directory(path).map_err(|_| Failure::Permission)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path).map_err(|_| Failure::Permission)?;
        if meta.uid() != nix::unistd::geteuid().as_raw() || meta.mode() & 0o7777 != 0o700 {
            return Err(Failure::Permission);
        }
    }
    Ok(())
}

fn check_private_entry(path: &Path, dir: bool) -> Result<()> {
    files::private(path, dir).map_err(|_| Failure::Permission)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path).map_err(|_| Failure::Permission)?;
        let expected = if dir { 0o700 } else { 0o600 };
        if meta.uid() != nix::unistd::geteuid().as_raw() || meta.mode() & 0o7777 != expected {
            return Err(Failure::Permission);
        }
    }
    Ok(())
}

fn verify_no_symlinks_in_tree(dir: &Path) -> Result<()> {
    check_private_entry(dir, true)?;
    let entries = fs::read_dir(dir).map_err(|_| Failure::Storage)?;
    for entry in entries {
        let entry = entry.map_err(|_| Failure::Storage)?;
        let p = entry.path();
        let meta = fs::symlink_metadata(&p).map_err(|_| Failure::Permission)?;
        if meta.file_type().is_symlink() {
            return Err(Failure::Permission);
        }
        if meta.is_dir() {
            verify_no_symlinks_in_tree(&p)?;
        } else if meta.is_file() {
            check_private_entry(&p, false)?;
        } else {
            return Err(Failure::Permission);
        }
    }
    Ok(())
}

fn remove_owned_tree_if_safe(dir: &Path) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(Failure::Permission),
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(Failure::Permission);
            }
        }
    }
    verify_no_symlinks_in_tree(dir)?;
    fs::remove_dir_all(dir).map_err(|_| Failure::Storage)?;
    if let Some(parent) = dir.parent() {
        let _ = files::sync_dir(parent);
    }
    Ok(())
}

fn read_verified_marker(
    dir: &Path,
    binding: &Binding,
    batch_id: &str,
    payload_digest: &str,
) -> Result<()> {
    check_private_entry(dir, true)?;
    let marker_path = dir.join(MARKER_FILENAME);
    check_private_entry(&marker_path, false)?;
    let raw = fs::read(&marker_path).map_err(|_| Failure::Integrity)?;
    let marker: StageMarker = serde_json::from_slice(&raw).map_err(|_| Failure::Integrity)?;
    if marker.version != MARKER_VERSION
        || marker.workspace_key != binding.workspace_key
        || marker.generation != binding.generation
        || marker.target_wid != binding.target_wid
        || marker.batch_id != batch_id
        || marker.payload_digest != payload_digest
    {
        return Err(Failure::Integrity);
    }
    Ok(())
}

impl StageRoot {
    /// Opens and validates a controller-owned private staging directory.
    /// Rejects relative paths, `..`, symlinks, lax Unix permissions, or any
    /// directory containing live `core.db`/`runtime.db`.
    pub(crate) fn open(root: PathBuf) -> Result<Self> {
        reject_unsafe_root_path(&root)?;
        ensure_private_dir(&root)?;
        Ok(Self { root })
    }

    pub(crate) fn batch_dir_path(&self, binding: &Binding, batch_id: &str) -> Result<PathBuf> {
        if !binding.valid() || !valid_hex(batch_id, 64) {
            return Err(Failure::Invalid);
        }
        Ok(self
            .root
            .join(&binding.workspace_key)
            .join(&binding.generation)
            .join(batch_id))
    }

    pub(crate) fn begin_pending(&self, binding: &Binding) -> Result<PendingStageDir> {
        if !binding.valid() {
            return Err(Failure::Binding);
        }
        check_private_entry(&self.root, true)?;
        let tmp_root = self.root.join(TEMP_SUBDIR);
        ensure_private_dir(&tmp_root)?;
        let ws_dir = tmp_root.join(&binding.workspace_key);
        ensure_private_dir(&ws_dir)?;
        let gen_dir = ws_dir.join(&binding.generation);
        ensure_private_dir(&gen_dir)?;
        let work_dir = gen_dir.join(Uuid::new_v4().hyphenated().to_string());
        if work_dir.symlink_metadata().is_ok() {
            return Err(Failure::Conflict);
        }
        ensure_private_dir(&work_dir)?;
        Ok(PendingStageDir {
            path: work_dir,
            published: false,
        })
    }

    /// Atomically publishes a prepared `PendingStageDir` to the deterministic
    /// `<staging_root>/<workspace_key>/<generation>/<batch_id>` location and
    /// writes a non-sensitive ownership marker. If an identically owned batch
    /// directory already exists, verifies its ownership marker and reuses it.
    pub(crate) fn publish_batch(
        &self,
        mut pending: PendingStageDir,
        binding: &Binding,
        batch_id: &str,
        payload_digest: &str,
    ) -> Result<BatchStageDir> {
        if !binding.valid() || !valid_hex(batch_id, 64) || !valid_hex(payload_digest, 64) {
            return Err(Failure::Invalid);
        }
        verify_no_symlinks_in_tree(&pending.path)?;
        let ws_dir = self.root.join(&binding.workspace_key);
        ensure_private_dir(&ws_dir)?;
        let gen_dir = ws_dir.join(&binding.generation);
        ensure_private_dir(&gen_dir)?;
        let dest = gen_dir.join(batch_id);

        if dest.symlink_metadata().is_ok() {
            read_verified_marker(&dest, binding, batch_id, payload_digest)?;
            verify_no_symlinks_in_tree(&dest)?;
            // `pending` drops and cleans up its own temporary dir safely.
            return Ok(BatchStageDir {
                path: dest,
                workspace_key: binding.workspace_key.clone(),
                generation: binding.generation.clone(),
                batch_id: batch_id.to_owned(),
                payload_digest: payload_digest.to_owned(),
            });
        }

        let marker = StageMarker {
            version: MARKER_VERSION,
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            target_wid: binding.target_wid,
            batch_id: batch_id.to_owned(),
            payload_digest: payload_digest.to_owned(),
        };
        let encoded = serde_json::to_vec(&marker).map_err(|_| Failure::Storage)?;
        let marker_path = pending.path.join(MARKER_FILENAME);
        let mut file = files::create(&marker_path).map_err(|_| Failure::Storage)?;
        file.write_all(&encoded).map_err(|_| Failure::Storage)?;
        files::full_sync(&file).map_err(|_| Failure::Storage)?;
        drop(file);
        files::sync_dir(&pending.path).map_err(|_| Failure::Storage)?;

        fs::rename(&pending.path, &dest).map_err(|_| Failure::Storage)?;
        pending.published = true;
        files::sync_dir(&gen_dir).map_err(|_| Failure::Storage)?;

        Ok(BatchStageDir {
            path: dest,
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            batch_id: batch_id.to_owned(),
            payload_digest: payload_digest.to_owned(),
        })
    }

    /// Re-opens an already persisted batch stage directory during crash or
    /// retry recovery, strictly verifying its path, permissions, symlink-free
    /// tree, and ownership marker against `(binding, batch_id, payload_digest)`.
    pub(crate) fn open_existing_owned(
        &self,
        binding: &Binding,
        batch_id: &str,
        payload_digest: &str,
    ) -> Result<BatchStageDir> {
        if !binding.valid() || !valid_hex(batch_id, 64) || !valid_hex(payload_digest, 64) {
            return Err(Failure::Invalid);
        }
        check_private_entry(&self.root, true)?;
        let dest = self.batch_dir_path(binding, batch_id)?;
        read_verified_marker(&dest, binding, batch_id, payload_digest)?;
        verify_no_symlinks_in_tree(&dest)?;
        Ok(BatchStageDir {
            path: dest,
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            batch_id: batch_id.to_owned(),
            payload_digest: payload_digest.to_owned(),
        })
    }

    /// Deletes ONLY a self-created, marker-verified batch staging directory
    /// after the batch has been confirmed or explicitly abandoned. Never
    /// removes unowned directories, symlinks, or paths outside `StageRoot`.
    pub(crate) fn cleanup_completed(
        &self,
        binding: &Binding,
        batch_id: &str,
        payload_digest: &str,
    ) -> Result<bool> {
        if !binding.valid() || !valid_hex(batch_id, 64) || !valid_hex(payload_digest, 64) {
            return Err(Failure::Invalid);
        }
        let dest = self.batch_dir_path(binding, batch_id)?;
        match fs::symlink_metadata(&dest) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(_) => return Err(Failure::Permission),
            Ok(_) => {}
        }
        read_verified_marker(&dest, binding, batch_id, payload_digest)?;
        remove_owned_tree_if_safe(&dest)?;
        Ok(true)
    }
}
