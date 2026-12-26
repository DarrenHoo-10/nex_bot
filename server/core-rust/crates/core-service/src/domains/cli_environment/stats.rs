use super::*;
use core_domain::{
    domains::{
        cli_environment::stats::{self as model, Query},
        sync_push::now_ms,
    },
    legacy_digest::hash,
};
use futures_util::future::join_all;
use ring::hmac;
use std::{collections::VecDeque, sync::Mutex, time::Duration};
use time::{OffsetDateTime, macros::format_description};
use zeroize::Zeroizing;

pub struct Owner {
    pub subject: String,
    pub display: Option<String>,
    pub devices: Vec<Value>,
}
use core_store::{domains::cli_environment::StatsBinding, postgres::PgStore};
pub trait Identity: Send + Sync {
    fn owner<'a>(
        &'a self,
        store: &'a PgStore,
        ctx: &'a WorkspaceContext,
        call: &'a Call,
    ) -> Pending<'a, Option<Owner>>;
}
/// D02 looks up cli_stats_binding in G for the signed workspace. D04
/// resolves the exact live gateway connection, never a same-named laptop.
pub trait Directory: Send + Sync {
    fn binding<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        call: &'a Call,
    ) -> Pending<'a, Option<StatsBinding>>;
    fn online(&self, wid: Uuid, device: &str, socket: Uuid) -> bool;
}
pub struct GatewayIdentity {
    pub directory: Arc<dyn Directory>,
}
impl Identity for GatewayIdentity {
    fn owner<'a>(
        &'a self,
        store: &'a PgStore,
        ctx: &'a WorkspaceContext,
        call: &'a Call,
    ) -> Pending<'a, Option<Owner>> {
        Box::pin(async move {
            call.check()?;
            let Some(binding) = self.directory.binding(ctx, call).await? else {
                return Ok(None);
            };
            if binding.wid != ctx.wid()
                || !matches!(ctx.principal(),core_domain::access::Principal::User(id) if id==&binding.user)
            {
                return Err(CoreError::Forbidden);
            }
            let owner = core_domain::domains::devices::Owner {
                workspace: binding.workspace,
                user: binding.user,
                core: String::new(),
                public_core: String::new(),
                nex_user: None,
                host: None,
            };
            let rows = store.read(ctx).await?.devices(&owner, None).await?;
            let mut devices = Vec::new();
            for d in rows.into_iter().filter(|d| d.status == "bound") {
                let mut device = fields(
                    &d.scope["identity"],
                    &[
                        "tokendanceInstallationId",
                        "collectorOwner",
                        "collectorError",
                    ],
                );
                device["online"] = json!(d.connection.is_some_and(|s| self.directory.online(
                    ctx.wid(),
                    &d.id,
                    s
                )));
                device["id"] = json!(d.id);
                device["name"] = json!(d.name);
                device["platform"] = json!(d.platform);
                devices.push(device);
            }
            Ok(Some(Owner {
                subject: binding.subject,
                display: binding.display,
                devices,
            }))
        })
    }
}
struct Entry {
    wid: Uuid,
    subject: String,
    date: String,
    uri: String,
    expires: i64,
    value: Value,
}
pub struct Client {
    http: reqwest::Client,
    base: String,
    secret: Zeroizing<String>,
    cache: Mutex<VecDeque<Entry>>,
}
pub fn iso(ms: i64) -> String {
    let f =
        format_description!("[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z");
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .ok()
        .and_then(|t| t.format(f).ok())
        .unwrap_or_default()
}
fn env(a: &str, b: &str) -> String {
    std::env::var(a)
        .or_else(|_| std::env::var(b))
        .unwrap_or_default()
        .trim()
        .to_owned()
}
impl Client {
    pub fn from_env() -> Result<Option<Self>> {
        let base = env("NEX_TOKENDANCE_API_BASE_URL", "TOKENDANCE_API_BASE_URL");
        if base.is_empty() {
            return Ok(None);
        }
        let mut secret = Zeroizing::new(env(
            "NEX_TOKENDANCE_INTERNAL_SECRET",
            "TOKENDANCE_NEX_INTERNAL_SECRET",
        ));
        if secret.is_empty() {
            let path = env(
                "NEX_TOKENDANCE_INTERNAL_SECRET_FILE",
                "TOKENDANCE_NEX_INTERNAL_SECRET_FILE",
            );
            if !path.is_empty() {
                let s = Zeroizing::new(std::fs::read_to_string(path).unwrap_or_default());
                *secret = s.trim().into()
            }
        }
        if secret.is_empty() {
            return Ok(None);
        }
        let connect = env("NEX_TOKENDANCE_CONNECT_HOST", "TOKENDANCE_CONNECT_HOST");
        Self::new(&base, secret, &connect).map(Some)
    }
    pub fn new(base: &str, secret: Zeroizing<String>, connect: &str) -> Result<Self> {
        let url = reqwest::Url::parse(base).map_err(|_| CoreError::Invalid)?;
        if !matches!(url.scheme(), "http" | "https")
            || url.query().is_some()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || secret.is_empty()
        {
            return Err(CoreError::Invalid);
        }
        let mut builder = reqwest::ClientBuilder::new()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(8));
        if !connect.is_empty() {
            let host = url.host_str().ok_or(CoreError::Invalid)?;
            let addr = std::net::SocketAddr::new(
                connect.parse().map_err(|_| CoreError::Invalid)?,
                url.port_or_known_default().ok_or(CoreError::Invalid)?,
            );
            builder = builder.no_proxy().resolve(host, addr);
        }
        Ok(Self {
            http: builder.build().map_err(|_| CoreError::Internal)?,
            base: base.trim_end_matches('/').into(),
            secret,
            cache: Mutex::new(VecDeque::new()),
        })
    }
    async fn get(&self, wid: Uuid, owner: &Owner, uri: String, day: &str) -> Result<Value> {
        let now = now_ms();
        if let Some(hit) = self
            .cache
            .lock()
            .map_err(|_| CoreError::Internal)?
            .iter()
            .find(|x| {
                x.wid == wid
                    && x.subject == owner.subject
                    && x.date == day
                    && x.uri == uri
                    && x.expires > now
            })
        {
            return Ok(hit.value.clone());
        }
        let ts = iso(now);
        let canonical = format!("GET\n{uri}\n{ts}\n{}\n{}", owner.subject, hash(""));
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.secret.as_bytes());
        let signature = hmac::sign(&key, canonical.as_bytes())
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let mut request = self
            .http
            .get(format!("{}{uri}", self.base))
            .header("Accept", "application/json")
            .header("X-Nex-User-Id", &owner.subject)
            .header("X-Nex-Timestamp", ts)
            .header("X-Nex-Signature", signature);
        if let Some(name) = &owner.display {
            let name = name
                .chars()
                .filter(|c| (' '..='~').contains(c))
                .collect::<String>();
            let name = name.trim().chars().take(80).collect::<String>();
            if !name.is_empty() {
                request = request.header("X-Nex-Display-Name", name)
            }
        }
        let mut res = request.send().await.map_err(|_| CoreError::Timeout)?;
        if res.status() == 404 {
            return Err(CoreError::NotFound);
        }
        if !res.status().is_success() {
            return Err(CoreError::Internal);
        }
        let mut data = vec![];
        while let Some(chunk) = res.chunk().await.map_err(|_| CoreError::Internal)? {
            if data.len() + chunk.len() > 8 * 1024 * 1024 {
                return Err(CoreError::TooLarge);
            }
            data.extend_from_slice(&chunk);
        }
        let value: Value = serde_json::from_slice(&data).map_err(|_| CoreError::Internal)?;
        if !value.is_object() {
            return Err(CoreError::Internal);
        }
        let mut cache = self.cache.lock().map_err(|_| CoreError::Internal)?;
        cache.retain(|x| x.expires > now);
        if cache.len() >= 200 {
            cache.pop_front();
        }
        cache.push_back(Entry {
            wid,
            subject: owner.subject.clone(),
            date: day.into(),
            uri,
            expires: now_ms() + 30_000,
            value: value.clone(),
        });
        Ok(value)
    }
    async fn query(&self, wid: Uuid, owner: &Owner, q: &Query<'_>, kind: &str) -> Result<Value> {
        // No collector link for this laptop. Never widen a scoped quota
        // request to every installation when the selected device is unknown.
        if kind == "quotas" && q.dev.is_some_and(|d| d != "all") && q.installation.is_none() {
            return Ok(q.empty(kind, true, None));
        }
        let endpoints: &[&str] = match kind {
            "overview" => &[
                "summary",
                "calendar",
                "hourly-distribution",
                "filter-options",
                "trends/tokens",
                "breakdowns/agents",
                "breakdowns/models",
                "skills",
                "devices",
            ],
            "models" => &["breakdowns/models", "breakdowns/agents", "trends/tokens"],
            "skills" => &["skills"],
            "activity" => &["activity"],
            "quotas" => &["quotas"],
            _ => return Err(CoreError::Invalid),
        };
        let day = model::date(q.now, 1);
        let results = join_all(
            endpoints
                .iter()
                .map(|path| self.get(wid, owner, q.uri(path, kind == "overview"), &day)),
        )
        .await;
        let mut raw = json!({});
        for (i, (endpoint, result)) in endpoints.iter().zip(results).enumerate() {
            if result.is_err() && kind == "overview" && i >= 4 {
                continue;
            }
            raw[*endpoint] = result?;
        }
        if kind == "quotas" {
            let groups = quotas::groups(
                model::list(&raw["quotas"]["devices"]),
                owner,
                q.installation.filter(|s| *s != "all"),
                q.now,
            );
            return Ok(json!({"configured":true,"devices":groups}));
        }
        Ok(model::combine(q, kind, &raw, &owner.devices))
    }
}
impl Request<'_> {
    pub(super) async fn stats(&self, kind: &str, v: &Value) -> Result<Value> {
        let now = now_ms();
        let empty = Query::new(v, &[], now);
        let Some(client) = &self.svc.stats else {
            return Ok(empty.empty(kind, false, None));
        };
        let identity = self
            .svc
            .identity
            .owner(self.state.store()?, self.ctx, self.call)
            .await?;
        let Some(owner) = identity.filter(|o| !o.subject.trim().is_empty()) else {
            return Ok(empty.empty(kind, true, Some("当前工作区尚未关联 NexorAI 账号")));
        };
        let q = Query::new(v, &owner.devices, now);
        let result = client.query(self.ctx.wid(), &owner, &q, kind).await;
        Ok(result.unwrap_or_else(|e| {
            let message = match kind {
                "activity" => "活动明细暂时不可用",
                "models" => "模型统计暂时不可用",
                "skills" => "Skill 统计暂时不可用",
                "quotas" => "配额数据暂时不可用",
                _ => "统计服务暂时不可用",
            };
            let supported = e != CoreError::NotFound;
            let mut out = q.empty(
                kind,
                true,
                (kind != "activity" || supported).then_some(message),
            );
            if kind == "activity" {
                out["supported"] = json!(supported)
            }
            if kind == "overview" {
                out["devices"] =
                    Value::Array(model::devices(&owner.devices, &Value::Null, &Value::Null))
            }
            out
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::HeaderMap, routing::get};
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[tokio::test]
    async fn signed_loopback_cache_is_scoped_by_workspace_and_day() {
        let count = Arc::new(AtomicUsize::new(0));
        let observer = count.clone();
        let server = Router::new().route(
            "/td/api/internal/nex/skills",
            get(move |headers: HeaderMap| async move {
                assert_eq!(headers["x-nex-user-id"], "user");
                assert_eq!(headers["x-nex-signature"].len(), 64);
                let n = observer.fetch_add(1, Ordering::SeqCst);
                Json(json!({"items":[{"name":"item","useCount":n}]}))
            }),
        );
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!(
            "http://test.invalid:{}/td",
            socket.local_addr().unwrap().port()
        );
        let task = tokio::spawn(async move { axum::serve(socket, server).await.unwrap() });
        let client = Client::new(&base, Zeroizing::new("fixture".into()), "127.0.0.1").unwrap();
        let owner = Owner {
            subject: "user".into(),
            display: None,
            devices: vec![],
        };
        let q = Query::new(&Value::Null, &[], 1_735_660_799_999);
        let wid = Uuid::new_v4();
        for _ in 0..2 {
            client.query(wid, &owner, &q, "skills").await.unwrap();
        }
        assert_eq!(count.load(Ordering::SeqCst), 1);
        let next = Query::new(&Value::Null, &[], q.now + 1);
        client.query(wid, &owner, &next, "skills").await.unwrap();
        client
            .query(Uuid::new_v4(), &owner, &next, "skills")
            .await
            .unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 3);
        let args = json!({"deviceId":"missing"});
        let missing = Query::new(&args, &[], q.now);
        assert_eq!(
            client.query(wid, &owner, &missing, "quotas").await.unwrap(),
            json!({"configured":true,"devices":[]})
        );
        task.abort();
        let _ = task.await;
    }
}
