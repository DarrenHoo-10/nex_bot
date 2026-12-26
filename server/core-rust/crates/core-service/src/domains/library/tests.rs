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
#[derive(Default, Clone)]
struct Memory(
    Arc<std::sync::Mutex<Vec<(String, Page)>>>,
    Arc<std::sync::Mutex<Vec<Value>>>,
    Arc<std::sync::atomic::AtomicUsize>,
    Arc<std::sync::atomic::AtomicBool>,
    Arc<std::sync::atomic::AtomicBool>,
    Arc<std::sync::atomic::AtomicBool>,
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
    fn catalog<'a>(&'a self, tx: &'a mut T) -> Reply<'a, Snapshot> {
        Box::pin(async move {
            let mut s = self.snapshot(tx).await?;
            for d in &mut s.documents {
                d.page.content = String::new();
            }
            Ok(s)
        })
    }
    fn pages<'a>(&'a self, tx: &'a mut T, ids: &'a [String]) -> Reply<'a, Vec<Document>> {
        Box::pin(async move {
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
            Ok(Snapshot {
                workspace: "w".into(),
                owner_user_id: "local-owner".into(),
                enabled: true,
                bots: vec![json!({"id":"b","name":"Bot"})],
                documents,
                ..Default::default()
            })
        })
    }
}
impl MemoryWrite<PgWrite> for Memory {
    fn lock_delete_target<'a>(&'a self, tx: &'a mut PgWrite, _: &'a str, _: bool) -> Reply<'a, ()> {
        // Fixture membership changes use the same workspace workflow lock.
        Box::pin(async move { tx.lock_workflow().await })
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
        _: &'a mut PgWrite,
        change: Change<'a>,
        _: &'a str,
        _: i64,
    ) -> Reply<'a, ()> {
        Box::pin(async move {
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
    fn embed<'a>(&'a self, _: &'a [String]) -> Reply<'a, Option<Vec<Vector>>> {
        self.2.fetch_add(1, Ordering::SeqCst);
        if self.5.load(Ordering::SeqCst) {
            return Box::pin(async { Err(CoreError::Timeout) });
        }
        if self.4.load(Ordering::SeqCst) {
            return Box::pin(async {
                Ok(Some(vec![Vector {
                    model: "demo".into(),
                    values: vec![1.0],
                }]))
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
    }
    isolated(scenario).await;
}

#[derive(Default, Clone)]
struct Model {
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
        Box::pin(async { Ok(vec![("repo".into(), "b".into())]) })
    }
    fn turns<'a>(
        &'a self,
        _: &'a mut PgWrite,
        c: &'a work::Cursor,
    ) -> Reply<'a, Option<work::Batch>> {
        Box::pin(async move {
            Ok((c.covered.0==0).then(||work::Batch{project:"repo".into(),turns:vec![json!({"turnId":"t","ref":"cli:d:e:s:t","at":123,"speaker":"user","prompt":"采用试验数据"})]}))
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
// D24 is not in this baseline. Use a real transaction-bound delivery receipt
// in the fixture so a rollback or takeover exercises PostgreSQL semantics.
struct Dispatch(Option<&'static str>);
impl CommandAcceptance<PgWrite> for Dispatch {
    fn cli_accept_command<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        receipt: &'a str,
    ) -> Reply<'a, Option<String>> {
        use core_store::events::RequestHash;
        Box::pin(tx.accept_delivery(
            "d24-fixture",
            self.0.unwrap_or(receipt),
            RequestHash::of(b"fixture"),
            receipt,
        ))
    }
}

fn command<'a>(wire_name: &'a str, receipt: &'a str, args: &'a Value) -> CommandRequest<'a> {
    CommandRequest {
        wire_name,
        acceptance: &Dispatch(None),
        receipt,
        args,
        session: "device:e:s",
        public_group: false,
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
        scheduler(run(Phase::Recover)).await.unwrap();
        assert_eq!(model.model.load(Ordering::SeqCst), 1);
        assert_eq!(model.inbox.load(Ordering::SeqCst), 2);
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
                    public_group: true,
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
        assert!(regroup::regroup(&mut tx,&svc,&workers,&inv,200).await.unwrap());
        let moved=m.1.lock().unwrap().remove(0);
        assert_eq!(moved[0],"project-move-notes");
        assert_eq!(moved[1]["notes"],json!(["n1"]));
        assert_eq!(moved[1]["into"],"atlas");
        inv.source.notes.clear();
        assert!(regroup::regroup(&mut tx,&svc,&workers,&inv,201).await.unwrap());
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
    }).await
}
