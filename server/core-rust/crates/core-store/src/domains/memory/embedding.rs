//! Only already computed vectors enter a registration. The command path
//! instead saves them inside D24's original acceptance transaction.
use super::*;
use crate::postgres::registration::{self, Registration};
use core_domain::access::RequestHash;

pub struct EmbeddingResult<'a> {
    attempt: String,
    digest: RequestHash,
    reader: &'a Reader<'a>,
    version: i64,
    rows: &'a [(Row, Vector)],
}

impl<'a> EmbeddingResult<'a> {
    pub fn new(
        attempt: Uuid,
        reader: &'a Reader<'a>,
        version: i64,
        rows: &'a [(Row, Vector)],
    ) -> Result<Self> {
        if rows.is_empty() || rows.len() > 512 || attempt.is_nil() {
            return Err(CoreError::Invalid);
        }
        // Preserve exact float bits. Neither the source text nor the vector
        // goes into the receipt. Compute the digest before opening a write.
        let items: Vec<_> = rows
            .iter()
            .map(|(row, vector)| {
                let packed: Vec<_> = vector.values.iter().flat_map(|v| v.to_le_bytes()).collect();
                (
                    row.pool.key(),
                    &row.id,
                    row.version,
                    row.updated,
                    hash(&row.embedding()),
                    &vector.model,
                    *RequestHash::of(&packed).bytes(),
                )
            })
            .collect();
        let input = serde_json::to_vec(&(
            reader.owner,
            reader.bot,
            reader.public,
            reader.search_allowed,
            version,
            items,
        ))
        .map_err(|_| CoreError::Invalid)?;
        Ok(Self {
            attempt: attempt.to_string(),
            digest: RequestHash::of(&input),
            reader,
            version,
            rows,
        })
    }
}

impl registration::sealed::Sealed for EmbeddingResult<'_> {}
impl Registration for EmbeddingResult<'_> {
    type Output = usize;

    async fn record(&self, tx: &mut PgWrite) -> Result<usize> {
        tx.lock_workflow().await?;
        tx.check_owner(self.reader.owner)?;
        let prefix = format!("memory.embedding:{}:", self.attempt);
        // The original count survives later revocation or deletion. Replaying
        // its receipt must never recreate the corresponding vector.
        let prior: Option<(Vec<u8>, String)> = sqlx::query_as(
            "SELECT request_hash,receipt_id FROM app.inbound_receipt
             WHERE wid=app.current_wid() AND source='memory.embedding' AND event_key=$1",
        )
        .bind(&self.attempt)
        .fetch_optional(tx.connection())
        .await
        .map_err(db_error)?;
        if let Some((digest, receipt)) = prior {
            if digest.as_slice() != self.digest.bytes() {
                return Err(CoreError::InputMismatch);
            }
            return receipt
                .strip_prefix(&prefix)
                .and_then(|n| n.parse().ok())
                .filter(|&n| n <= self.rows.len())
                .ok_or(CoreError::Internal);
        }
        let mut count = 0;
        for (row, vector) in self.rows {
            count += usize::from(
                tx.store_embedding(self.reader, row, vector, self.version)
                    .await?,
            );
        }
        // All writers serialize on the workflow lock. Reject an unexpected
        // collision so writes cannot commit under another result's receipt.
        if tx
            .accept_delivery(
                "memory.embedding",
                &self.attempt,
                self.digest,
                &format!("{prefix}{count}"),
            )
            .await?
            .is_some()
        {
            return Err(CoreError::Conflict);
        }
        Ok(count)
    }
}
