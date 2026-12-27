use super::*;

const KEY: &str = "dev:pi:w";
const LEAD: &str = "dev:pi:lead";
pub(super) const SEED:&str="
INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at,account_id)
 VALUES(app.current_wid(),'dev:pi:w','dev','pi','w','','/src','idle',1,1,1,'account');
INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,kind,parent_id,created_at,updated_at)
 VALUES(app.current_wid(),'root','dev:pi:lead','dev','pi','main',NULL,1,1),
 (app.current_wid(),'child','dev:pi:w','dev','pi','worker','root',1,1);
INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
 VALUES(app.current_wid(),'r','dev:pi:lead','dev','task','/src','{}','active',1,1);
INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at)
 VALUES(app.current_wid(),'w','r','worker','pi','dev','dev:pi:w','/src','full','active',1,1);
INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,title,spec,status,created_at,updated_at)
 VALUES(app.current_wid(),'t','r','w','task','test','running',1,1);
INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,status,created_at,updated_at)
 VALUES(app.current_wid(),'a','t','w','running',1,1);";

#[tokio::test]
async fn turn_dedup_rollback_disconnect_reconnect_and_replaced_dispatch() {
    async fn scenario(db: Database) -> Result<()> {
        let ctx = test_context(db.wid, Principal::User("local-owner".into())).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.unwrap();
        let c = WorkspaceCipher::from_workspace_key(&[3; 32]).unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let event = json!({"type":"cli.turn","turn":2,"endedAt":9,"reason":"error","error":"429"});
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        assert!(tx.cli_accept_end(KEY, &event).await.unwrap());
        tx.team_turn(&c, KEY, &event).await.unwrap();
        drop(tx);
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        assert!(tx.cli_accept_end(KEY, &event).await.unwrap());
        tx.team_turn(&c, KEY, &event).await.unwrap();
        assert!(!tx.cli_accept_end(KEY, &event).await.unwrap());
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let w = tx.team_member("w").await.unwrap();
        let now = tx.team_time().await.unwrap();
        let mut live = json!({"state":"idle","turn":2,"online":false,"synced":true});
        assert!(
            !tx.team_resume_turn(&c, &w, &live, now + 20_000)
                .await
                .unwrap()
        );
        live["online"] = true.into();
        assert!(!tx.team_resume_turn(&c, &w, &live, now).await.unwrap());
        live["turn"] = 3.into();
        assert!(
            !tx.team_resume_turn(&c, &w, &live, now + 20_000)
                .await
                .unwrap()
        );
        live["turn"] = 2.into();
        assert!(
            tx.team_resume_turn(&c, &w, &live, now + 20_000)
                .await
                .unwrap()
        );
        assert!(
            !tx.team_resume_turn(&c, &w, &live, now + 20_000)
                .await
                .unwrap()
        );
        let event = json!({"type":"cli.turn","turn":3,"endedAt":10});
        assert!(tx.cli_accept_end(KEY, &event).await.unwrap());
        tx.team_turn(&c, KEY, &event).await.unwrap();
        live["turn"] = 3.into();
        assert!(
            tx.team_resume_turn(&c, &w, &live, now + 30_000)
                .await
                .unwrap()
        );
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(count(*)) FROM app.cli_team_mail WHERE wid=app.current_wid() AND type='escalation'"
            ),
            1
        );
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(count(*)) FROM app.cli_team_mail WHERE wid=app.current_wid() AND type='notice'"
            ),
            1
        );
        let event = json!({"type":"cli.turn","turn":4,"endedAt":11});
        assert!(tx.cli_accept_end(KEY, &event).await.unwrap());
        tx.team_turn(&c, KEY, &event).await.unwrap();
        exec!(tx,"INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,status,created_at,updated_at)
       VALUES(app.current_wid(),'replacement','t','w','running',12,12)");
        live["turn"] = 4.into();
        assert!(
            !tx.team_resume_turn(&c, &w, &live, now + 40_000)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
        Ok(())
    }
    isolated(|db| async move { scenario(db).await.unwrap() }).await
}

#[tokio::test]
async fn deletion_fences_assignment_rechecks_ownership_and_settles_once() {
    async fn scenario(db: Database) -> Result<()> {
        let ctx = test_context(db.wid, Principal::User("local-owner".into())).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.unwrap();
        let c = WorkspaceCipher::from_workspace_key(&[3; 32]).unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let leads = [LEAD.to_string()];
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        exec!(
            tx,
            "UPDATE app.cli_team_dispatches SET status='unknown' WHERE wid=app.current_wid()"
        );
        assert_eq!(tx.team_workers(&leads, true).await, Err(CoreError::Busy));
        assert_eq!(tx.team_workers(&leads, false).await.unwrap(), [KEY]);
        exec!(
            tx,
            "UPDATE app.cli_team_dispatches SET status='running' WHERE wid=app.current_wid()"
        );
        let workers = tx.team_workers(&leads, true).await.unwrap();
        let plan = tx
            .cli_lifecycle_plan(LEAD, Some(1), &workers, true)
            .await
            .unwrap();
        tx.cli_own_boards("guard", &plan, Uuid::new_v4(), &["op".into()])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        assert_eq!(tx.team_can_assign("r").await, Err(CoreError::Busy));
        let task = tx.team_task("w").await?;
        assert_eq!(
            tx.team_follow_up(&c, &task, "w", "new", 4).await,
            Err(CoreError::Busy)
        );
        exec!(tx,"INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
      VALUES(app.current_wid(),'swapped','dev:pi:w','dev','task','/src','{}','active',2,2)");
        assert_eq!(
            tx.team_workers(&leads, true).await,
            Err(CoreError::Conflict)
        );
        drop(tx);
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        assert_eq!(tx.team_workers(&leads, true).await.unwrap(), workers);
        tx.cli_release_boards("guard").await.unwrap();
        let result = tx
            .cli_finish_lifecycle(&plan, "sessions/delete")
            .await
            .unwrap();
        tx.team_lifecycle(&c, "sessions/delete", &result)
            .await
            .unwrap();
        drop(tx);
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        assert_eq!(tx.team_run(LEAD).await.unwrap()["status"], "active");
        assert_eq!(tx.team_can_assign("r").await, Err(CoreError::Busy));
        tx.cli_release_boards("guard").await.unwrap();
        let result = tx
            .cli_finish_lifecycle(&plan, "sessions/delete")
            .await
            .unwrap();
        for _ in 0..2 {
            tx.team_lifecycle(&c, "sessions/delete", &result)
                .await
                .unwrap();
        }
        assert!(tx.team_run(LEAD).await.unwrap().is_null());
        assert_eq!(tx.team_member("w").await.unwrap()["status"], "stopped");
        assert_eq!(tx.team_task("w").await.unwrap()["status"], "cancelled");
        tx.commit().await.unwrap();
        Ok(())
    }
    isolated(|db| async move { scenario(db).await.unwrap() }).await
}

#[tokio::test]
async fn authorization_pins_decrypted_mail_target_account_and_live_generation() {
    async fn scenario(db: Database) -> Result<()> {
        let ctx = test_context(db.wid, Principal::User("local-owner".into())).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.unwrap();
        let c = WorkspaceCipher::from_workspace_key(&[3; 32]).unwrap();
        let socket = Uuid::new_v4();
        db.seed(&store,&ctx,&f,&format!("{SEED}
       INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
        VALUES(app.current_wid(),'dev','personal','local-owner','test','linux','1','bound','[]',1,1,'{socket}');
       INSERT INTO app.cli_links(wid,device_id,socket) VALUES(app.current_wid(),'dev','{socket}');
       INSERT INTO app.cli_turn_end(wid,session_key,turn,ended_at) VALUES(app.current_wid(),'dev:pi:w',2,9);")).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let mid=tx.team_mail(&c,"r",json!({"recipient":"worker:w","sender":"lead","type":"notice","body":"test","subject":"demo"}),10).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let work = tx.team_claim(&c, false, false).await.unwrap().unwrap();
        let mut a = action::request(&work.operation);
        let live = json!({"devices":[{"id":"dev","generation":socket,"online":true,"syncing":false}],
        "sessions":{(KEY):{"key":KEY,"deviceId":"dev","nativeId":"w","engine":"pi","sendVia":"rpc","liveIn":"background",
           "managed":true,"sessionGeneration":Uuid::new_v4(),"generation":socket,"accountId":"account","turn":2,
           "state":"idle","online":true,"synced":true}}});
        a["body"]["text"] = action::delivery(&work.operation, &live["sessions"][KEY]).into();
        let op = tx.cli_team_intent(&a, &c).await.unwrap();
        tx.team_authorize(&op, &a, &live).await.unwrap();
        for (field, value) in [
            ("online", json!(false)),
            ("synced", json!(false)),
            ("generation", json!(Uuid::new_v4())),
            ("accountId", json!("other")),
            ("sessionGeneration", V::Null),
            ("turn", json!(1)),
            ("state", json!("stopped")),
        ] {
            let mut replaced = live.clone();
            replaced["sessions"][KEY][field] = value;
            assert!(
                tx.team_authorize(&op, &a, &replaced).await.is_err(),
                "{field}"
            );
        }
        let mut stale = op.clone();
        stale["assignmentId"] = json!("stale");
        assert_eq!(
            tx.team_authorize(&stale, &a, &live).await,
            Err(CoreError::Forbidden)
        );
        // Reach each owner check with an otherwise valid session. A missing
        // proof must be a policy rejection, not an SQL or transport error.
        for denied in [
            json!({"op":"stop","id":"stop:w","workerId":"w","runId":"r","sessionKey":KEY}),
            json!({"op":"bot-send","id":"bot:x","actor":"bot:other","toolCallId":"x","dispatchId":"d","sessionKey":KEY,"sentAt":9,"text":"x"}),
            json!({"op":"withdraw","id":"withdraw:old","sessionKey":KEY,"outboxId":"old","requestId":"x"}),
            json!({"op":"approve","id":"approve:w:req","sessionKey":KEY,"requestId":"req","tool":"read","decision":"allow","runId":"r","workerId":"w"}),
            json!({"op":"start","id":"start:x","workerId":"w","runId":"r","deviceId":"dev","args":{"engine":"pi"}}),
        ] {
            assert_eq!(
                tx.team_authorize(&denied, &action::request(&denied), &live)
                    .await,
                Err(CoreError::Forbidden),
                "{}",
                denied["op"]
            );
        }
        let mut forged = a.clone();
        forged["body"]["text"] = "changed".into();
        assert!(tx.team_authorize(&op, &forged, &live).await.is_err());
        let mut replaced = live.clone();
        let next = Uuid::new_v4();
        replaced["sessions"][KEY]["generation"] = json!(next);
        replaced["devices"][0]["generation"] = json!(next);
        assert!(tx.team_authorize(&op, &a, &replaced).await.is_err());
        exec!(
            tx,
            "UPDATE app.cli_team_mail SET status='read' WHERE wid=app.current_wid() AND id=$1",
            &mid
        );
        assert!(tx.team_authorize(&op, &a, &live).await.is_err());
        tx.commit().await.unwrap();
        Ok(())
    }
    isolated(|db| async move { scenario(db).await.unwrap() }).await
}
