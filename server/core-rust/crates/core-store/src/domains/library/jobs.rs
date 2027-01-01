use super::*;
use core_domain::domains::library::{reminders::Reminders, shelf::Chapter, work::*};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageOutcome {
    Applied,
    Rejected,
    Deferred,
}

impl PageOutcome {
    fn failure(error: CoreError) -> Result<Self> {
        match error {
            CoreError::Busy | CoreError::Timeout | CoreError::Internal | CoreError::RateLimited => {
                Ok(Self::Deferred)
            }
            CoreError::Legacy {
                status: 400 | 404 | 409 | 422,
                ..
            }
            | CoreError::Conflict
            | CoreError::NotFound
            | CoreError::Invalid
            | CoreError::TooLarge => Ok(Self::Rejected),
            other => Err(other),
        }
    }
}

impl<M: Send> PgTx<M> {
    pub async fn library_reminders(&mut self, cipher: &WorkspaceCipher) -> Result<Reminders> {
        let row=sqlx::query_as::<_,(i64,String)>("SELECT version,value_json FROM app.user_preferences WHERE wid=$1 AND key='memory.reminders'").bind(self.context().wid()).fetch_optional(self.connection()).await.map_err(db_error)?;
        match row {
            None => Reminders::load(0, json!({}), cipher),
            Some((v, s)) => Reminders::load(v, parse(&s)?, cipher),
        }
    }
}
impl PgWrite {
    pub async fn library_save_reminders(
        &mut self,
        state: &mut Reminders,
        cipher: &WorkspaceCipher,
        at: i64,
    ) -> Result<()> {
        let new:Option<i64>=sqlx::query_scalar("INSERT INTO app.user_preferences(wid,key,value_json,updated_at) VALUES($1,'memory.reminders',$2,$3)
         ON CONFLICT(wid,key) DO UPDATE SET value_json=$2,updated_at=$3,version=user_preferences.version+1 WHERE user_preferences.version=$4 RETURNING version")
            .bind(self.context().wid()).bind(state.encode(cipher)?).bind(at).bind(state.version).fetch_optional(self.connection()).await.map_err(db_error)?;
        state.version = new.ok_or_else(stale)?;
        self.notify_on_commit("library.reminders");
        Ok(())
    }
}
impl PgWrite {
    /// An absent cursor
    /// starts at the first ID. A delayed lane yields to other projects.
    pub async fn library_batch_after(&mut self, lane: &str, at: i64) -> Result<Option<String>> {
        let row = sqlx::query_as::<_, (String, i64)>(
            "SELECT after_id,next_at FROM app.library_batch_cursor WHERE wid=$1 AND lane=$2",
        )
        .bind(self.context().wid())
        .bind(lane)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok(match row {
            Some((id, due)) => (due <= at).then_some(id),
            None => Some(String::new()),
        })
    }
    pub async fn library_batch_mark(
        &mut self,
        lane: &str,
        expected: &str,
        after: &str,
        due: i64,
    ) -> Result<()> {
        let wid = self.context().wid();
        let changed = if after.is_empty() {
            sqlx::query("DELETE FROM app.library_batch_cursor WHERE wid=$1 AND lane=$2 AND after_id=$3")
                .bind(wid).bind(lane).bind(expected).execute(self.connection()).await
        } else if expected.is_empty() {
            sqlx::query("INSERT INTO app.library_batch_cursor(wid,lane,after_id,next_at) VALUES($1,$2,$3,$4)
                ON CONFLICT(wid,lane) DO NOTHING")
                .bind(wid).bind(lane).bind(after).bind(due).execute(self.connection()).await
        } else {
            sqlx::query("UPDATE app.library_batch_cursor SET after_id=$3,next_at=$4 WHERE wid=$1 AND lane=$2 AND after_id=$5")
                .bind(wid).bind(lane).bind(after).bind(due).bind(expected).execute(self.connection()).await
        }.map_err(db_error)?;
        if changed.rows_affected() != 1 {
            return Err(CoreError::Busy);
        }
        Ok(())
    }
    pub async fn library_idle(&mut self) -> Result<bool> {
        sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.tasks WHERE wid=$1 AND status='running' AND ended_at IS NULL)")
            .bind(self.context().wid()).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn library_draft(
        &mut self,
        c: &Chapter,
        bot: &str,
        at: i64,
    ) -> Result<Option<(i64, uuid::Uuid)>> {
        self.library_draft_checked(c, bot, at, None).await
    }
    pub async fn library_draft_guarded(
        &mut self,
        c: &Chapter,
        bot: &str,
        at: i64,
        settings_version: i64,
        privacy_epoch: i64,
    ) -> Result<Option<(i64, uuid::Uuid)>> {
        self.library_draft_checked(c, bot, at, Some((settings_version, privacy_epoch)))
            .await
    }
    async fn library_draft_checked(
        &mut self,
        c: &Chapter,
        bot: &str,
        at: i64,
        guard: Option<(i64, i64)>,
    ) -> Result<Option<(i64, uuid::Uuid)>> {
        let wid = self.context().wid();
        let previous=sqlx::query_as::<_,(String,i64,i64,bool,uuid::Uuid)>("SELECT fingerprint,failures,next_at,ciphertext IS NOT NULL,ticket FROM app.library_drafts WHERE wid=$1 AND chapter_id=$2 FOR UPDATE")
            .bind(wid).bind(&c.id).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some((f, n, next, ready, ticket)) = previous
            && f == c.fingerprint
        {
            if ready || n > 2 || next > at {
                return Ok(None);
            }
            if let Some((settings_version, privacy_epoch)) = guard {
                let updated = sqlx::query(
                    "UPDATE app.library_drafts SET settings_version=$4,check_privacy_epoch=$5
                     WHERE wid=$1 AND chapter_id=$2 AND ticket=$3 AND ciphertext IS NULL",
                )
                .bind(wid)
                .bind(&c.id)
                .bind(ticket)
                .bind(settings_version)
                .bind(privacy_epoch)
                .execute(self.connection())
                .await
                .map_err(draft_guard_error)?
                .rows_affected();
                if updated != 1 {
                    return Err(CoreError::Conflict);
                }
            }
            return Ok(Some((n, ticket)));
        }
        sqlx::query("DELETE FROM app.library_drafts WHERE wid=$1 AND chapter_id=$2")
            .bind(wid)
            .bind(&c.id)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let ticket = sqlx::query_scalar(
            "INSERT INTO app.library_drafts(wid,chapter_id,fingerprint,failures,next_at,settings_version,check_privacy_epoch)
             VALUES($1,$2,$3,0,$4,$5,$6) RETURNING ticket",
        )
        .bind(wid)
        .bind(&c.id)
        .bind(&c.fingerprint)
        .bind(at)
        .bind(guard.map(|g| g.0))
        .bind(guard.map(|g| g.1))
        .fetch_one(self.connection())
        .await
        .map_err(draft_guard_error)?;
        sqlx::query(
            "INSERT INTO app.library_inputs(wid,chapter_id,source) SELECT $1,$2,unnest($3::text[])",
        )
        .bind(wid)
        .bind(&c.id)
        .bind(dependencies(c, bot))
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(Some((0, ticket)))
    }
    pub async fn library_edition(
        &mut self,
        c: &Chapter,
        n: i64,
        ticket: uuid::Uuid,
        encrypted: Option<String>,
        at: i64,
    ) -> Result<()> {
        self.library_apply_edition(c, n, ticket, encrypted, at, None)
            .await
            .map(|_| ())
    }
    pub async fn library_apply_edition(
        &mut self,
        c: &Chapter,
        n: i64,
        ticket: uuid::Uuid,
        encrypted: Option<String>,
        at: i64,
        guard: Option<(i64, i64)>,
    ) -> Result<bool> {
        let (failures, due) = if encrypted.is_some() {
            (0, 0)
        } else {
            (
                n + 1,
                at + match n {
                    0 => 600000,
                    1 => 3600000,
                    _ => 0,
                },
            )
        };
        let changed = sqlx::query(
            "UPDATE app.library_drafts
             SET failures=$4,next_at=$5,ciphertext=$6,inflight='{}',review_cipher='',
                 settings_version=coalesce($9,settings_version),
                 check_privacy_epoch=coalesce($10,check_privacy_epoch)
             WHERE wid=$1 AND chapter_id=$2 AND fingerprint=$3 AND ciphertext IS NULL AND failures=$7 AND ticket=$8",
        )
        .bind(self.context().wid())
        .bind(&c.id)
        .bind(&c.fingerprint)
        .bind(failures)
        .bind(due)
        .bind(encrypted)
        .bind(n)
        .bind(ticket)
        .bind(guard.map(|g| g.0))
        .bind(guard.map(|g| g.1))
        .execute(self.connection())
        .await
        .map_err(draft_guard_error)?
        .rows_affected();
        Ok(changed == 1)
    }
    pub async fn library_folders(
        &mut self,
        folders: &[(String, String)],
        legacy: &(i64, String),
        at: i64,
    ) -> Result<Vec<Cursor>> {
        let wid = self.context().wid();
        let keys = folders.iter().map(|v| &v.0).collect::<Vec<_>>();
        sqlx::query("INSERT INTO app.matter_state(wid,project_key,covered_until,covered_turn,failures,next_at,retry_until,retry_turn)
        SELECT $1,unnest($2::text[]),$3,$4,0,0,0,'' ON CONFLICT DO NOTHING").bind(wid).bind(&keys).bind(legacy.0).bind(&legacy.1).execute(self.connection()).await.map_err(db_error)?;
        // A locked folder still reserves its own ordered lane. Do not wait
        // on it, and do not remove it from the lane and overtake it either.
        let rows=sqlx::query_as::<_,(String,i64,String,i64,String,i64,i64,Value,i64,bool)>(
            "WITH available AS (
                SELECT project_key FROM app.matter_state WHERE wid=$1 AND project_key=ANY($2)
                AND (next_at<=$3 OR inflight<>'{}') ORDER BY project_key LIMIT 32 FOR UPDATE SKIP LOCKED)
             SELECT m.project_key,covered_until,covered_turn,retry_until,retry_turn,failures,
                    coalesce(last_success,0),inflight,next_at,a.project_key IS NULL
             FROM app.matter_state m LEFT JOIN available a USING(project_key)
             WHERE m.wid=$1 AND m.project_key=ANY($2) AND (next_at<=$3 OR inflight<>'{}')
             ORDER BY coalesce(last_success,0),m.project_key LIMIT 32")
         .bind(wid).bind(keys).bind(at).fetch_all(self.connection()).await.map_err(db_error)?;
        let mut entries = rows
            .into_iter()
            .map(
                |(
                    key,
                    start,
                    first,
                    end,
                    last,
                    failures,
                    last_success,
                    raw,
                    next_at,
                    locked_out,
                )| {
                    let bot = folders
                        .iter()
                        .find(|v| v.0 == key)
                        .ok_or(CoreError::Invalid)?
                        .1
                        .clone();
                    let cursor = Cursor {
                        flight: flight(raw)?,
                        waiting: next_at > at || locked_out,
                        key,
                        bot,
                        last_success,
                        covered: (start, first),
                        retry: (end, last),
                        failures,
                        recoveries: 0,
                        limit: if failures >= 3 { 1 } else { 12 },
                    };
                    Ok((cursor, next_at, locked_out))
                },
            )
            .collect::<Result<Vec<_>>>()?;
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let digests = entries
            .iter()
            .map(|(c, _, _)| recovery_cursor_digest(&c.key, c.covered.0, &c.covered.1))
            .collect::<Vec<_>>();
        let counts: HashMap<String, i64> = sqlx::query_as(
            "SELECT cursor_digest, count(*)::bigint
             FROM app.library_recoveries
             WHERE wid = $1 AND kind = 'matters' AND cursor_digest = ANY($2)
             GROUP BY cursor_digest",
        )
        .bind(wid)
        .bind(&digests)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?
        .into_iter()
        .collect();
        let mut parked_reqs = Vec::new();
        let mut parked_attempts = Vec::new();
        let mut parked_authors = Vec::new();
        for ((c, next_at, locked_out), digest) in entries.iter_mut().zip(digests) {
            c.recoveries = counts.get(&digest).copied().unwrap_or(0);
            // Preserve the original cursor and lower the turn count on a retry.
            if c.flight.is_none() {
                c.limit = c.limit.min(12usize >> c.recoveries.clamp(0, 3));
            }
            if !*locked_out
                && *next_at == i64::MAX
                && let Some(f) = c.flight.as_ref()
                && f.unknown
                && f.is_local_readonly_matters()
                && let Some(binding) = f.binding.as_ref()
            {
                parked_reqs.push(f.key.clone());
                parked_attempts.push(f.started);
                parked_authors.push(binding.author.clone());
            }
        }
        if !parked_reqs.is_empty()
            && sqlx::query_scalar::<_, bool>(
                "SELECT to_regclass('app.memory_model_results') IS NOT NULL",
            )
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?
        {
            // Wake a parked local flight if a terminal model receipt already
            // arrived so `organize()` consumes it instead of re-planning.
            let settled: std::collections::HashSet<(String, i64)> =
                sqlx::query_as::<_, (String, i64)>(
                    "SELECT q.request, q.attempt
                     FROM unnest($2::text[], $3::bigint[], $4::text[]) k(request, attempt, author)
                     JOIN app.memory_model_results q
                       ON q.wid = $1 AND q.request = k.request
                      AND q.attempt = k.attempt AND q.author = k.author
                     WHERE q.status IN ('ready', 'failed', 'dropped')
                       AND NOT EXISTS (
                         SELECT FROM app.library_actions a
                         WHERE a.wid = $1 AND a.request_key = q.request AND a.started = q.attempt
                       )
                       AND NOT EXISTS (
                         SELECT FROM app.organizer_requests r
                         WHERE r.wid = $1 AND r.domain = 'library'
                           AND r.source_id = q.request AND r.version = q.attempt
                           AND r.status IN ('waiting', 'open', 'accepted')
                       )
                       AND NOT EXISTS (
                         SELECT FROM app.library_closed cl
                         WHERE cl.wid = $1 AND cl.request_key = q.request AND cl.kind <> 'index'
                       )",
                )
                .bind(wid)
                .bind(&parked_reqs)
                .bind(&parked_attempts)
                .bind(&parked_authors)
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?
                .into_iter()
                .collect();
            for (c, next_at, locked_out) in &mut entries {
                if !*locked_out
                    && *next_at == i64::MAX
                    && let Some(f) = c.flight.as_ref()
                    && settled.contains(&(f.key.clone(), f.started))
                {
                    c.waiting = false;
                }
            }
        }
        Ok(entries.into_iter().map(|(c, _, _)| c).collect())
    }
    pub async fn library_progress(
        &mut self,
        c: &Cursor,
        end: (i64, String),
        at: i64,
        failure: bool,
        errors: Option<String>,
    ) -> Result<()> {
        let wid = self.context().wid();
        let (next, n, retry, due, msg) = if failure && c.failures < 3 {
            (
                c.covered.clone(),
                c.failures + 1,
                end,
                at + [600000, 3600000, 21600000][c.failures as usize],
                Some("整理失败，等待重试".to_owned()),
            )
        } else {
            let more = c.failures >= 3 && c.retry != end;
            (
                end,
                if more { 3 } else { 0 },
                if more {
                    c.retry.clone()
                } else {
                    (0, String::new())
                },
                0,
                if failure {
                    Some("单轮重试失败，已跳过该轮".to_owned())
                } else {
                    errors
                },
            )
        };
        let n=sqlx::query("UPDATE app.matter_state SET inflight='{}',covered_until=$3,covered_turn=$4,failures=$5,retry_until=$6,retry_turn=$7,next_at=$8,last_error=$9,last_success=CASE WHEN $10 THEN last_success ELSE $11 END
         WHERE wid=$1 AND project_key=$2 AND (covered_until,covered_turn,failures)=($12,$13,$14)")
         .bind(wid).bind(&c.key).bind(next.0).bind(next.1).bind(n).bind(retry.0).bind(retry.1).bind(due).bind(msg).bind(failure).bind(at).bind(c.covered.0).bind(&c.covered.1).bind(c.failures).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n != 1 {
            return Err(stale());
        }
        Ok(())
    }
    /// Call only after the complete authorized D25 folder scan. Never
    /// advance coverage on disappearance. The draft trigger releases payloads.
    pub async fn library_release_missing_folders(&mut self, folders: &[String]) -> Result<bool> {
        let n = sqlx::query(
            "WITH retired AS (
            SELECT project_key FROM app.matter_state WHERE wid=$1 AND inflight<>'{}'
              AND NOT(project_key=ANY($2)) ORDER BY project_key LIMIT 64 FOR UPDATE SKIP LOCKED)
            UPDATE app.matter_state m SET inflight='{}',next_at=0,last_error=NULL
              FROM retired WHERE m.wid=$1 AND m.project_key=retired.project_key",
        )
        .bind(self.context().wid())
        .bind(folders)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(n.rows_affected() == 64)
    }
    pub async fn library_gc(&mut self, at: i64) -> Result<bool> {
        Ok(sqlx::query("DELETE FROM app.matter_lookups WHERE wid=$1 AND id IN (SELECT id FROM app.matter_lookups WHERE wid=$1 AND at<$2 ORDER BY at,id LIMIT 256)").bind(self.context().wid()).bind(at-90*86400000).execute(self.connection()).await.map_err(db_error)?.rows_affected()==256)
    }
    pub async fn library_record_lookup(
        &mut self,
        cipher: &WorkspaceCipher,
        input: &Value,
        at: i64,
        policy: &dyn Policy,
    ) -> Result<()> {
        let q = string(&input["query"]);
        let q = cipher.encrypt(if policy.looks_secret(q) { "" } else { q })?;
        sqlx::query("INSERT INTO app.matter_lookups(wid,id,at,session_key,project_key,kind,query,results_json,ms) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
            .bind(self.context().wid()).bind(uid()).bind(at).bind(string(&input["session"])).bind(string(&input["project"])).bind(string(&input["kind"])).bind(q).bind(json!(array(&input["results"])).to_string()).bind(input["ms"].as_i64().unwrap_or_default()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub fn matter_edit(
        inv: &Inventory,
        mem: &dyn MemoryWrite<Self>,
        batch: &Batch,
        v: &Value,
        old: Option<&Page>,
        data: Value,
    ) -> Result<Option<MatterEdit>> {
        let mut key = batch.project.clone();
        if let Some(p) = old {
            let b = inv
                .books
                .iter()
                .find(|b| {
                    b.pages
                        .iter()
                        .any(|q| q.id == p.id && q.version == p.version)
                })
                .ok_or_else(stale)?;
            key = b.project_key.clone().ok_or_else(stale)?;
            let meta = p.matter.as_ref().unwrap_or(&Value::Null);
            if data["content"] == p.content
                && data["title"] == p.title
                && data["summary"] == p.summary
                && ["aliases", "open", "ongoing"]
                    .iter()
                    .all(|k| data["meta"][*k] == meta[*k])
            {
                return Ok(None);
            }
        } else if key.is_empty() {
            key = core_domain::domains::library::projects::named(inv, string(&v["project"]), mem)
                .map(|v| v.0)
                .unwrap_or_else(|| "日常".into())
        }

        Ok(Some(MatterEdit {
            original: old.map(|p| PageRef::new(p, &key, false)),
            key,
            data,
        }))
    }
    async fn library_execute_edit(
        &mut self,
        mem: &dyn MemoryWrite<Self>,
        inv: &mut Inventory,
        edit: MatterEdit,
        at: i64,
    ) -> Result<Book> {
        let MatterEdit {
            key,
            original,
            data,
        } = edit;
        self.library_load_project(mem, inv, &key).await?;
        let old = match original {
            Some(r) => Some(
                core_domain::domains::library::projects::existing(inv, &key)
                    .filter(|b| core_domain::domains::library::projects::visible(inv, b))
                    .and_then(|b| b.pages.iter().find(|p| r.matches(p, &key)))
                    .ok_or_else(stale)?,
            ),
            None => None,
        };
        self.write_matter(inv, mem, &key, old, data, ("nexagent-matters", at))
            .await
            .map(|(_, book)| book)
    }
    /// Simulate the whole answer on isolated book copies before any writes.
    /// Enforce the same names, versions and duplicate checks beyond slice 1.
    pub async fn library_preflight_edits(
        &mut self,
        mem: &dyn MemoryWrite<Self>,
        inv: &Inventory,
        edits: &[MatterEdit],
        at: i64,
    ) -> Result<Option<usize>> {
        let mut drafts = HashMap::<&str, Book>::new();
        for (i, edit) in edits.iter().enumerate() {
            if self.batch_full() {
                return Err(CoreError::Busy);
            }
            let key = edit.key.as_str();
            let result: Result<()> = async {
                let book = match drafts.entry(key) {
                    std::collections::hash_map::Entry::Occupied(b) => b.into_mut(),
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        let book = match core_domain::domains::library::projects::existing(inv, key)
                        {
                            Some(b) if inv.source.hidden_books.contains(&b.id) => {
                                return Err(stale());
                            }
                            Some(b) => b.clone(),
                            None if self.library_retired(key).await? => return Err(stale()),
                            None => Self::new_project(inv, key, key, mem, at)?,
                        };
                        slot.insert(book)
                    }
                };
                let old = edit
                    .original
                    .as_ref()
                    .map(|r| {
                        book.pages
                            .iter()
                            .find(|p| r.matches(p, key))
                            .cloned()
                            .ok_or_else(stale)
                    })
                    .transpose()?;
                Self::plan_matter(
                    inv,
                    mem,
                    book,
                    old.as_ref(),
                    &mut edit.data.clone(),
                    ("nexagent-matters", at),
                )?;
                Ok(())
            }
            .await;
            match result {
                Ok(()) => {}
                Err(
                    CoreError::Legacy {
                        status: 400 | 404 | 409 | 422,
                        ..
                    }
                    | CoreError::Conflict
                    | CoreError::NotFound
                    | CoreError::Invalid
                    | CoreError::TooLarge,
                ) => return Ok(Some(i)),
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }
    /// A rejected D22 item rolls back to its savepoint. Restore only the
    /// affected in-memory books before validating the next item in the task.
    pub async fn library_accept_edits(
        &mut self,
        mem: &dyn MemoryWrite<Self>,
        inv: &mut Inventory,
        edits: &[MatterEdit],
        at: i64,
    ) -> Result<Vec<PageOutcome>> {
        let keys = edits
            .iter()
            .take(WRITE_BATCH)
            .map(|e| e.key.as_str())
            .collect::<std::collections::HashSet<_>>();
        let before = inv
            .books
            .iter()
            .enumerate()
            .filter(|(_, b)| b.project_key.as_deref().is_some_and(|k| keys.contains(k)))
            .map(|(i, b)| (i, b.clone()))
            .collect::<Vec<_>>();
        let length = inv.books.len();
        let unloaded = inv.unloaded_projects.clone();
        let outcomes = self.library_apply_edits(mem, inv, edits, at).await?;
        if outcomes.contains(&PageOutcome::Rejected) {
            inv.books.truncate(length);
            for (i, b) in before {
                inv.books[i] = b;
            }
            inv.unloaded_projects = unloaded;
        }
        Ok(outcomes)
    }
    pub async fn library_apply_edits(
        &mut self,
        mem: &dyn MemoryWrite<Self>,
        inv: &mut Inventory,
        edits: &[MatterEdit],
        at: i64,
    ) -> Result<Vec<PageOutcome>> {
        let mut outcomes = Vec::new();
        for edit in edits.iter().take(WRITE_BATCH) {
            if self.batch_full() {
                break;
            }
            self.begin_item().await?;
            let result = self.library_execute_edit(mem, inv, edit.clone(), at).await;
            outcomes.push(match self.end_item(result).await? {
                Ok(book) => {
                    replace_book(inv, book);
                    PageOutcome::Applied
                }
                Err(error) => PageOutcome::failure(error)?,
            });
        }
        Ok(outcomes)
    }
    pub async fn library_apply_matters(
        &mut self,
        mem: &dyn MemoryWrite<Self>,
        inv: &mut Inventory,
        batch: &Batch,
        available: &HashMap<String, (Page, bool)>,
        changes: &[&Value],
        at: i64,
    ) -> Result<Vec<PageOutcome>> {
        if changes.len() > WRITE_BATCH {
            return Err(CoreError::Invalid);
        }
        // One outcome per attempted page. The suffix remains unvisited.
        let mut outcomes = Vec::new();
        for &v in changes {
            if self.batch_full() {
                break;
            }
            self.begin_item().await?;
            let result: Result<Option<Book>> = async {
                // The version lookup can itself time out. Keep it inside
                // the same item as validation and the corresponding write.
                let mut protected = HashMap::new();
                let slug = slug(string(&v["slug"]), "item");
                if !(batch.project.is_empty() && v["action"] == "create")
                    && let Some((page, numbered)) = available.get(&slug)
                {
                    protected.insert(slug, (self.library_protected(mem, page).await?, *numbered));
                }
                let (old, data) = matters::check(v, batch, &protected, mem)?;
                let Some(edit) = Self::matter_edit(inv, mem, batch, v, old, data)? else {
                    return Ok(None);
                };
                let book = self.library_execute_edit(mem, inv, edit, at).await?;
                Ok(Some(book))
            }
            .await;
            outcomes.push(match self.end_item(result).await? {
                Ok(book) => {
                    if let Some(book) = book {
                        replace_book(inv, book);
                    }
                    PageOutcome::Applied
                }
                Err(error) => PageOutcome::failure(error)?,
            });
        }
        Ok(outcomes)
    }
}

pub(super) fn flight(raw: Value) -> Result<Option<Flight>> {
    if raw == json!({}) {
        Ok(None)
    } else {
        serde_json::from_value(raw)
            .map(Some)
            .map_err(|_| CoreError::Internal)
    }
}

/// Only normalized business state, never the assistant's JSON, quotes or edits.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct MatterEdit {
    key: String,
    original: Option<PageRef>,
    data: Value,
}

pub struct Sorting {
    pub flight: Option<Flight>,
    pub since: i64,
    pub failures: i64,
    pub cursor: String,
    pub finished: bool,
    pub due: bool,
}
impl PgWrite {
    pub async fn library_sorting(&mut self, at: i64) -> Result<Option<Sorting>> {
        let deferred=sqlx::query_scalar::<_,Value>("SELECT inflight FROM app.library_sort_wait WHERE wid=$1 AND next_at<=$2 ORDER BY next_at,range_key LIMIT 1 FOR UPDATE SKIP LOCKED")
            .bind(self.context().wid()).bind(at).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some(raw) = deferred {
            let f = flight(raw)?.ok_or(CoreError::Internal)?;
            return Ok(Some(Sorting {
                since: f.end.0,
                failures: 0,
                cursor: String::new(),
                finished: false,
                due: true,
                flight: Some(f),
            }));
        }
        let row=sqlx::query_as::<_,(i64,i64,String,bool,bool,Value)>("SELECT since,failures,page_cursor,done_at IS NOT NULL,next_at<=$2,inflight FROM app.matter_sorting WHERE wid=$1 AND id=1 FOR UPDATE SKIP LOCKED").bind(self.context().wid()).bind(at).fetch_optional(self.connection()).await.map_err(db_error)?;
        row.map(|(since, failures, cursor, finished, due, raw)| {
            Ok(Sorting {
                flight: flight(raw)?,
                since,
                failures,
                cursor,
                finished,
                due,
            })
        })
        .transpose()
    }
    pub async fn library_sorted(
        &mut self,
        cursor: &str,
        failures: i64,
        done: bool,
        at: i64,
    ) -> Result<()> {
        let next = match failures {
            1 => at + 600000,
            2 => at + 3600000,
            3 => at + 21600000,
            _ => 0,
        };
        sqlx::query("UPDATE app.matter_sorting SET inflight='{}',page_cursor=$2,failures=$3,next_at=$4,done_at=$5 WHERE wid=$1 AND id=1")
          .bind(self.context().wid()).bind(cursor).bind(failures).bind(next).bind(done.then_some(at)).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn library_retired(&mut self, key: &str) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.kb_books WHERE wid=$1 AND project_key=$2 AND status='deleted')").bind(self.context().wid()).bind(key).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn library_retire_folder(&mut self, key: &str) -> Result<()> {
        sqlx::query("UPDATE app.kb_books SET slug='retired-'||id,project_key=NULL WHERE wid=$1 AND project_key=$2 AND status='deleted'").bind(self.context().wid()).bind(key).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn library_sort_move(
        &mut self,
        mem: &dyn MemoryWrite<Self>,
        inv: &mut Inventory,
        id: &str,
        target: &str,
        name: &str,
        at: i64,
    ) -> Result<PageOutcome> {
        let source = inv
            .books
            .iter()
            .find(|b| b.pages.iter().any(|p| p.id == id))
            .and_then(|b| b.project_key.clone());
        if let Some(source) = source {
            self.library_load_project(mem, inv, &source).await?;
        }
        self.library_load_project(mem, inv, target).await?;
        self.begin_item().await?;
        let result = async {
            let Some(from) = inv
                .books
                .iter()
                .find(|b| b.pages.iter().any(|p| p.id == id))
            else {
                return Ok(None);
            };
            if from.project_key.as_deref() == Some(target) {
                return Ok(None);
            }
            let mut to = self.project_book(inv, target, name, mem, at).await?;
            let source = self
                .move_pages(inv, mem, from, &mut to, &[id.into()], at)
                .await?;
            Ok(Some((source, to)))
        }
        .await;
        match self.end_item(result).await? {
            Ok(Some((source, target))) => {
                replace_book(inv, source);
                replace_book(inv, target);
                Ok(PageOutcome::Applied)
            }
            Ok(None) => Ok(PageOutcome::Rejected),
            Err(error) => PageOutcome::failure(error),
        }
    }
}

pub fn replace_book(inv: &mut Inventory, book: Book) {
    if let Some(i) = inv.books.iter().position(|b| b.id == book.id) {
        if book.pages.is_empty() {
            inv.books.remove(i);
        } else {
            inv.books[i] = book;
        }
    } else if !book.pages.is_empty() {
        inv.books.push(book);
    }
}
