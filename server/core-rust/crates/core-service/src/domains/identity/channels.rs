use super::*;
use crate::composition::{EdgeRequest, SignedEdge};
use core_domain::domains::finance::{Reply, internal::*};
use serde_json::{Value, json};
use tokio::time::{Duration, Instant};

impl SignedEdge for WorkspaceAuth {
    fn call<'a>(&'a self, wid: Uuid, request: EdgeRequest<'a>) -> Reply<'a, Value> {
        Box::pin(async move {
            // This adapter still serves the ordinary WeCom registry. Never
            // reissue a retired Stock grant or a receiver transfer on restart.
            if wid != self.wid || !matches!(&request, EdgeRequest::Wecom(_)) {
                return Err(CoreError::Forbidden);
            }
            let delegated = matches!(&request, EdgeRequest::ActiveDelegation { .. });
            let (path, body) = match request {
                EdgeRequest::Wecom(body) => (WECOM, body),
                EdgeRequest::ActiveDelegation {
                    session,
                    issuer,
                    subject,
                } => (
                    ACTIVE,
                    json!({"session":session,"issuer":issuer,"subject":subject,"delegated":true}),
                ),
                EdgeRequest::Active {
                    session,
                    issuer,
                    subject,
                } => (
                    ACTIVE,
                    json!({"session":session,"issuer":issuer,"subject":subject}),
                ),
                EdgeRequest::Revoke { session } => (REVOKE, json!({"session":session})),
                EdgeRequest::Ownership { app } => (OWNERSHIP, json!({"appId":app})),
                EdgeRequest::Transfer {
                    app,
                    version,
                    owner,
                } => (
                    TRANSFER,
                    json!({"appId":app,"expectedVersion":version,"owner":owner}),
                ),
            };
            let call = Call {
                cancel: Default::default(),
                deadline: Instant::now() + Duration::from_secs(34),
            };
            let endpoint = if delegated {
                services::Endpoint::Delegated
            } else if path == WECOM {
                services::Endpoint::Registry
            } else {
                services::Endpoint::Stock(path)
            };
            self.signed_json(endpoint, &body, &call).await
        })
    }
}

#[cfg(test)]
#[tokio::test]
async fn finance_active_signed_client_checks_the_exact_reply_variant() {
    use axum::{Router, body::Bytes, http::StatusCode, routing::post};
    use core_store::postgres::fixture::{Database, isolated};
    use core_wire::internal::RouteEnvelope;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    isolated(|db: Database| async move {
        let store = db.store().await;
        let wid = db.wid;
        for (delegated, status, raw, err) in [
            (false, 200, br#"{"ok":true}"#.as_slice(), None),
            (
                false,
                200,
                br#"{"ok":false,"o\u006b":true}"#,
                Some(CoreError::Forbidden),
            ),
            (
                false,
                200,
                br#"{"ok":true,"delegated":true,"version":1}"#,
                Some(CoreError::Forbidden),
            ),
            (false, 200, b"[true]", Some(CoreError::Forbidden)),
            (
                true,
                200,
                br#"{"ok":true,"delegated":true,"version":7}"#,
                None,
            ),
            (true, 200, br#"{"ok":true}"#, Some(CoreError::Unauthorized)),
            (
                true,
                200,
                br#"{"ok":true,"delegated":true,"version":2,"vers\u0069on":7}"#,
                Some(CoreError::Unauthorized),
            ),
            (
                true,
                200,
                b"{\"ok\":true,\"delegated\":true,\"version\":7,\"x\":\"\xff\"}",
                Some(CoreError::Unauthorized),
            ),
            (true, 400, b"bad", Some(CoreError::Forbidden)),
            (true, 401, b"bad", Some(CoreError::Unauthorized)),
            (true, 403, b"bad", Some(CoreError::Forbidden)),
            (true, 503, b"busy", Some(CoreError::Busy)),
            (false, 429, b"busy", Some(CoreError::Busy)),
        ] {
            let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let peer = WorkspaceAuth {
                store: store.clone(),
                wid,
                epoch: 1,
                incoming: Key::new(&[1; 32]).unwrap(),
                outgoing: Key::new(&[2; 32]).unwrap(),
                endpoint: EdgeEndpoint::Loopback(socket.local_addr().unwrap()),
            };
            let verified = Arc::new(AtomicBool::new(false));
            let seen = verified.clone();
            let server = Router::new().route(
                ACTIVE,
                post(move |headers: HeaderMap, body: Bytes| {
                    let seen = seen.clone();
                    async move {
                        let signed = Proof::decode(
                            one(&headers, ENVELOPE).unwrap(),
                            one(&headers, SIGNATURE).unwrap(),
                        )
                        .unwrap();
                        let env: RouteEnvelope =
                            serde_json::from_slice(signed.signed().raw).unwrap();
                        Key::new(&[2; 32])
                            .unwrap()
                            .verify(
                                signed.signed(),
                                &env,
                                RouteTarget {
                                    wid,
                                    target: Target::Workspace,
                                },
                                1,
                                ACTIVE,
                            )
                            .unwrap();
                        let (salt, _) = env.nonce.split_once('.').unwrap();
                        assert!(salt.ends_with(&format!("~stock~{}", digest(&body))));
                        let expected = if delegated {
                            json!({"session":"s","issuer":"i","subject":"u","delegated":true})
                        } else {
                            json!({"session":null,"issuer":"i","subject":"u"})
                        };
                        assert!(serde_json::to_vec(&expected).unwrap() == body);
                        seen.store(true, Ordering::SeqCst);
                        (StatusCode::from_u16(status).unwrap(), raw)
                    }
                }),
            );
            let task = tokio::spawn(async move { axum::serve(socket, server).await.unwrap() });
            let request = if delegated {
                EdgeRequest::ActiveDelegation {
                    session: "s",
                    issuer: "i",
                    subject: "u",
                }
            } else {
                EdgeRequest::Active {
                    session: None,
                    issuer: "i",
                    subject: "u",
                }
            };
            let reply = peer.call(wid, request).await;
            task.abort();
            assert!(verified.load(Ordering::SeqCst));
            if let Some(error) = err {
                assert_eq!(reply.err(), Some(error));
            } else if delegated {
                assert_eq!(reply.unwrap()["version"], 7);
            } else {
                assert_eq!(reply.unwrap(), json!({"ok":true}));
            }
        }
    })
    .await;
}
