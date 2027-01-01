//! Only cache the header projection of a document row, never its body, grants,
//! visibility or a result of model IO. Each PgStore is scoped to one permit.
use super::*;
use tokio::sync::watch;

const MAX_PAGES: usize = 1024;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const BATCH: usize = 512;

#[derive(Default)]
struct Headers {
    pages: HashMap<String, Page>,
    stamps: serde_json::Map<String, Value>,
}
// Assemble only the small selection first. A hit does not need a second
// clone of every header just because some other documents are over budget.
#[derive(Default)]
struct Selection {
    pages: Vec<(usize, String)>,
    bytes: usize,
}
impl Selection {
    fn remember(&mut self, index: usize, page: &Page, stamp: String, bytes: usize) {
        if self.pages.len() >= MAX_PAGES
            || self.bytes.saturating_add(bytes) > MAX_BYTES
            || !page.content.is_empty()
            || page.catalog.is_some()
            || page.writer.is_some()
        {
            return;
        }
        self.bytes += bytes;
        self.pages.push((index, stamp));
    }
    fn publish(self, docs: &[Document], previous: &Headers) -> Option<Headers> {
        if self.pages.len() == previous.pages.len()
            && self.pages.iter().all(|(i, s)| {
                previous
                    .stamps
                    .get(&docs[*i].page.id)
                    .and_then(Value::as_str)
                    == Some(s.as_str())
            })
        {
            return None;
        }
        let mut next = Headers::default();
        for (i, stamp) in self.pages {
            let mut page = docs[i].page.clone();
            page.writer = None;
            next.stamps.insert(page.id.clone(), Value::String(stamp));
            next.pages.insert(page.id.clone(), page);
        }
        Some(next)
    }
}

pub(crate) struct CatalogCache {
    // Keep the two visibility scopes independent. A delayed reader may
    // publish older stamps, but can never cause a stale row to be used.
    slots: [watch::Sender<Arc<Headers>>; 2],
}
impl Default for CatalogCache {
    fn default() -> Self {
        Self {
            slots: std::array::from_fn(|_| watch::channel(Arc::default()).0),
        }
    }
}

type Row = (
    String,
    String,
    Option<Value>,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

pub(super) async fn load<M: Send>(
    tx: &mut PgTx<M>,
    owner: &str,
    device: bool,
    visibility: &str,
) -> Result<Vec<Document>> {
    let cache = tx.catalog.clone();
    let slot = &cache.slots[usize::from(device)];
    let previous = slot.borrow().clone();
    let mut next = Selection::default();
    let mut docs = Vec::new();
    let mut cursor = None::<i64>;
    let mut hits = 0usize;
    let before = tx.write_started.map(|start| start.elapsed().as_millis());
    let started = std::time::Instant::now();
    // Verify visibility, existence, version and tuple identity in the same
    // statement even under READ COMMITTED. A rename or revocation of an
    // author must be reflected independently of the page's own version.
    let sql = format!(
        r#"SELECT d.id, s.stamp,
      CASE WHEN ($4::jsonb ->> d.id) = s.stamp THEN NULL ELSE
        jsonb_build_object('id',d.id,'title',d.title,'slug',coalesce(d.page_slug,d.id),
          'summary',d.summary,'version',d.version,'access_level',d.access_level,'page_order',d.page_order,
          'created_at',d.created_at,'updated_at',d.updated_at,'legacy_seq',d.legacy_seq,
          'source',jsonb_strip_nulls(jsonb_build_object('origin',d.source_json::jsonb->>'origin',
            'generatedBy',d.source_json::jsonb->>'generatedBy','actor',d.source_json::jsonb->>'actor'))) END,
      d.book_id,d.scope,d.bot_id,b.name,writer.name
      FROM app.memory_documents d
      CROSS JOIN LATERAL (SELECT d.xmin::text || ':' || d.version::text || ':' || d.legacy_seq::text AS stamp) s
      LEFT JOIN app.bots b ON b.wid=d.wid AND b.id=d.bot_id AND b.owner_user_id=$1 AND b.status='active'
      LEFT JOIN app.tool_calls tc ON tc.wid=d.wid AND tc.id=d.source_json::jsonb->>'callId'
      LEFT JOIN app.bots writer ON writer.wid=d.wid AND writer.id=tc.bot_id AND writer.owner_user_id=$1 AND writer.status='active'
      WHERE {visibility}
        AND ($3::bigint IS NULL OR d.legacy_seq>$3)
        AND EXISTS(SELECT FROM app.memory_content c WHERE c.wid=d.wid AND c.document_id=d.id)
      ORDER BY d.legacy_seq LIMIT {BATCH}"#
    );
    let stamps = sqlx::types::Json(&previous.stamps);
    loop {
        let rows = sqlx::query_as::<_, Row>(&sql)
            .bind(owner).bind(false).bind(cursor).bind(&stamps)
            .fetch_all(tx.connection()).await.map_err(|e| {
                eprintln!("library.catalog failed write_before_ms={before:?} catalog_ms={} rows={} hits={hits}",started.elapsed().as_millis(),docs.len());
                db_error(e)
            })?;
        let done = rows.len() < BATCH;
        for (id, stamp, changed, book_id, scope, bot_id, bot_name, writer) in rows {
            let mut page = if let Some(json) = changed {
                serde_json::from_value::<Page>(json).map_err(|_| CoreError::Internal)?
            } else {
                hits += 1;
                previous.pages.get(&id).ok_or(CoreError::Internal)?.clone()
            };
            if page.id != id || cursor.is_some_and(|c| page.legacy_seq <= c) {
                return Err(CoreError::Internal);
            }
            cursor = Some(page.legacy_seq);
            // A write transaction may use committed headers but must never
            // publish its tentative edits, including on rollback.
            if before.is_none() {
                let bytes = page.title.len()
                    + page.summary.len()
                    + page.slug.len()
                    + page.access_level.len()
                    + page.source.to_string().len()
                    + 3 * id.len()
                    + stamp.len()
                    + std::mem::size_of::<Page>();
                next.remember(docs.len(), &page, stamp, bytes);
            }
            page.writer = writer;
            docs.push(Document {
                book_id,
                scope,
                bot_id,
                bot_name,
                page,
            });
        }
        if done {
            break;
        }
    }
    if before.is_none()
        && let Some(next) = next.publish(&docs, &previous)
    {
        slot.send_replace(Arc::new(next));
    }
    if started.elapsed().as_millis() >= 100 {
        eprintln!(
            "library.catalog slow write_before_ms={before:?} catalog_ms={} rows={} hits={hits}",
            started.elapsed().as_millis(),
            docs.len()
        );
    }
    Ok(docs)
}
