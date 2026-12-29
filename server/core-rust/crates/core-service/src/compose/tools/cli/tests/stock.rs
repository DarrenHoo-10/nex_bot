//! Exercise the real D21 peer and delegation client. Only the HTTP peers
//! are loopback fixtures. G checks its own isolated PostgreSQL exchange.
use super::*;
use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use core_domain::domains::finance::{Assistant, Managed, Reply, Reports, Stock, internal::ACTIVE};
use core_store::postgres::PgRead;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[derive(Default)]
pub(super) struct StockFixture {
    pub authority: std::sync::OnceLock<(PgStore, WorkspaceContext, Uuid)>,
    gates: Mutex<VecDeque<Option<Arc<Barrier>>>>,
    pub ordinary_ok: AtomicBool,
    pub reject_lease: AtomicUsize,
    pub verified: [AtomicUsize; 2],
}

pub(super) struct Endpoints {
    pub finance: Arc<domains::finance::Finance>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Endpoints {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl StockFixture {
    pub fn pause_recheck(&self) -> Arc<Barrier> {
        self.after_checks(1)
    }
    pub fn after_checks(&self, count: usize) -> Arc<Barrier> {
        let gate = Arc::new(Barrier::default());
        let mut gates = self.gates.lock().unwrap();
        assert!(gates.is_empty());
        gates.extend(std::iter::repeat_n(None, count * 2));
        gates.push_back(Some(gate.clone()));
        gate
    }
    async fn active(
        &self,
        headers: HeaderMap,
        Json(request): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        assert!(headers.contains_key(core_wire::domains::identity::ENVELOPE));
        assert!(headers.contains_key(core_wire::domains::identity::SIGNATURE));
        assert_eq!(request["delegated"], true);
        assert_eq!(request["issuer"], "test");
        assert_eq!(request["subject"], "owner");
        let gate = self.gates.lock().unwrap().pop_front().flatten();
        if let Some(gate) = gate {
            gate.stop().await;
        }
        if self.ordinary_ok.load(Ordering::SeqCst) {
            return (StatusCode::OK, Json(json!({"ok":true})));
        }
        if let Some((edge, authority, primary)) = self.authority.get()
            && let Ok((_, version)) = edge
                .read(authority)
                .await
                .unwrap()
                .finance_delegation(
                    *primary,
                    request["session"].as_str().unwrap(),
                    "test",
                    "owner",
                )
                .await
        {
            return (
                StatusCode::OK,
                Json(json!({"ok":true,"delegated":true,"version":version})),
            );
        }
        (StatusCode::UNAUTHORIZED, Json(json!({"ok":false})))
    }
    pub async fn listen(
        self: &Arc<Self>,
        store: PgStore,
        wid: Uuid,
        ws: Arc<Workspace>,
    ) -> Endpoints {
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let g = self.clone();
        let stock = self.clone();
        let app=Router::new().route(ACTIVE,post(move |headers:HeaderMap,body:Json<Value>|{
            let g=g.clone();
            async move{g.active(headers,body).await}
        })).route("/api/v1/finance/delegations/verify",post(move|headers:HeaderMap|{
            let stock=stock.clone();
            async move{
                let i=match headers.get("x-finance-delegation").and_then(|h| h.to_str().ok()){
                    Some("original-session")=>0,
                    Some("current-binding")=>1,
                    _=>panic!("unexpected delegation")
                };
                stock.verified[i].fetch_add(1,Ordering::SeqCst);
                if stock.reject_lease.load(Ordering::SeqCst)==i+1 {
                    return (StatusCode::UNAUTHORIZED,Json(json!({"error":"delegation_revoked"})));
                }
                (StatusCode::OK,Json(json!({"issuer":"test","subject":"owner","delegationId":"grant-1","instanceId":"inst-1","coreId":"core-1","expiresAt":9999999999999_i64})))
            }
        }));
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let edge = Arc::new(WorkspaceAuth {
            store,
            wid,
            epoch: 1,
            incoming: Key::new(&[1; 32]).unwrap(),
            outgoing: Key::new(&[2; 32]).unwrap(),
            endpoint: EdgeEndpoint::Loopback(addr),
        });
        let finance = Arc::new(domains::finance::Finance {
            stock: Stock::new(
                &format!("http://{addr}"),
                "f".repeat(32),
                "inst-1".into(),
                "core-1".into(),
                None,
            )
            .unwrap(),
            key: WorkspaceCipher::from_root(&[9; 32], None).unwrap(),
            identity: crate::composition::WorkspaceFinance::test_identity(wid, edge),
            assistant: Arc::new(Unused),
            chat: ws,
            reports: Arc::new(Unused),
            managed: Arc::new(Unused),
            channel: Default::default(),
            renewal: Default::default(),
            history: Default::default(),
            verification: Default::default(),
            report_status: Default::default(),
        });
        Endpoints { finance, server }
    }
}

struct Unused;
impl Assistant<PgRead, PgWrite> for Unused {
    fn projection<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, Value> {
        unreachable!()
    }
    fn summarize<'a>(&'a self, _: &'a str, _: &'a str, _: Value, _: i64) -> Reply<'a, String> {
        unreachable!()
    }
    fn compact<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Reply<'a, String> {
        unreachable!()
    }
    fn invalidate<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Reply<'a, ()> {
        unreachable!()
    }
}
impl Reports<PgWrite> for Unused {
    fn stage<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a Value) -> Reply<'a, ()> {
        unreachable!()
    }
}
impl Managed for Unused {
    fn ownership<'a>(&'a self, _: &'a str) -> Reply<'a, Value> {
        unreachable!()
    }
    fn quiesce<'a>(&'a self, _: &'a str) -> Reply<'a, ()> {
        unreachable!()
    }
    fn resume<'a>(&'a self, _: &'a str) -> Reply<'a, ()> {
        unreachable!()
    }
    fn transfer<'a>(&'a self, _: &'a str, _: i64, _: &'a str) -> Reply<'a, Value> {
        unreachable!()
    }
}
