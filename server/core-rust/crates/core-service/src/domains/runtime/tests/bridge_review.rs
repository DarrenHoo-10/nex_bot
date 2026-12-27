use super::*;
use core_domain::domains::{jobs::Reader as _, vault::VaultKey};
use external::{DmRole, Mail, MailReader, Publish, ReturnMail};

impl bridge::Jobs for Fake {
    fn recruit<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a Value,
        _: &'a str,
        _: &'a Value,
        _: &'a str,
    ) -> Pending<'a, (String, String)> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn release<'a>(&'a self, _: &'a mut PgWrite, task: &'a str) -> Pending<'a, ()> {
        assert!(matches!(task, "own" | "helper"));
        Box::pin(async { Ok(()) })
    }
    fn free<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, Option<String>> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn split_card<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn device_hint<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, String> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}

#[tokio::test]
async fn external_tools_cannot_control_jobs_without_proven_external_origin() {
    isolated(|db| async move {
        let store=db.store().await;
        let ctx=crate::domains::todos::tests::job_context(db.wid).await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        // Simulate a legacy orphan both before and after the cross-domain FK migration.
        sqlx::query("ALTER TABLE app.agent_jobs DROP CONSTRAINT IF EXISTS cross_agent_jobs_origin_task_id")
            .execute(&db.admin).await.unwrap();
        db.seed(&store,&ctx,&fence,&format!("{}{}",FIXTURE.replace("'fixture'","'local-owner'"),r#"
            DELETE FROM app.agent_task_links WHERE task_id='t';
            UPDATE app.conversation_inputs SET status='discarded',discarded_reason='privacy',content_json='{}' WHERE id='i';
            INSERT INTO app.memory_forgotten_tasks(wid,task_id) VALUES(app.current_wid(),'t');
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
                SELECT app.current_wid(),id,'b','local-owner','open','personal'
                FROM unnest(ARRAY['caller','forgotten','missing','empty','cycle','own','todo','helper']) id;
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id,authorized_session_id)
                SELECT wid,id,'b','local-owner',id,'queued',100,101,'personal',CASE WHEN id='caller' THEN 'external-bot' ELSE '' END
                FROM app.conversations WHERE id<>'c';
            INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,bot_id,priority,status,created_at,updated_at)
                VALUES(app.current_wid(),'item','personal','local-owner','item','b','普通','running',1,1);
            INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,origin_task_id,todo_id,title,brief_json,source_key,created_at)
                SELECT wid,id,'b',id,CASE id WHEN 'forgotten' THEN 't' WHEN 'missing' THEN 'absent' WHEN 'cycle' THEN 'cycle' WHEN 'own' THEN 'caller' WHEN 'helper' THEN 'todo' END,
                CASE id WHEN 'todo' THEN 'item' END,id,'{}',id,1 FROM app.conversations WHERE id NOT IN ('c','caller');
            INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key)
                SELECT wid,id,'b','job',id FROM app.agent_jobs;
            INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,
                run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
                SELECT app.current_wid(),'run-'||id,id,'personal','local-owner',id,'b','session-'||id,1,'worker','model',1,'model','active',100
                FROM unnest(ARRAY['caller','todo']) id;
            INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,
                assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
                SELECT app.current_wid(),'stop-'||id,id,'run-'||id,'personal','local-owner',id,'b','session-'||id,'entry','provider',
                'job.stop','1','connector','b','{}','{}',repeat('a',64),'executing',100 FROM unnest(ARRAY['caller','todo']) id;
        "#)).await;
        let port=bridge();
        let key=VaultKey::from_root(&[9;32],None).unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let caller=port.context(&mut tx,"caller").await.unwrap();
        assert!(caller.from_external_bot && !caller.private);
        let command=|id:&str,name:&str|json!({"id":id,"bot_id":"b","task_id":"caller","tool_name":name,"argument_hash":"a".repeat(64)});
        // The owner starts "todo" from a todo item, so no task initiated it.
        // It keeps control of the "helper" it started itself.
        for id in ["forgotten","missing","empty","cycle","todo","helper"] {
            let origin=port.context(&mut tx,id).await.unwrap();
            assert_eq!(origin.from_external_bot,!matches!(id,"forgotten"|"todo"|"helper"),"caller {id}");
            let job=tx.job(&port,id).await.unwrap();
            assert_eq!(job.view["canStop"],true);
            assert!(!job.facts.from_external_bot,"target {id}");
            for action in ["job.stop","job.message"] {
                let error=tx.job_tool(&port,&key,&command(&format!("{action}-{id}"),action),&json!({"jobId":id,"text":"interjection"})).await.unwrap_err();
                assert!(matches!(error,CoreError::Legacy{status:400,ref message,..} if message==core_domain::domains::jobs::MISSING),"{action} on {id}: {error:?}");
            }
        }
        assert!(!port.facts(&mut tx,"empty",None,None).await.unwrap().from_external_bot);
        assert!(tx.job(&port,"own").await.unwrap().facts.from_external_bot);
        let saved=tx.job_tool(&port,&key,&command("stop-caller","job.stop"),&json!({"jobId":"own"})).await.unwrap();
        assert_eq!(saved["stopped"],true);
        let mut own=command("stop-todo","job.stop");
        own["task_id"]=json!("todo");
        let saved=tx.job_tool(&port,&key,&own,&json!({"jobId":"helper"})).await.unwrap();
        assert_eq!(saved["stopped"],true);
        tx.commit().await.unwrap();
        let stopped:Vec<String>=sqlx::query_scalar("SELECT id FROM app.agent_jobs WHERE stopped_at IS NOT NULL ORDER BY id").fetch_all(&db.admin).await.unwrap();
        assert_eq!(stopped,["helper","own"]);
        let inputs:i64=sqlx::query_scalar("SELECT count(*) FROM app.conversation_inputs WHERE conversation_id IN (SELECT conversation_id FROM app.agent_jobs)").fetch_one(&db.admin).await.unwrap();
        assert_eq!(inputs,0);
    }).await;
}

#[tokio::test]
async fn imported_mail_without_a_conversation_is_a_duplicate_but_not_a_matching_notice() {
    isolated(|db| async move {
        let d=driver(&db).await;
        db.seed(&d.store,&d.ctx,&d.fence,"INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms)
            VALUES(app.current_wid(),'old','personal','b','fixture',1,'system','message','imported','legacy',100)").await;
        let port=bridge();
        let mut tx=d.tx().await;
        tx.lock_workflow().await.unwrap();
        let old=port.published(&mut tx,"b","legacy").await.unwrap().unwrap();
        assert!(old.duplicate && old.conversation_id.is_empty());
        let replay=port.publish(&mut tx,"b",Publish{role:DmRole::System,source:"legacy",content:"imported",sender:None,files:&[],session:None}).await.unwrap();
        assert!(replay.duplicate);
        assert_eq!((replay.message_id.as_str(),replay.seq),("old",1));
        let notice=ReturnMail{conversation:"c",session:"session",source:"legacy",content:"imported",notice:true};
        assert!(matches!(port.return_mail(&mut tx,"b",notice).await,Err(CoreError::InputMismatch)));
        tx.commit().await.unwrap();
    }).await;
}

#[tokio::test]
async fn read_only_inbox_and_content_share_privacy_and_topic_filters() {
    isolated(|db| async move {
        let d=driver(&db).await;
        db.seed(&d.store,&d.ctx,&d.fence,r#"
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
                SELECT app.current_wid(),id,'b','fixture',CASE WHEN id='gone' THEN 'deleted' ELSE 'open' END,'personal'
                FROM unnest(ARRAY['gone','topic','child']) id;
            INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
                VALUES(app.current_wid(),'topic','b','private','{}',100);
            INSERT INTO app.agent_topic_children VALUES(app.current_wid(),'child','topic');
            INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms,conversation_id,task_id,deleted_ms)
                SELECT app.current_wid(),id,'personal','b','fixture',seq,'user','message','body-'||id,id,100,
                    CASE WHEN id IN ('gone','child') THEN id ELSE 'c' END,CASE WHEN id='forgotten' THEN 't' END,CASE WHEN id='deleted' THEN 102 END
                FROM unnest(ARRAY['visible','deleted','gone','pending','forgotten','child']) WITH ORDINALITY AS m(id,seq);
            INSERT INTO app.message_deletion_jobs(wid,id,bot_id,message_ids,created_at) VALUES(app.current_wid(),'erase','b','["pending"]',101);
            INSERT INTO app.chat_erase_batch VALUES(app.current_wid(),'erase',1,'message','b',ARRAY['pending'],1,true);
            INSERT INTO app.memory_forgotten_tasks(wid,task_id) VALUES(app.current_wid(),'t');
        "#).await;
        let port=bridge();
        let mut read=d.store.read(&d.ctx).await.unwrap();
        let unread=port.unread(&mut read,"b",0).await.unwrap();
        assert_eq!((unread.count,unread.seq),(1,1));
        assert_eq!(port.unread(&mut read,"b",1).await.unwrap().count,0);
        drop(read);
        let mut tx=d.tx().await;
        tx.lock_workflow().await.unwrap();
        let messages=port.read(&mut tx,"b",0,20).await.unwrap();
        assert_eq!(messages.len(),1);
        assert_eq!(messages[0].content,"body-visible");
        for id in ["deleted","gone","pending","forgotten","child"] {
            assert!(port.visible(&mut tx,"b",id).await.unwrap().is_none(),"{id}");
        }
        assert!(!port.intervening(&mut tx,"b",1).await.unwrap());
    }).await;
}
