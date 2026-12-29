use super::MAX_SAFE_INT;
use crate::forward::{
    Checkpoint, Source, Watermark,
    command::private,
    progress::valid_hex,
    wire::{Binding, Failure, Result},
};
use ring::{
    constant_time,
    digest::{SHA256, digest},
    hmac,
};
use std::{
    fmt::Write as _,
    fs::OpenOptions,
    io::Read,
    path::{Path, PathBuf},
};
use uuid::Uuid;
use zeroize::Zeroizing;

pub(super) const FREEZE_TAG: &str = "nex-freeze-v1";
pub(super) const FROZEN_TAG: &str = "nex-frozen-v1";
pub(super) const ROUTE_SIG_TAG: &str = "nex-route-v1";
pub(super) const MAX_PROOF_FILE_BYTES: usize = 4096;
pub(super) const MAX_MANIFEST_FILE_BYTES: usize = 64 * 1024;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct FreezeRequestRecord {
    pub workspace_key: String,
    pub generation: String,
    pub shadow_wid: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct FrozenProofRecord {
    pub workspace_key: String,
    pub generation: String,
    pub shadow_wid: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub checkpoint: Checkpoint,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct VerifiedHandoff {
    pub request: FreezeRequestRecord,
    pub frozen: FrozenProofRecord,
    pub request_sha256: String,
    pub frozen_sha256: String,
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let raw = digest(&SHA256, bytes);
    let mut out = String::with_capacity(64);
    for b in raw.as_ref() {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub(super) fn hmac_sha256_hex(key: &[u8; 32], message: &[u8]) -> String {
    let signer = hmac::Key::new(hmac::HMAC_SHA256, key);
    let tag = hmac::sign(&signer, message);
    let mut out = String::with_capacity(64);
    for b in tag.as_ref() {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub(super) fn decode_hex_32(raw: &str) -> Result<[u8; 32]> {
    if !valid_hex(raw, 64) {
        return Err(Failure::Integrity);
    }
    let bytes = raw.as_bytes();
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        _ => Err(Failure::Integrity),
    }
}

pub(super) fn verify_hmac_hex(key: &[u8; 32], message: &[u8], tag_hex: &str) -> Result<()> {
    let tag = decode_hex_32(tag_hex)?;
    let verifier = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::verify(&verifier, message, &tag).map_err(|_| Failure::Integrity)
}

pub(super) fn keys_equal(a: &[u8; 32], b: &[u8; 32]) -> bool {
    constant_time::verify_slices_are_equal(a, b).is_ok()
}

pub(super) fn slices_equal_ct(a: &[u8], b: &[u8]) -> bool {
    constant_time::verify_slices_are_equal(a, b).is_ok()
}

/// Strict non-negative safe decimal integer without leading zeros (except `"0"`).
pub(super) fn parse_safe_nonneg_i64(raw: &str) -> Result<i64> {
    let bytes = raw.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 16
        || !bytes.iter().all(u8::is_ascii_digit)
        || (bytes.len() > 1 && bytes[0] == b'0')
    {
        return Err(Failure::Invalid);
    }
    let value = raw.parse::<i64>().map_err(|_| Failure::Invalid)?;
    if !(0..=MAX_SAFE_INT).contains(&value) {
        return Err(Failure::Capacity);
    }
    Ok(value)
}

/// Strict positive safe decimal integer (`1..=MAX_SAFE_INT`) without leading zeros.
pub(super) fn parse_safe_pos_i64(raw: &str) -> Result<i64> {
    let value = parse_safe_nonneg_i64(raw)?;
    if value < 1 {
        return Err(Failure::Invalid);
    }
    Ok(value)
}

/// Strict non-nil lowercase hyphenated UUID (`xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`).
pub(super) fn parse_strict_uuid(raw: &str) -> Result<Uuid> {
    if raw.len() != 36 {
        return Err(Failure::Invalid);
    }
    let uuid = Uuid::parse_str(raw).map_err(|_| Failure::Invalid)?;
    if uuid.is_nil() || uuid.to_string() != raw {
        return Err(Failure::Invalid);
    }
    Ok(uuid)
}

/// Validates a two-line ASCII+LF signed file and returns line 1 (without trailing `\n`).
pub(super) fn parse_and_verify_two_line<'a>(raw: &'a [u8], key: &[u8; 32]) -> Result<&'a str> {
    if raw.is_empty()
        || raw.len() > MAX_PROOF_FILE_BYTES
        || !raw.is_ascii()
        || raw.contains(&b'\r')
        || !raw.ends_with(b"\n")
    {
        return Err(Failure::Integrity);
    }
    let text = std::str::from_utf8(raw).map_err(|_| Failure::Integrity)?;
    let body = text.strip_suffix('\n').ok_or(Failure::Integrity)?;
    let (line1, line2) = body.split_once('\n').ok_or(Failure::Integrity)?;
    if line1.is_empty()
        || line1.contains('\n')
        || line2.contains('\n')
        || line1.starts_with(' ')
        || line1.ends_with(' ')
        || line1.contains("  ")
        || !line1
            .bytes()
            .all(|b| b == b' ' || (0x21..=0x7e).contains(&b))
    {
        return Err(Failure::Integrity);
    }
    let signed_prefix = &raw[..line1.len() + 1];
    verify_hmac_hex(key, signed_prefix, line2)?;
    Ok(line1)
}

pub(crate) fn parse_freeze_request(raw: &[u8], key: &[u8; 32]) -> Result<FreezeRequestRecord> {
    let line1 = parse_and_verify_two_line(raw, key)?;
    let parts: Vec<&str> = line1.split(' ').collect();
    if parts.len() != 6 || parts[0] != FREEZE_TAG {
        return Err(Failure::Invalid);
    }
    let workspace_key = parts[1];
    let generation = parts[2];
    if !valid_hex(workspace_key, 64) || !valid_hex(generation, 32) {
        return Err(Failure::Invalid);
    }
    let shadow_wid = parse_strict_uuid(parts[3])?;
    let cut_id = parse_strict_uuid(parts[4])?;
    let cut_epoch = parse_safe_pos_i64(parts[5])?;
    if shadow_wid == cut_id {
        return Err(Failure::Binding);
    }
    Ok(FreezeRequestRecord {
        workspace_key: workspace_key.to_owned(),
        generation: generation.to_owned(),
        shadow_wid,
        cut_id,
        cut_epoch,
    })
}

pub(crate) fn parse_frozen_proof(raw: &[u8], key: &[u8; 32]) -> Result<FrozenProofRecord> {
    let line1 = parse_and_verify_two_line(raw, key)?;
    let parts: Vec<&str> = line1.split(' ').collect();
    if parts.len() != 10 || parts[0] != FROZEN_TAG {
        return Err(Failure::Invalid);
    }
    let workspace_key = parts[1];
    let generation = parts[2];
    if !valid_hex(workspace_key, 64) || !valid_hex(generation, 32) {
        return Err(Failure::Invalid);
    }
    let shadow_wid = parse_strict_uuid(parts[3])?;
    let cut_id = parse_strict_uuid(parts[4])?;
    let cut_epoch = parse_safe_pos_i64(parts[5])?;
    if shadow_wid == cut_id {
        return Err(Failure::Binding);
    }
    let core_schema = parse_safe_nonneg_i64(parts[6])?;
    let core_seq = parse_safe_nonneg_i64(parts[7])?;
    let runtime_schema = parse_safe_nonneg_i64(parts[8])?;
    let runtime_seq = parse_safe_nonneg_i64(parts[9])?;
    let checkpoint = Checkpoint {
        core: Watermark {
            source: Source::Core,
            workspace_key: workspace_key.to_owned(),
            generation: generation.to_owned(),
            schema_version: core_schema,
            seq: core_seq,
        },
        runtime: Watermark {
            source: Source::Runtime,
            workspace_key: workspace_key.to_owned(),
            generation: generation.to_owned(),
            schema_version: runtime_schema,
            seq: runtime_seq,
        },
    };
    if !checkpoint.valid() {
        return Err(Failure::Invalid);
    }
    Ok(FrozenProofRecord {
        workspace_key: workspace_key.to_owned(),
        generation: generation.to_owned(),
        shadow_wid,
        cut_id,
        cut_epoch,
        checkpoint,
    })
}

/// Pure in-memory verification of signed `<workspaceKey>.request` and
/// `<workspaceKey>.frozen` against the expected `Binding` and 32-byte handoff key.
pub(crate) fn verify_handoff_bytes(
    binding: &Binding,
    handoff_key: &[u8; 32],
    request_bytes: &[u8],
    frozen_bytes: &[u8],
) -> Result<VerifiedHandoff> {
    if !binding.valid() || !(1..=MAX_SAFE_INT).contains(&binding.cut_epoch) {
        return Err(Failure::Binding);
    }
    let request = parse_freeze_request(request_bytes, handoff_key)?;
    let frozen = parse_frozen_proof(frozen_bytes, handoff_key)?;
    if request.workspace_key != binding.workspace_key
        || request.generation != binding.generation
        || request.shadow_wid != binding.target_wid
        || request.cut_id != binding.cut_id
        || request.cut_epoch != binding.cut_epoch
        || frozen.workspace_key != binding.workspace_key
        || frozen.generation != binding.generation
        || frozen.shadow_wid != binding.target_wid
        || frozen.cut_id != binding.cut_id
        || frozen.cut_epoch != binding.cut_epoch
        || !binding.matches(&frozen.checkpoint)
    {
        return Err(Failure::Binding);
    }
    Ok(VerifiedHandoff {
        request,
        frozen,
        request_sha256: sha256_hex(request_bytes),
        frozen_sha256: sha256_hex(frozen_bytes),
    })
}

pub(super) fn check_trusted_private_dir(path: &Path) -> Result<PathBuf> {
    if !cfg!(unix) {
        return Err(Failure::Permission);
    }
    if !path.is_absolute() {
        return Err(Failure::Permission);
    }
    private(path, true).map_err(|_| Failure::Permission)?;
    let canonical = path.canonicalize().map_err(|_| Failure::Permission)?;
    if canonical != path {
        return Err(Failure::Permission);
    }
    Ok(canonical)
}

pub(super) fn check_disjoint_dirs(a: &Path, b: &Path) -> Result<()> {
    if !a.is_absolute() || !b.is_absolute() {
        return Err(Failure::Permission);
    }
    let ca = a.canonicalize().map_err(|_| Failure::Permission)?;
    let cb = b.canonicalize().map_err(|_| Failure::Permission)?;
    if ca == cb || ca.starts_with(&cb) || cb.starts_with(&ca) {
        return Err(Failure::Permission);
    }
    Ok(())
}

pub(super) fn read_private_bytes(dir: &Path, filename: &str, max_bytes: usize) -> Result<Vec<u8>> {
    if !cfg!(unix) {
        return Err(Failure::Permission);
    }
    if filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename == "."
        || filename == ".."
    {
        return Err(Failure::Invalid);
    }
    let path = dir.join(filename);
    private(&path, false).map_err(|_| Failure::Permission)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(&path).map_err(|_| Failure::Permission)?;
    let meta = file.metadata().map_err(|_| Failure::Permission)?;
    if !meta.is_file() || meta.len() > max_bytes as u64 {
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
    let expected = meta.len() as usize;
    let mut buf = Vec::with_capacity(expected);
    file.read_to_end(&mut buf).map_err(|_| Failure::Storage)?;
    if buf.len() != expected || buf.len() > max_bytes {
        return Err(Failure::Integrity);
    }
    Ok(buf)
}

pub(super) fn read_private_key(dir: &Path, filename: &str) -> Result<Zeroizing<[u8; 32]>> {
    let raw = read_private_bytes(dir, filename, 32)?;
    if raw.len() != 32 {
        return Err(Failure::Permission);
    }
    let mut key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&raw);
    Ok(key)
}

/// Reads and HMAC-verifies `<workspaceKey>.request` and `<workspaceKey>.frozen`
/// from an external trusted 0700 owner-only handoff directory using the
/// independent 0600 single-link 32-byte `<workspaceKey>.handoff-key`.
pub(crate) fn verify_handoff_proofs(
    handoff_dir: &Path,
    binding: &Binding,
) -> Result<VerifiedHandoff> {
    if !binding.valid() || !(1..=MAX_SAFE_INT).contains(&binding.cut_epoch) {
        return Err(Failure::Binding);
    }
    let dir = check_trusted_private_dir(handoff_dir)?;
    let key = read_private_key(&dir, &format!("{}.handoff-key", binding.workspace_key))?;
    let request_bytes = read_private_bytes(
        &dir,
        &format!("{}.request", binding.workspace_key),
        MAX_PROOF_FILE_BYTES,
    )?;
    let frozen_bytes = read_private_bytes(
        &dir,
        &format!("{}.frozen", binding.workspace_key),
        MAX_PROOF_FILE_BYTES,
    )?;
    verify_handoff_bytes(binding, &key, &request_bytes, &frozen_bytes)
}
