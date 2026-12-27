use super::*;
use crate::import::Disposition;
use core_store::{
    Store, WriteTx,
    domains::conversations::fixture::Local,
    postgres::fixture::{Database, call},
    test_support::workspace,
};
use serde_json::json;

const GROUPS: &[Mapping] = &[
    Mapping::omit("agent_jobs", Disposition::Rebuild),
    Mapping::omit("group_projection_cleanup", Disposition::Rebuild),
    Mapping::omit("group_conversations", Disposition::Rebuild),
    Mapping::omit("group_task_origins", Disposition::Rebuild),
    Mapping::omit("group_messages", Disposition::Rebuild),
    Mapping::omit("native_groups", Disposition::Rebuild),
];
async fn import(
    db: &Database,
    setup: &str,
    projection: bool,
) -> crate::mapping::conversations::sessions::SessionReport {
    import_projection(db, setup, projection, false).await
}

async fn import_projection(
    db: &Database,
    setup: &str,
    projection: bool,
    linked: bool,
) -> crate::mapping::conversations::sessions::SessionReport {
    let main = Copy::create(include_str!("../../../../../../fixtures/D07/chat.sql"));
    let conn = Connection::open(&main.0).unwrap();
    conn.execute_batch(include_str!("../../../../../../fixtures/D08/legacy.sql"))
        .unwrap();
    conn.execute_batch(
        "CREATE TABLE agent_jobs(origin_task_id TEXT,conversation_id TEXT);
        CREATE TABLE group_projection_cleanup(runtime_id TEXT PRIMARY KEY);
        CREATE TABLE group_conversations(group_id TEXT,bot_id TEXT,conversation_id TEXT);
        CREATE TABLE group_task_origins(task_id TEXT,group_id TEXT,execution INTEGER);
        CREATE TABLE group_messages(group_id TEXT,deleted_at INTEGER);
        CREATE TABLE native_groups(id TEXT PRIMARY KEY);
        INSERT INTO native_groups VALUES('g');
        UPDATE transcript SET content='ERASED-MARKER';
        UPDATE agent_messages SET content='ORIGINAL' WHERE id='x';
        UPDATE conversation_handovers SET body='ERASED-MARKER';
        INSERT INTO context_checkpoints VALUES('k','b','task','c','ERASED-MARKER','a','b',4,100);",
    )
    .unwrap();
    conn.execute_batch(setup).unwrap();
    drop(conn);
    let runtime=Copy::create("CREATE TABLE projections(id TEXT PRIMARY KEY,entries TEXT);
        CREATE TABLE projection_entries(runtime_id TEXT,seq INTEGER,entry_id TEXT,json TEXT,PRIMARY KEY(runtime_id,seq));");
    if projection {
        let mut entries = vec![
            json!({"id":"s","type":"session"}),
            json!({"id":"a","type":"message","parentId":null,"message":{"role":"user","content":"ORIGINAL"}}),
            json!({"id":"b","type":"message","parentId":"a","message":{"role":"user","content":"ERASED-MARKER"}}),
            json!({"id":"h","type":"compaction","parentId":"b","summary":"ERASED-MARKER","firstKeptEntryId":"b","details":{"checkpoint":"cp","sourceFirst":"a","sourceLast":"b"}}),
            json!({"id":"e","type":"context_edit","parentId":"h","targetId":"h","replacement":{"content":"ERASED-MARKER"}}),
        ];
        if linked {
            entries[1] = json!({"id":"a","type":"custom_message","parentId":null,"customType":"nex.history",
                "content":json!({"ref":"message:x","role":"user","content":"ORIGINAL"}).to_string()});
        }
        for item in &mut entries {
            item["timestamp"] = json!("2025-01-01T00:00:00.000Z");
        }
        Connection::open(&runtime.0)
            .unwrap()
            .execute(
                "INSERT INTO projections VALUES('r',?)",
                [json!(entries).to_string()],
            )
            .unwrap();
    }
    let tables = [ROOTS, crate::mapping::conversations::TABLES, TABLES, GROUPS].concat();
    let files = [
        Snapshot {
            path: &main.0,
            tables: &tables,
        },
        Snapshot {
            path: &runtime.0,
            tables: PROJECTIONS,
        },
    ];
    db.phase("IMPORTING").await;
    let plan = Plan {
        wid: db.wid,
        version: "review",
        chunk_size: 32,
        secrets: None,
        seal: true,
    };
    plan.run(&db.import, &files, |_| true)
        .await
        .unwrap()
        .sessions
        .unwrap()
}

async fn clean(db: &Database) {
    let remains:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.session_event WHERE payload::text LIKE '%ERASED-MARKER%')
        OR EXISTS(SELECT FROM app.context_checkpoints) OR EXISTS(SELECT FROM app.conversation_handovers)
        OR EXISTS(SELECT FROM app.runtime_handover_proof)").fetch_one(&db.admin).await.unwrap();
    assert!(!remains);
}

#[tokio::test]
async fn recheck_empty_drained_group_cannot_replay_transcript() {
    isolated(|db| async move {
        let report = import(
            &db,
            "INSERT INTO group_conversations VALUES('g','b','c');
            INSERT INTO group_messages VALUES('g',101);",
            false,
        )
        .await;
        clean(&db).await;
        assert_eq!(report.events, 1);
        assert_eq!(
            (report.dropped_preparations, report.dropped_checkpoints),
            (1, 1)
        );
    })
    .await;
}

#[tokio::test]
async fn recheck_revoke_imported_notice_with_no_task() {
    isolated(|db|async move{
        let report=import(&db,"",true).await;
        assert_eq!(report.kept_preparations,1);
        assert_eq!((report.linked_notices,report.unmatched_notices),(1,1));
        let reference:String=sqlx::query_scalar("SELECT source_ref FROM app.session_event WHERE event_id='a'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(reference,"message:x");
        db.phase("RUST_ACTIVE").await;
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let f=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid()) ON CONFLICT DO NOTHING;
            UPDATE app.session_event SET source_ref='transcript:ancient' WHERE event_id='b';
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
                VALUES(app.current_wid(),'unrelated','b','fixture','open','personal');
            INSERT INTO app.session_event(wid,conversation_id,seq,event_id,schema_version,kind,payload,created_ms)
                VALUES(app.current_wid(),'unrelated',0,'other',1,'notice','{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"KEEP\"}]}',1)").await;
        let mut tx=store.write(&ctx,&f).await.unwrap();
        tx.revoke_chat("b",&["x".into()],true,&Local).await.unwrap();
        tx.commit().await.unwrap();
        clean(&db).await;
        let linked:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.session_event WHERE payload::text LIKE '%ORIGINAL%')").fetch_one(&db.admin).await.unwrap();
        assert!(linked);
        let intact:bool=sqlx::query_scalar("SELECT payload::text LIKE '%KEEP%' FROM app.session_event WHERE conversation_id='unrelated'")
            .fetch_one(&db.admin).await.unwrap();
        assert!(intact);
    }).await;
}

#[tokio::test]
async fn group_execution_and_dissolved_or_deleted_sessions_do_not_restore_private_bodies() {
    for setup in [
        "INSERT INTO group_conversations VALUES('gone','b','c')",
        "INSERT INTO group_task_origins VALUES('task','gone',1)",
        "UPDATE conversations SET status='deleted'",
        "UPDATE bots SET status='deleted'",
    ] {
        isolated(move |db| async move {
            let report = import(&db, setup, true).await;
            clean(&db).await;
            assert_eq!(report.removed_sessions, 1);
            assert_eq!(report.events, 1);
        })
        .await;
    }
}
#[tokio::test]
async fn private_external_and_uncertain_empty_projections_never_recover_derivatives() {
    for channel in ["private", "feishu", "wecom", "uncertain"] {
        isolated(move |db|async move{
            let setup=if channel=="uncertain" {
                "DELETE FROM agent_topic_inputs;DELETE FROM agent_messages;DELETE FROM agent_task_links;DELETE FROM agent_topics;".to_string()
            }else if channel=="private" {
                "UPDATE agent_messages SET deleted_at=12,content='ERASED-MARKER' WHERE id='x'".to_string()
            }else{
                format!("UPDATE agent_topics SET source_context='{{\"channel\":\"{channel}\",\"chatType\":\"group\"}}';
                  UPDATE agent_messages SET deleted_at=12,content='ERASED-MARKER' WHERE id='x';")
            };
            let report=import(&db,&setup,false).await;
            clean(&db).await;
            if channel=="uncertain" {
                assert_eq!((report.events,report.uncertain_sessions),(1,1));
                assert_eq!(report.group_placeholders,0);
            } else {
                assert_eq!((report.events,report.uncertain_sessions),(3,0));
            }
        }).await;
    }
}
#[tokio::test]
async fn deleted_group_messages_drop_saved_state_even_after_new_projection() {
    isolated(|db| async move {
        let report = import(
            &db,
            "INSERT INTO group_task_origins VALUES('task','g',1);
            INSERT INTO group_messages VALUES('g',100);",
            true,
        )
        .await;
        assert_eq!(
            (report.dropped_checkpoints, report.dropped_preparations),
            (1, 1)
        );
        assert_eq!(report.uncertain_sessions, 0);
        assert_eq!(
            (
                report.sessions_total,
                report.skipped_sessions,
                report.scrubbed_sessions
            ),
            (1, 0, 1)
        );
        assert_eq!(
            (
                report.group_withdrawal_rebuilds,
                report.dropped_derivatives,
                report.dropped_handovers
            ),
            (1, 1, 1)
        );
        assert_eq!(report.events, 1);
        clean(&db).await;
    })
    .await;
}

#[tokio::test]
async fn withdrawn_group_projection_is_discarded_for_direct_delegate_and_job_sessions() {
    for route in [
        "INSERT INTO group_conversations VALUES('g','b','c')",
        "INSERT INTO task_runs VALUES('run','parent','personal','fixture','source','b','runtime',1,'worker','model',1,'test','ended',NULL,NULL,100,200,1);
         INSERT INTO tool_calls VALUES('call','parent','run','personal','fixture','source','b','runtime','entry','provider',
             'delegate','1','connector','bot','{}','{}',lower(hex(zeroblob(32))),1,'succeeded',NULL,'{}',lower(hex(zeroblob(32))),NULL,130,1,0);
         INSERT INTO a2a_messages VALUES('a2a','call','parent','b','b','c','task','parent',1,'succeeded','{}','{}',1,2)",
        "INSERT INTO agent_jobs VALUES('parent','c')",
    ] {
        isolated(move |db| async move {
            let setup = format!("INSERT INTO group_messages VALUES('g',100);
                 INSERT INTO conversations VALUES('source','personal','fixture','b','src','open',NULL,1,100,1);
                 INSERT INTO tasks VALUES('parent','personal','fixture','source','b','sess','sess',
                    'parent','succeeded',3,4,500,300,1,'done',100,200,1);
                 INSERT INTO group_task_origins VALUES('parent','g',1);
                 {route};");
            let report = import(&db, &setup, true).await;
            clean(&db).await;
            assert_eq!((report.events, report.group_placeholders), (1, 1));
            assert_eq!((report.dropped_checkpoints,report.dropped_preparations), (1,1));
        }).await;
    }
}
#[tokio::test]
async fn ambiguous_notices_stay_unlinked_and_no_hit_invalidates_old_preparation() {
    isolated(|db|async move{
        let report=import(&db,"UPDATE agent_messages SET role='user',content='ORIGINAL' WHERE id='z'",true).await;
        assert_eq!((report.linked_notices,report.unmatched_notices),(0,2));
        db.phase("RUST_ACTIVE").await;
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let f=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid()) ON CONFLICT DO NOTHING;
            UPDATE app.session_event SET source_ref='message:z' WHERE event_id='a';
            UPDATE app.session_event SET source_ref='message:a' WHERE event_id='b'").await;
        let mut tx=store.write(&ctx,&f).await.unwrap();
        tx.revoke_chat("b",&["x".into()],true,&Local).await.unwrap();
        tx.commit().await.unwrap();
        let facts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.conversation_handovers),
            (SELECT count(*) FROM app.session_event WHERE kind='notice'),(SELECT privacy_epoch FROM app.session_checkpoint ORDER BY through DESC LIMIT 1)")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(facts,(0,2,1));
        let stale:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.session_event WHERE kind IN ('handover','summary','excerpt'))")
            .fetch_one(&db.admin).await.unwrap();
        assert!(!stale);
    }).await;
}

#[tokio::test]
async fn large_group_restart_is_bounded_and_replay_preserves_verified_cursor() {
    isolated(|db| async move {
        let main=Copy::create(include_str!("../../../../../../fixtures/D07/chat.sql"));
        let conn=Connection::open(&main.0).unwrap();
        conn.execute_batch(include_str!("../../../../../../fixtures/D08/legacy.sql")).unwrap();
        conn.execute_batch(r#"CREATE TABLE native_groups(id PRIMARY KEY,name,rules,version,archived,read_seq,updated_at,lead_bot_id,dispatch_consent);
            CREATE TABLE group_members(group_id,bot_id,position,manager,PRIMARY KEY(group_id,bot_id));
            CREATE TABLE group_roots(id PRIMARY KEY,used,stopped,session_id,fallback_used);
            CREATE TABLE group_messages(seq INTEGER PRIMARY KEY AUTOINCREMENT,id,group_id,root_id,sender_id,author,content,mentions,quote_id,route,note,snapshot,rule_version,defaults_version,source_task,created_at,return_pending,deleted_at);
            CREATE TABLE group_conversations(group_id,bot_id,conversation_id,through_seq,PRIMARY KEY(group_id,bot_id));
            INSERT INTO native_groups VALUES('g','name','{"history":8}',1,0,0,1,'b',NULL);
            INSERT INTO group_members VALUES('g','b',1,1);
            INSERT INTO group_roots VALUES('root',0,0,'s',0);
            INSERT INTO group_conversations VALUES('g','b','c',5000);
            WITH RECURSIVE nums(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM nums WHERE i<5000)
            INSERT INTO group_messages SELECT i,'m'||i,'g','root',NULL,'owner','item'||i,'[]',NULL,'quiet','',NULL,NULL,NULL,NULL,i,0,
                CASE WHEN i=4999 THEN 1 END FROM nums;"#).unwrap();
        drop(conn);
        // A discarded projection must not even be parsed.
        let runtime=Copy::create("CREATE TABLE projections(id TEXT PRIMARY KEY,entries TEXT);
           CREATE TABLE projection_entries(runtime_id TEXT,seq INTEGER,entry_id TEXT,json TEXT,PRIMARY KEY(runtime_id,seq));
           INSERT INTO projections VALUES('r','ERASED-MARKER');");
        let groups:Vec<_>=crate::mapping::groups::TABLES.iter().copied().filter(|m| matches!(m.source,
           "group_members"|"native_groups"|"group_messages"|"group_conversations"|"group_roots")).collect();
        let tables=[ROOTS,crate::mapping::conversations::TABLES,TABLES,&groups].concat();
        let files=[Snapshot{path:&main.0,tables:&tables},Snapshot{path:&runtime.0,tables:PROJECTIONS}];
        db.phase("IMPORTING").await;
        for seal in [false,true] {
            let plan=Plan{wid:db.wid,version:"group-restart",chunk_size:500,secrets:None,seal};
            let report=plan.run(&db.import,&files,|_|true).await.unwrap();
            assert_eq!(report.sessions.unwrap().events,1);
            clean(&db).await;
            let cursor:(i64,i64,i64)=sqlx::query_as("SELECT c.through_seq,r.through_seq,
               (SELECT count(*) FROM app.group_messages WHERE seq>r.through_seq AND deleted_at IS NULL)
               FROM app.group_conversations c JOIN app.chat_group_restart r USING(wid,group_id,conversation_id)")
              .fetch_one(&db.admin).await.unwrap();
            assert_eq!(cursor,(5000,4991,8));
        }
    }).await;
}

const MAIN: &str = "INSERT INTO assistant_conversations VALUES('b','c');
    UPDATE agent_messages SET conversation_id=NULL,task_id=NULL,source_key='forward:old' WHERE id='x';";

#[tokio::test]
async fn deleted_inbox_forward_invalidates_saved_state_before_import() {
    isolated(|db|async move {
        let setup=format!("{MAIN} UPDATE agent_messages SET deleted_at=98 WHERE id='x';");
        let report=import(&db,&setup,true).await;
        clean(&db).await;
        assert_eq!((report.dropped_preparations, report.dropped_checkpoints),(1,1));
        let hidden:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.session_event WHERE payload::text LIKE '%ORIGINAL%')")
            .fetch_one(&db.admin).await.unwrap();
        assert!(hidden);
    }).await;
}

#[tokio::test]
async fn live_inbox_forward_keeps_its_explicit_history_and_handover() {
    isolated(|db|async move {
        let report=import_projection(&db,MAIN,true,true).await;
        assert_eq!((report.unmatched_history, report.kept_preparations, report.kept_checkpoints),(0,1,1));
        let kept:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.session_event WHERE source_ref='message:x'
              AND payload::text LIKE '%ORIGINAL%') AND EXISTS(SELECT FROM app.session_event WHERE kind='handover')")
            .fetch_one(&db.admin).await.unwrap();
        assert!(kept);
    }).await;
}

#[tokio::test]
async fn withdrawing_unlinked_main_inbox_message_fences_legacy_handover_only_there() {
    isolated(|db|async move {
        let setup=format!("{MAIN} UPDATE agent_messages SET content='different',source_key='legacy:inbox' WHERE id='x';");
        let report=import(&db,&setup,true).await;
        assert_eq!((report.linked_notices,report.kept_preparations),(0,1));
        db.phase("RUST_ACTIVE").await;
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let f=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid()) ON CONFLICT DO NOTHING;
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
                VALUES(app.current_wid(),'other','b','fixture','open','personal');
            INSERT INTO app.session_event(wid,conversation_id,seq,event_id,schema_version,kind,payload,created_ms)
                VALUES(app.current_wid(),'other',0,'other',1,'notice','{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"KEEP\"}]}',1)").await;
        let mut tx=store.write(&ctx,&f).await.unwrap();
        tx.revoke_chat("b",&["x".into()],true,&Local).await.unwrap();
        tx.commit().await.unwrap();
        clean(&db).await;
        let fenced:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.session_checkpoint WHERE conversation_id='c' AND privacy_epoch>0)
            AND EXISTS(SELECT FROM app.session_event WHERE conversation_id='other' AND payload::text LIKE '%KEEP%')").fetch_one(&db.admin).await.unwrap();
        assert!(fenced);
    }).await;
}

#[tokio::test]
async fn imported_taskless_copies_are_linked_even_after_the_legacy_delete_job_finished() {
    isolated(|db| async move {
        import(&db,"UPDATE agent_messages SET source_key='feishu-report:import',deleted_at=90,task_id=NULL WHERE id='x';
            UPDATE agent_messages SET source_key='legacy:a',task_id=NULL,conversation_id=NULL WHERE id='z';
            UPDATE transcript SET source_key='feishu-report:import',stream_progress='PRIVATE-PROGRESS' WHERE id='z';",false).await;
        db.phase("RUST_ACTIVE").await;
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid()) ON CONFLICT DO NOTHING").await;
        let before=store.read(&ctx).await.unwrap().transcript("c").await.unwrap();
        assert_eq!(before["messages"].as_array().unwrap().len(),1);
        assert!(!before.to_string().contains("PRIVATE-PROGRESS"));
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.revoke_chat("b",&["z".into()],true,&Local).await.unwrap();
        tx.commit().await.unwrap();
        for phase in 0..2 {
            let value=store.read(&ctx).await.unwrap().transcript("c").await.unwrap();
            assert_eq!(value["messages"],json!([]));
            if phase==0 {
                let mut tx=store.write(&ctx,&fence).await.unwrap();
                assert!(tx.drain_erasure().await.unwrap());
                tx.commit().await.unwrap();
            }
        }
        let clean:bool=sqlx::query_scalar("SELECT bool_and(content='[已遗忘]' AND stream_progress IS NULL)
           AND NOT EXISTS(SELECT FROM app.chat_transcript_erase) FROM app.transcript").fetch_one(&db.admin).await.unwrap();
        assert!(clean);
    }).await;
}

#[tokio::test]
async fn import_partial_deletion_restarts_both_cursors_and_replays_the_same_pages() {
    isolated(|db| async move {
        let main = Copy::create(include_str!("../../../../../../fixtures/D07/chat.sql"));
        let conn = Connection::open(&main.0).unwrap();
        conn.execute_batch(include_str!("../../../../../../fixtures/D08/legacy.sql")).unwrap();
        conn.execute_batch(r#"UPDATE agent_messages SET deleted_at=10 WHERE id='z';
            INSERT INTO message_deletion_jobs VALUES('legacy','b',NULL,'["z"]',41,13,7,10,99,2,NULL),
                ('settled','b',NULL,'["x"]',2,3,4,1,5,6,9);"#).unwrap();
        drop(conn);
        let runtime = Copy::create("CREATE TABLE projections(id TEXT PRIMARY KEY,entries TEXT);
            CREATE TABLE projection_entries(runtime_id TEXT,seq INTEGER,entry_id TEXT,json TEXT,PRIMARY KEY(runtime_id,seq));");
        let tables = [ROOTS, crate::mapping::conversations::TABLES, TABLES].concat();
        let files = [Snapshot{path:&main.0,tables:&tables}, Snapshot{path:&runtime.0,tables:PROJECTIONS}];
        db.phase("IMPORTING").await;
        let mut plan = Plan {wid:db.wid,version:"split",chunk_size:1,secrets:None,seal:false};
        let first = plan.run(&db.import,&files,|_|true).await.unwrap();
        let jobs = first.sources.iter().find(|s|s.source=="message_deletion_jobs").unwrap();
        assert_eq!((jobs.source_rows,jobs.matched_unique_rows,jobs.additional_copies),(2,2,1));
        plan.seal=true;
        let again = plan.run(&db.import,&files,|_|true).await.unwrap();
        assert_eq!((again.batch,again.inserted),(first.batch,0));
        let valid:bool=sqlx::query_scalar("SELECT count(*)=3 AND count(*) FILTER(WHERE id IN ('legacy','memory:legacy')
             AND cursor=0 AND document_cursor=0 AND ledger_cursor=0 AND next_attempt=0 AND attempts=0 AND completed_at IS NULL)=2
             AND count(*) FILTER(WHERE id='settled' AND cursor=2 AND completed_at=9)=1 FROM app.message_deletion_jobs")
            .fetch_one(&db.admin).await.unwrap();
        assert!(valid);
        db.phase("RUST_ACTIVE").await;
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let f=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid()) ON CONFLICT DO NOTHING").await;
        let mut tx=store.write(&ctx,&f).await.unwrap();
        assert!(tx.drain_erasure().await.unwrap());
        assert!(!tx.drain_erasure().await.unwrap());
        tx.commit().await.unwrap();
        let pending:Vec<String>=sqlx::query_scalar("SELECT id FROM app.message_deletion_jobs WHERE completed_at IS NULL")
            .fetch_all(&db.admin).await.unwrap();
        assert_eq!(pending,["memory:legacy"]);
        let erased:bool=sqlx::query_scalar("SELECT content='[已遗忘]' FROM app.message WHERE id='z'").fetch_one(&db.admin).await.unwrap();
        assert!(erased);
    }).await;
}

#[tokio::test]
async fn group_deletion_cannot_scrub_personal_message_with_the_same_id() {
    isolated(|db| async move {
        let main = Copy::create(include_str!("../../../../../../fixtures/D07/chat.sql"));
        let conn = Connection::open(&main.0).unwrap();
        conn.execute_batch(include_str!("../../../../../../fixtures/D08/legacy.sql")).unwrap();
        conn.execute_batch(r#"CREATE TABLE group_messages(id TEXT PRIMARY KEY, group_id TEXT, deleted_at INTEGER);
            INSERT INTO group_messages VALUES('z','g',1);
            INSERT INTO message_deletion_jobs VALUES('old',NULL,'g','["z"]',0,0,0,5,0,0,NULL);"#).unwrap();
        drop(conn);
        let runtime = Copy::create("CREATE TABLE projections(id TEXT PRIMARY KEY,entries TEXT);
            CREATE TABLE projection_entries(runtime_id TEXT,seq INTEGER,entry_id TEXT,json TEXT,PRIMARY KEY(runtime_id,seq));");
        let tables = [ROOTS,crate::mapping::conversations::TABLES,TABLES,&[Mapping::omit("group_messages",Disposition::Rebuild)]].concat();
        let files = [Snapshot{path:&main.0,tables:&tables},Snapshot{path:&runtime.0,tables:PROJECTIONS}];
        db.phase("IMPORTING").await;
        let plan = Plan {wid:db.wid,version:"reject-group",chunk_size:1,secrets:None,seal:true};
        assert!(matches!(plan.run(&db.import,&files,|_|true).await,Err(crate::import::Error::Invalid)));
        let empty:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.chat_erase_batch)
            AND NOT EXISTS(SELECT FROM app.message_deletion_jobs)").fetch_one(&db.admin).await.unwrap();
        assert!(empty);
    }).await;
}
