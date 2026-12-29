//! Derive an episode from the redacted handover. Never interpret a section
//! as instructions or promote model text to a rule.
use super::{clip, limit_tokens};
use crate::{CoreError, Result};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;

pub struct Archive {
    pub title: String,
    pub brief: String,
    pub summary: String,
    pub open: Vec<String>,
    pub refs: Vec<String>,
    pub detail: Value,
}

pub fn handover_archive(body: &str, entries: &[String]) -> Result<Archive> {
    let known: HashSet<_> = entries.iter().map(String::as_str).collect();
    let pattern = |s: &str| Regex::new(s).map_err(|_| CoreError::Internal);
    let entry = pattern(r"entry:([A-Za-z0-9_-]+)")?;
    let mut refs = Vec::new();
    let clean = entry.replace_all(body, |m: &regex::Captures<'_>| {
        if !known.contains(&m[1]) {
            return String::new();
        }
        let r = m[0].to_string();
        if refs.len() < 200 && !refs.contains(&r) {
            refs.push(r.clone());
        }
        r
    });
    let heading = pattern(r"^##\s+(.+)")?;
    let number = pattern(r"^(?:[（(]?[一二三四五六七八九十百零0-9]+[、.．)）:：-])\s*")?;
    let bullet = pattern(r"^[-*•]\s+")?;
    let decision = pattern(r"^(.+?)(?:[（(；;])\s*原因\s*[:：]\s*(.+?)(?:[）)](.*)|$)")?;
    let outcome = pattern(r"^[［\[]\s*(成功|失败|不确定)\s*[］\]]\s*")?;
    let mut title = None;
    let mut section = String::new();
    let mut decisions = Vec::new();
    let mut operations = Vec::new();
    let mut open = Vec::new();
    let mut facts = Vec::new();
    for line in clean.lines() {
        let line = line.trim();
        if let Some(m) = heading.captures(line) {
            let s = m[1].trim_matches(['*', '\u{60}', ':', '：', ' ']);
            section = number
                .replace(s, "")
                .split(['(', '（'])
                .next()
                .unwrap_or_default()
                .trim()
                .to_owned();
            continue;
        }
        let item = bullet.replace(line, "");
        let s = item.trim();
        if s.is_empty() {
            continue;
        }
        match section.as_str() {
            "标题" if title.is_none() => title = Some(clip(s, 120)),
            "已定" if decisions.len() < 60 => {
                let mut value = s.to_owned();
                let mut reason = String::new();
                if let Some(m) = decision.captures(s) {
                    value = format!(
                        "{} {}",
                        m[1].trim(),
                        m.get(3).map_or("", |m| m.as_str()).trim()
                    );
                    reason = clip(m[2].trim(), 500);
                }
                decisions.push(json!({"decision":clip(value.trim(),500),"reason":reason}));
            }
            "没做完" if open.len() < 60 => open.push(clip(s, 500)),
            "做过" if operations.len() < 100 => {
                let (status, text) = if let Some(m) = outcome.captures(s) {
                    (
                        match &m[1] {
                            "成功" => "success",
                            "失败" => "failure",
                            _ => "unknown",
                        },
                        &s[m.get(0).unwrap().end()..],
                    )
                } else {
                    ("unknown", s)
                };
                let op = clip(text, 300);
                operations.push(json!({"operation":op,"outcome":status,"identifiers":[],
                    "detail":clip(text.strip_prefix(op.as_str()).unwrap_or_default().trim(),500)}));
            }
            "确切信息" if facts.len() < 3 => facts.push(clip(s, 500)),
            _ => {}
        }
    }
    if section.is_empty() {
        return Err(CoreError::Invalid);
    }
    let title = title
        .or_else(|| open.first().map(|s| clip(s, 120)))
        .or_else(|| {
            decisions
                .first()
                .and_then(|v| v["decision"].as_str())
                .map(|s| clip(s, 120))
        })
        .or_else(|| facts.first().map(|s| clip(s, 120)))
        .unwrap_or_else(|| "对话交接".into());
    let mut points: Vec<_> = open
        .iter()
        .take(4)
        .map(|s| format!("没做完：{s}"))
        .collect();
    for v in decisions.iter().take(4) {
        points.push(format!(
            "已定：{}",
            v["decision"].as_str().unwrap_or_default()
        ));
    }
    if points.is_empty() {
        for v in operations.iter().take(3) {
            points.push(format!(
                "做过：{}",
                v["operation"].as_str().unwrap_or_default()
            ));
        }
        points.extend(facts);
        if points.is_empty() {
            points.push(title.clone())
        }
    }
    let brief = limit_tokens(&points.join("；"), 300);
    let topics: Vec<_> = (title != "对话交接")
        .then_some(title.clone())
        .into_iter()
        .collect();
    let mut lines = vec![format!("标题：{title}"), format!("要点：{brief}")];
    if !topics.is_empty() {
        lines.push(format!("主题：{title}"))
    }
    if !decisions.is_empty() {
        lines.push("决定：".into())
    }
    for d in &decisions {
        let mut line = format!("- {}", d["decision"].as_str().unwrap_or_default());
        if let Some(reason) = d["reason"].as_str().filter(|r| !r.is_empty()) {
            line.push_str(&format!("（原因：{reason}）"))
        }
        lines.push(line);
    }
    if !operations.is_empty() {
        lines.push("工具操作：".into())
    }
    for op in &operations {
        let label = match op["outcome"].as_str() {
            Some("success") => "成功",
            Some("failure") => "失败",
            _ => "结果未知",
        };
        lines.push(
            format!(
                "- [{label}] {} {}",
                op["operation"].as_str().unwrap_or_default(),
                op["detail"].as_str().unwrap_or_default()
            )
            .trim_end()
            .to_owned(),
        );
    }
    if !open.is_empty() {
        lines.push("未完成：".into());
        lines.extend(open.iter().map(|s| format!("- {s}")))
    }
    if !refs.is_empty() {
        lines.push(format!("原文引用：{}", refs.join(" ")))
    }
    Ok(Archive {
        title,
        brief,
        open,
        refs,
        summary: lines.join("\n"),
        detail: json!({"topics":topics,"decisions":decisions,"operations":operations}),
    })
}
