use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};
use core_domain::domains::cli_environment::Operation;

#[tokio::test]
async fn cli_environment_scope_flow_once_and_restart_receipts() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        assert!(db.other.read(&ctx).await.is_err());
        let socket = Uuid::new_v4();
        let f = Flow {
            device: "a",
            id: "flow",
            socket,
            actor: "owner",
        };
        let args = json!({"accountId":"same","method":"apikey"});
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let a = tx.cli_save_alias("a", "/p", "/p/X", "alpha").await.unwrap();
        let b = tx.cli_save_alias("b", "/p", "/p/X", "beta").await.unwrap();
        assert_ne!(a["id"], b["id"]);
        assert!(
            tx.cli_change_alias(a["id"].as_str().unwrap(), Some("b"), None)
                .await
                .is_err()
        );
        tx.cli_reserve_flow(&f, "auth_start", &args).await.unwrap();
        assert!(tx.cli_reserve_flow(&f,"auth_submit",&args).await.is_err());
        let mut challenge=json!({"accountId":"same","method":"apikey","phase":"code_input","flowId":"flow","updatedAt":1});
        assert!(!tx.cli_update_flow("b",socket,&mut challenge).await.unwrap());
        assert!(tx.cli_update_flow("a",socket,&mut challenge).await.unwrap());
        tx.commit().await.unwrap();
        let submit = || async {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.cli_reserve_flow(&f, "auth_submit", &args).await?;
            tx.commit().await.map(|_| ())
        };
        let (first, second) = tokio::join!(submit(), submit());
        assert_ne!(first.is_ok(), second.is_ok());
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.cli_reserve_flow(&f, "auth_cancel", &args).await.unwrap();
        let op = json!({"deviceId":"a","engine":"pi"});
        let operation = Operation::parse("harnesses/install", &op).unwrap();
        let source = Uuid::new_v4();
        let attempt = tx
            .cli_journal(source, "owner", socket, &operation)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.sending(&attempt).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.cli_settle("a", source, Some(Code::Unknown))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(!tx.cli_visible_flow(&f).await.unwrap());
        assert!(tx.cli_reserve_flow(&f, "auth_start", &args).await.is_err());
        assert_eq!(
            tx.cli_alias("a", "/p/x/").await.unwrap().unwrap()["name"],
            "alpha"
        );
        assert_eq!(
            tx.cli_worktrees(Some("b"), Some("/P")).await.unwrap(),
            vec![b]
        );
        assert_eq!(
            tx.cli_unresolved(now_ms() + 60_000).await.unwrap()[0].source,
            source
        );
        assert!(
            tx.cli_journal(Uuid::new_v4(), "owner", socket, &operation)
                .await
                .is_err()
        );
        assert!(!tx.cli_settle("b", source, None).await.unwrap());
        assert!(tx.cli_settle("a", source, None).await.unwrap());
        assert!(!tx.cli_settle("a", source, None).await.unwrap());
        assert!(
            tx.cli_unresolved(now_ms() + 60_000)
                .await
                .unwrap()
                .is_empty()
        );
        tx.commit().await.unwrap();
    })
    .await
}

#[tokio::test]
async fn pre_dispatch_cancellation_releases_claim_and_sending_without_retry() {
    isolated(|db|async move{
        let store=db.store().await;
        let (ctx,_)=workspace(db.wid,1);
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid) VALUES(app.current_wid())").await;
        let socket=Uuid::new_v4();
        let data=json!({"deviceId":"a","engine":"pi"});
        let op=Operation::parse("harnesses/upgrade",&data).unwrap();
        for sending in [false,true]{
            let source=Uuid::new_v4();
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            let a=tx.cli_journal(source,"user",socket,&op).await.unwrap();
            tx.commit().await.unwrap();
            if sending{
                let mut tx=store.write(&ctx,&fence).await.unwrap();
                tx.sending(&a).await.unwrap();
                tx.commit().await.unwrap();
            }
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            assert!(tx.cli_not_executed("a",source).await.unwrap());
            assert!(!tx.cli_not_executed("a",source).await.unwrap());
            let (state,reason,out):(String,String,String)=sqlx::query_as("SELECT o.state,o.error_code,b.state FROM app.cli_environment_ops o JOIN app.outbox b ON b.wid=o.wid AND b.effect_key=$2 WHERE o.wid=app.current_wid() AND o.op_id=$1")
                .bind(source).bind(a.key.as_str()).fetch_one(tx.connection()).await.unwrap();
            assert_eq!((state.as_str(),reason.as_str()),("failed","not_executed"));
            assert_eq!(out,if sending{"failed"}else{"cancelled"});
            tx.commit().await.unwrap();
        }
    }).await
}

#[tokio::test]
async fn fixed_flow_deadline_and_actor_scoped_cancellation() {
    isolated(|db|async move{
        let store=db.store().await;
        let (ctx,_)=workspace(db.wid,1);
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid) VALUES(app.current_wid())").await;
        let socket=Uuid::new_v4();
        let f=Flow{socket,device:"d",actor:"one",id:"x"};
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let now=now_ms();
        tx.cli_reserve_flow(&f,"auth_start",&json!({"accountId":"same","method":"device"})).await.unwrap();
        let mut event=json!({"flowId":"x","accountId":"same","method":"device","phase":"browser","engine":"codex","updatedAt":1,"expiresAt":1});
        assert!(tx.cli_update_flow("d",socket,&mut event).await.unwrap());
        let expires=event["expiresAt"].as_i64().unwrap();
        assert!((now+300000..=now_ms()+300000).contains(&expires));
        event["expiresAt"]=json!(i64::MAX);
        event["updatedAt"]=json!(2);
        assert!(tx.cli_update_flow("d",socket,&mut event).await.unwrap());
        assert_eq!(event["expiresAt"],expires);
        assert!(tx.cli_cancel_flow("d","x","another").await.unwrap().is_none());
        assert!(tx.cli_visible_flow(&f).await.unwrap());
        assert_eq!(tx.cli_cancel_flow("d","x","one").await.unwrap(),Some((socket,true)));
        assert!(tx.cli_cancel_flow("d","x","one").await.unwrap().is_none());
        assert!(!tx.cli_update_flow("d",socket,&mut event).await.unwrap());
        tx.commit().await.unwrap();
    }).await
}

#[tokio::test]
async fn concurrent_starts_leave_one_challenge_and_reused_ids_cannot_retire_peers() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let socket = Uuid::new_v4();
        let flow = |id: &'static str| Flow {
            device: "d",
            id,
            socket,
            actor: "owner",
        };
        let args = json!({"accountId":"same","method":"device"});
        let first = flow("one");
        let second = flow("two");
        let peer = flow("peer");
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.cli_reserve_flow(
            &peer,
            "auth_start",
            &json!({"accountId":"other","method":"device"}),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let start = async |f: &Flow<'_>| -> Result<()> {
            let mut tx = store.write(&ctx, &fence).await?;
            tx.cli_reserve_flow(f, "auth_start", &args).await?;
            tx.commit().await.map(|_| ())
        };
        let (a, b) = tokio::join!(start(&first), start(&second));
        assert!(a.is_ok() || b.is_ok());
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_ne!(
            tx.cli_visible_flow(&first).await.unwrap(),
            tx.cli_visible_flow(&second).await.unwrap()
        );
        let replacement = flow("new");
        tx.cli_reserve_flow(&replacement, "auth_start", &args)
            .await
            .unwrap();
        assert!(
            tx.cli_reserve_flow(&peer, "auth_start", &args)
                .await
                .is_err()
        );
        assert!(tx.cli_visible_flow(&replacement).await.unwrap());
        assert!(tx.cli_visible_flow(&peer).await.unwrap());
        assert!(!tx.cli_visible_flow(&first).await.unwrap());
        assert!(!tx.cli_visible_flow(&second).await.unwrap());
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn binding_and_remove_validate_the_same_target_across_dispatch_and_receipt() {
    use core_domain::legacy_crypto::WorkspaceCipher;
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let socket = Uuid::new_v4();
        db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
            INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
              VALUES(app.current_wid(),'d','ws','owner','test','linux','1','bound','[]',1,1,'{socket}');
            INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,created_at,updated_at)
              VALUES(app.current_wid(),'board','d:pi:key','d','pi',1,1);
            INSERT INTO app.cli_agent_accounts(wid,device_id,account_id,engine,name,built_in,is_default,shared_home,continuation_key,status,updated_at)
              SELECT app.current_wid(),d,id,'pi',id,false,false,false,'dir','ok',1
              FROM (VALUES('d','first'),('d','second'),('peer','second')) AS x(d,id)")).await;
        let cipher = WorkspaceCipher::from_root(&[17;32],None).unwrap();
        let switch = |target:&str, version:i64| json!({"id":"board","expectedVersion":version,"key":"d:pi:key","mode":"bind","accountId":target});
        let mut removing = store.write(&ctx,&fence).await.unwrap();
        let observed = removing.cli_account_revision("d","first").await.unwrap();
        assert!(!removing.cli_account_referenced("d","first",&cipher).await.unwrap());
        let mut binding = store.write(&ctx,&fence).await.unwrap();
        binding.cli_switch(&switch("first",1),&cipher).await.unwrap();
        binding.commit().await.unwrap();
        assert!(removing.cli_validate_account_revision("d","first",observed).await.is_err());
        drop(removing);

        let source = Uuid::new_v4();
        let data = json!({"deviceId":"d","id":"second"});
        let op = Operation::parse("accounts/remove",&data).unwrap();
        let mut tx = store.write(&ctx,&fence).await.unwrap();
        let revision = tx.cli_account_revision("d","second").await.unwrap();
        assert!(!tx.cli_account_referenced("d","second",&cipher).await.unwrap());
        tx.cli_validate_account_revision("d","second",revision).await.unwrap();
        let attempt = tx.cli_journal(source,"owner",socket,&op).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx,&fence).await.unwrap();
        tx.sending(&attempt).await.unwrap();
        tx.commit().await.unwrap();
        for code in [Some(Code::Unknown),None] {
            let mut tx = store.write(&ctx,&fence).await.unwrap();
            assert!(tx.cli_check_account_available("d","second").await.is_err());
            tx.cli_check_account_available("d","first").await.unwrap();
            tx.cli_check_account_available("peer","second").await.unwrap();
            assert_eq!(tx.cli_switch(&switch("second",2),&cipher).await,Err(CoreError::Busy));
            drop(tx);
            let mut tx = store.write(&ctx,&fence).await.unwrap();
            assert!(tx.cli_settle("d",source,code).await.unwrap());
            tx.commit().await.unwrap();
        }
        let mut tx = store.write(&ctx,&fence).await.unwrap();
        let left:Vec<(String,String)> = sqlx::query_as("SELECT device_id,account_id FROM app.cli_agent_accounts ORDER BY device_id")
            .fetch_all(tx.connection()).await.unwrap();
        assert_eq!(left,vec![("d".to_owned(),"first".to_owned()),("peer".to_owned(),"second".to_owned())]);
        assert_eq!(tx.cli_switch(&switch("second",2),&cipher).await,Err(CoreError::Busy));
    }).await;
}

#[tokio::test]
async fn account_snapshot_skips_identical_rows_and_fences_empty_replacements() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let socket = Uuid::new_v4();
        db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
            INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
              VALUES(app.current_wid(),'d','ws','owner','test','linux','1','bound','[]',1,1,'{socket}')")).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let first = json!({"id":"first","engine":"pi","name":"first","builtIn":false,
            "isDefault":false,"sharedHome":false,"continuationKey":"dir","dirLabel":"","status":"ok"});
        let mut other = first.clone();
        other["id"] = json!("second");
        let parse = |v| AccountSnapshot::parse("d", &v).unwrap();
        tx.cli_replace_accounts(socket, parse(json!([first,other]))).await.unwrap();
        sqlx::query("UPDATE app.cli_agent_accounts SET updated_at=1 WHERE wid=app.current_wid()")
            .execute(tx.connection()).await.unwrap();
        other["name"] = json!("changed");
        tx.cli_replace_accounts(socket, parse(json!([other,first]))).await.unwrap();
        let rows: Vec<(String,String,bool)> = sqlx::query_as("SELECT account_id,name,updated_at=1
            FROM app.cli_agent_accounts WHERE wid=app.current_wid() ORDER BY account_id")
            .fetch_all(tx.connection()).await.unwrap();
        assert_eq!(rows, vec![("first".into(),"first".into(),true), ("second".into(),"changed".into(),false)]);
        assert!(tx.cli_replace_accounts(Uuid::new_v4(), parse(json!([]))).await.is_err());
        assert_eq!(tx.cli_accounts("d").await.unwrap().len(), 2);
        tx.cli_replace_accounts(socket, parse(json!([]))).await.unwrap();
        assert!(tx.cli_accounts("d").await.unwrap().is_empty());
        tx.commit().await.unwrap();
    }).await;
}
