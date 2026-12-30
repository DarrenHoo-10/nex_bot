use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};
mod automatic;
mod batch;
mod forget_pages;
pub(super) mod organizer_flow;
mod revision;
const BASE: &str = r#"
INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
INSERT INTO app.users VALUES(app.current_wid(),'fixture','active'),(app.current_wid(),'other','active');
INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','fixture','active'),(app.current_wid(),'a','fixture','active'),(app.current_wid(),'z','other','active');
INSERT INTO app.workspace_memory_settings(wid,id,enabled) VALUES(app.current_wid(),1,1);
INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES(app.current_wid(),'b',1,0);
INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at,access_level,version,summary)
 VALUES(app.current_wid(),'doc','personal','fixture','workspace','周报','doc',repeat('a',64),'{}','active',1,1,'L2',2,'sensitive');
INSERT INTO app.memory_content VALUES(app.current_wid(),'doc','secret body');
INSERT INTO app.memory_document_versions VALUES(app.current_wid(),'doc',1,'history','old',repeat('b',64));
INSERT INTO app.memory_vectors VALUES(app.current_wid(),'document','doc','v',1,'\x0000803f',repeat('b',64),0);
INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'a','fixture');
INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'chat','a','fixture','open');
INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at) VALUES(app.current_wid(),'chat','a','public','{}',0);
INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms) VALUES(app.current_wid(),'msg','a','fixture',1,'chat','user','message','source','周报',1);
INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
 SELECT app.current_wid(),k,'a',CASE WHEN k='f' THEN 'fact' ELSE 'topic' END,'敏感','周报',jsonb_build_array(jsonb_build_object('id','msg','hash',encode(sha256(convert_to('周报','UTF8')),'hex')))::text,1,1 FROM unnest(ARRAY['parent','t','f']) k;
INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary,owner,sensitivity,parent_id) VALUES
 (app.current_wid(),'parent','a','s','user','restricted',NULL),(app.current_wid(),'t','a','s','user','normal','parent');
INSERT INTO app.assistant_topic_evidence VALUES(app.current_wid(),'t','f',0);
"#;
#[tokio::test]
async fn visibility() {
    isolated(|db|async move{
    let store=db.store().await;
    let ctx=workspace(db.wid,1).0;
    let fence=ctx.claim(&store,&call()).await.unwrap();
    let seed=|sql|db.seed(&store,&ctx,&fence,sql);
    seed(BASE).await;
    let private=Reader{owner:"fixture",bot:"b",public:false,search_allowed:true};
    let group=Reader{public:true,..private.clone()};
    let filter=Filter{all:true,exact:true,model:Some(("v",1)),..Default::default()};
    let mut tx=store.read(&ctx).await.unwrap();
    assert_eq!(tx.library_materials("fixture").await.unwrap().1.len(),2);
    assert_eq!(tx.memory_rows(&private,Pool::Memory,&filter,20).await.unwrap().len(),3);
    assert!(tx.memory_rows(&group,Pool::Memory,&filter,20) .await.unwrap().is_empty());
    assert!(tx.memory_rows(&group,Pool::Document,&filter,20).await.unwrap()[0].vector.is_some());
    assert!(tx.memory_detail(&group,"doc",None).await.unwrap()["previous"].is_null());
    assert_eq!(tx.memory_detail(&Reader::owner("fixture"),"doc",None).await.unwrap()["previous"]["content"],"history");
    assert!(tx.memory_rows(&Reader::owner("other"),Pool::Document,&filter,20).await.is_err());
    assert!(db.other.read(&ctx).await.is_err());
    drop(tx);
    seed("INSERT INTO app.user_topic_access VALUES(app.current_wid(),'parent','*','reader','a','x','text',1);UPDATE app.memory_documents SET access_level='L3'").await;
    let mut tx=store.read(&ctx).await.unwrap();
    assert_eq!(tx.memory_rows(&group,Pool::Memory,&filter,20).await.unwrap().len(),3);
    assert!(tx.memory_rows(&group,Pool::Document,&filter,20).await.unwrap().is_empty());
    assert!(tx.memory_detail(&group,"doc",None).await.is_err());
    drop(tx);
    seed("INSERT INTO app.user_topic_access VALUES(app.current_wid(),'parent','b','none','a','x','text',2);UPDATE app.memory_documents SET status='deleted'").await;
    let mut tx=store.read(&ctx).await.unwrap();
    assert!(tx.memory_index(&private,None).await.unwrap().is_empty());
    assert!(tx.memory_detail(&Reader::owner("fixture"),"doc",None).await.is_err());
    drop(tx);
    seed("DELETE FROM app.user_topic_access;UPDATE app.message SET deleted_ms=2").await;
    assert!(store.read(&ctx).await.unwrap().memory_index(&private,None).await.unwrap().is_empty());
 }).await;
}

#[tokio::test]
async fn journal_receipts_match_the_generation_and_never_emit_twice() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, BASE).await;
        let mut v = json!({"botId":"a","documentId":"doc"});
        let plan = store
            .read(&ctx)
            .await
            .unwrap()
            .memory_preview("fixture", &v)
            .await
            .unwrap();
        v["revision"] = json!(plan.revision);
        let mut entry = JournalEntry { id: id(), plan };
        let cursor = || async {
            let mut read = store.read(&ctx).await.unwrap();
            sqlx::query_scalar::<_, i64>("SELECT cursor_value FROM app.sync_head")
                .fetch_one(read.connection())
                .await
                .unwrap()
        };
        for published in [false, true] {
            entry.id = id();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.prepare_memory_intent("fixture", &v, &entry, None, Some(&FixtureCleanup))
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let mut bad = entry.clone();
            bad.plan.revision.push('!');
            let mismatch = JournalResult::Published(std::slice::from_ref(&bad));
            assert!(matches!(
                store.register_result(&ctx, &fence, &mismatch).await,
                Err(CoreError::Conflict)
            ));
            let stale = JournalEntry {
                id: id(),
                plan: entry.plan.clone(),
            };
            assert!(matches!(
                store
                    .register_result(&ctx, &fence, &JournalResult::Unpublished(&stale))
                    .await,
                Err(CoreError::StaleFence)
            ));
            assert_eq!(
                store
                    .read(&ctx)
                    .await
                    .unwrap()
                    .memory_intents()
                    .await
                    .unwrap()
                    .len(),
                1
            );
            let positive = JournalResult::Published(std::slice::from_ref(&entry));
            let negative = JournalResult::Unpublished(&entry);
            let (actual, other) = if published {
                (&positive, &negative)
            } else {
                (&negative, &positive)
            };
            store.register_result(&ctx, &fence, actual).await.unwrap();
            let recorded = cursor().await;
            store.register_result(&ctx, &fence, actual).await.unwrap();
            assert!(matches!(
                store.register_result(&ctx, &fence, other).await,
                Err(CoreError::InputMismatch)
            ));
            assert!(matches!(
                store.register_result(&ctx, &fence, &mismatch).await,
                Err(CoreError::InputMismatch)
            ));
            assert_eq!(cursor().await, recorded);
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert_eq!(
                tx.pending_forget().await.unwrap().len(),
                usize::from(published)
            );
            if !published {
                assert!(matches!(
                    tx.queue_forget(&entry, None, Some(&FixtureCleanup)).await,
                    Err(CoreError::Conflict)
                ));
                tx.replay_memory_entry(&entry, None, Some(&FixtureCleanup))
                    .await
                    .unwrap();
                assert!(tx.pending_forget().await.unwrap().is_empty());
                assert!(matches!(
                    tx.replay_memory_entry(&bad, None, Some(&FixtureCleanup))
                        .await,
                    Err(CoreError::Conflict)
                ));
            }
            tx.commit().await.unwrap();
        }
    })
    .await;
}

#[tokio::test]
async fn journal_and_causal_closure() {
    isolated(|db|async move{
    use core_domain::legacy_crypto::WorkspaceCipher;
    let store=db.store().await; let ctx=workspace(db.wid,1).0;
    let fence=ctx.claim(&store,&call()).await.unwrap();
    db.seed(&store,&ctx,&fence,BASE).await;
    db.seed(&store,&ctx,&fence,"INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
      SELECT app.current_wid(),t,'a','fixture','chat','succeeded',1,3,2 FROM unnest(ARRAY['t1','t2']) t;
      INSERT INTO app.assistant_memory_uses VALUES(app.current_wid(),'t1','msg');
      INSERT INTO app.memory_task_dependencies VALUES(app.current_wid(),'t2','t1')").await;
    let data=json!({"botId":"a","query":"周报"});
    let p=store.read(&ctx).await.unwrap().memory_preview("fixture",&data).await.unwrap();
    assert_eq!(p.tasks,["t1","t2"]);assert_eq!(p.documents,["doc"]);
    let cipher=WorkspaceCipher::from_workspace_key(&[7;32]).unwrap();
    let encrypted=cipher.encrypt_json(&vec![JournalEntry{id:"j".into(),plan:p}]).unwrap();
    let mut tx=store.write(&ctx,&fence).await.unwrap();
    tx.import_forget_journal(&cipher,&encrypted,None,Some(&FixtureCleanup)).await.unwrap();
    tx.commit().await.unwrap();
    let reader=Reader{owner:"fixture",bot:"b",public:false,search_allowed:true};
    assert!(store.read(&ctx).await.unwrap().memory_index(&reader,None).await.unwrap().is_empty());
    let mut tx=store.write(&ctx,&fence).await.unwrap();
    assert_eq!(tx.pending_forget().await.unwrap(),["j"]);
    assert_eq!(tx.apply_forget("fixture","j",None,None).await.unwrap_err(),CoreError::MissingService);
    assert_eq!(tx.pending_forget().await.unwrap(),["j"]);
    for _ in 0..8{tx.defer_forget("j").await.unwrap();}
    sqlx::query("UPDATE app.memory_forget_retry SET due=0").execute(tx.connection()).await.unwrap();
    assert!(tx.pending_forget().await.unwrap().is_empty());
    tx.commit().await.unwrap();
    let mut read=store.read(&ctx).await.unwrap();
    let stats=read.memory_statistics("fixture",None,1,&core_domain::zone::Zone::parse("UTC").unwrap()).await.unwrap();
    assert_eq!(stats["pendingForget"][0]["attempts"],8);
    assert_eq!(stats["pendingForget"][0]["lastError"],"busy");
    assert_eq!(stats["pendingForget"][0]["phase"],"queued");
    assert_eq!(stats["pendingForget"][0]["paused"],true);
    assert!(stats["pendingForget"][0]["lastFailure"].is_number());
    drop(read);
    let mut tx=store.write(&ctx,&fence).await.unwrap();
    tx.save_memory_settings("fixture",&json!({"retryForgetId":"j"})).await.unwrap();
    assert_eq!(tx.pending_forget().await.unwrap(),["j"]);
    tx.commit().await.unwrap();
    complete_rule(&store,&ctx,&fence,"j").await;
    let mut tx=store.write(&ctx,&fence).await.unwrap();
    tx.import_forget_journal(&cipher,&encrypted,None,Some(&FixtureCleanup)).await.unwrap();
    assert!(tx.pending_forget().await.unwrap().is_empty());
    tx.commit().await.unwrap();
    let mut tx=store.read(&ctx).await.unwrap();
    assert!(tx.memory_index(&reader,None).await.unwrap().is_empty());
    assert!(tx.memory_detail(&Reader::owner("fixture"),"doc",None).await.is_err());
    let counts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.memory_forgotten_tasks),(SELECT count(*) FROM app.memory_vectors),(SELECT count(*) FROM app.memory_document_versions WHERE content<>'' OR title<>'[已遗忘]')").fetch_one(tx.connection()).await.unwrap();
    assert_eq!(counts,(2,0,0));
 }).await;
}

#[tokio::test]
async fn notes_versions_dedup_and_document_history() {
    isolated(|db|async move{
    let store=db.store().await;let ctx=workspace(db.wid,1).0;let fence=ctx.claim(&store,&call()).await.unwrap();
    db.seed(&store,&ctx,&fence,BASE).await;
    let create=||async{
      let mut tx=store.write(&ctx,&fence).await.unwrap();
      let note=tx.memory_note("fixture","create",&json!({"title":"项目","content":"周报正文","project":"x","tags":["周报"]}),false).await.unwrap();
      tx.commit().await.unwrap();note
    };
    let (first,second)=tokio::join!(create(),create());
    assert_ne!(first["created"],second["created"]);assert_eq!(first["item"]["id"],second["item"]["id"]);
    let mut tx=store.write(&ctx,&fence).await.unwrap();
    let key=first["item"]["id"].clone();
    let result=tx.memory_note("fixture","update",&json!({"id":key,"content":"调整后的周报","expectedVersion":1,"supersede":true}),false).await.unwrap();
    assert_eq!(result["supersededId"],key);
    let doc=tx.memory_document_write("fixture",&json!({"botId":"a","title":"档案","content":"私人信息","scope":"workspace","accessLevel":"L3"}),None).await.unwrap();
    let id=string(&doc,"documentId");
    tx.memory_document_write("fixture",&json!({"botId":"a","documentId":id,"title":"新档案","content":"第二版","expectedVersion":1}),None).await.unwrap();
    tx.commit().await.unwrap();
    let reader=Reader::owner("fixture");
    let mut tx=store.read(&ctx).await.unwrap();
    let hits=tx.memory_rows(&reader,Pool::Note,&Filter{project:Some("x"),query:Some("周报"),..Default::default()},20).await.unwrap();
    assert_eq!(hits.len(),1);
    assert_eq!(tx.memory_detail(&reader,id,Some(1)).await.unwrap()["previous"]["content"],"私人信息");
    assert_eq!(tx.superseded_count("fixture").await.unwrap(),1);
    assert!(tx.memory_rows(&reader,Pool::Note,&Filter{project:Some("y"),..Default::default()},20).await.unwrap().is_empty());
    assert!(!json!(tx.memory_index(&reader,Some("x")).await.unwrap()).to_string().contains("调整后的周报"));
    assert_eq!(tx.memory_rows(&reader,Pool::Document,&Filter{query:Some("周报"),..Default::default()},20).await.unwrap().len(),1);
    drop(tx);
    let mut tx=store.write(&ctx,&fence).await.unwrap();
    let forgotten=tx.memory_note_checked("fixture","forget",&json!({"id":result["item"]["id"],"expectedVersion":1}),false,Some(&FixtureCleanup)).await.unwrap();
    assert_eq!(forgotten["count"],2);
    tx.memory_document_delete("fixture",id,2).await.unwrap();
    assert!(tx.remove_automatic("fixture","personal:f",None,false).await.is_err());
    tx.remove_automatic("fixture","personal:f",None,true).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx=store.read(&ctx).await.unwrap();
    assert!(tx.memory_detail(&reader,id,None).await.is_err());
    assert_eq!(tx.superseded_count("fixture").await.unwrap(),0);
    assert!(tx.memory_rows(&reader,Pool::Note,&Filter{all:true,..Default::default()},10).await.unwrap().is_empty());
    let old:i64=sqlx::query_scalar("SELECT count(*) FROM app.workspace_memory_versions WHERE content<>''").fetch_one(tx.connection()).await.unwrap();
    assert_eq!(old,0);
    let reader=Reader{owner:"fixture",bot:"b",search_allowed:true,public:false};
    assert!(tx.memory_rows(&reader,Pool::Memory,&Filter::default(),20).await.unwrap().is_empty());
 }).await;
}

pub(super) struct Inbox;
impl MemoryPorts<PgRead, PgWrite> for Inbox {
    fn finance<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn allowed<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn reflect<'a>(&'a self, _: &'a str, _: &'a str, _: Vec<Value>) -> Reply<'a, Value> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn submit<'a>(&'a self, _: &'a mut PgWrite, w: &'a Work) -> Reply<'a, ()> {
        Box::pin(async move {
            if w.organizer.as_deref() == Some("uncertain") {
                return Err(CoreError::UnknownEffect);
            }
            if w.organizer.is_some() {
                return Err(CoreError::NotFound);
            }
            if matches!(
                w.kind.as_str(),
                "topic"
                    | "topic-correction"
                    | "migrate"
                    | "message-deletion"
                    | "classes-v1"
                    | "dedupe-v1"
            ) {
                assert!(w.input[0]["id"].is_string());
                return Ok(());
            }
            if w.kind == "episode" {
                assert_eq!(w.input.as_array().unwrap().len(), 1);
                assert_eq!(w.input[0]["id"], "msg");
                assert!(w.input[0].get("requestId").is_none());
                assert!(w.input[0].get("scannedThrough").is_none());
                return Ok(());
            }
            assert_eq!(w.kind, "retain");
            assert_eq!(w.input[0]["id"], "msg");
            Ok(())
        })
    }
}
#[tokio::test]
async fn only_one_work_receipt_survives_restart() {
    isolated(|db|async move{
    let store=db.store().await;let ctx=workspace(db.wid,1).0;let fence=ctx.claim(&store,&call()).await.unwrap();
    db.seed(&store,&ctx,&fence,BASE).await;
    db.seed(&store,&ctx,&fence,"INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'ext','fixture','active'); INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at) VALUES(app.current_wid(),'ext','muse',repeat('e',64),1,1); UPDATE app.workspace_memory_settings SET organizer_bot_id='ext'; INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES(app.current_wid(),'a',1,1)").await;
    let mut tx=store.write(&ctx,&fence).await.unwrap();
    let due=tx.memory_due("fixture").await.unwrap();
    assert_eq!(tx.memory_batch("fixture",&Inbox,&due,&due,&Default::default()).await.unwrap(),1);
    tx.commit().await.unwrap();
    let mut tx=store.write(&ctx,&fence).await.unwrap();
    assert!(!tx.memory_schedule("fixture","a",&Inbox).await.unwrap());
    let key:String=sqlx::query_scalar("SELECT id FROM app.memory_work WHERE bot_id='a'").fetch_one(tx.connection()).await.unwrap();
    let output=json!({"items":[{"title":"周报","content":"固定周报","sources":["msg"]}]});
    assert!(tx.memory_complete("fixture",&key,&output,&Inbox).await.unwrap());
    assert!(!tx.memory_complete("fixture",&key,&output,&Inbox).await.unwrap());
    tx.commit().await.unwrap();
    let reader=Reader{owner:"fixture",bot:"a",public:false,search_allowed:true};
    let mut tx=store.read(&ctx).await.unwrap();
    assert_eq!(tx.memory_rows(&reader,Pool::Memory,&Filter::default(),10).await.unwrap().iter().filter(|v|v.content=="固定周报").count(),1);
 }).await;
}

#[tokio::test]
async fn settings_and_task_scope() {
    isolated(|db|async move{
   let store=db.store().await;let ctx=workspace(db.wid,1).0;let fence=ctx.claim(&store,&call()).await.unwrap();
   db.seed(&store,&ctx,&fence,BASE).await;
   db.seed(&store,&ctx,&fence,"INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
     VALUES(app.current_wid(),'active','a','fixture','chat','running',1,20)").await;
   let mut tx=store.write(&ctx,&fence).await.unwrap();
   tx.save_memory_settings("fixture",&json!({"version":0,"enabled":true})).await.unwrap();
   let input=json!({"kind":"embedding","model":"fake","baseUrl":"http://localhost","version":0,"enabled":true,"dimensions":2});
   let cipher=core_domain::legacy_crypto::WorkspaceCipher::from_workspace_key(&[3;32]).unwrap();
   tx.save_memory_config("fixture",&input,Some(&cipher),Some("test-only")).await.unwrap();
   let view=tx.save_memory_core("fixture",&json!({"botId":"a","version":0,"about":["关于用户"],"topics":[{"title":"周报","line":"索引","ref":"memory:doc"}]})).await.unwrap();
   assert_eq!(view["bot"]["version"],1);
   tx.memory_consume("active",&["doc".to_owned()]).await.unwrap();
   tx.commit().await.unwrap();
   let mut tx=store.read(&ctx).await.unwrap();
   let reader=tx.task_memory_reader("fixture","a","active",true).await.unwrap();
   assert!(reader.public);
   assert!(tx.task_memory_reader("fixture","b","active",true).await.is_err());
   assert_eq!(tx.memory_config("fixture","embedding",Some(&cipher)).await.unwrap().unwrap().1.as_deref(),Some("test-only"));
   assert_eq!(tx.memory_monitor("fixture","a").await.unwrap()["pending"],0);
 }).await;
}
// Keep the original 250-row workload, including all source triggers.
const NOTE_SEED_BATCH: usize = 250;

#[tokio::test]
async fn thirty_thousand_notes() {
    isolated(|db|async move{
   let store=db.store().await;let ctx=workspace(db.wid,1).0;let fence=ctx.claim(&store,&call()).await.unwrap();
   db.seed(&store,&ctx,&fence,BASE).await;
   let start_seed=std::time::Instant::now();
   for start in (1..=30000).step_by(NOTE_SEED_BATCH){
   if (start-1)%500==0 {store.renew(&ctx,&fence).await.unwrap();}
   db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,kind,title,content,content_hash,created_at,updated_at)
    SELECT app.current_wid(),i::text,'personal','fixture','workspace','fact','记录',CASE WHEN i=27 THEN '晴天' ELSE '历史' END,repeat('0',64),i,i FROM generate_series({start},{}) i",start+NOTE_SEED_BATCH-1)).await;
   }
   eprintln!("D27 seed 30k: {:?}",start_seed.elapsed());
   sqlx::query("ANALYZE app.memory_posting,app.workspace_memories").execute(&db.admin).await.unwrap();
   let mut tx=store.read(&ctx).await.unwrap();
   let plan:Vec<String>=sqlx::query_scalar("EXPLAIN (ANALYZE, COSTS OFF) SELECT id FROM app.workspace_memories WHERE wid=app.current_wid() AND owner_user_id='fixture' AND status='active' AND id IN (SELECT ref FROM app.memory_posting WHERE wid=app.current_wid() AND kind='workspace_memory' AND gram=ANY(ARRAY['晴天'])) ORDER BY updated_at DESC,id LIMIT 50").fetch_all(tx.connection()).await.unwrap();
   for line in plan.iter().filter(|line|line.contains("Scan")||line.contains("Execution Time")){eprintln!("{line}");}
   assert!(plan.iter().any(|l|l.contains("memory_posting_pkey")));
   assert!(plan.iter().any(|l|l.contains("workspace_memories_pkey")));
   drop(tx);
   let mut timings=Vec::new();
   let mut peak=0;
   for _ in 0..112{
   let begin=std::time::Instant::now();
   let mut tx=store.read(&ctx).await.unwrap();
   let before=automatic::scans(&mut tx).await;
   let result=tx.memory_rows(&Reader::owner("fixture"),Pool::Note,&Filter{query:Some("晴天"),unified:true,..Default::default()},50).await.unwrap();
   assert_eq!(result.len(),1);assert_eq!(result[0].id,"27");
   timings.push(begin.elapsed());
   peak=peak.max(automatic::scans(&mut tx).await-before);
   }
   timings.sort();
   eprintln!("D27 30k notes / 112 memory_rows calls incl. tx: median {:?}, p95 {:?}, max {:?}, peak scanned {peak}",timings[55],timings[106],timings[111]);
   assert!(timings[111]<std::time::Duration::from_secs(2));
   assert!(peak>0 && peak<1000,"read {peak} rows for one note");
 }).await;
}

#[tokio::test]
async fn embedding_registration_is_exact_after_races_and_revocation() {
    isolated(|db| async move {
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        let reader=Reader::owner("fixture");
        let row=store.read(&ctx).await.unwrap().memory_rows(&reader,Pool::Document,
            &Filter{ids:&["doc".into()],exact:true,..Default::default()},1).await.unwrap().pop().unwrap();
        let attempt=Uuid::new_v4();
        let rows=[(row.clone(),Vector{model:"test".into(),values:vec![1.,0.]})];
        let changed=[(row,Vector{model:"test".into(),values:vec![0.,1.]})];
        let one=EmbeddingResult::new(attempt,&reader,0,&rows).unwrap();
        let other=EmbeddingResult::new(attempt,&reader,0,&changed).unwrap();
        let second=EmbeddingResult::new(Uuid::new_v4(),&reader,0,&changed).unwrap();
        let cursor=||async {
            let mut read=store.read(&ctx).await.unwrap();
            sqlx::query_scalar::<_,i64>("SELECT cursor_value FROM app.sync_head")
                .fetch_one(read.connection()).await.unwrap()
        };
        assert_eq!(store.register_result(&ctx,&fence,&one).await.unwrap(),1);
        let first=cursor().await;
        assert_eq!(store.register_result(&ctx,&fence,&one).await.unwrap(),1);
        assert!(matches!(store.register_result(&ctx,&fence,&other).await,Err(CoreError::InputMismatch)));
        assert_eq!(cursor().await,first);
        assert_eq!(store.register_result(&ctx,&fence,&second).await.unwrap(),0);
        let mut read=store.read(&ctx).await.unwrap();
        let bytes: Vec<u8>=sqlx::query_scalar("SELECT vector FROM app.memory_vectors WHERE ref_id='doc'")
            .fetch_one(read.connection()).await.unwrap();
        assert_eq!(bytes,[1_f32.to_le_bytes(),0_f32.to_le_bytes()].concat());
        drop(read);
        db.seed(&store,&ctx,&fence,"DELETE FROM app.memory_vectors; UPDATE app.memory_documents SET status='deleted' WHERE id='doc'").await;
        let stale=EmbeddingResult::new(Uuid::new_v4(),&reader,0,&rows).unwrap();
        assert_eq!(store.register_result(&ctx,&fence,&one).await.unwrap(),1);
        assert_eq!(store.register_result(&ctx,&fence,&second).await.unwrap(),0);
        assert_eq!(store.register_result(&ctx,&fence,&stale).await.unwrap(),0);
        let mut read=store.read(&ctx).await.unwrap();
        let total:i64=sqlx::query_scalar("SELECT count(*) FROM app.memory_vectors")
            .fetch_one(read.connection()).await.unwrap();
        assert_eq!(total,0);
    }).await;
}

#[tokio::test]
async fn mirror_cleanup_and_stale_embedding() {
    isolated(|db|async move{
    let store=db.store().await;let ctx=workspace(db.wid,1).0;let fence=ctx.claim(&store,&call()).await.unwrap();
    db.seed(&store,&ctx,&fence,BASE).await;
    let mut tx=store.write(&ctx,&fence).await.unwrap();
    tx.memory_document_write("fixture",&json!({"botId":"a","documentId":"nexagent-a2","title":"摘要","scope":"workspace","content":"- 2026-12-01 · 旧记录（出处）\n- 2026-12-01 · 旧记录也有后缀"}),None).await.unwrap();
    let note=tx.memory_note("fixture","create",&json!({"title":"主题","content":"旧记录","sourceRef":"doc:nexagent-a2:v1"}),true).await.unwrap();
    let key=string(&note["item"],"id");
    let reader=Reader::owner("fixture");
    let row=tx.memory_rows(&reader,Pool::Note,&Filter{ids:&[key.to_owned()],..Default::default()},1).await.unwrap().pop().unwrap();
    let vector=Vector{model:"synthetic".into(),values:vec![0.,1.]};
    assert!(tx.store_embedding(&reader,&row,&vector,0).await.unwrap());
    tx.memory_note_checked("fixture","forget",&json!({"id":key}),true,Some(&FixtureCleanup)).await.unwrap();
    assert!(!tx.store_embedding(&reader,&row,&vector,0).await.unwrap());
    tx.commit().await.unwrap();
    let mut tx=store.read(&ctx).await.unwrap();
    let detail=tx.memory_detail(&reader,"nexagent-a2",None).await.unwrap();
    assert_eq!(detail["content"],"- 2026-12-01 · 旧记录也有后缀");
    assert_eq!(detail["previous"]["content"],detail["content"]);
    assert!(tx.device_note("fixture",key).await.is_err());
    assert!(tx.memory_rows(&reader,Pool::Document,&Filter{unified:true,query:Some("后缀"),..Default::default()},50).await.unwrap().is_empty());
 }).await;
}

#[tokio::test]
async fn bot_scope_triggers_are_unique_and_count_each_inserted_and_deleted_row() {
    isolated(|db| async move {
        for table in ["memory_documents", "assistant_memories", "assistant_topics"] {
            // pg_trigger.tgtype is a bit mask: AFTER STATEMENT INSERT=4,
            // DELETE=8 and AFTER ROW UPDATE=16|1. Count duplicate hooks even
            // if a new migration gives the extra trigger a different name.
            let shape: (i64, i64, i64, i64) = sqlx::query_as(
                "SELECT count(*),
                 count(*) FILTER (WHERE tgname='bot_scope_insert' AND tgtype=4
                    AND tgnewtable='scope_rows' AND tgoldtable IS NULL AND enabled),
                 count(*) FILTER (WHERE tgname='bot_scope_delete' AND tgtype=8
                    AND tgoldtable='scope_rows' AND tgnewtable IS NULL AND enabled),
                 count(*) FILTER (WHERE tgname='bot_scope_changed' AND tgtype=17
                    AND tgoldtable IS NULL AND tgnewtable IS NULL AND enabled)
                 FROM (SELECT *, tgenabled IN ('O','A') AND tgfoid='app.bump_bot_scope()'::regprocedure AS enabled
                    FROM pg_catalog.pg_trigger
                    WHERE tgrelid=to_regclass('app.'||$1::text) AND NOT tgisinternal
                      AND (tgfoid='app.bump_bot_scope()'::regprocedure OR starts_with(tgname::text,'bot_scope_'))) hooks"
            ).bind(table).fetch_one(&db.admin).await.unwrap();
            assert_eq!(shape,(3,1,1,1),"{table}");
        }
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        let mut tx = store.write(&ctx,&fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let revision = "SELECT revision FROM app.bot_lifecycle_revisions WHERE bot_id='a'";
        let mut expected: i64 = sqlx::query_scalar(revision).fetch_one(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();
        for statement in [
            "INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,bot_id,title,storage_key,content_hash,source_json,status,created_at,updated_at)
                SELECT app.current_wid(),k,'personal','fixture','bot','a',k,k,repeat('a',64),'{}','active',1,1 FROM unnest(ARRAY['scope1','scope2']) k",
            "INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
                SELECT app.current_wid(),k,'a','topic',k,k,'[]',1,1 FROM unnest(ARRAY['scope1','scope2']) k",
            "INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary)
                SELECT app.current_wid(),k,'a',k FROM unnest(ARRAY['scope1','scope2']) k",
            "DELETE FROM app.assistant_topics WHERE topic_id IN ('scope1','scope2')",
            "DELETE FROM app.assistant_memories WHERE id IN ('scope1','scope2')",
            "DELETE FROM app.memory_documents WHERE id IN ('scope1','scope2')",
        ] {
            // D06 applies the aggregated delta through a deferred trigger.
            // Check every individual statement across its commit boundary.
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
            let result=sqlx::query(statement).execute(tx.connection()).await.unwrap();
            assert_eq!(result.rows_affected(),2);
            tx.commit().await.unwrap();
            expected+=2;
            let mut read=store.read(&ctx).await.unwrap();
            let current:i64=sqlx::query_scalar(revision).fetch_one(read.connection()).await.unwrap();
            assert_eq!(current,expected,"{statement}");
        }
    }).await;
}

#[tokio::test]
async fn bot_preview_revision_tracks_memory_writes_once_per_bot() {
    isolated(|db| async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        let revisions=||async{
            let mut tx=store.read(&ctx).await.unwrap();
            sqlx::query_as::<_,(i64,i64)>("SELECT coalesce(max(revision) FILTER(WHERE bot_id='a'),0),coalesce(max(revision) FILTER(WHERE bot_id='b'),0) FROM app.bot_lifecycle_revisions").fetch_one(tx.connection()).await.unwrap()
        };
        // D26 may perform a second, real write to invalidate the generated
        // summary. Isolate the scope change whose revision we are measuring.
        db.seed(&store,&ctx,&fence,"UPDATE app.memory_documents SET summary='' WHERE id='doc'").await;
        let (a,b)=revisions().await;
        db.seed(&store,&ctx,&fence,"UPDATE app.memory_documents SET scope='bot',bot_id='a' WHERE id='doc'").await;
        assert_eq!(revisions().await,(a+1,b));
        db.seed(&store,&ctx,&fence,"UPDATE app.memory_documents SET bot_id='b' WHERE id='doc'").await;
        assert_eq!(revisions().await,(a+2,b+1));
        db.seed(&store,&ctx,&fence,"UPDATE app.assistant_topics SET summary='new' WHERE topic_id='t'; UPDATE app.assistant_memories SET title='new' WHERE id='f'").await;
        assert_eq!(revisions().await,(a+4,b+1));
    }).await;
}

// A small plan may still yield on a busy test machine. Assert the
// checkpoint for each transaction and require a real terminal result.
async fn complete_rule(
    store: &crate::postgres::PgStore,
    ctx: &core_domain::access::WorkspaceContext,
    fence: &core_domain::access::WriteFence,
    id: &str,
) {
    let mut read = store.read(ctx).await.unwrap();
    let start: i64 = sqlx::query_scalar(
        "SELECT coalesce((SELECT pages FROM app.memory_erasure_progress WHERE rule_id=$1),0)",
    )
    .bind(id)
    .fetch_one(read.connection())
    .await
    .unwrap();
    drop(read);
    for page in start + 1..=start + 12 {
        let mut tx = store.write(ctx, fence).await.unwrap();
        let state = tx
            .apply_forget("fixture", id, None, Some(&FixtureCleanup))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        if state["status"] == "completed" {
            return;
        }
        assert_eq!(state["status"], "cleaning");
        assert_eq!(state["pages"], page);
    }
    panic!("small rule did not converge");
}

pub(super) struct FixtureCleanup;
impl ForgetHooks<PgWrite> for FixtureCleanup {
    // Synthetic D07 for store fixtures, including orphan tasks from a
    // historical journal. Service integration exercises the real port.
    fn revoke_chat<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        scope: ChatScope<'a>,
        _: Option<&'a crate::domains::conversations::Services>,
    ) -> Reply<'a, Option<String>> {
        Box::pin(async move {
            let key = id();
            exec!(
                tx,
                "INSERT INTO app.memory_forgotten_tasks(wid,task_id)
              SELECT app.current_wid(),unnest($1::text[]) ON CONFLICT DO NOTHING",
                scope.tasks
            );
            exec!(
                tx,
                "DELETE FROM app.conversation_handovers WHERE conversation_id=ANY($1)",
                scope.conversations
            );
            exec!(
                tx,
                "UPDATE app.message SET content='[已遗忘]' WHERE id=ANY($1)",
                scope.messages
            );
            exec!(tx,"INSERT INTO app.message_deletion_jobs(wid,id,bot_id,message_ids,created_at,completed_at)
              VALUES(app.current_wid(),$1,$2,$3,1,2)",&key,scope.bot,json!(scope.messages).to_string());
            Ok(Some(key))
        })
    }
    fn redact_page<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        page: ForgetPage<'a>,
    ) -> Reply<'a, ForgetBatch> {
        Box::pin(async move {
            match page.stage {
                ForgetStage::RoutineReceipts | ForgetStage::JobReceipts => {
                    let table = if page.stage == ForgetStage::JobReceipts {
                        "job_tool_receipts"
                    } else {
                        "routine_tool_receipts"
                    };
                    let count: i64 = val!(
                        tx,
                        &format!(
                            "SELECT count(*) FROM app.{table} r JOIN app.tool_calls c ON c.id=r.call_id WHERE c.task_id=ANY($1)"
                        ),
                        &page.plan.tasks
                    );
                    assert_eq!(count, 0);
                }
                ForgetStage::Related => {
                    assert!(
                        page.plan
                            .kb_books
                            .iter()
                            .all(|k| k == "empty" || k == "book")
                    );
                    let wid: Uuid = val!(tx, "SELECT app.current_wid()");
                    assert_eq!(tx.context().wid(), wid);
                }
            }
            Ok(ForgetBatch {
                affected: 0,
                next: None,
            })
        })
    }
    fn verify_forget<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a ForgetPlan,
    ) -> Reply<'a, bool> {
        Box::pin(async { Ok(true) })
    }
}

#[tokio::test]
async fn pending_plan_hides_only_affected_rows_and_mirrors() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, BASE).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let visible = tx
            .memory_document_write(
                "fixture",
                &json!({"botId":"b","scope":"workspace","title":"无关","content":"保留"}),
                None,
            )
            .await
            .unwrap();
        let note = tx
            .memory_note(
                "fixture",
                "create",
                &json!({"content":"镜像","sourceRef":"doc:doc:s"}),
                true,
            )
            .await
            .unwrap();
        tx.memory_note("fixture", "create", &json!({"content":"独立笔记"}), true)
            .await
            .unwrap();
        let p = ForgetPlan {
            documents: vec!["doc".into()],
            messages: vec!["msg".into()],
            ..Default::default()
        };
        tx.queue_forget(
            &JournalEntry {
                id: "blocked".into(),
                plan: p,
            },
            None,
            Some(&FixtureCleanup),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let r = Reader {
            owner: "fixture",
            bot: "b",
            public: false,
            search_allowed: true,
        };
        let mut tx = store.read(&ctx).await.unwrap();
        assert!(tx.memory_detail(&r, "doc", None).await.is_err());
        assert!(
            tx.memory_detail(&r, string(&visible, "documentId"), None)
                .await
                .is_ok()
        );
        assert!(
            tx.device_note("fixture", string(&note["item"], "id"))
                .await
                .is_err()
        );
        assert!(
            tx.memory_rows(
                &r,
                Pool::Memory,
                &Filter {
                    exact: true,
                    ..Default::default()
                },
                10
            )
            .await
            .unwrap()
            .is_empty()
        );
        let headers = tx.memory_index(&r, None).await.unwrap();
        assert_eq!(headers.len(), 2);
        assert!(headers.iter().any(|v| v["title"] == "无关"));
        assert!(headers.iter().any(|v| v["title"] == "独立笔记"));
    })
    .await;
}

#[tokio::test]
async fn ambiguous_inbox_delivery_does_not_start_a_second_worker() {
    isolated(|db|async move{
    let store=db.store().await;let ctx=workspace(db.wid,1).0;let fence=ctx.claim(&store,&call()).await.unwrap();
    db.seed(&store,&ctx,&fence,BASE).await;
    db.seed(&store,&ctx,&fence,"INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'uncertain','fixture','active'); INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at) VALUES(app.current_wid(),'uncertain','muse',repeat('e',64),1,1); UPDATE app.workspace_memory_settings SET organizer_bot_id='uncertain'; INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES(app.current_wid(),'a',1,1)").await;
    let mut tx=store.write(&ctx,&fence).await.unwrap();
    assert!(tx.memory_schedule("fixture","a",&Inbox).await.unwrap());
    tx.commit().await.unwrap();
    let mut tx=store.write(&ctx,&fence).await.unwrap();
    let key:String=sqlx::query_scalar("SELECT id FROM app.memory_work WHERE uncertain AND organizer='uncertain'").fetch_one(tx.connection()).await.unwrap();
    assert!(!tx.memory_complete("fixture",&key,&json!({"unknown":true}),&Inbox).await.unwrap());
    assert!(!tx.memory_schedule("fixture","a",&Inbox).await.unwrap());
    assert!(!tx.memory_complete("fixture",&key,&json!({"failed":true}),&Inbox).await.unwrap());
    let next:String=sqlx::query_scalar("SELECT id FROM app.memory_work WHERE organizer IS NULL AND NOT uncertain").fetch_one(tx.connection()).await.unwrap();
    assert_ne!(key,next);
    assert!(!tx.memory_complete("fixture",&key,&json!({"failed":true}),&Inbox).await.unwrap());
    assert!(tx.memory_complete("fixture",&next,&json!({"items":[]}),&Inbox).await.unwrap());
    sqlx::query("UPDATE app.assistant_memory_settings SET cursor_seq=0 WHERE bot_id='a'").execute(tx.connection()).await.unwrap();
    assert!(tx.memory_schedule("fixture","a",&Inbox).await.unwrap());
    let close:String=sqlx::query_scalar("SELECT id FROM app.memory_work WHERE uncertain").fetch_one(tx.connection()).await.unwrap();
    tx.save_memory_settings("fixture",&json!({"closeWorkId":close})).await.unwrap();
    assert!(!tx.memory_complete("fixture",&close,&json!({"failed":true}),&Inbox).await.unwrap());
    assert!(!tx.memory_schedule("fixture","a",&Inbox).await.unwrap());
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.memory_changes WHERE action='memory.closed-unknown'").fetch_one(tx.connection()).await.unwrap();
    assert_eq!(count,1);
    let paused=tx.memory_monitor("fixture","a").await.unwrap();
    assert_eq!(paused["settings"]["paused"],true);
    assert_eq!(paused["settings"]["next_attempt"],9_007_199_254_740_991i64);
    let version=tx.memory_settings("fixture").await.unwrap()["version"].clone();
    sqlx::query("INSERT INTO app.memory_work(wid,id,bot_id,kind,source_ids,source_hash,config_version,last_seq,created_at)
        VALUES(app.current_wid(),'other-work','b','retain','{}','unchanged',1,0,0)").execute(tx.connection()).await.unwrap();
    tx.save_memory_settings("fixture",&json!({"resumeBotId":"a"})).await.unwrap();
    assert_eq!(tx.memory_settings("fixture").await.unwrap()["version"],version);
    let active=tx.memory_monitor("fixture","a").await.unwrap();
    assert_eq!(active["settings"]["paused"],false);
    assert_eq!(active["settings"]["next_attempt"],0);
    assert!(active["settings"]["last_error"].is_null());
    assert!(tx.memory_schedule("fixture","a",&Inbox).await.unwrap());
    let other:String=sqlx::query_scalar("SELECT id FROM app.memory_work WHERE bot_id='b'").fetch_one(tx.connection()).await.unwrap();
    assert_eq!(other,"other-work");
    tx.commit().await.unwrap();
 }).await;
}

struct Gate(bool);
impl LibraryGate for Gate {
    fn verify(&self, _: &core_domain::access::WorkspaceContext) -> Result<LibraryGrant> {
        Ok(LibraryGrant {
            owner: "fixture".into(),
            public_group: false,
            finance: self.0,
        })
    }
}
#[tokio::test]
async fn library_note_headers_and_single_input_recheck_current_access() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,r#"UPDATE app.memory_documents SET source_json='{"origin":"manual","raw":"private provenance"}' WHERE id='doc';
            INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,project_key,kind,title,content,tags_json,source_ref,sensitivity,status,version,content_hash,created_at,updated_at)
              SELECT app.current_wid(),k,'personal',CASE WHEN k='foreign' THEN 'other' ELSE 'fixture' END,
                'project','repo','fact','标题',E'首行\r\n第二行','[" 别名 ","别名","",42,"标签"]',
                CASE WHEN k='sourced' THEN 'doc:doc:v2' ELSE '' END,
                CASE WHEN k='restricted' THEN 'restricted' ELSE 'normal' END,
                CASE WHEN k='deleted' THEN 'deleted' ELSE 'active' END,7,repeat('a',64),1,2
              FROM unnest(ARRAY['sourced','foreign','deleted','restricted','plain']) k"#).await;
        let bridge=LibraryBridge{wid:db.wid,gate:std::sync::Arc::new(Gate(false))};
        let mut read=store.read(&ctx).await.unwrap();
        let catalog=bridge.catalog(&mut read).await.unwrap().source;
        assert_eq!(catalog.notes.len(),3);
        assert!(catalog.notes.iter().all(|n| n["project_key"]=="repo" && n.get("content").is_none() && n.get("source_ref").is_none()));
        assert!(catalog.materials.is_empty());
        assert!(catalog.documents[0].page.content.is_empty());
        assert!(catalog.documents[0].page.source.get("raw").is_none());
        assert_eq!(catalog.documents[0].page.source["origin"],"manual");
        let input=bridge.note_index_input(&mut read,"sourced").await.unwrap().unwrap();
        assert_eq!((input.id.as_str(),input.version,input.title.as_str(),input.sensitivity.as_str()),("sourced",7,"标题","normal"));
        assert_eq!(input.first_line,"首行");
        assert_eq!(input.aliases,["别名","标签"]);
        for id in ["foreign","deleted","missing","restricted"]{
            assert!(bridge.note_index_input(&mut read,id).await.unwrap().is_none());
        }
        for denied in [LibraryBridge{wid:Uuid::new_v4(),gate:bridge.gate.clone()},LibraryBridge{wid:db.wid,gate:std::sync::Arc::new(Gate(true))}]{
            assert!(denied.note_index_input(&mut read,"sourced").await.unwrap().is_none());
        }
        drop(read);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        assert!(bridge.note_index_input(&mut tx,"sourced").await.unwrap().is_some());
        sqlx::query("UPDATE app.memory_documents SET status='deleted' WHERE id='doc'").execute(tx.connection()).await.unwrap();
        tx.queue_forget(&JournalEntry{id:"note".into(),plan:ForgetPlan{workspace_memories:vec!["plain".into()],..Default::default()}},None,Some(&FixtureCleanup)).await.unwrap();
        for id in ["sourced","plain"]{assert!(bridge.note_index_input(&mut tx,id).await.unwrap().is_none());}
        assert_eq!(bridge.catalog(&mut tx).await.unwrap().source.notes.len(),1);
        tx.commit().await.unwrap();
        let mut read=store.read(&ctx).await.unwrap();
        assert_eq!(bridge.catalog(&mut read).await.unwrap().source.notes.len(),1);
        for id in ["sourced","plain"]{assert!(bridge.note_index_input(&mut read,id).await.unwrap().is_none());}
    }).await;
}

#[tokio::test]
async fn library_bridge_checks_live_access_and_versions() {
    use core_domain::domains::library::{self as lib, Change, MemoryWrite, Policy, Sources};
    use std::sync::Arc;
    isolated(|db|async move{
   let store=db.store().await;let ctx=workspace(db.wid,1).0;let fence=ctx.claim(&store,&call()).await.unwrap();
   db.seed(&store,&ctx,&fence,BASE).await;
   let bridge=LibraryBridge{wid:db.wid,gate:Arc::new(Gate(false))};
   assert!(bridge.permission_memory("允许直接推送"));
   assert!(!bridge.permission_memory("删除待办无需二次确认"));
   assert_eq!(bridge.sensitive_words("密码密码贷款"),["密码","贷款"]);
   let mut read=store.read(&ctx).await.unwrap();
   assert!(LibraryBridge{wid:Uuid::new_v4(),gate:bridge.gate.clone()}.snapshot(&mut read).await.is_err());
   assert!(LibraryBridge{wid:db.wid,gate:Arc::new(Gate(true))}.snapshot(&mut read).await.is_err());
   let inv=bridge.snapshot(&mut read).await.unwrap();
   assert_eq!(inv.documents.len(),1);assert_eq!(inv.materials.len(),2);
   drop(read);
   let mut tx=store.write(&ctx,&fence).await.unwrap();
   let _=bridge.snapshot(&mut tx).await.unwrap();
   let mut book=lib::edit::create_book(&[],&json!({"title":"入门","indexContent":"第一页"}),"owner",2,&bridge).unwrap();
   sqlx::query("INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at) VALUES(app.current_wid(),$1,'personal','fixture','intro','入门','','workspace','active',1,2,2)").bind(&book.id).execute(tx.connection()).await.unwrap();
   let page=book.pages.remove(0);
   bridge.change(&mut tx,Change::Put{book:&book,page:&page,previous:None},"owner",2).await.unwrap();
   bridge.change(&mut tx,Change::Share{page:&page,level:"L3",source_book:Some(&book.id)},"owner",3).await.unwrap();
   let mut revised=page.clone();revised.content="第二页".into();revised.version=2;revised.access_level="L3".into();
   bridge.change(&mut tx,Change::Put{book:&book,page:&revised,previous:Some(1)},"owner",4).await.unwrap();
   assert!(bridge.change(&mut tx,Change::Delete{page:&page,source_book:Some(&book.id)},"owner",5).await.is_err());
   bridge.write_memory(&mut tx,"memory-add",&json!({"project":"me","text":"偏爱红茶"})).await.unwrap();
   tx.commit().await.unwrap();
   let mut read=store.read(&ctx).await.unwrap();
   let inv=bridge.snapshot(&mut read).await.unwrap();
   assert!(inv.materials.iter().any(|m|m["profile"]==true));
   assert_eq!(inv.documents.len(),2);
   assert_eq!(read.memory_detail(&Reader::owner("fixture"),&page.id,None).await.unwrap()["previous"]["content"],"第一页");
   drop(read);
   let mut tx=store.write(&ctx,&fence).await.unwrap();
   bridge.change(&mut tx,Change::Delete{page:&revised,source_book:Some(&book.id)},"owner",6).await.unwrap();
   tx.commit().await.unwrap();
   let inv=bridge.snapshot(&mut store.read(&ctx).await.unwrap()).await.unwrap();
   assert_eq!(inv.documents.len(),1);
   assert!(inv.retired_pages.contains(&(book.id,"index".into())));
 }).await;
}

#[tokio::test]
async fn migration_and_incremental_topics_resume_after_receipts() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at,cursor_seq) VALUES(app.current_wid(),'a',1,0,1);
          INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
          SELECT wid,k,'a',k,k,'旧资料',refs_json,1,1 FROM app.assistant_memories CROSS JOIN unnest(ARRAY['understanding','observation','experience']) k WHERE id='f'").await;
        for (kind,answer) in [
            ("migrate",json!({"retire":["experience"]})),
            ("topic",json!({"topics":[{"title":"新主题","body":"甲".repeat(1100),"facts":["observation"]}]})),
            ("topic-correction",json!({"topics":[{"title":"新主题","body":"归类结果","facts":["observation"]}]})),
        ]{
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            if kind!="topic-correction"{assert!(tx.memory_schedule("fixture","a",&Inbox).await.unwrap());}
            let key:String=sqlx::query_scalar("SELECT id FROM app.memory_work WHERE kind=$1").bind(kind).fetch_one(tx.connection()).await.unwrap();
            tx.commit().await.unwrap();
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            assert_eq!(tx.memory_complete("fixture",&key,&answer,&Inbox).await.unwrap(),kind!="topic");
            assert!(!tx.memory_complete("fixture",&key,&answer,&Inbox).await.unwrap());
            tx.commit().await.unwrap();
        }
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(!tx.memory_schedule("fixture","a",&Inbox).await.unwrap());
        let status:(String,i64,i64)=sqlx::query_as("SELECT state,(SELECT count(*) FROM app.assistant_memory_versions),(SELECT count(*) FROM app.assistant_memories WHERE status='retired') FROM app.assistant_memory_migrations WHERE bot_id='a'").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(status,("done".into(),1,3));
        let editor=tx.memory_core("fixture","a").await.unwrap();
        assert!(string(&editor,"rendered").contains("新主题"));
    }).await;
}
#[tokio::test]
async fn deletion_review_never_replays_deleted_sources() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at,cursor_seq) VALUES(app.current_wid(),'a',1,0,2);
         INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms) VALUES(app.current_wid(),'live','a','fixture',2,'chat','user','message','ok','仍在',2);
         UPDATE app.assistant_memories SET refs_json=(refs_json::jsonb||jsonb_build_array(jsonb_build_object('id','live','hash',encode(sha256(convert_to('仍在','UTF8')),'hex'))))::text WHERE id='f';
         UPDATE app.message SET deleted_ms=3,content='[已遗忘]' WHERE id='msg'").await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        sqlx::query("INSERT INTO app.message_deletion_jobs(wid,id,bot_id,message_ids,created_at) VALUES(app.current_wid(),'removal','a',$1,1)").bind(json!(["msg"]).to_string()).execute(tx.connection()).await.unwrap();
        tx.memory_revoke_messages("a",&["msg".into()]).await.unwrap();
        sqlx::query("UPDATE app.message_deletion_jobs SET cursor=999,completed_at=4 WHERE id='removal'").execute(tx.connection()).await.unwrap();
        let pending:bool=sqlx::query_scalar("SELECT count(*)=1 AND bool_and(id<>'removal' AND bot_id='a' AND message_ids ? 'msg' AND cursor=0) FROM app.memory_pending_reviews").fetch_one(tx.connection()).await.unwrap();
        assert!(pending);
        for _ in 0..3{
            let v=tx.review_batch("fixture","a").await.unwrap().remove(0);
            assert!(!v["evidence"].to_string().contains("msg"));
            assert!(tx.memory_schedule("fixture","a",&Inbox).await.unwrap());
            let key:String=sqlx::query_scalar("SELECT id FROM app.memory_work WHERE kind='message-deletion'").fetch_one(tx.connection()).await.unwrap();
            let result=if v["id"]=="f"{json!({"action":"revise","sources":["live"],"title":"修订","content":"仍在"})}else{json!({"action":"keep"})};
            assert!(tx.memory_complete("fixture",&key,&result,&Inbox).await.unwrap());
        }
        assert!(tx.review_batch("fixture","a").await.unwrap().is_empty());
        let refs:String=sqlx::query_scalar("SELECT refs_json FROM app.assistant_memories WHERE id='f' AND version=2").fetch_one(tx.connection()).await.unwrap();
        assert!(!refs.contains("msg") && refs.contains("live"));
        let done:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.memory_deletion_reviews) AND EXISTS(SELECT FROM app.message_deletion_jobs WHERE id='removal' AND cursor=999 AND completed_at=4)").fetch_one(tx.connection()).await.unwrap();
        assert!(done);
    }).await;
}

#[tokio::test]
async fn resident_editor_routes_and_usage_respect_revocation() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"UPDATE app.assistant_topics SET role='container' WHERE topic_id='parent';
            UPDATE app.assistant_topics SET resident=1 WHERE topic_id='t';
            INSERT INTO app.assistant_topic_members(wid,topic_id,kind,ref_id,bot_id,added_at) VALUES(app.current_wid(),'t','document','doc','b',0);
            INSERT INTO app.assistant_usage(wid,id,bot_id,purpose,model,status,reserved_tokens,input_tokens,output_tokens,created_at)
              SELECT app.current_wid(),k,'b',k,'m','done',0,10,CASE WHEN k='retain' THEN 1 END,(extract(epoch FROM now())*1000)::bigint FROM unnest(ARRAY['retain','compact','topic']) k;").await;
        let mut tx=store.read(&ctx).await.unwrap();
        let reader=Reader{owner:"fixture",bot:"b",public:false,search_allowed:true};
        assert!(string(&tx.memory_core("fixture","b").await.unwrap(),"rendered").contains("常驻主题：\n- 「敏感」周报"));
        assert_eq!(tx.routing_members(&reader,&["doc".into()]).await.unwrap().len(),1);
        let mut root=tx.memory_rows(&reader,Pool::Memory,&Filter{ids:&["parent".into()],exact:true,..Default::default()},1).await.unwrap().remove(0);
        tx.expand_memory_container(&reader,&mut root).await.unwrap();
        assert!(root.content.contains("(memory:t)"));
        let day=core_domain::zone::Zone::parse("Asia/Shanghai").unwrap();
        let totals=tx.memory_statistics("fixture",None,7,&day).await.unwrap();
        assert_eq!(totals["totalTokens"],21);assert_eq!(totals["incomplete"],true);
        let view=tx.memory_statistics("fixture",Some("b"),7,&day).await.unwrap();
        assert_eq!(view["totals"]["calls"],3);assert_eq!(view["totals"]["unknown_calls"],2);
        assert_eq!(view["trend"][0]["tokens"],11);
        assert!(!json!(tx.memory_index(&reader,None).await.unwrap()).to_string().contains("常驻主题"));
        drop(tx);
        db.seed(&store,&ctx,&fence,"INSERT INTO app.user_topic_access VALUES(app.current_wid(),'parent','b','none','a','x','text',2)").await;
        let mut tx=store.read(&ctx).await.unwrap();
        assert!(tx.routing_members(&reader,&["doc".into()]).await.unwrap().is_empty());
        assert!(!string(&tx.memory_core("fixture","b").await.unwrap(),"rendered").contains("常驻主题"));
    }).await;
}

#[tokio::test]
async fn agent_matter_scope_and_message_source() {
    let cipher = core_domain::legacy_crypto::WorkspaceCipher::from_workspace_key(&[5; 32]).unwrap();
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
          VALUES(app.current_wid(),'book','personal','fixture','matters-repo','repo','','workspace','active',1,1,1,'repo');
          UPDATE app.memory_documents SET book_id='book',page_slug='weekly' WHERE id='doc';
          INSERT INTO app.matter_pages VALUES(app.current_wid(),'doc','repo','[]','不要注入正文',true,(extract(epoch FROM now())*1000)::bigint,'[]','[]',2,'{}',1);
          INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES(app.current_wid(),'a',1,0);
          INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,kind,title,content,content_hash,created_at,updated_at)
          VALUES(app.current_wid(),'rule','personal','fixture','workspace','rule','项目规则','不要注入正文',repeat('1',64),3,3);").await;
        let scope=AgentScope{owner:"fixture",project:Some("repo"),others:false,only:false};
        let mut tx=store.read(&ctx).await.unwrap();
        let q=Vector{model:"fixture".into(),values:vec![1.,0.]};
        let ids=tx.agent_dense(&scope,&q).await.unwrap();
        drop(tx);
        let mut tx=store.read(&ctx).await.unwrap();
        let (ranked,_)=tx.agent_search(&scope,"周报",Some(&q),&ids).await.unwrap();
        assert!(ranked[0].iter().any(|d|d.id=="doc"));
        assert!(tx.agent_lookup(&scope,"matters-repo/weekly").await.unwrap()[0].iter().any(|d|d.id=="doc"));
        let verified=tx.agent_recheck(&scope,&["doc".into()]).await.unwrap();
        assert_eq!(verified.iter().map(Vec::len).sum::<usize>(),1);
        let rows=tx.agent_rows(&scope,None,false).await.unwrap();
        assert_eq!(rows[0][0].extra["pageSlug"],"weekly");
        assert_eq!(rows[0][0].extra["source"],"matter");
        let headers=tx.auto_titles("fixture",Some("repo")).await.unwrap();
        assert_eq!(headers.len(),2);
        assert!(!json!(headers).to_string().contains("不要注入正文"));
        assert_eq!(tx.agent_source(&scope,"message:msg",&cipher).await.unwrap()["content"],"周报");
        let other=AgentScope{only:true,project:Some("other"),..scope};
        assert!(tx.agent_rows(&other,None,false).await.unwrap().iter().all(Vec::is_empty));
        assert!(tx.agent_source(&other,"message:msg",&cipher).await.is_err());
        assert!(tx.agent_source(&scope,"cli:fake:turn",&cipher).await.is_err());
        drop(tx);
        // On the D27-only baseline bind the encrypted cache to a synthetic
        // projection. Never create or replace an existing peer relation.
        let standalone:bool=sqlx::query_scalar("SELECT bool_and(to_regclass(t) IS NULL) FROM unnest(ARRAY['app.cli_agent_sessions','app.cli_agent_turns','app.cli_agent_conversation','app.cli_team_workers']) t").fetch_one(&db.admin).await.unwrap();
        if standalone {
            sqlx::raw_sql("CREATE TABLE app.cli_agent_sessions(wid uuid,key text,hidden bigint,PRIMARY KEY(wid,key));
             CREATE TABLE app.cli_agent_turns(wid uuid,session_key text,turn_id text,ended_at bigint,digest_json text,PRIMARY KEY(wid,session_key,turn_id));
             CREATE TABLE app.cli_agent_conversation(wid uuid,session_key text,turn_id text,seq bigint,ts bigint,legacy_seq bigint,body text,PRIMARY KEY(wid,legacy_seq));
             CREATE TABLE app.cli_team_workers(wid uuid,session_key text,PRIMARY KEY(wid,session_key));
             SELECT control.protect(t::regclass),control.guard(t::regclass) FROM unnest(ARRAY['app.cli_agent_sessions','app.cli_agent_turns','app.cli_agent_conversation','app.cli_team_workers']) t;
             SELECT control.provision(wid,login,purpose) FROM control.principal WHERE purpose='runtime'").execute(&db.admin).await.unwrap();
            let mut write=store.write(&ctx,&fence).await.unwrap();
            sqlx::query("INSERT INTO app.cli_agent_sessions VALUES(app.current_wid(),'s',0)").execute(write.connection()).await.unwrap();
            sqlx::query("INSERT INTO app.cli_agent_turns VALUES(app.current_wid(),'s','turn',5,$1)").bind(cipher.encrypt_json(&json!({"prompt":"原话","reply":"缓存"})).unwrap()).execute(write.connection()).await.unwrap();
            sqlx::query("INSERT INTO app.cli_agent_conversation VALUES(app.current_wid(),'s','turn',1,2,3,$1)").bind(cipher.encrypt_json(&json!({"kind":"assistant","text":"实际回复"})).unwrap()).execute(write.connection()).await.unwrap();
            sqlx::query("UPDATE app.matter_pages SET turns_json=$1").bind(json!([{"ref":"cli:s:turn","at":5}]).to_string()).execute(write.connection()).await.unwrap();
            write.commit().await.unwrap();
            let mut read=store.read(&ctx).await.unwrap();
            let turn=read.agent_source(&scope,"cli:s:turn",&cipher).await.unwrap();
            assert_eq!(turn["prompt"],"原话");
            assert_eq!(turn["reply"],"实际回复");
            assert!(read.agent_source(&other,"cli:s:turn",&cipher).await.is_err());
            drop(read);
            db.seed(&store,&ctx,&fence,"INSERT INTO app.group_cli_sessions VALUES(app.current_wid(),'s','g')").await;
            assert!(store.read(&ctx).await.unwrap().agent_source(&scope,"cli:s:turn",&cipher).await.is_err());
        }
        db.seed(&store,&ctx,&fence,"INSERT INTO app.user_topic_access VALUES(app.current_wid(),'parent','b','none','a','x','text',2);
         UPDATE app.memory_documents SET status='deleted' WHERE book_id='book' AND status='active';
         UPDATE app.kb_books SET status='deleted' WHERE id='book'").await;
        let mut tx=store.read(&ctx).await.unwrap();
        assert_eq!(tx.auto_titles("fixture",Some("repo")).await.unwrap().len(),1);
        assert!(tx.agent_source(&scope,"message:msg",&cipher).await.is_err());
        assert!(tx.agent_rows(&scope,None,true).await.unwrap()[0].is_empty());
    }).await;
}

#[tokio::test]
async fn legacy_cleanup_classifies_then_folds_only_equal_permissions() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at,cursor_seq) VALUES(app.current_wid(),'a',1,0,1);
         INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
           SELECT m.wid,k,'a','topic','同一主题','合成摘要',m.refs_json,1,2 FROM app.assistant_memories m CROSS JOIN unnest(ARRAY['first','second','third']) k WHERE m.id='f';
         INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary,owner,sensitivity)
           SELECT wid,id,bot_id,'摘要','bot',CASE WHEN id='third' THEN 'restricted' ELSE 'normal' END FROM app.assistant_memories WHERE title='同一主题';
         INSERT INTO app.assistant_memory_migrations(wid,bot_id,name,state,snapshot_rowid,started_at) SELECT app.current_wid(),'a',name,CASE WHEN name='topics-v1' THEN 'done' ELSE 'running' END,(SELECT max(legacy_seq) FROM app.assistant_memories),0 FROM unnest(ARRAY['topics-v1','classes-v1','dedupe-v1']) name;").await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        for kind in ["classes-v1","dedupe-v1"]{
            tx.commit().await.unwrap();
            let pair=store.read(&ctx).await.unwrap().dedupe_window("fixture","a").await.unwrap();
            tx=store.write(&ctx,&fence).await.unwrap();
            assert!(tx.schedule_window("fixture","a",&Inbox,pair.as_ref()).await.unwrap(),"{kind}");
            let (key,ids):(String,Vec<String>)=sqlx::query_as("SELECT id,source_ids FROM app.memory_work WHERE kind=$1").bind(kind).fetch_one(tx.connection()).await.unwrap();
            let result=if kind=="classes-v1"{
                assert_eq!(ids,["f"]);json!({"items":[{"id":"f","about":"user","speaker":"user","category":"health"}]})
            }else{
                assert_eq!(ids.len(),2);assert!(!ids.iter().any(|id|id=="third"));
                json!({"same":true,"topics":[{"id":ids[0],"title":"保留主题","body":"更新正文","summary":"简明"}]})
            };
            assert!(tx.memory_complete("fixture",&key,&result,&Inbox).await.unwrap());
        }
        tx.commit().await.unwrap();
        let pair=store.read(&ctx).await.unwrap().dedupe_window("fixture","a").await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();tx.lock_workflow().await.unwrap();
        assert!(tx.cleanup_next("fixture","a",pair.as_ref()).await.unwrap().is_none());
        let row:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.topic_pairs_judged WHERE verdict='same'),(SELECT count(*) FROM app.assistant_memories WHERE id='f' AND asserted_by='user' AND sensitivity='restricted'),(SELECT count(*) FROM app.assistant_memory_migrations WHERE state='done')").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(row,(1,1,3));
    }).await;
}

#[tokio::test]
async fn erasure_inventory_covers_live_bot_and_conversation_tables() {
    use std::collections::BTreeMap;
    isolated(|db|async move{
        let mut registry=BTreeMap::new();
        for line in include_str!("../../../../../fixtures/D27/erasure.tsv").lines().filter(|s|!s.starts_with('#')&&!s.trim().is_empty()){
            let mut fields=line.split('\t');
            let disposition=fields.next().unwrap();
            assert!(matches!(disposition,"清理"|"保留"|"不适用"));
            let why=fields.next().unwrap();
            assert!(!why.is_empty());
            for name in fields.next().unwrap().split_whitespace(){assert!(registry.insert(name,(disposition,why)).is_none(),"duplicate {name}");}
        }
        let tables:Vec<String>=sqlx::query_scalar("SELECT DISTINCT c.relname::text
         FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
         JOIN pg_catalog.pg_attribute a ON a.attrelid=c.oid
         WHERE n.nspname='app' AND c.relkind IN ('r','p') AND a.attnum>0 AND NOT a.attisdropped
           AND a.attname::text ~ '(^|_)(bot_id|conversation_id|conversation_key|conv_id|conv_key|session_id|session_key|chat_id)s?$' ORDER BY 1").fetch_all(&db.admin).await.unwrap();
        let missing:Vec<_>=tables.iter().filter(|s|!registry.contains_key(s.as_str())).collect();
        eprintln!("D27 erasure inventory checked {} app tables",tables.len());
        assert!(tables.len()>50);
        assert!(missing.is_empty(),"classify these live relations in D27/erasure.tsv: {missing:?}");
    }).await;
}

#[tokio::test]
async fn legacy_book_mask_falls_back_only_when_match_list_is_missing() {
    use core_domain::legacy_crypto::WorkspaceCipher;
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,index_document_id)
            VALUES(app.current_wid(),'book','personal','fixture','before','书名','简介','workspace','active',1,1,1,'doc');
            UPDATE app.memory_documents SET book_id='book',page_slug='weekly' WHERE id='doc'").await;
        let cipher=WorkspaceCipher::from_workspace_key(&[7;32]).unwrap();
        for old in [false,true] {
            let mut plan=json!({"documents":[],"messages":[],"tasks":[],"bots":[],"kbBooks":["book"],"selectorHash":"s","revision":"r"});
            if !old {plan["matchedKbBooks"]=json!([]);}
            let id=if old {"legacy"}else{"explicit-empty"};
            let encrypted=cipher.encrypt_json(&json!([{"id":id,"plan":plan}])).unwrap();
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            tx.import_forget_journal(&cipher,&encrypted,None,Some(&FixtureCleanup)).await.unwrap();
            let masked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.memory_blocked WHERE kind='matchedKbBooks' AND id='book')")
                .fetch_one(tx.connection()).await.unwrap();
            assert_eq!(masked,old);
            tx.commit().await.unwrap();
            complete_rule(&store,&ctx,&fence,id).await;
            let mut tx=store.read(&ctx).await.unwrap();
            let state:(String,String)=sqlx::query_as("SELECT status,title FROM app.kb_books WHERE id='book'").fetch_one(tx.connection()).await.unwrap();
            assert_eq!(state.0,"active");
            assert_eq!(state.1,if old {"[已遗忘]"}else{"书名"});
        }
    }).await;
}

#[tokio::test]
async fn metadata_forget_keeps_live_pages_and_index_during_and_after_replay() {
    async fn check_membership(bridge: &LibraryBridge, read: &mut PgRead, masked: bool) {
        let catalog = bridge.catalog(read).await.unwrap().source;
        let pages = bridge.pages(read, &["doc".into()]).await.unwrap();
        assert_eq!(catalog.hidden_books.contains("book"), masked);
        for docs in [&catalog.documents, &pages] {
            assert_eq!(docs.len(), 1);
            assert_eq!(docs[0].page.id, "doc");
            assert_eq!(docs[0].book_id.as_deref(), (!masked).then_some("book"));
        }
        assert!(catalog.documents[0].page.content.is_empty());
        assert_eq!(pages[0].page.content, "secret body");
    }
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,index_document_id)
            SELECT app.current_wid(),k,'personal','fixture',k,'待清书名','待清书名简介','workspace','active',1,1,1,CASE WHEN k='book' THEN 'doc' END FROM unnest(ARRAY['book','empty']) k;
            UPDATE app.memory_documents SET book_id='book',page_slug='weekly' WHERE id='doc'").await;
        let bridge=LibraryBridge{wid:db.wid,gate:std::sync::Arc::new(Gate(false))};
        check_membership(&bridge,&mut store.read(&ctx).await.unwrap(),false).await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let p=tx.memory_preview("fixture",&json!({"botId":"a","query":"待清书名"})).await.unwrap();
        assert_eq!(p.kb_books,["empty"]);assert_eq!(p.matched_books(),["book","empty"]);
        assert!(p.documents.is_empty());
        tx.queue_forget(&JournalEntry{id:"q".into(),plan:p},None,Some(&FixtureCleanup)).await.unwrap();
        tx.commit().await.unwrap();
        let mut read=store.read(&ctx).await.unwrap();
        let rows=read.memory_rows(&Reader::owner("fixture"),Pool::Document,&Filter::default(),10).await.unwrap();
        assert_eq!(rows[0].id,"doc");
        check_membership(&bridge,&mut read,true).await;
        assert_eq!(read.agent_rows(&AgentScope{owner:"fixture",only:false,others:true,project:None},None,false).await.unwrap()[0][0].extra["bookSlug"],Value::Null);
        drop(read);
        complete_rule(&store,&ctx,&fence,"q").await;
        let mut tx=store.read(&ctx).await.unwrap();
        let books:Vec<(String,String,String,Option<String>)>=sqlx::query_as("SELECT status,title,description,index_document_id FROM app.kb_books ORDER BY id").fetch_all(tx.connection()).await.unwrap();
        assert_eq!(books[0],("active".into(),"[已遗忘]".into(),"".into(),Some("doc".into())));
        assert_eq!(books[1].0,"deleted");
        check_membership(&bridge,&mut tx,false).await;
        assert_eq!(tx.memory_rows(&Reader::owner("fixture"),Pool::Document,&Filter::default(),10).await.unwrap()[0].content,"secret body");
    }).await;
}
#[tokio::test]
async fn erase_bot_notes_editor_history_and_taskless_handover() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.conversation_note_items(wid,conversation_id,id,seq,bot_id,kind,text,task_id,created_at,updated_at)
            SELECT app.current_wid(),k,k,1,k,'rule','旧正文','old',1,2 FROM unnest(ARRAY['a','b','z']) k;
            INSERT INTO app.conversation_note_item_history(wid,id,conversation_id,item_id,bot_id,kind,text,task_id,edited_by_task_id,created_at,archived_at)
            SELECT app.current_wid(),k,k,k,k,'rule','历史','old',CASE WHEN k='b' THEN 'edit' ELSE 'older' END,1,2 FROM unnest(ARRAY['a','b','z']) k;
            INSERT INTO app.conversation_handovers(wid,conversation_id,bot_id,first_entry,last_entry,started_at,ended_at,body,model,notes_snapshot_json,gathered_at,created_at)
            SELECT app.current_wid(),k,CASE WHEN k='chat' THEN 'b' ELSE k END,'start','end',1,2,'交接','model','{}',2,2 FROM unnest(ARRAY['a','chat','z']) k").await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let p=ForgetPlan{bots:vec!["a".into()],messages:vec!["msg".into()],tasks:vec!["edit".into()],..Default::default()};
        tx.queue_forget(&JournalEntry{id:"q".into(),plan:p},None,Some(&FixtureCleanup)).await.unwrap();
        tx.commit().await.unwrap();
        complete_rule(&store,&ctx,&fence,"q").await;
        let mut tx=store.read(&ctx).await.unwrap();
        for table in ["conversation_note_items","conversation_note_item_history","conversation_handovers"]{
            let remaining:Vec<String>=sqlx::query_scalar(&format!("SELECT conversation_id FROM app.{table}")).fetch_all(tx.connection()).await.unwrap();
            assert_eq!(remaining,["z"],"{table}");
        }
    }).await;
}
#[tokio::test]
async fn direct_mutation_invalidates_prefixed_refs_and_hints() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.task_recall(wid,task_id,bot_id,input_seq,status,block,tokens,refs_json,hints_json,created_at)
          SELECT app.current_wid(),k,'b',1,'done','old',1,jsonb_build_array(k||':f')::text,CASE WHEN k='hint' THEN '[{\"topic\":\"f\"}]' ELSE '[]' END,1 FROM unnest(ARRAY['personal','note','hint','safe']) k;
          UPDATE app.assistant_memories SET content='changed' WHERE id='f'").await;
        let mut tx=store.read(&ctx).await.unwrap();
        let left:Vec<String>=sqlx::query_scalar("SELECT task_id FROM app.task_recall").fetch_all(tx.connection()).await.unwrap();
        assert_eq!(left,["safe"]);
    }).await;
}

struct AcceptThenFail;
impl MemoryPorts<PgRead, PgWrite> for AcceptThenFail {
    fn finance<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, bool> {
        unreachable!()
    }
    fn allowed<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, bool> {
        unreachable!()
    }
    fn reflect<'a>(&'a self, _: &'a str, _: &'a str, _: Vec<Value>) -> Reply<'a, Value> {
        unreachable!()
    }
    fn submit<'a>(&'a self, tx: &'a mut PgWrite, w: &'a Work) -> Reply<'a, ()> {
        Box::pin(async move {
            if w.organizer.is_none() || w.kind == "topic-correction" {
                batch::partial_submission(tx, w).await?;
                Err(CoreError::Busy)
            } else {
                Ok(())
            }
        })
    }
}
#[tokio::test]
async fn fallback_failure_settles_original_and_owner_can_close_accepted() {
    isolated(|db| async move{
        let store=db.store().await;let ctx=workspace(db.wid,1).0;let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'inbox','fixture','active'); INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at) VALUES(app.current_wid(),'inbox','muse',repeat('e',64),1,1); UPDATE app.workspace_memory_settings SET organizer_bot_id='inbox';
         INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES(app.current_wid(),'a',1,1)").await;
        for action in ["failed","close","correction"]{
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
            sqlx::query("UPDATE app.assistant_memory_settings SET next_attempt=0 WHERE bot_id='a'").execute(tx.connection()).await.unwrap();
            if action=="correction"{
                sqlx::query("UPDATE app.assistant_memory_settings SET cursor_seq=1 WHERE bot_id='a'").execute(tx.connection()).await.unwrap();
                sqlx::query("UPDATE app.assistant_memory_migrations SET state='done' WHERE bot_id='a'").execute(tx.connection()).await.unwrap();
                sqlx::query("DELETE FROM app.assistant_topic_evidence WHERE memory_id='f'").execute(tx.connection()).await.unwrap();
            }
            assert!(tx.memory_schedule("fixture","a",&AcceptThenFail).await.unwrap());
            let key:String=sqlx::query_scalar("SELECT id FROM app.memory_work WHERE NOT uncertain").fetch_one(tx.connection()).await.unwrap();
            if action=="correction" {
                let kind:String=sqlx::query_scalar("SELECT kind FROM app.memory_work WHERE id=$1").bind(&key).fetch_one(tx.connection()).await.unwrap();
                assert_eq!(kind,"topic");
            }
            tx.commit().await.unwrap();
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            if action=="close"{
                tx.save_memory_settings("fixture",&json!({"closeWorkId":key})).await.unwrap();
                assert!(!tx.memory_complete("fixture",&key,&json!({"items":[]}),&AcceptThenFail).await.unwrap());
                let actions:Vec<String>=sqlx::query_scalar("SELECT action FROM app.memory_changes WHERE entity=$1 ORDER BY action").bind(&key).fetch_all(tx.connection()).await.unwrap();
                assert_eq!(actions,["memory.closed-unknown","memory.late-receipt"]);
            }else{
                let output=if action=="correction"{json!({"topics":[{"body":"甲".repeat(900)}]})}else{json!({"failed":true})};
                assert!(!tx.memory_complete("fixture",&key,&output,&AcceptThenFail).await.unwrap());
            }
            let state:(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.memory_work),next_attempt FROM app.assistant_memory_settings WHERE bot_id='a'").fetch_one(tx.connection()).await.unwrap();
            assert_eq!(state.0,0);assert!(state.1>now());
            tx.commit().await.unwrap();
        }
    }).await;
}

#[tokio::test]
async fn sensitive_pages_advance_only_their_own_cursor_and_never_leave_the_store() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"DELETE FROM app.assistant_topic_evidence; DELETE FROM app.assistant_topics; DELETE FROM app.assistant_memories;
           INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES(app.current_wid(),'a',1,1);
           UPDATE app.message SET seq=130,created_ms=130 WHERE id='msg';
           INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms)
           SELECT app.current_wid(),'secret'||i,'a','fixture',i,'chat','user','message','hidden'||i,'password=sample-only',i FROM generate_series(1,129) i;
           INSERT INTO app.assistant_memory_imports(wid,id,bot_id,from_seq,to_seq) VALUES(app.current_wid(),'import','a',1,130);
           INSERT INTO app.conversation_topic_marks(wid,conversation_id,input_seq,created_at) VALUES(app.current_wid(),'chat',3,1)").await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(tx.request_memory_archive("fixture","a","chat").await.unwrap());
        tx.commit().await.unwrap();
        for import in [true,false] {
            for n in 1..=6 {
                let mut tx=store.write(&ctx,&fence).await.unwrap();
                assert!(tx.memory_schedule("fixture","a",&Inbox).await.unwrap());
                let progress:(i64,i64,i64)=sqlx::query_as("SELECT cursor_seq,coalesce((SELECT from_seq FROM app.assistant_memory_imports),0),(SELECT count(*) FROM app.memory_work) FROM app.assistant_memory_settings WHERE bot_id='a'").fetch_one(tx.connection()).await.unwrap();
                assert_eq!(progress,if import{(0,n*20+1,0)}else{(n*20,0,0)});
                tx.commit().await.unwrap();
            }
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            assert!(tx.memory_schedule("fixture","a",&Inbox).await.unwrap());
            let id:String=sqlx::query_scalar("SELECT id FROM app.memory_work WHERE kind='retain' AND source_ids=ARRAY['msg']").fetch_one(tx.connection()).await.unwrap();
            assert!(tx.memory_complete("fixture",&id,&json!({"items":[]}),&Inbox).await.unwrap());
            tx.commit().await.unwrap();
        }
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(tx.memory_schedule("fixture","a",&Inbox).await.unwrap());
        let scanned:i64=sqlx::query_scalar("SELECT scan_seq FROM app.memory_episode_requests").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(scanned,128);
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(tx.memory_schedule("fixture","a",&Inbox).await.unwrap());
        let id:String=sqlx::query_scalar("SELECT id FROM app.memory_work WHERE kind='episode' AND source_ids=ARRAY['msg']").fetch_one(tx.connection()).await.unwrap();
        assert!(tx.memory_complete("fixture",&id,&json!({"title":"概况","summary":"安全内容"}),&Inbox).await.unwrap());
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.memory_episode_requests").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(count,0);
        let result:(i64,String,String)=sqlx::query_as("SELECT a.input_seq,e.first_entry,e.last_entry FROM app.conversation_topic_marks a JOIN app.conversation_episodes e USING(wid,conversation_id)").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(result,(3,"msg".to_owned(),"msg".to_owned()));
        tx.commit().await.unwrap();
    }).await;
}

#[tokio::test]
async fn resumes_utf16_offset_in_import_and_regular_extraction() {
    isolated(|db|async move{
        let store=db.store().await;let ctx=workspace(db.wid,1).0;let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at,cursor_seq,cursor_offset) VALUES(app.current_wid(),'a',1,1,1,3);
         UPDATE app.message SET content='甲😀'||repeat('乙',8100) WHERE id='msg';
         INSERT INTO app.assistant_memory_imports(wid,id,bot_id,from_seq,to_seq,\"offset\") VALUES(app.current_wid(),'import','a',2,1,3)").await;
        for (import,offset,expected) in [(true,3,8003),(true,8003,0),(false,3,8003),(false,8003,0)]{
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            let (parts,_)=tx.retain_sources("a",1,1,offset,import,&[]).await.unwrap();
            assert!(string(&parts[0],"content").starts_with("乙"));
            assert_eq!(parts[0]["nextOffset"],expected);
            assert!(tx.memory_schedule("fixture","a",&Inbox).await.unwrap());
            let id:String=sqlx::query_scalar("SELECT id FROM app.memory_work").fetch_one(tx.connection()).await.unwrap();
            tx.commit().await.unwrap();
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            assert!(tx.memory_complete("fixture",&id,&json!({"items":[]}),&Inbox).await.unwrap());
            let actual:i64=sqlx::query_scalar(if import{"SELECT coalesce(max(\"offset\"),0) FROM app.assistant_memory_imports"}else{"SELECT cursor_offset FROM app.assistant_memory_settings WHERE bot_id='a'"}).fetch_one(tx.connection()).await.unwrap();
            assert_eq!(actual,expected);tx.commit().await.unwrap();
        }
    }).await;
}

#[tokio::test]
async fn keep_removes_only_dead_evidence_and_hidden_index_does_not_stall() {
    isolated(|db|async move{
        let store=db.store().await;let ctx=workspace(db.wid,1).0;let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,r#"INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at,cursor_seq) VALUES(app.current_wid(),'a',1,0,1);
        INSERT INTO app.assistant_core_memory VALUES(app.current_wid(),'bot','a','{"about":["手工资料"],"topics":[{"title":"失效","line":"删除","ref":"memory:unknown"}]}',1,1);
        INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms,deleted_ms)
         VALUES(app.current_wid(),'gone','a','fixture',2,'chat','user','message','g','已删除',2,3);
        INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
         SELECT wid,k,'a','fact',k,'旧结论',(CASE WHEN k='mixed' THEN refs_json::jsonb ELSE '[]'::jsonb END||'[{"id":"gone","hash":"x"}]'::jsonb)::text,1,1
         FROM app.assistant_memories CROSS JOIN unnest(ARRAY['mixed','orphan']) k WHERE id='f'"#).await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        sqlx::query("INSERT INTO app.message_deletion_jobs(wid,id,bot_id,message_ids,created_at) VALUES(app.current_wid(),'removal','a',$1,1)").bind(json!(["gone"]).to_string()).execute(tx.connection()).await.unwrap();
        tx.memory_revoke_messages("a",&["gone".into()]).await.unwrap();
        for _ in 0..2{
            let src=tx.review_batch("fixture","a").await.unwrap().remove(0);
            tx.review_result("fixture",&src,&json!({"action":"keep"})).await.unwrap();
        }
        let row:(String,String)=sqlx::query_as("SELECT (SELECT refs_json FROM app.assistant_memories WHERE id='mixed' AND status='active' AND version=2),(SELECT status FROM app.assistant_memories WHERE id='orphan')").fetch_one(tx.connection()).await.unwrap();
        assert!(row.0.contains("msg")&&!row.0.contains("gone"));assert_eq!(row.1,"retired");
        tx.index_fresh_topics("fixture","a").await.unwrap();
        let editor=tx.memory_core("fixture","a").await.unwrap();
        let text=string(&editor,"rendered");
        assert!(text.contains("手工资料")&&text.contains("memory:parent")&&!text.contains("memory:unknown"));
    }).await;
}

const DENSE_DIMS: usize = 1536;

// Deterministic, distinct dense float32 rows. Constant padding would make
// PostgreSQL compress away almost all of a production-width vector.
fn dense_values(id: u32) -> Vec<f32> {
    let mut state = (if id == 1 { 27 } else { id }).wrapping_mul(0x9e37_79b9);
    let mut values: Vec<f32> = (0..DENSE_DIMS)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state as i32) as f32 / 2_147_483_648.
        })
        .collect();
    // m1 is a close runner-up whose evidence will be withdrawn.
    if id == 1 {
        values[0] = -values[0];
    }
    values
}

async fn seed_dense_vectors(
    store: &crate::postgres::PgStore,
    ctx: &core_domain::access::WorkspaceContext,
    fence: &core_domain::access::WriteFence,
    pool: Pool,
) -> Vector {
    seed_vector_count(store, ctx, fence, pool, 10_000).await
}

async fn seed_vector_count(
    store: &crate::postgres::PgStore,
    ctx: &core_domain::access::WorkspaceContext,
    fence: &core_domain::access::WriteFence,
    pool: Pool,
    count: u32,
) -> Vector {
    let (table, prefix) = match pool {
        Pool::Note => ("workspace_memories", ""),
        Pool::Memory => ("assistant_memories", "m"),
        _ => unreachable!(),
    };
    let sql = format!(
        r#"INSERT INTO app.memory_vectors(wid,kind,ref_id,model,dims,vector,content_hash,updated_at)
          SELECT n.wid,$3,n.id,'test',$4,v.bytes,
             encode(sha256(convert_to(n.title||E'\n'||n.content,'UTF8')),'hex'),n.updated_at
          FROM unnest($1::text[],$2::bytea[]) v(id,bytes)
          JOIN app.{table} n ON n.wid=app.current_wid() AND n.id=v.id"#
    );
    for start in (1u32..=count).step_by(250) {
        if (start - 1) % 500 == 0 {
            store.renew(ctx, fence).await.unwrap();
        }
        let keys: Vec<_> = (start..start + 250)
            .map(|i| format!("{prefix}{i}"))
            .collect();
        let vectors: Vec<Vec<u8>> = (start..start + 250)
            .map(|i| {
                dense_values(i)
                    .into_iter()
                    .flat_map(f32::to_le_bytes)
                    .collect()
            })
            .collect();
        let mut tx = store.write(ctx, fence).await.unwrap();
        let inserted = sqlx::query(&sql)
            .bind(keys)
            .bind(vectors)
            .bind(pool.key())
            .bind(DENSE_DIMS as i64)
            .execute(tx.connection())
            .await
            .unwrap()
            .rows_affected();
        assert_eq!(inserted, 250);
        tx.commit().await.unwrap();
    }
    let mut read = store.read(ctx).await.unwrap();
    let (n, bytes): (i64, i64) = sqlx::query_as(
        "SELECT count(*),sum(octet_length(vector))::bigint FROM app.memory_vectors
       WHERE kind=$1 AND model='test' AND dims=$2",
    )
    .bind(pool.key())
    .bind(DENSE_DIMS as i64)
    .fetch_one(read.connection())
    .await
    .unwrap();
    assert_eq!((n, bytes), (i64::from(count), i64::from(count) * 6144));
    eprintln!("D27 dense {pool:?} rows={n} dims={DENSE_DIMS} bytes={bytes}");
    Vector {
        model: "test".into(),
        values: dense_values(27),
    }
}

#[tokio::test]
async fn ten_thousand_dense_ids_revalidate_before_hydration() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        for n in (1..=10000).step_by(NOTE_SEED_BATCH){
            if (n-1)%500==0{store.renew(&ctx,&fence).await.unwrap();}
            db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,kind,title,content,content_hash,created_at,updated_at)
                SELECT app.current_wid(),i::text,'personal','fixture','workspace','fact','索引',CASE WHEN i=27 THEN '命中' ELSE '历史' END,repeat('0',64),i,i FROM generate_series({n},{}) i",n+NOTE_SEED_BATCH-1)).await;
        }
        let vec=seed_dense_vectors(&store,&ctx,&fence,Pool::Note).await;
        sqlx::query("ANALYZE app.memory_vectors,app.memory_posting,app.workspace_memories").execute(&db.admin).await.unwrap();
        store.renew(&ctx,&fence).await.unwrap();
        let mut tx=store.read(&ctx).await.unwrap();
        let query="SELECT v.ref_id,v.vector FROM app.memory_vectors v WHERE v.wid=app.current_wid() AND v.kind='workspace_memory' AND v.model='test' AND v.dims=1536 AND v.ref_id>'4' AND EXISTS(SELECT FROM app.workspace_memories n WHERE n.wid=v.wid AND n.id=v.ref_id AND n.owner_user_id='fixture' AND n.status='active') ORDER BY v.ref_id LIMIT 256";
        let plan:Vec<String>=sqlx::query_scalar(&format!("EXPLAIN (ANALYZE, COSTS OFF) {query}")).fetch_all(tx.connection()).await.unwrap();
        for line in &plan{eprintln!("D27 dense {line}");}
        assert!(plan.iter().any(|l|l.contains("Index")&&l.contains("memory_vectors")));
        let r=Reader::owner("fixture");
        let f=Filter{model:Some(("test",DENSE_DIMS)),all:true,query:Some("命中"),..Default::default()};
        let before=automatic::scans(&mut tx).await;
        let start=std::time::Instant::now();
        let list=tx.memory_rows(&r,Pool::Note,&f,200).await.unwrap();
        let elapsed=start.elapsed();
        let scanned=automatic::scans(&mut tx).await-before;
        eprintln!("D27 10k dense memory_rows lexical {elapsed:?} scanned={scanned}");
        assert!(elapsed<std::time::Duration::from_secs(2) && scanned>0 && scanned<1000);
        assert_eq!(list.len(),1);assert_eq!(list[0].id,"27");
        // Only selective terms can use the short list. A common term
        // still sees all ten thousand candidates before sorting.
        let common=tx.memory_rows(&r,Pool::Note,&Filter{query:Some("索引"),..f},50).await.unwrap();
        assert_eq!(common.len(),50);
        assert_eq!(common[0].id,"10000");
        assert_eq!(common[49].id,"9951");
        let stats=tx.memory_counts(&r,Pool::Note,&f).await.unwrap();
        assert_eq!(stats["active"],10000);assert_eq!(stats["embedded"],10000);
        drop(tx);
        let start=std::time::Instant::now();
        let ids=store.read(&ctx).await.unwrap().memory_vector_ids(&r,Pool::Note,&f,&vec).await.unwrap();
        let elapsed=start.elapsed();
        eprintln!("D27 dense 10000 x {DENSE_DIMS} top-50 {elapsed:?}");
        assert!(elapsed<std::time::Duration::from_secs(4));
        assert_eq!(ids.len(),50);assert_eq!(ids[0],"27");
        db.seed(&store,&ctx,&fence,"UPDATE app.workspace_memories SET status='deleted' WHERE id='27'").await;
        let mut read=store.read(&ctx).await.unwrap();
        let before=automatic::scans(&mut read).await;
        let start=std::time::Instant::now();
        let hydrated=read.memory_rows(&r,Pool::Note,&Filter{ids:&ids,query:None,..f},50).await.unwrap();
        let elapsed=start.elapsed();
        let scanned=automatic::scans(&mut read).await-before;
        eprintln!("D27 10k dense memory_rows recheck {elapsed:?} scanned={scanned}");
        assert!(elapsed<std::time::Duration::from_secs(2) && scanned>0 && scanned<1000);
        drop(read);
        assert_eq!(hydrated.len(),49);
        assert!(!hydrated.iter().any(|r|r.id=="27"));
        let scope=AgentScope{owner:"fixture",project:None,others:true,only:false};
        let mut read=store.read(&ctx).await.unwrap();
        let live=read.agent_recheck(&scope,&["27".into(),"28".into()]).await.unwrap();
        assert_eq!(live.iter().flatten().map(|r|r.id.as_str()).collect::<Vec<_>>(),["28"]);
        assert!(read.agent_recheck(&scope,&[]).await.unwrap().is_empty());
    }).await;
}

#[tokio::test]
async fn library_vectors_require_matching_model_width_and_live_owner() {
    use core_domain::domains::library::Vector as Query;
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, BASE).await;
        let bridge = LibraryBridge {
            wid: db.wid,
            gate: std::sync::Arc::new(Gate(false)),
        };
        let ids = vec!["doc".into(), "other".into(), "doc".into()];
        let query = Query {
            model: "v".to_string(),
            values: vec![1.],
        };
        let mut tx = store.read(&ctx).await.unwrap();
        let full = bridge.owned_snapshot(&mut tx).await.unwrap();
        assert_eq!(full.owner_user_id, "fixture");
        assert_eq!(full.source.documents[0].page.content, "secret body");
        let catalog = bridge.catalog(&mut tx).await.unwrap();
        assert_eq!(catalog.owner_user_id, "fixture");
        assert!(catalog.source.documents[0].page.content.is_empty());
        let rows = bridge.page_vectors(&mut tx, &ids, &query).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "doc");
        assert_eq!(rows[0].digest, "b".repeat(64));
        assert_eq!(rows[0].bytes, 1f32.to_le_bytes());
        assert!(
            bridge
                .page_vectors(
                    &mut tx,
                    &ids,
                    &Query {
                        model: "other".into(),
                        values: vec![1.]
                    }
                )
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            bridge
                .page_vectors(
                    &mut tx,
                    &ids,
                    &Query {
                        model: "v".into(),
                        values: vec![1., 0.]
                    }
                )
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            LibraryBridge {
                wid: Uuid::new_v4(),
                gate: bridge.gate.clone()
            }
            .page_vectors(&mut tx, &ids, &query)
            .await
            .is_err()
        );
        drop(tx);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.queue_forget(
            &JournalEntry {
                id: "q".into(),
                plan: ForgetPlan {
                    documents: vec!["doc".into()],
                    ..Default::default()
                },
            },
            None,
            Some(&FixtureCleanup),
        )
        .await
        .unwrap();
        assert!(
            bridge
                .page_vectors(&mut tx, &ids, &query)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(bridge.pages(&mut tx, &ids).await.unwrap().is_empty());
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert!(
            bridge
                .page_vectors(&mut read, &ids, &query)
                .await
                .unwrap()
                .is_empty()
        );
    })
    .await;
}

#[tokio::test]
async fn library_whole_book_excludes_concurrent_members_and_stale_deletes() {
    use core_domain::domains::library::{Change, MemoryWrite, wiki::Page};
    isolated(|db| async move {
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,WITH_BOOK).await;
        let bridge=LibraryBridge{wid:db.wid,gate:std::sync::Arc::new(Gate(false))};
        let page=Page{id:"doc".into(),version:2,..Default::default()};
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert_eq!(bridge.lock_delete_target(&mut tx,"book",true).await.unwrap(),[("doc".to_owned(),2)]);
        // Exercise SQL-level protection even for a writer outside the bridge.
        // Normal D26 and D27 mutations also take the workflow lock first.
        for sql in ["UPDATE app.memory_documents SET book_id='other' WHERE id='doc'",
                    "UPDATE app.memory_documents SET status='deleted' WHERE id='doc'",
                    "INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at,book_id)
                      VALUES(app.current_wid(),'new','personal','fixture','workspace','new','new',repeat('0',64),'{}','active',1,1,'book')"] {
            let mut other=store.write(&ctx,&fence).await.unwrap();
            sqlx::query("SET LOCAL lock_timeout='50ms'").execute(other.connection()).await.unwrap();
            let err=sqlx::query(sql).execute(other.connection()).await.unwrap_err();
            assert_eq!(err.as_database_error().unwrap().code().unwrap(),"55P03");
        }
        tx.commit().await.unwrap();
        let mut writer=store.write(&ctx,&fence).await.unwrap();
        writer.memory_document_write("fixture",&json!({"documentId":"doc","botId":"a","scope":"workspace","title":"edit","content":"new","expectedVersion":2}),None).await.unwrap();
        writer.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert_eq!(bridge.lock_delete_target(&mut tx,"doc",false).await.unwrap(),[("doc".to_owned(),3)]);
        assert!(bridge.change(&mut tx,Change::Delete{page:&page,source_book:Some("book")},"owner",3).await.is_err());
        tx.queue_forget(&JournalEntry{id:"pending".into(),plan:ForgetPlan{documents:vec!["doc".into()],..Default::default()}},None,Some(&FixtureCleanup)).await.unwrap();
        assert!(bridge.lock_delete_target(&mut tx,"book",true).await.is_err());
        assert!(bridge.lock_delete_target(&mut tx,"doc",false).await.is_err());
    }).await;
}

#[tokio::test]
async fn forgotten_private_document_keeps_only_a_deleted_receipt_anchor() {
    isolated(|db|async move {
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,r#"UPDATE app.memory_documents SET scope='bot',bot_id='b',storage_key='memory/doc',
            source_json='{"callId":"call","excerpt":"private body"}',page_slug='old-title',page_order=9,version=120 WHERE id='doc';
            INSERT INTO app.memory_document_versions SELECT app.current_wid(),'doc',i,'old text','old title',repeat('a',64) FROM generate_series(2,120) i;
            INSERT INTO app.memory_write_receipts(wid,tool_call_id,workspace_id,owner_user_id,bot_id,memory_document_id,
                expected_version,committed_version,content_hash,storage_key,result_hash,committed_at)
            VALUES(app.current_wid(),'call','personal','fixture','b','doc',119,120,repeat('a',64),'memory/doc',repeat('c',64),1)"#).await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.queue_forget(&JournalEntry{id:"anchor".into(),plan:ForgetPlan{documents:vec!["doc".into()],..Default::default()}},None,Some(&FixtureCleanup)).await.unwrap();
        tx.commit().await.unwrap();
        for page in 1..=12 {
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            let state=tx.apply_forget("fixture","anchor",None,Some(&FixtureCleanup)).await.unwrap();
            tx.commit().await.unwrap();
            if state["status"]=="completed" {
                assert!(page>1);
                break;
            }
            assert!(page<12);
            let mut read=store.read(&ctx).await.unwrap();
            assert!(read.memory_detail(&Reader::owner("fixture"),"doc",None).await.is_err());
        }
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        // The original receipt is still replayable but cannot recreate the body.
        let saved=tx.memory_document_write("fixture",&json!({"botId":"b","title":"again","content":"new content"}),Some("call")).await.unwrap();
        assert_eq!(saved,json!({"documentId":"doc","version":120,"saved":true}));
        tx.commit().await.unwrap();
        let anchor:bool=sqlx::query_scalar("SELECT d.status='deleted' AND d.title='[已遗忘]' AND d.summary='' AND d.version=121
            AND d.source_json='{}' AND d.storage_key='' AND d.access_level='L3' AND d.page_slug IS NULL AND d.page_order=0
            AND d.book_id IS NULL AND d.content_hash=$1 AND c.content='' AND r.committed_version=120
            AND r.result_hash=repeat('c',64)
            AND (SELECT count(*) FROM app.memory_document_versions v WHERE v.wid=d.wid AND v.document_id=d.id
                AND v.title='[已遗忘]' AND v.content='' AND v.content_hash=$1)=120
            AND NOT EXISTS(SELECT FROM app.memory_vectors WHERE kind='document' AND ref_id=d.id)
            AND NOT EXISTS(SELECT FROM app.memory_posting WHERE kind IN ('document','body') AND ref=d.id)
            FROM app.memory_documents d JOIN app.memory_write_receipts r ON d.wid=r.wid AND d.id=r.memory_document_id
            JOIN app.memory_content c ON d.wid=c.wid AND d.id=c.document_id WHERE r.tool_call_id='call'")
            .bind(hash("")).fetch_one(&db.admin).await.unwrap();
        assert!(anchor);
        assert!(store.read(&ctx).await.unwrap().memory_detail(&Reader::owner("fixture"),"doc",None).await.is_err());
    }).await;
}

const WITH_BOOK: &str = "INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at)
          SELECT app.current_wid(),k,'personal','fixture',k,k,'','workspace','active',1,1,1 FROM unnest(ARRAY['book','other']) k;
          UPDATE app.memory_documents SET book_id='book' WHERE id='doc'";

#[tokio::test]
async fn book_guard_checks_live_members_across_pages_and_rejects_orphans() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,WITH_BOOK).await;
        let bridge=LibraryBridge{wid:db.wid,gate:std::sync::Arc::new(Gate(false))};
        let prior=bridge.catalog(&mut store.read(&ctx).await.unwrap()).await.unwrap().source.documents;
        assert_eq!(prior.len(),1);
        // Add members after approval without changing the parent version.
        db.seed(&store,&ctx,&fence,"INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at,book_id,version)
            SELECT app.current_wid(),'x'||i,'personal','fixture','workspace','x','x'||i,repeat('0',64),'{}','active',1,1,'book',i
              FROM generate_series(1,129) i;
            INSERT INTO app.memory_content SELECT app.current_wid(),'x'||i,'page' FROM generate_series(1,129) i;").await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let locked=bridge.lock_delete_target(&mut tx,"book",true).await.unwrap();
        let mut expected:Vec<_>=(1..=129).map(|i|(format!("x{i}"),i)).collect();
        expected.push(("doc".into(),2));
        expected.sort();
        assert_eq!(locked,expected);
        assert_ne!(locked.len(),prior.len());
        tx.commit().await.unwrap();
        for update in [
            "UPDATE app.memory_documents SET scope='bot' WHERE id='doc'",
            "UPDATE app.memory_documents SET bot_id='a' WHERE id='doc'",
            "UPDATE app.memory_documents SET scope='bot',bot_id='a' WHERE id='doc'",
            "UPDATE app.memory_documents SET owner_user_id='other' WHERE id='doc'",
            "UPDATE app.memory_documents SET workspace_id='foreign' WHERE id='doc'",
            "UPDATE app.kb_books SET status='deleted' WHERE id='book'",
            "UPDATE app.kb_books SET owner_user_id='other' WHERE id='book'",
            "DELETE FROM app.kb_books WHERE id='book'",
        ] {
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            let err=sqlx::query(update).execute(tx.connection()).await.unwrap_err();
            assert_eq!(err.as_database_error().unwrap().code().unwrap(),"23503","{update}");
        }
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let plan=ForgetPlan{documents:vec!["x99".into()],..Default::default()};
        tx.queue_forget(&JournalEntry{id:"blocked".into(),plan},None,Some(&FixtureCleanup)).await.unwrap();
        assert!(bridge.lock_delete_target(&mut tx,"book",true).await.is_err());
        drop(tx);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert_eq!(bridge.lock_delete_target(&mut tx,"book",true).await.unwrap(),expected);
        sqlx::query("UPDATE app.memory_documents SET status='deleted' WHERE book_id='book'").execute(tx.connection()).await.unwrap();
        sqlx::query("UPDATE app.kb_books SET status='deleted' WHERE id='book'").execute(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let err=sqlx::query("UPDATE app.memory_documents SET status='active' WHERE id='doc'").execute(tx.connection()).await.unwrap_err();
        assert_eq!(err.as_database_error().unwrap().code().unwrap(),"23503");
    }).await;
}

#[tokio::test]
async fn direct_page_move_never_waits_back_on_a_locked_book() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, BASE).await;
        db.seed(&store, &ctx, &fence, WITH_BOOK).await;
        let bridge = LibraryBridge {
            wid: db.wid,
            gate: std::sync::Arc::new(Gate(false)),
        };
        // Reproduce the inversion: one writer owns a book and is about to
        // lock its pages, a direct SQL client already owns the child row.
        let mut deleting = store.write(&ctx, &fence).await.unwrap();
        deleting.lock_workflow().await.unwrap();
        sqlx::query("SELECT id FROM app.kb_books WHERE id='book' FOR UPDATE")
            .execute(deleting.connection())
            .await
            .unwrap();
        let mut moving = store.write(&ctx, &fence).await.unwrap();
        sqlx::query("SELECT id FROM app.memory_documents WHERE id='doc' FOR UPDATE")
            .execute(moving.connection())
            .await
            .unwrap();
        let (locked, conflict) = tokio::join!(
            bridge.lock_delete_target(&mut deleting, "book", true),
            sqlx::query("UPDATE app.memory_documents SET book_id='other' WHERE id='doc'")
                .execute(moving.connection())
        );
        assert_eq!(
            conflict
                .unwrap_err()
                .as_database_error()
                .unwrap()
                .code()
                .unwrap(),
            "55P03"
        );
        assert_eq!(locked.unwrap(), [("doc".to_owned(), 2)]);
        drop(moving);
        deleting.commit().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.memory_documents SET book_id='other' WHERE id='doc'",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(
            bridge
                .lock_delete_target(&mut tx, "book", true)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            bridge
                .lock_delete_target(&mut tx, "other", true)
                .await
                .unwrap(),
            [("doc".to_owned(), 2)]
        );
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn batch_title_index_is_bounded_without_analyze() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
          INSERT INTO app.users VALUES(app.current_wid(),'fixture','active')").await;
        for lo in (1..=500).step_by(50) {
            db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at)
              SELECT app.current_wid(),i::text,'personal','fixture','workspace','',i::text,repeat('a',64),'{{}}','active',1,1 FROM generate_series({lo},{}) i",lo+49)).await;
        }
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        for (i,title) in ["导入标题甲","替换标题乙"].iter().enumerate(){
            let sql="EXPLAIN (ANALYZE,FORMAT JSON) UPDATE app.memory_documents SET title=$1||id WHERE wid=app.current_wid()";
            let explain:Value=sqlx::query_scalar(sql).bind(title).fetch_one(tx.connection()).await.unwrap();
            let trigger=explain[0]["Triggers"].as_array().unwrap().iter().find(|t|t["Trigger Name"]=="index_doc").unwrap();
            let ms=trigger["Time"].as_f64().unwrap();
            eprintln!("D27 index_doc batch={i} rows=500 trigger_ms={ms:.3} statement_ms={}",explain[0]["Execution Time"]);
            assert_eq!(trigger["Calls"].as_f64(),Some(1.));
            assert!(ms<500.);
            let counts:(i64,i64)=sqlx::query_as("SELECT count(*) FILTER(WHERE gram='导入'),count(*) FILTER(WHERE gram='替换') FROM app.memory_posting WHERE kind='document'")
                .fetch_one(tx.connection()).await.unwrap();
            assert_eq!(counts,if i==0{(500,0)}else{(0,500)});
            let scans:i64=sqlx::query_scalar("SELECT idx_scan FROM pg_stat_xact_user_tables WHERE relname='memory_posting'").fetch_one(tx.connection()).await.unwrap();
            assert!(scans>0,"no memory_ref probe");
            tx.commit().await.unwrap();
            tx=store.write(&ctx,&fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
        }
        sqlx::query("UPDATE app.memory_documents SET status='deleted' WHERE id='1'").execute(tx.connection()).await.unwrap();
        let empty:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.memory_posting WHERE kind='document' AND ref='1')").fetch_one(tx.connection()).await.unwrap();
        assert!(empty);
    }).await;
}

#[tokio::test]
async fn memory_attachment_ownership_fast_paths_and_scoped_verification() {
    use core_domain::{
        access::{Grant, GrantVerifier, SignedEnvelope, Verification},
        domains::attachments::Record,
        ports::{Authorize, Call},
    };
    use core_wire::{
        domains::attachments::File,
        internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
        public::RouteId,
    };
    struct JobAuth(Uuid);
    impl GrantVerifier for JobAuth {
        async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(req.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::Job("attachments.archive".into()),
                Default::default(),
                1,
                None,
            ))
        }
    }
    isolated(|db| async move {
        let store = db.store().await;
        let raw = serde_json::to_vec(&RouteEnvelope {
            version: ROUTE_VERSION,
            wid: db.wid,
            target: Target::Workspace,
            route: "POST /fixture".into(),
            session_id: None,
            session_version: None,
            cut_epoch: 1,
            request_id: Uuid::new_v4(),
            deadline: i64::MAX,
            nonce: "test".into(),
        })
        .unwrap();
        let ctx = JobAuth(db.wid)
            .check(
                SignedEnvelope {
                    raw: &raw,
                    signature: b"fixture",
                },
                "POST",
                RouteId("/fixture"),
                &call(),
            )
            .await
            .unwrap();
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let seed_sql = r#"
          INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
          INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
          INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'a','local-owner','active');
          INSERT INTO app.workspace_memory_settings(wid,id,enabled) VALUES(app.current_wid(),1,1);
          INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES(app.current_wid(),'a',1,0);
          INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'a','local-owner');
          INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'chat','a','local-owner','open');
          INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms)
            VALUES(app.current_wid(),'m1','a','local-owner',1,'chat','user','message','s1','src1',10);
          INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
            VALUES
              (app.current_wid(),'f-ok','a','fact','ok','fact body',
               jsonb_build_array(jsonb_build_object('id','m1','hash',encode(sha256(convert_to('src1','UTF8')),'hex')))::text,1,1),
              (app.current_wid(),'f-bad','a','fact','bad','bad body',
               jsonb_build_array(jsonb_build_object('id','m1','hash','deadbeef'))::text,1,1),
              (app.current_wid(),'t-ok','a','topic','ok','see /api/attachments/aa11 here',
               jsonb_build_array(jsonb_build_object('id','m1','hash',encode(sha256(convert_to('src1','UTF8')),'hex')))::text,1,1),
              (app.current_wid(),'t-incomplete','a','topic','inc','see /api/attachments/aa11 here',
               jsonb_build_array(jsonb_build_object('id','m1','hash',encode(sha256(convert_to('src1','UTF8')),'hex')))::text,1,1);
          INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary,owner,sensitivity,parent_id)
            VALUES
              (app.current_wid(),'t-ok','a','s','user','normal',NULL),
              (app.current_wid(),'t-incomplete','a','s','user','normal',NULL);
          INSERT INTO app.assistant_topic_evidence
            VALUES
              (app.current_wid(),'t-ok','f-ok',0),
              (app.current_wid(),'t-incomplete','f-bad',0);
          INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at,access_level,version,summary)
            VALUES(app.current_wid(),'doc1','personal','local-owner','workspace','d','doc1',repeat('a',64),'{}','active',1,1,'L2',1,'');
          INSERT INTO app.memory_content VALUES(app.current_wid(),'doc1','doc /api/attachments/aa22');
          INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,bot_id,kind,title,content,tags_json,source_kind,source_ref,sensitivity,status,content_hash,created_at,updated_at)
            VALUES(app.current_wid(),'note1','personal','local-owner','workspace',NULL,'note','n','note /api/attachments/aa33','[]','user','manual','normal','active',repeat('c',64),1,1);
          INSERT INTO app.conversation_episodes(wid,id,bot_id,conversation_id,first_entry,last_entry,started_at,ended_at,title,summary,open_items,refs_json,tokens,created_at,brief,detail_json)
            VALUES(app.current_wid(),'ep1','a','chat','e1','e2',5,15,'ep','see /api/attachments/aa44','','[]',10,20,'','{}');
        "#;
        db.seed(&store, &ctx, &fence, seed_sql).await;

        let make = |id: &str| Record {
            file: File {
                id: id.into(),
                bot_id: "a".into(),
                name: "x.png".into(),
                mime: "image/png".into(),
                size: 1,
            },
            session: "chat".into(),
            message: None,
        };

        let mut tx = store.read(&ctx).await.unwrap();
        // Verify jit=off is configured on scoped transactions.
        let jit: String = sqlx::query_scalar("SHOW jit")
            .fetch_one(tx.connection())
            .await
            .unwrap();
        assert_eq!(jit, "off");

        // Unreferenced attachment hits all fast-path short-circuits cleanly.
        assert!(!tx.memory_attachment_retained(&make("aa99")).await.unwrap());

        // Verified user topic with valid evidence retains aa11; incomplete topic is excluded.
        let own1 = tx
            .memory_attachment_ownership(&make("aa11"), None)
            .await
            .unwrap();
        assert_eq!(own1.user_topics, vec!["t-ok".to_owned()]);
        assert!(tx.memory_attachment_retained(&make("aa11")).await.unwrap());

        // Document, workspace note, and episode retention still match cleanly.
        let own2 = tx
            .memory_attachment_ownership(&make("aa22"), None)
            .await
            .unwrap();
        assert_eq!(own2.workspace_documents, vec!["doc1".to_owned()]);
        let own3 = tx
            .memory_attachment_ownership(&make("aa33"), None)
            .await
            .unwrap();
        assert_eq!(own3.shared_notes, vec!["note1".to_owned()]);
        let own4 = tx
            .memory_attachment_ownership(&make("aa44"), None)
            .await
            .unwrap();
        assert_eq!(own4.bot_episodes, vec![("ep1".to_owned(), "a".to_owned())]);

        // Migration 1009 index exists on app.message.
        let has_idx: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pg_indexes WHERE schemaname='app' AND tablename='message' AND indexname='memory_episode_messages')",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(has_idx);
    })
    .await;
}
