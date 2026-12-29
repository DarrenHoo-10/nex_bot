//! Single-account primary (`app_wid`) import, verification, and activation
//! against a shared multi-workspace PostgreSQL database (`core-admin shared-import`).
//!
//! Workflow order with `unified-cutover`:
//! 1. `core-admin shared-import import --config <json>`:
//!    Verifies frozen SQLite `manifest.json` + SHA-256, runs offline preflight,
//!    verifies the shared PG controller and isolated one-shot `import` role,
//!    imports & seals `Action::Primary` (`app_wid`) without touching any other
//!    online `wid`, immediately runs read-only verification, and atomically
//!    writes private (`0600`) `SealedSharedWorkspaceProof` with `activated=false`.
//! 2. `core-admin shared-import verify --config <json>`:
//!    Read-only re-verification of the sealed `app_wid` batch, local HMAC
//!    receipt, and import role retirement / zero active write window.
//! 3. `core-admin shared-import activate --config <json>`:
//!    Verifies `SealedSharedWorkspaceProof` (`activated=false`), sealed PG state,
//!    and `control.shared_principal` grant for `(shared_runtime_role, app_wid)`,
//!    advances `control.authority` strictly `IMPORTING -> SHADOW -> RUST_ACTIVE`,
//!    and emits `SharedActivationReport` (`activated=true`) to stdout and
//!    optional `activationReceiptPath` WITHOUT mutating `proofPath` (so
//!    `unified-cutover` still enforces `!proof.activated` on the sealed import
//!    proof before cutting traffic over).

#[cfg(test)]
mod tests;

use crate::{
    Command,
    forward::{SourceScope, progress},
    import::{
        Error, Result,
        commands::{
            forward::SealedScopeProof,
            shared::{
                self, SharedCluster, SharedCut, is_forbidden_shared_database, valid_pg_ident,
            },
        },
    },
    switch::files,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
    process::ExitCode,
};
use uuid::Uuid;

pub(crate) const SHARED_WORKSPACE_PROOF_KIND: &str = "shared-workspace";

pub(crate) const COMMAND: Command = Command {
    name: "shared-import",
    run,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SharedAction {
    Import,
    Verify,
    Activate,
}

impl SharedAction {
    pub fn parse(args: &[OsString]) -> Result<(Self, PathBuf)> {
        let (action_os, config_path) = match args {
            [action, flag, path] if flag == "--config" => (action, PathBuf::from(path)),
            [action, flag] => {
                let raw = flag.to_str().ok_or(Error::Invalid)?;
                let path = raw
                    .strip_prefix("--config=")
                    .filter(|p| !p.is_empty())
                    .ok_or(Error::Invalid)?;
                (action, PathBuf::from(path))
            }
            _ => return Err(Error::Invalid),
        };
        let action = match action_os.to_str() {
            Some("import") => Self::Import,
            Some("verify") => Self::Verify,
            Some("activate") => Self::Activate,
            _ => return Err(Error::Invalid),
        };
        Ok((action, config_path))
    }
}

#[derive(Deserialize)]
#[serde(transparent)]
struct NamedConfig(#[serde(deserialize_with = "files::named")] SharedImportConfig);

#[derive(Deserialize)]
#[serde(transparent)]
struct NamedProof(#[serde(deserialize_with = "files::named")] SealedSharedWorkspaceProof);

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct SharedTargetDatabase {
    pub socket: PathBuf,
    pub port: u16,
    pub database: String,
    pub database_oid: i64,
    pub pg_system_id: i64,
    pub controller_role: String,
    #[serde(default)]
    pub shadow_database_oid: Option<i64>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct SharedImportConfig {
    pub version: u8,
    pub source_scope: SourceScope,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub app_wid: Uuid,
    pub workspace_key: String,
    pub release: String,
    pub issuer: String,
    pub stage_root: PathBuf,
    pub proof_path: PathBuf,
    #[serde(default)]
    pub activation_receipt_path: Option<PathBuf>,
    pub vault_root_key_path: PathBuf,
    pub target: SharedTargetDatabase,
    #[serde(default)]
    pub shared_runtime_role: Option<String>,
    #[serde(default)]
    pub shared_feishu_app_id: Option<String>,
}

/// Private (`0600`) sealed single-workspace proof written by `shared-import import`
/// (and verified by `shared-import verify`, `shared-import activate`, and
/// `unified-cutover`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SealedSharedWorkspaceProof {
    pub kind: String,
    pub source_scope: SourceScope,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub app_wid: Uuid,
    pub workspace_key: String,
    pub database: String,
    pub database_oid: i64,
    pub pg_system_id: i64,
    pub release: String,
    pub primary_proof: SealedScopeProof,
    pub activated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct SharedVerifyReport {
    pub action: String,
    pub authority_phase: String,
    pub import_role: String,
    pub import_role_retired: bool,
    pub proof: SealedSharedWorkspaceProof,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct SharedActivationReport {
    pub kind: String,
    pub activated: bool,
    pub authority_phase: String,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub app_wid: Uuid,
    pub workspace_key: String,
    pub batch: Uuid,
    pub database: String,
    pub database_oid: i64,
    pub pg_system_id: i64,
    pub shared_runtime_role: String,
    pub import_role: String,
    pub import_role_retired: bool,
}

impl SharedImportConfig {
    pub fn validate(&self, action: SharedAction) -> Result<()> {
        if self.version != 1
            || self.cut_id.is_nil()
            || self.cut_epoch <= 0
            || self.app_wid.is_nil()
            || !progress::valid_hex(&self.workspace_key, 64)
            || self.workspace_key == "edge"
            || !progress::valid_hex(&self.release, 64)
            || self.issuer.is_empty()
            || !self.stage_root.is_absolute()
            || !self.proof_path.is_absolute()
            || !self.vault_root_key_path.is_absolute()
            || !self.target.socket.is_absolute()
            || self.target.port == 0
            || !valid_pg_ident(&self.target.database)
            || !valid_pg_ident(&self.target.controller_role)
            || is_forbidden_shared_database(&self.target.database)
            || !(1..=i64::from(u32::MAX)).contains(&self.target.database_oid)
            || self.target.pg_system_id == 0
            || self.target.shadow_database_oid == Some(self.target.database_oid)
        {
            return Err(Error::Invalid);
        }
        if let Some(ref receipt_path) = self.activation_receipt_path
            && (!receipt_path.is_absolute() || receipt_path == &self.proof_path)
        {
            return Err(Error::Invalid);
        }
        if let Some(ref role) = self.shared_runtime_role
            && (!valid_pg_ident(role) || role == &self.target.controller_role)
        {
            return Err(Error::Invalid);
        }
        if action == SharedAction::Activate && self.shared_runtime_role.is_none() {
            return Err(Error::Invalid);
        }
        if self
            .shared_feishu_app_id
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.trim() != id || id.contains(char::is_control))
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    fn build_cut(&self) -> Result<SharedCut> {
        files::private(&self.stage_root, true).map_err(|_| Error::Source)?;
        let stage_root = self.stage_root.canonicalize().map_err(|_| Error::Source)?;
        let batch_root = stage_root.join(self.cut_id.to_string());
        files::private(&batch_root, true).map_err(|_| Error::Source)?;
        let primary_dir = batch_root.join("primary");
        files::private(&primary_dir, true).map_err(|_| Error::Source)?;
        let manifest_path = primary_dir.join("manifest.json");
        let snapshot = files::hash(&manifest_path).map_err(|_| Error::Integrity)?;
        let core_path = primary_dir.join("core.db");
        let runtime_path = primary_dir.join("runtime.db");
        let (primary_source_hash, _) = shared::source_pair_digest(&[core_path, runtime_path])?;

        Ok(SharedCut {
            root: stage_root,
            batch_root,
            cut_id: self.cut_id,
            cut_epoch: self.cut_epoch,
            app_wid: self.app_wid,
            workspace_key: self.workspace_key.clone(),
            derived_key: self.source_scope == SourceScope::SubAccount,
            issuer: self.issuer.clone(),
            release: self.release.clone(),
            pg_system_id: self.target.pg_system_id,
            database_oid: self.target.database_oid,
            shadow_database_oid: self.target.shadow_database_oid,
            snapshot,
            primary_source_hash,
            vault_root_key_path: self.vault_root_key_path.clone(),
            shared_feishu_app_id: self.shared_feishu_app_id.clone(),
            cluster: SharedCluster {
                socket: self.target.socket.clone(),
                port: self.target.port,
                database: self.target.database.clone(),
                role: self.target.controller_role.clone(),
            },
        })
    }

    fn build_proof(&self, primary_proof: SealedScopeProof) -> SealedSharedWorkspaceProof {
        SealedSharedWorkspaceProof {
            kind: SHARED_WORKSPACE_PROOF_KIND.to_owned(),
            source_scope: self.source_scope,
            cut_id: self.cut_id,
            cut_epoch: self.cut_epoch,
            app_wid: self.app_wid,
            workspace_key: self.workspace_key.clone(),
            database: self.target.database.clone(),
            database_oid: self.target.database_oid,
            pg_system_id: self.target.pg_system_id,
            release: self.release.clone(),
            primary_proof,
            activated: false,
        }
    }

    fn verify_loaded_proof(&self, proof: &SealedSharedWorkspaceProof) -> Result<()> {
        let p = &proof.primary_proof;
        if proof.kind != SHARED_WORKSPACE_PROOF_KIND
            || proof.activated
            || proof.source_scope != self.source_scope
            || proof.cut_id != self.cut_id
            || proof.cut_epoch != self.cut_epoch
            || proof.app_wid != self.app_wid
            || proof.workspace_key != self.workspace_key
            || proof.database != self.target.database
            || proof.database_oid != self.target.database_oid
            || proof.pg_system_id != self.target.pg_system_id
            || proof.release != self.release
            || p.wid != self.app_wid
            || p.cut_id != self.cut_id
            || p.cut_epoch != self.cut_epoch
            || p.batch.is_nil()
            || !p.sealed
            || p.tables == 0
            || p.verified_tables != p.tables
            || p.mismatches != 0
            || !p.ciphertext
            || !p.objects
            || !p.projections
            || !p.chains
            || p.prepared_hash.is_none()
        {
            return Err(Error::Integrity);
        }
        Ok(())
    }
}

fn save_or_verify_proof(path: &Path, proof: &SealedSharedWorkspaceProof) -> Result<()> {
    let parent = path.parent().ok_or(Error::Source)?;
    files::private(parent, true).map_err(|_| Error::Source)?;
    if files::armed(path).map_err(|_| Error::Source)? {
        let NamedProof(existing) = files::json(path).map_err(|_| Error::Integrity)?;
        if existing != *proof {
            return Err(Error::BatchConflict);
        }
        return Ok(());
    }
    files::save(path, proof).map_err(|_| Error::Source)
}

async fn execute(action: SharedAction, cfg: &SharedImportConfig) -> Result<serde_json::Value> {
    cfg.validate(action)?;
    let cut = cfg.build_cut()?;
    match action {
        SharedAction::Import => {
            let outcome = shared::import_shared_primary(&cut).await?;
            let proof = cfg.build_proof(outcome.proof);
            save_or_verify_proof(&cfg.proof_path, &proof)?;
            if !outcome.import_role_retired {
                eprintln!(
                    "shared-import notice: import role {} is still login-enabled; revoke LOGIN/CONNECT before or after activation",
                    outcome.import_role
                );
            }
            serde_json::to_value(SharedVerifyReport {
                action: "import".to_owned(),
                authority_phase: outcome.authority_phase,
                import_role: outcome.import_role,
                import_role_retired: outcome.import_role_retired,
                proof,
            })
            .map_err(|_| Error::Integrity)
        }
        SharedAction::Verify => {
            let outcome = shared::verify_shared_primary(&cut).await?;
            let proof = cfg.build_proof(outcome.proof);
            save_or_verify_proof(&cfg.proof_path, &proof)?;
            if !outcome.import_role_retired {
                eprintln!(
                    "shared-import notice: import role {} is sealed/inactive for writes; revoke LOGIN/CONNECT to complete role retirement",
                    outcome.import_role
                );
            }
            serde_json::to_value(SharedVerifyReport {
                action: "verify".to_owned(),
                authority_phase: outcome.authority_phase,
                import_role: outcome.import_role,
                import_role_retired: outcome.import_role_retired,
                proof,
            })
            .map_err(|_| Error::Integrity)
        }
        SharedAction::Activate => {
            let NamedProof(proof) = files::json(&cfg.proof_path).map_err(|_| Error::Integrity)?;
            cfg.verify_loaded_proof(&proof)?;
            let runtime_role = cfg.shared_runtime_role.as_deref().ok_or(Error::Invalid)?;
            let outcome =
                shared::activate_shared_primary(&cut, &proof.primary_proof, runtime_role).await?;
            let report = SharedActivationReport {
                kind: "shared-workspace-activation".to_owned(),
                activated: true,
                authority_phase: outcome.authority_phase,
                cut_id: cfg.cut_id,
                cut_epoch: cfg.cut_epoch,
                app_wid: cfg.app_wid,
                workspace_key: cfg.workspace_key.clone(),
                batch: outcome.proof.batch,
                database: cfg.target.database.clone(),
                database_oid: cfg.target.database_oid,
                pg_system_id: cfg.target.pg_system_id,
                shared_runtime_role: outcome.shared_runtime_role,
                import_role: outcome.import_role,
                import_role_retired: outcome.import_role_retired,
            };
            if let Some(ref receipt_path) = cfg.activation_receipt_path {
                let parent = receipt_path.parent().ok_or(Error::Source)?;
                files::private(parent, true).map_err(|_| Error::Source)?;
                files::save(receipt_path, &report).map_err(|_| Error::Source)?;
            }
            serde_json::to_value(report).map_err(|_| Error::Integrity)
        }
    }
}

fn run(args: &[OsString]) -> ExitCode {
    let command = || -> Result<()> {
        let (action, config_path) = SharedAction::parse(args)?;
        if !config_path.is_absolute() {
            return Err(Error::Invalid);
        }
        if let Some(parent) = config_path.parent() {
            files::private(parent, true).map_err(|_| Error::Source)?;
        }
        let NamedConfig(cfg) = files::json(&config_path).map_err(|_| Error::Invalid)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let output = runtime.block_on(execute(action, &cfg))?;
        let mut bytes = serde_json::to_vec(&output).map_err(|_| Error::Integrity)?;
        bytes.push(b'\n');
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(&bytes)?;
        stdout.flush()?;
        Ok(())
    };
    match command() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("shared-import refused ({error})");
            ExitCode::FAILURE
        }
    }
}
