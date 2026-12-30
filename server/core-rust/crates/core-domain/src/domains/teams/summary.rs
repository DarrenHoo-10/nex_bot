//! Text shown by the legacy team cards. Clip in UTF-16 units as in JS.
use super::*;
use std::collections::BTreeMap;

pub fn clip(raw: &str, max: usize) -> String {
    let raw = raw.trim();
    if raw.encode_utf16().count() <= max {
        return raw.into();
    }
    let mut used = 0;
    let body: String = raw
        .chars()
        .take_while(|ch| {
            used += ch.len_utf16();
            used < max
        })
        .collect();
    format!("{}…", body.trim_end())
}
fn strip(text: &str) -> String {
    static LEAD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^\s*(?:\[NexAgent team\]\s+From\s+[^\n]+|\[来自协作 Team，不是用户本人\])(?:\r?\n)*",
        )
        .unwrap()
    });
    static RULES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\s*协作规则\s*[:：]\s*(?:\r?\n-\s[^\n]*)+(?:\r?\n)*").unwrap()
    });
    let raw = LEAD.replace(text.trim(), "");
    let raw = RULES.replace(&raw, "");
    let mut lines = raw.lines().collect::<Vec<_>>();
    for _ in 0..3 {
        if lines.last().is_some_and(|s| {
            [
                "当前指派编号 ",
                "如需跟进请运行",
                "如果修改请运行",
                "主控提示（",
                "答复方式：",
                "完成后请用",
                "完成后请运行",
                "完成后请再次运行",
                "全部完成后运行",
            ]
            .iter()
            .any(|p| s.starts_with(p))
        }) {
            lines.pop();
        } else {
            break;
        }
    }
    lines.join("\n").trim().into()
}
fn clean(line: &str) -> String {
    static MARK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\*\*([^*]+)\*\*|__([^_]+)__|`([^`]+)`").unwrap());
    MARK.replace_all(line.trim().trim_start_matches('#').trim(), "$1$2$3")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
static VERDICT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:交付结论|审查结论|复审结论|总体结论|结论|摘要|简报|总结|summary|verdict|conclusion)\s*[:：]\s*(.+)$").unwrap()
});
static BULLET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[-*•]|[0-9]+[.)、])\s+").unwrap());
static FINDING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:[-*•]|[0-9]+[.)、])\s*(?:\*\*)?\[?(p[0-3]|critical|high|medium|low|阻塞|严重|高|中|低)(?:\]|\s|[:：–—）)-]|优先级|\*\*)").unwrap()
});
fn severity(value: &str) -> (usize, String, String) {
    let level = value.trim().to_lowercase();
    let (n, id, label) = match level.as_str() {
        "p0" | "critical" | "blocker" | "阻塞" => (0, "p0", "P0"),
        "p1" | "严重" => (1, "p1", "P1"),
        "p2" => (2, "p2", "P2"),
        "p3" => (3, "p3", "P3"),
        "high" | "高" => (4, "high", "高"),
        "" | "medium" | "中" => (5, "medium", "中"),
        "low" | "低" => (6, "low", "低"),
        _ => return (99, level, value.to_uppercase()),
    };
    (n, id.into(), label.into())
}
fn lines(body: &str, review: bool) -> Vec<&str> {
    let mut code = false;
    let mut out = vec![];
    for line in body.lines().map(str::trim) {
        if line.starts_with("```") {
            code = !code;
            continue;
        }
        if code || line.is_empty() {
            continue;
        }
        let heading = line
            .trim_start_matches('#')
            .trim_start_matches('*')
            .trim()
            .to_lowercase();
        if heading.starts_with("verification")
            || if review {
                ["testing", "test ", "environment"]
                    .iter()
                    .any(|h| heading.starts_with(h))
            } else {
                heading.starts_with("detailed log") || heading.starts_with("raw output")
            }
        {
            break;
        }
        out.push(line)
    }
    out
}
fn sentence(line: &str) -> &str {
    for (i, ch) in line.char_indices() {
        let end = i + ch.len_utf8();
        if "。！？；".contains(ch)
            || ".!?".contains(ch) && line[end..].starts_with(char::is_whitespace)
        {
            return &line[..end];
        }
    }
    line
}
fn explicit(brief: &str) -> String {
    clip(
        &brief
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .take(4)
            .collect::<Vec<_>>()
            .join("\n"),
        320,
    )
}
fn prose(lines: &[&str], task: bool) -> String {
    let mut picked = vec![];
    for line in lines {
        if line.starts_with('#') {
            if !picked.is_empty() {
                break;
            }
            continue;
        }
        if BULLET.is_match(line) {
            let cleaned = clean(&BULLET.replace(line, ""));
            if !cleaned.is_empty() {
                picked.push(format!(
                    "- {}",
                    clip(sentence(&cleaned), if task { 95 } else { 90 })
                ))
            }
        } else {
            let text = clean(line);
            let captures = VERDICT.captures(&text);
            picked.push(clip(captures.as_ref().map_or(&text[..], |c| &c[1]), 140))
        }
        if picked.len() == 3 {
            break;
        }
    }
    clip(&picked.join("\n"), 280)
}
pub fn report(
    body: &str,
    brief: &str,
    findings: &[Value],
    review: bool,
    failed: bool,
) -> (String, Vec<Value>) {
    let plain = strip(body);
    let lines = lines(&plain, review);
    let mut counts = BTreeMap::new();
    for f in findings {
        *counts
            .entry(severity(f["severity"].as_str().unwrap_or_default()))
            .or_insert(0usize) += 1
    }
    if findings.is_empty() && review {
        for c in lines.iter().filter_map(|l| FINDING.captures(l)) {
            *counts.entry(severity(&c[1])).or_default() += 1
        }
    }
    let counts:Vec<_>=counts.into_iter().map(|((_,severity,label),count)|json!({"severity":severity,"label":label,"count":count})).collect();
    let supplied = strip(brief);
    if !supplied.is_empty() {
        return (explicit(&supplied), counts);
    }
    if !review {
        let summary = prose(&lines, false);
        return (
            if !summary.is_empty() {
                summary
            } else if failed {
                "任务执行失败".into()
            } else {
                "任务已完成。".into()
            },
            counts,
        );
    }
    for line in &lines {
        if let Some(c) = VERDICT.captures(&clean(line)) {
            return (clip(&c[1], 160), counts);
        }
    }
    let mut choices = lines
        .iter()
        .filter(|s| !s.starts_with('#') && !FINDING.is_match(s))
        .map(|l| clean(l));
    let summary = if let Some(first) = choices.next() {
        if first.encode_utf16().count() <= 24 && !first.contains(['。', '！', '？', '.', '!', '?'])
        {
            choices.next().unwrap_or(first)
        } else {
            first
        }
    } else if !counts.is_empty() {
        let labels = counts
            .iter()
            .map(|n| {
                let label = n["label"].as_str().unwrap_or_default();
                if label.starts_with('P') {
                    format!("{} 个 {label}", n["count"])
                } else {
                    format!("{} 个{label}优先级", n["count"])
                }
            })
            .collect::<Vec<_>>()
            .join("、");
        format!("发现 {labels}问题，详情可点进会话查看。")
    } else if let Some(line) = lines.first() {
        clean(line)
    } else if failed {
        "审查未能完成".into()
    } else {
        "审查完成，未发现阻塞问题。".into()
    };
    (clip(&summary, 160), counts)
}
pub fn task(title: &str, body: &str, goal: &str, brief: &str) -> (String, String) {
    static GOAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:任务目标|目标|目的|goal|objective)\s*[:：]\s*(.+)$").unwrap()
    });
    let text = strip(body);
    let mut goal = clip(&clean(&strip(goal)), 140);
    let mut content = vec![];
    let mut goal_heading = false;
    for l in lines(&text, false) {
        let line = clean(l);
        if goal_heading {
            if goal.is_empty() {
                goal = clip(&line, 140)
            }
            goal_heading = false;
            continue;
        }
        if l.starts_with('#')
            && matches!(
                line.as_str(),
                "任务目标" | "目标" | "目的" | "Goal" | "Objective"
            )
        {
            goal_heading = true;
            continue;
        }
        if let Some(m) = GOAL.captures(&line) {
            if goal.is_empty() {
                goal = clip(&m[1], 140)
            }
            continue;
        }
        if line != title && line != goal {
            content.push(l)
        }
    }
    if goal.is_empty() {
        goal = clip(&clean(title), 120)
    }
    let brief = if brief.trim().is_empty() {
        prose(&content, true)
    } else {
        explicit(&strip(brief))
    };
    (goal, brief)
}
pub fn blockers(body: &str, reason: &str, help: &str) -> (String, String) {
    static REASON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:阻塞原因|失败原因|异常原因|报错原因|卡点|阻塞|blocker|blocked(?: by)?|failure(?: reason)?)\s*[:：]\s*(.+)").unwrap()
    });
    static HELP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:需要协助|需协助|需要支持|需要确认|需要决策|需要主控|待确认|协助需求|请求协助|needs?(?: help| assistance| input| decision)?|help needed|action needed)\s*[:：]\s*(.+)").unwrap()
    });
    let (mut reason, mut help) = (clean(reason), clean(help));
    for l in lines(body, false) {
        let t = clean(&BULLET.replace(l, ""));
        if reason.is_empty()
            && let Some(m) = REASON.captures(&t)
        {
            reason = m[1].into()
        }
        if help.is_empty()
            && let Some(m) = HELP.captures(&t)
        {
            help = m[1].into()
        }
    }
    (clip(&reason, 180), clip(&help, 180))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reports_match_previous_core() {
        let data: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/D23/legacy.json"
        )))
        .unwrap();
        for case in data["summaries"].as_array().unwrap() {
            let i = &case["input"];
            let (brief, counts) = report(
                i["body"].as_str().unwrap_or_default(),
                i["brief"].as_str().unwrap_or_default(),
                i["findings"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default(),
                i["isReview"] == true,
                i["outcome"] == "failed",
            );
            assert_eq!(
                json!({"brief":brief,"findingCounts":counts}),
                case["expected"]
            )
        }
    }
}

/// D13 shows a worker's conclusion to other participants. Strip private
/// terminal output before truncating so a partial key cannot survive the cut.
pub fn public_prose(raw: &str) -> String {
    static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?im)^[ \t]*(?:[$%] |PS [^>\n]*>).*|\b[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}(?::(?:claude|codex|agy|zcode|pi):[\w-]+)?|\b(?:claude|codex|agy|zcode|pi):[\w-]{8,}|\b(?:git|gh|npm|pnpm|npx|yarn|pip3?|curl|wget|sudo|ssh|scp|xcodebuild|kubectl|nex|bash|pwsh|sh|zsh|docker|node|python3?|cargo|cmd|powershell)[ \t]+[ -~]+"
    ).expect("team privacy filter")
    });
    static PATH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r#"https?://[^\s)\]>"'，。；、）】]+|[^\s，。；、！？（）【】"'<>]*[/\\][^\s，。；、！？（）【】"'<>]*"#
    ).expect("team path filter")
    });
    let mut prose = String::new();
    let mut rest = raw;
    while let Some(i) = rest.find(['`', '~']) {
        prose.push_str(&rest[..i]);
        rest = &rest[i..];
        let marker = if rest.starts_with("```") {
            "```"
        } else if rest.starts_with("~~~") {
            "~~~"
        } else {
            prose.push(' ');
            rest = &rest[1..];
            continue;
        };
        rest = &rest[3..];
        let Some((_, after)) = rest.split_once(marker) else {
            rest = "";
            break;
        };
        rest = after;
    }
    prose.push_str(rest);
    let text = PRIVATE.replace_all(&prose, "");
    let text = PATH.replace_all(&text, |m: &regex::Captures<'_>| {
        let token = &m[0];
        if token.starts_with("https://")
            || token.starts_with("http://")
            || token
                .split('/')
                .all(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        {
            token.to_owned()
        } else {
            String::new()
        }
    });
    text.trim().into()
}

#[test]
fn public_report_does_not_expose_worker_terminal_or_session() {
    let shown = public_prose(
        "通过 9/10 https://example.org/pr/1\n```sh\ngit push origin main\n```\n/Users/test/app.rs C:\\work\\a.txt codex:123456789\nnex report --outcome succeeded",
    );
    assert_eq!(shown.trim(), "通过 9/10 https://example.org/pr/1");
}
