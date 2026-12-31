use super::*;
use crate::{
    Store,
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};

const KEY: &str = "dev:codex:thread";
const SEED: &str = "
INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
  VALUES(app.current_wid(),'dev:codex:lead','dev','codex','lead','','/src','running',50,1,50),
        (app.current_wid(),'dev:codex:thread','dev','codex','thread','','/src','idle',40,1,40);
INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at,finished_at)
  VALUES(app.current_wid(),'old','dev:codex:lead','dev','old','/src','{}','finished',1,45,45),
        (app.current_wid(),'new','dev:codex:lead','dev','new','/src','{}','active',50,50,NULL);
INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,role,permissions,status,created_at,updated_at,
  pool_worker_id,source_worker_id,reuse_mode,binding_id)
  VALUES(app.current_wid(),'a','old','codex-1','codex','dev','dev:codex:thread','/src','dev','full','active',10,40,'W01',NULL,'fresh',NULL),
        (app.current_wid(),'other','new','codex-2','codex','dev',NULL,'/src','dev','full','stopped',50,50,NULL,NULL,'fresh',NULL),
        (app.current_wid(),'b','new','codex-1','codex','dev',NULL,'/src','dev','full','starting',50,50,'W01','a','resume','current');
INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,title,spec,launch_json,status,result,created_at,updated_at)
  VALUES(app.current_wid(),'t1','old','a','old','spec','{}','succeeded','report',10,40),
        (app.current_wid(),'t2','new','b','new','spec','{}','running',NULL,50,50);
INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,start_op_id,status,created_at,updated_at,settled_at)
  VALUES(app.current_wid(),'d1','t1','a','s1','reported',10,40,40),
        (app.current_wid(),'d2','t2','b','s2','starting',50,50,NULL);
INSERT INTO app.cli_team_worker_pool(wid,id,lead_key,source_worker_id,session_key,checkpoint_at,privacy_epoch,state,
  reserved_worker_id,updated_at,expires_at)
  VALUES(app.current_wid(),'W01','dev:codex:lead','a','dev:codex:thread',40,0,'reserved','b',50,9007199254740991);";

#[tokio::test]
async fn resume_rechecks_reservation_source_and_checkpoint() {
    async fn scenario(db: Database) -> Result<()> {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await?;
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await?;
        let op = json!({"deviceId":"dev","workerId":"b","runId":"new","args":{
            "engine":"codex","permissions":"full","cwd":"/src","team":{
                "runId":"new","role":"dev","workerName":"codex-1","leadRef":"codex:lead",
                "resume":{"ref":"codex:thread","sourceRunId":"old","bindingId":"current","checkpointAt":40}
            }
        }});
        let launch = json!({"deviceId":"dev","inTarget":"here","teamResumeV1":true,"role":"dev",
            "engine":"codex","permissions":"full","cwd":"/src","reuse":"W01"});
        let proof = team_resume(&op["args"])?.unwrap();
        tx.team_authorize_resume(&op, &launch, &proof).await?;
        for (field, value) in [
            ("ref", json!("codex:other")),
            ("sourceRunId", json!("other")),
            ("bindingId", json!("previous")),
            ("checkpointAt", json!(41)),
        ] {
            let mut stale = op.clone();
            stale["args"]["team"]["resume"][field] = value;
            let wrong = team_resume(&stale["args"])?.unwrap();
            assert_eq!(
                tx.team_authorize_resume(&stale, &launch, &wrong).await,
                Err(CoreError::Forbidden)
            );
        }
        for (change, undo) in [
            (
                "UPDATE app.cli_team_worker_pool SET reserved_worker_id='a'",
                "UPDATE app.cli_team_worker_pool SET reserved_worker_id='b'",
            ),
            (
                "UPDATE app.cli_team_worker_pool SET lead_key='dev:codex:other'",
                "UPDATE app.cli_team_worker_pool SET lead_key='dev:codex:lead'",
            ),
            (
                "UPDATE app.cli_team_worker_pool SET privacy_epoch=1",
                "UPDATE app.cli_team_worker_pool SET privacy_epoch=0",
            ),
            (
                "UPDATE app.cli_agent_sessions SET last_activity_at=41 WHERE native_id='thread'",
                "UPDATE app.cli_agent_sessions SET last_activity_at=40 WHERE native_id='thread'",
            ),
        ] {
            exec!(tx, change);
            assert_eq!(
                tx.team_authorize_resume(&op, &launch, &proof).await,
                Err(CoreError::Forbidden),
                "{change}"
            );
            exec!(tx, undo);
        }
        tx.team_authorize_resume(&op, &launch, &proof).await?;
        Ok(())
    }
    isolated(|db| async move { scenario(db).await.unwrap() }).await
}

#[tokio::test]
async fn turn_requires_the_current_launch_before_touching_the_watermark() {
    async fn scenario(db: Database) -> Result<()> {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await?;
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await?;
        let cipher = WorkspaceCipher::from_workspace_key(&[3; 32])?;
        let socket = Uuid::new_v4();
        let end = json!({"type":"cli.turn","turn":1,"endedAt":61,"reason":"end","teamBindingId":"current"});
        let stale = json!({"type":"cli.turn","turn":1,"endedAt":90,"reason":"error"});
        exec!(
            tx,
            "INSERT INTO app.cli_turn_wait(wid,session_key,socket,turn) VALUES(app.current_wid(),$1,$2,1)",
            KEY,
            socket
        );
        // Even an untagged turn from the original seat is stale while the key is reserved.
        assert!(!tx.cli_accept_end(KEY, &stale).await?);
        exec!(
            tx,
            "UPDATE app.cli_team_workers SET status='active',session_key=$1 WHERE id='b'",
            KEY
        );
        exec!(tx, "UPDATE app.cli_team_worker_pool SET state='bound'");
        exec!(
            tx,
            "UPDATE app.cli_team_dispatches SET status='running' WHERE id='d2'"
        );
        let meta = json!({"teamBindingHash":core_domain::legacy_digest::hash("current")});
        exec!(tx,"INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
            VALUES(app.current_wid(),'launch','dev',$1,'start',$2,'sent','team',51)",KEY,meta.to_string());
        exec!(
            tx,
            "INSERT INTO app.cli_op_receipts(wid,source_key,fingerprint,op_id,socket,deadline)
            VALUES(app.current_wid(),'team:start:s2','fp','launch',$1,500)",
            socket
        );
        tx.cli_bind_team_effect(
            &json!({"op":"start","id":"s2","deviceId":"dev"}),
            Some("launch"),
            None,
            false,
        )
        .await?;
        assert!(!tx.cli_accept_end(KEY, &end).await?);
        assert!(
            tx.cli_reply(
                "dev",
                &json!({"opId":"launch","ok":true,
            "result":{"ref":"codex:thread","teamBindingId":"current"}}),
                &cipher
            )
            .await?
        );
        assert!(!tx.cli_accept_end(KEY, &stale).await?);
        for bad in [V::Null, json!(""), json!("previous")] {
            let mut event = stale.clone();
            event["teamBindingId"] = bad;
            assert!(!tx.cli_accept_end(KEY, &event).await?);
        }
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(EXISTS(SELECT FROM app.cli_turn_wait)
            AND NOT EXISTS(SELECT FROM app.cli_turn_end))"
            ),
            true
        );
        assert!(tx.cli_accept_end(KEY, &end).await?);
        assert!(!tx.cli_accept_end(KEY, &end).await?);
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(ended_at) FROM app.cli_turn_end WHERE session_key=$1",
                KEY
            ),
            61
        );
        assert_eq!(
            one!(tx, "SELECT to_jsonb(count(*)) FROM app.cli_turn_wait"),
            0
        );
        exec!(tx,"INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
            VALUES(app.current_wid(),'other','dev',$1,'continue','{}','succeeded','user',70)",KEY);
        let mut late = end;
        late["endedAt"] = json!(71);
        assert!(!tx.cli_accept_end(KEY, &late).await?);
        Ok(())
    }
    isolated(|db| async move { scenario(db).await.unwrap() }).await
}

#[tokio::test]
async fn finished_seat_cannot_nudge_revive_or_stop_its_successor() {
    async fn scenario(db: Database) -> Result<()> {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await?;
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await?;
        let cipher = WorkspaceCipher::from_workspace_key(&[3; 32])?;
        let old = json!({"op":"stop","sessionKey":KEY,"id":"stop:a","workerId":"a",
            "runId":"old","retireAt":45,"retireSession":[1,null]});
        exec!(
            tx,
            "UPDATE app.cli_team_workers SET status='failed' WHERE id='a'"
        );
        assert_eq!(
            tx.team_authorize_stop(&old).await,
            Err(CoreError::Forbidden)
        );
        let stale = tx.team_member("a").await?;
        assert!(!tx.team_revive(&stale, 51, false).await?);
        exec!(
            tx,
            "UPDATE app.cli_team_workers SET status='active',session_key=$1 WHERE id IN ('a','b')",
            KEY
        );
        exec!(tx, "UPDATE app.cli_team_worker_pool SET state='bound'");
        exec!(
            tx,
            "UPDATE app.cli_team_dispatches SET status='running' WHERE id='d2'"
        );
        assert!(!tx.team_seat_owns_key("old", "a", KEY).await?);
        assert!(tx.team_seat_owns_key("new", "b", KEY).await?);
        let task = tx.team_task("a").await?;
        tx.team_follow_up(&cipher, &task, "a", "late", 52).await?;
        assert_eq!(tx.team_task("a").await?["assignment_id"], "d1");
        // Even a parked worker cannot share its key with another seat in
        // the same run. Finished history in a different run is fine.
        exec!(
            tx,
            "UPDATE app.cli_team_workers SET parked=true,session_key=$1 WHERE id='other'",
            KEY
        );
        assert!(!tx.team_seat_owns_key("new", "b", KEY).await?);
        exec!(
            tx,
            "UPDATE app.cli_team_workers SET session_key=NULL WHERE id='other'"
        );
        assert!(tx.team_seat_owns_key("new", "b", KEY).await?);
        for (end, binding, valid) in [
            (40, Some("current"), false),
            (41, None, false),
            (42, Some("previous"), false),
            (43, Some("current"), true),
        ] {
            let mut event = json!({"turn":end,"endedAt":end,"reason":"end"});
            if let Some(id) = binding {
                event["teamBindingId"] = id.into();
            }
            exec!(tx,"INSERT INTO app.cli_turn_end(wid,session_key,turn,ended_at)
                VALUES(app.current_wid(),$1,$2,$2) ON CONFLICT(wid,session_key) DO UPDATE SET turn=$2,ended_at=$2", KEY,i64::from(end));
            tx.team_turn(&cipher, KEY, &event).await?;
            assert_eq!(
                one!(
                    tx,
                    "SELECT to_jsonb(nudge_due IS NOT NULL) FROM app.cli_team_dispatches WHERE id='d2'"
                ),
                valid
            );
        }
        exec!(
            tx,
            "UPDATE app.cli_team_workers SET status='stopped' WHERE id='b'"
        );
        exec!(tx, "UPDATE app.cli_team_worker_pool SET state='disabled'");
        // The still-active historical row must not block a legitimate stop.
        tx.team_authorize_stop(
            &json!({"op":"stop","sessionKey":KEY,"id":"stop:b","workerId":"b","runId":"new"}),
        )
        .await?;
        // Busy retries can outlive the run, but only the last owner may retire.
        exec!(
            tx,
            "UPDATE app.cli_team_runs SET status='finished',finished_at=72 WHERE id='new'"
        );
        let retry = json!({"op":"stop","sessionKey":KEY,"id":"stop-retry:1:b","workerId":"b",
            "runId":"new","stopRetry":1,"retireAt":72,"retireSession":[1,null]});
        tx.team_authorize_stop(&retry).await?;
        exec!(
            tx,
            "UPDATE app.cli_team_workers SET status='stopped' WHERE id='a'"
        );
        assert_eq!(
            tx.team_authorize_stop(&old).await,
            Err(CoreError::Forbidden)
        );
        Ok(())
    }
    isolated(|db| async move { scenario(db).await.unwrap() }).await
}
