//! Run with an isolated PostgreSQL URL, Node 24 and CORE_LEGACY_DEPENDENCIES
//! pointing at a checkout with dependencies. No live service or user database.
use super::*;
use crate::domains::sync_push::{ROUTES, Sync};
use axum::{body::Body, http::Request};
use std::{fs, path::PathBuf, process::Command};
use tower::ServiceExt;

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        if self.0.parent() == Some(std::env::temp_dir().as_path())
            && self
                .0
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.starts_with("nex-compose-state-"))
        {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn legacy() -> Value {
    let tmp = Temp(std::env::temp_dir().join(format!("nex-compose-state-{}", Uuid::new_v4())));
    fs::create_dir(&tmp.0).unwrap();
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(4)
        .unwrap()
        .to_owned();
    let deps = std::env::var_os("CORE_LEGACY_DEPENDENCIES")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo.clone());
    let script = include_str!("../../../../../fixtures/compose/legacy-fixture.mjs")
        .split_once("process.stdout.write('READY")
        .unwrap()
        .0;
    let capture = r#"
const actor={id:app.store.session,user_id:app.store.owner};
const bot=app.store.createBot('State fixture','');
const full=app.stateBody(actor,'full',app.origin);
const scoped=app.stateBody(actor,'workspace',app.origin,'chat',bot);
const seed={};
for(const table of ['bots','users','user_preferences','agent_inboxes','bot_policies','bot_public_profiles','agent_approval_settings']){
 seed[table]=app.store.all('SELECT * FROM '+table);
}
writeFileSync('observed.json',JSON.stringify({seed,full,scoped}),{mode:0o600,flag:'wx'});
await app.close();process.exit(0);
"#;
    let fixture = tmp.0.join("state.mjs");
    fs::write(&fixture, format!("{script}\n{capture}")).unwrap();
    let mut cmd = Command::new("node");
    cmd.current_dir(&tmp.0)
        .env_clear()
        .env("HOME", &tmp.0)
        .env("USERPROFILE", &tmp.0);
    for name in [
        "PATH",
        "SystemRoot",
        "SystemDrive",
        "COMSPEC",
        "PATHEXT",
        "TMP",
        "TEMP",
        "TZ",
    ] {
        if let Some(v) = std::env::var_os(name) {
            cmd.env(name, v);
        }
    }
    assert!(
        cmd.arg("--no-warnings")
            .arg(fixture)
            .arg(repo)
            .arg(deps)
            .arg("eb760b537ca51b04b367365663a723977ad635bc")
            .arg("compare")
            .status()
            .unwrap()
            .success()
    );
    serde_json::from_slice(&fs::read(tmp.0.join("observed.json")).unwrap()).unwrap()
}

struct Snapshot {
    ctx: WorkspaceContext,
    origin: String,
    cipher: WorkspaceCipher,
    live: Live,
}

impl http::RequestAuth for Snapshot {
    fn authorize<'a>(
        &'a self,
        _: RouteId,
        _: &'a axum::http::request::Parts,
        _: &'a Call,
    ) -> Pending<'a, WorkspaceContext> {
        Box::pin(async { Ok(self.ctx.clone()) })
    }
}
impl sync::Access for Snapshot {
    fn verify<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, sync::Client> {
        Box::pin(async {
            Ok(sync::Client {
                owner: true,
                user_id: "local-owner".into(),
                workspace_id: "personal".into(),
                device_id: None,
            })
        })
    }
}
impl sync::Projection<PgRead> for Snapshot {
    fn origin_for(&self, _: &str) -> Option<String> {
        Some(self.origin.clone())
    }
    fn deleted<'a>(&'a self, tx: &'a mut PgRead, bot: &'a str, _: &'a str) -> Pending<'a, bool> {
        Box::pin(async move {
            tx.check_selected_bot(bot).await?;
            Ok(false)
        })
    }
    fn read<'a>(
        &'a self,
        tx: &'a mut PgRead,
        s: &'a sync::Selection,
        client: &'a sync::Client,
        section: sync::Section,
    ) -> Pending<'a, Value> {
        Box::pin(read(tx, s, client, section, &self.cipher, &self.live))
    }
}

fn quoted(v: &Value) -> String {
    match v {
        Value::Null => "NULL".to_owned(),
        Value::String(s) => format!("'{}'", s.replace('\'', "''")),
        Value::Number(n) => n.to_string(),
        _ => panic!("expected scalar SQLite column"),
    }
}
fn insert(table: &str, columns: &str, row: &Value) -> String {
    let values = columns
        .split(',')
        .map(|k| quoted(row.get(k).expect("missing fixture column")))
        .collect::<Vec<_>>()
        .join(",");
    format!("INSERT INTO {table}(wid,{columns}) VALUES(app.current_wid(),{values});\n")
}

#[tokio::test]
#[ignore = "requires Node 24 and a checkout with dependencies"]
async fn full_and_scoped_state_match_the_same_legacy_sqlite_owner() {
    let sample = tokio::task::spawn_blocking(legacy).await.unwrap();
    let (send, recv) = tokio::sync::oneshot::channel();
    let owner = sample["seed"]["users"][0].clone();
    isolated(move |db| async move {
        let store = db.edge_store().await;
        let ctx = core_store::test_support::workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            &insert(
                "control.users",
                "id,display_name,status,created_at,version,nickname,email",
                &owner,
            )
            .replace("app.current_wid()", &format!("'{}'", db.wid)),
        )
        .await;
        let profile = store
            .read(&ctx)
            .await
            .unwrap()
            .identity_profile()
            .await
            .unwrap();
        send.send(json!(profile)).unwrap();
    })
    .await;
    let profile = recv.await.unwrap();
    isolated(move |db|async move{
        let store=db.store().await;
        let ctx=context(db.wid,Principal::User("local-owner".into())).await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        let seed=&sample["seed"];
        let head=&sample["full"]["sync"];
        let core=head["coreId"].as_str().unwrap().to_owned();
        let mut sql=format!("INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),{});",quoted(&head["bootId"]));
        sql+=&insert("app.users","id,status",&seed["users"][0]);
        sql+=LOGIN;
        for (table,columns) in [
            ("user_preferences","key,value_json,version,updated_at"),
            ("bots","id,workspace_id,owner_user_id,name,instructions,status,created_at,version,memory_epoch"),
            ("bot_policies","bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version"),
            ("bot_public_profiles","bot_id,workspace_id,owner_user_id,expertise_json"),
            ("agent_approval_settings","bot_id,mode,version")
        ] {
            for row in seed[table].as_array().unwrap(){sql+=&insert(&format!("app.{table}"),columns,row);}
        }
        let mut inbox=seed["agent_inboxes"][0].clone();
        inbox["owner_id"]=inbox["owner_user_id"].clone();
        sql+=&insert("app.inbox","bot_id,owner_id,workspace_id,read_seq,next_seq",&inbox);
        db.seed(&store,&ctx,&fence,&sql).await;
        // The fixture's deferred state trigger fires at commit. Install the
        // old watermark only after that event has been fully published.
        let watermark=format!("UPDATE app.sync_head SET cursor_value={},revision={},privacy_epoch={} WHERE wid=app.current_wid()",
            quoted(&head["cursor"]),quoted(&head["revision"]),quoted(&head["privacyEpoch"]));
        db.seed(&store,&ctx,&fence,&watermark).await;
        let reader=Arc::new(Snapshot{ctx,origin:sample["full"]["address"].as_str().unwrap().into(),
            cipher:WorkspaceCipher::from_workspace_key(&[17;32]).unwrap(),
            live:Live{gateway:Weak::new(),workspace:core.clone(),connectors:None,vault:Arc::new(VaultKey::from_root(&[17;32],None).unwrap())}});
        let sync=Sync{workspace_core_id:core.clone(),access:reader.clone(),projection:reader.clone(),streams:Default::default(),push:None};
        let app=http::AppState::new(Default::default(),http::Config{core_id:core.into(),now:std::time::SystemTime::now},store,reader).with_service(sync);
        let router=http::router(&[ROUTES],app);
        let bot=seed["bots"][0]["id"].as_str().unwrap();
        let mut different=std::collections::BTreeSet::new();
        for (which,url) in [("full","/api/state".into()),("scoped",format!("/api/state?view=workspace&page=chat&bot={bot}"))]{
            let resp=router.clone().oneshot(Request::get(url).header("host","fixture.test").body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(resp.status(),200,"{which}");
            let mut body:Value=serde_json::from_slice(&axum::body::to_bytes(resp.into_body(),2<<20).await.unwrap()).unwrap();
            assert!(body.get("userProfile").is_none());
            body["userProfile"]=profile.clone();
            let mut old=sample[which].clone();
            assert_eq!(body["dataDir"],"");
            old["dataDir"]=json!("");
            assert!(body["sync"]["at"].is_i64()&&old["sync"]["at"].is_i64());
            old["sync"]["at"]=body["sync"]["at"].clone();
            for key in old.as_object().unwrap().keys().chain(body.as_object().unwrap().keys()){
                if body.get(key)!=old.get(key){
                    different.insert(format!("{which}.{key}"));
                    eprintln!("D03 {which}.{key}: actual {:?}, expected {:?}",body.get(key),old.get(key));
                }
            }
            eprintln!("D03 {which}: {} fields compared",old.as_object().unwrap().len());
        }
        assert!(different.is_empty(),"mismatched fields: {different:?}");
    }).await;
}
