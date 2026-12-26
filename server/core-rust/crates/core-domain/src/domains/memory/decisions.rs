use std::collections::BTreeSet;

fn matches(line: &str, statement: &str) -> bool {
    let Some(rest) = line.strip_prefix("- ") else {
        return false;
    };
    let Some((date, body)) = rest.split_once(" · ") else {
        return false;
    };
    if date.len() != 10
        || !date.bytes().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
    {
        return false;
    }
    let Some(suffix) = body.strip_prefix(statement) else {
        return false;
    };
    if suffix.is_empty() {
        return true;
    }
    if !suffix.starts_with('（') || !suffix.ends_with('）') {
        return false;
    }
    let mut depth = 0;
    for (i, c) in suffix.char_indices() {
        if c == '（' {
            depth += 1;
        }
        if c == '）' {
            depth -= 1;
            if depth <= 0 && i + c.len_utf8() != suffix.len() {
                return false;
            }
        }
    }
    depth == 0
}
/// Remove whole decision lines while retaining statements still backed by
/// another live note. Used for both journal replay and offline migration.
pub fn scrub_decisions(
    content: &str,
    removed: &BTreeSet<String>,
    keep: &BTreeSet<String>,
) -> String {
    content
        .split('\n')
        .filter(|line| {
            !removed.iter().any(|s| matches(line, s)) || keep.iter().any(|s| matches(line, s))
        })
        .collect::<Vec<_>>()
        .join("\n")
}
