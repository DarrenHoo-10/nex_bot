use super::*;

fn assert_bounded(node: &Value) {
    if matches!(
        node["Relation Name"].as_str(),
        Some(
            "group_task_origins"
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
