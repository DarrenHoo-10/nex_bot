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
        if !matches!(user.as_str(), "owner" | "member") {
            return Err(CoreError::Unauthorized);
        }
        Ok(v.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::User(if user == "owner" {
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
    confirmed: std::sync::atomic::AtomicBool,
    stages: AtomicUsize,
}
impl Links<PgWrite> for Partners {
    fn authorize<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        _: Action,
        _: Option<&'a str>,
    ) -> Pending<'a, Access> {
        Box::pin(async move {
            Ok(Access {
                owner: matches!(tx.context().principal(),Principal::User(n) if n=="local-owner"),
                platform: None,
            })
        })
    }
    fn update<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: Update<'a>) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn approval_version<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, i64> {
        Box::pin(async { Ok(1) })
    }
    fn inspect<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, Impact> {
        Box::pin(async { Ok(Impact::default()) })
    }
    fn clean<'a>(&'a self, _: &'a mut PgWrite, p: Cleanup<'a>) -> Pending<'a, Page> {
        Box::pin(async move {
            self.stages.fetch_add(1, Ordering::Relaxed);
            let next = (p.phase == Phase::References && p.cursor.is_empty()).then(|| "64".into());
            let objects = if p.phase == Phase::Attachments {
                vec!["held".into(), "object".into()]
            } else {
                vec![]
            };
            Ok(Page { next, objects })
        })
    }
    fn reserve_object<'a>(
        &'a self,
        _: &'a mut PgWrite,
        key: &'a str,
        _: &'a str,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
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
            } else {
                Err(CoreError::Timeout)
            }
        })
    }
    fn delete<'a>(&'a self, key: &'a str, _: &'a str, _: Uuid) -> Pending<'a, Deleted> {
        Box::pin(async move {
            assert_ne!(key, "held");
            let n = self.deletes.fetch_add(1, Ordering::Relaxed);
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
async fn state(db: &Database) -> (AppState, WorkspaceContext, WriteFence, Arc<Partners>) {
    let (state, ctx, fence) = fixture(db).await;
    let links = Arc::new(Partners::default());
    let state = state.with_service(Bots {
        cipher: Arc::new(WorkspaceCipher::from_root(&[7; 32], None).unwrap()),
        links: links.clone(),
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
async fn profiles_avatars_skills_versions_and_archive() {
    isolated(|db| async move {
        let (state, ctx, fence, _) = state(&db).await;
        let app = crate::http::router(&[ROUTES], state.clone());
        let store = state.store().unwrap();
        assert_eq!(ROUTES.len(), 14);
        let send = |path, data| post_json(&app, "owner", path, data);
        assert_eq!(post_json(&app, "", "/api/bots", json!({})).await.0, 401);
        let before = store.read(&ctx).await.unwrap().cursor().await.unwrap().0;
        let id = create(&app, "bot").await;
        let other = create(&app, "other").await;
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
async fn new_messages_and_even_finished_tasks_invalidate_confirmation() {
    isolated(|db|async move{
    let (state,ctx,fence,_)=state(&db).await;
    let app=crate::http::router(&[ROUTES],state.clone());
    let store=state.store().unwrap();
    let id=create(&app,"guard").await;
    let other=create(&app,"other").await;
    db.seed(store,&ctx,&fence,&format!("INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'{id}','local-owner');
      INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'c','{id}','local-owner','open');")).await;
    let ticket=preview(&app,&id,"delete").await;
    let archive=preview(&app,&id,"archive").await;
    db.seed(store,&ctx,&fence,&format!("INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms)
        VALUES(app.current_wid(),'msg','{id}','local-owner',1,'user','message','source','sample',1)")).await;
    assert_eq!(execute(&app,&ticket,"a").await.0,409);
    assert_eq!(execute(&app,&archive,"b").await.0,409);
    let ticket=preview(&app,&id,"delete").await;
    assert_eq!(ticket["counts"]["messages"],1);
    db.seed(store,&ctx,&fence,&format!("INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
      VALUES(app.current_wid(),'t','{id}','local-owner','c','running',1,100)")).await;
    let busy=preview(&app,&id,"delete").await;
    assert_eq!(busy["blocked"],true);assert_eq!(busy["stoppable"],true);
    assert_eq!(execute(&app,&busy,"c").await.0,409);
    db.seed(store,&ctx,&fence,"UPDATE app.tasks SET status='succeeded',ended_at=50 WHERE id='t'").await;
    assert_eq!(execute(&app,&ticket,"d").await.0,409);
    let untouched=preview(&app,&other,"archive").await;
    assert_eq!(execute(&app,&untouched,"e").await.0,202);
    let preview=preview(&app,&id,"delete").await;
    assert_eq!(preview["counts"]["messages"],1);
    assert_eq!(preview["blocked"],false);
 }).await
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
        let ticket = preview(&app, &bot, "reset_memory").await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.change_bot_skill(
            &bot,
            "s",
            &json!({"action":"skill.create","title":"kept","content":"test"}),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let (s, result) = execute(&app, &ticket, "op").await;
        assert_eq!(s, 202, "{result}");
        assert_eq!(result["status"], "cleaning");
        assert_eq!(execute(&app, &ticket, "op").await, (s, result.clone()));
        assert_eq!(execute(&app, &old, "op").await.0, 409);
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
        tx.clean_bot(partners.as_ref(), &work).await.unwrap();
        tx.commit().await.unwrap();
        db.phase("RUST_ACTIVE").await;
        let next = db.fresh_store().await;
        let fence = ctx.claim(&next, &call()).await.unwrap();
        let mut tx = next.write(&ctx, &fence).await.unwrap();
        assert!(
            tx.execute_bot(
                partners.as_ref(),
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
            cipher: Arc::new(WorkspaceCipher::from_root(&[7; 32], None).unwrap()),
            links: partners.clone(),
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
        assert_eq!(partners.stages.load(Ordering::Relaxed), 10);
        let status = next
            .read(&ctx)
            .await
            .unwrap()
            .bot_operation("op")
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
            .bot_operation("op")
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
            .start_bot_object(partners.as_ref(), a)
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
    for _ in 0..10{
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let page=tx.next_cleanup().await.unwrap().unwrap();
        tx.clean_bot(partners.as_ref(),&page).await.unwrap();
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
async fn recovery_isolates_an_invalid_import_and_enters_the_workflow_before_claiming_pages() {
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
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(tx.next_cleanup().await.unwrap().unwrap().id,"1");
        let free: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended('workflow:'||$1::uuid::text,0))")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        assert!(!free, "workflow lock must cover the claimed cleanup page");
        assert!(tx.claim_bot_object().await.unwrap().is_some());
        tx.commit().await.unwrap();
    }).await;
}

#[tokio::test]
async fn bulk_changes_keep_per_child_counts_and_reject_a_retired_destination() {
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
        let revisions: Vec<i64> = sqlx::query_scalar(
            "SELECT revision FROM app.bot_lifecycle_revisions
            WHERE wid=$1 ORDER BY bot_id=$2 DESC",
        )
        .bind(db.wid)
        .bind(&first)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(revisions, [5, 4]);
        // The net child count is zero, but an old ticket must still be invalid.
        assert_eq!(execute(&app, &old, "old").await.0, 409);
        let ticket = preview(&app, &first, "delete").await;
        assert_eq!(execute(&app, &ticket, "retire").await.0, 202);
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
        let revision:i64=sqlx::query_scalar("SELECT revision FROM app.bot_lifecycle_revisions WHERE wid=$1 AND bot_id=$2")
            .bind(db.wid).bind(&bot).fetch_one(&db.admin).await.unwrap();
        assert_eq!(revision,2);
        let ticket=preview(&app,&bot,"delete").await;
        let mut retire=state.store().unwrap().write(&ctx,&fence).await.unwrap();
        retire.execute_bot(partners.as_ref(),"retire",ticket["previewId"].as_str().unwrap(),None).await.unwrap();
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
