//! D14 attachment references, retention and preview wiring across D07/D08/D10/D25/D27.
//! Memory-backed attachment access is decided from live, non-revoked D27
//! reference evidence scoped to the actual session, bot, channel, or task.
use super::*;
#[cfg(test)]
use core_domain::domains::sync_push::now_ms;
use core_domain::{
    domains::{attachments as files, identity::finance_capability_scope, runtime::source::Source},
    error::tool_failure,
};
#[cfg(test)]
use core_store::postgres::PgWrite;
use core_store::{
    ReadTx,
    domains::memory::MemoryAttachmentScope,
    postgres::{PgRead, PgTx},
};
use serde_json::{Value, json};
use std::collections::HashSet;

const OWNER: &str = "local-owner";

fn memory_file(row: &files::Record) -> bool {
    row.session.starts_with("memory:")
}

pub(super) async fn visible(
    tx: &mut PgRead,
    row: &files::Record,
    bot: Option<&str>,
) -> Result<bool> {
    visible_tx(tx, row, bot).await
}

async fn owner_memory_visible<M: Send>(
    tx: &mut PgTx<M>,
    row: &files::Record,
    bot: Option<&str>,
    owner_memory_allowed: bool,
) -> Result<bool> {
    if !owner_memory_allowed {
        return Ok(false);
    }
    let external_bot = match bot {
        Some(target) => tx.attachment_bot_is_external(target).await?,
        None => false,
    };
    tx.memory_attachment_visible(row, MemoryAttachmentScope::Owner { bot, external_bot })
        .await
}

pub(super) async fn visible_tx<M: Send>(
    tx: &mut PgTx<M>,
    row: &files::Record,
    bot: Option<&str>,
) -> Result<bool> {
    let (session, owner_memory_allowed) = match tx.context().principal() {
        Principal::Job(_) => (None, false),
        Principal::User(id) if id == OWNER => {
            let sid = super::adapters::owner(tx.context())?.to_owned();
            let finance = finance_capability_scope(tx.context()).is_some()
                || tx.is_finance_session(&sid).await?;
            (Some(sid), !finance)
        }
        _ => return Err(CoreError::Forbidden),
    };
    if let Some(target) = bot {
        if !tx.attachment_bot(target, false).await? {
            return Ok(false);
        }
        if target != row.file.bot_id {
            if tx.todo_has_attachment(&row.file.id, Some(target)).await? {
                return Ok(true);
            }
            return owner_memory_visible(tx, row, Some(target), owner_memory_allowed).await;
        }
    }
    if tx.todo_has_attachment(&row.file.id, None).await? {
        return Ok(true);
    }
    if !tx.attachment_bot(&row.file.bot_id, false).await? {
        return owner_memory_visible(tx, row, bot, owner_memory_allowed).await;
    }
    if let Some(message) = &row.message {
        let rows = tx
            .message_attachments(&row.file.bot_id, std::slice::from_ref(message), true)
            .await?;
        if rows.iter().any(|v| v.file.id == row.file.id) {
            return Ok(true);
        }
        if tx.attachment_message_forgotten(message).await? {
            return Ok(false);
        }
        return owner_memory_visible(tx, row, bot, owner_memory_allowed).await;
    }
    if !memory_file(row)
        && session
            .as_deref()
            .is_some_and(|s| !row.session.is_empty() && row.session == s)
    {
        return Ok(true);
    }
    if tx
        .transcript_has_attachment(&row.file.bot_id, &row.file.id, true)
        .await?
    {
        return Ok(true);
    }
    owner_memory_visible(tx, row, bot, owner_memory_allowed).await
}

pub(super) async fn visible_for_task<M: Send>(
    tx: &mut PgTx<M>,
    row: &files::Record,
    bot: &str,
    task: &str,
) -> Result<bool> {
    Ok(visible_for_task_evidence(tx, row, bot, task)
        .await?
        .is_some())
}

/// Evaluate attachment visibility for an active assistant task (`attachment.read`).
/// Returns `Ok(None)` when denied, `Ok(Some(vec![]))` for non-memory grants
/// (chat message, transcript, assigned todo), or `Ok(Some(evidence_refs))`
/// when authorized via live, scope-checked D27 memory evidence.
pub(super) async fn visible_for_task_evidence<M: Send>(
    tx: &mut PgTx<M>,
    row: &files::Record,
    bot: &str,
    task: &str,
) -> Result<Option<Vec<String>>> {
    if !tx.attachment_task_active(task, bot).await? {
        return Ok(None);
    }
    if bot != row.file.bot_id {
        if tx.todo_has_attachment(&row.file.id, Some(bot)).await? {
            return Ok(Some(Vec::new()));
        }
    } else {
        if tx.todo_has_attachment(&row.file.id, None).await? {
            return Ok(Some(Vec::new()));
        }
        if let Some(message) = &row.message {
            let rows = tx
                .message_attachments(bot, std::slice::from_ref(message), true)
                .await?;
            if rows.iter().any(|v| v.file.id == row.file.id) {
                return Ok(Some(Vec::new()));
            }
        } else if tx
            .transcript_has_attachment(bot, &row.file.id, true)
            .await?
        {
            return Ok(Some(Vec::new()));
        }
    }
    if let Some(message) = &row.message
        && tx.attachment_message_forgotten(message).await?
    {
        return Ok(None);
    }
    let caller = match tx.tool_caller(task).await {
        Ok(c) => c,
        Err(CoreError::Forbidden) => return Ok(None),
        Err(e) => return Err(e),
    };
    if caller.external
        || matches!(
            caller.source,
            Source::Group | Source::Unknown | Source::Finance | Source::ExternalBot
        )
    {
        return Ok(None);
    }
    let search_allowed = tx.memory_tool_search_allowed(bot).await?;
    let reader = match tx
        .task_memory_reader(OWNER, bot, task, search_allowed)
        .await
    {
        Ok(r) => r,
        Err(CoreError::Forbidden) => return Ok(None),
        Err(e) => return Err(e),
    };
    let public = reader.public
        || caller.public
        || caller.channel.is_some()
        || matches!(caller.source, Source::PublicTopic | Source::ChannelOther);
    let local_notes = !public
        && search_allowed
        && matches!(
            caller.source,
            Source::OwnerChat | Source::PrivateTopic | Source::Delegated | Source::Job
        )
        && tx.memory_local_request(task).await?;
    tx.memory_attachment_task_evidence(row, bot, public, search_allowed, local_notes)
        .await
}

#[cfg(test)]
pub(super) async fn retained(tx: &mut PgWrite, row: &files::Record) -> Result<bool> {
    super::bot_lifecycle::retained(tx, row).await
}

pub(super) async fn tool(tx: &mut PgRead, id: &str) -> Result<Option<files::Tool>> {
    let Some((title, status, arguments, created, result)) = tx.preview_tool_call(id).await? else {
        return Ok(None);
    };
    let result = if status == "failed" {
        Some(tool_failure(result.as_deref().unwrap_or_default()))
    } else {
        result
    };
    Ok(Some(files::Tool {
        title,
        status,
        arguments,
        created,
        result,
    }))
}

fn win32_basename(path: &str) -> &str {
    let stripped = path.trim_end_matches(['/', '\\']);
    let without_drive = match stripped.as_bytes() {
        [b, b':', ..] if b.is_ascii_alphabetic() => &stripped[2..],
        _ => stripped,
    };
    let trimmed = without_drive.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        ""
    } else {
        trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed)
    }
}

fn utf16_slice(text: &str, max_units: usize) -> (String, bool) {
    let mut units = 0;
    for (idx, ch) in text.char_indices() {
        let next = units + ch.len_utf16();
        if next > max_units {
            return (text[..idx].to_owned(), true);
        }
        units = next;
    }
    (text.to_owned(), false)
}

pub(super) async fn snapshot(
    tx: &mut PgRead,
    bot: Option<&str>,
    target: &str,
) -> Result<Option<files::Snapshot>> {
    let calls = tx.recent_device_reads(bot).await?;
    let mut matches = Vec::new();
    for (arguments_json, result_json, target_id, created_at) in calls {
        let Ok(args) = serde_json::from_str::<Value>(&arguments_json) else {
            continue;
        };
        let Some(name) = args.get("path").and_then(Value::as_str) else {
            continue;
        };
        if name != target && win32_basename(name) != target {
            continue;
        }
        let Some(raw_json) = result_json else {
            continue;
        };
        let Ok(result) = serde_json::from_str::<Value>(&raw_json) else {
            continue;
        };
        let raw = result
            .as_object()
            .and_then(|o| {
                o.get("content")
                    .filter(|v| !v.is_null())
                    .or_else(|| o.get("text").filter(|v| !v.is_null()))
            })
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or(raw_json);
        let (content, clipped) = utf16_slice(&raw, files::VIEW);
        let truncated = clipped || result.get("truncated") == Some(&Value::Bool(true));
        let origin = json!([target_id, name]).to_string();
        matches.push((
            name.to_owned(),
            files::Snapshot {
                origin,
                content,
                truncated,
                size: raw.len() as u64,
                updated: created_at,
            },
        ));
    }
    if let Some((_, snap)) = matches.iter().find(|(name, _)| name == target) {
        return Ok(Some(files::Snapshot {
            origin: snap.origin.clone(),
            content: snap.content.clone(),
            truncated: snap.truncated,
            size: snap.size,
            updated: snap.updated,
        }));
    }
    let origins: HashSet<&str> = matches.iter().map(|(_, s)| s.origin.as_str()).collect();
    if origins.len() == 1 {
        return Ok(matches.into_iter().next().map(|(_, s)| s));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::{
        access::{Grant, GrantVerifier, Principal, Session, Verification},
        ports::Authorize,
    };
    use core_store::{
        Store, WriteTx,
        postgres::fixture::{Database, call, isolated},
    };
    use core_wire::internal::{RouteTarget, Target};

    struct OwnerGrant {
        wid: Uuid,
        session: String,
    }
    impl GrantVerifier for OwnerGrant {
        async fn verify(&self, v: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(v.grant(
                RouteTarget {
                    wid: self.wid,
                    target: Target::Workspace,
                },
                Principal::User("local-owner".into()),
                Default::default(),
                1,
                Some(Session {
                    id: self.session.clone(),
                    version: 1,
                }),
            ))
        }
    }

    async fn owner_ctx(wid: Uuid, session: &str) -> WorkspaceContext {
        let key = Key::new(&random::<32>().unwrap()).unwrap();
        let target = RouteTarget {
            wid,
            target: Target::Workspace,
        };
        let sess = Session {
            id: session.into(),
            version: 1,
        };
        let env = envelope(
            target,
            1,
            Uuid::new_v4(),
            Some(&sess),
            "GET /api/attachments".into(),
            "/api/attachments",
        )
        .unwrap();
        let proof = key.sign(&env).unwrap();
        OwnerGrant {
            wid,
            session: session.into(),
        }
        .check(proof.signed(), "GET", RouteId("/api/attachments"), &call())
        .await
        .unwrap()
    }

    const SEED: &str = "
        INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
        INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
        INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES
            (app.current_wid(),'b1','personal','local-owner','active'),
            (app.current_wid(),'b2','personal','local-owner','active'),
            (app.current_wid(),'dead','personal','local-owner','deleted');
        INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq) VALUES
            (app.current_wid(),'b1','local-owner',3),
            (app.current_wid(),'dead','local-owner',2);
        INSERT INTO app.conversations(wid,id,workspace_id,owner_user_id,bot_id,title,status,created_at) VALUES
            (app.current_wid(),'c1','personal','local-owner','b1','chat','open',1);
        INSERT INTO app.tasks(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,status,created_at,deadline_at,ended_at) VALUES
            (app.current_wid(),'t-ok','personal','local-owner','b1','c1','succeeded',1,100,2),
            (app.current_wid(),'t-forgotten','personal','local-owner','b1','c1','succeeded',1,100,2),
            (app.current_wid(),'t-group','personal','local-owner','b1','c1','succeeded',1,100,2);
        INSERT INTO app.memory_forgotten_tasks VALUES(app.current_wid(),'t-forgotten');
        INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at,lead_bot_id,dispatch_consent)
            VALUES(app.current_wid(),'g1','grp','{}',1,0,0,1,'b1',0);
        INSERT INTO app.group_roots(wid,id,used,stopped,session_id,fallback_used)
            VALUES(app.current_wid(),'gr1',0,0,'sess-1',0);
        INSERT INTO app.group_task_origins(wid,task_id,root_id,group_id,execution)
            VALUES(app.current_wid(),'t-group','gr1','g1',1);
    ";

    #[tokio::test]
    async fn visibility_and_retention_cover_todos_transcripts_and_memory_evidence() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let ctx = owner_ctx(db.wid, "sess-1").await;
            let other_ctx = owner_ctx(db.wid, "sess-2").await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            db.seed(&store, &ctx, &fence, SEED).await;
            let recent = now_ms();
            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,task_id,created_ms) VALUES
                        (app.current_wid(),'m-ok','b1','local-owner',1,'user','message','k1','see [f](/api/attachments/a-msg)','t-ok',{recent}),
                        (app.current_wid(),'m-for','b1','local-owner',2,'user','message','k2','see [f](/api/attachments/a-for)','t-forgotten',{recent});
                    INSERT INTO app.transcript(wid,id,conversation_id,task_id,role,content,source_key,created_at) VALUES
                        (app.current_wid(),'tr1','c1','t-ok','assistant','![img](/api/attachments/a-tr)','image:1',{recent}),
                        (app.current_wid(),'tr2','c1','t-forgotten','assistant','![img](/api/attachments/a-tr-for)','image:2',{recent});
                    INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,bot_id,priority,status,created_at,updated_at) VALUES
                        (app.current_wid(),'td1','personal','local-owner','todo','b2','普通','todo',1,1);
                    INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,bot_id,title,storage_key,content_hash,source_json,status,created_at,updated_at,access_level) VALUES
                        (app.current_wid(),'doc1','personal','local-owner','bot','b1','私密笔记','memory/doc1',repeat('a',64),'{{}}','active',1,1,'L3'),
                        (app.current_wid(),'doc-unref','personal','local-owner','bot','b1','无引用文档','memory/doc-unref',repeat('b',64),'{{}}','active',1,1,'L1');
                    INSERT INTO app.memory_content(wid,document_id,content) VALUES
                        (app.current_wid(),'doc1','说明见 [h.txt](/api/attachments/a-mem)'),
                        (app.current_wid(),'doc-unref','仅引用了另一个前缀相近文件 /api/attachments/a-mem-unref2');
                    INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at,message_id) VALUES
                        (app.current_wid(),'a-msg','b1','sess-2','a.txt','text/plain',1,1,'m-ok'),
                        (app.current_wid(),'a-for','b1','sess-2','b.txt','text/plain',1,1,'m-for'),
                        (app.current_wid(),'a-tr','b1','sess-2','c.png','image/png',1,1,NULL),
                        (app.current_wid(),'a-tr-for','b1','sess-2','d.png','image/png',1,1,NULL),
                        (app.current_wid(),'a-todo','dead','sess-2','e.png','image/png',1,1,NULL),
                        (app.current_wid(),'a-own','b1','sess-1','f.txt','text/plain',1,{recent},NULL),
                        (app.current_wid(),'a-old','b1','sess-2','g.txt','text/plain',1,1,NULL),
                        (app.current_wid(),'a-mem','b1','memory:doc1','h.txt','text/plain',1,1,NULL),
                        (app.current_wid(),'a-mem-missing','b1','memory:no-such-doc','m.txt','text/plain',1,{recent},NULL),
                        (app.current_wid(),'a-mem-unref','b1','memory:doc-unref','u.txt','text/plain',1,{recent},NULL);
                    INSERT INTO app.todo_attachments(wid,todo_id,attachment_id,sort_order,created_at) VALUES
                        (app.current_wid(),'td1','a-todo',0,1);"
                ),
            )
            .await;

            let mut read = store.read(&ctx).await.unwrap();
            async fn check(tx: &mut PgRead, id: &str, bot: Option<&str>) -> Result<bool> {
                let row = tx.attachment(id).await.unwrap().unwrap();
                visible(tx, &row, bot).await
            }
            assert!(check(&mut read, "a-msg", Some("b1")).await.unwrap());
            assert!(!check(&mut read, "a-msg", Some("b2")).await.unwrap());
            assert!(!check(&mut read, "a-for", Some("b1")).await.unwrap());
            assert!(check(&mut read, "a-tr", Some("b1")).await.unwrap());
            assert!(!check(&mut read, "a-tr-for", Some("b1")).await.unwrap());
            assert!(check(&mut read, "a-todo", None).await.unwrap());
            assert!(check(&mut read, "a-todo", Some("b2")).await.unwrap());
            assert!(!check(&mut read, "a-todo", Some("b1")).await.unwrap());
            assert!(!check(&mut read, "a-todo", Some("dead")).await.unwrap());
            assert!(check(&mut read, "a-own", None).await.unwrap());
            assert!(!check(&mut read, "a-old", None).await.unwrap());
            // Live D27 bot-private document authorizes owner & owning bot, rejects cross-bot.
            assert!(check(&mut read, "a-mem", None).await.unwrap());
            assert!(check(&mut read, "a-mem", Some("b1")).await.unwrap());
            assert!(!check(&mut read, "a-mem", Some("b2")).await.unwrap());
            // Missing doc or existing doc without exact attachment reference fails closed.
            assert!(!check(&mut read, "a-mem-missing", None).await.unwrap());
            assert!(!check(&mut read, "a-mem-unref", None).await.unwrap());
            assert!(!check(&mut read, "a-mem-unref", Some("b1")).await.unwrap());
            drop(read);

            let mut other_read = store.read(&other_ctx).await.unwrap();
            let own_row = other_read.attachment("a-own").await.unwrap().unwrap();
            assert!(!visible(&mut other_read, &own_row, None).await.unwrap());
            drop(other_read);

            let mut tx = store.write(&ctx, &fence).await.unwrap();
            for (id, expected) in [
                ("a-msg", true),
                ("a-tr", true),
                ("a-todo", true),
                ("a-own", true),
                ("a-mem", true),
                ("a-mem-missing", false),
                ("a-mem-unref", false),
                ("a-old", false),
                ("a-tr-for", false),
            ] {
                let row = tx.attachment(id).await.unwrap().unwrap();
                assert_eq!(retained(&mut tx, &row).await.unwrap(), expected, "{id}");
            }
            tx.commit().await.unwrap();
        })
        .await
    }

    #[tokio::test]
    async fn tool_and_snapshot_respect_forgetting_groups_and_disambiguation() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let ctx = owner_ctx(db.wid, "sess-1").await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            db.seed(&store, &ctx, &fence, SEED).await;
            db.seed(
                &store,
                &ctx,
                &fence,
                r#"INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
                    VALUES(app.current_wid(),'rs1','personal','local-owner','c1','b1','rs1','1','1','active',1);
                INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
                    VALUES
                    (app.current_wid(),'r-ok','t-ok','personal','local-owner','c1','b1','rs1',1,'w','c',1,'m','ended',1,2),
                    (app.current_wid(),'r-for','t-forgotten','personal','local-owner','c1','b1','rs1',1,'w','c',1,'m','ended',1,2),
                    (app.current_wid(),'r-grp','t-group','personal','local-owner','c1','b1','rs1',1,'w','c',1,'m','ended',1,2);
                INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,result_json,result_hash,created_at,retention_stage) VALUES
                    (app.current_wid(),'tc-ok','t-ok','r-ok','personal','local-owner','c1','b1','rs1','e1','p1','device.read','1','device','dev1','{"path":"C:\\work\\a.txt"}','{}',repeat('a',64),'succeeded','{"content":"hello"}',repeat('b',64),10,0),
                    (app.current_wid(),'tc-fail','t-ok','r-ok','personal','local-owner','c1','b1','rs1','e2','p2','device.read','1','device','dev1','{"path":"x"}','{}',repeat('c',64),'failed','{"error":"secret=sk-1234567890 stack trace","debug":"private"}',repeat('d',64),11,1),
                    (app.current_wid(),'tc-scrub','t-ok','r-ok','personal','local-owner','c1','b1','rs1','e3','p3','device.read','1','device','dev1','{}','{}',repeat('e',64),'succeeded','{"content":"x"}',repeat('f',64),12,2),
                    (app.current_wid(),'tc-for','t-forgotten','r-for','personal','local-owner','c1','b1','rs1','e4','p4','device.read','1','device','dev1','{"path":"for.txt"}','{}',repeat('1',64),'succeeded','{"content":"secret"}',repeat('2',64),13,0),
                    (app.current_wid(),'tc-grp','t-group','r-grp','personal','local-owner','c1','b1','rs1','e5','p5','device.read','1','device','dev1','{"path":"grp.txt"}','{}',repeat('3',64),'succeeded','{"content":"grp"}',repeat('4',64),14,0),
                    (app.current_wid(),'tc-amb1','t-ok','r-ok','personal','local-owner','c1','b1','rs1','e6','p6','device.read','1','device','dev1','{"path":"dir1/dup.txt"}','{}',repeat('5',64),'succeeded','{"content":"one"}',repeat('6',64),15,0),
                    (app.current_wid(),'tc-amb2','t-ok','r-ok','personal','local-owner','c1','b1','rs1','e7','p7','device.read','1','device','dev1','{"path":"dir2/dup.txt"}','{}',repeat('7',64),'succeeded','{"content":"two"}',repeat('8',64),16,0);"#,
            )
            .await;

            let mut read = store.read(&ctx).await.unwrap();
            let ok = tool(&mut read, "tc-ok").await.unwrap().unwrap();
            assert_eq!(ok.title, "device.read");
            assert_eq!(ok.result.as_deref(), Some(r#"{"content":"hello"}"#));

            let failed = tool(&mut read, "tc-fail").await.unwrap().unwrap();
            let text = failed.result.unwrap();
            assert!(!text.contains("sk-"));
            assert!(!text.contains("private"));
            assert_eq!(text, "操作未能完成，请稍后再试。");

            assert!(tool(&mut read, "tc-scrub").await.unwrap().is_none());
            assert!(tool(&mut read, "tc-for").await.unwrap().is_none());
            assert!(tool(&mut read, "tc-grp").await.unwrap().is_none());

            let by_base = snapshot(&mut read, Some("b1"), "a.txt")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(by_base.content, "hello");
            assert_eq!(by_base.origin, r#"["dev1","C:\\work\\a.txt"]"#);

            assert!(snapshot(&mut read, Some("b1"), "for.txt").await.unwrap().is_none());
            assert!(snapshot(&mut read, Some("b1"), "grp.txt").await.unwrap().is_none());
            assert!(snapshot(&mut read, Some("b1"), "dup.txt").await.unwrap().is_none());
            let exact = snapshot(&mut read, Some("b1"), "dir1/dup.txt")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(exact.content, "one");
        })
        .await
    }

    struct LocalRefs;
    impl files::References<PgRead, PgWrite> for LocalRefs {
        fn visible<'a>(
            &'a self,
            tx: &'a mut PgRead,
            r: &'a files::Record,
            b: Option<&'a str>,
        ) -> core_domain::domains::sync_push::Pending<'a, bool> {
            Box::pin(visible(tx, r, b))
        }
        fn sweep_retained<'a>(
            &'a self,
            tx: &'a mut PgRead,
            r: &'a files::Record,
        ) -> core_domain::domains::sync_push::Pending<'a, bool> {
            Box::pin(tx.attachment_retained(r))
        }
        fn retained<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            r: &'a files::Record,
        ) -> core_domain::domains::sync_push::Pending<'a, bool> {
            Box::pin(retained(tx, r))
        }
        fn cli_object<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            k: &'a str,
        ) -> core_domain::domains::sync_push::Pending<'a, bool> {
            Box::pin(tx.cli_object(k))
        }
        fn tool<'a>(
            &'a self,
            tx: &'a mut PgRead,
            id: &'a str,
        ) -> core_domain::domains::sync_push::Pending<'a, Option<files::Tool>> {
            Box::pin(tool(tx, id))
        }
        fn snapshot<'a>(
            &'a self,
            tx: &'a mut PgRead,
            b: Option<&'a str>,
            p: &'a str,
        ) -> core_domain::domains::sync_push::Pending<'a, Option<files::Snapshot>> {
            Box::pin(snapshot(tx, b, p))
        }
    }

    #[tokio::test]
    async fn sweep_rechecks_new_and_reactivated_references_without_replaying_large_reads() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let ctx = owner_ctx(db.wid, "sess-1").await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            db.seed(&store, &ctx, &fence, SEED).await;
            db.seed(&store, &ctx, &fence,
                "INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at)
                    SELECT app.current_wid(),id,'b1','sess-1','a.txt','text/plain',1,1
                    FROM unnest(ARRAY['new-ref','new-ref-long','new-note','revived','bound','fixed','gone']) id;
                 INSERT INTO app.attachment_bytes VALUES(app.current_wid(),'fixed','old');
                 INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,bot_id,title,
                     storage_key,content_hash,source_json,status,created_at,updated_at)
                    VALUES(app.current_wid(),'doc','personal','local-owner','bot','b1','doc',
                         'memory/doc',repeat('a',64),'{}','deleted',1,1);
                 INSERT INTO app.memory_content(wid,document_id,content)
                    VALUES(app.current_wid(),'doc','/api/attachments/revived')").await;
            let at = now_ms();
            let plan = store.read(&ctx).await.unwrap()
                .plan_attachment_sweep(at, false, &LocalRefs).await.unwrap();
            // Restore an existing document without touching its text. Add a
            // separate live URL, bind a draft and repair local bytes.
            db.seed(&store, &ctx, &fence,
                "UPDATE app.memory_documents SET status='active' WHERE id='doc';
                 INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,bot_id,title,
                     storage_key,content_hash,source_json,status,created_at,updated_at)
                    VALUES(app.current_wid(),'note','personal','local-owner','bot','b1','note',
                         'memory/note',repeat('b',64),'{}','active',1,1);
                 INSERT INTO app.memory_content(wid,document_id,content)
                    VALUES(app.current_wid(),'note','/api/attachments/new-note');
                 INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms)
                    VALUES(app.current_wid(),'msg','b1','local-owner',1,'user','message','k1',
                           '/api/attachments/new-ref-long',2);
                 UPDATE app.chat_attachments SET message_id='msg' WHERE id='bound';
                 UPDATE app.attachment_bytes SET ciphertext='repaired' WHERE id='fixed'").await;
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.apply_attachment_sweep(plan, None).await.unwrap();
            tx.commit().await.unwrap();
            let mut read = store.read(&ctx).await.unwrap();
            assert!(read.attachment("gone").await.unwrap().is_none());
            for id in ["new-ref", "new-ref-long", "new-note", "revived", "bound", "fixed"] {
                assert!(read.attachment(id).await.unwrap().is_some(), "{id}");
            }
            let plan = read.plan_attachment_sweep(at + 61000, false, &LocalRefs).await.unwrap();
            drop(read);
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.apply_attachment_sweep(plan, None).await.unwrap();
            tx.commit().await.unwrap();
            let mut read = store.read(&ctx).await.unwrap();
            assert!(read.attachment("fixed").await.unwrap().is_none());
            for id in ["new-ref", "new-ref-long", "new-note", "revived", "bound"] {
                assert!(read.attachment(id).await.unwrap().is_some(), "{id}");
            }
        }).await
    }

    #[tokio::test]
    async fn deleted_bot_cleanup_withdraws_normal_attachments_and_retains_todo_and_memory_refs() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let ctx = owner_ctx(db.wid, "sess-1").await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            db.seed(&store, &ctx, &fence, SEED).await;
            let recent = now_ms();
            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms) VALUES
                        (app.current_wid(),'m-dead','dead','local-owner',1,'user','message','k-dead','see [f](/api/attachments/a-dead-msg)',{recent});
                     INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,bot_id,priority,status,created_at,updated_at) VALUES
                        (app.current_wid(),'td-keep','personal','local-owner','keep','b2','普通','todo',1,1);
                     INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,bot_id,title,storage_key,content_hash,source_json,status,created_at,updated_at,access_level) VALUES
                        (app.current_wid(),'doc-ws','personal','local-owner','workspace',NULL,'共享文档','memory/doc-ws',repeat('a',64),'{{}}','active',1,1,'L1'),
                        (app.current_wid(),'doc-dead-priv','personal','local-owner','bot','dead','已删助手私密文档','memory/doc-dead-priv',repeat('b',64),'{{}}','active',1,1,'L3');
                     INSERT INTO app.memory_content(wid,document_id,content) VALUES
                        (app.current_wid(),'doc-ws','共享附件 [mem.txt](/api/attachments/a-dead-mem)'),
                        (app.current_wid(),'doc-dead-priv','私密附件 [priv.txt](/api/attachments/a-dead-priv-mem)');
                     INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at,message_id) VALUES
                        (app.current_wid(),'a-dead-msg','dead','sess-1','msg.txt','text/plain',1024,{recent},'m-dead'),
                        (app.current_wid(),'a-dead-unbound','dead','sess-1','draft.txt','text/plain',1024,{recent},NULL),
                        (app.current_wid(),'a-dead-todo','dead','sess-1','todo.png','image/png',1024,{recent},'m-dead'),
                        (app.current_wid(),'a-dead-mem','dead','memory:doc-ws','mem.txt','text/plain',1024,{recent},NULL),
                        (app.current_wid(),'a-dead-priv-mem','dead','memory:doc-dead-priv','priv.txt','text/plain',1024,{recent},NULL);
                     INSERT INTO app.todo_attachments(wid,todo_id,attachment_id,sort_order,created_at) VALUES
                        (app.current_wid(),'td-keep','a-dead-todo',0,1);
                     INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at,phase) VALUES
                        (app.current_wid(),'op-del','prev-del','dead',1,'attachments');"
                ),
            )
            .await;

            let mut tx = store.write(&ctx, &fence).await.unwrap();
            for (id, expected) in [
                ("a-dead-msg", false),
                ("a-dead-unbound", false),
                ("a-dead-priv-mem", false),
                ("a-dead-todo", true),
                ("a-dead-mem", true),
            ] {
                let row = tx.attachment(id).await.unwrap().unwrap();
                assert_eq!(retained(&mut tx, &row).await.unwrap(), expected, "{id}");
            }
            let next = tx
                .clean_attachment_page("op-del", "dead", "", 16, &LocalRefs)
                .await
                .unwrap();
            assert!(next.is_none());
            tx.commit().await.unwrap();

            let remaining: Vec<String> = sqlx::query_scalar(
                "SELECT id FROM app.chat_attachments WHERE wid=$1 ORDER BY id",
            )
            .bind(db.wid)
            .fetch_all(&db.admin)
            .await
            .unwrap();
            assert_eq!(remaining, vec!["a-dead-mem", "a-dead-todo"]);

            let retained_ids: Vec<String> = sqlx::query_scalar(
                "SELECT attachment_id FROM app.attachment_retained WHERE wid=$1 AND operation_id='op-del' ORDER BY attachment_id",
            )
            .bind(db.wid)
            .fetch_all(&db.admin)
            .await
            .unwrap();
            assert_eq!(retained_ids, vec!["a-dead-mem", "a-dead-todo"]);

            // Detached memory attachment stays visible via its surviving workspace doc,
            // and immediately becomes invisible once that workspace doc is deleted.
            let mut read = store.read(&ctx).await.unwrap();
            let detached = read.attachment("a-dead-mem").await.unwrap().unwrap();
            assert!(detached.session.is_empty());
            assert!(visible(&mut read, &detached, None).await.unwrap());
            assert!(visible(&mut read, &detached, Some("b2")).await.unwrap());
            drop(read);

            db.seed(
                &store,
                &ctx,
                &fence,
                "UPDATE app.memory_documents SET status='deleted' WHERE wid=app.current_wid() AND id='doc-ws'",
            )
            .await;
            let mut read = store.read(&ctx).await.unwrap();
            let detached = read.attachment("a-dead-mem").await.unwrap().unwrap();
            assert!(!visible(&mut read, &detached, None).await.unwrap());
            assert!(!visible(&mut read, &detached, Some("b2")).await.unwrap());
        })
        .await
    }

    #[tokio::test]
    async fn memory_attachment_boundaries_cover_cross_bot_external_channel_revocation_and_ownership()
     {
        struct PrincipalGrant {
            wid: Uuid,
            principal: Principal,
            session: Option<Session>,
        }
        impl GrantVerifier for PrincipalGrant {
            async fn verify(&self, v: Verification<'_>, _: &Call) -> Result<Grant> {
                Ok(v.grant(
                    RouteTarget {
                        wid: self.wid,
                        target: Target::Workspace,
                    },
                    self.principal.clone(),
                    Default::default(),
                    1,
                    self.session.clone(),
                ))
            }
        }
        async fn make_ctx(
            wid: Uuid,
            principal: Principal,
            session: Option<&str>,
        ) -> WorkspaceContext {
            let key = Key::new(&random::<32>().unwrap()).unwrap();
            let target = RouteTarget {
                wid,
                target: Target::Workspace,
            };
            let sess = session.map(|s| Session {
                id: s.into(),
                version: 1,
            });
            let env = envelope(
                target,
                1,
                Uuid::new_v4(),
                sess.as_ref(),
                "GET /api/attachments".into(),
                "/api/attachments",
            )
            .unwrap();
            let proof = key.sign(&env).unwrap();
            PrincipalGrant {
                wid,
                principal,
                session: sess,
            }
            .check(proof.signed(), "GET", RouteId("/api/attachments"), &call())
            .await
            .unwrap()
        }

        isolated(|db: Database| async move {
            let store = db.store().await;
            let ctx = owner_ctx(db.wid, "sess-1").await;
            let fin_ctx = owner_ctx(db.wid, "sess-fin").await;
            let job_ctx = make_ctx(db.wid, Principal::Job("workspace".into()), None).await;
            let ext_ctx = make_ctx(db.wid, Principal::ExternalBot("ext1".into()), None).await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            db.seed(&store, &ctx, &fence, SEED).await;
            let h64 = "a".repeat(64);
            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES
                        (app.current_wid(),'ext1','personal','local-owner','active');
                     INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at) VALUES
                        (app.current_wid(),'ext1','grok',repeat('e',64),1,1);
                     INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version) VALUES
                        (app.current_wid(),'b1','personal','local-owner','{{\"inheritDefaults\":true}}','ask',1),
                        (app.current_wid(),'b2','personal','local-owner','{{\"inheritDefaults\":true}}','ask',1);
                     INSERT INTO app.workspace_memory_settings(wid,id,enabled) VALUES(app.current_wid(),1,1);
                     INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES
                        (app.current_wid(),'b1',1,1),
                        (app.current_wid(),'b2',1,1);
                     INSERT INTO app.stock_finance_bindings(wid,instance_id,issuer,subject,grant_id,lease,expires_at,connector_id) VALUES
                        (app.current_wid(),'fin-1','https://stock.example','sub-1','g-1','lease-1',9999999999999,'c-fin');
                     INSERT INTO app.stock_finance_sessions(wid,session_id,instance_id,grant_id,lease) VALUES
                        (app.current_wid(),'sess-fin','fin-1','g-1','lease-1');
                     INSERT INTO app.conversations(wid,id,workspace_id,owner_user_id,bot_id,title,status,created_at) VALUES
                        (app.current_wid(),'c-chan','personal','local-owner','b1','飞书私聊','open',1),
                        (app.current_wid(),'c-pub','personal','local-owner','b1','公开话题','open',1),
                        (app.current_wid(),'c-b2','personal','local-owner','b2','助手2','open',1);
                     INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at) VALUES
                        (app.current_wid(),'c-chan','b1','private','{{\"channel\":\"feishu\"}}',1),
                        (app.current_wid(),'c-pub','b1','public','{{}}',1);
                     INSERT INTO app.tasks(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,status,created_at,deadline_at) VALUES
                        (app.current_wid(),'t-priv','personal','local-owner','b1','c1','running',1,9999999999999),
                        (app.current_wid(),'t-chan','personal','local-owner','b1','c-chan','running',1,9999999999999),
                        (app.current_wid(),'t-pub','personal','local-owner','b1','c-pub','running',1,9999999999999),
                        (app.current_wid(),'t-b2','personal','local-owner','b2','c-b2','running',1,9999999999999);
                     INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key) VALUES
                        (app.current_wid(),'t-priv','b1','owner','src-priv'),
                        (app.current_wid(),'t-chan','b1','owner','src-chan'),
                        (app.current_wid(),'t-pub','b1','owner','src-pub'),
                        (app.current_wid(),'t-b2','b2','owner','src-b2');
                     INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at) VALUES
                        (app.current_wid(),'rs-b2','personal','local-owner','c-b2','b2','rs-b2','1','1','active',1);
                     INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at) VALUES
                        (app.current_wid(),'run-b2','t-b2','personal','local-owner','c-b2','b2','rs-b2',1,'w','c',1,'m','active',1);
                     INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,result_json,result_hash,created_at) VALUES
                        (app.current_wid(),'tc-b2-forge','t-b2','run-b2','personal','local-owner','c-b2','b2','rs-b2','e1','p1','memory.save','1','memory','doc-forge','{{}}','{{}}','{h64}','succeeded','{{}}','{h64}',1);
                     INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,bot_id,title,storage_key,content_hash,source_json,status,created_at,updated_at,access_level) VALUES
                        (app.current_wid(),'doc-ws-l1','personal','local-owner','workspace',NULL,'公开共享','memory/doc-ws-l1','{h64}','{{}}','active',1,1,'L1'),
                        (app.current_wid(),'doc-ws-l3','personal','local-owner','workspace',NULL,'私密共享','memory/doc-ws-l3','{h64}','{{}}','active',1,1,'L3'),
                        (app.current_wid(),'doc-bot-b1','personal','local-owner','bot','b1','助手1私有','memory/doc-bot-b1','{h64}','{{}}','active',1,1,'L1'),
                        (app.current_wid(),'doc-forge','personal','local-owner','workspace',NULL,'跨助手伪造引用','memory/doc-forge','{h64}','{{\"actor\":\"agent\",\"callId\":\"tc-b2-forge\"}}','active',1,1,'L1');
                     INSERT INTO app.memory_content(wid,document_id,content) VALUES
                        (app.current_wid(),'doc-ws-l1','公开资料 /api/attachments/a-ws-l1'),
                        (app.current_wid(),'doc-ws-l3','私密资料 /api/attachments/a-ws-l3'),
                        (app.current_wid(),'doc-bot-b1','私有资料 /api/attachments/a-bot-b1'),
                        (app.current_wid(),'doc-forge','试图引用他人的 /api/attachments/a-b1-raw');
                     INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,bot_id,kind,title,content,tags_json,source_kind,source_ref,sensitivity,status,version,content_hash,created_at,updated_at) VALUES
                        (app.current_wid(),'note-ws','personal','local-owner','workspace',NULL,'fact','公开笔记','记录 /api/attachments/a-note-ws','[]','ui','','normal','active',1,'{h64}',1,1),
                        (app.current_wid(),'note-restr','personal','local-owner','workspace',NULL,'fact','私密笔记','病历 /api/attachments/a-note-restr','[]','ui','','restricted','active',1,'{h64}',1,1);
                     INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms) VALUES
                        (app.current_wid(),'m-topic-src','b1','local-owner',1,'c1','user','message','k-topic','共享主题原文',1);
                     INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at) VALUES
                        (app.current_wid(),'t-shared','b1','topic','共享主题','详见 /api/attachments/a-topic',jsonb_build_array(jsonb_build_object('id','m-topic-src','hash',encode(sha256(convert_to('共享主题原文','UTF8')),'hex')))::text,1,1);
                     INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary,owner,sensitivity) VALUES
                        (app.current_wid(),'t-shared','b1','摘要','user','normal');
                     INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at,message_id) VALUES
                        (app.current_wid(),'a-ws-l1','b1','memory:doc-ws-l1','ws1.txt','text/plain',1,1,NULL),
                        (app.current_wid(),'a-ws-l3','b1','memory:doc-ws-l3','ws3.txt','text/plain',1,1,NULL),
                        (app.current_wid(),'a-bot-b1','b1','memory:doc-bot-b1','bot1.txt','text/plain',1,1,NULL),
                        (app.current_wid(),'a-b1-raw','b1','sess-other','raw.txt','text/plain',1,1,NULL),
                        (app.current_wid(),'a-note-ws','b1','memory:note-ws','n1.txt','text/plain',1,1,NULL),
                        (app.current_wid(),'a-note-restr','b1','memory:note-restr','n2.txt','text/plain',1,1,NULL),
                        (app.current_wid(),'a-topic','b1','memory:t-shared','top.txt','text/plain',1,1,NULL);"
                ),
            )
            .await;

            // 1. Finance session cannot read any memory attachment.
            let mut fin_read = store.read(&fin_ctx).await.unwrap();
            let ws_l1 = fin_read.attachment("a-ws-l1").await.unwrap().unwrap();
            assert!(!visible(&mut fin_read, &ws_l1, None).await.unwrap());
            drop(fin_read);

            // 2. External bot can read L1 workspace doc & normal workspace note,
            //    but is denied L3 workspace doc, bot-private doc, restricted note, and automatic topic.
            let mut ext_read = store.read(&ext_ctx).await.unwrap();
            for (id, expected) in [
                ("a-ws-l1", true),
                ("a-note-ws", true),
                ("a-ws-l3", false),
                ("a-bot-b1", false),
                ("a-note-restr", false),
                ("a-topic", false),
            ] {
                let row = ext_read.attachment(id).await.unwrap().unwrap();
                assert_eq!(
                    ext_read
                        .memory_attachment_visible(
                            &row,
                            MemoryAttachmentScope::ExternalBot { bot: "ext1" },
                        )
                        .await
                        .unwrap(),
                    expected,
                    "ext1 {id}"
                );
            }
            drop(ext_read);

            // 3. Task-scoped boundaries: private owner chat vs Feishu channel vs public topic vs cross-bot.
            let mut job_read = store.read(&job_ctx).await.unwrap();
            for (id, bot, task, expected) in [
                // Private local owner task can read own L1/L3/bot/notes/topic.
                ("a-ws-l1", "b1", "t-priv", true),
                ("a-ws-l3", "b1", "t-priv", true),
                ("a-bot-b1", "b1", "t-priv", true),
                ("a-note-ws", "b1", "t-priv", true),
                ("a-note-restr", "b1", "t-priv", true),
                ("a-topic", "b1", "t-priv", true),
                // Feishu channel & public topic allow L1 workspace doc, deny L3, notes, and private-chat topics.
                ("a-ws-l1", "b1", "t-chan", true),
                ("a-ws-l3", "b1", "t-chan", false),
                ("a-note-ws", "b1", "t-chan", false),
                ("a-note-restr", "b1", "t-chan", false),
                ("a-topic", "b1", "t-chan", false),
                ("a-ws-l1", "b1", "t-pub", true),
                ("a-ws-l3", "b1", "t-pub", false),
                ("a-note-ws", "b1", "t-pub", false),
                // Cross-bot b2 can read workspace docs & granted user topic,
                // but is denied b1's private doc and forged workspace doc citing b1's raw file.
                ("a-ws-l1", "b2", "t-b2", true),
                ("a-bot-b1", "b2", "t-b2", false),
                ("a-b1-raw", "b2", "t-b2", false),
                ("a-topic", "b2", "t-b2", true),
            ] {
                let row = job_read.attachment(id).await.unwrap().unwrap();
                assert_eq!(
                    visible_for_task(&mut job_read, &row, bot, task)
                        .await
                        .unwrap(),
                    expected,
                    "{bot}/{task} {id}"
                );
            }
            drop(job_read);

            // 4. Revoking b2's user_topic_access immediately denies b2 while keeping b1 allowed;
            //    deleting the source message revokes the topic for everyone.
            db.seed(
                &store,
                &ctx,
                &fence,
                "INSERT INTO app.user_topic_access(wid,topic_id,principal,role,granted_by_bot,task_id,quote,updated_at)
                 VALUES(app.current_wid(),'t-shared','b2','none','b1','t-priv','',2);",
            )
            .await;
            let mut job_read = store.read(&job_ctx).await.unwrap();
            let topic_row = job_read.attachment("a-topic").await.unwrap().unwrap();
            assert!(!visible_for_task(&mut job_read, &topic_row, "b2", "t-b2").await.unwrap());
            assert!(visible_for_task(&mut job_read, &topic_row, "b1", "t-priv").await.unwrap());
            drop(job_read);

            db.seed(
                &store,
                &ctx,
                &fence,
                "UPDATE app.message SET deleted_ms=5 WHERE wid=app.current_wid() AND id='m-topic-src'",
            )
            .await;
            let mut job_read = store.read(&job_ctx).await.unwrap();
            let topic_row = job_read.attachment("a-topic").await.unwrap().unwrap();
            assert!(!visible_for_task(&mut job_read, &topic_row, "b1", "t-priv").await.unwrap());
            drop(job_read);

            // 5. Reusable lifecycle ownership queries report exact bot vs surviving ownership.
            let mut read = store.read(&ctx).await.unwrap();
            let bot_own = read.bot_memory_ownership("b1").await.unwrap();
            assert_eq!(bot_own.bot_documents, 1);
            assert_eq!(bot_own.shared_user_topics, 1);
            let retained_for_b1 = read
                .bot_memory_retained_attachment_ids("b1", "", 16)
                .await
                .unwrap();
            assert_eq!(
                retained_for_b1,
                vec!["a-note-restr", "a-note-ws", "a-ws-l1", "a-ws-l3"]
            );
            let ws_row = read.attachment("a-ws-l1").await.unwrap().unwrap();
            let ws_own = read
                .memory_attachment_ownership(&ws_row, Some("b1"))
                .await
                .unwrap();
            assert!(ws_own.has_surviving_reference_without_bot("b1"));
            let priv_row = read.attachment("a-bot-b1").await.unwrap().unwrap();
            let priv_own = read
                .memory_attachment_ownership(&priv_row, Some("b1"))
                .await
                .unwrap();
            assert!(!priv_own.has_surviving_reference_without_bot("b1"));
        })
        .await
    }
}
