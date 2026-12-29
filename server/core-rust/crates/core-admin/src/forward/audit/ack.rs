use super::{AuditScope, AuditSummary, shadow};
use crate::{
    forward::{
        command::private,
        progress::{CheckpointSummary, ProgressSummary, SyncStatus, TargetCommitProof},
        wire::{Batch, Failure, Result},
    },
    switch::files,
};
use ring::hmac;
use std::{
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::Path,
};
use uuid::Uuid;
use zeroize::Zeroizing;

fn open_private(path: &Path, size: usize) -> Result<File> {
    private(path, false).map_err(|_| Failure::Permission)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|_| Failure::Permission)?;
    let meta = file.metadata().map_err(|_| Failure::Permission)?;
    if !meta.is_file() || meta.len() != size as u64 {
        return Err(Failure::Permission);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != nix::unistd::geteuid().as_raw()
            || meta.mode() & 0o7777 != 0o600
            || meta.nlink() != 1
        {
            return Err(Failure::Permission);
        }
    }
    Ok(file)
}

impl AuditSummary {
    pub(super) fn ack_line(
        &self,
        batch: &Batch,
        proof: &TargetCommitProof,
        progress: &ProgressSummary,
    ) -> Result<String> {
        let id = shadow::validate_inputs(batch, proof)?;
        let cp = &batch.checkpoint;
        if self.scope != AuditScope::ShadowOnly
            || self.app_activation_permitted
            || self.batch_id != id
            || self.target_commit_receipt != proof.target_commit_receipt
            || self.committed_at_ms != proof.committed_at_ms
            || self.core_schema_version != cp.core.schema_version
            || self.core_seq != cp.core.seq
            || self.runtime_schema_version != cp.runtime.schema_version
            || self.runtime_seq != cp.runtime.seq
            || progress.workspace_key != proof.workspace_key
            || progress.generation != proof.generation
            || progress.target_wid != proof.target_wid
            || progress.status != SyncStatus::Ready
            || progress.needs_rebuild
            || !progress.baseline_confirmed
            || progress.in_flight_batch.is_some()
            || progress.last_confirmed_batch_id.as_ref() != Some(&id)
            || progress.last_confirmed_at_ms != Some(proof.committed_at_ms)
            || progress.confirmed_checkpoint
                != Some(CheckpointSummary {
                    core_schema_version: cp.core.schema_version,
                    core_seq: cp.core.seq,
                    runtime_schema_version: cp.runtime.schema_version,
                    runtime_seq: cp.runtime.seq,
                })
        {
            return Err(Failure::Conflict);
        }
        if [
            cp.core.schema_version,
            cp.core.seq,
            cp.runtime.schema_version,
            cp.runtime.seq,
        ]
        .into_iter()
        .any(|n| n > 9_007_199_254_740_991)
        {
            return Err(Failure::Capacity);
        }
        Ok(format!(
            "nex-cdc-ack-v1 {} {} {} {} {} {} {} {} {} {}\n",
            proof.workspace_key,
            proof.generation,
            proof.target_wid,
            id,
            proof.payload_digest,
            proof.target_commit_receipt,
            cp.core.schema_version,
            cp.core.seq,
            cp.runtime.schema_version,
            cp.runtime.seq
        ))
    }

    pub(in crate::forward) fn publish_ack(
        &self,
        dir: &Path,
        batch: &Batch,
        proof: &TargetCommitProof,
        progress: &ProgressSummary,
    ) -> Result<()> {
        if !cfg!(unix) {
            return Err(Failure::Permission);
        }
        let mut line = self.ack_line(batch, proof, progress)?;
        private(dir, true).map_err(|_| Failure::Permission)?;
        let path = |suffix: &str| dir.join(format!("{}.{suffix}", proof.workspace_key));
        let binding = format!("{} {}\n", proof.generation, proof.target_wid);
        let mut guard = open_private(&path("binding"), binding.len())?;
        guard.try_lock().map_err(|_| Failure::Busy)?;
        let mut actual = vec![0u8; binding.len()];
        guard
            .read_exact(&mut actual)
            .map_err(|_| Failure::Permission)?;
        if actual != binding.as_bytes() {
            return Err(Failure::Binding);
        }
        let mut key = Zeroizing::new([0u8; 32]);
        open_private(&path("key"), key.len())?
            .read_exact(&mut *key)
            .map_err(|_| Failure::Permission)?;
        let signer = hmac::Key::new(hmac::HMAC_SHA256, &*key);
        let tag = hmac::sign(&signer, line.as_bytes());
        for byte in tag.as_ref() {
            write!(line, "{byte:02x}").map_err(|_| Failure::Storage)?;
        }
        line.push('\n');
        let dest = path("ack");
        match dest.symlink_metadata() {
            Ok(_) => private(&dest, false).map_err(|_| Failure::Permission)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err(Failure::Storage),
        }
        let tmp = dir.join(Uuid::new_v4().to_string());
        let mut out = files::create(&tmp).map_err(|_| Failure::Storage)?;
        let pending = files::Temporary::file(tmp);
        out.write_all(line.as_bytes())
            .and_then(|_| files::full_sync(&out))
            .map_err(|_| Failure::Storage)?;
        drop(out);
        fs::rename(pending.path(), dest).map_err(|_| Failure::Storage)?;
        files::sync_dir(dir).map_err(|_| Failure::Storage)
    }
}
