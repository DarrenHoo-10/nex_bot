//! Resolves D22 requests against the live D26 job. No raw response is
//! journaled. The D22 savepoint includes the complete owner-side operation.
use super::*;
use core_domain::domains::external_bots::organizer::{
    self, Check, Domain, ErrorCode, Material, Source,
};
use core_store::ReadTx;
use core_store::domains::library::{LibraryAttempt as Attempt, MatterEdit, PageOutcome};
use std::{collections::HashSet, sync::Arc};
use work::{Answer, Batch, Cursor, Flight, WRITE_BATCH, edition, eligible};

type Selection = dyn Fn(&str) -> Option<String> + Send + Sync;
/// Inject the same unbound D15/D25 workers and live selection into both
/// directions of the bridge. The owner must not depend on the D22 runtime.
pub struct LibrarySources {
    svc: Arc<Services>,
    owner: Arc<Workers>,
    selected: Arc<Selection>,
    // Constructed only for a single authenticated D22 call, never attached
    // to the shared service or kept after the transaction.
    plan: Option<tokio::sync::Mutex<Plan>>,
}
struct Plan {
    wid: uuid::Uuid,
    bot: String,
    revision: (uuid::Uuid, i64),
    projects: Option<Inventory>,
    chapters: Option<(Snapshot, i64, HashMap<String, shelf::Chapter>)>,
    items: HashMap<(String, i64), Resolved>,
    checked: bool,
    // Sibling answers share a single authorized catalog. Keep the initial
    // version for each project so a later answer never reuses a changed one.
    original: HashMap<String, (String, i64)>,
    changed: HashSet<String>,
}
impl Plan {
    fn projects_at(inv: &Inventory) -> HashMap<String, (String, i64)> {
        inv.books
            .iter()
            .filter_map(|b| Some((b.project_key.clone()?, (b.id.clone(), b.version))))
            .collect()
    }
    fn record_changes(&mut self) {
        let Some(inv) = &self.projects else { return };
        let now = Self::projects_at(inv);
        self.changed.extend(
            self.original
                .keys()
                .chain(now.keys())
                .filter(|k| self.original.get(*k) != now.get(*k))
                .cloned(),
        );
    }
    fn affected(&self, r: &Resolved) -> bool {
        if self.changed.is_empty() {
            return false;
        }
        match &r.work {
            Work::Group { .. } => true,
            Work::Chapter { .. } => false,
            Work::Matters { batch, .. } => {
                batch.project.is_empty()
                    || self.changed.contains(&batch.project)
                    || self.projects.as_ref().is_some_and(|inv| {
                        inv.books
                            .iter()
                            .filter(|b| {
                                b.project_key
                                    .as_ref()
                                    .is_some_and(|k| self.changed.contains(k))
                            })
                            .any(|b| {
                                b.pages
                                    .iter()
                                    .any(|p| r.flight.pages.iter().any(|v| v.id == p.id))
                            })
                    })
            }
        }
    }

    async fn inventory(&mut self, tx: &mut PgRead, svc: &Services) -> Result<&mut Inventory> {
        if self.projects.is_none() {
            self.projects = Some(tx.library_projects(&*svc.reader).await?);
        }
        self.projects.as_mut().ok_or(CoreError::Internal)
    }

    // Run once in the writer, before providing any
    // material or saving any reply. Check the actual source rows separately
    // for every attempt, including changes made by earlier siblings.
    async fn check(&mut self, tx: &mut PgWrite, svc: &Services) -> Result<()> {
        if self.checked {
            return Ok(());
        }
        if self.wid != tx.context().wid() || self.revision != tx.library_job_revision().await? {
            self.items.clear();
        }
        if self.items.is_empty() {
            self.checked = true;
            return Ok(());
        }
        let Some(live) = revoked(svc.memory.catalog(tx).await.map(Some))? else {
            self.items.clear();
            self.checked = true;
            return Ok(());
        };
        let mut chapters = false;
        if let Some((source, version, _)) = &self.chapters {
            chapters =
                worker::same_owner(source, &live) && tx.library_compose_current(*version).await?;
        }
        if let Some(inv) = self.projects.as_mut() {
            self.original = Self::projects_at(inv);
            let changed = tx.library_changed_projects(inv, &live).await?;
            let same = worker::same_owner(&inv.source, &live)
                && inv.source.folder_targets == live.folder_targets
                && tx.library_project_context_current(inv, &live).await?;
            let group = same
                && changed.is_empty()
                && inv.source.compose_bot == live.compose_bot
                && inv.source.repositories == live.repositories;
            let affected = inv
                .books
                .iter()
                .filter(|b| b.project_key.as_ref().is_some_and(|k| changed.contains(k)))
                .flat_map(|b| b.pages.iter().map(|p| p.id.as_str()))
                .collect::<HashSet<_>>();
            self.items.retain(|_, r| match &r.work {
                Work::Chapter { .. } => chapters,
                Work::Group { .. } => group,
                Work::Matters { batch, .. } => {
                    same && !changed.contains(&batch.project)
                        && !r
                            .flight
                            .pages
                            .iter()
                            .any(|p| affected.contains(p.id.as_str()))
                        && (!batch.project.is_empty()
                            || (changed.is_empty() && inv.source.repositories == live.repositories))
                }
            });
            inv.source.retired_pages = live.retired_pages;
            inv.retired_loose.clear();
            tx.library_retired_names(inv).await?;
        } else if !chapters {
            self.items.clear();
        }
        self.checked = true;
        Ok(())
    }
}

pub(super) async fn bind(
    tx: &mut PgWrite,
    f: &mut Flight,
    bot: &str,
    instruction: &str,
    data: &Value,
    keys: Vec<String>,
) -> Result<()> {
    let m = Material {
        instruction: instruction.into(),
        content: data.to_string(),
    };
    tx.library_bind_input(f, bot, m.digest(), keys).await
}

enum Work {
    Chapter {
        chapter: Box<shelf::Chapter>,
        ticket: uuid::Uuid,
        failures: i64,
        review: String,
    },
    Matters {
        cursor: Box<Cursor>,
        batch: Batch,
    },
    Group {
        allowed: HashSet<String>,
        group: Box<regroup::Grouping>,
    },
}
struct Resolved {
    flight: Flight,
    work: Work,
    material: Material,
}

impl LibrarySources {
    pub fn new(
        svc: Arc<Services>,
        owner: Arc<Workers>,
        selected: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            svc,
            owner,
            selected: Arc::new(selected),
            plan: None,
        }
    }
    pub fn workers(&self, external: Arc<crate::domains::external_bots::External>) -> Workers {
        let selection = self.selected.clone();
        Workers::bind_external(self.owner.clone(), external, move |lane| selection(lane))
    }
    async fn attempt<M: Send>(
        &self,
        tx: &mut core_store::postgres::PgTx<M>,
        bot: &str,
        s: &Source,
        digest: Option<&str>,
    ) -> Result<Option<(Attempt, Flight)>> {
        if s.domain != Domain::Library
            || !matches!(
                tx.context().principal(),
                Principal::Job(_) | Principal::ExternalBot(_)
            )
            || matches!(tx.context().principal(),Principal::ExternalBot(b) if b!=bot)
        {
            return Ok(None);
        }
        let Some((kind, f)) = tx.library_attempt(bot, &s.id, s.version, digest).await? else {
            return Ok(None);
        };
        let author = &f.binding.as_ref().ok_or(CoreError::Internal)?.author;
        let lane = if matches!(kind, Attempt::Chapter { .. }) {
            format!("library:{author}")
        } else {
            "matters".to_owned()
        };
        if (self.selected)(&lane).as_deref() != Some(bot) {
            return Ok(None);
        }
        Ok(Some((kind, f)))
    }
    async fn validate(
        &self,
        tx: &mut PgWrite,
        plan: &mut Plan,
        bot: &str,
        s: &Source,
        digest: Option<&str>,
    ) -> Result<bool> {
        if plan.wid != tx.context().wid() || plan.bot != bot {
            return Err(CoreError::Forbidden);
        }
        plan.check(tx, &self.svc).await?;
        let Some(r) = plan.items.get(&(s.id.clone(), s.version)) else {
            return Ok(false);
        };
        if plan.affected(r) {
            return Ok(false);
        }
        let Some((kind, f)) = self.attempt(tx, bot, s, digest).await? else {
            return Ok(false);
        };
        if f.binding.as_ref().map(|b| &b.digest) != r.flight.binding.as_ref().map(|b| &b.digest) {
            return Ok(false);
        }
        Ok(match (&r.work, kind) {
            (Work::Matters { cursor, .. }, Attempt::Matters(c)) => {
                cursor.key == c.key
                    && cursor.covered == c.covered
                    && cursor.failures == c.failures
                    && f.end == r.flight.end
                    && f.source_hash == r.flight.source_hash
            }
            (Work::Group { .. }, Attempt::Group) => {
                f.range_key == r.flight.range_key && f.merge_books == r.flight.merge_books
            }
            (
                Work::Chapter {
                    chapter,
                    ticket,
                    failures,
                    review,
                },
                Attempt::Chapter {
                    chapter: id,
                    ticket: t,
                    failures: n,
                    review: reviewing,
                },
            ) => {
                id == chapter.id
                    && t == *ticket
                    && n == *failures
                    && reviewing != review.is_empty()
                    && (!reviewing || tx.library_review_input(&id, t).await? == *review)
            }
            _ => false,
        })
    }
    async fn resolve(
        &self,
        tx: &mut PgRead,
        plan: &mut Plan,
        bot: &str,
        s: &Source,
    ) -> Result<Option<Resolved>> {
        let Some((kind, f)) = self.attempt(tx, bot, s, None).await? else {
            return Ok(None);
        };
        self.resolve_bound(tx, plan, kind, f).await
    }
    /// D15 uses exactly the same turn/page reconstruction and digest check
    /// as D22, but never the external bot's request or scoped access token.
    pub(crate) async fn model_material(
        &self,
        tx: &mut PgRead,
        bot: &str,
        key: &str,
        version: i64,
    ) -> Result<Option<Material>> {
        let Some((kind, f)) = tx.library_model_attempt(bot, key, version).await? else {
            return Ok(None);
        };
        let mut plan = Plan {
            wid: tx.context().wid(),
            bot: bot.into(),
            revision: tx.library_job_revision().await?,
            projects: None,
            chapters: None,
            items: HashMap::new(),
            checked: false,
            original: Default::default(),
            changed: Default::default(),
        };
        Ok(revoked(self.resolve_bound(tx, &mut plan, kind, f).await)?.map(|r| r.material))
    }
    async fn resolve_bound(
        &self,
        tx: &mut PgRead,
        plan: &mut Plan,
        kind: Attempt,
        f: Flight,
    ) -> Result<Option<Resolved>> {
        let bind = f.binding.as_ref().ok_or(CoreError::Internal)?;
        let svc = &self.svc;
        let (work, purpose, data) = match kind {
            Attempt::Chapter {
                chapter,
                ticket,
                failures,
                review,
            } => {
                if plan.chapters.is_none() {
                    let mut source = svc.reader.snapshot(tx).await?;
                    if !source.enabled || source.finance_session {
                        return Ok(None);
                    }
                    source.documents.retain(|doc| {
                        doc.book_id.is_none()
                            && doc.page.source["generatedBy"] == "nexagent-decisions"
                    });
                    let inv = tx.library_inventory(source, &svc.cipher).await?;
                    if !inv.compose {
                        return Ok(None);
                    }
                    let chapters = inv
                        .render(&*svc.memory)
                        .chapters
                        .into_iter()
                        .filter(|c| eligible(c, &*svc.memory))
                        .map(|c| (c.id.clone(), c))
                        .collect();
                    plan.chapters = Some((inv.source, inv.settings_version, chapters));
                }
                let (_, settings_version, chapters) =
                    plan.chapters.as_mut().ok_or(CoreError::Internal)?;
                let Some(c) = chapters
                    .remove(&chapter)
                    .filter(|c| c.material["composeBot"] == bind.author)
                else {
                    return Ok(None);
                };
                let candidate = tx.library_review_input(&chapter, ticket).await?;
                let mut data = worker::chapter_data(&c);
                let purpose = if review {
                    data["draft"] = svc.cipher.decrypt_json(&candidate)?;
                    if edition(&c, &data["draft"], &*svc.memory).is_none() {
                        return Ok(None);
                    }
                    "library-review"
                } else {
                    "library-compose"
                };
                let stamp = json!([
                    ticket,
                    *settings_version,
                    c.fingerprint,
                    c.material["version"],
                    c.material["settingsVersion"],
                    failures
                ]);
                let instruction = prompts::instruction(purpose, &data);
                if hash(&json!([purpose, bind.author, stamp, instruction, data]).to_string())
                    != f.key
                {
                    return Ok(None);
                }
                (
                    Work::Chapter {
                        chapter: Box::new(c),
                        ticket,
                        failures,
                        review: candidate,
                    },
                    purpose,
                    data,
                )
            }
            Attempt::Matters(cursor) => {
                let bounded = Cursor {
                    retry: f.end.clone(),
                    ..(*cursor).clone()
                };
                let input = self.owner.0.read_turns(tx, &bounded).await?;
                let Some(batch) = checked_batch(input, &bounded, &f)? else {
                    return Ok(None);
                };
                let inv = plan.inventory(tx, svc).await?;
                if !inv.source.enabled {
                    return Ok(None);
                }
                let shown = f
                    .detail_ids
                    .iter()
                    .map(String::as_str)
                    .collect::<HashSet<_>>();
                for b in &mut inv.books {
                    if b.project_key.is_none() {
                        continue;
                    }
                    for i in 0..b.pages.len() {
                        if shown.contains(b.pages[i].id.as_str()) {
                            tx.library_load_pages(&*svc.reader, b, i..i + 1).await?;
                        }
                    }
                }
                let Some(pages) = resolve_pages(inv, &f) else {
                    return Ok(None);
                };
                let Some(related) = f
                    .detail_ids
                    .iter()
                    .map(|id| pages.iter().copied().find(|p| &p.id == id))
                    .collect::<Option<Vec<_>>>()
                else {
                    return Ok(None);
                };
                let names = batch
                    .project
                    .is_empty()
                    .then(|| worker::project_names(inv, svc));
                let Some(data) = prompts::model_input(
                    &batch.turns,
                    &pages,
                    &related,
                    &*svc.memory,
                    names,
                    f.input_window
                        .unwrap_or_else(|| self.owner.0.window(&cursor.bot)),
                ) else {
                    return Ok(None);
                };
                (Work::Matters { cursor, batch }, "nexagent-matters", data)
            }
            Attempt::Group => {
                let inv = plan.inventory(tx, svc).await?;
                if !inv.source.enabled || inv.source.compose_bot.as_ref() != Some(&bind.author) {
                    return Ok(None);
                }
                let Some(pages) = resolve_pages(inv, &f) else {
                    return Ok(None);
                };
                let mut rows = vec![];
                for (p, r) in pages.into_iter().zip(&f.pages) {
                    let Some(project) = p.matter.as_ref().and_then(|m| m["project_key"].as_str())
                    else {
                        return Ok(None);
                    };
                    rows.push((p, project, r.loose));
                }
                let (data, counts_by_key, books) = regroup::group_prompt(inv, svc, &rows);
                if books != f.merge_books {
                    return Ok(None);
                }
                let allowed = array(&data["projects"])
                    .iter()
                    .map(|p| string(&p["key"]).to_owned())
                    .collect();
                let group = Box::new(regroup::Grouping {
                    counts_by_key,
                    merge_books: books,
                    reserved: HashSet::new(),
                });
                (Work::Group { allowed, group }, "nexagent-matters", data)
            }
        };
        let material = Material {
            instruction: prompts::instruction(purpose, &data),
            content: data.to_string(),
        };
        if material.digest() != bind.digest {
            return Ok(None);
        }
        Ok(Some(Resolved {
            flight: f,
            work,
            material,
        }))
    }
}

fn resolve_pages<'a>(inv: &'a Inventory, f: &Flight) -> Option<Vec<&'a Page>> {
    if f.pages.is_empty() {
        return Some(Vec::new());
    }
    let wanted = f
        .pages
        .iter()
        .map(|p| p.id.as_str())
        .collect::<HashSet<_>>();
    let index = inv
        .books
        .iter()
        .filter(|b| projects::visible(inv, b))
        .flat_map(|b| {
            b.pages
                .iter()
                .filter(|p| wanted.contains(p.id.as_str()))
                .map(move |p| (p.id.as_str(), (b, p)))
        })
        .collect::<HashMap<_, _>>();
    f.pages
        .iter()
        .map(|r| {
            let (b, p) = *index.get(r.id.as_str())?;
            (p.matter.is_some() && r.matches(p, b.project_key.as_deref()?)).then_some(p)
        })
        .collect()
}

async fn live_batch(
    tx: &mut PgWrite,
    w: &Workers,
    c: &Cursor,
    f: &Flight,
) -> Result<Option<Batch>> {
    let bounded = Cursor {
        retry: f.end.clone(),
        ..c.clone()
    };
    checked_batch(w.0.turns(tx, &bounded).await?, &bounded, f)
}

fn checked_batch(input: Option<Batch>, bounded: &Cursor, f: &Flight) -> Result<Option<Batch>> {
    let Some(mut batch) = input else {
        return Ok(None);
    };
    batch
        .turns
        .retain(|t| (shelf::number(&t["at"]), string(&t["turnId"])) <= (f.end.0, f.end.1.as_str()));
    if batch.turns.is_empty()
        || batch.end(bounded)? != f.end
        || worker::source_hash(&bounded.bot, &batch) != f.source_hash
    {
        return Ok(None);
    }
    Ok(Some(batch))
}

fn revoked<T>(v: Result<Option<T>>) -> Result<Option<T>> {
    match v {
        Err(
            CoreError::NotFound
            | CoreError::Conflict
            | CoreError::Legacy {
                status: 404 | 409, ..
            },
        ) => Ok(None),
        other => other,
    }
}

impl organizer::Sources<PgWrite> for LibrarySources {
    fn available(&self) -> bool {
        self.svc.reader.organizer_access() && self.svc.memory.organizer_access()
    }
    fn prepare<'a>(
        &'a self,
        tx: &'a mut PgRead,
        bot: &'a str,
        sources: &'a [Source],
    ) -> Reply<'a, Option<Box<dyn organizer::Sources<PgWrite>>>> {
        Box::pin(async move {
            if !self.available() {
                return Err(CoreError::MissingService);
            }
            let mut plan = Plan {
                wid: tx.context().wid(),
                bot: bot.into(),
                revision: tx.library_job_revision().await?,
                projects: None,
                chapters: None,
                items: HashMap::new(),
                checked: false,
                original: Default::default(),
                changed: Default::default(),
            };
            for source in sources {
                if let Some(item) = revoked(self.resolve(tx, &mut plan, bot, source).await)? {
                    plan.items.insert((source.id.clone(), source.version), item);
                }
            }
            let owner: Box<dyn organizer::Sources<PgWrite>> = Box::new(Self {
                svc: self.svc.clone(),
                owner: self.owner.clone(),
                selected: self.selected.clone(),
                plan: Some(tokio::sync::Mutex::new(plan)),
            });
            Ok(Some(owner))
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
            if let Some(plan) = &self.plan {
                let mut plan = plan.lock().await;
                return self.validate(tx, &mut plan, bot, s, Some(digest)).await;
            }
            let Some((kind, f)) = self.attempt(tx, bot, s, Some(digest)).await? else {
                return Ok(false);
            };
            // Headers recheck the workspace grant without reading a prompt,
            // D25 turn text, any page body or the encrypted review candidate.
            let Some(live) = revoked(self.svc.memory.catalog(tx).await.map(Some))? else {
                return Ok(false);
            };
            if !live.enabled || live.finance_session || live.owner_user_id.is_empty() {
                return Ok(false);
            }
            if matches!(kind, Attempt::Chapter { .. }) && !tx.library_compose_enabled().await? {
                return Ok(false);
            }
            let pages = live
                .documents
                .iter()
                .map(|d| (d.page.id.as_str(), d))
                .collect::<HashMap<_, _>>();
            Ok(f.pages.iter().all(|r| {
                pages.get(r.id.as_str()).is_some_and(|d| {
                    d.page.id == r.id
                        && d.page.version == r.version
                        && d.book_id
                            .as_ref()
                            .is_some_and(|b| !live.hidden_books.contains(b))
                })
            }))
        })
    }
    fn material<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        s: &'a Source,
    ) -> Reply<'a, Option<Material>> {
        Box::pin(async move {
            let mut plan = self
                .plan
                .as_ref()
                .ok_or(CoreError::MissingService)?
                .lock()
                .await;
            if !self.validate(tx, &mut plan, bot, s, None).await? {
                return Ok(None);
            }
            Ok(plan
                .items
                .remove(&(s.id.clone(), s.version))
                .map(|r| r.material))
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
            tx.ensure_library_settings().await?;
            let mut view = self
                .plan
                .as_ref()
                .ok_or(CoreError::MissingService)?
                .lock()
                .await;
            if !self.validate(tx, &mut view, bot, s, None).await? {
                return Ok(Check::Dropped);
            }
            let Resolved {
                flight: mut f,
                work,
                ..
            } = view
                .items
                .remove(&(s.id.clone(), s.version))
                .ok_or(CoreError::Internal)?;
            f.organizer = Some(bot.to_owned());
            let at = tx.library_action_time().await?;
            let svc = &self.svc;
            match work {
                Work::Chapter {
                    chapter,
                    ticket,
                    failures,
                    review,
                } => {
                    let Some((_, settings_version, _)) = view.chapters.as_ref() else {
                        return Ok(Check::Dropped);
                    };
                    let settings_version = *settings_version;
                    let guard = Some((settings_version, view.revision.1));
                    let Some(binding) = f.binding.as_ref() else {
                        return Ok(Check::Dropped);
                    };
                    if review.is_empty() {
                        if edition(&chapter, answer, &*svc.memory).is_none() {
                            return Ok(Check::Invalid(
                                "请检查 sections、各段的 refs、数字与原文是否一致，并覆盖全部来源",
                            ));
                        }
                        let draft = validated_chapter(answer);
                        match tx
                            .library_review_candidate_guarded(
                                &chapter.id,
                                ticket,
                                &svc.cipher.encrypt_json(&draft)?,
                                guard,
                            )
                            .await
                        {
                            Ok(()) => {}
                            Err(CoreError::Conflict) => return Ok(Check::Dropped),
                            Err(err) => return Err(err),
                        }
                    } else {
                        match answer["supported"].as_bool() {
                            Some(true) => {}
                            Some(false) => {
                                tx.library_rejected(&f, "review", at).await?;
                                match tx
                                    .library_reject_draft_guarded(&chapter.id, ticket, guard)
                                    .await
                                {
                                    Ok(true) => {}
                                    Ok(false) | Err(CoreError::Conflict) => {
                                        return Ok(Check::Dropped);
                                    }
                                    Err(err) => return Err(err),
                                }
                                if !tx.library_check_draft_settings().await?
                                    || tx.library_job_revision().await? != view.revision
                                    || !tx.library_compose_current(settings_version).await?
                                    || core_store::domains::library::dependency_stamp(
                                        &binding.keys,
                                        &tx.library_dependency_versions(&binding.keys).await?,
                                    ) != binding.versions
                                    || !tx.library_sources_not_forgotten(&binding.keys).await?
                                {
                                    return Ok(Check::Dropped);
                                }
                                return Ok(Check::Applied);
                            }
                            None => return Ok(Check::Invalid("请将 supported 填写为布尔值")),
                        }
                        match tx
                            .library_apply_edition(
                                &chapter,
                                failures,
                                ticket,
                                Some(review),
                                at,
                                guard,
                            )
                            .await
                        {
                            Ok(true) => {}
                            Ok(false) | Err(CoreError::Conflict) => return Ok(Check::Dropped),
                            Err(err) => return Err(err),
                        }
                    }
                    if !tx.library_check_draft_settings().await?
                        || tx.library_job_revision().await? != view.revision
                        || !tx.library_compose_current(settings_version).await?
                        || core_store::domains::library::dependency_stamp(
                            &binding.keys,
                            &tx.library_dependency_versions(&binding.keys).await?,
                        ) != binding.versions
                        || !tx.library_sources_not_forgotten(&binding.keys).await?
                    {
                        return Ok(Check::Dropped);
                    }
                }
                Work::Group { allowed, mut group } => {
                    let inv = view.projects.as_mut().ok_or(CoreError::Internal)?;
                    group.reserved = tx.library_reserved_pages().await?;
                    let Some(plan) = Placement::compile(svc, &f, answer, &allowed) else {
                        return Ok(Check::Invalid(
                            "请核对 items 中的编号和项目名，项目组只能引用本次列出的项目",
                        ));
                    };
                    // Consolidations also touch members not listed in items.
                    let mut documents =
                        f.pages.iter().map(|p| p.id.clone()).collect::<HashSet<_>>();
                    let merged = plan
                        .merges
                        .iter()
                        .flat_map(|(_, keys)| keys)
                        .collect::<HashSet<_>>();
                    for book in &inv.books {
                        if book
                            .project_key
                            .as_ref()
                            .is_some_and(|key| merged.contains(key))
                        {
                            documents.extend(book.pages.iter().map(|p| p.id.clone()));
                        }
                    }
                    let documents = documents.into_iter().collect::<Vec<_>>();
                    tx.library_stage_actions(&f, &svc.cipher.encrypt_json(&plan)?, &documents)
                        .await?;
                    f.prepared = true;
                    f.confirm(at);
                    tx.library_save_flight(None, &f).await?;
                    if !tx.batch_full() {
                        regroup::apply_plan(tx, svc, inv, f, at, *group, plan.as_changes()).await?;
                    }
                }
                Work::Matters { cursor, batch } => {
                    let inv = view.projects.as_mut().ok_or(CoreError::Internal)?;
                    let Some(pages) = answer["pages"].as_array() else {
                        return Ok(Check::Invalid("请将全部事项放在 pages 数组中"));
                    };
                    let wanted = pages
                        .iter()
                        .map(|v| slug(string(&v["slug"]), "item"))
                        .collect::<HashSet<_>>();
                    let unnumbered = f
                        .pages
                        .iter()
                        .filter(|r| !r.numbered)
                        .map(|r| r.id.as_str())
                        .collect::<HashSet<_>>();
                    // An entry shown only in the title index still has a
                    // body. Append against the authorized current version,
                    // never against a header's empty placeholder.
                    for book in &mut inv.books {
                        for i in 0..book.pages.len() {
                            let p = &book.pages[i];
                            if unnumbered.contains(p.id.as_str()) && wanted.contains(&p.slug) {
                                tx.library_load_pages(&*svc.memory, book, i..i + 1).await?;
                            }
                        }
                    }
                    let Some(current) = resolve_pages(inv, &f) else {
                        return Ok(Check::Dropped);
                    };
                    let mut available = HashMap::new();
                    for (page, r) in current.into_iter().zip(&f.pages) {
                        if wanted.contains(&page.slug) {
                            available.insert(
                                page.slug.clone(),
                                (tx.library_protected(&*svc.memory, page).await?, r.numbered),
                            );
                        }
                    }
                    let mut edits = vec![];
                    let mut positions = vec![];
                    let mut used = HashSet::new();
                    for (i, v) in pages.iter().enumerate() {
                        if tx.batch_full() {
                            return Err(CoreError::Busy);
                        }
                        let Ok((old, data)) = matters::check(v, &batch, &available, &*svc.memory)
                        else {
                            return Ok(bad_page(i));
                        };
                        if !used.insert((string(&v["project"]), string(&data["slug"]).to_owned())) {
                            return Ok(bad_page(i));
                        }
                        if let Some(edit) =
                            PgWrite::matter_edit(inv, &*svc.memory, &batch, v, old, data)?
                        {
                            edits.push(edit);
                            positions.push(i);
                        }
                    }
                    if let Some(i) = tx
                        .library_preflight_edits(&*svc.memory, inv, &edits, at)
                        .await?
                    {
                        return Ok(bad_page(positions[i]));
                    }
                    let outcomes = tx
                        .library_accept_edits(&*svc.memory, inv, &edits, at)
                        .await?;
                    if let Some(i) = outcomes.iter().position(|o| *o == PageOutcome::Rejected) {
                        return Ok(bad_page(positions[i]));
                    }
                    // A busy page is a local retry. Preserve the validated edit
                    // alongside the ACK, even if the first attempt was blocked.
                    let remaining = edits
                        .into_iter()
                        .enumerate()
                        .filter_map(|(i, edit)| {
                            (outcomes.get(i) != Some(&PageOutcome::Applied)).then_some(edit)
                        })
                        .collect::<Vec<_>>();
                    if remaining.is_empty() {
                        tx.library_progress(&cursor, f.end, at, false, None).await?;
                    } else {
                        let documents = f.pages.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
                        tx.library_stage_actions(
                            &f,
                            &svc.cipher.encrypt_json(&remaining)?,
                            &documents,
                        )
                        .await?;
                        // Applied slices advance document versions. Keep a
                        // separate check on the original CLI material.
                        let binding = f.binding.as_mut().ok_or(CoreError::Internal)?;
                        binding
                            .keys
                            .retain(|k| k.starts_with("cli_") || k.starts_with("turn:"));
                        binding.versions = core_store::domains::library::dependency_stamp(
                            &binding.keys,
                            &tx.library_dependency_versions(&binding.keys).await?,
                        );
                        f.prepared = true;
                        f.confirm(at);
                        tx.library_save_flight(Some(&cursor.key), &f).await?;
                    }
                }
            }
            view.record_changes();
            Ok(Check::Applied)
        })
    }
}

fn bad_page(i: usize) -> Check {
    Check::Correction {
        code: ErrorCode::InvalidReference,
        detail: format!(
            "请核对第 {} 页的 action、slug、来源编号、原话及编辑行号",
            i + 1
        ),
    }
}
fn validated_chapter(v: &Value) -> Value {
    // Project only the business fields accepted by edition(). No wire
    // extensions or hidden fields survive normalization.
    let sections = array(&v["sections"])
        .iter()
        .map(|s| {
            let paragraphs = array(&s["paragraphs"])
                .iter()
                .map(|p| json!({"text":p["text"],"refs":p["refs"]}))
                .collect::<Vec<_>>();
            let mut out = json!({"paragraphs":paragraphs});
            if let Some(heading) = s["heading"].as_str().filter(|s| !s.is_empty()) {
                out["heading"] = json!(heading)
            }
            out
        })
        .collect::<Vec<_>>();
    json!({"sections":sections})
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Placement {
    destinations: std::collections::BTreeMap<usize, String>,
    merges: Vec<(String, Vec<String>)>,
}
impl Placement {
    fn compile(svc: &Services, f: &Flight, v: &Value, allowed: &HashSet<String>) -> Option<Self> {
        let safe = |s: &str| {
            !s.trim().is_empty()
                && units(s) <= 24
                && !svc.memory.looks_secret(s)
                && !svc.memory.permission_memory(s)
        };
        let mut destinations = std::collections::BTreeMap::new();
        for item in v["items"].as_array()? {
            let id = item["id"]
                .as_u64()
                .or_else(|| string(&item["id"]).parse().ok())?;
            let number = usize::try_from(id).ok()?;
            let name = item["project"].as_str()?.trim();
            if !(1..=f.pages.len()).contains(&number)
                || !safe(name)
                || destinations.insert(number, name.to_owned()).is_some()
            {
                return None;
            }
        }
        let mut merges = vec![];
        if let Some(groups) = v.get("projects") {
            for group in groups.as_array()? {
                let name = group["name"].as_str()?.trim();
                let keys = group["keys"]
                    .as_array()?
                    .iter()
                    .map(|k| k.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()?;
                if !safe(name)
                    || keys.is_empty()
                    || keys.iter().any(|k| {
                        !allowed.contains(k)
                            || k.is_empty()
                            || units(k) > 100
                            || svc.memory.looks_secret(k)
                            || svc.memory.permission_memory(k)
                    })
                {
                    return None;
                }
                merges.push((name.to_owned(), keys));
            }
        }
        Some(Self {
            destinations,
            merges,
        })
    }
    fn as_changes(&self) -> Value {
        let items = self
            .destinations
            .iter()
            .map(|(n, v)| json!({"id":n,"project":v}))
            .collect::<Vec<_>>();
        let projects = self
            .merges
            .iter()
            .map(|(name, keys)| json!({"name":name,"keys":keys}))
            .collect::<Vec<_>>();
        json!({"items":items,"projects":projects})
    }
}

pub(super) async fn may_resume(tx: &mut PgWrite, w: &Workers, f: &Flight) -> Result<bool> {
    let Some(bot) = f.organizer.as_deref() else {
        return Ok(false);
    };
    if w.0.selected_organizer("matters").as_deref() != Some(bot) {
        return Ok(false);
    }
    tx.organizer_enabled(bot).await
}

// A disconnected assistant cannot extend the owner's reconciliation deadline.
pub(super) fn wait_for_organizer(f: &mut Flight, at: i64) {
    f.confirm(at);
    f.defer(at);
}

pub(super) async fn placement(tx: &mut PgWrite, svc: &Services, f: &Flight) -> Result<Answer> {
    let Some(raw) = tx.library_actions(f).await? else {
        return Ok(Answer::Dropped);
    };
    let plan: Placement = svc.cipher.decrypt_json(&raw)?;
    Ok(Answer::Ready(plan.as_changes()))
}

pub(super) async fn resume(
    tx: &mut PgWrite,
    svc: &Services,
    w: &Workers,
    inv: &mut Inventory,
    c: &Cursor,
    mut f: Flight,
    (at, changed): (i64, &HashSet<String>),
) -> Result<worker::Outcome> {
    use worker::Outcome;
    if !may_resume(tx, w, &f).await? {
        tx.library_progress(c, f.end, at, false, Some("整理助手已更改或不可用".into()))
            .await?;
        return Ok(Outcome::Idle);
    }
    if !tx
        .external_reachable(f.organizer.as_deref().ok_or(CoreError::Internal)?)
        .await?
    {
        wait_for_organizer(&mut f, at);
        tx.library_save_flight(Some(&c.key), &f).await?;
        return Ok(Outcome::Waiting(0));
    }
    let Some(raw) = tx.library_actions(&f).await? else {
        tx.library_progress(c, f.end, at, false, Some("整理材料已撤回".into()))
            .await?;
        return Ok(Outcome::Idle);
    };
    if let Some(binding) = &f.binding
        && core_store::domains::library::dependency_stamp(
            &binding.keys,
            &tx.library_dependency_versions(&binding.keys).await?,
        ) != binding.versions
    {
        tx.library_drop_flight(&c.key, &f, at).await?;
        return Ok(Outcome::Idle);
    }
    let Some(batch) = live_batch(tx, w, c, &f).await? else {
        tx.library_progress(c, f.end, at, false, Some("整理来源已变化".into()))
            .await?;
        return Ok(Outcome::Idle);
    };
    // Local continuation is still a consumer of the read-side inventory.
    // Do not let the saved result bypass the live project checks.
    if changed.contains(&batch.project) || (batch.project.is_empty() && !changed.is_empty()) {
        return Ok(Outcome::More);
    }
    let edits: Vec<MatterEdit> = svc.cipher.decrypt_json(&raw)?;
    let positions = f.positions(edits.len(), WRITE_BATCH)?;
    let selected = positions
        .iter()
        .map(|&i| edits[i].clone())
        .collect::<Vec<_>>();
    let outcomes = tx
        .library_apply_edits(&*svc.memory, inv, &selected, at)
        .await?;
    for (i, outcome) in positions.into_iter().zip(outcomes) {
        f.visited(i, outcome == PageOutcome::Deferred)?;
        if outcome == PageOutcome::Rejected {
            f.errors = Some("页面已变化，跳过过期结果".into())
        }
    }
    if f.offset < edits.len() || !f.retry_pages.is_empty() {
        if f.offset == edits.len() {
            f.retry_later(at)
        }
        tx.library_save_flight(Some(&c.key), &f).await?;
        return Ok(Outcome::More);
    }
    tx.library_progress(c, f.end, at, false, f.errors).await?;
    Ok(Outcome::Idle)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn access_failure_is_not_a_withdrawal() {
        for failure in [CoreError::Forbidden, error(403, "无权读取整理任务")] {
            assert!(revoked::<()>(Err(failure)).is_err());
        }
        assert!(revoked::<()>(Err(CoreError::NotFound)).unwrap().is_none());
    }
}
