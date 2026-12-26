use super::notifications::MOBILE_ROOTS;
use super::*;
const HEAD:&str="INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name) VALUES(app.current_wid(),'b','personal','local-owner','active','Bot');";
fn frame(keys: &[V], time: i64) -> V {
    let items=keys.iter().enumerate().map(|(i,key)|json!({"key":key,"since":time,"rank":if i%2==0{20}else{0},"phase":if i%2==0{"done"}else{"error"},"counted":i%2!=0,"mobileTitle":"保留标题"})).collect::<Vec<_>>();
    json!({"type":"attention","sessions":[{"key":"dev:pi:active","phase":"needs_you"}],"unread":3,"needsYou":1,"mobileCompletions":items})
}

#[tokio::test]
async fn mobile_batch_matches_legacy_roots_and_turn_routing() {
    async fn scenario(db: Database) {
        let ctx = test_context(db.wid, Principal::Job("attention".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let fixture = &legacy_cases()["mobile"];
        for w in fixture["workers"].as_array().unwrap() {
            sqlx::query("INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at) VALUES(app.current_wid(),$1,'dev:pi:lead-'||$1,'dev','work','/src','{}',$1,1,50)").bind(s(w,"run")).execute(tx.connection()).await.unwrap();
            sqlx::query("INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at) VALUES(app.current_wid(),$1,$1,'pi-1','pi','dev',$2,'/src','default',$3,2,30)").bind(s(w,"run")).bind(s(w,"key")).bind(s(w,"state")).execute(tx.connection()).await.unwrap();
        }
        for d in fixture["dispatches"].as_array().unwrap() {
            sqlx::query("INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at) VALUES(app.current_wid(),$1,'b',$2,'work',$1,50,50,100)").bind(s(d,"status")).bind(s(d,"key")).execute(tx.connection()).await.unwrap();
        }
        // Exercise the pre-commit D25 hook before the inserted records are visible
        // on any other connection, including sessions outside the current team.
        for turn in fixture["turns"].as_array().unwrap() {
            let mut v = frame(
                fixture["keys"].as_array().unwrap(),
                turn["since"].as_i64().unwrap(),
            );
            let mut expected = v.clone();
            expected["mobileCompletions"]
                .as_array_mut()
                .unwrap()
                .retain(|item| turn["expected"].as_array().unwrap().contains(&item["key"]));
            tx.team_filter_mobile_completions(&mut v).await.unwrap();
            assert_eq!(v, expected);
        }
        tx.commit().await.unwrap();
        // Rechecking at enqueue time must not lock the workflow, drop unrelated
        // desktop requests, or coalesce different turns sharing the same key.
        let mut writer = store.write(&ctx, &fence).await.unwrap();
        writer.lock_workflow().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        let mut v = frame(
            &[json!("dev:pi:bot-accepted"), json!("dev:pi:bot-accepted")],
            75,
        );
        v["mobileCompletions"][1]["since"] = 101.into();
        v["mobileCompletions"][0]["phase"] = "asked".into();
        v["mobileCompletions"][1]["phase"] = "asked".into();
        let keep = v["mobileCompletions"][1].clone();
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            read.team_filter_mobile_completions(&mut v),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(v["mobileCompletions"], json!([keep]));
        assert_eq!(v["sessions"][0]["phase"], "needs_you");
        assert_eq!(v["needsYou"], 1);
        let mut silent = frame(
            &[
                json!("dev:pi:active"),
                json!("dev:pi:finished"),
                json!("dev:pi:bot-needs_user"),
            ],
            75,
        );
        read.team_filter_mobile_completions(&mut silent)
            .await
            .unwrap();
        assert!(silent.get("mobileCompletions").is_none());
        read.team_filter_mobile_completions(&mut silent)
            .await
            .unwrap();
        drop(read);
        drop(writer);
        let mut device = store.read(&context(db.wid).await).await.unwrap();
        assert_eq!(
            device.team_filter_mobile_completions(&mut v).await,
            Err(CoreError::Forbidden)
        );
        assert!(v.get("mobileCompletions").is_none());
    }
    isolated(scenario).await
}
#[tokio::test]
async fn mobile_enqueue_rechecks_a_full_batch_after_a_dispatch_starts() {
    async fn scenario(db: Database) {
        let ctx = test_context(db.wid, Principal::Job("attention".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let keys = (0..200)
            .map(|i| json!(format!("dev:pi:row{i}")))
            .collect::<Vec<_>>();
        let mut v = frame(&keys, 200);
        let expected = v.clone();
        store
            .read(&ctx)
            .await
            .unwrap()
            .team_filter_mobile_completions(&mut v)
            .await
            .unwrap();
        assert_eq!(v, expected);
        for start in (0..10_000_i32).step_by(250) {
            store.renew(&ctx, &fence).await.unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
            sqlx::query("INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at) SELECT app.current_wid(),i::text,'b','dev:pi:row'||i,'title','running',220,220,220 FROM generate_series($1::integer,$2::integer) i")
                .bind(start).bind(start+249).execute(tx.connection()).await.unwrap();
            tx.commit().await.unwrap();
        }
        sqlx::query("ANALYZE app.bot_cli_dispatches")
            .execute(&db.admin)
            .await
            .unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        read.team_filter_mobile_completions(&mut v).await.unwrap();
        assert!(v.get("mobileCompletions").is_none());
        let sql = format!("EXPLAIN (ANALYZE,BUFFERS,FORMAT JSON) {MOBILE_ROOTS}");
        let plan: V = sqlx::query_scalar(&sql)
            .bind(vec!["dev:pi:row9999"])
            .bind(vec![200_i64])
            .fetch_one(read.connection())
            .await
            .unwrap();
        let root = &plan[0]["Plan"];
        let path = root.to_string();
        assert!(
            path.contains("bot_cli_dispatches_session"),
            "expected scoped session lookup: {root}"
        );
        eprintln!(
            "D23 mobile 10000 dispatches: {} blocks",
            root["Shared Hit Blocks"]
        );
    }
    isolated(scenario).await
}

#[tokio::test]
async fn dispatched_worker_completion_does_not_reach_mobile() {
    isolated(|db| async move {
        let ctx = test_context(db.wid, Principal::Job("attention".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,HEAD).await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        sqlx::query("INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
            VALUES(app.current_wid(),'r','dev:pi:lead','dev','work','/src','{}','active',1,50)").execute(tx.connection()).await.unwrap();
        sqlx::query("INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at)
            VALUES(app.current_wid(),'w','r','pi-1','pi','dev','dev:pi:worker','/src','default','active',2,30)")
            .execute(tx.connection()).await.unwrap();
        let mut result=frame(&[json!("dev:pi:worker")],40);
        tx.team_filter_mobile_completions(&mut result).await.unwrap();
        assert!(result.get("mobileCompletions").is_none());
        let mut attention=frame(&[json!("dev:pi:worker"),json!("dev:pi:lead")],40);
        tx.team_filter_mobile_completions(&mut attention).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(attention["mobileCompletions"].as_array().unwrap().len(),1);
        assert_eq!(attention["mobileCompletions"][0]["key"],"dev:pi:lead");
        assert_eq!(attention["unread"],3);
    }).await
}
