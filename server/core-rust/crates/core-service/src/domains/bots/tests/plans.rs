use super::*;

#[tokio::test]
async fn cleanup_uses_indexes_for_ten_thousand_rows_under_runtime_rls() {
    isolated(cleanup_plans).await;
}
async fn cleanup_plans(db: Database) {
    let (state, ctx, fence, _) = state(&db).await;
    let store = state.store().unwrap();
    let boot = fence.owner_boot();
    db.seed(store,&ctx,&fence,"INSERT INTO app.personal_connectors(wid,id,name,url,transport,created_at)
        VALUES(app.current_wid(),'conn','sample','https://example.invalid','http',1);
        INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at)
        VALUES(app.current_wid(),'group','sample','',1,0,0,1);
        INSERT INTO app.group_roots(wid,id,used,stopped,session_id,fallback_used)
        VALUES(app.current_wid(),'root',0,0,'s',0);
        INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending)
        VALUES(app.current_wid(),'msg','group','root','test','','[]','','',1,0);
        INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status)
        SELECT app.current_wid(),'b'||n,'personal','local-owner','active' FROM generate_series(0,99) n;").await;
    let fixtures = [
        "chat_attachments(wid,id,name,mime,size,bot_id,session_id,created_at) SELECT app.current_wid(),n::text,'n','text/plain',1,'b'||(n%100),'s',1",
        "archive_upload(wid,id,session_id,bot_id,name,mime,size,updated) SELECT app.current_wid(),n::text,'s','b'||(n%100),'n','text/plain',1,1",
        "job_splits(wid,id,bot_id,conversation_id,title,source_key,created_at) SELECT app.current_wid(),n::text,'b'||(n%100),'c','t',n::text,1",
        "agent_journal(wid,task_id,bot_id,objective,result,created_at) SELECT app.current_wid(),n::text,'b'||(n%100),'o','r',1",
        "personal_connector_monitors(wid,id,connector_id,bot_id,name,created_at) SELECT app.current_wid(),n::text,'conn','b'||(n%100),'n',1",
        "vault_wakeups(wid,request_id,target_kind,target_id,content,session_id,source_key,next_at,created_at) SELECT app.current_wid(),n::text,'bot','b'||(n%100),'','s',n::text,1,1",
        "group_dispatch_waits(wid,group_id,bot_id,root_id,message_id) SELECT app.current_wid(),'group','b'||(n%100),n::text,'msg'",
        "bot_previews(wid,id,bot_id,action,revision,owner_boot,expires_at) SELECT app.current_wid(),n::text,'b'||(n%100),'delete','v',CASE WHEN n<=10 THEN gen_random_uuid() ELSE '@boot@'::uuid END,1",
    ];
    for insert in fixtures {
        let table = insert.split_once('(').unwrap().0;
        for start in (1..=10000).step_by(250) {
            if start % 1000 == 1 {
                store.renew(&ctx, &fence).await.unwrap();
            }
            db.seed(
                store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.{} FROM generate_series({start},{}) n",
                    insert.replace("@boot@", &boot.to_string()),
                    start + 249
                ),
            )
            .await;
        }
        sqlx::query(&format!("ANALYZE app.{table}"))
            .execute(&db.admin)
            .await
            .unwrap();
        let mut tx = db.runtime.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(db.wid.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        let active: bool = sqlx::query_scalar(&format!(
            "SELECT row_security_active('app.{table}'::regclass)"
        ))
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert!(active);
        let plan: Vec<String> = if table == "bot_previews" {
            store.renew(&ctx, &fence).await.unwrap();
            sqlx::query("SELECT control.bind_writer($1,1,$2,1)")
                .bind(db.cut)
                .bind(boot)
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query_scalar(&format!(
                "EXPLAIN (ANALYZE,COSTS OFF) {}",
                core_store::domains::bots::DISCARD_OLD_PREVIEWS
            ))
            .bind(boot)
            .fetch_all(&mut *tx)
            .await
            .unwrap()
        } else {
            let predicate = match table {
                "vault_wakeups" => "target_kind='bot' AND target_id=$1 AND status='pending'",
                "personal_connector_monitors" => "bot_id=$1 AND enabled=1",
                _ => "bot_id=$1",
            };
            sqlx::query_scalar(&format!(
                "EXPLAIN (ANALYZE,COSTS OFF) SELECT EXISTS(SELECT FROM app.{table}
                WHERE wid=app.current_wid() AND {predicate})"
            ))
            .bind("gone")
            .fetch_all(&mut *tx)
            .await
            .unwrap()
        };
        assert!(
            !plan.iter().any(|line| line.contains("Seq Scan")),
            "{table} {plan:?}"
        );
        tx.rollback().await.unwrap();
    }
}
