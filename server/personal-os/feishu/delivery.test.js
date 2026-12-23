import { randomBytes } from 'node:crypto';
import { mkdtempSync, rmSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { describe, it, expect, afterEach, vi } from 'vitest';
import { EventDispatcher } from '@larksuiteoapi/node-sdk';
import { CoreStore } from '../store.ts';
import { FeishuModule } from './module.ts';
import { FeishuApi } from './api.ts';
import { ensureFeishuDeliverySchema } from './delivery.ts';
import { normalizeFeishuEvent } from './transport.ts';
import { messageEvent, cardActionEvent } from '../testing/fake-feishu.ts';
const cleanups = [];
afterEach(async () => { for (const close of cleanups.splice(0).reverse())
    await close(); });
const settle = () => new Promise(resolve => setTimeout(resolve, 40));
function fixture() {
    const dir = mkdtempSync(path.join(os.tmpdir(), 'feishu-ledger-'));
    const store = new CoreStore(dir, randomBytes(32), 'synthetic');
    let owner = 'ou_owner', sequence = 0, failAt = 0;
    const sent = [];
    const send = vi.fn((_bot, _text, _client, _session, options) => {
        // mirror production: a new conversation is a real conversation row that also
        // becomes an agent topic, so a later alias lookup (child-before-root) still
        // finds it as a topic and the returned id matches what the module records
        if (options.newConversation) {
            const row = store.get('SELECT id FROM bots WHERE id=?', String(_bot)) ?? store.get('SELECT id FROM bots');
            if (!row)
                throw new Error('fixture has no bot');
            const bot = String(row.id);
            var conversationId = store.createConversation(bot, `conversation-${sequence + 1}`);
            store.run('INSERT INTO agent_topics(conversation_id,bot_id,audience,source_context,created_at) VALUES(?,?,?,?,?)', conversationId, bot, options.audience === 'public' ? 'public' : 'private', JSON.stringify(options.sourceContext ?? {}), Date.now());
        }
        return { taskId: `task-${++sequence}`, conversationId: options.conversationId ?? conversationId, messageId: `input-${sequence}` };
    });
    const createTopic = vi.fn(() => { const bot = store.get('SELECT id FROM bots') ?? { id: store.createBot('fixture') }; return { id: store.createConversation(String(bot.id), `report-${++sequence}`) }; });
    const agents = { send, createTopic, publish: vi.fn() };
    const runtime = { taskRoot: (id) => id };
    const channel = new FeishuModule(store, () => { }, agents, runtime, { registerApp: async () => { throw new Error('unused'); }, sharedApp: (appId) => ({ app_id: appId, enabled: 1, owner_open_id: owner, bot_id: 'finance', bot_open_id: 'ou_fake_bot', tenant_key: 'fake' }), sendRequest: async (_appId, method, url, body, beforeSend) => {
            const payload = body;
            if (failAt && sent.length + 1 === failAt) {
                failAt = 0;
                throw new Error('synthetic interruption');
            }
            beforeSend?.();
            sent.push({ method, path: url, body: payload });
            return { data: { message_id: `out-${sent.length}` } };
        } });
    cleanups.push(async () => { await channel.close(); store.close(); if (path.dirname(dir) !== os.tmpdir() || !path.basename(dir).startsWith('feishu-ledger-'))
        throw new Error('cleanup'); rmSync(dir, { recursive: true, force: true }); });
    const event = (id, chat = 'chat', parentId, group = false, actor = 'ou_owner') => messageEvent({ messageId: id, chatId: chat, parentId, chatType: group ? 'group' : 'p2p', senderOpenId: actor, content: JSON.stringify({ text: 'question' }), ...(group ? { mentions: [{ id: { open_id: 'ou_fake_bot' }, key: '@bot' }] } : {}) });
    const botId = store.createBot('fixture');
    let pubSeq = 0;
    const publishReply = (taskId, text) => {
        const msgId = `pub-${++pubSeq}`;
        // agent_messages.task_id references tasks(id), so the routing task must
        // exist even though the send mock only records the mapping
        const session = store.get('SELECT id FROM user_sessions LIMIT 1');
        if (!store.get('SELECT id FROM tasks WHERE id=?', taskId)) {
            const conversation = store.createConversation(botId, `task-${taskId}`);
            const now = Date.now();
            store.run('INSERT INTO tasks(id,workspace_id,owner_user_id,conversation_id,bot_id,initiated_by_session_id,authorized_session_id,objective,status,legacy_max_model_calls,legacy_max_tool_calls,legacy_token_budget,legacy_deadline_at,created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)', taskId, store.workspace, store.owner, conversation, botId, session.id, session.id, 'fixture', 'queued', 1, 1, 1, now + 1, now);
        }
        store.run("INSERT INTO agent_messages(id,bot_id,workspace_id,owner_user_id,seq,role,kind,content,task_id,source_key,created_at) VALUES(?,?,?,?,?,'assistant','message',?,?,?,?)", msgId, botId, store.workspace, store.owner, pubSeq, text, taskId, `answer:${msgId}`, Date.now());
        channel.onPublished(botId, { messageId: msgId });
    };
    return { store, channel, send, createTopic, sent, event, publishReply, revoke: () => { owner = 'revoked'; }, fail: (at) => { failAt = at; } };
}
describe('Feishu durable routing and SDK boundary', () => {
    it('normalizes real SDK message/card callbacks and wrapped fixtures identically', async () => {
        const f = fixture(), bodies = [];
        const dispatcher = new EventDispatcher({}).register({
            'im.message.receive_v1': (raw) => { bodies.push(raw); f.channel.receiveMessage('cli_fake', normalizeFeishuEvent(raw)); },
            'card.action.trigger': (raw) => { bodies.push(raw); return f.channel.handleCardAction('cli_fake', normalizeFeishuEvent(raw)); },
        });
        await dispatcher.invoke(f.event('sdk'), { needCheck: false });
        await dispatcher.invoke(cardActionEvent({ openId: 'ou_owner', value: { kind: 'unknown' } }), { needCheck: false });
        expect(bodies[0].message).toBeDefined();
        expect(bodies[0].event).toBeUndefined();
        expect(bodies[1].operator).toBeDefined();
        await settle();
        expect(f.send).toHaveBeenCalledTimes(1);
        f.channel.receiveMessage('cli_fake', f.event('sdk'));
        await settle();
        expect(f.send).toHaveBeenCalledTimes(1);
    });
    it('commits before ACK and routes independent roots plus every chunk alias to its original topic', async () => {
        const f = fixture();
        f.channel.receiveMessage('cli_fake', f.event('a'));
        expect(f.store.get("SELECT state FROM personal_feishu_messages WHERE message_id='a'")?.state).toBe('pending');
        await settle();
        f.publishReply('task-1', 'first answer');
        await settle();
        f.channel.receiveMessage('cli_fake', f.event('b'));
        await settle();
        expect(f.send.mock.calls[0][4]).toMatchObject({ newConversation: true });
        expect(f.send.mock.calls[1][4]).toMatchObject({ newConversation: true });
        const alias = f.store.get("SELECT * FROM feishu_topic_aliases WHERE alias='out-1'");
        f.channel.receiveMessage('cli_fake', f.event('follow', 'chat', 'out-1'));
        await settle();
        expect(f.send.mock.calls[2][4]).toMatchObject({ conversationId: alias.conversation_id });
        f.channel.receiveMessage('cli_other', { ...f.event('a'), header: { app_id: 'cli_other' } });
        await settle();
        expect(f.send).toHaveBeenCalledTimes(4);
    });
    it('keeps Markdown in one post paragraph and records the original text for follow-ups', async () => {
        const f = fixture();
        f.channel.receiveMessage('cli_fake', f.event('om_md'));
        await settle();
        const text = '**结果**\n- [说明](https://example.com)\n\n```ts\n  let x = 1;\n```';
        f.publishReply('task-1', text);
        await settle();
        const posts = f.sent.filter(entry => entry.method === 'POST');
        expect(posts).toHaveLength(1);
        expect(posts[0].path).toBe('/open-apis/im/v1/messages/om_md/reply');
        expect(posts[0].body.msg_type).toBe('post');
        expect(JSON.parse(String(posts[0].body.content))).toEqual({ zh_cn: { content: [[{ tag: 'md', text }]] } });
        expect(f.store.get("SELECT msg_type,text_content FROM feishu_chat_history WHERE message_id='out-1'"))
            .toEqual({ msg_type: 'post', text_content: text });
    });
    it('prefers the original Markdown over a flattened incoming post', async () => {
        const f = fixture();
        const event = messageEvent({ messageId: 'om_rich', chatId: 'chat', senderOpenId: 'ou_owner', messageType: 'post',
            content: JSON.stringify({ content: [[{ tag: 'text', text: '标题' }]] }) });
        Object.assign(event.event.message, { content_v2: JSON.stringify({ content: [[{ tag: 'md', text: '**标题**' }]] }) });
        f.channel.receiveMessage('cli_fake', event);
        await settle();
        expect(f.send.mock.calls[0][1]).toBe('**标题**');
    });
    it('joins child-before-root and isolates equal ids in other chats', async () => {
        const f = fixture();
        f.channel.receiveMessage('cli_fake', f.event('child', 'chat', 'root'));
        await settle();
        const first = f.store.get("SELECT conversation_id FROM personal_feishu_messages WHERE message_id='child'");
        f.channel.receiveMessage('cli_fake', f.event('root'));
        await settle();
        expect(f.send.mock.calls[1][4]).toMatchObject({ conversationId: first.conversation_id });
        f.channel.receiveMessage('cli_fake', f.event('root', 'other'));
        await settle();
        expect(f.send.mock.calls[2][4]).toMatchObject({ newConversation: true });
    });
    it('ignores unbound private users and permits public group members only after owner claims', async () => {
        const f = fixture();
        f.channel.receiveMessage('cli_fake', f.event('stranger', 'private', undefined, false, 'other'));
        f.channel.receiveMessage('cli_fake', f.event('unclaimed', 'group', undefined, true, 'other'));
        await settle();
        expect(f.send).not.toHaveBeenCalled();
        f.channel.claimGroup({ appId: 'cli_fake', chatId: 'group', actorOpenId: 'ou_owner' });
        f.channel.receiveMessage('cli_fake', f.event('public', 'group', undefined, true, 'other'));
        await settle();
        expect(f.send.mock.calls[0][4]).toMatchObject({ audience: 'public' });
        f.revoke();
        expect(await f.channel.channelAuthorize({ id: 'task-1' })).toBe(true);
        f.channel.receiveMessage('cli_fake', f.event('oldowner'));
        await settle();
        expect(f.send).toHaveBeenCalledTimes(1);
    });
    it('selects verified public report variants, dedupes, and cancels queued deliveries when subscription changes', async () => {
        const f = fixture();
        f.channel.claimGroup({ appId: 'cli_fake', chatId: 'group', actorOpenId: 'ou_owner' });
        const sub = f.channel.updateSubscription({ appId: 'cli_fake', chatId: 'group', instanceId: 'stock', kinds: ['review'], audience: 'public' });
        const report = { instanceId: 'stock', reportId: 'r1', version: '1', kind: 'review', tradingDay: '2026-11-10', views: [{ audience: 'private', content: 'PRIVATE HOLDINGS', verified: true }, { audience: 'public', content: 'public market', verified: true }] };
        f.channel.ingestReport(report);
        await settle();
        expect(JSON.stringify(f.sent)).toContain('public market');
        expect(JSON.stringify(f.sent)).not.toContain('PRIVATE HOLDINGS');
        f.channel.ingestReport(report);
        await settle();
        expect(f.createTopic).toHaveBeenCalledTimes(1);
        expect(f.sent).toHaveLength(1);
        f.fail(2);
        f.channel.ingestReport({ ...report, reportId: 'r2' });
        await settle();
        f.channel.updateSubscription({ appId: 'cli_fake', chatId: 'group', instanceId: 'stock', kinds: ['review'], audience: 'public', version: sub.version, enabled: false });
        f.store.run("UPDATE feishu_delivery_parts SET next_at=0");
        await f.channel.flushOutbox();
        expect(f.sent).toHaveLength(1);
        expect(f.store.get("SELECT state FROM feishu_delivery_parts WHERE state='cancelled'")).toBeDefined();
    });
    it('retains known chunk receipts on third-part failure and resumes with the same idempotency UUID', async () => {
        const f = fixture();
        f.channel.claimGroup({ appId: 'cli_fake', chatId: 'group', actorOpenId: 'ou_owner' });
        f.channel.updateSubscription({ appId: 'cli_fake', chatId: 'group', instanceId: 'stock', kinds: ['brief'], audience: 'public' });
        f.fail(3);
        f.channel.ingestReport({ instanceId: 'stock', reportId: 'long', version: '1', kind: 'brief', tradingDay: 'today', views: [{ audience: 'public', verified: true, content: 'x'.repeat(8000) }] });
        await settle();
        expect(f.sent).toHaveLength(2);
        expect(f.store.all("SELECT id FROM feishu_delivery_parts WHERE state='sent'")).toHaveLength(2);
        f.store.run("UPDATE feishu_delivery_parts SET next_at=0");
        await f.channel.flushOutbox();
        expect(f.sent).toHaveLength(3);
        expect(f.sent[1].path).toContain('/out-1/reply');
        expect(f.sent[2].path).toContain('/out-1/reply');
        expect(new Set(f.sent.map(s => s.body.uuid)).size).toBe(3);
    });
    it('persists failed inbound routing and recovers the original receipt without a duplicate topic', async () => {
        const f = fixture();
        f.send.mockImplementationOnce(() => { throw new Error('synthetic crash before accept'); });
        const event = f.event('recover');
        f.channel.receiveMessage('cli_fake', event);
        await settle();
        expect(f.store.get("SELECT state FROM personal_feishu_messages WHERE message_id='recover'")?.state).toBe('retry');
        expect(f.store.all('SELECT * FROM feishu_topic_aliases')).toHaveLength(0);
        f.store.run('UPDATE personal_feishu_messages SET next_at=0');
        f.channel.receiveMessage('cli_fake', event);
        await settle();
        expect(f.store.get("SELECT state FROM personal_feishu_messages WHERE message_id='recover'")?.state).toBe('routed');
        expect(f.store.all('SELECT * FROM personal_feishu_messages')).toHaveLength(1);
        expect(f.send).toHaveBeenCalledTimes(2);
    });
    it('reconciles subscription tool writes and pauses durable sends during ownership handoff', async () => {
        const f = fixture();
        f.channel.claimGroup({ appId: 'cli_fake', chatId: 'group', actorOpenId: 'ou_owner' });
        const args = { operation: 'upsert', appId: 'cli_fake', chatId: 'group', instanceId: 'stock', kinds: ['review'], audience: 'public' };
        const first = f.channel.manageDelivery({ id: 'call-1' }, args);
        expect(f.channel.manageDelivery({ id: 'call-1' }, args)).toEqual(first);
        expect(() => f.channel.manageDelivery({ id: 'call-1' }, { ...args, kinds: ['other'] })).toThrow('操作标识内容冲突');
        f.channel.setOwnershipGuard(async () => false);
        f.channel.ingestReport({ instanceId: 'stock', reportId: 'paused', version: '1', kind: 'review', tradingDay: 'today', views: [{ audience: 'public', verified: true, content: 'market' }] });
        await settle();
        expect(f.sent).toHaveLength(0);
        expect(f.store.get("SELECT state FROM feishu_delivery_parts")?.state).toBe('pending');
        f.channel.setOwnershipGuard(async () => true);
        await f.channel.flushOutbox();
        expect(f.sent).toHaveLength(1);
    });
    it('persists report scenarios, applies current scenarios on retry, and migrates old rows as proactive', async () => {
        const f = fixture();
        f.channel.claimGroup({ appId: 'cli_fake', chatId: 'group', actorOpenId: 'ou_owner' });
        const sub = f.channel.updateSubscription({ appId: 'cli_fake', chatId: 'group', instanceId: 'stock', kinds: ['review'], scenarios: ['scheduled'], audience: 'public' });
        f.channel.setOwnershipGuard(async () => false);
        f.channel.ingestReport({ instanceId: 'stock', reportId: 'scheduled', version: '1', kind: 'review', tradingDay: 'today', scenario: 'scheduled', views: [{ audience: 'public', verified: true, content: 'market' }] });
        await settle();
        expect(f.store.get('SELECT scenario FROM feishu_delivery_parts')?.scenario).toBe('scheduled');
        f.channel.updateSubscription({ appId: 'cli_fake', chatId: 'group', instanceId: 'stock', kinds: ['review'], scenarios: ['proactive'], audience: 'public', version: sub.version });
        f.channel.setOwnershipGuard(async () => true);
        await f.channel.flushOutbox();
        expect(f.sent).toHaveLength(0);
        expect(f.store.get('SELECT state FROM feishu_delivery_parts')?.state).toBe('cancelled');
        f.store.db.exec('ALTER TABLE feishu_delivery_parts DROP COLUMN scenario');
        ensureFeishuDeliverySchema(f.store);
        expect(f.store.get('SELECT scenario FROM feishu_delivery_parts')?.scenario).toBe('proactive');
    });
    it.each(['authorization', 'ownership'])('cancels a claimed part when rules change during %s await', async (phase) => {
        const f = fixture();
        f.channel.claimGroup({ appId: 'cli_fake', chatId: 'group', actorOpenId: 'ou_owner' });
        const sub = f.channel.updateSubscription({ appId: 'cli_fake', chatId: 'group', instanceId: 'stock', kinds: ['review'], audience: 'public' });
        let release, entered;
        const blocked = new Promise(r => release = r), reached = new Promise(r => entered = r);
        if (phase === 'authorization')
            f.channel.setRouting({ authorizeActor: async () => { entered(); await blocked; return true; } });
        else {
            let checks = 0;
            f.channel.setOwnershipGuard(async (_app, operation) => { if (operation === 'send' && ++checks === 2) {
                entered();
                await blocked;
            } return true; });
        }
        f.channel.ingestReport({ instanceId: 'stock', reportId: 'race', version: '1', kind: 'review', tradingDay: 'today', views: [{ audience: 'public', verified: true, content: 'market' }] });
        await reached;
        f.channel.updateSubscription({ appId: 'cli_fake', chatId: 'group', instanceId: 'stock', kinds: ['review'], scenarios: ['manual'], audience: 'public', version: sub.version });
        release();
        await settle();
        expect(f.sent).toHaveLength(0);
        expect(f.store.get('SELECT state FROM feishu_delivery_parts')?.state).toBe('cancelled');
    });
    it.each(['unsubscribe', 'move', 'unbind'])('rechecks destination and actor immediately before send after %s', async (mutation) => {
        const f = fixture();
        f.channel.claimGroup({ appId: 'cli_fake', chatId: 'group', actorOpenId: 'ou_owner' });
        const sub = f.channel.updateSubscription({ appId: 'cli_fake', chatId: 'group', instanceId: 'stock', kinds: ['review'], audience: 'public' });
        let release, entered;
        const blocked = new Promise(r => release = r), reached = new Promise(r => entered = r);
        let checks = 0;
        f.channel.setOwnershipGuard(async (_app, operation) => { if (operation === 'send' && ++checks === 2) {
            entered();
            await blocked;
        } return true; });
        f.channel.ingestReport({ instanceId: 'stock', reportId: 'destination-race', version: '1', kind: 'review', tradingDay: 'today', views: [{ audience: 'public', verified: true, content: 'market' }] });
        await reached;
        if (mutation === 'unbind')
            f.revoke();
        else {
            f.channel.updateSubscription({ appId: 'cli_fake', chatId: 'group', instanceId: 'stock', kinds: ['review'], audience: 'public', enabled: false, version: sub.version });
            if (mutation === 'move') {
                f.channel.claimGroup({ appId: 'cli_fake', chatId: 'other-group', actorOpenId: 'ou_owner' });
                f.channel.updateSubscription({ appId: 'cli_fake', chatId: 'other-group', instanceId: 'stock', kinds: ['review'], audience: 'public' });
            }
        }
        release();
        await settle();
        expect(f.sent).toHaveLength(0);
        expect(f.store.get('SELECT state FROM feishu_delivery_parts')?.state).toBe('cancelled');
    });
    it('runs the final guard after the real API token await before making a message HTTP request', async () => {
        let release, entered, allowed = true, messageRequests = 0;
        const blocked = new Promise(r => release = r), reached = new Promise(r => entered = r);
        const api = new FeishuApi((async (input) => {
            if (String(input).includes('/auth/v3/tenant_access_token/internal')) {
                entered();
                await blocked;
                return Response.json({ code: 0, tenant_access_token: 'synthetic', expire: 7200 });
            }
            messageRequests++;
            return Response.json({ code: 0, data: { message_id: 'should-not-send' } });
        }));
        const sending = api.request({ appId: 'cli_guard', appSecret: 'synthetic', brand: 'feishu' }, 'POST', '/open-apis/im/v1/messages', {}, () => { if (!allowed)
            throw new Error('rules_changed'); });
        const rejected = expect(sending).rejects.toThrow('rules_changed');
        await reached;
        allowed = false;
        release();
        await rejected;
        expect(messageRequests).toBe(0);
    });
    it('replies inline by default on group quote-replies, opens a thread on the user message when enabled, and avoids claiming the quoted message', async () => {
        const f = fixture();
        f.channel.claimGroup({ appId: 'cli_fake', chatId: 'group', actorOpenId: 'ou_owner' });
        f.channel.receiveMessage('cli_fake', messageEvent({
            messageId: 'om_orig', chatId: 'group', chatType: 'group', senderOpenId: 'ou_owner',
            content: JSON.stringify({ text: '@_user_1 后面想给nexbot加个休闲模块' }),
            mentions: [{ key: '@_user_1', id: { open_id: 'ou_peer' }, name: '郭桂林' }],
        }));
        await settle();
        expect(f.store.get("SELECT state FROM personal_feishu_messages WHERE message_id='om_orig'")?.state).toBe('ignored');
        expect(f.send).not.toHaveBeenCalled();
        // Default (reply_in_thread = 0): replies inline on the user's quote-reply without opening a Feishu thread.
        f.channel.receiveMessage('cli_fake', messageEvent({
            messageId: 'om_quote', chatId: 'group', chatType: 'group', senderOpenId: 'ou_owner',
            parentId: 'om_orig', rootId: 'om_orig',
            content: JSON.stringify({ text: '@_bot 记一个待办' }),
            mentions: [{ key: '@_bot', id: { open_id: 'ou_fake_bot' }, name: '开发助手' }],
        }));
        await settle();
        expect(f.send).toHaveBeenCalledTimes(1);
        expect(f.send.mock.calls[0][1]).toBe('> 引用消息：@郭桂林 后面想给nexbot加个休闲模块\n\n记一个待办');
        f.publishReply('task-1', '已记下');
        await settle();
        const posts = f.sent.filter((entry) => entry.method === 'POST');
        expect(posts[0].path).toBe('/open-apis/im/v1/messages/om_quote/reply');
        expect(posts[0].body.reply_in_thread).toBeUndefined();
        expect(posts[0].body.msg_type).toBe('text');
        expect(f.store.get("SELECT root_id,inline FROM personal_feishu_messages WHERE message_id='om_quote'")).toEqual({ root_id: 'om_quote', inline: 1 });
        expect(f.store.get("SELECT * FROM feishu_topic_aliases WHERE alias='om_orig'")).toBeUndefined();
        // Another unmentioned reply to the original human message must stay ignored.
        f.channel.receiveMessage('cli_fake', messageEvent({
            messageId: 'om_human_reply', chatId: 'group', chatType: 'group', senderOpenId: 'ou_other',
            parentId: 'om_orig', rootId: 'om_orig',
            content: JSON.stringify({ text: '我也想要' }),
        }));
        await settle();
        expect(f.store.get("SELECT state FROM personal_feishu_messages WHERE message_id='om_human_reply'")?.state).toBe('ignored');
        expect(f.send).toHaveBeenCalledTimes(1);
        // When reply_in_thread = 1 is enabled, open the thread on the user's quote-reply, never on the quoted message.
        f.store.run("UPDATE feishu_group_settings SET reply_in_thread=1 WHERE app_id='cli_fake' AND chat_id='group'");
        f.channel.receiveMessage('cli_fake', messageEvent({
            messageId: 'om_quote_thread', chatId: 'group', chatType: 'group', senderOpenId: 'ou_owner',
            parentId: 'om_orig', rootId: 'om_orig',
            content: JSON.stringify({ text: '@_bot 开话题记待办' }),
            mentions: [{ key: '@_bot', id: { open_id: 'ou_fake_bot' }, name: '开发助手' }],
        }));
        await settle();
        f.publishReply('task-2', '开话题已记下');
        await settle();
        const postsThread = f.sent.filter((entry) => entry.method === 'POST');
        expect(postsThread.at(-1)?.path).toBe('/open-apis/im/v1/messages/om_quote_thread/reply');
        expect(postsThread.at(-1)?.body).toMatchObject({ reply_in_thread: true, msg_type: 'text' });
        expect(f.store.get("SELECT root_id,inline FROM personal_feishu_messages WHERE message_id='om_quote_thread'")).toEqual({ root_id: 'om_quote_thread', inline: 0 });
        expect(f.store.get("SELECT * FROM feishu_topic_aliases WHERE alias='om_orig'")).toBeUndefined();
        // Topic-group root posts carry thread_id without root_id and must reply to message_id, never thread_id.
        f.channel.receiveMessage('cli_fake', messageEvent({
            messageId: 'om_topic_root', chatId: 'group', chatType: 'group', senderOpenId: 'ou_owner',
            threadId: 'omt_topic_root',
            content: JSON.stringify({ text: '@_bot 话题首帖' }),
            mentions: [{ key: '@_bot', id: { open_id: 'ou_fake_bot' }, name: '开发助手' }],
        }));
        await settle();
        f.publishReply('task-3', '话题首帖答复');
        await settle();
        const postsAfter = f.sent.filter((entry) => entry.method === 'POST');
        expect(postsAfter.at(-1)?.path).toBe('/open-apis/im/v1/messages/om_topic_root/reply');
        expect(postsAfter.at(-1)?.body).toMatchObject({ reply_in_thread: true, msg_type: 'text' });
        expect(f.store.get("SELECT root_id FROM feishu_topic_aliases WHERE alias='omt_topic_root'")?.root_id).toBe('om_topic_root');
    });
    it('routes bare @bot mentions in groups with or without a quoted message', async () => {
        const f = fixture();
        f.channel.claimGroup({ appId: 'cli_fake', chatId: 'group', actorOpenId: 'ou_owner' });
        // Bare @bot with no extra text should still trigger the assistant instead of silently ignoring.
        f.channel.receiveMessage('cli_fake', messageEvent({
            messageId: 'om_bare', chatId: 'group', chatType: 'group', senderOpenId: 'ou_owner',
            content: JSON.stringify({ text: '@_user_1' }),
            mentions: [{ key: '@_user_1', id: { open_id: 'ou_fake_bot' }, name: 'Man' }],
        }));
        await settle();
        expect(f.store.get("SELECT state FROM personal_feishu_messages WHERE message_id='om_bare'")?.state).toBe('routed');
        expect(f.send).toHaveBeenCalledTimes(1);
        expect(f.send.mock.calls[0][1]).toBe('（在群里 @ 了你）');
        // Quoting a message and sending only @bot should attach the quoted context and respond.
        f.channel.receiveMessage('cli_fake', messageEvent({
            messageId: 'om_human', chatId: 'group', chatType: 'group', senderOpenId: 'ou_other',
            content: JSON.stringify({ text: 'gpt有点烧心' }),
        }));
        await settle();
        f.channel.receiveMessage('cli_fake', messageEvent({
            messageId: 'om_bare_quote', chatId: 'group', chatType: 'group', senderOpenId: 'ou_owner',
            parentId: 'om_human', rootId: 'om_human',
            content: JSON.stringify({ text: '@_user_1' }),
            mentions: [{ key: '@_user_1', id: { open_id: 'ou_fake_bot' }, name: 'Man' }],
        }));
        await settle();
        expect(f.store.get("SELECT state FROM personal_feishu_messages WHERE message_id='om_bare_quote'")?.state).toBe('routed');
        expect(f.send).toHaveBeenCalledTimes(2);
        expect(f.send.mock.calls[1][1]).toBe('> 引用消息：gpt有点烧心\n\n请查看上述引用消息');
    });
});
describe('Feishu reply recovery cost', () => {
    const recover = (f) => f.channel.recoverPublished();
    const queued = (f, id) => Number(f.store.get("SELECT COUNT(*) n FROM feishu_delivery_parts WHERE source_key LIKE ?", `%${id}%`).n);
    it('reads each published message once through a cursor per agent, and finds its Feishu message through an index', async () => {
        const f = fixture();
        const plan = f.store.all("EXPLAIN QUERY PLAN SELECT m.* FROM personal_feishu_messages m WHERE m.task_id=? ORDER BY m.created_at DESC LIMIT 1", 'task-x').map((row) => String(row.detail)).join(' | ');
        expect(plan).toContain('personal_feishu_messages_task');
        f.channel.receiveMessage('cli_fake', f.event('a'));
        await settle();
        f.publishReply('task-1', 'first answer');
        await settle();
        const bot = String(f.store.get("SELECT bot_id FROM agent_messages WHERE task_id='task-1'").bot_id);
        const sweeps = [];
        const all = f.store.all.bind(f.store);
        vi.spyOn(f.store, 'all').mockImplementation(((sql, ...args) => { if (sql.includes('FROM visible_agent_messages WHERE bot_id=? AND seq>?'))
            sweeps.push(args); return all(sql, ...args); }));
        recover(f);
        const caughtUp = sweeps.length;
        recover(f);
        expect(sweeps).toHaveLength(caughtUp);
        // A reply whose publication was missed (Core stopped before it ran).
        f.store.run("INSERT INTO agent_messages(id,bot_id,workspace_id,owner_user_id,seq,role,kind,content,task_id,source_key,created_at) VALUES(?,?,?,?,100,'assistant','message','late answer','task-1','answer:missed-1',?)", 'missed-1', bot, f.store.workspace, f.store.owner, Date.now());
        recover(f);
        expect(sweeps).toHaveLength(caughtUp + 1);
        expect(Number(sweeps.at(-1)[1])).toBeLessThan(100);
        expect(queued(f, 'missed-1')).toBeGreaterThan(0);
        expect(f.store.get('SELECT seq FROM feishu_reply_cursors WHERE bot_id=?', bot)?.seq).toBe(100);
        recover(f);
        expect(sweeps).toHaveLength(caughtUp + 1);
    });
    it('holds a reply back while its placeholder card is being sent, and delivers it into the card once that is out', async () => {
        const f = fixture();
        f.channel.receiveMessage('cli_fake', f.event('a'));
        await settle();
        const conversation = String(f.store.get("SELECT conversation_id FROM personal_feishu_messages WHERE message_id='a'")?.conversation_id ?? '');
        f.store.run("INSERT INTO feishu_delivery_parts(id,source_key,app_id,chat_id,conversation_id,content,part,operation,state,next_at,uuid,actor_open_id,audience,created_at,post_tracking_version,inline) VALUES('ph','placeholder:cli_fake:chat:a','cli_fake','chat',?,'{}',0,'send','pending',?,'ph-uuid','ou_owner','private',?,1,0)", conversation, Date.now() + 60 * 60_000, Date.now());
        f.publishReply('task-1', 'answer');
        await settle();
        const waiting = () => f.store.all('SELECT message_id FROM feishu_reply_waiting').map((row) => row.message_id);
        expect(queued(f, 'pub-1')).toBe(0);
        expect(waiting()).toEqual(['pub-1']);
        recover(f);
        expect(waiting()).toEqual(['pub-1']);
        f.store.run("UPDATE feishu_delivery_parts SET state='sent',message_id='om_placeholder' WHERE id='ph'");
        recover(f);
        expect(waiting()).toEqual([]);
        expect(f.store.get("SELECT operation,target_id FROM feishu_delivery_parts WHERE source_key='reply:answer:pub-1' AND part=0")).toMatchObject({ operation: 'patch', target_id: 'om_placeholder' });
    });
});
