import { mkdtempSync, rmSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { randomBytes } from 'node:crypto';
import { afterEach, expect, it } from 'vitest';
import { createPersonalApp } from './index.ts';
import { ChatFiles } from './chat-files.ts';
const cleanups = [];
afterEach(async () => { for (const cleanup of cleanups.splice(0))
    await cleanup(); });
async function fixture() {
    const root = mkdtempSync(path.join(os.tmpdir(), 'nex-search-'));
    const app = await createPersonalApp({ dir: root, key: randomBytes(32), token: 'synthetic-search', identity: false, memoryRuntime: false, hostDevice: false });
    cleanups.push(async () => { await app.close(); if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith('nex-search-'))
        throw Error('Unsafe cleanup'); rmSync(root, { recursive: true, force: true }); });
    const a = app.store.createBot('工作助手'), b = app.store.createBot('研究助手');
    return { app, a, b };
}
it('searches older messages across assistants with literal matching, snippets and stable pagination', async () => {
    const { app, a, b } = await fixture();
    for (let i = 0; i < 180; i++)
        app.agents.publish(a, 'user', 'message', i === 2 ? '旧记录中的三国演义' : '普通消息 ' + i, 'old:' + i);
    app.agents.publish(b, 'assistant', 'message', 'x'.repeat(500) + '三国演义研究笔记', 'other');
    const matches = app.agents.searchConversations('三国演义');
    expect(matches.results).toHaveLength(2);
    expect(matches.results.map(r => r.botId)).toEqual([b, a]);
    expect(matches.results[0].snippet).toContain('三国演义');
    expect(matches.results[0].snippet.length).toBeLessThan(185);
    expect(app.agents.messages(a).some(m => String(m.content).includes('三国演义'))).toBe(false);
    const around = app.agents.messagesAround(a, String(matches.results[1].id));
    expect(around.some(m => m.id === matches.results[1].id)).toBe(true);
    expect(around.length).toBeLessThanOrEqual(100);
    expect(() => app.agents.messagesAround(b, String(matches.results[1].id))).toThrow();
    app.agents.publish(a, 'user', 'message', '字面量 50%_value', 'literal');
    expect(app.agents.searchConversations('%_').results).toHaveLength(1);
    for (let i = 0; i < 65; i++)
        app.agents.publish(a, 'user', 'message', '分页记录 ' + i, 'page:' + i);
    const first = app.agents.searchConversations('分页记录'), second = app.agents.searchConversations('分页记录', first.nextBefore);
    expect(first.results).toHaveLength(50);
    expect(second.results).toHaveLength(15);
    expect(second.nextBefore).toBe(null);
    expect(new Set([...first.results, ...second.results].map(r => r.id)).size).toBe(65);
});
it('protects archived/forgotten records and validates authenticated search requests', async () => {
    const { app, a, b } = await fixture();
    app.agents.publish(a, 'user', 'message', '[已遗忘]', 'forgotten');
    app.agents.publish(b, 'user', 'message', '归档秘密', 'archived');
    app.store.run("UPDATE bots SET status='archived' WHERE id=?", b);
    expect(app.agents.searchConversations('[已遗忘]').results).toHaveLength(0);
    expect(app.agents.searchConversations('归档秘密').results).toHaveLength(0);
    const get = (route, auth = true) => fetch(app.origin + '/api/' + route, { headers: auth ? { Authorization: 'Bearer synthetic-search' } : {} });
    expect((await get('agents/search?q=test', false)).status).toBe(401);
    expect((await get('agents/search?q=')).ok).toBe(false);
    expect((await get('agents/search?q=test&before=-1')).ok).toBe(false);
    const found = await get('agents/search?q=test');
    expect(found.status).toBe(200);
    expect(await found.json()).toMatchObject({ results: [], nextBefore: null, sync: { coreId: expect.any(String) } });
    const id = app.store.get('SELECT id FROM agent_messages WHERE bot_id=?', a).id;
    expect((await get('agents/messages?bot=' + a + '&around=' + id)).ok).toBe(false);
});
it('exports in sequence order, forwards once per request and hides a deleted selection across history views', async () => {
    const { app, a, b } = await fixture();
    const topic = app.agents.createTopic(a, { title: '合成话题', audience: 'private' }).id;
    const files = new ChatFiles(app.store);
    const file = files.upload({ botId: a, name: '示例.txt', data: Buffer.from('fixture').toString('base64') }, app.store.session);
    const first = app.agents.publish(a, 'user', 'message', `第一条 [示例](/api/attachments/${file.id})`, 'selection-first', null, null, 1000, topic);
    app.store.run('UPDATE chat_attachments SET message_id=? WHERE id=?', first, file.id);
    const last = app.agents.publish(a, 'assistant', 'message', '第二条', 'selection-last', null, null, 2000, topic);
    const request = (action, fields) => fetch(app.origin + '/api/agents/messages/' + action, {
        method: 'POST', headers: { Authorization: 'Bearer synthetic-search', 'Content-Type': 'application/json' }, body: JSON.stringify(fields)
    });
    const batch = { botId: a, messageIds: [last, first] };
    const exported = await request('export', batch);
    expect(exported.ok).toBe(true);
    expect((await exported.json()).text).toMatch(/第一条[\s\S]+第二条/);
    for (const mode of ['individual', 'merged']) {
        const forward = { ...batch, mode, targetBotId: b, clientId: 'selection-' + mode };
        const replies = await Promise.all([request('forward', forward), request('forward', forward)]);
        expect(replies.every(reply => reply.ok)).toBe(true);
    }
    const copies = app.agents.messages(b);
    expect(copies).toHaveLength(3);
    expect(copies[2].content).toMatch(/第一条[\s\S]+第二条/);
    const epoch = app.store.get('SELECT privacy_epoch FROM sync_state').privacy_epoch;
    expect((await request('delete', { botId: b, messageIds: [first, copies[0].id] })).ok).toBe(false);
    expect(app.agents.messages(b)).toHaveLength(3);
    expect((await request('delete', batch)).status).toBe(202);
    expect((await request('delete', batch)).status).toBe(202);
    expect(app.store.all('SELECT id FROM message_deletion_jobs')).toHaveLength(1);
    expect(app.store.get('SELECT privacy_epoch FROM sync_state').privacy_epoch).toBe(Number(epoch) + 1);
    expect(app.agents.topicMessages(a, topic)).toEqual([]);
    expect(app.agents.topics(a, true)[0]).toMatchObject({ message_count: 0, unread_count: 0, messages: [] });
    expect(app.agents.search(a, '第一条')).toEqual([]);
    expect(() => app.agents.messagesAround(a, last)).toThrow();
    expect((await request('export', batch)).ok).toBe(false);
    expect(() => files.authorize(file.id)).toThrow();
    const copy = app.store.get('SELECT id FROM chat_attachments WHERE message_id=?', copies[0].id);
    expect((await files.file(String(copy.id), b)).bytes.toString()).toBe('fixture');
    const actor = { session: app.store.session };
    const group = app.groups.handle('create', { clientId: 'fixture-group', name: '合成群聊', memberIds: [b] }, actor);
    expect((await request('forward', { botId: b, messageIds: [copies[0].id], targetGroupId: group.id, clientId: 'to-group', mode: 'individual' })).ok).toBe(true);
    const grouped = app.store.get('SELECT id FROM group_messages WHERE group_id=?', group.id);
    const groupBatch = { groupId: group.id, messageIds: [grouped.id] };
    expect((await (await request('export', groupBatch)).json()).text).toContain('附件：示例.txt');
    expect((await request('forward', { ...groupBatch, targetBotId: a, clientId: 'from-group', mode: 'individual' })).ok).toBe(true);
    expect((await request('delete', groupBatch)).status).toBe(202);
    expect(app.groups.handle('history', { groupId: group.id }, actor)).toMatchObject({ messages: [], group: { unread: 0, preview: '' } });
});
it('excludes external group chats from main-chat search and isolates messagesAround by conversation', async () => {
    const { app, a } = await fixture();
    const mainId = app.agents.publish(a, 'assistant', 'message', '主聊关键字 alpha', 'main:alpha');
    const groupTopic = app.agents.createTopic(a, {
        title: '反馈群',
        audience: 'public',
        sourceContext: { channel: 'feishu', chatType: 'group', chatId: 'oc_fb', chatName: '反馈群', inline: true },
    });
    const groupMsgId = app.agents.publish(a, 'assistant', 'message', '群聊关键字 alpha 秘密内容', 'group:alpha', null, null, undefined, groupTopic.conversationId);
    const mainAfterId = app.agents.publish(a, 'assistant', 'message', '主聊后续消息', 'main:after');
    const found = app.agents.searchConversations('alpha');
    expect(found.results.map(r => r.id)).toEqual([mainId]);
    expect(() => app.agents.messagesAround(a, groupMsgId)).toThrow();
    const around = app.agents.messagesAround(a, mainId);
    expect(around.map(m => m.id)).toEqual([mainId, mainAfterId]);
});
