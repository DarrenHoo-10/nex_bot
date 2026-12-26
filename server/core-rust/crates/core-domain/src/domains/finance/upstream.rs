use super::*;
use reqwest::{Client, redirect::Policy};
use ring::hmac;
use std::time::Duration;
use zeroize::Zeroizing;
pub const VERSION_CONFLICT: &str = "FINANCE_CHANNEL_VERSION_CONFLICT";
pub fn version_conflict() -> CoreError {
    CoreError::Identity {
        status: 409,
        message: "通道版本已变化，请刷新".into(),
        code: Some(VERSION_CONFLICT),
    }
}
/// Propagate positive evidence that an external mutation never started.
pub fn not_sent(e: CoreError) -> CoreError {
    let public = e.public();
    CoreError::Identity {
        status: public.status,
        message: public.message.into(),
        code: Some("finance_unsent"),
    }
}
pub fn is_unsent(e: &CoreError) -> bool {
    matches!(
        e,
        CoreError::Identity {
            code: Some("finance_unsent"),
            ..
        }
    )
}
pub struct Stock {
    pub instance: String,
    pub core: String,
    pub origin: String,
    pub managed: Option<String>,
    token: Zeroizing<String>,
    client: Client,
}
pub enum Auth<'a> {
    Service,
    Delegation(&'a str),
    Subscription(&'a str),
}
impl Stock {
    pub fn new(
        origin: &str,
        token: String,
        instance: String,
        core: String,
        managed: Option<String>,
    ) -> Result<Self> {
        let invalid = error(400, "Stock 连接需要受信任的服务根地址和凭据");
        let url = url::Url::parse(origin).map_err(|_| invalid.clone())?;
        if token.len() < 32
            || instance.is_empty()
            || core.is_empty()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
            || url.password().is_some()
            || !url.username().is_empty()
            || !(url.scheme() == "https"
                || url.scheme() == "http"
                    && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
        {
            return Err(invalid);
        }
        let client = Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|_| CoreError::Internal)?;
        Ok(Self {
            instance,
            core,
            origin: url.origin().ascii_serialization(),
            managed,
            client,
            token: Zeroizing::new(token),
        })
    }
    pub fn authenticate(&self, raw: &str) -> Result<()> {
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.token.as_bytes());
        let expected = hmac::sign(&key, format!("Bearer {}", self.token.as_str()).as_bytes());
        hmac::verify(&key, raw.as_bytes(), expected.as_ref())
            .map_err(|_| error(401, "Stock 服务凭据无效"))
    }
    pub fn check(&self, v: &Value, issuer: &str, binding: Option<&Value>) -> Result<()> {
        let subject = field(&v["subject"], 250)?;
        let grant = field(&v["delegationId"], 250)?;
        if field(&v["issuer"], 2048)? != issuer
            || field(&v["instanceId"], 250)? != self.instance
            || field(&v["coreId"], 250)? != self.core
            || binding.is_some_and(|b| {
                b["subject"] != subject || b["grant_id"] != grant || b["issuer"] != issuer
            })
        {
            return Err(error(403, MISMATCH));
        }
        if number(&v["expiresAt"]).ok_or(error(502, "Stock 返回的有效期无效"))? <= now() {
            return Err(error(401, "金融委托已过期"));
        }
        Ok(())
    }
    pub async fn request(
        &self,
        path: &str,
        body: Option<Value>,
        auth: Auth<'_>,
        audience: Option<&str>,
    ) -> Result<Value> {
        let url = format!("{}/api/v1/finance/{path}", self.origin);
        let mut req = match body {
            Some(value) => self
                .client
                .post(url)
                .header("content-type", "application/json")
                .body(value.to_string()),
            None => self.client.get(url),
        };
        req = req
            .bearer_auth(self.token.as_str())
            .header("accept", "application/json");
        req = match auth {
            Auth::Service => req,
            Auth::Delegation(lease) => req.header("x-finance-delegation", lease),
            Auth::Subscription(token) => req.header("x-finance-subscription", token),
        };
        if let Some(audience) = audience {
            req = req.header("x-finance-audience", audience)
        }
        let failed = |_: reqwest::Error| error(503, "Stock 服务连接中断");
        let mut r = req.send().await.map_err(|e| {
            // reqwest reports connect/build failures before the HTTP write.
            // Timeouts while reading headers or bodies carry no such proof.
            if e.is_connect() || e.is_builder() {
                not_sent(error(503, "Stock 服务连接中断"))
            } else {
                failed(e)
            }
        })?;
        let status = r.status();
        let mut bytes = Vec::new();
        while let Some(chunk) = r.chunk().await.map_err(failed)? {
            if bytes.len() + chunk.len() > 16 * 1024 * 1024 {
                return Err(CoreError::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        let v = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
        if !status.is_success() {
            if status == 404 && path.starts_with("history?") {
                return Err(error(502, "Stock 历史接口不可用"));
            }
            let detail = if v["detail"].is_object() {
                &v["detail"]
            } else {
                &v
            };
            let code = s(&detail["error"]);
            if path == "channels/feishu"
                && status == 409
                && (code == VERSION_CONFLICT || detail["code"] == VERSION_CONFLICT)
            {
                return Err(version_conflict());
            }
            let mut message = format!("Stock 请求失败 {}", status.as_u16());
            if !code.is_empty()
                && code.len() <= 100
                && code
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            {
                message.push(' ');
                message.push_str(code)
            }
            return Err(CoreError::Identity {
                status: status.as_u16(),
                message: message.into(),
                code: None,
            });
        }
        if !v.is_object() {
            return Err(error(502, "Stock 返回了无效数据"));
        }
        Ok(v)
    }
}
