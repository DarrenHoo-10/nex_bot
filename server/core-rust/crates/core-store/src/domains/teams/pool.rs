//! A pool row is a pointer to the last trusted report, never an execution
//! grant. Park and done use the run version shared with dispatch.
use super::*;
use core_domain::{
    domains::{
        teams::reuse as ranking,
        vault::{Masks, VaultKey},
    },
    legacy_digest::hash,
};

pub(super) const KEEP_MS: i64 = 7 * 86_400_000;
const CONFIRM_MS: i64 = 10 * 60_000;
const LIMIT: usize = 12;

#[cfg(all(test, feature = "test-support"))]
#[path = "pool_tests.rs"]
mod tests;

// Worker IDs are randomly assigned once. Deriving the short ID lets a read
// transaction show eligible pre-upgrade history before the first write.
// A collision may skip a candidate, never overwrite another worker.
fn pool_id(row: &V) -> String {
    let digest = hash(&json!([row["wid"], row["worker_id"]]).to_string());
    format!("W{}", digest[..10].to_ascii_uppercase())
}

fn verified(row: &V, cipher: &WorkspaceCipher) -> bool {
    let Ok(report) = cipher.decrypt_json::<V>(s(row, "result")) else {
        return false;
    };
    let launch = parse(row, "launch_json");
    report["outcome"] == "succeeded"
        && ["body", "brief", "summary"]
            .iter()
            .any(|key| !s(&report, key).trim().is_empty())
        && (row["launch_json"].is_null() || launch.is_object())
        && (launch["engine"].is_null() || launch["engine"] == row["engine"])
        && (launch["accountId"].is_null() || launch["accountId"] == row["account_id"])
}

// The final state delta can arrive after the report. No other missing
// evidence (including a queued input or approval) qualifies for this grace.
fn delivery_idle(c: &Command<'_>, row: &V) -> Option<bool> {
    let mut idle = row["idle"] == true;
    if let Some(session) = c.facts.sessions.get(s(row, "session_key")) {
        if session["state"] == "waiting"
            || session["queued"] == true
            || session["hidden"] == true
            || session["archived"] == true
            || !session["pendingRequest"].is_null()
            || session["requests"]
                .as_array()
                .is_some_and(|requests| !requests.is_empty())
        {
            return None;
        }
        if let Some(at) = session["lastActivityAt"].as_i64()
            && row["checkpoint_at"] != at
        {
            // A newer live Codex delta is not a trusted checkpoint yet.
            // Save the durable position and wait for the turn proof.
            if row["engine"] != "codex" || at < row["checkpoint_at"].as_i64()? {
                return None;
            }
            idle = false;
        }
        idle &= session["state"] != "running";
    }
    Some(idle)
}

// Recheck the report against the original marker even if the last Codex
// turn has since advanced the device's observed activity timestamp.
fn fingerprint(row: &V, original_checkpoint: i64) -> String {
    hash(
        &json!([
            row["wid"],
            row["lead_key"],
            row["session_key"],
            original_checkpoint,
            row["privacy_epoch"],
            row["run_id"],
            row["worker_id"],
            row["task_id"],
            row["task_title"],
            row["assignment_id"],
            row["success_at"],
            row["result"],
            row["launch_json"],
            row["binding_id"],
            row["account_id"],
            row["conversation_generation"]
        ])
        .to_string(),
    )
}

fn visible_role(role: &str) -> &str {
    let role = role.trim();
    if role.chars().count() <= 64
        && role
            .chars()
            .all(|ch| ch.is_alphanumeric() || " ._()-".contains(ch))
    {
        role
    } else {
        ""
    }
}

fn previous_title(row: &V, masks: &Masks) -> Option<String> {
    if row["state"] != "available" || row["run_status"] != "finished" {
        return None;
    }
    let title = s(row, "task_title");
    let lower = title.to_ascii_lowercase();
    if ["private", "confidential", "隐私", "私密", "保密"]
        .iter()
        .any(|&marker| lower.contains(marker))
        || masks.contains(title)
    {
        return None;
    }
    ranking::short_title(title).filter(|short| !masks.contains(short))
}

// Neither the encrypted report nor any part of the launch envelope, session
// key, directory, account or device belongs in a CLI response or receipt.
fn item(row: &V, masks: Option<&Masks>) -> V {
    let role = visible_role(s(row, "role"));
    let area = s(row, "area");
    let parked = row["parked"] == true && row["run_status"] != "finished";
    compact(json!({
        "poolWorkerId":row["pool_id"], "state":row["state"], "engine":row["engine"],
        "parked":parked.then_some(true), "ready":row["state"]=="available" && !parked && !role.is_empty(),
        "pending":(row["pending"]==true).then_some(true),
        "role":(!role.is_empty()).then_some(role),
        "area":ranking::valid_area(area).then_some(area),
        "title":masks.and_then(|masks| previous_title(row,masks)),
        "lastSuccessAt":row["success_at"], "expiresAt":row["expires_at"]
    }))
}

impl<M> PgTx<M> {
    // A lead can come back much later. The deadline applies to evidence of
    // the device going idle, not to the first subsequent list or start.
    async fn team_pool_confirmations(
        &mut self,
        lead: &str,
        cipher: &WorkspaceCipher,
        now: i64,
    ) -> Result<Vec<V>> {
        let mut rows = rows!(
            self,
            "SELECT to_jsonb(v) FROM app.cli_team_pool_confirmations v
            WHERE v.wid=app.current_wid() AND v.lead_key=$1 AND v.expires_at>$2
              AND (v.confirmed OR v.deadline>$2)
            ORDER BY v.expires_at DESC,v.pool_id",
            lead,
            now
        );
        rows.retain(|row| {
            row["original_checkpoint_at"]
                .as_i64()
                .is_some_and(|at| row["fingerprint"] == fingerprint(row, at))
                && verified(row, cipher)
        });
        Ok(rows)
    }

    // Old rows did not record a privacy epoch or checkpoint. Only a workspace
    // with no privacy changes and an independently recorded end inside the
    // delivery window can establish both. A stopped worker alone proves neither.
    async fn team_pool_history(
        &mut self,
        lead: &str,
        cipher: &WorkspaceCipher,
        now: i64,
    ) -> Result<Vec<V>> {
        let rows = rows!(
            self,
            "SELECT to_jsonb(s) FROM app.cli_team_pool_sources s
            JOIN app.cli_turn_end e ON (e.wid,e.session_key)=(s.wid,s.session_key)
            WHERE s.wid=app.current_wid() AND s.lead_key=$1 AND s.run_status='finished'
              AND NOT s.parked AND s.pool_worker_id IS NULL AND s.reuse_mode IS NULL
              AND s.binding_id IS NULL AND s.privacy_epoch=0
              AND s.success_at>$2 AND s.finished_at>$2 AND s.finished_at BETWEEN s.success_at AND $3
              AND e.ended_at BETWEEN s.success_at AND s.finished_at
              AND s.checkpoint_at BETWEEN s.assigned_at AND e.ended_at
              AND NOT EXISTS (SELECT FROM app.cli_team_worker_pool p
                WHERE (p.wid,p.session_key)=(s.wid,s.session_key))
              AND EXISTS (SELECT FROM app.cli_team_dispatches d
                JOIN app.cli_team_deliveries x ON (x.wid,x.source)=(d.wid,d.start_op_id)
                JOIN app.cli_agent_ops o ON (o.wid,o.id)=(x.wid,x.op_id)
                WHERE (d.wid,d.worker_id)=(s.wid,s.worker_id) AND x.operation='start'
                  AND o.op='start' AND o.status='succeeded' AND o.session_key=s.session_key)
            ORDER BY s.success_at DESC,s.worker_id LIMIT 48",
            lead,
            now.saturating_sub(KEEP_MS),
            now
        );
        let mut history = Vec::new();
        for mut row in rows {
            let launch = parse(&row, "launch_json");
            if !launch.is_object()
                || launch.get("reuse").is_some()
                || !cipher
                    .decrypt(s(&row, "summary"))
                    .is_ok_and(|v| !v.trim().is_empty())
                || !verified(&row, cipher)
            {
                continue;
            }
            let id = pool_id(&row);
            if history.iter().any(|h: &V| h["pool_id"] == id)
                || one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.cli_team_worker_pool
                    WHERE wid=app.current_wid() AND id=$1",
                    &id
                ) == true
            {
                continue;
            }
            row["pool_id"] = id.into();
            row["state"] = "available".into();
            row["expires_at"] = row["success_at"]
                .as_i64()
                .ok_or(CoreError::Invalid)?
                .saturating_add(KEEP_MS)
                .into();
            history.push(row);
            if history.len() == LIMIT {
                break;
            }
        }
        Ok(history)
    }

    // Share the same workspace scope for titles and accepted summaries. Both the generic
    // read path and the command transaction can ask for previews.
    pub(super) async fn team_title_masks(
        &mut self,
        cipher: &WorkspaceCipher,
    ) -> Result<Option<Masks>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT v.id,s.ciphertext FROM app.vault_items v JOIN app.secrets s
             ON (s.wid,s.id)=(v.wid,v.secret_ref)
             WHERE v.wid=app.current_wid() AND v.deleted_at IS NULL",
        )
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut masks = Masks::default();
        for (id, body) in rows {
            let Ok(values) = VaultKey::open_with_cipher(cipher, &id, &body) else {
                return Ok(None);
            };
            masks.include(&values);
        }
        Ok(Some(masks))
    }

    pub(super) async fn team_pool_list(&mut self, c: &Command<'_>) -> Result<V> {
        let area = s(c.args(), "area").trim();
        let role = s(c.args(), "role").trim();
        if c.args().get("area").is_some() && !ranking::valid_area(area)
            || c.args().get("role").is_some() && (role.is_empty() || visible_role(role).is_empty())
        {
            return Ok(fail("请使用有效的模块和角色名称"));
        }
        let mut available = rows!(
            self,
            "SELECT jsonb_build_object(
                'pool_id',p.id,'state',p.state,'engine',s.engine,'role',s.role,'area',s.area,'task_title',s.task_title,
                'success_at',s.success_at,'expires_at',p.expires_at,'parked',s.parked,'run_status',s.run_status)
            FROM app.cli_team_worker_pool p JOIN app.cli_team_pool_sources s
              ON (s.wid,s.worker_id,s.lead_key,s.session_key,s.checkpoint_at,s.privacy_epoch)
                =(p.wid,p.source_worker_id,p.lead_key,p.session_key,p.checkpoint_at,p.privacy_epoch)
            WHERE p.wid=app.current_wid() AND p.lead_key=$1 AND NOT p.removed
              AND p.state='available' AND p.expires_at>$2 AND (s.parked OR s.run_status='finished')
            ORDER BY p.expires_at DESC,p.id LIMIT 12",
            &c.key,
            c.now
        );
        available.extend(self.team_pool_history(&c.key, c.cipher, c.now).await?);
        let mut waiting = Vec::new();
        for mut row in self
            .team_pool_confirmations(&c.key, c.cipher, c.now)
            .await?
        {
            match delivery_idle(c, &row) {
                Some(true) if row["confirmed"] == true => {
                    row["state"] = "available".into();
                    available.push(row);
                }
                Some(_) => {
                    row["state"] = "bound".into();
                    row["pending"] = true.into();
                    waiting.push(row);
                }
                None => {}
            }
        }
        available.sort_by(|a, b| {
            b["success_at"]
                .as_i64()
                .cmp(&a["success_at"].as_i64())
                .then_with(|| s(a, "pool_id").cmp(s(b, "pool_id")))
        });
        available.truncate(LIMIT);
        // This method also supplies the internal agents hint. Only explicit
        // candidate queries may receive a preview of the previous task.
        let explicit = c.call.command == "pool" && c.args()["action"] == "list"
            || c.call.command == "status" && c.args()["pool"] == true;
        let masks = if explicit
            && available
                .iter()
                .any(|v| v["run_status"] == "finished" && !s(v, "task_title").is_empty())
        {
            self.team_title_masks(c.cipher).await?
        } else {
            None
        };
        // A busy thread can have a later checkpoint. Show only the same
        // scoped metadata, so the lead can still remove it while it runs.
        let busy = rows!(
            self,
            "SELECT jsonb_build_object(
                'pool_id',p.id,'state',p.state,'engine',x.engine,'role',w.role,'area',w.area,
                'success_at',p.expires_at-$2::bigint,'expires_at',p.expires_at)
            FROM app.cli_team_worker_pool p JOIN app.cli_team_workers w
              ON (w.wid,w.id,w.session_key)=(p.wid,p.source_worker_id,p.session_key)
            JOIN app.cli_team_runs r ON (r.wid,r.id,r.lead_key)=(w.wid,w.run_id,p.lead_key)
            JOIN app.cli_team_pool_sessions l ON (l.wid,l.key)=(p.wid,p.lead_key)
            JOIN app.cli_team_pool_sessions x ON (x.wid,x.key)=(p.wid,p.session_key)
            JOIN app.sync_head h ON (h.wid,h.privacy_epoch)=(p.wid,p.privacy_epoch)
            WHERE p.wid=app.current_wid() AND p.lead_key=$1 AND NOT p.removed
              AND p.pending_assignment_id IS NULL AND p.state IN ('reserved','bound')
            ORDER BY p.updated_at DESC,p.id",
            &c.key,
            KEEP_MS
        );
        let pool: Vec<_> = available
            .iter()
            .chain(&waiting)
            .chain(&busy)
            .map(|row| item(row, masks.as_ref()))
            .filter(|v| {
                (c.call.command != "agents" || v["ready"] == true)
                    && (area.is_empty() || v["area"] == area)
                    && (role.is_empty() || v["role"] == role)
            })
            .collect();
        let text = if pool.is_empty() {
            "没有匹配的候选工人。".to_owned()
        } else {
            pool.iter()
                .map(|v| {
                    let state = match s(v, "state") {
                        "available" if v["parked"] == true => "等待本场收尾",
                        "available" if v["ready"] != true => "缺少角色",
                        "bound" if v["pending"] == true => "等待空闲确认",
                        "available" => "可用",
                        "reserved" => "已预留",
                        _ => "执行中",
                    };
                    [
                        s(v, "poolWorkerId"),
                        s(v, "engine"),
                        s(v, "role"),
                        s(v, "area"),
                        s(v, "title"),
                        state,
                    ]
                    .into_iter()
                    .filter(|x| !x.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ")
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        Ok(success(text, json!({"pool":pool})))
    }
}

impl PgWrite {
    pub(super) async fn team_pool(&mut self, c: &Command<'_>) -> Result<V> {
        let worker = s(c.args(), "worker");
        if c.args()["action"] != "remove"
            || !worker.starts_with('W')
            || !ranking::valid_selector(worker)
        {
            return Ok(fail("请使用 nex pool remove <候选编号>"));
        }
        self.team_pool_prepare(&c.key, c.cipher, c.now).await?;
        if exec!(self,"UPDATE app.cli_team_worker_pool SET removed=true,updated_at=$3,
                state=CASE WHEN state='available' OR pending_assignment_id IS NOT NULL THEN 'disabled' ELSE state END
            WHERE wid=app.current_wid() AND lead_key=$1 AND id=$2 AND state<>'disabled' AND NOT removed",
            &c.key,worker,c.now)==0 {
            return Ok(fail("找不到该候选工人"));
        }
        Ok(success(
            format!("已移除 {worker}。"),
            json!({"poolWorkerId":worker,"removed":true}),
        ))
    }

    pub(super) async fn team_pool_prepare(
        &mut self,
        lead: &str,
        cipher: &WorkspaceCipher,
        now: i64,
    ) -> Result<()> {
        let mut waiting = Vec::new();
        for row in self.team_pool_confirmations(lead, cipher, now).await? {
            if row["confirmed"] == true {
                exec!(
                    self,
                    "UPDATE app.cli_team_worker_pool p SET state='available',reserved_worker_id=NULL,
                      checkpoint_at=v.checkpoint_at,pending_assignment_id=NULL,pending_fingerprint=NULL,updated_at=$5
                    FROM app.cli_team_pool_confirmations v
                    WHERE p.wid=app.current_wid() AND p.lead_key=$1 AND p.id=$2 AND p.state='bound'
                      AND p.pending_assignment_id=$3 AND p.pending_fingerprint=$4 AND NOT p.removed
                      AND (v.wid,v.pool_id,v.assignment_id)=(p.wid,p.id,p.pending_assignment_id)
                      AND v.confirmed AND p.checkpoint_at=$6 AND v.checkpoint_at=$7 AND v.result=$8",
                    lead,
                    s(&row, "pool_id"),
                    s(&row, "assignment_id"),
                    s(&row, "fingerprint"),
                    now,
                    row["original_checkpoint_at"].as_i64(),
                    row["checkpoint_at"].as_i64(),
                    s(&row,"result")
                );
            } else {
                waiting.push(s(&row, "pool_id").to_owned());
            }
        }
        // Preserve either half of a delayed confirmation until its deadline.
        // Failed validation never releases an actual in-flight launch.
        exec!(self,"UPDATE app.cli_team_worker_pool SET state='disabled',updated_at=$2
            WHERE wid=app.current_wid() AND lead_key=$1 AND state='bound' AND pending_assignment_id IS NOT NULL
              AND NOT (id=ANY($3::text[]))",
            lead,now,waiting);
        for row in self.team_pool_history(lead, cipher, now).await? {
            self.team_pool_register(&row, now, false).await?;
        }
        self.team_pool_trim(lead, now).await
    }

    async fn team_pool_trim(&mut self, lead: &str, now: i64) -> Result<()> {
        // Reservation time and listing time do not count as delivery time.
        exec!(self,"WITH scoped AS (
              SELECT p.id,p.expires_at,nullif(btrim(s.role),'') IS NOT NULL AS eligible,
                p.expires_at<=$2 OR p.removed OR p.privacy_epoch<>h.privacy_epoch AS stale
              FROM app.cli_team_worker_pool p
              JOIN app.sync_head h ON h.wid=p.wid
              LEFT JOIN app.cli_team_pool_sources s
                ON (s.wid,s.worker_id,s.lead_key,s.session_key,s.checkpoint_at,s.privacy_epoch)
                  =(p.wid,p.source_worker_id,p.lead_key,p.session_key,p.checkpoint_at,p.privacy_epoch)
              WHERE p.wid=app.current_wid() AND p.lead_key=$1 AND p.state='available'),
            ranked AS (
              SELECT id,stale,row_number() OVER (ORDER BY stale,eligible DESC,expires_at DESC,id) AS n
              FROM scoped)
            UPDATE app.cli_team_worker_pool p SET state='disabled',updated_at=$2
            FROM ranked WHERE p.wid=app.current_wid() AND p.id=ranked.id AND p.state='available'
              AND (ranked.stale OR ranked.n>$3)",
            lead,now,LIMIT as i64);
        Ok(())
    }

    async fn team_pool_register(
        &mut self,
        row: &V,
        now: i64,
        pending: bool,
    ) -> Result<Option<String>> {
        let worker = s(row, "worker_id");
        let key = s(row, "session_key");
        let lead = s(row, "lead_key");
        let checkpoint = row["checkpoint_at"].as_i64().ok_or(CoreError::Invalid)?;
        let epoch = row["privacy_epoch"].as_i64().ok_or(CoreError::Invalid)?;
        let success_at = row["success_at"].as_i64().ok_or(CoreError::Invalid)?;
        if success_at <= now.saturating_sub(KEEP_MS)
            || success_at > now
            || pending && success_at < now.saturating_sub(CONFIRM_MS)
        {
            return Ok(None);
        }
        let expires = success_at.saturating_add(KEEP_MS);
        let assignment = pending.then(|| s(row, "assignment_id"));
        let proof = pending.then(|| fingerprint(row, checkpoint));
        let state = if pending { "bound" } else { "available" };
        let owner = pending.then_some(worker);
        if row["reuse_mode"] == "resume" {
            let id = s(row, "pool_worker_id");
            if !s(row, "binding_id").is_empty()
                && exec!(
                    self,
                    "UPDATE app.cli_team_worker_pool
                SET state=$10,reserved_worker_id=$11,source_worker_id=$4,checkpoint_at=$5,
                  pending_assignment_id=$12,pending_fingerprint=$13,
                  updated_at=$6,expires_at=$7
                WHERE wid=app.current_wid() AND id=$1 AND lead_key=$2 AND session_key=$3
                  AND state='bound' AND NOT removed AND reserved_worker_id=$4 AND pending_assignment_id IS NULL
                  AND privacy_epoch=$8 AND source_worker_id=$9 AND checkpoint_at<$5",
                    id,
                    lead,
                    key,
                    worker,
                    checkpoint,
                    now,
                    expires,
                    epoch,
                    s(row, "source_worker_id"),state,owner,assignment,proof
                ) == 1
            {
                return Ok(Some(id.to_owned()));
            }
            return Ok(None);
        }
        let id = pool_id(row);
        if exec!(self, "INSERT INTO app.cli_team_worker_pool
            (wid,id,lead_key,source_worker_id,session_key,checkpoint_at,privacy_epoch,updated_at,expires_at,
             state,reserved_worker_id,pending_assignment_id,pending_fingerprint)
            VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) ON CONFLICT DO NOTHING",
            &id,lead,worker,key,checkpoint,epoch,now,expires,state,owner,assignment,proof)==0 {
            return Ok(None);
        }
        exec!(
            self,
            "UPDATE app.cli_team_workers SET pool_worker_id=$2 WHERE wid=app.current_wid() AND id=$1",
            worker,
            &id
        );
        Ok(Some(id))
    }

    pub(super) async fn team_pool_disable(&mut self, worker: &str, now: i64) -> Result<()> {
        // An explicit stop after park or a worker handoff revokes the old
        // candidate (including its native session_key if pooled), but must
        // neither cancel nor steal a newer worker's outstanding operation.
        exec!(
            self,
            "UPDATE app.cli_team_worker_pool SET removed=true,updated_at=$2,
              state=CASE WHEN state='reserved' THEN state ELSE 'disabled' END
            WHERE wid=app.current_wid() AND state<>'disabled'
              AND (state='available' AND source_worker_id=$1 OR reserved_worker_id=$1
                   OR EXISTS(SELECT FROM app.cli_team_workers w
                             WHERE (w.wid,w.id)=(app.current_wid(),$1)
                               AND w.pool_worker_id=cli_team_worker_pool.id
                               AND w.session_key=cli_team_worker_pool.session_key
                               AND (cli_team_worker_pool.reserved_worker_id IS NULL
                                    OR cli_team_worker_pool.reserved_worker_id=$1)))",
            worker,
            now
        );
        Ok(())
    }

    pub(super) async fn team_pool_finish(&mut self, c: &Command<'_>) -> Result<()> {
        let run = c.run_id();
        for row in rows!(
            self,
            "SELECT to_jsonb(s) FROM app.cli_team_pool_deliveries s
            WHERE s.wid=app.current_wid() AND s.lead_key=$1 AND s.run_id=$2
              AND s.run_status='finished' AND NOT s.parked",
            &c.key,
            run
        ) {
            if verified(&row, c.cipher)
                && let Some(idle) = delivery_idle(c, &row)
            {
                self.team_pool_register(&row, c.now, !idle).await?;
            }
        }
        // A failed, removed or unverifiable binding cannot roll back to the
        // previous checkpoint. Never settle an unknown launch here.
        exec!(
            self,
            "UPDATE app.cli_team_worker_pool p SET state='disabled',updated_at=$2
            FROM app.cli_team_workers w WHERE p.wid=app.current_wid() AND p.state='bound'
              AND p.pending_assignment_id IS NULL
              AND (w.wid,w.id)=(p.wid,p.reserved_worker_id) AND w.run_id=$1",
            run,
            c.now
        );
        self.team_pool_prepare(&c.key, c.cipher, c.now).await
    }

    pub(super) async fn team_park(&mut self, c: &Command<'_>) -> Result<V> {
        let run = c.run_id();
        let name = s(c.args(), "worker");
        if run.is_empty() || c.run["status"] != "active" {
            return Ok(fail("当前没有进行中的协作"));
        }
        let w = self.team_worker(run, name).await?;
        let worker = s(&w, "id");
        if w["status"] != "active" || !w["review_replaced_by"].is_null() {
            return Ok(fail("该工人未在当前协作中执行任务"));
        }
        let row = one!(
            self,
            "SELECT to_jsonb(s) FROM app.cli_team_pool_sources s
            WHERE s.wid=app.current_wid() AND s.lead_key=$1 AND s.run_id=$2
              AND s.worker_id=$3 AND s.run_status='active' AND NOT s.parked",
            &c.key,
            run,
            worker
        );
        if row.is_null() || !verified(&row, c.cipher) || delivery_idle(c, &row) != Some(true) {
            return Ok(fail("工人尚未成功交付、仍有待办或会话不可用，无法释放名额"));
        }
        // Retiring a worker would cancel pending work and enqueue a device
        // stop. Park changes only the seat, leaving the report and gate intact.
        self.team_apply_run(&c.run, c.now, true).await?;
        if exec!(
            self,
            "UPDATE app.cli_team_workers SET status='stopped',parked=true,updated_at=$2
            WHERE wid=app.current_wid() AND id=$1 AND status='active' AND NOT parked",
            worker,
            c.now
        ) != 1
        {
            return Err(CoreError::Conflict);
        }
        let registered = self.team_pool_register(&row, c.now, false).await?;
        if registered.is_none() && row["reuse_mode"] == "resume" {
            self.team_pool_disable(worker, c.now).await?;
        }
        self.team_pool_prepare(&c.key, c.cipher, c.now).await?;
        // An older report may have fallen outside the lead's twelve places.
        let pool = one!(
            self,
            "SELECT to_jsonb(id) FROM app.cli_team_worker_pool
            WHERE wid=app.current_wid() AND lead_key=$1 AND source_worker_id=$2
              AND id=$3 AND state='available'",
            &c.key,
            worker,
            registered
        );
        Ok(success(
            format!("已释放 {name} 的名额，交付结果已保留。"),
            compact(
                json!({"runId":run,"worker":name,"status":"stopped","parked":true,"poolWorkerId":pool}),
            ),
        ))
    }
}
