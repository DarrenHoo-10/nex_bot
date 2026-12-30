use super::*;
use core_domain::legacy_digest::canonical;
use organizer::{Ack, Answers, Check, ErrorCode};

impl PgWrite {
    async fn matching_task(&mut self, bot: &str, id: &str) -> Result<Option<Task>> {
        if !matches!(self.context().principal(),Principal::ExternalBot(b) if b==bot) {
            return Err(CoreError::Forbidden);
        }
        Ok(self
            .active_task()
            .await?
            .filter(|t| t.id == id && t.bot == bot))
    }
    pub(in crate::domains::external_bots) async fn read_organizer(
        &mut self,
        port: Owners<'_>,
        bot: &str,
        id: &str,
        limit: usize,
    ) -> Result<Value> {
        if port.is_prepared() {
            self.read_organizer_once(port, bot, id, limit)
                .await
                .map_err(RaceError::into_core)
        } else {
            retry_organizer!(self, self.read_organizer_once(port, bot, id, limit).await)
        }
    }
    async fn read_organizer_once(
        &mut self,
        port: Owners<'_>,
        bot: &str,
        id: &str,
        limit: usize,
    ) -> RaceResult<Value> {
        let chat = format!("task:{id}");
        let empty = || json!({"chatId":chat,"kind":"task","hasMore":false,"messages":[]});
        let Some(mut t) = self.matching_task(bot, id).await? else {
            return Ok(empty());
        };
        let at = self.external_now().await?;
        let items = self.open_items(port, &mut t, at, true).await?;
        if items.is_empty() {
            return Ok(empty());
        }
        let slots = items.into_iter().map(|i| i.slot).collect::<Vec<_>>();
        let (pos, page) = organizer::page(&chat, t.created, t.position, limit, &slots);
        if !self
            .sync_task(&mut t, Some(at), Some(at), Some(pos), true, &[])
            .await?
        {
            return Err(RaceError::Stale);
        }
        self.notify_on_commit(JOB);
        Ok(page)
    }
}

impl Item {
    async fn apply(
        &mut self,
        tx: &mut PgWrite,
        port: Owners<'_>,
        value: &Value,
    ) -> RaceResult<Check> {
        let owner = port
            .organizer(self.source.domain)
            .ok_or(CoreError::MissingService)?;
        tx.begin_item().await?;
        let mut rejection = None;
        let result = owner
            .apply(tx, &self.bot, &self.source, value)
            .await
            .and_then(|check| {
                if matches!(check, Check::Applied) {
                    Ok(check)
                } else {
                    // Keep validation details in this response only. The owner
                    // may have written rows or scheduled effects before rejecting.
                    rejection = Some(check);
                    Err(CoreError::Invalid)
                }
            });
        let check = match tx.end_item(result).await? {
            Ok(accepted) => accepted,
            Err(error) => rejection.ok_or(error)?,
        };
        match check {
            Check::Applied => {
                self.save(
                    tx,
                    "accepted",
                    Some(sha(&canonical(value))),
                    Some(self.tries),
                )
                .await?
            }
            Check::Dropped => self.save(tx, "dropped", None, Some(self.tries)).await?,
            Check::Invalid(_) | Check::Correction { .. } => {}
        }
        Ok(check)
    }
}

impl PgWrite {
    pub(in crate::domains::external_bots) async fn submit_organizer(
        &mut self,
        port: Owners<'_>,
        bot: &str,
        id: &str,
        key: &str,
        input: &Value,
    ) -> Result<Value> {
        if port.is_prepared() {
            self.submit_organizer_once(port, bot, id, key, input)
                .await
                .map_err(RaceError::into_core)
        } else {
            retry_organizer!(
                self,
                self.submit_organizer_once(port, bot, id, key, input).await
            )
        }
    }
    async fn prior_receipt(
        &mut self,
        bot: &str,
        id: &str,
        identity: &str,
        digest: &str,
        chat: &str,
    ) -> Result<Option<Value>> {
        // A lost response can be replayed even after the task has closed. The
        // join is part of authentication: task ids alone convey no authority.
        let prior: Option<(String, Value)> = sqlx::query_as(
            "SELECT r.input_hash,r.ack
            FROM app.organizer_receipts r JOIN app.organizer_tasks t ON (t.wid,t.id)=(r.wid,r.task_id)
            WHERE r.wid=$1 AND r.task_id=$2 AND t.bot_id=$3 AND r.request_hash=$4",
        )
        .bind(self.context().wid())
        .bind(id)
        .bind(bot)
        .bind(identity)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((hash, ack)) = prior else {
            return Ok(None);
        };
        if hash != digest {
            return Err(CoreError::Conflict);
        }
        // The original fixed-text wire ACK predates the code-only format.
        if ack.get("ok").is_some() {
            return Ok(Some(ack));
        }
        let ack: Ack = serde_json::from_value(ack).map_err(|_| CoreError::Internal)?;
        Ok(Some(ack.response(chat, &[])))
    }
    async fn submit_organizer_once(
        &mut self,
        port: Owners<'_>,
        bot: &str,
        id: &str,
        key: &str,
        input: &Value,
    ) -> RaceResult<Value> {
        let wid = self.context().wid();
        let chat = format!("task:{id}");
        let closed =
            || json!({"ok":true,"chatId":chat,"done":true,"message":"任务已结束，不用再交。"});
        if !matches!(self.context().principal(),Principal::ExternalBot(b) if b==bot) {
            return Err(CoreError::Forbidden.into());
        }
        if id.len() != 12 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Ok(closed());
        }
        let (digest, identity) = hashes(key, input);
        if let Some(replay) = self
            .prior_receipt(bot, id, &identity, &digest, &chat)
            .await?
        {
            return Ok(replay);
        }
        let Some(mut t) = self.matching_task(bot, id).await? else {
            if let Some(replay) = self
                .prior_receipt(bot, id, &identity, &digest, &chat)
                .await?
            {
                return Ok(replay);
            }
            return Ok(closed());
        };
        let at = self.external_now().await?;
        let mut items = self.open_items(port, &mut t, at, false).await?;
        if items.is_empty() {
            if let Some(replay) = self
                .prior_receipt(bot, id, &identity, &digest, &chat)
                .await?
            {
                return Ok(replay);
            }
            return Ok(closed());
        }
        let mut added_errors = Vec::new();
        let mut note_error = |code: ErrorCode| {
            if added_errors.len() < 5 && !added_errors.contains(&code) {
                added_errors.push(code);
            }
        };
        let mut ack = Ack::default();
        let mut details = Vec::new();
        let mut answers = Answers::parse(input).unwrap_or_else(|failure| {
            note_error(failure.code);
            ack.issues.push((None, failure.code));
            details.push(failure.detail());
            Answers::default()
        });
        let mut touched = false;
        let mut partial = false;
        for (i, item) in items.iter_mut().enumerate() {
            if !item.open {
                continue;
            }
            let number = i + 1;
            let answer = answers.take(number);
            let skipped = answers.skip.contains(&number);
            if !skipped && matches!(answer, Ok(None)) {
                continue;
            }
            if self.batch_full() {
                // The assistant receives the original outstanding numbers.
                // No raw answer is retained for an automatic resubmission.
                partial = true;
                break;
            }
            if skipped {
                item.save(self, "skipped", None, Some(item.tries)).await?;
                touched = true;
                continue;
            }
            let (code, detail) = match answer {
                Ok(None) => continue,
                Err(failure) => (failure.code, failure.detail()),
                Ok(Some(value)) => match item.apply(self, port, &value).await? {
                    Check::Applied | Check::Dropped => {
                        touched = true;
                        continue;
                    }
                    Check::Invalid(reason) => (ErrorCode::InvalidResult, reason.to_owned()),
                    Check::Correction { code, detail } => (code, detail),
                },
            };
            note_error(code);
            touched = true;
            let prev_tries = item.tries;
            item.tries += 1;
            if i64::from(item.tries) >= organizer::TRIES {
                item.save(self, "failed", None, Some(prev_tries)).await?;
            } else {
                item.save(self, "open", None, Some(prev_tries)).await?;
                ack.issues.push((Some(number), code));
                details.push(detail);
            }
        }
        if !touched
            && ack.issues.is_empty()
            && let Some(replay) = self
                .prior_receipt(bot, id, &identity, &digest, &chat)
                .await?
        {
            return Ok(replay);
        }
        // Serialize completion on the task row itself (conditional UPDATE
        // WHERE outcome IS NULL), then read the live open items in a fresh
        // READ COMMITTED snapshot so concurrent disjoint submissions never
        // leave a finished task hanging or mislabeled as dropped.
        if !self
            .sync_task(&mut t, Some(at), Some(at), None, false, &added_errors)
            .await?
        {
            return Err(RaceError::Stale);
        }
        let open_serials: std::collections::HashSet<i64> = sqlx::query_scalar(
            "SELECT serial FROM app.organizer_requests
             WHERE wid=$1 AND task_id=$2 AND status='open'",
        )
        .bind(wid)
        .bind(&t.id)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?
        .into_iter()
        .collect();
        ack.remaining = items
            .iter()
            .enumerate()
            .filter_map(|(i, r)| open_serials.contains(&r.serial).then_some(i + 1))
            .collect::<Vec<_>>();
        if ack.remaining.is_empty() {
            self.finish_task(&t, "done", at).await?;
        } else {
            self.notify_on_commit(JOB);
        }
        // Legacy clients have no operation key: an unsuccessful correction is
        // a new try. Successful submissions and explicit keys are replayable.
        if !key.is_empty() || !partial && touched && ack.issues.is_empty() {
            let inserted = sqlx::query(
                "INSERT INTO app.organizer_receipts(wid,task_id,request_hash,input_hash,ack)
                VALUES($1,$2,$3,$4,$5)
                ON CONFLICT(wid,task_id,request_hash) DO NOTHING",
            )
            .bind(wid)
            .bind(id)
            .bind(identity)
            .bind(digest)
            .bind(json!(ack))
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
            if inserted != 1 {
                return Err(RaceError::Stale);
            }
        }
        Ok(ack.response(&chat, &details))
    }
}

pub(in crate::domains::external_bots) fn submission(v: &Value) -> Result<(&str, &Value)> {
    Ok((
        optional(&v["opKey"], 120)?,
        v.get("text").filter(|t| !t.is_null()).unwrap_or(v),
    ))
}
pub(super) fn hashes(key: &str, input: &Value) -> (String, String) {
    let digest = sha(&canonical(input));
    let identity = if key.is_empty() {
        sha(&format!("body:{digest}"))
    } else {
        sha(&format!("key:{key}"))
    };
    (digest, identity)
}
