use super::*;
use crate::domains::todos::Services;
use core_domain::domains::todos::{Hooks, Pending, Run, Sources, Tool};
use core_store::postgres::PgWrite;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Fixture {
    starts: AtomicUsize,
}
impl Hooks<PgWrite> for Fixture {
    fn start<'a>(&'a self, _: &'a mut PgWrite, r: Run<'a>) -> Pending<'a, String> {
        Box::pin(async move {
            assert_eq!(r.bot_id, "b");
            assert_eq!(r.source_key, format!("todo-job:{}", r.todo_id));
            assert!(
                r.prompt.contains("attachmentId: p")
                    && r.prompt.contains("步骤：")
                    && r.prompt.contains("source hint")
            );
            self.starts.fetch_add(1, Ordering::Relaxed);
            Ok(r.todo_id.to_string())
        })
    }
    fn stop<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        reason: &'static str,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            assert_eq!(reason, "用户停止了待办执行");
            assert_eq!(tx.todo_task_ended(id, None).await?, 1);
            Ok(())
        })
    }
    fn authorize<'a>(
        &'a self,
        _: &'a mut PgWrite,
        id: &'a str,
        _: Option<&'a str>,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            if id == "p" {
                Ok(())
            } else {
                Err(CoreError::Forbidden)
            }
        })
    }
    fn sources<'a>(&'a self, _: &'a mut PgWrite, _: &'a Tool<'a>) -> Pending<'a, Sources> {
        Box::pin(async {
            Ok(Sources {
                users: vec!["/api/attachments/missing /api/attachments/p".into()],
                ..Default::default()
            })
        })
    }
    fn channel<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
    ) -> Pending<'a, Option<(Value, String)>> {
        Box::pin(async { Ok(Some((json!({"channel":"feishu"}), "source hint".into()))) })
    }
    fn propagate<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: Option<&'a Tool<'a>>,
        files: &'a [String],
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            assert_eq!(files, ["p"]);
            Ok(())
        })
    }
    fn audit<'a>(&'a self, _: &'a mut PgWrite, id: &'a str, action: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            assert!(!id.is_empty() && action.starts_with("todo."));
            Ok(())
        })
    }
}
const TASKS:&str="INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,result_summary,created_at,deadline_at,ended_at)
    VALUES(app.current_wid(),'ok','b','local-owner','c','succeeded','done',1,20,3),
          (app.current_wid(),'stop','b','local-owner','c','cancelled',NULL,1,20,4),
          (app.current_wid(),'job','b','local-owner','c','succeeded','job',1,20,5);
INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,
    runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,
    model_id,status,started_at,ended_at)
    VALUES(app.current_wid(),'run','t','personal','local-owner','c','b','session',1,'worker','conn',1,'model','ended',1,2);
INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,
    runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,
    target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
    SELECT app.current_wid(),k,'t','run','personal','local-owner','c','b','session','entry',k,
           tool,'1','memory','todo',args,args,encode(sha256(convert_to(args,'UTF8')),'hex'),'ready',1
    FROM (VALUES ('save','todo.save','{\"title\":\"new\"}'),
                 ('remove','todo.delete','{\"todoId\":\"tool:save\",\"expectedVersion\":1}')) calls(k,tool,args)";
const TODAY: &str = "2026-12-26";

#[tokio::test]
async fn saves_race_and_daily_preference_is_idempotent() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let auth = Arc::new(Auth(db.wid));
        let request = |user: &str, route: &str, body: &Value| {
            Request::post(format!("/api/todos/{route}"))
                .header("authorization", user)
                .body(Body::from(body.to_string()))
                .expect("request")
        };
        let ctx = auth
            .authorize(
                RouteId("/api/todos/save"),
                &request("owner", "save", &json!({})).into_parts().0,
                &call(),
            )
            .await
            .expect("context");
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        assert!(db.other.read(&ctx).await.is_err());
        let member = auth
            .authorize(
                RouteId("/api/todos/save"),
                &request("member", "save", &json!({})).into_parts().0,
                &call(),
            )
            .await
            .expect("member");
        let mut untrusted = store.write(&member, &f).await.expect("same workspace");
        assert_eq!(
            untrusted.todo_list_tool(&Fixture::default(), TODAY).await,
            Err(CoreError::Forbidden)
        );
        let save_tool = Tool {
            id: "untrusted",
            name: "todo.save",
            hash: "fixture",
            bot: None,
            task: None,
            conversation: None,
        };
        assert_eq!(
            untrusted
                .todo_tool(
                    &Fixture::default(),
                    &save_tool,
                    &json!({"title":"ignored"}),
                    TODAY
                )
                .await,
            Err(CoreError::Forbidden)
        );
        drop(untrusted);
        let state = AppState::new(
            CancellationToken::new(),
            Config {
                core_id: "test".into(),
                now: SystemTime::now,
            },
            store.clone(),
            auth,
        )
        .with_service(Services(Box::<Fixture>::default()));
        let app = router(state);
        let save = json!({"id":"n","version":0,"title":" Note ","owner":"me","date":null,"priority":"普通","steps":[],"attachmentIds":["p","/api/attachments/p?preview=1"]});
        let send = async |user: &str, route: &str, data: &Value| {
            let response = app
                .clone()
                .oneshot(request(user, route, data))
                .await
                .expect("response");
            let code = response.status().as_u16();
            let body: Value = serde_json::from_slice(
                &to_bytes(response.into_body(), 8192).await.expect("bounded"),
            )
            .expect("json");
            (code, body)
        };
        assert_eq!(send("member", "save", &save).await.0, 403);
        let mut unauthorized = save.clone();
        unauthorized["attachmentIds"] = json!(["other"]);
        assert_eq!(send("owner", "save", &unauthorized).await.0, 403);
        let (a, b) = tokio::join!(send("owner", "save", &save), send("owner", "save", &save));
        let (created, conflict) = if a.0 == 200 { (a, b) } else { (b, a) };
        assert_eq!(created.0, 200);
        assert_eq!(created.1["attachments"].as_array().expect("files").len(), 1);
        assert_eq!(created.1["date"], "");
        assert_eq!(conflict.0, 409);
        for (version, action, status) in [
            (1, "begin", "running"),
            (2, "stop", "todo"),
            (3, "complete", "done"),
            (4, "reopen", "todo"),
        ] {
            let (code, value) = send(
                "owner",
                "action",
                &json!({"id":"n","version":version,"action":action}),
            )
            .await;
            assert_eq!(code, 200);
            assert_eq!(value["status"], status)
        }
        let summary = async || {
            store
                .read(&ctx)
                .await
                .expect("read")
                .todo_summary(TODAY)
                .await
                .expect("summary")
        };
        let first = summary().await;
        assert_eq!(first["dueToday"], 1);
        assert_eq!(first["dailyPanel"], true);
        for _ in 0..2 {
            assert_eq!(
                send("owner", "daily-panel", &json!({"action":"disable"}))
                    .await
                    .0,
                200
            );
        }
        let latest = summary().await;
        assert_eq!(latest["rev"], first["rev"]);
        assert_eq!(latest["dailyPanel"], false);
        assert_eq!(
            send(
                "owner",
                "action",
                &json!({"id":"n","action":"delete","version":5})
            )
            .await
            .1,
            json!({"deleted":true})
        );
        assert_eq!(send("owner", "save", &save).await.0, 400);
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn run_receipts_recovery_and_job_exception() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let auth = Auth(db.wid);
        let parts = Request::get("/api/todos")
            .header("authorization", "owner")
            .body(Body::empty())
            .expect("request")
            .into_parts()
            .0;
        let ctx = auth
            .authorize(RouteId("/api/todos"), &parts, &call())
            .await
            .expect("owner");
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store, &ctx, &f, TASKS).await;
        let hooks = Fixture::default();
        for id in ["ok", "stop", "job", "t"] {
            let mut tx = store.write(&ctx, &f).await.expect("write");
            let input = json!({"id":id,"version":0,"title":"case","owner":"b","priority":"高","steps":[{"done":true,"text":"step"}],"attachmentIds":["p"]});
            tx.save_todo(&hooks, &input, TODAY).await.expect("save");
            let start = json!({"id":id,"clientId":id,"version":1,"action":"start"});
            let item = tx.act_todo(&hooks, &start, TODAY).await.expect("start");
            assert_eq!(item["status"], "running");
            tx.commit().await.expect("committed");
            let mut resumed = store.write(&ctx, &f).await.expect("resume");
            assert_eq!(
                resumed
                    .act_todo(&hooks, &start, TODAY)
                    .await
                    .expect("replay"),
                item
            );
            let mut changed = start.clone();
            changed["feedback"] = json!("oops");
            assert!(matches!(
                resumed.act_todo(&hooks, &changed, TODAY).await,
                Err(CoreError::TodoConflict(_))
            ));
            let origin = (id == "job").then_some("job");
            if id == "stop" {
                resumed
                    .act_todo(&hooks, &json!({"id":id,"action":"stop","version":2}), TODAY)
                    .await
                    .expect("stop");
            } else {
                assert_eq!(
                    resumed.todo_task_ended(id, origin).await.expect("settle"),
                    usize::from(id != "job")
                );
            }
            assert_eq!(
                resumed.todo_task_ended(id, origin).await.expect("repeat"),
                0
            );
            let after = resumed
                .act_todo(&hooks, &start, TODAY)
                .await
                .expect("replay after completion");
            assert_eq!(
                after["status"],
                match id {
                    "ok" => "review",
                    "job" => "running",
                    _ => "todo",
                }
            );
            assert_eq!(after["version"], if id == "job" { 2 } else { 3 });
            resumed.commit().await.expect("persist");
        }
        assert_eq!(hooks.starts.load(Ordering::Relaxed), 4);
        let mut tx = store.write(&ctx, &f).await.expect("write");
        assert_eq!(tx.todo_lifecycle_revision("b").await.expect("revision"), 11);
        let mut tool = Tool {
            id: "save",
            name: "todo.save",
            hash: "one",
            bot: Some("b"),
            task: Some("t"),
            conversation: Some("c"),
        };
        let args = json!({"title":"new"});
        let result = tx
            .todo_tool(&hooks, &tool, &args, TODAY)
            .await
            .expect("tool");
        assert_eq!(result["item"]["attachments"][0]["id"], "p");
        tx.commit().await.expect("saved");
        let mut tx = store.write(&ctx, &f).await.expect("new request");
        assert_eq!(
            tx.todo_tool(&hooks, &tool, &args, TODAY)
                .await
                .expect("replay"),
            result
        );
        tool.hash = "two";
        assert!(tx.todo_tool(&hooks, &tool, &args, TODAY).await.is_err());
        tool.id = "remove";
        tool.name = "todo.delete";
        let delete = json!({"todoId":"tool:save","expectedVersion":1});
        for _ in 0..2 {
            assert_eq!(
                tx.todo_tool(&hooks, &tool, &delete, TODAY)
                    .await
                    .expect("delete")["deleted"],
                true
            )
        }
        tx.commit().await.expect("saved");
    }
    isolated(scenario).await;
}
