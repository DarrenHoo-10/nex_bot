//! Broker boundary with real authorization, savepoints, claims and receipts.
use super::*;
use core_domain::domains::approvals::{Decision, Via};
use core_store::{domains::runtime::bridge::Workspace, postgres::Attempt};

async fn fixture(db: &Database) -> (Driver, Workspace) {
    // policy_json from fixtures/D06/import.sql (no inheritDefaults key).
    let seed = format!(
        r#"{}
    INSERT INTO app.bot_policies VALUES(app.current_wid(),'b','personal','local-owner','{{"tools":[]}}','allow_scoped',2);
    INSERT INTO app.agent_approval_settings VALUES(app.current_wid(),'b','standard',1);
    INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
    INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,version)
       VALUES(app.current_wid(),'session','personal','local-owner','native-v1',9999999999999,1);
    INSERT INTO app.client_sessions(wid,session_id,name) VALUES(app.current_wid(),'session','test');
    UPDATE app.tasks SET authorized_session_id='session' WHERE id='t';
    INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version)
      VALUES(app.current_wid(),'d','personal','local-owner','test','linux','1','bound','[]',1,1);
    INSERT INTO app.device_local_grants(wid,device_id,local_grant_id,workspace_id,owner_user_id,policy_version,scope_json,status,reported_at)
      VALUES(app.current_wid(),'d','shared','personal','local-owner',7,'{{}}','active',1);
    "#,
        FIXTURE.replace("'fixture'", "'local-owner'")
    );
    let mut d = seeded_driver(db, &seed).await;
    let (ctx, ports) = crate::compose::tools::fixture_workspace(d.store.clone(), db.wid).await;
    d.ctx = ctx;
    (d, ports)
}

async fn approve(d: &Driver, ports: &Workspace, args: Value) -> Run {
    let (run, intent) = proposal_args(d, args).await;
    let mut tx = d.tx().await;
    assert!(matches!(
        tx.propose(&run, &intent, ports).await.unwrap(),
        Reply::Pending(PendingState::Approval)
    ));
    tx.commit().await.unwrap();
    let mut tx = d.tx().await;
    let pending = tx.pending_approvals().await.unwrap();
    assert_eq!(pending.len(), 1);
    let approval = &pending[0];
    let decision = Decision {
        id: approval["id"].as_str().unwrap(),
        hash: approval["argument_hash"].as_str().unwrap(),
        allow: true,
        remember: false,
        discuss: false,
        session: "session",
        via: Via::Owner,
    };
    tx.decide_approval(&ports.bridge(), &decision)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    run
}

async fn claim(d: &Driver) -> (PgWrite, Attempt) {
    let mut tx = d.tx().await;
    let a = tx.claim_due(TOOLS, 1).await.unwrap().pop().unwrap();
    tx.commit().await.unwrap();
    (d.tx().await, a)
}

async fn secret_ref(d: &Driver, ports: &Workspace, text: &str) -> String {
    // The different URL origin requires one-shot approval even for GET/HEAD.
    let body = json!({
        "scene":"test",
        "form":{"fields":[
            {"key":"lines","label":"Text","type":"multiline"},
            {"key":"site","label":"Site","type":"url"}
        ]},
        "values":{"lines":text,"site":"https://example.com/"}
    });
    let mut tx = d.tx().await;
    let item = tx
        .vault_create(
            &ports.vault,
            &body,
            "user",
            &core_store::domains::vault::Audit::app("user", None),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    format!("{{{{secret:{}.lines}}}}", item["id"].as_str().unwrap())
}

#[tokio::test]
async fn remembered_device_rule_rechecks_the_pinned_resource_version() {
    for change in [
        None,
        Some("UPDATE app.device_local_grants SET policy_version=8"),
        Some("UPDATE app.device_local_grants SET status='revoked'"),
        Some("DELETE FROM app.agent_approval_rules"),
    ] {
        isolated(move |db| async move {
            let (d, ports) = fixture(&db).await;
            db.seed(&d.store, &d.ctx, &d.fence,
                "INSERT INTO app.agent_approval_rules VALUES(app.current_wid(),'rule','b','device.exec','d','',2,7,1)"
            ).await;
            let (run, intent) = proposal(&d, "device.exec").await;
            let mut tx = d.tx().await;
            assert!(matches!(
                tx.propose(&run, &intent, &ports).await.unwrap(),
                Reply::Pending(PendingState::Executing)
            ));
            tx.commit().await.unwrap();
            if let Some(sql) = change {
                db.seed(&d.store, &d.ctx, &d.fence, sql).await;
            }
            let (mut tx, attempt) = claim(&d).await;
            let send = tx.begin_effect(&attempt, &ports).await.unwrap();
            tx.commit().await.unwrap();
            assert_eq!(send.is_some(), change.is_none());
            let status: String = sqlx::query_scalar("SELECT status FROM app.tool_calls WHERE id='call'")
                .fetch_one(&db.admin).await.unwrap();
            assert_eq!(status, if change.is_none() { "executing" } else { "rejected" });
        }).await;
    }
}

#[tokio::test]
async fn interrupted_device_has_the_consumed_effect_and_is_never_retried() {
    isolated(|db| async move {
        let (d, ports) = fixture(&db).await;
        approve(
            &d,
            &ports,
            json!({"action":"device.exec","deviceId":"d","command":"fixture"}),
        )
        .await;
        let (mut tx, attempt) = claim(&d).await;
        let op = tx.begin_effect(&attempt, &ports).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let mut tx = d.tx().await;
        assert!(matches!(
            tx.begin_effect(&attempt, &ports).await,
            Err(CoreError::StaleFence)
        ));
        drop(tx);
        let mut tx = d.tx().await;
        tx.settle_tool_effect(&attempt, &op, Dispatch::Unknown, &ports)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = d.tx().await;
        assert!(matches!(
            tx.begin_effect(&attempt, &ports).await,
            Err(CoreError::StaleFence)
        ));
        drop(tx);
        let mut tx = d.tx().await;
        let interrupted = tx.interrupted_device("call", &attempt.key).await.unwrap();
        assert_eq!(interrupted["outcome"], "interrupted");
        tx.recover_effects().await.unwrap();
        assert!(tx.claim_due(TOOLS, 1).await.unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn failed_local_action_keeps_consumption_outside_its_savepoint() {
    isolated(|db| async move {
        let (d, ports) = fixture(&db).await;
        approve(
            &d,
            &ports,
            json!({"action":"skill.delete","skillId":"absent","expectedVersion":1}),
        )
        .await;
        let (mut tx, attempt) = claim(&d).await;
        assert!(tx.begin_effect(&attempt, &ports).await.unwrap().is_none());
        tx.commit().await.unwrap();
        let terminal: bool = sqlx::query_scalar(
            "SELECT a.status='consumed' AND a.effect_key IS NULL AND c.status='failed'
             FROM app.approvals a JOIN app.tool_calls c ON c.id=a.tool_call_id WHERE c.id='call'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(terminal);
    })
    .await;
}

#[tokio::test]
async fn revoked_device_closes_the_unconsumed_approval() {
    isolated(|db| async move {
        let (d, ports) = fixture(&db).await;
        approve(
            &d,
            &ports,
            json!({"action":"device.exec","deviceId":"d","command":"fixture"}),
        )
        .await;
        db.seed(
            &d.store,
            &d.ctx,
            &d.fence,
            "UPDATE app.device_local_grants SET status='revoked'",
        )
        .await;
        let (mut tx, attempt) = claim(&d).await;
        assert!(tx.begin_effect(&attempt, &ports).await.unwrap().is_none());
        tx.commit().await.unwrap();
        let status: String =
            sqlx::query_scalar("SELECT status FROM app.approvals WHERE tool_call_id='call'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(status, "cancelled");
    })
    .await;
}

#[tokio::test]
async fn only_proven_unsent_reads_can_reuse_the_approved_effect() {
    for method in ["GET", "HEAD", "POST"] {
        isolated(move |db| async move {
            let (d, ports) = fixture(&db).await;
            let header = secret_ref(&d, &ports, "fixture-text").await;
            approve(&d, &ports, json!({"action":"web.fetch","url":"https://example.org/",
                "method":method,"headers":{"X-Test":header}})).await;
            let (mut tx, attempt) = claim(&d).await;
            let op = tx.begin_effect(&attempt, &ports).await.unwrap().unwrap();
            assert!(ports.outbound(&mut tx, &op).await.unwrap().is_some());
            tx.commit().await.unwrap();
            let mut tx = d.tx().await;
            tx.settle_tool_effect(&attempt, &op, Dispatch::NotExecuted, &ports).await.unwrap();
            tx.commit().await.unwrap();
            let (key, status): (String, String) = sqlx::query_as(
                "SELECT a.effect_key,c.status FROM app.approvals a JOIN app.tool_calls c ON c.id=a.tool_call_id
                 WHERE c.id='call' AND a.status='consumed'"
            ).fetch_one(&db.admin).await.unwrap();
            assert_eq!(key, attempt.key.as_str());
            if method == "POST" {
                assert_eq!(status, "cancelled");
                return;
            }
            assert_eq!(status, "ready");
            // The first retry becomes eligible after one second. The outbox
            // deliberately rejects an in-place ready -> ready update.
            tokio::time::sleep(Duration::from_millis(1050)).await;
            let (mut tx, again) = claim(&d).await;
            assert_eq!(attempt.key.as_str(), again.key.as_str());
            assert_ne!(attempt.attempt_id, again.attempt_id);
            let second = tx.begin_effect(&again, &ports).await.unwrap().unwrap();
            assert!(ports.outbound(&mut tx, &second).await.unwrap().is_some());
            tx.commit().await.unwrap();
        }).await;
    }
}

#[tokio::test]
async fn imported_policy_preserves_actions_and_rechecks_phone_client() {
    isolated(|db| async move {
        let (d, ports) = fixture(&db).await;
        let (run, intent) = proposal_args(&d, json!({"action":"tool.search"})).await;
        for (change, live) in [
            ("", true),
            ("INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,
                  task_id,sender_session_id,client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
                VALUES(app.current_wid(),'i2','personal','local-owner','b','c','t','sender','client2',2,
                  'steer','{}',repeat('b',64),'accepted',101)", false),
            ("INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,version)
                VALUES(app.current_wid(),'sender','personal','local-owner','native-v1',9999999999999,1);
              INSERT INTO app.client_sessions(wid,session_id,name) VALUES(app.current_wid(),'sender','test')", true),
            ("UPDATE app.client_sessions SET name='' WHERE session_id='session'", false),
            ("UPDATE app.client_sessions SET name='test' WHERE session_id='session'", true),
            ("UPDATE app.user_sessions SET revoked_at=10 WHERE id='sender'", false),
            (r#"INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,
                  task_id,sender_session_id,client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
                VALUES(app.current_wid(),'i3','personal','local-owner','b','c','t','session','client3',3,
                  'steer','{"role":"system"}',repeat('c',64),'accepted',102)"#, false),
        ] {
            if !change.is_empty() {
                db.seed(&d.store, &d.ctx, &d.fence, change).await;
            }
            let mut tx = d.tx().await;
            let grants = ports
                .authorize(&mut tx, &run, &intent)
                .await
                .unwrap()
                .grants;
            for name in ["tool.search", "ask.connect", "plan.propose", "todo.save"] {
                assert!(grants.permits(name).unwrap(), "{name}");
            }
            assert_eq!(grants.permits("device.phone").unwrap(), live, "{change}");
            tx.commit().await.unwrap();
        }
    })
    .await;
}

#[tokio::test]
async fn invalid_prepared_material_fails_once_before_network_io() {
    for oversized in [false, true] {
        isolated(move |db| async move {
            let (d, ports) = fixture(&db).await;
            let mut args = json!({"action":"web.fetch","url":"https://example.org/"});
            if oversized {
                let reference = secret_ref(&d, &ports, &"a".repeat(8192)).await;
                args["method"] = json!("POST");
                args["body"] = json!(reference.repeat(257));
            } else {
                let reference = secret_ref(&d, &ports, "line\r\nbreak").await;
                args["headers"] = json!({"X-Test":reference});
            }
            approve(&d, &ports, args).await;
            let (mut tx, attempt) = claim(&d).await;
            let op = tx.begin_effect(&attempt, &ports).await.unwrap().unwrap();
            assert!(matches!(
                prepare_outbound(&mut tx, &attempt, &op, &ports).await.unwrap(),
                Preparation::Settled
            ));
            tx.commit().await.unwrap();
            let terminal: bool = sqlx::query_scalar(
                "SELECT c.status='failed' AND o.attempts=1 AND o.state='sent'
                   AND a.status='consumed' AND a.effect_key=o.effect_key
                   AND EXISTS(SELECT FROM app.runtime_receipt WHERE kind='tool' AND request_id=o.attempt_id::text)
                   AND NOT EXISTS(SELECT FROM app.vault_events WHERE tool_call_id=c.id)
                 FROM app.tool_calls c JOIN app.outbox o ON o.effect_key=c.effect_key
                 JOIN app.approvals a ON a.tool_call_id=c.id WHERE c.id='call'"
            ).fetch_one(&db.admin).await.unwrap();
            assert!(terminal);
            let mut tx = d.tx().await;
            tx.recover_effects().await.unwrap();
            assert!(tx.claim_due(TOOLS, 1).await.unwrap().is_empty());
        }).await;
    }
}

#[tokio::test]
async fn private_group_send_preserves_history_job_scope_and_live_deltas() {
    use crate::domains::sync_push::tests::{fixture_streams, sse_frames};
    use contracts::jobs::Reader as _;
    use futures_util::StreamExt;

    isolated(|db| async move {
        let (mut d, ports) = fixture(&db).await;
        db.seed(&d.store, &d.ctx, &d.fence,
            "INSERT INTO app.native_groups VALUES(app.current_wid(),'g','group','{}',1,0,0,0,NULL,NULL);
             INSERT INTO app.group_members(wid,group_id,bot_id,position,manager)
             VALUES(app.current_wid(),'g','b',1,1)").await;
        let (run, intent) = proposal_args(&d, json!({
            "action":"group.send","groupId":"g","content":"hello"
        })).await;
        let mut tx = d.tx().await;
        assert!(matches!(tx.propose(&run, &intent, &ports).await.unwrap(),
            Reply::Pending(PendingState::Executing)));
        tx.commit().await.unwrap();
        let (mut tx, attempt) = claim(&d).await;
        assert!(tx.begin_effect(&attempt, &ports).await.unwrap().is_none());
        // Lose the transaction after the local mutation and receipt.
        // The same unexpired claim can still commit exactly one of each.
        drop(tx);
        let rolled_back: bool = sqlx::query_scalar(
            "SELECT o.state='claimed' AND o.attempts=0 AND c.status='ready'
               AND NOT EXISTS(SELECT FROM app.group_messages WHERE group_id='g')
               AND NOT EXISTS(SELECT FROM app.runtime_receipt WHERE kind='tool')
             FROM app.outbox o JOIN app.tool_calls c USING(wid,effect_key) WHERE c.id='call'")
            .fetch_one(&db.admin).await.unwrap();
        assert!(rolled_back);
        let mut tx = d.tx().await;
        assert!(tx.begin_effect(&attempt, &ports).await.unwrap().is_none());
        tx.commit().await.unwrap();
        let committed: bool = sqlx::query_scalar(
            "SELECT state='sent' AND attempts=1
               AND (SELECT count(*) FROM app.group_messages WHERE group_id='g')=1
               AND EXISTS(SELECT FROM app.runtime_receipt WHERE kind='tool' AND request_id=$1)
             FROM app.outbox WHERE attempt_id=$2")
            .bind(attempt.attempt_id.to_string()).bind(attempt.attempt_id)
            .fetch_one(&db.admin).await.unwrap();
        assert!(committed);

        let owner = core_store::domains::finance::fixture::context(db.wid).await;
        let mut read = d.store.read(&owner).await.unwrap();
        assert!(matches!(read.lookup_tool(&run, "call").await.unwrap(),
            Reply::Result(result) if result.outcome == ToolOutcome::Succeeded));
        let entry = read.search_history("b", "entry:proposal", &ports).await.unwrap();
        assert_eq!(entry[0]["id"], "proposal");
        assert!(!ports.bridge().facts(&mut read, "c", Some("t"), None).await.unwrap().external_group);
        drop(read);

        let (sync, app) = fixture_streams(d.store.clone(), owner, None);
        d.sync = Some(sync);
        Arc::get_mut(&mut d.engine).unwrap().ports = Arc::new(ports);
        let mut frames = sse_frames(app).await;
        assert!(frames.next().await.unwrap().unwrap().starts_with(b"id: "));
        d.process(&run, RunEvent::Message(Frame {
            v: VERSION,
            run: run.id.clone(),
            generation: run.generation as u64,
            seq: 2,
            request_id: None,
            message: Message::TextDelta { offset: 0, text: "private reply".into() },
        }), &call()).await.unwrap();
        let frame = timeout(Duration::from_secs(2), frames.next()).await.unwrap().unwrap().unwrap();
        assert!(frame.starts_with(b"event: delta\n"));
        assert!(String::from_utf8_lossy(&frame).contains("private reply"));
    }).await;
}

#[tokio::test]
async fn queued_feishu_group_survives_deep_jobs_but_not_broken_lineage() {
    use contracts::jobs::Reader as _;
    use core_domain::domains::runtime::source::Source;
    isolated(|db| async move {
        let (d, ports) = fixture(&db).await;
        db.seed(&d.store, &d.ctx, &d.fence, r#"
            INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
             VALUES(app.current_wid(),'c','b','public','{"channel":"feishu","chatType":"group"}',1);
            INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id,task_id)
             VALUES(app.current_wid(),'m','personal','b','local-owner',1,'user','message','inbound','question',1,'c','t');
            INSERT INTO app.agent_topic_inputs(wid,bot_id,client_id,request_hash,conversation_id,message_id,content,session_id,task_id,status)
             VALUES(app.current_wid(),'b','queued',repeat('f',64),'c','m','question','session','t','accepted');
            INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,client_id,created_at,state,conversation_id)
             VALUES(app.current_wid(),'a','g','m','group','member','queued',1,'routed','c');
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
             SELECT app.current_wid(),'child'||i,'b','local-owner','open','personal' FROM generate_series(1,11) i;
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id)
             SELECT app.current_wid(),'job'||i,'b','local-owner','child'||i,'queued',1,100,'personal' FROM generate_series(1,10) i;
            INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,origin_task_id,title,brief_json,source_key,created_at)
             SELECT app.current_wid(),'j'||i,'b','child'||i,CASE WHEN i=1 THEN 't' ELSE 'job'||(i-1) END,
              'title','{}','key'||i,i FROM generate_series(1,10) i;
        "#).await;
        let bridge = ports.bridge();
        let mut read = d.store.read(&d.ctx).await.unwrap();
        for task in ["t", "job10"] {
            let ctx = bridge.context(&mut read, task).await.unwrap();
            assert_eq!(ctx.source, Source::ChannelOther);
            assert!(ctx.external && !ctx.private);
            assert_eq!(read.feishu_origin(task).await.unwrap().unwrap()["message_id"], "m");
        }
        drop(read);
        for sql in [
            "INSERT INTO app.agent_topic_children VALUES(app.current_wid(),'child3','child11')",
            "DELETE FROM app.agent_topic_children; UPDATE app.agent_jobs SET origin_task_id='job10' WHERE id='j1'",
        ] {
            db.seed(&d.store, &d.ctx, &d.fence, sql).await;
            let mut read = d.store.read(&d.ctx).await.unwrap();
            assert_eq!(bridge.context(&mut read, "job10").await.unwrap().source, Source::Unknown);
        }
    }).await;
}

#[path = "tests/source_matrix.rs"]
mod source_matrix;

#[path = "tests/tool_claims.rs"]
mod tool_claims;

#[tokio::test]
async fn busy_prompt_reader_falls_back_to_a_fenced_permit_once() {
    use core_store::domains::runtime::bridge::PromptCache;

    isolated(|db| async move {
        let (mut d, ports) = fixture(&db).await;
        d.vault = Some(ports.vault.clone());
        let (run, _) = d.claim(false).await;
        let permit = |key: &str| {
            RunEvent::Message(Frame {
                v: VERSION,
                run: run.id.clone(),
                generation: run.generation as u64,
                seq: 1,
                request_id: Some(key.into()),
                message: Message::ModelPermitRequest {
                    model: "mock".into(),
                    purpose: Purpose::Answer,
                    max_tokens: 128,
                },
            })
        };
        // Fail only the isolated reader's setup. The normal writer still
        // executes bind_writer and all lease, generation and grant checks.
        sqlx::raw_sql(
            "CREATE OR REPLACE FUNCTION control.check_read(c uuid,n bigint,b uuid) RETURNS void
             LANGUAGE plpgsql AS $$ BEGIN RAISE SQLSTATE '55P03'; END $$",
        )
        .execute(&db.admin)
        .await
        .unwrap();
        PromptCache::scope(async {
            assert!(PromptCache::needs_refresh());
            let reply = d
                .process(&run, permit("live"), &call())
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(reply.message, Message::ModelPermit { .. }));
            assert!(!PromptCache::needs_refresh());
        })
        .await;
        db.seed(
            &d.store,
            &d.ctx,
            &d.fence,
            "UPDATE app.tasks SET run_generation=run_generation+1 WHERE id='t'",
        )
        .await;
        PromptCache::scope(async {
            assert!(matches!(
                d.process(&run, permit("stale"), &call()).await,
                Err(CoreError::StaleFence)
            ));
        })
        .await;
        let once: bool = sqlx::query_scalar(
            "SELECT count(*)=1 AND min(request_key)='live' FROM app.model_invocations",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(once);
    })
    .await;
}

#[tokio::test]
async fn checkpoint_shutdown_during_registration_is_not_database_contention() {
    isolated(|db| async move {
        let d = driver(&db).await;
        let (run, start) = d.claim(false).await;
        let snapshot = d
            .store
            .read(&d.ctx)
            .await
            .unwrap()
            .load_run(&run, start)
            .await
            .unwrap()
            .history;
        let event = RunEvent::Checkpoint {
            seq: 1,
            request_id: "stop".into(),
            id: "stop".into(),
            snapshot: Box::new(snapshot),
        };
        let mut request = call();
        request.cancel = d.stop.child_token();
        // Poll the write first and stop at its first database wait.
        let (result, ()) = tokio::join!(
            biased;
            d.process(&run, event, &request),
            async { d.stop.cancel() }
        );
        assert!(matches!(result, Err(CoreError::ServiceStopping)));
        let empty: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS(SELECT FROM app.runtime_receipt WHERE request_id='stop')",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(empty);
    })
    .await;
}
