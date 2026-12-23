import { mkdtempSync, rmSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { randomBytes } from 'node:crypto';
import { afterEach, describe, expect, it } from 'vitest';
import { createPersonalApp } from './index.ts';
import { id } from './store.ts';
import { EXTERNAL_INTERVAL_MS, HEALTH_INTERVAL_MS, memoryAlerts } from './memory-health.ts';
const roots = [];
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
        if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith('nex-health-'))
            throw new Error('Unsafe cleanup');
        rmSync(root, { recursive: true, force: true });
    }
});
const DAY = 86_400_000;
function usage(app, bot, purpose, status, n, taskId = 'task-x', at = Date.now()) {
    for (let i = 0; i < n; i++)
        app.store.run('INSERT INTO assistant_usage(id,bot_id,task_id,purpose,model,status,reserved_tokens,created_at) VALUES(?,?,?,?,?,?,?,?)', id(), bot, taskId, purpose, 'fixture', status, 10, at);
}
const keys = (app, at = Date.now()) => memoryAlerts(app.store, at).map((alert) => alert.key);
describe('memory health', () => {
    it('finds nothing on a fresh installation', async () => {
        const { app } = await fixture();
        expect(keys(app)).toEqual([]);
    }, 60000);
    it('raises a step failing three times in a row, a degraded recall, and summaries that mostly fail, each above its threshold only', async () => {
        const { app, bot } = await fixture();
        app.store.run('INSERT INTO assistant_memory_steps(bot_id,step,failures,next_at,error,updated_at) VALUES(?,?,?,?,?,?)', bot, 'retain', 2, Date.now() + DAY, 'retain: 模型服务返回 401', Date.now());
        usage(app, bot, 'embed', 'succeeded', 3);
        usage(app, bot, 'embed', 'failed', 1);
        usage(app, bot, 'cli-session-summary', 'succeeded', 5, null);
        usage(app, bot, 'cli-session-summary', 'invalid', 5, null);
        // Two failures, four query embeddings, half the summaries: none of them is enough yet.
        expect(keys(app)).toEqual([]);
        app.store.run('UPDATE assistant_memory_steps SET failures=3 WHERE bot_id=?', bot);
        usage(app, bot, 'embed', 'failed', 1);
        usage(app, bot, 'cli-session-summary', 'invalid', 1, null);
        // Background embeddings (no task) do not count as recall.
        usage(app, bot, 'rerank', 'failed', 9, null);
        const alerts = memoryAlerts(app.store);
        expect(alerts.map((alert) => alert.key)).toEqual([`step:${bot}:retain`, 'recall:embed', 'summaries']);
        expect(alerts[0].title).toContain('合成助手');
        expect(alerts[0].detail).toContain('模型服务返回 401');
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
        const health = app.runtime.memory.personal.health;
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
        const health = app.runtime.memory.personal.health;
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
    it('alerts on a project whose coding sessions keep failing or wait over 24h without recent success, only when memory is on', async () => {
        const { app, bot } = await fixture();
        const nowAt = Date.now();
        app.store.run('INSERT INTO cli_agent_sessions(key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,hidden,first_seen_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)', 'dev:claude:s1', 'dev', 'claude', 's1', 'c', '/proj/nex_bot', '可见会话', 'idle', nowAt, 0, nowAt, nowAt);
        app.store.run('INSERT INTO cli_agent_sessions(key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,hidden,first_seen_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)', 'dev:claude:hidden', 'dev', 'claude', 'hidden', 'c', '/proj/nex_bot', '隐藏会话', 'idle', nowAt, 1, nowAt, nowAt);
        // Hidden turn and unfinished turn must not trigger stalled alert.
        app.store.run('INSERT INTO cli_agent_turns(session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at) VALUES(?,?,?,?,?,?,?)', 'dev:claude:hidden', 't-hidden', nowAt - 2 * DAY, nowAt - 2 * DAY, 'end', app.store.encrypt('{}'), nowAt);
        app.store.run('INSERT INTO cli_agent_turns(session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at) VALUES(?,?,?,?,?,?,?)', 'dev:claude:s1', 't-open', nowAt - 2 * DAY, null, 'open', app.store.encrypt('{}'), nowAt);
        app.store.run("INSERT INTO matter_state(project_key,failures) VALUES('nex_bot',3)");
        // Memory off: no NexAgent alerts.
        expect(keys(app, nowAt)).toEqual([]);
        // Turn memory on: failures>=3 triggers nexagent:failures, hidden/open turns still do not trigger nexagent:stalled.
        app.store.saveConfig({ provider: 'openai', endpoint: 'http://127.0.0.1:9/v1', model: 'fixture-chat', apiKey: 'synthetic-only', contextWindow: 64000, maxOutputTokens: 4096 });
        const settings = app.runtime.memory.personal.settings(bot);
        app.runtime.memory.personal.save(bot, { version: settings.version, enabled: true, model: 'fixture-memory', dailyBudget: 100000 });
        expect(keys(app, nowAt)).toEqual(['nexagent:failures']);
        // Two failures is below threshold; add a >24h ended visible turn -> triggers nexagent:stalled and names the project.
        app.store.run("UPDATE matter_state SET failures=2 WHERE project_key='nex_bot'");
        app.store.run('INSERT INTO cli_agent_turns(session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at) VALUES(?,?,?,?,?,?,?)', 'dev:claude:s1', 't-old', nowAt - 2 * DAY, nowAt - 25 * 3_600_000, 'end', app.store.encrypt('{}'), nowAt);
        const stalledAlerts = memoryAlerts(app.store, nowAt);
        expect(stalledAlerts.map((a) => a.key)).toEqual(['nexagent:stalled']);
        expect(stalledAlerts[0].detail).toContain('nex_bot');
        // A succeeded nexagent-matters call within 6 hours means backlog is draining -> no alert.
        usage(app, bot, 'nexagent-matters', 'succeeded', 1, null, nowAt - 2 * 3_600_000);
        expect(keys(app, nowAt)).toEqual([]);
        // Older than 6 hours without success -> alerts again.
        app.store.run("UPDATE assistant_usage SET created_at=? WHERE purpose='nexagent-matters'", nowAt - 7 * 3_600_000);
        expect(keys(app, nowAt)).toEqual(['nexagent:stalled']);
        // Advancing covered_until past the old turn clears the alert.
        app.store.run("UPDATE matter_state SET covered_until=?,covered_turn='t-old' WHERE project_key='nex_bot'", nowAt - 25 * 3_600_000);
        expect(keys(app, nowAt)).toEqual([]);
    }, 60000);
});
