//! Memory HTTP surface and device operations. Scopes are resolved by W/D24,
//! never by accepting an actor or public/private flag from JSON.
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
    domains::memory::*,
    legacy_crypto::WorkspaceCipher,
};
use core_store::{
    Store, WriteTx,
    domains::memory::Ports,
    postgres::{PgRead, PgStore},
};
use core_wire::public::LegacyResponse;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};
use uuid::Uuid;
mod agent;
mod automatic;
mod context_budget;
pub(crate) use automatic::{first_cli_context, task_references};
use context_budget::auto_context;
mod background;
mod client;
mod health;
pub(crate) mod retrieval_input;
mod search;
#[cfg(test)]
mod tests;
pub(crate) use background::recover;
pub use background::{JOBS, JournalState};
pub use client::Providers;
#[cfg(feature = "site")]
pub(crate) use search::{Hit as FindHit, complete as complete_hits, fuse_routes};
pub use search::{Results, Search};
const OWNER: &str = "local-owner";
pub struct Config {
    pub cipher: std::sync::Arc<WorkspaceCipher>,
    pub zone: Arc<core_domain::zone::Zone>,
    pub journal_state: Arc<background::JournalState>,
    pub allow_local: bool,
    pub journal: PathBuf,
    pub ports: Arc<Ports>,
    pub erasers: Option<Arc<core_store::domains::memory::Erasers>>,
    pub chat: Option<Arc<core_store::domains::conversations::Services>>,
}
/// Install the memory service and return its exact route group. The
/// registry already references ROUTES, so mount the group only once.
pub fn install(state: AppState, config: Config) -> (AppState, &'static [Route]) {
    (state.with_service(config), ROUTES)
}
pub const ROUTES: &[Route] = &[
    Route::new("/api/memory", Timeout::Normal, || post(write)),
    Route::new("/api/memory/auto-context", Timeout::Normal, || post(write)),
    Route::new("/api/memory/core", Timeout::Normal, || {
        get(read).post(write)
    }),
    Route::new("/api/memory/delete", Timeout::Normal, || post(write)),
    Route::new("/api/memory/document", Timeout::Normal, || get(read)),
    Route::new("/api/memory/expand", Timeout::Normal, || post(write)),
    Route::new("/api/memory/forget", Timeout::Normal, || post(write)),
    Route::new("/api/memory/forget-preview", Timeout::Normal, || {
        post(write)
    }),
    Route::new("/api/memory/import", Timeout::Normal, || post(write)),
    Route::new("/api/memory/items", Timeout::Normal, || get(read)),
    Route::new("/api/memory/items/", Timeout::Normal, || get(read)),
    Route::new("/api/memory/items/create", Timeout::Normal, || post(write)),
    Route::new("/api/memory/items/delete", Timeout::Normal, || post(write)),
    Route::new("/api/memory/items/embed", Timeout::Normal, || post(write)),
    Route::new("/api/memory/items/forget", Timeout::Normal, || post(write)),
    Route::new("/api/memory/items/recall", Timeout::Normal, || post(write)),
    Route::new("/api/memory/items/status", Timeout::Normal, || get(read)),
    Route::new("/api/memory/items/update", Timeout::Normal, || post(write)),
    Route::new("/api/memory/monitor", Timeout::Normal, || post(write)),
    Route::new("/api/memory/recall", Timeout::Normal, || post(write)),
    Route::new("/api/memory/reflect", Timeout::Normal, || post(write)),
    Route::new("/api/memory/retrieval", Timeout::Normal, || {
        get(read).post(write)
    }),
    Route::new("/api/memory/settings", Timeout::Normal, || post(write)),
    Route::new("/api/memory/summary", Timeout::Normal, || post(write)),
];

fn filter(data: &Value) -> Filter<'_> {
    let raw = string(data, "project");
    let all = raw == "all" || data["all"] == true || data["all"] == "1";
    Filter {
        all,
        project: (!matches!(raw, "" | "all" | "workspace" | "global")).then_some(raw),
        kind: data["kind"]
            .as_str()
            .filter(|k| matches!(*k, "fact" | "rule" | "decision" | "observation" | "lesson")),
        project_only: data["projectOnly"] == true || data["projectOnly"] == "1",
        ..Default::default()
    }
}
fn limit(v: &Value, default: i64, max: i64) -> i64 {
    v["limit"]
        .as_i64()
        .or_else(|| string(v, "limit").parse().ok())
        .unwrap_or(default)
        .clamp(1, max)
}
/// Both HTTP dispatchers require this extractor before parsing any query
/// or body. No path-specific exceptions for delegated finance sessions.
struct MemoryAccess(WorkspaceContext, Arc<Config>);
impl axum::extract::FromRequestParts<AppState> for MemoryAccess {
    type Rejection = ApiError;
    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> std::result::Result<Self, ApiError> {
        let ctx = parts
            .extensions
            .get::<WorkspaceContext>()
            .cloned()
            .ok_or(CoreError::Unauthorized)?;
        let session = ctx.session().ok_or(CoreError::Unauthorized)?;
        if !matches!(ctx.principal(),Principal::User(user) if user==OWNER) {
            return Err(CoreError::Forbidden.into());
        }
        let config = state.service::<Config>()?;
        authorize_memory(
            config
                .ports
                .finance(&mut state.store()?.read(&ctx).await?, &session.id)
                .await?,
        )?;
        Ok(Self(ctx, config))
    }
}
fn authorize_memory(finance: bool) -> Result<()> {
    if finance {
        return Err(CoreError::Legacy {
            status: 403,
            message: "此账号没有管理记忆的权限".into(),
            code: None,
        });
    }
    Ok(())
}

fn action(uri: &Uri) -> &str {
    uri.path()
        .strip_prefix("/api/memory")
        .unwrap_or("")
        .trim_start_matches('/')
}
async fn read(
    State(state): State<AppState>,
    MemoryAccess(ctx, config): MemoryAccess,
    uri: Uri,
    LegacyQuery(q): LegacyQuery<Value>,
) -> std::result::Result<Response, ApiError> {
    let op = action(&uri);
    let store = state.store()?;
    let mut tx = store.read(&ctx).await?;
    let body = match op {
        "core" => tx.memory_core(OWNER, required(&q, "botId", 100)?).await?,
        "document" => {
            tx.memory_detail(
                &Reader::owner(OWNER),
                required(&q, "id", 100)?,
                string(&q, "fromVersion").parse().ok(),
            )
            .await?
        }
        "retrieval" => Providers::load(&mut tx, OWNER, &config)
            .await?
            .view()
            .clone(),
        "items" | "items/" => {
            let rows = tx
                .memory_rows(
                    &Reader::owner(OWNER),
                    Pool::Note,
                    &filter(&q),
                    limit(&q, 50, 500),
                )
                .await?;
            json!({"items":rows.iter().map(Row::item).collect::<Vec<_>>()})
        }
        "items/status" => {
            let providers = Providers::load(&mut tx, OWNER, &config).await?;
            drop(tx);
            Search {
                store,
                ctx: &ctx,
                reader: Reader::owner(OWNER),
                providers: &providers,
            }
            .status()
            .await?
        }
        _ => return Err(CoreError::NotFound.into()),
    };
    Ok(legacy(LegacyResponse { status: 200, body }))
}
fn platform_memory_info(_wid: uuid::Uuid) -> Value {
    #[cfg(feature = "site")]
    if let Some((label, model, _)) = crate::compose::memory_admin::availability() {
        if let Some((m, _)) = crate::compose::memory_admin::active_muse() {
            if !m.accepts(_wid) {
                return json!({"available":false});
            }
            return json!({"available":true,"label":label,"model":model,"muse":true});
        }
        return json!({"available":true,"label":label,"model":model});
    }
    json!({"available":false})
}

async fn summary(
    store: &PgStore,
    ctx: &WorkspaceContext,
    config: &Config,
    bot: Option<&str>,
    days: i64,
) -> Result<Value> {
    let mut tx = store.read(ctx).await?;
    let mut v = if let Some(b) = bot {
        tx.memory_monitor(OWNER, b).await?
    } else {
        tx.memory_settings(OWNER).await?
    };
    if bot.is_none() {
        v["platformMemory"] = platform_memory_info(ctx.wid());
        v["knowledgeQueue"] = tx.knowledge_backlog(None, now()).await?;
    }
    let usage = tx.memory_statistics(OWNER, bot, days, &config.zone).await?;
    v.as_object_mut()
        .ok_or(CoreError::Internal)?
        .extend(usage.as_object().ok_or(CoreError::Internal)?.clone());
    #[cfg(feature = "site")]
    if let Some(list) = v.get_mut("organizers").and_then(Value::as_array_mut) {
        list.retain(|item| {
            !crate::compose::memory_admin::dedicated(ctx.wid(), item["id"].as_str().unwrap_or(""))
        });
    }
    Ok(v)
}
async fn write(
    State(state): State<AppState>,
    MemoryAccess(ctx, config): MemoryAccess,
    Required(fence): Required<WriteFence>,
    uri: Uri,
    body: LegacyJson<Value>,
) -> std::result::Result<Response, ApiError> {
    let op = action(&uri);
    let store = state.store()?;
    let mut data = body.value;
    if matches!(op, "auto-context" | "items/create")
        && string(&data, "project").is_empty()
        && !string(&data, "cwd").is_empty()
    {
        data["project"] = json!(
            store
                .read(&ctx)
                .await?
                .memory_project(string(&data, "cwd"), None, None)
                .await?
        );
    }
    let v = &data;
    let result = match op {
        "retrieval" => Providers::save(&state, &ctx, &fence, &config, v).await?,
        "forget-preview" => json!(store.read(&ctx).await?.memory_preview(OWNER, v).await?),
        "forget" => background::forget(store, &ctx, &fence, &config, v).await?,
        "summary" => summary(store, &ctx, &config, None, 0).await?,
        "monitor" => {
            summary(
                store,
                &ctx,
                &config,
                Some(required(v, "botId", 100)?),
                v["days"]
                    .as_i64()
                    .filter(|d| matches!(d, 1 | 7 | 30))
                    .unwrap_or(7),
            )
            .await?
        }
        "auto-context" => {
            use core_domain::domains::cli_sessions::auto_context as wire_budget;
            let prompt = string(v, "prompt");
            let remaining = wire_budget::available_context_bytes(
                prompt,
                wire_budget::IMAGE_LINK_HEADROOM_BYTES,
            )
            .unwrap_or(0);
            let text = if v["mode"] == "recall"
                && !string(v, "cwd").is_empty()
                && !string(v, "prompt").trim().is_empty()
            {
                first_cli_context(&state, &ctx, string(v, "cwd"), prompt, remaining).await
            } else if v["mode"] == "none"
                || validate_content("", string(v, "prompt")).is_err()
                || store.read(&ctx).await?.memory_settings(OWNER).await?["enabled"] != 1
            {
                String::new()
            } else {
                let vault = state.service::<core_domain::domains::vault::VaultKey>()?;
                let mut read = store.read(&ctx).await?;
                let (_, masks) = read.vault_mask_snapshot(&vault).await?;
                let headers = read.auto_titles(OWNER, filter(v).project).await?;
                auto_context(&headers, &[], &masks, remaining)
            };
            json!({"text":text})
        }
        "recall" | "reflect" | "expand" | "items/recall" | "items/embed" => {
            lookup(store, &ctx, Some(&fence), &config, op, v).await?
        }
        _ => {
            let mut tx = store.write(&ctx, &fence).await?;
            let response = match op {
                "" => tx.memory_document_write(OWNER, v, None).await?,
                "delete" => {
                    tx.memory_document_delete(
                        OWNER,
                        required(v, "id", 100)?,
                        v["version"].as_i64().ok_or(CoreError::Invalid)?,
                    )
                    .await?
                }
                "core" => tx.save_memory_core(OWNER, v).await?,
                "settings" => {
                    if v["memoryModelSource"] == "platform"
                        && platform_memory_info(ctx.wid())["available"] != true
                        && tx.memory_settings(OWNER).await?["memoryModelSource"] != "platform"
                    {
                        return Err(error("平台记忆模型暂不可用").into());
                    }
                    if v["allowPlatformMuse"] == true
                        && platform_memory_info(ctx.wid())["muse"] != true
                    {
                        return Err(error("平台整理助手暂不可用").into());
                    }
                    #[cfg(feature = "site")]
                    if v["organizerBotId"]
                        .as_str()
                        .is_some_and(|id| crate::compose::memory_admin::dedicated(ctx.wid(), id))
                    {
                        return Err(error("平台专用助手不能用于个人整理").into());
                    }
                    tx.save_memory_settings_with_organizer(OWNER, v, config.ports.organizer())
                        .await?;
                    Value::Null
                }
                "import" => tx.memory_import(OWNER, v).await?,
                "items/create" | "items/update" | "items/delete" | "items/forget" => {
                    tx.memory_note_checked(OWNER, &op[6..], v, false, config.erasers.as_deref())
                        .await?
                }
                _ => return Err(CoreError::NotFound.into()),
            };
            tx.commit().await?;
            if op == "settings" {
                summary(store, &ctx, &config, None, 0).await?
            } else {
                response
            }
        }
    };
    Ok(legacy(LegacyResponse {
        status: 200,
        body: result,
    }))
}

pub(crate) async fn lookup(
    store: &PgStore,
    ctx: &WorkspaceContext,
    fence: Option<&WriteFence>,
    config: &Config,
    op: &str,
    v: &Value,
) -> Result<Value> {
    let mut tx = store.read(ctx).await?;
    let mut reader = Reader::owner(OWNER);
    if !op.starts_with("items/") {
        reader.bot = required(v, "botId", 100)?;
        reader.search_allowed = config.ports.allowed(&mut tx, reader.bot).await?;
        if op != "expand"
            && (!reader.search_allowed || !tx.memory_enabled(OWNER, reader.bot).await?)
        {
            return Ok(if op == "reflect" {
                json!({"status":"disabled","answers":[]})
            } else {
                json!({"status":"disabled","facts":[]})
            });
        }
    }
    let providers = Providers::load(&mut tx, OWNER, config).await?.measured(
        store,
        ctx,
        reader.bot,
        if op == "items/embed" {
            "manual_embed"
        } else {
            "memory_search"
        },
    );
    drop(tx);
    let search = Search {
        store,
        ctx,
        reader,
        providers: &providers,
    };
    if op == "items/embed" {
        return search
            .embed(
                fence.ok_or(CoreError::Forbidden)?,
                Pool::Note,
                limit(v, 64, 512) as usize,
            )
            .await;
    }
    if op == "expand" {
        let reference = required(v, "ref", 100)?;
        if !reference.starts_with("message:") && !reference.starts_with("episode:") {
            return Err(error("来源已撤回或不可见"));
        }
        let hit = search
            .retrieve(
                reference,
                &[Pool::Message, Pool::Episode],
                &Filter::default(),
                1,
            )
            .await?
            .hits
            .pop()
            .ok_or(error("来源已撤回或不可见"))?;
        return Ok(
            json!({"ref":reference,"sourceClass":if hit.row.pool==Pool::Message{"original"}else{"synthesized"},"content":hit.row.content}),
        );
    }
    let q = required(v, "query", if op == "recall" { 200 } else { 1000 })?;
    if op == "items/recall" {
        let pools: &[Pool] = if v["includeKb"] == true {
            &[Pool::Note, Pool::Document]
        } else {
            &[Pool::Note]
        };
        return Ok(search
            .retrieve(
                q,
                pools,
                &Filter {
                    unified: true,
                    ..filter(v)
                },
                limit(v, 10, 30) as usize,
            )
            .await?
            .value());
    }
    let facts = search
        .retrieve(q, &[Pool::Memory], &Filter::default(), 20)
        .await?
        .facts(if op == "reflect" { 6000 } else { 2000 });
    if op == "recall" {
        return Ok(json!({"status":"available","facts":facts}));
    }
    if facts.is_empty() {
        return Ok(json!({"status":"no_evidence","answers":[]}));
    }
    validate_outbound(&json!([q, facts]))?;
    let answer = config
        .ports
        .reflect(search.reader.bot, q, facts.clone())
        .await?;
    let refs = answer["sources"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or(error("综合结果缺少有效来源"))?;
    let live = search
        .retrieve(q, &[Pool::Memory], &Filter::default(), 20)
        .await?
        .facts(6000);
    if facts != live
        || refs.iter().any(|r| {
            !facts
                .iter()
                .any(|f| f["refs"].as_array().is_some_and(|x| x.contains(r)))
        })
    {
        return Err(error("综合结果缺少有效来源"));
    }
    Ok(
        json!({"status":"available","answers":[{"scope":"bot","text":required(&answer,"text",12000)?,"refs":refs}]}),
    )
}
mod device;
mod wire;
pub use device::MemoryCommands;
