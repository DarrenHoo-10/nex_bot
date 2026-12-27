use super::*;
use markdown::{ParseOptions, mdast::Node, to_mdast};
use regex::Regex;
use std::{ops::Range, sync::LazyLock};

pub(super) const LIMIT: usize = 2000;
// Use the original ECMAScript expression so backreferences and lookbehind
// protect exactly the same paths, code and Markdown delimiters as the client.
static INLINE: LazyLock<regress::Regex> = LazyLock::new(|| {
    regress::Regex::new(r###"(?<!`)(`+)(?!`)[\s\S]*?(?<!`)\1(?!`)|\]\((?:[^()\r\n]|\([^()\r\n]*\))*\)|\]\[[^\]\r\n]*\]|<\/?[A-Za-z][^>\r\n]*>|https?:\/\/[^\s<>()]+|(?:[A-Za-z]:[\\/]|~[\\/]|\.{1,2}[\\/]|(?<![\w:/])\/)[\w@.~-][^\s`"'<>),;]*|[\w@.-]+(?:[\\/][\w@.-]+)+|(?<![\w/\\])(?:\.?[\w-]+(?:\.[\w-]+)*)\.(?:tsx?|jsx?|mjs|cjs|json|md|mdx|css|scss|less|html?|xml|svg|png|jpe?g|webp|gif|py|rs|go|java|kts?|swift|c|cpp|h|hpp|sh|zsh|bash|ps1|bat|cmd|ya?ml|toml|ini|env|lock|sql|sqlite3?|db|txt|log|csv|pdf|exe|apk|ipa|dmg|zip|tar|gz|plist|pbxproj|xcodeproj|xcworkspace)\b|(?<![\w.-])\.(?:env|gitignore|dockerignore|npmrc|eslintrc|prettierrc)(?:\.[\w-]+)*\b|\b(?:Dockerfile|Makefile|Procfile)\b|(?<![\w-])--[A-Za-z][\w-]*|\b(?:[0-9a-f]{7,40}|[A-Z][A-Z_0-9]{2,})\b|\*{1,3}|_{1,3}|~~|!\[|\[|\]|\r?\n[ \t]*(?:>[ \t]*)*"###).unwrap()
});
static LITERAL: LazyLock<regress::Regex> = LazyLock::new(|| {
    regress::Regex::new(r###"^(?:\s*\||\s*(?:diff --git |index [0-9a-f]+\.\.|[+-]{3} |@@ |[+-](?=\S)|[$%]\s+|(?:INFO|WARN|ERROR|DEBUG|TRACE)(?:\s|:)|\d{4}-\d{2}-\d{2}[ T]\d\d:))"###).unwrap()
});
static COMMAND: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:git|npm|pnpm|yarn|npx|bun|node|python|pip|cargo|docker|kubectl|curl|sudo)\s")
        .unwrap()
});
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-zA-Z]{3}").unwrap());
static TABLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\s*\|?\s*:?-{3,}:?\s*\|").unwrap());
static HAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{Han}").unwrap());
static MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[\[NEX_([0-9]+)\]\]").unwrap());

pub(super) struct Part {
    pub text: String,
    pub prose: Option<String>,
}
fn replace(s: &str, mut f: impl FnMut(&str) -> String) -> String {
    let mut output = String::new();
    let mut last = 0;
    for m in INLINE.find_iter(s) {
        output.push_str(&s[last..m.range.start]);
        output.push_str(&f(&s[m.range.clone()]));
        last = m.range.end;
    }
    output.push_str(&s[last..]);
    output
}
fn literal(parts: &mut Vec<Part>, s: &str) {
    if !s.is_empty() {
        parts.push(Part {
            text: s.to_owned(),
            prose: None,
        });
    }
}
fn candidate(parts: &mut Vec<Part>, s: &str) {
    let prose = replace(s, |_| " ".into())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if !s.is_empty() {
        parts.push(Part {
            text: s.to_owned(),
            prose: Some(prose),
        })
    }
}

fn split(parts: &mut Vec<Part>, mut s: &str) {
    if TABLE.is_match(s)
        || s.lines()
            .any(|line| LITERAL.find(line).is_some() || COMMAND.is_match(line.trim_start()))
    {
        literal(parts, s);
        return;
    }
    while s.encode_utf16().take(LIMIT + 1).count() > LIMIT {
        let mut count = 0;
        let mut in_space = false;
        let mut cut = None;
        let spans = INLINE.find_iter(s).map(|m| m.range).collect::<Vec<_>>();
        for (i, c) in s.char_indices() {
            if count > LIMIT {
                break;
            }
            if c.is_whitespace()
                && !in_space
                && count >= LIMIT / 2
                && !spans.iter().any(|r| r.contains(&i))
            {
                cut = Some(i)
            }
            in_space = c.is_whitespace();
            count += c.len_utf16();
        }
        let Some(i) = cut else {
            literal(parts, s);
            return;
        };
        candidate(parts, &s[..i]);
        let tail = s[i..].trim_start();
        literal(parts, &s[i..s.len() - tail.len()]);
        s = tail;
    }
    candidate(parts, s)
}
fn collect(node: &Node, source: &str, at: &mut usize, out: &mut Vec<Part>) {
    let Some(nodes) = node.children() else { return };
    if matches!(node, Node::Heading(_) | Node::Paragraph(_)) {
        if let (Some(first), Some(last)) = (
            nodes.first().and_then(Node::position),
            nodes.last().and_then(Node::position),
        ) {
            let (start, end) = (first.start.offset, last.end.offset);
            if *at <= start
                && let (Some(prefix), Some(body)) = (source.get(*at..start), source.get(start..end))
            {
                literal(out, prefix);
                split(out, body);
                *at = end;
            }
        }
    } else {
        for child in nodes {
            collect(child, source, at, out)
        }
    }
}
pub(super) fn parse(source: &str) -> Result<Vec<Part>> {
    let node = to_mdast(source, &ParseOptions::default()).map_err(|_| CoreError::Invalid)?;
    let mut out = vec![];
    let mut at = 0;
    collect(&node, source, &mut at, &mut out);
    literal(&mut out, &source[at..]);
    Ok(out)
}
pub(super) fn candidates(parts: &[Part]) -> Vec<usize> {
    parts
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            p.prose
                .as_ref()
                .is_some_and(|s| WORD.is_match(s))
                .then_some(i)
        })
        .collect()
}
pub(super) fn han(parts: &[Part]) -> usize {
    parts
        .iter()
        .filter_map(|p| p.prose.as_deref())
        .map(|s| HAN.find_iter(s).count())
        .sum()
}
pub(super) fn fallback(parts: &[Part], candidates: &[usize]) -> Vec<usize> {
    static PHRASE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[a-zA-Z]+(?:['’-][a-zA-Z]+)*(?:[ \t]+[a-zA-Z]+(?:['’-][a-zA-Z]+)*){2,}")
            .unwrap()
    });
    static SENTENCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(?:a|an|the|this|that|i|we|you|it|is|are|was|were|will|can|please)\b")
            .unwrap()
    });
    static CLAUSE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[a-zA-Z]{2,}(?:[ \t]+[a-zA-Z]{2,}){2,}").unwrap());
    if han(parts) > 0
        && !candidates.iter().any(|i| {
            PHRASE
                .find_iter(parts[*i].prose.as_deref().unwrap_or(""))
                .any(|m| {
                    let words = m.as_str().split_whitespace();
                    !COMMAND.is_match(m.as_str())
                        && (words.clone().count() > 3 || SENTENCE.is_match(m.as_str()))
                        && words
                            .filter(|s| s.as_bytes()[0].is_ascii_lowercase())
                            .count()
                            >= 2
                })
        })
    {
        return vec![];
    }
    candidates
        .iter()
        .enumerate()
        .filter_map(|(n, &i)| {
            let raw = replace(&parts[i].text, |_| String::new());
            (WORD.is_match(&raw) && (!HAN.is_match(&raw) || CLAUSE.is_match(&raw))).then_some(n)
        })
        .collect()
}

pub(super) struct Mask {
    pub text: String,
    groups: Vec<Range<usize>>,
    markers: Vec<String>,
}
impl Mask {
    pub fn new(parts: impl Iterator<Item = String>) -> Self {
        let mut markers = vec![];
        let mut groups = vec![];
        let mut masked = vec![];
        for s in parts {
            let start = markers.len();
            masked.push(replace(&s, |v| {
                let i = markers.len();
                markers.push(v.to_string());
                format!("[[NEX_{i}]]")
            }));
            groups.push(start..markers.len());
        }
        Self {
            text: masked.join(&format!("[[NEX_{}]]", markers.len())),
            groups,
            markers,
        }
    }
    pub fn restore(&self, answer: &str) -> Result<Vec<String>> {
        let delimiter = format!("[[NEX_{}]]", self.markers.len());
        let pieces = answer.split(&delimiter).collect::<Vec<_>>();
        if pieces.len() != self.groups.len() {
            return Err(CoreError::Invalid);
        }
        let mut seen = vec![false; self.markers.len()];
        let mut result = vec![];
        for (piece, group) in pieces.into_iter().zip(&self.groups) {
            let piece = piece.trim();
            let prose = MARKER.replace_all(piece, "");
            if !HAN.is_match(&prose) || prose.contains(['\r', '\n', '\x60', '[', ']', '<', '>']) {
                return Err(CoreError::Invalid);
            }
            for m in MARKER.captures_iter(piece) {
                let id = m[1].parse::<usize>().map_err(|_| CoreError::Invalid)?;
                if id.to_string() != m[1] || !group.contains(&id) || seen[id] {
                    return Err(CoreError::Invalid);
                }
                seen[id] = true;
            }
            result.push(
                MARKER
                    .replace_all(piece, |m: &regex::Captures<'_>| {
                        self.markers[m[1].parse::<usize>().expect("checked marker")].clone()
                    })
                    .into_owned(),
            );
        }
        if seen.contains(&false) {
            return Err(CoreError::Invalid);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn node_parity_and_marker_integrity() {
        let cases: Value = serde_json::from_str(include_str!(
            "../../../../../../../fixtures/D25/cli-translation.json"
        ))
        .unwrap();
        for case in cases.as_array().unwrap() {
            let parts = parse(case["source"].as_str().unwrap()).unwrap();
            let expected = case["parts"].as_array().unwrap();
            assert_eq!(parts.len(), expected.len());
            for (part, sample) in parts.iter().zip(expected) {
                assert_eq!(part.text, sample["text"]);
                assert_eq!(part.prose.as_deref(), sample["prose"].as_str());
            }
            let masked = Mask::new(
                candidates(&parts)
                    .into_iter()
                    .map(|i| parts[i].text.clone()),
            );
            assert_eq!(masked.text, case["masked"]);
        }
        let mask = Mask::new(["Open file.rs".into(), "Then restart".into()].into_iter());
        assert_eq!(
            mask.restore("打开 [[NEX_0]][[NEX_1]]再重启").unwrap(),
            ["打开 file.rs", "再重启"]
        );
        for s in [
            "打开[[NEX_1]]再重启",
            "打开[[NEX_0]][[NEX_0]][[NEX_1]]再重启",
            "打开[[NEX_1]]再重启[[NEX_0]]",
            "打开[[NEX_00]][[NEX_1]]再重启",
        ] {
            assert!(mask.restore(s).is_err())
        }
    }
}
