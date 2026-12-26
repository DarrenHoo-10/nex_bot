//! A ticket is replaced on source or ACL changes. Each provider batch also
//! has its own step, so a late reply cannot claim the next batch.
use super::*;
use crate::{
    events::RequestHash,
    postgres::registration::{Registration, sealed},
};
use core_domain::legacy_digest::hash;

impl Ticket {
    fn batch_key(&self) -> String {
        hash(&json!(["library.index", self.kind, self.id, self.token, self.step]).to_string())
    }
}

impl PgWrite {
    /// Only reserve after all local preparation. The caller commits immediately
    /// before calling the provider. Only this step can release the reservation.
    pub async fn library_begin_embedding(&mut self, t: &Ticket, at: i64) -> Result<bool> {
        self.library_lock().await?;
        let flight = json!({"key":t.batch_key(),"started":at,"offset":t.step,"pages":[]});
        let n = sqlx::query(
            "UPDATE app.library_work SET embedding=$6,due_at=9223372036854775807
            WHERE wid=$1 AND kind=$2 AND ref=$3 AND ticket=$4 AND step=$5
              AND embedding IS NULL AND due_at<>9223372036854775807",
        )
        .bind(self.context().wid())
        .bind(&t.kind)
        .bind(&t.id)
        .bind(t.token)
        .bind(t.step)
        .bind(flight)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(n.rows_affected() == 1)
    }

    /// The provider explicitly did not take this request. No timeout or
    /// unconfirmed delivery may take this path.
    pub async fn library_embedding_not_sent(&mut self, t: &Ticket, at: i64) -> Result<()> {
        self.library_lock().await?;
        sqlx::query("UPDATE app.library_work SET embedding=NULL,step=step+1,
                failures=failures+1,due_at=$3+least(3600000,1000*(1::bigint<<least(12,failures)::int))
            WHERE wid=$1 AND embedding->>'key'=$2")
            .bind(self.context().wid()).bind(t.batch_key()).bind(at)
            .execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}

/// No adapter or external I/O is reachable during database retries.
pub struct EmbeddingResult<'a> {
    ticket: &'a Ticket,
    lines: &'a [work::Line],
    vectors: &'a [Vector],
    at: i64,
    last: bool,
    discard: bool,
    digest: RequestHash,
}
impl<'a> EmbeddingResult<'a> {
    pub fn new(
        ticket: &'a Ticket,
        lines: &'a [work::Line],
        vectors: &'a [Vector],
        at: i64,
        last: bool,
    ) -> Result<Self> {
        if lines.is_empty()
            || lines.len() > 64
            || lines.len() != vectors.len()
            || vectors.iter().any(|v| !v.valid())
        {
            return Err(CoreError::Invalid);
        }
        // Bind each line position, input, model and exact floating-point
        // bytes. No document text or vectors are copied into the receipt.
        let mut bytes = vec![u8::from(last)];
        for (line, v) in lines.iter().zip(vectors) {
            bytes.extend(line.chunk.to_le_bytes());
            bytes.extend(line.line.to_le_bytes());
            bytes.extend(RequestHash::of(line.text.as_bytes()).bytes());
            bytes.extend(RequestHash::of(v.model.as_bytes()).bytes());
            bytes.extend((v.values.len() as u64).to_le_bytes());
            bytes.extend(v.values.iter().flat_map(|n| n.to_le_bytes()));
        }
        Ok(Self {
            ticket,
            lines,
            vectors,
            at,
            last,
            discard: false,
            digest: RequestHash::of(&bytes),
        })
    }
    pub fn discard(mut self) -> Self {
        self.discard = true;
        self.last = true;
        self.digest =
            RequestHash::of(&[b"discard".as_slice(), self.digest.bytes().as_slice()].concat());
        self
    }
}
impl sealed::Sealed for EmbeddingResult<'_> {}
impl Registration for EmbeddingResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        tx.library_lock().await?;
        let t = self.ticket;
        let key = t.batch_key();
        let receipt = format!("library.index:{key}");
        if let Some(prior) = tx
            .accept_delivery("library.index", &key, self.digest, &receipt)
            .await?
        {
            return if prior == receipt {
                Ok(())
            } else {
                Err(CoreError::Conflict)
            };
        }
        // This compare-and-set is also the final authorization check. Source
        // invalidation, owner closure and the next step all retire this key.
        let sql = if self.last {
            "DELETE FROM app.library_work WHERE wid=$1 AND kind=$2 AND ref=$3 AND ticket=$4 AND step=$5 AND embedding->>'key'=$6"
        } else {
            "UPDATE app.library_work SET step=step+1,embedding=NULL,due_at=0,failures=0
             WHERE wid=$1 AND kind=$2 AND ref=$3 AND ticket=$4 AND step=$5 AND embedding->>'key'=$6"
        };
        let n = sqlx::query(sql)
            .bind(tx.context().wid())
            .bind(&t.kind)
            .bind(&t.id)
            .bind(t.token)
            .bind(t.step)
            .bind(key)
            .execute(tx.connection())
            .await
            .map_err(db_error)?;
        if n.rows_affected() != 1 {
            // Roll the new receipt back with the losing candidate.
            return Err(CoreError::Conflict);
        }
        if self.discard {
            return Ok(());
        }
        tx.library_write_vectors(t, self.lines, self.vectors, self.at)
            .await
    }
}
