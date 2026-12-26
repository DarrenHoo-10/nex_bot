use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use core_store::postgres::fixture::Database;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};

const IMAGE: Column = Column {
    envelope_prefix: Some("oss-gcm-v1:"),
    ..Column::new("ciphertext", offload(false))
};
const ID: Column = Column::new("id", Kind::Integer);
const KEY: Column = Column::new("object_key", Kind::Text);
const DIGEST: Column = Column::new("ciphertext_hash", Kind::Text);
const MAP: Mapping = Mapping::copy("images", "images", &["id"], &[ID, IMAGE, KEY, DIGEST]);
const SCHEMA: &str = "CREATE TABLE images(id INTEGER PRIMARY KEY,ciphertext TEXT,object_key TEXT,ciphertext_hash TEXT);";
const TAG: &str = r#""0123456789abcdef0123456789ABCDEF""#;

fn envelope() -> String {
    let iv = [55; 12];
    let mut data = b"synthetic-file-key".to_vec();
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &[14; 32]).expect("fixture"))
        .seal_in_place_append_tag(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut data)
        .expect("encrypt");
    format!(
        "oss-gcm-v1:{}",
        STANDARD.encode([iv.as_slice(), &data].concat())
    )
}

fn image_db(value: &str, key: &str, tag: &str) -> CopyDb {
    let db = CopyDb::new(SCHEMA);
    Connection::open(&db.0)
        .expect("source")
        .execute("INSERT INTO images VALUES(1,?,?,?)", [value, key, tag])
        .expect("fixture");
    db
}

#[test]
fn undeclared_or_damaged_envelopes_and_missing_references_fail_before_filter() {
    const NO_PREFIX: Mapping = Mapping {
        columns: &[ID, Column::new("ciphertext", offload(false)), KEY, DIGEST],
        ..MAP
    };
    const LOST_KEY: Mapping = Mapping {
        ignored: &["object_key"],
        columns: &[ID, IMAGE, DIGEST],
        ..MAP
    };
    const LOST_DIGEST: Mapping = Mapping {
        ignored: &["ciphertext_hash"],
        columns: &[ID, IMAGE, KEY],
        ..MAP
    };
    const SKIP: Mapping = Mapping {
        filter: |_| Ok(false),
        ..MAP
    };
    let good = Secrets::from_root(&[14; 32], None).expect("key");
    let bad = Secrets::from_root(&[15; 32], None).expect("wrong key");
    let value = envelope();
    let copy = image_db(&value, "obj", TAG);
    for missing in [LOST_KEY, LOST_DIGEST] {
        assert!(matches!(
            source::Source::open(&copy.0, &[missing]),
            Err(Error::Mapping)
        ));
    }
    let db = source::Source::open(&copy.0, &[NO_PREFIX]).expect("map");
    assert!(matches!(
        db.page(&NO_PREFIX, &[], 1, Some(&good)),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        db.page(&SKIP, &[], 1, Some(&bad)),
        Err(Error::Invalid)
    ));
    assert!(matches!(db.page(&SKIP, &[], 1, None), Err(Error::Key)));
    for (cipher, key, tag) in [
        ("oss-gcm-v1:", "obj", TAG),
        ("oss-gcm-v1:bad", "obj", TAG),
        ("oss-gcm-v2:bad", "obj", TAG),
        (&value, "", TAG),
        (&value, "obj ", "tag"),
        (&value, "obj\nkey", TAG),
        (&value, "obj", ""),
        (&value, "obj", "  "),
        (&value, "obj", " \"etag\""),
        (&value, "obj", "\"etag\"\u{a0}"),
        (&value, "obj", "x\u{7f}y"),
        ("", "obj", TAG),
    ] {
        let copy = image_db(cipher, key, tag);
        let db = source::Source::open(&copy.0, &[SKIP]).expect("schema");
        assert!(matches!(
            db.page(&SKIP, &[], 1, Some(&good)),
            Err(Error::Invalid)
        ));
    }
}

#[tokio::test]
async fn direct_and_archived_images_round_trip_verbatim_in_one_page() {
    async fn scenario(db: Database) {
        let value = envelope();
        let copy = image_db(&value, "image", TAG);
        Connection::open(&copy.0)
            .expect("fixture")
            .execute_batch("INSERT INTO images VALUES(2,'','archived',hex(zeroblob(32)))")
            .expect("archive");
        db.phase("IMPORTING").await;
        let ddl = format!(
            "CREATE TABLE app.images(wid uuid,id bigint,ciphertext text NOT NULL,
            object_key text NOT NULL,ciphertext_hash text NOT NULL,PRIMARY KEY(wid,id));
            SELECT control.protect('app.images'),control.guard('app.images');{PROVISION}"
        );
        db.admin.execute(ddl.as_str()).await.expect("target");
        let secrets = Secrets::from_root(&[14; 32], None).expect("key");
        let mut plan = plan(db.wid);
        plan.secrets = Some(&secrets);
        plan.chunk_size = 2;
        for inserted in [2, 0] {
            let report = run(&db, &copy, &[MAP], &plan).await.expect("mixed page");
            assert_eq!(
                (
                    report.chunks,
                    report.checked,
                    report.inserted,
                    report.absent_ciphertext_rows
                ),
                (1, 2, inserted, 0)
            );
        }
        let exact:bool=sqlx::query_scalar("SELECT count(*) FILTER(WHERE id=1 AND ciphertext=$1 AND ciphertext_hash=$2)=1
            AND count(*) FILTER(WHERE id=2 AND ciphertext='' AND length(ciphertext_hash)=64)=1 FROM app.images")
            .bind(value).bind(TAG).fetch_one(&db.admin).await.expect("projection");
        assert!(exact);
    }
    isolated(scenario).await;
}
