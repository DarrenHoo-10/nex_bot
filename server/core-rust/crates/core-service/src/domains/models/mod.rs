//! D15. The composition root supplies the verified workspace key and
//! transaction-local authorization, runtime protection and audit adapters.
mod image;
mod provider;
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
    domains::models::{Listing, RECOVERY_PAGE},
    postgres::{Attempt, Outcome, PgRead, PgStore, PgWrite},
};
use core_wire::public::LegacyResponse;
pub use image::*;
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

pub struct Models {
    pub cipher: Arc<WorkspaceCipher>,
    pub links: Arc<dyn Links<PgWrite, PgRead>>,
    catalog_url: Url,
    disabled: bool,
    usage: Mutex<Option<(uuid::Uuid, Instant, Vec<Value>)>>,
    refresh: Mutex<Option<(Instant, &'static str)>>,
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
            refresh: Mutex::new(None),
            usage: Mutex::new(None),
        }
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
// index.ts dispatches these commands for every non-read request.
const MUTATION: MethodFilter = MethodFilter::POST
    .or(MethodFilter::PUT)
    .or(MethodFilter::PATCH)
    .or(MethodFilter::DELETE)
    .or(MethodFilter::OPTIONS)
    .or(MethodFilter::TRACE)
    .or(MethodFilter::CONNECT);
pub const ROUTES: &[Route] = &[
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
        on(MUTATION, |s, c, f, i| handle(s, c, f, i, Action::List))
    }),
    Route::new("/api/models/limits", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| handle(s, c, f, i, Action::Limits))
    }),
    Route::new("/api/models/limits/refresh", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| handle(s, c, f, i, Action::Refresh))
    }),
    Route::new("/api/models/visibility", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| {
            handle(s, c, f, i, Action::Visibility)
        })
    }),
    Route::new("/api/models/images", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| handle(s, c, f, i, Action::Images))
    }),
    Route::new("/api/image-models/save", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| handle(s, c, f, i, Action::Retired))
    }),
    Route::new("/api/image-models/delete", Timeout::Normal, || {
        on(MUTATION, |s, c, f, i| handle(s, c, f, i, Action::Retired))
    }),
];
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
        fence: &fence,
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
    fence: &'a WriteFence,
    models: &'a Models,
}
impl Request<'_> {
    async fn active<T>(&self, work: impl Future<Output = T>) -> Result<T> {
        let revoked = self.store.revoked();
        tokio::select! {
            biased;
            _=revoked.cancelled()=>Err(CoreError::StaleFence),
            value=work=>Ok(value)
        }
    }
    async fn write(&self) -> Result<PgWrite> {
        self.store.write(self.ctx, self.fence).await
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
                let mut tx = self.write().await?;
                let account = m.authorize(&mut tx, bot, action).await?;
                let listing =
                    Listing::new(&tx.model_book(None).await?, &m.cipher, v, &account.network)?;
                let attempt = self
                    .begin(tx, "models.list", &self.ctx.request_id().to_string(), 40)
                    .await?;
                let res = self
                    .active(provider::list(&listing, &account.network))
                    .await?;
                let mut tx = self.write().await?;
                if res.is_ok() {
                    tx.lock_workflow().await?;
                }
                tx.finish(
                    &attempt,
                    if res.is_ok() {
                        Outcome::Sent("listed")
                    } else {
                        Outcome::Failed
                    },
                )
                .await?;
                if let Ok(items) = &res {
                    tx.save_model_names(&listing, items).await?;
                }
                tx.commit().await?;
                let items = res?;
                self.authorized_read(bot, action).await?;
                Ok(json!(items))
            }
            _ => {
                let mut tx = self.write().await?;
                tx.lock_workflow().await?;
                let account = m.authorize(&mut tx, bot, action).await?;
                if matches!(action, Action::Config | Action::Save)
                    && matches!(account.network, Network::Public { .. })
                {
                    drop(tx);
                    let address = network::endpoint(
                        &v["endpoint"],
                        &account.network,
                        network::Purpose::Save,
                    )?;
                    provider::client(
                        &account.network,
                        &Url::parse(&address).map_err(|_| CoreError::Invalid)?,
                    )
                    .await?;
                    tx = self.write().await?;
                    tx.lock_workflow().await?;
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
        if let Some(state) = tx.effect_state(&key).await? {
            return Err(
                if matches!(state, core_store::events::EffectState::Unknown) {
                    CoreError::UnknownEffect
                } else {
                    CoreError::Conflict
                },
            );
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
            .ok_or(CoreError::Conflict)?;
        tx.commit().await?;
        let mut tx = self.write().await?;
        tx.sending_for(&attempt, Duration::from_secs(seconds))
            .await?;
        tx.commit().await?;
        self.store.validate(self.ctx, self.fence).await?;
        Ok(attempt)
    }
    async fn refresh(&self, force: bool) -> Result<&'static str> {
        let m = self.models;
        if m.disabled {
            return Ok("disabled");
        }
        let start = Instant::now();
        let mut recent = m.refresh.lock().await;
        if let Some((at, status)) = *recent
            && at >= start
        {
            return Ok(status);
        }
        let mut tx = self.write().await?;
        m.authorize(&mut tx, None, Action::Refresh).await?;
        let old = tx.model_catalog().await?;
        if !force
            && old
                .as_ref()
                .is_some_and(|c| (0..86_400_000).contains(&now().saturating_sub(c.at)))
        {
            return Ok("fresh");
        }
        let attempt = self
            .begin(tx, "models.refresh", &self.ctx.request_id().to_string(), 20)
            .await?;
        let result = self
            .active(tokio::time::timeout(
                Duration::from_secs(10),
                provider::download(&m.catalog_url, old.as_ref()),
            ))
            .await?;
        let mut tx = self.write().await?;
        let status = if let Ok(Ok((catalog, status))) = result {
            tx.save_model_catalog(&catalog).await?;
            tx.finish(&attempt, Outcome::Sent(status)).await?;
            status
        } else {
            tx.finish(&attempt, Outcome::Failed).await?;
            "failed"
        };
        tx.commit().await?;
        *recent = Some((Instant::now(), status));
        Ok(status)
    }
}
/// No periodic catalog download in the legacy Core. Only recovery is timer-driven.
pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: "models.recover",
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Every(Duration::from_secs(60)),
    stop: jobs::Stop::Cancel,
    run: |run| {
        Box::pin(async move {
            let store = run.state.store()?;
            let full = RECOVERY_PAGE as u64;
            let mut usage = matches!(run.phase, jobs::Phase::Recover);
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
            Ok(None)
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
        let mut cache = self.usage.lock().await;
        let wid = tx.context().wid();
        if scoped
            && let Some((cached, at, rows)) = cache.as_ref()
            && *cached == wid
            && at.elapsed() < Duration::from_secs(10)
        {
            return Ok(rows.clone());
        }
        let rows = tx.model_totals().await?;
        *cache = Some((wid, Instant::now(), rows.clone()));
        Ok(rows)
    }
}
#[cfg(test)]
mod tests;
