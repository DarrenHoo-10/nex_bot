//! Use the real D25 directory parser, encrypted intent, authorization, command
//! reservation and device reply. Only the device transport and D08 inputs are fake.
use super::*;
use crate::domains::{cli_sessions::nex_tests, teams::BotTeams};
use core_domain::{
    access::EffectKey,
    domains::{
        groups,
        teams::{BotInputs, InputRef, Sessions as TeamSessions, action, shots},
    },
};

const KEY: &str = "d:pi:w";
const LEAD: &str = "d:pi:lead";
struct Inputs;
impl BotInputs<PgWrite> for Inputs {
    fn groups(&self) -> &(dyn groups::Runtime<PgWrite> + 'static) {
        unreachable!()
    }
    fn approval<'a>(&'a self, _: &'a mut PgWrite, _: &'a Value) -> InputRef<'a> {
        unreachable!()
    }
    fn notice<'a>(&'a self, _: &'a mut PgWrite, _: &'a Value) -> InputRef<'a> {
        unreachable!()
    }
    fn group_card<'a>(&'a self, _: &'a mut PgWrite, _: &'a Value) -> InputRef<'a> {
        unreachable!()
    }
    fn save_shot<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        img: &'a shots::Image,
    ) -> InputRef<'a> {
        assert_eq!(img.width, 2);
        Box::pin(async { Ok("image".into()) })
    }
    fn answer<'a>(&'a self, _: &'a mut PgWrite, _: &'a Value) -> InputRef<'a> {
        unreachable!()
    }
    fn result<'a>(&'a self, _: &'a mut PgWrite, dispatch: &'a Value) -> InputRef<'a> {
        assert!(
            dispatch["result_text"]
                .as_str()
                .unwrap()
                .contains("verified")
        );
        Box::pin(async { Ok("review-task".into()) })
    }
}

const RUN:&str="INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
 VALUES(app.current_wid(),'r','d:pi:lead','d','task','/src','{}','active',1,1);
 INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at)
 VALUES(app.current_wid(),'w','r','worker','pi','d','d:pi:w','/src','full','active',1,1);
 INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,title,spec,status,created_at,updated_at,launch_json)
 VALUES(app.current_wid(),'t','r','w','task','spec','running',1,1,'{}');
 INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,start_op_id,status,created_at,updated_at)
 VALUES(app.current_wid(),'a','t','w','start','running',1,1);
 INSERT INTO app.cli_team_mail(wid,id,run_id,seq,sender,recipient,type,subject,body,status,created_at)
 VALUES(app.current_wid(),'m','r',1,'lead','worker:w','message','test','work','pending',1);";

const BOT:&str="INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
 INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name) VALUES(app.current_wid(),'b','personal','local-owner','active','bot');
 INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'chat','b','local-owner','open');
 INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,run_generation)
 VALUES(app.current_wid(),'task','b','local-owner','chat','running',1,9999999999999,1);
 INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
 VALUES(app.current_wid(),'run','task','personal','local-owner','chat','b','rt',1,'inst','model',1,'model','active',1);
 INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,digest_version,status,created_at)
 VALUES(app.current_wid(),'call','task','run','personal','local-owner','chat','b','rt','entry','provider','cli.send','1','device','d','{}','{}',repeat('a',64),1,'executing',1);
 INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at,after_turn,team_runs_json)
 VALUES(app.current_wid(),'dispatch','b','d:pi:w','work','running',10,1,1,0,'[]');
 INSERT INTO app.bot_cli_tool_records(wid,tool_call_id,task_id,bot_id,dispatch_id,session_key,tool_name,action,sent_at)
 VALUES(app.current_wid(),'call','task','b','dispatch','d:pi:w','cli.send','send',10);";

async fn sync(h: &Hub, socket: Uuid) {
    let mut frames = IncomingFrames::new(Round::default());
    let sessions = ["lead", "w"].map(|id| {
        json!({"engine":"pi","nativeId":id,"cwd":"/src","configDir":"","state":"idle",
        "liveIn":"background","sendVia":"rpc","title":"test","lastActivityAt":1})
    });
    let mut directory =
        json!({"type":"cli.sessions","full":true,"seq":1,"upserts":sessions,"removes":[]});
    h.receive_frame("d", socket, &mut frames, &mut directory)
        .await
        .unwrap();
}
async fn setup(db: &Database, seed: &str) -> (Hub, Uuid) {
    let (h, socket) = connected(db, seed).await;
    nex_tests::recover_queue(&h, Default::default())
        .await
        .unwrap();
    (h, socket)
}

#[tokio::test]
async fn team_device_waits_for_a_complete_queue_recovery() {
    isolated(|db| async move {
        let (h, socket) = connected(&db, RUN).await;
        let device = nex_tests::context(db.wid, Principal::Device("d".into())).await;
        let job = &h.0.job;
        let f = job.claim(&h.0.store, &call()).await.unwrap();
        let sessions: &dyn TeamSessions = &h;
        let op = json!({"op":"start","deviceId":"d","id":"prior-start"});
        let closed = async || {
            for ctx in [&device, job] {
                assert!(matches!(sessions.snapshot(ctx), Err(CoreError::Busy)));
                assert_eq!(sessions.reconcile(ctx, &op).await, Err(CoreError::Busy));
            }
            assert_eq!(
                sessions.perform_device(&device, &f, socket, &op).await,
                Err(CoreError::Busy)
            );
            assert_eq!(sessions.perform(job, &f, &op).await, Err(CoreError::Busy));
        };
        closed().await;
        // Fail the last overview rebuild, after the recovery pages have committed.
        h.0.fail_overview_rebuild
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(
            nex_tests::recover_queue(&h, Default::default())
                .await
                .is_err()
        );
        closed().await;
        h.0.fail_overview_rebuild
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let stop = tokio_util::sync::CancellationToken::new();
        stop.cancel();
        nex_tests::recover_queue(&h, stop).await.unwrap();
        closed().await;
        nex_tests::recover_queue(&h, Default::default())
            .await
            .unwrap();
        assert_eq!(sessions.snapshot(&device).unwrap().generation, Some(socket));
        assert!(sessions.snapshot(job).unwrap().synced);
    })
    .await;
}

async fn connected(db: &Database, seed: &str) -> (Hub, Uuid) {
    let job = nex_tests::context(db.wid, Principal::Job("cli.queue".into())).await;
    let h = Hub::with_teams(
        db.store().await,
        job,
        Arc::new(WorkspaceCipher::from_root(&[5; 32], None).unwrap()),
        Arc::new(Fixture(db.wid, Default::default())),
        Arc::new(BotTeams(Box::new(Inputs))),
    )
    .unwrap();
    let socket = Uuid::new_v4();
    let job = &h.0.job;
    let f = job.claim(&h.0.store, &call()).await.unwrap();
    db.seed(&h.0.store,job,&f,&format!("INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
        INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
        VALUES(app.current_wid(),'d','personal','local-owner','test','linux','1','bound','[]',1,1,'{socket}');{seed}")).await;
    let mut tx = h.write(job, &call()).await.unwrap();
    tx.cli_link("d", socket).await.unwrap();
    tx.commit().await.unwrap();
    let cap=CliAgentsCapability::parse(&json!({"version":1,"engines":["pi"],"terminal":{"name":"herdr-core","version":"1","ready":true}})).unwrap();
    let link = Link {
        socket,
        round: None,
        installed: true,
        ready: true,
        cap,
        meta: DeviceMeta::default(),
        tx: mpsc::channel(1).0,
        sessions: HashMap::new(),
        generations: HashMap::new(),
        review_generations: HashMap::new(),
        turns: HashMap::new(),
    };
    h.links().unwrap().insert("d".into(), link);
    sync(&h, socket).await;
    h.links().unwrap().get_mut("d").unwrap().cap.features = Some(vec![
        "team".into(),
        "permissions".into(),
        "conversation".into(),
        "files".into(),
    ]);
    assert_eq!(h.team_snapshot(job).unwrap()["sessions"][KEY]["turn"], 0);
    (h, socket)
}

async fn stage(db: &Database, h: &Hub, op: &Value) -> Value {
    let job = &h.0.job;
    let f = job.claim(&h.0.store, &call()).await.unwrap();
    let (kind, id) = (op["op"].as_str().unwrap(), op["id"].as_str().unwrap());
    let key = EffectKey::new("cli.team", id, kind, 0).unwrap();
    let epoch = f.epoch();
    let sealed = h.0.cipher.encrypt_json(op).unwrap();
    db.seed(&h.0.store,job,&f,&format!("INSERT INTO app.cli_team_effects(wid,effect_key,operation,payload,due_ms)
       VALUES(app.current_wid(),'{k}','{kind}','{sealed}',1);
       INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at,claim_until,claim_epoch,attempt_id,attempts)
       VALUES(app.current_wid(),'{k}','cli.team','{id}','sending',clock_timestamp(),clock_timestamp()+interval '1 minute',{epoch},gen_random_uuid(),1)",k=key.as_str())).await;
    let mut a = action::request(op);
    if kind == "send" {
        a["body"]["text"] = json!(action::delivery(
            op,
            &h.team_snapshot(job).unwrap()["sessions"][KEY]
        ))
    }
    a
}
async fn sent(db: &Database, name: &str, by_device: bool, native: bool) {
    let (h, socket) = setup(db, if name == "bot-send" { BOT } else { RUN }).await;
    let job = &h.0.job;
    let f = job.claim(&h.0.store, &call()).await.unwrap();
    let mut op = match name {
        "send" => {
            json!({"op":"send","id":"team-mail:m","mailId":"m","runId":"r","workerId":"w","assignmentId":"a","taskId":"t","sessionKey":KEY,"type":"message","text":"work","mode":"send"})
        }
        "bot-send" => {
            json!({"op":"bot-send","id":"bot:call","toolCallId":"call","actor":"bot:b","dispatchId":"dispatch","sessionKey":KEY,"sentAt":10,"text":"work"})
        }
        "start" => {
            db.seed(&h.0.store,job,&f,"UPDATE app.cli_team_workers SET session_key=NULL,status='starting'; UPDATE app.cli_team_dispatches SET status='starting'").await;
            json!({"op":"start","id":"start","deviceId":"d","runId":"r","workerId":"w","taskId":"t","assignmentId":"a","args":{"cwd":"/src","engine":"pi","team":{"runId":"r","taskId":"t"},"prompt":"work"}})
        }
        "approve" => {
            approval(db, &h, "deciding").await;
            json!({"op":"approve","id":"approve","sessionKey":KEY,"requestId":"request","tool":"Write","decision":"allow","workerId":"w","runId":"r"})
        }
        "stop" => {
            db.seed(
                &h.0.store,
                job,
                &f,
                "UPDATE app.cli_team_workers SET status='stopped'",
            )
            .await;
            json!({"op":"stop","id":"stop:w","workerId":"w","runId":"r","sessionKey":KEY,"withdrawTeamOutbox":true})
        }
        _ => unreachable!(),
    };
    if by_device {
        db.seed(&h.0.store,job,&f,&format!("INSERT INTO app.cli_team_call_receipts(wid,caller_key,command,request_id,status,created_at,updated_at)
            VALUES(app.current_wid(),'{LEAD}','{name}','request','in_progress',1,1)")).await;
        op["receipt"] = json!({"caller":LEAD,"command":name,"request":"request"});
        if native {
            {
                let mut links = h.links().unwrap();
                let link = links.get_mut("d").unwrap();
                let mut session = link.sessions[LEAD].clone();
                session["liveIn"] = json!("desktop");
                link.observe(LEAD, &session);
                link.sessions.insert(LEAD.into(), session);
            }
            let snapshot = h.team_snapshot(job).unwrap();
            let lead = &snapshot["sessions"][LEAD];
            assert_eq!(lead["managed"], false);
            assert!(lead["sessionGeneration"].is_null());
            op["receipt"]["nativeGeneration"] = lead["nativeGeneration"].clone();
        }
    }
    let a = stage(db, &h, &op).await;
    let ctx = nex_tests::context(db.wid, Principal::Device("d".into())).await;
    let (frames, mut rx) = mpsc::channel(4);
    h.0.test_frames.set(frames).unwrap();
    let invoke = async {
        if by_device {
            TeamSessions::perform_device(&h, &ctx, &f, socket, &a).await
        } else {
            h.perform_team(job, &f, &a).await
        }
    };
    tokio::pin!(invoke);
    let (_, stamp, frame) = tokio::select! {
        r=&mut invoke=>panic!("{name} did not reach device: {r:?}"),
        f=rx.recv()=>f.unwrap()
    };
    assert_eq!(stamp, socket);
    assert_eq!(
        frame["op"],
        match name {
            "bot-send" => "send",
            "approve" => "answer",
            "stop" => "stop_session",
            other => other,
        }
    );
    let result = match name {
        "start" => json!({"ref":"pi:new"}),
        "stop" => json!({"stopped":true}),
        "approve" => json!({"answered":true}),
        _ => json!({"started":true,"turn":1}),
    };
    let mut incoming = IncomingFrames::new(Round::default());
    for _ in 0..2 {
        h.receive_frame(
            "d",
            socket,
            &mut incoming,
            &mut json!({"type":"cli.reply","opId":frame["opId"],"ok":true,"result":result}),
        )
        .await
        .unwrap();
    }
    let proof = invoke.await.unwrap();
    assert_eq!(proof["ok"], true, "{name} {proof:?}");
    assert!(rx.try_recv().is_err());
}
async fn approval(db: &Database, h: &Hub, state: &str) {
    let job = &h.0.job;
    let f = job.claim(&h.0.store, &call()).await.unwrap();
    let mut tx = h.write(job, &call()).await.unwrap();
    tx.cli_event(KEY,&json!({"type":"cli.request","id":"request","kind":"permission","tool":"Write","summary":"test"}),&h.0.cipher,"personal","local-owner").await.unwrap();
    tx.cli_hold_request(KEY, "request", true).await.unwrap();
    tx.commit().await.unwrap();
    db.seed(&h.0.store,job,&f,&format!("INSERT INTO app.cli_team_approvals(wid,session_key,request_id,worker_id,run_id,due_at,state,updated_at)
      VALUES(app.current_wid(),'{KEY}','request','w','r',9999999999999,'{state}',1)")).await;
}
macro_rules! action_case {
    ($case:ident,$op:literal,$device:literal) => {
        #[tokio::test]
        async fn $case() {
            isolated(|db| async move { sent(&db, $op, $device, false).await }).await;
        }
    };
}
action_case!(job_send, "send", false);
action_case!(job_approve, "approve", false);
action_case!(job_stop, "stop", false);
action_case!(job_bot_dispatch, "bot-send", false);
action_case!(device_nex_start, "start", true);
action_case!(device_nex_send, "send", true);
action_case!(device_nex_approve, "approve", true);

#[tokio::test]
async fn native_lead_start_reaches_the_device_once() {
    isolated(|db| async move { sent(&db, "start", true, true).await }).await;
}

#[tokio::test]
async fn offline_approval_handoff_releases_the_real_card() {
    isolated(|db|async move{
        let (h,_)=setup(&db,RUN).await;
        approval(&db,&h,"visible").await;
        let job=&h.0.job;
        let f=job.claim(&h.0.store,&call()).await.unwrap();
        let a=stage(&db,&h,&json!({"op":"publish-requests","id":"release:w:request","requestId":"request","sessionKey":KEY})).await;
        h.links().unwrap().clear();
        let mut events=h.0.events.subscribe();
        let result=h.perform_team(job,&f,&a).await.unwrap();
        assert_eq!(result["ok"],true);
        assert_eq!(events.try_recv().unwrap()["requests"][0]["id"],"request");
        h.perform_team(job,&f,&a).await.unwrap();
        assert!(events.try_recv().is_err());
    }).await;
}

#[tokio::test]
async fn offline_withdraw_accepts_a_late_queue_id_only_for_its_original_request() {
    for linked in [false, true] {
        isolated(move |db|async move{
            let (h,_)=setup(&db,RUN).await;
            let job=&h.0.job;
            let f=job.claim(&h.0.store,&call()).await.unwrap();
            let mut tx=h.write(job,&call()).await.unwrap();
            let row=tx.cli_submit(KEY,&json!({"delivery":"queue","actor":"team:r:worker","text":"work","requestId":"team-mail:m","clientMessageId":"team-mail:m"}),&h.0.cipher).await.unwrap();
            tx.commit().await.unwrap();
            let id=string(&row,"messageId").unwrap();
            db.seed(&h.0.store,job,&f,&format!("UPDATE app.cli_team_mail SET read_at=2,status='read',outbox_id=CASE WHEN {linked} THEN '{id}' END")).await;
            let a=stage(&db,&h,&json!({"op":"withdraw","id":"withdraw:m","requestId":"team-mail:m","sessionKey":KEY,"outboxId":id})).await;
            h.links().unwrap().clear();
            let mut wrong=a.clone();
            wrong["requestId"]=json!("different");
            assert!(h.perform_team(job,&f,&wrong).await.is_err());
            for _ in 0..2 {
                assert_eq!(h.perform_team(job,&f,&a).await.unwrap()["status"],"withdrawn");
            }
            let state:String=sqlx::query_scalar("SELECT status FROM app.cli_agent_outbox WHERE id=$1").bind(id).fetch_one(&db.admin).await.unwrap();
            assert_eq!(state,"withdrawn");
        }).await;
    }
}

#[tokio::test]
async fn settle_steer_verifies_the_receipt_version_and_runs_once_without_a_device() {
    isolated(|db|async move{
        let (h,_)=setup(&db,RUN).await;
        let job=&h.0.job;
        let f=job.claim(&h.0.store,&call()).await.unwrap();
        let body=h.0.cipher.encrypt_json(&json!({"actor":"team:r:worker","text":"work","requestId":"team-steer:m","clientMessageId":"team-steer:m","delivery":"steer"})).unwrap();
        db.seed(&h.0.store,job,&f,&format!("
           INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,kind,created_at,updated_at)
             VALUES(app.current_wid(),'wb','{KEY}','d','pi','main',1,1) ON CONFLICT DO NOTHING;
           INSERT INTO app.cli_agent_outbox(wid,id,workbench_id,session_key,seq,client_message_id,request_id,body,delivery,status,version,created_at,updated_at)
             SELECT wid,'queue',id,session_key,1,'team-steer:m','team-steer:m','{body}','steer','uncertain',3,1,1
             FROM app.cli_agent_workbench WHERE session_key='{KEY}' LIMIT 1;
           UPDATE app.cli_team_mail SET delivery_request_id='team-steer:m',outbox_id='queue',read_at=1,status='read';")).await;
        let a=stage(&db,&h,&json!({"op":"settle-steer","id":"settle-steer:m","requestId":"team-steer:m","sessionKey":KEY,
            "outboxId":"queue","expectedVersion":3,"outcome":"confirmed"})).await;
        h.links().unwrap().clear();
        let mut wrong=a.clone();
        wrong["expectedVersion"]=json!(4);
        assert!(h.perform_team(job,&f,&wrong).await.is_err());
        for _ in 0..2 {
            assert_eq!(h.perform_team(job,&f,&a).await.unwrap()["ok"],true);
        }
        let state:(String,i64)=sqlx::query_as("SELECT status,version FROM app.cli_agent_outbox WHERE id='queue'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(state,("confirmed".into(),4));
    }).await;
}

async fn end(h: &Hub, socket: Uuid, turn: i64) {
    let mut tx = h.write(&h.0.job, &call()).await.unwrap();
    tx.cli_connected("d", socket).await.unwrap();
    let event = json!({"type":"cli.turn","turn":turn,"endedAt":turn*100,"reason":"end"});
    h.commit_event(tx, ("d", socket), KEY, &event, ("personal", "local-owner"))
        .await
        .unwrap();
}

#[tokio::test]
async fn committed_turn_survives_resync_and_excludes_external_bots_and_stale_sends() {
    isolated(|db|async move{
        let (h,socket)=setup(&db,BOT).await;
        let job=&h.0.job;
        let f=job.claim(&h.0.store,&call()).await.unwrap();
        let op=json!({"op":"bot-send","id":"bot:call","toolCallId":"call","actor":"bot:b","dispatchId":"dispatch","sessionKey":KEY,"sentAt":10,"text":"work"});
        let a=stage(&db,&h,&op).await;
        db.seed(&h.0.store,job,&f,"INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at) VALUES(app.current_wid(),'b','grok',repeat('a',64),1,1)").await;
        assert_eq!(h.perform_team(job,&f,&a).await,Err(CoreError::Forbidden));
        db.seed(&h.0.store,job,&f,"DELETE FROM app.external_bots WHERE bot_id='b'").await;
        end(&h,socket,1).await;
        end(&h,socket,1).await;
        assert_eq!(h.team_snapshot(job).unwrap()["sessions"][KEY]["turn"],1);
        let (frames,mut outbound)=mpsc::channel(4);
        h.0.test_frames.set(frames).unwrap();
        h.links().unwrap().get_mut("d").unwrap().turns.clear();
        sync(&h,socket).await;
        assert_eq!(outbound.try_recv().unwrap().2["type"],"cli.team.config");
        assert_eq!(h.team_snapshot(job).unwrap()["sessions"][KEY]["turn"],1);
        assert_eq!(h.perform_team(job,&f,&a).await,Err(CoreError::Forbidden));
        let mut frames=IncomingFrames::new(Round::default());
        h.receive_frame("d",socket,&mut frames,&mut json!({"type":"cli.sessions","full":true,"seq":2,"upserts":[],"removes":[]})).await.unwrap();
        assert!(!h.links().unwrap()["d"].turns.contains_key(KEY));
    }).await;
}

#[tokio::test]
async fn bot_turn_restarts_fetches_only_matched_reply_and_screenshots_then_publishes_once() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    isolated(|db|async move{
        let (h,socket)=setup(&db,BOT).await;
        let job=&h.0.job;
        let f=job.claim(&h.0.store,&call()).await.unwrap();
        db.seed(&h.0.store,job,&f,&format!("UPDATE app.bot_cli_dispatches SET shots_dir='nex-shots-test',shots_off=0,prompt_hash='{}'",shots::prompt_hash("work"))).await;
        end(&h,socket,1).await;
        let mut tx=h.write(job,&call()).await.unwrap();
        let plan=tx.team_due_result().await.unwrap().unwrap();
        tx.commit().await.unwrap();
        // A crash after claiming cannot lose the durable pending result.
        db.seed(&h.0.store,job,&f,"UPDATE app.bot_cli_dispatches SET pending_result_due=1").await;
        let mut tx=h.write(job,&call()).await.unwrap();
        assert_eq!(tx.team_due_result().await.unwrap().unwrap(),plan);
        tx.commit().await.unwrap();
        let (frames,mut rx)=mpsc::channel(4);
        h.0.test_frames.set(frames).unwrap();
        let collect=h.collect_team_result(job,&f,&Inputs,&plan);
        tokio::pin!(collect);
        let mut incoming=IncomingFrames::new(Round::default());
        for op in ["read","file"] {
            let (_,actual,frame)=tokio::select!{
                r=&mut collect=>panic!("expected {op} before {r:?}"),
                f=rx.recv()=>f.unwrap()
            };
            assert_eq!(actual,socket);
            assert_eq!(frame["op"],op);
            let reply=if op=="read"{
                let text="verified\n```nex-shots\n[{\"name\":\"screen\",\"after\":\"/tmp/nex-shots-test/ui.png\"}]\n```";
                json!({"view":"conversation","more":false,"items":[{"kind":"user","text":"work"},{"kind":"assistant","text":text}]})
            }else{
                assert_eq!(frame["args"]["root"],"/tmp/nex-shots-test");
                let mut data=std::io::Cursor::new(Vec::new());
                image::DynamicImage::new_rgb8(2,3).write_to(&mut data,image::ImageFormat::Png).unwrap();
                json!({"path":"/tmp/nex-shots-test/ui.png","data":STANDARD.encode(data.into_inner()),"truncated":false})
            };
            h.receive_frame("d",socket,&mut incoming,&mut json!({"type":"cli.reply","opId":frame["opId"],"ok":true,"result":reply})).await.unwrap();
        }
        assert!(collect.await.unwrap());
        end(&h,socket,1).await;
        let mut tx=h.write(job,&call()).await.unwrap();
        assert!(tx.team_due_result().await.unwrap().is_none());
        assert!(!tx.team_finish_result(&Inputs,&plan,"verified",None).await.unwrap());
        let state:(String,String,String,i64)=sqlx::query_as("SELECT status,result_text,shots_json,delivery_attempts FROM app.bot_cli_dispatches").fetch_one(&db.admin).await.unwrap();
        assert_eq!((state.0.as_str(),state.1.as_str(),state.3),("completed","verified",1));
        assert!(state.2.contains("image"));
    }).await;
}

#[tokio::test]
async fn replacement_during_collection_cannot_deliver_a_new_turn_or_transfer_to_a_new_account() {
    isolated(|db|async move{
        let (h,socket)=setup(&db,BOT).await;
        let job=&h.0.job;
        let f=job.claim(&h.0.store,&call()).await.unwrap();
        end(&h,socket,1).await;
        let mut tx=h.write(job,&call()).await.unwrap();
        let plan=tx.team_due_result().await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let (frames,mut rx)=mpsc::channel(3);
        h.0.test_frames.set(frames).unwrap();
        let work=h.collect_team_result(job,&f,&Inputs,&plan);
        tokio::pin!(work);
        let (_,_,read)=tokio::select!{
            r=&mut work=>panic!("no device read {r:?}"),
            f=rx.recv()=>f.unwrap()
        };
        end(&h,socket,2).await;
        let mut incoming=IncomingFrames::new(Round::default());
        h.receive_frame("d",socket,&mut incoming,&mut json!({"type":"cli.reply","opId":read["opId"],"ok":true,
            "result":{"view":"conversation","more":false,"items":[{"kind":"user","text":"work"},{"kind":"assistant","text":"verified"}]}})).await.unwrap();
        assert_eq!(work.await,Err(CoreError::Busy));
        let mut tx=h.write(job,&call()).await.unwrap();
        assert!(!tx.team_finish_result(&Inputs,&plan,"verified",None).await.unwrap());
        let next=tx.team_due_result().await.unwrap().unwrap();
        assert_eq!(next["turn"],2);
        tx.commit().await.unwrap();
        db.seed(&h.0.store,job,&f,"UPDATE app.cli_agent_sessions SET account_id='other' WHERE key='d:pi:w'").await;
        let mut tx=h.write(job,&call()).await.unwrap();
        assert!(!tx.team_finish_result(&Inputs,&next,"verified",None).await.unwrap());
    }).await;
}

#[tokio::test]
async fn denied_leased_start_is_terminal_before_dispatch_and_on_lookup() {
    isolated(|db| async move {
        let (h, _) = setup(&db, RUN).await;
        let job = &h.0.job;
        let fence = job.claim(&h.0.store, &call()).await.unwrap();
        let op = json!({"op":"start","id":"start","deviceId":"d","runId":"r",
            "workerId":"w","taskId":"t","assignmentId":"a","args":{"engine":"codex",
            "cwd":"/src","team":{"runId":"r","taskId":"t","resume":{"sourceRunId":"prior",
            "ref":"codex:original","bindingId":"original-binding","checkpointAt":77}}}});
        let a = stage(&db, &h, &op).await;
        let (frames, mut rx) = mpsc::channel(1);
        h.0.test_frames.set(frames).unwrap();
        let mut forged = a.clone();
        forged["args"]["team"]["resume"]["bindingId"] = json!("forged");
        assert_eq!(
            h.perform_team(job, &fence, &forged).await,
            Err(CoreError::Forbidden)
        );
        let missing = h.reconcile_team(job, &a).await.unwrap();
        assert_eq!(missing["uncertain"], true);
        assert!(missing.get("notExecuted").is_none());

        // The dispatch no longer qualifies as starting. The original lease
        // still proves the denied attempt before any D25 reservation.
        let denied = h.perform_team(job, &fence, &a).await.unwrap();
        assert_eq!(denied["sourceKey"], "start");
        assert_eq!(denied["deviceId"], "d");
        assert_eq!(denied["online"], true);
        assert_eq!(denied["status"], "failed");
        assert_eq!(denied["rejectedBeforeDispatch"], true);
        assert_eq!(denied["notExecuted"], true);
        assert_eq!(h.perform_team(job, &fence, &a).await.unwrap(), denied);
        assert_eq!(h.reconcile_team(job, &a).await.unwrap(), denied);
        assert_eq!(
            h.reconcile_team(job, &forged).await.unwrap()["uncertain"],
            true
        );
        let issued: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.cli_agent_ops WHERE wid=$1 AND op='start'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(issued, 0);
        assert!(rx.try_recv().is_err());
    })
    .await;
}

#[tokio::test]
async fn resume_requires_a_team_lease_and_matching_late_receipt_on_lookup() {
    isolated(|db| async move {
        let (h, socket) = setup(&db, RUN).await;
        let job = &h.0.job;
        let c = &h.0.cipher;
        let key = "d:codex:original";
        let op = json!({"op":"start","id":"resume-op","deviceId":"d",
            "args":{"engine":"codex","cwd":"/src","team":{"runId":"new","resume":{
                "sourceRunId":"old","ref":"codex:original","bindingId":"binding","checkpointAt":77}}}});
        let a = stage(&db, &h, &op).await;
        let args = &a["args"];
        let mut cap = CliAgentsCapability::parse(&json!({"version":1,"engines":["codex"],
            "features":["team"],"terminal":{"name":"herdr-core","version":"1","ready":true}})).unwrap();
        assert!(launch::validate_team_start(job, &cap, args).is_err());
        cap.features = Some(vec!["team".into(), "teamResumeV1".into()]);
        assert!(launch::validate(job, &cap, "start", args).is_err());
        let (user, _) = core_store::test_support::workspace(db.wid, 1);
        assert!(launch::validate_team_start(&user, &cap, args).is_err());
        launch::validate_team_start(job, &cap, args).unwrap();
        for k in ["worktree", "forkFrom", "parentId", "ref"] {
            let mut conflicting = args.clone();
            conflicting[k] = json!("codex:other");
            assert!(launch::validate_team_start(job, &cap, &conflicting).is_err());
        }
        let mut tx = h.write(job, &call()).await.unwrap();
        tx.cli_directory("d", &json!({"full":false,"seq":2,"removes":[],"upserts":[{
            "engine":"codex","nativeId":"original","state":"stopped","cwd":"/src",
            "configDir":"","title":"worker","lastActivityAt":77}]})).await.unwrap();
        let board = tx.cli_board_id(key).await.unwrap();
        let mut req = Operation {
            source: "team:start:forged",
            device: "d",
            actor: "team",
            op: "start",
            args,
            socket,
            timeout: 5000,
            via: None,
        };
        assert!(matches!(tx.cli_reserve(&req, c).await, Err(CoreError::Forbidden)));
        req.source = "team:start:resume-op";
        let Reservation::New(id) = tx.cli_reserve(&req, c).await.unwrap() else {
            panic!()
        };
        tx.cli_bind_team_effect(&a, Some(&id), None, false).await.unwrap();
        tx.commit().await.unwrap();

        // The same authorization failure cannot supersede an already issued start.
        let fence = job.claim(&h.0.store, &call()).await.unwrap();
        let pending = h.perform_team(job, &fence, &a).await.unwrap();
        assert_eq!(pending["uncertain"], true);
        assert!(pending.get("notExecuted").is_none());
        let mut tx = h.write(job, &call()).await.unwrap();
        for wrong in [
            json!({"ref":"codex:original"}),
            json!({"ref":"codex:original","teamBindingId":"old-binding"}),
            json!({"ref":"codex:other","teamBindingId":"binding"}),
        ] {
            let reply = json!({"opId":id,"ok":true,"result":wrong});
            assert!(!tx.cli_reply("d", &reply, c).await.unwrap());
            assert_eq!(tx.cli_team_evidence(&a, c).await.unwrap()["uncertain"], true);
        }
        let reply = json!({"opId":id,"ok":true,"result":{
            "ref":"codex:original","teamBindingId":"binding","workbenchId":"forged"}});
        assert!(tx.cli_reply("d", &reply, c).await.unwrap());
        let proof = tx.cli_team_evidence(&a, c).await.unwrap();
        assert_eq!(proof["sessionKey"], key);
        assert_eq!(proof["ref"], "codex:original");
        assert_eq!(proof["teamBindingId"], "binding");
        assert_eq!(proof["workbenchId"], board);
        assert_eq!(tx.cli_board_id(key).await.unwrap(), board);
        tx.commit().await.unwrap();
        assert_eq!(h.reconcile_team(job, &a).await.unwrap(), proof);
        let mut stale = a.clone();
        stale["args"]["team"]["resume"]["bindingId"] = json!("old-binding");
        assert_eq!(h.reconcile_team(job, &stale).await.unwrap()["uncertain"], true);
    })
    .await;
}

#[tokio::test]
async fn resume_rejection_proof_matches_the_original_attempt_and_account() {
    isolated(|db| async move {
        let (h, socket) = setup(&db, RUN).await;
        let job = &h.0.job;
        let c = &h.0.cipher;
        for code in ["conflict", "not_found", "invalid", "busy", "open_elsewhere", "unknown"] {
            let op = json!({"op":"start","id":code,"deviceId":"d","args":{
                "engine":"codex","accountId":"account","cwd":"/src","team":{"runId":"new",
                "resume":{"ref":"codex:original","sourceRunId":"old","bindingId":code,"checkpointAt":77}}}});
            let a = stage(&db, &h, &op).await;
            let mut tx = h.write(job, &call()).await.unwrap();
            let mut directory = json!({"full":false,"seq":2,"removes":[],"upserts":[{
                "engine":"codex","nativeId":"original","accountId":"account","state":"stopped",
                "cwd":"/src","configDir":"","title":"worker","lastActivityAt":77}]});
            tx.cli_directory("d", &directory).await.unwrap();
            let req = Operation {
                source: &format!("team:start:{code}"),
                device: "d",
                actor: "team",
                op: "start",
                args: &a["args"],
                socket,
                timeout: 5000,
                via: None,
            };
            let Reservation::New(id) = tx.cli_reserve(&req, c).await.unwrap() else { panic!() };
            tx.cli_bind_team_effect(&a, Some(&id), None, false).await.unwrap();
            let pending = tx.cli_team_evidence(&a, c).await.unwrap();
            assert_eq!(pending["uncertain"], true);
            assert!(pending.get("notExecuted").is_none());
            let reply = json!({"type":"cli.reply","opId":id,"ok":false,"error":{"code":code}});
            assert!(tx.cli_reply("d", &reply, c).await.unwrap());
            let proof = tx.cli_team_evidence(&a, c).await.unwrap();
            let rejected = matches!(code, "conflict" | "not_found" | "invalid");
            assert_eq!(proof["notExecuted"] == true, rejected);
            if rejected {
                assert_eq!(proof["online"], true);
                assert_eq!(proof["sourceKey"], code);
                assert_eq!(proof["code"], code);
                let mut stale = a.clone();
                stale["args"]["team"]["resume"]["bindingId"] = json!("other");
                assert_eq!(tx.cli_team_evidence(&stale, c).await.unwrap()["uncertain"], true);
            }
            tx.commit().await.unwrap();
            assert_eq!(h.reconcile_team(job, &a).await.unwrap(), proof);
            if rejected {
                {
                    let mut pending = h.write(job, &call()).await.unwrap();
                    let writing = Operation {
                        source: "pending-write",
                        op: "continue",
                        args: &json!({"ref":"codex:original"}),
                        ..req
                    };
                    pending.cli_reserve(&writing, c).await.unwrap();
                    let blocked = pending.cli_team_evidence(&a, c).await.unwrap();
                    assert!(blocked.get("notExecuted").is_none());
                    // Drop the uncommitted competing write before the next check.
                }
                directory["upserts"][0]["state"] = json!("running");
                let mut tx = h.write(job, &call()).await.unwrap();
                tx.cli_directory("d", &directory).await.unwrap();
                assert_ne!(tx.cli_team_evidence(&a, c).await.unwrap()["notExecuted"], true);
                directory["upserts"][0]["state"] = json!("stopped");
                directory["upserts"][0]["accountId"] = json!("other");
                tx.cli_directory("d", &directory).await.unwrap();
                assert_ne!(tx.cli_team_evidence(&a, c).await.unwrap()["notExecuted"], true);
                tx.commit().await.unwrap();
            }
        }
    })
    .await;
}

#[tokio::test]
async fn team_snapshot_includes_device_status_name_platform_catalogs_and_accounts() {
    isolated(|db| async move {
        let (h, socket) = setup(&db, RUN).await;
        let job = &h.0.job;
        {
            let mut links = h.links().unwrap();
            let link = links.get_mut("d").unwrap();
            link.meta.name = "Win PC".into();
            link.meta.platform = "windows".into();
            let hello = core_domain::domains::devices::Hello::parse(
                &json!({"policyVersion":1,"platform":"windows","cliAgents":{
                    "version":1,"engines":["pi","codex"],
                    "terminal":{"name":"herdr-core","version":"1","ready":true},
                    "features":["team","permissions","models","accounts","accountApi","teamResumeV1"]}}),
                false,
                true,
            ).unwrap();
            link.cap = CliAgentsCapability::parse(&hello.cli.unwrap()).unwrap();
        }
        h.update_link_accounts(
            "d",
            &[json!({
                "id": "acc-1",
                "engine": "pi",
                "name": "Work",
                "isDefault": true,
                "team": true,
                "status": "ok",
                "api": {
                    "baseUrl": "https://api.example.com:8443/v1",
                    "model": "pi-pro"
                }
            })],
        );
        h.cache_model_catalog(
            "d",
            socket,
            "pi",
            None,
            &json!({
                "models": [{"id": "pi-1", "label": "Pi One", "efforts": ["low", "high"]}],
                "current": "pi-1"
            }),
        );
        h.cache_model_catalog(
            "d",
            socket,
            "pi",
            Some("acc-1"),
            &json!({
                "models": [{"id": "pi-pro", "label": "Pi Pro"}],
                "current": "pi-pro"
            }),
        );

        let snap = h.team_snapshot(job).unwrap();
        let dev = snap["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == "d")
            .unwrap();
        assert_eq!(dev["status"], "online");
        assert_eq!(dev["online"], true);
        assert_eq!(dev["syncing"], false);
        assert_eq!(dev["name"], "Win PC");
        assert_eq!(dev["platform"], "windows");
        assert_eq!(dev["accountApi"], true);
        assert!(dev["needsUpgrade"].is_null());
        assert_eq!(dev["catalogs"]["pi"]["models"][0]["id"], "pi-1");
        assert_eq!(dev["catalogs"]["pi"]["current"], "pi-1");
        assert_eq!(dev["accounts"][0]["id"], "acc-1");
        assert_eq!(dev["accounts"][0]["apiHost"], "api.example.com:8443");
        assert_eq!(dev["accounts"][0]["model"], "pi-pro");
        assert_eq!(dev["accountCatalogs"]["acc-1"]["models"][0]["id"], "pi-pro");

        let binding_snap = TeamSessions::snapshot(&h, job).unwrap();
        assert_eq!(binding_snap.devices.len(), 1);
        assert_eq!(binding_snap.devices[0]["status"], "online");
        assert_eq!(binding_snap.devices[0]["platform"], "windows");
        assert_eq!(binding_snap.devices[0]["name"], "Win PC");
        assert_eq!(binding_snap.devices[0]["teamResumeV1"], true);

        let mut incoming = IncomingFrames::new(Round::default());
        incoming.round.seq = Some(1);
        let mut previous = None;
        for (seq, binding) in [(2, "first"), (3, "next")] {
            let mut frame = json!({"type":"cli.sessions","full":false,"seq":seq,
                "removes":[],"upserts":[{"engine":"codex","nativeId":"worker","cwd":"/src",
                "configDir":"","state":"idle","liveIn":"nexbot","title":"worker",
                "lastActivityAt":77,"teamBindingId":binding}]});
            h.receive_frame("d", socket, &mut incoming, &mut frame).await.unwrap();
            let current = TeamSessions::snapshot(&h, job).unwrap();
            let key = "d:codex:worker";
            assert_eq!(current.sessions[key]["teamBindingId"], binding);
            assert!(h.links().unwrap()["d"].sessions[key].get("teamBindingId").is_none());
            let generation = current.sessions[key]["sessionGeneration"].clone();
            assert!(generation.is_string());
            assert_ne!(previous.replace(generation.clone()), Some(generation));
        }

        // Missing permissions feature marks the online device as needing upgrade.
        h.links().unwrap().get_mut("d").unwrap().cap.features = Some(vec!["team".into()]);
        let upgraded = h.team_snapshot(job).unwrap();
        assert_eq!(upgraded["devices"][0]["needsUpgrade"], true);
        assert_eq!(upgraded["devices"][0]["teamResumeV1"], false);
    })
    .await;
}
