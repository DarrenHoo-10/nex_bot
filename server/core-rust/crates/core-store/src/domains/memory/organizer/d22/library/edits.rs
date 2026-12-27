//! The D26 validator is the only caller during apply. Its task cannot grant
//! another transaction or another D22 callback permission to edit memory.
use super::*;
use std::collections::HashSet;

pub(super) struct EditScope {
    request: Source,
    task: String,
    digest: String,
    group: bool,
    projects: HashMap<String, String>,
    original: HashMap<String, (String, i64)>,
    merge: HashSet<String>,
    named: HashSet<String>,
    project: Option<String>,
}

impl Grant {
    pub(super) async fn enable_writes(
        &mut self,
        tx: &mut PgWrite,
        s: &Source,
        b: &Binding,
    ) -> Result<bool> {
        if !matches!(tx.context().principal(),Principal::ExternalBot(bot) if bot==&self.bot) {
            return Err(CoreError::Forbidden);
        }
        if !open(tx, &self.bot, s, &b.task, &b.digest).await? {
            return Ok(false);
        }
        let Some((kind, f)) = tx
            .library_attempt(&self.bot, &s.id, s.version, Some(&b.digest))
            .await?
        else {
            return Ok(false);
        };
        let project = match kind {
            LibraryAttempt::Chapter { .. } => return Ok(true), // D26 owns the draft, no D27 writes.
            LibraryAttempt::Group => None,
            LibraryAttempt::Matters(c) => Some(if c.key.is_empty() {
                "日常".into()
            } else {
                c.key.clone()
            }),
        };
        let named = self.pages.keys().cloned().collect::<HashSet<_>>();
        let mut books = f.merge_books.keys().cloned().collect::<Vec<_>>();
        books.extend(
            f.binding
                .iter()
                .flat_map(|v| v.keys.iter())
                .filter_map(|k| k.strip_prefix("book:").map(str::to_owned)),
        );
        let merge = books.iter().cloned().collect();
        let ids = named.iter().collect::<Vec<_>>();
        let rows:Vec<(String,String,Option<String>,Option<i64>)>=sqlx::query_as(
           "SELECT b.id,b.project_key,d.id,d.version FROM app.kb_books b
            LEFT JOIN app.memory_documents d ON d.wid=b.wid AND d.book_id=b.id AND d.status='active'
              AND d.scope=b.scope AND d.workspace_id=b.workspace_id AND d.owner_user_id=b.owner_user_id
            WHERE b.wid=app.current_wid() AND b.status='active' AND b.workspace_id='personal'
              AND b.owner_user_id='local-owner' AND b.scope='workspace' AND b.project_key IS NOT NULL
              AND (b.id=ANY($1) OR b.project_key=$2 OR b.id IN
                   (SELECT book_id FROM app.memory_documents WHERE wid=b.wid AND status='active' AND id=ANY($3)))
              AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind IN ('kbBooks','matchedKbBooks') AND h.id=b.id)")
            .bind(books).bind(&project).bind(ids).fetch_all(tx.connection()).await.map_err(db_error)?;
        let mut projects = HashMap::new();
        let mut original = HashMap::new();
        for (book, key, id, version) in rows {
            projects.insert(book.clone(), key);
            if let (Some(id), Some(version)) = (id, version) {
                if self.pages.get(&id).is_some_and(|v| *v != version) {
                    return Ok(false);
                }
                // D26 may hydrate an entire bound project to check its index.
                // Only named pages or members of a bound merge may move.
                self.pages.insert(id.clone(), version);
                original.insert(id, (book, version));
            }
        }
        if !named.iter().all(|id| original.contains_key(id)) {
            return Ok(false);
        }
        self.edit = Some(Arc::new(EditScope {
            request: s.clone(),
            task: b.task.clone(),
            digest: b.digest.clone(),
            group: project.is_none(),
            projects,
            original,
            named,
            merge,
            project,
        }));
        Ok(true)
    }
}

async fn open(tx: &mut PgWrite, bot: &str, s: &Source, task: &str, digest: &str) -> Result<bool> {
    let locked:Option<i64>=opt!(tx,"SELECT r.version FROM app.organizer_requests r
        JOIN app.organizer_tasks t ON (t.wid,t.id,t.bot_id)=(r.wid,r.task_id,r.bot_id)
        WHERE r.wid=app.current_wid() AND r.domain='library' AND r.bot_id=$1 AND r.source_id=$2
          AND r.version=$3 AND r.status='open' AND r.task_id=$4 AND r.material_hash=$5 AND t.outcome IS NULL
          FOR UPDATE OF t,r",bot,&s.id,s.version,task,digest);
    Ok(locked.is_some())
}

impl Reader {
    async fn edit_scope(&self, tx: &mut PgWrite) -> Result<Arc<EditScope>> {
        let (bot, scope) = self.permit(tx, |g| {
            if !matches!(tx.context().principal(),Principal::ExternalBot(id) if id==&g.bot) {
                return Err(CoreError::Forbidden);
            }
            Ok((g.bot.clone(), g.edit.clone().ok_or(CoreError::Forbidden)?))
        })?;
        if !open(tx, &bot, &scope.request, &scope.task, &scope.digest).await? {
            return Err(CoreError::Forbidden);
        }
        Ok(scope)
    }
    pub(super) async fn apply_change(
        &self,
        tx: &mut PgWrite,
        change: lib::Change<'_>,
        actor: &str,
        at: i64,
    ) -> Result<()> {
        let scope = self.edit_scope(tx).await?;
        match &change {
            lib::Change::Put {
                book,
                page,
                previous,
            } => {
                let key = book.project_key.as_ref().ok_or(CoreError::Forbidden)?;
                let index = book.is_index(page)
                    && page.slug == "index"
                    && actor == "owner"
                    && page.content == format!("# {}", book.title)
                    && (previous.is_none() || scope.group);
                let matter = !scope.group
                    && actor == "nexagent-matters"
                    && !book.is_index(page)
                    && page.source["actor"] == actor
                    && page.source["kind"] == "wiki";
                if book.legacy
                    || book.scope != "workspace"
                    || !(matter || index)
                    || !scope.target(tx, &book.id, key).await?
                {
                    return Err(CoreError::Forbidden);
                }
                if let Some(v) = previous {
                    if !scope.member(&page.id, &book.id, *v)
                        || (matter && !scope.named.contains(&page.id))
                    {
                        return Err(CoreError::Forbidden);
                    }
                    if index && !generated_index(tx, &book.id, &page.id, *v).await? {
                        return Err(CoreError::Forbidden);
                    }
                }
            }
            lib::Change::Move {
                page,
                source_book: Some(from),
                book_id,
                ..
            } if scope.group && actor == "owner" => {
                if !scope.member(&page.id, from, page.version)
                    || !(scope.named.contains(&page.id) || scope.merge.contains(*from))
                    || !scope.projects.contains_key(*book_id)
                    || !val!(
                        tx,
                        "SELECT EXISTS(SELECT FROM app.matter_pages WHERE wid=app.current_wid() AND document_id=$1)",
                        &page.id
                    )
                {
                    return Err(CoreError::Forbidden);
                }
            }
            lib::Change::Delete {
                page,
                source_book: Some(book),
            } if scope.group && actor == "owner" => {
                // move_pages retires only the now-empty generated placeholder.
                if !scope.member(&page.id, book, page.version)
                    || !generated_index(tx, book, &page.id, page.version).await?
                    || val!(
                        tx,
                        "SELECT EXISTS(SELECT FROM app.memory_documents WHERE wid=app.current_wid()
                     AND book_id=$1 AND status='active' AND id<>$2)",
                        *book,
                        &page.id
                    )
                {
                    return Err(CoreError::Forbidden);
                }
                tx.delete_authorized_document(OWNER, &page.id, page.version)
                    .await?;
                return tx
                    .memory_audit("kb.page.delete", actor, &page.id, page.version, at)
                    .await;
            }
            _ => return Err(CoreError::Forbidden),
        }
        self.0
            .bridge
            .apply_page(tx, OWNER.to_owned(), change, actor, at)
            .await
    }
    pub(super) async fn apply_notes(
        &self,
        tx: &mut PgWrite,
        op: &str,
        input: &Value,
    ) -> Result<Value> {
        let scope = self.edit_scope(tx).await?;
        if !scope.group || !matches!(op, "project-move-notes" | "project-merge-notes") {
            return Err(CoreError::Forbidden);
        }
        let from = required(input, "key", 100)?;
        let to = required(input, "into", 100)?;
        if from == to
            || ![from, to]
                .iter()
                .all(|key| scope.projects.values().any(|p| p == key))
        {
            return Err(CoreError::Forbidden);
        }
        let ids: Vec<String> =
            serde_json::from_value(input["notes"].clone()).map_err(|_| CoreError::Forbidden)?;
        let live:i64=val!(tx,"SELECT count(*) FROM app.workspace_memories n WHERE n.wid=app.current_wid()
            AND n.id=ANY($1) AND n.scope='project' AND n.owner_user_id='local-owner' AND n.workspace_id='personal'
            AND n.status='active' AND n.project_key=$2 AND ($3::bigint IS NULL OR n.created_at<$3)
            AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='workspaceMemories' AND h.id=n.id)",
            &ids,from,input["before"].as_i64());
        if live != ids.len() as i64 {
            return Err(CoreError::Forbidden);
        }
        if op == "project-merge-notes" {
            let docs: Vec<String> = serde_json::from_value(input["documents"].clone())
                .map_err(|_| CoreError::Forbidden)?;
            if docs.iter().any(|id| !scope.original.contains_key(id)) {
                return Err(CoreError::Forbidden);
            }
        }
        tx.project_notes(OWNER, op, input).await
    }
}
impl EditScope {
    fn member(&self, id: &str, book: &str, v: i64) -> bool {
        self.original
            .get(id)
            .is_some_and(|(b, version)| b == book && v == *version)
    }
    async fn target(&self, tx: &mut PgWrite, book: &str, key: &str) -> Result<bool> {
        if self.projects.get(book).is_none_or(|k| k != key) && self.project.as_deref() != Some(key)
        {
            return Ok(false);
        }
        Ok(val!(tx,"SELECT EXISTS(SELECT FROM app.kb_books WHERE wid=app.current_wid() AND scope='workspace'
          AND status='active' AND owner_user_id='local-owner' AND workspace_id='personal' AND id=$1 AND project_key=$2)",book,key))
    }
}
async fn generated_index(tx: &mut PgWrite, book: &str, id: &str, version: i64) -> Result<bool> {
    Ok(val!(tx,"SELECT EXISTS(SELECT FROM app.memory_documents d JOIN app.kb_books b ON b.wid=d.wid AND b.id=d.book_id
        JOIN app.memory_content c ON c.wid=d.wid AND c.document_id=d.id
        WHERE d.wid=app.current_wid() AND d.id=$1 AND b.id=$2 AND d.version=$3
          AND d.status='active' AND d.page_slug='index' AND d.id=b.index_document_id AND b.project_key IS NOT NULL
          AND d.source_json::jsonb->>'kind'='wiki' AND c.content='# '||b.title
          AND NOT EXISTS(SELECT FROM app.matter_pages p WHERE p.wid=d.wid AND p.document_id=d.id))",id,book,version))
}
