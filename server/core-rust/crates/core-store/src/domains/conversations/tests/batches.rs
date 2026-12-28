use super::*;

#[tokio::test]
async fn forward_500_retains_sequence_and_provenance_over_batch_boundaries() {
    isolated(|db|async move{
        let (store,c,f)=setup(&db).await;
        let mut tx=store.write(&c,&f).await.unwrap();
        tx.lock_inbox("b").await.unwrap();
        tx.commit().await.unwrap();
        db.seed(&store,&c,&f,"INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms)
            SELECT app.current_wid(),'m'||i,'personal','b','fixture',i,'assistant','message',
            'body-'||i,'source:'||i,100 FROM generate_series(1,500) i;
            UPDATE app.inbox SET next_seq=501 WHERE bot_id='b'").await;
        let s=Selection {
            bot_id:Some("b".into()),target_bot_id:Some("b".into()),mode:"individual".into(),
            client_id:"many".into(),message_ids:(1..=500).rev().map(|i|format!("m{i}")).collect(),
            ..Default::default()
        };
        for _ in 0..2 {
            let mut tx=store.write(&c,&f).await.unwrap();
            tx.message_action("forward",s.clone(),&Local).await.unwrap();
            tx.commit().await.unwrap();
        }
        let counts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT next_seq FROM app.inbox WHERE bot_id='b'),
            count(*),count(*) FILTER (WHERE c.seq=o.seq+500 AND c.source_key='forward:many:'||(o.seq-1)
                AND right(c.content,length(o.content))=o.content)
            FROM app.chat_copies p JOIN app.message o ON o.id=p.original JOIN app.message c ON c.id=p.copy")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts,(1001,500,500));
    }).await;
}

async fn drain(store: &PgStore, c: &WorkspaceContext, f: &WriteFence) -> bool {
    let mut tx = store.write(c, f).await.unwrap();
    let moved = tx.drain_erasure().await.unwrap();
    tx.commit().await.unwrap();
    moved
}

#[tokio::test]
async fn frozen_handover_without_messages_is_erased_without_closing_the_conversation() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let mut tx = store.write(&c,&f).await.unwrap();
        let conv = tx.open_conversation("b","[已遗忘]").await.unwrap();
        tx.commit().await.unwrap();
        db.seed(&store,&c,&f,&format!("INSERT INTO app.conversation_handovers
            (wid,conversation_id,bot_id,first_entry,last_entry,started_at,ended_at,body,model,notes_snapshot_json,gathered_at,created_at)
            VALUES(app.current_wid(),'{conv}','b','a','b',1,2,'private handover','fixture','[]',2,2)")).await;
        let mut tx = store.write(&c,&f).await.unwrap();
        let convs=std::slice::from_ref(&conv);
        let job=tx.forget_chat("b",&[],convs,&[],&Local).await.unwrap().unwrap();
        assert_eq!(tx.forget_chat("b",&[],convs,&[],&Local).await.unwrap(),None);
        assert_eq!(tx.forget_chat("b",&[],&[],&[],&Local).await.unwrap(),None);
        tx.commit().await.unwrap();
        assert!(sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.message_deletion_jobs WHERE id=$1 AND completed_at IS NOT NULL)
            AND NOT EXISTS(SELECT FROM app.conversation_handovers WHERE conversation_id=$2)
            AND EXISTS(SELECT FROM app.conversations WHERE id=$2 AND status='open')")
            .bind(job).bind(conv).fetch_one(&db.admin).await.unwrap());
    }).await
}

#[tokio::test]
async fn frozen_bot_tasks_without_live_messages_keep_the_job_open_until_the_final_page() {
    isolated(|db| async move {
        let (store,c,f)=setup(&db).await;
        let mut tx=store.write(&c,&f).await.unwrap();
        let conv=tx.main_conversation("b").await.unwrap();
        tx.commit().await.unwrap();
        db.seed(&store,&c,&f,&format!("INSERT INTO app.tasks(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,status,objective,created_at,deadline_at,ended_at)
            SELECT app.current_wid(),'t'||i,'personal','fixture','b','{conv}','succeeded','frozen',i,i+2,i+1
            FROM generate_series(1,66) i;
            INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms,conversation_id,task_id,deleted_ms)
            VALUES(app.current_wid(),'deleted','personal','b','fixture',1,'user','message','frozen','deleted',1,'{conv}','t1',2);
            UPDATE app.inbox SET next_seq=2 WHERE bot_id='b'")).await;
        let mut tx=store.write(&c,&f).await.unwrap();
        let deleted=tx.forget_chat("b",&["t1".into()],&[],&["deleted".into()],&Local).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        assert!(sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.message_deletion_jobs WHERE id=$1 AND completed_at IS NOT NULL)
              AND NOT EXISTS(SELECT FROM app.message WHERE content='frozen')
              AND NOT EXISTS(SELECT FROM app.tasks WHERE id='t1' AND objective='frozen')")
              .bind(deleted).fetch_one(&db.admin).await.unwrap());
        let tasks:Vec<_>=(2..=66).map(|i|format!("t{i}")).collect();
        let mut tx=store.write(&c,&f).await.unwrap();
        let job=tx.forget_chat("b",&tasks,&[],&[],&Local).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let fresh=send(&store,&c,&f,submission("after-freeze","still visible",None)).await.unwrap();
        assert_eq!(fresh.conversation_id,conv);
        assert!(drain(&store,&c,&f).await);
        assert!(sqlx::query_scalar::<_,bool>("SELECT completed_at IS NULL FROM app.message_deletion_jobs WHERE id=$1")
             .bind(&job).fetch_one(&db.admin).await.unwrap());
        let mut tx=store.write(&c,&f).await.unwrap();
        let error=sqlx::query("UPDATE app.message_deletion_jobs SET completed_at=5 WHERE id=$1")
            .bind(&job).execute(tx.connection()).await.unwrap_err();
        assert_eq!(error.as_database_error().unwrap().code().as_deref(),Some("40001"));
        drop(tx);
        assert!(drain(&store,&c,&f).await);
        assert!(sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.message_deletion_jobs WHERE id=$1 AND completed_at IS NOT NULL)
              AND NOT EXISTS(SELECT FROM app.tasks WHERE objective='frozen')
              AND EXISTS(SELECT FROM app.chat_visible WHERE id=$2 AND content='still visible')")
             .bind(job).bind(fresh.message_id).fetch_one(&db.admin).await.unwrap());
    }).await
}

async fn assert_unreadable(store: &PgStore, c: &WorkspaceContext, conv: &str, copy: &str) {
    let mut r = store.read(c).await.unwrap();
    assert_eq!(
        r.search_chat("WITHDRAWN", None, &Local).await.unwrap()["results"],
        json!([])
    );
    assert_eq!(
        r.search_history("b", "WITHDRAWN", &Local).await.unwrap(),
        json!([])
    );
    assert_eq!(
        r.search_history("b", "entry:old", &Local).await.unwrap(),
        json!([])
    );
    assert!(r.transcript(conv).await.is_err());
    assert!(r.topic_tasks("b", conv).await.is_err());
    assert!(r.session_structure(conv, 1).await.is_err());
    assert!(
        r.export_messages(
            Selection {
                bot_id: Some("b".into()),
                message_ids: vec![copy.into()],
                ..Default::default()
            },
            &Local
        )
        .await
        .is_err()
    );
    let messages = r
        .chat_messages(
            History {
                bot: "b".into(),
                ..Default::default()
            },
            &Local,
        )
        .await
        .unwrap();
    assert!(!messages.to_string().contains("WITHDRAWN"));
}

#[tokio::test]
async fn topic_2000_hides_copies_before_purge_and_resumes_after_restart() {
    isolated(|db|async move{
        let (store,c,f)=setup(&db).await;
        let first=send(&store,&c,&f,submission("topic","WITHDRAWN",Some("new"))).await.unwrap();
        let conv=&first.conversation_id;
        send(&store,&c,&f,submission("waiting","WITHDRAWN",Some(conv))).await.unwrap();
        for start in (3..=2000).step_by(100) {
            let end=(start+99).min(2000);
            db.seed(&store,&c,&f,&format!("INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms,conversation_id)
                SELECT app.current_wid(),'m'||i,'personal','b','fixture',i,'assistant','message',
                'WITHDRAWN-'||i,'source:'||i,100,'{conv}' FROM generate_series({start},{end}) i;
                UPDATE app.inbox SET next_seq={} WHERE bot_id='b'",end+1)).await;
        }
        db.seed(&store,&c,&f,&format!(r#"
            INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms)
            SELECT wid,conversation_id,1,'old',event_id,1,'notice','{{"role":"user","content":[{{"type":"text","text":"WITHDRAWN"}}]}}',1
            FROM app.session_event WHERE seq=0 AND conversation_id='{conv}';
            UPDATE app.session_checkpoint SET branch_head='old',through=1 WHERE conversation_id='{conv}';
            UPDATE app.session_branch SET head_id='old' WHERE conversation_id='{conv}';
            INSERT INTO app.transcript(wid,id,conversation_id,role,content,source_key,created_at)
               VALUES(app.current_wid(),'legacy','{conv}','user','WITHDRAWN','legacy',1);
        "#)).await;
        let mut tx=store.write(&c,&f).await.unwrap();
        tx.message_action("forward",Selection{bot_id:Some("b".into()),target_bot_id:Some("b".into()),
            message_ids:vec!["m2000".into()],client_id:"copy".into(),mode:"individual".into(),..Default::default()},&Local).await.unwrap();
        tx.commit().await.unwrap();
        let copy:String=sqlx::query_scalar("SELECT copy FROM app.chat_copies").fetch_one(&db.admin).await.unwrap();
        let started=Instant::now();
        let mut tx=store.write(&c,&f).await.unwrap();
        tx.delete_topic("b",conv,&Local).await.unwrap();
        tx.commit().await.unwrap();
        eprintln!("D07 2000 topic + forward, commit {:?}",started.elapsed());
        assert!(started.elapsed()<std::time::Duration::from_secs(2));
        let state:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.message_deletion_jobs WHERE completed_at IS NULL)
            AND EXISTS(SELECT FROM app.tasks WHERE status='cancelling')
            AND NOT EXISTS(SELECT FROM app.agent_topic_inputs WHERE status='pending')
            AND (SELECT privacy_epoch>0 FROM app.sync_head)
            AND EXISTS(SELECT FROM app.message WHERE content LIKE 'WITHDRAWN%')").fetch_one(&db.admin).await.unwrap();
        assert!(state);
        assert_unreadable(&store,&c,conv,&copy).await;
        for _ in 0..16{assert!(drain(&store,&c,&f).await);}
        let left:i64=sqlx::query_scalar("SELECT count(*) FROM app.message WHERE content LIKE 'WITHDRAWN%'").fetch_one(&db.admin).await.unwrap();
        assert!((1..2000).contains(&left));
        assert_unreadable(&store,&c,conv,&copy).await;
        // Abandon the next page before commit. A new fence must see its work.
        let mut abandoned=store.write(&c,&f).await.unwrap();
        assert!(abandoned.drain_erasure().await.unwrap());
        drop(abandoned);
        db.phase("RUST_ACTIVE").await;
        let fresh=workspace(db.wid,1).0;
        let reopened=db.fresh_store().await;
        let new_f=fresh.claim(&reopened,&call()).await.unwrap();
        assert_unreadable(&reopened,&fresh,conv,&copy).await;
        let (page,(),asked)=tokio::join!(
            drain(&reopened,&fresh,&new_f),
            async{let mut tx=reopened.write(&fresh,&new_f).await.unwrap();
                tx.delete_topic("b",conv,&Local).await.unwrap();
                tx.commit().await.unwrap();},
            send(&reopened,&fresh,&new_f,submission("fresh","NEW QUESTION",None)));
        assert!(page);
        let asked=asked.unwrap();
        assert_ne!(asked.conversation_id,*conv);
        let mut steps=0;
        while drain(&reopened,&fresh,&new_f).await{steps+=1; assert!(steps<60);}
        assert_unreadable(&reopened,&fresh,conv,&copy).await;
        let done:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.message_deletion_jobs WHERE completed_at IS NULL)
            AND NOT EXISTS(SELECT FROM app.chat_erase_batch)
            AND NOT EXISTS(SELECT FROM app.session_event WHERE kind='redaction' AND jsonb_array_length(payload->'event_ids')>64)
            AND NOT EXISTS(SELECT FROM app.message WHERE content LIKE 'WITHDRAWN%')
            AND NOT EXISTS(SELECT FROM app.transcript WHERE content LIKE 'WITHDRAWN%')
            AND NOT EXISTS(SELECT FROM app.agent_topic_inputs WHERE content LIKE 'WITHDRAWN%')
            AND NOT EXISTS(SELECT FROM app.session_event WHERE payload::text LIKE '%WITHDRAWN%')
            AND EXISTS(SELECT FROM app.message WHERE content='NEW QUESTION')").fetch_one(&db.admin).await.unwrap();
        assert!(done);
    }).await;
}

#[tokio::test]
async fn single_deletion_with_large_copy_graph_and_concurrent_repeat() {
    isolated(|db|async move{
        let (store,c,f)=setup(&db).await;
        let sent=send(&store,&c,&f,submission("topic","WITHDRAWN",Some("new"))).await.unwrap();
        for start in (2..=1001).step_by(100){
            db.seed(&store,&c,&f,&format!("INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms)
                SELECT app.current_wid(),'m'||i,'personal','b','fixture',i,'user','message','WITHDRAWN','source:'||i,100
                FROM generate_series({start},{end}) i;
                UPDATE app.inbox SET next_seq={next} WHERE bot_id='b';
                INSERT INTO app.chat_copies(wid,original,copy)
                SELECT app.current_wid(),'{msg}','m'||i FROM generate_series({start},{end}) i",
                end=start+99,next=start+100,msg=sent.message_id)).await;
        }
        let delete=||async{
            let mut tx=store.write(&c,&f).await.unwrap();
            tx.revoke_chat("b",std::slice::from_ref(&sent.message_id),true,&Local).await.unwrap();
            tx.commit().await.unwrap()
        };
        delete().await;
        let mut r=store.read(&c).await.unwrap();
        assert_eq!(r.search_chat("WITHDRAWN",None,&Local).await.unwrap()["results"],json!([]));
        assert!(r.export_messages(Selection{bot_id:Some("b".into()),message_ids:vec!["m999".into()],..Default::default()},&Local).await.is_err());
        drop(r);
        let (moved,_,new)=tokio::join!(drain(&store,&c,&f),delete(),send(&store,&c,&f,submission("again","fresh",Some(&sent.conversation_id))));
        assert!(moved);
        new.unwrap();
        for _ in 0..20{if !drain(&store,&c,&f).await{break;}}
        let state:(i64,i64,i64)=sqlx::query_as("SELECT count(*) FILTER(WHERE content='WITHDRAWN'),count(*) FILTER(WHERE content='fresh'),
            (SELECT count(*) FROM app.message_deletion_jobs WHERE completed_at IS NOT NULL) FROM app.message")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(state,(0,1,1));
    }).await;
}

fn assert_indexed_events(plan: &Value) {
    if matches!(
        plan["Relation Name"].as_str(),
        Some("session_event" | "chat_provenance")
    ) && plan["Actual Loops"].as_f64().unwrap_or_default() > 0.0
    {
        assert_ne!(
            plan["Node Type"], "Seq Scan",
            "{} was scanned",
            plan["Relation Name"]
        );
        let read = (plan["Actual Rows"].as_f64().unwrap_or_default()
            + plan["Rows Removed by Filter"].as_f64().unwrap_or_default()
            + plan["Rows Removed by Index Recheck"]
                .as_f64()
                .unwrap_or_default())
            * plan["Actual Loops"].as_f64().unwrap_or_default();
        assert!(read < 50.0, "unbounded session lookup {read}");
    }
    if let Some(children) = plan["Plans"].as_array() {
        for child in children {
            assert_indexed_events(child);
        }
    }
}

#[tokio::test]
async fn ten_thousand_events_withdraw_one_using_indexes() {
    isolated(|db|async move{
        let (store,c,f)=setup(&db).await;
        let first=send(&store,&c,&f,submission("origin","SECRET",None)).await.unwrap();
        let conv=&first.conversation_id;
        let mid=&first.message_id;
        let task=first.task_id.as_ref().unwrap();
        // Include a full provenance table so the plan checks the task lookup,
        // not just the source reference. Only the first event belongs to task.
        db.seed(&store,&c,&f,&format!("INSERT INTO app.tasks(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,status,created_at,deadline_at,ended_at)
            VALUES(app.current_wid(),'retained','personal','fixture','b','{conv}','succeeded',100,102,101)")).await;
        for n in 0..100{
            if n%5==0 {store.renew(&c,&f).await.unwrap();}
            if n==10 || n==50 {
                sqlx::query("ANALYZE app.session_event").execute(&db.admin).await.unwrap();
            }
            let start=n*100+1;
            db.seed(&store,&c,&f,&format!(r#"
              SET CONSTRAINTS ALL IMMEDIATE;
              INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms,source_ref)
              SELECT app.current_wid(),'{conv}',i,'e'||i,
                 CASE WHEN i=1 THEN (SELECT event_id FROM app.session_event WHERE conversation_id='{conv}' AND seq=0)
                   ELSE 'e'||(i-1) END,1,'notice',
                 jsonb_build_object('role','user','content',jsonb_build_array(jsonb_build_object('type','text','text',CASE WHEN i=1 THEN 'SECRET' ELSE 'KEEP' END))),10,
                 CASE WHEN i=1 THEN 'message:{mid}' ELSE 'message:keep'||i END
              FROM generate_series({start},{end}) i;
              INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,model,pending_input_ids)
                SELECT app.current_wid(),'{conv}',i,'e'||i,'mock','{{}}' FROM generate_series({start},{end}) i;
              INSERT INTO app.chat_provenance(wid,conversation_id,event_id,task_id)
                SELECT app.current_wid(),'{conv}','e'||i,CASE WHEN i=1 THEN '{task}' ELSE 'retained' END
                FROM generate_series({start},{end}) i;
            "#,end=start+99)).await;
        }
        db.seed(&store,&c,&f,"UPDATE app.session_branch SET head_id='e10000'").await;
        for table in ["session_event","session_checkpoint","chat_unowned","chat_provenance"]{
            sqlx::query(&format!("ANALYZE app.{table}")).execute(&db.admin).await.unwrap();
        }
        let mut r=store.read(&c).await.unwrap();
        let plan:Value=sqlx::query_scalar(concat!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ",include_str!("../withdrawal_targets.sql")))
            .bind(std::slice::from_ref(conv)).bind(vec![mid.clone(),format!("message:{mid}")]).bind(vec![first.task_id.clone().unwrap()])
            .fetch_one(r.connection()).await.unwrap();
        let root=&plan[0]["Plan"];
        let mut indexes=vec![];
        collect_indexes(root,&mut indexes);
        eprintln!("D07 10000 target rows={} indexes={indexes:?} ms={} hits={}",root["Actual Rows"],plan[0]["Execution Time"],root["Shared Hit Blocks"]);
        assert_eq!(root["Actual Rows"],1);
        drop(r);
        store.renew(&c,&f).await.unwrap();
        let started=Instant::now();
        let mut tx=store.write(&c,&f).await.unwrap();
        tx.revoke_chat("b",std::slice::from_ref(mid),true,&Local).await.unwrap();
        tx.commit().await.unwrap();
        eprintln!("D07 10000 single deletion through commit {:?}",started.elapsed());
        assert!(started.elapsed()<std::time::Duration::from_secs(2));
        let state:(i64,i64,i64)=sqlx::query_as("SELECT count(*) FILTER(WHERE kind='notice'),count(*) FILTER(WHERE kind='redaction'),
            (SELECT count(*) FROM app.session_checkpoint WHERE privacy_epoch>0) FROM app.session_event")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(state,(9999,2,2));
        assert!(indexes.iter().any(|i|matches!(*i,"chat_source_ref"|"session_origin")));
        assert!(indexes.contains(&"chat_evidence"));
        assert_indexed_events(root);
    }).await;
}

#[tokio::test]
async fn many_unowned_events_are_hidden_while_another_turn_is_accepted() {
    isolated(|db|async move{
        let (store,c,f)=setup(&db).await;
        let first=send(&store,&c,&f,submission("origin","WITHDRAWN",None)).await.unwrap();
        let conv=&first.conversation_id;
        for n in 0..10{
            if n%4==0 {store.renew(&c,&f).await.unwrap();}
            let start=n*420+1;
            db.seed(&store,&c,&f,&format!(r#"
              INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms)
              SELECT app.current_wid(),'{conv}',i,'a'||i,
                CASE WHEN i=1 THEN (SELECT event_id FROM app.session_event WHERE conversation_id='{conv}' AND seq=0)
                     ELSE 'a'||(i-1) END,1,'assistant','{{"content":[{{"type":"text","text":"WITHDRAWN"}}]}}',10
                FROM generate_series({start},{end}) i;
            "#,end=start+419)).await;
        }
        db.seed(&store,&c,&f,"UPDATE app.session_branch SET head_id='a4200';
             UPDATE app.session_checkpoint SET through=4200,branch_head='a4200';
             UPDATE app.tasks SET status='succeeded',ended_at=created_at+1").await;
        let mut read=store.read(&c).await.unwrap();
        let plan:Value=sqlx::query_scalar(concat!("EXPLAIN (ANALYZE,BUFFERS,FORMAT JSON) ",include_str!("../withdrawal_targets.sql")))
            .bind(std::slice::from_ref(conv))
            .bind(vec![first.message_id.clone(),format!("message:{}",first.message_id)])
            .bind(vec![first.task_id.clone().unwrap()])
            .fetch_one(read.connection()).await.unwrap();
        let root=&plan[0]["Plan"];
        let blocks=root["Shared Hit Blocks"].as_u64().unwrap()+root["Shared Read Blocks"].as_u64().unwrap();
        eprintln!("D07 4200 unowned blocks={blocks} ms={}",plan[0]["Execution Time"]);
        assert_eq!(root["Actual Rows"],1);
        // A B-tree lookup per event fits comfortably. A repeated scan of
        // this conversation's parent index used over two million blocks.
        assert!(blocks<4200*12,"repeated scans for unowned events: {blocks}");
        drop(read);
        let start=Instant::now();
        let mut tx=store.write(&c,&f).await.unwrap();
        tx.revoke_chat("b",&[first.message_id],true,&Local).await.unwrap();
        tx.commit().await.unwrap();
        eprintln!("D07 unowned commit {:?}",start.elapsed());
        assert!(start.elapsed()<std::time::Duration::from_secs(2));
        let mut read=store.read(&c).await.unwrap();
        assert_eq!(read.search_history("b","entry:a4200",&Local).await.unwrap(),json!([]));
        drop(read);
        let new=send(&store,&c,&f,submission("fresh","new",None)).await.unwrap();
        assert_eq!(new.conversation_id,*conv);
        db.seed(&store,&c,&f,&format!(r#"INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms)
           SELECT wid,conversation_id,4202,'post',head_id,1,'assistant','{{"content":[{{"type":"text","text":"FRESH"}}]}}',20
           FROM app.session_branch WHERE conversation_id='{conv}'"#)).await;
        for _ in 0..75 {if !drain(&store,&c,&f).await{break;}}
        let state:(i64,i64,i64)=sqlx::query_as("SELECT count(*) FILTER(WHERE payload::text LIKE '%WITHDRAWN%'),
            count(*) FILTER(WHERE payload::text LIKE '%FRESH%'),(SELECT count(*) FROM app.chat_erase_batch) FROM app.session_event")
           .fetch_one(&db.admin).await.unwrap();
        assert_eq!(state,(0,1,0));
    }).await;
}

#[tokio::test]
async fn twenty_thousand_events_allow_single_deletion_topic_removal_and_forgetting_all_bot_messages()
 {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let first=send(&store,&c,&f,submission("one","WITHDRAWN-FIRST",Some("new"))).await.unwrap();
        let conv=&first.conversation_id;
        db.seed(&store,&c,&f,&format!("UPDATE app.tasks SET status='succeeded',ended_at=created_at+1;
            INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms,conversation_id)
            VALUES(app.current_wid(),'rest','personal','b','fixture',2,'assistant','message','WITHDRAWN','rest',5,'{conv}');
            INSERT INTO app.tasks(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,status,created_at,deadline_at,ended_at)
              VALUES(app.current_wid(),'history','personal','fixture','b','{conv}','succeeded',100,102,101);
            UPDATE app.message SET task_id='history' WHERE id='rest';
            UPDATE app.inbox SET next_seq=3 WHERE bot_id='b'")).await;
        // Load exactly 20k events per topic, including SessionStart. Keep
        // the second topic independent of the one-message withdrawal.
        let other=send(&store,&c,&f,submission("two","WITHDRAWN-TOPIC",Some("new"))).await.unwrap();
        for topic in [conv,&other.conversation_id] {
            for start in (1..20_000).step_by(100) {
                if start%500==1 {store.renew(&c,&f).await.unwrap();}
                if matches!(start, 1001|5001|10001) {
                    for table in ["session_event","chat_provenance","chat_unowned"] {
                        sqlx::query(&format!("ANALYZE app.{table}")).execute(&db.admin).await.unwrap();
                    }
                }
                db.seed(&store,&c,&f,&format!(r#"
                    SET CONSTRAINTS ALL IMMEDIATE;
                    INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms,source_ref)
                    SELECT app.current_wid(),'{topic}',i,'entry-'||i,CASE WHEN i=1 THEN
                    (SELECT event_id FROM app.session_event WHERE conversation_id='{topic}' AND seq=0) ELSE 'entry-'||(i-1) END,
                    1,'notice','{{"role":"user","content":[{{"type":"text","text":"WITHDRAWN"}}]}}',i,
                    CASE WHEN i=1 THEN 'message:{mid}' END
                    FROM generate_series({start},{end}) i;
                    INSERT INTO app.chat_provenance(wid,conversation_id,event_id,task_id)
                    SELECT app.current_wid(),'{topic}','entry-'||i,'history'
                    FROM generate_series({start},{end}) i WHERE i>1 AND '{topic}'='{conv}'"#,
                    mid=if topic==conv{&first.message_id}else{&other.message_id},end=(start+99).min(19999))).await;
            }
            db.seed(&store,&c,&f,&format!("UPDATE app.session_branch SET head_id='entry-19999' WHERE conversation_id='{topic}';
                UPDATE app.session_checkpoint SET through=19999,branch_head='entry-19999' WHERE conversation_id='{topic}'")).await;
        }
        sqlx::query("ANALYZE app.session_event").execute(&db.admin).await.unwrap();
        let mut peak=std::time::Duration::ZERO;
        for action in ["single","topic","forget"] {
            store.renew(&c,&f).await.unwrap();
            let before=Instant::now();
            let mut tx=store.write(&c,&f).await.unwrap();
            match action {
                "single"=>tx.revoke_chat("b",std::slice::from_ref(&first.message_id),true,&Local).await.unwrap(),
                "topic"=>tx.delete_topic("b",&other.conversation_id,&Local).await.unwrap(),
                _=>{
                    let all:Vec<String>=sqlx::query_scalar("SELECT id FROM app.chat_visible WHERE bot_id='b' AND content<>'[已遗忘]'")
                        .fetch_all(tx.connection()).await.unwrap();
                    assert!(all.contains(&"rest".to_owned()));
                    tx.revoke_chat("b",&all,false,&Local).await.unwrap()
                }
            };
            tx.commit().await.unwrap();
            let elapsed=before.elapsed();
            eprintln!("D07 20000 {action} commit {elapsed:?}");
            peak=peak.max(elapsed);
            if action=="single" {
                let keep:i64=sqlx::query_scalar("SELECT count(*) FROM app.session_event WHERE conversation_id=$1 AND kind='notice'")
                    .bind(conv).fetch_one(&db.admin).await.unwrap();
                assert_eq!(keep,19998);
            }
            if action=="topic" {
                let closed:bool=sqlx::query_scalar("SELECT status='deleted' FROM app.conversations WHERE id=$1")
                    .bind(&other.conversation_id).fetch_one(&db.admin).await.unwrap();
                assert!(closed);
            }
        }
        let hidden:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.chat_visible WHERE bot_id='b' AND content LIKE 'WITHDRAWN%')
            AND EXISTS(SELECT FROM app.session_event WHERE kind='redaction' AND jsonb_array_length(payload->'event_ids')=19998)
            AND EXISTS(SELECT FROM app.chat_erase_batch)").fetch_one(&db.admin).await.unwrap();
        assert!(hidden);
        let mut pages=0;
        loop {
            if pages%25==0 { store.renew(&c,&f).await.unwrap(); }
            let before=Instant::now();
            if !drain(&store,&c,&f).await { break }
            peak=peak.max(before.elapsed());
            pages+=1;
            assert!(pages<700);
        }
        let clear:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.session_event WHERE payload::text LIKE '%WITHDRAWN%')
            AND NOT EXISTS(SELECT FROM app.session_event WHERE kind='redaction' AND jsonb_array_length(payload->'event_ids')>64)
            AND EXISTS(SELECT FROM app.session_event WHERE kind='redaction' AND payload->'event_ids'='[]')
            AND NOT EXISTS(SELECT FROM app.message WHERE content LIKE 'WITHDRAWN%')
            AND NOT EXISTS(SELECT FROM app.message_deletion_jobs WHERE completed_at IS NULL)").fetch_one(&db.admin).await.unwrap();
        eprintln!("D07 20000 purge pages {pages} peak write {peak:?}");
        assert!(clear && peak<std::time::Duration::from_secs(2));
    }).await;
}

async fn assert_forgotten(store: &PgStore, c: &WorkspaceContext, topic: &str) {
    let mut r = store.read(c).await.unwrap();
    for data in [
        r.chat_messages(
            History {
                bot: "b".into(),
                ..Default::default()
            },
            &Local,
        )
        .await
        .unwrap(),
        r.search_chat("OLD-", None, &Local).await.unwrap(),
        r.search_history("b", "OLD-", &Local).await.unwrap(),
        r.transcript(topic).await.unwrap(),
        r.topic_tasks("b", topic).await.unwrap(),
    ] {
        assert!(!data.to_string().contains("OLD-"));
    }
    for key in [
        "entry:old-handover",
        "entry:old-summary",
        "entry:old-direct",
        "message:old-1",
    ] {
        assert_eq!(r.search_history("b", key, &Local).await.unwrap(), json!([]));
    }
    let export = r
        .export_messages(
            Selection {
                bot_id: Some("b".into()),
                message_ids: vec!["old-1".into()],
                ..Default::default()
            },
            &Local,
        )
        .await;
    assert!(!export.is_ok_and(|v| v.to_string().contains("OLD-")));
}

#[tokio::test]
async fn forgetting_ten_thousand_bot_messages_fences_once_then_scrubs_in_pages() {
    use std::time::Duration;
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let mut tx = store.write(&c, &f).await.unwrap();
        let main = tx.main_conversation("b").await.unwrap();
        let topic = tx.open_conversation("b", "Topic").await.unwrap();
        tx.commit().await.unwrap();
        db.seed(&store, &c, &f, &format!("
          INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
            VALUES(app.current_wid(),'{topic}','b','private','{{}}',1);
          UPDATE app.inbox SET next_seq=10001 WHERE bot_id='b';
          INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id,next_seq)
            VALUES(app.current_wid(),'foreign','another','personal',2);
          INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms)
            VALUES(app.current_wid(),'other','personal','foreign','another',1,'user','message','UNRELATED','other',1);
        ")).await;

        // 5,000 legacy inbox messages, plus 2,500 task-backed pairs in a topic.
        for start in (1..=10000).step_by(100) {
            if start % 500 == 1 { store.renew(&c, &f).await.unwrap(); }
            db.seed(&store,&c,&f,&format!("
              INSERT INTO app.tasks(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,status,objective,created_at,deadline_at,ended_at)
                SELECT app.current_wid(),'task-'||i,'personal','fixture','b','{topic}','succeeded','OLD',i,i+2,i+1
                FROM generate_series({start},{end}) i WHERE i>5000 AND i%2=1;
              INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms,conversation_id,task_id)
                SELECT app.current_wid(),'old-'||i,'personal','b','fixture',i,
                  CASE WHEN i%2=1 THEN 'user' ELSE 'assistant' END,'message','OLD-'||i,'src-'||i,i,
                  CASE WHEN i>5000 THEN '{topic}' END,
                  CASE WHEN i>5000 THEN 'task-'||(i-1+i%2) END
                FROM generate_series({start},{end}) i;",end=start+99)).await;
        }
        db.seed(&store,&c,&f,&format!(r#"
          INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms)
            SELECT wid,conversation_id,1,'old-handover',event_id,1,'handover',
             jsonb_build_object('history_through',0,'from',0,'through',0,'summary','OLD-HANDOVER','checkpoint','cp',
               'keep_from',event_id,'source_first_id',event_id,'source_last_id',event_id,'source_first_ms',0,'source_last_ms',0),1
             FROM app.session_event WHERE conversation_id='{main}' AND seq=0;
          INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms,source_ref) VALUES
            (app.current_wid(),'{main}',2,'old-summary','old-handover',1,'summary',
             '{{"from":0,"through":1,"content":[{{"type":"text","text":"OLD-SUMMARY"}}]}}',2,NULL),
            (app.current_wid(),'{main}',3,'old-direct','old-summary',1,'notice',
             '{{"role":"user","content":[{{"type":"text","text":"OLD-2"}}]}}',3,'message:old-2');
          UPDATE app.session_branch SET head_id='old-direct' WHERE conversation_id='{main}';
          UPDATE app.session_checkpoint SET through=3,branch_head='old-direct',summary_id='old-summary' WHERE conversation_id='{main}';
          INSERT INTO app.transcript(wid,id,conversation_id,role,content,source_key,task_id,created_at)
            VALUES(app.current_wid(),'tr-old','{topic}','assistant','OLD-TRANSCRIPT','message:old-5001','task-5001',1);
          INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,sender_session_id,
                    client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
            VALUES(app.current_wid(),'old-in','personal','fixture','b','{topic}','task-5001','s','old',1,'start',
                    '{{"text":"OLD-INPUT"}}',repeat('a',64),'accepted',1);
          INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,
               worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
            SELECT wid,'prior','task-5001','personal','fixture',conversation_id,'b',id,1,'w','m',1,'model','ended',1,2
            FROM app.runtime_sessions WHERE conversation_id='{topic}';
          INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,
            assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,
            canonical_envelope,argument_hash,status,created_at,result_json,result_hash)
            SELECT wid,'old-call','task-5001','prior','personal','fixture',conversation_id,'b',id,'a','p','device.info','1',
              'device','d','{{}}','{{}}',repeat('a',64),'succeeded',1,'"OLD-TOOL"',repeat('a',64)
            FROM app.runtime_sessions WHERE conversation_id='{topic}'"#)).await;
        for table in ["tasks","message"] {
            sqlx::query(&format!("ANALYZE app.{table}")).execute(&db.admin).await.unwrap();
        }
        store.renew(&c,&f).await.unwrap();
        let start = Instant::now();
        let mut tx = store.write(&c,&f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let all: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM app.chat_visible WHERE bot_id='b' AND content<>'[已遗忘]'"
        ).fetch_all(tx.connection()).await.unwrap();
        assert_eq!(all.len(), 10000);
        use super::super::fixture::REVOKED_TASKS;
        REVOKED_TASKS.scope(std::cell::Cell::new((0,0)),async {
            tx.revoke_chat("b",&all,false,&Local).await.unwrap();
            assert_eq!(REVOKED_TASKS.with(std::cell::Cell::get),(1,2500));
        }).await;
        tx.commit().await.unwrap();
        let foreground = start.elapsed();
        eprintln!("D07 10000 messages forget commit {foreground:?}");
        assert!(foreground < Duration::from_secs(2));
        let queue:(i64,i64,i64,i32)=sqlx::query_as(
            "SELECT count(*) FILTER(WHERE kind='message'),count(*) FILTER(WHERE kind='task'),
                    sum(cardinality(ids)) FILTER(WHERE kind='message'),max(cardinality(ids))
             FROM app.chat_erase_batch WHERE NOT hard"
        ).fetch_one(&db.admin).await.unwrap();
        assert_eq!(queue,(157,40,10000,64));
        let fenced: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS(SELECT FROM app.chat_visible WHERE bot_id='b' AND content LIKE 'OLD-%')
                AND (SELECT count(*) FROM app.message WHERE content LIKE 'OLD-%')=10000
                AND (SELECT count(*) FROM app.message_deletion_jobs WHERE completed_at IS NULL)=1
                AND (SELECT count(*) FROM app.memory_forgotten_tasks)=2500
                AND (SELECT count(DISTINCT conversation_id) FROM app.session_checkpoint WHERE conversation_id IN ($1,$2) AND privacy_epoch>0)=2
                AND EXISTS(SELECT FROM app.chat_erase_batch WHERE kind='event' AND cardinality(ids)=3)"
        ).bind(&main).bind(&topic).fetch_one(&db.admin).await.unwrap();
        assert!(fenced);
        assert_forgotten(&store,&c,&topic).await;

        let mut peak = Duration::ZERO;
        let pages=queue.0+queue.1+1;
        for page in 1..=pages {
            if page%20==1 {store.renew(&c,&f).await.unwrap();}
            let started = Instant::now();
            assert!(drain(&store,&c,&f).await);
            peak=peak.max(started.elapsed());
            if page==1 {
                let left:i64=sqlx::query_scalar("SELECT count(*) FROM app.message WHERE content LIKE 'OLD-%'")
                    .fetch_one(&db.admin).await.unwrap();
                assert_eq!(left,10000-64);
                let fresh=send(&store,&c,&f,submission("after","NEW",None)).await.unwrap();
                assert_eq!(fresh.conversation_id,main);
            }
        }
        eprintln!("D07 10000 messages pages={pages} peak cleanup {peak:?}");
        assert_forgotten(&store,&c,&topic).await;
        assert!(peak < Duration::from_secs(2));
        let complete:bool=sqlx::query_scalar(
            "SELECT NOT EXISTS(SELECT FROM app.chat_erase_batch)
             AND NOT EXISTS(SELECT FROM app.message_deletion_jobs WHERE completed_at IS NULL)
             AND (SELECT count(*) FROM app.message WHERE bot_id='b' AND content='[已遗忘]' AND deleted_ms IS NULL)=10000
             AND NOT EXISTS(SELECT FROM app.tasks WHERE objective='OLD')
             AND NOT EXISTS(SELECT FROM app.session_event WHERE payload::text LIKE '%OLD-%')
             AND NOT EXISTS(SELECT FROM app.transcript WHERE content LIKE 'OLD-%')
             AND NOT EXISTS(SELECT FROM app.conversation_inputs WHERE content_json LIKE '%OLD-%')
             AND NOT EXISTS(SELECT FROM app.tool_calls WHERE result_json LIKE '%OLD-%')
             AND EXISTS(SELECT FROM app.chat_visible WHERE bot_id='b' AND content='NEW')
             AND EXISTS(SELECT FROM app.chat_visible WHERE bot_id='foreign' AND content='UNRELATED')"
        ).fetch_one(&db.admin).await.unwrap();
        assert!(complete);
    }).await;
}

#[tokio::test]
async fn topic_deletion_retires_finance_history_in_the_same_commit() {
    isolated(|db| async move {
        let (store,c,f)=setup(&db).await;
        let sent=send(&store,&c,&f,submission("new","topic",Some("new"))).await.unwrap();
        let conv=&sent.conversation_id;
        db.seed(&store,&c,&f,&format!("INSERT INTO app.stock_history_aliases(wid,scope_id,session_id,bot_id,conversation_id)
            VALUES(app.current_wid(),'scope','legacy','b','{conv}');
            INSERT INTO app.stock_history_compactions(wid,conversation_id,entry_id,summary,covered_count,source_hash,created_at)
            VALUES(app.current_wid(),'{conv}','first','private',1,'digest',1)")).await;
        let state="SELECT c.status='deleted', a.deleted_at IS NOT NULL,
            NOT EXISTS(SELECT FROM app.stock_history_compactions WHERE conversation_id=c.id)
            FROM app.conversations c JOIN app.stock_history_aliases a ON c.id=a.conversation_id WHERE c.id=$1";
        let mut tx=store.write(&c,&f).await.unwrap();
        tx.delete_topic("b",conv,&Local).await.unwrap();
        let staged:(bool,bool,bool)=sqlx::query_as(state).bind(conv).fetch_one(tx.connection()).await.unwrap();
        assert_eq!(staged,(true,true,true));
        drop(tx);
        let mut tx=store.write(&c,&f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let restored:(bool,bool,bool)=sqlx::query_as(state).bind(conv).fetch_one(tx.connection()).await.unwrap();
        assert_eq!(restored,(false,false,false));
        tx.delete_topic("b",conv,&Local).await.unwrap();
        tx.delete_topic("b",conv,&Local).await.unwrap();
        tx.commit().await.unwrap();
        let final_state:(bool,bool,bool)=sqlx::query_as(state).bind(conv).fetch_one(&db.admin).await.unwrap();
        assert_eq!(final_state,(true,true,true));
    }).await;
}
