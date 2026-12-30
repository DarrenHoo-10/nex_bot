use super::wire;
use super::*;
use core_domain::{
    domains::cli_environment::{
        Pending,
        calls::{self, Commands, Family, Live, Preview, Request},
    },
    ports::Call,
};
use core_store::domains::cli_environment::CommandReceipt;

/// Register with the D24 router under Family::Memory after installing Config.
pub struct MemoryCommands(pub AppState);

fn authorize(ctx: &WorkspaceContext, live: &Live, req: &Request<'_>) -> Result<()> {
    if !matches!(ctx.principal(),Principal::Device(device) if req.key.split_once(':').is_some_and(|(id,_)| id==device))
        || req.command.family() != Family::Memory
        || !req.allowed()
        || !live.allows(&req.key, live.socket)
        || req.scope_error(live).is_some()
    {
        return Err(CoreError::Forbidden);
    }
    Ok(())
}
fn reply(value: Value) -> calls::Reply {
    calls::Reply {
        text: value["text"].as_str().map(str::to_owned),
        data: value.get("data").cloned(),
        error: None,
        undelivered: None,
    }
}
impl Commands for MemoryCommands {
    fn preview<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a Live,
        req: &'a Request<'_>,
        _: &'a Call,
    ) -> Pending<'a, Preview> {
        Box::pin(async move {
            authorize(ctx, live, req)?;
            if req.confirmation_tool().is_none() {
                return Err(CoreError::Invalid);
            }
            let key = device_id(req.args);
            let forget = req.command.wire_name() == "forget";
            if key.is_empty() {
                return Err(error(if forget {
                    "用法: nex memory delete <标识> --purge [--version <v>]"
                } else {
                    "用法: nex memory delete <标识> [--purge] [--version <v>]"
                }));
            }
            let mut tx = self.0.store()?.read(ctx).await?;
            let row = tx
                .memory_rows(
                    &Reader::owner(OWNER),
                    Pool::Note,
                    &Filter {
                        all: true,
                        include_superseded: true,
                        ids: &[key.to_owned()],
                        ..Default::default()
                    },
                    1,
                )
                .await?
                .pop()
                .ok_or(CoreError::NotFound)?;
            // D24 parses both legacy version fields and validates them against this preview.
            validate_content(&row.title, "")?;
            let title = &row.title;
            let summary = if forget {
                format!("彻底遗忘记忆「{title}」")
            } else {
                format!("删除记忆「{title}」")
            };
            let scope = row.extra["projectKey"].as_str().unwrap_or("workspace");
            let action = if forget { "清理" } else { "删除" };
            let chain = if forget {
                "及其历史版本和取代链"
            } else {
                ""
            };
            let excerpt = if validate_content("", &row.content).is_ok() {
                let body = row.content.split_whitespace().collect::<Vec<_>>().join(" ");
                let suffix = if row.content.encode_utf16().count() > 140 {
                    "…"
                } else {
                    ""
                };
                format!("{}{suffix}", clip(&body, 140))
            } else {
                "[敏感信息]".into()
            };
            let detail = format!(
                "将{action} {scope} 中的记忆 {}（v{}，类型 {}）{chain}：{excerpt}",
                row.id,
                row.version,
                string(&row.extra, "kind")
            );
            Ok(Preview {
                id: row.id,
                version: row.version,
                summary,
                detail,
                snapshot: None,
            })
        })
    }
    fn execute<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a Live,
        req: &'a Request<'_>,
        receipt: &'a str,
        call: &'a Call,
    ) -> Pending<'a, calls::Reply> {
        Box::pin(async move {
            authorize(ctx, live, req)?;
            execute(&self.0, ctx, live, req, receipt, call)
                .await
                .map(reply)
        })
    }
    fn replay<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a Live,
        req: &'a Request<'_>,
        receipt: &'a str,
        _: &'a Call,
    ) -> Pending<'a, calls::Reply> {
        Box::pin(async move {
            authorize(ctx, live, req)?;
            replay(self.0.store()?, ctx, req, receipt).await.map(reply)
        })
    }
}
fn integer(value: &Value, name: &str) -> Result<Option<i64>> {
    if value.is_null() || value == "" {
        return Ok(None);
    }
    let n = value
        .as_f64()
        .or_else(|| {
            let raw = value
                .as_str()?
                .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
            if raw.is_empty() {
                return Some(0.);
            }
            for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
                if raw.get(..2).is_some_and(|p| p.eq_ignore_ascii_case(prefix)) {
                    let digits = &raw[2..];
                    if digits.starts_with(['+', '-']) {
                        return None;
                    }
                    return i64::from_str_radix(digits, radix).ok().map(|x| x as f64);
                }
            }
            raw.parse::<f64>().ok()
        })
        .filter(|n| n.fract() == 0. && n.abs() <= 9007199254740991.)
        .ok_or_else(|| error(format!("参数 {name} 必须为整数")))?;
    Ok(Some(n as i64))
}
fn device_id(v: &Value) -> &str {
    let raw = v["id"]
        .as_str()
        .or_else(|| v["memoryId"].as_str())
        .unwrap_or_default()
        .trim();
    raw.strip_prefix("memory:")
        .or_else(|| raw.strip_prefix("note:"))
        .unwrap_or(raw)
}

async fn replay(
    store: &PgStore,
    ctx: &WorkspaceContext,
    req: &Request<'_>,
    receipt: &str,
) -> Result<Value> {
    let mut tx = store.read(ctx).await?;
    if !matches!(tx.cli_command_receipt(req).await?,CommandReceipt::Committed(prior) if prior==receipt)
    {
        return Err(CoreError::Forbidden);
    }
    let command = req.command.wire_name();
    let mut data = tx.memory_command_result(receipt, &req.key, command).await?;
    if matches!(command, "create" | "update") {
        let item = live_item(&mut tx, &data).await?;
        data["item"] = item;
        if let Some(obj) = data.as_object_mut() {
            obj.remove("id");
            obj.remove("version");
        }
    }
    wire::write_answer(command, data)
}

async fn live_item(tx: &mut PgRead, safe: &Value) -> Result<Value> {
    let key = required(safe, "id", 100)?;
    let row = tx
        .memory_rows(
            &Reader::owner(OWNER),
            Pool::Note,
            &Filter {
                ids: &[key.to_owned()],
                all: true,
                ..Default::default()
            },
            1,
        )
        .await?
        .pop()
        .ok_or(CoreError::NotFound)?;
    if safe["version"] != row.version {
        return Err(CoreError::Conflict);
    }
    Ok(row.item())
}

// Like embedOne in the legacy implementation, run only after the note and
// receipt commit. Re-reading both before and after I/O avoids returning stale text.
async fn embed_one(
    state: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    safe: &Value,
) -> Result<()> {
    let config = state.service::<Config>()?;
    let store = state.store()?;
    let mut tx = store.read(ctx).await?;
    let providers = Providers::load(&mut tx, OWNER, &config).await?.measured(
        store,
        ctx,
        "workspace",
        "device_write_embed",
    );
    let Some(model) = providers.model() else {
        return Ok(());
    };
    let reader = Reader::owner(OWNER);
    let ids = [required(safe, "id", 100)?.to_owned()];
    let row = tx
        .memory_rows(
            &reader,
            Pool::Note,
            &Filter {
                all: true,
                ids: &ids,
                model: Some(model),
                ..Default::default()
            },
            1,
        )
        .await?
        .pop()
        .ok_or(CoreError::NotFound)?;
    drop(tx);
    if row.version != safe["version"] || row.fresh() {
        return Ok(());
    }
    validate_content(&row.title, &row.text())?;
    let version = providers.view()["embedding"]["version"]
        .as_i64()
        .unwrap_or_default();
    let attempt = Uuid::new_v4();
    let Some(vector) = providers
        .embed(&[row.embedding()])
        .await?
        .and_then(|mut batch| batch.pop())
    else {
        return Ok(());
    };
    let rows = [(row, vector)];
    let result =
        core_store::domains::memory::EmbeddingResult::new(attempt, &reader, version, &rows)?;
    store.register_result(ctx, fence, &result).await?;
    Ok(())
}

async fn execute(
    state: &AppState,
    ctx: &WorkspaceContext,
    live: &Live,
    req: &Request<'_>,
    receipt: &str,
    call: &Call,
) -> Result<Value> {
    let command = req.command.wire_name();
    let config = state.service::<Config>()?;
    let store = state.store()?;
    if command == "embed" {
        // Release the read before any provider I/O or reauthorization.
        let prior = store.read(ctx).await?.cli_command_receipt(req).await?;
        match prior {
            CommandReceipt::Committed(id) => return replay(store, ctx, req, &id).await,
            CommandReceipt::Denied => return Err(CoreError::Forbidden),
            CommandReceipt::Missing => {}
        }
    }
    let mut v = req.args.clone();
    let raw = string(&v, "project").trim();
    let all = v["all"] == true || raw == "all";
    let named = !matches!(raw, "" | "auto" | "all");
    let mut has_book = false;
    let mut project = if all || matches!(raw, "workspace" | "global") || v["scope"] == "workspace" {
        None
    } else if named {
        let key = core_domain::domains::library::projects::folder_key(raw)
            .ok_or_else(|| error(format!("无效的项目标识「{raw}」")))?;
        let (key, book) = store.read(ctx).await?.device_project(&key).await?;
        has_book = book;
        Some(key)
    } else {
        live.project.clone()
    };
    if command == "create" && project.as_deref() == Some("日常") {
        project = None;
    }
    v["project"] = json!(project);
    v["all"] = json!(all);
    if let Some(kind) = v["kind"].as_str() {
        let kind = kind.trim().to_owned();
        if matches!(
            kind.as_str(),
            "fact" | "decision" | "rule" | "lesson" | "observation"
        ) {
            v["kind"] = json!(kind);
        } else if let Some(obj) = v.as_object_mut() {
            obj.remove("kind");
        }
    }
    if matches!(command, "list" | "recall" | "embed") {
        let default = match command {
            "list" => 30,
            "embed" => 64,
            _ => {
                if v["kind"].is_string() || v["includeKb"] == true || named && !has_book {
                    8
                } else {
                    5
                }
            }
        };
        v["limit"] = json!(integer(&v["limit"], "limit")?.unwrap_or(default));
    }
    let filters = filter(&v);
    let scope = core_store::domains::memory::AgentScope {
        owner: OWNER,
        project: filters.project,
        others: !named && !filters.project_only,
        only: filters.project_only,
    };
    match command {
        "show" => {
            let key = v["id"]
                .as_str()
                .or_else(|| v["memoryId"].as_str())
                .unwrap_or_default()
                .trim();
            return agent::open(&mut store.read(ctx).await?, &scope, key, &config).await;
        }
        "list" => {
            let (rows, total) = store
                .read(ctx)
                .await?
                .device_memory_list(&filters, string(&v, "status").trim(), limit(&v, 30, 200))
                .await?;
            return Ok(wire::list(&config.zone, rows, total, filters.project));
        }
        "recall" => {
            let q = string(&v, "query").trim();
            if q.is_empty() {
                return Err(error("用法: nex find <问题>"));
            }
            if filters.kind.is_none()
                && v["includeKb"] != true
                && (!named || has_book)
                && (!filters.project_only || filters.project.is_some())
            {
                return agent::find(store, ctx, &config, &scope, &v).await;
            }
            let result = lookup(store, ctx, None, &config, "items/recall", &v).await?;
            return Ok(wire::recall(
                &config.zone,
                result,
                q,
                filters.project,
                filters.all,
            ));
        }
        "status" => {
            let providers = Providers::load(&mut store.read(ctx).await?, OWNER, &config).await?;
            let summary = Search {
                store,
                ctx,
                reader: Reader::owner(OWNER),
                providers: &providers,
            }
            .status()
            .await?;
            return Ok(wire::status(summary));
        }
        "delete" | "forget" | "create" | "update" | "embed" => {}
        _ => return Err(CoreError::Invalid),
    }
    if req.command.read_only() || receipt.is_empty() {
        return Err(CoreError::Invalid);
    }
    if !matches!(command, "create" | "embed") {
        v["id"] = json!(device_id(&v));
        if string(&v, "id").is_empty() {
            return Err(error(
                "用法: nex memory save <标识> --text <新内容> [--supersede]",
            ));
        }
    }
    if matches!(command, "create" | "update") {
        if !v["content"].is_string() {
            if let Some(body) = v["body"].as_str().or_else(|| v["text"].as_str()) {
                v["content"] = json!(body);
            } else if let Some(obj) = v.as_object_mut() {
                obj.remove("content");
            }
        }
        if command == "create" && string(&v, "content").trim().is_empty() {
            return Err(error(
                "用法: nex memory save --text <内容> 或 --file <路径>",
            ));
        }
        if let Some(tags) = v["tags"].as_str() {
            v["tags"] = json!(
                tags.split(|c: char| c.is_whitespace() || matches!(c, ',' | '，'))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            );
        }
        v["sourceKind"] = json!("cli");
        v["sourceRef"] = json!(req.key);
        if command == "create" {
            v["scope"] = json!(if project.is_some() {
                "project"
            } else {
                "workspace"
            });
        }
        if command == "update" {
            let version = integer(
                if v["expectedVersion"].is_null() {
                    &v["version"]
                } else {
                    &v["expectedVersion"]
                },
                "version",
            )?;
            if let Some(n) = version {
                v["expectedVersion"] = json!(n);
            } else if let Some(obj) = v.as_object_mut() {
                obj.remove("expectedVersion");
            }
        }
    }
    if matches!(command, "delete" | "forget") {
        let (id, version) = req.approved().ok_or(CoreError::Forbidden)?;
        if string(&v, "id") != id {
            return Err(CoreError::Forbidden);
        }
        v["expectedVersion"] = json!(version);
    }
    let prepared = if command == "embed" {
        let providers = Providers::load(&mut store.read(ctx).await?, OWNER, &config)
            .await?
            .measured(store, ctx, "workspace", "device_embed");
        Some(
            Search {
                store,
                ctx,
                reader: Reader::owner(OWNER),
                providers: &providers,
            }
            .prepare_embeddings(
                Pool::Note,
                v["limit"].as_i64().unwrap_or(64).clamp(0, 512) as usize,
            )
            .await?,
        )
    } else {
        None
    };
    let fence = ctx.claim(store, call).await?;
    let mut tx = store.write(ctx, &fence).await?;
    if let Some(prior) = tx.cli_accept_command(req, receipt).await? {
        drop(tx);
        return replay(store, ctx, req, &prior).await;
    }
    let response = if let Some(batch) = prepared {
        batch.save(&mut tx, &Reader::owner(OWNER)).await?
    } else {
        tx.device_note_write(command, &v, req.approved(), config.erasers.as_deref())
            .await?
    };
    let safe = tx
        .record_memory_command(receipt, &req.key, command, &response)
        .await?;
    tx.commit().await?;
    if matches!(command, "create" | "update") {
        if (v["syncEmbed"] == true || v["sync"] == true) && response["deduplicated"] != true {
            let _ = Providers::timeout(
                Duration::from_secs(10),
                embed_one(state, ctx, &fence, &safe),
            )
            .await;
        }
        // Same path on the first response and replay. A reply after a
        // concurrent deletion or supersession never contains earlier text.
        return replay(store, ctx, req, receipt).await;
    }
    wire::write_answer(command, response)
}
