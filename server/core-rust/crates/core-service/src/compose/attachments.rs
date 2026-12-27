//! D14 attachment references, retention and preview wiring across D07/D08/D10/D25.
//! D27 memory references are not merged yet: memory-scoped files fail closed with a
//! named error on visibility reads and are conservatively retained during cleanup.
use super::*;
use core_domain::{
    domains::{attachments as files, sync_push::now_ms},
    error::tool_failure,
};
use core_store::{
    ReadTx,
    postgres::{PgRead, PgTx, PgWrite},
};
use serde_json::{Value, json};
use std::collections::HashSet;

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

pub(super) async fn visible_tx<M: Send>(
    tx: &mut PgTx<M>,
    row: &files::Record,
    bot: Option<&str>,
) -> Result<bool> {
    let session = match tx.context().principal() {
        Principal::Job(_) => None,
        _ => Some(super::adapters::owner(tx.context())?.to_owned()),
    };
    if let Some(target) = bot {
        if !tx.attachment_bot(target, false).await? {
            return Ok(false);
        }
        if target != row.file.bot_id {
            if tx.todo_has_attachment(&row.file.id, Some(target)).await? {
                return Ok(true);
            }
            if memory_file(row) {
                return Err(missing("D14 references / D27 memory"));
            }
            return Ok(false);
        }
    }
    if tx.todo_has_attachment(&row.file.id, None).await? {
        return Ok(true);
    }
    if !tx.attachment_bot(&row.file.bot_id, false).await? {
        if row.message.is_none() && (memory_file(row) || row.session.is_empty()) {
            return Err(missing("D14 references / D27 memory"));
        }
        return Ok(false);
    }
    if let Some(message) = &row.message {
        let rows = tx
            .message_attachments(&row.file.bot_id, std::slice::from_ref(message), true)
            .await?;
        return Ok(rows.iter().any(|v| v.file.id == row.file.id));
    }
    if session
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
    if memory_file(row) {
        return Err(missing("D14 references / D27 memory"));
    }
    Ok(false)
}

pub(super) async fn retained(tx: &mut PgWrite, row: &files::Record) -> Result<bool> {
    if tx.todo_has_attachment(&row.file.id, None).await? {
        return Ok(true);
    }
    if memory_file(row) {
        return Ok(true);
    }
    let live_bot = tx.attachment_bot(&row.file.bot_id, false).await?;
    if !live_bot {
        // Deleted bot: only independent references (todos above, or memory-scoped
        // files until D27 lands) remain retained; ordinary bot message and unbound
        // attachments must return false so D06 deletes them and frees quota.
        return Ok(false);
    }
    if let Some(message) = &row.message {
        let rows = tx
            .message_attachments(&row.file.bot_id, std::slice::from_ref(message), false)
            .await?;
        if rows.iter().any(|v| v.file.id == row.file.id) {
            return Ok(true);
        }
        return tx
            .transcript_has_attachment(&row.file.bot_id, &row.file.id, false)
            .await;
    }
    if !tx.attachment_expired(&row.file.id, now_ms()).await? {
        return Ok(true);
    }
    tx.transcript_has_attachment(&row.file.bot_id, &row.file.id, false)
        .await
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
    async fn visibility_and_retention_cover_todos_transcripts_and_memory_gap() {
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
                    INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at,message_id) VALUES
                        (app.current_wid(),'a-msg','b1','sess-2','a.txt','text/plain',1,1,'m-ok'),
                        (app.current_wid(),'a-for','b1','sess-2','b.txt','text/plain',1,1,'m-for'),
                        (app.current_wid(),'a-tr','b1','sess-2','c.png','image/png',1,1,NULL),
                        (app.current_wid(),'a-tr-for','b1','sess-2','d.png','image/png',1,1,NULL),
                        (app.current_wid(),'a-todo','dead','sess-2','e.png','image/png',1,1,NULL),
                        (app.current_wid(),'a-own','b1','sess-1','f.txt','text/plain',1,{recent},NULL),
                        (app.current_wid(),'a-old','b1','sess-2','g.txt','text/plain',1,1,NULL),
                        (app.current_wid(),'a-mem','b1','memory:doc1','h.txt','text/plain',1,1,NULL);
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
            let err = check(&mut read, "a-mem", None).await.unwrap_err();
            assert!(matches!(
                err,
                CoreError::Legacy {
                    status: 503,
                    code: Some("domain_unavailable"),
                    ..
                }
            ));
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

    #[tokio::test]
    async fn deleted_bot_cleanup_withdraws_normal_attachments_and_retains_todo_and_memory_refs() {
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
            fn retained<'a>(
                &'a self,
                tx: &'a mut PgWrite,
                r: &'a files::Record,
            ) -> core_domain::domains::sync_push::Pending<'a, bool> {
                Box::pin(retained(tx, r))
            }
            fn cli_bytes<'a>(
                &'a self,
                tx: &'a mut PgWrite,
            ) -> core_domain::domains::sync_push::Pending<'a, i64> {
                Box::pin(tx.cli_bytes())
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
                     INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at,message_id) VALUES
                        (app.current_wid(),'a-dead-msg','dead','sess-1','msg.txt','text/plain',1024,{recent},'m-dead'),
                        (app.current_wid(),'a-dead-unbound','dead','sess-1','draft.txt','text/plain',1024,{recent},NULL),
                        (app.current_wid(),'a-dead-todo','dead','sess-1','todo.png','image/png',1024,{recent},'m-dead'),
                        (app.current_wid(),'a-dead-mem','dead','memory:doc1','mem.txt','text/plain',1024,{recent},NULL);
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
        })
        .await
    }
}
