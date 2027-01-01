use super::*;
use crate::http::jobs::{Job, Owner, Run, Schedule, Stop};
use core_domain::domains::library::work::*;
use core_store::domains::library::{EmbeddingResult, PageOutcome, Ticket};
use std::{
    collections::HashSet,
    sync::{LazyLock, Mutex},
};
use tokio::time::Instant;
use uuid::Uuid;
pub struct Workers(pub Box<dyn Organizer<PgWrite>>);
pub const JOBS: &[Job] = &[
    Job {
        name: "library.index",
        owner: Owner::Workspace,
        schedule: Schedule::LongDue,
        stop: Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &["library.index"],
        run: |r| Box::pin(index(r)),
    },
    Job {
        name: "library.reminders",
        owner: Owner::Workspace,
        schedule: Schedule::ExactDue,
        stop: Stop::Cancel,
        wake_topics: &["library.reminders"],
        run: |r| Box::pin(remind(r)),
    },
    Job {
        name: "library.drafts",
        owner: Owner::Workspace,
        schedule: Schedule::ExactDue,
        stop: Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &["library.drafts", "library.index"],
        run: |r| Box::pin(compose(r)),
    },
    Job {
        name: "library.matters",
        owner: Owner::Workspace,
        schedule: Schedule::Due,
        stop: Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &["library.matters"],
        run: |r| Box::pin(matters_job(r)),
    },
];
fn next(again: bool) -> Option<Instant> {
    Some(Instant::now() + Duration::from_secs(if again { 0 } else { 30 }))
}
// The workspace fence admits one Core. Foreground and recovery calls
// within it share a short-lived slot per source ticket. No SQL connection
// or mutex is held while the provider runs. Dropping the future releases it.
struct IndexSlot((Uuid, Uuid));
static ACTIVE_INDEX: LazyLock<Mutex<HashSet<(Uuid, Uuid)>>> = LazyLock::new(Mutex::default);
impl IndexSlot {
    fn take(wid: Uuid, ticket: Uuid) -> Option<Self> {
        let key = (wid, ticket);
        ACTIVE_INDEX
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key)
            .then(|| Self(key))
    }
}
impl Drop for IndexSlot {
    fn drop(&mut self) {
        ACTIVE_INDEX
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

async fn process(
    state: &AppState,
    svc: &Services,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    t: &Ticket,
    stop: &tokio_util::sync::CancellationToken,
    background: Option<&Run>,
) -> Result<()> {
    let Some(_slot) = IndexSlot::take(ctx.wid(), t.token) else {
        return Ok(());
    };
    let mut ticket = t.clone();
    let result = process_ticket(state, svc, ctx, fence, &mut ticket, stop, background).await;
    match result {
        Ok(()) | Err(CoreError::StaleFence | CoreError::Forbidden | CoreError::Unauthorized) => {
            result
        }
        Err(err) => {
            // Only the failed step is delayed. A registration that actually
            // committed despite a lost ACK already advanced or removed it.
            let mut tx = state.store()?.write(ctx, fence).await?;
            tx.library_retry(&ticket, now(state)?).await?;
            tx.commit().await?;
            match err {
                CoreError::UnknownEffect => Err(CoreError::Busy),
                other => Err(other),
            }
        }
    }
}

async fn process_ticket(
    state: &AppState,
    svc: &Services,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    t: &mut Ticket,
    stop: &tokio_util::sync::CancellationToken,
    background: Option<&Run>,
) -> Result<()> {
    let store = state.store()?;
    let mut permit = index_db(background).await?;
    let mut tx = store.read(ctx).await?;
    if stop.is_cancelled() || !tx.library_current(t, now(state)?).await? {
        return Ok(());
    }
    let source = tx.library_index_view(&*svc.reader, t).await?;
    drop(tx);
    let Some(source) = source else {
        let mut tx = state.store()?.write(ctx, fence).await?;
        tx.ensure_library_settings().await?;
        let inv = tx.library_index_view(&*svc.memory, t).await?;
        if inv.is_none() {
            tx.library_finish_index(t, None, &[], &[], now(state)?)
                .await?;
        }
        tx.commit().await?;
        return Ok(());
    };
    // A ticket is invalidated by every document or ACL change. Publish the
    // catalog before the first external call, even if the provider is down.
    if let Some((book, page)) = source.document {
        let mut writer = state.store()?.write(ctx, fence).await?;
        writer.ensure_library_settings().await?;
        if !writer.library_current_locked(t).await? {
            return Ok(());
        }
        writer.library_chunks(&page).await?;
        writer
            .library_cache_pages(&book, std::slice::from_ref(&page))
            .await?;
        writer.commit().await?;
    }
    // A foreground ticket can overlap recovery. Reuse every matching
    // position, including other successful batches and imported note pieces.
    let mut before = source.lines.clone();
    store
        .read(ctx)
        .await?
        .library_missing_lines(&t.id, &mut before)
        .await?;
    if before.is_empty() {
        let mut tx = store.write(ctx, fence).await?;
        tx.ensure_library_settings().await?;
        tx.library_finish_index(t, None, &[], &[], now(state)?)
            .await?;
        tx.commit().await?;
        return Ok(());
    }

    let batches = before.chunks(64);
    let count = batches.len();
    for (index, batch) in batches.enumerate() {
        drop(permit);
        let effect = match background {
            Some(run) => run.effect_permit().await?,
            None => None,
        };
        // Recheck the ticket after any wait for the independent provider budget.
        let check = index_db(background).await?;
        let texts = batch.iter().map(|l| l.text.clone()).collect::<Vec<_>>();
        if stop.is_cancelled()
            || !store
                .read(ctx)
                .await?
                .library_current(t, now(state)?)
                .await?
        {
            return Ok(());
        }
        store.validate(ctx, fence).await?;
        if stop.is_cancelled() {
            return Ok(());
        }
        drop(check);
        let vectors = svc.retrieval.embed_index(&texts).await?;
        drop(effect);
        permit = index_db(background).await?;
        let Some(vectors) = vectors else {
            let mut tx = store.write(ctx, fence).await?;
            tx.library_retry(t, now(state)?).await?;
            tx.commit().await?;
            return Ok(());
        };
        // Re-read authorized D27 lines after the wait. The ticket CAS inside
        // registration protects the gap between this read and every retry.
        let mut read = store.read(ctx).await?;
        let current = read.library_index_view(&*svc.reader, t).await?;
        drop(read);
        let stale =
            current.is_none_or(|live| live.version != source.version || live.lines != source.lines);
        let result = EmbeddingResult::new(t, batch, &vectors, now(state)?, index + 1 == count)?;
        if stale {
            // Discard only this retired batch, never its successor.
            store.register_result(ctx, fence, &result.discard()).await?;
            return Ok(());
        }
        store.register_result(ctx, fence, &result).await?;
        t.step += 1;
    }
    Ok(())
}
pub(super) async fn sync_page(
    state: &AppState,
    svc: &Services,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    id: &str,
) -> Result<()> {
    let ticket = state.store()?.read(ctx).await?.library_ticket(id).await?;
    if let Some(ticket) = ticket {
        process(state, svc, ctx, fence, &ticket, &state.shutdown, None).await?
    }
    Ok(())
}
async fn index_db(run: Option<&Run>) -> Result<Option<tokio::sync::OwnedSemaphorePermit>> {
    match run {
        Some(r) => r.db_permit("library.index").await,
        None => Ok(None),
    }
}

async fn index(r: Run) -> Result<Option<Instant>> {
    let permit = r.db_permit("library.index").await?;
    let svc = r.state.service::<Services>()?;
    let store = r.state.store()?;
    let tickets = store
        .read(&r.context)
        .await?
        .library_due(now(&r.state)?)
        .await?;
    drop(permit);
    for t in &tickets {
        if r.stop.is_cancelled() {
            break;
        }
        // Each ticket commits independently. Model latency holds no SQL locks.
        if let Err(e @ (CoreError::StaleFence | CoreError::Forbidden)) =
            process(&r.state, &svc, &r.context, &r.fence, t, &r.stop, Some(&r)).await
        {
            return Err(e);
        }
    }
    // A failed comparison must not prevent unrelated foreground work.
    // Advance one group even when there is a continuous stream of edits.
    let _permit = r.db_permit("library.index").await?;
    let scanning =
        !r.stop.is_cancelled() && store.read(&r.context).await?.library_needs_scan().await?;
    if scanning {
        let mut tx = store.write(&r.context, &r.fence).await?;
        tx.library_scan_missing(&*svc.memory).await?;
        tx.commit().await?;
    }
    Ok(next(scanning || tickets.len() == 16))
}
async fn remind(r: Run) -> Result<Option<Instant>> {
    let svc = r.state.service::<Services>()?;
    let store = r.state.store()?;
    let at = now(&r.state)?;
    let prefs = store
        .read(&r.context)
        .await?
        .library_reminders(&svc.cipher)
        .await?;
    if !prefs.due(at)? && prefs.review_day(at)?.is_none() {
        return Ok(Some(
            Instant::now() + Duration::from_millis(prefs.next_check_ms(at)? as u64),
        ));
    }
    let mut tx = store.write(&r.context, &r.fence).await?;
    let inv = svc.write(&mut tx).await?;
    let mut state = tx.library_reminders(&svc.cipher).await?;
    let bot = string(&state.state["options"]["botId"]).to_owned();
    if !inv.source.bots.iter().any(|v| v["id"] == bot) {
        return Ok(Some(Instant::now() + Duration::from_secs(60)));
    }
    let mut input = svc.publisher.inputs(&mut tx, &state.state, at).await?;
    let s = inv.render(&*svc.memory);
    insights::evaluate(
        &inv,
        &s,
        &mut input,
        &state.state["options"],
        &*svc.memory,
        at,
    );
    let candidates = state.candidates(&s, &input, at);
    let mut changed = false;
    if let Some(day) = state.review_day(at)? {
        let count = |kind: &str| {
            candidates
                .iter()
                .filter(|c| {
                    c["kind"] == "audit"
                        && c["insight"]["kind"] == kind
                        && state.state["marks"][string(&c["key"])].is_null()
                })
                .count()
        };
        svc.publisher
            .review(&mut tx, &day, count("stale"), count("conflict"))
            .await?;
        state.state["reviewedDay"] = json!(day);
        changed = true;
    }
    let mut delivery = state.clone();
    if let Some((source, content)) = delivery.digest(&candidates, input.unread_digest, at)?
        && svc
            .publisher
            .publish(&mut tx, &bot, &source, &content, at)
            .await?
    {
        state = delivery;
        changed = true;
    }
    if changed {
        tx.library_save_reminders(&mut state, &svc.cipher, at)
            .await?;
    }
    tx.commit().await?;
    // A suppressed delivery may become eligible later in this same hour.
    let delay = if state.due(at)? || state.review_day(at)?.is_some() {
        60_000
    } else {
        state.next_check_ms(at)?
    };
    Ok(Some(Instant::now() + Duration::from_millis(delay as u64)))
}
fn delivery(reply: Result<Answer>) -> Result<Answer> {
    match reply {
        Err(CoreError::UnknownEffect) => Ok(Answer::Pending),
        other => other,
    }
}
pub(super) fn chapter_data(c: &shelf::Chapter) -> Value {
    json!({"title":c.title,"sources":c.sources.iter().enumerate().map(|(i,s)|json!({"ref":i+1,"origin":s["origin"],"content":s["content"]})).collect::<Vec<_>>()})
}
/// Resume the exact stage of a draft. Never re-enqueue composition just to
/// reconstruct a review candidate. It is encrypted with the draft ticket.
pub(super) async fn draft_step(
    tx: &mut PgWrite,
    svc: &Services,
    w: &Workers,
    c: &shelf::Chapter,
    stamp: &Value,
    attempt: (uuid::Uuid, i64),
    model_busy: &mut bool,
) -> Result<Option<Option<String>>> {
    let (ticket, at) = attempt;
    // Compose and review may use the same chapter slot. A fallback must
    // claim it in exactly the same way as an initially selected model.
    let available = !*model_busy;
    let mut claim_model = || {
        if !available {
            return Err(CoreError::RateLimited);
        }
        *model_busy = true;
        Ok(())
    };
    let bot = string(&c.material["composeBot"]);
    let mut data = chapter_data(c);
    let (mut saved, mut review) = tx.library_draft_flight(&c.id, ticket).await?;
    if !review.is_empty() {
        data["draft"] = svc.cipher.decrypt_json(&review)?;
        if edition(c, &data["draft"], &*svc.memory).is_none() {
            return Ok(Some(None));
        }
    }
    loop {
        let reviewing = !review.is_empty();
        let purpose = if reviewing {
            "library-review"
        } else {
            "library-compose"
        };
        let instruction = prompts::instruction(purpose, &data);
        let digest = hash(&json!([purpose, bot, stamp, &instruction, &data]).to_string());
        let valid = |v: &Value| {
            if reviewing {
                v["supported"].is_boolean()
            } else {
                edition(c, v, &*svc.memory).is_some()
            }
        };
        let resumed = saved.is_some();
        let mut submitted = !resumed;
        let mut f = saved.take().unwrap_or_else(|| Flight {
            key: digest.clone(),
            started: at,
            external: w.0.organized(&format!("library:{bot}")),
            ..Default::default()
        });
        let req = || Request {
            version: at,
            instruction: &instruction,
            purpose,
            bot,
            data: &data,
            key: &digest,
        };
        let mut answer = if resumed {
            let a = tx.library_receipt(&*w.0, &f).await?;
            if !matches!(a, Answer::Pending) && digest != f.key {
                return Ok(Some(None));
            }
            a
        } else if f.external {
            delivery(w.0.inbox(tx, req()).await)?
        } else {
            claim_model()?;
            delivery(w.0.model(tx, req()).await)?
        };
        if matches!(answer, Answer::Dropped) {
            tx.library_drop_draft(&c.id, ticket, at).await?;
            return Ok(None);
        }
        if f.external
            && matches!(&answer,Answer::Ready(v) if !valid(v) || reviewing && v["supported"]!=true)
        {
            tx.library_rejected(&f, if reviewing { "review" } else { "compose" }, at)
                .await?;
            tx.library_reject_draft(&c.id, ticket).await?;
            return Ok(None);
        }
        if f.external && matches!(answer, Answer::Failed | Answer::Unavailable) {
            f.external = false;
            f.started = at;
            f.polls = 0;
            submitted = true;
            claim_model()?;
            answer = delivery(w.0.model(tx, req()).await)?;
        }
        match answer {
            Answer::Pending => {
                if submitted {
                    super::sources::bind(
                        tx,
                        &mut f,
                        bot,
                        &instruction,
                        &data,
                        dependencies(c, bot),
                    )
                    .await?;
                }
                f.defer(at);
                tx.library_wait_draft(&c.id, ticket, &f, &review).await?;
                return Ok(None);
            }
            Answer::Ready(v) if valid(&v) && !reviewing => {
                review = svc.cipher.encrypt_json(&v)?;
                data["draft"] = v;
            }
            Answer::Ready(v) if reviewing && v["supported"] == true => {
                return Ok(Some(Some(review)));
            }
            _ => return Ok(Some(None)),
        }
    }
}
async fn compose(r: Run) -> Result<Option<Instant>> {
    let next = compose_pass(r).await?;
    Ok(next.or_else(|| Some(Instant::now() + Duration::from_secs(60))))
}

async fn compose_pass(r: Run) -> Result<Option<Instant>> {
    let svc = r.state.service::<Services>()?;
    let store = r.state.store()?;
    let mut read = store.read(&r.context).await?;
    if !read.library_compose_enabled().await? {
        return Ok(Some(Instant::now() + Duration::from_secs(900)));
    }
    let revision = read.library_job_revision().await?;
    // Topic evidence is not part of the header-only catalog. Acquire it
    // before the short write and keep no unrelated document in the plan.
    let mut source = svc.reader.snapshot(&mut read).await?;
    // Wiki chapters have one source each and cannot be composed. Only
    // multi-source legacy decision documents and topics need material.
    source.documents.retain(|doc| {
        doc.book_id.is_none() && doc.page.source["generatedBy"] == "nexagent-decisions"
    });
    let inv = read.library_inventory(source, &svc.cipher).await?;
    if !inv.compose || !inv.source.enabled {
        return Ok(None);
    }
    let w = r.state.service::<Workers>()?;
    let s = inv.render(&*svc.memory);
    let inputs = s
        .chapters
        .iter()
        .filter(|c| eligible(c, &*svc.memory))
        .map(|c| (&c.id, dependencies(c, string(&c.material["composeBot"]))))
        .collect::<HashMap<_, _>>();
    let keys = inputs.values().flatten().cloned().collect::<Vec<_>>();
    if keys.is_empty() {
        return Ok(None);
    }
    let prior = read.library_dependency_versions(&keys).await?;
    drop(read);
    let mut tx = store.write(&r.context, &r.fence).await?;
    tx.ensure_library_settings().await?;
    if tx.library_job_revision().await? != revision || !tx.library_idle().await? {
        return Ok(None);
    }
    let live = svc.memory.catalog(&mut tx).await?;
    if !same_owner(&inv.source, &live) || !tx.library_compose_current(inv.settings_version).await? {
        return Ok(None);
    }
    let versions = tx.library_dependency_versions(&keys).await?;
    let at = now(&r.state)?;
    let mut per_bot = HashMap::new();
    let mut model_busy = false;
    let lane = hash("library.drafts");
    let after = tx.library_batch_after(&lane, at).await?.unwrap_or_default();
    let mut chapters = s
        .chapters
        .iter()
        .filter(|c| eligible(c, &*svc.memory))
        .collect::<Vec<_>>();
    chapters.sort_by_key(|c| &c.id);
    let split = chapters.partition_point(|c| c.id <= after);
    chapters.rotate_left(split);
    let mut last = after.as_str();
    let mut used_keys: HashSet<String> = HashSet::new();
    for c in chapters {
        if r.stop.is_cancelled() || tx.batch_full() {
            break;
        }
        let chapter_keys = &inputs[&c.id];
        if chapter_keys
            .iter()
            .any(|key| prior.get(key) != versions.get(key))
        {
            last = &c.id;
            continue;
        }
        let bot = string(&c.material["composeBot"]);
        let organized = w.0.organized(&format!("library:{bot}"));
        let count = per_bot.entry(bot).or_insert(0);
        if organized && *count >= 8 || !organized && model_busy {
            break;
        }
        let data = json!({"title":c.title,"sources":c.sources.iter().enumerate().map(|(i,s)|json!({"ref":i+1,"origin":s["origin"],"content":s["content"]})).collect::<Vec<_>>()});
        if prompts::tokens(&data.to_string()) > w.0.window(bot).min(5000) {
            last = &c.id;
            continue;
        }
        tx.begin_item().await?;
        let result: Result<bool> = async {
            if !tx
                .library_compose_sources_live(chapter_keys, &prior)
                .await?
            {
                return Ok(false);
            }
            let Some((n, ticket)) = tx
                .library_draft_guarded(c, bot, at, inv.settings_version, revision.1)
                .await?
            else {
                return Ok(false);
            };
            let stamp = json!([
                ticket,
                inv.settings_version,
                c.fingerprint,
                c.material["version"],
                c.material["settingsVersion"],
                n
            ]);
            if let Some(value) =
                draft_step(&mut tx, &svc, &w, c, &stamp, (ticket, at), &mut model_busy).await?
                && !tx
                    .library_apply_edition(
                        c,
                        n,
                        ticket,
                        value,
                        at,
                        Some((inv.settings_version, revision.1)),
                    )
                    .await?
            {
                return Err(CoreError::Conflict);
            }
            Ok(true)
        }
        .await;
        match tx.end_item(result).await? {
            Ok(attempted) => {
                if attempted {
                    *count += 1;
                    used_keys.extend(chapter_keys.iter().cloned());
                }
            }
            // The unclaimed ticket and any provisional changes roll back.
            // Resume at this chapter on the next turn.
            Err(CoreError::RateLimited) => break,
            Err(CoreError::Conflict) => return Ok(None),
            Err(CoreError::Busy | CoreError::Timeout) => {}
            Err(error) => return Err(error),
        }
        last = &c.id;
    }
    if last != after {
        tx.library_batch_mark(&lane, &after, last, 0).await?;
    }
    if used_keys.is_empty() && last == after {
        return Ok(None);
    }
    let used = used_keys.into_iter().collect::<Vec<_>>();
    let final_live = svc.memory.catalog(&mut tx).await?;
    if !same_owner(&inv.source, &final_live)
        || !tx
            .library_verify_compose(inv.settings_version, revision, &used, &prior)
            .await?
    {
        return Ok(None);
    }
    match tx.commit().await {
        Ok(_) | Err(CoreError::Conflict) => Ok(None),
        Err(error) => Err(error),
    }
}

/// New delivery and lookup are separate operations. Request data is never
/// reconstructed for a pending receipt. Only definitive failure can switch
/// an external request to the model lane.
pub(super) async fn dispatch(
    tx: &mut PgWrite,
    w: &Workers,
    bot: &str,
    data: &Value,
    stamp: &Value,
    f: &mut Flight,
) -> Result<Answer> {
    let purpose = "nexagent-matters";
    let instruction = prompts::instruction(purpose, data);
    f.key = hash(&json!([purpose, bot, stamp, &instruction, data]).to_string());
    let request = || Request {
        version: f.started,
        instruction: &instruction,
        purpose,
        bot,
        data,
        key: &f.key,
    };
    if f.external {
        match delivery(w.0.inbox(tx, request()).await)? {
            Answer::Failed | Answer::Unavailable => f.external = false,
            Answer::Pending => {
                super::sources::bind(tx, f, bot, &instruction, data, vec![]).await?;
                return Ok(Answer::Pending);
            }
            other => return Ok(other),
        }
    }
    let answer = delivery(w.0.model(tx, request()).await)?;
    if matches!(answer, Answer::Pending) {
        super::sources::bind(tx, f, bot, &instruction, data, vec![]).await?;
    }
    Ok(answer)
}
pub(super) async fn poll(tx: &mut PgWrite, w: &Workers, flight: &mut Flight) -> Result<Answer> {
    let reply = tx.library_receipt(&*w.0, flight).await?;
    flight.unknown = false;
    flight.next_at = 0;
    Ok(reply)
}

pub(super) enum Outcome {
    Idle,
    Waiting(usize),
    Applied(usize),
    More,
}

fn matters_next(again: bool) -> Option<Instant> {
    // A full budget can also mean no row was writable. Never spin.
    Some(Instant::now() + Duration::from_secs(if again { 5 } else { 30 }))
}

pub(super) fn same_owner(plan: &Snapshot, live: &Snapshot) -> bool {
    live.workspace == plan.workspace
        && live.owner_user_id == plan.owner_user_id
        && live.enabled == plan.enabled
        && !live.finance_session
}

#[derive(Default)]
struct Preparation {
    changed: HashSet<String>,
    loose: Option<(String, HashSet<String>)>,
    request: Option<(String, Batch)>,
}

async fn matters_job(r: Run) -> Result<Option<Instant>> {
    let svc = r.state.service::<Services>()?;
    let store = r.state.store()?;
    let mut read = store.read(&r.context).await?;
    let revision = read.library_job_revision().await?;
    let inv = read.library_projects(&*svc.reader).await?;
    drop(read);
    matters_write(r, revision, inv).await
}
pub(super) async fn matters_write(
    r: Run,
    revision: (uuid::Uuid, i64),
    mut inv: Inventory,
) -> Result<Option<Instant>> {
    let mut prep = Preparation::default();
    let next = matters_pass(&r, revision, &mut inv, &mut prep).await?;
    let Some((stamp, batch)) = prep.request.take() else {
        return Ok(next);
    };
    // No writer is held across the lexical searches. The second pass reads
    // D25 again and must see the identical sanitized turns and folder.
    let svc = r.state.service::<Services>()?;
    let mut read = r.state.store()?.read(&r.context).await?;
    if read.library_job_revision().await? != revision {
        return Ok(matters_next(true));
    }
    let mut fresh = read.library_projects(&*svc.reader).await?;
    let ids = loose_candidates(&mut read, &svc, &mut fresh, &batch).await?;
    drop(read);
    prep.loose = Some((stamp, ids));
    matters_pass(&r, revision, &mut fresh, &mut prep).await
}
async fn matters_pass(
    r: &Run,
    revision: (uuid::Uuid, i64),
    inv: &mut Inventory,
    prep: &mut Preparation,
) -> Result<Option<Instant>> {
    let store = r.state.store()?;
    let svc = r.state.service::<Services>()?;
    let w = r.state.service::<Workers>()?;
    if r.stop.is_cancelled() {
        return Ok(None);
    }
    let at = now(&r.state)?;
    let mut tx = store.write(&r.context, &r.fence).await?;
    tx.ensure_library_settings().await?;
    let live = svc.memory.catalog(&mut tx).await?;
    if !live.enabled {
        tx.library_discard_prepared().await?;
        let again = tx.library_gc(at).await?;
        tx.commit().await?;
        return Ok(matters_next(again));
    }
    if tx.library_job_revision().await? != revision
        || !same_owner(&inv.source, &live)
        || !tx.library_project_context_current(inv, &live).await?
    {
        return Ok(matters_next(true));
    }
    prep.changed = tx.library_changed_projects(inv, &live).await?;
    if prep.loose.is_some() && !prep.changed.is_empty() {
        return Ok(matters_next(true));
    }
    inv.source.retired_pages = live.retired_pages;
    inv.retired_loose.clear();
    tx.library_retired_names(inv).await?;
    let mut again = tx.library_gc(at).await?;
    if tx.batch_full()
        || (prep.changed.is_empty()
            && inv.source.folder_targets == live.folder_targets
            && super::regroup::regroup(&mut tx, &svc, &w, inv, at).await?)
        || tx.batch_full()
    {
        tx.commit().await?;
        return Ok(matters_next(true));
    }
    let organized = w.0.organized("matters");
    let mut after = String::new();
    let mut scanned = Vec::new();
    let mut active = Vec::new();
    let mut complete = true;
    loop {
        if tx.batch_full() || r.stop.is_cancelled() {
            again = true;
            complete = false;
            break;
        }
        let folders = w.0.folders(&mut tx, &after, 32).await?;
        if folders.is_empty() {
            break;
        }
        let last = folders.last().unwrap().0.clone();
        if last <= after || folders.len() > 32 {
            return Err(CoreError::Invalid);
        }
        after = last;
        active.extend(folders.iter().map(|(key, _)| key.clone()));
        let len = folders.len();
        scanned.push(folders);
        if len < 32 {
            break;
        }
    }

    if !active.is_empty() && !tx.batch_full() && !r.stop.is_cancelled() {
        let recovery = tx
            .library_recover_unknown_matters(&active, at, UNKNOWN_RECOVERY_BATCH)
            .await?;
        if recovery.more {
            again = true;
        }
    }

    let mut queue = vec![];
    for folders in &scanned {
        if tx.batch_full() || r.stop.is_cancelled() {
            again = true;
            complete = false;
            break;
        }
        queue.extend(
            tx.library_folders(folders, &inv.source.legacy_cursor, at)
                .await?,
        );
    }

    if complete && !tx.batch_full() && !r.stop.is_cancelled() {
        again |= tx.library_release_missing_folders(&active).await?;
    }
    let (lanes, serial) = work::lanes(queue, &inv.source, organized);
    let n = lanes.len();
    let mut budget = WRITE_BATCH;
    'jobs: for (i, lane) in lanes.into_iter().chain([serial]).enumerate() {
        'lane: for mut c in lane {
            if c.waiting {
                if i < n {
                    break 'lane;
                }
                continue;
            }
            for pass in 0..3 {
                if tx.batch_full() {
                    again = true;
                    break 'jobs;
                }
                if r.stop.is_cancelled() {
                    break 'jobs;
                }
                if inv.source.folder_targets.get(&c.key) != live.folder_targets.get(&c.key) {
                    again = true;
                    break;
                }
                match organize(&mut tx, &svc, &w, inv, &c, (at, budget), prep).await? {
                    Outcome::Idle => break,
                    Outcome::Waiting(attempted) => {
                        budget -= attempted;
                        if tx.batch_full() || budget == 0 {
                            again = true;
                            break 'jobs;
                        }
                        // Preserve ordering within a single project. Other
                        // folders in the serial scan are independent.
                        if i < n {
                            break 'lane;
                        }
                        break;
                    }
                    Outcome::More => {
                        again = true;
                        break 'jobs;
                    }
                    Outcome::Applied(n) => {
                        budget -= n;
                        if budget == 0 {
                            again = true;
                            break 'jobs;
                        }
                        if pass == 2 {
                            again = true;
                            break;
                        }
                        let Some(next) = tx
                            .library_folders(
                                &[(c.key.clone(), c.bot.clone())],
                                &inv.source.legacy_cursor,
                                at,
                            )
                            .await?
                            .pop()
                        else {
                            break;
                        };
                        c = next;
                    }
                }
            }
        }
    }
    tx.commit().await?;
    Ok(matters_next(again))
}

/// Use D27's authorized lexical ranking to avoid materializing every
/// project's bodies for a turn with no repository. Only the three best
/// candidates per turn can participate in the existing round-robin.
async fn loose_candidates(
    tx: &mut PgRead,
    svc: &Services,
    inv: &mut Inventory,
    batch: &Batch,
) -> Result<std::collections::HashSet<String>> {
    let allowed = inv
        .books
        .iter()
        .filter(|b| projects::visible(inv, b))
        .flat_map(|b| &b.pages)
        .filter(|p| p.matter.is_some())
        .map(|p| p.id.clone())
        .collect::<Vec<_>>();
    let mut ids = std::collections::HashSet::new();
    if allowed.is_empty() {
        return Ok(ids);
    }
    for turn in &batch.turns {
        let query = prompts::turn_query(turn);
        ids.extend(
            svc.reader
                .lexical_pages(tx, &query, &allowed)
                .await?
                .into_iter()
                .take(3),
        );
    }
    for book in &mut inv.books {
        let Some(project) = book.project_key.as_ref() else {
            continue;
        };
        if !inv.unloaded_projects.contains(project) {
            continue;
        }
        for i in 0..book.pages.len() {
            if ids.contains(&book.pages[i].id) {
                tx.library_load_pages(&*svc.reader, book, i..i + 1).await?;
            }
        }
    }
    Ok(ids)
}

pub(super) fn source_hash(bot: &str, batch: &Batch) -> String {
    hash(&json!([bot, batch.project, batch.turns]).to_string())
}

pub(super) fn project_names(fresh: &Inventory, svc: &Services) -> Vec<String> {
    fresh
        .books
        .iter()
        .filter(|b| projects::visible(fresh, b))
        .map(projects::name)
        .chain(
            fresh
                .source
                .repositories
                .iter()
                .take(40)
                .map(String::as_str),
        )
        .filter(|s| *s != "日常" && !svc.memory.looks_secret(s) && !svc.memory.permission_memory(s))
        .take(60)
        .map(String::from)
        .collect()
}
async fn organize(
    tx: &mut PgWrite,
    svc: &Services,
    w: &Workers,
    fresh: &mut Inventory,
    c: &Cursor,
    (at, budget): (i64, usize),
    prep: &mut Preparation,
) -> Result<Outcome> {
    let mut flight = c.flight.clone().unwrap_or_default();
    let mut reply = None;
    if flight.prepared {
        return super::sources::resume(tx, svc, w, fresh, c, flight, (at, &prep.changed)).await;
    }
    if c.flight.is_some() {
        let was_unknown = flight.unknown;
        let answer = poll(tx, w, &mut flight).await?;
        if matches!(answer, Answer::Pending) {
            if was_unknown {
                flight.park();
            } else {
                flight.defer(at);
            }
            tx.library_save_flight(Some(&c.key), &flight).await?;
            return Ok(Outcome::Waiting(0));
        }
        if matches!(answer, Answer::Dropped) {
            tx.library_drop_flight(&c.key, &flight, at).await?;
            return Ok(Outcome::Idle);
        }
        reply = Some(answer);
    }
    let bounded = Cursor {
        retry: if reply.is_some() {
            flight.end.clone()
        } else {
            c.retry.clone()
        },
        ..c.clone()
    };
    let Some(mut batch) = w.0.turns(tx, &bounded).await? else {
        if reply.is_some() {
            tx.library_progress(c, flight.end, at, false, Some("整理来源已撤回".into()))
                .await?;
        }
        return Ok(Outcome::Idle);
    };
    if reply.is_some() {
        batch.turns.retain(|t| {
            (shelf::number(&t["at"]), string(&t["turnId"])) <= (flight.end.0, flight.end.1.as_str())
        });
        if batch.turns.is_empty()
            || batch.end(&bounded)? != flight.end
            || source_hash(&c.bot, &batch) != flight.source_hash
        {
            tx.library_progress(c, flight.end, at, false, Some("整理来源已变化".into()))
                .await?;
            return Ok(Outcome::Idle);
        }
    }
    batch.end(c)?;
    if prep.changed.contains(&batch.project)
        || (batch.project.is_empty() && !prep.changed.is_empty())
    {
        return Ok(Outcome::More);
    }
    let fallback =
        flight.external && flight.result_hash.is_empty() && matches!(reply, Some(Answer::Failed));
    let result = if let Some(answer) = reply.filter(|_| !fallback) {
        answer
    } else {
        let loose = batch.project.is_empty();
        let candidates = if loose {
            let stamp = hash(
                &json!([
                    c.key,
                    c.covered,
                    c.retry,
                    c.failures,
                    source_hash(&c.bot, &batch)
                ])
                .to_string(),
            );
            let Some((prior, ids)) = &prep.loose else {
                prep.request = Some((stamp, batch));
                return Ok(Outcome::More);
            };
            if &stamp != prior
                || fresh.books.iter().any(|b| {
                    b.project_key
                        .as_ref()
                        .is_some_and(|k| prep.changed.contains(k))
                        && b.pages.iter().any(|p| ids.contains(&p.id))
                })
            {
                return Ok(Outcome::More);
            }
            Some(ids)
        } else {
            tx.library_load_project(&*svc.memory, fresh, &batch.project)
                .await?;
            None
        };
        let all = fresh
            .books
            .iter()
            .filter(|b| {
                projects::visible(fresh, b)
                    && (loose || b.project_key.as_deref() == Some(&batch.project))
            })
            .flat_map(|b| &b.pages)
            .filter(|p| {
                p.matter.is_some() && candidates.as_ref().is_none_or(|ids| ids.contains(&p.id))
            })
            .collect::<Vec<_>>();
        let mut related = prompts::related(&all, &batch.turns, &*svc.retrieval);
        if loose {
            let mut seen = std::collections::HashSet::new();
            related.retain(|p| seen.insert(&p.slug));
        }
        let pages = if loose { &related } else { &all };
        let names = loose.then(|| project_names(fresh, svc));
        let input_window = w.0.window(&c.bot);
        let Some(data) = prompts::model_input(
            &batch.turns,
            pages,
            &related,
            &*svc.memory,
            names,
            input_window,
        ) else {
            return Ok(Outcome::Idle);
        };
        batch.turns.truncate(array(&data["turns"]).len());
        let end = batch.end(c)?;
        let mut stamp = json!([
            c.key,
            c.covered,
            c.failures,
            end,
            batch.project,
            batch.turns.iter().map(|v| &v["ref"]).collect::<Vec<_>>(),
            pages.iter().map(|p| (&p.id, p.version)).collect::<Vec<_>>()
        ]);
        // Preserve current keys for every ordinary attempt.
        if c.recoveries > 0 {
            stamp
                .as_array_mut()
                .ok_or(CoreError::Internal)?
                .push(json!(c.recoveries));
        }

        let shown = array(&data["index"])
            .iter()
            .chain(array(&data["details"]))
            .map(|v| string(&v["slug"]))
            .collect::<std::collections::HashSet<_>>();
        let bindings = fresh
            .books
            .iter()
            .filter_map(|b| b.project_key.as_deref().map(|k| (b, k)))
            .flat_map(|(b, k)| b.pages.iter().map(move |p| (p.id.as_str(), k)))
            .collect::<HashMap<_, _>>();
        flight = Flight {
            external: !fallback && w.0.organized("matters"),
            input_window: Some(input_window),
            started: at,
            end,
            source_hash: source_hash(&c.bot, &batch),
            turn_ids: batch
                .turns
                .iter()
                .map(|t| string(&t["turnId"]).to_owned())
                .collect(),
            turn_refs: batch
                .turns
                .iter()
                .map(|t| string(&t["ref"]).to_owned())
                .collect(),
            detail_ids: array(&data["details"])
                .iter()
                .filter_map(|v| {
                    pages
                        .iter()
                        .find(|p| v["slug"] == p.slug)
                        .map(|p| p.id.clone())
                })
                .collect(),
            pages: pages
                .iter()
                .filter(|p| shown.contains(p.slug.as_str()))
                .map(|p| {
                    PageRef::new(
                        p,
                        bindings[p.id.as_str()],
                        array(&data["details"]).iter().any(|v| v["slug"] == p.slug),
                    )
                })
                .collect(),
            ..Default::default()
        };
        dispatch(tx, w, &c.bot, &data, &stamp, &mut flight).await?
    };
    match result {
        Answer::Pending => {
            flight.defer(at);
            tx.library_save_flight(Some(&c.key), &flight).await?;
            Ok(Outcome::Waiting(0))
        }
        Answer::Ready(v) if v["pages"].is_array() => {
            let changes = array(&v["pages"]);

            let digest = hash(&v.to_string());
            if !flight.result_hash.is_empty() && flight.result_hash != digest
                || flight.offset > changes.len()
            {
                flight.park();
                tx.library_save_flight(Some(&c.key), &flight).await?;
                return Ok(Outcome::Waiting(0));
            }
            tx.library_load_project(&*svc.memory, fresh, &batch.project)
                .await?;
            let refs = flight
                .pages
                .iter()
                .map(|r| (r.id.as_str(), r))
                .collect::<HashMap<_, _>>();
            let mut available = HashMap::new();
            let positions = flight.positions(changes.len(), budget)?;
            let selected = positions.iter().map(|&i| &changes[i]).collect::<Vec<_>>();
            let wanted = selected
                .iter()
                .map(|v| slug(string(&v["slug"]), "item"))
                .collect::<std::collections::HashSet<_>>();
            if batch.project.is_empty() {
                let keys = fresh
                    .books
                    .iter()
                    .filter(|b| projects::visible(fresh, b))
                    .filter(|b| {
                        b.pages
                            .iter()
                            .any(|p| wanted.contains(&p.slug) && refs.contains_key(p.id.as_str()))
                    })
                    .filter_map(|b| b.project_key.clone())
                    .collect::<Vec<_>>();
                for key in keys {
                    tx.library_load_project(&*svc.memory, fresh, &key).await?;
                }
            }
            for b in fresh.books.iter().filter(|b| projects::visible(fresh, b)) {
                let key = b.project_key.as_deref().unwrap();
                for p in b
                    .pages
                    .iter()
                    .filter(|p| p.matter.is_some() && wanted.contains(&p.slug))
                {
                    let Some(r) = refs.get(p.id.as_str()).filter(|r| r.matches(p, key)) else {
                        continue;
                    };
                    available.insert(p.slug.clone(), (p.clone(), r.numbered));
                }
            }
            let outcomes = tx
                .library_apply_matters(&*svc.memory, fresh, &batch, &available, &selected, at)
                .await?;
            let attempted = outcomes.len();
            for (i, outcome) in positions.into_iter().zip(outcomes) {
                flight.visited(i, outcome == PageOutcome::Deferred)?;
                if outcome == PageOutcome::Rejected {
                    let err = format!("第{}页校验或版本冲突", i + 1);
                    flight.errors = Some(match flight.errors {
                        Some(prev) => format!("{prev}，{err}"),
                        None => err,
                    });
                }
            }
            flight.confirm(at);
            flight.result_hash = digest;
            if flight.offset < changes.len() {
                tx.library_save_flight(Some(&c.key), &flight).await?;
                return Ok(Outcome::More);
            }
            if !flight.retry_pages.is_empty() {
                flight.retry_later(at);
                tx.library_save_flight(Some(&c.key), &flight).await?;
                return Ok(Outcome::Waiting(attempted));
            }
            tx.library_progress(c, flight.end, at, false, flight.errors)
                .await?;
            Ok(Outcome::Applied(attempted))
        }
        _ if !flight.result_hash.is_empty() => {
            // A missing receipt cannot authorize a second dispatch of pages
            // already committed. Keep the original key for reconciliation.
            flight.park();
            tx.library_save_flight(Some(&c.key), &flight).await?;
            Ok(Outcome::Waiting(0))
        }
        Answer::Ready(_) if flight.external => {
            tx.library_rejected(&flight, "matters", at).await?;
            tx.library_progress(c, flight.end, at, false, Some("助手整理结果无效".into()))
                .await?;
            Ok(Outcome::Idle)
        }
        Answer::Dropped => {
            tx.library_drop_flight(&c.key, &flight, at).await?;
            Ok(Outcome::Idle)
        }
        _ => {
            tx.library_progress(c, flight.end, at, true, None).await?;
            Ok(Outcome::Idle)
        }
    }
}

#[cfg(test)]
#[path = "unknown_recovery_tests.rs"]
mod unknown_recovery_tests;
