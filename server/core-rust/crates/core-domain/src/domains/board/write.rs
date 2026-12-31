use super::*;
use crate::domains::external_bots::net::address;
use uuid::Uuid;

const MAX_REFS: usize = 5;
const MAX_SOURCES: usize = 32;
const MAX_SUMMARY: usize = 300;
const DEFAULT_LEASE_MINUTES: i64 = 10;
const MAX_LEASE_MINUTES: i64 = 30;

fn missing_entry() -> CoreError {
    // A generic route-level 404 means this server does not support boards.
    CoreError::Legacy {
        status: 404,
        message: "看板条目不存在".into(),
        code: Some("board_entry_missing"),
    }
}

impl BoardActor {
    fn id(&self) -> &str {
        match self {
            Self::Owner => "owner",
            Self::RunOwner => "lead",
            Self::Lead(id) | Self::Member(id) => id,
        }
    }

    fn can_post(&self, kind: Kind) -> bool {
        !matches!(self, Self::Member(_)) || matches!(kind, Kind::Finding | Kind::Blocker)
    }

    // The same rules apply to editing, superseding, and closing an entry.
    // Completing one's own live claim is the only task exception for members.
    fn can_edit(&self, entry: &Entry) -> bool {
        match self {
            Self::Owner | Self::RunOwner => true,
            Self::Lead(_) => entry.kind != Kind::Decision || entry.author_id != "owner",
            Self::Member(id) => self.can_post(entry.kind) && id == &entry.author_id,
        }
    }

    fn can_resolve(&self, entry: &Entry, status: Status) -> bool {
        self.can_edit(entry)
            || (entry.kind == Kind::Task
                && entry.status == Status::Claimed
                && entry.assignee_id.as_deref() == Some(self.id())
                && status == Status::Done)
    }
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Action {
    Post {
        kind: Kind,
        summary: String,
        #[serde(default)]
        refs: Vec<Reference>,
        supersedes_id: Option<String>,
        expected_version: Option<u64>,
    },
    Update {
        summary: Option<String>,
        refs: Option<Vec<Reference>>,
    },
    Claim {
        lease_minutes: Option<i64>,
    },
    Renew {
        lease_minutes: Option<i64>,
    },
    Resolve {
        status: Option<Status>,
    },
    Delete,
}

fn check_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 200 || id.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(CoreError::Invalid);
    }
    Ok(())
}

fn summary(text: &str) -> Result<String> {
    let text = text.trim();
    if text.is_empty() || text.contains('\0') {
        return Err(CoreError::Invalid);
    }
    if text.chars().count() > MAX_SUMMARY {
        return Err(CoreError::TooLarge);
    }
    Ok(text.to_owned())
}

fn lease(now: i64, minutes: Option<i64>) -> Result<i64> {
    let minutes = minutes.unwrap_or(DEFAULT_LEASE_MINUTES);
    if !(1..=MAX_LEASE_MINUTES).contains(&minutes) {
        return Err(CoreError::Invalid);
    }
    now.checked_add(minutes * 60_000).ok_or(CoreError::Invalid)
}

impl Receipt {
    // Reconstruct only the exact version if it still exists. In particular,
    // replaying a successful post after forget/delete cannot reveal its body.
    fn response(&self, entries: &[Record]) -> Value {
        let mut out = json!({"boardSeq":self.board_seq});
        if let Some(record) = entries
            .iter()
            .find(|r| r.entry.updated_seq == self.entry_seq)
        {
            out["entry"] = json!(record.entry);
        }
        out
    }
}

impl Board {
    /// The caller must strip untrusted sourceMessageId and inject it only
    /// from the authenticated message context. Actor and scope never come
    /// from the JSON body. The operation id is scoped to this actor and board.
    pub fn write(
        &mut self,
        actor: &BoardActor,
        operation_id: &str,
        input: &Value,
        now: i64,
    ) -> Result<Value> {
        let mut draft = self.clone();
        let result = draft.write_draft(actor, operation_id, input, now)?;
        *self = draft;
        Ok(result)
    }

    /// In-place variant for stores that already cloned a transaction-local
    /// snapshot. Discard the entire draft on Err, including any prior edits
    /// to this copy. Never call on a published board.
    pub fn write_draft(
        &mut self,
        actor: &BoardActor,
        operation_id: &str,
        input: &Value,
        now: i64,
    ) -> Result<Value> {
        check_id(actor.id())?;
        if actor.id() == "owner" && !matches!(actor, BoardActor::Owner) {
            return Err(CoreError::Forbidden);
        }
        if operation_id.trim().is_empty() || operation_id.len() > 512 || !input.is_object() {
            return Err(CoreError::Invalid);
        }
        let mut ordered = input.clone();
        ordered.sort_all_objects();
        let body = ordered.to_string();
        if body.len() > 16 * 1024 {
            return Err(CoreError::TooLarge);
        }
        let key = fingerprint(json!([actor.id(), operation_id]).to_string().as_bytes());
        let digest = fingerprint(body.as_bytes());
        self.maintain(now);
        if let Some(receipt) = self.receipts.iter().find(|r| r.key == key) {
            if receipt.digest != digest {
                return Err(CoreError::InputMismatch);
            }
            return Ok(receipt.response(&self.entries));
        }

        let action = Action::deserialize(input).map_err(|_| CoreError::Invalid)?;
        self.apply(actor, action, input, now)?;
        self.receipts.push_back(Receipt {
            key,
            digest,
            entry_seq: self.seq,
            board_seq: self.seq,
        });
        if self.receipts.len() > HISTORY {
            self.receipts.pop_front();
        }
        self.compact()?;
        // Evictions are visible changes, too. Replaying after unrelated
        // writes must not advance the caller's synchronization cursor.
        let receipt = self.receipts.back_mut().ok_or(CoreError::Internal)?;
        receipt.board_seq = self.seq;
        Ok(receipt.response(&self.entries))
    }

    fn compact(&mut self) -> Result<()> {
        // Include array delimiters, UUIDs and two 43-byte fingerprints plus
        // two u64s per receipt. Reserve room for releases between writes.
        // Removing an entry always frees more than its journal tombstone.
        const ID_BYTES: usize = 40;
        const RECEIPT_BYTES: usize = 192;
        let mut bytes = 128
            + MAX_ACTIVE * 64
            + self.changes.len() * ID_BYTES
            + self.receipts.len() * RECEIPT_BYTES;
        let mut closed = Vec::new();
        for record in &mut self.entries {
            if record.encoded_bytes == 0 {
                record.encoded_bytes = serde_json::to_vec(&*record)
                    .map_err(|_| CoreError::Internal)?
                    .len()
                    + 1;
            }
            bytes += record.encoded_bytes;
            if !record.entry.status.active() {
                closed.push((
                    record.entry.updated_seq,
                    record.entry.id.clone(),
                    record.encoded_bytes,
                ));
            }
        }
        if closed.len() <= MAX_CLOSED && bytes <= MAX_BYTES {
            return Ok(());
        }
        closed.sort_unstable_by(|a, b| b.cmp(a));
        while closed.len() > MAX_CLOSED || bytes > MAX_BYTES {
            let (_, oldest, size) = closed.pop().ok_or(CoreError::TooLarge)?;
            let index = self
                .entries
                .iter()
                .position(|r| r.entry.id == oldest)
                .ok_or(CoreError::Internal)?;
            bytes -= size;
            if self.changes.len() < HISTORY {
                bytes += ID_BYTES;
            }
            self.remove(index);
        }
        Ok(())
    }

    fn target(&self, id: &str, expected: Option<u64>) -> Result<usize> {
        let version = expected.filter(|&v| v != 0).ok_or(CoreError::Invalid)?;
        check_id(id)?;
        let index = self
            .entries
            .iter()
            .position(|r| r.entry.id == id)
            .ok_or_else(missing_entry)?;
        if self.entries[index].entry.version != version {
            return Err(CoreError::Conflict);
        }
        Ok(index)
    }

    fn apply(&mut self, actor: &BoardActor, action: Action, input: &Value, now: i64) -> Result<()> {
        if let Action::Post {
            kind,
            summary: text,
            refs,
            supersedes_id,
            expected_version,
        } = action
        {
            if !actor.can_post(kind) {
                return Err(CoreError::Forbidden);
            }
            let mut record = Record {
                entry: Entry {
                    id: Uuid::new_v4().to_string(),
                    kind,
                    summary: summary(&text)?,
                    status: Status::Open,
                    author_id: actor.id().to_owned(),
                    assignee_id: None,
                    lease_until: None,
                    version: 0,
                    updated_seq: 0,
                    updated_at: now,
                    refs,
                },
                sources: BTreeSet::new(),
                encoded_bytes: 0,
            };
            if let Some(id) = supersedes_id {
                let i = self.target(&id, expected_version)?;
                let prior = &mut self.entries[i];
                if !actor.can_edit(&prior.entry) {
                    return Err(CoreError::Forbidden);
                }
                if prior.entry.kind != kind || !prior.entry.status.active() {
                    return Err(CoreError::Conflict);
                }
                record.sources.clone_from(&prior.sources);
                prior.entry.set_status(Status::Superseded);
                self.touch(i, Some(now));
            } else if expected_version.is_some() {
                return Err(CoreError::Invalid);
            }
            if self
                .entries
                .iter()
                .filter(|r| r.entry.status.active())
                .count()
                >= MAX_ACTIVE
            {
                return Err(CoreError::TooLarge);
            }
            self.collect_sources(&mut record, input)?;
            self.entries.push(record);
            self.touch(self.entries.len() - 1, Some(now));
            return Ok(());
        }

        let id = input["entryId"].as_str().ok_or(CoreError::Invalid)?;
        let index = self.target(id, input["expectedVersion"].as_u64())?;
        let entry = &self.entries[index].entry;
        if matches!(action, Action::Delete) {
            if !matches!(actor, BoardActor::Owner | BoardActor::RunOwner) {
                return Err(CoreError::Forbidden);
            }
            self.remove(index);
            return Ok(());
        }
        if !entry.status.active() {
            return Err(CoreError::Conflict);
        }
        let mut record = self.entries.swap_remove(index);
        let entry = &mut record.entry;
        match action {
            Action::Update {
                summary: text,
                refs,
            } => {
                if !actor.can_edit(entry) {
                    return Err(CoreError::Forbidden);
                }
                if text.is_none() && refs.is_none() {
                    return Err(CoreError::Invalid);
                }
                if let Some(text) = text {
                    entry.summary = summary(&text)?;
                }
                if let Some(refs) = refs {
                    entry.refs = refs;
                }
                self.collect_sources(&mut record, input)?;
            }
            Action::Claim { lease_minutes } => {
                if entry.kind != Kind::Task || entry.status != Status::Open {
                    return Err(CoreError::Conflict);
                }
                entry.status = Status::Claimed;
                entry.assignee_id = Some(actor.id().to_owned());
                entry.lease_until = Some(lease(now, lease_minutes)?);
            }
            Action::Renew { lease_minutes } => {
                if entry.status != Status::Claimed {
                    return Err(CoreError::Conflict);
                }
                if entry.assignee_id.as_deref() != Some(actor.id()) {
                    return Err(CoreError::Forbidden);
                }
                entry.lease_until = Some(lease(now, lease_minutes)?);
            }
            Action::Resolve { status } => {
                let status = status.unwrap_or(Status::Done);
                if !matches!(status, Status::Done | Status::Dismissed) {
                    return Err(CoreError::Invalid);
                }
                if !actor.can_resolve(entry, status) {
                    return Err(CoreError::Forbidden);
                }
                entry.set_status(status);
            }
            Action::Post { .. } | Action::Delete => unreachable!(),
        }
        self.entries.push(record);
        self.touch(self.entries.len() - 1, Some(now));
        Ok(())
    }

    fn collect_sources(&self, record: &mut Record, input: &Value) -> Result<()> {
        if let Some(source) = input.get("sourceMessageId") {
            let id = source.as_str().ok_or(CoreError::Invalid)?;
            check_id(id)?;
            record.sources.insert(fingerprint(id.as_bytes()));
        }
        // An unchanged link's provenance was captured when it was created.
        let refs = if input.get("refs").is_some() {
            record.entry.refs.as_slice()
        } else {
            &[]
        };
        if refs.len() > MAX_REFS {
            return Err(CoreError::TooLarge);
        }
        for (i, r) in refs.iter().enumerate() {
            if refs[..i].contains(r) {
                return Err(CoreError::Invalid);
            }
            match r.kind {
                RefKind::Message => {
                    check_id(&r.id)?;
                    record.sources.insert(fingerprint(r.id.as_bytes()));
                }
                RefKind::Entry => {
                    let parent = self
                        .entries
                        .iter()
                        .find(|p| p.entry.id == r.id)
                        .ok_or_else(missing_entry)?;
                    record.sources.extend(parent.sources.iter().cloned());
                }
                RefKind::Url => {
                    if r.id.len() > 2048
                        || r.id.chars().any(|c| c.is_whitespace() || c.is_control())
                    {
                        return Err(CoreError::Invalid);
                    }
                    address(&r.id, false)?;
                }
            }
        }
        if record.sources.len() > MAX_SOURCES {
            return Err(CoreError::TooLarge);
        }
        Ok(())
    }
}
