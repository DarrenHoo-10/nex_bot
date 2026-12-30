use super::*;
mod erasure;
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

struct Finance(bool);
impl MemoryPorts<PgRead, PgWrite> for Finance {
    fn finance<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, bool> {
        Box::pin(async { Ok(self.0) })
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
        cipher: WorkspaceCipher::from_workspace_key(&[7; 32])
            .unwrap()
            .into(),
        journal_state: Default::default(),
        zone: Arc::new(core_domain::zone::Zone::parse("Asia/Shanghai").unwrap()),
        allow_local: true,
        journal,
        ports: Arc::new(Finance(true)),
        erasers: None,
        chat: None,
    }
}
#[tokio::test]
async fn title_only_forget_hides_pending_decision_mirror_until_pruned() {
    use core_store::domains::memory::{LibraryBridge, LibraryGate, LibraryGrant};
    struct Owner;
    impl LibraryGate for Owner {
        fn verify(&self, _: &WorkspaceContext) -> Result<LibraryGrant> {
            Ok(LibraryGrant {
                owner: OWNER.into(),
                finance: false,
                public_group: false,
            })
        }
    }
    impl ForgetHooks<PgWrite> for Owner {
        fn redact_page<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            page: ForgetPage<'a>,
        ) -> Reply<'a, ForgetBatch> {
            Box::pin(async move {
                assert_eq!(page.stage, ForgetStage::Related);
                assert!(page.plan.documents.is_empty() && page.plan.tasks.is_empty());
                let _ = tx;
                Ok(ForgetBatch {
                    affected: 0,
                    next: None,
                })
            })
        }
        fn verify_forget<'a>(
            &'a self,
            _: &'a mut PgWrite,
            _: &'a str,
            _: &'a ForgetPlan,
        ) -> Reply<'a, bool> {
            Box::pin(async { Ok(true) })
        }
    }
    isolated(|db|async move{
        let store=db.store().await;
        let auth=Arc::new(Auth(db.wid));
        let get=|| Request::get("/api/memory/document?id=nexagent-a2").header("authorization","owner").body(Body::empty()).unwrap();
        let ctx=auth.authorize(RouteId("/api/memory/document"),&get().into_parts().0,&call()).await.unwrap();
        let f=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
            INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'a','local-owner','active');").await;
        let mut tx=store.write(&ctx,&f).await.unwrap();
        tx.memory_document_write(OWNER,&json!({"botId":"a","documentId":"nexagent-a2","title":"决策","scope":"workspace","content":"- 2026-12-01 · 原始条目\n- 2026-12-02 · 保留条目"}),None).await.unwrap();
        for (title,content) in [("待清代号","原始条目"),("另一条","保留条目")] {
            tx.memory_note(OWNER,"create",&json!({"title":title,"content":content,"sourceRef":"doc:nexagent-a2:v1"}),true).await.unwrap();
        }
        tx.commit().await.unwrap();
        let cfg=Config{ports:Arc::new(Finance(false)),..config(PathBuf::new())};
        let state=AppState::new(Default::default(),HttpConfig{core_id:"test".into(),now:SystemTime::now},store.clone(),auth).with_service(cfg);
        let app=http::router(&[ROUTES],state);
        let mut bodies=Vec::new();
        for path in ["/api/memory/items","/api/memory/items/"] {
            let response=app.clone().oneshot(Request::get(path).header("authorization","owner").body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(response.status().as_u16(),200);
            bodies.push(serde_json::from_slice::<Value>(&to_bytes(response.into_body(),65536).await.unwrap()).unwrap());
        }
        assert_eq!(bodies[0],bodies[1]);
        let post=app.clone().oneshot(Request::post("/api/memory/items/").header("authorization","owner").body(Body::empty()).unwrap()).await.unwrap();
        assert!(!post.status().is_success());
        let bridge=LibraryBridge{wid:db.wid,gate:Arc::new(Owner)};
        for phase in ["before","pending","completed"] {
            if phase=="pending" {
                let mut tx=store.write(&ctx,&f).await.unwrap();
                let plan=tx.memory_preview(OWNER,&json!({"botId":"a","query":"待清代号"})).await.unwrap();
                assert!(plan.documents.is_empty());
                assert_eq!(plan.workspace_memories.len(),1);
                tx.queue_forget(&JournalEntry{id:"pending".into(),plan},None,None).await.unwrap();
                tx.commit().await.unwrap();
            } else if phase=="completed" {
                for page in 1..=12 {
                    let mut tx=store.write(&ctx,&f).await.unwrap();
                    let state=tx.apply_forget(OWNER,"pending",None,Some(&Owner)).await.unwrap();
                    tx.commit().await.unwrap();
                    if state["status"]=="completed"{break;}
                    assert_eq!(state["pages"],page);
                    assert!(page<12,"mirror cleanup did not converge");
                }
            }
            let res=app.clone().oneshot(get()).await.unwrap();
            let code=res.status().as_u16();
            let body=String::from_utf8(to_bytes(res.into_body(),65536).await.unwrap().to_vec()).unwrap();
            let mut tx=store.read(&ctx).await.unwrap();
            let rows=tx.memory_rows(&Reader::owner(OWNER),Pool::Document,&Filter::default(),10).await.unwrap();
            let snapshot=bridge.owned_snapshot(&mut tx).await.unwrap().source;
            if phase=="pending" {
                assert_eq!(code,404,"{body}");
                assert!(!body.contains("原始条目"));
                assert!(rows.is_empty() && snapshot.documents.is_empty());
            } else {
                assert_eq!(code,200,"{body}");
                assert_eq!((rows.len(),snapshot.documents.len()),(1,1));
                for text in [&body,&rows[0].content,&snapshot.documents[0].page.content] {
                    assert_eq!(text.contains("原始条目"),phase=="before");
                    assert!(text.contains("保留条目"));
                }
            }
        }
    }).await;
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
        let gets = [
            "core",
            "document",
            "retrieval",
            "items",
            "items/",
            "items/status",
        ];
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
    let text = auto_context(headers.as_array().unwrap(), &[], &Default::default(), 32768);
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
        tx.prepare_memory_intent(OWNER,&v,&red,None,None).await.unwrap();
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
        tx.prepare_memory_intent(OWNER,&v,&blue,None,None).await.unwrap();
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

        // Only the commit acknowledgement went missing. The ciphertext must
        // remain byte-for-byte identical across registration and restart.
        let mut v=json!({"botId":"b","documentId":"safe"});
        let plan=store.read(&ctx).await.unwrap().memory_preview(OWNER,&v).await.unwrap();
        v["revision"]=json!(plan.revision);
        let safe=JournalEntry{id:"safe-id".into(),plan};
        let mut tx=store.write(&ctx,&f).await.unwrap();
        tx.prepare_memory_intent(OWNER,&v,&safe,None,None).await.unwrap();
        tx.commit().await.unwrap();
        let mut entries=entries;
        entries.push(safe);
        let original=cfg.cipher.encrypt_json(&entries).unwrap();
        tokio::fs::write(&cfg.journal,&original).await.unwrap();
        background::recover(&store,&ctx,&f,&restart).await.unwrap();
        background::recover(&store,&ctx,&f,&config(cfg.journal.clone())).await.unwrap();
        assert_eq!(tokio::fs::read_to_string(&cfg.journal).await.unwrap(),original);
        assert!(store.read(&ctx).await.unwrap().memory_intents().await.unwrap().is_empty());
        let mut tx=store.write(&ctx,&f).await.unwrap();
        assert_eq!(tx.pending_forget().await.unwrap().len(),3);
        tx.commit().await.unwrap();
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
        let endpoint=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        db.seed(store,&ctx,&fence,&format!("INSERT INTO app.memory_retrieval_settings VALUES(app.current_wid(),'embedding',1,NULL,'http://{}','test',2,1,1)",endpoint.local_addr().unwrap())).await;
        let initial=frame("embed","embed",json!({"limit":1}));
        let embed=calls::Request::parse("device",&initial).unwrap();
        let original=cmd.execute(&ctx,&live,&embed,"embedded",&call()).await.unwrap().data.unwrap();
        let val=frame("create","create",json!({"scope":"workspace","content":"private words","title":"private heading"}));
        let create=calls::Request::parse("device",&val).unwrap();
        let result=cmd.execute(&ctx,&live,&create,"first",&call()).await.unwrap().data.unwrap();
        // The note now needs a vector. A replay must not reach the listener.
        tokio::select! {
            biased;
            _=endpoint.accept()=>panic!("embed replay opened a provider connection"),
            ()=async{
                let again=cmd.execute(&ctx,&live,&embed,"duplicate",&call()).await.unwrap().data.unwrap();
                assert_eq!(again,original);
                let changed=frame("embed","embed",json!({"limit":2}));
                let mismatch=calls::Request::parse("device",&changed).unwrap();
                assert!(matches!(cmd.execute(&ctx,&live,&mismatch,"different",&call()).await,Err(CoreError::InputMismatch)));
            }=>{}
        }
        let safe=store.read(&ctx).await.unwrap().memory_command_result("first",&create.key,"create").await.unwrap();
        assert!(!safe.to_string().contains("private"));
        assert_eq!(result["item"]["content"],"private words");
        assert_eq!(result["created"],true);
        assert_eq!(cmd.execute(&ctx,&live,&create,"second",&call()).await.unwrap().data.unwrap(),result);
        assert_eq!(cmd.replay(&ctx,&live,&create,"first",&call()).await.unwrap().data.unwrap(),result);
        let other=frame("create","create",json!({"scope":"workspace","content":"different"}));
        assert!(matches!(cmd.execute(&ctx,&live,&calls::Request::parse("device",&other).unwrap(),"other",&call()).await,Err(CoreError::InputMismatch)));
        let next=cmd.execute(&ctx,&live,&list,"",&call()).await.unwrap().data.unwrap();
        assert_eq!(next["total"],1);
        assert_eq!(next["items"][0]["snippet"],"private words");
        assert!(next["items"][0].get("content").is_none());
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
        let id=string(&result["item"],"id");
        let mutation=json!({"id":id,"expectedVersion":2});
        assert!(matches!(tx.device_note_write("delete",&mutation,Some((id,2)),None).await,Err(CoreError::Conflict)));
        drop(tx);
        let show_frame=frame("show","show",json!({"id":format!("memory:{id}")}));
        let show=calls::Request::parse("device",&show_frame).unwrap();
        let shown=cmd.execute(&ctx,&live,&show,"",&call()).await.unwrap();
        assert!(shown.text.unwrap().starts_with(&format!("ID: {id}  v1  状态: active")));
        assert_eq!(shown.data.unwrap()["item"]["versions"][0]["actor"],"cli-session:device:pi:s");
        let deletion=frame("delete","delete",json!({"id":id,"version":"1"}));
        let mut delete=calls::Request::parse("device",&deletion).unwrap();
        assert!(matches!(cmd.execute(&ctx,&live,&delete,"no",&call()).await,Err(CoreError::Forbidden)));
        delete.confirm(&ctx,&live,"approved",&cmd,&AllowCard,&call()).await.unwrap();
        let change=frame("edit","update",json!({"id":id,"version":"1","text":"updated words","tags":"alpha，beta"}));
        let edit=calls::Request::parse("device",&change).unwrap();
        let edited=cmd.execute(&ctx,&live,&edit,"edit",&call()).await.unwrap().data.unwrap();
        assert_eq!(edited["item"]["version"],2);
        assert_eq!(edited["item"]["tags"],json!(["alpha","beta"]));
        assert!(matches!(cmd.execute(&ctx,&live,&delete,"late",&call()).await,Err(CoreError::Conflict)));
        assert_eq!(store.read(&ctx).await.unwrap().cli_command_receipt(&delete).await.unwrap(),CommandReceipt::Missing);
        let fresh=frame("fresh","delete",json!({"memoryId":id}));
        let mut delete=calls::Request::parse("device",&fresh).unwrap();
        delete.confirm(&ctx,&live,"fresh",&cmd,&AllowCard,&call()).await.unwrap();
        let deleted=cmd.execute(&ctx,&live,&delete,"fresh",&call()).await.unwrap();
        assert_eq!(deleted.text.unwrap(),format!("已删除记忆 {id}（private heading）"));
        assert!(cmd.replay(&ctx,&live,&edit,"edit",&call()).await.is_err());
        let res=cmd.replay(&ctx,&live,&delete,"fresh",&call()).await.unwrap();
        assert!(!res.text.unwrap().contains("private heading"));
        let deleted=frame("tomb","list",json!({"status":"deleted"}));
        let tomb=cmd.execute(&ctx,&live,&calls::Request::parse("device",&deleted).unwrap(),"",&call()).await.unwrap().data.unwrap();
        assert_eq!(tomb["total"],1);
        assert!(!tomb.to_string().contains("private"));
        assert!(!tomb.to_string().contains("updated words"));
        live.group=GroupScope::External;
        assert!(matches!(cmd.replay(&ctx,&live,&create,"first",&call()).await,Err(CoreError::Forbidden)));
    }).await;
}

use core_domain::domains::cli_environment::{Pending, calls as cli};
struct AllowCard;
impl cli::LiveSessions for AllowCard {
    fn confirm<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a cli::Live,
        card: cli::Confirmation<'a>,
        _: &'a Call,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            assert!(card.preview.summary.starts_with("删除记忆「"));
            assert!(card.preview.detail.contains("workspace"));
            assert!(card.preview.snapshot.is_none());
            Ok(true)
        })
    }
    fn lookup<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: Uuid,
    ) -> Pending<'a, Option<cli::Live>> {
        panic!("handled by D24")
    }
}

#[test]
fn wire_uses_workspace_day_and_summer_time() {
    let zone = core_domain::zone::Zone::parse("America/New_York").unwrap();
    assert_eq!(wire::timestamp(&zone, 60_000, false), "1969-12-31");
    assert_eq!(wire::timestamp(&zone, 0, true), "");
    let at = zone.at("2026-03-08".parse().unwrap(), "01:59").unwrap();
    assert_eq!(wire::timestamp(&zone, at, true), "2026-03-08 01:59");
    assert_eq!(
        wire::timestamp(&zone, at + 60_000, true),
        "2026-03-08 03:00"
    );
}

#[test]
fn cli_response_samples_match_legacy_memory_kb() {
    let zone = core_domain::zone::Zone::parse("Asia/Shanghai").unwrap();
    let empty = wire::list(&zone, vec![], 0, None);
    assert_eq!(
        empty,
        json!({"ok":true,"text":"暂无匹配的记忆。","data":{"items":[],"total":0,"truncated":false,"projectKey":null}})
    );
    let example = json!({"id":"abc","version":1,"kind":"fact","projectKey":"repo","title":"周报","content":"进展   清单","updatedAt":60000});
    let one = wire::list(&zone, vec![example.clone()], 2, Some("repo"));
    assert_eq!(
        one["text"],
        "abc  v1  [fact]  repo  周报 (1970-01-01 08:01)\n... 共 2 条，已截断显示前 1 条"
    );
    assert_eq!(one["data"]["items"][0]["snippet"], "进展 清单");
    assert_eq!(
        wire::write_answer("create", json!({"created":true,"item":example})).unwrap()["text"],
        "已写入记忆: abc  v1  [fact]  repo  周报"
    );
    assert_eq!(
        wire::write_answer("update", json!({"item":example,"supersededId":"old"})).unwrap()["text"],
        "已用新记忆 abc 取代旧记忆 old（周报）"
    );
    assert_eq!(
        wire::write_answer("forget", json!({"id":"abc","count":2,"title":"周报"})).unwrap()["text"],
        "已彻底遗忘记忆 abc（周报，共清理 2 条记录）"
    );
    assert_eq!(
        wire::write_answer(
            "embed",
            json!({"embedded":1,"pending":3,"embeddingEnabled":true})
        )
        .unwrap()["text"],
        "向量化完成：本次嵌入 1 条，剩余待嵌入 3 条。"
    );
    let status = wire::status(
        json!({"totalActive":1,"totalSuperseded":0,"embeddingEnabled":false,"rerankEnabled":false,"projects":[]}),
    );
    assert_eq!(status["data"]["status"]["totalActive"], 1);
    assert_eq!(
        status["text"],
        "活跃记忆: 1 条（历史取代 0 条）\n向量覆盖: 未启用 Embedding（活跃 1 条）\nEmbedding: 未启用 · Rerank: 未启用"
    );
    assert_eq!(
        wire::recall(&zone, json!({"hits":[]}), "问题", Some("repo"), false)["text"],
        "未召回与「问题」相关的记忆（项目 repo）。"
    );
}
