use super::*;
use crate::import::{Plan, Snapshot};
use core_store::{Store, postgres::fixture::isolated, test_support::workspace};
use rusqlite::Connection;
use std::path::PathBuf;
use uuid::Uuid;

struct Copy(PathBuf);
impl Copy {
    fn create(sql: &str) -> Self {
        let path = std::env::temp_dir().join(format!("chat-test-{}.db", Uuid::new_v4()));
        Connection::open(&path).unwrap().execute_batch(sql).unwrap();
        Self(path)
    }
}
impl Drop for Copy {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[tokio::test]
async fn import_and_resume_conversation_without_reordering_or_duplicate_events() {
    isolated(|db|async move{
        let main=Copy::create(include_str!("../../../../../fixtures/D07/chat.sql"));
        let runtime=Copy::create("CREATE TABLE projections(id TEXT PRIMARY KEY,entries TEXT);
           CREATE TABLE projection_entries(runtime_id TEXT,seq INTEGER,entry_id TEXT,json TEXT,PRIMARY KEY(runtime_id,seq));");
        const ROOTS:&[Mapping]=&[
            Mapping::copy("users","app.users",&["id"],&[Column::new("id",Kind::Text),Column::new("status",Kind::Text)]),
            // Match D06's rowid mapping so sealing can restore the bots sequence.
            Mapping::copy("bots","app.bots",&["id"],&[
                Column::new("id",Kind::Text),Column::new("workspace_id",Kind::Text),Column::new("owner_user_id",Kind::Text),
                Column::new("status",Kind::Text),Column::legacy_seq(),
            ]),
            Mapping::copy("runtime_sessions", "app.runtime_sessions", &["id"], &[
    Column::new("id", Kind::Text),
    Column::new("workspace_id", Kind::Text),
    Column::new("owner_user_id", Kind::Text),
    Column::new("conversation_id", Kind::Text),
    Column::new("bot_id", Kind::Text),
    Column::new("storage_key", Kind::Text),
    Column::new("sdk_version", Kind::Text),
    Column::new("format_version", Kind::Text),
    Column::new("status", Kind::Text),
    Column::new("created_at", Kind::Integer),
    Column::new("version", Kind::Integer),
    Column::legacy_seq(),
]),
        ];
        let tables=[ROOTS,TABLES].concat();
        let files=[Snapshot{path:&main.0,tables:&tables},Snapshot{path:&runtime.0,tables:sessions::PROJECTIONS}];
        db.phase("IMPORTING").await;
        let mut plan=Plan{wid:db.wid,version:"test-d07",chunk_size:2,secrets:None,seal:false};
        let first=plan.run(&db.import,&files,|_|true).await.unwrap();
        assert_eq!(first.sessions.as_ref().unwrap().events,4);
        let second=plan.run(&db.import,&files,|_|true).await.unwrap();
        assert_eq!(second.batch,first.batch);
        assert_eq!(second.sessions.unwrap().events,4);
        plan.seal=true;
        let replay=plan.run(&db.import,&files,|_|true).await.unwrap();
        assert_eq!(replay.inserted,0);
        let ids:Vec<String>=sqlx::query_scalar("SELECT event_id FROM app.session_event ORDER BY seq").fetch_all(&db.admin).await.unwrap();
        assert_eq!(ids,["root:r","x","z","a"]);
        let positions:Vec<i64>=sqlx::query_scalar("SELECT legacy_seq FROM app.agent_topic_inputs ORDER BY legacy_seq")
            .fetch_all(&db.admin).await.unwrap();
        assert_eq!(positions,[91,104]);
        db.phase("RUST_ACTIVE").await;
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&core_store::postgres::fixture::call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"
          INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid()) ON CONFLICT DO NOTHING;
          SELECT bot_id FROM app.inbox WHERE bot_id='b' FOR UPDATE;
          INSERT INTO app.agent_topic_inputs(wid,bot_id,client_id,request_hash,conversation_id,message_id,content,session_id,status)
            VALUES(app.current_wid(),'b','after-import','next','c','a','排队','s','pending')").await;
        let allocated:i64=sqlx::query_scalar("SELECT legacy_seq FROM app.agent_topic_inputs WHERE client_id='after-import'")
            .fetch_one(&db.admin).await.unwrap();
        assert!(allocated>104);
        let registered:i64=sqlx::query_scalar("SELECT count(control.check_legacy_seq(name::regclass,'legacy_seq')) FROM unnest(ARRAY[
            'app.message','app.agent_topic_inputs','app.conversations','app.transcript','app.runtime_sessions','app.tasks',
            'app.tool_calls','app.model_invocations','app.audit_records','app.maintenance_runs']) names(name)").fetch_one(&db.admin).await.unwrap();
        assert_eq!(registered,10);
        let mut read=store.read(&ctx).await.unwrap();
        let result=read.transcript("c").await.unwrap();
        assert_eq!(result["messages"][0]["id"],"z");
        for needle in ["中","中文","汉字","汉字_%abc","%","_","ABC","不存在"]{
            let sqlite=Connection::open(&main.0).unwrap();
            let escaped=needle.replace('\\',"\\\\").replace('%',"\\%").replace('_',"\\_");
            let old:Vec<String>=sqlite.prepare("SELECT id FROM agent_messages WHERE content LIKE ? ESCAPE '\\' ORDER BY seq DESC LIMIT 10").unwrap()
                .query_map([format!("%{escaped}%")],|r|r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
            let new:Vec<String>=sqlx::query_scalar("SELECT id FROM app.chat_inbox WHERE strpos(translate(content,'ABCDEFGHIJKLMNOPQRSTUVWXYZ','abcdefghijklmnopqrstuvwxyz'),$1)>0 ORDER BY seq DESC LIMIT 10")
              .bind(needle.to_ascii_lowercase()).fetch_all(&db.admin).await.unwrap();
            assert_eq!(new,old,"{needle}");
        }
    }).await;
}
