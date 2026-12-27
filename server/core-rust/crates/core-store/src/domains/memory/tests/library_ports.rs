use super::*;
use core_domain::domains::library::{MemoryWrite, Sources, Vector};

const SOURCES: &str = r#"
INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at)
 VALUES(app.current_wid(),'book','personal','fixture','book','book','','workspace','active',1,1,1);
UPDATE app.memory_documents SET book_id='book',title='weekly 周报' WHERE id='doc';
INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at,book_id)
 VALUES(app.current_wid(),'z','personal','fixture','workspace','news','z',repeat('d',64),'{}','active',3,3,'book'),
       (app.current_wid(),'foreign','personal','other','workspace','周报','foreign',repeat('b',64),'{}','active',3,3,NULL);
INSERT INTO app.memory_content VALUES(app.current_wid(),'z','weekly 周报 report'),(app.current_wid(),'foreign','周报');
INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,kind,title,content,content_hash,created_at,updated_at,source_ref,sensitivity)
 SELECT app.current_wid(),k,'personal','fixture','workspace','fact','note','body',repeat('1',64),1,1,'doc:doc:v2',
 CASE WHEN k='secret' THEN 'restricted' ELSE 'normal' END FROM unnest(ARRAY['n1','n2','secret']) k;
INSERT INTO app.memory_vectors VALUES(app.current_wid(),'document','doc','v',1,decode('0000803f','hex'),repeat('b',64),0) ON CONFLICT DO NOTHING;
INSERT INTO app.matter_pages VALUES(app.current_wid(),'doc','repo','[]','',false,0,'[]','[]',1,'{}',1);
"#;
const BLOCK: &str = r#"INSERT INTO app.memory_forget_rules VALUES(app.current_wid(),'r','hash','{"documents":["doc"]}','pending',1,NULL)"#;

#[tokio::test]
async fn catalog_index_vectors_and_history_recheck_the_same_sources() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, BASE).await;
        db.seed(&store, &ctx, &f, SOURCES).await;
        let bridge = LibraryBridge {
            wid: db.wid,
            gate: std::sync::Arc::new(Gate(false)),
        };
        let ids = vec!["foreign".into(), "doc".into(), "z".into()];
        let vector = Vector {
            model: "v".into(),
            values: vec![1.0],
        };
        let mut read = store.read(&ctx).await.unwrap();
        let port: &dyn Sources<PgRead> = &bridge;
        let catalog = port.catalog(&mut read).await.unwrap();
        assert_eq!(catalog.owner_user_id, "fixture");
        assert_eq!(catalog.documents.len(), 2);
        assert!(catalog.documents.iter().all(|d| d.page.content.is_empty()));
        assert_eq!(
            port.lexical_pages(&mut read, "weekly", &ids).await.unwrap(),
            ["doc", "z"]
        );
        assert_eq!(
            port.lexical_pages(&mut read, "周报", &ids).await.unwrap(),
            ["z", "doc"]
        );
        assert_eq!(port.pages(&mut read, &ids).await.unwrap().len(), 2);
        assert_eq!(
            port.page_vectors(&mut read, &ids, &vector)
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            port.note_index_input(&mut read, "secret")
                .await
                .unwrap()
                .is_none()
        );
        drop(read);
        let port: &dyn MemoryWrite<PgWrite> = &bridge;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert_eq!(
            port.document_ids_after(&mut tx, "", 1).await.unwrap(),
            ["doc"]
        );
        assert_eq!(
            port.document_ids_after(&mut tx, "doc", 2).await.unwrap(),
            ["z"]
        );
        assert_eq!(
            port.note_ids_after(&mut tx, "", 2).await.unwrap(),
            ["n1", "n2"]
        );
        assert_eq!(
            port.automatic_body(&mut tx, "doc", 1)
                .await
                .unwrap()
                .as_deref(),
            Some("history")
        );
        assert!(
            port.automatic_body(&mut tx, "doc", 2)
                .await
                .unwrap()
                .is_none()
        );
        tx.commit().await.unwrap();
        db.seed(&store, &ctx, &f, BLOCK).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert_eq!(port.catalog(&mut tx).await.unwrap().documents.len(), 1);
        assert_eq!(port.pages(&mut tx, &ids).await.unwrap().len(), 1);
        assert_eq!(
            port.lexical_pages(&mut tx, "周报", &ids).await.unwrap(),
            ["z"]
        );
        assert!(
            port.page_vectors(&mut tx, &ids, &vector)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            port.note_index_input(&mut tx, "n1")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            port.note_ids_after(&mut tx, "", 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            port.automatic_body(&mut tx, "doc", 1)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            port.lock_delete_target(&mut tx, "book", true)
                .await
                .is_err()
        );
        assert!(
            port.delete_book_pages(&mut tx, "book", &[("doc", 2), ("z", 1)], "u", 12)
                .await
                .is_err()
        );
    })
    .await;
}

#[tokio::test]
async fn book_deletion_checks_every_member_before_withdrawing_any_page() {
    isolated(|db|async move{
 let store=db.store().await;
 let ctx=workspace(db.wid,1).0;let f=ctx.claim(&store,&call()).await.unwrap();
 db.seed(&store,&ctx,&f,BASE).await;db.seed(&store,&ctx,&f,SOURCES).await;
 let bridge=LibraryBridge{wid:db.wid,gate:std::sync::Arc::new(Gate(false))};
 let port:&dyn MemoryWrite<PgWrite>=&bridge;
 let mut tx=store.write(&ctx,&f).await.unwrap();
 for stale in [&[][..],&[("doc",2)],&[("doc",2),("doc",2)],&[("doc",1),("z",1)],&[("foreign",1),("doc",2)]]{
 assert!(port.delete_book_pages(&mut tx,"book",stale,"owner",12).await.is_err());
 }
 assert_eq!(port.document_ids_after(&mut tx,"",10).await.unwrap(),["doc","z"]);
 port.delete_book_pages(&mut tx,"book",&[("z",1),("doc",2)],"owner",12).await.unwrap();
 assert!(port.document_ids_after(&mut tx,"",10).await.unwrap().is_empty());
 assert!(port.note_ids_after(&mut tx,"",10).await.unwrap().is_empty());
 tx.commit().await.unwrap();
 let facts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.memory_documents WHERE status='deleted'),
 (SELECT count(*) FROM app.memory_changes WHERE action='kb.page.delete'),(SELECT count(*) FROM app.memory_vectors WHERE ref_id='doc')")
 .fetch_one(&db.admin).await.unwrap();
 assert_eq!(facts,(2,2,0));
 }).await;
}

#[tokio::test]
async fn automatic_writers_cannot_recreate_deleted_page_by_id_slug_or_title() {
    use core_domain::domains::library::{
        Change,
        wiki::{Book, Page},
    };
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, BASE).await;
        db.seed(&store, &ctx, &f, SOURCES).await;
        let bridge = LibraryBridge {
            wid: db.wid,
            gate: std::sync::Arc::new(Gate(false)),
        };
        let book = Book {
            id: "book".into(),
            scope: "workspace".into(),
            ..Default::default()
        };
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        sqlx::query(
            "UPDATE app.memory_documents SET page_slug='old', status='deleted' WHERE id='doc'",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        for (actor, id, slug, title) in [
            ("owner", "doc", "new", "changed"),
            ("owner", "new-id", "old", "changed"),
            ("nexagent-matters", "doc", "new", "changed"),
            ("nexagent-matters", "new-id", "old", "changed"),
            ("nexagent-matters", "fresh", "new", "weekly 周报"),
        ] {
            let page = Page {
                id: id.into(),
                slug: slug.into(),
                title: title.into(),
                content: "new body".into(),
                version: 1,
                access_level: "L3".into(),
                ..Default::default()
            };
            let result = bridge
                .change(
                    &mut tx,
                    Change::Put {
                        book: &book,
                        page: &page,
                        previous: None,
                    },
                    actor,
                    5,
                )
                .await;
            assert!(
                matches!(result, Err(CoreError::Legacy { status: 409, .. })),
                "{id}: {result:?}"
            );
        }
        let page = Page {
            id: "fresh".into(),
            slug: "new".into(),
            title: "weekly 周报".into(),
            content: "owner choice".into(),
            version: 1,
            access_level: "L3".into(),
            ..Default::default()
        };
        bridge
            .change(
                &mut tx,
                Change::Put {
                    book: &book,
                    page: &page,
                    previous: None,
                },
                "owner",
                5,
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    })
    .await;
}
