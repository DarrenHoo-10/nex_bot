//! Only repositories inside this crate can see the SQLx transaction.
mod boards;
pub(crate) mod capacity;
mod events;
mod outbox;
pub mod probe_todos;
pub mod probe_use;
pub mod registration;
mod retention;
mod savepoint;
pub mod site;
pub(crate) mod views;
pub use outbox::{Attempt, Decision, Outcome};
pub use retention::{
    DEFAULT_QUEUE_PRUNE_BATCH, DEFAULT_QUEUE_RETENTION_MS, MAX_QUEUE_PRUNE_BATCH, PruneReport,
};

/// Well-known commit notice topics.
/// `STATE` announces a published workspace cursor, never just a write.
/// Fine-grained queue topics let background jobs wake without `"state"` storms.
pub mod topics {
    pub const STATE: &str = "state";
    pub const OUTBOX: &str = "outbox";
    pub const CLI_TEAM: &str = "cli.team";
    pub const CLI_QUEUE: &str = "cli.queue";
    pub const CLI_REQUESTS: &str = "cli.requests";
    pub const VAULT_CLI: &str = "vault.cli";
    pub const PUSH: &str = "push";
    pub const FEISHU: &str = "feishu";
    pub const WECOM: &str = "wecom";
    pub const MEMORY: &str = "memory";
}
#[cfg(feature = "test-support")]
pub mod fixture;

use crate::Store;
use crate::events::{Cursor, EffectKey, InputKey, RequestHash};
use core_domain::{
    CoreError, Result,
    access::{Lease, LeaseAuthority, LeaseClaim, WorkspaceContext, WriteFence},
    ports::Call,
};
use sqlx::{PgPool, Postgres, Transaction, postgres::PgPoolOptions};
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::{OnceCell, broadcast, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Only the schema owner applies files. Import principals recheck the
/// same postcondition and have no DDL rights to repair a missing trigger.
pub enum Migration<'a> {
    Apply(&'a std::path::Path),
    VerifyImport,
}
pub async fn migrate(
    pool: &PgPool,
    mode: Migration<'_>,
) -> std::result::Result<(), sqlx::migrate::MigrateError> {
    if let Migration::Apply(path) = mode {
        sqlx::migrate::Migrator::new(path.to_path_buf())
            .await?
            .run(pool)
            .await?;
    }
    // Re-run even when SQLx skipped every file, including version 999.
    sqlx::query("SELECT control.attach_bot_scope()")
        .execute(pool)
        .await?;
    Ok(())
}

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
    pub cursor: Option<Cursor>,
}

#[derive(Clone)]
pub struct PgStore {
    catalog: Arc<crate::domains::memory::CatalogCache>,
    boards: Arc<boards::Cache>,
    pool: PgPool,
    permit: Permit,
    edge: bool,
    site_owner: Option<core_domain::site::account::SiteOwner>,
    signup_slot: Option<crate::domains::identity::SignupSlotPin>,
    forward_owner: Option<core_domain::site::account::ForwardOwner>,
    boot: Uuid,
    generation: Arc<OnceCell<i64>>,
    views: Option<Arc<views::Views>>,
    notices: broadcast::Sender<Notice>,
    topic_notices: broadcast::Sender<Notice>,
    sync_pending: watch::Sender<()>,
    published: watch::Sender<Option<Cursor>>,
    apns_topic: Arc<OnceLock<String>>,
}

/// Facts that are immutable for one read-only REPEATABLE READ snapshot.
/// Never share these with another request, a write, or the next transaction.
#[derive(Default)]
pub(crate) struct ReadFacts {
    pub(crate) session_scope: Option<(String, bool)>,
    pub(crate) memory_enabled: Option<bool>,
}

pub struct PgTx<Mode> {
    pub(crate) read_facts: Option<ReadFacts>,
    pub(crate) catalog: Arc<crate::domains::memory::CatalogCache>,
    pub(crate) write_started: Option<Instant>,
    boards: Arc<boards::Cache>,
    board_edits: boards::Edits,
    cut_id: Uuid,
    sql: Transaction<'static, Postgres>,
    context: WorkspaceContext,
    edge: bool,
    pub(crate) site_owner: Option<core_domain::site::account::SiteOwner>,
    pub(crate) signup_slot: Option<crate::domains::identity::SignupSlotPin>,
    pub(crate) forward_owner: Option<core_domain::site::account::ForwardOwner>,
    mode: Mode,
}
impl<M> PgTx<M> {
    pub(crate) fn connection(&mut self) -> &mut sqlx::PgConnection {
        &mut self.sql
    }
    pub(crate) fn is_edge(&self) -> bool {
        self.edge
    }
}
#[derive(Default)]
pub struct Reader {
    views: Option<Arc<views::Views>>,
    inbox: u64,
    cli: u64,
}
pub struct Writer {
    views: Option<Arc<views::Views>>,
    fence: WriteFence,
    revoked: CancellationToken,
    pending: HashMap<InputKey, RequestHash>,
    effects: Vec<EffectKey>,
    topics: BTreeSet<&'static str>,
    notices: broadcast::Sender<Notice>,
    topic_notices: broadcast::Sender<Notice>,
    sync_pending: watch::Sender<()>,
    published: watch::Sender<Option<Cursor>>,
    apns_topic: Option<String>,
    forward_files: Option<Box<crate::domains::conversations::ForwardFiles>>,
    commit_checks: Vec<Arc<dyn Fn() -> Result<()> + Send + Sync>>,
    started: Instant,
    items: Vec<savepoint::Item>,
    busy: u32,
    /// An item was left half undone. Nothing may commit any more.
    broken: bool,
}
pub type PgRead = PgTx<Reader>;
pub type PgWrite = PgTx<Writer>;

impl<M> PgTx<M> {
    /// The trusted cut verified by check_read or bind_writer, independent of SQL settings.
    pub(crate) fn cut_id(&self) -> Uuid {
        self.cut_id
    }
}

/// Shared SQLx classification for runtime and offline import. This only
/// classifies a failure. It does not authorize retrying the operation.
pub fn db_error(error: sqlx::Error) -> CoreError {
    if matches!(error, sqlx::Error::PoolTimedOut) {
        return CoreError::Busy;
    }
    match error.as_database_error().and_then(|e| e.code()).as_deref() {
        Some("P7001") => CoreError::StaleFence,
        Some("42501") => CoreError::Forbidden,
        Some("23505") => CoreError::Conflict,
        Some("55P03" | "40P01" | "40001" | "57014" | "25P03" | "25P04") => CoreError::Busy,
        _ => CoreError::Internal,
    }
}
fn number(n: u64) -> Result<i64> {
    n.try_into().map_err(|_| CoreError::Invalid)
}

/// Classification for a single `PgStore::try_activate` attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActivationError {
    /// Another live boot currently holds `control.lease` (`P7001 occupied`).
    /// This boot has never acquired a lease and its permit is NOT revoked, so
    /// startup callers may retry with bounded backoff until the old lease ends.
    Occupied,
    /// Transient database contention or timeout while claiming (`Busy`);
    /// permit is NOT revoked and startup callers may retry.
    Transient(CoreError),
    /// Non-retryable activation error (`P7001 inactive`/`expired`/`stale`,
    /// `Forbidden`, `Invalid`, or already-revoked permit).
    Fatal(CoreError),
}

impl ActivationError {
    pub fn core_error(self) -> CoreError {
        match self {
            Self::Occupied => CoreError::StaleFence,
            Self::Transient(err) | Self::Fatal(err) => err,
        }
    }

    pub fn retryable(&self) -> bool {
        matches!(self, Self::Occupied | Self::Transient(_))
    }
}

// control.claim uses the same SQLSTATE for distinct lease failures. Only
// log known literals before db_error collapses them into StaleFence.
fn classify_claim_error(error: sqlx::Error, log_retryable: bool) -> ActivationError {
    let reason = error
        .as_database_error()
        .and_then(|db| claim_reason(db.code().as_deref(), db.message()));
    let classified = if reason == Some("P7001 occupied") {
        ActivationError::Occupied
    } else {
        match db_error(error) {
            CoreError::Busy => ActivationError::Transient(CoreError::Busy),
            other => ActivationError::Fatal(other),
        }
    };
    if let Some(reason) = reason
        && (!classified.retryable() || log_retryable)
    {
        eprintln!("WARN: control.claim failed ({reason})");
    }
    classified
}

fn classify_core_activation_error(error: CoreError) -> ActivationError {
    match error {
        CoreError::Busy => ActivationError::Transient(CoreError::Busy),
        other => ActivationError::Fatal(other),
    }
}

fn claim_reason(code: Option<&str>, message: &str) -> Option<&'static str> {
    match (code?, message) {
        ("P7001", "inactive") => Some("P7001 inactive"),
        ("P7001", "occupied") => Some("P7001 occupied"),
        ("P7001", "expired") => Some("P7001 expired"),
        ("P7001", _) => Some("P7001 stale"),
        ("57014", _) => Some("57014 query cancelled or timed out"),
        ("55P03", _) => Some("55P03 lock unavailable"),
        _ => None,
    }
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

    pub async fn connect_shared_pool(
        url: &str,
        max_connections: u32,
        idle_timeout: Duration,
    ) -> Result<PgPool> {
        if max_connections == 0 || idle_timeout.is_zero() {
            return Err(CoreError::Invalid);
        }
        PgPoolOptions::new()
            .max_connections(max_connections)
            .min_connections(0)
            .idle_timeout(Some(idle_timeout))
            .acquire_timeout(Duration::from_secs(2))
            .connect(url)
            .await
            .map_err(db_error)
    }

    pub async fn from_shared_pool(pool: PgPool, permit: Permit) -> Result<Self> {
        if permit.wid.is_nil() || permit.cut_id.is_nil() {
            return Err(CoreError::Invalid);
        }
        let permitted: bool = sqlx::query_scalar(
            "SELECT control.allowed($1,ARRAY['runtime']) AND NOT control.allowed($1,ARRAY['edge'])",
        )
        .bind(permit.wid)
        .fetch_one(&pool)
        .await
        .map_err(db_error)?;
        if !permitted {
            return Err(CoreError::Forbidden);
        }
        let views = Self::workspace_views(&pool).await?;
        Ok(Self {
            boards: Arc::default(),
            catalog: Arc::default(),
            pool,
            views,
            edge: false,
            permit,
            site_owner: None,
            signup_slot: None,
            forward_owner: None,
            boot: Uuid::new_v4(),
            generation: Arc::default(),
            notices: broadcast::channel(256).0,
            topic_notices: broadcast::channel(512).0,
            sync_pending: watch::channel(()).0,
            published: watch::channel(None).0,
            apns_topic: Arc::new(OnceLock::new()),
        })
    }

    pub(crate) async fn from_pool(pool: PgPool, permit: Permit) -> Result<Self> {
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
        let views = if edge {
            None
        } else {
            Self::workspace_views(&pool).await?
        };
        Ok(Self {
            boards: Arc::default(),
            catalog: Arc::default(),
            pool,
            views,
            edge,
            permit,
            site_owner: None,
            signup_slot: None,
            forward_owner: None,
            boot: Uuid::new_v4(),
            generation: Arc::default(),
            notices: broadcast::channel(256).0,
            topic_notices: broadcast::channel(512).0,
            sync_pending: watch::channel(()).0,
            published: watch::channel(None).0,
            apns_topic: Arc::new(OnceLock::new()),
        })
    }

    async fn workspace_views(pool: &PgPool) -> Result<Option<Arc<views::Views>>> {
        // Keep uncached reads working during a rolling schema upgrade.
        let enabled: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid=p.pronamespace
             WHERE n.nspname='app' AND p.proname='projection_hint')")
            .fetch_one(pool).await.map_err(db_error)?;
        Ok(enabled.then(Arc::default))
    }

    pub(crate) fn edge_role(&self) -> bool {
        self.edge
    }
    pub(crate) fn permit_wid(&self) -> Uuid {
        self.permit.wid
    }
    pub(crate) fn has_owner_pin(&self) -> bool {
        self.site_owner.is_some() || self.signup_slot.is_some() || self.forward_owner.is_some()
    }
    pub fn is_forward_migrated(&self) -> bool {
        self.forward_owner.is_some()
    }
    pub(crate) fn set_forward_owner(&mut self, owner: core_domain::site::account::ForwardOwner) {
        self.forward_owner = Some(owner);
    }
    pub(crate) fn signup_slot(&self) -> Option<&crate::domains::identity::SignupSlotPin> {
        self.signup_slot.as_ref()
    }
    pub(crate) fn set_signup_slot(&mut self, pin: crate::domains::identity::SignupSlotPin) {
        self.signup_slot = Some(pin);
    }
    pub(crate) async fn scoped_read(&self) -> Result<Transaction<'static, Postgres>> {
        self.scoped(true).await
    }

    pub fn enable_apns(&self, topic: &str) {
        if !self.edge && !topic.is_empty() {
            let _ = self.apns_topic.set(topic.to_owned());
        }
    }

    pub(crate) fn check_log_writer(&self, cut: Uuid, wid: Uuid, edge: bool) -> Result<()> {
        if self.generation.get().is_none()
            || self.permit.revoked.is_cancelled()
            || self.permit.cut_id != cut
            || self.permit.wid != wid
            || self.edge != edge
        {
            return Err(CoreError::StaleFence);
        }
        Ok(())
    }
    /// Coalesced per-store hints. Subscribe before listing the durable queue.
    pub fn watch_sync_outbox(&self) -> watch::Receiver<()> {
        self.sync_pending.subscribe()
    }

    /// Subscribe before reading the workspace snapshot. This value is only
    /// a wakeup hint. The durable head is authoritative even after a restart.
    pub fn watch_sync(&self) -> watch::Receiver<Option<Cursor>> {
        self.published.subscribe()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Notice> {
        self.notices.subscribe()
    }
    /// Subscribe only to fine-grained commit topics (never flooded by `"state"`
    /// SSE broadcasts). Used by background queue jobs to avoid thundering-herd
    /// wakeups and broadcast lag from unrelated table commits.
    pub fn subscribe_topics(&self) -> broadcast::Receiver<Notice> {
        self.topic_notices.subscribe()
    }

    /// In-memory retries have no transaction from which to emit a commit hint.
    pub fn wake_knowledge_queue(&self) {
        let _ = self.topic_notices.send(Notice {
            wid: self.permit.wid,
            topic: "knowledge.model",
            cursor: None,
        });
    }
    pub fn wake_cli_queue(&self) {
        let _ = self.topic_notices.send(Notice {
            wid: self.permit.wid,
            topic: topics::CLI_QUEUE,
            cursor: None,
        });
    }
    pub fn revoked(&self) -> CancellationToken {
        self.permit.revoked.child_token()
    }

    async fn begin(
        &self,
        ctx: &WorkspaceContext,
        read: bool,
    ) -> Result<Transaction<'static, Postgres>> {
        self.check_scope(ctx)?;
        self.scoped(read).await
    }
    fn check_scope(&self, ctx: &WorkspaceContext) -> Result<()> {
        if self.permit.wid != ctx.wid() {
            return Err(CoreError::Forbidden);
        }
        if self.permit.revoked.is_cancelled() || self.permit.cut_epoch != ctx.cut_epoch() {
            return Err(CoreError::StaleFence);
        }
        Ok(())
    }
    async fn scoped(&self, read: bool) -> Result<Transaction<'static, Postgres>> {
        if self.permit.revoked.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        if read {
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
        }
        let wid = self.permit.wid.to_string();
        let limit = if read {
            "0".to_owned()
        } else {
            format!("{}ms", savepoint::WRITE_LIMIT.as_millis())
        };
        let bound:String=sqlx::query_scalar("SELECT set_config('app.wid',$1,true),set_config('lock_timeout','200ms',true),set_config('statement_timeout','2s',true),set_config('idle_in_transaction_session_timeout','2s',true),set_config('transaction_timeout',$2,true),set_config('jit','off',true)")
            .bind(&wid).bind(limit).fetch_one(&mut *tx).await.map_err(db_error)?;
        if bound != wid {
            return Err(CoreError::Forbidden);
        }
        Ok(tx)
    }

    /// Check ownership without extending it or acquiring a new generation.
    pub async fn validate(&self, ctx: &WorkspaceContext, fence: &WriteFence) -> Result<()> {
        self.matches(ctx, fence)?;
        let mut tx = self.begin(ctx, true).await?;
        let result = sqlx::query("SELECT control.validate($1,$2,$3,$4)")
            .bind(fence.cut_id())
            .bind(number(fence.cut_epoch())?)
            .bind(self.boot)
            .bind(number(fence.epoch())?)
            .execute(&mut *tx)
            .await
            .map_err(db_error);
        self.checked(result)?;
        tx.rollback().await.map_err(db_error)
    }
    fn checked<T>(&self, result: Result<T>) -> Result<T> {
        if matches!(result, Err(CoreError::StaleFence)) {
            self.revoke();
        }
        result
    }
    pub fn revoke(&self) {
        self.permit.revoked.cancel();
    }
    pub async fn renew(&self, ctx: &WorkspaceContext, fence: &WriteFence) -> Result<()> {
        self.check_scope(ctx)?;
        self.matches(ctx, fence)?;
        self.renew_current().await
    }
    pub async fn renew_current(&self) -> Result<()> {
        let epoch = self.generation.get().ok_or(CoreError::StaleFence)?;
        let mut tx = self.scoped(false).await?;
        let result = sqlx::query("SELECT control.renew($1,$2,$3,$4)")
            .bind(self.permit.cut_id)
            .bind(number(self.permit.cut_epoch)?)
            .bind(self.boot)
            .bind(epoch)
            .execute(&mut *tx)
            .await
            .map_err(db_error);
        self.checked(result)?;
        tx.commit().await.map_err(db_error)
    }

    /// Revoke local writer authority and voluntarily delete this boot's
    /// PostgreSQL fencing lease after graceful drain completes. Returns
    /// `Ok(true)` if this boot's lease row was deleted, or `Ok(false)` if this
    /// store never activated a lease or was already superseded/expired.
    pub async fn release(&self) -> Result<bool> {
        self.revoke();
        let Some(&epoch) = self.generation.get() else {
            return Ok(false);
        };
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        let wid = self.permit.wid.to_string();
        let bound: String = sqlx::query_scalar(
            "SELECT set_config('app.wid',$1,true),set_config('lock_timeout','500ms',true),set_config('statement_timeout','1500ms',true),set_config('idle_in_transaction_session_timeout','1500ms',true),set_config('transaction_timeout','1500ms',true),set_config('jit','off',true)",
        )
        .bind(&wid)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_error)?;
        if bound != wid {
            return Err(CoreError::Forbidden);
        }
        let released: bool = sqlx::query_scalar("SELECT control.release($1,$2,$3,$4)")
            .bind(self.permit.cut_id)
            .bind(number(self.permit.cut_epoch)?)
            .bind(self.boot)
            .bind(epoch)
            .fetch_one(&mut *tx)
            .await
            .map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        Ok(released)
    }

    /// Single-flight ownership and crash recovery, once per process boot.
    pub async fn activate(&self) -> Result<()> {
        match self.try_activate_inner(true).await {
            Ok(()) => Ok(()),
            Err(error) => self.checked(Err(error.core_error())),
        }
    }

    /// Single activation attempt that preserves the distinction between a
    /// retryable `P7001 occupied` / transient `Busy` failure (leaving the
    /// permit unrevoked for bounded startup backoff) and a fatal failure.
    pub async fn try_activate(&self) -> std::result::Result<(), ActivationError> {
        self.try_activate_inner(false).await
    }

    async fn try_activate_inner(
        &self,
        log_retryable: bool,
    ) -> std::result::Result<(), ActivationError> {
        if self.permit.revoked.is_cancelled() {
            return Err(ActivationError::Fatal(CoreError::StaleFence));
        }
        let result = self
            .generation
            .get_or_try_init(|| async {
                let mut tx = self
                    .scoped(false)
                    .await
                    .map_err(classify_core_activation_error)?;
                let epoch: i64 = sqlx::query_scalar("SELECT control.claim($1,$2,$3)")
                    .bind(self.permit.cut_id)
                    .bind(number(self.permit.cut_epoch).map_err(ActivationError::Fatal)?)
                    .bind(self.boot)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|error| classify_claim_error(error, log_retryable))?;
                if !self.edge {
                    sqlx::query("SELECT control.bind_writer($1,$2,$3,$4)")
                        .bind(self.permit.cut_id)
                        .bind(number(self.permit.cut_epoch).map_err(ActivationError::Fatal)?)
                        .bind(self.boot)
                        .bind(epoch)
                        .execute(&mut *tx)
                        .await
                        .map_err(|error| classify_core_activation_error(db_error(error)))?;
                    outbox::recover(&mut tx, self.permit.wid, epoch)
                        .await
                        .map_err(classify_core_activation_error)?;
                    sqlx::query("UPDATE app.sync_head SET boot_id=$2 WHERE wid=$1 AND boot_id<>$2")
                        .bind(self.permit.wid)
                        .bind(self.boot)
                        .execute(&mut *tx)
                        .await
                        .map_err(|error| classify_core_activation_error(db_error(error)))?;
                }
                if self.permit.revoked.is_cancelled() {
                    return Err(ActivationError::Fatal(CoreError::StaleFence));
                }
                tx.commit()
                    .await
                    .map_err(|error| classify_core_activation_error(db_error(error)))?;
                Ok(epoch)
            })
            .await;
        if matches!(result, Err(ActivationError::Fatal(CoreError::StaleFence))) {
            self.revoke();
        }
        result.map(|_| ())
    }

    fn matches(&self, ctx: &WorkspaceContext, f: &WriteFence) -> Result<()> {
        if f.wid() != ctx.wid() {
            return Err(CoreError::Forbidden);
        }
        if self.generation.get().copied() != Some(number(f.epoch())?)
            || f.cut_id() != self.permit.cut_id
            || f.cut_epoch() != ctx.cut_epoch()
            || f.owner_boot() != self.boot
        {
            return Err(CoreError::StaleFence);
        }
        Ok(())
    }
}

impl LeaseAuthority for PgStore {
    async fn claim(&self, claim: LeaseClaim<'_>, call: &Call) -> Result<Lease> {
        let ctx = claim.context();
        call.check()?;
        self.check_scope(ctx)?;
        self.activate().await?;
        let epoch = *self.generation.get().ok_or(CoreError::StaleFence)?;
        self.check_scope(ctx)?;
        Ok(claim.issue(
            self.permit.cut_id,
            self.boot,
            epoch.try_into().map_err(|_| CoreError::StaleFence)?,
        ))
    }
}

impl Store for PgStore {
    type Read = PgRead;
    type Write = PgWrite;
    async fn read(&self, ctx: &WorkspaceContext) -> Result<PgRead> {
        let mode = self
            .views
            .as_ref()
            .filter(|_| self.generation.get().is_some())
            .map(|views| views.reader())
            .unwrap_or_default();
        let board_edits = self.boards.read_edits();
        let mut sql = self.begin(ctx, true).await?;
        let result = sqlx::query("SELECT control.check_read($1,$2,$3)")
            .bind(self.permit.cut_id)
            .bind(number(ctx.cut_epoch())?)
            .bind(self.boot)
            .execute(&mut *sql)
            .await
            .map_err(db_error);
        self.checked(result)?;
        Ok(PgTx {
            boards: self.boards.clone(),
            catalog: self.catalog.clone(),
            write_started: None,
            read_facts: Some(ReadFacts::default()),
            board_edits,
            sql,
            context: ctx.clone(),
            edge: self.edge,
            site_owner: self.site_owner,
            signup_slot: self.signup_slot.clone(),
            forward_owner: self.forward_owner,
            cut_id: self.permit.cut_id,
            mode,
        })
    }
    async fn write(&self, ctx: &WorkspaceContext, fence: &WriteFence) -> Result<PgWrite> {
        self.matches(ctx, fence)?;
        let mut sql = self.begin(ctx, false).await?;
        // The server's limit started a moment ago. Waiting for a connection
        // before that is not part of the transaction.
        let started = Instant::now();
        let result = sqlx::query("SELECT control.bind_writer($1,$2,$3,$4)")
            .bind(fence.cut_id())
            .bind(number(fence.cut_epoch())?)
            .bind(self.boot)
            .bind(number(fence.epoch())?)
            .execute(&mut *sql)
            .await
            .map_err(db_error);
        self.checked(result)?;
        let mode = Writer {
            views: self.views.clone(),
            fence: fence.clone(),
            revoked: self.permit.revoked.clone(),
            pending: HashMap::new(),
            effects: Vec::new(),
            topics: BTreeSet::new(),
            notices: self.notices.clone(),
            topic_notices: self.topic_notices.clone(),
            sync_pending: self.sync_pending.clone(),
            published: self.published.clone(),
            apns_topic: self.apns_topic.get().cloned(),
            forward_files: None,
            commit_checks: Vec::new(),
            started,
            items: Vec::new(),
            busy: 0,
            broken: false,
        };
        Ok(PgTx {
            boards: self.boards.clone(),
            catalog: self.catalog.clone(),
            write_started: Some(started),
            read_facts: None,
            board_edits: Default::default(),
            sql,
            context: ctx.clone(),
            edge: self.edge,
            site_owner: self.site_owner,
            signup_slot: self.signup_slot.clone(),
            forward_owner: self.forward_owner,
            cut_id: self.permit.cut_id,
            mode,
        })
    }
}
impl PgWrite {
    pub(crate) fn forward_files(&mut self) -> &mut crate::domains::conversations::ForwardFiles {
        self.mode.forward_files.get_or_insert_with(Default::default)
    }
    pub fn fence(&self) -> &WriteFence {
        &self.mode.fence
    }
    pub fn apns_topic(&self) -> Option<&str> {
        self.mode.apns_topic.as_deref()
    }
    /// Revalidate local authority after all database waits, immediately before
    /// COMMIT. Checks apply to the whole transaction and must never perform I/O.
    pub fn check_before_commit(&mut self, check: Arc<dyn Fn() -> Result<()> + Send + Sync>) {
        self.mode.commit_checks.push(check);
    }
    /// Lossy hints only. Durable work must also be discoverable in the DB.
    pub fn notify_on_commit(&mut self, topic: &'static str) {
        self.mode.topics.insert(topic);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_diagnostics_only_use_known_codes_and_reasons() {
        assert_eq!(
            claim_reason(Some("P7001"), "inactive"),
            Some("P7001 inactive")
        );
        assert_eq!(
            claim_reason(Some("P7001"), "occupied"),
            Some("P7001 occupied")
        );
        assert_eq!(
            claim_reason(Some("P7001"), "occupied\nprivate data"),
            Some("P7001 stale")
        );
        assert_eq!(claim_reason(Some("unknown"), "private data"), None);
    }

    #[test]
    fn pool_exhaustion_is_busy_but_pool_shutdown_is_not() {
        assert_eq!(db_error(sqlx::Error::PoolTimedOut), CoreError::Busy);
        assert_eq!(db_error(sqlx::Error::PoolClosed), CoreError::Internal);
    }

    #[tokio::test]
    async fn connect_shared_pool_rejects_zero_limits() {
        assert_eq!(
            PgStore::connect_shared_pool("postgres://localhost/test", 0, Duration::from_secs(30))
                .await
                .unwrap_err(),
            CoreError::Invalid
        );
        assert_eq!(
            PgStore::connect_shared_pool("postgres://localhost/test", 4, Duration::ZERO)
                .await
                .unwrap_err(),
            CoreError::Invalid
        );
    }

    #[cfg(feature = "test-support")]
    #[tokio::test]
    async fn database_timeouts_are_retryable_without_hiding_conflicts() {
        fixture::isolated(|db| async move {
            for (code, expected) in [
                ("57014", CoreError::Busy),
                ("25P03", CoreError::Busy),
                ("25P04", CoreError::Busy),
                ("55P03", CoreError::Busy),
                ("40P01", CoreError::Busy),
                ("40001", CoreError::Busy),
                ("23505", CoreError::Conflict),
                ("42501", CoreError::Forbidden),
                ("P7001", CoreError::StaleFence),
                ("22012", CoreError::Internal),
            ] {
                let statement = format!("DO $$ BEGIN RAISE SQLSTATE '{code}'; END $$");
                let error = sqlx::query(&statement)
                    .execute(&db.admin)
                    .await
                    .expect_err("injected");
                assert_eq!(db_error(error), expected, "{code}");
            }
        })
        .await;
    }
}
