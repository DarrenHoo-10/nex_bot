//! Single-account source scope isolation and anti-contamination verification.
//!
//! Explicitly separates `SourceScope::SubAccount` vs `SourceScope::Root` and
//! rejects any snapshot that contains another account's identity, session,
//! login transaction, device, grant, approval, bot, deletion registry entry,
//! shared Feishu channel state, or Stock finance state. Never silently filters
//! or skips unsupported rows.

use super::super::{
    progress,
    wire::{self, Failure},
};
use core_domain::site::config::ISSUER;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SourceScope {
    /// Sub-account under `account-workspaces/<workspaceKey>` using HKDF-derived vault key.
    SubAccount,
    /// Root workspace (`data/core.db`) using root vault key. Admitted only when
    /// proven free of multi-account/shared root contamination.
    Root,
}

/// Closed, low-sensitivity classification of unsupported or unsafe source states
/// rejected by D2 finalization (never leaks identities, paths, or row values).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UnsupportedReason {
    MultipleIdentitiesOrUsers,
    ForeignSessionOrSecret,
    PendingOrActiveLoginTransaction,
    DeletedSubjectsPresent,
    ForeignDeviceOrGrant,
    PendingDeviceEnrollment,
    ForeignApprovalOrBot,
    UnconsumedRootInvite,
    SharedFeishuPresent,
    StockFinancePresent,
    MissingFeishuStickerAsset,
}

impl UnsupportedReason {
    pub(crate) fn failure(self) -> Failure {
        match self {
            Self::MultipleIdentitiesOrUsers
            | Self::ForeignSessionOrSecret
            | Self::ForeignDeviceOrGrant
            | Self::ForeignApprovalOrBot
            | Self::UnconsumedRootInvite => Failure::Binding,
            Self::PendingOrActiveLoginTransaction | Self::PendingDeviceEnrollment => {
                Failure::Conflict
            }
            Self::DeletedSubjectsPresent => Failure::Privacy,
            Self::SharedFeishuPresent | Self::StockFinancePresent => Failure::Schema,
            Self::MissingFeishuStickerAsset => Failure::Source,
        }
    }
}

pub(super) struct PurityStats {
    pub private_feishu_apps: u64,
    pub pending_approvals: u64,
}

/// Verifies strictly single-account purity inside an already-opened immutable
/// read-only `core.db` transaction. Returns `Err(UnsupportedReason)` on the
/// first multi-account, shared-channel, Stock, or root-contamination defect.
pub(super) fn verify_single_account_purity(
    core: &Connection,
    scope: SourceScope,
    workspace_key: &str,
) -> std::result::Result<PurityStats, UnsupportedReason> {
    let db_err = |_| UnsupportedReason::MultipleIdentitiesOrUsers;

    // 1. Exactly one local owner user, one personal workspace, one active membership.
    let valid_owner: bool = core
        .query_row(
            "SELECT (SELECT count(*) FROM main.users) = 1
                AND EXISTS(SELECT 1 FROM main.users WHERE id='local-owner' AND status='active')
                AND (SELECT count(*) FROM main.workspaces) = 1
                AND EXISTS(SELECT 1 FROM main.workspaces
                           WHERE id='personal' AND owner_user_id='local-owner' AND status='active')
                AND (SELECT count(*) FROM main.memberships) = 1
                AND EXISTS(SELECT 1 FROM main.memberships
                           WHERE workspace_id='personal' AND user_id='local-owner' AND status='active')",
            [],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    if !valid_owner {
        return Err(UnsupportedReason::MultipleIdentitiesOrUsers);
    }

    // 2. Single connected identity_provider and sole external identity matching workspace_key.
    let provider_rows: i64 = core
        .query_row("SELECT count(*) FROM main.identity_provider", [], |r| {
            r.get(0)
        })
        .map_err(db_err)?;
    if provider_rows != 1 {
        return Err(UnsupportedReason::MultipleIdentitiesOrUsers);
    }
    let (ext_id, subject): (String, String) = core
        .query_row(
            "SELECT e.id, e.subject
             FROM main.identity_provider p
             JOIN main.external_identities e ON e.id = p.external_identity_id
             WHERE p.id = 1 AND p.connected = 1 AND p.base_url = ?1
               AND e.issuer = ?1 AND e.user_id = 'local-owner'
               AND e.status = 'active' AND e.revoked_at IS NULL",
            [ISSUER],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(db_err)?;
    if subject.trim().is_empty()
        || progress::derive_workspace_key(ISSUER, &subject).as_deref() != Ok(workspace_key)
    {
        return Err(UnsupportedReason::MultipleIdentitiesOrUsers);
    }
    let foreign_identities: i64 = core
        .query_row(
            "SELECT count(*) FROM main.external_identities
             WHERE issuer <> ?1 OR subject <> ?2 OR user_id <> 'local-owner'
                OR (id <> ?3 AND status = 'active')",
            rusqlite::params![ISSUER, &subject, &ext_id],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    if foreign_identities != 0 {
        return Err(UnsupportedReason::MultipleIdentitiesOrUsers);
    }

    // 3. No public login transactions or identity-login:* secrets (prevents leaking other users' logins).
    let login_tx_rows: i64 = core
        .query_row("SELECT count(*) FROM main.login_transactions", [], |r| {
            r.get(0)
        })
        .map_err(|_| UnsupportedReason::PendingOrActiveLoginTransaction)?;
    let login_secrets: i64 = core
        .query_row(
            "SELECT count(*) FROM main.secrets WHERE id GLOB 'identity-login:*'",
            [],
            |r| r.get(0),
        )
        .map_err(|_| UnsupportedReason::PendingOrActiveLoginTransaction)?;
    if login_tx_rows != 0 || login_secrets != 0 {
        return Err(UnsupportedReason::PendingOrActiveLoginTransaction);
    }

    // 4. Global deleted_subjects registry must be empty (root hosts other users' deletions;
    //    target subject itself must never be deleted).
    let deleted_rows: i64 = core
        .query_row("SELECT count(*) FROM main.deleted_subjects", [], |r| {
            r.get(0)
        })
        .map_err(|_| UnsupportedReason::DeletedSubjectsPresent)?;
    if deleted_rows != 0 {
        return Err(UnsupportedReason::DeletedSubjectsPresent);
    }

    // 5. All user_sessions, identity-session:* secrets, and identity_revocations must belong
    //    strictly to the single verified owner/identity.
    let foreign_sessions: i64 = core
        .query_row(
            "SELECT count(*) FROM main.user_sessions
             WHERE workspace_id <> 'personal' OR user_id <> 'local-owner'
                OR (external_identity_id IS NOT NULL AND external_identity_id <> ?1)",
            [&ext_id],
            |r| r.get(0),
        )
        .map_err(|_| UnsupportedReason::ForeignSessionOrSecret)?;
    let orphan_session_secrets: i64 = core
        .query_row(
            "SELECT count(*) FROM main.secrets s
             WHERE s.id GLOB 'identity-session:*'
               AND NOT EXISTS(
                 SELECT 1 FROM main.user_sessions u WHERE u.upstream_session_ref = s.id
               )",
            [],
            |r| r.get(0),
        )
        .map_err(|_| UnsupportedReason::ForeignSessionOrSecret)?;
    let foreign_revocations: i64 = core
        .query_row(
            "SELECT count(*) FROM main.identity_revocations r
             WHERE NOT EXISTS(SELECT 1 FROM main.user_sessions u WHERE u.id = r.session_id)",
            [],
            |r| r.get(0),
        )
        .map_err(|_| UnsupportedReason::ForeignSessionOrSecret)?;
    if foreign_sessions != 0 || orphan_session_secrets != 0 || foreign_revocations != 0 {
        return Err(UnsupportedReason::ForeignSessionOrSecret);
    }

    // 6. Unconsumed client_invites in Root could belong to pending external invitations.
    if scope == SourceScope::Root {
        let open_invites: i64 = core
            .query_row(
                "SELECT count(*) FROM main.client_invites WHERE consumed_at IS NULL",
                [],
                |r| r.get(0),
            )
            .map_err(|_| UnsupportedReason::UnconsumedRootInvite)?;
        if open_invites != 0 {
            return Err(UnsupportedReason::UnconsumedRootInvite);
        }
    }

    // 7. Devices, credentials, local grants, and enrollments must belong solely to personal/local-owner.
    let foreign_devices: i64 = core
        .query_row(
            "SELECT
               (SELECT count(*) FROM main.devices
                WHERE workspace_id <> 'personal' OR owner_user_id <> 'local-owner')
             + (SELECT count(*) FROM main.device_credentials c
                WHERE NOT EXISTS(SELECT 1 FROM main.devices d WHERE d.id = c.device_id))
             + (SELECT count(*) FROM main.device_local_grants
                WHERE workspace_id <> 'personal' OR owner_user_id <> 'local-owner')
             + (SELECT count(*) FROM main.device_enrollments
                WHERE (workspace_id IS NOT NULL AND workspace_id <> 'personal')
                   OR (owner_user_id IS NOT NULL AND owner_user_id <> 'local-owner'))",
            [],
            |r| r.get(0),
        )
        .map_err(|_| UnsupportedReason::ForeignDeviceOrGrant)?;
    if foreign_devices != 0 {
        return Err(UnsupportedReason::ForeignDeviceOrGrant);
    }
    let pending_enrollments: i64 = core
        .query_row(
            "SELECT count(*) FROM main.device_enrollments WHERE status = 'pending'",
            [],
            |r| r.get(0),
        )
        .map_err(|_| UnsupportedReason::PendingDeviceEnrollment)?;
    if pending_enrollments != 0 {
        return Err(UnsupportedReason::PendingDeviceEnrollment);
    }

    // 8. Approvals, tool_calls, bots, and personal_connectors must stay scoped to personal/local-owner.
    let foreign_work: i64 = core
        .query_row(
            "SELECT
               (SELECT count(*) FROM main.approvals
                WHERE workspace_id <> 'personal' OR owner_user_id <> 'local-owner')
             + (SELECT count(*) FROM main.tool_calls
                WHERE workspace_id <> 'personal' OR owner_user_id <> 'local-owner')
             + (SELECT count(*) FROM main.bots
                WHERE workspace_id <> 'personal' OR owner_user_id <> 'local-owner')
             + (SELECT count(*) FROM main.personal_connectors
                WHERE workspace_id <> 'personal' OR owner_user_id <> 'local-owner')",
            [],
            |r| r.get(0),
        )
        .map_err(|_| UnsupportedReason::ForeignApprovalOrBot)?;
    if foreign_work != 0 {
        return Err(UnsupportedReason::ForeignApprovalOrBot);
    }

    // 9. Shared Feishu channel tables MUST be empty (never re-enable or import shared Feishu).
    let shared_feishu_rows: i64 = core
        .query_row(
            "SELECT
               (SELECT count(*) FROM main.feishu_account_bindings)
             + (SELECT count(*) FROM main.feishu_account_codes)
             + (SELECT count(*) FROM main.feishu_group_claims)
             + (SELECT count(*) FROM main.feishu_group_members)
             + (SELECT count(*) FROM main.feishu_router_inbox)",
            [],
            |r| r.get(0),
        )
        .map_err(|_| UnsupportedReason::SharedFeishuPresent)?;
    if shared_feishu_rows != 0 {
        return Err(UnsupportedReason::SharedFeishuPresent);
    }

    // 10. Stock finance tables and enabled stock connectors MUST be empty.
    let stock_rows: i64 = core
        .query_row(
            "SELECT
               (SELECT count(*) FROM main.stock_finance_sessions)
             + (SELECT count(*) FROM main.stock_finance_bindings)
             + (SELECT count(*) FROM main.personal_connectors
                WHERE kind = 'stock-finance' AND enabled = 1)",
            [],
            |r| r.get(0),
        )
        .map_err(|_| UnsupportedReason::StockFinancePresent)?;
    if stock_rows != 0 {
        return Err(UnsupportedReason::StockFinancePresent);
    }

    let private_feishu_apps: u64 = core
        .query_row("SELECT count(*) FROM main.personal_feishu_apps", [], |r| {
            r.get(0)
        })
        .map_err(|_| UnsupportedReason::SharedFeishuPresent)?;
    let pending_approvals: u64 = core
        .query_row(
            "SELECT count(*) FROM main.approvals WHERE status = 'pending'",
            [],
            |r| r.get(0),
        )
        .map_err(|_| UnsupportedReason::ForeignApprovalOrBot)?;

    Ok(PurityStats {
        private_feishu_apps,
        pending_approvals,
    })
}

pub(super) fn check_purity_wire(
    core: &Connection,
    scope: SourceScope,
    workspace_key: &str,
) -> wire::Result<PurityStats> {
    verify_single_account_purity(core, scope, workspace_key).map_err(UnsupportedReason::failure)
}

#[allow(dead_code)]
pub(crate) fn diagnose_unsupported(
    core: &Connection,
    scope: SourceScope,
    workspace_key: &str,
) -> std::result::Result<(), UnsupportedReason> {
    verify_single_account_purity(core, scope, workspace_key).map(drop)
}

pub(super) fn verify_feishu_sticker_assets(
    core: &Connection,
    stickers_dir: Option<&std::path::Path>,
) -> wire::Result<Vec<(String, String)>> {
    let mut stmt = core
        .prepare(
            "SELECT local_path, content_hash FROM main.feishu_stickers
             WHERE local_path IS NOT NULL AND local_path <> ''
             ORDER BY id",
        )
        .map_err(|_| Failure::Integrity)?;
    let mut rows = stmt.query([]).map_err(|_| Failure::Integrity)?;
    let mut assets = Vec::new();
    while let Some(row) = rows.next().map_err(|_| Failure::Integrity)? {
        let file: String = row.get(0).map_err(|_| Failure::Integrity)?;
        let digest: String = row.get(1).map_err(|_| Failure::Integrity)?;
        if file.is_empty()
            || file.contains("..")
            || !file
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            || !progress::valid_hex(&digest, 64)
        {
            return Err(Failure::Integrity);
        }
        assets.push((file, digest));
    }
    if !assets.is_empty() && stickers_dir.is_none() {
        return Err(UnsupportedReason::MissingFeishuStickerAsset.failure());
    }
    Ok(assets)
}
