use super::*;
use crate::http::{self, Config, RequestAuth};
use axum::{
    body::Body,
    http::{Request, request::Parts},
};
use core_domain::{
    access::{Grant, GrantVerifier, SignedEnvelope, Verification},
    ports::Authorize,
};
use core_store::postgres::fixture::{Database, isolated};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use futures_util::future::BoxFuture;
use std::{sync::Arc, time::SystemTime};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use uuid::Uuid;

const VERIFIED: &str = r#"{"action":"verified"}"#;
struct Callback(Uuid);
impl GrantVerifier for Callback {
    async fn verify(&self, v: Verification<'_>, _: &Call) -> core_domain::Result<Grant> {
        Ok(v.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::Callback(format!("wecom:{}", self.0)),
            [core_domain::domains::identity::hash(VERIFIED)].into(),
            1,
            None,
        ))
    }
}
impl RequestAuth for Callback {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        _: &'a Parts,
        call: &'a Call,
    ) -> BoxFuture<'a, core_domain::Result<WorkspaceContext>> {
        Box::pin(async move {
            let raw = serde_json::to_vec(&RouteEnvelope {
                version: ROUTE_VERSION,
                wid: self.0,
                target: Target::Workspace,
                route: format!("POST {}", route.0),
                session_id: None,
                session_version: None,
                cut_epoch: 1,
                request_id: Uuid::new_v4(),
                deadline: i64::MAX,
                nonce: "fixture".into(),
            })
            .unwrap();
            self.check(
                SignedEnvelope {
                    raw: &raw,
                    signature: b"fixture",
                },
                "POST",
                route,
                call,
            )
            .await
        })
    }
}

#[tokio::test]
async fn registry_query_does_not_activate_an_unclaimed_edge() {
    async fn scenario(db: Database) {
        let state = AppState::new(
            CancellationToken::new(),
            Config {
                core_id: "fixture".into(),
                now: SystemTime::now,
            },
            db.edge_store().await,
            Arc::new(Callback(db.wid)),
        );
        let router = http::router(&[INTERNAL_ROUTES], state);
        let request = Request::post("/internal/wecom/registry")
            .header("content-type", "application/json")
            .body(Body::from(VERIFIED))
            .unwrap();
        // With no active lease the read must fail closed. A middleware
        // claim would have activated this edge and returned an empty list.
        assert_eq!(router.oneshot(request).await.unwrap().status(), 503);
        let unclaimed: bool =
            sqlx::query_scalar("SELECT owner_boot IS NULL FROM control.authority WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert!(unclaimed);
    }
    isolated(scenario).await;
}
