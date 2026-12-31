//! Group-local work identity is independent of turn authority and board flushes.
use super::*;
use core_domain::domains::{groups::work::WorkCandidate, memory::query_terms};

const DAY: i64 = 86_400_000;

struct Turn {
    seq: i64,
    created_at: i64,
    owner: bool,
    binding: Option<String>,
    legacy: bool,
}

impl<M: Send> PgTx<M> {
    // A handoff may have put the very same root in several groups. Check the
    // local message even when there is already a binding or a 1009 snapshot.
    async fn work_turn(&mut self, group: &str, root: &str) -> Result<Option<Turn>> {
        // A residual snapshot and bot replies alone cannot revive a withdrawn
        // owner turn. Use the same eligibility rule as the legacy list below.
        let row: Option<(i64, i64, bool, Option<String>, bool)> = sqlx::query_as(
            "SELECT m.seq,m.created_at,m.sender_id IS NULL,r.work_id,
                    m.sender_id IS NULL AND EXISTS(SELECT FROM app.board_snapshots
                        WHERE wid=$1 AND scope='work' AND parent_id=$2 AND item_id=$3)
             FROM app.group_messages m
             LEFT JOIN app.group_work_roots r
               ON (r.wid,r.group_id,r.root_id)=(m.wid,m.group_id,m.root_id)
             WHERE m.wid=$1 AND m.group_id=$2 AND m.root_id=$3 AND m.deleted_at IS NULL
               AND (m.sender_id IS NULL OR NOT EXISTS(
                 SELECT FROM app.group_messages owner_msg WHERE owner_msg.wid=$1
                   AND owner_msg.group_id=$2 AND owner_msg.root_id=$3
                   AND owner_msg.sender_id IS NULL AND owner_msg.deleted_at IS NOT NULL))
             ORDER BY m.sender_id IS NOT NULL,m.seq LIMIT 1",
        )
        .bind(self.context().wid())
        .bind(group)
        .bind(root)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok(row.map(|(seq, created_at, owner, binding, legacy)| Turn {
            seq,
            created_at,
            owner,
            binding,
            legacy,
        }))
    }

    pub(super) async fn work_for_root(
        &mut self,
        group: &str,
        root: &str,
    ) -> Result<Option<String>> {
        Ok(self.work_turn(group, root).await?.and_then(|turn| {
            turn.binding
                .or_else(|| turn.legacy.then(|| root.to_owned()))
        }))
    }

    // Board CRUD only needs membership of the work in this group. Avoid
    // loading titles or projecting task/approval status on every board read.
    pub(super) async fn has_group_work(&mut self, group: &str, id: &str) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.group_work_roots r
               JOIN app.group_messages m ON (m.wid,m.group_id,m.root_id,m.seq)=
                 (r.wid,r.group_id,r.root_id,r.source_seq)
               WHERE r.wid=$1 AND r.group_id=$2 AND r.work_id=$3 AND m.deleted_at IS NULL)
             OR (EXISTS(SELECT FROM app.board_snapshots
                   WHERE wid=$1 AND scope='work' AND parent_id=$2 AND item_id=$3)
               AND NOT EXISTS(SELECT FROM app.group_work_roots WHERE wid=$1 AND group_id=$2 AND root_id=$3)
               AND EXISTS(SELECT FROM app.group_messages WHERE wid=$1 AND group_id=$2 AND root_id=$3
                   AND sender_id IS NULL AND deleted_at IS NULL))"
        ).bind(self.context().wid()).bind(group).bind(id).fetch_one(self.connection()).await.map_err(db_error)
    }

    pub(super) async fn work_by_id(
        &mut self,
        group: &str,
        id: &str,
        now: i64,
    ) -> Result<Option<WorkCandidate>> {
        Ok(self.select_works(group, Some(id), &[], now, 0).await?.pop())
    }

    // Automatic routing never pays for tokenizing or searching historical
    // work. Both inputs to the recent page are bounded before loading text.
    pub(super) async fn work_recent_pool(
        &mut self,
        group: &str,
        now: i64,
    ) -> Result<Vec<WorkCandidate>> {
        self.select_works(group, None, &[], now, 0).await
    }

    pub(super) async fn work_candidates(
        &mut self,
        group: &str,
        query: &str,
        now: i64,
    ) -> Result<Vec<WorkCandidate>> {
        self.visible_candidates(group, query, now, 0).await
    }

    pub(super) async fn visible_candidates(
        &mut self,
        group: &str,
        query: &str,
        now: i64,
        joined: i64,
    ) -> Result<Vec<WorkCandidate>> {
        if query.trim().is_empty() {
            return self.select_works(group, None, &[], now, joined).await;
        }
        // Match the domain shortlist's Han bigrams and folded identifiers.
        // Bound the local SQL work even for a long pasted owner message.
        let terms: Vec<_> = query_terms(query)
            .bigrams
            .into_iter()
            .filter(|s| s.chars().count() >= 2 && s.len() <= 300)
            .take(64)
            .collect();
        self.select_works(group, None, &terms, now, joined).await
    }

    async fn select_works(
        &mut self,
        group: &str,
        id: Option<&str>,
        terms: &[String],
        now: i64,
        joined: i64,
    ) -> Result<Vec<WorkCandidate>> {
        let rows: Vec<(String, String, String, String, i64)> = sqlx::query_as(WORKS)
            .bind(self.context().wid())
            .bind(group)
            .bind(id)
            .bind(terms)
            .bind(now.saturating_sub(DAY))
            .bind(now.saturating_sub(7 * DAY))
            .bind(joined)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        Ok(rows
            .into_iter()
            .map(|(id, title, goal, status, updated_at)| WorkCandidate {
                id,
                title,
                goal,
                status,
                updated_at,
            })
            .collect())
    }
}

// Only 1009 work snapshots give unregistered roots an identity. A snapshot
// timestamp is a cache flush time, so use the first visible owner message for
// legacy activity. Use snapshot time only to bound the recent fallback scan,
// never to refresh a work's activity. Explicit searches have no such cutoff.
const WORKS: &str = r#"
WITH registry AS (
  (SELECT id,CASE WHEN source_seq>$7 THEN title END AS title,
          CASE WHEN source_seq>$7 THEN goal END AS goal,status,updated_at,false AS legacy
   FROM app.group_works WHERE wid=$1 AND group_id=$2 AND ($3::text IS NULL OR id=$3)
   ORDER BY updated_at DESC,id LIMIT CASE WHEN cardinality($4::text[])=0 THEN 100 END)
  UNION ALL
  SELECT b.item_id,'','','active',NULL,true FROM (
    SELECT item_id FROM app.board_snapshots
    WHERE wid=$1 AND scope='work' AND parent_id=$2 AND ($3 IS NULL OR item_id=$3)
    ORDER BY updated_at DESC,item_id LIMIT CASE WHEN cardinality($4)=0 THEN 100 END
  ) b
  WHERE NOT EXISTS(SELECT FROM app.group_works WHERE wid=$1 AND group_id=$2 AND id=b.item_id)
    AND NOT EXISTS(SELECT FROM app.group_work_roots WHERE wid=$1 AND group_id=$2 AND root_id=b.item_id)
), described AS (
  SELECT w.id,w.legacy,w.status,coalesce(w.updated_at,m.created_at) AS updated_at,
         left(coalesce(nullif(w.title,''),m.body,'未命名工作'),80) AS title,
         left(coalesce(nullif(w.goal,''),m.body,''),300) AS goal
  FROM registry w
  CROSS JOIN LATERAL (
    SELECT m.created_at,CASE WHEN m.sender_id IS NULL THEN nullif(btrim(m.content),'') END AS body
    FROM (SELECT root_id FROM app.group_work_roots WHERE wid=$1 AND group_id=$2 AND work_id=w.id
          UNION ALL SELECT w.id WHERE w.legacy) r
    JOIN app.group_messages m ON m.wid=$1 AND m.group_id=$2 AND m.root_id=r.root_id
    WHERE m.deleted_at IS NULL AND m.seq>$7 AND (m.sender_id IS NULL OR ($7=0 AND NOT w.legacy))
    ORDER BY m.sender_id IS NOT NULL,m.seq LIMIT 1
  ) m
), ranked AS (
  SELECT d.*, row_number() OVER (ORDER BY d.updated_at DESC,d.id) AS recency,
         (SELECT count(*) FROM unnest($4::text[]) term
          WHERE strpos(lower(d.title),term)>0 OR strpos(lower(d.goal),term)>0) AS hits
  FROM described d
), selected AS MATERIALIZED (
  SELECT * FROM ranked WHERE cardinality($4)=0 OR updated_at>=$5 OR hits>0
  -- Common search terms should not displace every recent follow-up.
  ORDER BY (updated_at>=$5 AND recency<=20) DESC,hits DESC,updated_at DESC,id LIMIT 100
)
SELECT w.id,w.title,w.goal,
  CASE WHEN w.status='completed' AND w.updated_at<=$6 THEN 'archived'
       WHEN w.status<>'active' THEN w.status
       ELSE (
         WITH turns AS (
           SELECT root_id FROM app.group_work_roots WHERE wid=$1 AND group_id=$2 AND work_id=w.id
           UNION ALL SELECT w.id WHERE w.legacy
         ), deliveries AS (
           SELECT d.task_id FROM turns r JOIN app.group_deliveries d
             ON d.wid=$1 AND d.group_id=$2 AND d.root_id=r.root_id
           WHERE d.status IN ('waiting','queued','running')
         ), dispatches AS (
           SELECT d.status,d.answer_ref FROM turns r JOIN app.bot_cli_dispatches d
             ON d.wid=$1 AND d.group_id=$2 AND d.group_root_id=r.root_id
           WHERE d.status IN ('running','reviewing','needs_user')
         ), jobs AS (
           SELECT t.id,t.status FROM (
             SELECT o.task_id FROM turns r JOIN app.group_task_origins o
               ON o.wid=$1 AND o.group_id=$2 AND o.root_id=r.root_id AND o.execution=1
             UNION SELECT task_id FROM deliveries
           ) src JOIN app.tasks t ON t.wid=$1 AND t.id=src.task_id AND t.ended_at IS NULL
         )
         SELECT CASE
           WHEN EXISTS(SELECT FROM turns r JOIN app.group_dispatch_waits a
                       ON a.wid=$1 AND a.group_id=$2 AND a.root_id=r.root_id)
             OR EXISTS(SELECT FROM dispatches WHERE status='needs_user' AND answer_ref IS NULL)
             OR EXISTS(SELECT FROM jobs j WHERE j.status='awaiting_approval'
                       OR EXISTS(SELECT FROM app.tool_calls c WHERE c.wid=$1
                                 AND c.task_id=j.id AND c.status='awaiting_approval'))
             THEN 'waiting'
           WHEN w.updated_at<=$5 AND NOT EXISTS(SELECT FROM jobs)
             AND NOT EXISTS(SELECT FROM deliveries) AND NOT EXISTS(SELECT FROM dispatches)
             THEN 'idle'
           ELSE 'active'
         END
       ) END AS status,w.updated_at
FROM selected w ORDER BY w.updated_at DESC,w.id
"#;

fn missing_work() -> CoreError {
    error(404, "本群工作不存在")
}

impl PgWrite {
    // Writers share the workflow lock with sends, approval callbacks and
    // withdrawals. Neither retries nor promotion of old snapshots count as
    // activity. Never persist the fallback message text in this registry.
    async fn register_work(
        &mut self,
        group: &str,
        root: &str,
        turn: &Turn,
        title: &str,
        goal: &str,
        now: i64,
    ) -> Result<()> {
        let (title, goal, at) = if turn.legacy {
            ("", "", turn.created_at)
        } else {
            (
                title.trim(),
                goal.trim(),
                if turn.owner { now } else { turn.created_at },
            )
        };
        sqlx::query(
            "WITH added AS (
               INSERT INTO app.group_works(wid,group_id,id,source_seq,title,goal,updated_at)
               VALUES($1,$2,$3,$4,$5,$6,$7) RETURNING wid,group_id,id,source_seq
             )
             INSERT INTO app.group_work_roots(wid,group_id,root_id,work_id,source_seq)
             SELECT wid,group_id,id,id,source_seq FROM added",
        )
        .bind(self.context().wid())
        .bind(group)
        .bind(root)
        .bind(turn.seq)
        .bind(title)
        .bind(goal)
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    pub(super) async fn create_work(
        &mut self,
        group: &str,
        root: &str,
        title: &str,
        goal: &str,
        now: i64,
    ) -> Result<String> {
        self.lock_workflow().await?;
        let turn = self
            .work_turn(group, root)
            .await?
            .ok_or_else(missing_work)?;
        if let Some(bound) = turn.binding {
            return Ok(bound);
        }
        self.register_work(group, root, &turn, title, goal, now)
            .await?;
        Ok(root.to_owned())
    }

    // The first root may have been withdrawn while later roots remain. The
    // registered identity survives that withdrawal. Only unregistered IDs
    // require a visible 1009 root with its own work snapshot.
    async fn restore_work(&mut self, group: &str, id: &str) -> Result<()> {
        let stored: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.group_works WHERE wid=$1 AND group_id=$2 AND id=$3)",
        )
        .bind(self.context().wid())
        .bind(group)
        .bind(id)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if stored {
            return Ok(());
        }
        let turn = self
            .work_turn(group, id)
            .await?
            .filter(|t| t.legacy && t.binding.is_none())
            .ok_or_else(missing_work)?;
        self.register_work(group, id, &turn, "", "", turn.created_at)
            .await
    }

    pub(super) async fn attach_work(
        &mut self,
        group: &str,
        root: &str,
        work_id: &str,
        now: i64,
    ) -> Result<()> {
        self.lock_workflow().await?;
        let turn = self
            .work_turn(group, root)
            .await?
            .ok_or_else(missing_work)?;
        if let Some(bound) = turn.binding.as_deref().or(turn.legacy.then_some(root)) {
            if bound != work_id {
                return Err(error(409, "本轮已关联其他工作"));
            }
            if turn.binding.is_none() {
                self.register_work(group, root, &turn, "", "", turn.created_at)
                    .await?;
            }
            return Ok(());
        }
        self.restore_work(group, work_id).await?;
        sqlx::query(
            "WITH linked AS (
               INSERT INTO app.group_work_roots(wid,group_id,root_id,work_id,source_seq)
               VALUES($1,$2,$3,$4,$5) RETURNING wid,group_id,work_id
             )
             UPDATE app.group_works w SET updated_at=greatest(w.updated_at,$6)
             FROM linked r WHERE $7 AND w.status='active'
               AND (w.wid,w.group_id,w.id)=(r.wid,r.group_id,r.work_id)",
        )
        .bind(self.context().wid())
        .bind(group)
        .bind(root)
        .bind(work_id)
        .bind(turn.seq)
        .bind(now)
        .bind(turn.owner)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    pub(super) async fn set_work_status(
        &mut self,
        group: &str,
        work_id: &str,
        status: &str,
        now: i64,
    ) -> Result<()> {
        if !matches!(status, "active" | "waiting" | "completed" | "archived") {
            return Err(invalid("工作状态无效"));
        }
        self.lock_workflow().await?;
        let current = self
            .work_by_id(group, work_id, now)
            .await?
            .ok_or_else(missing_work)?;
        self.restore_work(group, work_id).await?;
        if current.status == status {
            return Ok(());
        }
        // Explicitly reactivating idle work is a transition even though its
        // stored state is active. A repeated active request during a pending
        // dispatch, on the other hand, must not keep refreshing the clock.
        sqlx::query(
            "UPDATE app.group_works SET status=$4,updated_at=greatest(updated_at,$5)
             WHERE wid=$1 AND group_id=$2 AND id=$3 AND (status<>$4 OR $6)",
        )
        .bind(self.context().wid())
        .bind(group)
        .bind(work_id)
        .bind(status)
        .bind(now)
        .bind(current.status == "idle")
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    pub(super) async fn forget_work_messages(&mut self, group: &str, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        self.lock_workflow().await?;
        let wid = self.context().wid();
        // The lead may have supplied a copy or summary of the opening turn.
        // Clear both fields in the same transaction as the withdrawal.
        sqlx::query(
            "UPDATE app.group_works w SET title='',goal=''
             FROM app.group_messages m WHERE m.wid=$1 AND m.group_id=$2 AND m.id=ANY($3)
               AND m.deleted_at IS NOT NULL AND (w.wid,w.group_id,w.id)=(m.wid,m.group_id,m.root_id)
               AND w.source_seq=m.seq AND (w.title<>'' OR w.goal<>'')",
        )
        .bind(wid)
        .bind(group)
        .bind(ids)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        // A withdrawn owner turn ends its binding even if a bot reply is
        // still visible. Other live turns keep the original work identity.
        let affected: Vec<String> = sqlx::query_scalar(
            "DELETE FROM app.group_work_roots r USING app.group_messages m
             WHERE m.wid=$1 AND m.group_id=$2 AND m.id=ANY($3) AND m.deleted_at IS NOT NULL
               AND (r.wid,r.group_id,r.root_id)=(m.wid,m.group_id,m.root_id)
               AND NOT EXISTS(SELECT FROM app.group_messages v WHERE v.wid=$1 AND v.group_id=$2
                              AND v.root_id=r.root_id AND v.deleted_at IS NULL
                              AND (m.sender_id IS NOT NULL OR v.sender_id IS NULL))
             RETURNING r.work_id",
        )
        .bind(wid)
        .bind(group)
        .bind(ids)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        if !affected.is_empty() {
            sqlx::query(
                "DELETE FROM app.group_works w WHERE wid=$1 AND group_id=$2 AND id=ANY($3)
                 AND NOT EXISTS(SELECT FROM app.group_work_roots r
                                WHERE r.wid=$1 AND r.group_id=$2 AND r.work_id=w.id)",
            )
            .bind(wid)
            .bind(group)
            .bind(affected)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use super::*;
    use crate::{
        Store,
        postgres::fixture::{Database, call, isolated},
        test_support::workspace,
    };

    async fn setup(db: &Database) -> PgWrite {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, "
            INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at)
            SELECT app.current_wid(),g,g,'{}',1,0,0,1 FROM unnest(ARRAY['one','two']) g;
            INSERT INTO app.group_roots
            SELECT app.current_wid(),r,0,0,'owner',0 FROM unnest(ARRAY['a','b']) r;
            INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending)
            VALUES(app.current_wid(),'first','one','a','owner','登录超时','[]','quiet','',1,0),
                  (app.current_wid(),'other','two','a','owner','另一群','[]','quiet','',2,0),
                  (app.current_wid(),'next','one','b','owner','后续消息','[]','quiet','',3,0);
        ").await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        tx
    }

    async fn work(tx: &mut PgWrite, now: i64) -> WorkCandidate {
        tx.work_by_id("one", "a", now).await.unwrap().unwrap()
    }

    async fn withdraw(tx: &mut PgWrite, id: &str) {
        sqlx::query("UPDATE app.group_messages SET deleted_at=100,content='' WHERE wid=app.current_wid() AND id=$1")
            .bind(id).execute(tx.connection()).await.unwrap();
        tx.forget_work_messages("one", &[id.to_owned()])
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn independent_groups_retries_and_withdrawing_the_first_turn() {
        async fn scenario(db: Database) {
            let mut tx = setup(&db).await;
            assert!(tx.work_candidates("one", "", 10).await.unwrap().is_empty());
            let id = tx
                .create_work("one", "a", "登录超时", "排查登录超时", 10)
                .await
                .unwrap();
            assert_eq!(id, "a");
            assert_eq!(tx.work_for_root("two", "a").await.unwrap(), None);
            assert!(tx.attach_work("two", "a", "a", 11).await.is_err());
            assert!(tx.create_work("two", "b", "", "", 12).await.is_err());
            tx.create_work("two", "a", "", "", 13).await.unwrap();
            tx.attach_work("one", "b", "a", 20).await.unwrap();
            tx.attach_work("one", "b", "a", 30).await.unwrap();
            assert!(tx.attach_work("one", "b", "b", 40).await.is_err());
            assert_eq!(
                tx.create_work("one", "b", "retry", "", 50).await.unwrap(),
                id
            );
            assert_eq!(work(&mut tx, 50).await.updated_at, 20);

            withdraw(&mut tx, "first").await;
            let item = work(&mut tx, 100).await;
            assert_eq!(
                (item.title.as_str(), item.goal.as_str()),
                ("后续消息", "后续消息")
            );
            assert_eq!(item.updated_at, 20);
            assert_eq!(tx.work_for_root("one", "a").await.unwrap(), None);
            assert_eq!(tx.work_for_root("one", "b").await.unwrap(), Some(id));
            withdraw(&mut tx, "next").await;
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.group_works WHERE wid=app.current_wid() AND group_id='one'",
            ).fetch_one(tx.connection()).await.unwrap();
            assert_eq!(count, 0);
            assert_eq!(
                tx.work_by_id("two", "a", 100).await.unwrap().unwrap().title,
                "另一群"
            );
        }
        isolated(scenario).await;
    }

    #[tokio::test]
    async fn inquiry_preserves_closed_status_and_uses_visible_labels() {
        async fn scenario(db: Database) {
            let mut tx = setup(&db).await;
            tx.create_work("one", "a", "原目标", "原描述", 10)
                .await
                .unwrap();
            tx.set_work_status("one", "a", "completed", 20)
                .await
                .unwrap();
            tx.attach_work("one", "b", "a", 30).await.unwrap();
            let closed = work(&mut tx, 30).await;
            assert_eq!(closed.status, "completed");
            assert_eq!(closed.updated_at, 20);
            let joined: i64 = sqlx::query_scalar(
                "SELECT seq FROM app.group_messages WHERE wid=app.current_wid() AND id='first'",
            )
            .fetch_one(tx.connection())
            .await
            .unwrap();
            let items = tx.visible_candidates("one", "", 30, joined).await.unwrap();
            assert_eq!(items[0].title, "后续消息");
            let labels = tx
                .work_labels("one", &["a".to_owned()], joined)
                .await
                .unwrap();
            assert_eq!(labels[0].1, "后续消息");
            tx.ensure_work("one", "b", 40).await.unwrap();
            assert_eq!(work(&mut tx, 40).await.status, "active");
        }
        isolated(scenario).await;
    }

    #[tokio::test]
    async fn snapshot_recovery_and_activity_across_turns() {
        async fn scenario(db: Database) {
            let mut tx = setup(&db).await;
            let now = 2 * DAY;
            sqlx::query("INSERT INTO app.board_snapshots(wid,scope,parent_id,item_id,version,snapshot,updated_at)
                         VALUES(app.current_wid(),'work','one','a',1,'{}',$1)")
                .bind(now).execute(tx.connection()).await.unwrap();
            assert_eq!(
                tx.work_for_root("one", "a").await.unwrap().as_deref(),
                Some("a")
            );
            assert_eq!(tx.work_for_root("two", "a").await.unwrap(), None);
            assert_eq!(tx.work_for_root("one", "b").await.unwrap(), None);
            let pool = tx.work_candidates("one", "再看登录", now).await.unwrap();
            assert_eq!(pool.len(), 1);
            assert_eq!(pool[0].updated_at, 1);
            assert_eq!(pool[0].status, "idle");
            tx.attach_work("one", "b", "a", now).await.unwrap();
            assert_eq!(work(&mut tx, now).await.status, "active");
            let later = now + DAY;
            assert_eq!(work(&mut tx, later).await.status, "idle");
            sqlx::query("INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,external_unread,attempt)
                         VALUES(app.current_wid(),'d','one','b','next','bot','reply','queued','',0,0)")
                .execute(tx.connection()).await.unwrap();
            assert_eq!(work(&mut tx, later).await.status, "active");
            sqlx::query("UPDATE app.group_deliveries SET status='done' WHERE wid=app.current_wid() AND id='d'")
                .execute(tx.connection()).await.unwrap();
            assert_eq!(work(&mut tx, later).await.status, "idle");
            sqlx::query("INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at,group_id,group_root_id,group_message_id)
                         VALUES(app.current_wid(),'cli','bot','session','check','running',1,1,1,'one','b','next')")
                .execute(tx.connection()).await.unwrap();
            assert_eq!(work(&mut tx, later).await.status, "active");
            for (state, answer, expected) in [
                ("reviewing", None, "active"),
                ("needs_user", None, "waiting"),
                ("needs_user", Some("answer"), "active"),
                ("accepted", None, "idle"),
            ] {
                sqlx::query(
                    "UPDATE app.bot_cli_dispatches SET status=$1,answer_ref=$2
                             WHERE wid=app.current_wid() AND id='cli'",
                )
                .bind(state)
                .bind(answer)
                .execute(tx.connection())
                .await
                .unwrap();
                let item = work(&mut tx, later).await;
                assert_eq!(item.status, expected);
                assert_eq!(item.updated_at, now);
            }
            tx.set_work_status("one", "a", "completed", later)
                .await
                .unwrap();
            tx.set_work_status("one", "a", "completed", later + 1)
                .await
                .unwrap();
            assert_eq!(work(&mut tx, later + 7 * DAY - 1).await.status, "completed");
            let archived = work(&mut tx, later + 7 * DAY).await;
            assert_eq!(archived.status, "archived");
            assert_eq!(archived.updated_at, later);
        }
        isolated(scenario).await;
    }

    #[tokio::test]
    async fn recent_page_is_bounded_but_explicit_search_can_reach_older_snapshots() {
        async fn scenario(db: Database) {
            let mut tx = setup(&db).await;
            sqlx::query("INSERT INTO app.group_roots
                         SELECT app.current_wid(),'r'||i,0,0,'owner',0 FROM generate_series(1,101) i")
                .execute(tx.connection()).await.unwrap();
            sqlx::query("INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending)
                         SELECT app.current_wid(),'m'||i,'one','r'||i,'owner','other','[]','quiet','',10+i,0
                         FROM generate_series(1,101) i")
                .execute(tx.connection()).await.unwrap();
            sqlx::query("INSERT INTO app.board_snapshots(wid,scope,parent_id,item_id,version,snapshot,updated_at)
                         SELECT app.current_wid(),'work','one',CASE WHEN i=0 THEN 'a' ELSE 'r'||i END,1,'{}',10+i
                         FROM generate_series(0,101) i")
                .execute(tx.connection()).await.unwrap();
            let now = 2 * DAY;
            let recent = tx.work_recent_pool("one", now).await.unwrap();
            assert_eq!(recent.len(), 100);
            assert_eq!(recent[0].id, "r101");
            assert_eq!(recent[99].id, "r2");
            let found = tx.work_candidates("one", "登录", now).await.unwrap();
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].id, "a");
            assert_eq!(found[0].updated_at, 1);
        }
        isolated(scenario).await;
    }

    #[tokio::test]
    async fn residual_snapshot_and_replies_do_not_revive_withdrawn_work() {
        async fn scenario(db: Database) {
            let mut tx = setup(&db).await;
            tx.create_work("one", "a", "", "", 4).await.unwrap();
            sqlx::query("INSERT INTO app.board_snapshots(wid,scope,parent_id,item_id,version,snapshot,updated_at)
                         VALUES(app.current_wid(),'work','one','a',1,'{}',5)")
                .execute(tx.connection()).await.unwrap();
            sqlx::query("INSERT INTO app.group_messages(wid,id,group_id,root_id,sender_id,author,content,mentions,route,note,created_at,return_pending)
                         VALUES(app.current_wid(),'reply','one','a','bot','bot','收到','[]','quiet','',6,0)")
                .execute(tx.connection()).await.unwrap();
            assert_eq!(work(&mut tx, 7).await.updated_at, 4);
            withdraw(&mut tx, "first").await;
            assert_eq!(tx.work_for_root("one", "a").await.unwrap(), None);
            assert_eq!(tx.work_by_id("one", "a", 101).await.unwrap(), None);
            assert!(tx.work_recent_pool("one", 101).await.unwrap().is_empty());
            assert!(
                tx.work_candidates("one", "登录", 101)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(tx.attach_work("one", "b", "a", 101).await.is_err());
            assert!(tx.create_work("one", "a", "", "", 101).await.is_err());
        }
        isolated(scenario).await;
    }
}
