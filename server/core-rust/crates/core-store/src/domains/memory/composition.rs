//! Transactional adapters shared by memory, the library and the organizer.
//! These do not open another connection or perform network I/O.
use super::*;
use crate::domains::conversations::Publication;
use core_domain::domains::library::{projects::folder, reminders};

const OWNER: &str = "local-owner";
pub struct WorkspaceMemory;

// All ordinary memory-enabled assistants with an active owner policy have
// memory.search (the same catalog rule as Workspace::tool_grants).
impl<M: Send> PgTx<M> {
    pub async fn memory_search_allowed(&mut self, bot: &str) -> Result<bool> {
        Ok(val!(self,"SELECT EXISTS(SELECT FROM app.bots b
          JOIN app.bot_policies p ON (p.wid,p.bot_id,p.workspace_id,p.owner_user_id)=(b.wid,b.id,b.workspace_id,b.owner_user_id)
          JOIN app.workspace_memory_settings s ON s.wid=b.wid AND s.id=1
          WHERE b.wid=app.current_wid() AND b.id=$1 AND b.status='active' AND b.workspace_id='personal'
            AND b.owner_user_id='local-owner' AND s.enabled=1
            AND NOT EXISTS(SELECT FROM app.external_bots x WHERE x.wid=b.wid AND x.bot_id=b.id)
            AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='bots' AND h.id=b.id))",bot))
    }

    pub async fn selected_memory_organizer(&mut self) -> Result<Option<String>> {
        self.check_manager(OWNER)?;
        Ok(opt!(
            self,
            "SELECT b.id FROM app.workspace_memory_settings s
            JOIN app.bots b ON b.wid=s.wid AND b.id=s.organizer_bot_id
            JOIN app.external_bots e ON e.wid=b.wid AND e.bot_id=b.id
            WHERE s.wid=app.current_wid() AND s.id=1 AND s.enabled=1 AND b.status='active'
              AND b.workspace_id='personal' AND b.owner_user_id='local-owner'
              AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='bots' AND h.id=b.id)"
        ))
    }

    async fn reminder_inputs(&mut self, state: &Value, at: i64) -> Result<reminders::Inputs> {
        self.check_manager(OWNER)?;
        if core_domain::domains::identity::finance_capability_scope(self.context()).is_some() {
            return Err(CoreError::Forbidden);
        }
        if let Some(id) = self.context().session().map(|s| s.id.clone())
            && self.is_finance_session(&id).await?
        {
            return Err(CoreError::Forbidden);
        }
        let options = &state["options"];
        let bot = string(options, "botId");
        let today = core_domain::zone::Zone::parse(string(options, "timeZone"))?
            .local_date(at)?
            .to_string();
        let mut out=reminders::Inputs {
            can_read:self.memory_search_allowed(bot).await?,
            todos:vals!(self,"SELECT jsonb_build_object('id',t.id,'version',t.version,'title',t.title,
                'status',t.status,'priority',t.priority,'updated_at',t.updated_at,
                'overdue',NOT t.undated AND t.due_date<>'' AND t.due_date<$1)
                FROM app.todos t WHERE t.wid=app.current_wid() AND t.owner_user_id='local-owner'
                AND t.status IN ('todo','review') AND t.deleted_at IS NULL
                AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.task_id)
                AND NOT EXISTS(SELECT FROM app.memory_pending_targets h WHERE h.wid=t.wid AND h.kind='tasks' AND h.target_id=t.task_id)
                ORDER BY t.updated_at,t.id",&today),
            unread_digest:val!(self,"SELECT EXISTS(SELECT FROM app.chat_visible m JOIN app.inbox i ON i.wid=app.current_wid() AND i.bot_id=m.bot_id
                WHERE m.bot_id=$1 AND m.owner_user_id='local-owner' AND m.seq>i.read_seq
                AND starts_with(m.source_key,'knowledge-reminder:') AND m.content NOT IN ('[已遗忘]','[已替换]'))",bot),
            ..Default::default()
        };
        out.todos
            .retain(|v| validate_content("", string(v, "title")).is_ok());
        if out.can_read && options["useTopics"] == true {
            let ids:Vec<String>=vals!(self,"SELECT topic_id FROM app.assistant_topics WHERE wid=app.current_wid() AND resident=1
                 AND sensitivity='normal' AND (bot_id=$1 OR owner='user') ORDER BY resident_at DESC,topic_id LIMIT 128",bot);
            if !ids.is_empty() {
                let reader = Reader {
                    owner: OWNER,
                    bot,
                    public: false,
                    search_allowed: true,
                };
                for v in self
                    .memory_rows(
                        &reader,
                        Pool::Memory,
                        &Filter {
                            ids: &ids,
                            exact: true,
                            ..Default::default()
                        },
                        128,
                    )
                    .await?
                {
                    if !ids.contains(&v.id) || validate_content(&v.title, &v.content).is_err() {
                        continue;
                    }
                    out.topics.push(v.title.clone());
                    out.pinned.push(
                        json!({"id":format!("memory:{}",v.id),"revision":v.version.to_string(),
                        "title":v.title,"text":v.content,"updatedAt":v.updated}),
                    );
                }
            }
        }
        Ok(out)
    }
}

impl organizer::Access for WorkspaceMemory {
    fn allowed<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Reply<'a, bool> {
        Box::pin(tx.memory_search_allowed(bot))
    }
}
impl<M: Send> reminders::Reader<PgTx<M>> for WorkspaceMemory {
    fn inputs<'a>(
        &'a self,
        tx: &'a mut PgTx<M>,
        state: &'a Value,
        at: i64,
    ) -> Reply<'a, reminders::Inputs> {
        Box::pin(tx.reminder_inputs(state, at))
    }
}
impl reminders::Publisher<PgWrite> for WorkspaceMemory {
    fn review<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        day: &'a str,
        stale: usize,
        conflicts: usize,
    ) -> Reply<'a, ()> {
        Box::pin(async move {
            tx.check_manager(OWNER)?;
            exec!(
                tx,
                "INSERT INTO app.memory_changes(wid,id,action,actor,entity,version,created_at)
                SELECT app.current_wid(),gen_random_uuid(),'memory.library.review',$2,$1,1,$3
                WHERE NOT EXISTS(SELECT FROM app.memory_changes WHERE wid=app.current_wid()
                    AND action='memory.library.review' AND entity=$1)",
                day,
                json!({"stale":stale,"conflicts":conflicts}).to_string(),
                now()
            );
            Ok(())
        })
    }
    fn publish<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        source: &'a str,
        content: &'a str,
        _at: i64,
    ) -> Reply<'a, bool> {
        Box::pin(async move {
            if !matches!(tx.context().principal(), Principal::Job(_))
                || !source.starts_with("knowledge-reminder:")
            {
                return Err(CoreError::Forbidden);
            }
            if !tx.memory_search_allowed(bot).await? {
                return Ok(false);
            }
            validate_content("", content)?;
            let prior: Option<String> = opt!(
                tx,
                "SELECT bot_id FROM app.message WHERE wid=app.current_wid() AND source_key=$1",
                source
            );
            if let Some(id) = prior {
                return Ok(id == bot);
            }
            tx.publish_chat(Publication {
                bot,
                role: "assistant",
                kind: "message",
                source,
                content,
                task: None,
                conversation: None,
                sender: None,
            })
            .await?;
            Ok(true)
        })
    }
}

impl PgWrite {
    /// Feed the D25 turn reader with folder keys, never a transcript or a
    /// device-supplied actor. The reader separately revalidates each turn.
    pub async fn memory_folders(
        &mut self,
        after: &str,
        limit: i64,
    ) -> Result<Vec<(String, String)>> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        let bot:Option<String>=opt!(self,"SELECT b.id FROM app.bots b JOIN app.bot_policies p ON p.wid=b.wid AND p.bot_id=b.id
            WHERE b.wid=app.current_wid() AND b.owner_user_id='local-owner' AND b.status='active' AND b.workspace_id='personal'
            AND NOT EXISTS(SELECT FROM app.external_bots e WHERE e.wid=b.wid AND e.bot_id=b.id)
            AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='bots' AND h.id=b.id) ORDER BY b.created_at,b.id LIMIT 1");
        let Some(bot) = bot else { return Ok(vec![]) };
        if !self.memory_search_allowed(&bot).await? {
            return Ok(vec![]);
        }
        let paths:Vec<String>=vals!(self,"SELECT DISTINCT s.cwd FROM app.cli_agent_sessions s
            WHERE s.wid=app.current_wid() AND s.hidden=0 AND s.cwd<>''
            AND NOT EXISTS(SELECT FROM app.group_cli_sessions g WHERE g.wid=s.wid AND g.session_key=s.key)
            AND NOT EXISTS(SELECT FROM app.cli_team_workers t WHERE t.wid=s.wid AND t.session_key=s.key)
            AND EXISTS(SELECT FROM app.cli_agent_turns t WHERE t.wid=s.wid AND t.session_key=s.key AND t.ended_at IS NOT NULL)");
        let names = paths
            .iter()
            .filter_map(|p| folder(p).0)
            .filter(|s| s.as_str() > after && validate_content("", s).is_ok())
            .collect::<std::collections::BTreeSet<_>>();
        Ok(names
            .into_iter()
            .take(limit.clamp(0, 32) as usize)
            .map(|k| (k, bot.clone()))
            .collect())
    }
}

// The providers own the same receipt keys used by D11/D12. Page by
// immutable call id, not by task count: one task can have many results.
const ROUTINE: &str = r#"WITH origins AS MATERIALIZED (
 SELECT routine_id FROM app.routine_origins WHERE wid=app.current_wid() AND task_id=ANY($1)
)
SELECT r.call_id FROM app.routine_tool_receipts r JOIN app.tool_calls c ON c.wid=r.wid AND c.id=r.call_id
WHERE r.wid=app.current_wid() AND r.result_json::jsonb<>'{"forgotten":true}'::jsonb
 AND (c.task_id=ANY($1) OR (c.tool_name IN ('routine.save','routine.toggle','routine.run')
 AND EXISTS(SELECT FROM origins o WHERE c.target_id=o.routine_id OR (c.tool_name='routine.save' AND 'tool:'||c.id=o.routine_id))))"#;
const JOB: &str = r#"SELECT r.call_id FROM app.job_tool_receipts r JOIN app.tool_calls c ON c.wid=r.wid AND c.id=r.call_id
WHERE r.wid=app.current_wid() AND r.result_json::jsonb<>'{"forgotten":true}'::jsonb AND c.task_id=ANY($1)"#;
const OLD_ANSWERS:&str=concat!("SELECT q.request||':'||q.attempt::text AS slot FROM app.memory_model_results q JOIN app.sync_head h USING(wid)
 WHERE q.wid=app.current_wid() AND q.reply IS NOT NULL AND (q.privacy<>h.privacy_epoch OR NOT EXISTS(SELECT FROM app.workspace_memory_settings s WHERE s.wid=q.wid AND s.id=1 AND s.enabled=1 AND q.config>=s.accept_from))
 UNION ALL SELECT '~attempt:'||a.id FROM app.knowledge_attempts a JOIN app.sync_head h USING(wid)
 WHERE a.wid=app.current_wid() AND a.status IN ('running','received')
 AND (a.privacy_epoch<>h.privacy_epoch OR NOT EXISTS(SELECT FROM app.workspace_memory_settings s WHERE s.wid=a.wid AND s.id=1 AND ",attempt_grant!(),"))");

impl ForgetHooks<PgWrite> for WorkspaceMemory {
    fn redact_page<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        page: ForgetPage<'a>,
    ) -> Reply<'a, ForgetBatch> {
        Box::pin(async move {
            let limit = i64::try_from(page.limit).map_err(|_| CoreError::Invalid)?;
            if limit == 0 || tx.batch_full() {
                return Err(CoreError::Busy);
            }
            let mut affected = 0;
            let mut after = page.after.to_owned();
            if page.stage == ForgetStage::Related {
                // Note purges run under a device claim before sync_head advances.
                // Revoke old encrypted results too, without opening their payload.
                let ids: Vec<String> = vals!(
                    tx,
                    &format!(
                        r#"SELECT slot FROM ({OLD_ANSWERS}) old WHERE slot COLLATE "C">$1 ORDER BY slot COLLATE "C" LIMIT $2"#
                    ),
                    page.after,
                    limit
                );
                for key in ids {
                    if tx.batch_full() {
                        break;
                    }
                    if let Some(id) = key.strip_prefix("~attempt:") {
                        tx.cancel_forgotten_knowledge(id).await?;
                    } else {
                        exec!(
                            tx,
                            "UPDATE app.memory_model_results SET reply=NULL,status='dropped' WHERE wid=app.current_wid() AND request||':'||attempt::text=$1 AND reply IS NOT NULL",
                            &key
                        );
                    }
                    after = key;
                    affected += 1;
                }
            } else {
                tx.check_manager(OWNER)?;
                let (query, table) = match page.stage {
                    ForgetStage::RoutineReceipts => (ROUTINE, "routine_tool_receipts"),
                    ForgetStage::JobReceipts => (JOB, "job_tool_receipts"),
                    _ => return Err(CoreError::Invalid),
                };
                let ids: Vec<String> = vals!(
                    tx,
                    &format!(
                        r#"{query} AND r.call_id COLLATE "C">$2 ORDER BY r.call_id COLLATE "C" LIMIT $3"#
                    ),
                    &page.plan.tasks,
                    page.after,
                    limit
                );
                for key in ids {
                    if tx.batch_full() {
                        break;
                    }
                    exec!(
                        tx,
                        &format!(
                            r#"UPDATE app.{table} SET result_json='{{"forgotten":true}}' WHERE wid=app.current_wid() AND call_id=$1"#
                        ),
                        &key
                    );
                    after = key;
                    affected += 1;
                }
            }
            if affected == 0 && tx.batch_full() {
                return Err(CoreError::Busy);
            }
            let next = (affected == page.limit || tx.batch_full()).then_some(after);
            Ok(ForgetBatch { affected, next })
        })
    }
    fn verify_forget<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        _: &'a str,
        plan: &'a ForgetPlan,
    ) -> Reply<'a, bool> {
        Box::pin(async move {
            let clear: bool = val!(tx, &format!("SELECT NOT EXISTS({OLD_ANSWERS})"));
            if plan.tasks.is_empty() {
                return Ok(clear);
            }
            tx.check_manager(OWNER)?;
            Ok(clear
                && val!(
                    tx,
                    &format!("SELECT NOT EXISTS({ROUTINE}) AND NOT EXISTS({JOB})"),
                    &plan.tasks
                ))
        })
    }
}

use core_domain::{
    domains::library::work::{Answer, Flight, Request},
    legacy_crypto::WorkspaceCipher,
};

fn worker<M: Send>(tx: &PgTx<M>) -> Result<()> {
    if matches!(tx.context().principal(),Principal::Job(name) if name=="workspace") {
        Ok(())
    } else {
        Err(CoreError::Forbidden)
    }
}

impl PgWrite {
    pub async fn queue_library_model(&mut self, input: Request<'_>) -> Result<Answer> {
        worker(self)?;
        if !self.memory_search_allowed(input.bot).await? {
            return Ok(Answer::Dropped);
        }
        validate_outbound(input.data)?;
        exec!(
            self,
            "INSERT INTO app.memory_model_results(wid,request,attempt,author,config,privacy,status,input_estimate)
            SELECT s.wid,$1,$2,$3,s.version,h.privacy_epoch,'queued',$4
            FROM app.workspace_memory_settings s JOIN app.sync_head h USING(wid)
            WHERE s.wid=app.current_wid() AND s.enabled=1 AND s.id=1
              AND NOT EXISTS(SELECT FROM app.library_recoveries r
                WHERE r.wid=s.wid AND r.request_key=$1 AND r.started_at=$2)
            ON CONFLICT DO NOTHING",
            input.key,
            input.version,
            input.bot,
            (tokens(input.instruction)+tokens(&canonical(input.data))) as i64
        );
        if !val!(
            self,
            "SELECT EXISTS(SELECT FROM app.memory_model_results WHERE wid=app.current_wid()
            AND request=$1 AND attempt=$2 AND author=$3 AND status<>'dropped')",
            input.key,
            input.version,
            input.bot
        ) {
            return Err(CoreError::Conflict);
        }
        self.notify_on_commit("knowledge.model");
        Ok(Answer::Pending)
    }
    pub async fn library_model_reply(
        &mut self,
        cipher: &WorkspaceCipher,
        f: &Flight,
    ) -> Result<Answer> {
        worker(self)?;
        if f.external {
            return Err(CoreError::Forbidden);
        }
        let row:Option<(String,String,Option<String>,bool)>=sqlx::query_as(
            "SELECT q.author,q.status,q.reply,coalesce(q.config>=s.accept_from AND q.privacy=h.privacy_epoch AND s.enabled=1
              AND NOT EXISTS(SELECT FROM app.knowledge_attempts a WHERE a.wid=q.wid AND a.lane='library'
                AND a.source_id=q.request AND a.source_version=q.attempt AND a.executor='muse'
                AND a.status='completed' AND a.settings_version<s.muse_from),false)
            FROM app.memory_model_results q JOIN app.sync_head h USING(wid)
            LEFT JOIN app.workspace_memory_settings s ON s.wid=q.wid AND s.id=1
            WHERE q.wid=app.current_wid() AND q.request=$1 AND q.attempt=$2")
            .bind(&f.key).bind(f.started).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((bot, status, body, live)) = row else {
            if val!(
                self,
                "SELECT EXISTS(SELECT FROM app.library_recoveries WHERE wid=app.current_wid()
                AND request_key=$1 AND started_at=$2)",
                &f.key,
                f.started
            ) {
                return Ok(Answer::Dropped);
            }
            return Ok(Answer::Pending);
        };
        if !live
            || !self.memory_search_allowed(&bot).await?
            || f.binding.as_ref().is_none_or(|b| b.author != bot)
        {
            return Ok(Answer::Dropped);
        }
        Ok(match status.as_str() {
            "ready" => {
                let value: Value =
                    cipher.decrypt_json(body.as_deref().ok_or(CoreError::Internal)?)?;
                if value["id"] != f.key || value["version"] != f.started || value["author"] != bot {
                    return Err(CoreError::Conflict);
                }
                Answer::Ready(value["result"].clone())
            }
            "failed" => Answer::Failed,
            "dropped" => Answer::Dropped,
            _ => Answer::Pending,
        })
    }
    pub async fn next_library_model(&mut self) -> Result<Option<(String, i64, String)>> {
        worker(self)?;
        // Once the consumer releases its flight, no later request can
        // obtain this answer. A crash after claim is not a retry signal.
        exec!(
            self,
            "WITH active AS MATERIALIZED (
            SELECT inflight FROM app.matter_state WHERE inflight<>'{}' UNION ALL
            SELECT inflight FROM app.library_drafts WHERE inflight<>'{}' UNION ALL
            SELECT inflight FROM app.matter_sorting WHERE inflight<>'{}' UNION ALL
            SELECT inflight FROM app.library_sort_wait WHERE inflight<>'{}'
        ) DELETE FROM app.memory_model_results WHERE ctid=ANY(ARRAY(
            SELECT q.ctid FROM app.memory_model_results q WHERE q.wid=app.current_wid()
            AND NOT EXISTS(SELECT FROM active a WHERE a.inflight->>'key'=q.request
            AND (a.inflight->>'started')::bigint=q.attempt) LIMIT 32))"
        );
        sqlx::query_as("SELECT request,attempt,author FROM app.memory_model_results WHERE wid=app.current_wid()
            AND status='queued' ORDER BY attempt,request LIMIT 1")
            .fetch_optional(self.connection()).await.map_err(db_error)
    }
    pub async fn set_library_model(
        &mut self,
        key: &str,
        version: i64,
        status: &str,
        ciphertext: Option<&str>,
    ) -> Result<bool> {
        worker(self)?;
        let updated = exec!(
            self,
            "UPDATE app.memory_model_results q SET status=$3,reply=$4
           WHERE wid=app.current_wid() AND request=$1 AND attempt=$2
           AND (status='queued' AND $3 IN ('sending','failed','dropped')
             OR status='sending' AND $3 IN ('ready','failed','unknown','dropped'))",
            key,
            version,
            status,
            ciphertext
        ) > 0;
        if updated && !matches!(status, "sending" | "unknown") {
            self.library_reconciled_attempt(key, version).await?;
        }
        Ok(updated)
    }
    pub async fn next_memory_model(&mut self) -> Result<Option<Work>> {
        worker(self)?;
        let Some(key):Option<String>=opt!(self,"SELECT id FROM app.memory_work WHERE wid=app.current_wid()
            AND organizer IS NULL AND NOT uncertain ORDER BY created_at,id LIMIT 1 FOR UPDATE SKIP LOCKED")
            else{return Ok(None)};
        self.memory_model_input(&key, false).await
    }
    pub async fn memory_model_input(&mut self, key: &str, claimed: bool) -> Result<Option<Work>> {
        worker(self)?;
        let Some(row):Option<Value>=opt!(self,"SELECT to_jsonb(w)-'wid' FROM app.memory_work w
             WHERE wid=app.current_wid() AND organizer IS NULL AND id=$1 AND uncertain=$2 FOR UPDATE",key,claimed)
            else{return Ok(None)};
        if self.memory_search_allowed(string(&row, "bot_id")).await?
            && let Some(job) = self.current_work(OWNER, &row).await?
        {
            return Ok(Some(job));
        }
        // Only discard a stale attempt. The independent review and all
        // source cursors remain pending until authorized again.
        exec!(
            self,
            "DELETE FROM app.memory_work WHERE wid=app.current_wid() AND id=$1 AND organizer IS NULL",
            key
        );
        Ok(None)
    }
    pub async fn mark_memory_model_sending(&mut self, id: &str) -> Result<()> {
        worker(self)?;
        if exec!(
            self,
            "UPDATE app.memory_work SET uncertain=true WHERE wid=app.current_wid() AND id=$1
            AND organizer IS NULL AND NOT uncertain",
            id
        ) != 1
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
}

use crate::domains::models::Receipt;
use crate::postgres::registration::{self, Registration};
use core_domain::access::RequestHash;

impl MemoryPorts<PgRead, PgWrite> for WorkspaceMemory {
    fn finance<'a>(&'a self, tx: &'a mut PgRead, id: &'a str) -> Reply<'a, bool> {
        Box::pin(async move {
            Ok(
                core_domain::domains::identity::finance_capability_scope(tx.context()).is_some()
                    || tx.is_finance_session(id).await?,
            )
        })
    }
    fn allowed<'a>(&'a self, tx: &'a mut PgRead, bot: &'a str) -> Reply<'a, bool> {
        Box::pin(tx.memory_search_allowed(bot))
    }
    fn reflect<'a>(&'a self, _: &'a str, _: &'a str, _: Vec<Value>) -> Reply<'a, Value> {
        // This adapter only services new local work created in a registration.
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn submit<'a>(&'a self, tx: &'a mut PgWrite, job: &'a Work) -> Reply<'a, ()> {
        Box::pin(async move {
            worker(tx)?;
            if job.organizer.is_some() || !tx.memory_search_allowed(&job.bot).await? {
                return Err(CoreError::Forbidden);
            }
            if !val!(
                tx,
                "SELECT EXISTS(SELECT FROM app.memory_work WHERE wid=app.current_wid()
                AND id=$1 AND bot_id=$2 AND kind=$3 AND organizer IS NULL AND NOT uncertain)",
                &job.id,
                &job.bot,
                &job.kind
            ) {
                return Err(CoreError::Conflict);
            }
            tx.notify_on_commit("knowledge.model");
            Ok(())
        })
    }
}

pub enum ModelTarget<'a> {
    Reflect,
    Memory(&'a str),
    Library(&'a str, i64, &'a WorkspaceCipher),
}
pub struct ModelReceipt<'a> {
    pub id: &'a str,
    pub bot: &'a str,
    pub target: ModelTarget<'a>,
    pub usage: Receipt<'a>,
    pub answer: Option<&'a Value>,
}
impl registration::sealed::Sealed for ModelReceipt<'_> {}
impl Registration for ModelReceipt<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        worker(tx)?;
        let u = &self.usage;
        let (kind, key, version) = match self.target {
            ModelTarget::Memory(k) => ("memory", k, 0),
            ModelTarget::Library(k, v, _) => ("library", k, v),
            ModelTarget::Reflect => ("reflect", "", 0),
        };
        let digest = RequestHash::of(
            canonical(&json!([
                self.bot,
                kind,
                key,
                version,
                u.status,
                u.input,
                u.output,
                u.read,
                u.write,
                self.answer
            ]))
            .as_bytes(),
        );
        if tx
            .accept_delivery("knowledge.model", self.id, digest, self.id)
            .await?
            .is_some()
        {
            return Ok(());
        }
        // The durable callback has already settled usage. Its transition and
        // the actual edit commit together, even after a process restart.
        let staged: Option<bool> = if kind == "reflect" {
            None
        } else {
            opt!(tx,concat!("UPDATE app.knowledge_attempts a SET
                status=CASE WHEN $5='succeeded' THEN 'completed' WHEN $5='unknown' THEN 'unknown' ELSE 'failed' END,
                finished_at=$6,envelope=NULL
              WHERE a.wid=app.current_wid() AND a.id=$1 AND a.status='received'
                AND a.lane=$2 AND a.source_id=$3 AND a.source_version=$4 AND a.bot_id=$7
              RETURNING EXISTS(SELECT FROM app.workspace_memory_settings s JOIN app.sync_head h ON h.wid=s.wid
                WHERE s.wid=a.wid AND s.id=1 AND h.privacy_epoch=a.privacy_epoch
                  AND ",attempt_grant!(),")"),
                self.id,kind,key,version,u.status,now(),self.bot)
        };
        if staged == Some(false) {
            exec!(
                tx,
                "UPDATE app.knowledge_attempts SET status='cancelled' WHERE wid=app.current_wid() AND id=$1",
                self.id
            );
            match self.target {
                ModelTarget::Memory(k) => {
                    exec!(
                        tx,
                        "DELETE FROM app.memory_work WHERE wid=app.current_wid() AND id=$1 AND organizer IS NULL AND uncertain",
                        k
                    );
                }
                ModelTarget::Library(k, v, _) => {
                    tx.set_library_model(k, v, "dropped", None).await?;
                }
                ModelTarget::Reflect => {}
            }
            return Ok(());
        }
        if staged.is_none()
            && !tx
                .finish_usage(
                    self.id,
                    Receipt {
                        status: u.status,
                        input: u.input,
                        output: u.output,
                        read: u.read,
                        write: u.write,
                    },
                    None,
                )
                .await?
        {
            return Err(CoreError::Conflict);
        }
        if u.status == "unknown" {
            if let ModelTarget::Library(k, v, _) = self.target {
                tx.set_library_model(k, v, "unknown", None).await?;
            }
            return Ok(());
        }
        let mut adjusted: Option<&str> = None;
        match self.target {
            ModelTarget::Reflect => {}
            ModelTarget::Memory(id) => {
                if let Some(current) = tx.memory_model_input(id, true).await? {
                    if current.bot != self.bot {
                        return Err(CoreError::Forbidden);
                    }
                    let failed = json!({"failed":true});
                    tx.begin_item().await?;
                    let applied = tx
                        .memory_complete(
                            OWNER,
                            id,
                            self.answer.unwrap_or(&failed),
                            &WorkspaceMemory,
                        )
                        .await;
                    match tx.end_item(applied).await? {
                        Ok(true) => {}
                        Ok(false) => {
                            adjusted = Some(
                                if current.kind == "topic"
                                    && self.answer.is_some_and(super::topics::oversized_topic)
                                {
                                    "correcting"
                                } else {
                                    "failed"
                                },
                            )
                        }
                        // Only the answer-validation savepoint is recoverable here.
                        // An authorization mismatch above must abort registration.
                        Err(
                            CoreError::Invalid
                            | CoreError::Forbidden
                            | CoreError::TooLarge
                            | CoreError::Legacy {
                                status: 400 | 422, ..
                            },
                        ) => {
                            tx.memory_complete(OWNER, id, &failed, &WorkspaceMemory)
                                .await?;
                            adjusted = Some("failed");
                        }
                        Err(error) => return Err(error),
                    }
                    tx.notify_on_commit("memory.due");
                } else {
                    adjusted = Some("cancelled");
                }
            }
            ModelTarget::Library(id, v, cipher) => {
                let (status, body) = if !tx.memory_search_allowed(self.bot).await?
                    || tx.library_model_attempt(self.bot, id, v).await?.is_none()
                {
                    ("dropped", None)
                } else if let Some(value) = self.answer {
                    (
                        "ready",
                        Some(cipher.encrypt_json(
                            &json!({"id":id,"version":v,"author":self.bot,"result":value}),
                        )?),
                    )
                } else {
                    ("failed", None)
                };
                if !tx.set_library_model(id, v, status, body.as_deref()).await?
                    || status == "dropped"
                {
                    adjusted = Some("cancelled");
                } else if status == "failed" {
                    adjusted = Some("failed");
                }
            }
        }
        if staged == Some(true)
            && let Some(status) = adjusted
        {
            exec!(
                tx,
                "UPDATE app.knowledge_attempts SET status=$2 WHERE wid=app.current_wid() AND id=$1",
                self.id,
                status
            );
        }
        Ok(())
    }
}

impl PgRead {
    /// D03 calls on its existing repeatable-read snapshot. Fetch the same
    /// authorized documents as D27, never their version history or receipts.
    pub async fn memory_state_documents(
        &mut self,
        full: bool,
        bot: Option<&str>,
    ) -> Result<Vec<Value>> {
        if !matches!(self.context().principal(), Principal::User(id) if id==OWNER) {
            return Err(CoreError::Forbidden);
        }
        let session = self
            .context()
            .session()
            .ok_or(CoreError::Forbidden)?
            .id
            .clone();
        if core_domain::domains::identity::finance_capability_scope(self.context()).is_some()
            || self.is_finance_session(&session).await?
        {
            return Ok(Vec::new());
        }
        let sql=format!("SELECT jsonb_build_object('id',d.id,'scope',d.scope,'bot_id',d.bot_id,
            'title',d.title,'version',d.version,'updated_at',d.updated_at)
            || CASE WHEN $3 THEN jsonb_build_object('content',c.content) ELSE '{{}}'::jsonb END
            FROM app.memory_documents d JOIN app.memory_content c ON c.wid=d.wid AND c.document_id=d.id
            WHERE {DOCUMENT_VISIBLE} AND (d.scope='workspace' OR (($4::text IS NULL OR d.bot_id=$4)
                AND EXISTS(SELECT FROM app.bots b WHERE b.wid=d.wid AND b.id=d.bot_id AND b.status='active'
                    AND b.owner_user_id=d.owner_user_id AND b.workspace_id=d.workspace_id)
                AND NOT EXISTS(SELECT FROM app.memory_blocked f WHERE f.kind='bots' AND f.id=d.bot_id)))
              AND (d.book_id IS NULL OR EXISTS(SELECT FROM app.kb_books b
                WHERE b.wid=d.wid AND b.id=d.book_id AND b.owner_user_id=d.owner_user_id AND b.status='active'
                AND b.workspace_id=d.workspace_id AND b.scope=d.scope AND b.bot_id IS NOT DISTINCT FROM d.bot_id
                AND NOT EXISTS(SELECT FROM app.memory_blocked f WHERE f.kind='kbBooks' AND f.id=b.id)))
            ORDER BY d.updated_at DESC,d.id");
        Ok(vals!(self, &sql, OWNER, false, full, bot))
    }
}
