//! Deliver one private, taskless owner message per outstanding notice todo.
//! The health todo remains the durable fallback if no local main bot exists.
use super::*;
use crate::domains::conversations::Publication;

impl PgWrite {
    pub async fn publish_memory_stalls(&mut self) -> Result<()> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        // A project batch may span both issue types and many projects. Group
        // before LIMIT so retries also work after some of the projects clear.
        let alerts: Vec<(String, String, bool)> = sqlx::query_as(
            "SELECT b.id, a.todo_id, bool_or(starts_with(a.key,'nexagent:'))
             FROM app.memory_alerts a
             JOIN app.todos t ON (t.wid,t.id)=(a.wid,a.todo_id)
             JOIN app.agent_roles r ON r.wid=a.wid AND r.role='main' AND r.workspace_id='personal'
                  AND r.owner_user_id='local-owner'
             JOIN app.bots b ON (b.wid,b.id,b.owner_user_id,b.workspace_id)=(r.wid,r.bot_id,r.owner_user_id,r.workspace_id)
             WHERE a.wid=app.current_wid() AND a.cleared_at IS NULL AND b.status='active'
               AND t.owner_user_id='local-owner' AND t.workspace_id='personal'
               AND t.deleted_at IS NULL AND t.status='todo'
               AND (a.key IN ('nexagent:stalled','nexagent:failures')
                    OR starts_with(a.key,'nexagent:stalled:')
                    OR starts_with(a.key,'nexagent:failures:')
                    OR starts_with(a.key,'stalled:'))
               AND NOT EXISTS(SELECT FROM app.external_bots e WHERE (e.wid,e.bot_id)=(b.wid,b.id))
               AND NOT EXISTS(SELECT FROM app.message m WHERE m.wid=a.wid AND m.source_key='memory-health:'||a.todo_id)
             GROUP BY b.id, a.todo_id ORDER BY min(a.raised_at), a.todo_id LIMIT 8",
        )
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for (bot, todo, coding) in alerts {
            // Never forward a project path, an assistant name or model input
            // to the lock screen. The owner's existing todo contains details.
            let content = if coding {
                "编码会话的记忆整理出现异常，请在待办中查看受影响的项目。"
            } else {
                "助手的长期记忆提取已停滞，请在待办中查看详情。"
            };
            self.publish_chat(Publication {
                bot: &bot,
                role: "system",
                kind: "message",
                content,
                source: &format!("memory-health:{todo}"),
                task: None,
                conversation: None,
                sender: None,
            })
            .await?;
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use super::*;
    use crate::domains::memory::tests::organizer_flow::context;
    use crate::{
        Store, WriteTx,
        postgres::fixture::{Database, call, isolated},
    };
    use core_domain::domains::{
        todos::{Hooks, Pending, Run, Sources, Tool},
        vault::VaultKey,
    };

    // A health notice may audit its creation, never invoke a bot or channel.
    struct Notices;
    impl Hooks<PgWrite> for Notices {
        fn audit<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, action: &'a str) -> Pending<'a, ()> {
            assert_eq!(action, "todo.notice");
            Box::pin(async { Ok(()) })
        }
        fn start<'a>(&'a self, _: &'a mut PgWrite, _: Run<'a>) -> Pending<'a, String> {
            unreachable!()
        }
        fn stop<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'static str) -> Pending<'a, ()> {
            unreachable!()
        }
        fn authorize<'a>(
            &'a self,
            _: &'a mut PgWrite,
            _: &'a str,
            _: Option<&'a str>,
        ) -> Pending<'a, ()> {
            unreachable!()
        }
        fn sources<'a>(&'a self, _: &'a mut PgWrite, _: &'a Tool<'a>) -> Pending<'a, Sources> {
            unreachable!()
        }
        fn channel<'a>(
            &'a self,
            _: &'a mut PgWrite,
            _: &'a str,
        ) -> Pending<'a, Option<(Value, String)>> {
            unreachable!()
        }
        fn propagate<'a>(
            &'a self,
            _: &'a mut PgWrite,
            _: &'a str,
            _: Option<&'a Tool<'a>>,
            _: &'a [String],
        ) -> Pending<'a, ()> {
            unreachable!()
        }
    }

    const NOW: i64 = 10 * 86_400_000;

    #[tokio::test]
    async fn existing_stall_survives_restart_and_is_announced_once() {
        async fn scenario(db: Database) {
            let store = db.store().await;
            let ctx = context(db.wid, Principal::Job("workspace".into())).await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            db.seed(&store,&ctx,&fence,r#"
                INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'a','local-owner','active');
                INSERT INTO app.agent_roles VALUES(app.current_wid(),'personal','local-owner','main','a');
                INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,description,priority,status,created_at,updated_at)
                  SELECT app.current_wid(),k,'personal','local-owner','stall',
                    '以下项目有超过一天的编码会话还没有整理，且最近 6 小时没有成功的整理：private-detail、old。请检查记忆模型配置与服务状态。','高','todo',1,1
                  FROM unnest(ARRAY['open','cleared','done','deleted']) k;
                UPDATE app.todos SET status='done' WHERE id='done';
                UPDATE app.todos SET deleted_at=2 WHERE id='deleted';
                INSERT INTO app.memory_alerts VALUES
                  (app.current_wid(),'nexagent:stalled','open',1,NULL),
                  (app.current_wid(),'nexagent:failures','done',1,NULL),
                  (app.current_wid(),'nexagent:failures:dismissed','deleted',1,NULL),
                  (app.current_wid(),'stalled:a','cleared',1,2);
            "#).await;
            for _ in 0..2 {
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                tx.publish_memory_stalls().await.unwrap();
                tx.commit().await.unwrap();
            }
            // The legacy todo covered only one of today's two projects.
            db.seed(&store, &ctx, &fence, r#"
                INSERT INTO app.workspace_memory_settings(wid,id,enabled) VALUES(app.current_wid(),1,1);
                INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
                  SELECT app.current_wid(),k,'d','codex',k,'','/work/'||k,'idle',1,1,1
                  FROM unnest(ARRAY['private-detail','new-project']) k;
                INSERT INTO app.cli_agent_turns(wid,session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at)
                  SELECT app.current_wid(),key,'t',1,2,'end','{}',2 FROM app.cli_agent_sessions;
            "#).await;
            let vault = VaultKey::from_root(&[7; 32], None).unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let raised = tx
                .check_memory_health("local-owner", &Notices, &vault, NOW)
                .await
                .unwrap();
            assert_eq!(
                raised,
                vec![format!("nexagent:stalled:{}", hash("new-project"))]
            );
            tx.commit().await.unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.publish_memory_stalls().await.unwrap();
            let inherited: (String, i64) = sqlx::query_as(
                "SELECT todo_id,raised_at FROM app.memory_alerts WHERE key=$1 AND cleared_at IS NULL",
            )
            .bind(format!("nexagent:stalled:{}",hash("private-detail")))
            .fetch_one(tx.connection()).await.unwrap();
            assert_eq!(inherited, ("open".into(), 1));
            let messages: Vec<String> = sqlx::query_scalar(
                "SELECT content FROM app.chat_inbox WHERE role='system' AND task_id IS NULL AND conversation_id IS NULL"
            ).fetch_all(tx.connection()).await.unwrap();
            assert_eq!(messages.len(), 2);
            assert!(
                messages
                    .iter()
                    .all(|m| !m.contains("private-detail") && !m.contains("new-project"))
            );
            tx.commit().await.unwrap();
        }
        isolated(scenario).await;
    }

    #[tokio::test]
    async fn projects_share_a_notice_but_recover_and_recur_independently() {
        async fn scenario(db: Database) {
            let store = db.store().await;
            let ctx = context(db.wid, Principal::Job("workspace".into())).await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let vault = VaultKey::from_root(&[7; 32], None).unwrap();
            let seed = |sql| db.seed(&store, &ctx, &fence, sql);
            seed(r#"
                INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                INSERT INTO app.bots(wid,id,owner_user_id,status)
                  SELECT app.current_wid(),k,'local-owner','active' FROM unnest(ARRAY['local','outside']) k;
                INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at)
                  VALUES(app.current_wid(),'outside','muse',repeat('e',64),1,1);
                INSERT INTO app.agent_roles VALUES(app.current_wid(),'personal','local-owner','main','outside');
                INSERT INTO app.workspace_memory_settings(wid,id,enabled) VALUES(app.current_wid(),1,1);
                INSERT INTO app.matter_aliases VALUES(app.current_wid(),'copy','alpha');
                INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,repo_root,state,last_activity_at,first_seen_at,updated_at)
                  SELECT app.current_wid(),k,'d','codex',k,'','/private/work/'||k,'/private/work/'||root,'idle',1,1,1
                  FROM (VALUES ('web','alpha'),('api','copy'),('beta','beta'),('gamma','gamma')) s(k,root);
                INSERT INTO app.matter_state(wid,project_key,covered_until,covered_turn,failures,next_at,retry_until,retry_turn,last_success)
                  SELECT app.current_wid(),key,0,'',CASE WHEN key IN ('web','api') THEN 3 ELSE 0 END,0,0,'',0
                  FROM app.cli_agent_sessions;
            "#).await;
            let check = async |at| {
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                let raised = tx
                    .check_memory_health("local-owner", &Notices, &vault, at)
                    .await
                    .unwrap();
                tx.commit().await.unwrap();
                raised
            };
            let publish = async || {
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                tx.publish_memory_stalls().await.unwrap();
                tx.commit().await.unwrap();
            };
            let failures = |key| format!("nexagent:failures:{}", hash(key));
            assert_eq!(check(NOW).await, vec![failures("alpha")]);
            publish().await;
            let mut read = store.read(&ctx).await.unwrap();
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM app.message")
                .fetch_one(read.connection())
                .await
                .unwrap();
            assert_eq!(count, 0);
            drop(read);
            seed("UPDATE app.agent_roles SET bot_id='local' WHERE role='main'").await;
            publish().await;

            // One directory recovers, alpha remains active. Two different
            // conditions arrive together while the first project is still down.
            seed(r#"
                UPDATE app.matter_state SET failures=0 WHERE project_key='web';
                UPDATE app.matter_state SET failures=3 WHERE project_key='beta';
                INSERT INTO app.cli_agent_turns(wid,session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at)
                  VALUES(app.current_wid(),'gamma','t',1,2,'end','{}',2);
            "#).await;
            assert_eq!(
                check(NOW + 1).await,
                vec![
                    failures("beta"),
                    format!("nexagent:stalled:{}", hash("gamma"))
                ]
            );
            let mut aborted = store.write(&ctx, &fence).await.unwrap();
            aborted.publish_memory_stalls().await.unwrap();
            drop(aborted);
            seed("UPDATE app.matter_state SET failures=0 WHERE project_key='beta'").await;
            assert!(check(NOW + 2).await.is_empty());
            publish().await;
            publish().await;
            seed("UPDATE app.matter_state SET failures=3 WHERE project_key='beta'").await;
            assert_eq!(check(NOW + 3).await, vec![failures("beta")]);
            publish().await;
            assert!(check(NOW + 4).await.is_empty());
            publish().await;
            let mut read = store.read(&ctx).await.unwrap();
            let todos: i64 = sqlx::query_scalar("SELECT count(*) FROM app.todos")
                .fetch_one(read.connection())
                .await
                .unwrap();
            assert_eq!(todos, 3);
            let rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT m.content,t.description FROM app.chat_inbox m
                 JOIN app.todos t ON m.source_key='memory-health:'||t.id
                 WHERE m.role='system' AND m.task_id IS NULL AND m.conversation_id IS NULL
                   AND m.bot_id='local' ORDER BY m.seq",
            )
            .fetch_all(read.connection())
            .await
            .unwrap();
            assert_eq!(rows.len(), 3);
            assert_eq!(rows[0].1.matches("alpha").count(), 1);
            assert!(
                rows[1].1.contains("beta")
                    && rows[1].1.contains("gamma")
                    && !rows[1].1.contains("alpha")
            );
            assert!(rows[2].1.contains("beta") && !rows[2].1.contains("gamma"));
            for (content, detail) in rows {
                assert!(!detail.contains("/private"));
                assert!(
                    !["alpha", "beta", "gamma", "/private"]
                        .iter()
                        .any(|s| content.contains(*s))
                );
            }
        }
        isolated(scenario).await;
    }
}
