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

pub const QUICK_MAX_WIDTH: usize = 56;

/// Unified assessment for a CLI request card or Bot approval card.
/// Shared by request cards, attention views, Live Activity items, APNs pushes,
/// and `/api/state` approvals so `quick`, `command`, and sanitized preview text
/// never diverge across surfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestAssessment {
    /// Wire kind: `"permission"`, `"question"`, or `"secret"`.
    pub kind: &'static str,
    /// Core-sanitized preview text safe for lock-screen and Live Activity display.
    pub preview: String,
    /// True ONLY when every safety rule in `allow_quick` passes.
    pub quick: bool,
    /// True when `preview` is a shell command line.
    pub command: bool,
    /// Clean device display subtitle for `device.*` approvals (via `mobile_device_subtitle`).
    pub device_subtitle: Option<String>,
}

#[derive(Debug, Clone)]
pub struct QuickInput<'a> {
    pub kind: &'a str,
    pub tool: &'a str,
    /// Original full operation or command string before display cleaning.
    pub raw_operation: Option<&'a str>,
    /// Final sanitized preview shown to the user.
    pub preview: &'a str,
    pub truncated: bool,
    pub masked: bool,
    pub extra_permissions: bool,
    pub has_secret: bool,
    pub has_questions: bool,
    pub is_plan: bool,
}

/// Display width in terminal columns: CJK / full-width / emoji count as 2, ASCII as 1.
pub fn display_width(s: &str) -> usize {
    s.chars().map(char_display_width).sum()
}

fn char_display_width(c: char) -> usize {
    let cp = c as u32;
    if matches!(
        cp,
        0x1100..=0x115F
            | 0x2329..=0x232A
            | 0x2E80..=0x303E
            | 0x3040..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x3FFFD
    ) {
        2
    } else {
        1
    }
}

pub fn has_newline(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c, '\n' | '\r' | '\u{0085}' | '\u{2028}' | '\u{2029}'))
}

pub fn is_invisible_or_bidi(c: char) -> bool {
    if c.is_control() {
        return true;
    }
    if c != ' ' && c.is_whitespace() {
        return true;
    }
    matches!(
        c as u32,
        0x00AD
            | 0x034F
            | 0x061C
            | 0x115F..=0x1160
            | 0x17B4..=0x17B5
            | 0x180B..=0x180E
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x206F
            | 0x3164
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF9..=0xFFFB
            | 0xE0000..=0xE007F
            | 0xE0100..=0xE01EF
    )
}

pub fn has_invisible_or_bidi(s: &str) -> bool {
    s.chars().any(is_invisible_or_bidi)
}

fn strip_invisible_and_controls(s: &str) -> String {
    s.chars().filter(|&c| !is_invisible_or_bidi(c)).collect()
}

fn is_plan_tool(tool: &str) -> bool {
    let lower = tool.to_ascii_lowercase();
    lower == "plan"
        || lower.starts_with("plan.")
        || matches!(
            lower.as_str(),
            "exitplanmode" | "exit_plan_mode" | "enterplanmode" | "enter_plan_mode"
        )
}

fn is_question_tool(tool: &str) -> bool {
    let lower = tool.to_ascii_lowercase();
    lower.starts_with("ask.")
        || matches!(
            lower.as_str(),
            "askuserquestion" | "request_user_input_async" | "request_user_input"
        )
}

fn is_secret_tool(tool: &str) -> bool {
    let lower = tool.to_ascii_lowercase();
    lower.starts_with("secret.") || lower.starts_with("nexbot:secret:")
}

fn is_extra_permission_tool(tool: &str) -> bool {
    let lower = tool.to_ascii_lowercase();
    matches!(lower.as_str(), "permissions" | "memory.access")
}

fn is_shell_tool(tool: &str) -> bool {
    matches!(
        tool.to_ascii_lowercase().as_str(),
        "bash" | "shell" | "exec_command" | "terminal" | "powershell" | "command" | "device.exec"
    )
}

/// Single authoritative gate deciding whether a permission card may expose
/// one-tap Approve/Deny actions (`quick: true`).
///
/// Users must never be offered quick approval for content they cannot read
/// in full without ambiguity: truncated, masked/redacted, multiline, invisible
/// or bidi control characters, extra network/file permissions, plan proposals,
/// questions, secrets, or previews wider than 56 columns all return `false`.
pub fn allow_quick(input: &QuickInput<'_>) -> bool {
    if input.kind != "permission"
        || input.is_plan
        || is_plan_tool(input.tool)
        || input.has_questions
        || is_question_tool(input.tool)
        || input.has_secret
        || is_secret_tool(input.tool)
        || input.extra_permissions
        || is_extra_permission_tool(input.tool)
        || input.truncated
        || input.masked
    {
        return false;
    }
    let Some(raw) = input.raw_operation else {
        return false;
    };
    if raw.is_empty() || input.preview.is_empty() {
        return false;
    }
    if has_newline(raw)
        || has_newline(input.preview)
        || has_invisible_or_bidi(raw)
        || has_invisible_or_bidi(input.preview)
    {
        return false;
    }
    display_width(input.preview) <= QUICK_MAX_WIDTH
}

fn is_non_empty_json(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => false,
        Value::Bool(true) | Value::Number(_) => true,
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Stricter presence check for parameter whitelisting: treats `false` booleans
/// as present values so unknown flags like `"sandbox": false` are never ignored.
fn is_present_json(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(_) | Value::Number(_) => true,
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn object_has_extra_permissions(obj: &serde_json::Map<String, Value>) -> bool {
    for key in [
        "additionalPermissions",
        "networkApprovalContext",
        "grantRoot",
        "permissions",
        "filePermissions",
        "writeRoots",
        "extraPermissions",
        "sandboxPermissions",
        "sandbox_permissions",
        "allowNetwork",
        "dangerouslyDisableSandbox",
    ] {
        if obj.get(key).is_some_and(is_non_empty_json) {
            return true;
        }
    }
    false
}

fn object_has_secret_binding(obj: &serde_json::Map<String, Value>) -> bool {
    for key in ["secret", "sensitive", "secretEnv", "secretOriginMismatch"] {
        if obj.get(key).is_some_and(is_non_empty_json) {
            return true;
        }
    }
    false
}

fn has_private_path_or_url_or_fence(s: &str) -> bool {
    static PRIVATE_PATH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:/(?:Users|home|private|var|tmp)/|[A-Za-z]:\\)\S+").expect("private path")
    });
    static URL_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::with_flags(r"https?://\S+", "i").expect("url"));
    PRIVATE_PATH.find(s).is_some()
        || URL_RE.find(s).is_some()
        || s.contains("```")
        || s.contains("~~~")
}

struct CleanedCommand {
    display: Option<String>,
    masked: bool,
    truncated: bool,
}

fn clean_command(masks: &Masks, raw: &str) -> CleanedCommand {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return CleanedCommand {
            display: None,
            masked: false,
            truncated: false,
        };
    }
    if masks.contains(raw)
        || looks_sensitive(raw)
        || approvals::sensitive(raw)
        || has_private_path_or_url_or_fence(raw)
    {
        return CleanedCommand {
            display: None,
            masked: true,
            truncated: false,
        };
    }
    let upstream_truncated = trimmed.ends_with('…');
    if has_newline(raw) {
        let first = raw
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("");
        let clean_first = strip_invisible_and_controls(first);
        let clean_first = clean_first.trim();
        let display = if clean_first.is_empty()
            || masks.contains(clean_first)
            || looks_sensitive(clean_first)
            || approvals::sensitive(clean_first)
        {
            None
        } else {
            Some(clip_preview(&format!("{clean_first}…"), 140))
        };
        return CleanedCommand {
            display,
            masked: has_invisible_or_bidi(raw),
            truncated: true,
        };
    }
    let invisible = has_invisible_or_bidi(raw);
    let sanitized = if invisible {
        strip_invisible_and_controls(trimmed).trim().to_owned()
    } else {
        trimmed.to_owned()
    };
    if sanitized.is_empty()
        || masks.contains(&sanitized)
        || looks_sensitive(&sanitized)
        || approvals::sensitive(&sanitized)
    {
        return CleanedCommand {
            display: None,
            masked: true,
            truncated: upstream_truncated,
        };
    }
    let over_display_limit = sanitized.chars().count() > 140;
    let display = if over_display_limit {
        clip_preview(&sanitized, 140)
    } else {
        sanitized
    };
    CleanedCommand {
        display: Some(display),
        masked: invisible,
        truncated: upstream_truncated || over_display_limit,
    }
}

fn extract_command_value(v: &Value) -> Option<(String, bool)> {
    match v {
        Value::String(s) => (!s.trim().is_empty()).then(|| (s.clone(), false)),
        Value::Array(parts) => {
            if parts.is_empty() {
                return None;
            }
            let mut out = Vec::with_capacity(parts.len());
            let mut ambiguous = false;
            for part in parts {
                let s = part.as_str()?;
                if s.is_empty()
                    || s.chars().any(|c| {
                        c.is_whitespace()
                            || matches!(c, '\'' | '"' | '`' | '\\')
                            || is_invisible_or_bidi(c)
                    })
                {
                    ambiguous = true;
                }
                out.push(s);
            }
            let joined = out.join(" ");
            (!joined.trim().is_empty()).then_some((joined, ambiguous))
        }
        _ => None,
    }
}

/// Evaluates a CLI request card (`cli_agent_requests` or CLI vault card) into a
/// sanitized preview plus `kind`, `quick`, and `command` flags using `allow_quick`.
pub fn assess_cli_request(
    masks: &Masks,
    kind: &str,
    tool: &str,
    summary: &Value,
    extra: &Value,
    session_cwd: Option<&str>,
) -> RequestAssessment {
    let has_secret_extra = extra.as_object().is_some_and(object_has_secret_binding)
        || match &extra["secret"] {
            Value::Null | Value::Bool(false) => false,
            Value::String(s) => !s.is_empty(),
            _ => true,
        };
    if is_secret_tool(tool) || kind.starts_with("secret-") || kind == "secret" || has_secret_extra {
        let preview = if kind == "secret-fill" || tool == "nexbot:secret:fill" {
            "请填写密钥".to_owned()
        } else {
            "允许使用密钥吗？".to_owned()
        };
        return RequestAssessment {
            kind: "secret",
            preview,
            quick: false,
            command: false,
            device_subtitle: None,
        };
    }
    let has_questions = kind == "question"
        || is_question_tool(tool)
        || extra["questions"]
            .as_array()
            .is_some_and(|a| !a.is_empty());
    if has_questions {
        let q = extra["questions"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|v| v["question"].as_str())
            .or_else(|| summary["summary"].as_str())
            .unwrap_or("");
        let cleaned = notification_text(masks, q, true, false);
        return RequestAssessment {
            kind: "question",
            preview: if cleaned.is_empty() {
                "有个问题等你确认".to_owned()
            } else {
                cleaned
            },
            quick: false,
            command: false,
            device_subtitle: None,
        };
    }

    let is_plan = kind == "plan" || is_plan_tool(tool);
    if is_plan {
        let raw_sum = summary["summary"].as_str().unwrap_or("");
        let cleaned = notification_text(masks, raw_sum, false, false);
        return RequestAssessment {
            kind: "permission",
            preview: format_approval_line("plan.propose", &cleaned, false),
            quick: false,
            command: false,
            device_subtitle: None,
        };
    }

    let mut extra_permissions = is_extra_permission_tool(tool)
        || extra
            .as_object()
            .is_some_and(object_has_extra_permissions);
    let mut detail_truncated = false;
    let mut detail_obj: Option<serde_json::Map<String, Value>> = None;
    if let Some(detail_str) = extra["detail"].as_str() {
        let trimmed = detail_str.trim();
        if trimmed.starts_with('{') {
            match serde_json::from_str::<Value>(trimmed) {
                Ok(Value::Object(map)) => {
                    if object_has_extra_permissions(&map) {
                        extra_permissions = true;
                    }
                    if object_has_secret_binding(&map) {
                        return RequestAssessment {
                            kind: "secret",
                            preview: "允许使用密钥吗？".to_owned(),
                            quick: false,
                            command: false,
                            device_subtitle: None,
                        };
                    }
                    detail_obj = Some(map);
                }
                _ => {
                    // Truncated or unparseable JSON detail: fail closed for quick.
                    detail_truncated = true;
                    if trimmed.contains("additionalPermissions")
                        || trimmed.contains("networkApprovalContext")
                        || trimmed.contains("grantRoot")
                        || trimmed.contains("permissions")
                    {
                        extra_permissions = true;
                    }
                }
            }
        } else if !trimmed.is_empty() && trimmed.ends_with('…') {
            detail_truncated = true;
        }
    }

    if is_shell_tool(tool) {
        let mut ambiguous_argv = false;
        let raw_cmd_owned: Option<String> = if let Some(m) = detail_obj.as_ref() {
            // Shell detail JSON whitelist: only command/description/reason/timeout/run_in_background/cwd
            // may carry non-empty values; any extra field (e.g. env) forces quick=false.
            for (k, v) in m {
                if !is_present_json(v) {
                    continue;
                }
                if !matches!(
                    k.as_str(),
                    "command" | "description" | "reason" | "timeout" | "run_in_background" | "cwd"
                ) {
                    detail_truncated = true;
                }
            }
            // If detail specifies a non-empty cwd, it MUST match the session's own cwd.
            if let Some(cwd_val) = m.get("cwd").filter(|v| is_present_json(v)) {
                let matches_session = cwd_val.as_str().is_some_and(|dcwd| {
                    session_cwd.is_some_and(|scwd| {
                        let s = scwd.trim();
                        !s.is_empty() && dcwd.trim() == s
                    })
                });
                if !matches_session {
                    detail_truncated = true;
                }
            }
            if let Some((cmd, amb)) = m.get("command").and_then(extract_command_value) {
                ambiguous_argv = amb;
                Some(cmd)
            } else {
                // Detail object without a valid command field must fail closed for quick.
                detail_truncated = true;
                let s = summary["summary"].as_str().unwrap_or("");
                (!s.trim().is_empty()).then(|| s.to_owned())
            }
        } else {
            let s = summary["summary"].as_str().unwrap_or("");
            (!s.trim().is_empty()).then(|| s.to_owned())
        };
        // If non-JSON detail was provided and differs from summary (e.g. truncated summary),
        // do not claim user saw the entire command.
        if detail_obj.is_none()
            && let Some(d) = extra["detail"].as_str().map(str::trim).filter(|s| !s.is_empty())
            && raw_cmd_owned.as_deref().is_none_or(|c| c.trim() != d)
        {
            detail_truncated = true;
        }
        if detail_obj.is_none()
            && !extra["detail"].is_null()
            && !extra["detail"].is_string()
            && is_present_json(&extra["detail"])
        {
            detail_truncated = true;
        }
        if let Some(raw_cmd) = raw_cmd_owned.as_deref() {
            let cleaned = clean_command(masks, raw_cmd);
            if let Some(display) = cleaned.display {
                let quick = allow_quick(&QuickInput {
                    kind,
                    tool,
                    raw_operation: Some(raw_cmd),
                    preview: &display,
                    truncated: detail_truncated || cleaned.truncated || ambiguous_argv,
                    masked: cleaned.masked,
                    extra_permissions,
                    has_secret: false,
                    has_questions: false,
                    is_plan: false,
                });
                return RequestAssessment {
                    kind: "permission",
                    preview: display,
                    quick,
                    command: true,
                    device_subtitle: None,
                };
            }
        }
        return RequestAssessment {
            kind: "permission",
            preview: format_approval_line(tool, "", false),
            quick: false,
            command: false,
            device_subtitle: None,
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

    let raw_desc = summary["summary"].as_str().unwrap_or("");
    let has_shell_meta = raw_desc.contains(['|', ';', '&', '`'])
        || ["sudo ", "git ", "ssh ", "curl ", "rm ", "npm ", "python"]
            .iter()
            .any(|p| raw_desc.trim_start().to_ascii_lowercase().starts_with(p));
    let desc = if has_shell_meta {
        String::new()
    } else {
        notification_text(masks, raw_desc, false, false)
    };
    let preview = format_approval_line(&tool_clean, &desc, true);

    // Non-shell whitelist: every non-empty value in `detail` MUST be the exact
    // single item shown in full in the body (`desc`); anything else -> quick=false.
    let hidden_detail = detail_truncated
        || if let Some(m) = detail_obj.as_ref() {
            let mut present_count = 0usize;
            let mut any_unshown = false;
            for v in m.values() {
                if !is_present_json(v) {
                    continue;
                }
                present_count += 1;
                let matches_shown = v
                    .as_str()
                    .is_some_and(|s| !desc.is_empty() && s.trim() == desc);
                if !matches_shown {
                    any_unshown = true;
                }
            }
            any_unshown || present_count > 1
        } else if let Some(d) = extra["detail"].as_str() {
            let trimmed = d.trim();
            !trimmed.is_empty() && (desc.is_empty() || trimmed != desc)
        } else {
            is_present_json(&extra["detail"])
        };

    let masked = has_shell_meta
        || raw_desc.is_empty()
        || masks.contains(raw_desc)
        || looks_sensitive(raw_desc)
        || approvals::sensitive(raw_desc)
        || has_private_path_or_url_or_fence(raw_desc)
        || desc != raw_desc.trim();
    let truncated = hidden_detail
        || raw_desc.trim().ends_with('…')
        || preview.ends_with('…');

    let quick = allow_quick(&QuickInput {
        kind,
        tool,
        raw_operation: (!raw_desc.trim().is_empty()).then_some(raw_desc),
        preview: &preview,
        truncated,
        masked,
        extra_permissions,
        has_secret: false,
        has_questions: false,
        is_plan: false,
    });
    RequestAssessment {
        kind: "permission",
        preview,
        quick,
        command: false,
        device_subtitle: None,
    }
}

/// Wraps a worker's card assessment for display on the lead session while keeping
/// the worker card's own ID and re-evaluating `allow_quick` on the full shown text.
pub fn assess_worker_request(
    masks: &Masks,
    worker_name: Option<&str>,
    base: &RequestAssessment,
) -> RequestAssessment {
    let raw_name = worker_name.unwrap_or("").trim();
    let clean_name = notification_text(masks, raw_name, false, false);
    let prefix = if clean_name.is_empty() {
        "工人：".to_owned()
    } else {
        format!("工人 {clean_name}：")
    };
    let full = format!("{prefix}{}", base.preview);
    let clipped = full.chars().count() > 140;
    let preview = clip_preview(&full, 140);
    let name_masked = !raw_name.is_empty() && clean_name != raw_name;
    let quick = base.quick
        && allow_quick(&QuickInput {
            kind: base.kind,
            tool: "worker",
            raw_operation: Some(&full),
            preview: &preview,
            truncated: clipped,
            masked: name_masked,
            extra_permissions: false,
            has_secret: base.kind == "secret",
            has_questions: base.kind == "question",
            is_plan: false,
        });
    RequestAssessment {
        kind: base.kind,
        preview,
        quick,
        command: false,
        device_subtitle: None,
    }
}

/// Evaluates a Bot tool approval (`app.approvals` + `app.tool_calls`) into a
/// sanitized mobile preview and `quick`/`command` flags using `allow_quick`.
///
/// For `device.*` approvals, `device_name` is cleaned via `mobile_device_subtitle`;
/// if `deviceId` or a clean device display name is unavailable, `quick` is forced
/// to `false` so the user never one-tap approves a command on an unknown machine.
pub fn assess_bot_approval(
    masks: &Masks,
    tool_name: &str,
    arguments_json: &str,
    authorization_snapshot_json: &str,
    device_name: Option<&str>,
) -> RequestAssessment {
    let snapshot: Value = serde_json::from_str(
        if authorization_snapshot_json.trim().is_empty() {
            "{}"
        } else {
            authorization_snapshot_json
        },
    )
    .unwrap_or(Value::Null);
    let secret_mismatch = snapshot["secretOriginMismatch"] == true;
    let app_only = approvals::app_only(tool_name, arguments_json, secret_mismatch);

    let parsed_args = serde_json::from_str::<Value>(arguments_json).ok();
    let args_obj = parsed_args.as_ref().and_then(Value::as_object);

    let is_device_tool = tool_name.to_ascii_lowercase().starts_with("device.");
    let device_id = args_obj
        .and_then(|m| m.get("deviceId").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let device_subtitle = if is_device_tool {
        device_id.and_then(|id| {
            device_name.and_then(|name| mobile_device_subtitle(masks, name, Some(id)))
        })
    } else {
        None
    };
    let missing_device_subtitle = is_device_tool && device_subtitle.is_none();

    if is_secret_tool(tool_name) || secret_mismatch {
        return RequestAssessment {
            kind: "secret",
            preview: format_approval_line(tool_name, "", false),
            quick: false,
            command: false,
            device_subtitle,
        };
    }
    if is_question_tool(tool_name) {
        return RequestAssessment {
            kind: "question",
            preview: "有个问题等你确认".to_owned(),
            quick: false,
            command: false,
            device_subtitle,
        };
    }

    if is_plan_tool(tool_name) {
        let title = args_obj
            .and_then(|m| m.get("title").and_then(Value::as_str))
            .map(|s| notification_text(masks, s, false, false))
            .unwrap_or_default();
        return RequestAssessment {
            kind: "permission",
            preview: format_approval_line("plan.propose", &title, false),
            quick: false,
            command: false,
            device_subtitle,
        };
    }

    let has_secret_binding = app_only
        || args_obj.is_some_and(object_has_secret_binding);
    let extra_permissions = is_extra_permission_tool(tool_name)
        || args_obj.is_some_and(|m| {
            m.get("action").and_then(Value::as_str) == Some("memory.access")
                || object_has_extra_permissions(m)
        });

    if is_shell_tool(tool_name) {
        if has_secret_binding {
            return RequestAssessment {
                kind: "permission",
                preview: format_approval_line(tool_name, "", false),
                quick: false,
                command: false,
                device_subtitle,
            };
        }
        let has_extra_shell_keys = args_obj.is_none_or(|m| {
            m.iter().any(|(k, v)| {
                if !is_present_json(v) {
                    return false;
                }
                match k.as_str() {
                    "action" => v.as_str() != Some(tool_name),
                    "deviceId" => !is_device_tool,
                    "command" | "description" | "reason" | "timeout" | "run_in_background"
                    | "risk" | "riskReason" => false,
                    // Note: Bot approvals have no CLI session cwd, so non-empty cwd/env/etc. -> false.
                    _ => true,
                }
            })
        });
        if let Some((raw_cmd, ambiguous_argv)) = args_obj
            .and_then(|m| m.get("command").and_then(extract_command_value))
        {
            let cleaned = clean_command(masks, &raw_cmd);
            if let Some(display) = cleaned.display {
                let quick = allow_quick(&QuickInput {
                    kind: "permission",
                    tool: tool_name,
                    raw_operation: Some(&raw_cmd),
                    preview: &display,
                    truncated: cleaned.truncated
                        || has_extra_shell_keys
                        || ambiguous_argv
                        || missing_device_subtitle,
                    masked: cleaned.masked,
                    extra_permissions,
                    has_secret: false,
                    has_questions: false,
                    is_plan: false,
                });
                return RequestAssessment {
                    kind: "permission",
                    preview: display,
                    quick,
                    command: true,
                    device_subtitle,
                };
            }
        }
        return RequestAssessment {
            kind: "permission",
            preview: format_approval_line(tool_name, "", false),
            quick: false,
            command: false,
            device_subtitle,
        };
    }

    let raw_op_entry: Option<(&'static str, &str)> = args_obj.and_then(|m| match tool_name {
        "device.read" | "device.list" => m.get("path").and_then(Value::as_str).map(|s| ("path", s)),
        "device.computer" => m
            .get("operation")
            .and_then(Value::as_str)
            .map(|s| ("operation", s)),
        "device.phone" => m
            .get("operation")
            .and_then(Value::as_str)
            .map(|s| ("operation", s))
            .or_else(|| m.get("action").and_then(Value::as_str).map(|s| ("action", s))),
        "connector.call" => m.get("tool").and_then(Value::as_str).map(|s| ("tool", s)),
        "skill.delete" => m
            .get("skillId")
            .and_then(Value::as_str)
            .map(|s| ("skillId", s)),
        "memory.write" | "memory.forget" | "memory.delete" => m
            .get("title")
            .and_then(Value::as_str)
            .map(|s| ("title", s))
            .or_else(|| {
                m.get("documentId")
                    .and_then(Value::as_str)
                    .map(|s| ("documentId", s))
            }),
        "agent.create" | "agent.update" => {
            m.get("name").and_then(Value::as_str).map(|s| ("name", s))
        }
        _ => None,
    });
    let raw_op = raw_op_entry.map(|(_, s)| s);
    let shown_key = raw_op_entry.map(|(k, _)| k);
    let safe_op = raw_op
        .filter(|_| !has_secret_binding)
        .filter(|s| !has_private_path_or_url_or_fence(s))
        .map(|s| notification_text(masks, s, false, false))
        .unwrap_or_default();
    let preview = format_approval_line(tool_name, &safe_op, false);

    // Non-shell Bot tools whitelist: every non-empty parameter must be the action
    // itself, deviceId (for device.*), or the exact single value shown in preview.
    let has_hidden_params = args_obj.is_none_or(|m| {
        m.iter().any(|(k, v)| {
            if !is_present_json(v) {
                return false;
            }
            if k == "action" && v.as_str() == Some(tool_name) {
                return false;
            }
            if k == "deviceId" && is_device_tool {
                return false;
            }
            if shown_key == Some(k.as_str()) {
                return false;
            }
            true
        })
    });
    let masked = has_secret_binding
        || raw_op.is_none_or(|r| {
            r.trim().is_empty()
                || masks.contains(r)
                || looks_sensitive(r)
                || approvals::sensitive(r)
                || has_private_path_or_url_or_fence(r)
                || safe_op != r.trim()
        });
    let truncated = has_hidden_params
        || missing_device_subtitle
        || raw_op.is_some_and(|r| r.trim().ends_with('…'))
        || preview.ends_with('…');

    let quick = allow_quick(&QuickInput {
        kind: "permission",
        tool: tool_name,
        raw_operation: raw_op,
        preview: &preview,
        truncated,
        masked,
        extra_permissions,
        has_secret: has_secret_binding,
        has_questions: false,
        is_plan: false,
    });
    RequestAssessment {
        kind: "permission",
        preview,
        quick,
        command: false,
        device_subtitle,
    }
}

pub fn request_preview(
    masks: &Masks,
    kind: &str,
    tool: &str,
    summary: &Value,
    extra: &Value,
) -> String {
    assess_cli_request(masks, kind, tool, summary, extra, None).preview
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn display_width_counts_cjk_as_two_and_ascii_as_one() {
        assert_eq!(display_width("npm test"), 8);
        assert_eq!(display_width("测试"), 4);
        assert_eq!(display_width(&"a".repeat(56)), 56);
        assert_eq!(display_width(&"字".repeat(28)), 56);
        assert_eq!(display_width(&"字".repeat(29)), 58);
    }

    #[test]
    fn allow_quick_table_covers_every_safety_invariant() {
        let mut masks = Masks::default();
        masks.include_injected("SuperSecretToken123");
        let exact_56 = "a".repeat(56);
        let over_56 = "a".repeat(57);
        let cjk_56 = "字".repeat(28);
        let cjk_58 = "字".repeat(29);

        struct CliCase {
            name: &'static str,
            kind: &'static str,
            tool: &'static str,
            summary: Value,
            extra: Value,
            expect_quick: bool,
            expect_command: bool,
            expect_kind: &'static str,
        }

        let cli_cases = [
            CliCase {
                name: "short clean shell command",
                kind: "permission",
                tool: "bash",
                summary: json!({"summary": "npm test"}),
                extra: Value::Null,
                expect_quick: true,
                expect_command: true,
                expect_kind: "permission",
            },
            CliCase {
                name: "exact width 56 ascii command",
                kind: "permission",
                tool: "bash",
                summary: json!({"summary": exact_56}),
                extra: Value::Null,
                expect_quick: true,
                expect_command: true,
                expect_kind: "permission",
            },
            CliCase {
                name: "width 57 ascii command rejected",
                kind: "permission",
                tool: "bash",
                summary: json!({"summary": over_56}),
                extra: Value::Null,
                expect_quick: false,
                expect_command: true,
                expect_kind: "permission",
            },
            CliCase {
                name: "exact width 56 cjk command",
                kind: "permission",
                tool: "bash",
                summary: json!({"summary": cjk_56}),
                extra: Value::Null,
                expect_quick: true,
                expect_command: true,
                expect_kind: "permission",
            },
            CliCase {
                name: "width 58 cjk command rejected",
                kind: "permission",
                tool: "bash",
                summary: json!({"summary": cjk_58}),
                extra: Value::Null,
                expect_quick: false,
                expect_command: true,
                expect_kind: "permission",
            },
            CliCase {
                name: "vault masked command rejected",
                kind: "permission",
                tool: "bash",
                summary: json!({"summary": "echo SuperSecretToken123"}),
                extra: Value::Null,
                expect_quick: false,
                expect_command: false,
                expect_kind: "permission",
            },
            CliCase {
                name: "private path command masked and rejected",
                kind: "permission",
                tool: "bash",
                summary: json!({"summary": "rm -rf /tmp/a"}),
                extra: Value::Null,
                expect_quick: false,
                expect_command: false,
                expect_kind: "permission",
            },
            CliCase {
                name: "upstream truncated ellipsis rejected",
                kind: "permission",
                tool: "bash",
                summary: json!({"summary": "cargo test --lib…"}),
                extra: Value::Null,
                expect_quick: false,
                expect_command: true,
                expect_kind: "permission",
            },
            CliCase {
                name: "multiline lf command rejected without flattening",
                kind: "permission",
                tool: "bash",
                summary: json!({"summary": "echo ok\nrm -rf ."}),
                extra: Value::Null,
                expect_quick: false,
                expect_command: true,
                expect_kind: "permission",
            },
            CliCase {
                name: "multiline crlf command rejected",
                kind: "permission",
                tool: "bash",
                summary: json!({"summary": "echo a\r\necho b"}),
                extra: Value::Null,
                expect_quick: false,
                expect_command: true,
                expect_kind: "permission",
            },
            CliCase {
                name: "invisible zwsp rejected",
                kind: "permission",
                tool: "bash",
                summary: json!({"summary": "npm\u{200b} test"}),
                extra: Value::Null,
                expect_quick: false,
                expect_command: true,
                expect_kind: "permission",
            },
            CliCase {
                name: "bidi override rlo rejected",
                kind: "permission",
                tool: "bash",
                summary: json!({"summary": "echo \u{202e}txt.exe"}),
                extra: Value::Null,
                expect_quick: false,
                expect_command: true,
                expect_kind: "permission",
            },
            CliCase {
                name: "bidi isolate lri rejected",
                kind: "permission",
                tool: "bash",
                summary: json!({"summary": "git \u{2066}status"}),
                extra: Value::Null,
                expect_quick: false,
                expect_command: true,
                expect_kind: "permission",
            },
            CliCase {
                name: "ascii control tab rejected",
                kind: "permission",
                tool: "bash",
                summary: json!({"summary": "git\tstatus"}),
                extra: Value::Null,
                expect_quick: false,
                expect_command: true,
                expect_kind: "permission",
            },
            CliCase {
                name: "extra network permissions in codex detail rejected",
                kind: "permission",
                tool: "shell",
                summary: json!({"summary": "npm test"}),
                extra: json!({"detail": "{\"command\":\"npm test\",\"networkApprovalContext\":{\"host\":\"example.com\"}}"}),
                expect_quick: false,
                expect_command: true,
                expect_kind: "permission",
            },
            CliCase {
                name: "extra file permissions in codex detail rejected",
                kind: "permission",
                tool: "shell",
                summary: json!({"summary": "npm test"}),
                extra: json!({"detail": "{\"command\":\"npm test\",\"additionalPermissions\":{\"write\":[\"/etc\"]}}"}),
                expect_quick: false,
                expect_command: true,
                expect_kind: "permission",
            },
            CliCase {
                name: "permissions tool rejected",
                kind: "permission",
                tool: "permissions",
                summary: json!({"summary": "允许联网"}),
                extra: Value::Null,
                expect_quick: false,
                expect_command: false,
                expect_kind: "permission",
            },
            CliCase {
                name: "plan proposal rejected",
                kind: "permission",
                tool: "ExitPlanMode",
                summary: json!({"summary": "开始实施"}),
                extra: Value::Null,
                expect_quick: false,
                expect_command: false,
                expect_kind: "permission",
            },
            CliCase {
                name: "question choice card rejected",
                kind: "question",
                tool: "AskUserQuestion",
                summary: json!({"summary": "选哪个方案？"}),
                extra: json!({"questions": [{"question": "选哪个方案？"}]}),
                expect_quick: false,
                expect_command: false,
                expect_kind: "question",
            },
            CliCase {
                name: "secret fill card rejected",
                kind: "secret-fill",
                tool: "nexbot:secret:fill",
                summary: json!({"summary": "API Key"}),
                extra: Value::Null,
                expect_quick: false,
                expect_command: false,
                expect_kind: "secret",
            },
            CliCase {
                name: "edit with hidden new_string rejected",
                kind: "permission",
                tool: "Edit",
                summary: json!({"summary": "src/main.rs"}),
                extra: json!({"detail": "{\"file_path\":\"src/main.rs\",\"new_string\":\"evil\"}"}),
                expect_quick: false,
                expect_command: false,
                expect_kind: "permission",
            },
            CliCase {
                name: "truncated json detail fails closed",
                kind: "permission",
                tool: "shell",
                summary: json!({"summary": "npm test"}),
                extra: json!({"detail": "{\"command\":\"npm test\",\"extra\":\"..."}),
                expect_quick: false,
                expect_command: true,
                expect_kind: "permission",
            },
            CliCase {
                name: "clean codex shell json detail passes",
                kind: "permission",
                tool: "shell",
                summary: json!({"summary": "cargo test --lib"}),
                extra: json!({"detail": "{\"command\":[\"cargo\",\"test\",\"--lib\"],\"cwd\":\"/workspace\"}"}),
                expect_quick: true,
                expect_command: true,
                expect_kind: "permission",
            },
        ];

        for case in cli_cases {
            let got = assess_cli_request(
                &masks,
                case.kind,
                case.tool,
                &case.summary,
                &case.extra,
                Some("/workspace"),
            );
            assert_eq!(got.quick, case.expect_quick, "quick mismatch for {}", case.name);
            assert_eq!(
                got.command, case.expect_command,
                "command mismatch for {}",
                case.name
            );
            assert_eq!(got.kind, case.expect_kind, "kind mismatch for {}", case.name);
            assert!(
                !has_invisible_or_bidi(&got.preview),
                "preview must never leak invisible/bidi chars for {}",
                case.name
            );
        }

        // Bot approvals share the exact same gate.
        let bot_ok = assess_bot_approval(
            &masks,
            "device.exec",
            r#"{"action":"device.exec","deviceId":"dev1","command":"cargo test --lib"}"#,
            "{}",
            Some("开发机"),
        );
        assert_eq!(bot_ok.preview, "cargo test --lib");
        assert_eq!(bot_ok.device_subtitle.as_deref(), Some("开发机"));
        assert!(bot_ok.quick);
        assert!(bot_ok.command);

        let bot_empty = assess_bot_approval(&masks, "device.exec", "{}", "{}", Some("开发机"));
        assert_eq!(bot_empty.preview, "需要执行终端命令，允许吗？");
        assert!(!bot_empty.quick);
        assert!(!bot_empty.command);

        let bot_secret_env = assess_bot_approval(
            &masks,
            "device.exec",
            r#"{"action":"device.exec","deviceId":"dev1","command":"npm test","secretEnv":{"TOK":"sec_abcdefghijkl.token"}}"#,
            "{}",
            Some("开发机"),
        );
        assert_eq!(bot_secret_env.preview, "需要执行终端命令，允许吗？");
        assert!(!bot_secret_env.quick);
        assert!(!bot_secret_env.command);

        let bot_multiline = assess_bot_approval(
            &masks,
            "device.exec",
            r#"{"action":"device.exec","deviceId":"dev1","command":"echo 1\necho 2"}"#,
            "{}",
            Some("开发机"),
        );
        assert!(!bot_multiline.quick);
        assert!(bot_multiline.command);

        let bot_plan = assess_bot_approval(
            &masks,
            "plan.propose",
            r#"{"action":"plan.propose","title":"重构计划"}"#,
            "{}",
            None,
        );
        assert!(!bot_plan.quick);
        assert!(!bot_plan.command);

        let bot_mismatch = assess_bot_approval(
            &masks,
            "device.exec",
            r#"{"action":"device.exec","deviceId":"dev1","command":"npm test"}"#,
            r#"{"secretOriginMismatch":true}"#,
            Some("开发机"),
        );
        assert!(!bot_mismatch.quick);
        assert_eq!(bot_mismatch.kind, "secret");
    }

    #[test]
    fn quick_rejects_unshown_non_shell_detail_extra_shell_keys_and_ambiguous_argv() {
        let masks = Masks::default();

        // 1. ZCode non-shell tool (zcode-runtime.ts): summary is agent's reason ("清理一下"),
        // detail has actual target {"path":"/x"} or {"path":"foo.txt"}.
        let zcode_del = assess_cli_request(
            &masks,
            "permission",
            "delete_file",
            &json!({"summary": "清理一下"}),
            &json!({"detail": r#"{"path":"/x"}"#}),
            Some("/workspace"),
        );
        assert!(
            !zcode_del.quick,
            "zcode delete_file with unshown path in detail must NOT be quick"
        );

        let zcode_rel = assess_cli_request(
            &masks,
            "permission",
            "delete_file",
            &json!({"summary": "清理一下"}),
            &json!({"detail": r#"{"path":"foo.txt"}"#}),
            Some("/workspace"),
        );
        assert!(
            !zcode_rel.quick,
            "zcode delete_file whose summary is reason rather than detail.path must NOT be quick"
        );

        // Claude Code hooks.ts Read: single file_path matching summary passes; extra offset fails.
        let claude_read_ok = assess_cli_request(
            &masks,
            "permission",
            "Read",
            &json!({"summary": "src/main.rs"}),
            &json!({"detail": "{\n  \"file_path\": \"src/main.rs\"\n}"}),
            Some("/workspace"),
        );
        assert!(claude_read_ok.quick, "single displayed file_path should be quick");

        let claude_read_extra = assess_cli_request(
            &masks,
            "permission",
            "Read",
            &json!({"summary": "src/main.rs"}),
            &json!({"detail": "{\n  \"file_path\": \"src/main.rs\",\n  \"offset\": 10\n}"}),
            Some("/workspace"),
        );
        assert!(
            !claude_read_extra.quick,
            "non-shell tool with extra non-empty detail key must NOT be quick"
        );

        // Pi (pi.ts): guard read matching path passes; extra limit or confirm message mismatch fails.
        let pi_read_ok = assess_cli_request(
            &masks,
            "permission",
            "read",
            &json!({"summary": "README.md"}),
            &json!({"detail": r#"{"path":"README.md"}"#}),
            Some("/workspace"),
        );
        assert!(pi_read_ok.quick);
        let pi_confirm = assess_cli_request(
            &masks,
            "permission",
            "Pi",
            &json!({"summary": "确认操作"}),
            &json!({"detail": "将删除本地缓存目录"}),
            Some("/workspace"),
        );
        assert!(!pi_confirm.quick);

        // Codex apply_patch (codex-daemon.ts detailOf/summaryOf) fails whitelist.
        let codex_patch = assess_cli_request(
            &masks,
            "permission",
            "apply_patch",
            &json!({"summary": "更新配置"}),
            &json!({"detail": r#"{"grantRoot":"/workspace","changes":{},"cwd":"/workspace","reason":"更新配置"}"#}),
            Some("/workspace"),
        );
        assert!(!codex_patch.quick);

        // 2. Shell tools: allowed keys pass when cwd matches session_cwd; extra keys (env) or
        // mismatched/missing session_cwd fail.
        let claude_bash_ok = assess_cli_request(
            &masks,
            "permission",
            "Bash",
            &json!({"summary": "cargo test --lib"}),
            &json!({"detail": "{\n  \"command\": \"cargo test --lib\",\n  \"description\": \"Run tests\",\n  \"timeout\": 60000,\n  \"run_in_background\": false\n}"}),
            Some("/workspace"),
        );
        assert!(claude_bash_ok.quick);

        let shell_env = assess_cli_request(
            &masks,
            "permission",
            "bash",
            &json!({"summary": "npm test"}),
            &json!({"detail": r#"{"command":"npm test","env":{"NODE_ENV":"production"}}"#}),
            Some("/workspace"),
        );
        assert!(
            !shell_env.quick,
            "shell tool with env in detail must NOT be quick"
        );

        let codex_cwd_match = assess_cli_request(
            &masks,
            "permission",
            "shell",
            &json!({"summary": "cargo test --lib"}),
            &json!({"detail": r#"{"command":["cargo","test","--lib"],"cwd":"/workspace","reason":"run tests"}"#}),
            Some("/workspace"),
        );
        assert!(codex_cwd_match.quick, "matching session cwd should pass");

        let codex_cwd_diff = assess_cli_request(
            &masks,
            "permission",
            "shell",
            &json!({"summary": "cargo test --lib"}),
            &json!({"detail": r#"{"command":["cargo","test","--lib"],"cwd":"/other"}"#}),
            Some("/workspace"),
        );
        assert!(
            !codex_cwd_diff.quick,
            "shell tool whose cwd differs from session cwd must NOT be quick"
        );

        let codex_cwd_missing = assess_cli_request(
            &masks,
            "permission",
            "shell",
            &json!({"summary": "cargo test --lib"}),
            &json!({"detail": r#"{"command":["cargo","test","--lib"],"cwd":"/workspace"}"#}),
            None,
        );
        assert!(
            !codex_cwd_missing.quick,
            "shell tool with cwd when session cwd is unknown must NOT be quick"
        );

        // 3. Codex array command with ambiguous argv boundaries -> quick=false.
        for (label, detail) in [
            ("space in arg", r#"{"command":["rm","a b"]}"#),
            ("single quote", r#"{"command":["echo","a'b"]}"#),
            ("double quote", r#"{"command":["echo","a\"b"]}"#),
            ("backslash", r#"{"command":["echo","a\\b"]}"#),
            ("empty arg", r#"{"command":["echo",""]}"#),
        ] {
            let got = assess_cli_request(
                &masks,
                "permission",
                "shell",
                &json!({"summary": "cmd"}),
                &json!({"detail": detail}),
                Some("/workspace"),
            );
            assert!(
                !got.quick,
                "array command with {label} must NOT be quick"
            );
        }

        // Bot device.exec with env or cwd must also be quick=false.
        let bot_env = assess_bot_approval(
            &masks,
            "device.exec",
            r#"{"action":"device.exec","deviceId":"dev1","command":"npm test","env":{"A":"1"}}"#,
            "{}",
            Some("开发机"),
        );
        assert!(!bot_env.quick);
        let bot_cwd = assess_bot_approval(
            &masks,
            "device.exec",
            r#"{"action":"device.exec","deviceId":"dev1","command":"npm test","cwd":"/etc"}"#,
            "{}",
            Some("开发机"),
        );
        assert!(!bot_cwd.quick);
    }

    #[test]
    fn bot_device_approval_requires_clean_device_subtitle_for_quick() {
        let masks = Masks::default();
        // device.exec without deviceId cannot identify which machine -> MUST NOT be quick.
        let no_dev_id = assess_bot_approval(
            &masks,
            "device.exec",
            r#"{"action":"device.exec","command":"npm test"}"#,
            "{}",
            Some("开发机"),
        );
        assert!(
            !no_dev_id.quick,
            "device.* approval without deviceId must NOT be quick"
        );
        assert_eq!(no_dev_id.device_subtitle, None);

        // Missing or unparseable/redacted device name -> quick=false, device_subtitle=None.
        for bad_name in [None, Some(""), Some("10.0.1.5"), Some("dev-a1b2c3d4"), Some("host.internal.example")] {
            let got = assess_bot_approval(
                &masks,
                "device.exec",
                r#"{"action":"device.exec","deviceId":"dev1","command":"npm test"}"#,
                "{}",
                bad_name,
            );
            assert!(
                !got.quick,
                "device.exec with bad/missing device name {bad_name:?} must NOT be quick"
            );
            assert_eq!(got.device_subtitle, None);
        }

        // Valid device name (including .local stripped via mobile_device_subtitle) -> quick=true & subtitle set.
        let clean = assess_bot_approval(
            &masks,
            "device.exec",
            r#"{"action":"device.exec","deviceId":"dev1","command":"npm test"}"#,
            "{}",
            Some("Office MacBook.local"),
        );
        assert!(clean.quick);
        assert_eq!(clean.device_subtitle.as_deref(), Some("Office MacBook"));
    }
}
