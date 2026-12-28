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
            vault: Arc::new(VaultKey::from_root(&[8; 32], None).unwrap()),
            zone: "Asia/Shanghai".into(),
            allowed_private_model_hosts: vec![],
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

use core_domain::{
    access::Session,
    domains::{
        bots::{Action, Links as _, ReadLinks as _},
        finance::proxy_scope,
        identity::finance_capability,
    },
};

struct Delegation(Session);
impl GrantVerifier for Delegation {
    async fn verify(&self, v: Verification<'_>, _: &Call) -> Result<Grant> {
        let target = RouteTarget {
            wid: v.envelope.wid,
            target: Target::Workspace,
        };
        let scope = proxy_scope(target.wid, &self.0, "finance");
        Ok(v.grant(
            target,
            Principal::User("local-owner".into()),
            [finance_capability(&scope)].into(),
            1,
            Some(self.0.clone()),
        ))
    }
}

async fn delegated(wid: Uuid, method: &str, path: &'static str) -> WorkspaceContext {
    let grant = Delegation(Session {
        id: "stock_local".into(),
        version: 1,
    });
    let dst = RouteTarget {
        wid,
        target: Target::Workspace,
    };
    let proof = Key::new(&[42; 32])
        .unwrap()
        .sign(
            &envelope(
                dst,
                1,
                Uuid::new_v4(),
                Some(&grant.0),
                format!("{method} {path}"),
                path,
            )
            .unwrap(),
        )
        .unwrap();
    grant
        .check(proof.signed(), method, RouteId(path), &call())
        .await
        .unwrap()
}

#[tokio::test]
async fn stock_bot_routes_require_the_current_delegation_without_a_native_projection() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let ports = links(&db, store.clone());
        let get = delegated(db.wid, "GET", "/api/agents/skills").await;
        let post = delegated(db.wid, "POST", "/api/bots/model").await;
        let fence = post.claim(&store, &call()).await.unwrap();
        db.seed(&store,&post,&fence,r#"
            INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
            INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
            INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status)
                SELECT app.current_wid(),id,'personal','local-owner','active' FROM unnest(ARRAY['finance','other']) id;
            INSERT INTO app.agent_roles VALUES(app.current_wid(),'personal','local-owner','finance_assistant','finance');
            INSERT INTO app.stock_finance_bindings(wid,instance_id,issuer,subject,grant_id,lease,expires_at,connector_id)
                VALUES(app.current_wid(),'s','i','u','first','lease',9007199254740991,'conn');
            INSERT INTO app.stock_finance_sessions(wid,session_id,instance_id,grant_id,lease)
                VALUES(app.current_wid(),'stock_local','s','first','lease');
        "#).await;
        let read = || async {
            ports
                .authorize_read(&mut store.read(&get).await.unwrap(), Action::Skills, None)
                .await
        };
        let access = read().await.unwrap();
        assert_eq!(access.finance_bot.as_deref(), Some("finance"));
        access.check(Action::Skills, "GET", None).unwrap();
        let mut tx = store.write(&post, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let access = ports
            .authorize(&mut tx, Action::Model, Some("finance"))
            .await
            .unwrap();
        access
            .check(Action::Model, "POST", Some("finance"))
            .unwrap();
        assert!(access.check(Action::Model, "POST", Some("other")).is_err());
        tx.commit().await.unwrap();

        db.seed(
            &store,
            &post,
            &fence,
            "UPDATE app.agent_roles SET bot_id='other'",
        )
        .await;
        assert!(read().await.is_err());
        db.seed(&store, &post, &fence, "DELETE FROM app.agent_roles")
            .await;
        let unbound = read().await.unwrap();
        assert_eq!(unbound.finance_bot.as_deref(), Some(""));
        assert!(unbound.check(Action::Skills, "GET", None).is_err());
        db.seed(
            &store,
            &post,
            &fence,
            "UPDATE app.stock_finance_bindings SET grant_id='second'",
        )
        .await;
        assert!(read().await.is_err());
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn allowed_private_model_hosts_shared_between_models_and_runtime() {
    use core_domain::domains::{models::network, runtime::Candidate};
    isolated(|db| async move {
        let store = db.store().await;
        let hosts = network::parse_allowed_private_hosts(
            "Model-Relay.Example.ORG., localhost, 127.0.0.1, other-relay.example.org",
        );
        assert_eq!(
            hosts,
            vec![
                "model-relay.example.org".to_owned(),
                "other-relay.example.org".to_owned(),
            ]
        );
        let links = Arc::new(
            links(&db, store.clone()).with_allowed_private_model_hosts(hosts.clone()),
        );
        let files = Arc::new(links.files(WorkspaceCipher::from_root(&[8; 32], None).unwrap()));
        let models = links.models(files);
        let ports = Workspace {
            bots: links.clone(),
            tools: Arc::new(tools::Registry::new().unwrap()),
            origin: "http://127.0.0.1".into(),
            devices: Default::default(),
            public_core: "core".into(),
            workspace_core: "personal".into(),
            cipher: Arc::new(WorkspaceCipher::from_root(&[8; 32], None).unwrap()),
            vault: Arc::new(VaultKey::from_root(&[8; 32], None).unwrap()),
            zone: "Asia/Shanghai".into(),
            allowed_private_model_hosts: hosts.clone(),
        };

        let ctx = job_context(&links.auth).await.unwrap();
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
             INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
             INSERT INTO app.memberships(wid,workspace_id,user_id,status)
                 VALUES(app.current_wid(),'personal','local-owner','active');
             INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,version)
                 VALUES(app.current_wid(),'sess-1','personal','local-owner','native-v1',9007199254740991,1);
             INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,instructions,status)
                 VALUES(app.current_wid(),'b','personal','local-owner','Bot','','active');
             INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
                 VALUES(app.current_wid(),'conv','b','local-owner','open','personal');",
        )
        .await;

        let owner_session = Session {
            id: "sess-1".into(),
            version: 1,
        };
        let key = Key::new(&random::<32>().unwrap()).unwrap();
        let target = RouteTarget {
            wid: db.wid,
            target: Target::Workspace,
        };
        let env = envelope(
            target,
            1,
            Uuid::new_v4(),
            Some(&owner_session),
            "GET /api/models".into(),
            "/api/models",
        )
        .unwrap();
        let proof = key.sign(&env).unwrap();
        struct OwnerGrant(Session);
        impl GrantVerifier for OwnerGrant {
            async fn verify(&self, v: Verification<'_>, _: &Call) -> Result<Grant> {
                let target = RouteTarget {
                    wid: v.envelope.wid,
                    target: Target::Workspace,
                };
                Ok(v.grant(
                    target,
                    Principal::User("local-owner".into()),
                    Default::default(),
                    1,
                    Some(self.0.clone()),
                ))
            }
        }
        let owner_ctx = OwnerGrant(owner_session)
            .check(proof.signed(), "GET", RouteId("/api/models"), &call())
            .await
            .unwrap();

        let mut read = store.read(&owner_ctx).await.unwrap();
        let account = models.links.authorize_read(&mut read, None).await.unwrap();
        assert!(
            account.network
                == network::Network::Public {
                    exceptions: hosts.clone()
                }
        );
        drop(read);

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let opts = ports
            .run_options(
                &mut tx,
                &Candidate {
                    conversation: "conv".into(),
                    bot: "b".into(),
                    task: None,
                    runtime: "rs".into(),
                    selection: serde_json::Value::Null,
                    reason: None,
                    estimate: 0,
                },
            )
            .await
            .unwrap();
        assert_eq!(opts.allowed_private_model_hosts, hosts);
    })
    .await;
}
