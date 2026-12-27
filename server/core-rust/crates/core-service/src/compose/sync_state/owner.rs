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

fn approval(tool: &str) -> String {
    let verb = match tool {
        "plan.propose" => return "方案已整理好，可以开始吗？".into(),
        "bash" | "shell" | "device.exec" => "执行终端命令",
        "apply_patch" => "修改文件",
        "edit" => "编辑文件",
        "write" => "写入文件",
        "read" => "读取文件",
        "permissions" => "额外权限",
        "device.read" => "读取设备文件",
        "device.list" => "查看设备目录",
        "device.computer" => "操作电脑界面",
        "device.phone" => "操作安卓手机",
        "connector.call" => "调用连接器",
        "agent.delegate" => "联系其他助手",
        "agent.create" => "创建新的助手",
        "agent.update" => "修改助手资料",
        "memory.write" => "写入长期记忆",
        "memory.forget" => "清理相关记忆",
        "secret.delete" => "删除密钥",
        "user.avatar" => "修改账号头像",
        _ => return "有一项操作待你批准".into(),
    };
    format!("需要{verb}，允许吗？")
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
    let (phase, rank, preview) = match (kind, state) {
        ("approval", _) => ("needs_you", 10, approval(state)),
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
    json!({"key":format!("bot:{}:{kind}:{}",field("bot_id"),field("id")),
        "phase":phase,"rank":rank,"title":title,"preview":preview,"since":r["since"],"source":"bot","botId":r["bot_id"]})
}
