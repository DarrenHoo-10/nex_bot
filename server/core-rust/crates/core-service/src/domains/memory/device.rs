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
            let args = req.args;
            let key = args["id"]
                .as_str()
                .or_else(|| args["memoryId"].as_str())
                .ok_or(CoreError::Invalid)?
                .trim();
            let key = key
                .strip_prefix("memory:")
                .or_else(|| key.strip_prefix("note:"))
                .unwrap_or(key);
            let mut tx = self.0.store()?.read(ctx).await?;
            let row = tx
                .memory_rows(
                    &Reader::owner(OWNER),
                    Pool::Note,
                    &Filter {
                        all: true,
                        metadata_only: true,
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
            Ok(Preview {
                id: row.id,
                version: row.version,
                summary: row.title,
                detail: String::new(),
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
    let data = tx
        .memory_command_result(receipt, &req.key, req.command.wire_name())
        .await?;
    Ok(json!({"ok":true,"text":data.to_string(),"data":data}))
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
    let mut v = req.args.clone();
    let named = !matches!(string(&v, "project").trim(), "" | "all" | "auto");
    if matches!(string(&v, "project"), "" | "auto") && v["all"] != true && v["scope"] != "workspace"
    {
        v["project"] = json!(live.project);
    }
    if !v["id"].is_string() && v["memoryId"].is_string() {
        v["id"] = v["memoryId"].clone();
    }
    if let Some(key) = v["id"].as_str() {
        v["id"] = json!(key.trim());
    }
    let filters = filter(&v);
    let scope = core_store::domains::memory::AgentScope {
        owner: OWNER,
        project: filters.project,
        others: !named && !filters.project_only,
        only: filters.project_only,
    };
    if command == "show" {
        let key = v["source"]
            .as_str()
            .or_else(|| v["open"].as_str())
            .unwrap_or_else(|| string(&v, "id"));
        return agent::open(&mut store.read(ctx).await?, &scope, key, &config).await;
    }
    if command == "recall" && filters.kind.is_none() && v["includeKb"] != true {
        return agent::find(store, ctx, &config, &scope, &v).await;
    }
    if let Some(raw) = v["id"].as_str() {
        v["id"] = json!(
            raw.strip_prefix("memory:")
                .or_else(|| raw.strip_prefix("note:"))
                .unwrap_or(raw)
        );
    }
    if command == "update" {
        if let Some(input) = v
            .get("expectedVersion")
            .filter(|v| !v.is_null())
            .or_else(|| v.get("version"))
            .filter(|v| !v.is_null() && *v != "")
        {
            let number = input
                .as_f64()
                .or_else(|| input.as_str()?.trim().parse().ok())
                .filter(|n| n.fract() == 0. && n.abs() <= 9007199254740991.)
                .ok_or_else(|| error("参数 version 必须为整数"))?;
            v["expectedVersion"] = json!(number as i64);
        } else if let Some(obj) = v.as_object_mut() {
            obj.remove("expectedVersion");
        }
    }
    let data = match command {
        "list" => {
            let f = filter(&v);
            let n = limit(&v, 30, 500) as usize;
            let mut tx = store.read(ctx).await?;
            let total = tx
                .memory_counts(&Reader::owner(OWNER), Pool::Note, &f)
                .await?["active"]
                .as_u64()
                .unwrap_or_default();
            let rows = tx
                .memory_rows(&Reader::owner(OWNER), Pool::Note, &f, n as i64)
                .await?;
            json!({"items":rows.iter().map(Row::item).collect::<Vec<_>>(),"total":total,"truncated":total>n as u64,"projectKey":f.project})
        }
        "recall" => lookup(store, ctx, None, &config, &format!("items/{command}"), &v).await?,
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
        "delete" | "forget" | "create" | "update" | "embed" => {
            if !v["content"].is_string() && (v["body"].is_string() || v["text"].is_string()) {
                v["content"] = v.get("body").unwrap_or(&v["text"]).clone();
            }
            if !matches!(command, "create" | "embed") {
                v["id"] = json!(required(&v, "id", 110)?.trim_start_matches("note:"));
            }
            if command == "create" {
                v["sourceKind"] = json!("cli");
                v["sourceRef"] = json!(req.key);
            }
            if matches!(command, "delete" | "forget") {
                let (id, version) = req.approved().ok_or(CoreError::Forbidden)?;
                if string(&v, "id") != id {
                    return Err(CoreError::Forbidden);
                }
                v["expectedVersion"] = json!(version);
            }
            if req.command.read_only() || receipt.is_empty() {
                return Err(CoreError::Invalid);
            }
            let prepared = if command == "embed" {
                let providers =
                    Providers::load(&mut store.read(ctx).await?, OWNER, &config).await?;
                Some(
                    Search {
                        store,
                        ctx,
                        reader: Reader::owner(OWNER),
                        providers: &providers,
                    }
                    .prepare_embeddings(Pool::Note, limit(&v, 64, 512) as usize)
                    .await?,
                )
            } else {
                None
            };
            let fence = ctx.claim(store, call).await?;
            let mut tx = store.write(ctx, &fence).await?;
            tx.lock_workflow().await?;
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
            safe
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
