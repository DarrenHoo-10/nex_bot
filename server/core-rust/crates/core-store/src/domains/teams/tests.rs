use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{Database, call, isolated},
};
use core_domain::{
    access::{Grant, GrantVerifier, SignedEnvelope, Verification, WorkspaceContext},
    ports::{Authorize, Call},
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
#[path = "board_tests.rs"]
mod board_tests;
#[path = "bot_tests.rs"]
mod bot_tests;
#[path = "reuse_tests.rs"]
mod reuse_tests;
#[path = "revive_tests.rs"]
mod revive_tests;
#[path = "session_tests.rs"]
mod session_tests;
struct Owner(Uuid, Principal);
impl GrantVerifier for Owner {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            self.1.clone(),
            Default::default(),
            1,
            matches!(self.1, Principal::User(_)).then(|| core_domain::access::Session {
                id: "owner".into(),
                version: 1,
            }),
        ))
    }
}
async fn context(wid: Uuid) -> WorkspaceContext {
    test_context(wid, Principal::Device("dev".into())).await
}
async fn test_context(wid: Uuid, principal: Principal) -> WorkspaceContext {
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: matches!(principal, Principal::User(_)).then(|| "owner".into()),
        session_version: matches!(principal, Principal::User(_)).then_some(1),
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "test".into(),
    })
    .expect("request");
    Owner(wid, principal)
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            "POST",
            RouteId("/fixture"),
            &call(),
        )
        .await
        .expect("authorized")
}

#[test]
fn native_receipt_uses_the_link_snapshot_and_ignores_caller_supplied_stamps() {
    let key = "dev:codex:lead";
    let stamp = Uuid::new_v4();
    let mut facts = Snapshot::default();
    let cipher = WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap();
    let receipt = |facts: &Snapshot, native| {
        let frame = TeamCall {
            kind: "cli.team.call".into(),
            call_id: "c".into(),
            request_id: Some("r1".into()),
            r#ref: Some("codex:lead".into()),
            native,
            command: "start".into(),
            args: json!({"nativeGeneration":Uuid::new_v4()}),
        };
        Command {
            call: &frame,
            key: key.into(),
            device: "dev".into(),
            request: "r1".into(),
            retry: None,
            worker: V::Null,
            run: V::Null,
            now: 1,
            cipher: &cipher,
            facts,
        }
        .receipt()
    };
    assert_eq!(receipt(&facts, true).get("nativeGeneration"), Some(&V::Null));
    facts
        .sessions
        .insert(key.into(), json!({"nativeGeneration":stamp}));
    assert_eq!(receipt(&facts, true)["nativeGeneration"], json!(stamp));
    assert!(receipt(&facts, false).get("nativeGeneration").is_none());
}

#[tokio::test]
async fn dispatch_replay_and_late_receipt() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());",
        )
        .await;
        assert!(db.other.write(&ctx, &fence).await.is_err());
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap();
        let mut facts = Snapshot {
            device: "dev".into(),
            key: "dev:pi:lead".into(),
            cwd: "/src".into(),
            current_link: true,
            active: true,
            synced: true,
            managed: true,
            devices: vec![json!({"id":"dev","online":true,"engines":["pi"]})],
            ..Default::default()
        };
        let frame = TeamCall {
            kind: "cli.team.call".into(),
            call_id: "c".into(),
            request_id: Some("r1".into()),
            r#ref: Some("pi:lead".into()),
            native: false,
            command: "start".into(),
            args: json!({"agent":"pi","title":"worker","body":"synthetic","runTitle":"demo"}),
        };
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        facts.key = "forged:pi:lead".into();
        assert_eq!(
            tx.team_call(&frame, &facts, &cipher).await,
            Err(CoreError::Forbidden)
        );
        facts.key = "dev:pi:lead".into();
        drop(tx);
        let submit = || async {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let res = tx.team_call(&frame, &facts, &cipher).await.unwrap();
            tx.commit().await.unwrap();
            res
        };
        let (a, b) = tokio::join!(submit(), submit());
        assert_eq!(a, b);
        assert_eq!(a["data"]["worker"], "pi-1");
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let job = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        assert_eq!(job.operation["op"], "start");
        assert!(
            tx.team_claim(&cipher, false, false)
                .await
                .unwrap()
                .is_none()
        );
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.team_settle(&cipher, job, &json!({"ok":false,"uncertain":true}))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let job = tx.team_claim(&cipher, true, false).await.unwrap().unwrap();
        assert!(job.lookup());
        let source = job.operation["id"].clone();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.team_settle(
            &cipher,
            job,
            &json!({"ok":true,"sourceKey":source,"deviceId":"dev","sessionKey":"dev:pi:worker","cwd":"/src"}),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        // A matching receipt should now replay the original launch result.
        let res = submit().await;
        assert_eq!(res["data"]["sessionKey"], "dev:pi:worker");
        assert_eq!(res["data"]["taskId"], a["data"]["taskId"]);
        let mut worker = Snapshot {
            device: "dev".into(),
            key: "dev:pi:worker".into(),
            current_link: true,
            active: true,
            synced: true,
            managed: true,
            ..Default::default()
        };
        let mut request = frame.clone();
        request.r#ref = Some("pi:worker".into());
        request.request_id = Some("read-1".into());
        request.command = "task".into();
        request.args = json!({"taskId":res["data"]["taskId"]});
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let task = tx.team_call(&request, &worker, &cipher).await.unwrap();
        assert_eq!(task["data"]["spec"], "synthetic");
        tx.commit().await.unwrap();
        request.command = "ask".into();
        request.request_id = Some("question".into());
        request.args = json!({"text":"choose","options":["a","b"]});
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let question = tx.team_call(&request, &worker, &cipher).await.unwrap();
        assert_eq!(question["ok"], true);
        assert_eq!(
            tx.team_call(&request, &worker, &cipher).await.unwrap(),
            question
        );
        tx.commit().await.unwrap();
        request.command = "report".into();
        request.request_id = Some("report-1".into());
        request.args = json!({"outcome":"succeeded","brief":"delivered"});
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let report = tx.team_call(&request, &worker, &cipher).await.unwrap();
        assert_eq!(report["ok"], true);
        tx.commit().await.unwrap();
        let mut stop = frame.clone();
        stop.command = "stop".into();
        stop.request_id = Some("stop-1".into());
        stop.args = json!({"worker":"pi-1"});
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let stopped = tx.team_call(&stop, &facts, &cipher).await.unwrap();
        assert_eq!(stopped["data"]["status"], "stopped");
        tx.commit().await.unwrap();
        worker.active = false;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            tx.team_call(&request, &worker, &cipher).await.unwrap(),
            report
        );
        let w = tx
            .team_worker(s(&res["data"], "runId"), "pi-1")
            .await
            .unwrap();
        assert_eq!(tx.team_dependency(&w).await.unwrap(), "accepted");
    }
    isolated(scenario).await
}

#[tokio::test]
async fn shared_hourly_allowance_uses_run_snapshot_and_inclusive_cutoff() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let cipher = WorkspaceCipher::from_workspace_key(&[3; 32]).unwrap();
        let facts = Snapshot::default();
        let frame: TeamCall = serde_json::from_value(json!({
            "type":"cli.team.call","ref":"pi:lead","callId":"c","command":"send","args":{}
        }))
        .unwrap();
        // Keep a stale settings cache distinct from the immutable per-run caps.
        sqlx::query(
            "INSERT INTO app.cli_team_settings(wid,id,settings_json,updated_at)
                     VALUES(app.current_wid(),1,$1,0)",
        )
        .bind(json!({"limits":{"mailPerHour":60},"maxWorkers":8}).to_string())
        .execute(tx.connection())
        .await
        .unwrap();
        let cfg = tx.team_settings().await.unwrap();
        assert_eq!(cfg["limits"]["mailPerHour"], 1000);
        assert_eq!(cfg["maxWorkers"], 8);
        sqlx::query("INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
                     VALUES(app.current_wid(),'r','dev:pi:lead','dev','test','/src',$1,'active',0,0),
                           (app.current_wid(),'other','dev:pi:other','dev','test','/src','{}','active',0,0)")
            .bind(cfg["limits"].to_string())
            .execute(tx.connection()).await.unwrap();
        let mut c = Command {
            call: &frame,
            key: "dev:pi:lead".into(),
            device: "dev".into(),
            request: "r1".into(),
            retry: None,
            worker: V::Null,
            run: tx.team_run("dev:pi:lead").await.unwrap(),
            now: 7_200_000,
            cipher: &cipher,
            facts: &facts,
        };
        sqlx::query("INSERT INTO app.cli_team_mail(wid,id,run_id,seq,sender,recipient,type,subject,body,status,created_at)
           SELECT app.current_wid(),'m'||n,CASE WHEN n=1000 THEN 'other' ELSE 'r' END,n,
                  CASE WHEN n=1 THEN 'lead' ELSE 'worker:w' END,
                  CASE WHEN n=1 THEN 'worker:w' ELSE 'lead' END,
                  CASE WHEN n=1 THEN 'task' ELSE 'message' END,'subject',$1,'read',
                  CASE WHEN n=1 THEN 3600000 ELSE 7200000 END
           FROM generate_series(1,1000) n")
            .bind(cipher.encrypt("synthetic").unwrap()).execute(tx.connection()).await.unwrap();
        assert!(tx.team_mail_budget(&c, false).await.unwrap().is_none());
        tx.team_mail(&cipher,"r",json!({"sender":"lead","recipient":"lead","type":"message","subject":"1000","body":"last"}),c.now).await.unwrap();
        let error = tx.team_mail_budget(&c, false).await.unwrap().unwrap();
        assert_eq!(error["error"], "已达到每小时协作消息上限（1000 条）");
        c.now += 1;
        assert!(tx.team_mail_budget(&c, false).await.unwrap().is_none());
        c.run["limits_json"] = json!({"mailPerHour":75}).to_string().into();
        let error = tx.team_mail_budget(&c, false).await.unwrap().unwrap();
        assert_eq!(error["error"], "已达到每小时协作消息上限（75 条）");
        c.run["limits_json"] = "{}".into();
        assert!(tx.team_mail_budget(&c, false).await.unwrap().is_none());
    }
    isolated(scenario).await
}

#[path = "resilience.rs"]
mod resilience;
#[tokio::test]
async fn holds_are_once_only_and_transfer_on_timeout() {
    isolated(|db|async move{
 let ctx=context(db.wid).await;
 let store=db.store().await;
 let fence=ctx.claim(&store,&call()).await.unwrap();
 db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
 INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
 VALUES(app.current_wid(),'r','dev:pi:lead','dev','work','/tmp','{}','active',1,2);
 INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,title,permissions,status,created_at,updated_at)
 VALUES(app.current_wid(),'w','r','pi-1','pi','dev','dev:pi:w','/tmp','work','full','active',1,2)").await;
 let cipher=WorkspaceCipher::from_workspace_key(&[5;32]).unwrap();
 let mut facts=Snapshot{synced:true,..Default::default()};
 facts.sessions.insert("dev:pi:lead".into(),json!({"state":"idle","sendVia":"rpc","online":true}));
 let key="dev:pi:w";
 let mut tx=store.write(&ctx,&fence).await.unwrap();
 let now=tx.team_time().await.unwrap();
 let request=json!({"id":"q","key":key,"tool":"ls","kind":"permission","summary":"show","expiresAt":now+60000});
 for _ in 0..2{assert!(tx.team_request_created(&cipher,&facts,key,&request).await.unwrap());}
 let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.cli_team_mail WHERE wid=app.current_wid()").fetch_one(tx.connection()).await.unwrap();
 assert_eq!(count,1);
 tx.team_approval_tick(&cipher,&facts,now+45000).await.unwrap();
 assert!(!tx.team_approval_held(key,"q").await.unwrap());
 assert!(!tx.team_request_created(&cipher,&facts,key,&request).await.unwrap());
 assert!(!tx.team_claim_decision("r",key,"q",now+46000).await.unwrap());
 tx.commit().await.unwrap();
 let mut tx=store.write(&ctx,&fence).await.unwrap();
 tx.team_request_closed(key,"q").await.unwrap();
 tx.commit().await.unwrap();
 }).await
}
#[tokio::test]
async fn queries_bypass_workflow_and_native_pull_waits_for_ack() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        db.seed(&store,&ctx,&fence,r#"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
 INSERT INTO app.cli_team_settings(wid,id,settings_json,updated_at) VALUES(app.current_wid(),1,'{"script":"example"}',1);
 INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at) VALUES(app.current_wid(),'r','dev:pi:lead','dev','work','/src','{"leadPull":true}','active',1,1);"#).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mid=tx.team_mail(&cipher,"r",json!({"recipient":"lead","sender":"nex","type":"notice","subject":"notice","body":"preview"}),1).await.unwrap();
        tx.commit().await.unwrap();
        let mut writer = store.write(&ctx, &fence).await.unwrap();
        let mut facts = Snapshot {
            device: "dev".into(),
            key: "dev:pi:lead".into(),
            current_link: true,
            active: true,
            synced: true,
            managed: true,
            devices: vec![json!({"id":"dev","status":"online","online":true,"engines":["pi"]})],
            ..Default::default()
        };
        let mut frame = TeamCall {
            kind: "cli.team.call".into(),
            call_id: "q".into(),
            request_id: Some("test".into()),
            r#ref: Some("pi:lead".into()),
            command: "guide".into(),
            args: json!({}),
            native: false,
        };
        let mut read = store.read(&ctx).await.unwrap();
        let first = read
            .team_read(&frame, &facts, &cipher, fence.owner_boot())
            .await
            .unwrap();
        assert_eq!(first["data"]["script"], "example");
        let second = read
            .team_read(&frame, &facts, &cipher, fence.owner_boot())
            .await
            .unwrap();
        assert!(second["data"]["script"].is_null());
        for cmd in ["devices", "agents", "models", "status", "read", "pull"] {
            frame.command = cmd.into();
            frame.native = cmd == "pull";
            facts.managed = !frame.native;
            let reply = tokio::time::timeout(
                std::time::Duration::from_secs(3),
                read.team_read(&frame, &facts, &cipher, fence.owner_boot()),
            )
            .await
            .unwrap()
            .unwrap();
            if cmd == "pull" {
                assert!(s(&reply, "text").contains("preview"))
            }
        }
        let count:i64=sqlx::query_scalar("SELECT (SELECT count(*) FROM app.cli_team_effects)+(SELECT count(*) FROM app.cli_team_scripts)+(SELECT count(*) FROM app.cli_team_call_receipts)+(SELECT count(*) FROM app.cli_team_mail WHERE status<>'pending')").fetch_one(read.connection()).await.unwrap();
        assert_eq!(count, 0);
        frame.command = "pull-ack".into();
        frame.args = json!({"runId":"r","ids":[mid]});
        assert!(
            read.team_read(&frame, &facts, &cipher, fence.owner_boot())
                .await
                .is_err()
        );
        drop(read);
        sqlx::query("UPDATE app.cli_team_mail SET hold_reason=NULL WHERE id=$1")
            .bind(&mid)
            .execute(writer.connection())
            .await
            .unwrap();
        let mut denied = frame.clone();
        denied.native = false;
        denied.request_id = Some("managed".into());
        facts.managed = true;
        assert_eq!(
            writer.team_call(&denied, &facts, &cipher).await.unwrap()["ok"],
            false
        );
        let reason: Option<String> =
            sqlx::query_scalar("SELECT hold_reason FROM app.cli_team_mail WHERE id=$1")
                .bind(&mid)
                .fetch_one(writer.connection())
                .await
                .unwrap();
        assert!(reason.is_none());
        facts.managed = false;
        assert_eq!(
            writer.team_call(&frame, &facts, &cipher).await.unwrap()["data"]["acked"],
            1
        );
        writer.commit().await.unwrap();
    }
    isolated(scenario).await
}
#[path = "mobile_tests.rs"]
mod mobile_tests;
#[path = "recovery_tests.rs"]
mod recovery_tests;
