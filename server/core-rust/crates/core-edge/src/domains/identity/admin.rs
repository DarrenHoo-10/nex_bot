//! Dedicated loopback listener. Control requests use the multi-W proof.
//! Projection and withdrawal additionally bind the exact body in the nonce.
//! GET signs nil/0. POST signs the account UUID and G's cut epoch.
use super::*;
use axum::{Router, body::to_bytes, http::Method};
use core_wire::{
    domains::identity::{ENVELOPE, SIGNATURE},
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
};
use std::time::Duration;

const BASE: &str = "/internal/admin/accounts";

fn summary(route: &AccountRoute) -> Value {
    let state = match route.state {
        AccountRouteState::Active => "active",
        AccountRouteState::Draining => "draining",
        AccountRouteState::Disabled => "disabled",
    };
    let account = hash(&json!([route.issuer, route.subject]).to_string());
    json!({"accountWid":route.account_wid,"state":state,"routeEpoch":route.route_epoch,"accountSha256":account})
}

impl Gateway {
    pub(crate) fn admin_router(self: &Arc<Self>, key: Key) -> Router {
        Router::new()
            .fallback(control)
            .with_state((self.clone(), key))
    }
    async fn admin(
        &self,
        env: RouteEnvelope,
        op: &str,
        body: &[u8],
        call: &Call,
    ) -> Result<Response> {
        if !self.is_unified() {
            return Err(CoreError::Forbidden);
        }
        let projection = if matches!(op, "stage" | "import") {
            let sealed = std::str::from_utf8(body).map_err(|_| CoreError::Invalid)?;
            let p = self.vault.open::<cutover::Projection>(sealed)?;
            if p.issuer != self.provider.base {
                return Err(CoreError::Forbidden);
            }
            Some(p)
        } else {
            None
        };
        let mut tx = self.write(call).await?;
        tx.consume_nonce(&env.nonce, env.deadline)
            .await
            .map_err(|_| CoreError::Unauthorized)?;
        let wid = env.wid;
        if op == "list" {
            let accounts = tx.list_account_routes(None).await?;
            tx.commit().await?;
            return Ok(reply(
                200,
                json!({"accounts":accounts.iter().map(summary).collect::<Vec<_>>()}),
            ));
        }
        if let Some(p) = projection {
            let route = tx.project_draining_account(wid, &p, op == "stage").await?;
            tx.commit().await?;
            let mut out = summary(&route);
            out["importedSessions"] = json!(p.sessions.len());
            out["importedResources"] = json!(p.resources.len());
            return Ok(reply(200, out));
        }
        if op == "withdraw" {
            let epoch = serde_json::from_slice(body).map_err(|_| CoreError::Invalid)?;
            tx.withdraw_draining_account(wid, epoch).await?;
            tx.commit().await?;
            return Ok(reply(
                200,
                json!({"accountWid":wid,"state":"node","routeEpoch":0}),
            ));
        }
        let route = match op {
            "drain" => {
                tx.set_account_route_state(wid, AccountRouteState::Draining)
                    .await?
            }
            "activate" => {
                tx.set_account_route_state(wid, AccountRouteState::Active)
                    .await?
            }
            "disconnect-ws" => tx
                .account_route_by_wid(wid)
                .await?
                .ok_or(CoreError::NotFound)?,
            _ => return Err(CoreError::NotFound),
        };
        let (devices, sessions) = if op == "drain" || self.passthrough.is_none() {
            (Vec::new(), Vec::new())
        } else {
            (
                tx.list_account_resource_digests(wid, "device").await?,
                tx.list_account_session_digests(wid).await?,
            )
        };
        tx.commit().await?;
        let mut out = summary(&route);
        let disconnected = self
            .passthrough
            .as_ref()
            .map_or(0, |node| node.disconnect_digests(devices, sessions));
        out["disconnectedWs"] = json!(disconnected);
        Ok(reply(200, out))
    }
}

fn authorize(g: &Gateway, key: &Key, req: &Request) -> Result<(RouteEnvelope, &'static str)> {
    let path = req.uri().path();
    let h = req.headers();
    if req.uri().query().is_some()
        || h.contains_key(header::COOKIE)
        || h.contains_key(header::AUTHORIZATION)
    {
        return Err(CoreError::Forbidden);
    }
    let one = |name: &str| {
        let mut values = h.get_all(name).iter();
        let value = values
            .next()
            .and_then(|v| v.to_str().ok())
            .ok_or(CoreError::Unauthorized)?;
        if values.next().is_some() {
            return Err(CoreError::Unauthorized);
        }
        Ok(value)
    };
    let proof =
        Proof::decode(one(ENVELOPE)?, one(SIGNATURE)?).map_err(|_| CoreError::Unauthorized)?;
    let env: RouteEnvelope =
        serde_json::from_slice(proof.signed().raw).map_err(|_| CoreError::Unauthorized)?;
    let wid = env.wid;
    let (op, epoch) = if req.method() == Method::GET && path == BASE && wid.is_nil() {
        ("list", 0)
    } else if req.method() == Method::POST && !wid.is_nil() {
        let op = [
            "drain",
            "activate",
            "disconnect-ws",
            "stage",
            "import",
            "withdraw",
        ]
        .into_iter()
        .find(|action| path == format!("{BASE}/{wid}/{action}"))
        .ok_or(CoreError::Forbidden)?;
        (op, g.ctx.cut_epoch())
    } else {
        return Err(CoreError::Forbidden);
    };
    key.verify(
        proof.signed(),
        &env,
        RouteTarget {
            wid,
            target: Target::Workspace,
        },
        epoch,
        path,
    )
    .map_err(|_| CoreError::Unauthorized)?;
    if env.version != ROUTE_VERSION
        || env.request_id.is_nil()
        || env.route != format!("{} {path}", req.method())
        || env.session_id.is_some()
        || env.session_version.is_some()
    {
        return Err(CoreError::Forbidden);
    }
    Ok((env, op))
}

async fn control(State((g, key)): State<(Arc<Gateway>, Key)>, req: Request) -> Response {
    let (env, op) = match authorize(&g, &key, &req) {
        Ok(v) => v,
        Err(e) => return http::errors::api(e),
    };
    let limit = match op {
        "stage" | "import" => 16 * 1024 * 1024,
        "withdraw" => 32,
        _ => 0,
    };
    let Ok(Ok(body)) =
        tokio::time::timeout(Duration::from_secs(2), to_bytes(req.into_body(), limit)).await
    else {
        return http::errors::api(CoreError::Invalid);
    };
    if limit > 0
        && !env.nonce.split_once('.').is_some_and(|(salt, _)| {
            salt.split_once('~')
                .is_some_and(|(_, digest)| digest == hex(&sha(&body)))
        })
    {
        return http::errors::api(CoreError::Unauthorized);
    }
    // Finish disconnecting sockets even when the caller loses the reply.
    tokio::spawn(async move {
        let call = Call {
            cancel: g.shutdown.get().ok_or(CoreError::Busy)?.child_token(),
            deadline: tokio::time::Instant::now() + Duration::from_secs(10),
        };
        g.admin(env, op, &body, &call).await
    })
    .await
    .unwrap_or(Err(CoreError::Busy))
    .unwrap_or_else(http::errors::api)
}
