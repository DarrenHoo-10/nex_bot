use crate::import::{Column, Disposition, Kind::*, Mapping, ObjectLookup, Value};
pub const TABLES: &[Mapping] = &[
    Mapping {
        disposition: Disposition::Split,
        ignored: &["ciphertext"],
        defaults: &["sweep_at"],
        ..Mapping::copy(
            "chat_attachments",
            "app.chat_attachments",
            &["id"],
            &[
                Column::new("id", Text),
                Column::legacy_seq(),
                Column::new("bot_id", Text),
                Column::new("session_id", Text),
                Column::new("name", Text),
                Column::new("mime", Text),
                Column::new("size", Integer),
                Column::new("created_at", Integer),
                Column {
                    nullable: true,
                    ..Column::new("message_id", Text)
                },
            ],
        )
    },
    // Empty legacy ciphertext denotes a migrated object, never a valid local blob.
    Mapping {
        disposition: Disposition::Split,
        ignored: &[
            "bot_id",
            "session_id",
            "name",
            "mime",
            "size",
            "created_at",
            "message_id",
        ],
        filter: |r| Ok(!matches!(r.get("ciphertext")?,Value::Text(v) if v.is_empty())),
        ..Mapping::copy(
            "chat_attachments",
            "app.attachment_bytes",
            &["id"],
            &[
                Column::new("id", Text),
                Column::new(
                    "ciphertext",
                    OffloadableCiphertext {
                        object_key: "object_key",
                        ciphertext_hash: "ciphertext_hash",
                        lookup: Some(ObjectLookup {
                            table: "attachment_objects",
                            local_key: "id",
                            foreign_key: "attachment_id",
                        }),
                    },
                ),
            ],
        )
    },
    Mapping::copy(
        "attachment_objects",
        "app.attachment_objects",
        &["attachment_id"],
        &[
            Column::new("attachment_id", Text),
            Column::new("object_key", Text),
            Column::new("ciphertext_hash", Text),
        ],
    ),
    Mapping::copy(
        "pending_attachment_deletions",
        "app.pending_attachment_deletions",
        &["object_key"],
        &[
            Column::new("object_key", Text),
            Column::new("created_at", Integer),
            Column::new("attempts", Integer),
            Column::new("next_retry_at", Integer),
        ],
    ),
    Mapping::copy(
        "pending_attachment_uploads",
        "app.pending_attachment_uploads",
        &["attachment_id", "object_key"],
        &[
            Column::new("attachment_id", Text),
            Column::new("object_key", Text),
            Column::new("created_at", Integer),
        ],
    ),
    Mapping {
        defaults: &["added"],
        ..Mapping::copy(
            "file_annotations",
            "app.file_annotations",
            &["bot_id", "revision", "id"],
            &[
                Column::legacy_seq(),
                Column::new("bot_id", Text),
                Column::new("revision", Text),
                Column::new("id", Text),
                Column::new("start", Integer),
                Column::new("end", Integer),
                Column::new("ciphertext", Ciphertext),
            ],
        )
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Plan, Secrets, Snapshot};
    use core_domain::{legacy_crypto::WorkspaceCipher, legacy_digest::hash};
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
                let digest = hash(&cipher.encrypt("Y2xvdWQ=").unwrap());
                sqlite.execute_batch(&format!(r#"CREATE TABLE chat_attachments(id TEXT PRIMARY KEY,bot_id TEXT,session_id TEXT,name TEXT,mime TEXT,size INTEGER,ciphertext TEXT,created_at INTEGER,message_id TEXT);
INSERT INTO chat_attachments VALUES('b','b','s','b.txt','text/plain',5,'',1,NULL),('a','b','s','a.txt','text/plain',4,'{encrypted}',1,NULL);
CREATE TABLE attachment_objects(attachment_id TEXT PRIMARY KEY,object_key TEXT,ciphertext_hash TEXT);
INSERT INTO attachment_objects VALUES('b','key','{digest}');
CREATE TABLE pending_attachment_deletions(object_key TEXT PRIMARY KEY,created_at INTEGER,attempts INTEGER,next_retry_at INTEGER);
INSERT INTO pending_attachment_deletions VALUES('old',4,2,8);
CREATE TABLE pending_attachment_uploads(attachment_id TEXT,object_key TEXT,created_at INTEGER,PRIMARY KEY(attachment_id,object_key));
INSERT INTO pending_attachment_uploads VALUES('a','active',3);
CREATE TABLE file_annotations(bot_id TEXT,revision TEXT,id TEXT,start INTEGER,end INTEGER,ciphertext TEXT,PRIMARY KEY(bot_id,revision,id));
INSERT INTO file_annotations(rowid,bot_id,revision,id,start,end,ciphertext) VALUES(10,'b','rev','z',0,1,'{encrypted}'),(45,'b','rev','a',0,1,'{encrypted}');"#)).unwrap();
            }
            db.phase("IMPORTING").await;
            let secrets = Secrets::from_root(&key, None).unwrap();
            let plan = Plan {
                wid: db.wid,
                version: "D14-legacy-seq-v2",
                chunk_size: 1,
                secrets: Some(&secrets),
                seal: false,
            };
            let files = [Snapshot {
                path: &path,
                tables: TABLES,
            }];
            crate::import::tests::cross_domain::seed_import_parents(&db, &plan, &path, TABLES)
                .await;
            let result = plan.run(&db.import, &files, |_| true).await;
            std::fs::remove_file(path).unwrap();
            result.expect("import");
            for (table, expected) in [
                (
                    "chat_attachments",
                    vec![("b".to_owned(), 1i64), ("a".to_owned(), 2)],
                ),
                (
                    "file_annotations",
                    vec![("z".to_owned(), 10), ("a".to_owned(), 45)],
                ),
            ] {
                let rows = sqlx::query_as::<_, (String, i64)>(&format!(
                    "SELECT id,legacy_seq FROM app.{table} ORDER BY legacy_seq"
                ))
                .fetch_all(&db.admin)
                .await
                .unwrap();
                assert_eq!(rows, expected);
            }
            assert_eq!(
                sqlx::query_scalar::<_, String>("SELECT id FROM app.attachment_bytes")
                    .fetch_one(&db.admin)
                    .await
                    .unwrap(),
                "a"
            );
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM app.attachment_bytes")
                    .fetch_one(&db.admin)
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM app.chat_attachments")
                    .fetch_one(&db.admin)
                    .await
                    .unwrap(),
                2
            );
        }
        isolated(run).await
    }
}
