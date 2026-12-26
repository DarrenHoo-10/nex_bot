use super::*;
use crate::{
    events::RequestHash,
    postgres::registration::{Registration, sealed},
};

/// Only the observed reply and the already-sent intent. No transport.
pub enum ExternalResult<'a> {
    Wake(&'a Attempt, &'a Dispatch, Option<u16>),
    Fetch(&'a Attempt, &'a VaultKey, Option<&'a Value>),
    Refused(&'a Attempt, &'a CoreError),
}
impl sealed::Sealed for ExternalResult<'_> {}
impl Registration for ExternalResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        trusted(tx.context())?;
        let (a, encoded) = match *self {
            Self::Wake(a, job, status) => (
                a,
                serde_json::to_vec(&(
                    "wake",
                    &job.bot,
                    &job.kind,
                    &job.binding,
                    &job.key,
                    &job.raw,
                    &job.url,
                    status,
                )),
            ),
            Self::Fetch(a, _, result) => (a, serde_json::to_vec(&("fetch", result))),
            Self::Refused(a, error) => (a, serde_json::to_vec(&("refused", fetch::refusal(error)))),
        };
        let encoded = zeroize::Zeroizing::new(encoded.map_err(|_| CoreError::Internal)?);
        if !tx
            .new_workflow_result(a, WAKE, RequestHash::of(&encoded))
            .await?
        {
            return Ok(());
        }
        let (bot, kind, binding): (String, String, String) = sqlx::query_as(
            "SELECT bot_id,kind,binding FROM app.external_wakes WHERE wid=$1 AND id=$2",
        )
        .bind(tx.context().wid())
        .bind(&a.payload_ref)
        .fetch_one(tx.connection())
        .await
        .map_err(db_error)?;
        let matches = match *self {
            Self::Wake(_, job, _) => {
                kind != "fetch" && kind == job.kind && bot == job.bot && binding == job.binding
            }
            Self::Fetch(..) | Self::Refused(..) => kind == "fetch",
        };
        if !matches {
            return Err(CoreError::Conflict);
        }
        match *self {
            Self::Wake(a, job, status) => tx.finish_external(a, job, status).await,
            Self::Fetch(a, key, result) => tx.finish_external_fetch(key, a, result).await,
            Self::Refused(a, error) => tx.reject_external_fetch(a, true, error).await,
        }
    }
}
