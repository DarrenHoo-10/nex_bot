use super::*;
use ring::digest::{Context, SHA256};
use source::{Page, hash_row};
use sqlx::{Postgres, Row, Transaction, postgres::PgRow};
use std::fmt::Write;

type Tx = Transaction<'static, Postgres>;

pub(super) struct Destination<'a> {
    pub pool: &'a PgPool,
    pub wid: Uuid,
    pub batch: Uuid,
}

async fn scoped(pool: &PgPool, wid: Uuid) -> Result<Tx> {
    let mut tx = pool.begin().await?;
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

impl<'a> Destination<'a> {
    pub async fn begin(
        pool: &'a PgPool,
        wid: Uuid,
        snapshot: &[u8],
        version: &str,
    ) -> Result<Self> {
        let mut tx = scoped(pool, wid).await?;
        let batch = sqlx::query_scalar("SELECT control.start_batch($1,$2)")
            .bind(snapshot)
            .bind(version)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Self { pool, wid, batch })
    }
    async fn transaction(&self) -> Result<Tx> {
        let mut tx = scoped(self.pool, self.wid).await?;
        sqlx::query("SELECT control.bind_batch($1)")
            .bind(self.batch)
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }
    pub async fn seal(&self) -> Result<()> {
        let mut tx = scoped(self.pool, self.wid).await?;
        sqlx::query("SELECT control.finish_batch($1)")
            .bind(self.batch)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn chunk(&self, m: &Mapping, number: i64, page: &Page) -> Result<u64> {
        let mut tx = self.transaction().await?;
        let table = format!("app.{}", quote(m.target));
        let names = m
            .columns
            .iter()
            .map(|c| quote(c.target))
            .collect::<Vec<_>>();
        let columns = names.join(",");
        let keys = m
            .keys
            .iter()
            .map(|k| m.index(k).map(|i| names[i].clone()))
            .collect::<Result<Vec<_>>>()?
            .join(",");
        let size = page.rows.len() as i64;
        let old = sqlx::query_as::<_, (i64, Vec<u8>, Vec<u8>)>(
            "SELECT rows,source_hash,target_hash FROM control.import_chunk
             WHERE wid=$1 AND batch_id=$2 AND source=$3 AND chunk=$4",
        )
        .bind(self.wid)
        .bind(self.batch)
        .bind(m.source)
        .bind(number)
        .fetch_optional(&mut *tx)
        .await?;
        if old
            .as_ref()
            .is_some_and(|(n, src, _)| *n != size || *src != page.hash)
        {
            return Err(Error::Integrity);
        }
        // PostgreSQL COPY cannot write a FORCE RLS target. A private temporary
        // relation lives only for this transaction, including on cancellation.
        sqlx::query(&format!("CREATE TEMP TABLE load_page ON COMMIT DROP AS SELECT 0::bigint AS __pos,{columns} FROM {table} WITH NO DATA"))
            .execute(&mut *tx).await?;
        let mut copy = tx.copy_in_raw("COPY pg_temp.load_page FROM STDIN").await?;
        let mut expected = Context::new(&SHA256);
        for (i, row) in page.rows.iter().enumerate() {
            hash_row(&mut expected, row);
            let mut line = i.to_string();
            for cell in row {
                line.push('\t');
                encode(cell, &mut line)?;
            }
            line.push('\n');
            copy.send(line.as_bytes()).await?;
        }
        if copy.finish().await? != size as u64 {
            return Err(Error::Integrity);
        }
        let inserted = if old.is_some() {
            0
        } else {
            sqlx::query(&format!("INSERT INTO {table}(wid,{columns})
                SELECT $1,{columns} FROM pg_temp.load_page ORDER BY __pos ON CONFLICT(wid,{keys}) DO NOTHING"))
                .bind(self.wid).execute(&mut *tx).await?.rows_affected()
        };
        sqlx::query("SET CONSTRAINTS ALL IMMEDIATE")
            .execute(&mut *tx)
            .await?;
        let rows = sqlx::query(&format!(
            "SELECT {columns} FROM {table} t JOIN pg_temp.load_page p USING({keys})
             WHERE t.wid=$1 ORDER BY p.__pos",
            columns = names
                .iter()
                .map(|n| format!("t.{n}"))
                .collect::<Vec<_>>()
                .join(",")
        ))
        .bind(self.wid)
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
        let hash = actual.finish();
        if hash.as_ref() != expected.finish().as_ref()
            || old.as_ref().is_some_and(|(_, _, dst)| dst != hash.as_ref())
        {
            return Err(Error::Integrity);
        }
        if old.is_none() {
            sqlx::query("INSERT INTO control.import_chunk(wid,batch_id,source,chunk,rows,source_hash,target_hash)
                VALUES($1,$2,$3,$4,$5,$6,$7)")
                .bind(self.wid).bind(self.batch).bind(m.source).bind(number).bind(size)
                .bind(&page.hash).bind(hash.as_ref()).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(inserted)
    }

    pub async fn verify(&self, m: &Mapping, stats: (i64, i64, i64)) -> Result<()> {
        let mut tx = self.transaction().await?;
        let table = format!("app.{}", quote(m.target));
        let max = if let Some(seq) = m.sequence {
            format!(
                "coalesce(max({}),0)",
                quote(m.columns[m.index(seq)?].target)
            )
        } else {
            "0::bigint".into()
        };
        let pair: (i64, i64) =
            sqlx::query_as(&format!("SELECT count(*),{max} FROM {table} WHERE wid=$1"))
                .bind(self.wid)
                .fetch_one(&mut *tx)
                .await?;
        if pair != (stats.0, stats.1) {
            return Err(Error::Integrity);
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
            WHERE fk.contype='f' AND fk.conrelid=$1::text::regclass AND fk.confrelid::regclass::text<>'control.workspace'
            GROUP BY fk.oid")
            .bind(&table).fetch_all(&mut *tx).await?;
        for sql in checks {
            if sqlx::query_scalar::<_, bool>(&sql)
                .bind(self.wid)
                .fetch_one(&mut *tx)
                .await?
            {
                return Err(Error::Integrity);
            }
        }
        if m.sequence.is_some() {
            let next = stats.2.max(0).checked_add(1).ok_or(Error::Invalid)?;
            sqlx::query("INSERT INTO control.import_watermark VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING")
                .bind(self.wid).bind(self.batch).bind(m.source).bind(pair.1).bind(next).execute(&mut *tx).await?;
            let water:(i64,i64)=sqlx::query_as("SELECT max_seq,next_seq FROM control.import_watermark WHERE wid=$1 AND batch_id=$2 AND source=$3")
                .bind(self.wid).bind(self.batch).bind(m.source).fetch_one(&mut *tx).await?;
            if water != (pair.1, next) {
                return Err(Error::Integrity);
            }
        }
        tx.commit().await?;
        Ok(())
    }
}

fn read(row: &PgRow, i: usize, kind: Kind) -> Result<Value> {
    let cell = match kind {
        Kind::Text | Kind::Ciphertext => row.try_get::<Option<String>, _>(i)?.map(Value::Text),
        Kind::Integer => row.try_get::<Option<i64>, _>(i)?.map(Value::Integer),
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
