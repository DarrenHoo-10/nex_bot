use super::*;
use crate::{
    domains::{
        cli_environment::{
            calls::{Live, Preview, Reply, Request},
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
pub enum DateInput<'a> {
    Today,
    Undated,
    Exact(&'a str),
}
impl<'a> DateInput<'a> {
    pub fn parse(v: &'a Value) -> Result<Self> {
        let bad = || invalid("截止日期无效，请使用 YYYY-MM-DD、today 或 undated");
        if v.is_null() {
            return Ok(Self::Undated);
        }
        let s = v.as_str().ok_or_else(bad)?.trim();
        if s.is_empty() {
            return Err(bad());
        }
        if s.eq_ignore_ascii_case("today") {
            return Ok(Self::Today);
        }
        if s.eq_ignore_ascii_case("undated") {
            return Ok(Self::Undated);
        }
        super::commands::date(&json!(s)).map_err(|_| bad())?;
        Ok(Self::Exact(s))
    }
    pub fn resolve<'b>(&'b self, today: &'b str) -> (&'b str, bool) {
        match self {
            Self::Today => (today, false),
            Self::Undated => ("", true),
            Self::Exact(d) => (d, false),
        }
    }
}
fn parse_priority(v: &Value) -> Result<&'static str> {
    match v.as_str().map(str::trim) {
        Some("高") => Ok("高"),
        Some("普通") => Ok("普通"),
        Some("低") => Ok("低"),
        _ => Err(invalid("优先级无效")),
    }
}
fn parse_status(v: &Value) -> Result<&'static str> {
    let lower = v
        .as_str()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    match lower.as_str() {
        "todo" => Ok("todo"),
        "running" => Ok("running"),
        "review" => Ok("review"),
        "done" => Ok("done"),
        _ => Err(invalid("状态无效，可选：todo、running、review、done")),
    }
}
fn parse_version(args: &Value) -> Result<Option<i64>> {
    let Some(value) = args
        .get("expectedVersion")
        .filter(|v| !v.is_null())
        .or_else(|| args.get("version"))
    else {
        return Ok(None);
    };
    if value.is_null() || value == "" {
        return Ok(None);
    }
    let safe_int = |n: f64| {
        (n.is_finite() && n.fract() == 0.0 && n.abs() <= 9007199254740991.0).then_some(n as i64)
    };
    let parsed = value.as_f64().and_then(safe_int).or_else(|| {
        let raw = value
            .as_str()?
            .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        if raw.is_empty() {
            return Some(0);
        }
        for (prefix, base) in [("0x", 16), ("0o", 8), ("0b", 2)] {
            if raw.get(..2).is_some_and(|p| p.eq_ignore_ascii_case(prefix)) {
                let digits = &raw[2..];
                if digits.starts_with(['+', '-']) {
                    return None;
                }
                let n = i64::from_str_radix(digits, base).ok()?;
                return (n <= 9007199254740991).then_some(n);
            }
        }
        safe_int(raw.parse().ok()?)
    });
    parsed
        .map(Some)
        .ok_or_else(|| invalid("参数 version 必须为整数"))
}
pub fn todo_id<'a>(args: &'a Value, usage: &'static str) -> Result<&'a str> {
    ["todoId", "id"]
        .iter()
        .find_map(|k| {
            args[*k]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 100)
        })
        .ok_or_else(|| invalid(usage))
}
pub struct CreateInput<'a> {
    pub title: &'a str,
    pub description: &'a str,
    pub priority: &'static str,
    pub date: Option<DateInput<'a>>,
    pub owner: &'a str,
    pub status: &'static str,
}
impl<'a> CreateInput<'a> {
    pub fn parse(args: &'a Value) -> Result<Self> {
        let raw_title = args
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                invalid(
                    "缺少待办标题，用法: nex todo create --title <标题> [--description <描述>|--file <正文文件>] [--priority 高|普通|低] [--date <YYYY-MM-DD>|today|undated] [--owner me|<助手名或ID>] [--status todo|running|review|done]",
                )
            })?;
        if raw_title.encode_utf16().count() > 120 {
            return Err(invalid("请输入有效内容（长度超出限制或为空）"));
        }
        let description = match args.get("description") {
            None => "",
            Some(v) => super::commands::optional(v, 4000)?,
        };
        let priority = match args.get("priority") {
            None => "普通",
            Some(v) => parse_priority(v)?,
        };
        let status = match args.get("status") {
            None => "todo",
            Some(v) => parse_status(v)?,
        };
        let owner = match args.get("owner") {
            None => "me",
            Some(v) => v
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| invalid("请选择可用的助手"))?,
        };
        let date = args.get("date").map(DateInput::parse).transpose()?;
        Ok(Self {
            title: raw_title,
            description,
            priority,
            date,
            owner,
            status,
        })
    }
}
pub struct UpdateInput<'a> {
    pub id: &'a str,
    pub title: Option<&'a str>,
    pub description: Option<&'a str>,
    pub priority: Option<&'static str>,
    pub date: Option<DateInput<'a>>,
    pub owner: Option<&'a str>,
    pub status: Option<&'static str>,
    pub expected_version: Option<i64>,
}
impl<'a> UpdateInput<'a> {
    pub fn parse(args: &'a Value) -> Result<Self> {
        let id = todo_id(
            args,
            "缺少待办 ID，用法: nex todo update <id> [--title <标题>] [--description <描述>|--file <正文文件>] [--priority 高|普通|低] [--date <YYYY-MM-DD>|today|undated] [--owner me|<助手名或ID>] [--status todo|running|review|done] [--version <v>]",
        )?;
        let title = args
            .get("title")
            .map(|v| super::commands::text(v, 120))
            .transpose()?;
        let description = args
            .get("description")
            .map(|v| super::commands::optional(v, 4000))
            .transpose()?;
        let priority = args.get("priority").map(parse_priority).transpose()?;
        let status = args.get("status").map(parse_status).transpose()?;
        let owner = args
            .get("owner")
            .map(|v| {
                v.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid("请选择可用的助手"))
            })
            .transpose()?;
        let date = args.get("date").map(DateInput::parse).transpose()?;
        let expected_version = parse_version(args)?;
        if title.is_none()
            && description.is_none()
            && priority.is_none()
            && status.is_none()
            && owner.is_none()
            && date.is_none()
        {
            return Err(invalid(
                "请至少指定一个要修改的字段（--title / --description / --file / --priority / --date / --owner / --status）",
            ));
        }
        Ok(Self {
            id,
            title,
            description,
            priority,
            date,
            owner,
            status,
            expected_version,
        })
    }
    pub fn status_only(&self) -> bool {
        self.status.is_some()
            && self.title.is_none()
            && self.description.is_none()
            && self.priority.is_none()
            && self.owner.is_none()
            && self.date.is_none()
    }
}
pub struct DoneInput<'a> {
    pub id: &'a str,
    pub expected_version: Option<i64>,
}
impl<'a> DoneInput<'a> {
    pub fn parse(args: &'a Value) -> Result<Self> {
        let id = todo_id(args, "缺少待办 ID，用法: nex todo done <id> [--version <v>]")?;
        let expected_version = parse_version(args)?;
        Ok(Self {
            id,
            expected_version,
        })
    }
}
pub struct DeleteInput<'a> {
    pub id: &'a str,
    pub expected_version: Option<i64>,
}
impl<'a> DeleteInput<'a> {
    pub fn parse(args: &'a Value) -> Result<Self> {
        let id = todo_id(
            args,
            "缺少待办 ID，用法: nex todo delete <id> [--version <v>]",
        )?;
        let expected_version = parse_version(args)?;
        Ok(Self {
            id,
            expected_version,
        })
    }
}
fn write_summary(verb: &str, item: &Value) -> String {
    let date = match field(item, "date") {
        "" => "无日期".into(),
        d if item["overdue"] == true => format!("{d}（已逾期）"),
        d => d.to_owned(),
    };
    let lines = [
        format!("{verb}：{}", field(item, "title")),
        format!("ID：{}  版本：v{}", field(item, "id"), item["version"]),
        format!(
            "状态：{}（{}）  优先级：{}",
            label(field(item, "status")),
            field(item, "status"),
            field(item, "priority")
        ),
        format!(
            "日期：{date}  负责人：{}（{}）",
            field(item, "ownerName"),
            field(item, "owner")
        ),
    ];
    clip(&lines.join("\n"), 256 * 1024)
}
pub fn created(today: &str, item: Value) -> Reply {
    let text = write_summary("已创建待办", &item);
    reply(Some(text), Some(json!({"today": today, "item": item})))
}
pub fn updated(today: &str, item: Value) -> Reply {
    let text = write_summary("已更新待办", &item);
    reply(Some(text), Some(json!({"today": today, "item": item})))
}
pub fn done(today: &str, item: Value, already_done: bool) -> Reply {
    let text = if already_done {
        format!(
            "待办已是已完成状态：{}（{}，v{}）",
            field(&item, "title"),
            field(&item, "id"),
            item["version"]
        )
    } else {
        format!(
            "已完成待办：{}（{}，v{}）",
            field(&item, "title"),
            field(&item, "id"),
            item["version"]
        )
    };
    reply(
        Some(clip(&text, 256 * 1024)),
        Some(json!({"today": today, "alreadyDone": already_done, "item": item})),
    )
}
pub fn deleted(id: &str, title: &str) -> Reply {
    reply(
        Some(clip(&format!("已删除待办：{title}（{id}）"), 256 * 1024)),
        Some(json!({"deleted": true, "id": id, "title": title})),
    )
}
pub fn delete_preview(item: &Value) -> Result<Preview> {
    let id = field(item, "id");
    let version = item["version"].as_i64().ok_or(CoreError::Internal)?;
    let title = field(item, "title");
    let date = match field(item, "date") {
        "" => "无日期",
        d => d,
    };
    Ok(Preview {
        snapshot: None,
        id: id.to_owned(),
        version,
        summary: format!("删除待办「{title}」"),
        detail: format!(
            "将删除待办 {id}（v{version}，状态 {}，优先级 {}，日期 {date}，负责人 {}）",
            label(field(item, "status")),
            field(item, "priority"),
            field(item, "ownerName"),
        ),
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_input_defaults_and_validation() {
        let minimal_json = json!({"title": "  上线检查  "});
        let minimal = CreateInput::parse(&minimal_json).expect("minimal");
        assert_eq!(minimal.title, "上线检查");
        assert_eq!(minimal.description, "");
        assert_eq!(minimal.priority, "普通");
        assert_eq!(minimal.owner, "me");
        assert_eq!(minimal.status, "todo");
        assert!(minimal.date.is_none());

        let full_json = json!({
            "title": "发布核心",
            "description": "检查迁移",
            "priority": "高",
            "date": "undated",
            "owner": "研发助手",
            "status": "review"
        });
        let full = CreateInput::parse(&full_json).expect("full");
        assert_eq!(full.priority, "高");
        assert_eq!(full.status, "review");
        assert_eq!(full.owner, "研发助手");
        assert_eq!(full.date.as_ref().unwrap().resolve("2026-12-29"), ("", true));

        let today_json = json!({"title": "a", "date": "TODAY"});
        let today = CreateInput::parse(&today_json).expect("today");
        assert_eq!(
            today.date.as_ref().unwrap().resolve("2026-12-29"),
            ("2026-12-29", false)
        );
        let null_json = json!({"title": "a", "date": null});
        let null_date = CreateInput::parse(&null_json).expect("null");
        assert_eq!(
            null_date.date.as_ref().unwrap().resolve("2026-12-29"),
            ("", true)
        );

        assert!(CreateInput::parse(&json!({})).is_err());
        assert!(CreateInput::parse(&json!({"title": "   "})).is_err());
        assert!(CreateInput::parse(&json!({"title": "a", "priority": "紧急"})).is_err());
        assert!(CreateInput::parse(&json!({"title": "a", "status": "open"})).is_err());
        assert!(CreateInput::parse(&json!({"title": "a", "date": "2026-02-29"})).is_err());
        assert!(CreateInput::parse(&json!({"title": "a", "date": ""})).is_err());
        assert!(CreateInput::parse(&json!({"title": "a", "owner": ""})).is_err());
    }

    #[test]
    fn update_done_delete_inputs_validate_required_fields() {
        assert!(UpdateInput::parse(&json!({"title": "x"})).is_err());
        assert!(UpdateInput::parse(&json!({"todoId": "t1"})).is_err());
        assert!(UpdateInput::parse(&json!({"todoId": "t1", "expectedVersion": 1})).is_err());
        assert!(UpdateInput::parse(&json!({"todoId": "t1", "title": "  "})).is_err());
        assert!(UpdateInput::parse(&json!({"todoId": "t1", "title": "ok", "version": "abc"})).is_err());

        let status_only_json = json!({"id": "t1", "status": "done", "version": "2"});
        let status_only = UpdateInput::parse(&status_only_json).expect("status only");
        assert_eq!(status_only.id, "t1");
        assert_eq!(status_only.status, Some("done"));
        assert_eq!(status_only.expected_version, Some(2));
        assert!(status_only.status_only());

        let clear_desc_json = json!({"todoId": "t1", "description": ""});
        let clear_desc = UpdateInput::parse(&clear_desc_json).expect("clear desc");
        assert_eq!(clear_desc.description, Some(""));
        assert!(!clear_desc.status_only());

        assert!(DoneInput::parse(&json!({})).is_err());
        let done_json = json!({"todoId": "t1", "expectedVersion": 3});
        let done_in = DoneInput::parse(&done_json).unwrap();
        assert_eq!(done_in.id, "t1");
        assert_eq!(done_in.expected_version, Some(3));

        assert!(DeleteInput::parse(&json!({})).is_err());
        let del_json = json!({"id": "t1", "version": 4});
        let del_in = DeleteInput::parse(&del_json).unwrap();
        assert_eq!(del_in.id, "t1");
        assert_eq!(del_in.expected_version, Some(4));

        let preview = delete_preview(&json!({
            "id": "t1",
            "title": "清理旧缓存",
            "version": 4,
            "status": "todo",
            "priority": "高",
            "date": "2026-12-29",
            "ownerName": "我"
        }))
        .expect("preview");
        assert_eq!(preview.id, "t1");
        assert_eq!(preview.version, 4);
        assert_eq!(preview.summary, "删除待办「清理旧缓存」");
        assert!(preview.detail.contains("待处理"));
    }
}
