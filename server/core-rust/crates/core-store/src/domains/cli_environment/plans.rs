//! Run production SQL with the normal workspace role and planner settings.
//! The fixture creates its own empty database and cleans it up on failure.
use super::*;
use crate::{
    Store,
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};

fn inspect(node: &Value, indexes: &mut Vec<String>, scans: &mut Vec<String>) {
    if let Some(index) = node["Index Name"].as_str() {
        indexes.push(index.to_owned());
    }
    if node["Node Type"] == "Seq Scan" {
        scans.push(
            node["Relation Name"]
                .as_str()
                .unwrap_or("unknown")
                .to_owned(),
        );
    }
    if let Some(children) = node["Plans"].as_array() {
        for child in children {
            inspect(child, indexes, scans);
        }
    }
}

async fn scenario(db: Database) {
    let store = db.store().await;
    let (ctx, _) = workspace(db.wid, 1);
    let fence = ctx.claim(&store, &call()).await.unwrap();
    db.seed(
        &store,
        &ctx,
        &fence,
        "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
    )
    .await;
    for start in (1..=10000).step_by(250) {
        store.renew(&ctx, &fence).await.unwrap();
        let end = start + 249;
        db.seed(&store,&ctx,&fence,&format!(r#"
 INSERT INTO app.cli_agent_accounts(wid,device_id,account_id,engine,name,built_in,is_default,shared_home,continuation_key,status,updated_at)
 SELECT app.current_wid(),'d'||(i%100),'id'||(i/100),'pi','user'||i,false,false,false,'dir','ok',i
 FROM generate_series({start},{end}) AS i;
 INSERT INTO app.cli_worktree_aliases(wid,id,device_id,repo_root,repo_root_key,path,path_key,name,last_used_at,created_at,updated_at)
 SELECT app.current_wid(),i::text,'d'||(i%100),'/r'||(i/100%5),'/r'||(i/100%5),'/p/'||i,'/p/'||i,'alias',i,i,i
 FROM generate_series({start},{end}) AS i;
 INSERT INTO app.cli_environment_flows(wid,device_id,flow_id,actor,account_id,method,socket,expires_at,closed)
 SELECT app.current_wid(),'d'||(i%100),i::text,'owner','id'||(i/100),'apikey','00000000-0000-0000-0000-000000000001'::uuid,10001,i>500
 FROM generate_series({start},{end}) AS i;
 INSERT INTO app.cli_environment_ops(wid,op_id,device_id,socket,actor,op,engine,state,created_at,due_at,finished_at,checks)
 SELECT app.current_wid(),gen_random_uuid(),'d'||(i%100),gen_random_uuid(),'owner','account_probe','pi',
        CASE WHEN i%50=0 THEN 'unknown' ELSE 'succeeded' END,i,i,i,CASE WHEN i%50=0 THEN 8 ELSE 0 END
 FROM generate_series({start},{end}) AS i;
 "#)).await;
    }
    for name in [
        "cli_agent_accounts",
        "cli_worktree_aliases",
        "cli_environment_flows",
        "cli_environment_ops",
    ] {
        sqlx::query(&format!("ANALYZE app.{name}"))
            .execute(&db.admin)
            .await
            .unwrap();
    }
    store.renew(&ctx, &fence).await.unwrap();
    let mut tx = store.write(&ctx, &fence).await.unwrap();
    let mut scans = vec![];
    macro_rules! plan {
        ($name:literal,$sql:expr $(,$param:expr)*)=>{
            {
                let sql=format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {}",$sql);
                let value:Value=sqlx::query_scalar(&sql).bind(db.wid)$(.bind($param))*.fetch_one(tx.connection()).await.unwrap();
                let mut indexes=vec![];
                let root=&value[0]["Plan"];
                inspect(root,&mut indexes,&mut scans);
                println!("D24 PLAN {} indexes={} rows={} blocks={}",$name,indexes.join(","),root["Actual Rows"],root["Shared Hit Blocks"]);
                assert!(!indexes.is_empty(),"missing index for {}",$name);
            }
        };
    }
    plan!("accounts", ACCOUNTS, "d1");
    plan!("aliases_all", ALIASES_ALL);
    plan!("aliases_device", ALIASES_DEVICE, "d1");
    plan!("aliases_repo", ALIASES_REPO, "d1", "/r0");
    plan!("alias_path", ALIAS_PATH, "d1", "/p/1");
    plan!(
        "flow",
        journal::FLOW_VISIBLE,
        "d1",
        "1",
        "owner",
        Uuid::from_u128(1),
        1_i64
    );
    plan!(
        "cancel",
        journal::CANCEL_FLOW,
        "d1",
        "101",
        "owner",
        10000_i64
    );
    sqlx::query("SET LOCAL plan_cache_mode=force_generic_plan")
        .execute(tx.connection())
        .await
        .unwrap();
    plan!(
        "cancel_offline",
        journal::CANCEL_FLOW,
        "d1",
        "201",
        "owner",
        10000_i64
    );
    plan!("aliases_device_generic", ALIASES_DEVICE, "d1");
    plan!("aliases_repo_generic", ALIASES_REPO, "d1", "/r0");
    sqlx::query("SET LOCAL plan_cache_mode=auto")
        .execute(tx.connection())
        .await
        .unwrap();
    plan!(
        "disconnect",
        journal::DISCONNECT,
        "d2",
        Uuid::from_u128(1),
        10000_i64
    );
    plan!(
        "pending_harnesses",
        super::recovery::PENDING_HARNESSES,
        "d0"
    );
    plan!("rearm", super::recovery::REARM, "d0", 10000_i64);
    let rearmed: i64 = sqlx::query_scalar("SELECT count(*) FROM app.cli_environment_ops WHERE wid=$1 AND device_id='d0' AND state='unknown' AND checks=0")
        .bind(db.wid).fetch_one(tx.connection()).await.unwrap();
    assert_eq!(rearmed, 64);
    plan!("supersede", journal::SUPERSEDE, "d1", "id0", "new");
    plan!("due", journal::DUE, 10000_i64);
    plan!("prune", journal::PRUNE, 9000_i64);
    assert!(scans.is_empty(), "sequential scans: {scans:?}");
    let (kept, pending): (i64, i64) = sqlx::query_as(
        "SELECT count(*),count(*) FILTER(WHERE state='unknown')
         FROM app.cli_environment_ops WHERE wid=$1",
    )
    .bind(db.wid)
    .fetch_one(tx.connection())
    .await
    .unwrap();
    assert_eq!((kept, pending), (9800, 200));
    // Roll back EXPLAIN ANALYZE's update/delete before fixture cleanup.
    drop(tx);
}

#[tokio::test]
async fn indexed_access_with_ten_thousand_rows_per_table() {
    isolated(scenario).await
}
