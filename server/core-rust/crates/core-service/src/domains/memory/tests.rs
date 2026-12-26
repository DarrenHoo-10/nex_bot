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
        journal_state: Default::default(),
        local_day: Arc::new(|_| Err(CoreError::MissingService)),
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

#[tokio::test]
async fn journal_io_failure_and_concurrent_replay_are_source_scoped() {
    isolated(|db|async move{
        let store=db.store().await;
        let auth=Auth(db.wid);
        let parts=Request::get("/api/memory").header("authorization","owner").body(()).unwrap().into_parts().0;
        let ctx=auth.authorize(RouteId("/api/memory"),&parts,&call()).await.unwrap();
        let f=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
            INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');
            INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at)
            SELECT app.current_wid(),k,'personal','local-owner','workspace',k,k,repeat('a',64),'{}','active',1,1 FROM unnest(ARRAY['red','blue','safe']) k;
            INSERT INTO app.memory_content SELECT wid,id,title FROM app.memory_documents;").await;
        let folder=std::env::temp_dir().join(format!("d27-{}",Uuid::new_v4()));
        let cfg=config(folder.join("forget-journal.json"));
        let mut v=json!({"botId":"b","documentId":"red"});
        let plan=store.read(&ctx).await.unwrap().memory_preview(OWNER,&v).await.unwrap();
        v["revision"]=json!(plan.revision);
        assert!(background::forget(&store,&ctx,&f,&cfg,&v).await.is_err());
        let visible=||async{
            store.read(&ctx).await.unwrap().memory_rows(&Reader::owner(OWNER),Pool::Document,&Filter::default(),10).await.unwrap().into_iter().map(|r|r.id).collect::<Vec<_>>()
        };
        assert_eq!(visible().await.len(),3);
        tokio::fs::create_dir(&folder).await.unwrap();
        tokio::fs::write(&cfg.journal,"corrupt").await.unwrap();
        assert!(background::forget(&store,&ctx,&f,&cfg,&v).await.is_err());
        assert_eq!(visible().await.len(),3);
        let lock=cfg.journal_state.publisher.clone().lock_owned().await;
        let red=JournalEntry{id:"red-id".into(),plan};
        let mut tx=store.write(&ctx,&f).await.unwrap();
        tx.prepare_memory_intent(OWNER,&v,&red).await.unwrap();
        tx.commit().await.unwrap();
        background::recover(&store,&ctx,&f,&cfg).await.unwrap();
        assert_eq!(visible().await,["blue","safe"]);
        drop(lock);
        assert!(background::recover(&store,&ctx,&f,&cfg).await.is_err());
        assert_eq!(visible().await,["blue","safe"]);
        let mut v=json!({"botId":"b","documentId":"blue"});
        let plan=store.read(&ctx).await.unwrap().memory_preview(OWNER,&v).await.unwrap();
        v["revision"]=json!(plan.revision);
        let blue=JournalEntry{id:"blue-id".into(),plan};
        let mut tx=store.write(&ctx,&f).await.unwrap();
        tx.prepare_memory_intent(OWNER,&v,&blue).await.unwrap();
        assert!(tx.pending_forget().await.unwrap().is_empty());
        tx.commit().await.unwrap();
        assert_eq!(visible().await,["safe"]);
        // Simulate loss of the response after the first rename. The second
        // plan was prepared but not on disk yet.
        tokio::fs::write(&cfg.journal,cfg.cipher.encrypt_json(&vec![red]).unwrap()).await.unwrap();
        let restart=config(cfg.journal.clone());
        background::recover(&store,&ctx,&f,&restart).await.unwrap();
        assert_eq!(visible().await,["safe"]);
        assert!(store.read(&ctx).await.unwrap().memory_intents().await.unwrap().is_empty());
        let mut tx=store.write(&ctx,&f).await.unwrap();
        assert_eq!(tx.pending_forget().await.unwrap().len(),2);
        tx.commit().await.unwrap();
        let entries:Journal=restart.cipher.decrypt_json(&tokio::fs::read_to_string(&restart.journal).await.unwrap()).unwrap();
        assert_eq!(entries.len(),2);
        tokio::fs::remove_file(&cfg.journal).await.unwrap();
        tokio::fs::remove_dir(folder).await.unwrap();
    }).await;
}

#[tokio::test]
async fn device_writes_and_safe_receipts_commit_together_and_reads_are_fresh() {
    use core_domain::domains::cli_environment::calls::{self, Commands, GroupScope, Live};
    use core_store::domains::cli_environment::CommandReceipt;
    isolated(|db| async move {
        let store=db.store().await;
        let auth=Arc::new(Auth(db.wid));
        let raw=serde_json::to_vec(&RouteEnvelope {
            version:ROUTE_VERSION,wid:db.wid,target:Target::Workspace,route:"CLI /memory".into(),
            session_id:None,session_version:None,cut_epoch:1,request_id:Uuid::new_v4(),deadline:i64::MAX,nonce:"fixture".into(),
        }).unwrap();
        let ctx=auth.check(SignedEnvelope{raw:&raw,signature:b"fixture"},"CLI",RouteId("/memory"),&call()).await.unwrap();
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
         INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active')").await;
        let cmd=MemoryCommands(AppState::new(Default::default(),HttpConfig{core_id:"test".into(),now:SystemTime::now},store,auth).with_service(config(PathBuf::new())));
        let store=cmd.0.store().unwrap();
        let mut live=Live{group:GroupScope::Personal,key:"device:pi:s".into(),socket:Uuid::new_v4(),generation:Uuid::new_v4(),stopped:false,live_in:"nexbot".into(),via:"rpc".into(),started_or_continued:true,project:None};
        let frame=|id:&str,name:&str,args:Value|json!({"type":"cli.memory.call","callId":id,"command":name,"ref":"pi:s","args":args});
        let val=frame("list","list",json!({}));
        let list=calls::Request::parse("device",&val).unwrap();
        let first=cmd.execute(&ctx,&live,&list,"",&call()).await.unwrap().data.unwrap();
        assert_eq!(first["total"],0);
        let val=frame("create","create",json!({"scope":"workspace","content":"private words","title":"private heading"}));
        let create=calls::Request::parse("device",&val).unwrap();
        let result=cmd.execute(&ctx,&live,&create,"first",&call()).await.unwrap().data.unwrap();
        assert!(!result.to_string().contains("private"));
        assert_eq!(result["created"],true);
        assert_eq!(cmd.execute(&ctx,&live,&create,"second",&call()).await.unwrap().data.unwrap(),result);
        assert_eq!(cmd.replay(&ctx,&live,&create,"first",&call()).await.unwrap().data.unwrap(),result);
        let other=frame("create","create",json!({"scope":"workspace","content":"different"}));
        assert!(matches!(cmd.execute(&ctx,&live,&calls::Request::parse("device",&other).unwrap(),"other",&call()).await,Err(CoreError::InputMismatch)));
        let next=cmd.execute(&ctx,&live,&list,"",&call()).await.unwrap().data.unwrap();
        assert_eq!(next["total"],1);
        assert_eq!(next["items"][0]["content"],"private words");
        let invalid=frame("bad","create",json!({"scope":"workspace","content":""}));
        let bad=calls::Request::parse("device",&invalid).unwrap();
        assert!(cmd.execute(&ctx,&live,&bad,"bad",&call()).await.is_err());
        let mut read=store.read(&ctx).await.unwrap();
        assert_eq!(read.cli_command_receipt(&bad).await.unwrap(),CommandReceipt::Missing);
        assert_eq!(read.cli_command_receipt(&create).await.unwrap(),CommandReceipt::Committed("first".into()));
        drop(read);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(matches!(tx.save_memory_settings(OWNER,&json!({"enabled":false})).await,Err(CoreError::Forbidden)));
        assert!(matches!(tx.invalidate_document(OWNER,"doc",true).await,Err(CoreError::Forbidden)));
        assert!(matches!(tx.memory_preview(OWNER,&json!({})).await,Err(CoreError::Forbidden)));
        let id=string(&result,"id");
        let mutation=json!({"id":id,"expectedVersion":2});
        assert!(matches!(tx.device_note_write("delete",&mutation,Some((id,2)),None).await,Err(CoreError::Conflict)));
        drop(tx);
        live.group=GroupScope::External;
        assert!(matches!(cmd.replay(&ctx,&live,&create,"first",&call()).await,Err(CoreError::Forbidden)));
    }).await;
}
