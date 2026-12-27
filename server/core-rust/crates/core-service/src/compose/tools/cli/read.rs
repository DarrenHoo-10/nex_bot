//! A broker read is limited to one session and its current group assignment.
use super::{args, dispatch, *};
use core_domain::domains::{cli_sessions::session_key, vault::Masks};
use core_store::{Store, WriteTx, domains::groups::ToolPermission};
use core_wire::public::CliErrorCode;
use regex::Regex;
use std::sync::LazyLock;

pub(super) fn handle<'a>(
    services: &'a Services,
    op: &'a Operation,
    call: &'a Call,
) -> Pending<'a, Dispatch> {
    Box::pin(async move {
        Ok(match read(services, op, call).await {
            Ok(v) => dispatch::ok_dispatch(&op.call_id, v),
            Err(e) => dispatch::error_to_dispatch(&op.call_id, e),
        })
    })
}

async fn scope(
    services: &Services,
    tx: &mut PgWrite,
    op: &Operation,
    args: &Value,
    key: &str,
    proof: Option<&VerifiedFinance>,
) -> Result<Option<String>> {
    if let Some(p) = proof {
        p.proof.recheck(tx).await?;
    }
    tx.lock_workflow().await?;
    let stored = tx.operation(&op.call_id).await?;
    let device = session_key(key).ok_or(CoreError::Invalid)?.0;
    if stored.task != op.task
        || stored.action != "cli.read"
        || stored.args != op.args
        || stored.hash != op.hash
        || stored.version != op.version
        || stored.target != device
        || op.target != device
    {
        return Err(CoreError::Forbidden);
    }
    let port = services.workspace.bridge();
    let info = tx
        .team_bot_call_info(&port, &op.call_id, proof.map(|p| &p.facts))
        .await?;
    if let ToolPermission::ConsentRequired(reason) = tx
        .check_group_tool(&port, &info.task_id, "cli.read", args)
        .await?
    {
        return Err(args::invalid(reason));
    }
    if !tx
        .cli_list(Some(key))
        .await?
        .iter()
        .any(|s| s["deviceId"] == device && s["hidden"] != true && s["archived"] != true)
    {
        return Err(CoreError::Cli {
            code: CliErrorCode::NotFound,
            message: "会话不存在".into(),
        });
    }
    Ok(info.group_id)
}

async fn read(services: &Services, op: &Operation, call: &Call) -> Result<Value> {
    let args = Value::Object(op.args.clone());
    args::validate_cli_tool_args("cli.read", &args)?;
    let key = args["key"].as_str().ok_or(CoreError::Invalid)?;
    let proof = finance_proof(services, op, call).await?;
    let fence = services.job.claim(&services.store, call).await?;
    let mut tx = services.store.write(&services.job, &fence).await?;
    let group = scope(services, &mut tx, op, &args, key, proof.as_ref()).await?;
    tx.commit().await?;

    // D25 uses the live query lane and falls back to its current cached page
    // while offline. Hold no transaction or workflow lock during that wait.
    let page = services
        .hub
        .bot_items(key, args["before"].as_str(), call)
        .await?;
    call.check()?;
    if finance_proof(services, op, call).await? != proof {
        return Err(CoreError::Forbidden);
    }
    let mut tx = services.store.write(&services.job, &fence).await?;
    if scope(services, &mut tx, op, &args, key, proof.as_ref()).await? != group {
        return Err(CoreError::Forbidden);
    }
    let masks = tx.vault_masks(&services.workspace.vault).await?;
    tx.commit().await?;
    view(&page, group.is_some(), &masks)
}

fn group_text(text: &str) -> String {
    static PASTE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"</?pasted_content(?:\s+id="[^"<>\n]*")?\s*>"#).unwrap());
    static MEMORY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s)^\s*<nexbot-memory-context\b[^>]*>.*?(?:</nexbot-memory-context>\s*|$)")
            .unwrap()
    });
    let raw = PASTE.replace_all(text, "");
    let text = if raw.len() != text.len() {
        raw.trim()
    } else {
        raw.as_ref()
    };
    MEMORY.replace(text, "").into_owned()
}

fn cut(masks: &Masks, text: &str, limit: usize, shortened: &mut bool) -> String {
    // Mask complete values before cutting so a key spanning the boundary
    // cannot be disclosed as a prefix. Legacy limits count UTF-16 units.
    let mut text = masks.redact(text);
    let mut units = 0;
    for (i, ch) in text.char_indices() {
        units += ch.len_utf16();
        if units > limit {
            text.truncate(i);
            *shortened = true;
            break;
        }
    }
    text
}

fn view(page: &Value, group: bool, masks: &Masks) -> Result<Value> {
    let rows = page["items"].as_array().ok_or(CoreError::Invalid)?;
    let mut items = Vec::new();
    let mut left = 24_000usize;
    let mut dropped = false;
    for row in rows.iter().rev() {
        let kind = row["kind"].as_str().ok_or(CoreError::Invalid)?;
        if kind == "thinking" {
            continue;
        }
        let id = row["id"].as_str().ok_or(CoreError::Invalid)?;
        let mut entry = json!({"id":id,"kind":kind});
        let mut truncated = false;
        match kind {
            "turn" => entry["phase"] = json!(row["phase"].as_str().ok_or(CoreError::Invalid)?),
            "tool" => {
                entry["name"] = json!(row["name"].as_str().ok_or(CoreError::Invalid)?);
                entry["status"] = json!(row["status"].as_str().ok_or(CoreError::Invalid)?);
                entry["input"] = json!(cut(
                    masks,
                    row["input"].as_str().ok_or(CoreError::Invalid)?,
                    400,
                    &mut truncated
                ));
                if let Some(output) = row["output"].as_str().filter(|s| !s.is_empty()) {
                    entry["output"] = json!(cut(masks, output, 400, &mut truncated));
                }
            }
            "assistant" | "user" | "notice" => {
                let mut text = row["text"].as_str().ok_or(CoreError::Invalid)?;
                let clean;
                if group && kind == "user" {
                    clean = group_text(text);
                    text = &clean;
                }
                entry["text"] = json!(cut(masks, text, 2000, &mut truncated));
                if kind == "notice" {
                    entry["level"] = json!(row["level"].as_str().ok_or(CoreError::Invalid)?);
                }
            }
            _ => return Err(CoreError::Invalid),
        }
        if truncated {
            entry["truncated"] = json!(true);
        }
        let size = entry.to_string().encode_utf16().count();
        if size > left {
            dropped = true;
            break;
        }
        left -= size;
        items.push(entry);
    }
    items.reverse();
    let more = dropped || page["more"] == true;
    let mut result = json!({"more":more});
    if more && let Some(first) = items.first().or_else(|| rows.first()) {
        result["before"] = first["id"].clone();
    }
    if dropped {
        result["truncated"] = json!(true);
    }
    result["items"] = Value::Array(items);
    Ok(result)
}
