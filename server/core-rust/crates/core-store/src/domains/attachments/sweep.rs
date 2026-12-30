//! D14 archive inspection. Never transport plaintext, a database connection
//! or a bare list of IDs to a later destructive transaction.
use super::objects::{STALE_INTENT, SWEEP_CANDIDATES};
use super::*;
use crate::postgres::PgRead;
use core_domain::CoreError;
use uuid::Uuid;

pub struct AttachmentSweep {
    wid: Uuid,
    cut: Uuid,
    at: i64,
    snapshot: String,
    incomplete: Vec<(String, String)>,
    stale: Vec<(String, String, String)>,
    items: Vec<Item>,
    more: bool,
}

struct Item {
    id: String,
    xmin: String,
    revision: i64,
    reference: Option<String>,
    seq: i64,
    sweep_at: i64,
    bot: String,
    action: Action,
}

#[derive(Clone, Copy)]
enum Action {
    Defer,
    Keep,
    Withdraw { memory: bool },
}

impl AttachmentSweep {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.stale.is_empty() && self.incomplete.is_empty()
    }
}

impl PgRead {
    pub async fn plan_attachment_sweep(
        &mut self,
        at: i64,
        migrate: bool,
        links: &dyn References<PgRead, PgWrite>,
    ) -> Result<AttachmentSweep> {
        let wid = self.context().wid();
        let snapshot = sqlx::query_scalar("SELECT pg_current_snapshot()::text")
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        let incomplete = sqlx::query_as(
            "SELECT id,xmin::text FROM app.archive_upload
            WHERE wid=$1 AND NOT complete AND updated<$2 ORDER BY updated,id LIMIT 64",
        )
        .bind(wid)
        .bind(at - 3600000)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let stale = if migrate {
            sqlx::query_as(&format!("SELECT p.attachment_id,p.object_key,p.xmin::text FROM app.pending_attachment_uploads p
                WHERE p.wid=$1 AND ({STALE_INTENT}) ORDER BY p.attachment_id,p.object_key LIMIT 64"))
                .bind(wid).fetch_all(self.connection()).await.map_err(db_error)?
        } else {
            vec![]
        };
        let rows = sqlx::query(&format!(
            "SELECT a.id,a.name,a.mime,a.size,a.message_id,coalesce(a.bot_id,r.subject_id) AS bot_id,
                coalesce(a.session_id,'') AS session_id,a.legacy_seq,a.sweep_at,a.archive_revision,
                a.xmin::text AS stamp,a.reference_xid::text AS ref_stamp,
                a.message_id IS NULL AND (a.created_at<$2 OR r.subject_id IS NOT NULL) AS expired
             {SWEEP_CANDIDATES} ORDER BY a.sweep_at,a.created_at,a.legacy_seq LIMIT 20"
        ))
        .bind(wid)
        .bind(at - 86400000)
        .bind(migrate)
        .bind(at - 60000)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut more = incomplete.len() == 64 || stale.len() == 64 || rows.len() == 20;
        let mut items = Vec::with_capacity(rows.len());
        let count = rows.len();
        for r in rows {
            let mut item = Item {
                id: r.try_get("id").map_err(db_error)?,
                xmin: r.try_get("stamp").map_err(db_error)?,
                revision: r.try_get("archive_revision").map_err(db_error)?,
                reference: r.try_get("ref_stamp").map_err(db_error)?,
                seq: r.try_get("legacy_seq").map_err(db_error)?,
                sweep_at: r.try_get("sweep_at").map_err(db_error)?,
                bot: r.try_get("bot_id").map_err(db_error)?,
                action: Action::Keep,
            };
            if r.try_get("expired").map_err(db_error)? {
                let row = record(r)?;
                let decision = self.inspect_expired(links, &row).await;
                match decision {
                    Ok(action) => item.action = action,
                    Err(CoreError::StaleFence) => return Err(CoreError::StaleFence),
                    Err(_) => {
                        // A SQL error poisons this read snapshot. Back off just
                        // this item and resume the untouched suffix next tick.
                        item.action = Action::Defer;
                        items.push(item);
                        more |= items.len() < count;
                        break;
                    }
                }
            }
            items.push(item);
        }
        Ok(AttachmentSweep {
            wid,
            cut: self.cut_id(),
            at,
            snapshot,
            incomplete,
            stale,
            items,
            more,
        })
    }
    async fn inspect_expired(
        &mut self,
        links: &dyn References<PgRead, PgWrite>,
        row: &Record,
    ) -> Result<Action> {
        if links.sweep_retained(self, row).await? {
            return Ok(Action::Keep);
        }
        // A presently invisible memory link can become valid through a source
        // edit. Without any such URL, ordinary message/source stamps cannot
        // affect this file. This check is conservative and grants no access.
        let memory=sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT FROM app.memory_content WHERE wid=$1 AND strpos(content,$2)>0
                UNION ALL SELECT FROM app.workspace_memories WHERE wid=$1 AND strpos(content,$2)>0
                UNION ALL SELECT FROM app.assistant_memories WHERE wid=$1 AND strpos(content,$2)>0
                UNION ALL SELECT FROM app.conversation_episodes WHERE wid=$1
                  AND strpos(concat_ws(E'\n',title,summary,open_items,refs_json,detail_json),$2)>0)"
        )
        .bind(self.context().wid())
        .bind(format!("/api/attachments/{}",row.file.id))
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        Ok(Action::Withdraw { memory })
    }
}

impl PgWrite {
    pub async fn apply_attachment_sweep(
        &mut self,
        page: AttachmentSweep,
        object_key: Option<&(dyn Fn(&str) -> Result<String> + Sync)>,
    ) -> Result<bool> {
        if page.wid != self.context().wid() || page.cut != self.cut_id() {
            return Err(CoreError::Forbidden);
        }
        let at = page.at;
        if !page.incomplete.is_empty() {
            let (ids, versions): (Vec<_>, Vec<_>) = page.incomplete.into_iter().unzip();
            sqlx::query(
                "DELETE FROM app.archive_upload a USING unnest($1::text[],$2::text[]) p(id,stamp)
                WHERE a.wid=app.current_wid() AND a.id=p.id AND a.xmin::text=p.stamp
                  AND NOT a.complete AND a.updated<$3",
            )
            .bind(ids)
            .bind(versions)
            .bind(at - 3600000)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        if !page.stale.is_empty() {
            let (mut ids, mut keys, mut versions) = (vec![], vec![], vec![]);
            for (id, key, version) in page.stale {
                ids.push(id);
                keys.push(key);
                versions.push(version);
            }
            sqlx::query(&format!("WITH stale AS (
                DELETE FROM app.pending_attachment_uploads p
                USING unnest($1::text[],$2::text[],$3::text[]) b(id,key,stamp)
                WHERE p.wid=app.current_wid() AND p.attachment_id=b.id AND p.object_key=b.key
                  AND p.xmin::text=b.stamp AND ({STALE_INTENT}) RETURNING p.wid,p.object_key)
                INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at)
                SELECT wid,object_key,$4 FROM stale s WHERE NOT EXISTS
                (SELECT FROM app.attachment_objects o WHERE o.wid=s.wid AND o.object_key=s.object_key)
                ON CONFLICT DO NOTHING"))
                .bind(ids).bind(keys).bind(versions).bind(at).execute(self.connection()).await.map_err(db_error)?;
        }
        for item in page.items {
            if self.batch_full() {
                return Ok(true);
            }
            self.begin_item().await?;
            let result = self.apply_item(&item, at, &page.snapshot, object_key).await;
            if self.end_item(result).await?.is_err() {
                // Back off a failed effect only if its original row is still
                // current. Do not let a lock timeout here lose earlier items.
                eprintln!("attachment sweep deferred one record");
                self.begin_item().await?;
                let result = self.commit_inspection(&item, at, None).await;
                let _ = self.end_item(result).await?;
            }
        }
        Ok(page.more)
    }

    async fn apply_item(
        &mut self,
        item: &Item,
        at: i64,
        snapshot: &str,
        object_key: Option<&(dyn Fn(&str) -> Result<String> + Sync)>,
    ) -> Result<()> {
        if let Action::Withdraw { memory } = item.action {
            if self
                .commit_inspection(item, at, Some((memory, snapshot)))
                .await?
            {
                self.notify_on_commit("attachments.objects");
            }
            return Ok(());
        }
        if !self.commit_inspection(item, at, None).await? {
            return Ok(());
        }
        if matches!(item.action, Action::Defer) {
            eprintln!("attachment retention inspection deferred");
        } else if let Some(object_key) = object_key
            && self.attachment_migratable(&item.id).await?
        {
            match object_key(&item.id) {
                Ok(key) => self.stage_object(&item.id, &key, at).await?,
                Err(_) => {
                    self.quarantine_attachment_key(&item.id, "invalid_key")
                        .await?
                }
            }
        }
        Ok(())
    }

    // This is a single conditional mutation, including for DELETE. xmin
    // covers rebinding, quarantine and replacement. URL writers change the
    // same row. The visibility probe also rejects transactions already in
    // flight at snapshot acquisition that committed before this statement.
    async fn commit_inspection(
        &mut self,
        item: &Item,
        at: i64,
        withdraw: Option<(bool, &str)>,
    ) -> Result<bool> {
        const CURRENT: &str = "WHERE a.wid=app.current_wid() AND a.id=$2 AND a.xmin::text=$3
            AND a.archive_revision=$4 AND a.legacy_seq=$5 AND a.sweep_at=$6
            AND a.reference_xid::text IS NOT DISTINCT FROM $7
            AND (a.bot_id=$8 AND EXISTS(SELECT FROM app.bots b
                 WHERE b.wid=a.wid AND b.id=a.bot_id AND b.status<>'deleted')
              OR a.bot_id IS NULL AND EXISTS(SELECT FROM app.attachment_retained r
                 WHERE r.wid=a.wid AND r.attachment_id=a.id AND r.subject_id=$8))";
        let sql = if withdraw.is_some() {
            format!("DELETE FROM app.chat_attachments a {CURRENT}
                AND a.message_id IS NULL AND (a.created_at<$1::bigint-86400000 OR a.bot_id IS NULL)
                AND NOT EXISTS(SELECT FROM app.todo_attachments ta JOIN app.todos t
                  ON (t.wid,t.id)=(ta.wid,ta.todo_id) WHERE ta.wid=a.wid AND ta.attachment_id=a.id
                  AND t.workspace_id='personal' AND t.owner_user_id='local-owner' AND t.deleted_at IS NULL)
                AND NOT EXISTS(SELECT FROM app.attachment_visibility v
                  WHERE v.wid=a.wid AND (NOT v.memory_only OR $9)
                  AND v.changed_by>=pg_snapshot_xmin($10::text::pg_snapshot)
                  AND NOT pg_visible_in_snapshot(v.changed_by,$10::text::pg_snapshot))")
        } else {
            format!("UPDATE app.chat_attachments a SET sweep_at=$1 {CURRENT}")
        };
        let mut query = sqlx::query(&sql)
            .bind(at)
            .bind(&item.id)
            .bind(&item.xmin)
            .bind(item.revision)
            .bind(item.seq)
            .bind(item.sweep_at)
            .bind(&item.reference)
            .bind(&item.bot);
        if let Some((memory, snapshot)) = withdraw {
            query = query.bind(memory).bind(snapshot);
        }
        Ok(query
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected()
            == 1)
    }
}
