use super::*;

#[tokio::test]
async fn parallel_starts_share_one_run_and_respect_its_last_seat() {
    isolated(|db| async move {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                r#"{HEAD}
            INSERT INTO app.cli_team_settings(wid,id,settings_json,updated_at)
            VALUES(app.current_wid(),1,'{{"maxWorkers":3}}',1);"#
            ),
        )
        .await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut live = facts();
        live.devices[0]["engines"] = json!(["pi", "codex"]);
        let mut notices = store.subscribe_topics();
        let submit = async |frame: TeamCall| {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let result = tx.team_call(&frame, &live, &cipher).await.unwrap();
            let committed = tx.commit().await.unwrap();
            assert!(committed.cursor.is_none());
            result
        };
        let (a, b) = tokio::join!(submit(start("a")), submit(start("b")));
        assert_eq!(a["data"]["runId"], b["data"]["runId"]);
        let mut names = [s(&a["data"], "worker"), s(&b["data"], "worker")];
        names.sort();
        assert_eq!(names, ["pi-1", "pi-2"]);
        let mut wakes = 0;
        while let Ok(notice) = notices.try_recv() {
            if notice.topic == TOPIC {
                assert!(notice.cursor.is_none());
                wakes += 1;
            }
        }
        assert_eq!(wakes, 2);
        let mut pair = start("pair");
        pair.args["review"] = "pi".into();
        assert!(s(&submit(pair).await, "error").contains("两个工人名额"));
        let mut other = start("d");
        other.args["agent"] = "codex".into();
        let (c, d, again) = tokio::join!(submit(start("c")), submit(other), submit(start("c")));
        assert_eq!(c, again);
        let results = [c, d];
        assert_eq!(
            results
                .iter()
                .filter(|v| v["data"]["worker"].is_string())
                .count(),
            1
        );
        assert_eq!(
            results
                .iter()
                .filter(|v| s(v, "error").contains("工人上限"))
                .count(),
            1
        );
        let mut read = store.read(&ctx).await.unwrap();
        let counts: V = sqlx::query_scalar(
            "SELECT jsonb_build_array(
            (SELECT count(*) FROM app.cli_team_runs),(SELECT count(*) FROM app.cli_team_workers),
            (SELECT count(*) FROM app.cli_team_tasks),(SELECT count(*) FROM app.cli_team_effects),
            (SELECT count(*) FROM app.cli_team_call_receipts))",
        )
        .fetch_one(read.connection())
        .await
        .unwrap();
        assert_eq!(counts, json!([1, 3, 3, 3, 5]));
    })
    .await
}

#[tokio::test]
async fn finish_cannot_race_a_new_assignment_on_the_same_run() {
    async fn scenario(db: Database, follow: bool) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "{}
            UPDATE app.cli_team_dispatches SET status='reported' WHERE id='a';
            UPDATE app.cli_team_tasks SET status='succeeded' WHERE id='t';",
                session_tests::SEED
            ),
        )
        .await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let submit = async |frame: TeamCall| {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let result = tx.team_call(&frame, &facts(), &cipher).await.unwrap();
            tx.commit().await.unwrap();
            result
        };
        let mut done = start("done");
        done.command = "done".into();
        let mut assignment = start("more");
        if follow {
            assignment.command = "send".into();
            assignment.args = json!({"worker":"worker","body":"more"});
        } else {
            assignment.args["runId"] = "r".into();
        }
        let (finished, sent) = tokio::join!(submit(done), submit(assignment));
        let assigned = if follow {
            sent["ok"] == true
        } else {
            sent["data"]["worker"].is_string()
        };
        assert_ne!(finished["ok"] == true, assigned, "{finished} {sent}");
        let mut read = store.read(&ctx).await.unwrap();
        let state: V = sqlx::query_scalar(
            "SELECT jsonb_build_array(status,
            (SELECT count(*) FROM app.cli_team_dispatches WHERE status IN ('starting','running')))
            FROM app.cli_team_runs WHERE id='r'",
        )
        .fetch_one(read.connection())
        .await
        .unwrap();
        assert_eq!(
            state,
            if finished["ok"] == true {
                json!(["finished", 0])
            } else {
                json!(["active", 1])
            }
        );
    }
    for follow in [false, true] {
        isolated(move |db| scenario(db, follow)).await;
    }
}

#[tokio::test]
async fn human_input_during_reviewer_pass_requires_recheck() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store,&ctx,&fence,&format!("{}
            INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at)
            VALUES(app.current_wid(),'author','r','author','pi','dev','dev:pi:author','/src','full','active',1,1);
            INSERT INTO app.cli_team_reviews(wid,run_id,implementer,reviewer,phase,max_rounds,updated_at)
            VALUES(app.current_wid(),'r','author','w','reviewing',3,1);",session_tests::SEED)).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut live = facts();
        live.key = "dev:pi:w".into();
        live.sessions.insert(
            "dev:pi:author".into(),
            json!({"online":true,"state":"idle"}),
        );
        let mut frame = start("pass");
        frame.r#ref = Some("pi:w".into());
        frame.command = "report".into();
        frame.args = json!({"assignmentId":"a","outcome":"succeeded","verdict":"pass","body":"ok"});
        let mut human = store.write(&ctx, &fence).await.unwrap();
        let mut reviewer = store.write(&ctx, &fence).await.unwrap();
        human.team_user_input("dev:pi:author").await.unwrap();
        // Until the human commits, the reviewer's first snapshot sees zero inputs.
        let (report, commit) = tokio::join!(reviewer.team_call(&frame, &live, &cipher), async {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            human.commit().await
        });
        commit.unwrap();
        let report = report.unwrap();
        assert_eq!(report["ok"], true, "{report}");
        reviewer.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        let gate = read.team_gate("author").await.unwrap();
        assert_eq!(gate["implementer_inputs"], 1);
        assert_eq!(gate["phase"], "reviewing");
        assert_eq!(gate["action"], "recheck");
        assert_eq!(read.team_result(&frame, &live).await.unwrap(), Some(report));
    }
    isolated(scenario).await
}

#[tokio::test]
async fn concurrent_first_settings_and_bot_patches_merge() {
    isolated(|db| async move {
        let ctx = test_context(db.wid, Principal::User("local-owner".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "{HEAD}
            INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
            INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name)
            VALUES(app.current_wid(),'one','personal','local-owner','active','one'),
                  (app.current_wid(),'two','personal','local-owner','active','two');"
            ),
        )
        .await;
        let save = async |team: bool, patch: V| {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.team_configure(&facts(), team, &patch).await.unwrap();
            tx.commit().await.unwrap();
        };
        tokio::join!(
            save(true, json!({"maxWorkers":7})),
            save(true, json!({"dispatchMode":"off"}))
        );
        tokio::join!(
            save(false, json!({"botId":"one","config":{"engine":"pi"}})),
            save(false, json!({"botId":"two","config":{"engine":"codex"}}))
        );
        let mut read = store.read(&ctx).await.unwrap();
        let config = read.team_settings().await.unwrap();
        assert_eq!(config["dispatchMode"], "off");
        assert_eq!(config["maxWorkers"], 7);
        let defaults = read.dispatch_defaults().await.unwrap();
        assert_eq!(defaults["bots"]["one"]["primary"]["engine"], "pi");
        assert_eq!(defaults["bots"]["two"]["primary"]["engine"], "codex");
    })
    .await
}
