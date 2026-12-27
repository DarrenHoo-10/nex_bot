//! D26's ports share D27's owner gate, live-source predicates and ranking.
//! Never authorize a second lookup with an earlier catalog or an index hit.
use super::*;

macro_rules! library_sources {
    ($tx:ty, $snapshot:ident) => {
        impl Sources<$tx> for LibraryBridge {
            fn catalog<'a>(&'a self, tx: &'a mut $tx) -> Reply<'a, Snapshot> {
                Box::pin(async move { Ok(LibraryBridge::catalog(self, tx).await?.source) })
            }
            fn note_index_input<'a>(
                &'a self,
                tx: &'a mut $tx,
                id: &'a str,
            ) -> Reply<'a, Option<NoteIndexInput>> {
                Box::pin(LibraryBridge::note_index_input(self, tx, id))
            }
            fn pages<'a>(&'a self, tx: &'a mut $tx, ids: &'a [String]) -> Reply<'a, Vec<Document>> {
                Box::pin(LibraryBridge::pages(self, tx, ids))
            }
            fn lexical_pages<'a>(
                &'a self,
                tx: &'a mut $tx,
                query: &'a str,
                allowed: &'a [String],
            ) -> Reply<'a, Vec<String>> {
                Box::pin(self.ranked_pages(tx, query, allowed))
            }
            fn page_vectors<'a>(
                &'a self,
                tx: &'a mut $tx,
                ids: &'a [String],
                query: &'a lib::Vector,
            ) -> Reply<'a, Vec<PageVector>> {
                Box::pin(LibraryBridge::page_vectors(self, tx, ids, query))
            }
            fn snapshot<'a>(&'a self, tx: &'a mut $tx) -> Reply<'a, Snapshot> {
                Box::pin(async move { Ok(self.$snapshot(tx).await?.source) })
            }
        }
    };
}
library_sources!(PgRead, owned_snapshot);
library_sources!(PgWrite, locked_snapshot);

pub(super) enum Kind {
    Document,
    Note,
}

impl LibraryBridge {
    async fn ranked_pages<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        query: &str,
        allowed: &[String],
    ) -> Result<Vec<String>> {
        let owner = self.authorize(tx.context())?;
        tx.check_owner(&owner)?;
        if allowed.is_empty() || query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let visibility = page_visibility(matches!(tx.context().principal(), Principal::Device(_)));
        let grams = read::posting_keys(Some(query));
        let filter = if grams.is_empty() {
            ""
        } else {
            "AND d.id IN (SELECT ref FROM app.memory_posting
             WHERE wid=app.current_wid() AND kind IN ('document','body') AND gram=ANY($4))"
        };
        let sql = format!(
            "SELECT d.id,d.title,c.content FROM app.memory_documents d
            JOIN app.memory_content c ON (c.wid,c.document_id)=(d.wid,d.id)
            WHERE {visibility} AND d.id=ANY($3) {filter}
            ORDER BY d.updated_at DESC,d.legacy_seq DESC"
        );
        let mut q = sqlx::query_as::<_, (String, String, String)>(&sql)
            .bind(owner)
            .bind(false)
            .bind(allowed);
        if !grams.is_empty() {
            q = q.bind(grams);
        }
        let rows = q.fetch_all(tx.connection()).await.map_err(db_error)?;
        let fields: Vec<_> = rows
            .iter()
            .map(|(_, title, text)| (title.as_str(), text.as_str()))
            .collect();
        Ok(lexical(query, &fields, 4)
            .into_iter()
            .take(40)
            .map(|(i, _)| rows[i].0.clone())
            .collect())
    }

    pub(super) async fn source_ids(
        &self,
        tx: &mut PgWrite,
        after: &str,
        limit: usize,
        kind: Kind,
    ) -> Result<Vec<String>> {
        let owner = self.authorize(tx.context())?;
        tx.check_owner(&owner)?;
        // A device sees only a subset of the owner's sources. That subset
        // cannot be used to authorize a workspace-wide projection cleanup.
        if matches!(tx.context().principal(), Principal::Device(_)) {
            return Err(CoreError::Forbidden);
        }
        let sql = match kind {
            Kind::Document => format!(
                r#"SELECT d.id FROM app.memory_documents d
                WHERE {} AND d.id COLLATE "C">$3 AND EXISTS(SELECT FROM app.memory_content c
                    WHERE c.wid=d.wid AND c.document_id=d.id)
                ORDER BY d.id COLLATE "C" LIMIT $4"#,
                page_visibility(false)
            ),
            Kind::Note => format!(
                r#"SELECT n.id FROM app.workspace_memories n
                WHERE {} AND n.id COLLATE "C">$3
                ORDER BY n.id COLLATE "C" LIMIT $4"#,
                notes::visible_note()
            ),
        };
        let limit = i64::try_from(limit).map_err(|_| CoreError::TooLarge)?;
        Ok(vals!(tx, &sql, owner, false, after, limit))
    }

    pub(super) async fn matter_base(
        &self,
        tx: &mut PgWrite,
        id: &str,
        version: i64,
    ) -> Result<Option<String>> {
        tx.lock_workflow().await?;
        let owner = self.authorize(tx.context())?;
        tx.check_owner(&owner)?;
        let acl = page_visibility(matches!(tx.context().principal(), Principal::Device(_)));
        let sql=format!("SELECT v.content FROM app.memory_documents d
            JOIN app.memory_content c ON (c.wid,c.document_id)=(d.wid,d.id)
            JOIN app.matter_pages m ON (m.wid,m.document_id)=(d.wid,d.id)
            JOIN app.memory_document_versions v ON (v.wid,v.document_id,v.version)=(m.wid,m.document_id,m.auto_version)
            WHERE {acl} AND d.id=$3 AND v.version=$4 AND v.version>0 AND d.version>v.version
              AND c.content<>'' AND v.content<>'' FOR SHARE OF d,c,m,v");
        Ok(opt!(tx, &sql, owner, false, id, version))
    }

    pub(super) async fn withdraw_book(
        &self,
        tx: &mut PgWrite,
        book: &str,
        members: &[(&str, i64)],
        actor: &str,
        at: i64,
    ) -> Result<()> {
        self.lock_delete_target(tx, book, true).await?;
        let owner = self.authorize(tx.context())?;
        tx.check_owner(&owner)?;
        let (keys, versions): (Vec<_>, Vec<_>) = members.iter().copied().unzip();
        let count = i64::try_from(keys.len()).map_err(|_| CoreError::TooLarge)?;
        // Compare both directions before the UPDATE, including an empty
        // request. Duplicate IDs cannot stand in for a missing member.
        let matches: bool = val!(
            tx,
            "WITH expected AS (SELECT * FROM unnest($2::text[],$3::bigint[]) AS x(id,version)),
            active AS (SELECT id,version FROM app.memory_documents WHERE wid=app.current_wid()
               AND book_id=$1 AND status='active')
            SELECT (SELECT count(DISTINCT id) FROM expected)=$4 AND NOT EXISTS (
              (TABLE expected EXCEPT TABLE active) UNION ALL (TABLE active EXCEPT TABLE expected))",
            book,
            &keys,
            &versions,
            count
        );
        if !matches {
            return Err(stale());
        }
        if keys.is_empty() {
            return Ok(());
        }
        let acl = page_visibility(matches!(tx.context().principal(), Principal::Device(_)));
        let sql=format!("WITH changed AS (UPDATE app.memory_documents d SET status='deleted',version=d.version+1,updated_at=$6
           FROM unnest($4::text[],$5::bigint[]) AS x(id,version)
           WHERE {acl} AND d.book_id=$3 AND d.id=x.id AND d.version=x.version RETURNING d.id,d.version-1 AS prior)
           INSERT INTO app.memory_changes(wid,id,action,actor,entity,version,created_at)
           SELECT app.current_wid(),gen_random_uuid(),'kb.page.delete',$7,id,prior,$6 FROM changed RETURNING entity");
        let ids: Vec<String> = vals!(tx, &sql, &owner, false, book, &keys, &versions, at, actor);
        if ids.len() != keys.len() {
            return Err(stale());
        }
        tx.invalidate_authorized_documents(&owner, &ids, true).await
    }
}

impl PgWrite {
    /// Called after acquiring the workflow lock. A stale inventory cannot
    /// let a background task recreate an item the owner has since deleted.
    /// A loose matter (empty project key) reserves its title across books.
    pub(super) async fn reject_retired_page(
        &mut self,
        owner: &str,
        book: Option<&str>,
        page: &Page,
        by_owner: bool,
    ) -> Result<()> {
        let retired:bool=val!(self,
            "SELECT EXISTS(SELECT FROM app.memory_documents d
                LEFT JOIN app.matter_pages m ON (m.wid,m.document_id)=(d.wid,d.id)
                WHERE d.wid=app.current_wid() AND d.owner_user_id=$1 AND d.workspace_id='personal'
                AND ((d.book_id IS NOT DISTINCT FROM $3 AND d.id<>$2 AND d.page_slug=$4 AND $4<>'')
                  OR (d.id=$2 AND d.status='deleted')
                  OR (NOT $6 AND d.title=$5 AND (d.book_id IS NOT DISTINCT FROM $3 OR m.project_key='')
                      AND (d.status='deleted' OR NOT EXISTS(
                          SELECT FROM app.memory_content c WHERE (c.wid,c.document_id)=(d.wid,d.id) AND c.content<>'')))))",
            owner,&page.id,book,&page.slug,&page.title,by_owner);
        if retired {
            return Err(lib::error(409, "事项已存在或被删除"));
        }
        Ok(())
    }
}
