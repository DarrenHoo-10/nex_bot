use super::{Scope, Snapshot, archive, load, postgres};
use crate::switch::files;
use core_domain::legacy_crypto::WorkspaceCipher;
use core_store::postgres::fixture::{Database, isolated};
use serde_json::{Value, json};
use sqlx::Executor;
use std::{fs, io::Write};
use uuid::Uuid;

// A frozen copy alone predates both the logout/deletion and the command.
// This is exactly what the old Node checks on login and request replay.
#[tokio::test]
async fn deleted_subject_and_completed_team_command_cannot_reappear_or_run_again() {
    async fn scenario(db: Database) {
        let edge: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        let mut tx = db.admin.begin().await.unwrap();
        sqlx::query("SET LOCAL session_replication_role='replica'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("INSERT INTO control.deleted_subjects(wid,issuer,subject,deleted_at) VALUES($1,'fixture','gone',42),($2,'fixture','other',43)")
            .bind(edge).bind(db.wid).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO app.cli_team_call_receipts(wid,caller_key,command,request_id,status,result_json,created_at,updated_at)
            SELECT $1,'session','send',s.id,'done','{\"ok\":true}',s.at,s.at FROM
            (VALUES ('once',(extract(epoch from now())*1000)::bigint),('expired',1)) s(id,at)")
            .bind(db.wid).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();

        let scope = Scope {
            cut_id: db.cut,
            cut_epoch: 1,
            edge,
            wid: db.wid,
        };
        let snapshot = postgres::fixture(&db.admin, scope).await.unwrap();
        let rows = serde_json::to_value(snapshot.state).unwrap();
        let old = rusqlite::Connection::open_in_memory().unwrap();
        old.execute_batch("CREATE TABLE deleted_subjects(issuer TEXT,subject TEXT,PRIMARY KEY(issuer,subject));
           CREATE TABLE cli_team_call_receipts(caller_key TEXT,command TEXT,request_id TEXT,status TEXT,
              PRIMARY KEY(caller_key,command,request_id));").unwrap();
        for r in rows["deleted_subjects"].as_array().into_iter().flatten() {
            old.execute(
                "INSERT INTO deleted_subjects VALUES(?,?)",
                [field(r, "issuer"), field(r, "subject")],
            )
            .unwrap();
        }
        for r in rows["cli_team_call_receipts"]
            .as_array()
            .into_iter()
            .flatten()
        {
            old.execute(
                "INSERT INTO cli_team_call_receipts VALUES(?,?,?,?)",
                [
                    field(r, "caller_key"),
                    field(r, "command"),
                    field(r, "request_id"),
                    field(r, "status"),
                ],
            )
            .unwrap();
        }
        let evidence:(i64,i64,i64,i64)=old.query_row("SELECT
          (SELECT count(*) FROM deleted_subjects WHERE issuer='fixture' AND subject='gone'),
          (SELECT count(*) FROM cli_team_call_receipts WHERE caller_key='session' AND command='send' AND request_id='once' AND status='done'),
          (SELECT count(*) FROM deleted_subjects WHERE subject='other'),
          (SELECT count(*) FROM cli_team_call_receipts WHERE request_id='expired')",
          [],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
        assert_eq!(evidence, (1, 1, 0, 0));
    }
    isolated(scenario).await;
}
fn field<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap()
}

async fn scope(db: &Database) -> Scope {
    let edge: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
    Scope {
        edge,
        wid: db.wid,
        cut_id: db.cut,
        cut_epoch: 1,
    }
}

#[tokio::test]
async fn inventory_keeps_deletions_and_sync_but_never_new_content_or_unrelated_credentials() {
    async fn scenario(db: Database) {
        let scope = scope(&db).await;
        let key = WorkspaceCipher::from_workspace_key(&[37; 32]).unwrap();
        let opaque = key.encrypt("synthetic-pair").unwrap();
        let mut tx = db.admin.begin().await.unwrap();
        tx.execute("SET LOCAL session_replication_role='replica'")
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO app.sync_head(wid,cursor_value,privacy_epoch,revision) VALUES($1,716,9,3)",
        )
        .bind(db.wid)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.user_preferences(wid,key,value_json,updated_at) VALUES
            ($1,'memory.reminders','{\"lastDay\":17}',42),($1,'other','\"private-value\"',44)",
        )
        .bind(db.wid)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query("INSERT INTO app.secrets(wid,id,ciphertext) VALUES
            ($1,'host-node-pair',$2),($1,'model-key','private-value'),($1,'vault:sec_demo','private-value')")
            .bind(db.wid).bind(&opaque).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO control.identity_secrets(wid,id,ciphertext) VALUES($1,'identity-session:abc',$2)")
            .bind(scope.edge).bind(&opaque).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,priority,status,created_at,updated_at,deleted_at,version)
            VALUES($1,'todo','personal','owner','private-value','普通','todo',2,5,5,8)")
            .bind(db.wid).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,deleted_ms,legacy_seq)
            SELECT $1,n::text,'b','owner',n,'user','message',n::text,CASE WHEN n=1 THEN '[已遗忘]' ELSE 'private-value' END,
             10,CASE WHEN n=2 THEN 21 END,n FROM generate_series(1,2051) n")
            .bind(db.wid).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO app.assistant_memory_refs(wid,memory_id,ord,ref_id,ref_hash)
            VALUES($1,'memory',1,'episode:ep','private-value')",
        )
        .bind(db.wid)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query("INSERT INTO app.retired_call_keys VALUES($1,repeat('a',64))")
            .bind(db.wid)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("INSERT INTO app.memory_forgotten_tasks(wid,task_id) VALUES($1,'old-task')")
            .bind(db.wid)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("INSERT INTO app.protection_commit(wid,cut_id,event_id,operation_id,sealed) VALUES
          ($1,$2,repeat('a',64),'sealed',true),($1,$2,repeat('b',64),'unsealed',false),($1,gen_random_uuid(),repeat('c',64),'wrong',true)")
          .bind(db.wid).bind(db.cut).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO app.auto_approval_settings VALUES($1,false,NULL,NULL,4)")
            .bind(db.wid)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("INSERT INTO app.agent_approval_settings VALUES($1,'b','standard',2)")
            .bind(db.wid)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let out = postgres::fixture(&db.admin, scope).await.unwrap();
        let encoded = serde_json::to_string(&out).unwrap();
        assert_eq!(out.state["agent_approval_settings"][0]["mode"], "standard");
        assert_eq!(out.state["auto_approval_settings"][0]["id"], 1);
        assert_eq!(out.state["auto_approval_settings"][0]["script"], "");
        assert_eq!(out.state["auto_approval_settings"][0]["enabled"], 0);
        assert!(out.state["agent_approval_rules"].is_empty());
        assert!(out.inventory.contains_key("model_connections"));
        assert!(out.inventory.contains_key("cli_agent_accounts"));
        assert!(out.evidence.contains_key("message_deletion_jobs"));
        assert!(!encoded.contains("private-value"));
        assert!(!encoded.contains("synthetic-pair"));
        assert_eq!(out.state["secrets"].len(), 2);
        assert_eq!(
            out.inventory["secrets"],
            [json!({"id":"model-key"}), json!({"id":"vault:sec_demo"})]
        );
        for row in &out.state["secrets"] {
            assert_eq!(
                &**key.decrypt(field(row, "ciphertext")).unwrap(),
                "synthetic-pair"
            );
        }
        assert_eq!(out.state["user_preferences"].len(), 1);
        assert_eq!(
            out.state["user_preferences"][0]["value_json"],
            "{\"lastDay\":17}"
        );
        assert_eq!(
            out.state["memory_forgotten_tasks"][0]["task_id"],
            "old-task"
        );
        assert_eq!(out.state["retired_call_keys"][0]["digest"], "a".repeat(64));
        assert_eq!(out.inventory["todos"][0]["deleted_at"], 5);
        assert_eq!(out.inventory["todos"][0]["version"], 8);
        let messages = &out.inventory["agent_messages"];
        assert_eq!(messages.len(), 2051);
        assert!(
            messages
                .iter()
                .any(|m| m["id"] == "2" && m["deleted_at"] == 21)
        );
        assert!(
            messages
                .iter()
                .all(|m| m.get("content").is_none() && m.get("content_hash").is_none())
        );
        for table in ["assistant_memory_refs", "app.assistant_memory_refs"] {
            assert!(!out.inventory.contains_key(table));
            assert!(!out.state.contains_key(table));
            assert!(!out.evidence.contains_key(table));
        }
        assert_eq!(
            out.evidence["redacted_messages"],
            [json!({"id":"1","forgotten":true})]
        );
        assert_eq!(out.evidence["sync_head"][0]["cursor_value"], 716);
        assert_eq!(out.evidence["sync_head"][0]["privacy_epoch"], 9);
        let seals = &out.evidence["app.protection_commit"];
        assert_eq!(seals.len(), 1);
        assert_eq!(seals[0]["operation_id"], "sealed");
        for missing in [
            "agent_input_receipts",
            "message_forward_receipts",
            "group_receipts",
            "agent_topic_inputs",
        ] {
            assert!(!out.state.contains_key(missing));
        }
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn stale_cut_and_partial_workspace_are_not_deletion_evidence() {
    async fn scenario(db: Database) {
        let scope = scope(&db).await;
        for stale in [
            Scope {
                cut_epoch: 2,
                ..scope
            },
            Scope {
                cut_id: Uuid::new_v4(),
                ..scope
            },
            Scope {
                edge: scope.wid,
                ..scope
            },
        ] {
            assert!(postgres::fixture(&db.admin, stale).await.is_err());
        }
        db.admin
            .execute("UPDATE control.authority SET phase='FROZEN'")
            .await
            .unwrap();
        assert!(postgres::fixture(&db.admin, scope).await.is_err());
        sqlx::query("UPDATE control.authority SET first_write_at=now() WHERE wid=$1")
            .bind(scope.edge)
            .execute(&db.admin)
            .await
            .unwrap();
        let out = postgres::fixture(&db.admin, scope).await.unwrap();
        assert!(out.public_ready && !out.primary_ready);
        assert!(out.frozen);
        assert!(out.state.contains_key("user_sessions"));
        assert!(!out.state.contains_key("devices"));
        assert!(out.inventory.is_empty());
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn role_checks_reject_writers_and_rls_filtered_reads() {
    async fn scenario(db: Database) {
        let scope = scope(&db).await;
        assert!(postgres::capture(&db.admin, scope).await.is_err());
        assert!(postgres::capture(&db.runtime, scope).await.is_err());
        // Reuse the fixture's disposable shadow role. No cluster login, password
        // or grant survives the isolated database teardown.
        let name: String = sqlx::query_scalar("SELECT current_user::text")
            .fetch_one(&db.shadow)
            .await
            .unwrap();
        db.admin
            .execute(
                format!(
                    "GRANT USAGE ON SCHEMA control,app TO {name};
          GRANT SELECT ON ALL TABLES IN SCHEMA control,app TO {name}"
                )
                .as_str(),
            )
            .await
            .unwrap();
        assert!(postgres::capture(&db.shadow, scope).await.is_err());
        db.admin
            .execute(format!("ALTER ROLE {name} BYPASSRLS").as_str())
            .await
            .unwrap();
        // The stock fixture places its edge role on the primary wid.
        sqlx::query("UPDATE control.principal SET wid=$1 WHERE purpose='edge'")
            .bind(scope.edge)
            .execute(&db.admin)
            .await
            .unwrap();
        assert!(
            postgres::capture(
                &db.shadow,
                Scope {
                    edge: scope.wid,
                    wid: scope.edge,
                    ..scope
                }
            )
            .await
            .is_err()
        );
        let snapshot = postgres::capture(&db.shadow, scope).await.unwrap();
        assert!(snapshot.primary_ready);
        assert!(!snapshot.frozen);
        db.phase("FROZEN").await;
        let partial = postgres::capture(&db.shadow, scope).await.unwrap();
        assert!(!partial.frozen);
        db.admin
            .execute(format!("GRANT UPDATE ON app.todos TO {name}").as_str())
            .await
            .unwrap();
        assert!(postgres::capture(&db.shadow, scope).await.is_err());
    }
    isolated(scenario).await;
}

#[test]
fn archive_authenticates_scope_age_and_bytes_preserves_last_good_and_rotates() {
    let tmp = files::Temporary::dir(&std::env::temp_dir().canonicalize().unwrap()).unwrap();
    let root = tmp.path();
    let key = root.join("key");
    files::create(&key).unwrap().write_all(&[13; 32]).unwrap();
    let scope = Scope {
        wid: Uuid::new_v4(),
        edge: Uuid::new_v4(),
        cut_id: Uuid::new_v4(),
        cut_epoch: 4,
    };
    let store = archive::Store::open(root, &key, scope).unwrap();
    let _lock = store.lock().unwrap();
    assert!(store.lock().is_err());
    let dir = root.join(format!("{}-{}", scope.cut_id, scope.cut_epoch));
    let latest = dir.join("latest.json");
    let mut snapshot = Snapshot::new(scope, 1);
    snapshot.public_ready = true;
    snapshot.primary_ready = true;
    snapshot
        .state
        .insert("example".into(), vec![json!({"token":"synthetic-only"})]);
    for i in 1..=5 {
        snapshot.captured_ms = i;
        snapshot.frozen = i == 5;
        let meta = store.publish(&snapshot).unwrap();
        assert_eq!(meta.captured_ms, i);
        assert_eq!(meta.frozen, snapshot.frozen);
        assert_eq!(
            serde_json::to_value(&meta)
                .unwrap()
                .as_object()
                .unwrap()
                .len(),
            5
        );
    }
    assert_eq!(
        fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "enc"))
            .count(),
        3
    );
    let mut meta: archive::Supplement = files::json(&latest).unwrap();
    assert!(meta.frozen);
    meta.frozen = false;
    assert!(load(root, &key, scope, &meta, 5).is_err());
    meta.frozen = true;
    snapshot.captured_ms = 2;
    assert!(store.publish(&snapshot).is_err());
    assert!(files::json::<archive::Supplement>(&latest).unwrap() == meta);
    let out = load(root, &key, scope, &meta, 900_005).unwrap();
    assert_eq!(out.state["example"][0]["token"], "synthetic-only");
    assert!(load(root, &key, scope, &meta, 900_006).is_err());
    assert!(load(root, &key, scope, &meta, 4).unwrap().frozen);
    assert!(load(root, &key, scope, &meta, 5 - 5_001).is_err());
    assert!(
        load(
            root,
            &key,
            Scope {
                wid: Uuid::new_v4(),
                ..scope
            },
            &meta,
            5
        )
        .is_err()
    );
    let path = dir.join(format!("5-{}.enc", meta.sha256));
    assert!(
        !fs::read_to_string(&path)
            .unwrap()
            .contains("synthetic-only")
    );
    fs::write(&key, [14; 32]).unwrap();
    assert!(load(root, &key, scope, &meta, 5).is_err());
    fs::write(&key, [13; 32]).unwrap();
    fs::write(&path, b"corrupted").unwrap();
    assert!(load(root, &key, scope, &meta, 5).is_err());
    assert!(crate::commands().any(|cmd| cmd.name == "export-return"));
}

#[tokio::test]
async fn repeatable_read_pins_the_primary_and_public_snapshot_together() {
    async fn scenario(db: Database) {
        let scope = scope(&db).await;
        let mut view = postgres::begin(&db.admin).await.unwrap();
        let (level,readonly):(String,String)=sqlx::query_as(
            "SELECT current_setting('transaction_isolation'),current_setting('transaction_read_only')")
            .fetch_one(&mut *view).await.unwrap();
        assert_eq!(
            (level.as_str(), readonly.as_str()),
            ("repeatable read", "on")
        );
        let mut write = db.admin.begin().await.unwrap();
        write
            .execute("SET LOCAL session_replication_role='replica'")
            .await
            .unwrap();
        sqlx::query("INSERT INTO control.deleted_subjects VALUES($1,'issuer','gone',45)")
            .bind(scope.edge)
            .execute(&mut *write)
            .await
            .unwrap();
        sqlx::query("INSERT INTO app.device_calls(wid,id,workspace_id,owner_user_id,bot_id,target_kind,device_id,grant_id,
          local_grant_id,grant_version,local_policy_version,status,delivery_count,lease_seq,deadline_at,result_hash,result_json,
          received_at,created_at,version,result_in_tool,wire_hash)
          VALUES ($1,'call','personal','owner','bot','device','phone','grant','local',1,1,'succeeded',1,1,90,
              repeat('b',64),'{}',12,10,3,true,repeat('c',64)),
            ($1,'queued','personal','owner','bot','device','phone','grant','local',1,1,'queued',0,0,90,
              NULL,NULL,NULL,10,1,false,NULL)").bind(db.wid).execute(&mut *write).await.unwrap();
        sqlx::query("INSERT INTO app.device_dispatch VALUES($1,'call','phone','cred',gen_random_uuid(),$2,1,1,
                'task','conversation','tool',NULL,repeat('a',64),false)")
            .bind(db.wid).bind(db.cut).execute(&mut *write).await.unwrap();
        sqlx::query(
            "UPDATE control.authority SET phase='FROZEN',first_write_at=now() WHERE cut_id=$1",
        )
        .bind(db.cut)
        .execute(&mut *write)
        .await
        .unwrap();
        write.commit().await.unwrap();
        let first = postgres::read(&mut view, scope).await.unwrap();
        assert!(!first.frozen);
        assert!(first.state["deleted_subjects"].is_empty());
        assert!(first.state["device_calls"].is_empty());
        view.commit().await.unwrap();
        let second = postgres::fixture(&db.admin, scope).await.unwrap();
        assert!(second.frozen);
        assert_eq!(second.state["deleted_subjects"].len(), 1);
        assert_eq!(second.state["device_calls"].len(), 1);
        let row = &second.state["device_calls"][0];
        assert_eq!(row["id"], "call");
        assert_eq!(row["result_in_tool"], 1);
        assert_eq!(row["wire_hash"], "c".repeat(64));
        assert_eq!(row["result_hash"], "b".repeat(64));
        assert_eq!(
            second.evidence["device_proof"][0]["dispatch_hash"],
            "a".repeat(64)
        );
    }
    isolated(scenario).await;
}
