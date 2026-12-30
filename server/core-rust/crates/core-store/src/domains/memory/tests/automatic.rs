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
               SELECT app.current_wid(),'m'||((i-2001)/4+1),'m'||i,i FROM generate_series({lo},{hi}) i WHERE i>2000"#,hi=lo+SEED_BATCH-1)).await;
        }
        let query=seed_dense_vectors(&store,&ctx,&fence,Pool::Memory).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.assistant_memory_migrations(wid,bot_id,name,state,snapshot_rowid,started_at)
            SELECT app.current_wid(),'a',name,state,(SELECT max(legacy_seq) FROM app.assistant_memories),1
             FROM (VALUES('topics-v1','done'),('dedupe-v1','running')) s(name,state)").await;
        sqlx::query("ANALYZE app.assistant_memories,app.assistant_memory_refs,app.assistant_topics,app.assistant_topic_evidence,app.user_topic_access,app.message,app.memory_vectors,app.memory_posting,app.memory_forget_rules")
           .execute(&db.admin).await.unwrap();
        let reader=Reader{owner:"fixture",bot:"a",public:false,search_allowed:true};
        let filter=Filter{exact:true,model:Some(("test",DENSE_DIMS)),..Default::default()};
        for pending in [0,1] {
            store.renew(&ctx,&fence).await.unwrap();
            if pending==1 {
                let mut tx=store.write(&ctx,&fence).await.unwrap();
                // One blocked source hides its leaf and the topic citing it.
                tx.queue_forget(&JournalEntry{id:"blocked".into(),plan:ForgetPlan{messages:vec!["s2001".into()],..Default::default()}},None,Some(&FixtureCleanup)).await.unwrap();
                tx.commit().await.unwrap();
            }
            let mut tx=store.read(&ctx).await.unwrap();
            let runtime:bool=sqlx::query_scalar("SELECT current_user LIKE '%_runtime' AND NOT rolsuper AND NOT rolbypassrls
              AND (SELECT bool_and(relforcerowsecurity AND row_security_active(oid)) FROM pg_class WHERE oid IN
                 ('app.assistant_memories'::regclass,'app.assistant_memory_refs'::regclass,'app.assistant_topic_evidence'::regclass,'app.message'::regclass,'app.memory_vectors'::regclass))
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

#[tokio::test]
async fn folded_facts_cannot_exhaust_agent_dense_candidates() {
    isolated(|db| async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,r#"INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES(app.current_wid(),'a',1,0);
          UPDATE app.assistant_topics SET owner='bot',parent_id=NULL,sensitivity='normal' WHERE topic_id='t';
          INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
            SELECT app.current_wid(),'near'||i,'a','fact','每周','计划',m.refs_json,i,i FROM generate_series(0,65) i CROSS JOIN app.assistant_memories m WHERE m.id='f';
          INSERT INTO app.assistant_topic_evidence SELECT app.current_wid(),'t','near'||i,0 FROM generate_series(1,65) i;
          INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,kind,title,content,content_hash,created_at,updated_at)
          VALUES(app.current_wid(),'personal','personal','fixture','workspace','fact','独立','笔记',repeat('1',64),1,1);
          INSERT INTO app.memory_vectors SELECT wid,'memory',id,'test',2,
             CASE WHEN id IN ('t','near0') THEN decode('0000803f0000003f','hex') ELSE decode('0000803f00000000','hex') END,
             encode(sha256(convert_to(title||E'\n'||content,'UTF8')),'hex'),updated_at FROM app.assistant_memories WHERE id='t' OR starts_with(id,'near');
          INSERT INTO app.memory_vectors SELECT wid,'workspace_memory',id,'test',2,decode('0000803f0000803f','hex'),
             encode(sha256(convert_to(title||E'\n'||content,'UTF8')),'hex'),updated_at FROM app.workspace_memories;"#).await;
        let q=Vector{model:"test".into(),values:vec![1.,0.]};
        let scope=AgentScope{owner:"fixture",project:None,only:false,others:false};
        let mut tx=store.read(&ctx).await.unwrap();
        let ids=tx.agent_dense(&scope,&q).await.unwrap();
        assert_eq!(ids.len(),3,"{ids:?}");
        let (rows,_)=tx.agent_search(&scope,"语义检索",Some(&q),&ids).await.unwrap();
        for id in ["t","near0","personal"]{
            assert!(ids.iter().any(|k|k==id));
            assert!(rows.iter().flatten().any(|r|r.id==id),"lost {id}");
        }
    }).await;
}

#[tokio::test]
async fn container_requires_complete_child_evidence() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES(app.current_wid(),'a',1,0);
           UPDATE app.assistant_topics SET role='container',overview_stale=0 WHERE topic_id='parent';").await;
        let reader=Reader{owner:"fixture",bot:"a",public:false,search_allowed:true};
        let ids=vec!["parent".to_owned()];
        let filter=Filter{ids:&ids,exact:true,..Default::default()};
        for expected in [1,0]{
            if expected==0 {db.seed(&store,&ctx,&fence,"UPDATE app.assistant_memories SET status='deleted' WHERE id='f';
              UPDATE app.assistant_topics SET overview_stale=0 WHERE topic_id='parent'").await;}
            let rows=store.read(&ctx).await.unwrap().memory_rows(&reader,Pool::Memory,&filter,10).await.unwrap();
            assert_eq!(rows.len(),expected);
        }
    }).await
}

#[tokio::test]
async fn fifty_thousand_dense_candidates_are_authorized_before_return() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES(app.current_wid(),'a',1,0)").await;
        for lo in (1..=50_000).step_by(100) {
            if lo%500==1{store.renew(&ctx,&fence).await.unwrap();}
            db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms)
                 SELECT app.current_wid(),'s'||i,'a','fixture',i+1,'chat','user','message','s'||i,'来源'||i,i FROM generate_series({lo},{hi}) i;
             INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
               SELECT app.current_wid(),'m'||i,'a',CASE WHEN i<=10000 THEN 'topic' ELSE 'fact' END,'记录','历史',
                 jsonb_build_array(jsonb_build_object('id','s'||i,'hash',encode(sha256(convert_to('来源'||i,'UTF8')),'hex')))::text,i,i
               FROM generate_series({lo},{hi}) i;
             INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary,owner)
               SELECT app.current_wid(),'m'||i,'a','摘要','user' FROM generate_series({lo},{hi}) i WHERE i<=10000;
             INSERT INTO app.assistant_topic_evidence(wid,topic_id,memory_id,added_at)
               SELECT app.current_wid(),'m'||((i-10001)/4+1),'m'||i,i FROM generate_series({lo},{hi}) i WHERE i>10000",hi=lo+99)).await;
        }
        let query=seed_vector_count(&store,&ctx,&fence,Pool::Memory,50000).await;
        sqlx::query("ANALYZE app.memory_vectors,app.assistant_memories,app.assistant_memory_refs,app.assistant_topics,app.assistant_topic_evidence,app.message").execute(&db.admin).await.unwrap();
        let reader=Reader{owner:"fixture",bot:"a",public:false,search_allowed:true};
        for pending in [false,true]{
            store.renew(&ctx,&fence).await.unwrap();
            if pending{
                let mut tx=store.write(&ctx,&fence).await.unwrap();
                tx.queue_forget(&JournalEntry{id:"blocked".into(),plan:ForgetPlan{messages:vec!["s10001".into()],..Default::default()}},None,Some(&FixtureCleanup)).await.unwrap();
                tx.commit().await.unwrap();
            }
            let mut tx=store.read(&ctx).await.unwrap();
            let before=scans(&mut tx).await;
            let start=Instant::now();
            let found=tx.memory_vector_ids(&reader,Pool::Memory,&Filter{exact:true,..Default::default()},&query).await.unwrap();
            let elapsed=start.elapsed();
            let scanned=scans(&mut tx).await-before;
            eprintln!("D27 50k x 1536 pending={pending} ms={:.2} scanned={scanned}",elapsed.as_secs_f64()*1000.);
            assert_eq!(found.len(),50);
            assert_eq!(found[0],"m27");
            assert_eq!(found.iter().any(|id|id=="m1"),!pending);
            assert!(scanned>0 && scanned<1_000_000);
            assert!(elapsed<Duration::from_secs(4),"{elapsed:?}");
        }
    }).await;
}

#[tokio::test]
async fn usage_never_includes_tomorrow() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        let zone=core_domain::zone::Zone::parse("Asia/Shanghai").unwrap();
        let tomorrow=zone.next("00:00",now()).unwrap();
        db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.assistant_usage(wid,id,bot_id,purpose,model,status,reserved_tokens,input_tokens,output_tokens,created_at)
              SELECT app.current_wid(),k::text,'b','retain','m','done',0,10,5,{tomorrow}+k FROM generate_series(-1,1) k")).await;
        let view=store.read(&ctx).await.unwrap().memory_statistics("fixture",Some("b"),1,&zone).await.unwrap();
        assert_eq!(view["totals"]["calls"],1);
        assert_eq!(view["trend"][0]["calls"],1);
        assert_eq!(view["calls"][0]["id"],"-1");
    }).await;
}

#[tokio::test]
async fn current_refs_keep_order_and_require_every_visible_source() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let seed = |sql| db.seed(&store, &ctx, &fence, sql);
        seed(BASE).await;
        seed(r#"INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES(app.current_wid(),'a',1,0);
                INSERT INTO app.conversation_episodes(wid,id,bot_id,conversation_id,first_entry,last_entry,started_at,ended_at,title,summary,open_items,refs_json,tokens,created_at,brief,detail_json)
                VALUES(app.current_wid(),'ep','a','chat','e1','e2',2,3,'标题','摘要','','[ ]',1,4,'','{"n": 1}')"#).await;
        let body = "标题\n摘要\n\n[ ]\n{\"n\": 1}";
        let msg = json!({"id":"msg","hash":hash("周报"),"legacy":"keep"});
        let ep = json!({"id":"episode:ep","hash":hash(body)});
        let refs = json!([ep, msg, msg]);
        let cases = [
            ("mixed", refs.clone()),
            ("empty", json!([])),
            ("malformed", json!([msg, null])),
            ("numeric", json!([{"id":42}])),
            ("missing", json!([msg,{"id":"msg"}])),
            ("stale", json!([msg,{"id":"msg","hash":"stale"}])),
        ];
        let inserts = cases.iter().map(|(id,refs)| {
                sqlx::query("INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,version,created_at,updated_at)
                  VALUES(app.current_wid(),$1,'a','fact','混合','混合', $2,2,1,2)")
                  .bind(*id).bind(refs.to_string())
            }).collect::<Vec<_>>();
        db.seed_queries(&store, &ctx, &fence, inserts).await;
        seed(
            r#"INSERT INTO app.assistant_memory_versions(wid,id,version,content,refs_json,created_at)
                 VALUES(app.current_wid(),'mixed',1,'old','[{"id":"history-only"}]',1)"#,
        )
        .await;
        let ids: Vec<_> = cases.iter().map(|(id, _)| id.to_string()).collect();
        let reader = Reader {
            owner: "fixture",
            bot: "a",
            public: false,
            search_allowed: true,
        };
        let filter = Filter {
            ids: &ids,
            exact: true,
            ..Default::default()
        };
        let mut tx = store.read(&ctx).await.unwrap();
        let rows = tx
            .memory_rows(&reader, Pool::Memory, &filter, 10)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "mixed");
        assert_eq!(rows[0].extra["refs"], refs);
        let agent = tx.automatic_by_query("fixture", "混合").await.unwrap();
        assert_eq!(agent.len(), 1);
        assert_eq!(agent[0].extra["refs"], refs);
        let scalar = format!(
            "WITH {} SELECT m.id FROM app.assistant_memories m
              LEFT JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id
              WHERE m.wid=app.current_wid() AND m.id=ANY($4) AND {}",
            read::SOURCES,
            read::VERIFIED
        );
        let verified: Vec<String> = sqlx::query_scalar(&scalar)
            .bind("fixture")
            .bind(false)
            .bind("a")
            .bind(&ids)
            .fetch_all(tx.connection())
            .await
            .unwrap();
        assert_eq!(verified, ["mixed"]);
        let bound = [
            "memory:mixed".to_owned(),
            "message:msg".to_owned(),
            "message:episode:ep".to_owned(),
        ];
        assert!(
            tx.library_visible_materials("fixture", Some(&bound[..2]))
                .await
                .unwrap()
                .1
                .is_empty()
        );
        let materials = tx
            .library_visible_materials("fixture", Some(&bound))
            .await
            .unwrap()
            .1;
        assert_eq!(materials.len(), 1);
        assert_eq!(materials[0]["refs"], refs);

        for source in ["history-only", "42", "episode:ep"] {
            let mut page = read::Page::default();
            page.next(
                &mut tx,
                read::CandidateQuery {
                    ids: &[],
                    grams: &[],
                    agent: true,
                    any: true,
                    message: Some(source),
                    missing: None,
                },
            )
            .await
            .unwrap();
            if source == "episode:ep" {
                assert_eq!(page.ids, ["mixed"]);
            } else {
                assert!(page.ids.is_empty());
            }
        }
        let exact = Filter {
            exact: true,
            ..Default::default()
        };
        let messages = tx
            .memory_rows(&reader, Pool::Message, &exact, 1)
            .await
            .unwrap();
        assert_eq!(messages[0].extra, json!({}));
        let episodes = tx
            .memory_rows(&reader, Pool::Episode, &exact, 1)
            .await
            .unwrap();
        assert_eq!(episodes[0].content, body);
        assert_eq!(episodes[0].extra, json!({"conversationId":"chat"}));
        drop(tx);

        for change in [
            "UPDATE app.conversation_episodes SET refs_json='[]' WHERE id='ep'",
            "UPDATE app.conversation_episodes SET refs_json='[ ]' WHERE id='ep';
                 UPDATE app.message SET deleted_ms=5 WHERE id='msg'",
        ] {
            seed(change).await;
            let mut tx = store.read(&ctx).await.unwrap();
            assert!(
                tx.memory_rows(&reader, Pool::Memory, &filter, 10)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(
                tx.automatic_by_query("fixture", "混合")
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(
                tx.library_visible_materials("fixture", Some(&bound))
                    .await
                    .unwrap()
                    .1
                    .is_empty()
            );
        }
    })
    .await;
}
