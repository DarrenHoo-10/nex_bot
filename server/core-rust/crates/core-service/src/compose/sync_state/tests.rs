use super::*;
use core_store::postgres::fixture::{call, isolated};
use core_wire::domains::sync_push::Query;
use sync::Section::*;

const SEED:&str="INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
 INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'fixture','active'),(app.current_wid(),'other','active');
 INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','fixture','active'),(app.current_wid(),'foreign','other','active');
 INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,created_at) VALUES
 (app.current_wid(),'c','b','fixture','open',1),(app.current_wid(),'hidden','foreign','other','open',2);";

async fn project(tx: &mut PgRead, section: sync::Section, query: Query) -> Value {
    let client = sync::Client {
        owner: true,
        device_id: None,
        user_id: match tx.context().principal() {
            Principal::User(s) => s.clone(),
            _ => unreachable!(),
        },
        workspace_id: "personal".into(),
    };
    let cipher = WorkspaceCipher::from_workspace_key(&[17; 32]).unwrap();
    let value = read(
        tx,
        &sync::Selection::new(&query).unwrap(),
        &client,
        section,
        &cipher,
        &fixture_live("personal"),
    )
    .await
    .unwrap();
    let mut map = serde_json::Map::new();
    section.merge(&mut map, value).unwrap();
    Value::Object(map)
}

#[tokio::test]
async fn conversation_visibility_and_history_share_the_sync_snapshot() {
    isolated(|db|async move {
        let store=db.store().await;
        let ctx=core_store::test_support::workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,SEED).await;
        let mut tx=store.read(&ctx).await.unwrap();
        let before=tx.sync_head("core","personal",1).await.unwrap().snapshot.cursor;
        assert_eq!(project(&mut tx,Conversations,Query::default()).await["conversations"],
          json!([{"id":"c","bot_id":"b","title":"","created_at":1,"task_id":null,"task_status":null}]));
        let q=||Query{bot:"b".into(),view:"workspace".into(),page:"chat".into(),..Default::default()};
        db.seed(&store,&ctx,&fence,"INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id)
            VALUES(app.current_wid(),'b','fixture','personal');
          INSERT INTO app.message(wid,id,bot_id,workspace_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id)
          VALUES(app.current_wid(),'m','b','personal','fixture',1,'user','message','m','test',1,'c'),
                (app.current_wid(),'secret','b','personal','fixture',2,'user','message','secret-submit:1','hidden',2,'c')").await;
        assert_eq!(project(&mut tx,History,q()).await["historySeq"],0);
        assert_eq!(project(&mut tx,Journal,q()).await["journal"],json!([]));
        assert_eq!(tx.sync_head("core","personal",2).await.unwrap().snapshot.cursor,before);
        drop(tx);
        let mut tx=store.read(&ctx).await.unwrap();
        assert_eq!(project(&mut tx,History,q()).await["historySeq"],1);
        assert!(tx.sync_head("core","personal",3).await.unwrap().snapshot.cursor>before);
    }).await;
}

use core_domain::{
    access::{Grant, GrantVerifier, Session, SignedEnvelope, Verification},
    ports::Authorize,
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
struct FixtureOwner(Uuid, Principal);
impl GrantVerifier for FixtureOwner {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            self.1.clone(),
            Default::default(),
            1,
            matches!(self.1, Principal::User(_)).then_some(Session {
                id: "owner".into(),
                version: 1,
            }),
        ))
    }
}
pub(super) async fn context(wid: Uuid, principal: Principal) -> WorkspaceContext {
    let owner = matches!(principal, Principal::User(_));
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: owner.then_some("owner".into()),
        session_version: owner.then_some(1),
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "test".into(),
    })
    .expect("request");
    FixtureOwner(wid, principal)
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            "POST",
            RouteId("/fixture"),
            &call(),
        )
        .await
        .expect("authorized")
}

#[tokio::test]
async fn cards_and_plans_match_workspace_selection() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = context(db.wid,Principal::User("local-owner".into())).await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,&SEED.replace("'fixture'","'local-owner'")).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,objective)
          VALUES(app.current_wid(),'t','b','local-owner','c','running',1,2,'test')").await;
        let mut tx=store.read(&ctx).await.unwrap();
        let tasks=project(&mut tx,Tasks,Query::default()).await["tasks"].take();
        assert_eq!(tasks.as_array().unwrap().len(),1);
        assert_eq!(tasks[0]["root_conversation_id"],"c");
        assert!(tasks[0]["computer_device_id"].is_null());
        let cards=project(&mut tx,Chat,Query::default()).await;
        assert_eq!(cards,json!({"plans":[],"jobs":[],"jobHistoryBotIds":[],"memories":[],"delegations":[]}));
        let plans=core_store::domains::runtime::state::task_plans(tasks.as_array().unwrap(),vec![
            json!({"task":"t","id":"p","bot":"b","tool":"plan.propose","args":{"title":"T","steps":[{"text":"one"},{"text":"two"}]},"start":1,"status":"succeeded"}),
            json!({"task":"t","tool":"plan.update","status":"succeeded","args":{"steps":[{"done":true}],"note":"ok"}})
        ]).unwrap();
        assert_eq!(plans[0]["steps"],json!([{"title":"one","state":"done","note":"ok"},{"title":"two","state":"running"}]));
    }).await;
}

#[tokio::test]
async fn roster_and_models_use_the_same_active_bots() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=context(db.wid,Principal::User("local-owner".into())).await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,&SEED.replace("'fixture'","'local-owner'")).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id)
          VALUES(app.current_wid(),'b','local-owner','personal');
          INSERT INTO app.message(wid,id,bot_id,workspace_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id)
          VALUES(app.current_wid(),'m','b','personal','local-owner',1,'assistant','result','answer:t','password:synthetic',1,'c')").await;
        let mut tx=store.read(&ctx).await.unwrap();
        let cards=project(&mut tx,Roster,Query::default()).await;
        assert_eq!(cards["bots"].as_array().unwrap().len(),1);
        assert_eq!(cards["bots"][0]["unread_count"],1);
        assert_eq!(cards["bots"][0]["notification_preview"],"发来新消息");
        let models=project(&mut tx,Models,Query::default()).await;
        assert_eq!(models["modelStatus"],json!({"b":{"ready":false,"reason":"no_provider"}}));
        assert!(models.get("config").is_none());
    }).await;
}

const LOGIN:&str="INSERT INTO app.memberships(wid,workspace_id,user_id,status) VALUES(app.current_wid(),'personal','local-owner','active');
 INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,version)
 VALUES(app.current_wid(),'owner','personal','local-owner','native-v1',9000000000000,1);";
#[tokio::test]
async fn overview_and_settings_expose_public_fields_only() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = context(db.wid, Principal::User("local-owner".into())).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            &SEED.replace("'fixture'", "'local-owner'"),
        )
        .await;
        db.seed(&store, &ctx, &fence, LOGIN).await;
        let mut tx = store.read(&ctx).await.unwrap();
        let head = project(&mut tx, Overview, Query::default()).await;
        assert_eq!(head["workspaceAdmin"], true);
        assert_eq!(head["node"]["hosted"], true);
        assert_eq!(
            head["cliAgents"],
            json!({"running":0,"waiting":0,"needsYou":0,"paused":false})
        );
        let settings = project(&mut tx, Settings, Query::default()).await;
        assert_eq!(settings["devices"], json!([]));
        assert_eq!(settings["connectorMonitors"], json!([]));
        assert_eq!(settings["connectorCatalog"][1]["id"], "github");
    })
    .await;
}

#[path = "compare.rs"]
mod compare;

/// Twice the measured main workspace (1,090 messages and 1,017 tasks).
#[tokio::test]
async fn full_projection_at_twice_the_workspace_volume() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=context(db.wid,Principal::User("local-owner".into())).await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,&SEED.replace("'fixture'","'local-owner'")).await;
        db.seed(&store,&ctx,&fence,LOGIN).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id,next_seq)
          VALUES(app.current_wid(),'b','local-owner','personal',2181)").await;
        for start in (1..=2180).step_by(128) {
            let end=(start+127).min(2180);
            let batch=format!("INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at,objective)
              SELECT app.current_wid(),'t'||n,'b','local-owner','c','succeeded',n,n+2,n+1,'bounded'
              FROM generate_series({start},{end}) n WHERE n<=2034;
              INSERT INTO app.message(wid,id,bot_id,workspace_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id)
              SELECT app.current_wid(),'m'||n,'b','personal','local-owner',n,'assistant','result','answer:'||n,
              repeat('a',CASE WHEN n%5=0 THEN 4096 ELSE 400 END),n,'c' FROM generate_series({start},{end}) n");
            db.seed(&store,&ctx,&fence,&batch).await;
        }
        let start=std::time::Instant::now();
        let mut tx=store.read(&ctx).await.unwrap();
        let selection=sync::Selection::new(&Query::default()).unwrap();
        let mut result=serde_json::Map::new();
        let live=fixture_live("personal");
        let cipher=WorkspaceCipher::from_workspace_key(&[17;32]).unwrap();
        let client=sync::Client{owner:true,user_id:"local-owner".into(),workspace_id:"personal".into(),device_id:None};
        for section in selection.sections(true){
            let fields=read(&mut tx,&selection,&client,section,&cipher,&live).await.unwrap();
            section.merge(&mut result,fields).unwrap();
        }
        let cursor=tx.sync_head("core","personal",sync::now_ms()).await.unwrap().snapshot.cursor;
        eprintln!("D03 2180 messages, 2034 tasks, full projection {:?}, cursor {cursor}",start.elapsed());
        assert_eq!(result["tasks"].as_array().unwrap().len(),200);
        assert_eq!(result["tasks"][0]["id"],"t2034");
        assert_eq!(result["bots"][0]["unread_count"],2180);
        assert_eq!(result["bots"][0]["notification_seq"],2180);
    }).await;
}

pub(super) fn fixture_live(workspace: &str) -> Live {
    use core_domain::domains::connectors;
    Live {
        devices: overview::Devices::Fixture,
        usage: Mutex::default(),
        workspace: workspace.to_owned(),
        catalog: Some(connectors::catalog(&connectors::Config {
            origin: "http://127.0.0.1".into(),
            google: None,
            github: None,
            allow_private: false,
        })),
        vault: Arc::new(VaultKey::from_root(&[17; 32], None).unwrap()),
    }
}

#[tokio::test]
async fn connector_rule_matches_the_named_tool_in_the_current_catalog() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=context(db.wid,Principal::User("local-owner".into())).await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,&SEED.replace("'fixture'","'local-owner'")).await;
        db.seed(&store,&ctx,&fence,r#"INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode)
           VALUES(app.current_wid(),'b','personal','local-owner','{}','ask');
           INSERT INTO app.personal_connectors(wid,id,name,url,transport,tools_json,created_at)
           VALUES(app.current_wid(),'connector','Account','https://example.invalid','http','[{"name":"gmail.search"}]',1);
           INSERT INTO app.agent_approval_rules(wid,id,bot_id,action,target_id,operation,policy_version,resource_version,created_at)
           VALUES(app.current_wid(),'r1','b','connector.call','connector','gmail.search',1,1,1),
                 (app.current_wid(),'r2','b','connector.call','connector','gmail.other',1,1,2)"#).await;
        let rules=store.read(&ctx).await.unwrap().state_approval_rules().await.unwrap();
        assert_eq!(rules[0]["active"],true);
        assert_eq!(rules[1]["active"],false);
    }).await;
}

#[tokio::test]
async fn projections_are_request_scoped_and_only_workspace_reuses_recent_usage() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = context(db.wid, Principal::User("local-owner".into())).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            &SEED.replace("'fixture'", "'local-owner'"),
        )
        .await;
        let mut tx = store.read(&ctx).await.unwrap();
        let live = fixture_live("personal");
        let client = sync::Client {
            owner: true,
            user_id: "local-owner".into(),
            workspace_id: "personal".into(),
            device_id: None,
        };
        let cipher = WorkspaceCipher::from_workspace_key(&[17; 32]).unwrap();
        let selection = sync::Selection::new(&Query::default()).unwrap();
        for section in [Roster, Tasks, Chat, Models, Owner] {
            read(&mut tx, &selection, &client, section, &cipher, &live)
                .await
                .unwrap();
        }
        assert!(
            selection.rows.models.initialized()
                && selection.rows.tasks.initialized()
                && selection.rows.masks.initialized()
        );
        let next = sync::Selection::new(&Query::default()).unwrap();
        assert!(
            !next.rows.models.initialized()
                && !next.rows.tasks.initialized()
                && !next.rows.masks.initialized()
        );
        *live.usage.lock().unwrap() = Some((Instant::now(), json!(["recent"])));
        assert_eq!(
            live.model_usage(&mut tx, true).await.unwrap(),
            json!(["recent"])
        );
        assert_eq!(live.model_usage(&mut tx, false).await.unwrap(), json!([]));
        *live.usage.lock().unwrap() =
            Some((Instant::now() - Duration::from_secs(11), json!(["expired"])));
        assert_eq!(live.model_usage(&mut tx, true).await.unwrap(), json!([]));
    })
    .await;
}

#[tokio::test]
async fn inbox_counts_follow_reads_erasure_and_owner_on_the_same_snapshot() {
    isolated(|db| async move {
        let store = db.store().await;
        let owner = context(db.wid,Principal::User("local-owner".into())).await;
        let other = context(db.wid,Principal::User("other".into())).await;
        let fence = owner.claim(&store,&call()).await.unwrap();
        db.seed(&store,&owner,&fence,&SEED.replace("'fixture'","'local-owner'")).await;
        db.seed(&store,&owner,&fence,"INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id,next_seq)
            VALUES(app.current_wid(),'b','local-owner','personal',2),(app.current_wid(),'foreign','other','personal',1);
            INSERT INTO app.message(wid,id,bot_id,workspace_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id)
            VALUES(app.current_wid(),'m','b','personal','local-owner',1,'assistant','result','answer:t',repeat('x',300),1,'c')").await;
        let mut old = store.read(&owner).await.unwrap();
        let compact = old.state_inboxes(true).await.unwrap();
        assert_eq!(compact["b"].0["last_message"],"x".repeat(180));
        assert_eq!(compact["b"].0["unread_count"],1);
        assert!(compact["b"].1.is_some());
        let foreign = store.read(&other).await.unwrap().state_inboxes(true).await.unwrap();
        assert!(!foreign.contains_key("b") && foreign.contains_key("foreign"));
        db.seed(&store,&owner,&fence,"UPDATE app.inbox SET read_seq=1 WHERE bot_id='b'").await;
        let seen = store.read(&owner).await.unwrap().state_inboxes(false).await.unwrap();
        assert_eq!(seen["b"].0["unread_count"],0);
        assert!(seen["b"].1.is_none());
        assert_eq!(seen["b"].0["last_message"],"x".repeat(300));
        assert_eq!(old.state_inboxes(true).await.unwrap(),compact);
        drop(old);
        db.seed(&store,&owner,&fence,"UPDATE app.message SET deleted_ms=2 WHERE id='m'").await;
        let gone = store.read(&owner).await.unwrap().state_inboxes(true).await.unwrap();
        assert!(gone["b"].0["last_message"].is_null());
    }).await;
}
