use super::{content::normalize, wiki::clip};
use crate::legacy_digest::hash;
use regex::Regex;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

/// Keep a folder's name distinct from the CLI's reserved selectors.
pub fn folder_key(name: &str) -> Option<String> {
    static VALID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\p{L}\p{N}][\p{L}\p{N}._-]{0,63}$").unwrap());
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}._-]+").unwrap());
    let raw = name.trim();
    if raw.is_empty() || raw == "未知项目" {
        return None;
    }
    let lower = raw.to_lowercase();
    let digest = hash(raw);
    if matches!(lower.as_str(), "workspace" | "global" | "all" | "auto") {
        return Some(format!("proj-{lower}-{}", &digest[..8]));
    }
    let normalized = raw.nfkc().collect::<String>();
    if raw == normalized && VALID.is_match(raw) {
        return Some(raw.to_owned());
    }
    let safe = OTHER.replace_all(&normalized, "-");
    let base = clip(safe.trim_matches(|c: char| !c.is_alphanumeric()), 48);
    Some(format!(
        "{}-{}",
        if base.is_empty() { "proj" } else { base },
        &digest[..8]
    ))
}
fn loose(parts: &[&str]) -> bool {
    static TEMP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:/private)?/(?:tmp|var/(?:folders|tmp))(?:/|$)|/appdata/local/temp(?:/|$)|/documents/codex/\d{4}-\d{2}-\d{2}(?:/|$)").unwrap()
    });
    let mut p = parts;
    if p.first().is_some_and(|s| s.len() == 2 && s.ends_with(':')) {
        p = &p[1..]
    }
    if p.is_empty() || TEMP.is_match(&format!("/{}", p.join("/").to_lowercase())) {
        return true;
    }
    let n = match p[0].to_lowercase().as_str() {
        "home" | "users" => 2,
        "root" => 1,
        "var" if p.get(1).is_some_and(|s| s.eq_ignore_ascii_case("root")) => 2,
        _ => return false,
    };
    p.len() <= n
        || p[n].starts_with('.')
        || p.len() == n + 1
            && matches!(
                p[n].to_lowercase().as_str(),
                "desktop" | "documents" | "downloads"
            )
}
/// Return the folder cursor key and a separately resolved repository. Loose
/// folders still have a cursor. Their content needs model-based placement.
pub fn folder(raw: &str) -> (Option<String>, bool) {
    let path = raw.replace('\\', "/");
    let parts = path
        .trim_start_matches("//?/")
        .split('/')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    for (i, part) in parts.iter().enumerate() {
        if part.eq_ignore_ascii_case(".claude")
            && i > 0
            && parts
                .get(i + 1)
                .is_some_and(|t| t.eq_ignore_ascii_case("worktrees"))
            && !loose(&parts[..i])
        {
            return (folder_key(parts[i - 1]), false);
        }
        if part.eq_ignore_ascii_case(".nexbot-worktrees")
            && let Some(name) = parts.get(i + 1)
        {
            return (folder_key(name), false);
        }
        if part.eq_ignore_ascii_case(".codex")
            && parts
                .get(i + 1)
                .is_some_and(|t| t.eq_ignore_ascii_case("worktrees"))
            && let Some(name) = parts.get(i + 3)
        {
            return (folder_key(name), false);
        }
    }
    (parts.last().and_then(|n| folder_key(n)), loose(&parts))
}
pub fn copies(a: &str, b: &str) -> bool {
    static SUFFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?:git|copy|bak|backup|old|new|clone|worktree|repo|main|master|dev|v?[0-9]+)*$",
        )
        .unwrap()
    });
    let (mut short, mut long) = (plain_name(a), plain_name(b));
    if units(&short) > units(&long) {
        std::mem::swap(&mut short, &mut long)
    }
    short.encode_utf16().count() >= 3
        && long
            .strip_prefix(&short)
            .is_some_and(|suffix| SUFFIX.is_match(suffix))
}

use super::{
    Policy,
    shelf::{Inventory, number},
    wiki::{Book, string, units},
};
use serde_json::Value;

pub fn plain_name(s: &str) -> String {
    normalize(s)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}
pub fn existing<'a>(inv: &'a Inventory, key: &str) -> Option<&'a Book> {
    inv.books
        .iter()
        .find(|b| b.scope == "workspace" && b.project_key.as_deref() == Some(key))
}
pub fn name(b: &Book) -> &str {
    b.title.trim_start_matches("事项 · ")
}
pub fn visible(inv: &Inventory, b: &Book) -> bool {
    b.scope == "workspace" && !inv.source.hidden_books.contains(&b.id) && b.project_key.is_some()
}
pub fn former(b: &Book, since: i64) -> bool {
    b.created_at < since
        && b.project_key
            .as_deref()
            .is_some_and(|k| k != "日常" && k == name(b))
}
pub fn loose_targets(targets: &[String]) -> bool {
    !targets.is_empty() && targets.iter().all(String::is_empty)
}
pub fn repository<'a>(folder: &str, targets: &'a [String]) -> Option<&'a str> {
    if folder == "日常" || targets.iter().any(|s| s == folder) {
        return None;
    }
    let mut votes = indexmap::IndexMap::new();
    for t in targets.iter().filter(|s| !s.is_empty()) {
        *votes.entry(t.as_str()).or_insert(0usize) += 1
    }
    votes.into_iter().rev().max_by_key(|v| v.1).map(|v| v.0)
}
pub fn notes(inv: &Inventory, key: &str, before: Option<i64>) -> Vec<String> {
    let mut notes = inv
        .source
        .notes
        .iter()
        .filter(|n| {
            n["project_key"] == key
                && n["scope"] == "project"
                && n["status"].as_str().is_none_or(|s| s == "active")
                && before.is_none_or(|at| n["created_at"].as_i64().is_some_and(|t| t < at))
        })
        .collect::<Vec<_>>();
    notes.sort_by_key(|n| (number(&n["created_at"]), string(&n["id"])));
    notes
        .into_iter()
        .filter_map(|n| n["id"].as_str().map(String::from))
        .collect()
}
pub fn named(inv: &Inventory, raw: &str, policy: &dyn Policy) -> Option<(String, String, bool)> {
    let v = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let plain = plain_name(&v);
    if units(&v) > 24 || plain.is_empty() || policy.looks_secret(&v) || policy.permission_memory(&v)
    {
        return None;
    }
    if plain == "日常" {
        return Some((plain, "日常".into(), true));
    }
    for exact in [true, false] {
        for b in inv.books.iter().filter(|b| visible(inv, b)) {
            let k = b.project_key.as_deref()?;
            if if exact {
                k == v || name(b) == v
            } else {
                plain_name(k) == plain || plain_name(name(b)) == plain
            } {
                return Some((k.to_owned(), name(b).into(), true));
            }
        }
    }
    if matches!(
        v.to_lowercase().as_str(),
        "workspace" | "global" | "all" | "auto"
    ) {
        return None;
    }
    let key = folder_key(&v)?;
    for (target, aliases) in &inv.merged {
        if aliases.iter().any(|a| a["key"] == key) {
            return Some((target.clone(), v, true));
        }
    }
    Some((key, v, false))
}
/// Only a former, unrenamed book may be absorbed. Stable sorting keeps the
/// model's first key on equal counts. Do not infer equivalence from a title.
pub fn copies_to_merge<'a>(
    inv: &'a Inventory,
    keys: &[Value],
    since: i64,
    counts: &std::collections::HashMap<String, usize>,
) -> Option<(&'a str, Vec<&'a str>)> {
    let mut seen = std::collections::HashSet::new();
    let mut group = keys
        .iter()
        .filter_map(|v| {
            let key = v.as_str()?;
            let b = existing(inv, key)?;
            if key == "日常"
                || !visible(inv, b)
                || !seen.insert(key)
                || inv
                    .source
                    .folder_targets
                    .get(key)
                    .is_some_and(|t| loose_targets(t))
            {
                return None;
            }
            Some((b, b.project_key.as_deref()?))
        })
        .collect::<Vec<_>>();
    group.sort_by_key(|(_, k)| std::cmp::Reverse(counts.get(*k).copied().unwrap_or_default()));
    let first = group.first()?.1;
    Some((
        first,
        group
            .into_iter()
            .skip(1)
            .filter_map(|(b, k)| (former(b, since) && copies(first, k)).then_some(k))
            .collect(),
    ))
}
