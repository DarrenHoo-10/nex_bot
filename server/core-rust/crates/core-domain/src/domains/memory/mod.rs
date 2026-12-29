//! Shared retrieval primitives. The pool must be authorized in SQL before
//! scoring. Indices always refer to the original, authorized slice.
use crate::Result;
mod agent;
mod archive;
pub use archive::{Archive, handover_archive};
mod decisions;
pub use agent::{agent_bm25, conclusion, matter_pieces, normalize_topic};
pub use decisions::scrub_decisions;
use indexmap::IndexSet;
use regex::Regex;
use std::{future::Future, pin::Pin, sync::LazyLock};

pub type Reply<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;
#[derive(Clone)]
pub struct Vector {
    pub model: String,
    pub values: Vec<f32>,
}
pub trait Retrieval: Send + Sync {
    fn lexical(&self, query: &str, fields: &[(&str, &str)], title_weight: u8) -> Vec<usize> {
        lexical(query, fields, title_weight)
            .into_iter()
            .map(|(i, _)| i)
            .collect()
    }
    fn similarity(&self, query: &Vector, stored: &[u8]) -> Option<f64> {
        similarity(&query.values, stored)
    }
    fn embed<'a>(&'a self, texts: &'a [String]) -> Reply<'a, Option<Vec<Vector>>>;
    /// Missing scores sort last. None means disabled or unavailable.
    fn rerank<'a>(&'a self, query: &'a str, texts: &'a [String]) -> Reply<'a, Option<Vec<f64>>>;
}

#[derive(Default, Debug)]
pub struct Terms {
    pub long: Vec<String>,
    pub short: Vec<String>,
    pub bigrams: Vec<String>,
}
static WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\p{L}\p{N}_]+(?:[./:@#\\-][\p{L}\p{N}_]+)*").expect("word pattern")
});
static PIECE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[㐀-鿿]+|[^㐀-鿿]+").expect("piece pattern"));
const SEP: [char; 7] = ['.', '/', ':', '@', '#', '\\', '-'];

pub fn query_terms(query: &str) -> Terms {
    let (mut long, mut short, mut single, mut bigrams) = (
        IndexSet::new(),
        IndexSet::new(),
        IndexSet::new(),
        IndexSet::new(),
    );
    let lower = query.to_lowercase();
    for word in WORD.find_iter(&lower) {
        for m in PIECE.find_iter(word.as_str()) {
            let piece = m.as_str();
            let chars: Vec<_> = piece.chars().collect();
            if ('㐀'..='鿿').contains(&chars[0]) {
                if chars.len() == 1 {
                    bigrams.insert(piece.to_owned());
                }
                for pair in chars.windows(2) {
                    bigrams.insert(pair.iter().collect());
                }
                if chars.len() >= 3 {
                    for tri in chars.windows(3) {
                        long.insert(tri.iter().collect());
                    }
                    continue;
                }
            } else {
                for part in piece.split(SEP).filter(|p| !p.is_empty()) {
                    bigrams.insert(part.to_owned());
                }
            }
            let parts = piece.contains(SEP);
            for term in std::iter::once(piece).chain(piece.split(SEP).filter(|_| parts)) {
                match term.encode_utf16().count() {
                    1 if !parts => {
                        single.insert(term.to_owned());
                    }
                    2 => {
                        short.insert(term.to_owned());
                    }
                    3.. => {
                        long.insert(term.to_owned());
                    }
                    _ => {}
                }
            }
        }
    }
    if long.is_empty() && short.is_empty() {
        short.extend(single.into_iter().take(4));
    }
    let tail = |set: IndexSet<String>| {
        let skip = set.len().saturating_sub(128);
        set.into_iter().skip(skip).collect()
    };
    Terms {
        long: tail(long),
        short: tail(short),
        bigrams: bigrams.into_iter().collect(),
    }
}

pub fn grams(text: &str) -> Vec<String> {
    let chars: Vec<_> = text.to_lowercase().chars().collect();
    let mut set = IndexSet::new();
    for n in [2, 3] {
        for w in chars.windows(n) {
            set.insert(w.iter().collect());
        }
    }
    set.into_iter().collect()
}

fn frequency(text: &str, term: &str) -> usize {
    let (mut count, mut rest) = (0, text);
    while let Some(i) = rest.find(term) {
        count += 1;
        rest = &rest[i + term.chars().next().map_or(1, char::len_utf8)..];
    }
    count
}

/// FTS5 trigram lengths and phrase frequency (including overlapping matches).
/// Use weight 4 for documents, 2 for chunk headings and 1 for a joined body.
/// The caller supplies rows in descending time order to break short-term ties.
pub fn lexical(query: &str, fields: &[(&str, &str)], title_weight: u8) -> Vec<(usize, f64)> {
    lexical_fields(query, fields, title_weight, &[])
}

/// Workspace memory uses a third FTS field (tags) at twice body weight.
/// Short terms only search title and body, newest first.
pub fn lexical_fields(
    query: &str,
    fields: &[(&str, &str)],
    title_weight: u8,
    tags: &[String],
) -> Vec<(usize, f64)> {
    let terms = query_terms(query);
    let chunk = title_weight == 2;
    let mut df = vec![0.; terms.long.len()];
    let mut lengths = 0;
    let mut candidates = Vec::new();
    let mut any_long = false;
    let mut any_short = false;
    for (idx, (title, content)) in fields.iter().enumerate() {
        let (a, b) = (title.to_lowercase(), content.to_lowercase());
        let length = a.chars().count().saturating_sub(2) + b.chars().count().saturating_sub(2);
        let tag = tags.get(idx).map(|s| s.to_lowercase()).unwrap_or_default();
        let length = length + tag.chars().count().saturating_sub(2);
        lengths += length;
        let mut hits = Vec::new();
        for (j, t) in terms.long.iter().enumerate() {
            let tf = frequency(&a, t) * usize::from(title_weight)
                + frequency(&b, t)
                + 2 * frequency(&tag, t);
            if tf > 0 {
                df[j] += 1.;
                hits.push((j, tf as f64));
            }
        }
        let matches = |t: &String| a.contains(t) || b.contains(t);
        let short = terms.short.iter().filter(|t| matches(t)).count();
        any_long |= !hits.is_empty();
        any_short |= short > 0;
        let overlap = if chunk {
            terms.bigrams.iter().filter(|t| matches(t)).count()
        } else {
            0
        };
        let fallback = chunk && terms.bigrams.iter().take(12).any(matches);
        if !hits.is_empty() || short > 0 || fallback {
            candidates.push((idx, length, hits, short, overlap, fallback));
        }
    }
    let n = fields.len() as f64;
    let avg = lengths.max(1) as f64 / n;
    let mut ranked = Vec::new();
    for (idx, len, hits, short, overlap, fallback) in candidates {
        let mut score = if any_long || (!chunk && !terms.long.is_empty()) {
            if hits.is_empty() {
                continue;
            }
            let norm = 1.2 * (0.25 + 0.75 * len as f64 / avg);
            hits.iter()
                .map(|(j, tf)| {
                    let idf = ((n - df[*j] + 0.5) / (df[*j] + 0.5)).ln();
                    (if idf <= 0. { 1e-6 } else { idf }) * tf * 2.2 / (tf + norm)
                })
                .sum()
        } else if chunk {
            if (any_short && short == 0) || (!any_short && !fallback) {
                continue;
            }
            0.
        } else {
            if tags.is_empty() { short as f64 } else { 1. }
        };
        if chunk {
            let coverage = overlap as f64 / terms.bigrams.len().max(1) as f64;
            if score == 0.
                && (overlap == 0 || terms.bigrams.len() >= 4 && (overlap < 2 || coverage < 0.25))
            {
                continue;
            }
            score += 10. * coverage + 0.5 * overlap as f64;
        }
        ranked.push((idx, score));
    }
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    ranked
}

pub fn unit(mut values: Vec<f32>) -> Option<Vec<f32>> {
    let norm = values
        .iter()
        .map(|v| f64::from(*v).powi(2))
        .sum::<f64>()
        .sqrt();
    if !norm.is_finite() || norm == 0. {
        return None;
    }
    for v in &mut values {
        *v = (f64::from(*v) / norm) as f32;
    }
    Some(values)
}
/// A dense page uses the same query for each row. Keep the original
/// f64 accumulation order, but calculate its squared norm only once.
pub struct CosineQuery<'a> {
    values: &'a [f32],
    norm: f64,
}
impl<'a> CosineQuery<'a> {
    pub fn new(values: &'a [f32]) -> Self {
        let norm = values.iter().map(|&v| f64::from(v) * f64::from(v)).sum();
        Self { values, norm }
    }
    pub fn score(&self, stored: &[u8]) -> Option<f64> {
        let (bytes, tail) = stored.as_chunks::<4>();
        if !tail.is_empty() || bytes.len() != self.values.len() {
            return None;
        }
        let (mut dot, mut v) = (0., 0.);
        let mut i = 0;
        while i < bytes.len() {
            let b = f64::from(f32::from_le_bytes(bytes[i]));
            dot += f64::from(self.values[i]) * b;
            v += b * b;
            i += 1;
        }
        let score = dot / (self.norm * v).sqrt();
        score.is_finite().then_some(score)
    }
}
pub fn similarity(query: &[f32], stored: &[u8]) -> Option<f64> {
    CosineQuery::new(query).score(stored)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_lexical() {
        let data: serde_json::Value =
            serde_json::from_str(include_str!("../../../../../fixtures/D27/lexical.json")).unwrap();
        let docs: Vec<_> = data["docs"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .map(|v| (v[0].as_str().unwrap(), v[1].as_str().unwrap()))
            .collect();
        for row in data["queries"].as_array().unwrap() {
            let q = row["query"].as_str().unwrap();
            let terms = query_terms(q);
            assert_eq!(serde_json::json!(terms.long), row["long"]);
            assert_eq!(serde_json::json!(terms.short), row["short"]);
            let ids: Vec<_> = lexical(q, &docs, 4)
                .iter()
                .map(|(i, _)| (docs.len() - i - 1).to_string())
                .collect();
            assert_eq!(serde_json::json!(ids), row["ids"], "{q}");
        }
    }
    #[test]
    fn chunk_fallback_and_invalid_vectors() {
        assert_eq!(
            lexical("项目周报整理", &[("项目", "周报"), ("", "周报")], 2).len(),
            1
        );
        assert_eq!(similarity(&[1.], &2f32.to_le_bytes()), Some(1.));
        for bytes in [
            vec![],
            vec![0; 4],
            f32::NAN.to_le_bytes().to_vec(),
            vec![1; 3],
        ] {
            assert_eq!(similarity(&[1.], &bytes), None);
        }
    }
}
mod types;
pub use types::*;
