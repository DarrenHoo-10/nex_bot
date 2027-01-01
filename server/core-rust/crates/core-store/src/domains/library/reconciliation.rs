use super::*;
use core_domain::domains::{external_bots::organizer::Receipt, library::work::organizer_source};
use core_domain::{
    domains::library::work::{
        Answer, Flight, Organizer, UNKNOWN_TIMEOUT_MS, UnknownRecovery, recovery_cursor_digest,
        unknown_recovery_backoff,
    },
    legacy_digest::hash,
};
use uuid::Uuid;

impl PgWrite {
    /// Polling never passes a prompt to the adapter. Isolate lookup errors
    /// so an unreachable adapter cannot roll back unrelated folders' work.
    pub async fn library_receipt(&mut self, w: &dyn Organizer<Self>, f: &Flight) -> Result<Answer> {
        self.begin_item().await?;
        let result = w.receipt_for(self, f).await;
        match self.end_item(result).await? {
            Ok(Answer::Unavailable) => Ok(Answer::Pending),
            Ok(answer) => Ok(answer),
            Err(e @ (CoreError::Unauthorized | CoreError::Forbidden)) => Err(e),
            Err(_) => Ok(Answer::Pending),
        }
    }

    pub async fn library_rejected(&mut self, f: &Flight, kind: &str, at: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO app.library_rejections(wid,request_key,started_at,kind,reason,rejected_at)
            VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
        )
        .bind(self.context().wid())
        .bind(&f.key)
        .bind(f.started)
        .bind(kind)
        .bind(if kind == "merge" {
            "merge_rejected"
        } else {
            "invalid_result"
        })
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        // D22 owns personal organizer receipts. A standalone library
        // installation has no D27 queue, so it must not require that table.
        if !f.external && sqlx::query_scalar::<_,bool>(
            "SELECT to_regclass('app.knowledge_attempts') IS NOT NULL",
        ).fetch_one(self.connection()).await.map_err(db_error)? {
            // A business rejection never changes measured provider usage.
            sqlx::query("UPDATE app.knowledge_attempts SET status='failed',finished_at=$3
                WHERE wid=app.current_wid() AND lane='library' AND source_id=$1 AND source_version=$2 AND status='completed'")
                .bind(&f.key).bind(f.started).bind(at).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }

    pub async fn library_reject_draft(&mut self, chapter: &str, ticket: Uuid) -> Result<()> {
        self.library_reject_draft_guarded(chapter, ticket, None)
            .await
            .map(|_| ())
    }
    pub async fn library_reject_draft_guarded(
        &mut self,
        chapter: &str,
        ticket: Uuid,
        guard: Option<(i64, i64)>,
    ) -> Result<bool> {
        let changed = sqlx::query(
            "UPDATE app.library_drafts
             SET failures=3,inflight='{}',review_cipher='',next_at=0,
                 settings_version=coalesce($4,settings_version),
                 check_privacy_epoch=coalesce($5,check_privacy_epoch)
             WHERE wid=$1 AND chapter_id=$2 AND ticket=$3 AND ciphertext IS NULL",
        )
        .bind(self.context().wid())
        .bind(chapter)
        .bind(ticket)
        .bind(guard.map(|g| g.0))
        .bind(guard.map(|g| g.1))
        .execute(self.connection())
        .await
        .map_err(draft_guard_error)?
        .rows_affected();
        Ok(changed == 1)
    }

    pub async fn library_drop_draft(&mut self, chapter: &str, ticket: Uuid, at: i64) -> Result<()> {
        sqlx::query(
            "UPDATE app.library_drafts SET inflight='{}',review_cipher='',next_at=$4
            WHERE wid=$1 AND chapter_id=$2 AND ticket=$3 AND ciphertext IS NULL",
        )
        .bind(self.context().wid())
        .bind(chapter)
        .bind(ticket)
        .bind(at + 15000)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    /// Leave the covered cursor intact. Rebuild from currently authorized
    /// inputs in a later pass, with a fresh attempt version.
    pub async fn library_drop_flight(&mut self, folder: &str, f: &Flight, at: i64) -> Result<()> {
        sqlx::query("UPDATE app.matter_state SET inflight='{}',next_at=$5,last_error=NULL
            WHERE wid=$1 AND project_key=$2 AND inflight->>'key'=$3 AND (inflight->>'started')::bigint=$4")
            .bind(self.context().wid()).bind(folder).bind(&f.key).bind(f.started).bind(at+15000)
            .execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }

    /// Bounded automatic recovery for local, non-external, side-effect-free
    /// matters flights that are legacy parked unknown (`next_at = i64::MAX`)
    /// or have reached the half-hour Core deadline while `memory_model_results`
    /// is stuck in `sending` or `unknown` with no reply.
    ///
    /// Must run before `library_folders` locks `app.matter_state` so the lock
    /// order (`memory_model_results` -> `matter_state`) matches `set_library_model`
    /// and cannot deadlock with late `ModelReceipt` commits. Uses no new
    /// pessimistic (`FOR UPDATE`) locks.
    pub async fn library_recover_unknown_matters(
        &mut self,
        folders: &[String],
        at: i64,
        limit: usize,
    ) -> Result<UnknownRecovery> {
        if folders.is_empty() || limit == 0 || self.batch_full() {
            return Ok(UnknownRecovery::default());
        }
        let has_model_results: bool =
            sqlx::query_scalar("SELECT to_regclass('app.memory_model_results') IS NOT NULL")
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
        if !has_model_results {
            return Ok(UnknownRecovery::default());
        }
        let wid = self.context().wid();
        let deadline = at.saturating_sub(UNKNOWN_TIMEOUT_MS);
        let candidates: Vec<(String, i64, String, i64, Value, i64)> = sqlx::query_as(
            "SELECT m.project_key, m.covered_until, m.covered_turn, m.failures, m.inflight, m.next_at
             FROM app.matter_state m
             JOIN app.memory_model_results q
               ON q.wid = m.wid
              AND q.request = m.inflight->>'key'
              AND q.attempt = (m.inflight->>'started')::bigint
              AND q.author = m.inflight->'binding'->>'author'
             WHERE m.wid = $1
               AND m.project_key = ANY($2)
               AND m.inflight <> '{}'
               AND coalesce(m.inflight->>'external', 'false') <> 'true'
               AND (
                 (m.next_at = 9223372036854775807 AND m.inflight->>'unknown' = 'true')
                 OR (m.next_at <= $3
                     AND (m.inflight->>'unknown' = 'true'
                          OR (m.inflight->>'started')::bigint <= $4))
               )
               AND q.status IN ('sending', 'unknown')
               AND NOT EXISTS (SELECT FROM app.knowledge_attempts x WHERE x.wid=q.wid AND x.lane='library'
                 AND x.source_id=q.request AND x.source_version=q.attempt
                 AND (x.status IN ('running','received') OR x.executor='muse'))
               AND q.reply IS NULL
               AND NOT EXISTS (
                 SELECT FROM app.library_actions a
                 WHERE a.wid = m.wid
                   AND a.request_key = m.inflight->>'key'
                   AND a.started = (m.inflight->>'started')::bigint
               )
               AND NOT EXISTS (
                 SELECT FROM app.organizer_requests r
                 WHERE r.wid = m.wid
                   AND r.domain = 'library'
                   AND r.source_id = m.inflight->>'key'
                   AND r.version = (m.inflight->>'started')::bigint
                   AND r.status IN ('waiting', 'open', 'accepted')
               )
               AND NOT EXISTS (
                 SELECT FROM app.library_closed cl
                 WHERE cl.wid = m.wid
                   AND cl.request_key = m.inflight->>'key'
                   AND cl.kind <> 'index'
               )
               AND NOT EXISTS (
                 SELECT FROM app.library_recoveries rec
                 WHERE rec.wid = m.wid
                   AND rec.request_key = m.inflight->>'key'
                   AND rec.started_at = (m.inflight->>'started')::bigint
               )
             ORDER BY coalesce(m.last_success, 0), m.project_key",
        )
        .bind(wid)
        .bind(folders)
        .bind(at)
        .bind(deadline)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        if candidates.is_empty() {
            return Ok(UnknownRecovery::default());
        }
        struct Candidate {
            folder: String,
            covered_until: i64,
            covered_turn: String,
            failures: i64,
            original: Value,
            next_at: i64,
            flight: Flight,
            author: String,
            cursor_digest: String,
        }
        let mut eligible = Vec::new();
        for (folder, covered_until, covered_turn, failures, raw, next_at) in candidates {
            let Some(flight) = jobs::flight(raw.clone())? else {
                continue;
            };
            if !flight.is_unknown_recoverable(next_at, at) {
                continue;
            }
            let Some(author) = flight
                .binding
                .as_ref()
                .map(|b| b.author.clone())
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let cursor_digest = recovery_cursor_digest(&folder, covered_until, &covered_turn);
            eligible.push(Candidate {
                folder,
                covered_until,
                covered_turn,
                failures,
                original: raw,
                next_at,
                flight,
                author,
                cursor_digest,
            });
        }
        if eligible.is_empty() {
            return Ok(UnknownRecovery::default());
        }
        let digests = eligible
            .iter()
            .map(|c| c.cursor_digest.clone())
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
        eligible.retain(|c| {
            let prior = counts.get(&c.cursor_digest).copied().unwrap_or(0);
            unknown_recovery_backoff(prior).is_some()
        });
        if eligible.is_empty() {
            return Ok(UnknownRecovery::default());
        }
        let mut recovered = 0usize;
        let mut more = eligible.len() > limit;
        for item in eligible.into_iter().take(limit) {
            if self.batch_full() {
                more = true;
                break;
            }
            self.begin_item().await?;
            let result: Result<bool> = async {
                let prior: i64 = sqlx::query_scalar(
                    "SELECT count(*)::bigint
                     FROM app.library_recoveries
                     WHERE wid = $1 AND kind = 'matters' AND cursor_digest = $2",
                )
                .bind(wid)
                .bind(&item.cursor_digest)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
                let Some(backoff) = unknown_recovery_backoff(prior) else {
                    return Ok(false);
                };
                // Update `memory_model_results` before `matter_state` to match
                // `set_library_model` and prevent AB-BA deadlocks with late receipts.
                let prior_status: Option<String> = sqlx::query_scalar(
                    "WITH target AS (
                       SELECT request, attempt, status
                       FROM app.memory_model_results
                       WHERE wid = $1 AND request = $2 AND attempt = $3 AND author = $4
                         AND status IN ('sending', 'unknown') AND reply IS NULL
                     ), dropped AS (
                       UPDATE app.memory_model_results q
                       SET status = 'dropped', reply = NULL
                       FROM target t
                       WHERE q.wid = $1 AND q.request = t.request AND q.attempt = t.attempt
                         AND q.author = $4 AND q.status = t.status AND q.reply IS NULL
                       RETURNING t.status
                     )
                     SELECT status FROM dropped",
                )
                .bind(wid)
                .bind(&item.flight.key)
                .bind(item.flight.started)
                .bind(&item.author)
                .fetch_optional(self.connection())
                .await
                .map_err(db_error)?;
                let Some(model_status) = prior_status else {
                    return Ok(false);
                };
                let audited = sqlx::query(
                    "INSERT INTO app.library_recoveries(
                       wid, request_key, started_at, cursor_digest, kind, model_status, recovered_at
                     ) VALUES ($1, $2, $3, $4, 'matters', $5, $6)
                     ON CONFLICT DO NOTHING",
                )
                .bind(wid)
                .bind(&item.flight.key)
                .bind(item.flight.started)
                .bind(&item.cursor_digest)
                .bind(&model_status)
                .bind(at)
                .execute(self.connection())
                .await
                .map_err(db_error)?
                .rows_affected();
                if audited != 1 {
                    return Err(CoreError::Conflict);
                }
                let next_at = at.saturating_add(backoff);
                let updated = sqlx::query(
                    "UPDATE app.matter_state
                     SET inflight = '{}', next_at = $8, last_error = '整理结果不明，等待重新规划'
                     WHERE wid = $1 AND project_key = $2
                       AND covered_until = $3 AND covered_turn = $4 AND failures = $5
                       AND inflight = $9::jsonb AND next_at = $10
                       AND NOT EXISTS (
                         SELECT FROM app.library_actions a
                         WHERE a.wid = $1 AND a.request_key = $6 AND a.started = $7
                       )
                       AND NOT EXISTS (
                         SELECT FROM app.organizer_requests r
                         WHERE r.wid = $1 AND r.domain = 'library'
                           AND r.source_id = $6 AND r.version = $7
                           AND r.status IN ('waiting', 'open', 'accepted')
                       )
                       AND NOT EXISTS (
                         SELECT FROM app.library_closed cl
                         WHERE cl.wid = $1 AND cl.request_key = $6 AND cl.kind <> 'index'
                       )",
                )
                .bind(wid)
                .bind(&item.folder)
                .bind(item.covered_until)
                .bind(&item.covered_turn)
                .bind(item.failures)
                .bind(&item.flight.key)
                .bind(item.flight.started)
                .bind(next_at)
                // Compare the complete original JSON, including partial-page
                // state and any fields added by a newer producer.
                .bind(&item.original)
                .bind(item.next_at)
                .execute(self.connection())
                .await
                .map_err(db_error)?
                .rows_affected();
                if updated != 1 {
                    return Err(CoreError::Conflict);
                }
                Ok(true)
            }
            .await;
            match self.end_item(result).await? {
                Ok(true) => recovered += 1,
                Ok(false) | Err(CoreError::Conflict) => {}
                Err(CoreError::Busy | CoreError::Timeout) => more = true,
                Err(error) => return Err(error),
            }
        }
        Ok(UnknownRecovery { recovered, more })
    }

    /// The cursor row is already locked. Save the request
    /// together with outbox acceptance or the last successfully applied slice.
    pub async fn library_save_flight(&mut self, folder: Option<&str>, f: &Flight) -> Result<()> {
        let wid = self.context().wid();
        let due = if f.unknown { i64::MAX } else { f.next_at };
        let result=if let Some(folder)=folder {
            sqlx::query("UPDATE app.matter_state SET inflight=$3,next_at=$4,last_error=$5 WHERE wid=$1 AND project_key=$2")
                .bind(wid).bind(folder).bind(json!(f)).bind(due).bind(f.unknown.then_some("整理结果待核实")).execute(self.connection()).await
        } else if !f.range_key.is_empty(){
            sqlx::query("INSERT INTO app.library_sort_wait(wid,range_key,inflight,next_at) VALUES($1,$2,$3,$4)
                ON CONFLICT(wid,range_key) DO UPDATE SET inflight=$3,next_at=$4")
                .bind(wid).bind(&f.range_key).bind(json!(f)).bind(due).execute(self.connection()).await
        }else{
            sqlx::query("UPDATE app.matter_sorting SET inflight=$2,next_at=$3 WHERE wid=$1 AND id=1")
                .bind(wid).bind(json!(f)).bind(due).execute(self.connection()).await
        }.map_err(db_error)?;
        if result.rows_affected() != 1 {
            return Err(stale());
        }
        Ok(())
    }

    /// Reserve the original IDs before advancing the main scan. A late
    /// receipt only finishes its own range and never rewinds that scan.
    pub async fn library_defer_sort(&mut self, f: &mut Flight, at: i64) -> Result<()> {
        if f.range_key.is_empty() && !f.pages.is_empty() {
            f.range_key = f.key.clone();
            // Install the new reference before retiring the main cursor.
            self.library_save_flight(None, f).await?;
            return self.library_sorted(&f.end.1, 0, false, at).await;
        }
        self.library_save_flight(None, f).await
    }
    pub async fn library_finish_sort(&mut self, f: &Flight, at: i64) -> Result<()> {
        if f.range_key.is_empty() {
            return self
                .library_sorted(&f.end.1, 0, f.end.1.is_empty(), at)
                .await;
        }
        let n = sqlx::query("DELETE FROM app.library_sort_wait WHERE wid=$1 AND range_key=$2")
            .bind(self.context().wid())
            .bind(&f.range_key)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        if n.rows_affected() != 1 {
            return Err(stale());
        }
        Ok(())
    }
    pub async fn library_reserved_pages(&mut self) -> Result<std::collections::HashSet<String>> {
        let ids = sqlx::query_scalar::<_, String>(
            "SELECT p->>'id' FROM app.library_sort_wait w
            CROSS JOIN LATERAL jsonb_array_elements(w.inflight->'pages') p WHERE wid=$1",
        )
        .bind(self.context().wid())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        Ok(ids.into_iter().collect())
    }

    pub async fn library_draft_flight(
        &mut self,
        id: &str,
        ticket: Uuid,
    ) -> Result<(Option<Flight>, String)> {
        let (raw,review)=sqlx::query_as::<_,(Value,String)>("SELECT inflight,review_cipher FROM app.library_drafts WHERE wid=$1 AND chapter_id=$2 AND ticket=$3 FOR UPDATE")
            .bind(self.context().wid()).bind(id).bind(ticket).fetch_one(self.connection()).await.map_err(db_error)?;
        Ok((jobs::flight(raw)?, review))
    }
    pub async fn library_wait_draft(
        &mut self,
        id: &str,
        ticket: Uuid,
        f: &Flight,
        review: &str,
    ) -> Result<()> {
        let n = sqlx::query(
            "UPDATE app.library_drafts SET inflight=$4,review_cipher=$5,next_at=$6
            WHERE wid=$1 AND chapter_id=$2 AND ticket=$3 AND ciphertext IS NULL",
        )
        .bind(self.context().wid())
        .bind(id)
        .bind(ticket)
        .bind(json!(f))
        .bind(review)
        .bind(f.next_at)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        if n.rows_affected() != 1 {
            return Err(stale());
        }
        Ok(())
    }

    /// Called by D15/D22 in the transaction that records a terminal result.
    /// This is a wake-up only, never authorization to resend or trust a reply.
    pub async fn library_reconciled(&mut self, key: &str) -> Result<bool> {
        self.library_reconciled_many(&[key]).await
    }
    /// An assistant change must reach accepted work even if it is parked.
    /// Keep the original confirmation clock and the immutable receipt.
    pub(crate) async fn library_wake_prepared(&mut self, bot: Option<&str>) -> Result<()> {
        for table in ["matter_state", "matter_sorting", "library_sort_wait"] {
            let sql = format!(
                "UPDATE app.{table} SET next_at=0 WHERE wid=$1 AND inflight->>'prepared'='true'
                 AND ($2::text IS NULL OR inflight->>'organizer'=$2)"
            );
            sqlx::query(&sql)
                .bind(self.context().wid())
                .bind(bot)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        }
        self.notify_on_commit("library.matters");
        Ok(())
    }

    /// The owner disabled the library. Removing the last reference also
    /// destroys the encrypted continuation via library_drop_actions.
    pub async fn library_discard_prepared(&mut self) -> Result<()> {
        for sql in [
            "UPDATE app.matter_state SET inflight='{}',next_at=0,last_error=NULL WHERE wid=$1 AND inflight->>'prepared'='true'",
            "UPDATE app.matter_sorting SET inflight='{}',next_at=0 WHERE wid=$1 AND inflight->>'prepared'='true'",
            "DELETE FROM app.library_sort_wait WHERE wid=$1 AND inflight->>'prepared'='true'",
        ] {
            sqlx::query(sql)
                .bind(self.context().wid())
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        }
        Ok(())
    }

    pub(crate) async fn library_reconciled_attempt(
        &mut self,
        key: &str,
        version: i64,
    ) -> Result<bool> {
        let wid = self.context().wid();
        let mut resumed = false;
        for q in [
            "UPDATE app.matter_state SET next_at=0 WHERE wid=$1 AND inflight<>'{}' AND inflight->>'key'=$2 AND (inflight->>'started')::bigint=$3",
            "UPDATE app.matter_sorting SET next_at=0 WHERE wid=$1 AND inflight<>'{}' AND inflight->>'key'=$2 AND (inflight->>'started')::bigint=$3",
            "UPDATE app.library_sort_wait SET next_at=0 WHERE wid=$1 AND inflight<>'{}' AND inflight->>'key'=$2 AND (inflight->>'started')::bigint=$3",
        ] {
            resumed |= sqlx::query(q)
                .bind(wid)
                .bind(key)
                .bind(version)
                .execute(self.connection())
                .await
                .map_err(db_error)?
                .rows_affected()
                > 0;
        }
        if resumed {
            self.notify_on_commit("library.matters");
        }
        let draft = sqlx::query(
            "UPDATE app.library_drafts SET next_at=0 WHERE wid=$1 AND inflight<>'{}' AND inflight->>'key'=$2 AND (inflight->>'started')::bigint=$3",
        )
        .bind(wid)
        .bind(key)
        .bind(version)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected()
            > 0;
        if draft {
            self.notify_on_commit("library.drafts");
        }
        Ok(resumed || draft)
    }

    pub(crate) async fn library_reconciled_many(&mut self, keys: &[&str]) -> Result<bool> {
        let wid = self.context().wid();
        let mut resumed = false;
        for q in [
            "UPDATE app.matter_state SET next_at=0 WHERE wid=$1 AND inflight<>'{}' AND inflight->>'key'=ANY($2)",
            "UPDATE app.matter_sorting SET next_at=0 WHERE wid=$1 AND inflight->>'key'=ANY($2)",
            "UPDATE app.library_sort_wait SET next_at=0 WHERE wid=$1 AND inflight->>'key'=ANY($2)",
        ] {
            resumed |= sqlx::query(q)
                .bind(wid)
                .bind(keys)
                .execute(self.connection())
                .await
                .map_err(db_error)?
                .rows_affected()
                > 0;
        }
        if resumed {
            self.notify_on_commit("library.matters");
        }
        let draft=sqlx::query("UPDATE app.library_drafts SET next_at=0 WHERE wid=$1 AND inflight<>'{}' AND inflight->>'key'=ANY($2)")
            .bind(wid).bind(keys).execute(self.connection()).await.map_err(db_error)?.rows_affected()>0;
        if draft {
            self.notify_on_commit("library.drafts");
        }
        Ok(resumed || draft)
    }
    /// Do not advance another cursor,
    /// undo committed slices, or let a late receipt revive a closed request.
    pub async fn library_close_unknown(
        &mut self,
        source: &Snapshot,
        key: &str,
        at: i64,
    ) -> Result<()> {
        owner(self.context(), source)?;
        let wid = self.context().wid();
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM app.library_closed WHERE wid=$1 AND request_key=$2 AND kind<>'index')",
        )
        .bind(wid)
        .bind(key)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?
        {
            return Ok(());
        }
        let row = self
            .library_unknown(source, at, Some(key))
            .await?
            .pop()
            .ok_or(CoreError::NotFound)?;
        let kind = string(&row["kind"]);
        let source_key =
            organizer_source(key, row["startedAt"].as_i64().ok_or(CoreError::Internal)?);
        if self.organizer_receipt(&source_key).await? == Some(Receipt::Pending) {
            self.organizer_cancel(Some(&source_key)).await?;
        }
        let sql=match kind {
            "matters"=>"UPDATE app.matter_state SET covered_until=(inflight#>>'{end,0}')::bigint,covered_turn=inflight#>>'{end,1}',
                failures=0,retry_until=0,retry_turn='',inflight='{}',next_at=0,last_error='结果不明，已关闭'
                WHERE wid=$1 AND inflight->>'key'=$2",
            "regroup" if row["detached"]==true=>"DELETE FROM app.library_sort_wait WHERE wid=$1 AND inflight->>'key'=$2",
            "regroup"=>"UPDATE app.matter_sorting SET page_cursor=inflight#>>'{end,1}',failures=0,inflight='{}',next_at=0,
                done_at=CASE WHEN inflight#>>'{end,1}'='' THEN (inflight->>'started')::bigint END WHERE wid=$1 AND inflight->>'key'=$2",
            "compose"|"review"=>"UPDATE app.library_drafts SET inflight='{}',review_cipher='',failures=3,next_at=0
                WHERE wid=$1 AND inflight->>'key'=$2",
            _=>return Err(CoreError::Internal)
        };
        let changed = sqlx::query(sql)
            .bind(wid)
            .bind(key)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        if changed.rows_affected() != 1 {
            return Err(stale());
        }
        sqlx::query("INSERT INTO app.library_closed(wid,request_key,kind,actor_digest,closed_at) VALUES($1,$2,$3,$4,$5)")
            .bind(wid).bind(key).bind(kind).bind(hash(&source.owner_user_id)).bind(at).execute(self.connection()).await.map_err(db_error)?;
        self.notify_on_commit(match kind {
            "compose" | "review" => "library.drafts",
            _ => "library.matters",
        });
        Ok(())
    }
}

impl<M: Send> PgTx<M> {
    /// Also expose expired requests whose source folder or bot vanished.
    /// No dependency on the scheduler, a model connection or decrypted text.
    pub async fn library_unknown(
        &mut self,
        source: &Snapshot,
        at: i64,
        key: Option<&str>,
    ) -> Result<Vec<Value>> {
        owner(self.context(), source)?;
        sqlx::query_scalar("SELECT jsonb_build_object('key',f->>'key','kind',kind,'startedAt',(f->>'started')::bigint,
             'detached',detached,'appliedOffset',(f->>'offset')::bigint-coalesce(jsonb_array_length(f->'retry_pages'),0),
             'pageCount',jsonb_array_length(f->'pages'))
             FROM (
              SELECT inflight AS f,'matters' AS kind,false AS detached FROM app.matter_state WHERE wid=$1 AND inflight<>'{}'
              UNION ALL SELECT inflight,'regroup',false FROM app.matter_sorting WHERE wid=$1 AND inflight<>'{}'
              UNION ALL SELECT inflight,'regroup',true FROM app.library_sort_wait WHERE wid=$1
              UNION ALL SELECT inflight,CASE WHEN review_cipher='' THEN 'compose' ELSE 'review' END,false
                FROM app.library_drafts WHERE wid=$1 AND inflight<>'{}'
             ) r WHERE (f->>'unknown'='true' OR
                (coalesce(f->>'confirmed_at',f->>'started')::bigint<=$2 AND
                 (f->>'external' IS DISTINCT FROM 'true' OR f->>'confirmed_at' IS NOT NULL
                   OR NOT EXISTS (SELECT FROM app.organizer_requests q
                     WHERE q.wid=$1 AND q.domain='library' AND q.source_id=f->>'key'
                     AND q.version=(f->>'started')::bigint AND q.status IN ('waiting','open')))))
             AND ($3::text IS NULL OR f->>'key'=$3) ORDER BY f->>'key'")
            .bind(self.context().wid()).bind(at.saturating_sub(1_800_000)).bind(key)
            .fetch_all(self.connection()).await.map_err(db_error)
    }
}
