//! Public (edge wid) projection of the frozen primary database.
mod delivery;
pub mod directory;
use crate::import::{Column, Disposition, Kind, Mapping, Value};
pub use delivery::COMMANDS;

pub fn identity_secret(id: &str) -> bool {
    id.starts_with("identity-session:") || id.starts_with("identity-login:")
}

const fn optional(name: &'static str, kind: Kind) -> Column {
    Column {
        nullable: true,
        ..Column::new(name, kind)
    }
}

/// W needs only the existing owner FK row. Include this in the distinct
/// workspace plan before app.bots. Never copy credentials to the W role.
pub const WORKSPACE: &[Mapping] = &[
    Mapping {
        disposition: Disposition::Split,
        ignored: &["version", "created_at"],
        ..Mapping::copy(
            "memberships",
            "app.memberships",
            &["workspace_id", "user_id"],
            &[
                Column::new("workspace_id", Kind::Text),
                Column::new("user_id", Kind::Text),
                Column::new("status", Kind::Text),
            ],
        )
    },
    Mapping {
        disposition: Disposition::Split,
        ignored: &[
            "token_hash",
            "external_identity_id",
            "upstream_session_ref",
            "revocation_mode",
            "status_checked_at",
            "created_at",
        ],
        ..Mapping::copy(
            "user_sessions",
            "app.user_sessions",
            &["id"],
            &[
                Column::new("id", Kind::Text),
                Column::new("workspace_id", Kind::Text),
                Column::new("user_id", Kind::Text),
                Column::new("protocol", Kind::Text),
                Column::new("expires_at", Kind::Integer),
                optional("revoked_at", Kind::Integer),
                Column::new("version", Kind::Integer),
            ],
        )
    },
    Mapping {
        disposition: Disposition::Split,
        ignored: &["last_seen_at"],
        ..Mapping::copy(
            "client_sessions",
            "app.client_sessions",
            &["session_id"],
            &[
                Column::new("session_id", Kind::Text),
                Column::new("name", Kind::Text),
                optional("client_instance_hash", Kind::Text),
            ],
        )
    },
    Mapping {
        disposition: Disposition::Split,
        ignored: &["display_name", "created_at", "version", "nickname", "email"],
        ..Mapping::copy(
            "users",
            "app.users",
            &["id"],
            &[
                Column::new("id", Kind::Text),
                Column::new("status", Kind::Text),
            ],
        )
    },
];

pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "users",
        "control.users",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("display_name", Kind::Text),
            Column::new("status", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column::new("version", Kind::Integer),
            optional("nickname", Kind::Text),
            optional("email", Kind::Text),
        ],
    ),
    Mapping::copy(
        "workspaces",
        "control.workspaces",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("core_id", Kind::Text),
            Column::new("singleton", Kind::Integer),
            Column::new("owner_user_id", Kind::Text),
            Column::new("name", Kind::Text),
            Column::new("status", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "memberships",
        "control.memberships",
        &["workspace_id", "user_id"],
        &[
            Column::new("workspace_id", Kind::Text),
            Column::new("user_id", Kind::Text),
            Column::new("status", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "external_identities",
        "control.external_identities",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("user_id", Kind::Text),
            Column::new("protocol", Kind::Text),
            Column::new("issuer", Kind::Text),
            Column::new("subject", Kind::Text),
            Column::new("status", Kind::Text),
            Column::new("created_at", Kind::Integer),
            optional("revoked_at", Kind::Integer),
        ],
    ),
    Mapping {
        disposition: Disposition::Split,
        filter: |r| Ok(matches!(r.get("id")?,Value::Text(id) if identity_secret(id))),
        ..Mapping::copy(
            "secrets",
            "control.identity_secrets",
            &["id"],
            &[
                Column::new("id", Kind::Text),
                Column::new("ciphertext", Kind::Ciphertext),
            ],
        )
    },
    Mapping::copy(
        "user_sessions",
        "control.user_sessions",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("user_id", Kind::Text),
            Column::new("token_hash", Kind::Text),
            Column::new("protocol", Kind::Text),
            optional("external_identity_id", Kind::Text),
            optional("upstream_session_ref", Kind::Text),
            Column::new("revocation_mode", Kind::Text),
            optional("status_checked_at", Kind::Integer),
            Column::new("created_at", Kind::Integer),
            Column::new("expires_at", Kind::Integer),
            optional("revoked_at", Kind::Integer),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "client_sessions",
        "control.client_sessions",
        &["session_id"],
        &[
            Column::new("session_id", Kind::Text),
            Column::new("name", Kind::Text),
            Column::new("last_seen_at", Kind::Integer),
            optional("client_instance_hash", Kind::Text),
        ],
    ),
    Mapping::copy(
        "client_invites",
        "control.client_invites",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("token_hash", Kind::Text),
            Column::new("name", Kind::Text),
            Column::new("expires_at", Kind::Integer),
            optional("consumed_at", Kind::Integer),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "identity_provider",
        "control.identity_provider",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column::new("type", Kind::Text),
            Column::new("base_url", Kind::Text),
            Column::new("display_name", Kind::Text),
            optional("external_identity_id", Kind::Text),
            Column::new("connected", Kind::Boolean),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "identity_revocations",
        "control.identity_revocations",
        &["session_id"],
        &[
            Column::new("session_id", Kind::Text),
            Column::new("secret_ref", Kind::Text),
            Column::new("attempts", Kind::Integer),
            Column::new("next_attempt_at", Kind::Integer),
            Column::new("expires_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "login_transactions",
        "control.login_transactions",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("provider_id", Kind::Text),
            Column::new("protocol", Kind::Text),
            Column::new("client_binding_hash", Kind::Text),
            Column::new("nonce_hash", Kind::Text),
            Column::new("status", Kind::Text),
            optional("state_hash", Kind::Text),
            optional("secret_ref", Kind::Text),
            optional("challenge_json", Kind::Text),
            Column::new("attempts", Kind::Integer),
            Column::new("created_at", Kind::Integer),
            Column::new("expires_at", Kind::Integer),
            optional("consumed_at", Kind::Integer),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "user_nickname_changes",
        "control.user_nickname_changes",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("user_id", Kind::Text),
            Column::new("nickname", Kind::Text),
            Column::new("changed_at", Kind::Integer),
        ],
    ),
    // Only the primary owner's nickname prompt crosses into G. The full
    // preferences table is imported separately under the workspace role.
    Mapping {
        disposition: Disposition::Split,
        filter: |r| Ok(matches!(r.get("key")?,Value::Text(key) if key=="user.nickname.onboarding")),
        ..Mapping::copy(
            "user_preferences",
            "control.user_preferences",
            &["key"],
            &[
                Column::new("key", Kind::Text),
                Column::new("value_json", Kind::Text),
                Column::new("version", Kind::Integer),
                Column::new("updated_at", Kind::Integer),
            ],
        )
    },
    Mapping::copy(
        "account_flags",
        "control.account_flags",
        &["key"],
        &[
            Column::new("key", Kind::Text),
            Column::new("value", Kind::Text),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "deleted_subjects",
        "control.deleted_subjects",
        &["issuer", "subject"],
        &[
            Column::new("issuer", Kind::Text),
            Column::new("subject", Kind::Text),
            Column::new("deleted_at", Kind::Integer),
        ],
    ),
];
#[cfg(test)]
mod tests;
