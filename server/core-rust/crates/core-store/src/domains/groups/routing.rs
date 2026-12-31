//! An owner turn always gets a fresh authority root. A work binding shares
//! context across roots, never the authority, budget, or consent of a turn.
use super::*;
use std::time::SystemTime;
use work::{WorkCandidate, shortlist};

// Keep the locally masked beginning and end of long requests. The middle of
// a pasted document should not crowd out the question or the actual goal.
pub(super) fn routing_message(message: &str) -> String {
    if message.chars().count() <= 1200 {
        return message.to_owned();
    }
    let start: String = message.chars().take(840).collect();
    let tail = message
        .char_indices()
        .rev()
        .nth(358)
        .map(|(i, _)| i)
        .unwrap_or(0);
    format!("{start}…{}", &message[tail..])
}

pub(super) fn now_ms() -> i64 {
    SystemTime::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_millis() as i64
}

pub(super) fn view(work: &WorkCandidate) -> Value {
    json!({"id":work.id,"title":work.title,"goal":work.goal,
        "status":work.status,"updatedAt":work.updated_at})
}

fn status(input: &Value) -> Result<&str> {
    match input["status"].as_str() {
        Some(s @ ("active" | "waiting" | "completed" | "archived")) => Ok(s),
        _ => Err(invalid("工作状态无效")),
    }
}

impl PgRead {
    /// A read-only, owner-scoped preflight. Drop this transaction before
    /// awaiting the classifier. Explicit links and retries never need Jev.
    pub async fn prepare_group_work(
        &mut self,
        key: &VaultKey,
        input: &Value,
    ) -> Result<Option<WorkInput>> {
        if !matches!(self.context().principal(), Principal::User(id) if id=="local-owner")
            || self.context().session().is_none()
        {
            return Err(CoreError::Forbidden);
        }
        if !input["workId"].is_null()
            || !input["quoteId"].is_null()
            || !input["discuss"].is_null()
            || input["assign"] == true
            || input["content"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty())
        {
            return Ok(None);
        }
        let group = text(&input["groupId"], 100)?;
        let client = text(&input["clientId"], 200)?;
        let message = text(&input["content"], 16000)?;
        let wid = self.context().wid();
        let raw: Option<(String,i64)> = sqlx::query_as(
            "SELECT g.rules,h.privacy_epoch FROM app.native_groups g JOIN app.sync_head h USING(wid)
             WHERE g.wid=$1 AND g.id=$2 AND g.archived=0
             AND NOT EXISTS(SELECT FROM app.group_receipts WHERE wid=$1 AND actor='owner' AND operation_id=$3)
             AND EXISTS(SELECT FROM app.group_members WHERE wid=$1 AND group_id=g.id)"
        ).bind(wid).bind(group).bind(client).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((raw, privacy_epoch)) = raw else {
            return Ok(None);
        };
        let routing = rules(Some(&decode(&raw)?), &self.group_defaults().await?["rules"])?;
        let masks = self.vault_masks(key).await?;
        let message = routing_message(&masks.redact(message));
        let rows: Vec<(i64, bool, String)> = sqlx::query_as(
            "SELECT seq,sender_id IS NULL,content FROM app.group_messages
             WHERE wid=$1 AND group_id=$2 AND deleted_at IS NULL ORDER BY seq DESC LIMIT $3",
        )
        .bind(wid)
        .bind(group)
        .bind(num(&routing, "history")?.min(5))
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let through_seq = rows.first().map_or(0, |r| r.0);
        let recent = rows
            .into_iter()
            .rev()
            .map(|(_, owner, body)| {
                let who = if owner { "主人" } else { "助手" };
                format!("{who} {}", prefix(&masks.redact(&body), 160))
            })
            .collect();
        let now = now_ms();
        // Deep searches belong to an explicit work.search or a reference
        // to past work. Ordinary turns stay on the bounded most-recent page.
        let past = [
            "上次",
            "以前",
            "之前的",
            "去年",
            "上个月",
            "上周",
            "归档",
            "当时",
            "历史",
            "last time",
            "previous",
            "archived",
        ];
        let lower = message.to_lowercase();
        let pool = if past.iter().any(|word| lower.contains(word)) {
            self.work_candidates(group, &message, now).await?
        } else {
            self.work_recent_pool(group, now).await?
        };
        let mut candidates = shortlist(&message, pool, now);
        self.present_works(group, &mut candidates, 0, &masks)
            .await?;
        for c in &mut candidates {
            c.title = prefix(&c.title, 60);
            c.goal = prefix(&c.goal, 100);
        }
        Ok(Some(WorkInput {
            message,
            recent,
            candidates,
            through_seq,
            privacy_epoch,
            minimum: routing["minimum"].as_f64().unwrap_or(0.7),
            margin: routing["margin"].as_f64().unwrap_or(0.1),
        }))
    }
}

impl<M: Send> PgTx<M> {
    // Ranking uses short local previews. Only fetch the original text for
    // the final few choices: a preview may cut a vault value in half. Derive
    // labels from visible owner messages, including on imported deliveries.
    pub(super) async fn work_labels(
        &mut self,
        group: &str,
        ids: &[String],
        joined: i64,
    ) -> Result<Vec<(String, String, String)>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        sqlx::query_as(
            "SELECT x.id,
                    coalesce(CASE WHEN w.source_seq>$4 THEN nullif(w.title,'') END,src.body,'未命名工作'),
                    coalesce(CASE WHEN w.source_seq>$4 THEN nullif(w.goal,'') END,src.body,'')
             FROM unnest($3::text[]) WITH ORDINALITY x(id,position)
             LEFT JOIN app.group_works w ON w.wid=$1 AND w.group_id=$2 AND w.id=x.id
             CROSS JOIN LATERAL (
               SELECT nullif(btrim(m.content),'') AS body FROM (
                 SELECT root_id FROM app.group_work_roots WHERE wid=$1 AND group_id=$2 AND work_id=x.id
                 UNION ALL SELECT x.id WHERE w.id IS NULL AND EXISTS(
                   SELECT FROM app.board_snapshots WHERE wid=$1 AND scope='work' AND parent_id=$2 AND item_id=x.id)
               ) r JOIN app.group_messages m ON m.wid=$1 AND m.group_id=$2 AND m.root_id=r.root_id
               WHERE m.sender_id IS NULL AND m.deleted_at IS NULL AND m.seq>$4
               ORDER BY m.seq LIMIT 1
             ) src ORDER BY x.position"
        ).bind(self.context().wid()).bind(group).bind(ids).bind(joined)
            .fetch_all(self.connection()).await.map_err(db_error)
    }

    async fn present_works(
        &mut self,
        group: &str,
        works: &mut Vec<WorkCandidate>,
        joined: i64,
        masks: &core_domain::domains::vault::Masks,
    ) -> Result<()> {
        works.truncate(work::MAX_CANDIDATES);
        let ids: Vec<_> = works.iter().map(|c| c.id.clone()).collect();
        let labels = self.work_labels(group, &ids, joined).await?;
        works.retain_mut(|item| {
            let Some((_, title, goal)) = labels.iter().find(|(id, _, _)| *id == item.id) else {
                return false;
            };
            item.title = prefix(&masks.redact(title), 80);
            item.goal = prefix(&masks.redact(goal), 300);
            true
        });
        Ok(())
    }

    pub(in crate::domains) async fn linked_group_work(
        &mut self,
        group: &str,
        root: &str,
    ) -> Result<Option<String>> {
        self.work_for_root(group, root).await
    }
}

impl PgWrite {
    /// Revalidate the local candidate and context under the group row lock.
    /// A racing send/withdrawal invalidates the guess, not the new message.
    pub(super) async fn resolve_work(
        &mut self,
        room: &Room,
        input: &Value,
        quoted: &Value,
        plan: WorkPlan<'_>,
        now: i64,
    ) -> Result<WorkDecision> {
        let group = &room.group;
        if !input["workId"].is_null() {
            let id = text(&input["workId"], 100)?;
            if !self.has_group_work(group, id).await? {
                return Err(error(404, "本群工作不存在"));
            }
            return Ok(WorkDecision::Attach(id.to_owned()));
        }
        if let Some(root) = quoted["root_id"].as_str() {
            return Ok(self
                .work_for_root(group, root)
                .await?
                .map_or(WorkDecision::None, WorkDecision::Attach));
        }
        let Some((query, decision)) = plan else {
            return Ok(WorkDecision::None);
        };
        if matches!(decision, WorkDecision::None) {
            return Ok(WorkDecision::None);
        }
        let (latest, epoch): (i64, i64) = sqlx::query_as(
            "SELECT coalesce((SELECT max(seq) FROM app.group_messages
                 WHERE wid=$1 AND group_id=$2 AND deleted_at IS NULL),0),
                 privacy_epoch FROM app.sync_head WHERE wid=$1",
        )
        .bind(self.context().wid())
        .bind(group)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if latest != query.through_seq || epoch != query.privacy_epoch {
            return Ok(WorkDecision::None);
        }
        let candidates = match decision {
            WorkDecision::Attach(id) => std::slice::from_ref(id),
            WorkDecision::Ambiguous(ids) => &ids[..ids.len().min(2)],
            WorkDecision::Create => return Ok(WorkDecision::Create),
            WorkDecision::None => return Ok(WorkDecision::None),
        };
        let mut valid = Vec::new();
        for id in candidates {
            if let Some(prior) = query.candidates.iter().find(|c| c.id == *id)
                && let Some(current) = self.work_by_id(group, id, now).await?
                && current.updated_at == prior.updated_at
                && current.status == prior.status
                && !valid.contains(id)
            {
                valid.push(id.clone());
            }
        }
        Ok(if valid.is_empty() {
            WorkDecision::None
        } else if matches!(decision, WorkDecision::Attach(_)) {
            WorkDecision::Attach(valid.remove(0))
        } else {
            WorkDecision::Ambiguous(valid)
        })
    }

    pub(super) async fn ensure_work(
        &mut self,
        group: &str,
        root: &str,
        now: i64,
    ) -> Result<String> {
        if let Some(id) = self.work_for_root(group, root).await? {
            // A real handoff, dispatch or approval is evidence of new work.
            // Merely attaching a question uses attach_work and skips this.
            self.set_work_status(group, &id, "active", now).await?;
            return Ok(id);
        }
        self.create_work(group, root, "", "", now).await
    }

    pub(super) async fn apply_work(
        &mut self,
        group: &str,
        root: &str,
        message: &str,
        decision: WorkDecision,
        input: &Value,
        now: i64,
    ) -> Result<Option<String>> {
        match decision {
            WorkDecision::Attach(id) => {
                self.attach_work(group, root, &id, now).await?;
                if input["workId"].is_string() || input["assign"] == true {
                    self.set_work_status(group, &id, "active", now).await?;
                }
                Ok(Some(id))
            }
            WorkDecision::Create => Ok(Some(self.ensure_work(group, root, now).await?)),
            _ if input["assign"] == true => Ok(Some(self.ensure_work(group, root, now).await?)),
            WorkDecision::Ambiguous(ids) => {
                sqlx::query("UPDATE app.group_messages SET work_suggestions=$4 WHERE wid=$1 AND group_id=$2 AND id=$3")
                    .bind(self.context().wid()).bind(group).bind(message).bind(ids)
                    .execute(self.connection()).await.map_err(db_error)?;
                Ok(None)
            }
            WorkDecision::None => Ok(None),
        }
    }

    pub(super) async fn track_handoff(
        &mut self,
        group: &str,
        root: &str,
        message: &str,
        now: i64,
    ) -> Result<()> {
        // A failed/self handoff or a private bot posting to a different
        // group cannot enroll the other group into the originating work.
        let handed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.group_deliveries d WHERE wid=$1 AND group_id=$2
                AND root_id=$3 AND message_id=$4 AND stage='handoff')
             AND EXISTS(SELECT FROM app.group_messages WHERE wid=$1 AND group_id=$2
                AND root_id=$3 AND sender_id IS NULL AND deleted_at IS NULL)",
        )
        .bind(self.context().wid())
        .bind(group)
        .bind(root)
        .bind(message)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if handed {
            self.ensure_work(group, root, now).await?;
        }
        Ok(())
    }

    pub(in crate::domains) async fn track_group_approval(
        &mut self,
        call: &str,
        now: i64,
    ) -> Result<()> {
        let row: Option<(String,String)> = sqlx::query_as(
            "SELECT d.group_id,d.root_id FROM app.tool_calls c
             JOIN app.group_deliveries d ON (d.wid,d.task_id,d.bot_id)=(c.wid,c.task_id,c.bot_id)
             JOIN app.native_groups g ON (g.wid,g.id)=(d.wid,d.group_id)
             JOIN app.group_roots r ON (r.wid,r.id)=(d.wid,d.root_id)
             WHERE c.wid=$1 AND c.id=$2 AND d.status='running' AND r.stopped=0
             AND EXISTS(SELECT FROM app.group_messages m WHERE (m.wid,m.group_id,m.root_id)=(d.wid,d.group_id,d.root_id)
                AND m.sender_id IS NULL AND m.route<>'discuss' AND m.deleted_at IS NULL)
             FOR UPDATE OF g"
        ).bind(self.context().wid()).bind(call).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some((group, root)) = row {
            self.ensure_work(&group, &root, now).await?;
        }
        Ok(())
    }

    pub(super) async fn owner_work(
        &mut self,
        room: &Room,
        input: &Value,
        now: i64,
    ) -> Result<Value> {
        if input["action"] != "update" {
            return Err(invalid("工作操作无效"));
        }
        let id = text(&input["workId"], 100)?;
        self.set_work_status(&room.group, id, status(input)?, now)
            .await?;
        Ok(json!({"ok":true,"workId":id}))
    }

    pub(super) async fn agent_work(
        &mut self,
        svc: &Services<'_>,
        room: &Room,
        a: &Actor<'_>,
        op: &str,
        input: &Value,
        now: i64,
    ) -> Result<Value> {
        let bot = a.bot.ok_or(CoreError::Forbidden)?;
        let member = room
            .member(bot)
            .filter(|_| room.lead.as_deref() == Some(bot))
            .ok_or(CoreError::Forbidden)?;
        let ticket = self.board_delivery(room, member, a.task, input).await?;
        if ticket.notice {
            return Err(CoreError::Forbidden);
        }
        let root = ticket.root;
        if ticket.discussion {
            return Err(invalid(DISCUSSION));
        }
        let group = &room.group;
        let owner: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.group_messages WHERE wid=$1 AND group_id=$2 AND root_id=$3
             AND sender_id IS NULL AND deleted_at IS NULL AND seq>$4)"
        ).bind(self.context().wid()).bind(group).bind(&root).bind(member.joined).fetch_one(self.connection()).await.map_err(db_error)?;
        if !owner {
            return Err(CoreError::Forbidden);
        }
        let current = self.work_for_root(group, &root).await?;
        let id = match op {
            "work/search" => {
                let query = optional(&input["query"], 200)?;
                let pool = self
                    .visible_candidates(group, query, now, member.joined)
                    .await?;
                let mut selection = if query.is_empty() {
                    pool
                } else {
                    shortlist(query, pool, now)
                };
                let masks = self.vault_masks(svc.key).await?;
                self.present_works(group, &mut selection, member.joined, &masks)
                    .await?;
                let items: Vec<_> = selection.iter().map(view).collect();
                return Ok(json!({"works":items,"currentWorkId":current}));
            }
            "work/create" => {
                if let Some(id) = current {
                    return Ok(json!({"ok":true,"workId":id}));
                }
                let masks = self.vault_masks(svc.key).await?;
                let title = masks.redact(optional(&input["title"], 80)?);
                let goal = masks.redact(optional(&input["goal"], 300)?);
                self.create_work(group, &root, &title, &goal, now).await?
            }
            "work/attach" => {
                let target = text(&input["workId"], 100)?;
                if current.as_deref().is_some_and(|id| id != target) {
                    return Err(error(409, "本轮已关联其他工作"));
                }
                if current.is_none() {
                    if member.joined > 0
                        && self
                            .work_labels(group, &[target.to_owned()], member.joined)
                            .await?
                            .is_empty()
                    {
                        return Err(error(404, "本群工作不存在"));
                    }
                    self.attach_work(group, &root, target, now).await?;
                }
                target.to_owned()
            }
            "work/update" => {
                let id = text(&input["workId"], 100)?;
                if current.as_deref() != Some(id) {
                    return Err(CoreError::Forbidden);
                }
                self.set_work_status(group, id, status(input)?, now).await?;
                id.to_owned()
            }
            _ => return Err(CoreError::Forbidden),
        };
        Ok(json!({"ok":true,"workId":id}))
    }
}
