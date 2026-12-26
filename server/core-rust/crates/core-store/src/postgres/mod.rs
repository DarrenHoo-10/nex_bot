//! Only repositories inside this crate can see the SQLx transaction.
mod events;
mod outbox;
pub use outbox::{Attempt, Outcome};
#[cfg(feature = "test-support")]
pub mod fixture;

use crate::Store;
use crate::events::{Cursor, EffectKey, InputKey, RequestHash};
use core_domain::{
    CoreError, Result,
    access::{Lease, LeaseAuthority, WorkspaceContext, WriteFence},
    ports::Call,
};
use sqlx::{PgPool, Postgres, Transaction, postgres::PgPoolOptions};
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Issued by the local cutover controller, never derived from request headers.
/// The controller cancels `revoked` on loss of its channel or a new cut.
#[derive(Clone)]
pub struct Permit {
    pub wid: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub revoked: CancellationToken,
}

#[derive(Clone, Copy)]
pub struct Notice {
    pub wid: Uuid,
    pub topic: &'static str,
    pub cursor: Cursor,
}

#[derive(Clone)]
pub struct PgStore {
    pool: PgPool,
    permit: Permit,
    edge: bool,
    boot: Uuid,
    generation: Arc<OnceLock<i64>>,
    notices: broadcast::Sender<Notice>,
}

pub struct PgTx<Mode> {
    pub(crate) sql: Transaction<'static, Postgres>,
    context: WorkspaceContext,
    edge: bool,
    mode: Mode,
}
pub struct Reader;
pub struct Writer {
    fence: WriteFence,
    revoked: CancellationToken,
    pending: HashMap<InputKey, RequestHash>,
    effects: Vec<EffectKey>,
    topics: BTreeSet<&'static str>,
    notices: broadcast::Sender<Notice>,
}
pub type PgRead = PgTx<Reader>;
pub type PgWrite = PgTx<Writer>;

pub(crate) fn db_error(error: sqlx::Error) -> CoreError {
    match error.as_database_error().and_then(|e| e.code()).as_deref() {
        Some("P7001") => CoreError::StaleFence,
        Some("42501") => CoreError::Forbidden,
        Some("23505") => CoreError::Conflict,
        Some("55P03" | "40P01" | "40001") => CoreError::Busy,
        _ => CoreError::Internal,
    }
}
fn number(n: u64) -> Result<i64> {
    n.try_into().map_err(|_| CoreError::Invalid)
}

impl PgStore {
    pub async fn connect(url: &str, max_connections: u32, permit: Permit) -> Result<Self> {
        if max_connections == 0 || permit.wid.is_nil() || permit.cut_id.is_nil() {
            return Err(CoreError::Invalid);
        }
        let pool = PgPoolOptions::new()
            .max_connections(max_connections)
            .acquire_timeout(Duration::from_secs(2))
            .connect(url)
            .await
            .map_err(db_error)?;
        Self::from_pool(pool, permit).await
    }

    async fn from_pool(pool: PgPool, permit: Permit) -> Result<Self> {
        let permitted: bool =
            sqlx::query_scalar("SELECT control.allowed($1,ARRAY['runtime','edge','shadow'])")
                .bind(permit.wid)
                .fetch_one(&pool)
                .await
                .map_err(db_error)?;
        if !permitted {
            return Err(CoreError::Forbidden);
        }
        let edge = sqlx::query_scalar("SELECT control.allowed($1,ARRAY['edge'])")
            .bind(permit.wid)
            .fetch_one(&pool)
            .await
            .map_err(db_error)?;
        Ok(Self {
            pool,
            edge,
            permit,
            boot: Uuid::new_v4(),
            generation: Arc::default(),
            notices: broadcast::channel(256).0,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Notice> {
        self.notices.subscribe()
    }
    pub fn revoked(&self) -> CancellationToken {
        self.permit.revoked.child_token()
    }

    async fn begin(
        &self,
        ctx: &WorkspaceContext,
        read: bool,
    ) -> Result<Transaction<'static, Postgres>> {
        if self.permit.wid != ctx.wid() {
            return Err(CoreError::Forbidden);
        }
        if self.permit.revoked.is_cancelled() || self.permit.cut_epoch != ctx.cut_epoch() {
            return Err(CoreError::StaleFence);
        }
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        if read {
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
        }
        let wid = ctx.wid().to_string();
        let bound:String=sqlx::query_scalar("SELECT set_config('app.wid',$1,true),set_config('lock_timeout','200ms',true),set_config('statement_timeout','2s',true),set_config('idle_in_transaction_session_timeout','2s',true)")
            .bind(&wid).fetch_one(&mut *tx).await.map_err(db_error)?;
        if bound != wid {
            return Err(CoreError::Forbidden);
        }
        Ok(tx)
    }

    /// Check ownership without extending it or acquiring a new generation.
    pub async fn validate(&self, ctx: &WorkspaceContext, fence: &WriteFence) -> Result<()> {
        let tx = self.write(ctx, fence).await?;
        tx.sql.rollback().await.map_err(db_error)
    }

    /// The controller calls this every five seconds. A failed renewal cannot
    /// resurrect an expired boot or silently acquire a different generation.
    pub async fn renew(&self, ctx: &WorkspaceContext, fence: &WriteFence) -> Result<()> {
        self.matches(ctx, fence)?;
        let mut tx = self.begin(ctx, false).await?;
        sqlx::query("SELECT control.renew($1,$2,$3,$4)")
            .bind(fence.cut_id())
            .bind(number(fence.cut_epoch())?)
            .bind(self.boot)
            .bind(number(fence.epoch())?)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        tx.commit().await.map_err(db_error)
    }

    fn matches(&self, ctx: &WorkspaceContext, f: &WriteFence) -> Result<()> {
        if f.wid() != ctx.wid() {
            return Err(CoreError::Forbidden);
        }
        if f.cut_id() != self.permit.cut_id
            || f.cut_epoch() != ctx.cut_epoch()
            || f.owner_boot() != self.boot
        {
            return Err(CoreError::StaleFence);
        }
        Ok(())
    }
}

impl LeaseAuthority for PgStore {
    async fn claim(&self, ctx: &WorkspaceContext, call: &Call) -> Result<Lease> {
        call.check()?;
        let mut tx = self.begin(ctx, false).await?;
        let known = self.generation.get().copied();
        let epoch = if let Some(epoch) = known {
            epoch
        } else {
            sqlx::query_scalar("SELECT control.claim($1,$2,$3)")
                .bind(self.permit.cut_id)
                .bind(number(ctx.cut_epoch())?)
                .bind(self.boot)
                .fetch_one(&mut *tx)
                .await
                .map_err(db_error)?
        };
        sqlx::query("SELECT control.bind_writer($1,$2,$3,$4)")
            .bind(self.permit.cut_id)
            .bind(number(ctx.cut_epoch())?)
            .bind(self.boot)
            .bind(epoch)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        if known.is_none() && !self.edge {
            outbox::recover(&mut tx, ctx.wid(), epoch).await?;
            sqlx::query("UPDATE app.sync_head SET boot_id=$2 WHERE wid=$1 AND boot_id<>$2")
                .bind(ctx.wid())
                .bind(self.boot)
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
        }
        call.check()?;
        tx.commit().await.map_err(db_error)?;
        if *self.generation.get_or_init(|| epoch) != epoch {
            return Err(CoreError::StaleFence);
        }
        if self.permit.revoked.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        Ok(Lease {
            wid: ctx.wid(),
            cut_epoch: ctx.cut_epoch(),
            cut_id: self.permit.cut_id,
            owner_boot: self.boot,
            epoch: epoch.try_into().map_err(|_| CoreError::StaleFence)?,
        })
    }
}

impl Store for PgStore {
    type Read = PgRead;
    type Write = PgWrite;
    async fn read(&self, ctx: &WorkspaceContext) -> Result<PgRead> {
        let mut sql = self.begin(ctx, true).await?;
        sqlx::query("SELECT control.check_read($1,$2)")
            .bind(self.permit.cut_id)
            .bind(number(ctx.cut_epoch())?)
            .execute(&mut *sql)
            .await
            .map_err(db_error)?;
        Ok(PgTx {
            sql,
            context: ctx.clone(),
            edge: self.edge,
            mode: Reader,
        })
    }
    async fn write(&self, ctx: &WorkspaceContext, fence: &WriteFence) -> Result<PgWrite> {
        self.matches(ctx, fence)?;
        let mut sql = self.begin(ctx, false).await?;
        sqlx::query("SELECT control.bind_writer($1,$2,$3,$4)")
            .bind(fence.cut_id())
            .bind(number(fence.cut_epoch())?)
            .bind(self.boot)
            .bind(number(fence.epoch())?)
            .execute(&mut *sql)
            .await
            .map_err(db_error)?;
        let mode = Writer {
            fence: fence.clone(),
            revoked: self.permit.revoked.clone(),
            pending: HashMap::new(),
            effects: Vec::new(),
            topics: BTreeSet::new(),
            notices: self.notices.clone(),
        };
        Ok(PgTx {
            sql,
            context: ctx.clone(),
            edge: self.edge,
            mode,
        })
    }
}
impl PgWrite {
    pub fn fence(&self) -> &WriteFence {
        &self.mode.fence
    }
    /// Lossy hints only. Durable work must also be discoverable in the DB.
    pub fn notify_on_commit(&mut self, topic: &'static str) {
        self.mode.topics.insert(topic);
    }
}
