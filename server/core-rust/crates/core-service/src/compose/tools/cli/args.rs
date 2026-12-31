//! Argument validation, path normalization and dispatch target resolution for
//! `cli.*` broker tools, matching legacy `tool-args.ts`, `bot-links.ts` and
//! `shared/cli-dispatch.ts`.
use core_domain::{
    CoreError, Result,
    domains::{
        cli_sessions::{ENGINES, device_id, session_key},
        teams::{ENGINES as TEAM_ENGINES, valid_effort, valid_model},
    },
    legacy_digest::hash,
};
use core_wire::public::CliErrorCode;
use serde_json::{Value, json};
use std::collections::HashSet;

pub const LIST_MAX: usize = 40;
pub const MAX_SEND_TEXT: usize = 32 * 1024;
pub const DISPATCH_TITLE_MAX: usize = 40;
pub const DISPATCH_DONE_WHEN_MAX: usize = 6;
pub const DISPATCH_DONE_WHEN_ITEM_MAX: usize = 200;
pub const MAX_CLI_ATTACHMENTS: usize = 5;
pub const REVIEW_QUESTION_MAX: usize = 1000;
pub const BOT_TEAM_ROLES_MAX: usize = 6;
pub const BOT_TEAM_LEAD_ROLE: &str = "把关";
pub const AUTOMATION_PAUSED_ERROR: &str = "用户已暂停所有自动派活，请等用户恢复";
pub const DISPATCH_PERMISSIONS: &str = "full";

pub fn invalid(msg: impl Into<String>) -> CoreError {
    CoreError::Cli {
        code: CliErrorCode::Invalid,
        message: msg.into().into(),
    }
}

pub fn cli_error_text(code: CliErrorCode) -> &'static str {
    match code {
        CliErrorCode::Disabled => "Agent 会话已关闭",
        CliErrorCode::Paused => "本机控制已暂停",
        CliErrorCode::HcUnavailable => "终端组件不可用",
        CliErrorCode::HcVersion => "终端组件版本不符",
        CliErrorCode::CliMissing => "找不到所选运行工具",
        CliErrorCode::CwdMissing => "工作目录不存在",
        CliErrorCode::NotFound => "会话不存在",
        CliErrorCode::NotInTerminal => "会话正在电脑其他窗口打开，关闭后可继续",
        CliErrorCode::Stopped => "会话已停止",
        CliErrorCode::OpenElsewhere => "这个会话正在电脑上运行",
        CliErrorCode::ReadOnly => "只看，不能输入",
        CliErrorCode::TooLarge => "内容太长",
        CliErrorCode::Invalid => "参数不合法",
        CliErrorCode::Busy => "上一个操作还没完成",
        CliErrorCode::TurnChanged => "目标轮次已经结束",
        CliErrorCode::Conflict => "内容已被另一端修改，请刷新后重试",
        CliErrorCode::DeviceOffline => "电脑离线",
        CliErrorCode::Unknown => "结果未知",
    }
}

pub fn cli_error_code_str(code: CliErrorCode) -> &'static str {
    code.details().1
}

pub fn cut_chars(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

pub fn is_absolute_cwd(cwd: &str) -> bool {
    if cwd.is_empty() || cwd.encode_utf16().count() > 4096 {
        return false;
    }
    if cwd.chars().any(|c| c.is_control() || c == '\0') {
        return false;
    }
    let bytes = cwd.as_bytes();
    cwd.starts_with('/')
        || cwd.starts_with("\\\\")
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'))
}

fn is_windows_path(cwd: &str) -> bool {
    let bytes = cwd.as_bytes();
    cwd.starts_with("\\\\")
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'))
}

pub fn has_dot_segment(cwd: &str) -> bool {
    let value = cwd.trim();
    if is_windows_path(value) {
        value.split(['\\', '/']).any(|s| s == "." || s == "..")
    } else {
        value.split('/').any(|s| s == "." || s == "..")
    }
}

pub fn normalize_cwd(cwd: &str) -> String {
    let mut value = cwd.trim().to_owned();
    if let Some(stripped) = value.strip_prefix("\\\\") {
        let rest = stripped.trim_start_matches(['\\', '/']);
        let mut out = String::from("\\\\");
        let mut prev_sep = false;
        for ch in rest.chars() {
            if matches!(ch, '\\' | '/') {
                if !prev_sep {
                    out.push(ch);
                }
                prev_sep = true;
            } else {
                out.push(ch);
                prev_sep = false;
            }
        }
        while out.len() > 2 && out.ends_with(['\\', '/']) {
            out.pop();
        }
        return out;
    }
    if is_windows_path(&value) {
        let mut out = String::with_capacity(value.len());
        let mut prev_sep = false;
        for ch in value.chars() {
            if matches!(ch, '\\' | '/') {
                if !prev_sep {
                    out.push(ch);
                }
                prev_sep = true;
            } else {
                out.push(ch);
                prev_sep = false;
            }
        }
        while out.len() > 3 && out.ends_with(['\\', '/']) {
            out.pop();
        }
        return out;
    }
    let mut out = String::with_capacity(value.len());
    let mut prev_slash = false;
    for ch in value.drain(..) {
        if ch == '/' {
            if !prev_slash {
                out.push('/');
            }
            prev_slash = true;
        } else {
            out.push(ch);
            prev_slash = false;
        }
    }
    while out.len() > 1 && out.ends_with('/') {
        out.pop();
    }
    out
}

pub fn is_valid_branch(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 120
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
        && !name.contains("..")
        && !name.contains("//")
        && !name.ends_with(['.', '/'])
        && !name.ends_with(".lock")
        && !name.starts_with('-')
}

fn valid_attachment_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 100
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn normalize_cli_attachment_ids(value: &Value) -> Result<Vec<String>> {
    let items = value
        .as_array()
        .ok_or_else(|| invalid("attachmentIds 须为附件 ID 数组"))?;
    let mut unique = Vec::new();
    let mut seen = HashSet::new();
    for item in items {
        let raw = item
            .as_str()
            .ok_or_else(|| invalid("attachmentIds 须为附件 ID 数组"))?
            .trim();
        if raw.is_empty() || raw.len() > 300 {
            return Err(invalid("附件 ID 无效"));
        }
        let file_id = if let Some((_, tail)) = raw.rsplit_once("/api/attachments/") {
            tail.split(['?', '#']).next().unwrap_or("")
        } else {
            raw
        };
        if !valid_attachment_id(file_id) {
            return Err(invalid("附件 ID 无效"));
        }
        if seen.insert(file_id.to_owned()) {
            unique.push(file_id.to_owned());
        }
    }
    if unique.len() > MAX_CLI_ATTACHMENTS {
        return Err(invalid(format!(
            "attachmentIds 最多 {MAX_CLI_ATTACHMENTS} 个"
        )));
    }
    Ok(unique)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamRole {
    pub role: String,
    pub engine: String,
    pub model: String,
    pub effort: String,
}

pub fn validate_dispatch_team(value: &Value) -> Result<Vec<TeamRole>> {
    let items = value
        .as_array()
        .filter(|a| a.len() <= BOT_TEAM_ROLES_MAX)
        .ok_or_else(|| invalid(format!("team 须为数组，最多 {BOT_TEAM_ROLES_MAX} 个角色")))?;
    let mut names = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for member in items {
        let Some(row) = member.as_object() else {
            return Err(invalid("team 角色格式无效"));
        };
        let role = row
            .get("role")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if role.is_empty()
            || role.chars().count() > 12
            || role
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        {
            return Err(invalid("角色名须为 1–12 字的单行文字"));
        }
        if !names.insert(role.to_owned()) {
            return Err(invalid(format!("角色「{role}」重复")));
        }
        let engine = row.get("engine").and_then(Value::as_str).unwrap_or("");
        if !TEAM_ENGINES.contains(&engine) {
            return Err(invalid(format!("角色「{role}」不支持该协作引擎")));
        }
        let model = match row.get("model") {
            None | Some(Value::Null) => "",
            Some(Value::String(s)) => s.trim(),
            Some(_) => return Err(invalid(format!("角色「{role}」模型名称格式无效"))),
        };
        if !model.is_empty() && !valid_model(model) {
            return Err(invalid(format!("角色「{role}」模型名称格式无效")));
        }
        let effort = match row.get("effort") {
            None | Some(Value::Null) => "",
            Some(Value::String(s)) => s.trim(),
            Some(_) => {
                return Err(invalid(format!(
                    "角色「{role}」的 {engine} 不支持该思考强度"
                )));
            }
        };
        if !effort.is_empty() && !valid_effort(engine, effort) {
            return Err(invalid(format!(
                "角色「{role}」的 {engine} 不支持该思考强度"
            )));
        }
        out.push(TeamRole {
            role: role.to_owned(),
            engine: engine.to_owned(),
            model: model.to_owned(),
            effort: effort.to_owned(),
        });
    }
    Ok(out)
}

fn validate_ask_options(value: &Value) -> Result<()> {
    let items = value
        .as_array()
        .filter(|a| (2..=4).contains(&a.len()))
        .ok_or_else(|| invalid("options 需要 2–4 个选项 [{label, detail}]，第一个是你的推荐"))?;
    let mut labels = HashSet::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            return Err(invalid("每个选项须为 {label, detail}"));
        };
        let label = obj
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 40)
            .ok_or_else(|| invalid("提问字段缺失或过长"))?;
        if !labels.insert(label.to_owned()) {
            return Err(invalid("选项的 label 不能重复"));
        }
        if let Some(detail) = obj.get("detail")
            && !detail.is_null()
            && detail
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 160)
                .is_none()
        {
            return Err(invalid("提问字段缺失或过长"));
        }
    }
    Ok(())
}

pub fn validate_cli_tool_args(action: &str, args: &Value) -> Result<()> {
    let present = |k: &str| args.get(k).is_some_and(|v| !v.is_null());
    if present("options") {
        if action != "cli.review" || args["verdict"] != "needs_user" {
            return Err(invalid("options 仅适用于 cli.review 的 needs_user"));
        }
        validate_ask_options(&args["options"])?;
    }
    if present("team") && !matches!(action, "cli.start" | "cli.send") {
        return Err(invalid("team 仅适用于 cli.start 和 cli.send"));
    }
    let check_key = || -> Result<()> {
        let ok = args["key"].as_str().and_then(session_key).is_some();
        if !ok {
            return Err(invalid("会话 key 无效，请用 cli.list 返回的 key"));
        }
        Ok(())
    };
    let check_device = || -> Result<()> {
        let ok = args["deviceId"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 128 && device_id(s.trim()))
            .is_some();
        if !ok {
            return Err(invalid("设备无效"));
        }
        Ok(())
    };
    if matches!(
        action,
        "cli.status" | "cli.send" | "cli.review" | "cli.approve"
    ) && present("dispatchId")
    {
        let ok = args["dispatchId"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 128)
            .is_some();
        if !ok {
            return Err(invalid("dispatchId 无效"));
        }
        if action == "cli.send" && present("title") {
            return Err(invalid("新派活不能指定 dispatchId，续派请去掉 title"));
        }
    }
    match action {
        "cli.list" => {
            if present("deviceId") {
                check_device()?;
            }
        }
        "cli.status" => {
            if present("key") {
                check_key()?;
            }
        }
        "cli.read" => {
            check_key()?;
            if args.get("before").is_some_and(|v| {
                v.as_str()
                    .is_none_or(|s| s.is_empty() || s.encode_utf16().count() > 200)
            }) {
                return Err(invalid("before 无效"));
            }
        }
        "cli.start" => {
            if present("team") && !args["team"].is_boolean() {
                return Err(invalid("team 须为布尔值"));
            }
            if present("deviceId") {
                check_device()?;
            }
            if present("engine")
                && !args["engine"]
                    .as_str()
                    .is_some_and(|e| ENGINES.contains(&e))
            {
                return Err(invalid(format!("engine 须为 {}", ENGINES.join(" / "))));
            }
            let cwd = args["cwd"].as_str().unwrap_or("");
            if !is_absolute_cwd(cwd) {
                return Err(invalid("cwd 须为绝对路径"));
            }
            if has_dot_segment(cwd) {
                return Err(invalid("目录不能包含 . 或 .. 段"));
            }
            if present("model")
                && args["model"] != ""
                && !args["model"].as_str().is_some_and(valid_model)
            {
                return Err(invalid("model 格式无效"));
            }
            if present("effort") && args["effort"] != "" {
                let Some(effort) = args["effort"].as_str().filter(|s| s.len() <= 32) else {
                    return Err(invalid("effort 无效"));
                };
                if let Some(engine) = args["engine"].as_str()
                    && !valid_effort(engine, effort)
                {
                    return Err(invalid(format!("{engine} 不支持思考强度：{effort}")));
                }
            }
            if present("worktree") && !args["worktree"].is_boolean() {
                return Err(invalid("worktree 须为布尔值"));
            }
            if present("branch") {
                if args["worktree"] != true {
                    return Err(invalid("branch 须与 worktree: true 一起传"));
                }
                if !args["branch"].as_str().is_some_and(is_valid_branch) {
                    return Err(invalid("branch 分支名不合法"));
                }
            }
            if present("baseBranch") {
                if args["worktree"] != true {
                    return Err(invalid("baseBranch 须与 worktree: true 一起传"));
                }
                if !args["baseBranch"].as_str().is_some_and(is_valid_branch) {
                    return Err(invalid("baseBranch 基准分支名不合法"));
                }
            }
        }
        "cli.review" => {
            check_key()?;
            let verdict = args["verdict"].as_str().unwrap_or("");
            if !matches!(verdict, "accepted" | "rework" | "needs_user" | "cancelled") {
                return Err(invalid(
                    "verdict 须为 accepted、rework、needs_user 或 cancelled",
                ));
            }
            if matches!(verdict, "rework" | "needs_user") {
                let Some(text) = args["text"].as_str().filter(|s| !s.trim().is_empty()) else {
                    return Err(invalid(if verdict == "rework" {
                        "rework 须在 text 写明续派内容"
                    } else {
                        "needs_user 须在 text 写一个需要用户决定的问题"
                    }));
                };
                let max = if verdict == "rework" {
                    MAX_SEND_TEXT
                } else {
                    REVIEW_QUESTION_MAX
                };
                if text.len() > max {
                    return Err(invalid("text 太长"));
                }
            } else if present("text")
                && !args["text"]
                    .as_str()
                    .is_some_and(|s| s.len() <= REVIEW_QUESTION_MAX)
            {
                return Err(invalid("text 无效"));
            }
            if present("attachmentIds") {
                if verdict != "rework" {
                    return Err(invalid("attachmentIds 仅在 verdict=rework 时可用"));
                }
                normalize_cli_attachment_ids(&args["attachmentIds"])?;
            }
        }
        "cli.approve" => {
            check_key()?;
            if args["requestId"]
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= 128)
                .is_none()
            {
                return Err(invalid("requestId 无效"));
            }
            let verdict = args["verdict"].as_str().unwrap_or("");
            if !matches!(verdict, "allow" | "deny" | "escalate") {
                return Err(invalid("verdict 须为 allow、deny 或 escalate"));
            }
            if verdict == "escalate" {
                let Some(text) = args["text"].as_str().filter(|s| !s.trim().is_empty()) else {
                    return Err(invalid(
                        "escalate 须在 text 写明高危风险与需要用户确认的原因",
                    ));
                };
                if text.len() > REVIEW_QUESTION_MAX {
                    return Err(invalid("text 太长"));
                }
            } else if present("text")
                && !args["text"]
                    .as_str()
                    .is_some_and(|s| s.len() <= REVIEW_QUESTION_MAX)
            {
                return Err(invalid("text 无效"));
            }
            if present("always") && !args["always"].is_boolean() {
                return Err(invalid("always 须为布尔值"));
            }
            if args["always"] == true && verdict != "allow" {
                return Err(invalid("always 仅在 verdict=allow 时可用"));
            }
        }
        "cli.send" => {
            check_key()?;
            let Some(text) = args["text"].as_str().filter(|s| !s.trim().is_empty()) else {
                return Err(invalid("text 不能为空"));
            };
            if text.len() > MAX_SEND_TEXT {
                return Err(invalid("text 太长"));
            }
            if present("title") {
                let ok = args["title"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.chars().count() <= DISPATCH_TITLE_MAX)
                    .is_some();
                if !ok {
                    return Err(invalid(format!(
                        "title 须为不超过 {DISPATCH_TITLE_MAX} 字的文字"
                    )));
                }
            }
            if present("team") {
                if !present("title") {
                    return Err(invalid("team 须和 title 一起传，用来开一单派活"));
                }
                if args["team"] != true {
                    validate_dispatch_team(&args["team"])?;
                }
            }
            if present("doneWhen") {
                if !present("title") {
                    return Err(invalid("doneWhen 须和 title 一起传，用来开一单派活"));
                }
                let ok = args["doneWhen"].as_array().is_some_and(|items| {
                    items.len() <= DISPATCH_DONE_WHEN_MAX
                        && items.iter().all(|item| {
                            item.as_str().map(str::trim).is_some_and(|s| {
                                !s.is_empty() && s.chars().count() <= DISPATCH_DONE_WHEN_ITEM_MAX
                            })
                        })
                });
                if !ok {
                    return Err(invalid(format!(
                        "doneWhen 最多 {DISPATCH_DONE_WHEN_MAX} 条，每条是不超过 {DISPATCH_DONE_WHEN_ITEM_MAX} 字的非空文字"
                    )));
                }
            }
            if present("screens") && (!args["screens"].is_boolean() || !present("title")) {
                return Err(invalid("screens 为 true 或 false，须和 title 一起传"));
            }
            if present("attachmentIds") {
                normalize_cli_attachment_ids(&args["attachmentIds"])?;
            }
        }
        "cli.interrupt" => {
            check_key()?;
        }
        _ => return Err(invalid("能力尚未配置")),
    }
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DispatchTarget {
    pub device_id: Option<String>,
    pub engine: Option<String>,
    pub model: String,
    pub effort: String,
}

impl DispatchTarget {
    pub fn is_empty(&self) -> bool {
        self.device_id.is_none()
            && self.engine.is_none()
            && self.model.is_empty()
            && self.effort.is_empty()
    }
    pub fn to_json(&self) -> Value {
        json!({
            "deviceId": self.device_id,
            "engine": self.engine,
            "model": self.model,
            "effort": self.effort,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct DispatchConfig {
    pub primary: DispatchTarget,
    pub fallback: Option<DispatchTarget>,
    pub team: Vec<TeamRole>,
}

impl DispatchConfig {
    pub fn is_empty(&self) -> bool {
        self.team.is_empty()
            && self.primary.is_empty()
            && self.fallback.as_ref().is_none_or(DispatchTarget::is_empty)
    }
    pub fn to_json(&self) -> Value {
        let mut v = json!({
            "primary": self.primary.to_json(),
            "fallback": self.fallback.as_ref().map(DispatchTarget::to_json),
        });
        if !self.team.is_empty() {
            v["team"] = Value::Array(
                self.team
                    .iter()
                    .map(|m| {
                        json!({
                            "role": m.role,
                            "engine": m.engine,
                            "model": m.model,
                            "effort": m.effort,
                        })
                    })
                    .collect(),
            );
        }
        v
    }
}

#[derive(Clone, Debug)]
pub struct DispatchCandidate {
    pub device_id: Option<String>,
    pub engine: Option<String>,
    pub model: String,
    pub effort: String,
    pub is_fallback: bool,
}

#[derive(Default)]
pub struct ExplicitTarget {
    pub device_id: Option<String>,
    pub engine: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

fn parse_target(v: &Value) -> DispatchTarget {
    let Some(obj) = v.as_object() else {
        return DispatchTarget::default();
    };
    let dev = obj
        .get("deviceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(str::to_owned);
    let Some(engine) = obj
        .get("engine")
        .and_then(Value::as_str)
        .filter(|e| ENGINES.contains(e))
    else {
        return DispatchTarget {
            device_id: dev,
            ..Default::default()
        };
    };
    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| valid_model(m))
        .unwrap_or("")
        .to_owned();
    let effort = obj
        .get("effort")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|e| valid_effort(engine, e))
        .unwrap_or("")
        .to_owned();
    DispatchTarget {
        device_id: dev,
        engine: Some(engine.to_owned()),
        model,
        effort,
    }
}

fn parse_config(v: &Value) -> DispatchConfig {
    let Some(obj) = v.as_object() else {
        return DispatchConfig::default();
    };
    let primary = if obj.contains_key("primary") || obj.contains_key("fallback") {
        parse_target(&v["primary"])
    } else {
        parse_target(v)
    };
    let fallback = obj
        .get("fallback")
        .map(parse_target)
        .filter(|t| t.engine.is_some());
    let team = obj
        .get("team")
        .and_then(|t| validate_dispatch_team(t).ok())
        .unwrap_or_default();
    DispatchConfig {
        primary,
        fallback,
        team,
    }
}

pub fn resolve_dispatch_config(defaults: &Value, bot_id: &str) -> DispatchConfig {
    let global = parse_config(&defaults["global"]);
    let override_cfg = defaults["bots"].get(bot_id).map(parse_config);
    let target = match &override_cfg {
        Some(cfg)
            if !cfg.primary.is_empty() || cfg.fallback.as_ref().is_some_and(|f| !f.is_empty()) =>
        {
            cfg
        }
        _ => &global,
    };
    let team = override_cfg
        .as_ref()
        .filter(|cfg| !cfg.team.is_empty())
        .map(|cfg| cfg.team.clone())
        .unwrap_or_else(|| global.team.clone());
    DispatchConfig {
        primary: target.primary.clone(),
        fallback: target.fallback.clone(),
        team,
    }
}

pub fn resolve_dispatch_candidates(
    defaults: &Value,
    bot_id: &str,
    explicit: ExplicitTarget,
) -> Vec<DispatchCandidate> {
    let winner = resolve_dispatch_config(defaults, bot_id);
    let primary_device = explicit
        .device_id
        .clone()
        .or_else(|| winner.primary.device_id.clone());
    let primary_engine = explicit
        .engine
        .clone()
        .or_else(|| winner.primary.engine.clone());
    let same_engine = primary_engine.is_some() && primary_engine == winner.primary.engine;
    let primary = DispatchCandidate {
        device_id: primary_device,
        engine: primary_engine,
        model: explicit.model.unwrap_or_else(|| {
            if same_engine {
                winner.primary.model.clone()
            } else {
                String::new()
            }
        }),
        effort: explicit.effort.unwrap_or_else(|| {
            if same_engine {
                winner.primary.effort.clone()
            } else {
                String::new()
            }
        }),
        is_fallback: false,
    };
    let mut out = vec![primary];
    if explicit.engine.is_none()
        && let Some(fb) = winner.fallback
        && fb.engine.is_some()
    {
        out.push(DispatchCandidate {
            device_id: explicit
                .device_id
                .or(fb.device_id)
                .or(winner.primary.device_id),
            engine: fb.engine,
            model: fb.model,
            effort: fb.effort,
            is_fallback: true,
        });
    }
    out
}

pub fn cli_worktree_request_id(call_id: &str) -> String {
    let trimmed = call_id.trim();
    if (8..=64).contains(&trimmed.len())
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return trimmed.to_owned();
    }
    format!("cli-{}", &hash(trimmed)[..24])
}

pub fn default_worktree_branch(label: &str, request_id: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in label.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    let clean = slug.trim_matches('-');
    let clean: String = clean.chars().take(24).collect();
    let clean = clean.trim_end_matches('-');
    let slug = if clean.is_empty() { "work" } else { clean };
    let suffix = &hash(request_id)[..6];
    format!("bot/{slug}-{suffix}")
}
