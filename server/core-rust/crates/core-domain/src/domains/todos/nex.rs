use super::*;
use crate::{
    domains::{
        cli_environment::{
            calls::{Live, Reply, Request},
            parse_key,
        },
        external_bots::prefix,
    },
    ports::Call,
};
use serde_json::{Value, json};

/// D24 performs the live lookup before invoking the provider and repeats
/// it before returning any data. Reject a mismatched link at this boundary too.
pub fn authorize(
    ctx: &WorkspaceContext,
    live: &Live,
    req: &Request<'_>,
    call: &Call,
) -> Result<()> {
    call.check()?;
    let (dev, _, _) = parse_key(&req.key)?;
    if !(matches!(ctx.principal(),Principal::Device(id) if id==dev)
        || matches!(ctx.principal(), Principal::Job(_)))
        || !req.allowed()
        || !live.allows(&req.key, live.socket)
    {
        return Err(CoreError::Forbidden);
    }
    Ok(())
}
pub fn reply(text: Option<String>, data: Option<Value>) -> Reply {
    Reply {
        text,
        data,
        error: None,
        undelivered: None,
    }
}
fn field<'a>(item: &'a Value, key: &str) -> &'a str {
    item[key].as_str().unwrap_or("")
}
fn clip(text: &str, n: usize) -> String {
    if text.encode_utf16().count() <= n {
        text.to_owned()
    } else {
        format!("{}…", prefix(text, n - 1).trim_end())
    }
}
fn label(status: &str) -> &'static str {
    match status {
        "todo" => "待处理",
        "running" => "执行中",
        "review" => "待确认",
        "done" => "已完成",
        _ => "逾期",
    }
}
pub struct Filter<'a> {
    pub status: String,
    pub date: String,
    pub owner: &'a str,
    pub query: &'a str,
    pub limit: i64,
}
impl<'a> Filter<'a> {
    pub fn parse(args: &'a Value) -> Result<Self> {
        let mut status = field(args, "status").trim().to_lowercase();
        if status.is_empty() {
            status = "open".into()
        }
        if !matches!(
            status.as_str(),
            "open" | "all" | "todo" | "running" | "review" | "done"
        ) {
            return Err(invalid(
                "状态无效，可选：open、all、todo、running、review、done",
            ));
        }
        let when = field(args, "date").trim().to_lowercase();
        if !matches!(when.as_str(), "" | "today" | "overdue" | "undated")
            && super::commands::date(&json!(when)).is_err()
        {
            return Err(invalid(
                "日期筛选无效，请使用 YYYY-MM-DD、today、overdue 或 undated",
            ));
        }
        let limit = match args.get("limit") {
            None => 50,
            Some(v) => v
                .as_f64()
                .or_else(|| v.as_str()?.trim().parse().ok())
                .filter(|n| n.is_finite() && n.fract() == 0.0 && *n >= 1.0)
                .ok_or_else(|| invalid("--limit 须为正整数"))?
                .min(200.0) as i64,
        };
        Ok(Self {
            status,
            date: when,
            owner: field(args, "owner").trim(),
            query: field(args, "query").trim(),
            limit,
        })
    }
}
fn progress(item: &Value) -> (usize, usize) {
    let steps = item["steps"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    (
        steps.iter().filter(|s| s["done"] == true).count(),
        steps.len(),
    )
}
pub fn list(f: &Filter<'_>, today: &str, stats: Value, mut shown: Vec<Value>) -> Reply {
    let counts = &stats["counts"];
    let n = |key: &str| counts[key].as_i64().unwrap_or(0);
    let (open, done) = (n("open"), n("done"));
    let total = open + done;
    let matched = stats["filtered"].as_u64().unwrap_or(0) as usize;
    let truncated = matched > shown.len();
    let text = if total == 0 {
        "暂无待办。".into()
    } else if shown.is_empty() {
        if f.status == "open"
            && f.owner.is_empty()
            && f.date.is_empty()
            && f.query.is_empty()
            && done > 0
        {
            format!(
                "暂无未完成待办（另有 {done} 条已完成，可用 nex todo list --status all 查看）。"
            )
        } else {
            format!("没有符合条件的待办（当前共 {total} 条，未完成 {open} 条）。")
        }
    } else {
        let summary = ["todo", "running", "review", "done", "overdue"]
            .into_iter()
            .filter(|k| n(k) > 0)
            .map(|k| format!("{} {}", label(k), n(k)))
            .collect::<Vec<_>>()
            .join("、");
        let mut lines = vec![format!(
            "待办（未完成 {open} / 共 {total}，今日 {today}；{summary}）"
        )];
        for item in &mut shown {
            let (completed, steps) = progress(item);
            let date = match field(item, "date") {
                "" => "无日期".into(),
                s if item["overdue"] == true => format!("逾期 {s}"),
                s => s.to_owned(),
            };
            let mut line = format!(
                "- [{}][{}][{date}][{}] {}  {}",
                label(field(item, "status")),
                field(item, "priority"),
                field(item, "ownerName"),
                field(item, "id"),
                field(item, "title")
            );
            if steps > 0 {
                line.push_str(&format!("  (步骤 {completed}/{steps})"))
            }
            if let Some(files) = item["attachments"].as_array().filter(|v| !v.is_empty()) {
                line.push_str(&format!("  (附件 {})", files.len()))
            }
            lines.push(line);
            let desc = field(item, "description")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if !desc.is_empty() {
                lines.push(format!("  备注：{}", clip(&desc, 100)))
            }
            item["result"] = json!(clip(field(item, "result"), 1000));
            item["stepsDone"] = json!(completed);
            item["stepsTotal"] = json!(steps);
            if let Some(obj) = item.as_object_mut() {
                obj.remove("log");
                obj.remove("attachments");
            }
        }
        if truncated {
            lines.push(format!(
                "（仅显示前 {} 条，共匹配 {matched} 条，可加 --limit 或筛选条件）",
                shown.len()
            ))
        }
        if f.status == "open" && done > 0 {
            lines.push(format!("（另有 {done} 条已完成待办，可用 --status all 查看；查看单条详情请用 nex todo show <id>）"))
        } else {
            lines.push("（查看单条详情请用 nex todo show <id>）".into())
        }
        clip(&lines.join("\n"), 256 * 1024)
    };
    reply(
        Some(text),
        Some(
            json!({"today":today,"total":total,"filtered":matched,"truncated":truncated,"counts":counts,"items":shown}),
        ),
    )
}
pub fn show(today: &str, mut item: Value, channel: Option<(Value, String)>) -> Reply {
    let date = match field(&item, "date") {
        "" => "无日期".into(),
        d if item["overdue"] == true => format!("{d}（已逾期）"),
        d => d.to_owned(),
    };
    let mut lines = vec![
        format!("待办：{}", field(&item, "title")),
        format!("ID：{}  版本：v{}", field(&item, "id"), item["version"]),
        format!(
            "状态：{}（{}）  优先级：{}",
            label(field(&item, "status")),
            field(&item, "status"),
            field(&item, "priority")
        ),
        format!(
            "日期：{date}  负责人：{}（{}）",
            field(&item, "ownerName"),
            field(&item, "owner")
        ),
    ];
    if let Some((body, hint)) = channel {
        item["sourceChannel"] = body;
        lines.push(hint)
    }
    if let Some(task) = item["taskId"].as_str() {
        let status = item["taskStatus"]
            .as_str()
            .map(|v| format!("（{v}）"))
            .unwrap_or_default();
        lines.push(format!("关联任务：{task}{status}"))
    }
    let desc = field(&item, "description").trim();
    if !desc.is_empty() {
        lines.extend(["详情：".into(), desc.into()])
    }
    if let Some(steps) = item["steps"].as_array().filter(|v| !v.is_empty()) {
        let (done, n) = progress(&item);
        lines.push(format!("步骤（{done}/{n}）："));
        for s in steps {
            lines.push(format!(
                "  [{}] {}",
                if s["done"] == true { "x" } else { " " },
                field(s, "text")
            ))
        }
    }
    if let Some(files) = item["attachments"].as_array().filter(|v| !v.is_empty()) {
        lines.push(format!("附件（{}）：", files.len()));
        for file in files {
            lines.push(format!(
                "  - {}（{}，attachmentId: {}）",
                field(file, "name"),
                field(file, "mime"),
                field(file, "id")
            ))
        }
    }
    let result = field(&item, "result").trim();
    if !result.is_empty() {
        lines.extend(["执行结果：".into(), result.into()])
    }
    if let Some(log) = item["log"].as_array().filter(|v| !v.is_empty()) {
        lines.push("最近记录：".into());
        for entry in log.iter().take(20).filter_map(Value::as_str) {
            lines.push(format!("  - {entry}"))
        }
    }
    reply(
        Some(clip(&lines.join("\n"), 256 * 1024)),
        Some(json!({"today":today,"item":item})),
    )
}
pub fn linux_command(origin: &str, code: &str) -> Result<String> {
    let url = url::Url::parse(origin).map_err(|_| CoreError::Invalid)?;
    if !matches!(url.scheme(), "http" | "https")
        || code.is_empty()
        || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(CoreError::Invalid);
    }
    let origin = url.origin().ascii_serialization().replace('\'', "'\\''");
    Ok(format!(
        "curl -fsSL '{origin}/api/client/linux/install.sh' | sh -s -- --code {code}"
    ))
}
