//! Transactional checks for ports installed by the workspace composition.
use super::*;
use core_domain::domains::runtime::Dependencies;
use core_store::{
    Store, WriteTx,
    domains::runtime::bridge::Workspace,
    postgres::fixture::{Database, call, isolated},
};

fn links(db: &Database, store: PgStore) -> adapters::Links {
    let key = || Key::new(&random::<32>().unwrap()).unwrap();
    let auth = WorkspaceAuth {
        store: store.clone(),
        wid: db.wid,
        epoch: 1,
        incoming: key(),
        outgoing: key(),
        endpoint: EdgeEndpoint::Loopback(SocketAddr::from(([127, 0, 0, 1], 1))),
    };
    adapters::Links::new(
        Arc::new(auth),
        "http://127.0.0.1".into(),
        Arc::new(WorkspaceCipher::from_root(&[8; 32], None).unwrap()),
        store,
    )
    .unwrap()
}

#[tokio::test]
async fn job_questions_keep_the_todo_running_on_initial_and_followup_rounds() {
    isolated(|db| async move {
        let store = db.store().await;
        let links = links(&db,store.clone());
        let ctx = job_context(&links.auth).await.unwrap();
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let ports = Workspace {
            bots: Arc::new(links),
            tools: Arc::new(tools::Registry::new().unwrap()),
            origin: "http://127.0.0.1".into(),
            devices: Default::default(),
            public_core: "core".into(),
            workspace_core: "personal".into(),
            cipher: Arc::new(WorkspaceCipher::from_root(&[8;32],None).unwrap()),
            vault: Arc::new(VaultKey::from_root(&[8;32],None).unwrap()),
            zone: "Asia/Shanghai".into(),
        };
        db.seed(&store, &ctx, &fence, r#"
            INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
            INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
            INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status)
                VALUES(app.current_wid(),'b','personal','local-owner','active');
            INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id)
                VALUES(app.current_wid(),'b','local-owner','personal');
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
                SELECT app.current_wid(),id,'b','local-owner','open','personal'
                FROM unnest(ARRAY['first','later','normal']) id;
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at,workspace_id)
                SELECT wid,id,'b','local-owner',id,'succeeded',10,50,20,'personal' FROM app.conversations;
            INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,bot_id,priority,status,task_id,created_at,updated_at)
                SELECT wid,id,'personal','local-owner',id,'b','普通','running',id,1,1 FROM app.tasks;
            INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,todo_id,title,brief_json,source_key,created_at)
                SELECT wid,id,'b',id,id,id,'{}',id,1 FROM app.todos WHERE id<>'normal';
            INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key)
                VALUES(app.current_wid(),'first','b','job','first'),(app.current_wid(),'normal','b','owner','normal');
            INSERT INTO app.agent_job_reports(wid,id,job_id,task_id,state,summary,question,automatic,created_at)
                SELECT wid,id,id,id,'question','waiting','which one?',0,12 FROM app.agent_jobs;
        "#).await;
        for task in ["first","later","normal"] {
            for _ in 0..2 {
                let mut tx = store.write(&ctx,&fence).await.unwrap();
                tx.lock_workflow().await.unwrap();
                ports.ended(&mut tx,task,"succeeded").await.unwrap();
                tx.commit().await.unwrap();
            }
            let state:(String,Vec<String>)=sqlx::query_as(
                "SELECT t.status, ARRAY(SELECT e.label FROM app.todo_events e WHERE (e.wid,e.todo_id)=(t.wid,t.id) ORDER BY e.id)
                 FROM app.todos t WHERE t.wid=$1 AND t.id=$2")
                .bind(db.wid).bind(task).fetch_one(&db.admin).await.unwrap();
            let expected = if task=="normal" {("review","AI 已交付，等待验收")} else {("running","等待你回答")};
            assert_eq!(state,(expected.0.to_owned(),vec![expected.1.to_owned()]),"{task}");
        }
    }).await
}
