//! Typed value canonicalization, keyed HMAC content digest, and authenticated
//! `WorkspaceCipher` block sealing and verification for shadow projections.
use super::super::{
    progress,
    wire::{self, Binding, Block, Failure},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use core_domain::legacy_crypto::WorkspaceCipher;
use ring::{constant_time, hmac};
use rusqlite::types::Value;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use zeroize::Zeroizing;

const ENVELOPE_VERSION: u8 = 1;
const AEAD_KEY_DOMAIN: &[u8] = b"nex.forward.shadow.aead.v1\0";
const DIGEST_KEY_DOMAIN: &[u8] = b"nex.forward.shadow.digest.v1\0";
const BLOCK_DIGEST_DOMAIN: &[u8] = b"nex.forward.shadow.block.v1\0";

pub(super) const MAX_BLOCKS_PER_BATCH: usize = 65_536;
pub(super) const MAX_BLOCK_CIPHERTEXT: usize = 16 * 1024 * 1024;
pub(super) const MAX_BATCH_CIPHERTEXT: usize = wire::MAX_BATCH_BYTES;
const MAX_CHUNK_ROWS: usize = 512;
const MAX_CHUNK_ESTIMATED_BYTES: usize = 2 * 1024 * 1024;
const MAX_SAFE_INT: u64 = 9_007_199_254_740_991;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ColumnMeta {
    pub name: String,
    pub kind: String,
    pub encrypted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", deny_unknown_fields)]
pub(crate) enum TypedValue {
    #[serde(rename = "n")]
    Null,
    #[serde(rename = "i")]
    Integer(i64),
    #[serde(rename = "f")]
    RealBits(u64),
    #[serde(rename = "s")]
    Text(String),
    #[serde(rename = "b")]
    BlobBase64(String),
}

/// Scoped read-only view of a cryptographically authenticated shadow block.
/// Intentionally implements neither `Debug`, `Display`, `Serialize`, nor `Clone`
/// so decrypted typed values cannot escape or leak into logs or reports.
pub(crate) struct DecodedBlock<'a> {
    projection: &'a str,
    part: i64,
    rows: i64,
    columns: &'a [ColumnMeta],
    data: &'a [Vec<TypedValue>],
}

impl<'a> DecodedBlock<'a> {
    pub(crate) fn projection(&self) -> &'a str {
        self.projection
    }

    pub(crate) fn part(&self) -> i64 {
        self.part
    }

    pub(crate) fn row_count(&self) -> i64 {
        self.rows
    }

    pub(crate) fn columns(&self) -> &'a [ColumnMeta] {
        self.columns
    }

    pub(crate) fn rows(&self) -> &'a [Vec<TypedValue>] {
        self.data
    }
}

impl TypedValue {
    pub(crate) fn from_sqlite(value: &Value, internal_i64: bool) -> wire::Result<Self> {
        match value {
            Value::Null => Ok(Self::Null),
            Value::Integer(n) => {
                if !internal_i64 && n.unsigned_abs() > MAX_SAFE_INT {
                    return Err(Failure::Integrity);
                }
                Ok(Self::Integer(*n))
            }
            Value::Real(n) => {
                if !n.is_finite() {
                    return Err(Failure::Integrity);
                }
                Ok(Self::RealBits(n.to_bits()))
            }
            Value::Text(s) => {
                if s.contains('\0') {
                    return Err(Failure::Integrity);
                }
                Ok(Self::Text(s.clone()))
            }
            Value::Blob(bytes) => Ok(Self::BlobBase64(STANDARD.encode(bytes))),
        }
    }

    pub(crate) fn from_value_ref(
        value: rusqlite::types::ValueRef<'_>,
        internal_i64: bool,
    ) -> wire::Result<Self> {
        match value {
            rusqlite::types::ValueRef::Null => Ok(Self::Null),
            rusqlite::types::ValueRef::Integer(n) => {
                if !internal_i64 && n.unsigned_abs() > MAX_SAFE_INT {
                    return Err(Failure::Integrity);
                }
                Ok(Self::Integer(n))
            }
            rusqlite::types::ValueRef::Real(n) => {
                if !n.is_finite() {
                    return Err(Failure::Integrity);
                }
                Ok(Self::RealBits(n.to_bits()))
            }
            rusqlite::types::ValueRef::Text(raw) => {
                let text = std::str::from_utf8(raw).map_err(|_| Failure::Integrity)?;
                if text.contains('\0') {
                    return Err(Failure::Integrity);
                }
                Ok(Self::Text(text.to_owned()))
            }
            rusqlite::types::ValueRef::Blob(bytes) => Ok(Self::BlobBase64(STANDARD.encode(bytes))),
        }
    }

    pub(crate) fn text(s: String) -> wire::Result<Self> {
        if s.contains('\0') {
            return Err(Failure::Integrity);
        }
        Ok(Self::Text(s))
    }

    pub(crate) fn opt_text(s: Option<String>) -> wire::Result<Self> {
        match s {
            Some(v) => Self::text(v),
            None => Ok(Self::Null),
        }
    }

    pub(crate) fn blob(bytes: &[u8]) -> Self {
        Self::BlobBase64(STANDARD.encode(bytes))
    }

    fn estimated_json_bytes(&self) -> usize {
        match self {
            Self::Null => 9,
            Self::Integer(_) => 32,
            Self::RealBits(_) => 32,
            Self::Text(s) => 16 + s.len().saturating_mul(2),
            Self::BlobBase64(s) => 16 + s.len(),
        }
    }

    fn validate_and_decode_blob(&self) -> wire::Result<Option<Vec<u8>>> {
        match self {
            Self::Null | Self::Integer(_) => Ok(None),
            Self::RealBits(bits) => {
                if !f64::from_bits(*bits).is_finite() {
                    return Err(Failure::Integrity);
                }
                Ok(None)
            }
            Self::Text(s) => {
                if s.contains('\0') {
                    return Err(Failure::Integrity);
                }
                Ok(None)
            }
            Self::BlobBase64(encoded) => {
                let raw = STANDARD.decode(encoded).map_err(|_| Failure::Integrity)?;
                if STANDARD.encode(&raw) != *encoded {
                    return Err(Failure::Integrity);
                }
                Ok(Some(raw))
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BlockEnvelope {
    v: u8,
    binding: Binding,
    projection: String,
    part: i64,
    rows: i64,
    columns: Vec<ColumnMeta>,
    data: Vec<Vec<TypedValue>>,
}

pub(super) fn valid_projection_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.'))
}

fn update_binding(ctx: &mut hmac::Context, binding: &Binding) {
    ctx.update(&(binding.workspace_key.len() as u64).to_be_bytes());
    ctx.update(binding.workspace_key.as_bytes());
    ctx.update(&(binding.generation.len() as u64).to_be_bytes());
    ctx.update(binding.generation.as_bytes());
    ctx.update(binding.target_wid.as_bytes());
    ctx.update(binding.cut_id.as_bytes());
    ctx.update(&binding.cut_epoch.to_be_bytes());
}

fn derive_block_aead_key(
    key: &[u8; 32],
    binding: &Binding,
    projection: &str,
    part: i64,
    rows: i64,
) -> Zeroizing<[u8; 32]> {
    let master = hmac::Key::new(hmac::HMAC_SHA256, key);
    let mut ctx = hmac::Context::with_key(&master);
    ctx.update(AEAD_KEY_DOMAIN);
    update_binding(&mut ctx, binding);
    ctx.update(&(projection.len() as u64).to_be_bytes());
    ctx.update(projection.as_bytes());
    ctx.update(&part.to_be_bytes());
    ctx.update(&rows.to_be_bytes());
    let tag = ctx.sign();
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(tag.as_ref());
    out
}

fn derive_digest_key(key: &[u8; 32]) -> hmac::Key {
    let master = hmac::Key::new(hmac::HMAC_SHA256, key);
    let derived = Zeroizing::new(hmac::sign(&master, DIGEST_KEY_DOMAIN).as_ref().to_vec());
    hmac::Key::new(hmac::HMAC_SHA256, &derived)
}

fn compute_block_digest(
    digest_key: &hmac::Key,
    binding: &Binding,
    projection: &str,
    part: i64,
    rows: i64,
    columns: &[ColumnMeta],
    data: &[Vec<TypedValue>],
) -> wire::Result<String> {
    let mut ctx = hmac::Context::with_key(digest_key);
    ctx.update(BLOCK_DIGEST_DOMAIN);
    update_binding(&mut ctx, binding);
    ctx.update(&(projection.len() as u64).to_be_bytes());
    ctx.update(projection.as_bytes());
    ctx.update(&part.to_be_bytes());
    ctx.update(&rows.to_be_bytes());

    ctx.update(&(columns.len() as u64).to_be_bytes());
    for col in columns {
        ctx.update(&(col.name.len() as u64).to_be_bytes());
        ctx.update(col.name.as_bytes());
        ctx.update(&(col.kind.len() as u64).to_be_bytes());
        ctx.update(col.kind.as_bytes());
        ctx.update(&[u8::from(col.encrypted)]);
    }

    ctx.update(&(data.len() as u64).to_be_bytes());
    for row in data {
        if row.len() != columns.len() {
            return Err(Failure::Integrity);
        }
        ctx.update(&(row.len() as u64).to_be_bytes());
        for value in row {
            match value {
                TypedValue::Null => {
                    ctx.update(&[0u8]);
                    ctx.update(&0u64.to_be_bytes());
                }
                TypedValue::Integer(n) => {
                    ctx.update(&[1u8]);
                    ctx.update(&8u64.to_be_bytes());
                    ctx.update(&n.to_be_bytes());
                }
                TypedValue::RealBits(bits) => {
                    if !f64::from_bits(*bits).is_finite() {
                        return Err(Failure::Integrity);
                    }
                    ctx.update(&[2u8]);
                    ctx.update(&8u64.to_be_bytes());
                    ctx.update(&bits.to_be_bytes());
                }
                TypedValue::Text(s) => {
                    if s.contains('\0') {
                        return Err(Failure::Integrity);
                    }
                    ctx.update(&[3u8]);
                    ctx.update(&(s.len() as u64).to_be_bytes());
                    ctx.update(s.as_bytes());
                }
                TypedValue::BlobBase64(_) => {
                    let raw = value
                        .validate_and_decode_blob()?
                        .ok_or(Failure::Integrity)?;
                    ctx.update(&[4u8]);
                    ctx.update(&(raw.len() as u64).to_be_bytes());
                    ctx.update(&raw);
                }
            }
        }
    }

    let tag = ctx.sign();
    let mut hex = String::with_capacity(64);
    for byte in tag.as_ref() {
        write!(hex, "{byte:02x}").map_err(|_| Failure::Integrity)?;
    }
    Ok(hex)
}

pub(super) struct BatchSink<'a> {
    binding: &'a Binding,
    key: &'a [u8; 32],
    digest_key: hmac::Key,
    blocks: Vec<Block>,
    total_ciphertext: usize,
}

impl<'a> BatchSink<'a> {
    pub(super) fn new(binding: &'a Binding, key: &'a [u8; 32]) -> Self {
        Self {
            binding,
            key,
            digest_key: derive_digest_key(key),
            blocks: Vec::new(),
            total_ciphertext: 0,
        }
    }

    pub(super) fn begin_projection(
        &mut self,
        projection: &str,
        columns: Vec<ColumnMeta>,
    ) -> wire::Result<ProjectionBuilder<'_, 'a>> {
        if !valid_projection_name(projection) || columns.is_empty() {
            return Err(Failure::Invalid);
        }
        Ok(ProjectionBuilder {
            sink: self,
            projection: projection.to_owned(),
            columns,
            part: 0,
            buffered: Vec::new(),
            estimated_bytes: 0,
            emitted_any: false,
        })
    }

    fn seal_block(
        &mut self,
        projection: &str,
        part: i64,
        columns: &[ColumnMeta],
        data: Vec<Vec<TypedValue>>,
    ) -> wire::Result<()> {
        if self.blocks.len() >= MAX_BLOCKS_PER_BATCH {
            return Err(Failure::Capacity);
        }
        let rows = i64::try_from(data.len()).map_err(|_| Failure::Capacity)?;
        if part > 0 && rows == 0 {
            return Err(Failure::Integrity);
        }
        let digest = compute_block_digest(
            &self.digest_key,
            self.binding,
            projection,
            part,
            rows,
            columns,
            &data,
        )?;
        let envelope = BlockEnvelope {
            v: ENVELOPE_VERSION,
            binding: self.binding.clone(),
            projection: projection.to_owned(),
            part,
            rows,
            columns: columns.to_vec(),
            data,
        };
        let aead_key = derive_block_aead_key(self.key, self.binding, projection, part, rows);
        let cipher =
            WorkspaceCipher::from_workspace_key(&*aead_key).map_err(|_| Failure::Integrity)?;
        let ciphertext = cipher
            .encrypt_json(&envelope)
            .map_err(|_| Failure::Integrity)?;
        let len = ciphertext.len();
        if len == 0 || !ciphertext.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Failure::Integrity);
        }
        if len > MAX_BLOCK_CIPHERTEXT {
            return Err(Failure::Capacity);
        }
        let next_total = self
            .total_ciphertext
            .checked_add(len)
            .ok_or(Failure::Capacity)?;
        if next_total > MAX_BATCH_CIPHERTEXT {
            return Err(Failure::Capacity);
        }
        self.total_ciphertext = next_total;
        self.blocks.push(Block {
            projection: projection.to_owned(),
            part,
            rows,
            digest,
            ciphertext,
        });
        Ok(())
    }

    pub(super) fn finish(self) -> wire::Result<Vec<Block>> {
        if self.blocks.is_empty() {
            return Err(Failure::Capacity);
        }
        Ok(self.blocks)
    }
}

pub(super) struct ProjectionBuilder<'s, 'a> {
    sink: &'s mut BatchSink<'a>,
    projection: String,
    columns: Vec<ColumnMeta>,
    part: i64,
    buffered: Vec<Vec<TypedValue>>,
    estimated_bytes: usize,
    emitted_any: bool,
}

impl ProjectionBuilder<'_, '_> {
    pub(super) fn push_row(&mut self, row: Vec<TypedValue>) -> wire::Result<()> {
        if row.len() != self.columns.len() {
            return Err(Failure::Integrity);
        }
        let row_bytes: usize = row.iter().map(TypedValue::estimated_json_bytes).sum();
        if !self.buffered.is_empty()
            && (self.buffered.len() >= MAX_CHUNK_ROWS
                || self.estimated_bytes.saturating_add(row_bytes) > MAX_CHUNK_ESTIMATED_BYTES)
        {
            self.flush()?;
        }
        self.buffered.push(row);
        self.estimated_bytes = self.estimated_bytes.saturating_add(row_bytes);
        if self.buffered.len() >= MAX_CHUNK_ROWS
            || self.estimated_bytes >= MAX_CHUNK_ESTIMATED_BYTES
        {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> wire::Result<()> {
        if self.buffered.is_empty() {
            return Ok(());
        }
        let rows = std::mem::take(&mut self.buffered);
        self.estimated_bytes = 0;
        let part = self.part;
        self.sink
            .seal_block(&self.projection, part, &self.columns, rows)?;
        self.part = self.part.checked_add(1).ok_or(Failure::Capacity)?;
        self.emitted_any = true;
        Ok(())
    }

    pub(super) fn finish(mut self) -> wire::Result<()> {
        if !self.buffered.is_empty() {
            self.flush()?;
        }
        if !self.emitted_any {
            self.sink
                .seal_block(&self.projection, 0, &self.columns, Vec::new())?;
        }
        Ok(())
    }
}

pub(super) fn verify_block(binding: &Binding, block: &Block, key: &[u8; 32]) -> wire::Result<()> {
    inspect_block(binding, block, key, |_| Ok(()))
}

pub(super) fn inspect_block<T>(
    binding: &Binding,
    block: &Block,
    key: &[u8; 32],
    visit: impl FnOnce(DecodedBlock<'_>) -> wire::Result<T>,
) -> wire::Result<T> {
    if !binding.valid() {
        return Err(Failure::Binding);
    }
    if block.ciphertext.len() > MAX_BLOCK_CIPHERTEXT {
        return Err(Failure::Capacity);
    }
    if block.ciphertext.is_empty()
        || !block.ciphertext.bytes().all(|b| b.is_ascii_graphic())
        || !progress::valid_hex(&block.digest, 64)
        || block.part < 0
        || block.rows < 0
        || !valid_projection_name(&block.projection)
    {
        return Err(Failure::Invalid);
    }
    if block.part > 0 && block.rows == 0 {
        return Err(Failure::Integrity);
    }

    let aead_key = derive_block_aead_key(key, binding, &block.projection, block.part, block.rows);
    let cipher = WorkspaceCipher::from_workspace_key(&*aead_key).map_err(|_| Failure::Integrity)?;
    let env: BlockEnvelope = cipher
        .decrypt_json(&block.ciphertext)
        .map_err(|_| Failure::Integrity)?;

    if env.v != ENVELOPE_VERSION
        || env.binding != *binding
        || env.projection != block.projection
        || env.part != block.part
        || env.rows != block.rows
        || i64::try_from(env.data.len()) != Ok(block.rows)
        || env.columns.is_empty()
        || env
            .columns
            .iter()
            .any(|c| c.name.is_empty() || c.kind.is_empty())
    {
        return Err(Failure::Integrity);
    }

    for row in &env.data {
        if row.len() != env.columns.len() {
            return Err(Failure::Integrity);
        }
        for cell in row {
            cell.validate_and_decode_blob()?;
        }
    }

    let digest_key = derive_digest_key(key);
    let expected = compute_block_digest(
        &digest_key,
        binding,
        &env.projection,
        env.part,
        env.rows,
        &env.columns,
        &env.data,
    )?;
    constant_time::verify_slices_are_equal(expected.as_bytes(), block.digest.as_bytes())
        .map_err(|_| Failure::Integrity)?;
    let view = DecodedBlock {
        projection: &env.projection,
        part: env.part,
        rows: env.rows,
        columns: &env.columns,
        data: &env.data,
    };
    visit(view)
}
