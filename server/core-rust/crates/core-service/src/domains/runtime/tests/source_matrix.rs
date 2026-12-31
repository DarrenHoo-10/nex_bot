//! Persist the same channel, delivery, topic and job records used by incoming
//! requests. No test supplies an Origin, a grant list or a private flag to D08.
use super::*;
use core_domain::domains::runtime::source::Source::{self, *};

const MATRIX: &str = include_str!("../../../../../../fixtures/D08/tool-sources.tsv");
const PARENT: &str = "
    INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
     VALUES(app.current_wid(),'parent','b','local-owner','open','personal');
    INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id)
     VALUES(app.current_wid(),'origin','b','local-owner','parent','running',1,100,'personal');
    INSERT INTO app.agent_task_links VALUES(app.current_wid(),'origin','b','owner','owner-task:origin');";
const FINANCE: &str = "
    INSERT INTO app.stock_finance_bindings(wid,instance_id,issuer,subject,grant_id,lease,expires_at,connector_id)
      VALUES(app.current_wid(),'instance','issuer','subject','grant','lease',9999999999999,'connector');
    INSERT INTO app.stock_finance_sessions VALUES(app.current_wid(),'session','instance','grant','lease');";
const GROUP: &str = "
    DELETE FROM app.agent_task_links;
    INSERT INTO app.native_groups VALUES(app.current_wid(),'g','group','{}',1,0,0,0,'b',1);
    INSERT INTO app.group_members(wid,group_id,bot_id,position,manager) VALUES(app.current_wid(),'g','b',1,1);
    INSERT INTO app.group_conversations VALUES(app.current_wid(),'g','b','c',0);
    INSERT INTO app.group_roots VALUES(app.current_wid(),'root',1,0,'session',0);
    INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending)
      VALUES(app.current_wid(),'m','g','root','owner','hello','[]','direct','',1,0);
    INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,external_unread,attempt)
      VALUES(app.current_wid(),'delivery','g','root','m','b','reply','running','','t',0,1);
    INSERT INTO app.group_task_origins VALUES(app.current_wid(),'t','root','g',1);
    INSERT INTO app.group_cli_sessions VALUES(app.current_wid(),'cli','g');";

fn topic(audience: &str, context: Value) -> String {
    format!("INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
        VALUES(app.current_wid(),'c','b','{audience}','{context}',1);")
}
fn seed(source: Source, channel: Option<&str>) -> String {
    match source {
        OwnerChat => String::new(),
        PrivateTopic => topic("private", json!({})),
        PublicTopic => topic("public", json!({})),
        ChannelOwner | ChannelOther => {
            let private = source == ChannelOwner;
            let audience = if private { "private" } else { "public" };
            if channel == Some("feishu") {
                let chat = if private { "p2p" } else { "group" };
                let topic = topic(audience, json!({"channel":"feishu","chatType":chat,"appId":"a","chatId":"chat"}));
                format!("{topic}
                  INSERT INTO app.personal_connectors(wid,id,name,url,transport,kind,created_at)
                    VALUES(app.current_wid(),'connector','test','','http','feishu',1);
                  INSERT INTO app.personal_feishu_apps(wid,connector_id,app_id,brand,owner_open_id,app_secret,bot_id,created_at)
                    VALUES(app.current_wid(),'connector','a','feishu','alice','fixture','b',1);
                  INSERT INTO app.feishu_destinations(wid,app_id,chat_id,chat_type,actor_open_id)
                    VALUES(app.current_wid(),'a','chat','{chat}','alice');
                  INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,task_id,created_at,state,conversation_id)
                    VALUES(app.current_wid(),'a','chat','m','{chat}','alice','t',1,'routed','c');")
            } else {
                let chat = if private { "single" } else { "group" };
                let topic = topic(audience, json!({"channel":"wecom","chatType":chat,"connectorId":"conn","chatId":"chat"}));
                format!("{topic}
                  INSERT INTO app.personal_connectors(wid,id,name,url,transport,kind,created_at)
                    VALUES(app.current_wid(),'conn','test','','http','wecom',1);
                  INSERT INTO app.personal_wecom_apps(wid,connector_id,wecom_bot_id,bot_secret,bot_id,connection,created_at,owner_userid)
                    VALUES(app.current_wid(),'conn','w','fixture','b','connected',1,'u');
                  INSERT INTO app.personal_wecom_task_origins(wid,task_id,connector_id,bot_id,receiver_generation,chat_id,chat_type,sender_userid)
                    VALUES(app.current_wid(),'t','conn','b',1,'chat','{chat}','u');")
            }
        }
        Group => GROUP.into(),
        Routine => "UPDATE app.agent_task_links SET origin='routine' WHERE task_id='t'".into(),
        Job | Unknown => {
            let parent = if source == Job { "origin" } else { "t" };
            format!("{PARENT}
              UPDATE app.agent_task_links SET origin='job' WHERE task_id='t';
              INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,origin_task_id,title,brief_json,source_key,created_at)
               VALUES(app.current_wid(),'j','b','c','{parent}','job','{{}}','job',1);")
        }
        Delegated => format!("{PARENT}
          DELETE FROM app.agent_task_links WHERE task_id='t';
          INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,
             worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
           VALUES(app.current_wid(),'parent-run','origin','personal','local-owner','parent','b','parent-session',1,'worker','model',1,'model','active',100);
          INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,
             assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
           VALUES(app.current_wid(),'parent-call','origin','parent-run','personal','local-owner','parent','b','parent-session','entry','provider',
             'agent.delegate','1','connector','b','{{}}','{{}}',repeat('a',64),'executing',100);
          INSERT INTO app.a2a_messages(wid,id,call_id,parent_task_id,sender_bot_id,receiver_bot_id,child_conversation_id,child_task_id,root_task_id,depth,status,payload,created_at)
           VALUES(app.current_wid(),'a','parent-call','origin','b','b','c','t','origin',1,'running','{{}}',1);"),
        ExternalBot => "DELETE FROM app.agent_task_links;
          UPDATE app.tasks SET authorized_session_id='external-bot' WHERE id='t';
          UPDATE app.conversation_inputs SET sender_session_id='external-bot' WHERE task_id='t'".into(),
        Finance => FINANCE.into(),
    }
}

fn arguments(action: &str, source: Source) -> Value {
    match action {
        "web.fetch" => json!({"action":action,"url":"https://example.org/"}),
        "plan.propose" | "plan.update" => json!({"action":action,"title":"plan",
            "steps":[{"text":"one","done":false},{"text":"two","done":false}]}),
        "skill.delete" => json!({"action":action,"skillId":"x","expectedVersion":1}),
        "group.board.write" => {
            json!({"action":action,"groupId":"g","boardAction":"post","kind":"finding","summary":"fixture"})
        }
        "group.work.search" | "group.work.create" => json!({"action":action,"groupId":"g"}),
        "group.work.attach" => json!({"action":action,"groupId":"g","workId":"w"}),
        "group.work.update" => {
            json!({"action":action,"groupId":"g","workId":"w","status":"waiting"})
        }
        _ if action.starts_with("cli.") && source == Group => {
            json!({"action":action,"key":"cli","title":"work","cwd":"."})
        }
        _ => json!({"action":action,"deviceId":"d","command":"fixture","groupId":"g","botId":"b"}),
    }
}

#[tokio::test]
async fn broker_and_search_follow_every_reviewed_source_cell() {
    for (source, channel) in [
        (OwnerChat, None),
        (PrivateTopic, None),
        (PublicTopic, None),
        (ChannelOwner, Some("feishu")),
        (ChannelOther, Some("feishu")),
        (ChannelOwner, Some("wecom")),
        (ChannelOther, Some("wecom")),
        (Group, None),
        (Job, None),
        (Routine, None),
        (Delegated, None),
        (ExternalBot, None),
        (Finance, None),
        (Unknown, None),
    ] {
        isolated(move |db| async move {
            let (d, ports) = fixture(&db).await;
            let (run, mut intent) = proposal_args(&d, json!({"action":"tool.search"})).await;
            let sql = seed(source, channel);
            if !sql.is_empty() {
                db.seed(&d.store, &d.ctx, &d.fence, &sql).await;
            }
            let column = MATRIX
                .lines()
                .next()
                .unwrap()
                .split('\t')
                .position(|name| name == format!("{source:?}"))
                .unwrap();
            for row in MATRIX.lines().skip(1) {
                let mut cells = row.split('\t');
                let action = cells.next().unwrap();
                let expected = cells.nth(column - 1).unwrap() != "0";
                intent.action = action.to_owned();
                intent.arguments = arguments(action, source).as_object().unwrap().clone();
                intent.call.arguments = intent.arguments.clone();
                let mut tx = d.tx().await;
                let auth = ports.authorize(&mut tx, &run, &intent).await.unwrap();
                tx.commit().await.unwrap();
                assert_eq!(auth.grants.source, source, "{action} {channel:?}");
                assert_eq!(auth.facts["channel"], json!(channel));
                assert_eq!(
                    auth.grants.permits(action).unwrap(),
                    expected,
                    "{action} {source:?}"
                );
                assert_eq!(
                    !matches!(auth.gate, Gate::Reject),
                    expected,
                    "{action} {source:?}"
                );
                // The legacy search lowercases the query. A mixed-case name
                // such as agent.feishuDelivery can also match other tools.
                let mut offset = 0;
                let visible = loop {
                    let query = json!({"query":action,"offset":offset,"limit":10});
                    let found = auth.grants.search(query.as_object().unwrap()).unwrap();
                    if found["items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|t| t["action"] == action)
                    {
                        break true;
                    }
                    let Some(next) = found["nextOffset"].as_u64() else {
                        break false;
                    };
                    assert!(next > offset);
                    offset = next;
                };
                assert_eq!(visible, expected, "{action} {source:?}");
            }
        })
        .await;
    }
}

#[tokio::test]
async fn shared_directories_do_not_publish_peer_responsibilities() {
    for (source, channel) in [
        (PublicTopic, None),
        (ChannelOther, Some("feishu")),
        (Group, None),
    ] {
        isolated(move |db| async move {
            let (d, ports) = fixture(&db).await;
            let (run, intent) = proposal_args(&d, json!({"action":"agent.directory"})).await;
            let sql = format!(
                "{};
                INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status)
                  VALUES(app.current_wid(),'peer','personal','local-owner','active');
                INSERT INTO app.bot_policies VALUES(app.current_wid(),'peer','personal','local-owner','{{}}','allow_scoped',1);
                INSERT INTO app.bot_public_profiles(wid,bot_id,workspace_id,owner_user_id)
                  VALUES(app.current_wid(),'peer','personal','local-owner')",
                seed(source, channel)
            );
            db.seed(&d.store, &d.ctx, &d.fence, &sql).await;
            let mut tx = d.tx().await;
            assert!(matches!(
                tx.propose(&run, &intent, &ports).await.unwrap(),
                Reply::Pending(PendingState::Executing)
            ));
            tx.commit().await.unwrap();
            let (mut tx, attempt) = claim(&d).await;
            assert!(tx.begin_effect(&attempt, &ports).await.unwrap().is_none());
            tx.commit().await.unwrap();
            let mut read = d.store.read(&d.ctx).await.unwrap();
            let Reply::Result(result) = read.lookup_tool(&run, "call").await.unwrap() else {
                panic!("directory did not settle for {source:?}");
            };
            assert_eq!(result.outcome, ToolOutcome::Succeeded);
            let agents = result.result["agents"].as_array().unwrap();
            assert_eq!(agents.len(), 1);
            assert_eq!(agents[0]["id"], "peer");
            assert!(agents[0].get("responsibilities").is_none());
        })
        .await;
    }
}

#[tokio::test]
async fn topic_metadata_preserves_channel_without_granting_owner_privileges() {
    for channel in ["feishu", "wecom"] {
        isolated(move |db| async move {
            let (d, ports) = fixture(&db).await;
            let (run, intent) = proposal_args(&d, json!({"action":"secret.request"})).await;
            let context = topic("private", json!({"channel":channel}));
            for (sql, source) in [(context.as_str(), ChannelOther), (FINANCE, Finance)] {
                db.seed(&d.store, &d.ctx, &d.fence, sql).await;
                let mut tx = d.tx().await;
                let auth = ports.authorize(&mut tx, &run, &intent).await.unwrap();
                tx.commit().await.unwrap();
                assert_eq!(auth.grants.source, source);
                assert_eq!(auth.facts["channel"], channel);
                assert_eq!(auth.facts["public"], true);
                for action in [
                    "secret.request",
                    "secret.reveal",
                    "sticker.save",
                    "memory.access",
                    "agent.feishuDelivery",
                ] {
                    assert!(!auth.grants.permits(action).unwrap(), "{source:?} {action}");
                }
                assert!(matches!(auth.gate, Gate::Reject));
            }
        })
        .await;
    }
}

#[tokio::test]
async fn public_finance_keeps_a_public_audience_and_no_private_job_management() {
    use contracts::jobs::Reader as _;
    isolated(|db| async move {
        let (d, ports) = fixture(&db).await;
        db.seed(
            &d.store,
            &d.ctx,
            &d.fence,
            &format!("{FINANCE}{}", topic("public", json!({}))),
        )
        .await;
        let mut read = d.store.read(&d.ctx).await.unwrap();
        let caller = read.tool_caller("t").await.unwrap();
        assert_eq!(caller.source, Finance);
        assert!(caller.public);
        assert!(
            !ports
                .bridge()
                .context(&mut read, "t")
                .await
                .unwrap()
                .private
        );
    })
    .await;
}

#[tokio::test]
async fn topic_jobs_reject_history_and_cross_topic_targets() {
    isolated(|db| async move {
        let (d, ports) = fixture(&db).await;
        let _ = d.claim(false).await;
        db.seed(&d.store,&d.ctx,&d.fence,&format!("{PARENT}{}
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
              VALUES(app.current_wid(),'own','b','local-owner','open','personal'),
                    (app.current_wid(),'other','b','local-owner','open','personal');
            INSERT INTO app.agent_topic_children VALUES(app.current_wid(),'own','c');
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id)
              SELECT app.current_wid(),'task-'||id,'b','local-owner',id,'queued',1,100,'personal'
              FROM app.conversations WHERE id IN ('own','other');
            INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,origin_task_id,title,brief_json,source_key,created_at)
              VALUES(app.current_wid(),'own','b','own','t','own','{{}}','job-own',1),
                    (app.current_wid(),'other','b','other','origin','other','{{}}','job-other',1)",
            topic("public",json!({})))).await;
        let call = |action: &str| json!({"id":action,"bot_id":"b","task_id":"t","tool_name":action,"argument_hash":"test"});
        let mut tx = d.tx().await;
        tx.lock_workflow().await.unwrap();
        let bridge = ports.bridge();
        let list = call("job.list");
        assert!(tx.job_list_tool(&bridge,&list,&json!({"scope":"history"})).await.is_err());
        let page = tx.job_list_tool(&bridge,&list,&json!({"scope":"active"})).await.unwrap();
        assert_eq!(page["jobs"].as_array().unwrap().len(),1);
        assert_eq!(page["jobs"][0]["id"],"own");
        assert!(page["jobs"][0].get("brief").is_none());
        for action in ["job.stop","job.message"] {
            assert!(tx.job_tool(&bridge, &ports.vault, &call(action), &json!({"jobId":"other"})).await.is_err());
        }
    }).await;
}

#[tokio::test]
async fn native_group_rejects_cross_group_history_and_private_cli_files() {
    isolated(|db| async move {
        let (d, ports) = fixture(&db).await;
        let _ = d.claim(false).await;
        db.seed(&d.store, &d.ctx, &d.fence, GROUP).await;
        let mut tx = d.tx().await;
        tx.lock_workflow().await.unwrap();
        let bridge = ports.bridge();
        for (action, args) in [
            ("group.history", json!({"groupId":"other"})),
            ("group.file", json!({"groupId":"other"})),
            ("group.board.read", json!({"groupId":"other"})),
            (
                "group.board.write",
                json!({"groupId":"other","boardAction":"post"}),
            ),
            ("group.work.search", json!({"groupId":"other"})),
            ("group.work.create", json!({"groupId":"other"})),
            ("group.work.attach", json!({"groupId":"other","workId":"w"})),
            (
                "group.work.update",
                json!({"groupId":"other","workId":"w","status":"waiting"}),
            ),
            ("group.send", json!({"groupId":"other","content":"no"})),
            ("cli.read", json!({"key":"private"})),
            ("cli.start", json!({"attachmentIds":["private"]})),
            ("cli.approve", json!({"key":"cli"})),
        ] {
            assert!(
                tx.check_group_tool(&bridge, "t", action, &args)
                    .await
                    .is_err(),
                "{action}"
            );
        }
        // The executing group handler resolves work scope under the workflow lock.
        let svc = core_store::domains::groups::Services {
            port: &bridge,
            key: &ports.vault,
        };
        let call =
            |action: &str| json!({"id":action,"task_id":"t","bot_id":"b","tool_name":action});
        let work = tx
            .group_tool(
                &svc,
                &call("group.work.create"),
                &json!({"groupId":"g"}),
                "session",
            )
            .await
            .unwrap();
        assert!(work["workId"].is_string());
        for action in ["group.board.read", "group.board.write"] {
            let mut args = json!({"groupId":"g","scope":"work","workId":"other"});
            if action == "group.board.write" {
                args["action"] = json!("post");
                args["kind"] = json!("finding");
                args["summary"] = json!("fixture");
            }
            assert!(
                tx.group_tool(&svc, &call(action), &args, "session")
                    .await
                    .is_err()
            );
            args.as_object_mut().unwrap().shift_remove("workId");
            tx.group_tool(&svc, &call(action), &args, "session")
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        db.seed(
            &d.store,
            &d.ctx,
            &d.fence,
            "UPDATE app.group_messages SET route='discuss' WHERE wid=app.current_wid() AND id='m'",
        )
        .await;
        let mut tx = d.tx().await;
        tx.lock_workflow().await.unwrap();
        for action in [
            "group.work.search",
            "group.work.create",
            "group.work.attach",
            "group.work.update",
        ] {
            assert!(
                tx.check_group_tool(&bridge, "t", action, &arguments(action, Group))
                    .await
                    .is_err(),
                "{action}"
            );
        }
    })
    .await;
}
