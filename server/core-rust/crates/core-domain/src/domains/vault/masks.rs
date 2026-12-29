use super::{Value, Values};
use aho_corasick::{AhoCorasick, AhoCorasickKind, MatchKind};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::{Arc, OnceLock},
};
use zeroize::{Zeroize, Zeroizing};

const HIDDEN: &str = "[已隐藏]";

/// Trusted protocol tokens only. Values are exempt only under the specified key.
#[derive(Default)]
pub struct MaskKeep<'a> {
    pub keys: BTreeSet<&'a str>,
    pub values: BTreeMap<&'a str, BTreeSet<&'a str>>,
}

/// Keep the literals in zeroizing buffers. Disable the literal prefilter so
/// the index retains only automaton transitions, lengths and offsets.
#[derive(Default)]
pub struct Masks {
    patterns: Vec<Zeroizing<String>>,
    matcher: OnceLock<Option<AhoCorasick>>,
    borders: OnceLock<Vec<Vec<usize>>>,
    replacement: Option<&'static str>,
}
impl Clone for Masks {
    fn clone(&self) -> Self {
        Self {
            patterns: self.patterns.clone(),
            matcher: OnceLock::new(),
            borders: OnceLock::new(),
            replacement: self.replacement,
        }
    }
}
impl Masks {
    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    /// Monotonically merges any unseen patterns from `other` into `self`.
    /// Returns `true` when at least one new pattern was added (invalidating
    /// cached automatons); otherwise leaves existing automatons intact.
    pub fn merge(&mut self, other: &Masks) -> bool {
        if other.patterns.is_empty() {
            return false;
        }
        let mut existing: HashSet<&str> = self.patterns.iter().map(|p| p.as_str()).collect();
        let mut to_add = Vec::new();
        for pattern in &other.patterns {
            if existing.insert(pattern.as_str()) {
                to_add.push(pattern.clone());
            }
        }
        if to_add.is_empty() {
            return false;
        }
        self.matcher.take();
        self.borders.take();
        self.patterns.extend(to_add);
        true
    }

    /// Creates an owned streaming masker backed by a shared `Arc<Masks>`,
    /// supporting mid-stream monotonic mask updates without borrowing `self`.
    pub fn into_stream(self: Arc<Self>) -> OwnedStreamMasker {
        OwnedStreamMasker::new(self)
    }
    /// Protocol secrets also include short values. Match the original wire
    /// strings literally and preserve the caller's existing replacement text.
    pub(in crate::domains) fn literals<'a>(
        values: impl IntoIterator<Item = &'a str>,
        replacement: &'static str,
    ) -> Self {
        Self {
            patterns: values
                .into_iter()
                .filter(|s| !s.is_empty())
                .map(|s| Zeroizing::new(s.to_owned()))
                .collect(),
            replacement: Some(replacement),
            ..Self::default()
        }
    }
    /// Map only string leaves in a typed wire value. Protocol keys, booleans
    /// and numeric fields are never candidates. Avoid recursion on remote schemas.
    pub fn redact_strings(value: &mut Value, mut redact: impl FnMut(&str) -> String) {
        let mut todo = vec![value];
        while let Some(v) = todo.pop() {
            match v {
                Value::String(s) => *s = redact(s),
                Value::Object(o) => todo.extend(o.values_mut()),
                Value::Array(a) => todo.extend(a.iter_mut()),
                _ => {}
            }
        }
    }
    pub fn include(&mut self, values: &Values) {
        for value in values.0.values() {
            if value.encode_utf16().count() >= 4 {
                self.include_injected(value);
            }
        }
    }

    /// The device actually received this field, including short values.
    /// Never retain a reference to the caller's plaintext buffer.
    pub fn include_injected(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        use base64::{
            Engine,
            engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
        };
        use std::fmt::Write;
        self.matcher.take();
        self.borders.take();
        self.patterns.push(Zeroizing::new(s.to_owned()));
        let mut uri = Zeroizing::new(String::with_capacity(s.len() * 3));
        for b in s.bytes() {
            if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
                uri.push(char::from(b))
            } else {
                let _ = write!(&mut *uri, "%{b:02X}");
            }
        }
        if *uri != s {
            self.patterns.push(uri)
        }
        self.patterns.push(Zeroizing::new(STANDARD.encode(s)));
        self.patterns
            .push(Zeroizing::new(URL_SAFE_NO_PAD.encode(s)));
        if let Ok(escaped) = serde_json::to_string(s) {
            let escaped = Zeroizing::new(escaped);
            if &escaped[1..escaped.len() - 1] != s {
                self.patterns
                    .push(Zeroizing::new(escaped[1..escaped.len() - 1].to_owned()))
            }
        }
    }

    fn matcher(&self) -> Option<&AhoCorasick> {
        self.matcher
            .get_or_init(|| {
                // Building a DFA for even one long repeated field can walk
                // the same failure chains for every state and byte class.
                // Receipts must finish masking inside the write deadline.
                AhoCorasick::builder()
                    .kind(Some(AhoCorasickKind::ContiguousNFA))
                    .match_kind(MatchKind::LeftmostLongest)
                    .prefilter(false)
                    .build(self.patterns.iter().map(|s| s.as_bytes()))
                    .ok()
            })
            .as_ref()
    }

    pub fn contains(&self, text: &str) -> bool {
        !self.patterns.is_empty() && self.matcher().is_none_or(|m| m.is_match(text))
    }

    // At a chunk boundary a short match can still extend, or start inside
    // an incomplete longer match. Mark every proper prefix ending at EOF.
    // KMP visits at most pattern.len()-1 tail bytes per pattern and stores
    // no plaintext. Whole values never need this streaming index.
    fn unfinished(&self, text: &[u8], limit: usize) -> Vec<bool> {
        let tables = self.borders.get_or_init(|| {
            self.patterns
                .iter()
                .map(|pattern| {
                    let p = pattern.as_bytes();
                    let mut table = vec![0; p.len()];
                    for i in 1..p.len() {
                        table[i] = advance(p, &table, table[i - 1], p[i]);
                    }
                    table
                })
                .collect()
        });
        let mut pending = vec![false; text.len().min(limit)];
        for (pattern, table) in self.patterns.iter().zip(tables) {
            let p = pattern.as_bytes();
            let mut len = 0;
            for &byte in &text[text.len().saturating_sub(p.len() - 1)..] {
                len = advance(p, table, len, byte);
            }
            while len > 0 {
                let pos = pending.len() - len;
                pending[pos] = true;
                len = table[len - 1];
            }
        }
        pending
    }

    fn scan(&self, text: &str, final_chunk: bool, count: &mut usize) -> (String, usize) {
        if self.patterns.is_empty() || text.is_empty() {
            return (text.to_owned(), text.len());
        }
        let Some(matcher) = self.matcher() else {
            // An unrepresentable dictionary must never yield plaintext.
            *count += 1;
            let hidden = self.replacement.unwrap_or(HIDDEN);
            return (hidden.to_owned(), text.len());
        };
        let pending = if final_chunk {
            Vec::new()
        } else {
            self.unfinished(text.as_bytes(), matcher.max_pattern_len() - 1)
        };
        let offset = text.len() - pending.len();
        let mut prefixes = pending
            .iter()
            .enumerate()
            .filter_map(|(i, &partial)| partial.then_some(i + offset))
            .peekable();
        let mut out = String::new();
        let mut start = 0;
        for hit in matcher.find_iter(text) {
            if prefixes.peek().is_some_and(|&pos| pos <= hit.start()) {
                break;
            }
            out.push_str(&text[start..hit.start()]);
            out.push_str(self.replacement.unwrap_or(HIDDEN));
            *count += 1;
            start = hit.end();
            // A match starting earlier wins over any prefix inside it.
            while prefixes.next_if(|&pos| pos < start).is_some() {}
        }
        let end = prefixes.next().unwrap_or(text.len());
        out.push_str(&text[start..end]);
        (out, end)
    }
    pub fn redact(&self, text: &str) -> String {
        self.redact_counted(text, &mut 0)
    }
    /// Count only replacements, even when the input contains literal mask labels.
    pub fn redact_counted(&self, text: &str, count: &mut usize) -> String {
        self.scan(text, true, count).0
    }
    pub fn stream(&self) -> StreamMasker<'_> {
        StreamMasker {
            masks: self,
            tail: Zeroizing::default(),
            count: 0,
        }
    }
    pub fn mask_deep(&self, value: &Value) -> (Value, usize) {
        self.mask_deep_with(value, &MaskKeep::default())
    }
    pub fn mask_deep_with(&self, value: &Value, keep: &MaskKeep<'_>) -> (Value, usize) {
        let mut count = 0;
        let masked = if self.patterns.is_empty() {
            value.clone()
        } else {
            self.walk(value, keep, 0, &mut count)
        };
        (masked, count)
    }
    fn walk(&self, v: &Value, keep: &MaskKeep<'_>, depth: usize, count: &mut usize) -> Value {
        match v {
            Value::String(s) => Value::String(self.scan(s, true, count).0),
            Value::Object(_) | Value::Array(_) if depth > 48 => {
                *count += 1;
                Value::String("[已隐藏：层级过深]".into())
            }
            Value::Array(a) => Value::Array(
                a.iter()
                    .map(|x| self.walk(x, keep, depth + 1, count))
                    .collect(),
            ),
            Value::Object(map) => {
                let mut out = serde_json::Map::new();
                for (key, child) in map {
                    let mut name = if keep.keys.contains(key.as_str()) {
                        key.clone()
                    } else {
                        self.scan(key, true, count).0
                    };
                    if out.contains_key(&name) {
                        let base = name;
                        let mut n = 2;
                        loop {
                            name = format!("{base}#{n}");
                            if !out.contains_key(&name) {
                                break;
                            }
                            n += 1;
                        }
                    }
                    let value = if child.as_str().is_some_and(|s| {
                        keep.values
                            .get(key.as_str())
                            .is_some_and(|allowed| allowed.contains(s))
                    }) {
                        child.clone()
                    } else {
                        self.walk(child, keep, depth + 1, count)
                    };
                    out.insert(name, value);
                }
                Value::Object(out)
            }
            _ => v.clone(),
        }
    }
}

fn advance(pattern: &[u8], table: &[usize], mut n: usize, byte: u8) -> usize {
    while n > 0 && pattern[n] != byte {
        n = table[n - 1];
    }
    n + usize::from(pattern[n] == byte)
}

/// Flush only on a clean EOF. On truncation discard the unfinished prefix.
pub struct StreamMasker<'a> {
    masks: &'a Masks,
    tail: Zeroizing<String>,
    pub count: usize,
}
impl StreamMasker<'_> {
    pub fn push(&mut self, chunk: &str) -> String {
        if chunk.is_empty() {
            return String::new();
        }
        let mut combined = Zeroizing::new(String::with_capacity(self.tail.len() + chunk.len()));
        combined.push_str(&self.tail);
        combined.push_str(chunk);
        let (out, used) = self.masks.scan(&combined, false, &mut self.count);
        self.tail.zeroize();
        self.tail.push_str(&combined[used..]);
        out
    }
    pub fn flush(&mut self) -> String {
        let out = self.masks.scan(&self.tail, true, &mut self.count).0;
        self.discard();
        out
    }
    pub fn discard(&mut self) {
        self.tail.zeroize()
    }
    /// Re-feed the un-emitted tail when rotating masks. Never send the tail to a client.
    pub fn take_buffer(&mut self) -> Zeroizing<String> {
        std::mem::take(&mut self.tail)
    }
}

/// Owned streaming masker backed by `Arc<Masks>` so a long-lived run can hold
/// it across async steps and monotonically grow its masks mid-stream.
/// Flush at clean boundaries or run termination; on unverified vault read
/// failure call `discard()` so an unchecked tail is never emitted.
pub struct OwnedStreamMasker {
    masks: Arc<Masks>,
    tail: Zeroizing<String>,
    pub count: usize,
}
impl OwnedStreamMasker {
    pub fn new(masks: Arc<Masks>) -> Self {
        Self {
            masks,
            tail: Zeroizing::default(),
            count: 0,
        }
    }
    pub fn has_pending(&self) -> bool {
        !self.tail.is_empty()
    }
    /// Replaces the active mask set when `masks` changed, re-checking any held
    /// tail buffer under the new masks and returning any newly safe prefix.
    pub fn update_masks(&mut self, masks: Arc<Masks>) -> String {
        if Arc::ptr_eq(&self.masks, &masks) {
            return String::new();
        }
        let pending = std::mem::take(&mut self.tail);
        self.masks = masks;
        if pending.is_empty() {
            return String::new();
        }
        self.push(&pending)
    }
    pub fn push(&mut self, chunk: &str) -> String {
        if chunk.is_empty() {
            return String::new();
        }
        if self.masks.is_empty() && self.tail.is_empty() {
            return chunk.to_owned();
        }
        let mut combined = Zeroizing::new(String::with_capacity(self.tail.len() + chunk.len()));
        combined.push_str(&self.tail);
        combined.push_str(chunk);
        let (out, used) = self.masks.scan(&combined, false, &mut self.count);
        self.tail.zeroize();
        self.tail.push_str(&combined[used..]);
        out
    }
    pub fn flush(&mut self) -> String {
        if self.tail.is_empty() {
            return String::new();
        }
        let out = self.masks.scan(&self.tail, true, &mut self.count).0;
        self.discard();
        out
    }
    /// Updates masks if changed and flushes the held tail under the latest masks.
    pub fn flush_with(&mut self, masks: Arc<Masks>) -> String {
        if !Arc::ptr_eq(&self.masks, &masks) {
            self.masks = masks;
        }
        self.flush()
    }
    pub fn discard(&mut self) {
        self.tail.zeroize();
    }
    /// Re-feed the un-emitted tail when rotating masks. Never send the tail to a client.
    pub fn take_buffer(&mut self) -> Zeroizing<String> {
        std::mem::take(&mut self.tail)
    }
}
