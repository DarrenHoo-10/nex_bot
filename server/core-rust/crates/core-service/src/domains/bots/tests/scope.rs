use super::*;

#[tokio::test]
async fn retirement_accepts_late_history_then_rejects_new_writes() {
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
    let ticket = preview(&app, &bot, "delete").await;
    for sql in writes {
        db.seed(store, &ctx, &fence, &sql.replace("$1", &format!("'{bot}'")))
            .await;
    }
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

    sqlx::query(
        "UPDATE control.bot_table_policy SET scope_mode='none',category='保留'
        WHERE relation_name='app.scope_child'",
    )
    .execute(&db.admin)
    .await
    .unwrap();
    let error = migrate(&db.admin, Migration::Apply(&dir))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("inconsistent bot scope modes on app.scope_base and app.scope_child"),
        "{error}"
    );
    sqlx::query(
        "UPDATE control.bot_table_policy SET scope_mode='guard',category='清理'
        WHERE relation_name='app.scope_child'",
    )
    .execute(&db.admin)
    .await
    .unwrap();
    migrate(&db.import, Migration::VerifyImport).await.unwrap();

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
    let targets = ["scope_z", "scope_m", "scope_a", "scope_child"];
    for (k, table) in targets.iter().enumerate() {
        // Leave one row per target for the post-retirement UPDATE checks.
        db.seed(
            store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.{table}(wid,bot_id,k) VALUES
                (app.current_wid(),'{bot}',{k}),(app.current_wid(),'{bot}',{other});
             UPDATE app.{table} SET v=1 WHERE k={k};
             DELETE FROM app.{table} WHERE k={other}",
                other = k + 10
            ),
        )
        .await;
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

#[tokio::test]
async fn hot_rows_in_two_sessions_do_not_wait_but_retirement_still_takes_the_bot_lock() {
    isolated(hot_sessions).await;
}

async fn hot_sessions(db: Database) {
    let (state, ctx, fence, partners) = state(&db).await;
    let store = state.store().unwrap();
    let app = crate::http::router(&[ROUTES], state.clone());
    let bot = create(&app, "two sessions").await;
    db.seed(store,&ctx,&fence,&format!("
        INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
            SELECT app.current_wid(),'c'||n,'{bot}','local-owner','open' FROM generate_series(1,2) n;
        INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
            SELECT app.current_wid(),'t'||n,'{bot}','local-owner','c'||n,'succeeded',1,10,2 FROM generate_series(1,2) n;
        INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
            SELECT app.current_wid(),'r'||n,'personal','local-owner','c'||n,'{bot}','s'||n,'1','1','active',1 FROM generate_series(1,2) n;
        INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,sender_session_id,client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
            SELECT app.current_wid(),'i'||n,'personal','local-owner','{bot}','c'||n,'t'||n,'s','m'||n,1,'start','[1]',repeat('a',64),'accepted',1 FROM generate_series(1,2) n;")).await;
    let ticket = preview(&app, &bot, "delete").await;
    let updates = [
        "UPDATE app.tasks SET version=version+1 WHERE bot_id=$1 AND conversation_id=$2",
        "UPDATE app.runtime_sessions SET version=version+1 WHERE bot_id=$1 AND conversation_id=$2",
        "UPDATE app.conversation_inputs SET status='discarded',discarded_reason='privacy',content_json='{}' WHERE bot_id=$1 AND conversation_id=$2",
    ];
    let mut first = db.runtime.begin().await.unwrap();
    let mut second = db.runtime.begin().await.unwrap();
    // Neither transaction can commit until both have performed all writes.
    // Any revision-row conflict in this loop hits lock_timeout.
    for (tx, session) in [(&mut first, "c1"), (&mut second, "c2")] {
        sqlx::query("SELECT set_config('app.wid',$1,true),set_config('lock_timeout','150ms',true)")
            .bind(db.wid.to_string())
            .execute(&mut **tx)
            .await
            .unwrap();
        sqlx::query("SELECT control.bind_writer($1,1,$2,1)")
            .bind(db.cut)
            .bind(fence.owner_boot())
            .execute(&mut **tx)
            .await
            .unwrap();
        for statement in updates {
            let n = sqlx::query(statement)
                .bind(&bot)
                .bind(session)
                .execute(&mut **tx)
                .await
                .unwrap()
                .rows_affected();
            assert_eq!(n, 1);
        }
    }
    let mut retire = store.write(&ctx, &fence).await.unwrap();
    let blocked = retire
        .execute_bot(
            partners.as_ref(),
            &state.service::<Bots>().unwrap().protection,
            "blocked",
            ticket["previewId"].as_str().unwrap(),
            None,
        )
        .await;
    assert!(matches!(blocked, Err(CoreError::Busy)));
    drop(retire);
    let (a, b) = tokio::join!(first.commit(), second.commit());
    a.unwrap();
    b.unwrap();
    assert_eq!(execute(&app, &ticket, "retired").await.0, 202);
    for statement in updates {
        assert_retired(&db, &fence, &bot, &statement.replace("$2", "'c1'")).await;
    }
}

#[tokio::test]
async fn normal_writes_leave_imported_preview_counters_untouched() {
    isolated(|db| async move {
        let (state,ctx,fence,_) = state(&db).await;
        let store = state.store().unwrap();
        let app = crate::http::router(&[ROUTES],state.clone());
        let bot = create(&app,"snapshot").await;
        db.seed(store,&ctx,&fence,&format!("
            INSERT INTO app.bot_lifecycle_revisions VALUES(app.current_wid(),'{bot}',5);
            INSERT INTO app.attachment_revision VALUES(app.current_wid(),'{bot}',6);
            INSERT INTO app.todo_lifecycle_revisions VALUES(app.current_wid(),'{bot}',7);
            INSERT INTO app.chat_attachments(wid,id,name,mime,size,bot_id,session_id,created_at)
              VALUES(app.current_wid(),'a','a.txt','text/plain',1,'{bot}','s',1);
            INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,bot_id,priority,status,created_at,updated_at)
              VALUES(app.current_wid(),'td','personal','local-owner','todo','{bot}','普通','todo',1,1);
            UPDATE app.todos SET title='changed' WHERE id='td';
            DELETE FROM app.chat_attachments WHERE id='a'")).await;
        let counts:(i64,i64,i64,bool) = sqlx::query_as(
            "SELECT (SELECT revision FROM app.bot_lifecycle_revisions WHERE wid=$1 AND bot_id=$2),
                    (SELECT revision FROM app.attachment_revision WHERE wid=$1 AND bot_id=$2),
                    (SELECT revision FROM app.todo_lifecycle_revisions WHERE wid=$1 AND bot_id=$2),
                    to_regclass('control.pending_bot_revision') IS NULL AND NOT EXISTS (
                      SELECT FROM pg_trigger WHERE tgname IN ('bot_scope_delete',
                           'lifecycle_scope_todos','routine_lifecycle','lifecycle_scope_chat_attachments','flush_bot_revisions'))"
        ).bind(db.wid).bind(&bot).fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts,(5,6,7,true));
    }).await;
}
