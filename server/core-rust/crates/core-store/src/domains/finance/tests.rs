use super::fixture::{Local, context};
use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{Database, call, isolated},
};
use core_domain::domains::{bots, devices::FinanceSessions as _};
use std::sync::atomic::{AtomicUsize, Ordering};
impl Assistant<PgRead, PgWrite> for Local {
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
struct BrokenSink;
impl Reports<PgWrite> for BrokenSink {
    fn stage<'a>(&'a self, tx: &'a mut PgWrite, _: &'a str, _: &'a Value) -> Reply<'a, ()> {
        Box::pin(async move {
            sqlx::query(
                "UPDATE app.stock_public_report_cursors SET cursor=99 WHERE instance_id='i'",
            )
            .execute(tx.connection())
            .await
            .map_err(db_error)?;
            Err(CoreError::Busy)
        })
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
        let grant = grant();
        tx.finance_issue("s",&token,&grant,db.wid).await.unwrap();
        tx.commit().await.unwrap();
        let exchange = ExchangeResult { session: "s", outcome: ExchangeOutcome::Local {
            digest: &token, grant: &grant, primary: db.wid,
        }};
        store.register_result(&ctx,&fence,&exchange).await.unwrap();
        assert!(store.register_result(&ctx,&fence,&ExchangeResult { session: "s", outcome: ExchangeOutcome::Local {
            digest: &hash("different"), grant: &grant, primary: db.wid,
        }}).await.is_err());
        let mut read=store.read(&ctx).await.unwrap();
        assert_eq!(read.finance_local(&token).await.unwrap()["id"],"s");
        assert!(read.primary(Some(&token),None).await.unwrap().is_none());
        drop(read);
        db.seed(&store,&ctx,&fence,"UPDATE control.user_sessions SET revoked_at=2 WHERE id='s'").await;
        assert!(store.read(&ctx).await.unwrap().finance_local(&token).await.is_err());
        assert!(store.register_result(&ctx,&fence,&exchange).await.is_err());
    }).await;
}
#[tokio::test]
async fn history_and_report_replay() {
    isolated(|db|async move{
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
        assert!(FinanceSessions.has_session(&mut read,"s").await.unwrap());
        assert!(!FinanceSessions.has_session(&mut read,"other").await.unwrap());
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
        let mut writer=store.write(&ctx,&fence).await.unwrap();
        writer.lock_workflow().await.unwrap();
        let view=tokio::time::timeout(std::time::Duration::from_secs(1),
            tx.finance_messages(&h,"topic",None,None)).await.unwrap().unwrap();
        drop(writer);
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
        let test_catalog=||async{
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            tx.finance_catalog(&b,&catalog).await.unwrap();
            tx.commit().await.unwrap();
        };
        tokio::join!(test_catalog(),test_catalog());
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        assert!(!tx.finance_busy(s(&view["conversationId"])).await.unwrap());
        let object=format!("compact:{}",s(&view["conversationId"]));
        let attempt=tx.finance_start(&object,"old",None).await.unwrap();
        tx.finance_complete(attempt,"unknown").await.unwrap();
        tx.finance_delete_alias(&h,"topic").await.unwrap();
        assert!(tx.finance_pending(&object).await.unwrap().is_none());
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let replay=json!({"cursorVersion":2,"nextCursor":4,"hasMore":false,"messages":[{"sessionId":"topic","id":3,"cursor":4,"role":"user","createdAt":7,"content":"must not reappear"}]});
        tx.finance_import(&h,&b,3,&HistoryPage::parse(&replay,3,2).unwrap()).await.unwrap();
        tx.commit().await.unwrap();
        assert!(store.read(&ctx).await.unwrap().finance_resolve(&h,"topic").await.is_err());
        let sink=Sink(AtomicUsize::new(0));
        let reports=json!({"nextCursor":42,"events":[{"cursor":42,"instanceId":"i","reportId":"r","kind":"summary","version":"1","views":[{"audience":"private","verified":true,"content":"report"}]}]});
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(matches!(tx.finance_reports(&b,Feed::Private,40,&reports,&BrokenSink).await,Err(CoreError::Busy)));
        drop(tx);
        let mut read=store.read(&ctx).await.unwrap();
        assert_eq!(read.finance_cursor("i",Feed::Private).await.unwrap(),Some(40));
        assert_eq!(read.finance_cursor("i",Feed::Public).await.unwrap(),Some(8));
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM app.finance_receipts WHERE operation LIKE 'stock-report:%'").fetch_one(&db.admin).await.unwrap(),0);
        drop(read);
        let stage=||async{
            store.register_result(&ctx,&fence,&ReportBatch {
                binding:&b,feed:Feed::Private,after:40,data:&reports,reports:&sink,
            }).await.unwrap();
        };
        tokio::join!(stage(),stage());
        stage().await;
        assert_eq!(sink.0.load(Ordering::SeqCst),1);
        let rotated=cipher.encrypt("synthetic-renewal").unwrap();
        let lease=RenewedLease{binding:&b,lease:&rotated,expires:now()+50000};
        for _ in 0..2 {
            store.register_result(&ctx,&fence,&lease).await.unwrap();
        }
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(matches!(tx.finance_renew(&b,"stale",now()+60000).await,Err(CoreError::Identity{status:409,..})));
        assert_eq!(tx.finance_binding("i").await.unwrap().unwrap()["lease"],rotated);
        drop(tx);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let mut fresh=grant.clone();fresh["delegationId"]=json!("new");
        tx.finance_accept(Accepted{grant:&fresh,session:"next",origin:"http://localhost",tools:&catalog,starts:vec![(Feed::Private,99)]},&cipher).await.unwrap();
        assert!(tx.finance_session("s").await.is_err());
        assert!(FinanceSessions.has_session(&mut tx,"s").await.unwrap());
        assert!(FinanceSessions.has_session(&mut tx,"next").await.unwrap());
        assert!(!FinanceSessions.has_session(&mut tx,"owner").await.unwrap());
        assert_eq!(tx.finance_cursor("i",Feed::Private).await.unwrap(),Some(42));
        assert_eq!(tx.finance_cursor("i",Feed::Public).await.unwrap(),Some(8));
        assert!(tx.finance_renew(&b,"old",now()+50000).await.is_err());
        tx.commit().await.unwrap();
    }).await
}

impl bots::AttachmentStatus<PgWrite> for Local {
    fn attachment_status<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        operation: &'a str,
        bot: &'a str,
    ) -> Reply<'a, bots::AttachmentState> {
        use crate::domains::attachments::AttachmentProgress;
        Box::pin(async move {
            Ok(match tx.attachment_progress(operation, bot).await? {
                AttachmentProgress::Complete => bots::AttachmentState::Complete,
                AttachmentProgress::Pending => bots::AttachmentState::Pending,
                AttachmentProgress::NeedsRetry => bots::AttachmentState::NeedsRetry,
            })
        })
    }
}
impl bots::Links<PgWrite> for Local {
    fn authorize<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: bots::Action,
        _: Option<&'a str>,
    ) -> Reply<'a, bots::Access> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn update<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        change: bots::Update<'a>,
    ) -> Reply<'a, ()> {
        Box::pin(async move {
            assert!(matches!(change, bots::Update::Created { external: false }));
            Ok(())
        })
    }
    fn approval_version<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Reply<'a, i64> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn inspect<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Reply<'a, bots::Impact> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn reserve_object<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Reply<'a, bool> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}

#[tokio::test]
async fn role_is_created_once_and_models_follow_its_current_owner() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let ctx = context(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
             INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');",
        )
        .await;
        let mut read = store.read(&ctx).await.unwrap();
        assert!(read.finance_bot().await.unwrap().is_none());
        assert!(read.finance_models("missing").await.is_err());
        drop(read);

        let ensure = || async {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let bot = tx.finance_ensure(&Local).await.unwrap();
            tx.commit().await.unwrap();
            bot
        };
        let (first, second) = tokio::join!(ensure(), ensure());
        assert_eq!(first, second);
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(read.finance_bot().await.unwrap().as_ref(), Some(&first));
        assert_eq!(
            read.approval_mode(&first).await.unwrap(),
            Some(("full".into(), 1))
        );
        assert_eq!(
            read.finance_models(&first).await.unwrap(),
            json!({"botId":first,"version":1,"connections":[]})
        );
        assert!(read.finance_models("unrelated").await.is_err());
        drop(read);

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.set_approval_mode(&first, "standard", 1).await.unwrap();
        tx.commit().await.unwrap();
        db.seed(&store,&ctx,&fence,
            "INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,is_default)
             VALUES(app.current_wid(),'model-fixture','personal','local-owner','fixture','synthetic','https://example.test','fixture-ref','default-model','active',1,true);
             INSERT INTO app.agent_model_settings(wid,bot_id,provider,endpoint,model,version,reasoning)
             SELECT wid,bot_id,'synthetic','https://example.test','chosen',3,'high' FROM app.agent_roles WHERE role='finance_assistant';"
        ).await;
        assert_eq!(ensure().await, first);
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(
            read.approval_mode(&first).await.unwrap(),
            Some(("standard".into(), 2))
        );
        let view = read.finance_models(&first).await.unwrap();
        assert_eq!(
            view["selection"],
            json!({"selected_connection":"model-fixture","selected_model":"chosen","selected_reasoning":"high","model_selection_version":3})
        );
        assert_eq!(view["connections"][0]["id"], "model-fixture");
        assert!(!view.to_string().contains("fixture-ref"));
        drop(read);
        db.seed(&store,&ctx,&fence,
            "INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'fixture-owner','active');
             INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'foreign','personal','fixture-owner','active');
             UPDATE app.agent_roles SET bot_id='foreign' WHERE role='finance_assistant';"
        ).await;
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .finance_bot()
                .await
                .unwrap()
                .is_none()
        );
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(tx.finance_ensure(&Local).await.is_err());
        drop(tx);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM app.bots WHERE workspace_id='personal' AND owner_user_id='local-owner'"
            )
            .fetch_one(&db.admin)
            .await
            .unwrap(),
            1
        );
    }
    isolated(scenario).await
}

#[tokio::test]
async fn workspace_restart_fences_interrupted_effects_and_keeps_fresh_attempts() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let ctx = context(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let prior = tx.finance_reserve("interrupted").await.unwrap();
        let done = tx.finance_reserve("complete").await.unwrap();
        tx.finance_complete(done, "sent").await.unwrap();
        tx.commit().await.unwrap();

        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1")
            .bind(db.wid).execute(&db.admin).await.unwrap();
        let next = db.fresh_store().await;
        let new = ctx.claim(&next, &call()).await.unwrap();
        assert!(new.epoch() > fence.epoch());
        let mut tx = next.write(&ctx, &new).await.unwrap();
        let current = tx.finance_reserve("current").await.unwrap();
        assert!(!tx.finance_recover(false).await.unwrap());
        assert!(matches!(
            tx.finance_complete(prior, "sent").await,
            Err(CoreError::Conflict)
        ));
        assert!(matches!(
            tx.finance_reserve("interrupted").await,
            Err(CoreError::UnknownEffect)
        ));
        tx.finance_complete(current, "sent").await.unwrap();
        tx.commit().await.unwrap();
        let states = sqlx::query_scalar::<_, String>(
            "SELECT state FROM app.finance_receipts ORDER BY operation",
        )
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(states, ["sent", "sent", "unknown"]);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn expired_exchanges_recover_in_batches_without_redeeming_twice() {
    async fn scenario(db: Database) {
        let store = db.edge_store().await;
        let ctx = context(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store,&ctx,&fence,
            "INSERT INTO control.finance_exchange SELECT app.current_wid(),i::text,i::text,'sending',1 FROM generate_series(1,129) i;"
        ).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        sqlx::query("INSERT INTO control.finance_exchange(wid,digest,session_id,state,created_at,claim_epoch)
                     VALUES(app.current_wid(),'recent','prior','sending',$1,0)")
            .bind(now()).execute(tx.connection()).await.unwrap();
        tx.finance_begin("new", "current").await.unwrap();
        tx.commit().await.unwrap();
        for more in [true, false] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert_eq!(tx.finance_recover(true).await.unwrap(), more);
            tx.commit().await.unwrap();
        }
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(matches!(
            tx.finance_end("1", "sent").await,
            Err(CoreError::Conflict)
        ));
        assert!(matches!(
            tx.finance_begin("1", "retry").await,
            Err(CoreError::Conflict)
        ));
        tx.finance_end("current", "sent").await.unwrap();
        // Previous epoch is recovered immediately, even before timeout.
        tx.finance_close_exchange("recent").await.unwrap();
        tx.finance_close_exchange("1").await.unwrap();
        assert!(tx.finance_begin("1", "closed").await.is_err());
        tx.finance_begin("other", "fresh").await.unwrap();
        tx.finance_end("fresh", "unsent").await.unwrap();
        tx.finance_begin("other", "another").await.unwrap();
        assert!(tx.finance_end("fresh", "sent").await.is_err());
        tx.finance_end("another", "sent").await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM control.finance_exchange WHERE state='unknown'"
            )
            .fetch_one(&db.admin)
            .await
            .unwrap(),
            128
        );
    }
    isolated(scenario).await
}

#[tokio::test]
async fn uncertain_effects_are_isolated_and_restart_once_with_an_audit() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let ctx = context(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let start = |object: &'static str, suffix: &'static str, retry: Option<Uuid>| {
            let (store, ctx, fence) = (&store, &ctx, &fence);
            async move {
                let mut tx = store.write(ctx, fence).await?;
                let id = tx.finance_start(object, suffix, retry).await?;
                tx.commit().await?;
                Ok::<_, CoreError>(id)
            }
        };
        let obj = "channel:one";
        let (a, b) = tokio::join!(start(obj, "5:core", None), start(obj, "5:stock", None));
        assert_ne!(a.is_ok(), b.is_ok());
        let prior = a.or(b).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(tx.finance_retire(obj, prior, "cancelled").await.is_err());
        tx.finance_complete(prior, "unknown").await.unwrap();
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        let old = read.finance_pending(obj).await.unwrap().unwrap();
        assert_eq!(old.view(), json!({"attempt":prior,"state":"unknown"}));
        drop(read);
        for _ in 0..2 {
            store
                .register_result(&ctx, &fence, &TransferResult::Deferred(&old))
                .await
                .unwrap();
        }
        let checks: i32 =
            sqlx::query_scalar("SELECT checks FROM app.finance_receipts WHERE attempt=$1")
                .bind(prior)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(checks, 1);
        assert!(start(obj, "5:paused", None).await.is_err());
        assert!(start(obj, "5:stock", Some(Uuid::new_v4())).await.is_err());
        let independent = start("channel:two", "1:core", None).await.unwrap();
        let (a, b) = tokio::join!(
            start(obj, "5:core", Some(prior)),
            start(obj, "5:core", Some(prior))
        );
        assert_ne!(a.is_ok(), b.is_ok());
        let next = a.or(b).unwrap();
        assert_ne!(prior, next);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(tx.finance_complete(prior, "sent").await.is_err());
        tx.finance_complete(next, "unknown").await.unwrap();
        assert!(
            tx.finance_observed_channel("channel:one:6:core", next)
                .await
                .is_err()
        );
        let pending = tx.finance_pending(obj).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let other = store
            .read(&ctx)
            .await
            .unwrap()
            .finance_pending("channel:two")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(other.attempt, independent);
        let unsent = TransferResult::Settled(&other, ChannelOutcome::Unsent);
        for _ in 0..2 {
            store
                .register_result(
                    &ctx,
                    &fence,
                    &TransferResult::Settled(&pending, ChannelOutcome::Applied),
                )
                .await
                .unwrap();
            store.register_result(&ctx, &fence, &unsent).await.unwrap();
        }
        start("channel:two", "1:core", None).await.unwrap();
        let compact = start("compact:topic", "snapshot", None).await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.finance_complete(compact, "unknown").await.unwrap();
        assert!(
            tx.finance_retire("compact:other", compact, "cancelled")
                .await
                .is_err()
        );
        tx.finance_retire("compact:topic", compact, "cancelled")
            .await
            .unwrap();
        let pending = tx.finance_reserve("renew:previous").await.unwrap();
        tx.finance_complete(pending, "unknown").await.unwrap();
        tx.finance_recover(false).await.unwrap();
        tx.commit().await.unwrap();
        let reasons = sqlx::query_scalar::<_, String>(
            "SELECT reason FROM app.finance_closed ORDER BY reason",
        )
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(reasons, ["cancelled", "renewable", "restarted", "unsent"]);
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn deleting_from_agents_cannot_resurrect_a_topic_or_stall_the_next_page() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let ctx = context(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
            INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');").await;
        let cipher = WorkspaceCipher::from_root(&[3; 32], None).unwrap();
        let grant = grant();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.finance_accept(
            Accepted {
                grant: &grant,
                session: "s",
                origin: "https://example.test",
                tools: &json!([]),
                starts: vec![],
            },
            &cipher,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let b = store
            .read(&ctx)
            .await
            .unwrap()
            .finance_binding("i")
            .await
            .unwrap()
            .unwrap();
        let key = scope(&b);
        let h = History {
            bot: "b",
            key: &key,
            assistant: &Local,
            chat: &Local,
        };
        let message = |id: i64, session: &str| json!({"sessionId":session,"id":id,"role":"user","createdAt":id,"content":"sample"});
        let page=HistoryPage::parse(&json!({"nextCursor":2,"hasMore":false,"messages":[message(1,"via-hook"),message(2,"legacy")]}),0,1).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.finance_import(&h, &b, 0, &page).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let first = tx.finance_resolve(&h, "via-hook").await.unwrap();
        let old = tx.finance_resolve(&h, "legacy").await.unwrap();
        tx.delete_topic("b", &first, &Local).await.unwrap();
        tx.finance_topic_deleted("b", &first).await.unwrap();
        tx.finance_topic_deleted("b", &first).await.unwrap();
        tx.delete_topic("b", &old, &Local).await.unwrap();
        tx.commit().await.unwrap();
        let page=HistoryPage::parse(&json!({"nextCursor":5,"hasMore":false,"messages":[message(3,"via-hook"),message(4,"legacy"),message(5,"alive")]}),2,1).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.finance_import(&h, &b, 2, &page).await.unwrap();
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(read.finance_progress(&key).await.unwrap()["cursor"], 5);
        for id in [&first, &old] {
            assert!(matches!(
                read.finance_before_input(id).await,
                Err(CoreError::Identity { status: 410, .. })
            ))
        }
        assert_eq!(
            read.finance_aliases(&h).await.unwrap()["aliases"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(read.finance_resolve(&h, "alive").await.is_ok());
        drop(read);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.finance_retire_history_session("s").await.unwrap();
        assert!(tx.finance_sessions("i", "").await.unwrap().is_empty());
        assert!(tx.is_finance_session("s").await.unwrap());
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn stock_context_compaction_rechecks_branch_keeps_four_turns_and_invalidates() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=context(db.wid).await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
         INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
         INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');
         INSERT INTO app.agent_roles VALUES(app.current_wid(),'personal','local-owner','finance_assistant','b');
         INSERT INTO app.secrets(wid,id,ciphertext) VALUES(app.current_wid(),'fixture-ref','test-only');
         INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,is_default)
             VALUES(app.current_wid(),'model-fixture','personal','local-owner','fixture','openai','https://example.test','fixture-ref','default-model','active',1,true);").await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let conv=tx.open_conversation("b","Stock").await.unwrap();
        tx.commit().await.unwrap();
        db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.stock_history_aliases VALUES(app.current_wid(),'scope','old','b','{conv}',NULL);
         INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at) VALUES(app.current_wid(),'{conv}','b','private','{{}}',1);
         INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id)
            SELECT app.current_wid(),'m'||i,'b','local-owner',i,CASE WHEN i%2=1 THEN 'user' ELSE 'assistant' END,'message',
            'stock-history:scope:'||i,repeat('history-'||i,20),i,'{conv}' FROM generate_series(1,12)i;
         UPDATE app.inbox SET next_seq=13 WHERE bot_id='b'")).await;
        let p=store.read(&ctx).await.unwrap().stock_projection(&conv).await.unwrap();
        assert_eq!(p["messageCount"],12);
        assert!(p["window"].is_number());
        let first=s(&p["entries"][4]["id"]);
        let digest=hash(&canonical(&p));
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(tx.stock_compact(&conv,"stale","digest",first).await.is_err());
        assert!(tx.stock_compact(&conv,&digest,"digest",s(&p["entries"][6]["id"])).await.is_err());
        assert!(tx.stock_compact(&conv,&digest,&"large".repeat(1000),first).await.is_err());
        let entry=tx.stock_compact(&conv,&digest,"summary",first).await.unwrap();
        tx.finance_compacted(&conv,&entry,"summary",4,&digest).await.unwrap();
        tx.commit().await.unwrap();
        let p=store.read(&ctx).await.unwrap().stock_projection(&conv).await.unwrap();
        assert_eq!(p["messageCount"],9);
        assert_eq!(p["entries"][0]["id"],entry);
        assert_eq!(p["entries"][1]["id"],first);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.stock_invalidate(&conv,&Local).await.unwrap();
        sqlx::query("UPDATE app.message SET content='new body' WHERE id='m1'").execute(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();
        let mut read=store.read(&ctx).await.unwrap();
        assert!(read.finance_summary(&conv).await.unwrap().is_null());
        let p=read.stock_projection(&conv).await.unwrap();
        assert_eq!(p["messageCount"],12);
        assert_eq!(p["entries"][0]["text"],"new body");
        assert!(!p.to_string().contains("summary"));
        drop(read);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.stock_prepare(&conv).await.unwrap();
        tx.stock_prepare(&conv).await.unwrap();
        tx.commit().await.unwrap();
        let prepared=store.read(&ctx).await.unwrap().stock_projection(&conv).await.unwrap();
        assert_eq!(p["entries"],prepared["entries"]);
        assert_eq!(prepared["through"].as_i64().unwrap()-p["through"].as_i64().unwrap(),12);
        db.seed(&store,&ctx,&fence,"UPDATE app.agent_topics SET audience='public'").await;
        assert!(store.read(&ctx).await.unwrap().stock_projection(&conv).await.is_err());
    }).await
}
