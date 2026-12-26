use super::*;
use crate::http;
use core_domain::{
    access::{Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification},
    domains::{
        cli_environment::{
            calls::{self, Commands, Family, Live, LiveSessions, Reply},
            sessions::{Branch, Link, Parent, Snapshot, Switch},
        },
        sync_push::now_ms,
    },
    ports::Authorize,
};
use core_store::postgres::fixture::{call, isolated};
use core_wire::{
    internal::{RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use std::{
    collections::HashMap,
    sync::atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

struct Fake {
    wid: Uuid,
    socket: Uuid,
    exec: AtomicUsize,
    replay: AtomicUsize,
    generation: AtomicUsize,
}
impl GrantVerifier for Fake {
    async fn verify(&self, r: Verification<'_>, _: &Call) -> Result<Grant> {
        let (principal, session) = if r.envelope.session_id.is_some() {
            (
                Principal::User("local-owner".into()),
                Some(Session {
                    id: "human".into(),
                    version: 1,
                }),
            )
        } else {
            (Principal::Device("a".into()), None)
        };
        Ok(r.grant(
            RouteTarget {
                wid: self.wid,
                target: Target::Workspace,
            },
            principal,
            Default::default(),
            1,
            session,
        ))
    }
}
impl Fake {
    async fn context(
        &self,
        route: RouteId,
        method: &str,
        device: bool,
        c: &Call,
    ) -> Result<WorkspaceContext> {
        let request = RouteEnvelope {
            version: 1,
            target: Target::Workspace,
            wid: self.wid,
            route: format!("{method} {}", route.0),
            session_id: (!device).then(|| "human".into()),
            session_version: (!device).then_some(1),
            cut_epoch: 1,
            request_id: Uuid::new_v4(),
            deadline: now_ms() + 10000,
            nonce: "D24".into(),
        };
        self.check(
            SignedEnvelope {
                raw: &serde_json::to_vec(&request).unwrap(),
                signature: b"test",
            },
            method,
            route,
            c,
        )
        .await
    }
}
impl http::RequestAuth for Fake {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        p: &'a axum::http::request::Parts,
        c: &'a Call,
    ) -> Pending<'a, WorkspaceContext> {
        Box::pin(self.context(route, p.method.as_str(), false, c))
    }
}
impl Executor for Fake {
    fn link(&self, w: Uuid, d: &str) -> Option<Link> {
        (w == self.wid && d == "a").then(|| Link {
            socket: self.socket,
            features: vec!["models".into(), "accounts".into()],
            syncing: false,
        })
    }
    fn op<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        _: Uuid,
        socket: Uuid,
        op: Operation<'a>,
        _: &'a Call,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            assert_eq!(ctx.wid(), self.wid);
            assert_eq!(socket, self.socket);
            assert_eq!(op.device, "a");
            match op.name {
                "models" => Ok(json!({"models":[{"id":"pi/local"}]})),
                "auth_start" => Ok(
                    json!({"flow":{"flowId":"f","method":"apikey","accountId":"same","engine":"pi","phase":"code_input","updatedAt":1}}),
                ),
                "auth_submit" => Err(cli(Code::Conflict, "SYNTHETIC-INPUT")),
                "auth_cancel" => Ok(json!({"ok":true})),
                _ => Err(CoreError::Invalid),
            }
        })
    }
    fn receipt<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: Uuid,
        _: &'a Call,
    ) -> Pending<'a, Option<Value>> {
        Box::pin(async { Ok(None) })
    }
    fn publish(&self, w: Uuid, d: &str, event: Value) {
        assert_eq!(w, self.wid);
        assert_eq!(d, "a");
        assert!(!event.to_string().contains("SYNTHETIC-INPUT"))
    }
    fn capability(&self, w: Uuid, _: &str, s: Uuid, _: Value) {
        assert_eq!(w, self.wid);
        assert_eq!(s, self.socket)
    }
}
impl Sessions<PgRead, PgWrite> for Fake {
    fn referenced<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, id: &'a str) -> Pending<'a, bool> {
        Box::pin(async move { Ok(id == "bound") })
    }
    fn cwd<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Option<String>> {
        Box::pin(async { Ok(Some("/repo".into())) })
    }
    fn parent<'a>(&'a self, _: &'a mut PgWrite, key: &'a str) -> Pending<'a, Parent> {
        Box::pin(async move {
            Ok(Parent {
                id: key.to_owned(),
                depth: 0,
                device: "a".into(),
            })
        })
    }
    fn branch<'a>(
        &'a self,
        _: &'a mut PgWrite,
        p: Parent,
        _: Branch<'a>,
        _: String,
    ) -> Pending<'a, Value> {
        Box::pin(async move { Ok(json!({"id":"child","parentId":p.id,"version":1})) })
    }
    fn snapshot<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, Snapshot> {
        Box::pin(async { Err(CoreError::NotFound) })
    }
    fn apply<'a>(&'a self, _: &'a WorkspaceContext, _: Switch, _: &'a Call) -> Pending<'a, Value> {
        Box::pin(async { Err(CoreError::NotFound) })
    }
    fn terminal<'a>(
        &'a self,
        _: &'a mut PgRead,
        key: &'a str,
    ) -> Pending<'a, Option<sessions::Terminal>> {
        Box::pin(async move {
            Ok(Some(sessions::Terminal {
                current: key.into(),
                permissions: None,
                pending: None,
            }))
        })
    }
    fn materialize<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        key: &'a str,
        _: sessions::TerminalPlan,
        _: &'a Call,
    ) -> Pending<'a, Value> {
        Box::pin(async move { Ok(json!({"key":key})) })
    }
}
impl stats::Identity for Fake {
    fn owner<'a>(&'a self, _: &'a mut PgRead) -> Pending<'a, Option<stats::Owner>> {
        Box::pin(async { Ok(None) })
    }
}
impl Audit for Fake {
    fn record<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'static str,
        _: &'static str,
        _: &'a str,
        info: Value,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            assert!(!info.to_string().contains("SYNTHETIC-INPUT"));
            Ok(())
        })
    }
}
impl LiveSessions for Fake {
    fn confirm<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a Live,
        card: calls::Confirmation<'a>,
        _: &'a Call,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            assert_eq!(ctx.wid(), self.wid);
            assert_eq!(live.socket, self.socket);
            assert_eq!(card.tool, "nexbot:memory:confirm");
            assert_eq!(card.preview.version, 3);
            assert!(!card.receipt.is_empty());
            if card.preview.id == "stale" {
                self.generation.fetch_add(1, Ordering::SeqCst);
                return Ok(true);
            }
            Ok(card.preview.id == "visible")
        })
    }
    fn lookup<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        key: &'a str,
        socket: Uuid,
    ) -> Pending<'a, Option<Live>> {
        Box::pin(async move {
            Ok(Some(Live {
                group: if key.ends_with(":shared") {
                    calls::GroupScope::External
                } else {
                    calls::GroupScope::Personal
                },
                key: key.into(),
                socket,
                generation: Uuid::from_u128(self.generation.load(Ordering::SeqCst) as u128),
                stopped: key.ends_with(":closed"),
                live_in: "background".into(),
                via: "rpc".into(),
                started_or_continued: true,
                project: Some("project".into()),
            }))
        })
    }
}
fn response(id: &str) -> Reply {
    Reply {
        text: Some(id.into()),
        error: None,
        data: None,
        undelivered: None,
    }
}
impl Commands for Fake {
    fn preview<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a Live,
        req: &'a calls::Request<'_>,
        _: &'a Call,
    ) -> Pending<'a, calls::Preview> {
        Box::pin(async move {
            Ok(calls::Preview {
                id: text(&req.args["id"], 100)?.into(),
                version: 3,
                summary: "note".into(),
                detail: "fixture".into(),
            })
        })
    }
    fn execute<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        live: &'a Live,
        req: &'a calls::Request<'_>,
        id: &'a str,
        _: &'a Call,
    ) -> Pending<'a, Reply> {
        Box::pin(async move {
            assert_eq!(live.key, "a:pi:s");
            if req.confirmation_tool().is_some() {
                assert_eq!(req.approved(), Some(("visible", 3)))
            }
            self.exec.fetch_add(1, Ordering::SeqCst);
            Ok(response(id))
        })
    }
    fn replay<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a Live,
        _: &'a calls::Request<'_>,
        id: &'a str,
        _: &'a Call,
    ) -> Pending<'a, Reply> {
        Box::pin(async move {
            self.replay.fetch_add(1, Ordering::SeqCst);
            Ok(response(id))
        })
    }
}
async fn request(app: &axum::Router, path: &str, data: Option<Value>) -> (u16, Value) {
    let method = if data.is_some() { "POST" } else { "GET" };
    let req = axum::http::Request::builder()
        .method(method)
        .uri(format!("/api/cli-agents/{path}"))
        .header("Content-Type", "application/json")
        .body(axum::body::Body::from(
            data.map(|v| v.to_string()).unwrap_or_default(),
        ))
        .unwrap();
    let result = app.clone().oneshot(req).await.unwrap();
    let status = result.status().as_u16();
    let b = axum::body::to_bytes(result.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (status, serde_json::from_slice(&b).unwrap())
}

#[tokio::test]
async fn workspace_routes_and_nex_receipts() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let fake = Arc::new(Fake {
            socket: Uuid::new_v4(),
            wid: db.wid,
            exec: AtomicUsize::default(),
            replay: AtomicUsize::default(),
            generation: AtomicUsize::new(1),
        });
        let c = call();
        let ctx = fake
            .context(RouteId("/dcp/v1/connect"), "GET", true, &c)
            .await
            .unwrap();
        assert!(owner(&ctx).is_err());
        let fence = ctx.claim(&store, &c).await.unwrap();
        db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
 INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
 VALUES(app.current_wid(),'a','w','local-owner','laptop','windows','1','bound','{{}}',1,1,'{}')",fake.socket)).await;
        let services = Services {
            executor: fake.clone(),
            sessions: fake.clone(),
            flows: Default::default(),
            stats: None,
            identity: fake.clone(),
            audit: fake.clone(),
        };
        let mut providers = HashMap::<Family, Arc<dyn Commands>>::new();
        for f in [Family::Memory, Family::Kb, Family::Secret, Family::Todo] {
            providers.insert(f, fake.clone());
        }
        let state = AppState::new(
            Default::default(),
            http::Config {
                core_id: "test".into(),
                now: std::time::SystemTime::now,
            },
            store,
            fake.clone(),
        )
        .with_service(services)
        .with_service(dcp::Router::new(fake.clone(), providers));
        assert_eq!(ROUTES.len(), 30);
        let app = http::router(&[ROUTES], state.clone());
        let input = |device| dcp::Incoming {
            state: &state,
            ctx: &ctx,
            fence: &fence,
            call: &c,
            device,
            socket: fake.socket,
        };
        let frame = json!({"type":"cli.accounts","accounts":[{"id":"same","engine":"pi","name":"One","builtIn":true,"isDefault":true,"sharedHome":true,"continuationKey":"x","dirLabel":"","status":"ok","deviceId":"b"}]});
        assert!(dcp::receive(input("b"), &frame).await.is_err());
        dcp::receive(input("a"), &frame).await.unwrap();
        let (status, a) = request(&app, "accounts?deviceId=a", None).await;
        assert_eq!(status, 200);
        assert_eq!(a["accounts"][0]["deviceId"], "a");
        assert_eq!(
            request(&app, "accounts?deviceId=b", None).await.1["accounts"],
            json!([])
        );
        assert_eq!(
            request(&app, "models?deviceId=a&engine=pi", None).await.1["models"][0]["id"],
            "pi/local"
        );
        assert_eq!(
            request(&app, "models?deviceId=b&engine=pi", None).await.0,
            409
        );
        let start = json!({"deviceId":"a","flowId":"f","accountId":"same","method":"apikey"});
        assert_eq!(
            request(&app, "auth/start", Some(start.clone())).await.0,
            200
        );
        let (_, err) = request(
            &app,
            "auth/submit",
            Some(json!({"deviceId":"a","flowId":"f","value":"SYNTHETIC-INPUT"})),
        )
        .await;
        assert!(!err.to_string().contains("SYNTHETIC-INPUT"));
        assert_eq!(
            request(&app, "auth/cancel", Some(start.clone())).await.0,
            200
        );
        assert!(request(&app, "auth/flow?deviceId=a&flowId=f", None).await.1["flow"].is_null());
        assert_eq!(request(&app, "auth/start", Some(start)).await.0, 409);
        let mut v = json!({"type":"cli.memory.call","ref":"pi:s","callId":"c","command":"recall","requestId":"r","args":{"query":"topic"}});
        let first = dcp::receive(input("a"), &v).await.unwrap();
        v["callId"] = json!("c2");
        let second = dcp::receive(input("a"), &v).await.unwrap();
        assert_eq!(first["text"], second["text"]);
        assert_eq!(second["callId"], "c2");
        v["args"]["query"] = json!("changed");
        assert_eq!(dcp::receive(input("a"), &v).await.unwrap()["ok"], false);
        v["ref"] = json!("pi:closed");
        assert_eq!(dcp::receive(input("a"), &v).await.unwrap()["ok"], false);
        v["ref"] = json!("pi:shared");
        for (family, command) in [("memory", "recall"), ("kb", "search")] {
            v["type"] = json!(format!("cli.{family}.call"));
            v["command"] = json!(command);
            let reply = dcp::receive(input("a"), &v).await.unwrap();
            assert_eq!(reply["ok"], false);
            assert_eq!(
                reply["error"],
                "含外部 Bot 的群协作不能访问私人记忆和知识库"
            );
        }
        v["command"] = json!("material");
        v["ref"] = json!("pi:s");
        let denied = dcp::receive(input("a"), &v).await.unwrap();
        assert_eq!(denied["type"], "cli.kb.result");
        assert_eq!(denied["ok"], false);
        assert_eq!(fake.exec.load(Ordering::SeqCst), 1);
        assert_eq!(fake.replay.load(Ordering::SeqCst), 1);
        for (name, version, ok) in [
            ("visible", 2, false),
            ("denied", 3, false),
            ("stale", 3, false),
            ("visible", 3, true),
        ] {
            let frame = json!({"type":"cli.memory.call","command":"forget","ref":"pi:s",
                "callId":format!("{name}-{version}"),"args":{"id":name,"expectedVersion":version}});
            assert_eq!(dcp::receive(input("a"), &frame).await.unwrap()["ok"], ok);
        }
        assert_eq!(fake.exec.load(Ordering::SeqCst), 2);
    }
    isolated(scenario).await
}

#[test]
fn latest_quota_per_identity_no_merge_by_display_name() {
    let now = 1_750_000_000_000i64;
    let owner = stats::Owner {
        subject: "user".into(),
        display: None,
        devices: vec![json!({"id":"d","tokendanceInstallationId":"1","name":"same"})],
    };
    let report = |id, at, used| {
        json!({"installationId":id,"deviceName":"same","agents":[
 {"harnessId":"codex","plan":"plus","observedAt":at,"status":"ready","windows":[{"windowKey":format!("codex-personal-v1:{}:weekly","a".repeat(64)),"usedPercent":used,"windowMinutes":10080}]},
 {"harnessId":"pi-coding-agent","observedAt":at,"status":"ready","windows":[{"usedPercent":used,"windowMinutes":300}]}]})
    };
    let rows = quotas::groups(
        &[report("1", now - 10000, 1), report("2", now, 55)],
        &owner,
        Some("1"),
        now,
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["agents"][0]["harnessId"], "pi");
    assert_eq!(rows[0]["agents"][0]["windows"][0]["usedPercent"], 1);
    assert_eq!(rows[0]["agents"][1]["windows"][0]["usedPercent"], 55);
    assert_eq!(rows[0]["agents"][1]["sources"].as_array().unwrap().len(), 2);
}
