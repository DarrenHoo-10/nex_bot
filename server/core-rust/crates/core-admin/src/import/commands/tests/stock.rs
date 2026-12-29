use super::*;
use core_domain::legacy_crypto::WorkspaceCipher;
use core_store::{Store, postgres::fixture::call};

fn seed(src: &Connection) {
    src.execute_batch("INSERT INTO external_identities(id,user_id,protocol,issuer,subject,status,created_at)
        VALUES('e','local-owner','native-v1','issuer','fixture','active',1);
      INSERT INTO identity_provider VALUES(1,'nex-user','issuer','fixture','e',1,4);
      INSERT INTO personal_connectors(id,workspace_id,owner_user_id,name,url,transport,kind,version,created_at)
        VALUES('connector','personal','local-owner','test','https://example.invalid','http','stock-finance',5,1);
      INSERT INTO user_sessions(id,workspace_id,user_id,token_hash,protocol,revocation_mode,created_at,expires_at,version)
        SELECT label,'personal','local-owner',printf('%064d',n),'local','local',1,4102444800000,7
          FROM (SELECT 'stock' label,1 n UNION ALL SELECT 'old',2 UNION ALL SELECT 'other',3 UNION ALL SELECT 'ordinary',4);").unwrap();
    let cipher = WorkspaceCipher::from_root(&[42; 32], None).unwrap();
    src.execute("INSERT INTO stock_finance_bindings VALUES('i','issuer','fixture','grant',?,4102444800000,'connector',1,NULL)",
        [cipher.encrypt("renewed").unwrap()]).unwrap();
    for (id, grant) in [("stock", "grant"), ("other", "grant"), ("old", "retired")] {
        src.execute(
            "INSERT INTO stock_finance_sessions VALUES(?1,'i',?2,?3)",
            rusqlite::params![id, grant, cipher.encrypt("issued").unwrap()],
        )
        .unwrap();
    }
}

#[tokio::test]
async fn both_domains_resume_the_original_stock_link_and_cannot_restore_a_lost_mandate() {
    controlled(|mut db,control,_|async move{
        let (edge,system)=scopes(&db).await;
        let dir=Folder::new();
        let [_,public,primary]=memory::snapshot_with(&dir.0,db.cut,db.wid,edge,system,(None,""),seed);
        let registry=Registry::production().unwrap();
        let connect=memory::Installed{admin:db.admin.clone(),control,oid:system.1};
        db.admin.execute("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1").await.unwrap();
        let mut sealed=vec![];
        for (action,req) in [(Action::Public,&public),(Action::Primary,&primary)]{
            let mut verified=0;
            let result=execute(action,req,&registry,&connect,|r|{
                if r.verified_tables==registry.scope(action).unwrap().targets().unwrap().len() as u64{
                    verified+=1;
                }
                verified<if action==Action::Public{2}else{3}
            }).await;
            assert_eq!(result,Err(Error::Interrupted));
            let table=if action==Action::Public{"control.stock_import_origin"}else{"app.stock_import_origin"};
            let first:Vec<(String,Uuid,Vec<u8>,bool)>=sqlx::query_as(&format!(
                "SELECT session_id,batch_id,binding_hash,eligible FROM {table} ORDER BY session_id"))
                .fetch_all(&db.admin).await.unwrap();
            assert_eq!(first.len(),3);
            assert!(first.iter().all(|(id,_,_,eligible)|*eligible==(id!="old")));
            let proof=execute(action,req,&registry,&connect,|_|true).await.unwrap();
            assert_eq!(proof["batch"],json!(first[0].1));
            assert_eq!(execute(action,req,&registry,&connect,|_|panic!()).await.unwrap(),proof);
            sealed.push(proof);
            if action==Action::Public{
                sqlx::query("UPDATE control.authority SET phase='RUST_ACTIVE' WHERE wid=$1").bind(edge).execute(&db.admin).await.unwrap();
            }
        }
        let pair:bool=sqlx::query_scalar("SELECT count(*)=3 AND bool_and(g.batch_id<>w.batch_id AND g.cut_id=w.cut_id
             AND g.cut_epoch=w.cut_epoch AND g.binding_hash=w.binding_hash AND g.primary_wid=w.wid AND w.wid=$1 AND g.wid=$2
             AND g.session_version=w.session_version AND g.eligible=w.eligible AND NOT (to_jsonb(w)?'token_pin'))
             AND NOT EXISTS(SELECT FROM control.finance_exchange)
             FROM control.stock_import_origin g JOIN app.stock_import_origin w USING(session_id)").bind(db.wid).bind(edge)
            .fetch_one(&db.admin).await.unwrap();
        assert!(pair);
        db.permit.wid=edge;
        let gateway=db.edge_store().await;
        let gctx=core_store::test_support::workspace(edge,1).0;
        let gf=gctx.claim(&gateway,&call()).await.unwrap();
        let mut g=gateway.read(&gctx).await.unwrap();
        assert!(g.finance_imported_local(db.wid,"stock","issuer","fixture").await.unwrap());
        assert!(!g.finance_imported_local(db.wid,"old","issuer","fixture").await.unwrap());
        assert!(!g.finance_imported_local(db.wid,"stock","issuer","other").await.unwrap());
        assert!(g.finance_imported_revocable("old").await.unwrap());
        assert!(!g.finance_imported_revocable("ordinary").await.unwrap());
        drop(g);
        db.seed(&gateway,&gctx,&gf,"INSERT INTO control.finance_exchange(wid,digest,session_id,state,created_at)
            VALUES(app.current_wid(),'fixture','other','unknown',1)").await;
        assert!(!gateway.read(&gctx).await.unwrap().finance_imported_local(db.wid,"other","issuer","fixture").await.unwrap());
        db.seed(&gateway,&gctx,&gf,"UPDATE control.identity_provider SET connected=false;
            UPDATE control.identity_provider SET connected=true").await;
        assert!(!gateway.read(&gctx).await.unwrap().finance_imported_local(db.wid,"stock","issuer","fixture").await.unwrap());
        assert!(gateway.read(&gctx).await.unwrap().finance_imported_revocable("stock").await.unwrap());
        db.seed(&gateway,&gctx,&gf,"UPDATE control.user_sessions SET token_hash=repeat('f',64) WHERE id='stock';
            UPDATE control.user_sessions SET token_hash=lpad('1',64,'0') WHERE id='stock'").await;
        assert!(!gateway.read(&gctx).await.unwrap().finance_imported_revocable("stock").await.unwrap());
        // The public replay window closes when W leaves IMPORTING.
        assert_eq!(execute(Action::Public,&public,&registry,&connect,|_|panic!()).await.unwrap(),sealed[0]);
        db.permit.wid=db.wid;
        db.phase("RUST_ACTIVE").await;
        let work=db.store().await;
        let ctx=core_store::domains::finance::fixture::context(db.wid).await;
        let wf=ctx.claim(&work,&call()).await.unwrap();
        let mut w=work.read(&ctx).await.unwrap();
        assert!(w.finance_imported_binding("stock","i","grant","connector").await.unwrap());
        assert!(!w.finance_imported_binding("old","i","retired","connector").await.unwrap());
        assert!(!w.finance_has_import_origin("ordinary").await.unwrap());
        drop(w);
        db.seed(&work,&ctx,&wf,"UPDATE app.stock_finance_bindings SET lease='rotated',expires_at=4102444900000;
            UPDATE app.stock_finance_sessions SET history_active=false WHERE session_id='stock'").await;
        assert!(work.read(&ctx).await.unwrap().finance_imported_binding("stock","i","grant","connector").await.unwrap());
        db.seed(&work,&ctx,&wf,"UPDATE app.stock_finance_bindings SET grant_id='different';
            UPDATE app.stock_finance_bindings SET grant_id='grant'").await;
        let mut w=work.read(&ctx).await.unwrap();
        assert!(w.finance_has_import_origin("stock").await.unwrap());
        assert!(!w.finance_imported_binding("stock","i","grant","connector").await.unwrap());
        drop(w);

        assert_eq!(execute(Action::Public,&public,&registry,&connect,|_|panic!()).await,Err(Error::BatchConflict));
        assert_eq!(execute(Action::Primary,&primary,&registry,&connect,|_|panic!()).await.unwrap(),sealed[1]);
    }).await;
}
#[test]
fn public_copy_with_different_grant_even_when_repinned_is_not_the_frozen_origin() {
    let dir = Folder::new();
    let [_, mut public, _] = memory::snapshot_with(
        &dir.0,
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        (123, 42),
        (None, ""),
        seed,
    );
    let inputs = public.load(Action::Public).unwrap();
    assert!(super::super::stock::Frozen::load(&public, &inputs).is_ok());
    let db = Connection::open(&inputs.paths[0]).unwrap();
    db.execute(
        "UPDATE stock_finance_sessions SET grant_id='other' WHERE session_id='stock'",
        [],
    )
    .unwrap();
    drop(db);
    let (changed, hashes) = contract::source_digest(&inputs.paths).unwrap();
    let path = public.batch_root.join("public/inputs.json");
    let mut pin: Json = contract::json_file(&path, None).unwrap();
    pin["identity"] = json!(hashes[0]);
    put(&path, &serde_json::to_vec(&pin).unwrap());
    public.source_hash = Some(changed);
    let inputs = public.load(Action::Public).unwrap();
    assert!(matches!(
        super::super::stock::Frozen::load(&public, &inputs),
        Err(Error::Integrity)
    ));
}

#[tokio::test]
async fn proof_tables_pin_the_real_role_and_domain_and_reject_extra_rows() {
    controlled(|db,control,_|async move {
        let (edge,system)=scopes(&db).await;
        let dir=Folder::new();
        let [_,public,_]=memory::snapshot_with(&dir.0,db.cut,db.wid,edge,system,(None,""),seed);
        let registry=Registry::production().unwrap();
        let importer=roles::edge_import(&db,edge).await;
        let connect=memory::Installed{admin:db.admin.clone(),control,oid:system.1};
        db.admin.execute("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1").await.unwrap();
        for (pool,side,can_import) in [(&importer,"control",true),(&db.import,"app",true),
           (&db.edge,"control",false),(&db.runtime,"app",false)] {
            for schema in ["control","app"]{
                let good:bool=sqlx::query_scalar("SELECT has_table_privilege(session_user,c.oid,'SELECT')=$2
                     AND has_table_privilege(session_user,c.oid,'INSERT')=$3 AND c.relrowsecurity AND c.relforcerowsecurity
                     AND NOT has_any_column_privilege(session_user,c.oid,'UPDATE,REFERENCES,SELECT WITH GRANT OPTION,INSERT WITH GRANT OPTION')
                     AND NOT has_table_privilege(session_user,c.oid,'TRUNCATE,TRIGGER,DELETE')
                     FROM pg_class c WHERE c.oid=$1::text::regclass")
                    .bind(format!("{schema}.stock_import_origin")).bind(schema==side).bind(schema==side && can_import)
                    .fetch_one(pool).await.unwrap();
                assert!(good);
            }
        }
        let importer_name:String=sqlx::query_scalar("SELECT quote_ident(session_user)").fetch_one(&importer).await.unwrap();
        db.admin.execute(format!("GRANT SELECT(session_id) ON app.stock_import_origin TO {importer_name}").as_str()).await.unwrap();
        assert_eq!(verify_control_role(&mut connect.control.acquire().await.unwrap()).await,Err(Error::Database));
        db.admin.execute(format!("REVOKE SELECT(session_id) ON app.stock_import_origin FROM {importer_name}").as_str()).await.unwrap();
        verify_control_role(&mut connect.control.acquire().await.unwrap()).await.unwrap();
        let mut verified=0;
        let n=registry.public.targets().unwrap().len() as u64;
        assert_eq!(execute(Action::Public,&public,&registry,&connect,|r|{
            if r.verified_tables==n{verified+=1;}
            verified<2
        }).await,Err(Error::Interrupted));
        let batch:Uuid=sqlx::query_scalar("SELECT batch_id FROM control.import_batch WHERE wid=$1")
            .bind(edge).fetch_one(&db.admin).await.unwrap();
        // The final verifier must exclude even a second real importer with
        // the right role, workspace and batch. No model or network work.
        {
            let mapping:String=sqlx::query_scalar("SELECT mapping FROM control.import_batch WHERE wid=$1")
               .bind(edge).fetch_one(&db.admin).await.unwrap();
            let mut holder=importer.begin().await.unwrap();
            sqlx::query("SELECT set_config('app.wid',$1,true)").bind(edge.to_string()).execute(&mut *holder).await.unwrap();
            sqlx::query("SELECT control.bind_batch($1)").bind(batch).execute(&mut *holder).await.unwrap();
            sqlx::query("SELECT app.lock_import_proofs($1,$2,$3,1,$4)").bind(edge).bind(batch)
               .bind(db.cut).bind(mapping).execute(&mut *holder).await.unwrap();
            let mut other=importer.begin().await.unwrap();
            sqlx::query("SELECT set_config('app.wid',$1,true)").bind(edge.to_string()).execute(&mut *other).await.unwrap();
            sqlx::query("SET LOCAL lock_timeout='150ms'").execute(&mut *other).await.unwrap();
            let blocked=sqlx::query("SELECT control.bind_batch($1)").bind(batch).execute(&mut *other).await.unwrap_err();
            assert_eq!(blocked.as_database_error().and_then(|e|e.code()).as_deref(),Some("55P03"));
            other.rollback().await.unwrap();
            holder.rollback().await.unwrap();
        }
        let insert="INSERT INTO control.stock_import_origin
              SELECT (jsonb_populate_record(NULL::control.stock_import_origin,to_jsonb(o)||jsonb_build_object('session_id','extra'))).*
              FROM control.stock_import_origin o WHERE o.session_id='stock'";
        let mut tx=importer.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)").bind(edge.to_string()).execute(&mut *tx).await.unwrap();
        assert!(sqlx::query(insert).execute(&mut *tx).await.is_err());
        tx.rollback().await.unwrap();
        let mut tx=importer.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)").bind(edge.to_string()).execute(&mut *tx).await.unwrap();
        sqlx::query("SELECT control.bind_batch($1)").bind(batch).execute(&mut *tx).await.unwrap();
        assert_eq!(sqlx::query(insert).execute(&mut *tx).await.unwrap().rows_affected(),1);
        tx.commit().await.unwrap();
        assert_eq!(execute(Action::Public,&public,&registry,&connect,|_|true).await,Err(Error::Integrity));
        assert!(!public.batch_root.join(format!("verified-public-{batch}.json")).exists());
        assert!(!sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM control.import_batch WHERE state='sealed')")
            .fetch_one(&db.admin).await.unwrap());
    }).await;
}
