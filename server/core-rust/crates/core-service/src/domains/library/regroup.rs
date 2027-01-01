use super::worker::{dispatch, poll};
use super::*;
use core_domain::domains::library::work::{Answer, Flight, PageRef, WRITE_BATCH};
use core_store::domains::library::{PageOutcome, replace_book};
fn merge_stamp(book: &Book) -> String {
    // Page order is presentation state. Compare membership by stable ID.
    let mut members = book
        .pages
        .iter()
        .map(|p| (&p.id, p.version, &p.slug, &p.access_level))
        .collect::<Vec<_>>();
    members.sort_unstable();
    hash(&json!([book.id, book.version, book.project_key, book.title, members]).to_string())
}

// Keep the same stable page ordinals when reconstructing a pending
// request. Bound the optional project context independently of page data.
fn group_item(i: usize, p: &Page, key: &str, loose: bool) -> Value {
    let mut item = json!({"id":(i+1).to_string(),"title":p.title,"conclusion":p.summary});
    if !loose {
        item["from"] = json!(key)
    }
    // A page summary is a preview. Trim its preview only for pathological
    // imported fields, retaining its original ID, version and source page.
    if prompts::tokens(&item.to_string()) > 3_000 {
        if prompts::tokens(&item["from"].to_string()) > 800 {
            if let Some(fields) = item.as_object_mut() {
                fields.remove("from");
            }
        }
        for field in ["title", "conclusion"] {
            let mut text = string(&item[field]).to_owned();
            while prompts::tokens(&json!(text).to_string()) > 1000 {
                text.truncate(text.floor_char_boundary(text.len() / 2));
            }
            item[field] = json!(text);
        }
    }
    item
}

fn group_count(pages: &[(&Page, &str, bool)], window: usize) -> usize {
    let target = if window == 0 {
        12_000
    } else {
        (window / 2).clamp(4_096, 16_000)
    };
    let mut left = target.saturating_sub(3_000 + prompts::tokens(prompts::REGROUP) + 64);
    for (i, (p, key, loose)) in pages.iter().take(150).enumerate() {
        let cost = prompts::tokens(&group_item(i, p, key, *loose).to_string()) + 1;
        if i > 0 && cost > left {
            return i;
        }
        left = left.saturating_sub(cost);
    }
    pages.len().min(150)
}

pub(super) fn group_prompt(
    inv: &Inventory,
    svc: &Services,
    pages: &[(&Page, &str, bool)],
) -> (
    Value,
    HashMap<String, usize>,
    std::collections::BTreeMap<String, String>,
) {
    let safe = |s: &str| !svc.memory.looks_secret(s) && !svc.memory.permission_memory(s);
    let moving = pages
        .iter()
        .map(|v| v.0.id.as_str())
        .collect::<std::collections::HashSet<_>>();
    let mut counts_by_key = HashMap::new();
    let mut projects = vec![];
    for b in inv.books.iter().filter(|b| projects::visible(inv, b)) {
        let key = b.project_key.as_deref().unwrap();
        if key == "日常"
            || !safe(key)
            || inv
                .source
                .folder_targets
                .get(key)
                .is_some_and(|t| projects::loose_targets(t))
        {
            continue;
        }
        let titles = b
            .pages
            .iter()
            .filter(|p| p.matter.is_some() && !moving.contains(p.id.as_str()) && safe(&p.title))
            .map(|p| &p.title)
            .collect::<Vec<_>>();
        counts_by_key.insert(key.to_owned(), titles.len());
        let mut v = json!({"key":key,"titles":titles.into_iter().take(5).collect::<Vec<_>>()});
        let name = projects::name(b);
        if name != key && safe(name) {
            v["name"] = json!(name)
        }
        projects.push(v)
    }
    projects.extend(
        inv.source
            .repositories
            .iter()
            .filter(|s| safe(s))
            .take(40)
            .map(|key| json!({"key":key})),
    );
    let mut left = 3000usize;
    projects.retain(|project| {
        let cost = prompts::tokens(&project.to_string()) + 1;
        if cost > left {
            return false;
        }
        left -= cost;
        true
    });
    let items = pages
        .iter()
        .enumerate()
        .map(|(i, (p, key, loose))| group_item(i, p, key, *loose))
        .collect::<Vec<_>>();
    let merge_books = inv
        .books
        .iter()
        .filter(|b| projects::visible(inv, b))
        .filter(|b| {
            b.project_key
                .as_ref()
                .is_some_and(|key| counts_by_key.contains_key(key))
        })
        .map(|b| (b.id.clone(), merge_stamp(b)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let data = json!({"projects":projects,"items":items});
    (data, counts_by_key, merge_books)
}

/// Only imported books that still carry their folder name may be regrouped.
/// Model requests expose titles and conclusions with transient numbered IDs.
/// Any new project needs at least two votes from distinct live pages.
pub(super) async fn regroup(
    tx: &mut PgWrite,
    svc: &Services,
    w: &Workers,
    inv: &mut Inventory,
    at: i64,
) -> Result<bool> {
    let Some(state) = tx.library_sorting(at).await? else {
        return Ok(false);
    };
    if let Some(f) = state.flight.as_ref().filter(|f| f.prepared)
        && (inv.source.compose_bot.is_none() || !super::sources::may_resume(tx, w, f).await?)
    {
        tx.library_finish_sort(f, at).await?;
        return Ok(true);
    }
    if let Some(mut f) = state.flight.clone().filter(|f| f.prepared && state.due)
        && !tx
            .external_reachable(f.organizer.as_deref().ok_or(CoreError::Internal)?)
            .await?
    {
        super::sources::wait_for_organizer(&mut f, at);
        tx.library_defer_sort(&mut f, at).await?;
        return Ok(false);
    }
    let Some(bot) = inv.source.compose_bot.clone() else {
        return Ok(false);
    };
    let safe = |s: &str| !svc.memory.looks_secret(s) && !svc.memory.permission_memory(s);
    let mut pages = vec![];
    let mut former_count = 0;
    let reserved = tx.library_reserved_pages().await?;
    let held = |b: &Book| b.pages.iter().any(|p| reserved.contains(&p.id));
    if state.flight.as_ref().is_none_or(|f| f.pages.is_empty()) {
        for (folder, targets) in &inv.source.folder_targets.clone() {
            if tx.batch_full() {
                return Ok(true);
            }
            let Some(target) = projects::repository(folder, targets).filter(|s| safe(s)) else {
                continue;
            };
            let old = projects::existing(inv, folder);
            if old.is_some_and(|b| {
                held(b) || !projects::visible(inv, b) || !projects::former(b, state.since)
            }) || tx.library_retired(target).await?
            {
                continue;
            }
            if move_folder(tx, svc, inv, folder, target, None, at).await? == PageOutcome::Applied {
                return Ok(true);
            }
        }
    }
    if tx.batch_full() || state.finished || !state.due {
        return Ok(false);
    }
    for b in inv
        .books
        .iter()
        .filter(|b| projects::visible(inv, b) && projects::former(b, state.since))
    {
        let key = b.project_key.as_deref().unwrap();
        former_count += 1;
        let targets = inv.source.folder_targets.get(key);
        let loose = targets.is_some_and(|t| projects::loose_targets(t));
        if !loose && targets.is_some() {
            continue;
        }
        for p in b
            .pages
            .iter()
            .filter(|p| p.id > state.cursor && p.matter.is_some())
            .filter(|p| match state.flight.as_ref() {
                Some(f) if !f.range_key.is_empty() => f.pages.iter().any(|r| r.matches(p, key)),
                _ => !reserved.contains(&p.id),
            })
        {
            if safe(key) && safe(&p.title) && safe(&p.summary) {
                pages.push((p, key, loose))
            }
        }
    }
    pages.sort_by_key(|v| &v.0.id);
    let n = if state.flight.is_some() {
        pages.len().min(150)
    } else {
        group_count(&pages, w.0.window(&bot))
    };
    let done = pages.len() <= n;
    pages.truncate(n);
    let (data, counts_by_key, merge_books) = group_prompt(inv, svc, &pages);
    if state.flight.is_none()
        && pages.is_empty()
        && (!state.cursor.is_empty() || former_count < 2 || array(&data["projects"]).len() < 2)
    {
        return finish(tx, svc, inv, state.since, at, &reserved).await;
    }
    let stamp = json!([
        state.since,
        state.cursor,
        state.failures,
        merge_books,
        pages
            .iter()
            .map(|(p, _, _)| (&p.id, p.version))
            .collect::<Vec<_>>()
    ]);
    let mut flight = state.flight.unwrap_or_default();
    let current = || Flight {
        started: at,
        external: w.0.organized("matters"),
        end: (
            state.since,
            pages.last().map_or_else(String::new, |v| v.0.id.clone()),
        ),
        last: done,
        source_hash: hash(&bot),
        merge_books: merge_books.clone(),
        pages: pages
            .iter()
            .map(|(p, key, loose)| PageRef {
                loose: *loose,
                ..PageRef::new(p, key, false)
            })
            .collect(),
        ..Default::default()
    };
    let response = if flight.key.is_empty() {
        flight = current();
        dispatch(tx, w, &bot, &data, &stamp, &mut flight).await?
    } else {
        let result = if flight.prepared {
            super::sources::placement(tx, svc, &flight).await?
        } else {
            poll(tx, w, &mut flight).await?
        };
        match result {
            Answer::Pending => Answer::Pending,
            // An earlier answer in the same task may have changed the
            // project list. Do not count a discarded grouping as coverage.
            Answer::Dropped
                if !flight.prepared
                    && flight.external
                    && flight.merge_books != merge_books
                    && flight.source_hash == hash(&bot) =>
            {
                if flight.range_key.is_empty() {
                    tx.library_sorted(&state.cursor, 0, false, at).await?;
                    return Ok(true);
                }
                if pages.is_empty() {
                    tx.library_finish_sort(&flight, at).await?;
                    return Ok(true);
                }
                // Other ranges may already have progressed. Rebuild this
                // one from its still-live page IDs without rewinding them.
                let previous = flight;
                flight = current();
                flight.range_key = previous.range_key;
                flight.end = previous.end;
                flight.last = previous.last;
                dispatch(tx, w, &bot, &data, &stamp, &mut flight).await?
            }
            Answer::Dropped => {
                tx.library_finish_sort(&flight, at).await?;
                return Ok(true);
            }
            _ if flight.source_hash != hash(&bot) => {
                tx.library_finish_sort(&flight, at).await?;
                return Ok(true);
            }
            Answer::Ready(ref v) if v["items"].is_array() => result,
            Answer::Failed if flight.external && flight.result_hash.is_empty() => {
                let previous = flight;
                flight = current();
                flight.range_key = previous.range_key;
                flight.end = previous.end;
                flight.last = previous.last;
                flight.external = false;
                dispatch(tx, w, &bot, &data, &stamp, &mut flight).await?
            }
            _ => result,
        }
    };
    let reply = match response {
        Answer::Pending => {
            flight.defer(at);
            tx.library_defer_sort(&mut flight, at).await?;
            return Ok(false);
        }
        Answer::Ready(v) if v["items"].is_array() => v,
        _ if !flight.result_hash.is_empty() => {
            flight.park();
            tx.library_defer_sort(&mut flight, at).await?;
            return Ok(false);
        }
        Answer::Ready(_) if flight.external => {
            tx.library_rejected(&flight, "regroup", at).await?;
            tx.library_finish_sort(&flight, at).await?;
            return Ok(true);
        }
        Answer::Dropped => {
            tx.library_finish_sort(&flight, at).await?;
            return Ok(true);
        }
        _ if !flight.range_key.is_empty() => {
            // The main cursor has already advanced over this detached range.
            // Retain the exact unprocessed page IDs for explicit recovery.
            flight.park();
            tx.library_defer_sort(&mut flight, at).await?;
            return Ok(false);
        }
        _ if state.failures < 3 => {
            tx.library_sorted(&state.cursor, state.failures + 1, false, at)
                .await?;
            return Ok(false);
        }
        _ => {
            flight.park();
            tx.library_defer_sort(&mut flight, at).await?;
            return Ok(false);
        }
    };
    apply_plan(
        tx,
        svc,
        inv,
        flight,
        at,
        Grouping {
            counts_by_key,
            merge_books,
            reserved,
        },
        reply,
    )
    .await
}

pub(super) struct Grouping {
    pub counts_by_key: HashMap<String, usize>,
    pub merge_books: std::collections::BTreeMap<String, String>,
    pub reserved: std::collections::HashSet<String>,
}

/// Both the initial D22 submission and later D26 slices go through these
/// membership, alias and per-page checks. Only unvisited work needs a draft.
pub(super) async fn apply_plan(
    tx: &mut PgWrite,
    svc: &Services,
    inv: &mut Inventory,
    mut flight: Flight,
    at: i64,
    group: Grouping,
    reply: Value,
) -> Result<bool> {
    let Grouping {
        counts_by_key,
        merge_books,
        reserved,
    } = group;
    let safe = |s: &str| !svc.memory.looks_secret(s) && !svc.memory.permission_memory(s);
    let held = |b: &Book| b.pages.iter().any(|p| reserved.contains(&p.id));
    let since = flight.end.0;
    let digest = hash(&reply.to_string());
    if !flight.result_hash.is_empty() && flight.result_hash != digest {
        flight.park();
        tx.library_defer_sort(&mut flight, at).await?;
        return Ok(false);
    }
    flight.confirm(at);
    flight.result_hash = digest;
    // Preserve the numbered items across edits, reordering and prior batches.
    // Ignore moved, deleted and manually changed pages rather than renumbering.
    let live = inv
        .books
        .iter()
        .filter(|b| projects::visible(inv, b) && projects::former(b, since))
        .flat_map(|b| {
            b.pages
                .iter()
                .filter(|p| p.matter.is_some())
                .map(move |p| (p.id.as_str(), (b, p)))
        })
        .collect::<HashMap<_, _>>();
    let eligible = flight
        .pages
        .iter()
        .map(|r| {
            live.get(r.id.as_str()).is_some_and(|(b, p)| {
                let key = b.project_key.as_deref().unwrap();
                r.matches(p, key)
                    && inv
                        .source
                        .folder_targets
                        .get(key)
                        .is_none_or(|t| projects::loose_targets(t))
            })
        })
        .collect::<Vec<_>>();
    let unchanged = |key: &str| {
        projects::existing(inv, key).is_some_and(|book| {
            merge_books
                .get(&book.id)
                .is_some_and(|now| flight.merge_books.get(&book.id) == Some(now))
        })
    };
    // Do not recompute the pair from a changed catalog after a partial
    // merge. Preserve committed pages and hold only this receipt for review.
    if let Some((from, to, _)) = &flight.merge {
        if !unchanged(from) || !unchanged(to) {
            flight.park();
            tx.library_defer_sort(&mut flight, at).await?;
            return Ok(false);
        }
        return apply_merge(tx, svc, inv, &mut flight, at).await;
    }
    let mut named = HashMap::new();
    for group in array(&reply["projects"])
        .iter()
        .filter(|_| !flight.groups_done)
    {
        let Some(name) = group["name"].as_str() else {
            continue;
        };
        let keys = array(&group["keys"])
            .iter()
            .filter(|k| counts_by_key.contains_key(string(k)))
            .filter(|k| {
                projects::existing(inv, string(k)).is_some_and(|b| {
                    !held(b)
                        || b.pages.iter().all(|p| {
                            !reserved.contains(&p.id) || flight.pages.iter().any(|r| r.id == p.id)
                        })
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        if keys.iter().any(|key| !unchanged(string(key))) {
            continue;
        }
        let Some((first, others)) = projects::copies_to_merge(inv, &keys, since, &counts_by_key)
        else {
            continue;
        };
        for other in others {
            if inv
                .merged
                .values()
                .flatten()
                .any(|a| a["key"] == feed::project(other))
            {
                continue;
            }
            flight.merge = Some((other.to_owned(), first.to_owned(), vec![]));
            return apply_merge(tx, svc, inv, &mut flight, at).await;
        }
        let plain = projects::plain_name(name);
        if plain.is_empty() || plain == "日常" || !safe(name) || units(name) > 24 {
            continue;
        }
        let Some(primary) = projects::existing(inv, first) else {
            continue;
        };
        let conflict = inv
            .books
            .iter()
            .filter(|b| projects::visible(inv, b) && b.id != primary.id)
            .any(|b| {
                projects::plain_name(projects::name(b)) == plain
                    || projects::plain_name(b.project_key.as_deref().unwrap()) == plain
            })
            || inv.source.notes.iter().any(|n| {
                n["project_key"] != first
                    && projects::plain_name(string(&n["project_key"])) == plain
            });
        if conflict
            || !(name == first
                || plain == projects::plain_name(projects::name(primary))
                || projects::copies(name, first))
        {
            continue;
        }
        if projects::name(primary) == first && name != first && projects::copies(name, first) {
            if tx.batch_full() {
                tx.library_save_flight(None, &flight).await?;
                return Ok(true);
            }
            let first = first.to_owned();
            tx.library_load_project(&*svc.memory, inv, &first).await?;
            let updated = tx
                .library_project_update(inv, &*svc.memory, &first, &json!({"name":name}), at)
                .await?;
            flight
                .merge_books
                .insert(updated.id.clone(), merge_stamp(&updated));
            replace_book(inv, updated);
            tx.library_save_flight(None, &flight).await?;
            return Ok(true);
        }
        named.entry(plain).or_insert_with(|| first.to_owned());
    }
    flight.groups_done = true;
    let mut choice = HashMap::new();
    let mut counts = HashMap::new();
    for item in array(&reply["items"]) {
        let Some(i) = item["id"]
            .as_u64()
            .map(|x| x as usize)
            .or_else(|| string(&item["id"]).parse().ok())
            .and_then(|i: usize| i.checked_sub(1))
            .filter(|&i| eligible.get(i) == Some(&true))
        else {
            continue;
        };
        let raw = string(&item["project"]);
        if choice.contains_key(&i) || !safe(raw) {
            continue;
        }
        let Some((key, name, exists)) = named
            .get(&projects::plain_name(raw))
            .map(|k| (k.clone(), k.clone(), true))
            .or_else(|| projects::named(inv, raw, &*svc.memory))
        else {
            continue;
        };
        if tx.library_retired(&key).await? {
            continue;
        }
        *counts.entry(key.clone()).or_insert(0) += 1;
        choice.insert(i, (key, name, exists));
    }
    let total = flight.pages.len();
    for i in flight.positions(total, WRITE_BATCH)? {
        if tx.batch_full() {
            break;
        }
        if !eligible[i] {
            flight.visited(i, false)?;
            continue;
        }
        let p = &flight.pages[i];
        let loose = p.loose;
        let selected = choice
            .get(&i)
            .filter(|(key, _, exists)| {
                (*exists
                    || inv.source.repositories.contains(key)
                    || counts.get(key).copied().unwrap_or(0) > 1)
                    && !inv
                        .source
                        .folder_targets
                        .get(key)
                        .is_some_and(|t| projects::loose_targets(t))
            })
            .map(|(k, n, _)| (k.as_str(), n.as_str()));
        let deferred = if let Some((target, name)) = selected.or(loose.then_some(("日常", "日常")))
        {
            tx.library_sort_move(&*svc.memory, inv, &p.id, target, name, at)
                .await?
                == PageOutcome::Deferred
        } else {
            false
        };
        flight.visited(i, deferred)?;
    }
    if flight.offset < total {
        tx.library_save_flight(None, &flight).await?;
        return Ok(true);
    }
    if !flight.retry_pages.is_empty() {
        flight.retry_later(at);
        tx.library_defer_sort(&mut flight, at).await?;
        return Ok(false);
    }
    if flight.range_key.is_empty() && flight.last && total == 0 {
        return finish(tx, svc, inv, since, at, &reserved).await;
    }
    tx.library_finish_sort(&flight, at).await?;
    Ok(true)
}

async fn finish(
    tx: &mut PgWrite,
    svc: &Services,
    inv: &mut Inventory,
    since: i64,
    at: i64,
    reserved: &std::collections::HashSet<String>,
) -> Result<bool> {
    let mut pending = false;
    for (folder, targets) in &inv.source.folder_targets.clone() {
        if tx.batch_full() {
            return Ok(true);
        }
        if folder == "日常" || !projects::loose_targets(targets) {
            continue;
        }
        if let Some(b) = projects::existing(inv, folder)
            && (!projects::former(b, since)
                || !projects::visible(inv, b)
                || b.pages.iter().any(|p| reserved.contains(&p.id)))
        {
            continue;
        }
        match move_folder(tx, svc, inv, folder, "日常", Some(since), at).await? {
            PageOutcome::Applied => return Ok(true),
            PageOutcome::Deferred => pending = true,
            PageOutcome::Rejected => {}
        }
    }
    if pending || !reserved.is_empty() {
        return Ok(false);
    }
    tx.library_sorted("", 0, true, at).await?;
    Ok(true)
}
async fn move_folder(
    tx: &mut PgWrite,
    svc: &Services,
    inv: &mut Inventory,
    folder: &str,
    target: &str,
    before: Option<i64>,
    at: i64,
) -> Result<PageOutcome> {
    let mut moved = false;
    tx.library_load_project(&*svc.memory, inv, folder).await?;
    if let Some(b) = projects::existing(inv, folder) {
        let mut ids = b
            .pages
            .iter()
            .filter(|p| p.slug != "index")
            .map(|p| p.id.clone())
            .collect::<Vec<_>>();
        if !ids.is_empty() {
            // No model response here. Rebuild the live set and resume
            // strictly after the last attempted ID, including busy rows.
            let lane = hash(&format!("library.move:{}", b.id));
            let Some(after) = tx.library_batch_after(&lane, at).await? else {
                return Ok(PageOutcome::Deferred);
            };
            ids.sort_unstable();
            let split = ids.partition_point(|id| id <= &after);
            ids.rotate_left(split);
            let mut last = None;
            let mut completed = 0;
            for id in ids.iter().take(WRITE_BATCH) {
                if tx.batch_full() {
                    break;
                }
                let result = tx
                    .library_sort_move(&*svc.memory, inv, id, target, target, at)
                    .await?;
                last = Some(id);
                completed += usize::from(result == PageOutcome::Applied);
            }
            if completed == ids.len() {
                if !after.is_empty() {
                    tx.library_batch_mark(&lane, &after, "", 0).await?;
                }
            } else if let Some(id) = last {
                let due = if completed == 0 {
                    at.saturating_add(30_000)
                } else {
                    0
                };
                tx.library_batch_mark(&lane, &after, id, due).await?;
            }
            return Ok(if completed > 0 {
                PageOutcome::Applied
            } else {
                PageOutcome::Deferred
            });
        }
        if b.pages
            .iter()
            .all(|p| p.slug == "index" && p.content == format!("# {}", b.title))
        {
            tx.library_edit(
                inv,
                &*svc.memory,
                core_store::domains::library::Edit {
                    op: "delete",
                    body: &json!({"book":b.id,"targetKind":"book"}),
                    actor: "owner",
                    at,
                },
            )
            .await?;
            tx.library_retire_folder(folder).await?;
            moved = true;
        } else if before.is_some() {
            return Ok(PageOutcome::Rejected);
        }
    }
    let notes = projects::notes(inv, folder, before);
    if !notes.is_empty() {
        // D27 rechecks ownership/status and changes workspace_memory_search
        // in this same transaction. A historical move never creates an alias.
        svc.memory.write_memory(tx,"project-move-notes",&json!({"key":folder,"into":target,"before":before,"notes":notes,"scope":if target=="日常"{"workspace"}else{"project"}})).await?;
        moved = true;
    }
    Ok(if moved {
        PageOutcome::Applied
    } else {
        PageOutcome::Rejected
    })
}

async fn apply_merge(
    tx: &mut PgWrite,
    svc: &Services,
    inv: &mut Inventory,
    flight: &mut Flight,
    at: i64,
) -> Result<bool> {
    let more = match merge_step(tx, svc, inv, flight, at).await {
        Ok(more) => more,
        Err(CoreError::Busy | CoreError::Timeout) => false,
        Err(e @ (CoreError::StaleFence | CoreError::UnknownEffect)) => return Err(e),
        Err(_) => {
            // Previously committed pages remain in their new book. The
            // rejected final operation cannot create an alias or undo record.
            tx.library_rejected(flight, "merge", at).await?;
            tx.library_finish_sort(flight, at).await?;
            return Ok(true);
        }
    };
    if let Some((from, to, _)) = &flight.merge {
        for key in [from, to] {
            let book = projects::existing(inv, key).ok_or(CoreError::Conflict)?;
            flight
                .merge_books
                .insert(book.id.clone(), merge_stamp(book));
        }
    }
    if more {
        tx.library_save_flight(None, flight).await?;
    } else {
        flight.retry_later(at);
        tx.library_defer_sort(flight, at).await?;
    }
    Ok(more)
}

/// Background merges can be sliced. Keep one page in the source until
/// recording the alias and undo history succeeds in the same item.
async fn merge_step(
    tx: &mut PgWrite,
    svc: &Services,
    inv: &mut Inventory,
    flight: &mut Flight,
    at: i64,
) -> Result<bool> {
    let (from, to, moved) = flight.merge.as_mut().ok_or(CoreError::Invalid)?;
    tx.library_load_project(&*svc.memory, inv, from).await?;
    tx.library_load_project(&*svc.memory, inv, to).await?;
    let mut ids = projects::existing(inv, from)
        .ok_or(CoreError::Conflict)?
        .pages
        .iter()
        .filter(|p| p.slug != "index")
        .map(|p| p.id.clone())
        .collect::<Vec<_>>();
    ids.sort_unstable();
    let split = ids.partition_point(|id| id <= &flight.merge_after);
    ids.rotate_left(split);
    let mut remaining = ids.len();
    let mut attempted = 0;
    for id in ids.iter().take(WRITE_BATCH) {
        if remaining <= 1 || tx.batch_full() {
            break;
        }
        let result = tx
            .library_sort_move(&*svc.memory, inv, id, to, to, at)
            .await?;
        flight.merge_after.clone_from(id);
        attempted += 1;
        if result == PageOutcome::Rejected {
            return Err(CoreError::Conflict);
        }
        if result == PageOutcome::Applied {
            moved.push(id.clone());
            remaining -= 1;
        }
    }
    if remaining > 0 && attempted == ids.len() {
        // The only pages still present were already attempted this pass.
        return Ok(false);
    }
    if remaining > 1 || attempted == WRITE_BATCH || tx.batch_full() {
        // Give the next IDs a turn even if every attempted page was busy.
        return Ok(remaining < ids.len());
    }
    tx.begin_item().await?;
    let result = tx
        .library_merge(inv, &*svc.memory, from, to, Some(moved), at)
        .await;
    match tx.end_item(result).await? {
        Ok(Some((source, target))) => {
            for book in [source, target] {
                flight
                    .merge_books
                    .insert(book.id.clone(), merge_stamp(&book));
                replace_book(inv, book);
            }
            let mut inherited = inv.merged.remove(from).unwrap_or_default();
            for aliases in inv.merged.values_mut() {
                aliases
                    .retain(|a| a["key"] != feed::project(to) && a["key"] != feed::project(from));
            }
            inv.merged.retain(|_, v| !v.is_empty());
            inherited.retain(|a| a["key"] != feed::project(to));
            inherited.push(json!({"key":feed::project(from),"name":from}));
            let aliases = inv.merged.entry(to.clone()).or_default();
            aliases.extend(inherited);
            aliases.sort_by(|a, b| string(&a["name"]).cmp(string(&b["name"])));
            flight.merge = None;
            flight.merge_after.clear();
            Ok(true)
        }
        Ok(None) => Err(CoreError::Conflict),
        Err(CoreError::Busy | CoreError::Timeout) => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod token_tests {
    use super::*;
    #[test]
    fn grouping_limits_a_contiguous_prefix_including_json_escapes() {
        let page = Page {
            title: "test".into(),
            summary: "\\\"\n摘要".repeat(300),
            ..Default::default()
        };
        let rows = vec![(&page, "project", false); 150];
        let n = group_count(&rows, 24_000);
        assert!(n > 0 && n < rows.len());
        let items: Vec<_> = (0..n)
            .map(|i| group_item(i, &page, "project", false))
            .collect();
        assert_eq!(items[n - 1]["id"], n.to_string());
        assert!(
            prompts::tokens(&json!(items).to_string()) + prompts::tokens(prompts::REGROUP) + 3000
                <= 12_000
        );
    }
}
