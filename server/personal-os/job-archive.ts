import { canonical, hash, id, isExternalGroupConversationSql, now, text, type CoreStore, type Row } from "./store.ts";
import { publicModelFailure } from "./model-errors.ts";
import type { JobStage } from "./jobs.ts";

const hour = 3600_000;
const retention: Partial<Record<JobStage, number>> = { failed: 24 * hour, blocked: 72 * hour, question: 168 * hour };
const record = (value: unknown) => value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : {};
type Target = { id: string; taskId: string; version: number };
type Receipt = { batchId: string; changed: Target[]; skipped: { id: string; reason: string }[] };
type Source = "manual" | "agent" | "auto";

// Share the same stage projection between the workspace, history, tools and the
// eligibility check inside a write transaction. Only the latest round can be archived.
const facts = `WITH facts AS (
  SELECT j.*, j.rowid AS seq, t.id task_id,t.status task_status,t.ended_at round_end,t.created_at started,
    r.id report_id,r.task_id reported_task,r.state,r.summary,r.question,r.waiting_for,r.automatic,r.message_id,r.created_at reported,
    d.status todo_status,d.version todo_version,d.task_id todo_task,
    a.archived_at,a.restored_at,a.batch_id,a.source archive_source,coalesce(a.version,0) version,
    EXISTS(SELECT 1 FROM memory_forgotten_tasks f WHERE f.task_id=r.task_id) hidden,
    EXISTS(SELECT 1 FROM tool_calls c JOIN approvals p ON p.tool_call_id=c.id WHERE c.task_id=t.id AND p.status='pending') pending,
    EXISTS(SELECT 1 FROM device_resource_leases l WHERE l.task_id=t.id) leased,
    s.merged_at split_merged,s.stopped_at split_stopped,
    CASE WHEN j.split_id IS NOT NULL THEN (SELECT v.id FROM transcript v WHERE v.conversation_id=j.conversation_id
      AND (v.source_key LIKE 'html:%' OR v.source_key LIKE 'image:%') ORDER BY v.created_at DESC,v.rowid DESC LIMIT 1) END visual_id,
    ${isExternalGroupConversationSql("j.conversation_id", "gp")} external_group,
    max(j.created_at,coalesce(j.progress_at,0),coalesce(t.created_at,0),coalesce(t.ended_at,0),coalesce(r.created_at,0),coalesce(j.stopped_at,0)) activity
  FROM agent_jobs j
  LEFT JOIN tasks t ON t.rowid=(SELECT q.rowid FROM tasks q WHERE q.conversation_id=j.conversation_id ORDER BY q.created_at DESC,q.rowid DESC LIMIT 1)
  LEFT JOIN agent_job_reports r ON r.rowid=(SELECT q.rowid FROM agent_job_reports q WHERE q.job_id=j.id ORDER BY q.created_at DESC,q.rowid DESC LIMIT 1)
  LEFT JOIN todos d ON d.id=j.todo_id AND d.deleted_at IS NULL
  LEFT JOIN job_splits s ON s.id=j.split_id
  LEFT JOIN job_archive_state a ON a.job_id=j.id AND a.task_id=t.id AND t.ended_at IS NOT NULL
  WHERE j.bot_id NOT IN (SELECT id FROM bots WHERE status='deleted')
), stages AS (
  SELECT *,CASE
    WHEN stopped_at IS NOT NULL OR task_status='cancelled' THEN 'stopped'
    WHEN task_id IS NOT NULL AND round_end IS NULL THEN CASE
      WHEN pending THEN 'approval'
      WHEN task_status IN ('needs_reconciliation','paused') THEN 'blocked'
      WHEN task_status='queued' THEN 'queued' ELSE 'running' END
    WHEN report_id IS NULL OR reported_task<>task_id THEN 'done'
    WHEN state='question' THEN 'question'
    WHEN state IN ('ready','dropped') AND todo_status='review' AND todo_task=task_id THEN 'review'
    WHEN state='ready' THEN 'done' ELSE state END stage
  FROM facts
), jobs AS (
  -- The merged answer already told the user about a part that failed, so it is not open work any more.
  SELECT *, (stage IN ('done','dropped','stopped') OR archived_at IS NOT NULL
    OR (stage IN ('failed','blocked') AND restored_at IS NULL AND coalesce(coalesce(split_merged,split_stopped)>=round_end,0))) history FROM stages
)`;

function project(row: Row, running: (taskId: string) => boolean) {
  const taskId = row.task_id == null ? null : String(row.task_id);
  const stage = (row.stage === "queued" && taskId && running(taskId) ? "running" : row.stage) as JobStage;
  const duration = retention[stage];
  const eligible = !!duration && row.round_end != null && !!row.message_id && !row.hidden && !row.pending && !row.leased
    && !row.waiting_for && row.task_status !== "needs_reconciliation" && row.task_status !== "paused"
    && !(row.todo_task === taskId && (row.todo_status === "review" || row.todo_status === "running"));
  const archivedAt = row.archived_at == null ? null : Number(row.archived_at);
  const canArchive = eligible && archivedAt === null;
  return {
    id: String(row.id), botId: String(row.bot_id), title: String(row.title), taskId, stage, originTaskId: row.origin_task_id,
    todoId: row.todo_id, todoVersion: row.todo_version == null ? null : Number(row.todo_version), todoStatus: row.todo_status,
    progress: row.progress, progressAt: row.progress_at,
    latestReport: row.report_id ? {
      id: String(row.report_id), state: String(row.state), summary: row.hidden ? "" : row.state === "failed" ? publicModelFailure(String(row.summary)) : String(row.summary),
      question: row.hidden ? null : row.question, waitingFor: row.waiting_for, automatic: row.automatic === 1, messageId: row.message_id, createdAt: Number(row.reported),
    } : null,
    createdAt: Number(row.created_at), endedAt: row.history ? Number(archivedAt ?? row.stopped_at ?? row.round_end ?? row.created_at) : null,
    activityAt: Number(row.activity), archivedAt, version: Number(row.version), canArchive,
    canRestore: archivedAt !== null && eligible,
    canStop: !row.history && ["running","queued","question","blocked"].includes(stage) && row.task_status !== "needs_reconciliation" && row.task_status !== "paused",
    externalGroup: row.external_group === 1,
    archiveAt: canArchive ? Math.max(Number(row.activity), Number(row.restored_at)) + duration! : null,
    splitId: row.split_id == null ? null : String(row.split_id), splitPosition: row.split_position == null ? null : Number(row.split_position),
    keptBotId: row.kept_bot_id == null ? null : String(row.kept_bot_id),
    visualId: row.hidden || row.visual_id == null ? null : String(row.visual_id),
    archiveBatchId: archivedAt === null ? null : String(row.batch_id), archiveSource: archivedAt === null ? null : row.archive_source,
  };
}

export class JobArchive {
  constructor(private readonly store: CoreStore, private readonly running: (taskId: string) => boolean) {}

  private query(where: string, ...params: (string | number)[]) {
    return this.store.all(`${facts} SELECT * FROM jobs WHERE ${where}`, ...params).map(row => project(row, this.running));
  }

  get(jobId: string) {
    const job = this.query("id=?", jobId)[0];
    if (!job) throw new Error("后台任务不存在");
    return job;
  }

  snapshot() {
    // Keep card metadata bounded while exposing history even for bots whose
    // closed jobs no longer fit in the workspace snapshot.
    const active = this.query("history=0 ORDER BY created_at DESC,seq DESC");
    const recent = this.query("history=1 AND NOT hidden ORDER BY created_at DESC,seq DESC LIMIT 50");
    const history = new Set(recent.map(job => job.botId));
    if (recent.length === 50) {
      for (const row of this.store.all(`${facts} SELECT DISTINCT bot_id FROM jobs
        WHERE bot_id NOT IN (SELECT value FROM json_each(?)) AND history=1 AND NOT hidden`, JSON.stringify([...history]))) {
        history.add(String(row.bot_id));
      }
    }
    return { jobs: [...active, ...recent].sort((a,b) => b.createdAt - a.createdAt), historyBotIds: [...history] };
  }

  parts(splitId: string) { return this.query("split_id=? ORDER BY split_position", splitId); }

  openFor(botId: string, legacyOnly: boolean) {
    return this.query(`bot_id=? AND history=0 AND (?=0 OR NOT EXISTS(SELECT 1 FROM agent_topic_children ch WHERE ch.conversation_id=jobs.conversation_id))
      ORDER BY created_at DESC,seq DESC`, botId, legacyOnly ? 1 : 0);
  }

  page(botId: string, args: Record<string, unknown>, topic?: string) {
    const scope = args.scope ?? "active";
    if (scope !== "active" && scope !== "history" && scope !== "all") throw new Error("任务范围无效");
    const number = (v: unknown, fallback: number) => {
      if (v == null) return fallback;
      if (!Number.isSafeInteger(Number(v)) || Number(v) < 0) throw new Error("任务分页或时间范围无效");
      return Number(v);
    };
    const limit = Math.min(50, Math.max(1,number(args.limit, 25))), offset = number(args.offset, 0);
    const stage = args.stage == null ? "" : text(args.stage, 24);
    const list = this.query(`bot_id=? AND NOT hidden AND (?='all' OR history=?) AND (?='' OR stage=?)
      AND activity>=? AND activity<? AND (?='' OR EXISTS(SELECT 1 FROM agent_topic_children ch WHERE ch.conversation_id=jobs.conversation_id AND ch.root_conversation_id=?))
      ORDER BY coalesce(archived_at,activity) DESC,seq DESC LIMIT ? OFFSET ?`,
      botId, scope, scope === "history" ? 1 : 0, stage, stage, number(args.since, 0), number(args.until, Number.MAX_SAFE_INTEGER),
      topic ?? "", topic ?? "", limit+1, offset);
    return { jobs: list.slice(0,limit), nextOffset: list.length > limit ? offset+limit : null };
  }

  // An accepted reply already establishes a new round. Clear the archive in the same transaction.
  onInput(jobId: string) {
    this.store.run("DELETE FROM job_archive_state WHERE job_id=?", jobId);
  }

  change(botId: string, action: "archive" | "restore", args: Record<string, unknown>, source: Source, clientId: string, messageId?: string, at = now()) {
    const requestKey = hash(canonical([botId, source, clientId]));
    const signature = hash(canonical([action, args.targets ?? null, args.batchId ?? null]));
    return this.store.transaction(() => {
      const prior = this.store.get("SELECT argument_hash,result_json FROM job_archive_batches WHERE request_key=?", requestKey);
      if (prior) {
        if (prior.argument_hash !== signature) throw new Error("任务操作标识冲突");
        return JSON.parse(String(prior.result_json)) as Receipt;
      }
      let input = args.targets;
      if (args.batchId != null) {
        if (action !== "restore" || input != null) throw new Error("撤销时请只指定归档批次");
        const batch = this.store.get("SELECT result_json FROM job_archive_batches WHERE id=? AND bot_id=? AND action='archive'", text(args.batchId,100), botId);
        if (!batch) throw new Error("找不到归档批次");
        input = (JSON.parse(String(batch.result_json)) as Receipt).changed;
      }
      if (!Array.isArray(input) || !input.length || input.length>100) throw new Error("每次请选择 1 至 100 项后台任务");
      const targets = input.map(value => {
        const item = record(value);
        if (!Number.isSafeInteger(item.version)) throw new Error("请刷新后台任务列表");
        return { id: text(item.id,100), taskId: text(item.taskId,100), version: Number(item.version) };
      });
      const ids = new Set(targets.map(t => t.id));
      if (ids.size !== targets.length) throw new Error("请勿重复选择任务");
      const current = this.query("bot_id=? AND id IN (SELECT value FROM json_each(?)) AND NOT hidden", botId, JSON.stringify([...ids]));
      if (current.length !== targets.length && args.batchId == null) throw new Error("后台任务不存在或无权操作");
      const receipt: Receipt = { batchId: id(), changed: [], skipped: [] };
      for (const target of targets) {
        const job = current.find(j => j.id === target.id);
        if (!job) {
          receipt.skipped.push({id:target.id,reason:"任务已移除"});
          continue;
        }
        const stale = job.taskId !== target.taskId || job.version !== target.version || (args.batchId != null && job.archiveBatchId !== args.batchId);
        const permitted = action === "archive" ? job.canArchive : job.canRestore;
        if (stale || !permitted || (source === "auto" && (job.archiveAt === null || job.archiveAt > at))) {
          receipt.skipped.push({ id: job.id, reason: stale ? "任务已变化" : "当前状态不允许" });
          continue;
        }
        const version = job.version + 1;
        this.store.run(`INSERT INTO job_archive_state(job_id,task_id,version,archived_at,restored_at,source,batch_id) VALUES(?,?,?,?,?,?,?)
          ON CONFLICT(job_id) DO UPDATE SET task_id=excluded.task_id,version=excluded.version,archived_at=excluded.archived_at,
          restored_at=excluded.restored_at,source=excluded.source,batch_id=excluded.batch_id`,
          job.id, job.taskId, version, action === "archive" ? at : null, action === "restore" ? at : null, source, receipt.batchId);
        receipt.changed.push({ ...target, version });
      }
      this.store.insert("job_archive_batches", { id: receipt.batchId, bot_id: botId, source, action, request_key: requestKey,
        argument_hash: signature, message_id: messageId ?? null, result_json: JSON.stringify(receipt), created_at: at });
      return receipt;
    });
  }

  sweep(at = now()) {
    let count = 0, cursor = 0;
    for (;;) {
      const rows = this.store.all(`${facts} SELECT * FROM jobs WHERE seq>? AND history=0 AND round_end IS NOT NULL
        AND stage IN ('failed','blocked','question') AND activity<=? ORDER BY seq LIMIT 100`,cursor,at-24*hour);
      if (!rows.length) break;
      cursor = Number(rows.at(-1)!.seq);
      const groups = new Map<string, Target[]>();
      for (const row of rows) {
        const job = project(row, this.running);
        if (job.archiveAt === null || job.archiveAt > at || !job.taskId) continue;
        const targets = groups.get(job.botId) ?? [];
        targets.push({id:job.id, taskId:job.taskId, version:job.version});
        groups.set(job.botId, targets);
      }
      for (const [botId,targets] of groups) count += this.change(botId,"archive",{targets},"auto",id(),undefined,at).changed.length;
    }
    return count;
  }
}
