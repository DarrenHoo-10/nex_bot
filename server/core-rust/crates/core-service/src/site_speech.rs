//! No session lookup or speech provider. Only G's signed, live local cut
//! can use this endpoint, and the only outgoing frame is Close.
use axum::{
    Router,
    extract::{
        State,
        ws::{Message, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, Uri},
    response::Response,
    routing::get,
};
use core_domain::{
    access::{WorkspaceContext, WriteFence},
    domains::{
        dictation::Permits,
        identity::{Proof, now},
    },
    site::speech::{PATH, PROTOCOL, RUN, Scope},
};
use core_store::postgres::PgStore;
use core_wire::domains::{
    dictation::FRAME_LIMIT,
    identity::{ENVELOPE, SIGNATURE},
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use uuid::Uuid;
pub struct SiteSpeech {
    pub scope: Scope,
    pub store: PgStore,
    pub context: WorkspaceContext,
    pub fence: WriteFence,
    pub permits: Permits,
    pub account_workspaces: bool,
    pub open: Box<dyn Fn() -> bool + Send + Sync>,
}
struct Handler {
    site: SiteSpeech,
    seen: Mutex<BTreeMap<Uuid, i64>>,
}
impl SiteSpeech {
    pub fn router(self) -> Router {
        Router::new()
            .route(PATH, get(upgrade))
            .with_state(Arc::new(Handler {
                site: self,
                seen: Mutex::default(),
            }))
    }
}
const DENIED: StatusCode = StatusCode::FORBIDDEN;
const BUSY: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
async fn upgrade(
    State(h): State<Arc<Handler>>,
    uri: Uri,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<Response, StatusCode> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let s = &h.site;
    let one = |key: &'static str| {
        let mut v = headers.get_all(key).iter();
        let item = v.next().ok_or(DENIED)?.to_str().map_err(|_| DENIED)?;
        if v.next().is_some() {
            return Err(DENIED);
        }
        Ok(item)
    };
    if uri.query().is_some()
        || [
            "cookie",
            "authorization",
            "origin",
            "sec-websocket-extensions",
            "transfer-encoding",
            "content-length",
        ]
        .iter()
        .any(|&k| headers.contains_key(k))
        || one("sec-websocket-protocol")? != PROTOCOL
        || !(s.open)()
        || s.scope.cut != s.fence.cut_id()
        || s.scope.epoch != s.fence.cut_epoch()
        || s.scope.wid != s.fence.wid()
    {
        return Err(DENIED);
    }
    let run = Uuid::parse_str(one(RUN)?).map_err(|_| DENIED)?;
    let proof = Proof::decode(one(ENVELOPE)?, one(SIGNATURE)?).map_err(|_| DENIED)?;
    let challenge = one("sec-websocket-key")?;
    if STANDARD.decode(challenge).map_err(|_| DENIED)?.len() != 16 {
        return Err(DENIED);
    }
    let env = s.scope.accept(run, challenge, &proof).map_err(|_| DENIED)?;
    {
        let mut seen = h.seen.lock().map_err(|_| BUSY)?;
        let at = now();
        seen.retain(|_, deadline| *deadline > at);
        if seen.len() >= 1024 || seen.contains_key(&env.request_id) || env.deadline <= at {
            return Err(DENIED);
        }
        seen.insert(env.request_id, env.deadline);
    }
    s.store
        .validate(&s.context, &s.fence)
        .await
        .map_err(|_| DENIED)?;
    let permit = s
        .permits
        .acquire(
            s.fence.wid(),
            &format!("probe:{run}"),
            env.request_id,
            if s.account_workspaces { 2 } else { 4 },
        )
        .map_err(|_| BUSY)?;
    let (raw, mac) = s.scope.response(&env).map_err(|_| DENIED)?;
    if !(s.open)() || env.deadline <= now() {
        return Err(DENIED);
    }
    permit.activate().map_err(|_| DENIED)?;
    let mut response = upgrade
        .protocols([PROTOCOL])
        .max_message_size(FRAME_LIMIT)
        .max_frame_size(FRAME_LIMIT)
        .on_upgrade(move |mut ws| async move {
            let s = &h.site;
            if !permit.cancelled.is_cancelled()
                && (s.open)()
                && env.deadline > now()
                && s.store.validate(&s.context, &s.fence).await.is_ok()
                && (s.open)()
                && env.deadline > now()
            {
                let _ =
                    tokio::time::timeout(Duration::from_millis(400), ws.send(Message::Close(None)))
                        .await;
            }
            drop(permit);
        });
    response
        .headers_mut()
        .insert(ENVELOPE, raw.parse().map_err(|_| DENIED)?);
    response
        .headers_mut()
        .insert(SIGNATURE, mac.parse().map_err(|_| DENIED)?);
    Ok(response)
}
