use super::*;
use source::{Page, hash_row};
use sqlx::{Connection, PgConnection, Postgres, Row, Transaction, postgres::PgRow};
use std::fmt::Write;
use std::sync::Mutex;

// Reject local duplicates before pool acquisition, even for a single-
// connection pool. The database lock also covers separate admin processes.
static RUNNING: Mutex<BTreeSet<Uuid>> = Mutex::new(BTreeSet::new());
pub(super) struct Running(Uuid);
impl Running {
    pub fn enter(wid: Uuid) -> Result<Self> {
        if !RUNNING.lock().map_err(|_| Error::Database)?.insert(wid) {
            return Err(Error::AlreadyRunning);
        }
        Ok(Self(wid))
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        if let Ok(mut running) = RUNNING.lock() {
            running.remove(&self.0);
        }
    }
}

pub(super) async fn lock_workspace(conn: &mut PgConnection, wid: Uuid) -> Result<i64> {
    let (key,locked):(i64,bool)=sqlx::query_as(
        "SELECT k,pg_try_advisory_lock(k) FROM (SELECT hashtextextended('core-import:' || $1::uuid::text,0) k) scoped"
    ).bind(wid).fetch_one(conn).await?;
    if !locked {
        return Err(Error::AlreadyRunning);
    }
    Ok(key)
}

pub(super) const BOTS_TABLE: &str = "app.\"bots\"";
pub(super) const INBOX_TABLE: &str = "app.\"inbox\"";

pub(super) struct Destination {
    wid: Uuid,
    pub batch: Uuid,
}

pub(super) fn write_error(err: sqlx::Error) -> Error {
    match err.as_database_error().and_then(|e| e.code()).as_deref() {
        Some("23505" | "23503" | "23514" | "23502") => Error::Integrity,
        _ => err.into(),
    }
}

pub(super) async fn scoped(
    conn: &mut PgConnection,
    wid: Uuid,
) -> Result<Transaction<'_, Postgres>> {
    let mut tx = conn.begin().await?;
    let value = wid.to_string();
    let bound: String = sqlx::query_scalar(
        "SELECT set_config('app.wid',$1,true),set_config('transaction_timeout','300s',true)",
    )
    .bind(&value)
    .fetch_one(&mut *tx)
    .await?;
    if bound != value {
        return Err(Error::Database);
    }
    Ok(tx)
}

impl Destination {
    // Caller owns the transaction and commits the reservation only with
    // the first chunk, or with verified completion for an empty plan.
    pub async fn start(
        tx: &mut PgConnection,
        wid: Uuid,
        snapshot: &[u8],
        version: &str,
    ) -> Result<Self> {
        let batch = sqlx::query_scalar("SELECT control.start_batch($1,$2)")
            .bind(snapshot)
            .bind(version)
            .fetch_one(&mut *tx)
            .await
            .map_err(
                |e| match e.as_database_error().and_then(|e| e.code()).as_deref() {
                    Some("23505") => Error::BatchConflict,
                    Some("P7002") => Error::AlreadySealed,
                    Some("P7003") => Error::NewDatabaseRequired,
                    _ => e.into(),
                },
            )?;
        let dst = Self { wid, batch };
        dst.bind(tx).await?;
        Ok(dst)
    }

    pub async fn transaction<'a>(
        &self,
        conn: &'a mut PgConnection,
    ) -> Result<Transaction<'a, Postgres>> {
        let mut tx = scoped(conn, self.wid).await?;
        self.bind(&mut tx).await?;
        Ok(tx)
    }
    pub(super) async fn bind(&self, tx: &mut PgConnection) -> Result<()> {
        sqlx::query("SELECT control.bind_batch($1)")
            .bind(self.batch)
            .execute(tx)
            .await?;
        Ok(())
    }

    pub async fn order(
        conn: &mut PgConnection,
        names: Vec<String>,
        rebuildable: &BTreeSet<String>,
    ) -> Result<Vec<order::Group>> {
        let mut tx = conn.begin().await?;
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL transaction_timeout='300s'")
            .execute(&mut *tx)
            .await?;
        if !rebuildable.is_empty() {
            let list: Vec<String> = rebuildable.iter().cloned().collect();
            let referenced: bool = sqlx::query_scalar(
                "WITH targets AS (SELECT name::regclass AS id FROM unnest($1::text[]) AS t(name))
                 SELECT EXISTS(
                     SELECT FROM pg_constraint f
                     JOIN targets p ON f.confrelid = p.id
                     WHERE f.contype = 'f'
                       AND f.conrelid NOT IN (SELECT id FROM targets)
                 )",
            )
            .bind(&list)
            .fetch_one(&mut *tx)
            .await?;
            if referenced {
                return Err(Error::Mapping);
            }
        }
        let edges = sqlx::query_as(
            "WITH targets AS (SELECT name,name::regclass AS id FROM unnest($1::text[]) AS t(name))
             SELECT a.name,b.name,f.condeferrable FROM pg_constraint f
             JOIN targets a ON f.conrelid=a.id JOIN targets b ON f.confrelid=b.id
             WHERE f.contype='f'",
        )
        .bind(&names)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        order::groups(&names, &edges)
    }

    // Each expected key was verified exactly once. Equal cardinalities rule
    // out leftovers from a different plan that reused the same version.
    pub async fn check_inventory(
        &self,
        conn: &mut PgConnection,
        chunks: i64,
        watermarks: i64,
    ) -> Result<()> {
        let mut tx = self.transaction(conn).await?;
        let counts: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM control.import_chunk WHERE wid=$1 AND batch_id=$2),
                    (SELECT count(*) FROM control.import_watermark WHERE wid=$1 AND batch_id=$2)",
        )
        .bind(self.wid)
        .bind(self.batch)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        if counts != (chunks, watermarks) {
            return Err(Error::Integrity);
        }
        Ok(())
    }

    pub async fn ensure_bot_inboxes(&self, tx: &mut PgConnection) -> Result<()> {
        sqlx::query(
            "INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id)
             SELECT b.wid,b.id,b.owner_user_id,b.workspace_id
             FROM app.bots b
             WHERE b.wid=$1
               AND NOT EXISTS (
                   SELECT 1 FROM app.inbox i WHERE i.wid=b.wid AND i.bot_id=b.id
               )
             ON CONFLICT(wid,bot_id) DO NOTHING",
        )
        .bind(self.wid)
        .execute(&mut *tx)
        .await
        .map_err(write_error)?;
        Ok(())
    }

    pub async fn finish(
        &self,
        conn: &mut PgConnection,
        mut cut: Option<&mut commands::Cut<'_, '_>>,
        report: &Report,
    ) -> Result<()> {
        if let Some(c) = cut.as_deref_mut() {
            c.pin_for_seal()?;
        }
        // finish_batch checks scope, cut and batch, and treats a matching
        // sealed row as its receipt. bind_batch alone requires loading.
        let mut tx = scoped(conn, self.wid).await?;
        if let Some(c) = cut {
            c.before_seal(&mut tx, report).await?;
        }
        sqlx::query("SELECT control.finish_batch($1)")
            .bind(self.batch)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn checkpoint(
        &self,
        tx: &mut PgConnection,
        source: &str,
        number: i64,
        page: &Page,
    ) -> Result<Option<Vec<u8>>> {
        let old = sqlx::query_as::<_, (i64, Vec<u8>, Vec<u8>)>(
            "SELECT rows,source_hash,target_hash FROM control.import_chunk
             WHERE wid=$1 AND batch_id=$2 AND source=$3 AND chunk=$4",
        )
        .bind(self.wid)
        .bind(self.batch)
        .bind(source)
        .bind(number)
        .fetch_optional(tx)
        .await?;
        match old {
            Some((n, src, hash)) if n == page.rows.len() as i64 && src == page.hash => {
                Ok(Some(hash))
            }
            Some(_) => Err(Error::Integrity),
            None => Ok(None),
        }
    }
}

/// The final pass runs under the importer in the seal transaction. The
/// frozen roster excludes both local workspaces, unlike control.identity.
/// Do not apply these constraints to a running gateway or replay a live DB.
pub(super) async fn verify_frozen_sessions(
    tx: &mut PgConnection,
    edge: Uuid,
    primary: Uuid,
    frozen: &[Uuid],
    expected: [u8; 32],
) -> Result<()> {
    use crate::mapping::identity::directory::{FrozenSession, SessionSet};
    use futures_util::TryStreamExt;
    let mut sessions = SessionSet::new();
    let counts = sqlx::query_as(
        "SELECT (SELECT count(*) FROM control.route WHERE wid=$1 AND kind='session'),
                (SELECT count(*) FROM control.legacy_session WHERE wid=$1)",
    )
    .bind(edge)
    .fetch_one(&mut *tx)
    .await?;
    let mut rows=sqlx::query_as::<_,FrozenSession>(
        "SELECT r.digest,r.target_wid::text,l.issuer,l.subject,l.session_id,r.route_version,r.session_version
         FROM control.route r JOIN control.legacy_session l USING(wid,kind,digest)
         JOIN control.identity i ON (i.wid,i.issuer,i.subject,i.target_wid)=(r.wid,l.issuer,l.subject,r.target_wid)
         WHERE r.wid=$1 AND r.kind='session' AND l.imported AND r.target='N'
           AND r.target_wid NOT IN ($1,$2) AND r.target_wid=ANY($3::uuid[])
           AND r.route_version=i.version AND r.expires_at>i.verified_at
           AND r.revoked_at IS NULL AND i.revoked_at IS NULL
         ORDER BY r.digest")
        .bind(edge).bind(primary).bind(frozen).fetch(tx);
    while let Some(row) = rows.try_next().await? {
        sessions.push(row)?;
    }
    if sessions.finish(counts)? != expected {
        return Err(Error::Integrity);
    }
    Ok(())
}

pub(super) struct Table {
    pub inputs: Vec<usize>,
    pub high: i64,
    total: i64,
    max: Option<i64>,
    pk: Vec<String>,
    stage: String,
    created: bool,
}

impl Table {
    pub fn new(index: usize) -> Self {
        Self {
            inputs: Vec::new(),
            high: 0,
            total: 0,
            max: None,
            pk: Vec::new(),
            stage: format!("pg_temp.load_page_{index}"),
            created: false,
        }
    }

    pub async fn prepare(&mut self, tx: &mut PgConnection, m: &Mapping) -> Result<()> {
        let table = m.table()?;
        let keys: Vec<String> = sqlx::query_scalar(
            "SELECT a.attname::text FROM pg_constraint p
             JOIN pg_attribute a ON a.attrelid=p.conrelid AND a.attnum=ANY(p.conkey)
             WHERE p.contype='p' AND p.conrelid=$1::text::regclass",
        )
        .bind(&table)
        .fetch_all(&mut *tx)
        .await?;
        if !keys.iter().any(|k| k == "wid")
            || keys
                .iter()
                .any(|k| k != "wid" && !m.columns.iter().any(|c| c.target == k))
        {
            return Err(Error::Mapping);
        }
        for &name in m.defaults {
            let valid: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM pg_attribute WHERE attrelid=$1::text::regclass
                AND attname=$2 AND atthasdef AND NOT attisdropped)",
            )
            .bind(&table)
            .bind(name)
            .fetch_one(&mut *tx)
            .await?;
            if !valid {
                return Err(Error::Mapping);
            }
        }
        self.pk = keys.into_iter().filter(|k| k != "wid").collect();
        Ok(())
    }

    // COPY cannot target a FORCE RLS table. Keep a single relation per
    // destination across all contributions, commits and the readback pass.
    async fn stage(
        &mut self,
        tx: &mut PgConnection,
        m: &Mapping,
        page: &Page,
        keys_only: bool,
    ) -> Result<String> {
        let stage = &self.stage;
        if !self.created {
            sqlx::query(&format!(
                "CREATE TEMP TABLE {stage} AS SELECT 0::bigint AS __pos,t.* FROM {} t WITH NO DATA",
                m.table()?
            ))
            .execute(&mut *tx)
            .await?;
            self.created = true;
        }
        let fields: Vec<_> = m
            .columns
            .iter()
            .enumerate()
            .filter(|(_, c)| !keys_only || self.pk.iter().any(|k| k == c.target))
            .collect();
        let columns = fields
            .iter()
            .map(|(_, c)| quote(c.target))
            .collect::<Vec<_>>()
            .join(",");
        let mut copy = tx
            .copy_in_raw(&format!("COPY {stage} (__pos,{columns}) FROM STDIN"))
            .await?;
        let mut line = String::new();
        for (i, row) in page.rows.iter().enumerate() {
            line.clear();
            write!(line, "{i}").map_err(|_| Error::Invalid)?;
            for (j, _) in &fields {
                line.push('\t');
                encode(&row[*j], &mut line)?;
            }
            line.push('\n');
            copy.send(line.as_bytes()).await?;
        }
        if copy.finish().await? != page.rows.len() as u64 {
            return Err(Error::Integrity);
        }
        Ok(columns)
    }

    async fn clear(&self, tx: &mut PgConnection) -> Result<()> {
        sqlx::query(&format!("TRUNCATE {}", self.stage))
            .execute(tx)
            .await?;
        Ok(())
    }

    pub async fn load(
        &mut self,
        tx: &mut PgConnection,
        dst: &Destination,
        input: &Input<'_>,
        number: i64,
        page: &Page,
    ) -> Result<u64> {
        let m = input.mapping;
        let seq = m.sequence_source().map(|name| m.index(name)).transpose()?;
        for row in &page.rows {
            for (c, v) in m.columns.iter().zip(row) {
                if self.pk.iter().any(|k| k == c.target) {
                    source::check_key(v)?;
                }
            }
            if let Some(i) = seq {
                let Value::Integer(n) = row[i] else {
                    return Err(Error::Invalid);
                };
                self.max = Some(self.max.map_or(n, |old| old.max(n)));
            }
        }
        let size = page.rows.len() as i64;
        self.total += size;
        let hash = expected_hash(tx, m, page).await?;
        if let Some(old) = dst.checkpoint(tx, &input.key, number, page).await? {
            if old != hash {
                return Err(Error::Integrity);
            }
            return Ok(0);
        }
        let columns = self.stage(tx, m, page, false).await?;
        let count = sqlx::query(&format!(
            "INSERT INTO {}(wid,{columns})
             SELECT $1,{columns} FROM {} ORDER BY __pos",
            m.table()?,
            self.stage
        ))
        .bind(dst.wid)
        .execute(&mut *tx)
        .await
        .map_err(write_error)?
        .rows_affected();
        if count != size as u64 {
            return Err(Error::Integrity);
        }
        sqlx::query("INSERT INTO control.import_chunk(wid,batch_id,source,chunk,rows,source_hash,target_hash)
            VALUES($1,$2,$3,$4,$5,$6,$7)")
            .bind(dst.wid).bind(dst.batch).bind(&input.key).bind(number).bind(size)
            .bind(&page.hash).bind(hash).execute(&mut *tx).await?;
        self.clear(tx).await?;
        Ok(count)
    }

    pub async fn check(
        &mut self,
        tx: &mut PgConnection,
        dst: &Destination,
        input: &Input<'_>,
        number: i64,
        page: &Page,
    ) -> Result<()> {
        let m = input.mapping;
        let hash = dst
            .checkpoint(tx, &input.key, number, page)
            .await?
            .ok_or(Error::Integrity)?;
        let (from, and_keys) = if self.pk.is_empty() {
            if page.rows.len() != 1 {
                return Err(Error::Integrity);
            }
            (String::from("(SELECT 0 AS __pos)"), String::new())
        } else {
            let _ = self.stage(tx, m, page, true).await?;
            let pred = self
                .pk
                .iter()
                .map(|k| {
                    let q = quote(k);
                    format!("AND t.{q}=p.{q}")
                })
                .collect::<Vec<_>>()
                .join(" ");
            (self.stage.clone(), pred)
        };
        let inner = m
            .columns
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let column = format!("t.{}", quote(c.target));
                let expr = if c.kind == Kind::Jsonb {
                    canonical_jsonb(&column)
                } else {
                    column
                };
                format!("{expr} AS c{i}")
            })
            .collect::<Vec<_>>()
            .join(",");
        let outer = (0..m.columns.len())
            .map(|i| format!("r.c{i}"))
            .collect::<Vec<_>>()
            .join(",");
        // Use a LATERAL LIMIT 1 probe per staged PK so PostgreSQL always
        // executes indexed point lookups against the primary key instead of
        // choosing a Hash Join + full-table scan before ANALYZE runs.
        // 1036 hashes are PG-only. Verify them on every page (also on
        // resume) without changing legacy column lists or chunk digests.
        let hash_check = match m.target {
            "app.message" => {
                "AND t.content_hash=encode(sha256(convert_to(t.content,'UTF8')),'hex')"
            }
            "app.conversation_episodes" => {
                r"AND t.content_hash=encode(sha256(convert_to(
                concat_ws(E'\n',t.title,t.summary,t.open_items,t.refs_json,t.detail_json),'UTF8')),'hex')"
            }
            _ => "",
        };
        let rows = sqlx::query(&format!(
            "SELECT {outer} FROM {from} p
             JOIN LATERAL (SELECT {inner} FROM {} t WHERE t.wid=$1 {and_keys} {hash_check} LIMIT 1) r ON true
             ORDER BY p.__pos",
            m.table()?
        ))
        .bind(dst.wid)
        .fetch_all(&mut *tx)
        .await?;
        if rows.len() != page.rows.len() {
            return Err(Error::Integrity);
        }
        let mut actual = Context::new(&SHA256);
        for row in rows {
            let cells = m
                .columns
                .iter()
                .enumerate()
                .map(|(i, c)| read(&row, i, c.kind))
                .collect::<Result<Vec<_>>>()?;
            hash_row(&mut actual, &cells);
        }
        if hash != actual.finish().as_ref() {
            return Err(Error::Integrity);
        }
        if !self.pk.is_empty() {
            self.clear(tx).await?;
        }
        Ok(())
    }

    pub async fn verify(
        &self,
        tx: &mut PgConnection,
        dst: &Destination,
        m: &Mapping,
        verified: i64,
        backfill_bot_inboxes: bool,
    ) -> Result<()> {
        if verified != self.total {
            return Err(Error::Integrity);
        }
        let table = m.table()?;
        let max = if let Some(seq) = m.sequence_target()? {
            format!("coalesce(max({}),0)", quote(seq))
        } else {
            "0::bigint".into()
        };
        let pair: (i64, i64) =
            sqlx::query_as(&format!("SELECT count(*),{max} FROM {table} WHERE wid=$1"))
                .bind(dst.wid)
                .fetch_one(&mut *tx)
                .await?;
        if table == INBOX_TABLE && backfill_bot_inboxes {
            let (bots, defaults): (i64, i64) = sqlx::query_as(
                "SELECT (SELECT count(*) FROM app.bots WHERE wid=$1),
                        (SELECT count(*) FROM app.inbox i
                         JOIN app.bots b ON (b.wid,b.id)=(i.wid,i.bot_id)
                         WHERE i.wid=$1
                           AND i.owner_id=b.owner_user_id
                           AND i.workspace_id=b.workspace_id
                           AND i.active_task_id IS NULL
                           AND i.read_seq=0
                           AND i.next_seq=1)",
            )
            .bind(dst.wid)
            .fetch_one(&mut *tx)
            .await?;
            let added = bots.checked_sub(self.total).ok_or(Error::Integrity)?;
            if pair != (bots, self.max.unwrap_or(0)) || defaults < added {
                return Err(Error::Integrity);
            }
        } else if pair != (self.total, self.max.unwrap_or(0)) {
            return Err(Error::Integrity);
        }
        // The old schema has no receipt columns to hash. Only an app gets
        // a new local UUID. A historical input must never acquire one.
        let channel_check = match m.target {
            "app.personal_feishu_apps" => Some(
                "SELECT count(DISTINCT receiver_instance)=count(*) AND
                   count(*) FILTER(WHERE receiver_instance='00000000-0000-0000-0000-000000000000')=0
                 FROM app.personal_feishu_apps WHERE wid=$1",
            ),
            "app.personal_feishu_messages" => Some(
                "SELECT NOT EXISTS(SELECT FROM app.personal_feishu_messages WHERE wid=$1
                  AND (receiver_instance IS NOT NULL OR input_message_id IS NOT NULL
                       OR shared_receiver_pin IS NOT NULL OR client_id IS NOT NULL))",
            ),
            "app.personal_wecom_task_origins" => Some(
                "SELECT NOT EXISTS(SELECT FROM app.personal_wecom_task_origins WHERE wid=$1
                  AND (input_message_id IS NOT NULL OR input_client_id IS NOT NULL))",
            ),
            _ => None,
        };
        if let Some(check) = channel_check
            && !sqlx::query_scalar::<_, bool>(check)
                .bind(dst.wid)
                .fetch_one(&mut *tx)
                .await?
        {
            return Err(Error::Integrity);
        }
        if m.target == "control.legacy_session" {
            // The source carries no origin flag. Verify the actual default
            // produced by the target and its exact frozen destination.
            let valid: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM control.legacy_session l
                 JOIN control.route r USING (wid,kind,digest)
                 JOIN control.identity i ON i.wid=l.wid AND i.issuer=l.issuer
                     AND i.subject=l.subject AND i.target_wid=r.target_wid
                 WHERE l.wid=$1 AND l.imported AND l.kind='session' AND r.target='N'
                   AND r.target_wid<>l.wid AND octet_length(l.digest)=32
                   AND r.route_version=i.version AND r.session_version>=1
                   AND NOT EXISTS (SELECT FROM control.identity_provider p
                        JOIN control.external_identities e ON e.wid=p.wid AND e.id=p.external_identity_id
                        WHERE p.wid=l.wid AND p.id=1 AND e.issuer=l.issuer AND e.subject=l.subject)",
            )
            .bind(dst.wid)
            .fetch_one(&mut *tx)
            .await?;
            let routes: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM control.route WHERE wid=$1 AND kind='session'",
            )
            .bind(dst.wid)
            .fetch_one(&mut *tx)
            .await?;
            if valid != self.total || routes != self.total {
                return Err(Error::Integrity);
            }
        }
        if table == BOTS_TABLE && backfill_bot_inboxes {
            let missing_inbox: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                    SELECT FROM app.bots b WHERE b.wid=$1
                      AND NOT EXISTS(SELECT FROM app.inbox i WHERE i.wid=b.wid AND i.bot_id=b.id)
                )",
            )
            .bind(dst.wid)
            .fetch_one(&mut *tx)
            .await?;
            if missing_inbox {
                return Err(Error::Integrity);
            }
        }
        // Also audit pre-existing rows and NOT VALID foreign keys. Any
        // nullable component exempts a MATCH SIMPLE reference.
        let checks:Vec<String>=sqlx::query_scalar("SELECT format(
            'SELECT EXISTS(SELECT FROM %s a WHERE a.wid=$1 AND %s AND NOT EXISTS(SELECT FROM %s b WHERE %s))',
            fk.conrelid::regclass,string_agg(format('a.%I IS NOT NULL',a.attname),' AND '),fk.confrelid::regclass,
            string_agg(format('a.%I=b.%I',a.attname,b.attname),' AND '))
            FROM pg_constraint fk CROSS JOIN LATERAL unnest(fk.conkey,fk.confkey) k(src,dst)
            JOIN pg_attribute a ON a.attrelid=fk.conrelid AND a.attnum=k.src
            JOIN pg_attribute b ON b.attrelid=fk.confrelid AND b.attnum=k.dst
            WHERE fk.contype='f' AND fk.conrelid=$1::text::regclass AND fk.confrelid<>'control.workspace'::regclass
            GROUP BY fk.oid")
            .bind(&table).fetch_all(&mut *tx).await?;
        for sql in checks {
            if sqlx::query_scalar::<_, bool>(&sql)
                .bind(dst.wid)
                .fetch_one(&mut *tx)
                .await?
            {
                return Err(Error::Integrity);
            }
        }
        if let Some(column) = m.sequence_target()? {
            let next = self.high.max(0).checked_add(1).ok_or(Error::Invalid)?;
            sqlx::query("INSERT INTO control.import_watermark(wid,batch_id,source,max_seq,next_seq,seq_column)
                VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING")
                .bind(dst.wid).bind(dst.batch).bind(&table).bind(pair.1).bind(next).bind(column).execute(&mut *tx).await?;
            let water:(i64,i64,String)=sqlx::query_as("SELECT max_seq,next_seq,seq_column FROM control.import_watermark WHERE wid=$1 AND batch_id=$2 AND source=$3")
                .bind(dst.wid).bind(dst.batch).bind(&table).fetch_one(&mut *tx).await?;
            if (water.0, water.1) != (pair.1, next) || water.2 != column {
                return Err(Error::Integrity);
            }
        }
        Ok(())
    }
}

// Both projections use PostgreSQL's recursive object ordering and last-key
// wins semantics. Arrays keep their order and decimals never pass through f64.
// The expression is a quoted column or a fixed alias, never JSON input.
fn canonical_jsonb(expression: &str) -> String {
    format!("({expression})::jsonb::text")
}

async fn expected_hash(tx: &mut PgConnection, m: &Mapping, page: &Page) -> Result<Vec<u8>> {
    let mut expected = Context::new(&SHA256);
    // Normalize one column per batch so invalid PG numerics and Unicode
    // escapes can be attributed without logging values or database details.
    let mut json = Vec::new();
    for (i, c) in m
        .columns
        .iter()
        .enumerate()
        .filter(|(_, c)| c.kind == Kind::Jsonb)
    {
        let values: Vec<_> = page
            .rows
            .iter()
            .map(|row| match &row[i] {
                Value::Text(s) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        let canonical = sqlx::query_scalar::<_, Option<String>>(&format!(
            "SELECT {} FROM unnest($1::text[]) WITH ORDINALITY AS j(v,i) ORDER BY i",
            canonical_jsonb("v"),
        ))
        .bind(values)
        .fetch_all(&mut *tx)
        .await
        .map_err(|err| {
            match err.as_database_error().and_then(|e| e.code()).as_deref() {
                Some("22P05" | "22P02" | "22003") => m.invalid_source(c),
                _ => err.into(),
            }
        })?;
        json.push((i, canonical.into_iter()));
    }
    for row in &page.rows {
        if json.is_empty() {
            hash_row(&mut expected, row);
            continue;
        }
        let mut cells = row.clone();
        for (i, canonical) in &mut json {
            cells[*i] = canonical
                .next()
                .ok_or(Error::Integrity)?
                .map_or(Value::Null, Value::Text);
        }
        hash_row(&mut expected, &cells);
    }
    Ok(expected.finish().as_ref().to_vec())
}

pub(super) fn read(row: &PgRow, i: usize, kind: Kind) -> Result<Value> {
    let cell = match kind {
        Kind::Text
        | Kind::Ciphertext
        | Kind::OptionalCiphertext
        | Kind::OffloadableCiphertext { .. }
        | Kind::Jsonb => row.try_get::<Option<String>, _>(i)?.map(Value::Text),
        Kind::Uuid => row
            .try_get::<Option<Uuid>, _>(i)?
            .map(|v| Value::Text(v.to_string())),
        Kind::TextArray => row
            .try_get::<Option<Vec<String>>, _>(i)?
            .map(|v| source::array_text(&v))
            .transpose()?
            .map(Value::Text),
        Kind::Timestamptz => row
            .try_get::<Option<time::OffsetDateTime>, _>(i)?
            .map(source::timestamp)
            .transpose()?
            .map(Value::Text),
        Kind::Int4 => row
            .try_get::<Option<i32>, _>(i)?
            .map(|v| Value::Integer(i64::from(v))),
        Kind::Integer | Kind::InternalI64 => row.try_get::<Option<i64>, _>(i)?.map(Value::Integer),
        Kind::Boolean => row
            .try_get::<Option<bool>, _>(i)?
            .map(|v| Value::Integer(v.into())),
        Kind::Bytes => row.try_get::<Option<Vec<u8>>, _>(i)?.map(Value::Blob),
        Kind::Real => row.try_get::<Option<f64>, _>(i)?.map(Value::Real),
    };
    Ok(cell.unwrap_or(Value::Null))
}

fn encode(value: &Value, out: &mut String) -> Result<()> {
    match value {
        Value::Null => out.push_str(r"\N"),
        Value::Integer(n) => out.push_str(&n.to_string()),
        Value::Real(n) => out.push_str(&n.to_string()),
        Value::Text(s) => {
            for c in s.chars() {
                match c {
                    '\\' => out.push_str(r"\\"),
                    '\t' => out.push_str(r"\t"),
                    '\n' => out.push_str(r"\n"),
                    '\r' => out.push_str(r"\r"),
                    _ => out.push(c),
                }
            }
        }
        Value::Blob(b) => {
            out.push_str(r"\\x");
            for byte in b {
                write!(out, "{byte:02x}").map_err(|_| Error::Invalid)?;
            }
        }
    }
    Ok(())
}
