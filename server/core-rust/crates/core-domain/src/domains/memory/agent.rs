use super::*;
use serde_json::Value;
use std::collections::HashMap;

pub fn normalize_topic(value: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    value
        .nfkc()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
fn terms(value: &str) -> Vec<String> {
    static WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[㐀-鿿]+|[[\p{L}\p{N}_]&&[^㐀-鿿]]+").expect("terms"));
    let mut out = Vec::new();
    for word in WORD.find_iter(&value.to_lowercase()) {
        let s = word.as_str();
        if s.starts_with(|c| ('㐀'..='鿿').contains(&c)) && s.chars().count() > 1 {
            let mut chars = s.chars();
            let mut prev = chars.next().unwrap();
            for ch in chars {
                out.push(format!("{prev}{ch}"));
                prev = ch;
            }
        } else {
            out.push(s.to_owned());
        }
    }
    out
}
fn aliases(row: &Row) -> Vec<&str> {
    row.extra["aliases"]
        .as_array()
        .or_else(|| row.extra["tags"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}
pub fn conclusion(row: &Row) -> &str {
    let value = string(&row.extra, "conclusion");
    if value.is_empty() {
        row.content.lines().next().unwrap_or_default()
    } else {
        value
    }
}
pub fn matter_pieces(row: &Row) -> Vec<String> {
    let mut parts = vec![row.title.clone()];
    parts.extend(aliases(row).iter().map(|s| s.to_string()));
    let summary = if row.extra["source"] == "matter" {
        string(&row.extra, "conclusion")
    } else {
        conclusion(row)
    };
    if !summary.is_empty() {
        parts.push(summary.to_owned());
    }
    parts.insert(0, parts.join("\n"));
    parts
}
/// memory-find.ts uses a distinct bigram BM25 corpus for the agent CLI.
pub fn agent_bm25(query: &str, rows: &[Row]) -> Vec<f64> {
    let terms_query: IndexSet<String> = terms(query).into_iter().take(128).collect();
    let fields: Vec<_> = rows
        .iter()
        .map(|r| {
            let mut counts = HashMap::new();
            let mut n = 0.;
            for (field, w) in [
                (&*r.title, 3.),
                (&*aliases(r).join(" "), 2.),
                (conclusion(r), 2.),
                (&*r.content, 1.),
            ] {
                for word in terms(field) {
                    n += 1.;
                    if terms_query.contains(&word) {
                        *counts.entry(word).or_insert(0.) += w;
                    }
                }
            }
            (counts, n)
        })
        .collect();
    let avg = fields.iter().map(|v| v.1).sum::<f64>().max(1.) / rows.len().max(1) as f64;
    let mut scores = vec![0.; rows.len()];
    for word in terms_query {
        let n = fields.iter().filter(|(c, _)| c.contains_key(&word)).count();
        let idf = (1. + (rows.len() as f64 - n as f64 + 0.5) / (n as f64 + 0.5)).ln();
        for (i, (counts, len)) in fields.iter().enumerate() {
            if let Some(tf) = counts.get(&word) {
                scores[i] += idf * tf * 2.2 / (tf + 1.2 * (0.25 + 0.75 * len / avg));
            }
        }
    }
    scores
}
#[test]
fn identifiers_and_bigrams() {
    assert_eq!(
        terms("周报归档 API_1 2"),
        ["周报", "报归", "归档", "api_1", "2"]
    );
}
