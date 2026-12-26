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
