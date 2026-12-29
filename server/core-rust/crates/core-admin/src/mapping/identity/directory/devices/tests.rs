use super::*;
use crate::switch::{backup, node_db};
use std::fs;

const AT: i64 = 1_700_000_000_000;

fn seed(db: &Connection) {
    db.execute_batch(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/legacy/schema-143.sql"
    )))
    .unwrap();
    db.execute_batch("
     PRAGMA foreign_keys=ON;
     INSERT INTO users(id,display_name,status,created_at) VALUES('local-owner','fixture','active',1);
     INSERT INTO workspaces(id,core_id,owner_user_id,name,status,created_at) VALUES('personal','old','local-owner','fixture','active',1);
     INSERT INTO memberships(workspace_id,user_id,status,created_at) VALUES('personal','local-owner','active',1);
     INSERT INTO external_identities(id,user_id,protocol,issuer,subject,status,created_at)
       VALUES('ext','local-owner','native-v1','issuer','subject','active',1),
             ('other','local-owner','native-v1','issuer','other','active',1);
     INSERT INTO identity_provider(id,type,base_url,display_name,external_identity_id,connected)
       VALUES(1,'nex-user','issuer','test','ext',1);
     INSERT INTO secrets VALUES('upstream-one','synthetic'),('upstream-two','synthetic');").unwrap();
    for name in ["one", "two"] {
        db.execute("INSERT INTO user_sessions(id,workspace_id,user_id,token_hash,protocol,external_identity_id,
              upstream_session_ref,revocation_mode,created_at,expires_at,version)
           VALUES(?1,'personal','local-owner',?2,'native-v1','ext','upstream-'||?1,'native_status',1,?3,9)",
           params![name,hash(name),AT+100_000]).unwrap();
        db.execute(
            "INSERT INTO client_sessions VALUES(?1,'test',1,NULL)",
            [name],
        )
        .unwrap();
    }
    for (device, platform, login, ttl) in [
        ("mobile", "android", Some("one"), 60_000),
        ("node", "linux", None, 31_536_000_000i64),
        ("pc", "windows", Some("one"), 31_536_000_000),
        ("mac", "macos", Some("two"), 31_536_000_000),
    ] {
        db.execute("INSERT INTO devices(id,workspace_id,owner_user_id,name,platform,protocol_version,status,
           capabilities_json,created_at,version,session_id) VALUES(?1,'personal','local-owner','test',?2,'dcp/1','bound','[]',1,7,?3)",
           params![device,platform,login]).unwrap();
        db.execute(
            "INSERT INTO device_credentials VALUES(?1,?1,?1,1,?2,?3,'active',?4,?5,?5,?5)",
            params![
                device,
                hash(device),
                hash(&format!("refresh-{device}")),
                AT - 1,
                AT - 1 + ttl
            ],
        )
        .unwrap();
    }
}

fn read(db: &Connection, at: i64) -> Result<Vec<Device>> {
    let mut items = vec![];
    collect(db, at, "ext", |d| {
        items.push(d);
        Ok(())
    })?;
    Ok(items)
}

fn mobile(items: &[Device]) -> &Device {
    items.iter().find(|d| d.id == "mobile").unwrap()
}

#[test]
fn exact_login_and_generation_survive_reissue_without_device_version_change() {
    let db = Connection::open_in_memory().unwrap();
    seed(&db);
    let first = read(&db, AT).unwrap();
    assert_eq!(first.len(), 4);
    let before = mobile(&first);
    let Origin::Phone {
        login_id,
        session_digest,
        session_version,
    } = &before.origin
    else {
        panic!()
    };
    assert!(
        login_id == "one"
            && session_digest == &decode(&hash("one")).unwrap()
            && *session_version == 9
    );
    assert_eq!(
        (
            before.version,
            before.generation,
            before.issued,
            before.expires
        ),
        (7, 1, AT - 1, AT + 59_999)
    );
    assert_eq!(read(&db, AT + 59_999).unwrap().len(), 3);
    db.execute("UPDATE device_credentials SET generation=generation+1,access_hash=?1,refresh_hash=?2,
      issued_at=?3,access_expires_at=?4,refresh_idle_expires_at=?4,family_expires_at=?4 WHERE device_id='mobile'",
      params![hash("next"),hash("next-refresh"),AT,AT+60_000]).unwrap();
    let second = read(&db, AT).unwrap();
    let next = mobile(&second);
    assert_eq!((next.version, next.generation), (7, 2));
    assert!(next.digest != before.digest && next.digest == decode(&hash("next")).unwrap());
    db.execute(
        "UPDATE device_credentials SET status='rotated' WHERE device_id='mobile'",
        [],
    )
    .unwrap();
    let spent = read(&db, AT).unwrap();
    assert_eq!(spent.len(), 3);
    assert!(spent.iter().all(|d| matches!(d.origin, Origin::Desktop)));
}

#[test]
fn another_client_cannot_replace_a_missing_or_revoked_phone_login() {
    let mut db = Connection::open_in_memory().unwrap();
    seed(&db);
    for change in [
        "UPDATE user_sessions SET revoked_at=3 WHERE id='one'",
        "UPDATE user_sessions SET expires_at=1700000000000 WHERE id='one'",
        "UPDATE user_sessions SET external_identity_id='other' WHERE id='one'",
        "UPDATE user_sessions SET protocol='local',revocation_mode='local',external_identity_id=NULL,upstream_session_ref=NULL WHERE id='one'",
        "DELETE FROM client_sessions WHERE session_id='one'",
        "UPDATE devices SET session_id='missing' WHERE id='mobile'",
        "INSERT INTO identity_revocations VALUES('one','upstream-one',1,10,4102444800000)",
        "UPDATE devices SET status='revoked',revoked_at=3 WHERE id='mobile'",
        "UPDATE device_credentials SET status='revoked' WHERE device_id='mobile'",
    ] {
        let tx = db.transaction().unwrap();
        assert_eq!(tx.execute(change, []).unwrap(), 1);
        let devices = read(&tx, AT).unwrap();
        assert_eq!(devices.len(), 3);
        assert!(devices.iter().all(|d| matches!(d.origin, Origin::Desktop)));
    }
    {
        let tx = db.transaction().unwrap();
        tx.execute(
            "UPDATE device_credentials SET generation=9007199254740992 WHERE device_id='mobile'",
            [],
        )
        .unwrap();
        assert!(matches!(read(&tx, AT), Err(Error::Integrity)));
    }
    db.execute(
        "UPDATE device_credentials SET issued_at=issued_at-1 WHERE device_id='mobile'",
        [],
    )
    .unwrap();
    assert!(matches!(read(&db, AT), Err(Error::Integrity)));
}

fn stage(db: &Connection, stage: &Connection) -> Result<Counts> {
    stage.execute_batch(SCHEMA)?;
    let key = Key::new(&[4; 32]).unwrap();
    let mut counts = Counts::default();
    let mut index = Index {
        stage,
        issuer: "issuer",
        at: AT,
        key: &key,
        counts: &mut counts,
        skip_orphan_images: false,
    };
    index.collect(
        db,
        &Frozen {
            path: Path::new("unused"),
            account: &hash(r#"["issuer","subject"]"#),
            target: Uuid::from_u128(42),
        },
        "N",
    )?;
    Ok(counts)
}

#[test]
fn frozen_phone_must_have_its_own_imported_session_in_the_same_account() {
    let db = Connection::open_in_memory().unwrap();
    seed(&db);
    let out = Connection::open_in_memory().unwrap();
    let counts = stage(&db, &out).unwrap();
    assert_eq!((counts.sessions, counts.resources), (2, 4));
    let key = Key::new(&[4; 32]).unwrap();
    let mut counts = Counts::default();
    let mut index = Index {
        stage: &out,
        issuer: "issuer",
        at: AT,
        key: &key,
        counts: &mut counts,
        skip_orphan_images: false,
    };
    out.execute("DELETE FROM routes WHERE kind='device'", [])
        .unwrap();
    out.execute("DELETE FROM resources WHERE kind='device'", [])
        .unwrap();
    out.execute(
        "UPDATE legacy SET session_id='two' WHERE session_id='one'",
        [],
    )
    .unwrap();
    let phone = read(&db, AT)
        .unwrap()
        .into_iter()
        .find(|d| d.id == "mobile")
        .unwrap();
    assert_eq!(
        index.legacy_device(&Uuid::from_u128(42).to_string(), phone),
        Err(Error::Integrity)
    );
    db.execute("UPDATE user_sessions SET revoked_at=5 WHERE id='one'", [])
        .unwrap();
    let out = Connection::open_in_memory().unwrap();
    let counts = stage(&db, &out).unwrap();
    assert_eq!((counts.sessions, counts.resources), (1, 3));
    assert!(
        !out.prepare("SELECT 1 FROM resources WHERE principal='mobile'")
            .unwrap()
            .exists([])
            .unwrap()
    );
}

// Exact N-only SQLite DDL from 48e0ccf4c. No TS or service dependency.
const INTENT: &str = r#"CREATE TABLE IF NOT EXISTS legacy_credential_intent_v1 (
  version INTEGER PRIMARY KEY CHECK(version BETWEEN 2 AND 9007199254740991),
  scope TEXT NOT NULL, op_id TEXT NOT NULL UNIQUE,
  source TEXT NOT NULL, boot INTEGER NOT NULL CHECK(boot>=0),
  phase TEXT NOT NULL CHECK(phase IN ('pending','ok','blocked','superseded')),
  priority INTEGER NOT NULL CHECK(priority IN (0,1)),
  created_ms INTEGER NOT NULL, payload TEXT NOT NULL,
  UNIQUE(scope,source)
) STRICT;
CREATE INDEX IF NOT EXISTS legacy_credential_due_v1 ON legacy_credential_intent_v1(scope,phase,priority,version);"#;

#[test]
fn old_account_metadata_survives_backup_without_becoming_a_business_route() {
    let path = std::env::temp_dir().join(format!("credentials-{}.db", Uuid::new_v4()));
    let copy = path.with_extension("copy");
    let db = Connection::open(&path).unwrap();
    seed(&db);
    db.execute_batch(INTENT).unwrap();
    db.execute_batch(
        "INSERT INTO legacy_credential_intent_v1 VALUES(
       2,'prior','op','source',1,'pending',1,1,'private-intent');",
    )
    .unwrap();
    drop(db);
    backup::copy_database(&path, &copy, true).unwrap();
    {
        let db = node_db::immutable(&copy).unwrap();
        assert_eq!(
            db.query_row("SELECT max(version) FROM schema_migrations", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            143
        );
        assert_eq!(db.query_row("SELECT count(*) FROM legacy_credential_intent_v1 WHERE scope='prior' AND phase='pending'",[],|r|r.get::<_,i64>(0)).unwrap(),1);
        let out = Connection::open_in_memory().unwrap();
        let counts = stage(&db, &out).unwrap();
        assert_eq!((counts.sessions, counts.resources), (2, 4));
        assert!(
            !out.prepare("SELECT 1 FROM sqlite_schema WHERE name='legacy_credential_intent_v1'")
                .unwrap()
                .exists([])
                .unwrap()
        );
    }
    // The ordinary node need not know the side table. The next stopped
    // extraction reads current business rows, not previous-cut intents.
    let db = Connection::open(&path).unwrap();
    db.execute(
        "UPDATE device_credentials SET status='rotated' WHERE device_id='mobile'",
        [],
    )
    .unwrap();
    drop(db);
    {
        let db = node_db::immutable(&path).unwrap();
        let out = Connection::open_in_memory().unwrap();
        assert_eq!(stage(&db, &out).unwrap().resources, 3);
    }
    fs::remove_file(&copy).unwrap();
    fs::remove_file(&path).unwrap();
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(INTENT).unwrap();
    db.execute(
        "INSERT INTO legacy_credential_intent_v1 VALUES(2,'prior','op','source',1,'ok',1,1,'{}')",
        [],
    )
    .unwrap();
    assert!(!node_db::empty_store(&db).unwrap());
}
