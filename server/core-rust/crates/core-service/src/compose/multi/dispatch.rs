use super::*;
use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, Method},
    response::{IntoResponse, Response},
};
use core_domain::domains::identity::{Proof, hex, now, sha};
use core_wire::{
    domains::identity::{ENVELOPE, SIGNATURE},
    internal::{ROUTE_VERSION, RouteEnvelope},
};
use http_body_util::BodyExt;
use serde_json::json;

const ADMIN: &str = "/internal/admin/workspaces";

fn one<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values
        .next()
        .and_then(|v| v.to_str().ok())
        .ok_or(CoreError::Unauthorized)?;
    if values.next().is_some() {
        return Err(CoreError::Unauthorized);
    }
    Ok(value)
}

fn verified(key: &Key, request: &Request, path: &str) -> Result<RouteEnvelope> {
    let headers = request.headers();
    let proof = Proof::decode(one(headers, ENVELOPE)?, one(headers, SIGNATURE)?)?;
    let env: RouteEnvelope =
        serde_json::from_slice(proof.signed().raw).map_err(|_| CoreError::Unauthorized)?;
    key.verify(
        proof.signed(),
        &env,
        RouteTarget {
            target: Target::Workspace,
            wid: env.wid,
        },
        env.cut_epoch,
        path,
    )?;
    if env.version != ROUTE_VERSION
        || env.request_id.is_nil()
        || !matches!(env.route.split_once(' '), Some((method, _)) if method == request.method().as_str())
    {
        return Err(CoreError::Forbidden);
    }
    Ok(env)
}

impl MultiWorkspaceHost {
    pub(super) fn business_router(self: &Arc<Self>) -> Router {
        Router::new().fallback(dispatch).with_state(self.clone())
    }
    pub(super) fn admin_router(self: &Arc<Self>) -> Router {
        Router::new().fallback(control).with_state(self.clone())
    }
}

// Router is always ready. Use axum's Service supertrait so no dev-only
// tower dependency or second HTTP connection is needed in production.
fn call<S: axum::ServiceExt<Request>>(mut service: S, request: Request) -> S::Future {
    service.call(request)
}

async fn dispatch(State(host): State<Arc<MultiWorkspaceHost>>, mut request: Request) -> Response {
    let Some(uri) = request.uri().path_and_query() else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let proof = if request.uri().path() == bridge::PATH {
        // This existing private channel uses its own body-bound signature.
        if uri.as_str() != bridge::PATH || request.method() != Method::POST {
            return StatusCode::FORBIDDEN.into_response();
        }
        let body = std::mem::take(request.body_mut());
        let Ok(Ok(bytes)) = timeout(Duration::from_secs(4), to_bytes(body, 16384)).await else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let path = format!("{}#{}", bridge::PATH, hex(&sha(&bytes)));
        *request.body_mut() = Body::from(bytes);
        verified(&host.bridge, &request, &path)
    } else {
        verified(&host.incoming, &request, uri.as_str())
    };
    let Ok(env) = proof else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let (router, drain) = {
        let slots = host.slots.read().await;
        let Some(slot) = slots.get(&env.wid).filter(|s| s.ready()) else {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"code":"workspace_unavailable"})),
            )
                .into_response();
        };
        if slot.epoch != env.cut_epoch {
            return StatusCode::FORBIDDEN.into_response();
        }
        let Some(drain) = slot.drain.upgrade() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        (slot.router.clone(), drain)
    };
    let connection = request
        .extensions()
        .get::<ConnectInfo<transport::Connection>>()
        .cloned();
    let Ok(response) = call(router, request).await;
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        if let Some(ConnectInfo(connection)) = connection {
            connection.upgraded(drain);
        }
        return response;
    }
    response.map(|body| {
        Body::new(body.map_frame(move |frame| {
            let _ = &drain;
            frame
        }))
    })
}

// Empty-body admin protocol: ordinary W envelope with admin_key, exact
// "METHOD /path" and no session. GET uses nil wid and epoch zero. POST
// binds the manifest epoch (also required for deactivation).
async fn control(
    State(host): State<Arc<MultiWorkspaceHost>>,
    request: Request,
) -> std::result::Result<Response, StatusCode> {
    let path = request.uri().path();
    if request.uri().query().is_some()
        || request.headers().contains_key("cookie")
        || request.headers().contains_key("authorization")
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let env = verified(&host.admin, &request, path).map_err(|_| StatusCode::UNAUTHORIZED)?;
    if env.route != format!("{} {path}", request.method())
        || env.session_id.is_some()
        || env.session_version.is_some()
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let wid = env.wid;
    let epoch = env.cut_epoch;
    let list = request.method() == Method::GET && path == ADMIN && wid.is_nil() && epoch == 0;
    let activate = path == format!("{ADMIN}/{wid}/activate");
    let provision = path == format!("{ADMIN}/{wid}/provision");
    if !list
        && (request.method() != Method::POST
            || wid.is_nil()
            || epoch == 0
            || (!activate && !provision && path != format!("{ADMIN}/{wid}/deactivate")))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    if !matches!(
        timeout(Duration::from_secs(2), to_bytes(request.into_body(), 0)).await,
        Ok(Ok(_))
    ) {
        return Err(StatusCode::BAD_REQUEST);
    }
    {
        let mut used = host.nonces.lock().await;
        let time = now();
        used.retain(|_, expires| *expires > time);
        let nonce = env.nonce.split_once('.').ok_or(StatusCode::UNAUTHORIZED)?.0;
        if env.deadline <= time || used.contains_key(nonce) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        if used.len() >= 4096 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        used.insert(nonce.to_owned(), env.deadline);
    }
    if list {
        let slots = host.slots.read().await;
        let items: Vec<_> = slots
            .values()
            .map(|s| {
                json!({
                    "wid":s.wid, "epoch":s.epoch, "ready":s.ready()
                })
            })
            .collect();
        return Ok(Json(json!({"workspaces":items})).into_response());
    }
    // Complete an admitted mutation even if its HTTP client disconnects.
    tokio::spawn(async move {
        if activate || provision {
            host.activate_inner(config::Entry { wid, epoch }, provision)
                .await
        } else {
            host.deactivate(wid, epoch).await
        }
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??;
    Ok(Json(json!({"wid":wid,"epoch":epoch,"ready":activate || provision})).into_response())
}
