use crate::import::{Column, Kind, Mapping};
pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "external_bots",
        "app.external_bots",
        &["bot_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("platform", Kind::Text),
            Column::new("token_hash", Kind::Text),
            Column::new("intro", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("linked_device_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("wake_url", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("wake_secret_enc", Kind::Ciphertext)
            },
            Column {
                nullable: true,
                ..Column::new("pending_secret_enc", Kind::Ciphertext)
            },
            Column::new("wake_signature_header", Kind::Text),
            Column::new("wake_status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("wake_error", Kind::Text)
            },
            Column::new("wake_failures", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("last_wake_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("checkin_every_minutes", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("last_seen_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("signal_key_hash", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("signal_last_seen_at", Kind::Integer)
            },
            Column::new("inbox_read_seq", Kind::Integer),
            Column::new("created_at", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "external_bot_pairing_codes",
        "app.external_bot_pairing_codes",
        &["code_hash"],
        &[
            Column::new("code_hash", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("platform", Kind::Text),
            Column::new("display_name", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("rebind_bot_id", Kind::Text)
            },
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("paired_bot_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("paired_device_id", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
            Column::new("expires_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "external_bot_group_cursors",
        "app.external_bot_group_cursors",
        &["bot_id", "group_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("group_id", Kind::Text),
            Column::new("read_seq", Kind::Integer),
            Column::new("joined_seq", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "external_bot_delegations",
        "app.external_bot_delegations",
        &["call_id"],
        &[
            Column::new("call_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("sender_id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            Column::new("session_id", Kind::Text),
            Column::new("message_id", Kind::Text),
            Column::new("message_seq", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("reply_id", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("closed_at", Kind::Integer)
            },
        ],
    ),
];

/// Only a stopped SQLite candidate may be passed here. The controller must re-check D04
/// device leases, D07 message receipts and D13 membership before admitting traffic.
pub fn prepare_return(
    copy: &mut rusqlite::Connection,
    target: (uuid::Uuid, u64),
    ledger: Option<&core_domain::domains::external_bots::ReturnLedger>,
    reconciled: bool,
) -> crate::import::Result<bool> {
    use crate::import::Error;
    let Some(l) = ledger.filter(|v| (v.wid, v.cut_epoch) == target && !v.uncertain && reconciled)
    else {
        return Ok(false);
    };
    let tx = copy.transaction()?;
    // Preserve only pre-existing identities. A missing bot or a revoked grant needs
    // lifecycle reconciliation before the old runtime can be re-enabled.
    let ids = tx
        .prepare("SELECT bot_id FROM external_bots")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if ids.len() != l.bots.len()
        || ids
            .iter()
            .any(|id| !l.bots.iter().any(|b| b["bot_id"] == id.as_str()))
    {
        return Ok(false);
    }
    // Clear nullable unique keys first, so an exchange between two identities
    // doesn't depend on row order. Transaction rollback restores them on error.
    tx.execute(
        "UPDATE external_bots SET linked_device_id=NULL,signal_key_hash=NULL",
        [],
    )?;
    tx.execute("DELETE FROM external_bot_pairing_codes", [])?;
    tx.execute("DELETE FROM external_bot_group_cursors", [])?;
    tx.execute("DELETE FROM external_bot_delegations", [])?;
    for (m, rows) in TABLES.iter().zip([&l.bots, &l.codes, &l.cursors, &l.calls]) {
        let cols: Vec<_> = m.columns.iter().map(|c| c.source).collect();
        let placeholders = vec!["?"; cols.len()].join(",");
        let fields = cols.join(",");
        let update = cols
            .iter()
            .filter(|name| **name != "bot_id")
            .map(|name| format!("{name}=excluded.{name}"))
            .collect::<Vec<_>>()
            .join(",");
        let suffix = if m.source == "external_bots" {
            format!(" ON CONFLICT(bot_id) DO UPDATE SET {update}")
        } else {
            String::new()
        };
        let mut stmt = tx.prepare(&format!(
            "INSERT INTO {}({fields}) VALUES({placeholders}){suffix}",
            m.source
        ))?;
        for row in rows {
            let values = cols
                .iter()
                .map(|field| match row.get(*field) {
                    Some(serde_json::Value::Null) => Ok(rusqlite::types::Value::Null),
                    Some(serde_json::Value::String(s)) => {
                        Ok(rusqlite::types::Value::Text(s.clone()))
                    }
                    Some(v) if v.is_i64() => Ok(rusqlite::types::Value::Integer(
                        v.as_i64().ok_or(Error::Integrity)?,
                    )),
                    _ => Err(Error::Integrity),
                })
                .collect::<crate::import::Result<Vec<_>>>()?;
            if stmt.execute(rusqlite::params_from_iter(values))? != 1 {
                return Err(Error::Integrity);
            }
        }
    }
    tx.commit()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Plan, Secrets, Snapshot};
    use core_domain::domains::{external_bots::sha, vault::VaultKey};
    use core_store::postgres::fixture::{Database, isolated};
    #[tokio::test]
    async fn imported_credentials_and_unanswered_calls_survive_restart() {
        async fn scenario(db: Database) {
            let path = std::env::temp_dir().join(format!("ext-{}.sqlite", uuid::Uuid::new_v4()));
            let token = sha("nbext_synthetic");
            let signal = sha("nbsig_synthetic");
            let key = VaultKey::from_root(&[71; 32], None).expect("fixture");
            let cipher = key.encrypt("test").expect("encrypt");
            {
                let conn = rusqlite::Connection::open(&path).expect("fixture");
                conn.execute_batch(r#"CREATE TABLE IF NOT EXISTS external_bots (
  bot_id TEXT PRIMARY KEY,
  workspace_id TEXT NOT NULL,
  owner_user_id TEXT NOT NULL,
  platform TEXT NOT NULL CHECK(platform IN ('grok','muse','dot')),
  token_hash TEXT NOT NULL UNIQUE CHECK(length(token_hash) = 64),
  intro TEXT NOT NULL DEFAULT '',
  linked_device_id TEXT,
  wake_url TEXT,
  wake_secret_enc TEXT,
  pending_secret_enc TEXT,
  wake_signature_header TEXT NOT NULL DEFAULT 'x-hub-signature-256',
  wake_status TEXT NOT NULL DEFAULT 'none' CHECK(wake_status IN ('none','active','failed','disabled')),
  wake_error TEXT,
  wake_failures INTEGER NOT NULL DEFAULT 0 CHECK(wake_failures >= 0),
  last_wake_at INTEGER,
  checkin_every_minutes INTEGER,
  last_seen_at INTEGER,
  signal_key_hash TEXT CHECK(signal_key_hash IS NULL OR length(signal_key_hash) = 64),
  signal_last_seen_at INTEGER,
  inbox_read_seq INTEGER NOT NULL DEFAULT 0 CHECK(inbox_read_seq >= 0),
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS external_bots_device ON external_bots(linked_device_id) WHERE linked_device_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS external_bots_signal_key ON external_bots(signal_key_hash) WHERE signal_key_hash IS NOT NULL;
CREATE INDEX IF NOT EXISTS external_bots_scope ON external_bots(workspace_id, owner_user_id);

CREATE TABLE IF NOT EXISTS external_bot_group_cursors (
  bot_id TEXT NOT NULL,
  group_id TEXT NOT NULL,
  read_seq INTEGER NOT NULL DEFAULT 0 CHECK(read_seq >= 0),
  joined_seq INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(bot_id, group_id)
) STRICT;

CREATE TABLE IF NOT EXISTS external_bot_pairing_codes (
  code_hash TEXT PRIMARY KEY CHECK(length(code_hash) = 64),
  workspace_id TEXT NOT NULL,
  owner_user_id TEXT NOT NULL,
  platform TEXT NOT NULL CHECK(platform IN ('grok','muse','dot')),
  display_name TEXT NOT NULL DEFAULT '',
  rebind_bot_id TEXT,
  status TEXT NOT NULL CHECK(status IN ('pending','paired','expired')),
  paired_bot_id TEXT,
  paired_device_id TEXT,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL
) STRICT;
CREATE TABLE external_bot_delegations (
  call_id TEXT PRIMARY KEY, bot_id TEXT NOT NULL, sender_id TEXT NOT NULL,
  conversation_id TEXT NOT NULL, session_id TEXT NOT NULL,
  message_id TEXT NOT NULL UNIQUE, message_seq INTEGER NOT NULL,
  reply_id TEXT UNIQUE, created_at INTEGER NOT NULL, closed_at INTEGER,
  UNIQUE(bot_id,message_seq)
) STRICT;
CREATE INDEX external_delegations_open ON external_bot_delegations(bot_id,message_seq) WHERE closed_at IS NULL;

 INSERT INTO external_bot_delegations VALUES('c','b','s','conv','sess','m',99,NULL,1,NULL);"#).expect("schema");
                conn.execute("INSERT INTO external_bots(bot_id,workspace_id,owner_user_id,platform,token_hash,signal_key_hash,wake_secret_enc,created_at,updated_at) VALUES('b','personal','local-owner','muse',?1,?2,?3,1,2)",[&token,&signal,&cipher]).expect("insert");
                conn.execute("INSERT INTO external_bot_pairing_codes(code_hash,workspace_id,owner_user_id,platform,status,paired_bot_id,created_at,expires_at) VALUES(?1,'personal','local-owner','muse','paired','b',1,2)",[sha("SAMPLE")]).expect("paired");
            }
            db.phase("IMPORTING").await;
            let secrets = Secrets::from_root(&[71; 32], None).expect("root");
            for seal in [false, true] {
                let plan = Plan {
                    wid: db.wid,
                    version: "external.1",
                    chunk_size: 1,
                    secrets: Some(&secrets),
                    seal,
                };
                let report = plan
                    .run(
                        &db.import,
                        &[Snapshot {
                            path: &path,
                            tables: TABLES,
                        }],
                        |_| true,
                    )
                    .await
                    .expect("import");
                assert_eq!(report.checked, 3);
                if seal {
                    assert_eq!(report.inserted, 0)
                }
            }
            let ok:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.external_bots b JOIN app.external_bot_delegations d USING(wid,bot_id) WHERE b.wid=$1 AND token_hash=$2 AND signal_key_hash=$3 AND wake_secret_enc=$4 AND d.message_seq=99 AND d.closed_at IS NULL)")
 .bind(db.wid).bind(token).bind(signal).bind(cipher).fetch_one(&db.admin).await.expect("check");
            assert!(ok);
            let read = async |table: &str| {
                sqlx::query_scalar::<_, serde_json::Value>(&format!(
                    "SELECT to_jsonb(t)-'wid'-'wait_until' FROM app.{table} t"
                ))
                .fetch_all(&db.admin)
                .await
                .expect("cut")
            };
            let mut ledger = core_domain::domains::external_bots::ReturnLedger {
                wid: db.wid,
                cut_epoch: 1,
                uncertain: false,
                devices: vec![],
                bots: read("external_bots").await,
                codes: read("external_bot_pairing_codes").await,
                cursors: vec![],
                calls: read("external_bot_delegations").await,
            };
            {
                let mut copy = rusqlite::Connection::open(&path).expect("copy");
                assert!(
                    !prepare_return(&mut copy, (db.wid, 2), Some(&ledger), true)
                        .expect("wrong cut")
                );
                assert!(
                    !prepare_return(&mut copy, (db.wid, 1), Some(&ledger), false)
                        .expect("unverified")
                );
                let mut second = ledger.bots[0].clone();
                second["bot_id"] = serde_json::json!("c");
                second["token_hash"] = serde_json::json!(sha("fixture:c"));
                second["signal_key_hash"] = ledger.bots[0]["signal_key_hash"].clone();
                second["linked_device_id"] = serde_json::json!("old");
                ledger.bots[0]["signal_key_hash"] = serde_json::json!(sha("fixture:signal"));
                ledger.bots[0]["linked_device_id"] = serde_json::json!("other");
                ledger.bots.push(second);
                copy.execute(
                    "UPDATE external_bots SET linked_device_id='old' WHERE bot_id='b'",
                    [],
                )
                .expect("old link");
                copy.execute("INSERT INTO external_bots(bot_id,workspace_id,owner_user_id,platform,token_hash,signal_key_hash,linked_device_id,created_at,updated_at)
                    VALUES('c','personal','local-owner','muse',?1,?2,'other',1,2)",[sha("fixture:c"),sha("fixture:signal")]).expect("second");
                for _ in 0..2 {
                    assert!(
                        prepare_return(&mut copy, (db.wid, 1), Some(&ledger), true)
                            .expect("rollback")
                    )
                }
            }
            std::fs::remove_file(path).expect("cleanup")
        }
        isolated(scenario).await;
    }
}
