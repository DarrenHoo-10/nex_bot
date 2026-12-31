//! D15. The composition root supplies the verified workspace key and
//! transaction-local authorization, runtime protection and audit adapters.
mod image;
pub(crate) mod provider;
use crate::http::{ApiError, AppState, LegacyJson, Required, Route, Timeout, jobs, legacy};
use axum::{
    extract::State,
    response::Response,
    routing::{MethodFilter, on},
};
use core_domain::{
    CoreError, Result,
    access::{EffectKey, Principal, WorkspaceContext, WriteFence},
    domains::models::{
        network::{self, Network, Url},
        *,
    },
    legacy_crypto::WorkspaceCipher,
    ports::Effect,
};
use core_store::{
    ReadTx, Store, WriteTx,
    domains::models::{
        CatalogResult, DirectoryNames, DirectoryResult, ImageResult, Listing, RECOVERY_PAGE,
    },
    postgres::{
        Attempt, Outcome, PgRead, PgStore, PgWrite,
        registration::{OutboxResult, Registration},
    },
};
use core_wire::public::LegacyResponse;
pub use image::*;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

#[derive(Default)]
struct WorkspaceCache {
    usage: Mutex<Option<(Instant, Vec<Value>)>>,
    refresh: Mutex<Option<(Instant, &'static str)>>,
}

pub struct Models {
    // The composition root still supplies the cipher of the authorized workspace.
    pub cipher: Arc<WorkspaceCipher>,
    pub links: Arc<dyn Links<PgWrite, PgRead>>,
    catalog_url: Url,
    disabled: bool,
    caches: Mutex<HashMap<uuid::Uuid, Arc<WorkspaceCache>>>,
}
impl Models {
    pub fn new(
        cipher: Arc<WorkspaceCipher>,
        links: Arc<dyn Links<PgWrite, PgRead>>,
        disabled: bool,
    ) -> Self {
        Self {
            cipher,
            links,
            disabled: disabled
                || std::env::var("OMB_DISABLE_MODEL_CATALOG_FETCH").is_ok_and(|v| v == "1"),
            catalog_url: Url::parse("https://models.dev/api.json").expect("catalog constant"),
            caches: Mutex::new(HashMap::new()),
        }
    }
    async fn cache(&self, wid: uuid::Uuid) -> Arc<WorkspaceCache> {
        self.caches.lock().await.entry(wid).or_default().clone()
    }
    async fn authorize(
        &self,
        tx: &mut PgWrite,
        bot: Option<&str>,
        action: Action,
    ) -> Result<Account> {
        let ctx = tx.context();
        if ctx.session().is_none() || !matches!(ctx.principal(), Principal::User(_)) {
            return Err(CoreError::Forbidden);
        }
        let account = self.links.authorize(tx, bot).await?;
        action.check(account.owner)?;
        Ok(account)
    }
}
// Only methods that carry an authenticated mutation and its write fence.
const MUTATION: MethodFilter = MethodFilter::POST
    .or(MethodFilter::PUT)
    .or(MethodFilter::PATCH)
    .or(MethodFilter::DELETE);
pub const ROUTES: &[Route] = &[
    Route::new("/api/models/operations", Timeout::Normal, || {
        axum::routing::get(unknown).post(close_unknown)
    }),
    Route::new("/api/config", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| handle(s, c, f, i, Action::Config))
    }),
    Route::new("/api/connections/save", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| handle(s, c, f, i, Action::Save))
    }),
    Route::new("/api/connections/default", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| handle(s, c, f, i, Action::Default))
    }),
    Route::new("/api/connections/remove", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| handle(s, c, f, i, Action::Remove))
    }),
    Route::new("/api/connections/model", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| handle(s, c, f, i, Action::Options))
    }),
    Route::new("/api/models/list", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| query(s, c, f, i, Action::List))
    })
    .authenticate_only(),
    Route::new("/api/models/limits", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| query(s, c, f, i, Action::Limits))
    })
    .authenticate_only(),
    Route::new("/api/models/limits/refresh", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| query(s, c, f, i, Action::Refresh))
    })
    .authenticate_only(),
    Route::new("/api/models/visibility", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| {
            handle(s, c, f, i, Action::Visibility)
        })
    }),
    Route::new("/api/models/images", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| handle(s, c, f, i, Action::Images))
    }),
    Route::new("/api/image-models/save", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| query(s, c, f, i, Action::Retired))
    })
    .authenticate_only(),
    Route::new("/api/image-models/delete", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| query(s, c, f, i, Action::Retired))
    })
    .authenticate_only(),
];
async fn unknown(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
) -> std::result::Result<Response, ApiError> {
    if ctx.session().is_none() || !matches!(ctx.principal(), Principal::User(_)) {
        return Err(CoreError::Forbidden.into());
    }
    let models = state.service::<Models>()?;
    let mut tx = state.store()?.read(&ctx).await?;
    if !models.links.authorize_read(&mut tx, None).await?.owner {
        return Err(CoreError::Forbidden.into());
    }
    let pending = tx.unknown_models().await?;
    Ok(legacy(LegacyResponse {
        status: 200,
        body: json!({"unknown":pending}),
    }))
}

async fn close_unknown(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    input: LegacyJson<Value>,
) -> std::result::Result<Response, ApiError> {
    let models = state.service::<Models>()?;
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    models.authorize(&mut tx, None, Action::Operations).await?;
    if input.value["action"] != "close_unknown" {
        return Err(CoreError::Invalid.into());
    }
    let id = text(&input.value["id"], 2048)?;
    tx.close_unknown_model(text(&input.value["kind"], 16)?, id)
        .await?;
    tx.commit().await?;
    Ok(legacy(LegacyResponse {
        status: 200,
        body: json!({"status":"closed_unknown"}),
    }))
}

// A fresh catalog or an unsaved endpoint only needs a signed context.
// Defer claiming the writer until a saved connection must actually change.
async fn query(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<core_domain::ports::Call>,
    body: LegacyJson<Value>,
    action: Action,
) -> std::result::Result<Response, ApiError> {
    let models = state.service::<Models>()?;
    let req = Request {
        store: state.store()?,
        ctx: &ctx,
        authority: Authority::Deferred(&call, Default::default()),
        models: &models,
    };
    let result = req.run(action, &body.value).await?;
    Ok(legacy(LegacyResponse {
        status: 200,
        body: result,
    }))
}
enum Authority<'a> {
    Granted(&'a WriteFence),
    Deferred(
        &'a core_domain::ports::Call,
        tokio::sync::OnceCell<WriteFence>,
    ),
}
async fn handle(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    body: LegacyJson<Value>,
    action: Action,
) -> std::result::Result<Response, ApiError> {
    let service = state.service::<Models>()?;
    let store = state.store()?;
    let req = Request {
        store,
        ctx: &ctx,
        authority: Authority::Granted(&fence),
        models: &service,
    };
    let result = req.run(action, &body.value).await?;
    Ok(legacy(LegacyResponse {
        status: 200,
        body: result,
    }))
}
struct Request<'a> {
    store: &'a PgStore,
    ctx: &'a WorkspaceContext,
    authority: Authority<'a>,
    models: &'a Models,
}
impl Request<'_> {
    async fn recheck(&self) -> Result<()> {
        self.active(self.models.links.recheck(self.ctx)).await?
    }
    async fn recheck_image(&self, auth: &ImageAuth) -> Result<()> {
        self.active(self.models.links.recheck_image(self.ctx, auth))
            .await?
    }
    async fn before_publish(&self, attempt: &Attempt, withheld: &'static str) -> Result<()> {
        if let Err(error) = self.recheck().await {
            if !matches!(error, CoreError::StaleFence) {
                self.register(&OutboxResult::Sent(attempt, withheld))
                    .await?;
            }
            return Err(error);
        }
        Ok(())
    }
    async fn active<T>(&self, work: impl Future<Output = T>) -> Result<T> {
        let revoked = self.store.revoked();
        tokio::select! {
            biased;
            _=revoked.cancelled()=>Err(CoreError::StaleFence),
            value=work=>Ok(value)
        }
    }
    async fn fence(&self) -> Result<&WriteFence> {
        match &self.authority {
            Authority::Granted(fence) => Ok(*fence),
            Authority::Deferred(call, grant) => {
                grant
                    .get_or_try_init(|| self.ctx.claim(self.store, call))
                    .await
            }
        }
    }
    async fn write(&self) -> Result<PgWrite> {
        self.store.write(self.ctx, self.fence().await?).await
    }
    async fn register<R: Registration>(&self, result: &R) -> Result<R::Output> {
        self.store
            .register_result(self.ctx, self.fence().await?, result)
            .await
    }
    async fn authorized_read(&self, bot: Option<&str>, action: Action) -> Result<PgRead> {
        if self.ctx.session().is_none() || !matches!(self.ctx.principal(), Principal::User(_)) {
            return Err(CoreError::Forbidden);
        }
        let mut tx = self.store.read(self.ctx).await?;
        let account = self.models.links.authorize_read(&mut tx, bot).await?;
        action.check(account.owner)?;
        Ok(tx)
    }
    async fn preflight(&self, policy: &Network, endpoint: &Value) -> Result<()> {
        let address = network::endpoint(endpoint, policy, network::Purpose::Save)?;
        let url = Url::parse(&address).map_err(|_| CoreError::Invalid)?;
        self.active(provider::client(policy, &url, network::Purpose::Save))
            .await??;
        Ok(())
    }
    async fn run(&self, action: Action, v: &Value) -> Result<Value> {
        let m = self.models;
        let bot = v["botId"].as_str();
        match action {
            Action::Retired => {
                self.authorized_read(bot, action).await?;
                Err(error(410, "请刷新页面，从现有模型列表选择生图模型"))
            }
            Action::Limits | Action::Refresh => {
                let mut tx = self.authorized_read(bot, action).await?;
                let scope = limits::Scope::parse(v)?;
                let outcome = if action == Action::Refresh {
                    drop(tx);
                    let status = self.refresh(v["force"] == true).await?;
                    tx = self.authorized_read(bot, action).await?;
                    Some(status)
                } else {
                    None
                };
                tx.model_limits(&scope, outcome).await
            }
            Action::List => {
                // Unsaved addresses cannot update display names. Run such
                // requests entirely on read snapshots, with no outbox.
                if v.get("endpoint").is_some() {
                    if self.ctx.session().is_none()
                        || !matches!(self.ctx.principal(), Principal::User(_))
                    {
                        return Err(CoreError::Forbidden);
                    }
                    let mut read = self.store.read(self.ctx).await?;
                    let account = m.links.authorize_read(&mut read, bot).await?;
                    action.check(account.owner)?;
                    let book = read.selection_book(None).await?;
                    let listing = Listing::new(&book, &m.cipher, v, &account.network)?;
                    if !book.0.iter().any(|c| {
                        c.provider_id == listing.provider && c.endpoint == listing.endpoint
                    }) {
                        drop(read);
                        let items = self
                            .active(provider::list(&listing, &account.network))
                            .await??;
                        self.recheck().await?;
                        self.authorized_read(bot, action).await?;
                        return Ok(json!(items));
                    }
                }
                let mut tx = self.write().await?;
                let account = m.authorize(&mut tx, bot, action).await?;
                let listing = Listing::new(
                    &tx.selection_book(None).await?,
                    &m.cipher,
                    v,
                    &account.network,
                )?;
                let attempt = self
                    .begin(tx, "models.list", &self.ctx.request_id().to_string(), 40)
                    .await?;
                let res = self
                    .active(provider::list(&listing, &account.network))
                    .await?;
                if let Ok(items) = &res {
                    self.before_publish(&attempt, "listed-withheld").await?;
                    self.register(&DirectoryResult {
                        attempt: &attempt,
                        links: m.links.as_ref(),
                        bot,
                        provider: &listing.provider,
                        endpoint: &listing.endpoint,
                        names: DirectoryNames::prepare(items)?,
                    })
                    .await??;
                } else {
                    self.register(&OutboxResult::Failed(&attempt)).await?;
                }
                Ok(json!(res?))
            }
            _ => {
                let mut tx = self.write().await?;
                let account = m.authorize(&mut tx, bot, action).await?;
                if matches!(action, Action::Config | Action::Save)
                    && matches!(account.network, Network::Public { .. })
                {
                    drop(tx);
                    self.preflight(&account.network, &v["endpoint"]).await?;
                    self.recheck().await?;
                    tx = self.write().await?;
                    if m.authorize(&mut tx, bot, action).await? != account {
                        return Err(CoreError::Forbidden);
                    }
                }
                let value = tx
                    .model_command(m.links.as_ref(), &m.cipher, &account.network, action, v)
                    .await?;
                tx.commit().await?;
                Ok(value)
            }
        }
    }
    /// Synchronous operations own their outbox row. No secret or prompt is persisted.
    async fn begin(
        &self,
        mut tx: PgWrite,
        kind: &str,
        operation: &str,
        seconds: u64,
    ) -> Result<Attempt> {
        let key = EffectKey::new(kind, operation, "provider", 0)?;
        use core_store::events::EffectState;
        match tx.effect_state(&key).await? {
            None | Some(EffectState::Ready) => {}
            Some(EffectState::Unknown) => {
                if kind == "models.image"
                    && let Some(attempt) = tx.unknown_attempt(&key).await?
                    && tx.image_closed(attempt).await?
                {
                    return Err(error(409, "结果不明，已关闭，请重新发起"));
                }
                return Err(CoreError::UnknownEffect);
            }
            Some(_) => return Err(CoreError::Conflict),
        }
        let name = format!("{kind}:{operation}");
        tx.enqueue(Effect {
            wid: self.ctx.wid(),
            key: key.clone(),
            kind: name.clone(),
            payload_ref: operation.to_owned(),
            due_ms: 0,
        })
        .await?;
        let attempt = tx
            .claim_due(&name, 1)
            .await?
            .pop()
            .filter(|a| a.key == key)
            .ok_or(CoreError::Busy)?;
        // No durable gap in which a never-sent claim can strand a request.
        tx.sending_for(&attempt, Duration::from_secs(seconds))
            .await?;
        tx.notify_on_commit("models.recover");
        tx.commit().await?;
        if let Err(error) = self.store.validate(self.ctx, self.fence().await?).await {
            if error != CoreError::StaleFence {
                let mut undo = self.write().await?;
                undo.finish(&attempt, Outcome::RetryNotExecuted).await?;
                undo.commit().await?;
            }
            return Err(error);
        }
        Ok(attempt)
    }
    async fn refresh(&self, force: bool) -> Result<&'static str> {
        let m = self.models;
        if m.disabled {
            return Ok("disabled");
        }
        let start = Instant::now();
        let cache = m.cache(self.ctx.wid()).await;
        let mut recent = cache.refresh.lock().await;
        if let Some((at, status)) = *recent
            && at >= start
        {
            return Ok(status);
        }
        let old = self
            .authorized_read(None, Action::Refresh)
            .await?
            .model_catalog()
            .await?;
        if !force
            && old
                .as_ref()
                .is_some_and(|c| (0..86_400_000).contains(&now().saturating_sub(c.at)))
        {
            return Ok("fresh");
        }
        let mut tx = self.write().await?;
        m.authorize(&mut tx, None, Action::Refresh).await?;
        let attempt = self
            .begin(tx, "models.refresh", &self.ctx.request_id().to_string(), 20)
            .await?;
        let result = self
            .active(tokio::time::timeout(
                Duration::from_secs(10),
                provider::download(&m.catalog_url, old.as_ref()),
            ))
            .await?;
        let status = if let Ok(Ok((catalog, status))) = result {
            self.before_publish(&attempt, "catalog-withheld").await?;
            self.register(&CatalogResult {
                attempt: &attempt,
                links: m.links.as_ref(),
                catalog: &catalog,
                status,
            })
            .await?;
            status
        } else {
            self.register(&OutboxResult::Failed(&attempt)).await?;
            "failed"
        };
        *recent = Some((Instant::now(), status));
        Ok(status)
    }
}
/// No periodic catalog download in the legacy Core. Only recovery is timer-driven.
pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: "models.recover",
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::ExactDue,
    stop: jobs::Stop::Cancel,
    wake_topics: &[],
    run: |run| {
        Box::pin(async move {
            let store = run.state.store()?;
            let full = RECOVERY_PAGE as u64;
            let mut delay = store
                .read(&run.context)
                .await?
                .model_recovery_delay(&run.fence)
                .await?;
            if delay.is_some_and(|ms| ms <= 0) {
                // An interrupted in-process request also needs an exit if this
                // boot lives longer than the usage reservation's daily window.
                let mut usage = true;
                while !run.stop.is_cancelled() {
                    let mut tx = store.write(&run.context, &run.fence).await?;
                    usage = usage && tx.recover_model_usage().await? == full;
                    let more = tx.recover_model_effects().await? == full;
                    tx.commit().await?;
                    if !usage && !more {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                delay = store
                    .read(&run.context)
                    .await?
                    .model_recovery_delay(&run.fence)
                    .await?;
            }
            let wait = Duration::from_millis(delay.unwrap_or(300_000).clamp(250, 300_000) as u64);
            Ok(Some(tokio::time::Instant::now() + wait))
        })
    },
}];

impl Models {
    /// Called by D03 after session verification. Keep separate snapshots
    /// for each workspace. A full state read always refreshes the aggregate.
    pub async fn usage(
        &self,
        tx: &mut core_store::postgres::PgRead,
        scoped: bool,
    ) -> Result<Vec<Value>> {
        let workspace = self.cache(tx.context().wid()).await;
        let mut cache = workspace.usage.lock().await;
        if scoped
            && let Some((at, rows)) = cache.as_ref()
            && at.elapsed() < Duration::from_secs(10)
        {
            return Ok(rows.clone());
        }
        let rows = tx.model_totals().await?;
        *cache = Some((Instant::now(), rows.clone()));
        Ok(rows)
    }
}
#[cfg(test)]
mod tests;
