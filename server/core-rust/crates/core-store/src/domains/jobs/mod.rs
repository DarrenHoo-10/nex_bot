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
mod recovery;
mod rounds;
mod settlement;
mod state;
#[cfg(all(test, feature = "test-support"))]
mod tests;
mod tool;

// Scope fragments are static SQL. Keep identity filters inside the latest-round
// lookups and only construct JSON for rows selected by the outer page.
fn selection(scope: &'static str, tail: &'static str) -> String {
    let facts = include_str!("facts.sql").replace("/*scope*/", scope);
    format!("{facts}\n{tail}")
}
fn page_query() -> String {
    // activity is the greatest of these timestamps and the latest task/report.
    // Narrow historical ranges before probing those two tables for each job.
    selection("AND j.bot_id=$2 AND j.created_at<$7 AND (j.progress_at IS NULL OR j.progress_at<$7)
        AND (j.stopped_at IS NULL OR j.stopped_at<$7) AND ($3::text IS NULL OR EXISTS(SELECT FROM app.agent_topic_children ch
        WHERE ch.wid=j.wid AND ch.root_conversation_id=$3 AND ch.conversation_id=j.conversation_id))",
        "SELECT to_jsonb(j)-'wid' FROM jobs j WHERE NOT hidden AND ($4='all' OR history=($4='history'))
        AND ($5='' OR CASE WHEN stage='queued' AND task_id=ANY($10::text[]) THEN 'running' ELSE stage END=$5) AND activity>=$6 AND activity<$7
        ORDER BY coalesce(archived_at,activity) DESC,legacy_seq DESC LIMIT $8 OFFSET $9")
}
fn snapshot_query() -> String {
    selection("",", cards AS (
        (SELECT * FROM jobs WHERE NOT history AND NOT hidden)
        UNION ALL (SELECT * FROM jobs WHERE history AND NOT hidden ORDER BY created_at DESC,legacy_seq DESC LIMIT 50)
    )
    SELECT ARRAY(SELECT to_jsonb(c)-'wid' FROM cards c ORDER BY created_at DESC,legacy_seq DESC),
           ARRAY(SELECT bot_id FROM jobs WHERE history AND NOT hidden GROUP BY bot_id ORDER BY max(created_at) DESC,bot_id)")
}

impl<M: Send> PgTx<M> {
    /// The owner's main prompt never spans topic jobs. Use the same stage
    /// and archive predicates as job.list without materializing private briefs.
    pub(in crate::domains) async fn prompt_jobs(&mut self, bot: &str) -> Result<Vec<Value>> {
        trusted(self.context())?;
        let query = selection(
            "AND j.bot_id=$2 AND NOT EXISTS(SELECT FROM app.agent_topic_children ch
              WHERE (ch.wid,ch.conversation_id)=(j.wid,j.conversation_id))",
            "SELECT jsonb_strip_nulls(jsonb_build_object('id',id,'title',title,'stage',stage,
               'progress',nullif(progress,''),'question',CASE WHEN stage='question' THEN question END))
             FROM jobs j WHERE NOT history AND NOT hidden AND title<>'[已遗忘]'
               AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='tasks' AND h.id IN (j.task_id,j.origin_task_id))
             ORDER BY created_at,legacy_seq",
        );
        sqlx::query_scalar(&query)
            .bind(self.context().wid())
            .bind(bot)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }

    async fn jobs(
        &mut self,
        port: &dyn Reader<Self>,
        bot: Option<&str>,
        id: Option<&str>,
        split: Option<&str>,
    ) -> Result<Vec<Job>> {
        trusted(self.context())?;
        let rows: Vec<Value> = sqlx::query_scalar(&selection(
            "AND ($2::text IS NULL OR j.bot_id=$2) AND ($3::text IS NULL OR j.id=$3) AND ($4::text IS NULL OR j.split_id=$4)",
            "SELECT to_jsonb(f)-'wid' FROM facts f ORDER BY split_position,legacy_seq"))
            .bind(self.context().wid())
            .bind(bot)
            .bind(id)
            .bind(split)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        self.project_jobs(port, rows).await
    }
    async fn project_jobs(
        &mut self,
        port: &dyn Reader<Self>,
        rows: Vec<Value>,
    ) -> Result<Vec<Job>> {
        let mut jobs = Vec::with_capacity(rows.len());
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

        Ok(jobs)
    }
    pub async fn job(&mut self, port: &dyn Reader<Self>, id: &str) -> Result<Job> {
        self.jobs(port, None, Some(id), None)
            .await?
            .pop()
            .ok_or_else(|| invalid(MISSING))
    }
    pub async fn job_snapshot(&mut self, port: &dyn Reader<Self>) -> Result<Value> {
        trusted(self.context())?;
        let (rows, history): (Vec<Value>, Vec<String>) = sqlx::query_as(&snapshot_query())
            .bind(self.context().wid())
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        let views = self
            .project_jobs(port, rows)
            .await?
            .into_iter()
            .map(|j| j.view)
            .collect::<Vec<_>>();
        Ok(json!({"jobs":views,"historyBotIds":history}))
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
        trusted(self.context())?;
        let workers = if matches!(stage, "queued" | "running") {
            port.worker_tasks(self).await?
        } else {
            vec![]
        };
        let mut rows: Vec<Value> = sqlx::query_scalar(&page_query())
            .bind(self.context().wid())
            .bind(bot)
            .bind(topic)
            .bind(scope)
            .bind(stage)
            .bind(since)
            .bind(until)
            .bind((limit + 1) as i64)
            .bind(offset as i64)
            .bind(workers)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        let next = (rows.len() > limit).then_some(offset + limit);
        rows.truncate(limit);
        let items = self
            .project_jobs(port, rows)
            .await?
            .into_iter()
            .map(|j| j.view)
            .collect::<Vec<_>>();
        Ok(json!({"jobs":items,"nextOffset":next}))
    }
    pub async fn job_detail(&mut self, port: &dyn Reader<Self>, id: &str) -> Result<Value> {
        let job = self.job(port, id).await?;
        if job.raw["hidden"] == true {
            return Err(invalid(MISSING));
        }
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
        self.lock_workflow().await?;
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
}
