use super::*;
use crate::import::Error;
use core_domain::{CoreError, access::WorkspaceContext};
use core_store::{
    Store,
    postgres::{
        PgStore,
        fixture::{Database, call},
    },
};
use rusqlite::{Connection, params};
use std::path::Path;

// Distinct stable inputs. Never echo a locator or a digest on assertion failure.
pub(super) fn file_id(i: usize) -> String {
    Uuid::from_u128(0xabcdef01_0000_4000_8000_000000000000 | i as u128).to_string()
}

pub(super) fn expected_resources(i: usize, key: &Key) -> [(&'static str, String); 6] {
    [
        ("device", hash(&format!("device-{i}"))),
        ("github", hash(&format!("monitor-{i}"))),
        ("ext", hash(&format!("bot-{i}"))),
        ("signal", hash(&format!("sig-{i}"))),
        (
            "ext_pair",
            key.routing_digest("ext_pair", &hash(&format!("CODE{i}"))),
        ),
        ("cli_image", hash(&file_id(i))),
    ]
}

pub(super) fn verify_directory(stage: &Prepared, ids: &[Uuid], at: i64, key: &Key) {
    let db = Connection::open(&stage.directory).unwrap();
    verify_image_routes(&db, ids[0]).unwrap();
    let expected: usize = (0..ids.len())
        .map(|i| expected_resources(i, key).len())
        .sum();
    assert_eq!(stage.counts.resources, expected);
    let counts: (usize, usize, usize) = db
        .query_row(
            "SELECT (SELECT count(*) FROM resources),
        (SELECT count(*) FROM routes),(SELECT count(*) FROM routes WHERE kind='cli_image')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        counts,
        (expected, expected + stage.counts.sessions, ids.len())
    );
    for (i, id) in ids.iter().enumerate() {
        let digest = sha(file_id(i).as_bytes());
        let found: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM routes r JOIN resources p USING(kind,digest)
            WHERE r.kind='cli_image' AND r.digest=?1 AND r.target_wid=?2 AND r.target=?3
            AND r.route_version=1 AND r.session_version=0 AND r.expires_at=?4
            AND p.principal='cli_image:'||lower(hex(?1)))",
                params![
                    digest.as_slice(),
                    id.to_string(),
                    if i == 0 { "W" } else { "N" },
                    at + 3_600_000
                ],
                |r| r.get(0),
            )
            .unwrap();
        assert!(found);
    }
    let mut tampered = db;
    for edit in [
        "UPDATE routes SET target='N' WHERE kind='cli_image' AND target='W'",
        "UPDATE routes SET digest=zeroblob(31) WHERE kind='cli_image' AND target='W'",
        "UPDATE routes SET target_wid='unknown' WHERE kind='cli_image'",
        "UPDATE accounts SET verified_at=verified_at+1",
        "UPDATE routes SET route_version=2 WHERE kind='cli_image'",
        "UPDATE routes SET session_version=1 WHERE kind='cli_image'",
        "UPDATE routes SET expires_at=expires_at+1 WHERE kind='cli_image'",
        "UPDATE resources SET principal='invalid' WHERE kind='cli_image'",
        "DELETE FROM resources WHERE kind='cli_image'",
        "DELETE FROM routes WHERE kind='cli_image'",
    ] {
        let tx = tampered.transaction().unwrap();
        assert!(tx.execute(edit, []).unwrap() > 0);
        assert_eq!(verify_image_routes(&tx, ids[0]), Err(Error::Integrity));
        tx.rollback().unwrap();
    }
}

pub(super) fn reject_conflicts(out: &Path, snapshots: &[Frozen<'_>], at: i64, key: &Key) {
    let primary = &snapshots[0];
    let legacy = &snapshots[1];
    let account = [(legacy.target, legacy.account)];
    let rejected = |folder: &Path, item: &Frozen<'_>, at| {
        std::fs::create_dir(folder).unwrap();
        assert!(matches!(
            prepare_stopped_directory(
                folder,
                primary,
                std::slice::from_ref(item),
                &account,
                "issuer",
                at,
                key
            ),
            Err(Error::Invalid | Error::Integrity)
        ));
    };
    rejected(&out.join("overflow"), legacy, i64::MAX);
    // A repeated original, malformed ID, unowned device or deleted
    // identity must fail before the output can be accepted as a directory.
    for (n,edit) in [
        format!("UPDATE cli_agent_images SET id='{}' WHERE published=1",file_id(0)),
        "UPDATE cli_agent_images SET id=upper(id) WHERE published=1".to_string(),
        "UPDATE cli_agent_images SET id=replace(id,'-','') WHERE published=1".to_string(),
        "UPDATE cli_agent_images SET id='not-a-file' WHERE published=1".to_string(),
        format!("UPDATE cli_agent_images SET id='{}' WHERE published=1",Uuid::nil()),
        "UPDATE cli_agent_images SET device_id='missing' WHERE published=1".to_string(),
        "UPDATE devices SET owner_user_id='foreign'".to_string(),
        "UPDATE devices SET workspace_id='foreign'".to_string(),
        "UPDATE external_identities SET revoked_at=1".to_string(),
        "INSERT INTO identity_provider SELECT 2,type,base_url,display_name,external_identity_id,connected,version FROM identity_provider".to_string(),
        "INSERT INTO deleted_subjects(issuer,subject,deleted_at) SELECT issuer,subject,2 FROM external_identities".to_string(),
    ].into_iter().enumerate(){
        let path=out.join(format!("invalid-{n}"));
        std::fs::copy(legacy.path,&path).unwrap();
        Connection::open(&path).unwrap().execute_batch(&edit).unwrap();
        rejected(&out.join(format!("rejected-{n}")),&Frozen{path:&path,target:legacy.target,account:legacy.account},at);
    }
}

pub(super) async fn verify_import(db: &Database, ids: &[Uuid], at: i64, key: &Key) {
    let expected: usize = (0..ids.len())
        .map(|i| expected_resources(i, key).len())
        .sum();
    let sets: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM control.resource_route WHERE wid=$1),
          (SELECT count(*) FROM control.route WHERE wid=$1 AND kind<>'session'),
          (SELECT count(*) FROM control.route r JOIN control.resource_route p USING(wid,kind,digest)
            WHERE r.wid=$1 AND r.kind='cli_image' AND r.route_version=1 AND r.session_version=0
            AND p.principal='cli_image:'||encode(r.digest,'hex')
            AND (extract(epoch FROM r.expires_at)*1000)::bigint=$2)",
    )
    .bind(db.wid)
    .bind(at + 3_600_000)
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert_eq!(sets, (expected as i64, expected as i64, ids.len() as i64));
}

pub(super) async fn verify_expiry_and_isolation(
    db: &Database,
    ids: &[Uuid],
    edge: &PgStore,
    ctx: &WorkspaceContext,
) {
    let fence = ctx.claim(edge, &call()).await.unwrap();
    db.seed(
        edge,
        ctx,
        &fence,
        &format!(
            "UPDATE control.route SET expires_at=clock_timestamp()
        WHERE wid=app.current_wid() AND kind='cli_image' AND target_wid='{}';
        UPDATE control.identity SET revoked_at=clock_timestamp(),version=version+1
        WHERE wid=app.current_wid() AND target_wid='{}';
        INSERT INTO control.identity_effect(wid,id,kind,ref,state,updated_at)
          VALUES(app.current_wid(),'held','delete','{}','unknown',1)",
            ids[1], ids[2], ids[3]
        ),
    )
    .await;
    let mut tx = edge.read(ctx).await.unwrap();
    for i in [1, 2, 100, 200, 300] {
        assert!(matches!(
            tx.resource_route("cli_image", &hash(&file_id(i))).await,
            Err(CoreError::Unauthorized)
        ));
    }
    let held = tx
        .resource_route("cli_image", &hash(&file_id(3)))
        .await
        .unwrap();
    assert!(matches!(
        tx.require_available(held.destination.wid).await,
        Err(CoreError::Busy)
    ));
    for i in [0, 4] {
        let live = tx
            .resource_route("cli_image", &hash(&file_id(i)))
            .await
            .unwrap();
        assert!(live.destination.wid == ids[i]);
        tx.require_available(live.destination.wid).await.unwrap();
    }
}
