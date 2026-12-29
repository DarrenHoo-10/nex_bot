//! D21 workspace handlers. G authenticates the principal and selects one workspace.
use crate::http::{
    ApiError, AppState, LegacyJson, LegacyQuery, Required, Route, Timeout, jobs, legacy,
};
use axum::{
    extract::State,
    http::Uri,
    response::Response,
    routing::{get, post},
};
use core_domain::{
    CoreError, Result,
    access::{Principal, WorkspaceContext, WriteFence},
    domains::finance::*,
    legacy_crypto::WorkspaceCipher,
    legacy_digest::{canonical, hash},
};
use core_store::{
    Store, WriteTx,
    domains::{
        conversations::Services,
        finance::{Accepted, ChannelOutcome, History, RenewedLease, ReportBatch, TransferResult},
    },
    postgres::{PgRead, PgStore, PgWrite},
};
use core_wire::public::LegacyResponse;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, RwLock},
    time::{Instant, timeout},
};
mod compact;
mod delegation;
pub use delegation::VerifiedDelegation;
mod flights;
pub use flights::Flights;
mod recovery;
mod sync;
pub use sync::Renewal;

pub struct Finance {
    pub stock: Stock,
    pub key: WorkspaceCipher,
    pub identity: Arc<dyn Identity>,
    pub assistant: Arc<dyn Assistant<PgRead, PgWrite>>,
    pub chat: Arc<Services>,
    pub reports: Arc<dyn Reports<PgWrite>>,
    pub managed: Arc<dyn Managed>,
    // One managed app per workspace. Serialize foreground and background
    // receiver changes without holding database locks across external calls.
    pub channel: Mutex<()>,
    pub renewal: Mutex<Renewal>,
    pub history: Flights<bool>,
    pub verification: Flights<()>,
    pub report_status: RwLock<Value>,
}
pub const ROUTES: &[Route] = &[
    Route::new("/api/agents/finance", Timeout::Normal, || get(discover)),
    Route::new("/api/finance/models", Timeout::Normal, || get(discover)),
    Route::new("/api/finance/aliases", Timeout::Long, || get(read)),
    Route::new("/api/finance/alias/context", Timeout::Long, || get(read)),
    Route::new("/api/finance/alias", Timeout::Long, || {
        get(read).post(change)
    }),
    Route::new("/api/finance/alias/compact", Timeout::Long, || post(change)),
    Route::new("/api/finance/alias/delete", Timeout::Long, || post(change)),
    Route::new("/api/finance/channel", Timeout::Normal, || {
        get(channel).post(transfer)
    }),
    Route::new("/internal/finance/accept", Timeout::Long, || post(accept)),
    Route::new("/internal/finance/verify", Timeout::Normal, || post(verify)),
];
pub const JOBS: &[jobs::Job] = &[
    jobs::Job {
        name: "finance.reports",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Every(Duration::from_secs(30)),
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &[],
        run: |r| Box::pin(sync::reports(r)),
    },
    jobs::Job {
        name: "finance.history",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &[],
        run: |r| Box::pin(sync::history(r)),
    },
];
type ResponseResult = std::result::Result<Response, ApiError>;
fn reply(status: u16, body: Value) -> Response {
    legacy(LegacyResponse { status, body })
}
fn user(ctx: &WorkspaceContext) -> Result<&str> {
    if !matches!(ctx.principal(),Principal::User(id) if id=="local-owner") {
        return Err(CoreError::Forbidden);
    }
    Ok(&ctx.session().ok_or(CoreError::Unauthorized)?.id)
}
fn signed(ctx: &WorkspaceContext) -> Result<&str> {
    let Principal::Callback(key) = ctx.principal() else {
        return Err(CoreError::Forbidden);
    };
    key.strip_prefix("finance:")
        .filter(|v| !v.is_empty())
        .ok_or(CoreError::Forbidden)
}
struct Work<'a> {
    ctx: &'a WorkspaceContext,
    fence: &'a WriteFence,
    db: &'a PgStore,
    api: Arc<Finance>,
}
impl<'a> Work<'a> {
    fn new(state: &'a AppState, ctx: &'a WorkspaceContext, fence: &'a WriteFence) -> Result<Self> {
        Ok(Self {
            ctx,
            fence,
            db: state.store()?,
            api: state.service()?,
        })
    }
    async fn write(&self) -> Result<PgWrite> {
        self.db.write(self.ctx, self.fence).await
    }
    fn history<'b>(&'b self, bot: &'b str, key: &'b str) -> History<'b> {
        History {
            bot,
            key,
            assistant: self.api.assistant.as_ref(),
            chat: self.api.chat.as_ref(),
        }
    }
    async fn recheck(&self, row: &Value, session: Option<&str>) -> Result<()> {
        self.api
            .identity
            .active(
                self.ctx.wid(),
                session,
                s(&row["issuer"]),
                s(&row["subject"]),
            )
            .await?;
        let mut read = self.db.read(self.ctx).await?;
        if let Some(id) = session
            && read.is_finance_session(id).await?
            && read.finance_session(id).await?["grant_id"] != row["grant_id"]
        {
            return Err(error(401, "历史委托已撤销"));
        }
        if read
            .finance_binding(&self.api.stock.instance)
            .await?
            .as_ref()
            != Some(row)
        {
            return Err(error(409, "金融授权已变化，请刷新"));
        }
        Ok(())
    }
}
impl Finance {
    async fn connected(&self, db: &PgStore, ctx: &WorkspaceContext) -> Result<Option<String>> {
        let mut tx = db.read(ctx).await?;
        let Some(row) = tx.finance_binding(&self.stock.instance).await? else {
            return Ok(None);
        };
        let bot = tx.finance_bot().await?;
        drop(tx);
        self.identity
            .active(
                ctx.wid(),
                ctx.session().map(|v| v.id.as_str()),
                s(&row["issuer"]),
                s(&row["subject"]),
            )
            .await?;
        Ok(bot)
    }
    /// Confirms the workspace's Stock-bound owner authorization (matching legacy
    /// `stock-finance.ts:201-213`):
    /// - Returns `Ok(false)` only when there is definitively no active binding or
    ///   G / Stock explicitly reports the identity/delegation as revoked.
    /// - Renews an expiring or expired lease via the existing `Work::live` flow
    ///   before verification; renewal failure, network outage, or concurrent
    ///   binding rotation surfaces as a transient error (never `Unauthorized`) so
    ///   already-paid work is never falsely discarded.
    /// - Normal background renewal that updates `lease`/`expires_at` while keeping
    ///   the same binding identity (`grant_id`, `issuer`, `subject`) stays valid.
    pub async fn authorize_bound_owner(
        self: &Arc<Self>,
        db: &PgStore,
        ctx: &WorkspaceContext,
    ) -> Result<bool> {
        let Some(initial) = db
            .read(ctx)
            .await?
            .finance_binding(&self.stock.instance)
            .await?
        else {
            return Ok(false);
        };
        let row = if initial["expires_at"].as_i64().unwrap_or(0) > now() + 5000 {
            initial
        } else {
            let call = core_domain::ports::Call {
                deadline: Instant::now() + Duration::from_secs(5),
                cancel: tokio_util::sync::CancellationToken::new(),
            };
            let fence = ctx.claim(db, &call).await.map_err(|e| match e {
                CoreError::StaleFence => CoreError::StaleFence,
                _ => CoreError::Busy,
            })?;
            let work = Work {
                ctx,
                fence: &fence,
                db,
                api: self.clone(),
            };
            match work.live().await {
                Ok(renewed) => renewed,
                Err(CoreError::StaleFence) => return Err(CoreError::StaleFence),
                Err(_) => {
                    if db
                        .read(ctx)
                        .await?
                        .finance_binding(&self.stock.instance)
                        .await?
                        .is_none()
                    {
                        return Ok(false);
                    }
                    return Err(CoreError::Busy);
                }
            }
        };
        match self
            .identity
            .active(ctx.wid(), None, s(&row["issuer"]), s(&row["subject"]))
            .await
        {
            Ok(()) => {}
            Err(CoreError::Unauthorized | CoreError::Forbidden) => return Ok(false),
            Err(e) => return Err(e),
        }
        match self.verify_binding(&row).await {
            Ok(()) => {}
            Err(
                CoreError::Identity {
                    status: 401 | 403, ..
                }
                | CoreError::Legacy { status: 403, .. },
            ) => return Ok(false),
            Err(CoreError::Legacy { status: 401, .. }) => return Err(CoreError::Busy),
            Err(e) => return Err(e),
        }
        let Some(after) = db
            .read(ctx)
            .await?
            .finance_binding(&self.stock.instance)
            .await?
        else {
            return Ok(false);
        };
        if after["grant_id"] == row["grant_id"]
            && after["issuer"] == row["issuer"]
            && after["subject"] == row["subject"]
        {
            Ok(true)
        } else {
            Err(CoreError::Conflict)
        }
    }
    /// D02 and D04 can call before sensitive routes, including /api/devices/phone.
    pub async fn guard(
        &self,
        db: &PgStore,
        ctx: &WorkspaceContext,
        method: &str,
        uri: &Uri,
        body: &Value,
    ) -> Result<()> {
        self.authorized_binding(db, ctx, method, uri, body)
            .await
            .map(|_| ())
    }
    async fn authorized_binding(
        &self,
        db: &PgStore,
        ctx: &WorkspaceContext,
        method: &str,
        uri: &Uri,
        body: &Value,
    ) -> Result<Option<Value>> {
        let session = user(ctx)?;
        if !db.read(ctx).await?.is_finance_session(session).await? {
            return Ok(None);
        }
        let verified = self
            .verify_session(db, ctx, session, method == "POST")
            .await?;
        let bot = self.connected(db, ctx).await?.unwrap_or_default();
        allowed(
            method,
            uri.path(),
            uri.query().unwrap_or_default(),
            body,
            &bot,
        )?;
        Ok(Some(verified))
    }
    async fn verify_session(
        &self,
        db: &PgStore,
        ctx: &WorkspaceContext,
        id: &str,
        revoke: bool,
    ) -> Result<Value> {
        let row = db.read(ctx).await?.finance_session(id).await?;
        self.identity
            .active(ctx.wid(), Some(id), s(&row["issuer"]), s(&row["subject"]))
            .await?;
        let result = self.verify_binding(&row).await;
        if revoke
            && matches!(
                result,
                Err(CoreError::Identity {
                    status: 401 | 403,
                    ..
                })
            )
        {
            self.identity.revoke(ctx.wid(), id).await?
        }
        result?;
        if db.read(ctx).await?.finance_session(id).await? != row {
            return Err(error(409, "金融授权已变化，请刷新"));
        }
        Ok(row)
    }
}
async fn accept(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    input: LegacyJson<Value>,
) -> ResponseResult {
    internal::check_body(&ctx, &input.raw)?;
    let session = signed(&ctx)?;
    let w = Work::new(&state, &ctx, &fence)?;
    let grant = &input.value;
    let stock = &w.api.stock;
    let issuer = field(&grant["issuer"], 2048)?;
    let subject = field(&grant["subject"], 250)?;
    stock.check(grant, issuer, None)?;
    w.api
        .identity
        .active(ctx.wid(), None, issuer, subject)
        .await?;
    let lease = field(&grant["delegationToken"], 1024)?;
    let renewal = field(&grant["refreshToken"], 1024)?;
    let catalog = tools(
        &stock
            .request("tools", None, Auth::Delegation(lease), None)
            .await?,
    )?;
    let mut starts = vec![];
    for feed in [Feed::Private, Feed::Public] {
        let existing =
            w.db.read(&ctx)
                .await?
                .finance_cursor(&stock.instance, feed)
                .await?;
        if existing.is_none() {
            let auth = if feed == Feed::Private {
                Auth::Delegation(lease)
            } else {
                Auth::Subscription(renewal)
            };
            let head = stock
                .request(&format!("{}?head=true", feed.path()), None, auth, None)
                .await?;
            starts.push((
                feed,
                number(&head["nextCursor"]).ok_or(error(502, "Stock 初始报告游标无效"))?,
            ));
        }
    }
    w.api
        .identity
        .active(ctx.wid(), None, issuer, subject)
        .await?;
    let mut tx = w.write().await?;
    tx.finance_accept(
        Accepted {
            grant,
            session,
            origin: &stock.origin,
            tools: &catalog,
            starts,
        },
        &w.api.key,
    )
    .await?;
    let bots = state.service::<crate::domains::bots::Bots>()?;
    let bot = tx.finance_ensure(bots.links.as_ref()).await?;
    tx.commit().await?;
    Ok(reply(200, json!({"botId":bot})))
}
async fn verify(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    input: LegacyJson<Value>,
) -> ResponseResult {
    internal::check_body(&ctx, &input.raw)?;
    let session = signed(&ctx)?;
    let api = state.service::<Finance>()?;
    let row = api
        .verify_session(state.store()?, &ctx, session, false)
        .await?;
    if row["issuer"] != input.value["issuer"] || row["subject"] != input.value["subject"] {
        return Err(error(403, MISMATCH).into());
    }
    let bot = api
        .connected(state.store()?, &ctx)
        .await?
        .ok_or(error(403, "此账号尚未连接金融助手"))?;
    Ok(reply(200, json!({"botId":bot})))
}
fn discovered(result: Result<Option<String>>) -> Result<Option<String>> {
    match result {
        Err(CoreError::Forbidden | CoreError::Identity { status: 403, .. }) => Ok(None),
        other => other,
    }
}
// Discovery and unbound history are local reads. If any grant exists,
// require the full service to perform the original issuer checks.
async fn needs_stock(db: &PgStore, ctx: &WorkspaceContext, session: &str) -> Result<bool> {
    let mut tx = db.read(ctx).await?;
    Ok(tx.is_finance_session(session).await? || tx.has_finance_binding().await?)
}
fn stock_service(state: &AppState) -> Result<Arc<Finance>> {
    state.service::<Finance>().map_err(|_| CoreError::Legacy {
        status: 503,
        code: Some("domain_unavailable"),
        message: "D21 finance / Stock 服务不可用".into(),
    })
}
async fn discover(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    uri: Uri,
) -> ResponseResult {
    let session = user(&ctx)?;
    let db = state.store()?;
    let bot = if needs_stock(db, &ctx, session).await? {
        let api = stock_service(&state)?;
        api.guard(db, &ctx, "GET", &uri, &Value::Null).await?;
        api.connected(db, &ctx).await
    } else {
        Ok(None)
    };
    if uri.path() == "/api/agents/finance" {
        let bot = discovered(bot)?;
        return Ok(reply(200, json!({"botId":bot})));
    }
    let bot = bot?.ok_or(error(404, "金融助手尚未连接"))?;
    let body = db.read(&ctx).await?.finance_models(&bot).await?;
    Ok(reply(200, body))
}
fn cursor(v: Option<&String>) -> Result<Option<i64>> {
    v.map(|n| n.parse::<i64>().map_err(|_| error(400, "历史消息位置无效")))
        .transpose()
}
#[derive(serde::Deserialize)]
struct HistoryQuery {
    #[serde(rename = "sessionId")]
    session: Option<String>,
    before: Option<String>,
    after: Option<String>,
}
async fn read(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    uri: Uri,
    LegacyQuery(q): LegacyQuery<HistoryQuery>,
) -> ResponseResult {
    let session = user(&ctx)?;
    let db = state.store()?;
    if !needs_stock(db, &ctx, session).await? {
        return Err(error(401, "Stock 历史未绑定").into());
    }
    let api = stock_service(&state)?;
    let verified = api
        .authorized_binding(db, &ctx, "GET", &uri, &Value::Null)
        .await?;
    // Both desktop and delegated sessions must prove ownership. Keep all
    // network checks outside the final read snapshot. The sync jobs own
    // refresh, cursor advancement and any history writes.
    let row = db
        .read(&ctx)
        .await?
        .finance_binding(&api.stock.instance)
        .await?
        .ok_or(error(401, "Stock 历史未绑定"))?;
    api.identity
        .active(
            ctx.wid(),
            Some(session),
            s(&row["issuer"]),
            s(&row["subject"]),
        )
        .await?;
    if number(&row["expires_at"]).unwrap_or(0) <= now() {
        return Err(error(503, "金融授权正在刷新，请稍后重试").into());
    }
    if !verified.as_ref().is_some_and(|v| {
        scope(v) == scope(&row) && v["grant_id"] == row["grant_id"] && v["lease"] == row["lease"]
    }) {
        api.verify_binding(&row).await?;
    }
    let mut tx = db.read(&ctx).await?;
    if tx.finance_binding(&api.stock.instance).await?.as_ref() != Some(&row) {
        return Err(error(409, "金融授权已变化，请刷新").into());
    }
    if tx.is_finance_session(session).await?
        && tx.finance_session(session).await?["grant_id"] != row["grant_id"]
    {
        return Err(error(401, "历史委托已撤销").into());
    }
    let bot = tx
        .finance_bot()
        .await?
        .ok_or(error(404, "金融助手尚未连接"))?;
    let key = scope(&row);
    let h = History {
        bot: &bot,
        key: &key,
        assistant: api.assistant.as_ref(),
        chat: api.chat.as_ref(),
    };
    let body = if uri.path() == "/api/finance/aliases" {
        tx.finance_aliases(&h).await?
    } else {
        let id = json!(q.session);
        let legacy = text(&id, 200)?;
        if uri.path().ends_with("/context") {
            compact::context(&mut tx, &h, legacy).await?
        } else {
            tx.finance_messages(
                &h,
                legacy,
                cursor(q.before.as_ref())?,
                cursor(q.after.as_ref())?,
            )
            .await?
        }
    };
    Ok(reply(200, body))
}
/// A normal POST replay carries no capability to replace an uncertain
/// attempt. The user must echo the specific id returned by a fresh GET.
fn action(data: &Value, name: &str) -> Result<Option<uuid::Uuid>> {
    if data.get("retryAttempt").is_some() && data.get("closeAttempt").is_some() {
        return Err(CoreError::Invalid);
    }
    data.get(name)
        .map(|v| uuid::Uuid::parse_str(s(v)).map_err(|_| CoreError::Invalid))
        .transpose()
}
async fn change(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    uri: Uri,
    input: LegacyJson<Value>,
) -> ResponseResult {
    let session = user(&ctx)?;
    let w = Work::new(&state, &ctx, &fence)?;
    let data = &input.value;
    let legacy = text(&data["sessionId"], 200)?;
    w.api.guard(w.db, &ctx, "POST", &uri, data).await?;
    let (row, bot, _) = w
        .sync(
            session,
            if uri.path().ends_with("/delete") {
                0
            } else {
                20
            },
        )
        .await?;
    let key = scope(&row);
    let h = w.history(&bot, &key);
    if uri.path().ends_with("/compact") {
        return Ok(reply(200, w.compact(&h, &row, session, legacy).await?));
    }
    let mut tx = w.write().await?;
    tx.lock_workflow().await?;
    tx.finance_current(&row).await?;
    let (status, body) = if uri.path().ends_with("/delete") {
        tx.finance_delete_alias(&h, legacy).await?;
        (200, json!({"deleted":true,"sessionId":legacy}))
    } else {
        (202, tx.finance_send(&h, data, session).await?)
    };
    tx.commit().await?;
    Ok(reply(status, body))
}
async fn managed(state: &AppState, ctx: &WorkspaceContext) -> Result<(Arc<Finance>, String)> {
    let id = user(ctx)?;
    if state
        .store()?
        .read(ctx)
        .await?
        .is_finance_session(id)
        .await?
    {
        return Err(error(403, FORBIDDEN));
    }
    let api = state.service::<Finance>()?;
    let app = api
        .stock
        .managed
        .clone()
        .ok_or(error(403, "仅受管飞书应用的工作区主人可以移交通道"))?;
    Ok((api, app))
}
async fn ownership(api: &Finance, app: &str) -> Result<Value> {
    let current = api.managed.ownership(app).await?;
    if current["managed"] != true || current["appId"] != app {
        return Err(error(409, "Stock 与 Core 的受管飞书应用不一致"));
    }
    Ok(current)
}
async fn channel(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
) -> ResponseResult {
    let (api, app) = managed(&state, &ctx).await?;
    let mut current = ownership(&api, &app).await?;
    let pending = state
        .store()?
        .read(&ctx)
        .await?
        .finance_pending(&format!("channel:{app}"))
        .await?
        .map(|p| {
            let mut view = p.view();
            if p.review_version.is_some()
                || (p.resume.is_some() && !owned_by(&current, &app, "core"))
                || (p.unknown
                    && p.resume.is_none()
                    && !observed(&current, &app, &p.operation)
                    && recovery::version(&p, &app).ok() != number(&current["version"]))
            {
                view["message"] = json!(recovery::REVIEW);
            } else if p.resume.is_some() {
                view["message"] = json!("正在恢复通道接收");
            }
            view
        })
        .unwrap_or_default();
    current["pendingTransfer"] = pending;
    current["reports"] = api.report_status.read().await.clone();
    Ok(reply(200, current))
}
fn owned_by(v: &Value, app: &str, owner: &str) -> bool {
    v["managed"] == true
        && v["appId"] == app
        && v["owner"] == owner
        && number(&v["version"]).is_some()
}
fn observed(v: &Value, app: &str, operation: &str) -> bool {
    let Some(version) = number(&v["version"]).filter(|v| *v > 0) else {
        return false;
    };
    let owner = s(&v["owner"]);
    matches!(owner, "core" | "paused" | "stock")
        && owned_by(v, app, owner)
        && operation == format!("channel:{app}:{}:{owner}", version - 1)
}
async fn transfer(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    input: LegacyJson<Value>,
) -> ResponseResult {
    let (api, app) = managed(&state, &ctx).await?;
    let _guard = api.channel.try_lock().map_err(|_| CoreError::Busy)?;
    let current = ownership(&api, &app).await?;
    apply_transfer(
        state.store()?,
        &ctx,
        &fence,
        api.managed.as_ref(),
        &app,
        current,
        &input.value,
    )
    .await
}
async fn apply_transfer(
    db: &PgStore,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    port: &dyn Managed,
    app: &str,
    current: Value,
    d: &Value,
) -> ResponseResult {
    let previous = s(&current["owner"]);
    if d["appId"] != app
        || !matches!(previous, "core" | "stock" | "paused")
        || !owned_by(&current, app, previous)
    {
        return Err(error(409, "应用或版本已变化").into());
    }
    let channel = recovery::Channel {
        db,
        ctx,
        fence,
        port,
        app,
    };
    let object = format!("channel:{app}");
    let retry = action(d, "retryAttempt")?;
    let close = action(d, "closeAttempt")?;
    let mut pending = db.read(ctx).await?.finance_pending(&object).await?;
    let version = number(&current["version"]).ok_or(CoreError::Invalid)?;
    if let Some(p) = &mut pending {
        if !p.unknown || retry.or(close).is_some_and(|id| id != p.attempt) {
            return Err(CoreError::Conflict.into());
        }
        let expected = recovery::version(p, app)?;
        if version < expected || p.review_version.is_some_and(|v| version < v) {
            return Err(error(409, recovery::REVIEW).into());
        }
        if let Some(reason) = p.resume
            && (previous != "core" || p.review_version.is_some())
        {
            // A different owner at a newer version has fenced this attempt.
            // Keep it visible until the owner closes this exact observation.
            if version == expected {
                return Err(error(409, recovery::REVIEW).into());
            }
            if p.review_version != Some(version) {
                channel.record(TransferResult::Review(p, version)).await?;
                p.review_version = Some(version);
            }
            if close != Some(p.attempt) || d["expectedVersion"] != version {
                return Err(error(409, recovery::REVIEW).into());
            }
            if previous == "core" {
                // The owner returned to Core while waiting for review.
                // Restore the durable resume obligation before trying again.
                channel.finish(p, reason, true).await?;
            } else {
                channel
                    .record(TransferResult::Superseded(p, version))
                    .await?;
            }
            return Ok(reply(200, json!({"closed":true,"channel":current})));
        }
        if p.review_version.is_none()
            && (p.resume.is_some() || observed(&current, app, &p.operation) || version == expected)
        {
            // Even explicit close/retry must first exclude a delayed request
            // at this version. Never replace an outstanding resume obligation.
            let (outcome, actual) = channel.reconcile(p, Some(&current)).await?;
            if outcome == ChannelOutcome::Applied {
                if retry.or(close) == Some(p.attempt)
                    || (d["owner"] == actual["owner"] && d["expectedVersion"] == expected)
                {
                    return Ok(reply(200, actual));
                }
                return Err(error(409, "通道版本已变化，请刷新").into());
            }
            if close == Some(p.attempt) {
                return Ok(reply(200, json!({"closed":true,"channel":actual})));
            }
            return Err(error(409, "移交未执行，已释放，请重新发起").into());
        }
        // An unexpected newer version is visible to the user. Only an
        // explicit decision for this exact attempt can release it.
        if retry.or(close).is_none() {
            if version > expected && p.review_version != Some(version) {
                channel.record(TransferResult::Review(p, version)).await?;
            }
            return Err(error(409, recovery::REVIEW).into());
        }
    } else if retry.or(close).is_some() {
        return Err(CoreError::Conflict.into());
    }
    if d["expectedVersion"] != version {
        return Err(error(409, "应用或版本已变化").into());
    }
    if close.is_some() {
        let p = pending.as_ref().ok_or(CoreError::Conflict)?;
        channel
            .finish(p, ChannelOutcome::Cancelled, previous == "core")
            .await?;
        return Ok(reply(200, json!({"closed":true,"channel":current})));
    }
    let owner = s(&d["owner"]);
    if !matches!(owner, "paused" | "core" | "stock") {
        return Err(error(400, "通道状态或版本无效").into());
    }
    if owner == "core" && previous == "core" && pending.is_none() {
        port.resume(app).await?;
        return Ok(reply(200, current));
    }
    let mut tx = db.write(ctx, fence).await?;
    let suffix = format!("{version}:{owner}");
    let mut p = tx
        .finance_start_channel(&object, &suffix, retry, previous)
        .await?;
    tx.commit().await?;
    let result = async {
        if previous == "core" && owner != "core" {
            timeout(Duration::from_secs(20), port.quiesce(app))
                .await
                .map_err(|_| not_sent(CoreError::Timeout))?
                .map_err(not_sent)?;
        }
        timeout(Duration::from_secs(35), port.transfer(app, version, owner))
            .await
            .map_err(|_| CoreError::Timeout)?
    }
    .await;
    match result {
        Err(e) if is_unsent(&e) => {
            let reason = ChannelOutcome::Unsent;
            if previous == "core" {
                // Stopping the receiver takes a while. Ask again who owns the
                // channel, with the obligation to resume already on record.
                channel
                    .record(TransferResult::NeedResume(&p, reason))
                    .await?;
                (p.unknown, p.resume) = (true, Some(reason));
                channel.reconcile(&p, None).await?;
            } else {
                channel.finish(&p, reason, false).await?;
            }
            Err(e.into())
        }
        Ok(v) if observed(&v, app, &p.operation) => {
            channel
                .finish(&p, ChannelOutcome::Applied, owner == "core")
                .await?;
            Ok(reply(200, v))
        }
        uncertain => {
            // Commit uncertainty before probing. A restart can only replay
            // the same-owner CAS against the original version.
            channel.record(TransferResult::Unknown(&p)).await?;
            p.unknown = true;
            let (outcome, actual) = channel.reconcile(&p, uncertain.as_ref().ok()).await?;
            if outcome == ChannelOutcome::Applied {
                Ok(reply(200, actual))
            } else {
                Err(error(409, "移交未执行，已释放，请重新发起").into())
            }
        }
    }
}
#[cfg(test)]
mod tests;

/// D17 delegates the stock-finance connector test here after checking the owner request.
pub async fn test_connector(
    state: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    id: &str,
    version: i64,
) -> Result<Value> {
    let session = user(ctx)?;
    let w = Work::new(state, ctx, fence)?;
    if w.db.read(ctx).await?.is_finance_session(session).await? {
        return Err(error(403, FORBIDDEN));
    }
    let row = w.live().await?;
    if row["connector_id"] != id || row["version"] != version {
        return Err(error(409, "请刷新已启用的金融连接器"));
    }
    w.recheck(&row, Some(session)).await?;
    let lease = w.api.key.decrypt(s(&row["lease"]))?;
    let catalog = tools(
        &w.api
            .stock
            .request("tools", None, Auth::Delegation(&lease), None)
            .await?,
    )?;
    w.recheck(&row, Some(session)).await?;
    if w.api.connected(w.db, ctx).await?.is_none() {
        return Err(error(409, "金融连接器已变化"));
    }
    let mut tx = w.write().await?;
    tx.finance_catalog(&row, &catalog).await?;
    tx.commit().await?;
    Ok(json!({"ok":true,"count":catalog.as_array().ok_or(CoreError::Invalid)?.len()}))
}

pub struct ToolRequest<'a> {
    pub connector: &'a str,
    pub version: i64,
    pub task: &'a str,
    pub call_id: &'a str,
    pub tool: &'a str,
    pub parameters: &'a Value,
    pub audience: &'a str,
}

fn scrub_lease(value: Value, lease: &str) -> Value {
    if lease.is_empty() {
        return value;
    }
    match value {
        Value::String(s) => Value::String(s.replace(lease, "[redacted]")),
        Value::Array(items) => {
            Value::Array(items.into_iter().map(|v| scrub_lease(v, lease)).collect())
        }
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.replace(lease, "[redacted]"), scrub_lease(v, lease));
            }
            Value::Object(out)
        }
        other => other,
    }
}

#[derive(PartialEq)]
struct ToolAuthority {
    session: Option<String>,
    delegation: Option<delegation::LocalProof>,
}
impl Work<'_> {
    /// Gather W evidence in one short read. No PgTx escapes this method.
    async fn tool_authority(&self, req: &ToolRequest<'_>, row: &Value) -> Result<ToolAuthority> {
        let mut read = self.db.read(self.ctx).await?;
        if row["connector_id"] != req.connector
            || row["version"] != req.version
            || read
                .finance_binding(&self.api.stock.instance)
                .await?
                .as_ref()
                != Some(row)
        {
            return Err(error(409, "金融连接器已变化"));
        }
        let session = read
            .finance_task_session(req.task, &self.api.stock.instance, s(&row["grant_id"]))
            .await?;
        let meta = read.assistant_connector(req.connector).await?;
        if meta["version"] != req.version || meta["kind"] != "stock-finance" {
            return Err(error(409, "金融连接器已变化"));
        }
        let caller = read.tool_caller(req.task).await?;
        if caller.public && req.audience != "public" {
            return Err(CoreError::Forbidden);
        }
        let delegation = match session.as_deref() {
            Some(id) if read.is_finance_session(id).await? => {
                let delegated = read.finance_session(id).await?;
                Some(
                    delegation::LocalProof::capture(&mut read, req.task, id, row, &delegated)
                        .await?,
                )
            }
            _ => None,
        };
        Ok(ToolAuthority {
            session,
            delegation,
        })
    }

    async fn verify_tool(
        &self,
        req: &ToolRequest<'_>,
        row: &Value,
        proof: &ToolAuthority,
        call: &core_domain::ports::Call,
    ) -> Result<Option<VerifiedDelegation>> {
        let generation = if let Some(delegated) = &proof.delegation {
            let id = proof.session.as_deref().ok_or(CoreError::Unauthorized)?;
            let verified = self
                .api
                .verify_task_delegation(self.db, self.ctx, self.fence, req.task, id, call)
                .await?;
            if !verified.same_local(delegated) {
                return Err(CoreError::Conflict);
            }
            Some(verified)
        } else {
            delegation::bounded(call, self.recheck(row, proof.session.as_deref())).await?;
            delegation::bounded(call, self.api.verify_binding(row)).await?;
            None
        };
        if &self.tool_authority(req, row).await? != proof {
            return Err(CoreError::Forbidden);
        }
        Ok(generation)
    }
}

impl Finance {
    /// Execute a Stock Finance `connector.call` (`tools/call`) outside any DB
    /// transaction. Renews/verifies the live delegation binding, passes
    /// `operationId` + `audience`, and maps any post-send timeout or drop to
    /// `CoreError::UnknownEffect` so paid/stateful actions are never auto-retried.
    pub async fn call_tool(
        self: &Arc<Self>,
        store: &PgStore,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        req: ToolRequest<'_>,
        call: &core_domain::ports::Call,
    ) -> Result<Value> {
        let w = Work {
            ctx,
            fence,
            db: store,
            api: self.clone(),
        };
        let prepare = async {
            let initial = w.binding().await?;
            let authority = w.tool_authority(&req, &initial).await?;
            // Renewable owner bindings may refresh here. A lost refresh is
            // not a tools/call attempt. Never renew a delegated web login.
            let row = if authority.delegation.is_some() {
                initial
            } else {
                delegation::bounded(call, w.live()).await?
            };
            let generation = w.verify_tool(&req, &row, &authority, call).await?;
            store.validate(ctx, fence).await?;
            Ok((row, authority, generation))
        };
        let (row, authority, generation) = match delegation::bounded(call, prepare).await {
            Err(CoreError::Busy | CoreError::Timeout | CoreError::StaleFence) => {
                return Err(CoreError::Busy);
            }
            other => other?,
        };
        let lease = zeroize::Zeroizing::new(self.key.decrypt(s(&row["lease"]))?);
        let body = json!({
            "name": req.tool,
            "arguments": req.parameters,
            "operationId": req.call_id,
        });
        let call_fut = self.stock.request(
            "tools/call",
            Some(body),
            Auth::Delegation(&lease),
            Some(req.audience),
        );
        // No network poll yet. Losing cancellation on this side is
        // definitely unsent. A race after the first poll is indeterminate.
        if call.check().is_err() {
            return Err(CoreError::Busy);
        }
        let mut started = false;
        let response = tokio::select! {
            biased;
            _=call.cancel.cancelled()=>None,
            _=tokio::time::sleep_until(call.deadline.min(Instant::now()+Duration::from_secs(45)))=>None,
            value=async {started=true;call_fut.await}=>Some(value),
        };
        let answer = match response {
            None if !started => return Err(CoreError::Busy),
            Some(Err(e)) if is_unsent(&e) => return Err(CoreError::Busy),
            None
            | Some(Err(
                CoreError::Identity {
                    status: 401 | 403 | 408 | 500..=599,
                    ..
                }
                | CoreError::Legacy {
                    status: 401 | 403 | 408 | 500..=599,
                    ..
                }
                | CoreError::TooLarge
                | CoreError::Invalid
                | CoreError::Timeout
                | CoreError::UnknownEffect,
            )) => return Err(CoreError::UnknownEffect),
            Some(r) => r,
        };
        let after = async {
            let fresh = w.verify_tool(&req, &row, &authority, call).await?;
            store.validate(ctx, fence).await?;
            Ok(fresh)
        };
        if delegation::bounded(call, after).await.ok() != Some(generation) {
            return Err(CoreError::UnknownEffect);
        }
        let answer = answer?;
        let scrubbed = scrub_lease(answer, &lease);
        let is_error = scrubbed["ok"] == false;
        Ok(json!({
            "text": scrubbed.to_string(),
            "structured": scrubbed,
            "isError": is_error,
        }))
    }
}
