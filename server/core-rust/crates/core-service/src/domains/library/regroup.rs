use super::worker::answer;
use super::*;
use core_domain::domains::library::work::Answer;
/// Only imported books that still carry their folder name may be regrouped.
/// Model requests expose titles and conclusions with transient numbered IDs.
/// Any new project needs at least two votes from distinct live pages.
pub(super) async fn regroup(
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
    let mut former_count = 0;
    for (folder, targets) in &inv.source.folder_targets {
        let Some(target) = projects::repository(folder, targets).filter(|s| safe(s)) else {
            continue;
        };
        let old = projects::existing(inv, folder);
        if old.is_some_and(|b| !projects::visible(inv, b) || !projects::former(b, state.since))
            || tx.library_retired(target).await?
        {
            continue;
        }
        if move_folder(tx, svc, inv, folder, target, None, at).await? {
            return Ok(true);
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
    if pages.is_empty() && (!state.cursor.is_empty() || former_count < 2 || projects.len() < 2) {
        return finish(tx, svc, inv, state.since, at).await;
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
    let mut named = HashMap::new();
    for group in array(&reply["projects"]) {
        let Some(name) = group["name"].as_str() else {
            continue;
        };
        let src = svc.memory.snapshot(tx).await?;
        let active = tx.library_inventory(src, &svc.cipher).await?;
        let keys = array(&group["keys"])
            .iter()
            .filter(|k| counts_by_key.contains_key(string(k)))
            .cloned()
            .collect::<Vec<_>>();
        let Some((first, others)) =
            projects::copies_to_merge(&active, &keys, state.since, &counts_by_key)
        else {
            continue;
        };
        for other in others {
            let src = svc.memory.snapshot(tx).await?;
            let current = tx.library_inventory(src, &svc.cipher).await?;
            tx.library_memory(
                &current,
                &*svc.memory,
                "project-merge",
                &json!({"key":feed::project(other),"into":feed::project(first)}),
                at,
            )
            .await?;
            named.insert(projects::plain_name(other), first.to_owned());
        }
        let plain = projects::plain_name(name);
        if plain.is_empty() || plain == "日常" || !safe(name) || units(name) > 24 {
            continue;
        }
        let src = svc.memory.snapshot(tx).await?;
        let current = tx.library_inventory(src, &svc.cipher).await?;
        let Some(primary) = projects::existing(&current, first) else {
            continue;
        };
        let conflict = current
            .books
            .iter()
            .filter(|b| projects::visible(&current, b) && b.id != primary.id)
            .any(|b| {
                projects::plain_name(projects::name(b)) == plain
                    || projects::plain_name(b.project_key.as_deref().unwrap()) == plain
            })
            || current.source.notes.iter().any(|n| {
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
                &current,
                &*svc.memory,
                "project-update",
                &json!({"key":feed::project(first),"name":name}),
                at,
            )
            .await?;
        }
        named.entry(plain).or_insert_with(|| first.to_owned());
    }
    let src = svc.memory.snapshot(tx).await?;
    let active = tx.library_inventory(src, &svc.cipher).await?;
    let mut choice = HashMap::new();
    let mut counts = HashMap::new();
    for item in array(&reply["items"]) {
        let Some(i) = item["id"]
            .as_u64()
            .map(|x| x as usize)
            .or_else(|| string(&item["id"]).parse().ok())
            .and_then(|i: usize| i.checked_sub(1))
            .filter(|&i| i < pages.len())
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
            .or_else(|| projects::named(&active, raw, &*svc.memory))
        else {
            continue;
        };
        if tx.library_retired(&key).await? {
            continue;
        }
        *counts.entry(key.clone()).or_insert(0) += 1;
        choice.insert(i, (key, name, exists));
    }
    for (i, (p, _, loose)) in pages.iter().enumerate() {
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
        tx.library_sort_move(&*svc.memory, &svc.cipher, &p.id, target, name, at)
            .await?;
    }
    let cursor = pages.last().map_or("", |v| v.0.id.as_str());
    if done {
        let src = svc.memory.snapshot(tx).await?;
        let current = tx.library_inventory(src, &svc.cipher).await?;
        return finish(tx, svc, &current, state.since, at).await;
    }
    tx.library_sorted(cursor, 0, false, at).await?;
    Ok(true)
}

async fn finish(
    tx: &mut PgWrite,
    svc: &Services,
    inv: &Inventory,
    since: i64,
    at: i64,
) -> Result<bool> {
    for (folder, targets) in &inv.source.folder_targets {
        if folder == "日常" || !projects::loose_targets(targets) {
            continue;
        }
        if let Some(b) = projects::existing(inv, folder)
            && (!projects::former(b, since) || !projects::visible(inv, b))
        {
            continue;
        }
        if move_folder(tx, svc, inv, folder, "日常", Some(since), at).await? {
            return Ok(true);
        }
    }
    tx.library_sorted("", 0, true, at).await?;
    Ok(true)
}
async fn move_folder(
    tx: &mut PgWrite,
    svc: &Services,
    inv: &Inventory,
    folder: &str,
    target: &str,
    before: Option<i64>,
    at: i64,
) -> Result<bool> {
    let mut moved = false;
    if let Some(b) = projects::existing(inv, folder) {
        for p in b.pages.iter().filter(|p| p.slug != "index").take(16) {
            moved |= tx
                .library_sort_move(&*svc.memory, &svc.cipher, &p.id, target, target, at)
                .await?;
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
