use super::*;
use core_domain::legacy_digest::canonical;
use organizer::{Answers, Check};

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
             is_read=is_read OR $6,errors=$7 WHERE wid=$1 AND id=$2 AND outcome IS NULL",
        )
        .bind(self.context().wid())
        .bind(&t.id)
        .bind(t.first)
        .bind(t.last)
        .bind(t.position)
        .bind(read)
        .bind(&t.errors)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.notify_on_commit(JOB);
        Ok(())
    }
    pub(in crate::domains::external_bots) async fn read_organizer(
        &mut self,
        port: &Port,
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
        let items = self.open_items(port, &t, at).await?;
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
    fn note(&mut self, reason: &'static str) {
        if self.errors.len() < 5 && !self.errors.iter().any(|s| s == reason) {
            self.errors.push(prefix(reason, 160));
        }
    }
}
impl Item {
    async fn apply(&mut self, tx: &mut PgWrite, port: &Port, value: &Value) -> Result<Check> {
        let owner = port
            .organizer(self.source.domain)
            .ok_or(CoreError::MissingService)?;
        sqlx::query("SAVEPOINT organizer_apply")
            .execute(tx.connection())
            .await
            .map_err(db_error)?;
        let check = owner.apply(tx, &self.bot, &self.source, value).await?;
        if check != Check::Applied {
            sqlx::query("ROLLBACK TO SAVEPOINT organizer_apply")
                .execute(tx.connection())
                .await
                .map_err(db_error)?;
        }
        sqlx::query("RELEASE SAVEPOINT organizer_apply")
            .execute(tx.connection())
            .await
            .map_err(db_error)?;
        match check {
            Check::Applied => {
                self.save(tx, "accepted", Some(sha(&canonical(value))))
                    .await?
            }
            Check::Dropped => self.save(tx, "dropped", None).await?,
            Check::Invalid(_) => {}
        }
        Ok(check)
    }
}

impl PgWrite {
    pub(in crate::domains::external_bots) async fn submit_organizer(
        &mut self,
        port: &Port,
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
        let digest = sha(&canonical(input));
        let identity = if key.is_empty() {
            sha(&format!("body:{digest}"))
        } else {
            sha(&format!("key:{key}"))
        };
        // A lost response can be replayed even after the task has closed. The
        // join is part of authentication: task ids alone convey no authority.
        let prior:Option<(String,Value)>=sqlx::query_as("SELECT r.input_hash,r.ack
            FROM app.organizer_receipts r JOIN app.organizer_tasks t ON (t.wid,t.id)=(r.wid,r.task_id)
            WHERE r.wid=$1 AND r.task_id=$2 AND t.bot_id=$3 AND r.request_hash=$4")
            .bind(wid).bind(id).bind(bot).bind(&identity).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some((hash, ack)) = prior {
            return if hash == digest {
                Ok(ack)
            } else {
                Err(CoreError::Conflict)
            };
        }
        let Some(mut t) = self.matching_task(bot, id).await? else {
            return Ok(closed());
        };
        let at = self.external_now().await?;
        let mut items = self.open_items(port, &t, at).await?;
        if items.is_empty() {
            return Ok(closed());
        }
        t.first.get_or_insert(at);
        t.last = at;
        let mut errors = vec![];
        let mut answers = Answers::parse(input).unwrap_or_else(|reason| {
            t.note("无法解析");
            errors.push(format!("提交内容无法解析：{reason}"));
            Answers::default()
        });
        let mut touched = false;
        for (i, item) in items.iter_mut().enumerate() {
            if !item.open {
                continue;
            }
            let number = i + 1;
            if answers.skip.contains(&number) {
                item.save(self, "skipped", None).await?;
                touched = true;
                continue;
            }
            let reason = match answers.take(number) {
                Ok(None) => continue,
                Err(reason) => {
                    if reason != "结果不是 JSON 对象" {
                        t.note("无法解析")
                    }
                    reason
                }
                Ok(Some(value)) => match item.apply(self, port, &value).await? {
                    Check::Applied | Check::Dropped => {
                        touched = true;
                        continue;
                    }
                    Check::Invalid(reason) => {
                        t.note(reason);
                        reason
                    }
                },
            };
            touched = true;
            item.tries += 1;
            if i64::from(item.tries) >= organizer::TRIES {
                item.save(self, "failed", None).await?;
            } else {
                item.save(self, "open", None).await?;
                errors.push(format!("第 {number} 件：{reason}"));
            }
        }
        let remaining = items
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.open.then_some(i + 1))
            .collect::<Vec<_>>();
        let ack = if remaining.is_empty() {
            self.finish_task(&t, "done", at).await?;
            json!({"ok":true,"chatId":chat,"done":true,"message":"已收下，任务结束。"})
        } else {
            self.stir(&t, false).await?;
            let numbers = remaining
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join("、");
            let mut ack = json!({"ok":errors.is_empty(),"chatId":chat,"done":false,"remaining":remaining,
                "message":format!("还差第 {numbers} 件，请继续交到本会话。")});
            if !errors.is_empty() {
                ack["errors"] = json!(errors)
            }
            ack
        };
        // Legacy clients have no operation key: an unsuccessful correction is
        // a new try. Successful submissions and explicit keys are replayable.
        if !key.is_empty() || touched && errors.is_empty() {
            sqlx::query(
                "INSERT INTO app.organizer_receipts(wid,task_id,request_hash,input_hash,ack)
                VALUES($1,$2,$3,$4,$5)",
            )
            .bind(wid)
            .bind(id)
            .bind(identity)
            .bind(digest)
            .bind(&ack)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        Ok(ack)
    }
}
