import { mkdtempSync, rmSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { randomBytes } from 'node:crypto';
import { afterEach, describe, expect, it } from 'vitest';
import { createServer } from 'node:http';
import { createPersonalApp } from './index.ts';
import { startFakeModel } from '../runtime/pi/p0/fake-model.ts';
import { resolveReasoning } from './reasoning.ts';
const token = 'synthetic-connections-token';
const owned = [];
afterEach(async () => {
    for (const fixture of owned.splice(0)) {
        await fixture.app?.close();
        for (const model of fixture.models)
            await model.close();
        if (path.dirname(fixture.root) !== os.tmpdir() || !path.basename(fixture.root).startsWith('nex-connections-'))
            throw new Error('Unsafe fixture cleanup');
        rmSync(fixture.root, { recursive: true, force: true });
    }
});
async function fixture() {
    const root = mkdtempSync(path.join(os.tmpdir(), 'nex-connections-')), key = randomBytes(32);
    const first = await startFakeModel(), second = await startFakeModel();
    const entry = { root, models: [first, second] };
    owned.push(entry);
    const open = async () => {
        entry.app = await createPersonalApp({ dir: root, key, token, identity: false, memoryRuntime: false, hostDevice: false, modelCatalog: { fetchDisabled: true, readSnapshot: () => undefined, log: () => { } } });
        clearInterval(entry.app.runtime.memory.personal.timer);
        return entry.app;
    };
    const app = await open();
    const request = async (route, data) => {
        const response = await fetch(entry.app.origin + '/api/' + route, { headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${token}` }, ...(data === undefined ? {} : { method: 'POST', body: JSON.stringify(data) }) });
        const body = await response.json();
        if (!response.ok)
            throw new Error(body.error ?? `HTTP ${response.status}`);
        return body;
    };
    const state = () => request('state');
    return { root, app, first, second, request, state, get app_() { return entry.app; }, async reopen() { await entry.app.close(); return open(); } };
}
const wait = async (done, ms = 15000) => { const end = Date.now() + ms; while (!done()) {
    if (Date.now() > end)
        throw new Error('timed out');
    await new Promise(resolve => setTimeout(resolve, 25));
} };
describe('Model providers (供应商)', () => {
    it('keeps the legacy single connection as the default provider and its API working', async () => {
        const f = await fixture();
        await f.request('config', { provider: 'openai', endpoint: f.first.origin + '/v1', model: 'first-model', apiKey: 'synthetic-first' });
        const state = await f.state();
        expect(state.config).toMatchObject({ id: 'default', provider_id: 'openai', endpoint: f.first.origin + '/v1', default_model: 'first-model', configured: 1 });
        expect(state.connections).toEqual([expect.objectContaining({ id: 'default', provider: 'openai', defaultModel: 'first-model', isDefault: true, enabled: true, configured: true })]);
        expect(f.app.store.get("SELECT id FROM secrets WHERE id='model-key'")).toBeTruthy();
        // An older client's bots/model (provider + endpoint, no connectionId) still works against it.
        const bot = f.app.store.createBot('合成助手');
        await f.request('bots/model', { id: bot, model: 'first-other', provider: 'openai', endpoint: f.first.origin + '/v1', version: 0 });
        expect(f.app.store.modelConfig(bot)).toMatchObject({ connectionId: 'default', model: 'first-other', apiKey: 'synthetic-first', reasoning: 'high', imageInput: true });
    });
    it('upgrades a single-connection database without changing its rows', async () => {
        const f = await fixture();
        await f.request('config', { provider: 'anthropic', endpoint: f.first.origin, model: 'legacy-model', apiKey: 'synthetic-legacy' });
        const bot = f.app.store.createBot('合成助手');
        await f.request('bots/model', { id: bot, model: 'legacy-chosen', provider: 'anthropic', endpoint: f.first.origin, version: 0 });
        // Turn the database back into v44: no provider columns, no options table, no reasoning column, no migration row.
        const db = f.app.store;
        db.run('DELETE FROM schema_migrations WHERE version IN (45,46)');
        db.run('DROP TABLE model_display_names');
        for (const column of ['enabled', 'is_default', 'sort_order'])
            db.run(`ALTER TABLE model_connections DROP COLUMN ${column}`);
        db.run('DROP TABLE model_options');
        db.run('ALTER TABLE agent_model_settings DROP COLUMN reasoning');
        const before = { connection: db.get("SELECT id,display_name,provider_id,endpoint,credential_ref,default_model,status,version FROM model_connections"), selection: db.get('SELECT * FROM agent_model_settings') };
        const app = await f.reopen();
        expect(app.store.get('SELECT version FROM schema_migrations WHERE version=45')).toBeTruthy();
        expect(app.store.get("SELECT id,display_name,provider_id,endpoint,credential_ref,default_model,status,version FROM model_connections")).toEqual(before.connection);
        expect(app.store.get('SELECT bot_id,provider,endpoint,model,version FROM agent_model_settings')).toEqual(before.selection);
        expect(app.store.defaultConnection()?.id).toBe('default');
        expect(app.store.modelConfig(bot)).toMatchObject({ connectionId: 'default', provider: 'anthropic', model: 'legacy-chosen', apiKey: 'synthetic-legacy' });
    });
    it('adds, edits, makes default and removes providers, each with its own key', async () => {
        const f = await fixture();
        await f.request('config', { provider: 'openai', endpoint: f.first.origin + '/v1', model: 'first-model', apiKey: 'synthetic-first' });
        await expect(f.request('connections/save', { name: '第二家', provider: 'openai', endpoint: f.second.origin + '/v1' })).rejects.toThrow('请配置 API Key');
        await expect(f.request('connections/save', { name: '重复', provider: 'openai', endpoint: f.first.origin + '/v1/', apiKey: 'x' })).rejects.toThrow('已使用相同的 API 格式和地址');
        const { id: second } = await f.request('connections/save', { name: '第二家', provider: 'openai', endpoint: f.second.origin + '/v1', apiKey: 'synthetic-second', defaultModel: 'second-model' });
        let state = await f.state();
        expect(state.connections.map(c => [c.name, c.isDefault, c.configured])).toEqual([['Default', true, true], ['第二家', false, true]]);
        expect(JSON.stringify(state)).not.toContain('synthetic-second');
        // Its model list uses its own saved key, with nothing typed.
        await expect(f.request('models/list', { connectionId: second })).resolves.toMatchObject({ models: expect.any(Array) });
        // A stale version is refused; the key stays when left empty.
        const version = state.connections[1].version;
        await expect(f.request('connections/save', { id: second, version: version - 1, name: '改名', provider: 'openai', endpoint: f.second.origin + '/v1' })).rejects.toThrow('其他设备');
        await f.request('connections/save', { id: second, version, name: '改名', provider: 'openai', endpoint: f.second.origin + '/v1' });
        expect(f.app.store.connectionSecret(second)?.apiKey).toBe('synthetic-second');
        // Default moves; the default cannot be disabled or removed.
        await f.request('connections/default', { id: second });
        state = await f.state();
        expect(state.config).toMatchObject({ id: second, default_model: 'second-model' });
        await expect(f.request('connections/save', { id: second, version: state.connections[0].version, name: '改名', provider: 'openai', endpoint: f.second.origin + '/v1', enabled: false })).rejects.toThrow('默认供应商不能停用');
        await expect(f.request('connections/remove', { id: second, version: state.connections[0].version })).rejects.toThrow('默认供应商不能删除');
        // Removing a provider erases its key and sends its assistants back to the default.
        const bot = f.app.store.createBot('合成助手');
        const firstRow = state.connections.find(c => c.id === 'default');
        await f.request('bots/model', { id: bot, connectionId: 'default', model: 'first-model', version: 0 });
        await f.request('connections/remove', { id: 'default', version: firstRow.version });
        expect(f.app.store.get("SELECT id FROM secrets WHERE id='model-key'")).toBeUndefined();
        expect((await f.state()).connections.map(c => c.id)).toEqual([second]);
        expect(f.app.store.modelConfig(bot)).toMatchObject({ connectionId: second, model: 'second-model', apiKey: 'synthetic-second' });
    });
    it('saves defaults and composer choices during a live request without retargeting accepted messages', async () => {
        const f = await fixture();
        const first = { provider: 'openai', endpoint: f.first.origin + '/v1' };
        await f.request('config', { ...first, model: 'first-model', apiKey: 'synthetic-first' });
        const { id: second } = await f.request('connections/save', {
            name: '第二家', provider: 'openai', endpoint: f.second.origin + '/v1', apiKey: 'synthetic-second', defaultModel: 'second-model',
        });
        const bot = f.app.store.createBot('合成助手');
        let release;
        f.first.scripts.push({ kind: 'openai-text', text: 'first done', waitFor: new Promise(resolve => { release = resolve; }) });
        f.second.scripts.push({ kind: 'openai-text', text: 'second done' });
        const active = f.app.agents.send(bot, 'first', 'live', undefined, { newConversation: true });
        try {
            await wait(() => f.first.requests.some(r => r.url.includes('completions')));
            await f.request('connections/default', { id: 'default', model: 'new-default', version: 1 });
            expect(f.app.store.modelConfig(bot).model).toBe('new-default');
            await f.request('connections/save', { ...first, id: 'default', name: 'Default', version: 2, defaultModel: 'edited' });
            expect(f.app.store.modelConfig(bot).model).toBe('edited');
            await f.request('connections/default', { id: second, model: 'second-default', version: 1 });
            expect(f.app.store.modelConfig().model).toBe('second-default');
            await f.request('bots/model', { id: bot, connectionId: second, model: 'queued-model', reasoning: 'medium', version: 0 });
            const queued = f.app.agents.send(bot, 'second', 'queued', undefined, { conversationId: active.conversationId });
            expect(queued.queued).toBe(true);
            await f.request('bots/model', { id: bot, connectionId: second, model: 'later', reasoning: 'max', version: 1 });
            expect(f.app.store.modelConfig(bot)).toMatchObject({ model: 'later', reasoning: 'max' });
            expect(f.app.store.taskModelConfig(active.taskId)).toMatchObject({ connectionId: 'default', model: 'first-model', reasoning: 'high' });
            expect(f.app.store.taskModelOverride(active.taskId)).toBeUndefined();
            expect(f.app.store.get('SELECT selection_json FROM task_model_selections WHERE task_id=?', active.taskId)?.selection_json).not.toContain('synthetic-first');
            const version = f.app.store.connection('default').version;
            await expect(f.request('connections/save', { ...first, id: 'default', name: 'Default', version, apiKey: 'changed' })).rejects.toThrow('正在使用');
            await expect(f.request('connections/remove', { id: 'default', version })).rejects.toThrow('正在使用');
        }
        finally {
            release();
        }
        await wait(() => f.second.requests.some(r => r.url.includes('completions')));
        expect(JSON.parse(f.second.requests.find(r => r.url.includes('completions')).body)).toMatchObject({ model: 'queued-model', reasoning_effort: 'medium' });
    }, 40000);
    it('switches an assistant between providers with its own model and reasoning, refusing stale versions', async () => {
        const f = await fixture();
        await f.request('config', { provider: 'openai', endpoint: f.first.origin + '/v1', model: 'first-model', apiKey: 'synthetic-first' });
        const { id: second } = await f.request('connections/save', { name: '第二家', provider: 'anthropic', endpoint: f.second.origin, apiKey: 'synthetic-second', defaultModel: 'claude-x' });
        await f.request('connections/model', { connectionId: second, model: 'claude-x', reasoning: ['low', 'high', 'max'], imageInput: true, version: 0 });
        const bot = f.app.store.createBot('合成助手');
        await f.request('bots/model', { id: bot, connectionId: second, model: 'claude-x', reasoning: 'medium', version: 0 });
        let selection = (await f.state()).bots.find(b => b.id === bot);
        expect(selection).toMatchObject({ selected_connection: second, selected_model: 'claude-x', selected_reasoning: 'medium' });
        expect(f.app.store.modelConfig(bot)).toMatchObject({ connectionId: second, provider: 'anthropic', model: 'claude-x', apiKey: 'synthetic-second', reasoning: 'medium' });
        await expect(f.request('bots/model', { id: bot, connectionId: 'default', model: 'first-model', version: 0 })).rejects.toThrow('其他设备');
        await f.request('bots/model', { id: bot, connectionId: 'default', model: 'first-model', version: selection.model_selection_version });
        selection = (await f.state()).bots.find(b => b.id === bot);
        expect(selection).toMatchObject({ selected_connection: 'default', selected_model: 'first-model' });
        expect(f.app.store.modelConfig(bot)).toMatchObject({ connectionId: 'default', reasoning: 'high' });
        // Disabling a provider sends its assistants to the default until it is enabled again.
        await f.request('bots/model', { id: bot, connectionId: second, model: 'claude-x', version: selection.model_selection_version });
        const row = (await f.state()).connections.find(c => c.id === second);
        await f.request('connections/save', { id: second, version: row.version, name: row.name, provider: 'anthropic', endpoint: f.second.origin, enabled: false });
        expect(f.app.store.modelConfig(bot).connectionId).toBe('default');
    });
    it.each(['openai', 'anthropic'])('sends high by default and honors extended reasoning for the %s model', async (provider) => {
        const f = await fixture();
        const endpoint = provider === 'openai' ? f.first.origin + '/v1' : f.first.origin;
        await f.request('config', { provider, endpoint, model: 'thinker', apiKey: 'synthetic-first' });
        const reply = provider === 'openai' ? { kind: 'openai-text', text: '好的' } : { kind: 'anthropic-text', text: '好的' };
        const bot = f.app.store.createBot('合成助手');
        const turn = async (clientId) => {
            f.first.scripts.push(reply);
            const taskId = f.app.agents.send(bot, '你好', clientId).taskId;
            await wait(() => ['succeeded', 'failed'].includes(String(f.app.store.get('SELECT status FROM tasks WHERE id=?', taskId)?.status)) && f.app.runtime.workers.size === 0);
            expect(f.app.store.get('SELECT status FROM tasks WHERE id=?', taskId)?.status).toBe('succeeded');
            return JSON.parse(f.first.requests.filter(r => r.body).at(-1).body);
        };
        const thinking = await turn('default');
        if (provider === 'openai')
            expect(thinking.reasoning_effort).toBe('high');
        else
            expect(thinking.thinking ?? thinking.output_config).toBeTruthy();
        await f.request('connections/model', { connectionId: 'default', model: 'thinker', reasoning: [], imageInput: false, version: 0 });
        expect(f.app.store.modelConfig(bot)).toMatchObject({ reasoning: 'high', imageInput: false });
        expect(f.app.store.modelOptions('default', 'thinker').reasoning).toEqual(['low', 'medium', 'high', 'xhigh', 'max']);
        await f.request('bots/model', { id: bot, model: '', connectionId: 'default', reasoning: 'max', version: 0 });
        const extended = await turn('extended');
        if (provider === 'openai')
            expect(extended.reasoning_effort).toBe('max');
        else
            expect(extended.thinking.budget_tokens).toBeGreaterThan(thinking.thinking.budget_tokens);
    });
    it('keeps the display names a provider lists for rewritten ids and shows them with its connection', async () => {
        const f = await fixture();
        let list = [{ id: 'claude-fable-5-dd-6.4-korg', display_name: 'Grok 4.6' }, { id: 'claude-opus-5-5', display_name: 'Claude Opus 5.5' }, { id: 'same', display_name: 'same' }];
        const server = createServer((request, response) => { response.setHeader('content-type', 'application/json'); response.end(JSON.stringify(request.url === '/v1/models' ? { data: list, has_more: false } : {})); });
        await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
        try {
            const endpoint = `http://127.0.0.1:${server.address().port}`;
            await f.request('config', { provider: 'anthropic', endpoint, model: 'claude-opus-5-5', apiKey: 'synthetic-proxy' });
            await f.request('models/list', { connectionId: 'default' });
            expect((await f.state()).connections[0].names).toEqual({ 'claude-fable-5-dd-6.4-korg': 'Grok 4.6', 'claude-opus-5-5': 'Claude Opus 5.5' });
            // A fresh complete list replaces the names; the request still uses the original id.
            list = [{ id: 'claude-fable-5-dd-6.4-korg', display_name: 'Grok 4.6 Fast' }];
            await f.request('models/list', { connectionId: 'default' });
            expect((await f.state()).connections[0].names).toEqual({ 'claude-fable-5-dd-6.4-korg': 'Grok 4.6 Fast' });
            expect(f.app.store.modelConfig().model).toBe('claude-opus-5-5');
            // A list fetched for an address no provider uses is not kept.
            await f.request('models/list', { provider: 'anthropic', endpoint: endpoint + '/other', apiKey: 'x' }).catch(() => undefined);
            expect(f.app.store.all('SELECT DISTINCT endpoint FROM model_display_names').map(row => row.endpoint)).toEqual([endpoint]);
        }
        finally {
            server.closeAllConnections();
            await new Promise(resolve => server.close(() => resolve()));
        }
    });
    it('picks the nearest offered reasoning level', () => {
        expect(resolveReasoning('high', [])).toBe('off');
        expect(resolveReasoning('off', ['low'])).toBe('off');
        expect(resolveReasoning(null, ['low', 'medium', 'high'])).toBe('high');
        expect(resolveReasoning('medium', ['low', 'high'])).toBe('low');
        expect(resolveReasoning('max', ['low', 'high'])).toBe('high');
        expect(resolveReasoning('xhigh', ['low', 'medium', 'high', 'xhigh', 'max'])).toBe('xhigh');
    });
    it('reports unified modelStatus and modelStatusDefault across no_provider, no_key, no_model and ready', async () => {
        const f = await fixture();
        // 1. no_provider (before any bot exists, and after creating bots)
        let snapshot = await f.state();
        expect(snapshot.modelStatus).toEqual({});
        expect(snapshot.modelStatusDefault).toEqual({ ready: false, reason: 'no_provider' });
        expect(() => f.app.store.modelConfig()).toThrow('请先在设置中配置 API Key 和模型');
        const botA = f.app.store.createBot('助手A');
        const botB = f.app.store.createBot('助手B');
        snapshot = await f.state();
        expect(snapshot.modelStatus[botA]).toEqual({ ready: false, reason: 'no_provider' });
        expect(snapshot.modelStatus[botB]).toEqual({ ready: false, reason: 'no_provider' });
        // 2. no_model: provider saved with key, but no default model chosen yet
        await f.request('connections/save', { name: '主供应商', provider: 'openai', endpoint: f.first.origin + '/v1', apiKey: 'synthetic-first', defaultModel: '' });
        snapshot = await f.state();
        expect(snapshot.config).toBeTruthy();
        expect(snapshot.modelStatusDefault).toEqual({ ready: false, reason: 'no_model', provider: '主供应商' });
        expect(snapshot.modelStatus[botA]).toEqual({ ready: false, reason: 'no_model', provider: '主供应商' });
        expect(snapshot.modelStatus[botB]).toEqual({ ready: false, reason: 'no_model', provider: '主供应商' });
        expect(() => f.app.store.modelConfig(botA)).toThrow('请先为「主供应商」选择模型');
        // Selecting a model for botA makes only botA ready while botB and default remain no_model
        await f.request('bots/model', { id: botA, connectionId: 'default', model: 'first-model', version: 0 });
        snapshot = await f.state();
        expect(snapshot.modelStatus[botA]).toEqual({ ready: true, provider: '主供应商' });
        expect(snapshot.modelStatus[botB]).toEqual({ ready: false, reason: 'no_model', provider: '主供应商' });
        expect(snapshot.modelStatusDefault).toEqual({ ready: false, reason: 'no_model', provider: '主供应商' });
        expect(f.app.store.modelConfig(botA).model).toBe('first-model');
        // 3. no_key: provider exists and has default model, but its secret is missing
        const defaultVersion = snapshot.connections.find(c => c.id === 'default').version;
        await f.request('connections/save', { id: 'default', version: defaultVersion, name: '主供应商', provider: 'openai', endpoint: f.first.origin + '/v1', defaultModel: 'first-default' });
        f.app.store.run("DELETE FROM secrets WHERE id='model-key'");
        snapshot = await f.state();
        expect(snapshot.modelStatusDefault).toEqual({ ready: false, reason: 'no_key', provider: '主供应商' });
        expect(snapshot.modelStatus[botA]).toEqual({ ready: false, reason: 'no_key', provider: '主供应商' });
        expect(snapshot.modelStatus[botB]).toEqual({ ready: false, reason: 'no_key', provider: '主供应商' });
        expect(() => f.app.store.modelConfig(botA)).toThrow('请先在设置中配置 API Key 和模型');
        // 4. ready: saving the key back makes default and all bots ready
        const afterMissingKeyVersion = snapshot.connections.find(c => c.id === 'default').version;
        await f.request('connections/save', { id: 'default', version: afterMissingKeyVersion, name: '主供应商', provider: 'openai', endpoint: f.first.origin + '/v1', apiKey: 'synthetic-first', defaultModel: 'first-default' });
        snapshot = await f.state();
        expect(snapshot.modelStatusDefault).toEqual({ ready: true, provider: '主供应商' });
        expect(snapshot.modelStatus[botA]).toEqual({ ready: true, provider: '主供应商' });
        expect(snapshot.modelStatus[botB]).toEqual({ ready: true, provider: '主供应商' });
        expect(f.app.store.modelConfig(botB).model).toBe('first-default');
        // Per-bot provider difference: botB uses a second provider without a default model
        const { id: second } = await f.request('connections/save', { name: '备用供应商', provider: 'anthropic', endpoint: f.second.origin, apiKey: 'synthetic-second', defaultModel: '' });
        f.app.store.run('UPDATE bots SET model_connection_id=? WHERE id=?', second, botB);
        snapshot = await f.state();
        expect(snapshot.modelStatus[botA]).toEqual({ ready: true, provider: '主供应商' });
        expect(snapshot.modelStatus[botB]).toEqual({ ready: false, reason: 'no_model', provider: '备用供应商' });
        expect(snapshot.modelStatusDefault).toEqual({ ready: true, provider: '主供应商' });
    });
});
