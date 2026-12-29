//! Dedicated D26 resolver for D22. Only a verified callback can see this
//! catalog. Only apply can access the separately locked mutation scope.
use super::*;
use crate::domains::{library::LibraryAttempt, memory::bridge::BoundInput};
use core_domain::domains::library::{self as lib, Document, Policy, Snapshot};
use std::collections::HashMap;

mod edits;

type Selector = dyn Fn(&str) -> Option<String> + Send + Sync;
type Resolver = dyn Sources<PgWrite>;

struct Identity {
    bridge: LibraryBridge,
    selected: Arc<Selector>,
}
struct Reader(Arc<Identity>);
#[derive(PartialEq)]
struct Binding {
    bot: String,
    digest: String,
    task: String,
    keys: Vec<String>,
}
struct Prepared {
    binding: Binding,
    resolver: Box<Resolver>,
}
struct Grant {
    edit: Option<Arc<edits::EditScope>>,
    metadata_only: bool,
    identity: Arc<Identity>,
    tx: usize,
    bot: String,
    lane: Option<String>,
    keys: Vec<String>,
    chapter: bool,
    pages: HashMap<String, i64>,
}
tokio::task_local! {
    static ACTIVE: Grant;
}

/// Give the two ports exclusively to LibrarySources, never to the regular
/// library routes. Register the returned wrapper, not the inner resolver.
/// If either side is unavailable leave Domain::Library unregistered.
pub struct LibraryOrganizer {
    identity: Arc<Identity>,
    inner: Arc<Resolver>,
    // A prepared view cannot be used for a different bot or another attempt.
    prepared: Option<HashMap<(String, i64), Prepared>>,
}

impl LibraryOrganizer {
    pub fn bind(
        bridge: LibraryBridge,
        selected: Arc<Selector>,
        make: impl FnOnce(
            Box<dyn lib::Sources<PgRead>>,
            Box<dyn lib::MemoryWrite<PgWrite>>,
            Arc<Selector>,
        ) -> Box<Resolver>,
    ) -> Option<Self> {
        let identity = Arc::new(Identity { bridge, selected });
        let inner = make(
            Box::new(Reader(identity.clone())),
            Box::new(Reader(identity.clone())),
            identity.selected.clone(),
        );
        inner.available().then_some(Self {
            identity,
            inner: Arc::from(inner),
            prepared: None,
        })
    }

    fn scope<M: Send>(&self, tx: &PgTx<M>, bot: &str) -> Grant {
        Grant {
            edit: None,
            metadata_only: false,
            identity: self.identity.clone(),
            tx: std::ptr::from_ref(tx).addr(),
            bot: bot.into(),
            lane: None,
            keys: Vec::new(),
            chapter: false,
            pages: HashMap::new(),
        }
    }

    // library_attempt binds D22's (domain, bot, source, version, digest)
    // to a live D26 flight and rechecks its privacy epoch and dependency
    // versions. Every writer checks again under the workflow lock.
    async fn admit<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        scope: &mut Grant,
        s: &Source,
        digest: Option<&str>,
    ) -> Result<Option<Binding>> {
        if s.domain != Domain::Library || tx.context().wid() != self.identity.bridge.wid {
            return Ok(None);
        }
        let bot = scope.bot.as_str();
        let worker = match tx.context().principal() {
            Principal::ExternalBot(id) if id == bot => false,
            Principal::Job(job)
                if scope.metadata_only
                    && job == core_domain::domains::external_bots::organizer::JOB =>
            {
                true
            }
            _ => return Ok(None),
        };
        let Some((kind, flight)) = tx.library_attempt(bot, &s.id, s.version, digest).await? else {
            return Ok(None);
        };
        let Some(input) = flight.binding.as_ref() else {
            return Ok(None);
        };
        let chapter = matches!(kind, LibraryAttempt::Chapter { .. });
        let lane = if chapter {
            format!("library:{}", input.author)
        } else {
            "matters".to_owned()
        };
        if (self.identity.selected)(&lane).as_deref() != Some(bot) {
            return Ok(None);
        }
        let row=sqlx::query_as::<_,(String,i64,Option<i64>,i64,i64)>(
            "SELECT coalesce(t.id,''),coalesce(t.created_at,0),t.first_at,coalesce(t.last_at,0),
                    floor(extract(epoch FROM clock_timestamp())*1000)::bigint
             FROM app.organizer_requests r
             JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id
             JOIN app.external_bots e ON e.wid=b.wid AND e.bot_id=b.id
             JOIN app.bots a ON a.wid=r.wid AND a.id=$5
             JOIN app.workspace_memory_settings w ON w.wid=r.wid AND w.id=1 AND w.enabled=1
             LEFT JOIN app.organizer_tasks t ON t.wid=r.wid AND t.id=r.task_id AND t.bot_id=r.bot_id
             WHERE r.wid=app.current_wid() AND r.domain='library' AND w.organizer_bot_id=r.bot_id AND r.bot_id=$1 AND r.source_id=$2 AND r.version=$3
              AND r.material_hash=$4 AND ((r.status='open' AND t.id IS NOT NULL AND t.outcome IS NULL)
                  OR ($6 AND r.status='waiting' AND r.task_id IS NULL))
              AND b.status='active' AND b.owner_user_id='local-owner' AND b.workspace_id='personal'
              AND a.status='active' AND a.owner_user_id=b.owner_user_id AND a.workspace_id=b.workspace_id
              AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE
                 (h.kind='bots' AND h.id IN (a.id,b.id)) OR
                 (CASE h.kind WHEN 'documents' THEN 'document:' WHEN 'memories' THEN 'memory:'
                     WHEN 'bots' THEN 'bot:' WHEN 'messages' THEN 'message:' WHEN 'tasks' THEN 'task:'
                     WHEN 'episodes' THEN 'episode:' WHEN 'workspaceMemories' THEN 'note:'
                     WHEN 'kbBooks' THEN 'book:' WHEN 'matchedKbBooks' THEN 'book:' END||h.id)=ANY($7))")
            .bind(bot).bind(&s.id).bind(s.version).bind(&input.digest).bind(&input.author)
            .bind(worker).bind(&input.keys).fetch_optional(tx.connection()).await.map_err(db_error)?;
        let Some((task, created, first, last, now)) = row else {
            return Ok(None);
        };
        // D22 also calls current at expiry to distinguish undelivered from
        // withdrawn. It may check headers, but may not prepare or return text.
        if !scope.metadata_only
            && now
                >= core_domain::domains::external_bots::organizer::deadline(created, first, last).0
        {
            return Ok(None);
        }
        let binding = Binding {
            task,
            bot: bot.to_owned(),
            digest: input.digest.clone(),
            keys: input.keys.clone(),
        };
        if self.prepared.as_ref().is_some_and(|prepared| {
            prepared.get(&(s.id.clone(), s.version)).map(|p| &p.binding) != Some(&binding)
        }) {
            return Ok(None);
        }
        if chapter && !tx.library_compose_enabled().await? {
            return Ok(None);
        }
        scope.lane = Some(lane);
        scope.keys.clone_from(&input.keys);
        scope.chapter = chapter;
        if !scope.metadata_only {
            for page in flight.pages {
                scope.pages.insert(page.id, page.version);
            }
        }
        Ok(Some(binding))
    }

    fn resolver(&self, s: &Source) -> Result<&Resolver> {
        match &self.prepared {
            None => Ok(self.inner.as_ref()),
            Some(items) => items
                .get(&(s.id.clone(), s.version))
                .map(|p| p.resolver.as_ref())
                .ok_or(CoreError::Forbidden),
        }
    }

    async fn authorize(
        &self,
        tx: &mut PgWrite,
        bot: &str,
        source: &Source,
        digest: Option<&str>,
        metadata_only: bool,
    ) -> Result<Option<Grant>> {
        if !metadata_only && self.prepared.is_none() {
            return Ok(None);
        }
        tx.lock_workflow().await?;
        let mut grant = self.scope(tx, bot);
        grant.metadata_only = metadata_only;
        Ok(self
            .admit(tx, &mut grant, source, digest)
            .await?
            .map(|_| grant))
    }
}

impl Sources<PgWrite> for LibraryOrganizer {
    fn available(&self) -> bool {
        self.inner.available()
    }
    fn prepare<'a>(
        &'a self,
        tx: &'a mut PgRead,
        bot: &'a str,
        sources: &'a [Source],
    ) -> Reply<'a, Option<Box<Resolver>>> {
        Box::pin(async move {
            if self.prepared.is_some()
                || !self.available()
                || sources.len() > core_domain::domains::external_bots::organizer::REQUESTS
            {
                return Ok(None);
            }
            // D26 caches its catalog and chapter plan on the prepared owner.
            // Give every item its own owner, even in a single D22 envelope.
            let mut prepared = HashMap::new();
            for source in sources {
                let mut grant = self.scope(tx, bot);
                let Some(binding) = self.admit(tx, &mut grant, source, None).await? else {
                    continue;
                };
                let resolver = ACTIVE
                    .scope(
                        grant,
                        self.inner.prepare(tx, bot, std::slice::from_ref(source)),
                    )
                    .await?;
                if let Some(resolver) = resolver {
                    prepared.insert(
                        (source.id.clone(), source.version),
                        Prepared { binding, resolver },
                    );
                }
            }
            if prepared.is_empty() {
                return Ok(None);
            }
            Ok(Some(Box::new(Self {
                identity: self.identity.clone(),
                inner: self.inner.clone(),
                prepared: Some(prepared),
            }) as Box<Resolver>))
        })
    }
    fn current<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        s: &'a Source,
        digest: &'a str,
    ) -> Reply<'a, bool> {
        Box::pin(async move {
            let Some(grant) = self.authorize(tx, bot, s, Some(digest), true).await? else {
                return Ok(false);
            };
            ACTIVE
                .scope(grant, self.resolver(s)?.current(tx, bot, s, digest))
                .await
        })
    }
    fn material<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        s: &'a Source,
    ) -> Reply<'a, Option<Material>> {
        Box::pin(async move {
            let Some(grant) = self.authorize(tx, bot, s, None, false).await? else {
                return Ok(None);
            };
            let material = ACTIVE
                .scope(grant, self.resolver(s)?.material(tx, bot, s))
                .await?;
            let Some(m) = material else { return Ok(None) };
            // Selection or dependencies can change while awaiting a resolver.
            Ok(self
                .authorize(tx, bot, s, Some(&m.digest()), false)
                .await?
                .map(|_| m))
        })
    }
    fn apply<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        s: &'a Source,
        answer: &'a Value,
    ) -> Reply<'a, Check> {
        Box::pin(async move {
            if !matches!(tx.context().principal(),Principal::ExternalBot(id) if id==bot) {
                return Err(CoreError::Forbidden);
            }
            let Some(grant) = self.authorize(tx, bot, s, None, false).await? else {
                return Ok(Check::Dropped);
            };
            let mut grant = grant;
            let Some(binding) = self
                .prepared
                .as_ref()
                .and_then(|p| p.get(&(s.id.clone(), s.version)))
            else {
                return Ok(Check::Dropped);
            };
            if !grant.enable_writes(tx, s, &binding.binding).await? {
                return Ok(Check::Dropped);
            }
            ACTIVE
                .scope(grant, self.resolver(s)?.apply(tx, bot, s, answer))
                .await
        })
    }
}

impl Reader {
    fn permit<M: Send, R>(
        &self,
        tx: &PgTx<M>,
        read: impl FnOnce(&Grant) -> Result<R>,
    ) -> Result<R> {
        ACTIVE
            .try_with(|g| {
                if !Arc::ptr_eq(&self.0, &g.identity)
                    || g.tx != std::ptr::from_ref(tx).addr()
                    || tx.context().wid() != self.0.bridge.wid
                    || g.lane
                        .as_ref()
                        .and_then(|lane| (self.0.selected)(lane))
                        .as_deref()
                        != Some(g.bot.as_str())
                {
                    return Err(CoreError::Forbidden);
                }
                read(g)
            })
            .map_err(|_| CoreError::Forbidden)?
    }
    async fn source<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        headers: bool,
        ids: &[String],
    ) -> Result<Snapshot> {
        if ids.len() > 32 {
            return Err(CoreError::TooLarge);
        }
        let input = self.permit(tx, |g| {
            if !headers && (g.metadata_only || (ids.is_empty() && !g.chapter))
                || ids.iter().any(|id| !g.pages.contains_key(id))
            {
                return Err(CoreError::Forbidden);
            }
            Ok(BoundInput {
                recipient: g.bot.clone(),
                chapter: g.chapter,
                keys: g.keys.clone(),
            })
        })?;
        let view = self
            .0
            .bridge
            .load_authorized(tx, OWNER.into(), false, headers, ids, Some(&input))
            .await?
            .source;
        self.permit(tx, |g| {
            if !view.enabled || view.finance_session {
                return Err(CoreError::Forbidden);
            }
            if !ids.is_empty()
                && view.documents.iter().any(|doc| {
                    g.pages.get(&doc.page.id) != Some(&doc.page.version)
                        || doc
                            .book_id
                            .as_ref()
                            .is_some_and(|book| view.hidden_books.contains(book))
                })
            {
                return Err(CoreError::Conflict);
            }
            Ok(())
        })?;
        Ok(view)
    }
}

impl Policy for Reader {
    fn sensitive_words(&self, text: &str) -> Vec<String> {
        self.0.bridge.sensitive_words(text)
    }
    fn permission_memory(&self, text: &str) -> bool {
        self.0.bridge.permission_memory(text)
    }
    fn looks_secret(&self, text: &str) -> bool {
        self.0.bridge.looks_secret(text)
    }
}
fn denied<'a, T: 'a + Send>() -> Reply<'a, T> {
    Box::pin(async { Err(CoreError::Forbidden) })
}

impl<M: Send> lib::Sources<PgTx<M>> for Reader {
    fn organizer_access(&self) -> bool {
        true
    }
    fn catalog<'a>(&'a self, tx: &'a mut PgTx<M>) -> Reply<'a, Snapshot> {
        Box::pin(async move { self.source(tx, true, &[]).await })
    }
    fn snapshot<'a>(&'a self, tx: &'a mut PgTx<M>) -> Reply<'a, Snapshot> {
        Box::pin(async move { self.source(tx, false, &[]).await })
    }
    fn pages<'a>(&'a self, tx: &'a mut PgTx<M>, ids: &'a [String]) -> Reply<'a, Vec<Document>> {
        Box::pin(async move {
            if ids.is_empty() {
                self.permit(tx, |_| Ok(()))?;
                return Ok(vec![]);
            }
            Ok(self.source(tx, false, ids).await?.documents)
        })
    }
    fn note_index_input<'a>(
        &'a self,
        _: &'a mut PgTx<M>,
        _: &'a str,
    ) -> Reply<'a, Option<lib::NoteIndexInput>> {
        denied()
    }
    fn lexical_pages<'a>(
        &'a self,
        _: &'a mut PgTx<M>,
        _: &'a str,
        _: &'a [String],
    ) -> Reply<'a, Vec<String>> {
        denied()
    }
    fn page_vectors<'a>(
        &'a self,
        _: &'a mut PgTx<M>,
        _: &'a [String],
        _: &'a lib::Vector,
    ) -> Reply<'a, Vec<lib::search::PageVector>> {
        denied()
    }
}

impl lib::MemoryWrite<PgWrite> for Reader {
    fn automatic_body<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        version: i64,
    ) -> Reply<'a, Option<String>> {
        Box::pin(async move {
            let current =
                self.permit(tx, |g| g.pages.get(id).copied().ok_or(CoreError::Forbidden))?;
            if version <= 0 || version >= current {
                return Ok(None);
            }
            let sql=format!("SELECT v.content FROM app.memory_document_versions v
                JOIN app.memory_documents d ON d.wid=v.wid AND d.id=v.document_id
                JOIN app.matter_pages p ON p.wid=d.wid AND p.document_id=d.id
                JOIN app.kb_books b ON b.wid=d.wid AND b.id=d.book_id
                WHERE {DOCUMENT_VISIBLE} AND {HISTORY_VISIBLE} AND d.scope='workspace' AND d.id=$3 AND d.version=$4
                AND b.status='active' AND b.owner_user_id=d.owner_user_id AND b.workspace_id=d.workspace_id
                AND b.scope=d.scope AND b.bot_id IS NOT DISTINCT FROM d.bot_id
                AND p.auto_version=$5 AND v.version=p.auto_version
                AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind IN ('kbBooks','matchedKbBooks') AND h.id=d.book_id)");
            let body = opt!(tx, &sql, OWNER, false, id, current, version);
            self.permit(tx, |_| Ok(body))
        })
    }
    fn document_ids_after<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: usize,
    ) -> Reply<'a, Vec<String>> {
        denied()
    }
    fn note_ids_after<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: usize,
    ) -> Reply<'a, Vec<String>> {
        denied()
    }
    fn lock_delete_target<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: bool,
    ) -> Reply<'a, Vec<(String, i64)>> {
        denied()
    }
    fn delete_book_pages<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a [(&'a str, i64)],
        _: &'a str,
        _: i64,
    ) -> Reply<'a, ()> {
        denied()
    }
    fn change<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        c: lib::Change<'a>,
        actor: &'a str,
        at: i64,
    ) -> Reply<'a, ()> {
        Box::pin(async move { self.apply_change(tx, c, actor, at).await })
    }
    fn write_memory<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        op: &'a str,
        input: &'a Value,
    ) -> Reply<'a, Value> {
        Box::pin(async move { self.apply_notes(tx, op, input).await })
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
