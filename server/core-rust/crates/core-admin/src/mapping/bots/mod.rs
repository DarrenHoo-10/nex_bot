mod returning;
use crate::import::{Column, Kind, Mapping};
pub use returning::prepare_return;
/// Run on the frozen source used by Plan. No row contents are reported.
#[derive(Debug, PartialEq, Eq)]
pub enum ScopeError {
    Source,
    OutsidePersonal(u64),
}
impl std::fmt::Display for ScopeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Source => f.write_str("无法核对 bots.workspace_id"),
            Self::OutsidePersonal(n) => {
                write!(f, "bots.workspace_id 非 personal 行数 {n}，停止导入")
            }
        }
    }
}
impl std::error::Error for ScopeError {}
pub fn checked_tables(source: &rusqlite::Connection) -> Result<&'static [Mapping], ScopeError> {
    let count: u64 = source
        .query_row(
            "SELECT count(*) FROM bots WHERE workspace_id COLLATE BINARY IS NOT 'personal'",
            [],
            |row| row.get(0),
        )
        .map_err(|_| ScopeError::Source)?;
    if count != 0 {
        return Err(ScopeError::OutsidePersonal(count));
    }
    Ok(TABLES)
}
pub(crate) const TABLES: &[Mapping] = &[
    Mapping {
        validate: |row| match row.get("workspace_id")? {
            crate::import::Value::Text(scope) if scope == "personal" => Ok(()),
            _ => Err(crate::import::Error::InvalidSource {
                table: "bots",
                column: "workspace_id",
            }),
        },
        ..Mapping::copy(
            "bots",
            "app.bots",
            &["id"],
            &[
                Column::new("id", Kind::Text),
                Column::new("workspace_id", Kind::Text),
                Column::new("owner_user_id", Kind::Text),
                Column::new("name", Kind::Text),
                Column::new("instructions", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("model_connection_id", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("model_id", Kind::Text)
                },
                Column::new("status", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("legacy_id", Kind::Text)
                },
                Column::new("created_at", Kind::Integer),
                Column::new("version", Kind::Integer),
                Column::new("memory_epoch", Kind::Integer),
                Column::legacy_seq(),
            ],
        )
    },
    Mapping::copy(
        "agent_bootstrap",
        "app.agent_bootstrap",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column::new("completed_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "agent_roles",
        "app.agent_roles",
        &["workspace_id", "owner_user_id", "role"],
        &[
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("role", Kind::Text),
            Column::new("bot_id", Kind::Text),
        ],
    ),
    Mapping::copy(
        "bot_appearance",
        "app.bot_appearance",
        &["bot_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("appearance_json", Kind::Text),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "bot_custom_avatars",
        "app.bot_custom_avatars",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("mime", Kind::Text),
            Column::new("size", Kind::Integer),
            Column::new("ciphertext", Kind::Ciphertext),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping {
        defaults: &["cleanup_step"],
        ..Mapping::copy(
            "bot_lifecycle_operations",
            "app.bot_lifecycle_operations",
            &["id"],
            &[
                Column::new("id", Kind::Text),
                Column::new("preview_id", Kind::Text),
                Column::new("bot_id", Kind::Text),
                Column::new("created_at", Kind::Integer),
                Column::new("phase", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("replacement_id", Kind::Text)
                },
                Column::new("page_cursor", Kind::Text),
                Column::new("retry_at", Kind::Integer),
            ],
        )
    },
    Mapping {
        defaults: &["enqueue_at"],
        ..Mapping::copy(
            "bot_lifecycle_objects",
            "app.bot_lifecycle_objects",
            &["operation_id", "object_key"],
            &[
                Column::new("operation_id", Kind::Text),
                Column::new("object_key", Kind::Text),
            ],
        )
    },
    Mapping::copy(
        "bot_lifecycle_revisions",
        "app.bot_lifecycle_revisions",
        &["bot_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("revision", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "bot_policies",
        "app.bot_policies",
        &["bot_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("policy_json", Kind::Text),
            Column::new("approval_mode", Kind::Text),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "bot_projects",
        "app.bot_projects",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("device_id", Kind::Text),
            Column::new("cwd", Kind::Text),
            Column::new("label", Kind::Text),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "bot_public_profiles",
        "app.bot_public_profiles",
        &["bot_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("expertise_json", Kind::Text),
        ],
    ),
    Mapping::copy(
        "bot_skills",
        "app.bot_skills",
        &["bot_id", "id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("id", Kind::Text),
            Column::new("title", Kind::Text),
            Column::new("content", Kind::Text),
            Column::new("version", Kind::Integer),
        ],
    ),
];

#[cfg(test)]
#[tokio::test]
async fn import_d06_and_resume() {
    use crate::import::{Plan, Secrets, Snapshot};
    use core_store::postgres::fixture::isolated;
    isolated(|db| async move {
        let path =
            std::env::temp_dir().join(format!("core-test-D06-{}.sqlite", uuid::Uuid::new_v4()));
        let cipher =
            core_domain::legacy_crypto::WorkspaceCipher::from_root(&[7; 32], None).unwrap();
        let keys = Secrets::from_root(&[7; 32], None).unwrap();
        let sql = include_str!("../../../../../fixtures/D06/import.sql")
            .replace("@cipher@", &cipher.encrypt("iVBORw0KGgo=").unwrap());
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(&sql)
            .unwrap();
        const USERS: &[Mapping] = &[Mapping::copy(
            "users",
            "app.users",
            &["id"],
            &[
                Column::new("id", Kind::Text),
                Column::new("status", Kind::Text),
            ],
        )];
        let mappings = checked_tables(&rusqlite::Connection::open(&path).unwrap()).unwrap();
        let tables = [USERS, mappings].concat();
        db.phase("IMPORTING").await;
        let files = [Snapshot {
            path: &path,
            tables: &tables,
        }];
        let plan = Plan {
            wid: db.wid,
            version: "D06-1",
            chunk_size: 10,
            secrets: Some(&keys),
            seal: false,
        };
        let first = plan.run(&db.import, &files, |_| true).await.unwrap();
        assert_eq!(
            (first.inserted, first.checked, first.verified_tables),
            (13, 13, tables.len() as u64)
        );
        let second = plan.run(&db.import, &files, |_| true).await.unwrap();
        assert_eq!((second.inserted, second.checked), (0, 13));
        std::fs::remove_file(path).unwrap();
    })
    .await;
}

#[cfg(test)]
#[test]
fn bot_scope_reports_all_invalid_rows_before_import() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE bots(workspace_id TEXT);
        INSERT INTO bots VALUES('personal'),(''),(NULL),('other'),('Personal')",
    )
    .unwrap();
    assert_eq!(
        checked_tables(&db).err(),
        Some(ScopeError::OutsidePersonal(4))
    );
    db.execute_batch("DELETE FROM bots WHERE workspace_id IS NOT 'personal'")
        .unwrap();
    assert!(checked_tables(&db).is_ok());
}
