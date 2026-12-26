use super::worker::{dispatch, poll};
use super::*;
use core_domain::domains::library::work::{Answer, Flight, PageRef, WRITE_BATCH};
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
            if move_folder(tx, svc, inv, folder, target, None, at).await? {
                return Ok(true);
            }
        }
    }
    if state.finished || !state.due {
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
    let done = pages.len() <= 150;
    pages.truncate(150);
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
    if state.flight.is_none()
        && pages.is_empty()
        && (!state.cursor.is_empty() || former_count < 2 || projects.len() < 2)
    {
        return finish(tx, svc, inv, state.since, at, &reserved).await;
    }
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
        dispatch(tx, w, &bot, &data, &stamp, &mut flight, "items").await?
    } else {
        let result = poll(tx, w, &mut flight).await?;
        match result {
            Answer::Pending => Answer::Pending,
            Answer::Dropped => {
                tx.library_finish_sort(&flight, at).await?;
                return Ok(true);
            }
            _ if flight.source_hash != hash(&bot) => {
                tx.library_finish_sort(&flight, at).await?;
                return Ok(true);
            }
            Answer::Ready(ref v) if v["items"].is_array() => result,
            _ if flight.external && flight.result_hash.is_empty() => {
                let previous = flight;
                flight = current();
                flight.range_key = previous.range_key;
                flight.end = previous.end;
                flight.last = previous.last;
                flight.external = false;
                dispatch(tx, w, &bot, &data, &stamp, &mut flight, "items").await?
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
        _ if !flight.range_key.is_empty() => {
            tx.library_finish_sort(&flight, at).await?;
            return Ok(true);
        }
        _ if state.failures < 3 => {
            tx.library_sorted(&state.cursor, state.failures + 1, false, at)
                .await?;
            return Ok(false);
        }
        _ => json!({"items":[]}),
    };
    let digest = hash(&reply.to_string());
    if !flight.result_hash.is_empty() && flight.result_hash != digest {
        flight.park();
        tx.library_defer_sort(&mut flight, at).await?;
        return Ok(false);
    }
    flight.result_hash = digest;
    // Preserve the numbered items across edits, reordering and prior batches.
    // Ignore moved, deleted and manually changed pages rather than renumbering.
    let live = inv
        .books
        .iter()
        .filter(|b| projects::visible(inv, b) && projects::former(b, state.since))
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
        let Some((first, others)) =
            projects::copies_to_merge(inv, &keys, state.since, &counts_by_key)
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
            if let Some((from, to, _)) = &flight.merge
                && (from != other || to != first)
            {
                continue;
            }
            let (_, _, ids) = flight
                .merge
                .get_or_insert_with(|| (other.into(), first.into(), vec![]));
            if tx
                .library_merge(inv, &*svc.memory, other, first, Some(ids), at)
                .await?
            {
                flight.merge = None;
            }
            tx.library_save_flight(None, &flight).await?;
            return Ok(true);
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
            tx.library_memory(
                inv,
                &*svc.memory,
                "project-update",
                &json!({"key":feed::project(first),"name":name}),
                at,
            )
            .await?;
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
    let end = (flight.offset + WRITE_BATCH).min(flight.pages.len());
    for (i, p) in flight
        .pages
        .iter()
        .enumerate()
        .take(end)
        .skip(flight.offset)
    {
        if !eligible[i] {
            continue;
        }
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
        let Some((target, name)) = selected.or(loose.then_some(("日常", "日常"))) else {
            continue;
        };
        tx.library_sort_move(&*svc.memory, inv, &p.id, target, name, at)
            .await?;
    }
    if end < flight.pages.len() {
        flight.offset = end;
        tx.library_save_flight(None, &flight).await?;
        return Ok(true);
    }
    if flight.range_key.is_empty() && flight.last && end == 0 {
        return finish(tx, svc, inv, state.since, at, &reserved).await;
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
    for (folder, targets) in &inv.source.folder_targets.clone() {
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
        if move_folder(tx, svc, inv, folder, "日常", Some(since), at).await? {
            return Ok(true);
        }
    }
    if !reserved.is_empty() {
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
) -> Result<bool> {
    let mut moved = false;
    if let Some(b) = projects::existing(inv, folder) {
        let ids = b
            .pages
            .iter()
            .filter(|p| p.slug != "index")
            .take(WRITE_BATCH)
            .map(|p| p.id.clone())
            .collect::<Vec<_>>();
        if !ids.is_empty() {
            for id in ids {
                moved |= tx
                    .library_sort_move(&*svc.memory, inv, &id, target, target, at)
                    .await?;
            }
            return Ok(moved);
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
            return Ok(moved);
        }
    }
    let notes = projects::notes(inv, folder, before);
    if !notes.is_empty() {
        // D27 rechecks ownership/status and changes workspace_memory_search
        // in this same transaction. A historical move never creates an alias.
        svc.memory.write_memory(tx,"project-move-notes",&json!({"key":folder,"into":target,"before":before,"notes":notes,"scope":if target=="日常"{"workspace"}else{"project"}})).await?;
        moved = true;
    }
    Ok(moved)
}
