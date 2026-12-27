use super::*;
use core_domain::domains::runtime::contracts::DeviceWake;

// A caller must not be able to probe the operation catalogue. Preserve
// infrastructure errors so a missing dependency cannot authorize a wake.
fn private_error(error: CoreError) -> CoreError {
    match error {
        CoreError::Busy
        | CoreError::Timeout
        | CoreError::Internal
        | CoreError::MissingService
        | CoreError::Legacy {
            status: 500..=599, ..
        }
        | CoreError::Vault {
            status: 500..=599, ..
        }
        | CoreError::Identity {
            status: 500..=599, ..
        } => error,
        _ => CoreError::NotFound,
    }
}

impl<A: ToolPolicy<PgRead>> DeviceWake<PgRead> for Bridge<A> {
    fn wake_operation<'a>(
        &'a self,
        read: &'a mut PgRead,
        id: &'a str,
    ) -> Pending<'a, devices::Operation> {
        Box::pin(async move {
            self.device_operation(read, id, None)
                .await
                .map_err(private_error)
        })
    }
}

impl<A> Bridge<A> {
    // A PgRead is already pinned to the owner's repeatable snapshot. Its
    // outbox attempt must have the same epoch as the live run. The writer
    // also requires the epoch of its own fence and locks the dispatch rows.
    pub(super) async fn device_operation<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        id: &str,
        epoch: Option<i64>,
    ) -> Result<devices::Operation>
    where
        A: ToolPolicy<PgTx<M>>,
        dyn DevicePorts: ToolRecheck<PgTx<M>>,
    {
        type Row = (
            String,
            String,
            String,
            String,
            String,
            i64,
            String,
            String,
            String,
            String,
        );
        let mut sql=String::from("SELECT c.task_id,c.tool_name,c.arguments_json,c.argument_hash,c.target_id,c.version,
            t.bot_id,t.conversation_id,c.canonical_envelope,t.owner_user_id
          FROM app.tool_calls c JOIN app.tasks t ON t.id=c.task_id AND t.bot_id=c.bot_id
            AND t.owner_user_id=c.owner_user_id AND t.conversation_id=c.conversation_id
          JOIN app.conversations v ON v.id=t.conversation_id AND v.status='open' AND v.bot_id=t.bot_id
          JOIN app.bots b ON b.id=t.bot_id AND b.status='active' AND b.owner_user_id=t.owner_user_id
          JOIN app.run_lease l ON l.task_id=t.id AND l.generation=t.run_generation AND l.run_id=c.delivery_run
            AND l.conversation_id=t.conversation_id AND l.runtime_id=c.runtime_session_id
          JOIN app.outbox o ON o.effect_key=c.effect_key AND o.kind=$2 AND o.payload_ref=c.id
            AND o.state='sending' AND o.claim_epoch=l.owner_epoch AND o.attempt_id IS NOT NULL
          WHERE c.id=$1 AND c.target_kind='device' AND c.status='executing' AND c.retention_stage=0
            AND t.status='running' AND t.ended_at IS NULL AND l.deadline_ms>$3
            AND ($4::bigint IS NULL OR l.owner_epoch=$4)
            AND control.allowed(app.current_wid(),ARRAY['runtime'])
            AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=t.id)");
        if epoch.is_some() {
            sql.push_str(" FOR UPDATE OF t,c,o");
        }
        let row: Option<Row> = get!(tx, &sql, id, TOOLS, now(), epoch);
        let (task, action, args, digest, target, version, bot, conversation, envelope, owner) =
            row.ok_or(CoreError::NotFound)?;
        let ctx = tx.context();
        match ctx.principal() {
            Principal::User(user) if user == &owner && ctx.session().is_some() => (),
            Principal::Job(_) => (),
            Principal::Device(device) if device == &target => (),
            Principal::ExternalBot(actor) if actor == &bot => (),
            _ => return Err(CoreError::Forbidden),
        }
        // A delegated finance session can carry the owner's identity.
        // Enforce the D21 binding for both wake and locked dispatch even
        // when the injected tool policy accepts the underlying owner.
        if let Some(session) = ctx.session().map(|s| s.id.clone())
            && tx.is_finance_session(&session).await?
        {
            return Err(CoreError::Forbidden);
        }
        if hash(&envelope) != digest {
            return Err(CoreError::Forbidden);
        }
        let op = Operation {
            call_id: id.into(),
            task,
            action,
            args: serde_json::from_str(&args).map_err(|_| CoreError::Invalid)?,
            hash: digest,
            target,
            version,
        };
        self.ports.recheck(tx, &op).await?;
        let policy = self.adjacent.policy(tx, &op, false).await?;
        let version = policy
            .local_active
            .filter(|v| Some(*v) == policy.local_snapshot)
            .ok_or(CoreError::Forbidden)?;
        let secret = self.adjacent.secret(tx, &op).await?;
        if epoch.is_none() && secret.is_some() {
            return Err(CoreError::Forbidden);
        }
        Ok(devices::Operation {
            id: op.call_id,
            device: op.target,
            task: op.task,
            bot,
            conversation,
            tool: op.action,
            envelope,
            digest: op.hash,
            policy: version,
            args: Value::Object(op.args),
            phone_allowed: policy.phone_allowed,
            running: true,
            secret,
        })
    }
}
