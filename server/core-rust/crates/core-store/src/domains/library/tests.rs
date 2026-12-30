use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{Database, call, isolated},
};
use core_domain::{
    access::{
        Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification, WorkspaceContext,
    },
    ports::{Authorize, Call},
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
struct Owner(Uuid);
impl GrantVerifier for Owner {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::User("local-owner".into()),
            Default::default(),
            1,
            Some(Session {
                id: "owner".into(),
                version: 1,
            }),
        ))
    }
}
async fn context(wid: Uuid) -> WorkspaceContext {
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: Some("owner".into()),
        session_version: Some(1),
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "test".into(),
    })
    .expect("request");
    Owner(wid)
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
        .expect("authorized")
}
use uuid::Uuid;
#[tokio::test]
async fn rollback_revoke_and_late_completion() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        assert!(db.other.write(&ctx, &fence).await.is_err());
        assert!(
            owner(
                &ctx,
                &Snapshot {
                    owner_user_id: "local-owner".into(),
                    finance_session: true,
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            owner(
                &crate::test_support::workspace(db.wid, 1).0,
                &Snapshot {
                    owner_user_id: "other".into(),
                    ..Default::default()
                }
            )
            .is_err()
        );
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
         INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,
             source_json,status,created_at,updated_at,version,access_level,summary)
           VALUES(app.current_wid(),'doc','personal','local-owner','workspace','title','doc',repeat('a',64),'{}','active',1,1,1,'L1','abstract');
         INSERT INTO app.memory_content(wid,document_id,content) VALUES(app.current_wid(),'doc','old');
         INSERT INTO app.library_drafts(wid,chapter_id,fingerprint,ciphertext,failures,next_at) VALUES(app.current_wid(),'ch','f',NULL,0,0);
         INSERT INTO app.library_inputs VALUES(app.current_wid(),'document:doc','ch');
         INSERT INTO app.document_chunks VALUES(app.current_wid(),'doc',0,'',1,1,'old','a',0);
         INSERT INTO app.document_chunk_vectors VALUES(app.current_wid(),'doc',0,0,'m',1,decode('0000803f','hex'),'a',0);
         INSERT INTO app.matter_vectors VALUES(app.current_wid(),'doc',0,'m',1,decode('0000803f','hex'),'b');").await;
        let old = store
            .read(&ctx)
            .await
            .unwrap()
            .library_due(1)
            .await
            .unwrap()
            .remove(0);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        let revoke =
            "UPDATE app.memory_documents SET access_level='L3' WHERE wid=app.current_wid()";
        sqlx::query(revoke).execute(tx.connection()).await.unwrap();
        drop(tx);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        let count = "SELECT (SELECT count(*) FROM app.library_inputs)+(SELECT count(*) FROM app.library_drafts)+(SELECT count(*) FROM app.document_chunks)+(SELECT count(*) FROM app.document_chunk_vectors)+(SELECT count(*) FROM app.matter_vectors)";
        assert_eq!(
            sqlx::query_scalar::<_, i64>(count)
                .fetch_one(tx.connection())
                .await
                .unwrap(),
            5
        );
        let chapter = core_domain::domains::library::shelf::Chapter {
            id: "ch".into(),
            title: "draft".into(),
            sources: vec![],
            material: json!({"item":{"id":"document:doc"}}),
            paragraphs: vec![],
            fingerprint: "f".into(),
            meta: json!({}),
        };
        assert!(tx.library_idle().await.unwrap());
        let (_, old_token) = tx.library_draft(&chapter, "b", 10).await.unwrap().unwrap();
        sqlx::query(revoke).execute(tx.connection()).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>(count)
                .fetch_one(tx.connection())
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT summary FROM app.memory_documents")
                .fetch_one(tx.connection())
                .await
                .unwrap(),
            ""
        );
        assert!(
            !tx.library_finish_index(&old, None, &[], &[], 1)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let (_, new_token) = tx.library_draft(&chapter, "b", 10).await.unwrap().unwrap();
        assert_ne!(old_token, new_token);
        let cipher = WorkspaceCipher::from_root(&[55; 32], None).unwrap();
        tx.library_edition(
            &chapter,
            0,
            old_token,
            Some(cipher.encrypt("old").unwrap()),
            10,
        )
        .await
        .unwrap();
        assert_eq!(
            tx.library_draft(&chapter, "b", 10).await.unwrap(),
            Some((0, new_token))
        );
        tx.library_edition(
            &chapter,
            0,
            new_token,
            Some(cipher.encrypt("new").unwrap()),
            10,
        )
        .await
        .unwrap();
        assert!(tx.library_draft(&chapter, "b", 10).await.unwrap().is_none());
        let current = tx.library_due(1).await.unwrap().remove(0);
        let page = Page {
            id: "doc".into(),
            content: "new".into(),
            ..Default::default()
        };
        let lines = [work::Line {
            chunk: 0,
            line: 0,
            text: "new".into(),
        }];
        let vectors = [Vector {
            model: "m".into(),
            values: vec![1.0],
        }];
        assert!(
            tx.library_finish_index(&current, Some(&page), &lines, &vectors, 1)
                .await
                .unwrap()
        );
        assert!(
            !tx.library_finish_index(&current, Some(&page), &lines, &vectors, 1)
                .await
                .unwrap()
        );
        assert_eq!(
            tx.library_vectors(&["doc".into()], &vectors[0])
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            tx.library_vectors(&[], &vectors[0])
                .await
                .unwrap()
                .is_empty()
        );
        tx.commit().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.memory_documents SET summary='new abstract' WHERE wid=app.current_wid()",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        sqlx::query(
            "UPDATE app.memory_content SET content='withdrawn' WHERE wid=app.current_wid()",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT summary FROM app.memory_documents")
                .fetch_one(tx.connection())
                .await
                .unwrap(),
            ""
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(count)
                .fetch_one(tx.connection())
                .await
                .unwrap(),
            0
        );
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}
#[tokio::test]
async fn library_work_plan_and_restartable_matter_cursor() {
    isolated(|db|async move{
        let ctx=context(db.wid).await;let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())").await;
        for i in 0..10{
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            sqlx::query("INSERT INTO app.library_work(wid,kind,ref,due_at) SELECT app.current_wid(),'document',n::text,n FROM generate_series($1::int,$2::int) n").bind(i*1000).bind(i*1000+999).execute(tx.connection()).await.unwrap();
            tx.commit().await.unwrap();
        }
        sqlx::query("ANALYZE app.library_work").execute(&db.admin).await.unwrap();
        let mut read=store.read(&ctx).await.unwrap();
        let plan:Value=sqlx::query_scalar("EXPLAIN (ANALYZE, FORMAT JSON) SELECT kind,ref,ticket FROM app.library_work WHERE wid=$1 AND due_at<=$2 ORDER BY due_at,kind,ref LIMIT 16").bind(db.wid).bind(9999_i64).fetch_one(read.connection()).await.unwrap();
        assert!(plan.to_string().contains("library_work_due"),"{plan}");
        assert_eq!(read.library_due(9999).await.unwrap().len(),16);
        drop(read);
        let folders=[("repo".to_owned(),"bot".to_owned())];
        let legacy=(2,"t0".to_owned());let end=(5,"t2".to_owned());
        let mut tx=store.write(&ctx,&fence).await.unwrap();tx.ensure_library_settings().await.unwrap();
        let cursor=tx.library_folders(&folders,&legacy,10).await.unwrap().remove(0);
        assert_eq!(cursor.covered,legacy);
        tx.library_progress(&cursor,end.clone(),10,true,None).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();tx.ensure_library_settings().await.unwrap();
        assert!(tx.library_folders(&folders,&legacy,600009).await.unwrap().is_empty());
        let retry=tx.library_folders(&folders,&legacy,600010).await.unwrap().remove(0);
        assert_eq!(retry.retry,end);assert_eq!(retry.covered,legacy);
        tx.library_progress(&retry,end.clone(),600010,false,None).await.unwrap();
        assert!(tx.library_progress(&retry,end.clone(),600010,false,None).await.is_err());
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();tx.ensure_library_settings().await.unwrap();
        let current=tx.library_folders(&folders,&legacy,600011).await.unwrap().remove(0);
        assert_eq!(current.covered,end);assert_eq!(current.failures,0);
    }).await
}

use crate::postgres::PgRead;
struct CatalogReader(std::sync::atomic::AtomicUsize);
impl Policy for CatalogReader {
    fn looks_secret(&self, _: &str) -> bool {
        false
    }
    fn sensitive_words(&self, _: &str) -> Vec<String> {
        vec![]
    }
    fn permission_memory(&self, _: &str) -> bool {
        false
    }
}
fn doc(i: i32, content: String) -> Document {
    Document {
        book_id: Some("atlas".into()),
        scope: "workspace".into(),
        bot_id: None,
        bot_name: None,
        page: Page {
            id: format!("d{i}"),
            slug: format!("p{i}"),
            title: format!("合成页{i}"),
            version: 1,
            page_order: i.into(),
            content,
            access_level: "L1".into(),
            ..Default::default()
        },
    }
}
impl Sources<PgRead> for CatalogReader {
    fn note_index_input<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: &'a str,
    ) -> Reply<'a, Option<NoteIndexInput>> {
        Box::pin(async { Ok(None) })
    }
    fn snapshot<'a>(&'a self, _: &'a mut PgRead) -> Reply<'a, Snapshot> {
        panic!("unexpected full snapshot")
    }
    fn lexical_pages<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: &'a str,
        _: &'a [String],
    ) -> Reply<'a, Vec<String>> {
        panic!("unexpected search")
    }
    fn page_vectors<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: &'a [String],
        _: &'a Vector,
    ) -> Reply<'a, Vec<search::PageVector>> {
        panic!("unexpected vectors")
    }
    fn catalog<'a>(&'a self, tx: &'a mut PgRead) -> Reply<'a, Snapshot> {
        Box::pin(async move {
            let mut s = Snapshot {
                workspace: "w".into(),
                owner_user_id: "local-owner".into(),
                enabled: true,
                ..Default::default()
            };
            let mut after = 0i32;
            loop {
                let ids:Vec<i32>=sqlx::query_scalar("SELECT n FROM app.catalog_fixture WHERE wid=app.current_wid() AND n>$1 ORDER BY n LIMIT 256")
                .bind(after).fetch_all(tx.connection()).await.map_err(crate::postgres::db_error)?;
                if ids.is_empty() {
                    break;
                }
                after = *ids.last().unwrap();
                s.documents
                    .extend(ids.into_iter().map(|i| doc(i, String::new())));
            }
            Ok(s)
        })
    }
    fn pages<'a>(&'a self, tx: &'a mut PgRead, ids: &'a [String]) -> Reply<'a, Vec<Document>> {
        Box::pin(async move {
            assert!(ids.len() <= 32);
            let ids = ids
                .iter()
                .map(|id| id[1..].parse::<i32>().unwrap())
                .collect::<Vec<_>>();
            let rows=sqlx::query_as::<_,(i32,String)>("SELECT n,body FROM app.catalog_fixture WHERE wid=app.current_wid() AND n=ANY($1) LIMIT 32").bind(ids)
            .fetch_all(tx.connection()).await.map_err(crate::postgres::db_error)?;
            self.0
                .fetch_add(rows.len(), std::sync::atomic::Ordering::SeqCst);
            Ok(rows.into_iter().map(|(i, body)| doc(i, body)).collect())
        })
    }
}

#[tokio::test]
async fn ten_thousand_page_catalog_reads_only_requested_bodies() {
    use std::sync::atomic::Ordering;
    use std::time::Instant;
    crate::postgres::fixture::isolated_with_memory_double(|db|async move{
        let ctx=context(db.wid).await;let store=db.store().await;let fence=ctx.claim(&store,&call()).await.unwrap();
        sqlx::raw_sql("CREATE TABLE app.catalog_fixture(wid uuid,n int,body text,PRIMARY KEY(wid,n));
         SELECT control.protect('app.catalog_fixture'), control.guard('app.catalog_fixture');
         SELECT control.provision(wid,login,purpose) FROM control.principal WHERE purpose='runtime';").execute(&db.admin).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,index_document_id,status,version,created_at,updated_at)
             VALUES(app.current_wid(),'atlas','w','local-owner','atlas','合成书','', 'workspace','d1','active',1,1,1);
            INSERT INTO app.catalog_fixture SELECT app.current_wid(),n,repeat('示例',128)||' [[p'||(n%10000+1)||']]' FROM generate_series(1,10000)n;").await;
        let b=Book{id:"atlas".into(),scope:"workspace".into(),index_document_id:Some("d1".into()),..Default::default()};
        for from in (1..=10000).step_by(500){
            let mut tx=store.write(&ctx,&fence).await.unwrap();tx.ensure_library_settings().await.unwrap();
            let rows=sqlx::query_as::<_,(i32,String)>("SELECT n,body FROM app.catalog_fixture WHERE wid=app.current_wid() AND n>=$1 ORDER BY n LIMIT 500")
                .bind(from).fetch_all(tx.connection()).await.unwrap();
            let pages=rows.into_iter().map(|(n,body)|doc(n,body).page).collect::<Vec<_>>();
            tx.library_cache_pages(&b,&pages).await.unwrap();
            tx.commit().await.unwrap();
            // The fixture has no runtime renewal job. Keep its original
            // lease alive during setup, outside the timed catalog reads.
            if (from - 1) / 500 % 5 == 4 {
                store.renew(&ctx, &fence).await.unwrap();
            }
        }
        sqlx::raw_sql("ANALYZE app.library_page_catalog;ANALYZE app.catalog_fixture").execute(&db.admin).await.unwrap();
        let mut tx=store.read(&ctx).await.unwrap();
        let plan:Value=sqlx::query_scalar("EXPLAIN (ANALYZE,FORMAT JSON) SELECT document_id,book_id,scope,version,meta FROM app.library_page_catalog WHERE wid=$1 AND document_id=ANY($2) LIMIT 256")
            .bind(db.wid).bind((1..257).map(|i|format!("d{i}")).collect::<Vec<_>>()).fetch_one(tx.connection()).await.unwrap();
        assert!(plan.to_string().contains("library_page_catalog_pkey"),"{plan}");
        let reader=CatalogReader(Default::default());
        let start=Instant::now();
        let mut inv=tx.library_catalog(&reader,&WorkspaceCipher::from_root(&[4;32],None).unwrap()).await.unwrap();
        assert_eq!(inv.books[0].summary()["pageCount"],10000);
        drop(tx); // The list, TOC and subsequent read are separate requests.
        let headers=start.elapsed();
        let shelf=inv.catalog(&reader);
        assert_eq!(array(&shelf["books"][0]["chapters"]).len(),10000);
        let summary=start.elapsed()-headers;
        drop(shelf);
        let b=&mut inv.books[0];
        let toc=b.toc();
        let toc_time=start.elapsed()-summary-headers;
        assert_eq!(array(&toc["pages"]).len(),10000);
        assert_eq!(toc["pages"][9999]["outLinkCount"],1);
        assert!(array(&toc["orphanSlugs"]).is_empty());
        assert_eq!(reader.0.load(Ordering::SeqCst),0);
        assert!(b.pages.iter().all(|p|p.content.capacity()==0));
        let page=Instant::now();
        let mut tx=store.read(&ctx).await.unwrap();
        tx.library_load_pages(&reader,b,9234..9235).await.unwrap();
        assert_eq!(reader.0.load(Ordering::SeqCst),1);
        let detail=b.detail(9234);
        assert_eq!(detail["backLinks"][0]["pageSlug"],"p9234");
        assert_eq!(detail["outLinks"][0]["pageSlug"],"p9236");
        assert!(string(&detail["content"]).starts_with("示例"));
        let detail_time=page.elapsed();
        drop(tx);
        db.seed(&store,&ctx,&fence,"DELETE FROM app.library_page_catalog WHERE document_id='d3';
            UPDATE app.library_page_catalog SET version=0 WHERE document_id='d4'").await;
        let mut tx=store.read(&ctx).await.unwrap();
        let repaired=tx.library_catalog(&reader,&WorkspaceCipher::from_root(&[4;32],None).unwrap()).await.unwrap();
        assert_eq!(reader.0.load(Ordering::SeqCst),3);
        assert_eq!(repaired.books[0].pages.len(),10000);
        assert!(repaired.books[0].pages.iter().all(|p|p.content.capacity()==0 && p.catalog.is_some()));
        eprintln!("D26 10000 pages headers={headers:?} shelf={summary:?} toc={toc_time:?} detail={:?} bodies=0/1, repair=2 library_page_catalog_pkey",detail_time);
    }).await
}

#[tokio::test]
async fn automatic_version_coalesces_without_privacy_reset() {
    isolated(|db|async move{
        let ctx=context(db.wid).await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        // D27's source tables and the privacy branch of its content trigger.
        db.seed(&store,&ctx,&fence,r#"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.memory_privacy_maintenance(wid,id,active) VALUES(app.current_wid(),1,0);
            INSERT INTO app.memory_documents(wid,id,status,scope,bot_id,book_id,title,access_level,summary,version,content_hash,workspace_id,owner_user_id,storage_key,source_json,created_at,updated_at) VALUES(app.current_wid(),'d','active','workspace',NULL,NULL,'title','L1','',1,repeat('a',64),'w','local-owner','d','{}',1,1);
            INSERT INTO app.memory_content VALUES(app.current_wid(),'d','initial');
            INSERT INTO app.matter_pages(wid,document_id,project_key,aliases_json,open,ongoing,concluded_at,turns_json,absorbed_json,auto_version,edits_json,updated_at)
            VALUES(app.current_wid(),'d','project','[]','',false,1,'[]','[]',1,'{}',1);"#).await;
        let head="SELECT revision,privacy_epoch FROM app.sync_head WHERE wid=app.current_wid()";
        let initial=sqlx::query_as::<_,(i64,i64)>(head).fetch_one(store.read(&ctx).await.unwrap().connection()).await.unwrap();
        for (step,sql) in [
            r#"UPDATE app.memory_documents SET version=2,source_json='{"actor":"nexagent-matters"}';
            UPDATE app.memory_content SET content='next';
            INSERT INTO app.memory_document_versions VALUES(app.current_wid(),'d',2,'next','title',repeat('a',64));
            UPDATE app.matter_pages SET auto_version=2;UPDATE app.matter_pages SET updated_at=2;"#,
            "UPDATE app.memory_content SET content='redacted';UPDATE app.matter_pages SET updated_at=3;",
            r#"UPDATE app.memory_documents SET version=3,source_json='{"actor":"owner"}';
            UPDATE app.memory_content SET content='manual'; UPDATE app.matter_pages SET updated_at=4;"#,
            "DELETE FROM app.memory_content;DELETE FROM app.matter_pages;"
        ].iter().enumerate(){
            db.seed(&store,&ctx,&fence,sql).await;
            let current=sqlx::query_as::<_,(i64,i64)>(head).fetch_one(store.read(&ctx).await.unwrap().connection()).await.unwrap();
            assert_eq!(current,(initial.0+step as i64+1,initial.1+step as i64));
        }
    }).await
}

#[tokio::test]
async fn reminder_persists_one_zone_across_dst() {
    isolated(|db| async move {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let cipher = WorkspaceCipher::from_root(&[42; 32], None).unwrap();
        let mut prefs = reminders::Reminders::load(
            0,
            json!({"options":{"enabled":true,"timeZone":"America/New_York","hour":10}}),
            &cipher,
        )
        .unwrap();
        let before = 1_772_895_600_000i64;
        let mut writer = store.write(&ctx, &fence).await.unwrap();
        writer.ensure_library_settings().await.unwrap();
        writer
            .library_save_reminders(&mut prefs, &cipher, before)
            .await
            .unwrap();
        writer.commit().await.unwrap();
        let prefs = store
            .read(&ctx)
            .await
            .unwrap()
            .library_reminders(&cipher)
            .await
            .unwrap();
        for (delta, hour_ten) in [(0, true), (23, true), (24, false)] {
            assert_eq!(prefs.due(before + delta * 3600000).unwrap(), hour_ten)
        }
    })
    .await
}

#[tokio::test]
async fn command_receipt_commits_with_book_and_retires_payload() {
    isolated(|db| async move {
        let ctx=context(db.wid).await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())").await;
        let cipher=WorkspaceCipher::from_root(&[6;32],None).unwrap();
        let receipt=core_domain::legacy_digest::hash("receipt");
        let request=core_domain::legacy_digest::hash("request");
        let book=Book{id:"demo".into(),title:"测试".into(),slug:"demo".into(),scope:"workspace".into(),..Default::default()};
        let mut inv=Inventory::default();
        inv.source.workspace="w".into();
        let page=Page{id:"a".into(),slug:"a".into(),title:"测试页".into(),content:"合成原文".into(),version:1,..Default::default()};
        let data=json!({"receipt":receipt,"request":request,"response":page.content,"refs":[{"book":"demo","doc":"a"}]});
        for commit in [false,true]{
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            tx.ensure_library_settings().await.unwrap();
            tx.insert_book(&inv,&book,100).await.unwrap();
            tx.library_cache_pages(&book,std::slice::from_ref(&page)).await.unwrap();
            tx.library_command_save(&receipt,&request,Some(&data),&cipher,100).await.unwrap();
            if commit{tx.commit().await.unwrap();}else{drop(tx)}
            let mut read=store.read(&ctx).await.unwrap();
            let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.kb_books WHERE wid=app.current_wid() AND id='demo')")
                .fetch_one(read.connection()).await.unwrap();
            assert_eq!(exists,commit);
            assert_eq!(read.library_command_result(&receipt,&request,&cipher).await.unwrap(),commit.then(||data.clone()));
        }
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        let raw:String=sqlx::query_scalar("SELECT ciphertext FROM app.library_command_results WHERE wid=app.current_wid()").fetch_one(tx.connection()).await.unwrap();
        assert!(!raw.contains("合成原文"));
        tx.library_invalidate("a",true).await.unwrap();
        tx.commit().await.unwrap();
        let mut read=store.read(&ctx).await.unwrap();
        assert_eq!(read.library_command_result(&receipt,&request,&cipher).await,Err(CoreError::Forbidden));
        let counts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.library_command_receipts),(SELECT count(*) FROM app.library_command_results),(SELECT count(*) FROM app.library_command_refs)")
            .fetch_one(read.connection()).await.unwrap();
        assert_eq!(counts,(1,0,0));
    }).await;
}

#[tokio::test]
async fn command_replay_and_revocation_use_indexes() {
    isolated(|db|async move{
        let ctx=context(db.wid).await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())").await;
        for i in 0..10{
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            tx.ensure_library_settings().await.unwrap();
            for sql in [
                "INSERT INTO app.library_command_receipts SELECT app.current_wid(),lpad(n::text,64,'0'),repeat('a',64),n FROM generate_series($1::int,$2::int)n",
                "INSERT INTO app.library_command_results SELECT app.current_wid(),lpad(n::text,64,'0'),'fixture' FROM generate_series($1::int,$2::int)n",
                "INSERT INTO app.library_command_refs SELECT app.current_wid(),lpad(n::text,64,'0'),'book','d'||n FROM generate_series($1::int,$2::int)n"
            ]{
                sqlx::query(sql).bind(i*1000).bind(i*1000+999).execute(tx.connection()).await.unwrap();
            }
            tx.commit().await.unwrap();
        }
        sqlx::raw_sql("ANALYZE app.library_command_receipts;ANALYZE app.library_command_results;ANALYZE app.library_command_refs;").execute(&db.admin).await.unwrap();
        let mut tx=store.read(&ctx).await.unwrap();
        for (sql,index) in [
            ("EXPLAIN (ANALYZE,FORMAT JSON) SELECT k.request_hash,r.ciphertext FROM app.library_command_receipts k LEFT JOIN app.library_command_results r USING(wid,receipt) WHERE k.wid=$1 AND k.receipt=lpad('1234',64,'0')","library_command_receipts_pkey"),
            ("EXPLAIN (ANALYZE,FORMAT JSON) SELECT r.receipt FROM app.library_command_results r JOIN app.library_command_refs d USING(wid,receipt) WHERE d.wid=$1 AND d.book_id='book' AND d.document_id IN ('','d1234')","library_command_page"),
        ]{
            let plan:Value=sqlx::query_scalar(sql).bind(db.wid).fetch_one(tx.connection()).await.unwrap();
            let plan=plan.to_string();
            let indexed = plan.contains(index) || (index=="library_command_page" && plan.contains("library_command_doc"));
            assert!(indexed && !plan.contains("Seq Scan"),"{plan}");
        }
    }).await;
}

#[tokio::test]
async fn deletion_locks_only_the_approved_book_by_primary_key() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        for start in (0..10000).step_by(500) {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.ensure_library_settings().await.unwrap();
            sqlx::query(
                "INSERT INTO app.kb_books
                 (wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at)
                 SELECT app.current_wid(),'b'||i,'w','local-owner','s'||i,'合成书'||i,'','workspace','active',1,i,i
                 FROM generate_series($1::int,$2::int) i",
            )
            .bind(start).bind(start+499).execute(tx.connection()).await.unwrap();
            tx.commit().await.unwrap();
        }
        sqlx::query("ANALYZE app.kb_books")
            .execute(&db.admin)
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        let sql = format!(
            "EXPLAIN (ANALYZE,FORMAT JSON) {}",
            super::commands::LOCK_DELETE_BOOK
        );
        let plan: Value = sqlx::query_scalar(&sql)
            .bind(db.wid)
            // EXPLAIN ANALYZE acquires the lock too. Use another book so
            // this query cannot mask a missing lock in the call below.
            .bind("b1111")
            .fetch_one(tx.connection())
            .await
            .unwrap();
        let plan = plan.to_string();
        assert!(
            plan.contains("kb_books_pkey") && !plan.contains("Seq Scan"),
            "{plan}"
        );
        tx.library_lock_delete_book("b5555").await.unwrap();
        let visible: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM app.kb_books WHERE wid=$1 AND id IN ('b5555','b5556')
             FOR UPDATE SKIP LOCKED",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(visible, ["b5556"]);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn forgotten_matter_does_not_resurface_after_body_erasure() {
    isolated(|db|async move{
        let ctx=context(db.wid).await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at) VALUES(app.current_wid(),'book','w','local-owner','book','title','','workspace','active',1,1,1);
            INSERT INTO app.memory_documents(wid,id,status,scope,bot_id,book_id,title,access_level,summary,version,content_hash,workspace_id,owner_user_id,storage_key,source_json,created_at,updated_at) VALUES(app.current_wid(),'d','active','workspace',NULL,'book','合成事项','L1','旧摘要',1,repeat('a',64),'w','local-owner','d','{}',1,1);
            INSERT INTO app.memory_content VALUES(app.current_wid(),'d','');
            INSERT INTO app.library_drafts(wid,chapter_id,fingerprint,ciphertext,failures,next_at) VALUES(app.current_wid(),'ch','f',NULL,0,0);
            INSERT INTO app.library_inputs VALUES(app.current_wid(),'document:d','ch');").await;
        db.seed(&store,&ctx,&fence,"UPDATE app.memory_content SET content='合成遗忘正文'").await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.library_command_receipts VALUES(app.current_wid(),repeat('c',64),repeat('a',64),1);
            INSERT INTO app.library_command_results VALUES(app.current_wid(),repeat('c',64),'fixture');
            INSERT INTO app.library_command_refs VALUES(app.current_wid(),repeat('c',64),'book','d');
            UPDATE app.memory_documents SET access_level='L3'").await;
        let cached:i64=sqlx::query_scalar("SELECT count(*) FROM app.library_command_results").fetch_one(&db.admin).await.unwrap();
        assert_eq!(cached,0);
        let check:(String,i64)=sqlx::query_as("SELECT summary,(SELECT count(*) FROM app.library_drafts) FROM app.memory_documents").fetch_one(&db.admin).await.unwrap();
        assert_eq!(check,(String::new(),0));
        let chapter=anchor(json!(["wiki-page","book","d"]));
        db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.library_reading(wid,chapter_id,book_id,saved) VALUES(app.current_wid(),'{chapter}','book',true);
            INSERT INTO app.matter_pages VALUES(app.current_wid(),'d','project','[\"合成别名\"]','合成未决事项',true,1,'[]','[]',1,'{{}}',1);
            INSERT INTO app.document_chunks VALUES(app.current_wid(),'d',0,'',1,1,'合成遗忘正文','h',1);
            INSERT INTO app.document_chunks VALUES(app.current_wid(),'d',1,'',1,1,'多余分块','h',1);
            INSERT INTO app.document_chunk_vectors VALUES(app.current_wid(),'d',1,0,'m',1,decode('0000803f','hex'),'a',0);
            INSERT INTO app.library_drafts(wid,chapter_id,fingerprint,ciphertext,failures,next_at) VALUES(app.current_wid(),'ch','f',NULL,0,0);
            INSERT INTO app.library_inputs VALUES(app.current_wid(),'document:d','ch');")).await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.library_chunks(&Page{id:"d".into(),content:"合成遗忘正文".into(),..Default::default()}).await.unwrap();
        let count:(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.document_chunks),(SELECT count(*) FROM app.document_chunk_vectors)")
            .fetch_one(tx.connection()).await.unwrap();
        assert_eq!(count,(1,0));
        tx.commit().await.unwrap();
        db.seed(&store,&ctx,&fence,"DELETE FROM app.document_chunks;
            INSERT INTO app.library_page_catalog VALUES(app.current_wid(),'d','book','workspace',1,'{}');
            INSERT INTO app.library_command_receipts VALUES(app.current_wid(),repeat('r',64),repeat('a',64),1);
            INSERT INTO app.library_command_results VALUES(app.current_wid(),repeat('r',64),'fixture');
            INSERT INTO app.library_command_refs VALUES(app.current_wid(),repeat('r',64),'book','d');
            UPDATE app.memory_documents SET status='deleted',title='[已遗忘]',summary='';
            UPDATE app.memory_content SET content=''").await;
        let rows:Vec<String>=sqlx::query_scalar(
            "SELECT tablename FROM pg_tables WHERE schemaname='app' AND tablename ~ '^(kb_|library_|document_chunk|matter_)'")
            .fetch_all(&db.admin).await.unwrap();
        assert!(rows.len()>=19);
        for table in rows {
            let sql=format!("SELECT count(*) FROM app.{table} t WHERE wid=$1 AND (to_jsonb(t)::text ~ '合成遗忘正文|合成别名|合成未决事项' OR $2)");
            let count:i64=sqlx::query_scalar(&sql).bind(db.wid).bind(matches!(table.as_str(),"matter_pages"|"library_reading"|"library_work"|"library_inputs"|"library_drafts"|"library_page_catalog"|"library_command_results"|"library_command_refs"))
                .fetch_one(&db.admin).await.unwrap();
            assert_eq!(count,0,"{table}");
        }
    }).await;
}

#[tokio::test]
async fn embedding_registration_is_atomic_and_rejects_replays_with_other_results() {
    isolated(|db| async move {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.library_work(wid,kind,ref) VALUES(app.current_wid(),'document','doc')",
        )
        .await;
        let ticket = store
            .read(&ctx)
            .await
            .unwrap()
            .library_ticket("doc")
            .await
            .unwrap()
            .unwrap();
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .library_current(&ticket, 1)
                .await
                .unwrap()
        );
        let lines = [work::Line {
            chunk: -1,
            line: 0,
            text: "测试".into(),
        }];
        let values = |x| {
            [Vector {
                model: "demo".into(),
                values: vec![x],
            }]
        };
        let one = values(1.0);
        let other = values(2.0);
        let first = EmbeddingResult::new(&ticket, &lines, &one, 3, false).unwrap();
        for _ in 0..2 {
            store.register_result(&ctx, &fence, &first).await.unwrap();
        }
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.matter_vectors(wid,document_id,piece,model,dims,vector,content_hash)
             VALUES(app.current_wid(),'doc',0,'a-older',1,decode('0000803f','hex'),'other')",
        )
        .await;
        let mut remaining = lines.to_vec();
        store
            .read(&ctx)
            .await
            .unwrap()
            .library_missing_lines("doc", &mut remaining)
            .await
            .unwrap();
        assert!(remaining.is_empty());
        let changed = EmbeddingResult::new(&ticket, &lines, &other, 4, false).unwrap();
        assert_eq!(
            store.register_result(&ctx, &fence, &changed).await,
            Err(CoreError::InputMismatch)
        );
        let next = store
            .read(&ctx)
            .await
            .unwrap()
            .library_ticket("doc")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next.step, 1);
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .library_current(&next, 5)
                .await
                .unwrap()
        );
        store.register_result(&ctx, &fence, &first).await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        tx.library_invalidate("doc", false).await.unwrap();
        tx.commit().await.unwrap();
        let stale = EmbeddingResult::new(&next, &lines, &other, 6, true).unwrap();
        assert_eq!(
            store.register_result(&ctx, &fence, &stale).await,
            Err(CoreError::Conflict)
        );
        let current = store
            .read(&ctx)
            .await
            .unwrap()
            .library_due(7)
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert_ne!(current.token, ticket.token);
        assert_eq!(current.step, 0);
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .library_current(&current, 7)
                .await
                .unwrap()
        );
        let last = EmbeddingResult::new(&current, &lines, &other, 8, true).unwrap();
        store.register_result(&ctx, &fence, &last).await.unwrap();
        store.register_result(&ctx, &fence, &last).await.unwrap();
        store.register_result(&ctx, &fence, &first).await.unwrap();
        let saved: (i64, i64, Vec<u8>) = sqlx::query_as(
            "SELECT
            (SELECT count(*) FROM app.inbound_receipt WHERE source='library.index'),
            (SELECT count(*) FROM app.library_work),vector FROM app.matter_vectors",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(saved, (2, 0, 2.0f32.to_le_bytes().to_vec()));
    })
    .await;
}

#[path = "invalidation_tests.rs"]
mod invalidation_tests;

#[tokio::test]
async fn retry_only_updates_its_ticket() {
    isolated(|db|async move{
        let ctx=context(db.wid).await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid()); INSERT INTO app.library_work(wid,kind,ref) VALUES(app.current_wid(),'document','d')").await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let ticket=tx.library_ticket("d").await.unwrap().unwrap();
        tx.library_retry(&ticket,1).await.unwrap();
        let n:i64=sqlx::query_scalar("SELECT count(*) FROM pg_locks WHERE pid=pg_backend_pid() AND locktype='advisory' AND granted").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(n,0);
    }).await;
}

#[tokio::test]
async fn mark_seen_only_updates_its_chapter() {
    isolated(|db|async move{
        let ctx=context(db.wid).await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid()); INSERT INTO app.library_reading(wid,chapter_id,book_id,saved) VALUES(app.current_wid(),'ch','book',true)").await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.library_ack_matter(&json!({"id":"ch","revision":"rev2","blocks":[]}),None).await.unwrap();
        let n:i64=sqlx::query_scalar("SELECT count(*) FROM pg_locks WHERE pid=pg_backend_pid() AND locktype='advisory' AND granted").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(n,0);
    }).await;
}

#[tokio::test]
async fn legacy_reading_missing_catalog() {
    isolated(|db|async move{
        let ctx=context(db.wid).await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
          INSERT INTO app.memory_documents(wid,id,status,scope,bot_id,book_id,title,access_level,summary,version,content_hash,workspace_id,owner_user_id,storage_key,source_json,created_at,updated_at) VALUES(app.current_wid(),'old','active','workspace',NULL,NULL,'legacy','L1','',1,repeat('a',64),'w','local-owner','old','{}',1,1);
          INSERT INTO app.memory_content VALUES(app.current_wid(),'old','sample');").await;
        let p=Page{id:"old".into(),content:"sample".into(),title:"legacy".into(),version:1,..Default::default()};
        let b=Book{id:"old".into(),legacy:true,scope:"workspace".into(),pages:vec![p.clone()],..Default::default()};
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        tx.library_cache_pages(&b,&[p]).await.unwrap();
        let chapter:String=sqlx::query_scalar("SELECT meta#>>'{chapters,0,id}' FROM app.library_page_catalog").fetch_one(tx.connection()).await.unwrap();
        sqlx::query("INSERT INTO app.library_reading(wid,chapter_id,book_id,saved) VALUES(app.current_wid(),$1,'legacy',true)").bind(&chapter).execute(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();
        db.seed(&store,&ctx,&fence,"UPDATE app.memory_documents SET title='new title'").await;
        let n:i64=sqlx::query_scalar("SELECT count(*) FROM app.library_page_catalog").fetch_one(&db.admin).await.unwrap();
        assert_eq!(n,0);
        let binding:String=sqlx::query_scalar("SELECT source_ref FROM app.library_reading WHERE chapter_id=$1").bind(&chapter).fetch_one(&db.admin).await.unwrap();
        assert_eq!(binding,"document:old");
        db.seed(&store,&ctx,&fence,"UPDATE app.memory_documents SET status='deleted',title='[已遗忘]',summary=''; UPDATE app.memory_content SET content=''").await;
        let state:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.library_reading WHERE chapter_id=$1),(SELECT count(*) FROM app.library_page_catalog),(SELECT count(*) FROM app.library_work)").bind(&chapter).fetch_one(&db.admin).await.unwrap();
        assert_eq!(state,(0,0,0));
    }).await;
}

#[tokio::test]
async fn saved_note_after_forget() {
    isolated(|db|async move{
        let ctx=context(db.wid).await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
          INSERT INTO app.workspace_memories(wid,id,status,title,content,sensitivity,version,content_hash,updated_at,workspace_id,owner_user_id,scope,kind,created_at) VALUES(app.current_wid(),'n1','active','title','body','normal',1,repeat('b',64),1,'w','local-owner','workspace','fact',1);
          INSERT INTO app.library_reading(wid,chapter_id,book_id,saved) VALUES(app.current_wid(),'note:n1','memory',true);
          DELETE FROM app.workspace_memories WHERE id='n1';").await;
        let state:(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.library_reading WHERE chapter_id='note:n1'),(SELECT count(*) FROM app.library_work)").fetch_one(&db.admin).await.unwrap();
        assert_eq!(state,(0,0));
    }).await;
}

#[tokio::test]
async fn book_delete_projection_only_10000() {
    isolated(|db| async move {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        let start = std::time::Instant::now();
        let ids = (0..10000).map(|i| format!("doc-{i}")).collect::<Vec<_>>();
        tx.library_forget_pages(&ids.iter().map(String::as_str).collect::<Vec<_>>())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        eprintln!(
            "D26 set-based 10000 page projection cleanup {:?}",
            start.elapsed()
        );
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    })
    .await;
}

#[tokio::test]
async fn organizer_release_wakes_only_its_plans_in_all_three_queues() {
    use core_domain::domains::library::work::Flight;
    isolated(|db: Database| async move {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.matter_sorting(wid,id,since,failures,next_at) VALUES(app.current_wid(),1,1,0,0)").await;
        let mut tx = store.write(&ctx,&fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        tx.library_folders(&[("a".into(),"b".into()),("d".into(),"b".into())],&(0,String::new()),1).await.unwrap();
        for id in ["a","b","c","d"] {
            let mut f = Flight {
                key:id.repeat(64), started:1, prepared:true, external:true,
                organizer:Some(if id=="d" {"second"} else {"first"}.into()),
                ..Default::default()
            };
            if id=="c" { f.range_key=f.key.clone(); }
            f.confirm(2);
            f.retry_later(if id=="b" {1_800_002} else {3});
            tx.library_stage_actions(&f,"fixture",&[]).await.unwrap();
            tx.library_save_flight(matches!(id,"a"|"d").then_some(id),&f).await.unwrap();
        }
        tx.commit().await.unwrap();
        let due = "SELECT count(*) FROM (SELECT next_at FROM app.matter_state UNION ALL SELECT next_at FROM app.matter_sorting UNION ALL SELECT next_at FROM app.library_sort_wait) q WHERE next_at=0";
        let mut tx = store.write(&ctx,&fence).await.unwrap();
        tx.organizer_release("first").await.unwrap();
        assert_eq!(sqlx::query_scalar::<_,i64>(due).fetch_one(&db.admin).await.unwrap(),0);
        tx.commit().await.unwrap();
        assert_eq!(sqlx::query_scalar::<_,i64>(due).fetch_one(&db.admin).await.unwrap(),3);
        let mut tx = store.write(&ctx,&fence).await.unwrap();
        tx.organizer_cancel(None).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(sqlx::query_scalar::<_,i64>(due).fetch_one(&db.admin).await.unwrap(),4);
        let mut tx = store.write(&ctx,&fence).await.unwrap();
        tx.library_discard_prepared().await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM app.library_actions").fetch_one(&db.admin).await.unwrap(),0);
    }).await
}

#[tokio::test]
async fn compose_guard_rejects_concurrent_disable_and_stale_settings() {
    isolated(|db: Database| async move {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
             INSERT INTO app.library_settings(wid,id,initialized,compose_enabled,version)
               VALUES(app.current_wid(),1,false,true,0);
             INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,
                 source_json,status,created_at,updated_at,version,access_level,summary)
               VALUES(app.current_wid(),'doc','personal','local-owner','workspace','title','doc',repeat('a',64),'{}','active',1,1,1,'L1','');
             INSERT INTO app.memory_content(wid,document_id,content) VALUES(app.current_wid(),'doc','body');",
        )
        .await;
        let chapter = shelf::Chapter {
            id: "ch-guard".into(),
            title: "标题".into(),
            sources: vec![],
            material: json!({"item":{"id":"document:doc"}}),
            paragraphs: vec![],
            fingerprint: "fp-guard".into(),
            meta: json!({}),
        };
        let keys = work::dependencies(&chapter, "b");
        let mut read = store.read(&ctx).await.unwrap();
        let revision = read.library_job_revision().await.unwrap();
        let prior = read.library_dependency_versions(&keys).await.unwrap();
        drop(read);

        // Concurrent disable commits before composer verifies settings FK.
        let mut tx1 = store.write(&ctx, &fence).await.unwrap();
        tx1.ensure_library_settings().await.unwrap();
        assert!(
            tx1.library_draft_guarded(&chapter, "b", 10, 0, revision.1)
                .await
                .unwrap()
                .is_some()
        );
        let advisory: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE pid=pg_backend_pid() AND locktype='advisory' AND granted",
        )
        .fetch_one(tx1.connection())
        .await
        .unwrap();
        assert_eq!(advisory, 0);

        let mut tx2 = store.write(&ctx, &fence).await.unwrap();
        tx2.ensure_library_settings().await.unwrap();
        tx2.library_options(&json!({"composeEnabled":false}))
            .await
            .unwrap();
        tx2.commit().await.unwrap();

        assert!(
            !tx1.library_verify_compose(0, revision, &keys, &prior)
                .await
                .unwrap()
        );
        drop(tx1);

        let drafts: i64 = sqlx::query_scalar("SELECT count(*) FROM app.library_drafts")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(drafts, 0);

        // Stale settings version is also rejected after re-enabling (version 2 != 0).
        let mut tx3 = store.write(&ctx, &fence).await.unwrap();
        tx3.ensure_library_settings().await.unwrap();
        tx3.library_options(&json!({"composeEnabled":true}))
            .await
            .unwrap();
        tx3.commit().await.unwrap();

        let mut tx4 = store.write(&ctx, &fence).await.unwrap();
        tx4.ensure_library_settings().await.unwrap();
        assert!(
            tx4.library_draft_guarded(&chapter, "b", 20, 0, revision.1)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            !tx4.library_verify_compose(0, revision, &keys, &prior)
                .await
                .unwrap()
        );
        drop(tx4);
        let drafts: i64 = sqlx::query_scalar("SELECT count(*) FROM app.library_drafts")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(drafts, 0);
    })
    .await;
}

#[tokio::test]
async fn compose_guard_rejects_deleted_and_forgotten_sources() {
    isolated(|db: Database| async move {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
             INSERT INTO app.library_settings(wid,id,initialized,compose_enabled,version)
               VALUES(app.current_wid(),1,false,true,0);
             INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,
                 source_json,status,created_at,updated_at,version,access_level,summary)
               SELECT app.current_wid(),k,'personal','local-owner','workspace','title',k,repeat('a',64),'{}','active',1,1,1,'L1',''
               FROM unnest(ARRAY['doc1','doc2','doc3','doc4']) k;
             INSERT INTO app.memory_content(wid,document_id,content)
               SELECT app.current_wid(),k,'body' FROM unnest(ARRAY['doc1','doc2','doc3','doc4']) k;",
        )
        .await;
        let chapter_for = |id: &str, doc: &str| shelf::Chapter {
            id: id.into(),
            title: "标题".into(),
            sources: vec![],
            material: json!({"item":{"id":format!("document:{doc}")}}),
            paragraphs: vec![],
            fingerprint: format!("fp-{id}"),
            meta: json!({}),
        };
        let keys1 = vec!["document:doc1".to_owned()];
        let keys2 = vec!["document:doc2".to_owned()];
        let mut read = store.read(&ctx).await.unwrap();
        let revision = read.library_job_revision().await.unwrap();
        let prior1 = read.library_dependency_versions(&keys1).await.unwrap();
        let prior2 = read.library_dependency_versions(&keys2).await.unwrap();
        drop(read);

        // Soft-deleted document is rejected before commit.
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.memory_documents SET status='deleted' WHERE id='doc1'",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(!tx.library_sources_not_forgotten(&keys1).await.unwrap());
        assert!(
            !tx.library_verify_compose(0, revision, &keys1, &prior1)
                .await
                .unwrap()
        );
        drop(tx);

        // Pending forget target is rejected even before memory_documents status changes.
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.memory_pending_targets(wid,kind,target_id,rule_id)
               VALUES(app.current_wid(),'documents','doc2','rule-1')",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(!tx.library_sources_not_forgotten(&keys2).await.unwrap());
        assert!(
            !tx.library_verify_compose(0, revision, &keys2, &prior2)
                .await
                .unwrap()
        );
        drop(tx);

        // Committed guarded drafts clear check_privacy_epoch at commit, and a
        // subsequent privacy cut prunes only drafts whose sources are forgotten.
        let ch3 = chapter_for("ch3", "doc3");
        let ch4 = chapter_for("ch4", "doc4");
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        assert!(
            tx.library_draft_guarded(&ch3, "b", 10, 0, revision.1)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            tx.library_draft_guarded(&ch4, "b", 10, 0, revision.1)
                .await
                .unwrap()
                .is_some()
        );
        tx.commit().await.unwrap();

        let pending_epoch: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.library_drafts WHERE check_privacy_epoch IS NOT NULL",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(pending_epoch, 0);

        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.memory_pending_targets(wid,kind,target_id,rule_id)
               VALUES(app.current_wid(),'documents','doc4','rule-2');
             UPDATE app.sync_head SET privacy_epoch=privacy_epoch+1;",
        )
        .await;
        let surviving: Vec<String> =
            sqlx::query_scalar("SELECT chapter_id FROM app.library_drafts ORDER BY chapter_id")
                .fetch_all(&db.admin)
                .await
                .unwrap();
        assert_eq!(surviving, ["ch3"]);
    })
    .await;
}
