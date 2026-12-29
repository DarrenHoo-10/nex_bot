use super::directory::*;
use super::*;
use crate::import::{Plan, Secrets};
use core_domain::domains::identity::{Key, sha};
use core_domain::domains::identity::{Vault, hash};
use core_store::postgres::fixture::isolated;
use uuid::Uuid;

#[tokio::test]
async fn workspace_plan_imports_scoped_session_projections_without_credentials() {
    use crate::import::Snapshot;
    use core_store::Store;
    const DATA: &str = "
        CREATE TABLE users(id TEXT PRIMARY KEY,display_name TEXT,status TEXT,
            created_at INTEGER,version INTEGER,nickname TEXT,email TEXT);
        CREATE TABLE memberships(workspace_id TEXT,user_id TEXT,status TEXT,created_at INTEGER,
            version INTEGER,PRIMARY KEY(workspace_id,user_id));
        CREATE TABLE user_sessions(id TEXT PRIMARY KEY,workspace_id TEXT,user_id TEXT,
            token_hash TEXT,protocol TEXT,external_identity_id TEXT,upstream_session_ref TEXT,
            revocation_mode TEXT,status_checked_at INTEGER,created_at INTEGER,expires_at INTEGER,
            revoked_at INTEGER,version INTEGER);
        CREATE TABLE client_sessions(session_id TEXT PRIMARY KEY,name TEXT,last_seen_at INTEGER,
            client_instance_hash TEXT);
        INSERT INTO users VALUES('local-owner','owner','active',1,3,NULL,NULL);
        INSERT INTO memberships VALUES('personal','local-owner','active',1,1);
        INSERT INTO user_sessions VALUES
          ('live','personal','local-owner','private','native-v1','ext','ref','native_status',1,1,4102444800000,NULL,9),
          ('revoked','personal','local-owner','other','native-v1','ext','ref','native_status',1,1,4102444800000,2,3);
        INSERT INTO client_sessions VALUES('live','desktop',1,'machine');";
    isolated(|db| async move {
        let path=std::env::temp_dir().join(format!("workspace-{}.sqlite",Uuid::new_v4()));
        rusqlite::Connection::open(&path).unwrap().execute_batch(DATA).unwrap();
        let plan=Plan{wid:db.wid,version:"D02-W",chunk_size:1,secrets:None,seal:true};
        db.phase("IMPORTING").await;
        let snapshot=Snapshot{path:&path,tables:WORKSPACE};
        let report=plan.run(&db.import,&[snapshot],|_|true).await;
        std::fs::remove_file(path).unwrap();
        let report=report.unwrap();
        assert!(report.sealed);
        assert_eq!(report.checked,5);
        db.phase("RUST_ACTIVE").await;
        let store=db.store().await;
        store.activate().await.unwrap();
        let ctx=core_store::test_support::workspace(db.wid,1).0;
        let mut tx=store.read(&ctx).await.unwrap();
        assert!(tx.check_projection("live",9,false).await.unwrap());
        assert!(!tx.check_projection("live",8,false).await.unwrap());
        assert!(!tx.check_projection("revoked",3,false).await.unwrap());
        let client:(String,String)=sqlx::query_as(
            "SELECT name,client_instance_hash FROM app.client_sessions WHERE wid=$1 AND session_id='live'")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        assert_eq!(client,("desktop".into(),"machine".into()));
        let leaked:bool=sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.user_sessions s WHERE to_jsonb(s) ?| ARRAY['token_hash','upstream_session_ref'])")
            .fetch_one(&db.admin).await.unwrap();
        assert!(!leaked);
    }).await
}

mod images;
use images::{expected_resources, file_id, verify_directory};

#[tokio::test]
async fn frozen_sessions_are_not_reissued_or_trimmed() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let path = std::env::temp_dir().join(format!("d02-{}.sqlite", Uuid::new_v4()));
        let vault = Vault::new(&[7; 32], None).unwrap();
        let upstream = core_wire::domains::identity::Upstream {
            cookie: format!("nexbot_{}", "3".repeat(64)),
            csrf: "csrf".into(),
            subject: "account-0".into(),
            display_name: "fixture".into(),
            expires_at: 4102444800000,
            email: None,
            is_internal: false,
        };
        let cipher = vault.seal(&upstream).unwrap();
        {
            let source = rusqlite::Connection::open(&path).unwrap();
            source.execute_batch("CREATE TABLE users(id TEXT,display_name TEXT,status TEXT,created_at INTEGER,version INTEGER,nickname TEXT,email TEXT,PRIMARY KEY(id));
CREATE TABLE workspaces(id TEXT,core_id TEXT,singleton INTEGER,owner_user_id TEXT,name TEXT,status TEXT,created_at INTEGER,version INTEGER,PRIMARY KEY(id));
CREATE TABLE memberships(workspace_id TEXT,user_id TEXT,status TEXT,created_at INTEGER,version INTEGER,PRIMARY KEY(workspace_id,user_id));
CREATE TABLE external_identities(id TEXT,user_id TEXT,protocol TEXT,issuer TEXT,subject TEXT,status TEXT,created_at INTEGER,revoked_at INTEGER,PRIMARY KEY(id));
CREATE TABLE secrets(id TEXT,ciphertext TEXT,PRIMARY KEY(id));
CREATE TABLE user_sessions(id TEXT,workspace_id TEXT,user_id TEXT,token_hash TEXT,protocol TEXT,external_identity_id TEXT,upstream_session_ref TEXT,revocation_mode TEXT,status_checked_at INTEGER,created_at INTEGER,expires_at INTEGER,revoked_at INTEGER,version INTEGER,PRIMARY KEY(id));
CREATE TABLE client_sessions(session_id TEXT,name TEXT,last_seen_at INTEGER,client_instance_hash TEXT,PRIMARY KEY(session_id));
CREATE TABLE client_invites(id TEXT,token_hash TEXT,name TEXT,expires_at INTEGER,consumed_at INTEGER,created_at INTEGER,PRIMARY KEY(id));
CREATE TABLE identity_provider(id INTEGER,type TEXT,base_url TEXT,display_name TEXT,external_identity_id TEXT,connected INTEGER,version INTEGER,PRIMARY KEY(id));
CREATE TABLE identity_revocations(session_id TEXT,secret_ref TEXT,attempts INTEGER,next_attempt_at INTEGER,expires_at INTEGER,PRIMARY KEY(session_id));
CREATE TABLE login_transactions(id TEXT,provider_id TEXT,protocol TEXT,client_binding_hash TEXT,nonce_hash TEXT,status TEXT,state_hash TEXT,secret_ref TEXT,challenge_json TEXT,attempts INTEGER,created_at INTEGER,expires_at INTEGER,consumed_at INTEGER,version INTEGER,PRIMARY KEY(id));
CREATE TABLE user_nickname_changes(id TEXT,user_id TEXT,nickname TEXT,changed_at INTEGER,PRIMARY KEY(id));
CREATE TABLE account_flags(key TEXT,value TEXT,updated_at INTEGER,PRIMARY KEY(key));
CREATE TABLE user_preferences(key TEXT PRIMARY KEY,value_json TEXT,version INTEGER,updated_at INTEGER);
INSERT INTO user_preferences VALUES('user.nickname.onboarding','{\"pending\":true,\"suggestedNickname\":\"Demo\"}',3,501),('other','{}',1,502);
CREATE TABLE deleted_subjects(issuer TEXT,subject TEXT,deleted_at INTEGER,PRIMARY KEY(issuer,subject));
 INSERT INTO users VALUES('local-owner','owner','active',1,3,NULL,NULL);
 INSERT INTO workspaces VALUES('personal','old-core',1,'local-owner','test','active',1,1);
 INSERT INTO memberships VALUES('personal','local-owner','active',1,1);
 INSERT INTO external_identities VALUES('ext','local-owner','native-v1','issuer','subject','active',1,NULL);
 INSERT INTO identity_provider VALUES(1,'nex-user','issuer','Test','ext',1,1);").unwrap();
            // The importer authenticates every ciphertext before applying the identity filter.
            source
                .execute(
                    "INSERT INTO secrets VALUES('unrelated',?1)",
                    [vault.seal(&"unrelated fixture secret").unwrap()],
                )
                .unwrap();
            for i in 0..38 {
                let id = format!("s{i}");
                let key = format!("identity-session:{id}");
                source
                    .execute("INSERT INTO secrets VALUES(?1,?2)", [&key, &cipher])
                    .unwrap();
                source.execute("INSERT INTO user_sessions VALUES(?1,'personal','local-owner',?2,'native-v1','ext',?3,'native_status',5,2,4102444800000,NULL,9)",
 [&id,&hash(&format!("synthetic-{i}")),&key]).unwrap();
                if i < 10 {
                    source
                        .execute(
                            "INSERT INTO client_sessions VALUES(?1,'client',9,NULL)",
                            [id],
                        )
                        .unwrap();
                }
            }
        }
        let out = path.with_extension("stage");
        std::fs::create_dir(&out).unwrap();
        let at = core_domain::domains::identity::now();
        let mut paths = Vec::new();
        let mut ids = Vec::new();
        let mut keys = Vec::new();
        for i in 0..=12 {
            let id = Uuid::new_v4();
            let key = hash(&format!(r#"["issuer","account-{i}"]"#));
            sqlx::query("INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id) VALUES($1,$2,'personal','public')").bind(id).bind(&key).execute(&db.admin).await.unwrap();
            let file = out.join(format!("snapshot-{i}"));
            std::fs::copy(&path, &file).unwrap();
            let source = rusqlite::Connection::open(&file).unwrap();
            source.execute_batch("CREATE TABLE devices(id TEXT PRIMARY KEY,status TEXT,version INTEGER,workspace_id TEXT,owner_user_id TEXT,platform TEXT,session_id TEXT,revoked_at INTEGER,machine_id TEXT);
            CREATE TABLE cli_agent_images(id TEXT PRIMARY KEY,device_id TEXT NOT NULL,published INTEGER NOT NULL,created_at INTEGER NOT NULL);
            CREATE TABLE cli_history_images(id TEXT PRIMARY KEY,file_id TEXT);
            CREATE TABLE device_credentials(device_id TEXT PRIMARY KEY,status TEXT,access_expires_at INTEGER,access_hash TEXT,generation INTEGER,issued_at INTEGER);
            CREATE TABLE bots(id TEXT PRIMARY KEY,status TEXT);
            CREATE TABLE external_bots(bot_id TEXT PRIMARY KEY,token_hash TEXT,signal_key_hash TEXT);
            CREATE TABLE personal_connector_monitors(id TEXT PRIMARY KEY,enabled INTEGER NOT NULL);
            INSERT INTO personal_connector_monitors VALUES('disabled',0);
            CREATE TABLE external_bot_pairing_codes(code_hash TEXT PRIMARY KEY,status TEXT,expires_at INTEGER);
            INSERT INTO devices VALUES('dev','bound',9,'personal','local-owner','linux',NULL,NULL,NULL),('dead','revoked',9,'personal','local-owner','linux',NULL,9,NULL);
            INSERT INTO bots VALUES('bot','active');
            INSERT INTO login_transactions(id,status,expires_at) VALUES('expired','pending',1),('missing','pending',4102444800000);
            INSERT INTO login_transactions(id,status,expires_at,secret_ref) VALUES('dangling','pending',4102444800000,'identity-login:none'),('empty','pending',4102444800000,'identity-login:empty');
            INSERT INTO secrets VALUES('identity-login:empty','');").unwrap();
            // Each isolated account uses the same device ID. Neither an
            // unpublished row nor a history alias owns a public route.
            source
                .execute(
                    "INSERT INTO cli_agent_images VALUES(?1,'dev',1,1),(?2,'dev',0,2)",
                    [file_id(i), file_id(i + 100)],
                )
                .unwrap();
            source
                .execute(
                    "INSERT INTO cli_history_images VALUES(?1,NULL),(?2,?3)",
                    [file_id(i + 200), file_id(i + 300), file_id(i)],
                )
                .unwrap();
            source
                .execute(
                    "UPDATE external_identities SET subject=?",
                    [format!("account-{i}")],
                )
                .unwrap();
            source
                .execute(
                    "INSERT INTO external_bots VALUES('bot',?,?)",
                    [hash(&format!("bot-{i}")), hash(&format!("sig-{i}"))],
                )
                .unwrap();
            source.execute("INSERT INTO device_credentials VALUES('dev','active',4102444800000,?,1,1),('dead','active',4102444800000,?,1,1)",[hash(&format!("device-{i}")),hash("duplicate-revoked")]).unwrap();
            source
                .execute(
                    "INSERT INTO personal_connector_monitors VALUES(?,1)",
                    [format!("monitor-{i}")],
                )
                .unwrap();
            source
                .execute(
                    "INSERT INTO external_bot_pairing_codes VALUES(?,'pending',4102444800000)",
                    [hash(&format!("CODE{i}"))],
                )
                .unwrap();
            if i > 0 {
                source
                    .execute_batch("DELETE FROM user_sessions WHERE id!='s0';")
                    .unwrap();
                source
                    .execute(
                        "UPDATE user_sessions SET token_hash=?",
                        [hash(&format!("client-{i}"))],
                    )
                    .unwrap();
            }
            paths.push(file);
            ids.push(id);
            keys.push(key);
        }
        let snapshots = (0..13)
            .map(|i| Frozen {
                path: &paths[i],
                target: ids[i],
                account: &keys[i],
            })
            .collect::<Vec<_>>();
        let before = paths
            .iter()
            .map(|p| sha(&std::fs::read(p).unwrap()))
            .collect::<Vec<_>>();
        let key = Key::new(&[4; 32]).unwrap();
        let approved: Vec<_> = ids
            .iter()
            .zip(&keys)
            .skip(1)
            .map(|(&id, key)| (id, key.as_str()))
            .collect();
        let prepare = |dir: &std::path::Path, sources: &[Frozen<'_>], list: &[(Uuid, &str)]| {
            prepare_directory(dir, &snapshots[0], sources, list, "issuer", at, &key)
        };
        assert!(prepare(&out, &[], &[]).is_err());
        let only_primary = out.join("only-primary");
        std::fs::create_dir(&only_primary).unwrap();
        let alone = super::directory::prepare_stopped_directory(
            &only_primary,
            &snapshots[0],
            &[],
            &[],
            "issuer",
            at,
            &key,
        )
        .unwrap();
        assert_eq!(alone.counts.sessions, 0);
        verify_directory(&alone, &ids[..1], at, &key);
        images::reject_conflicts(&out, &snapshots, at, &key);
        assert!(
            super::directory::prepare_stopped_directory(
                &only_primary,
                &snapshots[0],
                &snapshots[1..2],
                &[],
                "issuer",
                at,
                &key
            )
            .is_err()
        );
        assert!(prepare(&out, &snapshots[1..12], &approved).is_err());
        assert!(prepare(&out, &snapshots[1..3], &[approved[0], approved[0]]).is_err());
        assert!(prepare(&out, &snapshots[1..2], &[(ids[1], &keys[2])]).is_err());
        let smaller = out.join("smaller");
        std::fs::create_dir(&smaller).unwrap();
        assert_eq!(
            prepare(&smaller, &snapshots[1..3], &approved[..2])
                .unwrap()
                .counts
                .sessions,
            2
        );
        let stage = prepare(&out, &snapshots[1..], &approved).unwrap();
        let stopped = out.join("stopped");
        std::fs::create_dir(&stopped).unwrap();
        let live = super::directory::prepare_stopped_directory(
            &stopped,
            &snapshots[0],
            &snapshots[1..],
            &approved,
            "issuer",
            at,
            &key,
        )
        .unwrap();
        assert_eq!(std::fs::read_dir(&stopped).unwrap().count(), 2);
        assert_eq!(live.counts.sessions, stage.counts.sessions);
        assert_eq!(live.counts.resources, stage.counts.resources);
        assert!(
            sha(&std::fs::read(&live.directory).unwrap())
                == sha(&std::fs::read(&stage.directory).unwrap())
        );
        assert_eq!(stage.counts.sessions, 12);
        verify_directory(&stage, &ids, at, &key);
        verify_directory(&live, &ids, at, &key);
        assert_eq!((stage.counts.expired, stage.counts.missing), (1, 3));
        for (p, original) in paths.iter().zip(before) {
            assert!(sha(&std::fs::read(p).unwrap()) == original);
        }
        db.phase("IMPORTING").await;
        let secrets = Secrets::from_root(&[7; 32], None).unwrap();
        let mut plan = Plan {
            wid: db.wid,
            version: "D02",
            chunk_size: 8,
            secrets: Some(&secrets),
            seal: false,
        };
        let mut tables = TABLES.to_vec();
        for name in [
            "devices",
            "cli_agent_images",
            "cli_history_images",
            "device_credentials",
            "bots",
            "external_bots",
            "personal_connector_monitors",
            "external_bot_pairing_codes",
        ] {
            tables.push(Mapping::omit(name, Disposition::Skip));
        }
        let files = stage.snapshots(&tables);
        assert!(plan.run(&db.import, &files, |_| false).await.is_err());
        plan.seal = true;
        let result = plan.run(&db.import, &files, |_| true).await;
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir_all(out).unwrap();
        result.expect("resumed D02 import");
        images::verify_import(&db, &ids, at, &key).await;
        let counts:(i64,i64,i64)=sqlx::query_as("SELECT count(*),count(c.session_id),count(k.ciphertext) FROM control.user_sessions s LEFT JOIN control.client_sessions c ON c.session_id=s.id JOIN control.identity_secrets k ON k.id=s.upstream_session_ref WHERE s.version=9 AND s.status_checked_at=5")
 .fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts, (38, 10, 38));
        let prefs: Vec<(String, i64, i64)> =
            sqlx::query_as("SELECT key,version,updated_at FROM control.user_preferences")
                .fetch_all(&db.admin)
                .await
                .unwrap();
        assert_eq!(prefs, vec![("user.nickname.onboarding".into(), 3, 501)]);
        let unrelated: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.identity_secrets WHERE id='unrelated')",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(!unrelated);
        let stored: String =
            sqlx::query_scalar("SELECT token_hash FROM control.user_sessions WHERE id='s37'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert!(stored == hash("synthetic-37"));
        db.phase("RUST_ACTIVE").await;
        let edge = db.edge_store().await;
        edge.activate().await.unwrap();
        let ctx = core_store::test_support::workspace(db.wid, 1).0;
        let mut tx = core_store::Store::read(&edge, &ctx).await.unwrap();
        assert!(
            tx.resource_route("github", &hash("disabled"))
                .await
                .is_err()
        );
        let old = tx.primary(Some(&stored), None).await.unwrap().unwrap();
        assert_eq!(old.session.version, 9);
        assert!(old.name.is_none());
        let held: core_wire::domains::identity::Upstream = vault.open(&old.cipher).unwrap();
        assert!(held.cookie == upstream.cookie);
        assert_eq!(held.subject, old.subject);
        for (i, id) in ids.iter().enumerate() {
            if i > 0 {
                let l = tx
                    .legacy(&sha(format!("client-{i}").as_bytes()))
                    .await
                    .unwrap()
                    .unwrap();
                assert!(l.wid == *id);
                assert_eq!(l.session.version, 9);
            }
            for (kind, digest) in expected_resources(i, &key) {
                let r = tx.resource_route(kind, &digest).await.unwrap();
                assert!(r.destination.wid == *id);
                assert_eq!(
                    r.destination.target == core_wire::internal::Target::Workspace,
                    i == 0
                );
                if kind == "cli_image" {
                    assert_eq!(r.version, 1);
                    assert!(r.principal == format!("cli_image:{digest}"));
                }
                if kind == "github" {
                    assert_eq!(r.principal, format!("github.hook:monitor-{i}"));
                }
            }
        }
        drop(tx);
        images::verify_expiry_and_isolation(&db, &ids, &edge, &ctx).await;
    }
    isolated(scenario).await
}
