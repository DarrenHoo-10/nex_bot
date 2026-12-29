//! Independent snapshot manifest (`manifest.json`) metadata and private writer.
//!
//! Records dual-database watermarks, file sizes, SHA-256 digests, stripped CDC
//! summary, and `forget-journal.json` digest. Never claims PostgreSQL import
//! verification.
use super::{SnapshotError, paths::StagingDir};
use crate::forward::Checkpoint;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MANIFEST_VERSION: u32 = 1;
pub const MANIFEST_FILENAME: &str = "manifest.json";
pub const MANIFEST_KIND: &str = "forward_sqlite_snapshot";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotFileMeta {
    pub filename: String,
    pub bytes: u64,
    pub sha256: String,
    pub stripped_cdc_tables: Vec<String>,
    pub stripped_cdc_triggers: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgetJournalMeta {
    pub present: bool,
    pub sha256: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotManifest {
    pub version: u32,
    pub kind: String,
    pub workspace_key: String,
    pub generation: String,
    pub captured_at_ms: i64,
    pub checkpoint: Checkpoint,
    pub core_file: SnapshotFileMeta,
    pub runtime_file: SnapshotFileMeta,
    pub forget_journal: ForgetJournalMeta,
}

impl SnapshotManifest {
    pub(super) fn new(
        workspace_key: &str,
        checkpoint: Checkpoint,
        core_file: SnapshotFileMeta,
        runtime_file: SnapshotFileMeta,
        forget_journal: ForgetJournalMeta,
    ) -> Result<Self, SnapshotError> {
        let captured_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| SnapshotError::Io)?
            .as_millis();
        let captured_at_ms = i64::try_from(captured_at_ms).map_err(|_| SnapshotError::Io)?;
        let generation = checkpoint.core.generation.clone();
        Ok(Self {
            version: MANIFEST_VERSION,
            kind: MANIFEST_KIND.to_owned(),
            workspace_key: workspace_key.to_owned(),
            generation,
            captured_at_ms,
            checkpoint,
            core_file,
            runtime_file,
            forget_journal,
        })
    }
}

pub(super) fn write_manifest(
    staging: &StagingDir,
    manifest: &SnapshotManifest,
) -> Result<(u64, String), SnapshotError> {
    let mut bytes = serde_json::to_vec_pretty(manifest).map_err(|_| SnapshotError::Io)?;
    bytes.push(b'\n');
    let sha256 = super::paths::sha256_bytes(&bytes);
    let len = u64::try_from(bytes.len()).map_err(|_| SnapshotError::Io)?;
    staging.write_private_bytes(MANIFEST_FILENAME, &bytes)?;
    Ok((len, sha256))
}
