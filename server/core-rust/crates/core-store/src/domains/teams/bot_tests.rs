use super::*;
use core_domain::domains::{
    groups::{Admission, Bot, Delivery, PendingAnswer, Reader, Runtime},
    todos::Pending,
};
struct TestPorts {
    external: bool,
}
const LOCAL: TestPorts = TestPorts { external: false };
const EXTERNAL: TestPorts = TestPorts { external: true };
impl BotInputs<PgWrite> for TestPorts {
    fn groups(&self) -> &(dyn Runtime<PgWrite> + 'static) {
        self
    }
    fn approval<'a>(&'a self, _: &'a mut PgWrite, req: &'a V) -> InputRef<'a> {
        Box::pin(async move {
            assert_eq!(req["owner"]["botId"], "b");
            Ok("approval".into())
        })
    }
    fn notice<'a>(&'a self, tx: &'a mut PgWrite, req: &'a V) -> InputRef<'a> {
        Box::pin(async move {
            assert_eq!(req["botId"], "b");
            if req["key"] == "cli-dispatch-escalated:d:req" {
                assert_eq!(req["text"], "高危操作待审批（Work）：请确认");
                tx.notify_on_commit("escalation-test");
            }
            Ok("notice".into())
        })
    }
    fn group_card<'a>(&'a self, _: &'a mut PgWrite, _: &'a V) -> InputRef<'a> {
        Box::pin(async { Ok("m".into()) })
    }
    fn save_shot<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        img: &'a shots::Image,
    ) -> InputRef<'a> {
        Box::pin(async move {
            assert_eq!(img.width, 10);
            Ok("pic".into())
        })
    }
    fn answer<'a>(&'a self, _: &'a mut PgWrite, _: &'a V) -> InputRef<'a> {
        Box::pin(async { Ok("answer".into()) })
    }
    fn result<'a>(&'a self, _: &'a mut PgWrite, d: &'a V) -> InputRef<'a> {
        Box::pin(async move {
            assert!(d["group_id"].is_null());
            assert_eq!(d["result_text"], "done");
            let expected = match s(d, "result_reason") {
                "error" => "failed",
                "interrupted" => "cancelled",
                _ => "completed",
            };
            assert_eq!(d["status"], expected);
            Ok("review".into())
        })
    }
}
impl Reader<PgWrite> for TestPorts {
    fn bot<'a>(&'a self, _: &'a mut PgWrite, b: &'a str) -> Pending<'a, Bot> {
        Box::pin(async move {
            Ok(Bot {
                name: b.to_owned(),
                external: self.external,
                ready: true,
            })
        })
    }
    fn joined<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, i64> {
        Box::pin(async { Ok(0) })
    }
}
impl Runtime<PgWrite> for TestPorts {
    fn pending_answers<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        group: &'a str,
    ) -> Pending<'a, Vec<PendingAnswer>> {
        Box::pin(tx.team_pending_answers(group))
    }
    fn membership<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
        _: Option<i64>,
    ) -> Pending<'a, ()> {
        unreachable!()
    }
    fn ancestors<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, Vec<String>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn start<'a>(&'a self, _: &'a mut PgWrite, _: Delivery<'a>) -> Pending<'a, Admission> {
        unreachable!()
    }
    fn task<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'static str) -> Pending<'a, ()> {
        unreachable!()
    }
    fn dispatch<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        group: &'a str,
        op: &'static str,
        info: V,
    ) -> Pending<'a, bool> {
        Box::pin(async move { tx.team_group_dispatch(group, op, &info).await })
    }
    fn erase<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: bool) -> Pending<'a, Vec<String>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn cleanup<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        unreachable!()
    }
    fn audit<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'static str,
        _: &'a str,
        _: V,
    ) -> Pending<'a, ()> {
        unreachable!()
    }
    fn public_prose(&self, _: &str) -> String {
        unreachable!()
    }
    fn mime(&self, _: &[u8]) -> Result<String> {
        unreachable!()
    }
    fn read_file(&self, _: &str, _: &str, _: &str) -> Result<V> {
        unreachable!()
    }
}
const SEED: &str = r#"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name) VALUES(app.current_wid(),'b','personal','local-owner','active','助手');
INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'chat','b','local-owner','open');
INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at) VALUES(app.current_wid(),'t','b','local-owner','chat','running',1,9999999999999);
INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
 VALUES(app.current_wid(),'run','t','w','local-owner','chat','b','rt',1,'inst','model',1,'model','active',1);
INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,digest_version,status,created_at)
 VALUES(app.current_wid(),'call','t','run','w','local-owner','chat','b','rt','entry','provider','cli.send','1','device','dev','{"key":"dev:pi:lead","title":"UI","text":"implement"}','{}',repeat('a',64),1,'executing',1);"#;
const GROUP: &str = r#"INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at,lead_bot_id,dispatch_consent) VALUES(app.current_wid(),'g','群','{}',1,0,0,1,'b',1);
INSERT INTO app.group_members(wid,group_id,bot_id,position,manager) VALUES(app.current_wid(),'g','b',1,1);
INSERT INTO app.group_roots VALUES(app.current_wid(),'root',1,0,'s',0);
INSERT INTO app.group_messages(wid,id,group_id,root_id,sender_id,author,content,mentions,route,note,created_at,return_pending) VALUES(app.current_wid(),'m','g','root','b','助手','UI','[]','quiet','',1,0);
INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at,group_id,group_root_id,group_message_id,team_runs_json) VALUES(app.current_wid(),'d','b','dev:pi:l','UI','running',10,1,1,'g','root','m','[]');
INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at) VALUES(app.current_wid(),'r','dev:pi:l','dev','ui','/tmp','{}','finished',2,3);
INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,cwd,role,title,permissions,status,created_at,updated_at) VALUES(app.current_wid(),'worker','r','pi-1','pi','dev','/tmp','实现','界面','default','active',3,4);
INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,title,spec,status,created_at,updated_at) VALUES(app.current_wid(),'sub','r','worker','界面','spec','succeeded',3,4);
INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,status,created_at,updated_at,settled_at) VALUES(app.current_wid(),'send','sub','worker','reported',3,4,4);"#;
#[tokio::test]
async fn group_reviews_revalidate_round_and_stay_in_group() {
    async fn scenario(db: Database) {
        let ctx = test_context(db.wid, Principal::Job("teams".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, &format!("{SEED}{GROUP}"))
            .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(
            !tx.team_bot_result(&LOCAL, "dev:pi:l", 1, 9, &json!({}), None)
                .await
                .unwrap()
        );
        assert!(
            tx.team_bot_result(
                &LOCAL,
                "dev:pi:l",
                1,
                10,
                &json!({"text":"ok","changes":{"files":2,"added":1,"removed":0}}),
                None
            )
            .await
            .unwrap()
        );
        let probe = json!({"id":"d","botId":"b","rootId":"root","messageId":"m","sentAt":10});
        assert!(
            !tx.team_group_dispatch("g", "claim-review", &probe)
                .await
                .unwrap()
        );
        assert!(
            tx.team_group_dispatch("g", "review-active", &probe)
                .await
                .unwrap()
        );
        assert!(
            !tx.team_group_dispatch("g", "cleanup-pending", &json!({"conversationId":"chat"}))
                .await
                .unwrap()
        );
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.group_deliveries WHERE dispatch_id='d' AND dispatch_sent_at=10").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(count, 1);
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap();
        let view = read
            .team_collaborations(&cipher, &Snapshot::default(), &json!({"botId":"b"}), 50)
            .await
            .unwrap();
        let c = &view["collaborations"][0];
        assert_eq!(c["status"], "completed");
        assert!(c["endedAt"].is_number());
        assert_eq!(c["members"][0]["role"], "把关");
        assert_eq!(c["members"][1]["name"], "pi-1");
        assert_eq!(c["steps"][0]["label"], "写好了");
        assert_eq!(c["steps"].as_array().unwrap().len(), 1);
        assert_eq!(c["changes"]["additions"], 1);
        assert!(c.get("_dispatch").is_none());
        drop(read);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.team_group_dispatch("g", "withdraw", &json!({"rootId":"root","messageId":"m"}))
            .await
            .unwrap();
        tx.team_group_dispatch("g", "stop", &json!({"rootId":"root"}))
            .await
            .unwrap();
        assert!(
            !tx.team_group_dispatch("g", "review-active", &probe)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}
#[tokio::test]
async fn withdrawn_group_card_does_not_hold_or_publish_a_late_result() {
    isolated(|db| async move {
        let ctx = test_context(db.wid, Principal::Job("teams".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, &format!("{SEED}{GROUP}
            UPDATE app.group_messages SET deleted_at=2 WHERE id='m';")).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let result = json!({"reason":"error","error":"internal","text":"private"});
        assert!(tx.team_bot_result(&LOCAL, "dev:pi:l", 1, 10, &result, None).await.unwrap());
        let settled: bool = sqlx::query_scalar(
            "SELECT status='failed' AND result_text IS NULL AND result_error IS NULL
                AND delivered_at IS NULL AND NOT EXISTS(SELECT FROM app.group_deliveries WHERE dispatch_id='d')
             FROM app.bot_cli_dispatches WHERE id='d'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert!(settled);
        tx.commit().await.unwrap();
    }).await;
}

#[tokio::test]
async fn private_results_close_once_and_legacy_results_are_history() {
    isolated(|db| async move {
        let ctx = test_context(db.wid, Principal::Job("teams".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        for (reason, status) in [
            ("end", "completed"),
            ("error", "failed"),
            ("interrupted", "cancelled"),
        ] {
            let key = format!("dev:pi:{reason}");
            sqlx::query("INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,conversation_id,title,status,sent_at,created_at,updated_at,result_reason)
                VALUES(app.current_wid(),$1,'b',$2,'chat','Work','running',10,1,1,NULL),
                      (app.current_wid(),'old-'||$1,'b','old-'||$2,'chat','Past','reviewing',10,1,11,$1)")
                .bind(reason).bind(&key).execute(tx.connection()).await.unwrap();
            let result = json!({"reason":reason,"text":"done"});
            for first in [true, false] {
                assert_eq!(
                    tx.team_bot_result(&LOCAL, &key, 1, 10, &result, None)
                        .await
                        .unwrap(),
                    first
                );
            }
            let row: (String, String, i64) = sqlx::query_as(
                "SELECT status,delivery_task_id,delivery_attempts FROM app.bot_cli_dispatches WHERE id=$1",
            )
            .bind(reason)
            .fetch_one(tx.connection())
            .await
            .unwrap();
            assert_eq!(row, (status.into(), "review".into(), 1));
        }
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        for board in [true, false] {
            let list = read.team_dispatch_views(&V::Null, 20, board).await.unwrap();
            assert_eq!(list.len(), 6);
            for item in list {
                let expected = match s(&item, "id").trim_start_matches("old-") {
                    "end" => "completed",
                    "error" => "failed",
                    "interrupted" => "cancelled",
                    _ => unreachable!(),
                };
                assert_eq!(item["status"], expected);
                assert_eq!(item["endedAt"], item["updatedAt"]);
            }
            let filtered = read
                .team_dispatch_views(&json!({"botId":"other"}), 20, board)
                .await
                .unwrap();
            assert!(filtered.is_empty());
        }
    })
    .await;
}

async fn private_call(
    tx: &mut PgWrite,
    cipher: &WorkspaceCipher,
    request: &str,
    args: &V,
) -> Result<V> {
    let scope = BotScope {
        bot: "b",
        session: "dev:pi:lead",
        conversation: "chat",
        request,
        turn: 2,
        base_turn: Some(2),
        base_ended_at: None,
        git_base: None,
    };
    let tool = if args.get("verdict").is_some() {
        "cli.review"
    } else {
        "cli.send"
    };
    sqlx::query(
        "INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,
            runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,
            target_id,arguments_json,canonical_envelope,argument_hash,digest_version,status,created_at)
         SELECT wid,$1,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,
            assistant_entry_id,$1,$2,tool_version,target_kind,target_id,$3,canonical_envelope,argument_hash,
            digest_version,status,created_at FROM app.tool_calls WHERE id='call' ON CONFLICT DO NOTHING",
    )
    .bind(request)
    .bind(tool)
    .bind(args.to_string())
    .execute(tx.connection())
    .await
    .unwrap();
    tx.team_bot_tool(cipher, &LOCAL, &scope, args).await
}

#[tokio::test]
async fn private_callback_continues_once_and_old_round_cannot_touch_the_new_send() {
    isolated(|db| async move {
        let ctx = test_context(db.wid, Principal::Job("teams".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, &format!("{SEED}
            INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,conversation_id,title,status,sent_at,created_at,updated_at,
                rework_count,result_reason,result_error,result_text,result_turn,result_at,delivery_task_id,delivered_at,delivery_attempts,
                question,answer_text,checks_json,git_changes_json)
            VALUES(app.current_wid(),'d','b','dev:pi:lead','chat','Work','failed',10,1,20,
                2,'error','oops','old',2,20,'t',20,2,'question','answer','[1]','{{}}');
            INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,sender_session_id,
                client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
            VALUES(app.current_wid(),'in','personal','local-owner','b','chat','t','s','cli-dispatch:d:10:r1',1,
                'start','{{}}',repeat('a',64),'accepted',1);")).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let key = "dev:pi:lead";
        let ack = json!({"key":key,"verdict":"accepted"});
        let accepted = private_call(&mut tx, &cipher, "ack", &ack).await.unwrap();
        assert_eq!(accepted["data"]["status"], "failed");
        let args = json!({"key":key,"text":"continue"});
        let response = private_call(&mut tx, &cipher, "retry", &args).await.unwrap();
        assert_eq!(response["data"]["dispatchId"], "d");
        assert_eq!(response["data"]["queued"], true);
        assert_eq!(private_call(&mut tx, &cipher, "retry", &args).await.unwrap(), response);
        let sent: i64 = sqlx::query_scalar(
            "SELECT sent_at FROM app.bot_cli_dispatches WHERE id='d' AND status='running' AND rework_count=3
             AND result_reason IS NULL AND result_turn IS NULL AND result_at IS NULL AND result_text IS NULL
             AND result_error IS NULL AND delivery_task_id IS NULL AND delivered_at IS NULL AND delivery_attempts=0
             AND question IS NULL AND answer_text IS NULL AND checks_json='[]' AND git_changes_json IS NULL
             AND relay_json::jsonb->0->>'reason'='error' AND relay_json::jsonb->0->>'previous'='20'
             AND relay_json::jsonb->0->>'followup'='true'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert!(sent > 10);
        let result = json!({"text":"done"});
        assert!(!tx.team_bot_result(&LOCAL, key, 3, 10, &result, None).await.unwrap());
        for (request, late) in [
            ("late", args.clone()),
            ("late-explicit", json!({"key":key,"dispatchId":"d","text":"again"})),
            ("late-cancel", json!({"key":key,"dispatchId":"d","verdict":"cancelled"})),
        ] {
            assert!(private_call(&mut tx, &cipher, request, &late).await.is_err());
        }
        assert!(tx.team_bot_result(&LOCAL, key, 3, sent, &result, None).await.unwrap());
        assert!(private_call(&mut tx, &cipher, "old-result", &args).await.is_err());
        assert_eq!(private_call(&mut tx, &cipher, "retry", &args).await.unwrap(), response);
        assert_eq!(private_call(&mut tx, &cipher, "ack", &ack).await.unwrap(), accepted);
        let records: i64 = sqlx::query_scalar("SELECT count(*) FROM app.bot_cli_tool_records")
            .fetch_one(tx.connection()).await.unwrap();
        assert_eq!(records, 2);
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn private_plain_send_leaves_history_alone_and_a_new_dispatch_supersedes_it() {
    isolated(|db| async move {
        let ctx = test_context(db.wid, Principal::Job("teams".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, &format!("{SEED}
            INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,conversation_id,title,status,sent_at,created_at,updated_at,delivery_task_id)
            VALUES(app.current_wid(),'old','b','dev:pi:lead','chat','Work','reviewing',10,1,20,'other');")).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let key = "dev:pi:lead";
        let args = json!({"key":key,"text":"hello"});
        let plain = private_call(&mut tx, &cipher, "plain", &args).await.unwrap();
        assert!(plain["data"].get("dispatchId").is_none());
        assert!(sqlx::query_scalar::<_, bool>(
            "SELECT dispatch_id IS NULL FROM app.bot_cli_tool_records WHERE tool_call_id='plain'",
        )
        .fetch_one(tx.connection()).await.unwrap());
        let unbound = json!({"key":key,"verdict":"rework","text":"no link"});
        assert!(private_call(&mut tx, &cipher, "unbound", &unbound).await.is_err());
        let fresh = json!({"key":key,"title":"New","text":"implement"});
        let response = private_call(&mut tx, &cipher, "new", &fresh).await.unwrap();
        let id = s(&response["data"], "dispatchId");
        assert!(!id.is_empty() && id != "old");
        let explicit = json!({"key":key,"dispatchId":"old","text":"too late"});
        assert!(private_call(&mut tx, &cipher, "stale", &explicit).await.is_err());
        sqlx::query("UPDATE app.bot_cli_dispatches SET delivery_task_id='t' WHERE id='old'")
            .execute(tx.connection()).await.unwrap();
        assert!(private_call(&mut tx, &cipher, "old-callback", &args).await.is_err());
        sqlx::query("UPDATE app.bot_cli_dispatches SET delivery_task_id='other' WHERE id='old'")
            .execute(tx.connection()).await.unwrap();
        let sent: i64 = sqlx::query_scalar(
            "SELECT sent_at FROM app.bot_cli_dispatches WHERE id=$1 AND status='running'",
        )
        .bind(id).fetch_one(tx.connection()).await.unwrap();
        assert!(sent > 10);
        assert!(tx.team_bot_result(
            &LOCAL, key, 3, sent, &json!({"reason":"interrupted","text":"done"}), None,
        ).await.unwrap());
        assert!(private_call(&mut tx, &cipher, "superseded", &explicit).await.is_err());
        let cancelled = json!({"key":key,"dispatchId":id,"text":"forbidden"});
        assert!(private_call(&mut tx, &cipher, "cancelled", &cancelled).await.is_err());
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn private_followup_requires_the_same_bot_and_conversation() {
    isolated(|db| async move {
        let ctx = test_context(db.wid, Principal::Job("teams".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, &format!("{SEED}
            INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name)
            VALUES(app.current_wid(),'other','personal','local-owner','active','Other');
            INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,conversation_id,title,status,sent_at,created_at,updated_at)
            VALUES(app.current_wid(),'d','b','dev:pi:lead','chat','Work','accepted',10,1,20);")).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap();
        let args = json!({"key":"dev:pi:lead","dispatchId":"d","text":"continue"});
        {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            sqlx::query("UPDATE app.bot_cli_dispatches SET result_at=9 WHERE id='d'")
                .execute(tx.connection()).await.unwrap();
            assert!(private_call(&mut tx, &cipher, "expired", &args).await.is_err());
        }
        for (bot, chat) in [("other", "chat"), ("b", "other"), ("b", "chat")] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            sqlx::query("UPDATE app.bot_cli_dispatches SET bot_id=$1,conversation_id=$2 WHERE id='d'")
                .bind(bot).bind(chat).execute(tx.connection()).await.unwrap();
            let result = private_call(&mut tx, &cipher, "explicit", &args).await;
            if bot == "b" && chat == "chat" {
                assert_eq!(result.unwrap()["data"]["dispatchId"], "d");
            } else {
                assert_eq!(result, Err(CoreError::Forbidden));
            }
        }
    })
    .await;
}

#[tokio::test]
async fn tool_call_binds_arguments_and_pictures_are_revocable() {
    async fn scenario(db: Database) {
        let ctx = test_context(db.wid, Principal::Job("teams".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let scope = BotScope {
            bot: "b",
            session: "dev:pi:lead",
            conversation: "chat",
            request: "call",
            turn: 2,
            base_turn: Some(2),
            base_ended_at: None,
            git_base: None,
        };
        let args = json!({"key":scope.session,"title":"UI","text":"implement"});
        assert_eq!(
            tx.team_bot_tool(&cipher, &EXTERNAL, &scope, &args).await,
            Err(CoreError::Forbidden)
        );
        assert!(
            tx.team_bot_tool(
                &cipher,
                &LOCAL,
                &scope,
                &json!({"key":scope.session,"text":"forged"})
            )
            .await
            .is_err()
        );
        let response = tx
            .team_bot_tool(&cipher, &LOCAL, &scope, &args)
            .await
            .unwrap();
        assert_eq!(
            response,
            tx.team_bot_tool(&cipher, &LOCAL, &scope, &args)
                .await
                .unwrap()
        );
        let (at, dir): (i64, String) =
            sqlx::query_as("SELECT sent_at,shots_dir FROM app.bot_cli_dispatches WHERE id=$1")
                .bind(s(&response["data"], "dispatchId"))
                .fetch_one(tx.connection())
                .await
                .unwrap();
        tx.commit().await.unwrap();
        let text = format!(
            "done\n\x60\x60\x60nex-shots\n[{{\"name\":\"ui\",\"after\":\"/tmp/{dir}/after.png\"}}]\n\x60\x60\x60"
        );
        let mut read = store.read(&ctx).await.unwrap();
        assert!(
            read.team_capture_plan(scope.session, at, &text)
                .await
                .unwrap()
                .is_some()
        );
        drop(read);
        let batch = shots::Batch {
            session: scope.session.into(),
            at,
            dir,
            images: vec![shots::Pair {
                name: "ui".into(),
                before: None,
                after: Some(shots::Image {
                    bytes: vec![],
                    width: 10,
                    height: 20,
                }),
            }],
        };
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(
            tx.team_bot_result(
                &LOCAL,
                scope.session,
                3,
                at,
                &json!({"text":text}),
                Some(batch)
            )
            .await
            .unwrap()
        );
        let sql =
            "SELECT shots_json::jsonb FROM app.bot_cli_dispatches WHERE session_key='dev:pi:lead'";
        let images: V = sqlx::query_scalar(sql)
            .fetch_one(tx.connection())
            .await
            .unwrap();
        assert_eq!(images[0]["after"]["id"], "pic");
        tx.team_forget_task("t").await.unwrap();
        let images: Option<V> = sqlx::query_scalar(sql)
            .fetch_one(tx.connection())
            .await
            .unwrap();
        assert!(images.is_none());
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM app.bot_cli_tool_records")
            .fetch_one(tx.connection())
            .await
            .unwrap();
        assert_eq!(count, 0);
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}
#[tokio::test]
async fn bot_approval_is_private_once_and_times_out() {
    async fn scenario(db: Database) {
        let ctx = test_context(db.wid, Principal::Job("teams".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let data = format!(
            "{SEED} INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,conversation_id,session_key,title,status,sent_at,created_at,updated_at) VALUES(app.current_wid(),'d','b','chat','dev:pi:x','Work','running',1,1,1);"
        );
        db.seed(&store, &ctx, &fence, &data).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let now = tx.team_time().await.unwrap();
        let facts = Snapshot {
            synced: true,
            ..Default::default()
        };
        let key = "dev:pi:x";
        let mut req = json!({"key":key,"id":"req","kind":"permission","tool":"ls","expiresAt":now+60000,"sensitive":true});
        assert!(
            !tx.team_bot_request_created(&LOCAL, &facts, key, &req)
                .await
                .unwrap()
        );
        req["sensitive"] = false.into();
        assert!(
            !tx.team_bot_request_created(&EXTERNAL, &facts, key, &req)
                .await
                .unwrap()
        );
        for _ in 0..2 {
            assert!(
                tx.team_bot_request_created(&LOCAL, &facts, key, &req)
                    .await
                    .unwrap()
            );
        }
        assert!(tx.team_approval_held(key, "req").await.unwrap());
        tx.team_bot_approval_tick(&cipher, false, now + 45001)
            .await
            .unwrap();
        assert!(!tx.team_approval_held(key, "req").await.unwrap());
        assert!(
            !tx.team_bot_request_created(&LOCAL, &facts, key, &req)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}
#[tokio::test]
async fn bot_review_replaces_stale_answers_and_escalations_notify_the_private_chat() {
    async fn scenario(db: Database) {
        let ctx = test_context(db.wid, Principal::Job("teams".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap();
        let scope = BotScope {
            bot: "b",
            session: "dev:pi:lead",
            conversation: "chat",
            request: "call",
            turn: 2,
            base_turn: Some(2),
            base_ended_at: None,
            git_base: None,
        };
        let mut notices = store.subscribe();
        for verdict in ["needs_user", "cancelled", "escalate"] {
            let approval = verdict == "escalate";
            let args = json!({"key":scope.session,"dispatchId":"d","requestId":"req","verdict":verdict,"text":"请确认"});
            let seed = SEED
                .replace(
                    "cli.send",
                    if approval {
                        "cli.approve"
                    } else {
                        "cli.review"
                    },
                )
                .replace(
                    r#"{"key":"dev:pi:lead","title":"UI","text":"implement"}"#,
                    &args.to_string(),
                );
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            sqlx::Executor::execute(tx.connection(), seed.as_str())
                .await
                .unwrap();
            sqlx::query("INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,conversation_id,session_key,title,status,sent_at,created_at,updated_at,answered_id)
                VALUES(app.current_wid(),'d','b','chat','dev:pi:lead','Work',$1,1,1,1,'last')")
                .bind(if approval {"running"} else {"reviewing"}).execute(tx.connection()).await.unwrap();
            sqlx::query("INSERT INTO app.bot_cli_approvals VALUES(app.current_wid(),'dev:pi:lead','req','b','chat','d','ls',false,9999999999999,1,'held')")
                .execute(tx.connection()).await.unwrap();
            let response = tx
                .team_bot_tool(&cipher, &LOCAL, &scope, &args)
                .await
                .unwrap();
            assert_eq!(response["ok"], true, "{response}");
            if verdict == "needs_user" {
                assert!(sqlx::query_scalar::<_,bool>("SELECT answered_id IS NULL AND question_id IS NOT NULL FROM app.bot_cli_dispatches WHERE id='d'")
                    .fetch_one(tx.connection()).await.unwrap());
            } else {
                assert!(!tx.team_approval_held(scope.session, "req").await.unwrap());
            }
            if approval {
                tx.commit().await.unwrap();
                assert!(
                    std::iter::from_fn(|| notices.try_recv().ok())
                        .any(|n| n.topic == "escalation-test")
                );
            }
        }
    }
    isolated(scenario).await
}

#[tokio::test]
async fn ten_thousand_ended_dispatches_are_limited_in_postgres() {
    async fn scenario(db: Database) {
        let ctx = test_context(db.wid, Principal::Job("teams".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "{SEED}{GROUP}
            DELETE FROM app.bot_cli_dispatches WHERE id='d';
            INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name)
              VALUES(app.current_wid(),'cold','personal','local-owner','active','cold');"
            ),
        )
        .await;
        // This fixture has no background lease supervisor. Keep each batch
        // below the transaction timeout even on a busy shared test host.
        for start in (0..10_000_i32).step_by(250) {
            store.renew(&ctx, &fence).await.unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            sqlx::query("INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at,group_id,group_message_id)
                SELECT app.current_wid(),i::text,CASE WHEN i=0 THEN 'cold' ELSE 'b' END,'dev:pi:'||i,'title','accepted',1,1,i,
                    CASE WHEN i=1 THEN 'g' END,CASE WHEN i=1 THEN 'm' END
                FROM generate_series($1::integer,$2::integer) i")
                .bind(start).bind(start+249).execute(tx.connection()).await.unwrap();
            tx.commit().await.unwrap();
        }
        sqlx::query("ANALYZE app.bot_cli_dispatches")
            .execute(&db.admin)
            .await
            .unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        let history = read
            .team_dispatch_views(&json!({}), 10000, false)
            .await
            .unwrap();
        assert_eq!(history.len(), 20);
        assert!(history.iter().all(|item| item["status"] == "completed"));
        assert_eq!(history[0]["id"], "9999");
        assert_eq!(history[19]["id"], "9980");
        for (filter, id) in [
            (json!({"botId":"cold"}), "0"),
            (json!({"botId":"cold","groupId":"g"}), "1"),
        ] {
            let rows = read
                .team_dispatch_views(&filter, 10000, false)
                .await
                .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["id"], id);
        }
        sqlx::query("SET LOCAL plan_cache_mode=force_generic_plan")
            .execute(read.connection())
            .await
            .unwrap();
        for (sql, name, args, count) in [
            (bots::HISTORY, "team_dispatch_history", "0,20", 20),
            (
                bots::HISTORY_BOT,
                "team_dispatch_history_bot",
                "0,20,'cold'",
                1,
            ),
            (
                bots::HISTORY_GROUP,
                "team_dispatch_history_group",
                "0,20,'g'",
                1,
            ),
        ] {
            sqlx::query(&format!("PREPARE {name} AS {sql}"))
                .execute(read.connection())
                .await
                .unwrap();
            let explain = format!("EXPLAIN (ANALYZE,BUFFERS,FORMAT JSON) EXECUTE {name}({args})");
            let plan: V = sqlx::query_scalar(&explain)
                .fetch_one(read.connection())
                .await
                .unwrap();
            sqlx::query(&format!("DEALLOCATE {name}"))
                .execute(read.connection())
                .await
                .unwrap();
            let root = &plan[0]["Plan"];
            assert_eq!(root["Node Type"], "Limit");
            assert_eq!(root["Actual Rows"], count, "{root}");
            assert!(
                root.to_string()
                    .contains(&format!("\"Index Name\":\"{name}\"")),
                "{root}"
            );
            let blocks = root["Shared Hit Blocks"].as_u64().unwrap()
                + root["Shared Read Blocks"].as_u64().unwrap();
            assert!(blocks < 100, "{root}");
            eprintln!("D23 10000 ended dispatches: {name}, blocks={blocks}");
        }
    }
    isolated(scenario).await
}

#[tokio::test]
async fn transfer_cancels_unresolved_sends_and_only_moves_live_group_work() {
    async fn scenario(db: Database) {
        let ctx = test_context(db.wid, Principal::Job("teams".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store,&ctx,&fence,&format!("{SEED}{GROUP}
            INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name)
              VALUES(app.current_wid(),'next','personal','local-owner','active','next');
            INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at,group_id,group_root_id,group_message_id)
              SELECT app.current_wid(),x,'b','dev:pi:'||x,x,'running',10,1,1,'g','root','m'
              FROM unnest(ARRAY['unknown','sending','ready']) x;
            INSERT INTO app.bot_cli_tool_records(wid,tool_call_id,task_id,bot_id,dispatch_id,session_key,tool_name,action,sent_at)
              SELECT wid,id,'t',bot_id,id,session_key,'cli.send','send',sent_at FROM app.bot_cli_dispatches;")).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut in_flight = None;
        for id in ["unknown", "sending", "ready"] {
            tx.team_stage(
                &cipher,
                json!({"op":"bot-send","actor":"bot:b","id":id,"toolCallId":id,
                "dispatchId":id,"sessionKey":format!("dev:pi:{id}"),"sentAt":10}),
                1,
            )
            .await
            .unwrap();
            if id != "ready" {
                let work = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
                if id == "unknown" {
                    tx.team_settle(&cipher, work, &json!({"ok":false,"uncertain":true}))
                        .await
                        .unwrap();
                } else {
                    in_flight = Some(work);
                }
            }
        }
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        for _ in 0..2 {
            tx.team_group_dispatch("g", "transfer", &json!({"leadId":"next"}))
                .await
                .unwrap();
        }
        tx.team_settle(&cipher, in_flight.unwrap(), &json!({"ok":true}))
            .await
            .unwrap();
        let state:(i64,i64,i64)=sqlx::query_as(
            "SELECT count(*) FILTER (WHERE status='cancelled' AND NOT send_uncertain AND bot_id='b'),
                    count(*) FILTER (WHERE status='running' AND bot_id='next' AND id='d'),
                    (SELECT count(*) FROM app.cli_team_closures WHERE kind='effect')
             FROM app.bot_cli_dispatches").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(state, (3, 1, 3));
        assert!(
            tx.team_claim(&cipher, false, false)
                .await
                .unwrap()
                .is_none()
        );
        assert!(tx.team_claim(&cipher, true, false).await.unwrap().is_none());
        sqlx::query("INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at)
            SELECT wid,'new-'||id,'next',session_key,title,'running',11,2,2 FROM app.bot_cli_dispatches WHERE status='cancelled'")
            .execute(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn group_withdraw_and_team_tool_share_one_lock_order() {
    async fn scenario(db: Database) {
        use tokio::time::{Duration, timeout};
        let ctx = test_context(db.wid, Principal::Job("teams".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, &format!("{SEED}{GROUP}"))
            .await;
        let mut first = store.write(&ctx, &fence).await.unwrap();
        let mut second = store.write(&ctx, &fence).await.unwrap();
        sqlx::query("UPDATE app.group_messages SET deleted_at=2 WHERE id='m'")
            .execute(first.connection())
            .await
            .unwrap();
        let ids = ["m".to_owned()];
        let withdraw = second.group_messages_deleted(&LOCAL, "g", &ids);
        tokio::pin!(withdraw);
        // Keep B's lock request alive while A crosses from D23 to D13.
        assert!(
            timeout(Duration::from_millis(40), &mut withdraw)
                .await
                .is_err()
        );
        let permission = first
            .check_group_tool(&LOCAL, "t", "cli.send", &json!({"key":"dev:pi:lead"}))
            .await
            .unwrap();
        assert!(matches!(
            permission,
            crate::domains::groups::ToolPermission::Allowed
        ));
        first.commit().await.unwrap();
        timeout(Duration::from_secs(2), withdraw)
            .await
            .unwrap()
            .unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn external_bot_decision_is_denied_and_cancel_only_ends_the_linked_dispatch() {
    async fn scenario(db: Database) {
        let ctx = test_context(db.wid, Principal::User("local-owner".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store,&ctx,&fence,&format!("{SEED}
            INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,conversation_id,session_key,title,status,sent_at,created_at,updated_at)
            VALUES(app.current_wid(),'linked','b','chat','dev:pi:x','Work','running',1,1,1),
                  (app.current_wid(),'other','b','chat','dev:pi:y','Other','running',1,1,1);
            INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
            VALUES(app.current_wid(),'r','dev:pi:x','dev','work','/src','{{}}','active',1,1);
            INSERT INTO app.bot_cli_approvals VALUES(app.current_wid(),'dev:pi:x','req','b','chat','linked','ls',false,9999999999999,1,'held');")).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            tx.team_bot_command(
                &cipher,
                Some(&EXTERNAL),
                "decide",
                &json!({"id":"linked","questionId":"q","answer":"a"})
            )
            .await,
            Err(CoreError::Forbidden)
        );
        tx.team_cancel(&cipher, "r", 4).await.unwrap();
        assert!(!tx.team_approval_held("dev:pi:x", "req").await.unwrap());
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT id,status FROM app.bot_cli_dispatches ORDER BY id")
                .fetch_all(tx.connection())
                .await
                .unwrap();
        assert_eq!(
            rows,
            vec![
                ("linked".into(), "cancelled".into()),
                ("other".into(), "running".into())
            ]
        );
    }
    isolated(scenario).await
}

#[tokio::test]
async fn queued_bot_send_survives_offline_and_owner_cancellation_frees_only_its_slot() {
    async fn scenario(db: Database) {
        let ctx = test_context(db.wid, Principal::Job("teams".into())).await;
        let owner = test_context(db.wid, Principal::User("local-owner".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let scope = BotScope {
            bot: "b",
            session: "dev:pi:lead",
            conversation: "chat",
            request: "call",
            turn: 2,
            base_turn: Some(2),
            base_ended_at: None,
            git_base: None,
        };
        let args = json!({"key":scope.session,"title":"UI","text":"implement"});
        let reply = tx
            .team_bot_tool(&cipher, &LOCAL, &scope, &args)
            .await
            .unwrap();
        let id = s(&reply["data"], "dispatchId");
        let pending = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        let source = pending.operation["id"].clone();
        tx.team_settle(&cipher, pending, &json!({"ok":true,"status":"queued"}))
            .await
            .unwrap();
        let probe = tx.team_claim(&cipher, true, false).await.unwrap().unwrap();
        tx.team_settle(&cipher,probe,&json!({"ok":true,"sourceKey":source,"key":scope.session,"actor":"bot:other","sentAt":1})).await.unwrap();
        let now = tx.team_time().await.unwrap();
        tx.team_expire_bots(&Snapshot::default(), now + 172800000)
            .await
            .unwrap();
        assert!(
            tx.team_claim(&cipher, false, false)
                .await
                .unwrap()
                .is_none()
        );
        let held: bool = sqlx::query_scalar(
            "SELECT status='running' AND send_uncertain FROM app.bot_cli_dispatches WHERE id=$1",
        )
        .bind(id)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert!(held);
        sqlx::query("INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at) VALUES(app.current_wid(),'other','b','dev:pi:other','other','running',1,1,1)").execute(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&owner, &fence).await.unwrap();
        let cancel = tx
            .team_bot_command(&cipher, Some(&LOCAL), "cancel", &json!({"id":id}))
            .await
            .unwrap();
        assert_eq!(cancel["cancelled"], true);
        let audit:i64=sqlx::query_scalar("SELECT count(*) FROM app.cli_team_closures WHERE actor='user:local-owner' AND prior_state='unknown'").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(audit, 1);
        let active: String =
            sqlx::query_scalar("SELECT id FROM app.bot_cli_dispatches WHERE status='running'")
                .fetch_one(tx.connection())
                .await
                .unwrap();
        assert_eq!(active, "other");
        sqlx::query("INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at) VALUES(app.current_wid(),'next','b','dev:pi:lead','new','running',2,2,2)").execute(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn group_transfer_keeps_only_the_answer_revalidated_by_the_new_lead() {
    isolated(|db| async move {
        let ctx=test_context(db.wid,Principal::Job("teams".into())).await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,&format!("{SEED}{GROUP}
            INSERT INTO app.bots(wid,id,owner_user_id,status,name) VALUES(app.current_wid(),'next','local-owner','active','新负责人');
            UPDATE app.bot_cli_dispatches SET status='needs_user',answer_ref='a',answer_text='ok',answer_at=7,answered_id='q' WHERE id='d';
            INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at,
                group_id,group_root_id,group_message_id,answer_ref,answer_text,answer_at,answered_id,send_uncertain)
            SELECT app.current_wid(),id,'b','dev:pi:'||id,'UI','needs_user',10,1,1,'g','root',
                CASE WHEN id<>'orphan' THEN 'm' END,CASE WHEN id<>'unanswered' THEN 'original' END,'old',9,'q2',id='uncertain'
            FROM unnest(ARRAY['withdrawn','wrong','unanswered','uncertain','orphan']) id;")).await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let rows=LOCAL.pending_answers(&mut tx,"g").await.unwrap();
        assert_eq!(rows.iter().map(|r|r.id.as_str()).collect::<Vec<_>>(),["d","withdrawn","wrong"]);
        assert_eq!((&*rows[0].message,&*rows[0].answer),("m","a"));
        assert!(LOCAL.pending_answers(&mut tx,"other").await.unwrap().is_empty());
        assert!(tx.team_group_dispatch("g","transfer",&json!({"leadId":"next","answers":[
            {"id":"d","answerRef":"a"},{"id":"withdrawn","answerRef":null},{"id":"wrong","answerRef":"different"},
            {"id":"unanswered","answerRef":"forged"},{"id":"uncertain","answerRef":"original"},{"id":"orphan","answerRef":"original"}
        ]})).await.unwrap());
        let after=LOCAL.pending_answers(&mut tx,"g").await.unwrap();
        assert_eq!(after.len(),1);
        assert_eq!((&*after[0].bot,&*after[0].answer),("next","a"));
        let rows:Vec<(String,String,String,V)>=sqlx::query_as("SELECT id,bot_id,status,
            jsonb_build_array(answer_ref,answer_text,answer_at,answered_id)
            FROM app.bot_cli_dispatches WHERE group_id='g' ORDER BY id").fetch_all(tx.connection()).await.unwrap();
        assert_eq!(rows.len(),6);
        for (id,bot,status,columns) in rows {
            if id=="uncertain" {
                assert_eq!((bot.as_str(),status.as_str()),("b","cancelled"));
            } else {
                assert_eq!((bot.as_str(),status.as_str()),("next","needs_user"));
            }
            let expected=if id=="d" {json!(["a","ok",7,"q"])} else {json!([null,null,null,null])};
            assert_eq!(columns,expected,"dispatch {id}");
        }
        tx.commit().await.unwrap();
    }).await;
}
