use super::*;
use journal::Journal;

struct Stop;
impl Driver for Stop {
    fn execute(&mut self, _: &mut State, _: bool) -> Result<()> {
        Err(Failure::Uncertain)
    }
}

#[test]
fn unclassified_primary_activation_error_never_begins_a_return() {
    let dir = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), "a".repeat(64), 7).unwrap();
    s.next = Step::ActivatePrimary;
    s.switched = true;
    let mut j = Journal::init(dir.path(), &s).unwrap();
    for _ in 0..2 {
        assert_eq!(drive(&mut j, &mut s, &mut Stop), Err(Failure::Uncertain));
        assert!(s.pending && s.rollback_id.is_none());
        assert_eq!(s.next, Step::ActivatePrimary);
    }
}

#[test]
fn lost_activation_is_treated_as_a_write() {
    let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
    std::fs::create_dir(&dir).unwrap();
    let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), "a".repeat(64), 7).unwrap();
    s.phase = Phase::Stopped;
    s.next = Step::ActivatePublic;
    let mut j = Journal::init(&dir, &s).unwrap();
    assert!(matches!(Journal::resume(&dir), Err(Failure::Locked)));
    assert_eq!(advance(&mut j, &mut s, &mut Stop), Err(Failure::Uncertain));
    drop(j);
    let (mut j, mut s) = Journal::resume(&dir).unwrap();
    assert!(s.pending);
    s.begin_return();
    j.append(&s).unwrap();
    assert_eq!((s.epoch(), s.next), (8, Step::StopAll));
    assert!(s.switched);
    let id = s.rollback_id;
    s.begin_return();
    assert_eq!(s.rollback_id, id);
    drop(j);
    assert_eq!(Journal::read(&dir).unwrap().rollback_id, id);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn public_precedes_primary_and_both_freeze_atomically() {
    use core_store::postgres::fixture::isolated;
    use sqlx::Executor;
    isolated(|db| async move {
        let edge: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        let mut state = State::new(db.wid, edge, digest(b"release"), 2).unwrap();
        state.pg_system_id = Some(
            sqlx::query_scalar("SELECT system_identifier FROM pg_control_system()")
                .fetch_one(&db.admin)
                .await
                .unwrap(),
        );
        db.admin
            .execute(
                "CREATE TABLE control.analyze_sample AS SELECT i FROM generate_series(1,3000) i;
            CREATE TABLE app.analyze_sample AS SELECT i FROM generate_series(1,3000) i",
            )
            .await
            .unwrap();
        sqlx::query("UPDATE control.authority SET phase='HOLD'")
            .execute(&db.admin)
            .await
            .unwrap();
        postgres::analysis_preflight(&db.admin).await.unwrap();
        postgres::prepare(&db.admin, &state).await.unwrap();
        use postgres::Change::*;
        state.primary = Some(digest(b"snapshot"));
        assert_eq!(
            postgres::transition(&db.admin, &state, Primary).await,
            Err(Failure::SingleWriter)
        );
        for public in [true, false] {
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
                snapshot: state.primary.clone().unwrap(),
                source_hash: if public {
                    key.clone()
                } else {
                    digest(b"frozen primary")
                },
                prepared_hash: (!public).then(|| key.clone()),
                tables: 1,
                verified_tables: 1,
                mismatches: 0,
                sealed: true,
                ciphertext: true,
                objects: true,
                projections: true,
                chains: true,
            };
            let mut malformed = report.clone();
            malformed.prepared_hash = public.then(|| key.clone());
            assert_eq!(malformed.check(&state, public), Err(Failure::Import));
            if public {
                state.public_import = Some(report);
                assert_eq!(
                    postgres::transition(&db.admin, &state, Public).await,
                    Err(Failure::Statistics)
                );
                let proof = postgres::analyze(&db.admin, &state, true, 60_000)
                    .await
                    .unwrap();
                println!(
                    "public ANALYZE {} tables {}ms",
                    proof.tables, proof.elapsed_ms
                );
                state.public_analysis = Some(proof);
                let mut stale = state.clone();
                stale.public_analysis.as_mut().unwrap().started_us = i64::MAX;
                assert_eq!(
                    postgres::transition(&db.admin, &stale, Public).await,
                    Err(Failure::Statistics)
                );
                postgres::transition(&db.admin, &state, Public)
                    .await
                    .unwrap();
                postgres::transition(&db.admin, &state, Public)
                    .await
                    .unwrap();
            } else {
                state.primary_import = Some(report);
                assert_eq!(
                    postgres::transition(&db.admin, &state, Primary).await,
                    Err(Failure::Statistics)
                );
                let proof = postgres::analyze(&db.admin, &state, false, 600_000)
                    .await
                    .unwrap();
                println!(
                    "primary ANALYZE {} tables {}ms",
                    proof.tables, proof.elapsed_ms
                );
                state.primary_analysis = Some(proof);
                let mut other = state.clone();
                other.primary_analysis = state.public_analysis.clone();
                assert_eq!(
                    postgres::transition(&db.admin, &other, Primary).await,
                    Err(Failure::Statistics)
                );
                sqlx::query(
                    "SELECT pg_stat_reset_single_table_counters('app.analyze_sample'::regclass)",
                )
                .execute(&db.admin)
                .await
                .unwrap();
                assert_eq!(
                    postgres::transition(&db.admin, &state, Primary).await,
                    Err(Failure::Statistics)
                );
                state.primary_analysis = Some(
                    postgres::analyze(&db.admin, &state, false, 600_000)
                        .await
                        .unwrap(),
                );
            }
        }
        let mut wrong = state.clone();
        wrong.primary_import.as_mut().unwrap().batch = Uuid::new_v4();
        assert_eq!(
            postgres::transition(&db.admin, &wrong, Primary).await,
            Err(Failure::Import)
        );
        let view = postgres::status(&db.admin, &state).await.unwrap();
        assert_eq!(view.writers.len(), 2);
        assert!(view.writers.iter().all(|row| row.1
            == if row.0 == edge {
                "RUST_ACTIVE"
            } else {
                "IMPORTING"
            }));
        for _ in 0..2 {
            postgres::transition(&db.admin, &state, Primary)
                .await
                .unwrap();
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
            postgres::transition(&db.admin, &stale, Freeze).await,
            Err(Failure::Stale)
        );
        postgres::transition(&db.admin, &state, Freeze)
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
        assert!(
            postgres::transition(&db.admin, &state, Primary)
                .await
                .is_err()
        );
    })
    .await
}

#[tokio::test]
async fn controller_role_requires_bypassrls_and_permission_error_is_never_offline() {
    use core_store::postgres::fixture::isolated;
    use sqlx::{
        Executor,
        postgres::{PgConnectOptions, PgPoolOptions},
    };
    isolated(|db| async move {
        let edge: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        let system_id: i64 =
            sqlx::query_scalar("SELECT system_identifier FROM pg_control_system()")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let mut state = State::new(db.wid, edge, digest(b"release"), 2).unwrap();
        state.pg_system_id = Some(system_id);

        let edge_ev = digest(b"edge-seal");
        let work_ev = digest(b"work-seal");
        {
            let mut tx = db.admin.begin().await.unwrap();
            sqlx::query("SET LOCAL session_replication_role = 'replica'")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("UPDATE control.authority SET phase='FROZEN', cut_id=$1, cut_epoch=$2 WHERE wid IN ($3,$4)")
                .bind(state.cut_id)
                .bind(state.cut_epoch as i64)
                .bind(edge)
                .bind(db.wid)
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO control.protection_commit(wid,cut_id,operation_id,event_id,sealed) VALUES($1,$2,'op-e',$3,true)",
            )
            .bind(edge)
            .bind(state.cut_id)
            .bind(&edge_ev)
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO app.protection_commit(wid,cut_id,operation_id,event_id,sealed) VALUES($1,$2,'op-w',$3,true)",
            )
            .bind(db.wid)
            .bind(state.cut_id)
            .bind(&work_ev)
            .execute(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }

        let role = format!("switch_ctrl_{}", Uuid::new_v4().simple());
        let pass = format!("p_{}", Uuid::new_v4().simple());
        let db_name = db.admin.connect_options().get_database().unwrap().to_owned();
        db.admin
            .execute(format!("CREATE ROLE {role} LOGIN NOBYPASSRLS PASSWORD '{pass}'").as_str())
            .await
            .unwrap();
        let grant_sql = format!(
            "GRANT CONNECT ON DATABASE \"{db_name}\" TO {role};
             GRANT USAGE ON SCHEMA app, control TO {role};
             GRANT SELECT ON control.authority, control.lease, control.protection_commit,
                             control.identity_effect, app.sync_head, app.protection_commit, app.tasks, app.outbox TO {role};"
        );
        db.admin.execute(grant_sql.as_str()).await.unwrap();

        let admin_opts = db.admin.connect_options();
        let ctrl_opts = PgConnectOptions::new()
            .host(admin_opts.get_host())
            .port(admin_opts.get_port())
            .database(&db_name)
            .username(&role)
            .password(&pass);
        let ctrl_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(ctrl_opts)
            .await
            .unwrap();

        // Reproduces P1-4: without BYPASSRLS, seals() and status() hit SQLSTATE 42501
        // and MUST surface Failure::InvalidConfig instead of degrading to Ok(None)/offline.
        let r_seals_before = postgres::seals(&ctrl_pool, &state).await;
        let r_status_before = postgres::status(&ctrl_pool, &state).await;

        // Grant read-only BYPASSRLS and verify both seals() and status() succeed.
        db.admin
            .execute(format!("ALTER ROLE {role} BYPASSRLS").as_str())
            .await
            .unwrap();
        let r_seals_after = postgres::seals(&ctrl_pool, &state).await;
        let r_status_after = postgres::status(&ctrl_pool, &state).await;
        db.admin.execute(format!("GRANT SELECT ON control.import_chunk TO {role}").as_str()).await.unwrap();
        let missing_maintain=postgres::analysis_preflight(&ctrl_pool).await;
        db.admin.execute(format!("GRANT MAINTAIN ON ALL TABLES IN SCHEMA app,control TO {role}").as_str()).await.unwrap();
        let can_analyze=postgres::analysis_preflight(&ctrl_pool).await;

        ctrl_pool.close().await;
        db.admin
            .execute(format!("DROP OWNED BY {role}; DROP ROLE {role}").as_str())
            .await
            .unwrap();

        assert_eq!(r_seals_before, Err(Failure::InvalidConfig));
        assert_eq!(r_status_before.err(), Some(Failure::InvalidConfig));

        assert_eq!(missing_maintain,Err(Failure::Statistics));
        assert_eq!(can_analyze,Ok(()));
        let seals = r_seals_after.unwrap();
        assert_eq!(seals.edge.get(&edge_ev).map(String::as_str), Some("op-e"));
        assert_eq!(seals.workspace.get(&work_ev).map(String::as_str), Some("op-w"));
        let view = r_status_after.unwrap();
        assert_eq!(view.writers.len(), 2);
        assert!(view.writers.iter().all(|row| row.1 == "FROZEN"));
    })
    .await
}

#[tokio::test]
async fn freeze_after_only_the_public_writer_started_is_atomic() {
    core_store::postgres::fixture::isolated(|db| async move {
        let edge: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        let s = State::new(db.wid, edge, digest(b"release"), 2).unwrap();
        sqlx::query("UPDATE control.authority SET phase='HOLD'")
            .execute(&db.admin)
            .await
            .unwrap();
        postgres::prepare(&db.admin, &s).await.unwrap();
        sqlx::query("UPDATE control.authority SET phase='RUST_ACTIVE' WHERE wid=$1")
            .bind(edge)
            .execute(&db.admin)
            .await
            .unwrap();
        let mut wrong = s.clone();
        wrong.cut_id = Uuid::new_v4();
        assert_eq!(
            postgres::transition(&db.admin, &wrong, postgres::Change::Freeze).await,
            Err(Failure::Stale)
        );
        for _ in 0..2 {
            postgres::transition(&db.admin, &s, postgres::Change::Freeze)
                .await
                .unwrap();
            assert!(
                postgres::status(&db.admin, &s)
                    .await
                    .unwrap()
                    .writers
                    .iter()
                    .all(|row| row.1 == "FROZEN" && !row.5)
            );
        }
    })
    .await;
}

#[tokio::test]
async fn frozen_target_evicts_registered_writers_without_disconnect_of_controller() {
    use sqlx::{Connection, Executor, PgConnection};
    core_store::postgres::fixture::isolated(|db| async move {
        // The fixture normally emulates roles with SET SESSION AUTHORIZATION.
        // pg_stat_activity records the original login, so open actual logins
        // for these four disposable principals to exercise the production join.
        let opts=db.admin.connect_options();
        let name=opts.get_database().unwrap();
        let id = name.strip_prefix("test_core_").expect("isolated fixture database");
        assert_eq!(Uuid::parse_str(id).unwrap().simple().to_string(), id);
        let mut clients=Vec::new();
        let mut pids=Vec::new();
        for purpose in ["runtime","edge","shadow","import"] {
            let login=format!("{name}_{purpose}");
            let password=Uuid::new_v4().simple().to_string();
            db.admin.execute(format!("ALTER ROLE {login} LOGIN PASSWORD '{password}'; GRANT CONNECT ON DATABASE {name} TO {login}").as_str()).await.unwrap();
            let mut client=PgConnection::connect_with(&opts.as_ref().clone().username(&login).password(&password)).await.unwrap();
            pids.push(sqlx::query_scalar::<_,i32>("SELECT pg_backend_pid()").fetch_one(&mut client).await.unwrap());
            clients.push(client);
        }
        let mut admin=db.admin.acquire().await.unwrap();
        let admin_pid=sqlx::query_scalar::<_,i32>("SELECT pg_backend_pid()").fetch_one(&mut *admin).await.unwrap();
        db.admin.execute("UPDATE control.authority SET phase='FROZEN'").await.unwrap();
        postgres::disconnect_writers(&db.admin).await.unwrap();
        let alive:Vec<i32>=sqlx::query_scalar("SELECT pid FROM pg_stat_activity WHERE datname=current_database() AND (pid=ANY($1) OR pid=$2)")
            .bind(pids).bind(admin_pid).fetch_all(&mut *admin).await.unwrap();
        assert_eq!(alive,vec![admin_pid]);
        for mut client in clients {assert!(client.execute("SELECT 1").await.is_err());}
    }).await;
}

#[test]
fn installer_observation_does_not_create_or_update_handoff_files() {
    let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    assert!(!installation_in_progress(root.path()).unwrap());
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"r"), 1).unwrap();
    let mut j = Journal::init(root.path(), &s).unwrap();
    for (step, returned, preserved, expected) in [
        (Step::Backup, false, false, true),
        (Step::Complete, false, false, true),
        (Step::Complete, true, false, true),
        (Step::Complete, true, true, false),
    ] {
        s.next = step;
        s.switched = true;
        s.rollback_id = returned.then(Uuid::new_v4);
        s.preserved = preserved;
        j.append(&s).unwrap();
        let file = root.path().join("handoff.db");
        let old = files::hash(&file).unwrap();
        assert_eq!(installation_in_progress(root.path()).unwrap(), expected);
        assert_eq!(files::hash(&file).unwrap(), old);
    }
}

#[test]
fn probe_window_is_durable_before_launch_and_survives_replay_workspace_reboot_and_return() {
    struct Launch<'a> {
        root: &'a Path,
        ops: mac::tests::FakeOps,
        lost: bool,
    }
    impl Driver for Launch<'_> {
        fn execute(&mut self, s: &mut State, replay: bool) -> Result<()> {
            let committed = Journal::read(self.root)?;
            assert!(committed.pending);
            assert_eq!(committed.next, s.next);
            assert_eq!(committed.probe_window, s.probe_window);
            if s.next == Step::StartPublic {
                assert!(committed.probe_window.is_some());
                assert_eq!(replay, self.lost);
            }
            self.ops.run(s)?;
            if s.next == Step::StartPublic && !self.lost {
                self.lost = true;
                return Err(Failure::Uncertain);
            }
            Ok(())
        }
    }
    let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let root = tmp.path();
    let mut launch = Launch {
        root,
        ops: mac::tests::FakeOps::new(),
        lost: false,
    };
    let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"r"), 7).unwrap();
    s.phase = Phase::Stopped;
    s.next = Step::ActivatePublic;
    let mut j = Journal::init(root, &s).unwrap();
    advance(&mut j, &mut s, &mut launch).unwrap();
    assert_eq!(s.next, Step::StartPublic);
    assert!(Journal::read(root).unwrap().probe_window.is_none());
    let before = now();
    assert_eq!(
        advance(&mut j, &mut s, &mut launch),
        Err(Failure::Uncertain)
    );
    let pinned = s.probe_window.unwrap();
    assert_eq!(
        (pinned.cut_id, pinned.cut_epoch, pinned.boot),
        (s.cut_id, s.epoch(), s.boot)
    );
    assert!((before..=now()).contains(&pinned.opened_ms));
    assert_eq!(pinned.probe_deadline_ms - pinned.opened_ms, 900_000);
    drop(j);
    let (mut j, mut s) = Journal::resume(root).unwrap();
    while s.next != Step::Complete {
        launch.ops.reboot();
        advance(&mut j, &mut s, &mut launch).unwrap();
        assert_eq!(s.probe_window, Some(pinned));
    }
    rollback(&mut j, &mut s).unwrap();
    assert_ne!(s.boot, pinned.boot);
    assert_eq!(s.epoch(), pinned.cut_epoch + 1);
    while s.next != Step::Complete {
        advance(&mut j, &mut s, &mut launch).unwrap();
        assert_eq!(s.probe_window, Some(pinned));
    }
    let next = State::new(s.wid, s.edge, s.release.clone(), s.epoch() + 1).unwrap();
    j.append(&next).unwrap();
    assert!(Journal::read(root).unwrap().probe_window.is_none());
    let (_, tip, rows) = Journal::export_chain(root).unwrap();
    journal::verify_chain(&rows, &tip).unwrap();
}

#[test]
fn probe_window_rejects_misbinding_extension_removal_and_recreation() {
    let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let root = tmp.path();
    let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"r"), 1).unwrap();
    s.next = Step::StartPublic;
    s.switched = true;
    let mut j = Journal::init(root, &s).unwrap();
    s.intent();
    let valid = s.probe_window.unwrap();
    for invalid in [
        None,
        Some(ProbeWindow {
            host_boot: None,
            ..valid
        }),
        Some(ProbeWindow {
            host_boot: Some(Uuid::nil()),
            ..valid
        }),
        Some(ProbeWindow {
            boot: Uuid::new_v4(),
            ..valid
        }),
        Some(ProbeWindow {
            cut_id: Uuid::new_v4(),
            ..valid
        }),
        Some(ProbeWindow {
            cut_epoch: 2,
            ..valid
        }),
        Some(ProbeWindow {
            probe_deadline_ms: valid.opened_ms,
            ..valid
        }),
        Some(ProbeWindow {
            probe_deadline_ms: valid.opened_ms + 900_001,
            ..valid
        }),
    ] {
        s.probe_window = invalid;
        assert_eq!(j.append(&s), Err(Failure::Journal));
    }
    // Even an expired original deadline may be read for cleanup. No restart
    // may extend it by one millisecond, including in the exported chain.
    let expired = ProbeWindow {
        opened_ms: valid.opened_ms - 901_000,
        probe_deadline_ms: valid.opened_ms - 1_000,
        ..valid
    };
    s.probe_window = Some(expired);
    j.append(&s).unwrap();
    drop(j);
    let (mut j, mut s) = Journal::resume(root).unwrap();
    assert_eq!(s.probe_window, Some(expired));
    for changed in [
        None,
        Some(valid),
        Some(ProbeWindow {
            probe_deadline_ms: expired.probe_deadline_ms - 1,
            ..expired
        }),
    ] {
        let mut forged = s.clone();
        forged.probe_window = changed;
        assert_eq!(j.append(&forged), Err(Failure::Journal));
    }
    rollback(&mut j, &mut s).unwrap();
    assert_eq!(s.probe_window, Some(expired));
    let (_, tip, mut rows) = Journal::export_chain(root).unwrap();
    s.probe_window = Some(valid);
    let body = serde_json::to_string(&s).unwrap();
    let checksum = digest(format!("{tip}\n{body}").as_bytes());
    rows.push(journal::ChainRow {
        n: rows.len() as i64 + 1,
        body,
        checksum: checksum.clone(),
    });
    assert!(matches!(
        journal::verify_chain(&rows, &checksum),
        Err(Failure::Journal)
    ));
}
