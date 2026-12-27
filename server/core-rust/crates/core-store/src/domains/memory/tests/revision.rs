use super::*;
use core_domain::domains::library::{Change, MemoryWrite, wiki::Page};
use std::sync::Arc;

#[tokio::test]
async fn move_requires_snapshot_membership_even_after_promotion() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,WITH_BOOK).await;
        db.seed(&store,&ctx,&fence,"UPDATE app.memory_documents SET book_id=NULL WHERE id='doc'").await;
        let bridge=LibraryBridge{wid:db.wid,gate:Arc::new(Gate(false))};
        let mut page=Page{id:"doc".into(),version:2,access_level:"L2".into(),..Default::default()};
        // Two callers observed the same legacy page. The first promotion
        // commits between the other's snapshot and its conditional write.
        let mut first=store.write(&ctx,&fence).await.unwrap();
        bridge.change(&mut first,Change::Move{page:&page,source_book:None,book_id:"book",slug:"index",order:0},"owner",3).await.unwrap();
        first.commit().await.unwrap();
        for version in [2,3] {
            page.version=version;
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            for edit in [
                Change::Delete{page:&page,source_book:None},
                Change::Move{page:&page,source_book:None,book_id:"other",slug:"next",order:0},
                Change::Share{page:&page,source_book:None,level:"L3"}
            ]{
                assert!(matches!(bridge.change(&mut tx,edit,"owner",4).await,Err(CoreError::Legacy{status:409,..})));
            }
            tx.commit().await.unwrap();
        }
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        bridge.change(&mut tx,Change::Move{page:&page,source_book:Some("book"),book_id:"other",slug:"next",order:0},"owner",5).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(bridge.change(&mut tx,Change::Move{page:&page,source_book:Some("book"),book_id:"book",slug:"back",order:0},"owner",6).await.is_err());
        let live:(i64,String,String)=sqlx::query_as("SELECT d.version,d.book_id,v.content FROM app.memory_documents d
            JOIN app.memory_document_versions v ON v.document_id=d.id AND v.version=d.version WHERE d.id='doc'")
            .fetch_one(tx.connection()).await.unwrap();
        assert_eq!(live,(4,"other".into(),"secret body".into()));
        tx.commit().await.unwrap();
        for matched in [true,false] {
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            let mut plan=ForgetPlan::default();
            if matched {plan.matched_kb_books=Some(vec!["other".into()])} else {plan.kb_books.push("other".into());}
            tx.queue_forget(&JournalEntry{id:id(),plan},None,Some(&FixtureCleanup)).await.unwrap();
            page.version=4;
            assert!(bridge.change(&mut tx,Change::Move{page:&page,source_book:Some("other"),book_id:"book",slug:"hidden",order:0},"owner",7).await.is_err());
            drop(tx);
        }
    }).await;
}
