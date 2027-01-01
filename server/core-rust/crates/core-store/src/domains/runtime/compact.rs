use super::*;

fn sanitize_reason(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let cleaned: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(64)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

impl<M: Send> crate::postgres::PgTx<M> {
    pub(crate) async fn rule_revision(&mut self, conv: &str) -> Result<i64> {
        Ok(val!(
            self,
            "SELECT coalesce(max(updated_at), 0)::bigint
             FROM app.conversation_note_items
             WHERE conversation_id=$1 AND kind='rule'",
            conv
        ))
    }
}

impl PgRead {
    pub async fn prepared(&mut self, conv: &str) -> Result<Option<PreparedHandover>> {
        type Row = (Value, Option<String>, Option<i64>, i64);
        let data: Option<Row> = get!(
            self,
            "SELECT jsonb_build_object(
               'firstEntry', h.first_entry,
               'lastEntry', h.last_entry,
               'startedAt', h.started_at,
               'endedAt', h.ended_at,
               'createdAt', h.created_at,
               'body', h.body,
               'historyThrough', p.history_through,
               'privacyEpoch', p.privacy_epoch,
               'branchHead', p.branch_head
             ),
             h.segments_json,
             h.rule_revision,
             h.created_at
             FROM app.conversation_handovers h
             JOIN app.runtime_handover_proof p USING(wid, conversation_id)
             WHERE h.conversation_id=$1
               AND p.privacy_epoch=(
                 SELECT privacy_epoch FROM app.session_checkpoint
                 WHERE conversation_id=$1 ORDER BY through DESC LIMIT 1
               )",
            conv
        );
        let Some((v, seg_json, saved_rule_rev, created_at)) = data else {
            return Ok(None);
        };
        let current_rule_rev = self.rule_revision(conv).await?;
        if saved_rule_rev.map_or(current_rule_rev > created_at, |rev| rev != current_rule_rev) {
            return Ok(None);
        }
        let mut prepared: PreparedHandover =
            serde_json::from_value(v).map_err(|_| CoreError::Invalid)?;
        prepared.segments = seg_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<SummarySegment>>(raw).ok())
            .unwrap_or_default();
        prepared.rule_revision = saved_rule_rev;
        Ok(Some(prepared))
    }

    pub async fn cache_telemetry(
        &mut self,
        conv: &str,
        model: &str,
        connection_id: Option<&str>,
    ) -> Result<CacheTelemetry> {
        // Without a confirmed active connection/route, NEVER mix cross-connection samples for
        // the same model name — treat cache state strictly as unknown (`known_samples = 0`).
        let Some(active_conn) = connection_id.filter(|s| !s.trim().is_empty()) else {
            return Ok(CacheTelemetry {
                model: model.to_owned(),
                connection_id: None,
                known_samples: 0,
                cache_hit_samples: 0,
                avg_cache_read_ratio: None,
                last_cache_read_tokens: None,
                last_input_tokens: None,
                last_answer_at: None,
                model_or_route_changed: false,
            });
        };
        type Row = (String, Option<String>, Option<i64>, i64, i64);
        let recent: Vec<Row> = rows!(
            self,
            "SELECT tr.model_id,
                    tr.model_connection_id,
                    m.cache_read,
                    greatest(
                      coalesce(m.input_tokens, 0),
                      coalesce(m.cache_read, 0) + coalesce(m.cache_write, 0)
                    )::bigint AS total_input,
                    coalesce(m.finished_at, m.created_at)::bigint AS finished_at
             FROM app.task_runs tr
             JOIN app.model_invocations m ON (m.wid, m.run_id) = (tr.wid, tr.id)
             WHERE tr.wid = app.current_wid()
               AND tr.conversation_id = $1
               AND m.purpose = 'answer'
               AND m.status = 'succeeded'
               AND m.usage_known = 1
             ORDER BY tr.started_at DESC, m.finished_at DESC NULLS LAST
             LIMIT 5",
            conv
        );
        let last_answer_at = recent.first().map(|r| r.4);
        let model_or_route_changed = recent
            .first()
            .is_some_and(|r| r.0 != model || r.1.as_deref() != Some(active_conn));
        let mut known_samples = 0u32;
        let mut cache_hit_samples = 0u32;
        let mut sum_cache_read = 0u64;
        let mut sum_input = 0u64;
        let mut last_cache_read_tokens = None;
        let mut last_input_tokens = None;
        for (row_model, row_conn, cache_read_opt, total_input, _) in &recent {
            // Require exact same model AND same connection route AND non-NULL reported `cache_read`.
            // Missing (`NULL`) `cache_read` is treated strictly as unknown, never coerced to 0%.
            if row_model != model || row_conn.as_deref() != Some(active_conn) {
                continue;
            }
            let Some(cache_read) = *cache_read_opt else {
                continue;
            };
            if *total_input <= 0 {
                continue;
            }
            let read_u = cache_read.max(0) as u64;
            let input_u = *total_input as u64;
            if known_samples == 0 {
                last_cache_read_tokens = Some(read_u);
                last_input_tokens = Some(input_u);
            }
            known_samples += 1;
            if read_u > 0 {
                cache_hit_samples += 1;
            }
            sum_cache_read = sum_cache_read.saturating_add(read_u);
            sum_input = sum_input.saturating_add(input_u);
        }
        let avg_cache_read_ratio = if known_samples > 0 && sum_input > 0 {
            Some((sum_cache_read as f64 / sum_input as f64).clamp(0.0, 1.0))
        } else {
            None
        };
        Ok(CacheTelemetry {
            model: model.to_owned(),
            connection_id: Some(active_conn.to_owned()),
            known_samples,
            cache_hit_samples,
            avg_cache_read_ratio,
            last_cache_read_tokens,
            last_input_tokens,
            last_answer_at,
            model_or_route_changed,
        })
    }

    pub async fn compaction_state(
        &mut self,
        conv: &str,
        runtime: Option<&str>,
        prepared: Option<&PreparedHandover>,
    ) -> Result<CompactionState> {
        self.compaction_state_for_model(conv, runtime, None, None, prepared)
            .await
    }

    pub async fn compaction_state_for_model(
        &mut self,
        conv: &str,
        runtime: Option<&str>,
        model: Option<&str>,
        connection_id: Option<&str>,
        prepared: Option<&PreparedHandover>,
    ) -> Result<CompactionState> {
        let last_checkpoint_id: Option<String> = get!(
            self,
            "SELECT id FROM app.context_checkpoints
             WHERE conversation_id=$1 ORDER BY created_at DESC, id DESC LIMIT 1",
            conv
        )
        .map(|(id,)| id);
        let cp_key = last_checkpoint_id.as_deref().unwrap_or("none");
        let target = shared_cooldown_target(conv, cp_key, "incremental");
        type CoolRow = (i64, i32, i64, i32, String);
        let cool: Option<CoolRow> = get!(
            self,
            "SELECT attempts, max_attempts, next_at, batch_scale_pct, last_error
             FROM app.compaction_failures
             WHERE conversation_id=$1 AND target=$2
             ORDER BY updated_at DESC LIMIT 1",
            conv,
            &target
        );
        let cooldown = if let Some((attempts, max_attempts, next_at, batch_scale_pct, err)) = cool {
            let max_att = max_attempts.max(1);
            let att = attempts.clamp(0, i64::from(u32::MAX)) as u32;
            Some(CompactionCooldown {
                checkpoint_id: cp_key.to_owned(),
                strategy: "incremental".into(),
                attempts: att,
                max_attempts: max_att as u32,
                next_at,
                batch_scale_pct: batch_scale_pct.clamp(25, 100) as u32,
                exhausted: attempts >= i64::from(max_att),
                last_error_class: (!err.is_empty()).then_some(err),
            })
        } else if let Some(rt) = runtime {
            // Backward compatibility with legacy pre-upgrade `range:` rows written without `conversation_id`.
            let legacy: Option<(i64, i64, String)> = get!(
                self,
                "SELECT attempts, next_at, last_error
                 FROM app.compaction_failures
                 WHERE runtime_id=$1 AND conversation_id IS NULL AND target LIKE 'range:%' AND next_at>$2
                 ORDER BY next_at DESC LIMIT 1",
                rt,
                now()
            );
            legacy.map(|(attempts, next_at, err)| {
                let att = attempts.clamp(1, i64::from(u32::MAX)) as u32;
                let max_att = COMPACTION_MAX_ATTEMPTS as u32;
                CompactionCooldown {
                    checkpoint_id: cp_key.to_owned(),
                    strategy: "incremental".into(),
                    attempts: att,
                    max_attempts: max_att,
                    next_at,
                    batch_scale_pct: compaction_batch_scale_pct(attempts) as u32,
                    exhausted: attempts >= 3 || attempts >= i64::from(COMPACTION_MAX_ATTEMPTS),
                    last_error_class: (!err.is_empty()).then_some(err),
                }
            })
        } else {
            None
        };
        let explicit_topic_boundary_entry: Option<String> = get!(
            self,
            "SELECT i.id FROM app.conversation_topic_marks m
             JOIN app.conversation_inputs i
               ON (i.wid, i.conversation_id, i.input_seq) = (m.wid, m.conversation_id, m.input_seq)
             JOIN app.session_event e
               ON (e.wid, e.conversation_id, e.event_id) = (i.wid, i.conversation_id, i.id)
             WHERE m.conversation_id=$1
             ORDER BY m.input_seq DESC LIMIT 1",
            conv
        )
        .map(|(id,)| id);
        let rule_revision = Some(self.rule_revision(conv).await?);
        let cache_telemetry = if let Some(m) = model.filter(|s| !s.is_empty()) {
            Some(self.cache_telemetry(conv, m, connection_id).await?)
        } else {
            None
        };
        Ok(CompactionState {
            last_checkpoint_id,
            prepared_first_entry: prepared.map(|p| p.first_entry.clone()),
            prepared_last_entry: prepared.map(|p| p.last_entry.clone()),
            prepared_body: prepared.map(|p| p.body.clone()),
            prepared_segments: prepared.map(|p| p.segments.clone()).unwrap_or_default(),
            rule_revision,
            cache_telemetry,
            cooldown,
            explicit_topic_boundary_entry,
        })
    }

    pub async fn blocked(&mut self, runtime: &str) -> Result<Vec<BlockedRange>> {
        let rows: Vec<(String, Option<String>, Option<String>)> = rows!(
            self,
            "SELECT target, checkpoint_id, strategy
             FROM app.compaction_failures
             WHERE runtime_id=$1 AND next_at>$2",
            runtime,
            now()
        );
        Ok(rows
            .into_iter()
            .filter_map(|(target, checkpoint_id, strategy)| {
                if let Some((first, last)) = target
                    .strip_prefix("range:")
                    .and_then(|rest| rest.split_once(".."))
                {
                    return Some(BlockedRange {
                        first_entry: first.into(),
                        last_entry: last.into(),
                    });
                }
                if target.starts_with("conv:") {
                    return Some(BlockedRange {
                        first_entry: checkpoint_id.unwrap_or_else(|| "none".into()),
                        last_entry: strategy.unwrap_or_else(|| "incremental".into()),
                    });
                }
                None
            })
            .collect())
    }
}
impl PgWrite {
    pub(super) async fn maintenance_target(
        &mut self,
        work: &mut Candidate,
        plan: &StartRun,
    ) -> Result<bool> {
        if matches!(work.reason, Some(MaintainReason::Budget)) {
            return Ok(true);
        }
        // Measure uncovered fresh tokens strictly after the latest activated handover/summary
        // OR the prepared handover's actual last_entry seq (not snapshot history_through).
        let (total, fresh, ended): (i64, i64, i64) = get!(
            self,
            "WITH cp AS (
                SELECT first_kept, through, privacy_epoch
                FROM app.session_checkpoint
                WHERE conversation_id=$1 ORDER BY through DESC LIMIT 1
             ),
             mark AS (
                SELECT greatest(
                    coalesce((SELECT max(seq) FROM app.session_event WHERE conversation_id=$1 AND kind IN ('handover','summary')), 0),
                    coalesce((
                        SELECT e.seq FROM app.conversation_handovers h
                        JOIN app.runtime_handover_proof p USING(wid, conversation_id)
                        JOIN app.session_event e
                          ON (e.wid, e.conversation_id, e.event_id) = (h.wid, h.conversation_id, h.last_entry)
                        WHERE h.conversation_id=$1 AND p.privacy_epoch=(SELECT privacy_epoch FROM cp)
                    ), 0),
                    0
                ) AS last
             )
             SELECT coalesce(sum(work_tokens), 0)::bigint,
                    coalesce(sum(work_tokens) FILTER(WHERE e.seq > mark.last), 0)::bigint,
                    coalesce(
                        (SELECT coalesce(ended_at, created_at) FROM app.tasks WHERE conversation_id=$1 ORDER BY created_at DESC, legacy_seq DESC LIMIT 1),
                        0
                    )
             FROM cp, mark, app.session_event e
             WHERE e.conversation_id=$1 AND e.seq BETWEEN cp.first_kept AND cp.through",
            &work.conversation
        )
        .ok_or(CoreError::Conflict)?;
        let factor = plan
            .calibration
            .filter(|x| x.is_finite() && *x > 0.)
            .unwrap_or(1.);
        let raw = total
            + 2500
            + estimate_text(&plan.system_prompt)
            + estimate_text(&plan.volatile_prompt)
            + estimate_text(&json!(plan.tools).to_string());
        work.estimate = (raw as f64 * factor).round() as i64;
        let window = i64::from(plan.context_window).max(1);
        let pct = work.estimate.saturating_mul(100) / window;
        let has_topic_mark: bool = val!(
            self,
            "SELECT EXISTS(SELECT FROM app.conversation_topic_marks WHERE conversation_id=$1)",
            &work.conversation
        );
        if work.estimate > working_budget(plan)
            || pct >= 75
            || (!plan.calibration_trusted && raw >= window * 9 / 10)
        {
            work.reason = Some(MaintainReason::Budget);
        } else if pct >= 60 || has_topic_mark {
            work.reason = Some(MaintainReason::Prepare);
            if fresh as f64 * factor <= 2000. && !has_topic_mark {
                exec!(
                    self,
                    "DELETE FROM app.runtime_maintenance_due WHERE conversation_id=$1",
                    &work.conversation
                );
                return Ok(false);
            }
        } else if fresh as f64 * factor <= 8000. || now() - ended > 3 * DAY {
            exec!(
                self,
                "DELETE FROM app.runtime_maintenance_due WHERE conversation_id=$1",
                &work.conversation
            );
            return Ok(false);
        }
        Ok(true)
    }

    pub async fn schedule_maintenance(
        &mut self,
        conv: &str,
        budget: bool,
        estimate: i64,
    ) -> Result<()> {
        let (reason, delay_ms) = if budget {
            ("budget", 5_000_i64)
        } else {
            ("digest", 3_000_000_i64)
        };
        let min_due = self.active_cooldown_floor(conv).await?;
        self.upsert_maintenance_due(
            conv,
            reason,
            now().saturating_add(delay_ms),
            estimate,
            min_due,
        )
        .await
    }

    async fn active_cooldown_floor(&mut self, conv: &str) -> Result<Option<i64>> {
        let last_cp: Option<String> = get!(
            self,
            "SELECT id FROM app.context_checkpoints
             WHERE conversation_id=$1 ORDER BY created_at DESC, id DESC LIMIT 1",
            conv
        )
        .map(|(id,)| id);
        let shared_target =
            shared_cooldown_target(conv, last_cp.as_deref().unwrap_or("none"), "incremental");
        let next: Option<(i64,)> = get!(
            self,
            "SELECT next_at FROM app.compaction_failures
             WHERE conversation_id=$1 AND target=$2 ORDER BY updated_at DESC LIMIT 1",
            conv,
            &shared_target
        );
        if let Some((t,)) = next {
            return Ok(Some(t));
        }
        let legacy: Option<(i64,)> = get!(
            self,
            "SELECT f.next_at FROM app.compaction_failures f
             JOIN app.runtime_sessions r ON r.id = f.runtime_id
             WHERE r.conversation_id=$1 AND r.status='active'
               AND f.conversation_id IS NULL AND f.target LIKE 'range:%' AND f.next_at>$2
             ORDER BY f.next_at DESC LIMIT 1",
            conv,
            now()
        );
        Ok(legacy.map(|(t,)| t))
    }

    /// Schedule maintenance based on current context pressure (~60% early prepare, ~75% priority budget)
    /// while respecting shared compaction cooldown and avoiding perpetual 50-minute pushback.
    pub async fn schedule_maintenance_with_pressure(
        &mut self,
        conv: &str,
        run_id: Option<&str>,
        reported_estimate: Option<u64>,
        reported_window: Option<u32>,
    ) -> Result<()> {
        let at = now();
        let db_tokens: i64 = val!(
            self,
            "WITH cp AS (
                SELECT first_kept, through FROM app.session_checkpoint
                WHERE conversation_id=$1 ORDER BY through DESC LIMIT 1
             )
             SELECT coalesce(sum(e.work_tokens), 0)::bigint
             FROM cp, app.session_event e
             WHERE e.conversation_id=$1 AND e.seq BETWEEN cp.first_kept AND cp.through",
            conv
        );
        let invoked_tokens: i64 = if let Some(rid) = run_id {
            val!(
                self,
                "SELECT coalesce(
                    (SELECT greatest(coalesce(input_tokens, 0), coalesce(cache_read, 0) + coalesce(cache_write, 0))
                     FROM app.model_invocations
                     WHERE run_id=$1 AND purpose='answer' AND status='succeeded' AND usage_known=1
                     ORDER BY finished_at DESC LIMIT 1),
                    0
                 )::bigint",
                rid
            )
        } else {
            0
        };
        let window = i64::from(reported_window.unwrap_or(128_000)).clamp(8_000, 4_000_000);
        let reported = reported_estimate
            .and_then(|v| i64::try_from(v).ok())
            .map(|v| v.clamp(0, window.saturating_mul(2)))
            .unwrap_or(0);
        let estimate = db_tokens
            .saturating_add(2500)
            .max(invoked_tokens)
            .max(reported);
        let pct = estimate.saturating_mul(100) / window;
        let has_topic_mark: bool = val!(
            self,
            "SELECT EXISTS(SELECT FROM app.conversation_topic_marks WHERE conversation_id=$1)",
            conv
        );
        let last_cp: Option<String> = get!(
            self,
            "SELECT id FROM app.context_checkpoints
             WHERE conversation_id=$1 ORDER BY created_at DESC, id DESC LIMIT 1",
            conv
        )
        .map(|(id,)| id);
        let shared_target =
            shared_cooldown_target(conv, last_cp.as_deref().unwrap_or("none"), "incremental");
        let cooldown: Option<(i64, i32, i64)> = get!(
            self,
            "SELECT attempts, max_attempts, next_at FROM app.compaction_failures
             WHERE conversation_id=$1 AND target=$2 ORDER BY updated_at DESC LIMIT 1",
            conv,
            &shared_target
        );
        // Never reschedule endlessly once shared compaction retries are exhausted for this checkpoint.
        if let Some((attempts, max_attempts, _)) = cooldown
            && attempts >= i64::from(max_attempts.max(1))
        {
            return Ok(());
        }
        let (reason, base_delay) = if pct >= 75 {
            ("budget", 5_000_i64)
        } else if pct >= 60 {
            ("prepare", 15_000_i64)
        } else if has_topic_mark {
            ("prepare", 10_000_i64)
        } else {
            ("digest", 3_000_000_i64)
        };
        let min_due_ms = cooldown.map(|(_, _, next_at)| next_at);
        let mut due_ms = at.saturating_add(base_delay);
        if let Some(floor) = min_due_ms
            && floor > due_ms
        {
            due_ms = floor;
        }
        self.upsert_maintenance_due(conv, reason, due_ms, estimate, min_due_ms)
            .await
    }

    async fn upsert_maintenance_due(
        &mut self,
        conv: &str,
        reason: &str,
        due_ms: i64,
        estimate: i64,
        min_due_ms: Option<i64>,
    ) -> Result<()> {
        let floor = min_due_ms.unwrap_or(0);
        let effective_due = due_ms.max(floor);
        // Avoid pushing an urgent/earlier schedule back by 50 minutes on every user turn,
        // while never pulling due_ms earlier than an active shared compaction cooldown floor.
        exec!(
            self,
            "INSERT INTO app.runtime_maintenance_due(wid,conversation_id,due_ms,reason,estimate)
             VALUES(app.current_wid(),$1,$2,$3,$4)
             ON CONFLICT(wid,conversation_id) DO UPDATE SET
               paused_connection = NULL,
               reason = CASE
                 WHEN excluded.reason = 'budget' OR runtime_maintenance_due.reason = 'budget' THEN 'budget'
                 WHEN excluded.reason = 'prepare' OR runtime_maintenance_due.reason = 'prepare' THEN 'prepare'
                 ELSE 'digest'
               END,
               due_ms = greatest(
                 $5,
                 CASE
                   WHEN excluded.reason IN ('budget', 'prepare') THEN least(runtime_maintenance_due.due_ms, excluded.due_ms)
                   WHEN runtime_maintenance_due.reason IN ('budget', 'prepare') THEN runtime_maintenance_due.due_ms
                   ELSE least(runtime_maintenance_due.due_ms, excluded.due_ms)
                 END
               ),
               estimate = greatest(runtime_maintenance_due.estimate, excluded.estimate)",
            conv,
            effective_due,
            reason,
            estimate,
            floor
        );
        self.notify_on_commit(MAINTAIN);
        Ok(())
    }
    pub async fn discard_prepared(&mut self, run: &Run) -> Result<i64> {
        let through = self.assert_run(run).await?;
        if exec!(
            self,
            "DELETE FROM app.conversation_handovers WHERE conversation_id=$1",
            &run.conversation
        ) > 0
        {
            self.audit_run(
                "compaction.discard",
                "conversation",
                &run.conversation,
                json!({}),
            )
            .await?;
        }
        Ok(through)
    }
    pub async fn compact_run(
        &mut self,
        run: &Run,
        c: &Compact,
        seq: u64,
        ports: &Ports,
    ) -> Result<Message> {
        let through = self.assert_run(run).await?;
        let ack = Message::Ack {
            seq,
            committed_through: through as u64,
        };
        if matches!(c.compact_mode, CompactMode::RecordFailure) {
            let at = now();
            let code = c.failure.unwrap_or(FailureCode::CompactionFailed);
            let err_class = failure_class(code);
            if let Some(trace) = c.compact_trace {
                eprintln!(
                    "D08 compaction_trace stage={:?} first_text_ms={:?} stream_ms={:?} elapsed_ms={} limit_ms={} error_class={err_class}",
                    trace.stage,
                    trace.first_text_ms,
                    trace.stream_ms,
                    trace.elapsed_ms,
                    trace.limit_ms
                );
            }
            // Unified lock-free foreground/background cooldown keyed by workspace/conversation/last checkpoint/strategy.
            // Uses `run.runtime` as `runtime_id` so runtime-scoped cleanup and `blocked(runtime)` stay coherent,
            // removes stale legacy `range:` rows so 30m/6h legacy timers never fight shrunken retries from the same first_entry,
            // does NOT invalidate when new tail entries are appended, and shrinks batch size after failure.
            let last_cp: Option<String> = match c.checkpoint_id.as_deref().filter(|s| !s.is_empty())
            {
                Some(cp) => Some(cp.to_owned()),
                None => get!(
                    self,
                    "SELECT id FROM app.context_checkpoints
                     WHERE conversation_id=$1 ORDER BY created_at DESC, id DESC LIMIT 1",
                    &run.conversation
                )
                .map(|(id,)| id),
            };
            let cp_key = last_cp.as_deref().unwrap_or("none");
            let strategy = c
                .strategy
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("incremental");
            let shared_target = shared_cooldown_target(&run.conversation, cp_key, strategy);
            exec!(
                self,
                "DELETE FROM app.compaction_failures
                 WHERE runtime_id=$1 AND target LIKE 'range:%'",
                &run.runtime
            );
            let (attempts, scale_pct, next_at): (i64, i32, i64) = get!(
                self,
                "INSERT INTO app.compaction_failures(
                    wid,runtime_id,target,attempts,next_at,last_error,updated_at,
                    conversation_id,checkpoint_id,strategy,batch_scale_pct,max_attempts
                 )
                 VALUES(app.current_wid(),$1,$2,1,$3,$4,$5,$6,$7,$8,$9,$10)
                 ON CONFLICT(wid,runtime_id,target) DO UPDATE SET
                   attempts = app.compaction_failures.attempts + 1,
                   next_at = CASE
                     WHEN app.compaction_failures.attempts + 1 <= 1 THEN $5 + 60000
                     WHEN app.compaction_failures.attempts + 1 = 2 THEN $5 + 300000
                     WHEN app.compaction_failures.attempts + 1 = 3 THEN $5 + 900000
                     ELSE $5 + 3600000
                   END,
                   batch_scale_pct = CASE
                     WHEN app.compaction_failures.attempts + 1 <= 1 THEN 75
                     WHEN app.compaction_failures.attempts + 1 = 2 THEN 50
                     ELSE 25
                   END,
                   last_error = excluded.last_error,
                   updated_at = excluded.updated_at,
                   conversation_id = excluded.conversation_id,
                   checkpoint_id = excluded.checkpoint_id,
                   strategy = excluded.strategy
                 RETURNING attempts, batch_scale_pct, next_at",
                &run.runtime,
                &shared_target,
                shared_compaction_backoff(at, 1),
                err_class,
                at,
                &run.conversation,
                cp_key,
                strategy,
                compaction_batch_scale_pct(1),
                COMPACTION_MAX_ATTEMPTS
            )
            .ok_or(CoreError::Internal)?;
            let conv_hash = core_domain::access::RequestHash::of(run.conversation.as_bytes());
            eprintln!(
                "D08 compaction_failure conv_hash={:02x?} strategy={strategy} attempts={attempts} max_attempts={} batch_scale_pct={scale_pct} retry_in_ms={} error_class={err_class}",
                &conv_hash.bytes()[..6],
                COMPACTION_MAX_ATTEMPTS,
                next_at.saturating_sub(at).max(0)
            );
            return Ok(ack);
        }
        let epoch: i64 = val!(
            self,
            "SELECT privacy_epoch FROM app.session_checkpoint WHERE conversation_id=$1 AND through=$2",
            &run.conversation,
            through
        );
        if number(c.privacy_epoch)? != epoch || number(c.history_through)? > through {
            return Err(CoreError::StaleFence);
        }
        // Validate covered range ordering on the active conversation.
        let bounds: Option<(Option<i64>, Option<i64>)> = get!(
            self,
            "SELECT
               (SELECT seq FROM app.session_event WHERE conversation_id=$1 AND event_id=$2 AND seq<=$4),
               (SELECT seq FROM app.session_event WHERE conversation_id=$1 AND event_id=$3 AND seq<=$4)",
            &run.conversation,
            &c.first_entry,
            &c.last_entry,
            through
        );
        if let Some((Some(first_seq), Some(last_seq))) = bounds
            && first_seq > last_seq
        {
            return Err(CoreError::Invalid);
        }
        // Validate stable segment chain: every boundary must exist in `app.session_event`
        // (never silently skipping missing/fabricated IDs or allowing compaction events as boundaries),
        // with strictly monotonic indices, no inversions, no overlaps, and no uncovered substantive
        // holes along the active branch.
        if !c.segments.is_empty() {
            if c.segments.first().map(|s| s.first_entry.as_str()) != Some(c.first_entry.as_str())
                || c.segments.last().map(|s| s.last_entry.as_str()) != Some(c.last_entry.as_str())
            {
                return Err(CoreError::Invalid);
            }
            let active_branch_head: String = if !c.branch_head.is_empty() {
                c.branch_head.clone()
            } else {
                val!(
                    self,
                    "SELECT branch_head FROM app.session_checkpoint
                     WHERE conversation_id=$1 AND through=$2",
                    &run.conversation,
                    through
                )
            };
            let valid_boundary_kind = |kind: &str| {
                !matches!(
                    kind,
                    "handover" | "summary" | "session_start" | "branch" | "excerpt"
                )
            };
            let mut prev_index: Option<u32> = None;
            let mut prev_last_seq: Option<i64> = None;
            for seg in &c.segments {
                if seg.id.trim().is_empty()
                    || seg.first_entry.trim().is_empty()
                    || seg.last_entry.trim().is_empty()
                    || seg.body.trim().is_empty()
                {
                    return Err(CoreError::Invalid);
                }
                if prev_index.is_some_and(|p| seg.index <= p) {
                    return Err(CoreError::Invalid);
                }
                prev_index = Some(seg.index);
                let first_row: Option<(i64, String)> = get!(
                    self,
                    "SELECT seq, kind FROM app.session_event
                     WHERE conversation_id=$1 AND event_id=$2 AND seq<=$3",
                    &run.conversation,
                    &seg.first_entry,
                    through
                );
                let last_row: Option<(i64, String)> = get!(
                    self,
                    "SELECT seq, kind FROM app.session_event
                     WHERE conversation_id=$1 AND event_id=$2 AND seq<=$3",
                    &run.conversation,
                    &seg.last_entry,
                    through
                );
                let (Some((fs, fkind)), Some((ls, lkind))) = (first_row, last_row) else {
                    return Err(CoreError::Invalid);
                };
                if !valid_boundary_kind(&fkind) || !valid_boundary_kind(&lkind) {
                    return Err(CoreError::Invalid);
                }
                if fs > ls || prev_last_seq.is_some_and(|p| fs <= p) {
                    return Err(CoreError::Invalid);
                }
                if let Some(prev_last) = prev_last_seq
                    && fs > prev_last + 1
                {
                    // Verify there are no uncovered substantive events between `prev_last` and `fs`
                    // along the active branch (ignoring side branches, redactions, and metadata events).
                    let has_hole: bool = val!(
                        self,
                        "WITH RECURSIVE chain(event_id, parent_id, seq, kind) AS (
                           SELECT event_id, parent_id, seq, kind
                           FROM app.session_event
                           WHERE conversation_id=$1 AND event_id=$4 AND seq<=$5
                           UNION ALL
                           SELECT p.event_id, p.parent_id, p.seq, p.kind
                           FROM chain c
                           JOIN app.session_event p
                             ON p.conversation_id=$1 AND p.event_id=c.parent_id AND p.seq>=$2
                         )
                         SELECT EXISTS(
                           SELECT FROM chain
                           WHERE seq > $2 AND seq < $3
                             AND kind IN ('input', 'assistant', 'tool_request', 'tool_result', 'notice')
                         )",
                        &run.conversation,
                        prev_last,
                        fs,
                        &active_branch_head,
                        through
                    );
                    if has_hole {
                        return Err(CoreError::Invalid);
                    }
                }
                prev_last_seq = Some(ls);
            }
        }
        let current_rule_rev = self.rule_revision(&run.conversation).await?;
        if c.rule_revision.is_some_and(|rev| rev != current_rule_rev) {
            return Err(CoreError::StaleFence);
        }
        let (summary, segments_json, segment_count) = if matches!(
            c.compact_mode,
            CompactMode::ActivatePrepared
        ) {
            // Confirm active bot permission and intact proof before activating prepared handover.
            let bot_active: bool = val!(
                self,
                "SELECT EXISTS(SELECT FROM app.bots WHERE id=$1 AND status='active')",
                &run.bot
            );
            if !bot_active {
                return Err(CoreError::Forbidden);
            }
            type PreparedRow = (String, Option<String>, Option<i64>, i64);
            let prepared: Option<PreparedRow> = get!(
                self,
                "SELECT h.body, h.segments_json, h.rule_revision, h.created_at
                 FROM app.conversation_handovers h
                 JOIN app.runtime_handover_proof p USING(wid, conversation_id)
                 WHERE h.conversation_id=$1 AND h.first_entry=$2 AND h.last_entry=$3
                   AND p.history_through=$4 AND p.privacy_epoch=$5 AND p.branch_head=$6",
                &run.conversation,
                &c.first_entry,
                &c.last_entry,
                number(c.history_through)?,
                number(c.privacy_epoch)?,
                &c.branch_head
            );
            let (body, seg_json, saved_rule_rev, created_at) =
                prepared.ok_or(CoreError::StaleFence)?;
            if saved_rule_rev.map_or(current_rule_rev > created_at, |rev| rev != current_rule_rev) {
                return Err(CoreError::StaleFence);
            }
            let seg_count = seg_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Vec<SummarySegment>>(raw).ok())
                .map_or(0, |s| s.len());
            (body, seg_json, seg_count)
        } else {
            let Some((model,input,output,read,write))=get!(self,"SELECT coalesce(r.model_id,m.model_id),i.input_tokens,i.output_tokens,coalesce(i.cache_read,0),coalesce(i.cache_write,0)
               FROM app.model_invocations i LEFT JOIN app.task_runs r ON r.id=i.run_id LEFT JOIN app.maintenance_runs m ON m.id=i.run_id
               WHERE i.id=$1 AND i.run_id=$2 AND i.purpose='compact' AND i.status='succeeded' AND i.usage_known=1",&c.invoke_id,&run.id)
               as Option<(String,i64,i64,i64,i64)> else{return Err(CoreError::Conflict)};
            let raw = c
                .text
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or(CoreError::Invalid)?;
            let safe = ports.visible(self, run, raw).await?;
            // Enforce real space savings whenever original_tokens is supplied by the runner.
            let summary_tokens = estimate_text(&safe);
            if let Some(orig) = c.original_tokens.filter(|&v| v > 0)
                && summary_tokens >= number(orig)?
            {
                return Err(CoreError::Invalid);
            }
            let seg_json = if c.segments.is_empty() {
                None
            } else {
                let mut safe_segments = Vec::with_capacity(c.segments.len());
                for seg in &c.segments {
                    let mut cloned = seg.clone();
                    cloned.body = ports.visible(self, run, &seg.body).await?;
                    safe_segments.push(cloned);
                }
                Some(serde_json::to_string(&safe_segments).map_err(|_| CoreError::Invalid)?)
            };
            if matches!(c.compact_mode, CompactMode::Prepare) {
                exec!(
                    self,
                    "DELETE FROM app.conversation_handovers WHERE conversation_id=$1",
                    &run.conversation
                );
                exec!(self,"INSERT INTO app.conversation_handovers(wid,conversation_id,bot_id,first_entry,last_entry,started_at,ended_at,body,model,
                  input_tokens,output_tokens,cache_read,cache_write,duration_ms,notes_snapshot_json,gathered_at,created_at,segments_json,rule_revision)
                  VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18)",
                  &run.conversation,&run.bot,&c.first_entry,&c.last_entry,c.started_at.ok_or(CoreError::Invalid)?,c.ended_at.ok_or(CoreError::Invalid)?,
                  &safe,model,input,output,read,write,number(c.duration_ms.unwrap_or_default())?,json!(c.notes_snapshot).to_string(),c.gathered_at.unwrap_or_else(now),now(),&seg_json,current_rule_rev);
                exec!(
                    self,
                    "INSERT INTO app.runtime_handover_proof(wid,conversation_id,history_through,privacy_epoch,branch_head) VALUES(app.current_wid(),$1,$2,$3,$4)",
                    &run.conversation,
                    number(c.history_through)?,
                    epoch,
                    &c.branch_head,
                );
            }
            (safe, seg_json, c.segments.len())
        };
        // Compaction succeeded: clear all cooldown rows (unified + any historical legacy rows) for this runtime/conversation.
        exec!(
            self,
            "DELETE FROM app.compaction_failures
             WHERE runtime_id=$1 OR conversation_id=$2",
            &run.runtime,
            &run.conversation
        );
        let conv_hash = core_domain::access::RequestHash::of(run.conversation.as_bytes());
        let mode_label = match c.compact_mode {
            CompactMode::Prepare => "prepare",
            CompactMode::Activate => "activate",
            CompactMode::ActivatePrepared => "activate_prepared",
            CompactMode::RecordFailure => "record_failure",
        };
        let audit_action = match c.compact_mode {
            CompactMode::Prepare => "compaction.prepare",
            CompactMode::Activate => "compaction.activate",
            CompactMode::ActivatePrepared => "compaction.activate_prepared",
            CompactMode::RecordFailure => "compaction.failure",
        };
        let decision_reason = sanitize_reason(c.decision_reason.as_deref());
        self.audit_run(
            audit_action,
            "conversation",
            &run.conversation,
            json!({
                "mode": mode_label,
                "originalTokens": c.original_tokens.unwrap_or(0),
                "savedTokens": c.saved_tokens.unwrap_or(0),
                "durationMs": c.duration_ms.unwrap_or(0),
                "strategy": c.strategy.as_deref().unwrap_or("incremental"),
                "segmentCount": segment_count,
                "reason": decision_reason,
            }),
        )
        .await?;
        eprintln!(
            "D08 compaction_ok conv_hash={:02x?} mode={mode_label} original_tokens={} saved_tokens={} duration_ms={} segments={segment_count} reason={}",
            &conv_hash.bytes()[..6],
            c.original_tokens.unwrap_or(0),
            c.saved_tokens.unwrap_or(0),
            c.duration_ms.unwrap_or(0),
            decision_reason.as_deref().unwrap_or("none"),
        );
        if matches!(c.compact_mode, CompactMode::Prepare) {
            return Ok(ack);
        }
        let episode = ports.activate(self, run, c, &summary).await?;
        let checkpoint = id();
        exec!(self,"INSERT INTO app.context_checkpoints(wid,id,bot_id,task_id,conversation_id,summary,first_entry,last_entry,tokens_before,created_at,segments_json)
            VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",&checkpoint,&run.bot,run.task.as_ref().unwrap_or(&run.id),
            &run.conversation,&summary,&c.first_entry,&c.last_entry,number(c.original_tokens.or(c.context_tokens).unwrap_or_default())?,now(),&segments_json);
        exec!(
            self,
            "DELETE FROM app.conversation_handovers WHERE conversation_id=$1",
            &run.conversation
        );
        Ok(Message::Activated {
            summary,
            checkpoint,
            episode,
        })
    }
}
