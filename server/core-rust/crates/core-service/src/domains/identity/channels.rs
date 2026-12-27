use super::*;
use crate::composition::{EdgeRequest, SignedEdge};
use core_domain::domains::finance::{Reply, internal::*};
use serde_json::{Value, json};
use tokio::time::{Duration, Instant};

impl SignedEdge for WorkspaceAuth {
    fn call<'a>(&'a self, wid: Uuid, request: EdgeRequest<'a>) -> Reply<'a, Value> {
        Box::pin(async move {
            if wid != self.wid {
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
