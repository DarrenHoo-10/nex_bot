use super::*;
use crate::{
    Store, WriteTx,
    domains::{
        external_bots::Services,
        memory::tests::{
            Inbox,
            organizer_flow::{Gate, context, setup, writer},
        },
    },
    postgres::{
        PgStore,
        fixture::{Database, isolated},
    },
};
use core_domain::{
    access::WorkspaceContext,
    domains::{
        external_bots::{
            Bot, Created, Device, Directory, DmMessage, ExternalReader, Lifecycle, Mail,
            MailReader, Op, Publish, Published, Resource, Response, ReturnMail, Started, Unread,
            mcp::Request,
        },
        vault::VaultKey,
    },
};

struct Muse(MemorySource);
impl Runtime<PgWrite> for Muse {
    fn organizer(&self, domain: Domain) -> Option<&dyn Sources<PgWrite>> {
        (domain == Domain::Memory).then_some(&self.0)
    }
    fn directory<'a>(&'a self, _: &'a mut PgWrite, _: Directory<'a>) -> Reply<'a, ()> {
        unreachable!()
    }
    fn lifecycle<'a>(&'a self, _: &'a mut PgWrite, _: Lifecycle<'a>) -> Reply<'a, Option<Created>> {
        unreachable!()
    }
    fn machine<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
    ) -> Reply<'a, Option<(String, String)>> {
        unreachable!()
    }
}
impl MailReader<PgWrite> for Muse {
    fn unread<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: i64) -> Reply<'a, Unread> {
        Box::pin(async { Ok(Unread { count: 0, seq: 0 }) })
    }
}
impl Mail<PgWrite> for Muse {
    fn read<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: i64,
        _: i64,
    ) -> Reply<'a, Vec<DmMessage>> {
        unreachable!()
    }
    fn visible<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
    ) -> Reply<'a, Option<String>> {
        unreachable!()
    }
    fn intervening<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: i64) -> Reply<'a, bool> {
        unreachable!()
    }
    fn published<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
    ) -> Reply<'a, Option<Published>> {
        unreachable!()
    }
    fn attachment_name<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Reply<'a, Option<String>> {
        unreachable!()
    }
    fn publish<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: Publish<'a>,
    ) -> Reply<'a, Published> {
        unreachable!()
    }
    fn return_mail<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: ReturnMail<'a>,
    ) -> Reply<'a, bool> {
        unreachable!()
    }
    fn start_mail<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Reply<'a, Started> {
        unreachable!()
    }
}
impl ExternalReader<PgWrite> for Muse {
    fn group_workers<'a>(&'a self, _: &'a mut PgWrite, _: &'a [String]) -> Reply<'a, Vec<String>> {
        unreachable!()
    }
    fn device<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Reply<'a, Option<Device>> {
        unreachable!()
    }
    fn resource<'a>(&'a self, _: &'a mut PgWrite, _: Resource<'a>) -> Reply<'a, Response> {
        unreachable!()
    }
    fn result<'a>(&'a self, _: &'a mut PgWrite, _: &'a Bot, _: &'a str) -> Reply<'a, Response> {
        unreachable!()
    }
}

struct Fixture {
    store: PgStore,
    owner: WorkspaceContext,
    actor: WorkspaceContext,
    job: WorkspaceContext,
    runtime: Arc<Muse>,
    ports: Organized,
    key: VaultKey,
}
impl Fixture {
    async fn new(db: &Database) -> Self {
        let (store, owner) = setup(db).await;
        let access = Arc::new(Gate::default());
        let runtime = Arc::new(Muse(MemorySource {
            access: access.clone(),
        }));
        let ports = Organized {
            model: Arc::new(Inbox),
            queue: Arc::new(Queue {
                access,
                runtime: runtime.clone(),
            }),
        };
        let actor = context(db.wid, Principal::ExternalBot("b".into())).await;
        let job = context(db.wid, Principal::Job("external.organizer".into())).await;
        let key = VaultKey::from_root(&[8; 32], None).unwrap();
        let mut tx = writer(&store, &owner).await;
        tx.lock_workflow().await.unwrap();
        sqlx::query("INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,checkin_every_minutes,last_seen_at,created_at,updated_at)
            VALUES(app.current_wid(),'b','muse',$1,2,$2,0,0) ON CONFLICT(wid,bot_id) DO UPDATE SET token_hash=$1,checkin_every_minutes=2,last_seen_at=$2").bind(hash("fixture")).bind(now()).execute(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();
        Self {
            store,
            owner,
            actor,
            job,
            runtime,
            ports,
            key,
        }
    }
    fn services(&self) -> Services<'_> {
        Services {
            port: self.runtime.as_ref(),
            key: &self.key,
            origin: "https://test.example",
            groups: None,
        }
    }
    async fn schedule(&self) -> Source {
        let mut tx = writer(&self.store, &self.owner).await;
        assert!(tx.memory_schedule(OWNER, "a", &self.ports).await.unwrap());
        let row = tx.organizer_work("a").await.unwrap().unwrap();
        let item = source(string(&row, "id"), 7);
        assert_eq!(
            tx.organizer_receipt(&item).await.unwrap(),
            Some(Receipt::Pending)
        );
        tx.commit().await.unwrap();
        item
    }
    async fn open(&self) -> String {
        let mut tx = writer(&self.store, &self.job).await;
        tx.lock_workflow().await.unwrap();
        sqlx::query("UPDATE app.organizer_state SET gather_at=0")
            .execute(tx.connection())
            .await
            .unwrap();
        tx.organizer_tick(&self.services()).await.unwrap();
        let chat = sqlx::query_scalar(
            "SELECT 'task:'||id FROM app.organizer_tasks WHERE outcome IS NULL AND bot_id='b'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        tx.commit().await.unwrap();
        chat
    }
    async fn request(&self, chat: &str, op: Op, data: Value) -> Value {
        let mut tx = writer(&self.store, &self.actor).await;
        let req = Request {
            op,
            object: chat.into(),
            data,
            sub: String::new(),
        };
        let result = tx
            .external_api(&self.services(), &hash("fixture"), &req)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let Response::Json(v) = result else {
            panic!("expected JSON")
        };
        v
    }
    async fn status(&self, item: &Source) -> Receipt {
        self.store
            .read(&self.owner)
            .await
            .unwrap()
            .organizer_receipt(item)
            .await
            .unwrap()
            .unwrap()
    }
}

#[tokio::test]
async fn muse_read_validation_savepoint_and_exactly_once_answer() {
    isolated(|db|async move{
        let t=Fixture::new(&db).await;
        let item=t.schedule().await;
        let chat=t.open().await;
        let page=t.request(&chat,Op::ReadChat,Value::Null).await;
        assert!(page.to_string().contains("周报"));
        let mut tx=writer(&t.store,&t.actor).await;
        let wrong=Source{domain:Domain::Library,..item.clone()};
        let src=t.runtime.organizer(Domain::Memory).unwrap();
        assert!(src.material(&mut tx,"b",&wrong).await.unwrap().is_none());
        assert!(matches!(src.apply(&mut tx,"b",&wrong,&json!({})).await.unwrap(),Check::Dropped));
        assert!(matches!(tx.save_memory_settings(OWNER,&json!({"enabled":false})).await,Err(CoreError::Forbidden)));
        tx.commit().await.unwrap();
        let bad=json!({"1":{"items":[{"title":"中途","content":"应回滚","sources":["msg"]},{"title":"越界","content":"失败","sources":["foreign"]}]}});
        let rejected=t.request(&chat,Op::SendChat,bad).await;
        assert_eq!(rejected["done"],false);
        assert_eq!(t.status(&item).await,Receipt::Pending);
        let answer=json!({"opKey":"once","text":{"1":{"unused":"discard-raw-answer","items":[{"title":"计划","content":"整理周报","sources":["msg"]}]}}});
        let ack=t.request(&chat,Op::SendChat,answer.clone()).await;
        assert_eq!(ack["done"],true);
        assert_eq!(t.request(&chat,Op::SendChat,answer).await,ack);
        assert_eq!(t.status(&item).await,Receipt::Accepted);
        let mut tx=t.store.read(&t.owner).await.unwrap();
        let counts:(i64,i64,i64,i64)=sqlx::query_as("SELECT
            (SELECT count(*) FROM app.memory_work),
            (SELECT count(*) FROM app.assistant_memories WHERE content='应回滚'),
            (SELECT count(*) FROM app.assistant_memories WHERE content='整理周报'),
            (SELECT cursor_seq FROM app.assistant_memory_settings WHERE bot_id='a')")
            .fetch_one(tx.connection()).await.unwrap();
        assert_eq!(counts,(0,0,1,1));
        for table in ["organizer_requests","organizer_receipts","organizer_tasks","assistant_memories","memory_changes"]{
            let data:String=sqlx::query_scalar(&format!("SELECT coalesce(jsonb_agg(r)::text,'') FROM app.{table} r")).fetch_one(tx.connection()).await.unwrap();
            assert!(!data.contains("discard-raw-answer"));
        }
    }).await
}
#[tokio::test]
async fn pending_forget_drops_material_and_never_submits_it_to_the_model() {
    isolated(|db| async move {
        let t = Fixture::new(&db).await;
        let item = t.schedule().await;
        let chat = t.open().await;
        let mut tx = writer(&t.store, &t.owner).await;
        tx.queue_forget(
            &JournalEntry {
                id: "pending".into(),
                plan: ForgetPlan {
                    messages: vec!["msg".into()],
                    ..Default::default()
                },
            },
            None,
            Some(&crate::domains::memory::tests::FixtureCleanup),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let page = t.request(&chat, Op::ReadChat, Value::Null).await;
        assert!(!page.to_string().contains("周报"));
        assert_eq!(t.status(&item).await, Receipt::RequestDropped);
        let mut tx = writer(&t.store, &t.owner).await;
        tx.memory_schedule(OWNER, "a", &t.ports).await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM app.memory_work")
            .fetch_one(tx.connection())
            .await
            .unwrap();
        assert_eq!(count, 0);
    })
    .await
}
#[tokio::test]
async fn changing_or_disabling_the_organizer_cancels_work_and_rest() {
    isolated(|db| async move {
        let t = Fixture::new(&db).await;
        for enabled in [true, false] {
            let item = t.schedule().await;
            let mut tx = writer(&t.store, &t.owner).await;
            tx.lock_workflow().await.unwrap();
            sqlx::query("UPDATE app.organizer_state SET failures=1,rest_until=9007199254740991")
                .execute(tx.connection())
                .await
                .unwrap();
            let value = if enabled {
                assert!(tx.save_memory_settings_with_organizer(OWNER,&json!({"version":7,"enabled":true,"organizerBotId":"a"}), t.ports.organizer()).await.is_err());
                sqlx::query("INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'alternate','local-owner','active')").execute(tx.connection()).await.unwrap();
                sqlx::query("INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at) VALUES(app.current_wid(),'alternate','muse',repeat('a',64),1,1)").execute(tx.connection()).await.unwrap();
                json!({"version":7,"enabled":true,"organizerBotId":"alternate"})
            } else {
                json!({"version":7,"enabled":false})
            };
            tx.save_memory_settings_with_organizer(OWNER, &value, t.ports.organizer())
                .await
                .unwrap();
            assert_eq!(
                tx.organizer_receipt(&item).await.unwrap(),
                Some(Receipt::RequestDropped)
            );
            let rest: i64 = sqlx::query_scalar("SELECT rest_until FROM app.organizer_state")
                .fetch_one(tx.connection())
                .await
                .unwrap();
            assert_eq!(rest, 0);
            if enabled {
                sqlx::query(
                    "UPDATE app.workspace_memory_settings SET organizer_bot_id='b',version=7",
                )
                .execute(tx.connection())
                .await
                .unwrap();
            }
            tx.commit().await.unwrap();
        }
    })
    .await
}
#[tokio::test]
async fn skipped_item_is_rechecked_before_a_new_model_attempt() {
    isolated(|db| async move {
        let t = Fixture::new(&db).await;
        let item = t.schedule().await;
        let chat = t.open().await;
        t.request(&chat, Op::SendChat, json!({"skip":[1]})).await;
        assert_eq!(t.status(&item).await, Receipt::TaskUndelivered);
        let mut tx = writer(&t.store, &t.owner).await;
        let due = tx.memory_due(OWNER).await.unwrap();
        assert!(due.iter().any(|b| b == "a"));
        assert_eq!(
            tx.memory_batch(OWNER, &t.ports, &due, &["a".into()], &Default::default())
                .await
                .unwrap(),
            1
        );
        let key: String =
            sqlx::query_scalar("SELECT id FROM app.memory_work WHERE organizer IS NULL")
                .fetch_one(tx.connection())
                .await
                .unwrap();
        assert_ne!(key, item.id);
        assert!(
            !tx.memory_complete(OWNER, &item.id, &json!({"items":[]}), &t.ports)
                .await
                .unwrap()
        );
        assert!(
            tx.memory_complete(OWNER, &key, &json!({"items":[]}), &t.ports)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
    })
    .await
}

#[tokio::test]
async fn current_matches_material_digest_and_rejects_stale_sources() {
    isolated(|db| async move {
        let t = Fixture::new(&db).await;
        let item = t.schedule().await;
        let src = t.runtime.organizer(Domain::Memory).unwrap();
        let mut tx = writer(&t.store, &t.job).await;
        let digest = src
            .material(&mut tx, "b", &item)
            .await
            .unwrap()
            .unwrap()
            .digest();
        assert!(src.current(&mut tx, "b", &item, &digest).await.unwrap());
        assert!(!src.current(&mut tx, "b", &item, "different").await.unwrap());
        assert!(
            !src.current(
                &mut tx,
                "b",
                &Source {
                    domain: Domain::Library,
                    ..item.clone()
                },
                &digest
            )
            .await
            .unwrap()
        );
        tx.commit().await.unwrap();
        let mut tx = writer(&t.store, &t.owner).await;
        tx.lock_workflow().await.unwrap();
        sqlx::query("UPDATE app.assistant_memory_settings SET cursor_seq=1 WHERE bot_id='a'")
            .execute(tx.connection())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = writer(&t.store, &t.actor).await;
        assert!(!src.current(&mut tx, "b", &item, &digest).await.unwrap());
        assert!(src.material(&mut tx, "b", &item).await.unwrap().is_none());
    })
    .await;
}

#[tokio::test]
async fn dedupe_binding_accepts_cross_bot_user_leaves_only() {
    isolated(|db|async move{
        let (store,owner)=setup(&db).await;
        let mut tx=writer(&store,&owner).await;
        tx.lock_workflow().await.unwrap();
        sqlx::query("UPDATE app.assistant_memories SET bot_id='b' WHERE id='t'").execute(tx.connection()).await.unwrap();
        sqlx::query("UPDATE app.assistant_topics SET bot_id='b',maintainer='a' WHERE topic_id='t'").execute(tx.connection()).await.unwrap();
        sqlx::query("INSERT INTO app.memory_work(wid,id,bot_id,kind,source_ids,source_hash,config_version,last_seq,created_at,organizer)
            VALUES(app.current_wid(),'fold','a','dedupe-v1',ARRAY['parent','t'],'input',7,0,1,'b')").execute(tx.connection()).await.unwrap();
        let item=source("fold",7);
        assert!(binding(&mut tx,"b",&item,"hash").await.unwrap().is_some());
        sqlx::query("UPDATE app.assistant_topics SET owner='bot' WHERE topic_id='t'").execute(tx.connection()).await.unwrap();
        assert!(binding(&mut tx,"b",&item,"hash").await.unwrap().is_none());
    }).await
}
