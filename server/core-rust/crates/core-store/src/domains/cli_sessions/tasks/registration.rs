//! Store only attempts whose external call already returned. The delivery
//! key belongs to the attempt, while the digest binds its exact result.
use super::*;
use crate::postgres::registration::{Registration, sealed};
use core_domain::{access::RequestHash, legacy_digest::canonical};

pub enum Completion<'a> {
    Task(&'a Task, &'a Result<Value>),
    Part {
        task: &'a Task,
        key: &'a str,
        request: &'a str,
        response: &'a Result<Value>,
        accepted: bool,
    },
    Verdict(&'a Task, &'a Value),
    Triage(&'a Task, &'a Result<Value>),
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

fn fingerprint(result: &Result<Value>) -> Value {
    match result {
        Ok(v) => json!(["ok", v]),
        // Bind the error variant, including its domain code, without persisting diagnostic text.
        Err(e) => json!(["error", hash(&format!("{e:?}"))]),
    }
}

impl Completion<'_> {
    fn receipt(&self) -> (String, RequestHash) {
        let (operation, result) = match self {
            Self::Task(t, v) => (
                json!(["task", t.kind, t.source, t.attempt]),
                json!([t.key, t.input, fingerprint(v)]),
            ),
            Self::Part {
                task,
                key,
                request,
                response,
                accepted,
            } => (
                json!(["part", request]),
                json!([task.key, key, accepted, fingerprint(response)]),
            ),
            Self::Verdict(t, tag) => (
                json!(["verdict", t.source, t.attempt]),
                json!([t.key, t.input["itemId"], tag]),
            ),
            Self::Triage(t, v) => (json!(["triage", t.source]), json!([t.key, fingerprint(v)])),
            Self::Native {
                key, turn, text, ..
            } => (json!(["native", key, turn]), json!(text)),
        };
        (
            hash(&operation.to_string()),
            RequestHash::of(canonical(&result).as_bytes()),
        )
    }
}

impl sealed::Sealed for CliResult<'_> {}
impl Registration for CliResult<'_> {
    type Output = Uuid;
    async fn record(&self, tx: &mut PgWrite) -> Result<Uuid> {
        tx.lock_workflow().await?;
        let (key, digest) = self.result.receipt();
        // A lost COMMIT acknowledgement must not write the projection again.
        // Only the original caller can publish after the transaction commits.
        if let Some(id) = tx
            .accept_delivery("cli.assistance", &key, digest, &self.id.to_string())
            .await?
        {
            return Uuid::parse_str(&id).map_err(|_| CoreError::Internal);
        }
        match &self.result {
            Completion::Task(t, v) => tx.cli_finish(t, v, self.cipher).await?,
            Completion::Part {
                task,
                key,
                request,
                response,
                accepted,
            } => {
                let value = if *accepted {
                    Some(response.as_ref().map_err(|_| CoreError::Invalid)?)
                } else {
                    None
                };
                tx.cli_translation_result(task, key, request, value, self.cipher)
                    .await?;
            }
            Completion::Verdict(t, tag) => {
                let item = field(&t.input, "itemId")?;
                let current:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_tasks WHERE wid=app.current_wid() AND kind='translation' AND source_key=$1 AND session_key=$2 AND attempts=$3 AND state='running')")
                    .bind(&t.source).bind(&t.key).bind(t.attempt).fetch_one(tx.connection()).await.map_err(db_error)?;
                if !current
                    || tx.cli_source(&t.key, item, self.cipher).await?["text"] != t.input["source"]
                {
                    return Err(CoreError::Conflict);
                }
                tx.cli_save_verdict(&t.key, item, tag).await?;
            }
            Completion::Triage(t, v) => {
                if !tx.cli_triage_pending(&t.key, &t.source).await? {
                    return Err(CoreError::Conflict);
                }
                tx.cli_finish_triage(t, v).await?;
            }
            Completion::Native {
                device,
                socket,
                key,
                turn,
                text,
            } => {
                tx.cli_connected(device, *socket).await?;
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

impl<M> PgTx<M> {
    pub async fn cli_triage_pending(&mut self, key: &str, source: &str) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_next_step_usage WHERE wid=app.current_wid() AND purpose='cli-triage' AND session_hash=$1 AND id=$2 AND status IN ('running','unknown'))")
            .bind(hash(key)).bind(source).fetch_one(self.connection()).await.map_err(db_error)
    }
}
