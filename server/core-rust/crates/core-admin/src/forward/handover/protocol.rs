use super::super::{
    Checkpoint, Source, Watermark,
    command::private,
    progress::valid_hex,
    wire::{Binding, Failure, Result},
};
use super::types::{FreezeRequestRecord, FrozenReceipt, MAX_SAFE_JS_INT, sha256_hex};
use crate::switch::files;
use ring::hmac;
use std::{
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path},
};
use uuid::Uuid;
use zeroize::Zeroizing;

const FREEZE_PREFIX: &str = "nex-freeze-v1";
const FROZEN_PREFIX: &str = "nex-frozen-v1";
const HANDOFF_KEY_BYTES: usize = 32;
const MAX_PROTOCOL_FILE_BYTES: u64 = 1024;

fn validate_dir_path(dir: &Path) -> Result<()> {
    if !dir.is_absolute()
        || dir
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(Failure::Permission);
    }
    for db_name in ["core.db", "runtime.db"] {
        if dir.join(db_name).symlink_metadata().is_ok() {
            return Err(Failure::Permission);
        }
    }
    private(dir, true).map_err(|_| Failure::Permission)?;
    Ok(())
}

fn open_private_regular(path: &Path, exact_size: Option<u64>, max_size: u64) -> Result<File> {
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
    if !meta.is_file() || meta.len() > max_size {
        return Err(Failure::Permission);
    }
    if let Some(expected) = exact_size {
        if meta.len() != expected {
            return Err(Failure::Permission);
        }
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

fn read_handoff_key(dir: &Path, workspace_key: &str) -> Result<Zeroizing<[u8; HANDOFF_KEY_BYTES]>> {
    if !valid_hex(workspace_key, 64) {
        return Err(Failure::Invalid);
    }
    validate_dir_path(dir)?;
    let key_path = dir.join(format!("{workspace_key}.handoff-key"));
    let mut file = open_private_regular(
        &key_path,
        Some(HANDOFF_KEY_BYTES as u64),
        HANDOFF_KEY_BYTES as u64,
    )?;
    let mut key = Zeroizing::new([0u8; HANDOFF_KEY_BYTES]);
    file.read_exact(&mut *key)
        .map_err(|_| Failure::Permission)?;
    Ok(key)
}

fn hex_decode_32(hex: &str) -> Result<[u8; 32]> {
    if !valid_hex(hex, 64) {
        return Err(Failure::Integrity);
    }
    let mut out = [0u8; 32];
    let bytes = hex.as_bytes();
    for (idx, slot) in out.iter_mut().enumerate() {
        let hi = nibble(bytes[idx * 2])?;
        let lo = nibble(bytes[idx * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Ok(out)
}

fn nibble(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        _ => Err(Failure::Integrity),
    }
}

fn parse_strict_safe_uint(token: &str, positive_only: bool) -> Result<i64> {
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Failure::Integrity);
    }
    if token.len() > 1 && token.starts_with('0') {
        return Err(Failure::Integrity);
    }
    let value: i64 = token.parse().map_err(|_| Failure::Integrity)?;
    if value > MAX_SAFE_JS_INT || (positive_only && value < 1) || value < 0 {
        return Err(Failure::Integrity);
    }
    Ok(value)
}

fn parse_strict_lower_uuid(token: &str) -> Result<Uuid> {
    if token.len() != 36
        || !token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-')
    {
        return Err(Failure::Integrity);
    }
    let uuid = Uuid::parse_str(token).map_err(|_| Failure::Integrity)?;
    if uuid.is_nil() || uuid.hyphenated().to_string() != token {
        return Err(Failure::Integrity);
    }
    Ok(uuid)
}

fn validate_handover_binding_core(binding: &Binding) -> Result<()> {
    if !binding.valid() || binding.cut_epoch < 1 || binding.cut_epoch > MAX_SAFE_JS_INT {
        return Err(Failure::Binding);
    }
    Ok(())
}

/// Formats Line 1 of `<workspaceKey>.request` per the shared Node/Rust
/// contract: `nex-freeze-v1 workspaceKey generation shadowWid cutId cutEpoch\n`.
pub(crate) fn format_freeze_request_line(binding: &Binding) -> Result<String> {
    validate_handover_binding_core(binding)?;
    let line = format!(
        "{FREEZE_PREFIX} {} {} {} {} {}\n",
        binding.workspace_key,
        binding.generation,
        binding.target_wid.hyphenated(),
        binding.cut_id.hyphenated(),
        binding.cut_epoch,
    );
    if !line.is_ascii() {
        return Err(Failure::Invalid);
    }
    Ok(line)
}

/// Produces the exact two-line LF-terminated ASCII `<workspaceKey>.request`
/// payload signed with HMAC-SHA256 over Line 1 (including its trailing LF).
pub(crate) fn sign_freeze_request_bytes(binding: &Binding, key: &[u8; 32]) -> Result<Vec<u8>> {
    let mut payload = format_freeze_request_line(binding)?;
    let signer = hmac::Key::new(hmac::HMAC_SHA256, key);
    let tag = hmac::sign(&signer, payload.as_bytes());
    for byte in tag.as_ref() {
        write!(payload, "{byte:02x}").map_err(|_| Failure::Storage)?;
    }
    payload.push('\n');
    Ok(payload.into_bytes())
}

/// Writes the signed `<workspaceKey>.request` atomically into the owner-only
/// `0700` handoff directory using the isolated `<workspaceKey>.handoff-key`.
///
/// Re-writing the exact identical request is idempotent; any existing
/// `<workspaceKey>.request` with different content fails with `Failure::Conflict`.
pub(crate) fn write_freeze_request(
    handoff_dir: &Path,
    binding: &Binding,
) -> Result<FreezeRequestRecord> {
    validate_handover_binding_core(binding)?;
    let key = read_handoff_key(handoff_dir, &binding.workspace_key)?;
    let bytes = sign_freeze_request_bytes(binding, &key)?;
    let request_digest = sha256_hex(&bytes);

    let dest = handoff_dir.join(format!("{}.request", binding.workspace_key));
    match dest.symlink_metadata() {
        Ok(_) => {
            let mut existing_file = open_private_regular(&dest, None, MAX_PROTOCOL_FILE_BYTES)?;
            let mut existing = Vec::new();
            existing_file
                .read_to_end(&mut existing)
                .map_err(|_| Failure::Storage)?;
            if existing == bytes {
                return Ok(FreezeRequestRecord {
                    binding: binding.clone(),
                    request_digest,
                    idempotent_reuse: true,
                });
            }
            return Err(Failure::Conflict);
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(Failure::Storage),
    }

    let tmp_path = handoff_dir.join(format!(".req-{}.tmp", Uuid::new_v4().simple()));
    let mut out = files::create(&tmp_path).map_err(|_| Failure::Storage)?;
    let pending = files::Temporary::file(tmp_path);
    out.write_all(&bytes)
        .and_then(|_| files::full_sync(&out))
        .map_err(|_| Failure::Storage)?;
    drop(out);
    fs::hard_link(pending.path(), &dest).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => Failure::Conflict,
        _ => Failure::Storage,
    })?;
    drop(pending);
    files::sync_dir(handoff_dir).map_err(|_| Failure::Storage)?;

    Ok(FreezeRequestRecord {
        binding: binding.clone(),
        request_digest,
        idempotent_reuse: false,
    })
}

/// Strictly parses and constant-time-verifies `<workspaceKey>.frozen` bytes
/// against `expected` binding and the account's 32-byte `.handoff-key`.
pub(crate) fn parse_and_verify_frozen_bytes(
    raw: &[u8],
    expected: &Binding,
    key: &[u8; 32],
) -> Result<FrozenReceipt> {
    validate_handover_binding_core(expected)?;
    if raw.is_empty()
        || raw.len() as u64 > MAX_PROTOCOL_FILE_BYTES
        || !raw.is_ascii()
        || raw.contains(&b'\r')
        || !raw.ends_with(b"\n")
    {
        return Err(Failure::Integrity);
    }
    let text = std::str::from_utf8(raw).map_err(|_| Failure::Integrity)?;
    let trimmed = &text[..text.len() - 1];
    let mut lines = trimmed.split('\n');
    let line1 = lines.next().ok_or(Failure::Integrity)?;
    let line2 = lines.next().ok_or(Failure::Integrity)?;
    if lines.next().is_some() {
        return Err(Failure::Integrity);
    }

    let expected_mac = hex_decode_32(line2)?;
    let signed_part = format!("{line1}\n");
    let verifier = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::verify(&verifier, signed_part.as_bytes(), &expected_mac)
        .map_err(|_| Failure::Integrity)?;

    let tokens: Vec<&str> = line1.split(' ').collect();
    if tokens.len() != 10 || tokens[0] != FROZEN_PREFIX {
        return Err(Failure::Integrity);
    }
    let workspace_key = tokens[1];
    let generation = tokens[2];
    let shadow_wid = parse_strict_lower_uuid(tokens[3])?;
    let cut_id = parse_strict_lower_uuid(tokens[4])?;
    let cut_epoch = parse_strict_safe_uint(tokens[5], true)?;
    let core_schema = parse_strict_safe_uint(tokens[6], false)?;
    let core_seq = parse_strict_safe_uint(tokens[7], false)?;
    let runtime_schema = parse_strict_safe_uint(tokens[8], false)?;
    let runtime_seq = parse_strict_safe_uint(tokens[9], false)?;

    if !valid_hex(workspace_key, 64) || !valid_hex(generation, 32) {
        return Err(Failure::Integrity);
    }
    if workspace_key != expected.workspace_key
        || generation != expected.generation
        || shadow_wid != expected.target_wid
        || cut_id != expected.cut_id
        || cut_epoch != expected.cut_epoch
    {
        return Err(Failure::Binding);
    }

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
    if !expected.matches(&checkpoint) {
        return Err(Failure::Integrity);
    }

    Ok(FrozenReceipt {
        binding: expected.clone(),
        checkpoint,
        receipt_digest: sha256_hex(raw),
    })
}

/// Reads and verifies `<workspaceKey>.frozen` from the private `0700` handoff
/// directory using `<workspaceKey>.handoff-key`.
pub(crate) fn read_and_verify_frozen(
    handoff_dir: &Path,
    expected: &Binding,
) -> Result<FrozenReceipt> {
    validate_handover_binding_core(expected)?;
    let key = read_handoff_key(handoff_dir, &expected.workspace_key)?;
    let frozen_path = handoff_dir.join(format!("{}.frozen", expected.workspace_key));
    let mut file = open_private_regular(&frozen_path, None, MAX_PROTOCOL_FILE_BYTES)?;
    let mut raw = Vec::new();
    file.read_to_end(&mut raw).map_err(|_| Failure::Storage)?;
    parse_and_verify_frozen_bytes(&raw, expected, &key)
}
