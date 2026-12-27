use super::*;
use core_store::postgres::fixture::{call, isolated};
use core_wire::domains::sync_push::Query;
use sync::Section::*;

const SEED:&str="INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
 INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'fixture','active'),(app.current_wid(),'other','active');
 INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','fixture','active'),(app.current_wid(),'foreign','other','active');
 INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,created_at) VALUES
 (app.current_wid(),'c','b','fixture','open',1),(app.current_wid(),'hidden','foreign','other','open',2);";

async fn project(tx: &mut PgRead, section: sync::Section, query: Query) -> Value {
    let client = sync::Client {
        owner: true,
        device_id: None,
        user_id: "fixture".into(),
        workspace_id: "personal".into(),
    };
    let cipher = WorkspaceCipher::from_workspace_key(&[17; 32]).unwrap();
    let value = read(
        tx,
        &sync::Selection::new(&query).unwrap(),
        &client,
        section,
        &cipher,
    )
    .await
    .unwrap();
    let mut map = serde_json::Map::new();
    section.merge(&mut map, value).unwrap();
    Value::Object(map)
}

#[tokio::test]
async fn conversation_visibility_and_history_share_the_sync_snapshot() {
    isolated(|db|async move {
        let store=db.store().await;
        let ctx=core_store::test_support::workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,SEED).await;
        let mut tx=store.read(&ctx).await.unwrap();
        let before=tx.sync_head("core","personal",1).await.unwrap().snapshot.cursor;
        assert_eq!(project(&mut tx,Conversations,Query::default()).await["conversations"],
          json!([{"id":"c","bot_id":"b","title":"","created_at":1,"task_id":null,"task_status":null}]));
        let q=||Query{bot:"b".into(),view:"workspace".into(),page:"chat".into(),..Default::default()};
        db.seed(&store,&ctx,&fence,"INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id)
            VALUES(app.current_wid(),'b','fixture','personal');
          INSERT INTO app.message(wid,id,bot_id,workspace_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id)
          VALUES(app.current_wid(),'m','b','personal','fixture',1,'user','message','m','test',1,'c'),
                (app.current_wid(),'secret','b','personal','fixture',2,'user','message','secret-submit:1','hidden',2,'c')").await;
        assert_eq!(project(&mut tx,History,q()).await["historySeq"],0);
        assert_eq!(project(&mut tx,Journal,q()).await["journal"],json!([]));
        assert_eq!(tx.sync_head("core","personal",2).await.unwrap().snapshot.cursor,before);
        drop(tx);
        let mut tx=store.read(&ctx).await.unwrap();
        assert_eq!(project(&mut tx,History,q()).await["historySeq"],1);
        assert!(tx.sync_head("core","personal",3).await.unwrap().snapshot.cursor>before);
    }).await;
}
