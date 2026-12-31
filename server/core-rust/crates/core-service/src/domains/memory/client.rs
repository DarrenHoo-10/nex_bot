use super::*;
use core_domain::{
    domains::models::network::{forbidden, private_name},
    ports::Call,
};
use core_store::domains::memory::RetrievalUsage;
use reqwest::{Client, Url, redirect::Policy};
use std::{
    cell::RefCell,
    io::Write,
    sync::atomic::{AtomicU64, Ordering},
};
use tokio::{
    runtime::{Handle, Id},
    sync::{Semaphore, SemaphorePermit, mpsc},
    time::{Instant, error::Elapsed},
};
use zeroize::Zeroizing;

// Per-executor-thread senders avoid sharing a worker between Tokio runtimes.
// The process-wide bound includes batches currently flushing or retrying.
const USAGE_CAPACITY: usize = 512;
static USAGE_SLOTS: Semaphore = Semaphore::const_new(USAGE_CAPACITY);
static USAGE_WRITERS: Semaphore = Semaphore::const_new(2);
static USAGE_OVERFLOW: AtomicU64 = AtomicU64::new(0);
static USAGE_UNCONFIRMED: AtomicU64 = AtomicU64::new(0);
thread_local! {
    static USAGE_QUEUE: RefCell<Option<(Id, mpsc::Sender<PendingUsage>)>> = const { RefCell::new(None) };
}

fn usage_loss(counter: &AtomicU64, reason: &'static str) {
    let total = counter.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    if total.is_power_of_two() {
        let _ = writeln!(
            std::io::stderr(),
            "WARN: retrieval usage dropped reason={reason} total={total}"
        );
    }
}

fn reserve_usage(slots: &Semaphore) -> Option<SemaphorePermit<'_>> {
    slots
        .try_acquire()
        .inspect_err(|_| usage_loss(&USAGE_OVERFLOW, "queue_full"))
        .ok()
}

tokio::task_local! {
    static RETRIEVAL_TIMED_OUT: ();
}

// Scope only the synchronous destruction of the timed-out future. Even with
// nested timeouts, a normal caller abort never enters this scope.
async fn measured_timeout<F: Future>(
    timeout: tokio::time::Timeout<F>,
) -> std::result::Result<F::Output, Elapsed> {
    let mut timeout = Box::pin(timeout);
    let result = timeout.as_mut().await;
    if result.is_err() {
        RETRIEVAL_TIMED_OUT.sync_scope((), || drop(timeout));
    }
    result
}

fn parse_token_count(v: &Value) -> Option<i64> {
    v.as_i64()
        .filter(|&n| n >= 0)
        .or_else(|| v.as_u64().and_then(|n| i64::try_from(n).ok()))
}

fn estimate_tokens(texts: &[String]) -> i64 {
    let total = texts
        .iter()
        .fold(0usize, |acc, text| acc.saturating_add(tokens(text)));
    i64::try_from(total).unwrap_or(i64::MAX)
}

fn is_recall_source(purpose: &str, source: &str) -> bool {
    purpose == "rerank"
        || matches!(
            source,
            "recall"
                | "reflect"
                | "items/recall"
                | "memory_search"
                | "memory_find"
                | "task_recall"
                | "cli_first_recall"
                | "query"
                | "query_embed"
                | "find"
                | "nex_find"
                | "agent.find"
                | "library"
                | "library_search"
        )
}

struct Meter {
    store: PgStore,
    ctx: WorkspaceContext,
    owner: String,
    bot: String,
    source: &'static str,
}

impl Meter {
    fn same_writer(&self, other: &Self) -> bool {
        // A shared workspace ID alone cannot distinguish two store boots.
        self.owner == other.owner
            && self.ctx.wid() == other.ctx.wid()
            && self.ctx.cut_epoch() == other.ctx.cut_epoch()
            && self.ctx.principal() == other.ctx.principal()
            && self.ctx.session() == other.ctx.session()
            && self.ctx.capabilities() == other.ctx.capabilities()
            && self
                .store
                .watch_sync()
                .same_channel(&other.store.watch_sync())
    }
}

struct PendingUsage {
    meter: Arc<Meter>,
    id: Uuid,
    purpose: &'static str,
    model: String,
    provider_source: &'static str,
    status: &'static str,
    reserved_tokens: i64,
    input_tokens: i64,
    duration_ms: i64,
    started_at: i64,
    slot: Option<SemaphorePermit<'static>>,
}

impl PendingUsage {
    fn row(&self) -> RetrievalUsage<'_> {
        let recall = is_recall_source(self.purpose, self.meter.source);
        RetrievalUsage {
            id: self.id,
            request_id: self.meter.ctx.request_id(),
            bot: &self.meter.bot,
            purpose: self.purpose,
            model: &self.model,
            provider_source: self.provider_source,
            call_source: self.meter.source,
            status: self.status,
            degraded: recall && matches!(self.status, "failed" | "timeout"),
            recall,
            reserved_tokens: self.reserved_tokens,
            input_tokens: self.input_tokens,
            duration_ms: self.duration_ms,
            started_at: self.started_at,
        }
    }

    fn enqueue(self) {
        let Ok(handle) = Handle::try_current() else {
            return;
        };
        // Do not let malformed metadata poison a batch of valid attempts.
        if self.meter.store.revoked().is_cancelled() || self.row().validate().is_err() {
            return;
        }
        let _ = USAGE_QUEUE.try_with(|queue| {
            let mut queue = queue.borrow_mut();
            let id = handle.id();
            if queue
                .as_ref()
                .is_none_or(|(runtime, tx)| *runtime != id || tx.is_closed())
            {
                let (tx, rx) = mpsc::channel(USAGE_CAPACITY);
                handle.spawn(write_usage(rx));
                *queue = Some((id, tx));
            }
            if let Some((_, tx)) = &*queue {
                // The slot was reserved before enqueue, so this cannot overflow.
                let _ = tx.try_send(self);
            }
        });
    }
}

impl Drop for PendingUsage {
    fn drop(&mut self) {
        // Also account for worker shutdown and ambiguous commit failures.
        if self.slot.is_some() {
            usage_loss(&USAGE_UNCONFIRMED, "unconfirmed");
        }
    }
}

async fn write_usage(mut rx: mpsc::Receiver<PendingUsage>) {
    let mut batch = Vec::with_capacity(RetrievalUsage::MAX_BATCH);
    while let Some(first) = rx.recv().await {
        batch.push(first);
        if rx.len() < RetrievalUsage::MAX_BATCH - 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        while batch.len() < RetrievalUsage::MAX_BATCH {
            let Ok(next) = rx.try_recv() else { break };
            batch.push(next);
        }
        for group in batch
            .chunk_by_mut(|a, b| Arc::ptr_eq(&a.meter, &b.meter) || a.meter.same_writer(&b.meter))
        {
            let rows: Vec<_> = group.iter().map(PendingUsage::row).collect();
            if flush_usage(&group[0].meter, &rows).await.is_ok() {
                for pending in group {
                    pending.slot = None;
                }
            }
        }
        batch.clear();
    }
}

async fn flush_usage(meter: &Meter, rows: &[RetrievalUsage<'_>]) -> Result<()> {
    let cancel = meter.store.revoked();
    let mut backoff_ms = [50, 100].into_iter();
    loop {
        if cancel.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        let permit = USAGE_WRITERS
            .acquire()
            .await
            .map_err(|_| CoreError::ServiceStopping)?;
        let call = Call {
            deadline: Instant::now() + Duration::from_secs(3),
            cancel: cancel.clone(),
        };
        let result = tokio::time::timeout_at(call.deadline, async {
            let fence = meter.ctx.claim(&meter.store, &call).await?;
            let mut tx = meter.store.write(&meter.ctx, &fence).await?;
            tx.record_retrieval_usage_batch(&meter.owner, rows).await?;
            tx.commit().await?;
            Ok(())
        })
        .await
        .unwrap_or(Err(CoreError::Timeout));
        drop(permit);
        match result {
            Err(
                CoreError::Busy
                | CoreError::Timeout
                | CoreError::Internal
                | CoreError::UnknownEffect,
            ) => {
                let Some(ms) = backoff_ms.next() else {
                    return result;
                };
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
            _ => return result,
        }
    }
}

struct AttemptGuard {
    meter: Option<Arc<Meter>>,
    purpose: &'static str,
    model: String,
    provider_source: &'static str,
    reserved_tokens: i64,
    started_at: i64,
    started: Instant,
}
impl AttemptGuard {
    fn start(
        meter: &Arc<Meter>,
        purpose: &'static str,
        model: &str,
        provider_source: &'static str,
        reserved_tokens: i64,
    ) -> Self {
        Self {
            meter: Some(meter.clone()),
            purpose,
            model: model.to_owned(),
            provider_source,
            reserved_tokens,
            started_at: now(),
            started: Instant::now(),
        }
    }
    fn finish(mut self, status: &'static str, input_tokens: i64) {
        self.emit(status, input_tokens);
    }
    fn emit(&mut self, status: &'static str, input_tokens: i64) {
        let Some(meter) = self.meter.take() else {
            return;
        };
        let Some(slot) = reserve_usage(&USAGE_SLOTS) else {
            return;
        };
        PendingUsage {
            meter,
            id: Uuid::new_v4(),
            purpose: self.purpose,
            model: std::mem::take(&mut self.model),
            provider_source: self.provider_source,
            status,
            reserved_tokens: self.reserved_tokens,
            input_tokens: input_tokens.max(0),
            duration_ms: i64::try_from(self.started.elapsed().as_millis()).unwrap_or(i64::MAX),
            started_at: self.started_at,
            slot: Some(slot),
        }
        .enqueue();
    }
}
impl Drop for AttemptGuard {
    fn drop(&mut self) {
        if self.meter.is_some() {
            let status = RETRIEVAL_TIMED_OUT
                .try_with(|_| "timeout")
                .unwrap_or("cancelled");
            self.emit(status, 0);
        }
    }
}

struct Endpoint {
    base: Url,
    model: String,
    dimensions: Option<usize>,
    secret: Option<Zeroizing<String>>,
    tei: bool,
    private: bool,
    server_default: bool,
}
impl Endpoint {
    fn provider_source(&self) -> &'static str {
        if self.server_default {
            "default"
        } else {
            "custom"
        }
    }
    fn parse(v: &Value, secret: Option<String>, private: bool, kind: &str) -> Result<Self> {
        Self::parse_with_origin(v, secret, private, kind, false)
    }
    fn parse_with_origin(
        v: &Value,
        secret: Option<String>,
        private: bool,
        kind: &str,
        server_default: bool,
    ) -> Result<Self> {
        let base = Url::parse(required(v, "baseUrl", 2048)?).map_err(|_| error("服务地址无效"))?;
        let local = matches!(base.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        if !private && base.host_str().is_none_or(private_name) {
            return Err(error("不允许访问本机或私有网络地址"));
        }
        if !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
            || !(base.scheme() == "https"
                || private
                    && (local || server_default && secret.is_none())
                    && base.scheme() == "http")
        {
            return Err(error("服务地址须为公网 HTTPS 地址"));
        }
        let tei = kind == "rerank" && v["format"] == "tei";
        if kind == "rerank" && !tei && v["format"] != "cohere" {
            return Err(error("重排格式无效"));
        }
        let model = string(v, "model").to_owned();
        if (!tei && model.is_empty()) || model.len() > 200 {
            return Err(error("请填写模型名"));
        }
        let dimensions = match v["dimensions"].as_i64() {
            Some(1..=8192) => v["dimensions"].as_u64().map(|d| d as usize),
            Some(0) | None => None,
            _ => return Err(error("维度须为 1 至 8192")),
        };
        Ok(Self {
            base,
            model,
            dimensions,
            secret: secret.map(Zeroizing::new),
            tei,
            private,
            server_default,
        })
    }
    async fn post(&self, route: &str, v: Value) -> Result<Value> {
        // Last gate for both protocols (including D26 adapters and probes).
        validate_outbound(&v)?;
        let mut client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(30));
        if !self.private {
            let host = self
                .base
                .host_str()
                .ok_or(CoreError::Invalid)?
                .trim_matches(['[', ']']);
            let port = self
                .base
                .port_or_known_default()
                .ok_or(CoreError::Invalid)?;
            let addresses: Vec<_> = tokio::time::timeout(
                Duration::from_secs(10),
                tokio::net::lookup_host((host, port)),
            )
            .await
            .map_err(|_| CoreError::Timeout)?
            .map_err(|_| CoreError::Busy)?
            .collect();
            if addresses.is_empty() || addresses.iter().any(|a| forbidden(a.ip())) {
                return Err(error("不允许访问本机或私有网络地址"));
            }
            client = client.resolve_to_addrs(host, &addresses);
        }
        let url = format!("{}/{route}", self.base.as_str().trim_end_matches('/'));
        let mut req = client
            .build()
            .map_err(|_| CoreError::Internal)?
            .post(url)
            .header("Content-Type", "application/json")
            .body(v.to_string());
        if let Some(key) = &self.secret {
            req = req.bearer_auth(key.as_str());
        }
        let mut res = req.send().await.map_err(|err| {
            if err.is_timeout() {
                CoreError::Timeout
            } else {
                CoreError::Internal
            }
        })?;
        if !res.status().is_success() {
            return Err(error("检索服务请求失败"));
        }
        let mut body = Vec::new();
        while let Some(part) = res.chunk().await.map_err(|err| {
            if err.is_timeout() {
                CoreError::Timeout
            } else {
                CoreError::Internal
            }
        })? {
            if body.len() + part.len() > 32_000_000 {
                return Err(CoreError::TooLarge);
            }
            body.extend_from_slice(&part);
        }
        serde_json::from_slice(&body).map_err(|_| error("检索服务响应无效"))
    }
    fn embed_payload(&self, texts: &[String]) -> Result<Value> {
        if texts.is_empty() || texts.len() > 32 {
            return Err(CoreError::Invalid);
        }
        let mut body = json!({"input":texts,"encoding_format":"float","model":self.model});
        if let Some(d) = self.dimensions {
            body["dimensions"] = json!(d);
        }
        validate_outbound(&body)?;
        Ok(body)
    }
    async fn send_embed(&self, count: usize, body: Value) -> Result<(Vec<Vector>, Option<i64>)> {
        let v = self.post("embeddings", body).await?;
        let rows = v["data"]
            .as_array()
            .filter(|a| a.len() == count)
            .ok_or(CoreError::Invalid)?;
        let mut ordered = vec![None; count];
        let mut dims = self.dimensions;
        for (idx, item) in rows.iter().enumerate() {
            let i = item["index"].as_u64().map_or(idx, |x| x as usize);
            let slot = ordered
                .get_mut(i)
                .filter(|v| v.is_none())
                .ok_or(CoreError::Invalid)?;
            let raw: Vec<f32> = serde_json::from_value(item["embedding"].clone())
                .map_err(|_| CoreError::Invalid)?;
            if raw.len() > 8192 || *dims.get_or_insert(raw.len()) != raw.len() {
                return Err(error("向量服务返回的维度不一致"));
            }
            *slot = Some(Vector {
                model: self.model.clone(),
                values: unit(raw).ok_or(CoreError::Invalid)?,
            });
        }
        let used = parse_token_count(&v["usage"]["prompt_tokens"])
            .or_else(|| parse_token_count(&v["usage"]["total_tokens"]));
        Ok((ordered.into_iter().flatten().collect(), used))
    }
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vector>> {
        let body = self.embed_payload(texts)?;
        self.send_embed(texts.len(), body)
            .await
            .map(|(vectors, _)| vectors)
    }
    fn rerank_payload(&self, q: &str, texts: &[String]) -> Result<Value> {
        let body = if self.tei {
            json!({"query":q,"texts":texts})
        } else {
            json!({"model":self.model,"query":q,"documents":texts,"top_n":texts.len()})
        };
        validate_outbound(&body)?;
        Ok(body)
    }
    async fn send_rerank(&self, count: usize, body: Value) -> Result<(Vec<f64>, Option<i64>)> {
        let v = self.post("rerank", body).await?;
        let rows = v
            .as_array()
            .or_else(|| v["results"].as_array())
            .ok_or(CoreError::Invalid)?;
        let mut scores = vec![f64::NEG_INFINITY; count];
        for row in rows {
            let i = row["index"].as_u64().ok_or(CoreError::Invalid)? as usize;
            *scores.get_mut(i).ok_or(CoreError::Invalid)? = row
                [if self.tei { "score" } else { "relevance_score" }]
            .as_f64()
            .filter(|s| s.is_finite())
            .ok_or(CoreError::Invalid)?;
        }
        let used = parse_token_count(&v["tokens"]["input_tokens"])
            .or_else(|| parse_token_count(&v["meta"]["tokens"]["input_tokens"]))
            .or_else(|| parse_token_count(&v["usage"]["total_tokens"]))
            .or_else(|| parse_token_count(&v["usage"]["prompt_tokens"]));
        Ok((scores, used))
    }
    async fn rerank(&self, q: &str, texts: &[String]) -> Result<Vec<f64>> {
        let body = self.rerank_payload(q, texts)?;
        self.send_rerank(texts.len(), body)
            .await
            .map(|(scores, _)| scores)
    }
}

#[derive(Default)]
pub struct Providers {
    embedding: Option<Endpoint>,
    rerank: Option<Endpoint>,
    view: Value,
    owner: String,
    meter: Option<Arc<Meter>>,
}
impl Providers {
    /// Use at retrieval timeout boundaries, including outer search budgets.
    pub fn timeout<F: Future>(
        duration: Duration,
        future: F,
    ) -> impl Future<Output = std::result::Result<F::Output, Elapsed>> {
        measured_timeout(tokio::time::timeout(duration, future))
    }

    pub fn timeout_at<F: Future>(
        deadline: Instant,
        future: F,
    ) -> impl Future<Output = std::result::Result<F::Output, Elapsed>> {
        measured_timeout(tokio::time::timeout_at(deadline, future))
    }

    /// Process totals (queue overflow, unconfirmed writes), for operator metrics.
    pub fn retrieval_usage_losses() -> (u64, u64) {
        (
            USAGE_OVERFLOW.load(Ordering::Relaxed),
            USAGE_UNCONFIRMED.load(Ordering::Relaxed),
        )
    }

    pub fn measured(
        mut self,
        store: &PgStore,
        ctx: &WorkspaceContext,
        bot: &str,
        source: &'static str,
    ) -> Self {
        let owner = if self.owner.is_empty() {
            OWNER.to_owned()
        } else {
            self.owner.clone()
        };
        let bot = {
            let trimmed = bot.trim();
            if trimmed.is_empty() {
                "workspace".to_owned()
            } else {
                trimmed.to_owned()
            }
        };
        let source = {
            let trimmed = source.trim();
            if trimmed.is_empty() {
                "unknown"
            } else {
                trimmed
            }
        };
        self.meter = Some(Arc::new(Meter {
            store: store.clone(),
            ctx: ctx.clone(),
            owner,
            bot,
            source,
        }));
        self
    }
    pub fn view(&self) -> &Value {
        &self.view
    }
    pub fn model(&self) -> Option<(&str, usize)> {
        self.embedding
            .as_ref()
            .map(|e| (e.model.as_str(), e.dimensions.unwrap_or_default()))
    }
    pub fn ranked(&self) -> bool {
        self.rerank.is_some()
    }
    pub fn rerank_model(&self) -> Option<&str> {
        self.rerank.as_ref().map(|e| e.model.as_str())
    }
    pub async fn load(tx: &mut PgRead, owner: &str, config: &Config) -> Result<Self> {
        Self::configured(tx, owner, &config.cipher, config.allow_local).await
    }
    pub(crate) async fn configured(
        tx: &mut PgRead,
        owner: &str,
        cipher: &WorkspaceCipher,
        allow_local: bool,
    ) -> Result<Self> {
        Self::configured_with_env(tx, owner, cipher, allow_local, |name| {
            std::env::var(name).ok()
        })
        .await
    }
    async fn configured_with_env<F>(
        tx: &mut PgRead,
        owner: &str,
        cipher: &WorkspaceCipher,
        allow_local: bool,
        get_env: F,
    ) -> Result<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let mut out = Self {
            view: json!({}),
            owner: owner.to_owned(),
            ..Default::default()
        };
        for (kind, prefix) in [("embedding", "NEX_EMBEDDINGS"), ("rerank", "NEX_RERANK")] {
            let env = |s: &str| {
                get_env(&format!("{prefix}_{s}"))
                    .map(|v| v.trim().to_owned())
                    .filter(|v| !v.is_empty())
            };
            let default = json!({"baseUrl":env("BASE_URL"),"model":env("MODEL"),"format":env("FORMAT").unwrap_or("cohere".into()),"dimensions":env("DIMENSIONS").and_then(|d|d.parse::<u32>().ok()).filter(|d|(1..=8192).contains(d))});
            let fallback =
                Endpoint::parse_with_origin(&default, env("API_KEY"), true, kind, true).ok();
            let mut view = json!({"source":"disabled","version":0,"custom":null,"default":null});
            if let Some(e) = &fallback {
                view["default"] = json!({"model":e.model});
                if kind == "rerank" {
                    view["default"]["format"] = default["format"].clone();
                }
            }
            let endpoint =
                if let Some((mut v, key)) = tx.memory_config(owner, kind, Some(cipher)).await? {
                    view["version"] = v["version"].take();
                    let endpoint = if v["enabled"] == true {
                        view["source"] = json!("custom");
                        Some(Endpoint::parse(&v, key, allow_local, kind)?)
                    } else {
                        None
                    };
                    if let Some(o) = v.as_object_mut() {
                        o.remove("version");
                        o.remove(if kind == "rerank" {
                            "dimensions"
                        } else {
                            "format"
                        });
                    }
                    view["custom"] = v;
                    endpoint
                } else {
                    if fallback.is_some() {
                        view["source"] = json!("default");
                    }
                    fallback
                };
            if let Some(e) = &endpoint {
                view["model"] = json!(e.model);
                if kind == "rerank" {
                    view["format"] = json!(if e.tei { "tei" } else { "cohere" });
                }
            }
            out.view[kind] = view;
            if kind == "embedding" {
                out.embedding = endpoint;
            } else {
                out.rerank = endpoint;
            }
        }
        Ok(out)
    }
    pub async fn save(
        state: &AppState,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        config: &Config,
        v: &Value,
    ) -> Result<Value> {
        let kind = string(v, "kind");
        if !matches!(kind, "embedding" | "rerank") {
            return Err(error("检索设置类型无效"));
        }
        let store = state.store()?;
        let previous = store
            .read(ctx)
            .await?
            .memory_config(OWNER, kind, Some(&config.cipher))
            .await?;
        let mut key = (!string(v, "apiKey").is_empty()).then(|| string(v, "apiKey").to_owned());
        if let Some((old, secret)) = previous {
            let origin = |s: &str| Url::parse(s).ok().map(|u| u.origin());
            if key.is_none()
                && v["clearKey"] != true
                && origin(string(&old, "baseUrl")) == origin(string(v, "baseUrl"))
            {
                key = secret;
            }
        }
        if v["reset"] != true {
            if !v["enabled"].is_boolean() {
                return Err(error("启用开关无效"));
            }
            if v["enabled"] == true || !string(v, "baseUrl").is_empty() {
                let e = Endpoint::parse(v, key.clone(), config.allow_local, kind)?;
                if v["enabled"] == true {
                    tokio::time::timeout(Duration::from_secs(15), async {
                        if kind == "embedding" {
                            e.embed(&["记忆检索连接测试".into()]).await?;
                        } else {
                            e.rerank(
                                "连接测试",
                                &["用于测试的文档一".into(), "用于测试的文档二".into()],
                            )
                            .await?;
                        }
                        Ok::<_, CoreError>(())
                    })
                    .await
                    .map_err(|_| CoreError::Timeout)??;
                }
            }
        }
        let mut tx = store.write(ctx, fence).await?;
        tx.save_memory_config(OWNER, v, Some(&config.cipher), key.as_deref())
            .await?;
        tx.commit().await?;
        Ok(Self::load(&mut store.read(ctx).await?, OWNER, config)
            .await?
            .view)
    }
}
impl Retrieval for Providers {
    fn embed<'a>(&'a self, texts: &'a [String]) -> Reply<'a, Option<Vec<Vector>>> {
        Box::pin(async move {
            let Some(e) = &self.embedding else {
                return Ok(None);
            };
            let body = e.embed_payload(texts)?;
            let estimate = estimate_tokens(texts);
            let guard = self.meter.as_ref().map(|meter| {
                AttemptGuard::start(meter, "embed", &e.model, e.provider_source(), estimate)
            });
            let result = e.send_embed(texts.len(), body).await;
            if let Some(guard) = guard {
                match &result {
                    Ok((_, used)) => guard.finish("succeeded", used.unwrap_or(estimate)),
                    Err(CoreError::Timeout) => guard.finish("timeout", 0),
                    Err(_) => guard.finish("failed", 0),
                }
            }
            result.map(|(vectors, _)| Some(vectors))
        })
    }
    fn rerank<'a>(&'a self, q: &'a str, texts: &'a [String]) -> Reply<'a, Option<Vec<f64>>> {
        Box::pin(async move {
            let Some(e) = &self.rerank else {
                return Ok(None);
            };
            let body = e.rerank_payload(q, texts)?;
            let estimate = i64::try_from(tokens(q))
                .unwrap_or(i64::MAX)
                .saturating_add(estimate_tokens(texts));
            let guard = self.meter.as_ref().map(|meter| {
                AttemptGuard::start(meter, "rerank", &e.model, e.provider_source(), estimate)
            });
            let result = e.send_rerank(texts.len(), body).await;
            if let Some(guard) = guard {
                match &result {
                    Ok((_, used)) => guard.finish("succeeded", used.unwrap_or(estimate)),
                    Err(CoreError::Timeout) => guard.finish("timeout", 0),
                    Err(_) => guard.finish("failed", 0),
                }
            }
            result.map(|(scores, _)| Some(scores))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_usage_queue_counts_loss_and_reuses_capacity() {
        let slots = Semaphore::new(1);
        let pending = reserve_usage(&slots).unwrap();
        let before = Providers::retrieval_usage_losses().0;
        assert!(reserve_usage(&slots).is_none());
        assert!(Providers::retrieval_usage_losses().0 > before);
        drop(pending);
        assert!(reserve_usage(&slots).is_some());
    }

    #[tokio::test]
    async fn local_retrieval_protocols() {
        use axum::{Json, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router=Router::new()
       .route("/embeddings",post(|Json(v):Json<Value>|async move{
         assert_eq!(v["encoding_format"],"float");
         Json(json!({"data":[{"index":1,"embedding":[0,2]},{"index":0,"embedding":[3,4]}]}))
       }))
       .route("/rerank",post(|Json(v):Json<Value>|async move{
         Json(if v.get("texts").is_some(){json!([{"index":1,"score":0.6}])}else{json!({"results":[{"index":0,"relevance_score":0.7}]})})
       }));
        let run = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut cfg = json!({"model":"fixture","baseUrl":url,"dimensions":2,"format":"cohere"});
        assert!(Endpoint::parse(&cfg, None, false, "embedding").is_err());
        let e = Endpoint::parse(&cfg, None, true, "embedding").unwrap();
        let texts = ["a".to_owned(), "b".to_owned()];
        let got = e.embed(&texts).await.unwrap();
        assert_eq!(got[0].values, [0.6, 0.8]);
        assert_eq!(got[1].values, [0.0, 1.0]);
        let e = Endpoint::parse(&cfg, None, true, "rerank").unwrap();
        assert_eq!(
            e.rerank("q", &texts).await.unwrap(),
            [0.7, f64::NEG_INFINITY]
        );
        cfg["format"] = json!("tei");
        let e = Endpoint::parse(&cfg, None, true, "rerank").unwrap();
        assert_eq!(
            e.rerank("q", &texts).await.unwrap(),
            [f64::NEG_INFINITY, 0.6]
        );
        run.abort();
    }

    #[test]
    fn recall_source_and_token_parsing() {
        assert_eq!(parse_token_count(&json!(0)), Some(0));
        assert_eq!(parse_token_count(&json!(42)), Some(42));
        assert_eq!(parse_token_count(&json!(-1)), None);
        assert_eq!(parse_token_count(&json!("42")), None);
        assert_eq!(parse_token_count(&Value::Null), None);

        for src in [
            "recall",
            "reflect",
            "items/recall",
            "memory_search",
            "memory_find",
            "task_recall",
            "cli_first_recall",
            "query",
            "query_embed",
            "find",
            "nex_find",
            "agent.find",
            "library",
            "library_search",
        ] {
            assert!(is_recall_source("embed", src), "expected recall for {src}");
            assert!(is_recall_source("rerank", src), "expected recall for {src}");
        }
        for src in [
            "embed",
            "items/embed",
            "manual_embed",
            "device_embed",
            "device_write_embed",
            "embed_one",
            "sync_embed",
            "backfill",
            "background",
            "memory.due",
            "library_index",
            "library_ingest",
            "",
        ] {
            assert!(
                !is_recall_source("embed", src),
                "expected non-recall for embed/{src}"
            );
            assert!(
                is_recall_source("rerank", src),
                "rerank must always count as recall ({src})"
            );
        }
    }

    #[tokio::test]
    async fn default_and_custom_providers_record_provider_source() {
        use axum::{Json, Router};
        use core_store::postgres::fixture::{call, isolated};
        use core_store::test_support::workspace;
        use std::collections::HashMap;

        isolated(|db| async move {
            let store = db.store().await;
            let ctx = workspace(db.wid, 1).0;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            db.seed(
                &store,
                &ctx,
                &fence,
                "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                 INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');",
            )
            .await;

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let app = Router::new()
                .route(
                    "/embeddings",
                    post(|| async {
                        Json(json!({
                            "data": [{"index": 0, "embedding": [3.0, 4.0]}],
                            "usage": {"prompt_tokens": 11}
                        }))
                    }),
                )
                .route(
                    "/rerank",
                    post(|Json(v): Json<Value>| async move {
                        if v.get("texts").is_some() {
                            Json(json!([{"index": 0, "score": 0.9}]))
                        } else {
                            Json(json!({
                                "results": [{"index": 0, "relevance_score": 0.85}],
                                "meta": {"tokens": {"input_tokens": 19}}
                            }))
                        }
                    }),
                );
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

            let cipher = WorkspaceCipher::from_workspace_key(&[9; 32]).unwrap();
            let env_map = HashMap::from([
                ("NEX_EMBEDDINGS_BASE_URL", url.clone()),
                ("NEX_EMBEDDINGS_MODEL", "default-embed".to_owned()),
                ("NEX_EMBEDDINGS_DIMENSIONS", "2".to_owned()),
                ("NEX_RERANK_BASE_URL", url.clone()),
                ("NEX_RERANK_FORMAT", "tei".to_owned()),
            ]);

            // 1. No DB override -> server default providers ("default"), TEI empty model -> "(default)".
            let mut tx = store.read(&ctx).await.unwrap();
            let defaults = Providers::configured_with_env(&mut tx, "fixture", &cipher, true, |k| {
                env_map.get(k).cloned()
            })
            .await
            .unwrap()
            .measured(&store, &ctx, "", "find");
            drop(tx);
            assert!(defaults.embed(&["hello".into()]).await.unwrap().is_some());
            assert!(
                defaults
                    .rerank("hello", &["world".into()])
                    .await
                    .unwrap()
                    .is_some()
            );

            // 2. DB override -> custom providers ("custom").
            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.memory_retrieval_settings
                       (wid, kind, enabled, format, base_url, model, dimensions, version, updated_at)
                     VALUES
                       (app.current_wid(), 'embedding', 1, NULL, '{url}', 'custom-embed', 2, 1, 1),
                       (app.current_wid(), 'rerank', 1, 'cohere', '{url}', 'custom-rerank', NULL, 1, 1)"
                ),
            )
            .await;
            let mut tx = store.read(&ctx).await.unwrap();
            let custom = Providers::configured_with_env(&mut tx, "fixture", &cipher, true, |k| {
                env_map.get(k).cloned()
            })
            .await
            .unwrap()
            .measured(&store, &ctx, "", "recall");
            drop(tx);
            assert!(custom.embed(&["hello".into()]).await.unwrap().is_some());
            assert!(
                custom
                    .rerank("hello", &["world".into()])
                    .await
                    .unwrap()
                    .is_some()
            );

            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let count: i64 = sqlx::query_scalar(
                    "SELECT count(*)::bigint FROM app.assistant_usage WHERE wid = $1",
                )
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
                if count >= 4 {
                    break;
                }
                assert!(Instant::now() < deadline, "expected 4 usage rows, saw {count}");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let rows: Vec<(String, String, String, String, String, i64, bool)> = sqlx::query_as(
                "SELECT purpose, provider_source, call_source, model, status, input_tokens, degraded
                 FROM app.assistant_usage
                 WHERE wid = $1
                 ORDER BY purpose, provider_source, call_source",
            )
            .bind(db.wid)
            .fetch_all(&db.admin)
            .await
            .unwrap();
            assert_eq!(
                rows,
                vec![
                    (
                        "embed".into(),
                        "custom".into(),
                        "recall".into(),
                        "custom-embed".into(),
                        "succeeded".into(),
                        11,
                        false
                    ),
                    (
                        "embed".into(),
                        "default".into(),
                        "find".into(),
                        "default-embed".into(),
                        "succeeded".into(),
                        11,
                        false
                    ),
                    (
                        "rerank".into(),
                        "custom".into(),
                        "recall".into(),
                        "custom-rerank".into(),
                        "succeeded".into(),
                        19,
                        false
                    ),
                    (
                        "rerank".into(),
                        "default".into(),
                        "find".into(),
                        "(default)".into(),
                        "succeeded".into(),
                        // TEI response carries no usage block -> falls back to token estimate (> 0).
                        i64::try_from(tokens("hello")).unwrap() + estimate_tokens(&["world".into()]),
                        false
                    ),
                ]
            );
            server.abort();
        })
        .await;
    }
}

#[cfg(test)]
#[tokio::test]
async fn network_timeout_and_revocation_in_flight() {
    use axum::{Json, Router};
    use core_store::postgres::fixture::{call, isolated};
    use core_store::test_support::workspace;
    use tokio::sync::Notify;
    isolated(|db|async move{
   let store=db.store().await;
   let ctx=workspace(db.wid,1).0;let fence=ctx.claim(&store,&call()).await.unwrap();
   db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
     INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at,access_level)
     VALUES(app.current_wid(),'live','personal','fixture','workspace','周报','k',repeat('a',64),'{}','active',1,1,'L2');
     INSERT INTO app.memory_content VALUES(app.current_wid(),'live','body')").await;
   let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
   let url=format!("http://{}",listener.local_addr().unwrap());
   let sent=Arc::new(Notify::new());let resume=Arc::new(Notify::new());
   let (first,second)=(sent.clone(),resume.clone());
   let app=Router::new().route("/embeddings",post(||async{
       tokio::time::sleep(Duration::from_secs(10)).await;Json(json!({}))
   })).route("/rerank",post(move ||async move{
       first.notify_one();second.notified().await;
       Json(json!({"results":[{"index":0,"relevance_score":0.99}]}))
   }));
   let server=tokio::spawn(async move{axum::serve(listener,app).await.unwrap()});
   let v=json!({"baseUrl":url,"model":"fixture","format":"cohere"});
   let mut providers=Providers{embedding:Some(Endpoint::parse(&v,None,true,"embedding").unwrap()),..Default::default()};
   let reader=Reader{owner:"fixture",bot:"",public:true,search_allowed:true};
   let search=Search{store:&store,ctx:&ctx,reader:reader.clone(),providers:&providers};
   let f=Filter::default();
   let hits=search.retrieve("周报",&[Pool::Document],&f,10).await.unwrap();
   assert_eq!(hits.degraded,["embedding"]);assert_eq!(hits.hits.len(),1);
   providers.embedding=None;providers.rerank=Some(Endpoint::parse(&v,None,true,"rerank").unwrap());
   let search=Search{store:&store,ctx:&ctx,reader,providers:&providers};
   let revoke=async{
     tokio::time::timeout(Duration::from_secs(5),sent.notified()).await.unwrap();
     db.seed(&store,&ctx,&fence,"UPDATE app.memory_documents SET access_level='L3' WHERE id='live'").await;
     resume.notify_one();
   };
   let (result,())=tokio::join!(search.retrieve("周报",&[Pool::Document],&f,10),revoke);
   let result=result.unwrap();
   assert!(result.reranked);assert!(result.hits.is_empty());
   server.abort();
 }).await;
}

impl core_domain::domains::library::Retrieval for Providers {
    fn lexical(&self, q: &str, fields: &[(&str, &str)], weight: u8) -> Vec<usize> {
        Retrieval::lexical(self, q, fields, weight)
    }
    fn similarity(&self, q: &core_domain::domains::library::Vector, bytes: &[u8]) -> Option<f64> {
        if self
            .model()
            .is_none_or(|(name, dims)| name != q.model || (dims > 0 && dims != q.values.len()))
        {
            return None;
        }
        similarity(&q.values, bytes)
    }
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> Reply<'a, Option<Vec<core_domain::domains::library::Vector>>> {
        Box::pin(async move {
            if self.embedding.is_none() {
                return Ok(None);
            }
            let mut result = Vec::new();
            for batch in texts.chunks(8) {
                let Some(vectors) = Retrieval::embed(self, batch).await? else {
                    return Ok(None);
                };
                result.extend(
                    vectors
                        .into_iter()
                        .map(|v| core_domain::domains::library::Vector {
                            model: v.model,
                            values: v.values,
                        }),
                );
            }
            Ok(Some(result))
        })
    }
    fn rerank<'a>(&'a self, query: &'a str, texts: &'a [String]) -> Reply<'a, Option<Vec<f64>>> {
        Retrieval::rerank(self, query, texts)
    }
}

#[cfg(test)]
#[tokio::test]
async fn outbound_gate_blocks_secrets_before_connecting() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let v = json!({"baseUrl":format!("http://{}",listener.local_addr().unwrap()),"model":"fixture","format":"cohere"});
    let e = Endpoint::parse(&v, None, true, "embedding").unwrap();
    let secret = "api_key=synthetic-for-test";
    let texts = vec!["clean".to_owned(), secret.to_owned()];
    assert!(e.embed(&texts).await.is_err());
    for tei in [false, true] {
        let mut e = Endpoint::parse(&v, None, true, "rerank").unwrap();
        e.tei = tei;
        assert!(e.rerank(secret, &["clean".into()]).await.is_err());
        assert!(e.rerank("clean", &texts).await.is_err());
        assert!(
            e.post("probe", json!({"deeper":[{"unknown":secret}]}))
                .await
                .is_err()
        );
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(60), listener.accept())
            .await
            .is_err()
    );
}
