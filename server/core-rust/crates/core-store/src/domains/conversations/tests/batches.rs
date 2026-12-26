use super::*;

#[tokio::test]
async fn forward_500_retains_sequence_and_provenance_over_batch_boundaries() {
    isolated(|db|async move{
        let (store,c,f)=setup(&db).await;
        let mut tx=store.write(&c,&f).await.unwrap();
        tx.lock_inbox("b").await.unwrap();
        tx.commit().await.unwrap();
        db.seed(&store,&c,&f,"INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms)
            SELECT app.current_wid(),'m'||i,'personal','b','fixture',i,'assistant','message',
            'body-'||i,'source:'||i,100 FROM generate_series(1,500) i;
            UPDATE app.inbox SET next_seq=501 WHERE bot_id='b'").await;
        let s=Selection {
            bot_id:Some("b".into()),target_bot_id:Some("b".into()),mode:"individual".into(),
            client_id:"many".into(),message_ids:(1..=500).rev().map(|i|format!("m{i}")).collect(),
            ..Default::default()
        };
        for _ in 0..2 {
            let mut tx=store.write(&c,&f).await.unwrap();
            tx.message_action("forward",s.clone(),&Local).await.unwrap();
            tx.commit().await.unwrap();
        }
        let counts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT next_seq FROM app.inbox WHERE bot_id='b'),
            count(*),count(*) FILTER (WHERE c.seq=o.seq+500 AND c.source_key='forward:many:'||(o.seq-1)
                AND right(c.content,length(o.content))=o.content)
            FROM app.chat_copies p JOIN app.message o ON o.id=p.original JOIN app.message c ON c.id=p.copy")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts,(1001,500,500));
    }).await;
}

#[tokio::test]
async fn topic_limit_fails_before_cancellation_then_bounded_deletion_finishes() {
    isolated(|db|async move{
        let (store,c,f)=setup(&db).await;
        let sent=send(&store,&c,&f,submission("topic","start",Some("new"))).await.unwrap();
        let conv=&sent.conversation_id;
        db.seed(&store,&c,&f,&format!("INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms,conversation_id)
            SELECT app.current_wid(),'m'||i,'personal','b','fixture',i,'assistant','message',
            'body-'||i,'source:'||i,100,'{conv}' FROM generate_series(2,501) i;
            UPDATE app.inbox SET next_seq=502 WHERE bot_id='b'")).await;
        let mut tx=store.write(&c,&f).await.unwrap();
        assert!(tx.delete_topic("b",conv,&Local).await.is_err());
        let untouched:bool=sqlx::query_scalar("SELECT status='queued' FROM app.tasks").fetch_one(tx.connection()).await.unwrap();
        assert!(untouched);
        drop(tx);
        let mut tx=store.write(&c,&f).await.unwrap();
        tx.revoke_chat("b",&["m2".to_owned()],true,&Local).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=store.write(&c,&f).await.unwrap();
        tx.delete_topic("b",conv,&Local).await.unwrap();
        tx.commit().await.unwrap();
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.message WHERE content<>'[已遗忘]'")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(count,0);
    }).await;
}

#[tokio::test]
async fn a_large_copy_graph_cannot_be_partially_erased() {
    isolated(|db|async move{
        let (store,c,f)=setup(&db).await;
        let sent=send(&store,&c,&f,submission("topic","keep",Some("new"))).await.unwrap();
        db.seed(&store,&c,&f,&format!("INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms)
            SELECT app.current_wid(),'m'||i,'personal','b','fixture',i,'user','message',
            'copy','source:'||i,100 FROM generate_series(2,1001) i;
            UPDATE app.inbox SET next_seq=1002 WHERE bot_id='b';
            INSERT INTO app.chat_copies(wid,original,copy)
            SELECT app.current_wid(),'{}','m'||i FROM generate_series(2,1001) i",sent.message_id)).await;
        let mut tx=store.write(&c,&f).await.unwrap();
        assert!(tx.delete_topic("b",&sent.conversation_id,&Local).await.is_err());
        let unchanged:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.message WHERE content='[已遗忘]')
            AND NOT EXISTS(SELECT FROM app.message_deletion_jobs) AND (SELECT status='queued' FROM app.tasks)")
            .fetch_one(tx.connection()).await.unwrap();
        assert!(unchanged);
    }).await;
}
