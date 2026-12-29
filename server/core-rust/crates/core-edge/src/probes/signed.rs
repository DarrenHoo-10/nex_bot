//! Serialize the cut's six allowed operations on the pinned W connection.
//! A lost write response can only be followed by cleanup, never a retry.
use super::{
    live::{Request, Work},
    *,
};
use core_domain::domains::identity::{Key, envelope, hex, sha};
use core_wire::{
    cut_probe::{Message, Operation, PATH, ROUTE},
    domains::identity::{ENVELOPE, SIGNATURE},
    internal::{RouteTarget, Target},
};
use tokio::sync::mpsc;

struct Window {
    scope: (Uuid, u64, Uuid),
    authority: Option<Arc<Authority>>,
    gate: Option<Arc<window::Gate>>,
    until: Instant,
    deadline_ms: i64,
    revoked: CancellationToken,
    lease_revoked: CancellationToken,
}

pub struct Bridge {
    client: reqwest::Client,
    base: String,
    outgoing: Key,
    window: Option<Window>,
}

impl Bridge {
    #[cfg(unix)]
    pub fn private(path: &std::path::Path, outgoing: Key) -> Result<Self> {
        if !path.is_absolute() {
            return Err(DENIED);
        }
        Self::new(
            reqwest::Client::builder().unix_socket(path.to_owned()),
            "http://localhost".into(),
            outgoing,
        )
    }
    #[cfg(test)]
    pub fn fixture(port: u16, outgoing: Key) -> Result<Self> {
        Self::new(
            reqwest::Client::builder(),
            format!("http://127.0.0.1:{port}"),
            outgoing,
        )
    }
    #[cfg(any(unix, test))]
    fn new(builder: reqwest::ClientBuilder, base: String, outgoing: Key) -> Result<Self> {
        let client = builder
            .no_proxy()
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_millis(2500))
            .build()
            .map_err(|_| BUSY)?;
        Ok(Self {
            client,
            base,
            outgoing,
            window: None,
        })
    }

    pub(crate) fn for_channel<P: Ports>(mut self, channel: &Channel<P>) -> Self {
        self.window = Some(Window {
            scope: (
                channel.cut.permit.cut_id,
                channel.cut.permit.cut_epoch,
                channel.cut.primary,
            ),
            authority: channel.authority.clone(),
            gate: channel.gate.clone(),
            until: channel.until.unwrap_or_else(Instant::now),
            deadline_ms: channel.cut.probe_deadline_ms.unwrap_or_default(),
            revoked: channel.cut.permit.revoked.clone(),
            lease_revoked: channel.lease_revoked.clone(),
        });
        self
    }

    /// The server owns the last sender. After graceful HTTP drain, also
    /// wait for the single executor to finish any request whose caller left.
    pub(crate) async fn serve_with(
        self,
        requests: mpsc::Receiver<Request>,
        server: impl Future<Output = std::io::Result<()>>,
    ) -> std::io::Result<()> {
        use std::io;
        let executor = self.run(requests);
        tokio::pin!(executor);
        tokio::select! {
            biased;
            result = server => result?,
            _ = &mut executor => return Err(io::Error::other("probe bridge stopped")),
        }
        timeout(Duration::from_secs(3), executor)
            .await
            .map_err(|_| io::ErrorKind::TimedOut.into())
    }

    async fn send<T: serde::de::DeserializeOwned>(
        &self,
        scope: (Uuid, u64, Uuid),
        operation: Operation,
    ) -> Result<T> {
        let (cut_id, epoch, wid) = scope;
        // Admission can expire while a request waits behind another W call.
        // Even cleanup requires the original live authority and deadline.
        let mut until = now() + 2500;
        if let Some(w) = &self.window {
            require(
                w.scope == scope
                    && !w.revoked.is_cancelled()
                    && !w.lease_revoked.is_cancelled()
                    && Instant::now() < w.until
                    && now() < w.deadline_ms,
            )?;
            if let Some(auth) = &w.authority {
                timeout(
                    Duration::from_secs(1),
                    auth.edge.validate(&auth.context, &auth.fence),
                )
                .await
                .map_err(|_| BUSY)?
                .map_err(|_| BUSY)?;
            }
            if let Some(gate) = &w.gate {
                match gate.current() {
                    WindowState::Open => (),
                    WindowState::Closing => require(matches!(operation, Operation::Remove { .. }))?,
                    WindowState::Closed => return Err(DENIED),
                }
            }
            require(
                !w.revoked.is_cancelled()
                    && !w.lease_revoked.is_cancelled()
                    && Instant::now() < w.until
                    && now() < w.deadline_ms,
            )?;
            until = until.min(w.deadline_ms);
        }
        let bytes = serde_json::to_vec(&Message { cut_id, operation }).map_err(|_| DENIED)?;
        let target = RouteTarget {
            target: Target::Workspace,
            wid,
        };
        let mut env =
            envelope(target, epoch, Uuid::new_v4(), None, ROUTE.into(), PATH).map_err(|_| BUSY)?;
        let (salt, path) = env.nonce.split_once('.').ok_or(BUSY)?;
        env.nonce = format!("{salt}~cut-probe~{}.{path}", hex(&sha(&bytes)));
        env.deadline = env.deadline.min(until);
        let (proof, signature) = self.outgoing.sign(&env).map_err(|_| BUSY)?.encode();
        let mut response = self
            .client
            .post(format!("{}{PATH}", self.base))
            .header(ENVELOPE, proof)
            .header(SIGNATURE, signature)
            .header("content-type", "application/json")
            .body(bytes)
            .send()
            .await
            .map_err(|_| BUSY)?;
        if response.status().is_server_error() {
            return Err(BUSY);
        }
        require(response.status() == 200)?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| BUSY)? {
            require(body.len() + chunk.len() <= 4096)?;
            body.extend_from_slice(&chunk);
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Reply<T> {
            request_id: Uuid,
            data: T,
        }
        let reply: Reply<T> = serde_json::from_slice(&body).map_err(|_| BUSY)?;
        require(reply.request_id == env.request_id)?;
        Ok(reply.data)
    }

    pub async fn run(self, mut requests: mpsc::Receiver<Request>) {
        while let Some(req) = requests.recv().await {
            let scope = (req.cut_id, req.epoch, req.primary);
            match req.operation {
                Work::Status(tx) => {
                    let _ = tx.send(self.send(scope, Operation::Status).await);
                }
                Work::Read(tx) => {
                    let _ = tx.send(self.send(scope, Operation::Read).await);
                }
                Work::Handshake(tx) => {
                    let _ = tx.send(self.send(scope, Operation::Handshake).await);
                }
                Work::Complete(id, tx) => {
                    if !tx.is_closed() {
                        let _ = tx.send(self.send(scope, Operation::Complete { id }).await);
                    }
                }
                Work::Event(row, tx) => {
                    let _ = tx.send(
                        self.send(
                            scope,
                            Operation::Event {
                                id: row.id,
                                cursor: row.cursor,
                                boot: row.boot,
                            },
                        )
                        .await,
                    );
                }
                Work::Remove(id, tx) => {
                    let _ = tx.send(self.send(scope, Operation::Remove { id }).await);
                }
            }
        }
    }
}
