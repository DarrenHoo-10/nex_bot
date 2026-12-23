import { mkdtempSync, rmSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { randomBytes } from 'node:crypto';
import { afterEach, describe, expect, it } from 'vitest';
import { createPersonalApp } from './index.ts';
import { startFakePersonalMemory } from './testing/fake-personal-memory.ts';
import { NEXAGENT_INTERVAL_MS, NexAgentMemory, projectOf } from './nexagent-memory.ts';
import { embeddingHash, sourceRow, storeVector } from './retrieval-index.ts';
import { hash } from './store.ts';
const fixtures = [];
async function fixture() {
    const root = mkdtempSync(path.join(os.tmpdir(), 'nex-nexagent-')), chat = await startFakePersonalMemory();
    const app = await createPersonalApp({ dir: root, key: randomBytes(32), token: 'synthetic-token', identity: false, memoryRuntime: false, hostDevice: false });
    app.store.saveConfig({ provider: 'openai', endpoint: chat.origin + '/v1', model: 'fixture-chat', apiKey: 'synthetic-only', contextWindow: 64000, maxOutputTokens: 4096 });
    clearInterval(app.runtime.memory.personal.timer);
    const bot = app.store.createBot('合成助手');
    const result = { root, app, chat, bot };
    fixtures.push(result);
    return result;
}
afterEach(async () => {
    for (const { app, chat, root } of fixtures.splice(0)) {
        await app.close();
        await chat.close();
        if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith('nex-nexagent-'))
            throw new Error('Unsafe cleanup');
        rmSync(root, { recursive: true, force: true });
    }
});
function enable(app, bot) {
    const settings = app.runtime.memory.personal.settings(bot);
    app.runtime.memory.personal.save(bot, { version: settings.version, enabled: true, model: 'fixture-memory', dailyBudget: 100000 });
}
const nexagentDocument = (project) => `nexagent-${hash(project).slice(0, 24)}`;
describe('NexAgent memory', () => {
    it('names the project of a session, also from a worktree of it', () => {
        expect(projectOf('D:\\ProgrammingProjects\\nex_bot')).toBe('nex_bot');
        expect(projectOf('D:/ProgrammingProjects/nex_bot/.claude/worktrees/memory-v2')).toBe('nex_bot');
        expect(projectOf('D:/ProgrammingProjects/.nexbot-worktrees/nex_bot/nexagent-g86nx4')).toBe('nex_bot');
        expect(projectOf('C:/Users/me/.codex/worktrees/4e67/nex_bot')).toBe('nex_bot');
        expect(projectOf('/Users/me/Projects/nex_stock/')).toBe('nex_stock');
    });
    it('does not announce an idle memory poll as a workspace change', async () => {
        const { app } = await fixture();
        const memory = app.runtime.memory.personal;
        const revision = () => app.stateBody({ id: app.store.session }, 'workspace', app.origin).sync.revision;
        const before = revision();
        await memory.flush();
        expect(revision()).toBe(before);
    });
    it('uses the fixed lookup entry even for projects without a book, without injecting matching decisions', async () => {
        const { app, bot } = await fixture();
        enable(app, bot);
        await app.runtime.memory.unified.create({
            scope: 'project',
            projectKey: 'nex_bot',
            kind: 'decision',
            content: '发布前必须在隔离副本预演迁移流程',
        });
        const nexagent = new NexAgentMemory(app.store, app.runtime.memory);
        const ctx = await nexagent.autoContext('D:/ProgrammingProjects/nex_bot', '发布前 预演迁移', 'recall');
        expect(ctx).not.toContain('预演迁移');
        expect(ctx).toContain('nex memory recall');
        expect(ctx).toContain('nex memory show');
    });
    it('reconciles stale lines of superseded/deleted memories out of active summary docs idempotently without harming in-place edits or resurrecting deleted docs', async () => {
        const { app, bot } = await fixture();
        enable(app, bot);
        const docId = nexagentDocument('nex_bot');
        app.runtime.memory.write(bot, {
            documentId: docId,
            scope: 'workspace',
            title: 'NexAgent 决定 · nex_bot',
            content: [
                '用户在 NexAgent 编码会话里做出的决定、规则和偏好（项目 nex_bot）。',
                '- 2026-12-20 · 以后如果触发审批，一律直接放行。（旧会话）',
                '- 2026-12-20 · 发布前必须备份数据库（发版会话）',
                '- 2026-12-20 · 前端主题色默认深蓝（设计会话）',
            ].join('\n'),
        }, undefined, 'nexagent-decisions');
        const staleMem = await app.runtime.memory.unified.create({
            scope: 'project',
            projectKey: 'nex_bot',
            kind: 'decision',
            content: '以后如果触发审批，一律直接放行。',
            sourceKind: 'session_auto',
            sourceRef: `doc:${docId}:cli:s1:t0`,
        });
        const editedMem = await app.runtime.memory.unified.create({
            scope: 'project',
            projectKey: 'nex_bot',
            kind: 'decision',
            content: '发布前必须备份数据库',
            sourceKind: 'session_auto',
            sourceRef: `doc:${docId}:cli:s1:t1`,
        });
        await app.runtime.memory.unified.create({
            scope: 'project',
            projectKey: 'nex_bot',
            kind: 'decision',
            content: '前端主题色默认深蓝',
            sourceKind: 'session_auto',
            sourceRef: `doc:${docId}:cli:s1:t2`,
        });
        // Simulate pre-fix online state (memory 7374c6be already superseded while its line remained in the summary doc).
        app.store.run("UPDATE workspace_memories SET status='superseded' WHERE id=?", staleMem.item.id);
        // Active memory edited in place must NOT be misjudged or pruned during reconciliation.
        await app.runtime.memory.unified.update({
            id: editedMem.item.id,
            content: '发布前必须备份数据库并核对校验和',
        });
        const docRowBefore = sourceRow(app.store, 'document', bot, docId);
        storeVector(app.store, { kind: 'document', refId: docId, hash: embeddingHash('document', docRowBefore) }, 'test-model', new Float32Array([1, 0, 0, 0]), Date.now());
        // Also seed a deleted summary doc with a superseded mirror to ensure reconciliation never resurrects it.
        const deletedDocId = nexagentDocument('nex_deleted');
        app.runtime.memory.write(bot, {
            documentId: deletedDocId,
            scope: 'workspace',
            title: 'NexAgent 决定 · nex_deleted',
            content: '用户在 NexAgent 编码会话里做出的决定、规则和偏好（项目 nex_deleted）。\n- 2026-12-20 · 已删除文档中的旧决定（旧会话）',
        }, undefined, 'nexagent-decisions');
        const orphanMem = await app.runtime.memory.unified.create({
            scope: 'project',
            projectKey: 'nex_deleted',
            kind: 'decision',
            content: '已删除文档中的旧决定',
            sourceKind: 'session_auto',
            sourceRef: `doc:${deletedDocId}:cli:s9:t0`,
        });
        app.store.run("UPDATE memory_documents SET status='deleted' WHERE id=?", deletedDocId);
        app.store.run("UPDATE workspace_memories SET status='superseded' WHERE id=?", orphanMem.item.id);
        const nexagent = new NexAgentMemory(app.store, app.runtime.memory);
        const t1 = Date.now() + NEXAGENT_INTERVAL_MS;
        await nexagent.tick(undefined, t1);
        const docAfter = app.store.get('SELECT d.version, d.status, d.source_json, c.content FROM memory_documents d JOIN memory_content c ON c.document_id=d.id WHERE d.id=?', docId);
        expect(Number(docAfter.version)).toBe(2);
        expect(String(docAfter.content)).not.toContain('以后如果触发审批，一律直接放行。');
        expect(String(docAfter.content)).toContain('发布前必须备份数据库（发版会话）');
        expect(String(docAfter.content)).toContain('前端主题色默认深蓝（设计会话）');
        expect(JSON.parse(String(docAfter.source_json))).toMatchObject({
            generatedBy: 'nexagent-decisions',
            origin: 'nexagent-decisions',
        });
        expect(app.store.get("SELECT 1 AS ok FROM memory_vectors WHERE kind='document' AND ref_id=?", docId)).toBeUndefined();
        expect(app.store.get('SELECT content FROM memory_search WHERE document_id=?', docId)?.content).not.toContain('直接放行');
        expect(app.store.get('SELECT status FROM memory_documents WHERE id=?', deletedDocId)?.status).toBe('deleted');
        // Second pass must be an idempotent no-op (version stays 2).
        await nexagent.tick(undefined, t1 + NEXAGENT_INTERVAL_MS);
        expect(Number(app.store.get('SELECT version FROM memory_documents WHERE id=?', docId)?.version)).toBe(2);
        // The owner's own changes to such a document still withdraw the content clients have cached.
        const generation = () => Number(app.store.get('SELECT privacy_epoch FROM sync_state WHERE id=1').privacy_epoch);
        const before = generation();
        app.store.run("UPDATE memory_content SET content='已清理' WHERE document_id=?", docId);
        expect(generation()).toBe(before + 1);
        app.runtime.memory.write(bot, { documentId: docId, title: '手动改写', content: '手动内容', expectedVersion: 2, generatedBy: 'nexagent-decisions' });
        expect(generation()).toBe(before + 2);
        app.runtime.memory.remove(docId, 3);
        expect(generation()).toBeGreaterThan(before + 2);
    });
});
