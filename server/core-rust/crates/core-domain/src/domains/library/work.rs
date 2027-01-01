use super::{shelf::Chapter, wiki::*, *};
use regex::Regex;
use serde_json::json;
use std::{collections::HashSet, sync::LazyLock};

pub fn edition(c: &Chapter, raw: &Value, policy: &dyn Policy) -> Option<Vec<Value>> {
    static NUM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[0-9]+(?:[.:/-][0-9]+)*%?").unwrap());
    let valid = |s: &str, n| {
        !s.trim().is_empty()
            && units(s) <= n
            && !s.contains(['\0', '\r', '\n'])
            && !s.contains("http://")
            && !s.contains("https://")
            && !s.contains("```")
            && !policy.looks_secret(s)
            && policy.sensitive_words(s).is_empty()
    };
    let sections = array(&raw["sections"]);
    if raw.as_object()?.len() != 1 || !(1..=8).contains(&sections.len()) {
        return None;
    }
    let mut out = vec![];
    let mut covered = HashSet::new();
    for s in sections {
        if s.as_object()?
            .keys()
            .any(|k| !matches!(k.as_str(), "heading" | "paragraphs"))
            || array(&s["paragraphs"]).is_empty()
        {
            return None;
        }
        if let Some(h) = s.get("heading")
            && h != ""
        {
            let t = h.as_str()?;
            if !valid(t, 40) || NUM.is_match(t) {
                return None;
            }
            out.push(json!({"kind":"heading","text":t,"sourceIds":[]}))
        }
        for p in array(&s["paragraphs"]) {
            let t = p["text"].as_str()?;
            if p.as_object()?.len() != 2
                || !valid(t, 600)
                || array(&p["refs"]).is_empty()
                || out.len() >= 32
            {
                return None;
            }
            let mut refs = vec![];
            let mut numbers = HashSet::new();
            for r in array(&p["refs"]) {
                let i = usize::try_from(r.as_u64()?).ok()?.checked_sub(1)?;
                let source = c.sources.get(i)?;
                if !refs.contains(&&source["id"]) {
                    refs.push(&source["id"])
                }
                numbers.extend(
                    NUM.find_iter(string(&source["content"]))
                        .map(|m| m.as_str()),
                );
                covered.insert(i);
            }
            if NUM.find_iter(t).any(|n| !numbers.contains(n.as_str())) {
                return None;
            }
            out.push(json!({"kind":"paragraph","text":t,"sourceIds":refs}))
        }
    }
    (covered.len() == c.sources.len()).then_some(out)
}
#[derive(Clone, PartialEq, Eq)]
pub struct Line {
    pub chunk: i64,
    pub line: i64,
    pub text: String,
}
impl Vector {
    pub fn valid(&self) -> bool {
        !self.model.is_empty()
            && !self.values.is_empty()
            && self.values.iter().all(|x| x.is_finite())
            && self.values.iter().any(|x| *x != 0.0)
    }
}
pub fn lines(
    title: &str,
    summary: &str,
    aliases: &[Value],
    body: Option<&str>,
    policy: &dyn Policy,
) -> Vec<Line> {
    let mut parts = vec![title];
    parts.extend(aliases.iter().map(string));
    parts.push(summary);
    parts.retain(|v| !v.is_empty());
    let mut lines = std::iter::once(parts.join("\n"))
        .chain(parts.into_iter().map(String::from))
        .enumerate()
        .map(|(i, text)| Line {
            chunk: -1,
            line: i as i64,
            text,
        })
        .collect::<Vec<_>>();
    if let Some(content) = body {
        for (i, c) in chunks::chunks(content).iter().enumerate() {
            lines.extend(chunks::embed_lines(&c.content).into_iter().enumerate().map(
                |(j, text)| Line {
                    chunk: i as i64,
                    line: j as i64,
                    text,
                },
            ));
        }
    }
    lines.retain(|l| {
        !l.text.is_empty() && !policy.looks_secret(&l.text) && !policy.permission_memory(&l.text)
    });
    lines
}

/// All adapters below consume the same transaction. No network wait is allowed.
/// D22 inserts into the external bot inbox, D15 enqueues the memory model only.
/// Both return a previously recorded receipt when the stable key already exists.
/// A send with an unknown result remains Pending until reconciliation.
pub enum Answer {
    /// Accepted, in transit or outcome unknown. Never submit again.
    Pending,
    /// No provider at enqueue time. During lookup this means unreachable,
    /// not evidence that the previous operation was never performed.
    Unavailable,
    /// A definitive terminal failure or authoritative proof of non-execution.
    Failed,
    /// Revoked input or cancelled attempt. Never use a model for this data.
    Dropped,
    Ready(Value),
}
pub struct Request<'a> {
    /// The Core start time of this flight distinguishes successive attempts
    /// over the same immutable input digest.
    pub version: i64,
    pub instruction: &'a str,
    pub purpose: &'static str,
    pub key: &'a str,
    pub bot: &'a str,
    pub data: &'a Value,
}
pub fn organizer_source(
    key: &str,
    version: i64,
) -> crate::domains::external_bots::organizer::Source {
    use crate::domains::external_bots::organizer::{Domain, Source};
    Source {
        domain: Domain::Library,
        id: key.to_owned(),
        version,
    }
}
pub trait Organizer<T: crate::domains::external_bots::organizer::Writer>: Send + Sync {
    /// The adapter only queues work. Independent external lanes may have
    /// outstanding requests at the same time. The model lane stays serial.
    fn organized(&self, lane: &str) -> bool;
    /// A staged result remains authorized only for the selected external bot.
    fn selected_organizer(&self, _lane: &str) -> Option<String> {
        None
    }
    fn window(&self, bot: &str) -> usize;

    fn inbox<'a>(&'a self, tx: &'a mut T, request: Request<'a>) -> Reply<'a, Answer>;
    fn model<'a>(&'a self, tx: &'a mut T, request: Request<'a>) -> Reply<'a, Answer>;
    /// Look up a previously committed D22/D15 request only. Never enqueue
    /// here. Ready results must stay immutable across restart and pagination.
    /// Unknown delivery remains Pending until the provider reconciles it.
    fn receipt<'a>(&'a self, tx: &'a mut T, key: &'a str, external: bool) -> Reply<'a, Answer>;
    /// A queue with versioned attempts must match both the key and version.
    fn receipt_for<'a>(&'a self, tx: &'a mut T, flight: &'a Flight) -> Reply<'a, Answer> {
        self.receipt(tx, &flight.key, flight.external)
    }
    /// D25 supplies visible, sanitized turns ordered by (at, turnId). The
    /// retry upper bound is inclusive. A batch must address a single project.
    fn turns<'a>(&'a self, tx: &'a mut T, cursor: &'a Cursor) -> Reply<'a, Option<Batch>>;
    /// The same bounded, authorized D25 lookup when resolving a task before
    /// entering the D22 write transaction. Do not fetch via another writer.
    fn read_turns<'a>(
        &'a self,
        tx: &'a mut T::Reader,
        cursor: &'a Cursor,
    ) -> Reply<'a, Option<Batch>>;
    /// Scan D25's active folders in key order. Each tuple is (folder, bot).
    fn folders<'a>(
        &'a self,
        tx: &'a mut T,
        after: &'a str,
        limit: i64,
    ) -> Reply<'a, Vec<(String, String)>>;
}
pub const WRITE_BATCH: usize = 8;
/// Half-hour Core deadline after which a local unconfirmed flight becomes uncertain.
pub const UNKNOWN_TIMEOUT_MS: i64 = 1_800_000;
/// Maximum automatic bounded recoveries per unchanged matters cursor position.
pub const MAX_UNKNOWN_RECOVERIES: i64 = 3;
/// Cap automatic unknown recoveries per scheduler pass so other folders keep rotating.
pub const UNKNOWN_RECOVERY_BATCH: usize = 4;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct UnknownRecovery {
    pub recovered: usize,
    pub more: bool,
}

/// Bounded escalating backoff before re-planning from the original cursor.
/// Returns `None` once the recovery budget for this cursor position is exhausted.
pub fn unknown_recovery_backoff(prior_recoveries: i64) -> Option<i64> {
    match prior_recoveries {
        0 => Some(60_000),
        1 => Some(300_000),
        2 => Some(900_000),
        _ => None,
    }
}

/// Stable hash of a matters cursor position used for bounded recovery counting
/// and immutable audit without retaining folder names or turn identifiers.
pub fn recovery_cursor_digest(folder: &str, covered_until: i64, covered_turn: &str) -> String {
    crate::legacy_digest::hash(&json!(["matters", folder, covered_until, covered_turn]).to_string())
}
/// No prompts, page bodies or replies are retained in D26. The adapter owns
/// the durable response. Match numbered references against the original IDs.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct InputBinding {
    pub author: String,
    pub privacy: i64,
    pub keys: Vec<String>,
    pub versions: String,
    pub digest: String,
}
#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Flight {
    pub key: String,
    // Reconstruct a previously issued request using the original input
    // budget, even while the provider is paused or the operator is tuning it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_window: Option<usize>,
    pub external: bool,
    pub started: i64,
    pub end: (i64, String),
    pub source_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding: Option<InputBinding>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub detail_ids: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub turn_ids: Vec<String>,
    /// D25 turn IDs are scoped to a session. Keep the qualified CLI IDs for erasure.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub turn_refs: Vec<String>,
    /// The answer has been compiled into D26 business changes.
    pub prepared: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organizer: Option<String>,
    pub pages: Vec<PageRef>,
    /// First unvisited position in the immutable response.
    pub offset: usize,
    /// Local lock conflicts are retried by original number after the first
    /// pass. Keep no source or response material in this queue.
    #[serde(skip_serializing_if = "std::collections::VecDeque::is_empty")]
    pub retry_pages: std::collections::VecDeque<usize>,
    pub errors: Option<String>,
    pub result_hash: String,
    pub groups_done: bool,
    /// Book ID -> hash of the dispatched merge membership. Only our own
    /// committed moves may advance the expected source and target hashes.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub merge_books: std::collections::BTreeMap<String, String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub merge_after: String,
    pub merge: Option<(String, String, Vec<String>)>,
    pub last: bool,
    pub unknown: bool,
    pub polls: u32,
    /// First confirmed reply, independent of the D22 delivery clock.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmed_at: Option<i64>,
    pub next_at: i64,
    /// Stable original key for a detached range, including model fallback.
    pub range_key: String,
}
impl Flight {
    /// Take a snapshot so a blocked page never consumes two attempts in
    /// one transaction. Untouched pages always precede the retry queue.
    pub fn positions(&self, total: usize, limit: usize) -> Result<Vec<usize>> {
        if self.offset > total || self.retry_pages.iter().any(|&i| i >= self.offset) {
            return Err(CoreError::Invalid);
        }
        Ok(if self.offset < total {
            (self.offset..total).take(limit).collect()
        } else {
            self.retry_pages.iter().copied().take(limit).collect()
        })
    }
    pub fn visited(&mut self, index: usize, busy: bool) -> Result<()> {
        if index == self.offset {
            self.offset += 1;
        } else if self.retry_pages.pop_front() != Some(index) {
            return Err(CoreError::Invalid);
        }
        if busy {
            self.retry_pages.push_back(index);
        }
        Ok(())
    }
    pub fn confirm(&mut self, at: i64) {
        if self.confirmed_at.is_none() {
            self.confirmed_at = Some(at);
            self.polls = 0;
        }
        self.unknown = false;
        self.next_at = 0;
    }
    /// Allow other projects to run while a confirmed result waits for
    /// local locks. A local conflict cannot turn a receipt into a failure.
    pub fn retry_later(&mut self, at: i64) {
        self.confirm(at);
        let deadline = self
            .confirmed_at
            .unwrap_or(at)
            .saturating_add(UNKNOWN_TIMEOUT_MS);
        if at >= deadline {
            self.park();
        } else {
            let delay = (2_000i64 << self.polls.min(7)).min(240_000);
            self.next_at = at.saturating_add(delay).min(deadline);
            self.polls = self.polls.saturating_add(1);
        }
    }

    /// D22 owns gathering, pickup and answer deadlines. Its terminal
    /// transition wakes this key even after periodic lookups have stopped.
    /// A confirmed result with a temporarily missing receipt uses its own clock.
    pub fn defer(&mut self, at: i64) {
        let deadline = match self.confirmed_at {
            Some(time) => time.saturating_add(UNKNOWN_TIMEOUT_MS),
            None if self.external => i64::MAX,
            None => self.started.saturating_add(UNKNOWN_TIMEOUT_MS),
        };
        self.unknown = at >= deadline;
        if self.external && self.confirmed_at.is_none() && self.polls >= 16 {
            self.next_at = i64::MAX;
            return;
        }
        self.next_at = if self.unknown {
            i64::MAX
        } else {
            let delay = (30_000i64 << self.polls.min(4)).min(300_000);
            at.saturating_add(delay).min(deadline)
        };
        self.polls = self.polls.saturating_add(1);
    }
    pub fn park(&mut self) {
        self.unknown = true;
        self.next_at = i64::MAX;
    }

    /// True only for a local (non-external) matters planning flight with a
    /// valid request identity and zero staged, confirmed, or partially
    /// applied side effects.
    pub fn is_local_readonly_matters(&self) -> bool {
        !self.external
            && self.organizer.is_none()
            && !self.prepared
            && self.offset == 0
            && self.retry_pages.is_empty()
            && self.result_hash.is_empty()
            && self.confirmed_at.is_none()
            && self.errors.is_none()
            && self.merge.is_none()
            && !self.groups_done
            && self.merge_books.is_empty()
            && self.merge_after.is_empty()
            && self.range_key.is_empty()
            && !self.last
            && self.key.len() == 64
            && self.key.bytes().all(|b| b.is_ascii_hexdigit())
            && self.started > 0
            && self.binding.as_ref().is_some_and(|b| !b.author.is_empty())
    }

    /// True when a local read-only matters flight is either legacy parked as
    /// unknown (`next_at == i64::MAX`) or has reached its half-hour Core
    /// deadline and is due for inspection.
    pub fn is_unknown_recoverable(&self, next_at: i64, at: i64) -> bool {
        self.is_local_readonly_matters()
            && ((next_at == i64::MAX && self.unknown)
                || (next_at <= at
                    && (self.unknown || at >= self.started.saturating_add(UNKNOWN_TIMEOUT_MS))))
    }
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct PageRef {
    pub id: String,
    pub version: i64,
    pub binding: String,
    pub numbered: bool,
    pub loose: bool,
}
impl PageRef {
    pub fn new(p: &Page, project: &str, numbered: bool) -> Self {
        Self {
            id: p.id.clone(),
            version: p.version,
            binding: crate::legacy_digest::hash(
                &json!([
                    project,
                    p.slug,
                    p.access_level,
                    p.matter
                        .as_ref()
                        .map(|m| (&m["open"], &m["ongoing"], &m["updated_at"]))
                ])
                .to_string(),
            ),
            numbered,
            loose: false,
        }
    }
    pub fn matches(&self, p: &Page, project: &str) -> bool {
        self.id == p.id
            && self.version == p.version
            && self.binding == Self::new(p, project, false).binding
    }
}
#[derive(Default, Clone)]
pub struct Cursor {
    pub key: String,
    pub bot: String,
    pub covered: (i64, String),
    pub retry: (i64, String),
    pub failures: i64,
    pub recoveries: i64,
    pub last_success: i64,
    pub limit: usize,
    pub flight: Option<Flight>,
    /// Waiting folders reserve their project, never the entire serial queue.
    pub waiting: bool,
}
/// The first outstanding folder per single-project lane runs concurrently.
/// Ambiguous and unassigned folders are visited serially. A delayed
/// receipt in another folder cannot suppress their own work.
pub fn lanes(
    mut queue: Vec<Cursor>,
    snapshot: &Snapshot,
    external: bool,
) -> (Vec<Vec<Cursor>>, Vec<Cursor>) {
    queue.sort_by_key(|c| (c.flight.is_none(), c.last_success));
    let mut lanes = indexmap::IndexMap::<&str, Vec<Cursor>>::new();
    let mut serial = Vec::new();
    for c in queue {
        let lane = snapshot.folder_targets.get(&c.key).and_then(|targets| {
            let k = targets.first()?;
            (!k.is_empty() && targets.iter().all(|s| s == k)).then_some(k.as_str())
        });
        if external && let Some(k) = lane {
            lanes.entry(k).or_default().push(c);
        } else {
            serial.push(c)
        }
    }
    (lanes.into_values().collect(), serial)
}
pub struct Batch {
    pub project: String,
    pub turns: Vec<Value>,
}
impl Batch {
    pub fn end(&self, c: &Cursor) -> Result<(i64, String)> {
        if self.turns.is_empty() || self.turns.len() > c.limit {
            return Err(CoreError::Invalid);
        }
        let mut prev = c.covered.clone();
        for t in &self.turns {
            let next = (
                t["at"].as_i64().ok_or(CoreError::Invalid)?,
                text(&t["turnId"], 256)?.to_owned(),
            );
            if next <= prev || c.retry.0 != 0 && next > c.retry || !t["ref"].is_string() {
                return Err(CoreError::Invalid);
            }
            prev = next;
        }
        Ok(prev)
    }
}
pub fn dependencies(c: &Chapter, bot: &str) -> Vec<String> {
    let mut keys = HashSet::from([format!("bot:{bot}")]);
    for m in std::iter::once(&c.material).chain(array(&c.material["evidence"])) {
        keys.insert(string(&m["item"]["id"]).into());
        if let Some(b) = m["botId"].as_str().filter(|s| !s.is_empty()) {
            keys.insert(format!("bot:{b}"));
        }
        for r in array(&m["refs"]) {
            let id = string(&r["id"]);
            keys.insert(if id.starts_with("episode:") {
                id.into()
            } else {
                format!("message:{id}")
            });
            if let Some(k) = r["conversationId"].as_str() {
                keys.insert(format!("conversation:{k}"));
            }
        }
    }
    keys.into_iter().collect()
}
pub fn eligible(c: &Chapter, policy: &dyn Policy) -> bool {
    let m = &c.material;
    m["composeBot"].is_string()
        && m["item"]["scope"] != "restricted"
        && (2..=24).contains(&c.sources.len())
        && (m["item"]["kind"] == "topic" || m["item"]["origin"] == "nexagent")
        && array(&m["evidence"]).iter().all(|e| {
            e["item"]["scope"] != "restricted"
                && (m["item"]["scope"] != "bot" || m["botId"] == e["botId"])
        })
        && std::iter::once(c.title.as_str())
            .chain(c.sources.iter().map(|s| string(&s["content"])))
            .all(|v| !policy.looks_secret(v) && policy.sensitive_words(v).is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_local_flight() -> Flight {
        Flight {
            key: crate::legacy_digest::hash("matters-flight"),
            external: false,
            started: 1_000,
            end: (123, "t1".into()),
            binding: Some(InputBinding {
                author: "bot-a".into(),
                privacy: 1,
                keys: vec!["bot:bot-a".into()],
                versions: crate::legacy_digest::hash("v"),
                digest: crate::legacy_digest::hash("m"),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn local_readonly_matters_rejects_external_staged_partial_and_invalid_identity() {
        let base = valid_local_flight();
        assert!(base.is_local_readonly_matters());

        let mut f = base.clone();
        f.external = true;
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.organizer = Some("ext".into());
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.prepared = true;
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.offset = 1;
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.retry_pages.push_back(0);
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.result_hash = crate::legacy_digest::hash("reply");
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.confirmed_at = Some(2_000);
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.errors = Some("第1页校验或版本冲突".into());
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.merge = Some(("a".into(), "b".into(), vec![]));
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.groups_done = true;
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.merge_books.insert("book".into(), "stamp".into());
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.merge_after = "p1".into();
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.range_key = crate::legacy_digest::hash("range");
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.last = true;
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.key = "short".into();
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.key = "z".repeat(64);
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.started = 0;
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.binding = None;
        assert!(!f.is_local_readonly_matters());

        let mut f = base.clone();
        f.binding.as_mut().unwrap().author.clear();
        assert!(!f.is_local_readonly_matters());
    }

    #[test]
    fn unknown_recoverable_respects_legacy_park_and_half_hour_deadline() {
        let mut parked = valid_local_flight();
        parked.park();
        assert!(parked.is_unknown_recoverable(i64::MAX, 2_000));

        let unparked = valid_local_flight();
        assert!(!unparked.is_unknown_recoverable(i64::MAX, 2_000));
        assert!(!unparked.is_unknown_recoverable(31_000, 31_000));
        assert!(!unparked.is_unknown_recoverable(1_800_999, 1_800_999));
        assert!(unparked.is_unknown_recoverable(1_801_000, 1_801_000));
        assert!(!unparked.is_unknown_recoverable(1_802_000, 1_801_000));
    }

    #[test]
    fn unknown_recovery_backoff_is_escalating_and_bounded() {
        assert_eq!(unknown_recovery_backoff(0), Some(60_000));
        assert_eq!(unknown_recovery_backoff(1), Some(300_000));
        assert_eq!(unknown_recovery_backoff(2), Some(900_000));
        assert_eq!(unknown_recovery_backoff(MAX_UNKNOWN_RECOVERIES), None);
        assert_eq!(unknown_recovery_backoff(-1), None);

        let a = recovery_cursor_digest("repo", 100, "t1");
        let b = recovery_cursor_digest("repo", 100, "t2");
        let c = recovery_cursor_digest("other", 100, "t1");
        assert_eq!(a.len(), 64);
        assert_eq!(a, recovery_cursor_digest("repo", 100, "t1"));
        assert_ne!(a, b);
        assert_ne!(a, c);
    }
}
