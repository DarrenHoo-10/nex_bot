use super::*;
use crate::http::jobs::{Phase, Run};
use work::Flight;

#[tokio::test]
async fn twelve_locked_pages_commit_siblings_and_resume_from_the_same_receipt() {
    isolated(|db| async move {
        let ctx = trusted(db.wid, "JOB", "/recovery").await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let ticket = Uuid::new_v4();
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                 INSERT INTO app.library_drafts(wid,chapter_id,fingerprint,ticket,failures,next_at)
                 SELECT app.current_wid(),'page-'||n,'f','{ticket}',0,0 FROM generate_series(0,14)n"
            ),
        )
        .await;
        let m = Memory::default();
        m.6.lock().unwrap().page_locks = Some(ticket);
        let model = Model::default();
        let scheduler = JOBS
            .iter()
            .find(|j| j.name == "library.matters")
            .unwrap()
            .run;
        let run = || Run {
            state: command_tests::app(db.wid, store.clone(), &m)
                .with_service(Workers(Box::new(model.clone()))),
            context: ctx.clone(),
            fence: fence.clone(),
            phase: Phase::Recover,
            stop: CancellationToken::new(),
        };
        let state = || {
            sqlx::query_as::<_, (i64, Value, i64)>(
                "SELECT covered_until,inflight,(SELECT count(*) FROM app.matter_pages)
             FROM app.matter_state WHERE project_key='repo'",
            )
            .fetch_one(&db.admin)
        };
        scheduler(run()).await.unwrap();
        let key = state().await.unwrap().1["key"].clone();
        *model.ready.lock().unwrap() =
            Some(json!({"pages":(0..15).map(synthetic_page).collect::<Vec<_>>()}));
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.matter_state SET next_at=0,inflight=jsonb_set(inflight,'{started}',
                to_jsonb((inflight->>'started')::bigint-42*60000))",
        )
        .await;
        let mut first = db.admin.begin().await.unwrap();
        let mut others = db.admin.begin().await.unwrap();
        sqlx::query(
            "SELECT chapter_id FROM app.library_drafts WHERE chapter_id='page-1' FOR UPDATE",
        )
        .execute(&mut *first)
        .await
        .unwrap();
        sqlx::query(
            "SELECT chapter_id FROM app.library_drafts WHERE chapter_id IN
            (SELECT 'page-'||n FROM generate_series(2,12)n) FOR UPDATE",
        )
        .execute(&mut *others)
        .await
        .unwrap();
        for (offset, count) in [(4, 1), (7, 1), (10, 1), (13, 1), (15, 3)] {
            let start = std::time::Instant::now();
            scheduler(run()).await.unwrap();
            let (covered, flight, written) = state().await.unwrap();
            eprintln!(
                "D26 real locks: offset={offset} committed={written} elapsed={:?}",
                start.elapsed()
            );
            assert_eq!((covered, written), (0, count));
            assert_eq!(flight["key"], key);
            assert_eq!(flight["offset"], offset);
            assert_eq!(flight["unknown"], false);
            assert!(
                flight["confirmed_at"].as_i64().unwrap() - flight["started"].as_i64().unwrap()
                    >= 42 * 60_000
            );
            assert_eq!(
                flight["retry_pages"],
                json!((1..offset.min(13)).collect::<Vec<_>>())
            );
            assert_eq!(string(&flight["result_hash"]).len(), 64);
        }
        others.rollback().await.unwrap();
        for (written, retry) in [(10, vec![9, 10, 11, 12, 1]), (14, vec![1])] {
            db.seed(
                &store,
                &ctx,
                &fence,
                "UPDATE app.matter_state SET next_at=0",
            )
            .await;
            scheduler(run()).await.unwrap();
            let (covered, flight, n) = state().await.unwrap();
            assert_eq!((covered, n), (0, written));
            assert_eq!(flight["retry_pages"], json!(retry));
        }
        first.rollback().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.matter_state SET next_at=0",
        )
        .await;
        scheduler(run()).await.unwrap();
        assert_eq!(state().await.unwrap(), (123, json!({}), 15));
        assert_eq!(model.inbox.load(Ordering::SeqCst), 1);
        assert_eq!(model.model.load(Ordering::SeqCst), 0);
    })
    .await;
}

#[tokio::test]
async fn failed_receipt_restores_pending_inputs_and_notifications() {
    isolated(|db| async move {
        let ctx = trusted(db.wid, "JOB", "/recovery").await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let model = Model::default();
        model.error.store(true, Ordering::SeqCst);
        let mut notices = store.subscribe();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        for n in 0..3 {
            assert!(!tx.batch_full());
            let f = Flight {
                key: hash(&n.to_string()),
                external: true,
                ..Default::default()
            };
            assert!(matches!(
                tx.library_receipt(&model, &f).await.unwrap(),
                work::Answer::Pending
            ));
        }
        assert!(tx.batch_full());
        tx.commit().await.unwrap();
        while let Ok(notice) = notices.try_recv() {
            assert_ne!(notice.topic, "failed.lookup");
        }
        let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM app.inbox")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(pending, 0);
    })
    .await;
}

#[tokio::test]
async fn regroup_and_local_moves_resume_past_busy_ids_without_losing_their_numbers() {
    for local in [false, true] {
        isolated(move |db| async move {
            let ctx = trusted(db.wid, "JOB", "/recovery").await;
            let store = db.store().await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                INSERT INTO app.matter_sorting(wid,id,since,failures,next_at) VALUES(app.current_wid(),1,100,0,0);
                INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
                SELECT app.current_wid(),k,'w','local-owner',k,'事项 · '||k,'','workspace','active',1,1,1,k FROM unnest(ARRAY['src','target']) k;
                INSERT INTO app.matter_pages SELECT app.current_wid(),'p'||n,'src','[]','',false,1,'[]','[]',1,'{}',1 FROM generate_series(0,5)n;").await;
            let m=Memory::default();
            m.0.lock().unwrap().push(("target".into(),Page{id:"idx".into(),slug:"index".into(),version:1,..Default::default()}));
            m.0.lock().unwrap().extend((0..6).map(|i|("src".into(),Page{id:format!("p{i}"),version:1,slug:format!("item-{i}"),title:format!("测试{i}"),content:"示例".into(),..Default::default()})));
            m.6.lock().unwrap().blocked_moves.extend((0..3).map(|i|format!("p{i}")));
            let model = Model::default();
            let workers = Workers(Box::new(model.clone()));
            let svc = command_tests::app(db.wid,store.clone(),&m).service::<Services>().unwrap();
            for pass in (if local {1} else {0})..=4 {
                model.pending.store(pass==0,Ordering::SeqCst);
                *model.ready.lock().unwrap()=Some(json!({"items":(1..=6).map(|i|json!({"id":i,"project":"target"})).collect::<Vec<_>>() }));
                if pass==3 {
                    m.6.lock().unwrap().blocked_moves.retain(|id|id=="p0");
                } else if pass==4 {
                    m.6.lock().unwrap().blocked_moves.clear();
                }
                let mut tx=store.write(&ctx,&fence).await.unwrap();
                tx.ensure_library_settings().await.unwrap();
                let mut inv=tx.library_projects(&m).await.unwrap();
                inv.source.compose_bot=Some("b".into());
                if local {
                    inv.source.folder_targets.insert("src".into(),vec!["target".into()]);
                }
                regroup::regroup(&mut tx,&svc,&workers,&mut inv,200+pass*300_000).await.unwrap();
                tx.commit().await.unwrap();
                let moved:i64=sqlx::query_scalar("SELECT count(*) FROM app.matter_pages WHERE project_key='target'").fetch_one(&db.admin).await.unwrap();
                assert_eq!(moved,[0,0,3,5,6][pass as usize],"local={local}, pass={pass}");
            }
            assert_eq!(model.inbox.load(Ordering::SeqCst),usize::from(!local));
            let left:i64=sqlx::query_scalar("SELECT (SELECT count(*) FROM app.library_sort_wait)+(SELECT count(*) FROM app.library_batch_cursor)").fetch_one(&db.admin).await.unwrap();
            assert_eq!(left,0);
        }).await;
    }
}

#[tokio::test]
async fn automatic_merge_keeps_history_until_the_last_locked_page_moves() {
    isolated(|db| async move {
        let ctx = trusted(db.wid, "JOB", "/recovery").await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.matter_sorting(wid,id,since,failures,next_at) VALUES(app.current_wid(),1,100,0,0);
            INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
            SELECT app.current_wid(),k,'w','local-owner',k,'事项 · '||k,'','workspace','active',1,1,1,k FROM unnest(ARRAY['atlas','atlas-copy','atlas-bak','other']) k;
            UPDATE app.kb_books SET index_document_id='atlas-0' WHERE id='atlas'").await;
        let m = Memory::default();
        for (key,count) in [("atlas",7),("atlas-copy",6),("atlas-bak",1),("other",1)] {
            m.0.lock().unwrap().extend((0..count).map(|i|(key.into(),Page {
                id:format!("{key}-{i}"),version:1,slug:format!("item-{i}"),
                title:format!("测试{i}"),content:"示例".into(),..Default::default()
            })));
        }
        m.6.lock().unwrap().blocked_moves.extend((0..3).map(|i|format!("atlas-copy-{i}")));
        let model = Model::default();
        model.pending.store(true,Ordering::SeqCst);
        *model.ready.lock().unwrap() = Some(json!({"items":[],"projects":[{"name":"atlas-main","keys":["atlas","atlas-copy","atlas-bak","other"]}]}));
        let workers = Workers(Box::new(model.clone()));
        let svc = command_tests::app(db.wid,store.clone(),&m).service::<Services>().unwrap();
        for pass in 0..7 {
            if pass==1 {model.pending.store(false,Ordering::SeqCst);}
            if pass == 3 {
                m.6.lock().unwrap().blocked_moves.retain(|id| id=="atlas-copy-0");
            } else if pass == 4 {
                m.6.lock().unwrap().blocked_moves.clear();
            }
            let mut tx = store.write(&ctx,&fence).await.unwrap();
            tx.ensure_library_settings().await.unwrap();
            let mut inv = tx.library_projects(&m).await.unwrap();
            inv.source.compose_bot=Some("b".into());
            regroup::regroup(&mut tx,&svc,&workers,&mut inv,200+pass*300_000).await.unwrap();
            tx.commit().await.unwrap();
            let (moved,aliases):(i64,i64) = sqlx::query_as(
                "SELECT (SELECT count(*) FROM app.matter_pages WHERE project_key='atlas'),
                    (SELECT count(*) FROM app.matter_aliases WHERE target='atlas')"
            ).fetch_one(&db.admin).await.unwrap();
            assert_eq!(moved,[0,0,3,5,6,7,7][pass as usize],"pass {pass}");
            assert_eq!(aliases,[0,0,0,0,1,2,2][pass as usize],"pass {pass}");
            if pass>=4 {
                // Both final moves and the subsequent rename must checkpoint
                // the committed destination, including the new page slugs.
                let saved:String=sqlx::query_scalar(
                    "SELECT inflight->'merge_books'->>'atlas' FROM app.matter_sorting WHERE inflight<>'{}'
                     UNION ALL SELECT inflight->'merge_books'->>'atlas' FROM app.library_sort_wait"
                ).fetch_one(&db.admin).await.unwrap();
                let fresh=store.read(&ctx).await.unwrap().library_projects(&m).await.unwrap();
                let expected=regroup::group_prompt(&fresh,&svc,&[]).2;
                assert_eq!(saved,expected["atlas"],"pass {pass}");
                assert_eq!(inv.merged,fresh.merged,"pass {pass}");
            }
        }
        let title:String=sqlx::query_scalar("SELECT title FROM app.kb_books WHERE project_key='atlas'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(title,"事项 · atlas-main");
        let writes = m.1.lock().unwrap();
        assert_eq!(writes.len(),2);
        let docs = array(&writes[0][1]["documents"]);
        assert_eq!(docs.len(),6);
        for i in 0..6 {
            assert!(docs.contains(&json!(format!("atlas-copy-{i}"))));
        }
    }).await;
}

#[tokio::test]
async fn locked_folder_rows_keep_their_place_but_do_not_block_another_folder() {
    isolated(|db| async move {
        let ctx = trusted(db.wid, "JOB", "/recovery").await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let folders = (0..13)
            .map(|i| (format!("f{i}"), "bot".to_owned()))
            .collect::<Vec<_>>();
        let legacy = (0, String::new());
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        tx.library_folders(&folders, &legacy, 0).await.unwrap();
        tx.commit().await.unwrap();
        let mut locked = db.admin.begin().await.unwrap();
        sqlx::query("SELECT project_key FROM app.matter_state WHERE project_key<>'f12' FOR UPDATE")
            .execute(&mut *locked)
            .await
            .unwrap();
        let mut locked = Some(locked);
        for pass in 0..2 {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.ensure_library_settings().await.unwrap();
            let cursors = tx.library_folders(&folders, &legacy, 0).await.unwrap();
            assert_eq!(cursors.len(), 13);
            for c in cursors {
                assert_eq!(c.waiting, pass == 0 && c.key != "f12");
            }
            tx.commit().await.unwrap();
            if let Some(locked) = locked.take() {
                locked.rollback().await.unwrap();
            }
        }
    })
    .await;
}

#[tokio::test]
async fn done_before_late_reply() {
    use crate::http::jobs::{Phase, Run};
    isolated(|db|async move{
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
        INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
         VALUES(app.current_wid(),'repo','w','local-owner','repo','事项 · repo','','workspace','active',1,1,1,'repo');
        INSERT INTO app.matter_pages VALUES(app.current_wid(),'doc','repo','[]','跟进试验',true,1,'[]','[]',1,'{}',1);").await;
        let m=Memory::default();
        m.0.lock().unwrap().push(("repo".into(),Page{id:"doc".into(),slug:"manual".into(),version:1,summary:"用户已定".into(),title:"采用试验数据".into(),content:"## 已定的\n- 原始内容".into(),access_level:"L3".into(),..Default::default()}));
        let model=Model::default();
        model.pending.store(true,Ordering::SeqCst);
        let scheduler=JOBS.iter().find(|j|j.name=="library.matters").unwrap().run;
        let run=|| Run{
            state:command_tests::app(db.wid,store.clone(),&m).with_service(Workers(Box::new(model.clone()))),
            context:ctx.clone(),fence:fence.clone(),phase:Phase::Recover,stop:CancellationToken::new()
        };
        let cursor=||sqlx::query_as::<_,(i64,Value,Option<String>)>("SELECT covered_until,inflight,last_error FROM app.matter_state WHERE project_key='repo'").fetch_one(&db.admin);
        scheduler(run()).await.unwrap();
        let (_,f,_)=cursor().await.unwrap();
        assert_eq!(f["end"],json!([123,"t"]));
        assert!(!f.to_string().contains("原始内容"));

        let writer=crate::http::router(&[ROUTES],command_tests::app(db.wid,store.clone(),&m));
        let (code,resp)=send(&writer,"owner","/memory-done",json!({"id":"document:doc"})).await;
        assert_eq!(code,200,"{resp}");
        let get=||sqlx::query_as::<_,(String,bool)>("SELECT open,ongoing FROM app.matter_pages WHERE document_id='doc'").fetch_one(&db.admin);
        let before=get().await.unwrap();
        assert_eq!(before,(String::new(),false));
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(tx.library_reconciled(string(&f["key"])).await.unwrap());
        tx.commit().await.unwrap();
        model.pending.store(false,Ordering::SeqCst);
        let req=json!({"action":"update","slug":"manual","title":"采用试验数据","conclusion":"用户已定","aliases":[],"open":"跟进试验","ongoing":true});
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        let inv=tx.library_projects(&m).await.unwrap();
        let p=tx.library_protected(&m,&inv.books[0].pages[0]).await.unwrap();
        let r=serde_json::from_value::<work::PageRef>(f["pages"][0].clone()).unwrap();
        assert!(!r.matches(&p,"repo"));
        drop(tx);
        *model.ready.lock().unwrap()=Some(json!({"pages":[req]}));
        scheduler(run()).await.unwrap();
        let after=get().await.unwrap();
        assert_eq!(cursor().await.unwrap().0,123);
        assert_eq!(before,after);
    }).await;
}

#[tokio::test]
async fn new_member_during_group_wait() {
    isolated(|db|async move{
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
           INSERT INTO app.matter_sorting(wid,id,since,failures,next_at) VALUES(app.current_wid(),1,100,0,0);
           INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
           SELECT app.current_wid(),k,'w','local-owner',k,'事项 · '||k,'','workspace','active',1,1,1,k FROM unnest(ARRAY['atlas','atlas-copy','other']) k;").await;
        let m=Memory::default();
        for key in ["atlas","atlas-copy","other"]{
            m.0.lock().unwrap().push((key.into(),Page{id:format!("doc-{key}"),version:1,slug:"topic".into(),title:key.into(),content:"示例".into(),..Default::default()}))
        }
        let svc=Services{reader:Box::new(m.clone()),memory:Box::new(m.clone()),cipher:WorkspaceCipher::from_root(&[42;32],None).unwrap().into(),retrieval:Box::new(m.clone()),reminders:Box::new(m.clone()),publisher:Box::new(m.clone())};

        let model=Model::default();
        model.pending.store(true,Ordering::SeqCst);
        let workers=Workers(Box::new(model.clone()));
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let mut inv=svc.write(&mut tx).await.unwrap();
        inv.source.compose_bot=Some("b".into());
        regroup::regroup(&mut tx,&svc,&workers,&mut inv,200).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(model.inbox.load(Ordering::SeqCst),1);
        let writer=crate::http::router(&[ROUTES],command_tests::app(db.wid,store.clone(),&m));
        let (code,res)=send(&writer,"owner","/create-page",json!({"book":"atlas-copy","title":"新增页面","slug":"just-added","content":"手动添加的内容"})).await;
        assert_eq!(code,200,"{res}");
        let id=string(&res["documentId"]);
        assert!(m.0.lock().unwrap().iter().any(|(b,p)|p.id==id&&b=="atlas-copy"));
        model.pending.store(false,Ordering::SeqCst);
        *model.ready.lock().unwrap()=Some(json!({"items":[],"projects":[{"name":"atlas","keys":["atlas","atlas-copy","other"]}]}));
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let mut inv=svc.write(&mut tx).await.unwrap();
        inv.source.compose_bot=Some("b".into());
        regroup::regroup(&mut tx,&svc,&workers,&mut inv,30200).await.unwrap();
        tx.commit().await.unwrap();
        let new_book=m.0.lock().unwrap().iter().find(|(_,p)|p.id==id).map(|(b,_)| b.clone()).unwrap();
        assert_eq!(model.lookups.load(Ordering::SeqCst),1);
        assert_eq!(new_book,"atlas-copy");
    }).await;
}

#[tokio::test]
async fn whole_book_delete_checks_members_before_removing_ten_thousand_projections() {
    isolated(|db| async move {
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at)
            VALUES(app.current_wid(),'atlas','w','local-owner','atlas','合成书','','workspace','active',1,1,1);
            INSERT INTO app.library_work(wid,kind,ref) SELECT app.current_wid(),'document','doc-'||n FROM generate_series(0,10000)n;
            INSERT INTO app.library_page_catalog SELECT app.current_wid(),'doc-'||n,'atlas','workspace',1,'{}' FROM generate_series(0,9999)n;
            INSERT INTO app.matter_vectors SELECT app.current_wid(),'doc-'||n,0,'demo',1,decode('0000803f','hex'),'a' FROM generate_series(0,10000)n;
            INSERT INTO app.document_chunks SELECT app.current_wid(),'doc-'||n,0,'',1,1,'test','a',1 FROM generate_series(0,9999)n").await;
        let m=Memory::default();
        m.0.lock().unwrap().extend((0..10000).map(|i|("atlas".into(),Page {
            id:format!("doc-{i}"),version:1,slug:format!("page-{i}"),..Default::default()
        })));
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        let inv=tx.library_projects(&m).await.unwrap();
        assert_eq!(inv.books[0].pages.len(),10000);
        tx.commit().await.unwrap();
        let body=json!({"book":"atlas","targetKind":"book","expectedVersion":1});
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        m.0.lock().unwrap()[10].1.version+=1;
        assert!(matches!(tx.library_edit(&inv,&m,Edit{op:"delete",body:&body,actor:"owner",at:100}).await, Err(CoreError::Conflict)));
        drop(tx);
        assert_eq!(m.0.lock().unwrap().len(),10000);
        m.0.lock().unwrap()[10].1.version-=1;
        let start=std::time::Instant::now();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        let deleted=tx.library_edit(&inv,&m,Edit{op:"delete",body:&body,actor:"owner",at:100}).await.unwrap();
        assert_eq!(deleted.http["count"],10000);
        tx.commit().await.unwrap();
        let elapsed=start.elapsed();
        eprintln!("D26 10000 locked headers with populated projections commit={elapsed:?}");
        assert!(elapsed<std::time::Duration::from_secs(2));
        let result:(String,i64,i64,i64,i64)=sqlx::query_as("SELECT status,
           (SELECT count(*) FROM app.library_work),(SELECT count(*) FROM app.library_page_catalog),
           (SELECT count(*) FROM app.matter_vectors),(SELECT count(*) FROM app.document_chunks)
           FROM app.kb_books WHERE id='atlas'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(result,("deleted".into(),1,0,1,0));
    }).await;
}

#[tokio::test]
async fn invalid_external_group_or_rejected_final_merge_ends_once() {
    isolated(|db| async move {
        let ctx = trusted(db.wid, "JOB", "/recovery").await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.matter_sorting(wid,id,since,failures,next_at) VALUES(app.current_wid(),1,100,0,0);
            INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
            SELECT app.current_wid(),k,'w','local-owner',k,'事项 · '||k,'','workspace','active',1,1,1,k FROM unnest(ARRAY['atlas','atlas-copy','other']) k").await;
        let memory=Memory::default();
        for key in ["atlas","atlas-copy","other"] {
            memory.0.lock().unwrap().push((key.into(),Page {
                id:key.into(),version:1,slug:"index".into(),title:key.into(),content:"示例".into(),..Default::default()
            }));
        }
        let model=Model::default();
        let workers=Workers(Box::new(model.clone()));
        let svc=command_tests::app(db.wid,store.clone(),&memory).service::<Services>().unwrap();
        for invalid in [true,false] {
            model.invalid.store(invalid,Ordering::SeqCst);
            memory.6.lock().unwrap().reject_merge=true;
            db.seed(&store,&ctx,&fence,"UPDATE app.matter_sorting SET done_at=NULL").await;
            for i in 0..2 {
                let mut tx=store.write(&ctx,&fence).await.unwrap();
                tx.ensure_library_settings().await.unwrap();
                let mut inv=tx.library_projects(&memory).await.unwrap();
                inv.source.compose_bot=Some("b".into());
                let more=regroup::regroup(&mut tx,&svc,&workers,&mut inv,300+i+10*i64::from(invalid)).await.unwrap();
                assert_eq!(more,i==0);
                tx.commit().await.unwrap();
            }
        }
        let codes:Vec<String>=sqlx::query_scalar("SELECT reason FROM app.library_rejections ORDER BY reason").fetch_all(&db.admin).await.unwrap();
        assert_eq!(codes,["invalid_result","merge_rejected"]);
        assert_eq!(model.model.load(Ordering::SeqCst),0);
        assert!(memory.1.lock().unwrap().is_empty());
    }).await;
}

#[tokio::test]
async fn twenty_thousand_project_pages_only_load_the_selected_book_in_the_writer() {
    isolated(|db| async move {
        let ctx = trusted(db.wid, "JOB", "/recovery").await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let memory = Memory::default();
        seed_projects(&db, &store, &ctx, &fence, &memory).await;
        let model = Model::default();
        let run = || Run {
            state: command_tests::app(db.wid, store.clone(), &memory)
                .with_service(Workers(Box::new(model.clone()))),
            context: ctx.clone(),
            fence: fence.clone(),
            phase: Phase::Recover,
            stop: CancellationToken::new(),
        };
        let mut longest = Duration::ZERO;
        for phase in ["stale", "dispatch", "pending", "apply"] {
            if phase == "apply" {
                *model.ready.lock().unwrap() =
                    Some(json!({"pages":(0..8).map(synthetic_page).collect::<Vec<_>>() }));
                db.seed(
                    &store,
                    &ctx,
                    &fence,
                    "UPDATE app.matter_state SET next_at=0",
                )
                .await;
            }
            let mut read = store.read(&ctx).await.unwrap();
            let revision = read.library_job_revision().await.unwrap();
            let plan = read.library_projects(&memory).await.unwrap();
            assert_eq!(plan.unloaded_projects.len(), 100);
            assert!(
                plan.books
                    .iter()
                    .flat_map(|b| &b.pages)
                    .all(|p| p.content.is_empty())
            );
            drop(read);
            if phase == "stale" {
                db.seed(
                    &store,
                    &ctx,
                    &fence,
                    "UPDATE app.kb_books SET cover='tech' WHERE id='repo'",
                )
                .await;
            }
            let (rows, batches) = {
                let f = memory.6.lock().unwrap();
                (f.page_rows, f.page_batches)
            };
            let job = run();
            let start = std::time::Instant::now();
            let wake = worker::matters_write(job, revision, plan)
                .await
                .unwrap()
                .unwrap();
            let elapsed = start.elapsed();
            longest = longest.max(elapsed);
            let f = memory.6.lock().unwrap();
            eprintln!(
                "D26 100x200 2048B {phase} writer={elapsed:?} D27 body rows={} requests={}",
                f.page_rows - rows,
                f.page_batches - batches
            );
            assert_eq!(
                f.page_rows - rows,
                if matches!(phase, "apply" | "dispatch") {
                    200
                } else {
                    0
                }
            );
            if phase == "stale" {
                assert!(wake > tokio::time::Instant::now() + Duration::from_secs(4));
                assert_eq!(model.inbox.load(Ordering::SeqCst), 0);
            }
        }
        eprintln!("D26 100x200 2048B longest write {longest:?}");
        assert_eq!(model.inbox.load(Ordering::SeqCst), 1);
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.matter_pages WHERE project_key='repo'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(count, 208);
    })
    .await;
}

#[tokio::test]
async fn loose_turn_ranking_uses_only_the_reader() {
    isolated(|db|async move{
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
            VALUES(app.current_wid(),'repo','w','local-owner','repo','事项 · repo','','workspace','active',1,1,1,'repo');
            INSERT INTO app.matter_pages VALUES(app.current_wid(),'id','repo','[]','',false,1,'[]','[]',1,'{}',1)").await;
        let m=Memory::default();
        m.6.lock().unwrap().require_read_search=true;
        let query=prompts::turn_query(&json!({"prompt":"采用试验数据"}));
        m.0.lock().unwrap().push(("repo".into(),Page{id:"id".into(),slug:"item".into(),version:1,title:"试验".into(),content:query,..Default::default()}));
        let model=Model{loose:true,..Default::default()};
        model.pending.store(true,Ordering::SeqCst);
        let state=command_tests::app(db.wid,store.clone(),&m).with_service(Workers(Box::new(model.clone())));
        let scheduler=JOBS.iter().find(|j|j.name=="library.matters").unwrap().run;
        scheduler(Run{state,context:ctx,fence,phase:Phase::Tick,stop:CancellationToken::new()}).await.unwrap();
        assert_eq!(model.inbox.load(Ordering::SeqCst),1);
        assert_eq!(m.6.lock().unwrap().page_rows,1);
    }).await
}

pub(super) async fn seed_projects(
    db: &core_store::postgres::fixture::Database,
    store: &core_store::postgres::PgStore,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    memory: &Memory,
) {
    db.seed(store,ctx,fence,"
          INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
          SELECT app.current_wid(),k,'w','local-owner',k,'事项 · '||k,'','workspace','active',1,1,1,k
          FROM (SELECT CASE WHEN i=0 THEN 'repo' ELSE 'repo-'||i END k FROM generate_series(0,99)i) s;").await;

    for start in (0..20000).step_by(1000) {
        db.seed(store,ctx,fence,&format!("INSERT INTO app.matter_pages
                SELECT app.current_wid(),'d'||i,CASE WHEN i<200 THEN 'repo' ELSE 'repo-'||(i/200) END,
                '[]','',false,1,'[]','[]',1,'{{}}',1 FROM generate_series({start},{})i",start+999)).await;
    }
    sqlx::raw_sql("ANALYZE app.kb_books; ANALYZE app.matter_pages")
        .execute(&db.admin)
        .await
        .unwrap();
    {
        let mut docs = memory.0.lock().unwrap();
        let mut f = memory.6.lock().unwrap();
        for i in 0..20_000 {
            let key = if i < 200 {
                "repo".into()
            } else {
                format!("repo-{}", i / 200)
            };
            let id = format!("d{i}");
            f.positions.insert(id.clone(), i);
            docs.push((
                key,
                Page {
                    id,
                    slug: format!("old-{i}"),
                    title: format!("合成标题{i}"),
                    version: 1,
                    content: "x".repeat(2048),
                    ..Default::default()
                },
            ));
        }
    }
}

#[tokio::test]
async fn mixed_scope_hidden_project_is_stable_until_it_becomes_visible() {
    isolated(|db|async move{
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
            VALUES(app.current_wid(),'a','w','local-owner','a','事项 · a','','workspace','active',1,1,1,'a')").await;
        let m=Memory::default();
        m.0.lock().unwrap().push(("a".into(),Page{id:"visible".into(),version:1,..Default::default()}));
        let mut read=store.read(&ctx).await.unwrap();
        let mixed=|mut h:Snapshot| {
            h.documents.push(Document{book_id:Some("a".into()),scope:"bot".into(),bot_id:Some("b".into()),bot_name:None,
                page:Page{id:"foreign".into(),version:1,..Default::default()}});
            h
        };
        let mut headers=mixed(m.catalog(&mut read).await.unwrap());
        let prior=mixed(m.catalog(&mut read).await.unwrap());
        let inv=read.library_inventory(prior,&WorkspaceCipher::from_root(&[42;32],None).unwrap()).await.unwrap();
        assert!(inv.source.hidden_books.contains("a"));
        drop(read);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        assert!(tx.library_changed_projects(&inv,&headers).await.unwrap().is_empty());
        headers.documents.pop();
        assert!(tx.library_changed_projects(&inv,&headers).await.unwrap().contains("a"));
    }).await
}
