use super::*;
const SAMPLE: &str = include_str!("../../../../../fixtures/switch/health-v1.json");

pub(super) fn sample() -> (Query, State, Roster, Writers, Value) {
    let fixture: Value = serde_json::from_str(SAMPLE).unwrap();
    let q: Query = serde_json::from_value(fixture["request"].clone()).unwrap();
    let r: Reply = serde_json::from_value(fixture["response"].clone()).unwrap();
    let mut s = State::new(q.wid, q.edge, q.release.clone(), q.cut_epoch).unwrap();
    s.switched = true;
    s.next = Step::Complete;
    s.cut_id = q.cut_id;
    s.boot = q.boot;
    let mut root: RootObservation =
        serde_json::from_value(fixture["request"]["root_observation"].clone()).unwrap();
    root.request_id = Uuid::new_v4();
    let mut req = Query::new(&s, q.listener_pid, root).unwrap();
    assert_ne!(req.request_id, q.request_id);
    req.request_id = q.request_id;
    req.root_observation.request_id = q.request_id;
    assert_eq!(serde_json::to_value(req).unwrap(), fixture["request"]);
    let accounts: Accounts = r
        .accounts
        .iter()
        .map(|a| (a.wid, a.directory.clone()))
        .collect();
    s.set_prepared(accounts).unwrap();
    let roster = Roster {
        active: Accounts::from([(r.accounts[0].wid, r.accounts[0].directory.clone())]),
        held: Accounts::from([(r.accounts[1].wid, r.accounts[1].directory.clone())]),
        retired: 1,
        node_pending: Default::default(),
    };
    (
        q,
        s,
        roster,
        Writers {
            edge: r.edge_fence,
            workspace: r.workspace_fence,
        },
        fixture["response"].clone(),
    )
}

#[test]
fn status_never_uses_temporary_authority_or_relabels_complete() {
    for step in [
        Step::StartPublic,
        Step::ImportPrimary,
        Step::StartPrimary,
        Step::Observe,
        Step::Archive,
        Step::Complete,
    ] {
        assert!(system::readonly("status", step, Traffic::Gateway));
        assert!(!system::readonly("status", step, Traffic::Node));
        assert_eq!(
            system::readonly("probe", step, Traffic::Gateway),
            matches!(step, Step::Archive | Step::Complete)
        );
    }
    let (q, mut s, roster, fences, r) = sample();
    assert!(s.probe_window.is_none());
    let ob = Observation {
        request: &q,
        runners: &runners::Measured::default(),
        s: &s,
        roster: &roster,
        fences,
        sent: 1800000000000,
    };
    let now = 1800000000030;
    let raw = serde_json::to_vec(&r).unwrap();
    let h = ob.verify(&raw, now, Duration::from_millis(30)).unwrap();
    assert_eq!((h.node_tasks, h.node_outbox, h.node_unknown), (3, 2, 1));
    assert_eq!((h.accounted(), roster.retired), (2, 1));
    assert!(h.permit_live);
    assert!(ob.verify(&raw, now, Duration::from_millis(5001)).is_err());
    let duplicate = r.to_string().replacen("{", "{\"version\":1,", 1);
    assert!(
        ob.verify(duplicate.as_bytes(), now, Duration::ZERO)
            .is_err()
    );
    assert!(
        ob.verify(&vec![b' '; MAX_BODY + 1], now, Duration::ZERO)
            .is_err()
    );
    let reject = |v: &Value| {
        assert!(
            ob.verify(&serde_json::to_vec(v).unwrap(), now, Duration::ZERO)
                .is_err()
        )
    };
    for (path, value) in [
        ("/request_id", json!(Uuid::new_v4())),
        ("/boot", json!(Uuid::new_v4())),
        ("/cut_id", json!(Uuid::new_v4())),
        ("/cut_epoch", json!(3)),
        ("/observed_ms", json!(now - 5001)),
        ("/observed_ms", json!(now + 1)),
        ("/measurement/listener_pid", json!(123)),
        ("/measurement/permit_live", json!(false)),
        ("/measurement/wrong_routes", json!(1)),
        ("/measurement/dual_writers", json!(1)),
        ("/edge_fence/owner_boot", json!(q.boot)),
        ("/workspace_fence/epoch", json!(18)),
        ("/primary_status", json!(503)),
        ("/accounts/0/directory", json!("1".repeat(64))),
        ("/accounts/1/state", json!("retired")),
        ("/accounts/2/wid", json!(q.wid)),
        ("/accounts/1", r["accounts"][0].clone()),
    ] {
        let mut wrong = r.clone();
        *wrong.pointer_mut(path).unwrap() = value;
        reject(&wrong);
    }
    let mut bad = r.clone();
    bad["accounts"].as_array_mut().unwrap().pop();
    reject(&bad);
    let mut bad = r.clone();
    bad["accounts"].as_array_mut().unwrap().swap(1, 2);
    reject(&bad);
    let mut bad = r.clone();
    bad["measurement"]["untrusted"] = json!(1);
    reject(&bad);
    let mut bad = r.clone();
    bad.as_object_mut().unwrap().remove("workspace_fence");
    reject(&bad);
    let mut bad = r.clone();
    bad["op"] = json!("open");
    reject(&bad);
    s.begin_return();
    assert!(Query::new(&s, q.listener_pid, q.root_observation).is_err());
}

#[test]
fn hold_requires_an_explicit_null_fence_and_a_measured_503() {
    let (mut q, mut s, roster, mut fences, mut r) = sample();
    q.root_observation.workspace_pid = None;
    s.next = Step::StartPublic;
    fences.workspace = None;
    r["primary_status"] = json!(503);
    r["workspace_fence"] = Value::Null;
    r["measurement"]["workspace"] = json!("disabled");
    r["measurement"]["primary_writer"] = json!("hold");
    let ob = Observation {
        request: &q,
        runners: &runners::Measured::default(),
        s: &s,
        roster: &roster,
        fences,
        sent: 1800000000000,
    };
    let check = |v: &Value| {
        ob.verify(
            &serde_json::to_vec(v).unwrap(),
            1800000000030,
            Duration::ZERO,
        )
    };
    assert_eq!(check(&r).unwrap().primary_writer, Traffic::Hold);
    r.as_object_mut().unwrap().remove("workspace_fence");
    assert!(check(&r).is_err());
    r["workspace_fence"] = Value::Null;
    r["primary_status"] = json!(200);
    assert!(check(&r).is_err());
}

#[tokio::test]
async fn status_requires_both_live_pg_fences_and_exact_cut() {
    core_store::postgres::fixture::isolated(|db|async move{
        let edge:Uuid=sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1").bind(db.wid).fetch_one(&db.admin).await.unwrap();
        let mut s=State::new(db.wid,edge,digest(b"live"),2).unwrap();
        s.switched=true;
        s.next=Step::StartPublic;
        sqlx::query("UPDATE control.authority SET phase='HOLD'").execute(&db.admin).await.unwrap();
        postgres::prepare(&db.admin,&s).await.unwrap();
        assert!(writers(&db.admin,&s,Permit::Gateway).await.is_err());
        for id in [edge,db.wid]{
            let boot=Uuid::new_v4();
            sqlx::query("UPDATE control.authority SET phase='RUST_ACTIVE',owner_boot=$1,epoch=1 WHERE wid=$2")
                .bind(boot).bind(id).execute(&db.admin).await.unwrap();
            sqlx::query("INSERT INTO control.lease VALUES ($1,$2,1,clock_timestamp()+interval '15 seconds')")
                .bind(id).bind(boot).execute(&db.admin).await.unwrap();
            if id==edge{
                let w=writers(&db.admin,&s,Permit::Gateway).await.unwrap();
                assert_eq!(w.edge.owner_boot,boot);
                assert!(w.workspace.is_none());
                assert!(writers(&db.admin,&s,Permit::Workspace).await.is_err());
            }
        }
        s.next=Step::Complete;
        let ok=writers(&db.admin,&s,Permit::Workspace).await.unwrap();
        assert!(ok.workspace.is_some());
        assert!(writers(&db.admin,&s,Permit::Gateway).await.is_err());
        let mut wrong=s.clone();
        wrong.cut_epoch+=1;
        assert!(writers(&db.admin,&wrong,Permit::Workspace).await.is_err());
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1")
            .bind(edge).execute(&db.admin).await.unwrap();
        assert!(writers(&db.admin,&s,Permit::Workspace).await.is_err());
        let offline=sqlx::postgres::PgPoolOptions::new().connect_lazy_with((*db.admin.connect_options()).clone());
        offline.close().await;
        assert!(writers(&offline,&s,Permit::Workspace).await.is_err());
    }).await;
}

#[test]
fn sample_scope_is_explicit_and_never_upgrades_status() {
    let (mut q, mut s, roster, fences, mut reply) = sample();
    let at = 1800000000030;
    let check = |q: &Query, s: &State, r: &Value| {
        Observation {
            request: q,
            runners: &runners::Measured::default(),
            s,
            roster: &roster,
            fences,
            sent: at - 30,
        }
        .verify(
            &serde_json::to_vec(r).unwrap(),
            at,
            Duration::from_millis(30),
        )
    };
    let id = Uuid::new_v4();
    reply["sample_id"] = Value::Null;
    assert!(check(&q, &s, &reply).is_err());
    reply["sample_id"] = json!(id);
    assert!(check(&q, &s, &reply).is_err());
    s.primary = Some(digest(b"manifest"));
    q.root_observation.sample_id = Some(id);
    assert!(check(&q, &s, &reply).is_err());
    q.root_observation.resources = Some(Resources {
        snapshot: s.primary.clone().unwrap(),
        legacy_primary_handles: 0,
        usage: BTreeMap::from([("edge_connections".into(), 1)]),
        limits: BTreeMap::from([("edge_connections".into(), 2)]),
    });
    assert!(check(&q, &s, &reply).is_err()); // Complete never publishes.
    s.next = Step::Observe;
    assert!(check(&q, &s, &reply).is_err()); // no durable intent
    s.pending = true;
    check(&q, &s, &reply).unwrap();
    let mut invalid = reply.clone();
    invalid.as_object_mut().unwrap().remove("sample_id");
    assert!(check(&q, &s, &invalid).is_err());
    invalid["sample_id"] = json!(Uuid::new_v4());
    assert!(check(&q, &s, &invalid).is_err());
    for (field, v) in [
        ("gateway_pid", json!(123)),
        ("node_pid", json!(q.listener_pid)),
        ("workspace_pid", Value::Null),
        ("postgres_pid", json!(0)),
        ("observed_ms", json!(at - 5001)),
        ("dual_writers", json!(1)),
        ("request_id", json!(Uuid::new_v4())),
        ("legacy_primary_handles", json!(1)),
        ("sample_id", json!(q.request_id)),
    ] {
        let mut wire = serde_json::to_value(&q).unwrap();
        wire["root_observation"][field] = v;
        let bad: Query = serde_json::from_value(wire).unwrap();
        assert!(check(&bad, &s, &reply).is_err(), "{field}");
    }
    q.root_observation
        .resources
        .as_mut()
        .unwrap()
        .usage
        .insert("edge_connections".into(), 3);
    assert!(check(&q, &s, &reply).is_err());
}

#[test]
fn sampling_counts_discovery_and_never_renews_the_overall_deadline() {
    let run = Instant::now();
    let first = SampleTime {
        run,
        start: run,
        observed_ms: now(),
    };
    let at = |ms| run + Duration::from_millis(ms);
    // 4.7 seconds spent discovering processes and reading the roster leave
    // only 300 ms to get the answer, even before the first HTTP exchange.
    assert_eq!(first.remaining(at(4700)), Ok(Duration::from_millis(300)));
    assert!(first.remaining(at(5000)).is_err());
    let refreshed = SampleTime {
        run,
        start: at(5200),
        observed_ms: first.observed_ms + 5200,
    };
    assert_eq!(
        refreshed.remaining(at(5210)),
        Ok(Duration::from_millis(1790))
    );
    assert!(refreshed.remaining(at(5000)).is_err());
    assert!(refreshed.remaining(at(7000)).is_err());
    assert!(refreshed.remaining(at(7001)).is_err());
}
