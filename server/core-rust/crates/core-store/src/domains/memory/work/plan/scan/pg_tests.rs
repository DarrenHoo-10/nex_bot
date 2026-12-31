use super::*;
use crate::domains::memory::tests::Inbox;
use crate::{
    Store, WriteTx,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};

async fn discover<M: Send>(tx: &mut PgTx<M>, stage: Selection, pages: usize) -> Action {
    let state = tx.schedule_state("fixture", "a").await.unwrap().unwrap();
    tx.scan_action("fixture", "a", &state, stage, pages)
        .await
        .unwrap()
}

async fn selected_rows<M: Send>(tx: &mut PgTx<M>, stage: Selection) -> Vec<Value> {
    let Action::Select(actual, rows) = discover(tx, stage, MAX_SCAN_PAGES).await else {
        panic!("expected selected batch");
    };
    assert_eq!(stage, actual);
    rows
}

const SEED_BOT: &str = r#"
        INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
        INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
        INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'a','fixture','active');
        INSERT INTO app.workspace_memory_settings(wid,id,enabled) VALUES(app.current_wid(),1,1);
        INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at,cursor_seq)
          VALUES(app.current_wid(),'a',1,1,10);
        INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq) VALUES(app.current_wid(),'a','fixture',11);
        INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
          VALUES(app.current_wid(),'chat','a','fixture','open');
        INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms)
          VALUES(app.current_wid(),'msg','a','fixture',1,'chat','user','message','k1','合成来源正文',1);
    "#;

#[tokio::test]
async fn topics_selection_skips_covered_paginates_and_preserves_privacy_and_snapshot() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED_BOT).await;
        db.seed(
            &store,
            &ctx,
            &fence,
            r#"
            -- 200 covered facts + 1 covering bot leaf topic; 0 uncovered facts.
            INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
              SELECT app.current_wid(),'cov-topic','a','topic','已覆盖主题','正文',
                jsonb_build_array(jsonb_build_object('id','msg','hash',m.content_hash))::text,1,1
              FROM app.message m WHERE m.id='msg';
            INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary,owner,role)
              VALUES(app.current_wid(),'cov-topic','a','摘要','bot','leaf');
            INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
              SELECT app.current_wid(),'cov-'||lpad(i::text,3,'0'),'a','fact','覆盖','内容',
                jsonb_build_array(jsonb_build_object('id','msg','hash',m.content_hash))::text,i,i
              FROM generate_series(1,200) i CROSS JOIN app.message m WHERE m.id='msg' ORDER BY i;
            INSERT INTO app.assistant_topic_evidence(wid,topic_id,memory_id,added_at)
              SELECT wid,'cov-topic',id,1 FROM app.assistant_memories WHERE id LIKE 'cov-0%' OR id LIKE 'cov-1%' OR id='cov-200';
            INSERT INTO app.assistant_memory_migrations(wid,bot_id,name,state,snapshot_rowid,started_at)
              VALUES(app.current_wid(),'a','topics-v1','done',0,1);
            "#,
        )
        .await;

        // No uncovered facts => must return empty even though `cov-topic` is an eligible target.
        let mut read = store.read(&ctx).await.unwrap();
        assert!(matches!(discover(&mut read, Selection::Topics, MAX_SCAN_PAGES).await, Action::Idle));
        drop(read);

        // Seed > INITIAL_CANDIDATE_PAGE (80) unverified uncovered facts, followed by:
        // - denied fact (2-level user topic grant = 'none')
        // - overridden fact (parent '*' = 'none', child 'a' = 'reader' -> allowed!)
        // - 2 normal valid facts
        // - bot topic with denied evidence (excluded), container/special/user topics (excluded)
        db.seed(
            &store,
            &ctx,
            &fence,
            r#"
            INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
              SELECT app.current_wid(),'bad-'||lpad(i::text,3,'0'),'a','fact','失效','失效',
                jsonb_build_array(jsonb_build_object('id','msg','hash','deadbeef'))::text,1000+i,1000+i
              FROM generate_series(1,80) i ORDER BY i;

            INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at,asserted_by)
              SELECT app.current_wid(),k,'a',kind,k,'合成内容',
                jsonb_build_array(jsonb_build_object('id','msg','hash',m.content_hash))::text,2000+ord,2000+ord,by_who
              FROM app.message m
              CROSS JOIN (VALUES
                ('u-root','topic',1,NULL),
                ('u-child-deny','topic',2,NULL),
                ('u-child-allow','topic',3,NULL),
                ('f-denied','fact',4,NULL),
                ('f-override','fact',5,'user'),
                ('f-ok-1','fact',6,NULL),
                ('f-ok-2','experience',7,'assistant'),
                ('t-denied-ev','topic',8,NULL),
                ('t-allow-ev','topic',9,NULL),
                ('t-container','topic',10,NULL),
                ('t-special','topic',11,NULL)
              ) v(k,kind,ord,by_who)
              WHERE m.id='msg'
              ORDER BY ord;

            INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary,owner,role,parent_id,special)
              VALUES
                (app.current_wid(),'u-root','a','s','user','leaf',NULL,NULL),
                (app.current_wid(),'u-child-deny','a','s','user','leaf','u-root',NULL),
                (app.current_wid(),'u-child-allow','a','s','user','leaf','u-root',NULL),
                (app.current_wid(),'t-denied-ev','a','s','bot','leaf',NULL,NULL),
                (app.current_wid(),'t-allow-ev','a','s','bot','leaf',NULL,NULL),
                (app.current_wid(),'t-container','a','s','bot','container',NULL,NULL),
                (app.current_wid(),'t-special','a','s','bot','leaf',NULL,'about_me');

            -- u-root is denied for '*', u-child-allow explicitly grants 'a' reader at depth 1.
            INSERT INTO app.user_topic_access(wid,topic_id,principal,role,granted_by_bot,task_id,quote,updated_at)
              VALUES
                (app.current_wid(),'u-root','*','none','a','t','q',1),
                (app.current_wid(),'u-child-allow','a','reader','a','t','q',2);

            INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
              SELECT app.current_wid(),k,'a','fact',k,'内容',
                jsonb_build_array(jsonb_build_object('id','msg','hash',m.content_hash))::text,2020+ord,2020+ord
              FROM app.message m CROSS JOIN (VALUES('ev-denied',1),('ev-allow',2)) v(k,ord) WHERE m.id='msg';
            INSERT INTO app.assistant_topic_evidence(wid,topic_id,memory_id,added_at)
              VALUES
                (app.current_wid(),'u-child-deny','ev-denied',1),
                (app.current_wid(),'t-denied-ev','ev-denied',1),
                (app.current_wid(),'u-child-allow','ev-allow',1),
                (app.current_wid(),'t-allow-ev','ev-allow',1),
                (app.current_wid(),'u-child-deny','f-denied',1);
            "#,
        )
        .await;

        let mut read = store.read(&ctx).await.unwrap();
        let selected = selected_rows(&mut read, Selection::Topics).await;
        let selected_ids: Vec<String> = selected
            .iter()
            .map(|v| string(v, "id").to_owned())
            .collect();
        assert_eq!(
            selected_ids,
            vec!["f-override", "f-ok-1", "f-ok-2", "cov-topic", "t-allow-ev"]
        );
        assert_eq!(selected[0]["protected"], json!(true));
        assert_eq!(selected[1]["protected"], Value::Null);
        assert_eq!(selected[2]["protected"], json!(false));
        assert_eq!(selected[3]["target"], json!(true));
        assert_eq!(selected[4]["target"], json!(true));

        // Exact re-validation with `&selected_ids` must match byte-for-byte.
        let rechecked = read
            .selection("fixture", "a", Selection::Topics, &selected_ids)
            .await
            .unwrap();
        assert_eq!(rechecked, selected);
        drop(read);

        // Must match legacy `topic_batch` exactly.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let legacy = tx.topic_batch("fixture", "a", "topic").await.unwrap();
        assert_eq!(legacy, selected);

        // Snapshot boundary while `topics-v1` is still running: exclude facts above snapshot_rowid.
        let ok1_seq: i64 = sqlx::query_scalar(
            "SELECT legacy_seq FROM app.assistant_memories WHERE id='f-ok-1'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "UPDATE app.assistant_memory_migrations SET state='running',snapshot_rowid=$1 WHERE bot_id='a' AND name='topics-v1'",
        )
        .bind(ok1_seq)
        .execute(tx.connection())
        .await
        .unwrap();
        let bounded = selected_rows(&mut tx, Selection::Topics).await;
        let bounded_ids: Vec<&str> = bounded.iter().map(|v| string(v, "id")).collect();
        assert_eq!(
            bounded_ids,
            vec!["f-override", "f-ok-1", "cov-topic", "t-allow-ev"]
        );
        assert_eq!(
            tx.topic_batch("fixture", "a", "topic").await.unwrap(),
            bounded
        );
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn triage_selection_finds_tail_orphans_then_returns_migrate_batch() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED_BOT).await;
        db.seed(
            &store,
            &ctx,
            &fence,
            r#"
            -- 80 valid facts (> INITIAL_CANDIDATE_PAGE=64), with ok-001 denied by a 2-level
            -- user topic 'none' grant and ok-002 overridden to 'reader', followed by 1 pending-review
            -- unverified fact (must be ignored by both Orphans and Migrate) and 1 tail orphan.
            INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
              SELECT app.current_wid(),'ok-'||lpad(i::text,3,'0'),'a','fact','有效','正文',
                jsonb_build_array(jsonb_build_object('id','msg','hash',m.content_hash))::text,i,i
              FROM generate_series(1,80) i CROSS JOIN app.message m WHERE m.id='msg' ORDER BY i;
            INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
              SELECT app.current_wid(),k,'a','topic',k,'正文',
                jsonb_build_array(jsonb_build_object('id','msg','hash',m.content_hash))::text,80,80
              FROM app.message m CROSS JOIN (VALUES('u-root'),('u-deny'),('u-allow')) v(k) WHERE m.id='msg';
            INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary,owner,role,parent_id)
              VALUES
                (app.current_wid(),'u-root','a','s','user','leaf',NULL),
                (app.current_wid(),'u-deny','a','s','user','leaf','u-root'),
                (app.current_wid(),'u-allow','a','s','user','leaf','u-root');
            INSERT INTO app.user_topic_access(wid,topic_id,principal,role,granted_by_bot,task_id,quote,updated_at)
              VALUES
                (app.current_wid(),'u-root','*','none','a','t','q',1),
                (app.current_wid(),'u-allow','a','reader','a','t','q',2);
            INSERT INTO app.assistant_topic_evidence(wid,topic_id,memory_id,added_at)
              VALUES
                (app.current_wid(),'u-deny','ok-001',1),
                (app.current_wid(),'u-allow','ok-002',1);
            INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
              VALUES
                (app.current_wid(),'pending-orphan','a','fact','复核中','正文','[{"id":"revoked-msg","hash":"bad"}]',81,81),
                (app.current_wid(),'tail-orphan','a','fact','孤立','正文','[]',82,82);
            INSERT INTO app.memory_deletion_reviews(wid,id,bot_id,message_ids,created_at)
              VALUES(app.current_wid(),'rev1','a','["revoked-msg"]'::jsonb,1);
            INSERT INTO app.assistant_memory_migrations(wid,bot_id,name,state,snapshot_rowid,triaged_rowid,started_at)
              SELECT app.current_wid(),'a','topics-v1','running',max(legacy_seq),0,1
              FROM app.assistant_memories WHERE bot_id='a';
            "#,
        )
        .await;

        let mut read = store.read(&ctx).await.unwrap();
        let Action::Select(Selection::Orphans, orphans) = discover(&mut read, Selection::Migrate, MAX_SCAN_PAGES).await
        else {
            panic!("expected tail orphan before migrate");
        };
        assert_eq!(orphans.len(), 1);
        assert_eq!(orphans[0]["id"], "tail-orphan");
        let exact_orphans = read
            .selection("fixture", "a", Selection::Orphans, &["tail-orphan".into()])
            .await
            .unwrap();
        assert_eq!(exact_orphans, orphans);
        drop(read);

        // Retire the orphan; next triage_selection must skip denied ok-001 and keep overridden ok-002.
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.assistant_memories SET status='retired' WHERE id='tail-orphan'",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let Action::Select(Selection::Migrate, migrate) = discover(&mut tx, Selection::Migrate, MAX_SCAN_PAGES).await
        else {
            panic!("expected migrate batch after retiring orphans");
        };
        assert_eq!(migrate.len(), Selection::Migrate.limit());
        assert_eq!(migrate[0]["id"], "ok-002");
        assert_eq!(migrate[39]["id"], "ok-041");
        let migrate_ids: Vec<String> = migrate
            .iter()
            .map(|v| string(v, "id").to_owned())
            .collect();
        assert_eq!(
            tx.selection("fixture", "a", Selection::Migrate, &migrate_ids)
                .await
                .unwrap(),
            migrate
        );
        assert_eq!(
            tx.topic_batch("fixture", "a", "migrate").await.unwrap(),
            migrate
        );
        tx.commit().await.unwrap();

        // Lose a grant after saving the first 40. The stale plan must
        // roll back its cursor consumption. The next pass refills slot 40
        // from the previously scanned page, not just the unvisited tail.
        let mut read = store.read(&ctx).await.unwrap();
        let first = one_page(&mut read, Selection::Migrate).await;
        drop(read);
        let mut tx = store.write(&ctx,&fence).await.unwrap();
        assert_eq!(tx.schedule_memory("fixture",&Inbox,first).await.unwrap(),MemoryProgress::Scanned);
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        let stale = read.prepare_memory("fixture", "a").await.unwrap().unwrap();
        let Action::Select(Selection::Migrate, rows) = &stale.action else { panic!("missing saved batch") };
        assert_eq!(rows, &migrate);
        drop(read);
        db.seed(&store,&ctx,&fence,"UPDATE app.user_topic_access SET role='none'
            WHERE topic_id='u-allow' AND principal='a'").await;
        let mut tx = store.write(&ctx,&fence).await.unwrap();
        assert_eq!(tx.schedule_memory("fixture",&Inbox,stale).await.unwrap(),MemoryProgress::Retry);
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        let checkpoint: bool = sqlx::query_scalar("SELECT scan_progress IS NOT NULL
            AND NOT EXISTS(SELECT FROM app.memory_work) FROM app.assistant_memory_migrations")
            .fetch_one(read.connection()).await.unwrap();
        assert!(checkpoint);
        let refilled = selected_rows(&mut read, Selection::Migrate).await;
        assert_eq!(refilled[0]["id"], "ok-003");
        assert_eq!(refilled[39]["id"], "ok-042");
    })
    .await;
}

#[tokio::test]
async fn classes_selection_paginates_and_exhaustion_proposes_progress() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED_BOT).await;
        db.seed(
            &store,
            &ctx,
            &fence,
            r#"
            -- 80 unverified unclassified facts (> INITIAL_CANDIDATE_PAGE=64), then 1 already
            -- classified fact, then 5 valid unclassified facts.
            INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
              SELECT app.current_wid(),'cbad-'||lpad(i::text,3,'0'),'a','fact','失效','失效',
                jsonb_build_array(jsonb_build_object('id','msg','hash','deadbeef'))::text,i,i
              FROM generate_series(1,80) i ORDER BY i;
            INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at,asserted_by)
              SELECT app.current_wid(),'classified','a','fact','已分类','正文',
                jsonb_build_array(jsonb_build_object('id','msg','hash',m.content_hash))::text,81,81,'user'
              FROM app.message m WHERE m.id='msg';
            INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
              SELECT app.current_wid(),'cok-'||i,'a','fact','待分类','正文',
                jsonb_build_array(jsonb_build_object('id','msg','hash',m.content_hash))::text,90+i,90+i
              FROM generate_series(1,5) i CROSS JOIN app.message m WHERE m.id='msg' ORDER BY i;
            INSERT INTO app.assistant_memory_migrations(wid,bot_id,name,state,snapshot_rowid,triaged_rowid,started_at)
              SELECT app.current_wid(),'a',name,state,max(legacy_seq),0,1
              FROM app.assistant_memories, (VALUES('topics-v1','done'),('classes-v1','running')) v(name,state)
              WHERE bot_id='a'
              GROUP BY name,state;
            "#,
        )
        .await;

        let mut read = store.read(&ctx).await.unwrap();
        // Hitting the budget cannot mark the migration done.
        for stage in [Selection::Classes, Selection::Topics] {
            let Action::Checkpoint(scan) = discover(&mut read, stage, 1).await else {
                panic!("missing continuation");
            };
            assert!(scan.picks.is_empty());
            assert_eq!(scan.stage, stage);
        }

        // Normal bounded pagination reaches past the 80 rejected candidates and finds all 5.
        let classes = selected_rows(&mut read, Selection::Classes).await;
        let ids: Vec<String> = classes.iter().map(|v| string(v, "id").to_owned()).collect();
        assert_eq!(ids, vec!["cok-1", "cok-2", "cok-3", "cok-4", "cok-5"]);
        assert_eq!(
            read.selection("fixture", "a", Selection::Classes, &ids)
                .await
                .unwrap(),
            classes
        );
        drop(read);

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            tx.legacy_classes("fixture", "a")
                .await
                .unwrap(),
            classes
        );
        tx.commit().await.unwrap();

        // Verify 1042 memory work indexes exist.
        let idx_count: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM pg_indexes
             WHERE schemaname = 'app'
               AND indexname IN (
                 'memory_schedule_facts',
                 'memory_schedule_bot_topics',
                 'memory_classes_unclassified',
                 'memory_active_ids',
                 'user_topic_access_none'
               )",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(idx_count, 5);
    })
    .await;
}

// Use a one-page budget to exercise committed continuations without a
// 15k-row fixture write inside the normal two-second transaction limit.
async fn one_page(read: &mut PgRead, stage: Selection) -> MemoryPlan {
    let state = read.schedule_state("fixture", "a").await.unwrap().unwrap();
    let action = read
        .scan_action("fixture", "a", &state, stage, 1)
        .await
        .unwrap();
    MemoryPlan {
        wid: read.context().wid(),
        bot: "a".to_owned(),
        state,
        action,
        empty_review: None,
        pair: None,
    }
}

#[tokio::test]
async fn committed_triage_keeps_head_until_tail_orphans_and_rejects_stale_plans() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED_BOT).await;
        db.seed(&store, &ctx, &fence, r#"
            INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
              SELECT m.wid,'m-'||i,'a','fact','合成标题','正文',
                CASE WHEN i=65 THEN '[]' ELSE jsonb_build_array(jsonb_build_object('id','msg','hash',m.content_hash))::text END,i,i
              FROM generate_series(1,65) i CROSS JOIN app.message m WHERE m.id='msg' ORDER BY i;
            INSERT INTO app.assistant_memory_migrations(wid,bot_id,name,state,snapshot_rowid,started_at)
              SELECT app.current_wid(),'a','topics-v1','running',max(legacy_seq),1 FROM app.assistant_memories;
        "#).await;

        let mut read = store.read(&ctx).await.unwrap();
        let first = one_page(&mut read, Selection::Migrate).await;
        let stale = one_page(&mut read, Selection::Migrate).await;
        let Action::Checkpoint(scan) = &first.action else { panic!("must inspect tail") };
        assert_eq!(scan.picks.len(), 40);
        drop(read);
        for (plan, expected) in [(first, MemoryProgress::Scanned), (stale, MemoryProgress::Retry)] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert_eq!(tx.schedule_memory("fixture", &Inbox, plan).await.unwrap(), expected);
            tx.commit().await.unwrap();
        }

        let mut read = store.read(&ctx).await.unwrap();
        let checkpoint: Value = sqlx::query_scalar("SELECT scan_progress FROM app.assistant_memory_migrations
          WHERE triaged_rowid=0 AND retired=0 AND NOT EXISTS(SELECT FROM app.memory_work)")
            .fetch_one(read.connection()).await.unwrap();
        assert_eq!(checkpoint["picks"].as_array().unwrap().len(), 40);
        assert!(!checkpoint.to_string().contains("正文"));
        assert!(!checkpoint.to_string().contains("m-1"));
        let tail = read.prepare_memory("fixture", "a").await.unwrap().unwrap();
        let Action::Select(Selection::Orphans, rows) = &tail.action else { panic!("missed orphan") };
        assert_eq!(rows[0]["id"], "m-65");
        drop(read);

        db.seed(&store, &ctx, &fence, "UPDATE app.assistant_memories SET version=version+1 WHERE id='m-65'").await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(tx.schedule_memory("fixture", &Inbox, tail).await.unwrap(), MemoryProgress::Retry);
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        let retry = read.prepare_memory("fixture", "a").await.unwrap().unwrap();
        drop(read);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(tx.schedule_memory("fixture", &Inbox, retry).await.unwrap(), MemoryProgress::Continue);
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        let retired: i64 = sqlx::query_scalar("SELECT retired FROM app.assistant_memory_migrations
          WHERE triaged_rowid=0 AND scan_progress IS NULL AND NOT EXISTS(SELECT FROM app.memory_work)")
            .fetch_one(read.connection()).await.unwrap();
        assert_eq!(retired, 1);
        let batch = one_page(&mut read, Selection::Migrate).await;
        let Action::Select(Selection::Migrate, rows) = &batch.action else { panic!("exactly 64, no more") };
        assert_eq!(rows[0]["id"], "m-1");
        assert_eq!(rows[39]["id"], "m-40");
        drop(read);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(tx.schedule_memory("fixture", &Inbox, batch).await.unwrap(), MemoryProgress::Moved);
        let work: Value = sqlx::query_scalar("SELECT to_jsonb(w) FROM app.memory_work w").fetch_one(tx.connection()).await.unwrap();
        let job = tx.current_work("fixture", &work).await.unwrap().unwrap();
        assert_eq!(job.input[39]["id"], "m-40");
        assert!(tx.memory_complete("fixture", work["id"].as_str().unwrap(), &json!({"retire":[]}), &Inbox).await.unwrap());
        tx.commit().await.unwrap();
    }).await;
}

#[tokio::test]
async fn sparse_classes_and_both_topic_phases_resume_and_rebuild_exact_inputs() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED_BOT).await;
        db.seed(&store, &ctx, &fence, r#"
            INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
              SELECT m.wid,'f-'||i,'a','fact','合成标题','合成正文',
                jsonb_build_array(jsonb_build_object('id','msg','hash',CASE WHEN i IN (65,130) THEN m.content_hash ELSE 'stale' END))::text,i,i
              FROM generate_series(1,130) i CROSS JOIN app.message m WHERE m.id='msg' ORDER BY i;
            INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
              SELECT m.wid,'t-'||i,'a','topic','主题','主题正文',
                jsonb_build_array(jsonb_build_object('id','msg','hash',CASE WHEN i IN (1,129) THEN m.content_hash ELSE 'stale' END))::text,i,i
              FROM generate_series(1,129) i CROSS JOIN app.message m WHERE m.id='msg' ORDER BY i;
            INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary,owner,role)
              SELECT wid,id,bot_id,'摘要','bot','leaf' FROM app.assistant_memories WHERE kind='topic';
            INSERT INTO app.assistant_memory_migrations(wid,bot_id,name,state,snapshot_rowid,started_at)
              SELECT app.current_wid(),'a',name,state,max(legacy_seq),1
              FROM app.assistant_memories, (VALUES('topics-v1','done'),('classes-v1','running')) v(name,state)
              GROUP BY name,state;
        "#).await;
        for (stage, expected) in [(Selection::Classes, vec![0,1]), (Selection::Topics, vec![0,1,2,3,3])] {
            for count in expected {
                let mut read = store.read(&ctx).await.unwrap();
                let plan = one_page(&mut read, stage).await;
                let Action::Checkpoint(scan) = &plan.action else { panic!("early completion") };
                assert_eq!(scan.picks.len(), count);
                drop(read);
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                assert_eq!(tx.schedule_memory("fixture", &Inbox, plan).await.unwrap(), MemoryProgress::Scanned);
                tx.commit().await.unwrap();
            }
            let mut read = store.read(&ctx).await.unwrap();
            let plan = read.prepare_memory("fixture", "a").await.unwrap().unwrap();
            let Action::Select(actual, rows) = &plan.action else { panic!("expected complete batch") };
            assert_eq!(*actual, stage);
            let expected = Value::Array(rows.clone());
            drop(read);
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let legacy = if stage == Selection::Classes {
                tx.legacy_classes("fixture", "a").await.unwrap()
            } else {
                tx.topic_batch("fixture", "a", "topic").await.unwrap()
            };
            assert_eq!(Value::Array(legacy), expected);
            assert_eq!(tx.schedule_memory("fixture", &Inbox, plan).await.unwrap(), MemoryProgress::Moved);
            let work: Value = sqlx::query_scalar("SELECT to_jsonb(w) FROM app.memory_work w")
                .fetch_one(tx.connection()).await.unwrap();
            assert_eq!(tx.current_work("fixture", &work).await.unwrap().unwrap().input, expected);
            if stage == Selection::Classes {
                assert!(tx.memory_complete("fixture", work["id"].as_str().unwrap(), &json!({"items":[]}), &Inbox).await.unwrap());
                sqlx::query("UPDATE app.assistant_memory_migrations SET state='done' WHERE name='classes-v1'")
                    .execute(tx.connection()).await.unwrap();
            } else {
                assert_eq!(work["source_ids"], json!(["f-65","f-130","t-1","t-129"]));
                let mut correction = work.clone();
                correction["kind"] = json!("topic-correction");
                assert_eq!(tx.current_work("fixture", &correction).await.unwrap().unwrap().input, expected);
                sqlx::query("UPDATE app.assistant_memories SET version=version+1 WHERE id='f-65'")
                    .execute(tx.connection()).await.unwrap();
                assert!(tx.current_work("fixture", &work).await.unwrap().is_none());
            }
            tx.commit().await.unwrap();
        }
    }).await;
}
