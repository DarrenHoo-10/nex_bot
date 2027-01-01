use super::*;
mod scan;
use scan::{MAX_SCAN_PAGES, Scan};
use selection::Selection;

#[derive(PartialEq)]
struct State {
    settings: Value,
    cursor: i64,
    offset: i64,
    attempt: i64,
    version: i64,
    privacy: i64,
    import: Option<(String, i64, i64, i64)>,
    migrations: Value,
    organizer: Option<String>,
}

impl State {
    fn bounds(&self) -> (i64, i64, i64) {
        self.import.as_ref().map_or(
            (self.cursor, i64::MAX, self.offset),
            |(_, from, to, pos)| (from.saturating_sub(1), *to, *pos),
        )
    }
    fn import_id(&self) -> Option<&str> {
        self.import.as_ref().map(|s| s.0.as_str())
    }
}

enum Action {
    Organizer,
    Initialize,
    Review(Value),
    Retain {
        stamp: Vec<Value>,
        rows: Vec<Value>,
        skipped: Option<i64>,
    },
    Select(Selection, Vec<Value>),
    Checkpoint(Scan),
    Dedupe,
    Triaged,
    Complete(&'static str),
    Episode(EpisodePage),
    Idle,
}

/// Opaque and tied to one workspace. No caller-provided bodies, identifiers
/// or cursor bounds are accepted at the write boundary.
pub struct MemoryPlan {
    wid: Uuid,
    bot: String,
    state: State,
    action: Action,
    empty_review: Option<String>,
    pair: Option<DedupeWindow>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MemoryProgress {
    Idle,
    Moved,
    Busy,
    Retry,
    Continue,
    Scanned,
}

impl<M: Send> PgTx<M> {
    async fn schedule_state(&mut self, owner: &str, bot: &str) -> Result<Option<State>> {
        let settings = self.memory_settings(owner).await?;
        if settings["enabled"] != 1 {
            return Ok(None);
        }
        let current:Option<(i64,i64,i64,i64,Option<String>,i64)>=sqlx::query_as(
            "SELECT s.cursor_seq,s.cursor_offset,s.next_attempt,s.version,w.id,h.privacy_epoch
             FROM app.assistant_memory_settings s
             JOIN app.bots b ON b.wid=s.wid AND b.id=s.bot_id
             JOIN app.sync_head h ON h.wid=s.wid
             LEFT JOIN app.memory_work w ON w.wid=s.wid AND w.bot_id=s.bot_id
             WHERE s.wid=app.current_wid() AND s.bot_id=$1 AND b.owner_user_id=$2 AND b.status='active'
              AND s.enabled=1 AND s.next_attempt<=$3 AND (w.id IS NULL OR w.organizer IS NOT NULL)
              AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='bots' AND h.id=s.bot_id)")
            .bind(bot).bind(owner).bind(now()).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((cursor, offset, attempt, version, organizer, privacy)) = current else {
            return Ok(None);
        };
        let import = sqlx::query_as(
            r#"SELECT id,from_seq,to_seq,"offset" FROM app.assistant_memory_imports
            WHERE wid=app.current_wid() AND bot_id=$1 ORDER BY legacy_seq LIMIT 1"#,
        )
        .bind(bot)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let migrations = val!(
            self,
            "SELECT coalesce(jsonb_object_agg(name,to_jsonb(q)-'wid'),'{}')
            FROM app.assistant_memory_migrations q WHERE wid=app.current_wid() AND bot_id=$1
             AND name IN ('topics-v1','classes-v1','dedupe-v1')",
            bot
        );
        Ok(Some(State {
            settings,
            cursor,
            offset,
            attempt,
            version,
            privacy,
            import,
            migrations,
            organizer,
        }))
    }

    async fn next_action(
        &mut self,
        owner: &str,
        bot: &str,
        state: &State,
    ) -> Result<(Action, Option<String>)> {
        if state.organizer.is_some() {
            return Ok((Action::Organizer, None));
        }
        let topics = &state.migrations["topics-v1"];
        if topics.is_null() {
            return Ok((Action::Initialize, None));
        }
        let (mut items, empty) = self.review_sources(owner, bot, None).await?;
        if let Some(item) = items.pop() {
            return Ok((Action::Review(item), None));
        }
        let (start, end, offset) = state.bounds();
        let mut page = self
            .retention_page(bot, start, end, offset, state.import.is_some(), &[], false)
            .await?;
        if !page.is_empty() || state.import.is_some() {
            let stamp = stamps(&page);
            let (rows, skipped) = Self::fragments(start, offset, &[], &mut page)?;
            return Ok((
                Action::Retain {
                    stamp,
                    rows,
                    skipped,
                },
                empty,
            ));
        }

        let stage = if topics["state"] == "done"
            && state.migrations["classes-v1"]["state"] == "running"
        {
            Selection::Classes
        } else if topics["state"] == "done" && state.migrations["dedupe-v1"]["state"] == "running" {
            return Ok((Action::Dedupe, empty));
        } else if topics["state"] == "running"
            && topics["triaged_rowid"].as_i64() < topics["snapshot_rowid"].as_i64()
        {
            Selection::Migrate
        } else {
            Selection::Topics
        };
        Ok((
            self.scan_action(owner, bot, state, stage, MAX_SCAN_PAGES)
                .await?,
            empty,
        ))
    }
}

impl PgRead {
    pub async fn prepare_memory(&mut self, owner: &str, bot: &str) -> Result<Option<MemoryPlan>> {
        self.check_manager(owner)?;
        let Some(state) = self.schedule_state(owner, bot).await? else {
            return Ok(None);
        };
        let (action, empty_review) = self.next_action(owner, bot, &state).await?;
        let pair = if matches!(action, Action::Dedupe) {
            self.dedupe_window(owner, bot).await?
        } else {
            None
        };
        Ok(Some(MemoryPlan {
            wid: self.context().wid(),
            bot: bot.into(),
            state,
            action,
            empty_review,
            pair,
        }))
    }
}

enum Step {
    Done(MemoryProgress),
    Dispatch(Box<Work>),
}

impl PgWrite {
    pub async fn schedule_memory(
        &mut self,
        owner: &str,
        ports: &Ports,
        plan: MemoryPlan,
    ) -> Result<MemoryProgress> {
        self.check_manager(owner)?;
        if self.context().wid() != plan.wid {
            return Err(CoreError::Forbidden);
        }
        let bot = plan.bot.clone();
        let mut plan = plan;
        let pair = plan.pair.take();
        let result = self.submit_plan(owner, ports, plan, pair.as_ref()).await?;
        match result {
            Ok(progress) => Ok(progress),
            Err(error) => {
                self.begin_item().await?;
                let deferred = self.memory_job_failed(&bot, "schedule").await;
                if self.end_item(deferred).await?.is_err() {
                    eprintln!("memory.due: retry record deferred")
                }
                Ok(if matches!(error, CoreError::Busy | CoreError::Timeout) {
                    MemoryProgress::Busy
                } else {
                    MemoryProgress::Idle
                })
            }
        }
    }

    async fn submit_plan(
        &mut self,
        owner: &str,
        ports: &Ports,
        plan: MemoryPlan,
        proposal: Option<&DedupeWindow>,
    ) -> Result<Result<MemoryProgress>> {
        self.begin_item().await?;
        let result = match self.apply_plan(owner, ports, plan, proposal).await {
            Ok(Step::Dispatch(job)) => self.finish_dispatch(ports, *job).await?.map(|queued| {
                if queued {
                    MemoryProgress::Moved
                } else {
                    MemoryProgress::Idle
                }
            }),
            Ok(Step::Done(progress)) => self.end_item(Ok(progress)).await?,
            // Only retry a stale proposal before submission. A provider
            // conflict follows the same backoff as other definite failures.
            Err(CoreError::Conflict) => {
                let _ = self.end_item::<()>(Err(CoreError::Conflict)).await?;
                Ok(MemoryProgress::Retry)
            }
            Err(error) => self.end_item(Err(error)).await?,
        };
        Ok(result)
    }

    // Fixtures may have uncommitted changes. Exercise the same validation
    // and conditional writes against their transaction-local snapshot.
    #[cfg(test)]
    pub(super) async fn schedule_item(
        &mut self,
        owner: &str,
        bot: &str,
        ports: &Ports,
        proposal: Option<&DedupeWindow>,
    ) -> Result<Result<bool>> {
        self.route_reviews(owner, None).await?;
        for _ in 0..6 {
            let Some(state) = self.schedule_state(owner, bot).await? else {
                return Ok(Ok(false));
            };
            let (action, empty_review) = self.next_action(owner, bot, &state).await?;
            let plan = MemoryPlan {
                wid: self.context().wid(),
                bot: bot.to_owned(),
                state,
                action,
                empty_review,
                pair: None,
            };
            match self.submit_plan(owner, ports, plan, proposal).await? {
                Ok(MemoryProgress::Continue) => continue,
                result => {
                    return Ok(result
                        .map(|p| matches!(p, MemoryProgress::Moved | MemoryProgress::Scanned)));
                }
            }
        }
        Ok(Ok(true))
    }

    async fn apply_plan(
        &mut self,
        owner: &str,
        ports: &Ports,
        plan: MemoryPlan,
        pair: Option<&DedupeWindow>,
    ) -> Result<Step> {
        use MemoryProgress::*;
        let MemoryPlan {
            bot,
            state,
            action,
            empty_review,
            ..
        } = plan;
        let bot = bot.as_str();
        if self.schedule_state(owner, bot).await?.as_ref() != Some(&state) {
            return Err(CoreError::Conflict);
        }
        if let Some(job) = empty_review {
            self.sweep_reviews(owner, Some(&job)).await?;
        }
        // A completed pass and its effect share the submission savepoint.
        // An orphan/terminal transition clears the cursor in move_migration.
        let consume = match &action {
            Action::Select(Selection::Orphans, _) => None,
            Action::Select(stage, _) => Some(stage.migration()),
            Action::Episode(_) | Action::Idle => Some("topics-v1"),
            _ => None,
        };
        if let Some(name) = consume
            && !state.migrations[name]["scan_progress"].is_null()
        {
            self.save_scan(bot, &state, name, None).await?;
        }
        let (kind, rows, episode) = match action {
            Action::Checkpoint(scan) => {
                if scan.resolve(self, owner, bot).await?.is_none() {
                    return Err(CoreError::Conflict);
                }
                self.save_scan(bot, &state, scan.migration(), Some(json!(scan)))
                    .await?;
                return Ok(Step::Done(Scanned));
            }
            Action::Organizer => {
                let Some(queue) = ports.organizer() else {
                    return Ok(Step::Done(Idle));
                };
                return Ok(match self.check_organizer(owner, bot, queue).await? {
                    organizer::Progress::Waiting => Step::Done(Idle),
                    organizer::Progress::Vacant => Step::Done(Retry),
                    organizer::Progress::Model(job) => Step::Dispatch(job),
                });
            }
            Action::Initialize => {
                self.migration_start(bot).await?;
                return Ok(Step::Done(Continue));
            }
            Action::Review(item) => {
                let (rows, _) = self.review_sources(owner, bot, Some(&item)).await?;
                if rows.first() != Some(&item) {
                    return Err(CoreError::Conflict);
                }
                ("message-deletion", rows, None)
            }
            Action::Retain {
                stamp,
                rows,
                skipped,
            } => {
                let (start, end, offset) = state.bounds();
                if self
                    .retention_page(bot, start, end, offset, state.import.is_some(), &[], true)
                    .await?
                    != stamp
                {
                    return Err(CoreError::Conflict);
                }
                if rows.is_empty() {
                    let changed = if let Some((key, from, to, pos)) = &state.import {
                        if let Some(seq) = skipped.filter(|s| *s < *to) {
                            exec!(
                                self,
                                r#"UPDATE app.assistant_memory_imports SET from_seq=$6,"offset"=0
                              WHERE wid=app.current_wid() AND bot_id=$1 AND id=$2 AND from_seq=$3 AND to_seq=$4 AND "offset"=$5"#,
                                bot,
                                key,
                                *from,
                                *to,
                                *pos,
                                seq.saturating_add(1)
                            )
                        } else {
                            exec!(
                                self,
                                r#"DELETE FROM app.assistant_memory_imports
                              WHERE wid=app.current_wid() AND bot_id=$1 AND id=$2 AND from_seq=$3 AND to_seq=$4 AND "offset"=$5"#,
                                bot,
                                key,
                                *from,
                                *to,
                                *pos
                            )
                        }
                    } else {
                        exec!(self,"UPDATE app.assistant_memory_settings SET cursor_seq=$4,cursor_offset=0
                          WHERE wid=app.current_wid() AND bot_id=$1 AND cursor_seq=$2 AND cursor_offset=$3 AND enabled=1
                          AND next_attempt=$5 AND version=$6 AND NOT EXISTS(SELECT FROM app.memory_work WHERE wid=app.current_wid() AND bot_id=$1)",
                          bot,start,offset,skipped.ok_or(CoreError::Internal)?,state.attempt,state.version)
                    };
                    if changed != 1 {
                        return Err(CoreError::Conflict);
                    }
                    return Ok(Step::Done(Moved));
                }
                ("retain", rows, None)
            }
            Action::Dedupe => {
                let Some(pair) = pair else {
                    return Err(CoreError::Conflict);
                };
                let Some((kind, rows)) = self.cleanup_next(owner, bot, Some(pair)).await? else {
                    return Ok(Step::Done(if pair.advanced() { Moved } else { Continue }));
                };
                (kind, rows, None)
            }
            Action::Select(stage, rows) => {
                let ids: Vec<_> = rows.iter().map(|v| string(v, "id").to_owned()).collect();
                if ids.is_empty() || self.selection(owner, bot, stage, &ids).await? != rows {
                    return Err(CoreError::Conflict);
                }
                if stage == Selection::Orphans {
                    let versions = rows
                        .iter()
                        .map(|row| row["version"].as_i64().ok_or(CoreError::Conflict))
                        .collect::<Result<Vec<_>>>()?;
                    self.retire_tree(&ids, Some(&versions)).await?;
                    self.move_migration(
                        bot,
                        &state,
                        "topics-v1",
                        "retired=retired+$4",
                        ids.len() as i64,
                    )
                    .await?;
                    return Ok(Step::Done(Continue));
                }
                // Only commit progress over the contiguous prefix actually dispatched.
                // Target records can provide context, but cannot form a topic by themselves.
                let mut rows = rows;
                let mut left = 11_000usize;
                let mut n = 0;
                for row in &rows {
                    let cost = tokens(&canonical(row)) + 2;
                    if n > 0 && cost > left {
                        break;
                    }
                    n += 1;
                    left = left.saturating_sub(cost);
                }
                if stage == Selection::Topics && rows[..n].iter().all(|r| r["target"] == true) {
                    let at = rows
                        .iter()
                        .position(|r| r["target"] != true)
                        .ok_or(CoreError::Conflict)?;
                    rows = vec![rows[at].clone()];
                } else {
                    rows.truncate(n);
                }
                (stage.kind(), rows, None)
            }
            Action::Triaged => {
                self.move_migration(
                    bot,
                    &state,
                    "topics-v1",
                    "triaged_rowid=$4",
                    state.migrations["topics-v1"]["snapshot_rowid"]
                        .as_i64()
                        .ok_or(CoreError::Internal)?,
                )
                .await?;
                return Ok(Step::Done(Continue));
            }
            Action::Complete(name) => {
                self.move_migration(bot, &state, name, "state='done',completed_at=$4", now())
                    .await?;
                return Ok(Step::Done(Continue));
            }
            Action::Episode(page) => {
                if !self.episode_matches(owner, bot, &page).await? {
                    return Err(CoreError::Conflict);
                }
                if page.rows.is_empty() {
                    let sql = if page.scanned >= page.through {
                        "DELETE FROM app.memory_episode_requests"
                    } else {
                        "UPDATE app.memory_episode_requests SET scan_seq=$5,fragment_seq=0,fragment_hash='',fragment_offset=0"
                    };
                    let sql=format!("{sql} WHERE wid=app.current_wid() AND conversation_id=$1 AND request_id::text=$2
                       AND scan_seq=$3 AND through_seq=$4 AND $5::bigint<=through_seq
                       AND fragment_seq=$6 AND fragment_offset=$7 AND fragment_hash=$8");
                    if exec!(
                        self,
                        &sql,
                        &page.conversation,
                        &page.request,
                        page.after,
                        page.through,
                        page.scanned,
                        page.part_seq,
                        page.offset,
                        &page.part_hash
                    ) != 1
                    {
                        return Err(CoreError::Conflict);
                    }
                    return Ok(Step::Done(Moved));
                }
                let digest = page.digest();
                ("episode", page.rows, Some((page.scanned, digest)))
            }
            Action::Idle => {
                if exec!(self,"UPDATE app.assistant_memory_settings SET next_attempt=$2 WHERE wid=app.current_wid()
                   AND bot_id=$1 AND enabled=1 AND cursor_seq=$3 AND cursor_offset=$4 AND next_attempt=$5 AND version=$6
                   AND NOT EXISTS(SELECT FROM app.memory_work WHERE wid=app.current_wid() AND bot_id=$1)",
                   bot,now()+5000,state.cursor,state.offset,state.attempt,state.version)!=1{return Err(CoreError::Conflict)}
                return Ok(Step::Done(Idle));
            }
        };
        let ids: Vec<_> = rows.iter().map(|v| string(v, "id").to_owned()).collect();
        let last = rows
            .last()
            .and_then(|v| v["seq"].as_i64())
            .unwrap_or(state.cursor);
        let input = Value::Array(rows);
        let (last, digest) = episode.unwrap_or_else(|| (last, hash(&canonical(&input))));
        let organizer = match state.settings["organizerBotId"].as_str() {
            Some(target)
                if organizer::external_kind(kind)
                    && self.memory_organizer_available(owner, target).await? =>
            {
                Some(target.to_owned())
            }
            _ => None,
        };
        let key = id();
        if exec!(self,"INSERT INTO app.memory_work(wid,id,bot_id,kind,source_ids,source_hash,config_version,import_id,last_seq,created_at,organizer,input_estimate)
            SELECT s.wid,$1,s.bot_id,$3,$4,$5,w.version,$7,$8,$9,$10,$17
            FROM app.assistant_memory_settings s JOIN app.bots b ON b.wid=s.wid AND b.id=s.bot_id
            JOIN app.workspace_memory_settings w ON w.wid=s.wid AND w.id=1 AND w.enabled=1 AND w.version=$6
            WHERE s.wid=app.current_wid() AND s.bot_id=$2 AND s.enabled=1 AND b.status='active' AND b.owner_user_id=$11
              AND s.cursor_seq=$12 AND s.cursor_offset=$13 AND s.next_attempt=$14 AND s.version=$15
              AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='bots' AND h.id IN ($2,$10))
              AND $16::jsonb IS NOT DISTINCT FROM (SELECT jsonb_build_array(i.id,i.from_seq,i.to_seq,i.\"offset\")
                   FROM app.assistant_memory_imports i WHERE i.wid=s.wid AND i.bot_id=s.bot_id ORDER BY i.legacy_seq LIMIT 1)
            ON CONFLICT(wid,bot_id) DO NOTHING",
            &key,bot,kind,&ids,digest,state.settings["version"].as_i64(),state.import_id(),
            last,now(),organizer.as_deref(),owner,state.cursor,state.offset,state.attempt,state.version,state.import.as_ref().map(|i|json!(i)),tokens(&canonical(&input)) as i64)!=1{return Err(CoreError::Conflict)}
        Ok(Step::Dispatch(Box::new(Work {
            id: key,
            bot: bot.into(),
            kind: kind.into(),
            organizer,
            settings: state.settings,
            input,
        })))
    }

    async fn save_scan(
        &mut self,
        bot: &str,
        state: &State,
        name: &str,
        progress: Option<Value>,
    ) -> Result<()> {
        // CAS also covers the previous continuation. Never clobber another
        // reader's page or rewind a migration on a stale retry.
        if exec!(
            self,
            "UPDATE app.assistant_memory_migrations q SET scan_progress=$4
            WHERE q.wid=app.current_wid() AND q.bot_id=$1 AND q.name=$2 AND (to_jsonb(q)-'wid')=$3
              AND NOT EXISTS(SELECT FROM app.memory_work WHERE wid=q.wid AND bot_id=q.bot_id)",
            bot,
            name,
            &state.migrations[name],
            progress
        ) != 1
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }

    async fn move_migration(
        &mut self,
        bot: &str,
        state: &State,
        name: &str,
        change: &str,
        value: i64,
    ) -> Result<()> {
        let sql=format!("UPDATE app.assistant_memory_migrations q SET {change},scan_progress=NULL
            WHERE wid=app.current_wid() AND bot_id=$1 AND name=$2 AND state='running' AND (to_jsonb(q)-'wid')=$3");
        if exec!(self, &sql, bot, name, &state.migrations[name], value) != 1 {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }

    pub async fn memory_visited(&mut self, owner: &str, bot: &str) -> Result<()> {
        self.check_manager(owner)?;
        exec!(
            self,
            "INSERT INTO app.memory_schedule_cursor(wid,after_bot) VALUES(app.current_wid(),$1)
            ON CONFLICT(wid) DO UPDATE SET after_bot=excluded.after_bot
            WHERE memory_schedule_cursor.after_bot<>excluded.after_bot",
            bot
        );
        Ok(())
    }
}
