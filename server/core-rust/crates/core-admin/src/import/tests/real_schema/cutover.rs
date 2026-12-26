//! Domain tables for D23/D25 aren't in this baseline. Use the mirror for the
//! import and the actual PostgreSQL activation and outbox recovery. This does
//! not authorize enabling a domain's scheduler without its own recovery test.
use super::*;
use core_store::{
    Store, WriteTx,
    postgres::fixture::{Database, call},
    test_support::workspace,
};

#[tokio::test]
async fn passive_cli_history_survives_import_and_shared_boot_without_work() {
    async fn scenario(db: Database) {
        let copy = CopyDb::new("
            CREATE TABLE devices(id TEXT PRIMARY KEY,status TEXT);
            INSERT INTO devices VALUES('retired','revoked');
            CREATE TABLE cli_agent_abandoned_starts(op_id TEXT PRIMARY KEY,device_id TEXT,session_key TEXT,stopped INTEGER);
            INSERT INTO cli_agent_abandoned_starts VALUES('a','retired','session',0),('b','deleted',NULL,0);
            CREATE TABLE cli_agent_supervision_actions(id TEXT PRIMARY KEY,status TEXT,reason TEXT);
            INSERT INTO cli_agent_supervision_actions VALUES('a','sent','unknown'),('b','sent','triage:fixture');
            CREATE TABLE cli_team_reviews(implementer TEXT PRIMARY KEY,run_id TEXT,phase TEXT,action TEXT,pending_phase TEXT);
            INSERT INTO cli_team_reviews VALUES('a','r','waiting',NULL,NULL),('b','r','implementing',NULL,NULL),
              ('c','r','reviewing',NULL,NULL),('d','r','fixing',NULL,NULL),
              ('e','r','needs_decision',NULL,'fixing'),('f','r','needs_decision',NULL,NULL);
            CREATE TABLE cli_team_tasks(id TEXT PRIMARY KEY,status TEXT);
            CREATE TABLE cli_team_mail(id TEXT PRIMARY KEY,status TEXT,outbox_id TEXT,hold_reason TEXT);
            INSERT INTO cli_team_mail VALUES('m','read','o','uncertain');
            CREATE TABLE cli_agent_outbox(id TEXT PRIMARY KEY,status TEXT);
            INSERT INTO cli_agent_outbox VALUES('o','uncertain');");
        let mut mirror = Mirror::default();
        let maps = mirror.inspect(&copy.0);
        db.phase("IMPORTING").await;
        db.admin.execute(mirror.ddl.as_str()).await.unwrap();
        db.admin.execute(PROVISION).await.unwrap();
        let mut plan = plan(db.wid);
        plan.seal = true;
        let report = run(&db, &copy, &maps, &plan).await.unwrap();
        assert_eq!(
            (report.inserted, report.checked, report.filtered),
            (13, 13, 0)
        );
        assert!(report.sealed);
        assert_passive(&db).await;
        db.phase("RUST_ACTIVE").await;
        let ctx = workspace(db.wid, 1).0;
        let store = db.fresh_store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        assert_eq!(tx.recover_effects().await.unwrap(), 0);
        tx.commit().await.unwrap();
        assert_passive(&db).await;
    }
    isolated(scenario).await;
}

async fn assert_passive(db: &Database) {
    let totals: (i64,i64,i64,i64,i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM app.tasks),(SELECT count(*) FROM app.s_cli_team_tasks),
                (SELECT count(*) FROM app.s_cli_team_mail),(SELECT count(*) FROM app.s_cli_agent_outbox),
                (SELECT count(*) FROM app.outbox)"
    ).fetch_one(&db.admin).await.unwrap();
    assert_eq!(totals, (0, 0, 1, 1, 0));
    let intact: bool = sqlx::query_scalar("
        SELECT (SELECT count(*) FROM app.s_cli_agent_abandoned_starts WHERE stopped=0)=2
           AND (SELECT count(*) FROM app.s_cli_team_reviews WHERE action IS NULL)=6
           AND (SELECT count(*) FROM app.s_cli_agent_supervision_actions WHERE status='sent')=2
           AND EXISTS(SELECT FROM app.s_cli_team_mail m JOIN app.s_cli_agent_outbox o ON m.wid=o.wid AND m.outbox_id=o.id
                      WHERE m.status='read' AND o.status='uncertain')")
        .fetch_one(&db.admin).await.unwrap();
    assert!(intact);
}
