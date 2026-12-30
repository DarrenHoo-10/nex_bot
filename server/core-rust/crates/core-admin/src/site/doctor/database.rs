use super::*;
use sqlx::PgPool;

const CONTROLLER: &str = "nex_controller";
const IMPORT_EDGE: &str = "nex_import_edge";
const IMPORT_WORK: &str = "nex_import_workspace";

/// Compare the complete installed map, not a substring. Unreviewed regex,
/// wildcard, duplicate or extra mappings cannot satisfy this preflight.
pub(super) fn ident(text: &str) -> bool {
    fn rows(text: &str) -> Vec<Vec<&str>> {
        let mut rows = text
            .lines()
            .map(|s| {
                s.split('#')
                    .next()
                    .unwrap_or_default()
                    .split_whitespace()
                    .collect::<Vec<_>>()
            })
            .filter(|row| !row.is_empty())
            .collect::<Vec<_>>();
        rows.sort_unstable();
        rows
    }
    rows(text) == rows(include_str!("../../../../../ops/pg_ident.conf"))
}

// Runtime-only tables (1011, 1017, 1019, 1039) and trigger-maintained memory
// references (1035) aren't importer targets. Check dangerous grants on all.
pub(super) const IMPORT_GRANTS:&str="SELECT current_setting('transaction_read_only')='on'
    AND has_database_privilege(current_database(),'TEMP')
    AND has_function_privilege('control.start_batch(bytea,text)','EXECUTE')
    AND has_function_privilege('control.bind_batch(uuid)','EXECUTE')
    AND has_function_privilege('control.finish_batch(uuid)','EXECUTE')
    AND NOT has_function_privilege('control.freeze(uuid,uuid,bigint)','EXECUTE')
    AND NOT EXISTS (SELECT FROM pg_class c JOIN pg_namespace n ON c.relnamespace=n.oid
      WHERE c.relkind IN ('r','p') AND n.nspname IN ('app','control')
        AND (has_table_privilege(c.oid,'TRUNCATE,TRIGGER') OR
          ((n.nspname='app' AND c.relname NOT IN (
               'protection_commit','capacity_revisions','vault_mask_epochs','vault_mask_checks','feishu_image_deletions',
               'attachment_visibility')
             AND c.oid NOT IN (SELECT relid FROM pg_partition_tree('app.assistant_memory_refs'))
             OR n.nspname='control' AND c.relname IN ('identity','route','revocation','shared_receipt',
               'edge_head','import_chunk','import_watermark'))
             AND (NOT has_table_privilege(c.oid,'INSERT') OR NOT has_table_privilege(c.oid,'SELECT')))))
    AND NOT EXISTS (SELECT FROM pg_partition_tree('app.assistant_memory_refs')
        WHERE has_any_column_privilege(relid,'INSERT,UPDATE') OR has_table_privilege(relid,'DELETE'))
    AND has_table_privilege('app.vault_mask_epochs','SELECT')
    AND has_table_privilege('app.protection_commit','SELECT')
    AND NOT has_any_column_privilege('app.protection_commit','INSERT,UPDATE')
    AND NOT has_table_privilege('control.authority','UPDATE,DELETE')
    AND NOT has_table_privilege('control.lease','DELETE')";

/// Only catalog reads. The role under test must itself be able to log in
/// via the same private Unix socket, without elevating to the PG owner.
async fn role(pool: &PgPool, name: &str) -> bool {
    let Ok(mut tx) = pool.begin().await else {
        return false;
    };
    if sqlx::query("SET TRANSACTION READ ONLY")
        .execute(&mut *tx)
        .await
        .is_err()
    {
        return false;
    }
    let safe=sqlx::query_scalar::<_,bool>(
        "SELECT current_setting('transaction_read_only')='on'
          AND current_user=session_user AND current_user=$1 AND inet_server_addr() IS NULL
          AND current_setting('server_version_num')::int/10000=17
          AND rolcanlogin AND NOT (rolsuper OR rolcreatedb OR rolcreaterole OR rolreplication)
          AND rolbypassrls=$2 AND has_database_privilege(current_database(),'CONNECT')
          AND NOT has_database_privilege(current_database(),'CREATE')
          AND has_schema_privilege('app','USAGE') AND has_schema_privilege('control','USAGE')
          AND NOT has_schema_privilege('app','CREATE') AND NOT has_schema_privilege('control','CREATE')
          AND NOT EXISTS (SELECT FROM pg_auth_members m JOIN pg_roles g ON g.oid=m.roleid
             WHERE m.member=r.oid AND NOT ($2 AND g.rolname='pg_signal_backend'))
         FROM pg_roles r WHERE r.rolname=current_user")
        .bind(name).bind(name==CONTROLLER).fetch_one(&mut *tx).await.unwrap_or(false);
    let grants = if name == CONTROLLER {
        crate::import::commands::verify_control_role(&mut tx)
            .await
            .is_ok()
    } else {
        sqlx::query_scalar::<_, bool>(IMPORT_GRANTS)
            .fetch_one(&mut *tx)
            .await
            .unwrap_or(false)
    };
    tx.rollback().await.is_ok() && safe && grants
}

pub(super) async fn binding(pool: &PgPool, login: &str, wid: Uuid) -> bool {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT FROM control.principal p
         JOIN pg_catalog.pg_roles r ON r.oid=p.role_oid AND r.rolname=p.login
         WHERE p.login=$1 AND p.wid=$2 AND p.purpose='import')",
    )
    .bind(login)
    .bind(wid)
    .fetch_one(pool)
    .await
    .unwrap_or(false)
}

/// A sealed role is inspected through the controller. Failure to open a
/// new session is never taken as evidence that its privileges were revoked.
pub(super) async fn import_state(pool: &PgPool, login: &str, wid: Uuid) -> Result<(bool, bool)> {
    sqlx::query_as("SELECT b.sealed,
        CASE WHEN b.sealed THEN NOT r.rolcanlogin
            AND NOT has_database_privilege(r.oid,current_database(),'CONNECT,TEMP')
            AND NOT EXISTS(SELECT FROM pg_stat_activity WHERE usesysid=r.oid)
            AND NOT EXISTS(SELECT FROM pg_auth_members WHERE member=r.oid OR roleid=r.oid)
        ELSE r.rolcanlogin END
        FROM control.principal p JOIN pg_catalog.pg_roles r ON r.oid=p.role_oid AND p.login=r.rolname
        CROSS JOIN LATERAL (SELECT EXISTS(SELECT FROM control.import_batch i
            JOIN control.authority a ON (i.wid,i.cut_id,i.cut_epoch)=(a.wid,a.cut_id,a.cut_epoch)
            WHERE i.wid=p.wid AND i.state='sealed') AS sealed) b
        WHERE p.purpose='import' AND p.login=$1 AND p.wid=$2
        AND NOT (r.rolsuper OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication OR r.rolbypassrls)")
        .bind(login).bind(wid).fetch_one(pool).await.map_err(|_|Failure::Postgres)
}

async fn check(report: &mut Report, site: &Site) {
    let mut source = site.postgres.source.clone();
    let mut sealed = BTreeSet::new();
    for (name, label) in [
        (CONTROLLER, "控制角色"),
        (IMPORT_EDGE, "公共域导入角色"),
        (IMPORT_WORK, "主区导入角色"),
    ] {
        if sealed.contains(name) {
            continue;
        }
        source.role = name.to_owned();
        let pool = source.pool().await;
        report.check(
            format!("{label} 本机 peer 登录"),
            pool.is_ok(),
            "请核实专用 PG17、目标库、角色登录许可、pg_hba 和 pg_ident。",
        );
        let Ok(pool) = pool else { continue };
        report.check(
            format!("{label} 权限"),
            role(&pool, name).await,
            "请对照安装授权清单核实读写权限和角色限制，不要授予超级用户。",
        );
        if name == CONTROLLER {
            let signal = sqlx::query_scalar::<_, bool>(
                "SELECT pg_has_role(current_user,'pg_signal_backend','USAGE')",
            )
            .fetch_one(&pool)
            .await
            .unwrap_or(false);
            report.check(
                "控制角色 pg_signal_backend",
                signal,
                "请恢复控制角色的 pg_signal_backend 权限。",
            );
            report.check(
                "控制角色统计权限",
                postgres::analysis_preflight(&pool).await.is_ok(),
                "请开启 track_counts，核实 import_chunk 查询和全部目标表的 MAINTAIN 权限。",
            );
            for (login, wid, label) in [
                (IMPORT_EDGE, site.edge, "公共域导入绑定"),
                (IMPORT_WORK, site.wid, "主区导入绑定"),
            ] {
                report.check(
                    label,
                    binding(&pool, login, wid).await,
                    "请检查 control.principal 中的登录名、角色 OID、工作区和 import 用途。",
                );
                match import_state(&pool, login, wid).await {
                    Ok((true, clean)) => {
                        sealed.insert(login);
                        report.check(
                            format!("{label} 封存"),
                            clean,
                            "请撤销登录、CONNECT 和 TEMP 权限，清除存量连接和双向角色成员关系。",
                        );
                    }
                    Ok((false, _)) => {}
                    Err(_) => {
                        sealed.insert(login);
                        report.check(
                            format!("{label} 封存状态"),
                            false,
                            "请核对本轮导入批次和角色绑定。",
                        );
                    }
                }
            }
        }
        pool.close().await;
    }
}

pub(super) fn inspect(report: &mut Report, site: &Site, ops: &Operations) {
    let base = Path::new(site.mode.targets().base);
    let path = base.join("config/pg17/pg_ident.conf");
    let mapping = storage::private(&path, false, storage::uid("_nex_pg"))
        && fs::read_to_string(path).is_ok_and(|text| ident(&text));
    report.check(
        "PG 身份映射",
        mapping,
        "请恢复专用实例的 pg_ident.conf、专属属主、0600 权限和完整 peer 映射。",
    );
    let cfg = &site.postgres.source;
    if report.check(
        "PG 本机专用连接",
        cfg.socket == base.join("run/pg")
            && cfg.port == site.mode.targets().pg
            && cfg.role == CONTROLLER
            && ops.pg_data == base.join("pg17")
            && (cfg.database == "nex_core" || Site::load(&base.join("control")).is_ok()),
        "请核实本机专用 socket、站点端口、数据库及控制角色配置。",
    ) {
        let result = postgres::run(async {
            tokio::time::timeout(Duration::from_secs(45), check(report, site))
                .await
                .map_err(|_| Failure::Postgres)
        });
        report.check(
            "PG 探测完成",
            result.is_ok(),
            "请恢复本地数据库健康状态并重新自检。",
        );
    }
}
