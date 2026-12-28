//! A private, signed WebSocket upgrade on the same W endpoint. The
//! ordinary POST bridge remains serialized and never sees an Upgrade.
use crate::probes::{Authority, Result};
use axum::http::StatusCode;
use core_domain::{
    domains::{dictation::Permits, identity::Proof},
    site::speech::{PATH, PROTOCOL, RUN, Scope},
};
use core_wire::domains::{
    dictation::FRAME_LIMIT,
    identity::{ENVELOPE, SIGNATURE},
};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::{
    client_async_with_config,
    tungstenite::{Message, client::IntoClientRequest, protocol::WebSocketConfig},
};
use uuid::Uuid;
const DENIED: StatusCode = StatusCode::FORBIDDEN;
const BUSY: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
pub(super) struct Check {
    pub scope: Scope,
    pub authority: Authority,
    pub open: Box<dyn Fn() -> bool + Send + Sync>,
    pub permits: Permits,
    pub account_workspaces: bool,
}
impl Check {
    async fn current(&self) -> Result<()> {
        let a = &self.authority;
        if a.fence.cut_epoch() != self.scope.epoch
            || a.fence.cut_id() != self.scope.cut
            || !(self.open)()
        {
            return Err(DENIED);
        }
        a.edge
            .validate(&a.context, &a.fence)
            .await
            .map_err(|_| DENIED)?;
        if !(self.open)() {
            return Err(DENIED);
        }
        Ok(())
    }
    pub async fn handshake(
        &self,
        run: Uuid,
        transport: impl AsyncRead + AsyncWrite + Unpin,
    ) -> Result<u16> {
        self.current().await?;
        let mut req = format!("ws://localhost{PATH}")
            .into_client_request()
            .map_err(|_| DENIED)?;
        let challenge = req
            .headers()
            .get("sec-websocket-key")
            .ok_or(DENIED)?
            .to_str()
            .map_err(|_| DENIED)?;
        let env = self.scope.request(run, challenge).map_err(|_| DENIED)?;
        let permit = self
            .permits
            .acquire(
                self.scope.wid,
                &format!("probe:{run}"),
                env.request_id,
                if self.account_workspaces { 2 } else { 4 },
            )
            .map_err(|_| BUSY)?;
        let (raw, mac) = self.scope.key.sign(&env).map_err(|_| DENIED)?.encode();
        let headers = req.headers_mut();
        for (k, v) in [
            (RUN, run.to_string()),
            (ENVELOPE, raw),
            (SIGNATURE, mac),
            ("sec-websocket-protocol", PROTOCOL.to_owned()),
        ] {
            headers.insert(k, v.parse().map_err(|_| DENIED)?);
        }
        let config = WebSocketConfig::default()
            .max_frame_size(Some(FRAME_LIMIT))
            .max_message_size(Some(FRAME_LIMIT));
        let (mut ws, response) = client_async_with_config(req, transport, Some(config))
            .await
            .map_err(|_| BUSY)?;
        let one = |k: &'static str| {
            let mut vals = response.headers().get_all(k).iter();
            let v = vals.next().ok_or(DENIED)?.to_str().map_err(|_| DENIED)?;
            if vals.next().is_some() {
                return Err(DENIED);
            }
            Ok(v)
        };
        if response.status() != StatusCode::SWITCHING_PROTOCOLS
            || one("sec-websocket-protocol")? != PROTOCOL
        {
            return Err(DENIED);
        }
        let proof = Proof::decode(one(ENVELOPE)?, one(SIGNATURE)?).map_err(|_| DENIED)?;
        self.scope.confirmed(env, &proof).map_err(|_| DENIED)?;
        permit.activate().map_err(|_| DENIED)?;
        if !matches!(ws.next().await, Some(Ok(Message::Close(None)))) {
            return Err(DENIED);
        }
        ws.flush().await.map_err(|_| BUSY)?;
        self.current().await?;
        if permit.cancelled.is_cancelled() {
            return Err(DENIED);
        }
        Ok(response.status().as_u16())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::domains::identity::Key;
    use core_store::postgres::fixture::{call, isolated};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    #[tokio::test]
    async fn site_dictation_upgrade_is_fenced_capacity_limited_and_close_only() {
        isolated(|db| async move {
            let edge = db.edge_store().await;
            let primary: Uuid =
                sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
                    .bind(db.wid)
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
            let context = core_store::test_support::workspace(db.wid, 1).0;
            let job = core_store::test_support::workspace(primary, 1).0;
            let fence = context.claim(&edge, &call()).await.unwrap();
            let work = job.claim(&db.other, &call()).await.unwrap();
            let scope = Scope {
                key: Key::new(&[23; 32]).unwrap(),
                cut: db.cut,
                epoch: 1,
                wid: primary,
                release: "d".repeat(64),
            };
            let w_permits = Permits::default();
            let flag = Arc::new(AtomicBool::new(true));
            let live = flag.clone();
            let router = core_service::site_speech::SiteSpeech {
                scope: scope.clone(),
                store: db.other.clone(),
                context: job,
                fence: work,
                permits: w_permits.clone(),
                account_workspaces: true,
                open: Box::new(move || live.load(Ordering::SeqCst)),
            }
            .router();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let client = Check {
                authority: Authority {
                    context,
                    fence,
                    edge,
                },
                scope,
                open: Box::new(|| true),
                permits: Permits::default(),
                account_workspaces: true,
            };
            let test = || async {
                client
                    .handshake(
                        Uuid::new_v4(),
                        tokio::net::TcpStream::connect(addr).await.unwrap(),
                    )
                    .await
            };
            assert_eq!(test().await.unwrap(), 101);
            let a = w_permits
                .acquire(primary, "busy-a", Uuid::new_v4(), 2)
                .unwrap();
            let b = w_permits
                .acquire(primary, "busy-b", Uuid::new_v4(), 2)
                .unwrap();
            assert!(test().await.is_err());
            drop((a, b));
            flag.store(false, Ordering::SeqCst);
            assert!(test().await.is_err());
            flag.store(true, Ordering::SeqCst);
            assert_eq!(test().await.unwrap(), 101);
            db.other.revoke();
            assert!(test().await.is_err());
            db.phase("FROZEN").await;
            assert_eq!(test().await, Err(DENIED));
            task.abort();
        })
        .await;
    }
}
