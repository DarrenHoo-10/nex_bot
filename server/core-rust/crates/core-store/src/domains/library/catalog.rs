use super::*;
use core_domain::domains::library::shelf::page_index;

impl PgWrite {
    /// Runtime writers only. Imported pages are checked after cutover.
    pub async fn library_cache_pages(&mut self, book: &Book, pages: &[Page]) -> Result<()> {
        self.cache_pages(book, pages).await.map(|_| ())
    }
    pub(super) async fn cache_pages(&mut self, book: &Book, pages: &[Page]) -> Result<i64> {
        let mut written = 0;
        for batch in pages.chunks(128) {
            let data = batch
                .iter()
                .map(|p| json!({"id":p.id,"v":p.version,"m":page_index(book,p)}))
                .collect::<Vec<_>>();
            written+=sqlx::query("INSERT INTO app.library_page_catalog(wid,document_id,book_id,scope,version,meta)
             SELECT $1,id,$2,$3,v,m FROM jsonb_to_recordset($4) AS h(id text,v bigint,m jsonb)
             ON CONFLICT(wid,document_id) DO UPDATE SET book_id=$2,scope=$3,version=excluded.version,meta=excluded.meta
             WHERE (library_page_catalog.book_id,library_page_catalog.scope,library_page_catalog.version,library_page_catalog.meta)
                IS DISTINCT FROM (excluded.book_id,excluded.scope,excluded.version,excluded.meta)")
                .bind(self.context().wid()).bind(&book.id).bind(&book.scope).bind(json!(data))
                .execute(self.connection()).await.map_err(db_error)?.rows_affected() as i64;
        }
        Ok(written)
    }
    pub async fn library_protected(
        &mut self,
        mem: &dyn MemoryWrite<Self>,
        p: &Page,
    ) -> Result<Page> {
        let mut current = p.clone();
        let version = p
            .matter
            .as_ref()
            .map_or(0, |m| shelf::number(&m["auto_version"]));
        let base = if version > 0 && p.version > version {
            mem.automatic_body(self, &p.id, version).await?
        } else {
            None
        };
        matters::protect(&mut current, base.as_deref())?;
        Ok(current)
    }
}
impl<M: Send> PgTx<M> {
    pub async fn library_catalog(
        &mut self,
        reader: &dyn Sources<Self>,
        cipher: &WorkspaceCipher,
    ) -> Result<Inventory> {
        let input = reader.catalog(self).await?;
        if input.documents.iter().any(|d| !d.page.content.is_empty()) {
            return Err(CoreError::Invalid);
        }
        let mut inv = self.library_inventory(input, cipher).await?;
        let wid = self.context().wid();
        let mut positions = Vec::new();
        for (bi, b) in inv.books.iter().enumerate() {
            for (pi, p) in b.pages.iter().enumerate() {
                if p.catalog.is_none() {
                    positions.push((bi, pi))
                }
            }
        }
        let mut withdrawn = Vec::new();
        for batch in positions.chunks(256) {
            let ids = batch
                .iter()
                .map(|&(bi, pi)| &inv.books[bi].pages[pi].id)
                .collect::<Vec<_>>();
            let rows = sqlx::query_as::<_, (String, String, String, i64, Value)>(
                "SELECT document_id,book_id,scope,version,meta FROM app.library_page_catalog
                 WHERE wid=$1 AND document_id=ANY($2) LIMIT 256",
            )
            .bind(wid)
            .bind(ids)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            let mut map = rows
                .into_iter()
                .map(|(id, b, s, v, m)| (id, (b, s, v, m)))
                .collect::<HashMap<_, _>>();
            let mut missing = Vec::new();
            for &(bi, pi) in batch {
                let b = &mut inv.books[bi];
                let p = &mut b.pages[pi];
                let index = map
                    .remove(&p.id)
                    .filter(|(book, scope, version, _)| {
                        *book == b.id && *scope == b.scope && *version == p.version
                    })
                    .and_then(|(_, _, _, raw)| serde_json::from_value::<PageIndex>(raw).ok())
                    .filter(|index| b.legacy || index.chapters.len() == 1);
                if let Some(index) = index {
                    p.catalog = Some(Box::new(index));
                } else {
                    missing.push((bi, pi));
                }
            }
            // Use the same authorized read snapshot. Discard bodies immediately
            // and leave persistent projection repair to the indexing worker.
            for group in missing.chunks(32) {
                let ids = group
                    .iter()
                    .map(|&(bi, pi)| inv.books[bi].pages[pi].id.clone())
                    .collect::<Vec<_>>();
                let mut docs = reader
                    .pages(self, &ids)
                    .await?
                    .into_iter()
                    .map(|d| (d.page.id.clone(), d))
                    .collect::<HashMap<_, _>>();
                for &(bi, pi) in group {
                    let b = &mut inv.books[bi];
                    let p = &b.pages[pi];
                    let Some(d) = docs.remove(&p.id).filter(|d| verify(b, p, d).is_ok()) else {
                        // A source withdrawn between header and body reads must
                        // disappear from the result, including its old title.
                        inv.source.hidden_books.insert(b.id.clone());
                        withdrawn.push((bi, pi));
                        continue;
                    };
                    b.pages[pi].content = d.page.content;
                    let index = page_index(b, &b.pages[pi]);
                    b.pages[pi].content = String::new();
                    b.pages[pi].catalog = Some(Box::new(index));
                }
            }
        }
        for (bi, pi) in withdrawn.into_iter().rev() {
            inv.books[bi].pages.remove(pi);
        }
        inv.books.retain(|b| !b.pages.is_empty());
        Ok(inv)
    }
    pub async fn library_load_pages(
        &mut self,
        reader: &dyn Sources<Self>,
        book: &mut Book,
        which: std::ops::Range<usize>,
    ) -> Result<()> {
        for start in which.clone().step_by(32) {
            let end = (start + 32).min(which.end);
            let ids = book.pages[start..end]
                .iter()
                .map(|p| p.id.clone())
                .collect::<Vec<_>>();
            let mut docs = reader
                .pages(self, &ids)
                .await?
                .into_iter()
                .map(|d| (d.page.id.clone(), d))
                .collect::<HashMap<_, _>>();
            for i in start..end {
                let p = &book.pages[i];
                let d = docs.remove(&p.id).ok_or_else(stale)?;
                verify(book, p, &d)?;
                book.pages[i].content = d.page.content;
                book.pages[i].catalog = None;
            }
        }
        Ok(())
    }
}
fn verify(b: &Book, p: &Page, d: &Document) -> Result<()> {
    if d.page.version != p.version
        || d.page.access_level != p.access_level
        || d.scope != b.scope
        || d.bot_id != b.bot_id
        || d.book_id.as_deref() != (!b.legacy).then_some(b.id.as_str())
    {
        return Err(stale());
    }
    Ok(())
}
