use super::*;
use core_domain::domains::cli_environment::calls::{RECEIPT_SOURCE, Request};

#[derive(Debug, PartialEq, Eq)]
pub enum CommandReceipt {
    Missing,
    Denied,
    Committed(String),
}

impl<M: Send> PgTx<M> {
    pub async fn cli_command_receipt(&mut self, req: &Request<'_>) -> Result<CommandReceipt> {
        if req.command.read_only() {
            return Ok(CommandReceipt::Missing);
        }
        let (key, digest) = req.receipt();
        self.cli_decision(&key, digest).await
    }
    async fn cli_decision(
        &mut self,
        key: &str,
        digest: core_domain::access::RequestHash,
    ) -> Result<CommandReceipt> {
        let row:Option<(Option<String>,bool)>=sqlx::query_as(
            "SELECT receipt_id,request_hash=$4 FROM app.inbound_receipt WHERE wid=$1 AND source=$2 AND event_key=$3
             UNION ALL SELECT NULL,request_hash=$4 FROM app.cli_command_denials WHERE wid=$1 AND event_key=$3 LIMIT 1")
            .bind(self.context().wid()).bind(RECEIPT_SOURCE).bind(key).bind(digest.bytes().as_slice())
            .fetch_optional(self.connection()).await.map_err(db_error)?;
        match row {
            None => Ok(CommandReceipt::Missing),
            Some((_, false)) => Err(CoreError::InputMismatch),
            Some((None, true)) => Ok(CommandReceipt::Denied),
            Some((Some(id), true)) => Ok(CommandReceipt::Committed(id)),
        }
    }
}
impl PgWrite {
    // Two cards can survive a restart. The two outcomes live in different
    // tables, so serialize just this request before reading either of them.
    async fn cli_lock_decision(&mut self, key: &str) -> Result<()> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('cli-decision:'||$1::uuid::text||':'||$2::text,0))")
            .bind(self.context().wid()).bind(key).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    /// Called by the business domain in the transaction persisting both
    /// the mutation and the response. Roll back the whole transaction on failure.
    pub async fn cli_accept_command(
        &mut self,
        req: &Request<'_>,
        receipt: &str,
    ) -> Result<Option<String>> {
        if req.command.read_only() || receipt.is_empty() {
            return Err(CoreError::Invalid);
        }
        if req.confirmation_tool().is_some() && req.approved().is_none() {
            return Err(CoreError::Forbidden);
        }
        if let Some(check) = req.write_check() {
            self.lock_workflow().await?;
            check()?;
            self.check_before_commit(check.clone());
        }
        let (key, digest) = req.receipt();
        if req.confirmation_tool().is_some() {
            self.cli_lock_decision(&key).await?;
            match self.cli_decision(&key, digest).await? {
                CommandReceipt::Denied => return Err(CoreError::Forbidden),
                CommandReceipt::Committed(id) => return Ok(Some(id)),
                CommandReceipt::Missing => {}
            }
        }
        if let Some(check) = req.write_check() {
            check()?;
        }
        let previous = self
            .accept_delivery(RECEIPT_SOURCE, &key, digest, receipt)
            .await?;
        if let Some(check) = req.write_check() {
            check()?;
        }
        Ok(previous)
    }
    pub async fn cli_deny_command(&mut self, req: &Request<'_>) -> Result<()> {
        if req.confirmation_tool().is_none() {
            return Err(CoreError::Invalid);
        }
        let (key, digest) = req.receipt();
        self.cli_record_denial(&key, digest).await
    }
    pub async fn cli_record_denial(
        &mut self,
        key: &str,
        digest: core_domain::access::RequestHash,
    ) -> Result<()> {
        self.cli_lock_decision(key).await?;
        match self.cli_decision(key, digest).await? {
            CommandReceipt::Committed(_) => return Err(CoreError::Conflict),
            CommandReceipt::Denied => return Ok(()),
            CommandReceipt::Missing => {}
        }
        sqlx::query("INSERT INTO app.cli_command_denials(wid,event_key,request_hash,denied_at) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING")
            .bind(self.context().wid()).bind(key).bind(digest.bytes().as_slice()).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}
