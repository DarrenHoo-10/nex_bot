use super::*;
use crate::http::{self, Config, RequestAuth};
use axum::{
    body::{Body, to_bytes},
    http::{Request, request::Parts},
};
use core_domain::{
    CoreError, Result,
    access::{
        Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification, WorkspaceContext,
    },
    ports::{Authorize, Call},
};
use core_store::postgres::fixture::{call, isolated};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::{sync::Arc, time::SystemTime};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use uuid::Uuid;

struct Auth(Uuid);

impl GrantVerifier for Auth {
    async fn verify(&self, request: Verification<'_>, _: &Call) -> Result<Grant> {
        if request.signed.signature != b"fixture" {
            return Err(CoreError::Unauthorized);
        }
        if request.envelope.route == "JOB /recovery" || request.envelope.route == "CLI /kb" {
            let is_cli = request.envelope.route == "CLI /kb";
            return Ok(request.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                if is_cli {
                    Principal::Device("device".into())
                } else {
                    Principal::Job("example".into())
                },
                Default::default(),
                1,
                None,
            ));
        }
        let session_id = request
            .envelope
            .session_id
            .as_deref()
            .ok_or(CoreError::Unauthorized)?;
        let id = match session_id {
            "owner" => "local-owner",
            "member" => "member",
            _ => return Err(CoreError::Unauthorized),
        };
        Ok(request.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::User(id.into()),
            Default::default(),
            1,
            Some(Session {
                id: session_id.into(),
                version: 1,
            }),
        ))
    }
}
impl RequestAuth for Auth {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        parts: &'a Parts,
        call: &'a Call,
    ) -> BoxFuture<'a, Result<WorkspaceContext>> {
        Box::pin(async move {
            let session_id = parts
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .ok_or(CoreError::Unauthorized)?;
            let raw = serde_json::to_vec(&RouteEnvelope {
                version: ROUTE_VERSION,
                wid: self.0,
                target: Target::Workspace,
                route: format!("{} {}", parts.method, route.0),
                session_id: Some(session_id.into()),
                session_version: Some(1),
                cut_epoch: 1,
                request_id: Uuid::from_u128(42),
                deadline: i64::MAX,
                nonce: "fixture".into(),
            })
            .map_err(|_| CoreError::Internal)?;
            self.check(
                SignedEnvelope {
                    raw: &raw,
                    signature: b"fixture",
                },
                parts.method.as_str(),
                route,
                call,
            )
            .await
        })
    }
}
#[derive(Default)]
struct IndexFixture {
    page_rows: usize,
    page_batches: usize,
    positions: HashMap<String, usize>,
    materials: Vec<Value>,
    notes: Vec<Value>,
    embedded: Vec<String>,
    embed_gate: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    match_text: Option<String>,
    reads: usize,
    change_on_embed: Option<fn(&mut Vec<Value>)>,
    page_locks: Option<Uuid>,
    blocked_moves: std::collections::HashSet<String>,
    ordinary_access_only: bool,
    disabled: Arc<std::sync::atomic::AtomicBool>,
    reject_merge: bool,
    locked_members: Option<Vec<(String, i64)>>,
    require_read_search: bool,
    compose_bot: Option<String>,
    repositories: Vec<String>,
    catalog_writes: Arc<std::sync::atomic::AtomicUsize>,
}

#[derive(Default, Clone)]
struct Memory(
    Arc<std::sync::Mutex<Vec<(String, Page)>>>,
    Arc<std::sync::Mutex<Vec<Value>>>,
    Arc<std::sync::atomic::AtomicUsize>,
    Arc<std::sync::atomic::AtomicBool>,
    Arc<std::sync::atomic::AtomicBool>,
    Arc<std::sync::atomic::AtomicBool>,
    Arc<std::sync::Mutex<IndexFixture>>,
);
impl Policy for Memory {
    fn sensitive_words(&self, s: &str) -> Vec<String> {
        if s.contains("财务") {
            vec!["财务".into()]
        } else {
            vec![]
        }
    }
    fn looks_secret(&self, s: &str) -> bool {
        s.contains("FAKE-SECRET")
    }
    fn permission_memory(&self, _: &str) -> bool {
        false
    }
}
impl<T: Send> Sources<T> for Memory {
    fn organizer_access(&self) -> bool {
        !self.6.lock().unwrap().ordinary_access_only
    }
    fn catalog<'a>(&'a self, tx: &'a mut T) -> Reply<'a, Snapshot> {
        Box::pin(async move {
            if std::any::type_name::<T>() == std::any::type_name::<PgWrite>() {
                self.6
                    .lock()
                    .unwrap()
                    .catalog_writes
                    .fetch_add(1, Ordering::SeqCst);
            }
            let mut s = self.snapshot(tx).await?;
            for d in &mut s.documents {
                d.page.content = String::new();
            }
            s.materials.clear();
            for n in &mut s.notes {
                n.as_object_mut().unwrap().remove("content");
            }
            Ok(s)
        })
    }
    fn note_index_input<'a>(
        &'a self,
        _: &'a mut T,
        id: &'a str,
    ) -> Reply<'a, Option<NoteIndexInput>> {
        Box::pin(async move {
            let mut state = self.6.lock().unwrap();
            state.reads += 1;
            Ok(state
                .notes
                .iter()
                .find(|n| n["id"] == id && n["hidden"] != true)
                .map(|n| NoteIndexInput {
                    id: id.into(),
                    version: n["version"].as_i64().unwrap(),
                    title: string(&n["title"]).into(),
                    first_line: string(&n["content"])
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .into(),
                    aliases: array(&n["aliases"])
                        .iter()
                        .map(|v| string(v).to_owned())
                        .collect(),
                    sensitivity: string(&n["sensitivity"]).into(),
                }))
        })
    }
    fn pages<'a>(&'a self, tx: &'a mut T, ids: &'a [String]) -> Reply<'a, Vec<Document>> {
        Box::pin(async move {
            {
                let docs = self.0.lock().unwrap();
                let mut f = self.6.lock().unwrap();
                f.page_rows += ids.len();
                f.page_batches += 1;
                if !f.positions.is_empty() {
                    return Ok(ids
                        .iter()
                        .filter_map(|id| {
                            let (book, page) = docs.get(*f.positions.get(id)?)?;
                            Some(Document {
                                book_id: Some(book.clone()),
                                scope: "workspace".into(),
                                bot_id: None,
                                bot_name: None,
                                page: page.clone(),
                            })
                        })
                        .collect());
                }
            }
            Ok(self
                .snapshot(tx)
                .await?
                .documents
                .into_iter()
                .filter(|d| ids.contains(&d.page.id))
                .collect())
        })
    }
    fn lexical_pages<'a>(
        &'a self,
        _: &'a mut T,
        q: &'a str,
        ids: &'a [String],
    ) -> Reply<'a, Vec<String>> {
        Box::pin(async move {
            if self.6.lock().unwrap().require_read_search {
                assert_eq!(std::any::type_name::<T>(), std::any::type_name::<PgRead>());
            }
            Ok(self
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, p)| {
                    ids.contains(&p.id) && (p.title.contains(q) || p.content.contains(q))
                })
                .take(40)
                .map(|(_, p)| p.id.clone())
                .collect())
        })
    }
    fn page_vectors<'a>(
        &'a self,
        _: &'a mut T,
        _: &'a [String],
        _: &'a Vector,
    ) -> Reply<'a, Vec<search::PageVector>> {
        let rows = if self.4.load(Ordering::SeqCst) {
            self.0
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, p)| p.slug == "index")
                .map(|(_, p)| search::PageVector {
                    id: p.id.clone(),
                    digest: search::document_digest(&p.title, &p.content),
                    model: "demo".into(),
                    dims: 1,
                    bytes: 0.8f32.to_le_bytes().to_vec(),
                })
                .collect()
        } else {
            vec![]
        };
        Box::pin(async move { Ok(rows) })
    }
    fn snapshot<'a>(&'a self, _: &'a mut T) -> Reply<'a, Snapshot> {
        Box::pin(async move {
            let documents = self
                .0
                .lock()
                .unwrap()
                .iter()
                .map(|(id, p)| Document {
                    scope: if id == "private" { "bot" } else { "workspace" }.into(),
                    bot_id: (id == "private").then(|| "b".into()),
                    bot_name: None,
                    book_id: Some(id.clone()),
                    page: p.clone(),
                })
                .collect();
            let fixture = self.6.lock().unwrap();
            Ok(Snapshot {
                materials: fixture.materials.clone(),
                compose_bot: fixture.compose_bot.clone(),
                repositories: fixture.repositories.clone(),
                workspace: "w".into(),
                owner_user_id: "local-owner".into(),
                enabled: !fixture.disabled.load(Ordering::SeqCst),
                bots: vec![json!({"id":"b","name":"Bot"})],
                documents,
                notes: fixture
                    .notes
                    .iter()
                    .filter(|n| n["hidden"] != true)
                    .cloned()
                    .collect(),
                ..Default::default()
            })
        })
    }
}
impl MemoryWrite<PgWrite> for Memory {
    fn document_ids_after<'a>(
        &'a self,
        _: &'a mut PgWrite,
        after: &'a str,
        limit: usize,
    ) -> Reply<'a, Vec<String>> {
        Box::pin(async move {
            let mut ids = self
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, p)| p.id.as_str() > after && !p.content.is_empty())
                .map(|(_, p)| p.id.clone())
                .collect::<Vec<_>>();
            ids.sort();
            ids.truncate(limit);
            Ok(ids)
        })
    }
    fn note_ids_after<'a>(
        &'a self,
        _: &'a mut PgWrite,
        after: &'a str,
        limit: usize,
    ) -> Reply<'a, Vec<String>> {
        Box::pin(async move {
            let mut ids = self
                .6
                .lock()
                .unwrap()
                .notes
                .iter()
                .filter(|n| n["hidden"] != true && string(&n["id"]) > after)
                .map(|n| string(&n["id"]).to_owned())
                .collect::<Vec<_>>();
            ids.sort();
            ids.truncate(limit);
            Ok(ids)
        })
    }
    fn lock_delete_target<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        whole: bool,
    ) -> Reply<'a, Vec<(String, i64)>> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            if let Some(locked) = self.6.lock().unwrap().locked_members.clone() {
                return Ok(locked);
            }
            let mut members = self
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|(book, p)| if whole { book == id } else { p.id == id })
                .map(|(_, p)| (p.id.clone(), p.version))
                .collect::<Vec<_>>();
            members.sort_unstable();
            Ok(members)
        })
    }
    fn delete_book_pages<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        book: &'a str,
        members: &'a [(&'a str, i64)],
        _: &'a str,
        _: i64,
    ) -> Reply<'a, ()> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            let mut docs = self.0.lock().unwrap();
            let actual = docs
                .iter()
                .filter(|(id, _)| id == book)
                .map(|(_, p)| (p.id.as_str(), p.version))
                .collect::<HashMap<_, _>>();
            if actual.len() != members.len()
                || members.iter().any(|(k, v)| actual.get(k) != Some(v))
            {
                return Err(CoreError::Conflict);
            }
            docs.retain(|(id, _)| id != book);
            Ok(())
        })
    }
    fn automatic_body<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: i64,
    ) -> Reply<'a, Option<String>> {
        Box::pin(async { Ok(None) })
    }
    fn change<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        change: Change<'a>,
        _: &'a str,
        _: i64,
    ) -> Reply<'a, ()> {
        Box::pin(async move {
            // Stand in for D27's row lock using the same PgWrite and a
            // real FOR UPDATE, before changing the fixture's in-memory copy.
            let ticket = self.6.lock().unwrap().page_locks;
            if let Some(ticket) = ticket
                && let Change::Put { page, .. } | Change::Move { page, .. } = &change
                && page.slug.starts_with("page-")
            {
                tx.library_draft_flight(&page.slug, ticket).await?;
            }
            if let Change::Move { page, .. } = &change
                && self.6.lock().unwrap().blocked_moves.contains(&page.id)
            {
                return Err(CoreError::Busy);
            }
            let mut docs = self.0.lock().unwrap();
            match change {
                Change::Put {
                    page,
                    book,
                    previous,
                } => {
                    if self.3.swap(false, Ordering::SeqCst) {
                        return Err(CoreError::Busy);
                    }
                    if let Some((_, old)) = docs.iter_mut().find(|(_, p)| p.id == page.id) {
                        if Some(old.version) != previous {
                            return Err(CoreError::Conflict);
                        }
                        *old = page.clone();
                    } else {
                        docs.push((book.id.clone(), page.clone()))
                    }
                }
                Change::Move {
                    page,
                    book_id,
                    slug,
                    order,
                } => {
                    let (id, p) = docs.iter_mut().find(|(_, p)| p.id == page.id).unwrap();
                    *id = book_id.into();
                    p.slug = slug.into();
                    p.page_order = order;
                }
                Change::Delete { page } => docs.retain(|(_, p)| p.id != page.id),
                Change::Share { page, level } => {
                    let (_, p) = docs.iter_mut().find(|(_, p)| p.id == page.id).unwrap();
                    p.access_level = level.into();
                    p.summary.clear()
                }
            }
            Ok(())
        })
    }
    fn write_memory<'a>(
        &'a self,
        _: &'a mut PgWrite,
        op: &'a str,
        v: &'a Value,
    ) -> Reply<'a, Value> {
        Box::pin(async move {
            if !matches!(
                op,
                "project-merge-notes"
                    | "project-move-notes"
                    | "project-delete-notes"
                    | "project-unmerge-notes"
            ) {
                return Err(CoreError::Invalid);
            }
            if op == "project-merge-notes" && self.6.lock().unwrap().reject_merge {
                return Err(CoreError::Invalid);
            }
            self.1.lock().unwrap().push(json!([op, v]));
            Ok(json!({"ok":true}))
        })
    }
}
impl<T> reminders::Reader<T> for Memory {
    fn inputs<'a>(&'a self, _: &'a mut T, _: &'a Value, _: i64) -> Reply<'a, reminders::Inputs> {
        Box::pin(async { Ok(Default::default()) })
    }
}
impl reminders::Publisher<PgWrite> for Memory {
    fn review<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: usize, _: usize) -> Reply<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn publish<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
        _: &'a str,
        _: i64,
    ) -> Reply<'a, bool> {
        Box::pin(async { Ok(true) })
    }
}
impl Retrieval for Memory {
    fn lexical(&self, q: &str, fields: &[(&str, &str)], weight: u8) -> Vec<usize> {
        assert!(matches!(weight, 2 | 4));
        fields
            .iter()
            .enumerate()
            .filter_map(|(i, (t, c))| (t.contains(q) || c.contains(q)).then_some(i))
            .collect()
    }
    fn similarity(&self, _: &Vector, stored: &[u8]) -> Option<f64> {
        Some(f32::from_le_bytes(stored.try_into().ok()?) as f64)
    }
    fn embed<'a>(&'a self, texts: &'a [String]) -> Reply<'a, Option<Vec<Vector>>> {
        self.2.fetch_add(1, Ordering::SeqCst);
        {
            let mut state = self.6.lock().unwrap();
            state.embedded.extend_from_slice(texts);
            if let Some(change) = state.change_on_embed.take() {
                change(&mut state.notes);
            }
        }
        if self.5.load(Ordering::SeqCst) {
            return Box::pin(async { Err(CoreError::Timeout) });
        }
        if self.4.load(Ordering::SeqCst) {
            let match_text = self.6.lock().unwrap().match_text.clone();
            let gate = self.6.lock().unwrap().embed_gate.take();
            return Box::pin(async move {
                if let Some((started, resume)) = gate {
                    started.notify_one();
                    resume.notified().await;
                }
                Ok(Some(
                    texts
                        .iter()
                        .map(|text| Vector {
                            model: "demo".into(),
                            values: vec![
                                if match_text.as_ref().is_none_or(|needle| needle == text) {
                                    1.0
                                } else {
                                    0.1
                                },
                            ],
                        })
                        .collect(),
                ))
            });
        }
        Box::pin(async {
            tokio::task::yield_now().await;
            Ok(None)
        })
    }
    fn rerank<'a>(&'a self, q: &'a str, texts: &'a [String]) -> Reply<'a, Option<Vec<f64>>> {
        Box::pin(async move {
            if q == "撤回测试" {
                tokio::task::yield_now().await;
                self.0
                    .lock()
                    .unwrap()
                    .retain(|(_, p)| !p.content.contains(q));
                return Ok(Some(vec![1.; texts.len()]));
            }
            Ok(None)
        })
    }
}
async fn send(app: &axum::Router, user: &str, route: &str, body: Value) -> (u16, Value) {
    let path = format!("/api/memory/library{route}");
    let req = if body.is_null() {
        Request::get(path)
    } else {
        Request::post(path)
    };
    let reply = app
        .clone()
        .oneshot(
            req.header("authorization", user)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let code = reply.status().as_u16();
    let bytes = to_bytes(reply.into_body(), 2_000_000).await.unwrap();
    (code, serde_json::from_slice(&bytes).unwrap())
}
#[tokio::test]
async fn library_owner_http_and_conflicting_edits() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let auth = Arc::new(Auth(db.wid));
        let req = Request::get("/api/memory/library")
            .header("authorization", "owner")
            .body(())
            .unwrap();
        let ctx = auth
            .authorize(RouteId("/api/memory/library"), &req.into_parts().0, &call())
            .await
            .unwrap();
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let m = Memory::default();
        let state = AppState::new(
            CancellationToken::new(),
            Config {
                core_id: "test".into(),
                now: SystemTime::now,
            },
            store,
            auth,
        )
        .with_service(Services {
            reader: Box::new(m.clone()),
            memory: Box::new(m.clone()),
            cipher: WorkspaceCipher::from_root(&[42; 32], None).unwrap(),
            retrieval: Box::new(m.clone()),
            reminders: Box::new(m.clone()),
            publisher: Box::new(m.clone()),
        });
        let app = http::router(&[ROUTES], state.clone());
        assert_eq!(send(&app, "member", "", Value::Null).await.0, 403);
        assert_eq!(send(&app, "", "", Value::Null).await.0, 401);
        assert_eq!(
            send(
                &app,
                "owner",
                "/create-book",
                json!({"title":"FAKE-SECRET"})
            )
            .await
            .0,
            400
        );
        let (status, created) = send(
            &app,
            "owner",
            "/create-book",
            json!({"title":"书架","slug":"guide","indexContent":"见 [[abc|正文]]"}),
        )
        .await;
        assert_eq!(status, 200, "{created}");
        let book = &created["bookId"];
        let (status, page) = send(
            &app,
            "owner",
            "/create-page",
            json!({"book":book,"title":"财务","slug":"abc","content":"原始文字"}),
        )
        .await;
        assert_eq!(status, 200, "{page}");
        let id = &page["documentId"];
        let (_, toc) = send(&app, "owner", "/toc?book=guide", Value::Null).await;
        assert_eq!(toc["pages"][1]["backLinkCount"], 1, "{toc}");
        let (_, shelf) = send(&app, "owner", "/shelf", Value::Null).await;
        assert_eq!(shelf["needsBaseline"], true, "{shelf}");
        for _ in 0..2 {
            assert_eq!(
                send(
                    &app,
                    "owner",
                    "/reading-state",
                    json!({"initialize":shelf["revision"]})
                )
                .await
                .0,
                200
            )
        }
        let (_, view) = send(
            &app,
            "owner",
            &format!("/book?bookId={}", string(book)),
            Value::Null,
        )
        .await;
        assert_eq!(view["revision"], shelf["books"][0]["revision"]);
        let (status, single) = send(
            &app,
            "owner",
            &format!("/book?bookId={}&page=abc", string(book)),
            Value::Null,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(single["content"], "原始文字");
        assert_eq!(single["backLinks"][0]["pageSlug"], "index");
        let chapter = &view["chapters"][1];
        assert_eq!(chapter["unread"], false);
        let state_body = json!({"bookId":book,"chapterId":chapter["id"],"revision":chapter["revision"],"saved":true,"seen":true,"position":{"blockId":chapter["blocks"][0]["id"],"offset":0.4}});
        assert_eq!(
            send(&app, "owner", "/reading-state", state_body.clone())
                .await
                .0,
            200
        );
        let update = |v: &str| json!({"book":book,"page":id,"content":v,"expectedVersion":1});
        let (a, b) = tokio::join!(
            send(&app, "owner", "/update-page", update("新段落一")),
            send(&app, "owner", "/update-page", update("新段落二"))
        );
        let mut codes = [a.0, b.0];
        codes.sort();
        assert_eq!(codes, [200, 409], "{a:?} {b:?}");
        assert_eq!(
            send(&app, "owner", "/reading-state", state_body).await.0,
            409
        );
        assert_eq!(
            send(
                &app,
                "owner",
                "/sources",
                json!({"bookId":book,"revision":view["revision"]})
            )
            .await
            .0,
            409
        );
        let share = json!({"documentId":id,"accessLevel":"L1"});
        assert_eq!(send(&app, "owner", "/shares", share).await.0, 409);
        for level in ["L1", "L3"] {
            assert_eq!(
                send(
                    &app,
                    "owner",
                    "/shares",
                    json!({"documentId":id,"level":level,"confirmed":true})
                )
                .await
                .0,
                200
            )
        }
        let (_, hits) = send(&app, "owner", "/search", json!({"query":"段落"})).await;
        assert_eq!(array(&hits["hits"]).len(), 1, "{hits}");
        let prefs = json!({"version":0,"enabled":true,"botId":"b","hour":10,"days":3,"timeZone":"Asia/Shanghai","focus":"财务"});
        let (status, res) = send(&app, "owner", "/reminders", prefs.clone()).await;
        assert_eq!(status, 200, "{res}");
        assert_eq!(res["items"][0]["high"], true);
        assert_eq!(send(&app, "owner", "/reminders", prefs).await.0, 409);
        let (status, res) = send(
            &app,
            "owner",
            "/delete",
            json!({"book":book,"page":id,"expectedVersion":2}),
        )
        .await;
        assert_eq!(status, 200, "{res}");
        let (_, hits) = send(&app, "owner", "/search", json!({"query":"段落"})).await;
        assert_eq!(hits["hits"], json!([]));
        let (status, res) = send(&app, "owner", "/memory-add", json!({"text":"本地事项"})).await;
        assert_eq!(status, 200, "{res}");
        let (_, feed) = send(&app, "owner", "/memories", Value::Null).await;
        assert_eq!(feed["items"][0]["id"], res["id"], "{feed}");
        let (status, res) = send(
            &app,
            "owner",
            "/memory-move",
            json!({"id":res["id"],"name":"开发"}),
        )
        .await;
        assert_eq!(status, 200, "{res}");
        let old_key = res["project"].clone();
        let (status, res) = send(&app, "owner", "/project-delete", json!({"key":old_key})).await;
        assert_eq!(status, 200, "{res}");
        let (status, res) = send(&app, "owner", "/memory-add", json!({"text":"新建事项"})).await;
        assert_eq!(status, 200, "{res}");
        let (status, moved) = send(
            &app,
            "owner",
            "/memory-move",
            json!({"id":res["id"],"name":"开发"}),
        )
        .await;
        assert_eq!(status, 200, "{moved}");
        assert_ne!(moved["project"], old_key);
        assert!(string(&moved["project"]).starts_with("开发-"));
    }
    isolated(scenario).await;
}

#[derive(Default, Clone)]
struct Model {
    cli: Option<Arc<core_store::domains::cli_sessions::OrganizerTurns>>,
    ten_folders: bool,
    same_project: bool,
    saved: Arc<std::sync::Mutex<String>>,
    loose: bool,
    offline: Arc<std::sync::atomic::AtomicBool>,
    invalid: Arc<std::sync::atomic::AtomicBool>,
    second: Arc<std::sync::atomic::AtomicBool>,
    unavailable: Arc<std::sync::atomic::AtomicBool>,
    dropped: Arc<std::sync::atomic::AtomicBool>,
    error: Arc<std::sync::atomic::AtomicBool>,
    lookups: Arc<std::sync::atomic::AtomicUsize>,
    pending: Arc<std::sync::atomic::AtomicBool>,
    ready: Arc<std::sync::Mutex<Option<Value>>>,
    more: Arc<std::sync::atomic::AtomicBool>,
    inbox: Arc<std::sync::atomic::AtomicUsize>,
    model: Arc<std::sync::atomic::AtomicUsize>,
}
use std::sync::atomic::Ordering;
impl work::Organizer<PgWrite> for Model {
    fn organized(&self, _: &str) -> bool {
        true
    }
    fn window(&self, _: &str) -> usize {
        128000
    }
    fn inbox<'a>(&'a self, _: &'a mut PgWrite, r: work::Request<'a>) -> Reply<'a, work::Answer> {
        *self.saved.lock().unwrap() = r.key.into();
        if self.offline.load(Ordering::SeqCst) {
            return Box::pin(async { Ok(work::Answer::Failed) });
        }
        if self.invalid.load(Ordering::SeqCst) {
            return Box::pin(async { Ok(work::Answer::Ready(json!({"unexpected":"invalid"}))) });
        }
        if self.pending.load(Ordering::SeqCst) || r.purpose.starts_with("library-") {
            self.inbox.fetch_add(1, Ordering::SeqCst);
            return Box::pin(async { Ok(work::Answer::Pending) });
        }
        assert_eq!(r.purpose, "nexagent-matters");
        if r.instruction == prompts::REGROUP {
            assert!(array(&r.data["items"]).is_empty());
            assert_eq!(array(&r.data["projects"]).len(), 3);
            return Box::pin(async {
                Ok(work::Answer::Ready(
                    json!({"items":[],"projects":[{"name":"atlas","keys":["atlas","atlas-copy","other"]}]}),
                ))
            });
        }
        assert_eq!(r.instruction, prompts::MATTERS);
        assert_eq!(r.data["turns"][0]["ref"], "T1");
        assert!(r.data["turns"][0].get("turnId").is_none());
        assert_eq!(r.bot, "b");
        assert_eq!(r.key.len(), 64);
        let n = self.inbox.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Ok(if n == 0 {
                work::Answer::Pending
            } else {
                work::Answer::Failed
            })
        })
    }
    fn receipt<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        key: &'a str,
        external: bool,
    ) -> Reply<'a, work::Answer> {
        assert!(external);
        self.lookups.fetch_add(1, Ordering::SeqCst);
        if self.dropped.load(Ordering::SeqCst) {
            return Box::pin(async { Ok(work::Answer::Dropped) });
        }
        if self.unavailable.load(Ordering::SeqCst) {
            return Box::pin(async { Ok(work::Answer::Unavailable) });
        }
        if self.error.load(Ordering::SeqCst) {
            return Box::pin(async move {
                use core_store::events::{InputKey, InputScope, RequestHash};
                let input = InputKey {
                    scope: InputScope::Conversation("test-receipt".into()),
                    client_id: key.into(),
                };
                tx.reserve_input(input, RequestHash::of(b"lookup")).await?;
                tx.notify_on_commit("failed.lookup");
                Err(CoreError::Timeout)
            });
        }
        assert_eq!(*self.saved.lock().unwrap(), key);
        let answer = if self.pending.load(Ordering::SeqCst) {
            work::Answer::Pending
        } else {
            self.ready
                .lock()
                .unwrap()
                .clone()
                .map_or(work::Answer::Failed, work::Answer::Ready)
        };
        Box::pin(async move { Ok(answer) })
    }
    fn model<'a>(&'a self, _: &'a mut PgWrite, _: work::Request<'a>) -> Reply<'a, work::Answer> {
        self.model.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            Ok(work::Answer::Ready(json!({"pages":[
                {"action":"create","title":"invalid"},
                {"action":"create","slug":"valid","title":"有效事项","conclusion":"用户已定","aliases":[],"open":"","ongoing":false,"facts":[{"text":"采用试验数据","turns":["T1"],"label":"用户定","quote":"采用试验数据","section":"已定的"}]}
            ]})))
        })
    }
    fn folders<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: i64,
    ) -> Reply<'a, Vec<(String, String)>> {
        let mut folders = vec![("repo".into(), "b".into())];
        if self.ten_folders {
            folders = (0..10).map(|i| (format!("new-{i}"), "b".into())).collect();
        }
        if self.second.load(Ordering::SeqCst) {
            folders.push(("z-other".into(), "b".into()));
        }
        Box::pin(async move { Ok(folders) })
    }
    fn turns<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        c: &'a work::Cursor,
    ) -> Reply<'a, Option<work::Batch>> {
        if let Some(source) = &self.cli {
            return source.turns(tx, c);
        }
        self.batch(c)
    }
    fn read_turns<'a>(
        &'a self,
        tx: &'a mut PgRead,
        c: &'a work::Cursor,
    ) -> Reply<'a, Option<work::Batch>> {
        if let Some(source) = &self.cli {
            return source.read_turns(tx, c);
        }
        self.batch(c)
    }
}
impl Model {
    fn batch<'a>(&'a self, c: &'a work::Cursor) -> Reply<'a, Option<work::Batch>> {
        Box::pin(async move {
            let mut turns = vec![
                json!({"turnId":"t","ref":"cli:d:e:s:t","at":123,"speaker":"user","prompt":"采用试验数据"}),
            ];
            if self.more.load(Ordering::SeqCst) {
                turns.push(json!({"turnId":"u","ref":"cli:d:e:s:u","at":124,"speaker":"user","prompt":"另一轮"}));
            }
            Ok((c.covered.0 == 0).then(|| work::Batch {
                scanned: None,
                project: if self.same_project {
                    "repo".into()
                } else if self.loose {
                    String::new()
                } else {
                    c.key.clone()
                },
                turns,
            }))
        })
    }
}
async fn trusted(wid: Uuid, method: &str, path: &'static str) -> WorkspaceContext {
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: format!("{method} {path}"),
        session_id: None,
        session_version: None,
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "fixture".into(),
    })
    .unwrap();
    Auth(wid)
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            method,
            RouteId(path),
            &call(),
        )
        .await
        .unwrap()
}
use super::commands::{Approval, Binding, CommandRequest, Commands, Preview};
use core_domain::domains::cli_environment::calls;

// Unit tests can force a prior receipt, including a sentinel write which
// must roll back before replay. The DCP tests always use D24 acceptance.
pub(super) async fn accept_fixture(
    tx: &mut PgWrite,
    receipt: &str,
    event: Option<&str>,
    prior: Option<&str>,
) -> Result<Option<String>> {
    use core_store::events::RequestHash;
    let accepted = tx
        .accept_delivery(
            "d24-fixture",
            event.unwrap_or(receipt),
            RequestHash::of(b"fixture"),
            receipt,
        )
        .await?;
    Ok(prior.map(str::to_owned).or(accepted))
}

fn command<'a>(wire_name: &'a str, receipt: &'a str, args: &'a Value) -> CommandRequest<'a> {
    // Aliases are normalized by the device before the typed D24 boundary.
    let wire = match wire_name.strip_prefix("kb.").unwrap() {
        "show" | "get" => "read",
        "link" => "links",
        "add" => "create",
        "rm" => "delete",
        raw => raw,
    };
    CommandRequest {
        command: calls::Command::parse(calls::Family::Kb, wire).unwrap(),
        binding: Binding::Fixture {
            event: None,
            prior: None,
        },
        receipt,
        args,
        session: "device:e:s",
        scope_error: None,
        approved: None,
    }
}
fn approved<'a>(req: CommandRequest<'a>, preview: &'a Preview) -> CommandRequest<'a> {
    CommandRequest {
        approved: Some(Approval {
            id: &preview.id,
            version: preview.version,
            snapshot: preview.snapshot.as_deref(),
        }),
        ..req
    }
}
#[tokio::test]
async fn organizer_recovery_and_cli_confirmation() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        use crate::http::jobs::{Phase, Run};
        let ctx = trusted(db.wid, "JOB", "/recovery").await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());INSERT INTO app.matter_sorting(wid,id,since,failures,next_at) VALUES(app.current_wid(),1,100,0,0)").await;
        let m = Memory::default();
        let model = Model::default();
        let state = AppState::new(
            CancellationToken::new(),
            Config {
                core_id: "test".into(),
                now: SystemTime::now,
            },
            store,
            Arc::new(Auth(db.wid)),
        )
        .with_service(Services {
            reader: Box::new(m.clone()),
            memory: Box::new(m.clone()),
            cipher: WorkspaceCipher::from_root(&[42; 32], None).unwrap(),
            retrieval: Box::new(m.clone()),
            reminders: Box::new(m.clone()),
            publisher: Box::new(m.clone()),
        })
        .with_service(Workers(Box::new(model.clone())));
        let run = |phase| Run {
            state: state.clone(),
            context: ctx.clone(),
            fence: fence.clone(),
            phase,
            stop: CancellationToken::new(),
        };
        let scheduler = JOBS
            .iter()
            .find(|j| j.name == "library.matters")
            .unwrap()
            .run;
        scheduler(run(Phase::Recover)).await.unwrap();
        assert_eq!(model.model.load(Ordering::SeqCst), 0);
        scheduler(run(Phase::Tick)).await.unwrap();
        let mut wake = state.store().unwrap().write(&ctx, &fence).await.unwrap();
        let key = model.saved.lock().unwrap().clone();
        assert!(wake.library_reconciled(&key).await.unwrap());
        wake.commit().await.unwrap();
        scheduler(run(Phase::Recover)).await.unwrap();
        assert_eq!(model.model.load(Ordering::SeqCst), 1);
        assert_eq!(model.inbox.load(Ordering::SeqCst), 1);
        let device = trusted(db.wid, "CLI", "/kb").await;
        let page = json!({"book":"matters-repo","page":"valid"});
        let read_req = command("kb.read", "read", &page);
        let read = Commands
            .execute(&state, &device, &fence, read_req)
            .await
            .unwrap();
        assert_eq!(read.data["page"]["title"], "有效事项", "{read:?}");
        assert!(read.text.as_deref().unwrap().contains("采用试验数据"));
        let denied = Commands
            .execute(
                &state,
                &device,
                &fence,
                CommandRequest {
                    scope_error: Some("含外部 Bot 的群协作不能访问私人记忆和知识库"),
                    ..read_req
                },
            )
            .await
            .unwrap();
        assert!(!denied.ok);
        let search = Commands
            .execute(
                &state,
                &device,
                &fence,
                command("kb.search", "find", &json!({"query":"试验"})),
            )
            .await
            .unwrap();
        assert_eq!(search.data["hits"][0]["pageSlug"], "valid");
        let delete = command("kb.delete", "delete", &page);
        let pending = Commands.preview(&state, &device, delete).await.unwrap();
        assert_eq!(pending.version, 1);
        let update = Commands
            .execute(
                &state,
                &device,
                &fence,
                command(
                    "kb.update",
                    "update",
                    &json!({"book":"matters-repo","page":"valid","content":"修改后","version":1}),
                ),
            )
            .await
            .unwrap();
        assert!(update.ok, "{update:?}");
        let conflict = Commands
            .execute(&state, &device, &fence, approved(delete, &pending))
            .await
            .unwrap();
        assert!(!conflict.ok);
        let pending = Commands.preview(&state, &device, delete).await.unwrap();
        let removed = Commands
            .execute(&state, &device, &fence, approved(delete, &pending))
            .await
            .unwrap();
        assert_eq!(removed.data["deleted"], true, "{removed:?}");
        let created=Commands.execute(&state,&device,&fence,command("kb.create","create",&json!({"book":"matters-repo","title":"示例","content":"撤回测试","slug":"withdraw"}))).await.unwrap();
        assert!(created.ok, "{created:?}");
        let hits = Commands
            .execute(
                &state,
                &device,
                &fence,
                command("kb.search", "withdraw-search", &json!({"query":"撤回测试"})),
            )
            .await
            .unwrap();
        assert_eq!(hits.data["hits"], json!([]), "{hits:?}");
        assert!(
            !m.0.lock()
                .unwrap()
                .iter()
                .any(|(_, p)| p.slug == "withdraw")
        );
    }
    isolated(scenario).await
}

#[path = "command_tests.rs"]
mod command_tests;
#[test]
fn legacy_cli_labels_and_truncation() {
    let reference: Value =
        serde_json::from_str(include_str!("../../../../../fixtures/D26/legacy.json")).unwrap();
    let p = json!({"slug":"index","title":"目录","isIndex":true,"chars":12,"summary":"说明","version":3,"outLinkCount":0,"backLinkCount":0});
    let toc = json!({"book":{"slug":"demo","title":"测试","description":"合成目录","totalChars":12},"pages":[p],"indexPage":p,
        "brokenLinks":(0..252).map(|i|json!({"fromSlug":"index","target":format!("p{i}")})).collect::<Vec<_>>(),
        "orphanSlugs":(0..253).map(|i|format!("x{i}")).collect::<Vec<_>>()});
    for command in ["toc", "links"] {
        let res = cli::toc_response(toc.clone(), command == "links");
        let t = &res.data["toc"];
        assert_eq!(
            json!([
                hash(res.text.as_deref().unwrap()),
                t["pagesTotal"],
                t["brokenLinksTotal"],
                array(&t["orphanSlugs"]).len(),
                t["truncated"]
            ]),
            reference[command]
        );
        assert_eq!(array(&t["brokenLinks"]).len(), 250);
        assert!(t.get("orphanSlugsTotal").is_none());
    }
}

#[test]
fn legacy_whole_document_vector_scan() {
    let reference: Value =
        serde_json::from_str(include_str!("../../../../../fixtures/D26/legacy.json")).unwrap();
    let docs = (0..55)
        .map(|i| Page {
            id: format!("d{i}"),
            title: "T".into(),
            content: format!("v{i}"),
            ..Default::default()
        })
        .collect::<Vec<_>>();
    let mut scan = search::PageScan::default();
    for batch in docs.chunks(12).rev() {
        let ids = batch.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
        let rows = batch
            .iter()
            .map(|p| {
                let i = p.id[1..].parse::<usize>().unwrap();
                search::PageVector {
                    id: p.id.clone(),
                    model: "m".into(),
                    dims: 1,
                    digest: if i < 11 {
                        "stale".into()
                    } else {
                        hash(&format!("T\nv{i}"))
                    },
                    bytes: (1f32 - i as f32 * 0.005).to_le_bytes().to_vec(),
                }
            })
            .collect();
        scan.batch(
            &ids,
            rows,
            &Vector {
                model: "m".into(),
                values: vec![1.],
            },
            &Memory::default(),
        )
    }
    let verified = scan.verified(&docs.iter().collect::<Vec<_>>());
    assert_eq!(
        json!(verified.iter().map(|v| &v.0).collect::<Vec<_>>()),
        reference["ranked"]
    );
    assert_eq!(
        search::document_digest("T", &format!("{}😀", "x".repeat(2997))),
        hash(&format!("T\n{}�", "x".repeat(2997)))
    );
}

#[tokio::test]
async fn regroup_merges_only_eligible_copies_and_reassigns_notes() {
    isolated(|db|async move{
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
           INSERT INTO app.matter_sorting(wid,id,since,failures,next_at) VALUES(app.current_wid(),1,100,0,0);
           INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
           SELECT app.current_wid(),k,'w','local-owner',k,'事项 · '||k,'','workspace','active',1,1,1,k FROM unnest(ARRAY['atlas','atlas-copy','other']) k;").await;
        let m=Memory::default();
        for key in ["atlas","atlas-copy","other"]{
            m.0.lock().unwrap().push((key.into(),Page{id:format!("doc-{key}"),version:1,slug:"topic".into(),title:key.into(),content:"示例".into(),..Default::default()}))
        }
        let svc=Services{reader:Box::new(m.clone()),memory:Box::new(m.clone()),cipher:WorkspaceCipher::from_root(&[42;32],None).unwrap(),retrieval:Box::new(m.clone()),reminders:Box::new(m.clone()),publisher:Box::new(m.clone())};
        let workers=Workers(Box::new(Model::default()));
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let mut inv=svc.write(&mut tx).await.unwrap();
        inv.source.compose_bot=Some("b".into());
        inv.source.folder_targets.insert("branch".into(),vec!["atlas".into()]);
        inv.source.notes=vec![json!({"scope":"project","project_key":"branch","created_at":120,"id":"n1"})];
        assert!(regroup::regroup(&mut tx,&svc,&workers,&mut inv,200).await.unwrap());
        let moved=m.1.lock().unwrap().remove(0);
        assert_eq!(moved[0],"project-move-notes");
        assert_eq!(moved[1]["notes"],json!(["n1"]));
        assert_eq!(moved[1]["into"],"atlas");
        inv.source.notes.clear();
        assert!(regroup::regroup(&mut tx,&svc,&workers,&mut inv,201).await.unwrap());
        tx.commit().await.unwrap();
        let inv=svc.read(&mut store.read(&ctx).await.unwrap()).await.unwrap();
        assert_eq!(inv.books.len(),2);
        let target=projects::existing(&inv,"atlas").unwrap();
        assert_eq!(target.pages.len(),2);
        assert_ne!(target.pages[0].slug,target.pages[1].slug);
        assert!(projects::existing(&inv,"other").is_some());
        assert_eq!(inv.merged["atlas"][0]["key"],"atlas-copy");
        let call=m.1.lock().unwrap().remove(0);
        assert_eq!(call[0],"project-merge-notes");
        assert_eq!(call[1]["documents"],json!(["doc-atlas-copy"]));
        // The old display name is already held by another active project.
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let mut inv=svc.write(&mut tx).await.unwrap();
        inv.source.merge_history.insert("atlas-copy".into(),json!({"name":"other","cover":"","documents":["doc-atlas-copy"],"aliases":[]}));
        tx.library_memory(&inv,&m,"project-unmerge",&json!({"key":"atlas-copy"}),300).await.unwrap();
        tx.commit().await.unwrap();
        let inv=svc.read(&mut store.read(&ctx).await.unwrap()).await.unwrap();
        let restored=projects::existing(&inv,"atlas-copy").unwrap();
        assert_eq!(projects::name(restored),"atlas-copy");
        assert!(restored.pages.iter().any(|p|p.id=="doc-atlas-copy"));
    }).await
}

pub(crate) fn synthetic_page(i: usize) -> Value {
    json!({"action":"create","slug":format!("page-{i}"),"title":format!("有效事项{i}"),"conclusion":"用户已定","aliases":[],"open":"","ongoing":false,"facts":[{"text":"采用试验数据","turns":["T1"],"label":"用户定","quote":"采用试验数据","section":"已定的"}]})
}

#[tokio::test]
async fn filtered_cli_pages_advance_without_a_model_even_on_single_retries() {
    use crate::http::jobs::{Phase, Run};
    use core_store::domains::cli_sessions::{OrganizerTurns, TurnPass};
    isolated(|db| async move {
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        let cipher=WorkspaceCipher::from_root(&[48;32],None).unwrap();
        let digest=cipher.encrypt_json(&json!({})).unwrap();
        let automatic=cipher.encrypt_json(&json!({"kind":"user","text":"[NexAgent team] automatic"})).unwrap();
        let human=cipher.encrypt_json(&json!({"kind":"user","text":"用户决定"})).unwrap();
        db.seed(&store,&ctx,&fence,&format!("
          INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
          INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,repo_root,state,last_activity_at,first_seen_at,updated_at)
            VALUES(app.current_wid(),'d:pi:s','d','pi','s','','/work/repo','/work/repo','idle',1,1,1);
          INSERT INTO app.cli_agent_turns(wid,session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at)
            SELECT app.current_wid(),'d:pi:s','t'||lpad(i::text,2,'0'),1,42,'end','{digest}',42 FROM generate_series(1,12) i;
          INSERT INTO app.cli_agent_conversation(wid,session_key,item_id,turn_id,ts,seq,epoch,body)
            SELECT wid,session_key,turn_id,turn_id,2,legacy_seq,1,'{automatic}' FROM app.cli_agent_turns;
          INSERT INTO app.matter_state(wid,project_key,covered_until,covered_turn,failures,next_at,retry_until,retry_turn,last_success)
            VALUES(app.current_wid(),'repo',0,'',3,0,42,'t12',9);")).await;
        let source=Arc::new(OrganizerTurns::new(cipher));
        let model=Model{cli:Some(source.clone()),..Default::default()};
        let m=Memory::default();
        let scheduler=JOBS.iter().find(|j|j.name=="library.matters").unwrap().run;
        let run=||Run{
            state:command_tests::app(db.wid,store.clone(),&m).with_service(Workers(Box::new(model.clone()))),
            context:ctx.clone(),fence:fence.clone(),phase:Phase::Recover,stop:CancellationToken::new()
        };
        let mut c=work::Cursor{key:"repo".into(),bot:"b".into(),limit:1,retry:(42,"t12".into()),..Default::default()};
        let fetch=async |cursor:&work::Cursor| TurnPass::read(||async{
            source.read_turns(&mut store.read(&ctx).await?,cursor).await
        }).await.unwrap().unwrap();
        let page=fetch(&c).await;
        assert!(page.turns.is_empty());
        assert_eq!(page.end(&c).unwrap(),(42,"t05".into()));
        scheduler(run()).await.unwrap();
        let saved:(i64,String,i64,i64)=sqlx::query_as(
            "SELECT covered_until,covered_turn,failures,last_success FROM app.matter_state WHERE project_key='repo'")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(saved,(42,"t12".into(),0,9));
        assert_eq!(model.model.load(Ordering::SeqCst),0);
        assert_eq!(model.inbox.load(Ordering::SeqCst),0);
        db.seed(&store,&ctx,&fence,&format!("
          INSERT INTO app.cli_agent_turns(wid,session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at)
            VALUES(app.current_wid(),'d:pi:s','t13',1,42,'end','{digest}',42);
          INSERT INTO app.cli_agent_conversation(wid,session_key,item_id,turn_id,ts,seq,epoch,body)
            VALUES(app.current_wid(),'d:pi:s','t13','t13',2,13,1,'{human}')")).await;
        c.limit=12;
        c.retry=Default::default();
        let page=fetch(&c).await;
        assert_eq!(page.turns.len(),1);
        assert_eq!(page.turns[0]["prompt"],"用户决定");
        assert_eq!(page.end(&c).unwrap(),(42,"t13".into()));
    }).await
}

#[tokio::test]
async fn pending_turns_survive_restart_and_split_mixed_reply() {
    use crate::http::jobs::{Phase, Run};
    isolated(|db|async move{
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
        INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
         VALUES(app.current_wid(),'repo','w','local-owner','repo','事项 · repo','','workspace','active',1,1,1,'repo');
        INSERT INTO app.matter_pages VALUES(app.current_wid(),'doc','repo','[]','',false,1,'[]','[]',1,'{}',1);").await;
        let m=Memory::default();
        m.0.lock().unwrap().push(("repo".into(),Page{id:"doc".into(),slug:"manual".into(),version:1,title:"已定事项".into(),content:"原始内容".into(),..Default::default()}));
        let model=Model::default();
        model.pending.store(true,Ordering::SeqCst);
        let scheduler=JOBS.iter().find(|j|j.name=="library.matters").unwrap().run;
        let run=|| Run{
            state:command_tests::app(db.wid,store.clone(),&m).with_service(Workers(Box::new(model.clone()))),
            context:ctx.clone(),fence:fence.clone(),phase:Phase::Recover,stop:CancellationToken::new()
        };
        let cursor=||sqlx::query_as::<_,(i64,Value,Option<String>)>("SELECT covered_until,inflight,last_error FROM app.matter_state WHERE project_key='repo'").fetch_one(&db.admin);
        scheduler(run()).await.unwrap();
        let (_,f,_)=cursor().await.unwrap();
        assert_eq!(f["end"],json!([123,"t"]));
        assert!(!f.to_string().contains("原始内容"));
        model.more.store(true,Ordering::SeqCst);
        {
            let mut docs=m.0.lock().unwrap();
            docs[0].1.version=2;
            docs[0].1.title="手改".into();
        }
        scheduler(run()).await.unwrap();
        assert_eq!(cursor().await.unwrap().1,f);
        db.seed(&store,&ctx,&fence,"UPDATE app.matter_state SET next_at=0,inflight=jsonb_set(inflight,'{started}','1')").await;
        scheduler(run()).await.unwrap();
        // The assistant still owns its deadline, even across a restart.
        let waiting=cursor().await.unwrap().1;
        assert_eq!(waiting["unknown"],false);
        assert!(waiting["next_at"].as_i64().unwrap()<i64::MAX);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(!tx.library_reconciled("other").await.unwrap());
        assert!(tx.library_reconciled(string(&f["key"])).await.unwrap());
        tx.commit().await.unwrap();
        model.pending.store(false,Ordering::SeqCst);
        let mut pages=vec![json!({"action":"update","slug":"manual","title":"旧回复"})];
        pages.extend((1..=10).map(synthetic_page));
        pages.push(json!({"action":"create","title":"缺少字段"}));
        *model.ready.lock().unwrap()=Some(json!({"pages":pages}));
        scheduler(run()).await.unwrap();
        let (covered,f,_)=cursor().await.unwrap();
        assert_eq!(covered,0);
        assert_eq!(f["offset"],8);
        assert_eq!(m.0.lock().unwrap().len(),8);
        scheduler(run()).await.unwrap();
        let (covered,f,error)=cursor().await.unwrap();
        assert_eq!(covered,123);
        assert_eq!(f,json!({}));
        let error=error.unwrap();
        assert!(error.contains("第1页") && error.contains("第12页"));
        assert_eq!(m.0.lock().unwrap().len(),11);
        assert_eq!(m.0.lock().unwrap()[0].1.title,"手改");
        assert_eq!(model.inbox.load(Ordering::SeqCst),1);
        assert_eq!(model.model.load(Ordering::SeqCst),0);
    }).await;
}

#[tokio::test]
async fn regroup_receipt_preserves_numbers_and_commits_eight_at_a_time() {
    isolated(|db|async move{
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
           INSERT INTO app.matter_sorting(wid,id,since,failures,next_at) VALUES(app.current_wid(),1,100,0,0);
           INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
           VALUES(app.current_wid(),'src','w','local-owner','src','事项 · src','','workspace','active',1,1,1,'src');
           INSERT INTO app.matter_pages SELECT app.current_wid(),'p'||n,'src','[]','',false,1,'[]','[]',1,'{}',1 FROM generate_series(0,9)n;").await;
        let m=Memory::default();
        for i in 0..10 {
            m.0.lock().unwrap().push(("src".into(),Page{id:format!("p{i}"),version:1,slug:format!("item-{i}"),title:format!("测试{i}"),content:"示例".into(),..Default::default()}));
        }
        let model=Model::default();
        let workers=Workers(Box::new(model.clone()));
        model.pending.store(true,Ordering::SeqCst);
        let app=command_tests::app(db.wid,store.clone(),&m);
        let svc=app.service::<Services>().unwrap();
        for pass in 0..4{
            if pass==1{
                m.0.lock().unwrap()[0].1.version+=1;
            }
            if pass==2{
                *model.ready.lock().unwrap()=Some(json!({"items":(1..=10).map(|i|json!({"id":i,"project":"target"})).collect::<Vec<_>>() }));
                model.pending.store(false,Ordering::SeqCst);
            }
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            tx.library_lock().await.unwrap();
            let mut inv=tx.library_projects(&m).await.unwrap();
            inv.source.compose_bot=Some("b".into());
            regroup::regroup(&mut tx,&svc,&workers,&mut inv,200+pass*300_000).await.unwrap();
            tx.commit().await.unwrap();
            let moved=sqlx::query_scalar::<_,i64>("SELECT count(*) FROM app.matter_pages WHERE project_key='target'").fetch_one(&db.admin).await.unwrap();
            assert_eq!(moved,[0,0,7,9][pass as usize]);
        }
        assert_eq!(model.inbox.load(Ordering::SeqCst),1);
        assert_eq!(m.0.lock().unwrap()[0].0,"src");
        let cursor:(String,Value)=sqlx::query_as("SELECT page_cursor,inflight FROM app.matter_sorting").fetch_one(&db.admin).await.unwrap();
        assert_eq!(cursor,("p9".into(),json!({})));
    }).await;
}

#[tokio::test]
async fn ten_thousand_page_organizer_write_lock() {
    use std::time::Instant;
    isolated(|db|async move{
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
           INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at)
           VALUES(app.current_wid(),'atlas','w','local-owner','atlas','合成书','','workspace','active',1,1,1);").await;
        let m=Memory::default();
        m.0.lock().unwrap().extend((0..10000).map(|i|("atlas".into(),Page{id:format!("d{i}"),version:1,slug:format!("doc-{i}"),title:format!("合成示例{i}"),content:"示例".repeat(128),..Default::default()})));
        let batch=work::Batch{scanned:None,project:"repo".into(),turns:vec![json!({"at":123,"turnId":"t","ref":"cli:d:e:s:t","speaker":"user","prompt":"采用试验数据"})]};
        let changes=(0..8).map(synthetic_page).collect::<Vec<_>>();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let start=Instant::now();
        tx.library_lock().await.unwrap();
        let mut inv=tx.library_projects(&m).await.unwrap();
        assert_eq!(inv.books[0].pages.len(),10000);
        let loaded=start.elapsed();
        let outcomes=tx.library_apply_matters(&m,&mut inv,&batch,&HashMap::new(),&changes.iter().collect::<Vec<_>>(),200).await.unwrap();
        assert_eq!(outcomes,vec![core_store::domains::library::PageOutcome::Applied;8]);
        assert_eq!(projects::existing(&inv,"repo").unwrap().pages.len(),9);
        tx.commit().await.unwrap();
        eprintln!("D26 10000 pages organizer lock through commit={:?}, headers={loaded:?}, 8 writes",start.elapsed());
        let internal:i64=sqlx::query_scalar("SELECT count(*) FROM pg_trigger WHERE tgname='library_state' AND tgrelid NOT IN ('app.kb_books'::regclass,'app.matter_pages'::regclass,'app.library_settings'::regclass,'app.library_reading'::regclass,'app.matter_aliases'::regclass)").fetch_one(&db.admin).await.unwrap();
        assert_eq!(internal,0);
    }).await
}

#[tokio::test]
async fn unmerge_keeps_existing_cover_and_respects_workspace_owner() {
    for historical_cover in ["", "travel"] {
        isolated(move |db| async move {
        let ctx = trusted(db.wid, "JOB", "/recovery").await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key,cover)
            SELECT app.current_wid(),k,'w','different-owner',k,'事项 · '||k,'','workspace','active',1,1,1,k,'tech' FROM unnest(ARRAY['src','dst']) k;
            INSERT INTO app.matter_aliases VALUES(app.current_wid(),'src','dst')").await;
        let m=Memory::default();
        for (book,slug) in [("src","index"),("dst","topic")]{
            m.0.lock().unwrap().push((book.into(),Page{id:slug.into(),slug:slug.into(),version:1,title:"合成示例".into(),content:"自定义正文".into(),..Default::default()}));
        }
        let cipher=WorkspaceCipher::from_root(&[4;32],None).unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.library_lock().await.unwrap();
        let mut source=m.snapshot(&mut tx).await.unwrap();
        source.owner_user_id="different-owner".into();
        source.merge_history.insert("src".into(),json!({"name":"src","cover":historical_cover,"documents":["topic"],"aliases":[]}));
        let inv=tx.library_inventory(source,&cipher).await.unwrap();
        assert_eq!(inv.books.len(),2);
        tx.library_memory(&inv,&m,"project-unmerge",&json!({"key":"src"}),10).await.unwrap();
        tx.library_edit(&inv,&m,Edit{op:"create-book",body:&json!({"title":"另一册"}),actor:"owner",at:11}).await.unwrap();
        tx.commit().await.unwrap();
        let cover:String=sqlx::query_scalar("SELECT cover FROM app.kb_books WHERE id='src'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(cover,"tech");
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.kb_books WHERE owner_user_id='different-owner'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(count,3);
        let mut tx=store.read(&ctx).await.unwrap();
        let other=m.snapshot(&mut tx).await.unwrap();
        assert!(tx.library_inventory(other,&cipher).await.unwrap().books.is_empty());
    }).await;
    }
}

#[path = "reconciliation_tests.rs"]
mod reconciliation_tests;

#[path = "dcp_tests.rs"]
mod dcp_tests;

#[path = "index_tests.rs"]
mod index_tests;

#[path = "batch_tests.rs"]
mod batch_tests;

#[tokio::test]
async fn deleted_matter_titles_and_slugs_block_automatic_creation_only() {
    use core_store::domains::library::PageOutcome;
    isolated(|db|async move{
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        sqlx::raw_sql("CREATE TABLE app.memory_documents(wid uuid,id text,title text,page_slug text,book_id text,status text,summary text,PRIMARY KEY(wid,id));
            CREATE TABLE app.memory_content(wid uuid,document_id text,content text,PRIMARY KEY(wid,document_id));
            SELECT control.protect(t),control.guard(t) FROM unnest(ARRAY['app.memory_documents','app.memory_content']::regclass[]) t;
            SELECT control.provision(wid,login,purpose) FROM control.principal WHERE purpose='runtime';").execute(&db.admin).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
            VALUES(app.current_wid(),'repo','w','local-owner','repo','事项 · repo','','workspace','active',1,1,1,'repo')").await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.memory_documents VALUES
            (app.current_wid(),'index','目录','index','repo','active',''),
            (app.current_wid(),'loose','有效事项4','page-3','elsewhere','active',''),(app.current_wid(),'retired','有效事项2','page-1','repo','active','');
            INSERT INTO app.memory_content SELECT wid,id,'正文' FROM app.memory_documents;
            INSERT INTO app.matter_pages VALUES(app.current_wid(),'loose','','[]','private',false,1,'[]','[]',1,'{}',1),(app.current_wid(),'retired','repo','[]','private',false,1,'[]','[]',1,'{}',1)").await;
        sqlx::query("SELECT control.attach_library_sources()").execute(&db.admin).await.unwrap();
        db.seed(&store,&ctx,&fence,"UPDATE app.memory_documents SET status='deleted' WHERE id<>'index'").await;
        let m=Memory::default();
        m.0.lock().unwrap().push(("repo".into(),Page{id:"index".into(),slug:"index".into(),version:1,title:"目录".into(),content:"目录".into(),..Default::default()}));
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.library_lock().await.unwrap();
        let mut inv=tx.library_projects(&m).await.unwrap();
        assert!(inv.source.retired_pages.contains(&("repo".into(),"有效事项2".into())));
        assert!(inv.retired_loose.contains("page-3") && inv.retired_loose.contains("有效事项4"));
        let batch=work::Batch{scanned:None,project:"repo".into(),turns:vec![json!({"at":123,"turnId":"t","ref":"cli:d:e:s:t","speaker":"user","prompt":"采用试验数据"})]};
        let pages=(1..=5).map(synthetic_page).collect::<Vec<_>>();
        let statuses=tx.library_apply_matters(&m,&mut inv,&batch,&HashMap::new(),&pages.iter().collect::<Vec<_>>(),200).await.unwrap();
        assert_eq!(statuses,[PageOutcome::Rejected,PageOutcome::Rejected,PageOutcome::Rejected,PageOutcome::Rejected,PageOutcome::Applied]);
        assert_eq!(m.0.lock().unwrap().len(),2);
        // The owner may reuse either title, and an explicit new entry
        // with a reserved slug is allocated a free slug in the same book.
        for text in ["有效事项2","有效事项4","page-1"] {
            let current=tx.library_projects(&m).await.unwrap();
            tx.library_memory(&current,&m,"memory-add",&json!({"project":"repo","text":text}),300).await.unwrap();
        }
        tx.commit().await.unwrap();
        let docs=m.0.lock().unwrap();
        for title in ["有效事项2","有效事项4","page-1"] {
            let page=&docs.iter().find(|(_,p)|p.title==title).unwrap().1;
            assert_ne!(page.id,"retired");
            assert_ne!(page.id,"loose");
            assert_ne!(page.slug,"page-1");
        }
    }).await
}

pub(crate) fn organizer_fixture(
    mode: &str,
    disabled: Arc<std::sync::atomic::AtomicBool>,
    second: Arc<std::sync::atomic::AtomicBool>,
) -> (Services, Workers) {
    let m = Memory::default();
    m.6.lock().unwrap().disabled = disabled;
    if mode == "ordinary-access" {
        m.6.lock().unwrap().ordinary_access_only = true;
    }
    if mode == "busy" {
        m.3.store(true, Ordering::SeqCst);
    }
    if matches!(mode, "chapter" | "negative-review") {
        m.6.lock().unwrap().materials =
            reconciliation_tests::topics().into_iter().take(1).collect();
    } else if mode.starts_with("group") || mode == "siblings-existing" {
        if mode == "group-busy" {
            m.6.lock().unwrap().page_locks = Some(Uuid::nil());
        }
        m.6.lock().unwrap().compose_bot = Some("b".into());
        let keys = if matches!(mode, "group-rename" | "group-merge" | "siblings-existing") {
            ["repo", "repo-old"]
        } else {
            ["a", "b"]
        };
        for key in keys {
            m.0.lock().unwrap().push((
                key.into(),
                Page {
                    id: key.into(),
                    slug: format!("page-{key}"),
                    version: 1,
                    title: "合成事项".into(),
                    content: "正文".into(),
                    ..Default::default()
                },
            ));
        }
    }
    (
        Services {
            reader: Box::new(m.clone()),
            memory: Box::new(m.clone()),
            cipher: WorkspaceCipher::from_root(&[42; 32], None).unwrap(),
            retrieval: Box::new(m.clone()),
            reminders: Box::new(m.clone()),
            publisher: Box::new(m),
        },
        Workers(Box::new(Model {
            same_project: mode.starts_with("siblings"),
            second,
            ..Default::default()
        })),
    )
}

pub(crate) async fn large_organizer_fixture(
    db: &core_store::postgres::fixture::Database,
    store: &core_store::postgres::PgStore,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
) -> (Services, Workers, Arc<std::sync::atomic::AtomicUsize>) {
    let m = Memory::default();
    batch_tests::seed_projects(db, store, ctx, fence, &m).await;
    let counter = m.6.lock().unwrap().catalog_writes.clone();
    let (mut svc, _) = organizer_fixture("matter", Default::default(), Default::default());
    svc.memory = Box::new(m.clone());
    svc.reader = Box::new(m);
    (
        svc,
        Workers(Box::new(Model {
            ten_folders: true,
            ..Default::default()
        })),
        counter,
    )
}
