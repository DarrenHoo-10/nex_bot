//! Run the production G handler and admin client over isolated loopback
//! listeners. The only substitute for N exposes its read-only check.
use super::*;
#[path = "../../../../core-edge/src/probes/mod.rs"]
pub mod edge;
pub use core_store::postgres::probe_todos as writer;
#[path = "../../../../core-service/src/probes.rs"]
pub mod workspace;
use axum::{Json, Router, extract::State, http::StatusCode};
use core_store::postgres::Permit;
use edge::{Channel, Cut, Node, Ports};
use std::sync::{Arc, Mutex};
use tokio::{net::TcpListener, sync::watch};

#[derive(Default)]
pub(super) struct Records {
    pub legacy: BTreeSet<Uuid>,
    pub todo: Option<edge::Todo>,
    pub handshakes: usize,
    pub reads: usize,
    pub saves: usize,
    pub events: usize,
    pub deletes: usize,
}
impl Records {
    pub fn clean(&self) -> bool {
        self.todo.is_none()
    }
}
#[derive(Clone)]
pub(super) struct Host {
    pub fault: &'static str,
    pub state: Arc<Mutex<Records>>,
    pub db: Option<Arc<writer::ProbeTodos>>,
}
impl Host {
    pub fn new(fault: &'static str) -> Self {
        Self {
            fault,
            state: Arc::default(),
            db: None,
        }
    }
}

impl Ports for Host {
    async fn measure(&self) -> edge::Result<edge::Measurement> {
        use edge::{Process::*, Traffic::*};
        let hold = matches!(self.fault, "hold" | "false-hold");
        Ok(edge::Measurement {
            listener_pid: std::process::id(),
            traffic: Gateway,
            public_writer: Gateway,
            primary_writer: if hold { Hold } else { Gateway },
            node: Healthy,
            workspace: if hold { Disabled } else { Healthy },
            gateway: Healthy,
            postgres: Healthy,
            node_tasks: 0,
            node_outbox: 2,
            node_unknown: 3,
            permit_live: true,
            wrong_routes: 0,
            dual_writers: u64::from(self.fault == "dual"),
        })
    }
    async fn resources(&self) -> edge::Result<edge::Resources> {
        Ok(edge::Resources {
            snapshot: "d".repeat(64),
            legacy_primary_handles: u64::from(self.fault == "open"),
            usage: BTreeMap::from([("rss".into(), if self.fault == "limit" { 101 } else { 50 })]),
            limits: BTreeMap::from([("rss".into(), 100)]),
        })
    }
    async fn legacy_route(&self, _: Uuid) -> edge::Result<edge::LegacyRoute> {
        Ok(edge::LegacyRoute {
            target: if self.fault == "route" {
                edge::Traffic::Gateway
            } else {
                edge::Traffic::Node
            },
            imported: if self.fault == "count" { 0 } else { 3 },
        })
    }
    async fn primary_status(&self) -> edge::Result<u16> {
        Ok(if self.fault == "hold" { 503 } else { 200 })
    }
    async fn read(&self) -> edge::Result<edge::Readings> {
        self.state.lock().unwrap().reads += 1;
        if let Some(db) = &self.db {
            let (sessions, conversations, devices, online) = db.readings().await.unwrap();
            return Ok(edge::Readings {
                sessions,
                conversations,
                devices,
                online,
                connected: 0,
            });
        }
        if self.fault == "read" {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Ok(edge::Readings {
            sessions: 2,
            conversations: 1,
            devices: 2,
            online: 1,
            connected: u64::from(self.fault != "offline"),
        })
    }
    async fn dictation_handshake(&self) -> edge::Result<u16> {
        self.state.lock().unwrap().handshakes += 1;
        Ok(if self.fault == "voice" { 403 } else { 101 })
    }
    async fn create_completed(&self, id: &str) -> edge::Result<edge::Todo> {
        assert!(id.starts_with("cut-probe-"));
        let (cursor, boot) = if let Some(db) = &self.db {
            db.create(id).await.unwrap()
        } else {
            (8, Uuid::new_v4())
        };
        let receipt = edge::Todo {
            id: id.to_string(),
            done: true,
            cursor,
            boot,
        };
        let mut log = self.state.lock().unwrap();
        log.saves += 1;
        log.todo = Some(receipt.clone());
        if self.fault == "lost-save" {
            return Err(StatusCode::BAD_GATEWAY);
        }
        Ok(receipt)
    }
    async fn sync_event(&self, receipt: &edge::Todo) -> edge::Result<edge::Todo> {
        let mut row = receipt.clone();
        if let Some(db) = &self.db {
            (row.cursor, row.boot) = db.event(&row.id, row.cursor, row.boot).await.unwrap()
        }
        self.state.lock().unwrap().events += 1;
        match self.fault {
            "silent" => return Err(StatusCode::GATEWAY_TIMEOUT),
            "unrelated" => row.cursor += 1,
            "reboot" => row.boot = Uuid::new_v4(),
            "wrong-id" => row.id = "other".into(),
            "incomplete" => row.done = false,
            _ => {}
        }
        Ok(row)
    }
    async fn delete_and_count(&self, id: &str) -> edge::Result<u64> {
        let left = if let Some(db) = &self.db {
            db.delete_and_count(id).await.unwrap()
        } else {
            0
        };
        let mut log = self.state.lock().unwrap();
        log.deletes += 1;
        if let Some(row) = log.todo.take() {
            assert_eq!(id, row.id)
        }
        if self.fault == "lost-delete" && log.deletes == 1 {
            return Err(StatusCode::BAD_GATEWAY);
        }
        Ok(if self.fault == "dirty" { 1 } else { left })
    }
}

fn node_key() -> core_domain::domains::identity::Key {
    core_domain::domains::identity::Key::new(&[74; 32]).unwrap()
}

async fn node(
    State((host, epoch)): State<(Host, u64)>,
    headers: axum::http::HeaderMap,
) -> (StatusCode, Json<Value>) {
    use core_domain::domains::identity::Proof;
    use core_wire::{
        domains::identity::{ENVELOPE, SIGNATURE},
        internal::{RouteEnvelope, RouteTarget, Target},
    };
    assert!(!headers.contains_key("authorization") && !headers.contains_key("cookie"));
    let proof = Proof::decode(
        headers[ENVELOPE].to_str().unwrap(),
        headers[SIGNATURE].to_str().unwrap(),
    )
    .unwrap();
    let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).unwrap();
    let wid = env.wid;
    assert_eq!(env.route, "GET /api/todos");
    assert_eq!(
        env.session_id,
        Some(format!("cut-probe-{}", env.request_id))
    );
    assert_eq!(env.session_version, Some(1));
    let target = RouteTarget {
        target: Target::Legacy,
        wid,
    };
    if node_key()
        .verify(proof.signed(), &env, target, epoch, "/api/todos")
        .is_err()
    {
        return (StatusCode::FORBIDDEN, Json(json!({"error":"stale"})));
    }
    host.state.lock().unwrap().legacy.insert(wid);
    let status = match host.fault {
        "accepted" => StatusCode::OK,
        "unhealthy" => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::UNAUTHORIZED,
    };
    let error = if host.fault == "edge-401" {
        "gateway"
    } else {
        "登录已失效，请重新登录"
    };
    (status, Json(json!({"error":error})))
}
pub async fn listen(router: Router) -> u16 {
    let tcp = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = tcp.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(tcp, router).await.unwrap() });
    port
}

pub(super) struct Monitor {
    samples: watch::Sender<edge::live::Sample>,
    host: Host,
}

impl Monitor {
    pub async fn publish(&self, session: &Local<'_>) {
        assert!(!session.run.is_nil());
        let at = tokio::time::Instant::now();
        let health = self.host.measure().await.unwrap();
        let resources = self.host.resources().await.unwrap();
        let status = self.host.primary_status().await.unwrap();
        let ids: Vec<_> = self.samples.borrow().routes.keys().copied().collect();
        let mut routes = BTreeMap::new();
        for id in ids {
            routes.insert(id, self.host.legacy_route(id).await.unwrap());
        }
        self.samples.send_modify(|s| {
            s.request_id = session.run;
            s.at = at;
            s.health = health;
            s.resources = Some(resources);
            s.held_primary_status = Some(status);
            s.routes = routes;
        });
    }
}

pub(super) async fn setup(
    ctx: &Context,
    host: Host,
    auth: Option<edge::Authority>,
) -> (
    Arc<Channel<edge::live::Live>>,
    tokio_util::sync::CancellationToken,
    Monitor,
) {
    let port = listen(
        Router::new()
            .route("/api/todos", axum::routing::get(node))
            .with_state((host.clone(), ctx.epoch + u64::from(host.fault == "stale"))),
    )
    .await;
    let node = Node::fixture(port, node_key()).unwrap();
    let revoked = tokio_util::sync::CancellationToken::new();
    let cut = Cut {
        permit: Permit {
            wid: ctx.edge,
            cut_id: ctx.cut_id,
            cut_epoch: ctx.epoch,
            revoked: revoked.clone(),
        },
        primary: ctx.wid,
        release: ctx.release.clone(),
        frozen: ctx
            .accounts
            .iter()
            .chain(&ctx.quarantined_accounts)
            .map(|(id, dir)| (*id, dir.clone()))
            .collect(),
        probe_deadline_ms: match host.fault {
            "missing-deadline" => None,
            "expired-deadline" => Some(now() - 1),
            "excess-deadline" => Some(now() + 1_000_000),
            "short-deadline" => Some(now() + 200),
            _ => Some(now() + 600_000),
        },
    };
    use edge::live::{Live, Request, Sample};
    let mut routes = BTreeMap::new();
    for id in ctx.accounts.keys() {
        routes.insert(*id, host.legacy_route(*id).await.unwrap());
    }
    // A prior, unrelated run must never authorize the first client.
    let sample = Sample {
        request_id: Uuid::new_v4(),
        cut_id: ctx.cut_id,
        epoch: ctx.epoch,
        at: tokio::time::Instant::now(),
        health: host.measure().await.unwrap(),
        held_primary_status: Some(host.primary_status().await.unwrap()),
        resources: Some(host.resources().await.unwrap()),
        routes,
    };
    let (samples, rx) = watch::channel(sample);
    let monitor = Monitor {
        samples,
        host: host.clone(),
    };
    let (out, mut work) = tokio::sync::mpsc::channel::<Request>(16);
    let scope = (ctx.cut_id, ctx.epoch, ctx.wid);
    if let Some(writer) = host.db.as_deref() {
        let key = core_domain::domains::identity::Key::new(&[17; 32]).unwrap();
        let service = workspace::Workspace::router(
            writer.clone(),
            host.clone(),
            key.clone(),
            revoked.clone(),
        );
        let bridge = edge::signed::Bridge::fixture(listen(service).await, key).unwrap();
        tokio::spawn(async move {
            bridge.run(work).await;
        });
    } else {
        tokio::spawn(async move {
            while let Some(request) = work.recv().await {
                request.dispatch(scope, &host).await.unwrap();
            }
        });
    }
    let ports = Live::new(&cut, rx, out);
    let server = match auth {
        Some(a) => Channel::new(cut, ports, node, a),
        None => Channel::fixture(cut, ports, node),
    };
    (Arc::new(server), revoked, monitor)
}
pub(super) async fn exercise(
    ctx: &Context,
    action: Action,
    fault: &'static str,
) -> (Result<Value>, Arc<Mutex<Records>>) {
    let host = Host::new(fault);
    let (server, _tx, monitor) = setup(ctx, host.clone(), None).await;
    let router = server.clone().fixture_router();
    let local = Local::fixture(ctx, listen(router).await).unwrap();
    monitor.publish(&local).await;
    let result = execute(&local, action).await;
    (result, host.state)
}

impl workspace::Checks for Host {
    fn connected(&self) -> u64 {
        0
    }
    async fn dictation_handshake(&self) -> edge::Result<u16> {
        Ports::dictation_handshake(self).await
    }
}
