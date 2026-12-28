//! A shadow projection is not an active app import or permission to execute work.
use super::{
    Checkpoint,
    progress::{self, BatchKind},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub workspace_key: String,
    pub generation: String,
    pub target_wid: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
}

impl Binding {
    pub fn valid(&self) -> bool {
        progress::valid_hex(&self.workspace_key, 64)
            && progress::valid_hex(&self.generation, 32)
            && !self.target_wid.is_nil()
            && !self.cut_id.is_nil()
            && self.cut_epoch >= 0
    }
    pub fn matches(&self, cp: &Checkpoint) -> bool {
        self.valid()
            && cp.valid()
            && cp.core.workspace_key == self.workspace_key
            && cp.core.generation == self.generation
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Invalid,
    Binding,
    Privacy,
    Schema,
    Source,
    Busy,
    Storage,
    Rebuild,
    Conflict,
    Capacity,
    Integrity,
    UnknownCommit,
    Permission,
    Paused,
}

pub type Result<T> = std::result::Result<T, Failure>;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    pub binding: Binding,
    pub base: Option<Checkpoint>,
    pub checkpoint: Checkpoint,
    pub payload_digest: String,
}
impl Batch {
    pub fn kind(&self) -> BatchKind {
        if self.base.is_none() {
            BatchKind::Baseline
        } else {
            BatchKind::Incremental
        }
    }
    pub fn id(&self) -> Result<String> {
        if !self.binding.matches(&self.checkpoint)
            || self
                .base
                .as_ref()
                .is_some_and(|b| !self.checkpoint.advances(b))
        {
            return Err(Failure::Invalid);
        }
        progress::compute_batch_id(
            &self.binding.workspace_key,
            &self.binding.generation,
            self.binding.target_wid,
            self.kind(),
            self.base.as_ref(),
            &self.checkpoint,
            &self.payload_digest,
        )
        .map_err(|_| Failure::Invalid)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Block {
    pub projection: String,
    pub part: i64,
    pub rows: i64,
    pub digest: String,
    pub ciphertext: String,
}

pub struct Image {
    pub batch: Batch,
    pub blocks: Vec<Block>,
}

pub(crate) const MAX_BATCH_BYTES: usize = 2 * 1024 * 1024 * 1024;

pub fn payload_digest(blocks: &[Block]) -> Result<String> {
    use ring::digest::{Context, SHA256};
    use std::fmt::Write;
    if blocks.is_empty() || blocks.len() > 65_536 {
        return Err(Failure::Capacity);
    }
    let mut hash = Context::new(&SHA256);
    hash.update(b"nex.forward.projections.v1\0");
    let mut previous: Option<&Block> = None;
    let mut total = 0usize;
    for block in blocks {
        let len = block.ciphertext.len();
        total = total.checked_add(len).ok_or(Failure::Capacity)?;
        if len > 16 * 1024 * 1024 || total > MAX_BATCH_BYTES {
            return Err(Failure::Capacity);
        }
        if len == 0
            || !block.ciphertext.bytes().all(|b| b.is_ascii_graphic())
            || !progress::valid_hex(&block.digest, 64)
            || block.rows < 0
            || !(1..=128).contains(&block.projection.len())
            || !block
                .projection
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.'))
        {
            return Err(Failure::Invalid);
        }
        match previous {
            Some(prev) if prev.projection == block.projection => {
                if prev.rows == 0 || block.rows == 0 || prev.part.checked_add(1) != Some(block.part)
                {
                    return Err(Failure::Integrity);
                }
            }
            _ if block.part != 0 || previous.is_some_and(|p| p.projection >= block.projection) => {
                return Err(Failure::Integrity);
            }
            _ => {}
        }
        hash.update(block.projection.as_bytes());
        hash.update(b"\0");
        hash.update(&block.part.to_be_bytes());
        hash.update(&block.rows.to_be_bytes());
        hash.update(block.digest.as_bytes());
        previous = Some(block);
    }
    let mut hex = String::with_capacity(64);
    for b in hash.finish().as_ref() {
        write!(hex, "{b:02x}").map_err(|_| Failure::Integrity)?;
    }
    Ok(hex)
}
