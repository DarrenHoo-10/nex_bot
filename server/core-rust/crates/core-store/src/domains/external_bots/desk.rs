//! D22 owns the serial queue, timers and acknowledgements. No prompt,
//! generated text, external credential or untrusted error is bound to SQL.
use super::*;
use crate::postgres::PgTx;
use organizer::{Domain, JOB, Material, Receipt, Source};
use std::time::Duration;
macro_rules! retry_organizer {
    ($tx:expr, $body:expr) => {{
        let mut outcome = Err(CoreError::Busy);
        for _ in 0..ORGANIZER_RETRIES {
            $tx.begin_item().await?;
            let result: RaceResult<_> = $body;
            let stale = matches!(result, Err(RaceError::Stale));
            let finished = $tx
                .end_item(result.map_err(RaceError::rollback_core))
                .await?;
            if !stale {
                outcome = finished;
                break;
            }
        }
        outcome
    }};
}

mod chat;
pub(super) use chat::submission;

type Provider = dyn organizer::Sources<PgWrite>;

const ORGANIZER_RETRIES: usize = 5;
const SCHEDULE_RETRIES: usize = 8;

#[derive(Debug)]
pub(super) enum RaceError {
    Stale,
    Other(CoreError),
}
impl From<CoreError> for RaceError {
    fn from(error: CoreError) -> Self {
        Self::Other(error)
    }
}
impl RaceError {
    pub(super) fn into_core(self) -> CoreError {
        match self {
            Self::Stale => CoreError::Busy,
            Self::Other(error) => error,
        }
    }
    fn rollback_core(self) -> CoreError {
        match self {
            // Avoid inflating PgWrite's batch_busy counter on internal optimistic retries.
            Self::Stale => CoreError::Conflict,
            Self::Other(error) => error,
        }
    }
}
pub(super) type RaceResult<T> = std::result::Result<T, RaceError>;

/// Private to one task request, consumed by the writer. A caller cannot
/// supply its own grants, material, or owner implementation here.
pub struct TaskView {
    scope: Option<(Uuid, String, String, Op)>,
    owners: Vec<(Domain, Box<Provider>)>,
}
impl TaskView {
    fn owner<'a>(
        &'a self,
        port: &'a Port,
        domain: Domain,
    ) -> Option<&'a dyn organizer::Sources<PgWrite>> {
        self.owners
            .iter()
            .find(|(d, _)| *d == domain)
            .map(|(_, o)| &**o as &dyn organizer::Sources<PgWrite>)
            .or_else(|| port.organizer(domain))
            .filter(|owner| owner.available())
    }
}

impl PgRead {
    pub async fn external_task_view(
        &mut self,
        svc: &Services<'_>,
        auth: &str,
        r: &Request,
    ) -> Result<TaskView> {
        let id = r.object.strip_prefix("task:").ok_or(CoreError::Invalid)?;
        let bot = actor(&self.verify_external(auth, false, false).await?)?.id;
        let mut view = TaskView {
            scope: Some((self.context().wid(), bot.clone(), id.to_owned(), r.op)),
            owners: Vec::new(),
        };
        if r.op == Op::SendChat {
            let (key, input) = chat::submission(&r.data)?;
            let (_, identity) = chat::hashes(key, input);
            // Replay and mismatched opKeys must not depend on source availability.
            let seen: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.organizer_receipts
                 WHERE wid=$1 AND task_id=$2 AND request_hash=$3)",
            )
            .bind(self.context().wid())
            .bind(id)
            .bind(identity)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if seen {
                return Ok(view);
            }
        } else if r.op != Op::ReadChat {
            return Err(CoreError::Invalid);
        }
        let Some(t) = self
            .active_task()
            .await?
            .filter(|t| t.id == id && t.bot == bot)
        else {
            return Ok(view);
        };
        if self.external_now().await? >= t.deadline().0 {
            return Ok(view);
        }
        let items = self.organizer_items(Some(id)).await?;
        for domain in [Domain::Library, Domain::Memory] {
            let Some(owner) = svc.port.organizer(domain).filter(|owner| owner.available()) else {
                continue;
            };
            let sources = items
                .iter()
                .filter(|i| i.open && i.bot == bot && i.source.domain == domain)
                .map(|i| i.source.clone())
                .collect::<Vec<_>>();
            if !sources.is_empty()
                && let Some(prepared) = owner.prepare(self, &bot, &sources).await?
            {
                view.owners.push((domain, prepared));
            }
        }
        Ok(view)
    }
}

impl PgWrite {
    pub async fn external_task_chat(
        &mut self,
        svc: &Services<'_>,
        auth: &str,
        r: &Request,
        view: TaskView,
    ) -> Result<Response> {
        let id = r.object.strip_prefix("task:").ok_or(CoreError::Invalid)?;
        let bot = actor(&self.credentials(auth, false, false).await?)?.id;
        if !matches!(&view.scope,Some((wid,owner,task,op)) if *wid==self.context().wid() && *owner==bot && task==id && *op==r.op)
        {
            return Err(CoreError::Forbidden);
        }
        let owners = Owners {
            port: svc.port,
            view: &view,
        };
        let result = match r.op {
            Op::ReadChat => {
                self.read_organizer(
                    owners,
                    &bot,
                    id,
                    clamp(&r.data["limit"], 30, 1, 100) as usize,
                )
                .await?
            }
            Op::SendChat => {
                let (key, input) = chat::submission(&r.data)?;
                self.submit_organizer(owners, &bot, id, key, input).await?
            }
            _ => return Err(CoreError::Invalid),
        };
        Ok(Response::Json(result))
    }
}
#[derive(Clone, Copy)]
pub(super) struct Owners<'a> {
    port: &'a Port,
    view: &'a TaskView,
}
impl<'a> Owners<'a> {
    pub(super) fn new(port: &'a Port) -> Self {
        static EMPTY: TaskView = TaskView {
            scope: None,
            owners: Vec::new(),
        };
        Self { port, view: &EMPTY }
    }
    fn organizer(&self, domain: Domain) -> Option<&'a dyn organizer::Sources<PgWrite>> {
        self.view.owner(self.port, domain)
    }
    pub(super) fn is_prepared(&self) -> bool {
        !self.view.owners.is_empty()
    }
}

fn receipt(state: &str) -> Result<Receipt> {
    Ok(match state {
        "waiting" | "open" => Receipt::Pending,
        "skipped" | "failed" => Receipt::TaskUndelivered,
        "dropped" => Receipt::RequestDropped,
        "accepted" => Receipt::Accepted,
        _ => return Err(CoreError::Internal),
    })
}

struct Task {
    id: String,
    bot: String,
    created: i64,
    first: Option<i64>,
    last: i64,
    position: i64,
    errors: Vec<organizer::ErrorCode>,
}
impl Task {
    fn deadline(&self) -> (i64, &'static str) {
        organizer::deadline(self.created, self.first, self.last)
    }
}

struct Item {
    bot: String,
    source: Source,
    hash: String,
    slot: organizer::Slot,
    tokens: i64,
    serial: i64,
    open: bool,
    tries: i32,
}

impl<M: Send> PgTx<M> {
    /// The caller owns the choice of bot. This query never takes a row lock.
    pub async fn organizer_enabled(&mut self, bot: &str) -> Result<bool> {
        trusted(self.context())?;
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.external_bots e
            JOIN app.bots b ON (b.wid,b.id)=(e.wid,e.bot_id)
            WHERE e.wid=$1 AND e.bot_id=$2 AND b.owner_user_id='local-owner' AND b.status='active')")
            .bind(self.context().wid()).bind(bot).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn organizer_available(&mut self, bot: &str) -> Result<bool> {
        trusted(self.context())?;
        let resting: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.organizer_state
            WHERE wid=$1 AND rest_until>extract(epoch FROM clock_timestamp())*1000)",
        )
        .bind(self.context().wid())
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if resting {
            return Ok(false);
        }
        self.external_reachable(bot).await
    }

    pub(super) async fn organizer_unread(&mut self, bot: &str) -> Result<Option<String>> {
        let now = self.external_now().await?;
        let row:Option<(String,i64,Option<i64>,i64)>=sqlx::query_as("SELECT id,created_at,first_at,last_at
            FROM app.organizer_tasks WHERE wid=$1 AND bot_id=$2 AND outcome IS NULL AND NOT is_read")
            .bind(self.context().wid()).bind(bot).fetch_optional(self.connection()).await.map_err(db_error)?;
        Ok(row.and_then(|(id, created, first, last)| {
            (organizer::deadline(created, first, last).0 > now).then_some(id)
        }))
    }

    /// Missing is distinct from failed. A lookup never dispatches a request.
    pub async fn organizer_receipt(&mut self, source: &Source) -> Result<Option<Receipt>> {
        trusted(self.context())?;
        let state: Option<String> = sqlx::query_scalar(
            "SELECT status FROM app.organizer_requests
            WHERE wid=$1 AND domain=$2 AND source_id=$3 AND version=$4",
        )
        .bind(self.context().wid())
        .bind(source.domain.name())
        .bind(&source.id)
        .bind(source.version)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        state.as_deref().map(receipt).transpose()
    }
}

impl PgWrite {
    /// Called by the source domain in the same transaction as its work row.
    /// Replays are resolved before checking reachability or the rest clock.
    pub async fn organizer_enqueue(
        &mut self,
        port: &Port,
        bot: &str,
        source: &Source,
        material: &Material,
    ) -> Result<Receipt> {
        trusted(self.context())?;
        let now = self.external_now().await?;
        let wid = self.context().wid();
        if source.version < 0
            || source.id.is_empty()
            || source.id.len() > 128
            || !source
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
        {
            return Err(CoreError::Invalid);
        }
        let hash = material.digest();
        let prior: Option<(String, String, String)> = sqlx::query_as(
            "SELECT status,bot_id,material_hash FROM app.organizer_requests
            WHERE wid=$1 AND domain=$2 AND source_id=$3 AND version=$4",
        )
        .bind(wid)
        .bind(source.domain.name())
        .bind(&source.id)
        .bind(source.version)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if let Some((state, target, digest)) = prior {
            if target != bot || digest != hash {
                return Err(CoreError::Conflict);
            }
            return receipt(&state);
        }
        if port.organizer(source.domain).is_none_or(|p| !p.available()) {
            return Ok(Receipt::TaskUndelivered);
        }
        if material.size() > organizer::TOKENS {
            return Err(CoreError::TooLarge);
        }
        if !self.organizer_available(bot).await? {
            return Ok(Receipt::TaskUndelivered);
        }
        let inserted: Option<i64> = sqlx::query_scalar(
            "WITH seq AS (
            INSERT INTO app.organizer_state(wid,serial) VALUES($1,1)
            ON CONFLICT(wid) DO UPDATE SET serial=app.organizer_state.serial+1 RETURNING serial)
            INSERT INTO app.organizer_requests(wid,serial,bot_id,domain,source_id,version,
               material_hash,instruction_hash,parts,tokens,status)
            SELECT $1,serial,$2,$3,$4,$5,$6,$7,$8,$9,'waiting' FROM seq
            ON CONFLICT(wid,domain,source_id,version) DO NOTHING
            RETURNING serial",
        )
        .bind(wid)
        .bind(bot)
        .bind(source.domain.name())
        .bind(&source.id)
        .bind(source.version)
        .bind(&hash)
        .bind(sha(&material.instruction))
        .bind(material.parts() as i32)
        .bind(material.size())
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if inserted.is_none() {
            let prior: Option<(String, String, String)> = sqlx::query_as(
                "SELECT status,bot_id,material_hash FROM app.organizer_requests
                WHERE wid=$1 AND domain=$2 AND source_id=$3 AND version=$4",
            )
            .bind(wid)
            .bind(source.domain.name())
            .bind(&source.id)
            .bind(source.version)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
            let Some((state, target, digest)) = prior else {
                return Err(CoreError::Conflict);
            };
            if target != bot || digest != hash {
                return Err(CoreError::Conflict);
            }
            return receipt(&state);
        }
        self.schedule_organizer(now, false).await?;
        Ok(Receipt::Pending)
    }

    /// None is the settings-change path. A single abort leaves siblings alone.
    pub async fn organizer_cancel(&mut self, source: Option<&Source>) -> Result<()> {
        trusted(self.context())?;
        let now = self.external_now().await?;
        let wid = self.context().wid();
        self.withdraw(source, None, now).await?;
        if source.is_none() {
            sqlx::query("UPDATE app.organizer_state SET failures=0,rest_until=0 WHERE wid=$1")
                .bind(wid)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        }
        Ok(())
    }
    pub async fn organizer_release(&mut self, bot: &str) -> Result<()> {
        trusted(self.context())?;
        let now = self.external_now().await?;
        self.withdraw(None, Some(bot), now).await
    }
    async fn withdraw(
        &mut self,
        source: Option<&Source>,
        bot: Option<&str>,
        now: i64,
    ) -> Result<()> {
        let wid = self.context().wid();
        // Accepted plans no longer have an open request to withdraw.
        if source.is_none() {
            self.library_wake_prepared(bot).await?;
        }
        let closed: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "UPDATE app.organizer_requests SET status=$6
             WHERE wid=$1 AND status IN ('waiting','open') AND ($2::text IS NULL OR bot_id=$2)
             AND ($3::text IS NULL OR (domain=$3 AND source_id=$4 AND version=$5))
             RETURNING domain,source_id,task_id",
        )
        .bind(wid)
        .bind(bot)
        .bind(source.map(|s| s.domain.name()))
        .bind(source.map(|s| &s.id))
        .bind(source.map(|s| s.version))
        .bind(if bot.is_some() { "failed" } else { "dropped" })
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        if closed.is_empty() {
            if let Some(b) = bot
                && let Some(mut t) = self.active_task().await?
                && t.bot == b
                && self.touch_task(&mut t).await?
                && !self.has_open(&t).await?
            {
                return self.finish_task(&t, "dropped", now).await;
            }
            return Ok(());
        }
        // A settings change can release the entire backlog. Wake all
        // corresponding cursors with a fixed number of database statements.
        let keys = closed
            .iter()
            .filter(|(domain, _, _)| domain == "library")
            .map(|(_, id, _)| id.as_str())
            .collect::<Vec<_>>();
        if keys.len() != closed.len() {
            self.notify_on_commit("memory.due")
        }
        if !keys.is_empty() {
            self.library_reconciled_many(&keys).await?;
        }
        if let Some(mut t) = self.active_task().await?
            && (bot == Some(t.bot.as_str())
                || closed
                    .iter()
                    .any(|(_, _, task)| task.as_deref() == Some(t.id.as_str())))
            && self.touch_task(&mut t).await?
            && !self.has_open(&t).await?
        {
            return self.finish_task(&t, "dropped", now).await;
        }
        self.schedule_organizer(now, false).await
    }
    async fn resume_owner(&mut self, domain: &str, id: &str) -> Result<()> {
        if domain == "library" {
            self.library_reconciled(id).await?;
        } else {
            self.notify_on_commit("memory.due");
        }
        Ok(())
    }
    async fn schedule_organizer(&mut self, now: i64, reset: bool) -> Result<()> {
        let wid = self.context().wid();
        for _ in 0..SCHEDULE_RETRIES {
            // Only the first ten affect the timer, even on a large backlog.
            // Read the waiting window and serial in a single MVCC snapshot,
            // then conditionally write against that serial so a concurrent
            // organizer_enqueue can never have its gather_at cleared.
            let state: Option<(i64, i64, Option<i64>, i64)> = sqlx::query_as(
                "WITH q AS (
                    SELECT tokens FROM app.organizer_requests
                    WHERE wid=$1 AND status='waiting' ORDER BY serial LIMIT 10
                )
                SELECT
                    (SELECT count(*) FROM q),
                    (SELECT coalesce(sum(tokens),0)::bigint FROM q),
                    s.waiting_since,
                    s.serial
                FROM app.organizer_state s
                WHERE s.wid=$1",
            )
            .bind(wid)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
            let Some((count, size, first, serial)) = state else {
                return Ok(());
            };
            let first = (count > 0).then_some(if reset { now } else { first.unwrap_or(now) });
            let due = first.map(|at| {
                organizer::gather(
                    at,
                    now,
                    count >= organizer::REQUESTS as i64 || size >= organizer::TOKENS,
                )
            });
            let updated = sqlx::query(
                "UPDATE app.organizer_state SET waiting_since=$2,gather_at=$3
                 WHERE wid=$1 AND serial=$4",
            )
            .bind(wid)
            .bind(first)
            .bind(due)
            .bind(serial)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
            if updated == 1 {
                self.notify_on_commit(JOB);
                return Ok(());
            }
        }
        Err(CoreError::Busy)
    }
}
impl<M: Send> PgTx<M> {
    async fn active_task(&mut self) -> Result<Option<Task>> {
        Ok(sqlx::query_as(
            "SELECT id,bot_id,created_at,first_at,last_at,position,to_jsonb(errors)
            FROM app.organizer_tasks WHERE wid=$1 AND outcome IS NULL",
        )
        .bind(self.context().wid())
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .map(|(id, bot, created, first, last, position, errors)| Task {
            id,
            bot,
            created,
            first,
            last,
            position,
            // A pending task from a previous build may carry legacy strings.
            // Only allowlisted codes can be written back or audited.
            errors: serde_json::from_value(errors)
                .unwrap_or_else(|_| vec![organizer::ErrorCode::InvalidResult]),
        }))
    }
    async fn has_open(&mut self, t: &Task) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.organizer_requests WHERE wid=$1 AND task_id=$2 AND status='open')")
            .bind(self.context().wid()).bind(&t.id).fetch_one(self.connection()).await.map_err(db_error)
    }
}
impl PgWrite {
    async fn sync_task(
        &mut self,
        t: &mut Task,
        first_at: Option<i64>,
        last_at: Option<i64>,
        position: Option<i64>,
        read: bool,
        new_errors: &[organizer::ErrorCode],
    ) -> Result<bool> {
        let row: Option<(Option<i64>, i64, i64, Value)> = sqlx::query_as(
            "UPDATE app.organizer_tasks
             SET first_at = coalesce(first_at, $3),
                 last_at = greatest(last_at, coalesce($4, last_at)),
                 position = coalesce($5, position),
                 is_read = is_read OR $6,
                 errors = CASE
                     WHEN jsonb_array_length($7::jsonb) = 0 THEN errors
                     ELSE ARRAY(
                         SELECT code FROM (
                             SELECT code, ord
                             FROM unnest(app.organizer_tasks.errors) WITH ORDINALITY AS e(code, ord)
                             UNION ALL
                             SELECT code, 100 + ord
                             FROM jsonb_array_elements_text($7::jsonb) WITH ORDINALITY AS n(code, ord)
                         ) u
                         GROUP BY code
                         ORDER BY min(ord)
                         LIMIT 5
                     )
                 END
             WHERE wid=$1 AND id=$2 AND outcome IS NULL
             RETURNING first_at,last_at,position,to_jsonb(errors)",
        )
        .bind(self.context().wid())
        .bind(&t.id)
        .bind(first_at)
        .bind(last_at)
        .bind(position)
        .bind(read)
        .bind(json!(new_errors))
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((first, last, pos, errors)) = row else {
            return Ok(false);
        };
        t.first = first;
        t.last = last;
        t.position = pos;
        t.errors = serde_json::from_value(errors)
            .unwrap_or_else(|_| vec![organizer::ErrorCode::InvalidResult]);
        Ok(true)
    }
    async fn touch_task(&mut self, t: &mut Task) -> Result<bool> {
        self.sync_task(t, None, None, None, false, &[]).await
    }
    async fn finish_task(&mut self, t: &Task, outcome: &str, now: i64) -> Result<()> {
        let wid = self.context().wid();
        let (requests, tokens, accepted, skipped, dropped): (i64, i64, i64, i64, i64) =
            sqlx::query_as(
                "SELECT count(*),coalesce(sum(tokens),0)::bigint,
            count(*) FILTER(WHERE status='accepted'),count(*) FILTER(WHERE status='skipped'),
            count(*) FILTER(WHERE status='dropped')
            FROM app.organizer_requests WHERE wid=$1 AND task_id=$2",
            )
            .bind(wid)
            .bind(&t.id)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        let outcome = if dropped == requests {
            "dropped"
        } else if outcome == "dropped" && (accepted > 0 || skipped > 0) {
            "done"
        } else {
            outcome
        };
        let report = json!({"taskId":t.id,"outcome":outcome,"requests":requests,"tokens":tokens,
            "accepted":accepted,"skipped":skipped,"errors":t.errors,
            "pickedUpMs":t.first.map(|at|at-t.created),"tookMs":now-t.created});
        let closed = sqlx::query(
            "UPDATE app.organizer_tasks SET outcome=$3,report=$4,errors=ARRAY(SELECT jsonb_array_elements_text($5::jsonb)),first_at=$6,last_at=$7
            WHERE wid=$1 AND id=$2 AND outcome IS NULL",
        )
        .bind(wid)
        .bind(&t.id)
        .bind(outcome)
        .bind(report)
        .bind(json!(t.errors))
        .bind(t.first)
        .bind(t.last)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if closed == 1 {
            let failed =
                accepted == 0 && outcome != "dropped" && (outcome != "done" || skipped == 0);
            if failed {
                sqlx::query(
                    "UPDATE app.organizer_state
                     SET rest_until=$2 + CASE
                             WHEN failures<=0 THEN 600000
                             WHEN failures=1 THEN 1800000
                             ELSE 3600000
                         END,
                         failures=failures+1
                     WHERE wid=$1",
                )
                .bind(wid)
                .bind(now)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            } else if accepted > 0 {
                sqlx::query("UPDATE app.organizer_state SET failures=0,rest_until=0 WHERE wid=$1")
                    .bind(wid)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
            }
        }
        self.schedule_organizer(now, false).await
    }
}

impl Item {
    fn from_row(row: Value) -> Result<Self> {
        let domain = match get(&row, "domain")? {
            "library" => Domain::Library,
            "memory" => Domain::Memory,
            _ => return Err(CoreError::Internal),
        };
        Ok(Self {
            bot: get(&row, "bot_id")?.to_owned(),
            source: Source {
                domain,
                id: get(&row, "source_id")?.to_owned(),
                version: num(&row, "version")?,
            },
            hash: get(&row, "material_hash")?.to_owned(),
            slot: organizer::Slot {
                instruction_hash: get(&row, "instruction_hash")?.to_owned(),
                parts: num(&row, "parts")? as usize,
                material: None,
            },
            tokens: num(&row, "tokens")?,
            serial: num(&row, "serial")?,
            open: matches!(get(&row, "status")?, "open" | "waiting"),
            tries: num(&row, "tries")? as i32,
        })
    }
    pub(super) async fn save(
        &mut self,
        tx: &mut PgWrite,
        status: &str,
        answer: Option<String>,
        expected_tries: Option<i32>,
    ) -> RaceResult<()> {
        let result = sqlx::query(
            "UPDATE app.organizer_requests SET status=$3,tries=$4,answer_hash=$5
             WHERE wid=$1 AND serial=$2 AND status IN ('open','waiting')
               AND domain=$6 AND source_id=$7 AND version=$8
               AND ($9::integer IS NULL OR tries=$9)",
        )
        .bind(tx.context().wid())
        .bind(self.serial)
        .bind(status)
        .bind(self.tries)
        .bind(answer)
        .bind(self.source.domain.name())
        .bind(&self.source.id)
        .bind(self.source.version)
        .bind(expected_tries)
        .execute(tx.connection())
        .await
        .map_err(db_error)?;
        if result.rows_affected() != 1 {
            return Err(RaceError::Stale);
        }
        if status != "open" {
            self.open = false;
            self.slot.material = None;
            tx.resume_owner(self.source.domain.name(), &self.source.id)
                .await?;
        }
        Ok(())
    }
    async fn refresh(
        &mut self,
        tx: &mut PgWrite,
        port: Owners<'_>,
        reading: bool,
    ) -> RaceResult<()> {
        if !self.open {
            return Ok(());
        }
        let Some(owner) = port.organizer(self.source.domain) else {
            return self.save(tx, "failed", None, None).await;
        };
        // Only delivery to a reader needs plaintext. For gathering, expiry
        // and submissions validate the immutable revision and access in place.
        if !reading {
            if !owner
                .current(tx, &self.bot, &self.source, &self.hash)
                .await?
            {
                self.save(tx, "dropped", None, None).await?;
            }
            return Ok(());
        }
        match owner.material(tx, &self.bot, &self.source).await? {
            Some(m) if m.digest() == self.hash => self.slot.material = Some(m),
            _ => self.save(tx, "dropped", None, None).await?,
        }
        Ok(())
    }
}

impl<M: Send> PgTx<M> {
    async fn organizer_items(&mut self, task: Option<&str>) -> Result<Vec<Item>> {
        let rows: Vec<Value> = if let Some(id) = task {
            sqlx::query_scalar(
                "SELECT to_jsonb(r) FROM app.organizer_requests r
                WHERE wid=$1 AND task_id=$2 ORDER BY item",
            )
            .bind(self.context().wid())
            .bind(id)
            .fetch_all(self.connection())
            .await
        } else {
            sqlx::query_scalar(
                "SELECT to_jsonb(r) FROM app.organizer_requests r
                WHERE wid=$1 AND status='waiting' ORDER BY serial LIMIT 10",
            )
            .bind(self.context().wid())
            .fetch_all(self.connection())
            .await
        }
        .map_err(db_error)?;
        rows.into_iter().map(Item::from_row).collect()
    }
}
impl PgWrite {
    async fn open_items(
        &mut self,
        port: Owners<'_>,
        t: &mut Task,
        now: i64,
        reading: bool,
    ) -> RaceResult<Vec<Item>> {
        let mut items = self.organizer_items(Some(&t.id)).await?;
        for item in &mut items {
            if item.bot != t.bot {
                return Err(RaceError::Other(CoreError::Conflict));
            }
            item.refresh(self, port, reading && now < t.deadline().0)
                .await?;
        }
        if !items.iter().any(|i| i.open) {
            if self.touch_task(t).await? && !self.has_open(t).await? {
                self.finish_task(t, "dropped", now).await?;
            }
            return Ok(vec![]);
        }
        if now >= t.deadline().0 {
            for item in items.iter_mut().filter(|i| i.open) {
                item.save(self, "failed", None, None).await?;
            }
            if !self.touch_task(t).await? || now < t.deadline().0 {
                return Err(RaceError::Stale);
            }
            let outcome = match t.first {
                None => "missed",
                Some(first) if now - first >= organizer::ANSWER => "overdue",
                _ => "quiet",
            };
            self.finish_task(t, outcome, now).await?;
            return Ok(vec![]);
        }
        Ok(items)
    }

    /// Bounded to one task per transaction. The wake effect is delivered by
    /// external.wake after commit. Recovery never queues a second wake.
    #[doc(hidden)]
    pub async fn organizer_tick(&mut self, svc: &Services<'_>) -> Result<Duration> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        retry_organizer!(self, self.organizer_tick_once(svc).await)
    }
    async fn organizer_tick_once(&mut self, svc: &Services<'_>) -> RaceResult<Duration> {
        let now = self.external_now().await?;
        let wid = self.context().wid();
        let delay = |due: i64| Duration::from_millis((due - now).max(1) as u64);
        if let Some(mut t) = self.active_task().await? {
            if now < t.deadline().0 {
                return Ok(delay(t.deadline().0));
            }
            self.open_items(Owners::new(svc.port), &mut t, now, false)
                .await?;
            return Ok(delay(now));
        }
        let gather: Option<i64> = sqlx::query_scalar(
            "SELECT gather_at FROM app.organizer_state
            WHERE wid=$1 AND gather_at IS NOT NULL",
        )
        .bind(wid)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        // A lost notification cannot strand the first request.
        let Some(due) = gather else {
            let stranded: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.organizer_requests WHERE wid=$1 AND status='waiting')",
            )
            .bind(wid)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if stranded {
                self.schedule_organizer(now, false).await?;
                return Ok(delay(now));
            }
            return Ok(Duration::from_secs(15));
        };
        if due > now {
            return Ok(delay(due));
        }
        let mut waiting = self.organizer_items(None).await?;
        let mut chosen: Option<String> = None;
        let mut size = 0;
        let mut selected = vec![];
        for item in &mut waiting {
            item.refresh(self, Owners::new(svc.port), false).await?;
            if !item.open {
                continue;
            }
            if let Some(bot) = &chosen {
                if &item.bot != bot || size + item.tokens > organizer::TOKENS {
                    break;
                }
            } else {
                chosen = Some(item.bot.clone());
            }
            size += item.tokens;
            selected.push(item.serial);
        }
        let Some(bot) = chosen else {
            self.schedule_organizer(now, false).await?;
            return Ok(delay(now));
        };
        if !self.organizer_available(&bot).await? {
            self.withdraw(None, Some(&bot), now).await?;
            return Ok(delay(now));
        }
        let id = organizer::new_task()?;
        let inserted = sqlx::query(
            "INSERT INTO app.organizer_tasks(wid,id,bot_id,created_at,last_at) VALUES($1,$2,$3,$4,$4)",
        )
        .bind(wid)
        .bind(&id)
        .bind(&bot)
        .bind(now)
        .execute(self.connection())
        .await;
        if let Err(err) = inserted {
            if err.as_database_error().and_then(|db| db.constraint()) == Some("organizer_one_task")
            {
                return Err(RaceError::Stale);
            }
            return Err(db_error(err).into());
        }
        let updated = sqlx::query(
            "UPDATE app.organizer_requests SET task_id=$2,status='open',item=array_position($3::bigint[],serial)
             WHERE wid=$1 AND status='waiting' AND serial=ANY($3)",
        )
        .bind(wid)
        .bind(&id)
        .bind(&selected)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if updated != selected.len() as u64 {
            return Err(RaceError::Stale);
        }
        self.schedule_organizer(now, true).await?;
        self.external_task_wake(svc, &bot, &format!("task:{id}"))
            .await?;
        Ok(delay(now + organizer::PICKUP))
    }
}
