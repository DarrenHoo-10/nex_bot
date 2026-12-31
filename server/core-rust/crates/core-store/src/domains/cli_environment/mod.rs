mod commands;
pub use commands::CommandReceipt;
mod journal;
mod recovery;
mod registration;
use crate::{
    ReadTx,
    postgres::{PgTx, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result,
    domains::{
        cli_environment::{accounts, cli, path_key},
        sync_push::now_ms,
    },
};
use core_wire::public::CliErrorCode as Code;
pub use journal::*;
pub use registration::{Audit, DeviceResult, Evidence, Recorded};
use serde_json::{Value, json};
use sqlx::{Row, postgres::PgRow};
use uuid::Uuid;

// Separate parameterized statements keep the device and repository indexes
// usable even when PostgreSQL switches a prepared statement to a generic plan.
macro_rules! alias_listing {
    ($filter:literal) => {
        concat!(
            "SELECT * FROM app.cli_worktree_aliases WHERE wid=$1 ",
            $filter,
            " ORDER BY coalesce(last_used_at,created_at) DESC, updated_at DESC,id DESC LIMIT 200"
        )
    };
}
const ALIASES_ALL: &str = alias_listing!("");
const ALIASES_DEVICE: &str = alias_listing!("AND device_id=$2");
const ALIASES_REPO: &str = alias_listing!("AND device_id=$2 AND repo_root_key=$3");
const ALIAS_PATH: &str =
    "SELECT * FROM app.cli_worktree_aliases WHERE wid=$1 AND device_id=$2 AND path_key=$3";
const ACCOUNTS:&str="SELECT jsonb_strip_nulls(jsonb_build_object('id',account_id,'name',name,'engine',engine,'builtIn',built_in,'isDefault',is_default,'sharedHome',shared_home,
 'continuationKey',continuation_key,'dirLabel',dir_label,'status',status,'statusDetail',status_detail,'team',team)) AS account,quota_json,api_json,pool_json
 FROM app.cli_agent_accounts WHERE wid=$1 AND device_id=$2 ORDER BY engine,is_default DESC,built_in DESC,lower(name),account_id LIMIT 128";

fn alias(r: PgRow) -> Result<Value> {
    let mut row = json!({
 "id":r.try_get::<String,_>("id").map_err(db_error)?,
 "deviceId":r.try_get::<String,_>("device_id").map_err(db_error)?,
 "name":r.try_get::<String,_>("name").map_err(db_error)?,
 "path":r.try_get::<String,_>("path").map_err(db_error)?,
 "repoRoot":r.try_get::<String,_>("repo_root").map_err(db_error)?,
 "createdAt":r.try_get::<i64,_>("created_at").map_err(db_error)?,
 "updatedAt":r.try_get::<i64,_>("updated_at").map_err(db_error)?});
    if let Some(t) = r
        .try_get::<Option<i64>, _>("last_used_at")
        .map_err(db_error)?
    {
        row["lastUsedAt"] = json!(t)
    }
    Ok(row)
}
impl<M: Send> PgTx<M> {
    pub async fn cli_worktrees(
        &mut self,
        dev: Option<&str>,
        root: Option<&str>,
    ) -> Result<Vec<Value>> {
        let w = self.context().wid();
        let query = match (dev, root) {
            (Some(d), Some(r)) => sqlx::query(ALIASES_REPO).bind(w).bind(d).bind(path_key(r)),
            (Some(d), None) => sqlx::query(ALIASES_DEVICE).bind(w).bind(d),
            (None, None) => sqlx::query(ALIASES_ALL).bind(w),
            (None, Some(_)) => return Err(CoreError::Invalid),
        };
        query
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?
            .into_iter()
            .map(alias)
            .collect()
    }
    pub async fn cli_alias(&mut self, dev: &str, path: &str) -> Result<Option<Value>> {
        let w = self.context().wid();
        sqlx::query(ALIAS_PATH)
            .bind(w)
            .bind(dev)
            .bind(path_key(path))
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .map(alias)
            .transpose()
    }
    pub async fn cli_accounts(&mut self, dev: &str) -> Result<Vec<Value>> {
        let w = self.context().wid();
        let rows = sqlx::query(ACCOUNTS)
            .bind(w)
            .bind(dev)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        rows.into_iter()
            .map(|row| {
                let mut a: Value = row.try_get("account").map_err(db_error)?;
                for (col, key) in [("api_json", "api"), ("quota_json", "weekly"), ("pool_json", "agyPool")] {
                    if let Some(value) = row
                        .try_get::<Option<String>, _>(col)
                        .map_err(db_error)?
                        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                        && (key == "api" || key == "agyPool" || value.as_array().is_some_and(|a| !a.is_empty()))
                    {
                        a[key] = value
                    }
                }
                accounts::cached(dev, a)
            })
            .collect()
    }
    pub async fn cli_environment_link(&mut self, dev: &str, socket: Uuid) -> Result<()> {
        let w = self.context().wid();
        let active=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM app.devices WHERE wid=$1 AND id=$2 AND status='bound' AND connection=$3)")
 .bind(w).bind(dev).bind(socket).fetch_one(self.connection()).await.map_err(db_error)?;
        if active {
            Ok(())
        } else {
            Err(cli(Code::DeviceOffline, ""))
        }
    }
}
/// Validated outside the device critical section. The device identifier is
/// bound by the authenticated caller, never by a field in the incoming JSON.
pub struct AccountSnapshot {
    device: String,
    rows: Vec<Value>,
    encoded: String,
}

impl AccountSnapshot {
    pub fn parse(device: &str, input: &Value) -> Result<Self> {
        let rows = accounts::snapshot(device, input)?;
        let encoded = serde_json::to_string(&rows).map_err(|_| CoreError::Invalid)?;
        Ok(Self {
            device: device.to_owned(),
            rows,
            encoded,
        })
    }
}

impl PgWrite {
    pub async fn cli_save_alias(
        &mut self,
        dev: &str,
        repo: &str,
        path: &str,
        name: &str,
    ) -> Result<Value> {
        let w = self.context().wid();
        alias(sqlx::query("INSERT INTO app.cli_worktree_aliases(wid,id,device_id,repo_root,repo_root_key,path,path_key,name,last_used_at,created_at,updated_at)
 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$9,$9) ON CONFLICT(wid,device_id,path_key) DO UPDATE SET
 repo_root=excluded.repo_root,repo_root_key=excluded.repo_root_key,path=excluded.path,name=excluded.name,last_used_at=excluded.last_used_at,updated_at=excluded.updated_at RETURNING *")
 .bind(w).bind(Uuid::new_v4().to_string()).bind(dev).bind(repo).bind(path_key(repo)).bind(path).bind(path_key(path)).bind(name.trim()).bind(now_ms())
 .fetch_one(self.connection()).await.map_err(db_error)?)
    }
    pub async fn cli_touch_alias(&mut self, dev: &str, path: &str) -> Result<()> {
        let w = self.context().wid();
        sqlx::query("UPDATE app.cli_worktree_aliases SET last_used_at=$4 WHERE wid=$1 AND device_id=$2 AND path_key=$3").bind(w).bind(dev).bind(path_key(path)).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn cli_change_alias(
        &mut self,
        id: &str,
        dev: Option<&str>,
        name: Option<&str>,
    ) -> Result<Value> {
        let w = self.context().wid();
        let q = if let Some(n) = name {
            sqlx::query("UPDATE app.cli_worktree_aliases SET name=$4,updated_at=$5 WHERE wid=$1 AND id=$2 AND ($3::text IS NULL OR device_id=$3) RETURNING *")
 .bind(w).bind(id).bind(dev).bind(n.trim()).bind(now_ms())
        } else {
            sqlx::query("DELETE FROM app.cli_worktree_aliases WHERE wid=$1 AND id=$2 AND ($3::text IS NULL OR device_id=$3) RETURNING *").bind(w).bind(id).bind(dev)
        };
        alias(
            q.fetch_optional(self.connection())
                .await
                .map_err(db_error)?
                .ok_or_else(|| cli(Code::NotFound, ""))?,
        )
    }
    pub async fn cli_replace_accounts(
        &mut self,
        socket: Uuid,
        snapshot: AccountSnapshot,
    ) -> Result<Vec<Value>> {
        // Even an empty/duplicate snapshot must belong to the current connection.
        if !self.cli_lock_current(&snapshot.device, socket).await? {
            return Err(cli(Code::DeviceOffline, ""));
        }
        self.apply_accounts_locked(snapshot).await
    }

    // Both full frames and operation receipts already hold the same device row.
    // Delete absent ids and touch only changed rows. The two sets are disjoint.
    async fn apply_accounts_locked(&mut self, snapshot: AccountSnapshot) -> Result<Vec<Value>> {
        let w = self.context().wid();
        sqlx::query(r#"WITH incoming AS MATERIALIZED (
            SELECT id,engine,name,"builtIn" AS built_in,"isDefault" AS is_default,
                   "sharedHome" AS shared_home,"continuationKey" AS continuation_key,
                   "dirLabel" AS dir_label,status,"statusDetail" AS status_detail,
                   nullif(weekly::text,'[]') AS quota_json,api::text AS api_json,"agyPool"::text AS pool_json,coalesce(team,false) AS team
            FROM jsonb_to_recordset($3::text::jsonb) AS a(id text,engine text,name text,
                "builtIn" boolean,"isDefault" boolean,"sharedHome" boolean,"continuationKey" text,
                "dirLabel" text,status text,"statusDetail" text,weekly jsonb,api jsonb,"agyPool" jsonb,team boolean)
        ), removed AS (
            DELETE FROM app.cli_agent_accounts old WHERE old.wid=$1 AND old.device_id=$2
              AND NOT EXISTS (SELECT FROM incoming i WHERE i.id=old.account_id)
        )
        INSERT INTO app.cli_agent_accounts(wid,device_id,account_id,engine,name,built_in,is_default,
            shared_home,continuation_key,dir_label,status,status_detail,quota_json,api_json,pool_json,team,updated_at)
        SELECT $1,$2,i.id,i.engine,i.name,i.built_in,i.is_default,i.shared_home,i.continuation_key,
               i.dir_label,i.status,i.status_detail,i.quota_json,i.api_json,i.pool_json,i.team,$4
        FROM incoming i
        LEFT JOIN app.cli_agent_accounts a ON a.wid=$1 AND a.device_id=$2 AND a.account_id=i.id
        WHERE a.account_id IS NULL OR
          (a.engine,a.name,a.built_in,a.is_default,a.shared_home,a.continuation_key,a.dir_label,
           a.status,a.status_detail,a.quota_json,a.api_json,a.pool_json,a.team) IS DISTINCT FROM
          (i.engine,i.name,i.built_in,i.is_default,i.shared_home,i.continuation_key,i.dir_label,
           i.status,i.status_detail,i.quota_json,i.api_json,i.pool_json,i.team)
        ON CONFLICT (wid,device_id,account_id) DO UPDATE SET
          (engine,name,built_in,is_default,shared_home,continuation_key,dir_label,
           status,status_detail,quota_json,api_json,pool_json,team,updated_at) =
          (excluded.engine,excluded.name,excluded.built_in,excluded.is_default,excluded.shared_home,
           excluded.continuation_key,excluded.dir_label,excluded.status,excluded.status_detail,
           excluded.quota_json,excluded.api_json,excluded.pool_json,excluded.team,excluded.updated_at)"#)
            .bind(w).bind(&snapshot.device).bind(&snapshot.encoded).bind(now_ms())
            .execute(self.connection()).await.map_err(db_error)?;
        Ok(snapshot.rows)
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;

#[cfg(all(test, feature = "test-support"))]
mod plans;
pub struct StatsBinding {
    pub wid: Uuid,
    pub user: String,
    pub workspace: String,
    pub subject: String,
    pub display: Option<String>,
}
impl<M: Send> PgTx<M> {
    /// For D02's scoped G-side reader. The runtime role cannot read
    /// credentials, and receives only the current owner's public identity.
    pub async fn cli_stats_binding(&mut self) -> Result<Option<StatsBinding>> {
        let wid = self.context().wid();
        let row:Option<(String,String,String,String,String,String)>=sqlx::query_as(
            "SELECT w.id,u.id,e.subject,u.display_name,e.issuer,e.id FROM control.identity_provider p
             JOIN control.external_identities e ON e.wid=p.wid AND e.id=p.external_identity_id AND e.issuer=p.base_url
             JOIN control.users u ON u.wid=e.wid AND u.id=e.user_id AND u.status='active'
             JOIN control.workspaces w ON w.wid=u.wid AND w.owner_user_id=u.id AND w.status='active'
             WHERE p.wid=$1 AND p.id=1 AND p.connected AND e.status='active' AND e.revoked_at IS NULL
             AND NOT EXISTS(SELECT FROM control.deleted_subjects x WHERE x.wid=e.wid AND x.issuer=e.issuer AND x.subject=e.subject)")
           .bind(wid).fetch_optional(self.connection()).await.map_err(db_error)?;
        if self.signup_slot.is_some()
            && let Some((_, _, subject, _, issuer, ext_id)) = &row
        {
            self.verify_signup_bound_identity(issuer, subject, ext_id)
                .await?;
        }
        Ok(row.and_then(|(workspace, user, subject, name, _, _)| {
            let subject = subject.trim();
            let display = name.trim();
            (!subject.is_empty()).then(|| StatsBinding {
                wid,
                user,
                workspace,
                subject: subject.into(),
                display: (!display.is_empty()).then(|| display.into()),
            })
        }))
    }
}
