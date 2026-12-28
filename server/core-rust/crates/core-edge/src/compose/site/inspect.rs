//! A root-only listener. It is independent of the temporary handler,
//! its grants, and its shutdown and recovery protocol.
use super::*;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, Uri},
    response::IntoResponse,
    routing::post,
};
use core_domain::{
    access::WriteFence,
    domains::identity::now,
    site::sampling::{Rounds, first_observation},
};
use core_wire::health::{FRESH_MS, Health, INSPECT, Inspect, MAX_REQUEST};
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt, time::Instant};
use tokio::{
    net::{UnixListener, UnixStream, unix::SocketAddr},
    sync::{Mutex, watch},
};

pub(super) struct Root(UnixListener);
impl axum::serve::Listener for Root {
    type Io = UnixStream;
    type Addr = SocketAddr;
    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.0.accept().await {
                Ok((s, a)) if s.peer_cred().is_ok_and(|peer| peer.uid() == 0) => return (s, a),
                Ok(_) => {}
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    }
    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.0.local_addr()
    }
}
pub(super) async fn bind(path: PathBuf) -> io::Result<(Root, http::private_socket::BoundPath)> {
    let (listener, guard) = http::private_socket::bind_with(path, |p| {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600))
    })
    .await?;
    Ok((Root(listener), guard))
}

pub(super) struct Monitor {
    pub site: Launch,
    pub gateway: Arc<Gateway>,
    pub fence: WriteFence,
    pub release: String,
    pub frozen: BTreeMap<Uuid, String>,
    pub rounds: Mutex<Rounds>,
    pub samples: watch::Sender<Option<probes::live::Sample>>,
}
const BUSY: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
impl Monitor {
    pub fn router(self) -> Router {
        Router::new()
            .route(INSPECT, post(inspect))
            .layer(DefaultBodyLimit::max(MAX_REQUEST))
            .layer(axum::middleware::from_fn(limit))
            .with_state(Arc::new(self))
    }
}
async fn limit(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    tokio::time::timeout(Duration::from_secs(7), next.run(req))
        .await
        .unwrap_or_else(|_| BUSY.into_response())
}

async fn inspect(
    State(m): State<Arc<Monitor>>,
    uri: Uri,
    headers: HeaderMap,
    Json(q): Json<Inspect>,
) -> std::result::Result<Json<Health>, StatusCode> {
    if uri.query().is_some()
        || headers.contains_key("cookie")
        || headers.contains_key("authorization")
        || q.release != m.release
        || q.boot != m.site.permit.boot
        || q.cut_id != m.fence.cut_id()
        || q.cut_epoch != m.fence.cut_epoch()
        || q.edge != m.fence.wid()
        || q.listener_pid != std::process::id()
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let received = Instant::now();
    let t = now();
    let start = first_observation(&q, t, received).ok_or(BUSY)?;
    let until = start
        .checked_add(Duration::from_millis(FRESH_MS as u64))
        .ok_or(BUSY)?;
    let mut publish = if q.root_observation.sample_id.is_some() {
        let mut gate = m.rounds.try_lock().map_err(|_| BUSY)?;
        let r = gate.begin(&q, m.site.phase(), t, received).ok_or(BUSY)?;
        // Clear on admission, before any await. Timeout, cancellation or
        // failed second measurement must not revive the first sample.
        m.samples.send_replace(None);
        Some((gate, r))
    } else {
        None
    };
    let permit = m.site.current().map_err(|_| BUSY)?;
    let facts = tokio::time::timeout_at(
        until.into(),
        m.gateway.measure_site(&q, permit.mode, &m.fence, &m.frozen),
    )
    .await
    .map_err(|_| BUSY)?
    .map_err(|_| BUSY)?;
    if m.site.current().map_err(|_| BUSY)? != permit
        || !facts.reply.matches(&q, &m.frozen, now())
        || Instant::now() > until
    {
        return Err(BUSY);
    }
    if let Some((book, r)) = publish.take() {
        let resources = q.root_observation.resources.ok_or(BUSY)?;
        let routes = facts
            .counts
            .into_iter()
            .map(|(wid, imported)| {
                (
                    wid,
                    probes::LegacyRoute {
                        target: probes::Traffic::Node,
                        imported,
                    },
                )
            })
            .collect();
        let data = &facts.reply.measurement;
        let held = data.primary_writer == core_wire::health::Traffic::Hold;
        let health = probes::Measurement {
            listener_pid: data.listener_pid,
            traffic: probes::Traffic::Gateway,
            public_writer: probes::Traffic::Gateway,
            primary_writer: if held {
                probes::Traffic::Hold
            } else {
                probes::Traffic::Gateway
            },
            node: probes::Process::Healthy,
            gateway: probes::Process::Healthy,
            postgres: probes::Process::Healthy,
            workspace: if held {
                probes::Process::Disabled
            } else {
                probes::Process::Healthy
            },
            permit_live: data.permit_live,
            node_tasks: data.node_tasks,
            node_outbox: data.node_outbox,
            node_unknown: data.node_unknown,
            wrong_routes: data.wrong_routes,
            dual_writers: data.dual_writers,
        };
        let sample = probes::live::Sample {
            request_id: r.request_id,
            cut_id: m.fence.cut_id(),
            epoch: m.fence.cut_epoch(),
            at: r.started.into(),
            health,
            held_primary_status: held.then_some(facts.reply.primary_status),
            resources: Some(probes::Resources {
                snapshot: resources.snapshot,
                legacy_primary_handles: resources.legacy_primary_handles,
                usage: resources.usage,
                limits: resources.limits,
            }),
            routes,
        };
        if !book.fresh(&r, m.site.phase(), now(), Instant::now())
            || m.site.temporary.is_cancelled()
            || facts.reply.sample_id != Some(r.challenge)
        {
            return Err(BUSY);
        }
        m.samples.send(Some(sample)).map_err(|_| BUSY)?;
    }
    Ok(Json(facts.reply))
}
