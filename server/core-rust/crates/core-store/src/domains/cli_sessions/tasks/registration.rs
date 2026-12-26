//! Fence results by claim and payload. Nothing here can call a model or
//! publish a notification. The caller uses the receipt UUID after COMMIT.
use super::*;
use crate::postgres::registration::{Registration, sealed};
use core_domain::{access::RequestHash, legacy_digest::canonical};

pub enum Completion<'a> {
    Task(&'a Task, &'a Result<Value>),
    Verdict(&'a Task, &'a Value),
    Native {
        device: &'a str,
        socket: Uuid,
        key: &'a str,
        turn: &'a str,
        text: &'a str,
    },
}
pub struct CliResult<'a> {
    pub result: Completion<'a>,
    pub cipher: &'a WorkspaceCipher,
    pub id: Uuid,
}

impl sealed::Sealed for CliResult<'_> {}
impl Registration for CliResult<'_> {
    type Output = Uuid;
    async fn record(&self, tx: &mut PgWrite) -> Result<Uuid> {
        tx.lock_workflow().await?;
        let (event, outcome) = match &self.result {
            Completion::Task(t, v) => {
                let result = match v {
                    Ok(result) => json!(["ok", result]),
                    Err(e) => json!(["error", hash(&format!("{e:?}"))]),
                };
                (
                    json!(["task", t.kind, t.source, t.input["generation"], t.attempt]),
                    json!([t.key, t.input, result]),
                )
            }
            Completion::Verdict(t, v) => (
                json!(["verdict", t.source, t.input["generation"], t.attempt]),
                json!([t.key, t.input, v]),
            ),
            Completion::Native {
                device,
                socket,
                key,
                turn,
                text,
            } => {
                if session_key(key).map(|v| v.0) != Some(*device) {
                    return Err(CoreError::Forbidden);
                }
                tx.cli_connected(device, *socket).await?;
                (json!(["native", key, turn]), json!(text))
            }
        };
        let event = hash(&canonical(&event));
        let digest = RequestHash::of(canonical(&outcome).as_bytes());
        if let Some(original) = tx
            .accept_delivery("cli.assistance", &event, digest, &self.id.to_string())
            .await?
        {
            return Uuid::parse_str(&original).map_err(|_| CoreError::Internal);
        }
        if let Completion::Task(t, _) | Completion::Verdict(t, _) = &self.result {
            // New translations can reuse a logical source after an old row is
            // retired. Match the encrypted input's generation as well as attempt.
            let sealed:Option<String>=sqlx::query_scalar("SELECT input FROM app.cli_tasks WHERE wid=app.current_wid()
                AND kind=$1 AND source_key=$2 AND session_key=$3 AND attempts=$4 AND state='running' FOR UPDATE")
             .bind(&t.kind).bind(&t.source).bind(&t.key).bind(t.attempt).fetch_optional(tx.connection()).await.map_err(db_error)?;
            if self
                .cipher
                .decrypt_json::<Value>(&sealed.ok_or(CoreError::Conflict)?)?
                != t.input
            {
                return Err(CoreError::Conflict);
            }
        }
        match &self.result {
            Completion::Task(t, v) => tx.cli_finish(t, v, self.cipher).await?,
            Completion::Verdict(t, tag) => {
                let item = field(&t.input, "itemId")?;
                if t.kind != "translation"
                    || tx.cli_source(&t.key, item, self.cipher).await?["text"] != t.input["source"]
                {
                    return Err(CoreError::Conflict);
                }
                tx.cli_save_verdict(&t.key, item, tag).await?;
            }
            Completion::Native {
                key, turn, text, ..
            } => {
                let (session, items) = tx.cli_next_context(key, self.cipher).await?;
                if tx.cli_settings("next-step/settings").await?["enabled"] != true
                    || latest_turn(&session, &items) != Some(*turn)
                {
                    return Err(CoreError::Conflict);
                }
                tx.cli_accept_native(key, turn, text, self.cipher).await?;
            }
        }
        Ok(self.id)
    }
}
