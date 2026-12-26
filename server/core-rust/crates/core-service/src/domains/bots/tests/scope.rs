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
        let err = sqlx::query(&sql)
            .bind(&bot)
            .execute(&mut *tx)
            .await
            .unwrap_err();
        assert_eq!(
            err.as_database_error().unwrap().code().as_deref(),
            Some("23514")
        );
        tx.rollback().await.unwrap();
    }
}

#[tokio::test]
async fn retained_foreign_keys_have_explicit_surviving_anchors() {
    isolated(|db|async move{
        let refs:Vec<(String,String,i64)>=sqlx::query_as("SELECT child.relation_name,parent.relation_name,count(*)
            FROM pg_constraint c JOIN control.bot_table_policy child ON child.relation_name=c.conrelid::regclass::text
            JOIN control.bot_table_policy parent ON parent.relation_name=c.confrelid::regclass::text
            WHERE c.contype='f' AND child.category='保留' AND parent.category='清理' GROUP BY 1,2 ORDER BY 1,2")
            .fetch_all(&db.admin).await.unwrap();
        let expected=[("app.agent_input_receipts","app.inbox",1),("app.device_calls","app.device_grants",1),
            ("app.input_receipt","app.conversations",2),("app.input_receipt","app.inbox",1),
            ("app.input_receipt","app.message",2),("app.tasks","app.conversations",1)];
        assert_eq!(refs,expected.map(|(a,b,n)|(a.to_string(),b.to_string(),n)));
    }).await;
}
