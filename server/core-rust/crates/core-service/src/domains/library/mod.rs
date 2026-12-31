//! Workspace library. Only live, authorized D27 snapshots may supply source text.
use crate::http::{
    ApiError, AppState, Csrf, LegacyJson, LegacyQuery, Required, Route, Timeout, legacy,
};
use axum::{
    extract::{MatchedPath, State},
    response::Response,
    routing::{get, post},
};
use core_domain::{
    CoreError, Result,
    access::{Principal, WorkspaceContext, WriteFence},
    domains::library::{shelf::Inventory, wiki::*, *},
    legacy_crypto::WorkspaceCipher,
    legacy_digest::hash,
};
use core_store::{
    Store, WriteTx,
    domains::library::Edit,
    postgres::{PgRead, PgWrite},
};
use core_wire::public::LegacyResponse;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    time::{Duration, UNIX_EPOCH},
};
mod cli;
mod commands;
mod organizer;
mod sources;
pub use sources::LibrarySources;
mod regroup;
mod worker;
use commands::CommandReply;
pub use commands::register_commands;
pub use worker::{JOBS, Workers};

// The candidate can contain the library before the D27 migration. Keep
// the real owner and DCP handlers, but never supply an empty source snapshot.
struct AwaitingMemory;
impl Services {
    pub fn install(state: AppState, bound: Option<Self>) -> AppState {
        match bound {
            Some(services) => state.with_service(services),
            None => state.with_service(AwaitingMemory),
        }
    }
    fn resolve(state: &AppState) -> Result<std::sync::Arc<Self>> {
        if state.optional_service::<AwaitingMemory>().is_some() {
            return Err(CoreError::Legacy {
                status: 503,
                message: "D26 library / D27 memory 服务不可用".into(),
                code: Some("domain_unavailable"),
            });
        }
        state.service::<Self>()
    }
}

pub struct Services {
    pub reader: Box<dyn Sources<PgRead>>,
    pub memory: Box<dyn MemoryWrite<PgWrite>>,
    pub retrieval: Box<dyn Retrieval>,
    pub cipher: std::sync::Arc<WorkspaceCipher>,
    pub reminders: Box<dyn reminders::Reader<PgRead>>,
    pub publisher: Box<dyn reminders::Publisher<PgWrite>>,
}
macro_rules! read_route {
    ($name:literal) => {
        Route::new(
            concat!("/api/memory/library", $name),
            Timeout::Normal,
            || get(read),
        )
    };
}
macro_rules! write_route {
    ($name:literal) => {
        Route::new(
            concat!("/api/memory/library/", $name),
            Timeout::Normal,
            || post(write),
        )
        .csrf(Csrf::Json("请求来源无效"))
    };
}
pub const ROUTES: &[Route] = &[
    read_route!(""),
    read_route!("/"),
    read_route!("/shelf"),
    read_route!("/book"),
    read_route!("/collected"),
    read_route!("/toc"),
    read_route!("/memories"),
    read_route!("/unknown"),
    write_route!("close-unknown"),
    Route::new("/api/memory/library/memory", Timeout::Normal, || {
        get(detail)
    }),
    Route::new("/api/memory/library/shares", Timeout::Normal, || {
        get(read).post(write)
    })
    .csrf(Csrf::Json("请求来源无效")),
    Route::new("/api/memory/library/reminders", Timeout::Normal, || {
        get(read).post(write)
    })
    .csrf(Csrf::Json("请求来源无效")),
    Route::new("/api/memory/library/search", Timeout::Normal, || {
        post(lookup)
    })
    .csrf(Csrf::Json("请求来源无效"))
    .authenticate_only(),
    Route::new("/api/memory/library/sources", Timeout::Normal, || {
        post(lookup)
    })
    .csrf(Csrf::Json("请求来源无效"))
    .authenticate_only(),
    write_route!("options"),
    write_route!("reading-state"),
    write_route!("create-book"),
    write_route!("create-page"),
    write_route!("update-book"),
    write_route!("update-page"),
    write_route!("delete"),
    write_route!("delete-memory"),
    write_route!("memory-add"),
    write_route!("memory-save"),
    write_route!("memory-move"),
    write_route!("memory-fix"),
    write_route!("memory-delete"),
    write_route!("memory-done"),
    write_route!("project-update"),
    write_route!("project-delete"),
    write_route!("project-merge"),
    write_route!("project-unmerge"),
];
fn now(state: &AppState) -> Result<i64> {
    let time = (state.config()?.now)()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| CoreError::Internal)?;
    i64::try_from(time.as_millis()).map_err(|_| CoreError::Internal)
}
fn ok(body: Value) -> Response {
    legacy(LegacyResponse { status: 200, body })
}
fn path(p: &MatchedPath) -> &str {
    p.as_str()
        .trim_start_matches("/api/memory/library")
        .trim_start_matches('/')
}
impl Services {
    async fn read(&self, tx: &mut PgRead) -> Result<Inventory> {
        let source = self.reader.snapshot(tx).await?;
        tx.library_inventory(source, &self.cipher).await
    }
    async fn write(&self, tx: &mut PgWrite) -> Result<Inventory> {
        tx.ensure_library_settings().await?;
        let source = self.memory.snapshot(tx).await?;
        tx.library_inventory(source, &self.cipher).await
    }
    async fn inventory(&self, state: &AppState, ctx: &WorkspaceContext) -> Result<Inventory> {
        self.read(&mut state.store()?.read(ctx).await?).await
    }
}
async fn read(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    p: MatchedPath,
    LegacyQuery(q): LegacyQuery<Value>,
) -> std::result::Result<Response, ApiError> {
    if !matches!(ctx.principal(), Principal::User(_)) {
        return Err(CoreError::Forbidden.into());
    }
    let svc = Services::resolve(&state)?;
    let mut tx = state.store()?.read(&ctx).await?;
    if path(&p) == "unknown" {
        let source = svc.reader.catalog(&mut tx).await?;
        return Ok(ok(
            json!({"items":tx.library_unknown(&source,now(&state)?,None).await?}),
        ));
    }
    let mut inv = if matches!(path(&p), "shelf" | "toc" | "book" | "collected") {
        tx.library_catalog(&*svc.reader, &svc.cipher).await?
    } else {
        svc.read(&mut tx).await?
    };
    let output = match path(&p) {
        "shelf" => {
            drop(tx);
            inv.catalog(&*svc.reader)
        }
        "collected" => inv.collected(),
        "book" => {
            let id = string(&q["bookId"]);
            if let Some(b) = inv.books.iter_mut().find(|b| !b.legacy && b.id == id) {
                let range = if let Some(key) = q["page"].as_str().filter(|s| !s.is_empty()) {
                    let i = b.resolve(key, false)?;
                    i..i + 1
                } else {
                    0..b.pages.len()
                };
                tx.library_load_pages(&*svc.reader, b, range.clone())
                    .await?;
                if q["page"].as_str().is_some_and(|s| !s.is_empty()) {
                    return Ok(ok(b.detail(range.start)));
                }
            } else {
                for b in inv
                    .books
                    .iter_mut()
                    .filter(|b| Inventory::matches_book(b, id))
                {
                    tx.library_load_pages(&*svc.reader, b, 0..b.pages.len())
                        .await?;
                }
            }
            inv.render_book(&*svc.reader, id).book(&q["bookId"])?["book"].clone()
        }
        "toc" => {
            drop(tx);
            let key = string(q.get("book").unwrap_or(&q["bookId"])).trim();
            if key.is_empty() {
                return Err(error(400, "缺少知识库标识").into());
            }
            find_book(&inv.books, key, "")?
                .ok_or_else(|| error(400, format!("未找到知识库「{key}」")))?
                .toc()
        }
        "shares" => edit::shares(&inv.books, &q, false, &*svc.reader)?.1,
        name => {
            let s = inv.render(&*svc.reader);
            match name {
                "" => s.snapshot,
                "memories" => s.feed(&inv),
                "reminders" => {
                    let at = now(&state)?;
                    let prefs = tx.library_reminders(&svc.cipher).await?;
                    let mut input = svc.reminders.inputs(&mut tx, &prefs.state, at).await?;
                    insights::evaluate(
                        &inv,
                        &s,
                        &mut input,
                        &prefs.state["options"],
                        &*svc.reader,
                        at,
                    );
                    prefs.view(&inv.source.bots, &prefs.candidates(&s, &input, at), at)?
                }
                _ => return Err(CoreError::NotFound.into()),
            }
        }
    };
    Ok(ok(output))
}
fn may_ack(method: &axum::http::Method, headers: &axum::http::HeaderMap) -> bool {
    method == axum::http::Method::GET
        && !["sec-purpose", "purpose"].iter().any(|k| {
            headers.get_all(*k).iter().any(|h| {
                h.to_str()
                    .map_or(true, |v| v.to_ascii_lowercase().contains("prefetch"))
            })
        })
        && !headers.get_all("sec-fetch-site").iter().any(|h| {
            h.as_bytes()
                .trim_ascii()
                .eq_ignore_ascii_case(b"cross-site")
        })
}

async fn detail(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<core_domain::ports::Call>,
    method: axum::http::Method,
    headers: axum::http::HeaderMap,
    LegacyQuery(q): LegacyQuery<Value>,
) -> std::result::Result<Response, ApiError> {
    if !matches!(ctx.principal(), Principal::User(_)) {
        return Err(CoreError::Forbidden.into());
    }
    let svc = Services::resolve(&state)?;
    let store = state.store()?;
    let mut tx = store.read(&ctx).await?;
    let inv = svc.read(&mut tx).await?;
    let shelf = inv.render(&*svc.reader);
    let output = shelf.detail(&q["id"])?;
    let entry = shelf.entry(&q["id"])?;
    if may_ack(&method, &headers)
        && entry["matter"] == true
        && inv.initialized
        && let Some(row) = inv.readings.get(string(&entry["chapter"]))
        && row["saved"] == true
        && let Some(chapter) = shelf
            .views
            .iter()
            .flat_map(|v| array(&v["book"]["chapters"]))
            .find(|c| c["id"] == entry["chapter"] && c["revision"] != row["seen_revision"])
        && tx.library_writer_active().await.unwrap_or(false)
    {
        drop(tx);
        // Legacy open-to-ack is best effort. Never overwrite a newer read
        // or wait for a writer just to open an existing bookmark.
        let _ = tokio::time::timeout(Duration::from_millis(150), async {
            let fence = ctx.claim(store, &call).await?;
            let mut writer = store.write(&ctx, &fence).await?;
            writer
                .library_ack_matter(chapter, row["seen_revision"].as_str())
                .await?;
            writer.commit().await
        })
        .await;
    }
    Ok(ok(output))
}
async fn write(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    p: MatchedPath,
    input: LegacyJson<Value>,
) -> std::result::Result<Response, ApiError> {
    if !matches!(ctx.principal(), Principal::User(_)) {
        return Err(CoreError::Forbidden.into());
    }
    let svc = Services::resolve(&state)?;
    let at = now(&state)?;
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    let body = &input.value;
    let op = path(&p);
    if op == "close-unknown" {
        if body["confirmed"] != true {
            return Err(CoreError::Invalid.into());
        }
        let key = text(&body["key"], 64)?;
        tx.ensure_library_settings().await?;
        let source = svc.memory.catalog(&mut tx).await?;
        tx.library_close_unknown(&source, key, at).await?;
        tx.commit().await?;
        return Ok(ok(json!({"ok":true})));
    }
    let inv = if op == "reading-state" {
        tx.ensure_library_settings().await?;
        tx.library_catalog(&*svc.memory, &svc.cipher).await?
    } else {
        svc.write(&mut tx).await?
    };
    let output = match op {
        "options" => tx.library_options(body).await?,
        "reading-state" => {
            tx.library_reading(&inv.reading_view(&*svc.memory, body), body, at)
                .await?
        }
        "shares" => tx.library_share(&inv, &*svc.memory, body, at).await?,
        "reminders" => {
            let mut prefs = tx.library_reminders(&svc.cipher).await?;
            let s = inv.render(&*svc.memory);
            let mut before = svc.publisher.inputs(&mut tx, &prefs.state, at).await?;
            insights::evaluate(
                &inv,
                &s,
                &mut before,
                &prefs.state["options"],
                &*svc.memory,
                at,
            );
            let view = prefs.view(&inv.source.bots, &prefs.candidates(&s, &before, at), at)?;
            prefs.update(body, &view, &*svc.memory, at)?;
            tx.library_save_reminders(&mut prefs, &svc.cipher, at)
                .await?;
            let mut after = svc.publisher.inputs(&mut tx, &prefs.state, at).await?;
            insights::evaluate(
                &inv,
                &s,
                &mut after,
                &prefs.state["options"],
                &*svc.memory,
                at,
            );
            prefs.view(&inv.source.bots, &prefs.candidates(&s, &after, at), at)?
        }
        "delete-memory" => {
            if !string(&body["id"]).starts_with("memory:") {
                return Err(error(400, "自动记忆标识无效").into());
            }
            svc.memory.write_memory(&mut tx, op, body).await?
        }
        "memory-save" => {
            let saved = body["saved"]
                .as_bool()
                .ok_or_else(|| error(400, "收藏状态无效"))?;
            tx.library_mark_seen(&inv.render(&*svc.memory), &body["id"], Some(saved))
                .await?;
            json!({"ok":true})
        }
        "create-book" | "create-page" | "update-book" | "update-page" | "delete" => {
            tx.library_edit(
                &inv,
                &*svc.memory,
                Edit {
                    op,
                    body,
                    actor: "owner",
                    at,
                },
            )
            .await?
            .http
        }
        _ => tx.library_memory(&inv, &*svc.memory, op, body, at).await?,
    };
    tx.commit().await?;
    Ok(ok(output))
}
async fn lookup(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    p: MatchedPath,
    input: LegacyJson<Value>,
) -> std::result::Result<Response, ApiError> {
    if !matches!(ctx.principal(), Principal::User(_)) {
        return Err(CoreError::Forbidden.into());
    }
    let svc = Services::resolve(&state)?;
    if path(&p) == "sources" {
        let id = string(&input.value["bookId"]);
        let mut tx = state.store()?.read(&ctx).await?;
        let mut inv = tx.library_catalog(&*svc.reader, &svc.cipher).await?;
        for b in inv
            .books
            .iter_mut()
            .filter(|b| Inventory::matches_book(b, id))
        {
            tx.library_load_pages(&*svc.reader, b, 0..b.pages.len())
                .await?;
        }
        drop(tx);
        return Ok(ok(inv
            .render_book(&*svc.reader, id)
            .sources(&input.value)?));
    }
    let s = svc.inventory(&state, &ctx).await?.render(&*svc.reader);
    let q = text(&input.value["query"], 200)?;
    let mut hits = s.search(q, &[]);
    if hits.len() < 5 && q.chars().count() >= 2 {
        let response = crate::domains::memory::Providers::timeout(
            Duration::from_secs(3),
            svc.search(&state, &ctx, q, None, 10),
        )
        .await;
        let mut ids = vec![];
        if let Ok(Ok(result)) = response
            && result["vector"] == true
        {
            ids.extend(
                array(&result["hits"])
                    .iter()
                    .map(|v| string(&v["documentId"]).to_owned()),
            )
        }
        hits = svc
            .inventory(&state, &ctx)
            .await?
            .render(&*svc.reader)
            .search(q, &ids)
    }
    Ok(ok(json!({"hits":hits})))
}
impl Services {
    async fn hydrate(
        &self,
        tx: &mut PgRead,
        inv: &mut Inventory,
        ids: &std::collections::HashSet<String>,
    ) -> Result<()> {
        for b in &mut inv.books {
            b.pages.retain(|p| ids.contains(&p.id));
            if !b.pages.is_empty() {
                tx.library_load_pages(&*self.reader, b, 0..b.pages.len())
                    .await?
            }
        }
        inv.books.retain(|b| !b.pages.is_empty());
        Ok(())
    }
    async fn live_hits(
        &self,
        state: &AppState,
        ctx: &WorkspaceContext,
        hits: &[search::Hit],
    ) -> Result<std::collections::HashSet<String>> {
        let mut tx = state.store()?.read(ctx).await?;
        let mut input = self.reader.catalog(&mut tx).await?;
        let ids = hits
            .iter()
            .map(|h| string(&h.value["documentId"]).to_owned())
            .collect::<std::collections::HashSet<_>>();
        input.documents.retain(|d| ids.contains(&d.page.id));
        let mut inv = tx.library_inventory(input, &self.cipher).await?;
        self.hydrate(&mut tx, &mut inv, &ids).await?;
        Ok(inv
            .books
            .iter()
            .flat_map(|b| b.pages.iter().map(move |p| search::stamp(b, p)))
            .collect())
    }
    pub(crate) async fn search(
        &self,
        state: &AppState,
        ctx: &WorkspaceContext,
        query: &str,
        scope: Option<&str>,
        limit: usize,
    ) -> Result<Value> {
        let q = clip(query.trim(), 500);
        let mut degraded = vec![];
        let vectors = match self.retrieval.embed(&[q.to_owned()]).await {
            Ok(v) => v,
            Err(_) => {
                degraded.push("embedding");
                None
            }
        };
        let vector = vectors
            .as_ref()
            .and_then(|v| v.first())
            .filter(|v| v.valid());
        let mut tx = state.store()?.read(ctx).await?;
        let source = self.reader.catalog(&mut tx).await?;
        let mut inv = tx.library_inventory(source, &self.cipher).await?;
        if let Some(key) = scope {
            inv.books.retain(|b| b.scope == "workspace");
            if !key.is_empty() {
                let target = find_book(&inv.books, key, "")?.map(|b| b.id.clone());
                inv.books.retain(|b| Some(&b.id) == target.as_ref())
            }
        }
        let ids = inv
            .books
            .iter()
            .flat_map(|b| b.pages.iter().map(|p| p.id.clone()))
            .collect::<Vec<_>>();
        let lexical = self.reader.lexical_pages(&mut tx, q, &ids).await?;
        let mut scan = search::PageScan::default();
        // A legacy page can have chunk vectors without a document vector.
        // Select it before fetching bodies. Recheck all line hashes below.
        let mut chunk_rank = Vec::new();
        if let Some(vec) = vector {
            for batch in ids.chunks(128) {
                let rows = self.reader.page_vectors(&mut tx, batch, vec).await?;
                scan.batch(batch, rows, vec, &*self.retrieval);
                let mut best = HashMap::<String, f64>::new();
                for row in tx.library_vectors(batch, vec).await? {
                    if let Some(score) = self
                        .retrieval
                        .similarity(vec, &row.bytes)
                        .filter(|n| n.is_finite())
                    {
                        best.entry(row.id)
                            .and_modify(|n| *n = n.max(score))
                            .or_insert(score);
                    }
                }
                chunk_rank.extend(
                    batch
                        .iter()
                        .filter_map(|id| best.get(id).map(|score| (id.clone(), *score))),
                );
                chunk_rank.sort_by(|a, b| b.1.total_cmp(&a.1));
                chunk_rank.truncate(50);
            }
        }
        let selected = lexical
            .iter()
            .take(40)
            .cloned()
            .chain(scan.ids().map(String::from))
            .chain(chunk_rank.into_iter().map(|v| v.0))
            .collect();
        self.hydrate(&mut tx, &mut inv, &selected).await?;
        let mut dense = HashMap::<(String, i64), f64>::new();
        if let Some(vec) = vector {
            let docs = inv.books.iter().flat_map(|b| &b.pages).collect::<Vec<_>>();
            let ids = docs.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
            for (id, score) in scan.verified(&docs) {
                dense.insert((id, -1), score);
            }
            let expected = docs
                .iter()
                .flat_map(|p| {
                    work::lines(
                        &p.title,
                        &p.summary,
                        array(&p.matter.as_ref().unwrap_or(&Value::Null)["aliases"]),
                        Some(&p.content),
                        &*self.reader,
                    )
                    .into_iter()
                    .map(move |l| ((p.id.clone(), l.chunk, l.line), hash(&l.text)))
                })
                .collect::<HashMap<_, _>>();
            for v in tx.library_vectors(&ids, vec).await? {
                if expected.get(&(v.id.clone(), v.chunk, v.line)) != Some(&v.digest) {
                    continue;
                }
                if let Some(score) = self
                    .retrieval
                    .similarity(vec, &v.bytes)
                    .filter(|n| n.is_finite())
                {
                    dense
                        .entry((v.id, v.chunk))
                        .and_modify(|n| *n = n.max(score))
                        .or_insert(score);
                }
            }
        }
        drop(tx);
        let mut hits = search::candidates(&inv.books, q, &*self.retrieval, &dense, &lexical);
        let mut scores = None;
        // Local scoring can take long enough for a revocation to commit. Take
        // a fresh snapshot before disclosing candidate text to the reranker.
        if !hits.is_empty() {
            let live = self.live_hits(state, ctx, &hits).await?;
            hits.retain(|h| live.contains(&h.hash));
        }
        if !hits.is_empty() {
            let texts = hits.iter().map(|h| h.rerank.clone()).collect::<Vec<_>>();
            match self.retrieval.rerank(q, &texts).await {
                Ok(v) => scores = v,
                Err(_) => degraded.push("rerank"),
            }
            let live = self.live_hits(state, ctx, &hits).await?;
            if let Some(values) = scores.as_mut()
                && values.len() == hits.len()
            {
                let mut i = 0;
                values.retain(|_| {
                    let keep = live.contains(&hits[i].hash);
                    i += 1;
                    keep
                });
            } else {
                scores = None
            }
            hits.retain(|h| live.contains(&h.hash));
        }
        Ok(search::finish(
            hits,
            scores,
            vector.is_some(),
            limit,
            degraded,
        ))
    }
}

/// D03 calls this again immediately before sending an asynchronous push.
pub async fn can_notify(
    state: &AppState,
    ctx: &WorkspaceContext,
    bot: &str,
    source: &str,
) -> Result<bool> {
    let svc = Services::resolve(state)?;
    let at = now(state)?;
    let mut tx = state.store()?.read(ctx).await?;
    let inv = svc.read(&mut tx).await?;
    if !inv.source.bots.iter().any(|b| b["id"] == bot) {
        return Ok(false);
    }
    let prefs = tx.library_reminders(&svc.cipher).await?;
    let mut inputs = svc.reminders.inputs(&mut tx, &prefs.state, at).await?;
    let shelf = inv.render(&*svc.reader);
    insights::evaluate(
        &inv,
        &shelf,
        &mut inputs,
        &prefs.state["options"],
        &*svc.reader,
        at,
    );
    prefs.can_notify(bot, source, &prefs.candidates(&shelf, &inputs, at), at)
}

#[cfg(test)]
pub(crate) mod tests;
