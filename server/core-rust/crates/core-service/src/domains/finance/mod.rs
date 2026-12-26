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
        finance::{Accepted, History, RenewedLease, ReportBatch, TransferResult},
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
mod flights;
pub use flights::Flights;
mod recovery;
use recovery::{not_applied, reconcile};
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
        run: |r| Box::pin(sync::reports(r)),
    },
    jobs::Job {
        name: "finance.history",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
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
async fn discover(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    uri: Uri,
) -> ResponseResult {
    user(&ctx)?;
    let db = state.store()?;
    let api = state.service::<Finance>()?;
    api.guard(db, &ctx, "GET", &uri, &Value::Null).await?;
    let bot = api.connected(db, &ctx).await;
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
    let api = state.service::<Finance>()?;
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
async fn managed(
    state: &AppState,
    ctx: &WorkspaceContext,
) -> Result<(Arc<Finance>, String, Value)> {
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
    let current = api.managed.ownership(&app).await?;
    if current["managed"] != true || current["appId"] != app {
        return Err(error(409, "Stock 与 Core 的受管飞书应用不一致"));
    }
    Ok((api, app, current))
}
async fn channel(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
) -> ResponseResult {
    let (api, app, mut current) = managed(&state, &ctx).await?;
    current["pendingTransfer"] = state
        .store()?
        .read(&ctx)
        .await?
        .finance_pending(&format!("channel:{app}"))
        .await?
        .map(|p| p.view())
        .unwrap_or_default();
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
    let (api, app, current) = managed(&state, &ctx).await?;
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
    if d["appId"] != app {
        return Err(error(409, "应用或版本已变化").into());
    }
    let object = format!("channel:{app}");
    let retry = action(d, "retryAttempt")?;
    let close = action(d, "closeAttempt")?;
    let pending = db.read(ctx).await?.finance_pending(&object).await?;
    if let Some(p) = &pending
        && p.unknown
        && observed(&current, app, &p.operation)
    {
        reconcile(db, ctx, fence, port, app, p, Some(&current)).await?;
        // Settle only the matching effect. A stale POST cannot start a
        // second transfer or silently succeed for a different target.
        if retry.or(close) == Some(p.attempt)
            || (d["owner"] == current["owner"]
                && number(&d["expectedVersion"]).map(|v| v + 1) == number(&current["version"]))
        {
            return Ok(reply(200, current));
        }
        return Err(error(409, "通道版本已变化，请刷新").into());
    }
    if let Some(p) = &pending
        && p.unknown
        && not_applied(&current, app, &p.operation)
    {
        reconcile(db, ctx, fence, port, app, p, Some(&current)).await?;
        return if close == Some(p.attempt) {
            Ok(reply(200, json!({"closed":true,"channel":current})))
        } else {
            Err(error(409, "移交未执行，已释放，请重新发起").into())
        };
    }
    if d["expectedVersion"] != current["version"] {
        return Err(error(409, "应用或版本已变化").into());
    }
    let version = number(&d["expectedVersion"]).ok_or(error(400, "通道状态或版本无效"))?;
    if let Some(id) = close {
        let mut tx = db.write(ctx, fence).await?;
        tx.finance_retire(&object, id, "cancelled").await?;
        tx.commit().await?;
        if current["owner"] == "core" {
            port.resume(app).await?
        }
        return Ok(reply(200, json!({"closed":true,"channel":current})));
    }
    let owner = s(&d["owner"]);
    if !matches!(owner, "paused" | "core" | "stock") {
        return Err(error(400, "通道状态或版本无效").into());
    }
    if owner == "core" && current["owner"] == "core" && retry.is_none() && pending.is_none() {
        port.resume(app).await?;
        return Ok(reply(200, current));
    }
    let mut tx = db.write(ctx, fence).await?;
    let suffix = format!("{version}:{owner}");
    let attempt = tx.finance_start(&object, &suffix, retry).await?;
    tx.commit().await?;
    let result = async {
        if current["owner"] == "core" && owner == "paused" {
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
    let operation = format!("{object}:{suffix}");
    let unsent = result.as_ref().is_err_and(is_unsent);
    if unsent {
        db.register_result(
            ctx,
            fence,
            &TransferResult::Unsent {
                object: &object,
                attempt,
                operation: &operation,
            },
        )
        .await?;
    }
    // Once transfer may have left W, never call it again for reconciliation.
    // An unchanged owner by itself does not rule out an in-flight operation.
    let actual = match &result {
        Ok(v) if observed(v, app, &operation) => Some(v.clone()),
        _ => timeout(Duration::from_secs(5), port.ownership(app))
            .await
            .ok()
            .and_then(Result::ok),
    };
    let confirmed = !unsent
        && actual
            .as_ref()
            .is_some_and(|v| observed(v, app, &operation));
    if !unsent {
        db.register_result(
            ctx,
            fence,
            &TransferResult::Completed { attempt, confirmed },
        )
        .await?;
        if !confirmed
            && let Some(ref current) = actual
            && not_applied(current, app, &operation)
        {
            let pending = db.read(ctx).await?.finance_pending(&object).await?;
            if let Some(p) = pending
                && p.attempt == attempt
            {
                reconcile(db, ctx, fence, port, app, &p, Some(current)).await?;
            }
        }
    }
    if let Some(v) = actual {
        if (confirmed || unsent) && owned_by(&v, app, "core") {
            port.resume(app).await?
        }
        if confirmed {
            return Ok(reply(200, v));
        }
    }
    Err(result.err().unwrap_or(CoreError::UnknownEffect).into())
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
