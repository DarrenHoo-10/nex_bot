//! Private W-side cutover operation. Only W's existing runtime role and
//! fence are accepted. No device, model, job, notification or login APIs.
use core_domain::access::WriteFence;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

type Result<T> = std::result::Result<T, sqlx::Error>;
fn invalid() -> sqlx::Error {
    sqlx::Error::Protocol("cutover todo check failed".into())
}

pub fn marker(cut: Uuid, run: Uuid) -> String {
    format!("cut-probe-{cut}-{run}")
}

#[derive(Clone)]
pub struct ProbeTodos {
    pool: PgPool,
    fence: WriteFence,
    revoked: tokio_util::sync::CancellationToken,
    window: Option<std::sync::Arc<dyn Fn(bool) -> bool + Send + Sync>>,
}

impl super::PgStore {
    pub fn probe_todos(&self, fence: WriteFence) -> Result<ProbeTodos> {
        if self.edge
            || self.permit.revoked.is_cancelled()
            || self.permit.wid != fence.wid()
            || self.permit.cut_id != fence.cut_id()
            || self.permit.cut_epoch != fence.cut_epoch()
            || self.boot != fence.owner_boot()
            || self.generation.get().copied() != i64::try_from(fence.epoch()).ok()
        {
            return Err(invalid());
        }
        Ok(ProbeTodos {
            pool: self.pool.clone(),
            fence,
            revoked: self.permit.revoked.clone(),
            window: None,
        })
    }
}
impl ProbeTodos {
    pub fn with_window(mut self, gate: impl Fn(bool) -> bool + Send + Sync + 'static) -> Self {
        self.window = Some(std::sync::Arc::new(gate));
        self
    }
    fn permitted(&self, cleanup: bool) -> bool {
        !self.revoked.is_cancelled() && self.window.as_ref().is_none_or(|check| check(cleanup))
    }
    pub fn fence(&self) -> &WriteFence {
        &self.fence
    }
    fn tag(&self, id: &str) -> Result<String> {
        let cut = self.fence.cut_id();
        let raw = id
            .strip_prefix(&format!("cut-probe-{cut}-"))
            .ok_or_else(invalid)?;
        let run = Uuid::parse_str(raw).map_err(|_| invalid())?;
        if cut.is_nil() || run.is_nil() || run.to_string() != raw {
            return Err(invalid());
        }
        Ok(format!(
            "cut-probe-v1/{}/{}",
            self.fence.cut_id(),
            self.fence.cut_epoch()
        ))
    }
    async fn begin(&self, write: bool) -> Result<Transaction<'static, Postgres>> {
        if self.revoked.is_cancelled() {
            return Err(invalid());
        }
        let mut tx = self.pool.begin().await?;
        if !write {
            sqlx::query("SET TRANSACTION READ ONLY")
                .execute(&mut *tx)
                .await?;
        }
        let f = &self.fence;
        sqlx::query("SELECT set_config('app.wid',$1,true),set_config('transaction_timeout','2s',true),set_config('lock_timeout','300ms',true)")
            .bind(f.wid().to_string()).execute(&mut *tx).await?;
        let check = if write {
            "SELECT control.bind_writer($1,$2,$3,$4)"
        } else {
            "SELECT control.validate($1,$2,$3,$4)"
        };
        sqlx::query(check)
            .bind(f.cut_id())
            .bind(i64::try_from(f.cut_epoch()).map_err(|_| invalid())?)
            .bind(f.owner_boot())
            .bind(i64::try_from(f.epoch()).map_err(|_| invalid())?)
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }

    /// Read only aggregate projections. No conversation bodies or device
    /// names cross the workspace boundary. The live hub supplies a separate
    /// connection count for comparison at the client.
    pub async fn readings(&self) -> Result<(u64, u64, u64, u64)> {
        let mut tx = self.begin(false).await?;
        let counts:(i64,i64,i64,i64)=sqlx::query_as("SELECT
            (SELECT count(*) FROM app.cli_agent_sessions WHERE wid=app.current_wid()),
            (SELECT count(*) FROM app.conversations WHERE wid=app.current_wid() AND status<>'deleted' AND owner_user_id='local-owner'),
            count(*),count(*) FILTER(WHERE connection IS NOT NULL)
            FROM app.devices WHERE wid=app.current_wid() AND status='bound' AND workspace_id='personal' AND owner_user_id='local-owner'")
            .fetch_one(&mut *tx).await?;
        tx.rollback().await?;
        Ok((
            counts.0 as u64,
            counts.1 as u64,
            counts.2 as u64,
            counts.3 as u64,
        ))
    }

    /// Insert an undated, unassigned row already marked done.
    /// Resolve the deferred sync cursor under
    /// its own transaction lock so a concurrent event cannot take its place.
    pub async fn create(&self, id: &str) -> Result<(i64, Uuid)> {
        let tag = self.tag(id)?;
        let mut tx = self.begin(true).await?;
        sqlx::query("INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,description,undated,priority,status,created_at,updated_at)
         SELECT app.current_wid(),$1,'personal','local-owner',$1,$2,true,'低','done',ms,ms
         FROM (SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint ms) t")
            .bind(id).bind(tag).execute(&mut *tx).await?;
        sqlx::query("SET CONSTRAINTS ALL IMMEDIATE")
            .execute(&mut *tx)
            .await?;
        let receipt=sqlx::query_as("SELECT h.cursor_value,h.boot_id FROM app.sync_head h JOIN app.sync_event e
            ON e.wid=h.wid AND e.seq=h.cursor_value AND e.kind='state' AND e.xmin=pg_current_xact_id()::xid WHERE h.wid=app.current_wid()")
            .fetch_one(&mut *tx).await?;
        // Audit rows are immutable. Roll back the entire synthetic write
        // if a future trigger ever starts creating one.
        let audited:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.audit_records WHERE wid=app.current_wid() AND entity_id=$1)")
            .bind(id).fetch_one(&mut *tx).await?;
        if audited || !self.permitted(false) {
            return Err(invalid());
        }
        tx.commit().await?;
        Ok(receipt)
    }
    /// Read the exact event in a separate, read-only transaction. The
    /// anonymous state event remains in the regular sync stream.
    pub async fn event(&self, id: &str, cursor: i64, boot: Uuid) -> Result<(i64, Uuid)> {
        let tag = self.tag(id)?;
        let mut tx = self.begin(false).await?;
        let row = sqlx::query_as(
            "SELECT e.seq,h.boot_id FROM app.sync_event e
          JOIN app.sync_head h ON h.wid=e.wid AND h.cursor_value>=e.seq
          JOIN app.todos t ON t.wid=e.wid AND t.id=$1
          WHERE e.wid=app.current_wid() AND e.kind='state' AND e.seq=$2 AND h.boot_id=$3
          AND t.title=t.id AND t.description=$4 AND t.status='done' AND t.deleted_at IS NULL
          AND t.bot_id IS NULL AND t.task_id IS NULL AND t.undated AND t.due_date=''
          AND t.version=1 AND t.xmin=e.xmin AND t.workspace_id='personal' AND t.owner_user_id='local-owner'",
        )
        .bind(id)
        .bind(cursor)
        .bind(boot)
        .bind(tag)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(row)
    }
    pub async fn delete_and_count(&self, id: &str) -> Result<u64> {
        let tag = self.tag(id)?;
        let mut tx = self.begin(true).await?;
        let owned = sqlx::query_scalar::<_, bool>(
            "SELECT title=id AND description=$2 AND status='done' AND undated AND due_date=''
               AND task_id IS NULL AND bot_id IS NULL AND version=1 AND deleted_at IS NULL
               AND owner_user_id='local-owner' AND workspace_id='personal'
             FROM app.todos WHERE wid=app.current_wid() AND id=$1 FOR UPDATE",
        )
        .bind(id)
        .bind(tag)
        .fetch_optional(&mut *tx)
        .await?;
        match owned {
            Some(true) => {
                sqlx::query(
                    "DELETE FROM app.todo_events WHERE wid=app.current_wid() AND todo_id=$1",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
                sqlx::query("DELETE FROM app.todos WHERE wid=app.current_wid() AND id=$1")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            Some(false) => return Err(invalid()),
            None => {} // A lost cleanup receipt may be retried.
        }
        // The dedicated insert bypasses user-facing notices and audit hooks.
        // Audit is immutable. Never weaken that guarantee to conceal residue.
        if !self.permitted(true) {
            return Err(invalid());
        }
        tx.commit().await?;
        let mut read = self.begin(false).await?;
        let n: i64 = sqlx::query_scalar(
            "SELECT
            (SELECT count(*) FROM app.todos WHERE wid=app.current_wid() AND id=$1)+
            (SELECT count(*) FROM app.todo_events WHERE wid=app.current_wid() AND todo_id=$1)+
            (SELECT count(*) FROM app.audit_records WHERE wid=app.current_wid() AND entity_id=$1)+
            (SELECT count(*) FROM app.todo_tool_receipts WHERE wid=app.current_wid() AND todo_id=$1)+
            (SELECT count(*) FROM app.todo_runs WHERE wid=app.current_wid() AND todo_id=$1)+
            (SELECT count(*) FROM app.todo_attachments WHERE wid=app.current_wid() AND todo_id=$1)",
        )
        .bind(id)
        .fetch_one(&mut *read)
        .await?;
        read.rollback().await?;
        n.try_into().map_err(|_| invalid())
    }
}
