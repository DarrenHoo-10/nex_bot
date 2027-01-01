use super::*;
use core_domain::domains::{todos, vault::Masks};

pub(super) async fn fields(
    tx: &mut PgRead,
    selection: &sync::Selection,
    live: &Live,
) -> Result<Value> {
    let today = todos::today(std::time::SystemTime::now())?;
    let avatar = avatar(tx.state_avatar().await?, &live.workspace);
    let masks = selection
        .rows
        .masks
        .get_or_try_init(|| tx.vault_masks(&live.vault))
        .await?;
    let mut items = tx
        .state_activity(sync::now_ms())
        .await?
        .into_iter()
        .map(|r| activity(&r, masks))
        .collect::<Vec<_>>();
    items.sort_by(|a, b| {
        a["rank"]
            .as_i64()
            .cmp(&b["rank"].as_i64())
            .then_with(|| b["since"].as_i64().cmp(&a["since"].as_i64()))
            .then_with(|| a["key"].as_str().cmp(&b["key"].as_str()))
    });
    Ok(
        json!({"todoSummary":tx.todo_summary(&today).await?,"userAvatar":avatar,"activityItems":items}),
    )
}

fn avatar(row: Option<(Value, i64)>, core: &str) -> Value {
    let presets = ["shades", "cap", "hoops", "beanie", "breeze", "beat"];
    let (stored, version) = row.unwrap_or_default();
    let kind = stored["kind"].as_str().unwrap_or("");
    let id = stored["id"].as_str().unwrap_or("");
    let old: &[&str] = match kind {
        "plush" => &["blue", "green", "apricot", "iris", "petal", "slate"],
        "preset" => &[
            "star", "knot", "orbit", "bloom", "heart", "chrome", "fox", "frog", "shiba", "cat",
            "bunny", "bear",
        ],
        _ => &[],
    };
    let appearance = if (kind == "custom"
        && (8..=64).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')))
        || kind == "preset" && presets.contains(&id)
    {
        json!({"kind":kind,"id":id})
    } else {
        let hash = core
            .encode_utf16()
            .fold(0u32, |n, u| n.wrapping_mul(31).wrapping_add(u.into()));
        let index = old.iter().position(|&v| id == v).unwrap_or(hash as usize);
        json!({"kind":"preset","id":presets[index%presets.len()]})
    };
    json!({"appearance":appearance,"version":version,"animated":true})
}

fn activity(r: &Value, masks: &Masks) -> Value {
    let field = |k: &str| r[k].as_str().unwrap_or_default();
    let state = field("state");
    let kind = field("kind");
    let content = field("content");
    let title = clean(masks, &r["name"], false);
    let subject = if r["title"].is_null() {
        json!(
            content
                .strip_prefix("定时任务「")
                .and_then(|s| s.split_once('」'))
                .map(|(s, _)| s)
        )
    } else {
        r["title"].clone()
    };
    let title = report_title(
        masks,
        if title.is_empty() { "助手" } else { &title },
        &subject,
    );
    let mut request: Option<Value> = None;
    let (phase, rank, preview) = match (kind, state) {
        ("approval", _) => {
            let assessed = core_domain::domains::sync_push::preview::assess_bot_approval(
                masks,
                state,
                field("arguments_json"),
                field("authorization_snapshot_json"),
                r["device_name"].as_str(),
            );
            let mut req = json!({
                "id": field("id"),
                "kind": assessed.kind,
                "quick": assessed.quick,
                "command": assessed.command,
            });
            let arg_hash = field("argument_hash");
            if !arg_hash.is_empty() {
                req["hash"] = json!(arg_hash);
            }
            request = Some(req);
            ("needs_you", 10, assessed.preview)
        }
        ("job", "paused") => ("error", 0, "任务已暂停，等待恢复".to_owned()),
        ("job", "needs_reconciliation") => ("error", 0, "任务需要核对后继续".to_owned()),
        ("job", _) => ("working", 30, String::new()),
        (_, "failed" | "blocked" | "error") => (
            "error",
            0,
            report_text(masks, content, false, Some(state), true),
        ),
        (_, "question") => (
            "asked",
            15,
            report_text(masks, content, true, Some(state), false),
        ),
        _ => {
            let text = report_text(masks, content, false, Some(state), false);
            (
                "done",
                20,
                if text.is_empty() {
                    "查看最新回复".into()
                } else {
                    text
                },
            )
        }
    };
    let mut item = json!({"key":format!("bot:{}:{kind}:{}",field("bot_id"),field("id")),
        "phase":phase,"rank":rank,"title":title,"preview":preview,"since":r["since"],"source":"bot","botId":r["bot_id"]});
    if let Some(req) = request {
        item["request"] = req;
    }
    item
}
