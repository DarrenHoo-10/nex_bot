use crate::import::{Column, Kind, Mapping};
pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "stock_finance_bindings",
        "app.stock_finance_bindings",
        &["instance_id"],
        &[
            Column::new("instance_id", Kind::Text),
            Column::new("issuer", Kind::Text),
            Column::new("subject", Kind::Text),
            Column::new("grant_id", Kind::Text),
            Column::new("lease", Kind::Ciphertext),
            Column::new("expires_at", Kind::Integer),
            Column::new("connector_id", Kind::Text),
            Column::new("auto_grant", Kind::Boolean),
            Column {
                nullable: true,
                ..Column::new("renewal", Kind::Ciphertext)
            },
        ],
    ),
    Mapping::copy(
        "stock_finance_sessions",
        "app.stock_finance_sessions",
        &["session_id"],
        &[
            Column::new("session_id", Kind::Text),
            Column::new("instance_id", Kind::Text),
            Column::new("grant_id", Kind::Text),
            Column::new("lease", Kind::Ciphertext),
        ],
    ),
    Mapping::copy(
        "stock_report_cursors",
        "app.stock_report_cursors",
        &["instance_id"],
        &[
            Column::new("instance_id", Kind::Text),
            Column::new("cursor", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "stock_public_report_cursors",
        "app.stock_public_report_cursors",
        &["instance_id"],
        &[
            Column::new("instance_id", Kind::Text),
            Column::new("cursor", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "stock_history_cursors",
        "app.stock_history_cursors",
        &["scope_id"],
        &[
            Column::new("scope_id", Kind::Text),
            Column::new("cursor", Kind::Integer),
            Column::new("has_more", Kind::Boolean),
            Column::new("tombstones", Kind::Boolean),
            Column {
                nullable: true,
                ..Column::new("last_error", Kind::Text)
            },
            Column::new("updated_at", Kind::Integer),
            Column::new("cursor_version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "stock_history_aliases",
        "app.stock_history_aliases",
        &["scope_id", "session_id"],
        &[
            Column::new("scope_id", Kind::Text),
            Column::new("session_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("conversation_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("deleted_at", Kind::Integer)
            },
        ],
    ),
    Mapping::copy(
        "stock_history_messages",
        "app.stock_history_messages",
        &["scope_id", "external_id"],
        &[
            Column::new("scope_id", Kind::Text),
            Column::new("external_id", Kind::Text),
            Column::new("session_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("message_id", Kind::Text)
            },
            Column::new("source_hash", Kind::Text),
            Column::new("source_cursor", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("deleted_at", Kind::Integer)
            },
        ],
    ),
    Mapping::copy(
        "stock_history_compactions",
        "app.stock_history_compactions",
        &["conversation_id"],
        &[
            Column::new("conversation_id", Kind::Text),
            Column::new("entry_id", Kind::Text),
            Column::new("summary", Kind::Text),
            Column::new("covered_count", Kind::Integer),
            Column::new("source_hash", Kind::Text),
            Column::new("created_at", Kind::Integer),
        ],
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Plan, Secrets, Snapshot};
    use core_domain::legacy_crypto::WorkspaceCipher;
    use core_store::postgres::fixture::isolated;
    #[tokio::test]
    async fn legacy_import() {
        isolated(|db| async move{
            let path = std::env::temp_dir().join(format!("d21-{}.sqlite", uuid::Uuid::new_v4()));
            let key=WorkspaceCipher::from_root(&[7;32],None).unwrap();
            let encrypted=key.encrypt("synthetic").unwrap();
            {
                let source=rusqlite::Connection::open(&path).unwrap();
                let ddl=r#"CREATE TABLE stock_finance_bindings(instance_id,issuer,subject,grant_id,lease,expires_at,connector_id,auto_grant,renewal,PRIMARY KEY(instance_id));
CREATE TABLE stock_finance_sessions(session_id,instance_id,grant_id,lease,PRIMARY KEY(session_id));
CREATE TABLE stock_report_cursors(instance_id,cursor,PRIMARY KEY(instance_id));
CREATE TABLE stock_public_report_cursors(instance_id,cursor,PRIMARY KEY(instance_id));
CREATE TABLE stock_history_cursors(scope_id,cursor,has_more,tombstones,last_error,updated_at,cursor_version,PRIMARY KEY(scope_id));
CREATE TABLE stock_history_aliases(scope_id,session_id,bot_id,conversation_id,deleted_at,PRIMARY KEY(scope_id,session_id));
CREATE TABLE stock_history_messages(scope_id,external_id,session_id,message_id,source_hash,source_cursor,deleted_at,PRIMARY KEY(scope_id,external_id));
CREATE TABLE stock_history_compactions(conversation_id,entry_id,summary,covered_count,source_hash,created_at,PRIMARY KEY(conversation_id));
INSERT INTO stock_finance_bindings VALUES('i','iss','sub','g','@cipher',9999999999999,'c',1,'@cipher');
INSERT INTO stock_finance_sessions VALUES('sid','i','g','@cipher');
INSERT INTO stock_report_cursors VALUES('i',42);
INSERT INTO stock_public_report_cursors VALUES('i',91);
INSERT INTO stock_history_cursors VALUES('k',14,1,1,NULL,3,2);
INSERT INTO stock_history_aliases VALUES('k','external','b','conv',NULL);
INSERT INTO stock_history_messages VALUES('k','14','external','msg','hash',14,NULL);
INSERT INTO stock_history_compactions VALUES('conv','entry','summary',4,'hash',1);"#;
                source.execute_batch(&ddl.replace("@cipher",&encrypted)).unwrap();
            }
            db.phase("IMPORTING").await;
            let secrets=Secrets::from_root(&[7;32],None).unwrap();
            let plan=Plan{wid:db.wid,version:"D21",chunk_size:2,secrets:Some(&secrets),seal:false};
            let files=[Snapshot{path:&path,tables:TABLES}];
            let result=plan.run(&db.import,&files,|_|true).await;
            std::fs::remove_file(path).unwrap();
            result.expect("legacy import");
            assert_eq!(sqlx::query_scalar::<_,i64>("SELECT cursor FROM app.stock_public_report_cursors").fetch_one(&db.admin).await.unwrap(),91);
        }).await;
    }
}
