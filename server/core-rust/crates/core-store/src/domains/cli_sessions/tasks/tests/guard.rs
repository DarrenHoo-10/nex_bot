use super::*;
use std::time::Duration;
const SEED:&str="INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
VALUES(app.current_wid(),'d:pi:sample','d','pi','sample','','/demo','idle',1,1,1);
INSERT INTO app.cli_agent_workbench(wid,id,session_key,created_at,updated_at) VALUES(app.current_wid(),'w','d:pi:sample',1,1);
INSERT INTO app.cli_agent_queue_state(wid,workbench_id,session_key,updated_at) VALUES(app.current_wid(),'w','d:pi:sample',1);";

async fn plan(tx: &mut PgWrite, c: &WorkspaceCipher, n: i64, error: &str) {
    let v = json!({"type":"cli.turn","reason":"error","turn":n,"endedAt":n,"error":error});
    tx.cli_event(KEY, &v, c, "ws", "owner").await.unwrap();
    tx.cli_plan_turn(KEY, &v, c).await.unwrap();
}
async fn reserve(
    tx: &mut PgWrite,
    c: &WorkspaceCipher,
    socket: Uuid,
    id: &str,
) -> Result<Reservation> {
    tx.cli_reserve(
        &Operation {
            source: &format!("supervision:{id}"),
            device: "d",
            actor: "core",
            op: "send",
            args: &json!({"ref":"pi:sample","text":"continue"}),
            socket,
            via: None,
            timeout: 70000,
        },
        c,
    )
    .await
}
async fn latest(tx: &mut PgWrite) -> (String, String, i64) {
    sqlx::query_as("SELECT id,status,attempt FROM app.cli_agent_supervision_actions WHERE wid=app.current_wid() ORDER BY legacy_seq DESC LIMIT 1").fetch_one(tx.connection()).await.unwrap()
}

#[tokio::test]
async fn reserved_send_survives_new_errors_and_cancellation_without_resetting_limit() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let c = WorkspaceCipher::from_root(&[22; 32], None).unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let socket = Uuid::new_v4();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        tx.cli_link("d", socket).await.unwrap();
        for (n, attempt) in [(1, 1), (2, 2), (3, 2), (4, 3), (5, 4)] {
            plan(&mut tx, &c, n, "overloaded").await;
            let (id, status, value) = latest(&mut tx).await;
            assert_eq!(value, attempt);
            if n == 5 {
                assert_eq!(status, "skipped");
                break;
            }
            if n == 2 {
                continue;
            }
            reserve(&mut tx, &c, socket, &id).await.unwrap();
            assert_eq!(latest(&mut tx).await.1, "sent");
            tx.cli_recover(true).await.unwrap();
            assert!(matches!(
                reserve(&mut tx, &c, socket, &id).await,
                Err(CoreError::UnknownEffect)
            ));
        }
        tx.cli_set("supervision", &json!({"settings":{"usageLimit":true}}))
            .await
            .unwrap();
        plan(&mut tx, &c, 6, "usage limit reached, resets in 1 hour").await;
        assert_eq!(latest(&mut tx).await.1, "skipped");
        tx.commit().await.unwrap();
    })
    .await
}

#[tokio::test]
async fn restored_turn_preserves_boundary_error() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let c = WorkspaceCipher::from_root(&[23; 32], None).unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        plan(&mut tx, &c, 1, "overloaded deploy").await;
        sqlx::query("DELETE FROM app.cli_tasks WHERE kind='supervision'")
            .execute(tx.connection())
            .await
            .unwrap();
        sqlx::query("UPDATE app.cli_agent_supervision_actions SET due_at=0")
            .execute(tx.connection())
            .await
            .unwrap();
        tx.cli_restore_actions(&c).await.unwrap();
        let t = tx
            .cli_take_task("supervision", None, &c)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(t.input["error"], "overloaded deploy");
        assert_eq!(
            tx.cli_turn_boundary(KEY, 1).await.unwrap().unwrap()["error"],
            t.input["error"]
        );
        tx.commit().await.unwrap();
    })
    .await
}

#[tokio::test]
async fn turn_and_reservation_serialize_and_queue_always_wins() {
    isolated(|db|async move {
    let store=db.store().await;
    let (ctx,_)=workspace(db.wid,1);
    let fence=ctx.claim(&store,&call()).await.unwrap();
    let c=WorkspaceCipher::from_root(&[24;32],None).unwrap();
    db.seed(&store,&ctx,&fence,SEED).await;
    let socket=Uuid::new_v4();
    let mut tx=store.write(&ctx,&fence).await.unwrap();
    tx.lock_workflow().await.unwrap();
    tx.cli_link("d",socket).await.unwrap();
    plan(&mut tx,&c,1,"overloaded").await;
    let id=latest(&mut tx).await.0;
    tx.commit().await.unwrap();
    let mut a=store.write(&ctx,&fence).await.unwrap();
    let mut b=store.write(&ctx,&fence).await.unwrap();
    a.lock_workflow().await.unwrap();
    let v=json!({"type":"cli.turn","reason":"error","turn":2,"endedAt":2,"error":"overloaded"});
    a.cli_event(KEY,&v,&c,"ws","owner").await.unwrap();
    let mut concurrent=Box::pin(reserve(&mut b,&c,socket,&id));
    assert!(tokio::time::timeout(Duration::from_millis(40),&mut concurrent).await.is_err());
    a.cli_plan_turn(KEY,&v,&c).await.unwrap();
    let new=latest(&mut a).await.0;
    a.commit().await.unwrap();
    assert!(concurrent.await.is_err());
    drop(b);
    for sql in ["UPDATE app.cli_agent_queue_state SET paused=1",
        "UPDATE app.cli_agent_workbench SET archived=1",
        "UPDATE app.cli_agent_workbench SET deleted_at=1",
        "UPDATE app.cli_agent_workbench SET pending_handoff_json='{}'",
        "INSERT INTO app.cli_agent_supervision VALUES(app.current_wid(),'*','{\"settings\":{\"transientRetry\":false}}',1)"] {
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        sqlx::query(sql).execute(tx.connection()).await.unwrap();
        assert!(reserve(&mut tx,&c,socket,&new).await.is_err());
    }
    for state in ["pending","claimed","uncertain"] {
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        sqlx::query("INSERT INTO app.cli_agent_outbox(wid,id,workbench_id,session_key,seq,client_message_id,request_id,body,delivery,status,created_at,updated_at)
          VALUES(app.current_wid(),'q','w',$1,1,'m','r','x','queue',$2,1,1)").bind(KEY).bind(state).execute(tx.connection()).await.unwrap();
        assert!(!tx.cli_eligible(KEY,2).await.unwrap());
        assert!(reserve(&mut tx,&c,socket,&new).await.is_err());
    }
    let mut tx=store.write(&ctx,&fence).await.unwrap();
    let Reservation::New(op)=reserve(&mut tx,&c,socket,&new).await.unwrap() else {panic!()};
    tx.cli_unsent_supervision(&format!("supervision:{new}"),&op).await.unwrap();
    assert_eq!(latest(&mut tx).await.1,"failed");
    tx.commit().await.unwrap();
 }).await
}
