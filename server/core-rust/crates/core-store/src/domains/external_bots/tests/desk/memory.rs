//! Exercise D27 with the actual D22 queue, worker, chat and receipt path.
use super::*;
use crate::{domains::memory::MemoryOrganizer, postgres::PgRead};
use core_domain::domains::memory::{MemoryPorts, Reply, Work};
use std::sync::Mutex;

const OWNER: &str = "local-owner";
const SEED:&str="
INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'subject','local-owner','active');
INSERT INTO app.workspace_memory_settings(wid,id,enabled,organizer_bot_id,version) VALUES(app.current_wid(),1,1,'b',7);
INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES(app.current_wid(),'subject',1,0);
INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq) VALUES(app.current_wid(),'subject','local-owner',2);
INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'original','subject','local-owner','open');
INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms)
 VALUES(app.current_wid(),'evidence','subject','local-owner',1,'original','user','message','m','每周星期二整理项目清单',1);";

struct Provider {
    adapter: Adapter,
    models: Mutex<Vec<String>>,
}
impl MemoryPorts<PgRead, PgWrite> for Provider {
    fn finance<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn allowed<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn reflect<'a>(&'a self, _: &'a str, _: &'a str, _: Vec<Value>) -> Reply<'a, Value> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn submit<'a>(&'a self, tx: &'a mut PgWrite, job: &'a Work) -> Reply<'a, ()> {
        Box::pin(async move {
            if job.organizer.is_some() {
                return tx.enqueue_memory_organizer(&self.adapter, job).await;
            }
            self.models.lock().unwrap().push(job.id.clone());
            Ok(())
        })
    }
}
impl Provider {
    fn new(db: &Database) -> Self {
        Self {
            adapter: Adapter {
                strict: false,
                memory: Some(MemoryOrganizer { wid: db.wid }),
            },
            models: Mutex::default(),
        }
    }
    async fn queue<'a>(&'a self, db: &Database, key: &'a VaultKey) -> (Desk<'a>, Source) {
        let mut desk = Desk::setup(db, key).await;
        desk.svc.port = &self.adapter;
        let f = desk.job.claim(&desk.store, &call()).await.unwrap();
        db.seed(&desk.store, &desk.job, &f, SEED).await;
        let mut tx = desk.writer(&desk.job).await;
        assert!(tx.memory_schedule(OWNER, "subject", self).await.unwrap());
        let id: String = sqlx::query_scalar(
            "SELECT id FROM app.memory_work WHERE bot_id='subject' AND organizer='b'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(desk.status(&id).await, Pending);
        assert!(self.models.lock().unwrap().is_empty());
        (desk, source(&id))
    }
}

#[tokio::test]
async fn organizer_reads_only_bound_work_and_replays_the_business_receipt() {
    isolated(|db|async move{
 let key=VaultKey::from_root(&[9;32],None).unwrap();
 let p=Provider::new(&db);let (desk,src)=p.queue(&db,&key).await;
 let chat=desk.tick(true).await.unwrap();
 let page=desk.read(&chat).await.to_string();
 assert!(page.contains("每周星期二整理项目清单"));
 let mut tx=desk.writer(&desk.bot).await;
 let owner=p.adapter.memory.as_ref().unwrap();
 assert!(owner.material(&mut tx,"b",&Source{version:8,..src.clone()}).await.unwrap().is_none());
 assert!(owner.material(&mut tx,"other",&src).await.is_err());
 assert!(tx.memory_complete(OWNER,&src.id,&json!({"items":[]}),&p).await.is_err());
 assert!(tx.save_memory_settings(OWNER,&json!({"enabled":false,"version":7})).await.is_err());
 drop(tx);
 let invalid=json!({"opKey":"wrong-source","text":{"results":{"1":{"items":[
    {"title":"先写","content":"应回滚","sources":["evidence"]},
    {"title":"无效","content":"不在材料内","sources":["unrelated"]}
 ]}}}});
 assert!(desk.send(&chat,invalid).await["errors"].is_array());
 let n:i64=sqlx::query_scalar("SELECT count(*) FROM app.assistant_memories WHERE bot_id='subject'").fetch_one(&db.admin).await.unwrap();
 assert_eq!(n,0);
 let answer=json!({"opKey":"same","text":{"results":{"1":{"items":[{"title":"时间","content":"周二整理清单","sources":["evidence"]}],"extra":"never-persist-the-raw-answer"}}}});
 let ack=desk.send(&chat,answer.clone()).await;
 assert_eq!(ack["done"],true,"{ack}");
 assert_eq!(desk.send(&chat,answer).await,ack);
 assert_eq!(desk.status(&src.id).await,Accepted);
 let facts:(i64,i64,i64,bool)=sqlx::query_as("SELECT
    (SELECT count(*) FROM app.assistant_memories WHERE bot_id='subject' AND content='周二整理清单'),
    (SELECT count(*) FROM app.memory_work),(SELECT cursor_seq FROM app.assistant_memory_settings WHERE bot_id='subject'),
    EXISTS(SELECT FROM app.organizer_receipts r WHERE to_jsonb(r)::text LIKE '%never-persist%')")
    .fetch_one(&db.admin).await.unwrap();
 assert_eq!(facts,(1,0,1,false));
 assert!(p.models.lock().unwrap().is_empty());
 }).await;
}

#[tokio::test]
async fn forgotten_input_drops_the_request_and_never_reaches_the_model() {
    isolated(|db|async move{
 let key=VaultKey::from_root(&[9;32],None).unwrap();let p=Provider::new(&db);
 let (desk,src)=p.queue(&db,&key).await;let chat=desk.tick(true).await.unwrap();
 desk.change(r#"INSERT INTO app.memory_forget_rules VALUES(app.current_wid(),'rule','hash','{"messages":["evidence"]}','pending',1,NULL)"#).await;
 assert!(!desk.read(&chat).await.to_string().contains("每周星期二"));
 assert_eq!(desk.status(&src.id).await,RequestDropped);
 let mut tx=desk.writer(&desk.job).await;
 assert!(tx.memory_due(OWNER).await.unwrap().contains(&"subject".to_string()));
 assert!(tx.memory_schedule(OWNER,"subject",&p).await.unwrap());
 tx.commit().await.unwrap();
 assert!(p.models.lock().unwrap().is_empty());
 }).await;
}

#[tokio::test]
async fn organizer_switch_cancels_pending_and_resets_rest() {
    isolated(|db| async move {
        let key = VaultKey::from_root(&[9; 32], None).unwrap();
        let p = Provider::new(&db);
        let (desk, src) = p.queue(&db, &key).await;
        desk.change("UPDATE app.organizer_state SET failures=2,rest_until=9999999999999")
            .await;
        let ctx = context(db.wid, Principal::User(OWNER.into())).await;
        let mut tx = desk.writer(&ctx).await;
        tx.save_memory_settings(
            OWNER,
            &json!({"version":7,"enabled":true,"organizerBotId":"subject"}),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(desk.status(&src.id).await, RequestDropped);
        let rest: i64 = sqlx::query_scalar("SELECT rest_until FROM app.organizer_state")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(rest, 0);
        assert!(p.models.lock().unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn only_undelivered_rechecks_sources_and_enqueues_a_new_model_attempt() {
    for changed in [false, true] {
        isolated(move |db|async move{
 let key=VaultKey::from_root(&[9;32],None).unwrap();let p=Provider::new(&db);
 let (desk,src)=p.queue(&db,&key).await;
 let mut tx=desk.writer(&desk.job).await;
 tx.organizer_release("b").await.unwrap();tx.commit().await.unwrap();
 assert_eq!(desk.status(&src.id).await,TaskUndelivered);
 if changed{desk.change(r#"INSERT INTO app.memory_forget_rules VALUES(app.current_wid(),'rule','hash','{"messages":["evidence"]}','pending',1,NULL)"#).await;}
 let mut tx=desk.writer(&desk.job).await;
 let due=tx.memory_due(OWNER).await.unwrap();assert_eq!(due,["subject"]);
 tx.memory_batch(OWNER,&p,&due,&due,&Default::default()).await.unwrap();
 tx.commit().await.unwrap();
 let mut tx=desk.writer(&desk.job).await;
 assert!(!tx.memory_due(OWNER).await.unwrap().contains(&"subject".to_string()) || changed);
 let models=p.models.lock().unwrap();
 assert_eq!(models.len(),usize::from(!changed));
 assert!(!models.contains(&src.id));
 }).await;
    }
}
