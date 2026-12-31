use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{call, isolated},
};
use core_domain::{
    access::{Grant, GrantVerifier, SignedEnvelope, Verification, WorkspaceContext},
    ports::{Authorize, Call},
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};

struct Job(Uuid);

impl GrantVerifier for Job {
    async fn verify(&self, request: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(request.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::Job("cli.queue".into()),
            Default::default(),
            1,
            None,
        ))
    }
}

async fn job(wid: Uuid) -> WorkspaceContext {
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: None,
        session_version: None,
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "fixture".into(),
    })
    .unwrap();
    Job(wid)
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
        .unwrap()
}

const SEED: &str = "
INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version)
VALUES(app.current_wid(),'other','ws','owner','Other','linux','1','bound','[]',1,1);
INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,live_in,last_activity_at,first_seen_at,updated_at)
SELECT app.current_wid(),device||':pi:'||native,device,'pi',native,'','/src',native,'idle','nexbot',1,1,1
FROM (VALUES ('other','one'),('d','two'),('d','three'),('d','new')) AS item(device,native);
INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
SELECT wid,native_id,device_id,key,'start','{}','succeeded','owner',1
FROM app.cli_agent_sessions WHERE wid=app.current_wid();
INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,title,created_at,updated_at)
VALUES(app.current_wid(),'second','d:pi:two','d','pi','Custom',1,1);";

#[tokio::test]
async fn independent_messages_are_attributed_and_idempotent_across_devices() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = job(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let socket = Uuid::new_v4();
        let c = WorkspaceCipher::from_workspace_key(&[19; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        super::super::postgres_tests::connect(&mut tx, socket).await;
        let from = tx.cli_message_peer("other:pi:one").await.unwrap();
        let from_id = field(&from, "workbenchId").unwrap();
        assert_eq!(tx.cli_message_peer(from_id).await.unwrap(), from);
        let to = tx.cli_message_peer("second").await.unwrap();
        assert_eq!(
            to,
            json!({"key":"d:pi:two","workbenchId":"second","title":"Custom","deviceName":"test"})
        );
        assert_eq!(tx.cli_message_peer("d:pi:two").await.unwrap(), to);
        let third = tx.cli_message_peer("d:pi:three").await.unwrap();
        for invalid in ["two", "Custom", "pi:two", "unknown:pi:two"] {
            assert!(tx.cli_message_peer(invalid).await.is_err());
        }
        let text = "📝".repeat(1000);
        assert_eq!(
            tx.cli_enqueue_message(&from, &to, "max", &format!("{text}x"), &c)
                .await,
            Err(CoreError::TooLarge)
        );
        for invalid in ["  \n", "text\0", "text\r", "text\u{1b}"] {
            assert!(
                tx.cli_enqueue_message(&from, &to, "invalid", invalid, &c)
                    .await
                    .is_err()
            );
        }
        assert!(
            tx.cli_enqueue_message(&from, &from, "self", "hello", &c)
                .await
                .is_err()
        );
        assert!(
            tx.cli_enqueue_message(&from, &to, "same", &text, &c)
                .await
                .unwrap()
        );
        assert!(
            tx.cli_enqueue_message(&to, &from, "same", "reply\r\n\tcontinuation", &c)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let reply = tx.cli_queue(from_id, &c).await.unwrap();
        let reply_id = field(&reply["entries"][0], "id").unwrap();
        tx.cli_edit(
            "queue/withdraw",
            &json!({"entryId":reply_id,"expectedVersion":1}),
            &c,
        )
        .await
        .unwrap();
        sqlx::query(
            "DELETE FROM app.cli_agent_send_requests WHERE wid=app.current_wid() AND outbox_id=$1",
        )
        .bind(reply_id)
        .execute(tx.connection())
        .await
        .unwrap();
        assert!(
            !tx.cli_enqueue_message(&to, &from, "same", "reply\r\n\tcontinuation", &c)
                .await
                .unwrap()
        );
        assert!(
            !tx.cli_enqueue_message(&from, &to, "same", &text, &c)
                .await
                .unwrap()
        );
        assert_eq!(
            tx.cli_enqueue_message(&from, &to, "same", "changed", &c)
                .await,
            Err(CoreError::Conflict)
        );
        assert_eq!(
            tx.cli_enqueue_message(&from, &third, "same", &text, &c)
                .await,
            Err(CoreError::Conflict)
        );
        let q = tx.cli_queue("second", &c).await.unwrap();
        assert_eq!(q["entries"].as_array().unwrap().len(), 1);
        let head = &q["entries"][0];
        let prompt = field(head, "text").unwrap();
        assert!(prompt.starts_with(NOTICE) && prompt.contains(from_id) && prompt.ends_with(&text));
        for action in ["queue/steer", "queue/edit"] {
            assert!(
                tx.cli_edit(
                    action,
                    &json!({"entryId":head["id"],"expectedVersion":1,"text":"edit"}),
                    &c
                )
                .await
                .is_err()
            );
        }
        let QueueAutoContextPeek::SkipEntry(candidate) =
            tx.cli_auto_context_peek("d:pi:two", &c).await.unwrap()
        else {
            panic!("agent message must not trigger human memory recall");
        };
        let first = FirstSendPrefix {
            candidate: &candidate,
            prefix: Some("private"),
        };
        let (op, outcome) = tx
            .cli_claim_with_prefix("d:pi:two", socket, Some("rpc"), &c, Some(&first))
            .await
            .unwrap();
        let op = op.unwrap();
        assert_eq!(outcome, ClaimAutoContext::Preserve);
        assert_eq!(op.args["text"], prompt);
        let (actor, human): (String, bool) = sqlx::query_as(
            "SELECT created_by,args_json::jsonb ? 'human'
            FROM app.cli_agent_ops WHERE wid=app.current_wid() AND id=$1",
        )
        .bind(op.id)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(actor, format!("agent:{from_id}"));
        assert!(!human && !recovery::human(&actor));
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn reject_ineligible_sessions_by_board_and_full_key() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = job(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        super::super::postgres_tests::connect(&mut tx, Uuid::new_v4()).await;
        assert!(tx.cli_message_peer("second").await.is_ok());
        tx.commit().await.unwrap();

        // Roll back every mutation so each signal is exercised independently.
        for mutation in [
            "UPDATE app.cli_agent_sessions SET hidden=1 WHERE wid=app.current_wid()",
            "UPDATE app.cli_agent_sessions SET derived=true WHERE wid=app.current_wid()",
            "UPDATE app.cli_agent_sessions SET state='stopped' WHERE wid=app.current_wid()",
            "UPDATE app.cli_agent_sessions SET live_in='terminal' WHERE wid=app.current_wid()",
            "UPDATE app.cli_agent_ops SET status='failed' WHERE wid=app.current_wid()",
            "UPDATE app.cli_agent_ops SET args_json='{\"forkFrom\":\"source\"}' WHERE wid=app.current_wid()",
            "UPDATE app.cli_agent_ops SET args_json='invalid' WHERE wid=app.current_wid()",
            "UPDATE app.cli_agent_workbench SET kind='side' WHERE wid=app.current_wid()",
            "UPDATE app.cli_agent_workbench SET kind='worker' WHERE wid=app.current_wid()",
            "UPDATE app.cli_agent_workbench SET deleted_at=2 WHERE wid=app.current_wid()",
            "UPDATE app.cli_agent_workbench SET archived=1 WHERE wid=app.current_wid()",
            "UPDATE app.cli_agent_workbench SET pending_handoff_json='pending' WHERE wid=app.current_wid()",
            "INSERT INTO app.cli_board_changes(wid,workbench_id,source,version) VALUES(app.current_wid(),'second','switch',1)",
            "INSERT INTO app.group_cli_sessions VALUES(app.current_wid(),'d:pi:two','group')",
            "INSERT INTO app.bot_cli_sessions VALUES(app.current_wid(),'d:pi:two','ws','owner','bot','linked',1)",
        ] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            sqlx::query(mutation).execute(tx.connection()).await.unwrap();
            for target in ["second", "d:pi:two"] {
                assert_eq!(tx.cli_message_peer(target).await, Err(CoreError::NotFound), "{mutation}");
            }
        }
    }).await;
}

#[tokio::test]
async fn pending_messages_cannot_follow_rebinding_or_worker_reuse() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = job(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store,&ctx,&fence,SEED).await;
        let socket = Uuid::new_v4();
        let c = WorkspaceCipher::from_workspace_key(&[19;32]).unwrap();
        let mut tx = store.write(&ctx,&fence).await.unwrap();
        super::super::postgres_tests::connect(&mut tx,socket).await;
        let from = tx.cli_message_peer("other:pi:one").await.unwrap();
        let to = tx.cli_message_peer("second").await.unwrap();
        assert!(tx.cli_enqueue_message(&from,&to,"before","old",&c).await.unwrap());
        tx.cli_continue_board("second",1,"d:pi:two","d:pi:new",None,&c).await.unwrap();
        assert!(tx.cli_message_peer("d:pi:two").await.is_err());
        assert!(tx.cli_queue("second",&c).await.unwrap()["entries"].as_array().unwrap().is_empty());
        let new = tx.cli_message_peer("second").await.unwrap();
        assert_eq!(new["key"],"d:pi:new");
        assert_eq!(tx.cli_enqueue_message(&from,&new,"before","old",&c).await,Err(CoreError::Conflict));
        assert!(tx.cli_enqueue_message(&from,&new,"after","new",&c).await.unwrap());
        sqlx::query("UPDATE app.cli_agent_sessions SET account_id='another' WHERE wid=app.current_wid() AND key='d:pi:new'")
            .execute(tx.connection()).await.unwrap();
        assert!(tx.cli_claim("d:pi:new",socket,Some("rpc"),&c).await.unwrap().is_none());
        let new = tx.cli_message_peer("second").await.unwrap();
        assert_eq!(tx.cli_enqueue_message(&from,&new,"after","new",&c).await,Err(CoreError::Conflict));
        assert!(tx.cli_enqueue_message(&from,&new,"later","message",&c).await.unwrap());
        sqlx::query("UPDATE app.cli_agent_ops SET created_by='team:run:worker' WHERE wid=app.current_wid() AND session_key='d:pi:two'")
            .execute(tx.connection()).await.unwrap();
        assert!(tx.cli_message_peer("second").await.is_err());
        assert!(tx.cli_claim("d:pi:new",socket,Some("rpc"),&c).await.unwrap().is_none());
        assert!(tx.cli_queue("second",&c).await.unwrap()["entries"].as_array().unwrap().is_empty());
        tx.commit().await.unwrap();
    }).await;
}

#[tokio::test]
async fn owner_steer_without_turn_number_expires_when_core_observes_end() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = job(db.wid).await;
        let fence = ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,SEED).await;
        db.seed(&store,&ctx,&fence,"
            UPDATE app.cli_agent_sessions SET state='running' WHERE wid=app.current_wid() AND key='d:pi:two';
            INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
            VALUES(app.current_wid(),'guide','d','d:pi:two','steer','{}','succeeded','user',100);
            INSERT INTO app.cli_session_attention(wid,session_key,workspace_id,owner_user_id,turn_ended_at)
            VALUES(app.current_wid(),'d:pi:two','ws','owner',50);").await;
        let c = WorkspaceCipher::from_workspace_key(&[19;32]).unwrap();
        let mut tx = store.write(&ctx,&fence).await.unwrap();
        let sender = json!({"key":"d:pi:two","workbenchId":"second"});
        let entry = c.encrypt_json(&json!({"actor":"user","ownerMessage":"match"})).unwrap();
        sqlx::query("INSERT INTO app.cli_agent_outbox(wid,id,workbench_id,session_key,seq,client_message_id,request_id,body,delivery,status,op_id,created_at,updated_at)
            VALUES(app.current_wid(),'input','second','d:pi:two',1,'c','r',$1,'steer','confirmed','guide',100,100)")
            .bind(entry).execute(tx.connection()).await.unwrap();
        let proofs = ["match".to_owned()];
        assert!(tx.cli_take_message_instruction(&sender,&proofs,"first",&c).await.unwrap());
        assert!(!tx.cli_take_message_instruction(&sender,&proofs,"second",&c).await.unwrap());
        sqlx::query("UPDATE app.cli_session_attention SET turn_ended_at=101 WHERE wid=app.current_wid() AND session_key='d:pi:two'")
            .execute(tx.connection()).await.unwrap();
        assert!(!tx.cli_take_message_instruction(&sender,&proofs,"first",&c).await.unwrap());
    }).await
}
