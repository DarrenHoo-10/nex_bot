//! Dedicated W operation. Only merge this router into the private W listener.
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, Uri},
    routing::post,
};
use core_domain::domains::identity::{Key, Proof, hex, now, sha};
use core_store::postgres::probe_todos::ProbeTodos;
use core_wire::{
    cut_probe::{Message, Operation, PATH, ROUTE},
    domains::identity::{ENVELOPE, SIGNATURE},
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

type Result<T> = std::result::Result<T, StatusCode>;
const DENIED: StatusCode = StatusCode::FORBIDDEN;
const BUSY: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

pub trait Checks: Send + Sync + 'static {
    fn connected(&self) -> u64;
    fn dictation_handshake(&self) -> impl Future<Output = Result<u16>> + Send;
}

/// Site launch also binds a non-renewable window and must surface a
/// failed device census rather than publishing a zero.
pub trait SiteChecks: Send + Sync + 'static {
    fn allowed(&self, cleanup: bool) -> bool;
    fn checked_connected(&self) -> Result<u64>;
    fn handshake(&self) -> impl Future<Output = Result<u16>> + Send;
}
impl<T: Checks> SiteChecks for T {
    fn allowed(&self, _: bool) -> bool {
        true
    }
    fn checked_connected(&self) -> Result<u64> {
        Ok(self.connected())
    }
    async fn handshake(&self) -> Result<u16> {
        self.dictation_handshake().await
    }
}
#[derive(Default)]
struct Requests {
    accepted: BTreeMap<Uuid, i64>,
    // A remove that arrives ahead of a timed-out create retires that ID.
    retired: BTreeSet<String>,
}

pub struct Workspace<C> {
    todos: ProbeTodos,
    checks: Arc<C>,
    incoming: Key,
    revoked: CancellationToken,
    requests: Mutex<Requests>,
}
impl<C: SiteChecks> Workspace<C> {
    pub fn router(
        todos: ProbeTodos,
        checks: C,
        incoming: Key,
        revoked: CancellationToken,
    ) -> Router {
        let checks = Arc::new(checks);
        let gate = checks.clone();
        let todos = todos.with_window(move |cleanup| gate.allowed(cleanup));
        let service = Self {
            todos,
            checks,
            incoming,
            revoked,
            requests: Mutex::default(),
        };
        Router::new()
            .route(PATH, post(handle::<C>))
            .layer(DefaultBodyLimit::max(4096))
            .with_state(Arc::new(service))
    }
}

fn one<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str> {
    let mut v = headers.get_all(name).iter();
    let first = v.next().and_then(|h| h.to_str().ok()).ok_or(DENIED)?;
    if v.next().is_some() {
        return Err(DENIED);
    }
    Ok(first)
}

async fn handle<C: SiteChecks>(
    State(state): State<Arc<Workspace<C>>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    if uri.query().is_some()
        || headers.contains_key("authorization")
        || headers.contains_key("cookie")
    {
        return Err(DENIED);
    }
    let proof =
        Proof::decode(one(&headers, ENVELOPE)?, one(&headers, SIGNATURE)?).map_err(|_| DENIED)?;
    let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).map_err(|_| DENIED)?;
    let f = state.todos.fence();
    state
        .incoming
        .verify(
            proof.signed(),
            &env,
            RouteTarget {
                target: Target::Workspace,
                wid: f.wid(),
            },
            f.cut_epoch(),
            PATH,
        )
        .map_err(|_| DENIED)?;
    let (signed, _) = env.nonce.split_once('.').ok_or(DENIED)?;
    let (_, binding) = signed.split_once('~').ok_or(DENIED)?;
    if env.version != ROUTE_VERSION
        || env.route != ROUTE
        || env.request_id.is_nil()
        || env.session_id.is_some()
        || env.session_version.is_some()
        || binding != format!("cut-probe~{}", hex(&sha(&body)))
    {
        return Err(DENIED);
    }
    let message: Message = serde_json::from_slice(&body).map_err(|_| DENIED)?;
    if message.cut_id != f.cut_id() || message.cut_id.is_nil() {
        return Err(DENIED);
    }
    // Bound both replay storage and admission. Serialize create and cleanup
    // independently of the lifetime of G's HTTP response future.
    let mut requests =
        tokio::time::timeout(std::time::Duration::from_secs(2), state.requests.lock())
            .await
            .map_err(|_| BUSY)?;
    let at = now();
    requests.accepted.retain(|_, until| *until > at);
    let cleanup = matches!(&message.operation, Operation::Remove { .. });
    if !state.checks.allowed(cleanup)
        || env.deadline <= at
        || state.revoked.is_cancelled()
        || requests.accepted.len() >= 4096
        || requests.accepted.contains_key(&env.request_id)
    {
        return Err(DENIED);
    }
    requests.accepted.insert(env.request_id, env.deadline);
    let todos = &state.todos;
    let data = match message.operation {
        Operation::Status => {
            todos.readings().await.map_err(|_| BUSY)?;
            json!(200)
        }
        Operation::Read => {
            let (sessions, conversations, devices, online) =
                todos.readings().await.map_err(|_| BUSY)?;
            json!({"sessions":sessions,"conversations":conversations,"devices":devices,
                   "online":online,"connected":state.checks.checked_connected()?})
        }
        Operation::Handshake => {
            todos.readings().await.map_err(|_| BUSY)?;
            json!(
                tokio::time::timeout(std::time::Duration::from_secs(2), state.checks.handshake())
                    .await
                    .map_err(|_| BUSY)??
            )
        }
        Operation::Complete { id } => {
            if requests.retired.contains(&id) || requests.retired.len() >= 512 {
                return Err(DENIED);
            }
            let (cursor, boot) = todos.create(&id).await.map_err(|_| BUSY)?;
            json!({"id":id,"done":true,"cursor":cursor,"boot":boot})
        }
        Operation::Event { id, cursor, boot } => {
            let (cursor, boot) = todos.event(&id, cursor, boot).await.map_err(|_| BUSY)?;
            json!({"id":id,"done":true,"cursor":cursor,"boot":boot})
        }
        Operation::Remove { id } => {
            let left = todos.delete_and_count(&id).await.map_err(|_| BUSY)?;
            requests.retired.insert(id);
            json!(left)
        }
    };
    if !state.checks.allowed(cleanup) || state.revoked.is_cancelled() || now() >= env.deadline {
        return Err(DENIED);
    }
    Ok(Json(json!({"request_id":env.request_id,"data":data})))
}
