//! Local operator commands. The controller supplies the current writer
//! credentials for a resume. Never claim a lease or infer a boot from PG.
use crate::Command;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{env, ffi::OsString, process::ExitCode, time::Duration};
use uuid::Uuid;

pub const COMMANDS: &[Command] = &[
    Command {
        name: "identity-status",
        run: |args| run(args, false),
    },
    Command {
        name: "identity-resume",
        run: |args| run(args, true),
    },
];

#[derive(Deserialize)]
struct Writer {
    cut_id: Uuid,
    cut_epoch: i64,
    boot: Uuid,
    epoch: i64,
}

fn run(args: &[OsString], resume: bool) -> ExitCode {
    match invoke(args, resume) {
        Ok(value) => {
            println!("{value}");
            ExitCode::SUCCESS
        }
        Err(()) => {
            eprintln!(
                "identity-status <edge|workspace> <wid> | identity-resume <edge|workspace> <wid> <queue_no>"
            );
            eprintln!("Check the scoped database, current writer and paused queue number.");
            ExitCode::FAILURE
        }
    }
}

fn invoke(args: &[OsString], resume: bool) -> Result<Value, ()> {
    let arg = |i: usize| args.get(i).and_then(|s| s.to_str()).ok_or(());
    let edge = match arg(0)? {
        "edge" => true,
        "workspace" => false,
        _ => return Err(()),
    };
    let wid = Uuid::parse_str(arg(1)?).map_err(|_| ())?;
    let action = match (resume, args.len()) {
        (true, 3) => {
            let number = arg(2)?.parse::<i64>().map_err(|_| ())?;
            let raw = env::var("CORE_RUST_IDENTITY_WRITER").map_err(|_| ())?;
            Some((number, serde_json::from_str(&raw).map_err(|_| ())?))
        }
        (false, 2) => None,
        _ => return Err(()),
    };
    let url = env::var("CORE_RUST_IDENTITY_DATABASE_URL").map_err(|_| ())?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| ())?
        .block_on(async {
            let pool = PgPoolOptions::new()
                .max_connections(1)
                .acquire_timeout(Duration::from_secs(3))
                .connect(&url)
                .await
                .map_err(|_| ())?;
            execute(&pool, edge, wid, action).await.map_err(|_| ())
        })
}

async fn execute(
    pool: &PgPool,
    edge: bool,
    wid: Uuid,
    action: Option<(i64, Writer)>,
) -> sqlx::Result<Value> {
    let mut tx = pool.begin().await?;
    if action.is_none() {
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("SELECT set_config('app.wid',$1,true),set_config('lock_timeout','200ms',true),
                 set_config('statement_timeout','2s',true),set_config('transaction_timeout','2s',true)")
        .bind(wid.to_string()).execute(&mut *tx).await?;
    let allowed: bool =
        sqlx::query_scalar("SELECT control.allowed(app.current_wid(),ARRAY[$1::text])")
            .bind(if edge { "edge" } else { "runtime" })
            .fetch_one(&mut *tx)
            .await?;
    if !allowed {
        return Err(sqlx::Error::RowNotFound);
    }
    // Never return session references, callback digests or raw error text.
    // Neither command includes unknown provider operations or deletion probes.
    let (table, predicate, count, reset) = if edge {
        ("control.identity_effect", "state='ready' AND paused
          AND kind IN ('login','revoked','rotated','profile','isolate','deleted','legacy_logout','legacy_hold','rotation_log')",
         "attempts", "paused=false,attempts=0")
    } else {
        (
            "app.identity_callbacks",
            "pending AND failures>=10",
            "failures",
            "failures=0",
        )
    };
    let result = if let Some((number, writer)) = action {
        sqlx::query("SELECT control.bind_writer($1,$2,$3,$4)")
            .bind(writer.cut_id)
            .bind(writer.cut_epoch)
            .bind(writer.boot)
            .bind(writer.epoch)
            .execute(&mut *tx)
            .await?;
        let sql = format!(
            "UPDATE {table} SET {reset},due_ms=0,rejection=NULL
            WHERE wid=app.current_wid() AND {predicate} AND queue_no=$1"
        );
        if sqlx::query(&sql)
            .bind(number)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            != 1
        {
            return Err(sqlx::Error::RowNotFound);
        }
        json!({"resumed":number})
    } else {
        let sql = format!(
            "SELECT jsonb_build_object('queue_no',queue_no,'kind',kind,
            'rejections',{count},'reason',coalesce(rejection,'legacy_unclassified'))
            FROM {table} WHERE wid=app.current_wid() AND {predicate} ORDER BY queue_no"
        );
        let items: Vec<Value> = sqlx::query_scalar(&sql).fetch_all(&mut *tx).await?;
        json!({"paused":items.len(),"items":items})
    };
    tx.commit().await?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_store::postgres::fixture::{call, isolated};

    #[tokio::test]
    async fn callback_admin_plans_use_pending_index_among_ten_thousand_rows() {
        async fn scenario(db: core_store::postgres::fixture::Database) {
            let store = db.store().await;
            let ctx = core_store::test_support::workspace(db.wid, 1).0;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                INSERT INTO app.identity_callbacks(wid,kind,digest,principal,expires,version,pending,failures)
                SELECT app.current_wid(),'github',lpad(to_hex(n),64,'0'),'fixture',10,1,n>9990,
                    CASE WHEN n>9995 THEN 10 ELSE 0 END FROM generate_series(1,10000) n").await;
            sqlx::query("ANALYZE app.identity_callbacks")
                .execute(&db.admin)
                .await
                .unwrap();
            for statement in [
                "SELECT jsonb_build_object('queue_no',queue_no,'kind',kind,'rejections',failures,'reason',coalesce(rejection,'legacy_unclassified'))
                 FROM app.identity_callbacks WHERE wid=app.current_wid() AND pending AND failures>=10 ORDER BY queue_no",
                "UPDATE app.identity_callbacks SET failures=0,due_ms=0,rejection=NULL WHERE wid=app.current_wid() AND pending AND failures>=10 AND queue_no=9999",
                "UPDATE app.identity_callbacks SET failures=0,due_ms=0 WHERE wid=app.current_wid() AND pending AND failures>0 AND rejection IS NULL",
            ]{
                let mut tx=db.runtime.begin().await.unwrap();
                sqlx::query("SELECT set_config('app.wid',$1,true)").bind(db.wid.to_string()).execute(&mut *tx).await.unwrap();
                sqlx::query("SELECT control.bind_writer($1,1,$2,$3)").bind(db.cut).bind(fence.owner_boot()).bind(fence.epoch() as i64).execute(&mut *tx).await.unwrap();
                let plan:Vec<String>=sqlx::query_scalar(&format!("EXPLAIN (ANALYZE,COSTS OFF) {statement}")).fetch_all(&mut *tx).await.unwrap();
                let plan=plan.join("\n");
                assert!(plan.contains("identity_callback_admin") && !plan.contains("Seq Scan on identity_callbacks"),"{plan}");
                eprintln!("{}",plan.lines().find(|line|line.contains("identity_callback_admin")).unwrap());
                tx.rollback().await.unwrap();
            }
        }
        isolated(scenario).await
    }

    #[tokio::test]
    async fn status_is_scoped_and_only_the_current_writer_can_resume_a_paused_item() {
        const EDGE: &str = "INSERT INTO control.identity_effect
            (wid,id,kind,ref,state,updated_at,attempts,paused,rejection) VALUES
            (app.current_wid(),'revoked:private','revoked','private','ready',1,10,true,'invalid'),
            (app.current_wid(),'deletion','delete','private','unknown',1,10,true,NULL)";
        const CALLBACK: &str = "INSERT INTO app.sync_head(wid,boot_id)
            VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.identity_callbacks
            (wid,kind,digest,principal,expires,version,pending,failures,rejection)
            VALUES(app.current_wid(),'github',repeat('a',64),'private',10,1,true,10,'invalid')";
        for edge in [true, false] {
            isolated(move |db| async move {
                let (store, pool, seed) = if edge {
                    (db.edge_store().await, &db.edge, EDGE)
                } else {
                    (db.store().await, &db.runtime, CALLBACK)
                };
                let ctx = core_store::test_support::workspace(db.wid, 1).0;
                let fence = ctx.claim(&store, &call()).await.unwrap();
                db.seed(&store, &ctx, &fence, seed).await;
                assert!(execute(pool, !edge, db.wid, None).await.is_err());
                assert!(execute(pool, edge, Uuid::new_v4(), None).await.is_err());
                let status = execute(pool, edge, db.wid, None).await.unwrap();
                assert_eq!(status["paused"], 1);
                assert_eq!(status["items"][0]["reason"], "invalid");
                assert_eq!(status["items"][0]["rejections"], 10);
                assert!(!status.to_string().contains("private"));
                let number = status["items"][0]["queue_no"].as_i64().unwrap();
                let writer = |boot| Writer {
                    cut_id: fence.cut_id(),
                    cut_epoch: 1,
                    boot,
                    epoch: fence.epoch() as i64,
                };
                assert!(
                    execute(pool, edge, db.wid, Some((number, writer(Uuid::new_v4()))))
                        .await
                        .is_err()
                );
                assert_eq!(execute(pool, edge, db.wid, None).await.unwrap(), status);
                let resume = || {
                    execute(
                        pool,
                        edge,
                        db.wid,
                        Some((number, writer(fence.owner_boot()))),
                    )
                };
                assert_eq!(resume().await.unwrap()["resumed"], number);
                assert!(resume().await.is_err());
                assert_eq!(
                    execute(pool, edge, db.wid, None).await.unwrap()["paused"],
                    0
                );
            })
            .await;
        }
    }
}
