use super::*;
use crate::http::jobs::{Job, Owner, Run, Schedule, Stop};
use core_domain::domains::library::work::*;
use core_store::domains::library::Ticket;
use tokio::time::Instant;
pub struct Workers(pub Box<dyn Organizer<PgWrite>>);
pub const JOBS: &[Job] = &[
    Job {
        name: "library.index",
        owner: Owner::Workspace,
        schedule: Schedule::Due,
        stop: Stop::Cancel,
        run: |r| Box::pin(index(r)),
    },
    Job {
        name: "library.reminders",
        owner: Owner::Workspace,
        schedule: Schedule::Every(Duration::from_secs(60)),
        stop: Stop::Cancel,
        run: |r| Box::pin(remind(r)),
    },
    Job {
        name: "library.drafts",
        owner: Owner::Workspace,
        schedule: Schedule::Every(Duration::from_secs(60)),
        stop: Stop::Cancel,
        run: |r| Box::pin(compose(r)),
    },
    Job {
        name: "library.matters",
        owner: Owner::Workspace,
        schedule: Schedule::Due,
        stop: Stop::Cancel,
        run: |r| Box::pin(matters_job(r)),
    },
];
fn next(again: bool) -> Option<Instant> {
    Some(Instant::now() + Duration::from_secs(if again { 0 } else { 30 }))
}
fn input<'a>(
    inv: &'a Inventory,
    t: &Ticket,
    policy: &dyn Policy,
) -> Option<(Option<&'a Page>, Vec<Line>)> {
    if t.kind == "note" {
        let n = inv
            .source
            .notes
            .iter()
            .find(|n| n["id"] == t.id && n["sensitivity"] == "normal")?;
        return Some((
            None,
            lines(
                string(&n["title"]),
                string(&n["content"]).lines().next().unwrap_or_default(),
                array(&n["aliases"]),
                None,
                policy,
            ),
        ));
    }
    let p = inv
        .books
        .iter()
        .flat_map(|b| &b.pages)
        .find(|p| p.id == t.id)?;
    Some((
        Some(p),
        lines(
            &p.title,
            &p.summary,
            array(&p.matter.as_ref().unwrap_or(&Value::Null)["aliases"]),
            Some(&p.content),
            policy,
        ),
    ))
}
async fn process(
    state: &AppState,
    svc: &Services,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    t: &Ticket,
) -> Result<()> {
    let mut tx = state.store()?.read(ctx).await?;
    if !tx.library_current(t).await? {
        return Ok(());
    }
    let source = svc.read(&mut tx).await?;
    drop(tx);
    let Some((_, before)) = input(&source, t, &*svc.reader) else {
        let mut tx = state.store()?.write(ctx, fence).await?;
        let inv = svc.write(&mut tx).await?;
        if input(&inv, t, &*svc.memory).is_none() {
            tx.library_finish_index(t, None, &[], &[], now(state)?)
                .await?;
        }
        tx.commit().await?;
        return Ok(());
    };
    let mut vectors = vec![];
    for (index, batch) in before.chunks(64).enumerate() {
        if index != 0 {
            // Another update can retire this ticket between embedding calls.
            let mut tx = state.store()?.read(ctx).await?;
            if !tx.library_current(t).await? {
                return Ok(());
            }
            let current = svc.read(&mut tx).await?;
            if input(&current, t, &*svc.reader).is_none_or(|(_, lines)| lines != before) {
                return Ok(());
            }
        }
        let texts = batch.iter().map(|l| l.text.clone()).collect::<Vec<_>>();
        let Some(mut data) = svc.retrieval.embed(&texts).await? else {
            vectors.clear();
            break;
        };
        if data.len() != batch.len() || data.iter().any(|v| !v.valid()) {
            return Err(CoreError::Invalid);
        }
        vectors.append(&mut data)
    }
    let mut tx = state.store()?.write(ctx, fence).await?;
    let inv = svc.write(&mut tx).await?;
    if let Some((page, latest)) = input(&inv, t, &*svc.memory)
        && latest == before
    {
        tx.library_finish_index(t, page, &latest, &vectors, now(state)?)
            .await?;
    } else {
        tx.library_retry(t, now(state)?).await?
    }
    tx.commit().await?;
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
        process(state, svc, ctx, fence, &ticket).await?
    }
    Ok(())
}
async fn index(r: Run) -> Result<Option<Instant>> {
    let svc = r.state.service::<Services>()?;
    let store = r.state.store()?;
    let tickets = store
        .read(&r.context)
        .await?
        .library_due(now(&r.state)?)
        .await?;
    for t in &tickets {
        if r.stop.is_cancelled() {
            break;
        }
        // Each ticket commits independently. Model latency holds no SQL locks.
        if let Err(e) = process(&r.state, &svc, &r.context, &r.fence, t).await {
            if matches!(e, CoreError::StaleFence | CoreError::Forbidden) {
                return Err(e);
            }
            let mut tx = store.write(&r.context, &r.fence).await?;
            tx.library_retry(t, now(&r.state)?).await?;
            tx.commit().await?;
        }
    }
    Ok(next(tickets.len() == 16))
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
        return Ok(None);
    }
    let mut tx = store.write(&r.context, &r.fence).await?;
    let inv = svc.write(&mut tx).await?;
    let mut state = tx.library_reminders(&svc.cipher).await?;
    let bot = string(&state.state["options"]["botId"]).to_owned();
    if !inv.source.bots.iter().any(|v| v["id"] == bot) {
        return Ok(None);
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
    }
    if let Some((source, content)) = state.digest(&candidates, input.unread_digest, at)?
        && svc
            .publisher
            .publish(&mut tx, &bot, &source, &content, at)
            .await?
    {
        tx.library_save_reminders(&mut state, &svc.cipher, at)
            .await?;
    }
    tx.commit().await?;
    Ok(None)
}
async fn answer(
    tx: &mut PgWrite,
    w: &Workers,
    bot: &str,
    purpose: &'static str,
    data: &Value,
    stamp: &Value,
    valid: impl Fn(&Value) -> bool,
) -> Result<Answer> {
    let key = hash(&json!([purpose, bot, stamp, data]).to_string());
    let request = || Request {
        purpose,
        bot,
        data,
        key: &key,
    };
    match w.0.inbox(tx, request()).await? {
        Answer::Pending => return Ok(Answer::Pending),
        Answer::Ready(v) if valid(&v) => return Ok(Answer::Ready(v)),
        _ => {}
    }
    w.0.model(tx, request()).await
}
async fn compose(r: Run) -> Result<Option<Instant>> {
    let svc = r.state.service::<Services>()?;
    let store = r.state.store()?;
    let mut tx = store.write(&r.context, &r.fence).await?;
    let inv = svc.write(&mut tx).await?;
    if !inv.compose || !inv.source.enabled || !tx.library_idle().await? {
        return Ok(None);
    }
    let w = r.state.service::<Workers>()?;
    let at = now(&r.state)?;
    let s = inv.render(&*svc.memory);
    for c in s.chapters.iter().filter(|c| eligible(c, &*svc.memory)) {
        let bot = string(&c.material["composeBot"]);
        let Some((n, ticket)) = tx.library_draft(c, bot, at).await? else {
            continue;
        };
        let mut data = json!({"title":c.title,"sources":c.sources.iter().enumerate().map(|(i,s)|json!({"ref":i+1,"origin":s["origin"],"content":s["content"]})).collect::<Vec<_>>()});
        let stamp = json!([
            ticket,
            inv.settings_version,
            c.fingerprint,
            c.material["version"],
            c.material["settingsVersion"],
            n
        ]);
        let valid = |v: &Value| edition(c, v, &*svc.memory).is_some();
        let result = answer(&mut tx, &w, bot, "library-compose", &data, &stamp, valid).await?;
        let value = match result {
            Answer::Ready(draft) if valid(&draft) => {
                data["draft"] = draft;
                match answer(&mut tx, &w, bot, "library-review", &data, &stamp, |v| {
                    v["supported"].is_boolean()
                })
                .await?
                {
                    Answer::Pending | Answer::Unavailable => break,
                    Answer::Ready(v) if v["supported"] == true => {
                        Some(svc.cipher.encrypt_json(&data["draft"])?)
                    }
                    _ => None,
                }
            }
            Answer::Pending | Answer::Unavailable => break,
            _ => None,
        };
        tx.library_edition(c, n, ticket, value, at).await?;
        break;
    }
    tx.commit().await?;
    Ok(None)
}
async fn matters_job(r: Run) -> Result<Option<Instant>> {
    let svc = r.state.service::<Services>()?;
    let store = r.state.store()?;
    let w = r.state.service::<Workers>()?;
    let at = now(&r.state)?;
    let mut tx = store.write(&r.context, &r.fence).await?;
    let inv = svc.write(&mut tx).await?;
    let mut again = tx.library_gc(at).await?;
    if !inv.source.enabled {
        tx.commit().await?;
        return Ok(next(again));
    }
    if regroup(&mut tx, &svc, &w, &inv, at).await? {
        tx.commit().await?;
        return Ok(next(true));
    }
    let mut after = String::new();
    'folders: loop {
        let folders = w.0.folders(&mut tx, &after, 32).await?;
        if folders.is_empty() {
            break;
        }
        let last = folders.last().unwrap().0.clone();
        if last <= after {
            return Err(CoreError::Invalid);
        }
        after = last;
        for c in tx
            .library_folders(&folders, &inv.source.legacy_cursor, at)
            .await?
        {
            let Some(batch) = w.0.turns(&mut tx, &c).await? else {
                continue;
            };
            let end = batch.end(&c)?;
            let pages = inv
                .books
                .iter()
                .filter(|b| b.project_key.as_deref() == Some(&batch.project))
                .flat_map(|b| &b.pages)
                .filter(|p| p.matter.is_some())
                .collect::<Vec<_>>();
            let shown=pages.iter().filter(|p|!svc.memory.looks_secret(&p.content)&&!p.content.lines().any(|l|svc.memory.permission_memory(l))).map(|p|json!({"slug":p.slug,"version":p.version,"title":p.title,"conclusion":p.summary,"lines":p.content.lines().enumerate().map(|(i,l)|format!("L{}: {l}",i+1)).collect::<Vec<_>>()})).collect::<Vec<_>>();
            let data = json!({"project":batch.project,"turns":batch.turns,"pages":shown});
            let stamp = json!([c.key, c.covered, c.failures, end]);
            let valid = |v: &Value| {
                v["pages"].as_array().is_some_and(|items| {
                    items.iter().all(|item| {
                        let old = pages.iter().find(|p| p.slug == item["slug"]).copied();
                        matters::validate(item, old, &batch.turns, &*svc.memory).is_ok()
                    })
                })
            };
            match answer(
                &mut tx,
                &w,
                &c.bot,
                "nexagent-matters",
                &data,
                &stamp,
                valid,
            )
            .await?
            {
                Answer::Pending | Answer::Unavailable => continue,
                Answer::Ready(v) if v["pages"].is_array() => {
                    let errors = tx
                        .library_apply_matters(
                            &*svc.memory,
                            &svc.cipher,
                            &batch,
                            array(&v["pages"]),
                            at,
                        )
                        .await?;
                    tx.library_progress(&c, end, at, false, errors).await?;
                    again = true
                }
                _ => tx.library_progress(&c, end, at, true, None).await?,
            }
            break 'folders;
        }
        if folders.len() < 32 {
            break;
        }
    }
    tx.commit().await?;
    Ok(next(again))
}

/// Only imported books that still carry their folder name may be regrouped.
/// Model requests expose titles and conclusions with transient numbered IDs.
/// Any new project needs at least two votes from distinct live pages.
async fn regroup(
    tx: &mut PgWrite,
    svc: &Services,
    w: &Workers,
    inv: &Inventory,
    at: i64,
) -> Result<bool> {
    let Some(state) = tx.library_sorting(at).await? else {
        return Ok(false);
    };
    let Some(bot) = inv.source.compose_bot.as_deref() else {
        return Ok(false);
    };
    let safe = |s: &str| !svc.memory.looks_secret(s) && !svc.memory.permission_memory(s);
    let mut pages = vec![];
    let mut projects = vec![];
    for b in &inv.books {
        let Some(key) = b.project_key.as_deref() else {
            continue;
        };
        if key == "日常" || inv.source.hidden_books.contains(&b.id) || !safe(key) {
            continue;
        }
        let targets = inv.source.folder_targets.get(key);
        let former = b.created_at < state.since && b.title.trim_start_matches("事项 · ") == key;
        let loose = targets.is_some_and(|v| !v.is_empty() && v.iter().all(String::is_empty));
        if !loose {
            projects.push(json!({"key":key,"name":b.title.trim_start_matches("事项 · ")}))
        }
        if !former {
            continue;
        }
        if let Some(targets) = targets
            && !loose
        {
            if targets.iter().any(|v| v == key) {
                continue;
            }
            let mut counts = HashMap::new();
            for t in targets.iter().filter(|v| !v.is_empty() && safe(v)) {
                *counts.entry(t).or_insert(0) += 1
            }
            if let Some(target) = targets
                .iter()
                .filter(|t| counts.contains_key(t))
                .max_by_key(|t| counts.get(t))
            {
                let mut moved = false;
                for p in b.pages.iter().filter(|p| p.slug != "index").take(16) {
                    moved |= tx
                        .library_sort_move(&*svc.memory, &svc.cipher, &p.id, target, at)
                        .await?;
                }
                if moved {
                    return Ok(true);
                }
            }
        } else if !state.finished && state.due {
            for p in b
                .pages
                .iter()
                .filter(|p| p.id > state.cursor && p.matter.is_some())
            {
                if safe(&p.title) && safe(&p.summary) {
                    pages.push((p, key, loose))
                }
            }
        }
    }
    if state.finished || !state.due {
        return Ok(false);
    }
    pages.sort_by_key(|v| &v.0.id);
    if pages.is_empty() {
        tx.library_sorted(&state.cursor, 0, true, at).await?;
        return Ok(false);
    }
    let done = pages.len() <= 150;
    pages.truncate(150);
    let items = pages
        .iter()
        .enumerate()
        .map(|(i, (p, key, loose))| {
            let mut v = json!({"id":(i+1).to_string(),"title":p.title,"conclusion":p.summary});
            if !loose {
                v["from"] = json!(key)
            }
            v
        })
        .collect::<Vec<_>>();
    let data = json!({"projects":projects,"items":items});
    let stamp = json!([
        state.since,
        state.cursor,
        state.failures,
        pages
            .iter()
            .map(|(p, _, _)| (&p.id, p.version))
            .collect::<Vec<_>>()
    ]);
    let response = answer(tx, w, bot, "nexagent-matters", &data, &stamp, |v| {
        v["items"].is_array()
    })
    .await?;
    let reply = match response {
        Answer::Pending | Answer::Unavailable => return Ok(false),
        Answer::Ready(v) if v["items"].is_array() => v,
        _ if state.failures < 3 => {
            tx.library_sorted(&state.cursor, state.failures + 1, false, at)
                .await?;
            return Ok(false);
        }
        _ => json!({"items":[]}),
    };
    let mut choice = HashMap::new();
    let mut counts = HashMap::new();
    for item in array(&reply["items"]) {
        let Some(i) = string(&item["id"])
            .parse::<usize>()
            .ok()
            .and_then(|k| k.checked_sub(1))
            .filter(|i| *i < pages.len())
        else {
            continue;
        };
        let target = string(&item["project"]).trim();
        if choice.contains_key(&i) || !safe(target) || target.is_empty() || units(target) > 64 {
            continue;
        }
        if target != "日常" && projects::folder_key(target).as_deref() != Some(target) {
            continue;
        }
        choice.insert(i, target);
        *counts.entry(target).or_insert(0) += 1;
    }
    for (i, (p, old, loose)) in pages.iter().enumerate() {
        let target = choice.get(&i).copied().filter(|t| {
            *t == "日常"
                || projects.iter().any(|k| k["key"] == *t)
                || counts.get(t).copied().unwrap_or(0) > 1 && units(t) <= 12
        });
        let Some(target) = target.or(loose.then_some("日常")) else {
            continue;
        };
        if target != *old {
            tx.library_sort_move(&*svc.memory, &svc.cipher, &p.id, target, at)
                .await?;
        }
    }
    tx.library_sorted(&pages.last().unwrap().0.id, 0, done, at)
        .await?;
    Ok(true)
}
