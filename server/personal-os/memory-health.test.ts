import { mkdtempSync, rmSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { randomBytes } from 'node:crypto';
import { afterEach, describe, expect, it } from 'vitest';
import { createPersonalApp } from './index.ts';
import { id } from './store.ts';
import { EXTERNAL_INTERVAL_MS, HEALTH_INTERVAL_MS, memoryAlerts } from './memory-health.ts';

// Memory v2, step 3 (docs/plans/memory-v2.md section 7): conditions that need the owner are raised once as a todo.

type App = Awaited<ReturnType<typeof createPersonalApp>>;
const roots: Array<{ root: string; app: App }> = [];
async function fixture() {
  const root = mkdtempSync(path.join(os.tmpdir(), 'nex-health-'));
  const app = await createPersonalApp({ dir: root, key: randomBytes(32), token: 'synthetic-token', identity: false, memoryRuntime: false, hostDevice: false });
  clearInterval(app.runtime.memory.personal.timer);
  const bot = app.store.createBot('合成助手');
  roots.push({ root, app });
  return { app, bot };
}
afterEach(async () => {
  for (const { root, app } of roots.splice(0)) {
    await app.close();
    if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith('nex-health-')) throw new Error('Unsafe cleanup');
    rmSync(root, { recursive: true, force: true });
  }
});
const DAY = 86_400_000;
function usage(app: App, bot: string, purpose: string, status: string, n: number, taskId: string | null = 'task-x', at = Date.now()) {
  for (let i = 0; i < n; i++) app.store.run('INSERT INTO assistant_usage(id,bot_id,task_id,purpose,model,status,reserved_tokens,created_at) VALUES(?,?,?,?,?,?,?,?)', id(), bot, taskId, purpose, 'fixture', status, 10, at);
}
const keys = (app: App, at = Date.now()) => memoryAlerts(app.store, at).map((alert) => alert.key);

describe('memory health', () => {
  it('finds nothing on a fresh installation', async () => {
    const { app } = await fixture();
    expect(keys(app)).toEqual([]);
  }, 60000);

  it('raises a step failing three times in a row, a degraded recall, and summaries that mostly fail, each above its threshold only', async () => {
    const { app, bot } = await fixture();
    app.store.run('INSERT INTO assistant_memory_steps(bot_id,step,failures,next_at,error,updated_at) VALUES(?,?,?,?,?,?)', bot, 'retain', 2, Date.now() + DAY, 'retain: 模型服务返回 401', Date.now());
    usage(app, bot, 'embed', 'succeeded', 3); usage(app, bot, 'embed', 'failed', 1);
    usage(app, bot, 'cli-session-summary', 'succeeded', 5, null); usage(app, bot, 'cli-session-summary', 'invalid', 5, null);
    // Two failures, four query embeddings, half the summaries: none of them is enough yet.
    expect(keys(app)).toEqual([]);
    app.store.run('UPDATE assistant_memory_steps SET failures=3 WHERE bot_id=?', bot);
    usage(app, bot, 'embed', 'failed', 1);
    usage(app, bot, 'cli-session-summary', 'invalid', 1, null);
    // Background embeddings (no task) do not count as recall.
    usage(app, bot, 'rerank', 'failed', 9, null);
    const alerts = memoryAlerts(app.store);
    expect(alerts.map((alert) => alert.key)).toEqual([`step:${bot}:retain`, 'recall:embed', 'summaries']);
    expect(alerts[0].title).toContain('合成助手'); expect(alerts[0].detail).toContain('模型服务返回 401');
    // An old failure is outside the hour.
    expect(keys(app, Date.now() + 2 * 3_600_000)).not.toContain('recall:embed');
  }, 60000);

  it('raises an extraction that has stalled for a day while memory is on', async () => {
    const { app, bot } = await fixture();
    // Turning memory on needs a model; nothing here calls it.
    app.store.saveConfig({ provider: 'openai', endpoint: 'http://127.0.0.1:9/v1', model: 'fixture-chat', apiKey: 'synthetic-only', contextWindow: 64000, maxOutputTokens: 4096 });
    const settings = app.runtime.memory.personal.settings(bot);
    app.runtime.memory.personal.save(bot, { version: settings.version, enabled: true, model: 'fixture-memory', dailyBudget: 100000 });
    app.agents.publish(bot, 'user', 'message', '两天前说的话', 'old-' + id(), null, null, Date.now() - 2 * DAY);
    // Imported stock history is never extracted, so it is not waiting.
    app.agents.publish(bot, 'assistant', 'message', '历史行情', 'stock-history:' + id(), null, null, Date.now() - 2 * DAY);
    expect(keys(app)).toEqual([`stalled:${bot}`]);
    usage(app, bot, 'retain', 'succeeded', 1, null);
    expect(keys(app)).toEqual([]);
  }, 60000);

  it('raises each condition once as a todo of the owner, and again only after it cleared', async () => {
    const { app, bot } = await fixture();
    const health = app.runtime.memory.personal.health!;
    const notices = () => app.store.all("SELECT t.id,t.title,t.priority,t.bot_id,t.undated,e.label FROM todos t JOIN todo_events e ON e.todo_id=t.id ORDER BY t.created_at");
    const start = Date.now();
    expect(health.check(start)).toEqual([]);
    app.store.run('INSERT INTO assistant_memory_steps(bot_id,step,failures,next_at,error,updated_at) VALUES(?,?,?,?,?,?)', bot, 'consolidate', 4, start + DAY, '主题格式无效', start);
    // Within ten minutes of the last check nothing is looked at.
    expect(health.check(start + 1000)).toEqual([]);
    expect(health.check(start + HEALTH_INTERVAL_MS)).toEqual([`step:${bot}:consolidate`]);
    expect(notices()).toEqual([expect.objectContaining({ title: '记忆整理连续失败：合成助手', priority: '高', bot_id: null, undated: 1, label: 'NexBot 提醒' })]);
    // Still failing: no second todo.
    expect(health.check(start + 2 * HEALTH_INTERVAL_MS)).toEqual([]);
    expect(notices()).toHaveLength(1);
    // Cleared, then failing again: a new todo.
    app.store.run('DELETE FROM assistant_memory_steps WHERE bot_id=?', bot);
    expect(health.check(start + 3 * HEALTH_INTERVAL_MS)).toEqual([]);
    expect(app.store.get('SELECT cleared_at FROM memory_alerts WHERE key=?', `step:${bot}:consolidate`)?.cleared_at).toBe(start + 3 * HEALTH_INTERVAL_MS);
    app.store.run('INSERT INTO assistant_memory_steps(bot_id,step,failures,next_at,error,updated_at) VALUES(?,?,?,?,?,?)', bot, 'consolidate', 3, start + DAY, '主题格式无效', start);
    expect(health.check(start + 4 * HEALTH_INTERVAL_MS)).toEqual([`step:${bot}:consolidate`]);
    expect(notices()).toHaveLength(2);
  }, 60000);

  it('raises what the hourly look outside Core found (a Hindsight bank that stopped taking memories) the same way', async () => {
    const { app } = await fixture();
    const health = app.runtime.memory.personal.health!;
    let asked = 0;
    health.external = async () => { asked++; return [{ key: 'hindsight:nex_bot', title: '编码代理的记忆写不进去：nex_bot', detail: '最近一天的写入大多失败' }]; };
    const start = Date.now();
    await health.watch(start);
    expect(health.check(start)).toEqual(['hindsight:nex_bot']);
    expect(app.store.get("SELECT title FROM todos WHERE title LIKE '编码代理%'")?.title).toBe('编码代理的记忆写不进去：nex_bot');
    // Asked at most hourly.
    await health.watch(start + 10 * 60_000);
    expect(asked).toBe(1);
    health.external = async () => { asked++; return []; };
    await health.watch(start + EXTERNAL_INTERVAL_MS);
    expect(asked).toBe(2);
    expect(health.check(start + EXTERNAL_INTERVAL_MS)).toEqual([]);
    expect(app.store.get('SELECT cleared_at FROM memory_alerts WHERE key=?', 'hindsight:nex_bot')?.cleared_at).toBe(start + EXTERNAL_INTERVAL_MS);
  }, 60000);
});
