//! Shared mobile notification, attention, request-card, and Live Activity text
//! redaction and formatting.
//!
//! Mirrors legacy `notification-preview.ts`: masks vault secrets and sensitive
//! patterns BEFORE stripping Markdown/code blocks, extracts conclusions or final
//! questions, skips hollow completion phrases when requested, and caps length.
use crate::domains::{approvals, vault::Masks};
use regress::Regex;
use serde_json::Value;
use std::sync::LazyLock;

#[derive(Debug, Clone, Copy, Default)]
pub struct NotificationTextOptions {
    /// True when `value` is a tail-sliced ledger excerpt (`slice(-400)`) that may
    /// start mid-sentence or mid-fence.
    pub truncated_head: bool,
    /// True for completion notifications so hollow phrases like "已完成" yield ""
    /// and allow callers to fall back neutrally.
    pub skip_hollow: bool,
}

#[derive(Clone, Copy)]
struct OpenFence {
    ch: char,
    count: usize,
}

pub fn clip_preview(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    format!(
        "{}…",
        text.chars()
            .take(limit.saturating_sub(1))
            .collect::<String>()
    )
}

pub fn strip_report_heading(value: &str) -> &str {
    for prefix in ["后台任务「", "定时任务「"] {
        if let Some(rest) = value.strip_prefix(prefix)
            && let Some((_, tail)) = rest.split_once("」\n")
        {
            return tail;
        }
        if let Some(rest) = value.strip_prefix(prefix)
            && let Some((_, tail)) = rest.split_once("」\r\n")
        {
            return tail;
        }
    }
    value
}

pub fn routine_heading(content: &str) -> Option<&str> {
    let rest = content.strip_prefix("定时任务「")?;
    let end = rest.find('」')?;
    let name = &rest[..end];
    (!name.contains('\n') && !name.is_empty()).then_some(name)
}

pub fn looks_sensitive(text: &str) -> bool {
    static EXTRA: LazyLock<Regex> = LazyLock::new(|| {
        Regex::with_flags(
            r"(?:验证码|校验码|动态口令)\D{0,8}\d{4,8}|bearer\s+\S+|(?:token|secret|ticket|验证码|口令|密码|密钥|passw(?:or)?d|api[_ -]?key)\s*[:=：]\s*\S+|\b(?:gh[pousr]_|github_pat_|AKIA|xox[baprs]-)\w+",
            "i",
        )
        .expect("sensitive regex")
    });
    approvals::sensitive(text)
        || EXTRA
            .find_from_ucs2(&text.encode_utf16().collect::<Vec<_>>(), 0)
            .next()
            .is_some()
}

fn step_fence_state(state: Option<OpenFence>, line: &str) -> (Option<OpenFence>, bool) {
    let indent_bytes = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    let indent = &line[..indent_bytes];
    let rest = &line[indent_bytes..];
    let first = rest.chars().next();
    if !matches!(first, Some('`' | '~')) {
        return (state, false);
    }
    let ch = first.unwrap();
    let count = rest.chars().take_while(|&c| c == ch).count();
    if count < 3 {
        return (state, false);
    }
    let info = rest[count..].trim();
    if ch == '`' && info.contains('`') {
        return (state, true);
    }
    if let Some(open) = state {
        if info.is_empty()
            && indent.len() <= 3
            && indent.bytes().all(|b| b == b' ')
            && ch == open.ch
            && count >= open.count
        {
            return (None, true);
        }
        return (state, true);
    }
    (Some(OpenFence { ch, count }), true)
}

fn trim_truncated_head(value: &str) -> String {
    static CHOPPED_FENCE_HEAD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[ \t]*(?:`{1,2}|~{1,2})[A-Za-z0-9_+#.-]*[ \t]*$").unwrap());
    static SENTENCE_END: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[。！？；]\s*|[!?;]\s+").unwrap());

    let raw_lines: Vec<&str> = value.lines().collect();
    if raw_lines.is_empty() {
        return String::new();
    }
    let mut fence_chars = Vec::new();
    for line in &raw_lines {
        let (_, is_fence) = step_fence_state(None, line);
        if is_fence {
            if let Some(ch) = line.trim_start().chars().next()
                && !fence_chars.contains(&ch)
            {
                fence_chars.push(ch);
            }
        }
    }
    if !fence_chars.is_empty() {
        let mut states: Vec<Option<OpenFence>> = vec![None];
        for ch in fence_chars {
            states.push(Some(OpenFence { ch, count: 3 }));
        }
        let mut safe_lines = Vec::new();
        for (i, line) in raw_lines.iter().enumerate() {
            let mut any_fence = false;
            let mut all_prose = true;
            for st in &mut states {
                let (next, is_fence) = step_fence_state(*st, line);
                *st = next;
                if is_fence {
                    any_fence = true;
                }
                if is_fence || next.is_some() {
                    all_prose = false;
                }
            }
            if i > 0 && !any_fence && all_prose {
                safe_lines.push(*line);
            }
        }
        return safe_lines.join("\n").trim().to_owned();
    }

    if CHOPPED_FENCE_HEAD.find(raw_lines[0]).is_some() {
        return String::new();
    }
    if raw_lines.len() > 1 {
        let after_first = raw_lines[1..].join("\n");
        if !after_first.trim().is_empty() {
            return after_first;
        }
    }
    if let Some(m) = SENTENCE_END.find(raw_lines[0]) {
        let after = raw_lines[0][m.range.end..].trim();
        if after.chars().count() >= 8 {
            return after.to_owned();
        }
    }
    String::new()
}

pub fn notification_text(
    masks: &Masks,
    value: &str,
    question: bool,
    skip_hollow: bool,
) -> String {
    notification_text_with_options(
        masks,
        value,
        question,
        NotificationTextOptions {
            truncated_head: false,
            skip_hollow,
        },
    )
}

pub fn notification_text_with_options(
    masks: &Masks,
    value: &str,
    question: bool,
    options: NotificationTextOptions,
) -> String {
    static FENCE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(```|~~~)[\s\S]*?(?:\1|$)").expect("fence"));
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"!?\[([^\]\n]*)\]\([^\n)]*\)").expect("md link"));
    static INLINE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"`[^`\n]*`").expect("inline code"));
    static URL: LazyLock<Regex> =
        LazyLock::new(|| Regex::with_flags(r"https?://\S+", "i").expect("url"));
    static CODE_LINE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?: {4}|\t|\s*(?:\$ |>|\{|\[\{|at \S+\s*\(|[-*_]{3,}\s*$|\|?[\s:|-]+\|[\s:|-]*$))",
        )
        .expect("code line")
    });
    static PATH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:/(?:Users|home|private|var|tmp)/|[A-Za-z]:\\)\S+").expect("path")
    });
    static HOLLOW: LazyLock<Regex> = LazyLock::new(|| {
        Regex::with_flags(
            r"^(?:已?完成|已处理|处理完毕|已结束|全部完成|好了|好的|ok|done|completed)(?:[。！!.，,：:\s]*)$",
            "i",
        )
        .expect("hollow")
    });
    static CONCLUSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::with_flags(
            r"^(?:结论|最终结果|处理结果|总结|结果|summary|result|conclusion)(?:[：:]|$)",
            "i",
        )
        .expect("conclusion")
    });
    static INLINE_CONCLUSION_CUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::with_flags(
            r"(?:[。！？；]\s*|[!?;]\s+)(?=(?:结论|最终结果|处理结果|总结|summary|result|conclusion)[：:])",
            "i",
        )
        .expect("inline conclusion")
    });
    static BARE_CONCLUSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::with_flags(
            r"^(?:结论|最终结果|处理结果|总结|结果|summary|result|conclusion)[：:]?$",
            "i",
        )
        .expect("bare conclusion")
    });

    if value.is_empty() || masks.contains(value) || looks_sensitive(value) {
        return String::new();
    }
    let owned_source;
    let source = if options.truncated_head {
        owned_source = trim_truncated_head(value);
        owned_source.as_str()
    } else {
        value
    };
    if source.is_empty() {
        return String::new();
    }

    let stripped = replace_all(&FENCE, source, " ");
    let stripped = replace_link(&LINK, &stripped);
    let stripped = replace_all(&INLINE, &stripped, " ");
    let stripped = replace_all(&URL, &stripped, " ");
    let cleaned_lines: Vec<&str> = stripped
        .lines()
        .filter(|line| CODE_LINE.find(line).is_none())
        .collect();
    let prose_lines: Vec<&str> = cleaned_lines
        .iter()
        .copied()
        .filter(|line| {
            let t = line.trim();
            !(t.starts_with('|') && t.ends_with('|'))
        })
        .collect();
    let raw_lines = if prose_lines.is_empty() {
        cleaned_lines
    } else {
        prose_lines
    };
    let lines: Vec<String> = raw_lines
        .into_iter()
        .filter_map(|line| {
            let trimmed = strip_md_prefix(line);
            let no_bold = trimmed.replace("**", "").replace("__", "");
            let no_bidi: String = no_bold
                .chars()
                .filter(|c| {
                    !matches!(
                        *c,
                        '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                    )
                })
                .collect();
            let no_path = replace_all(&PATH, &no_bidi, "…");
            let ws = no_path.split_whitespace().collect::<Vec<_>>().join(" ");
            let compact = compact_cjk_punct(&ws);
            let t = compact.trim();
            (!t.is_empty()).then(|| t.to_owned())
        })
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    let joined = lines.join("\n");
    if joined != value && (masks.contains(&joined) || looks_sensitive(&joined)) {
        return String::new();
    }

    let mut selected = if question {
        lines.last().cloned().unwrap_or_default()
    } else if let Some(idx) = lines.iter().rposition(|l| CONCLUSION.find(l).is_some()) {
        let head = &lines[idx];
        let tail = &lines[idx + 1..];
        let non_hollow: Vec<&str> = tail
            .iter()
            .filter(|l| HOLLOW.find(l).is_none())
            .map(String::as_str)
            .collect();
        if BARE_CONCLUSION.find(head).is_some() {
            if !non_hollow.is_empty() {
                format!(
                    "{}：{}",
                    head.trim_end_matches(['：', ':']),
                    non_hollow.join(" ")
                )
            } else if options.skip_hollow {
                return String::new();
            } else if tail.is_empty() {
                head.clone()
            } else {
                format!("{head} {}", tail.join(" "))
            }
        } else if non_hollow.is_empty() {
            if options.skip_hollow || tail.is_empty() {
                head.clone()
            } else {
                format!("{head} {}", tail.join(" "))
            }
        } else {
            format!("{head} {}", non_hollow.join(" "))
        }
    } else {
        let meaningful: Vec<&str> = lines
            .iter()
            .filter(|l| HOLLOW.find(l).is_none())
            .map(String::as_str)
            .collect();
        if meaningful.is_empty() {
            if options.skip_hollow {
                return String::new();
            }
            lines.join(" ")
        } else {
            meaningful.join(" ")
        }
    };

    if !question && selected.chars().count() > 140 {
        let mut last_cue_start = None;
        for m in INLINE_CONCLUSION_CUE.find_iter(&selected) {
            last_cue_start = Some(m.range.end);
        }
        if let Some(start) = last_cue_start {
            selected = selected[start..].trim().to_owned();
        }
    }

    if selected != value
        && selected != joined
        && (masks.contains(&selected) || looks_sensitive(&selected))
    {
        return String::new();
    }
    if selected.chars().count() <= 140 {
        return selected;
    }
    let head: String = selected.chars().take(140).collect();
    if let Some(pos) = head.rfind(['。', '！', '？']) {
        let candidate = &head[..pos + head[pos..].chars().next().map_or(0, char::len_utf8)];
        if candidate.chars().count() >= 60 {
            return candidate.to_owned();
        }
    }
    clip_preview(&selected, 140)
}

fn replace_all(re: &Regex, input: &str, with: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut at = 0;
    for m in re.find_iter(input) {
        out.push_str(&input[at..m.range.start]);
        out.push_str(with);
        at = m.range.end;
    }
    out.push_str(&input[at..]);
    out
}

fn replace_link(re: &Regex, input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut at = 0;
    for m in re.find_iter(input) {
        out.push_str(&input[at..m.range.start]);
        if let Some(g) = m.group(1) {
            out.push_str(&input[g]);
        }
        at = m.range.end;
    }
    out.push_str(&input[at..]);
    out
}

fn strip_md_prefix(line: &str) -> &str {
    let s = line.trim_start();
    if let Some(rest) = s.strip_prefix('#') {
        let after_hashes = rest.trim_start_matches('#');
        if after_hashes.starts_with(' ') && s.len() - after_hashes.len() <= 6 {
            return after_hashes.trim_start();
        }
    }
    for prefix in ["- ", "* ", "+ "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            return rest.trim_start();
        }
    }
    let digits = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0
        && let Some(rest) = s[digits..].strip_prefix(". ")
    {
        return rest.trim_start();
    }
    s
}

fn compact_cjk_punct(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c == ' '
            && chars.get(i + 1).is_some_and(|n| {
                matches!(
                    *n,
                    '，' | '。' | '！' | '？' | '；' | '：' | '、' | '）' | '】' | '》'
                )
            })
        {
            continue;
        }
        out.push(c);
    }
    out
}

pub fn format_bot_title(masks: &Masks, bot_name: &str, subject: Option<&str>) -> String {
    let name = {
        let c = notification_text(masks, bot_name, false, false);
        if c.is_empty() {
            "助手".to_owned()
        } else {
            clip_preview(&c, 18)
        }
    };
    let sub = subject
        .map(|s| notification_text(masks, s, false, false))
        .filter(|s| !s.is_empty())
        .map(|s| clip_preview(&s, 28));
    match sub {
        Some(s) if s != name => clip_preview(&format!("{name} · {s}"), 48),
        _ => name,
    }
}

fn strip_leading_memory_block(raw: &str) -> &str {
    let trimmed = raw.trim_start();
    if let Some(rest) = trimmed.strip_prefix("<!-- nexbot:memory")
        && let Some((_, after)) = rest.split_once("-->")
    {
        return after.trim_start();
    }
    trimmed
}

pub fn mobile_session_title(masks: &Masks, title: &str) -> String {
    static TITLE_LEAD_IN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?:我想让你|请帮我|麻烦帮我|麻烦你帮我|请您帮我|帮我|请你|请您)(?:看(?:一下|看|下)|查(?:一下|看|下)|检查(?:一下)?|处理(?:一下)?|分析(?:一下)?|弄(?:一下)?|做(?:一下)?)?[，,：:\s]*",
        )
        .expect("title lead-in")
    });
    static TITLE_SENTENCE_END: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[？。！；]|[?!;](?=\s)").expect("title sentence end"));

    let raw = strip_leading_memory_block(title);
    if raw.trim().is_empty() || notification_text(masks, raw, false, false).is_empty() {
        return "Agent 会话".to_owned();
    }
    let first_line = raw
        .lines()
        .map(|line| notification_text(masks, line, false, false))
        .find(|cleaned| !cleaned.is_empty())
        .unwrap_or_default();
    if first_line.is_empty() {
        return "Agent 会话".to_owned();
    }
    let stripped = match TITLE_LEAD_IN.find(&first_line) {
        Some(m) => first_line[m.range.end..].trim(),
        None => first_line.as_str(),
    };
    let chosen = if stripped.chars().count() >= 4 {
        stripped
    } else {
        first_line.as_str()
    };
    for m in TITLE_SENTENCE_END.find_iter(chosen) {
        let prefix = &chosen[..m.range.end];
        let len = prefix.chars().count();
        if len > 28 {
            break;
        }
        if len >= 8 {
            return prefix.to_owned();
        }
    }
    if chosen.chars().count() <= 28 {
        return chosen.to_owned();
    }
    clip_preview(chosen, 28)
}

pub fn mobile_device_subtitle(
    masks: &Masks,
    raw: &str,
    device_id: Option<&str>,
) -> Option<String> {
    static EMAIL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\S+@\S+\.\S+").expect("device email regex"));
    static IPV4: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b(?:\d{1,3}\.){3}\d{1,3}\b").expect("device ipv4 regex"));
    static FQDN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:[A-Za-z0-9-]+\.)+[A-Za-z]{2,}$").expect("fqdn regex"));
    static TECH_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::with_flags(
            r"^(?:dev|device|node|inst|session|sess|machine|host|client)[_-][0-9a-f-]{6,}$",
            "i",
        )
        .expect("tech prefix regex")
    });

    let raw = raw.trim();
    if raw.is_empty()
        || raw.contains(['/', '\\', ':'])
        || raw.bytes().any(|b| b < 0x20 || b == 0x7f)
        || EMAIL.find(raw).is_some()
        || IPV4.find(raw).is_some()
    {
        return None;
    }
    let without_local =
        if raw.len() >= 6 && raw.as_bytes()[raw.len() - 6..].eq_ignore_ascii_case(b".local") {
            raw[..raw.len() - 6].trim()
        } else {
            raw
        };
    if without_local.is_empty()
        || FQDN.find(without_local).is_some()
        || uuid::Uuid::parse_str(without_local).is_ok()
    {
        return None;
    }
    if without_local.len() >= 12 && without_local.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if TECH_PREFIX.find(without_local).is_some() {
        return None;
    }
    if device_id.is_some_and(|id| id == raw)
        && raw.len() >= 12
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        && raw.bytes().any(|b| b.is_ascii_digit())
    {
        return None;
    }
    let cleaned = notification_text(masks, without_local, false, false);
    if cleaned.is_empty() || cleaned == "…" {
        return None;
    }
    Some(clip_preview(&cleaned, 32))
}

pub fn approval_label(tool: &str) -> Option<&'static str> {
    match tool.to_ascii_lowercase().as_str() {
        "bash" | "shell" | "device.exec" => Some("执行终端命令"),
        "apply_patch" => Some("修改文件"),
        "edit" => Some("编辑文件"),
        "write" => Some("写入文件"),
        "read" => Some("读取文件"),
        "permissions" => Some("额外权限"),
        "device.read" => Some("读取设备文件"),
        "device.list" => Some("查看设备目录"),
        "device.computer" => Some("操作电脑界面"),
        "device.phone" => Some("操作安卓手机"),
        "connector.call" => Some("调用连接器"),
        "plan.propose" => Some("确认方案"),
        "agent.delegate" => Some("联系其他助手"),
        "agent.create" => Some("创建新的助手"),
        "agent.update" => Some("修改助手资料"),
        "memory.write" => Some("写入长期记忆"),
        "memory.forget" => Some("清理相关记忆"),
        "secret.delete" => Some("删除密钥"),
        "user.avatar" => Some("修改账号头像"),
        _ => None,
    }
}

pub fn format_approval_line(tool_name: &str, summary: &str, allow_raw: bool) -> String {
    if tool_name.eq_ignore_ascii_case("plan.propose") {
        return clip_preview(
            &if summary.is_empty() {
                "方案已整理好，可以开始吗？".to_owned()
            } else {
                format!("确认方案：{summary}")
            },
            140,
        );
    }
    if let Some(label) = approval_label(tool_name) {
        return clip_preview(
            &if summary.is_empty() {
                format!("需要{label}，允许吗？")
            } else {
                format!("允许{label}：{summary}")
            },
            140,
        );
    }
    if allow_raw && !tool_name.is_empty() {
        return clip_preview(
            &if summary.is_empty() {
                format!("需要使用 {tool_name}，允许吗？")
            } else {
                format!("允许使用 {tool_name}：{summary}")
            },
            140,
        );
    }
    clip_preview(
        &if summary.is_empty() {
            "有一项操作待你批准".to_owned()
        } else {
            format!("需要你确认：{summary}")
        },
        140,
    )
}

pub fn format_error_line(preview: &str, fallback: &str) -> String {
    static CUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:出错|错误|失败|异常)[：:]|(?:未完成|未能|出错|失败|异常|中断|超时|不足|无效|拒绝|断开|过期|受限|无法)")
            .expect("error cue")
    });
    if preview.is_empty() {
        return fallback.to_owned();
    }
    if CUE.find(preview).is_some() {
        preview.to_owned()
    } else {
        clip_preview(&format!("出错：{preview}"), 140)
    }
}

pub fn request_preview(
    masks: &Masks,
    kind: &str,
    tool: &str,
    summary: &Value,
    extra: &Value,
) -> String {
    let has_secret_extra = match &extra["secret"] {
        Value::Null | Value::Bool(false) => false,
        Value::String(s) => !s.is_empty(),
        _ => true,
    };
    if tool.starts_with("nexbot:secret:")
        || kind.starts_with("secret-")
        || tool.starts_with("secret.")
        || has_secret_extra
    {
        return if kind == "secret-fill" || tool == "nexbot:secret:fill" {
            "请填写密钥".to_owned()
        } else {
            "允许使用密钥吗？".to_owned()
        };
    }
    if kind == "question" {
        let q = extra["questions"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|v| v["question"].as_str())
            .or_else(|| summary["summary"].as_str())
            .unwrap_or("");
        let cleaned = notification_text(masks, q, true, false);
        return if cleaned.is_empty() {
            "有个问题等你确认".to_owned()
        } else {
            cleaned
        };
    }
    let tool_clean = if approval_label(tool).is_some() {
        tool.to_owned()
    } else if (1..=36).contains(&tool.len())
        && tool
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        notification_text(masks, tool, false, false)
    } else {
        String::new()
    };
    let is_shell = matches!(
        tool.to_ascii_lowercase().as_str(),
        "bash" | "shell" | "exec_command" | "terminal" | "powershell" | "command" | "device.exec"
    );
    let raw_desc = if is_shell {
        if tool == "shell" {
            extra["detail"]
                .as_str()
                .and_then(|d| d.lines().rev().find_map(|l| l.strip_prefix("原因：")))
                .unwrap_or("")
        } else {
            ""
        }
    } else {
        summary["summary"].as_str().unwrap_or("")
    };
    let has_shell_meta = raw_desc.contains(['|', ';', '&', '`'])
        || ["sudo ", "git ", "ssh ", "curl ", "rm ", "npm ", "python"]
            .iter()
            .any(|p| raw_desc.trim_start().to_ascii_lowercase().starts_with(p));
    let desc = if has_shell_meta {
        String::new()
    } else {
        notification_text(masks, raw_desc, false, false)
    };
    format_approval_line(&tool_clean, &desc, true)
}
