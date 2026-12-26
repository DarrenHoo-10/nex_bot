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
    assert!(!String::from_utf8_lossy(&bytes).contains("SYNTHETIC_KEY"));
    (code, serde_json::from_slice(&bytes).unwrap())
}

use core_store::domains::models::{Receipt, Reservation};
use std::sync::atomic::{AtomicBool, Ordering};
struct Adapters(AtomicBool);
impl Links<PgWrite, PgRead> for Adapters {
    fn authorize_read<'a>(
        &'a self,
        tx: &'a mut PgRead,
        _: Option<&'a str>,
    ) -> Pending<'a, Account> {
        Box::pin(async move {
            Ok(Account {
                owner: matches!(tx.context().principal(),Principal::User(id) if id=="owner"),
                network: Network::Local,
            })
        })
    }
    fn authorize<'a>(&'a self, tx: &'a mut PgWrite, _: Option<&'a str>) -> Pending<'a, Account> {
        Box::pin(async move {
            Ok(Account {
                owner: matches!(tx.context().principal(),Principal::User(id) if id=="owner"),
                network: Network::Local,
            })
        })
    }
    fn running<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        Box::pin(async move { Ok(self.0.load(Ordering::Relaxed)) })
    }
    fn reassign<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: Option<&'a str>,
        _: Option<&'a str>,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn changed<'a>(&'a self, _: &'a mut PgWrite, c: Change<'a>) -> Pending<'a, ()> {
        Box::pin(async move {
            if let Some((_, _, data)) = c.audit {
                assert!(!data.to_string().contains("SYNTHETIC_KEY"))
            }
            Ok(())
        })
    }
}
async fn fake() -> (String, tokio::task::JoinHandle<()>) {
    let app=axum::Router::new().route("/v1/models",axum::routing::get(|h:axum::http::HeaderMap,uri:axum::http::Uri|async move{
        assert!(h.get("authorization").is_some_and(|s|s=="Bearer SYNTHETIC_KEY"));
        if uri.query().is_none(){axum::Json(json!({"data":[{"id":"b","display_name":"Beta"}],"has_more":true,"next_cursor":"next"}))}
        else{assert_eq!(uri.query(),Some("cursor=next"));axum::Json(json!({"data":[{"id":"a"},{"id":"b"}]}))}
    })).route("/catalog",axum::routing::get(||async{axum::Json(json!({"openai":{"models":{"a":{"tool_call":true,"modalities":{"input":["text","image"]},"limit":{"context":102400,"output":8192}}}}}))}))
      .route("/bad/models",axum::routing::get(||async{(axum::http::StatusCode::UNAUTHORIZED,"SYNTHETIC_KEY")}))
      .route("/echo/models",axum::routing::get(||async{axum::Json(json!({"data":[{"id":"SYNTHETIC_KEY"}]}))}))
      .route("/images/generations",post(||async{axum::Json(json!({"data":[{"b64_json":"iVBORw0KGgo="}]}))}));
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    (
        url,
        tokio::spawn(async move { axum::serve(socket, app).await.unwrap() }),
    )
}
#[tokio::test]
async fn models_routes_and_recovery() {
    isolated(|db|async move{
    let (endpoint,server)=fake().await;
    let (state,ctx,fence)=fixture(&db).await;
    let links=Arc::new(Adapters(AtomicBool::new(false)));
    let key=Arc::new(WorkspaceCipher::from_root(&[42;32],None).unwrap());
    let mut models=Models::new(key.clone(),links.clone(),false);
    models.disabled=false;
    models.catalog_url=Url::parse(&format!("{endpoint}/catalog")).unwrap();
    let state=state.with_service(models);
    let app=crate::http::router(&[ROUTES],state.clone());
    let store=state.store().unwrap();
    assert_eq!(ROUTES.len(),12);
    for path in ["/api/models/visibility","/api/models/images","/api/models/list","/api/models/limits","/api/connections/save"]{
        assert_eq!(post_json(&app,"member",path,json!({})).await.0,403);
        assert_eq!(post_json(&app,"",path,json!({})).await.0,401);
    }
    let send=|path,data|post_json(&app,"owner",path,data);
    for path in ["/api/image-models/save","/api/image-models/delete"]{assert_eq!(send(path,json!({})).await.0,410)}
    let config=json!({"provider":"openai","endpoint":endpoint,"model":"a","apiKey":"SYNTHETIC_KEY","contextBudget":12000});
    assert_eq!(send("/api/config",config.clone()).await,(200,json!({"ok":true})));
    let list=send("/api/models/list",json!({"connectionId":"default"})).await;
    assert_eq!(list,(200,json!({"models":["a","b"],"names":{"b":"Beta"},"hasMore":false})));
    for path in ["bad","echo"]{
        let (status,err)=send("/api/models/list",json!({"provider":"openai","endpoint":format!("{endpoint}/{path}"),"apiKey":"SYNTHETIC_KEY"})).await;
        assert_eq!(status,400);assert!(err.get("error").is_some());
    }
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
    let img=models.generate(store,&ctx,&fence,"img1",&json!({"prompt":"p"})).await.unwrap();
    assert_eq!(img.mime,"image/png");
    assert!(models.generate(store,&ctx,&fence,"img1",&json!({"prompt":"p"})).await.is_err());
    let other=json!({"provider":"anthropic","name":"Second","endpoint":endpoint,"defaultModel":"other","apiKey":"SYNTHETIC_KEY"});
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
    links.0.store(true,Ordering::Relaxed);
    assert_eq!(send("/api/connections/remove",json!({"id":id,"version":3})).await.0,400);
    links.0.store(false,Ordering::Relaxed);
    assert_eq!(send("/api/connections/remove",json!({"id":id,"version":3})).await.0,200);
    // No D08 fixture is required to verify the zero-usage shape.
    assert!(models.usage(&mut store.read(&ctx).await.unwrap(),true).await.unwrap().is_empty());
    let book=store.read(&ctx).await.unwrap().model_book(None).await.unwrap();
    assert_eq!(book.0.len(),1);
    assert_eq!(book.state()["config"]["configured"],1);
    let view=book.0[0].public_view();
    assert!(!view.to_string().contains("SYNTHETIC_KEY")&&view.get("ciphertext").is_none());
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
            AND status='running' AND owner_boot IS DISTINCT FROM $2 ORDER BY id LIMIT 64 FOR UPDATE")
            .bind(db.wid).bind(fence.owner_boot()).fetch_all(&db.admin).await.unwrap();
        assert!(plan.iter().any(|line| line.contains("assistant_usage_running")), "{plan:?}");
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(tx.recover_model_usage().await.unwrap(),64);
        tx.commit().await.unwrap();
        let run = jobs::Run {
            state: state.clone(), context: ctx, fence, phase: jobs::Phase::Recover, stop: Default::default(),
        };
        (JOBS[0].run)(run).await.unwrap();
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM app.assistant_usage WHERE status='unknown'")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(n,65);
        let states: Vec<String> = sqlx::query_scalar("SELECT state FROM app.outbox ORDER BY effect_key")
            .fetch_all(&db.admin).await.unwrap();
        assert_eq!(states, ["cancelled","unknown"]);
    }).await;
}
