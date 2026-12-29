//! Unmodified Node speaks HTTP/1.1, never the private G -> N protocol.
use super::*;
use crate::domains::dictation;
use axum::http::{Uri, Version};
use core_domain::domains::dictation::{GLOBAL_LIMIT, HANDSHAKE, Permit};
use core_domain::site::account::unified_session_digest;
use core_wire::domains::identity::{ENVELOPE, SIGNATURE};
use std::{net::SocketAddr, sync::Mutex as SyncMutex};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

#[derive(Clone, PartialEq, Eq, Hash)]
enum StreamKey {
    Device(String),
    Session(String),
}
type Streams = Arc<SyncMutex<HashMap<StreamKey, HashMap<Uuid, CancellationToken>>>>;

pub struct PassthroughBackend {
    address: SocketAddr,
    limit: Arc<Semaphore>,
    streams: Streams,
}

struct Registration {
    streams: Streams,
    digest: StreamKey,
    id: Uuid,
}
impl Drop for Registration {
    fn drop(&mut self) {
        let mut table = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(group) = table.get_mut(&self.digest) {
            group.remove(&self.id);
            if group.is_empty() {
                table.remove(&self.digest);
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct Relay {
    cancel: CancellationToken,
    _registration: Option<Arc<Registration>>,
    _speech: Option<Arc<Permit>>,
}
impl Relay {
    pub async fn cancelled(&self) {
        self.cancel.cancelled().await
    }
}

impl PassthroughBackend {
    pub fn new(address: SocketAddr) -> Result<Self> {
        if !address.ip().is_loopback() || address.port() == 0 {
            return Err(CoreError::Invalid);
        }
        Ok(Self {
            address,
            limit: Arc::new(Semaphore::new(4096)),
            streams: Default::default(),
        })
    }
    // Register before reading the directory. Activation racing a handshake
    // either sees this guard or is already visible in the lookup snapshot.
    pub(super) fn prepare(&self, req: &Request, shutdown: &CancellationToken) -> Relay {
        let cancel = shutdown.child_token();
        let registration = if proxy::is_ws(req.headers()) {
            auth::credential(req.headers()).ok().and_then(|credential| {
                let digest = if req.uri().path() == "/dcp/v1/connect" {
                    StreamKey::Device(hash(credential))
                } else {
                    StreamKey::Session(unified_session_digest(credential).ok()?)
                };
                let id = Uuid::new_v4();
                self.streams
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .entry(digest.clone())
                    .or_default()
                    .insert(id, cancel.clone());
                Some(Arc::new(Registration {
                    streams: self.streams.clone(),
                    digest,
                    id,
                }))
            })
        } else {
            None
        };
        Relay {
            cancel,
            _registration: registration,
            _speech: None,
        }
    }

    pub(super) fn disconnect_digests(&self, devices: Vec<String>, sessions: Vec<String>) -> usize {
        let mut table = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 0;
        for digest in devices
            .into_iter()
            .map(StreamKey::Device)
            .chain(sessions.into_iter().map(StreamKey::Session))
        {
            if let Some(group) = table.remove(&digest) {
                count += group.len();
                for token in group.into_values() {
                    token.cancel()
                }
            }
        }
        count
    }

    pub(super) async fn forward(
        &self,
        mut req: Request,
        mut relay: Relay,
        state: &http::AppState,
    ) -> Result<Response> {
        let permit = self
            .limit
            .clone()
            .try_acquire_owned()
            .map_err(|_| CoreError::Busy)?;
        let upgrade = proxy::is_ws(req.headers());
        if req.method() == "CONNECT" || (upgrade && req.method() != "GET") {
            return Err(CoreError::Forbidden);
        }
        let speech = upgrade && req.uri().path() == core_wire::domains::dictation::PATH;
        if speech {
            // N still authenticates its own users and enforces its per-account
            // limit. Count this transparent relay in the same global pool as W.
            let gate = state.service::<dictation::Gate>()?;
            dictation::check_origin(gate.proxy.as_ref(), req.headers())?;
            let ticket = gate
                .permits
                .acquire(Uuid::nil(), "node", Uuid::new_v4(), GLOBAL_LIMIT)?;
            ticket.activate()?;
            relay._speech = Some(Arc::new(ticket));
        }
        let uri = req
            .uri()
            .path_and_query()
            .ok_or(CoreError::Invalid)?
            .clone();
        *req.uri_mut() = Uri::builder()
            .path_and_query(uri)
            .build()
            .map_err(|_| CoreError::Invalid)?;
        *req.version_mut() = Version::HTTP_11;
        let headers = req.headers_mut();
        proxy::strip_hop(headers);
        headers.remove(ENVELOPE);
        headers.remove(SIGNATURE);
        if upgrade {
            proxy::ws_headers(headers);
        } else {
            req.extensions_mut().remove::<hyper::upgrade::OnUpgrade>();
        }
        let cancel = relay.cancel.clone();
        req.extensions_mut().insert(relay);
        let stream = proxy::bounded_connect(tokio::net::TcpStream::connect(self.address))
            .await
            .map_err(|_| CoreError::Busy)?;
        tokio::select! {
            biased;
            _=cancel.cancelled()=>Err(CoreError::Busy),
            _=tokio::time::sleep(HANDSHAKE), if speech=>Err(CoreError::Busy),
            result=proxy::send(stream,req,permit)=>result
        }
    }
}
