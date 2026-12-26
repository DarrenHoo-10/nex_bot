use super::*;
use crate::{
    domains::identity::{
        Backend, Bindings, Endpoint, Network, ProtectionLog, ProviderClient, job_context,
    },
    http,
};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::Request,
};
use core_domain::domains::identity::{
    DeviceSnapshot, Devices, IdentityChanges, Key, LegacyAccounts, LegacyGrant, Pending, Vault,
};
use core_store::postgres::fixture::{call, isolated};
use core_wire::domains::identity::{Client, Login, Upstream};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

struct Dependencies;
impl Devices for Dependencies {
    fn list<'a>(&'a self, _: &'a [Client], _: &'a str, _: &'a Call) -> Pending<'a, Value> {
        Box::pin(async { Ok(json!([])) })
    }
    fn login<'a>(&'a self, _: Option<&'a str>, _: &'a Call) -> Pending<'a, DeviceSnapshot> {
        Box::pin(async {
            Ok(DeviceSnapshot {
                online: Default::default(),
                name: None,
            })
        })
    }
}
impl LegacyAccounts for Dependencies {
    fn prepare_refresh<'a>(
        &'a self,
        _: Uuid,
        _: &'a Session,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, Login> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn confirm_refresh<'a>(
        &'a self,
        _: Uuid,
        _: &'a Session,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn logout<'a>(&'a self, _: Uuid, _: &'a Session, _: &'a Call) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn quarantine<'a>(&'a self, _: Uuid, _: Uuid, _: bool, _: &'a Call) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn enroll<'a>(&'a self, _: Uuid, _: &'a str, _: &'a str, _: &'a Call) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn accept<'a>(&'a self, _: LegacyGrant<'a>, _: &'a Call) -> Pending<'a, Login> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn prepare_revoke<'a>(
        &'a self,
        _: Uuid,
        _: &'a Session,
        _: &'a str,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn prepare_delete<'a>(
        &'a self,
        _: Uuid,
        _: Uuid,
        _: &'a Session,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, Upstream> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}
impl IdentityChanges for Dependencies {
    fn deliver<'a>(
        &'a self,
        _: &'a core_domain::domains::identity::Change,
        _: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}
struct Target(Uuid);
impl Transfer for Target {
    fn accept<'a>(&'a self, wid: Uuid, session: &'a str, grant: &'a Value) -> Reply<'a, String> {
        Box::pin(async move {
            assert_eq!(wid, self.0);
            assert!(Uuid::parse_str(session).is_ok());
            assert_eq!(grant["subject"], "u");
            assert!(grant.get("extra").is_none());
            Ok("b".into())
        })
    }
    fn legacy<'a>(&'a self, _: Uuid, _: &'a str, _: &'a Value) -> Reply<'a, Value> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn verify<'a>(
        &'a self,
        wid: Uuid,
        _: &'a Session,
        issuer: &'a str,
        subject: &'a str,
    ) -> Reply<'a, String> {
        Box::pin(async move {
            assert_eq!((wid, issuer, subject), (self.0, "iss", "u"));
            Ok("b".into())
        })
    }
}
#[tokio::test]
async fn edge_redeems_once_and_routes_only_the_finance_bot() {
    isolated(|db|async move{
        let dir=std::env::temp_dir().join(format!("d21-{}",Uuid::new_v4()));
        let mut builder=std::fs::DirBuilder::new();
        #[cfg(unix)]{
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir).unwrap();
        let primary=sqlx::query_scalar("SELECT wid FROM control.workspace WHERE legacy_key='two'").fetch_one(&db.admin).await.unwrap();
        let store=db.edge_store().await;
        let ctx=job_context(db.wid,1,&call()).await.unwrap();
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO control.users VALUES(app.current_wid(),'local-owner','owner','active',1,1,NULL,NULL);
        INSERT INTO control.workspaces VALUES(app.current_wid(),'personal','old-core',1,'local-owner','test','active',1,1);
        INSERT INTO control.memberships VALUES(app.current_wid(),'personal','local-owner','active',1,1);
        INSERT INTO control.external_identities VALUES(app.current_wid(),'ext','local-owner','native-v1','iss','u','active',1,NULL);
        INSERT INTO control.identity_provider VALUES(app.current_wid(),1,'nex-user','iss','Test','ext',TRUE,1);").await;
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr=listener.local_addr().unwrap();
        let server=tokio::spawn(async move{
            let fake=Router::new().route("/api/v1/finance/session-exchanges/redeem",post(|Json(req):Json<Value>|async move{
                assert_eq!(req,json!({"code":"code","coreId":"core"}));
                Json(json!({"issuer":"iss","subject":"u","instanceId":"i","coreId":"core","delegationId":"g","expiresAt":now()+60000,"delegationToken":"grant","refreshToken":"refresh","extra":"private"}))
            }));
            axum::serve(listener,fake).await.unwrap();
        });
        let key=|n|Key::new(&[n;32]).unwrap();
        let backend=|n|Backend::new(Endpoint::Loopback(addr),key(n),1).unwrap();
        let network=Network::new(primary,1,Default::default(),backend(1),backend(2),key(3),&[]).unwrap();
        let bindings=Bindings{events:Arc::new(Dependencies),devices:Arc::new(Dependencies),legacy:Arc::new(Dependencies),protection:ProtectionLog::open(&dir,db.cut).unwrap(),index_key:key(4)};
        let gateway=Arc::new(Gateway::new(store,ctx,network,ProviderClient::new(None).unwrap(),Vault::new(&[7;32],None).unwrap(),("core","https://example.org"),bindings).unwrap());
        let stock=Stock::new(&format!("http://{addr}"),"x".repeat(32),"i".into(),"core".into(),None).unwrap();
        let (state,_)=gateway.clone().install(CancellationToken::new());
        let state=state.with_service(FinanceEdge{primary,stock,transfer:Arc::new(Target(primary))});
        let api=state.service::<FinanceEdge>().unwrap();
        let router=http::router(&[ROUTES],state);
        let req=||Request::post("/api/finance/exchange").header("content-type","application/json").header("authorization",format!("Bearer {}","x".repeat(32)));
        let payload=||Body::from(r#"{"instanceId":"i","code":"code"}"#);
        let response=router.clone().oneshot(req().header("origin","https://example.org").body(payload()).unwrap()).await.unwrap();
        assert_eq!(response.status(),403);
        let response=router.clone().oneshot(req().body(payload()).unwrap()).await.unwrap();
        assert_eq!(response.status(),200);
        let v:Value=serde_json::from_slice(&to_bytes(response.into_body(),2048).await.unwrap()).unwrap();
        assert_eq!(v["botId"],"b");
        assert_eq!(v.as_object().unwrap().len(),3);
        let token=s(&v["token"]);
        assert!(token.starts_with("stock_"));
        assert!(api.authorize(&gateway,token,"GET",&"/api/agents/topics?bot=b".parse().unwrap(),&Value::Null).await.is_ok());
        for route in ["/api/agents/topics?bot=other","/api/devices/phone","/api/wecom","/api/finance/channel"]{
            assert!(matches!(api.authorize(&gateway,token,"GET",&route.parse().unwrap(),&Value::Null).await,Err(CoreError::Identity{status:403,..})))
        }
        let replay=router.oneshot(req().body(payload()).unwrap()).await.unwrap();
        assert!(!replay.status().is_success());
        server.abort();
        drop(gateway);
        std::fs::remove_dir_all(dir).unwrap();
    }).await
}
