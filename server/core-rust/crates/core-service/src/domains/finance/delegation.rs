//! D21 task-only delegation. No transaction is held while G or Stock is
//! contacted. Consumers still own command, audience and resource checks.
use super::*;
use core_domain::ports::Call;
use core_store::{ReadTx, postgres::PgTx};

/// This deadline covers SQL, shared verification flights and the remote
/// future together. Use only around checks, never to classify tool delivery.
pub(super) async fn bounded<T>(call: &Call, f: impl Future<Output = Result<T>>) -> Result<T> {
    call.check()?;
    tokio::select! {biased;
        _=call.cancel.cancelled()=>Err(CoreError::Busy),
        _=tokio::time::sleep_until(call.deadline)=>Err(CoreError::Timeout),
        r=f=>{call.check()?;r}
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct LocalProof {
    task: String,
    session: String,
    instance: String,
    version: i64,
    session_stamp: String,
    binding_stamp: String,
    task_stamp: String,
}

/// No serialization, debug output, bearer, remote lease or raw binding.
/// Compare the entire proof before publishing a result of an external action.
pub struct VerifiedDelegation {
    local: LocalProof,
    generation: u64,
    fence: WriteFence,
    call: Call,
}
impl PartialEq for VerifiedDelegation {
    fn eq(&self, other: &Self) -> bool {
        self.local == other.local
            && self.generation == other.generation
            && self.fence == other.fence
    }
}
impl Eq for VerifiedDelegation {}

struct Snapshot {
    local: LocalProof,
    original: Value,
    binding: Value,
}

impl LocalProof {
    pub(super) async fn capture<M: Send>(
        tx: &mut PgTx<M>,
        task: &str,
        session: &str,
        binding: &Value,
        original: &Value,
    ) -> Result<Self> {
        let instance = field(&binding["instance_id"], 250)?;
        if session.is_empty()
            || session == "desktop-owner"
            || original["instance_id"] != instance
            || original["grant_id"] != binding["grant_id"]
            || original["issuer"] != binding["issuer"]
            || original["subject"] != binding["subject"]
        {
            return Err(CoreError::Unauthorized);
        }
        let version = binding["version"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or(CoreError::Forbidden)?;
        Ok(Self {
            task: task.into(),
            session: session.into(),
            instance: instance.into(),
            version,
            session_stamp: hash(&original.to_string()),
            binding_stamp: hash(&canonical(binding)),
            task_stamp: tx.finance_task_stamp(task).await?,
        })
    }
}
impl Snapshot {
    async fn load<M: Send>(
        tx: &mut PgTx<M>,
        instance: &str,
        task: &str,
        session: &str,
    ) -> Result<Self> {
        if !matches!(tx.context().principal(), Principal::Job(_))
            || task.trim().is_empty()
            || session.trim().is_empty()
        {
            return Err(CoreError::Forbidden);
        }
        let binding = tx
            .finance_binding(instance)
            .await?
            .ok_or(CoreError::Unauthorized)?;
        if tx
            .finance_task_session(task, instance, s(&binding["grant_id"]))
            .await?
            .as_deref()
            != Some(session)
        {
            return Err(CoreError::Forbidden);
        }
        let original = tx.finance_session(session).await?;
        let local = LocalProof::capture(tx, task, session, &binding, &original).await?;
        Ok(Self {
            local,
            original,
            binding,
        })
    }
}
impl VerifiedDelegation {
    /// Compare the caller's existing session snapshot without exporting it.
    pub fn matches(&self, session: &str, instance: &str, stamp: &str, version: i64) -> bool {
        self.local.session == session
            && self.local.instance == instance
            && self.local.session_stamp == stamp
            && self.local.version == version
    }

    /// Local only. Call before any row locks and retain the workflow lock
    /// until the consuming action or receipt has been committed.
    pub async fn recheck(&self, tx: &mut PgWrite) -> Result<()> {
        self.call.check()?;
        if tx.fence() != &self.fence {
            return Err(CoreError::StaleFence);
        }
        // Consumers invoke this again in their own final write transaction.
        // Cover time queued on the workflow and the gap before COMMIT too.
        let call = self.call.clone();
        tx.check_before_commit(Arc::new(move || call.check()));
        bounded(&self.call, async {
            tx.lock_workflow().await?;
            let p = &self.local;
            if Snapshot::load(tx, &p.instance, &p.task, &p.session)
                .await?
                .local
                != *p
            {
                return Err(CoreError::Conflict);
            }
            Ok(())
        })
        .await
    }
    pub(super) fn same_local(&self, local: &LocalProof) -> bool {
        self.local == *local
    }
}

impl Finance {
    /// Run outside transactions, before and after dispatch. Failure after
    /// dispatch is indeterminate. Never fall back to ordinary ACTIVE.
    pub async fn verify_task_delegation(
        &self,
        db: &PgStore,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        task: &str,
        session: &str,
        call: &Call,
    ) -> Result<VerifiedDelegation> {
        call.check()?;
        let verify = async {
            db.validate(ctx, fence).await?;
            let snapshot = {
                let mut read = db.read(ctx).await?;
                Snapshot::load(&mut read, &self.stock.instance, task, session).await?
            };
            let check = || {
                self.identity.active_delegation(
                    ctx.wid(),
                    session,
                    s(&snapshot.binding["issuer"]),
                    s(&snapshot.binding["subject"]),
                )
            };
            let generation = bounded(call, check()).await?;
            if generation == 0 {
                return Err(CoreError::Unauthorized);
            }
            bounded(call, self.verify_binding(&snapshot.original)).await?;
            if snapshot.original["lease"] != snapshot.binding["lease"] {
                bounded(call, self.verify_binding(&snapshot.binding)).await?;
            }
            if bounded(call, check()).await? != generation {
                return Err(CoreError::Unauthorized);
            }
            let proof = VerifiedDelegation {
                local: snapshot.local,
                generation,
                fence: fence.clone(),
                call: call.clone(),
            };
            let mut tx = db.write(ctx, fence).await?;
            proof.recheck(&mut tx).await?;
            tx.commit().await?;
            call.check()?;
            Ok(proof)
        };
        bounded(call, verify).await
    }
}
