use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};
const KEY: &str = "d:pi:sample";

async fn scenario(db: Database) {
    let store = db.store().await;
    let (ctx, _) = workspace(db.wid, 1);
    let f = ctx.claim(&store, &call()).await.unwrap();
    let c = WorkspaceCipher::from_root(&[13; 32], None).unwrap();
    db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
        INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
        VALUES(app.current_wid(),'d:pi:sample','d','pi','sample','','/demo','idle',1,1,1);
        INSERT INTO app.cli_summary_settings(wid,id,connection_id,model,version) VALUES(app.current_wid(),1,'provider','model',1);").await;
    let mut tx = store.write(&ctx, &f).await.unwrap();
    tx.lock_workflow().await.unwrap();
    let now = now_ms();
    tx.cli_event(KEY,&json!({"type":"cli.turns","deviceNow":now,"turns":[{"turnId":"t1","startedAt":now-500,"endedAt":now-100,"outcome":"end","events":[]}]}),&c,"ws","owner").await.unwrap();
    let meta = tx.cli_timeline_sessions(&[KEY], true, false).await.unwrap();
    assert_eq!(meta[0]["hasLedger"], true);
    let window = tx
        .cli_window(now - 2000, now + 1000, now + 1000, true)
        .await
        .unwrap();
    assert_eq!(window[0]["id"], "t1");
    let settings = tx.cli_settings("summary-settings").await.unwrap();
    for i in 1..=3 {
        tx.cli_plan_summary(KEY, &settings, &c).await.unwrap();
        let t = tx
            .cli_take_task("summary", None, &c)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(t.input["batch"], json!(["t1"]));
        tx.cli_finish(&t, &Ok(json!({"invalid":true})), &c)
            .await
            .unwrap();
        let (a,b,d):(i64,i64,i64)=sqlx::query_as("SELECT parse_failures,covered_until,retry_at FROM app.cli_agent_summaries WHERE wid=app.current_wid() AND session_key=$1").bind(KEY).fetch_one(tx.connection()).await.unwrap();
        if i < 3 {
            assert_eq!(a, i);
            assert_eq!(b, 0);
            assert!(d >= now + 600000 * (1 << i));
        } else {
            assert_eq!(a, 0);
            assert!(b > 0);
            assert_eq!(d, 0)
        }
        sqlx::query("UPDATE app.cli_agent_summaries SET retry_at=0 WHERE wid=app.current_wid() AND session_key=$1").bind(KEY).execute(tx.connection()).await.unwrap();
        sqlx::query("UPDATE app.cli_agent_sessions SET summary_attempt_at=0 WHERE wid=app.current_wid() AND key=$1").bind(KEY).execute(tx.connection()).await.unwrap();
    }
    tx.cli_schedule("next_step", KEY, "s", &json!({}), now, &c)
        .await
        .unwrap();
    let t = tx
        .cli_take_task("next_step", None, &c)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        tx.cli_book(&t, "m", 400001).await.unwrap(),
        Booking::Exhausted
    );
    assert_eq!(tx.cli_book(&t, "m", 1000).await.unwrap(), Booking::Reserved);
    assert_eq!(tx.cli_book(&t, "m", 1000).await.unwrap(), Booking::Existing);
    tx.cli_finish(
        &t,
        &Ok(json!({"suggestion":"ok","usage":{"inputTokens":24,"outputTokens":6,"cacheRead":12}})),
        &c,
    )
    .await
    .unwrap();
    assert_eq!(
        tx.cli_finish(&t, &Ok(json!({"suggestion":"again"})), &c)
            .await,
        Err(CoreError::Conflict)
    );
    let receipt:(String,i64,i64,i64)=sqlx::query_as("SELECT status,input_tokens,output_tokens,cache_read FROM app.cli_next_step_usage WHERE wid=app.current_wid() AND id='s'").fetch_one(tx.connection()).await.unwrap();
    assert_eq!(receipt, ("succeeded".into(), 24, 6, 12));
    tx.cli_accept_native(KEY, "t1", "", &c).await.unwrap();
    assert!(tx.cli_native(KEY, "t1").await.unwrap());
    assert!(!tx.cli_native(KEY, "t2").await.unwrap());
    tx.commit().await.unwrap();
}
#[tokio::test]
async fn summary_retry_budget_and_native_precedence() {
    isolated(scenario).await
}
