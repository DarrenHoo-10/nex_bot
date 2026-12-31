use super::*;
use crate::http::{Config, RequestAuth};
use axum::{
    body::{Body, to_bytes},
    http::{Request as Http, request::Parts},
};
use core_domain::{
    access::{Grant, GrantVerifier, Session, SignedEnvelope, Verification},
    ports::{Authorize, Call},
};
use core_store::ReadTx;
use core_store::postgres::fixture::{Database, call, isolated};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use tower::ServiceExt;
use uuid::Uuid;

pub(crate) struct Auth(pub Uuid);
impl GrantVerifier for Auth {
    async fn verify(&self, v: Verification<'_>, _: &Call) -> Result<Grant> {
        let user = v
            .envelope
            .session_id
            .clone()
            .ok_or(CoreError::Unauthorized)?;
        if !matches!(user.as_str(), "owner" | "member" | "finance" | "unbound") {
            return Err(CoreError::Unauthorized);
        }
        Ok(v.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::User(if user != "member" {
                "local-owner".into()
            } else {
                user.clone()
            }),
            Default::default(),
            1,
            Some(Session {
                id: user,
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
    ) -> Pending<'a, WorkspaceContext> {
        Box::pin(async move {
            let user = parts
                .headers
                .get("authorization")
                .and_then(|s| s.to_str().ok())
                .ok_or(CoreError::Unauthorized)?;
            let raw = serde_json::to_vec(&RouteEnvelope {
                version: ROUTE_VERSION,
                wid: self.0,
                target: Target::Workspace,
                route: format!("{} {}", parts.method, route.0),
                session_id: Some(user.into()),
                session_version: Some(1),
                cut_epoch: 1,
                request_id: Uuid::new_v4(),
                deadline: i64::MAX,
                nonce: "test".into(),
            })
            .unwrap();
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
pub(crate) async fn fixture(db: &Database) -> (AppState, WorkspaceContext, WriteFence) {
    let store = db.store().await;
    let auth = Arc::new(Auth(db.wid));
    let ctx = auth
        .authorize(
            RouteId("/api/config"),
            &Http::post("/api/config")
                .header("authorization", "owner")
                .body(())
                .unwrap()
                .into_parts()
                .0,
            &call(),
        )
        .await
        .unwrap();
    let fence = ctx.claim(&store, &call()).await.unwrap();
    db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid()); INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');").await;
    let state = AppState::new(
        Default::default(),
        Config {
            core_id: "test".into(),
            now: std::time::SystemTime::now,
        },
        store,
        auth,
    );
    (state, ctx, fence)
}
pub(crate) async fn post_json(app: &axum::Router, user: &str, url: &str, v: Value) -> (u16, Value) {
    let resp = app
        .clone()
        .oneshot(
            Http::post(url)
                .header("authorization", user)
                .body(Body::from(v.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let code = resp.status().as_u16();
    let bytes = to_bytes(resp.into_body(), 500_000).await.unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("SYNTHETIC_KEY"));
    (code, serde_json::from_slice(&bytes).unwrap())
}

use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Partners {
    deletes: AtomicUsize,
    probes: AtomicUsize,
    stop_on_reserve: std::sync::OnceLock<tokio_util::sync::CancellationToken>,
    stop_on_delete: std::sync::OnceLock<tokio_util::sync::CancellationToken>,
    confirmed: std::sync::atomic::AtomicBool,
    present: std::sync::atomic::AtomicBool,
    journal: Option<TestJournal>,
    stages: AtomicUsize,
    attachments: AtomicUsize,
    pending: AtomicUsize,
}
impl Partners {
    fn access(&self, ctx: &WorkspaceContext) -> Access {
        let finance_bot = match ctx.session().map(|s| s.id.as_str()) {
            Some("finance") => Some("finance-bot".to_owned()),
            Some("unbound") => Some(String::new()),
            _ => None,
        };
        Access {
            owner: matches!(ctx.principal(),Principal::User(n) if n=="local-owner"),
            platform: None,
            finance_bot,
        }
    }
}
impl ReadLinks<PgRead> for Partners {
    fn authorize_read<'a>(
        &'a self,
        tx: &'a mut PgRead,
        _: Action,
        _: Option<&'a str>,
    ) -> Pending<'a, Access> {
        Box::pin(async move { Ok(self.access(tx.context())) })
    }
}
impl<T> AttachmentStatus<T> for Partners {
    fn attachment_status<'a>(
        &'a self,
        _: &'a mut T,
        _: &'a str,
        _: &'a str,
    ) -> Pending<'a, AttachmentState> {
        Box::pin(async move {
            Ok(match self.attachments.load(Ordering::Relaxed) {
                0 => AttachmentState::Complete,
                1 => AttachmentState::Pending,
                _ => AttachmentState::NeedsRetry,
            })
        })
    }
}

fn cleaners(links: &Arc<Partners>) -> Cleaners {
    domain_cleaners(links, false)
}
fn domain_cleaners(links: &Arc<Partners>, integrated: bool) -> Cleaners {
    let mut domains = std::collections::BTreeSet::new();
    let mut phase = Phase::References;
    loop {
        domains.extend(phase.owners().iter().copied());
        if phase == Phase::Finish {
            break;
        }
        phase = Phase::parse(phase.next()).unwrap();
    }
    Cleaners::new(domains.into_iter().map(|d| {
        if integrated && d == CleanupOwner::D19 {
            return core_store::domains::feishu::FeishuCleanup::registration();
        }
        if integrated && d == CleanupOwner::D26 {
            return core_store::domains::library::LibraryCleanup::registration();
        }
        let cleaner: Arc<dyn Cleaner<PgWrite>> = if integrated
            && matches!(
                d,
                CleanupOwner::D07 | CleanupOwner::D08 | CleanupOwner::D11 | CleanupOwner::D27
            ) {
            Arc::new(core_store::domains::bots::fixture::FixtureCleaner(d))
        } else {
            links.clone()
        };
        (d, cleaner)
    }))
    .unwrap()
}

impl Cleaner<PgWrite> for Partners {
    fn clean<'a>(&'a self, _: &'a mut PgWrite, p: Cleanup<'a>) -> Pending<'a, Page> {
        Box::pin(async move {
            self.stages.fetch_add(1, Ordering::Relaxed);
            let next = (p.phase == Phase::References && p.cursor.is_empty()).then(|| "64".into());
            Ok(Page { next })
        })
    }
    fn verify<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Ok(true) })
    }
}
impl Links<PgWrite> for Partners {
    fn authorize<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        _: Action,
        _: Option<&'a str>,
    ) -> Pending<'a, Access> {
        Box::pin(async move { Ok(self.access(tx.context())) })
    }
    fn update<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        update: Update<'a>,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            if matches!(update, Update::Bootstrap) {
                tx.lock_inbox(bot).await?;
            }
            Ok(())
        })
    }
    fn approval_version<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, i64> {
        Box::pin(async { Ok(1) })
    }
    fn inspect<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, Impact> {
        Box::pin(async move {
            let mut impact = tx.inspect_bot(bot).await?;
            impact.pending |= self.pending.load(Ordering::Relaxed) > 0;
            Ok(impact)
        })
    }
    fn reserve_object<'a>(
        &'a self,
        _: &'a mut PgWrite,
        key: &'a str,
        _: &'a str,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            if let Some(stop) = self.stop_on_reserve.get() {
                stop.cancel();
            }
            if key == "offline" {
                return Err(CoreError::Busy);
            }
            Ok(key != "held")
        })
    }
}
impl Objects for Partners {
    fn check_delete<'a>(&'a self, _: &'a str, _: &'a str, _: Uuid) -> Pending<'a, Deleted> {
        Box::pin(async move {
            self.probes.fetch_add(1, Ordering::Relaxed);
            if self.confirmed.load(Ordering::Relaxed) {
                Ok(Deleted::Confirmed)
            } else if self.present.load(Ordering::Relaxed) {
                Ok(Deleted::Present)
            } else {
                Err(CoreError::Timeout)
            }
        })
    }
    fn delete<'a>(&'a self, key: &'a str, _: &'a str, _: Uuid) -> Pending<'a, Deleted> {
        Box::pin(async move {
            assert_ne!(key, "held");
            let n = self.deletes.fetch_add(1, Ordering::Relaxed);
            if let Some(stop) = self.stop_on_delete.get() {
                stop.cancel();
                tokio::task::yield_now().await;
            }
            Ok(if key == "unknown" {
                Deleted::Unknown
            } else if n == 0 {
                Deleted::NotExecuted
            } else {
                Deleted::Confirmed
            })
        })
    }
}
struct TestJournal(std::path::PathBuf);

impl TestJournal {
    fn open(db: &Database) -> (Self, ProtectionLog) {
        let dir = std::env::temp_dir().join(format!("d06-bots-{}", Uuid::new_v4()));
        let builder = &mut std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir).unwrap();
        let log = ProtectionLog::open_workspace(&dir, db.cut, db.wid).unwrap();
        (Self(ProtectionLog::path(&dir, db.cut, Some(db.wid))), log)
    }
}

impl Drop for TestJournal {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

async fn state(db: &Database) -> (AppState, WorkspaceContext, WriteFence, Arc<Partners>) {
    let (state, ctx, fence) = fixture(db).await;
    let (journal, protection) = TestJournal::open(db);
    let links = Arc::new(Partners {
        journal: Some(journal),
        ..Default::default()
    });
    let state = state.with_service(Bots {
        protection,
        cipher: Arc::new(WorkspaceCipher::from_root(&[7; 32], None).unwrap()),
        links: links.clone(),
        reads: links.clone(),
        cleaners: cleaners(&links),
        objects: links.clone(),
    });
    (state, ctx, fence, links)
}
async fn get_url(app: &axum::Router, url: &str) -> Response {
    app.clone()
        .oneshot(
            Http::get(url)
                .header("authorization", "owner")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}
async fn upload(app: &axum::Router) -> String {
    let (status, response) = post_json(
        app,
        "owner",
        "/api/bots/avatars",
        json!({"data":"iVBORw0KGgo="}),
    )
    .await;
    assert_eq!(status, 200, "{response}");
    response["id"].as_str().unwrap().into()
}
async fn create(app: &axum::Router, name: &str) -> String {
    let (s, v) = post_json(app, "owner", "/api/bots", json!({"name":name,"main":true})).await;
    assert_eq!(s, 200, "{v}");
    v["id"].as_str().unwrap().into()
}
#[tokio::test]
async fn bootstrap_handles_empty_workspaces_and_anchors_only_missing_active_inboxes() {
    for empty in [true, false] {
        isolated(move |db| async move {
            let (app, ctx, fence) = fixture(&db).await;
            let store = app.store().unwrap();
            if !empty {
                db.seed(
                    store,
                    &ctx,
                    &fence,
                    "INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status)
                    VALUES (app.current_wid(),'a','personal','local-owner','active'),
                           (app.current_wid(),'b','personal','local-owner','archived')",
                )
                .await;
            }
            for _ in 0..2 {
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                tx.bootstrap_bots(&Partners::default()).await.unwrap();
                tx.commit().await.unwrap();
            }
            let count: i64 =
                sqlx::query_scalar("SELECT count(*) FROM app.agent_bootstrap WHERE wid=$1")
                    .bind(db.wid)
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
            assert_eq!(count, 1);
            let ids: Vec<String> =
                sqlx::query_scalar("SELECT bot_id FROM app.inbox WHERE wid=$1 ORDER BY bot_id")
                    .bind(db.wid)
                    .fetch_all(&db.admin)
                    .await
                    .unwrap();
            assert_eq!(
                ids,
                if empty {
                    Vec::<String>::new()
                } else {
                    vec!["a".to_owned()]
                }
            );
        })
        .await;
    }
}

#[tokio::test]
async fn profiles_avatars_skills_versions_and_archive() {
    isolated(|db| async move {
        let (state, ctx, fence, _) = state(&db).await;
        let app = crate::http::router(&[ROUTES], state.clone());
        let store = state.store().unwrap();
        assert_eq!(ROUTES.len(), 14);
        let send = |path, data| post_json(&app, "owner", path, data);
        assert_eq!(post_json(&app, "", "/api/bots", json!({})).await.0, 401);
        // The isolated fixture has no background sync-outbox publisher.
        store.publish_sync(&ctx, &fence).await.unwrap();
        let before = store.read(&ctx).await.unwrap().cursor().await.unwrap().0;
        let id = create(&app, "bot").await;
        store.publish_sync(&ctx, &fence).await.unwrap();
        let other = create(&app, "other").await;
        store.publish_sync(&ctx, &fence).await.unwrap();
        let after = store.read(&ctx).await.unwrap().cursor().await.unwrap().0;
        assert_eq!(after, before + 2);
        let ordered: Vec<String> =
            sqlx::query_scalar("SELECT id FROM app.bots WHERE wid=$1 ORDER BY legacy_seq")
                .bind(db.wid)
                .fetch_all(&db.admin)
                .await
                .unwrap();
        assert_eq!(ordered, [id.clone(), other.clone()]);
        let foreign = core_store::test_support::workspace(Uuid::new_v4(), 1).0;
        assert!(store.read(&foreign).await.is_err());
        assert_eq!(
            post_json(
                &app,
                "member",
                "/api/bots/lifecycle/preview",
                json!({"botId":id,"action":"delete"})
            )
            .await
            .0,
            403
        );
        let profile = json!({"id":id,"version":1,"name":"changed","expertise":["a"," a "]});
        let (left, right) = tokio::join!(
            send("/api/bots/update", profile.clone()),
            send("/api/bots/update", profile)
        );
        assert!(matches!((left.0, right.0), (200, 400) | (400, 200)));
        let policy = json!({"id":id,"version":1,"tools":["device.wake","skill.read"]});
        assert_eq!(send("/api/bots/policy", policy.clone()).await.0, 200);
        assert_eq!(
            send("/api/bots/policy", policy).await.1["error"],
            "权限已变化，请刷新"
        );
        assert_eq!(
            send(
                "/api/bots/approval-mode",
                json!({"id":id,"version":1,"mode":"full"})
            )
            .await
            .0,
            200
        );
        assert_eq!(
            send(
                "/api/bots/approval-mode",
                json!({"id":id,"version":2,"mode":"full"})
            )
            .await
            .1["error"],
            "权限模式已变化，请刷新"
        );
        assert_eq!(
            send("/api/bots/avatars", json!({"data":"AAAA"})).await.0,
            400
        );
        let avatar = upload(&app).await;
        let url = format!("/api/bots/avatars/{avatar}");
        let reply = get_url(&app, &url).await;
        assert_eq!(reply.headers()["content-type"], "image/png");
        assert_eq!(reply.headers()["content-length"], "8");
        assert_eq!(reply.headers()["x-content-type-options"], "nosniff");
        let custom = json!({"id":id,"version":0,"appearance":{"kind":"custom","id":avatar}});
        assert_eq!(send("/api/bots/appearance", custom.clone()).await.0, 200);
        assert_eq!(
            send("/api/bots/appearance", custom).await.1["error"],
            "头像已在其他设备更新，请关闭后重新打开"
        );
        let shared = json!({"id":other,"version":0,"appearance":{"kind":"custom","id":avatar}});
        assert_eq!(send("/api/bots/appearance", shared).await.0, 200);
        for bot in [&id, &other] {
            assert_eq!(
                send(
                    "/api/bots/appearance",
                    json!({"id":bot,"version":1,"appearance":{"kind":"plush","id":"blue"}})
                )
                .await
                .0,
                200
            );
            assert_eq!(
                get_url(&app, &url).await.status().as_u16(),
                if bot == &id { 200 } else { 404 }
            );
        }
        let skills = get_url(&app, "/api/agents/skills").await;
        let list: Value =
            serde_json::from_slice(&to_bytes(skills.into_body(), 16384).await.unwrap()).unwrap();
        assert_eq!(list["skills"].as_array().unwrap().len(), 6);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let create = json!({"action":"skill.create","title":"试验","content":" keep "});
        tx.change_bot_skill(&id, "skill", &create).await.unwrap();
        assert_eq!(
            tx.bot_skills(&id, &json!({"offset":6})).await.unwrap()["skills"][0]["id"],
            "skill"
        );
        assert!(tx.bot_skill(&other, "skill").await.is_err());
        assert_eq!(
            tx.bot_skill(&id, "skill").await.unwrap()["content"],
            " keep "
        );
        assert!(
            tx.change_bot_skill(
                &id,
                "x",
                &json!({"action":"skill.delete","skillId":"memory","expectedVersion":1})
            )
            .await
            .is_err()
        );
        let edit =
            json!({"action":"skill.update","skillId":"skill","expectedVersion":1,"content":"new"});
        tx.change_bot_skill(&id, "x", &edit).await.unwrap();
        assert!(tx.change_bot_skill(&id, "y", &edit).await.is_err());
        tx.commit().await.unwrap();
        assert_eq!(
            send(
                "/api/bots/model",
                json!({"id":id,"model":"chat","version":0})
            )
            .await
            .1["error"],
            "请先配置模型连接"
        );
        assert_eq!(
            send("/api/bots/archive", json!({"id":id,"version":1}))
                .await
                .0,
            400
        );
        let result = send("/api/bots/archive", json!({"id":id,"version":2})).await;
        assert_eq!(result, (200, json!({"ok":true})));
    })
    .await
}

async fn preview(app: &axum::Router, bot: &str, action: &str) -> Value {
    let (s, v) = post_json(
        app,
        "owner",
        "/api/bots/lifecycle/preview",
        json!({"botId":bot,"action":action}),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    v
}
async fn execute(app: &axum::Router, ticket: &Value, request: &str) -> (u16, Value) {
    post_json(
        app,
        "owner",
        "/api/bots/lifecycle/execute",
        json!({"previewId":ticket["previewId"],"requestId":request}),
    )
    .await
}
#[tokio::test]
async fn compact_confirmation_rechecks_live_work_but_not_completed_history() {
    isolated(|db| async move {
        let (state, ctx, fence, _) = state(&db).await;
        let app = crate::http::router(&[ROUTES], state.clone());
        let store = state.store().unwrap();
        let id = create(&app, "guard").await;
        let path = "/api/bots/lifecycle/preview";
        let body = json!({"botId":id, "action":"delete", "includeCounts":false});
        assert_eq!(post_json(&app, "member", path, body.clone()).await.0, 403);
        let (status, ticket) = post_json(&app, "owner", path, body.clone()).await;
        assert_eq!(status, 200);
        assert_eq!(ticket["name"], "guard");
        assert!(ticket.get("counts").is_none());
        assert_eq!(ticket["blocked"], false);
        db.seed(store, &ctx, &fence, &format!("
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
              VALUES(app.current_wid(),'c','{id}','local-owner','open');
            INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms)
              VALUES(app.current_wid(),'msg','{id}','local-owner',1,'user','message','source','sample',1);
            INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,bot_id,priority,status,created_at,updated_at)
              VALUES(app.current_wid(),'td','personal','local-owner','t','{id}','普通','todo',1,1);
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
              VALUES(app.current_wid(),'t','{id}','local-owner','c','running',1,100)")).await;
        let busy = preview(&app, &id, "delete").await;
        assert_eq!(busy["counts"],json!({"conversations":1,"messages":1,"todos":1,"memories":0,"routines":0}));
        assert_eq!(busy["blocked"],true);
        assert_eq!(busy["stoppable"],true);
        assert_eq!(execute(&app,&ticket,"confirm").await.0,409);
        db.seed(store,&ctx,&fence,&format!("
            UPDATE app.tasks SET status='succeeded',ended_at=50 WHERE id='t';
            INSERT INTO app.archive_upload(wid,id,session_id,bot_id,name,mime,size,updated)
              VALUES(app.current_wid(),'upload','s','{id}','a.txt','text/plain',1,1)")).await;
        let (_, uploading) = post_json(&app, "owner", path, body).await;
        assert!(uploading.get("counts").is_none());
        assert_eq!(uploading["blockers"], json!(["处理中的附件"]));
        assert_eq!(uploading["stoppable"], false);
        assert_eq!(execute(&app,&ticket,"confirm").await.0,409);
        db.seed(store,&ctx,&fence,&format!("
            DELETE FROM app.archive_upload WHERE id='upload';
            INSERT INTO app.chat_attachments(wid,id,name,mime,size,bot_id,session_id,created_at)
              VALUES(app.current_wid(),'a','a.txt','text/plain',1,'{id}','s',1);
            INSERT INTO app.pending_attachment_uploads(wid,attachment_id,object_key,created_at)
              VALUES(app.current_wid(),'a','oss/a',1)")).await;
        let (_, pending) = post_json(&app, "owner", path,
            json!({"botId":id,"action":"delete","locale":"en","includeCounts":false})).await;
        assert_eq!(pending["blockers"], json!(["Attachment uploads in progress"]));
        assert_eq!(execute(&app,&ticket,"confirm").await.0,409);
        db.seed(store,&ctx,&fence,"
            INSERT INTO app.attachment_objects(wid,attachment_id,object_key,ciphertext_hash)
              VALUES(app.current_wid(),'a','oss/a','test');
            DELETE FROM app.pending_attachment_uploads WHERE attachment_id='a'").await;
        let ready = preview(&app, &id, "delete").await;
        assert_eq!(ready["blocked"],false);
        let (first, retry) = tokio::join!(
            execute(&app, &ticket, "confirm"),
            execute(&app, &ticket, "confirm")
        );
        assert_eq!(first.0, 202);
        assert_eq!(retry, first);
    }).await
}

#[tokio::test]
async fn compact_reset_ticket_still_binds_the_target_action_and_expiry() {
    isolated(|db| async move {
        let (state, ctx, fence, _) = state(&db).await;
        let app = crate::http::router(&[ROUTES], state.clone());
        let store = state.store().unwrap();
        let bot = create(&app, "before").await;
        let path = "/api/bots/lifecycle/preview";
        let body = json!({"botId":bot,"action":"reset_memory","includeCounts":false});
        let (code, ticket) = post_json(&app, "owner", path, body.clone()).await;
        assert_eq!(code, 200);
        assert!(ticket.get("counts").is_none());
        assert_eq!(
            post_json(
                &app,
                "owner",
                "/api/bots/archive",
                json!({"id":bot,"previewId":ticket["previewId"]})
            )
            .await
            .0,
            409
        );
        db.seed(
            store,
            &ctx,
            &fence,
            "UPDATE app.bots SET name='after',version=version+1",
        )
        .await;
        assert_eq!(execute(&app, &ticket, "rename").await.0, 409);
        let (_, expired) = post_json(&app, "owner", path, body.clone()).await;
        db.seed(
            store,
            &ctx,
            &fence,
            "UPDATE app.bot_previews SET expires_at=0",
        )
        .await;
        assert_eq!(execute(&app, &expired, "expired").await.0, 409);
        let (_, fresh) = post_json(&app, "owner", path, body).await;
        let (code, result) = execute(&app, &fresh, "reset").await;
        assert_eq!(code, 202);
        assert!(result["replacementId"].is_string());
    })
    .await;
}

#[tokio::test]
async fn durable_cleanup_replays_requests_resumes_pages_and_protects_shared_objects() {
    isolated(|db| async move {
        let (state, ctx, fence, partners) = state(&db).await;
        let app = crate::http::router(&[ROUTES], state.clone());
        let store = state.store().unwrap();
        let bot = create(&app, "one").await;
        let other = create(&app, "other").await;
        let old = preview(&app, &other, "delete").await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.change_bot_skill(
            &bot,
            "s",
            &json!({"action":"skill.create","title":"kept","content":"test"}),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let ticket = preview(&app, &bot, "reset_memory").await;
        let (s, result) = execute(&app, &ticket, "op").await;
        assert_eq!(s, 202, "{result}");
        assert_eq!(result["status"], "cleaning");
        assert_eq!(execute(&app, &ticket, "op").await, (s, result.clone()));
        assert_eq!(execute(&app, &old, "op").await.0, 409);
        // Legacy waiters are owned by D06. A D14 page never supplies keys.
        db.seed(
            store,
            &ctx,
            &fence,
            "INSERT INTO app.bot_lifecycle_objects(wid,operation_id,object_key)
           VALUES(app.current_wid(),'op','held'),(app.current_wid(),'op','object')",
        )
        .await;
        let fresh = result["replacementId"].as_str().unwrap();
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .bot_skill(fresh, "s")
                .await
                .is_ok()
        );
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let work = tx.next_cleanup().await.unwrap().unwrap();
        tx.clean_bot(&cleaners(&partners), &work).await.unwrap();
        tx.commit().await.unwrap();
        db.phase("RUST_ACTIVE").await;
        let next = db.fresh_store().await;
        let fence = ctx.claim(&next, &call()).await.unwrap();
        let mut tx = next.write(&ctx, &fence).await.unwrap();
        assert!(
            tx.execute_bot(
                partners.as_ref(),
                &state.service::<Bots>().unwrap().protection,
                "old",
                old["previewId"].as_str().unwrap(),
                None
            )
            .await
            .is_err()
        );
        drop(tx);
        let owned = AppState::new(
            Default::default(),
            Config {
                core_id: "test".into(),
                now: std::time::SystemTime::now,
            },
            next.clone(),
            Arc::new(Auth(db.wid)),
        )
        .with_service(Bots {
            protection: state.service::<Bots>().unwrap().protection.clone(),
            cipher: Arc::new(WorkspaceCipher::from_root(&[7; 32], None).unwrap()),
            links: partners.clone(),
            reads: partners.clone(),
            cleaners: cleaners(&partners),
            objects: partners.clone(),
        });
        let run = |phase| jobs::Run {
            state: owned.clone(),
            context: ctx.clone(),
            fence: fence.clone(),
            phase,
            stop: Default::default(),
        };
        sweep(run(jobs::Phase::Recover)).await.unwrap();
        sweep(run(jobs::Phase::Tick)).await.unwrap();
        assert_eq!(partners.stages.load(Ordering::Relaxed), 24);
        let status = next
            .read(&ctx)
            .await
            .unwrap()
            .bot_operation("op", partners.as_ref())
            .await
            .unwrap();
        assert_eq!(status.status, "needs_retry");
        assert_eq!(partners.deletes.load(Ordering::Relaxed), 1);
        tokio::time::sleep(Duration::from_millis(1100)).await;
        sweep(run(jobs::Phase::Tick)).await.unwrap();
        let status = next
            .read(&ctx)
            .await
            .unwrap()
            .bot_operation("op", partners.as_ref())
            .await
            .unwrap();
        assert_eq!(status.status, "completed");
        assert_eq!(partners.deletes.load(Ordering::Relaxed), 2);
        let reply = get_url(
            &crate::http::router(&[ROUTES], owned),
            "/api/bots/lifecycle/operations/op",
        )
        .await;
        assert_eq!(reply.status(), 200);
    })
    .await
}
#[tokio::test]
async fn shutdown_stops_claims_during_reference_checks_but_drains_a_sent_delete() {
    use tokio_util::sync::CancellationToken;
    isolated(|db| async move {
        let (state, ctx, fence, partners) = state(&db).await;
        let app = crate::http::router(&[ROUTES], state.clone());
        let store = state.store().unwrap();
        let tick = |stop| jobs::Run {
            state: state.clone(),
            context: ctx.clone(),
            fence: fence.clone(),
            phase: jobs::Phase::Tick,
            stop,
        };
        for key in ["unknown", "one", "two"] {
            let avatar = upload(&app).await;
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.attach_avatar_object(&avatar, key).await.unwrap();
            tx.drop_avatar(&avatar, None).await.unwrap();
            tx.commit().await.unwrap();
            if key == "unknown" {
                sweep(tick(CancellationToken::new())).await.unwrap();
            }
        }
        let stopped = CancellationToken::new();
        stopped.cancel();
        assert_eq!(sweep(tick(stopped)).await.unwrap(), None);
        assert_eq!(partners.probes.load(Ordering::Relaxed), 0);
        assert_eq!(partners.deletes.load(Ordering::Relaxed), 1);

        // Stop inside the last reference lookup. Roll back both the
        // reservation and the uncommitted claim without consuming a send.
        partners.confirmed.store(true, Ordering::Relaxed);
        let checking = CancellationToken::new();
        partners.stop_on_reserve.set(checking.clone()).unwrap();
        assert_eq!(sweep(tick(checking)).await.unwrap(), None);
        assert_eq!(partners.probes.load(Ordering::Relaxed), 1);
        assert_eq!(partners.deletes.load(Ordering::Relaxed), 1);
        let counts = "SELECT count(*) FILTER(WHERE state='ready' AND attempts=0),
            count(*) FILTER(WHERE state='sent' AND receipt_ref='deleted'),
            (SELECT count(*) FROM app.bot_object_reservations)
            FROM app.outbox WHERE kind='bots.object.delete'";
        let before: (i64, i64, i64) = sqlx::query_as(counts).fetch_one(&db.admin).await.unwrap();
        assert_eq!(before, (2, 1, 0));

        // Stop after dispatch and yield before returning the receipt.
        let sending = CancellationToken::new();
        partners.stop_on_delete.set(sending.clone()).unwrap();
        assert_eq!(sweep(tick(sending)).await.unwrap(), None);
        assert_eq!(partners.deletes.load(Ordering::Relaxed), 2);
        let after: (i64, i64, i64) = sqlx::query_as(counts).fetch_one(&db.admin).await.unwrap();
        assert_eq!(after, (1, 2, 0));
        sweep(tick(CancellationToken::new())).await.unwrap();
        let resumed: (i64, i64, i64) = sqlx::query_as(counts).fetch_one(&db.admin).await.unwrap();
        assert_eq!(resumed, (0, 3, 0));
        assert_eq!(partners.deletes.load(Ordering::Relaxed), 3);
    })
    .await;
}

#[tokio::test]
async fn busy_storage_receipts_retry_the_write_without_repeating_delete_or_probe() {
    isolated(|db| async move {
        let (state, ctx, fence, partners) = state(&db).await;
        let store = state.store().unwrap();
        let app = crate::http::router(&[ROUTES],state.clone());
        // The sequence survives rollback. Fail twice per observation, then
        // exhaust all four registration attempts for a separate object.
        sqlx::raw_sql("
            CREATE SEQUENCE app.bot_registration_calls;
            CREATE FUNCTION app.busy_bot_result() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $$
            BEGIN
                IF nextval('app.bot_registration_calls') NOT IN (3,6) THEN
                    RAISE EXCEPTION 'busy' USING ERRCODE='55P03';
                END IF;
                RETURN NEW;
            END $$;
            CREATE TRIGGER busy_bot_result BEFORE UPDATE ON app.outbox FOR EACH ROW
              WHEN (NEW.kind='bots.object.delete' AND NEW.state IN ('sent','unknown'))
              EXECUTE FUNCTION app.busy_bot_result();").execute(&db.admin).await.unwrap();
        let tick = || jobs::Run {
            state: state.clone(), context: ctx.clone(), fence: fence.clone(),
            phase: jobs::Phase::Tick, stop: Default::default(),
        };
        for key in ["unknown","exhausted"] {
            let avatar = upload(&app).await;
            let mut tx = store.write(&ctx,&fence).await.unwrap();
            tx.attach_avatar_object(&avatar,key).await.unwrap();
            tx.drop_avatar(&avatar,None).await.unwrap();
            tx.commit().await.unwrap();
            if key == "unknown" {
                sweep(tick()).await.unwrap();
                partners.confirmed.store(true,Ordering::Relaxed);
                sweep(tick()).await.unwrap();
                assert_eq!(partners.deletes.load(Ordering::Relaxed),1);
                assert_eq!(partners.probes.load(Ordering::Relaxed),1);
            } else {
                assert_eq!(sweep(tick()).await,Err(CoreError::UnknownEffect));
                let mut tx = store.write(&ctx,&fence).await.unwrap();
                assert_eq!(tx.guard_bot_object_reference(key).await,Err(CoreError::Conflict));
                drop(tx);
                sweep(tick()).await.unwrap();
            }
        }
        assert_eq!(partners.deletes.load(Ordering::Relaxed),2);
        let calls: i64 = sqlx::query_scalar("SELECT last_value FROM app.bot_registration_calls")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(calls,10);
        let states: Vec<(String,i32)> = sqlx::query_as(
            "SELECT state,attempts FROM app.outbox WHERE kind='bots.object.delete' ORDER BY state")
            .fetch_all(&db.admin).await.unwrap();
        assert_eq!(states,[("sending".into(),1),("sent".into(),1)]);
    }).await;
}

#[tokio::test]
async fn avatar_objects_are_fenced_while_result_is_unknown() {
    isolated(|db| async move {
        let (state, ctx, fence, partners) = state(&db).await;
        let app = crate::http::router(&[ROUTES], state.clone());
        let store = state.store().unwrap();
        let first = upload(&app).await;
        let next = upload(&app).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.attach_avatar_object(&first, "avatar").await.unwrap();
        tx.drop_avatar(&first, None).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let a = tx.claim_bot_object().await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut claim = tx
            .start_bot_object(partners.as_ref(), a, &Default::default())
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.finish_bot_object(&claim, Deleted::Unknown)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.recover_bot_objects().await.unwrap();
        assert!(tx.claim_bot_object().await.unwrap().is_none());
        assert!(tx.attach_avatar_object(&next, "avatar").await.is_err());
        let attempt=claim.attempt.attempt_id;
        claim.attempt.attempt_id=Uuid::new_v4();
        tx.finish_bot_object(&claim,Deleted::Confirmed).await.unwrap();
        assert!(tx.guard_bot_object_reference("avatar").await.is_err());
        claim.attempt.attempt_id=attempt;
        tx.finish_bot_object(&claim,Deleted::NotExecuted).await.unwrap();
        tx.finish_bot_object(&claim,Deleted::Confirmed).await.unwrap();
        tx.attach_avatar_object(&next,"avatar").await.unwrap();
        tx.commit().await.unwrap();
        let outcome:(String,String)=sqlx::query_as("SELECT state,decision FROM app.outbox x JOIN control.effect_decision d USING(wid,effect_key)
            WHERE d.attempt_id=$1").bind(attempt).fetch_one(&db.admin).await.unwrap();
        assert_eq!(outcome,("ready".into(),"ready".into()));
    })
    .await
}

#[tokio::test]
async fn selected_model_and_user_portrait_survive_an_unrelated_delete() {
    isolated(|db|async move{
    let (state,ctx,fence,partners)=state(&db).await;
    let app=crate::http::router(&[ROUTES],state.clone());
    let store=state.store().unwrap();
    let secret=WorkspaceCipher::from_root(&[7;32],None).unwrap().encrypt("test").unwrap();
    db.seed(store,&ctx,&fence,&format!("INSERT INTO app.secrets(wid,id,ciphertext) VALUES(app.current_wid(),'model-key','{secret}');
      INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,is_default)
      VALUES(app.current_wid(),'default','personal','local-owner','test','openai','https://example.org','model-key','chat','active',1,true)")).await;
    let first=create(&app,"first").await;
    let second=create(&app,"second").await;
    let model=json!({"id":first,"connectionId":"default","model":"chat","reasoning":"off","version":0});
    let saved=post_json(&app,"owner","/api/bots/model",model.clone()).await;
    assert_eq!(saved.0,200);
    assert_eq!(saved.1["selection"]["selected_reasoning"],"off");
    assert_eq!(post_json(&app,"owner","/api/bots/model",model).await.0,400);
    let pic=upload(&app).await;
    let appearance=json!({"kind":"custom","id":pic});
    db.seed(store,&ctx,&fence,&format!("INSERT INTO app.user_preferences(wid,key,value_json,updated_at) VALUES(app.current_wid(),'user.avatar','{}',1)",json!({"appearance":appearance}))).await;
    let update=json!({"id":second,"appearance":appearance,"version":0});
    assert_eq!(post_json(&app,"owner","/api/bots/appearance",update).await.0,200);
    let ticket=preview(&app,&second,"delete").await;
    assert_eq!(execute(&app,&ticket,"delete").await.0,202);
    for _ in 0..24{
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let page=tx.next_cleanup().await.unwrap().unwrap();
        tx.clean_bot(&cleaners(&partners),&page).await.unwrap();
        tx.commit().await.unwrap();
    }
    let profiles=store.read(&ctx).await.unwrap().bot_profiles(&[]).await.unwrap();
    assert_eq!(profiles.len(),1);
    assert_eq!(profiles[0]["id"],first);
    assert!(profiles[0]["policy_json"].as_str().unwrap().contains("device.wake"));
    assert_eq!(get_url(&app,&format!("/api/bots/avatars/{pic}")).await.status(),200);
    let model=store.read(&ctx).await.unwrap().model_book(Some(&first)).await.unwrap();
    assert_eq!(model.require("default").unwrap().selected()["selected_model"],"chat");
 }).await
}

#[tokio::test]
async fn object_recovery_commits_before_busy_keys_and_resumes_at_the_first_unvisited_waiter() {
    isolated(|db| async move {
        let (state, ctx, fence, _) = state(&db).await;
        let store = state.store().unwrap();
        let bot = create(&crate::http::router(&[ROUTES], state.clone()), "busy").await;
        db.seed(store, &ctx, &fence, &format!("
            INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at)
            VALUES(app.current_wid(),'op','preview','{bot}',1);
            INSERT INTO app.bot_lifecycle_objects(wid,operation_id,object_key)
            SELECT app.current_wid(),'op','busy-'||n FROM generate_series(1,12) n
            UNION ALL SELECT app.current_wid(),'op',k FROM unnest(ARRAY['a-first','a-locked','z-last']) k")).await;

        // A real row lock is skipped. A live writer owning a key must not
        // cause recovery to wait for all twelve lock timeouts in sequence.
        let mut held = db.admin.begin().await.unwrap();
        sqlx::query("SELECT object_key FROM app.bot_lifecycle_objects WHERE object_key='a-locked' FOR UPDATE")
            .fetch_one(&mut *held).await.unwrap();
        let locks = sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended(wid::text||object_key,607))
            FROM app.bot_lifecycle_objects WHERE object_key LIKE 'busy-%'")
            .fetch_all(&mut *held).await.unwrap();
        assert_eq!(locks.len(), 12);

        for round in 1..=4 {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert!(tx.recover_bot_objects().await.unwrap());
            assert!(tx.batch_full());
            if round == 1 {
                // The unprocessed suffix isn't pinned by this transaction.
                sqlx::query("SELECT object_key FROM app.bot_lifecycle_objects
                    WHERE object_key='z-last' FOR UPDATE NOWAIT")
                    .fetch_one(&db.admin).await.unwrap();
            }
            assert_eq!(tx.commit().await.unwrap().effects.len(), usize::from(round == 1));
            let counts: (i64,i64,i64) = sqlx::query_as(
                "SELECT count(*) FILTER(WHERE enqueue_at IS NULL),
                        count(*) FILTER(WHERE enqueue_at>0),count(*) FILTER(WHERE enqueue_at=0)
                 FROM app.bot_lifecycle_objects")
                .fetch_one(&db.admin).await.unwrap();
            assert_eq!(counts, (1, 3*round, 14-3*round));
        }
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(!tx.recover_bot_objects().await.unwrap());
        assert_eq!(tx.commit().await.unwrap().effects.len(), 1);
        let tail: bool = sqlx::query_scalar("SELECT enqueue_at IS NULL FROM app.bot_lifecycle_objects WHERE object_key='z-last'")
            .fetch_one(&db.admin).await.unwrap();
        assert!(tail);
        held.rollback().await.unwrap();

        // Advance the retry deadlines and reopen the store. Both the
        // skipped waiter and all deferred keys must be recoverable.
        db.seed(store, &ctx, &fence, "UPDATE app.bot_lifecycle_objects SET enqueue_at=0 WHERE enqueue_at>0").await;
        db.phase("RUST_ACTIVE").await;
        let next = db.fresh_store().await;
        let fence = ctx.claim(&next,&call()).await.unwrap();
        let mut tx = next.write(&ctx, &fence).await.unwrap();
        assert!(!tx.recover_bot_objects().await.unwrap());
        assert_eq!(tx.commit().await.unwrap().effects.len(), 13);
        let totals: (i64,i64) = sqlx::query_as(
            "SELECT count(enqueue_at),(SELECT count(*) FROM app.outbox WHERE kind='bots.object.delete')
             FROM app.bot_lifecycle_objects")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(totals, (0,15));
    }).await;
}

#[tokio::test]
async fn recovery_isolates_an_invalid_import_and_claims_cleanup_pages() {
    isolated(|db| async move {
        let (state, ctx, fence, _) = state(&db).await;
        let store = state.store().unwrap();
        let app = crate::http::router(&[ROUTES], state.clone());
        let bot = create(&app, "cleanup").await;
        db.seed(store, &ctx, &fence, &format!("
            INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at)
              SELECT app.current_wid(),n::text,n::text,'{bot}',n FROM generate_series(1,10000) AS n;
            INSERT INTO app.bot_lifecycle_objects(wid,operation_id,object_key)
              VALUES(app.current_wid(),'1','bad'), (app.current_wid(),'1','good');
            UPDATE app.bot_lifecycle_operations SET phase='finish' WHERE id='1'")).await;
        // Force a real SQL error after the first key was marked as queued.
        sqlx::query("ALTER TABLE app.bot_object_cleanup ADD CHECK (object_key<>'bad')")
            .execute(&db.admin).await.unwrap();
        sqlx::query("ANALYZE app.bot_lifecycle_operations").execute(&db.admin).await.unwrap();
        let plan: Vec<String> = sqlx::query_scalar("EXPLAIN SELECT id FROM app.bot_lifecycle_operations
            WHERE wid=$1 AND phase<>'done' AND retry_at<=1 ORDER BY retry_at,created_at,id LIMIT 1 FOR UPDATE SKIP LOCKED")
            .bind(db.wid).fetch_all(&db.admin).await.unwrap();
        assert!(plan.iter().any(|line| line.contains("bot_lifecycle_pending")), "{plan:?}");
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(!tx.recover_bot_objects().await.unwrap());
        tx.commit().await.unwrap();
        let queued: Vec<(String, bool)> = sqlx::query_as("SELECT object_key, enqueue_at IS NULL
            FROM app.bot_lifecycle_objects WHERE wid=$1 ORDER BY object_key")
            .bind(db.wid).fetch_all(&db.admin).await.unwrap();
        assert_eq!(queued, [("bad".into(),false),("good".into(),true)]);
        // The same SQL error recurs at the head. A spent budget must
        // leave both rows due, then the next tick can still commit "later".
        db.seed(store,&ctx,&fence,"UPDATE app.bot_lifecycle_objects SET enqueue_at=0 WHERE object_key='bad';
            INSERT INTO app.bot_lifecycle_objects(wid,operation_id,object_key)
            VALUES(app.current_wid(),'1','later')").await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tokio::time::sleep(Duration::from_millis(850)).await;
        assert!(tx.recover_bot_objects().await.unwrap());
        assert!(tx.commit().await.unwrap().effects.is_empty());
        let due: i64 = sqlx::query_scalar("SELECT count(*) FROM app.bot_lifecycle_objects WHERE enqueue_at=0")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(due,2);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(!tx.recover_bot_objects().await.unwrap());
        assert_eq!(tx.commit().await.unwrap().effects.len(),1);
        let status: (bool,bool) = sqlx::query_as("SELECT
            (SELECT enqueue_at>0 FROM app.bot_lifecycle_objects WHERE object_key='bad'),
            (SELECT enqueue_at IS NULL FROM app.bot_lifecycle_objects WHERE object_key='later')")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(status,(true,true));
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(tx.next_cleanup().await.unwrap().unwrap().id,"1");
        let free: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM app.bot_lifecycle_operations WHERE wid=$1 AND id='1' FOR UPDATE SKIP LOCKED)")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        assert!(!free, "the claimed cleanup row must stay pinned");
        assert!(tx.claim_bot_object().await.unwrap().is_some());
        tx.commit().await.unwrap();
    }).await;
}

#[tokio::test]
async fn bulk_changes_preserve_tickets_and_reject_a_retired_destination() {
    isolated(|db| async move {
        let (state, ctx, fence, _) = state(&db).await;
        let store = state.store().unwrap();
        let app = crate::http::router(&[ROUTES], state.clone());
        let first = create(&app, "first").await;
        let second = create(&app, "second").await;
        let old = preview(&app, &first, "delete").await;
        db.seed(
            store,
            &ctx,
            &fence,
            &format!(
                "
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES
                (app.current_wid(),'a','{first}','local-owner','open'),
                (app.current_wid(),'b','{first}','local-owner','open'),
                (app.current_wid(),'c','{second}','local-owner','open');
            UPDATE app.conversations SET bot_id='{second}' WHERE id='a';
            UPDATE app.conversations SET title='changed' WHERE id='b';
            DELETE FROM app.conversations;"
            ),
        )
        .await;
        assert_eq!(execute(&app, &old, "retire").await.0, 202);
        let mut tx = db.runtime.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(db.wid.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("SELECT control.bind_writer($1,1,$2,1)")
            .bind(db.cut)
            .bind(fence.owner_boot())
            .execute(&mut *tx)
            .await
            .unwrap();
        let result = sqlx::query(
            "INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES
                (app.current_wid(),'d',$1,'local-owner','open'),
                (app.current_wid(),'e',$2,'local-owner','open')",
        )
        .bind(&second)
        .bind(&first)
        .execute(&mut *tx)
        .await
        .unwrap_err();
        assert_eq!(
            result.as_database_error().unwrap().code().as_deref(),
            Some("23514")
        );
        tx.rollback().await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM app.conversations WHERE wid=$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(count, 0);
    })
    .await;
}

#[tokio::test]
async fn deletion_probes_stop_resume_and_release_only_after_evidence() {
    isolated(|db| async move {
        let (state,ctx,fence,partners)=state(&db).await;
        let store=state.store().unwrap();
        let app=crate::http::router(&[ROUTES], state.clone());
        let tick=||jobs::Run{state:state.clone(),context:ctx.clone(),fence:fence.clone(),
            phase:jobs::Phase::Tick,stop:Default::default()};
        let avatar=upload(&app).await;
        let other=upload(&app).await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.attach_avatar_object(&avatar,"unknown").await.unwrap();
        tx.drop_avatar(&avatar,None).await.unwrap();
        tx.commit().await.unwrap();
        sweep(tick()).await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(tx.attach_avatar_object(&other,"unknown").await.is_err());
        tx.attach_avatar_object(&other,"independent").await.unwrap();
        tx.drop_avatar(&other,None).await.unwrap();
        tx.commit().await.unwrap();
        sweep(tick()).await.unwrap();
        assert_eq!(partners.deletes.load(Ordering::Relaxed),2);
        assert_eq!(partners.probes.load(Ordering::Relaxed),1);
        sweep(tick()).await.unwrap();
        assert_eq!(partners.probes.load(Ordering::Relaxed),1);
        for _ in 1..5 {
            db.seed(store,&ctx,&fence,"UPDATE app.bot_object_cleanup SET check_at=clock_timestamp() WHERE checks<5").await;
            sweep(tick()).await.unwrap();
        }
        sweep(tick()).await.unwrap();
        assert_eq!(partners.probes.load(Ordering::Relaxed),5);
        let status:String=sqlx::query_scalar("SELECT state FROM app.outbox WHERE state='unknown' AND kind='bots.object.delete'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(status,"unknown");
        let path="/api/bots/lifecycle/recheck";
        assert_eq!(post_json(&app,"member",path,json!({})).await.0,403);
        assert_eq!(post_json(&app,"owner",path,json!({})).await.1["scheduled"],1);
        partners.confirmed.store(true,Ordering::Relaxed);
        sweep(tick()).await.unwrap();
        assert_eq!(partners.deletes.load(Ordering::Relaxed),2);
        assert_eq!(partners.probes.load(Ordering::Relaxed),6);
        let decision:(String,i64)=sqlx::query_as("SELECT decision,(SELECT count(*) FROM app.bot_object_reservations) FROM control.effect_decision")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(decision,("sent".into(),0));
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.guard_bot_object_reference("unknown").await.unwrap();
    }).await;
}

#[tokio::test]
async fn unsent_and_definitely_unexecuted_deletes_leave_no_reservation() {
    isolated(|db| async move {
        let (state,ctx,fence,partners)=state(&db).await;
        let store=state.store().unwrap();
        let app=crate::http::router(&[ROUTES],state.clone());
        for key in ["offline","not-executed"] {
            let id=upload(&app).await;
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            tx.attach_avatar_object(&id,key).await.unwrap();
            tx.drop_avatar(&id,None).await.unwrap();
            tx.commit().await.unwrap();
            sweep(jobs::Run{state:state.clone(),context:ctx.clone(),fence:fence.clone(),
                phase:jobs::Phase::Tick,stop:Default::default()}).await.unwrap();
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            tx.guard_bot_object_reference(key).await.unwrap();
        }
        assert_eq!(partners.deletes.load(Ordering::Relaxed),1);
        let rows:Vec<(String,i32)>=sqlx::query_as("SELECT state,attempts FROM app.outbox WHERE kind='bots.object.delete' ORDER BY attempts")
            .fetch_all(&db.admin).await.unwrap();
        assert_eq!(rows,[("ready".into(),0),("ready".into(),1)]);
    }).await;
}

#[tokio::test]
async fn scope_writers_share_the_bot_but_retirement_fences_children() {
    isolated(|db| async move {
        let (state,ctx,fence,partners)=state(&db).await;
        let app=crate::http::router(&[ROUTES],state.clone());
        let bot=create(&app,"concurrent").await;
        let writer=||async {
            let mut tx=db.runtime.begin().await.unwrap();
            sqlx::query("SELECT set_config('app.wid',$1,true),set_config('lock_timeout','3s',true)")
                .bind(db.wid.to_string()).execute(&mut *tx).await.unwrap();
            sqlx::query("SELECT control.bind_writer($1,1,$2,1)")
                .bind(db.cut).bind(fence.owner_boot()).execute(&mut *tx).await.unwrap();
            tx
        };
        let mut chat=writer().await;
        let mut todo=writer().await;
        // Reproduce the D07/D10 lock order: both SHARE locks precede either
        // child write. Upgrading either of them to NO KEY UPDATE deadlocks.
        for tx in [&mut chat,&mut todo] {
            sqlx::query("SELECT id FROM app.bots WHERE wid=$1 AND id=$2 FOR SHARE")
                .bind(db.wid).bind(&bot).fetch_one(&mut **tx).await.unwrap();
        }
        let add_chat=async {
            sqlx::query("INSERT INTO app.conversations(wid,id,workspace_id,owner_user_id,bot_id,title,status,created_at)
              VALUES($1,'c','personal','local-owner',$2,'t','open',1)")
              .bind(db.wid).bind(&bot).execute(&mut *chat).await.unwrap();
            chat.commit().await.unwrap();
        };
        let add_todo=async {
            sqlx::query("INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,bot_id,priority,status,created_at,updated_at)
              VALUES($1,'t','personal','local-owner','t',$2,'普通','todo',1,1)")
              .bind(db.wid).bind(&bot).execute(&mut *todo).await.unwrap();
            todo.commit().await.unwrap();
        };
        tokio::join!(add_chat,add_todo);
        let ticket=preview(&app,&bot,"delete").await;
        let mut retire=state.store().unwrap().write(&ctx,&fence).await.unwrap();
        retire.execute_bot(partners.as_ref(),&state.service::<Bots>().unwrap().protection,"retire",ticket["previewId"].as_str().unwrap(),None).await.unwrap();
        let mut late=writer().await;
        sqlx::query("SET LOCAL lock_timeout='150ms'").execute(&mut *late).await.unwrap();
        // No FK change, so only the scope trigger can enforce this barrier.
        let blocked=sqlx::query("UPDATE app.conversations SET title='late' WHERE wid=$1 AND id='c'")
            .bind(db.wid).execute(&mut *late).await.unwrap_err();
        assert_eq!(blocked.as_database_error().unwrap().code().as_deref(),Some("55P03"));
        late.rollback().await.unwrap();
        retire.commit().await.unwrap();
        let mut late=writer().await;
        let rejected=sqlx::query("INSERT INTO app.conversations(wid,id,workspace_id,owner_user_id,bot_id,status)
            VALUES($1,'late','personal','local-owner',$2,'open')")
            .bind(db.wid).bind(&bot).execute(&mut *late).await.unwrap_err();
        assert_eq!(rejected.as_database_error().unwrap().code().as_deref(),Some("23514"));
        late.rollback().await.unwrap();
    }).await;
}

#[tokio::test]
async fn confirmed_non_execution_backs_off_after_five_and_keeps_the_same_effect() {
    use core_store::{domains::bots::ObjectClaim, events::EffectKey, postgres::Attempt};
    isolated(|db|async move{
        let (state,ctx,fence,_)=state(&db).await;
        let store=state.store().unwrap();
        for (n,status) in [(5,"sending"),(6,"unknown"),(40,"sending")] {
            let token=format!("retry-{n}");
            let a=Attempt {key:EffectKey::new("bots.object.delete",&token,"objects",0).unwrap(),
                attempt_id:Uuid::new_v4(),kind:"bots.object.delete".into(),payload_ref:token.clone()};
            let key=a.key.as_str();
            let id=a.attempt_id;
            db.seed(store,&ctx,&fence,&format!("
                INSERT INTO app.bot_object_cleanup(wid,token,object_key,effect_key) VALUES(app.current_wid(),'{token}','{token}','{key}');
                INSERT INTO app.bot_object_reservations(wid,object_key,token) VALUES(app.current_wid(),'{token}','{token}');
                INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at,attempt_id,claim_epoch,claim_until,attempts)
                VALUES(app.current_wid(),'{key}','bots.object.delete','{token}','{status}',now(),'{id}',1,
                    CASE WHEN '{status}'='sending' THEN now()+interval '45 seconds' END,{n})")).await;
            let claim=ObjectClaim{key:token,attempt:a};
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            tx.finish_bot_object(&claim,Deleted::NotExecuted).await.unwrap();
            tx.guard_bot_object_reference(&claim.key).await.unwrap();
            tx.commit().await.unwrap();
            let retry:bool=sqlx::query_scalar("SELECT state='ready' AND attempt_id IS NULL AND check_at>clock_timestamp() AND check_at<=clock_timestamp()+interval '1 hour'
                FROM app.outbox JOIN app.bot_object_cleanup USING(wid,effect_key) WHERE effect_key=$1")
                .bind(claim.attempt.key.as_str()).fetch_one(&db.admin).await.unwrap();
            assert!(retry);
        }
    }).await;
}

#[tokio::test]
async fn duplicate_objects_share_one_effect_and_bad_objects_do_not_block_the_same_batch() {
    isolated(|db|async move{
        let (state,ctx,fence,partners)=state(&db).await;
        let store=state.store().unwrap();
        let bot=create(&crate::http::router(&[ROUTES],state.clone()),"prior").await;
        db.seed(store,&ctx,&fence,&format!("
          INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at)
            SELECT app.current_wid(),n::text,n::text,'{bot}',n FROM generate_series(1,3) n;
          INSERT INTO app.bot_lifecycle_objects(wid,operation_id,object_key)
            VALUES(app.current_wid(),'1','offline'),(app.current_wid(),'2','shared'),(app.current_wid(),'3','shared');")).await;
        partners.deletes.store(1,Ordering::Relaxed);
        sweep(jobs::Run{state:state.clone(),context:ctx.clone(),fence,phase:jobs::Phase::Tick,stop:Default::default()}).await.unwrap();
        assert_eq!(partners.deletes.load(Ordering::Relaxed),2);
        let effects:i64=sqlx::query_scalar("SELECT count(*) FROM app.outbox WHERE kind='bots.object.delete'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(effects,2);
        let mut read=store.read(&ctx).await.unwrap();
        for id in ["2","3"] {assert_eq!(read.bot_operation(id,partners.as_ref()).await.unwrap().status,"completed");}
        assert_eq!(read.bot_operation("1",partners.as_ref()).await.unwrap().status,"needs_retry");
    }).await;
}

#[tokio::test]
async fn every_bot_route_rechecks_members_and_the_finance_allowlist() {
    isolated(|db| async move {
        let (state, ctx, fence, _) = state(&db).await;
        let app = crate::http::router(&[ROUTES], state.clone());
        let avatar = upload(&app).await;
        db.seed(
            state.store().unwrap(),
            &ctx,
            &fence,
            "INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status)
            VALUES(app.current_wid(),'finance-bot','personal','local-owner','active')",
        )
        .await;
        for route in [
            "/api/bots",
            "/api/bots/update",
            "/api/bots/approval-mode",
            "/api/bots/appearance",
            "/api/bots/policy",
            "/api/bots/model",
            "/api/bots/archive",
            "/api/bots/avatars",
            "/api/bots/lifecycle/preview",
            "/api/bots/lifecycle/execute",
            "/api/bots/lifecycle/recheck",
        ] {
            for who in ["member", "unbound", "finance"] {
                let response =
                    post_json(&app, who, route, json!({"id":"other","name":"bad"})).await;
                assert_eq!(response.0, 403, "{who} {route}");
            }
        }
        for route in [
            "/api/agents/skills",
            "/api/bots/lifecycle/operations/any",
            &format!("/api/bots/avatars/{avatar}"),
        ] {
            for who in ["member", "finance", "unbound"] {
                for verb in ["GET", "HEAD"] {
                    let res = app
                        .clone()
                        .oneshot(
                            Http::builder()
                                .method(verb)
                                .uri(route)
                                .header("authorization", who)
                                .body(Body::empty())
                                .unwrap(),
                        )
                        .await
                        .unwrap();
                    let allowed =
                        verb == "GET" && route == "/api/agents/skills" && who == "finance";
                    assert_eq!(
                        res.status(),
                        if allowed { 200 } else { 403 },
                        "{verb} {route} {who}"
                    );
                }
            }
        }
        let model = json!({"id":"finance-bot","model":"m","version":0});
        let reply = post_json(&app, "finance", "/api/bots/model", model.clone()).await;
        assert_eq!(reply, (400, json!({"error":"请先配置模型连接"})));
        let put = app
            .clone()
            .oneshot(
                Http::put("/api/bots/model")
                    .header("authorization", "finance")
                    .body(Body::from(model.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(put.status(), 403);
    })
    .await;
}

#[test]
fn startup_requires_every_cleanup_domain_exactly_once() {
    let partner = Arc::new(Partners::default()) as Arc<dyn Cleaner<PgWrite>>;
    assert!(matches!(Cleaners::new([]), Err(CoreError::MissingService)));
    assert!(matches!(
        Cleaners::new([
            (CleanupOwner::D14, partner.clone()),
            (CleanupOwner::D14, partner)
        ]),
        Err(CoreError::Conflict)
    ));
}

#[tokio::test]
async fn late_domain_writes_keep_tickets_and_only_d14_deletes_attachment_objects() {
    isolated(|db|async move{
        let (state,ctx,fence,partners)=state(&db).await;
        let app=crate::http::router(&[ROUTES],state.clone());
        let store=state.store().unwrap();
        let bot=create(&app,"scope").await;
        let ticket=preview(&app,&bot,"delete").await;
        db.seed(store,&ctx,&fence,&format!("INSERT INTO app.chat_attachments(wid,id,name,mime,size,bot_id,session_id,created_at)
            VALUES(app.current_wid(),'a','a.txt','text/plain',1,'{bot}','s',1);
            INSERT INTO app.attachment_objects(wid,attachment_id,object_key,ciphertext_hash)
            VALUES(app.current_wid(),'a','oss/a','test')")).await;
        db.seed(store,&ctx,&fence,&format!("INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
            VALUES(app.current_wid(),'r','{bot}','daily','prompt','interval',60000,'UTC',1,100,1,1,'reminder')")).await;
        db.seed(store,&ctx,&fence,&format!("INSERT INTO app.agent_approval_rules(wid,id,bot_id,action,target_id,operation,policy_version,resource_version,created_at)
            VALUES(app.current_wid(),'ar','{bot}','device.exec','d','run',1,1,1);
            INSERT INTO app.vault_wakeups(wid,request_id,target_kind,target_id,content,session_id,source_key,next_at,created_at)
            VALUES(app.current_wid(),'w','bot','{bot}','hi','s','sk',1,1)")).await;
        assert_eq!(preview(&app,&bot,"delete").await["counts"]["routines"],1);
        assert_eq!(execute(&app,&ticket,"retire").await.0,202);
        db.seed(store,&ctx,&fence,&format!("UPDATE app.bot_lifecycle_operations SET phase='finish',cleanup_step={} WHERE id='retire'",Phase::Finish.owners().len()-1)).await;
        for cleanup in ["DELETE FROM app.chat_attachments","DELETE FROM app.agent_routines","DELETE FROM app.agent_approval_rules","DELETE FROM app.vault_wakeups"] {
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            let page=tx.next_cleanup().await.unwrap().unwrap();
            assert_eq!(tx.clean_bot(&cleaners(&partners),&page).await,Err(CoreError::Conflict));
            drop(tx);
            db.seed(store,&ctx,&fence,cleanup).await;
        }
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let page=tx.next_cleanup().await.unwrap().unwrap();
        tx.clean_bot(&cleaners(&partners),&page).await.unwrap();
        tx.commit().await.unwrap();
        let queues:(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.pending_attachment_deletions WHERE object_key='oss/a'),
            (SELECT count(*) FROM app.bot_object_cleanup)").fetch_one(&db.admin).await.unwrap();
        assert_eq!(queues,(1,0));
        for (n,expected) in [(1,"cleaning"),(2,"needs_retry"),(0,"completed")] {
            partners.attachments.store(n,Ordering::Relaxed);
            let response=get_url(&app,"/api/bots/lifecycle/operations/retire").await;
            let data:Value=serde_json::from_slice(&to_bytes(response.into_body(),4096).await.unwrap()).unwrap();
            assert_eq!(data["status"],expected);
        }
    }).await;
}

#[tokio::test]
async fn legacy_archive_ignores_queued_topics_but_never_open_tasks_and_leaves_no_ticket() {
    isolated(|db| async move{
        let (state,ctx,fence,partners)=state(&db).await;
        let app=crate::http::router(&[ROUTES],state.clone());
        let bot=create(&app,"legacy").await;
        partners.pending.store(1,Ordering::Relaxed);
        let archive=|id:String|post_json(&app,"owner","/api/bots/archive",json!({"id":id,"version":1}));
        assert_eq!(archive(bot.clone()).await,(200,json!({"ok":true})));
        assert_eq!(archive(bot).await,(400,json!({"error":"助手已变化，请刷新"})));
        let blocked=create(&app,"busy").await;
        db.seed(state.store().unwrap(),&ctx,&fence,&format!("
            INSERT INTO app.conversations(wid,id,workspace_id,owner_user_id,bot_id,status)
             VALUES(app.current_wid(),'c','personal','local-owner','{blocked}','open');
            INSERT INTO app.tasks(wid,id,workspace_id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
             VALUES(app.current_wid(),'t','personal','{blocked}','local-owner','c','running',1,100)")).await;
        assert_eq!(archive(blocked).await,(400,json!({"error":"请先停止并核对该助手的未结束工作"})));
        let counts:(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.bot_previews),(SELECT count(*) FROM app.bot_lifecycle_operations)").fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts,(0,1));
    }).await;
}

#[tokio::test]
async fn all_bot_relations_have_a_declared_cleanup_policy() {
    isolated(|db|async move{
        use core_store::postgres::{Migration,migrate};
        let dir=std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
        let missing:Vec<String>=sqlx::query_scalar("SELECT c.oid::regclass::text FROM pg_class c
          JOIN pg_attribute a ON a.attrelid=c.oid AND a.attname='bot_id' AND NOT a.attisdropped
          LEFT JOIN control.bot_table_policy p ON p.relation_name=c.oid::regclass::text
          WHERE c.relnamespace IN ('app'::regnamespace,'control'::regnamespace) AND c.relkind IN ('r','p')
            AND (p.category IS NULL OR btrim(p.reason)='' OR (p.category='清理' AND
                (SELECT count(*) FROM pg_trigger t WHERE t.tgrelid=c.oid AND t.tgfoid='app.bump_bot_scope()'::regprocedure)<>2))")
          .fetch_all(&db.admin).await.unwrap();
        assert!(missing.is_empty(),"{missing:?}");
        sqlx::raw_sql("CREATE TABLE app.late_domain(wid uuid,bot_id text);
            CREATE TABLE control.late_control(wid uuid,bot_id text);").execute(&db.admin).await.unwrap();
        let err=migrate(&db.admin,Migration::Apply(&dir)).await.unwrap_err().to_string();
        assert!(err.contains("app.late_domain") && err.contains("control.late_control"),"{err}");
        sqlx::raw_sql("SELECT control.register_bot_table('app.late_domain','清理','test');
          SELECT control.register_bot_table('control.late_control','不适用','test');
          DROP TRIGGER bot_scope_insert ON app.file_annotations;").execute(&db.admin).await.unwrap();
        assert!(migrate(&db.import,Migration::VerifyImport).await.is_err());
        for _ in 0..2 {migrate(&db.admin,Migration::Apply(&dir)).await.unwrap();}
        migrate(&db.import,Migration::VerifyImport).await.unwrap();
        let n:i64=sqlx::query_scalar("SELECT count(*) FROM pg_trigger WHERE tgfoid='app.bump_bot_scope()'::regprocedure
            AND tgrelid IN ('app.file_annotations'::regclass,'app.late_domain'::regclass)").fetch_one(&db.admin).await.unwrap();
        assert_eq!(n,4);
    }).await;
}

#[tokio::test]
async fn bot_workspace_defaults_to_personal_only_when_omitted() {
    isolated(|db| async move {
        let (state, ctx, fence, _) = state(&db).await;
        db.seed(
            state.store().unwrap(), &ctx, &fence,
            "INSERT INTO app.bots(wid,id,owner_user_id,status)
             VALUES(app.current_wid(),'omitted','local-owner','active')",
        ).await;
        let workspace: String = sqlx::query_scalar(
            "SELECT workspace_id FROM app.bots WHERE wid=$1 AND id='omitted'"
        ).bind(db.wid).fetch_one(&db.admin).await.unwrap();
        assert_eq!(workspace, "personal");
        for (scope, code) in [(None, "23502"), (Some(""), "23514"), (Some("foreign"), "23514")] {
            let mut tx=db.runtime.begin().await.unwrap();
            sqlx::query("SELECT set_config('app.wid',$1,true)").bind(db.wid.to_string()).execute(&mut *tx).await.unwrap();
            sqlx::query("SELECT control.bind_writer($1,1,$2,1)").bind(db.cut).bind(fence.owner_boot()).execute(&mut *tx).await.unwrap();
            let err=sqlx::query("INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES($1,'bad',$2,'local-owner','active')")
                .bind(db.wid).bind(scope).execute(&mut *tx).await.unwrap_err();
            assert_eq!(err.as_database_error().unwrap().code().as_deref(), Some(code));
            tx.rollback().await.unwrap();
        }
    }).await;
}

#[tokio::test]
async fn disk_failure_aborts_retirement_and_only_sealed_events_are_committed() {
    isolated(|db| async move {
        let (state, ctx, fence, partners) = state(&db).await;
        let app = crate::http::router(&[ROUTES], state.clone());
        let store = state.store().unwrap();
        let id = create(&app, "one").await;
        let ticket = preview(&app, &id, "delete").await;
        let service = state.service::<Bots>().unwrap();
        service.protection.fail_once();
        assert_eq!(execute(&app, &ticket, "op-delete").await.0, 503);
        // Even a caller that ignores the failed sync cannot commit the archive.
        let mut ignored = store.write(&ctx, &fence).await.unwrap();
        service.protection.fail_once();
        assert_eq!(
            ignored
                .archive_bot(
                    partners.as_ref(),
                    &service.protection,
                    &id,
                    &json!({"version":1}),
                    "no-sync"
                )
                .await,
            Err(CoreError::Busy)
        );
        assert!(ignored.commit().await.is_err());
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.archive_bot(
            partners.as_ref(),
            &service.protection,
            &id,
            &json!({"version":1}),
            "disk-only",
        )
        .await
        .unwrap();
        drop(tx); // Disk succeeded, transaction did not.
        for _ in 0..2 {
            assert_eq!(execute(&app, &ticket, "op-delete").await.0, 202);
        }
        let reset = create(&app, "two").await;
        let ticket = preview(&app, &reset, "reset_memory").await;
        assert_eq!(execute(&app, &ticket, "op-reset").await.0, 202);
        let archived = create(&app, "three").await;
        assert_eq!(
            post_json(
                &app,
                "owner",
                "/api/bots/archive",
                json!({"id":archived,"version":1})
            )
            .await
            .0,
            200
        );
        // The Windows journal lock must be released before a read-only scan.
        drop(service);
        drop(app);
        drop(state);
        use core_store::domains::identity::protection::{
            Action as Protected, CommitStatus, Tail, scan,
        };
        let path = &partners.journal.as_ref().unwrap().0;
        let log =
            ProtectionLog::open_existing(path.parent().unwrap(), db.cut, Some(db.wid)).unwrap();
        assert_eq!(log.tail(), Tail::Complete);
        let mut file = std::fs::File::open(path).unwrap();
        let mut records = Vec::new();
        assert_eq!(
            scan(&mut file, db.cut, |event| {
                records.push(event);
                Ok(())
            })
            .unwrap(),
            Tail::Complete
        );
        assert_eq!(records.len(), 4);
        let aborted = records
            .iter()
            .find(|e| e.operation_id.as_deref() == Some("disk-only"))
            .unwrap();
        assert_eq!(
            log.reconcile(&db.runtime, aborted).await,
            CommitStatus::Unverifiable
        );
        sqlx::query("SELECT control.freeze($1,$2,1)")
            .bind(db.wid)
            .bind(db.cut)
            .execute(&db.admin)
            .await
            .unwrap();
        assert_eq!(
            log.reconcile(&db.runtime, aborted).await,
            CommitStatus::NotCommitted
        );
        for (id, action) in [
            (id, Protected::BotDelete),
            (reset, Protected::BotMemoryReset),
            (archived, Protected::BotArchive),
        ] {
            let entry = records
                .iter()
                .find(|v| v.object == id && v.action == action)
                .unwrap();
            assert_eq!(entry.wid, Some(db.wid));
            assert_eq!(entry.version, 2);
            assert_eq!(
                log.reconcile(&db.runtime, entry).await,
                CommitStatus::Committed
            );
            assert!(entry.operation_id.is_some());
        }
    })
    .await;
}

#[tokio::test]
async fn invalid_fields_win_over_missing_bot_and_avatars_swap_without_deadlock() {
    isolated(|db| async move {
        let (state, ctx, fence, _) = state(&db).await;
        let app = crate::http::router(&[ROUTES], state.clone());
        let bad = post_json(
            &app,
            "owner",
            "/api/bots/update",
            json!({"id":"missing","name":"","version":1}),
        )
        .await;
        assert_eq!(
            bad,
            (400, json!({"error":"请输入有效内容（长度超出限制或为空）"}))
        );
        for (route, msg) in [
            ("approval-mode", "权限模式无效"),
            ("policy", "工具清单无效"),
            ("appearance", "头像配置无效"),
        ] {
            let v = post_json(
                &app,
                "owner",
                &format!("/api/bots/{route}"),
                json!({"id":"missing","version":1}),
            )
            .await;
            assert_eq!(v, (400, json!({"error":msg})));
        }
        let a = upload(&app).await;
        let b = upload(&app).await;
        let l = create(&app, "left").await;
        let r = create(&app, "right").await;
        let put = |id: &str, pic: &str, v: i64| {
            post_json(
                &app,
                "owner",
                "/api/bots/appearance",
                json!({"id":id,"appearance":{"kind":"custom","id":pic},"version":v}),
            )
        };
        for (id, pic) in [
            (&l, &a),
            (&r, &b),
            (&create(&app, "third").await, &a),
            (&create(&app, "fourth").await, &b),
        ] {
            assert_eq!(put(id, pic, 0).await.0, 200);
        }
        let (left, right) = tokio::join!(put(&l, &b, 1), put(&r, &a, 1));
        assert_eq!((left.0, right.0), (200, 200));
        let mut tx = state.store().unwrap().write(&ctx, &fence).await.unwrap();
        let key = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
        assert_eq!(
            tx.locked_avatar_bytes(&key, &a).await.unwrap().0,
            "image/png"
        );
        let locked = sqlx::query(
            "SELECT id FROM app.bot_custom_avatars WHERE wid=$1 AND id=$2 FOR UPDATE NOWAIT",
        )
        .bind(db.wid)
        .bind(a)
        .execute(&db.admin)
        .await
        .unwrap_err();
        assert_eq!(
            locked.as_database_error().unwrap().code().as_deref(),
            Some("55P03")
        );
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn avatar_pruning_skips_bound_portraits_limits_work_and_tolerates_invalid_preferences() {
    isolated(|db|async move{
        let (state,ctx,fence,_)=state(&db).await;
        let app=crate::http::router(&[ROUTES],state.clone());
        let store=state.store().unwrap();
        let bot=create(&app,"portrait").await;
        let id=upload(&app).await;
        assert_eq!(post_json(&app,"owner","/api/bots/appearance",json!({"id":bot,"appearance":{"kind":"custom","id":id},"version":0})).await.0,200);
        db.seed(store,&ctx,&fence,"INSERT INTO app.user_preferences(wid,key,value_json,updated_at)
            VALUES(app.current_wid(),'user.avatar','{bad',1);
            UPDATE app.bot_custom_avatars SET created_at=1;
            INSERT INTO app.bot_custom_avatars(wid,id,workspace_id,owner_user_id,mime,size,ciphertext,created_at)
            SELECT app.current_wid(),n::text,'personal','local-owner','image/png',1,'old',2 FROM generate_series(1,100) n;").await;
        upload(&app).await;
        let n:i64=sqlx::query_scalar("SELECT count(*) FROM app.bot_custom_avatars").fetch_one(&db.admin).await.unwrap();
        assert_eq!(n,70);
        assert_eq!(get_url(&app,&format!("/api/bots/avatars/{id}")).await.status(),200);
    }).await;
}

#[tokio::test]
async fn daily_ticks_only_remove_expired_previews_and_boot_recovery_clears_old_pages() {
    isolated(|db|async move{
        let (state,ctx,fence,_)=state(&db).await;
        let app=crate::http::router(&[ROUTES],state.clone());
        let bot=create(&app,"ticket").await;
        preview(&app,&bot,"delete").await;
        db.seed(state.store().unwrap(),&ctx,&fence,&format!("INSERT INTO app.bot_previews(wid,id,bot_id,action,revision,owner_boot,expires_at)
            SELECT app.current_wid(),n::text,'{bot}','delete','test',gen_random_uuid(),CASE WHEN n=0 THEN 0 ELSE 9007199254740991 END FROM generate_series(0,130) n")).await;
        for (phase,expected) in [(jobs::Phase::Tick,131),(jobs::Phase::Recover,1)]{
            sweep(jobs::Run{state:state.clone(),context:ctx.clone(),fence:fence.clone(),phase,stop:Default::default()}).await.unwrap();
            let n:i64=sqlx::query_scalar("SELECT count(*) FROM app.bot_previews").fetch_one(&db.admin).await.unwrap();
            assert_eq!(n,expected);
        }
    }).await;
}

#[tokio::test]
async fn claim_skips_locked_sends_before_falling_back_to_manual_wakes() {
    use core_store::events::EffectKey;
    isolated(|db| async move {
        let (state, ctx, fence, _) = state(&db).await;
        let store = state.store().unwrap();
        for (token, delay) in [("first", -2), ("second", -1), ("woken", 1)] {
            let key = EffectKey::new("bots.object.delete", token, "objects", 0).unwrap();
            db.seed(
                store,
                &ctx,
                &fence,
                &format!(
                    "
                INSERT INTO app.bot_object_cleanup(wid,token,object_key,effect_key)
                VALUES(app.current_wid(),'{token}','{token}','{key}');
                INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at)
                VALUES(app.current_wid(),'{key}','bots.object.delete','{token}','ready',
                    now()+interval '1 hour'*({delay}))",
                    key = key.as_str()
                ),
            )
            .await;
        }
        let mut locked = db.admin.begin().await.unwrap();
        sqlx::query("SELECT effect_key FROM app.outbox WHERE payload_ref='first' FOR UPDATE")
            .fetch_one(&mut *locked)
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        for expected in ["second", "woken"] {
            let attempt = tx.claim_bot_object().await.unwrap().unwrap();
            assert_eq!(attempt.payload_ref, expected);
        }
        assert!(tx.claim_bot_object().await.unwrap().is_none());
        locked.rollback().await.unwrap();
        assert_eq!(
            tx.claim_bot_object().await.unwrap().unwrap().payload_ref,
            "first"
        );
    })
    .await;
}

#[tokio::test]
async fn owner_wakes_failed_and_backed_off_deletes_even_after_many_reference_failures() {
    isolated(|db|async move{
        let (state,ctx,fence,partners)=state(&db).await;
        let store=state.store().unwrap();
        let app=crate::http::router(&[ROUTES],state.clone());
        for status in ["failed","ready"] {
            let key=core_store::events::EffectKey::new("bots.object.delete",status,"objects",0).unwrap();
            db.seed(store,&ctx,&fence,&format!("
                INSERT INTO app.bot_object_cleanup(wid,token,object_key,effect_key,check_at)
                VALUES(app.current_wid(),'{status}','{status}','{key}',NULL);
                INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at,attempts)
                VALUES(app.current_wid(),'{key}','bots.object.delete','{status}','{status}',now()+interval '1 hour',5)",key=key.as_str())).await;
        }
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.recover_bot_objects().await.unwrap();
        for _ in 0..20 { tx.defer_bot_check("ready").await.unwrap(); }
        tx.commit().await.unwrap();
        let wait:bool=sqlx::query_scalar("SELECT check_at BETWEEN now()+interval '59 minutes' AND now()+interval '1 hour'
            FROM app.bot_object_cleanup WHERE token='ready'").fetch_one(&db.admin).await.unwrap();
        assert!(wait);
        let path="/api/bots/lifecycle/recheck";
        assert_eq!(post_json(&app,"member",path,json!({})).await.0,403);
        assert_eq!(post_json(&app,"owner",path,json!({})).await.1["scheduled"],2);
        partners.deletes.store(1,Ordering::Relaxed);
        sweep(jobs::Run{state:state.clone(),context:ctx.clone(),fence,phase:jobs::Phase::Tick,stop:Default::default()}).await.unwrap();
        assert_eq!(partners.deletes.load(Ordering::Relaxed),3);
        let counts:(i64,i64)=sqlx::query_as("SELECT count(*) FILTER(WHERE state='sent'),count(*) FILTER(WHERE state='failed') FROM app.outbox WHERE kind='bots.object.delete'")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts,(2,1));
    }).await;
}

#[tokio::test]
async fn present_requires_a_fresh_probe_grace_period_and_continuous_reservation() {
    isolated(|db|async move{
        let (state,ctx,fence,partners)=state(&db).await;
        let store=state.store().unwrap();
        let app=crate::http::router(&[ROUTES],state.clone());
        let avatar=upload(&app).await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.attach_avatar_object(&avatar,"unknown").await.unwrap();
        tx.drop_avatar(&avatar,None).await.unwrap();
        tx.commit().await.unwrap();
        let tick=||jobs::Run{state:state.clone(),context:ctx.clone(),fence:fence.clone(),phase:jobs::Phase::Tick,stop:Default::default()};
        sweep(tick()).await.unwrap();
        partners.present.store(true,Ordering::Relaxed);
        sweep(tick()).await.unwrap();
        assert_eq!(partners.deletes.load(Ordering::Relaxed),1);
        let held:bool=sqlx::query_scalar("SELECT check_at=retry_after AND retry_after>clock_timestamp()+interval '90 seconds' FROM app.bot_object_cleanup")
            .fetch_one(&db.admin).await.unwrap();
        assert!(held);
        db.seed(store,&ctx,&fence,"UPDATE app.bot_object_cleanup SET retry_after=now(),check_at=now()").await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let (probe,elapsed)=tx.claim_bot_probe().await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.present_bot_object(partners.as_ref(),&probe,elapsed).await.unwrap();
        tx.commit().await.unwrap();
        let mut recovery=store.write(&ctx,&fence).await.unwrap();
        recovery.recover_bot_objects().await.unwrap();
        recovery.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert_eq!(tx.guard_bot_object_reference("unknown").await,Err(CoreError::Conflict));
        tx.finish_bot_object(&probe,Deleted::Confirmed).await.unwrap();
        tx.commit().await.unwrap();
        sweep(tick()).await.unwrap();
        assert_eq!(partners.deletes.load(Ordering::Relaxed),2);
        let path="/api/bots/lifecycle/recheck";
        let response=get_url(&app,path).await;
        let bytes=axum::body::to_bytes(response.into_body(),4096).await.unwrap();
        let list:Value=serde_json::from_slice(&bytes).unwrap();
        let close=json!({"action":"close_unknown","attemptId":list["unknown"][0]["attemptId"]});
        assert_eq!(post_json(&app,"member",path,close.clone()).await.0,403);
        for _ in 0..2 {assert_eq!(post_json(&app,"owner",path,close.clone()).await.0,200);}
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert_eq!(tx.guard_bot_object_reference("unknown").await,Err(CoreError::Conflict));
        tx.guard_bot_object_reference("other").await.unwrap();
        let audit:(i64,i64,i64)=sqlx::query_as("SELECT count(*),(SELECT count(*) FROM app.bot_object_cleanup),(SELECT count(*) FROM app.bot_object_reservations) FROM app.bot_object_closures")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(audit,(2,0,0));
    }).await;
}

#[tokio::test]
async fn replacement_reservations_survive_a_full_tick_backoff_and_restart() {
    isolated(|db| async move {
        let (state, ctx, fence, partners) = state(&db).await;
        let store = state.store().unwrap();
        let bot = create(&crate::http::router(&[ROUTES], state.clone()), "batch").await;
        db.seed(store, &ctx, &fence, &format!("
            INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at)
              VALUES(app.current_wid(),'batch','preview','{bot}',1);
            INSERT INTO app.bot_lifecycle_objects(wid,operation_id,object_key)
              SELECT app.current_wid(),'batch','obj-'||n FROM generate_series(1,18) n")).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.recover_bot_objects().await.unwrap();
        tx.commit().await.unwrap();
        for _ in 0..18 {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let attempt = tx.claim_bot_object().await.unwrap().unwrap();
            let claim = tx.start_bot_object(partners.as_ref(), attempt, &Default::default()).await.unwrap().unwrap();
            tx.commit().await.unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.finish_bot_object(&claim, Deleted::Unknown).await.unwrap();
            tx.commit().await.unwrap();
        }
        db.seed(store, &ctx, &fence, "UPDATE app.bot_object_cleanup SET retry_after=now()").await;
        for _ in 0..18 {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let (probe, elapsed) = tx.claim_bot_probe().await.unwrap().unwrap();
            tx.commit().await.unwrap();
            assert!(elapsed);
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.present_bot_object(partners.as_ref(), &probe, elapsed).await.unwrap();
            tx.commit().await.unwrap();
        }
        // One reference check backs off and one more key exceeds the 16-send page.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let attempt = tx.claim_bot_object().await.unwrap().unwrap();
        drop(tx);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.defer_bot_check(&attempt.payload_ref).await.unwrap();
        tx.commit().await.unwrap();
        partners.deletes.store(1, Ordering::Relaxed);
        sweep(jobs::Run {
            state: state.clone(), context: ctx.clone(), fence, phase: jobs::Phase::Tick,
            stop: Default::default(),
        }).await.unwrap();
        assert_eq!(partners.deletes.load(Ordering::Relaxed), 17);
        db.phase("RUST_ACTIVE").await;
        let next = db.fresh_store().await;
        let fence = ctx.claim(&next, &call()).await.unwrap();
        let mut tx = next.write(&ctx, &fence).await.unwrap();
        tx.recover_bot_objects().await.unwrap();
        tx.commit().await.unwrap();
        let pending: Vec<(String, i32)> = sqlx::query_as(
            "SELECT c.object_key,c.checks FROM app.bot_object_cleanup c JOIN app.outbox x USING(wid,effect_key)
             WHERE x.state='ready' AND x.attempts=0 ORDER BY c.checks"
        ).fetch_all(&db.admin).await.unwrap();
        assert_eq!(pending.len(), 2);
        assert_eq!((pending[0].1, pending[1].1), (0, 1));
        let mut tx = next.write(&ctx, &fence).await.unwrap();
        for (key, _) in pending {
            assert_eq!(tx.guard_bot_object_reference(&key).await, Err(CoreError::Conflict));
        }
    }).await;
}

#[tokio::test]
async fn shared_non_execution_decision_releases_a_previously_sent_reservation() {
    use core_store::postgres::Decision;
    isolated(|db| async move {
        let (state, ctx, fence, partners) = state(&db).await;
        let store = state.store().unwrap();
        let avatar = upload(&crate::http::router(&[ROUTES], state.clone())).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.attach_avatar_object(&avatar, "unknown").await.unwrap();
        tx.drop_avatar(&avatar, None).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let attempt = tx.claim_bot_object().await.unwrap().unwrap();
        let claim = tx
            .start_bot_object(partners.as_ref(), attempt, &Default::default())
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.finish_bot_object(&claim, Deleted::Unknown)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.reconcile(
            &claim.attempt.key,
            claim.attempt.attempt_id,
            "operator",
            "receipt",
            Decision::ConfirmedNotExecuted { retry: true },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let attempts: i32 = sqlx::query_scalar(
            "SELECT attempts FROM app.outbox WHERE effect_key=$1 AND state='ready'",
        )
        .bind(claim.attempt.key.as_str())
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(attempts, 1);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            tx.guard_bot_object_reference("unknown").await,
            Err(CoreError::Conflict)
        );
        tx.recover_bot_objects().await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.guard_bot_object_reference("unknown").await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn reproduce_unsorted_avatar_deadlock_then_swap_bot_and_account_safely() {
    use crate::domains::identity::{self, Avatars, CustomAvatars};
    struct Picture;
    impl CustomAvatars for Picture {
        fn dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)> {
            assert!(bytes.starts_with(b"\x89PNG"));
            Some((32, 32))
        }
    }
    isolated(|db| async move {
        let (state, ctx, fence, _) = state(&db).await;
        let state = state.with_service(Avatars(Arc::new(Picture)));
        let app = crate::http::router(&[ROUTES, identity::ROUTES], state.clone());
        let a = upload(&app).await;
        let b = upload(&app).await;
        let bot = create(&app, "swapping").await;
        // Old path locked new before old. Both first locks must have
        // succeeded before either second lock is attempted.
        let lock = "SELECT id FROM app.bot_custom_avatars WHERE wid=$1 AND id=$2 FOR UPDATE";
        let mut first = db.admin.begin().await.unwrap();
        let mut second = db.admin.begin().await.unwrap();
        for (tx, picture) in [(&mut first, &a), (&mut second, &b)] {
            sqlx::query("SET LOCAL lock_timeout='4s'")
                .execute(&mut **tx)
                .await
                .unwrap();
            sqlx::query(lock)
                .bind(db.wid)
                .bind(picture)
                .fetch_one(&mut **tx)
                .await
                .unwrap();
        }
        let (l, r) = tokio::join!(
            sqlx::query(lock)
                .bind(db.wid)
                .bind(&b)
                .fetch_one(&mut *first),
            sqlx::query(lock)
                .bind(db.wid)
                .bind(&a)
                .fetch_one(&mut *second)
        );
        let failures: Vec<_> = [l, r].into_iter().filter_map(|r| r.err()).collect();
        assert_eq!(failures.len(), 1);
        assert_eq!(
            failures[0].as_database_error().unwrap().code().as_deref(),
            Some("40P01")
        );
        first.rollback().await.unwrap();
        second.rollback().await.unwrap();
        let change = |id: &str, pic: &str, version: i64| {
            post_json(
                &app,
                "owner",
                "/api/bots/appearance",
                json!({"id":id,"appearance":{"kind":"custom","id":pic},"version":version}),
            )
        };
        let account = |pic: &str, version: i64| {
            post_json(
                &app,
                "owner",
                "/api/user/avatar",
                json!({"appearance":{"kind":"custom","id":pic},"version":version}),
            )
        };
        // Both images remain valid even when the two replacements serialize.
        for (id, pic) in [
            (create(&app, "retain-a").await, &a),
            (create(&app, "retain-b").await, &b),
        ] {
            assert_eq!(change(&id, pic, 0).await.0, 200);
        }
        assert_eq!(change(&bot, &a, 0).await.0, 200);
        assert_eq!(account(&b, 0).await.0, 200);
        let (bot_result, user_result) = tokio::join!(change(&bot, &b, 1), account(&a, 1));
        assert_eq!((bot_result.0, user_result.0), (200, 200));
        let store = state.store().unwrap();
        let (_, version) = store
            .read(&ctx)
            .await
            .unwrap()
            .avatar_snapshot(&a)
            .await
            .unwrap()
            .unwrap();
        db.seed(
            store,
            &ctx,
            &fence,
            "UPDATE app.bot_custom_avatars SET created_at=created_at+1",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_avatar_change(Some(&b), Some(&a)).await.unwrap();
        assert!(tx.verify_avatar_version(&a, &version).await.is_err());
    })
    .await;
}

#[tokio::test]
async fn legacy_counts_are_a_snapshot_even_if_history_changes_before_ticket() {
    isolated(|db| async move {
        let (state, ctx, fence, partners) = state(&db).await;
        let app = crate::http::router(&[ROUTES], state.clone());
        let bot = create(&app, "preview").await;
        let store = state.store().unwrap();
        let counts = store
            .read(&ctx)
            .await
            .unwrap()
            .bot_preview_history(&bot)
            .await
            .unwrap();
        db.seed(
            store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.conversations(wid,id,bot_id,workspace_id,owner_user_id,status)
            VALUES(app.current_wid(),'later','{bot}','personal','local-owner','open')"
            ),
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let result = tx
            .preview_bot(
                partners.as_ref(),
                &partners.access(&ctx),
                "delete",
                &bot,
                Some(counts),
                "zh",
            )
            .await
            .unwrap();
        assert_eq!(result.counts.unwrap().conversations, 0);
        drop(tx);
        assert_eq!(
            preview(&app, &bot, "delete").await["counts"]["conversations"],
            1
        );
    })
    .await;
}

#[tokio::test]
async fn preview_maps_concurrent_retirement_and_deletion_without_masking_other_constraints() {
    #[derive(Clone)]
    enum PreviewRace {
        Retire { ticket: Value },
        Archive,
        HardDelete,
    }

    struct RacingLinks {
        inner: Arc<Partners>,
        app: axum::Router,
        runtime: sqlx::PgPool,
        wid: Uuid,
        cut: Uuid,
        cut_epoch: i64,
        boot: Uuid,
        epoch: i64,
        race: PreviewRace,
    }

    impl AttachmentStatus<PgWrite> for RacingLinks {
        fn attachment_status<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            operation: &'a str,
            bot: &'a str,
        ) -> Pending<'a, AttachmentState> {
            self.inner.attachment_status(tx, operation, bot)
        }
    }

    impl Links<PgWrite> for RacingLinks {
        fn authorize<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            action: Action,
            id: Option<&'a str>,
        ) -> Pending<'a, Access> {
            self.inner.authorize(tx, action, id)
        }
        fn update<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            bot: &'a str,
            change: Update<'a>,
        ) -> Pending<'a, ()> {
            self.inner.update(tx, bot, change)
        }
        fn approval_version<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, i64> {
            self.inner.approval_version(tx, bot)
        }
        fn inspect<'a>(&'a self, _tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, Impact> {
            Box::pin(async move {
                match &self.race {
                    PreviewRace::Retire { ticket } => {
                        let (code, body) = execute(&self.app, ticket, "race-retire").await;
                        assert_eq!(code, 202, "{body}");
                    }
                    PreviewRace::Archive => {
                        let (code, body) = post_json(
                            &self.app,
                            "owner",
                            "/api/bots/archive",
                            json!({"id": bot, "version": 1}),
                        )
                        .await;
                        assert_eq!(code, 200, "{body}");
                    }
                    PreviewRace::HardDelete => {
                        let mut writer = self.runtime.begin().await.unwrap();
                        sqlx::query("SELECT set_config('app.wid',$1,true)")
                            .bind(self.wid.to_string())
                            .execute(&mut *writer)
                            .await
                            .unwrap();
                        sqlx::query("SELECT control.bind_writer($1,$2,$3,$4)")
                            .bind(self.cut)
                            .bind(self.cut_epoch)
                            .bind(self.boot)
                            .bind(self.epoch)
                            .execute(&mut *writer)
                            .await
                            .unwrap();
                        for sql in [
                            "DELETE FROM app.bot_policies WHERE wid=$1 AND bot_id=$2",
                            "DELETE FROM app.bot_public_profiles WHERE wid=$1 AND bot_id=$2",
                            "DELETE FROM app.inbox WHERE wid=$1 AND bot_id=$2",
                            "DELETE FROM app.bots WHERE wid=$1 AND id=$2",
                        ] {
                            sqlx::query(sql)
                                .bind(self.wid)
                                .bind(bot)
                                .execute(&mut *writer)
                                .await
                                .unwrap();
                        }
                        writer.commit().await.unwrap();
                    }
                }
                Ok(Impact::default())
            })
        }
        fn reserve_object<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            key: &'a str,
            token: &'a str,
        ) -> Pending<'a, bool> {
            self.inner.reserve_object(tx, key, token)
        }
    }

    isolated(|db| async move {
        let (state, ctx, fence, partners) = state(&db).await;
        let app = crate::http::router(&[ROUTES], state.clone());
        let store = state.store().unwrap();
        let make_links = |race: PreviewRace| RacingLinks {
            inner: partners.clone(),
            app: app.clone(),
            runtime: db.runtime.clone(),
            wid: db.wid,
            cut: db.cut,
            cut_epoch: i64::try_from(fence.cut_epoch()).unwrap(),
            boot: fence.owner_boot(),
            epoch: i64::try_from(fence.epoch()).unwrap(),
            race,
        };

        // 1. Concurrent retirement (status='deleted' -> bot_scope_insert 23514 'retired bot')
        //    maps to 404 missing(), including over the HTTP preview endpoint.
        let retired_bot = create(&app, "race-retire").await;
        let ticket = preview(&app, &retired_bot, "delete").await;
        let racing_state = AppState::new(
            Default::default(),
            Config {
                core_id: "test".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            Arc::new(Auth(db.wid)),
        )
        .with_service(Bots {
            protection: state.service::<Bots>().unwrap().protection.clone(),
            cipher: state.service::<Bots>().unwrap().cipher.clone(),
            links: Arc::new(make_links(PreviewRace::Retire { ticket })),
            reads: partners.clone(),
            cleaners: cleaners(&partners),
            objects: partners.clone(),
        });
        let racing_app = crate::http::router(&[ROUTES], racing_state);
        let (code, body) = post_json(
            &racing_app,
            "owner",
            "/api/bots/lifecycle/preview",
            json!({"botId": retired_bot, "action": "delete", "includeCounts": false}),
        )
        .await;
        assert_eq!(code, 404, "{body}");
        assert_eq!(body, json!({"error": "助手不存在"}));

        // 2. Concurrent archive (status='archived' -> bot_scope_insert 23514 'retired bot')
        //    maps to missing().
        let archived_bot = create(&app, "race-archive").await;
        let archive_links = make_links(PreviewRace::Archive);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let res = tx
            .preview_bot(
                &archive_links,
                &partners.access(&ctx),
                "delete",
                &archived_bot,
                None,
                "zh",
            )
            .await;
        assert_eq!(res.err(), Some(missing()));
        drop(tx);

        // 3. Concurrent physical bot row deletion (FK 23503 bot_previews_wid_bot_id_fkey)
        //    maps to missing().
        let deleted_bot = create(&app, "race-delete").await;
        let delete_links = make_links(PreviewRace::HardDelete);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let res = tx
            .preview_bot(
                &delete_links,
                &partners.access(&ctx),
                "delete",
                &deleted_bot,
                None,
                "zh",
            )
            .await;
        assert_eq!(res.err(), Some(missing()));
        drop(tx);

        // 4. Unrelated CHECK (23514) and unrelated FK (23503) constraints on app.bot_previews
        //    must never be masked as missing().
        let live_bot = create(&app, "constraints").await;
        sqlx::query(
            "ALTER TABLE app.bot_previews ADD CONSTRAINT test_unrelated_check CHECK (action <> 'archive') NOT VALID",
        )
        .execute(&db.admin)
        .await
        .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let check_err = tx
            .preview_bot(
                partners.as_ref(),
                &partners.access(&ctx),
                "archive",
                &live_bot,
                None,
                "zh",
            )
            .await;
        assert_eq!(check_err.err(), Some(CoreError::Internal));
        drop(tx);
        sqlx::query("ALTER TABLE app.bot_previews DROP CONSTRAINT test_unrelated_check")
            .execute(&db.admin)
            .await
            .unwrap();

        sqlx::raw_sql(
            "CREATE TABLE app.test_unrelated_preview_parent(action text PRIMARY KEY);
             ALTER TABLE app.bot_previews ADD CONSTRAINT test_unrelated_fkey
               FOREIGN KEY(action) REFERENCES app.test_unrelated_preview_parent(action) NOT VALID;",
        )
        .execute(&db.admin)
        .await
        .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let fk_err = tx
            .preview_bot(
                partners.as_ref(),
                &partners.access(&ctx),
                "delete",
                &live_bot,
                None,
                "zh",
            )
            .await;
        assert_eq!(fk_err.err(), Some(CoreError::Internal));
        drop(tx);
        sqlx::raw_sql(
            "ALTER TABLE app.bot_previews DROP CONSTRAINT test_unrelated_fkey;
             DROP TABLE app.test_unrelated_preview_parent;",
        )
        .execute(&db.admin)
        .await
        .unwrap();
    })
    .await;
}

mod memory;
mod plans;
mod retirement;
mod scope;
