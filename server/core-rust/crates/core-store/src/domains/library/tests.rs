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
        assert!(owner(&ctx, true).is_err());
        assert!(owner(&crate::test_support::workspace(db.wid, 1).0, false).is_err());
        // Standalone D26 fixtures lack the D27 migrations. With 0830 present
        // exercise the real schema, grants and invalidation triggers.
        sqlx::raw_sql(
            "DO $$
             BEGIN
               IF to_regclass('app.memory_documents') IS NULL THEN
                 CREATE TABLE app.memory_documents(wid uuid,id text,workspace_id text,owner_user_id text,scope text,
                   title text,storage_key text,content_hash text,source_json text,status text,created_at bigint,
                   updated_at bigint,version bigint,access_level text,summary text,PRIMARY KEY(wid,id));
                 CREATE TABLE app.memory_content(wid uuid,document_id text,content text,PRIMARY KEY(wid,document_id));
                 PERFORM control.protect('app.memory_content'),control.guard('app.memory_content');
                 PERFORM control.protect('app.memory_documents'),control.guard('app.memory_documents');
                 PERFORM control.attach_library_sources();
                 PERFORM control.provision(wid,login,purpose) FROM control.principal WHERE purpose='runtime';
               END IF;
             END $$;",
        )
        .execute(&db.admin)
        .await
        .unwrap();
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
        tx.library_lock().await.unwrap();
        let revoke =
            "UPDATE app.memory_documents SET access_level='L3' WHERE wid=app.current_wid()";
        sqlx::query(revoke).execute(tx.connection()).await.unwrap();
        drop(tx);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.library_lock().await.unwrap();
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
        let mut tx=store.write(&ctx,&fence).await.unwrap();tx.library_lock().await.unwrap();
        let cursor=tx.library_folders(&folders,&legacy,10).await.unwrap().remove(0);
        assert_eq!(cursor.covered,legacy);
        tx.library_progress(&cursor,end.clone(),10,true,None).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();tx.library_lock().await.unwrap();
        assert!(tx.library_folders(&folders,&legacy,600009).await.unwrap().is_empty());
        let retry=tx.library_folders(&folders,&legacy,600010).await.unwrap().remove(0);
        assert_eq!(retry.retry,end);assert_eq!(retry.covered,legacy);
        tx.library_progress(&retry,end.clone(),600010,false,None).await.unwrap();
        assert!(tx.library_progress(&retry,end.clone(),600010,false,None).await.is_err());
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();tx.library_lock().await.unwrap();
        let current=tx.library_folders(&folders,&legacy,600011).await.unwrap().remove(0);
        assert_eq!(current.covered,end);assert_eq!(current.failures,0);
    }).await
}
