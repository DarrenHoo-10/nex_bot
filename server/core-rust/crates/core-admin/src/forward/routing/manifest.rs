use super::{
    MAX_SAFE_INT, PUBLIC_ORIGIN, ROUTE_PREFIX,
    approval::{OperatorApprovalRecord, check_and_record_consumed_approval},
    handoff::{
        MAX_MANIFEST_FILE_BYTES, MAX_PROOF_FILE_BYTES, ROUTE_SIG_TAG, check_disjoint_dirs,
        check_trusted_private_dir, hmac_sha256_hex, keys_equal, parse_and_verify_two_line,
        parse_safe_nonneg_i64, parse_safe_pos_i64, parse_strict_uuid, read_private_bytes,
        read_private_key, sha256_hex, slices_equal_ct, verify_handoff_proofs,
    },
    proof::{
        AdmissionInput, ExplicitSwitchApproval, VerifiedAdmission, evaluate_admission,
        is_allowed_migrated_edge_port, valid_timestamp, valid_workspace_core_id,
        validate_explicit_approval,
    },
};
use crate::{
    forward::{
        progress::valid_hex,
        wire::{Binding, Failure, Result},
    },
    switch::files,
};
use core_domain::site::config::ISSUER;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
};
use uuid::Uuid;

pub(super) const MANIFEST_VERSION: u8 = 1;
pub(super) const MANIFEST_KIND: &str = "forward-single-account-route";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RouteState {
    Staged,
    Active,
    Revoked,
}

impl RouteState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Staged => "staged",
            Self::Active => "active",
            Self::Revoked => "revoked",
        }
    }

    fn parse(raw: &str) -> Result<Self> {
        match raw {
            "staged" => Ok(Self::Staged),
            "active" => Ok(Self::Active),
            "revoked" => Ok(Self::Revoked),
            _ => Err(Failure::Invalid),
        }
    }
}

/// Private signed single-account routing manifest consumed by `ops/forward/gate.mjs`
/// and `ops/forward/route.py`. Contains no plaintext email, phone, subject, keys,
/// DB URLs, or local filesystem paths.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct RouteManifest {
    pub version: u8,
    pub kind: String,
    pub state: RouteState,
    pub explicit_switch_confirmed: bool,
    pub issuer: String,
    pub public_origin: String,
    pub route_prefix: String,
    pub workspace_key: String,
    pub generation: String,
    pub shadow_wid: Uuid,
    pub edge_wid: Uuid,
    pub app_wid: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub core_schema_version: i64,
    pub core_seq: i64,
    pub runtime_schema_version: i64,
    pub runtime_seq: i64,
    pub edge_public_port: u16,
    pub workspace_core_id: String,
    pub email_hint_sha256: String,
    pub phone_hint_sha256: Option<String>,
    pub request_proof_sha256: String,
    pub frozen_proof_sha256: String,
    pub source_snapshot_digest: String,
    pub shadow_batch_id: String,
    pub shadow_commit_receipt: String,
    pub import_seal_digest: String,
    pub asset_manifest_sha256: String,
    pub lease_proof_digest: String,
    pub acceptance_digest: String,
    pub approval_token_sha256: Option<String>,
    pub generated_at_ms: i64,
}

#[derive(Deserialize)]
#[serde(transparent)]
struct NamedManifest(#[serde(deserialize_with = "files::named")] RouteManifest);

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PublishedRoute {
    pub manifest: RouteManifest,
    pub manifest_sha256: String,
    pub sig_sha256: String,
}

impl RouteManifest {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.version != MANIFEST_VERSION
            || self.kind != MANIFEST_KIND
            || self.issuer != ISSUER
            || self.public_origin != PUBLIC_ORIGIN
            || self.route_prefix != ROUTE_PREFIX
            || !valid_hex(&self.workspace_key, 64)
            || !valid_hex(&self.generation, 32)
            || !(1..=MAX_SAFE_INT).contains(&self.cut_epoch)
            || !(0..=MAX_SAFE_INT).contains(&self.core_schema_version)
            || !(0..=MAX_SAFE_INT).contains(&self.core_seq)
            || !(0..=MAX_SAFE_INT).contains(&self.runtime_schema_version)
            || !(0..=MAX_SAFE_INT).contains(&self.runtime_seq)
            || !is_allowed_migrated_edge_port(self.edge_public_port)
            || !valid_workspace_core_id(&self.workspace_core_id)
            || !valid_hex(&self.email_hint_sha256, 64)
            || !valid_hex(&self.request_proof_sha256, 64)
            || !valid_hex(&self.frozen_proof_sha256, 64)
            || !valid_hex(&self.source_snapshot_digest, 64)
            || !valid_hex(&self.shadow_batch_id, 64)
            || !valid_hex(&self.shadow_commit_receipt, 64)
            || !valid_hex(&self.import_seal_digest, 64)
            || !valid_hex(&self.asset_manifest_sha256, 64)
            || !valid_hex(&self.lease_proof_digest, 64)
            || !valid_hex(&self.acceptance_digest, 64)
            || !valid_timestamp(self.generated_at_ms)
        {
            return Err(Failure::Invalid);
        }
        if let Some(phone) = &self.phone_hint_sha256
            && (!valid_hex(phone, 64) || phone == &self.email_hint_sha256)
        {
            return Err(Failure::Invalid);
        }
        let ids = [self.shadow_wid, self.edge_wid, self.app_wid, self.cut_id];
        if ids.iter().any(Uuid::is_nil) {
            return Err(Failure::Binding);
        }
        for i in 0..ids.len() {
            for j in (i + 1)..ids.len() {
                if ids[i] == ids[j] {
                    return Err(Failure::Binding);
                }
            }
        }
        match self.state {
            RouteState::Active => {
                if !self.explicit_switch_confirmed {
                    return Err(Failure::Permission);
                }
                let Some(token) = &self.approval_token_sha256 else {
                    return Err(Failure::Permission);
                };
                if !valid_hex(token, 64) {
                    return Err(Failure::Invalid);
                }
            }
            RouteState::Staged => {
                if self.explicit_switch_confirmed || self.approval_token_sha256.is_some() {
                    return Err(Failure::Invalid);
                }
            }
            RouteState::Revoked => {
                if self.explicit_switch_confirmed {
                    return Err(Failure::Invalid);
                }
                if let Some(token) = &self.approval_token_sha256
                    && !valid_hex(token, 64)
                {
                    return Err(Failure::Invalid);
                }
            }
        }
        Ok(())
    }

    fn from_verified(
        verified: &VerifiedAdmission,
        state: RouteState,
        approval: Option<&ExplicitSwitchApproval>,
    ) -> Result<Self> {
        let (explicit_switch_confirmed, approval_token_sha256) = match (state, approval) {
            (RouteState::Active, Some(app)) => {
                validate_explicit_approval(app, verified.now_ms)?;
                (true, Some(app.approval_token_sha256.clone()))
            }
            (RouteState::Staged, None) => (false, None),
            _ => return Err(Failure::Permission),
        };
        let manifest = Self {
            version: MANIFEST_VERSION,
            kind: MANIFEST_KIND.to_owned(),
            state,
            explicit_switch_confirmed,
            issuer: ISSUER.to_owned(),
            public_origin: PUBLIC_ORIGIN.to_owned(),
            route_prefix: ROUTE_PREFIX.to_owned(),
            workspace_key: verified.workspace_key.clone(),
            generation: verified.generation.clone(),
            shadow_wid: verified.shadow_wid,
            edge_wid: verified.edge_wid,
            app_wid: verified.app_wid,
            cut_id: verified.cut_id,
            cut_epoch: verified.cut_epoch,
            core_schema_version: verified.checkpoint.core.schema_version,
            core_seq: verified.checkpoint.core.seq,
            runtime_schema_version: verified.checkpoint.runtime.schema_version,
            runtime_seq: verified.checkpoint.runtime.seq,
            edge_public_port: verified.edge_public_port,
            workspace_core_id: verified.workspace_core_id.clone(),
            email_hint_sha256: verified.email_hint_sha256.clone(),
            phone_hint_sha256: verified.phone_hint_sha256.clone(),
            request_proof_sha256: verified.request_proof_sha256.clone(),
            frozen_proof_sha256: verified.frozen_proof_sha256.clone(),
            source_snapshot_digest: verified.source_snapshot_digest.clone(),
            shadow_batch_id: verified.shadow_batch_id.clone(),
            shadow_commit_receipt: verified.shadow_commit_receipt.clone(),
            import_seal_digest: verified.import_seal_digest.clone(),
            asset_manifest_sha256: verified.asset_manifest_sha256.clone(),
            lease_proof_digest: verified.lease_proof_digest.clone(),
            acceptance_digest: verified.acceptance_digest.clone(),
            approval_token_sha256,
            generated_at_ms: verified.now_ms,
        };
        manifest.validate()?;
        Ok(manifest)
    }

    fn canonical_json_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut raw = serde_json::to_vec(self).map_err(|_| Failure::Storage)?;
        raw.push(b'\n');
        if raw.len() > MAX_MANIFEST_FILE_BYTES {
            return Err(Failure::Capacity);
        }
        Ok(raw)
    }

    fn sig_file_bytes(&self, route_key: &[u8; 32], manifest_sha256: &str) -> Result<Vec<u8>> {
        self.validate()?;
        if !valid_hex(manifest_sha256, 64) {
            return Err(Failure::Invalid);
        }
        let line1 = format!(
            "{ROUTE_SIG_TAG} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}\n",
            self.workspace_key,
            self.generation,
            self.shadow_wid,
            self.edge_wid,
            self.app_wid,
            self.cut_id,
            self.cut_epoch,
            self.core_schema_version,
            self.core_seq,
            self.runtime_schema_version,
            self.runtime_seq,
            self.route_prefix,
            self.edge_public_port,
            self.state.as_str(),
            manifest_sha256,
        );
        let mac = hmac_sha256_hex(route_key, line1.as_bytes());
        let mut out = line1.into_bytes();
        out.extend_from_slice(mac.as_bytes());
        out.push(b'\n');
        if out.len() > MAX_PROOF_FILE_BYTES {
            return Err(Failure::Capacity);
        }
        Ok(out)
    }
}

/// Pure in-memory verification of `<workspaceKey>.route.json` and its signed
/// 2-line ASCII+LF `<workspaceKey>.route.sig` using `<workspaceKey>.route-key`.
pub(crate) fn parse_and_verify_route_bytes(
    route_key: &[u8; 32],
    manifest_bytes: &[u8],
    sig_bytes: &[u8],
) -> Result<RouteManifest> {
    if manifest_bytes.is_empty() || manifest_bytes.len() > MAX_MANIFEST_FILE_BYTES {
        return Err(Failure::Invalid);
    }
    let line1 = parse_and_verify_two_line(sig_bytes, route_key)?;
    let parts: Vec<&str> = line1.split(' ').collect();
    if parts.len() != 16 || parts[0] != ROUTE_SIG_TAG {
        return Err(Failure::Invalid);
    }
    let workspace_key = parts[1];
    let generation = parts[2];
    if !valid_hex(workspace_key, 64) || !valid_hex(generation, 32) {
        return Err(Failure::Invalid);
    }
    let shadow_wid = parse_strict_uuid(parts[3])?;
    let edge_wid = parse_strict_uuid(parts[4])?;
    let app_wid = parse_strict_uuid(parts[5])?;
    let cut_id = parse_strict_uuid(parts[6])?;
    let cut_epoch = parse_safe_pos_i64(parts[7])?;
    let core_schema = parse_safe_nonneg_i64(parts[8])?;
    let core_seq = parse_safe_nonneg_i64(parts[9])?;
    let runtime_schema = parse_safe_nonneg_i64(parts[10])?;
    let runtime_seq = parse_safe_nonneg_i64(parts[11])?;
    let route_prefix = parts[12];
    let edge_port_i64 = parse_safe_pos_i64(parts[13])?;
    let edge_public_port = u16::try_from(edge_port_i64).map_err(|_| Failure::Invalid)?;
    let state = RouteState::parse(parts[14])?;
    let expected_manifest_sha = parts[15];
    if !valid_hex(expected_manifest_sha, 64) {
        return Err(Failure::Integrity);
    }
    let actual_manifest_sha = sha256_hex(manifest_bytes);
    if !slices_equal_ct(
        actual_manifest_sha.as_bytes(),
        expected_manifest_sha.as_bytes(),
    ) {
        return Err(Failure::Integrity);
    }
    let NamedManifest(manifest) =
        serde_json::from_slice(manifest_bytes).map_err(|_| Failure::Invalid)?;
    manifest.validate()?;
    if manifest.workspace_key != workspace_key
        || manifest.generation != generation
        || manifest.shadow_wid != shadow_wid
        || manifest.edge_wid != edge_wid
        || manifest.app_wid != app_wid
        || manifest.cut_id != cut_id
        || manifest.cut_epoch != cut_epoch
        || manifest.core_schema_version != core_schema
        || manifest.core_seq != core_seq
        || manifest.runtime_schema_version != runtime_schema
        || manifest.runtime_seq != runtime_seq
        || manifest.route_prefix != route_prefix
        || manifest.edge_public_port != edge_public_port
        || manifest.state != state
    {
        return Err(Failure::Binding);
    }
    Ok(manifest)
}

pub(super) fn write_atomic_private(dir: &Path, filename: &str, bytes: &[u8]) -> Result<()> {
    let dest = dir.join(filename);
    match dest.symlink_metadata() {
        Ok(_) => crate::forward::command::private(&dest, false).map_err(|_| Failure::Permission)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(_) => return Err(Failure::Storage),
    }
    let tmp = dir.join(format!(".{}.tmp", Uuid::new_v4()));
    let mut out = files::create(&tmp).map_err(|_| Failure::Storage)?;
    let pending = files::Temporary::file(tmp);
    out.write_all(bytes)
        .and_then(|_| files::full_sync(&out))
        .map_err(|_| Failure::Storage)?;
    drop(out);
    fs::rename(pending.path(), dest).map_err(|_| Failure::Storage)?;
    files::sync_dir(dir).map_err(|_| Failure::Storage)
}

fn check_single_account_invariant(dir: &Path, target_workspace_key: &str) -> Result<()> {
    let entries = fs::read_dir(dir).map_err(|_| Failure::Permission)?;
    for entry in entries {
        let entry = entry.map_err(|_| Failure::Permission)?;
        let path = entry.path();
        let meta = path.symlink_metadata().map_err(|_| Failure::Permission)?;
        if meta.is_symlink() {
            return Err(Failure::Permission);
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(Failure::Permission);
        };
        if let Some(other_key) = name.strip_suffix(".route.json") {
            if !valid_hex(other_key, 64) {
                return Err(Failure::Invalid);
            }
            if other_key != target_workspace_key {
                let existing = verify_published_manifest(dir, other_key)?;
                if existing.state != RouteState::Revoked {
                    return Err(Failure::Conflict);
                }
            }
        }
    }
    Ok(())
}

fn read_existing_if_any(dir: &Path, workspace_key: &str) -> Result<Option<RouteManifest>> {
    let json_path = dir.join(format!("{workspace_key}.route.json"));
    let sig_path = dir.join(format!("{workspace_key}.route.sig"));
    let has_json = match json_path.symlink_metadata() {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => return Err(Failure::Storage),
    };
    let has_sig = match sig_path.symlink_metadata() {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => return Err(Failure::Storage),
    };
    match (has_json, has_sig) {
        (false, false) => Ok(None),
        (true, true) => Ok(Some(verify_published_manifest(dir, workspace_key)?)),
        _ => Err(Failure::Integrity),
    }
}

fn check_transition(existing: &RouteManifest, next: &RouteManifest) -> Result<()> {
    if next.workspace_key != existing.workspace_key {
        return Err(Failure::Binding);
    }
    if next.cut_epoch < existing.cut_epoch {
        return Err(Failure::Conflict);
    }
    if next.cut_epoch == existing.cut_epoch {
        if next.cut_id != existing.cut_id
            || next.generation != existing.generation
            || next.shadow_wid != existing.shadow_wid
            || next.edge_wid != existing.edge_wid
            || next.app_wid != existing.app_wid
            || next.edge_public_port != existing.edge_public_port
            || next.email_hint_sha256 != existing.email_hint_sha256
            || next.phone_hint_sha256 != existing.phone_hint_sha256
            || next.core_schema_version != existing.core_schema_version
            || next.core_seq != existing.core_seq
            || next.runtime_schema_version != existing.runtime_schema_version
            || next.runtime_seq != existing.runtime_seq
        {
            return Err(Failure::Conflict);
        }
        match (existing.state, next.state) {
            (RouteState::Staged, RouteState::Staged | RouteState::Active | RouteState::Revoked) => {
                Ok(())
            }
            (RouteState::Active, RouteState::Revoked) => Ok(()),
            (RouteState::Active, RouteState::Staged | RouteState::Active)
            | (RouteState::Revoked, _) => Err(Failure::Conflict),
        }
    } else {
        // Strictly higher cut_epoch must correspond to a fresh cut_id.
        if next.cut_id == existing.cut_id {
            return Err(Failure::Conflict);
        }
        Ok(())
    }
}

fn publish_inner(
    route_dir: &Path,
    handoff_dir: &Path,
    live_data_dir: &Path,
    input: &AdmissionInput,
    state: RouteState,
    approval: Option<&ExplicitSwitchApproval>,
    verified_approval: Option<&OperatorApprovalRecord>,
) -> Result<PublishedRoute> {
    let dir = check_trusted_private_dir(route_dir)?;
    let hdir = check_trusted_private_dir(handoff_dir)?;
    check_disjoint_dirs(&dir, &hdir)?;
    check_disjoint_dirs(&dir, live_data_dir)?;
    check_disjoint_dirs(&hdir, live_data_dir)?;

    let verified = evaluate_admission(input)?;
    let disk_handoff = verify_handoff_proofs(&hdir, &input.binding)?;
    if disk_handoff != input.handoff {
        return Err(Failure::Binding);
    }
    let manifest = RouteManifest::from_verified(&verified, state, approval)?;

    // Ensure the gateway route signing key is distinct from the handoff key.
    let handoff_key = read_private_key(&hdir, &format!("{}.handoff-key", verified.workspace_key))?;
    let route_key = read_private_key(&dir, &format!("{}.route-key", verified.workspace_key))?;
    if keys_equal(&handoff_key, &route_key) {
        return Err(Failure::Permission);
    }

    let lock = File::open(&dir).map_err(|_| Failure::Permission)?;
    lock.try_lock().map_err(|_| Failure::Busy)?;

    check_single_account_invariant(&dir, &verified.workspace_key)?;
    if let Some(existing) = read_existing_if_any(&dir, &verified.workspace_key)? {
        check_transition(&existing, &manifest)?;
    }

    // Under the same exclusive `route_dir` lock, record single-use operator
    // approval consumption right after transition checks pass and before
    // publishing the active manifest.
    if let Some(record) = verified_approval {
        let (staged, digest) = read_existing_raw_and_verify(&dir, &verified.workspace_key)?;
        if staged.state != RouteState::Staged
            || digest != record.staged_manifest_sha256
            || manifest.approval_token_sha256.as_deref() != Some(record.approval_sha256.as_str())
            || staged.workspace_core_id != manifest.workspace_core_id
            || staged.request_proof_sha256 != manifest.request_proof_sha256
            || staged.frozen_proof_sha256 != manifest.frozen_proof_sha256
            || staged.source_snapshot_digest != manifest.source_snapshot_digest
            || staged.shadow_batch_id != manifest.shadow_batch_id
            || staged.shadow_commit_receipt != manifest.shadow_commit_receipt
            || staged.import_seal_digest != manifest.import_seal_digest
            || staged.asset_manifest_sha256 != manifest.asset_manifest_sha256
            || staged.acceptance_digest != manifest.acceptance_digest
        {
            return Err(Failure::Conflict);
        }
        check_and_record_consumed_approval(&dir, record, verified.now_ms)?;
    }

    let manifest_bytes = manifest.canonical_json_bytes()?;
    let manifest_sha256 = sha256_hex(&manifest_bytes);
    let sig_bytes = manifest.sig_file_bytes(&route_key, &manifest_sha256)?;
    let sig_sha256 = sha256_hex(&sig_bytes);

    let json_name = format!("{}.route.json", verified.workspace_key);
    let sig_name = format!("{}.route.sig", verified.workspace_key);
    write_atomic_private(&dir, &json_name, &manifest_bytes)?;
    write_atomic_private(&dir, &sig_name, &sig_bytes)?;

    let reread = verify_published_manifest(&dir, &verified.workspace_key)?;
    if reread != manifest {
        return Err(Failure::Integrity);
    }
    Ok(PublishedRoute {
        manifest: reread,
        manifest_sha256,
        sig_sha256,
    })
}

/// Offline staging: validates all migration proofs and writes a signed `staged`
/// manifest (`explicitSwitchConfirmed = false`). Gateways treat `staged` as OFF.
pub(crate) fn stage_manifest(
    route_dir: &Path,
    handoff_dir: &Path,
    live_data_dir: &Path,
    input: &AdmissionInput,
) -> Result<PublishedRoute> {
    publish_inner(
        route_dir,
        handoff_dir,
        live_data_dir,
        input,
        RouteState::Staged,
        None,
        None,
    )
}

/// Offline explicit cutover manifest publication: requires all migration proofs
/// plus a fresh `ExplicitSwitchApproval` with `confirmed_by_operator == true`.
/// Does NOT reload nginx or touch live services.
#[cfg(test)]
pub(crate) fn publish_active_manifest(
    route_dir: &Path,
    handoff_dir: &Path,
    live_data_dir: &Path,
    input: &AdmissionInput,
    approval: &ExplicitSwitchApproval,
) -> Result<PublishedRoute> {
    publish_inner(
        route_dir,
        handoff_dir,
        live_data_dir,
        input,
        RouteState::Active,
        Some(approval),
        None,
    )
}

/// Single-lock atomic active publication coupled with cryptographic operator
/// approval replay-ledger persistence. Used by `coordinate_publish_active`.
pub(super) fn publish_active_with_approval(
    route_dir: &Path,
    handoff_dir: &Path,
    live_data_dir: &Path,
    input: &AdmissionInput,
    approval: &ExplicitSwitchApproval,
    verified_approval: &OperatorApprovalRecord,
) -> Result<PublishedRoute> {
    publish_inner(
        route_dir,
        handoff_dir,
        live_data_dir,
        input,
        RouteState::Active,
        Some(approval),
        Some(verified_approval),
    )
}

/// Explicitly disables routing for an existing `(workspace_key, generation, cut_id, cut_epoch)`
/// by transitioning its signed manifest to `revoked`. Forward-only: never
/// auto-reopens old Node.
pub(crate) fn revoke_manifest(
    route_dir: &Path,
    binding: &Binding,
    now_ms: i64,
) -> Result<PublishedRoute> {
    if !binding.valid()
        || !(1..=MAX_SAFE_INT).contains(&binding.cut_epoch)
        || !valid_timestamp(now_ms)
    {
        return Err(Failure::Binding);
    }
    let dir = check_trusted_private_dir(route_dir)?;
    let route_key = read_private_key(&dir, &format!("{}.route-key", binding.workspace_key))?;
    let lock = File::open(&dir).map_err(|_| Failure::Permission)?;
    lock.try_lock().map_err(|_| Failure::Busy)?;

    let existing = verify_published_manifest(&dir, &binding.workspace_key)?;
    if existing.generation != binding.generation
        || existing.shadow_wid != binding.target_wid
        || existing.cut_id != binding.cut_id
        || existing.cut_epoch != binding.cut_epoch
    {
        return Err(Failure::Binding);
    }
    let mut revoked = existing.clone();
    revoked.state = RouteState::Revoked;
    revoked.explicit_switch_confirmed = false;
    revoked.generated_at_ms = now_ms;
    check_transition(&existing, &revoked)?;

    let manifest_bytes = revoked.canonical_json_bytes()?;
    let manifest_sha256 = sha256_hex(&manifest_bytes);
    let sig_bytes = revoked.sig_file_bytes(&route_key, &manifest_sha256)?;
    let sig_sha256 = sha256_hex(&sig_bytes);

    let json_name = format!("{}.route.json", binding.workspace_key);
    let sig_name = format!("{}.route.sig", binding.workspace_key);
    write_atomic_private(&dir, &json_name, &manifest_bytes)?;
    write_atomic_private(&dir, &sig_name, &sig_bytes)?;

    let reread = verify_published_manifest(&dir, &binding.workspace_key)?;
    if reread != revoked {
        return Err(Failure::Integrity);
    }
    Ok(PublishedRoute {
        manifest: reread,
        manifest_sha256,
        sig_sha256,
    })
}

/// Verifies `<workspaceKey>.route.json` and `<workspaceKey>.route.sig` inside an
/// external trusted 0700 private directory using `<workspaceKey>.route-key` and
/// returns both the verified `RouteManifest` and the raw JSON SHA-256 hex digest.
pub(super) fn read_existing_raw_and_verify(
    route_dir: &Path,
    expected_workspace_key: &str,
) -> Result<(RouteManifest, String)> {
    if !valid_hex(expected_workspace_key, 64) {
        return Err(Failure::Invalid);
    }
    let dir = check_trusted_private_dir(route_dir)?;
    let route_key = read_private_key(&dir, &format!("{expected_workspace_key}.route-key"))?;
    let manifest_bytes = read_private_bytes(
        &dir,
        &format!("{expected_workspace_key}.route.json"),
        MAX_MANIFEST_FILE_BYTES,
    )?;
    let sig_bytes = read_private_bytes(
        &dir,
        &format!("{expected_workspace_key}.route.sig"),
        MAX_PROOF_FILE_BYTES,
    )?;
    let manifest = parse_and_verify_route_bytes(&route_key, &manifest_bytes, &sig_bytes)?;
    if manifest.workspace_key != expected_workspace_key {
        return Err(Failure::Binding);
    }
    Ok((manifest, sha256_hex(&manifest_bytes)))
}

/// Verifies `<workspaceKey>.route.json` and `<workspaceKey>.route.sig` inside an
/// external trusted 0700 private directory using `<workspaceKey>.route-key`.
pub(crate) fn verify_published_manifest(
    route_dir: &Path,
    expected_workspace_key: &str,
) -> Result<RouteManifest> {
    read_existing_raw_and_verify(route_dir, expected_workspace_key).map(|(m, _)| m)
}
