//! Only private Feishu's signed scan registration uses this link.
use crate::{
    domains::identity::Gateway,
    http::{self, ApiError, AppState, LegacyJson, Required, Route, Timeout},
};
use axum::{extract::State, http::HeaderMap, response::Response, routing::post};
use core_domain::{
    CoreError,
    domains::{
        identity::{Proof, now},
        shared_feishu::{Link, verify},
    },
    ports::Call,
};
use core_store::WriteTx;
use core_wire::{
    domains::shared_feishu::{Packet, REGISTER_SCAN, ScanRoute},
    internal::{RouteEnvelope, RouteTarget, Target},
    public::LegacyResponse,
};
use serde_json::json;
use std::sync::Arc;

pub struct Shared {
    pub link: Link,
}

pub const INTERNAL_ROUTES: &[Route] =
    &[
        Route::new(REGISTER_SCAN, Timeout::Normal, || post(register_scan))
            .public()
            .body_limit(8192),
    ];

/// Store a digest and a short routing lifetime. The URL stays in the
/// signing workspace and is rechecked there on every GET.
async fn register_scan(
    State(state): State<AppState>,
    Required(call): Required<Call>,
    h: HeaderMap,
    LegacyJson { value: packet, .. }: LegacyJson<Packet>,
) -> std::result::Result<Response, ApiError> {
    if h.contains_key("cookie") || h.contains_key("authorization") {
        return Err(CoreError::Unauthorized.into());
    }
    let cfg = state.service::<Arc<Shared>>()?;
    let link = &cfg.link;
    let gateway = state.service::<Arc<Gateway>>()?;
    // A packet uses its own body-bound proof, not the service headers.
    // Use the untrusted wid only to select the expected target for verify.
    let target = if gateway.is_unified() {
        let proof = Proof::decode(&packet.envelope, &packet.signature)?;
        let env: RouteEnvelope =
            serde_json::from_slice(proof.signed().raw).map_err(|_| CoreError::Unauthorized)?;
        RouteTarget {
            wid: env.wid,
            target: Target::Workspace,
        }
    } else {
        link.target
    };
    let (env, r) = verify::<ScanRoute>(&link.inbound, target, link.epoch, REGISTER_SCAN, &packet)?;
    if !gateway.accepts_scan(target, env.cut_epoch) || env.request_id.is_nil() {
        return Err(CoreError::Forbidden.into());
    }
    // Tolerate a small W/G clock difference without extending the
    // lifetime of the route beyond fifteen minutes on this gateway.
    let limit = now() + 900_000;
    if r.digest.len() != 64
        || !r
            .digest
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        || r.expires > limit + 30_000
    {
        return Err(CoreError::Invalid.into());
    }
    let mut tx = gateway.write(&call).await?;
    if gateway.is_unified() {
        gateway.admit_return_account(tx.account_return_route(env.wid).await?)?;
    }
    tx.consume_nonce(&env.nonce, env.deadline).await?;
    tx.register_resource(
        "feishu_scan",
        &r.digest,
        &core_store::domains::identity::Resource {
            destination: target,
            version: 1,
            principal: "feishu_scan".into(),
        },
        r.expires.min(limit),
    )
    .await?;
    tx.commit().await?;
    Ok(http::legacy(LegacyResponse {
        status: 200,
        body: json!({"ok":true}),
    }))
}
