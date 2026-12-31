use super::*;
use crate::{
    domains::{
        devices::tests::cli_reader_gateway,
        vault::{self as vault_domain, nex::NexSecrets},
    },
    http as web,
};
use axum::{
    body::{Body, to_bytes},
    http::{Request as HttpRequest, StatusCode},
};
use core_domain::{
    access::{Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification},
    domains::{
        cli_environment::calls::{Commands, Request},
        vault::{Identity as VaultIdentity, SessionInfo, Sessions as VaultSessions, VaultKey},
    },
    ports::Authorize,
};
use core_store::postgres::topics;
use tower::ServiceExt;

struct OwnerVerifier(Uuid);
impl GrantVerifier for OwnerVerifier {
    async fn verify(&self, r: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(r.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::User("local-owner".into()),
            Default::default(),
            1,
            Some(Session {
                id: "owner-session".into(),
                version: 1,
            }),
        ))
    }
}

struct OwnerAuth(WorkspaceContext);
impl web::RequestAuth for OwnerAuth {
    fn authorize<'a>(
        &'a self,
        _: RouteId,
        _: &'a axum::http::request::Parts,
        _: &'a Call,
    ) -> Pending<'a, WorkspaceContext> {
        let ctx = self.0.clone();
        Box::pin(async move { Ok(ctx) })
    }
}

struct OkVaultSessions;
impl VaultSessions for OkVaultSessions {
    fn verify<'a>(
        &'a self,
        _: &'a WorkspaceContext,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<SessionInfo>> + Send + 'a>> {
        Box::pin(async {
            Ok(SessionInfo {
                finance: false,
                device: Some("TestMac".into()),
            })
        })
    }
}

pub(super) async fn owner_context(wid: Uuid, method: &str, path: &'static str) -> WorkspaceContext {
    let route = RouteId(path);
    let env = RouteEnvelope {
        version: 1,
        target: Target::Workspace,
        wid,
        route: format!("{method} {path}"),
        session_id: Some("owner-session".into()),
        session_version: Some(1),
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: now_ms() + 30000,
        nonce: "secret-card-test".into(),
    };
    OwnerVerifier(wid)
        .check(
            SignedEnvelope {
                raw: &serde_json::to_vec(&env).unwrap(),
                signature: b"test",
            },
            method,
            route,
            &call(),
        )
        .await
        .unwrap()
}

fn vault_app(h: &Hub, owner: WorkspaceContext, key: VaultKey) -> axum::Router {
    let state = web::AppState::new(
        Default::default(),
        web::Config {
            core_id: "vault-cli-test".into(),
            now: std::time::SystemTime::now,
        },
        h.0.store.clone(),
        Arc::new(OwnerAuth(owner)),
    )
    .with_service(key)
    .with_service(VaultIdentity(Box::new(OkVaultSessions)))
    .with_service(h.clone());
    web::router(&[vault_domain::ROUTES], state)
}

async fn post_vault(app: &axum::Router, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = HttpRequest::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 65536).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

fn collect_events(rx: &mut broadcast::Receiver<Arc<Value>>) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(ev.as_ref().clone());
    }
    out
}

async fn sub_session(
    h: &Hub,
    owner: &WorkspaceContext,
    socket: Uuid,
    ops: &mut mpsc::Receiver<(String, Uuid, Value)>,
) -> Vec<Value> {
    let (frames, _) = tokio::join!(
        stream::stream_input(h, owner, json!({"type": "sub.session", "key": KEY})),
        async {
            loop {
                let (_, target, op) = ops.recv().await.unwrap();
                assert_eq!(target, socket);
                if op["op"] == "read" {
                    let op_id = op["opId"].as_str().unwrap().to_owned();
                    let reply = json!({
                        "type": "cli.reply",
                        "opId": op_id,
                        "ok": true,
                        "result": {"view": op["args"]["view"], "epoch": 1, "items": [], "more": false}
                    });
                    let tx =
                        h.0.queries
                            .lock()
                            .unwrap()
                            .remove(&(socket, op_id))
                            .expect("pending read op");
                    tx.send(reply).unwrap();
                    break;
                }
            }
        }
    );
    frames.unwrap()
}

#[tokio::test]
async fn nex_secret_request_and_reveal_project_and_push_live_until_submit_dismiss_or_reveal() {
    async fn run(db: Database) {
        let (h, _, device, socket) = prepare(&db).await;
        let owner = owner_context(db.wid, "POST", "/api/secret-requests/{id}/submit").await;
        let gateway = cli_reader_gateway(owner.clone());
        h.bind(&gateway).unwrap();

        let router = vault_app(
            &h,
            owner.clone(),
            VaultKey::from_root(&[18; 32], None).unwrap(),
        );
        let nex_key = Arc::new(VaultKey::from_root(&[18; 32], None).unwrap());

        // Exercise both paths:
        // 1) `hub: None` proves `"vault.cli"` notice + `cli.requests` job closes the loop.
        // 2) `hub: Some(h.clone())` proves immediate push before `--wait` or job ticks.
        let nex_via_job = NexSecrets {
            store: h.0.store.clone(),
            key: nex_key.clone(),
            hub: None,
        };
        let nex_direct = NexSecrets {
            store: h.0.store.clone(),
            key: nex_key,
            hub: Some(h.clone()),
        };
        let live = h.lookup(&device, KEY, socket).await.unwrap().unwrap();
        let mut events = h.0.events.subscribe();
        let mut topic_rx = h.0.store.subscribe_topics();

        // Check `cli.requests` job declares `vault.cli` in its wake_topics.
        let req_job = QUEUE_JOBS
            .iter()
            .find(|j| j.name == "cli.requests")
            .unwrap();
        assert!(req_job.matches_topic(topics::VAULT_CLI));

        // 1. Issue fill card via `nex secret request` (job-driven `vault.cli` path).
        let fill_frame = json!({
            "type": "cli.secret.call",
            "ref": "pi:n",
            "command": "request",
            "callId": "fill-1",
            "args": {
                "scene": "SiliconFlow Embedding & Rerank",
                "form": {
                    "fields": [
                        {"key": "api_key", "label": "API Key", "type": "password", "required": true},
                        {"key": "base_url", "label": "Base URL", "type": "url", "required": false}
                    ]
                }
            }
        });
        let mut fill_req = Request::parse("d", &fill_frame).unwrap();
        fill_req.bind_write_check(Arc::new(|| Ok(())));
        let reply = nex_via_job
            .execute(&device, &live, &fill_req, "fill-1", &call())
            .await
            .unwrap();
        let fill_rid = reply.data.as_ref().unwrap()["requestId"]
            .as_str()
            .unwrap()
            .to_owned();
        // Verify commit emitted `vault.cli` topic notice.
        let mut saw_vault_cli = false;
        while let Ok(n) = topic_rx.try_recv() {
            if n.topic == topics::VAULT_CLI {
                saw_vault_cli = true;
            }
        }
        assert!(
            saw_vault_cli,
            "nex secret request must emit vault.cli notice"
        );

        // Consume `vault.cli` via `cli.requests` job and confirm live broadcast without refresh.
        run_requests_job(&h).await.unwrap();
        let pushed = collect_events(&mut events);
        let req_ev = pushed
            .iter()
            .find(|e| e["type"] == "requests" && e["key"] == KEY)
            .expect("live requests push after vault.cli");
        let cards = req_ev["requests"].as_array().unwrap();
        assert_eq!(cards.len(), 1);
        let fill_cli_id = cards[0]["id"].as_str().unwrap().to_owned();
        assert!(fill_cli_id.starts_with("sec-req-"));
        assert_eq!(cards[0]["key"], KEY);
        assert_eq!(cards[0]["kind"], "secret-fill");
        assert_eq!(cards[0]["tool"], "nexbot:secret:fill");
        assert_eq!(cards[0]["summary"], "SiliconFlow Embedding & Rerank");
        assert!(cards[0]["createdAt"].is_i64());
        assert_eq!(cards[0]["expiresAt"], cards[0]["secret"]["expiresAt"]);
        assert_eq!(cards[0]["secret"]["requestId"], fill_rid);
        assert_eq!(cards[0]["secret"]["kind"], "fill");
        assert_eq!(
            cards[0]["secret"]["scene"],
            "SiliconFlow Embedding & Rerank"
        );
        assert_eq!(cards[0]["secret"]["status"], "pending");
        assert_eq!(cards[0]["secret"]["update"], false);
        assert!(cards[0]["secret"].get("itemId").is_none());
        assert_eq!(
            cards[0]["secret"]["form"]["fields"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // Verify `/api/cli-agents` full snapshot, `/api/cli-agents/requests`, and stream `sub.list` & `sub.session`.
        let snapshot = h.query(&owner, "", json!({}), &call()).await.unwrap();
        assert_eq!(snapshot["requests"].as_array().unwrap().len(), 1);
        assert_eq!(snapshot["requests"][0]["id"], fill_cli_id);
        assert_eq!(snapshot["requests"][0]["kind"], "secret-fill");
        assert_eq!(snapshot["requests"][0]["secret"]["requestId"], fill_rid);

        let by_key = h
            .query(&owner, "requests", json!({"key": KEY}), &call())
            .await
            .unwrap();
        assert_eq!(by_key["requests"], snapshot["requests"]);

        let list_frames = stream::stream_input(&h, &owner, json!({"type": "sub.list"}))
            .await
            .unwrap();
        let list_req = list_frames
            .iter()
            .find(|f| f["type"] == "requests" && f["key"] == KEY)
            .expect("sub.list includes secret-fill card");
        assert_eq!(list_req["requests"][0]["id"], fill_cli_id);
        assert_eq!(list_req["requests"][0]["kind"], "secret-fill");
        let list_summary = list_frames
            .iter()
            .find(|f| f["type"] == "summary")
            .expect("sub.list includes summary");
        assert_eq!(list_summary["waiting"], 1);

        let (out, mut ops) = mpsc::channel(8);
        h.0.test_frames.set(out).unwrap();
        let session_frames = sub_session(&h, &owner, socket, &mut ops).await;
        let session_req = session_frames
            .iter()
            .find(|f| f["type"] == "requests" && f["key"] == KEY)
            .expect("sub.session includes secret-fill card");
        assert_eq!(session_req["requests"][0]["id"], fill_cli_id);

        // 2. Submit via HTTP `POST /api/secret-requests/{id}/submit`:
        //    card disappears immediately, broadcasts `request.resolved` + `requests([])`,
        //    and queues a CLI wakeup in `app.vault_wakeups`.
        let (status, body) = post_vault(
            &router,
            &format!("/api/secret-requests/{fill_rid}/submit"),
            json!({"values": {"api_key": "sk-fixture-secret-value"}}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "submit response: {body}");
        assert_eq!(body["ok"], true);
        let item_id = body["itemId"].as_str().unwrap().to_owned();

        let after_submit = collect_events(&mut events);
        let resolved_idx = after_submit
            .iter()
            .position(|e| {
                e["type"] == "request.resolved"
                    && e["key"] == KEY
                    && e["id"] == fill_cli_id
                    && e["by"] == "nexbot"
            })
            .expect("submit emits request.resolved");
        let requests_idx = after_submit
            .iter()
            .position(|e| {
                e["type"] == "requests"
                    && e["key"] == KEY
                    && e["requests"].as_array().is_some_and(Vec::is_empty)
            })
            .expect("submit emits empty requests");
        assert!(resolved_idx < requests_idx);

        // Running `cli.requests` afterwards must NOT emit duplicate resolved events.
        run_requests_job(&h).await.unwrap();
        assert!(collect_events(&mut events).is_empty());

        let snapshot_after = h.query(&owner, "", json!({}), &call()).await.unwrap();
        assert!(snapshot_after["requests"].as_array().unwrap().is_empty());

        // Verify durable CLI wakeup row exists and carries expected target/content.
        let wake_row: (String, String, String, String) = sqlx::query_as(
            "SELECT target_kind, target_id, content, status FROM app.vault_wakeups WHERE wid=$1 AND request_id=$2",
        )
        .bind(db.wid)
        .bind(&fill_rid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(wake_row.0, "cli");
        assert_eq!(wake_row.1, KEY);
        assert!(wake_row.2.contains(&item_id));
        assert!(!wake_row.2.contains("sk-fixture-secret-value"));
        assert_eq!(wake_row.3, "pending");

        // 3. Issue an update fill card via `nex_direct` (`hub: Some`), confirm immediate push
        //    with `update: true` + `itemId`, then dismiss via HTTP `/dismiss`.
        let update_frame = json!({
            "type": "cli.secret.call",
            "ref": "pi:n",
            "command": "request",
            "callId": "fill-update",
            "args": {
                "itemId": item_id,
                "scene": "SiliconFlow Embedding & Rerank"
            }
        });
        let mut update_req = Request::parse("d", &update_frame).unwrap();
        update_req.bind_write_check(Arc::new(|| Ok(())));
        let update_reply = nex_direct
            .execute(&device, &live, &update_req, "fill-update", &call())
            .await
            .unwrap();
        let update_rid = update_reply.data.as_ref().unwrap()["requestId"]
            .as_str()
            .unwrap()
            .to_owned();
        let update_events = collect_events(&mut events);
        let update_push = update_events
            .iter()
            .find(|e| e["type"] == "requests" && e["key"] == KEY)
            .expect("immediate requests push on nex_direct");
        let update_cli_id = update_push["requests"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(update_push["requests"][0]["kind"], "secret-fill");
        assert_eq!(update_push["requests"][0]["secret"]["update"], true);
        assert_eq!(update_push["requests"][0]["secret"]["itemId"], item_id);

        let (status, body) = post_vault(
            &router,
            &format!("/api/secret-requests/{update_rid}/dismiss"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "dismiss response: {body}");
        let after_dismiss = collect_events(&mut events);
        assert!(after_dismiss.iter().any(|e| {
            e["type"] == "request.resolved"
                && e["key"] == KEY
                && e["id"] == update_cli_id
                && e["by"] == "nexbot"
        }));
        assert!(after_dismiss.iter().any(|e| {
            e["type"] == "requests"
                && e["key"] == KEY
                && e["requests"].as_array().is_some_and(Vec::is_empty)
        }));
        assert!(
            h.query(&owner, "requests", json!({"key": KEY}), &call())
                .await
                .unwrap()["requests"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        // 4. Issue a reveal card via `nex secret reveal` -> verify `secret-reveal` projection
        //    in snapshot & stream & live push -> reveal via HTTP `/reveal` -> emits `request.resolved`
        //    before `requests([])` and removes from pending list.
        let reveal_frame = json!({
            "type": "cli.secret.call",
            "ref": "pi:n",
            "command": "reveal",
            "callId": "reveal-1",
            "args": {"itemId": item_id}
        });
        let mut reveal_req = Request::parse("d", &reveal_frame).unwrap();
        reveal_req.bind_write_check(Arc::new(|| Ok(())));
        let reveal_reply = nex_direct
            .execute(&device, &live, &reveal_req, "reveal-1", &call())
            .await
            .unwrap();
        let reveal_rid = reveal_reply.data.as_ref().unwrap()["requestId"]
            .as_str()
            .unwrap()
            .to_owned();

        let reveal_events = collect_events(&mut events);
        let reveal_push = reveal_events
            .iter()
            .find(|e| e["type"] == "requests" && e["key"] == KEY)
            .expect("live push on reveal");
        let reveal_cli_id = reveal_push["requests"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(reveal_push["requests"][0]["kind"], "secret-reveal");
        assert_eq!(reveal_push["requests"][0]["tool"], "nexbot:secret:reveal");
        assert_eq!(
            reveal_push["requests"][0]["summary"],
            "SiliconFlow Embedding & Rerank"
        );
        assert_eq!(
            reveal_push["requests"][0]["secret"]["requestId"],
            reveal_rid
        );
        assert_eq!(reveal_push["requests"][0]["secret"]["kind"], "reveal");
        assert_eq!(reveal_push["requests"][0]["secret"]["itemId"], item_id);
        assert_eq!(reveal_push["requests"][0]["secret"]["update"], false);
        assert_eq!(reveal_push["requests"][0]["secret"]["status"], "pending");

        let stream_reveal = sub_session(&h, &owner, socket, &mut ops).await;
        let stream_req = stream_reveal
            .iter()
            .find(|f| f["type"] == "requests" && f["key"] == KEY)
            .unwrap();
        assert_eq!(stream_req["requests"][0]["kind"], "secret-reveal");
        assert_eq!(stream_req["requests"][0]["id"], reveal_cli_id);

        let (status, body) = post_vault(
            &router,
            &format!("/api/secret-requests/{reveal_rid}/reveal"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "reveal response: {body}");
        assert_eq!(body["values"]["api_key"], "sk-fixture-secret-value");
        assert_eq!(body["ttlMs"], 30000);

        let after_reveal = collect_events(&mut events);
        let r_idx = after_reveal
            .iter()
            .position(|e| {
                e["type"] == "request.resolved"
                    && e["key"] == KEY
                    && e["id"] == reveal_cli_id
                    && e["by"] == "nexbot"
            })
            .expect("reveal emits request.resolved");
        let l_idx = after_reveal
            .iter()
            .position(|e| {
                e["type"] == "requests"
                    && e["key"] == KEY
                    && e["requests"].as_array().is_some_and(Vec::is_empty)
            })
            .expect("reveal emits empty requests");
        assert!(r_idx < l_idx);
        assert!(
            h.query(&owner, "", json!({}), &call()).await.unwrap()["requests"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
    isolated(run).await;
}

#[tokio::test]
async fn vault_cli_supersede_and_expire_update_hub_requests_cleanly() {
    async fn run(db: Database) {
        let (h, _, device, socket) = prepare(&db).await;
        let vault_key = VaultKey::from_root(&[18; 32], None).unwrap();
        let nex = NexSecrets {
            store: h.0.store.clone(),
            key: Arc::new(vault_key),
            hub: None,
        };
        let live = h.lookup(&device, KEY, socket).await.unwrap().unwrap();
        let mut events = h.0.events.subscribe();

        let make_frame = |call_id: &str| {
            json!({
                "type": "cli.secret.call",
                "ref": "pi:n",
                "command": "request",
                "callId": call_id,
                "args": {
                    "scene": "Reusable Scene",
                    "form": {"fields": [{"key": "token", "label": "Token", "type": "password"}]}
                }
            })
        };

        // First fill card.
        let frame1 = make_frame("sup-1");
        let mut req1 = Request::parse("d", &frame1).unwrap();
        req1.bind_write_check(Arc::new(|| Ok(())));
        nex.execute(&device, &live, &req1, "sup-1", &call())
            .await
            .unwrap();
        run_requests_job(&h).await.unwrap();
        let ev1 = collect_events(&mut events);
        let first_cli_id =
            ev1.iter().find(|e| e["type"] == "requests").unwrap()["requests"][0]["id"]
                .as_str()
                .unwrap()
                .to_owned();

        // Second fill card for the same scene supersedes the first: `requests` replaces it
        // cleanly without emitting a spurious `request.resolved`.
        let frame2 = make_frame("sup-2");
        let mut req2 = Request::parse("d", &frame2).unwrap();
        req2.bind_write_check(Arc::new(|| Ok(())));
        let rep2 = nex
            .execute(&device, &live, &req2, "sup-2", &call())
            .await
            .unwrap();
        let second_rid = rep2.data.as_ref().unwrap()["requestId"]
            .as_str()
            .unwrap()
            .to_owned();
        run_requests_job(&h).await.unwrap();
        let ev2 = collect_events(&mut events);
        assert!(
            !ev2.iter().any(|e| e["type"] == "request.resolved"),
            "superseded card should be replaced via requests without request.resolved: {ev2:?}"
        );
        let req_ev2 = ev2
            .iter()
            .find(|e| e["type"] == "requests" && e["key"] == KEY)
            .expect("replacement requests push");
        let cards2 = req_ev2["requests"].as_array().unwrap();
        assert_eq!(cards2.len(), 1);
        let second_cli_id = cards2[0]["id"].as_str().unwrap().to_owned();
        assert_ne!(second_cli_id, first_cli_id);

        // Expire the second card in PG and run `cli.requests` job:
        // marks status='expired' and broadcasts `request.resolved(by="timeout")` + `requests([])`.
        let fence = h.0.job.claim(&h.0.store, &call()).await.unwrap();
        db.seed(
            &h.0.store,
            &h.0.job,
            &fence,
            &format!(
                "UPDATE app.vault_requests SET expires_at=1 WHERE wid=app.current_wid() AND id='{second_rid}'"
            ),
        )
        .await;
        run_requests_job(&h).await.unwrap();
        let ev3 = collect_events(&mut events);
        assert!(ev3.iter().any(|e| {
            e["type"] == "request.resolved"
                && e["key"] == KEY
                && e["id"] == second_cli_id
                && e["by"] == "timeout"
        }));
        assert!(ev3.iter().any(|e| {
            e["type"] == "requests"
                && e["key"] == KEY
                && e["requests"].as_array().is_some_and(Vec::is_empty)
        }));
        let status: String =
            sqlx::query_scalar("SELECT status FROM app.vault_requests WHERE wid=$1 AND id=$2")
                .bind(db.wid)
                .bind(&second_rid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(status, "expired");
    }
    isolated(run).await;
}
