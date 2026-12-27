use super::*;

fn assert_bounded(node: &Value) {
    if node["Relation Name"] == "conversations" && node["Node Type"] == "Seq Scan" {
        let inspected = node["Actual Rows"].as_f64().unwrap_or_default()
            + node["Rows Removed by Filter"].as_f64().unwrap_or_default();
        assert!(inspected < 100., "scanned {inspected} conversations");
    }
    if matches!(
        node["Relation Name"].as_str(),
        Some(
            "conversation_note_item_history"
                | "conversation_note_items"
                | "group_task_origins"
                | "group_deliveries"
                | "context_checkpoints"
                | "chat_provenance"
                | "session_event"
        )
    ) && node["Actual Loops"].as_f64().unwrap_or_default() > 0.
    {
        assert_ne!(node["Node Type"], "Seq Scan", "{}", node["Relation Name"]);
        assert!(node["Actual Rows"].as_f64().unwrap_or_default() < 100.);
    }
    if let Some(children) = node["Plans"].as_array() {
        for child in children {
            assert_bounded(child);
        }
    }
}

#[tokio::test]
async fn entry_scope_and_checkpoint_purge_use_indexed_probes() {
    isolated(|db|async move {
        let (store,c,f)=setup(&db).await;
        let first=send(&store,&c,&f,submission("source","kept",None)).await.unwrap();
        let conv=&first.conversation_id;
        db.seed(&store,&c,&f,&format!(r#"
            INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms,source_ref)
            SELECT wid,conversation_id,1,'probe',event_id,1,'notice','{{"role":"user","content":[{{"type":"text","text":"kept"}}]}}',1,'message:probe'
              FROM app.session_event WHERE conversation_id='{conv}' AND seq=0;
            INSERT INTO app.native_groups VALUES(app.current_wid(),'g','name','{{}}',1,0,0,1,'b',NULL);
            INSERT INTO app.group_roots VALUES(app.current_wid(),'root',0,0,'s',0);
            INSERT INTO app.group_messages VALUES(app.current_wid(),NULL,'m','g','root',NULL,'owner','text','[]',NULL,'quiet','',NULL,NULL,NULL,NULL,1,0,NULL);
        "#)).await;
        for start in (1..=10000).step_by(250) {
            if start%1000==1 {store.renew(&c,&f).await.unwrap();}
            db.seed(&store,&c,&f,&format!("
                INSERT INTO app.group_task_origins SELECT app.current_wid(),'old'||i,'root','g',1 FROM generate_series({start},{end}) i;
                INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,external_unread,attempt)
                  SELECT app.current_wid(),'d'||i,'g','root','m','b','op'||i,'done','','old'||i,0,1 FROM generate_series({start},{end}) i;
                INSERT INTO app.context_checkpoints SELECT app.current_wid(),'k'||i,'b','old'||i,
                   CASE WHEN i=1 THEN '{conv}' ELSE 'other'||i END,'summary','a','b',10,10 FROM generate_series({start},{end}) i;",
                   end=start+249)).await;
        }
        for table in ["group_task_origins","group_deliveries","context_checkpoints"] {
            sqlx::query(&format!("ANALYZE app.{table}")).execute(&db.admin).await.unwrap();
        }
        store.renew(&c,&f).await.unwrap();
        let mut tx=store.write(&c,&f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let entry:Value=sqlx::query_scalar(concat!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ",include_str!("../history_entry.sql")))
            .bind("probe").bind("b").fetch_one(tx.connection()).await.unwrap();
        let erase:Value=sqlx::query_scalar("EXPLAIN (ANALYZE,BUFFERS,FORMAT JSON) DELETE FROM app.context_checkpoints WHERE conversation_id=ANY($1)")
            .bind(std::slice::from_ref(conv)).fetch_one(tx.connection()).await.unwrap();
        assert_eq!(entry[0]["Plan"]["Actual Rows"],1);
        for (name,plan) in [("entry",entry),("checkpoint",erase)] {
            let root=&plan[0]["Plan"];
            let mut indexes=vec![];
            collect_indexes(root,&mut indexes);
            eprintln!("D07 10000 {name} indexes={indexes:?} ms={}",plan[0]["Execution Time"]);
            assert_bounded(root);
        }
    }).await;
}

fn recursive_rows(node: &Value) -> u64 {
    let rows = if node["Node Type"] == "Recursive Union" {
        node["Actual Rows"].as_u64().unwrap()
    } else {
        0
    };
    rows + node["Plans"]
        .as_array()
        .map(|children| children.iter().map(recursive_rows).sum::<u64>())
        .unwrap_or_default()
}

#[tokio::test]
async fn branched_history_visits_shared_trunk_once_and_spares_the_sibling() {
    isolated(|db|async move{
        let (store,c,f)=setup(&db).await;
        let first=send(&store,&c,&f,submission("source","source",None)).await.unwrap();
        let conv=&first.conversation_id;
        for start in (1..=10000).step_by(100) {
            if start%500==1{store.renew(&c,&f).await.unwrap();}
            if matches!(start,1001|5001){sqlx::query("ANALYZE app.session_event").execute(&db.admin).await.unwrap();}
            db.seed(&store,&c,&f,&format!(r#"SET CONSTRAINTS ALL IMMEDIATE;
                INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,source_ref,created_ms)
                SELECT app.current_wid(),'{conv}',n,'n'||n,CASE WHEN n=1 THEN
                 (SELECT event_id FROM app.session_event WHERE conversation_id='{conv}' AND seq=0)
                  WHEN n=9999 THEN 'n1' WHEN n=10000 THEN 'n9998' ELSE 'n'||(n-1) END,1,
                 CASE WHEN n=1 THEN 'branch' WHEN n%100=0 OR n=9999 THEN 'summary' ELSE 'notice' END,
                 CASE WHEN n=1 THEN '{{"branch_id":"other","from_event_id":"root"}}'::jsonb
                      WHEN n%100=0 OR n=9999 THEN jsonb_build_object('from',0,'through',n-1,'history_through',n-1,'content','[]'::jsonb)
                      ELSE '{{"role":"user","content":[{{"type":"text","text":"body"}}]}}'::jsonb END,
                 'message:'||n,n FROM generate_series({start},{end}) n"#,end=start+99)).await;
        }
        sqlx::query("ANALYZE app.session_event").execute(&db.admin).await.unwrap();
        let mut r=store.read(&c).await.unwrap();
        let ids=std::slice::from_ref(conv);
        let refs=["message:2"];
        let tasks:Vec<String>=vec![];
        let plan:Value=sqlx::query_scalar(concat!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ",include_str!("../withdrawal_targets.sql")))
            .bind(ids).bind(&refs[..]).bind(&tasks).fetch_one(r.connection()).await.unwrap();
        let visits=recursive_rows(&plan[0]["Plan"]);
        eprintln!("D07 10000 branched 100 summaries visits={visits} ms={}",plan[0]["Execution Time"]);
        assert!((9998..=10000).contains(&visits));
        let (_,hit):(String,Vec<String>)=sqlx::query_as(include_str!("../withdrawal_targets.sql"))
            .bind(ids).bind(&refs[..]).bind(&tasks).fetch_one(r.connection()).await.unwrap();
        assert_eq!(hit.len(),101);
        assert_eq!(hit.first().unwrap(),"n2");
        assert_eq!(hit.last().unwrap(),"n10000");
        assert!(!hit.iter().any(|id|id=="n9999"));
    }).await;
}

#[tokio::test]
async fn note_history_and_deleted_conversations_avoid_full_scans() {
    isolated(|db|async move{
        let (store,c,f)=setup(&db).await;
        let sent=send(&store,&c,&f,submission("source","source",None)).await.unwrap();
        let conv=sent.conversation_id;
        for start in (1..=10000).step_by(100) {
            if start%500==1 {store.renew(&c,&f).await.unwrap();}
            db.seed(&store,&c,&f,&format!("
             INSERT INTO app.conversations(wid,id,workspace_id,bot_id,owner_user_id,status)
                SELECT app.current_wid(),'conv'||i,'personal','b','fixture',CASE WHEN i=1 THEN 'deleted' ELSE 'open' END
                   FROM generate_series({start},{end}) i;
             INSERT INTO app.conversation_note_items(wid,conversation_id,id,seq,bot_id,kind,text,task_id,created_at,updated_at)
                SELECT app.current_wid(),'{conv}','n'||i,i,'b','rule','test','task'||i,1,1 FROM generate_series({start},{end}) i;
             INSERT INTO app.conversation_note_item_history(wid,id,conversation_id,item_id,bot_id,kind,text,task_id,edited_by_task_id,created_at,archived_at)
                SELECT app.current_wid(),'h'||i,'{conv}','n'||i,'b','rule','test','old'||i,'edit'||i,1,1 FROM generate_series({start},{end}) i",
              end=start+99)).await;
        }
        for table in ["conversations","conversation_note_items","conversation_note_item_history"] {
            sqlx::query(&format!("ANALYZE app.{table}")).execute(&db.admin).await.unwrap();
        }
        store.renew(&c,&f).await.unwrap();
        let mut tx=store.write(&c,&f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let notes:Value=sqlx::query_scalar(concat!("EXPLAIN (ANALYZE,BUFFERS,FORMAT JSON) ",include_str!("../privacy/note_history.sql")))
            .bind(vec!["task1","old2","edit3"]).bind(64i64).fetch_one(tx.connection()).await.unwrap();
        let remaining:i64=sqlx::query_scalar("SELECT count(*) FROM app.conversation_note_item_history")
            .fetch_one(tx.connection()).await.unwrap();
        assert_eq!(remaining,9997);
        let inbox:Value=sqlx::query_scalar("EXPLAIN (ANALYZE,BUFFERS,FORMAT JSON) SELECT id FROM app.chat_visible
             WHERE bot_id='b' AND conversation_id=$1 ORDER BY seq DESC LIMIT 41").bind(&conv).fetch_one(tx.connection()).await.unwrap();
        for (kind,plan) in [("notes",notes),("visible",inbox)] {
            let mut indexes=vec![];
            collect_indexes(&plan[0]["Plan"],&mut indexes);
            eprintln!("D07 10000 {kind} indexes={indexes:?} ms={}",plan[0]["Execution Time"]);
            assert_bounded(&plan[0]["Plan"]);
        }
    }).await;
}
