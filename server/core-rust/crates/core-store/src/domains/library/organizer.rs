//! The D22 queue holds no business payload. Resolve a live attempt by
//! (workspace, assistant, digest, Core start time) in the caller's transaction.
use super::*;
use core_domain::domains::library::work::{Cursor, Flight, InputBinding};
use uuid::Uuid;

pub enum LibraryAttempt {
    Matters(Box<Cursor>),
    Group,
    Chapter {
        chapter: String,
        ticket: Uuid,
        failures: i64,
        review: bool,
    },
}

impl PgWrite {
    pub async fn library_bind_input(
        &mut self,
        f: &mut Flight,
        author: &str,
        digest: String,
        mut keys: Vec<String>,
    ) -> Result<()> {
        keys.push(format!("bot:{author}"));
        keys.extend(f.pages.iter().map(|p| format!("document:{}", p.id)));
        keys.extend(f.merge_books.keys().map(|id| format!("book:{id}")));
        for (i, id) in f.turn_ids.iter().enumerate() {
            // D25's key is (workspace, session, turn). Both IDs can
            // contain colons, so use the known turn suffix to split the ref.
            let session = f
                .turn_refs
                .get(i)
                .and_then(|r| r.strip_prefix("cli:"))
                .and_then(|r| r.strip_suffix(id.as_str()))
                .and_then(|r| r.strip_suffix(':'))
                .filter(|s| !s.is_empty());
            if let Some(session) = session {
                keys.push(format!("cli_session:{session}"));
                keys.push(format!("cli_turn:{}", json!([session, id])));
            } else {
                keys.push(format!("turn:{id}"));
            }
        }
        keys.sort_unstable();
        keys.dedup();
        let privacy = self.library_job_revision().await?.1;
        let versions = dependency_stamp(&keys, &self.library_dependency_versions(&keys).await?);
        f.binding = Some(InputBinding {
            author: author.into(),
            privacy,
            keys,
            versions,
            digest,
        });
        Ok(())
    }
}

impl<M: Send> PgTx<M> {
    /// Recheck the selected work on the write side. The read phase
    /// is advisory and may never be used on its own to release source text.
    pub async fn library_attempt(
        &mut self,
        bot: &str,
        key: &str,
        version: i64,
        digest: Option<&str>,
    ) -> Result<Option<(LibraryAttempt, Flight)>> {
        self.bound_attempt(bot, key, version, digest, true).await
    }
    pub async fn library_model_attempt(
        &mut self,
        bot: &str,
        key: &str,
        version: i64,
    ) -> Result<Option<(LibraryAttempt, Flight)>> {
        if !matches!(self.context().principal(),core_domain::access::Principal::Job(name) if name=="workspace")
        {
            return Err(CoreError::Forbidden);
        }
        self.bound_attempt(bot, key, version, None, false).await
    }
    async fn bound_attempt(
        &mut self,
        bot: &str,
        key: &str,
        version: i64,
        digest: Option<&str>,
        external: bool,
    ) -> Result<Option<(LibraryAttempt, Flight)>> {
        let wid = self.context().wid();
        const ATTEMPTS: &str = "WITH attempts AS (
             SELECT 'matters' AS kind,inflight,jsonb_build_array(project_key,covered_until,covered_turn,failures) AS keys
                FROM app.matter_state WHERE wid=$1 AND inflight<>'{}' AND inflight->>'key'=$2
             UNION ALL SELECT 'chapter',inflight,jsonb_build_array(chapter_id,ticket,failures,review_cipher<>'')
                FROM app.library_drafts WHERE wid=$1 AND inflight<>'{}' AND inflight->>'key'=$2 AND ciphertext IS NULL
             UNION ALL SELECT 'group',inflight,NULL FROM app.matter_sorting WHERE wid=$1 AND inflight->>'key'=$2
             UNION ALL SELECT 'group',inflight,NULL FROM app.library_sort_wait WHERE wid=$1 AND inflight->>'key'=$2)";
        // PostgreSQL resolves both sides of a UNION before applying a flag.
        // The external organizer also runs without the local model tables.
        let lookup = if external {
            "SELECT a.kind,a.inflight,coalesce(a.keys,'[]'),r.material_hash
             FROM attempts a JOIN app.organizer_requests r ON r.wid=$1 AND r.domain='library' AND r.source_id=$2
             WHERE r.version=$3 AND r.bot_id=$4 AND r.status IN ('open','waiting') AND (a.inflight->>'started')::bigint=$3"
        } else {
            "SELECT a.kind,a.inflight,coalesce(a.keys,'[]'),a.inflight->'binding'->>'digest'
             FROM attempts a JOIN app.memory_model_results q ON q.wid=$1 AND q.request=$2 AND q.attempt=$3 AND q.author=$4
             JOIN app.workspace_memory_settings s ON s.wid=q.wid AND s.id=1 AND s.enabled=1 AND q.config>=s.accept_from
             WHERE q.status IN ('queued','sending') AND (a.inflight->>'started')::bigint=$3
               AND a.inflight->'binding'->>'author'=$4"
        };
        let sql = format!("{ATTEMPTS} {lookup}");
        let row: Option<(String, Value, Value, String)> = sqlx::query_as(&sql)
            .bind(wid)
            .bind(key)
            .bind(version)
            .bind(bot)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        let Some((kind, raw, keys, hash)) = row else {
            return Ok(None);
        };
        let Some(f) = jobs::flight(raw)? else {
            return Ok(None);
        };
        let Some(bind) = &f.binding else {
            return Ok(None);
        };
        if f.external != external
            || f.prepared
            || bind.digest != hash
            || digest.is_some_and(|d| d != hash)
            || self.library_job_revision().await?.1 != bind.privacy
            || dependency_stamp(
                &bind.keys,
                &self.library_dependency_versions(&bind.keys).await?,
            ) != bind.versions
            || !self.library_sources_not_forgotten(&bind.keys).await?
        {
            return Ok(None);
        }
        let kind = match kind.as_str() {
            "matters" => {
                let (key, at, turn, failures): (String, i64, String, i64) =
                    serde_json::from_value(keys).map_err(|_| CoreError::Internal)?;
                LibraryAttempt::Matters(Box::new(Cursor {
                    key,
                    bot: bind.author.clone(),
                    covered: (at, turn),
                    retry: f.end.clone(),
                    failures,
                    limit: if failures >= 3 { 1 } else { 12 },
                    ..Default::default()
                }))
            }
            "chapter" => {
                let (chapter, ticket, failures, review) =
                    serde_json::from_value(keys).map_err(|_| CoreError::Internal)?;
                LibraryAttempt::Chapter {
                    chapter,
                    ticket,
                    failures,
                    review,
                }
            }
            _ => LibraryAttempt::Group,
        };
        Ok(Some((kind, f)))
    }
    pub async fn library_review_input(&mut self, id: &str, ticket: Uuid) -> Result<String> {
        sqlx::query_scalar("SELECT review_cipher FROM app.library_drafts WHERE wid=$1 AND chapter_id=$2 AND ticket=$3")
            .bind(self.context().wid()).bind(id).bind(ticket).fetch_one(self.connection()).await.map_err(db_error)
    }
}
impl PgWrite {
    pub async fn library_review_candidate(
        &mut self,
        chapter: &str,
        ticket: Uuid,
        ciphertext: &str,
    ) -> Result<()> {
        self.library_review_candidate_guarded(chapter, ticket, ciphertext, None)
            .await
    }
    pub async fn library_review_candidate_guarded(
        &mut self,
        chapter: &str,
        ticket: Uuid,
        ciphertext: &str,
        guard: Option<(i64, i64)>,
    ) -> Result<()> {
        let n = sqlx::query(
            "UPDATE app.library_drafts
             SET review_cipher=$4,inflight='{}',next_at=0,
                 settings_version=coalesce($5,settings_version),
                 check_privacy_epoch=coalesce($6,check_privacy_epoch)
             WHERE wid=$1 AND chapter_id=$2 AND ticket=$3 AND ciphertext IS NULL AND review_cipher=''",
        )
        .bind(self.context().wid())
        .bind(chapter)
        .bind(ticket)
        .bind(ciphertext)
        .bind(guard.map(|g| g.0))
        .bind(guard.map(|g| g.1))
        .execute(self.connection())
        .await
        .map_err(draft_guard_error)?;
        if n.rows_affected() != 1 {
            return Err(CoreError::Conflict);
        }
        self.notify_on_commit("library.drafts");
        Ok(())
    }
    pub async fn library_stage_actions(
        &mut self,
        f: &Flight,
        encrypted: &str,
        documents: &[String],
    ) -> Result<()> {
        let turns = if f.turn_refs.is_empty() {
            &f.turn_ids
        } else {
            &f.turn_refs
        };
        sqlx::query("INSERT INTO app.library_actions(wid,request_key,started,actions,documents,turns) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(self.context().wid()).bind(&f.key).bind(f.started).bind(encrypted).bind(documents).bind(turns)
            .execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn library_actions(&mut self, f: &Flight) -> Result<Option<String>> {
        sqlx::query_scalar("SELECT actions FROM app.library_actions WHERE wid=$1 AND request_key=$2 AND started=$3")
            .bind(self.context().wid()).bind(&f.key).bind(f.started).fetch_optional(self.connection()).await.map_err(db_error)
    }
    pub async fn library_action_time(&mut self) -> Result<i64> {
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
}
