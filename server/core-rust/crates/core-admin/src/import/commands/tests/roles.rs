use super::*;

// Restrict the fixture logins to SET SESSION AUTHORIZATION inside their
// isolated database. No password or incoming login is ever needed.
pub(super) async fn controlled<F: Future<Output = ()> + Send + 'static>(
    case: impl FnOnce(Database, PgPool, String) -> F + Send + 'static,
) {
    isolated(move |db| async move {
        let admin = db.admin.clone();
        let role = format!("cut_reader_{}", Uuid::new_v4().simple());
        admin
            .execute(
                format!(
                    "CREATE ROLE {role} LOGIN CONNECTION LIMIT 0 NOSUPERUSER BYPASSRLS NOINHERIT;
          GRANT USAGE ON SCHEMA app,control TO {role};
          GRANT SELECT ON ALL TABLES IN SCHEMA app,control TO {role};
          GRANT UPDATE ON control.authority TO {role};
          GRANT EXECUTE ON FUNCTION pg_control_system() TO {role}"
                )
                .as_str(),
            )
            .await
            .unwrap();
        let pool = as_login(&admin, &role);
        let done = tokio::spawn(case(db, pool.clone(), role.clone())).await;
        pool.close().await;
        admin
            .execute(format!("DROP OWNED BY {role}; DROP ROLE {role}").as_str())
            .await
            .unwrap();
        done.unwrap()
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
    controlled(|db,control,_|async move{
        let (edge,system)=scopes(&db).await;
        let dir=Folder::new();
        let [before,public,_]=fixture(&dir.0,db.cut,db.wid,edge,system);
        let legacy=add_legacy(&db,"frozen").await;
        let frozen=BTreeMap::from([(legacy,String::new())]);
        db.admin.execute("UPDATE control.authority SET phase='HOLD',cut_epoch=0").await.unwrap();
        sqlx::query("UPDATE control.workspace SET status='deleted' WHERE wid=$1").bind(legacy).execute(&db.admin).await.unwrap();
        assert!(database::check(&control,&parsed(&before),Action::Preflight,&BTreeMap::new()).await.is_err());
        db.admin.execute("UPDATE control.workspace SET status='active'").await.unwrap();
        sqlx::query("INSERT INTO control.authority(wid,phase,epoch,cut_id,cut_epoch) VALUES($1,'RUST_ACTIVE',1,$2,0)")
            .bind(legacy).bind(db.cut).execute(&db.admin).await.unwrap();
        assert!(database::check(&control,&parsed(&before),Action::Preflight,&frozen).await.is_err());
        sqlx::query("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1 WHERE wid<>$1").bind(legacy).execute(&db.admin).await.unwrap();
        assert!(database::check(&control,&parsed(&public),Action::Public,&frozen).await.is_err());
        sqlx::query("UPDATE control.authority SET phase='NODE_ACTIVE',epoch=0 WHERE wid=$1").bind(legacy).execute(&db.admin).await.unwrap();
        assert_eq!(database::check(&control,&parsed(&public),Action::Public,&frozen).await,Ok(Batch::Empty));
        sqlx::query("INSERT INTO control.principal(login,role_oid,wid,purpose) VALUES('no_such_fixture_login',0,$1,'shadow')")
            .bind(legacy).execute(&db.admin).await.unwrap();
        assert!(database::check(&control,&parsed(&public),Action::Public,&frozen).await.is_err());
    }).await;
}

pub(super) async fn register(db: &Database, edge: Uuid, login: &str) -> Uuid {
    let gateway = as_login(&db.admin, login);
    let mut tx = gateway.begin().await.unwrap();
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
    tx.commit().await.unwrap();
    gateway.close().await;
    new
}
