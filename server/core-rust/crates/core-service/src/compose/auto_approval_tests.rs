use super::*;
use crate::http::jobs::{Phase, Run};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::Request,
    routing::post,
};
use core_domain::access::WriteFence;
use core_store::{
    Store,
    postgres::fixture::{Database, call, isolated},
};
use domains::todos::tests::Auth;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;
const URL: &str = "/api/cli-agents/auto-approval";

async fn settings(app: &Router, who: &str, version: i64, enabled: bool, status: u16) -> Value {
    let r = Request::put(URL)
        .header("authorization", who)
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"enabled":enabled,"selection":null,"version":version,"script":"only read"})
                .to_string(),
        ))
        .unwrap();
    let reply = app.clone().oneshot(r).await.unwrap();
    assert_eq!(reply.status().as_u16(), status);
    serde_json::from_slice(&to_bytes(reply.into_body(), 65536).await.unwrap()).unwrap()
}

async fn run_job(state: &http::AppState, ctx: &WorkspaceContext, f: &WriteFence, phase: Phase) {
    let registry = jobs(false);
    let mut candidates = registry
        .iter()
        .flat_map(|group| group.iter())
        .filter(|j| j.name == core_domain::domains::approvals::REVIEW);
    let job = candidates.next().unwrap();
    assert!(candidates.next().is_none());
    (job.run)(Run {
        state: state.clone(),
        context: ctx.clone(),
        fence: f.clone(),
        phase,
        stop: Default::default(),
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn put_to_real_queue_rechecks_live_card_and_never_resends_unknown() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let (ctx, mut workspace) = tools::fixture_workspace(store.clone(), db.wid).await;
        let registry = Arc::new(tools::Registry::new().unwrap());
        workspace.tools = registry.clone();
        let f = ctx.claim(&store, &call()).await.unwrap();
        let root = [7; 32];
        let cipher = Arc::new(WorkspaceCipher::from_root(&root, None).unwrap());
        workspace.cipher = cipher.clone();
        workspace.vault = Arc::new(VaultKey::from_root(&root, None).unwrap());
        let secret = cipher.encrypt("synthetic-test-key").unwrap();
        let key = || Key::new(&random::<32>().unwrap()).unwrap();
        let auth = Arc::new(WorkspaceAuth {
            store: store.clone(),
            wid: db.wid,
            epoch: 1,
            incoming: key(),
            outgoing: key(),
            endpoint: EdgeEndpoint::Loopback("127.0.0.1:1".parse().unwrap()),
        });
        let delivery = Arc::new(cli::Delivery::default());
        let hub = Hub::new(store.clone(), ctx.clone(), cipher.clone(), delivery.clone()).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let hit = calls.clone();
        let h = hub.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let model=Router::new().route("/v1/chat/completions",post(move |Json(body):Json<Value>|{
                let n=hit.fetch_add(1,Ordering::SeqCst);
                if n==0 {h.change_review_session();}
                async move{
                    assert!(body.get("tools").is_none());
                    let sent=body["messages"][1]["content"].as_str().unwrap();
                    assert!(sent.contains(if n<3 {"git status"} else {"skill.delete"}));
                    assert!(!sent.contains("desktop-owner"));
                    if n==1 {return (axum::http::StatusCode::BAD_GATEWAY,Json(json!({})))}
                    (axum::http::StatusCode::OK,Json(json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant",
                        "content":json!({"decision":"allow","reason":"read only"}).to_string()}}],"usage":{"prompt_tokens":10,"completion_tokens":3}})))
                }
            }));
            axum::serve(listener, model).await.unwrap()
        });
        let socket = Uuid::new_v4();
        db.seed(&store,&ctx,&f,&format!("INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
          INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
          INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
          INSERT INTO app.secrets(wid,id,ciphertext) VALUES(app.current_wid(),'k','{secret}');
          INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,enabled,is_default,sort_order)
          VALUES(app.current_wid(),'default','personal','local-owner','Test','openai','{url}','k','fixture','active',1,true,true,1);
          INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
          VALUES(app.current_wid(),'d','personal','local-owner','test','linux','1','bound','[]',1,1,'{socket}');")).await;
        let mut frames = hub.attach_review_fixture(socket).await;
        let state = http::AppState::new(
            Default::default(),
            http::Config {
                core_id: "test".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            Arc::new(Auth(db.wid)),
        )
        .with_service(WorkspaceCipher::from_root(&root, None).unwrap())
        .with_service(VaultKey::from_root(&root, None).unwrap())
        .with_service(Execution(Box::new(workspace.bridge())))
        .with_service(hub.clone())
        .with_unavailable(unavailable());
        let state = Arc::new(install(state, auth, ctx.clone(), Network::Local).unwrap());
        registry.bind_reviews(&state).unwrap();
        delivery.bind(&state).unwrap();
        let app = crate::router((*state).clone());
        run_job(&state, &ctx, &f, Phase::Recover).await;
        settings(&app, "member", 0, true, 403).await;
        assert_eq!(
            settings(&app, "owner", 0, true, 200).await["available"],
            true
        );
        settings(&app, "owner", 0, true, 409).await;
        hub.review_fixture_card(socket, "manual", "request_user_input")
            .await;
        hub.review_fixture_card(socket, "version", "shell").await;
        settings(&app, "owner", 1, false, 200).await;
        settings(&app, "owner", 2, true, 200).await;
        run_job(&state, &ctx, &f, Phase::Tick).await;
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        for (index, id) in ["rotated", "unknown", "valid"].into_iter().enumerate() {
            hub.review_fixture_card(socket, id, "shell").await;
            run_job(&state, &ctx, &f, Phase::Tick).await;
            assert_eq!(calls.load(Ordering::SeqCst), index + 1);
            if id != "valid" {
                assert!(frames.try_recv().is_err());
            }
        }
        let (_, generation, frame) = frames.try_recv().expect("one confirmed answer");
        assert_eq!(generation, socket);
        assert_eq!(frame["op"], "answer");
        assert_eq!(frame["args"], json!({"id":"valid","decision":"allow"}));
        run_job(&state, &ctx, &f, Phase::Recover).await;
        assert!(frames.try_recv().is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        let statuses: Vec<String> = sqlx::query_scalar(
            "SELECT status FROM app.auto_approval_usage WHERE wid=$1 ORDER BY created_at",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(statuses, ["succeeded", "unknown", "succeeded"]);
        let mut read = store.read(&ctx).await.unwrap();
        let visible = read.cli_requests(None, &cipher).await.unwrap();
        for id in ["manual", "version", "rotated", "unknown"] {
            assert!(visible.iter().any(|r| r["id"] == id));
        }
        drop(read);
        bot_reviews(&db, &ctx, &f, &store, &workspace, &state, &calls).await;
        server.abort();
    }
    isolated(scenario).await
}

async fn bot_reviews(
    db: &Database,
    ctx: &WorkspaceContext,
    f: &WriteFence,
    store: &PgStore,
    workspace: &core_store::domains::runtime::bridge::Workspace,
    state: &http::AppState,
    calls: &AtomicUsize,
) {
    use core_domain::{
        domains::runtime::Dependencies,
        legacy_digest::{canonical, hash},
    };
    use core_store::WriteTx;
    db.seed(store,ctx,f,"INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,version)
        VALUES(app.current_wid(),'desktop-owner','personal','local-owner','local',9007199254740991,1);
        INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');
        INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version)
        VALUES(app.current_wid(),'b','personal','local-owner','{}','ask',1);
        INSERT INTO app.personal_connectors(wid,id,name,url,transport,kind,created_at)
        VALUES(app.current_wid(),'f','feishu','','http','feishu',1);
        INSERT INTO app.personal_feishu_apps(wid,connector_id,app_id,brand,owner_open_id,app_secret,bot_id,created_at)
        VALUES(app.current_wid(),'f','app','feishu','owner','enc','b',1);
        INSERT INTO app.feishu_destinations(wid,app_id,chat_id,chat_type,actor_open_id,enabled)
        VALUES(app.current_wid(),'app','chat','p2p','owner',1);").await;
    for name in ["ok", "revoked"] {
        let args = json!({"action":"skill.delete","skillId":"skill"});
        let env = canonical(
            &json!({"version":1,"callId":name,"botId":"b","taskId":name,"capability":"skill.delete","targetId":"skill","arguments":args}),
        );
        let digest = hash(&env);
        let snapshot = json!({"policyVersion":1,"modeVersion":0,"resourceVersion":0,"channel":"feishu",
            "public":false,"requireApproval":true,"vaultVersions":{},"secretOriginMismatch":false,"rememberDisabled":false});
        db.seed(store,ctx,f,&format!("INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
             VALUES(app.current_wid(),'{name}','b','local-owner','open');
             INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
             VALUES(app.current_wid(),'{name}','personal','local-owner','{name}','b','{name}','1','1','active',1);
             INSERT INTO app.tasks(wid,id,workspace_id,bot_id,owner_user_id,conversation_id,authorized_session_id,status,created_at,deadline_at)
             VALUES(app.current_wid(),'{name}','personal','b','local-owner','{name}','desktop-owner','awaiting_approval',1,9007199254740991);
             INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key)
             VALUES(app.current_wid(),'{name}','b','owner','owner-task:{name}');
             INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
             VALUES(app.current_wid(),'{name}','{name}','personal','local-owner','{name}','b','{name}',1,'worker','default',1,'fixture','active',1);
             INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,authorization_snapshot_json,created_at)
             VALUES(app.current_wid(),'{name}','{name}','{name}','personal','local-owner','{name}','b','{name}','entry','{name}','skill.delete','1','connector','skill','{args}','{env}','{digest}','awaiting_approval','{snapshot}',2);
             INSERT INTO app.personal_feishu_messages(wid,message_id,app_id,chat_id,chat_type,sender_open_id,created_at,state,task_id,conversation_id)
             VALUES(app.current_wid(),'{name}','app','chat','p2p','owner',1,'routed','{name}','{name}');")).await;
        let mut tx = store.write(ctx, f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let operation = tx.operation(name).await.unwrap();
        workspace.approval(&mut tx, &operation).await.unwrap();
        tx.commit().await.unwrap();
        let pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.approval_reviews WHERE wid=$1 AND source='NexBot'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(pending, 1);
        if name == "revoked" {
            db.seed(
                store,
                ctx,
                f,
                "UPDATE app.user_sessions SET revoked_at=3 WHERE id='desktop-owner'",
            )
            .await;
        }
        run_job(state, ctx, f, Phase::Tick).await;
        let status: String =
            sqlx::query_scalar("SELECT status FROM app.approvals WHERE wid=$1 AND tool_call_id=$2")
                .bind(db.wid)
                .bind(name)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(status, if name == "ok" { "approved" } else { "pending" });
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }
}
