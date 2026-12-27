mod late_images;

use super::*;
use crate::http::{Config, RequestAuth};
use axum::routing::post;
use axum::{
    body::{Body, to_bytes},
    http::{Request as Http, request::Parts},
};
use core_domain::{
    access::{Grant, GrantVerifier, Session, SignedEnvelope, Verification},
    ports::{Authorize, Call},
};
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
            Principal::User(user.clone()),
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
    assert!(!String::from_utf8_lossy(&bytes).contains("SYNTHETIC_KEY_16"));
    (code, serde_json::from_slice(&bytes).unwrap())
}

use core_store::domains::models::{Receipt, Reservation};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[derive(Default)]
struct Adapters {
    running: AtomicBool,
    denied: AtomicBool,
    remote_denied: AtomicBool,
    fail_image: AtomicBool,
    image_writes: AtomicUsize,
    busy_writes: usize,
    busy_image: tokio::sync::Notify,
    reads: AtomicUsize,
    writes: AtomicUsize,
}
impl Adapters {
    fn account(&self, ctx: &WorkspaceContext) -> Result<Account> {
        if self.denied.load(Ordering::SeqCst) {
            return Err(CoreError::Forbidden);
        }
        Ok(Account {
            owner: matches!(ctx.principal(),Principal::User(id) if id=="owner"),
            network: Network::Local,
        })
    }
}
impl Links<PgWrite, PgRead> for Adapters {
    fn recheck<'a>(&'a self, _: &'a WorkspaceContext) -> Pending<'a, ()> {
        Box::pin(async move {
            if self.remote_denied.load(Ordering::SeqCst) {
                return Err(CoreError::Forbidden);
            }
            Ok(())
        })
    }
    fn authorize_read<'a>(
        &'a self,
        tx: &'a mut PgRead,
        _: Option<&'a str>,
    ) -> Pending<'a, Account> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move { self.account(tx.context()) })
    }
    fn authorize<'a>(&'a self, tx: &'a mut PgWrite, _: Option<&'a str>) -> Pending<'a, Account> {
        self.writes.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move { self.account(tx.context()) })
    }
    fn running<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        Box::pin(async move { Ok(self.running.load(Ordering::Relaxed)) })
    }
    fn reassign<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: Option<&'a str>,
        _: Option<&'a str>,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn image_task<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, String> {
        Box::pin(async { Ok("image-task".into()) })
    }
    fn save_image<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        operation: &'a str,
        _: &'a str,
        _: &'a str,
        bytes: &'a [u8],
    ) -> Pending<'a, String> {
        Box::pin(async move {
            // A synthetic durable business write in the same transaction.
            tx.accept_delivery(
                "image-fixture",
                operation,
                core_domain::access::RequestHash::of(bytes),
                operation,
            )
            .await?;
            let call = self.image_writes.fetch_add(1, Ordering::Relaxed);
            if call < self.busy_writes || self.fail_image.load(Ordering::Relaxed) {
                self.busy_image.notify_one();
                return Err(CoreError::Busy);
            }
            Ok("stored".into())
        })
    }
    fn changed<'a>(&'a self, tx: &'a mut PgWrite, c: Change<'a>) -> Pending<'a, ()> {
        Box::pin(async move {
            if let Some((kind, op, data)) = c.audit {
                assert!(!data.to_string().contains("SYNTHETIC_KEY_16"));
                if kind == "model.image.discarded" {
                    assert!(c.summary.is_none());
                    let record = data.to_string();
                    let prior = tx
                        .accept_delivery(
                            "discard-audit",
                            op,
                            core_domain::access::RequestHash::of(record.as_bytes()),
                            &record,
                        )
                        .await?;
                    assert!(prior.is_none(), "duplicate image audit");
                }
            }
            Ok(())
        })
    }
}
async fn fake() -> (String, tokio::task::JoinHandle<()>) {
    let app=axum::Router::new().route("/v1/models",axum::routing::get(|h:axum::http::HeaderMap,uri:axum::http::Uri|async move{
        assert!(h.get("authorization").is_some_and(|s|s=="Bearer SYNTHETIC_KEY_16"));
        if uri.query().is_none(){axum::Json(json!({"data":[{"id":"b","display_name":"Beta"}],"has_more":true,"next_cursor":"next"}))}
        else{assert_eq!(uri.query(),Some("cursor=next"));axum::Json(json!({"data":[{"id":"a"},{"id":"b"}]}))}
    })).route("/catalog",axum::routing::get(||async{axum::Json(json!({"openai":{"models":{"a":{"tool_call":true,"modalities":{"input":["text","image"]},"limit":{"context":102400,"output":8192}}}}}))}))
      .route("/bad/models",axum::routing::get(||async{(axum::http::StatusCode::UNAUTHORIZED,"SYNTHETIC_KEY_16")}))
      .route("/echo/models",axum::routing::get(||async{axum::Json(json!({"data":[{"id":"SYNTHETIC_KEY_16"}]}))}))
      .route("/echo-name/models",axum::routing::get(||async{axum::Json(json!({"data":[{"id":"test","display_name":"prefix-SYNTHETIC_KEY_16"}]}))}))
      .route("/echo-cursor/models",axum::routing::get(||async{axum::Json(json!({"data":[],"has_more":true,"next_cursor":"SYNTHETIC_KEY_16-tail"}))}))
      .route("/local/models",axum::routing::get(|uri:axum::http::Uri|async move{
        if uri.query().is_none(){axum::Json(json!({"data":[{"id":"llama3.1","display_name":"ollama test"}],"has_more":true,"next_cursor":"ollama-test-1-123456789012345"}))}
        else{axum::Json(json!({"data":[{"id":"gpt-4.1"}]}))}
      }))
      .route("/images/generations",post(||async{axum::Json(json!({"data":[{"b64_json":"iVBORw0KGgo="}]}))}));
    serve_fake(app).await
}

async fn serve_fake(app: axum::Router) -> (String, tokio::task::JoinHandle<()>) {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    (
        url,
        tokio::spawn(async move { axum::serve(socket, app).await.unwrap() }),
    )
}
#[tokio::test]
async fn local_directory_accepts_short_placeholder_keys_across_pages() {
    let (endpoint, server) = fake().await;
    for placeholder in ["1", "test", "ollama", "123456789012345"] {
        let listing = Listing {
            provider: "openai".into(),
            endpoint: format!("{endpoint}/local"),
            key: zeroize::Zeroizing::new(placeholder.to_owned()),
        };
        let result = provider::list(&listing, &Network::Local).await.unwrap();
        assert_eq!(result.models, ["gpt-4.1", "llama3.1"]);
        assert_eq!(result.names["llama3.1"], "ollama test");
    }
    server.abort();
}

#[tokio::test]
async fn config_cannot_be_overwritten_by_a_member() {
    isolated(|db| async move {
        let (state, ctx, _) = fixture(&db).await;
        let models = Models::new(Arc::new(WorkspaceCipher::from_root(&[42;32],None).unwrap()),
            Arc::new(Adapters::default()), true);
        let state = state.with_service(models);
        let app = crate::http::router(&[ROUTES], state.clone());
        let config = json!({"provider":"openai","endpoint":"http://127.0.0.1:5001","model":"original","apiKey":"SYNTHETIC_KEY_16"});
        assert_eq!(post_json(&app, "owner", "/api/config", config.clone()).await.0, 200);
        let changed = json!({"provider":"openai","endpoint":"http://127.0.0.1:5002","model":"changed","apiKey":"member-placeholder"});
        let response = post_json(&app, "member", "/api/config", changed).await;
        assert_eq!(response.0,403);
        assert_eq!(response.1["error"],"此账号没有修改模型配置的权限");
        let book = state.store().unwrap().read(&ctx).await.unwrap().model_book(None).await.unwrap();
        let saved = book.require("default").unwrap();
        assert_eq!(saved.endpoint, config["endpoint"]);
        assert_eq!(saved.default_model, "original");
        assert!(saved.key(&state.service::<Models>().unwrap().cipher).unwrap().as_str()=="SYNTHETIC_KEY_16");
    }).await;
}

#[tokio::test]
async fn models_routes_and_recovery() {
    isolated(|db|async move{
    let (endpoint,server)=fake().await;
    let (state,ctx,fence)=fixture(&db).await;
    let links=Arc::new(Adapters::default());
    let key=Arc::new(WorkspaceCipher::from_root(&[42;32],None).unwrap());
    let mut models=Models::new(key.clone(),links.clone(),false);
    models.disabled=false;
    models.catalog_url=Url::parse(&format!("{endpoint}/catalog")).unwrap();
    let state=state.with_service(models);
    let app=crate::http::router(&[ROUTES],state.clone());
    let store=state.store().unwrap();
    assert_eq!(ROUTES.len(),13);
    for path in ["/api/config","/api/models/visibility","/api/models/images","/api/models/list","/api/models/limits","/api/connections/save"]{
        assert_eq!(post_json(&app,"member",path,json!({})).await.0,403);
        assert_eq!(post_json(&app,"",path,json!({})).await.0,401);
    }
    let send=|path,data|post_json(&app,"owner",path,data);
    for path in ["/api/image-models/save","/api/image-models/delete"]{assert_eq!(send(path,json!({})).await.0,410)}
    let config=json!({"provider":"openai","endpoint":endpoint,"model":"a","apiKey":"SYNTHETIC_KEY_16","contextBudget":12000});
    assert_eq!(send("/api/config",config.clone()).await,(200,json!({"ok":true})));
    let list=send("/api/models/list",json!({"connectionId":"default"})).await;
    assert_eq!(list,(200,json!({"models":["a","b"],"names":{"b":"Beta"},"hasMore":false})));
    for path in ["bad","echo","echo-name","echo-cursor"]{
        let (status,err)=send("/api/models/list",json!({"provider":"openai","endpoint":format!("{endpoint}/{path}"),"apiKey":"SYNTHETIC_KEY_16"})).await;
        assert_eq!(status,400);assert!(err.get("error").is_some());
    }
    // Only the saved connection can write names. Custom read-only lookups leave no intent.
    let requests:i64=sqlx::query_scalar("SELECT count(*) FROM app.outbox WHERE kind LIKE 'models.list:%'")
        .fetch_one(&db.admin).await.unwrap();
    assert_eq!(requests,1);
    let limits =send("/api/models/limits/refresh",config.clone()).await;
    assert_eq!(limits.1["refresh"],"updated");
    assert_eq!(limits.1["contextWindow"],102400);
    assert_eq!(send("/api/models/limits/refresh",config.clone()).await.1["refresh"],"fresh");
    let option=json!({"connectionId":"default","model":"a","imageInput":false,"version":0,"contextWindow":65536});
    assert_eq!(send("/api/connections/model",option.clone()).await.0,200);
    assert_eq!(send("/api/connections/model",option).await.0,400);
    let limits=send("/api/models/limits",config.clone()).await;
    assert_eq!(limits.1["contextBudget"],12000);
    assert_eq!(limits.1["contextWindow"],65536);
    assert_eq!(limits.1["automatic"]["contextWindow"],102400);
    let list=json!({"connectionId":"default","models":["a"," a "],"version":0});
    let (x,y)=tokio::join!(send("/api/models/visibility",list.clone()),send("/api/models/visibility",list.clone()));
    assert!(matches!((x.0,y.0),(200,400)|(400,200)));
    assert_eq!(send("/api/models/images",list).await.1["models"],json!(["a"]));
    let models=state.service::<Models>().unwrap();
    db.seed(store,&ctx,&fence,IMAGE_TASK).await;
    // Invalid header material fails before committing even an initial claim.
    for value in ["invalid\nheader","SYNTHETIC_KEY_16"] {
        let encoded=key.encrypt(value).unwrap();
        db.seed(store,&ctx,&fence,&format!("UPDATE app.secrets SET ciphertext='{encoded}' WHERE id=(SELECT credential_ref FROM app.model_connections WHERE id='default')")).await;
        if value.starts_with("invalid") {
            assert!(models.generate(store,&ctx,&fence,"img1",&json!({"prompt":"p"})).await.is_err());
            let images:i64=sqlx::query_scalar("SELECT count(*) FROM app.outbox WHERE kind LIKE 'models.image:%'")
                .fetch_one(&db.admin).await.unwrap();
            assert_eq!(images,0);
        }
    }
    let img=models.generate(store,&ctx,&fence,"img1",&json!({"prompt":"p"})).await.unwrap();
    assert_eq!(img.mime,"image/png");
    links.fail_image.store(true,Ordering::Relaxed);
    assert!(matches!(models.generate(store,&ctx,&fence,"uncommitted",&json!({"prompt":"test"})).await,
        Err(CoreError::Legacy{status:503,message,..}) if message=="图片可能已生成并计费，没有保存成功"));
    assert_eq!(links.image_writes.load(Ordering::Relaxed), 1 + 4);
    links.fail_image.store(false,Ordering::Relaxed);
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.inbound_receipt WHERE source='image-fixture'")
        .fetch_one(&db.admin).await.unwrap();
    assert_eq!(count,1);
    let state_of_receipts:Vec<(String,Option<String>)>=sqlx::query_as("SELECT state,receipt_ref FROM app.outbox WHERE kind LIKE 'models.image:%' ORDER BY kind")
        .fetch_all(&db.admin).await.unwrap();
    assert_eq!(state_of_receipts,[("sent".into(),Some("stored".into())),("unknown".into(),None)]);
    assert!(models.generate(store,&ctx,&fence,"img1",&json!({"prompt":"p"})).await.is_err());
    let other=json!({"provider":"anthropic","name":"Second","endpoint":endpoint,"defaultModel":"other","apiKey":"SYNTHETIC_KEY_16"});
    let second=send("/api/connections/save",other.clone()).await;
    assert_eq!(second.0,200);
    assert_eq!(send("/api/connections/save",other).await.0,400);
    let id=&second.1["id"];
    let ordered: Vec<String> = sqlx::query_scalar("SELECT id FROM app.model_connections WHERE wid=$1 ORDER BY legacy_seq")
        .bind(db.wid).fetch_all(&db.admin).await.unwrap();
    assert_eq!(ordered, ["default",id.as_str().unwrap()]);
    assert_eq!(send("/api/connections/default",json!({"id":id,"version":1})).await.0,200);
    assert_eq!(send("/api/connections/default",json!({"id":"default","model":"b"})).await.0,400);
    assert_eq!(send("/api/connections/default",json!({"id":"default"})).await.0,200);
    links.running.store(true,Ordering::Relaxed);
    assert_eq!(send("/api/connections/remove",json!({"id":id,"version":3})).await.0,400);
    links.running.store(false,Ordering::Relaxed);
    assert_eq!(send("/api/connections/remove",json!({"id":id,"version":3})).await.0,200);
    // No D08 fixture is required to verify the zero-usage shape.
    assert!(models.usage(&mut store.read(&ctx).await.unwrap(),true).await.unwrap().is_empty());
    let book=store.read(&ctx).await.unwrap().model_book(None).await.unwrap();
    assert_eq!(book.0.len(),1);
    assert_eq!(book.state()["config"]["configured"],1);
    let view=book.0[0].public_view();
    assert!(!view.to_string().contains("SYNTHETIC_KEY_16")&&view.get("ciphertext").is_none());
    assert_eq!(view["names"]["b"],"Beta");
    let foreign=core_store::test_support::workspace(Uuid::new_v4(),1).0;
    assert!(store.read(&foreign).await.is_err());
    let mut tx=store.write(&ctx,&fence).await.unwrap();
    tx.lock_workflow().await.unwrap();
    let bot=Bot{id:"b",connection:None,external:false};
    let c=tx.task_model(&key,&bot,None,None).await.unwrap();
    assert!(!c.image_input);
    tx.remember_selection("task",&c.selection).await.unwrap();
    let reserve=||Reservation{request:"invocation",bot:"b",task:None,conversation:None,purpose:"maintain",model:"a",tokens:4000};
    assert!(tx.reserve_usage(reserve()).await.unwrap());assert!(!tx.reserve_usage(reserve()).await.unwrap());
    let receipt=||Receipt{status:"succeeded",input:Some(2000),output:Some(35),read:None,write:None};
    let scope=limits::Scope::parse(&config).unwrap();
    assert!(tx.finish_usage("invocation",receipt(),Some((&scope,4000))).await.unwrap());
    assert!(!tx.finish_usage("invocation",receipt(),Some((&scope,4000))).await.unwrap());
    assert!(!tx.calibrate_model("invocation",&scope,2000,4000).await.unwrap());
    tx.reserve_usage(Reservation{request:"incomplete",..reserve()}).await.unwrap();
    tx.commit().await.unwrap();
    db.phase("RUST_ACTIVE").await;
    let next=db.fresh_store().await;
    let new=ctx.claim(&next,&call()).await.unwrap();
    assert!(store.write(&ctx,&fence).await.is_err());
    let mut tx=next.write(&ctx,&new).await.unwrap();
    assert_eq!(tx.recover_model_usage().await.unwrap(),1);
    assert_eq!(tx.recover_model_usage().await.unwrap(),0);
    let c=tx.task_model(&key,&bot,Some("task"),Some(&json!({"model":"b"}))).await.unwrap();
    assert!(c.ratio==0.5&&c.samples==1&&c.selection.model=="a"&&c.context_budget==12000);
    tx.commit().await.unwrap();
    server.abort();
 }).await;
}

#[tokio::test]
async fn recovery_pages_old_usage_and_never_replays_an_uncertain_send() {
    isolated(|db| async move {
        let (state, ctx, fence) = fixture(&db).await;
        let store = state.store().unwrap();
        db.seed(store,&ctx,&fence,"
            INSERT INTO app.assistant_usage(wid,id,bot_id,purpose,model,status,reserved_tokens,created_at)
              SELECT app.current_wid(),n::text,'b','maintain','m',CASE WHEN n<=65 THEN 'running' ELSE 'succeeded' END,1,n
              FROM generate_series(1,10000) n;
            INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at,claim_until,claim_epoch,attempt_id)
              SELECT app.current_wid(),s,'models.image:test',s,s,now(),now()-interval '1 minute',1,gen_random_uuid()
              FROM unnest(ARRAY['claimed','sending']) s;").await;
        sqlx::query("ANALYZE app.assistant_usage").execute(&db.admin).await.unwrap();
        let plan: Vec<String> = sqlx::query_scalar("EXPLAIN SELECT id FROM app.assistant_usage WHERE wid=$1
            AND status='running' AND owner_boot IS DISTINCT FROM $2 ORDER BY id LIMIT 64 FOR UPDATE SKIP LOCKED")
            .bind(db.wid).bind(fence.owner_boot()).fetch_all(&db.admin).await.unwrap();
        assert!(plan.iter().any(|line| line.contains("assistant_usage_running")), "{plan:?}");
        let mut held=db.admin.begin().await.unwrap();
        sqlx::query("SELECT id FROM app.assistant_usage WHERE wid=$1 AND id='1' FOR UPDATE")
            .bind(db.wid).execute(&mut *held).await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(tx.recover_model_usage().await.unwrap(),64);
        tx.commit().await.unwrap();
        held.rollback().await.unwrap();
        let run = jobs::Run {
            state: state.clone(), context: ctx, fence, phase: jobs::Phase::Recover, stop: Default::default(),
        };
        (JOBS[0].run)(run).await.unwrap();
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM app.assistant_usage WHERE status='unknown'")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(n,65);
        let states: Vec<String> = sqlx::query_scalar("SELECT state FROM app.outbox ORDER BY effect_key")
            .fetch_all(&db.admin).await.unwrap();
        assert_eq!(states, ["ready", "unknown"]);
    }).await;
}

#[tokio::test]
async fn only_write_methods_dispatch_and_limits_authorize_once_on_read() {
    isolated(|db| async move {
        let (state, _, _) = fixture(&db).await;
        let links = Arc::new(Adapters::default());
        let state = state.with_service(Models::new(
            Arc::new(WorkspaceCipher::from_root(&[42; 32], None).unwrap()),
            links.clone(),
            true,
        ));
        let app = crate::http::router(&[ROUTES], state);
        let paths = [
            "/api/models/operations",
            "/api/config",
            "/api/connections/save",
            "/api/connections/default",
            "/api/connections/remove",
            "/api/connections/model",
            "/api/models/list",
            "/api/models/limits",
            "/api/models/limits/refresh",
            "/api/models/visibility",
            "/api/models/images",
            "/api/image-models/save",
            "/api/image-models/delete",
        ];
        assert_eq!(paths.len(), ROUTES.len());
        for path in paths {
            for method in ["OPTIONS", "TRACE", "CONNECT"] {
                let response = app
                    .clone()
                    .oneshot(
                        Http::builder()
                            .method(method)
                            .uri(path)
                            .header("authorization", "owner")
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), 404, "{method} {path}");
            }
        }
        let limits = post_json(
            &app,
            "owner",
            "/api/models/limits",
            json!({
                "provider":"openai","endpoint":"https://api.example.com","model":"m"
            }),
        )
        .await;
        assert_eq!(limits.0, 200);
        assert_eq!(links.reads.load(Ordering::Relaxed), 1);
        assert_eq!(links.writes.load(Ordering::Relaxed), 0);
    })
    .await;
}

#[tokio::test]
async fn revoked_during_listing_commits_only_the_receipt() {
    for remote in [true, false] {
        isolated(move |db| async move {
        let (state, _, _) = fixture(&db).await;
        let links=Arc::new(Adapters::default());
        let during_list=links.clone();
        let provider=axum::Router::new().route("/v1/models",axum::routing::get(move || async move {
            if remote {
                during_list.remote_denied.store(true,Ordering::SeqCst);
            } else {
                during_list.denied.store(true,Ordering::SeqCst);
            }
            axum::Json(json!({"data":[{"id":"a","display_name":"Changed"}]}))
        }));
        let (endpoint,server)=serve_fake(provider).await;
        let models=Models::new(Arc::new(WorkspaceCipher::from_root(&[42;32],None).unwrap()),links,true);
        let app=crate::http::router(&[ROUTES],state.with_service(models));
        let config=json!({"provider":"openai","endpoint":endpoint,"model":"a","apiKey":"SYNTHETIC_KEY_16"});
        assert_eq!(post_json(&app,"owner","/api/config",config).await.0,200);
        let reply=post_json(&app,"owner","/api/models/list",json!({"connectionId":"default"})).await;
        assert_eq!(reply.0,403);
        let names:i64=sqlx::query_scalar("SELECT count(*) FROM app.model_directory_names WHERE wid=$1")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        assert_eq!(names,0);
        let state:String=sqlx::query_scalar("SELECT state FROM app.outbox WHERE wid=$1 AND kind LIKE 'models.list:%'")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        assert_eq!(state,"sent");
        server.abort();
    }).await;
    }
}

#[tokio::test]
async fn revoked_while_refreshing_never_installs_the_downloaded_catalog() {
    isolated(|db| async move {
        let (state,ctx,fence)=fixture(&db).await;
        let links=Arc::new(Adapters::default());
        let revoke=links.clone();
        let provider=axum::Router::new().route("/catalog",axum::routing::get(move || async move {
            revoke.remote_denied.store(true,Ordering::SeqCst);
            axum::Json(json!({"openai":{"models":{"a":{"limit":{"context":102400,"output":8192}}}}}))
        }));
        let (endpoint,server)=serve_fake(provider).await;
        let mut models=Models::new(Arc::new(WorkspaceCipher::from_root(&[42;32],None).unwrap()),links,false);
        models.disabled=false;
        models.catalog_url=Url::parse(&format!("{endpoint}/catalog")).unwrap();
        let store=state.store().unwrap();
        let request=Request{store,ctx:&ctx,authority:Authority::Granted(&fence),models:&models};
        assert_eq!(request.refresh(true).await,Err(CoreError::Forbidden));
        assert!(store.read(&ctx).await.unwrap().model_catalog().await.unwrap().is_none());
        let receipt:String=sqlx::query_scalar("SELECT receipt_ref FROM app.outbox WHERE kind LIKE 'models.refresh:%' AND state='sent'")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(receipt,"catalog-withheld");
        server.abort();
    }).await;
}

#[tokio::test]
async fn refresh_and_usage_do_not_share_a_workspace_slot() {
    isolated(|db| async move {
        let (state, ctx, fence) = fixture(&db).await;
        let other: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        let other_context = core_store::test_support::workspace(other, 1).0;
        other_context.claim(&db.other, &call()).await.unwrap();
        let models = Models::new(
            Arc::new(WorkspaceCipher::from_root(&[42; 32], None).unwrap()),
            Arc::new(Adapters::default()),
            false,
        );
        let first = models.cache(db.wid).await;
        let second = models.cache(other).await;
        let mut hold = first.refresh.lock().await;
        *hold = Some((Instant::now(), "updated"));
        assert!(second.refresh.try_lock().unwrap().is_none());
        assert!(models.cache(db.wid).await.refresh.try_lock().is_err());
        drop(hold);
        *first.usage.lock().await = Some((Instant::now(), vec![json!({"calls":42})]));
        let store = state.store().unwrap();
        assert!(
            models
                .usage(&mut db.other.read(&other_context).await.unwrap(), true)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            models
                .usage(&mut store.read(&ctx).await.unwrap(), true)
                .await
                .unwrap(),
            [json!({"calls":42})]
        );
        assert!(
            models
                .usage(&mut store.read(&ctx).await.unwrap(), false)
                .await
                .unwrap()
                .is_empty()
        );
        let req = Request {
            store,
            ctx: &ctx,
            authority: Authority::Granted(&fence),
            models: &models,
        };
        store.revoke();
        // A pre-cancelled lease wins even over a ready numeric lookup.
        let policy = Network::Public { exceptions: vec![] };
        assert_eq!(
            req.preflight(&policy, &json!("https://8.8.8.8")).await,
            Err(CoreError::StaleFence)
        );
    })
    .await;
}

#[tokio::test]
async fn uncertain_usage_and_image_have_owner_only_audited_exits_without_redelivery() {
    isolated(|db| async move {
        let (state, ctx, fence) = fixture(&db).await;
        let models = Models::new(
            Arc::new(WorkspaceCipher::from_root(&[42; 32], None).unwrap()),
            Arc::new(Adapters::default()),
            true,
        );
        let state = state.with_service(models);
        let store = state.store().unwrap();
        let app = crate::http::router(&[ROUTES], state.clone());
        let models = state.service::<Models>().unwrap();
        let request = Request {
            store,
            ctx: &ctx,
            authority: Authority::Granted(&fence),
            models: &models,
        };
        let path = "/api/models/operations";
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let reserve = || Reservation {
            request: "reserved",
            bot: "b",
            task: None,
            conversation: None,
            purpose: "chat",
            model: "a",
            tokens: 100,
        };
        assert!(tx.reserve_usage(reserve()).await.unwrap());
        assert!(tx.cancel_unsent_usage("reserved").await.unwrap());
        assert!(tx.reserve_usage(reserve()).await.unwrap());
        let receipt = |status, input, output| Receipt {
            status,
            input,
            output,
            read: None,
            write: None,
        };
        assert!(
            tx.finish_usage("reserved", receipt("unknown", None, None), None)
                .await
                .unwrap()
        );
        assert!(!tx.cancel_unsent_usage("reserved").await.unwrap());
        tx.commit().await.unwrap();
        let start = |tx, op| request.begin(tx, "models.image", op, 200);
        let attempt = start(store.write(&ctx, &fence).await.unwrap(), "one")
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.finish(&attempt, Outcome::Unknown).await.unwrap();
        tx.commit().await.unwrap();
        assert!(matches!(
            start(store.write(&ctx, &fence).await.unwrap(), "one").await,
            Err(CoreError::UnknownEffect)
        ));
        let other = start(store.write(&ctx, &fence).await.unwrap(), "independent")
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.finish(&other, Outcome::Sent("other")).await.unwrap();
        tx.commit().await.unwrap();
        let pending = app
            .clone()
            .oneshot(
                Http::get(path)
                    .header("authorization", "owner")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(pending.status(), 200);
        let body: Value =
            serde_json::from_slice(&to_bytes(pending.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(
            body["unknown"],
            json!([{"kind":"image","id":attempt.attempt_id},{"kind":"usage","id":"reserved"}])
        );
        let close = |user, kind, id: Value| {
            post_json(
                &app,
                user,
                path,
                json!({"action":"close_unknown","kind":kind,"id":id}),
            )
        };
        assert_eq!(close("member", "usage", json!("reserved")).await.0, 403);
        assert_eq!(
            close("owner", "image", json!(other.attempt_id)).await.0,
            409
        );
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .memory_usage("b", 0)
                .await
                .unwrap(),
            100
        );
        for _ in 0..2 {
            assert_eq!(
                close("owner", "image", json!(attempt.attempt_id)).await.0,
                200
            );
            assert_eq!(close("owner", "usage", json!("reserved")).await.0, 200);
        }
        let mut read = store.read(&ctx).await.unwrap();
        assert!(read.unknown_models().await.unwrap().is_empty());
        assert_eq!(read.memory_usage("b", 0).await.unwrap(), 0);
        assert!(matches!(
            read.effect_state(&attempt.key).await.unwrap(),
            Some(core_store::events::EffectState::Unknown)
        ));
        drop(read);
        assert!(matches!(
            start(store.write(&ctx, &fence).await.unwrap(), "one").await,
            Err(CoreError::Legacy { status: 409, .. })
        ));
        let audits: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.model_unknown_closures WHERE actor='owner'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(audits, 2);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(!tx.reserve_usage(reserve()).await.unwrap());
        assert!(
            tx.finish_usage("reserved", receipt("succeeded", Some(17), Some(2)), None)
                .await
                .unwrap()
        );
        assert!(
            !tx.finish_usage("reserved", receipt("succeeded", Some(17), Some(2)), None)
                .await
                .unwrap()
        );
        assert_eq!(tx.memory_usage("b", 0).await.unwrap(), 19);
        tx.reserve_usage(Reservation {
            request: "expired",
            ..reserve()
        })
        .await
        .unwrap();
        tx.reserve_usage(Reservation {
            request: "live",
            ..reserve()
        })
        .await
        .unwrap();
        assert_eq!(tx.recover_model_usage().await.unwrap(), 0);
        tx.commit().await.unwrap();
        db.seed(
            store,
            &ctx,
            &fence,
            "UPDATE app.assistant_usage SET created_at=1 WHERE id='expired'",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(tx.recover_model_usage().await.unwrap(), 1);
        assert_eq!(
            tx.unknown_models().await.unwrap(),
            [json!({"kind":"usage","id":"expired"})]
        );
        assert!(
            !tx.reserve_usage(Reservation {
                request: "expired",
                ..reserve()
            })
            .await
            .unwrap()
        );
        tx.commit().await.unwrap();
    })
    .await;
}

const IMAGE_TASK:&str="INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status)
    VALUES(app.current_wid(),'image-bot','personal','local-owner','active');
    INSERT INTO app.conversations(wid,id,bot_id,workspace_id,owner_user_id,status)
    VALUES(app.current_wid(),'image-room','image-bot','personal','local-owner','open');
    INSERT INTO app.tasks(wid,id,workspace_id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
    VALUES(app.current_wid(),'image-task','personal','image-bot','local-owner','image-room','running',1,100);";

#[tokio::test]
async fn late_invalid_counts_once_and_a_too_early_retry_is_busy() {
    isolated(|db| async move {
        let (state, ctx, fence) = fixture(&db).await;
        let store = state.store().unwrap();
        let models = Models::new(
            Arc::new(WorkspaceCipher::from_root(&[42; 32], None).unwrap()),
            Arc::new(Adapters::default()),
            true,
        );
        let req = Request {
            store,
            ctx: &ctx,
            authority: Authority::Granted(&fence),
            models: &models,
        };
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        for id in ["open", "closed"] {
            tx.reserve_usage(Reservation {
                request: id,
                bot: "bot",
                task: None,
                conversation: None,
                purpose: "chat",
                model: "a",
                tokens: 100,
            })
            .await
            .unwrap();
            let receipt = |status| Receipt {
                status,
                input: Some(7),
                output: Some(3),
                read: None,
                write: None,
            };
            tx.finish_usage(id, receipt("unknown"), None).await.unwrap();
            if id == "closed" {
                tx.close_unknown_model("usage", id).await.unwrap();
            }
            assert!(tx.finish_usage(id, receipt("invalid"), None).await.unwrap());
            assert!(!tx.finish_usage(id, receipt("invalid"), None).await.unwrap());
        }
        assert_eq!(tx.memory_usage("bot", 0).await.unwrap(), 20);
        let a = req.begin(tx, "models.image", "busy", 200).await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.finish(&a, Outcome::RetryNotExecuted).await.unwrap();
        tx.commit().await.unwrap();
        let retry = req
            .begin(
                store.write(&ctx, &fence).await.unwrap(),
                "models.image",
                "busy",
                200,
            )
            .await;
        assert!(matches!(retry, Err(CoreError::Busy)));
    })
    .await;
}

#[tokio::test]
async fn busy_image_save_reuses_paid_bytes_and_replays_only_the_stored_receipt() {
    isolated(|db| async move {
        let (state, ctx, fence) = fixture(&db).await;
        let links = Arc::new(Adapters { busy_writes: 2, ..Default::default() });
        let models = Models::new(Arc::new(WorkspaceCipher::from_root(&[42;32],None).unwrap()),links.clone(),true);
        let state = state.with_service(models);
        let app = crate::http::router(&[ROUTES],state.clone());
        let store = state.store().unwrap();
        db.seed(store,&ctx,&fence,IMAGE_TASK).await;
        let posts = Arc::new(AtomicUsize::new(0));
        let calls = posts.clone();
        let provider = axum::Router::new().route("/images/generations",post(move || {
            calls.fetch_add(1,Ordering::Relaxed);
            async { axum::Json(json!({"data":[{"b64_json":"iVBORw0KGgo="}]})) }
        }));
        let (endpoint,server) = serve_fake(provider).await;
        let config=json!({"provider":"openai","endpoint":endpoint,"model":"a","apiKey":"SYNTHETIC_KEY_16"});
        assert_eq!(post_json(&app,"owner","/api/config",config).await.0,200);
        assert_eq!(post_json(&app,"owner","/api/models/images",json!({"connectionId":"default","models":["a"],"version":0})).await.0,200);
        let models = state.service::<Models>().unwrap();
        let image = models.generate(store,&ctx,&fence,"paid",&json!({"prompt":"test"})).await.unwrap();
        assert_eq!(posts.load(Ordering::Relaxed),1);
        assert_eq!(links.image_writes.load(Ordering::Relaxed),3);
        let mut tx = store.write(&ctx,&fence).await.unwrap();
        let target = tx.image_target("image-task".into()).await.unwrap();
        drop(tx);
        let id: Uuid = sqlx::query_scalar("SELECT attempt_id FROM app.outbox
            WHERE kind='models.image:paid' AND state='sent' AND receipt_ref='stored'")
            .fetch_one(&db.admin).await.unwrap();
        for attempt_id in [id, Uuid::new_v4()] {
            let attempt = Attempt {
                key: EffectKey::new("models.image","paid","provider",0).unwrap(),
                kind: "models.image:paid".into(),payload_ref:"paid".into(),attempt_id,
            };
            let observed = ImageResult {
                attempt:&attempt, links:links.as_ref(), target:&target,
                model_id:&image.model_id, mime:image.mime, bytes:&image.bytes,
            };
            let replay = store.register_result(&ctx,&fence,&observed).await;
            if attempt_id == id {
                assert_eq!(replay, Ok("stored".into()));
            } else {
                assert_eq!(replay, Err(CoreError::Conflict));
            }
        }
        assert_eq!(links.image_writes.load(Ordering::Relaxed),3);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM app.inbound_receipt WHERE source='image-fixture'")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(count,1);
        server.abort();
    }).await;
}

#[tokio::test]
async fn catalog_replay_cannot_overwrite_a_newer_snapshot_or_change_a_receipt() {
    use core_store::domains::models::Catalog;
    isolated(|db| async move {
        let (state, ctx, fence) = fixture(&db).await;
        let store = state.store().unwrap();
        let models = Models::new(
            Arc::new(WorkspaceCipher::from_root(&[42; 32], None).unwrap()),
            Arc::new(Adapters::default()),
            true,
        );
        let req = Request {
            store,
            ctx: &ctx,
            authority: Authority::Granted(&fence),
            models: &models,
        };
        let tx = store.write(&ctx, &fence).await.unwrap();
        let attempt = req
            .begin(tx, "models.refresh", "catalog", 20)
            .await
            .unwrap();
        let old = Catalog {
            at: 1,
            etag: None,
            document: json!({"id":"one"}),
        };
        let mut record = CatalogResult {
            attempt: &attempt,
            links: models.links.as_ref(),
            catalog: &old,
            status: "updated",
        };
        req.register(&record).await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.save_model_catalog(&Catalog {
            at: 2,
            etag: None,
            document: json!({"id":"two"}),
        })
        .await
        .unwrap();
        tx.commit().await.unwrap();
        req.register(&record).await.unwrap();
        record.status = "different";
        assert_eq!(req.register(&record).await, Err(CoreError::Conflict));
        let current = store
            .read(&ctx)
            .await
            .unwrap()
            .model_catalog()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(current.at, 2);
    })
    .await;
}

#[tokio::test]
async fn paid_images_survive_provider_rename_but_cannot_reappear_after_forget() {
    isolated(|db|async move{
        let (state,ctx,fence)=fixture(&db).await;
        let links=Arc::new(Adapters::default());
        let models=Models::new(Arc::new(WorkspaceCipher::from_root(&[42;32],None).unwrap()),links,true);
        let state=state.with_service(models);
        let app=crate::http::router(&[ROUTES],state.clone());
        let store=state.store().unwrap();
        db.seed(store,&ctx,&fence,IMAGE_TASK).await;
        let (start,mut started)=tokio::sync::mpsc::channel(2);
        let ready=Arc::new(tokio::sync::Notify::new());
        let wait=ready.clone();
        let provider=axum::Router::new().route("/images/generations",post(move ||{
            let ready=wait.clone();
            let start=start.clone();
            async move {
                start.send(()).await.unwrap();
                ready.notified().await;
                axum::Json(json!({"data":[{"b64_json":"iVBORw0KGgo="}]}))
            }
        }));
        let (endpoint,server)=serve_fake(provider).await;
        let config=json!({"provider":"openai","endpoint":endpoint,"model":"a","apiKey":"SYNTHETIC_KEY_16"});
        assert_eq!(post_json(&app,"owner","/api/config",config).await.0,200);
        assert_eq!(post_json(&app,"owner","/api/models/images",json!({"connectionId":"default","models":["a"],"version":0})).await.0,200);
        let models=state.service::<Models>().unwrap();
        for (op,sql) in [("rename","UPDATE app.model_connections SET display_name='changed' WHERE id='default'"),
            ("forget","INSERT INTO app.memory_forgotten_tasks(wid,task_id) VALUES(app.current_wid(),'image-task')")]{
            let args=json!({"prompt":"test"});
            let generating=models.generate(store,&ctx,&fence,op,&args);
            let change=async {
                tokio::time::timeout(Duration::from_secs(5),started.recv()).await.unwrap().unwrap();
                db.seed(store,&ctx,&fence,sql).await;
                ready.notify_one();
            };
            let (result,_)=tokio::join!(generating,change);
            assert_eq!(result.is_ok(),op=="rename");
        }
        let outcomes:Vec<(String,String)>=sqlx::query_as("SELECT payload_ref,state FROM app.outbox WHERE kind LIKE 'models.image:%' ORDER BY payload_ref")
            .fetch_all(&db.admin).await.unwrap();
        assert_eq!(outcomes,[("forget".into(),"unknown".into()),("rename".into(),"sent".into())]);
        server.abort();
    }).await;
}

#[tokio::test]
async fn full_and_partial_directories_publish_one_snapshot_and_keep_imported_names() {
    isolated(|db|async move{
        let (state,ctx,fence)=fixture(&db).await;
        let models=Models::new(Arc::new(WorkspaceCipher::from_root(&[42;32],None).unwrap()),Arc::new(Adapters::default()),true);
        let state=state.with_service(models);
        let app=crate::http::router(&[ROUTES],state.clone());
        let store=state.store().unwrap();
        let endpoint="http://127.0.0.1:5001";
        let config=json!({"provider":"openai","endpoint":endpoint,"model":"a","apiKey":"SYNTHETIC_KEY_16"});
        assert_eq!(post_json(&app,"owner","/api/config",config).await.0,200);
        db.seed(store,&ctx,&fence,"INSERT INTO app.model_display_names VALUES(app.current_wid(),'openai','http://127.0.0.1:5001','old','Old')").await;
        let listing=Listing{provider:"openai".into(),endpoint:endpoint.into(),key:zeroize::Zeroizing::new(String::new())};
        let mut directory=Directory{models:vec!["new".into()],names:[("new".into(),"New".into())].into(),has_more:true};
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.save_model_names(&listing,&DirectoryNames::prepare(&directory).unwrap()).await.unwrap();
        let view=tx.model_book(None).await.unwrap().0[0].public_view();
        assert_eq!(view["names"],json!({"new":"New","old":"Old"}));
        tx.commit().await.unwrap();
        directory.has_more=false;
        directory.models=(0..10000).map(|n|n.to_string()).collect();
        directory.names=directory.models.iter().map(|s|(s.clone(),format!("Name{s}"))).collect();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.save_model_names(&listing,&DirectoryNames::prepare(&directory).unwrap()).await.unwrap();
        tx.commit().await.unwrap();
        let view=store.read(&ctx).await.unwrap().model_book(None).await.unwrap().0[0].public_view();
        assert_eq!(view["names"].as_object().unwrap().len(),10000);
        assert_eq!(view["names"]["9999"],"Name9999");
        assert!(view["names"].get("old").is_none());
    }).await;
}

#[tokio::test]
async fn read_only_model_requests_do_not_claim_the_writer() {
    isolated(|db|async move{
        let (state,ctx,fence)=fixture(&db).await;
        let links=Arc::new(Adapters::default());
        let mut models=Models::new(Arc::new(WorkspaceCipher::from_root(&[42;32],None).unwrap()),links.clone(),false);
        models.disabled=false;
        let store=state.store().unwrap();
        let call=call();
        let req=Request{store,ctx:&ctx,authority:Authority::Deferred(&call,Default::default()),models:&models};
        let config=json!({"provider":"openai","endpoint":"https://api.example.com","model":"m"});
        db.seed(store,&ctx,&fence,&format!("INSERT INTO app.model_catalog(wid,updated_at,providers) VALUES(app.current_wid(),{},'{{}}')",now())).await;
        req.run(Action::Limits,&config).await.unwrap();
        assert_eq!(req.run(Action::Refresh,&config).await.unwrap()["refresh"],"fresh");
        assert!(matches!(req.run(Action::Retired,&config).await,Err(CoreError::Legacy{status:410,..})));
        links.denied.store(true,Ordering::SeqCst);
        assert!(matches!(req.run(Action::Refresh,&config).await,Err(CoreError::Forbidden)));
        assert!(matches!(req.authority,Authority::Deferred(_,ref cell) if !cell.initialized()));
        assert_eq!(links.writes.load(Ordering::Relaxed),0);
    }).await;
}
