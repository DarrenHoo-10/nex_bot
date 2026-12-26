use super::wiki::{clip, fence, units};
use crate::legacy_digest::hash;
use regex::Regex;
use std::{collections::HashSet, sync::LazyLock};

static HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s{0,3}(#{1,6})\s+(.+?)\s*#*\s*$").expect("heading"));
static ITEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:[-*+]|\d+[.)])\s+").expect("list"));
static SEP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*\|?\s*:?-{3,}:?\s*(?:\|\s*:?-{3,}:?\s*)+\|?\s*$").expect("table")
});
static RULE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:[-*_]\s*){3,}$").expect("rule"));
const LIMIT: usize = 800;
pub struct Chunk {
    pub heading: String,
    pub start: usize,
    pub end: usize,
    pub content: String,
    pub digest: String,
}
fn push(out: &mut Vec<Chunk>, heading: &str, start: usize, end: usize, content: &str) {
    let content = content.trim();
    if !content.is_empty() {
        out.push(Chunk {
            heading: heading.to_owned(),
            start,
            end,
            content: content.to_owned(),
            digest: hash(&format!("{heading}\0{content}")),
        })
    }
}
fn split(out: &mut Vec<Chunk>, heading: &str, start: usize, lines: &[&str]) {
    let joined = lines.join("\n");
    if units(joined.trim()) <= LIMIT {
        return push(out, heading, start, start + lines.len() - 1, &joined);
    }
    let (mut first, mut len) = (0, 0);
    for (i, line) in lines.iter().enumerate() {
        let size = units(line);
        if len + size + 1 > LIMIT && i > first {
            push(
                out,
                heading,
                start + first,
                start + i - 1,
                &lines[first..i].join("\n"),
            );
            first = i;
            len = 0;
        }
        if size <= LIMIT {
            len += size + usize::from(i > first);
            continue;
        }
        let mut rest = *line;
        while !rest.is_empty() {
            let window = clip(rest, LIMIT);
            let cut = if window.len() == rest.len() {
                window.len()
            } else {
                window
                    .rmatch_indices(['。', '！', '？', '；', '.', '!', '?', ';', ' '])
                    .next()
                    .filter(|(i, _)| units(&window[..*i]) >= LIMIT / 2)
                    .map_or(window.len(), |(i, c)| i + c.len())
            };
            push(out, heading, start + i, start + i, &rest[..cut]);
            rest = rest[cut..].trim_start();
        }
        first = i + 1;
        len = 0;
    }
    if first < lines.len() {
        push(
            out,
            heading,
            start + first,
            start + lines.len() - 1,
            &lines[first..].join("\n"),
        )
    }
}
pub fn chunks(content: &str) -> Vec<Chunk> {
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<_> = normalized.split('\n').collect();
    let indent = |s: &str| {
        s.chars()
            .take_while(|c| c.is_whitespace())
            .map(|c| if c == '\t' { 2 } else { 1 })
            .sum::<usize>()
    };
    let skip = |s: &str| s.trim().is_empty() || RULE.is_match(s);
    let row = |s: &str| s.contains('|') && !HEADING.is_match(s);
    let table = |i: usize| row(lines[i]) && lines.get(i + 1).is_some_and(|s| SEP.is_match(s));
    let mut out = vec![];
    let mut stack: Vec<(usize, String)> = vec![];
    let mut heading = String::new();
    let mut i = 0;
    while i < lines.len() {
        let start = i;
        let line = lines[i];
        i += 1;
        if skip(line) {
            continue;
        }
        if let Some(mark) = fence(line) {
            while i < lines.len() {
                i += 1;
                if lines[i - 1].trim_start().starts_with(mark) {
                    break;
                }
            }
        } else if let Some(c) = HEADING.captures(line) {
            stack.retain(|(n, _)| *n < c[1].len());
            stack.push((c[1].len(), c[2].trim().to_owned()));
            heading = stack
                .iter()
                .map(|(_, s)| s.as_str())
                .collect::<Vec<_>>()
                .join(" > ");
            if lines[i..]
                .iter()
                .find(|s| !skip(s))
                .is_some_and(|s| !HEADING.is_match(s))
            {
                continue;
            }
        } else if table(start) {
            i += 1;
            let header = line.trim();
            while i < lines.len() && row(lines[i]) && fence(lines[i]).is_none() {
                let text = lines[i].trim();
                if units(header) + units(text) < LIMIT {
                    push(
                        &mut out,
                        &heading,
                        i + 1,
                        i + 1,
                        &format!("{header}\n{text}"),
                    )
                } else {
                    split(&mut out, &heading, i + 1, &[text])
                }
                i += 1;
            }
            if i == start + 2 {
                split(&mut out, &heading, start + 1, &[header])
            }
            continue;
        } else if ITEM.is_match(line) {
            let base = indent(line);
            while i < lines.len() {
                let mut j = i;
                while j < lines.len() && lines[j].trim().is_empty() {
                    j += 1
                }
                if j == lines.len()
                    || indent(lines[j]) <= base
                    || HEADING.is_match(lines[j])
                    || RULE.is_match(lines[j])
                {
                    break;
                }
                i = j + 1;
            }
        } else {
            while i < lines.len() {
                let s = lines[i];
                if skip(s)
                    || HEADING.is_match(s)
                    || fence(s).is_some()
                    || ITEM.is_match(s)
                    || table(i)
                {
                    break;
                }
                i += 1;
            }
        }
        split(&mut out, &heading, start + 1, &lines[start..i]);
    }
    out
}
pub fn embed_lines(content: &str) -> Vec<String> {
    static PREFIX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:#{1,6}\s+)?(?:>\s*)*").expect("prefix"));
    let mut seen = HashSet::new();
    content
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && fence(s).is_none() && !RULE.is_match(s) && !SEP.is_match(s))
        .map(|s| {
            ITEM.replace(&PREFIX.replace(s, ""), "")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .map(|s| clip(&s, 1000).to_owned())
        .filter(|s| s.chars().any(char::is_alphanumeric) && seen.insert(hash(s)))
        .collect()
}
