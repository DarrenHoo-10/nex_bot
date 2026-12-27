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
        inv: Box<Inventory>,
        cursor: Box<Cursor>,
        batch: Batch,
    },
    Group {
        allowed: HashSet<String>,
        inv: Box<Inventory>,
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
        }
    }
    pub fn workers(&self, external: Arc<crate::domains::external_bots::External>) -> Workers {
        let selection = self.selected.clone();
        Workers::bind_external(self.owner.clone(), external, move |lane| selection(lane))
    }
    async fn attempt(
        &self,
        tx: &mut PgWrite,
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
    async fn resolve(&self, tx: &mut PgWrite, bot: &str, s: &Source) -> Result<Option<Resolved>> {
        let Some((kind, f)) = self.attempt(tx, bot, s, None).await? else {
            return Ok(None);
        };
        let bind = f.binding.as_ref().ok_or(CoreError::Internal)?;
        let svc = &self.svc;
        let (work, purpose, data) = match kind {
            Attempt::Chapter {
                chapter,
                ticket,
                failures,
                review,
            } => {
                let mut source = svc.memory.snapshot(tx).await?;
                if !source.enabled || source.finance_session {
                    return Ok(None);
                }
                source.documents.retain(|doc| {
                    doc.book_id.is_none() && doc.page.source["generatedBy"] == "nexagent-decisions"
                });
                let inv = tx.library_inventory(source, &svc.cipher).await?;
                if !inv.compose {
                    return Ok(None);
                }
                let Some(c) = inv.render(&*svc.memory).chapters.into_iter().find(|c| {
                    c.id == chapter
                        && eligible(c, &*svc.memory)
                        && c.material["composeBot"] == bind.author
                }) else {
                    return Ok(None);
                };
                let (_, candidate) = tx.library_draft_flight(&chapter, ticket).await?;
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
                    inv.settings_version,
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
                let Some(batch) = live_batch(tx, &self.owner, &cursor, &f).await? else {
                    return Ok(None);
                };
                let mut inv = tx.library_projects(&*svc.memory).await?;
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
                            tx.library_load_pages(&*svc.memory, b, i..i + 1).await?;
                        }
                    }
                }
                let Some(pages) = resolve_pages(&inv, &f) else {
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
                    .then(|| worker::project_names(&inv, svc));
                let Some(data) = prompts::model_input(
                    &batch.turns,
                    &pages,
                    &related,
                    &*svc.memory,
                    names,
                    self.owner.0.window(&cursor.bot),
                ) else {
                    return Ok(None);
                };
                (
                    Work::Matters {
                        inv: Box::new(inv),
                        cursor,
                        batch,
                    },
                    "nexagent-matters",
                    data,
                )
            }
            Attempt::Group => {
                let inv = tx.library_projects(&*svc.memory).await?;
                if !inv.source.enabled || inv.source.compose_bot.as_ref() != Some(&bind.author) {
                    return Ok(None);
                }
                let Some(pages) = resolve_pages(&inv, &f) else {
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
                let (data, counts_by_key, books) = regroup::group_prompt(&inv, svc, &rows);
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
                    reserved: tx.library_reserved_pages().await?,
                });
                (
                    Work::Group {
                        allowed,
                        inv: Box::new(inv),
                        group,
                    },
                    "nexagent-matters",
                    data,
                )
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
    let index = inv
        .books
        .iter()
        .filter(|b| projects::visible(inv, b))
        .flat_map(|b| b.pages.iter().map(move |p| (p.id.as_str(), (b, p))))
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
    let Some(mut batch) = w.0.turns(tx, &bounded).await? else {
        return Ok(None);
    };
    batch
        .turns
        .retain(|t| (shelf::number(&t["at"]), string(&t["turnId"])) <= (f.end.0, f.end.1.as_str()));
    if batch.turns.is_empty()
        || batch.end(&bounded)? != f.end
        || worker::source_hash(&c.bot, &batch) != f.source_hash
    {
        return Ok(None);
    }
    Ok(Some(batch))
}

fn revoked<T>(v: Result<Option<T>>) -> Result<Option<T>> {
    match v {
        Err(
            CoreError::Forbidden
            | CoreError::NotFound
            | CoreError::Conflict
            | CoreError::Legacy {
                status: 403 | 404 | 409,
                ..
            },
        ) => Ok(None),
        other => other,
    }
}

impl organizer::Sources<PgWrite> for LibrarySources {
    fn current<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        s: &'a Source,
        digest: &'a str,
    ) -> Reply<'a, bool> {
        Box::pin(async move {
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
        Box::pin(async move { Ok(revoked(self.resolve(tx, bot, s).await)?.map(|r| r.material)) })
    }
    fn apply<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        s: &'a Source,
        answer: &'a Value,
    ) -> Reply<'a, Check> {
        Box::pin(async move {
            tx.library_lock().await?;
            let Some(Resolved {
                flight: mut f,
                work,
                ..
            }) = revoked(self.resolve(tx, bot, s).await)?
            else {
                return Ok(Check::Dropped);
            };
            let at = tx.library_action_time().await?;
            let svc = &self.svc;
            match work {
                Work::Chapter {
                    chapter,
                    ticket,
                    failures,
                    review,
                } => {
                    if review.is_empty() {
                        if edition(&chapter, answer, &*svc.memory).is_none() {
                            return Ok(Check::Invalid(
                                "请检查 sections、各段的 refs、数字与原文是否一致，并覆盖全部来源",
                            ));
                        }
                        let draft = validated_chapter(answer);
                        tx.library_review_candidate(
                            &chapter.id,
                            ticket,
                            &svc.cipher.encrypt_json(&draft)?,
                        )
                        .await?;
                    } else {
                        if answer["supported"] != true {
                            return Ok(Check::Invalid(
                                "请按来源复核，只有全部吻合才能确认 supported 为 true",
                            ));
                        }
                        tx.library_edition(&chapter, failures, ticket, Some(review), at)
                            .await?;
                    }
                }
                Work::Group {
                    allowed,
                    mut inv,
                    group,
                } => {
                    let Some(plan) = Placement::compile(svc, &f, answer, &allowed) else {
                        return Ok(Check::Invalid(
                            "请核对 items 中的编号和项目名，项目组只能引用本次列出的项目",
                        ));
                    };
                    tx.library_stage_actions(&f, &svc.cipher.encrypt_json(&plan)?, &[])
                        .await?;
                    f.prepared = true;
                    f.confirm(at);
                    tx.library_save_flight(None, &f).await?;
                    if !tx.batch_full() {
                        regroup::apply_plan(tx, svc, &mut inv, f, at, *group, plan.as_changes())
                            .await?;
                    }
                }
                Work::Matters {
                    mut inv,
                    cursor,
                    batch,
                } => {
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
                    let Some(current) = resolve_pages(&inv, &f) else {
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
                            PgWrite::matter_edit(&inv, &*svc.memory, &batch, v, old, data)?
                        {
                            edits.push(edit)
                        }
                    }
                    let outcomes = tx
                        .library_apply_edits(&*svc.memory, &mut inv, &edits, at)
                        .await?;
                    if let Some(i) = outcomes.iter().position(|o| *o == PageOutcome::Rejected) {
                        return Ok(bad_page(i));
                    }
                    if outcomes.contains(&PageOutcome::Deferred) {
                        return Err(CoreError::Busy);
                    }
                    if edits.len() == outcomes.len() {
                        tx.library_progress(&cursor, f.end, at, false, None).await?;
                    } else {
                        let documents = f.pages.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
                        tx.library_stage_actions(
                            &f,
                            &svc.cipher.encrypt_json(&edits[outcomes.len()..])?,
                            &documents,
                        )
                        .await?;
                        f.prepared = true;
                        f.confirm(at);
                        tx.library_save_flight(Some(&cursor.key), &f).await?;
                    }
                }
            }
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
    at: i64,
) -> Result<bool> {
    let Some(raw) = tx.library_actions(&f).await? else {
        tx.library_progress(c, f.end, at, false, Some("整理材料已撤回".into()))
            .await?;
        return Ok(false);
    };
    if live_batch(tx, w, c, &f).await?.is_none() {
        tx.library_progress(c, f.end, at, false, Some("整理来源已变化".into()))
            .await?;
        return Ok(false);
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
        return Ok(true);
    }
    tx.library_progress(c, f.end, at, false, f.errors).await?;
    Ok(false)
}
