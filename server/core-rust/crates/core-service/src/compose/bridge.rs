//! Separate, body-bound G -> W control messages. Public proxy paths can
//! never address this endpoint. A retry uses a fresh proof and the same ID.
use super::*;
use axum::{Json, Router, body::Bytes, extract::State, http::HeaderMap, routing::post};
use core_domain::{
    access::RequestHash,
    domains::identity::{Proof, hex, now, sha},
};
use core_store::{Store, WriteTx};
use core_wire::{
    domains::identity::{ENVELOPE, SIGNATURE},
    internal::RouteEnvelope,
};
use serde_json::{Value, json};
use std::sync::Mutex;

mod clients;
const PATH: &str = "/internal/compose/identity";
struct Channel {
    app: http::AppState,
    job: WorkspaceContext,
    key: Key,
    pending: Mutex<HashMap<String, i64>>,
}
pub(super) fn router(app: http::AppState, job: WorkspaceContext, key: Key) -> Router {
    Router::new()
        .route(PATH, post(dispatch))
        .with_state(Arc::new(Channel {
            app,
            job,
            key,
            pending: Mutex::default(),
        }))
}
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Clients {
        current: String,
        sessions: Vec<clients::Session>,
    },
    Login {
        instance: Option<String>,
    },
    Change {
        id: String,
        kind: String,
        reference: String,
    },
}
impl Channel {
    fn verify(&self, headers: &HeaderMap, bytes: &[u8]) -> Result<()> {
        if headers.contains_key("cookie") || headers.contains_key("authorization") {
            return Err(CoreError::Forbidden);
        }
        let one = |name: &str| {
            let mut h = headers.get_all(name).iter();
            let value = h
                .next()
                .and_then(|v| v.to_str().ok())
                .ok_or(CoreError::Unauthorized)?;
            if h.next().is_some() {
                return Err(CoreError::Unauthorized);
            }
            Ok(value)
        };
        let proof = Proof::decode(one(ENVELOPE)?, one(SIGNATURE)?)?;
        let env: RouteEnvelope =
            serde_json::from_slice(proof.signed().raw).map_err(|_| CoreError::Unauthorized)?;
        if env.version != 1
            || env.session_id.is_some()
            || env.session_version.is_some()
            || env.request_id.is_nil()
            || env.route != format!("POST {PATH}")
        {
            return Err(CoreError::Forbidden);
        }
        self.key.verify(
            proof.signed(),
            &env,
            RouteTarget {
                wid: self.job.wid(),
                target: Target::Workspace,
            },
            self.job.cut_epoch(),
            &format!("{PATH}#{}", hex(&sha(bytes))),
        )?;
        let mut nonces = self.pending.lock().map_err(|_| CoreError::Internal)?;
        let at = now();
        nonces.retain(|_, deadline| *deadline > at);
        if nonces.len() >= 4096 {
            return Err(CoreError::Busy);
        }
        if nonces.insert(env.nonce, env.deadline).is_some() {
            return Err(CoreError::Unauthorized);
        }
        Ok(())
    }
}
async fn dispatch(
    State(link): State<Arc<Channel>>,
    request: axum::extract::Request,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    // This private route does not use the browser route renderer. Bound both
    // the request body and the transaction, and render classified errors here.
    let operation = async {
        let (parts, body) = request.into_parts();
        let body = axum::body::to_bytes(body, 16384)
            .await
            .map_err(|_| CoreError::TooLarge)?;
        execute(&link, parts.headers, body).await
    };
    let result = tokio::select! {
        biased;
        () = link.app.shutdown.cancelled() => Err(CoreError::Busy),
        result = tokio::time::timeout(Duration::from_secs(4), operation) =>
            result.unwrap_or(Err(CoreError::Timeout)),
    };
    match result {
        Ok(value) => value.into_response(),
        Err(error) => http::errors::api(error),
    }
}

async fn execute(link: &Channel, headers: HeaderMap, body: Bytes) -> Result<Json<Value>> {
    // A broken or repeated service proof is not a browser session verdict.
    link.verify(&headers, &body)
        .map_err(core_domain::domains::identity::private_failure)?;
    let ctx = &link.job;
    let command: Command = serde_json::from_slice(&body).map_err(|_| CoreError::Invalid)?;
    match command {
        Command::Clients { current, sessions } => {
            Ok(Json(clients::list(link, &sessions, &current).await?))
        }
        Command::Login { instance } => {
            let service = link.app.service::<domains::devices::Gateway>()?;
            let devices = link
                .app
                .store()?
                .read(ctx)
                .await?
                .devices(&service.owner, None)
                .await?;
            let mut online = std::collections::BTreeSet::new();
            let mut name = None;
            for d in devices.into_iter().filter(|d| d.status == "bound") {
                if name.is_none() && instance.is_some() && instance == d.machine {
                    name = Some(d.name)
                }
                if let Some(sid) = d.session
                    && service.online(&d.id)
                {
                    online.insert(sid);
                }
            }
            Ok(Json(json!({"online":online,"name":name})))
        }
        Command::Change {
            id,
            kind,
            reference,
        } => {
            // Retain the signed wake endpoint for in-flight notifications.
            notify(
                &link.app,
                ctx,
                &id,
                &kind,
                &reference,
                &Call {
                    deadline: tokio::time::Instant::now() + Duration::from_secs(4),
                    cancel: link.app.shutdown.child_token(),
                },
            )
            .await?;
            Ok(Json(json!({"receipt":id})))
        }
    }
}

use core_domain::domains::{
    connectors::Delivery,
    identity::{Change, IdentityChanges, Pending},
};
use core_store::{
    domains::identity::{ConnectorEvents, ConnectorLinks},
    postgres::PgWrite,
};

pub(super) fn install(
    state: http::AppState,
    job: WorkspaceContext,
    auth: Arc<super::WorkspaceAuth>,
) -> Result<http::AppState> {
    use domains::identity::{ChangeReceiver, WorkspaceChanges};
    let receiver = WorkspaceChanges {
        store: state.store()?.clone(),
        context: job.clone(),
        devices: state.service::<domains::devices::Gateway>()?,
        connectors: Arc::new(ConnectorLinks {
            events: ConnectorDependencies,
            auth,
        }),
        downstream: Arc::new(Notifications {
            state: state.clone(),
            job,
        }),
    };
    Ok(state.with_service(ChangeReceiver(Arc::new(receiver))))
}

// D02 implements the session check and callback withdrawal used by logout.
// No D17 tool delivery or finance probe is installed by this binding.
pub(super) struct ConnectorDependencies;
impl ConnectorEvents for ConnectorDependencies {
    fn deliver<'a>(&'a self, _: &'a mut PgWrite, _: Delivery<'a>) -> Pending<'a, Option<String>> {
        Box::pin(async { Err(missing("D17 delivery")) })
    }
    fn audit<'a>(&'a self, _: &'a mut PgWrite, _: &'static str, _: &'a str) -> Pending<'a, ()> {
        Box::pin(async { Err(missing("D08 audit")) })
    }
    fn finance_test<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: i64) -> Pending<'a, Value> {
        Box::pin(async { Err(missing("D21 finance")) })
    }
}

struct Notifications {
    state: http::AppState,
    job: WorkspaceContext,
}
impl IdentityChanges for Notifications {
    fn deliver<'a>(&'a self, change: &'a Change, call: &'a Call) -> Pending<'a, ()> {
        Box::pin(notify(
            &self.state,
            &self.job,
            &change.id,
            &change.kind,
            &change.reference,
            call,
        ))
    }
}

async fn notify(
    state: &http::AppState,
    ctx: &WorkspaceContext,
    id: &str,
    kind: &str,
    reference: &str,
    call: &Call,
) -> Result<()> {
    if id.is_empty() || reference.is_empty() {
        return Err(CoreError::Invalid);
    }
    // Facts can advance between attempts. The delivery identity, subject
    // and event kind must stay stable, including across the bridge upgrade.
    let body = json!({"type":"change","id":id,"kind":kind,"reference":reference}).to_string();
    let store = state.store()?;
    let fence = ctx.claim(store, call).await?;
    let mut tx = store.write(ctx, &fence).await?;
    let duplicate = tx
        .accept_delivery("identity.change", id, RequestHash::of(body.as_bytes()), id)
        .await?
        .is_some();
    if !matches!(kind, "login" | "profile" | "revoked" | "rotated") {
        return Err(missing("D02 identity lifecycle"));
    }
    if !duplicate && kind == "revoked" {
        tx.unregister_push(reference).await?;
    }
    tx.commit().await?;
    let sync = state.service::<domains::sync_push::Sync>()?;
    if kind == "revoked" {
        sync.streams.revoke(ctx.wid(), reference);
        state
            .service::<domains::dictation::Dictation>()?
            .permits
            .revoke(ctx.wid(), reference);
        state
            .service::<domains::devices::Gateway>()?
            .close_session(reference);
    }
    // A previous response may have been lost between COMMIT and wake.
    // Rotation wakes streams for version revalidation without closing a
    // replacement connection opened before delivery.
    sync.streams.notify_change(ctx.wid());
    Ok(())
}
