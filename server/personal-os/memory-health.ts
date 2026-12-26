import { MATTER_PURPOSE, matterProjects, matterState } from './matter-builder.ts';
import { DAILY, projectBooks, projectResolver } from './matter-projects.ts';
import { visibleTurn } from './matters.ts';
import { now, type CoreStore } from './store.ts';

// Memory health (docs/plans/memory-v2.md section 7). On 2026-12-06 three failures had gone unnoticed for days or weeks: the
// recall's query embedding timing out six times in ten, session summaries ending invalid 95 % of the time, and (outside Core)
// Hindsight writing nothing for three weeks. Each condition here is checked every ten minutes from the memory pump and raised
// once, as a todo in the owner's inbox (every client shows it); it is raised again only after it has cleared.

export interface MemoryAlert { key: string; title: string; detail: string }
export const HEALTH_INTERVAL_MS = 10 * 60_000;
const HOUR = 3_600_000, DAY = 86_400_000;
/** A background step failing this many times in a row. */
export const STEP_FAILURES = 3;
/** Query-time embedding or rerank failing more than this share of at least DEGRADED_MIN_CALLS calls in the last hour. */
export const DEGRADED_SHARE = 0.2;
export const DEGRADED_MIN_CALLS = 5;
/** Session summaries ending invalid more than this share of at least SUMMARY_MIN_CALLS calls in a day. */
export const SUMMARY_INVALID_SHARE = 0.5;
export const SUMMARY_MIN_CALLS = 10;

/** The conditions that need the owner now. */
export function memoryAlerts(store: CoreStore, at = now()): MemoryAlert[] {
  const alerts: MemoryAlert[] = [];
  const name = (bot: unknown) => String(store.get('SELECT name FROM bots WHERE id=?', String(bot))?.name ?? bot);
  // A background step that keeps failing (its own backoff keeps it from running more often).
  for (const row of store.all("SELECT s.bot_id,s.step,s.failures,s.error FROM assistant_memory_steps s JOIN bots b ON b.id=s.bot_id WHERE b.status='active' AND s.failures>=? ORDER BY s.bot_id,s.step", STEP_FAILURES)) {
    alerts.push({ key: `step:${row.bot_id}:${row.step}`, title: `记忆整理连续失败：${name(row.bot_id)}`, detail: `「${row.step}」步骤已连续失败 ${row.failures} 次，最近的错误：${String(row.error ?? '未知').slice(0, 200)}` });
  }
  // Recall degraded: the query's embedding or the rerank of a task failing.
  for (const [purpose, label] of [['embed', '查询向量'], ['rerank', '重排']] as const) {
    const calls = store.get("SELECT COUNT(*) n,COALESCE(SUM(CASE WHEN status='failed' THEN 1 ELSE 0 END),0) failed FROM assistant_usage WHERE purpose=? AND task_id IS NOT NULL AND created_at>=?", purpose, at - HOUR)!;
    const total = Number(calls.n), failed = Number(calls.failed);
    if (total >= DEGRADED_MIN_CALLS && failed / total > DEGRADED_SHARE) alerts.push({ key: `recall:${purpose}`, title: `记忆召回降级：${label}失败`, detail: `最近一小时 ${total} 次${label}请求中有 ${failed} 次失败，失败时召回只能用关键词检索。请检查 Mac 上的向量与重排服务。` });
  }
  // Extraction stalled: memory on, a message waiting for more than a day, and nothing extracted for a day.
  if (store.get('SELECT enabled FROM workspace_memory_settings WHERE id=1')?.enabled) {
    for (const settings of store.all("SELECT s.bot_id,s.cursor_seq FROM assistant_memory_settings s JOIN bots b ON b.id=s.bot_id WHERE s.enabled=1 AND b.status='active'")) {
      const first = store.get("SELECT MIN(created_at) n FROM visible_agent_messages WHERE bot_id=? AND seq>? AND role IN ('user','assistant','peer') AND source_key NOT LIKE 'stock-history:%'", settings.bot_id, settings.cursor_seq)?.n;
      if (first === null || first === undefined || at - Number(first) < DAY) continue;
      const last = Number(store.get("SELECT COALESCE(MAX(created_at),0) n FROM assistant_usage WHERE bot_id=? AND purpose='retain' AND status='succeeded'", settings.bot_id)!.n);
      if (at - last >= DAY) alerts.push({ key: `stalled:${settings.bot_id}`, title: `记忆提取停滞：${name(settings.bot_id)}`, detail: '有超过一天的新对话还没有提取成长期记忆，最近一天也没有成功的提取。请检查记忆模型配置与服务状态。' });
    }
    // Matter pages of the coding sessions: a project failing in a row, or a turn waiting over 24h without a succeeded call in 6h.
    const projects = [...matterProjects(store)].filter(([, sessions]) => sessions.length).map(([key, sessions]) => ({ sessions, state: matterState(store, key) }));
    const names = (folders: typeof projects) => {
      const resolve = projectResolver(store), books = new Map(projectBooks(store).map((book) => [book.key, book.name]));
      return [...new Set(folders.map(({ sessions }) => {
        const row = store.get('SELECT device_id,cwd,repo_root FROM cli_agent_sessions WHERE key=?', sessions[0]), key = resolve(row?.cwd, row?.repo_root, row?.device_id) ?? DAILY;
        return books.get(key) ?? key;
      }))].join('、');
    };
    const failing = projects.filter(({ state }) => Number(state.failures) >= STEP_FAILURES);
    if (failing.length) {
      alerts.push({
        key: 'nexagent:failures',
        title: '编码会话整理连续失败',
        detail: `以下项目的编码会话已连续 ${STEP_FAILURES} 次没有整理成功：${names(failing)}。请检查记忆模型配置与服务状态。`,
      });
    }
    const lastMatter = Number(store.get("SELECT COALESCE(MAX(created_at),0) n FROM assistant_usage WHERE purpose=? AND status='succeeded'", MATTER_PURPOSE)!.n);
    const stalled = at - lastMatter < 6 * HOUR ? [] : projects.filter(({ sessions, state }) => store.get(`SELECT 1 FROM cli_agent_turns t JOIN cli_agent_sessions s ON s.key=t.session_key
      WHERE ${visibleTurn} AND t.session_key IN (SELECT value FROM json_each(?)) AND (t.ended_at,t.turn_id)>(?,?) AND t.ended_at<=? LIMIT 1`,
      JSON.stringify(sessions), state.covered_until, state.covered_turn, at - DAY));
    if (stalled.length) {
      alerts.push({
        key: 'nexagent:stalled',
        title: '编码会话整理停滞',
        detail: `以下项目有超过一天的编码会话还没有整理，且最近 6 小时没有成功的整理：${names(stalled)}。请检查记忆模型配置与服务状态。`,
      });
    }
  }
  // Session summaries that mostly end without a usable answer.
  const summaries = store.get("SELECT COUNT(*) n,COALESCE(SUM(CASE WHEN status='invalid' THEN 1 ELSE 0 END),0) invalid FROM assistant_usage WHERE purpose='cli-session-summary' AND created_at>=?", at - DAY)!;
  const total = Number(summaries.n), invalid = Number(summaries.invalid);
  if (total >= SUMMARY_MIN_CALLS && invalid / total > SUMMARY_INVALID_SHARE) alerts.push({ key: 'summaries', title: '会话摘要多数没有生成', detail: `最近一天 ${total} 次会话摘要中有 ${invalid} 次没有正常结束。请检查摘要模型的输出上限与超时。` });
  return alerts;
}

/** How often conditions outside Core (the coding agents' Hindsight) are asked about. */
export const EXTERNAL_INTERVAL_MS = 60 * 60_000;

/** Raises new alerts through `raise` (which returns the todo it made) and notes the ones that cleared; at most every ten minutes. */
export class MemoryHealth {
  private checkedAt = 0;
  private watchedAt = 0;
  private outside: MemoryAlert[] = [];
  /** Conditions outside Core, asked at most hourly by `watch` (index.ts wires the Hindsight banks of the projects in use). */
  external?: () => Promise<MemoryAlert[]>;
  constructor(readonly store: CoreStore, readonly raise: (alert: MemoryAlert) => string | undefined) {}
  /** Asks the outside conditions again, at most hourly; the next `check` raises what they found. */
  async watch(at = now()): Promise<void> {
    if (!this.external || at - this.watchedAt < EXTERNAL_INTERVAL_MS) return;
    this.watchedAt = at;
    try { this.outside = await this.external(); } catch { /* the last answer stands until the next hour */ }
  }
  /** The keys raised by this check. */
  check(at = now()): string[] {
    if (at - this.checkedAt < HEALTH_INTERVAL_MS) return [];
    this.checkedAt = at;
    const alerts = [...memoryAlerts(this.store, at), ...this.outside], raised: string[] = [];
    for (const alert of alerts) {
      if (this.store.get('SELECT 1 n FROM memory_alerts WHERE key=? AND cleared_at IS NULL', alert.key)) continue;
      const todo = this.raise(alert);
      this.store.run('INSERT INTO memory_alerts(key,todo_id,raised_at,cleared_at) VALUES(?,?,?,NULL) ON CONFLICT(key) DO UPDATE SET todo_id=excluded.todo_id,raised_at=excluded.raised_at,cleared_at=NULL', alert.key, todo ?? null, at);
      raised.push(alert.key);
    }
    this.store.run('UPDATE memory_alerts SET cleared_at=? WHERE cleared_at IS NULL AND key NOT IN (SELECT value FROM json_each(?))', at, JSON.stringify(alerts.map((alert) => alert.key)));
    return raised;
  }
}
