use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use core_domain::domains::runtime::{Candidate, Dependencies};
use core_store::{
    WriteTx,
    domains::vault::Audit,
    postgres::fixture::{call, isolated},
};
use core_wire::runner::v1::Content;

const CHAT: &str = r#"
INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
INSERT INTO app.bots(wid,id,name,workspace_id,owner_user_id,status)
 SELECT app.current_wid(),id,id,'personal','local-owner','active' FROM unnest(ARRAY['bot','peer']) id;
INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id,next_seq)
 SELECT wid,id,'local-owner','personal',20 FROM app.bots;
INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version)
 SELECT wid,id,'personal','local-owner','{"inheritDefaults":true}','ask',1 FROM app.bots;
INSERT INTO app.bot_public_profiles(wid,bot_id,workspace_id,owner_user_id,expertise_json)
 SELECT wid,id,'personal','local-owner','["expertise-marker"]' FROM app.bots;
INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id,next_input_seq)
 SELECT app.current_wid(),id,'bot','local-owner','open','personal',2
 FROM unnest(ARRAY['chat','topic','other','old','fresh','erased','scoped']) id;
INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id,run_generation,authorized_session_id)
 VALUES(app.current_wid(),'t','bot','local-owner','chat','running',1,9999999999999,'personal',1,'sess');
INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key)
 VALUES(app.current_wid(),'t','bot','owner','owner-task:t');
INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
 VALUES(app.current_wid(),'runtime','personal','local-owner','chat','bot','runtime','1','1','active',1);
INSERT INTO app.run_lease(wid,conversation_id,run_id,generation,task_id,runtime_id,owner_epoch,checkpoint_id,through,deadline_ms,created_ms)
 VALUES(app.current_wid(),'chat','run',1,'t','runtime',1,'run',0,9999999999999,1);
"#;

fn run() -> Run {
    Run {
        id: "run".into(),
        generation: 1,
        task: Some("t".into()),
        bot: "bot".into(),
        conversation: "chat".into(),
        runtime: "runtime".into(),
        deadline: 9999999999999,
        through: 0,
    }
}

#[tokio::test]
async fn prompt_and_handover_scope_private_context_and_published_reports() {
    isolated(|db| async move {
        let store = db.store().await;
        let (job, ws) = tools::fixture_workspace(store.clone(),db.wid).await;
        let fence = job.claim(&store,&call()).await.unwrap();
        db.seed(&store,&job,&fence,CHAT).await;
        db.seed(&store,&job,&fence,r#"
            INSERT INTO app.assistant_core_memory VALUES(app.current_wid(),'bot','bot',
              '{"about":["owner-only private-value"],"topics":[]}',1,1);
            INSERT INTO app.conversation_note_items(wid,conversation_id,id,seq,bot_id,kind,text,source,task_id,created_at,updated_at)
              VALUES(app.current_wid(),'chat','r1',1,'bot','rule','private-rule private-value','message:original','t',1,2);
            INSERT INTO app.context_checkpoints(wid,id,bot_id,task_id,conversation_id,summary,first_entry,last_entry,tokens_before,created_at)
              VALUES(app.current_wid(),'last','bot','t','chat','checkpoint','e1','e2',123,10);
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at,workspace_id)
              SELECT wid,id,'bot','local-owner',id,'succeeded',1,100,20,'personal' FROM app.conversations
              WHERE id IN ('old','fresh','erased','scoped');
            INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,origin_task_id,title,brief_json,source_key,created_at)
              SELECT wid,id,'bot',id,'t',id||'-title','{}',id,1 FROM app.tasks WHERE id<>'t';
            INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,source_key,content,task_id,created_ms)
              SELECT wid,'m-'||id,'personal','bot','local-owner',row_number() OVER (ORDER BY id),'assistant','result',
                     'job-report:'||id,'report-'||id,id,20 FROM app.agent_jobs;
            INSERT INTO app.agent_job_reports(wid,id,job_id,task_id,state,summary,detail,message_id,automatic,created_at)
              SELECT wid,id,id,id,'ready','summary-'||id,'  detail private-value  ','m-'||id,0,
                     CASE WHEN id='old' THEN 10 ELSE 20 END FROM app.agent_jobs;
            INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
              VALUES(app.current_wid(),'topic','bot','private','{}',1);
            INSERT INTO app.agent_topic_children VALUES(app.current_wid(),'scoped','topic');
            INSERT INTO app.memory_forgotten_tasks(wid,task_id) VALUES(app.current_wid(),'erased');
        "#).await;
        let mut tx=store.write(&job,&fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        tx.vault_create(&ws.vault,&json!({"scene":"Fixture","form":{"fields":[{"key":"k","label":"K","type":"password"}]},
            "values":{"k":"private-value"}}),"user",&Audit::app("user",None)).await.unwrap();
        let work = Candidate { task:Some("t".into()),bot:"bot".into(),conversation:"chat".into(),
            runtime:"runtime".into(),selection:json!({}),reason:None,estimate:0 };
        let plan=ws.run_options(&mut tx,&work).await.unwrap();
        assert!(plan.system_prompt.contains("owner-only"));
        assert!(plan.system_prompt.contains("expertise-marker"));
        assert!(plan.system_prompt.contains("agent-reach"));
        assert!(!plan.system_prompt.contains("private-value"));
        assert!(!plan.system_prompt.contains("private-rule"));
        assert!(plan.volatile_prompt.contains("private-rule"));
        assert!(plan.volatile_prompt.contains("report-fresh"));
        assert!(!plan.volatile_prompt.contains("private-value"));
        assert!(!plan.volatile_prompt.contains("report-scoped"));
        let info=ws.context(&mut tx,&run(),&[]).await.unwrap();
        assert_eq!(info.job_reports.len(),1);
        assert_eq!(info.job_reports[0].source,"message:m-fresh");
        assert!(info.job_reports[0].detail.as_deref().unwrap().starts_with("detail "));
        assert_eq!(info.notes_snapshot.get("r1"),Some(&2));
        assert!(!json!(info).to_string().contains("private-value"));
        tx.commit().await.unwrap();
        db.seed(&store,&job,&fence,"INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
            VALUES(app.current_wid(),'chat','bot','public','{}',2)").await;
        let mut tx=store.write(&job,&fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let plan=ws.run_options(&mut tx,&work).await.unwrap();
        assert!(!plan.system_prompt.contains("owner-only"));
        assert!(!plan.volatile_prompt.contains("private-rule"));
        assert!(!plan.volatile_prompt.contains("report-fresh"));
        let info=ws.context(&mut tx,&run(),&[]).await.unwrap();
        assert!(info.job_reports.is_empty() && info.working_note.is_none() && info.notes_snapshot.is_empty());
    }).await;
}

#[tokio::test]
async fn input_media_requires_live_bound_message_on_every_chunk() {
    isolated(|db| async move {
        let store=db.store().await;
        let (job, mut ws)=tools::fixture_workspace(store.clone(),db.wid).await;
        let fence=job.claim(&store,&call()).await.unwrap();
        db.seed(&store,&job,&fence,CHAT).await;
        let root = [42;32];
        let key = || WorkspaceCipher::from_root(&root,None).unwrap();
        let auth=Arc::new(WorkspaceAuth{store:store.clone(),wid:db.wid,epoch:1,
            incoming:Key::new(&[1;32]).unwrap(),outgoing:Key::new(&[2;32]).unwrap(),
            endpoint:EdgeEndpoint::Loopback(SocketAddr::from(([127,0,0,1],1)))});
        let links=Arc::new(adapters::Links::new(auth,ws.origin.clone(),ws.cipher.clone(),store.clone()).unwrap());
        let registry=tools::Registry::new().unwrap();
        registry.bind_services(tools::Services{store:store.clone(),job:job.clone(),shutdown:CancellationToken::new(),
            files:Arc::new(links.files(key())),pdf:None,models:Default::default(),connectors:Default::default(),
            feishu:None,finance:None,vault:ws.vault.clone()}).unwrap();
        ws.tools=Arc::new(registry);
        let bytes=b"\x89PNG\r\n\x1a\nfixture-image";
        let up=attachments::upload(&json!({"botId":"bot","name":"picture.png","data":STANDARD.encode(bytes)}),&key()).unwrap();
        let id=up.file.id.clone();
        let mut tx=store.write(&job,&fence).await.unwrap();
        tx.save_attachment(up,"sess",0,None).await.unwrap();
        tx.commit().await.unwrap();
        db.seed(&store,&job,&fence,&format!(r#"
            INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,sender_session_id,client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
             VALUES(app.current_wid(),'input','personal','local-owner','bot','chat','t','sess','client',1,'start','{{"text":"[picture](/api/attachments/{id})"}}',repeat('a',64),'accepted',1);
            INSERT INTO app.runtime_input_deliveries(wid,input_id,workspace_id,owner_user_id,bot_id,conversation_id,runtime_session_id,channel,status,created_at)
             VALUES(app.current_wid(),'input','personal','local-owner','bot','chat','runtime','prompt','pending',1);
            INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,source_key,content,task_id,conversation_id,created_ms)
             VALUES(app.current_wid(),'picture','personal','bot','local-owner',1,'user','message','agent-input:bot:client','[picture](/api/attachments/{id})','t','chat',1);
            UPDATE app.chat_attachments SET message_id='picture' WHERE id='{id}';
        "#)).await;
        let mut wrong = run();
        wrong.conversation = "other".into();
        let run=run();
        let mut tx=store.read(&job).await.unwrap();
        let inputs=tx.live_inputs(&run,0).await.unwrap();
        assert!(matches!(&inputs[0].content[1],Content::Media(m) if m.attachment_ref==id && m.mime=="image/png"));
        drop(tx);
        let chunk=ws.media(&run,&id,0,8,&call()).await.unwrap();
        assert_eq!(chunk,(STANDARD.encode(&bytes[..8]),false));
        assert!(matches!(ws.media(&wrong,&id,0,8,&call()).await,Err(CoreError::NotFound)));
        db.seed(&store,&job,&fence,"UPDATE app.message SET deleted_ms=3 WHERE id='picture'").await;
        assert!(matches!(ws.media(&run,&id,8,20,&call()).await,Err(CoreError::NotFound)));
    }).await;
}

#[test]
fn images_are_dropped_whole_on_raw_or_encoded_secret() {
    let bytes = b"\x89PNG\r\n\x1a\nprivate-value";
    let mut masks = Masks::default();
    assert!(!tainted(bytes, &masks));
    masks.include_injected("private-value");
    assert!(tainted(bytes, &masks));
    let mut encoded = Masks::default();
    encoded.include_injected(&STANDARD.encode(bytes));
    assert!(tainted(bytes, &encoded));
}

#[tokio::test]
async fn discussion_and_detached_group_tasks_never_fall_back_to_owner_context() {
    isolated(|db| async move {
        let store = db.store().await;
        let (job, ws) = tools::fixture_workspace(store.clone(), db.wid).await;
        let fence = job.claim(&store, &call()).await.unwrap();
        db.seed(&store, &job, &fence, CHAT).await;
        db.seed(&store, &job, &fence, r#"
            INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at,lead_bot_id)
              VALUES(app.current_wid(),'g','fixture-room','{}',1,0,0,1,'bot');
            INSERT INTO app.group_members(wid,group_id,bot_id,position,manager)
              VALUES(app.current_wid(),'g','bot',1,1),(app.current_wid(),'g','peer',2,0);
            INSERT INTO app.group_roots(wid,id,used,stopped,session_id,fallback_used)
              VALUES(app.current_wid(),'r',0,0,'sess',0);
            INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending)
              VALUES(app.current_wid(),'m','g','r','我','讨论','[]','discuss','',1,0);
            INSERT INTO app.group_task_origins VALUES(app.current_wid(),'t','r','g',1);
            INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,external_unread,attempt)
              VALUES(app.current_wid(),'d','g','r','m','bot','summary','running','','t',0,1);
        "#).await;
        let work = Candidate { task:Some("t".into()),bot:"bot".into(),conversation:"chat".into(),
            runtime:"runtime".into(),selection:json!({}),reason:None,estimate:0 };
        let mut tx = store.write(&job, &fence).await.unwrap();
        let plan = ws.run_options(&mut tx, &work).await.unwrap();
        assert!(plan.system_prompt.contains("fixture-room"));
        assert!(plan.system_prompt.contains("这是群讨论"));
        assert!(plan.system_prompt.contains("expertise-marker"));
        assert!(!plan.system_prompt.contains("常用工具"));
        assert!(plan.volatile_prompt.is_empty());
        drop(tx);
        db.seed(&store, &job, &fence, "UPDATE app.group_deliveries SET task_id=NULL").await;
        let mut tx = store.write(&job, &fence).await.unwrap();
        let plan = ws.run_options(&mut tx, &work).await.unwrap();
        assert!(plan.system_prompt.contains("公开群任务的子任务"));
        assert!(!plan.system_prompt.contains("expertise-marker"));
        assert!(plan.volatile_prompt.is_empty());
    }).await;
}
