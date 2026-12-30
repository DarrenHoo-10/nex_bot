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
    fn prepare<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str) -> Pending<'a, Operation> {
        Box::pin(async move {
            let mut op = self.operation(id).await?;
            if id == "literal" {
                op.envelope = result_tests::LITERAL.into();
                op.args = serde_json::from_str(&op.envelope).unwrap();
                op.digest = hash(&op.envelope);
            }
            if matches!(id, "injected" | "injected-read") {
                result_tests::inject(tx, &mut op).await?;
                if id == "injected-read" {
                    op.tool = "device.info".into();
                }
            }
            Ok(op)
        })
    }
    fn settle<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        proof: &'a ReceiptProof<'a>,
        masked: MaskedResult<'a>,
    ) -> Pending<'a, Settled> {
        Box::pin(async move {
            self.count.fetch_add(1, Ordering::SeqCst);
            tx.fixture_store_tool_result(proof, masked).await
        })
    }
    fn reviewed<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a ReceiptReview,
        _: Resolution,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn unknown<'a>(&'a self, tx: &'a mut PgWrite, ids: &'a [String]) -> Pending<'a, ()> {
        Box::pin(async move {
            assert!(!ids.is_empty());
            if ids.iter().any(|id| id == "defer") {
                // A failed callback touches all three in-memory ledgers.
                // A database-only rollback would now prevent the commit.
                use core_store::events::{InputKey, InputScope, RequestHash};
                tx.reserve_input(
                    InputKey {
                        scope: InputScope::Conversation("c".into()),
                        client_id: "deferred-input".into(),
                    },
                    RequestHash::of(b"fixture"),
                )
                .await?;
                tx.device_intent("device.wake", "deferred-wake", &self.device)
                    .await?;
                tx.notify_on_commit("deferred-wake");
                return Err(CoreError::Conflict);
            }
            Ok(())
        })
    }
    fn retired<'a>(&'a self, _: &'a mut PgWrite, _: &'a ReceiptProof<'a>) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
}
impl FinanceSessions<PgWrite> for Fixture {
    fn has_session<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        Box::pin(async move { Ok(self.device == "finance") })
    }
}
impl Identity for Fixture {
    fn owner<'a>(&'a self, ctx: &'a WorkspaceContext, _: &'a Call) -> Pending<'a, Login> {
        Box::pin(async move {
            session(ctx)?;
            Ok(Login {
                client: Some("test phone".into()),
                phone_grant_allowed: self.device != "cookie",
                local_node: self.device == "local-owner",
                ..Default::default()
            })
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
    fn available(&self) -> Result<()> {
        if self.device == "missing-node" {
            return Err(CoreError::Legacy {
                status: 503,
                message: "D04 auxiliary 服务不可用".into(),
                code: Some("domain_unavailable"),
            });
        }
        Ok(())
    }
    fn directory_applied<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, bool> {
        Box::pin(async move { Ok(self.device == "native") })
    }
    fn perform<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        key: &'a str,
        op: Auxiliary,
        _: &'a Call,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            let Auxiliary::PairDirectory {
                registration,
                probe,
            } = op
            else {
                return Err(CoreError::Forbidden);
            };
            if !probe && self.device == "generic-ok" {
                return Ok(json!({"ok":true}));
            }
            let applied = match self.device.as_str() {
                "native" => true,
                "not-received" if probe => false,
                _ => return Err(CoreError::Busy),
            };
            Ok(
                json!({"ok":true,"applied":applied,"receipt":registration.receipt(ctx.wid(),key,applied)}),
            )
        })
    }
}
impl Fixture {
    fn operation<'a>(&'a self, id: &'a str) -> Pending<'a, Operation> {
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
}
impl Views<PgRead, PgWrite> for Fixture {
    fn wake_operation<'a>(&'a self, _: &'a mut PgRead, id: &'a str) -> Pending<'a, Operation> {
        self.operation(id)
    }
    fn preview<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Preview> {
        Box::pin(async move {
            self.count.fetch_add(1, Ordering::SeqCst);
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
        _: &'a mut PgWrite,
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
        _: UpdateLookup,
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
// Fixture::prepare stands in for the runtime that owns the task and tool call.
const CALL_PARENTS: &str = "INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'u','active') ON CONFLICT DO NOTHING;
 INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','u','active') ON CONFLICT DO NOTHING;
 INSERT INTO app.conversations(wid,id,workspace_id,bot_id,owner_user_id,status)
    VALUES(app.current_wid(),'c','w','b','u','open') ON CONFLICT DO NOTHING;
 INSERT INTO app.tasks(wid,id,workspace_id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
    VALUES(app.current_wid(),'task','w','b','u','c','running',1,100) ON CONFLICT DO NOTHING;
 INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,
    runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,
    model_id,status,started_at)
    VALUES(app.current_wid(),'run','task','w','u','c','b','session',1,'worker','conn',1,'model','active',1) ON CONFLICT DO NOTHING";

fn tool_parent(device: &str, id: &str) -> String {
    tool_parent_with_args(device, id, "device.info", "{}")
}

fn tool_parent_with_args(device: &str, id: &str, tool: &str, args: &str) -> String {
    assert!(matches!(tool, "device.info" | "device.exec"));
    let digest = hash(args);
    let args = args.replace('\'', "''");
    let device = Uuid::parse_str(device).unwrap();
    assert!(
        id.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    );
    format!("INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,
        runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,
        target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
        VALUES(app.current_wid(),'{id}','task','run','w','u','c','b','session','entry','{id}',
           '{tool}','1','device','{device}','{args}','{args}','{digest}','executing',1)
        ON CONFLICT DO NOTHING")
}

#[tokio::test]
async fn phone_and_linux_credentials() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        assert!(db.other.read(&ctx).await.is_err());
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let ticket = tx.pairing_code("box").await.unwrap();
        let (attempt, op) = tx.take_directory(None).await.unwrap().unwrap();
        let Auxiliary::PairDirectory { registration, .. } = op else {
            panic!("pair")
        };
        let proof = registration.receipt(ctx.wid(), attempt.key.as_str(), true);
        tx.finish(&attempt, Outcome::Sent(&proof)).await.unwrap();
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
        let app = device_app(&store, &ctx, &link.device);
        let gateway = app.service::<Gateway>().unwrap();
        let (phone, _) = connection(link);
        let link = &phone.link;
        gateway
            .links
            .lock()
            .unwrap()
            .insert(link.device.clone(), phone.clone());
        gateway.close_session("unrelated");
        assert!(gateway.online(&link.device));
        gateway.close_session("fixture");
        assert!(phone.stop.is_cancelled() && !gateway.online(&link.device));
        let replay = store
            .read(&ctx)
            .await
            .unwrap()
            .device_token(&pair.token)
            .await
            .unwrap();
        assert_ne!(replay.socket, link.socket);
        let mut first = store.write(&ctx, &f).await.unwrap();
        let mut second = store.write(&ctx, &f).await.unwrap();
        first.attach_device(link).await.unwrap();
        // Both requests passed login. Start the second UPDATE before the
        // consumption in the first one becomes visible to a new statement.
        {
            let consume = second.attach_device(&replay);
            tokio::pin!(consume);
            assert!(
                timeout(Duration::from_millis(40), &mut consume)
                    .await
                    .is_err()
            );
            first.commit().await.unwrap();
            assert_eq!(consume.await, Err(CoreError::Unauthorized));
        }
        second.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        read.check_device_connection(link).await.unwrap();
        assert_eq!(
            read.check_device_connection(&replay).await,
            Err(CoreError::Forbidden)
        );
        drop(read);
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .device_token(&pair.token)
                .await
                .is_err()
        );
        let expires = ticket.expires();
        let code = json!({"code":confirmed_pairing(&store,&ctx,ticket,&call()).await.unwrap()});
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(tx.claim_linux(&owner(), &code, expires - 1).await.is_err());
        let linux = tx.claim_linux(&owner(), &code, expires).await.unwrap();
        assert_eq!(linux.core_id.as_deref(), Some("public"));
        assert!(tx.claim_linux(&owner(), &code, expires).await.is_err());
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
        let login = Login {
            machine: Some("a".repeat(64)),
            client: Some("native".into()),
            platform: Some("linux".into()),
            ..Login::default()
        };
        let (snapshot, relink) = store
            .read(&ctx)
            .await
            .unwrap()
            .inspect_device_binding(&owner(), &linux.device_id, None, "fixture", &login)
            .await
            .unwrap();
        assert!(relink);
        assert_ne!(snapshot["sessionId"], "fixture");
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let rebound = tx
            .device_binding(&owner(), &linux.device_id, None, "fixture", &login)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(rebound["sessionId"], "fixture");
        let (snapshot, relink) = store
            .read(&ctx)
            .await
            .unwrap()
            .inspect_device_binding(&owner(), &linux.device_id, None, "fixture", &login)
            .await
            .unwrap();
        assert!(!relink);
        assert_eq!(snapshot, rebound);
    }
    isolated(run).await
}
fn hello() -> Value {
    json!({"type":"hello","policyVersion":1,"platform":"linux","computer":true,"computerPreview":true,"computerPreviewVersion":1,"identity":{"supported":["device.info","device.computer"]}})
}
#[test]
fn pi_capabilities_do_not_downgrade_dcp() {
    let mut v = hello();
    v["syncProtocol"] = json!(2);
    let engines = json!([
        "pi", "claude", "codex", "zcode", "agy", "pi", "claude", "codex", "zcode", "agy"
    ]);
    v["cliAgents"] = json!({"version":1,"engines":engines,"forkEngines":engines,
        "features":["skills","future","search","skills"],"terminal":{"name":"herdr-core","version":"1","ready":true}});
    let parsed = Hello::parse(&v, false, true).unwrap();
    assert!(parsed.sync);
    let cli = parsed.cli.unwrap();
    assert_eq!(
        cli["engines"],
        json!(["pi", "claude", "codex", "zcode", "agy"])
    );
    assert_eq!(cli["forkEngines"], cli["engines"]);
    assert_eq!(cli["features"], json!(["skills", "search"]));
    v["cliAgents"]["engines"]
        .as_array_mut()
        .unwrap()
        .push(json!("pi"));
    assert!(Hello::parse(&v, false, true).unwrap().cli.is_none());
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
        db.seed(&store, &ctx, &f, CALL_PARENTS).await;
        let empty = prepared(&store, &ctx, json!({})).await;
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
        db.seed(&store, &ctx, &f, &tool_parent(&link.device, "op"))
            .await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let a = tx.device_claim(&key).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.begin_device_call(&link, &a, &op).await.unwrap();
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
            tx.accept_device_result(&link, &proof, &empty, &fixture)
                .await
                .is_err()
        );
        tx.commit().await.unwrap();
        use core_store::domains::devices::DeviceReceipt;
        let receipt = DeviceReceipt {
            link: &fresh,
            proof: &proof,
            result: &empty,
            runtime: &fixture,
        };
        for _ in 0..2 {
            assert_eq!(
                next.register_result(&ctx, &new, &receipt).await.unwrap(),
                ReceiptStatus::Settled
            );
        }
        let contradictory = ReceiptProof {
            failed: true,
            ..proof
        };
        assert_eq!(
            next.register_result(
                &ctx,
                &new,
                &DeviceReceipt {
                    proof: &contradictory,
                    ..receipt
                }
            )
            .await,
            Err(CoreError::Conflict)
        );
        let mut tx = next.write(&ctx, &new).await.unwrap();
        tx.accept_device_result(&fresh, &proof, &empty, &fixture)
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
pub(crate) async fn json_frame(client: &mut Client) -> Value {
    serde_json::from_str(receive(client).await.to_text().unwrap()).unwrap()
}
#[tokio::test]
async fn loopback_call_and_read_only_preview() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store, &ctx, &f, CALL_PARENTS).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let pair = tx
            .pair_device(&owner(), "linux", None, "linux", None, &[])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        for id in ["op", "cancel"] {
            db.seed(&store, &ctx, &f, &tool_parent(&pair.device_id, id))
                .await;
        }
        let s = Arc::new(Fixture {
            ctx: ctx.clone(),
            device: pair.device_id.clone(),
            count: AtomicUsize::new(0),
        });
        let ports = Ports {
            identity: s.clone(),
            finance: s.clone(),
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
        .with_service(vault_key())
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
        node.send(Wire::text(r#"{"type":"collector.bootstrap"}"#))
            .await
            .unwrap();
        assert_eq!(json_frame(&mut node).await["error"], "bootstrap_failed");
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
        // v1 retransmission can exceed a full inbound channel. Read ACKs
        // only after sending the whole burst.
        for _ in 0..300 {
            node.send(Wire::text(result.to_string())).await.unwrap();
        }
        for _ in 0..300 {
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
        // Hold every CLI slot throughout cancellation, including the socket
        // write. The receiver cannot make space by draining reserved permits.
        let conn = g.connection(&s.device).unwrap();
        let all_slots = conn.cli_data.try_reserve_many(256).unwrap();
        let controls = conn.send.try_reserve_many(256).unwrap();
        assert_eq!(conn.send.capacity(), 0);
        assert_eq!(conn.cli_data.capacity(), 0);
        Gateway::cancel_task(&cancel_app, &cancel_ctx, &cancel_fence, "task")
            .await
            .unwrap();
        let stop_frame = json_frame(&mut node).await;
        assert_eq!(stop_frame["type"], "cancel");
        // Explicit stop can be repeated while no matching result has arrived.
        Gateway::cancel_task(&cancel_app, &cancel_ctx, &cancel_fence, "task")
            .await
            .unwrap();
        assert_eq!(json_frame(&mut node).await, stop_frame);
        assert_eq!(conn.send.capacity(), 0);
        drop(controls);
        conn.ping.notify_one();
        assert!(matches!(receive(&mut node).await, Wire::Ping(_)));
        let round = Uuid::new_v4();
        conn.live.lock().unwrap().cli_round = Some(round);
        g.cli_synced(&conn.link.device, conn.link.socket, round)
            .unwrap();
        g.cli_synced(&conn.link.device, conn.link.socket, Uuid::new_v4())
            .unwrap();
        assert_eq!(*conn.cli_done.borrow(), Some(round));
        assert_eq!(conn.cli_data.capacity(), 0);
        drop(all_slots);
        assert!(
            matches!(run.await.unwrap(),Err(CoreError::Legacy{message,..}) if message=="用户停止了设备执行，等待设备确认结果")
        );
        db.seed(
            cancel_app.store().unwrap(),
            &cancel_ctx,
            &cancel_fence,
            "UPDATE app.device_dispatch SET cut_epoch=cut_epoch+1 WHERE id='cancel'",
        )
        .await;
        let mut stale = result.clone();
        stale["callId"] = json!("cancel");
        node.send(Wire::text(stale.to_string())).await.unwrap();
        node.send(Wire::text(result.to_string())).await.unwrap();
        // A matching receipt from the live original device settles across cuts.
        assert_eq!(json_frame(&mut node).await["callId"], "cancel");
        assert_eq!(json_frame(&mut node).await["callId"], "op");
        assert!(
            Gateway::pending_reviews(&cancel_app, &cancel_ctx, &call())
                .await
                .unwrap()
                .is_empty()
        );
        let controls = conn.send.try_reserve_many(256).unwrap();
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
        assert_eq!(conn.send.capacity(), 0);
        drop(controls);
        let data = json!({"type":"computer.frame","streamId":control["streamId"],"callId":"op","seq":5,"capturedAt":120,"window":{"pid":1,"windowId":2},"width":1,"height":1,"jpeg":"/9j/wAAHCAABAAE="});
        node.send(Wire::text(data.to_string())).await.unwrap();
        assert_eq!(json_frame(&mut viewer).await["status"], "live");
        let binary = receive(&mut viewer).await.into_data();
        assert_eq!(&binary[..9], &[33, 5, 0, 0, 0, 1, 0, 1, 0]);
        let (mut second, _) = tokio_tungstenite::connect_async(format!(
            "ws://{addr}/api/computer/stream?taskId=task"
        ))
        .await
        .unwrap();
        assert_eq!(json_frame(&mut second).await["status"], "waiting");
        assert_eq!(json_frame(&mut second).await["type"], "step");
        assert_eq!(json_frame(&mut second).await["status"], "live");
        assert_eq!(receive(&mut second).await.into_data(), binary);
        let snapshots = s.count.load(Ordering::SeqCst);
        let pause = json!({"type":"computer.preview.paused","streamId":control["streamId"],"reason":"screen_locked"});
        node.send(Wire::text(pause.to_string())).await.unwrap();
        assert_eq!(json_frame(&mut viewer).await["reason"], "screen_locked");
        assert_eq!(json_frame(&mut second).await["reason"], "screen_locked");
        assert_eq!(s.count.load(Ordering::SeqCst), snapshots);
        viewer
            .send(Wire::text(r#"{"type":"input"}"#))
            .await
            .unwrap();
        assert!(
            matches!(receive(&mut viewer).await,Wire::Close(Some(f)) if u16::from(f.code)==1008)
        );
        g.close_session("fixture");
        assert_eq!(json_frame(&mut second).await["reason"], "session_lost");
        assert!(
            matches!(receive(&mut second).await,Wire::Close(Some(f)) if u16::from(f.code)==4401)
        );
        stop.cancel();
        server.await.unwrap().unwrap();
        timeout(Duration::from_secs(2), async {
            while !g.links.lock().unwrap().is_empty() {
                tokio::task::yield_now().await
            }
        })
        .await
        .unwrap();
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
        .with_service(vault_key())
        .with_service(crate::domains::sync_push::tests::fixture_sync(ctx.clone()))
        .with_service(Gateway::new(
            owner(),
            Ports {
                identity: s.clone(),
                finance: s.clone(),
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
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&key)
                .await
                .unwrap(),
            Some(EffectState::Cancelled)
        );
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
        db.seed(&store, &ctx, &fence, CALL_PARENTS).await;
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
            db.seed(&store, &ctx, &fence, &tool_parent(&link.device, id))
                .await;
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let attempt = tx.device_claim(&key).await.unwrap();
            tx.commit().await.unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.begin_device_call(&link, &attempt, &op).await.unwrap();
            tx.commit().await.unwrap();
            devices.push(fixture);
        }
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut notices = store.subscribe();
        assert!(!tx.sweep_devices(true, &devices[0]).await.unwrap());
        assert!(tx.commit().await.unwrap().effects.is_empty());
        while let Ok(notice) = notices.try_recv() {
            assert_ne!(notice.topic, "deferred-wake");
        }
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

fn device_app(
    store: &core_store::postgres::PgStore,
    ctx: &WorkspaceContext,
    device: &str,
) -> AppState {
    device_app_with(store, ctx, device, owner(), None, None, None)
}

pub(crate) fn device_app_with_runtime(
    store: &core_store::postgres::PgStore,
    ctx: &WorkspaceContext,
    device: &str,
    owner: Owner,
    runtime: Option<Arc<dyn Runtime<PgWrite>>>,
) -> AppState {
    device_app_with(store, ctx, device, owner, runtime, None, None)
}

fn device_app_with_ports(
    store: &core_store::postgres::PgStore,
    ctx: &WorkspaceContext,
    device: &str,
    auxiliary: Option<Arc<dyn AuxiliaryPort>>,
    cli: Option<Arc<dyn Cli>>,
) -> AppState {
    device_app_with(store, ctx, device, owner(), None, auxiliary, cli)
}

fn device_app_with(
    store: &core_store::postgres::PgStore,
    ctx: &WorkspaceContext,
    device: &str,
    owner: Owner,
    runtime: Option<Arc<dyn Runtime<PgWrite>>>,
    auxiliary: Option<Arc<dyn AuxiliaryPort>>,
    cli: Option<Arc<dyn Cli>>,
) -> AppState {
    let s = Arc::new(Fixture {
        ctx: ctx.clone(),
        device: device.into(),
        count: AtomicUsize::new(0),
    });
    AppState::new(
        Default::default(),
        http::Config {
            core_id: "public".into(),
            now: std::time::SystemTime::now,
        },
        store.clone(),
        s.clone(),
    )
    .with_service(vault_key())
    .with_service(crate::domains::sync_push::tests::fixture_sync(ctx.clone()))
    .with_service(gateway_with(s, owner, runtime, auxiliary, cli))
}

pub(crate) fn cli_reader_gateway(ctx: WorkspaceContext) -> Arc<Gateway> {
    let mut test_owner = owner();
    test_owner.user = "local-owner".into();
    Arc::new(gateway_with(
        Arc::new(Fixture {
            ctx,
            device: "cli-reader".into(),
            count: AtomicUsize::new(0),
        }),
        test_owner,
        None,
        None,
        None,
    ))
}

fn fixture_gateway(
    s: Arc<Fixture>,
    auxiliary: Option<Arc<dyn AuxiliaryPort>>,
    cli: Option<Arc<dyn Cli>>,
) -> Gateway {
    gateway_with(s, owner(), None, auxiliary, cli)
}

fn gateway_with(
    s: Arc<Fixture>,
    owner: Owner,
    runtime: Option<Arc<dyn Runtime<PgWrite>>>,
    auxiliary: Option<Arc<dyn AuxiliaryPort>>,
    cli: Option<Arc<dyn Cli>>,
) -> Gateway {
    Gateway::new(
        owner,
        Ports {
            identity: s.clone(),
            finance: s.clone(),
            runtime: runtime.unwrap_or_else(|| s.clone()),
            views: s.clone(),
            wake: s.clone(),
            auxiliary: auxiliary.unwrap_or_else(|| s.clone()),
            updates: s,
            cli,
        },
    )
}

#[tokio::test]
async fn missing_node_with_available_directory_returns_503_without_outbox() {
    use crate::domains::identity::{EdgeEndpoint, RemoteDirectory, WorkspaceAuth};
    use core_domain::domains::identity::Key;
    use tower::ServiceExt;

    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let directory = RemoteDirectory {
            auth: Arc::new(WorkspaceAuth {
                store: store.clone(),
                wid: db.wid,
                epoch: 1,
                incoming: Key::new(&[1; 32]).unwrap(),
                outgoing: Key::new(&[2; 32]).unwrap(),
                endpoint: EdgeEndpoint::Loopback(([127, 0, 0, 1], 1).into()),
            }),
            nodes: Arc::new(Fixture {
                ctx: ctx.clone(),
                device: "missing-node".into(),
                count: AtomicUsize::new(0),
            }),
        };
        // The caller is authorized and directory operations are installed.
        // Only the delegated local node service is unavailable.
        directory.available().unwrap();
        directory
            .available_for(&Auxiliary::Rename {
                session: Some("fixture".into()),
                machine: None,
                name: "local".into(),
            })
            .unwrap();
        let app =
            device_app_with_ports(&store, &ctx, "local-owner", Some(Arc::new(directory)), None);
        let req = axum::http::Request::post("/api/node")
            .header("host", "fixture.test")
            .header("content-type", "application/json")
            .body(axum::body::Body::from("{}"))
            .unwrap();
        let response = http::router(&[ROUTES], app).oneshot(req).await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM app.outbox WHERE wid=$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!((status, count), (503, 0), "{body}");
        assert_eq!(body["code"], "domain_unavailable");
        assert_eq!(body["error"], "D04 auxiliary 服务不可用");
    })
    .await
}

#[tokio::test]
async fn phone_requires_trusted_login_and_non_finance_session() {
    async fn run(db: Database) {
        use tower::ServiceExt;
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        for (kind, expected) in [("cookie", 403), ("finance", 403), ("native", 200)] {
            let app = device_app(&store, &ctx, kind);
            let mut req = axum::http::Request::post("/api/devices/phone")
                .header("content-type", "application/json")
                .header("host", "fixture.test");
            if kind != "native" {
                req = req.header("authorization", "Bearer ignored")
            }
            let response = http::router(&[ROUTES], app.clone())
                .oneshot(req.body(axum::body::Body::from("{}")).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{kind}");
            let rows = store
                .read(&ctx)
                .await
                .unwrap()
                .devices(&owner(), None)
                .await
                .unwrap();
            if kind != "native" {
                assert!(rows.is_empty());
                continue;
            }
            assert_eq!(rows.len(), 1);
            let data: Value = serde_json::from_slice(
                &axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap(),
            )
            .unwrap();
            // D02 directory is down. The committed token still reaches its owner.
            let mut read = store.read(&ctx).await.unwrap();
            assert_eq!(
                read.device_token(data["token"].as_str().unwrap())
                    .await
                    .unwrap()
                    .device,
                rows[0].id
            );
            let (key, _) = read
                .next_directory_probe("", fence.owner_boot())
                .await
                .unwrap()
                .unwrap();
            drop(read);
            let g = app.service::<Gateway>().unwrap();
            let r = Request {
                app: &app,
                ctx: &ctx,
                fence: &fence,
                call: &call(),
                g: &g,
            };
            r.probe_directory().await.unwrap();
            use core_store::ReadTx;
            assert_eq!(
                store
                    .read(&ctx)
                    .await
                    .unwrap()
                    .effect_state(&key)
                    .await
                    .unwrap(),
                Some(EffectState::Sent)
            );
        }
    }
    isolated(run).await
}

async fn attach(tx: &mut PgWrite, machine: &str) -> Link {
    let pair = tx
        .pair_device(&owner(), "test", None, "linux", Some(machine), &[])
        .await
        .unwrap();
    let link = tx.device_token(&pair.token).await.unwrap();
    tx.attach_device(&link).await.unwrap();
    tx.device_hello(&link, &Hello::parse(&hello(), false, false).unwrap())
        .await
        .unwrap();
    link
}
async fn pending_call(
    db: &Database,
    store: &core_store::postgres::PgStore,
    ctx: &WorkspaceContext,
    f: &WriteFence,
    machine: &str,
    id: &str,
) -> (Fixture, Link) {
    let mut tx = store.write(ctx, f).await.unwrap();
    let link = attach(&mut tx, machine).await;
    let fixture = Fixture {
        ctx: ctx.clone(),
        device: link.device.clone(),
        count: AtomicUsize::new(0),
    };
    let op = fixture.prepare(&mut tx, id).await.unwrap();
    let key = tx
        .device_intent("device.call", id, &link.device)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    db.seed(store, ctx, f, CALL_PARENTS).await;
    db.seed(
        store,
        ctx,
        f,
        &tool_parent_with_args(&link.device, id, &op.tool, &op.envelope),
    )
    .await;
    let mut tx = store.write(ctx, f).await.unwrap();
    let attempt = tx.device_claim(&key).await.unwrap();
    tx.begin_device_call(&link, &attempt, &op).await.unwrap();
    tx.commit().await.unwrap();
    (fixture, link)
}

#[tokio::test]
async fn rotate_and_replay_before_sweep_and_after_legacy_import() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store, &ctx, &f, CALL_PARENTS).await;
        let empty = prepared(&store, &ctx, json!({})).await;
        let machine = "a".repeat(64);
        let (fixture, old) = pending_call(&db, &store, &ctx, &f, &machine, "op").await;
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE boot IS NOT NULL").execute(&db.admin).await.unwrap();
        let store = db.fresh_store().await;
        let f = ctx.claim(&store, &call()).await.unwrap();
        // Startup recovery already ran. Model one old sender still in flight
        // at the first post-restart result, before the periodic sweep.
        let cancel =
            core_store::domains::devices::operation_key("device.cancel", "op", &old.device)
                .unwrap();
        db.seed(&store,&ctx,&f,&format!("INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at,claim_until,claim_epoch,attempt_id,attempts)
            VALUES(app.current_wid(),'{}','device.cancel','op','sending',now(),now()+interval '1 minute',{},gen_random_uuid(),1)",cancel.as_str(),f.epoch()-1)).await;
        // Re-pair and deliver the queued receipt before devices.recover runs.
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let link = attach(&mut tx, &machine).await;
        assert_eq!(link.device, old.device);
        assert_ne!(link.credential, old.credential);
        tx.mark_interrupted(Some(&link.device), None, true, &fixture)
            .await
            .unwrap();
        assert_eq!(tx.device_reconcile(&link, &fixture).await.unwrap().len(), 1);
        let proof = ReceiptProof {
            id: "op",
            device: &link.device,
            digest: &hash("{}"),
            wire_hash: &hash("{}"),
            failed: false,
        };
        assert_eq!(
            tx.accept_device_result(&link, &proof, &empty, &fixture)
                .await
                .unwrap(),
            ReceiptStatus::Settled
        );
        tx.commit().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.device_dispatch SET cut_id=gen_random_uuid() WHERE id='op'",
        )
        .await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert_eq!(
            tx.device_effect(&link.device, "op").await.unwrap(),
            Some(EffectState::Sent)
        );
        use core_store::ReadTx;
        assert_eq!(
            tx.effect_state(&cancel).await.unwrap(),
            Some(EffectState::Sent)
        );
        let fresh = attach(&mut tx, &machine).await;
        assert_eq!(
            tx.accept_device_result(&fresh, &proof, &empty, &fixture)
                .await
                .unwrap(),
            ReceiptStatus::Duplicate
        );
        tx.commit().await.unwrap();
        add_mask(&store, &ctx, &f, "redact").await;
        let masked = hash(r#"{"2":1,"10":2,"z":0,"private":"[已隐藏]","masked":1}"#);
        db.seed(&store,&ctx,&f,&format!("DELETE FROM app.device_dispatch WHERE id='op'; UPDATE app.device_calls SET wire_hash=NULL,result_hash='{masked}' WHERE id='op'")).await;
        let result = prepared(
            &store,
            &ctx,
            json!({"z":-0.0,"10":2,"2":1.0,"private":"redact"}),
        )
        .await;
        let wrong = prepared(&store, &ctx, json!({"wrong":true})).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let proof = ReceiptProof {
            wire_hash: &hash(r#"{"2":1,"10":2,"z":0,"private":"redact"}"#),
            ..proof
        };
        assert_eq!(
            tx.accept_device_result(&fresh, &proof, &result, &fixture)
                .await
                .unwrap(),
            ReceiptStatus::Duplicate
        );
        assert!(
            tx.accept_device_result(&fresh, &proof, &wrong, &fixture)
                .await
                .is_err()
        );
        assert_eq!(fixture.count.load(Ordering::SeqCst), 1);
        tx.commit().await.unwrap();

        // A pre-counter import may have hashed the masked object without
        // the counter. It still gets the same ACK, never a second settle.
        let old = hash(r#"{"2":1,"10":2,"z":0,"private":"[已隐藏]"}"#);
        db.seed(
            &store,
            &ctx,
            &f,
            &format!("UPDATE app.device_calls SET result_hash='{old}' WHERE id='op'"),
        )
        .await;
        let app = device_app(&store, &ctx, &fresh.device);
        assert_eq!(
            dcp::register_device_result(
                &app,
                &ctx,
                &f,
                &fresh,
                (&proof, json!({"z":-0.0,"10":2,"2":1.0,"private":"redact"})),
                &fixture,
                &call()
            )
            .await
            .unwrap(),
            ReceiptStatus::Duplicate
        );
        assert_eq!(fixture.count.load(Ordering::SeqCst), 1);
    }
    isolated(run).await
}

#[tokio::test]
async fn imported_unissued_or_cancelled_calls_only_record_late_receipts() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let empty = prepared(&store, &ctx, json!({})).await;
        for (status, machine) in [("queued", "1"), ("cancelled", "2")] {
            let (fixture, link) =
                pending_call(&db, &store, &ctx, &f, &machine.repeat(64), status).await;
            db.seed(
                &store,
                &ctx,
                &f,
                &format!(
                    "DELETE FROM app.device_dispatch WHERE id='{status}';
                UPDATE app.device_calls SET status='{status}' WHERE id='{status}'"
                ),
            )
            .await;
            let proof = ReceiptProof {
                id: status,
                device: &link.device,
                digest: &hash("{}"),
                wire_hash: &hash("{}"),
                failed: false,
            };
            let mut tx = store.write(&ctx, &f).await.unwrap();
            assert!(matches!(
                tx.accept_device_result(
                    &link,
                    &ReceiptProof {
                        digest: "wrong",
                        ..proof
                    },
                    &empty,
                    &fixture
                )
                .await,
                Err(CoreError::Forbidden)
            ));
            for _ in 0..2 {
                assert_eq!(
                    tx.accept_device_result(&link, &proof, &empty, &fixture)
                        .await
                        .unwrap(),
                    ReceiptStatus::Duplicate
                );
            }
            assert_eq!(fixture.count.load(Ordering::SeqCst), 0);
            assert!(
                tx.pending_device_reviews(&owner())
                    .await
                    .unwrap()
                    .is_empty()
            );
            tx.commit().await.unwrap();
            let row: (String, bool, i64) = sqlx::query_as(
                "SELECT status,received_at IS NULL AND result_hash IS NULL AND result_json='null',
                (SELECT count(*) FROM app.device_late_receipts WHERE call_id=$1 AND wire_hash=$2)
                FROM app.device_calls WHERE id=$1",
            )
            .bind(status)
            .bind(proof.wire_hash)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(row, (status.into(), true, 1));
        }
    }
    isolated(run).await
}

#[tokio::test]
async fn offline_review_cross_cut_receipt_and_late_ack_after_closure() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let empty = prepared(&store, &ctx, json!({})).await;
        let (fixture, link) = pending_call(&db, &store, &ctx, &f, &"b".repeat(64), "late").await;
        let (_, other) = pending_call(&db, &store, &ctx, &f, &"c".repeat(64), "close").await;
        db.seed(&store,&ctx,&f,"UPDATE app.device_dispatch SET cut_epoch=cut_epoch+1,cut_id=gen_random_uuid();
           UPDATE app.device_calls SET status='unknown' WHERE id='close';
           UPDATE app.devices SET status='revoked',revoked_at=1,connection=NULL WHERE id=(SELECT device_id FROM app.device_calls WHERE id='late')").await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.sweep_devices(true, &fixture).await.unwrap();
        tx.commit().await.unwrap();
        let app = device_app(&store, &ctx, &link.device);
        let pending = Gateway::pending_reviews(&app, &ctx, &call()).await.unwrap();
        assert_eq!(pending.len(), 2);
        let review = pending.iter().find(|r| r.call == "close").unwrap();
        let stale = pending.iter().find(|r| r.call == "late").unwrap();
        assert!(review.wire_hash.is_none() && stale.wire_hash.is_none());
        for evidence in ["", "  "] {
            assert!(matches!(
                Gateway::resolve_review(
                    &app,
                    &ctx,
                    &f,
                    &call(),
                    review,
                    Resolution::NotExecuted,
                    evidence
                )
                .await,
                Err(CoreError::Invalid)
            ));
        }
        let mut wrong = review.clone();
        wrong.argument_hash = hash("wrong");
        assert!(matches!(
            Gateway::resolve_review(
                &app,
                &ctx,
                &f,
                &call(),
                &wrong,
                Resolution::NotExecuted,
                "inspection"
            )
            .await,
            Err(CoreError::Conflict)
        ));
        Gateway::resolve_review(
            &app,
            &ctx,
            &f,
            &call(),
            review,
            Resolution::NotExecuted,
            "inspection",
        )
        .await
        .unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let proof = ReceiptProof {
            id: "close",
            device: &other.device,
            digest: &hash("{}"),
            wire_hash: &hash("{}"),
            failed: false,
        };
        for _ in 0..2 {
            assert_eq!(
                tx.accept_device_result(&other, &proof, &empty, &fixture)
                    .await
                    .unwrap(),
                ReceiptStatus::Duplicate
            );
        }
        assert_eq!(
            tx.device_effect(&other.device, "close").await.unwrap(),
            Some(EffectState::Failed)
        );
        assert_eq!(fixture.count.load(Ordering::SeqCst), 0);
        tx.commit().await.unwrap();
        let late: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.device_late_receipts WHERE call_id='close'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(late, 1);
        db.seed(&store,&ctx,&f,&format!("UPDATE app.devices SET status='bound',revoked_at=NULL,connection='{}' WHERE id='{}'",link.socket,link.device)).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let rows = tx.device_reconcile(&link, &fixture).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "late");
        let proof = ReceiptProof {
            id: "late",
            device: &link.device,
            ..proof
        };
        assert!(matches!(
            tx.accept_device_result(&other, &proof, &empty, &fixture)
                .await,
            Err(CoreError::Forbidden)
        ));
        assert!(matches!(
            tx.accept_device_result(
                &link,
                &ReceiptProof {
                    digest: "different",
                    ..proof
                },
                &empty,
                &fixture
            )
            .await,
            Err(CoreError::Forbidden)
        ));
        for status in [ReceiptStatus::Settled, ReceiptStatus::Duplicate] {
            assert_eq!(
                tx.accept_device_result(&link, &proof, &empty, &fixture)
                    .await
                    .unwrap(),
                status
            );
        }
        assert_eq!(fixture.count.load(Ordering::SeqCst), 1);
        assert_eq!(
            tx.device_effect(&link.device, "late").await.unwrap(),
            Some(EffectState::Sent)
        );
        tx.commit().await.unwrap();
        assert!(
            Gateway::pending_reviews(&app, &ctx, &call())
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            Gateway::resolve_review(&app, &ctx, &f, &call(), stale, Resolution::Stopped, "old")
                .await,
            Err(CoreError::Conflict)
        ));
    }
    isolated(run).await
}

async fn post_revoke(app: &AppState, body: Value) -> Value {
    use tower::ServiceExt;
    let request = axum::http::Request::post("/api/devices/revoke")
        .header("content-type", "application/json")
        .header("host", "fixture.test")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let response = http::router(&[ROUTES], app.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn stale_desktop_attach_and_self_revoke_cannot_replace_a_new_pairing() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let machine = "a".repeat(64);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let old = attach(&mut tx, &machine).await;
        tx.commit().await.unwrap();
        let mut pair = store.write(&ctx, &fence).await.unwrap();
        let mut login = store.write(&ctx, &fence).await.unwrap();
        let mut revoke = store.write(&ctx, &fence).await.unwrap();
        let new = attach(&mut pair, &machine).await;
        assert_eq!(old.device, new.device);
        assert_ne!(old.credential, new.credential);
        let proof = json!({"expectedCredentialId":old.credential});
        let owner = owner();
        {
            let waiting = async {
                tokio::join!(
                    login.attach_device(&old),
                    revoke.revoke_device(&owner, &old.device, &proof),
                )
            };
            tokio::pin!(waiting);
            assert!(
                timeout(Duration::from_millis(40), &mut waiting)
                    .await
                    .is_err()
            );
            pair.commit().await.unwrap();
            let (login, revoke) = waiting.await;
            assert_eq!(login, Err(CoreError::Unauthorized));
            assert_eq!(revoke.unwrap(), Some("credential_mismatch"));
        }
        login.commit().await.unwrap();
        revoke.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        read.check_device_connection(&new).await.unwrap();
        assert_eq!(
            read.check_device_connection(&old).await,
            Err(CoreError::Forbidden)
        );
    })
    .await
}

#[tokio::test]
async fn self_revoke_matches_legacy_types_and_interrupts_in_flight_calls() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let (_, link) = pending_call(&db, &store, &ctx, &f, &"1".repeat(64), "logout").await;
        let app = device_app(&store, &ctx, &link.device);
        for value in [Value::Null, json!(false), json!("true"), json!(1)] {
            assert!(!is_self_revoke(&json!({"selfRevoke":value})));
            for key in ["expectedCredentialId", "deviceToken"] {
                let body = json!({"id":link.device, (key):value, "selfRevoke":false});
                assert!(is_self_revoke(&body));
                assert_eq!(
                    post_revoke(&app, body).await["reason"],
                    "credential_mismatch"
                );
            }
        }
        assert_eq!(
            post_revoke(&app, json!({"id":link.device,"selfRevoke":true})).await["reason"],
            "proof_required"
        );
        let body = json!({"id":link.device, "expectedCredentialId":link.credential});
        assert_eq!(post_revoke(&app, body.clone()).await["revoked"], true);
        assert_eq!(post_revoke(&app, body).await["reason"], "already_revoked");
        let status:(String, bool)=sqlx::query_as("SELECT c.status,r.decision IS NULL AND r.evidence_hash IS NULL
            FROM app.device_calls c JOIN app.device_receipt_reviews r ON r.wid=c.wid AND r.call_id=c.id WHERE c.id='logout'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(status, ("unknown".into(), true));
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .device_effect(&link.device, "logout")
                .await
                .unwrap(),
            Some(EffectState::Unknown)
        );
    }
    isolated(run).await
}

#[tokio::test]
async fn owner_removal_closes_unknown_and_releases_screen_and_conversation() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let (fixture, link) = pending_call(&db, &store, &ctx, &f, &"d".repeat(64), "removed").await;
        let app = device_app(&store, &ctx, &link.device);
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let other = attach(&mut tx, &"e".repeat(64)).await;
        tx.mark_interrupted(None, Some("removed"), true, &fixture)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        db.seed(&store,&ctx,&f,"UPDATE app.device_dispatch SET read_only=false WHERE id='removed';
            INSERT INTO app.device_resource_leases SELECT wid,device_id,'screen',task_id,1 FROM app.device_dispatch WHERE id='removed'").await;
        let attempt = async |target: &Link, write: bool, conversation: &str| {
            let call_id = if target.device == link.device {
                "new-op-link"
            } else {
                "new-op-other"
            };
            db.seed(&store, &ctx, &f, &tool_parent(&target.device, call_id))
                .await;
            let mut tx = store.write(&ctx, &f).await.unwrap();
            let mut op = fixture.prepare(&mut tx, call_id).await.unwrap();
            op.device = target.device.clone();
            op.conversation = conversation.into();
            if write {
                op.tool = "device.computer".into();
                op.args = json!({"operation":"click"});
            }
            let k = tx
                .device_intent("device.call", &op.id, &op.device)
                .await
                .unwrap();
            let a = tx.device_claim(&k).await.unwrap();
            tx.begin_device_call(target, &a, &op).await
        };
        // Read-only inspection remains available even with an offline journal.
        attempt(&link, false, "c").await.unwrap();
        assert!(attempt(&link, true, "c").await.is_err());
        attempt(&other, false, "c").await.unwrap();
        attempt(&other, true, "unrelated").await.unwrap();
        assert!(
            matches!(attempt(&other,true,"c").await,Err(CoreError::Legacy{message,..}) if message.contains("重连原设备") && message.contains("设备页移除"))
        );
        let logout =
            json!({"id":link.device,"selfRevoke":true,"expectedCredentialId":link.credential});
        assert_eq!(post_revoke(&app, logout).await["revoked"], true);
        let open:(String,String,bool,i64)=sqlx::query_as("SELECT d.status,c.status,r.decision IS NULL AND r.evidence_hash IS NULL AND r.reviewer_hash IS NULL,
            (SELECT count(*) FROM app.device_resource_leases WHERE resource='screen')
            FROM app.device_calls c JOIN app.device_receipt_reviews r ON r.wid=c.wid AND r.call_id=c.id
            JOIN app.devices d ON d.wid=c.wid AND d.id=c.device_id WHERE c.id='removed'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(open, ("revoked".into(), "unknown".into(), true, 1));
        assert!(
            matches!(attempt(&other,true,"c").await,Err(CoreError::Legacy{message,..}) if message.contains("重连原设备"))
        );
        assert_eq!(
            post_revoke(&app, json!({"id":link.device})).await["revoked"],
            true
        );
        let review:(String,bool,i64)=sqlx::query_as("SELECT decision,evidence_hash IS NOT NULL AND reviewer_hash IS NOT NULL,(SELECT count(*) FROM app.device_resource_leases) FROM app.device_receipt_reviews WHERE call_id='removed'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(review, ("closed_unknown".into(), true, 0));
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .device_effect(&link.device, "removed")
                .await
                .unwrap(),
            Some(EffectState::Cancelled)
        );
        attempt(&other, true, "c").await.unwrap();
    }
    isolated(run).await
}

fn connection(link: Link) -> (Arc<Connection>, mpsc::Receiver<Outbound>) {
    let (send, rx) = mpsc::channel(1);
    (
        Arc::new(Connection {
            link,
            send,
            call_order: Default::default(),
            preview: watch::channel(None).0,
            cancel: mpsc::channel(1).0,
            reconcile_stop: Default::default(),
            cli_data: mpsc::channel(256).0,
            cli_eof: Default::default(),
            shutdown: Default::default(),
            cli_done: watch::channel(None).0,
            ping: Default::default(),
            stop: Default::default(),
            live: Mutex::new(Live {
                synced: true,
                ..Default::default()
            }),
            queue: Default::default(),
        }),
        rx,
    )
}
#[tokio::test]
async fn revoke_rechecks_racing_install_and_expired_non_phone() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let (c, _rx) = connection(attach(&mut tx, &"a".repeat(64)).await);
        tx.commit().await.unwrap();
        let app = device_app(&store, &ctx, &c.link.device);
        let g = app.service::<Gateway>().unwrap();
        let r = Request {
            app: &app,
            ctx: &ctx,
            fence: &f,
            call: &call(),
            g: &g,
        };
        store
            .read(&ctx)
            .await
            .unwrap()
            .check_device_connection(&c.link)
            .await
            .unwrap();
        let mut blocked = store.write(&ctx, &f).await.unwrap();
        blocked
            .rename_device(&c.link.device, "renamed")
            .await
            .unwrap();
        let revocation = r.revoke(&c.link.device, &Value::Null);
        tokio::pin!(revocation);
        assert!(
            timeout(Duration::from_millis(80), &mut revocation)
                .await
                .is_err()
        );
        g.links
            .lock()
            .unwrap()
            .insert(c.link.device.clone(), c.clone());
        blocked.commit().await.unwrap();
        assert_eq!(revocation.await.unwrap()["revoked"], true);
        assert!(c.stop.is_cancelled());
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .check_device_connection(&c.link)
                .await
                .is_err()
        );
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let expired = attach(&mut tx, &"b".repeat(64)).await;
        tx.commit().await.unwrap();
        db.seed(&store,&ctx,&f,"UPDATE app.device_credentials SET issued_at=1, access_expires_at=2 WHERE status='active'").await;
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .check_device_connection(&expired)
                .await
                .is_err()
        );
        assert!(
            store
                .write(&ctx, &f)
                .await
                .unwrap()
                .guard_connection(&expired)
                .await
                .is_err()
        );
    }
    isolated(run).await
}

#[tokio::test]
async fn upgrade_failed_queue_and_newer_reconnect() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let (c, mut rx) = connection(attach(&mut tx, &"a".repeat(64)).await);
        tx.commit().await.unwrap();
        let id = &c.link.device;
        let app = device_app(&store, &ctx, id);
        let g = app.service::<Gateway>().unwrap();
        g.links.lock().unwrap().insert(id.clone(), c.clone());
        let r = Request {
            app: &app,
            ctx: &ctx,
            fence: &f,
            call: &call(),
            g: &g,
        };
        c.live.lock().unwrap().info =
            Some(json!({"canRemoteUpgrade":false,"cannotUpgradeReason":"custom package"}));
        assert!(
            matches!(upgrade::manage(&r,id,&json!({}),true).await,Err(ApiError(CoreError::Legacy{message,..})) if message=="custom package")
        );
        c.live.lock().unwrap().info =
            Some(json!({"version":"1.9.0","canRemoteUpgrade":true,"updatePlatform":"linux-x64"}));
        c.frame(json!({})).unwrap();
        assert!(upgrade::manage(&r, id, &json!({}), true).await.is_err());
        let state = r
            .devices(Some(id))
            .await
            .unwrap()
            .pop()
            .unwrap()
            .upgrade
            .unwrap();
        assert_eq!(state["phase"], "failed");
        let key = core_store::domains::devices::operation_key(
            "device.upgrade",
            state["requestId"].as_str().unwrap(),
            id,
        )
        .unwrap();
        use core_store::ReadTx;
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&key)
                .await
                .unwrap(),
            Some(EffectState::Failed)
        );
        rx.try_recv().unwrap();
        assert!(upgrade::manage(&r, id, &json!({}), true).await.is_ok());
        let active = r
            .devices(Some(id))
            .await
            .unwrap()
            .pop()
            .unwrap()
            .upgrade
            .unwrap();
        let progress = json!({"requestId":active["requestId"],"phase":"installing"});
        let report = core_store::domains::devices::UpgradeProgress {
            link: &c.link,
            owner: &g.owner,
            input: &progress,
            observed_ms: now_ms(),
        };
        for _ in 0..2 {
            store.register_result(&ctx, &f, &report).await.unwrap();
        }
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let receipt = upgrade::connected(&mut tx, &g.owner, &c.link, &json!({"version":"2.1.0"}))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(receipt.before["phase"], "installing");
        tx.commit().await.unwrap();
        for _ in 0..2 {
            store.register_result(&ctx, &f, &receipt).await.unwrap();
        }
        store.register_result(&ctx, &f, &report).await.unwrap();
        assert_eq!(
            r.devices(Some(id))
                .await
                .unwrap()
                .pop()
                .unwrap()
                .upgrade
                .unwrap()["phase"],
            "succeeded"
        );

        // Replace the operation after hello has taken its snapshot. Only
        // this conflict is benign. A stale socket must still fail the check.
        let mut replacement = active;
        replacement["requestId"] = json!("new-upgrade");
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.device_upgrade(id, Some(&replacement)).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            store.register_result(&ctx, &f, &receipt).await,
            Err(CoreError::Conflict)
        );
        upgrade::register_reconnect(&app, &ctx, &f, &receipt)
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.guard_connection(&c.link).await.unwrap();
        assert_eq!(
            tx.devices(&g.owner, Some(id))
                .await
                .unwrap()
                .pop()
                .unwrap()
                .upgrade,
            Some(replacement)
        );
        assert!(tx.device_disconnect(&c.link).await.unwrap());
        tx.commit().await.unwrap();
        assert_eq!(
            upgrade::register_reconnect(&app, &ctx, &f, &receipt).await,
            Err(CoreError::Forbidden)
        );
    }
    isolated(run).await
}

#[tokio::test]
async fn full_socket_cleans_pending_and_does_not_block_other_cancellations() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store, &ctx, &f, CALL_PARENTS).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let (first, _full) = connection(attach(&mut tx, &"a".repeat(64)).await);
        tx.commit().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            &tool_parent(&first.link.device, "blocked"),
        )
        .await;
        let app = device_app(&store, &ctx, &first.link.device);
        let gateway = app.service::<Gateway>().unwrap();
        first.frame(json!({})).unwrap();
        gateway
            .links
            .lock()
            .unwrap()
            .insert(first.link.device.clone(), first.clone());
        assert!(
            Gateway::execute(&app, &ctx, &f, "blocked", &first.link.device, &call())
                .await
                .is_err()
        );
        assert!(first.live.lock().unwrap().pending.is_empty());
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .device_effect(&first.link.device, "blocked")
                .await
                .unwrap(),
            None
        );
        let (_, offline) = pending_call(&db, &store, &ctx, &f, &"c".repeat(64), "offline").await;
        let (_, other) = pending_call(&db, &store, &ctx, &f, &"b".repeat(64), "other").await;
        let (mut second, _control) = connection(other);
        let (cancel, mut rx) = mpsc::channel(1);
        Arc::get_mut(&mut second).unwrap().cancel = cancel;
        gateway
            .links
            .lock()
            .unwrap()
            .insert(second.link.device.clone(), second);
        Gateway::cancel_task(&app, &ctx, &f, "task").await.unwrap();
        let msg = rx.try_recv().expect("missing cancellation");
        let frame: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
        assert_eq!(frame["type"], "cancel");
        assert_eq!(frame["callId"], "other");
        assert!(rx.try_recv().is_err());
        use core_store::{ReadTx, domains::devices::operation_key};
        let mut read = store.read(&ctx).await.unwrap();
        let cancel = operation_key("device.cancel", "offline", &offline.device).unwrap();
        assert_eq!(
            read.effect_state(&cancel).await.unwrap(),
            Some(EffectState::Cancelled)
        );
        assert_eq!(
            read.device_effect(&offline.device, "offline")
                .await
                .unwrap(),
            Some(EffectState::Unknown)
        );
        assert!(
            read.pending_device_reviews(&owner())
                .await
                .unwrap()
                .iter()
                .any(|review| review.call == "offline" && review.device == offline.device)
        );
    }
    isolated(run).await
}

async fn open_device(addr: std::net::SocketAddr, token: &str) -> Client {
    let mut request = format!("ws://{addr}/dcp/v1/connect")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    tokio_tungstenite::connect_async(request).await.unwrap().0
}
pub(crate) async fn connect_device(addr: std::net::SocketAddr, token: &str) -> Client {
    let mut node = open_device(addr, token).await;
    node.send(Wire::text(hello().to_string())).await.unwrap();
    assert_eq!(json_frame(&mut node).await["type"], "bound");
    node
}

#[path = "cli_write_tests.rs"]
mod cli_write_tests;
#[path = "result_tests.rs"]
mod result_tests;
use result_tests::{add_mask, prepared, vault_key};
#[path = "batch_tests.rs"]
mod batch_tests;
#[path = "reconnect_tests.rs"]
mod reconnect_tests;

#[tokio::test]
async fn delayed_socket_close_leaves_the_replacement_connected() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let pair = tx
            .pair_device(&owner(), "test", None, "linux", None, &[])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let app = device_app(&store, &ctx, &pair.device_id);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let server = tokio::spawn(http::serve(
            listener,
            http::router(&[ROUTES], app.clone()),
            stop.clone(),
        ));
        let gateway = app.service::<Gateway>().unwrap();
        let device = &pair.device_id;
        let mut first = connect_device(addr, &pair.token).await;
        let old = gateway.connection(device).unwrap().link.socket;
        let mut second = connect_device(addr, &pair.token).await;
        let current = gateway.connection(device).unwrap().link.socket;
        assert_ne!(current, old);
        assert!(!gateway.close_socket(device, old));
        assert!(!gateway.close_socket("missing", current));
        assert!(matches!(receive(&mut first).await, Wire::Close(_)));
        assert!(gateway.online(device));
        // Complete a round trip before closing. A server-initiated ping
        // would leave a client pong queued until the next read.
        let ping = Bytes::from_static(b"still connected");
        second.send(Wire::Ping(ping.clone())).await.unwrap();
        assert_eq!(receive(&mut second).await, Wire::Pong(ping));

        assert!(gateway.close_socket(device, current));
        assert!(!gateway.close_socket(device, current));
        assert!(matches!(receive(&mut second).await, Wire::Close(_)));
        assert!(!gateway.online(device));
        let mut third = connect_device(addr, &pair.token).await;
        gateway.close(device);
        assert!(matches!(receive(&mut third).await, Wire::Close(_)));
        stop.cancel();
        server.await.unwrap().unwrap();
    }
    isolated(run).await
}

#[tokio::test]
async fn stalled_stop_queue_disconnects_and_replays_only_the_stop_on_reconnect() {
    async fn run(db: Database) {
        use core_store::{ReadTx, domains::devices::operation_key};
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let pair = tx
            .pair_device(&owner(), "test", None, "linux", None, &[])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        db.seed(&store, &ctx, &f, CALL_PARENTS).await;
        db.seed(&store, &ctx, &f, &tool_parent(&pair.device_id, "stalled"))
            .await;
        let app = device_app(&store, &ctx, &pair.device_id);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let server = tokio::spawn(http::serve(
            listener,
            http::router(&[ROUTES], app.clone()),
            stop.clone(),
        ));
        let mut node = connect_device(addr, &pair.token).await;
        let work = {
            let (app, ctx, f, id) = (app.clone(), ctx.clone(), f.clone(), pair.device_id.clone());
            tokio::spawn(
                async move { Gateway::execute(&app, &ctx, &f, "stalled", &id, &call()).await },
            )
        };
        let cmd = json_frame(&mut node).await;
        assert_eq!(cmd["type"], "call");
        let g = app.service::<Gateway>().unwrap();
        let c = g.connection(&pair.device_id).unwrap();
        // Reserved permits cannot be drained by the real socket writer.
        let slots = c.cancel.try_reserve_many(c.cancel.max_capacity()).unwrap();
        let key = operation_key("device.cancel", "stalled", &pair.device_id).unwrap();
        let check = async {
            assert!(work.await.unwrap().is_err());
            // The writer lock is free while the sender waits for capacity.
            let mut tx = store.write(&ctx, &f).await.unwrap();
            assert_eq!(
                tx.effect_state(&key).await.unwrap(),
                Some(EffectState::Sending)
            );
            assert!(!c.stop.is_cancelled());
            tx.commit().await.unwrap();
        };
        let (result, ()) = tokio::join!(Gateway::cancel_task(&app, &ctx, &f, "task"), check);
        result.unwrap();
        assert!(c.stop.is_cancelled());
        assert!(matches!(receive(&mut node).await, Wire::Close(_)));
        drop(slots);
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(
            read.effect_state(&key).await.unwrap(),
            Some(EffectState::Unknown)
        );
        assert_eq!(
            read.device_effect(&pair.device_id, "stalled")
                .await
                .unwrap(),
            Some(EffectState::Unknown)
        );
        drop(read);
        // No app.tasks row in this fixture. Reconnect must use the durable
        // cancellation, even after the task has moved to review.
        let mut reconnected = connect_device(addr, &pair.token).await;
        let cancel = json!({"type":"cancel","callId":"stalled","argumentHash":cmd["argumentHash"]});
        assert_eq!(json_frame(&mut reconnected).await, cancel);
        assert_eq!(json_frame(&mut reconnected).await["type"], "reconcile");
        // The replacement already sent this stop in its handshake.
        // The very next frame must acknowledge the receipt.
        Gateway::cancel_task(&app, &ctx, &f, "task").await.unwrap();
        let result = json!({"type":"result","callId":"stalled","argumentHash":cmd["argumentHash"],"resultHash":hash("{}"),"result":{}});
        reconnected
            .send(Wire::text(result.to_string()))
            .await
            .unwrap();
        assert_eq!(json_frame(&mut reconnected).await["type"], "ack");
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&key)
                .await
                .unwrap(),
            Some(EffectState::Sent)
        );
        drop(reconnected);
        stop.cancel();
        server.await.unwrap().unwrap();
    }
    isolated(run).await
}

#[tokio::test]
async fn interrupted_cancel_delivery_retires_only_the_orphan_intent() {
    async fn run(db: Database) {
        use core_store::ReadTx;
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let (fixture, link) = pending_call(&db, &store, &ctx, &f, &"a".repeat(64), "lost").await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        // Simulate a cancellation committed before a crash. The outbox
        // guard intentionally forbids editing the age of a ready row.
        let key = &tx
            .enqueue(core_store::events::Effect {
                wid: db.wid,
                key: core_store::domains::devices::operation_key(
                    "device.cancel",
                    "lost",
                    &link.device,
                )
                .unwrap(),
                kind: "device.cancel".into(),
                payload_ref: "lost".into(),
                due_ms: now_ms() - 180_000,
            })
            .await
            .unwrap();
        tx.cancel_device_task("task", &fixture, None).await.unwrap();
        let fresh = tx
            .device_intent("device.cancel", "fresh", &link.device)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.sweep_devices(true, &fixture).await.unwrap();
        assert_eq!(
            tx.effect_state(&fresh).await.unwrap(),
            Some(EffectState::Ready)
        );
        let retry = tx
            .cancel_device_task("task", &fixture, None)
            .await
            .unwrap()
            .targets;
        assert_eq!(retry.len(), 1);
        assert_eq!(retry[0].3.as_str(), key.as_str());
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(
            read.effect_state(key).await.unwrap(),
            Some(EffectState::Cancelled)
        );
        assert_eq!(
            read.device_effect(&link.device, "lost").await.unwrap(),
            Some(EffectState::Unknown)
        );
        let reviews = read.pending_device_reviews(&owner()).await.unwrap();
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0].call, "lost");
    }
    isolated(run).await
}

#[tokio::test]
async fn directory_reconciles_before_retry_and_never_revives_a_revoked_token() {
    async fn run(db: Database) {
        use core_store::ReadTx;
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let link = attach(&mut tx, &"a".repeat(64)).await;
        tx.commit().await.unwrap();
        let app = device_app(&store, &ctx, &link.device);
        let g = app.service::<Gateway>().unwrap();
        let r = Request {
            app: &app,
            ctx: &ctx,
            fence: &f,
            call: &call(),
            g: &g,
        };
        r.sync_now(&link.device).await;
        let (key, observed) = store
            .read(&ctx)
            .await
            .unwrap()
            .next_directory_probe("", f.owner_boot())
            .await
            .unwrap()
            .unwrap();
        // No blind retry, even when an HTTP caller tries to sync immediately.
        r.sync_now(&link.device).await;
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
        r.probe_directory().await.unwrap();
        // The first reconciliation cleared attempt_id. A lost commit reply
        // must still replay that exact decision without requeueing twice.
        use core_store::domains::devices::DirectoryObservation;
        let record = DirectoryObservation {
            key: &key,
            attempt: observed,
            applied: false,
            receipt: None,
        };
        store.register_result(&ctx, &f, &record).await.unwrap();
        assert_eq!(
            store
                .register_result(
                    &ctx,
                    &f,
                    &DirectoryObservation {
                        applied: true,
                        ..record
                    }
                )
                .await,
            Err(CoreError::InputMismatch)
        );
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&key)
                .await
                .unwrap(),
            Some(EffectState::Ready)
        );
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.rename_device(&link.device, "new name").await.unwrap();
        tx.revoke_device(&owner(), &link.device, &Value::Null)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        tokio::time::sleep(Duration::from_millis(1050)).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        for _ in 0..3 {
            let (attempt, op) = tx.take_directory(None).await.unwrap().unwrap();
            assert!(
                matches!(op,Auxiliary::Directory{version:3,name,digest:None,..} if name=="new name")
            );
            tx.finish(&attempt, Outcome::Sent("removed")).await.unwrap();
        }
        assert!(tx.take_directory(None).await.unwrap().is_none());
        tx.commit().await.unwrap();
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&key)
                .await
                .unwrap(),
            Some(EffectState::Sent)
        );
        for page in 0..10 {
            db.seed(&store,&ctx,&f,&format!("INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at,attempt_id,claim_epoch,attempts,receipt_ref)
               SELECT app.current_wid(),n::text,'device.directory','fixture','sent',now(),gen_random_uuid(),1,1,'done'
               FROM generate_series({}, {}) n",page*1000+1,page*1000+1000)).await;
        }
        sqlx::query("ANALYZE app.outbox")
            .execute(&db.admin)
            .await
            .unwrap();
        for (clause, index) in [
            (
                "state='ready' AND due_at<=statement_timestamp() ORDER BY due_at,effect_key",
                "device_directory_ready",
            ),
            (
                "state='unknown' AND effect_key>'' ORDER BY effect_key",
                "device_directory_unknown",
            ),
        ] {
            let plan=sqlx::query_scalar::<_,String>(&format!("EXPLAIN (ANALYZE,COSTS OFF) SELECT effect_key FROM app.outbox WHERE wid=$1 AND kind='device.directory' AND {clause} LIMIT 1"))
                .bind(db.wid).fetch_all(&db.admin).await.unwrap().join("\n");
            assert!(plan.contains(index), "{plan}");
            eprintln!(
                "D04 10k outbox {index}, {}",
                plan.lines().last().unwrap_or_default()
            );
        }
    }
    isolated(run).await
}

#[tokio::test]
async fn signed_local_review_command_only_accepts_current_workspace_and_evidence() {
    use core_domain::domains::{
        devices::review::{Channel, Reply, Request},
        identity::Key,
    };
    use tokio::net::{TcpListener, TcpStream};
    async fn exchange(
        run: &jobs::Run,
        channel: &Channel,
        client: &Channel,
        request: Request,
    ) -> Result<Reply> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = async {
            let (mut s, _) = listener.accept().await.unwrap();
            review::serve(run, channel, &mut s).await
        };
        let request = async {
            let mut socket = TcpStream::connect(addr).await.unwrap();
            client.request(&mut socket, &request).await
        };
        let (result, reply) = tokio::join!(server, request);
        result?;
        reply
    }
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let (fixture, link) = pending_call(&db, &store, &ctx, &f, &"f".repeat(64), "admin").await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.sweep_devices(true, &fixture).await.unwrap();
        tx.commit().await.unwrap();
        let job = jobs::Run {
            state: device_app(&store, &ctx, &link.device),
            context: ctx,
            fence: f,
            stop: Default::default(),
            phase: jobs::Phase::Tick,
        };
        let channel = |wid, epoch, k| Channel {
            key: Key::new(&[k; 32]).unwrap(),
            wid,
            epoch,
        };
        let active = channel(db.wid, 1, 1);
        for wrong in [
            channel(db.wid, 2, 1),
            channel(Uuid::new_v4(), 1, 1),
            channel(db.wid, 1, 2),
        ] {
            assert!(
                exchange(&job, &active, &wrong, Request::List { after: None })
                    .await
                    .is_err()
            );
        }
        let Reply::Pending { reviews } =
            exchange(&job, &active, &active, Request::List { after: None })
                .await
                .unwrap()
        else {
            panic!("expected list")
        };
        assert_eq!(reviews.len(), 1);
        let close = || Request::Close {
            review: reviews[0].clone(),
            resolution: Resolution::ClosedUnknown,
            evidence_hash: hash("checked locally"),
        };
        assert!(matches!(
            exchange(&job, &active, &active, close()).await.unwrap(),
            Reply::Closed
        ));
        assert!(matches!(
            exchange(&job, &active, &active, close()).await.unwrap(),
            Reply::Conflict
        ));
        assert!(
            matches!(exchange(&job,&active,&active,Request::List{after:None}).await.unwrap(),Reply::Pending{reviews} if reviews.is_empty())
        );
    }
    isolated(run).await
}

#[tokio::test]
async fn active_grants_and_unknown_calls_use_partial_indexes() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let (fixture, link) =
            pending_call(&db, &store, &ctx, &f, &"a".repeat(64), "outstanding").await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.mark_interrupted(None, None, true, &fixture)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        // Each synthetic call checks its matching grant. Keep both inserts
        // within the normal transaction budget on a shared test server.
        const ROWS: usize = 10_000;
        const BATCH: usize = 100;
        for lo in (1..=ROWS).step_by(BATCH) {
            let hi = (lo + BATCH - 1).min(ROWS);
            db.seed(&store,&ctx,&f,&format!("INSERT INTO app.device_grants
                SELECT wid,'grant'||n,workspace_id,owner_user_id,bot_id,device_id,local_grant_id,2,scope_json,
                    CASE WHEN n%2=0 THEN 'stale' ELSE 'revoked' END,created_at,expires_at,version
                FROM app.device_grants CROSS JOIN generate_series({lo},{hi}) n WHERE status='active';
                INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,
                  runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,
                  target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
                SELECT wid,'call'||n,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,
                  runtime_session_id,assistant_entry_id,'call'||n,tool_name,tool_version,target_kind,
                  target_id,arguments_json,canonical_envelope,argument_hash,status,created_at
                FROM app.tool_calls CROSS JOIN generate_series({lo},{hi}) n WHERE id='outstanding';
                INSERT INTO app.device_calls(wid,id,workspace_id,owner_user_id,bot_id,target_kind,device_id,grant_id,local_grant_id,grant_version,
                  local_policy_version,status,delivery_count,lease_seq,deadline_at,created_at,version,result_in_tool)
                SELECT wid,'call'||n,workspace_id,owner_user_id,bot_id,target_kind,device_id,'grant'||n,local_grant_id,1,2,
                  'cancelled',1,1,deadline_at,created_at,1,false
                FROM app.device_calls CROSS JOIN generate_series({lo},{hi}) n WHERE id='outstanding'")).await;
            store.renew_current().await.unwrap();
        }
        for name in ["device_grants", "device_calls"] {
            sqlx::query(&format!("ANALYZE app.{name}"))
                .execute(&db.admin)
                .await
                .unwrap();
        }
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let (grant, calls) = tx.explain_device_guards(&link.device).await.unwrap();
        eprintln!("D04 device_grants_active plan\n{grant}");
        assert!(grant.contains("device_grants_active"), "{grant}");
        eprintln!("D04 device_calls_unknown plan\n{calls}");
        assert!(
            calls.contains("device_calls_native_unknown") || calls.contains("device_calls_unknown"),
            "{calls}"
        );
        assert!(!calls.contains("Seq Scan"), "{calls}");
        drop(tx); // EXPLAIN ANALYZE actually performs the UPDATE.
    }
    isolated(run).await
}

#[tokio::test]
async fn directory_probe_parks_after_eight_failures_until_owner_updates_device() {
    async fn run(db: Database) {
        use core_store::ReadTx;
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let link = attach(&mut tx, &"c".repeat(64)).await;
        let (a, _) = tx
            .take_directory(Some(&link.device))
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.finish(&a, Outcome::Unknown).await.unwrap();
        tx.commit().await.unwrap();
        for i in 1..=8 {
            let mut tx = store.write(&ctx, &f).await.unwrap();
            assert!(
                tx.next_directory_probe("", f.owner_boot())
                    .await
                    .unwrap()
                    .is_some()
            );
            tx.defer_directory_probe(&a.key, a.attempt_id)
                .await
                .unwrap();
            assert!(
                tx.next_directory_probe("", f.owner_boot())
                    .await
                    .unwrap()
                    .is_none()
            );
            tx.commit().await.unwrap();
            let (checks,delay):(i32,f64)=sqlx::query_as("SELECT checks,extract(epoch FROM next_check-clock_timestamp())::float8 FROM app.device_directory_probe").fetch_one(&db.admin).await.unwrap();
            assert_eq!(checks, i);
            let target = f64::from(5 << (i - 1));
            assert!((target - 2.0..=target).contains(&delay));
            db.seed(&store,&ctx,&f,"UPDATE app.device_directory_probe SET next_check=clock_timestamp()-interval '1 minute'").await;
        }
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(
            tx.next_directory_probe("", f.owner_boot())
                .await
                .unwrap()
                .is_none()
        );
        assert!(tx.take_directory(None).await.unwrap().is_none());
        tx.rename_device(&link.device, "renamed").await.unwrap();
        assert_eq!(
            tx.next_directory_probe("", f.owner_boot())
                .await
                .unwrap()
                .unwrap()
                .0
                .as_str(),
            a.key.as_str()
        );
        assert_eq!(
            tx.effect_state(&a.key).await.unwrap(),
            Some(EffectState::Unknown)
        );
        tx.commit().await.unwrap();
    }
    isolated(run).await
}

#[tokio::test]
async fn revoked_directory_gets_a_fresh_probe_budget_after_restart() {
    use core_store::ReadTx;
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let link = attach(&mut tx, &"d".repeat(64)).await;
        let (initial, _) = tx
            .take_directory(Some(&link.device))
            .await
            .unwrap()
            .unwrap();
        tx.finish(&initial, Outcome::Sent("bound")).await.unwrap();
        tx.revoke_device(&owner(), &link.device, &Value::Null)
            .await
            .unwrap();
        let (a, op) = tx
            .take_directory(Some(&link.device))
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(op, Auxiliary::Directory { digest: None, .. }));
        tx.finish(&a, Outcome::Unknown).await.unwrap();
        for _ in 0..8 {
            tx.defer_directory_probe(&a.key, a.attempt_id)
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .next_directory_probe("", fence.owner_boot())
                .await
                .unwrap()
                .is_none()
        );
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE boot IS NOT NULL")
            .execute(&db.admin).await.unwrap();
        let next = db.fresh_store().await;
        let f = ctx.claim(&next, &call()).await.unwrap();
        assert_ne!(fence.owner_boot(), f.owner_boot());
        let mut read = next.read(&ctx).await.unwrap();
        let (key, attempt) = read
            .next_directory_probe("", f.owner_boot())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(key.as_str(), a.key.as_str());
        assert_eq!(attempt, a.attempt_id);
        drop(read);
        let mut tx = next.write(&ctx, &f).await.unwrap();
        tx.defer_directory_probe(&key, attempt).await.unwrap();
        tx.commit().await.unwrap();
        let (n, boot): (i32, Uuid) =
            sqlx::query_as("SELECT checks,owner_boot FROM app.device_directory_probe")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!((n, boot), (1, f.owner_boot()));
        db.seed(&next,&ctx,&f,"UPDATE app.device_directory_probe SET next_check=clock_timestamp()-interval '1 minute'").await;
        let app = device_app(&next, &ctx, "native");
        let g = app.service::<Gateway>().unwrap();
        let request = Request {
            app: &app,
            g: &g,
            ctx: &ctx,
            call: &call(),
            fence: &f,
        };
        request.probe_directory().await.unwrap();
        let mut read = next.read(&ctx).await.unwrap();
        assert_eq!(
            read.effect_state(&key).await.unwrap(),
            Some(EffectState::Sent)
        );
        assert!(
            read.next_directory_probe("", f.owner_boot())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            read.devices(&owner(), Some(&link.device)).await.unwrap()[0].status,
            "revoked"
        );
        assert!(read.check_device_connection(&link).await.is_err());
    }
    isolated(run).await
}

#[tokio::test]
async fn device_pair_only_retries_after_negative_probe_and_recovers_lost_ack() {
    use core_store::ReadTx;
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let ticket = tx.pairing_code("node").await.unwrap();
        tx.commit().await.unwrap();
        assert!(
            ticket
                .confirmed(&mut store.read(&ctx).await.unwrap())
                .await
                .unwrap()
                .is_none()
        );
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let (first, op) = tx.take_directory(None).await.unwrap().unwrap();
        let Auxiliary::PairDirectory {
            registration: PairRegistration {
                digest, expires, ..
            },
            ..
        } = op
        else {
            panic!("missing pair")
        };
        assert_eq!(expires, ticket.expires());
        assert_eq!(
            first.payload_ref,
            PairRegistration::locator(&digest, expires)
        );
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.finish(&first, Outcome::Unknown).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(tx.take_directory(None).await.unwrap().is_none());
        drop(tx);
        assert!(
            ticket
                .confirmed(&mut store.read(&ctx).await.unwrap())
                .await
                .unwrap()
                .is_none()
        );
        let app = device_app(&store, &ctx, "not-received");
        let g = app.service::<Gateway>().unwrap();
        let r = Request {
            app: &app,
            ctx: &ctx,
            fence: &f,
            call: &call(),
            g: &g,
        };
        r.probe_directory().await.unwrap();
        // The guarded reconciliation schedules a one-second backoff.
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&first.key)
                .await
                .unwrap(),
            Some(EffectState::Ready)
        );
        tokio::time::sleep(Duration::from_millis(1050)).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let (retry, op) = tx.take_directory(None).await.unwrap().unwrap();
        assert!(
            matches!(op,Auxiliary::PairDirectory{registration:p,..} if p.digest==digest && p.expires==expires && p.attempt==retry.attempt_id)
        );
        assert_eq!(retry.key.as_str(), first.key.as_str());
        assert_ne!(retry.attempt_id, first.attempt_id);
        tx.commit().await.unwrap();
        // The registration reached G, but W died before receiving the ACK.
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE boot IS NOT NULL").execute(&db.admin).await.unwrap();
        let next = db.fresh_store().await;
        let fence = ctx.claim(&next, &call()).await.unwrap();
        assert_ne!(f.owner_boot(), fence.owner_boot());
        let mut tx = next.write(&ctx, &fence).await.unwrap();
        tx.recover_effects().await.unwrap();
        assert!(tx.take_directory(None).await.unwrap().is_none());
        tx.commit().await.unwrap();
        assert!(
            ticket
                .confirmed(&mut next.read(&ctx).await.unwrap())
                .await
                .unwrap()
                .is_none()
        );
        let app = device_app(&next, &ctx, "native");
        let g = app.service::<Gateway>().unwrap();
        let r = Request {
            app: &app,
            ctx: &ctx,
            fence: &fence,
            call: &call(),
            g: &g,
        };
        r.probe_directory().await.unwrap();
        let mut read = next.read(&ctx).await.unwrap();
        assert_eq!(
            read.effect_state(&retry.key).await.unwrap(),
            Some(EffectState::Sent)
        );
        // A new boot can reconcile the old attempt but cannot deliver
        // the old process's in-memory response.
        drop(read);
        assert!(
            confirmed_pairing(&next, &ctx, ticket, &call())
                .await
                .is_err()
        );
    }
    isolated(run).await
}

#[tokio::test]
async fn device_pair_needs_exact_receipt_live_code_and_original_context() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        for mode in [
            "wrong-key",
            "wrong-attempt",
            "wrong-wid",
            "wrong-expiry",
            "wrong-digest",
            "generic",
            "failed",
            "expired",
            "consumed",
            "foreign",
        ] {
            let mut tx = store.write(&ctx, &f).await.unwrap();
            let ticket = tx.pairing_code("").await.unwrap();
            let (attempt, op) = tx.take_directory(None).await.unwrap().unwrap();
            let Auxiliary::PairDirectory {
                mut registration, ..
            } = op
            else {
                panic!("pair")
            };
            tx.commit().await.unwrap();
            let mut tx = store.write(&ctx, &f).await.unwrap();
            let key = if mode == "wrong-key" {
                "different"
            } else {
                attempt.key.as_str()
            };
            let wid = if mode == "wrong-wid" {
                Uuid::new_v4()
            } else {
                ctx.wid()
            };
            if mode == "wrong-attempt" {
                registration.attempt = Uuid::new_v4()
            }
            if mode == "wrong-expiry" {
                registration.expires += 1
            }
            if mode == "wrong-digest" {
                registration.digest = hash("different")
            }
            let proof = registration.receipt(wid, key, true);
            let result = match mode {
                "generic" => Outcome::Sent("directory"),
                "failed" => Outcome::Failed,
                _ => Outcome::Sent(&proof),
            };
            tx.finish(&attempt, result).await.unwrap();
            tx.commit().await.unwrap();
            if mode == "expired" {
                db.seed(
                    &store,
                    &ctx,
                    &f,
                    "UPDATE app.device_pair_codes SET expires_at=1",
                )
                .await;
            }
            if mode == "consumed" {
                assert!(
                    ticket
                        .confirmed(&mut store.read(&ctx).await.unwrap())
                        .await
                        .unwrap()
                        .is_some()
                );
                // Model a racing consumer between the wait and final disclosure.
                // The signed integration fixture exercises the actual claim.
                db.seed(&store, &ctx, &f, "DELETE FROM app.device_pair_codes")
                    .await;
            }
            let other = Fixture {
                ctx: ctx.clone(),
                device: "foreign".into(),
                count: AtomicUsize::new(0),
            };
            let (parts, _) = axum::http::Request::new(()).into_parts();
            let peer =
                http::RequestAuth::authorize(&other, RouteId("/dcp/v1/connect"), &parts, &call())
                    .await
                    .unwrap();
            let issuer = if mode == "foreign" { &peer } else { &ctx };
            assert!(
                confirmed_pairing(&store, issuer, ticket, &call())
                    .await
                    .is_err(),
                "{mode}"
            );
        }
        for mode in ["generic-ok", "outage"] {
            let mut tx = store.write(&ctx, &f).await.unwrap();
            let ticket = tx.pairing_code("").await.unwrap();
            tx.commit().await.unwrap();
            let app = device_app(&store, &ctx, mode);
            let g = app.service::<Gateway>().unwrap();
            let request = Request {
                app: &app,
                ctx: &ctx,
                fence: &f,
                call: &call(),
                g: &g,
            };
            assert!(request.send_directory(None).await.unwrap());
            request.probe_directory().await.unwrap();
            assert!(!request.send_directory(None).await.unwrap());
            let mut short = call();
            short.deadline = Instant::now() + Duration::from_millis(75);
            assert!(
                confirmed_pairing(&store, &ctx, ticket, &short)
                    .await
                    .is_err()
            );
        }
    }
    isolated(run).await
}
