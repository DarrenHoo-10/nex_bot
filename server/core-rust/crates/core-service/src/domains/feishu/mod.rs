//! D19 is installed in W. SharedApp contains no application credentials.
use crate::{
    domains::{conversations::Links, identity::WorkspaceAuth},
    http::{self, ApiError, AppState, LegacyJson, LegacyQuery, Required, Route, Timeout, jobs},
};
use axum::{
    body::Body,
    extract::State,
    http::{Method, Uri},
    response::Response,
    routing::{any, get, post},
};
use core_domain::{
    CoreError, Result,
    access::{Principal, WorkspaceContext, WriteFence},
    domains::{
        feishu::*,
        identity::{now, text},
        shared_feishu::{self as channel, Link, transport},
        vault::VaultKey,
    },
    legacy_crypto::WorkspaceCipher,
    ports::Call,
};
use core_store::{Store, WriteTx, domains::feishu::*};
use core_wire::{
    domains::{feishu::*, shared_feishu::*},
    public::LegacyResponse,
};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::time::{Instant, timeout};
use tokio_util::sync::CancellationToken;
mod media;
mod tools;
mod worker;
pub use tools::ToolCall;
pub use worker::JOBS;

pub struct SharedApp {
    pub app: String,
    pub bot: String,
    pub open_id: String,
    pub link: Link,
}
pub trait Channels: Send + Sync {
    /// An old configured app ID is an exclusion, never a receiver grant.
    fn retired_app(&self) -> Option<&str> {
        None
    }
    /// The local handover controller revokes this token before any other owner dials.
    fn private(&self, app: &str) -> Result<CancellationToken>;
    fn scan<'a>(&'a self, token: &'a str, expires: i64) -> BoxFuture<'a, Result<()>>;
    fn profile<'a>(&'a self, bot: &'a str) -> BoxFuture<'a, Result<String>>;
    /// Bundled avatar assets, selected by the host using the active bot's
    /// appearance and the default for the first bot. Custom images use D03.
    fn profile_asset<'a>(&'a self, bot: &'a str) -> BoxFuture<'a, Result<Option<Vec<u8>>>>;
    fn configured(&self) -> bool;
    /// Submit the feishuInteraction request body (state, questions, optional assets).
    fn judge<'a>(&'a self, input: &'a Value) -> BoxFuture<'a, Result<Value>>;
}
pub struct Feishu {
    pub shared: Option<SharedApp>,
    pub cipher: WorkspaceCipher,
    pub vault: VaultKey,
    pub hooks: Arc<Services>,
    pub channels: Arc<dyn Channels>,
    pub auth: Arc<WorkspaceAuth>,
}
impl Feishu {
    pub async fn state(&self, tx: &mut core_store::postgres::PgRead) -> Result<Value> {
        use core_store::ReadTx;
        owner(tx.context(), "无权查看飞书应用")?;
        tx.feishu_state(&self.cipher).await
    }
    fn shared_id(&self) -> Option<&str> {
        self.channels
            .retired_app()
            .or_else(|| self.shared.as_ref().map(|s| s.app.as_str()))
    }
    fn permit(&self, app: &str) -> Result<CancellationToken> {
        if self.shared_id() == Some(app) {
            return Err(CoreError::Forbidden);
        }
        let t = self.channels.private(app)?;
        if t.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        Ok(t)
    }
    pub async fn verify_scope(&self, _: &Scope) -> Result<()> {
        Err(CoreError::Forbidden)
    }
}
const fn read_route(path: &'static str) -> Route {
    Route::new(path, Timeout::Normal, || get(read))
}
const fn write_route(path: &'static str) -> Route {
    Route::new(path, Timeout::Normal, || post(write))
}
pub const ROUTES: &[Route] = &[
    read_route("/api/feishu/accounts"),
    write_route("/api/feishu/accounts/bind"),
    write_route("/api/feishu/accounts/claim"),
    write_route("/api/feishu/accounts/unbind"),
    read_route("/api/feishu/destinations"),
    Route::new("/api/feishu/subscriptions", Timeout::Normal, || {
        get(read).post(write)
    }),
    read_route("/api/feishu/deliveries"),
    Route::new("/api/feishu/deliveries/reconcile", Timeout::Normal, || {
        post(reconcile)
    }),
    read_route("/api/feishu/group-avatar"),
    read_route("/api/feishu/groups"),
    write_route("/api/feishu/groups/save"),
    Route::new("/api/feishu/jev/defaults", Timeout::Normal, || {
        get(read).post(write)
    }),
    read_route("/api/feishu/jev/decisions"),
    read_route("/api/feishu/stickers"),
    read_route("/api/feishu/stickers/image"),
    write_route("/api/feishu/stickers/create")
        .body_limit(15_000_000)
        .errors(http::errors::image_upload),
    write_route("/api/feishu/stickers/update"),
    write_route("/api/feishu/stickers/delete"),
    write_route("/api/feishu/stickers/import").body_limit(36_000_000),
    write_route("/api/feishu/register/start"),
    write_route("/api/feishu/register/cancel"),
    write_route("/api/feishu/bind/start"),
    write_route("/api/feishu/save"),
    write_route("/api/feishu/user-auth/start"),
    write_route("/api/feishu/user-auth/cancel"),
    write_route("/api/feishu/receiver"),
    write_route("/api/feishu/toggle"),
    write_route("/api/feishu/delete"),
    Route::new("/feishu/s/{token}", Timeout::Normal, || any(scan)).public(),
];
type Reply = std::result::Result<Response, ApiError>;
fn ok(data: impl serde::Serialize) -> Response {
    http::legacy(LegacyResponse {
        status: 200,
        body: data,
    })
}
fn owner(ctx: &WorkspaceContext, message: &'static str) -> Result<()> {
    if !matches!(ctx.principal(),Principal::User(s) if s=="local-owner") {
        return Err(CoreError::Legacy {
            status: 403,
            message: message.into(),
            code: None,
        });
    }
    Ok(())
}
fn path(uri: &Uri) -> &str {
    uri.path().strip_prefix("/api/feishu/").unwrap_or_default()
}
async fn scan(State(state): State<AppState>, method: Method, uri: Uri) -> Reply {
    let mut r = Response::builder()
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff");
    if !matches!(method, Method::GET | Method::HEAD) {
        return Ok(r
            .status(405)
            .header("allow", "GET, HEAD")
            .body(Body::empty())
            .map_err(|_| CoreError::Internal)?);
    }
    let token = uri.path().strip_prefix("/feishu/s/").unwrap_or_default();
    if valid_token(token) {
        let local = state.service::<jobs::Authorization>()?;
        if let Some(url) = state
            .store()?
            .read(&local.0)
            .await?
            .feishu_scan(token)
            .await?
        {
            return Ok(r
                .status(302)
                .header("location", url)
                .body(Body::empty())
                .map_err(|_| CoreError::Internal)?);
        }
    }
    r = r
        .status(410)
        .header("content-type", "text/plain; charset=utf-8");
    Ok(r.body(Body::from("二维码已失效，请回到 NexBot 重新生成。"))
        .map_err(|_| CoreError::Internal)?)
}
fn image_response(bytes: Vec<u8>, mime: String, cache: &str) -> Reply {
    if !matches!(
        mime.as_str(),
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    ) {
        return Err(CoreError::Invalid.into());
    }
    Ok(Response::builder()
        .header("content-type", mime)
        .header("content-length", bytes.len())
        .header("cache-control", cache)
        .header("vary", "Cookie, Authorization")
        .header("x-content-type-options", "nosniff")
        .body(Body::from(bytes))
        .map_err(|_| CoreError::Internal)?)
}
async fn read(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    uri: Uri,
    LegacyQuery(q): LegacyQuery<Query>,
) -> Reply {
    owner(
        &ctx,
        if path(&uri) == "deliveries" {
            "仅主人可查看投递对账"
        } else {
            "仅主人可查看飞书设置"
        },
    )?;
    let cfg = state.service::<Feishu>()?;
    if matches!(path(&uri), "accounts" | "subscriptions") {
        return Ok(ok(json!([])));
    }
    let mut t = state.store()?.read(&ctx).await?;
    let configured = cfg.channels.configured();
    Ok(ok(match path(&uri) {
        "destinations" => t.feishu_destinations().await?,
        "deliveries" => t.feishu_deliveries().await?,
        "groups" => {
            let a = t.feishu_group_app(&q.id).await?;
            let cache = t.feishu_group_cache(value(&a["app_id"])).await?;
            let stale = number(&a["groups_failures"]).unwrap_or_default() > 0;
            let remaining = if stale {
                30000
            } else {
                (cache - now()).clamp(0, 300000)
            };
            let err = stale.then_some("群列表未完整加载");
            let groups = t.feishu_groups(&q.id, None, configured).await?;
            json!({"groups":groups,"error":err,"cacheForMs":remaining})
        }
        "group-avatar" => {
            let url = t.feishu_avatar_url(&q).await?;
            drop(t);
            let Some((bytes, mime)) = worker::avatar(url.as_deref()).await else {
                return Ok(http::legacy(LegacyResponse {
                    status: 404,
                    body: json!({"error":"群头像不可用"}),
                }));
            };
            cfg.auth.recheck(&ctx, &call).await?;
            return image_response(bytes, mime, "private, max-age=300");
        }
        "jev/defaults" => t.feishu_defaults(configured).await?,
        "jev/decisions" => t.feishu_decisions(&q).await?,
        "stickers" => json!({"stickers":t.feishu_stickers(None).await?}),
        "stickers/image" => {
            let (bytes, mime) = t.feishu_image(text(&json!(q.id), 100)?).await?;
            return image_response(bytes, mime, "private, max-age=31536000, immutable");
        }
        _ => return Err(CoreError::NotFound.into()),
    }))
}
async fn write(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    Required(call): Required<Call>,
    uri: Uri,
    LegacyJson { value: v, .. }: LegacyJson<Value>,
) -> Reply {
    owner(&ctx, "仅主人可管理飞书设置")?;
    let cfg = state.service::<Feishu>()?;
    let store = state.store()?;
    let action = path(&uri);
    if action == "subscriptions" || action.starts_with("accounts/") {
        return Err(CoreError::Forbidden.into());
    }
    cfg.auth.recheck(&ctx, &call).await?;
    let mut t = store.write(&ctx, &fence).await?;
    let out = match action {
        "groups/save" => t.save_feishu_group(&v, cfg.channels.configured()).await?,
        "jev/defaults" => {
            t.save_feishu_defaults(&v, cfg.channels.configured())
                .await?
        }
        "stickers/import" => {
            let mut items = Vec::new();
            let mut created = 0;
            for item in v["items"].as_array().into_iter().flatten().take(100) {
                let mut new = item.clone();
                if !new.is_object() {
                    return Err(CoreError::Invalid.into());
                }
                for (k, alias) in [
                    ("usageHint", "usage"),
                    ("data", "imageBase64"),
                    ("stickerFileKey", "fileKey"),
                ] {
                    if !new[k].is_string() {
                        new[k] = item[alias].clone()
                    }
                }
                if !new["appId"].is_string() {
                    new["appId"] = v["appId"].clone()
                }
                let result = t.feishu_sticker("create", &new).await?;
                if result["created"] == true {
                    created += 1
                }
                items.push(result["sticker"].clone());
            }
            json!({"created":created,"existing":items.len()-created,"stickers":items})
        }
        op if op.starts_with("stickers/") => t.feishu_sticker(&op[9..], &v).await?,
        _ => {
            t.feishu_manage(action, &v, &cfg.cipher, cfg.shared_id(), &*cfg.hooks)
                .await?
        }
    };
    t.commit().await?;
    Ok(ok(out))
}
async fn reconcile(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    Required(call): Required<Call>,
    LegacyJson { value: r, .. }: LegacyJson<Reconcile>,
) -> Reply {
    owner(&ctx, "仅主人可处理投递对账")?;
    let cfg = state.service::<Feishu>()?;
    let store = state.store()?;
    cfg.auth.recheck(&ctx, &call).await?;
    let mut tx = store.write(&ctx, &fence).await?;
    tx.expire_feishu_part(&r.id).await?;
    tx.commit().await?;
    let cancel = r.action.trim() == "cancel";
    let p = if cancel {
        store
            .read(&ctx)
            .await?
            .feishu_close_candidate(&r.id)
            .await?
    } else {
        store.read(&ctx).await?.feishu_part(&r.id).await?
    };
    if !matches!(p.state.as_str(), "unknown" | "needs_reconciliation")
        && !(cancel && p.state == "cancelled")
    {
        return Err(error("此分段当前无需对账，请刷新状态").into());
    }
    if p.binding.is_some() || p.subscription_id.is_some() || p.source_key.starts_with("report:") {
        return Err(CoreError::Forbidden.into());
    }
    store
        .read(&ctx)
        .await?
        .require_private_feishu(&p.app_id)
        .await?;
    if r.action.trim() == "lookup" {
        return Err(CoreError::Invalid.into());
    }
    let mid = validate_reconciliation(&r)?;
    let send = request(&p);
    if p.part > 0 && mid.is_some() && p.root_id.is_none() {
        return Err(error("首段尚未确认送达，无法核验后续分段话题").into());
    }
    if !cancel && mid.is_none() && !store.read(&ctx).await?.feishu_send_allowed(&p).await? {
        return Err(error("当前投递规则不允许重试，请先核对目的地与订阅").into());
    }
    if !cancel {
        cfg.permit(&p.app_id)?;
        if let Some(mid) = mid {
            let app = store
                .read(&ctx)
                .await?
                .private_credentials(&p.app_id, &cfg.cipher)
                .await?;
            if !channel::matches_delivery(
                &send,
                mid,
                &app.authenticate().await?.message(mid).await?,
            ) {
                return Err(
                    error("飞书消息的应用、群、发送者、话题或完整内容不匹配，未登记").into(),
                );
            }
        }
    }
    cfg.auth.recheck(&ctx, &call).await?;
    if mid.is_some() {
        return Ok(ok(store
            .register_result(
                &ctx,
                &fence,
                &Confirmation::Decision {
                    part: &p,
                    decision: &r,
                    actor: "local-owner",
                    replacement: None,
                },
            )
            .await?));
    }
    let mut tx = store.write(&ctx, &fence).await?;
    let out = tx
        .reconcile_feishu_decision(&p, &r, "local-owner", None)
        .await?;
    tx.commit().await?;
    Ok(ok(out))
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;
    use tower::ServiceExt;
    #[tokio::test]
    async fn scan_invalid_token_is_gone_and_business_requires_login() {
        let app = http::router(&[ROUTES], AppState::locked(CancellationToken::new()));
        for (method, path, code) in [
            (Method::GET, "/feishu/s/invalid", 410),
            (Method::POST, "/feishu/s/invalid", 405),
            (Method::GET, "/api/feishu/deliveries", 401),
        ] {
            let res = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status().as_u16(), code);
            if path.starts_with("/feishu/s/") {
                assert_eq!(res.headers()["cache-control"], "no-store")
            }
        }
    }
}
