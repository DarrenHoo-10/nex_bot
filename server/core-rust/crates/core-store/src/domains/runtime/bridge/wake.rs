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

/// Linux installation is a broker command, not a DCP device invocation.
/// Re-use the full broker policy and pin the executing run, issuing session
/// and exact broker outbox attempt while its separate directory job runs.
#[derive(Clone, PartialEq)]
pub struct LinuxIssuer {
    run: String,
    generation: i64,
    attempt: Uuid,
    session: String,
    session_version: Option<i64>,
}
/// Shared authorization pin for executing `device.*` broker calls.
/// Re-uses the full broker policy and pins the executing run, generation,
/// outbox attempt, owner/workspace account, and caller session across async I/O.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceCallAuth {
    pub run: String,
    pub generation: i64,
    pub attempt: Uuid,
    pub session: String,
    pub session_version: Option<i64>,
    pub bot: String,
    pub conversation: String,
    pub owner: String,
    pub workspace: String,
}

impl Workspace {
    pub async fn device_call_auth<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        op: &Operation,
        epoch: u64,
    ) -> Result<DeviceCallAuth> {
        if !matches!(tx.context().principal(), Principal::Job(_))
            || !op.action.starts_with("device.")
        {
            return Err(CoreError::Forbidden);
        }
        self.verify_tool(tx, op).await?;
        type Row = (
            String,
            i64,
            Uuid,
            String,
            Option<i64>,
            String,
            String,
            String,
            String,
        );
        let (run, generation, attempt, session, version, bot, conversation, owner, workspace): Row =
            get!(
                tx,
                "SELECT l.run_id,l.generation,o.attempt_id,t.authorized_session_id,s.version,
                        t.bot_id,t.conversation_id,t.owner_user_id,t.workspace_id
                 FROM app.tool_calls c JOIN app.tasks t ON (t.wid,t.id,t.bot_id,t.conversation_id)=(c.wid,c.task_id,c.bot_id,c.conversation_id)
                 JOIN app.run_lease l ON (l.wid,l.task_id,l.generation,l.run_id,l.runtime_id)=(t.wid,t.id,t.run_generation,c.delivery_run,c.runtime_session_id)
                 JOIN app.outbox o ON (o.wid,o.effect_key,o.payload_ref,o.claim_epoch)=(c.wid,c.effect_key,c.id,l.owner_epoch)
                 JOIN app.memberships m ON (m.wid,m.workspace_id,m.user_id)=(t.wid,t.workspace_id,t.owner_user_id)
                 JOIN app.users u ON (u.wid,u.id)=(m.wid,m.user_id)
                 LEFT JOIN app.user_sessions s ON (s.wid,s.id)=(t.wid,t.authorized_session_id)
                 WHERE c.wid=app.current_wid() AND c.id=$1 AND c.status='executing' AND o.kind=$2 AND o.state='sending'
                   AND o.attempt_id IS NOT NULL AND l.owner_epoch=$3 AND l.deadline_ms>$4
                   AND t.status='running' AND t.ended_at IS NULL AND m.status='active' AND u.status='active'
                   AND NOT EXISTS(SELECT FROM app.stock_finance_sessions f WHERE (f.wid,f.session_id)=(t.wid,t.authorized_session_id))
                   AND (s.id IS NULL OR (s.protocol IN ('native-v1','local') AND s.revoked_at IS NULL AND s.expires_at>$4
                        AND s.user_id=t.owner_user_id AND s.workspace_id=t.workspace_id))",
                &op.call_id,
                TOOLS,
                number(epoch)?,
                now()
            )
            .ok_or(CoreError::Forbidden)?;
        if version.is_none() {
            let permitted = if let Some(allowed) = tx.wecom_authorization(&op.task).await? {
                allowed
            } else if tx.verify_non_session_origin(&op.task, &session).await? {
                true
            } else {
                match tx.feishu_authorize_tool(&op.task, false, false, None).await {
                    Ok(Some(_)) => true,
                    Ok(None) | Err(CoreError::Forbidden) => false,
                    Err(e) => return Err(e),
                }
            };
            if !permitted {
                return Err(CoreError::Forbidden);
            }
        }
        Ok(DeviceCallAuth {
            run,
            generation,
            attempt,
            session,
            session_version: version,
            bot,
            conversation,
            owner,
            workspace,
        })
    }

    pub async fn linux_issuer<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        op: &Operation,
        epoch: u64,
    ) -> Result<LinuxIssuer> {
        if !matches!(tx.context().principal(), Principal::Job(_))
            || op.action != "device.linux_command"
        {
            return Err(CoreError::Forbidden);
        }
        self.verify_tool(tx, op).await?;
        let (run,generation,attempt,session,version):(String,i64,Uuid,String,Option<i64>)=get!(tx,
            "SELECT l.run_id,l.generation,o.attempt_id,t.authorized_session_id,s.version
             FROM app.tool_calls c JOIN app.tasks t ON (t.wid,t.id,t.bot_id,t.conversation_id)=(c.wid,c.task_id,c.bot_id,c.conversation_id)
             JOIN app.run_lease l ON (l.wid,l.task_id,l.generation,l.run_id,l.runtime_id)=(t.wid,t.id,t.run_generation,c.delivery_run,c.runtime_session_id)
             JOIN app.outbox o ON (o.wid,o.effect_key,o.payload_ref,o.claim_epoch)=(c.wid,c.effect_key,c.id,l.owner_epoch)
             JOIN app.memberships m ON (m.wid,m.workspace_id,m.user_id)=(t.wid,t.workspace_id,t.owner_user_id)
             JOIN app.users u ON (u.wid,u.id)=(m.wid,m.user_id)
             LEFT JOIN app.user_sessions s ON (s.wid,s.id)=(t.wid,t.authorized_session_id)
             WHERE c.wid=app.current_wid() AND c.id=$1 AND c.status='executing' AND o.kind=$2 AND o.state='sending'
               AND o.attempt_id IS NOT NULL AND l.owner_epoch=$3 AND l.deadline_ms>$4
               AND t.status='running' AND t.ended_at IS NULL AND m.status='active' AND u.status='active'
               AND (s.id IS NULL OR (s.protocol IN ('native-v1','local') AND s.revoked_at IS NULL AND s.expires_at>$4
                    AND s.user_id=t.owner_user_id AND s.workspace_id=t.workspace_id))",
             &op.call_id,TOOLS,number(epoch)?,now()).ok_or(CoreError::Forbidden)?;
        if version.is_none() && !tx.verify_non_session_origin(&op.task, &session).await? {
            return Err(CoreError::Forbidden);
        }
        Ok(LinuxIssuer {
            run,
            generation,
            attempt,
            session,
            session_version: version,
        })
    }
}
