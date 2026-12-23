import { createServer } from 'node:http';
import { mkdtempSync, rmSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { randomBytes } from 'node:crypto';
import { afterEach, describe, expect, it } from 'vitest';
import { createPersonalApp } from './index.ts';
import { startFakePersonalMemory } from './testing/fake-personal-memory.ts';
import { BRIDGE_ITEM_CHARS, bankFailing, bridgeFromEnvironment, projectKnowledge, projectQuery } from './hindsight-bridge.ts';
// Memory v2, the user's decision 4 (docs/plans/memory-v2.md section 8): in a private chat an assistant may read what the coding
// agents remember about one repository; never in a group chat, and nothing is written either way.
const closers = [];
afterEach(async () => { for (const close of closers.splice(0).reverse())
    await close(); });
async function fakeHindsight(results, status = 200, operations = []) {
    const requests = [];
    const server = createServer(async (request, response) => {
        let raw = '';
        for await (const chunk of request)
            raw += chunk;
        requests.push({ url: String(request.url), auth: String(request.headers.authorization ?? ''), body: raw ? JSON.parse(raw) : {} });
        if (String(request.url).includes('/banks/missing/')) {
            response.writeHead(404).end('{}');
            return;
        }
        if (String(request.url).includes('/operations')) {
            response.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify({ operations }));
            return;
        }
        response.writeHead(status, { 'Content-Type': 'application/json' }).end(JSON.stringify({ results }));
    });
    await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
    const address = server.address();
    if (!address || typeof address === 'string')
        throw new Error('Fixture failed');
    closers.push(() => new Promise((resolve) => { server.closeAllConnections(); server.close(() => resolve()); }));
    return { origin: `http://127.0.0.1:${address.port}`, requests };
}
describe('the read-only bridge to the coding agents\' memory', () => {
    it('is configured by two environment variables, and is off without them', () => {
        expect(bridgeFromEnvironment({})).toBeUndefined();
        expect(bridgeFromEnvironment({ NEX_HINDSIGHT_URL: 'http://127.0.0.1:28731' })).toBeUndefined();
        expect(bridgeFromEnvironment({ NEX_HINDSIGHT_URL: 'ftp://x', NEX_HINDSIGHT_API_KEY: 'k' })).toBeUndefined();
        expect(bridgeFromEnvironment({ NEX_HINDSIGHT_URL: 'http://u:p@x', NEX_HINDSIGHT_API_KEY: 'k' })).toBeUndefined();
        expect(bridgeFromEnvironment({ NEX_HINDSIGHT_URL: 'http://127.0.0.1:28731/', NEX_HINDSIGHT_API_KEY: ' k ' })).toEqual({ baseUrl: 'http://127.0.0.1:28731', apiKey: 'k' });
    });
    it('asks one project bank, returns short plain facts, and treats a project without a bank as knowing nothing', async () => {
        const long = '很长的事实'.repeat(200);
        const server = await fakeHindsight([
            { text: 'REF-ID: conversation:abc 发版前在备份副本上预演迁移 | When: 2026-12-06', type: 'world', mentioned_at: '2026-12-06T09:00:00Z' },
            { text: long, fact_type: 'experience' },
            { text: '  ', type: 'world' },
        ]);
        const settings = { baseUrl: server.origin, apiKey: 'tenant-key' };
        const items = await projectKnowledge(settings, 'nex_bot', '发版流程');
        expect(items[0]).toEqual({ text: '发版前在备份副本上预演迁移 | When: 2026-12-06', type: 'world', when: '2026-12-06' });
        expect(items[1].text).toHaveLength(BRIDGE_ITEM_CHARS + 1);
        expect(items[1].type).toBe('experience');
        expect(items).toHaveLength(2);
        expect(server.requests[0]).toMatchObject({ url: '/v1/default/banks/nex_bot/memories/recall', auth: 'Bearer tenant-key', body: { query: '发版流程', budget: 'low' } });
        expect(await projectKnowledge(settings, 'missing', '发版')).toEqual([]);
        await expect(projectKnowledge(settings, '../etc', '发版')).rejects.toThrow(/仓库名/);
        const broken = await fakeHindsight([], 500);
        await expect(projectKnowledge({ baseUrl: broken.origin, apiKey: 'k' }, 'nex_bot', '发版')).rejects.toThrow(/500/);
    }, 30000);
    it('tells a bank that stopped taking memories from one that works, and knows nothing of a project without a bank', async () => {
        const at = Date.parse('2026-12-06T10:00:00Z'), recent = (status, hours = 1) => ({ status, created_at: new Date(at - hours * 3_600_000).toISOString(), error_message: status === 'failed' ? "AuthenticationError: Error code: 401 - {'error': 'Invalid API key'}" : null });
        const broken = await fakeHindsight([], 200, [recent('failed'), recent('failed'), recent('failed'), recent('failed'), recent('failed', 30)]);
        expect(await bankFailing({ baseUrl: broken.origin, apiKey: 'k' }, 'nex_bot', at)).toEqual({ failing: true, error: "AuthenticationError: Error code: 401 - {'error': 'Invalid API key'}" });
        const working = await fakeHindsight([], 200, [recent('failed'), recent('failed'), recent('failed'), recent('completed'), recent('failed')]);
        expect(await bankFailing({ baseUrl: working.origin, apiKey: 'k' }, 'nex_bot', at)).toEqual({ failing: false });
        // Too few writes in the last day to judge.
        const quiet = await fakeHindsight([], 200, [recent('failed'), recent('failed', 30), recent('failed', 40), recent('failed', 50)]);
        expect(await bankFailing({ baseUrl: quiet.origin, apiKey: 'k' }, 'nex_bot', at)).toEqual({ failing: false });
        expect(await bankFailing({ baseUrl: broken.origin, apiKey: 'k' }, 'missing', at)).toBeUndefined();
        expect(await bankFailing({ baseUrl: broken.origin, apiKey: 'k' }, '未知项目', at)).toBeUndefined();
    }, 30000);
    it('reads `project:<仓库名> <问题>` and leaves every other query alone', () => {
        expect(projectQuery('发版流程')).toBeUndefined();
        expect(projectQuery('entry:abc')).toBeUndefined();
        expect(projectQuery('project:nex_bot 发版 流程')).toEqual({ project: 'nex_bot', question: '发版 流程' });
        for (const query of ['project:nex_bot', 'project:nex_bot ', 'project: 发版', 'project:../etc 发版', 'project:仓库 发版'])
            expect(() => projectQuery(query), query).toThrow(/仓库名/);
    });
    it('answers a `project:` query in a private chat from the project bank only, and refuses it in a group chat', async () => {
        const root = mkdtempSync(path.join(os.tmpdir(), 'nex-bridge-')), chat = await startFakePersonalMemory();
        const app = await createPersonalApp({ dir: root, key: randomBytes(32), token: 'synthetic-token', identity: false, memoryRuntime: false, hostDevice: false });
        closers.push(async () => { await app.close(); await chat.close(); if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith('nex-bridge-'))
            throw new Error('Unsafe cleanup'); rmSync(root, { recursive: true, force: true }); });
        app.store.saveConfig({ provider: 'openai', endpoint: chat.origin + '/v1', model: 'fixture-chat', apiKey: 'synthetic-only', contextWindow: 64000, maxOutputTokens: 4096 });
        clearInterval(app.runtime.memory.personal.timer);
        app.runtime.maintenanceIdle = 3_600_000;
        const asked = [];
        app.runtime.projectMemory = async (project, query) => { asked.push(`${project}:${query}`); return [{ text: '编码代理记得：发版前先预演迁移', type: 'world' }]; };
        const bot = app.store.createBot('合成助手');
        const finished = async (task) => { const until = Date.now() + 25000; while (app.store.get('SELECT status FROM tasks WHERE id=?', task)?.status !== 'succeeded') {
            if (Date.now() > until)
                throw new Error('Fixture timeout');
            await new Promise((resolve) => setTimeout(resolve, 30));
        } };
        chat.scripts.push({ action: 'memory.search', args: { query: 'project:nex_bot 发版流程' } }, '好的');
        await finished(String(app.agents.send(bot, '查一下发版流程', 'private-1').taskId));
        expect(asked).toEqual(['nex_bot:发版流程']);
        expect(JSON.stringify(chat.requests)).toContain('编码代理记得：发版前先预演迁移');
        chat.scripts.push({ action: 'memory.search', args: { query: 'project:nex_bot 发版流程' } }, '好的');
        const group = app.agents.send(bot, '群里问发版流程', 'public-1', undefined, { newConversation: true, audience: 'public' });
        await finished(String(group.taskId));
        expect(asked).toHaveLength(1);
        expect(JSON.stringify(chat.requests)).toContain('群聊中不能查询项目记忆');
    }, 60000);
});
