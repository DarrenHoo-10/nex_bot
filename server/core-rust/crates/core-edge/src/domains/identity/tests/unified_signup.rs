use super::*;
use core_store::postgres::{Permit, PgStore};
use core_wire::internal::{RouteEnvelope, RouteTarget, Target};
use std::sync::atomic::{AtomicBool, Ordering};

async fn signup_fixture(db: &Database, fail_first: bool) -> (Fixture, sqlx::PgPool, String) {
    sqlx::query("UPDATE control.workspace SET legacy_key='edge' WHERE wid=$1")
        .bind(db.wid)
        .execute(&db.admin)
        .await
        .unwrap();
    let existing: Uuid =
        sqlx::query_scalar("SELECT wid FROM control.workspace WHERE legacy_key='two'")
            .fetch_one(&db.admin)
            .await
            .unwrap();
    let login = format!("test_shared_{}", Uuid::new_v4().simple());
    let pool = db.shared_role_pool(&[existing], &login, 2).await;
    // Only the fixture's SET SESSION AUTHORIZATION connections can use it.
    sqlx::query(&format!("ALTER ROLE {login} LOGIN CONNECTION LIMIT 0"))
        .execute(&db.admin)
        .await
        .unwrap();
    let (listener, addr) = socket().await;
    let fail = Arc::new(AtomicBool::new(fail_first));
    let admin = Router::new().fallback(move |req: Request| {
        let fail = fail.clone();
        async move {
            let headers = req.headers();
            let proof = Proof::decode(
                headers[ENVELOPE].to_str().unwrap(),
                headers[SIGNATURE].to_str().unwrap(),
            )
            .unwrap();
            let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).unwrap();
            let path = format!("/internal/admin/workspaces/{}/provision", env.wid);
            key(6)
                .verify(
                    proof.signed(),
                    &env,
                    RouteTarget {
                        wid: env.wid,
                        target: Target::Workspace,
                    },
                    1,
                    &path,
                )
                .unwrap();
            assert_eq!(req.method(), "POST");
            assert_eq!(req.uri().path(), path);
            assert_eq!(env.route, format!("POST {path}"));
            assert!(env.session_id.is_none() && env.session_version.is_none());
            assert!(to_bytes(req.into_body(), 0).await.is_ok());
            Json(json!({"wid":env.wid,"epoch":1,"ready":!fail.swap(false,Ordering::SeqCst)}))
        }
    });
    let backend = Backend::new(Endpoint::Loopback(addr), key(6), 2).unwrap();
    let mut f = fixture_with_signup(
        db,
        Arc::new(Dependencies),
        None,
        true,
        None,
        &[("GET", "/api/thing/{id}")],
        Some(&[9; 32]),
        true,
        Some((backend, login.clone())),
    )
    .await;
    f.servers.push(serve(listener, admin));
    (f, pool, login)
}

fn register() -> Request {
    req(
        "/api/auth/register",
        "",
        Some(json!({
            "email":" New@example.org ", "code":"123456", "password":"synthetic", "autoLogin":true
        })),
    )
}

fn claim<'a>(provider: &'a Provider, login: &'a str, subject: &'a str) -> UnifiedSignup<'a> {
    UnifiedSignup {
        provider,
        subject,
        email_sha256: None,
        runtime_login: login,
        display_name: "Signup",
        workspace_epoch: 1,
    }
}

#[tokio::test]
async fn concurrent_signups_share_the_runtime_but_only_reuse_the_same_subject() {
    isolated(|db| async move {
        let (f, _pool, login) = signup_fixture(&db, false).await;
        let mut first = f.g.write(&call()).await.unwrap();
        let provider = first.provider().await.unwrap();
        let winner = first
            .provision_unified_signup(claim(&provider, &login, "a"))
            .await
            .unwrap();

        // Hold the first allocation open through a complete unrelated signup.
        let mut other = f.g.write(&call()).await.unwrap();
        let independent = other
            .provision_unified_signup(claim(&provider, &login, "b"))
            .await
            .unwrap();
        assert_ne!(independent.account_wid, winner.account_wid);
        other.commit().await.unwrap();

        let mut replay = f.g.write(&call()).await.unwrap();
        let (same, committed) = tokio::join!(
            replay.provision_unified_signup(claim(&provider, &login, "a")),
            first.commit()
        );
        committed.unwrap();
        let same = same.unwrap();
        assert_eq!(same.account_wid, winner.account_wid);
        assert!(same.signup_pending);
        replay.commit().await.unwrap();
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.workspace WHERE legacy_key LIKE 'unified:%'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(count, 2);
    })
    .await;
}

#[tokio::test]
async fn deletion_wins_on_either_side_of_the_signup_insert() {
    isolated(|db| async move {
        let (f, pool, login) = signup_fixture(&db, false).await;
        let provider = f.g.read().await.unwrap().provider().await.unwrap();
        let locator = |subject: &str, wid| Locator {
            issuer: provider.base.clone(),
            subject: subject.to_owned(),
            wid,
            session: Session {
                id: "old".into(),
                version: 1,
            },
        };
        let mut deleted = f.g.write(&call()).await.unwrap();
        deleted
            .tombstone(&locator("gone", Uuid::new_v4()))
            .await
            .unwrap();
        // A tombstone for a different subject cannot stall provisioning.
        let mut first = f.g.write(&call()).await.unwrap();
        let route = first
            .provision_unified_signup(claim(&provider, &login, "pending"))
            .await
            .unwrap();
        let mut late = f.g.write(&call()).await.unwrap();
        let (rejected, committed) = tokio::join!(
            late.provision_unified_signup(claim(&provider, &login, "gone")),
            deleted.commit()
        );
        committed.unwrap();
        assert!(matches!(rejected, Err(CoreError::Forbidden)));
        drop(late);

        // The opposite order must retire the pending route in the same
        // transaction as the tombstone, without a second activation.
        let mut delete = f.g.write(&call()).await.unwrap();
        let pending = locator("pending", route.account_wid);
        let (removed, committed) = tokio::join!(delete.tombstone(&pending), first.commit());
        committed.unwrap();
        removed.unwrap();
        delete.commit().await.unwrap();
        let can_activate: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.unified_workspace_manifest($1,1))",
        )
        .bind(route.account_wid)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!can_activate);

        let mut check = f.g.write(&call()).await.unwrap();
        let rows = check.list_account_routes(None).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, AccountRouteState::Disabled);
        assert_eq!(rows[0].route_epoch, route.route_epoch + 1);
        assert!(
            !check
                .finish_unified_signup(route.account_wid)
                .await
                .unwrap()
        );
        assert!(
            check
                .set_account_route_state(route.account_wid, AccountRouteState::Active)
                .await
                .is_err()
        );
        assert!(matches!(
            check
                .provision_unified_signup(claim(&provider, &login, "pending"))
                .await,
            Err(CoreError::Forbidden)
        ));
    })
    .await;
}

#[tokio::test]
async fn unified_registration_seeds_one_fenced_runtime_and_scopes_onboarding() {
    async fn scenario(db: Database) {
        let (f, pool, login) = signup_fixture(&db, false).await;
        let (_, reply) = run(&f.public, register(), 201).await;
        assert_eq!(reply["needsNickname"], true);
        let token = reply["token"].as_str().unwrap();
        let route =
            f.g.read()
                .await
                .unwrap()
                .account_route_by_subject(&f.g.provider.base, "new")
                .await
                .unwrap()
                .unwrap();
        assert_eq!(route.email_sha256, Some(hash("new@example.org")));
        assert!(!route.signup_pending);
        let wid = route.account_wid;
        let mut tx = f.g.write(&call()).await.unwrap();
        let provider = tx.provider().await.unwrap();
        let retry = tx
            .provision_unified_signup(UnifiedSignup {
                provider: &provider,
                subject: "new",
                email_sha256: None,
                runtime_login: &login,
                display_name: "changed",
                workspace_epoch: 1,
            })
            .await
            .unwrap();
        assert_eq!(retry.account_wid, wid);
        assert_eq!(retry.email_sha256, route.email_sha256);
        tx.commit().await.unwrap();
        let allowed: bool = sqlx::query_scalar("SELECT control.allowed($1,ARRAY['runtime'])")
            .bind(wid)
            .fetch_one(&db.edge)
            .await
            .unwrap();
        assert!(!allowed);
        let restricted: bool = sqlx::query_scalar(
            "SELECT NOT has_function_privilege(
                'control.provision_unified_signup(uuid,text,text,text,text,uuid,bigint,text,bigint)','EXECUTE')
                AND NOT has_any_column_privilege('control.account_route','INSERT')
                AND NOT has_any_column_privilege('control.account_sessions','INSERT')
                AND NOT has_any_column_privilege('control.signup_subject_state','SELECT,INSERT,UPDATE')
                AND NOT has_any_column_privilege('control.principal_binding','SELECT,INSERT,UPDATE')"
        ).fetch_one(&db.import).await.unwrap();
        assert!(restricted);
        let (cut_id, core, public, can_initialize): (Uuid, String, String, bool) =
            sqlx::query_as("SELECT * FROM control.unified_workspace_manifest($1,1)")
                .bind(wid)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(can_initialize);
        assert_eq!(public, "public");
        PgStore::from_shared_pool(
            pool,
            Permit {
                wid,
                cut_id,
                cut_epoch: 1,
                revoked: CancellationToken::new(),
            },
        )
        .await
        .unwrap()
        .pin_shared_workspace(&hash(&format!("unified:{wid}")), &core)
        .await
        .unwrap();
        let (_, status) = run(&f.public, req("/api/auth/status", token, None), 200).await;
        assert_eq!(status["account"]["needsNickname"], true);
        let (_, profile) = run(
            &f.public,
            req("/api/user/nickname", token, Some(json!({"nickname":"New"}))),
            200,
        )
        .await;
        assert_eq!(profile["needsNickname"], false);
        assert_eq!(profile["quota"]["used"], 0);
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn rejected_claims_never_allocate_workspace_metadata() {
    isolated(|db| async move {
        let (f, _, login) = signup_fixture(&db, false).await;
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        db.seed_queries(
            &f.g.store,
            &f.g.ctx,
            &fence,
            [sqlx::query(
                "INSERT INTO control.deleted_subjects VALUES(app.current_wid(),$1,'gone',1)",
            )
            .bind(&f.g.provider.base)],
        )
        .await;
        for (subject, runtime_login) in [
            ("gone", login.as_str()),
            ("old", &login),
            ("new", "unbound"),
        ] {
            let mut tx = f.g.write(&call()).await.unwrap();
            let provider = tx.provider().await.unwrap();
            let result = tx
                .provision_unified_signup(UnifiedSignup {
                    provider: &provider,
                    subject,
                    email_sha256: None,
                    runtime_login,
                    display_name: "Signup",
                    workspace_epoch: 1,
                })
                .await;
            assert!(matches!(result, Err(CoreError::Forbidden)));
        }
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.workspace WHERE legacy_key LIKE 'unified:%'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(count, 0);
    })
    .await;
}

#[tokio::test]
async fn only_confirmed_registration_can_create_a_missing_route() {
    isolated(|db| async move {
        let (f, _, _) = signup_fixture(&db, false).await;
        f.counts.apple_enabled.store(true, Ordering::SeqCst);
        let start = |data| req("/api/auth/start", "", Some(data));
        let respond = |step| req("/api/auth/respond", "", Some(step));
        let (_, mut apple) = run(&f.public, start(json!({"method":"apple"})), 200).await;
        apple["identityToken"] = json!("a.b.c");
        apple["choice"] = json!("register");
        run(&f.public, respond(apple), 409).await;
        assert!(
            f.g.read()
                .await
                .unwrap()
                .list_account_routes(None)
                .await
                .unwrap()
                .is_empty()
        );

        let (_, mut sms) = run(
            &f.public,
            start(json!({"method":"sms","account":"+1234567890"})),
            200,
        )
        .await;
        sms["code"] = json!("123456");
        f.counts.resume.notify_one();
        let (_, mut choice) = run(&f.public, respond(sms), 200).await;
        assert_eq!(choice["status"], "choose_account");
        choice["choice"] = json!("register");
        f.counts.resume.notify_one();
        let (_, login) = run(&f.public, respond(choice), 200).await;
        assert_eq!(login["needsNickname"], true);
        let routes =
            f.g.read()
                .await
                .unwrap()
                .list_account_routes(None)
                .await
                .unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].subject, "new");
        assert!(routes[0].email_sha256.is_none());
    })
    .await;
}

#[tokio::test]
async fn failed_activation_cannot_issue_and_password_retry_uses_the_pending_wid() {
    isolated(|db| async move {
        let (f, _, _) = signup_fixture(&db, true).await;
        let (headers, _) = run(&f.public, register(), 503).await;
        assert!(!headers.contains_key("set-cookie"));
        let mut read = f.g.read().await.unwrap();
        let pending = read
            .account_route_by_subject(&f.g.provider.base, "new")
            .await
            .unwrap()
            .unwrap();
        assert!(pending.signup_pending);
        assert!(
            read.list_account_session_digests(pending.account_wid)
                .await
                .unwrap()
                .is_empty()
        );
        drop(read);
        let (_, mut step) = run(
            &f.public,
            req(
                "/api/auth/start",
                "",
                Some(json!({"account":"new@example.org"})),
            ),
            200,
        )
        .await;
        step["password"] = json!("synthetic");
        let (_, login) = run(&f.public, req("/api/auth/respond", "", Some(step)), 200).await;
        assert_eq!(login["needsNickname"], true);
        let mut read = f.g.read().await.unwrap();
        let routes = read.list_account_routes(None).await.unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].account_wid, pending.account_wid);
        assert!(!routes[0].signup_pending);
    })
    .await;
}
