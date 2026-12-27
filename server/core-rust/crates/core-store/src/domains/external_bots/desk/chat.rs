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
    async fn stir(&mut self, t: &Task, read: bool) -> Result<()> {
        sqlx::query(
            "UPDATE app.organizer_tasks SET first_at=$3,last_at=$4,position=$5,
             is_read=is_read OR $6,errors=ARRAY(SELECT jsonb_array_elements_text($7::jsonb)) WHERE wid=$1 AND id=$2 AND outcome IS NULL",
        )
        .bind(self.context().wid())
        .bind(&t.id)
        .bind(t.first)
        .bind(t.last)
        .bind(t.position)
        .bind(read)
        .bind(json!(t.errors))
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.notify_on_commit(JOB);
        Ok(())
    }
    pub(in crate::domains::external_bots) async fn read_organizer(
        &mut self,
        port: Owners<'_>,
        bot: &str,
        id: &str,
        limit: usize,
    ) -> Result<Value> {
        let chat = format!("task:{id}");
        let empty = || json!({"chatId":chat,"kind":"task","hasMore":false,"messages":[]});
        let Some(mut t) = self.matching_task(bot, id).await? else {
            return Ok(empty());
        };
        let at = self.external_now().await?;
        let items = self.open_items(port, &t, at, true).await?;
        if items.is_empty() {
            return Ok(empty());
        }
        let slots = items.into_iter().map(|i| i.slot).collect::<Vec<_>>();
        let (pos, page) = organizer::page(&chat, t.created, t.position, limit, &slots);
        t.first.get_or_insert(at);
        t.last = at;
        t.position = pos;
        self.stir(&t, true).await?;
        Ok(page)
    }
}

impl Task {
    fn note(&mut self, code: ErrorCode) {
        if self.errors.len() < 5 && !self.errors.contains(&code) {
            self.errors.push(code);
        }
    }
}
impl Item {
    async fn apply(&mut self, tx: &mut PgWrite, port: Owners<'_>, value: &Value) -> Result<Check> {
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
                self.save(tx, "accepted", Some(sha(&canonical(value))))
                    .await?
            }
            Check::Dropped => self.save(tx, "dropped", None).await?,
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
        let wid = self.context().wid();
        let chat = format!("task:{id}");
        let closed =
            || json!({"ok":true,"chatId":chat,"done":true,"message":"任务已结束，不用再交。"});
        if !matches!(self.context().principal(),Principal::ExternalBot(b) if b==bot) {
            return Err(CoreError::Forbidden);
        }
        if id.len() != 12 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Ok(closed());
        }
        let (digest, identity) = hashes(key, input);
        // A lost response can be replayed even after the task has closed. The
        // join is part of authentication: task ids alone convey no authority.
        let prior:Option<(String,Value)>=sqlx::query_as("SELECT r.input_hash,r.ack
            FROM app.organizer_receipts r JOIN app.organizer_tasks t ON (t.wid,t.id)=(r.wid,r.task_id)
            WHERE r.wid=$1 AND r.task_id=$2 AND t.bot_id=$3 AND r.request_hash=$4")
            .bind(wid).bind(id).bind(bot).bind(&identity).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some((hash, ack)) = prior {
            if hash != digest {
                return Err(CoreError::Conflict);
            }
            // The original fixed-text wire ACK predates the code-only format.
            if ack.get("ok").is_some() {
                return Ok(ack);
            }
            let ack: Ack = serde_json::from_value(ack).map_err(|_| CoreError::Internal)?;
            return Ok(ack.response(&chat, &[]));
        }
        let Some(mut t) = self.matching_task(bot, id).await? else {
            return Ok(closed());
        };
        let at = self.external_now().await?;
        let mut items = self.open_items(port, &t, at, false).await?;
        if items.is_empty() {
            return Ok(closed());
        }
        t.first.get_or_insert(at);
        t.last = at;
        let mut ack = Ack::default();
        let mut details = Vec::new();
        let mut answers = Answers::parse(input).unwrap_or_else(|failure| {
            t.note(failure.code);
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
                item.save(self, "skipped", None).await?;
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
            t.note(code);
            touched = true;
            item.tries += 1;
            if i64::from(item.tries) >= organizer::TRIES {
                item.save(self, "failed", None).await?;
            } else {
                item.save(self, "open", None).await?;
                ack.issues.push((Some(number), code));
                details.push(detail);
            }
        }
        ack.remaining = items
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.open.then_some(i + 1))
            .collect::<Vec<_>>();
        if ack.remaining.is_empty() {
            self.finish_task(&t, "done", at).await?;
        } else {
            self.stir(&t, false).await?;
        }
        // Legacy clients have no operation key: an unsuccessful correction is
        // a new try. Successful submissions and explicit keys are replayable.
        if !key.is_empty() || !partial && touched && ack.issues.is_empty() {
            sqlx::query(
                "INSERT INTO app.organizer_receipts(wid,task_id,request_hash,input_hash,ack)
                VALUES($1,$2,$3,$4,$5)",
            )
            .bind(wid)
            .bind(id)
            .bind(identity)
            .bind(digest)
            .bind(json!(ack))
            .execute(self.connection())
            .await
            .map_err(db_error)?;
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
