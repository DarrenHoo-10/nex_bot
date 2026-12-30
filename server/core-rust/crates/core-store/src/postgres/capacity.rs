//! Optimistic validation for a sum/count with no single business row.
//! Read the revision before counting. Only a successful reservation changes
//! it. Deletions can only add headroom, so they do not contend with inserts.
use super::{PgWrite, db_error};
use core_domain::{CoreError, Result};

pub(crate) const MAX_ATTEMPTS: usize = 5;

pub(crate) type CapacityResult<T> = std::result::Result<T, CapacityError>;

#[derive(Debug)]
pub(crate) enum CapacityError {
    RevisionChanged,
    Other(CoreError),
}

impl From<CoreError> for CapacityError {
    fn from(error: CoreError) -> Self {
        Self::Other(error)
    }
}

impl CapacityError {
    pub(crate) fn into_core(self) -> CoreError {
        match self {
            Self::RevisionChanged => CoreError::Busy,
            Self::Other(error) => error,
        }
    }
}

impl PgWrite {
    pub(crate) async fn begin_capacity_item(&mut self) -> Result<()> {
        if self.mode.revoked.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        self.begin_item().await
    }

    /// Only a stale observation whose savepoint was successfully undone
    /// may be retried. Propagate rollback, release and timer errors directly.
    pub(crate) async fn end_capacity_item<T>(
        &mut self,
        result: CapacityResult<T>,
    ) -> Result<Option<T>> {
        let stale = matches!(result, Err(CapacityError::RevisionChanged));
        let result = self
            .end_item(result.map_err(CapacityError::into_core))
            .await?;
        if stale { Ok(None) } else { result.map(Some) }
    }
}

/// Keep each mutable borrow local to one attempt, without passing a lending
/// async closure across a Send boundary. Only replay transaction-local work.
/// READ COMMITTED gives the next observation and count a fresh snapshot.
macro_rules! retry_capacity {
    ($writer:expr, |$tx:ident| $body:expr) => {
        async {
            let writer: &mut $crate::postgres::PgWrite = $writer;
            for _ in 0..$crate::postgres::capacity::MAX_ATTEMPTS {
                writer.begin_capacity_item().await?;
                let result = async {
                    let $tx = &mut *writer;
                    $body
                }
                .await;
                if let Some(value) = writer.end_capacity_item(result).await? {
                    return Ok(value);
                }
            }
            Err(core_domain::CoreError::Busy)
        }
    };
}
pub(crate) use retry_capacity;

#[derive(Clone, Copy)]
pub(crate) enum Budget {
    VaultSlots,
    VaultReveals,
    ApprovalSlots,
    CliSummary,
    CliNextStep,
    CliTriage,
}

impl Budget {
    fn name(self) -> &'static str {
        match self {
            Self::VaultReveals => "vault-reveals",
            Self::VaultSlots => "vault-slots",
            Self::ApprovalSlots => "approval-slots",
            Self::CliSummary => "cli-session-summary",
            Self::CliNextStep => "cli-next-step",
            Self::CliTriage => "cli-triage",
        }
    }

    pub(crate) async fn observe(self, tx: &mut PgWrite) -> Result<Observation> {
        Observation::read(tx, self.name().into()).await
    }
}

pub(crate) struct Observation {
    budget: String,
    revision: Option<i64>,
}

impl Observation {
    pub(crate) async fn fill_cards(
        tx: &mut PgWrite,
        conversation: Option<&str>,
        requester: &str,
    ) -> Result<Self> {
        let (scope, id) = match conversation {
            Some(id) => ("conversation", id),
            None => ("requester", requester),
        };
        let digest = core_domain::legacy_digest::hash(id);
        Self::read(tx, format!("vault-fill-{scope}:{digest}")).await
    }

    async fn read(tx: &mut PgWrite, budget: String) -> Result<Self> {
        let revision: Option<i64> = sqlx::query_scalar(
            "SELECT revision FROM app.capacity_revisions WHERE wid=app.current_wid() AND budget=$1",
        )
        .bind(&budget)
        .fetch_optional(tx.connection())
        .await
        .map_err(db_error)?;
        Ok(Observation { budget, revision })
    }

    pub(crate) async fn check_current(&self, tx: &mut PgWrite) -> CapacityResult<()> {
        let current = Self::read(tx, self.budget.clone()).await?;
        if current.revision != self.revision {
            return Err(CapacityError::RevisionChanged);
        }
        Ok(())
    }

    pub(crate) async fn reserve(self, tx: &mut PgWrite) -> Result<()> {
        self.try_reserve(tx).await.map_err(CapacityError::into_core)
    }

    pub(crate) async fn try_reserve(self, tx: &mut PgWrite) -> CapacityResult<()> {
        let change = match self.revision {
            Some(version) => {
                sqlx::query(
                    "UPDATE app.capacity_revisions SET revision=revision+1
                 WHERE wid=app.current_wid() AND budget=$1 AND revision=$2",
                )
                .bind(&self.budget)
                .bind(version)
                .execute(tx.connection())
                .await
            }
            None => {
                sqlx::query(
                    "INSERT INTO app.capacity_revisions (wid,budget,revision)
                 VALUES (app.current_wid(),$1,1) ON CONFLICT (wid,budget) DO NOTHING",
                )
                .bind(&self.budget)
                .execute(tx.connection())
                .await
            }
        }
        .map_err(db_error)?;
        if change.rows_affected() != 1 {
            return Err(CapacityError::RevisionChanged);
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use super::*;
    use crate::{
        Store, WriteTx,
        postgres::fixture::{call, isolated},
        test_support::workspace,
    };

    #[tokio::test]
    async fn only_a_lost_revision_replays_and_the_failed_item_is_gone() {
        isolated(|db| async move {
            let store = db.store().await;
            let ctx = workspace(db.wid, 1).0;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            db.seed(
                &store,
                &ctx,
                &fence,
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
            )
            .await;
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let mut attempts = 0;
            retry_capacity!(&mut tx, |tx| {
                attempts += 1;
                let slots = Budget::ApprovalSlots.observe(tx).await?;
                // This sibling reservation must be undone before the retry.
                let sibling = Budget::VaultSlots.observe(tx).await?;
                assert_eq!(sibling.revision, None);
                sibling.reserve(tx).await?;
                if attempts == 1 {
                    let mut winner = store.write(&ctx, &fence).await?;
                    Budget::ApprovalSlots
                        .observe(&mut winner)
                        .await?
                        .reserve(&mut winner)
                        .await?;
                    winner.commit().await?;
                } else {
                    assert_eq!(slots.revision, Some(1));
                }
                slots.try_reserve(tx).await
            })
            .await
            .unwrap();
            assert_eq!(attempts, 2);
            assert_eq!(
                Budget::ApprovalSlots
                    .observe(&mut tx)
                    .await
                    .unwrap()
                    .revision,
                Some(2)
            );

            for error in [CoreError::Busy, CoreError::Conflict] {
                attempts = 0;
                let result: Result<()> = retry_capacity!(&mut tx, |_tx| {
                    attempts += 1;
                    Err(error.clone().into())
                })
                .await;
                assert_eq!(result, Err(error));
                assert_eq!(attempts, 1);
            }
            attempts = 0;
            let exhausted = retry_capacity!(&mut tx, |tx| {
                attempts += 1;
                let stale = Budget::VaultSlots.observe(tx).await?;
                Budget::VaultSlots.observe(tx).await?.reserve(tx).await?;
                stale.try_reserve(tx).await
            })
            .await;
            assert_eq!(exhausted, Err(CoreError::Busy));
            assert_eq!(attempts, MAX_ATTEMPTS);
            assert_eq!(
                Budget::VaultSlots.observe(&mut tx).await.unwrap().revision,
                Some(1)
            );
            tx.commit().await.unwrap();
        })
        .await;
    }
}
