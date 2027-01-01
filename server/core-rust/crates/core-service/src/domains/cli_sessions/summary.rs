use core_domain::domains::{
    approvals::sensitive, cli_sessions::session_key, library::projects::folder as library_folder,
    memory::permission_memory,
};
use core_store::domains::cli_sessions::{CliSessionMatterRow, CliSessionProjectContext};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// Cap per list frame so 900+ session lists stay fast and compact (<= ~16 KB raw).
pub(super) const LAST_SUMMARY_BATCH_LIMIT: usize = 200;
/// UTF-16 code unit cap matching `CLI_LIMITS.lastSummary` and `core-store/events.rs`.
const LAST_SUMMARY_MAX_UTF16: usize = 120;
const TITLE_MAX_UTF16: usize = 300;
/// UTF-16 code unit cap matching `CLI_LIMITS.projectName`.
const PROJECT_NAME_MAX_UTF16: usize = 40;
/// Minimum chars before stopping at the first sentence of a brief.
const SHORT_BRIEF_MIN_CHARS: usize = 10;
const DAILY: &str = "日常";
const MATTER_BOOK_PREFIX: &str = "事项 · ";
/// Minimum distinct turns from a session in a matter before using that matter's brief.
const MATTER_BRIEF_MIN_TURNS: usize = 2;
/// If a session's latest activity is more than 2 hours newer than the matter's update time, treat the matter brief as stale.
const MATTER_BRIEF_MAX_LAG_MS: i64 = 2 * 3_600_000;
/// Exact reply tail cap in `cli-agents-node/turn-ledger.ts` (matching TS `attention.ts` `> 400`).
const LEDGER_REPLY_LIMIT: usize = 400;

fn clip_summary(text: &str) -> String {
    if text.encode_utf16().count() <= LAST_SUMMARY_MAX_UTF16 {
        return text.to_owned();
    }
    let budget = LAST_SUMMARY_MAX_UTF16.saturating_sub(1);
    let mut out = String::new();
    let mut units = 0usize;
    for ch in text.chars() {
        let ch_units = ch.len_utf16();
        if units + ch_units > budget {
            break;
        }
        out.push(ch);
        units += ch_units;
    }
    out.push('…');
    out
}

fn has_cjk(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(c as u32, 0x3400..=0x9FFF | 0xF900..=0xFAFF))
}

fn split_sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut iter = text.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        let boundary = matches!(ch, '。' | '！' | '？' | '；')
            || (matches!(ch, '!' | '?' | ';')
                && iter.peek().is_some_and(|(_, next)| next.is_whitespace()));
        if boundary {
            let end = idx + ch.len_utf8();
            let piece = text[start..end].trim();
            if !piece.is_empty() {
                out.push(piece);
            }
            start = end;
        }
    }
    let tail = text[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn is_hollow_sentence(text: &str) -> bool {
    let trimmed = text.trim_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '，' | ',' | '。' | '！' | '!' | '.' | '：' | ':' | '；' | ';'
            )
    });
    if trimmed.is_empty() {
        return true;
    }
    let stripped = strip_hollow_opener(trimmed).trim_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '，' | ',' | '。' | '！' | '!' | '.' | '：' | ':' | '；' | ';'
            )
    });
    if stripped.is_empty() {
        return true;
    }
    matches!(
        stripped.to_ascii_lowercase().as_str(),
        "好的"
            | "好"
            | "收到"
            | "明白"
            | "了解"
            | "知道了"
            | "没问题"
            | "可以"
            | "行"
            | "嗯"
            | "已完成"
            | "完成"
            | "已处理"
            | "处理完毕"
            | "已结束"
            | "全部完成"
            | "好了"
            | "ok"
            | "okay"
            | "done"
            | "completed"
            | "sure"
            | "got it"
            | "understood"
            | "sounds good"
            | "alright"
            | "yes"
            | "yep"
    )
}

fn strip_hollow_opener_once(text: &str) -> Option<&str> {
    const ZH_OPENERS: &[&str] = &[
        "好的",
        "收到",
        "明白",
        "了解",
        "知道了",
        "没问题",
        "可以",
        "好",
        "行",
        "嗯",
    ];
    for opener in ZH_OPENERS {
        if let Some(rest) = text.strip_prefix(opener) {
            let trimmed = rest.trim_start_matches(|c: char| {
                c.is_whitespace()
                    || matches!(c, '，' | ',' | '：' | ':' | '；' | ';' | '！' | '!' | '。')
            });
            if trimmed.len() < rest.len() {
                return Some(trimmed);
            }
        }
    }
    for opener in ["已完成", "处理完毕", "好了"] {
        if let Some(rest) = text.strip_prefix(opener)
            && rest.chars().next().is_some_and(|c| {
                matches!(c, '，' | ',' | '：' | ':' | '；' | ';' | '！' | '!' | '。')
            })
        {
            let trimmed = rest
                .trim_start_matches(|c: char| {
                    matches!(c, '，' | ',' | '：' | ':' | '；' | ';' | '！' | '!' | '。')
                })
                .trim_start();
            return Some(trimmed);
        }
    }
    let lower = text.to_ascii_lowercase();
    for opener in [
        "sounds good",
        "understood",
        "completed",
        "alright",
        "got it",
        "okay",
        "sure",
        "done",
        "ok",
    ] {
        if lower.starts_with(opener) && text.is_char_boundary(opener.len()) {
            let rest = &text[opener.len()..];
            let trimmed = rest.trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, ',' | '.' | ':' | ';' | '!')
            });
            if trimmed.len() < rest.len() {
                return Some(trimmed);
            }
        }
    }
    None
}

fn strip_hollow_opener(text: &str) -> &str {
    let mut rest = text;
    for _ in 0..8 {
        let Some(next) = strip_hollow_opener_once(rest) else {
            break;
        };
        rest = next;
        if rest.is_empty() {
            break;
        }
    }
    rest
}

fn strip_code_fences(raw: &str) -> String {
    let mut out = Vec::new();
    let mut in_fence: Option<char> = None;
    for line in raw.lines() {
        let trimmed = line.trim_start();
        if let Some(marker) = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')
            && trimmed.chars().take_while(|c| *c == marker).count() >= 3
        {
            if in_fence == Some(marker) {
                in_fence = None;
            } else if in_fence.is_none() {
                in_fence = Some(marker);
            }
            continue;
        }
        if in_fence.is_none() {
            out.push(line);
        }
    }
    out.join("\n")
}

fn is_shell_inline_code(inner: &str) -> bool {
    let lower = inner.to_ascii_lowercase();
    inner.contains('/')
        || inner.contains('\\')
        || lower.contains("://")
        || inner.contains('|')
        || inner.contains(';')
        || inner.contains('&')
        || [
            "git ",
            "gh ",
            "nex ",
            "bash ",
            "sh ",
            "zsh ",
            "cmd ",
            "powershell ",
            "node ",
            "python ",
            "python3 ",
            "npm ",
            "pnpm ",
            "yarn ",
            "npx ",
            "cargo ",
            "go ",
            "curl ",
            "ssh ",
            "rm ",
            "cd ",
        ]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

const STRIPPED_MARKER: char = '\u{E000}';

fn strip_markdown_links(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(open_bracket) = rest.find('[') {
        let is_img = open_bracket > 0 && rest.as_bytes()[open_bracket - 1] == b'!';
        let prefix_end = if is_img {
            open_bracket - 1
        } else {
            open_bracket
        };
        let after_open = &rest[open_bracket + 1..];
        if let Some(close_bracket) = after_open.find(']')
            && after_open[close_bracket + 1..].starts_with('(')
            && let Some(close_paren) = after_open[close_bracket + 2..].find(')')
        {
            out.push_str(&rest[..prefix_end]);
            let label = after_open[..close_bracket].trim();
            if label.is_empty() {
                out.push(' ');
                out.push(STRIPPED_MARKER);
                out.push(' ');
            } else {
                out.push_str(label);
            }
            rest = &after_open[close_bracket + 2 + close_paren + 1..];
            continue;
        }
        out.push_str(&rest[..open_bracket + 1]);
        rest = after_open;
    }
    out.push_str(rest);
    out
}

fn is_local_path_token(word: &str) -> bool {
    word.starts_with("/Users/")
        || word.starts_with("/home/")
        || word.starts_with("/private/")
        || word.starts_with("/var/")
        || word.starts_with("/tmp/")
        || (word.len() > 2
            && word.as_bytes()[0].is_ascii_alphabetic()
            && word.as_bytes()[1] == b':'
            && word.as_bytes()[2] == b'\\')
}

fn strip_inline_code_and_urls_marked(line: &str) -> String {
    let linked = strip_markdown_links(line);
    let mut no_code = String::with_capacity(linked.len());
    let mut rest = linked.as_str();
    while let Some(open) = rest.find('`') {
        no_code.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        if let Some(close) = after.find('`') {
            let inner = &after[..close];
            if inner.chars().count() <= 40 && !is_shell_inline_code(inner) {
                no_code.push_str(inner);
            } else {
                no_code.push(' ');
                no_code.push(STRIPPED_MARKER);
                no_code.push(' ');
            }
            rest = &after[close + 1..];
        } else {
            no_code.push(' ');
            no_code.push(STRIPPED_MARKER);
            no_code.push(' ');
            rest = "";
            break;
        }
    }
    no_code.push_str(rest);
    let mut words: Vec<String> = Vec::new();
    for word in no_code.split_whitespace() {
        let lower = word.to_ascii_lowercase();
        if let Some(pos) = lower.find("http://").or_else(|| lower.find("https://")) {
            let before = &word[..pos];
            let url_tail = &word[pos..];
            let url_end = url_tail
                .char_indices()
                .find(|(_, c)| {
                    c.is_whitespace()
                        || matches!(c, '<' | '>' | '(' | ')' | '"' | '\'')
                        || (*c as u32) >= 0x3000
                })
                .map(|(i, _)| i)
                .unwrap_or(url_tail.len());
            let after = &url_tail[url_end..];
            let mut replaced = String::new();
            if !before.is_empty() {
                replaced.push_str(before);
                replaced.push(' ');
            }
            replaced.push(STRIPPED_MARKER);
            if !after.is_empty() {
                replaced.push(' ');
                replaced.push_str(after);
            }
            words.push(replaced);
        } else if is_local_path_token(word) {
            let path_end = word
                .char_indices()
                .find(|(_, c)| {
                    c.is_whitespace()
                        || matches!(c, '<' | '>' | '(' | ')' | '"' | '\'')
                        || (*c as u32) >= 0x3000
                })
                .map(|(i, _)| i)
                .unwrap_or(word.len());
            let after = &word[path_end..];
            let mut replaced = STRIPPED_MARKER.to_string();
            if !after.is_empty() {
                replaced.push(' ');
                replaced.push_str(after);
            }
            words.push(replaced);
        } else {
            words.push(word.to_owned());
        }
    }
    let joined = words.join(" ").replace("**", "").replace("__", "");
    strip_paren_marker_only(&joined)
}

fn strip_paren_marker_only(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open_idx) = rest.find(['(', '（']) {
        let open_ch = rest[open_idx..].chars().next().unwrap();
        let close_ch = if open_ch == '（' { '）' } else { ')' };
        let after_open = &rest[open_idx + open_ch.len_utf8()..];
        if let Some(close_rel) = after_open.find(close_ch) {
            let inner = after_open[..close_rel].trim();
            let stripped_inner = inner
                .trim_start_matches(|c: char| c.is_whitespace())
                .trim_start_matches("详见")
                .trim_start_matches("参考")
                .trim_start_matches("来源")
                .trim_start_matches("地址")
                .trim_start_matches("链接")
                .trim_start_matches("路径")
                .trim_start_matches('见')
                .trim_start_matches("see")
                .trim_start_matches("See")
                .trim_start_matches([':', '：', ' ']);
            if !stripped_inner.is_empty()
                && stripped_inner.contains(STRIPPED_MARKER)
                && stripped_inner.chars().all(|c| {
                    c == STRIPPED_MARKER
                        || c.is_whitespace()
                        || matches!(c, '，' | ',' | '、' | '/')
                })
            {
                out.push_str(&rest[..open_idx]);
                rest = &after_open[close_rel + close_ch.len_utf8()..];
                continue;
            }
        }
        out.push_str(&rest[..open_idx + open_ch.len_utf8()]);
        rest = after_open;
    }
    out.push_str(rest);
    out
}

fn strip_inline_code_and_urls(line: &str) -> String {
    normalize_visible_sentence(&strip_inline_code_and_urls_marked(line))
}

fn normalize_visible_sentence(raw: &str) -> String {
    let joined = raw
        .replace(STRIPPED_MARKER, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut out = String::with_capacity(joined.len());
    let chars: Vec<char> = joined.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        if ch == ' '
            && chars.get(i + 1).is_some_and(|next| {
                matches!(
                    next,
                    '，' | '。'
                        | '！'
                        | '？'
                        | '；'
                        | '：'
                        | '、'
                        | '）'
                        | '】'
                        | '》'
                        | '.'
                        | ','
                        | '!'
                        | '?'
                )
            })
        {
            continue;
        }
        out.push(ch);
    }
    out.trim().to_owned()
}

fn is_fragment_after_stripping(raw_sentence: &str, visible: &str) -> bool {
    if !raw_sentence.contains(STRIPPED_MARKER) {
        return false;
    }
    let trim_start = raw_sentence.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, '(' | '（' | '[' | '【' | '「' | '『' | '"' | '\'')
    });
    if trim_start.starts_with(STRIPPED_MARKER) {
        return true;
    }
    let trim_end = raw_sentence.trim_end_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '。' | '！'
                    | '？'
                    | '!'
                    | '?'
                    | '.'
                    | ','
                    | '，'
                    | '；'
                    | ';'
                    | '：'
                    | ':'
                    | '）'
                    | ')'
                    | ']'
                    | '】'
                    | '」'
                    | '』'
                    | '"'
                    | '\''
            )
    });
    if trim_end.ends_with(STRIPPED_MARKER) {
        return true;
    }
    const ZH_BEFORE: &[&str] = &[
        "指向",
        "位于",
        "详见",
        "参考",
        "来自",
        "配置为",
        "映射到",
        "改为",
        "设为",
        "替换为",
        "写入",
        "读自",
        "处于",
        "运行",
        "执行",
        "调用",
        "打开",
        "访问",
        "查看",
        "通过",
        "经过",
        "根据",
        "按照",
        "在",
        "把",
        "将",
        "对",
        "给",
        "向",
        "往",
        "从",
        "由",
        "用",
        "以",
        "为",
        "是",
        "见",
        "到",
    ];
    const ZH_AFTER: &[char] = &['的', '中', '里', '内', '上', '下', '前', '后', '处', '时'];
    const EN_BEFORE: &[&str] = &[
        "to", "at", "in", "on", "from", "for", "with", "via", "by", "of", "into", "onto", "as",
        "see", "use", "run", "is", "are", "was", "were",
    ];
    const EN_AFTER: &[&str] = &[
        "is", "are", "was", "were", "has", "have", "had", "in", "on", "at", "of", "to", "for",
    ];
    for (idx, _) in raw_sentence.match_indices(STRIPPED_MARKER) {
        let before = raw_sentence[..idx].trim_end();
        if ZH_BEFORE.iter().any(|kw| before.ends_with(kw)) {
            return true;
        }
        if let Some(last_word) = before.split_whitespace().last()
            && EN_BEFORE.contains(&last_word.to_ascii_lowercase().as_str())
        {
            return true;
        }
        let after = raw_sentence[idx + STRIPPED_MARKER.len_utf8()..].trim_start();
        if after.chars().next().is_some_and(|c| ZH_AFTER.contains(&c)) {
            return true;
        }
        if let Some(first_word) = after.split_whitespace().next()
            && EN_AFTER.contains(&first_word.to_ascii_lowercase().as_str())
        {
            return true;
        }
    }
    if !visible.ends_with(['。', '！', '？', '!', '?', '；', ';']) {
        let count = visible.chars().count();
        if if has_cjk(visible) {
            count < 8
        } else {
            count < 16
        } {
            return true;
        }
    }
    false
}

fn strip_list_marker(line: &str) -> &str {
    let s = line.trim_start();
    if let Some(rest) = s
        .strip_prefix("- ")
        .or_else(|| s.strip_prefix("* "))
        .or_else(|| s.strip_prefix("+ "))
        .or_else(|| s.strip_prefix("• "))
    {
        return rest.trim_start();
    }
    let digits = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 {
        let after = &s[digits..];
        if let Some(rest) = after
            .strip_prefix(". ")
            .or_else(|| after.strip_prefix(") "))
            .or_else(|| after.strip_prefix("、 "))
            .or_else(|| after.strip_prefix('、'))
        {
            return rest.trim_start();
        }
    }
    s
}

fn is_heading_or_table(raw_line: &str, trimmed: &str) -> bool {
    if raw_line.starts_with("    ") || raw_line.starts_with('\t') {
        return true;
    }
    if trimmed.starts_with('#') && trimmed.trim_start_matches('#').starts_with(' ') {
        return true;
    }
    if (trimmed.starts_with("**")
        && (trimmed.ends_with("**") || trimmed.ends_with("**:") || trimmed.ends_with("**：")))
        || (trimmed.starts_with("__")
            && (trimmed.ends_with("__") || trimmed.ends_with("__:") || trimmed.ends_with("__：")))
    {
        return true;
    }
    if trimmed.starts_with('|')
        || trimmed.starts_with("$ ")
        || trimmed.starts_with("> ")
        || trimmed.starts_with('{')
        || trimmed.starts_with("[{")
        || trimmed
            .chars()
            .all(|c| matches!(c, '-' | '=' | '*' | '_' | '|' | ':' | ' '))
    {
        return true;
    }
    false
}

fn strip_leading_memory_context(raw: &str) -> &str {
    let trimmed = raw.trim_start();
    if let Some(rest) = trimmed.strip_prefix("<nexbot-memory-context>")
        && let Some(end) = rest.find("</nexbot-memory-context>")
    {
        return rest[end + "</nexbot-memory-context>".len()..].trim_start();
    }
    trimmed
}

fn is_safe(text: &str) -> bool {
    !sensitive(text) && !text.to_ascii_lowercase().contains("ticket=")
}

fn is_ascii_4xx_5xx(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 3 && matches!(b[0], b'4' | b'5') && b[1].is_ascii_digit() && b[2].is_ascii_digit()
}

fn is_ascii_ident_token(token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let mut has_alnum = false;
    let mut has_lower = false;
    let mut has_digit = false;
    let mut has_sep = false;
    let mut has_internal_upper = false;
    for (i, b) in token.bytes().enumerate() {
        match b {
            b'A'..=b'Z' => {
                has_alnum = true;
                if i > 0 {
                    has_internal_upper = true;
                }
            }
            b'a'..=b'z' => {
                has_alnum = true;
                has_lower = true;
            }
            b'0'..=b'9' => {
                has_alnum = true;
                has_digit = true;
            }
            b'_' | b'-' | b'.' => has_sep = true,
            _ => return false,
        }
    }
    has_alnum && (!has_lower || has_digit || has_sep || has_internal_upper)
}

fn is_zh_echo_command(core: &str) -> bool {
    let rest = core.strip_prefix('请').unwrap_or(core).trim_start();
    let rest = rest
        .strip_prefix('只')
        .or_else(|| rest.strip_prefix('仅'))
        .unwrap_or(rest)
        .trim_start();
    for verb in ["回复", "输出", "返回", "打印"] {
        if let Some(after) = rest.strip_prefix(verb) {
            let arg = after.trim();
            return !arg.is_empty() && arg.bytes().all(|b| b.is_ascii_graphic());
        }
    }
    false
}

pub(super) fn classify_error_brief(raw: &str) -> Option<String> {
    static HTTP_CODE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:error[:\s]+|http\s+|status[:=\s]+|\()([45]\d\d)\b").unwrap()
    });

    const ASCII_PREFIXES: &[&str] = &[
        "api error",
        "api_error",
        "error:",
        "fatal:",
        "exception:",
        "upstream error",
        "there's an issue with the selected model",
        "theres an issue with the selected model",
        "request rejected",
        "request not allowed",
        "request failed",
        "request timed out",
        "access denied",
        "permission denied",
        "forbidden",
        "unauthorized",
        "authentication error",
        "authentication failed",
        "invalid api key",
        "invalid_api_key",
        "invalid request",
        "invalid model",
        "rate limit",
        "rate_limit",
        "too many requests",
        "quota exceeded",
        "insufficient quota",
        "insufficient balance",
        "overloaded",
        "service unavailable",
        "bad gateway",
        "gateway timeout",
        "internal server error",
        "connection error",
        "connection reset",
        "connection closed",
        "connection refused",
        "connection timed out",
        "fetch failed",
        "stream disconnected",
        "socket hang up",
        "failed to connect",
        "failed to fetch",
        "failed to load model",
        "turn failed",
        "execution error",
        "http 4",
        "http 5",
        "you've hit your",
        "you have hit your",
    ];
    const ASCII_SIGNALS: &[&str] = &[
        "api error",
        "api_error",
        "overloaded_error",
        "rate_limit_error",
        "authentication_error",
        "invalid_request_error",
        "there's an issue with the selected model",
        "model_not_found",
        "request not allowed",
        "request rejected",
        "econnreset",
        "econnrefused",
        "etimedout",
        "enotfound",
    ];

    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if matches!(
        collapsed.as_str(),
        "出错了"
            | "模型不可用"
            | "请求被拒"
            | "请求限流"
            | "请求超时"
            | "额度不足"
            | "连接失败"
            | "服务不可用"
    ) {
        return Some(collapsed);
    }
    if let Some(code) = collapsed.strip_prefix("出错了 · ")
        && is_ascii_4xx_5xx(code)
    {
        return Some(collapsed);
    }

    let no_period = collapsed.trim_end_matches(['。', '！', '!']);
    let exact_zh = match no_period {
        "模型服务的额度已用完" | "模型服务额度不足，请检查账户余额或更换模型" => {
            Some("额度不足")
        }
        "模型服务拒绝了当前网络，请检查代理"
        | "模型服务的密钥无效或没有权限"
        | "模型服务鉴权失败，请检查密钥和模型权限" => Some("请求被拒"),
        "找不到这个模型，请换一个模型" => Some("模型不可用"),
        "模型服务请求太频繁，被限流了" => Some("请求限流"),
        "模型服务响应超时" | "模型服务连接超时" => Some("请求超时"),
        "模型服务暂时不可用" | "模型服务暂时繁忙，请稍后再试" => {
            Some("服务不可用")
        }
        "连接不上模型服务" | "无法连接模型服务" => Some("连接失败"),
        _ => None,
    };
    if let Some(label) = exact_zh {
        return Some(label.to_owned());
    }
    if let Some(code) = no_period.strip_prefix("模型服务返回 ") {
        let code = code.trim();
        if is_ascii_4xx_5xx(code) {
            return Some(format!("出错了 · {code}"));
        }
    }

    // Never guess error status from arbitrary Chinese conclusions/prose.
    if has_cjk(&collapsed) {
        return None;
    }

    let lower = collapsed.to_ascii_lowercase();
    let is_ascii_error = ASCII_PREFIXES.iter().any(|p| lower.starts_with(p))
        || ASCII_SIGNALS.iter().any(|s| lower.contains(s));
    if !is_ascii_error {
        return None;
    }

    if lower.contains("selected model")
        || lower.contains("model_not_found")
        || lower.contains("model not found")
        || lower.contains("model unavailable")
        || lower.contains("model not available")
        || (lower.contains("model") && lower.contains("does not exist"))
    {
        return Some("模型不可用".to_owned());
    }
    if let Some(caps) = HTTP_CODE.captures(&collapsed)
        && let Some(m) = caps.get(1)
        && is_ascii_4xx_5xx(m.as_str())
    {
        return Some(format!("出错了 · {}", m.as_str()));
    }
    if lower.contains("quota")
        || lower.contains("credit")
        || lower.contains("billing")
        || lower.contains("usage limit")
        || lower.contains("insufficient")
    {
        return Some("额度不足".to_owned());
    }
    if lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("too many requests")
    {
        return Some("请求限流".to_owned());
    }
    if lower.contains("timed out") || lower.contains("timeout") || lower.contains("etimedout") {
        return Some("请求超时".to_owned());
    }
    if lower.contains("rejected")
        || lower.contains("not allowed")
        || lower.contains("forbidden")
        || lower.contains("unauthorized")
        || lower.contains("access denied")
        || lower.contains("permission denied")
        || lower.contains("authentication")
        || lower.contains("api key")
        || lower.contains("api_key")
    {
        return Some("请求被拒".to_owned());
    }
    if lower.contains("econn")
        || lower.contains("enotfound")
        || lower.contains("fetch failed")
        || lower.contains("connection ")
        || lower.contains("stream disconnected")
        || lower.contains("socket hang up")
    {
        return Some("连接失败".to_owned());
    }
    if lower.contains("overloaded")
        || lower.contains("unavailable")
        || lower.contains("bad gateway")
        || lower.contains("internal server")
    {
        return Some("服务不可用".to_owned());
    }
    Some("出错了".to_owned())
}

pub(super) fn is_junk_brief_text(raw: &str) -> bool {
    const JUNK_ZH_EXACT: &[&str] = &[
        "测试",
        "测试一下",
        "测试消息",
        "测试回复",
        "测试口令",
        "连通性测试",
        "回显测试",
        "口令测试",
        "你好",
        "您好",
        "哈喽",
        "嗨",
        "在吗",
        "在的",
        "来了",
    ];
    const JUNK_ASCII_WORDS: &[&str] = &[
        "test", "testing", "ok", "okay", "ping", "pong", "ack", "echo", "hello", "hi", "hey",
        "round", "mini", "smoke", "probe", "check", "yes", "no",
    ];

    let core = raw
        .trim()
        .trim_end_matches(|c: char| {
            matches!(
                c,
                '。' | '！' | '？' | '!' | '?' | '.' | ',' | '，' | '；' | ';' | '：' | ':'
            )
        })
        .trim();
    if core.is_empty() || is_hollow_sentence(core) {
        return true;
    }
    if core.is_ascii() {
        let tokens: Vec<&str> = core.split_whitespace().collect();
        if tokens.len() == 1 {
            let t = tokens[0];
            return t.len() <= 3
                || JUNK_ASCII_WORDS.contains(&t.to_ascii_lowercase().as_str())
                || is_ascii_ident_token(t);
        }
        if tokens.len() <= 3
            && tokens.iter().all(|t| {
                JUNK_ASCII_WORDS.contains(&t.to_ascii_lowercase().as_str())
                    || is_ascii_ident_token(t)
            })
        {
            return true;
        }
        return false;
    }
    JUNK_ZH_EXACT.contains(&core) || is_zh_echo_command(core)
}

fn join_brief_parts(head: &str, tail: &str) -> String {
    if head.is_empty() {
        return tail.to_owned();
    }
    if tail.is_empty() {
        return head.to_owned();
    }
    if head.ends_with(['。', '！', '？', '；']) {
        format!("{head}{tail}")
    } else {
        format!("{head} {tail}")
    }
}

fn extract_reply_lead(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !is_safe(trimmed) {
        return None;
    }
    if let Some(err) = classify_error_brief(trimmed) {
        return Some(clip_summary(&err));
    }
    let unfenced = strip_code_fences(trimmed);
    let mut collected = String::new();
    for raw_line in unfenced.lines() {
        let t = raw_line.trim();
        if t.is_empty() {
            continue;
        }
        if is_heading_or_table(raw_line, t) {
            if !collected.is_empty() {
                break;
            }
            continue;
        }
        if collected.is_empty()
            && let Some(err) = classify_error_brief(t)
        {
            return Some(clip_summary(&err));
        }
        let marked = strip_inline_code_and_urls_marked(strip_list_marker(t));
        let marked = marked.trim();
        if marked.is_empty() {
            continue;
        }
        for raw_part in split_sentences(marked) {
            let visible = normalize_visible_sentence(raw_part);
            if visible.is_empty()
                || visible.ends_with(':')
                || visible.ends_with('：')
                || is_hollow_sentence(&visible)
                || is_fragment_after_stripping(raw_part, &visible)
            {
                continue;
            }
            let stripped = strip_hollow_opener(&visible);
            let sentence = if !stripped.is_empty() && !is_hollow_sentence(stripped) {
                stripped
            } else {
                visible.as_str()
            };
            if sentence.ends_with(':') || sentence.ends_with('：') || is_junk_brief_text(sentence)
            {
                continue;
            }
            let count = sentence.chars().count();
            if collected.is_empty()
                && if has_cjk(sentence) {
                    count < 4
                } else {
                    count < 6
                }
            {
                continue;
            }
            if !is_safe(sentence) {
                return if collected.is_empty() {
                    None
                } else {
                    Some(clip_summary(&collected))
                };
            }
            collected = join_brief_parts(&collected, sentence);
            if collected.chars().count() >= SHORT_BRIEF_MIN_CHARS {
                return Some(clip_summary(&collected));
            }
        }
    }
    if collected.is_empty() {
        None
    } else {
        Some(clip_summary(&collected))
    }
}

fn join_short_sentences(text: &str) -> String {
    let mut collected = String::new();
    for part in split_sentences(text) {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        collected = join_brief_parts(&collected, p);
        if collected.chars().count() >= SHORT_BRIEF_MIN_CHARS {
            return collected;
        }
    }
    if collected.is_empty() {
        text.to_owned()
    } else {
        collected
    }
}

fn sanitize_prompt_line(raw: &str) -> Option<String> {
    let body = strip_leading_memory_context(raw).trim();
    if body.is_empty() || !is_safe(body) {
        return None;
    }
    if let Some(err) = classify_error_brief(body) {
        return Some(clip_summary(&err));
    }
    let unfenced = strip_code_fences(body);
    let mut lines = Vec::new();
    for raw_line in unfenced.lines() {
        let t = raw_line.trim();
        if t.is_empty() || is_heading_or_table(raw_line, t) {
            continue;
        }
        let cleaned = strip_inline_code_and_urls(strip_list_marker(t))
            .replace("**", "")
            .replace("__", "");
        let cleaned = cleaned.trim();
        if !cleaned.is_empty() {
            lines.push(cleaned.to_owned());
        }
    }
    if lines.is_empty() {
        return None;
    }
    let joined = lines.join(" ");
    if !is_safe(&joined) {
        return None;
    }
    let candidate = join_short_sentences(&joined);
    if is_junk_brief_text(&candidate) {
        return None;
    }
    Some(clip_summary(&candidate))
}

/// Extracts only the final reply lead of a completed (`outcome == "end"`) turn — never mid-turn chatter,
/// stale errors, or user prompts. Used as fallback for running sessions.
fn summarize_completed_turn_reply(digest: &Value) -> Option<String> {
    if digest["outcome"].as_str() != Some("end") {
        return None;
    }
    if let Some(reply_lead) = digest["replyLead"].as_str()
        && !reply_lead.trim().is_empty()
    {
        if classify_error_brief(reply_lead).is_some() {
            return None;
        }
        if let Some(line) = extract_reply_lead(reply_lead)
            && classify_error_brief(&line).is_none()
        {
            return Some(line);
        }
    }
    if let Some(reply) = digest["reply"].as_str()
        && !reply.trim().is_empty()
    {
        if classify_error_brief(reply).is_some() {
            return None;
        }
        let truncated_head = reply.chars().count() > LEDGER_REPLY_LIMIT;
        if !truncated_head
            && let Some(line) = extract_reply_lead(reply)
            && classify_error_brief(&line).is_none()
        {
            return Some(line);
        }
    }
    None
}

/// Extracts a safe, concise sidebar summary (<= 120 UTF-16 units) from a TurnDigest JSON value.
/// For open (in-progress) turns, only returns `plan.doing` — never mid-turn assistant chatter or prompts.
/// For closed turns, prefers device-extracted `replyLead`, classifies API/model errors into short Chinese
/// labels, rejects junk tokens, and joins short (< 10 char) sentences with the following sentence.
pub(super) fn summarize_turn_digest(digest: &Value) -> Option<String> {
    let outcome = digest["outcome"].as_str();
    if outcome == Some("open") {
        return digest["plan"]["doing"]
            .as_str()
            .and_then(sanitize_prompt_line);
    }
    if outcome == Some("error") {
        if let Some(err) = digest["replyLead"].as_str().and_then(classify_error_brief) {
            return Some(clip_summary(&err));
        }
        if let Some(err) = digest["reply"].as_str().and_then(classify_error_brief) {
            return Some(clip_summary(&err));
        }
    }
    if let Some(reply_lead) = digest["replyLead"].as_str() {
        if let Some(err) = classify_error_brief(reply_lead) {
            return Some(clip_summary(&err));
        }
        if let Some(line) = extract_reply_lead(reply_lead) {
            return Some(line);
        }
    }
    if let Some(reply) = digest["reply"].as_str()
        && !reply.trim().is_empty()
    {
        if let Some(err) = classify_error_brief(reply) {
            return Some(clip_summary(&err));
        }
        // Match TS attention.ts (`> 400`): never emit a half-sentence from a truncated legacy tail.
        let truncated_head = reply.chars().count() > LEDGER_REPLY_LIMIT;
        if !truncated_head && let Some(line) = extract_reply_lead(reply) {
            return Some(line);
        }
    }
    if outcome == Some("error") {
        return Some("出错了".to_owned());
    }
    if let Some(prompt) = digest["prompt"].as_str()
        && let Some(line) = sanitize_prompt_line(prompt)
    {
        return Some(line);
    }
    None
}

/// Summarizes a session's newest-first turn digests (`[latest, prev_completed?]`).
/// When `is_running` is true, never uses mid-turn text from an open turn or user prompts:
/// prefers open turn's `plan.doing`, then the latest completed (`outcome == "end"`) turn's final reply lead.
pub(super) fn summarize_session_turn_digests(
    digests: &[Value],
    is_running: bool,
) -> Option<String> {
    let latest = digests.first()?;
    if is_running {
        if latest["outcome"].as_str() == Some("open")
            && let Some(doing) = summarize_turn_digest(latest)
        {
            return Some(doing);
        }
        let completed = digests
            .iter()
            .find(|d| d["outcome"].as_str() == Some("end"))?;
        return summarize_completed_turn_reply(completed);
    }
    if latest["outcome"].as_str() == Some("open") {
        if let Some(doing) = summarize_turn_digest(latest) {
            return Some(doing);
        }
        return digests
            .iter()
            .find(|d| d["outcome"].as_str() == Some("end"))
            .and_then(summarize_turn_digest);
    }
    summarize_turn_digest(latest)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SessionMatter {
    pub document_id: String,
    pub title: String,
    pub conclusion: String,
    pub open: String,
    pub updated_at: i64,
    pub turn_count: usize,
    pub latest_turn_at: i64,
    pub project_key: Option<String>,
    pub project_name: Option<String>,
}

fn clip_utf16_plain(text: &str, max_units: usize) -> String {
    if text.encode_utf16().count() <= max_units {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut units = 0usize;
    for ch in text.chars() {
        let ch_units = ch.len_utf16();
        if units + ch_units > max_units {
            break;
        }
        out.push(ch);
        units += ch_units;
    }
    out
}

pub(super) fn extract_session_key_from_turn_ref(turn_ref: &str) -> Option<String> {
    let rest = turn_ref.strip_prefix("cli:")?;
    let mut parts = rest.split(':');
    let device = parts.next()?;
    let engine = parts.next()?;
    let native_id = parts.next()?;
    let _turn_id = parts.next()?;
    let candidate = format!("{device}:{engine}:{native_id}");
    session_key(&candidate)?;
    Some(candidate)
}

fn is_placeholder_or_polluted_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    trimmed == "NexAgent 新会话"
        || trimmed.starts_with("NexAgent 新会话 ·")
        || lower.starts_with("<nexbot-memory-context")
        || lower.starts_with("<!-- nexagent-team:")
        || lower.starts_with("<!--nexagent-team:")
        || trimmed.starts_with("[来自协作 Team")
        || trimmed.starts_with("[NexAgent] The lead assigned you a task")
}

fn is_blocked_matter_source(source_json: &str) -> bool {
    let Ok(parsed) = serde_json::from_str::<Value>(source_json) else {
        return false;
    };
    let Some(obj) = parsed.as_object() else {
        return false;
    };
    if matches!(
        obj.get("generatedBy").and_then(Value::as_str),
        Some("nexagent-decisions")
    ) || matches!(
        obj.get("origin").and_then(Value::as_str),
        Some("nexagent-decisions")
    ) {
        return true;
    }
    if obj.get("sensitivity").and_then(Value::as_str) == Some("restricted")
        || obj.get("private").and_then(Value::as_bool) == Some(true)
        || obj.get("visibility").and_then(Value::as_str) == Some("private")
    {
        return true;
    }
    if obj.get("audience").and_then(Value::as_str) == Some("public")
        || obj.get("groupId").is_some_and(|v| !v.is_null() && v != "")
        || obj.get("group").is_some_and(|v| !v.is_null() && v != "")
    {
        return true;
    }
    if obj.get("deleted").and_then(Value::as_bool) == Some(true)
        || obj.get("status").and_then(Value::as_str) == Some("deleted")
    {
        return true;
    }
    false
}

fn is_safe_matter_text(text: &str) -> bool {
    if text.is_empty() {
        return true;
    }
    !sensitive(text) && !permission_memory(text) && !text.to_ascii_lowercase().contains("ticket=")
}

fn cmp_title_relevance(a: &SessionMatter, b: &SessionMatter) -> std::cmp::Ordering {
    b.turn_count
        .cmp(&a.turn_count)
        .then_with(|| b.updated_at.cmp(&a.updated_at))
        .then_with(|| b.document_id.cmp(&a.document_id))
}

fn cmp_latest_turn(a: &SessionMatter, b: &SessionMatter) -> std::cmp::Ordering {
    b.latest_turn_at
        .cmp(&a.latest_turn_at)
        .then_with(|| b.turn_count.cmp(&a.turn_count))
        .then_with(|| b.updated_at.cmp(&a.updated_at))
        .then_with(|| b.document_id.cmp(&a.document_id))
}

pub(super) fn index_session_matter_candidates(
    rows: &[CliSessionMatterRow],
) -> HashMap<String, Vec<SessionMatter>> {
    index_session_matter_candidates_inner(rows, None)
}

#[cfg(test)]
pub(super) fn select_session_matter_candidates(
    rows: &[CliSessionMatterRow],
    allowed_keys: &HashSet<String>,
) -> HashMap<String, Vec<SessionMatter>> {
    if allowed_keys.is_empty() {
        return HashMap::new();
    }
    index_session_matter_candidates_inner(rows, Some(allowed_keys))
}

fn index_session_matter_candidates_inner(
    rows: &[CliSessionMatterRow],
    allowed_keys: Option<&HashSet<String>>,
) -> HashMap<String, Vec<SessionMatter>> {
    let mut by_session: HashMap<String, Vec<SessionMatter>> = HashMap::new();
    if rows.is_empty() {
        return by_session;
    }
    for row in rows {
        let doc_id = row.document_id.trim();
        let title = row.title.split_whitespace().collect::<Vec<_>>().join(" ");
        let conclusion = row
            .conclusion
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let open = row.open.split_whitespace().collect::<Vec<_>>().join(" ");
        if doc_id.is_empty() || title.is_empty() {
            continue;
        }
        if is_blocked_matter_source(&row.source_json) {
            continue;
        }
        if !is_safe_matter_text(&title)
            || !is_safe_matter_text(&conclusion)
            || !is_safe_matter_text(&open)
        {
            continue;
        }
        let Ok(Value::Array(turns)) = serde_json::from_str::<Value>(&row.turns_json) else {
            continue;
        };
        let mut per_session: HashMap<String, (HashSet<String>, i64)> = HashMap::new();
        for item in turns {
            let (turn_ref, turn_at) = match &item {
                Value::String(s) => (Some(s.as_str()), 0i64),
                Value::Object(map) => (
                    map.get("ref").and_then(Value::as_str),
                    map.get("at")
                        .and_then(Value::as_i64)
                        .filter(|n| *n > 0)
                        .unwrap_or(0),
                ),
                _ => (None, 0),
            };
            let Some(turn_ref) = turn_ref else {
                continue;
            };
            let Some(skey) = extract_session_key_from_turn_ref(turn_ref) else {
                continue;
            };
            if let Some(allowed) = allowed_keys
                && !allowed.contains(&skey)
            {
                continue;
            }
            let entry = per_session.entry(skey).or_default();
            entry.0.insert(turn_ref.to_owned());
            if turn_at > entry.1 {
                entry.1 = turn_at;
            }
        }
        let clipped_title = clip_utf16_plain(&title, TITLE_MAX_UTF16);
        let project_key = {
            let k = row
                .project_key
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            (!k.is_empty() && k != DAILY && is_safe_matter_text(&k)).then_some(k)
        };
        let project_name = {
            let raw = row
                .book_title
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let stripped = raw.strip_prefix(MATTER_BOOK_PREFIX).unwrap_or(&raw).trim();
            sanitize_project_name(stripped)
        };
        for (skey, (unique_refs, latest_turn_at)) in per_session {
            by_session.entry(skey).or_default().push(SessionMatter {
                document_id: doc_id.to_owned(),
                title: clipped_title.clone(),
                conclusion: conclusion.clone(),
                open: open.clone(),
                updated_at: row.updated_at,
                turn_count: unique_refs.len(),
                latest_turn_at,
                project_key: project_key.clone(),
                project_name: project_name.clone(),
            });
        }
    }
    for list in by_session.values_mut() {
        list.sort_by(cmp_title_relevance);
    }
    by_session
}

fn can_use_memory_title(session: &Value) -> bool {
    let source = session.get("titleSource").and_then(Value::as_str);
    if source == Some("native") {
        return false;
    }
    let current_title = session.get("title").and_then(Value::as_str).unwrap_or("");
    source == Some("prompt") || is_placeholder_or_polluted_title(current_title)
}

pub(super) fn pick_brief_matter(
    candidates: Option<&[SessionMatter]>,
    session_last_activity_at: i64,
) -> Option<&SessionMatter> {
    let list = candidates?;
    let latest = list.iter().min_by(|a, b| cmp_latest_turn(a, b))?;
    if latest.turn_count < MATTER_BRIEF_MIN_TURNS {
        return None;
    }
    if session_last_activity_at > 0
        && latest.updated_at > 0
        && session_last_activity_at - latest.updated_at > MATTER_BRIEF_MAX_LAG_MS
    {
        return None;
    }
    Some(latest)
}

fn sanitize_project_name(raw: &str) -> Option<String> {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty()
        || collapsed == DAILY
        || collapsed == "未知项目"
        || !is_safe_matter_text(&collapsed)
    {
        return None;
    }
    Some(clip_utf16_plain(&collapsed, PROJECT_NAME_MAX_UTF16))
}

fn normalize_lookup_path(raw: &str) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    let stripped = trimmed.strip_prefix("//?/").unwrap_or(&trimmed);
    let mut p = stripped.to_owned();
    while p.len() > 1 && p.ends_with('/') {
        let is_drive_root =
            p.len() == 3 && p.as_bytes()[0].is_ascii_alphabetic() && p.as_bytes()[1] == b':';
        if is_drive_root {
            break;
        }
        p.pop();
    }
    if p.len() >= 2
        && p.as_bytes()[0].is_ascii_alphabetic()
        && p.as_bytes()[1] == b':'
        && (p.len() == 2 || p.as_bytes()[2] == b'/')
    {
        let drive = (p.as_bytes()[0] as char).to_ascii_lowercase();
        p.replace_range(0..1, &drive.to_string());
    }
    p
}

fn raw_repo_name(raw: &str) -> Option<String> {
    let path = raw.replace('\\', "/");
    let parts: Vec<&str> = path
        .trim_start_matches("//?/")
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    for (i, part) in parts.iter().enumerate() {
        if part.eq_ignore_ascii_case(".claude")
            && i > 0
            && parts
                .get(i + 1)
                .is_some_and(|t| t.eq_ignore_ascii_case("worktrees"))
        {
            return Some(parts[i - 1].to_owned());
        }
        if part.eq_ignore_ascii_case(".nexbot-worktrees")
            && let Some(name) = parts.get(i + 1)
        {
            return Some((*name).to_owned());
        }
        if part.eq_ignore_ascii_case(".codex")
            && parts
                .get(i + 1)
                .is_some_and(|t| t.eq_ignore_ascii_case("worktrees"))
            && let Some(name) = parts.get(i + 3)
        {
            return Some((*name).to_owned());
        }
    }
    parts.last().map(|s| (*s).to_owned())
}

#[derive(Debug, Default)]
pub(super) struct SessionProjectResolver {
    by_device: HashMap<(String, String), String>,
    by_path: HashMap<String, String>,
    aliases: HashMap<String, String>,
    book_names: HashMap<String, String>,
}

impl SessionProjectResolver {
    pub(super) fn from_context(ctx: &CliSessionProjectContext) -> Self {
        let mut by_device = HashMap::new();
        let mut by_path = HashMap::new();
        for (device_id, cwd, repo_root) in &ctx.repo_roots {
            let clean = normalize_lookup_path(cwd);
            if clean.is_empty() || repo_root.trim().is_empty() {
                continue;
            }
            if !device_id.is_empty() {
                by_device
                    .entry((device_id.clone(), clean.clone()))
                    .or_insert_with(|| repo_root.clone());
            }
            by_path.entry(clean).or_insert_with(|| repo_root.clone());
        }
        let mut aliases = HashMap::new();
        for (key, target) in &ctx.aliases {
            let k = key.trim();
            let t = target.trim();
            if !k.is_empty() && !t.is_empty() {
                aliases.insert(k.to_owned(), t.to_owned());
            }
        }
        let mut book_names = HashMap::new();
        for (key, title) in &ctx.books {
            let stripped = title
                .trim()
                .strip_prefix(MATTER_BOOK_PREFIX)
                .unwrap_or(title.trim());
            if let Some(name) = sanitize_project_name(stripped) {
                book_names.entry(key.clone()).or_insert(name);
            }
        }
        Self {
            by_device,
            by_path,
            aliases,
            book_names,
        }
    }

    fn effective_path<'a>(&'a self, session: &'a Value) -> &'a str {
        let cwd = session.get("cwd").and_then(Value::as_str).unwrap_or("");
        let repo_root = session
            .get("repoRoot")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty());
        let device_id = session
            .get("deviceId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let clean = normalize_lookup_path(cwd);
        let remembered = if !clean.is_empty() {
            if !device_id.is_empty() {
                self.by_device
                    .get(&(device_id.to_owned(), clean.clone()))
                    .map(String::as_str)
            } else {
                self.by_path.get(&clean).map(String::as_str)
            }
        } else {
            None
        };
        repo_root.or(remembered).unwrap_or(cwd)
    }

    fn repo_fallback_name(&self, session: &Value) -> Option<String> {
        let effective = self.effective_path(session);
        let (_, is_loose) = library_folder(effective);
        if is_loose {
            return None;
        }
        raw_repo_name(effective)
            .as_deref()
            .and_then(sanitize_project_name)
    }

    pub(super) fn resolve(
        &self,
        session: &Value,
        matched_matter: Option<&SessionMatter>,
    ) -> Option<String> {
        if let Some(matter) = matched_matter {
            if let Some(pk) = matter.project_key.as_deref() {
                let canon = self.aliases.get(pk).map(String::as_str).unwrap_or(pk);
                if !canon.is_empty() && canon != DAILY {
                    if let Some(book) = self.book_names.get(canon) {
                        return sanitize_project_name(book);
                    }
                    if canon == pk
                        && let Some(mname) = matter.project_name.as_deref()
                        && let Some(safe) = sanitize_project_name(mname)
                    {
                        return Some(safe);
                    }
                    return self.repo_fallback_name(session);
                }
            } else if let Some(mname) = matter.project_name.as_deref()
                && let Some(safe) = sanitize_project_name(mname)
            {
                return Some(safe);
            }
        }

        let effective = self.effective_path(session);
        let (folder_key, is_loose) = library_folder(effective);
        if is_loose {
            return None;
        }
        let raw_key = folder_key?;
        let canon = self
            .aliases
            .get(&raw_key)
            .map(String::as_str)
            .unwrap_or(&raw_key);
        if canon.is_empty() || canon == DAILY {
            return None;
        }
        if let Some(book) = self.book_names.get(canon) {
            return sanitize_project_name(book);
        }
        raw_repo_name(effective)
            .as_deref()
            .and_then(sanitize_project_name)
    }
}

#[cfg(test)]
pub(super) fn apply_session_matters_and_brief(
    sessions: &mut [Value],
    candidates_by_key: &HashMap<String, Vec<SessionMatter>>,
) {
    let empty_allowed = HashSet::new();
    apply_session_matters_brief_and_project(sessions, candidates_by_key, &empty_allowed, None);
}

pub(super) fn apply_session_matters_brief_and_project(
    sessions: &mut [Value],
    candidates_by_key: &HashMap<String, Vec<SessionMatter>>,
    allowed_keys: &HashSet<String>,
    project_resolver: Option<&SessionProjectResolver>,
) {
    let mut claimed_docs: HashSet<String> = HashSet::new();
    let mut claimed_titles: HashSet<String> = HashSet::new();
    let mut eligible_indices: Vec<usize> = Vec::new();

    for (idx, session) in sessions.iter().enumerate() {
        let source = session.get("titleSource").and_then(Value::as_str);
        if source == Some("native") {
            if let Some(t) = session.get("title").and_then(Value::as_str).map(str::trim)
                && !t.is_empty()
            {
                claimed_titles.insert(t.to_owned());
            }
            continue;
        }
        let Some(k) = session.get("key").and_then(Value::as_str) else {
            continue;
        };
        if can_use_memory_title(session) && candidates_by_key.get(k).is_some_and(|v| !v.is_empty())
        {
            eligible_indices.push(idx);
        }
    }

    let mut by_primary_doc: HashMap<String, Vec<usize>> = HashMap::new();
    for &idx in &eligible_indices {
        let key = sessions[idx]["key"].as_str().unwrap_or("");
        let primary = &candidates_by_key[key][0];
        by_primary_doc
            .entry(primary.document_id.clone())
            .or_default()
            .push(idx);
    }

    let mut assigned: HashMap<usize, SessionMatter> = HashMap::new();
    let mut runner_ups: Vec<usize> = Vec::new();
    let mut duplicate_title_indices: HashSet<usize> = HashSet::new();

    // Pass 1: primary owner per matter (most turns from that session wins).
    let mut doc_keys: Vec<String> = by_primary_doc.keys().cloned().collect();
    doc_keys.sort();
    for doc_id in doc_keys {
        let mut contenders = by_primary_doc.remove(&doc_id).unwrap_or_default();
        contenders.sort_by(|&a, &b| {
            let ka = sessions[a]["key"].as_str().unwrap_or("");
            let kb = sessions[b]["key"].as_str().unwrap_or("");
            let ma = &candidates_by_key[ka][0];
            let mb = &candidates_by_key[kb][0];
            let la = sessions[a]["lastActivityAt"].as_i64().unwrap_or(0);
            let lb = sessions[b]["lastActivityAt"].as_i64().unwrap_or(0);
            mb.turn_count
                .cmp(&ma.turn_count)
                .then_with(|| mb.latest_turn_at.cmp(&ma.latest_turn_at))
                .then_with(|| lb.cmp(&la))
                .then_with(|| kb.cmp(ka))
        });
        let winner = contenders[0];
        let winner_key = sessions[winner]["key"].as_str().unwrap_or("");
        let primary = candidates_by_key[winner_key][0].clone();
        if !claimed_titles.contains(&primary.title) {
            claimed_docs.insert(primary.document_id.clone());
            claimed_titles.insert(primary.title.clone());
            assigned.insert(winner, primary);
            runner_ups.extend_from_slice(&contenders[1..]);
        } else {
            runner_ups.extend(contenders);
        }
    }

    // Pass 2: runner-ups try their 2nd/next unclaimed matter; if still duplicated, keep primary & prefer own brief.
    runner_ups.sort_by(|&a, &b| {
        let ka = sessions[a]["key"].as_str().unwrap_or("");
        let kb = sessions[b]["key"].as_str().unwrap_or("");
        let ma = &candidates_by_key[ka][0];
        let mb = &candidates_by_key[kb][0];
        let la = sessions[a]["lastActivityAt"].as_i64().unwrap_or(0);
        let lb = sessions[b]["lastActivityAt"].as_i64().unwrap_or(0);
        mb.turn_count
            .cmp(&ma.turn_count)
            .then_with(|| lb.cmp(&la))
            .then_with(|| kb.cmp(ka))
    });
    for idx in runner_ups {
        let key = sessions[idx]["key"].as_str().unwrap_or("");
        let list = &candidates_by_key[key];
        if let Some(alt) = list
            .iter()
            .skip(1)
            .find(|c| !claimed_docs.contains(&c.document_id) && !claimed_titles.contains(&c.title))
        {
            claimed_docs.insert(alt.document_id.clone());
            claimed_titles.insert(alt.title.clone());
            assigned.insert(idx, alt.clone());
        } else {
            assigned.insert(idx, list[0].clone());
            duplicate_title_indices.insert(idx);
        }
    }

    for (idx, session) in sessions.iter_mut().enumerate() {
        if let Some(chosen) = assigned.get(&idx)
            && !chosen.title.is_empty()
        {
            session["title"] = json!(chosen.title);
            session["titleSource"] = json!("memory");
        }
        let key = session
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let matched_matter = candidates_by_key.get(&key).and_then(|v| v.first());
        let resolved_project = project_resolver.and_then(|resolver| {
            allowed_keys
                .contains(&key)
                .then(|| resolver.resolve(session, matched_matter))
                .flatten()
        });
        if project_resolver.is_some() {
            if let Some(project_name) = resolved_project {
                session["projectName"] = json!(project_name);
            } else if let Some(obj) = session.as_object_mut() {
                obj.remove("projectName");
            }
        }
        let last_activity_at = session
            .get("lastActivityAt")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let brief_matter = if duplicate_title_indices.contains(&idx) {
            None
        } else {
            pick_brief_matter(
                candidates_by_key.get(&key).map(Vec::as_slice),
                last_activity_at,
            )
        };
        apply_matter_brief(session, brief_matter);
    }
}

fn first_matter_open_item(open: &str) -> Option<String> {
    for part in open.split(['\n', '\r', '；', ';']) {
        let mut s = part.trim();
        for prefix in ["- ", "* ", "+ ", "• "] {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest.trim();
                break;
            }
        }
        let digit_len = s.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digit_len > 0 {
            let after = &s[digit_len..];
            if let Some(rest) = after
                .strip_prefix('.')
                .or_else(|| after.strip_prefix(')'))
                .or_else(|| after.strip_prefix('、'))
            {
                s = rest.trim();
            }
        }
        let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if !collapsed.is_empty() {
            return Some(collapsed);
        }
    }
    None
}

pub(super) fn format_matter_brief_with_kind(
    matter: &SessionMatter,
) -> Option<(String, &'static str)> {
    if let Some(open_first) = first_matter_open_item(&matter.open)
        && let Some(cleaned) = sanitize_prompt_line(&open_first)
        && is_safe_matter_text(&cleaned)
    {
        let prefixed = if cleaned.starts_with("还差：") || cleaned.starts_with("还差:") {
            cleaned
        } else {
            format!("还差：{cleaned}")
        };
        return Some((clip_summary(&prefixed), "open"));
    }
    if !matter.conclusion.trim().is_empty()
        && let Some(cleaned) = sanitize_prompt_line(&matter.conclusion)
        && is_safe_matter_text(&cleaned)
    {
        if let Some(err) = classify_error_brief(&cleaned) {
            return Some((clip_summary(&err), "error"));
        }
        let trimmed = cleaned.trim_end_matches(['；', ';']).trim();
        if !trimmed.is_empty() && !is_junk_brief_text(trimmed) {
            return Some((clip_summary(trimmed), "done"));
        }
    }
    None
}

#[cfg(test)]
pub(super) fn format_matter_brief(matter: &SessionMatter) -> Option<String> {
    format_matter_brief_with_kind(matter).map(|(text, _)| text)
}

pub(super) fn apply_matter_brief(session: &mut Value, matter: Option<&SessionMatter>) {
    let is_running = session.get("state").and_then(Value::as_str) == Some("running");
    if is_running {
        // Running session priority: matter "还差" -> plan.doing / previous completed reply (from lastSummary) -> none.
        if let Some(m) = matter
            && let Some((brief, kind)) = format_matter_brief_with_kind(m)
            && kind == "open"
        {
            session["brief"] = json!(brief);
            session["briefKind"] = json!("open");
            return;
        }
        if let Some(last) = session
            .get("lastSummary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && is_safe_matter_text(s))
            && classify_error_brief(last).is_none()
            && !is_junk_brief_text(last)
        {
            session["brief"] = json!(clip_summary(last));
            session["briefKind"] = json!("done");
            return;
        }
        if let Some(obj) = session.as_object_mut() {
            obj.remove("brief");
            obj.remove("briefKind");
        }
        return;
    }
    if let Some(m) = matter
        && let Some((brief, kind)) = format_matter_brief_with_kind(m)
    {
        session["brief"] = json!(brief);
        session["briefKind"] = json!(kind);
        return;
    }
    if let Some(last) = session
        .get("lastSummary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && is_safe_matter_text(s))
    {
        if let Some(err) = classify_error_brief(last) {
            session["brief"] = json!(clip_summary(&err));
            session["briefKind"] = json!("error");
            return;
        }
        if !is_junk_brief_text(last) {
            session["brief"] = json!(clip_summary(last));
            session["briefKind"] = json!("done");
            return;
        }
    }
    if let Some(obj) = session.as_object_mut() {
        obj.remove("brief");
        obj.remove("briefKind");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prefers_reply_lead_and_skips_headings_tables_code_and_hollow_openers() {
        assert_eq!(
            summarize_turn_digest(&json!({
                "outcome": "end",
                "prompt": "排查限流",
                "replyLead": "已完成 Redis 滑动窗口限流修复。",
                "reply": "然后完全退出并重新打开 NexBot。"
            })),
            Some("已完成 Redis 滑动窗口限流修复。".into())
        );
        assert_eq!(
            summarize_turn_digest(&json!({
                "outcome": "end",
                "prompt": "排查限流",
                "reply": "好的。\n\n## 修改总结\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```ts\nconst x = 1;\n```\n\n已完成限流修复。补充了 6 条单测。"
            })),
            Some("已完成限流修复。补充了 6 条单测。".into())
        );
        assert_eq!(
            summarize_turn_digest(&json!({
                "outcome": "end",
                "reply": "好的，收到，已完成侧边栏摘要修复。"
            })),
            Some("已完成侧边栏摘要修复。".into())
        );
        assert_eq!(
            summarize_turn_digest(&json!({ "outcome": "end", "reply": "OK, done." })),
            None
        );
    }

    #[test]
    fn keeps_exact_400_char_reply_and_falls_back_to_prompt_when_legacy_reply_truncated() {
        let first = "已完成登录接口限流改造。";
        let pad = "补".repeat(LEDGER_REPLY_LIMIT - first.chars().count());
        let exact_400 = format!("{first}{pad}");
        assert_eq!(exact_400.chars().count(), LEDGER_REPLY_LIMIT);
        assert_eq!(
            summarize_turn_digest(&json!({
                "outcome": "end",
                "prompt": "排查登录限流",
                "reply": exact_400
            })),
            Some(first.into())
        );

        let over_400 = format!("半截尾巴。{}", "字".repeat(LEDGER_REPLY_LIMIT));
        assert!(over_400.chars().count() > LEDGER_REPLY_LIMIT);
        assert_eq!(
            summarize_turn_digest(&json!({
                "outcome": "end",
                "prompt": "<nexbot-memory-context>k</nexbot-memory-context>\n检查侧边栏摘要",
                "reply": over_400
            })),
            Some("检查侧边栏摘要".into())
        );
    }

    #[test]
    fn drops_secrets_and_clips_to_120_chars() {
        assert_eq!(
            summarize_turn_digest(&json!({
                "outcome": "end",
                "replyLead": "Bearer sk-1234567890abcdef1234567890abcdef"
            })),
            None
        );
        let long = "摘".repeat(150);
        let out = summarize_turn_digest(&json!({ "outcome": "end", "replyLead": long })).unwrap();
        assert!(out.encode_utf16().count() <= LAST_SUMMARY_MAX_UTF16);
        assert!(out.ends_with('…'));

        let exact_60_emoji = "🚀".repeat(60);
        assert_eq!(
            exact_60_emoji.encode_utf16().count(),
            LAST_SUMMARY_MAX_UTF16
        );
        assert_eq!(
            summarize_turn_digest(&json!({ "outcome": "end", "replyLead": exact_60_emoji })),
            Some(exact_60_emoji)
        );

        let emoji_65 = "🚀".repeat(65);
        let clipped_emoji =
            summarize_turn_digest(&json!({ "outcome": "end", "prompt": emoji_65 })).unwrap();
        assert!(clipped_emoji.encode_utf16().count() <= LAST_SUMMARY_MAX_UTF16);
        assert!(clipped_emoji.ends_with('…'));

        // 119 Han + 1 astral emoji = 120 chars, 121 UTF-16 code units -> must clip to <= 120 UTF-16 units.
        let han_119_emoji = format!("{}🟢", "汉".repeat(119));
        assert_eq!(han_119_emoji.chars().count(), 120);
        assert_eq!(han_119_emoji.encode_utf16().count(), 121);
        let clipped_han =
            summarize_turn_digest(&json!({ "outcome": "end", "replyLead": han_119_emoji }))
                .unwrap();
        assert!(clipped_han.encode_utf16().count() <= LAST_SUMMARY_MAX_UTF16);
        assert_eq!(clipped_han, format!("{}…", "汉".repeat(119)));
    }

    #[test]
    fn splits_sentences_before_colon_drop_and_skips_code_stripped_fragments() {
        assert_eq!(
            summarize_turn_digest(&json!({
                "outcome": "end",
                "prompt": "检查节点服务",
                "reply": "你这边的节点服务已经准备好。我还确认到本机已有：\n- 客户端配置指向 `https://example.com/pool`"
            })),
            Some("你这边的节点服务已经准备好。".into())
        );
        assert_eq!(
            summarize_turn_digest(&json!({
                "outcome": "end",
                "prompt": "检查节点服务",
                "reply": "我还确认到本机已有：\n- 客户端配置指向 `/etc/demo/client.conf`\n- 参考链接 https://example.com/docs\n- 已完成本地节点健康检查并通过。"
            })),
            Some("已完成本地节点健康检查并通过。".into())
        );
        assert_eq!(
            summarize_turn_digest(&json!({
                "outcome": "end",
                "prompt": "改造",
                "reply": "已完成登录限流改造（详见 https://example.com/pr/1）。"
            })),
            Some("已完成登录限流改造。".into())
        );
    }

    #[test]
    fn selects_matter_by_turn_count_then_recency_and_respects_native_title() {
        let skey = "dev1:codex:01a2c1b8".to_owned();
        let skey_native = "dev1:claude:07a8dffd".to_owned();
        let allowed = HashSet::from([skey.clone(), skey_native.clone()]);
        let rows = vec![
            CliSessionMatterRow {
                document_id: "m1".into(),
                title: "旧事项".into(),
                conclusion: "旧结论".into(),
                open: "".into(),
                updated_at: 200,
                turns_json: json!([
                    {"ref": format!("cli:{skey}:t1"), "at": 100}
                ])
                .to_string(),
                source_json: "{}".into(),
                project_key: "demo_app".into(),
                book_title: "事项 · DemoApp".into(),
            },
            CliSessionMatterRow {
                document_id: "m2".into(),
                title: "Web 侧边栏会话概览优化".into(),
                conclusion: "侧边栏改版结论；补充说明".into(),
                open: "会话标题来源二选一待用户定；子任务数量待补齐".into(),
                updated_at: 150,
                turns_json: json!([
                    {"ref": format!("cli:{skey}:t1"), "at": 100},
                    {"ref": format!("cli:{skey}:t2"), "at": 120},
                    {"ref": format!("cli:{skey_native}:t1"), "at": 110},
                    {"ref": format!("cli:{skey_native}:t2"), "at": 130}
                ])
                .to_string(),
                source_json: "{}".into(),
                project_key: "demo_app".into(),
                book_title: "事项 · DemoApp".into(),
            },
            CliSessionMatterRow {
                document_id: "m3".into(),
                title: "隐私事项".into(),
                conclusion: "不应出现".into(),
                open: "".into(),
                updated_at: 999,
                turns_json: json!([
                    {"ref": format!("cli:{skey}:t1"), "at": 100},
                    {"ref": format!("cli:{skey}:t2"), "at": 120},
                    {"ref": format!("cli:{skey}:t3"), "at": 130}
                ])
                .to_string(),
                source_json: json!({"sensitivity": "restricted"}).to_string(),
                project_key: "secret".into(),
                book_title: "事项 · Secret".into(),
            },
        ];
        let candidates = select_session_matter_candidates(&rows, &allowed);
        assert_eq!(candidates[&skey][0].document_id, "m2");

        let mut sessions = vec![
            json!({"key": skey, "title": "帮我看下侧边栏", "titleSource": "prompt", "lastActivityAt": 140, "lastSummary": "兜底句"}),
            json!({"key": skey_native, "title": "DemoApp 侧边栏重构", "titleSource": "native", "lastActivityAt": 145, "lastSummary": "原生兜底"}),
        ];
        apply_session_matters_and_brief(&mut sessions, &candidates);
        assert_eq!(sessions[0]["title"], "Web 侧边栏会话概览优化");
        assert_eq!(sessions[0]["titleSource"], "memory");
        assert_eq!(sessions[0]["brief"], "还差：会话标题来源二选一待用户定");
        assert_eq!(sessions[1]["title"], "DemoApp 侧边栏重构");
        assert_eq!(sessions[1]["titleSource"], "native");
        assert_eq!(sessions[1]["brief"], "还差：会话标题来源二选一待用户定");

        let emoji_open = SessionMatter {
            document_id: "m5".into(),
            title: "emoji".into(),
            conclusion: "".into(),
            open: format!("{}🟢", "汉".repeat(119)),
            updated_at: 301,
            turn_count: 2,
            latest_turn_at: 300,
            project_key: None,
            project_name: None,
        };
        let brief = format_matter_brief(&emoji_open).unwrap();
        assert!(brief.encode_utf16().count() <= LAST_SUMMARY_MAX_UTF16);
    }

    #[test]
    fn deduplicates_shared_matter_titles_and_guards_brief_depth_and_freshness() {
        let s_winner = "dev1:codex:01a2c192".to_owned();
        let s_second = "dev1:codex:01a2c5ac".to_owned();
        let s_acct_win = "dev1:codex:01a2c176".to_owned();
        let s_acct_dup = "dev1:codex:01a2c519".to_owned();
        let s_one_turn = "dev1:claude:aff86c45".to_owned();
        let s_stale = "dev1:codex:stale001".to_owned();
        let allowed = HashSet::from([
            s_winner.clone(),
            s_second.clone(),
            s_acct_win.clone(),
            s_acct_dup.clone(),
            s_one_turn.clone(),
            s_stale.clone(),
        ]);

        let now_ms = 1_798_620_000_000i64;
        let rows = vec![
            CliSessionMatterRow {
                document_id: "m-collab".into(),
                title: "多引擎协同派发和审查".into(),
                conclusion: "默认自动检查仍是1轮；可继续优化".into(),
                open: "".into(),
                updated_at: now_ms - 60_000,
                turns_json: json!([
                    {"ref": format!("cli:{s_winner}:t1"), "at": now_ms - 500_000},
                    {"ref": format!("cli:{s_winner}:t2"), "at": now_ms - 400_000},
                    {"ref": format!("cli:{s_winner}:t3"), "at": now_ms - 300_000},
                    {"ref": format!("cli:{s_second}:t1"), "at": now_ms - 250_000},
                    {"ref": format!("cli:{s_second}:t2"), "at": now_ms - 200_000}
                ])
                .to_string(),
                source_json: "{}".into(),
                project_key: "demo_app".into(),
                book_title: "事项 · DemoApp".into(),
            },
            CliSessionMatterRow {
                document_id: "m-dispatch".into(),
                title: "CLI 派发实现任务的规则".into(),
                conclusion: "已精简派发规则。".into(),
                open: "精简协作脚本是否采用待确认".into(),
                updated_at: now_ms - 30_000,
                turns_json: json!([
                    {"ref": format!("cli:{s_second}:t3"), "at": now_ms - 100_000},
                    {"ref": format!("cli:{s_second}:t4"), "at": now_ms - 50_000}
                ])
                .to_string(),
                source_json: "{}".into(),
                project_key: "demo_app".into(),
                book_title: "事项 · DemoApp".into(),
            },
            CliSessionMatterRow {
                document_id: "m-multi-acct".into(),
                title: "DemoApp 多账号与登录切换".into(),
                conclusion: "多账号切换结论。".into(),
                open: "Rust 编译验证待确认".into(),
                updated_at: now_ms - 60_000,
                turns_json: json!([
                    {"ref": format!("cli:{s_acct_win}:t1"), "at": now_ms - 300_000},
                    {"ref": format!("cli:{s_acct_win}:t2"), "at": now_ms - 200_000},
                    {"ref": format!("cli:{s_acct_win}:t3"), "at": now_ms - 100_000},
                    {"ref": format!("cli:{s_acct_dup}:t1"), "at": now_ms - 90_000},
                    {"ref": format!("cli:{s_acct_dup}:t2"), "at": now_ms - 80_000}
                ])
                .to_string(),
                source_json: "{}".into(),
                project_key: "demo_app".into(),
                book_title: "事项 · DemoApp".into(),
            },
            CliSessionMatterRow {
                document_id: "m-ui".into(),
                title: "DemoApp 界面浅色主题改造".into(),
                conclusion: "界面改造结论。".into(),
                open: "自动审批等页需补查".into(),
                updated_at: now_ms - 60_000,
                turns_json: json!([
                    {"ref": format!("cli:{s_one_turn}:t1"), "at": now_ms - 70_000}
                ])
                .to_string(),
                source_json: "{}".into(),
                project_key: "demo_app".into(),
                book_title: "事项 · DemoApp".into(),
            },
            CliSessionMatterRow {
                document_id: "m-stale".into(),
                title: "旧话题".into(),
                conclusion: "旧话题结论。".into(),
                open: "旧话题未完成项".into(),
                updated_at: now_ms - MATTER_BRIEF_MAX_LAG_MS - 600_000,
                turns_json: json!([
                    {"ref": format!("cli:{s_stale}:t1"), "at": now_ms - MATTER_BRIEF_MAX_LAG_MS - 900_000},
                    {"ref": format!("cli:{s_stale}:t2"), "at": now_ms - MATTER_BRIEF_MAX_LAG_MS - 800_000}
                ])
                .to_string(),
                source_json: "{}".into(),
                project_key: "demo_app".into(),
                book_title: "事项 · DemoApp".into(),
            },
        ];

        let candidates = select_session_matter_candidates(&rows, &allowed);
        let mut sessions = vec![
            json!({"key": s_winner, "title": "原首句1", "titleSource": "prompt", "lastActivityAt": now_ms, "lastSummary": "winner 自己的总结"}),
            json!({"key": s_second, "title": "原首句2", "titleSource": "prompt", "lastActivityAt": now_ms, "lastSummary": "second 自己的总结"}),
            json!({"key": s_acct_win, "title": "原首句3", "titleSource": "prompt", "lastActivityAt": now_ms, "lastSummary": "acct_win 自己的总结"}),
            json!({"key": s_acct_dup, "title": "原首句4", "titleSource": "prompt", "lastActivityAt": now_ms, "lastSummary": "这个 PR 合入后本地就能切换备用模型。"}),
            json!({"key": s_one_turn, "title": "DemoApp 三个后台任务进度", "titleSource": "native", "lastActivityAt": now_ms, "lastSummary": "三个后台任务进度已汇总完毕。"}),
            json!({"key": s_stale, "title": "原首句6", "titleSource": "prompt", "lastActivityAt": now_ms, "lastSummary": "刚刚完成了新的部署排查。"}),
        ];

        apply_session_matters_and_brief(&mut sessions, &candidates);

        // 1. Winner gets primary title, runner-up takes its 2nd matter title & brief.
        assert_eq!(sessions[0]["title"], "多引擎协同派发和审查");
        assert_eq!(sessions[0]["brief"], "默认自动检查仍是1轮");
        assert_eq!(sessions[1]["title"], "CLI 派发实现任务的规则");
        assert_eq!(sessions[1]["brief"], "还差：精简协作脚本是否采用待确认");

        // 2. Runner-up without a 2nd matter keeps memory title but uses its OWN lastSummary as brief.
        assert_eq!(sessions[2]["title"], "DemoApp 多账号与登录切换");
        assert_eq!(sessions[2]["brief"], "还差：Rust 编译验证待确认");
        assert_eq!(sessions[3]["title"], "DemoApp 多账号与登录切换");
        assert_eq!(sessions[3]["brief"], "这个 PR 合入后本地就能切换备用模型。");

        // 3. Single-turn overlap (< 2 turns) does NOT hijack brief with unrelated matter open.
        assert_eq!(sessions[4]["title"], "DemoApp 三个后台任务进度");
        assert_eq!(sessions[4]["brief"], "三个后台任务进度已汇总完毕。");

        // 4. Stale matter (session activity > 2h newer than matter updatedAt) falls back to lastSummary.
        assert_eq!(sessions[5]["brief"], "刚刚完成了新的部署排查。");
        assert_eq!(sessions[5]["briefKind"], "done");
        assert_eq!(sessions[0]["briefKind"], "done");
        assert_eq!(sessions[1]["briefKind"], "open");
    }

    #[test]
    fn classifies_errors_joins_short_sentences_drops_junk_and_resolves_project_names() {
        // Error messages -> short Chinese + briefKind=error; normal Chinese prose stays done.
        assert_eq!(
            summarize_turn_digest(&json!({
                "outcome": "end",
                "reply": "API Error: 403 Request not allowed"
            })),
            Some("出错了 · 403".into())
        );
        assert_eq!(
            summarize_turn_digest(&json!({
                "outcome": "end",
                "reply": "There's an issue with the selected model (claude-opus-4-6). It may not exist or you may not have access to it."
            })),
            Some("模型不可用".into())
        );
        assert_eq!(
            summarize_turn_digest(&json!({
                "outcome": "end",
                "reply": "Error: unexpected internal panic"
            })),
            Some("出错了".into())
        );
        assert_eq!(
            summarize_turn_digest(&json!({
                "outcome": "end",
                "reply": "已修复 API Error: 403 的代理配置并验证恢复正常。"
            })),
            Some("已修复 API Error: 403 的代理配置并验证恢复正常。".into())
        );

        // Counter-examples: normal Chinese conclusions discussing errors or test results must stay done.
        assert_eq!(
            classify_error_brief("请求超时，原因是上游超时设为 5 秒，已改成 30 秒。"),
            None
        );
        assert_eq!(
            classify_error_brief("模型不可用，已切换为备用模型并验证通过。"),
            None
        );
        assert_eq!(
            classify_error_brief("权限不足，已补齐目录权限并恢复正常。"),
            None
        );
        assert_eq!(
            classify_error_brief("请求被拒：已定位是 WAF 规则误拦，现已放行。"),
            None
        );
        assert_eq!(
            classify_error_brief("模型服务的额度已用完"),
            Some("额度不足".into())
        );
        assert_eq!(
            classify_error_brief("模型服务返回 502"),
            Some("出错了 · 502".into())
        );
        assert!(!is_junk_brief_text("测试通过"));
        assert!(!is_junk_brief_text("测试完成，全部用例已绿。"));
        assert!(!is_junk_brief_text("回复逻辑已修复，不再丢消息。"));
        assert!(!is_junk_brief_text("输出格式已统一为 JSON。"));
        assert!(!is_junk_brief_text("Fixed"));
        assert!(!is_junk_brief_text("Ready"));
        assert!(!is_junk_brief_text("Merged"));
        assert!(is_junk_brief_text("MINI_ROUND2"));
        assert!(is_junk_brief_text("mini_round2"));
        assert!(is_junk_brief_text("round2"));
        assert!(is_junk_brief_text("foo-bar"));
        assert!(is_junk_brief_text("fooBar"));
        assert_eq!(
            summarize_turn_digest(&json!({
                "outcome": "end",
                "reply": "测试通过。32 条单测全部绿了。"
            })),
            Some("测试通过。32 条单测全部绿了。".into())
        );
        assert_eq!(
            summarize_turn_digest(&json!({
                "outcome": "end",
                "reply": "请求超时，原因是上游设为 5 秒，已改成 30 秒。"
            })),
            Some("请求超时，原因是上游设为 5 秒，已改成 30 秒。".into())
        );

        // Short (< 10 char) sentence joins next sentence.
        assert_eq!(
            summarize_turn_digest(&json!({
                "outcome": "end",
                "reply": "能调通。只要把下游 base_url 指向本地网关地址即可。"
            })),
            Some("能调通。只要把下游 base_url 指向本地网关地址即可。".into())
        );

        // Junk / test tokens / single English identifiers are dropped.
        assert_eq!(
            summarize_turn_digest(
                &json!({ "outcome": "end", "reply": "MINI_ROUND2", "prompt": "回复 MINI_ROUND2" })
            ),
            None
        );
        assert_eq!(
            summarize_turn_digest(&json!({ "outcome": "end", "reply": "PONG" })),
            None
        );

        // Project resolution: matter project > resolver (repo/worktree/aliases) > book display name; loose folders & group excluded.
        let s_matter = "dev1:claude:m1".to_owned();
        let s_alias = "dev1:codex:a1".to_owned();
        let s_repo = "dev1:codex:r1".to_owned();
        let s_loose = "dev1:codex:l1".to_owned();
        let s_err = "dev1:claude:e1".to_owned();
        let s_junk = "dev1:codex:j1".to_owned();
        let s_group = "dev1:codex:g1".to_owned();
        let allowed = HashSet::from([
            s_matter.clone(),
            s_alias.clone(),
            s_repo.clone(),
            s_loose.clone(),
            s_err.clone(),
            s_junk.clone(),
        ]);
        let rows = vec![CliSessionMatterRow {
            document_id: "doc-alpha".into(),
            title: "Alpha 邮件查看功能".into(),
            conclusion: "线上状态正常。".into(),
            open: "".into(),
            updated_at: 2000,
            turns_json: json!([
                {"ref": format!("cli:{s_matter}:t1"), "at": 1900},
                {"ref": format!("cli:{s_matter}:t2"), "at": 1950}
            ])
            .to_string(),
            source_json: "{}".into(),
            project_key: "alpha".into(),
            book_title: "事项 · Alpha".into(),
        }];
        let candidates = select_session_matter_candidates(&rows, &allowed);
        let resolver = SessionProjectResolver::from_context(&CliSessionProjectContext {
            repo_roots: vec![(
                "dev1".into(),
                "/Users/dev/work/wt-sidebar".into(),
                "/Users/dev/work/demo_app".into(),
            )],
            aliases: vec![("demo_old".into(), "demo_app".into())],
            books: vec![
                ("demo_app".into(), "事项 · DemoApp".into()),
                ("alpha".into(), "事项 · Alpha".into()),
            ],
        });

        let mut sessions = vec![
            // Matched matter is in Alpha even though cwd is demo_app -> Alpha!
            json!({"key": s_matter, "deviceId": "dev1", "cwd": "/Users/dev/work/demo_app", "title": "Alpha 邮件列表", "titleSource": "native", "lastActivityAt": 2000, "lastSummary": "兜底"}),
            // Merged alias -> resolves to DemoApp via book display name.
            json!({"key": s_alias, "deviceId": "dev1", "cwd": "/Users/dev/work/demo_old", "title": "旧仓会话", "titleSource": "prompt", "lastActivityAt": 2000, "lastSummary": "已合并旧仓库配置并验证通过。"}),
            // Plain repo without KB book -> raw repo name.
            json!({"key": s_repo, "deviceId": "dev1", "cwd": "/Users/dev/work/fresh-repo", "title": "新仓会话", "titleSource": "prompt", "lastActivityAt": 2000, "lastSummary": "初始化项目脚手架并跑通检查。"}),
            // Loose home folder -> no projectName.
            json!({"key": s_loose, "deviceId": "dev1", "cwd": "/Users/dev", "title": "随便聊聊", "titleSource": "prompt", "lastActivityAt": 2000, "lastSummary": "已回答问题。"}),
            // Error lastSummary -> briefKind=error + short Chinese.
            json!({"key": s_err, "deviceId": "dev1", "cwd": "/Users/dev/work/wt-sidebar", "title": "新建会话", "titleSource": "prompt", "lastActivityAt": 2000, "lastSummary": "API Error: 403 Request not allowed"}),
            // Junk lastSummary -> neither brief nor briefKind emitted.
            json!({"key": s_junk, "deviceId": "dev1", "cwd": "/tmp/scratch", "title": "测试", "titleSource": "prompt", "lastActivityAt": 2000, "lastSummary": "MINI_ROUND2"}),
            // Group session (not in allowed) -> no projectName leaked.
            json!({"key": s_group, "deviceId": "dev1", "cwd": "/Users/dev/work/demo_app", "title": "群聊", "titleSource": "prompt", "lastActivityAt": 2000}),
        ];

        apply_session_matters_brief_and_project(
            &mut sessions,
            &candidates,
            &allowed,
            Some(&resolver),
        );

        assert_eq!(sessions[0]["projectName"], "Alpha");
        assert_eq!(sessions[0]["briefKind"], "done");
        assert_eq!(sessions[1]["projectName"], "DemoApp");
        assert_eq!(sessions[1]["briefKind"], "done");
        assert_eq!(sessions[2]["projectName"], "fresh-repo");
        assert!(sessions[3].get("projectName").is_none());
        assert_eq!(sessions[4]["projectName"], "DemoApp");
        assert_eq!(sessions[4]["brief"], "出错了 · 403");
        assert_eq!(sessions[4]["briefKind"], "error");
        assert!(sessions[5].get("projectName").is_none());
        assert!(sessions[5].get("brief").is_none());
        assert!(sessions[5].get("briefKind").is_none());
        assert!(sessions[6].get("projectName").is_none());

        // Runner-up title dedup keeps #1 candidate's projectName, and matters without a KB book fall back to repo name (never raw internal key).
        let s_rw1 = "dev1:codex:rw1".to_owned();
        let s_rw2 = "dev1:codex:rw2".to_owned();
        let s_nb1 = "dev1:codex:nb1".to_owned();
        let s_nb2 = "dev1:codex:nb2".to_owned();
        let dedup_allowed =
            HashSet::from([s_rw1.clone(), s_rw2.clone(), s_nb1.clone(), s_nb2.clone()]);
        let dedup_candidates = HashMap::from([
            (
                s_rw1.clone(),
                vec![SessionMatter {
                    document_id: "m-prim".into(),
                    title: "主事项".into(),
                    conclusion: "主结论".into(),
                    open: "".into(),
                    updated_at: 2000,
                    turn_count: 5,
                    latest_turn_at: 2000,
                    project_key: Some("alpha".into()),
                    project_name: Some("Alpha".into()),
                }],
            ),
            (
                s_rw2.clone(),
                vec![
                    SessionMatter {
                        document_id: "m-prim".into(),
                        title: "主事项".into(),
                        conclusion: "主结论".into(),
                        open: "".into(),
                        updated_at: 2000,
                        turn_count: 3,
                        latest_turn_at: 2000,
                        project_key: Some("alpha".into()),
                        project_name: Some("Alpha".into()),
                    },
                    SessionMatter {
                        document_id: "m-sec".into(),
                        title: "次事项".into(),
                        conclusion: "次结论".into(),
                        open: "".into(),
                        updated_at: 1950,
                        turn_count: 1,
                        latest_turn_at: 1950,
                        project_key: Some("demo_app".into()),
                        project_name: Some("DemoApp".into()),
                    },
                ],
            ),
            (
                s_nb1.clone(),
                vec![SessionMatter {
                    document_id: "m-nb1".into(),
                    title: "无书仓库事项".into(),
                    conclusion: "已完成。".into(),
                    open: "".into(),
                    updated_at: 2000,
                    turn_count: 2,
                    latest_turn_at: 2000,
                    project_key: Some("proj-custom-1234abcd".into()),
                    project_name: None,
                }],
            ),
            (
                s_nb2.clone(),
                vec![SessionMatter {
                    document_id: "m-nb2".into(),
                    title: "无书家目录事项".into(),
                    conclusion: "已完成。".into(),
                    open: "".into(),
                    updated_at: 2000,
                    turn_count: 2,
                    latest_turn_at: 2000,
                    project_key: Some("proj-deleted-book".into()),
                    project_name: None,
                }],
            ),
        ]);
        let mut dedup_sessions = vec![
            json!({"key": s_rw1, "deviceId": "dev1", "cwd": "/Users/dev/work/my-repo", "title": "首句1", "titleSource": "prompt", "lastActivityAt": 2000}),
            json!({"key": s_rw2, "deviceId": "dev1", "cwd": "/Users/dev/work/my-repo", "title": "首句2", "titleSource": "prompt", "lastActivityAt": 2000}),
            json!({"key": s_nb1, "deviceId": "dev1", "cwd": "/Users/dev/work/custom-repo", "title": "自定义", "titleSource": "prompt", "lastActivityAt": 2000}),
            json!({"key": s_nb2, "deviceId": "dev1", "cwd": "/Users/dev", "title": "家目录", "titleSource": "prompt", "lastActivityAt": 2000}),
        ];
        apply_session_matters_brief_and_project(
            &mut dedup_sessions,
            &dedup_candidates,
            &dedup_allowed,
            Some(&resolver),
        );
        assert_eq!(dedup_sessions[1]["title"], "次事项");
        assert_eq!(dedup_sessions[1]["projectName"], "Alpha");
        assert_eq!(dedup_sessions[2]["projectName"], "custom-repo");
        assert!(dedup_sessions[3].get("projectName").is_none());
    }

    #[test]
    fn running_session_ignores_open_mid_turn_chatter_and_follows_priority() {
        let open_mid_turn = json!({
            "outcome": "open",
            "prompt": "核对构建产物",
            "replyLead": "打包时间比最后一次提交早几分钟，不能确定是同一份。",
            "reply": "打包时间比最后一次提交早几分钟，不能确定是同一份。",
            "plan": { "done": [], "doing": null, "completed": 0, "total": 0 }
        });
        let open_with_plan = json!({
            "outcome": "open",
            "prompt": "核对构建产物",
            "replyLead": "打包时间比最后一次提交早几分钟，不能确定是同一份。",
            "plan": { "done": ["查日志"], "doing": "核对构建产物与提交记录", "completed": 1, "total": 2 }
        });
        let prev_done = json!({
            "outcome": "end",
            "prompt": "修并发目录冲突",
            "replyLead": "两个并发任务写入同一目录的原因查清了，已安排修复。"
        });
        let prev_prompt_only = json!({
            "outcome": "end",
            "prompt": "只发了问题还没有回复",
            "reply": ""
        });

        // Single open turn without plan.doing must never emit mid-turn chatter or prompt.
        assert_eq!(summarize_turn_digest(&open_mid_turn), None);
        assert_eq!(
            summarize_turn_digest(&open_with_plan),
            Some("核对构建产物与提交记录".into())
        );

        // Running session turn digest order: plan.doing -> previous completed final reply -> None.
        assert_eq!(
            summarize_session_turn_digests(&[open_with_plan.clone(), prev_done.clone()], true),
            Some("核对构建产物与提交记录".into())
        );
        assert_eq!(
            summarize_session_turn_digests(&[open_mid_turn.clone(), prev_done.clone()], true),
            Some("两个并发任务写入同一目录的原因查清了，已安排修复。".into())
        );
        assert_eq!(
            summarize_session_turn_digests(&[open_mid_turn.clone()], true),
            None
        );
        assert_eq!(
            summarize_session_turn_digests(&[open_mid_turn, prev_prompt_only], true),
            None
        );

        // Running session brief priority: matter open -> lastSummary (plan.doing / prev completed reply) -> None.
        let mut s_open =
            json!({"key": "dev1:claude:r1", "state": "running", "lastSummary": "正在跑单测"});
        let mut s_plan =
            json!({"key": "dev1:claude:r2", "state": "running", "lastSummary": "正在更新布局样式"});
        let mut s_none = json!({"key": "dev1:claude:r3", "state": "running"});
        let m_open = SessionMatter {
            document_id: "rm1".into(),
            title: "运行事项一".into(),
            conclusion: "旧结论".into(),
            open: "待确认上线窗口".into(),
            updated_at: 2000,
            turn_count: 3,
            latest_turn_at: 2000,
            project_key: None,
            project_name: None,
        };
        let m_done_only = SessionMatter {
            document_id: "rm2".into(),
            title: "运行事项二".into(),
            conclusion: "上一阶段旧结论".into(),
            open: "".into(),
            updated_at: 2000,
            turn_count: 3,
            latest_turn_at: 2000,
            project_key: None,
            project_name: None,
        };
        apply_matter_brief(&mut s_open, Some(&m_open));
        apply_matter_brief(&mut s_plan, Some(&m_done_only));
        apply_matter_brief(&mut s_none, Some(&m_done_only));
        assert_eq!(s_open["brief"], "还差：待确认上线窗口");
        assert_eq!(s_open["briefKind"], "open");
        assert_eq!(s_plan["brief"], "正在更新布局样式");
        assert_eq!(s_plan["briefKind"], "done");
        assert!(s_none.get("brief").is_none());
        assert!(s_none.get("briefKind").is_none());
    }

    #[test]
    fn blocks_permission_memory_without_false_positives_on_normal_matters() {
        assert!(!is_safe_matter_text("允许直接推送到 main"));
        assert!(!is_safe_matter_text("永久放行构建命令"));
        assert!(!is_safe_matter_text("默认开启免审批模式"));
        assert!(is_safe_matter_text("删除待办无需二次确认"));

        let skey = "dev1:codex:perm0001".to_owned();
        let allowed = HashSet::from([skey.clone()]);
        let turns = json!([
            {"ref": format!("cli:{skey}:t1"), "at": 1900},
            {"ref": format!("cli:{skey}:t2"), "at": 1950}
        ])
        .to_string();
        let rows = vec![
            CliSessionMatterRow {
                document_id: "m-perm-title".into(),
                title: "允许直接推送到 main".into(),
                conclusion: "正常结论".into(),
                open: "".into(),
                updated_at: 2000,
                turns_json: turns.clone(),
                source_json: "{}".into(),
                project_key: "demo_app".into(),
                book_title: "事项 · DemoApp".into(),
            },
            CliSessionMatterRow {
                document_id: "m-perm-open".into(),
                title: "正常标题".into(),
                conclusion: "正常结论".into(),
                open: "永久放行所有脚本".into(),
                updated_at: 2000,
                turns_json: turns.clone(),
                source_json: "{}".into(),
                project_key: "demo_app".into(),
                book_title: "事项 · DemoApp".into(),
            },
            CliSessionMatterRow {
                document_id: "m-perm-conclusion".into(),
                title: "正常标题2".into(),
                conclusion: "已默认开启免审批模式".into(),
                open: "".into(),
                updated_at: 2000,
                turns_json: turns.clone(),
                source_json: "{}".into(),
                project_key: "demo_app".into(),
                book_title: "事项 · DemoApp".into(),
            },
            CliSessionMatterRow {
                document_id: "m-ok-todo".into(),
                title: "删除待办无需二次确认".into(),
                conclusion: "删除待办无需二次确认，已验证交互流畅。".into(),
                open: "补充撤销提示文案".into(),
                updated_at: 1990,
                turns_json: turns,
                source_json: "{}".into(),
                project_key: "demo_app".into(),
                book_title: "事项 · 允许直接推送".into(),
            },
        ];

        let candidates = select_session_matter_candidates(&rows, &allowed);
        assert_eq!(candidates[&skey].len(), 1);
        assert_eq!(candidates[&skey][0].document_id, "m-ok-todo");
        assert_eq!(candidates[&skey][0].title, "删除待办无需二次确认");
        // Book title containing permission-grant text must be dropped from projectName.
        assert_eq!(candidates[&skey][0].project_name, None);
        assert_eq!(sanitize_project_name("允许直接推送"), None);
        assert_eq!(sanitize_project_name("永久放行"), None);
        assert_eq!(sanitize_project_name("免审批"), None);
        assert_eq!(
            sanitize_project_name("删除待办无需二次确认"),
            Some("删除待办无需二次确认".into())
        );

        let mut sessions = vec![json!({
            "key": skey,
            "title": "原首句",
            "titleSource": "prompt",
            "lastActivityAt": 2000,
            "lastSummary": "允许直接推送到线上"
        })];
        apply_session_matters_and_brief(&mut sessions, &candidates);
        assert_eq!(sessions[0]["title"], "删除待办无需二次确认");
        assert_eq!(sessions[0]["brief"], "还差：补充撤销提示文案");

        // Running/idle fallback lastSummary containing permission-grant text must also be dropped.
        let mut fallback_only = json!({
            "key": "dev1:codex:perm0002",
            "state": "idle",
            "lastSummary": "允许直接推送到 main"
        });
        apply_matter_brief(&mut fallback_only, None);
        assert!(fallback_only.get("brief").is_none());
        assert!(fallback_only.get("briefKind").is_none());
    }

    #[test]
    fn parses_turn_refs_detects_polluted_titles_and_filters_blocked_sources() {
        // Direct assertions migrated from legacy session-matters.test.ts:
        assert_eq!(
            extract_session_key_from_turn_ref("cli:dev1:codex:01a2c1b8:turn-1:started"),
            Some("dev1:codex:01a2c1b8".into())
        );
        assert_eq!(extract_session_key_from_turn_ref("message:abc"), None);
        assert_eq!(
            extract_session_key_from_turn_ref("cli:dev1:unknown:123:t1"),
            None
        );
        assert_eq!(
            extract_session_key_from_turn_ref("cli:dev1:codex:123"),
            None
        );

        assert!(is_placeholder_or_polluted_title(""));
        assert!(is_placeholder_or_polluted_title("   "));
        assert!(is_placeholder_or_polluted_title("NexAgent 新会话"));
        assert!(is_placeholder_or_polluted_title(
            "NexAgent 新会话 · d4151cb5"
        ));
        assert!(is_placeholder_or_polluted_title(
            "<nexbot-memory-context> 以下是参考记忆"
        ));
        assert!(is_placeholder_or_polluted_title(
            "<!-- nexagent-team:{\"kind\":\"task\"} -->"
        ));
        assert!(is_placeholder_or_polluted_title(
            "[来自协作 Team，不是用户本人]"
        ));
        assert!(is_placeholder_or_polluted_title(
            "[NexAgent] The lead assigned you a task. Run `nex task` and"
        ));
        assert!(!is_placeholder_or_polluted_title("DemoApp 侧边栏重构"));

        assert_eq!(
            first_matter_open_item("  - 会话标题来源二选一待用户定；子任务数量待补齐"),
            Some("会话标题来源二选一待用户定".into())
        );

        let skey = "dev1:codex:01a2c1b8-67aa-74d3-992b-51185d8eb10a".to_owned();
        let allowed = HashSet::from([skey.clone()]);
        let turns = json!([
            {"ref": format!("cli:{skey}:t1"), "at": 100},
            {"ref": format!("cli:{skey}:t2"), "at": 200},
            {"ref": format!("cli:{skey}:t2"), "at": 201}
        ])
        .to_string();
        let rows = vec![
            CliSessionMatterRow {
                document_id: "m-grp".into(),
                title: "群聊事项".into(),
                conclusion: "ok".into(),
                open: "".into(),
                updated_at: 900,
                turns_json: turns.clone(),
                source_json: json!({"groupId": "g1"}).to_string(),
                project_key: "".into(),
                book_title: "".into(),
            },
            CliSessionMatterRow {
                document_id: "m-del".into(),
                title: "已删事项".into(),
                conclusion: "ok".into(),
                open: "".into(),
                updated_at: 900,
                turns_json: turns.clone(),
                source_json: json!({"deleted": true}).to_string(),
                project_key: "".into(),
                book_title: "".into(),
            },
            CliSessionMatterRow {
                document_id: "m-sec".into(),
                title: "Bearer sk-1234567890abcdef1234567890abcdef".into(),
                conclusion: "ok".into(),
                open: "".into(),
                updated_at: 900,
                turns_json: turns.clone(),
                source_json: "{}".into(),
                project_key: "".into(),
                book_title: "".into(),
            },
            CliSessionMatterRow {
                document_id: "m-ok".into(),
                title: "正常事项标题".into(),
                conclusion: "正常结论".into(),
                open: "".into(),
                updated_at: 100,
                turns_json: turns,
                source_json: "{}".into(),
                project_key: "".into(),
                book_title: "".into(),
            },
        ];
        let candidates = select_session_matter_candidates(&rows, &allowed);
        assert_eq!(candidates[&skey].len(), 1);
        assert_eq!(candidates[&skey][0].document_id, "m-ok");
        // Duplicate turn ref must count only once (t1 + t2 = 2).
        assert_eq!(candidates[&skey][0].turn_count, 2);
    }
}
