//! D27 owns the input and business changes. D22 owns dispatch, acknowledgement
//! and retries. An organizer never receives a manager context.
use super::*;
use std::sync::Arc;
pub mod d22;

// Only D27 purposes with a legacy background equivalent can leave the
// workspace. Topic work (including correction) and deduplication use
// consolidate, reclassification uses migrate. D26 owns the library jobs.
pub(super) fn external_kind(kind: &str) -> bool {
    matches!(
        kind,
        "retain" | "topic" | "topic-correction" | "migrate" | "classes-v1" | "dedupe-v1"
    )
}

/// The model implementation never sees a work item addressed to an organizer.
pub struct Organized {
    pub model: Arc<Ports>,
    pub queue: Arc<dyn Organizer<PgWrite>>,
}
impl MemoryPorts<PgRead, PgWrite> for Organized {
    fn organizer(&self) -> Option<&dyn Organizer<PgWrite>> {
        Some(self.queue.as_ref())
    }
    fn finance<'a>(&'a self, tx: &'a mut PgRead, session: &'a str) -> Reply<'a, bool> {
        self.model.finance(tx, session)
    }
    fn allowed<'a>(&'a self, tx: &'a mut PgRead, bot: &'a str) -> Reply<'a, bool> {
        self.model.allowed(tx, bot)
    }
    fn reflect<'a>(&'a self, bot: &'a str, query: &'a str, facts: Vec<Value>) -> Reply<'a, Value> {
        self.model.reflect(bot, query, facts)
    }
    fn submit<'a>(&'a self, tx: &'a mut PgWrite, job: &'a Work) -> Reply<'a, ()> {
        Box::pin(async move {
            let Some(target) = job.organizer.as_deref() else {
                return self.model.submit(tx, job).await;
            };
            if !external_kind(&job.kind) {
                return Err(CoreError::Forbidden);
            }
            tx.lock_workflow().await?;
            tx.check_internal()?;
            let owner = match tx.context().principal() {
                Principal::User(user) => user.clone(),
                _ => OWNER.to_owned(),
            };
            if !self.queue.allowed(tx, &job.bot).await? {
                return Err(CoreError::Forbidden);
            }
            let status = self.queue.enqueue(tx, target, job).await?;
            if status != OrganizerState::Pending {
                let Some(row) = tx.organizer_work(&job.bot).await? else {
                    return Ok(());
                };
                if row["id"] != job.id
                    || row["organizer"] != target
                    || row["config_version"] != job.settings["version"]
                {
                    return Err(CoreError::Conflict);
                }
                if let Progress::Model(fresh) = tx
                    .settle_organizer(&owner, &row, self.queue.as_ref(), status)
                    .await?
                {
                    // This is already a new model attempt. An ambiguous
                    // result belongs to its new id, never to the D22 source.
                    tx.begin_item().await?;
                    let submitted = self.model.submit(tx, &fresh).await;
                    match tx.end_item(submitted).await? {
                        Err(CoreError::UnknownEffect | CoreError::Timeout) => {
                            exec!(
                                tx,
                                "UPDATE app.memory_work SET uncertain=true WHERE id=$1",
                                &fresh.id
                            );
                        }
                        other => other?,
                    }
                }
            }
            Ok(())
        })
    }
}

const OWNER: &str = "local-owner";
pub(super) enum Progress {
    Vacant,
    Waiting,
    Model(Box<Work>),
}

impl PgWrite {
    pub(super) async fn memory_organizer_available(
        &mut self,
        owner: &str,
        bot: &str,
    ) -> Result<bool> {
        Ok(val!(self,"SELECT EXISTS(SELECT FROM app.bots b JOIN app.external_bots e ON e.wid=b.wid AND e.bot_id=b.id
          WHERE b.wid=app.current_wid() AND b.id=$1 AND b.status='active' AND b.owner_user_id=$2
          AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='bots' AND h.id=b.id))",bot,owner))
    }
    pub(super) async fn organizer_work(&mut self, bot: &str) -> Result<Option<Value>> {
        Ok(opt!(
            self,
            "SELECT to_jsonb(w)-'wid' FROM app.memory_work w
            WHERE wid=app.current_wid() AND bot_id=$1 AND organizer IS NOT NULL FOR UPDATE",
            bot
        ))
    }

    // Round-robin with memory_due. The bounded candidate window includes
    // outstanding organizer work so one unresponsive bot cannot hide siblings.
    pub(super) async fn check_organizer(
        &mut self,
        owner: &str,
        bot: &str,
        queue: &dyn Organizer<PgWrite>,
    ) -> Result<Progress> {
        let Some(row) = self.organizer_work(bot).await? else {
            return Ok(Progress::Vacant);
        };
        let key = required(&row, "id", 128)?;
        let version = row["config_version"].as_i64().ok_or(CoreError::Internal)?;
        let Some(status) = queue.receipt(self, key, version).await? else {
            return Ok(Progress::Waiting);
        };
        self.settle_organizer(owner, &row, queue, status).await
    }

    async fn settle_organizer(
        &mut self,
        owner: &str,
        row: &Value,
        queue: &dyn Organizer<PgWrite>,
        status: OrganizerState,
    ) -> Result<Progress> {
        if status == OrganizerState::Pending {
            return Ok(Progress::Waiting);
        }
        let key = required(row, "id", 128)?;
        let bot = required(row, "bot_id", 100)?;
        let fresh = if status == OrganizerState::TaskUndelivered && queue.allowed(self, bot).await?
        {
            self.current_work(owner, row).await?
        } else {
            None
        };
        // Replacements are new immutable attempts. A late D22 receipt must
        // never claim the id now used by the model.
        if let Some(mut job) = fresh {
            job.id = id();
            job.organizer = None;
            if exec!(
                self,
                "UPDATE app.memory_work SET id=$2, organizer=NULL, uncertain=false, created_at=$3
                WHERE id=$1 AND bot_id=$4 AND organizer=$5 AND config_version=$6",
                key,
                &job.id,
                now(),
                bot,
                row["organizer"].as_str(),
                row["config_version"].as_i64()
            ) != 1
            {
                return Err(CoreError::Conflict);
            }
            return Ok(Progress::Model(Box::new(job)));
        }
        exec!(
            self,
            "DELETE FROM app.memory_work WHERE id=$1 AND bot_id=$2 AND organizer IS NOT NULL",
            key,
            bot
        );
        // Dropping a stale item does not advance its source cursor. Avoid
        // both an immediate wake-up and the zero-delay "made progress" loop.
        exec!(
            self,
            "UPDATE app.assistant_memory_settings SET next_attempt=greatest(next_attempt,$2)
              WHERE bot_id=$1",
            bot,
            now() + 5000
        );
        Ok(Progress::Waiting)
    }
}

/// Implement with the live D27 read permission, using only this transaction.
/// Both the source callback and the sender use this policy.
pub trait Access: Send + Sync {
    fn allowed<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Reply<'a, bool>;
}
pub struct MemorySource {
    pub access: Arc<dyn Access>,
}

pub enum Verdict {
    Applied,
    Dropped,
    Invalid(&'static str),
}

impl MemorySource {
    async fn load(
        &self,
        tx: &mut PgWrite,
        bot: &str,
        key: &str,
        version: i64,
    ) -> Result<Option<(Value, Work)>> {
        tx.lock_workflow().await?;
        let row: Option<Value> = opt!(
            tx,
            "SELECT to_jsonb(w)-'wid' FROM app.memory_work w
            JOIN app.bots b ON b.wid=w.wid AND b.id=w.organizer
            WHERE w.wid=app.current_wid() AND w.id=$1 AND w.config_version=$2 AND w.organizer=$3
            AND b.owner_user_id=$4 AND b.status='active' FOR UPDATE OF w",
            key,
            version,
            bot,
            OWNER
        );
        let Some(row) = row else { return Ok(None) };
        // Also reject persisted jobs created by older schedulers. Do this
        // before rebuilding a deletion review or touching its source rows.
        if !external_kind(string(&row, "kind"))
            || !tx.memory_organizer_available(OWNER, bot).await?
        {
            return Ok(None);
        }
        if !self
            .access
            .allowed(tx, required(&row, "bot_id", 100)?)
            .await?
        {
            return Ok(None);
        }
        Ok(tx.current_work(OWNER, &row).await?.map(|work| (row, work)))
    }

    pub async fn material(
        &self,
        tx: &mut PgWrite,
        bot: &str,
        key: &str,
        version: i64,
    ) -> Result<Option<(String, String)>> {
        match tx.context().principal() {
            Principal::Job(job) if job == "external.organizer" => {}
            Principal::ExternalBot(actor) if actor == bot => {}
            _ => return Err(CoreError::Forbidden),
        }
        let Some((_, work)) = self.load(tx, bot, key, version).await? else {
            return Ok(None);
        };
        material(&work).map(Some)
    }

    /// D22 invokes this only for an open item of the authenticated task.
    /// Protect partial writes and PgWrite's deferred effects even when the
    /// outer protocol savepoint only tracks database rows.
    pub async fn apply(
        &self,
        tx: &mut PgWrite,
        bot: &str,
        key: &str,
        version: i64,
        answer: &Value,
    ) -> Result<Verdict> {
        if !matches!(tx.context().principal(),Principal::ExternalBot(actor) if actor==bot) {
            return Err(CoreError::Forbidden);
        }
        let Some((row, work)) = self.load(tx, bot, key, version).await? else {
            return Ok(Verdict::Dropped);
        };
        if !answer.is_object()
            || ["failed", "pending", "unknown"]
                .iter()
                .any(|k| answer.get(*k).is_some())
        {
            return Ok(Verdict::Invalid("请提交整理结果"));
        }
        if matches!(work.kind.as_str(), "topic" | "topic-correction")
            && super::topics::oversized_topic(answer)
        {
            return Ok(Verdict::Invalid("请将主题正文精简到 400 Token 以内"));
        }
        tx.begin_item().await?;
        let result:Result<()>=async {
        if exec!(
            tx,
            "DELETE FROM app.memory_work WHERE id=$1 AND organizer=$2 AND config_version=$3 AND bot_id=$4",
            key,
            bot,
            version,
            &work.bot
        ) != 1
        {
            return Err(CoreError::Conflict);
        }
        tx.apply_memory_answer(OWNER,&row,&work,answer).await
        }.await;
        match tx.end_item(result).await? {
            Ok(()) => Ok(Verdict::Applied),
            Err(
                CoreError::Invalid
                | CoreError::Forbidden
                | CoreError::TooLarge
                | CoreError::Legacy { status: 400, .. },
            ) => Ok(Verdict::Invalid("结果格式或引用无效，请按说明修改")),
            Err(e) => Err(e),
        }
    }
}

/// Only the authorized rows enter the material. Never send configuration,
/// model connection identifiers, receipt metadata or a previous answer.
pub fn material(job: &Work) -> Result<(String, String)> {
    if !external_kind(&job.kind) {
        return Err(CoreError::Forbidden);
    }
    validate_outbound(&job.input)?;
    let instruction = match job.kind.as_str() {
        "retain" => {
            r#"提取有长期价值的事实和经验，忽略授权、临时要求和凭据。返回 {"items":[{"title":"标题","content":"内容","sources":["原消息id"],"about":"user|assistant|world","speaker":"user|assistant|tool"}]}。没有可记内容时返回空列表。"#
        }

        "topic" | "topic-correction" => {
            r#"将有依据的事实整理成一到三个主题。每条依据只用一次，正文不超过 400 Token。返回 {"topics":[{"title":"标题","body":"正文","summary":"简述","facts":["非目标依据id"]}]}。更新已有主题时补上 target 为真的主题 id。"#
        }
        "migrate" => {
            r#"筛掉过时或无依据的旧记忆，不得移除 protected 为真的条目。返回 {"retire":["需要移除的id"]}。"#
        }
        "classes-v1" => {
            r#"按讲述者和对象给每条记忆分类。返回 {"items":[{"id":"原id","about":"user|assistant|world","speaker":"user|assistant|tool","category":"类别"}]}。"#
        }
        "dedupe-v1" => {
            r#"判断两个主题是否同一件事。不同返回 {"same":false}。相同则合并到第一项，返回 {"same":true,"topics":[{"id":"第一项id","title":"标题","body":"正文","summary":"简述"}]}。"#
        }

        _ => return Err(CoreError::Internal),
    };
    Ok((instruction.to_owned(), canonical(&job.input)))
}
