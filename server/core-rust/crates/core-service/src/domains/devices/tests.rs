use super::*;
use core_domain::{
    access::{Grant, GrantVerifier, SignedEnvelope, Verification},
    domains::sync_push::Pending,
    ports::Authorize,
};
use core_store::{
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};
use core_wire::{
    domains::devices::Outstanding,
    internal::{RouteEnvelope, RouteTarget, Target},
};
use futures_util::{SinkExt, StreamExt};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio_tungstenite::tungstenite::{Message as Wire, client::IntoClientRequest};
fn owner() -> Owner {
    Owner {
        workspace: "w".into(),
        user: "u".into(),
        core: "personal".into(),
        public_core: "public".into(),
        host: None,
        nex_user: None,
    }
}
struct Fixture {
    ctx: WorkspaceContext,
    device: String,
    count: AtomicUsize,
}
impl GrantVerifier for Fixture {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.ctx.wid(),
                target: Target::Workspace,
            },
            Principal::Device(self.device.clone()),
            Default::default(),
            1,
            None,
        ))
    }
}
impl http::RequestAuth for Fixture {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        _: &'a axum::http::request::Parts,
        c: &'a Call,
    ) -> Pending<'a, WorkspaceContext> {
        Box::pin(async move {
            if route.0 != "/dcp/v1/connect" {
                return Ok(self.ctx.clone());
            }
            let request = RouteEnvelope {
                version: 1,
                target: Target::Workspace,
                wid: self.ctx.wid(),
                route: format!("GET {}", route.0),
                session_id: None,
                session_version: None,
                cut_epoch: 1,
                request_id: Uuid::new_v4(),
                deadline: now_ms() + 10000,
                nonce: "fixture".into(),
            };
            self.check(
                SignedEnvelope {
                    raw: &serde_json::to_vec(&request).unwrap(),
                    signature: b"test",
                },
                "GET",
                route,
                c,
            )
            .await
        })
    }
}
impl Runtime<PgWrite> for Fixture {
    fn task_label<'a>(&'a self, _: &'a mut PgWrite, id: &'a str) -> Pending<'a, String> {
        Box::pin(async move { Ok(id.into()) })
    }
    fn prepare<'a>(&'a self, _: &'a mut PgWrite, id: &'a str) -> Pending<'a, Operation> {
        Box::pin(async move {
            Ok(Operation {
                id: id.into(),
                device: self.device.clone(),
                task: "task".into(),
                bot: "b".into(),
                conversation: "c".into(),
                tool: "device.info".into(),
                envelope: "{}".into(),
                digest: hash("{}"),
                policy: 1,
                args: json!({}),
                phone_allowed: true,
                running: true,
                secret: None,
            })
        })
    }
    fn masked<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, v: Value) -> Pending<'a, Value> {
        Box::pin(async move { Ok(v) })
    }
    fn settle<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a ReceiptProof<'a>,
        _: &'a Value,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            self.count.fetch_add(1, Ordering::SeqCst);
            Ok(false)
        })
    }
    fn unknown<'a>(&'a self, _: &'a mut PgWrite, ids: &'a [String]) -> Pending<'a, ()> {
        Box::pin(async move {
            assert!(!ids.is_empty());
            if ids.iter().any(|id| id == "defer") {
                return Err(CoreError::Conflict);
            }
            Ok(())
        })
    }
    fn retired<'a>(&'a self, _: &'a mut PgWrite, _: &'a ReceiptProof<'a>) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
}
impl Identity for Fixture {
    fn owner<'a>(&'a self, ctx: &'a WorkspaceContext, _: &'a Call) -> Pending<'a, Login> {
        Box::pin(async move {
            session(ctx)?;
            Ok(Login::default())
        })
    }
    fn phone_active<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        id: &'a str,
        _: &'a Call,
    ) -> Pending<'a, bool> {
        Box::pin(async move { Ok(id == "fixture") })
    }
}
impl AuxiliaryPort for Fixture {
    fn perform<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: Auxiliary,
        _: &'a Call,
    ) -> Pending<'a, Value> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}
impl Views<PgRead> for Fixture {
    fn preview<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Preview> {
        Box::pin(async move {
            Ok(Preview {
                device: Some(self.device.clone()),
                name: None,
                platform: Some("linux".into()),
                steps: vec![
                    json!({"type":"step","callId":"op","text":"fixture","status":"done","at":1,"pointer":{"x":0.25,"y":0.5}}),
                ],
                calls: vec!["op".into()],
                ended: None,
            })
        })
    }
    fn hold<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: &'a str,
        _: Option<&'a str>,
        _: f64,
        _: f64,
    ) -> Pending<'a, Value> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}
use core_wire::domains::devices::{DeviceStatus, WakeInfo, WakeState};
impl WakePort<PgRead> for Fixture {
    fn info<'a>(
        &'a self,
        _: &'a mut PgRead,
        ids: &'a [String],
    ) -> Pending<'a, HashMap<String, WakeInfo>> {
        Box::pin(async move {
            Ok(ids
                .iter()
                .filter(|s| **s == self.device)
                .map(|s| {
                    (
                        s.clone(),
                        WakeInfo {
                            wakeable: true,
                            wake_state: WakeState::Idle,
                            wake_error: None,
                        },
                    )
                })
                .collect())
        })
    }
    fn request<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        key: &'a str,
        id: &'a str,
        _: &'a Call,
    ) -> Pending<'a, WakeAck> {
        Box::pin(async move {
            assert_eq!(id, self.device);
            self.count.fetch_add(1, Ordering::SeqCst);
            if key.contains(":unknown") {
                return Err(CoreError::UnknownEffect);
            }
            if key.contains(":cooldown") {
                return Ok(WakeAck::Rejected("唤醒冷却中，请稍后重试".into()));
            }
            Ok(WakeAck::Accepted)
        })
    }
}
impl Updates for Fixture {
    fn offer<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: bool,
        _: &'a Call,
    ) -> Pending<'a, Option<Release>> {
        Box::pin(async {
            Ok(Some(Release {
                version: "2.0.0".into(),
                available: true,
                published: None,
                notes: None,
            }))
        })
    }
}
const SEED: &str = "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())";
#[tokio::test]
async fn phone_and_linux_credentials() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        assert!(db.other.read(&ctx).await.is_err());
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let code = tx.pairing_code("box").await.unwrap();
        let pair = tx
            .pair_device(&owner(), "phone", Some("fixture"), "android", None, &[])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let link = store
            .read(&ctx)
            .await
            .unwrap()
            .device_token(&pair.token)
            .await
            .unwrap();
        let consume = || async {
            let mut tx = store.write(&ctx, &f).await.unwrap();
            tx.attach_device(&link).await?;
            tx.commit().await.map(|_| ())
        };
        let (a, b) = tokio::join!(consume(), consume());
        assert_ne!(a.is_ok(), b.is_ok());
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .device_token(&pair.token)
                .await
                .is_err()
        );
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let linux = tx.claim_linux(&owner(), &code).await.unwrap();
        assert_eq!(linux.core_id.as_deref(), Some("public"));
        assert!(tx.claim_linux(&owner(), &code).await.is_err());
        let binding = tx
            .device_binding(
                &owner(),
                &linux.device_id,
                Some("wrong"),
                "fixture",
                &Login::default(),
            )
            .await
            .unwrap();
        assert!(binding["credentialId"].is_null());
        assert_eq!(
            tx.revoke_device(&owner(), &linux.device_id, &json!({"selfRevoke":true}))
                .await
                .unwrap(),
            Some("proof_required")
        );
        assert_eq!(
            tx.revoke_device(
                &owner(),
                &linux.device_id,
                &json!({"expectedCredentialId":"old"})
            )
            .await
            .unwrap(),
            Some("credential_mismatch")
        );
        assert!(tx.device_token(&linux.token).await.is_ok());
        tx.commit().await.unwrap();
    }
    isolated(run).await
}
fn hello() -> Value {
    json!({"type":"hello","policyVersion":1,"platform":"linux","computer":true,"computerPreview":true,"computerPreviewVersion":1,"identity":{"supported":["device.info","device.computer"]}})
}
#[test]
fn round_waits_for_proofs_and_cli() {
    let mut round = Round::new(
        (0..101)
            .map(|i| Outstanding {
                id: i.to_string(),
                argument_hash: "hash".into(),
                task_status: "running".into(),
                operation: None,
            })
            .collect(),
    );
    let page = round.page().remove(0);
    assert_eq!(page["calls"].as_array().unwrap().len(), 100);
    let done =
        json!({"type":"reconcile.page.done","syncRoundId":round.id,"batchId":page["batchId"]});
    assert!(round.observe(&done).is_empty());
    for i in 0..99 {
        assert!(
            round
                .observe(&json!({"type":"unknown","callId":i.to_string()}))
                .is_empty()
        )
    }
    let last = round
        .observe(&json!({"type":"result","callId":"99"}))
        .remove(0);
    assert!(round.observe(&done).is_empty());
    round
        .observe(&json!({"type":"dcp.sync.done","syncRoundId":round.id,"batchId":last["batchId"]}));
    round.observe(&json!({"type":"unknown","callId":"100"}));
    assert!(!round.synced);
    assert_eq!(
        round.observe(&json!({"type":"cli.synced","syncRoundId":round.id}))[0]["type"],
        "synced"
    );
    assert!(Hello::parse(&hello(), true, true).is_err());
    let phone = Hello::parse(
        &json!({"platform":"android","phone":true,"policyVersion":2,"computer":true,"exec":true}),
        true,
        true,
    )
    .unwrap();
    assert_eq!(phone.capabilities, ["device.info", "device.phone"]);
}
#[tokio::test]
async fn lost_ack_restart_and_late_receipt() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let pair = tx
            .pair_device(&owner(), "laptop", None, "windows", None, &[])
            .await
            .unwrap();
        let fixture = Fixture {
            ctx: ctx.clone(),
            device: pair.device_id.clone(),
            count: AtomicUsize::new(0),
        };
        let link = tx.device_token(&pair.token).await.unwrap();
        tx.attach_device(&link).await.unwrap();
        tx.device_hello(&link, &Hello::parse(&hello(), false, false).unwrap())
            .await
            .unwrap();
        let op = fixture.prepare(&mut tx, "op").await.unwrap();
        let key = tx
            .device_intent("device.call", "op", &link.device)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let a = tx.device_claim(&key).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.begin_device_call(&link, &a, &op, &HashSet::new())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE boot IS NOT NULL").execute(&db.admin).await.unwrap();
        let next = db.fresh_store().await;
        let new = ctx.claim(&next, &call()).await.unwrap();
        let mut tx = next.write(&ctx, &new).await.unwrap();
        tx.sweep_devices(true, &fixture).await.unwrap();
        let fresh = tx.device_token(&pair.token).await.unwrap();
        tx.attach_device(&fresh).await.unwrap();
        assert!(tx.guard_connection(&link).await.is_err());
        assert!(!tx.device_disconnect(&link).await.unwrap());
        assert!(matches!(
            tx.device_effect(&link.device, "op").await.unwrap(),
            Some(EffectState::Unknown)
        ));
        assert_eq!(
            tx.device_reconcile(&fresh, &fixture).await.unwrap().len(),
            1
        );
        let proof = ReceiptProof {
            id: "op",
            device: &pair.device_id,
            digest: &op.digest,
            wire_hash: &hash("{}"),
            failed: false,
        };
        assert!(
            tx.accept_device_result(&link, &proof, json!({}), &fixture)
                .await
                .is_err()
        );
        tx.accept_device_result(&fresh, &proof, json!({}), &fixture)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = next.write(&ctx, &new).await.unwrap();
        tx.accept_device_result(&fresh, &proof, json!({}), &fixture)
            .await
            .unwrap();
        assert!(tx.device_claim(&key).await.is_err());
        assert_eq!(fixture.count.load(Ordering::SeqCst), 1);
        assert!(matches!(
            tx.device_effect(&fresh.device, "op").await.unwrap(),
            Some(EffectState::Sent)
        ));
    }
    isolated(run).await
}
type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
async fn receive(client: &mut Client) -> Wire {
    timeout(Duration::from_secs(5), client.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}
async fn json_frame(client: &mut Client) -> Value {
    serde_json::from_str(receive(client).await.to_text().unwrap()).unwrap()
}
#[tokio::test]
async fn loopback_call_and_read_only_preview() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let pair = tx
            .pair_device(&owner(), "linux", None, "linux", None, &[])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let s = Arc::new(Fixture {
            ctx: ctx.clone(),
            device: pair.device_id.clone(),
            count: AtomicUsize::new(0),
        });
        let ports = Ports {
            identity: s.clone(),
            runtime: s.clone(),
            views: s.clone(),
            wake: s.clone(),
            auxiliary: s.clone(),
            updates: s.clone(),
            cli: None,
        };
        let stop = CancellationToken::new();
        let app = AppState::new(
            stop.clone(),
            http::Config {
                core_id: "public".into(),
                now: std::time::SystemTime::now,
            },
            store,
            s.clone(),
        )
        .with_service(crate::domains::sync_push::tests::fixture_sync(ctx.clone()))
        .with_service(Gateway::new(owner(), ports));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(http::serve(
            listener,
            http::router(&[ROUTES], app.clone()),
            stop.clone(),
        ));
        let wake = Call {
            deadline: Instant::now() + Duration::from_millis(800),
            cancel: Default::default(),
        };
        let rows = Gateway::inventory(&app, &ctx, &call()).await.unwrap();
        assert_eq!(rows[0]["status"], "sleeping");
        assert_eq!(rows[0]["wakeable"], true);
        assert_eq!(rows[0]["wakeState"], "idle");
        assert!(rows[0].get("wakeError").is_none());
        let (result, explicit, cli) = tokio::join!(
            Gateway::execute(&app, &ctx, &f, "sleep", &pair.device_id, &wake),
            Gateway::wake_device(&app, &ctx, &f, "wake", &pair.device_id, &wake),
            Gateway::wake_for_cli(&app, &ctx, &f, "dispatch", &pair.device_id, &wake)
        );
        for answer in [explicit.unwrap(), cli.unwrap()] {
            assert!(!answer.ok && !answer.online);
            assert_eq!(answer.status, DeviceStatus::Sleeping);
            assert_eq!(answer.detail, "设备尚未上线");
        }
        let waiting = Gateway::bound_devices(&app, &ctx).await.unwrap();
        assert_eq!(waiting[0].wake_state, Some(WakeState::Waking));
        assert!(
            matches!(result,Err(CoreError::Legacy{message,..}) if message=="设备离线，请确认设备上的 NexBot 已登录并在线")
        );
        assert_eq!(s.count.swap(0, Ordering::SeqCst), 1);
        let awaiting = {
            let (app, ctx, f, id) = (app.clone(), ctx.clone(), f.clone(), pair.device_id.clone());
            tokio::spawn(async move {
                Gateway::wake_device(&app, &ctx, &f, "joined", &id, &call()).await
            })
        };
        let mut request = format!("ws://{addr}/dcp/v1/connect")
            .into_client_request()
            .unwrap();
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {}", pair.token).parse().unwrap(),
        );
        let (mut node, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        let mut handshake = hello();
        handshake["nexbot"] =
            json!({"version":"1.0.0","canRemoteUpgrade":true,"updatePlatform":"linux-x64"});
        node.send(Wire::text(handshake.to_string())).await.unwrap();
        assert_eq!(json_frame(&mut node).await["type"], "bound");
        let joined = awaiting.await.unwrap().unwrap();
        assert!(joined.online && joined.ok);
        assert_eq!(joined.status, DeviceStatus::Online);
        assert!(matches!(joined.detail.as_str(), "已唤醒" | "设备已在线"));
        let online = Gateway::wake_device(&app, &ctx, &f, "again", &pair.device_id, &call())
            .await
            .unwrap();
        assert_eq!(online.detail, "设备已在线");
        assert_eq!(
            Gateway::bound_devices(&app, &ctx).await.unwrap()[0].status,
            DeviceStatus::Online
        );
        let rows = Gateway::inventory(&app, &ctx, &call()).await.unwrap();
        assert_eq!(rows[0]["status"], "online");
        assert_eq!(rows[0]["role"], "node");
        assert_eq!(rows[0]["granted"]["computer"], true);
        let dispatch = Gateway::wake_for_cli(&app, &ctx, &f, "again", &pair.device_id, &call())
            .await
            .unwrap();
        assert!(!dispatch.ok && !dispatch.online);
        assert_eq!(dispatch.detail, "设备已上线，但未开启 NexAgent 能力");
        assert_eq!(s.count.load(Ordering::SeqCst), 0);
        let g = app.service::<Gateway>().unwrap();
        let deadline = call();
        let r = Request {
            app: &app,
            ctx: &ctx,
            fence: &f,
            call: &deadline,
            g: &g,
        };
        assert!(
            upgrade::manage(&r, &pair.device_id, &json!({}), true)
                .await
                .is_ok()
        );
        let offer = json_frame(&mut node).await;
        assert_eq!(offer["type"], "nexbot.upgrade");
        let status = json!({"type":"nexbot.upgrade.status","phase":"downloading","requestId":offer["requestId"]});
        node.send(Wire::text(status.to_string())).await.unwrap();
        let cancel_app = app.clone();
        let cancel_ctx = ctx.clone();
        let cancel_fence = f.clone();
        let cancel_device = pair.device_id.clone();
        let work = tokio::spawn(async move {
            Gateway::execute(&app, &ctx, &f, "op", &pair.device_id, &call()).await
        });
        let cmd = json_frame(&mut node).await;
        assert_eq!(cmd["leaseMs"], 30000);
        assert_eq!(cmd["type"], "call");
        let preimage = r#"{"2":1,"10":2,"z":"a","n":0}"#;
        let mut result = json!({"type":"result","callId":"op","argumentHash":cmd["argumentHash"],"resultHash":hash(preimage),"result":null});
        let first = result.to_string().replace(
            r#""result":null"#,
            r#""result": { "z":"\u0061", "10":2, "2":1.0, "n": -0 }"#,
        );
        result["result"] = serde_json::from_str(preimage).unwrap();
        for text in [first, result.to_string()] {
            node.send(Wire::text(text)).await.unwrap();
            let ack = json_frame(&mut node).await;
            assert_eq!(ack["type"], "ack");
            assert_eq!(ack["resultHash"], hash(preimage));
        }
        work.await.unwrap().unwrap();
        // A whole reconnect page may arrive before the client reads any ACK.
        for _ in 0..100 {
            node.send(Wire::text(result.to_string())).await.unwrap();
        }
        for _ in 0..100 {
            assert_eq!(json_frame(&mut node).await["type"], "ack")
        }
        assert_eq!(s.count.load(Ordering::SeqCst), 1);
        let run = {
            let app = cancel_app.clone();
            let ctx = cancel_ctx.clone();
            let fence = cancel_fence.clone();
            tokio::spawn(async move {
                Gateway::execute(&app, &ctx, &fence, "cancel", &cancel_device, &call()).await
            })
        };
        assert_eq!(json_frame(&mut node).await["callId"], "cancel");
        Gateway::cancel_task(&cancel_app, &cancel_ctx, &cancel_fence, "task")
            .await
            .unwrap();
        assert_eq!(json_frame(&mut node).await["type"], "cancel");
        assert!(
            matches!(run.await.unwrap(),Err(CoreError::Legacy{message,..}) if message=="用户停止了设备执行，等待设备确认结果")
        );
        let (mut viewer, _) = tokio_tungstenite::connect_async(format!(
            "ws://{addr}/api/computer/stream?taskId=task"
        ))
        .await
        .unwrap();
        assert_eq!(json_frame(&mut viewer).await["status"], "waiting");
        let step = json_frame(&mut viewer).await;
        assert_eq!(step["type"], "step");
        assert!(step.get("pointer").is_none());
        let control = json_frame(&mut node).await;
        assert_eq!(control["allowedCallIds"], json!(["op"]));
        let data = json!({"type":"computer.frame","streamId":control["streamId"],"callId":"op","seq":5,"capturedAt":120,"window":{"pid":1,"windowId":2},"width":1,"height":1,"jpeg":"/9j/wAAHCAABAAE="});
        node.send(Wire::text(data.to_string())).await.unwrap();
        assert_eq!(json_frame(&mut viewer).await["status"], "live");
        let binary = receive(&mut viewer).await.into_data();
        assert_eq!(&binary[..9], &[33, 5, 0, 0, 0, 1, 0, 1, 0]);
        let pause = json!({"type":"computer.preview.paused","streamId":control["streamId"],"reason":"screen_locked"});
        node.send(Wire::text(pause.to_string())).await.unwrap();
        assert_eq!(json_frame(&mut viewer).await["reason"], "screen_locked");
        viewer
            .send(Wire::text(r#"{"type":"input"}"#))
            .await
            .unwrap();
        assert!(
            matches!(receive(&mut viewer).await,Wire::Close(Some(f)) if u16::from(f.code)==1008)
        );
        stop.cancel();
        server.await.unwrap().unwrap();
    }
    isolated(run).await
}

#[tokio::test]
async fn wake_requires_owned_binding_and_never_replays_unknown() {
    async fn run(db: Database) {
        use core_store::{ReadTx, domains::devices::operation_key};
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let id = tx
            .pair_device(&owner(), "cloud", None, "linux", None, &[])
            .await
            .unwrap()
            .device_id;
        let offline = tx
            .pair_device(&owner(), "pc", None, "windows", None, &[])
            .await
            .unwrap()
            .device_id;
        let other = tx
            .pair_device(
                &Owner {
                    user: "another".into(),
                    ..owner()
                },
                "other",
                None,
                "linux",
                None,
                &[],
            )
            .await
            .unwrap()
            .device_id;
        let phone = tx
            .pair_device(&owner(), "mobile", Some("fixture"), "android", None, &[])
            .await
            .unwrap()
            .device_id;
        let expired = tx
            .pair_device(&owner(), "expired", Some("expired"), "android", None, &[])
            .await
            .unwrap()
            .device_id;
        tx.commit().await.unwrap();
        let s = Arc::new(Fixture {
            ctx: ctx.clone(),
            device: id.clone(),
            count: AtomicUsize::new(0),
        });
        let app = AppState::new(
            Default::default(),
            http::Config {
                core_id: "public".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            s.clone(),
        )
        .with_service(crate::domains::sync_push::tests::fixture_sync(ctx.clone()))
        .with_service(Gateway::new(
            owner(),
            Ports {
                identity: s.clone(),
                runtime: s.clone(),
                views: s.clone(),
                wake: s.clone(),
                auxiliary: s.clone(),
                updates: s.clone(),
                cli: None,
            },
        ));
        let other_ctx = workspace(Uuid::new_v4(), 1).0;
        assert!(
            Gateway::wake_device(&app, &other_ctx, &f, "wrong", &id, &call())
                .await
                .is_err()
        );
        assert!(matches!(
            Gateway::wake_device(&app, &ctx, &f, "other", &other, &call()).await,
            Err(CoreError::Legacy { status: 404, .. })
        ));
        let rows = Gateway::inventory(&app, &ctx, &call()).await.unwrap();
        assert!(!rows.iter().any(|r| r["id"] == other || r["id"] == expired));
        let android = rows.iter().find(|r| r["id"] == phone).unwrap();
        assert_eq!(android["granted"]["phone"], false);
        assert!(android.get("wakeable").is_none());
        for target in [&phone, &offline] {
            let result = Gateway::wake_device(&app, &ctx, &f, "offline", target, &call())
                .await
                .unwrap();
            assert_eq!(result.status, DeviceStatus::Offline);
            assert!(!result.ok && !result.online);
            assert_eq!(result.detail, "该设备未配置远程唤醒");
        }
        let unavailable = Gateway::wake_for_cli(&app, &ctx, &f, "cli", &offline, &call())
            .await
            .unwrap();
        assert_eq!(unavailable.detail, "该设备不支持远程唤醒");
        assert_eq!(s.count.load(Ordering::SeqCst), 0);
        for _ in 0..2 {
            let result = Gateway::wake_device(&app, &ctx, &f, "unknown", &id, &call())
                .await
                .unwrap();
            assert_eq!(result.status, DeviceStatus::Sleeping);
            assert!(!result.ok && !result.online);
            assert_eq!(result.detail, "唤醒暂时失败，请稍后重试");
        }
        let key = operation_key("device.wake", "unknown", &id).unwrap();
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&key)
                .await
                .unwrap(),
            Some(EffectState::Unknown)
        );
        assert_eq!(s.count.load(Ordering::SeqCst), 1);
        let failed = Gateway::wake_device(&app, &ctx, &f, "cooldown", &id, &call())
            .await
            .unwrap();
        assert_eq!(failed.detail, "唤醒冷却中，请稍后重试");
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.revoke_device(&owner(), &id, &Value::Null).await.unwrap();
        tx.commit().await.unwrap();
        assert!(matches!(
            Gateway::wake_device(&app, &ctx, &f, "revoked", &id, &call()).await,
            Err(CoreError::Legacy { status: 404, .. })
        ));
        assert_eq!(s.count.load(Ordering::SeqCst), 2);
    }
    isolated(run).await
}

#[tokio::test]
async fn recovery_does_not_roll_back_other_devices() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut devices = vec![];
        for id in ["defer", "recover"] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let pair = tx
                .pair_device(&owner(), id, None, "linux", None, &[])
                .await
                .unwrap();
            let fixture = Fixture {
                ctx: ctx.clone(),
                device: pair.device_id,
                count: AtomicUsize::new(0),
            };
            let link = tx.device_token(&pair.token).await.unwrap();
            tx.attach_device(&link).await.unwrap();
            tx.device_hello(&link, &Hello::parse(&hello(), false, false).unwrap())
                .await
                .unwrap();
            let op = fixture.prepare(&mut tx, id).await.unwrap();
            let key = tx
                .device_intent("device.call", id, &link.device)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let attempt = tx.device_claim(&key).await.unwrap();
            tx.commit().await.unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.begin_device_call(&link, &attempt, &op, &HashSet::new())
                .await
                .unwrap();
            tx.commit().await.unwrap();
            devices.push(fixture);
        }
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(!tx.sweep_devices(true, &devices[0]).await.unwrap());
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(
            read.device_effect(&devices[0].device, "defer")
                .await
                .unwrap(),
            Some(EffectState::Sending)
        );
        assert_eq!(
            read.device_effect(&devices[1].device, "recover")
                .await
                .unwrap(),
            Some(EffectState::Unknown)
        );
    }
    isolated(run).await
}
