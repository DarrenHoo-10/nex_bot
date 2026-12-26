use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{call, isolated},
};
use core_domain::{
    access::{
        Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification, WorkspaceContext,
    },
    ports::{Authorize, Call},
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
struct Owner(Uuid);
impl GrantVerifier for Owner {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::User("local-owner".into()),
            Default::default(),
            1,
            Some(Session {
                id: "owner".into(),
                version: 1,
            }),
        ))
    }
}
async fn context(wid: Uuid) -> WorkspaceContext {
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: Some("owner".into()),
        session_version: Some(1),
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "test".into(),
    })
    .expect("request");
    Owner(wid)
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            "POST",
            RouteId("/fixture"),
            &call(),
        )
        .await
        .expect("authorized")
}
use core_domain::domains::conversations::{BotModel, Change, Hooks, Pending};
use core_wire::domains::conversations::{Selection, Sent};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Local;
#[allow(unused_variables)]
impl Hooks<PgRead, PgWrite> for Local {
    fn selection<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, Value> {
        Box::pin(async move { Ok(json!({"model":"loopback","botDefault":true})) })
    }
    fn model<'a>(&'a self, tx: &'a mut PgRead, bot: &'a str) -> Pending<'a, Option<BotModel>> {
        Box::pin(async move { Ok(None) })
    }
    fn sync<'a>(&'a self, tx: &'a mut PgRead) -> Pending<'a, Value> {
        Box::pin(async move { Ok(json!({"cursor":tx.cursor().await?.0})) })
    }
    fn references<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        ids: &'a [String],
    ) -> Pending<'a, String> {
        Box::pin(async move { Ok(String::new()) })
    }
    fn change<'a>(&'a self, tx: &'a mut PgWrite, change: Change<'a>) -> Pending<'a, ()> {
        Box::pin(async move { Ok(()) })
    }
    fn destinations<'a>(&'a self, tx: &'a mut PgRead) -> Pending<'a, Vec<Value>> {
        Box::pin(async move { Ok(vec![]) })
    }
    fn episode<'a>(
        &'a self,
        tx: &'a mut PgRead,
        bot: &'a str,
        id: &'a str,
    ) -> Pending<'a, Option<Value>> {
        Box::pin(async move { Ok(None) })
    }
    fn mark_topic<'a>(&'a self, tx: &'a mut PgWrite, conversation: &'a str) -> Pending<'a, bool> {
        Box::pin(async move { Ok(true) })
    }
    fn remove_topic<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        conversation: &'a str,
    ) -> Pending<'a, Value> {
        Box::pin(async move { Ok(json!({"deleted":true})) })
    }
    fn remove_image<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        message: &'a str,
        attachment: &'a str,
    ) -> Pending<'a, Value> {
        Box::pin(async move { Err(CoreError::MissingService) })
    }
    fn group_execution<'a>(&'a self, tx: &'a mut PgRead, conv: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn external<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn external_input<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        content: &'a str,
        client: &'a str,
    ) -> Pending<'a, Sent> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn groups<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        action: &'a str,
        selection: &'a Selection,
    ) -> Pending<'a, Value> {
        Box::pin(async move { Err(CoreError::MissingService) })
    }
    fn copy_files<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        source: &'a str,
        target: &'a str,
        content: &'a str,
    ) -> Pending<'a, String> {
        Box::pin(async move { Ok(content.into()) })
    }
}
impl Assistant<PgRead, PgWrite> for Local {
    fn connected<'a>(&'a self, _: &'a mut PgRead) -> Reply<'a, Option<String>> {
        Box::pin(async { Ok(Some("b".into())) })
    }
    fn ensure<'a>(&'a self, _: &'a mut PgWrite) -> Reply<'a, String> {
        Box::pin(async { Ok("b".into()) })
    }
    fn models<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, Value> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn projection<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, Value> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn summarize<'a>(&'a self, _: &'a str, _: &'a str, _: Value, _: i64) -> Reply<'a, String> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn compact<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Reply<'a, String> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn invalidate<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Reply<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}
struct Sink(AtomicUsize);
impl Reports<PgWrite> for Sink {
    fn stage<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, v: &'a Value) -> Reply<'a, ()> {
        Box::pin(async move {
            assert_eq!(v["views"][0]["audience"], "private");
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}
fn grant() -> Value {
    json!({"instanceId":"i","issuer":"iss","subject":"u","delegationId":"g","delegationToken":"d","refreshToken":"r","expiresAt":now()+50000})
}
#[tokio::test]
async fn session_exchange_and_revocation() {
    isolated(|db|async move{
        let store=db.edge_store().await;
        let ctx=context(db.wid).await;let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO control.users(wid,id,display_name,status,created_at) VALUES(app.current_wid(),'local-owner','owner','active',1);
        INSERT INTO control.workspaces(wid,id,core_id,owner_user_id,name,status,created_at) VALUES(app.current_wid(),'personal','co','local-owner','w','active',1);
        INSERT INTO control.memberships(wid,workspace_id,user_id,status,created_at) VALUES(app.current_wid(),'personal','local-owner','active',1);
        INSERT INTO control.external_identities(wid,id,user_id,protocol,issuer,subject,status,created_at) VALUES(app.current_wid(),'ext','local-owner','native-v1','iss','u','active',1);
        INSERT INTO control.identity_provider VALUES(app.current_wid(),1,'nex-user','iss','issuer','ext',true,1);").await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.finance_begin("code","s").await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(tx.finance_begin("code","s2").await.is_err());
        let mut wrong=grant();wrong["subject"]=json!("foreign");
        let token=hash("stock_synthetic");
        assert!(tx.finance_issue("s",&token,&wrong,db.wid).await.is_err());
        tx.finance_issue("s",&token,&grant(),db.wid).await.unwrap();
        tx.commit().await.unwrap();
        let mut read=store.read(&ctx).await.unwrap();
        assert_eq!(read.finance_local(&token).await.unwrap()["id"],"s");
        assert!(read.primary(Some(&token),None).await.unwrap().is_none());
        drop(read);
        db.seed(&store,&ctx,&fence,"UPDATE control.user_sessions SET revoked_at=2 WHERE id='s'").await;
        assert!(store.read(&ctx).await.unwrap().finance_local(&token).await.is_err());
    }).await;
}
#[tokio::test]
async fn history_and_report_replay() {
    isolated(|db|async move{
        sqlx::raw_sql(r#"DO $$ BEGIN
IF to_regclass('app.personal_connectors') IS NULL THEN
 CREATE TABLE app.personal_connectors(wid uuid,id text,workspace_id text DEFAULT 'personal',owner_user_id text DEFAULT 'local-owner',kind text,name text,enabled boolean DEFAULT true,version bigint DEFAULT 1,transport text,url text,tools_json jsonb DEFAULT '[]',checked_at bigint,created_at bigint,error text,PRIMARY KEY(wid,id));
 PERFORM control.protect('app.personal_connectors');
 PERFORM control.guard('app.personal_connectors');
 PERFORM control.provision(wid,login,purpose) FROM control.principal WHERE purpose='runtime';
END IF;
END $$;"#).execute(&db.admin).await.unwrap();
        let store=db.store().await;let ctx=context(db.wid).await;let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
        INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
        INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');").await;
        let cipher=WorkspaceCipher::from_root(&[3;32],None).unwrap();
        let grant=grant();
        let catalog=json!([]);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.finance_accept(Accepted{grant:&grant,session:"s",origin:"http://localhost",tools:&catalog,starts:vec![(Feed::Private,40),(Feed::Public,8)]},&cipher).await.unwrap();
        tx.commit().await.unwrap();
        let mut read=store.read(&ctx).await.unwrap();
        assert!(read.is_finance_session("s").await.unwrap());assert!(!read.is_finance_session("other").await.unwrap());
        assert_eq!(read.finance_session("s").await.unwrap()["grant_id"],"g");
        let b=read.finance_binding("i").await.unwrap().unwrap();
        drop(read);
        assert!(db.other.read(&ctx).await.is_err());
        let key=scope(&b);
        let h=History{bot:"b",key:&key,assistant:&Local,chat:&Local};
        let first=json!({"nextCursor":2,"hasMore":false,"messages":[{"sessionId":"topic","id":1,"role":"user","createdAt":1,"content":"first"},{"sessionId":"topic","id":2,"role":"assistant","createdAt":2,"content":"second"}]});
        let page=HistoryPage::parse(&first,0,1).unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.finance_import(&h,&b,0,&page).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(tx.finance_import(&h,&b,0,&page).await.is_err());
        let reset=HistoryPage{version:2,next:0,more:true,tombstones:false,messages:vec![]};
        assert!(tx.finance_import(&h,&b,2,&reset).await.unwrap());
        assert!(tx.finance_resolve(&h,"topic").await.is_err());
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let mut v2=first.clone();v2["cursorVersion"]=json!(2);
        tx.finance_import(&h,&b,0,&HistoryPage::parse(&v2,0,2).unwrap()).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=store.read(&ctx).await.unwrap();
        let view=tx.finance_messages(&h,"topic",None,None).await.unwrap();
        assert_eq!(view["messages"].as_array().unwrap().len(),2);
        assert_eq!(view["messages"][1]["content"],"second");
        assert_eq!(tx.finance_aliases(&h).await.unwrap()["aliases"][0]["messageCount"],2);
        assert_eq!(tx.finance_messages(&h,"topic",Some(2),None).await.unwrap()["messages"][0]["content"],"first");
        drop(tx);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let deleted=json!({"cursorVersion":2,"nextCursor":3,"hasMore":false,"messages":[{"sessionId":"topic","id":1,"cursor":3,"deleted":true}]});
        tx.finance_import(&h,&b,2,&HistoryPage::parse(&deleted,2,2).unwrap()).await.unwrap();
        tx.commit().await.unwrap();
        let view=store.read(&ctx).await.unwrap().finance_messages(&h,"topic",None,None).await.unwrap();
        assert_eq!(view["messages"].as_array().unwrap().len(),1);
        assert_eq!(view["messages"][0]["content"],"second");
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.finance_catalog(&b,&catalog).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        assert!(!tx.finance_busy(s(&view["conversationId"])).await.unwrap());
        tx.finance_delete_alias(&h,"topic").await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let replay=json!({"cursorVersion":2,"nextCursor":4,"hasMore":false,"messages":[{"sessionId":"topic","id":3,"cursor":4,"role":"user","createdAt":7,"content":"must not reappear"}]});
        tx.finance_import(&h,&b,3,&HistoryPage::parse(&replay,3,2).unwrap()).await.unwrap();
        tx.commit().await.unwrap();
        assert!(store.read(&ctx).await.unwrap().finance_resolve(&h,"topic").await.is_err());
        let sink=Sink(AtomicUsize::new(0));
        let reports=json!({"nextCursor":42,"events":[{"cursor":42,"instanceId":"i","reportId":"r","kind":"summary","version":"1","views":[{"audience":"private","verified":true,"content":"report"}]}]});
        let stage=||async{
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            tx.finance_reports(&b,Feed::Private,40,&reports,&sink).await.unwrap();
            tx.commit().await.unwrap();
        };
        tokio::join!(stage(),stage());
        stage().await;
        assert_eq!(sink.0.load(Ordering::SeqCst),1);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let mut fresh=grant.clone();fresh["delegationId"]=json!("new");
        tx.finance_accept(Accepted{grant:&fresh,session:"next",origin:"http://localhost",tools:&catalog,starts:vec![(Feed::Private,99)]},&cipher).await.unwrap();
        assert!(tx.finance_session("s").await.is_err());
        assert!(tx.is_finance_session("s").await.unwrap());
        assert_eq!(tx.finance_cursor("i",Feed::Private).await.unwrap(),Some(42));
        assert_eq!(tx.finance_cursor("i",Feed::Public).await.unwrap(),Some(8));
        assert!(tx.finance_renew(&b,"old",now()+50000).await.is_err());
        tx.commit().await.unwrap();
    }).await
}
