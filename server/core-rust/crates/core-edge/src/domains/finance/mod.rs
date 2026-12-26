//! Dedicated G exchange. D02 invokes authorize before dispatching stock_ credentials.
use crate::{
    domains::identity::Gateway,
    http::{ApiError, AppState, LegacyJson, Required, Route, Timeout, jobs, legacy},
};
use axum::{
    extract::State,
    http::{HeaderMap, Uri},
    response::Response,
    routing::post,
};
use core_domain::{
    CoreError, Result,
    access::Session,
    domains::{finance::*, identity::token},
    legacy_digest::hash,
    ports::Call,
};
use core_store::{Store, WriteTx};
use core_wire::public::LegacyResponse;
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
    tx.finance_begin(&hash(code), &session).await?;
    tx.commit().await?;
    let result = api.redeem(&gateway, &call, &session, code).await;
    if let Err(e) = &result {
        let mut tx = gateway.write(&call).await?;
        tx.finance_end(
            &session,
            if matches!(
                e,
                CoreError::Identity {
                    status: 400..=499,
                    ..
                }
            ) {
                "failed"
            } else {
                "unknown"
            },
        )
        .await?;
        tx.commit().await?;
    }
    Ok(legacy(LegacyResponse {
        status: 200,
        body: result?,
    }))
}
impl FinanceEdge {
    async fn redeem(&self, g: &Gateway, call: &Call, session: &str, code: &str) -> Result<Value> {
        let reply = self
            .stock
            .request(
                "session-exchanges/redeem",
                Some(json!({"code":code,"coreId":self.stock.core})),
                Auth::Service,
                None,
            )
            .await?;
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
    /// Call with D02's selected bearer/cookie and the same parsed request body that will be forwarded.
    /// Never retry a rejected local session as an ordinary user.
    pub async fn authorize(
        &self,
        g: &Gateway,
        bearer: &str,
        method: &str,
        uri: &Uri,
        body: &Value,
    ) -> Result<Session> {
        if !bearer.starts_with("stock_") {
            return Err(CoreError::Unauthorized);
        }
        let digest = hash(bearer);
        let row = g.read().await?.finance_local(&digest).await?;
        let session = Session {
            id: s(&row["id"]).into(),
            version: row["version"].as_u64().ok_or(CoreError::Unauthorized)?,
        };
        let bot = self
            .transfer
            .verify(
                self.primary,
                &session,
                s(&row["issuer"]),
                s(&row["subject"]),
            )
            .await?;
        allowed(
            method,
            uri.path(),
            uri.query().unwrap_or_default(),
            body,
            &bot,
        )?;
        if g.read().await?.finance_local(&digest).await? != row {
            return Err(CoreError::Unauthorized);
        }
        Ok(session)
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
        let current = self.managed_channel(app).await?;
        if current["version"] != version {
            return Err(error(409, "通道版本已变化，请刷新"));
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
