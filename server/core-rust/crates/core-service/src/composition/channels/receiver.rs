use super::*;
use core_store::Store;
use tokio::sync::OwnedRwLockReadGuard;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub(crate) struct ReceiverGate {
    app: Option<String>,
    peer: Peer,
    token: Arc<Mutex<CancellationToken>>,
    sockets: Arc<RwLock<()>>,
}

pub(crate) struct Lease {
    _active: OwnedRwLockReadGuard<()>,
    pub(crate) stop: CancellationToken,
}

impl ReceiverGate {
    pub(super) fn new(app: Option<String>, peer: Peer) -> Self {
        Self {
            app,
            peer,
            token: Arc::new(Mutex::new(CancellationToken::new())),
            sockets: Arc::default(),
        }
    }
    fn check(&self, app: &str) -> Result<()> {
        if app.is_empty() || self.app.as_deref() != Some(app) {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
    async fn ownership(&self, app: &str) -> Result<Value> {
        self.check(app)?;
        let row = self
            .peer
            .client
            .call(self.peer.wid, EdgeRequest::Ownership { app })
            .await?;
        if row["managed"] != true
            || row["appId"] != app
            || number(&row["version"]).is_none()
            || !matches!(s(&row["owner"]), "stock" | "core" | "paused")
        {
            return Err(CoreError::Forbidden);
        }
        Ok(row)
    }

    /// On restart the receipt may still be unknown. Recheck it on every
    /// dial, including the first one, before opening the network socket.
    pub(crate) async fn acquire(
        &self,
        r: &crate::http::jobs::Run,
        app: &str,
    ) -> Result<Option<Lease>> {
        if self.app.as_deref() != Some(app) {
            return Ok(None);
        }
        self.peer.check(r.context.wid())?;
        let active = self.sockets.clone().read_owned().await;
        let stop = self.token.lock().await.clone();
        if stop.is_cancelled() {
            return Err(CoreError::Busy);
        }
        let p = r
            .state
            .store()?
            .read(&r.context)
            .await?
            .finance_pending(&format!("channel:{app}"))
            .await?;
        if p.is_some() {
            return Err(CoreError::UnknownEffect);
        }
        let owner = tokio::select! {
            _=stop.cancelled()=>return Err(CoreError::Busy),
            _=r.stop.cancelled()=>return Err(CoreError::StaleFence),
            result=self.ownership(app)=>result?,
        };
        if owner["owner"] != "core" || stop.is_cancelled() {
            return Err(CoreError::Forbidden);
        }
        Ok(Some(Lease {
            _active: active,
            stop,
        }))
    }
}
pub(super) struct Channel(pub(super) ReceiverGate);
impl Managed for Channel {
    fn ownership<'a>(&'a self, app: &'a str) -> Reply<'a, Value> {
        Box::pin(self.0.ownership(app))
    }
    fn quiesce<'a>(&'a self, app: &'a str) -> Reply<'a, ()> {
        Box::pin(async move {
            self.0.check(app)?;
            self.0.token.lock().await.cancel();
            // Cancellation requests shutdown. The exclusive guard proves
            // that the last serve_private future has actually returned.
            drop(self.0.sockets.write().await);
            Ok(())
        })
    }
    fn resume<'a>(&'a self, app: &'a str) -> Reply<'a, ()> {
        Box::pin(async move {
            if self.0.ownership(app).await?["owner"] != "core" {
                return Err(CoreError::Forbidden);
            }
            let mut token = self.0.token.lock().await;
            if token.is_cancelled() {
                *token = CancellationToken::new();
            }
            Ok(())
        })
    }
    fn transfer<'a>(&'a self, app: &'a str, version: i64, owner: &'a str) -> Reply<'a, Value> {
        Box::pin(async move {
            self.0.check(app)?;
            if !(0..=MAX).contains(&version) || !matches!(owner, "stock" | "core" | "paused") {
                return Err(CoreError::Invalid);
            }
            self.0
                .peer
                .client
                .call(
                    self.0.peer.wid,
                    EdgeRequest::Transfer {
                        app,
                        version,
                        owner,
                    },
                )
                .await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Port;
    impl SignedEdge for Port {
        fn call<'a>(&'a self, _: WorkspaceId, request: EdgeRequest<'a>) -> Reply<'a, Value> {
            Box::pin(async move {
                match request {
                    EdgeRequest::Ownership { app } => {
                        Ok(json!({"managed":true,"appId":app,"version":3,"owner":"core"}))
                    }
                    EdgeRequest::Transfer { .. } => Err(version_conflict()),
                    _ => Err(CoreError::Forbidden),
                }
            })
        }
    }
    #[tokio::test]
    async fn transfer_waits_for_closed_socket_and_preserves_barrier_conflict() {
        let gate = ReceiverGate::new(
            Some("app".into()),
            Peer {
                wid: WorkspaceId::new_v4(),
                client: Arc::new(Port),
            },
        );
        let c = Channel(gate.clone());
        let active = gate.sockets.read().await;
        let stop = gate.token.lock().await.clone();
        let mut closing = c.quiesce("app");
        tokio::select! {_=&mut closing=>panic!("socket still open"),_=stop.cancelled()=>()}
        drop(active);
        closing.await.unwrap();
        assert!(matches!(
            c.transfer("app", 2, "core").await,
            Err(core_domain::CoreError::Identity { status: 409, .. })
        ));
        assert!(c.resume("other").await.is_err());
        c.resume("app").await.unwrap();
        let next = gate.token.lock().await.clone();
        c.resume("app").await.unwrap();
        assert!(stop.is_cancelled() && !next.is_cancelled());
    }
}
