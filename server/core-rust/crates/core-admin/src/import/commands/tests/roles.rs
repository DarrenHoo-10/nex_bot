use super::*;

// Run the installer itself. Only the isolated database name, generated role
// namespace, transport check and the installer's normal parameters vary.
const GRANTS: &str = include_str!("../../../site/setup/grants.sql");

// Run both production checks on the same grants and on the same mutations.
// Only the fixture's randomized login namespace and the installation IDs vary.
async fn installer_check(db: &Database, role: &str) -> String {
    let (edge, _) = scopes(db).await;
    include_str!("../../../site/setup/verify.sql")
        .replace("nex_", role.strip_suffix("controller").unwrap())
        .replace("@MAIN@", &db.wid.to_string())
        .replace("@EDGE@", &edge.to_string())
        .replace("@KEY@", &digest(br#"["issuer","fixture"]"#))
        .replace("@CORE@", "public")
}

async fn accepts(db: &Database, check: &str) -> bool {
    sqlx::query_scalar(check)
        .fetch_one(&db.admin)
        .await
        .unwrap()
}

pub(super) async fn controlled<F: Future<Output = ()> + Send + 'static>(
    case: impl FnOnce(Database, PgPool, String) -> F + Send + 'static,
) {
    installed(false, case).await;
}

async fn installed<F: Future<Output = ()> + Send + 'static>(
    importer_first: bool,
    case: impl FnOnce(Database, PgPool, String) -> F + Send + 'static,
) {
    isolated(move |mut db| async move {
        let admin=db.admin.clone();
        let name:String=sqlx::query_scalar("SELECT current_database()").fetch_one(&admin).await.unwrap();
        assert!((name.starts_with("core_test_") || name.starts_with("test_core_")) && name.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'_'));
        let prefix=format!("ct{}_",Uuid::new_v4().simple());
        let edge=Uuid::new_v4();
        // Remove only the generic fixture's initial scope metadata. The site
        // installer must provision both scopes and all principals itself.
        admin.execute("DELETE FROM control.principal; DELETE FROM control.authority; DELETE FROM control.workspace").await.unwrap();
        let mut grants=GRANTS.to_owned();
        if importer_first {
            let edge_call="SELECT control.provision('@EDGE@','nex_edge','edge');";
            let import_call="SELECT control.provision('@EDGE@','nex_import_edge','import');";
            assert!(grants.find(edge_call).unwrap() < grants.find(import_call).unwrap());
            grants=grants.replace(import_call,"").replace(edge_call,&format!("{import_call}\n{edge_call}"));
        }
        let script=grants.replace("nex_core",&name).replace("nex_",&prefix)
            .replace("inet_server_addr() IS NOT NULL",
              "coalesce(inet_server_addr() NOT IN (inet '127.0.0.1',inet '::1'),false)")
            .replace("@MAIN@",&db.wid.to_string()).replace("@EDGE@",&edge.to_string())
            .replace("@KEY@",&digest(br#"["issuer","fixture"]"#)).replace("@CORE@","public");
        admin.execute(script.as_str()).await.expect("site installation grants");
        let role=format!("{prefix}controller");
        let pool=as_login(&admin,&role);
        let cleanup=pool.clone();
        let installed=admin.clone();
        let namespace=prefix.clone();
        let done=tokio::spawn(async move {
            db.import=as_login(&installed,&format!("{namespace}import_workspace"));
            db.runtime=as_login(&installed,&format!("{namespace}workspace"));
            db.edge=as_login(&installed,&format!("{namespace}edge"));
            sqlx::query("UPDATE control.authority SET cut_id=$1").bind(db.cut).execute(&installed).await.unwrap();
            case(db,pool,role).await
        }).await;
        cleanup.close().await;
        let logins:Vec<String>=sqlx::query_scalar(
            "SELECT quote_ident(rolname) FROM pg_roles WHERE starts_with(rolname::text,$1)")
            .bind(prefix).fetch_all(&admin).await.unwrap();
        assert!(!logins.is_empty());
        let names=logins.join(",");
        admin.execute(format!("DROP OWNED BY {names}; DROP ROLE {names}").as_str()).await.unwrap();
        done.unwrap()
    }).await;
}

pub(super) async fn edge_import(db: &Database, edge: Uuid) -> PgPool {
    let login: String = sqlx::query_scalar(
        "SELECT login::text FROM control.principal WHERE purpose='import' AND wid=$1",
    )
    .bind(edge)
    .fetch_one(&db.admin)
    .await
    .unwrap();
    as_login(&db.admin, &login)
}

#[tokio::test]
async fn only_site_signal_lease_and_cut_column_grants_are_accepted() {
    controlled(|db, control, role| async move {
        let mut session = control.acquire().await.unwrap();
        verify_control_role(&mut session).await.unwrap();
        for permission in [
            "pg_signal_backend",
            "DELETE ON control.lease",
            "UPDATE(phase) ON control.authority",
            "UPDATE(cut_id) ON control.authority",
            "UPDATE(cut_epoch) ON control.authority",
            "UPDATE(owner_boot) ON control.authority",
        ] {
            db.admin
                .execute(format!("REVOKE {permission} FROM {role}").as_str())
                .await
                .unwrap();
            assert!(
                verify_control_role(&mut session).await.is_err(),
                "{permission}"
            );
            db.admin
                .execute(format!("GRANT {permission} TO {role}").as_str())
                .await
                .unwrap();
            verify_control_role(&mut session).await.unwrap();
        }
        db.admin
            .execute(format!("GRANT UPDATE ON control.authority TO {role}").as_str())
            .await
            .unwrap();
        assert!(verify_control_role(&mut session).await.is_err());
    })
    .await;
}

#[tokio::test]
async fn privileged_or_writable_control_is_refused() {
    controlled(|db, control, role| async move {
        let (edge, system) = scopes(&db).await;
        let dir = Folder::new();
        let r = parsed(&request(&dir.0, db.cut, db.wid, edge, system));
        db.admin
            .execute("UPDATE control.authority SET phase='HOLD',cut_epoch=0")
            .await
            .unwrap();
        let accounts = BTreeMap::new();
        assert!(
            database::check(&db.admin, &r, Action::Preflight, &accounts)
                .await
                .is_err()
        );
        for grant in [
            "INSERT ON app.users",
            "UPDATE(status) ON app.users",
            "DELETE ON control.import_batch",
            "DELETE ON control.authority",
            "UPDATE ON control.lease",
            "UPDATE(epoch) ON control.authority",
            "UPDATE(first_write_at) ON control.authority",
            "pg_read_all_data",
            "TRUNCATE ON control.authority",
            "CREATE ON SCHEMA app",
        ] {
            db.admin
                .execute(format!("GRANT {grant} TO {role}").as_str())
                .await
                .unwrap();
            assert!(
                database::check(&control, &r, Action::Preflight, &accounts)
                    .await
                    .is_err(),
                "{grant}"
            );
            db.admin
                .execute(format!("REVOKE {grant} FROM {role}").as_str())
                .await
                .unwrap();
        }
        assert_eq!(
            database::check(&control, &r, Action::Preflight, &accounts).await,
            Ok(Batch::Empty)
        );
    })
    .await;
}

#[tokio::test]
async fn extra_update_delete_or_truncate_privileges_block_import() {
    controlled(|db, control, _| async move {
        let role: String = sqlx::query_scalar("SELECT session_user::text")
            .fetch_one(&db.import)
            .await
            .unwrap();
        let dst = Destination {
            control,
            importer: db.import.clone(),
        };
        let layout = registry().primary;
        dst.permissions(db.wid, &layout).await.unwrap();
        for grant in ["UPDATE(status)", "DELETE", "TRUNCATE"] {
            db.admin
                .execute(format!("GRANT {grant} ON app.users TO {role}").as_str())
                .await
                .unwrap();
            assert!(dst.permissions(db.wid, &layout).await.is_err(), "{grant}");
            db.admin
                .execute(format!("REVOKE {grant} ON app.users FROM {role}").as_str())
                .await
                .unwrap();
        }
    })
    .await;
}

#[tokio::test]
async fn disabled_workspace_used_authority_and_foreign_principal_are_residue() {
    controlled(|db,control,controller|async move{
        let (edge,system)=scopes(&db).await;
        let dir=Folder::new();
        let [before,public,_]=fixture(&dir.0,db.cut,db.wid,edge,system);
        let legacy=add_legacy(&db,"frozen").await;
        let frozen=BTreeMap::from([(legacy,digest(br#"["issuer","frozen"]"#))]);
        let mut before=before;
        let mut public=public;
        before["accounts"]=json!(frozen);
        public["accounts"]=json!(frozen);
        db.admin.execute("UPDATE control.authority SET phase='HOLD',cut_epoch=0").await.unwrap();
        sqlx::query("UPDATE control.workspace SET status='deleted' WHERE wid=$1").bind(legacy).execute(&db.admin).await.unwrap();
        assert!(database::check(&control,&parsed(&before),Action::Preflight,&frozen).await.is_err());
        db.admin.execute("UPDATE control.workspace SET status='active'").await.unwrap();
        assert_eq!(database::check(&control,&parsed(&before),Action::Preflight,&frozen).await,Ok(Batch::Empty));
        sqlx::query("INSERT INTO control.authority(wid,phase,epoch,cut_id,cut_epoch) VALUES($1,'RUST_ACTIVE',1,$2,0)")
            .bind(legacy).bind(db.cut).execute(&db.admin).await.unwrap();
        assert!(database::check(&control,&parsed(&before),Action::Preflight,&frozen).await.is_err());
        sqlx::query("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1 WHERE wid<>$1").bind(legacy).execute(&db.admin).await.unwrap();
        assert!(database::check(&control,&parsed(&public),Action::Public,&frozen).await.is_err());
        sqlx::query("UPDATE control.authority SET phase='NODE_ACTIVE',epoch=0 WHERE wid=$1").bind(legacy).execute(&db.admin).await.unwrap();
        assert!(database::check(&control,&parsed(&public),Action::Public,&frozen).await.is_err());
        // Keep a real but unrelated principal. 1018 validates the login/OID pair
        // before the residue check can inspect the extra mapping.
        let rejected=sqlx::query("INSERT INTO control.principal(login,role_oid,wid,purpose) VALUES('no_such_fixture_login',0,$1,'shadow')")
            .bind(legacy).execute(&db.admin).await.unwrap_err();
        assert_eq!(rejected.as_database_error().unwrap().code().as_deref(),Some("42501"));
        // The fixture drops all roles under its generated prefix after the case.
        let login=format!("{}foreign_shadow",controller.strip_suffix("controller").unwrap());
        db.admin.execute(format!("CREATE ROLE {login} NOLOGIN").as_str()).await.unwrap();
        let foreign=sqlx::query("INSERT INTO control.principal(login,role_oid,wid,purpose)
            SELECT rolname,oid,$1,'shadow' FROM pg_roles WHERE rolname=$2::text::name")
            .bind(legacy).bind(login).execute(&db.admin).await.unwrap();
        assert_eq!(foreign.rows_affected(),1);
        assert!(database::check(&control,&parsed(&public),Action::Public,&frozen).await.is_err());
    }).await;
}

pub(super) async fn register(db: &Database, edge: Uuid, revoked: Option<Uuid>) -> Uuid {
    let mut tx = db.edge.begin().await.unwrap();
    sqlx::query("SELECT set_config('app.wid',$1,true)")
        .bind(edge.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let boot = Uuid::new_v4();
    let epoch: i64 = sqlx::query_scalar("SELECT control.claim($1,1,$2)")
        .bind(db.cut)
        .bind(boot)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SELECT control.bind_writer($1,1,$2,$3)")
        .bind(db.cut)
        .bind(boot)
        .bind(epoch)
        .execute(&mut *tx)
        .await
        .unwrap();
    let new: Uuid = sqlx::query_scalar("SELECT control.allocate_legacy($1)")
        .bind(digest(br#"["issuer","new-registration"]"#))
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO control.identity(wid,issuer,subject,target_wid,verified_at,version) VALUES($1,'issuer','new-registration',$2,now(),1)")
        .bind(edge).bind(new).execute(&mut *tx).await.unwrap();
    // Exercise both a frozen account being revoked after public import and
    // a new account registering and then revoking during the same cut.
    sqlx::query("UPDATE control.identity SET revoked_at=now(),version=version+1 WHERE wid=$1 AND target_wid=$2")
        .bind(edge).bind(revoked.unwrap_or(new)).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    new
}

#[tokio::test]
async fn doctor_rejects_extra_or_missing_privileges_on_installed_roles() {
    async fn run(db: Database, control: PgPool, role: String) {
        let mut staging = db.import.acquire().await.unwrap();
        sqlx::query("CREATE TEMP TABLE import_stage(id int)")
            .execute(&mut *staging)
            .await
            .unwrap();
        let mut conn = control.acquire().await.unwrap();
        verify_control_role(&mut conn).await.unwrap();
        let import: String = sqlx::query_scalar(
            "SELECT login::text FROM control.principal WHERE wid=$1 AND purpose='import'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        let sequence:String=sqlx::query_scalar("SELECT oid::regclass::text FROM pg_class WHERE relnamespace='control'::regnamespace AND relkind='S' ORDER BY oid LIMIT 1").fetch_one(&db.admin).await.unwrap();
        let database: String = sqlx::query_scalar("SELECT current_database()")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        let gateway: String = sqlx::query_scalar(
            "SELECT login::text FROM control.principal WHERE wid<>$1 AND purpose='import'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        let live: String =
            sqlx::query_scalar("SELECT login::text FROM control.principal WHERE purpose='edge'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let verify = installer_check(&db, &role).await;
        assert!(accepts(&db, &verify).await);
        db.admin
            .execute("ALTER TABLE app.assistant_memory_versions DISABLE TRIGGER memory_refs_insert")
            .await
            .unwrap();
        assert_eq!(verify_control_role(&mut conn).await, Err(Error::Database));
        db.admin
            .execute("ALTER TABLE app.assistant_memory_versions ENABLE TRIGGER memory_refs_insert")
            .await
            .unwrap();
        verify_control_role(&mut conn).await.unwrap();
        // Keep the required access throughout. Only the right to delegate it changes.
        for (login, grant) in [
            (
                &gateway,
                "SELECT(tenant_key) ON control.feishu_router_inbox",
            ),
            (&gateway, "INSERT(open_id) ON control.feishu_group_members"),
            (&live, "UPDATE ON control.feishu_sends"),
            (&live, "DELETE ON control.feishu_handoffs"),
            (&role, "SELECT ON control.feishu_account_codes"),
            (&role, "SELECT(app_id) ON control.shared_feishu_apps"),
            (&role, "MAINTAIN ON control.feishu_private_chats"),
        ] {
            let add = format!("GRANT {grant} TO {login} WITH GRANT OPTION");
            let undo = format!("REVOKE GRANT OPTION FOR {grant} FROM {login}");
            db.admin.execute(add.as_str()).await.unwrap();
            assert!(!accepts(&db, &verify).await, "{add}");
            assert_eq!(
                verify_control_role(&mut conn).await,
                Err(Error::Database),
                "{add}"
            );
            db.admin.execute(undo.as_str()).await.unwrap();
            assert!(accepts(&db, &verify).await, "{undo}");
            verify_control_role(&mut conn).await.unwrap();
        }
        let everyone = "PUBLIC".to_string();
        let runtime = format!("{}workspace", role.strip_suffix("controller").unwrap());
        for (login, grant, required) in [
            (&runtime, "SELECT ON app.assistant_memory_refs", true),
            (
                &runtime,
                "UPDATE(ref_hash) ON app.assistant_memory_refs_short",
                false,
            ),
            (
                &runtime,
                "EXECUTE ON FUNCTION app.memory_source_hash(text)",
                true,
            ),
            (&import, "INSERT ON app.assistant_memory_refs", false),
            (
                &gateway,
                "INSERT(ref_hash) ON app.assistant_memory_refs_short",
                false,
            ),
            (
                &everyone,
                "INSERT(wid) ON app.assistant_memory_refs_long",
                false,
            ),
            (
                &import,
                "EXECUTE ON FUNCTION app.memory_source_hash(text)",
                true,
            ),
            (
                &gateway,
                "EXECUTE ON FUNCTION app.memory_source_hash(text)",
                false,
            ),
            (
                &role,
                "EXECUTE ON FUNCTION app.memory_source_hash(text)",
                false,
            ),
            (
                &everyone,
                "EXECUTE ON FUNCTION app.memory_source_hash(text)",
                false,
            ),
            (&live, "UPDATE ON control.feishu_handoffs", true),
            (&live, "DELETE ON control.shared_feishu_apps", true),
            (&role, "MAINTAIN ON control.feishu_private_chats", true),
            (&role, "SELECT ON control.feishu_account_codes", true),
            (&gateway, "SELECT(wid) ON control.feishu_handoffs", false),
            (
                &gateway,
                "INSERT(wid) ON control.feishu_private_chats",
                false,
            ),
            (&import, "SELECT(wid) ON control.feishu_group_claims", false),
            (
                &import,
                "INSERT(wid) ON control.feishu_group_members",
                false,
            ),
            (&everyone, "SELECT(wid) ON control.feishu_sends", false),
            (
                &everyone,
                "INSERT(wid) ON control.shared_feishu_apps",
                false,
            ),
            (
                &import,
                "EXECUTE ON FUNCTION app.session_metadata(text,jsonb)",
                true,
            ),
            (
                &gateway,
                "EXECUTE ON FUNCTION app.session_metadata(text,jsonb)",
                false,
            ),
            (
                &role,
                "EXECUTE ON FUNCTION app.session_metadata(text,jsonb)",
                false,
            ),
            (
                &import,
                "EXECUTE ON FUNCTION app.library_automatic_content(uuid,text)",
                false,
            ),
            (
                &import,
                "EXECUTE ON FUNCTION app.library_retire_matters(uuid,text[],boolean)",
                false,
            ),
            (
                &gateway,
                "EXECUTE ON FUNCTION app.chat_group_execution(text)",
                false,
            ),
            (&gateway, "SELECT ON control.feishu_sends", false),
            (&import, "SELECT ON control.feishu_private_chats", false),
            (&gateway, "SELECT ON control.feishu_handoffs", false),
            (&gateway, "SELECT ON control.shared_feishu_apps", true),
            (&import, "SELECT ON control.shared_feishu_apps", false),
            (
                &role,
                "EXECUTE ON FUNCTION control.start_batch(bytea,text)",
                false,
            ),
            (
                &role,
                "EXECUTE ON FUNCTION control.allocate_legacy(text)",
                false,
            ),
            (&role, "UPDATE(checksum) ON public._sqlx_migrations", false),
            (
                &role,
                "EXECUTE ON FUNCTION control.freeze(uuid,uuid,bigint)",
                true,
            ),
            (&role, "SELECT ON app.users", true),
            (&role, "MAINTAIN ON control.lease", true),
            (&role, &*format!("SELECT ON SEQUENCE {sequence}"), true),
            (&import, "INSERT ON control.workspace", false),
            (&import, "INSERT ON control.authority", false),
            (&import, "INSERT(login) ON control.principal", false),
            (&import, "INSERT ON control.import_batch", false),
            (&import, "TRUNCATE ON public._sqlx_migrations", false),
            (
                &import,
                "EXECUTE ON FUNCTION control.provision(uuid,name,text)",
                false,
            ),
            (
                &import,
                "EXECUTE ON FUNCTION control.claim(uuid,bigint,uuid)",
                false,
            ),
            (&import, &*format!("USAGE ON SEQUENCE {sequence}"), false),
            (&import, &*format!("UPDATE ON SEQUENCE {sequence}"), false),
            (&import, "INSERT ON app.users", true),
            (&import, "SELECT ON control.bot_table_policy", true),
            (
                &import,
                "EXECUTE ON FUNCTION control.start_batch(bytea,text)",
                true,
            ),
        ] {
            let add = format!("GRANT {grant} TO {login}");
            let remove = format!("REVOKE {grant} FROM {login}");
            let (change, undo) = if required {
                (&remove, &add)
            } else {
                (&add, &remove)
            };
            db.admin.execute(change.as_str()).await.unwrap();
            assert!(verify_control_role(&mut conn).await.is_err(), "{change}");
            let check_install = grant.contains("feishu") || grant.contains("memory_");
            if check_install {
                assert!(!accepts(&db, &verify).await, "{change}");
            }
            db.admin.execute(undo.as_str()).await.unwrap();
            assert!(verify_control_role(&mut conn).await.is_ok(), "{undo}");
            if check_install {
                assert!(accepts(&db, &verify).await, "{undo}");
            }
        }
        // Membership gives the W importer the public importer's rights.
        db.admin
            .execute(format!("GRANT {gateway} TO {import}").as_str())
            .await
            .unwrap();
        assert!(
            sqlx::query_scalar::<_, bool>(
                "SELECT has_table_privilege($1::text::name,'control.shared_feishu_apps','SELECT')"
            )
            .bind(&import)
            .fetch_one(&db.admin)
            .await
            .unwrap()
        );
        assert!(verify_control_role(&mut conn).await.is_err());
        assert!(!accepts(&db, &verify).await);
        db.admin
            .execute(format!("REVOKE {gateway} FROM {import}").as_str())
            .await
            .unwrap();
        verify_control_role(&mut conn).await.unwrap();
        for login in [&role, &import] {
            for scope in [String::new(), format!(" IN DATABASE {database}")] {
                db.admin
                    .execute(
                        format!("ALTER ROLE {login}{scope} SET statement_timeout='1s'").as_str(),
                    )
                    .await
                    .unwrap();
                assert!(verify_control_role(&mut conn).await.is_err());
                db.admin
                    .execute(format!("ALTER ROLE {login}{scope} RESET statement_timeout").as_str())
                    .await
                    .unwrap();
            }
        }
        for attr in ["BYPASSRLS", "CREATEROLE", "CREATEDB", "REPLICATION"] {
            db.admin
                .execute(format!("ALTER ROLE {import} {attr}").as_str())
                .await
                .unwrap();
            assert!(verify_control_role(&mut conn).await.is_err(), "{attr}");
            db.admin
                .execute(format!("ALTER ROLE {import} NO{attr}").as_str())
                .await
                .unwrap();
        }
        verify_control_role(&mut conn).await.unwrap();
    }
    controlled(run).await;
}

#[tokio::test]
async fn feishu_grants_are_independent_of_provision_order_and_repeated_provisioning() {
    for importer_first in [true, false] {
        installed(importer_first, |db, control, role| async move {
            let verify = installer_check(&db, &role).await;
            assert!(accepts(&db, &verify).await);
            let mut conn=control.acquire().await.unwrap();
            verify_control_role(&mut conn).await.unwrap();
            let roles:Vec<(Uuid,String,String)> = sqlx::query_as(
                "SELECT wid,login::text,purpose FROM control.principal WHERE purpose IN ('edge','import')
                 ORDER BY purpose DESC, wid")
                .fetch_all(&db.admin).await.unwrap();
            assert_eq!(roles.len(),3);
            for reverse in [false,true] {
                for idx in 0..roles.len() {
                    let (wid,login,purpose)=&roles[if reverse {roles.len()-1-idx} else {idx}];
                    sqlx::query("SELECT control.provision($1,$2::text::name,$3)")
                        .bind(wid).bind(login).bind(purpose).execute(&db.admin).await.unwrap();
                }
                verify_control_role(&mut conn).await.unwrap();
                assert!(accepts(&db, &verify).await);
            }
            // Same real sealing transition as site_peers.py. Exercise partial and
            // complete closure without opening peers or touching a service.
            let (edge, _) = scopes(&db).await;
            let gateway = edge_import(&db, edge).await;
            db.admin.execute("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1")
                .await.unwrap();
            for (wid, importer) in [(edge, &gateway), (db.wid, &db.import)] {
                importer.execute(format!(
                    "BEGIN; SET LOCAL app.wid='{wid}'; SELECT control.finish_batch(
                     control.start_batch(decode(repeat('11',32),'hex'),'fixture')); COMMIT;"
                ).as_str()).await.unwrap();
                let pending: bool = sqlx::query_scalar(
                    "SELECT to_regprocedure('control.retire_site_import()') IS NULL")
                    .fetch_one(&db.admin).await.unwrap();
                let valid = accepts(&db, &verify).await;
                crate::site::recheck_provisioning(
                    || Ok(()), || Ok(pending), || panic!("sealed import regranted"),
                    || valid.then_some(()).ok_or_else(|| "verification failed".into()),
                ).unwrap();
                verify_control_role(&mut conn).await.unwrap();
                assert!(sqlx::query_scalar::<_, bool>(
                    "SELECT b.state='sealed' AND NOT r.rolcanlogin AND NOT
                     has_database_privilege(r.oid,current_database(),'CONNECT')
                     FROM control.import_batch b JOIN control.principal p USING(wid)
                     JOIN pg_roles r ON r.oid=p.role_oid WHERE b.wid=$1 AND p.purpose='import'")
                    .bind(wid).fetch_one(&db.admin).await.unwrap());
            }
        }).await;
    }
}
