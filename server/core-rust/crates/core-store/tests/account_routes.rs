use core_domain::{
    domains::identity::hash,
    site::account::{
        RouteMode, strip_routed_for_mode, unified_session_digest, unified_session_token,
    },
};

#[test]
fn unified_tokens_keep_all_credential_bytes_even_in_canary_builds() {
    let raw = unified_session_token().unwrap();
    assert_eq!(raw.len(), 43);
    assert!(
        raw.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    );
    for label in ["", "nxf1_", "nxc1_", "nxc2_0001_"] {
        let full = format!("{label}{raw}");
        assert_eq!(
            strip_routed_for_mode(&full, &RouteMode::Plain),
            Some(full.as_str())
        );
        assert_eq!(unified_session_digest(&full).unwrap(), hash(&full));
    }
}

#[cfg(feature = "test-support")]
mod pg {
    use super::*;
    use core_domain::{
        CoreError,
        access::Session,
        domains::identity::{Vault, hex, now, sha},
    };
    use core_store::{
        Store, WriteTx,
        domains::identity::{
            AccountClient, AccountRouteState::*, ImportedAccountSession, IssueAccountSession,
            Resource, UpsertAccountRoute,
        },
        postgres::fixture::{Database, call, isolated},
        test_support::workspace,
    };
    use core_wire::{
        domains::identity::Upstream,
        internal::{RouteTarget, Target},
    };
    use uuid::Uuid;

    async fn destination(db: &Database) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
                     VALUES ($1,$2,'shared','shared')",
        )
        .bind(id)
        .bind(id.to_string())
        .execute(&db.admin)
        .await
        .unwrap();
        id
    }

    fn route<'a>(account_wid: Uuid, subject: &'a str) -> UpsertAccountRoute<'a> {
        UpsertAccountRoute {
            issuer: "issuer",
            subject,
            account_wid,
            state: Draining,
            email_sha256: None,
        }
    }

    fn upstream(subject: &str) -> Upstream {
        Upstream {
            cookie: format!("fixture-{subject}"),
            csrf: "csrf".into(),
            subject: subject.into(),
            display_name: "Owner".into(),
            email: None,
            expires_at: now() + 600_000,
            is_internal: false,
        }
    }

    #[tokio::test]
    async fn concurrent_role_provisioning_cannot_mix_shared_and_dedicated_bindings() {
        async fn scenario(db: Database) {
            let login = format!("role_{}", Uuid::new_v4().simple());
            let pool = db.shared_role_pool(&[], &login, 1).await;
            let other = destination(&db).await;
            let shared = "SELECT control.provision_shared($1,$2::text::name)";
            let dedicated = "SELECT control.provision($1,$2::text::name,'runtime')";
            let remove = "SELECT control.unprovision_shared($1,$2::text::name)";
            let mut first = db.admin.begin().await.unwrap();
            sqlx::query(shared)
                .bind(db.wid)
                .bind(&login)
                .execute(&mut *first)
                .await
                .unwrap();
            let mut contender = db.admin.begin().await.unwrap();
            let (conflict, committed) = tokio::join!(
                sqlx::query(dedicated)
                    .bind(other)
                    .bind(&login)
                    .execute(&mut *contender),
                first.commit()
            );
            committed.unwrap();
            let err = conflict.unwrap_err();
            assert_eq!(
                err.as_database_error().and_then(|e| e.code()).as_deref(),
                Some("42501")
            );
            contender.rollback().await.unwrap();
            sqlx::query(shared)
                .bind(other)
                .bind(&login)
                .execute(&db.admin)
                .await
                .unwrap();
            sqlx::query(remove)
                .bind(db.wid)
                .bind(&login)
                .execute(&db.admin)
                .await
                .unwrap();
            assert!(
                sqlx::query(dedicated)
                    .bind(db.wid)
                    .bind(&login)
                    .execute(&db.admin)
                    .await
                    .is_err()
            );

            // A surviving shared mapping still pins both the login and OID.
            let another: String = sqlx::query_scalar("SELECT session_user::text")
                .fetch_one(&db.runtime)
                .await
                .unwrap();
            let err = sqlx::query(
                "INSERT INTO control.shared_principal(login,role_oid,wid,purpose)
                 SELECT $1::text::name,oid,$2,'runtime' FROM pg_roles WHERE rolname=$3",
            )
            .bind(&another)
            .bind(db.wid)
            .bind(&login)
            .execute(&db.admin)
            .await
            .unwrap_err();
            assert_eq!(
                err.as_database_error().and_then(|e| e.code()).as_deref(),
                Some("42501")
            );
            sqlx::query(remove)
                .bind(other)
                .bind(&login)
                .execute(&db.admin)
                .await
                .unwrap();
            sqlx::query(dedicated)
                .bind(db.wid)
                .bind(&login)
                .execute(&db.admin)
                .await
                .unwrap();
            let allowed: (bool, bool, bool) = sqlx::query_as(
                "SELECT control.allowed($1,ARRAY['runtime']),control.allowed($2,ARRAY['runtime']),
                        has_any_column_privilege('control.principal_binding','SELECT,INSERT,UPDATE')"
            ).bind(db.wid).bind(other).fetch_one(&pool).await.unwrap();
            assert_eq!(allowed, (true, false, false));
        }
        isolated(scenario).await;
    }

    #[tokio::test]
    async fn same_local_ids_and_distinct_session_owners() {
        async fn scenario(db: Database) {
            let store = db.edge_store().await;
            let ctx = workspace(db.wid, 1).0;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let a = destination(&db).await;
            let b = destination(&db).await;
            let allowed: bool = sqlx::query_scalar(
                "SELECT has_table_privilege('control.account_sessions','SELECT')
                AND NOT has_table_privilege('control.account_sessions','INSERT')
                AND NOT has_table_privilege('control.account_sessions','UPDATE')
                AND has_table_privilege('control.account_route','SELECT')
                AND NOT has_table_privilege('control.account_route','INSERT')
                AND NOT has_table_privilege('control.account_route','DELETE')",
            )
            .fetch_one(&db.import)
            .await
            .unwrap();
            assert!(allowed);
            assert!(
                sqlx::query("SELECT * FROM control.account_sessions")
                    .execute(&db.runtime)
                    .await
                    .is_err()
            );
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let vault = Vault::new(&[7; 32], None).unwrap();
            let email = hash("shared@example.invalid");
            let old = hash(&format!("nxf1_{}", "a".repeat(43)));
            let other = hash("other");
            let expires = now() + 300_000;
            let owner = upstream("A");
            let cipher = vault.seal(&owner).unwrap();
            let other_cipher = vault.seal(&upstream("B")).unwrap();
            for (wid, subject, digest, secret) in
                [(a, "A", &old, &cipher), (b, "B", &other, &other_cipher)]
            {
                let binding = UpsertAccountRoute {
                    email_sha256: Some(&email),
                    ..route(wid, subject)
                };
                assert_eq!(
                    tx.upsert_account_route(&binding).await.unwrap().route_epoch,
                    1
                );
                tx.import_account_session(
                    wid,
                    ImportedAccountSession {
                        issuer: "issuer",
                        subject,
                        session_id: "same",
                        workspace_id: "default",
                        user_id: "owner",
                        token_hash: digest,
                        protocol: "native-v1",
                        external_identity_id: Some("ext"),
                        upstream_session_ref: Some("identity-session:same"),
                        revocation_mode: "native_status",
                        status_checked_at: Some(4),
                        created_at: 2,
                        expires_at: expires,
                        revoked_at: None,
                        version: 9,
                        ciphertext: Some(secret),
                        client: Some(AccountClient {
                            name: "device",
                            last_seen_at: 5,
                            client_instance_hash: None,
                        }),
                    },
                )
                .await
                .unwrap();
                let found = tx
                    .lookup_account_session_by_digest(digest)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(found.account_wid, wid);
                assert_eq!(found.state, Draining);
                assert_eq!(&found.active.cipher, secret);
                assert_eq!(&found.active.digest, digest);
                assert_eq!(found.active.expires, expires);
                assert_eq!(found.active.last_seen, Some(5));
                assert_eq!(found.active.session.id, "same");
                assert_eq!(found.active.session.version, 9);
            }
            let new = unified_session_digest(&unified_session_token().unwrap()).unwrap();
            let issue = || IssueAccountSession {
                issuer: "issuer",
                upstream: &owner,
                vault: &vault,
                session_id: "new",
                token_hash: &new,
                workspace_id: "default",
                user_id: "owner",
                external_identity_id: "ext",
                expires_at: expires,
                client: None,
            };
            assert!(matches!(
                tx.issue_account_session(a, issue()).await,
                Err(CoreError::Forbidden)
            ));
            assert_eq!(
                tx.set_account_route_state(a, Active)
                    .await
                    .unwrap()
                    .route_epoch,
                2
            );
            assert_eq!(
                tx.set_account_route_state(a, Active)
                    .await
                    .unwrap()
                    .route_epoch,
                2
            );
            assert_eq!(
                tx.upsert_account_route(&UpsertAccountRoute {
                    state: Active,
                    email_sha256: Some(&email),
                    ..route(b, "B")
                })
                .await
                .unwrap()
                .route_epoch,
                2
            );
            assert!(matches!(
                tx.issue_account_session(b, issue()).await,
                Err(CoreError::Forbidden)
            ));
            tx.issue_account_session(a, issue()).await.unwrap();
            assert!(matches!(
                tx.revoke_account_session(a, "new", true, &vault).await,
                Err(CoreError::NotFound)
            ));
            let session = Session {
                id: "same".into(),
                version: 9,
            };
            tx.touch_account_session_seen(a, "same").await.unwrap();
            tx.mark_account_session_checked(a, &session, true)
                .await
                .unwrap();
            tx.revoke_account_session(a, "same", true, &vault)
                .await
                .unwrap();
            assert!(
                tx.lookup_account_session_by_digest(&old)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                tx.lookup_account_session_by_id(a, &session)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                tx.mark_account_session_checked(a, &session, false)
                    .await
                    .is_err()
            );
            tx.commit().await.unwrap();

            let mut read = store.read(&ctx).await.unwrap();
            assert_eq!(
                read.account_routes_by_email_sha256(&email)
                    .await
                    .unwrap()
                    .len(),
                2
            );
            assert_eq!(
                read.list_account_routes(Some(Active)).await.unwrap().len(),
                2
            );
            assert_eq!(
                read.account_route_by_subject("issuer", "A")
                    .await
                    .unwrap()
                    .unwrap()
                    .account_wid,
                a
            );
            assert_eq!(
                read.account_route_by_wid(b).await.unwrap().unwrap().subject,
                "B"
            );
            let s = read
                .lookup_account_session_by_id(b, &session)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(s.active.last_seen, Some(5));
            assert_eq!(s.active.digest, other);
            assert_eq!(s.route_epoch, 2);
            assert!(
                read.lookup_account_session_by_digest(&old)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                read.lookup_account_session_by_digest(&new)
                    .await
                    .unwrap()
                    .is_some()
            );
            let blocked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM control.revocation WHERE wid=$1 AND kind='session' AND digest=decode($2,'hex'))")
                .bind(db.wid).bind(old).fetch_one(&db.admin).await.unwrap();
            assert!(blocked);
        }
        isolated(scenario).await;
    }

    #[tokio::test]
    async fn resource_upgrade_is_scoped_and_never_revives_a_revocation() {
        async fn scenario(db: Database) {
            let store = db.edge_store().await;
            let ctx = workspace(db.wid, 1).0;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let a = destination(&db).await;
            let b = destination(&db).await;
            let legacy = destination(&db).await;
            db.seed_queries(&store,&ctx,&fence,[sqlx::query("INSERT INTO control.identity(wid,issuer,subject,target_wid,verified_at,version)
                VALUES(app.current_wid(),'issuer','A',$1,clock_timestamp(),1)").bind(legacy)]).await;
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.upsert_account_route(&route(a, "A")).await.unwrap();
            tx.upsert_account_route(&route(b, "B")).await.unwrap();
            let expires = now() + 300_000;
            let d = sha(b"device");
            let h = hex(&d);
            let second = sha(b"second");
            tx.register_resource(
                "device",
                &h,
                &Resource {
                    destination: RouteTarget {
                        wid: legacy,
                        target: Target::Legacy,
                    },
                    version: 8,
                    principal: "same".into(),
                },
                expires,
            )
            .await
            .unwrap();
            assert!(
                tx.upsert_account_resource_route(b, "device", &d, "same", expires)
                    .await
                    .is_err()
            );
            assert_eq!(
                tx.upsert_account_resource_route(a, "device", &d, "same", expires)
                    .await
                    .unwrap(),
                9
            );
            assert!(
                tx.upsert_account_resource_route(a, "device", &d, "other", expires)
                    .await
                    .is_err()
            );
            assert_eq!(
                tx.upsert_account_resource_route(a, "device", &d, "same", expires)
                    .await
                    .unwrap(),
                10
            );
            assert!(
                tx.upsert_account_resource_route(b, "device", &d, "same", expires)
                    .await
                    .is_err()
            );
            for kind in [
                "device",
                "device_pair",
                "ext",
                "ext_pair",
                "signal",
                "github",
                "google_oauth",
                "github_oauth",
                "feishu_scan",
                "cli_image",
                "site",
            ] {
                assert_eq!(
                    tx.upsert_account_resource_route(b, kind, &second, "same", expires)
                        .await
                        .unwrap(),
                    1
                );
                let r = tx
                    .lookup_account_resource(kind, &hex(&second))
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(r.account_wid, b);
                assert_eq!(r.state, Draining);
            }
            assert_eq!(
                tx.list_account_resource_digests(a, "device").await.unwrap(),
                [h.clone()]
            );
            assert_eq!(
                tx.list_account_resource_digests(b, "device").await.unwrap(),
                [hex(&second)]
            );
            tx.set_account_route_state(a, Disabled).await.unwrap();
            let r = tx
                .lookup_account_resource("device", &h)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(r.state, Disabled);
            assert_eq!(r.route_epoch, 2);
            assert_eq!(r.resource.version, 10);
            assert_eq!(r.resource.destination.wid, a);
            tx.revoke_resource("device", &h, a).await.unwrap();
            assert!(
                tx.lookup_account_resource("device", &h)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                tx.upsert_account_resource_route(a, "device", &d, "same", expires)
                    .await
                    .is_err()
            );
            tx.commit().await.unwrap();
        }
        isolated(scenario).await;
    }
}
