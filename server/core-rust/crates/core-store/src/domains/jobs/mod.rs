use crate::{
    ReadTx,
    postgres::{PgTx, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result,
    domains::{
        jobs::*,
        routines::{failure, integer, trusted},
        todos::{invalid, optional, text},
        vault::VaultKey,
    },
};
use serde_json::{Value, json};
use uuid::Uuid;
mod archive;
mod rounds;
mod settlement;
#[cfg(all(test, feature = "test-support"))]
mod tests;
mod tool;
impl<M: Send> PgTx<M> {
    async fn jobs(
        &mut self,
        port: &dyn Reader<Self>,
        bot: Option<&str>,
        id: Option<&str>,
        split: Option<&str>,
    ) -> Result<Vec<Job>> {
        trusted(self.context())?;
        let rows: Vec<Value> = sqlx::query_scalar(include_str!("facts.sql"))
            .bind(self.context().wid())
            .bind(bot)
            .bind(id)
            .bind(split)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        let mut jobs = Vec::new();
        for r in rows {
            let facts = port
                .facts(
                    self,
                    get(&r, "conversation_id")?,
                    r["task_id"].as_str(),
                    r["waiting_for"].as_str(),
                )
                .await?;
            jobs.push(project(r, facts)?);
        }
        if split.is_some() {
            jobs.sort_by_key(|j| j.raw["split_position"].as_i64())
        }
        Ok(jobs)
    }
    pub async fn job(&mut self, port: &dyn Reader<Self>, id: &str) -> Result<Job> {
        self.jobs(port, None, Some(id), None)
            .await?
            .pop()
            .ok_or_else(|| invalid(MISSING))
    }
    pub async fn job_snapshot(&mut self, port: &dyn Reader<Self>) -> Result<Value> {
        let mut history = Vec::new();
        let mut jobs = Vec::new();
        let mut recent = 0;
        for job in self.jobs(port, None, None, None).await? {
            if job.history {
                if job.raw["hidden"] == true {
                    continue;
                }
                if !history.contains(&job.view["botId"]) {
                    history.push(job.view["botId"].clone())
                }
                if recent >= 50 {
                    continue;
                }
                recent += 1;
            }
            jobs.push(job.view)
        }
        Ok(json!({"jobs":jobs,"historyBotIds":history}))
    }
    pub async fn job_page(
        &mut self,
        port: &dyn Reader<Self>,
        bot: &str,
        args: &Value,
        topic: Option<&str>,
    ) -> Result<Value> {
        let scope = if args["scope"].is_null() {
            "active"
        } else {
            args["scope"].as_str().unwrap_or("")
        };
        if !matches!(scope, "active" | "history" | "all") {
            return Err(invalid("任务范围无效"));
        }
        let number = |k: &str, fallback: i64| {
            if args[k].is_null() {
                Ok(fallback)
            } else {
                integer(&args[k])
                    .filter(|n| *n >= 0)
                    .ok_or_else(|| invalid("任务分页或时间范围无效"))
            }
        };
        let limit = number("limit", 25)?.clamp(1, 50) as usize;
        let offset = number("offset", 0)? as usize;
        let since = number("since", 0)?;
        let until = number("until", 9007199254740991)?;
        let stage = if args["stage"].is_null() {
            ""
        } else {
            text(&args["stage"], 24)?
        };
        let mut jobs = self.jobs(port, Some(bot), None, None).await?;
        jobs.retain(|j| {
            j.raw["hidden"] != true
                && (scope == "all" || j.history == (scope == "history"))
                && (stage.is_empty() || j.view["stage"] == stage)
                && j.raw["activity"]
                    .as_i64()
                    .is_some_and(|at| (since..until).contains(&at))
                && topic.is_none_or(|t| j.facts.topic.as_deref() == Some(t))
        });
        jobs.sort_by_key(|j| {
            std::cmp::Reverse((
                j.raw["archived_at"].as_i64().or(j.raw["activity"].as_i64()),
                j.raw["legacy_seq"].as_i64(),
            ))
        });
        let next = (jobs.len() > offset + limit).then_some(offset + limit);
        let items = jobs
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|j| j.view)
            .collect::<Vec<_>>();
        Ok(json!({"jobs":items,"nextOffset":next}))
    }
    pub async fn job_detail(&mut self, port: &dyn Reader<Self>, id: &str) -> Result<Value> {
        let job = self.job(port, id).await?;
        let conversation = get(&job.raw, "conversation_id")?;
        let mut detail = port.transcript(self, conversation).await?;
        let ids:Vec<String>=sqlx::query_scalar("SELECT t.id FROM app.tasks t WHERE t.wid=$1 AND t.conversation_id=$2
            AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id)")
            .bind(self.context().wid()).bind(conversation).fetch_all(self.connection()).await.map_err(db_error)?;
        let visible = |v: &Value| {
            v["task_id"]
                .as_str()
                .is_some_and(|t| ids.iter().any(|id| id == t))
        };
        detail.tasks.retain(|v| {
            v["id"]
                .as_str()
                .is_some_and(|t| ids.iter().any(|id| id == t))
        });
        detail.messages.retain(visible);
        detail.steps.retain(visible);
        for task in &mut detail.tasks {
            if task["status"] == "failed"
                && let Some(reason) = task["result_summary"].as_str()
            {
                task["result_summary"] = json!(failure(reason))
            }
        }
        for m in &mut detail.messages {
            if m["role"] == "system"
                && let Some(reason) = m["content"].as_str()
            {
                m["content"] = json!(failure(reason))
            }
        }
        let mut reports:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(r)-'wid'-'job_id'-'waiting_for'-'detail'-'legacy_seq' FROM app.agent_job_reports r
            WHERE wid=$1 AND job_id=$2 AND task_id=ANY($3) ORDER BY created_at,legacy_seq,id")
            .bind(self.context().wid()).bind(id).bind(ids).fetch_all(self.connection()).await.map_err(db_error)?;
        for r in &mut reports {
            if r["state"] == "failed" {
                r["summary"] = json!(failure(get(r, "summary")?))
            }
        }
        let current = detail.tasks.last();
        if current.is_none_or(|t| t["id"] != job.view["taskId"]) {
            detail.streaming.clear()
        }
        Ok(
            json!({"job":job.view,"task":current,"tasks":detail.tasks,"messages":detail.messages,"steps":detail.steps,"reports":reports,"streaming":detail.streaming}),
        )
    }
    pub async fn job_visual(&mut self, port: &dyn Reader<Self>, id: &str) -> Result<Value> {
        trusted(self.context())?;
        let bad = || invalid("画面不存在");
        let (conv, visual) = port.visual(self, id).await?.ok_or_else(bad)?;
        let ok:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.agent_jobs j JOIN app.bots b ON b.wid=j.wid AND b.id=j.bot_id
            WHERE j.wid=$1 AND j.conversation_id=$2 AND b.status<>'deleted' AND b.owner_user_id='local-owner')")
            .bind(self.context().wid()).bind(conv).fetch_one(self.connection()).await.map_err(db_error)?;
        if !ok {
            return Err(bad());
        }
        if let Some(html) = visual["html"].as_str() {
            return Ok(json!({"html":html}));
        }
        if let Some(url) = visual["image"]
            .as_str()
            .filter(|url| url.starts_with("/api/attachments/"))
        {
            return Ok(json!({"image":url}));
        }
        Err(bad())
    }
}
impl PgWrite {
    async fn job_lock(&mut self) -> Result<i64> {
        trusted(self.context())?;
        // Todo.start already holds this lock. Always use the same order for settlement.
        self.todo_lock().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('jobs:'||$1::uuid::text,0))")
            .bind(self.context().wid())
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
}
