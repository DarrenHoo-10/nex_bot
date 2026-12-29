//! The CLI and assistant must not expose a command before G can route it.
use super::super::*;
use core_domain::domains::todos::nex::linux_command;
use core_store::{ReadTx, Store};

pub(super) fn prepare<'a>(
    services: &'a Services,
    workspace: &'a Workspace,
    tx: &'a mut PgWrite,
    op: &'a Operation,
) -> Pending<'a, Outbound> {
    issue(services.store.clone(), workspace, tx, op)
}
fn issue<'a>(
    store: PgStore,
    workspace: &'a Workspace,
    tx: &'a mut PgWrite,
    op: &'a Operation,
) -> Pending<'a, Outbound> {
    Box::pin(async move {
        // D08 has already checked source, risk metadata, grant and task.
        if op.action != "device.linux_command"
            || op.args.get("action").and_then(Value::as_str) != Some(op.action.as_str())
        {
            return Err(CoreError::Forbidden);
        }
        let ctx = tx.context().clone();
        let epoch = tx.fence().epoch();
        let caller = workspace.linux_issuer(tx, op, epoch).await?;
        let workspace = workspace.clone();
        let id = op.call_id.clone();
        let op = Operation {
            call_id: id.clone(),
            task: op.task.clone(),
            action: op.action.clone(),
            args: op.args.clone(),
            hash: op.hash.clone(),
            target: op.target.clone(),
            version: op.version,
        };
        if tx
            .accept_delivery(
                "device.linux_command",
                &id,
                core_domain::access::RequestHash::of(op.hash.as_bytes()),
                &id,
            )
            .await?
            .is_some()
        {
            return Err(CoreError::Conflict);
        }
        let ticket = tx.pairing_code("").await?;
        let expires = ticket.expires();
        let send: Outbound = Box::new(move |call| {
            Box::pin(async move {
                let check = async || {
                    call.check()?;
                    let mut read = store.read(&ctx).await?;
                    if workspace.linux_issuer(&mut read, &op, epoch).await? != caller {
                        return Err(CoreError::Forbidden);
                    }
                    call.check()
                };
                let confirmed = async {
                    check().await?;
                    let code =
                        domains::devices::confirmed_pairing(&store, &ctx, ticket, &call).await?;
                    check().await?;
                    linux_command(&workspace.origin, &code)
                }
                .await;
                // This operation only discloses a command. A failed wait cannot
                // run the command; directory reconciliation owns the remote effect.
                match confirmed {
                    Ok(command) => Ok(delivered(
                        id,
                        json!({"command":command,"expiresAt":expires,"validMinutes":10,
                    "usage":"用 device.exec 在一台能 SSH 到该服务器的在线电脑上执行 ssh <主机> '<command>'，或在服务器上直接运行；命令只能用一次。注意：工具卡片与后续轮次历史都会自动隐藏 command，用户无法从工具结果复制；如果没有在线设备或用户要求直接提供命令，必须在当前回复正文中完整写出 command 原文"}),
                    )),
                    Err(error) => Ok(failed(id, error)),
                }
            })
        });
        Ok(send)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::domains::{
        devices::Auxiliary,
        runtime::{Intent, Run, TOOLS},
        sync_push::now_ms,
    };
    use core_store::postgres::fixture::Database;
    use core_store::{
        WriteTx,
        postgres::{
            Outcome,
            fixture::{call, isolated},
        },
    };
    use core_wire::runner::v1::ToolCall;
    #[tokio::test]
    async fn device_pair_tool_withholds_unconfirmed_command() {
        async fn run(db: Database) {
            let store = db.store().await;
            let (ctx, workspace) =
                super::super::super::fixture_workspace(store.clone(), db.wid).await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let until = now_ms() + 300_000;
            db.seed(&store,&ctx,&fence,&format!(r#"
        INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
        INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
        INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
        INSERT INTO app.user_sessions VALUES(app.current_wid(),'session','personal','local-owner','native-v1',{until},NULL,1);
        INSERT INTO app.client_sessions VALUES(app.current_wid(),'session','Test client',NULL);
        INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','local-owner','active');
        INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id) VALUES(app.current_wid(),'b','local-owner','personal') ON CONFLICT DO NOTHING;
        INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version)
          VALUES(app.current_wid(),'b','personal','local-owner','{{"inheritDefaults":true}}','ask',1);
        INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id,next_input_seq)
          VALUES(app.current_wid(),'c','b','local-owner','open','personal',2);
        INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
          VALUES(app.current_wid(),'runtime','personal','local-owner','c','b','r','1','1','active',100);
        INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id,run_generation,authorized_session_id)
          VALUES(app.current_wid(),'task','b','local-owner','c','running',1,{until},'personal',1,'session');
        INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key) VALUES(app.current_wid(),'task','b','owner','owner-task:task');
        INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
          VALUES(app.current_wid(),'run','task','personal','local-owner','c','b','runtime',1,'worker','conn',1,'model','active',1);
        INSERT INTO app.session_event(wid,conversation_id,seq,event_id,schema_version,kind,payload,created_ms)
          VALUES(app.current_wid(),'c',0,'root',1,'session_start','{{"model":"mock"}}',0);
        INSERT INTO app.session_branch VALUES(app.current_wid(),'c','main','root','root');
        INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,model,pending_input_ids) VALUES(app.current_wid(),'c',0,'root','mock','{{}}');
        INSERT INTO app.run_lease(wid,conversation_id,run_id,generation,task_id,runtime_id,owner_epoch,checkpoint_id,through,deadline_ms,created_ms)
          VALUES(app.current_wid(),'c','run',1,'task','runtime',{},'cp',0,{until},1);
        INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,sender_session_id,client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
          VALUES(app.current_wid(),'i','personal','local-owner','b','c','task','session','client',1,'start','{{"text":"fixture"}}',repeat('a',64),'accepted',100);"#,fence.epoch())).await;
            let task = Run {
                id: "run".into(),
                generation: 1,
                task: Some("task".into()),
                bot: "b".into(),
                conversation: "c".into(),
                runtime: "runtime".into(),
                deadline: until,
                through: 0,
            };

            let action = "device.linux_command";
            assert!(workspace.tools.rule(action).unwrap().remote);
            for mode in ["timeout", "confirmed", "revoked", "cancelled", "generation"] {
                let id = Uuid::new_v4().to_string();
                let proposal = ToolCall {
                    call_id: id.clone(),
                    provider_id: id.clone(),
                    name: "broker".into(),
                    arguments: json!({"action":action,"risk":"standard"})
                        .as_object()
                        .unwrap()
                        .clone(),
                };
                let event = serde_json::to_string(&proposal).unwrap();
                db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms)
                    SELECT app.current_wid(),'c',max(seq)+1,'{id}',max(event_id) FILTER(WHERE seq=0),1,'tool_request','{event}',1 FROM app.session_event WHERE conversation_id='c';
                    INSERT INTO app.runtime_proposal(wid,call_id,conversation_id,event_id,task_id,provider_id)
                    VALUES(app.current_wid(),'{id}','c','{id}','task','{id}')")).await;
                let intent = Intent {
                    arguments: proposal.arguments.clone(),
                    action: action.into(),
                    event: id.clone(),
                    call: proposal,
                };
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                tx.propose(&task, &intent, &workspace).await.unwrap();
                tx.commit().await.unwrap();
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                let broker = tx
                    .claim_due(TOOLS, 1)
                    .await
                    .unwrap()
                    .pop()
                    .expect("broker call");
                tx.commit().await.unwrap();
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                let op = tx.begin_effect(&broker, &workspace).await.unwrap().unwrap();
                let send = issue(store.clone(), &workspace, &mut tx, &op)
                    .await
                    .unwrap();
                assert!(matches!(
                    issue(store.clone(), &workspace, &mut tx, &op).await,
                    Err(CoreError::Conflict)
                ));
                tx.commit().await.unwrap();
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                let (attempt, kind) = tx.take_directory(None).await.unwrap().unwrap();
                let Auxiliary::PairDirectory { registration, .. } = kind else {
                    panic!("not a pairing")
                };
                let proof = registration.receipt(db.wid, attempt.key.as_str(), true);
                tx.commit().await.unwrap();
                let mut deadline = call();
                if mode == "timeout" {
                    deadline.deadline =
                        tokio::time::Instant::now() + std::time::Duration::from_millis(150);
                }
                if mode == "cancelled" {
                    deadline.cancel.cancel();
                }
                let finish = async {
                    if mode == "timeout" {
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(55)).await;
                    if mode == "revoked" {
                        db.seed(
                            &store,
                            &ctx,
                            &fence,
                            "UPDATE app.user_sessions SET revoked_at=42 WHERE id='session'",
                        )
                        .await;
                    }
                    if mode == "generation" {
                        db.seed(
                            &store,
                            &ctx,
                            &fence,
                            "UPDATE app.tasks SET run_generation=run_generation+1 WHERE id='task'",
                        )
                        .await;
                    }
                    let mut tx = store.write(&ctx, &fence).await.unwrap();
                    tx.finish(&attempt, Outcome::Sent(&proof)).await.unwrap();
                    tx.commit().await.unwrap();
                };
                let (reply, ()) = tokio::join!(send(deadline), finish);
                let Dispatch::Delivered(reply) = reply.unwrap() else {
                    panic!("expected a reply")
                };
                if mode == "confirmed" {
                    assert!(reply.outcome == ToolOutcome::Succeeded);
                    assert!(
                        reply.result["command"]
                            .as_str()
                            .unwrap()
                            .contains("--code ")
                    );
                    assert_eq!(reply.result["validMinutes"], 10);
                    use core_domain::domains::runtime::Dependencies;
                    let command = reply.result["command"].as_str().unwrap().to_owned();
                    let mut tx = store.write(&ctx, &fence).await.unwrap();
                    tx.settle_tool_effect(&broker, &op, Dispatch::Delivered(reply), &workspace)
                        .await
                        .unwrap();
                    tx.commit().await.unwrap();
                    let mut read = store.read(&ctx).await.unwrap();
                    let core_store::domains::runtime::Reply::Result(saved) =
                        read.lookup_tool(&task, &id).await.unwrap()
                    else {
                        panic!("missing tool receipt")
                    };
                    drop(read);
                    assert!(!saved.result.to_string().contains("--code "));
                    let sealed = saved.result["command"]["sealedLinuxInstallation"]
                        .as_str()
                        .unwrap();
                    assert!(
                        workspace
                            .pairing_command(db.wid, &task, &id, sealed)
                            .unwrap()
                            == command
                    );
                    let mut other = task.clone();
                    other.generation += 1;
                    assert!(
                        workspace
                            .pairing_command(db.wid, &other, &id, sealed)
                            .is_err()
                    );
                    assert!(
                        workspace
                            .pairing_command(Uuid::new_v4(), &task, &id, sealed)
                            .is_err()
                    );
                    assert!(
                        workspace
                            .pairing_command(db.wid, &task, "other", sealed)
                            .is_err()
                    );
                } else {
                    assert!(reply.outcome == ToolOutcome::Failed, "{mode}");
                    assert!(reply.result.get("command").is_none());
                }
                if mode == "revoked" {
                    db.seed(
                        &store,
                        &ctx,
                        &fence,
                        "UPDATE app.user_sessions SET revoked_at=NULL WHERE id='session'",
                    )
                    .await;
                }
            }
        }
        isolated(run).await
    }
}
