use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};

fn inspect(plan: &Value, indexes: &mut Vec<String>) {
    assert_ne!(plan["Node Type"], "Seq Scan", "{}", plan["Relation Name"]);
    if let Some(index) = plan["Index Name"].as_str() {
        indexes.push(index.into())
    }
    for child in plan["Plans"].as_array().into_iter().flatten() {
        inspect(child, indexes)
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
        db.seed(&store,&ctx,&fence,&format!("
        INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
        SELECT app.current_wid(),'d:codex:'||i,'d','codex',i::text,'','/tmp','idle',i,1,1 FROM generate_series({start},{end}) i;
        INSERT INTO app.cli_agent_images(wid,id,device_id,origin,mime,size,ciphertext,created_at,published)
        SELECT app.current_wid(),i::text,'d','https://example.test','image/png',8,'test',i,CASE WHEN i%10=0 THEN 0 ELSE 1 END FROM generate_series({start},{end}) i;
        INSERT INTO app.cli_history_images(wid,id,session_key,item_id,locator,file_id)
        SELECT app.current_wid(),'h'||i,'d:codex:'||i,'a','history:1:'||repeat('a',64),CASE WHEN i%10=0 THEN NULL ELSE i::text END FROM generate_series({start},{end}) i;
        ")).await;
    }
    for name in [
        "cli_agent_sessions",
        "cli_agent_images",
        "cli_history_images",
    ] {
        sqlx::query(&format!("ANALYZE app.{name}"))
            .execute(&db.admin)
            .await
            .unwrap();
    }
    store.renew(&ctx, &fence).await.unwrap();
    let mut tx = store.write(&ctx, &fence).await.unwrap();
    tx.lock_workflow().await.unwrap();
    macro_rules! plan {
        ($sql:ident $(,$arg:expr)*)=>{
            {
                let query=format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {}",$sql);
                let p:Value=sqlx::query_scalar(&query)$(.bind($arg))*.fetch_one(tx.connection()).await.unwrap();
                let mut indexes=vec![];
                inspect(&p[0]["Plan"],&mut indexes);
                println!("D25 {} {indexes:?}",stringify!($sql));
                assert!(!indexes.is_empty());
            }
        };
    }
    let locator = format!("history:1:{}", "a".repeat(64));
    plan!(RECENT, vec!["d:codex:2", "d:codex:7"]);
    plan!(HISTORY, "h1");
    plan!(
        LOCATORS,
        "d:codex:2",
        json!([{"item":"a","locator":locator}])
    );
    plan!(SWEEP, now_ms());
    let entries = [("a".into(), locator.clone()), ("b".into(), locator)];
    let mut first = tx.cli_locators("d:codex:2", &entries).await.unwrap();
    let mut second = tx.cli_locators("d:codex:2", &entries).await.unwrap();
    first.sort();
    second.sort();
    assert_eq!(first, second);
    let mut existing = tx
        .cli_existing_locators("d:codex:2", &entries)
        .await
        .unwrap();
    existing.sort();
    assert_eq!(existing, first);
    assert_eq!(first[0].2, "h2");
    tx.cli_bind_image(&first[1].2, "1").await.unwrap();
    assert_eq!(
        tx.cli_bind_image(&first[1].2, "2").await,
        Err(CoreError::Conflict)
    );
    assert_eq!(
        tx.cli_history_image(&first[1].2)
            .await
            .unwrap()
            .unwrap()
            .3
            .as_deref(),
        Some("1")
    );
    sqlx::query("DELETE FROM app.cli_history_images WHERE wid=app.current_wid() AND id=$1")
        .bind(&first[1].2)
        .execute(tx.connection())
        .await
        .unwrap();
    assert!(tx.cli_image("1").await.is_ok());
    assert!(tx.cli_clean_images().await.unwrap());
    assert!(tx.cli_image("1").await.is_ok());
    let remaining: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.cli_agent_images WHERE wid=app.current_wid() AND published=0",
    )
    .fetch_one(tx.connection())
    .await
    .unwrap();
    assert_eq!(remaining, 872);
    tx.commit().await.unwrap();
}
#[tokio::test]
async fn lookup_sweep_and_repeated_history() {
    isolated(scenario).await
}
