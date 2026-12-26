use super::*;
use crate::import::{Plan, Secrets, Snapshot};
use core_domain::domains::identity::{Vault, hash};
use core_store::postgres::fixture::isolated;
use uuid::Uuid;

#[tokio::test]
async fn frozen_sessions_are_not_reissued_or_trimmed() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let path = std::env::temp_dir().join(format!("d02-{}.sqlite", Uuid::new_v4()));
        let vault = Vault::new(&[7; 32], None).unwrap();
        let upstream = core_wire::domains::identity::Upstream {
            cookie: format!("nexbot_{}", "3".repeat(64)),
            csrf: "csrf".into(),
            subject: "subject".into(),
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
        db.phase("IMPORTING").await;
        let secrets = Secrets::from_root(&[7; 32], None).unwrap();
        let plan = Plan {
            wid: db.wid,
            version: "D02",
            chunk_size: 8,
            secrets: Some(&secrets),
            seal: false,
        };
        let files = [Snapshot {
            path: &path,
            tables: TABLES,
        }];
        assert!(plan.run(&db.import, &files, |_| false).await.is_err());
        let result = plan.run(&db.import, &files, |_| true).await;
        std::fs::remove_file(path).unwrap();
        result.expect("resumed D02 import");
        let counts:(i64,i64,i64)=sqlx::query_as("SELECT count(*),count(c.session_id),count(k.ciphertext) FROM control.user_sessions s LEFT JOIN control.client_sessions c ON c.session_id=s.id JOIN control.identity_secrets k ON k.id=s.upstream_session_ref WHERE s.version=9 AND s.status_checked_at=5")
 .fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts, (38, 10, 38));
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
        let old = tx.primary(Some(&stored), None).await.unwrap().unwrap();
        assert_eq!(old.session.version, 9);
        assert!(old.name.is_none());
        let held: core_wire::domains::identity::Upstream = vault.open(&old.cipher).unwrap();
        assert!(held.cookie == upstream.cookie);
        assert_eq!(held.subject, old.subject);
    }
    isolated(scenario).await
}
