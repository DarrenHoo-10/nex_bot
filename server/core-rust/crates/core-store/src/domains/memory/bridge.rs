//! D26 adapters. Recheck the binding for each snapshot (including the
//! snapshot following model I/O) and again inside every mutation.
use super::*;

use core_domain::{
    access::WorkspaceContext,
    domains::library::{
        self as lib, Change, Document, MemoryWrite, Policy, Snapshot, Sources, edit::stale,
        wiki::Page,
    },
};
use std::{collections::HashMap, sync::Arc};
pub(crate) mod catalog;
mod notes;
mod pages;
mod sources;
pub use notes::NoteIndexInput;
use pages::page_visibility;
pub use pages::{LibrarySnapshot, PageVector};

/// W does not hold SELECT on G's session directory. The verifier is injected
/// by the composition root and checks current login/finance or device + group.
pub trait LibraryGate: Send + Sync {
    fn verify(&self, context: &WorkspaceContext) -> Result<LibraryGrant>;
}
pub struct LibraryGrant {
    pub owner: String,
    pub finance: bool,
    pub public_group: bool,
}
#[derive(Clone)]
pub struct LibraryBridge {
    pub wid: Uuid,
    pub gate: Arc<dyn LibraryGate>,
}
/// Only the verified organizer callback supplies this request's binding.
pub(super) struct BoundInput {
    pub recipient: String,
    pub keys: Vec<String>,
    pub chapter: bool,
}
impl Policy for LibraryBridge {
    fn sensitive_words(&self, text: &str) -> Vec<String> {
        sensitive_words(text)
    }
    fn looks_secret(&self, text: &str) -> bool {
        validate_content("", text).is_err()
    }
    fn permission_memory(&self, text: &str) -> bool {
        permission_memory(text)
    }
}
impl LibraryBridge {
    async fn authorize<M: Send>(&self, tx: &mut PgTx<M>) -> Result<String> {
        let ctx = tx.context();
        if self.wid != ctx.wid() || matches!(ctx.principal(), Principal::ExternalBot(_)) {
            return Err(CoreError::Forbidden);
        }
        let grant = self.gate.verify(ctx)?;
        let principal = ctx.principal().clone();
        let session = ctx.session().map(|s| s.id.clone());
        if grant.finance
            || grant.public_group
            || (if let Some(id) = session.as_deref() {
                tx.is_finance_session(id).await?
            } else {
                false
            })
        {
            return Err(lib::error(403, "此账号没有查看知识库的权限"));
        }
        match &principal {
            Principal::User(user) if user == &grant.owner && session.is_some() => Ok(grant.owner),
            Principal::Job(_) | Principal::Device(_) if grant.owner == "local-owner" => {
                Ok(grant.owner)
            }
            _ => Err(CoreError::Forbidden),
        }
    }
    pub(in crate::domains) async fn load<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        lock: bool,
        headers: bool,
        ids: &[String],
    ) -> Result<LibrarySnapshot> {
        let owner = self.authorize(tx).await?;
        self.load_authorized(tx, owner, lock, headers, ids, None)
            .await
    }

    // Only the ordinary gate above and the task-specific D22 binding
    // (after verifying the exact attempt) may enter the shared projection.
    pub(in crate::domains::memory) async fn load_authorized<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        owner: String,
        lock: bool,
        headers: bool,
        ids: &[String],
        input: Option<&BoundInput>,
    ) -> Result<LibrarySnapshot> {
        if self.wid != tx.context().wid() {
            return Err(CoreError::Forbidden);
        }
        tx.check_owner(&owner)?;
        // A D22 resolver already rechecked the exact task and input keys.
        // Only that scoped path can project a chapter for an external organizer.
        if matches!(tx.context().principal(), Principal::ExternalBot(_)) && input.is_none() {
            return Err(CoreError::Forbidden);
        }
        let device = matches!(tx.context().principal(), Principal::Device(_));
        let enabled = if let Some(enabled) = tx.read_facts.as_ref().and_then(|f| f.memory_enabled) {
            enabled
        } else {
            let enabled: bool = val!(
                tx,
                "SELECT EXISTS(SELECT FROM app.workspace_memory_settings WHERE wid=app.current_wid() AND id=1 AND enabled=1)"
            );
            if let Some(facts) = tx.read_facts.as_mut() {
                facts.memory_enabled = Some(enabled);
            }
            enabled
        };
        let mut result = Snapshot {
            workspace: "personal".into(),
            owner_user_id: owner.clone(),
            enabled,
            ..Default::default()
        };
        let visibility = page_visibility(device);
        if headers && !lock && input.is_none() && ids.is_empty() {
            result.documents = catalog::load(tx, &owner, device, &visibility).await?;
        } else {
            let body = if headers { "''::text" } else { "c.content" };
            let provenance = if headers {
                "jsonb_strip_nulls(jsonb_build_object('origin',d.source_json::jsonb->>'origin','generatedBy',d.source_json::jsonb->>'generatedBy','actor',d.source_json::jsonb->>'actor'))"
            } else {
                "d.source_json::jsonb"
            };
            if lock {
                // A write snapshot locks all visible pages. Acquire its book
                // locks before the first page, including on the D26 edit path.
                exec!(
                    tx,
                    r#"SELECT id FROM app.kb_books WHERE wid=app.current_wid()
                AND owner_user_id=$1 AND workspace_id='personal' AND status='active'
                AND (NOT $2 OR scope='workspace') ORDER BY id COLLATE "C" FOR UPDATE"#,
                    &owner,
                    device
                );
            }
            let locking = if lock { "FOR UPDATE OF d,c" } else { "" };
            let sql=format!("SELECT jsonb_build_object('id',d.id,'title',d.title,'content',{body},'slug',coalesce(d.page_slug,d.id),'summary',d.summary,
       'source',{provenance},'writer',writer.name,'version',d.version,'access_level',d.access_level,'page_order',d.page_order,
       'created_at',d.created_at,'updated_at',d.updated_at,'legacy_seq',d.legacy_seq),d.book_id,d.scope,d.bot_id,b.name
     FROM app.memory_documents d JOIN app.memory_content c ON c.wid=d.wid AND c.document_id=d.id
     LEFT JOIN app.bots b ON b.wid=d.wid AND b.id=d.bot_id AND b.owner_user_id=$1 AND b.status='active'
     LEFT JOIN app.tool_calls tc ON tc.wid=d.wid AND tc.id=d.source_json::jsonb->>'callId'
     LEFT JOIN app.bots writer ON writer.wid=d.wid AND writer.id=tc.bot_id AND writer.owner_user_id=$1 AND writer.status='active'
     WHERE {visibility} AND (cardinality($4::text[])=0 OR d.id=ANY($4))
       AND ($3::bigint IS NULL OR d.legacy_seq>$3)
       AND ($5::text IS NULL OR d.scope='workspace' OR (NOT $8 AND d.bot_id=$5))
       AND (NOT $6 OR (d.book_id IS NULL AND d.source_json::jsonb->>'generatedBy'='nexagent-decisions'
                AND ('document:'||d.id)=ANY($7::text[])))
       ORDER BY d.legacy_seq LIMIT 256 {locking}");
            let mut cursor = None::<i64>;
            loop {
                let rows = sqlx::query_as::<
                    _,
                    (
                        Value,
                        Option<String>,
                        String,
                        Option<String>,
                        Option<String>,
                    ),
                >(&sql)
                .bind(&owner)
                .bind(false)
                .bind(cursor)
                .bind(ids)
                .bind(input.map(|i| i.recipient.as_str()))
                .bind(input.is_some_and(|i| i.chapter))
                .bind(input.map(|i| i.keys.as_slice()))
                .bind(headers)
                .fetch_all(tx.connection())
                .await
                .map_err(db_error)?;
                let done = rows.len() < 256;
                for (page, book_id, scope, bot_id, bot_name) in rows {
                    let page: Page =
                        serde_json::from_value(page).map_err(|_| CoreError::Internal)?;
                    cursor = Some(page.legacy_seq);
                    result.documents.push(Document {
                        book_id,
                        scope,
                        bot_id,
                        bot_name,
                        page,
                    });
                }
                if done {
                    break;
                }
            }
        }
        // A pending title/description match must not expose the book
        // metadata through D26. Keep unrelated pages independently readable.
        let masked: Vec<String> = vals!(
            tx,
            "SELECT id FROM app.memory_blocked WHERE kind='matchedKbBooks'"
        );
        for doc in &mut result.documents {
            if doc.book_id.as_ref().is_some_and(|id| masked.contains(id)) {
                doc.book_id = None;
            }
        }
        result.hidden_books.extend(masked);
        if !ids.is_empty() {
            return Ok(LibrarySnapshot {
                owner_user_id: owner,
                source: result,
            });
        }
        let visible: Vec<_> = result.documents.iter().map(|d| d.page.id.clone()).collect();
        let blocked: Vec<String> = vals!(
            tx,
            "SELECT DISTINCT book_id FROM app.memory_documents WHERE owner_user_id=$1 AND workspace_id='personal' AND status='active' AND book_id IS NOT NULL AND NOT id=ANY($2)",
            &owner,
            visible
        );
        result.hidden_books.extend(blocked);
        if !device {
            if !input.is_some_and(|i| i.chapter) {
                result.notes = self.notes(tx, &owner, headers, input.is_some()).await?;
                result.folder_targets = tx.folder_targets().await?;
                if input.is_none() {
                    result.repositories = tx.recent_memory_projects().await?;
                }
            }
            if result.enabled {
                result.compose_bot=opt!(tx,"SELECT b.id FROM app.bots b
                    WHERE b.wid=app.current_wid() AND b.owner_user_id=$1
                    AND EXISTS(SELECT FROM app.bot_policies p WHERE p.wid=b.wid AND p.bot_id=b.id)
                    AND NOT EXISTS(SELECT FROM app.external_bots e WHERE e.wid=b.wid AND e.bot_id=b.id)
                    AND b.workspace_id='personal' AND b.status='active'
                    AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='bots' AND h.id=b.id)
                    ORDER BY b.created_at,b.id LIMIT 1",&owner);
            }
        }
        if device || headers {
            return Ok(LibrarySnapshot {
                owner_user_id: owner,
                source: result,
            });
        }
        if let Some(input) = input {
            // A chapter gets only its decision documents and verified,
            // non-restricted evidence. Do not fetch profiles, history,
            // private assistant names, unbound note bodies or retired pages.
            result.materials = tx
                .library_visible_materials(&owner, Some(&input.keys))
                .await?
                .1;
            tx.add_quotes(&owner, &mut result.materials).await?;
            return Ok(LibrarySnapshot {
                owner_user_id: owner,
                source: result,
            });
        }
        let retired:Vec<(String,String,String)>=sqlx::query_as("SELECT book_id,coalesce(page_slug,''),title FROM app.memory_documents WHERE status='deleted' AND book_id IS NOT NULL AND owner_user_id=$1 AND workspace_id='personal' AND id NOT IN(SELECT id FROM app.memory_blocked WHERE kind='documents')").bind(&owner).fetch_all(tx.connection()).await.map_err(db_error)?;
        for (book, slug, title) in retired {
            result.retired_pages.insert((book.clone(), slug));
            result.retired_pages.insert((book, title));
        }
        result.bots = vals!(
            tx,
            "SELECT jsonb_build_object('id',id,'name',name) FROM app.bots WHERE owner_user_id=$1 AND workspace_id='personal' AND status='active' ORDER BY created_at,id",
            &owner
        );
        result.legacy_cursor = sqlx::query_as(
            "SELECT covered_until,covered_turn FROM app.cli_memory_state WHERE id=1",
        )
        .fetch_optional(tx.connection())
        .await
        .map_err(db_error)?
        .unwrap_or_default();
        result.merge_history = sqlx::query_as::<_, (String, Value)>(
            "SELECT project_key,history FROM app.memory_project_merges m WHERE NOT EXISTS(
     SELECT FROM app.memory_blocked h WHERE (h.kind='documents' AND m.history->'documents' ? h.id)
     OR (h.kind='workspaceMemories' AND m.history->'notes' ? h.id))",
        )
        .fetch_all(tx.connection())
        .await
        .map_err(db_error)?
        .into_iter()
        .collect();
        result.materials = tx.library_visible_materials(&owner, None).await?.1;
        tx.add_profile_materials(&owner, &mut result.materials)
            .await?;
        tx.add_quotes(&owner, &mut result.materials).await?;
        Ok(LibrarySnapshot {
            owner_user_id: owner,
            source: result,
        })
    }
}
impl LibraryBridge {
    pub async fn owned_snapshot(&self, tx: &mut PgRead) -> Result<LibrarySnapshot> {
        self.load(tx, false, false, &[]).await
    }
    pub async fn locked_snapshot(&self, tx: &mut PgWrite) -> Result<LibrarySnapshot> {
        self.load(tx, true, false, &[]).await
    }
}
impl<M: Send> PgTx<M> {
    async fn add_profile_materials(
        &mut self,
        owner: &str,
        materials: &mut Vec<Value>,
    ) -> Result<()> {
        let rows:Vec<Value>=vals!(self,"SELECT jsonb_build_object('botId',c.bot_id,'name',b.name,'content',c.content::jsonb,'at',c.updated_at,'version',c.version)
      FROM app.assistant_core_memory c LEFT JOIN app.bots b ON b.id=c.bot_id AND b.status='active' AND b.owner_user_id=$1 AND b.workspace_id='personal'
      WHERE (c.scope='workspace' OR b.id IS NOT NULL) AND c.bot_id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='bots') ORDER BY c.bot_id",owner);
        for v in rows {
            let bot = string(&v, "botId");
            let mut add = |id: String, title: &str, body: &str, profile: bool| {
                materials.push(json!({"item":{"id":id,"kind":"core","title":title,"content":body,"updatedAt":v["at"],"origin":"core","scope":if bot.is_empty(){"workspace"}else{"bot"},"assistants":if bot.is_empty(){json!([])}else{json!([v["name"]])},"evidence":[]},"botId":bot,"contributor":v["name"],"profile":profile,"createdAt":0,"version":v["version"],"refs":[],"evidence":[]}));
            };
            let about = lib::wiki::array(&v["content"]["about"])
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            if !about.is_empty() {
                let title = if bot.is_empty() {
                    "关于我".into()
                } else {
                    format!("关于我 · {}", string(&v, "name"))
                };
                add(format!("core:{bot}"), &title, &about, true);
            }
            let mut ordinals = HashMap::new();
            for t in lib::wiki::array(&v["content"]["topics"]) {
                if !string(t, "ref").is_empty() {
                    continue;
                }
                let title = string(t, "title");
                let i = ordinals.entry(title).or_insert(0);
                add(
                    format!("core:{bot}:{}:{i}", &hash(title)[..24]),
                    title,
                    string(t, "line"),
                    false,
                );
                *i += 1;
            }
        }
        Ok(())
    }
    async fn add_quotes(&mut self, owner: &str, materials: &mut [Value]) -> Result<()> {
        // Multiple topics can cite the same fact. Share a lookup only for
        // the exact (bot, message, hash) tuple in this authorized snapshot.
        let mut positions = HashMap::new();
        for (i, root) in materials.iter().enumerate() {
            let facts = lib::wiki::array(&root["evidence"])
                .iter()
                .enumerate()
                .map(|(j, fact)| (Some(j), fact));
            for (j, m) in std::iter::once((None, root)).chain(facts) {
                let [source] = lib::wiki::array(&m["refs"]) else {
                    continue;
                };
                let key = (
                    string(m, "botId").to_owned(),
                    string(source, "id").to_owned(),
                    string(source, "hash").to_owned(),
                );
                positions.entry(key).or_insert_with(Vec::new).push((i, j));
            }
        }
        if positions.is_empty() {
            return Ok(());
        }
        let mut bots = Vec::with_capacity(positions.len());
        let mut ids = Vec::with_capacity(positions.len());
        let mut hashes = Vec::with_capacity(positions.len());
        for (bot, id, hash) in positions.keys() {
            bots.push(bot.as_str());
            ids.push(id.as_str());
            hashes.push(hash.as_str());
        }
        // The digest accelerates validation only. The visible view and both
        // privacy barriers still decide whether we may quote this source.
        let quotes = sqlx::query_as::<_, (String, String, String, String)>(
            "SELECT m.bot_id,m.id,src.content_hash,m.content
             FROM unnest($2::text[],$3::text[],$4::text[]) q(bot,id,digest)
             JOIN app.chat_visible m ON m.id=q.id AND m.bot_id=q.bot
             JOIN app.message src ON src.wid=app.current_wid() AND src.id=m.id
             WHERE m.owner_user_id=$1 AND m.role='user' AND m.kind='message'
               AND src.content_hash=q.digest
               AND length(m.content)<=320 AND m.content<>'[已遗忘]'
               AND NOT EXISTS(SELECT FROM app.memory_pending_targets z
                   WHERE z.wid=src.wid AND z.kind='tasks' AND z.target_id=m.task_id)
               AND m.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='messages')
               AND NOT EXISTS(SELECT FROM app.memory_pending_reviews j
                   WHERE j.wid=src.wid AND j.message_ids::jsonb ? m.id)",
        )
        .bind(owner)
        .bind(bots)
        .bind(ids)
        .bind(hashes)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for (bot, id, hash, text) in quotes {
            if text.trim().is_empty() || restricted(&text) || validate_content("", &text).is_err() {
                continue;
            }
            if let Some(targets) = positions.remove(&(bot, id, hash)) {
                for (i, j) in targets {
                    let m = match j {
                        Some(j) => &mut materials[i]["evidence"][j],
                        None => &mut materials[i],
                    };
                    m["quote"] = json!(text);
                }
            }
        }
        Ok(())
    }
}

impl MemoryWrite<PgWrite> for LibraryBridge {
    fn document_ids_after<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        after: &'a str,
        limit: usize,
    ) -> Reply<'a, Vec<String>> {
        Box::pin(async move { self.source_ids(tx, after, limit, false).await })
    }
    fn note_ids_after<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        after: &'a str,
        limit: usize,
    ) -> Reply<'a, Vec<String>> {
        Box::pin(async move { self.source_ids(tx, after, limit, true).await })
    }
    fn lock_delete_target<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        whole: bool,
    ) -> Reply<'a, Vec<(String, i64)>> {
        Box::pin(async move { LibraryBridge::lock_delete_target(self, tx, id, whole).await })
    }
    fn automatic_body<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        version: i64,
    ) -> Reply<'a, Option<String>> {
        Box::pin(async move {
            let owner = self.authorize(tx).await?;
            tx.check_owner(&owner)?;
            let acl = page_visibility(matches!(
                tx.context().principal(),
                Principal::Device(_) | Principal::ExternalBot(_)
            ));
            let sql=format!("SELECT v.content FROM app.memory_documents d JOIN app.matter_pages p
                ON p.wid=d.wid AND p.document_id=d.id JOIN app.memory_document_versions v ON
                v.wid=d.wid AND v.document_id=d.id AND v.version=p.auto_version
                WHERE {acl} AND {HISTORY_VISIBLE} AND d.id=$3 AND p.auto_version=$4 AND v.version>0 AND d.version>v.version
                AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind IN ('kbBooks','matchedKbBooks') AND h.id=d.book_id)");
            Ok(opt!(tx, &sql, &owner, false, id, version))
        })
    }
    fn delete_book_pages<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        book: &'a str,
        members: &'a [(&'a str, i64)],
        actor: &'a str,
        at: i64,
    ) -> Reply<'a, ()> {
        Box::pin(async move {
            let owner = self.authorize(tx).await?;
            let locked = self.lock_delete_target(tx, book, true).await?;
            if !locked
                .iter()
                .map(|(id, v)| (id.as_str(), *v))
                .eq(members.iter().copied())
            {
                return Err(stale());
            }
            if locked.is_empty() {
                return Ok(());
            }
            let (ids, versions): (Vec<_>, Vec<_>) = locked.into_iter().unzip();
            // Neither a missing body on a caller's header nor its text
            // authorizes deletion. Ownership and versions come from the lock.
            let changed=exec!(tx,"WITH removed AS (
              UPDATE app.memory_documents d SET status='deleted',version=d.version+1,updated_at=$4
              FROM unnest($1::text[],$2::bigint[]) pair(id,version)
              WHERE d.wid=app.current_wid() AND d.id=pair.id AND d.version=pair.version
                AND d.book_id=$3 AND d.owner_user_id=$5 AND d.status='active'
              RETURNING d.wid,d.id,d.version)
              INSERT INTO app.memory_changes SELECT wid,gen_random_uuid(),'kb.page.delete',$6,id,version-1,$4 FROM removed",
              &ids,&versions,book,at,&owner,actor);
            if changed != ids.len() as u64 {
                return Err(stale());
            }
            tx.invalidate_authorized_documents(&owner, &ids, true).await
        })
    }

    fn change<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        change: Change<'a>,
        actor: &'a str,
        at: i64,
    ) -> Reply<'a, ()> {
        Box::pin(async move {
            let owner = self.authorize(tx).await?;
            self.apply_page(tx, owner, change, actor, at).await
        })
    }
    fn write_memory<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        op: &'a str,
        input: &'a Value,
    ) -> Reply<'a, Value> {
        Box::pin(async move {
            let owner = self.authorize(tx).await?;
            let regroup = matches!(tx.context().principal(),Principal::Job(name) if name=="workspace")
                && op == "project-move-notes"
                && input["before"].is_i64()
                && input["notes"].is_array();
            if !regroup && !matches!(tx.context().principal(), Principal::User(_)) {
                return Err(CoreError::Forbidden);
            }
            let key = string(input, "id");
            let reply = match op {
                "project-delete-notes"
                | "project-merge-notes"
                | "project-unmerge-notes"
                | "project-move-notes" => tx.project_notes(&owner, op, input).await?,
                "memory-add" | "memory-fix" | "memory-delete"
                    if op == "memory-add" || key.starts_with("core:") =>
                {
                    let line = if op == "memory-delete" {
                        None
                    } else {
                        Some(lib::matters::checked(&input["text"], self)?)
                    };
                    tx.profile_line(&owner, key, line).await?
                }
                "delete-memory" | "memory-delete" if key.starts_with("memory:") => {
                    let id = key.strip_prefix("memory:").ok_or_else(stale)?;
                    let (version, ..) = tx
                        .library_edit_target(&owner, id, false)
                        .await?
                        .ok_or_else(stale)?;
                    tx.remove_automatic(&owner, key, Some(version), true)
                        .await?;
                    json!({"ok":true})
                }
                "memory-fix" if key.starts_with("memory:") => {
                    let raw = lib::matters::checked(&input["text"], self)?;
                    tx.correct_memory(
                        &owner,
                        key,
                        &raw.split_whitespace().collect::<Vec<_>>().join(" "),
                    )
                    .await?;
                    json!({"ok":true,"id":key})
                }
                "memory-fix" | "memory-delete" | "memory-move" if key.starts_with("note:") => {
                    let id = &key[5..];
                    let row = tx
                        .memory_rows(
                            &Reader::owner(&owner),
                            Pool::Note,
                            &Filter {
                                ids: &[id.to_owned()],
                                all: true,
                                ..Default::default()
                            },
                            1,
                        )
                        .await?
                        .pop()
                        .ok_or_else(stale)?;
                    if op == "memory-move" {
                        let raw = string(input, "project");
                        let name = string(input, "name");
                        let target = if raw.is_empty() {
                            lib::projects::folder_key(name)
                                .ok_or(lib::error(400, "项目标识无效"))?
                        } else if raw == "@me" {
                            "me".into()
                        } else if raw == "me" {
                            return Err(lib::error(400, "不能放进「关于我」"));
                        } else {
                            raw.into()
                        };
                        let project = (target != "日常").then_some(target.as_str());
                        let blocked: bool = val!(
                            tx,
                            "SELECT EXISTS(SELECT FROM app.kb_books WHERE project_key=$1 AND status='deleted')",
                            project
                        );
                        if blocked {
                            return Err(lib::error(404, "项目已删除"));
                        }
                        tx.move_note_ids(&owner, &[id.to_owned()], project).await?;
                        json!({"ok":true,"project":lib::feed::project(&target)})
                    } else {
                        let mut note = json!({"id":id,"expectedVersion":row.version});
                        if op == "memory-fix" {
                            note["content"] = json!(lib::matters::checked(&input["text"], self)?);
                        }
                        tx.memory_note(
                            &owner,
                            if op == "memory-fix" {
                                "update"
                            } else {
                                "delete"
                            },
                            &note,
                            false,
                        )
                        .await?;
                        json!({"ok":true,"id":key})
                    }
                }
                _ => return Err(CoreError::Invalid),
            };
            tx.memory_audit(
                op,
                "owner",
                if key.is_empty() {
                    string(input, "key")
                } else {
                    key
                },
                0,
                now(),
            )
            .await?;
            Ok(reply)
        })
    }
}
impl PgWrite {
    pub(super) async fn memory_audit(
        &mut self,
        op: &str,
        actor: &str,
        key: &str,
        version: i64,
        at: i64,
    ) -> Result<()> {
        exec!(
            self,
            "INSERT INTO app.memory_changes VALUES(app.current_wid(),gen_random_uuid(),$1,$2,$3,$4,$5)",
            op,
            actor,
            key,
            version,
            at
        );
        Ok(())
    }
    async fn move_note_ids(
        &mut self,
        owner: &str,
        ids: &[String],
        target: Option<&str>,
    ) -> Result<()> {
        exec!(self,"UPDATE app.workspace_memories SET project_key=$3,scope=CASE WHEN $3::text IS NULL THEN 'workspace' ELSE 'project' END,version=version+1,updated_at=$4
     WHERE owner_user_id=$1 AND id=ANY($2) AND status='active' AND scope<>'bot' AND id NOT IN(SELECT id FROM app.memory_blocked WHERE kind='workspaceMemories')",owner,ids,target,now());
        exec!(self,"INSERT INTO app.workspace_memory_versions SELECT wid,id,version,title,content,tags_json,content_hash,'owner',updated_at FROM app.workspace_memories
        WHERE owner_user_id=$1 AND id=ANY($2) AND status='active' AND scope<>'bot' AND id NOT IN(SELECT id FROM app.memory_blocked WHERE kind='workspaceMemories') ON CONFLICT DO NOTHING",owner,ids);
        Ok(())
    }
    pub(in crate::domains::memory) async fn project_notes(
        &mut self,
        owner: &str,
        op: &str,
        v: &Value,
    ) -> Result<Value> {
        let key = required(v, "key", 100)?;
        let source = if op == "project-unmerge-notes" {
            required(v, "into", 100)?
        } else {
            key
        };
        let ids:Vec<String>=vals!(self,"SELECT id FROM app.workspace_memories WHERE owner_user_id=$1 AND project_key=$2 AND scope='project' AND status='active'
      AND id NOT IN(SELECT id FROM app.memory_blocked WHERE kind='workspaceMemories')
      AND ($3::jsonb IS NULL OR $3::jsonb ? id) ORDER BY id FOR UPDATE",owner,source,v.get("notes"));
        match op {
            "project-move-notes" => {
                let target = required(v, "into", 100)?;
                let notes = v["notes"].as_array().ok_or(CoreError::Invalid)?;
                if notes.len() != ids.len()
                    || val!(
                        self,
                        "SELECT EXISTS(SELECT FROM app.workspace_memories WHERE id=ANY($1)
                    AND ($2::bigint IS NOT NULL AND created_at>=$2))",
                        &ids,
                        v["before"].as_i64()
                    )
                {
                    return Err(stale());
                }
                self.move_note_ids(owner, &ids, (target != "日常").then_some(target))
                    .await?;
            }
            "project-delete-notes" => self.retract(&ids, false).await?,
            "project-merge-notes" => {
                let target = required(v, "into", 100)?;
                let mut history = v.clone();
                history["notes"] = json!(ids);
                exec!(
                    self,
                    "INSERT INTO app.memory_project_merges VALUES(app.current_wid(),$1,$2,$3,$4) ON CONFLICT(wid,project_key) DO UPDATE SET target=excluded.target,history=excluded.history,created_at=excluded.created_at",
                    key,
                    target,
                    history,
                    now()
                );
                self.move_note_ids(owner, &ids, Some(target)).await?;
            }
            "project-unmerge-notes" => {
                if exec!(
                    self,
                    "DELETE FROM app.memory_project_merges WHERE project_key=$1 AND target=$2",
                    key,
                    source
                ) != 1
                {
                    return Err(stale());
                }
                self.move_note_ids(owner, &ids, Some(key)).await?;
            }
            _ => return Err(CoreError::Invalid),
        }
        Ok(json!({"ok":true}))
    }
    async fn profile_line(&mut self, owner: &str, id: &str, raw: Option<&str>) -> Result<Value> {
        let bot = id
            .strip_prefix("core:")
            .and_then(|x| x.split_once('#'))
            .map(|x| x.0)
            .unwrap_or("");
        if !id.is_empty() && !id.contains('#') {
            return Err(stale());
        }
        if !bot.is_empty() {
            self.memory_bot(owner, bot).await?;
        }
        let scope = if bot.is_empty() { "workspace" } else { "bot" };
        let mut content:Value=opt!(self,"SELECT content::jsonb FROM app.assistant_core_memory WHERE scope=$1 AND bot_id=$2 FOR UPDATE",scope,bot).unwrap_or_else(||json!({"about":[],"topics":[]}));
        let lines = content["about"].as_array_mut().ok_or(CoreError::Invalid)?;
        let key = |s: &str| format!("core:{bot}#{}", &hash(s)[..24]);
        let i = if id.is_empty() {
            lines.len()
        } else {
            let pos = lines
                .iter()
                .position(|s| key(lib::wiki::string(s)) == id)
                .ok_or_else(stale)?;
            lines.remove(pos);
            pos
        };
        let mut result = id.to_owned();
        if let Some(line) = raw {
            let clean = line.split_whitespace().collect::<Vec<_>>().join(" ");
            if clean.encode_utf16().count() > 300 {
                return Err(lib::error(400, "关于用户超过 300 字，请精简"));
            }
            result = key(&clean);
            if !lines.contains(&json!(clean)) {
                lines.insert(i, json!(clean));
            }
        }
        if tokens(&content.to_string()) > 1500 {
            return Err(lib::error(400, "核心记忆超过限制"));
        }
        exec!(
            self,
            "INSERT INTO app.assistant_core_memory VALUES(app.current_wid(),$1,$2,$3,1,$4) ON CONFLICT(wid,scope,bot_id) DO UPDATE SET content=excluded.content,version=assistant_core_memory.version+1,updated_at=excluded.updated_at WHERE assistant_core_memory.content::jsonb<>excluded.content::jsonb",
            scope,
            bot,
            content.to_string(),
            now()
        );
        Ok(json!({"ok":true,"id":result}))
    }
    async fn correct_memory(&mut self, owner: &str, key: &str, text: &str) -> Result<()> {
        let mid = key.strip_prefix("memory:").ok_or_else(stale)?;
        let (version, kind, title, content) = self
            .library_edit_target(owner, mid, true)
            .await?
            .ok_or_else(stale)?;
        if kind == "topic" {
            return Err(lib::error(400, "主题由其中的事实整理而成，不能直接改"));
        }
        let title = title.trim();
        let title = if content.trim().starts_with(title) {
            lib::feed::headline(text)
        } else {
            title.to_owned()
        };
        if exec!(
            self,
            "UPDATE app.assistant_memories SET title=$2,content=$3,asserted_by='user',version=version+1,updated_at=$4,sensitivity=CASE WHEN $5 THEN 'restricted' ELSE sensitivity END WHERE id=$1 AND status='active' AND version=$6",
            mid,
            title,
            text,
            now(),
            restricted(text),
            version
        ) != 1
        {
            return Err(stale());
        }
        exec!(
            self,
            "INSERT INTO app.assistant_memory_versions(wid,id,version,content,refs_json,created_at) SELECT wid,id,version,content,refs_json,updated_at FROM app.assistant_memories WHERE id=$1",
            mid
        );
        let topics: Vec<String> = vals!(
            self,
            "SELECT topic_id FROM app.assistant_topic_evidence WHERE memory_id=$1",
            mid
        );
        self.retire_memories(&topics).await?;
        self.drop_refs(&[mid.to_owned()], &[]).await?;
        self.notify_on_commit("memory.due");
        Ok(())
    }
}

impl LibraryBridge {
    pub(in crate::domains::memory) async fn apply_page(
        &self,
        tx: &mut PgWrite,
        owner: String,
        change: Change<'_>,
        actor: &str,
        at: i64,
    ) -> Result<()> {
        let device = matches!(
            tx.context().principal(),
            Principal::Device(_) | Principal::ExternalBot(_)
        );
        let (page, previous) = match &change {
            Change::Put {
                book,
                page,
                previous,
            } => {
                if book.scope == "bot" {
                    if device {
                        return Err(CoreError::Forbidden);
                    }
                    tx.memory_bot(&owner, book.bot_id.as_deref().ok_or(CoreError::Invalid)?)
                        .await?;
                }
                if previous.map_or(1, |v| v.saturating_add(1)) != page.version {
                    return Err(stale());
                }
                (*page, *previous)
            }
            Change::Share { page, .. }
            | Change::Delete { page, .. }
            | Change::Move { page, .. } => (*page, Some(page.version)),
        };
        let source_book = match &change {
            Change::Delete { source_book, .. } => {
                let locked = self.lock_delete_target(tx, &page.id, false).await?;
                if locked.first().map(|(_, version)| *version) != Some(page.version)
                       || !val!(tx,"SELECT EXISTS(SELECT FROM app.memory_documents
                         WHERE wid=app.current_wid() AND id=$1 AND owner_user_id=$2 AND book_id IS NOT DISTINCT FROM $3)",&page.id,&owner,*source_book) {
                        return Err(stale());
                    }
                *source_book
            }
            Change::Put { book, .. } => {
                let expected = (!book.legacy).then_some(book.id.as_str());
                tx.lock_page_books(&owner, &page.id, expected).await?;
                expected
            }
            Change::Move { source_book, .. } | Change::Share { source_book, .. } => {
                let destination = match &change {
                    Change::Move { book_id, .. } => Some(*book_id),
                    _ => None,
                };
                if tx
                    .lock_page_books(&owner, &page.id, destination)
                    .await?
                    .as_deref()
                    != *source_book
                {
                    return Err(stale());
                }
                *source_book
            }
        };
        if !matches!(change, Change::Delete { .. })
            && let Some(version) = previous
        {
            let live = tx
                .memory_rows(
                    &Reader::owner(&owner),
                    Pool::Document,
                    &Filter {
                        ids: std::slice::from_ref(&page.id),
                        ..Default::default()
                    },
                    1,
                )
                .await?
                .pop()
                .ok_or_else(stale)?;
            if live.version != version {
                return Err(stale());
            }
            if device && live.extra["scope"] != "workspace" {
                return Err(CoreError::Forbidden);
            }
        }
        let key = &page.id;
        let action = match change {
            Change::Put { book, .. } => {
                validate_content(&page.title, &page.content)?;
                let digest = hash(&page.content);
                let book_id = (!book.legacy).then_some(book.id.as_str());
                let slug = book_id.map(|_| page.slug.as_str());
                let changed = if let Some(old) = previous {
                    exec!(tx,"UPDATE app.memory_documents SET title=$2,content_hash=$3,source_json=$4,updated_at=$5,version=version+1,page_slug=$6,page_order=$7,summary=$8,access_level=$9
            WHERE id=$1 AND status='active' AND version=$10 AND owner_user_id=$11 AND book_id IS NOT DISTINCT FROM $12",
            key,&page.title,&digest,page.source.to_string(),at,slug,page.page_order,&page.summary,&page.access_level,old,&owner,book_id)
                } else {
                    exec!(tx,"INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,bot_id,title,storage_key,content_hash,source_json,status,created_at,updated_at,book_id,page_slug,page_order,summary,access_level)
            VALUES(app.current_wid(),$1,'personal',$2,$3,$4,$5,$6,$7,$8,'active',$9,$9,$10,$11,$12,$13,$14) ON CONFLICT DO NOTHING",
            key,&owner,&book.scope,&book.bot_id,&page.title,format!("memory/{key}"),&digest,page.source.to_string(),at,book_id,slug,page.page_order,&page.summary,&page.access_level)
                };
                if changed != 1 {
                    return Err(stale());
                }
                exec!(
                    tx,
                    "INSERT INTO app.memory_content VALUES(app.current_wid(),$1,$2) ON CONFLICT(wid,document_id) DO UPDATE SET content=excluded.content",
                    key,
                    &page.content
                );
                exec!(
                    tx,
                    "INSERT INTO app.memory_document_versions VALUES(app.current_wid(),$1,$2,$3,$4,$5)",
                    key,
                    page.version,
                    &page.content,
                    &page.title,
                    digest
                );
                if previous.is_some() {
                    "kb.page.update"
                } else {
                    "kb.page.create"
                }
            }
            Change::Delete { .. } => {
                tx.delete_authorized_document(&owner, key, page.version)
                    .await?;
                "kb.page.delete"
            }
            Change::Share { level, .. } => {
                if device || !matches!(level, "L1" | "L2" | "L3") {
                    return Err(CoreError::Forbidden);
                }
                if exec!(
                    tx,
                    "UPDATE app.memory_documents SET access_level=$2 WHERE id=$1 AND version=$3 AND status='active' AND access_level=$4 AND book_id IS NOT DISTINCT FROM $5",
                    key,
                    level,
                    page.version,
                    &page.access_level,
                    &source_book
                ) != 1
                {
                    return Err(stale());
                }
                "kb.page.share"
            }
            Change::Move {
                book_id,
                slug,
                order,
                ..
            } => {
                if exec!(tx,"UPDATE app.memory_documents d SET book_id=$2,page_slug=$3,page_order=$4,updated_at=$5,version=d.version+1
           WHERE d.wid=app.current_wid() AND d.id=$1 AND version=$6 AND status='active' AND d.book_id IS NOT DISTINCT FROM $7
           AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind IN ('kbBooks','matchedKbBooks') AND h.id IN ($2,d.book_id))
           AND EXISTS(SELECT FROM app.kb_books k WHERE k.id=$2 AND k.status='active' AND k.scope=d.scope AND k.bot_id IS NOT DISTINCT FROM d.bot_id AND k.owner_user_id=d.owner_user_id)",
           key,book_id,slug,order,at,page.version,&source_book)!=1{return Err(stale());}
                if exec!(tx,"INSERT INTO app.memory_document_versions(wid,document_id,version,content,title,content_hash)
                      SELECT d.wid,d.id,d.version,c.content,d.title,d.content_hash FROM app.memory_documents d
                      JOIN app.memory_content c ON c.wid=d.wid AND c.document_id=d.id WHERE d.wid=app.current_wid() AND d.id=$1",key)!=1 {
                        return Err(stale());
                    }
                // Only this metadata-only transition carries forward a keep.
                // Neither Put nor a changed call / body inherits the decision.
                exec!(tx,"UPDATE app.memory_document_reviews a SET version=d.version
                    FROM app.memory_documents d
                    JOIN app.tool_calls t ON t.wid=d.wid AND t.id=d.source_json::jsonb->>'callId'
                    JOIN app.memory_forgotten_tasks f ON f.wid=t.wid AND f.task_id=t.task_id AND f.ordinary_deletion
                    WHERE d.wid=app.current_wid() AND d.id=$1 AND d.version=$2::bigint+1
                      AND a.wid=d.wid AND a.document_id=d.id AND a.kept AND a.version=$2
                      AND a.content_hash=d.content_hash AND a.call_id=t.id AND a.task_id=t.task_id",
                    key,page.version);
                "kb.page.move"
            }
        };
        if action != "kb.page.delete" {
            tx.invalidate_authorized_document(&owner, key, false)
                .await?;
        }
        let version = page
            .version
            .checked_add(i64::from(action == "kb.page.move"))
            .ok_or_else(stale)?;
        tx.memory_audit(action, actor, key, version, at).await
    }
}
