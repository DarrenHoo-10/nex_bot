use super::*;
use core_domain::legacy_digest::hash;
use uuid::Uuid;

pub struct Ticket {
    pub kind: String,
    pub id: String,
    pub token: Uuid,
}
pub struct StoredVector {
    pub id: String,
    pub chunk: i64,
    pub line: i64,
    pub digest: String,
    pub bytes: Vec<u8>,
}
impl<M: Send> PgTx<M> {
    pub async fn library_current(&mut self, t: &Ticket) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.library_work WHERE wid=$1 AND kind=$2 AND ref=$3 AND ticket=$4)")
            .bind(self.context().wid()).bind(&t.kind).bind(&t.id).bind(t.token).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn library_due(&mut self, now: i64) -> Result<Vec<Ticket>> {
        let rows=sqlx::query_as::<_,(String,String,Uuid)>("SELECT kind,ref,ticket FROM app.library_work WHERE wid=$1 AND due_at<=$2 ORDER BY due_at,kind,ref LIMIT 16").bind(self.context().wid()).bind(now).fetch_all(self.connection()).await.map_err(db_error)?;
        Ok(rows
            .into_iter()
            .map(|(kind, id, token)| Ticket { kind, id, token })
            .collect())
    }
    pub async fn library_vectors(
        &mut self,
        allowed: &[String],
        query: &Vector,
    ) -> Result<Vec<StoredVector>> {
        let mut out = vec![];
        let wid = self.context().wid();
        for ids in allowed.chunks(128) {
            let mut pos = None::<(String, i64, i64)>;
            loop {
                let rows=sqlx::query_as::<_,(String,i64,i64,String,Vec<u8>)>("SELECT * FROM (
                    SELECT document_id,chunk_index,line_index,line_hash,vector FROM app.document_chunk_vectors WHERE wid=$1 AND document_id=ANY($2) AND model=$3 AND dims=$4
                    UNION ALL SELECT document_id,-1,piece,content_hash,vector FROM app.matter_vectors WHERE wid=$1 AND document_id=ANY($2) AND model=$3 AND dims=$4
                    ) s WHERE ($5::text IS NULL OR (document_id,chunk_index,line_index)>($5,$6,$7)) ORDER BY document_id,chunk_index,line_index LIMIT 512")
                    .bind(wid).bind(ids).bind(&query.model).bind(query.values.len() as i64).bind(pos.as_ref().map(|p|&p.0)).bind(pos.as_ref().map(|p|p.1)).bind(pos.as_ref().map(|p|p.2)).fetch_all(self.connection()).await.map_err(db_error)?;
                let done = rows.len() < 512;
                for (id, chunk, line, digest, bytes) in rows {
                    pos = Some((id.clone(), chunk, line));
                    out.push(StoredVector {
                        id,
                        chunk,
                        line,
                        digest,
                        bytes,
                    })
                }
                if done {
                    break;
                }
            }
        }
        Ok(out)
    }
}
impl PgWrite {
    /// D27 can call this even before its migration has attached source triggers.
    pub async fn library_invalidate(&mut self, id: &str, deleted: bool) -> Result<()> {
        let wid = self.context().wid();
        for sql in [
            "DELETE FROM app.library_drafts d USING app.library_inputs i WHERE d.wid=$1 AND i.wid=$1 AND d.chapter_id=i.chapter_id AND i.source='document:'||$2",
            "DELETE FROM app.library_page_catalog WHERE wid=$1 AND document_id=$2",
            "DELETE FROM app.document_chunks WHERE wid=$1 AND document_id=$2",
            "DELETE FROM app.matter_vectors WHERE wid=$1 AND document_id=$2",
        ] {
            sqlx::query(sql)
                .bind(wid)
                .bind(id)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        }
        if deleted {
            sqlx::query("DELETE FROM app.kb_links WHERE wid=$1 AND (from_document_id=$2 OR to_document_id=$2)").bind(wid).bind(id).execute(self.connection()).await.map_err(db_error)?;
            sqlx::query("DELETE FROM app.library_work WHERE wid=$1 AND ref=$2 AND kind='document'")
                .bind(wid)
                .bind(id)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        } else {
            sqlx::query("INSERT INTO app.library_work(wid,kind,ref) VALUES($1,'document',$2) ON CONFLICT(wid,kind,ref) DO UPDATE SET ticket=excluded.ticket,due_at=0,failures=0").bind(wid).bind(id).execute(self.connection()).await.map_err(db_error)?;
            self.notify_on_commit("library.index")
        }
        Ok(())
    }
    pub async fn library_chunks(&mut self, page: &Page) -> Result<()> {
        let wid = self.context().wid();
        let data=chunks::chunks(&page.content).into_iter().enumerate().map(|(i,c)|json!({"i":i,"h":c.heading,"s":c.start,"e":c.end,"body":c.content,"digest":c.digest})).collect::<Vec<_>>();
        for batch in data.chunks(256) {
            sqlx::query("INSERT INTO app.document_chunks(wid,document_id,chunk_index,heading_path,start_line,end_line,content,content_hash,updated_at)
             SELECT $1,$2,i,h,s,e,body,digest,$3 FROM jsonb_to_recordset($4::jsonb) AS c(i bigint,h text,s bigint,e bigint,body text,digest text)
             ON CONFLICT(wid,document_id,chunk_index) DO UPDATE SET heading_path=excluded.heading_path,start_line=excluded.start_line,end_line=excluded.end_line,content=excluded.content,content_hash=excluded.content_hash,updated_at=excluded.updated_at WHERE document_chunks.content_hash<>excluded.content_hash")
             .bind(wid).bind(&page.id).bind(page.updated_at).bind(json!(batch)).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }
    pub async fn library_finish_index(
        &mut self,
        t: &Ticket,
        page: Option<&Page>,
        lines: &[work::Line],
        vectors: &[Vector],
        now: i64,
    ) -> Result<bool> {
        let wid = self.context().wid();
        let n = sqlx::query(
            "DELETE FROM app.library_work WHERE wid=$1 AND kind=$2 AND ref=$3 AND ticket=$4",
        )
        .bind(wid)
        .bind(&t.kind)
        .bind(&t.id)
        .bind(t.token)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if n == 0 {
            return Ok(false);
        }
        if let Some(p) = page {
            if p.id != t.id {
                return Err(CoreError::Invalid);
            }
            self.library_chunks(p).await?
        }
        if !vectors.is_empty() && vectors.len() != lines.len() {
            return Err(CoreError::Invalid);
        }
        for (line, v) in lines.iter().zip(vectors) {
            if !v.valid() {
                return Err(CoreError::Invalid);
            }
            let bytes = v
                .values
                .iter()
                .flat_map(|n| n.to_le_bytes())
                .collect::<Vec<_>>();
            let q=if line.chunk<0{
                sqlx::query("INSERT INTO app.matter_vectors(wid,document_id,piece,model,dims,vector,content_hash) VALUES($1,$2,$3,$4,$5,$6,$7)
                 ON CONFLICT(wid,document_id,piece,model) DO UPDATE SET dims=$5,vector=$6,content_hash=$7")
            }else{
                sqlx::query("INSERT INTO app.document_chunk_vectors(wid,document_id,line_index,model,dims,vector,line_hash,chunk_index,updated_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)
                 ON CONFLICT(wid,document_id,chunk_index,line_index,model) DO UPDATE SET dims=$5,vector=$6,line_hash=$7,updated_at=$9")
            }.bind(wid).bind(&t.id).bind(line.line).bind(&v.model).bind(v.values.len() as i64).bind(bytes).bind(hash(&line.text));
            let q = if line.chunk < 0 {
                q
            } else {
                q.bind(line.chunk).bind(now)
            };
            q.execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(true)
    }
    pub async fn library_retry(&mut self, t: &Ticket, now: i64) -> Result<()> {
        sqlx::query("UPDATE app.library_work SET failures=failures+1,due_at=$5+least(3600000,1000*(1::bigint<<least(12,failures)::int)) WHERE wid=$1 AND kind=$2 AND ref=$3 AND ticket=$4").bind(self.context().wid()).bind(&t.kind).bind(&t.id).bind(t.token).bind(now).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}
impl<M: Send> PgTx<M> {
    pub async fn library_ticket(&mut self, id: &str) -> Result<Option<Ticket>> {
        Ok(sqlx::query_scalar(
            "SELECT ticket FROM app.library_work WHERE wid=$1 AND ref=$2 AND kind='document'",
        )
        .bind(self.context().wid())
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .map(|token| Ticket {
            kind: "document".into(),
            id: id.into(),
            token,
        }))
    }
}
