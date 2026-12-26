use super::*;
use journal::Journal;

struct Stop;
impl Driver for Stop {
    fn execute(&mut self, _: &mut State, _: bool) -> Result<()> {
        Err(Failure::Uncertain)
    }
}

#[test]
fn lost_activation_is_treated_as_a_write() {
    let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
    std::fs::create_dir(&dir).unwrap();
    let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), "a".repeat(64), 7).unwrap();
    s.phase = Phase::RustReady;
    s.next = Step::Activate;
    let mut j = Journal::init(&dir, &s).unwrap();
    assert!(matches!(Journal::resume(&dir), Err(Failure::Locked)));
    assert_eq!(advance(&mut j, &mut s, &mut Stop), Err(Failure::Uncertain));
    drop(j);
    let (mut j, mut s) = Journal::resume(&dir).unwrap();
    assert!(s.pending);
    s.begin_return();
    j.append(&s).unwrap();
    assert_eq!((s.epoch(), s.next), (8, Step::Hold));
    let id = s.rollback_id;
    s.begin_return();
    assert_eq!(s.rollback_id, id);
    drop(j);
    assert_eq!(Journal::read(&dir).unwrap().rollback_id, id);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn public_and_primary_postgres_authority_are_atomic() {
    use core_store::postgres::fixture::isolated;
    use sqlx::Executor;
    isolated(|db| async move {
        let edge: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        let mut state = State::new(db.wid, edge, digest(b"release"), 2).unwrap();
        sqlx::query("UPDATE control.authority SET phase='HOLD'")
            .execute(&db.admin)
            .await
            .unwrap();
        for public in [false, true] {
            postgres::prepare(&db.admin, &state, public).await.unwrap();
            let wid = if public { edge } else { db.wid };
            let key = digest(wid.as_bytes());
            // A transaction-local throwaway import principal exercises real
            // batch checks without modifying the fixture's pinned identities.
            let mut tx = db.admin.begin().await.unwrap();
            let login = format!("switch_test_{}", Uuid::new_v4().simple());
            tx.execute(format!("CREATE ROLE {login} NOLOGIN").as_str())
                .await
                .unwrap();
            sqlx::query("SELECT control.provision($1,$2::text::name,'import')")
                .bind(wid)
                .bind(&login)
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.execute(format!("SET LOCAL SESSION AUTHORIZATION {login}").as_str())
                .await
                .unwrap();
            sqlx::query("SELECT set_config('app.wid',$1,true)")
                .bind(wid.to_string())
                .execute(&mut *tx)
                .await
                .unwrap();
            let batch: Uuid =
                sqlx::query_scalar("SELECT control.start_batch(decode($1,'hex'),'switch-test')")
                    .bind(&key)
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
            sqlx::query("SELECT control.finish_batch($1)")
                .bind(batch)
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.execute("RESET SESSION AUTHORIZATION").await.unwrap();
            sqlx::query("DELETE FROM control.principal WHERE login=$1::text::name")
                .bind(&login)
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.execute(format!("DROP OWNED BY {login}; DROP ROLE {login}").as_str())
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let report = ImportProof {
                cut_id: state.cut_id,
                cut_epoch: 2,
                wid,
                batch,
                snapshot: key.clone(),
                source_hash: key.clone(),
                tables: 1,
                verified_tables: 1,
                mismatches: 0,
                sealed: true,
                ciphertext: true,
                objects: true,
                projections: true,
                chains: true,
            };
            if public {
                state.public = Some(key);
                state.public_import = Some(report)
            } else {
                state.primary = Some(key);
                state.primary_import = Some(report)
            }
        }
        let mut wrong = state.clone();
        wrong.primary_import.as_mut().unwrap().batch = Uuid::new_v4();
        assert_eq!(
            postgres::transition(&db.admin, &wrong, true).await,
            Err(Failure::Import)
        );
        let view = postgres::status(&db.admin, &state).await.unwrap();
        assert_eq!(view.writers.len(), 2);
        assert!(view.writers.iter().all(|row| row.1 == "IMPORTING"));
        for _ in 0..2 {
            postgres::transition(&db.admin, &state, true).await.unwrap();
        }
        assert!(
            postgres::status(&db.admin, &state)
                .await
                .unwrap()
                .writers
                .iter()
                .all(|row| row.1 == "RUST_ACTIVE")
        );
        let mut stale = state.clone();
        stale.cut_epoch = 1;
        assert_eq!(
            postgres::transition(&db.admin, &stale, false).await,
            Err(Failure::Stale)
        );
        postgres::transition(&db.admin, &state, false)
            .await
            .unwrap();
        assert!(
            postgres::status(&db.admin, &state)
                .await
                .unwrap()
                .writers
                .iter()
                .all(|row| row.1 == "FROZEN" && !row.5)
        );
        assert!(postgres::transition(&db.admin, &state, true).await.is_err());
    })
    .await
}
