//! Dedicated G exchange. D02 invokes authorize_proxy before dispatching stock_ credentials.
mod proxy;
use crate::{
    domains::identity::Gateway,
    http::{ApiError, AppState, LegacyJson, Required, Route, Timeout, jobs, legacy},
};
use axum::{extract::State, http::HeaderMap, response::Response, routing::post};
use core_domain::{
    CoreError, Result,
    access::Session,
    domains::{finance::*, identity::token},
    legacy_digest::hash,
    ports::Call,
};
use core_store::{Store, WriteTx};
use core_wire::public::LegacyResponse;
pub use proxy::FinanceRequest;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

pub trait Transfer: Send + Sync {
    /// Signed, one-use handoff to W. Its response contains only the assistant id.
    fn accept<'a>(&'a self, wid: Uuid, session: &'a str, grant: &'a Value) -> Reply<'a, String>;
    /// D02 installs the legacy locator before returning N's response.
    fn legacy<'a>(&'a self, wid: Uuid, session: &'a str, grant: &'a Value) -> Reply<'a, Value>;
    fn verify<'a>(
        &'a self,
        wid: Uuid,
        session: &'a Session,
        issuer: &'a str,
        subject: &'a str,
    ) -> Reply<'a, String>;
}
pub struct FinanceEdge {
    pub primary: Uuid,
    pub stock: Stock,
    pub transfer: Arc<dyn Transfer>,
}
pub const INTERNAL_ROUTES: &[Route] = &[];
pub const ROUTES: &[Route] =
    &[Route::new("/api/finance/exchange", Timeout::Long, || post(exchange)).public()];
async fn exchange(
    State(state): State<AppState>,
    Required(call): Required<Call>,
    headers: HeaderMap,
    data: LegacyJson<Value>,
) -> std::result::Result<Response, ApiError> {
    if headers.contains_key("origin") || headers.contains_key("sec-fetch-site") {
        return Err(error(403, "金融会话交换仅供服务端使用").into());
    }
    let api = state
        .service::<FinanceEdge>()
        .map_err(|_| error(503, "此 Core 尚未连接 Stock"))?;
    let gateway = state.service::<Arc<Gateway>>()?;
    api.stock.authenticate(
        headers
            .get("authorization")
            .and_then(|h| h.to_str().ok())
            .unwrap_or(""),
    )?;
    if data.value["instanceId"] != api.stock.instance {
        return Err(error(403, "Stock 实例不匹配").into());
    }
    let code = field(&data.value["code"], 512)?;
    let session = Uuid::new_v4().to_string();
    let mut tx = gateway.write(&call).await?;
    if let Some(close) = data.value.get("closeUnknown") {
        if close != true {
            return Err(CoreError::Invalid.into());
        }
        tx.finance_close_exchange(&hash(code)).await?;
        tx.commit().await?;
        return Ok(legacy(LegacyResponse {
            status: 200,
            body: json!({"closed":true}),
        }));
    }
    tx.finance_begin(&hash(code), &session).await?;
    tx.commit().await?;
    let upstream = api
        .stock
        .request(
            "session-exchanges/redeem",
            Some(json!({"code":code,"coreId":api.stock.core})),
            Auth::Service,
            None,
        )
        .await;
    let (result, failure) = match upstream {
        Ok(reply) => (
            api.redeem(&gateway, &call, &session, reply).await,
            "unknown",
        ),
        Err(e) => {
            // Only the initial POST may release the digest. A later
            // handoff failure cannot make a redeemed code reusable.
            let state = if is_unsent(&e) {
                "unsent"
            } else if matches!(
                e,
                CoreError::Identity {
                    status: 400 | 401 | 403 | 404 | 409 | 410 | 422,
                    ..
                }
            ) {
                "failed"
            } else {
                "unknown"
            };
            (Err(e), state)
        }
    };
    if result.is_err() {
        let mut tx = gateway.write(&call).await?;
        tx.finance_end(&session, failure).await?;
        tx.commit().await?;
    }
    Ok(legacy(LegacyResponse {
        status: 200,
        body: result?,
    }))
}
impl FinanceEdge {
    async fn redeem(&self, g: &Gateway, call: &Call, session: &str, reply: Value) -> Result<Value> {
        let target = {
            let mut tx = g.read().await?;
            let issuer = tx.provider().await?.base;
            self.stock.check(&reply, &issuer, None)?;
            tx.session_owner(&issuer, s(&reply["subject"]), self.primary)
                .await?
        };
        let grant = json!({"issuer":reply["issuer"],"subject":reply["subject"],"instanceId":self.stock.instance,"coreId":self.stock.core,
            "delegationId":reply["delegationId"],"expiresAt":reply["expiresAt"],"delegationToken":field(&reply["delegationToken"],1024)?,"refreshToken":field(&reply["refreshToken"],1024)?});
        if target != self.primary {
            let value = self.transfer.legacy(target, session, &grant).await?;
            let mut tx = g.write(call).await?;
            tx.finance_end(session, "sent").await?;
            tx.commit().await?;
            return Ok(value);
        }
        let bot = self.transfer.accept(target, session, &grant).await?;
        if bot.is_empty() {
            return Err(CoreError::Forbidden);
        }
        let bearer = format!("stock_{}", token()?);
        let mut tx = g.write(call).await?;
        tx.finance_issue(session, &hash(&bearer), &grant, self.primary)
            .await?;
        tx.commit().await?;
        Ok(json!({"botId":bot,"token":bearer,"expiresAt":grant["expiresAt"]}))
    }
}
pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: "finance.exchanges",
    owner: jobs::Owner::Edge,
    schedule: jobs::Schedule::Every(Duration::from_secs(30)),
    stop: jobs::Stop::Cancel,
    run: |r| {
        Box::pin(async move {
            loop {
                let mut tx = r.state.store()?.write(&r.context, &r.fence).await?;
                let more = tx.finance_recover(true).await?;
                tx.commit().await?;
                if !more {
                    break;
                }
            }
            Ok(None)
        })
    },
}];

/// Called by the authenticated D18 adapter after checking ownership of the managed app.
impl FinanceEdge {
    pub async fn managed_channel(&self, app: &str) -> Result<Value> {
        if self.stock.managed.as_deref() != Some(app) || app.is_empty() {
            return Err(error(409, "此工作区尚未指定受管金融飞书应用"));
        }
        let value = self
            .stock
            .request("channels/feishu", None, Auth::Service, None)
            .await?;
        if value["managed"] != true || value["appId"] != app {
            return Err(error(409, "Stock 与 Core 的受管飞书应用不一致"));
        }
        Ok(value)
    }
    /// W has already committed the channel operation and quiesced the connector where required.
    pub async fn change_channel(&self, app: &str, version: i64, owner: &str) -> Result<Value> {
        if !(0..=MAX).contains(&version) || !matches!(owner, "paused" | "stock" | "core") {
            return Err(error(400, "通道状态或版本无效"));
        }
        let current = self.managed_channel(app).await.map_err(not_sent)?;
        if current["version"] != version {
            return Err(not_sent(error(409, "通道版本已变化，请刷新")));
        }
        self.stock
            .request(
                "channels/feishu",
                Some(json!({"expectedVersion":version,"owner":owner,"appId":app})),
                Auth::Service,
                None,
            )
            .await
    }
}

#[cfg(test)]
mod tests;
