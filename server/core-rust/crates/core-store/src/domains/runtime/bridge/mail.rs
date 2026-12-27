use super::messages::MailQueries;
use super::*;
use crate::domains::conversations::LockedInbox;
use contracts::external_bots::{
    self as external, DmFile, DmMessage, DmRole, Published, Started, Unread,
};

// D22 deliberately excludes topics even when their owner is the same bot.
const DM: &str =
    " FROM app.chat_visible m WHERE bot_id=$1 AND seq>$2 AND (role IN ('user','assistant')
 OR (role='system' AND (source_key LIKE 'secret-submit:%' OR source_key LIKE 'secret-dismiss:%')))
 AND NOT EXISTS(SELECT FROM app.agent_topics WHERE conversation_id=m.conversation_id)
 AND NOT EXISTS(SELECT FROM app.agent_topic_children WHERE conversation_id=m.conversation_id)";

async fn check_reader<M: Send>(tx: &mut PgTx<M>, bot: &str) -> Result<()> {
    let owner = match tx.context().principal() {
        Principal::ExternalBot(actor) if actor == bot => None,
        Principal::Job(_) => None,
        Principal::User(_) => {
            Some(core_domain::domains::conversations::user(tx.context())?.to_owned())
        }
        _ => return Err(CoreError::Forbidden),
    };
    let external = matches!(tx.context().principal(), Principal::ExternalBot(_));
    if !val!(tx,"SELECT EXISTS(SELECT FROM app.bots WHERE wid=app.current_wid() AND id=$1 AND status<>'deleted'
        AND (NOT $2 OR status='active') AND ($3::text IS NULL OR owner_user_id=$3))",bot,external,owner) {
        return Err(CoreError::Forbidden);
    }
    Ok(())
}

pub(super) async fn own_inbox(tx: &mut PgWrite, bot: &str) -> Result<LockedInbox> {
    let external = match tx.context().principal() {
        Principal::ExternalBot(actor) if actor != bot => return Err(CoreError::Forbidden),
        Principal::ExternalBot(_) => true,
        _ => false,
    };
    tx.lock_for_delivery(bot, external).await
}

impl<M: Send, A: MailQueries<PgTx<M>>> external::MailReader<PgTx<M>> for Bridge<A> {
    fn unread<'a>(&'a self, tx: &'a mut PgTx<M>, bot: &'a str, after: i64) -> Pending<'a, Unread> {
        Box::pin(async move {
            check_reader(tx, bot).await?;
            let (count, seq) = get!(
                tx,
                &format!("SELECT count(*),coalesce(max(seq),$2) {DM} AND role<>'assistant'"),
                bot,
                after
            )
            .ok_or(CoreError::Internal)?;
            Ok(Unread { count, seq })
        })
    }
    fn organization_task<'a>(
        &'a self,
        tx: &'a mut PgTx<M>,
        bot: &'a str,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async move {
            check_reader(tx, bot).await?;
            self.adjacent.organization_task(tx, bot).await
        })
    }
}

impl<M: Send, A: MailQueries<PgTx<M>>> external::ExternalReader<PgTx<M>> for Bridge<A> {
    fn device<'a>(
        &'a self,
        tx: &'a mut PgTx<M>,
        id: &'a str,
    ) -> Pending<'a, Option<external::Device>> {
        self.adjacent.device(tx, id)
    }
    fn resource<'a>(
        &'a self,
        tx: &'a mut PgTx<M>,
        r: external::Resource<'a>,
    ) -> Pending<'a, external::Response> {
        self.adjacent.resource(tx, r)
    }
    fn result<'a>(
        &'a self,
        tx: &'a mut PgTx<M>,
        actor: &'a external::Bot,
        receipt: &'a str,
    ) -> Pending<'a, external::Response> {
        self.adjacent.result(tx, actor, receipt)
    }
    fn group_workers<'a>(
        &'a self,
        tx: &'a mut PgTx<M>,
        roots: &'a [String],
    ) -> Pending<'a, Vec<String>> {
        // A successful device acknowledgement can precede worker recovery.
        Box::pin(async move {
            sqlx::query_scalar(
                "WITH workers AS (
                SELECT w.wid,w.id,w.session_key FROM app.cli_team_runs r
                JOIN app.cli_team_workers w ON (w.wid,w.run_id)=(r.wid,r.id)
                WHERE r.wid=app.current_wid() AND r.lead_key=ANY($1))
                SELECT session_key FROM workers WHERE session_key IS NOT NULL
                UNION SELECT o.session_key FROM workers w
                JOIN app.cli_team_dispatches d ON (d.wid,d.worker_id)=(w.wid,w.id)
                JOIN app.cli_agent_ops o ON (o.wid,o.id)=(d.wid,d.start_op_id)
                WHERE o.status='succeeded' AND o.session_key IS NOT NULL ORDER BY 1",
            )
            .bind(roots)
            .fetch_all(tx.connection())
            .await
            .map_err(db_error)
        })
    }
}

async fn prior(tx: &mut PgWrite, bot: &str, source: &str) -> Result<Option<Published>> {
    let row: Option<(String, Option<String>, i64)> = get!(
        tx,
        "SELECT id,conversation_id,seq FROM app.message WHERE bot_id=$1 AND source_key=$2",
        bot,
        source
    );
    // Imported DMs may predate conversations. Their source still records
    // delivery. A notice replay additionally has to match its conversation.
    Ok(row.map(|(message_id, conversation_id, seq)| Published {
        message_id,
        conversation_id: conversation_id.unwrap_or_default(),
        seq,
        duplicate: true,
    }))
}

impl<A: MailServices> external::Mail<PgWrite> for Bridge<A> {
    fn read<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        after: i64,
        limit: i64,
    ) -> Pending<'a, Vec<DmMessage>> {
        Box::pin(async move {
            own_inbox(tx, bot).await?;
            type Row = (
                String,
                String,
                i64,
                String,
                String,
                i64,
                Option<String>,
                Option<String>,
            );
            let messages: Vec<Row> = rows!(
                tx,
                &format!(
                    "SELECT id,bot_id,seq,role,content,created_at,source_key,sender_bot_id {DM} ORDER BY seq LIMIT $3"
                ),
                bot,
                after,
                limit
            );
            let ids: Vec<_> = messages.iter().map(|r| r.0.clone()).collect();
            let mut files: HashMap<String, Vec<DmFile>> = HashMap::new();
            for row in tx.message_attachments(bot, &ids, true).await? {
                let f = row.file;
                files
                    .entry(row.message.ok_or(CoreError::Internal)?)
                    .or_default()
                    .push(DmFile {
                        id: f.id,
                        name: f.name,
                        mime: f.mime,
                        size: f.size,
                    });
            }
            messages
                .into_iter()
                .map(
                    |(id, bot_id, seq, role, content, created_at, source_key, sender_bot_id)| {
                        let role = match role.as_str() {
                            "assistant" => DmRole::Assistant,
                            "user" => DmRole::User,
                            "system" => DmRole::System,
                            _ => return Err(CoreError::Forbidden),
                        };
                        Ok(DmMessage {
                            files: files.remove(&id).unwrap_or_default(),
                            id,
                            bot_id,
                            seq,
                            role,
                            content,
                            created_at,
                            source_key,
                            sender_bot_id,
                            topic: None,
                        })
                    },
                )
                .collect()
        })
    }
    fn visible<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        id: &'a str,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async move {
            own_inbox(tx, bot).await?;
            let row: Option<(String,)> = get!(
                tx,
                &format!(
                    "SELECT content {DM} AND id=$3 AND content NOT IN ('[已遗忘]','[已替换]')"
                ),
                bot,
                0i64,
                id
            );
            Ok(row.map(|r| r.0))
        })
    }
    fn intervening<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        after: i64,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            own_inbox(tx, bot).await?;
            Ok(val!(
                tx,
                &format!("SELECT EXISTS(SELECT 1 {DM} AND role<>'assistant')"),
                bot,
                after
            ))
        })
    }
    fn published<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        source: &'a str,
    ) -> Pending<'a, Option<Published>> {
        Box::pin(async move {
            own_inbox(tx, bot).await?;
            prior(tx, bot, source).await
        })
    }
    fn attachment_name<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        session: &'a str,
        id: &'a str,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async move {
            own_inbox(tx, bot).await?;
            if session != format!("ext-bot:{bot}") {
                return Ok(None);
            }
            sqlx::query_scalar("SELECT name FROM app.chat_attachments WHERE wid=app.current_wid() AND bot_id=$1 AND session_id=$2 AND id=$3 AND message_id IS NULL FOR UPDATE")
                .bind(bot).bind(session).bind(id).fetch_optional(tx.connection()).await.map_err(db_error)
        })
    }
    fn publish<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        mail: external::Publish<'a>,
    ) -> Pending<'a, Published> {
        Box::pin(async move {
            let external = if let Principal::ExternalBot(actor) = tx.context().principal() {
                if mail.sender != Some(actor.as_str())
                    || !matches!(
                        (&mail.role, actor == bot),
                        (DmRole::Assistant, true) | (DmRole::User, false)
                    )
                    || (actor != bot && !mail.files.is_empty())
                {
                    return Err(CoreError::Forbidden);
                }
                true
            } else {
                false
            };
            let lock = tx.lock_for_delivery(bot, external).await?;
            let role = match mail.role {
                DmRole::Assistant => "assistant",
                DmRole::User => "user",
                DmRole::System => "system",
            };
            if let Some(saved) = prior(tx, bot, mail.source).await? {
                if !val!(
                    tx,
                    "SELECT EXISTS(SELECT FROM app.message WHERE id=$1 AND content=$2 AND role=$3 AND sender_bot_id IS NOT DISTINCT FROM $4)",
                    &saved.message_id,
                    mail.content,
                    role,
                    mail.sender
                ) {
                    return Err(CoreError::InputMismatch);
                }
                return Ok(saved);
            }
            if !mail.files.is_empty()
                && (role != "assistant" || mail.session != Some(format!("ext-bot:{bot}").as_str()))
            {
                return Err(CoreError::Forbidden);
            }
            let conversation_id = tx.main_locked(&lock).await?;
            let message_id = tx
                .publish_locked(
                    &lock,
                    Publication {
                        bot,
                        role,
                        kind: "message",
                        source: mail.source,
                        content: mail.content,
                        sender: mail.sender,
                        task: None,
                        conversation: Some(&conversation_id),
                    },
                )
                .await?;
            if !mail.files.is_empty() {
                tx.bind_attachments(
                    mail.files,
                    bot,
                    mail.session.ok_or(CoreError::Forbidden)?,
                    &message_id,
                )
                .await?;
            }
            let seq = val!(tx, "SELECT seq FROM app.message WHERE id=$1", &message_id);
            Ok(Published {
                message_id,
                conversation_id,
                seq,
                duplicate: false,
            })
        })
    }
    fn return_mail<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        mail: external::ReturnMail<'a>,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            if matches!(tx.context().principal(), Principal::ExternalBot(_)) {
                return Err(CoreError::Forbidden);
            }
            let lock = own_inbox(tx, bot).await?;
            let external::ReturnMail {
                conversation,
                session,
                source,
                content,
                notice,
            } = mail;
            if !val!(
                tx,
                "SELECT EXISTS(SELECT FROM app.conversations WHERE id=$1 AND bot_id=$2 AND status='open')",
                conversation,
                bot
            ) {
                return Err(CoreError::Forbidden);
            }
            if notice {
                if let Some(existing) = prior(tx, bot, source).await? {
                    if existing.conversation_id.is_empty()
                        || existing.conversation_id != conversation
                        || !val!(
                            tx,
                            "SELECT EXISTS(SELECT FROM app.message WHERE id=$1 AND content=$2 AND role='system')",
                            &existing.message_id,
                            content
                        )
                    {
                        return Err(CoreError::InputMismatch);
                    }
                    return Ok(true);
                }
                tx.publish_locked(
                    &lock,
                    Publication {
                        bot,
                        role: "system",
                        kind: "activity",
                        source,
                        content,
                        sender: None,
                        task: None,
                        conversation: Some(conversation),
                    },
                )
                .await?;
            } else {
                let existing: Option<(String,)> = get!(
                    tx,
                    "SELECT request_hash FROM app.conversation_inputs WHERE conversation_id=$1 AND bot_id=$2 AND client_message_id=$3",
                    conversation,
                    bot,
                    source
                );
                if let Some((old,)) = existing {
                    if old != hash(content.trim()) {
                        return Err(CoreError::InputMismatch);
                    }
                    return Ok(true);
                }
                if val!(
                    tx,
                    "SELECT EXISTS(SELECT FROM app.tasks WHERE conversation_id=$1 AND status IN ('cancelling','needs_reconciliation','awaiting_approval'))",
                    conversation
                ) {
                    return Ok(false);
                }
                let model = self.chat.selection(tx, bot).await?;
                tx.accept_chat(
                    conversation,
                    content,
                    source,
                    session,
                    Some(&model),
                    &*self.chat,
                )
                .await?;
            }
            Ok(true)
        })
    }
    fn start_mail<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        client: &'a str,
        content: &'a str,
    ) -> Pending<'a, Started> {
        Box::pin(async move {
            let sender = match tx.context().principal() {
                Principal::ExternalBot(actor) if actor != bot => actor.clone(),
                _ => return Err(CoreError::Forbidden),
            };
            let lock = tx.lock_for_delivery(bot, true).await?;
            type Prior = (
                String,
                Option<String>,
                Option<String>,
                String,
                Option<String>,
                Option<i64>,
            );
            let saved: Option<Prior> = get!(
                tx,
                "SELECT id,task_id,conversation_id,content,sender_bot_id,deleted_ms FROM app.message WHERE bot_id=$1 AND source_key=$2",
                bot,
                client
            );
            if let Some((message_id, task, conv, body, actor, deleted)) = saved {
                if actor.as_deref() != Some(&sender) || deleted.is_some() {
                    return Err(CoreError::Forbidden);
                }
                if body != content {
                    return Err(CoreError::InputMismatch);
                }
                return Ok(Started {
                    message_id,
                    task_id: task.ok_or(CoreError::Conflict)?,
                    conversation_id: conv.ok_or(CoreError::Conflict)?,
                });
            }
            // Peer instructions must never steer an existing owner turn.
            let conversation_id = tx.open_locked(&lock, "外部助手消息").await?;
            let task_id = tx
                .accept_locked(
                    &lock,
                    &conversation_id,
                    content,
                    client,
                    ("external-bot", None),
                    &*self.chat,
                )
                .await?;
            let message_id = tx
                .publish_locked(
                    &lock,
                    Publication {
                        bot,
                        role: "user",
                        kind: "message",
                        source: client,
                        content,
                        sender: Some(&sender),
                        task: Some(&task_id),
                        conversation: Some(&conversation_id),
                    },
                )
                .await?;
            Ok(Started {
                task_id,
                conversation_id,
                message_id,
            })
        })
    }
}
