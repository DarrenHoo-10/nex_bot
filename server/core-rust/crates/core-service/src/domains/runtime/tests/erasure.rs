use super::*;
use contracts::jobs::Reader as _;
use core_wire::domains::conversations::{History, Selection};
use routines::Reader as _;

async fn hidden(d: &Driver, run: &Run, start: &StartRun, entries: &[&str]) {
    let bridge = bridge();
    let mut read = d.store.read(&d.ctx).await.unwrap();
    let mut spec = read.load_run(run, start.clone()).await.unwrap();
    spec.history.project().unwrap();
    assert!(!json!(spec.history.events).to_string().contains("PRIVATE"));
    let job = bridge.transcript(&mut read, "c").await.unwrap();
    let routine = bridge.detail(&mut read, "t").await.unwrap();
    assert!(
        bridge
            .visual(&mut read, "tr-visual")
            .await
            .unwrap()
            .is_none()
    );
    for data in [
        json!([job.tasks, job.messages, job.steps, job.streaming]),
        json!([
            routine.task,
            routine.messages,
            routine.steps,
            routine.streaming
        ]),
        read.transcript("c").await.unwrap(),
        read.chat_messages(
            History {
                bot: "b".into(),
                ..Default::default()
            },
            &Local,
        )
        .await
        .unwrap(),
        read.search_chat("PRIVATE", None, &Local).await.unwrap(),
        read.search_history("b", "PRIVATE", &Local).await.unwrap(),
        read.topics("b", false, None).await.unwrap(),
    ] {
        assert!(!data.to_string().contains("PRIVATE"));
    }
    for entry in entries {
        assert_eq!(
            read.search_history("b", &format!("entry:{entry}"), &Local)
                .await
                .unwrap(),
            json!([])
        );
    }
    for id in ["m1", "m2", "m3"] {
        assert_eq!(
            read.search_history("b", &format!("message:{id}"), &Local)
                .await
                .unwrap(),
            json!([])
        );
        let export = read
            .export_messages(
                Selection {
                    bot_id: Some("b".into()),
                    message_ids: vec![id.into()],
                    ..Default::default()
                },
                &Local,
            )
            .await;
        assert!(!export.is_ok_and(|v| v.to_string().contains("PRIVATE")));
    }
}

async fn erase(db: &Database, d: &Driver, delete: bool, entries: &[&str]) {
    let ids: Vec<String> =
        sqlx::query_scalar("SELECT id FROM app.message WHERE bot_id='b' ORDER BY seq")
            .fetch_all(&db.admin)
            .await
            .unwrap();
    let mut tx = d.tx().await;
    tx.revoke_chat("b", &ids, delete, &Local).await.unwrap();
    tx.commit().await.unwrap();
    let waiting: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM app.chat_erase_batch)
        AND EXISTS(SELECT FROM app.message WHERE content LIKE '%PRIVATE%')",
    )
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert!(waiting);
    let mut tx = d.tx().await;
    tx.accept_chat("c", "new turn", "fresh", "s", None, &Local)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let (run, start) = d.claim(false).await;
    hidden(d, &run, &start, entries).await;
    for page in 0..ids.len().div_ceil(64) + 8 {
        if page % 20 == 0 {
            d.store.renew(&d.ctx, &d.fence).await.unwrap();
        }
        let mut tx = d.tx().await;
        let moved = tx.drain_erasure().await.unwrap();
        tx.commit().await.unwrap();
        if !moved {
            break;
        }
    }
    hidden(d, &run, &start, entries).await;
    let cleared:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.chat_erase_batch)
        AND NOT EXISTS(SELECT FROM app.chat_transcript_erase)
        AND NOT EXISTS(SELECT FROM app.message_deletion_jobs WHERE completed_at IS NULL)
        AND NOT EXISTS(SELECT FROM app.transcript WHERE content LIKE '%PRIVATE%' OR stream_progress LIKE '%PRIVATE%')
        AND NOT EXISTS(SELECT FROM app.session_event WHERE payload::text LIKE '%PRIVATE%')")
        .fetch_one(&db.admin).await.unwrap();
    assert!(cleared);
}

const MESSAGES:&str="
    UPDATE app.tasks SET status='succeeded',ended_at=101 WHERE id='t';
    INSERT INTO app.assistant_conversations VALUES(app.current_wid(),'b','c');
    INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms,conversation_id)
    SELECT app.current_wid(),'m'||i,'personal','b','fixture',i,'assistant','message','PRIVATE-'||i,
       CASE i WHEN 1 THEN 'feishu-report:old' WHEN 2 THEN 'legacy:tr-legacy' WHEN 3 THEN 'visual:private' ELSE 'old:'||i END,
       100,CASE WHEN i<>2 THEN 'c' END FROM generate_series(1,65) i;
    UPDATE app.inbox SET next_seq=66";

#[tokio::test]
async fn taskless_publication_is_hidden_from_transcript_jobs_and_visuals_before_and_after_scrub() {
    for delete in [true, false] {
        isolated(move |db| async move {
            let d=driver(&db).await;
            db.seed(&d.store,&d.ctx,&d.fence,MESSAGES).await;
            db.seed(&d.store,&d.ctx,&d.fence,r#"INSERT INTO app.transcript(wid,id,conversation_id,role,content,source_key,created_at,stream_progress) VALUES
             (app.current_wid(),'tr-report','c','assistant','PRIVATE-1','feishu-report:old',1,'PRIVATE-PROGRESS'),
             (app.current_wid(),'tr-legacy','c','assistant','PRIVATE-2','old-format',2,NULL),
             (app.current_wid(),'tr-visual','c','assistant','{"text":"PRIVATE-3"}','visual:private',3,NULL),
             (app.current_wid(),'tr-via-id','c','assistant','PRIVATE-4','message:m4',4,NULL),
             (app.current_wid(),'tr-keep','c','assistant','KEEP','unrelated',5,NULL)"#).await;
            let mut read=d.store.read(&d.ctx).await.unwrap();
            assert!(read.transcript("c").await.unwrap().to_string().contains("PRIVATE-1"));
            assert!(bridge().visual(&mut read,"tr-visual").await.unwrap().is_some());
            drop(read);
            erase(&db,&d,delete,&[]).await;
            assert!(d.store.read(&d.ctx).await.unwrap().transcript("c").await.unwrap().to_string().contains("KEEP"));
        }).await;
    }
}

#[tokio::test]
async fn direct_forget_and_late_publication_share_the_same_transcript_fence() {
    isolated(|db| async move {
        let d = driver(&db).await;
        db.seed(&d.store, &d.ctx, &d.fence, MESSAGES).await;
        db.seed(
            &d.store,
            &d.ctx,
            &d.fence,
            "
            INSERT INTO app.transcript(wid,id,conversation_id,role,content,source_key,created_at)
              VALUES(app.current_wid(),'existing','c','assistant','PRIVATE','feishu-report:old',1),
                    (app.current_wid(),'existing-null','c','assistant','PRIVATE','visual:private',1);
            UPDATE app.message SET task_id='t' WHERE id='m1';
            UPDATE app.message SET content='[已遗忘]' WHERE id IN ('m1','m2','m3','m4');
            INSERT INTO app.transcript(wid,id,conversation_id,role,content,source_key,created_at,task_id)
              VALUES(app.current_wid(),'tr-legacy','c','assistant','PRIVATE','late',2,'t'),
                    (app.current_wid(),'late-null','c','assistant','PRIVATE','message:m4',3,NULL);",
        )
        .await;
        for pending in [true, false] {
            let mut read = d.store.read(&d.ctx).await.unwrap();
            assert_eq!(read.transcript("c").await.unwrap()["messages"], json!([]));
            assert!(
                bridge()
                    .transcript(&mut read, "c")
                    .await
                    .unwrap()
                    .messages
                    .is_empty()
            );
            drop(read);
            let left: i64 =
                sqlx::query_scalar("SELECT count(*) FROM app.transcript WHERE content='PRIVATE'")
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
            assert_eq!(left, if pending { 4 } else { 0 });
            if pending {
                let mut tx = d.tx().await;
                assert!(tx.drain_erasure().await.unwrap());
                tx.commit().await.unwrap();
            }
        }
    })
    .await;
}

#[tokio::test]
async fn compacted_out_message_removes_descendant_summaries_without_an_exact_match() {
    isolated(|db|async move {
        let d=driver(&db).await;
        db.seed(&d.store,&d.ctx,&d.fence,MESSAGES).await;
        db.seed(&d.store,&d.ctx,&d.fence,r#"
          INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms) VALUES
            (app.current_wid(),'c',1,'sum','root',1,'summary','{"from":0,"through":0,"content":[{"type":"text","text":"PRIVATE-1"}]}',1),
            (app.current_wid(),'c',2,'handover','sum',1,'handover','{"history_through":1,"from":0,"through":1,"summary":"PRIVATE-2",
               "source_first_id":"root","source_first_ms":0,"source_last_id":"sum","source_last_ms":1,
               "checkpoint":"cp","keep_from":"sum"}',2),
            (app.current_wid(),'c',3,'last','handover',1,'summary','{"history_through":2,"from":0,"through":2,"content":[{"type":"text","text":"PRIVATE-3"}]}',3);
          UPDATE app.session_checkpoint SET through=3,branch_head='last',summary_id='last';
          UPDATE app.session_branch SET head_id='last';"#).await;
        erase(&db,&d,true,&["sum","handover","last"]).await;
    }).await;
}

#[tokio::test]
async fn no_event_hit_preserves_an_unrelated_excerpt() {
    isolated(|db|async move {
        let d=driver(&db).await;
        db.seed(&d.store,&d.ctx,&d.fence,MESSAGES).await;
        db.seed(&d.store,&d.ctx,&d.fence,r#"
          INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms,source_ref) VALUES
            (app.current_wid(),'c',1,'legacy','root',1,'summary','{"from":0,"through":0,"content":[{"type":"text","text":"PRIVATE-SUM"}]}',1,NULL),
            (app.current_wid(),'c',2,'quoted','legacy',1,'excerpt','{"target_id":"legacy","content":[{"type":"text","text":"PRIVATE-CLIP"}]}',2,NULL),
            (app.current_wid(),'c',3,'kept','quoted',1,'notice','{"role":"user","content":[{"type":"text","text":"kept"}]}',3,'message:another'),
            (app.current_wid(),'c',4,'clip','kept',1,'excerpt','{"target_id":"kept","content":[{"type":"text","text":"KEEP-CLIP"}]}',4,NULL);
          UPDATE app.session_checkpoint SET through=4,branch_head='clip';
          UPDATE app.session_branch SET head_id='clip';"#).await;
        erase(&db,&d,true,&["legacy","quoted"]).await;
        let value=d.store.read(&d.ctx).await.unwrap().search_history("b","entry:clip",&Local).await.unwrap();
        assert!(value.to_string().contains("KEEP-CLIP"));
    }).await;
}

// Only the second message has a matching event. The unbounded imported
// text precedes it, so using the first direct hit as a floor leaks h1.
// Enough dependent summaries keep physical erasure pending at COMMIT.
async fn mixed_legacy_removal(db: Database, delete: bool) {
    let d = driver(&db).await;
    db.seed(
        &d.store,
        &d.ctx,
        &d.fence,
        &MESSAGES.replace("generate_series(1,65)", "generate_series(1,2)"),
    )
    .await;
    db.seed(&d.store,&d.ctx,&d.fence,r#"
        UPDATE app.message SET conversation_id=CASE WHEN id='m2' THEN 'c' END;
        INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms)
          VALUES(app.current_wid(),'c',1,'h1','root',1,'handover',
           '{"history_through":0,"from":0,"through":0,"summary":"PRIVATE-LEGACY","source_first_id":"root","source_first_ms":0,
             "source_last_id":"root","source_last_ms":0,"checkpoint":"cp","keep_from":"root"}',1);
        INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms,source_ref)
          SELECT app.current_wid(),'c',n,'e'||n,CASE WHEN n=2 THEN 'h1' ELSE 'e'||(n-1) END,1,
            CASE WHEN n=10 THEN 'notice' ELSE 'summary' END,
            CASE WHEN n=10 THEN '{"role":"user","content":[{"type":"text","text":"PRIVATE-2"}]}'::jsonb
             ELSE jsonb_build_object('from',0,'through',n-1,'history_through',CASE WHEN n=2 THEN 0 ELSE n-1 END,
               'content','[{"type":"text","text":"PRIVATE-SUMMARY"}]'::jsonb) END,n,
            CASE WHEN n=10 THEN 'message:m2' END FROM generate_series(2,66) n;
        UPDATE app.session_checkpoint SET through=66,branch_head='e66',summary_id='e66';
        UPDATE app.session_branch SET head_id='e66';"#).await;
    if !delete {
        // Exercise load_run on both sides of an actual 10k-message purge.
        for first in (3..=10000).step_by(100) {
            if first % 500 == 3 {
                d.store.renew(&d.ctx, &d.fence).await.unwrap();
            }
            db.seed(&d.store,&d.ctx,&d.fence,&format!(
                "INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms)
                 SELECT app.current_wid(),'m'||n,'personal','b','fixture',n,'assistant','message','PRIVATE-'||n,'forward:'||n,n
                 FROM generate_series({first},{}) n", (first+99).min(10000))).await;
        }
        db.seed(
            &d.store,
            &d.ctx,
            &d.fence,
            "UPDATE app.inbox SET next_seq=10001 WHERE bot_id='b'",
        )
        .await;
        d.store.renew(&d.ctx, &d.fence).await.unwrap();
    }
    erase(&db, &d, delete, &["h1", "e2", "e9", "e10", "e66"]).await;
    let erased:i64=sqlx::query_scalar("SELECT count(*) FROM app.session_event WHERE conversation_id='c' AND seq BETWEEN 1 AND 66 AND kind='redaction'")
        .fetch_one(&db.admin).await.unwrap();
    assert_eq!(erased, 66);
    let compacted: bool = sqlx::query_scalar(
        "SELECT kind='redaction' AND payload->'event_ids'='[]' AND metadata->'event_ids'='[]'
         FROM app.session_event WHERE conversation_id='c' AND seq=67",
    )
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert!(compacted);
}

#[tokio::test]
async fn mixed_delete_scrubs_legacy_handover_before_first_direct_hit() {
    isolated(|db| mixed_legacy_removal(db, true)).await;
}

#[tokio::test]
async fn mixed_bot_forget_scrubs_legacy_handover_before_first_direct_hit() {
    isolated(|db| mixed_legacy_removal(db, false)).await;
}

#[tokio::test]
async fn job_transcript_and_visual_are_hidden_across_delegation_from_a_dissolved_group() {
    isolated(|db|async move {
        let d=driver(&db).await;
        db.seed(&d.store,&d.ctx,&d.fence,r#"
          INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES
            (app.current_wid(),'group','b','fixture','open'),(app.current_wid(),'delegate','b','fixture','open');
          INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at) VALUES
            (app.current_wid(),'origin','b','fixture','group','succeeded',1,3,2),
            (app.current_wid(),'child','b','fixture','delegate','succeeded',1,3,2);
          INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,
              run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
            VALUES(app.current_wid(),'origin-run','origin','personal','fixture','group','b','origin-session',1,'worker','model',1,'model','ended',1,2);
          INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,
              assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,
              argument_hash,status,result_json,result_hash,created_at)
            VALUES(app.current_wid(),'call','origin','origin-run','personal','fixture','group','b','origin-session','entry','provider',
              'agent.delegate','1','connector','b','{}','{}',repeat('a',64),'succeeded','{}',repeat('b',64),1);
          INSERT INTO app.a2a_messages VALUES(app.current_wid(),'a','call','origin','b','b','delegate','child','origin',1,'succeeded','{}',NULL,1,2);
          INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,origin_task_id,title,brief_json,source_key,created_at)
            VALUES(app.current_wid(),'job','b','c','child','job','{}','job',1);
          INSERT INTO app.transcript(wid,id,conversation_id,role,content,source_key,created_at)
            VALUES(app.current_wid(),'visual','c','assistant','{"text":"PRIVATE"}','visual:1',1);
          INSERT INTO app.group_roots VALUES(app.current_wid(),'gr',0,0,'s',0);
          INSERT INTO app.group_task_origins VALUES(app.current_wid(),'origin','gr','gone',0);"#).await;
        let port=bridge();
        let mut read=d.store.read(&d.ctx).await.unwrap();
        assert!(port.visual(&mut read,"visual").await.unwrap().is_some());
        assert!(!port.transcript(&mut read,"c").await.unwrap().messages.is_empty());
        drop(read);
        db.seed(&d.store,&d.ctx,&d.fence,"UPDATE app.group_task_origins SET execution=1").await;
        let mut read=d.store.read(&d.ctx).await.unwrap();
        for id in ["group","delegate","c"] {
            assert!(matches!(port.transcript(&mut read,id).await,Err(CoreError::NotFound)));
        }
        assert!(port.visual(&mut read,"visual").await.unwrap().is_none());
    }).await;
}
