//! Keep the permit until the signed W/N relay ends, including failed upgrades.
use crate::http::{self, ApiError, AppState, Required, Route, StreamContext, Timeout};
use axum::{
    extract::{
        State,
        ws::{WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, Uri},
    response::Response,
    routing::get,
};
use core_domain::{
    CoreError,
    access::WorkspaceContext,
    domains::{
        dictation::{HANDSHAKE, Permits},
        sync_push::{Pending, session},
    },
    ports::Call,
};
use core_wire::domains::dictation::{FRAME_LIMIT, PATH};
use std::sync::Arc;

pub const ROUTES: &[Route] = &[Route::new(PATH, Timeout::Stream, || get(open)).authenticate_only()];
pub const INTERNAL_ROUTES: &[Route] = &[];
/// D02 verifies Host/Origin and the session, then establishes the signed
/// backend handshake before returning the relay. No automatic reconnection.
pub trait Proxy: Send + Sync {
    /// D02 resolves a configured public origin or rejects an unknown Host.
    fn origin_for(&self, host: &str) -> Option<String>;
    fn handshake<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        headers: &'a HeaderMap,
        call: &'a Call,
    ) -> Pending<'a, Box<dyn Relay>>;
}
pub trait Relay: Send {
    fn forward<'a>(self: Box<Self>, client: &'a mut WebSocket) -> Pending<'a, ()>;
}
pub struct Gate {
    pub permits: Permits,
    pub proxy: Arc<dyn Proxy>,
    pub account_workspaces: bool,
}
pub(crate) fn check_origin(proxy: &dyn Proxy, h: &HeaderMap) -> core_domain::Result<()> {
    let host = h
        .get("host")
        .and_then(|v| v.to_str().ok())
        .ok_or(CoreError::Forbidden)?;
    let expected = proxy.origin_for(host).ok_or(CoreError::Forbidden)?;
    let bearer = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .filter(|v| !v.is_empty());
    if h.get_all("origin").iter().count() > 1
        || match h.get("origin") {
            Some(v) => v.as_bytes() != expected.as_bytes(),
            None => bearer.is_none(),
        }
    {
        return Err(CoreError::Forbidden);
    }
    let token = bearer.or_else(|| {
        h.get_all("cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|line| line.split(';'))
            .map(str::trim)
            .find_map(|s| s.strip_prefix("nex="))
    });
    if !token.is_some_and(|t| (1..=200).contains(&t.len())) {
        return Err(CoreError::Unauthorized);
    }
    Ok(())
}
async fn open(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(stream): Required<StreamContext>,
    uri: Uri,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    if uri.query().is_some() {
        return Err(CoreError::NotFound.into());
    }
    let gate = state.service::<Gate>()?;
    check_origin(gate.proxy.as_ref(), &headers)?;
    let ticket = gate.permits.acquire(
        ctx.wid(),
        session(&ctx)?,
        ctx.request_id(),
        if gate.account_workspaces { 2 } else { 4 },
    )?;
    let mut call = stream.operation();
    call.deadline = tokio::time::Instant::now() + HANDSHAKE;
    let handshake = async {
        if matches!(ctx.principal(),core_domain::access::Principal::User(id)
            if id == super::identity::speech::LEGACY_OWNER)
        {
            let gateway = state.service::<Arc<super::identity::Gateway>>()?;
            gateway
                .legacy_speech(&ctx, &headers, &call, &gate.permits, stream.clone())
                .await
        } else {
            gate.proxy.handshake(&ctx, &headers, &call).await
        }
    };
    let relay = tokio::select! {
        biased;
        ()=ticket.cancelled.cancelled()=>return Err(CoreError::Unauthorized.into()),
        result=tokio::time::timeout_at(call.deadline,handshake)=>result.map_err(|_|CoreError::Busy)??,
    };
    Ok(http::websocket(
        upgrade.max_message_size(FRAME_LIMIT),
        stream,
        move |client| {
            Box::pin(async move {
                let revoked = if ticket.activate().is_ok() {
                    tokio::select! {
                        biased;
                        ()=ticket.cancelled.cancelled()=>true,
                        result=relay.forward(client)=>matches!(result, Err(CoreError::Unauthorized)),
                    }
                } else {
                    ticket.cancelled.is_cancelled()
                };
                if revoked {
                    let msg = axum::extract::ws::Message::Text(
                        r#"{"type":"error","code":"unauthorized"}"#.into(),
                    );
                    let _ =
                        tokio::time::timeout(std::time::Duration::from_secs(1), client.send(msg))
                            .await;
                }
            })
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_store::{
        postgres::fixture::{Database, isolated},
        test_support::workspace,
    };
    use core_wire::public::RouteId;
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    struct Mock(WorkspaceContext);
    impl http::RequestAuth for Mock {
        fn authorize<'a>(
            &'a self,
            _: RouteId,
            _: &'a axum::http::request::Parts,
            _: &'a Call,
        ) -> Pending<'a, WorkspaceContext> {
            Box::pin(async move { Ok(self.0.clone()) })
        }
    }
    struct Backend;
    impl Proxy for Backend {
        fn origin_for(&self, host: &str) -> Option<String> {
            host.starts_with("127.0.0.1:")
                .then(|| format!("http://{host}"))
        }
        fn handshake<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            h: &'a HeaderMap,
            _: &'a Call,
        ) -> Pending<'a, Box<dyn Relay>> {
            Box::pin(async move {
                if h.contains_key("x-test-disconnect") {
                    return Err(CoreError::Busy);
                }
                Ok(Box::new(Backend) as Box<dyn Relay>)
            })
        }
    }
    impl Relay for Backend {
        fn forward<'a>(self: Box<Self>, client: &'a mut WebSocket) -> Pending<'a, ()> {
            Box::pin(async move {
                client
                    .send(axum::extract::ws::Message::Text("ready".into()))
                    .await
                    .map_err(|_| CoreError::Busy)?;
                let _ = client.recv().await;
                Ok(())
            })
        }
    }
    #[tokio::test]
    async fn strict_origin_and_released_handshake() {
        async fn run(db: Database) {
            let (ctx, _) = workspace(db.wid, 1);
            let stop = tokio_util::sync::CancellationToken::new();
            let gate = Gate {
                permits: Default::default(),
                proxy: Arc::new(Backend),
                account_workspaces: true,
            };
            let app = AppState::new(
                stop.clone(),
                http::Config {
                    core_id: "test".into(),
                    now: std::time::SystemTime::now,
                },
                db.edge_store().await,
                Arc::new(Mock(ctx)),
            )
            .with_service(gate);
            let gate = app.service::<Gate>().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(http::serve(
                listener,
                http::router(&[ROUTES], app),
                stop.clone(),
            ));
            let request = || format!("ws://{addr}{PATH}").into_client_request().unwrap();
            let mut cookie = request();
            cookie
                .headers_mut()
                .insert("cookie", "nex=test".parse().unwrap());
            assert!(
                matches!(tokio_tungstenite::connect_async(cookie).await,Err(tokio_tungstenite::tungstenite::Error::Http(r)) if r.status()==403)
            );
            let mut failed = request();
            failed
                .headers_mut()
                .insert("authorization", "Bearer test".parse().unwrap());
            failed
                .headers_mut()
                .insert("x-test-disconnect", "yes".parse().unwrap());
            assert!(
                matches!(tokio_tungstenite::connect_async(failed).await,Err(tokio_tungstenite::tungstenite::Error::Http(r)) if r.status()==503)
            );
            let mut same = request();
            same.headers_mut()
                .append("cookie", "theme=light".parse().unwrap());
            same.headers_mut()
                .append("cookie", "nex=test".parse().unwrap());
            same.headers_mut()
                .insert("origin", format!("http://{addr}").parse().unwrap());
            let (mut ws, _) = tokio_tungstenite::connect_async(same).await.unwrap();
            assert_eq!(
                ws.next().await.unwrap().unwrap().to_text().unwrap(),
                "ready"
            );
            gate.permits.revoke(db.wid, "fixture");
            assert_eq!(
                ws.next().await.unwrap().unwrap().to_text().unwrap(),
                r#"{"type":"error","code":"unauthorized"}"#
            );
            assert!(matches!(
                ws.next().await,
                Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_)))
            ));
            drop(ws);
            stop.cancel();
            server.await.unwrap().unwrap();
        }
        isolated(run).await
    }
}
