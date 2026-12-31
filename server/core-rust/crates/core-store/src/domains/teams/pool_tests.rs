use super::*;
use crate::{
    Store,
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};

const LEAD: &str = "dev:codex:lead";
const SEED: &str = "
INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
  VALUES(app.current_wid(),'dev:codex:lead','dev','codex','lead','','/private/src','running',50,1,50),
        (app.current_wid(),'dev:codex:thread','dev','codex','thread','','/private/src','idle',35,1,40);
INSERT INTO app.cli_agent_workbench(wid,id,session_key,kind,created_at,updated_at)
  VALUES(app.current_wid(),'b','dev:codex:lead','main',1,1);
INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
  VALUES(app.current_wid(),'r','dev:codex:lead','dev','work','/private/src','{}','active',1,40);
INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,role,permissions,status,area,created_at,updated_at)
  VALUES(app.current_wid(),'w','r','codex-1','codex','dev','dev:codex:thread','/private/src','实现','full','active','api/auth',10,40);
INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,title,spec,launch_json,status,created_at,updated_at)
  VALUES(app.current_wid(),'t','r','w','private title','spec','{}','succeeded',10,40);
INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,start_op_id,status,created_at,updated_at,settled_at)
  VALUES(app.current_wid(),'a','t','w','start-1','reported',10,40,40);";

fn command<'a>(
    frame: &'a TeamCall,
    facts: &'a Snapshot,
    cipher: &'a WorkspaceCipher,
) -> Command<'a> {
    Command {
        call: frame,
        key: LEAD.into(),
        device: "dev".into(),
        request: "call".into(),
        retry: None,
        worker: V::Null,
        run: json!({"id":"r","status":"active"}),
        now: 50,
        cipher,
        facts,
    }
}

async fn report(tx: &mut PgWrite, cipher: &WorkspaceCipher) -> Result<()> {
    exec!(
        tx,
        "UPDATE app.cli_team_tasks SET result=$1 WHERE id='t'",
        cipher.encrypt_json(&json!({"outcome":"succeeded","body":"private text"}))?
    );
    Ok(())
}

#[test]
fn previews_reject_private_titles_before_clipping() {
    let mut masks = Masks::default();
    masks.include_injected("syntheticVaultValue");
    let mut row =
        json!({"state":"available","run_status":"finished","task_title":"群聊   路由 #42"});
    assert_eq!(item(&row, Some(&masks))["title"], "群聊 路由 #42");
    assert!(item(&row, None).get("title").is_none());
    for title in [
        "private title",
        "敏感私密记录",
        "路径 C:\\work",
        "src/api",
        "密码",
        "syntheticVaultValue",
    ] {
        row["task_title"] = format!("{} {title}", "群".repeat(50)).into();
        assert!(item(&row, Some(&masks)).get("title").is_none());
    }
}

#[tokio::test]
async fn park_preserves_delivery_but_revokes_the_seat() {
    async fn scenario(db: Database) -> Result<()> {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await?;
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await?;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32])?;
        let facts = Snapshot::default();
        let mut frame: TeamCall =
            serde_json::from_value(json!({"type":"cli.team.call","callId":"c",
          "command":"park","args":{"worker":"codex-1"}}))
            .unwrap();
        let mut park = command(&frame, &facts, &cipher);
        park.run = tx.team_run(LEAD).await?;
        report(&mut tx, &cipher).await?;
        for (change,undo) in [
            ("UPDATE app.cli_agent_workbench SET archived=1","UPDATE app.cli_agent_workbench SET archived=0"),
            ("UPDATE app.cli_agent_workbench SET deleted_at=50","UPDATE app.cli_agent_workbench SET deleted_at=NULL"),
            ("UPDATE app.cli_agent_sessions SET hidden=1","UPDATE app.cli_agent_sessions SET hidden=0"),
            ("UPDATE app.cli_team_dispatches SET status='unknown'","UPDATE app.cli_team_dispatches SET status='reported'"),
            ("UPDATE app.cli_team_tasks SET status='failed'","UPDATE app.cli_team_tasks SET status='succeeded'"),
            ("INSERT INTO app.group_cli_sessions VALUES(app.current_wid(),'dev:codex:lead','g')","DELETE FROM app.group_cli_sessions"),
            ("INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at)
              VALUES(app.current_wid(),'d','bot','dev:codex:thread','task','accepted',10,10,40)","DELETE FROM app.bot_cli_dispatches"),
            ("INSERT INTO app.cli_team_mail(wid,id,run_id,seq,sender,recipient,type,subject,body,status,created_at)
              VALUES(app.current_wid(),'m','r',1,'lead','worker:w','message','more','text','queued',41)","DELETE FROM app.cli_team_mail"),
            ("INSERT INTO app.cli_team_approvals(wid,session_key,request_id,worker_id,run_id,state,updated_at)
              VALUES(app.current_wid(),'dev:codex:thread','req','w','r','held',40)","DELETE FROM app.cli_team_approvals"),
            ("INSERT INTO app.cli_team_reviews(wid,run_id,implementer,reviewer,phase,max_rounds,updated_at)
              VALUES(app.current_wid(),'r','w','w','reviewing',3,40)","DELETE FROM app.cli_team_reviews"),
        ] {
            exec!(tx,change);
            assert_eq!(tx.team_park(&park).await?["ok"],false,"{change}");
            assert_eq!(tx.team_worker("r","codex-1").await?["status"],"active");
            exec!(tx,undo);
        }
        let res = tx.team_park(&park).await?;
        assert_eq!(res["ok"], true);
        let id = s(&res["data"], "poolWorkerId");
        assert_eq!(id.len(), 11);
        assert!(ranking::valid_selector(id));
        let worker = tx.team_worker("r", "codex-1").await?;
        assert_eq!(worker["parked"], true);
        assert_eq!(worker["status"], "stopped");
        assert!(!tx.team_binding_allows(&frame, "dev:codex:thread").await?);
        assert_eq!(tx.team_park(&park).await?["ok"], false);
        assert_eq!(tx.team_dependency(&worker).await?, "accepted");
        assert_eq!(tx.team_task("w").await?["assignment_status"], "reported");
        assert_eq!(
            one!(tx, "SELECT to_jsonb(count(*)) FROM app.cli_team_effects"),
            0
        );

        frame.args = json!({"action":"list","area":"api/auth","role":"实现"});
        let mut list = command(&frame, &facts, &cipher);
        let result = tx.team_pool_list(&list).await?;
        assert_eq!(result["data"]["pool"][0]["poolWorkerId"], id);
        assert!(s(&result, "text").contains("等待本场收尾"));
        assert_eq!(result["data"]["pool"][0]["ready"], false);
        assert!(!result.to_string().contains("private"));
        assert!(!result.to_string().contains("dev:"));
        list.key = "dev:codex:other".into();
        assert_eq!(tx.team_pool_list(&list).await?["data"]["pool"], json!([]));
        tx.team_stop(&cipher, "r", "codex-1", "停止", true, 51)
            .await?;
        frame.args = json!({"text":"finished"});
        let mut done = command(&frame, &facts, &cipher);
        done.run = tx.team_run(LEAD).await?;
        assert_eq!(tx.team_done(&done).await?["ok"], true);
        assert_eq!(
            one!(tx, "SELECT to_jsonb(state) FROM app.cli_team_worker_pool"),
            "disabled"
        );
        assert_eq!(tx.team_pool_list(&done).await?["data"]["pool"], json!([]));
        Ok(())
    }
    isolated(|db| async move { scenario(db).await.unwrap() }).await;
}

#[tokio::test]
async fn limit_evicts_only_idle_workers_and_removed_bindings_finish_naturally() {
    async fn scenario(db: Database) -> Result<()> {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await?;
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await?;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32])?;
        let facts = Snapshot::default();
        report(&mut tx, &cipher).await?;
        exec!(tx,"INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at)
            SELECT app.current_wid(),'old'||n,'r','old'||n,'codex','dev','dev:codex:old'||n,'/private/src','full','stopped',1,n
            FROM generate_series(1,14) n");
        exec!(tx,"INSERT INTO app.cli_team_worker_pool(wid,id,lead_key,source_worker_id,session_key,checkpoint_at,
            privacy_epoch,state,reserved_worker_id,updated_at,expires_at)
            SELECT app.current_wid(),'W'||lpad(n::text,10,'0'),$1,'old'||n,
              CASE WHEN n=1 THEN 'dev:codex:thread' ELSE 'dev:codex:old'||n END,10,0,
              CASE WHEN n=1 THEN 'bound' ELSE 'available' END,CASE WHEN n=1 THEN 'w' END,n,100+n
            FROM generate_series(1,14) n", LEAD);
        exec!(
            tx,
            "UPDATE app.cli_team_workers SET pool_worker_id='W0000000001',reuse_mode='resume',
            source_worker_id='old1',binding_id='new' WHERE id='w'"
        );
        let mut frame: TeamCall =
            serde_json::from_value(json!({"type":"cli.team.call","callId":"c",
          "command":"pool","args":{"action":"remove","worker":"W0000000001"}}))
            .unwrap();
        assert_eq!(
            tx.team_pool(&command(&frame, &facts, &cipher)).await?["ok"],
            true
        );
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(count(*)) FROM app.cli_team_worker_pool WHERE state='available'"
            ),
            12
        );
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(state) FROM app.cli_team_worker_pool WHERE source_worker_id='old2'"
            ),
            "disabled"
        );
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(state) FROM app.cli_team_worker_pool WHERE source_worker_id='old1'"
            ),
            "bound"
        );
        assert_eq!(tx.team_worker("r", "codex-1").await?["status"], "active");
        frame.args = json!({"text":"finished"});
        let mut done = command(&frame, &facts, &cipher);
        done.run = tx.team_run(LEAD).await?;
        assert_eq!(tx.team_done(&done).await?["ok"], true);
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(state) FROM app.cli_team_worker_pool WHERE source_worker_id='old1'"
            ),
            "disabled"
        );
        assert_eq!(tx.team_task("w").await?["status"], "succeeded");
        Ok(())
    }
    isolated(|db| async move { scenario(db).await.unwrap() }).await;
}

#[tokio::test]
async fn refresh_only_the_bound_worker_and_preserve_uncertain_removals() {
    async fn scenario(db: Database) -> Result<()> {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await?;
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await?;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32])?;
        let facts = Snapshot::default();
        let mut frame: TeamCall =
            serde_json::from_value(json!({"type":"cli.team.call","callId":"c",
          "command":"done","args":{"text":"finished"}}))
            .unwrap();
        report(&mut tx, &cipher).await?;
        let mut done = command(&frame, &facts, &cipher);
        done.run = tx.team_run(LEAD).await?;
        assert_eq!(tx.team_done(&done).await?["ok"], true);
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(count(*)) FROM app.cli_team_effects WHERE operation='stop'"
            ),
            0
        );
        let list = tx.team_pool_list(&done).await?;
        let id = s(&list["data"]["pool"][0], "poolWorkerId");
        assert_eq!(list["data"]["pool"][0]["expiresAt"], 40 + KEEP_MS);
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(checkpoint_at) FROM app.cli_team_worker_pool"
            ),
            35
        );
        exec!(
            tx,
            "UPDATE app.cli_agent_sessions SET last_activity_at=70 WHERE native_id='thread'"
        );
        assert_eq!(tx.team_pool_list(&done).await?["data"]["pool"], json!([]));
        exec!(tx,"INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
            VALUES(app.current_wid(),'r2','dev:codex:lead','dev','new','/private/src','{}','active',60,80)");
        exec!(tx,"INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,role,permissions,status,
            pool_worker_id,source_worker_id,reuse_mode,binding_id,created_at,updated_at)
            SELECT wid,'w2','r2',name,engine,device_id,session_key,cwd,role,permissions,'active',
              pool_worker_id,id,'resume','new',60,80 FROM app.cli_team_workers WHERE id='w'");
        exec!(tx,"INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,title,spec,launch_json,status,result,created_at,updated_at)
            SELECT wid,'t2','r2','w2',title,spec,launch_json,status,result,60,80 FROM app.cli_team_tasks WHERE id='t'");
        exec!(tx,"INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,status,created_at,updated_at,settled_at)
            VALUES(app.current_wid(),'a2','t2','w2','reported',60,80,80)");
        exec!(
            tx,
            "UPDATE app.cli_team_worker_pool SET state='bound',reserved_worker_id='w2'"
        );
        exec!(
            tx,
            "UPDATE app.cli_agent_sessions SET state='running',updated_at=81 WHERE native_id='thread'"
        );
        done.run = tx.team_run(LEAD).await?;
        done.now = 90;
        assert_eq!(tx.team_done(&done).await?["ok"], true);
        assert_eq!(
            one!(
                tx,
                "SELECT jsonb_build_array(id,source_worker_id,state,pending_assignment_id)
            FROM app.cli_team_worker_pool"
            ),
            json!([id, "w2", "bound", "a2"])
        );
        // The end can be recorded before the session delta. The old
        // checkpoint must not be released while the native thread runs.
        exec!(
            tx,
            "INSERT INTO app.cli_turn_end(wid,session_key,turn,ended_at)
            VALUES(app.current_wid(),'dev:codex:thread',2,91)"
        );
        tx.team_pool_prepare(LEAD, &cipher, 91).await?;
        assert_eq!(
            one!(tx, "SELECT to_jsonb(state) FROM app.cli_team_worker_pool"),
            "bound"
        );
        exec!(
            tx,
            "UPDATE app.cli_agent_sessions SET state='idle',last_activity_at=91,updated_at=92 WHERE native_id='thread'"
        );
        tx.team_pool_prepare(LEAD, &cipher, 92).await?;
        assert_eq!(one!(tx,"SELECT jsonb_build_array(id,source_worker_id,checkpoint_at,state,reserved_worker_id)
            FROM app.cli_team_worker_pool"),json!([id,"w2",91,"available",null]));

        exec!(
            tx,
            "UPDATE app.cli_team_worker_pool SET state='reserved',reserved_worker_id='w'"
        );
        frame.args = json!({"action":"remove","worker":id});
        let mut remove = command(&frame, &facts, &cipher);
        remove.now = KEEP_MS + 100;
        remove.key = "dev:codex:other".into();
        assert_eq!(tx.team_pool(&remove).await?["ok"], false);
        remove.key = LEAD.into();
        assert_eq!(tx.team_pool(&remove).await?["ok"], true);
        assert_eq!(
            one!(
                tx,
                "SELECT jsonb_build_array(state,reserved_worker_id,removed)
            FROM app.cli_team_worker_pool"
            ),
            json!(["reserved", "w", true])
        );
        exec!(
            tx,
            "UPDATE app.cli_team_worker_pool SET state='available',reserved_worker_id=NULL"
        );
        assert_eq!(
            one!(tx, "SELECT to_jsonb(state) FROM app.cli_team_worker_pool"),
            "disabled"
        );
        assert_eq!(
            exec!(tx, "UPDATE app.cli_team_worker_pool SET state='available'"),
            0
        );
        Ok(())
    }
    isolated(|db| async move { scenario(db).await.unwrap() }).await;
}

#[tokio::test]
async fn codex_idle_before_final_turn_waits_for_exact_evidence() {
    async fn scenario(db: Database) -> Result<()> {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await?;
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await?;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32])?;
        let facts = Snapshot::default();
        let frame: TeamCall = serde_json::from_value(json!({"type":"cli.team.call","callId":"c",
          "command":"done","args":{"text":"finished"}}))
        .unwrap();
        report(&mut tx, &cipher).await?;
        let now = tx.team_time().await? - 1000;
        let key = "dev:codex:thread";
        exec!(tx, "UPDATE app.cli_team_workers SET reuse_mode='fresh'");
        exec!(tx, "UPDATE app.cli_team_tasks SET updated_at=$1", now - 200);
        exec!(
            tx,
            "UPDATE app.cli_team_dispatches SET settled_at=$1,updated_at=$1",
            now - 200
        );
        exec!(
            tx,
            "UPDATE app.cli_agent_sessions SET state='running',last_activity_at=$1,updated_at=$2
            WHERE key=$3",
            now - 300,
            now - 100,
            key
        );
        let mut c = command(&frame, &facts, &cipher);
        c.run = tx.team_run(LEAD).await?;
        c.now = now;
        assert_eq!(tx.team_done(&c).await?["ok"], true);
        let end = now + 50;
        exec!(
            tx,
            "UPDATE app.cli_agent_sessions SET state='idle',last_activity_at=$1,updated_at=$2
            WHERE key=$3",
            end,
            now + 60,
            key
        );
        c.now = now + 70;
        tx.team_pool_prepare(LEAD, &cipher, c.now).await?;
        assert_eq!(
            tx.team_pool_list(&c).await?["data"]["pool"][0]["pending"],
            true
        );
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(checkpoint_at) FROM app.cli_team_worker_pool"
            ),
            now - 300
        );
        assert!(
            tx.cli_confirm_pool_end(key, &json!({"turn":1,"reason":"end","endedAt":end}))
                .await?
        );
        assert!(!tx.team_seat_owns_key("r", "w", key).await?);

        // Evidence may be read after the window. A different end or even
        // an already resolved post-report input must not be inherited.
        c.now = now + CONFIRM_MS + 100;
        for op in ["send", "steer", "start", "continue", "answer"] {
            exec!(tx,"INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
              VALUES(app.current_wid(),'later','dev',$1,$2,'{}','succeeded','user',$3)",key,op,now+1);
            assert_eq!(
                tx.team_pool_list(&c).await?["data"]["pool"],
                json!([]),
                "{op}"
            );
            exec!(tx, "DELETE FROM app.cli_agent_ops WHERE id='later'");
        }
        exec!(tx,"INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,status,created_at,expires_at)
           VALUES(app.current_wid(),'q',$1,'permission','demo','{}','resolved',$2,$3)",key,now+2,now+20);
        assert_eq!(tx.team_pool_list(&c).await?["data"]["pool"], json!([]));
        exec!(tx, "DELETE FROM app.cli_agent_requests WHERE id='q'");
        exec!(
            tx,
            "UPDATE app.cli_agent_sessions SET last_activity_at=$1 WHERE key=$2",
            end + 1,
            key
        );
        assert_eq!(tx.team_pool_list(&c).await?["data"]["pool"], json!([]));
        exec!(
            tx,
            "UPDATE app.cli_agent_sessions SET last_activity_at=$1 WHERE key=$2",
            end,
            key
        );
        assert_eq!(
            tx.team_pool_list(&c).await?["data"]["pool"][0]["ready"],
            true
        );
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(checkpoint_at) FROM app.cli_team_worker_pool"
            ),
            now - 300
        );
        tx.team_pool_prepare(LEAD, &cipher, c.now).await?;
        assert_eq!(
            one!(
                tx,
                "SELECT jsonb_build_array(state,checkpoint_at,pending_assignment_id,expires_at)
            FROM app.cli_team_worker_pool"
            ),
            json!(["available", end, null, now - 200 + KEEP_MS])
        );
        assert!(!tx.team_seat_owns_key("r", "w", key).await?);
        Ok(())
    }
    isolated(|db| async move { scenario(db).await.unwrap() }).await;
}

#[tokio::test]
async fn delayed_idle_must_match_the_original_report_and_checkpoint() {
    async fn scenario(db: Database) -> Result<()> {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await?;
        db.seed(&store, &ctx, &fence, SEED).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32])?;
        let facts = Snapshot::default();
        let frame: TeamCall = serde_json::from_value(json!({"type":"cli.team.call","callId":"c",
          "command":"done","args":{"text":"finished"}}))
        .unwrap();
        for outcome in ["confirmed", "late", "removed", "changed"] {
            // Each scenario rolls back to the same pre-finish fixture.
            let mut tx = store.write(&ctx, &fence).await?;
            report(&mut tx, &cipher).await?;
            exec!(tx, "UPDATE app.cli_team_workers SET reuse_mode='fresh'");
            exec!(
                tx,
                "UPDATE app.cli_agent_sessions SET state='running' WHERE native_id='thread'"
            );
            let mut c = command(&frame, &facts, &cipher);
            c.run = tx.team_run(LEAD).await?;
            assert_eq!(tx.team_done(&c).await?["ok"], true);
            let waiting = tx.team_pool_list(&c).await?;
            let item = &waiting["data"]["pool"][0];
            assert_eq!(item["pending"], true);
            assert_eq!(item["state"], "bound");
            assert_eq!(item["ready"], false);
            assert_eq!(
                one!(
                    tx,
                    "SELECT to_jsonb(count(*)) FROM app.cli_team_pool_sources"
                ),
                0
            );
            if outcome == "removed" {
                let mut remove = frame.clone();
                remove.args = json!({"action":"remove","worker":item["poolWorkerId"]});
                assert_eq!(
                    tx.team_pool(&command(&remove, &facts, &cipher)).await?["ok"],
                    true
                );
            }
            let idle_at = if outcome == "late" {
                51 + CONFIRM_MS
            } else {
                51
            };
            exec!(
                tx,
                "UPDATE app.cli_agent_sessions SET state='idle',updated_at=$1 WHERE native_id='thread'",
                idle_at
            );
            // A later list may still use proof that arrived before the deadline.
            c.now = 100 + CONFIRM_MS;
            if outcome == "confirmed" {
                for (change, undo) in [
                    (
                        "UPDATE app.cli_agent_sessions SET hidden=1",
                        "UPDATE app.cli_agent_sessions SET hidden=0",
                    ),
                    (
                        "UPDATE app.cli_team_worker_pool SET privacy_epoch=1",
                        "UPDATE app.cli_team_worker_pool SET privacy_epoch=0",
                    ),
                    (
                        "UPDATE app.cli_team_dispatches SET id='other'",
                        "UPDATE app.cli_team_dispatches SET id='a'",
                    ),
                    (
                        "UPDATE app.cli_agent_sessions SET last_activity_at=60 WHERE native_id='thread'",
                        "UPDATE app.cli_agent_sessions SET last_activity_at=35 WHERE native_id='thread'",
                    ),
                    (
                        "UPDATE app.cli_agent_sessions SET conversation_generation=gen_random_uuid()",
                        "UPDATE app.cli_agent_sessions SET conversation_generation='00000000-0000-0000-0000-000000000000'",
                    ),
                ] {
                    exec!(tx, change);
                    assert_eq!(
                        tx.team_pool_list(&c).await?["data"]["pool"],
                        json!([]),
                        "{change}"
                    );
                    exec!(tx, undo);
                }
                let ready = tx.team_pool_list(&c).await?;
                assert_eq!(
                    ready["data"]["pool"][0]["poolWorkerId"],
                    item["poolWorkerId"]
                );
                assert_eq!(ready["data"]["pool"][0]["state"], "available");
                assert_eq!(ready["data"]["pool"][0]["ready"], true);
                assert_eq!(
                    one!(tx, "SELECT to_jsonb(state) FROM app.cli_team_worker_pool"),
                    "bound"
                );
            } else if outcome == "changed" {
                exec!(
                    tx,
                    "UPDATE app.cli_team_tasks SET result=$1",
                    cipher
                        .encrypt_json(&json!({"outcome":"succeeded","body":"another delivery"}))?
                );
            }
            tx.team_pool_prepare(LEAD, &cipher, c.now).await?;
            let expected = if outcome == "confirmed" {
                "available"
            } else {
                "disabled"
            };
            assert_eq!(
                one!(tx, "SELECT to_jsonb(state) FROM app.cli_team_worker_pool"),
                expected,
                "{outcome}"
            );
        }
        Ok(())
    }
    isolated(|db| async move { scenario(db).await.unwrap() }).await;
}

#[tokio::test]
async fn historical_projection_is_read_only_and_requires_evidence() {
    async fn scenario(db: Database) -> Result<()> {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await?;
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await?;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32])?;
        let facts = Snapshot::default();
        let frame: TeamCall = serde_json::from_value(json!({"type":"cli.team.call","callId":"c",
          "command":"status","args":{"pool":true}}))
        .unwrap();
        let c = command(&frame, &facts, &cipher);
        report(&mut tx, &cipher).await?;
        exec!(
            tx,
            "UPDATE app.cli_team_tasks SET title='群聊   路由 #42' WHERE id='t'"
        );
        exec!(
            tx,
            "UPDATE app.cli_team_runs SET status='finished',summary=$1,finished_at=49",
            cipher.encrypt("delivered")?
        );
        exec!(
            tx,
            "INSERT INTO app.cli_turn_end VALUES(app.current_wid(),'dev:codex:thread',1,45)"
        );
        assert_eq!(tx.team_pool_list(&c).await?["data"]["pool"], json!([]));
        exec!(tx,"INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
          VALUES(app.current_wid(),'op','dev','dev:codex:thread','start','{}','succeeded','team',10)");
        exec!(
            tx,
            "INSERT INTO app.cli_team_deliveries(wid,operation,source,identity_json,op_id,done)
          VALUES(app.current_wid(),'start','start-1','{}','op',true)"
        );
        let before = tx.team_pool_list(&c).await?;
        assert_eq!(before["data"]["pool"].as_array().unwrap().len(), 1);
        assert_eq!(before["data"]["pool"][0]["title"], "群聊 路由 #42");
        assert!(s(&before, "text").contains("群聊 路由 #42"));
        assert_eq!(
            one!(
                tx,
                "SELECT to_jsonb(count(*)) FROM app.cli_team_worker_pool"
            ),
            0
        );
        tx.team_pool_prepare(LEAD, &cipher, 50).await?;
        assert_eq!(tx.team_pool_list(&c).await?, before);
        let mut query = frame.clone();
        query.command = "pool".into();
        query.args = json!({"action":"list","area":"api/auth","role":"实现"});
        assert_eq!(
            tx.team_pool_list(&command(&query, &facts, &cipher)).await?,
            before
        );
        query.command = "agents".into();
        query.args = json!({});
        let hints = tx.team_pool_list(&command(&query, &facts, &cipher)).await?;
        assert!(!hints.to_string().contains("群聊"));
        assert_eq!(hints["data"]["pool"][0]["ready"], true);
        for role in [None, Some(""), Some("   ")] {
            exec!(
                tx,
                "UPDATE app.cli_team_workers SET role=$1 WHERE id='w'",
                role
            );
            let listed = tx.team_pool_list(&c).await?;
            assert_eq!(listed["data"]["pool"][0]["ready"], false);
            assert!(s(&listed, "text").contains("缺少角色"));
            let suggestions = tx.team_pool_list(&command(&query, &facts, &cipher)).await?;
            assert_eq!(suggestions["data"]["pool"], json!([]));
        }
        exec!(
            tx,
            "UPDATE app.cli_team_workers SET role='实现' WHERE id='w'"
        );
        exec!(
            tx,
            "UPDATE app.cli_team_tasks SET title='目录 /private/path' WHERE id='t'"
        );
        let hidden = tx.team_pool_list(&c).await?;
        assert!(hidden["data"]["pool"][0].get("title").is_none());
        assert!(!hidden.to_string().contains("private"));
        tx.team_pool_prepare(LEAD, &cipher, KEEP_MS + 40).await?;
        assert_eq!(
            one!(tx, "SELECT to_jsonb(state) FROM app.cli_team_worker_pool"),
            "disabled"
        );
        Ok(())
    }
    isolated(|db| async move { scenario(db).await.unwrap() }).await;
}
