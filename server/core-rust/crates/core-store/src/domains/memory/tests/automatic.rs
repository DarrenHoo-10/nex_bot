use super::*;
use std::time::{Duration, Instant};

// PostgreSQL's transaction-local counters include all statements issued
// by the method, including each page, and exclude concurrent tests.
pub(super) async fn scans(tx: &mut PgRead) -> i64 {
    sqlx::query_scalar(
        "SELECT coalesce(sum(seq_tup_read+idx_tup_fetch),0)::bigint
        FROM pg_stat_xact_user_tables WHERE schemaname='app'",
    )
    .fetch_one(tx.connection())
    .await
    .unwrap()
}

#[tokio::test]
async fn ten_thousand_automatic_memories_under_forced_rls() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
            INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'a','fixture','active');
            INSERT INTO app.workspace_memory_settings(wid,id,enabled) VALUES(app.current_wid(),1,1);
            INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES(app.current_wid(),'a',1,0);
            INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'a','fixture');
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'chat','a','fixture','open');
            INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at) VALUES(app.current_wid(),'chat','a','public','{}',0)").await;
        const SEED_BATCH: usize = 100;
        for lo in (1..=10000).step_by(SEED_BATCH) {
            if (lo-1)%500==0 {store.renew(&ctx,&fence).await.unwrap();}
            db.seed(&store,&ctx,&fence,&format!(r#"
             INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms)
               SELECT app.current_wid(),'s'||i,'a','fixture',i,'chat','user','message','k'||i,'来源'||i,i FROM generate_series({lo},{hi}) i;
             INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
               SELECT app.current_wid(),'m'||i,'a',CASE WHEN i<=2000 THEN 'topic' ELSE 'fact' END,'记录',
                 CASE WHEN i=27 THEN '晴天' ELSE '历史' END,
                 jsonb_build_array(jsonb_build_object('id','s'||i,'hash',encode(sha256(convert_to('来源'||i,'UTF8')),'hex')))::text,i,i
               FROM generate_series({lo},{hi}) i;
             INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary,owner)
               SELECT app.current_wid(),'m'||i,'a','摘要',CASE WHEN i%2=0 THEN 'user' ELSE 'bot' END
               FROM generate_series({lo},{hi}) i WHERE i<=2000;
             INSERT INTO app.user_topic_access(wid,topic_id,principal,role,granted_by_bot,task_id,quote,updated_at)
               SELECT app.current_wid(),'m'||i,'*','reader','a','','',1 FROM generate_series({lo},{hi}) i WHERE i<=200 AND i%2=0;
             INSERT INTO app.assistant_topic_evidence(wid,topic_id,memory_id,added_at)
               SELECT app.current_wid(),'m'||((i-2001)/4+1),'m'||i,i FROM generate_series({lo},{hi}) i WHERE i>2000;
             INSERT INTO app.memory_vectors(wid,kind,ref_id,model,dims,vector,content_hash,updated_at)
               SELECT wid,'memory',id,'test',2,CASE WHEN id='m27' THEN decode('0000803f00000000','hex') ELSE decode('000000000000803f','hex') END,
                  encode(sha256(convert_to(title||E'\n'||content,'UTF8')),'hex'),updated_at
               FROM app.assistant_memories WHERE updated_at BETWEEN {lo} AND {hi}"#,hi=lo+SEED_BATCH-1)).await;
        }
        db.seed(&store,&ctx,&fence,"INSERT INTO app.assistant_memory_migrations(wid,bot_id,name,state,snapshot_rowid,started_at)
            SELECT app.current_wid(),'a',name,state,(SELECT max(legacy_seq) FROM app.assistant_memories),1
             FROM (VALUES('topics-v1','done'),('dedupe-v1','running')) s(name,state)").await;
        sqlx::query("ANALYZE app.assistant_memories,app.assistant_topics,app.assistant_topic_evidence,app.user_topic_access,app.message,app.memory_vectors,app.memory_posting,app.memory_forget_rules")
           .execute(&db.admin).await.unwrap();
        let reader=Reader{owner:"fixture",bot:"a",public:false,search_allowed:true};
        let filter=Filter{exact:true,model:Some(("test",2)),..Default::default()};
        let query=Vector{model:"test".into(),values:vec![1.,0.]};
        for pending in [0,1] {
            store.renew(&ctx,&fence).await.unwrap();
            if pending==1 {
                let mut tx=store.write(&ctx,&fence).await.unwrap();
                // One blocked source hides its leaf and the topic citing it.
                tx.queue_forget(&JournalEntry{id:"blocked".into(),plan:ForgetPlan{messages:vec!["s2001".into()],..Default::default()}}).await.unwrap();
                tx.commit().await.unwrap();
            }
            let mut tx=store.read(&ctx).await.unwrap();
            let runtime:bool=sqlx::query_scalar("SELECT current_user LIKE '%_runtime' AND NOT rolsuper AND NOT rolbypassrls
              AND (SELECT bool_and(relforcerowsecurity AND row_security_active(oid)) FROM pg_class WHERE oid IN
                 ('app.assistant_memories'::regclass,'app.assistant_topic_evidence'::regclass,'app.message'::regclass,'app.memory_vectors'::regclass))
              FROM pg_roles WHERE rolname=current_user").fetch_one(tx.connection()).await.unwrap();
            assert!(runtime);
            macro_rules! measure {
                ($name:literal,$max:expr,$work:expr)=>{{
                    let before=scans(&mut tx).await;
                    let start=Instant::now();
                    let result=$work.await.unwrap();
                    let elapsed=start.elapsed();
                    let scanned=scans(&mut tx).await-before;
                    eprintln!("D27 auto pending={pending} {} ms={:.2} scanned={scanned}",$name,elapsed.as_secs_f64()*1000.);
                    assert!(elapsed<Duration::from_secs(4),"{} took {elapsed:?}",$name);
                    assert!(scanned>0 && scanned<$max,"{} scanned {scanned}",$name);
                    result
                }};
            }
            // Log the actual access path for the same bot scope and graph.
            let graph=read::authorized("SELECT wid,id FROM app.assistant_memories WHERE wid=app.current_wid() AND status='active' AND bot_id=$3",read::Access::Bot,"true");
            let explain=format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS) SELECT count(*) FROM ({graph}) checked");
            let plan:Vec<String>=sqlx::query_scalar(&explain).bind("fixture").bind(false).bind("a").fetch_all(tx.connection()).await.unwrap();
            for line in &plan {
                if line.contains("Execution Time") || line.contains("Scan") && (line.contains("assistant_memories")||line.contains("message ")||line.contains("assistant_topic_evidence")) {
                    eprintln!("D27 auto plan {line}");
                }
            }
            let totals=measure!("memory_counts",500_000,tx.memory_counts(&reader,Pool::Memory,&filter));
            assert_eq!(totals["active"],10000-2*pending);
            assert_eq!(totals["embedded"],totals["active"]);
            let rows=measure!("memory_rows",120_000,tx.memory_rows(&reader,Pool::Memory,&Filter{query:Some("晴天"),..filter},50));
            assert_eq!(rows.len(),1);assert_eq!(rows[0].id,"m27");
            let vectors=measure!("memory_vector_ids",1_500_000,tx.memory_vector_ids(&reader,Pool::Memory,&filter,&query));
            assert_eq!(vectors.len(),50);assert_eq!(vectors[0],"m27");
            assert_eq!(vectors.iter().any(|id|id=="m1"),pending==0);
            let auto=measure!("agent_automatic",120_000,tx.automatic_by_query("fixture","晴天"));
            assert_eq!(auto.len(),1);assert_eq!(auto[0].id,"m27");
            let pair=measure!("dedupe_window",240_000,tx.dedupe_window("fixture","a"));
            assert!(pair.is_some());
        }
    }).await;
}
