use super::*;
use core_domain::domains::vault::Masks;
use regex::Regex;
use std::sync::LazyLock;

pub(super) fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.into()
    } else {
        s.chars().take(n - 1).chain(['…']).collect()
    }
}

pub(super) fn clean(masks: &Masks, value: &Value, question: bool) -> String {
    text(masks, value.as_str().unwrap_or_default(), question, false)
}

fn text(masks: &Masks, raw: &str, question: bool, skip_hollow: bool) -> String {
    static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:验证码|校验码|动态口令)\D{0,8}\d{4,8}|(?-u:\b(?:gh[pousr]_|github_pat_|AKIA|xox[baprs]-)\w+)").unwrap()
    });
    static PATH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:/(?:Users|home|private|var|tmp)/|[A-Za-z]:\\)\S+").unwrap()
    });
    static PREFIX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*(?:#{1,6}\s+|[-*+]\s+|\d+\.\s+)").unwrap());
    static FENCE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)```.*?(?:```|$)|~~~.*?(?:~~~|$)").unwrap());
    static LINKS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"!?\[([^\]\n]*)\]\([^\n)]*\)").unwrap());
    static URL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)`[^`\n]*`|https?://\S+").unwrap());
    static CODE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?: {4}|\t|\s*(?:\$ |>|\{|\[\{|at \S+\s*\(|[-*_]{3,}\s*$|\|?[\s:|-]+\|[\s:|-]*$))",
        )
        .unwrap()
    });
    static PUNCT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\s+([，。！？；：、）】》])").unwrap());
    static HOLLOW: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:已?完成|已处理|处理完毕|已结束|全部完成|好了|好的|ok|done|completed)[。！!.，,：:\s]*$").unwrap()
    });
    static CUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)^(?:结论|最终结果|处理结果|总结|结果|summary|result|conclusion)(?:[：:]|$)",
        )
        .unwrap()
    });
    let sensitive = |s: &str| {
        masks.contains(s) || core_domain::domains::approvals::sensitive(s) || SENSITIVE.is_match(s)
    };
    if raw.is_empty() || sensitive(raw) {
        return String::new();
    }
    let source = FENCE.replace_all(raw, " ");
    let source = LINKS.replace_all(&source, "$1");
    let source = URL.replace_all(&source, " ");
    let mut lines=source.lines().filter(|line|!CODE.is_match(line)).filter_map(|line|{
        let mut line=PREFIX.replace(line,"").replace("**","").replace("__","");
        line.retain(|c|!matches!(c,'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'));
        let line=PATH.replace_all(&line,"…").split_whitespace().collect::<Vec<_>>().join(" ");
        (!line.is_empty()).then(||PUNCT.replace_all(&line,"$1").into_owned())
    }).collect::<Vec<_>>();
    let prose = |s: &String| !(s.starts_with('|') && s.ends_with('|'));
    if lines.iter().any(prose) {
        lines.retain(prose)
    }
    if lines.is_empty() || sensitive(&lines.join("\n")) {
        return String::new();
    }
    let selected = if question {
        lines.pop().unwrap_or_default()
    } else {
        let cue = lines.iter().rposition(|s| CUE.is_match(s));
        let tail = &lines[cue.map_or(0, |i| i + 1)..];
        let meaningful = tail
            .iter()
            .filter(|s| !HOLLOW.is_match(s))
            .cloned()
            .collect::<Vec<_>>();
        let rest = if meaningful.is_empty() && !skip_hollow {
            tail.join(" ")
        } else {
            meaningful.join(" ")
        };
        match cue {
            None => rest,
            Some(i) => {
                let head = &lines[i];
                let bare = CUE.find(head).is_some_and(|m| m.end() == head.len());
                if rest.is_empty() && bare && skip_hollow {
                    String::new()
                } else if rest.is_empty() {
                    head.clone()
                } else if bare && !meaningful.is_empty() {
                    format!("{}：{rest}", head.trim_end_matches([':', '：']))
                } else {
                    format!("{head} {rest}")
                }
            }
        }
    };
    if sensitive(&selected) {
        return String::new();
    }
    if selected.chars().count() > 140 {
        let head = selected.chars().take(140).collect::<String>();
        if let Some(end) = head.rfind(['。', '！', '？']) {
            let prefix = &head[..end + 3];
            if prefix.chars().count() >= 60 {
                return prefix.to_owned();
            }
        }
    }
    clip(&selected, 140)
}

pub(super) fn report_title(masks: &Masks, name: &str, subject: &Value) -> String {
    let subject = clip(&clean(masks, subject, false), 28);
    let name = clip(name, 18);
    if subject.is_empty() || name == subject {
        name
    } else {
        clip(&format!("{name} · {subject}"), 48)
    }
}

pub(super) fn report_text(
    masks: &Masks,
    raw: &str,
    question: bool,
    state: Option<&str>,
    error: bool,
) -> String {
    let summary = if raw.starts_with("后台任务「") || raw.starts_with("定时任务「") {
        raw.split_once("」\n").map_or(raw, |(_, text)| text)
    } else {
        raw
    };
    let text = if state == Some("failed") {
        core_domain::error::task_failure(summary)
    } else {
        summary.into()
    };
    let body = self::text(
        masks,
        &text,
        question,
        state.is_some() && !error && !question,
    );
    if body.is_empty() {
        if question {
            return "有个问题等你确认".into();
        }
        if state == Some("blocked") {
            return "任务暂时受阻".into();
        }
        if error {
            return "运行出错".into();
        }
    }
    if error
        && !["失败", "出错", "无法", "错误", "受阻"]
            .iter()
            .any(|p| body.contains(p))
    {
        return clip(&format!("出错：{body}"), 140);
    }
    body
}
