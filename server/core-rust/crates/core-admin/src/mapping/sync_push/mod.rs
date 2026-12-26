use crate::import::{Column, Kind::*, Mapping};
pub const TABLES: &[Mapping] = &[
    Mapping {
        ignored: &["id"],
        defaults: &[
            "boot_id",
            "cursor_value",
            "revision",
            "resume_floor",
            "privacy_seq",
            "gap_epoch",
        ],
        ..Mapping::copy(
            "sync_state",
            "app.sync_head",
            &["id"],
            &[Column::new("privacy_epoch", Integer)],
        )
    },
    Mapping {
        sequence: Some("seq"),
        ..Mapping::copy(
            "sync_events",
            "app.sync_event",
            &["seq"],
            &[
                Column::new("seq", Integer),
                Column::new("kind", Text),
                Column {
                    target: "created_ms",
                    ..Column::new("created_at", Integer)
                },
            ],
        )
    },
    Mapping {
        defaults: &["binding", "activity_seq", "activity_fingerprint"],
        ..Mapping::copy(
            "apns_devices",
            "app.apns_devices",
            &["token_hash"],
            &[
                Column::new("token_hash", Text),
                Column::new("token_ciphertext", Ciphertext),
                Column::new("workspace_id", Text),
                Column::new("owner_user_id", Text),
                Column::new("session_id", Text),
                Column::new("device_id", Text),
                Column::new("platform", Text),
                Column::new("environment", Text),
                Column::new("bundle_id", Text),
                Column::new("cli_enabled", Boolean),
                Column::new("reply_bot_ids", TextArray),
                Column::new("created_at", Integer),
                Column::new("updated_at", Integer),
                Column {
                    nullable: true,
                    ..Column::new("last_error", Text)
                },
                Column::new("retry_after", Integer),
                Column {
                    nullable: true,
                    ..Column::new("activity_token", Ciphertext)
                },
                Column {
                    nullable: true,
                    ..Column::new("activity_hash", Text)
                },
                Column::new("activity_bot_enabled", Boolean),
                Column::new("activity_cli_enabled", Boolean),
                Column::new("alerts_enabled", Boolean),
                Column::new("reply_all_bots", Boolean),
                Column::new("muted_bot_ids", TextArray),
                Column::new("appearance", Text),
            ],
        )
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Plan, Secrets, Snapshot};
    use core_domain::legacy_crypto::WorkspaceCipher;
    use core_store::postgres::fixture::isolated;
    use rusqlite::Connection;
    #[tokio::test]
    async fn legacy_import() {
        async fn run(db: core_store::postgres::fixture::Database) {
            let path = std::env::temp_dir().join(format!("core_test_{}.db", uuid::Uuid::new_v4()));
            let key = [42; 32];
            let cipher = WorkspaceCipher::from_workspace_key(&key).unwrap();
            {
                let sqlite = Connection::open(&path).unwrap();
                let encrypted = cipher.encrypt("ZmlsZQ==").unwrap();
                sqlite.execute_batch(&format!(r#"CREATE TABLE sync_state(id INTEGER PRIMARY KEY,privacy_epoch INTEGER);
INSERT INTO sync_state VALUES(1,7);
CREATE TABLE sync_events(seq INTEGER PRIMARY KEY AUTOINCREMENT,kind TEXT,created_at INTEGER);
INSERT INTO sync_events VALUES(201,'state',100),(202,'state',200),(209,'state',300);
DELETE FROM sync_events WHERE seq=209;
CREATE TABLE apns_devices(token_hash TEXT PRIMARY KEY,token_ciphertext TEXT,workspace_id TEXT,owner_user_id TEXT,session_id TEXT,device_id TEXT, platform TEXT,environment TEXT,bundle_id TEXT,cli_enabled INTEGER,reply_bot_ids TEXT,created_at INTEGER,updated_at INTEGER,last_error TEXT,retry_after INTEGER,activity_token TEXT,activity_hash TEXT,activity_bot_enabled INTEGER,activity_cli_enabled INTEGER,alerts_enabled INTEGER,reply_all_bots INTEGER,muted_bot_ids TEXT,appearance TEXT);
INSERT INTO apns_devices VALUES('hash','{encrypted}','w','o','s','d','ios','sandbox','example',1,'[]',1,1,NULL,0,NULL,NULL,0,0,1,0,'[]','system');"#)).unwrap();
            }
            db.phase("IMPORTING").await;
            let secrets = Secrets::from_root(&key, None).unwrap();
            let plan = Plan {
                wid: db.wid,
                version: "D03-resume-v2",
                chunk_size: 1,
                secrets: Some(&secrets),
                seal: false,
            };
            let files = [Snapshot {
                path: &path,
                tables: TABLES,
            }];
            let result = plan.run(&db.import, &files, |_| true).await;
            std::fs::remove_file(path).unwrap();
            result.expect("import");
            assert_eq!(
                sqlx::query_as::<_, (i64, i64)>(
                    "SELECT cursor_value,privacy_epoch FROM app.sync_head"
                )
                .fetch_one(&db.admin)
                .await
                .unwrap(),
                (209, 7)
            );
        }
        isolated(run).await
    }
}
