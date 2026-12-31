//! D26 reads are intersected with the live D27 snapshot, never with old indexes.
use crate::{
    ReadTx,
    postgres::{PgTx, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result,
    domains::library::{
        content::*,
        edit::*,
        shelf::{Inventory, Shelf},
        wiki::*,
        *,
    },
    legacy_crypto::WorkspaceCipher,
};
use serde_json::{Value, json};
use std::collections::HashMap;
mod catalog;
mod checks;
pub use checks::dependency_stamp;
mod commands;
mod embedding;
mod index;
mod jobs;
mod lifecycle;
pub use lifecycle::LibraryCleanup;
mod mutations;
mod organizer;
pub use organizer::LibraryAttempt;
mod projects;
mod reconciliation;
mod scan;
#[cfg(all(test, feature = "test-support"))]
mod tests;

fn parse(raw: &str) -> Result<Value> {
    serde_json::from_str(raw).map_err(|_| CoreError::Internal)
}
pub(super) fn draft_guard_error(err: sqlx::Error) -> CoreError {
    if matches!(
        err.as_database_error().and_then(|db| db.constraint()),
        Some("library_draft_settings" | "library_draft_privacy")
    ) {
        CoreError::Conflict
    } else {
        db_error(err)
    }
}
impl<M: Send> PgTx<M> {
    /// A successful runtime read already checked this boot's active lease.
    /// A shadow reader must never try to activate a writer.
    pub async fn library_writer_active(&mut self) -> Result<bool> {
        sqlx::query_scalar("SELECT control.allowed(app.current_wid(), ARRAY['runtime'])")
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
    pub async fn library_inventory(
        &mut self,
        input: Snapshot,
        cipher: &WorkspaceCipher,
    ) -> Result<Inventory> {
        self.load_inventory(input, Some(cipher)).await
    }
    /// Never infer note input from a header. Reapply the same typed lookup
    /// before dispatch and when validating the returned embedding.
    pub async fn library_index_view(
        &mut self,
        reader: &dyn Sources<Self>,
        ticket: &Ticket,
    ) -> Result<Option<IndexView>> {
        if ticket.kind == "note" {
            return self.library_note_view(reader, &ticket.id).await;
        }
        let mut source = reader.catalog(self).await?;
        source.documents.retain(|d| d.page.id == ticket.id);
        let mut inv = self.load_inventory(source, None).await?;
        let Some(mut book) = inv.books.pop() else {
            return Ok(None);
        };
        if !inv.books.is_empty() || book.pages.len() != 1 {
            return Err(CoreError::Invalid);
        }
        self.library_load_pages(reader, &mut book, 0..1).await?;
        let page = book.pages.pop().ok_or(CoreError::Invalid)?;
        Ok(Some(IndexView::document(book, page, reader)))
    }
    pub async fn library_compose_current(&mut self, version: i64) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.library_settings WHERE wid=$1 AND id=1 AND compose_enabled AND version=$2)")
            .bind(self.context().wid()).bind(version).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn library_compose_enabled(&mut self) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.library_settings WHERE wid=$1 AND id=1 AND compose_enabled)")
            .bind(self.context().wid()).fetch_one(self.connection()).await.map_err(db_error)
    }
    /// Bind the repeatable-read plan to the same workspace and privacy
    /// revision. Recheck in the write transaction before any use of it.
    pub async fn library_job_revision(&mut self) -> Result<(uuid::Uuid, i64)> {
        sqlx::query_as("SELECT boot_id,privacy_epoch FROM app.sync_head WHERE wid=$1")
            .bind(self.context().wid())
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
    pub async fn library_projects(&mut self, reader: &dyn Sources<Self>) -> Result<Inventory> {
        let input = reader.catalog(self).await?;
        if input.documents.iter().any(|d| !d.page.content.is_empty()) {
            return Err(CoreError::Invalid);
        }
        let mut inv = self.load_inventory(input, None).await?;
        self.library_retired_names(&mut inv).await?;
        inv.unloaded_projects = inv
            .books
            .iter()
            .filter(|b| core_domain::domains::library::projects::visible(&inv, b))
            .filter_map(|b| b.project_key.clone())
            .collect();
        Ok(inv)
    }
    pub async fn library_retired_names(&mut self, inv: &mut Inventory) -> Result<()> {
        if sqlx::query_scalar::<_, bool>("SELECT to_regclass('app.memory_documents') IS NOT NULL")
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?
        {
            // D27's header-only catalog omits retired_pages. Only the
            // surviving D26 marker authorizes a name reservation.
            let retired: Vec<(String,Option<String>,String,Option<String>)> = sqlx::query_as(
                "SELECT m.project_key,to_jsonb(d)->>'book_id',d.title,to_jsonb(d)->>'page_slug'
                 FROM app.matter_pages m JOIN app.memory_documents d ON (m.wid,m.document_id)=(d.wid,d.id)
                 WHERE m.wid=$1 AND d.status='deleted'",
            )
            .bind(self.context().wid())
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            for (project, book, title, slug) in retired {
                for value in std::iter::once(title).chain(slug).filter(|s| !s.is_empty()) {
                    if project.is_empty() {
                        inv.retired_loose.insert(value);
                    } else if let Some(book) = &book {
                        inv.source.retired_pages.insert((book.clone(), value));
                    }
                }
            }
        }
        Ok(())
    }
    pub async fn library_load_project(
        &mut self,
        reader: &dyn Sources<Self>,
        inv: &mut Inventory,
        key: &str,
    ) -> Result<()> {
        if !inv.unloaded_projects.contains(key) {
            return Ok(());
        }
        let book = inv
            .books
            .iter_mut()
            .find(|b| b.scope == "workspace" && b.project_key.as_deref() == Some(key))
            .ok_or_else(stale)?;
        let n = book.pages.len();
        self.library_load_pages(reader, book, 0..n).await?;
        inv.unloaded_projects.remove(key);
        Ok(())
    }
    /// Intersect all D26 views with the current body lifetime even if a
    /// source adapter supplied cached headers. This may only narrow the
    /// owner's authorized set. D26 can also be installed without D27.
    async fn live_documents(
        &mut self,
        ids: &[String],
    ) -> Result<std::collections::HashSet<String>> {
        if ids.is_empty() {
            return Ok(Default::default());
        }
        let installed:(bool,bool)=sqlx::query_as("SELECT to_regclass('app.memory_documents') IS NOT NULL,to_regclass('app.memory_content') IS NOT NULL")
            .fetch_one(self.connection()).await.map_err(db_error)?;
        match installed {
            (false, false) => return Ok(ids.iter().cloned().collect()),
            (true, true) => {}
            _ => return Ok(Default::default()),
        }
        let live: Vec<String> = sqlx::query_scalar(
            "SELECT d.id FROM app.memory_documents d
            JOIN app.memory_content c ON (c.wid,c.document_id)=(d.wid,d.id)
            WHERE d.wid=$1 AND d.id=ANY($2) AND d.status='active' AND octet_length(c.content)>0",
        )
        .bind(self.context().wid())
        .bind(ids)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        Ok(live.into_iter().collect())
    }
    async fn load_inventory(
        &mut self,
        mut input: Snapshot,
        cipher: Option<&WorkspaceCipher>,
    ) -> Result<Inventory> {
        let wid = self.context().wid();
        if matches!(
            self.context().principal(),
            core_domain::access::Principal::User(_)
        ) {
            owner(self.context(), &input)?;
        }
        if input.finance_session || input.owner_user_id.is_empty() {
            return Err(error(403, "此账号没有查看知识库的权限"));
        }
        let mut inv = Inventory::default();
        if let Some((init,compose,version))=sqlx::query_as::<_,(bool,bool,i64)>("SELECT initialized,compose_enabled,version FROM app.library_settings WHERE wid=$1 AND id=1").bind(wid).fetch_optional(self.connection()).await.map_err(db_error)?{
            inv.initialized=init;inv.compose=compose;inv.settings_version=version;
        }
        let mut by_book = HashMap::<String, Vec<Document>>::new();
        let ids = input
            .documents
            .iter()
            .map(|d| d.page.id.clone())
            .collect::<Vec<_>>();
        let visible = self.live_documents(&ids).await?;
        input.documents.retain(|d| visible.contains(&d.page.id));
        let mut matters = HashMap::new();
        let ids = visible.into_iter().collect::<Vec<_>>();
        for batch in ids.chunks(256) {
            for (id,data,version) in sqlx::query_as::<_,(String,String,String)>("SELECT document_id,(to_jsonb(m)-'wid')::text,xmin::text FROM app.matter_pages m WHERE wid=$1 AND document_id=ANY($2) LIMIT 256").bind(wid).bind(batch).fetch_all(self.connection()).await.map_err(db_error)?{
                let mut data=parse(&data)?;
                for k in ["aliases","turns","absorbed","edits"]{data[k]=parse(string(&data[format!("{k}_json")]))?}
                inv.matter_versions.insert(id.clone(),version);
                matters.insert(id,data);
            }
        }
        for mut d in input.documents.drain(..) {
            d.page.matter = matters.remove(&d.page.id);
            if let Some(id) = d.book_id.take() {
                by_book.entry(id).or_default().push(d)
            } else {
                let p = &mut d.page;
                p.slug = slug(&p.title, "doc");
                p.page_order = 0;
                inv.books.push(Book {
                    id: p.id.clone(),
                    title: p.title.clone(),
                    slug: p.slug.clone(),
                    scope: d.scope,
                    bot_id: d.bot_id,
                    bot_name: d.bot_name,
                    version: p.version,
                    legacy: true,
                    pages: vec![d.page],
                    ..Default::default()
                });
            }
        }
        let keys = by_book.keys().cloned().collect::<Vec<_>>();
        for batch in keys.chunks(256) {
            let rows:Vec<String>=sqlx::query_scalar("SELECT (to_jsonb(b)-'wid')::text FROM app.kb_books b WHERE wid=$1 AND workspace_id=$2 AND owner_user_id=$4 AND id=ANY($3) AND status='active' LIMIT 256")
                .bind(wid).bind(&input.workspace).bind(batch).bind(&input.owner_user_id).fetch_all(self.connection()).await.map_err(db_error)?;
            for raw in rows {
                let mut b: Book = serde_json::from_str(&raw).map_err(|_| CoreError::Internal)?;
                for d in by_book.remove(&b.id).unwrap_or_default() {
                    if d.scope != b.scope || d.bot_id != b.bot_id {
                        input.hidden_books.insert(b.id.clone());
                        continue;
                    }
                    b.bot_name = d.bot_name;
                    b.pages.push(d.page);
                }
                b.pages
                    .sort_by_key(|p| (p.page_order, p.created_at, p.legacy_seq));
                if !b.pages.is_empty() {
                    inv.books.push(b)
                }
            }
        }
        inv.books.sort_by(|a, b| {
            let last = |b: &Book| b.pages.iter().map(|p| p.updated_at).max();
            a.legacy
                .cmp(&b.legacy)
                .then_with(|| last(b).cmp(&last(a)))
                .then_with(|| a.title.cmp(&b.title))
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut cursor = None::<String>;
        loop {
            let rows=sqlx::query_as::<_,(String,String)>("SELECT chapter_id,(to_jsonb(r)-'wid'-'source_ref')::text FROM app.library_reading r WHERE wid=$1 AND ($2::text IS NULL OR chapter_id>$2) ORDER BY chapter_id LIMIT 512").bind(wid).bind(&cursor).fetch_all(self.connection()).await.map_err(db_error)?;
            let done = rows.len() < 512;
            for (id, row) in rows {
                cursor = Some(id.clone());
                let mut value = parse(&row)?;
                if let Some(blocks) = value["seen_blocks"].as_str() {
                    value["seen_blocks"] = parse(blocks)?
                }
                inv.readings.insert(id, value);
            }
            if done {
                break;
            }
        }
        if inv.compose
            && let Some(cipher) = cipher
        {
            let mut cursor = None::<String>;
            loop {
                let rows=sqlx::query_as::<_,(String,String,String)>("SELECT chapter_id,fingerprint,ciphertext FROM app.library_drafts WHERE wid=$1 AND ciphertext IS NOT NULL AND ($2::text IS NULL OR chapter_id>$2) ORDER BY chapter_id LIMIT 128").bind(wid).bind(&cursor).fetch_all(self.connection()).await.map_err(db_error)?;
                let done = rows.len() < 128;
                for (id, f, c) in rows {
                    cursor = Some(id.clone());
                    if let Ok(raw) = cipher.decrypt_json(&c) {
                        inv.drafts.insert(id, (f, raw));
                    }
                }
                if done {
                    break;
                }
            }
        }
        let mut cursor = None::<String>;
        loop {
            let rows=sqlx::query_as::<_,(String,String)>("SELECT project_key,target FROM app.matter_aliases WHERE wid=$1 AND ($2::text IS NULL OR project_key>$2) ORDER BY project_key LIMIT 256").bind(wid).bind(&cursor).fetch_all(self.connection()).await.map_err(db_error)?;
            let done = rows.len() < 256;
            for (key, target) in rows {
                cursor = Some(key.clone());
                inv.merged
                    .entry(target)
                    .or_default()
                    .push(json!({"key":feed::project(&key),"name":key}))
            }
            if done {
                break;
            }
        }
        inv.source = input;
        Ok(inv)
    }
}
impl PgWrite {
    pub async fn ensure_library_settings(&mut self) -> Result<()> {
        let wid = self.context().wid();
        sqlx::query("INSERT INTO app.library_settings(wid,id,initialized,compose_enabled,version)
                    SELECT $1,1,false,false,0 WHERE NOT EXISTS(SELECT FROM app.library_settings WHERE wid=$1 AND id=1)
                    ON CONFLICT DO NOTHING").bind(wid).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn library_options(&mut self, body: &Value) -> Result<Value> {
        let enabled = body["composeEnabled"]
            .as_bool()
            .ok_or_else(|| error(400, "整理选项无效"))?;
        let wid = self.context().wid();
        let mut had_external = false;
        if !enabled {
            // Delete existing drafts BEFORE updating library_settings so our
            // lock order matches composers (library_drafts -> library_settings).
            let removed: Vec<Value> = sqlx::query_scalar(
                "DELETE FROM app.library_drafts
                 WHERE wid=$1
                   AND EXISTS(SELECT FROM app.library_settings WHERE wid=$1 AND id=1 AND compose_enabled)
                 RETURNING inflight",
            )
            .bind(wid)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            had_external |= removed
                .iter()
                .any(|raw| raw.get("external").and_then(Value::as_bool) == Some(true));
        }
        let changed = sqlx::query(
            "UPDATE app.library_settings SET compose_enabled=$2,version=version+1
             WHERE wid=$1 AND id=1 AND compose_enabled<>$2",
        )
        .bind(wid)
        .bind(enabled)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if changed > 0 {
            self.notify_on_commit("library.drafts");
        }
        if !enabled && changed > 0 {
            // Catch any draft committed between the first DELETE and the
            // settings version bump; still-uncommitted drafts fail the
            // deferred library_draft_settings FK at commit.
            let stragglers: Vec<Value> = sqlx::query_scalar(
                "DELETE FROM app.library_drafts WHERE wid=$1 RETURNING inflight",
            )
            .bind(wid)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            had_external |= stragglers
                .iter()
                .any(|raw| raw.get("external").and_then(Value::as_bool) == Some(true));
        }
        if had_external {
            self.notify_on_commit(core_domain::domains::external_bots::organizer::JOB);
        }
        Ok(json!({"ok":true}))
    }
    /// Force the deferred `library_draft_settings` FK check now inside a
    /// savepoint so a concurrent settings change is detected cleanly as
    /// `Ok(false)` rather than surfacing as a commit-time internal error.
    pub async fn library_check_draft_settings(&mut self) -> Result<bool> {
        self.begin_item().await?;
        let check: Result<()> = async {
            sqlx::query("SET CONSTRAINTS app.library_draft_settings IMMEDIATE")
                .execute(self.connection())
                .await
                .map_err(draft_guard_error)?;
            sqlx::query("SET CONSTRAINTS app.library_draft_settings DEFERRED")
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            Ok(())
        }
        .await;
        match self.end_item(check).await? {
            Ok(()) => Ok(true),
            Err(CoreError::Conflict) => Ok(false),
            Err(err) => Err(err),
        }
    }
    /// Commit-time recheck for background chapter composition: confirms the
    /// deferred settings FK, privacy revision, settings version, and that all
    /// consumed source documents/memories remain live and unforgotten.
    pub async fn library_verify_compose(
        &mut self,
        settings_version: i64,
        revision: (uuid::Uuid, i64),
        keys: &[String],
        prior: &std::collections::BTreeMap<String, String>,
    ) -> Result<bool> {
        if !self.library_check_draft_settings().await?
            || self.library_job_revision().await? != revision
            || !self.library_compose_current(settings_version).await?
        {
            return Ok(false);
        }
        if keys.is_empty() {
            return Ok(true);
        }
        self.library_compose_sources_live(keys, prior).await
    }
    pub async fn library_reading(&mut self, s: &Shelf, body: &Value, now: i64) -> Result<Value> {
        let wid = self.context().wid();
        let sources = s
            .chapters
            .iter()
            .map(|chapter| (chapter.id.as_str(), &chapter.material["item"]["id"]))
            .collect::<HashMap<_, _>>();
        let source = |chapter: &Value| {
            chapter["readingSource"]
                .as_str()
                .or_else(|| sources.get(string(&chapter["id"])).and_then(|v| v.as_str()))
                .filter(|v| {
                    v.starts_with("document:") || v.starts_with("note:") || v.starts_with("memory:")
                })
                .map(str::to_owned)
        };
        if let Some(rev) = body.get("initialize") {
            if s.shelf["needsBaseline"] != true {
                return Ok(json!({"ok":true}));
            }
            if rev != &s.shelf["revision"] {
                return Err(stale());
            }
            let mut rows = vec![];
            for v in &s.views {
                for c in array(&v["book"]["chapters"]) {
                    rows.push(json!({"chapter":c["id"],"book":v["book"]["id"],"revision":c["revision"],"blocks":block_ids(c),"source":source(c)}))
                }
            }
            if sqlx::query("UPDATE app.library_settings SET initialized=true WHERE wid=$1 AND id=1 AND NOT initialized")
                .bind(wid).execute(self.connection()).await.map_err(db_error)?.rows_affected()==0 { return Ok(json!({"ok":true})); }
            for batch in rows.chunks(256) {
                sqlx::query("INSERT INTO app.library_reading(wid,chapter_id,book_id,saved,seen_revision,seen_blocks,source_ref)
                 SELECT $1,chapter,book,false,revision,blocks,source FROM jsonb_to_recordset($2::jsonb) AS r(chapter text,book text,revision text,blocks text,source text)
                 ON CONFLICT(wid,chapter_id) DO UPDATE SET seen_revision=excluded.seen_revision,seen_blocks=excluded.seen_blocks,source_ref=coalesce(excluded.source_ref,library_reading.source_ref)")
                 .bind(wid).bind(json!(batch)).execute(self.connection()).await.map_err(db_error)?;
            }
        } else {
            let c = s.reading(body)?;
            let position = &body["position"];
            sqlx::query("INSERT INTO app.library_reading(wid,chapter_id,book_id,saved,seen_revision,seen_blocks,position_block,position_offset,opened_at,source_ref)
             VALUES($1,$2,$3,coalesce($4,false),$5,$6,$7,$8,$9,$10)
             ON CONFLICT(wid,chapter_id) DO UPDATE SET source_ref=coalesce($10,library_reading.source_ref),book_id=$3,saved=coalesce($4,library_reading.saved),seen_revision=coalesce($5,library_reading.seen_revision),seen_blocks=coalesce($6,library_reading.seen_blocks),position_block=coalesce($7,library_reading.position_block),position_offset=coalesce($8,library_reading.position_offset),opened_at=coalesce($9,library_reading.opened_at)")
                .bind(wid).bind(string(&c["id"])).bind(string(&body["bookId"])).bind(body["saved"].as_bool()).bind((body["seen"]==true).then(||string(&c["revision"]))).bind((body["seen"]==true).then(||block_ids(c))).bind(position["blockId"].as_str()).bind(position["offset"].as_f64()).bind(position.is_object().then_some(now)).bind(source(c)).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(json!({"ok":true}))
    }
    pub async fn library_ack_matter(
        &mut self,
        chapter: &Value,
        previous: Option<&str>,
    ) -> Result<()> {
        sqlx::query("UPDATE app.library_reading SET seen_revision=$3, seen_blocks=$4
            WHERE wid=$1 AND chapter_id=$2 AND saved AND seen_revision IS NOT DISTINCT FROM $5 AND seen_revision IS DISTINCT FROM $3")
            .bind(self.context().wid()).bind(string(&chapter["id"])).bind(string(&chapter["revision"]))
            .bind(block_ids(chapter)).bind(previous).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn library_mark_seen(
        &mut self,
        s: &Shelf,
        id: &Value,
        save: Option<bool>,
    ) -> Result<()> {
        let e = s.entry(id)?;
        let page = s.views.iter().find_map(|v| {
            array(&v["book"]["chapters"])
                .iter()
                .find(|c| c["id"] == e["chapter"] && e["matter"] == true)
                .map(|c| (&v["book"]["id"], c))
        });
        if save.is_none() && page.is_none() {
            return Ok(());
        }
        let wid = self.context().wid();
        let chapter = string(&e["chapter"]);
        let revision = page.map(|(_, c)| string(&c["revision"]));
        let blocks = page.map(|(_, c)| block_ids(c));
        if let Some(saved) = save {
            sqlx::query("INSERT INTO app.library_reading(wid,chapter_id,book_id,saved,seen_revision,seen_blocks,source_ref) VALUES($1,$2,$3,$4,$5,$6,$7)
             ON CONFLICT(wid,chapter_id) DO UPDATE SET source_ref=coalesce($7,library_reading.source_ref),saved=$4,seen_revision=coalesce($5,library_reading.seen_revision),seen_blocks=coalesce($6,library_reading.seen_blocks)")
                .bind(wid).bind(chapter).bind(page.map_or("memory",|(b,_)|string(b))).bind(saved).bind(revision).bind(blocks).bind(id.as_str().filter(|s|s.starts_with("note:")||s.starts_with("document:")||s.starts_with("memory:"))).execute(self.connection()).await.map_err(db_error)?;
        } else {
            sqlx::query("UPDATE app.library_reading SET seen_revision=$3,seen_blocks=$4 WHERE wid=$1 AND chapter_id=$2 AND seen_revision IS DISTINCT FROM $3").bind(wid).bind(chapter).bind(revision).bind(blocks).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }
}
fn block_ids(c: &Value) -> String {
    json!(
        array(&c["blocks"])
            .iter()
            .map(|b| &b["id"])
            .collect::<Vec<_>>()
    )
    .to_string()
}
pub use embedding::EmbeddingResult;
pub use index::{IndexView, StoredVector, Ticket};
pub use jobs::{MatterEdit, PageOutcome, replace_book};
pub use mutations::{Edit, Mutation};
