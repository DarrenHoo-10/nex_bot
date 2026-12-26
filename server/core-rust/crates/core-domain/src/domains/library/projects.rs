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
    let plain = |s: &str| {
        normalize(s)
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
    };
    let (mut short, mut long) = (plain(a), plain(b));
    if short.len() > long.len() {
        std::mem::swap(&mut short, &mut long)
    }
    short.encode_utf16().count() >= 3
        && long
            .strip_prefix(&short)
            .is_some_and(|suffix| SUFFIX.is_match(suffix))
}
