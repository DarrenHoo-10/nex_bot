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
        assert!(tx.cli_accept_end(KEY, &event).await.unwrap());
        tx.team_turn(&c, KEY, &event).await.unwrap();
        drop(tx);
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(tx.cli_accept_end(KEY, &event).await.unwrap());
        tx.team_turn(&c, KEY, &event).await.unwrap();
        assert!(!tx.cli_accept_end(KEY, &event).await.unwrap());
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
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
        // A release is scoped to the exact retired worker, not every future
        // process or user operation that might reuse this native key.
        exec!(
            tx,
            "UPDATE app.cli_team_workers SET status='stopped' WHERE id='w'"
        );
        let stop = json!({"op":"stop","id":"stop-retry:1:w","workerId":"w","runId":"r","sessionKey":KEY,
           "stopRetry":1,"retireSession":[1,"account"],"retireAt":10,"withdrawTeamOutbox":true});
        let request = action::request(&stop);
        tx.team_authorize(&stop, &request, &live).await?;
        for (field, bad) in [
            ("id", json!("stop-retry:2:w")),
            ("retireSession", json!([2, "account"])),
            ("retireSession", json!([1, "other"])),
        ] {
            let mut wrong = stop.clone();
            wrong[field] = bad;
            assert_eq!(
                tx.team_authorize(&wrong, &action::request(&wrong), &live)
                    .await,
                Err(CoreError::Forbidden)
            );
        }
        let mut external = live.clone();
        external["sessions"][KEY]["managed"] = false.into();
        assert_eq!(
            tx.team_authorize(&stop, &request, &external).await,
            Err(CoreError::Forbidden)
        );
        exec!(tx,"INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
           VALUES(app.current_wid(),'user-continue','dev',$1,'continue','{}','succeeded','user',12)",KEY);
        assert_eq!(
            tx.team_authorize(&stop, &request, &live).await,
            Err(CoreError::Forbidden)
        );
        tx.commit().await.unwrap();
        Ok(())
    }
    isolated(|db| async move { scenario(db).await.unwrap() }).await
}

#[tokio::test]
async fn direct_child_deletion_blocks_new_assignments_and_retires_both_kinds_once() {
    isolated(|db|async move{
        let ctx=test_context(db.wid,Principal::User("local-owner".into())).await;
        let store=db.store().await;
        let f=ctx.claim(&store,&call()).await.unwrap();
        let cipher=WorkspaceCipher::from_workspace_key(&[2;32]).unwrap();
        db.seed(&store,&ctx,&f,&format!("{SEED}
            INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
            INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');
            INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,send_uncertain,sent_at,created_at,updated_at)
              VALUES(app.current_wid(),'bot','b','{KEY}','test','running',true,2,2,2);
            INSERT INTO app.cli_team_approvals(wid,session_key,request_id,worker_id,run_id,state,updated_at)
              VALUES(app.current_wid(),'{KEY}','card','w','r','held',1);
            INSERT INTO app.bot_cli_approvals(wid,session_key,request_id,bot_id,dispatch_id,tool,allow_always,due_at,updated_at,state)
              VALUES(app.current_wid(),'{KEY}','bot-card','b','bot','Write',false,3000,1,'deciding');")).await;
        let mut tx=store.write(&ctx,&f).await.unwrap();
        let keys=[KEY.to_string()];
        assert_eq!(tx.team_workers(&keys,true).await,Err(CoreError::Busy));
        sqlx::query("UPDATE app.bot_cli_dispatches SET send_uncertain=false").execute(tx.connection()).await.unwrap();
        for state in ["starting","unknown"] {
            sqlx::query("UPDATE app.cli_team_dispatches SET status=$1").bind(state).execute(tx.connection()).await.unwrap();
            assert_eq!(tx.team_workers(&keys,true).await,Err(CoreError::Busy));
        }
        sqlx::query("UPDATE app.cli_team_dispatches SET status='running'").execute(tx.connection()).await.unwrap();
        assert!(tx.team_workers(&keys,true).await.unwrap().is_empty());
        let plan=tx.cli_lifecycle_plan(KEY,None,&[],true).await.unwrap();
        tx.cli_own_boards("guard",&plan,Uuid::new_v4(),&["op".into()]).await.unwrap();
        let task=tx.team_task("w").await.unwrap();
        assert_eq!(tx.team_follow_up(&cipher,&task,"w","later",10).await,Err(CoreError::Busy));
        assert_eq!(tx.team_can_use_key(KEY).await,Err(CoreError::Busy));
        tx.cli_release_boards("guard").await.unwrap();
        let result=tx.cli_finish_lifecycle(&plan,"sessions/delete").await.unwrap();
        for _ in 0..2{tx.team_lifecycle(&cipher,"sessions/delete",&result).await.unwrap()}
        assert_eq!(tx.team_member("w").await.unwrap()["status"],"stopped");
        assert_eq!(tx.team_run(LEAD).await.unwrap()["status"],"active");
        assert_eq!(tx.team_task("w").await.unwrap()["status"],"cancelled");
        let result:bool=sqlx::query_scalar("SELECT (SELECT count(*)=1 FROM app.cli_team_mail WHERE recipient='lead' AND type='notice')
            AND EXISTS(SELECT FROM app.bot_cli_dispatches WHERE id='bot' AND status='cancelled')
            AND NOT EXISTS(SELECT FROM app.bot_cli_approvals WHERE state<>'closed')
            AND NOT EXISTS(SELECT FROM app.cli_team_approvals WHERE state<>'closed')").fetch_one(tx.connection()).await.unwrap();
        assert!(result);
        tx.commit().await.unwrap();
    }).await;
}

#[tokio::test]
async fn delayed_turn_uses_server_arrival_and_never_nudges_an_invisible_session() {
    isolated(|db|async move{
        let ctx=test_context(db.wid,Principal::Job("cli.team".into())).await;
        let store=db.store().await;
        let f=ctx.claim(&store,&call()).await.unwrap();
        let cipher=WorkspaceCipher::from_workspace_key(&[2;32]).unwrap();
        db.seed(&store,&ctx,&f,&format!("{SEED}
           UPDATE app.cli_team_dispatches SET created_at=1000000;
           INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,cwd,permissions,status,created_at,updated_at)
              VALUES(app.current_wid(),'review','r','second','pi','dev','','full','active',1,1);
           INSERT INTO app.cli_team_reviews(wid,run_id,implementer,reviewer,phase,max_rounds,updated_at)
              VALUES(app.current_wid(),'r','w','review','implementing',2,1);")).await;
        let mut tx=store.write(&ctx,&f).await.unwrap();
        for (i,sql) in ["UPDATE app.cli_agent_workbench SET archived=1",
          "UPDATE app.cli_agent_sessions SET hidden=1","UPDATE app.cli_agent_sessions SET state='stopped'",
          "UPDATE app.cli_agent_sessions SET state='idle'"].iter().enumerate(){
            sqlx::query("UPDATE app.cli_agent_workbench SET archived=0").execute(tx.connection()).await.unwrap();
            sqlx::query("UPDATE app.cli_agent_sessions SET hidden=0").execute(tx.connection()).await.unwrap();
            sqlx::query(sql).execute(tx.connection()).await.unwrap();
            let event=json!({"turn":i+1,"endedAt":i+1,"reason":"end"});
            assert!(tx.cli_accept_end(KEY,&event).await.unwrap());
            tx.team_turn(&cipher,KEY,&event).await.unwrap();
            let pending:bool=sqlx::query_scalar("SELECT nudge_due IS NOT NULL FROM app.cli_team_dispatches").fetch_one(tx.connection()).await.unwrap();
            assert_eq!(pending,i==3);
        }
        let w=tx.team_member("w").await.unwrap();
        let now=tx.team_time().await.unwrap()+20000;
        let mut live=json!({"state":"idle","online":true,"synced":true,"turn":4,"archived":true});
        assert!(!tx.team_resume_turn(&cipher,&w,&live,now).await.unwrap());
        live["archived"]=json!(false);
        live["hidden"]=json!(true);
        assert!(!tx.team_resume_turn(&cipher,&w,&live,now).await.unwrap());
        live["hidden"]=json!(false);
        assert!(tx.team_resume_turn(&cipher,&w,&live,now).await.unwrap());
        let payload:String=sqlx::query_scalar("SELECT payload FROM app.cli_team_effects WHERE operation='send'").fetch_one(tx.connection()).await.unwrap();
        let op:V=cipher.decrypt_json(&payload).unwrap();
        assert!(s(&op,"body").contains("--assignment a"));
    }).await;
}
