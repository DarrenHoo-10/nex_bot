//! D22 binding. Register MemorySource for Domain::Memory in Runtime and
//! pass the same permission policy to Queue and MemorySource.
use super::*;
mod library;
use core_domain::domains::external_bots::{
    Runtime,
    organizer::{Check, Domain, Material, Receipt, Source, Sources},
};
pub use library::LibraryOrganizer;

pub struct Queue {
    pub runtime: Arc<dyn Runtime<PgWrite>>,
    pub access: Arc<dyn Access>,
}

fn source(id: &str, version: i64) -> Source {
    Source {
        domain: Domain::Memory,
        id: id.into(),
        version,
    }
}
fn state(receipt: Receipt) -> OrganizerState {
    match receipt {
        Receipt::Pending => OrganizerState::Pending,
        Receipt::Accepted => OrganizerState::Accepted,
        Receipt::TaskUndelivered => OrganizerState::TaskUndelivered,
        Receipt::RequestDropped => OrganizerState::RequestDropped,
    }
}
impl Organizer<PgWrite> for Queue {
    fn allowed<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Reply<'a, bool> {
        self.access.allowed(tx, bot)
    }
    fn enqueue<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        target: &'a str,
        job: &'a Work,
    ) -> Reply<'a, OrganizerState> {
        Box::pin(async move {
            let version = job.settings["version"]
                .as_i64()
                .ok_or(CoreError::Internal)?;
            let (instruction, content) = material(job)?;
            let item = source(&job.id, version);
            let material = Material {
                instruction,
                content,
            };
            let digest = material.digest();
            let Some((owner, stamp, _)) = binding(tx, target, &item, &digest).await? else {
                return Ok(OrganizerState::RequestDropped);
            };
            if owner != job.bot {
                return Err(CoreError::Forbidden);
            }
            if exec!(
                tx,
                "UPDATE app.memory_work SET organizer_stamp=$2 WHERE id=$1
              AND (organizer_stamp IS NULL OR organizer_stamp=$2)",
                &item.id,
                &stamp
            ) != 1
            {
                return Err(CoreError::Conflict);
            }
            tx.organizer_enqueue(self.runtime.as_ref(), target, &item, &material)
                .await
                .map(state)
        })
    }
    fn receipt<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        version: i64,
    ) -> Reply<'a, Option<OrganizerState>> {
        Box::pin(async move { Ok(tx.organizer_receipt(&source(id, version)).await?.map(state)) })
    }
    fn cancel<'a>(&'a self, tx: &'a mut PgWrite) -> Reply<'a, ()> {
        Box::pin(async move {
            tx.organizer_cancel(None).await?;
            // Release only the sources whose external request was withdrawn.
            // A local queue entry or an ambiguous delivery must stay untouched.
            exec!(
                tx,
                "DELETE FROM app.memory_work m USING app.organizer_requests r
                WHERE m.wid=app.current_wid() AND r.wid=m.wid AND r.domain='memory'
                  AND r.source_id=m.id AND r.version=m.config_version AND r.bot_id=m.organizer
                  AND r.status='dropped' AND NOT m.uncertain"
            );
            Ok(())
        })
    }
}

// D22's cheap check must not hydrate the prompt. Bind the material
// digest to the immutable attempt and its ordered source revisions. The
// material and apply paths also rebuild the complete source snapshot.
async fn binding(
    tx: &mut PgWrite,
    target: &str,
    item: &Source,
    digest: &str,
) -> Result<Option<(String, String, Option<String>)>> {
    if item.domain != Domain::Memory {
        return Ok(None);
    }
    let row:Option<Value>=opt!(tx,"SELECT jsonb_build_object('bot',w.bot_id,'kind',w.kind,'ids',w.source_ids,
        'hash',w.source_hash,'stamp',w.organizer_stamp,'import',w.import_id,
        'cursor',CASE WHEN w.import_id IS NULL THEN jsonb_build_array(a.cursor_seq,a.cursor_offset)
         ELSE jsonb_build_array(i.from_seq,i.to_seq,i.\"offset\") END)
        FROM app.memory_work w JOIN app.assistant_memory_settings a ON a.wid=w.wid AND a.bot_id=w.bot_id
        JOIN app.workspace_memory_settings s ON s.wid=w.wid AND s.id=1
        JOIN app.bots b ON b.wid=w.wid AND b.id=w.bot_id
        LEFT JOIN app.assistant_memory_imports i ON i.wid=w.wid AND i.id=w.import_id AND i.bot_id=w.bot_id
        WHERE w.wid=app.current_wid() AND w.id=$1 AND w.config_version=$2 AND w.organizer=$3
          AND w.config_version>=s.accept_from AND s.organizer_bot_id=w.organizer AND s.enabled=1
          AND b.status='active' AND b.owner_user_id=$4 AND (w.import_id IS NULL OR i.id IS NOT NULL)
          AND NOT EXISTS(SELECT FROM app.memory_blocked WHERE kind='bots' AND id=w.bot_id) FOR UPDATE OF w",
        &item.id,item.version,target,OWNER);
    let Some(row) = row else { return Ok(None) };
    let kind = string(&row, "kind");
    if !external_kind(kind) || !tx.memory_organizer_available(OWNER, target).await? {
        return Ok(None);
    }
    let bot = required(&row, "bot", 100)?;
    let ids: Vec<String> =
        serde_json::from_value(row["ids"].clone()).map_err(|_| CoreError::Internal)?;
    let revisions: Vec<Value> = if kind == "retain" {
        vals!(tx,"SELECT jsonb_build_array(m.id,m.seq,m.role,m.task_id,m.conversation_id,m.created_at)
          FROM app.chat_visible m WHERE m.bot_id=$1 AND m.id=ANY($2)
          AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE (h.kind='messages' AND h.id=m.id)
            OR (h.kind='tasks' AND h.id=m.task_id))
          AND NOT EXISTS(SELECT FROM app.memory_pending_reviews j WHERE j.message_ids::jsonb ? m.id)
          AND NOT EXISTS(SELECT FROM app.topic_delegations d WHERE d.task_id=m.task_id
            AND (m.role='peer' OR (m.role='assistant' AND m.created_at>=d.created_at))) ORDER BY m.id",bot,&ids)
    } else {
        // A revocation need not change a memory version. Check its live
        // evidence even when D22 only asks whether a cached attempt is current.
        let q=format!("WITH {} SELECT jsonb_build_array(m.id,m.version,m.updated_at,m.sensitivity,t.role,t.owner,t.parent_id,t.sensitivity)
          FROM app.assistant_memories m LEFT JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id
          WHERE m.wid=app.current_wid() AND (m.bot_id=$3 OR ($5 AND m.kind='topic' AND t.owner='user'
              AND t.role='leaf' AND t.special IS NULL AND EXISTS(SELECT FROM app.bots b WHERE b.wid=m.wid
                AND b.id=m.bot_id AND b.owner_user_id='local-owner' AND b.status='active')))
            AND m.id=ANY($4) AND m.status='active'
          AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='memories' AND h.id=m.id)
          AND {} ORDER BY m.id",read::SOURCES,read::VERIFIED);
        vals!(tx, &q, OWNER, false, bot, &ids, kind == "dedupe-v1")
    };
    if ids.is_empty() || revisions.len() != ids.len() {
        return Ok(None);
    }
    let stamp = hash(&canonical(&json!([
        digest,
        item.id,
        item.version,
        target,
        bot,
        kind,
        row["hash"],
        ids,
        revisions,
        row["import"],
        row["cursor"]
    ])));
    Ok(Some((
        bot.to_owned(),
        stamp,
        row["stamp"].as_str().map(str::to_owned),
    )))
}

impl Sources<PgWrite> for MemorySource {
    fn current<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        item: &'a Source,
        digest: &'a str,
    ) -> Reply<'a, bool> {
        Box::pin(async move {
            match tx.context().principal() {
                Principal::Job(job) if job == "external.organizer" => {}
                Principal::ExternalBot(actor) if actor == bot => {}
                _ => return Err(CoreError::Forbidden),
            }
            let Some((owner, actual, stored)) = binding(tx, bot, item, digest).await? else {
                return Ok(false);
            };
            if stored.as_deref() != Some(&actual) {
                return Ok(false);
            }
            self.access.allowed(tx, &owner).await
        })
    }

    fn material<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        item: &'a Source,
    ) -> Reply<'a, Option<Material>> {
        Box::pin(async move {
            if item.domain != Domain::Memory {
                return Ok(None);
            }
            Ok(self.material(tx, bot, &item.id, item.version).await?.map(
                |(instruction, content)| Material {
                    instruction,
                    content,
                },
            ))
        })
    }
    fn apply<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        item: &'a Source,
        answer: &'a Value,
    ) -> Reply<'a, Check> {
        Box::pin(async move {
            if item.domain != Domain::Memory {
                return Ok(Check::Dropped);
            }
            Ok(
                match self.apply(tx, bot, &item.id, item.version, answer).await? {
                    Verdict::Applied => Check::Applied,
                    Verdict::Dropped => Check::Dropped,
                    Verdict::Invalid(reason) => Check::Invalid(reason),
                },
            )
        })
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
