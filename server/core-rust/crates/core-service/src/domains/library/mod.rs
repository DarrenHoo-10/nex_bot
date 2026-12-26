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
mod worker;
pub use cli::{CliContext, kb};
pub use worker::{JOBS, Workers};

pub struct Services {
    pub reader: Box<dyn Sources<PgRead>>,
    pub memory: Box<dyn MemoryWrite<PgWrite>>,
    pub retrieval: Box<dyn Retrieval>,
    pub cipher: WorkspaceCipher,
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
    Route::new("/api/memory/library/memory", Timeout::Normal, || {
        get(detail)
    })
    .write(),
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
        tx.library_lock().await?;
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
    owner(&ctx, false)?;
    let svc = state.service::<Services>()?;
    let mut tx = state.store()?.read(&ctx).await?;
    let inv = svc.read(&mut tx).await?;
    let output = match path(&p) {
        "toc" => {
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
                "shelf" => s.shelf,
                "book" => s.book(&q["bookId"])?["book"].clone(),
                "collected" => s.collected,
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
// As in memory-feed.ts, opening a matter acknowledges an existing bookmark.
async fn detail(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    LegacyQuery(q): LegacyQuery<Value>,
) -> std::result::Result<Response, ApiError> {
    owner(&ctx, false)?;
    let svc = state.service::<Services>()?;
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    let s = svc.write(&mut tx).await?.render(&*svc.memory);
    let output = s.detail(&q["id"])?;
    tx.library_mark_seen(&s, &q["id"], None).await?;
    tx.commit().await?;
    Ok(ok(output))
}
async fn write(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    p: MatchedPath,
    input: LegacyJson<Value>,
) -> std::result::Result<Response, ApiError> {
    owner(&ctx, false)?;
    let svc = state.service::<Services>()?;
    let at = now(&state)?;
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    let inv = svc.write(&mut tx).await?;
    let body = &input.value;
    let op = path(&p);
    let output = match op {
        "options" => tx.library_options(body).await?,
        "reading-state" => {
            tx.library_reading(&inv.render(&*svc.memory), body, at)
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
    owner(&ctx, false)?;
    let svc = state.service::<Services>()?;
    let s = svc.inventory(&state, &ctx).await?.render(&*svc.reader);
    if path(&p) == "sources" {
        return Ok(ok(s.sources(&input.value)?));
    }
    let q = text(&input.value["query"], 200)?;
    let mut hits = s.search(q, &[]);
    if hits.len() < 5 && q.chars().count() >= 2 {
        let response = tokio::time::timeout(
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
    async fn search(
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
        let mut inv = self.read(&mut tx).await?;
        if let Some(key) = scope {
            inv.books.retain(|b| b.scope == "workspace");
            if !key.is_empty() {
                let target = find_book(&inv.books, key, "")?.map(|b| b.id.clone());
                inv.books.retain(|b| Some(&b.id) == target.as_ref())
            }
        }
        let mut dense = HashMap::<(String, i64), f64>::new();
        if let Some(vec) = vector {
            let docs = inv.books.iter().flat_map(|b| &b.pages).collect::<Vec<_>>();
            let ids = docs.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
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
        let mut hits = search::candidates(&inv.books, q, &*self.retrieval, &dense);
        let mut scores = None;
        // Local scoring can take long enough for a revocation to commit. Take
        // a fresh snapshot before disclosing candidate text to the reranker.
        if !hits.is_empty() {
            let current = self.inventory(state, ctx).await?;
            let live = current
                .books
                .iter()
                .flat_map(|b| b.pages.iter().map(move |p| search::stamp(b, p)))
                .collect::<std::collections::HashSet<_>>();
            hits.retain(|h| live.contains(&h.hash));
        }
        if !hits.is_empty() {
            let texts = hits.iter().map(|h| h.rerank.clone()).collect::<Vec<_>>();
            match self.retrieval.rerank(q, &texts).await {
                Ok(v) => scores = v,
                Err(_) => degraded.push("rerank"),
            }
            let current = self.inventory(state, ctx).await?;
            let live = current
                .books
                .iter()
                .flat_map(|b| b.pages.iter().map(move |p| search::stamp(b, p)))
                .collect::<std::collections::HashSet<_>>();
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
    let svc = state.service::<Services>()?;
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
mod tests;
