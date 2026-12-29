//! Real schema 143, production command boundary and installed PG identities.
use super::*;
use crate::import::preflight::channels::inspect;
use core_domain::legacy_crypto::WorkspaceCipher;

const ORIGINAL: &str = r#"{ "text": "prior", "extra": 1 }"#;

fn populate(src: &Connection) {
    src.execute_batch("
        INSERT INTO user_sessions(id,workspace_id,user_id,token_hash,protocol,revocation_mode,created_at,expires_at)
          VALUES('owner','personal','local-owner',printf('%064d',1),'local','local',1,4102444800000);
        INSERT INTO conversations(id,workspace_id,owner_user_id,bot_id,title,status,created_at)
          VALUES('old-c','personal','local-owner','bot','old','open',1);
        INSERT INTO tasks(id,workspace_id,owner_user_id,conversation_id,bot_id,initiated_by_session_id,
             authorized_session_id,objective,status,legacy_max_model_calls,legacy_max_tool_calls,
             legacy_token_budget,legacy_deadline_at,created_at,ended_at)
          VALUES('old','personal','local-owner','old-c','bot','owner','owner','x','succeeded',1,1,1,10,1,2);
        INSERT INTO personal_connectors(id,workspace_id,owner_user_id,name,url,transport,kind,created_at)
          SELECT id,'personal','local-owner',id,'','http',kind,1 FROM
            (SELECT 'a' id,'feishu' kind UNION ALL SELECT 'private','feishu' UNION ALL SELECT 'wc','wecom');
        INSERT INTO personal_wecom_task_origins(rowid,task_id,connector_id,bot_id,receiver_generation,chat_id,chat_type,sender_userid)
          VALUES(91,'old','wc','bot',7,'u','single','u');").unwrap();
    let cipher = WorkspaceCipher::from_root(&[42; 32], None).unwrap();
    for app in ["a", "private"] {
        src.execute("INSERT INTO personal_feishu_apps(connector_id,app_id,brand,app_secret,owner_open_id,bot_id,created_at)
            VALUES(?1,?1,'feishu',?2,'alice','bot',1)",[app,&cipher.encrypt("synthetic").unwrap()]).unwrap();
    }
    src.execute("INSERT INTO personal_wecom_apps(connector_id,wecom_bot_id,bot_secret,bot_id,receiver_generation,connection,created_at)
         VALUES('wc','team',?,'bot',7,'idle',1)",[cipher.encrypt("synthetic").unwrap()]).unwrap();
    src.execute("INSERT INTO personal_feishu_messages(rowid,message_id,app_id,chat_id,chat_type,sender_open_id,created_at,state,payload)
         VALUES(87,'before','private','c','p2p','alice',5,'routed',?1),
                (89,'shared-before','a','shared','p2p','alice',6,'routed',?1)",[ORIGINAL]).unwrap();
}

async fn instance(db: &Database) -> Uuid {
    sqlx::query_scalar(
        "SELECT receiver_instance FROM app.personal_feishu_apps WHERE wid=$1 AND app_id='private'",
    )
    .bind(db.wid)
    .fetch_one(&db.admin)
    .await
    .unwrap()
}

#[tokio::test]
async fn frozen_history_never_becomes_a_receipt_and_private_instance_survives_restart() {
    controlled(|db,control,_|async move {
        let (edge,system)=scopes(&db).await;
        let dir=Folder::new();
        let [pre,public,primary]=memory::snapshot_with(&dir.0,db.cut,db.wid,edge,system,(None,""),populate);
        let registry=Registry::production().unwrap();
        let connect=memory::Installed{admin:db.admin.clone(),control,oid:system.1};
        let hash=contract::source_digest(&primary.paths(Action::Primary)).unwrap();
        db.admin.execute("UPDATE control.authority SET phase='HOLD',cut_epoch=0").await.unwrap();
        assert_eq!(execute(Action::Preflight,&pre,&registry,&connect,|_|true).await.unwrap(),json!(true));
        db.admin.execute("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1").await.unwrap();
        let gateway=execute(Action::Public,&public,&registry,&connect,|_|true).await.unwrap();
        assert_eq!(gateway["sealed"],true);
        sqlx::query("UPDATE control.authority SET phase='RUST_ACTIVE' WHERE wid=$1").bind(edge).execute(&db.admin).await.unwrap();
        let paused=execute(Action::Primary,&primary,&registry,&connect,|r| !r.mappings.iter()
            .any(|m|m.target=="app.personal_feishu_apps" && m.inserted_this_run>0)).await;
        assert_eq!(paused,Err(Error::Interrupted));
        let first=instance(&db).await;
        assert!(!first.is_nil());
        let mapping:String=sqlx::query_scalar("SELECT mapping FROM control.import_batch WHERE wid=$1 AND state='loading'")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        let previous=mapping.replace(":channel-input-v2",":channel-input-v1");
        assert_ne!(previous,mapping);
        let update="UPDATE control.import_batch SET mapping=$2 WHERE wid=$1";
        sqlx::query(update).bind(db.wid).bind(previous).execute(&db.admin).await.unwrap();
        assert_eq!(execute(Action::Primary,&primary,&registry,&connect,|_|panic!()).await,Err(Error::BatchConflict));
        sqlx::query(update).bind(db.wid).bind(mapping).execute(&db.admin).await.unwrap();
        let proof=execute(Action::Primary,&primary,&registry,&connect,|_|true).await.unwrap();
        assert_eq!(proof["sealed"],true);
        assert_eq!(instance(&db).await,first);
        assert_eq!(execute(Action::Primary,&primary,&registry,&connect,|_|panic!()).await.unwrap(),proof);
        assert_eq!(instance(&db).await,first);
        assert_eq!(contract::source_digest(&primary.paths(Action::Primary)).unwrap(),hash);
        let kept:bool=sqlx::query_scalar("SELECT
            (SELECT array_agg(app_id)=ARRAY['a'] FROM control.shared_feishu_apps WHERE wid=$2)
            AND (SELECT array_agg(app_id)=ARRAY['a'] FROM app.feishu_shared_apps WHERE wid=$1)
            AND (SELECT array_agg(app_id)=ARRAY['private'] FROM app.personal_feishu_apps WHERE wid=$1)
            AND NOT EXISTS(SELECT FROM pg_attribute WHERE attrelid IN
               ('control.shared_feishu_apps'::regclass,'app.feishu_shared_apps'::regclass) AND attname='receiver_instance')
            AND (SELECT legacy_seq=87 AND payload=$3 AND state='routed' AND client_id IS NULL
              AND receiver_instance IS NULL AND input_message_id IS NULL AND shared_receiver_pin IS NULL
              FROM app.personal_feishu_messages WHERE wid=$1 AND message_id='before')
            AND (SELECT legacy_seq=89 AND app_id='a' AND payload=$3 AND state='routed'
              AND receiver_instance IS NULL AND shared_receiver_pin IS NULL AND input_message_id IS NULL AND client_id IS NULL
              FROM app.personal_feishu_messages WHERE wid=$1 AND message_id='shared-before')
            AND (SELECT legacy_seq=91 AND receiver_generation=7 AND chat_id='u' AND sender_userid='u'
              AND input_message_id IS NULL AND input_client_id IS NULL
              FROM app.personal_wecom_task_origins WHERE wid=$1 AND task_id='old')")
            .bind(db.wid).bind(edge).bind(ORIGINAL).fetch_one(&db.admin).await.unwrap();
        assert!(kept);
        intake::after_restart(&db,first).await;
    }).await;
}

#[tokio::test]
async fn pending_payload_stops_backup_and_stopped_cut_before_first_batch() {
    controlled(|db, control, _| async move {
        let (edge, system) = scopes(&db).await;
        let dir = Folder::new();
        let [pre, public, _] =
            memory::snapshot_with(&dir.0, db.cut, db.wid, edge, system, (None, ""), |src| {
                populate(src);
                assert_eq!(
                    src.execute(
                        "UPDATE personal_feishu_messages SET state='retry' WHERE app_id='private'",
                        []
                    )
                    .unwrap(),
                    1
                );
                assert_eq!(
                    inspect(src).unwrap(),
                    [("personal_feishu_messages", "state", "channel_pending", 1)]
                );
            });
        let registry = Registry::production().unwrap();
        let connect = memory::Installed {
            admin: db.admin.clone(),
            control,
            oid: system.1,
        };
        db.admin
            .execute("UPDATE control.authority SET phase='HOLD',cut_epoch=0")
            .await
            .unwrap();
        assert_eq!(
            execute(Action::Preflight, &pre, &registry, &connect, |_| true).await,
            Err(Error::Integrity)
        );
        db.admin
            .execute("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1")
            .await
            .unwrap();
        assert_eq!(
            execute(Action::Public, &public, &registry, &connect, |_| panic!()).await,
            Err(Error::Integrity)
        );
        assert!(
            !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT FROM control.import_batch)")
                .fetch_one(&db.admin)
                .await
                .unwrap()
        );
    })
    .await;
}

mod intake {
    use super::*;
    use core_domain::domains::{
        conversations::Pending,
        feishu::{Connector, Hooks},
        shared_feishu::{digest as delivery_digest, source},
    };
    use core_store::{
        Store, WriteTx,
        domains::conversations::fixture::Local,
        postgres::{PgRead, PgWrite, fixture::call},
    };
    use core_wire::{
        domains::{
            feishu::{Approval, Report},
            shared_feishu::{Delivery, Scope},
        },
        internal::{RouteTarget, Target},
    };

    struct Session;
    impl Hooks<PgWrite, PgRead> for Session {
        fn check_connector<'a>(&'a self, _: &'a mut PgRead, _: &'a str, _: i64) -> Pending<'a, ()> {
            unreachable!()
        }
        fn connector<'a>(&'a self, _: &'a mut PgWrite, _: Connector<'a>) -> Pending<'a, ()> {
            unreachable!()
        }
        fn session<'a>(
            &'a self,
            _: &'a mut PgWrite,
            app: &'a str,
            chat: &'a str,
        ) -> Pending<'a, String> {
            assert_eq!((app, chat), ("private", "c"));
            Box::pin(async { Ok("owner".into()) })
        }
        fn pending<'a>(&'a self, _: &'a mut PgWrite, _: usize) -> Pending<'a, Vec<Approval>> {
            unreachable!()
        }
        fn decide<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a Json) -> Pending<'a, Json> {
            unreachable!()
        }
        fn report_topic<'a>(
            &'a self,
            _: &'a mut PgWrite,
            _: &'a Report,
            _: &'a str,
            _: &'a str,
            _: &'a str,
        ) -> Pending<'a, String> {
            unreachable!()
        }
    }

    pub(super) async fn after_restart(db: &Database, first: Uuid) {
        db.phase("RUST_ACTIVE").await;
        let store = db.fresh_store().await;
        let ctx = core_store::domains::finance::fixture::context(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let scope = Scope {
            app_id: "private".into(),
            tenant_key: "t".into(),
            chat_id: "c".into(),
            actor_open_id: "alice".into(),
            group: false,
            binding_version: 0,
            identity_version: 0,
        };
        let mut d = Delivery {
            source_key: source(&scope, "message", "after"),
            destination: RouteTarget {
                wid: db.wid,
                target: Target::Workspace,
            },
            scope,
            message_id: "after".into(),
            kind: "message".into(),
            event: json!({"sender":{"tenant_key":"t","sender_type":"user","sender_id":{"open_id":"alice"}},
             "message":{"chat_type":"p2p","chat_id":"c","message_id":"after","message_type":"text","content":json!({"text":"new"}).to_string()}}),
            digest: String::new(),
        };
        d.digest = delivery_digest(&d);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.accept_feishu(None, &d, &Session).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let (message, _) = tx.feishu_next_inbound().await.unwrap().unwrap();
        assert_eq!(message.message_id, "after");
        tx.route_feishu(&message, None, None, &Session, &Local)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(
             SELECT FROM app.personal_feishu_messages m JOIN app.agent_topic_inputs i
               ON i.wid=m.wid AND i.client_id=m.client_id AND i.message_id=m.input_message_id
                AND i.conversation_id=m.conversation_id AND i.bot_id='bot'
              WHERE m.wid=$1 AND m.state='routed' AND m.message_id='after' AND m.receiver_instance=$2)
            AND (SELECT count(*)=2 FROM app.personal_feishu_messages WHERE wid=$1
               AND message_id IN ('before','shared-before') AND shared_receiver_pin IS NULL
               AND receiver_instance IS NULL AND input_message_id IS NULL AND client_id IS NULL)")
             .bind(db.wid).bind(first).fetch_one(&db.admin).await.unwrap();
        assert!(valid);
    }
}

#[test]
fn distinguish_drainable_inputs_from_final_and_never_sent_history() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("
        CREATE TABLE personal_feishu_messages(state,payload,task_id);
        INSERT INTO personal_feishu_messages VALUES('routed','old',NULL),('ignored','old',NULL),
           ('pending',NULL,NULL),('failed',NULL,NULL),('cancelled',NULL,NULL);
        CREATE TABLE personal_wecom_messages(state);
        INSERT INTO personal_wecom_messages VALUES('completed'),('failed');
        CREATE TABLE feishu_account_bindings(app_id,tenant_key,open_id,issuer,subject,enabled,version);
        CREATE TABLE feishu_group_claims(app_id,tenant_key,chat_id,actor_open_id,issuer,subject,enabled);
        INSERT INTO feishu_account_bindings VALUES('a','t','actor','issuer','subject',1,1);
        CREATE TABLE feishu_router_inbox(state,target_issuer,target_subject,binding_version,actor_open_id,
            app_id DEFAULT 'a',tenant_key DEFAULT 't',chat_id DEFAULT 'c',payload DEFAULT '{\"message\":{\"chat_type\":\"p2p\"}}');
        INSERT INTO feishu_router_inbox(state,target_issuer,target_subject,binding_version,actor_open_id)
           VALUES('bound',NULL,NULL,NULL,NULL),('pending','issuer','subject',1,'actor');").unwrap();
    assert!(inspect(&db).unwrap().is_empty());
    db.execute_batch(
        "INSERT INTO personal_feishu_messages VALUES('pending','x',NULL),
          ('retry','x',NULL),('retry',NULL,NULL);
        INSERT INTO personal_wecom_messages VALUES('processing');
        INSERT INTO feishu_router_inbox(state,target_issuer,target_subject,binding_version,actor_open_id)
            VALUES('pending','issuer','subject',NULL,'actor'),('pending','issuer','subject',2,'actor');",
    )
    .unwrap();
    assert_eq!(
        inspect(&db).unwrap(),
        [
            ("personal_feishu_messages", "state", "channel_pending", 2),
            ("personal_feishu_messages", "state", "channel_unknown", 1),
            ("personal_wecom_messages", "state", "channel_unknown", 1),
            ("feishu_router_inbox", "state", "channel_pending", 2)
        ]
    );
}

#[test]
fn follow_accepted_channel_inputs_until_consumed_or_definitely_discarded() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(r#"
       CREATE TABLE tasks(id,status,conversation_id);
       CREATE TABLE agent_topics(conversation_id,source_context);
       CREATE TABLE agent_topic_inputs(status,client_id,task_id,bot_id,conversation_id);
       CREATE TABLE conversation_inputs(id,status,task_id,bot_id,conversation_id,workspace_id,owner_user_id,client_message_id);
       CREATE TABLE runtime_input_deliveries(input_id,status,bot_id,conversation_id,workspace_id,owner_user_id);
       INSERT INTO agent_topics VALUES('c','{"channel":"wecom"}'),('chat',NULL);
       INSERT INTO tasks VALUES('other','queued','chat'),('old','succeeded','c');
       INSERT INTO agent_topic_inputs VALUES('pending','local',NULL,'bot','chat'),
            ('pending','local',NULL,'bot','c'),('pending','feishu:one',NULL,'bot','chat'),
            ('cancelled','wecom:two',NULL,'bot','c');
    "#).unwrap();
    assert_eq!(
        inspect(&db).unwrap(),
        [("agent_topic_inputs", "status", "channel_pending", 2)]
    );
    db.execute_batch("UPDATE agent_topic_inputs SET status='cancelled' WHERE conversation_id='c' OR client_id='feishu:one';
        INSERT INTO agent_topic_inputs VALUES('accepted','wecom:old','old','bot','c');
        INSERT INTO conversation_inputs VALUES('input','accepted','old','bot','c','w','u','wecom:old');
        INSERT INTO runtime_input_deliveries VALUES('input','pending','bot','c','w','u');").unwrap();
    for state in ["pending", "applied", "consumed", "discarded"] {
        db.execute("UPDATE runtime_input_deliveries SET status=?", [state])
            .unwrap();
        let found = inspect(&db).unwrap();
        if matches!(state, "pending" | "applied") {
            assert_eq!(
                found,
                [("runtime_input_deliveries", "status", "channel_pending", 1)]
            );
        } else {
            assert!(found.is_empty());
        }
    }
    db.execute_batch(
        "UPDATE tasks SET status='needs_reconciliation' WHERE id='old';
        UPDATE runtime_input_deliveries SET status='consumed';",
    )
    .unwrap();
    assert_eq!(
        inspect(&db).unwrap(),
        [("tasks", "status", "channel_active", 1)]
    );
    db.execute_batch(
        "UPDATE tasks SET status='awaiting_approval' WHERE id='old';
        UPDATE runtime_input_deliveries SET status='blocked';",
    )
    .unwrap();
    assert_eq!(
        inspect(&db).unwrap(),
        [("runtime_input_deliveries", "status", "channel_unknown", 1)]
    );
    db.execute_batch(
        "UPDATE runtime_input_deliveries SET status='consumed';
        UPDATE conversation_inputs SET client_message_id='another';",
    )
    .unwrap();
    assert_eq!(
        inspect(&db).unwrap(),
        [("agent_topic_inputs", "client_id", "channel_unknown", 1)]
    );
    db.execute_batch("UPDATE conversation_inputs SET client_message_id='wecom:old';")
        .unwrap();
    assert!(inspect(&db).unwrap().is_empty());
}

#[tokio::test]
async fn a_non_null_shared_pin_default_cannot_seal_history() {
    controlled(|db,control,_|async move {
        let (edge,system)=scopes(&db).await;
        let dir=Folder::new();
        let [_,public,primary]=memory::snapshot_with(&dir.0,db.cut,db.wid,edge,system,(None,""),populate);
        let registry=Registry::production().unwrap();
        let connect=memory::Installed{admin:db.admin.clone(),control,oid:system.1};
        db.admin.execute("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1").await.unwrap();
        execute(Action::Public,&public,&registry,&connect,|_|true).await.unwrap();
        sqlx::query("UPDATE control.authority SET phase='RUST_ACTIVE' WHERE wid=$1").bind(edge).execute(&db.admin).await.unwrap();
        // Simulate a broken target default, leaving every receipt trigger enabled.
        db.admin.execute("ALTER TABLE app.personal_feishu_messages ALTER COLUMN shared_receiver_pin SET DEFAULT 'invalid'").await.unwrap();
        assert_eq!(execute(Action::Primary,&primary,&registry,&connect,|_|true).await,Err(Error::Integrity));
        assert!(sqlx::query_scalar::<_,bool>("SELECT count(*)=2 FROM app.personal_feishu_messages WHERE wid=$1 AND shared_receiver_pin IS NOT NULL")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap());
        assert!(!sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM control.import_batch WHERE wid=$1 AND state='sealed')")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap());
    }).await;
}
