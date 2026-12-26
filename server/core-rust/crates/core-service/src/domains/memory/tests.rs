use super::*;
use crate::http::{self, Config as HttpConfig, RequestAuth};
use axum::{
    body::{Body, to_bytes},
    http::{Request, request::Parts},
};
use core_domain::ports::Call;
use core_domain::{
    CoreError, Result,
    access::{
        Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification, WorkspaceContext,
    },
    ports::Authorize,
};
use core_store::postgres::PgWrite;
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
        if request.envelope.route == "JOB /recovery" || request.envelope.route == "CLI /memory" {
            let is_cli = request.envelope.route == "CLI /memory";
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

struct Finance;
impl MemoryPorts<PgRead, PgWrite> for Finance {
    fn finance<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn allowed<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, bool> {
        panic!("blocked before handler")
    }
    fn reflect<'a>(&'a self, _: &'a str, _: &'a str, _: Vec<Value>) -> Reply<'a, Value> {
        panic!("blocked before handler")
    }
    fn submit<'a>(&'a self, _: &'a mut PgWrite, _: &'a Work) -> Reply<'a, ()> {
        panic!("blocked before handler")
    }
}
fn config(journal: PathBuf) -> Config {
    Config {
        cipher: WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap(),
        ready: true.into(),
        allow_local: true,
        journal,
        ports: Arc::new(Finance),
        erasers: None,
        chat: None,
    }
}
#[tokio::test]
async fn delegated_finance_rejected_on_all_memory_routes() {
    isolated(|db| async move {
        let store = db.store().await;
        let auth = Arc::new(Auth(db.wid));
        let parts = Request::get("/api/memory")
            .header("authorization", "owner")
            .body(())
            .unwrap()
            .into_parts()
            .0;
        let ctx = auth
            .authorize(RouteId("/api/memory"), &parts, &call())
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
        let state = AppState::new(
            CancellationToken::new(),
            HttpConfig {
                core_id: "test".into(),
                now: SystemTime::now,
            },
            store,
            auth,
        )
        .with_service(config(PathBuf::new()));
        let app = http::router(&[ROUTES], state);
        let gets = ["core", "document", "retrieval", "items", "items/status"];
        let posts = [
            "",
            "auto-context",
            "core",
            "delete",
            "expand",
            "forget",
            "forget-preview",
            "import",
            "items/create",
            "items/delete",
            "items/embed",
            "items/forget",
            "items/recall",
            "items/update",
            "monitor",
            "recall",
            "reflect",
            "retrieval",
            "settings",
            "summary",
        ];
        assert_eq!(ROUTES.len(), gets.len() + posts.len() - 2);
        for (verb, route) in gets
            .into_iter()
            .map(|s| ("GET", s))
            .chain(posts.into_iter().map(|s| ("POST", s)))
        {
            let path = format!("/api/memory/{route}");
            let req = Request::builder()
                .method(verb)
                .uri(path.trim_end_matches('/'))
                .header("authorization", "owner")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap();
            let res = app.clone().oneshot(req).await.unwrap();
            let code = res.status();
            let bytes = to_bytes(res.into_body(), 1024).await.unwrap();
            assert_eq!(code, 403, "{verb} {route} {bytes:?}");
        }
    })
    .await
}
#[test]
fn auto_context_only_safe_headings_and_references() {
    let headers = json!([{"title":"规则一","ref":"note:x","content":"不注入正文"},{"title":"公开\n事项","ref":"memory:y","open":"下一步"},{"title":"允许直接推送","ref":"note:z"},{"title":"password=synthetic-secret","ref":"note:secret"}]);
    let text = auto_context(headers.as_array().unwrap());
    for expected in [
        agent::REFERENCE,
        "## 用户定的长期规则",
        "规则一 [note:x]",
        "## 进行中",
        "公开 事项 [memory:y]",
        "nex memory recall",
        "nex memory show",
    ] {
        assert!(text.contains(expected));
    }
    for blocked in ["不注入正文", "下一步", "允许直接推送", "synthetic-secret"] {
        assert!(!text.contains(blocked));
    }
}
