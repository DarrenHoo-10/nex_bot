use super::*;

pub struct Work {
    pub id: String,
    pub bot: String,
    phase: String,
    cursor: String,
}
struct Snapshot {
    revision: String,
    counts: Counts,
    blockers: Vec<String>,
    stoppable: bool,
    open: i64,
}
impl PgWrite {
    async fn bot_scope(&mut self, links: &Ports, b: &Profile, action: &str) -> Result<Snapshot> {
        if b.status != "active" {
            return Err(missing());
        }
        let impact = links.inspect(self, &b.id).await?;
        let (revision,conversations,messages,todos,open)=sqlx::query_as::<_,(Option<i64>,i64,i64,i64,i64)>(
       "SELECT (SELECT revision FROM app.bot_lifecycle_revisions WHERE wid=app.current_wid() AND bot_id=$1),
       (SELECT count(*) FROM app.conversations WHERE wid=app.current_wid() AND bot_id=$1 AND status<>'deleted'),
       (SELECT count(*) FROM app.message WHERE wid=app.current_wid() AND bot_id=$1),
       (SELECT count(*) FROM app.todos WHERE wid=app.current_wid() AND bot_id=$1),
       (SELECT count(*) FROM app.tasks WHERE wid=app.current_wid() AND bot_id=$1 AND ended_at IS NULL)")
       .bind(&b.id).fetch_one(self.connection()).await.map_err(db_error)?;
        let mut scope = json!({"bot":b.id,"action":action,"target":{"name":b.name,"version":b.version,"revision":revision}});
        if !impact.revision.is_empty() {
            scope["related"] = json!(impact.revision)
        }
        let (status, objective) = if open > 0 {
            sqlx::query_as::<_,(String,String)>("SELECT status,coalesce(to_jsonb(t)->>'objective','') FROM app.tasks t
            WHERE wid=app.current_wid() AND bot_id=$1 AND ended_at IS NULL ORDER BY created_at,id LIMIT 1").bind(&b.id).fetch_one(self.connection()).await.map_err(db_error)?
        } else {
            Default::default()
        };
        Ok(Snapshot {
            revision: hash(&canonical(&scope)),
            counts: Counts {
                conversations,
                messages,
                todos,
                memories: impact.memories,
                routines: impact.routines,
            },
            blockers: impact.blockers(open, &status, &objective),
            stoppable: (open > 0 || impact.pending > 0) && impact.attachments == 0,
            open,
        })
    }
    pub async fn preview_bot(
        &mut self,
        links: &Ports,
        access: &Access,
        action: &str,
        id: &str,
        legacy: Option<&Value>,
    ) -> Result<Preview> {
        if !matches!(action, "delete" | "reset_memory" | "archive") {
            return Err(fail("无效操作"));
        }
        if action == "reset_memory" {
            local(access.platform.is_some())?
        }
        let bot = self.lock_bot(id).await?;
        if legacy.is_some() && bot.status != "active" {
            return Err(fail("助手已变化，请刷新"));
        }
        let s = self.bot_scope(links, &bot, action).await?;
        if let Some(data) = legacy {
            if s.open > 0 {
                return Err(fail("请先停止并核对该助手的未结束工作"));
            }
            if editor_version(data) != Some(bot.version) {
                return Err(fail("助手已变化，请刷新"));
            }
        }
        let ticket = Uuid::new_v4().to_string();
        let boot = self.fence().owner_boot();
        sqlx::query("INSERT INTO app.bot_previews(wid,id,bot_id,action,revision,owner_boot,expires_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6)")
        .bind(&ticket).bind(id).bind(action).bind(&s.revision).bind(boot).bind(now()+60000).execute(self.connection()).await.map_err(db_error)?;
        Ok(Preview {
            preview_id: ticket,
            name: bot.name,
            counts: s.counts,
            blocked: !s.blockers.is_empty(),
            blockers: s.blockers,
            stoppable: s.stoppable,
        })
    }
    pub async fn execute_bot(
        &mut self,
        links: &Ports,
        request: &str,
        ticket: &str,
        archive_id: Option<&str>,
    ) -> Result<Operation> {
        self.lock_workflow().await?;
        if let Some((previous,owner))=sqlx::query_as::<_,(String,String)>("SELECT preview_id,bot_id FROM app.bot_lifecycle_operations WHERE wid=app.current_wid() AND id=$1")
        .bind(request).fetch_optional(self.connection()).await.map_err(db_error)?{
        if previous!=ticket||archive_id.is_some_and(|id|owner!=id){return Err(error(409,"操作标识已使用"))}
        return self.bot_operation(request).await
    }
        let expired = || error(409, "确认已过期，请重新打开菜单");
        let boot = self.fence().owner_boot();
        let (id,action,revision,expires)=sqlx::query_as::<_,(String,String,String,i64)>("SELECT bot_id,action,revision,expires_at FROM app.bot_previews WHERE wid=app.current_wid() AND id=$1 AND owner_boot=$2 FOR UPDATE")
        .bind(ticket).bind(boot).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(expired)?;
        if expires <= now() {
            return Err(expired());
        }
        if archive_id.is_some_and(|bot| action != "archive" || bot != id) {
            return Err(changed());
        }
        let bot = self.lock_bot(&id).await?;
        // A ticket identifies the target. Recheck the actual resource, even
        // when the original HTTP request only carried opaque operation IDs.
        let operation = if archive_id.is_some() {
            Action::Archive
        } else {
            Action::Execute
        };
        let access = links.authorize(self, operation, Some(&id)).await?;
        if operation.owner_only() && !access.owner {
            return Err(error(403, "无权管理助手"));
        }
        if action == "reset_memory" {
            local(access.platform.is_some())?
        }
        let current = self.bot_scope(links, &bot, &action).await?;
        if current.revision != revision || !current.blockers.is_empty() {
            return Err(changed());
        }
        if expires <= now() {
            return Err(expired());
        }
        let archive = action == "archive";
        sqlx::query(
            "INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at,phase)
        VALUES(app.current_wid(),$1,$2,$3,$4,$5)",
        )
        .bind(request)
        .bind(ticket)
        .bind(&id)
        .bind(now())
        .bind(if archive { "done" } else { "references" })
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        if archive {
            links.update(self, &id, Update::Archive).await?;
            sqlx::query("UPDATE app.bots SET status='archived',version=version+1 WHERE wid=app.current_wid() AND id=$1")
            .bind(&id).execute(self.connection()).await.map_err(db_error)?;
            self.bot_change(
                links,
                &id,
                "agent.archive",
                json!({"version":bot.version+1}),
            )
            .await?;
        } else {
            let replacement = if action == "reset_memory" {
                Some(self.replace_bot(links, &bot).await?)
            } else {
                None
            };
            links
                .update(
                    self,
                    &id,
                    Update::Retire {
                        operation: request,
                        replacement: replacement.as_deref(),
                    },
                )
                .await?;
            sqlx::query("UPDATE app.bots SET status='deleted',version=version+1,memory_epoch=memory_epoch+1 WHERE wid=app.current_wid() AND id=$1")
            .bind(&id).execute(self.connection()).await.map_err(db_error)?;
            if let Some(fresh) = &replacement {
                sqlx::query("UPDATE app.bot_lifecycle_operations SET replacement_id=$2 WHERE wid=app.current_wid() AND id=$1")
                .bind(request).bind(fresh).execute(self.connection()).await.map_err(db_error)?;
            } else {
                sqlx::query(
                    "DELETE FROM app.agent_roles WHERE wid=app.current_wid() AND bot_id=$1",
                )
                .bind(&id)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            }
            self.bot_change(
                links,
                &id,
                &format!("agent.{action}"),
                json!({"operationId":request,"replacement":replacement}),
            )
            .await?;
            self.notify_on_commit(SWEEP);
        }
        sqlx::query("DELETE FROM app.bot_previews WHERE wid=app.current_wid() AND id=$1")
            .bind(ticket)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        self.bot_operation(request).await
    }
    async fn replace_bot(&mut self, links: &Ports, old: &Profile) -> Result<String> {
        let instructions = sqlx::query_scalar::<_, String>(
            "SELECT instructions FROM app.bots WHERE wid=app.current_wid() AND id=$1",
        )
        .bind(&old.id)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        let id = self
            .create_bot(
                links,
                &json!({"name":old.name,"instructions":instructions}),
                false,
            )
            .await?;
        sqlx::query("UPDATE app.bots b SET model_connection_id=o.model_connection_id,model_id=o.model_id,created_at=o.created_at
        FROM app.bots o WHERE o.wid=app.current_wid() AND b.wid=o.wid AND o.id=$1 AND b.id=$2").bind(&old.id).bind(&id).execute(self.connection()).await.map_err(db_error)?;
        for table in [
            "bot_policies",
            "bot_public_profiles",
            "bot_appearance",
            "agent_model_settings",
            "bot_skills",
            "agent_roles",
            "bot_projects",
        ] {
            sqlx::query(&format!(
                "DELETE FROM app.{table} WHERE wid=app.current_wid() AND bot_id=$1"
            ))
            .bind(&id)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            sqlx::query(&format!(
                "UPDATE app.{table} SET bot_id=$2 WHERE wid=app.current_wid() AND bot_id=$1"
            ))
            .bind(&old.id)
            .bind(&id)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        Ok(id)
    }
    pub async fn next_cleanup(&mut self) -> Result<Option<Work>> {
        self.lock_workflow().await?;
        let row=sqlx::query_as::<_,(String,String,String,String)>("SELECT id,bot_id,phase,page_cursor FROM app.bot_lifecycle_operations
      WHERE wid=app.current_wid() AND phase<>'done' AND retry_at<=$1 ORDER BY retry_at,created_at,id LIMIT 1 FOR UPDATE SKIP LOCKED")
        .bind(now()).fetch_optional(self.connection()).await.map_err(db_error)?;
        Ok(row.map(|(id, bot, phase, cursor)| Work {
            id,
            bot,
            phase,
            cursor,
        }))
    }
    pub async fn retry_cleanup(&mut self, w: &Work) -> Result<()> {
        sqlx::query("UPDATE app.bot_lifecycle_operations SET retry_at=$4 WHERE wid=app.current_wid() AND id=$1 AND phase=$2 AND page_cursor=$3")
        .bind(&w.id).bind(&w.phase).bind(&w.cursor).bind(now()+15000).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn clean_bot(&mut self, links: &Ports, w: &Work) -> Result<()> {
        self.lock_workflow().await?;
        let phase = Phase::parse(&w.phase)?;
        let retired = sqlx::query_scalar::<_, String>(
            "SELECT status FROM app.bots WHERE wid=app.current_wid() AND id=$1 FOR UPDATE",
        )
        .bind(&w.bot)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if retired != "deleted" {
            return Err(CoreError::Conflict);
        }
        let page = links
            .clean(
                self,
                Cleanup {
                    operation: &w.id,
                    bot: &w.bot,
                    phase,
                    cursor: &w.cursor,
                },
            )
            .await?;
        for key in page.objects {
            self.queue_object(Some(&w.id), &w.id, &key).await?;
        }
        if phase == Phase::Finish && page.next.is_none() {
            self.finish_bot(&w.bot, &w.id).await?
        }
        let (next, cursor) = match page.next {
            Some(cursor) => (w.phase.as_str(), cursor),
            None => (phase.next(), String::new()),
        };
        let n=sqlx::query("UPDATE app.bot_lifecycle_operations SET phase=$4,page_cursor=$5,retry_at=0 WHERE wid=app.current_wid() AND id=$1 AND phase=$2 AND page_cursor=$3")
        .bind(&w.id).bind(&w.phase).bind(&w.cursor).bind(next).bind(cursor).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n != 1 {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    async fn finish_bot(&mut self, bot: &str, operation: &str) -> Result<()> {
        // Never report completion if an adapter advanced without draining its
        // visible messages or a new task raced the retirement barrier.
        let blocked=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.message WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.tasks WHERE wid=app.current_wid() AND bot_id=$1 AND ended_at IS NULL)
      OR EXISTS(SELECT FROM app.conversations WHERE wid=app.current_wid() AND bot_id=$1 AND status<>'deleted')")
        .bind(bot).fetch_one(self.connection()).await.map_err(db_error)?;
        if blocked {
            return Err(CoreError::Conflict);
        }
        let old=sqlx::query_scalar::<_,String>("DELETE FROM app.bot_appearance WHERE wid=app.current_wid() AND bot_id=$1 RETURNING appearance_json")
        .bind(bot).fetch_optional(self.connection()).await.map_err(db_error)?;
        for table in [
            "bot_skills",
            "bot_projects",
            "bot_policies",
            "bot_public_profiles",
            "agent_model_settings",
        ] {
            sqlx::query(&format!(
                "DELETE FROM app.{table} WHERE wid=app.current_wid() AND bot_id=$1"
            ))
            .bind(bot)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        if let Some(value) = old.and_then(|s| serde_json::from_str(&s).ok())
            && let Some(id) = custom(&value)
        {
            self.drop_avatar(id, Some(operation)).await?;
        }
        sqlx::query("UPDATE app.bots SET name='',instructions='',model_connection_id=NULL,model_id=NULL WHERE wid=app.current_wid() AND id=$1 AND status='deleted'")
        .bind(bot).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}
impl<M: Send> PgTx<M> {
    pub async fn bot_cleanup_due(&mut self) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.bot_lifecycle_operations
            WHERE wid=app.current_wid() AND phase<>'done' AND retry_at<=$1)",
        )
        .bind(now())
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn bot_operation(&mut self, request: &str) -> Result<Operation> {
        let (replacement_id,phase,retry,pending,failed)=sqlx::query_as::<_,(Option<String>,String,i64,bool,bool)>(
        "SELECT replacement_id,phase,retry_at,
         EXISTS(SELECT FROM app.bot_lifecycle_objects WHERE wid=o.wid AND operation_id=o.id),
         EXISTS(SELECT FROM app.bot_lifecycle_objects WHERE wid=o.wid AND operation_id=o.id AND enqueue_at>0)
         OR EXISTS(SELECT FROM app.bot_object_cleanup c JOIN app.outbox x ON x.wid=c.wid AND x.effect_key=c.effect_key
          WHERE c.wid=o.wid AND c.operation_id=o.id AND (x.state IN ('unknown','failed') OR x.state='ready' AND (x.attempts>0 OR c.checks>0)))
        FROM app.bot_lifecycle_operations o WHERE wid=app.current_wid() AND id=$1")
        .bind(request).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||error(404,"操作不存在"))?;
        let status = if phase == "done" && !pending {
            "completed"
        } else if retry != 0 || failed {
            "needs_retry"
        } else {
            "cleaning"
        };
        Ok(Operation {
            operation_id: request.into(),
            replacement_id,
            status,
        })
    }
}
