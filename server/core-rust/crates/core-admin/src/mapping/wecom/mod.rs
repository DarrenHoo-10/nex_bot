use crate::import::{Column, Kind, Mapping};
mod inventory;
pub use inventory::stopped_inventory;
pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "personal_wecom_apps",
        "app.personal_wecom_apps",
        &["connector_id"],
        &[
            Column::new("connector_id", Kind::Text),
            Column::new("wecom_bot_id", Kind::Text),
            Column::new("bot_secret", Kind::Ciphertext),
            Column {
                nullable: true,
                ..Column::new("name", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("owner_userid", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("bind_code", Kind::Ciphertext)
            },
            Column {
                nullable: true,
                ..Column::new("bind_expires_at", Kind::Integer)
            },
            Column::new("bind_attempts", Kind::Integer),
            Column::new("bot_id", Kind::Text),
            Column::new("receiver_generation", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("verified_at", Kind::Integer)
            },
            Column::new("connection", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("error", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping {
        defaults: &["receiver_generation"],
        ..Mapping::copy(
            "personal_wecom_messages",
            "app.personal_wecom_messages",
            &["wecom_bot_id", "message_id"],
            &[
                Column::new("message_id", Kind::Text),
                Column::new("wecom_bot_id", Kind::Text),
                Column::new("chat_id", Kind::Text),
                Column::new("chat_type", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("req_id", Kind::Text)
                },
                Column::new("sender_userid", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("task_id", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("input_seq", Kind::Integer)
                },
                Column::new("created_at", Kind::Integer),
                Column::new("state", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("lease_until", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("lease_token", Kind::Text)
                },
            ],
        )
    },
    Mapping::copy(
        "personal_wecom_task_origins",
        "app.personal_wecom_task_origins",
        &["task_id"],
        &[
            Column::new("task_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("connector_id", Kind::Text)
            },
            Column::new("bot_id", Kind::Text),
            Column::new("receiver_generation", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("chat_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("chat_type", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("sender_userid", Kind::Text)
            },
            Column::legacy_seq(),
        ],
    ),
    Mapping {
        defaults: &[],
        ..Mapping::copy(
            "personal_wecom_outbound",
            "app.personal_wecom_outbound",
            &["source_key"],
            &[
                Column::new("source_key", Kind::Text),
                Column::new("wecom_bot_id", Kind::Text),
                Column::new("chat_id", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("message_id", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("answer_id", Kind::Text)
                },
                Column::new("actionable", Kind::Boolean),
                Column::new("created_at", Kind::Integer),
                Column::new("state", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("retry_at", Kind::Integer)
                },
            ],
        )
    },
];

/// Read only registration metadata from a frozen legacy database. Include
/// disabled rows and accounts with no apps. Do not expose bot or owner secrets.
pub fn registrations(
    source: &rusqlite::Connection,
) -> rusqlite::Result<Vec<core_domain::domains::wecom::Registration>> {
    let mut read = source.prepare(
        "SELECT wecom_bot_id,connector_id,created_at,verified_at IS NOT NULL
         FROM personal_wecom_apps ORDER BY wecom_bot_id",
    )?;
    read.query_map([], |r| {
        Ok(core_domain::domains::wecom::Registration {
            bot: r.get(0)?,
            connector: r.get(1)?,
            created_at: r.get(2)?,
            verified: r.get(3)?,
        })
    })?
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Plan, Secrets, Snapshot};
    use core_domain::legacy_crypto::WorkspaceCipher;
    use core_store::postgres::fixture::isolated;
    #[tokio::test]
    async fn legacy_import() {
        isolated(|db| async move{
            let path = std::env::temp_dir().join(format!("d20-{}.sqlite", uuid::Uuid::new_v4()));
            let key=WorkspaceCipher::from_root(&[7;32],None).unwrap();
            let encrypted=key.encrypt("synthetic").unwrap();
            {
                let source=rusqlite::Connection::open(&path).unwrap();
                let ddl=r#"CREATE TABLE personal_wecom_apps(connector_id TEXT PRIMARY KEY,wecom_bot_id,bot_secret,name,owner_userid,bind_code,bind_expires_at,bind_attempts,bot_id,receiver_generation,verified_at,connection,error,created_at);
CREATE TABLE personal_wecom_messages(message_id,wecom_bot_id,chat_id,chat_type,req_id,sender_userid,task_id,input_seq,created_at,state,lease_until,lease_token,PRIMARY KEY(wecom_bot_id,message_id));
CREATE TABLE personal_wecom_task_origins(task_id TEXT PRIMARY KEY,connector_id,bot_id,receiver_generation,chat_id,chat_type,sender_userid);
CREATE TABLE personal_wecom_outbound(source_key TEXT PRIMARY KEY,wecom_bot_id,chat_id,message_id,answer_id,actionable,created_at,state,retry_at);
INSERT INTO personal_wecom_apps VALUES('c','w','@cipher',NULL,'u','@cipher',1,0,'b',2,NULL,'connected',NULL,1);
INSERT INTO personal_wecom_messages VALUES('m','w','u','single',NULL,'u','t',3,2,'completed',NULL,NULL);
INSERT INTO personal_wecom_task_origins VALUES('t','c','b',2,'u','single','u');
INSERT INTO personal_wecom_outbound VALUES('s','w','u',NULL,NULL,0,2,'sending',NULL);"#;
                source.execute_batch(&ddl.replace("@cipher",&encrypted)).unwrap();
                let rows = registrations(&source).unwrap();
                assert_eq!(rows.len(),1);
                assert_eq!((&*rows[0].bot,&*rows[0].connector,rows[0].created_at,rows[0].verified),("w","c",1,false));
            }
            db.phase("IMPORTING").await;
            let secrets=Secrets::from_root(&[7;32],None).unwrap();
            let plan=Plan{wid:db.wid,version:"D20",chunk_size:2,secrets:Some(&secrets),seal:false};
            let files=[Snapshot{path:&path,tables:TABLES}];
            let result=plan.run(&db.import,&files,|_|true).await;
            std::fs::remove_file(path).unwrap();
            result.expect("legacy import");
            assert_eq!(sqlx::query_scalar::<_,i64>("SELECT receiver_generation FROM app.personal_wecom_messages WHERE message_id='m'").fetch_one(&db.admin).await.unwrap(),2);

        }).await;
    }
}
