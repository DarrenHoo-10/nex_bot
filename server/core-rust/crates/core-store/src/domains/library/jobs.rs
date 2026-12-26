use super::*;
use core_domain::domains::library::reminders::Reminders;
impl<M: Send> PgTx<M> {
    pub async fn library_reminders(
        &mut self,
        cipher: &WorkspaceCipher,
        at: i64,
    ) -> Result<Reminders> {
        let row=sqlx::query_as::<_,(i64,String)>("SELECT version,value_json FROM app.user_preferences WHERE wid=$1 AND key='memory.reminders'").bind(self.context().wid()).fetch_optional(self.connection()).await.map_err(db_error)?;
        let mut prefs = match row {
            None => Reminders::load(0, json!({}), cipher),
            Some((v, s)) => Reminders::load(v, parse(&s)?, cipher),
        }?;
        let zone = string(&prefs.state["options"]["timeZone"]).to_owned();
        self.library_offset(&mut prefs, &zone, at).await?;
        Ok(prefs)
    }
    pub async fn library_offset(
        &mut self,
        prefs: &mut Reminders,
        zone: &str,
        at: i64,
    ) -> Result<()> {
        let offset = sqlx::query_scalar::<_, i32>(
            "WITH t AS (SELECT to_timestamp($2::bigint/1000.0) AS instant)
             SELECT extract(epoch FROM (timezone(z.name,t.instant)-timezone('UTC',t.instant)))::int
             FROM pg_timezone_names z,t WHERE lower(z.name)=lower($1) LIMIT 1",
        )
        .bind(zone)
        .bind(at)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or_else(|| error(400, "提醒时区无效"))?;
        prefs.set_offset(zone, at, offset);
        Ok(())
    }
}
impl PgWrite {
    pub async fn library_save_reminders(
        &mut self,
        state: &mut Reminders,
        cipher: &WorkspaceCipher,
        at: i64,
    ) -> Result<()> {
        let new:Option<i64>=sqlx::query_scalar("INSERT INTO app.user_preferences(wid,key,value_json,updated_at) VALUES($1,'memory.reminders',$2,$3)
         ON CONFLICT(wid,key) DO UPDATE SET value_json=$2,updated_at=$3,version=user_preferences.version+1 WHERE user_preferences.version=$4 RETURNING version")
            .bind(self.context().wid()).bind(state.encode(cipher)?).bind(at).bind(state.version).fetch_optional(self.connection()).await.map_err(db_error)?;
        state.version = new.ok_or_else(stale)?;
        Ok(())
    }
}
use core_domain::domains::library::{shelf::Chapter, work::*};
impl PgWrite {
    pub async fn library_idle(&mut self) -> Result<bool> {
        sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.tasks WHERE wid=$1 AND status='running' AND ended_at IS NULL)")
            .bind(self.context().wid()).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn library_draft(
        &mut self,
        c: &Chapter,
        bot: &str,
        at: i64,
    ) -> Result<Option<(i64, uuid::Uuid)>> {
        let wid = self.context().wid();
        let previous=sqlx::query_as::<_,(String,i64,i64,bool,uuid::Uuid)>("SELECT fingerprint,failures,next_at,ciphertext IS NOT NULL,ticket FROM app.library_drafts WHERE wid=$1 AND chapter_id=$2 FOR UPDATE")
            .bind(wid).bind(&c.id).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some((f, n, next, ready, ticket)) = previous
            && f == c.fingerprint
        {
            return Ok((!ready && n <= 2 && next <= at).then_some((n, ticket)));
        }
        sqlx::query("DELETE FROM app.library_drafts WHERE wid=$1 AND chapter_id=$2")
            .bind(wid)
            .bind(&c.id)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let ticket=sqlx::query_scalar("INSERT INTO app.library_drafts(wid,chapter_id,fingerprint,failures,next_at) VALUES($1,$2,$3,0,$4) RETURNING ticket").bind(wid).bind(&c.id).bind(&c.fingerprint).bind(at).fetch_one(self.connection()).await.map_err(db_error)?;
        sqlx::query(
            "INSERT INTO app.library_inputs(wid,chapter_id,source) SELECT $1,$2,unnest($3::text[])",
        )
        .bind(wid)
        .bind(&c.id)
        .bind(dependencies(c, bot))
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(Some((0, ticket)))
    }
    pub async fn library_edition(
        &mut self,
        c: &Chapter,
        n: i64,
        ticket: uuid::Uuid,
        encrypted: Option<String>,
        at: i64,
    ) -> Result<()> {
        let (failures, due) = if encrypted.is_some() {
            (0, 0)
        } else {
            (
                n + 1,
                at + match n {
                    0 => 600000,
                    1 => 3600000,
                    _ => 0,
                },
            )
        };
        sqlx::query("UPDATE app.library_drafts SET failures=$4,next_at=$5,ciphertext=$6 WHERE wid=$1 AND chapter_id=$2 AND fingerprint=$3 AND ciphertext IS NULL AND failures=$7 AND ticket=$8")
         .bind(self.context().wid()).bind(&c.id).bind(&c.fingerprint).bind(failures).bind(due).bind(encrypted).bind(n).bind(ticket).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn library_folders(
        &mut self,
        folders: &[(String, String)],
        legacy: &(i64, String),
        at: i64,
    ) -> Result<Vec<Cursor>> {
        let wid = self.context().wid();
        let keys = folders.iter().map(|v| &v.0).collect::<Vec<_>>();
        sqlx::query("INSERT INTO app.matter_state(wid,project_key,covered_until,covered_turn,failures,next_at,retry_until,retry_turn)
        SELECT $1,unnest($2::text[]),$3,$4,0,0,0,'' ON CONFLICT DO NOTHING").bind(wid).bind(&keys).bind(legacy.0).bind(&legacy.1).execute(self.connection()).await.map_err(db_error)?;
        let rows=sqlx::query_as::<_,(String,i64,String,i64,String,i64,i64,Value)>("SELECT project_key,covered_until,covered_turn,retry_until,retry_turn,failures,coalesce(last_success,0),inflight FROM app.matter_state WHERE wid=$1 AND project_key=ANY($2) AND next_at<=$3 ORDER BY coalesce(last_success,0),project_key LIMIT 32 FOR UPDATE")
         .bind(wid).bind(keys).bind(at).fetch_all(self.connection()).await.map_err(db_error)?;
        rows.into_iter()
            .map(
                |(key, start, first, end, last, failures, last_success, raw)| {
                    let bot = folders
                        .iter()
                        .find(|v| v.0 == key)
                        .ok_or(CoreError::Invalid)?
                        .1
                        .clone();
                    Ok(Cursor {
                        flight: flight(raw)?,
                        key,
                        bot,
                        last_success,
                        covered: (start, first),
                        retry: (end, last),
                        failures,
                        limit: if failures >= 3 { 1 } else { 12 },
                    })
                },
            )
            .collect()
    }
    pub async fn library_progress(
        &mut self,
        c: &Cursor,
        end: (i64, String),
        at: i64,
        failure: bool,
        errors: Option<String>,
    ) -> Result<()> {
        let wid = self.context().wid();
        let (next, n, retry, due, msg) = if failure && c.failures < 3 {
            (
                c.covered.clone(),
                c.failures + 1,
                end,
                at + [600000, 3600000, 21600000][c.failures as usize],
                Some("整理失败，等待重试".to_owned()),
            )
        } else {
            let more = c.failures >= 3 && c.retry != end;
            (
                end,
                if more { 3 } else { 0 },
                if more {
                    c.retry.clone()
                } else {
                    (0, String::new())
                },
                0,
                if failure {
                    Some("单轮重试失败，已跳过该轮".to_owned())
                } else {
                    errors
                },
            )
        };
        let n=sqlx::query("UPDATE app.matter_state SET inflight='{}',covered_until=$3,covered_turn=$4,failures=$5,retry_until=$6,retry_turn=$7,next_at=$8,last_error=$9,last_success=CASE WHEN $10 THEN last_success ELSE $11 END
         WHERE wid=$1 AND project_key=$2 AND (covered_until,covered_turn,failures)=($12,$13,$14)")
         .bind(wid).bind(&c.key).bind(next.0).bind(next.1).bind(n).bind(retry.0).bind(retry.1).bind(due).bind(msg).bind(failure).bind(at).bind(c.covered.0).bind(&c.covered.1).bind(c.failures).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n != 1 {
            return Err(stale());
        }
        Ok(())
    }
    pub async fn library_gc(&mut self, at: i64) -> Result<bool> {
        Ok(sqlx::query("DELETE FROM app.matter_lookups WHERE wid=$1 AND id IN (SELECT id FROM app.matter_lookups WHERE wid=$1 AND at<$2 ORDER BY at,id LIMIT 256)").bind(self.context().wid()).bind(at-90*86400000).execute(self.connection()).await.map_err(db_error)?.rows_affected()==256)
    }
    pub async fn library_record_lookup(
        &mut self,
        cipher: &WorkspaceCipher,
        input: &Value,
        at: i64,
        policy: &dyn Policy,
    ) -> Result<()> {
        let q = string(&input["query"]);
        let q = cipher.encrypt(if policy.looks_secret(q) { "" } else { q })?;
        sqlx::query("INSERT INTO app.matter_lookups(wid,id,at,session_key,project_key,kind,query,results_json,ms) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
            .bind(self.context().wid()).bind(uid()).bind(at).bind(string(&input["session"])).bind(string(&input["project"])).bind(string(&input["kind"])).bind(q).bind(json!(array(&input["results"])).to_string()).bind(input["ms"].as_i64().unwrap_or_default()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn library_apply_matters(
        &mut self,
        mem: &dyn MemoryWrite<Self>,
        inv: &mut Inventory,
        batch: &Batch,
        available: &HashMap<String, (Page, bool)>,
        changes: &[Value],
        at: i64,
    ) -> Result<Vec<usize>> {
        if changes.len() > WRITE_BATCH {
            return Err(CoreError::Invalid);
        }
        let mut errors = vec![];
        for (i, v) in changes.iter().enumerate() {
            sqlx::query("SAVEPOINT library_page")
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            let result: Result<()> = async {
                let (old, data) = matters::check(v, batch, available, mem)?;
                let mut key = batch.project.clone();
                if let Some(p) = old {
                    let b = inv
                        .books
                        .iter()
                        .find(|b| {
                            b.pages
                                .iter()
                                .any(|q| q.id == p.id && q.version == p.version)
                        })
                        .ok_or_else(stale)?;
                    key = b.project_key.clone().ok_or_else(stale)?;
                    let meta = p.matter.as_ref().unwrap_or(&Value::Null);
                    if data["content"] == p.content
                        && data["title"] == p.title
                        && data["summary"] == p.summary
                        && ["aliases", "open", "ongoing"]
                            .iter()
                            .all(|k| data["meta"][*k] == meta[*k])
                    {
                        return Ok(());
                    }
                } else if key.is_empty() {
                    key = core_domain::domains::library::projects::named(
                        inv,
                        string(&v["project"]),
                        mem,
                    )
                    .map(|v| v.0)
                    .unwrap_or_else(|| "日常".into())
                }
                let (_, book) = self
                    .write_matter(inv, mem, &key, old, data, ("nexagent-matters", at))
                    .await?;
                replace_book(inv, book);
                Ok(())
            }
            .await;
            if let Err(e) = result {
                sqlx::query("ROLLBACK TO SAVEPOINT library_page")
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                if matches!(
                    e,
                    CoreError::StaleFence
                        | CoreError::Timeout
                        | CoreError::Busy
                        | CoreError::Forbidden
                        | CoreError::Internal
                ) {
                    return Err(e);
                }
                errors.push(i)
            }
            sqlx::query("RELEASE SAVEPOINT library_page")
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        }
        Ok(errors)
    }
}

fn flight(raw: Value) -> Result<Option<Flight>> {
    if raw == json!({}) {
        Ok(None)
    } else {
        serde_json::from_value(raw)
            .map(Some)
            .map_err(|_| CoreError::Internal)
    }
}

pub struct Sorting {
    pub flight: Option<Flight>,
    pub since: i64,
    pub failures: i64,
    pub cursor: String,
    pub finished: bool,
    pub due: bool,
}
impl PgWrite {
    pub async fn library_sorting(&mut self, at: i64) -> Result<Option<Sorting>> {
        let row=sqlx::query_as::<_,(i64,i64,String,bool,bool,Value)>("SELECT since,failures,page_cursor,done_at IS NOT NULL,next_at<=$2,inflight FROM app.matter_sorting WHERE wid=$1 AND id=1 FOR UPDATE").bind(self.context().wid()).bind(at).fetch_optional(self.connection()).await.map_err(db_error)?;
        row.map(|(since, failures, cursor, finished, due, raw)| {
            Ok(Sorting {
                flight: flight(raw)?,
                since,
                failures,
                cursor,
                finished,
                due,
            })
        })
        .transpose()
    }
    pub async fn library_sorted(
        &mut self,
        cursor: &str,
        failures: i64,
        done: bool,
        at: i64,
    ) -> Result<()> {
        let next = match failures {
            1 => at + 600000,
            2 => at + 3600000,
            3 => at + 21600000,
            _ => 0,
        };
        sqlx::query("UPDATE app.matter_sorting SET inflight='{}',page_cursor=$2,failures=$3,next_at=$4,done_at=$5 WHERE wid=$1 AND id=1")
          .bind(self.context().wid()).bind(cursor).bind(failures).bind(next).bind(done.then_some(at)).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn library_retired(&mut self, key: &str) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.kb_books WHERE wid=$1 AND project_key=$2 AND status='deleted')").bind(self.context().wid()).bind(key).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn library_retire_folder(&mut self, key: &str) -> Result<()> {
        sqlx::query("UPDATE app.kb_books SET slug='retired-'||id,project_key=NULL WHERE wid=$1 AND project_key=$2 AND status='deleted'").bind(self.context().wid()).bind(key).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn library_sort_move(
        &mut self,
        mem: &dyn MemoryWrite<Self>,
        inv: &mut Inventory,
        id: &str,
        target: &str,
        name: &str,
        at: i64,
    ) -> Result<bool> {
        sqlx::query("SAVEPOINT sort_page")
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let result = async {
            let Some(from) = inv
                .books
                .iter()
                .find(|b| b.pages.iter().any(|p| p.id == id))
            else {
                return Ok(false);
            };
            if from.project_key.as_deref() == Some(target) {
                return Ok(false);
            }
            let mut to = self.project_book(inv, target, name, mem, at).await?;
            let source = self
                .move_pages(inv, mem, from, &mut to, &[id.into()], at)
                .await?;
            replace_book(inv, source);
            replace_book(inv, to);
            Ok(true)
        }
        .await;
        let moved = matches!(result, Ok(true));
        if let Err(e) = result {
            sqlx::query("ROLLBACK TO SAVEPOINT sort_page")
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            if !matches!(
                e,
                CoreError::Legacy {
                    status: 400 | 404 | 409,
                    ..
                } | CoreError::Conflict
            ) {
                return Err(e);
            }
        }
        sqlx::query("RELEASE SAVEPOINT sort_page")
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(moved)
    }
}

fn replace_book(inv: &mut Inventory, book: Book) {
    if let Some(i) = inv.books.iter().position(|b| b.id == book.id) {
        if book.pages.is_empty() {
            inv.books.remove(i);
        } else {
            inv.books[i] = book;
        }
    } else if !book.pages.is_empty() {
        inv.books.push(book);
    }
}

impl PgWrite {
    /// The workflow and cursor rows are already locked. Save the request
    /// together with outbox acceptance or the last successfully applied slice.
    pub async fn library_save_flight(&mut self, folder: Option<&str>, f: &Flight) -> Result<()> {
        let wid = self.context().wid();
        let due = if f.unknown { i64::MAX } else { 0 };
        let result=if let Some(folder)=folder {
            sqlx::query("UPDATE app.matter_state SET inflight=$3,next_at=$4,last_error=$5 WHERE wid=$1 AND project_key=$2")
            .bind(wid).bind(folder).bind(json!(f)).bind(due).bind(f.unknown.then_some("整理结果待核实")).execute(self.connection()).await
        }else{
            sqlx::query("UPDATE app.matter_sorting SET inflight=$2,next_at=$3 WHERE wid=$1 AND id=1")
            .bind(wid).bind(json!(f)).bind(due).execute(self.connection()).await
        }.map_err(db_error)?;
        if result.rows_affected() != 1 {
            return Err(stale());
        }
        Ok(())
    }
    /// D15/D22 calls this after reconciling an unknown outcome. Wake only
    /// the exact parked key. The worker may only poll its durable receipt.
    pub async fn library_reconciled(&mut self, key: &str) -> Result<bool> {
        let wid = self.context().wid();
        let mut resumed = false;
        for q in [
            "UPDATE app.matter_state SET next_at=0 WHERE wid=$1 AND inflight<>'{}' AND inflight->>'key'=$2 AND next_at=$3",
            "UPDATE app.matter_sorting SET next_at=0 WHERE wid=$1 AND inflight->>'key'=$2 AND next_at=$3",
        ] {
            resumed |= sqlx::query(q)
                .bind(wid)
                .bind(key)
                .bind(i64::MAX)
                .execute(self.connection())
                .await
                .map_err(db_error)?
                .rows_affected()
                > 0;
        }
        if resumed {
            self.notify_on_commit("library.matters");
        }
        Ok(resumed)
    }
}
