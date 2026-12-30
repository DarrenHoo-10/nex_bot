use super::*;
use crate::domains::conversations::ForwardSnapshot;
use crate::domains::{
    attachments::{Blob, ObjectOwner},
    groups::PreparedUpload,
};
use core_domain::domains::{
    attachments::{self, Upload},
    conversations::{format_entry, forward_hash, selected, text, user},
};
use core_wire::domains::attachments::File;

async fn owner<M: Send>(tx: &mut PgTx<M>) -> Result<String> {
    if user(tx.context())? != "local-owner"
        || core_domain::domains::identity::finance_capability_scope(tx.context()).is_some()
    {
        return Err(CoreError::Forbidden);
    }
    let session = sync_push::session(tx.context())?.to_owned();
    if tx.is_finance_session(&session).await?
        || !val!(
            tx,
            "SELECT EXISTS(SELECT FROM app.memberships WHERE wid=app.current_wid()
            AND user_id='local-owner' AND workspace_id='personal' AND status='active')"
        )
    {
        return Err(CoreError::Forbidden);
    }
    Ok(session)
}

fn changed() -> CoreError {
    invalid("选中的消息已删除或已变化")
}

// Only paths linked to the source message convey file access. Replace a
// whole ID at a time, including raw URLs and repeated markdown references.
fn rewrite_links(body: &str, replacements: &HashMap<String, String>) -> String {
    let mut spans = body.split("/api/attachments/");
    let mut out = spans.next().unwrap_or_default().to_owned();
    for span in spans {
        let end = span
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_'))
            .count();
        let (id, rest) = span.split_at(end);
        out.push_str(replacements.get(id).map_or("[附件不可用]", String::as_str));
        out.push_str(rest);
    }
    out
}

type Entry = (String, String, String, i64);
struct Part {
    content: String,
    files: Vec<String>,
}

async fn chat_rows<M: Send>(tx: &mut PgTx<M>, bot: &str, ids: &[String]) -> Result<Vec<Entry>> {
    let size: i64 = val!(
        tx,
        "SELECT coalesce(sum(octet_length(content)),0)::bigint FROM app.message WHERE wid=app.current_wid() AND bot_id=$1 AND id=ANY($2)",
        bot,
        ids
    );
    if size > 4_000_000 {
        return Err(invalid("转发内容过长，请分批转发"));
    }
    let rows:Vec<Entry>=rows!(tx,"SELECT m.id,CASE m.role WHEN 'user' THEN '我' WHEN 'system' THEN '系统' ELSE coalesce(a.name,'Agent') END,m.content,m.created_at
        FROM app.chat_visible m JOIN app.bots b ON b.wid=app.current_wid() AND b.id=m.bot_id
        LEFT JOIN app.bots a ON a.wid=b.wid AND a.id=coalesce(m.sender_bot_id,m.bot_id)
        WHERE m.owner_user_id='local-owner' AND m.workspace_id='personal' AND b.owner_user_id=m.owner_user_id AND b.status<>'deleted'
          AND b.id=$1 AND m.id=ANY($2) AND m.content NOT IN ('[已遗忘]','[已替换]')
          AND NOT EXISTS(SELECT FROM app.agent_roles r WHERE (r.wid,r.bot_id)=(b.wid,b.id) AND r.role='finance_assistant')
          AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=b.wid AND f.task_id=m.task_id)
          AND NOT EXISTS(SELECT FROM app.memory_pending_targets t WHERE t.wid=b.wid AND ((t.kind='messages' AND t.target_id=m.id) OR (t.kind='tasks' AND t.target_id=m.task_id)))
          AND (m.conversation_id IS NULL OR NOT app.chat_group_execution(m.conversation_id)) ORDER BY m.seq",bot,ids);
    if rows.len() != ids.len() {
        return Err(changed());
    }
    Ok(rows)
}

async fn group_rows<M: Send>(tx: &mut PgTx<M>, group: &str, ids: &[String]) -> Result<Vec<Entry>> {
    // D07 message actions are owner operations. External members must use
    // D22 group history, which applies their individual join sequence.
    owner(tx).await?;
    let rows:Vec<Entry>=rows!(tx,"SELECT m.id,m.author,m.content,m.created_at FROM app.group_messages m
        JOIN app.native_groups g ON (g.wid,g.id)=(m.wid,m.group_id)
        WHERE m.wid=app.current_wid() AND m.group_id=$1 AND m.id=ANY($2) AND m.deleted_at IS NULL
          AND m.content NOT IN ('[已遗忘]','[已替换]')
          AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=m.wid AND f.task_id=m.source_task)
          AND NOT EXISTS(SELECT FROM app.memory_pending_targets t WHERE t.wid=m.wid AND ((t.kind='messages' AND t.target_id=m.id) OR (t.kind='tasks' AND t.target_id=m.source_task)))
          ORDER BY m.seq",group,ids);
    if rows.len() != ids.len() {
        return Err(changed());
    }
    Ok(rows)
}

async fn forward_files<M: Send>(
    tx: &mut PgTx<M>,
    source: &str,
    group: bool,
    messages: &[String],
) -> Result<Vec<(String, File)>> {
    if !group {
        return Ok(tx
            .message_attachments(source, messages, true)
            .await?
            .into_iter()
            .map(|f| (f.message.unwrap_or_default(), f.file))
            .collect());
    }
    let rows: Vec<(String, String, String, String, i64)> = rows!(
        tx,
        "SELECT message_id,id,name,mime,size FROM app.group_files WHERE wid=app.current_wid()
         AND group_id=$1 AND message_id=ANY($2) ORDER BY legacy_seq",
        source,
        messages
    );
    Ok(rows
        .into_iter()
        .map(|(message, id, name, mime, size)| {
            (
                message,
                File {
                    id,
                    name,
                    mime,
                    size,
                    bot_id: String::new(),
                },
            )
        })
        .collect())
}

impl PgRead {
    /// Fetch remote ciphertext only after this read transaction has ended.
    /// The writer repeats the source check and compares the key and digest.
    pub async fn forward_objects(
        &mut self,
        mut selection: Selection,
    ) -> Result<Option<ForwardSnapshot>> {
        owner(self).await?;
        selected(&mut selection)?;
        let (source, group) = match (&selection.bot_id, &selection.group_id) {
            (Some(bot), None) => (text(bot, 100)?, false),
            (None, Some(group)) => (text(group, 100)?, true),
            _ => return Err(CoreError::Forbidden),
        };
        let client = text(&selection.client_id, 160)?;
        if val!(
            self,
            "SELECT EXISTS(SELECT FROM app.message_forward_receipts WHERE wid=app.current_wid() AND id=$1)",
            client
        ) {
            return Ok(None);
        }
        if group {
            group_rows(self, source, &selection.message_ids).await?;
        } else {
            self.bot_profile(source).await?;
            chat_rows(self, source, &selection.message_ids).await?;
        }
        let files = forward_files(self, source, group, &selection.message_ids).await?;
        let mut ids = Vec::new();
        let mut sizes = HashMap::new();
        // Bound the aggregate held in memory by this single forward request.
        let mut budget = 200 * attachments::MB;
        for (_, file) in &files {
            let size = usize::try_from(file.size).map_err(|_| CoreError::Invalid)?;
            if !group {
                budget = budget.checked_sub(size).ok_or(CoreError::TooLarge)?;
            }
            if !(1..=attachments::MAX_ARCHIVE).contains(&size) {
                return Err(CoreError::TooLarge);
            }
            sizes.insert(file.id.clone(), size);
            ids.push(file.id.clone());
        }
        let objects: Vec<(String, String, String)> = if group {
            rows!(
                self,
                "SELECT id,object_key,ciphertext_hash FROM app.group_files
                WHERE wid=app.current_wid() AND id=ANY($1) AND object_key IS NOT NULL",
                ids
            )
        } else {
            rows!(
                self,
                "SELECT attachment_id,object_key,ciphertext_hash FROM app.attachment_objects o
                WHERE wid=app.current_wid() AND attachment_id=ANY($1)
                AND NOT EXISTS(SELECT FROM app.attachment_bytes b WHERE (b.wid,b.id)=(o.wid,o.attachment_id))
                AND NOT EXISTS(SELECT FROM app.archive_upload a WHERE (a.wid,a.id)=(o.wid,o.attachment_id) AND a.complete)",
                ids
            )
        };
        if objects.is_empty() {
            return Ok(None);
        }
        let objects = objects
            .into_iter()
            .map(|(id, key, digest)| {
                let size = *sizes.get(&id).ok_or_else(changed)?;
                let object_id = if group {
                    // Local group files are read one message at a time.
                    budget = budget.checked_sub(size).ok_or(CoreError::TooLarge)?;
                    ObjectOwner::Group.object_id(&id)
                } else {
                    id
                };
                Ok((object_id, key, digest, size))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Some(ForwardSnapshot {
            objects,
            client: client.to_owned(),
            source: source.to_owned(),
            group,
            messages: selection.message_ids,
            files,
        }))
    }
}

impl PgWrite {
    pub async fn recheck_forward(&mut self, snapshot: ForwardSnapshot) -> Result<()> {
        if val!(
            self,
            "SELECT EXISTS(SELECT FROM app.message_forward_receipts WHERE wid=app.current_wid() AND id=$1)",
            &snapshot.client
        ) {
            return Ok(());
        }
        let files =
            forward_files(self, &snapshot.source, snapshot.group, &snapshot.messages).await?;
        if files != snapshot.files {
            return Err(changed());
        }
        Ok(())
    }
    pub fn stage_forward_object(
        &mut self,
        id: String,
        key: String,
        digest: String,
        ciphertext: String,
    ) -> Result<()> {
        if hash(&ciphertext) != digest {
            return Err(changed());
        }
        self.forward_files()
            .objects
            .insert(id, (key, digest, ciphertext));
        Ok(())
    }
}

impl Workspace {
    async fn chat_payload(&self, tx: &mut PgWrite, file: &File) -> Result<String> {
        let parts = match tx.attachment_blob(&file.id).await? {
            Blob::Local(parts) => parts,
            Blob::Remote { key, digest } => {
                let (before, expected, cipher) = tx
                    .forward_files()
                    .objects
                    .remove(&file.id)
                    .ok_or_else(changed)?;
                if before != key || expected != digest {
                    return Err(changed());
                }
                vec![cipher]
            }
        };
        attachments::forward_payload(
            parts
                .into_iter()
                .map(|part| self.cipher.decrypt(&part).map(|s| s.to_string())),
            file.size,
        )
    }
    async fn copy_chat_file(
        &self,
        tx: &mut PgWrite,
        bot: &str,
        session: &str,
        mut file: File,
        encoded: &str,
    ) -> Result<String> {
        file.id = id();
        file.bot_id = bot.into();
        let copy = file.id.clone();
        let key = self
            .devices
            .get()
            .map(|p| p.object_key(&copy))
            .transpose()?
            .flatten();
        let upload = Upload {
            file,
            ciphertext: self.cipher.encrypt(encoded)?,
            part: None,
        };
        tx.save_attachment(upload, session, key.as_deref()).await?;
        Ok(copy)
    }
    pub(super) async fn forward_chat_files(
        &self,
        tx: &mut PgWrite,
        target: &str,
        entries: &mut [(String, String)],
    ) -> Result<()> {
        let session = owner(tx).await?;
        self.profile_row(tx, target).await?;
        let ids = entries.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
        let (source,): (String,) = get!(
            tx,
            "SELECT bot_id FROM app.message WHERE wid=app.current_wid() AND id=$1",
            ids.first().ok_or(CoreError::Invalid)?
        )
        .ok_or_else(changed)?;
        chat_rows(tx, &source, &ids).await?;
        let files = tx.message_attachments(&source, &ids, true).await?;
        let masks = tx.vault_masks(&self.vault).await?;
        for (message, body) in entries {
            let mut links = HashMap::new();
            *body = masks.redact(body);
            for row in files.iter().filter(|f| f.message.as_ref() == Some(message)) {
                let from = format!("/api/attachments/{}", row.file.id);
                if !body.contains(&from) {
                    return Err(changed());
                }
                let encoded = self.chat_payload(tx, &row.file).await?;
                let mut file = row.file.clone();
                file.name = masks.redact(&file.name);
                let copy = self
                    .copy_chat_file(tx, target, &session, file, &encoded)
                    .await?;
                links.insert(row.file.id.clone(), format!("/api/attachments/{copy}"));
                tx.forward_files()
                    .bindings
                    .entry(message.clone())
                    .or_default()
                    .push(copy);
            }
            *body = rewrite_links(body, &links);
            if links.values().any(|path| !body.contains(path)) {
                return Err(changed());
            }
        }
        Ok(())
    }

    pub(super) async fn group_export(&self, tx: &mut PgRead, s: &Selection) -> Result<Value> {
        let group = text(s.group_id.as_deref().unwrap_or_default(), 100)?;
        let rows = group_rows(tx, group, &s.message_ids).await?;
        let files: Vec<(String, String)> = rows!(
            tx,
            "SELECT message_id,name FROM app.group_files WHERE wid=app.current_wid()
            AND group_id=$1 AND message_id=ANY($2) ORDER BY legacy_seq",
            group,
            &s.message_ids
        );
        let masks = tx.vault_masks(&self.vault).await?;
        let mut entries = Vec::new();
        for (message, author, content, at) in rows {
            let mut entry =
                rewrite_links(&format_entry(&author, at, &content, true)?, &HashMap::new());
            for (_, name) in files.iter().filter(|f| f.0 == message) {
                if !entry.ends_with('\n') {
                    entry.push('\n')
                }
                entry.push_str("附件：");
                entry.push_str(name);
            }
            entries.push(masks.redact(&entry));
        }
        Ok(json!({"text":entries.join("\n\n")}))
    }

    async fn delete_group_messages(
        &self,
        tx: &mut PgWrite,
        group: &str,
        ids: &[String],
    ) -> Result<Value> {
        let total: i64 = val!(
            tx,
            "SELECT count(*) FROM app.group_messages WHERE wid=app.current_wid() AND group_id=$1 AND id=ANY($2)",
            group,
            ids
        );
        if total != ids.len() as i64 {
            return Err(changed());
        }
        let at = now();
        let removed:Vec<String>=sqlx::query_scalar("UPDATE app.group_messages SET deleted_at=$3,content='[已遗忘]',snapshot=NULL,return_pending=0
            WHERE wid=app.current_wid() AND group_id=$1 AND id=ANY($2) AND deleted_at IS NULL RETURNING id")
            .bind(group).bind(ids).bind(at).fetch_all(tx.connection()).await.map_err(db_error)?;
        if removed.is_empty() {
            return Ok(json!({"ok":true}));
        }
        tx.group_messages_deleted(&self.bridge(), group, &removed)
            .await?;
        exec!(
            tx,
            "DELETE FROM app.group_files WHERE wid=app.current_wid() AND group_id=$1 AND message_id=ANY($2)",
            group,
            &removed
        );
        let job = id();
        exec!(tx,"INSERT INTO app.message_deletion_jobs(wid,id,group_id,message_ids,created_at,completed_at)
            VALUES(app.current_wid(),$1,$2,$3,$4,$4)",&job,group,json!(removed).to_string(),at);
        exec!(tx, "SELECT control.mark_sync_privacy()");
        Ok(json!({"ok":true,"jobId":job}))
    }
}

fn parts(entries: Vec<Part>, merged: bool) -> Result<Vec<Part>> {
    let parts = if merged {
        let mut part = Part {
            content: String::new(),
            files: Vec::new(),
        };
        for entry in entries {
            if !part.content.is_empty() {
                part.content.push_str("\n\n")
            }
            part.content.push_str(&entry.content);
            part.files.extend(entry.files);
        }
        vec![part]
    } else {
        entries
    };
    if parts
        .iter()
        .any(|p| p.content.encode_utf16().count() > 1_000_000)
    {
        return Err(invalid("转发内容过长，请分批转发"));
    }
    Ok(parts)
}

impl Workspace {
    pub(super) async fn group_action(
        &self,
        tx: &mut PgWrite,
        action: &str,
        s: &Selection,
    ) -> Result<Value> {
        let session = owner(tx).await?;
        let group = s.group_id.as_deref().map(|s| text(s, 100)).transpose()?;
        let bot = s.bot_id.as_deref().map(|s| text(s, 100)).transpose()?;
        if group.is_some() == bot.is_some() {
            return Err(invalid("群聊不存在"));
        }
        if action == "delete" {
            return self
                .delete_group_messages(tx, group.ok_or(CoreError::Invalid)?, &s.message_ids)
                .await;
        }
        if action != "forward" {
            return Err(CoreError::Invalid);
        }
        let client = text(&s.client_id, 160)?;
        let digest = forward_hash(s);
        let prior: Option<(String,)> = get!(
            tx,
            "SELECT request_hash FROM app.message_forward_receipts WHERE wid=app.current_wid() AND id=$1",
            client
        );
        if let Some((old,)) = prior {
            return if old == digest {
                Ok(json!({"ok":true}))
            } else {
                Err(invalid("转发请求已变化"))
            };
        }
        if !matches!(s.mode.as_str(), "individual" | "merged") {
            return Err(invalid("转发方式无效"));
        }
        let to_group = s
            .target_group_id
            .as_deref()
            .map(|s| text(s, 100))
            .transpose()?;
        let to_bot = s
            .target_bot_id
            .as_deref()
            .map(|s| text(s, 100))
            .transpose()?;
        let topic = s
            .target_conversation_id
            .as_deref()
            .map(|s| text(s, 100))
            .transpose()?;
        if to_group.is_some() == to_bot.is_some() {
            return Err(invalid("目标群聊不可用"));
        }
        if let Some(target) = to_group {
            let row: Option<(String,)> = get!(
                tx,
                "SELECT id FROM app.native_groups WHERE wid=app.current_wid() AND id=$1 AND archived=0 FOR UPDATE",
                target
            );
            if topic.is_some() || row.is_none() {
                return Err(invalid("目标群聊不可用"));
            }
        }
        if let Some(target) = to_bot {
            self.profile_row(tx, target).await?;
            if let Some(conv) = topic {
                if tx.topic_scope(target, conv).await?.2 != "open" {
                    return Err(invalid("目标话题已关闭"));
                }
            } else {
                tx.authorize_inbox(target).await?;
            }
        }
        let masks = tx.vault_masks(&self.vault).await?;
        let entries = if let Some(group) = group {
            let rows = group_rows(tx, group, &s.message_ids).await?;
            let mut entries = Vec::new();
            for (message, author, content, at) in rows {
                let mut part = Part {
                    content: masks.redact(&rewrite_links(
                        &format_entry(&author, at, &content, false)?,
                        &HashMap::new(),
                    )),
                    files: Vec::new(),
                };
                let files:Vec<(String,String,String,i64,String,Option<String>,Option<String>)>=rows!(tx,
                    "SELECT id,name,mime,size,ciphertext,object_key,ciphertext_hash FROM app.group_files
                    WHERE wid=app.current_wid() AND group_id=$1 AND message_id=$2 ORDER BY legacy_seq",group,&message);
                for (id, name, mime, size, local, key, digest) in files {
                    let ciphertext = match (key, digest) {
                        (None, None) => local,
                        (Some(key), Some(digest)) => {
                            let (before, expected, cipher) = tx
                                .forward_files()
                                .objects
                                .remove(&ObjectOwner::Group.object_id(&id))
                                .ok_or_else(changed)?;
                            if before != key || expected != digest {
                                return Err(changed());
                            }
                            cipher
                        }
                        _ => return Err(changed()),
                    };
                    let name = masks.redact(&name);
                    let encoded = attachments::forward_payload(
                        [Ok(self.vault.decrypt(&ciphertext)?.to_string())],
                        size,
                    )?;
                    let copy = if let Some(target) = to_group {
                        self.group_copy(
                            tx,
                            target,
                            &session,
                            PreparedUpload::forwarded(name, mime, size, ciphertext),
                        )
                        .await?
                    } else {
                        let label = name.replace(['[', ']', '\\', '\n', '\r'], "_");
                        let file = File {
                            id: String::new(),
                            bot_id: String::new(),
                            name,
                            mime,
                            size,
                        };
                        let copy = self
                            .copy_chat_file(
                                tx,
                                to_bot.ok_or(CoreError::Invalid)?,
                                &session,
                                file,
                                &encoded,
                            )
                            .await?;
                        part.content
                            .push_str(&format!("\n[{label}](/api/attachments/{copy})"));
                        copy
                    };
                    part.files.push(copy);
                }
                entries.push(part)
            }
            entries
        } else {
            let target = to_group.ok_or(CoreError::Invalid)?;
            let bot = bot.ok_or(CoreError::Invalid)?;
            let owner = tx.authorize_inbox(bot).await?;
            tx.advance_forward_sources(bot, &owner, &s.message_ids)
                .await?;
            let rows = chat_rows(tx, bot, &s.message_ids).await?;
            let files = tx.message_attachments(bot, &s.message_ids, true).await?;
            let mut entries = Vec::new();
            for (message, author, content, at) in rows {
                let mut part = Part {
                    content: masks.redact(&format_entry(&author, at, &content, true)?),
                    files: Vec::new(),
                };
                let mut links = HashMap::new();
                for row in files
                    .iter()
                    .filter(|f| f.message.as_deref() == Some(&message))
                {
                    let f = &row.file;
                    let name = masks.redact(&f.name);
                    let encoded = self.chat_payload(tx, f).await?;
                    links.insert(f.id.clone(), name.clone());
                    let prepared = PreparedUpload::forwarded(
                        name,
                        f.mime.clone(),
                        f.size,
                        self.vault.encrypt(&encoded)?,
                    );
                    part.files
                        .push(self.group_copy(tx, target, &session, prepared).await?);
                }
                part.content = rewrite_links(&part.content, &links);
                entries.push(part)
            }
            entries
        };
        for (i, part) in parts(entries, s.mode == "merged")?.into_iter().enumerate() {
            let content = format!("[转发聊天记录]\n{}", part.content);
            if let Some(group) = to_group {
                let root = id();
                let message = id();
                exec!(
                    tx,
                    "INSERT INTO app.group_roots(wid,id,used,stopped,session_id,fallback_used) VALUES(app.current_wid(),$1,0,0,$2,0)",
                    &root,
                    &session
                );
                exec!(tx,"INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending)
                    VALUES(app.current_wid(),$1,$2,$3,'我',$4,'[]','quiet','',$5,0)",&message,group,&root,content,now());
                if !part.files.is_empty() && exec!(tx,"UPDATE app.group_files SET message_id=$1 WHERE wid=app.current_wid() AND group_id=$2
                    AND session_id=$3 AND message_id IS NULL AND id=ANY($4)",&message,group,&session,&part.files)!=part.files.len() as u64{return Err(changed())}
            } else {
                let target = to_bot.ok_or(CoreError::Invalid)?;
                let source = format!("forward:{client}:{i}");
                let message = tx
                    .publish_chat(Publication {
                        bot: target,
                        role: "user",
                        kind: "message",
                        content: &content,
                        source: &source,
                        task: None,
                        conversation: topic,
                        sender: None,
                    })
                    .await?;
                if !part.files.is_empty() {
                    tx.bind_attachments(&part.files, target, &session, &message)
                        .await?;
                }
            }
        }
        if let Some(target) = to_group {
            exec!(
                tx,
                "UPDATE app.native_groups SET updated_at=$2 WHERE wid=app.current_wid() AND id=$1",
                target,
                now()
            );
        }
        exec!(
            tx,
            "INSERT INTO app.message_forward_receipts(wid,id,request_hash) VALUES(app.current_wid(),$1,$2)",
            client,
            digest
        );
        Ok(json!({"ok":true}))
    }
    async fn group_copy(
        &self,
        tx: &mut PgWrite,
        target: &str,
        session: &str,
        file: PreparedUpload,
    ) -> Result<String> {
        let v = tx.insert_group_file(target, session, file, now()).await?;
        Ok(v["id"].as_str().ok_or(CoreError::Internal)?.to_owned())
    }
}

#[test]
fn merged_forward_keeps_order_and_all_file_ids() {
    let mut out = parts(
        vec![
            Part {
                content: "first".into(),
                files: vec!["a".into()],
            },
            Part {
                content: "second".into(),
                files: vec!["b".into()],
            },
        ],
        true,
    )
    .unwrap();
    let p = out.pop().unwrap();
    assert_eq!(p.content, "first\n\nsecond");
    assert_eq!(p.files, ["a", "b"]);
    assert!(
        parts(
            vec![Part {
                content: "😀".repeat(500_001),
                files: vec![]
            }],
            false
        )
        .is_err()
    );
}

#[test]
fn forwarded_links_require_the_whole_source_id() {
    let map = HashMap::from([("abc".into(), "/api/attachments/new".into())]);
    assert_eq!(
        rewrite_links(
            "[one](/api/attachments/abc) /api/attachments/abc-other /api/attachments/abc",
            &map
        ),
        "[one](/api/attachments/new) [附件不可用] /api/attachments/new"
    );
}
