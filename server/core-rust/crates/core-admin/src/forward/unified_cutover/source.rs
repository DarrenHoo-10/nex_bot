use super::super::finalize::{MaterializedEvidence, SourceScope};
use super::*;
use crate::{
    import::{Error as ImportError, Result as ImportResult, commands::forward::SealedScopeProof},
    mapping::identity::directory,
    shared_import::{SHARED_WORKSPACE_PROOF_KIND, SealedSharedWorkspaceProof},
};
use core_domain::{
    domains::identity::{hash, now},
    legacy_crypto::WorkspaceCipher,
};
use core_store::domains::identity::cutover::*;
use core_wire::domains::identity::Upstream;
use std::{collections::BTreeSet, io::Read};
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Snapshot {
    pub path: PathBuf,
    pub sha256: String,
    pub at_ms: i64,
    /// Optional, trusted inventory for short-lived routes not persisted by
    /// Node. Values are routing digests, never pairing codes or OAuth states.
    #[serde(default)]
    pub volatile: Vec<Locator>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Locator {
    pub kind: String,
    pub digest: String,
    pub principal: String,
    pub expires_at: i64,
}

pub(super) fn root(path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    files::private(path, false).map_err(|_| Error::Config)?;
    let mut key = Zeroizing::new(Vec::with_capacity(33));
    File::open(path)
        .and_then(|f| f.take(33).read_to_end(&mut key))
        .map_err(|_| Error::Config)?;
    Key::new(&key).map_err(|_| Error::Config)?;
    Ok(key)
}

#[derive(Deserialize)]
#[serde(transparent)]
struct NamedDedicatedProof(#[serde(deserialize_with = "files::named")] MaterializedEvidence);

#[derive(Deserialize)]
#[serde(transparent)]
struct NamedSharedProof(#[serde(deserialize_with = "files::named")] SealedSharedWorkspaceProof);

enum LoadedSealedProof {
    Dedicated(Box<MaterializedEvidence>),
    Shared(Box<SealedSharedWorkspaceProof>),
}

fn load_sealed_proof(path: &Path) -> Result<LoadedSealedProof> {
    files::private(path, false).map_err(|_| Error::Evidence)?;
    let f = File::open(path).map_err(|_| Error::Evidence)?;
    if f.metadata().map_err(|_| Error::Evidence)?.len() > 16 * 1024 * 1024 {
        return Err(Error::Evidence);
    }
    let mut raw = Vec::new();
    f.take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut raw)
        .map_err(|_| Error::Evidence)?;
    if raw.len() > 16 * 1024 * 1024 {
        return Err(Error::Evidence);
    }
    let probe: Value = serde_json::from_slice(&raw).map_err(|_| Error::Evidence)?;
    if probe.get("kind").is_some() {
        let NamedSharedProof(proof) = serde_json::from_slice(&raw).map_err(|_| Error::Evidence)?;
        Ok(LoadedSealedProof::Shared(Box::new(proof)))
    } else {
        let NamedDedicatedProof(proof) =
            serde_json::from_slice(&raw).map_err(|_| Error::Evidence)?;
        Ok(LoadedSealedProof::Dedicated(Box::new(proof)))
    }
}

fn verify_scope_proof(
    scope: &SealedScopeProof,
    expected_wid: Uuid,
    expected_cut_id: Uuid,
    expected_cut_epoch: i64,
    require_prepared_hash: bool,
) -> Result<()> {
    if scope.wid != expected_wid
        || scope.cut_epoch != expected_cut_epoch
        || scope.cut_id != expected_cut_id
        || scope.batch.is_nil()
        || !scope.sealed
        || scope.tables == 0
        || scope.verified_tables != scope.tables
        || scope.mismatches != 0
        || !scope.ciphertext
        || !scope.objects
        || !scope.projections
        || !scope.chains
        || (require_prepared_hash && scope.prepared_hash.is_none())
    {
        return Err(Error::Evidence);
    }
    Ok(())
}

impl Config {
    // verify-import / shared-import writes this private receipt only after
    // sealing. Bind the actual SQLite bytes through its pinned manifest.
    pub(super) fn verified(&self) -> Result<&Snapshot> {
        let s = self.frozen.as_ref().ok_or(Error::Evidence)?;
        let expected_epoch = i64::try_from(self.workspace_epoch)
            .ok()
            .filter(|&e| e > 0)
            .ok_or(Error::Evidence)?;
        let loaded = load_sealed_proof(self.sealed.as_deref().ok_or(Error::Evidence)?)?;
        let manifest = s.path.with_file_name("manifest.json");
        let m: Value = files::json(&manifest).map_err(|_| Error::Evidence)?;
        let manifest_hash = files::hash(&manifest).map_err(|_| Error::Evidence)?;
        match loaded {
            LoadedSealedProof::Dedicated(proof) => {
                if proof.activated
                    || proof.app_wid != self.account_wid
                    || proof.cut_id.is_nil()
                    || proof.cut_epoch != expected_epoch
                    || !proof.checkpoint.valid()
                    || proof.checkpoint.core.workspace_key != self.account_sha256
                    || (proof.source_scope == SourceScope::Root) != self.primary
                    || m["cut"] != proof.cut_id.to_string()
                    || m["epoch"] != proof.cut_epoch
                    || m["kind"] != "primary"
                    || m["entries"]["core.db"] != s.sha256
                    || manifest_hash != proof.primary_proof.snapshot
                {
                    return Err(Error::Evidence);
                }
                verify_scope_proof(
                    &proof.public_proof,
                    proof.edge_wid,
                    proof.cut_id,
                    proof.cut_epoch,
                    false,
                )?;
                verify_scope_proof(
                    &proof.primary_proof,
                    proof.app_wid,
                    proof.cut_id,
                    proof.cut_epoch,
                    true,
                )?;
            }
            LoadedSealedProof::Shared(proof) => {
                if proof.kind != SHARED_WORKSPACE_PROOF_KIND
                    || proof.activated
                    || proof.app_wid != self.account_wid
                    || proof.cut_id.is_nil()
                    || proof.cut_epoch != expected_epoch
                    || proof.workspace_key != self.account_sha256
                    || (proof.source_scope == SourceScope::Root) != self.primary
                    || m["cut"] != proof.cut_id.to_string()
                    || m["epoch"] != proof.cut_epoch
                    || m["kind"] != "primary"
                    || m["entries"]["core.db"] != s.sha256
                    || manifest_hash != proof.primary_proof.snapshot
                {
                    return Err(Error::Evidence);
                }
                verify_scope_proof(
                    &proof.primary_proof,
                    proof.app_wid,
                    proof.cut_id,
                    proof.cut_epoch,
                    true,
                )?;
            }
        }
        Ok(s)
    }

    pub(super) fn projection(&self, s: &Snapshot) -> Result<String> {
        let check = || {
            if files::hash(&s.path).ok().as_ref() == Some(&s.sha256) {
                Ok(())
            } else {
                Err(Error::Snapshot)
            }
        };
        check()?;
        let source = WorkspaceCipher::from_root(
            &root(&self.node_root)?,
            (!self.primary).then_some(&self.account_sha256),
        )
        .map_err(|_| Error::Config)?;
        let vault = Vault::new(&root(&self.edge_root)?, None).map_err(|_| Error::Config)?;
        let index = Key::load(&self.edge_index).map_err(|_| Error::Config)?;
        let account = directory::Frozen {
            path: &s.path,
            target: self.account_wid,
            account: &self.account_sha256,
        };
        let projection =
            extract(&account, s, &source, &vault, &index).map_err(|_| Error::Snapshot)?;
        check()?;
        vault.seal(&projection).map_err(|_| Error::Snapshot)
    }
}

fn extract(
    account: &directory::Frozen<'_>,
    s: &Snapshot,
    key: &WorkspaceCipher,
    vault: &Vault,
    index: &Key,
) -> ImportResult<Projection> {
    let at = now();
    if s.at_ms <= 0 || s.at_ms > at {
        return Err(ImportError::Integrity);
    }
    let db = directory::source(account.path, true)?;
    let issuer: String = db.query_row(
        "SELECT base_url FROM identity_provider WHERE connected=1",
        [],
        |r| r.get(0),
    )?;
    let stage = directory::unified_index(&db, account, &issuer, s.at_ms, index)?;
    let subject: String = stage.query_row("SELECT subject FROM accounts", [], |r| r.get(0))?;
    let mail: Option<String> =
        db.query_row("SELECT email FROM users WHERE id='local-owner'", [], |r| {
            r.get(0)
        })?;
    let email_sha256 = mail
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| hash(&s.to_lowercase()));
    let mut sessions = vec![];
    let mut q=db.prepare("SELECT s.*,c.name,c.last_seen_at,c.client_instance_hash,k.ciphertext,
        p.external_identity_id AS owner_id FROM user_sessions s
        JOIN identity_provider p ON p.connected=1
        LEFT JOIN client_sessions c ON c.session_id=s.id
        LEFT JOIN secrets k ON k.id=s.upstream_session_ref
        WHERE s.revoked_at IS NULL AND s.expires_at>?1 AND s.workspace_id='personal' AND s.user_id='local-owner'
          AND NOT EXISTS(SELECT 1 FROM identity_revocations v WHERE v.session_id=s.id)
        ORDER BY s.id")?;
    let mut rows = q.query([at])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get("id")?;
        let protocol: String = row.get("protocol")?;
        let external_identity_id: Option<String> = row.get("external_identity_id")?;
        let upstream_session_ref: Option<String> = row.get("upstream_session_ref")?;
        let ciphertext = if let Some(reference) = &upstream_session_ref {
            if reference != &format!("identity-session:{id}") {
                return Err(ImportError::Integrity);
            }
            let raw: String = row.get("ciphertext")?;
            let clear = key.decrypt(&raw).map_err(|_| ImportError::Key)?;
            if protocol == "native-v1" {
                let u: Upstream =
                    serde_json::from_str(&clear).map_err(|_| ImportError::Integrity)?;
                if u.subject != subject
                    || external_identity_id != row.get::<_, Option<String>>("owner_id")?
                    || u.cookie.is_empty()
                    || u.expires_at <= at
                {
                    return Err(ImportError::Integrity);
                }
            }
            let data: Value = serde_json::from_str(&clear).map_err(|_| ImportError::Integrity)?;
            Some(vault.seal(&data).map_err(|_| ImportError::Key)?)
        } else if protocol == "native-v1" {
            return Err(ImportError::Integrity);
        } else {
            None
        };
        let client = if let Some(name) = row.get::<_, Option<String>>("name")? {
            Some(FrozenClient {
                name,
                last_seen_at: row.get("last_seen_at")?,
                client_instance_hash: row.get("client_instance_hash")?,
            })
        } else {
            None
        };
        sessions.push(FrozenSession {
            id,
            protocol,
            external_identity_id,
            upstream_session_ref,
            ciphertext,
            client,
            workspace_id: row.get("workspace_id")?,
            user_id: row.get("user_id")?,
            token_hash: row.get("token_hash")?,
            revocation_mode: row.get("revocation_mode")?,
            status_checked_at: row.get("status_checked_at")?,
            created_at: row.get("created_at")?,
            expires_at: row.get("expires_at")?,
            version: row.get("version")?,
        });
    }
    let mut resources = stage
        .prepare(
            "SELECT kind,digest,principal,expires_at FROM routes JOIN resources USING(kind,digest)
        WHERE expires_at>? ORDER BY kind,digest",
        )?
        .query_map([at], |r| {
            Ok(FrozenResource {
                kind: r.get(0)?,
                digest: r.get(1)?,
                principal: r.get(2)?,
                expires_at: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut seen = BTreeSet::new();
    for l in s.volatile.iter().filter(|l| l.expires_at > at) {
        let digest = directory::decode(&l.digest)?;
        if !matches!(
            l.kind.as_str(),
            "device_pair" | "google_oauth" | "github_oauth" | "feishu_scan" | "site"
        ) || !seen.insert((&l.kind, digest.clone()))
        {
            return Err(ImportError::Integrity);
        }
        resources.push(FrozenResource {
            kind: l.kind.clone(),
            digest,
            principal: l.principal.clone(),
            expires_at: l.expires_at,
        });
    }
    Ok(Projection {
        issuer,
        subject,
        email_sha256,
        sessions,
        resources,
    })
}
