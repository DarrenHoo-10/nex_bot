use super::*;
use rusqlite::params;
use std::fs;

const CUT: Uuid = Uuid::from_u128(101);
const AT: i64 = 2_000_000;

struct Account {
    wid: Uuid,
    path: PathBuf,
}

impl Account {
    fn new(primary: bool) -> Self {
        let subject = Uuid::new_v4().to_string();
        let key = hash(&json!(["issuer", subject]).to_string());
        let wid = if primary {
            primary_id(&key)
        } else {
            crate::site::accounts::legacy_id(&key)
        };
        let dir = std::env::temp_dir().join(format!("d20-{}", Uuid::new_v4()));
        files::directory(&dir).unwrap();
        let path = dir.join("core.db");
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&path).unwrap();
        let account = Self { wid, path };
        let db = account.db();
        db.execute_batch(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/legacy/schema-143.sql"
        )))
        .unwrap();
        db.execute_batch("INSERT INTO users VALUES('local-owner','owner','active',1,1,NULL,NULL);
            INSERT INTO workspaces VALUES('personal','test-core',1,'local-owner','test','active',1,1);
            INSERT INTO memberships VALUES('personal','local-owner','active',1,1);
            INSERT INTO bots(id,workspace_id,owner_user_id,name,instructions,status,created_at)
            VALUES('b','personal','local-owner','bot','','active',1);").unwrap();
        db.execute("INSERT INTO external_identities VALUES('ext','local-owner','native-v1','issuer',?,'active',1,NULL)",[subject]).unwrap();
        db.execute(
            "INSERT INTO identity_provider VALUES(1,'nex-user','issuer','test','ext',1,1)",
            [],
        )
        .unwrap();
        account
    }
    fn db(&self) -> Connection {
        Connection::open(&self.path).unwrap()
    }
    fn add(&self, bot: &str, connector: &str, created: i64, verified: bool) {
        let db = self.db();
        db.execute("INSERT INTO personal_connectors(id,workspace_id,owner_user_id,name,url,transport,kind,enabled,created_at)
            VALUES(?,'personal','local-owner','unused','unused','http','wecom',0,1)",[connector]).unwrap();
        db.execute("INSERT INTO personal_wecom_apps(connector_id,wecom_bot_id,bot_secret,owner_userid,bind_code,bot_id,verified_at,connection,created_at)
            VALUES(?,?,'synthetic-secret','synthetic-contact','synthetic-code','b',?,'disabled',?)",
            params![connector,bot,verified.then_some(created),created]).unwrap();
    }
    fn source(&self) -> (Uuid, PathBuf) {
        (self.wid, self.path.clone())
    }
}

impl Drop for Account {
    fn drop(&mut self) {
        fs::remove_file(&self.path).unwrap();
        fs::remove_dir(self.path.parent().unwrap()).unwrap();
    }
}

#[test]
fn stable_snapshot_has_explicit_empty_accounts_and_only_registration_fields() {
    let main = Account::new(true);
    let old = Account::new(false);
    let empty = Account::new(false);
    old.add("z", "two", AT, true);
    old.add("a", "one", 1, false);
    let expected = BTreeSet::from([main.wid, old.wid, empty.wid]);
    let mut sources = [main.source(), old.source(), empty.source()];
    let before = fs::read(&old.path).unwrap();
    let bytes = stopped_inventory(CUT, 7, main.wid, &expected, &sources, AT).unwrap();
    sources.reverse();
    assert_eq!(
        bytes,
        stopped_inventory(CUT, 7, main.wid, &expected, &sources, AT).unwrap()
    );
    let result: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        result,
        json!({"cut_id":CUT,"cut_epoch":7,"accounts":{
            (main.wid.to_string()):[],(empty.wid.to_string()):[],
            (old.wid.to_string()):[
                {"bot":"a","connector":"one","created_at":1,"verified":false},
                {"bot":"z","connector":"two","created_at":AT,"verified":true}
            ]
        }})
    );
    assert_eq!(fs::read(&old.path).unwrap(), before);
    let single = BTreeSet::from([main.wid]);
    assert!(stopped_inventory(CUT, 7, main.wid, &single, &[main.source()], AT).is_ok());
}

#[test]
fn stopped_roster_requires_exact_unique_targets_bound_to_the_owner() {
    let main = Account::new(true);
    let old = Account::new(false);
    let expected = BTreeSet::from([main.wid, old.wid]);
    let sources = [main.source(), old.source()];
    let check = |list: &[(Uuid, PathBuf)]| stopped_inventory(CUT, 1, main.wid, &expected, list, AT);
    assert!(check(&[main.source()]).is_err());
    assert!(check(&[old.source(), old.source()]).is_err());
    assert!(check(&[main.source(), old.source(), old.source()]).is_err());
    assert!(check(&[(main.wid, old.path.clone()), (old.wid, main.path.clone())]).is_err());
    assert!(check(&[(main.wid, main.path.clone()), (old.wid, main.path.clone())]).is_err());
    assert!(stopped_inventory(CUT, 1, old.wid, &expected, &sources, AT).is_err());
    assert!(stopped_inventory(Uuid::nil(), 1, main.wid, &expected, &sources, AT).is_err());
    assert!(stopped_inventory(CUT, 0, main.wid, &expected, &sources, AT).is_err());
    assert!(stopped_inventory(CUT, 1, main.wid, &expected, &sources, 0).is_err());
    old.db()
        .execute("UPDATE memberships SET status='revoked'", [])
        .unwrap();
    assert_eq!(check(&sources), Err(Error::Integrity));
}

#[test]
fn unverified_creation_must_not_postdate_the_frozen_directory() {
    let main = Account::new(true);
    let old = Account::new(false);
    let expected = BTreeSet::from([main.wid, old.wid]);
    let sources = [main.source(), old.source()];
    let build = |at| stopped_inventory(CUT, 3, main.wid, &expected, &sources, at);
    old.add("pending", "old", AT, false);
    let bytes = build(AT).unwrap();
    for expires in [AT - 2, AT + 1_800_000] {
        old.db()
            .execute(
                "UPDATE personal_wecom_apps SET bind_expires_at=?",
                [expires],
            )
            .unwrap();
        assert_eq!(build(AT - 1), Err(Error::Integrity));
        assert_eq!(build(AT).unwrap(), bytes);
        assert_eq!(build(AT + 1).unwrap(), bytes);
    }
    main.add("future", "new", AT + 1, false);
    assert_eq!(build(AT), Err(Error::Integrity));
    assert!(build(AT + 1).is_ok());
}

#[test]
fn temporary_claim_ends_exactly_at_window_and_verified_claims_do_not_expire() {
    let main = Account::new(true);
    let old = Account::new(false);
    main.add("same", "new", AT - 1, true);
    // Exercise the fixed legacy 15-minute boundary independently of WINDOW.
    old.add("same", "old", AT - 900_000, false);
    let expected = BTreeSet::from([main.wid, old.wid]);
    let sources = [main.source(), old.source()];
    let build = |at| stopped_inventory(CUT, 3, main.wid, &expected, &sources, at);
    assert_eq!(build(AT - 1), Err(Error::Integrity));
    let bytes = build(AT).unwrap();
    assert_eq!(bytes, build(AT + 1).unwrap());
    for expires in [AT - 100, AT + 1_800_000] {
        old.db()
            .execute(
                "UPDATE personal_wecom_apps SET bind_expires_at=?",
                [expires],
            )
            .unwrap();
        assert_eq!(build(AT - 1), Err(Error::Integrity));
        assert_eq!(build(AT).unwrap(), bytes);
        assert_eq!(build(AT + 1).unwrap(), bytes);
    }
    let result: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        result["accounts"][old.wid.to_string()][0]["created_at"],
        AT - WINDOW
    );
    old.db()
        .execute("UPDATE personal_wecom_apps SET verified_at=created_at", [])
        .unwrap();
    assert_eq!(build(AT + WINDOW), Err(Error::Integrity));
}

#[test]
fn local_duplicates_are_invalid_even_when_the_claims_have_expired() {
    let main = Account::new(true);
    main.add("first", "one", 1, false);
    main.add("second", "two", 2, false);
    let expected = BTreeSet::from([main.wid]);
    let build = || stopped_inventory(CUT, 3, main.wid, &expected, &[main.source()], AT);
    assert!(build().is_ok());
    // Model a damaged source missing schema 143's UNIQUE and PRIMARY KEY.
    main.db()
        .execute_batch(
            "ALTER TABLE personal_wecom_apps RENAME TO original;
         CREATE TABLE personal_wecom_apps AS SELECT * FROM original;
         UPDATE personal_wecom_apps SET wecom_bot_id='first';",
        )
        .unwrap();
    assert_eq!(build(), Err(Error::Invalid));
    main.db()
        .execute_batch(
            "DELETE FROM personal_wecom_apps;
         INSERT INTO personal_wecom_apps SELECT * FROM original;
         UPDATE personal_wecom_apps SET connector_id='one';",
        )
        .unwrap();
    assert_eq!(build(), Err(Error::Invalid));
}

#[test]
fn competing_unverified_claims_are_integrity_errors_in_either_order() {
    let main = Account::new(true);
    let old = Account::new(false);
    main.add("same", "new", AT, false);
    old.add("same", "old", AT - 1, false);
    let expected = BTreeSet::from([main.wid, old.wid]);
    for sources in [[main.source(), old.source()], [old.source(), main.source()]] {
        let build = |at| stopped_inventory(CUT, 3, main.wid, &expected, &sources, at);
        assert_eq!(build(AT), Err(Error::Integrity));
        assert!(build(AT - 1 + WINDOW).is_ok());
    }
}

#[test]
fn refuses_incomplete_snapshot_and_invalid_registration_without_source_details() {
    let main = Account::new(true);
    let sources = [main.source()];
    let expected = BTreeSet::from([main.wid]);
    let build = || stopped_inventory(CUT, 1, main.wid, &expected, &sources, AT);
    for side in ["core.db-wal", "core.db-shm", "core.db-journal"] {
        let file = main.path.with_file_name(side);
        fs::write(&file, b"synthetic").unwrap();
        assert_eq!(build(), Err(Error::Source));
        assert_eq!(fs::read(&file).unwrap(), b"synthetic");
        fs::remove_file(file).unwrap();
    }
    main.add("bad ", "synthetic-connector", AT, false);
    assert_eq!(build(), Err(Error::Invalid));
    main.db()
        .execute("DROP TABLE personal_wecom_apps", [])
        .unwrap();
    assert_eq!(build(), Err(Error::Source));
}
