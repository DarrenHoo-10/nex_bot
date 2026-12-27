//! Stock aliases share the ordinary D08 lineage. Only synthesize a notice
//! for a D07 source that has never entered the session. Covered entries
//! stay behind the D08 cut even on the next compaction.
use super::*;
use crate::domains::conversations::Services;
use core_domain::{
    domains::{
        models::{Bot, Use, limits::Scope},
        runtime::{budget_for_limits, estimate_text, event_cost},
    },
    session::v1::{Checkpoint, Content, Event, NoticeRole, SessionEvent, Snapshot},
};

struct View {
    snapshot: Snapshot,
    pending: Vec<SessionEvent>,
    output: Value,
}

fn item(e: &SessionEvent) -> Result<Value> {
    let (turn, logical, body) = match &e.event {
        Event::Input { content, .. } => (true, true, content),
        Event::Assistant { content } => (false, true, content),
        Event::Notice { role, content } => (
            *role == NoticeRole::User,
            *role != NoticeRole::System,
            content,
        ),
        Event::Summary { content, .. } => (false, false, content),
        Event::Handover { summary, .. } => {
            return Ok(json!({"id":e.event_id,"logical":false,"turnStart":false,"text":summary}));
        }
        // Do not put tool arguments, opaque attachment handles or unfiltered
        // tool responses into a second model request.
        _ => {
            return Ok(
                json!({"id":e.event_id,"logical":false,"turnStart":false,"text":"[非文本记录]"}),
            );
        }
    };
    let text = body
        .iter()
        .filter_map(|part| match part {
            Content::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(json!({"id":e.event_id,"turnStart":turn,"logical":logical,"text":text}))
}

impl<M: Send> PgTx<M> {
    pub async fn stock_owner(&mut self, conv: &str) -> Result<(String, Option<String>)> {
        sqlx::query_as("SELECT b.id,b.model_connection_id FROM app.stock_history_aliases a
            JOIN app.conversations c ON (c.wid,c.id,c.bot_id)=(a.wid,a.conversation_id,a.bot_id)
            JOIN app.agent_topics t ON (t.wid,t.conversation_id,t.bot_id)=(a.wid,a.conversation_id,a.bot_id)
            JOIN app.bots b ON (b.wid,b.id)=(a.wid,a.bot_id)
            JOIN app.agent_roles r ON (r.wid,r.bot_id)=(b.wid,b.id)
            WHERE a.wid=app.current_wid() AND a.conversation_id=$1 AND a.deleted_at IS NULL
            AND c.status<>'deleted' AND c.workspace_id='personal' AND c.owner_user_id='local-owner'
            AND t.audience='private' AND b.status='active' AND b.owner_user_id=c.owner_user_id
            AND r.workspace_id=c.workspace_id AND r.owner_user_id=c.owner_user_id AND r.role='finance_assistant'")
            .bind(conv).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Forbidden)
    }
    async fn stock_view(&mut self, conv: &str) -> Result<View> {
        let (bot, conn) = self.stock_owner(conv).await?;
        self.finance_before_input(conv).await?;
        let head=one!(self,"SELECT to_jsonb(cp)-'wid'||jsonb_build_object('schema_version',1,'pending_call_ids',
            ARRAY(SELECT p.call_id FROM app.pending_tool p WHERE p.conversation_id=cp.conversation_id AND p.through=cp.through ORDER BY p.call_id))
            FROM app.session_checkpoint cp WHERE wid=$1 AND conversation_id=$2 ORDER BY through DESC LIMIT 1",conv)
            .ok_or(CoreError::Conflict)?;
        let checkpoint: Checkpoint =
            serde_json::from_value(head).map_err(|_| CoreError::Invalid)?;
        let events = self
            .session_structure(conv, checkpoint.through as i64)
            .await?;
        let mut snap = Snapshot {
            schema_version: 1,
            events,
            checkpoint,
            anchor: None,
            applied_input_ids: vec![],
            consumed_input_ids: vec![],
            progress_length: 0,
        };
        let mut view = snap.clone();
        view.project().map_err(|_| CoreError::Invalid)?;
        let ids = view
            .events
            .iter()
            .filter(|e| e.excerptable())
            .map(|e| e.seq as i64)
            .collect::<Vec<_>>();
        self.hydrate_session(&mut snap, &ids).await?;
        snap.project().map_err(|_| CoreError::Invalid)?;
        let cp = &snap.checkpoint;
        let empty = !snap.events.iter().any(SessionEvent::excerptable);
        let rows=all!(self,"SELECT jsonb_build_array(m.id,m.role,m.content,m.created_at) FROM app.chat_visible m
            WHERE app.current_wid()=$1 AND m.conversation_id=$2 AND m.bot_id=$3 AND m.content<>'[已遗忘]'
            AND (starts_with(m.source_key,'stock-history:') OR ($4 AND EXISTS(
                SELECT FROM app.tasks t WHERE t.id=m.task_id AND t.ended_at IS NOT NULL)))
            AND NOT EXISTS(SELECT FROM app.session_event e WHERE e.conversation_id=$2 AND e.source_ref='message:'||m.id)
            AND NOT EXISTS(SELECT FROM app.message_deletion_jobs j WHERE j.completed_at IS NULL AND j.message_ids::jsonb ? m.id)
            ORDER BY m.seq",conv,&bot,empty);
        let mut pending = vec![];
        let mut parent = cp.branch_head.clone();
        for (pos, row) in rows.into_iter().enumerate() {
            let reference = format!("message:{}", s(&row[0]));
            let role = match s(&row[1]) {
                "user" => NoticeRole::User,
                "assistant" => NoticeRole::Assistant,
                _ => NoticeRole::System,
            };
            let event_id = format!(
                "stock:{}",
                hash(&canonical(&json!([conv, cp.privacy_epoch, reference])))
            );
            let event = Event::Notice {
                role,
                content: vec![Content::Text {
                    text: s(&row[2]).to_owned(),
                }],
            };
            pending.push(SessionEvent {
                conversation_id: conv.into(),
                event_id: event_id.clone(),
                parent_id: Some(parent),
                schema_version: 1,
                seq: cp.through + pos as u64 + 1,
                created_ms: row[3].as_i64().ok_or(CoreError::Invalid)?,
                source_ref: Some(reference),
                event,
            });
            parent = event_id;
        }
        let mut entries = vec![];
        let mut tokens = 0;
        for e in snap.events.iter().chain(&pending).filter(|e| e.visible()) {
            tokens += event_cost(&e.event)?;
            if cp.summary_id.as_ref() == Some(&e.event_id) {
                entries.insert(0, item(e)?);
            } else {
                entries.push(item(e)?);
            }
        }
        let mut output = json!({"entries":entries,"messageCount":entries.len(),"tokens":tokens,
            "head":cp.branch_head,"branch":cp.branch_id,"epoch":cp.privacy_epoch,"through":cp.through});
        let book = self.selection_book(Some(&bot)).await?;
        if let Ok(model) = book.resolve(
            &Bot {
                id: &bot,
                connection: conn.as_deref(),
                external: false,
            },
            Use::Bot,
        ) {
            let sel = model.selection;
            let scope = Scope {
                provider: sel.provider,
                endpoint: sel.endpoint,
                model: sel.model,
            };
            let limits = self.model_limits(&scope, None).await?;
            let get = |k: &str| number(&limits[k]).ok_or(CoreError::Invalid);
            output["model"] = json!(scope.model);
            output["modelVersion"] = json!([
                model.connection.id,
                model.connection.version,
                model.connection.selected()
            ]);
            output["window"] = limits["contextWindow"].clone();
            output["maxOutput"] = limits["maxOutputTokens"].clone();
            output["trigger"] = json!(budget_for_limits(
                get("contextWindow")?,
                get("maxOutputTokens")?,
                get("contextBudget")?
            ));
        }
        Ok(View {
            snapshot: snap,
            pending,
            output,
        })
    }
}

impl PgRead {
    pub async fn stock_projection(&mut self, conv: &str) -> Result<Value> {
        Ok(self.stock_view(conv).await?.output)
    }
}

impl PgWrite {
    /// Materialize the same visible D07 history before the first live D08
    /// turn. Never append underneath an active run or split a tool exchange.
    pub(super) async fn stock_prepare(&mut self, conv: &str) -> Result<()> {
        self.lock_workflow().await?;
        if self.finance_busy(conv).await? {
            return Ok(());
        }
        let view = self.stock_view(conv).await?;
        if view.pending.is_empty() {
            return Ok(());
        }
        let cp = &view.snapshot.checkpoint;
        if !cp.pending_call_ids.is_empty()
            || !cp.pending_input_ids.is_empty()
            || one!(
                self,
                "SELECT to_jsonb(true) FROM app.run_lease WHERE wid=$1 AND conversation_id=$2",
                conv
            )
            .is_some()
        {
            return Err(CoreError::Busy);
        }
        let keep = view.snapshot.events.first().ok_or(CoreError::Invalid)?.seq;
        self.stock_append(
            cp,
            view.pending.iter(),
            cp.summary_id.as_deref(),
            keep as i64,
        )
        .await?;
        run!(
            self,
            "DELETE FROM app.conversation_handovers WHERE wid=$1 AND conversation_id=$2",
            conv
        );
        Ok(())
    }

    pub async fn stock_invalidate(&mut self, conv: &str, chat: &Services) -> Result<()> {
        self.lock_workflow().await?;
        let (bot, _) = self.stock_owner(conv).await?;
        self.stop_chat(&bot, Some(conv), None, chat).await?;
        self.reset_stock_history(conv).await
    }

    pub async fn stock_compact(
        &mut self,
        conv: &str,
        original: &str,
        summary: &str,
        first: &str,
    ) -> Result<String> {
        self.lock_workflow().await?;
        let changed = || error(409, CHANGED);
        if self.finance_busy(conv).await? {
            return Err(changed());
        }
        let view = self.stock_view(conv).await?;
        let cp = &view.snapshot.checkpoint;
        let p = &view.output;
        if hash(&canonical(p)) != original
            || !cp.pending_call_ids.is_empty()
            || !cp.pending_input_ids.is_empty()
            || one!(
                self,
                "SELECT to_jsonb(true) FROM app.run_lease WHERE wid=$1 AND conversation_id=$2",
                conv
            )
            .is_some()
        {
            return Err(changed());
        }
        let entries = p["entries"].as_array().ok_or(CoreError::Invalid)?;
        let mut starts = entries.iter().rev().filter(|v| v["turnStart"] == true);
        if starts.nth(3).is_none_or(|v| v["id"] != first) || starts.next().is_none() {
            return Err(changed());
        }
        let records = || view.snapshot.events.iter().chain(&view.pending);
        let keep = records()
            .find(|e| e.event_id == first)
            .ok_or_else(changed)?
            .seq;
        let source = records()
            .filter(|e| {
                e.visible() && (e.seq < keep || cp.summary_id.as_ref() == Some(&e.event_id))
            })
            .try_fold(0i64, |total, e| event_cost(&e.event).map(|n| total + n))?;
        if summary.trim().is_empty() || estimate_text(summary) >= source {
            return Err(error(409, "摘要没有缩小，原文保持不变"));
        }
        let entry = id();
        let through = cp.through + view.pending.len() as u64;
        let event = Event::Summary {
            from: 1,
            through: keep.checked_sub(1).ok_or_else(changed)?,
            history_through: through,
            content: vec![Content::Text {
                text: summary.to_owned(),
            }],
        };
        let summary_event = SessionEvent {
            event_id: entry.clone(),
            seq: through + 1,
            conversation_id: conv.into(),
            schema_version: 1,
            parent_id: Some(
                view.pending
                    .last()
                    .map_or(&cp.branch_head, |e| &e.event_id)
                    .clone(),
            ),
            created_ms: now(),
            source_ref: None,
            event,
        };
        self.stock_append(
            cp,
            view.pending.iter().chain([&summary_event]),
            Some(&entry),
            keep as i64,
        )
        .await?;
        run!(
            self,
            "DELETE FROM app.conversation_handovers WHERE wid=$1 AND conversation_id=$2",
            conv
        );
        let after = self.stock_view(conv).await?;
        if after.snapshot.checkpoint.summary_id.as_deref() != Some(&entry)
            || number(&after.output["tokens"]) >= number(&p["tokens"])
        {
            return Err(error(409, "压缩后的实际上下文没有缩小，原文保持不变"));
        }
        Ok(entry)
    }

    async fn stock_append<'a>(
        &mut self,
        cp: &Checkpoint,
        events: impl Iterator<Item = &'a SessionEvent>,
        summary: Option<&str>,
        keep: i64,
    ) -> Result<()> {
        let mut next = cp.through as i64;
        let conv = &cp.conversation_id;
        let mut parent = cp.branch_head.clone();
        for entry in events {
            next += 1;
            if entry.seq != next as u64 || entry.parent_id.as_ref() != Some(&parent) {
                return Err(CoreError::Conflict);
            }
            let data = json!(&entry.event);
            run!(self,"INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,source_ref,created_ms,work_tokens)
            VALUES($1,$2,$3,$4,$5,1,$6,$7,$8,$9,$10)",conv,next,&entry.event_id,&parent,s(&data["kind"]),&data["payload"],&entry.source_ref,entry.created_ms,event_cost(&entry.event)?);
            parent = entry.event_id.clone();
        }
        if run!(self,"INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,summary_id,model,pending_input_ids,
            privacy_epoch,branch_id,applied_input_ids,consumed_input_ids,progress_length,first_kept)
            SELECT wid,conversation_id,$4,$5,$6,model,pending_input_ids,privacy_epoch,branch_id,applied_input_ids,consumed_input_ids,progress_length,$7
            FROM app.session_checkpoint WHERE wid=$1 AND conversation_id=$2 AND through=$3 AND branch_head=$8 AND privacy_epoch=$9",
            conv,cp.through as i64,next,&parent,summary,keep,&cp.branch_head,cp.privacy_epoch as i64)!=1 ||
            run!(self,"UPDATE app.session_branch SET head_id=$4 WHERE wid=$1 AND conversation_id=$2 AND branch_id=$3 AND head_id=$5",
            conv,&cp.branch_id,&parent,&cp.branch_head)!=1 {return Err(CoreError::Conflict)}
        Ok(())
    }
}
