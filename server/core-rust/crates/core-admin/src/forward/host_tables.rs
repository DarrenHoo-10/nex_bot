//! Node creates these registries once per endpoint, not per account. The
//! strict offline importer needs their shape, never another account's rows.
use rusqlite::Connection;

const HOST_TABLES: &[(&str, &str)] = &[
    (
        "deleted_subjects",
        "issuer TEXT NOT NULL, subject TEXT NOT NULL, deleted_at INTEGER NOT NULL, PRIMARY KEY(issuer, subject)",
    ),
    (
        "feishu_account_bindings",
        "app_id TEXT NOT NULL,
        tenant_key TEXT NOT NULL,
        open_id TEXT NOT NULL,
        issuer TEXT NOT NULL,
        subject TEXT NOT NULL,
        enabled INTEGER NOT NULL DEFAULT 1,
        version INTEGER NOT NULL DEFAULT 1,
        PRIMARY KEY(app_id,tenant_key,open_id),
        UNIQUE(app_id,tenant_key,issuer,subject)",
    ),
    (
        "feishu_account_codes",
        "code_hash TEXT PRIMARY KEY,
        app_id TEXT NOT NULL,
        issuer TEXT NOT NULL,
        subject TEXT NOT NULL,
        expires_at INTEGER NOT NULL,
        consumed_at INTEGER",
    ),
    (
        "feishu_group_claims",
        "app_id TEXT NOT NULL,
        tenant_key TEXT NOT NULL,
        chat_id TEXT NOT NULL,
        issuer TEXT NOT NULL,
        subject TEXT NOT NULL,
        actor_open_id TEXT NOT NULL,
        enabled INTEGER NOT NULL DEFAULT 1,
        PRIMARY KEY(app_id,tenant_key,chat_id)",
    ),
    (
        "feishu_group_members",
        "app_id TEXT NOT NULL,
        tenant_key TEXT NOT NULL,
        chat_id TEXT NOT NULL,
        open_id TEXT NOT NULL,
        seen_at INTEGER NOT NULL,
        PRIMARY KEY(app_id,tenant_key,chat_id,open_id)",
    ),
    (
        "feishu_router_inbox",
        "app_id TEXT NOT NULL,
        tenant_key TEXT NOT NULL,
        message_id TEXT NOT NULL,
        chat_id TEXT NOT NULL,
        payload TEXT NOT NULL,
        state TEXT NOT NULL DEFAULT 'pending',
        target_issuer TEXT,
        target_subject TEXT,
        binding_version INTEGER,
        actor_open_id TEXT,
        PRIMARY KEY(app_id,tenant_key,chat_id,message_id)",
    ),
];

pub(super) fn host_only(name: &str) -> bool {
    HOST_TABLES.iter().any(|(table, _)| *table == name)
}

pub(super) fn host_tables_empty(conn: &Connection) -> rusqlite::Result<bool> {
    for (name, _) in HOST_TABLES {
        if conn
            .prepare(&format!("SELECT 1 FROM main.{name} LIMIT 1"))?
            .exists([])?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn complete_child_copy(copy: &Connection) -> rusqlite::Result<()> {
    for (name, fields) in HOST_TABLES {
        copy.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS main.{name}({fields}) STRICT;"
        ))?;
        if copy
            .prepare(&format!("SELECT 1 FROM main.{name} LIMIT 1"))?
            .exists([])?
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forward::{Source, catalog::Catalog};

    #[test]
    fn endpoint_only_tables_are_empty_and_match_the_offline_importer() {
        let db = Connection::open_in_memory().unwrap();
        complete_child_copy(&db).unwrap();
        let catalog = Catalog::production().unwrap();
        for (name, _) in HOST_TABLES {
            catalog.verify_table(&db, Source::Core, name).unwrap();
        }
        assert!(!host_only("personal_feishu_apps"));
        db.execute(
            "INSERT INTO deleted_subjects VALUES ('issuer','other',1)",
            [],
        )
        .unwrap();
        assert!(complete_child_copy(&db).is_err());
    }
}
