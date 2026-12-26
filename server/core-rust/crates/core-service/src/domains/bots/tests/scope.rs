use super::*;

#[tokio::test]
async fn retirement_rejects_unregistered_writes_and_preview_tracks_late_domains() {
    isolated(retirement_scope).await;
}
async fn retirement_scope(db: Database) {
    let (state, ctx, fence, _) = state(&db).await;
    let app = crate::http::router(&[ROUTES], state.clone());
    let store = state.store().unwrap();
    let bot = create(&app, "scope").await;
    let writes = [
        "INSERT INTO app.agent_journal(wid,task_id,bot_id,objective,result,created_at) VALUES(app.current_wid(),'t',$1,'o','r',1)",
        "INSERT INTO app.file_annotations(wid,bot_id,revision,id,\"start\",\"end\",ciphertext) VALUES(app.current_wid(),$1,'v','a',0,1,'cipher')",
    ];
    for (i, sql) in writes.iter().enumerate() {
        let ticket = preview(&app, &bot, "delete").await;
        db.seed(store, &ctx, &fence, &sql.replace("$1", &format!("'{bot}'")))
            .await;
        assert_eq!(execute(&app, &ticket, &format!("stale-{i}")).await.0, 409);
    }
    let ticket = preview(&app, &bot, "delete").await;
    assert_eq!(execute(&app, &ticket, "delete").await.0, 202);
    for sql in [
        writes[0].replace("'t'", "'new'"),
        writes[1].replace("'a'", "'new'"),
        "UPDATE app.agent_journal SET result='restored' WHERE bot_id=$1".into(),
    ] {
        assert_retired(&db, &fence, &bot, &sql).await;
    }
}

async fn assert_retired(db: &Database, fence: &WriteFence, bot: &str, sql: &str) {
    let mut tx = db.runtime.begin().await.unwrap();
    sqlx::query("SELECT set_config('app.wid',$1,true)")
        .bind(db.wid.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SELECT control.bind_writer($1,1,$2,1)")
        .bind(db.cut)
        .bind(fence.owner_boot())
        .execute(&mut *tx)
        .await
        .unwrap();
    let err = sqlx::query(sql)
        .bind(bot)
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(
        err.as_database_error().unwrap().code().as_deref(),
        Some("23514"),
        "{sql}"
    );
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn bot_scope_handles_reverse_named_partitions_and_plain_inheritance_twice() {
    isolated(partition_scope).await;
}

async fn partition_scope(db: Database) {
    use core_store::postgres::{Migration, migrate};
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
    // Alphabetical installation used to create a local trigger on the leaf
    // before its ancestors tried to clone the same name (SQLSTATE 42710).
    sqlx::raw_sql("
        CREATE TABLE app.scope_z(wid uuid,bot_id text,k int,v int DEFAULT 0) PARTITION BY RANGE(k);
        CREATE TABLE app.scope_m PARTITION OF app.scope_z FOR VALUES FROM (0) TO (100) PARTITION BY RANGE(k);
        CREATE TABLE app.scope_a PARTITION OF app.scope_m FOR VALUES FROM (0) TO (100);
        CREATE TABLE app.scope_base(wid uuid,bot_id text,k int,v int DEFAULT 0);
        CREATE TABLE app.scope_child() INHERITS (app.scope_base);
        SELECT control.register_bot_table('app.'||t,'清理','D06 fixture'),control.protect(('app.'||t)::regclass)
          FROM unnest(ARRAY['scope_z','scope_m','scope_a','scope_base','scope_child']) t;")
        .execute(&db.admin).await.unwrap();
    for _ in 0..2 {
        migrate(&db.admin, Migration::Apply(&dir)).await.unwrap();
    }
    migrate(&db.import, Migration::VerifyImport).await.unwrap();
    let clones: Vec<(String, String)> = sqlx::query_as(
        "SELECT t.tgrelid::regclass::text,p.tgrelid::regclass::text
         FROM pg_trigger t JOIN pg_trigger p ON p.oid=t.tgparentid
         WHERE t.tgname='bot_scope_changed' AND t.tgrelid::regclass::text LIKE 'app.scope_%'
         ORDER BY 1",
    )
    .fetch_all(&db.admin)
    .await
    .unwrap();
    assert_eq!(
        clones,
        [
            ("app.scope_a".into(), "app.scope_m".into()),
            ("app.scope_m".into(), "app.scope_z".into())
        ]
    );
    sqlx::query("ALTER TABLE app.scope_a DISABLE TRIGGER bot_scope_changed")
        .execute(&db.admin)
        .await
        .unwrap();
    let error = migrate(&db.import, Migration::VerifyImport)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("invalid bot scope trigger bot_scope_changed on app.scope_a"),
        "{error}"
    );
    sqlx::query("ALTER TABLE app.scope_a ENABLE TRIGGER bot_scope_changed")
        .execute(&db.admin)
        .await
        .unwrap();

    let runtime: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&db.runtime)
        .await
        .unwrap();
    sqlx::query("SELECT control.provision($1,$2::name,'runtime')")
        .bind(db.wid)
        .bind(runtime)
        .execute(&db.admin)
        .await
        .unwrap();
    let (state, ctx, fence, _) = state(&db).await;
    let app = crate::http::router(&[ROUTES], state.clone());
    let store = state.store().unwrap();
    let bot = create(&app, "partitioned").await;
    let revision = "SELECT revision FROM app.bot_lifecycle_revisions WHERE wid=$1 AND bot_id=$2";
    let mut expected: i64 = sqlx::query_scalar(revision)
        .bind(db.wid)
        .bind(&bot)
        .fetch_one(&db.admin)
        .await
        .unwrap();
    let targets = ["scope_z", "scope_m", "scope_a", "scope_child"];
    for (k, table) in targets.iter().enumerate() {
        // Leave one row per target for the post-retirement UPDATE checks.
        for (delta, sql) in [
            (
                2,
                format!(
                    "INSERT INTO app.{table}(wid,bot_id,k) VALUES
                (app.current_wid(),'{bot}',{k}),(app.current_wid(),'{bot}',{})",
                    k + 10
                ),
            ),
            (1, format!("UPDATE app.{table} SET v=1 WHERE k={k}")),
            (1, format!("DELETE FROM app.{table} WHERE k={}", k + 10)),
        ] {
            db.seed(store, &ctx, &fence, &sql).await;
            expected += delta;
            let actual: i64 = sqlx::query_scalar(revision)
                .bind(db.wid)
                .bind(&bot)
                .fetch_one(&db.admin)
                .await
                .unwrap();
            assert_eq!(actual, expected, "{table} {sql}");
        }
    }
    let ticket = preview(&app, &bot, "delete").await;
    assert_eq!(execute(&app, &ticket, "retire-partitions").await.0, 202);
    for (k, table) in targets.iter().enumerate() {
        for sql in [
            format!("INSERT INTO app.{table}(wid,bot_id,k) VALUES(app.current_wid(),$1,50)"),
            format!("UPDATE app.{table} SET v=2 WHERE bot_id=$1 AND k={k}"),
        ] {
            assert_retired(&db, &fence, &bot, &sql).await;
        }
    }
}

#[tokio::test]
async fn retained_foreign_keys_have_explicit_surviving_anchors() {
    isolated(|db|async move{
        memory::install(&db).await;
        let refs:Vec<(String,String,i64)>=sqlx::query_as("SELECT child.relation_name,parent.relation_name,count(*)
            FROM pg_constraint c JOIN control.bot_table_policy child ON child.relation_name=c.conrelid::regclass::text
            JOIN control.bot_table_policy parent ON parent.relation_name=c.confrelid::regclass::text
            WHERE c.contype='f' AND child.category='保留' AND parent.category='清理' GROUP BY 1,2 ORDER BY 1,2")
            .fetch_all(&db.admin).await.unwrap();
        let expected=[("app.agent_input_receipts","app.inbox",1),("app.device_calls","app.device_grants",1),
            ("app.input_receipt","app.conversations",2),("app.input_receipt","app.inbox",1),
            ("app.input_receipt","app.message",2),("app.memory_write_receipts","app.memory_documents",1),
            ("app.tasks","app.conversations",1)];
        assert_eq!(refs,expected.map(|(a,b,n)|(a.to_string(),b.to_string(),n)));
    }).await;
}
