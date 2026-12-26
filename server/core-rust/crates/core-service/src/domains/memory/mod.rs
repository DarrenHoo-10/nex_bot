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
mod background;
mod client;
mod search;
#[cfg(test)]
mod tests;
pub use background::JOBS;
pub use client::Providers;
pub use search::{Results, Search};
const OWNER: &str = "local-owner";
pub struct Config {
    pub cipher: WorkspaceCipher,
    pub ready: std::sync::atomic::AtomicBool,
    pub allow_local: bool,
    pub journal: PathBuf,
    pub ports: Arc<Ports>,
    pub erasers: Option<Arc<core_store::domains::memory::Erasers>>,
    pub chat: Option<Arc<core_store::domains::conversations::Services>>,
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
        if !config.ready.load(std::sync::atomic::Ordering::Acquire) {
            return Err(CoreError::Busy.into());
        }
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

fn auto_context(headers: &[Value]) -> String {
    let mut lines = vec![agent::REFERENCE.to_owned()];
    for (prefix, label) in [("note:", "## 用户定的长期规则"), ("memory:", "## 进行中")] {
        let mut heading = false;
        for v in headers {
            let key = string(v, "ref");
            let title = string(v, "title")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if !key.starts_with(prefix)
                || key.contains(char::is_whitespace)
                || title.is_empty()
                || validate_content(key, &title).is_err()
                || permission_memory(&title)
            {
                continue;
            }
            if !heading {
                lines.push(label.to_owned());
                heading = true;
            }
            lines.push(format!("- {title} [{key}]"));
        }
    }
    lines.push("## 怎么查".to_owned());
    lines.push("遇到以前可能讨论过、排查过或定过的事，先运行 nex memory recall \"<用自己的话描述>\"，再用 nex memory show <标识> 看正文。".to_owned());
    lines.join("\n")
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
        "items" => {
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
async fn summary(
    store: &PgStore,
    ctx: &WorkspaceContext,
    _config: &Config,
    bot: Option<&str>,
    days: i64,
) -> Result<Value> {
    let mut tx = store.read(ctx).await?;
    let mut v = if let Some(b) = bot {
        tx.memory_monitor(OWNER, b).await?
    } else {
        tx.memory_settings(OWNER).await?
    };
    let usage = tx
        .memory_statistics(OWNER, bot, days, "Asia/Shanghai")
        .await?;
    v.as_object_mut()
        .ok_or(CoreError::Internal)?
        .extend(usage.as_object().ok_or(CoreError::Internal)?.clone());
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
            let text = if v["mode"] == "none"
                || validate_content("", string(v, "prompt")).is_err()
                || store.read(&ctx).await?.memory_settings(OWNER).await?["enabled"] != 1
            {
                String::new()
            } else {
                let headers = store
                    .read(&ctx)
                    .await?
                    .auto_titles(OWNER, filter(v).project)
                    .await?;
                auto_context(&headers)
            };
            json!({"text":text})
        }
        "recall" | "reflect" | "expand" | "items/recall" | "items/embed" => {
            lookup(store, &ctx, &fence, &config, op, v).await?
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
                    tx.save_memory_settings(OWNER, v).await?;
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

async fn lookup(
    store: &PgStore,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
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
    let providers = Providers::load(&mut tx, OWNER, config).await?;
    drop(tx);
    let search = Search {
        store,
        ctx,
        reader,
        providers: &providers,
    };
    if op == "items/embed" {
        return search
            .embed(fence, Pool::Note, limit(v, 64, 512) as usize)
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

/// D24 must validate the device and bind approval to this session and
/// version. These values cannot be overridden via the command's arguments.
pub struct DeviceCall<'a> {
    pub command: &'a str,
    pub args: &'a Value,
    pub project: Option<&'a str>,
    pub public_group: bool,
    pub approved: Option<(&'a str, i64)>,
}
pub async fn device_memory(
    state: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    call: DeviceCall<'_>,
) -> Result<Value> {
    if !matches!(ctx.principal(), Principal::Device(_)) || call.public_group {
        return Err(CoreError::Forbidden);
    }
    let config = state.service::<Config>()?;
    if !config.ready.load(std::sync::atomic::Ordering::Acquire) {
        return Err(CoreError::Busy);
    }
    let store = state.store()?;
    let mut v = call.args.clone();
    if !v.is_object() {
        return Err(CoreError::Invalid);
    }
    let named = !matches!(string(&v, "project").trim(), "" | "all" | "auto");
    if matches!(string(&v, "project"), "" | "auto") && v["all"] != true {
        v["project"] = json!(call.project);
    }
    if !v["id"].is_string() && v["memoryId"].is_string() {
        v["id"] = v["memoryId"].clone();
    }
    let filters = filter(&v);
    let scope = core_store::domains::memory::AgentScope {
        owner: OWNER,
        project: filters.project,
        others: !named && !filters.project_only,
        only: filters.project_only,
    };
    if matches!(call.command, "show" | "open" | "source")
        || (call.command == "find" && (v["open"].is_string() || v["source"].is_string()))
    {
        let key = v["source"]
            .as_str()
            .or_else(|| v["open"].as_str())
            .unwrap_or_else(|| string(&v, "id"));
        return agent::open(&mut store.read(ctx).await?, &scope, key, &config).await;
    }
    if matches!(call.command, "recall" | "find") && filters.kind.is_none() && v["includeKb"] != true
    {
        return agent::find(store, ctx, &config, &scope, &v).await;
    }
    if let Some(raw) = v["id"].as_str() {
        v["id"] = json!(
            raw.strip_prefix("memory:")
                .or_else(|| raw.strip_prefix("note:"))
                .unwrap_or(raw)
        );
    }
    let command = match call.command {
        "find" => "recall",
        "save" if v["id"].is_string() => "update",
        "save" => "create",
        "delete" if v["purge"] == true => "forget",
        other => other,
    };
    let data = match command {
        "list" => {
            let f = filter(&v);
            let n = limit(&v, 30, 500) as usize;
            let rows = store
                .read(ctx)
                .await?
                .memory_rows(&Reader::owner(OWNER), Pool::Note, &f, i64::MAX)
                .await?;
            json!({"items":rows.iter().take(n).map(Row::item).collect::<Vec<_>>(),"total":rows.len(),"truncated":rows.len()>n,"projectKey":f.project})
        }
        "recall" | "embed" => {
            lookup(store, ctx, fence, &config, &format!("items/{command}"), &v).await?
        }
        "status" => {
            let providers = Providers::load(&mut store.read(ctx).await?, OWNER, &config).await?;
            Search {
                store,
                ctx,
                reader: Reader::owner(OWNER),
                providers: &providers,
            }
            .status()
            .await?
        }
        "delete" | "forget" | "create" | "update" => {
            if !v["content"].is_string() && (v["body"].is_string() || v["text"].is_string()) {
                v["content"] = v.get("body").unwrap_or(&v["text"]).clone();
            }
            if command != "create" {
                v["id"] = json!(required(&v, "id", 110)?.trim_start_matches("note:"));
            }
            if matches!(command, "delete" | "forget") {
                let (id, version) = call.approved.ok_or(CoreError::Forbidden)?;
                if string(&v, "id") != id
                    || v["expectedVersion"].as_i64().is_some_and(|n| n != version)
                {
                    return Err(CoreError::Forbidden);
                }
                v["expectedVersion"] = json!(version);
            }
            let mut tx = store.write(ctx, fence).await?;
            let response = tx
                .device_note_write(command, &v, call.approved, config.erasers.as_deref())
                .await?;
            tx.commit().await?;
            response
        }
        _ => return Err(CoreError::Invalid),
    };
    let text = if let Some(items) = data["items"].as_array().or_else(|| data["hits"].as_array()) {
        items
            .iter()
            .map(|h| {
                format!(
                    "{} [note:{}]\n{}",
                    string(h, "title"),
                    string(h, "id"),
                    string(h, "content")
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        data.to_string()
    };
    Ok(json!({"ok":true,"text":text,"data":data}))
}
