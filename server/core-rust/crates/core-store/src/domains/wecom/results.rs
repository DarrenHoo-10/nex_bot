use super::*;
use crate::postgres::registration::{Registration, sealed};

/// Completed actions from the socket or registry. Neither transport is
/// available here, including on a retry after losing a COMMIT response.
pub enum ChannelResult<'a> {
    Claimed(&'a Receiver),
    Connected(&'a Receiver),
    Receipt {
        key: &'a str,
        attempt: Uuid,
        outcome: Outcome,
    },
    Release {
        connector: &'a str,
        bot: &'a str,
        acknowledged: bool,
        /// Cutoff of the page that produced this release attempt.
        through: i64,
    },
}

impl sealed::Sealed for ChannelResult<'_> {}
impl Registration for ChannelResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        match *self {
            Self::Claimed(r) => {
                // A replay or a later configuration must not consume a new request.
                tx.wecom_confirm_claim(r).await?;
                Ok(())
            }
            Self::Connected(r) => {
                tx.lock_workflow().await?;
                let app = one!(
                    tx,
                    &format!("{APP} AND a.connector_id=$2 FOR UPDATE OF a,c"),
                    &r.id
                )
                .ok_or_else(|| invalid(CHANGED))?;
                if Receiver::from_row(&app)? != *r
                    || app["enabled"] != true
                    || app["bot_status"] != "active"
                {
                    return Err(invalid(CHANGED));
                }
                if app["connection"] == "connected" && app["verified_at"].is_number() {
                    return Ok(());
                }
                tx.wecom_status(r, "connected", None).await
            }
            Self::Receipt {
                key,
                attempt,
                ref outcome,
            } => tx.wecom_receipt(key, attempt, outcome.clone()).await,
            Self::Release {
                connector,
                bot,
                acknowledged,
                through,
            } => {
                // Success deletes this exact pair. A failure moves its due
                // time past the original scan, so replay cannot increment
                // the failure count again.
                if one!(
                    tx,
                    "SELECT to_jsonb(connector_id) FROM app.wecom_releases
                        WHERE wid=$1 AND connector_id=$2 AND wecom_bot_id=$3 AND due_at<=$4
                        FOR UPDATE",
                    connector,
                    bot,
                    through
                )
                .is_none()
                {
                    return Ok(());
                }
                tx.wecom_release_result(connector, bot, acknowledged).await
            }
        }
    }
}
