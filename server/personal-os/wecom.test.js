import { createCipheriv, randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { attachmentLimit, ChatFiles } from "./chat-files.ts";
import { createPersonalApp } from "./index.ts";
import { hash, id } from "./store.ts";
import { downloadAttachment, withDownloadSlot } from "./wecom/transport.ts";
const cleanup = [];
afterEach(async () => { for (const close of cleanup.splice(0).reverse())
    await close(); vi.restoreAllMocks(); });
async function fixture(authenticate = true) {
    const dir = mkdtempSync(join(tmpdir(), "nex-wecom-"));
    cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
    const transport = {
        reply: vi.fn(async (reqId, _payload) => "reply-" + reqId),
        push: vi.fn(async (chatId, _payload) => "push-" + chatId),
        update: vi.fn(async (_reqId, _card, _owner) => { }),
        download: vi.fn(async (_file) => ({ buffer: Buffer.from("fixture attachment"), filename: "笔记.txt" })),
        close: vi.fn(),
    };
    let handlers;
    const factory = vi.fn(async (_providerId, _secret, events) => {
        handlers = events;
        return { ...transport, connect() { if (authenticate)
                events.status("connected"); } };
    });
    const app = await createPersonalApp({ dir, key: randomBytes(32), token: "fixture", wecom: { transport: factory },
        identity: { fixtureOrigin: "http://127.0.0.1:1" }, listen: false, serviceOrigin: "http://127.0.0.1:1", hostDevice: false, memoryRuntime: false });
    cleanup.push(() => app.close());
    vi.spyOn(app.runtime, "kick").mockImplementation(() => { });
    vi.spyOn(app.identity, "connected").mockReturnValue(true);
    app.store.saveConfig({ provider: "openai", endpoint: "http://127.0.0.1:1/v1", model: "fixture", apiKey: "fixture" });
    const botId = app.store.createBot("接收助手");
    const config = { wecomBotId: "wecom-fixture", secret: "fixture-secret", name: "机器人", botId };
    const current = () => app.wecom.state().apps[0];
    async function connect() {
        app.wecom.save(config);
        await vi.waitFor(() => expect(current().connection).toBe("connected"));
    }
    function message(messageId, text, extra = {}) {
        return handlers.message({ wecomBotId: config.wecomBotId, messageId, reqId: "req-" + messageId, chatId: "owner",
            chatType: "single", sender: "owner", text, mentioned: false, attachments: [], ...extra });
    }
    const bind = () => message("binding", current().bindCode);
    const task = (receipt) => String(app.store.get("SELECT task_id FROM personal_wecom_messages WHERE message_id=?", receipt)?.task_id);
    return { app, config, current, connect, factory, transport, botId, message, bind, task, events: () => handlers };
}
const attachment = { kind: 'file', url: 'https://fixture.invalid/file', aeskey: 'fixture-key' };
const tick = () => new Promise(resolve => setImmediate(resolve));
function approval(f, taskId, tool = 'agent.update', args = JSON.stringify({ action: 'agent.update', name: '新名称' })) {
    const store = f.app.store, approvalId = id(), callId = id(), runId = id();
    const conversation = store.get('SELECT conversation_id FROM tasks WHERE id=?', taskId).conversation_id;
    const runtimeId = store.get('SELECT id FROM runtime_sessions WHERE conversation_id=?', conversation).id;
    const scope = { ...store.scope(), task_id: taskId, conversation_id: conversation, bot_id: f.botId, runtime_session_id: runtimeId };
    const conn = store.defaultConnection(), digest = hash(args);
    store.insert('task_runs', { ...scope, id: runId, run_no: 1, worker_instance_id: 'fixture', model_connection_id: conn.id,
        model_connection_version: conn.version, model_id: 'fixture', status: 'active', started_at: Date.now() });
    store.insert('tool_calls', { ...scope, id: callId, run_id: runId, assistant_entry_id: id(), provider_tool_call_id: id(),
        tool_name: tool, tool_version: '1', target_kind: 'memory', target_id: f.botId, arguments_json: args,
        canonical_envelope: args, argument_hash: digest, status: 'awaiting_approval', created_at: Date.now() });
    store.insert('approvals', { ...store.scope(), id: approvalId, tool_call_id: callId, argument_hash: digest,
        bot_policy_version: store.get('SELECT version FROM bot_policies WHERE bot_id=?', f.botId).version,
        status: 'pending', created_at: Date.now(), expires_at: Date.now() + 60_000 });
    store.run("UPDATE tasks SET status='awaiting_approval' WHERE id=?", taskId);
    f.app.wecom.scan();
    const click = (userid, key) => f.events().card({ headers: { req_id: 'click' }, body: {
            msgid: id(), create_time: Date.now(), aibotid: f.config.wecomBotId, chattype: 'single', msgtype: 'event',
            from: { userid }, event: { eventtype: 'template_card_event', task_id: approvalId, event_key: key },
        } });
    return { approvalId, args, digest, click };
}
describe("WeCom WebSocket connector in an isolated Core", () => {
    it("encrypts credentials, rotates and expires private bind codes and keeps native bots out of MCP", async () => {
        const f = await fixture();
        expect(f.factory).not.toHaveBeenCalled();
        await f.connect();
        expect(f.factory).toHaveBeenCalledWith(f.config.wecomBotId, f.config.secret, expect.anything());
        expect(f.current()).toMatchObject({ ownerBound: false, bindCode: expect.stringMatching(/^\d{6}$/) });
        expect(JSON.stringify(f.app.wecom.state())).not.toContain(f.config.secret);
        const stored = f.app.store.get("SELECT * FROM personal_wecom_apps");
        expect(stored.bot_secret).not.toBe(f.config.secret);
        expect(stored.bind_code).not.toBe(f.current().bindCode);
        expect(f.app.connectors.list()).not.toContainEqual(expect.objectContaining({ id: f.current().id }));
        await expect(f.app.connectors.remove({ ...f.current() })).rejects.toThrow();
        expect(() => f.app.wecom.save(f.config)).toThrow();
        const expired = f.current().bindCode;
        f.app.store.run("UPDATE personal_wecom_apps SET bind_expires_at=0");
        await f.message("expired", expired);
        const { code } = f.app.wecom.bindStart({ ...f.current() });
        await f.message("group-bind", code, { chatType: "group", chatId: "room", mentioned: true });
        expect(f.current().ownerBound).toBe(false);
        await f.bind();
        expect(f.current()).toMatchObject({ ownerBound: true, bindCode: null });
        expect(f.transport.reply).toHaveBeenCalledWith("req-binding", { markdown: "已绑定主人" });
        const old = f.current(), nextBot = f.app.store.createBot("第二助手");
        f.app.wecom.save({ id: old.id, version: old.version, botId: nextBot, name: "新名称" });
        expect(f.current()).toMatchObject({ botId: nextBot, name: "新名称", ownerBound: true });
        expect(() => f.app.wecom.save({ ...old, name: '未提交草稿' })).toThrow('连接器已变化');
        expect(f.current().name).toBe('新名称');
        expect(() => f.app.wecom.toggle({ id: old.id, version: old.version, enabled: false })).toThrow();
    });
    it("deduplicates owner DMs and mentioned groups, decrypts mixed attachments and ignores strangers", async () => {
        const f = await fixture();
        await f.connect();
        await f.bind();
        const attachment = { kind: "image", url: "https://fixture.invalid/image", aeskey: "fixture-key" };
        const file = { ...attachment, kind: "file" };
        await f.message("stranger", "不能执行", { sender: "other", chatId: "other", attachments: [file] });
        await f.message("quiet", "群聊", { chatType: "group", chatId: "room" });
        expect(f.transport.download).not.toHaveBeenCalled();
        await Promise.all([f.message("dm", "你好"), f.message("dm", "你好")]);
        const group = { chatType: "group", chatId: "room", mentioned: true, attachments: [attachment] };
        await Promise.all([f.message("group", "@机器人 请看附件", group), f.message("group", "@机器人 请看附件", group)]);
        await f.message("file", "", { attachments: [file] });
        expect(f.transport.download.mock.calls).toEqual([[attachment], [file]]);
        const dmInputs = f.app.store.all("SELECT conversation_id FROM agent_topic_inputs WHERE task_id=? ORDER BY position", f.task('dm'));
        expect(dmInputs).toHaveLength(2);
        expect(f.task('file')).toBe(f.task('dm'));
        expect(dmInputs[0].conversation_id).toBe(dmInputs[1].conversation_id);
        const topicInputs = f.app.store.all("SELECT content FROM agent_topic_inputs WHERE task_id=?", f.task('group'));
        expect(topicInputs).toHaveLength(1);
        expect(topicInputs[0].content).toMatch(/^请看附件\n\[笔记.txt\]\(\/api\/attachments\//);
        const stored = f.app.store.get("SELECT id,ciphertext FROM chat_attachments LIMIT 1");
        expect(stored.ciphertext).not.toContain("fixture attachment");
        expect((await new ChatFiles(f.app.store).file(String(stored.id), f.botId)).bytes.toString()).toBe("fixture attachment");
        expect(f.app.runtime.isTopicTask(f.task("group"))?.audience).toBe("public");
    });
    it("discards a download if the receiving assistant changes before decryption finishes", async () => {
        const f = await fixture();
        await f.connect();
        await f.bind();
        let finish;
        f.transport.download.mockImplementationOnce(() => new Promise(resolve => {
            finish = () => resolve({ buffer: Buffer.from("old receiver's file"), filename: "fixture.txt" });
        }));
        const inbound = f.message("slow", "", { attachments: [{ kind: "file", url: "https://fixture.invalid/file", aeskey: "fixture-key" }] });
        await vi.waitFor(() => expect(f.transport.download).toHaveBeenCalledOnce());
        const botId = f.app.store.createBot("新助手");
        f.app.wecom.save({ ...f.current(), botId });
        f.app.wecom.save({ ...f.current(), botId: f.botId });
        finish();
        await inbound;
        expect(f.app.store.all("SELECT id FROM chat_attachments")).toEqual([]);
        expect(f.app.store.get("SELECT task_id FROM personal_wecom_messages WHERE message_id='slow'")?.task_id).toBeNull();
    });
    it('isolates two connectors even when owner and provider message IDs coincide', async () => {
        const f = await fixture();
        await f.connect();
        await f.bind();
        await f.message('shared', '第一连接');
        const provider = 'second-provider', second = f.app.wecom.save({ ...f.config, wecomBotId: provider });
        const app = () => f.app.wecom.state().apps.find(row => row.id === second.id);
        await vi.waitFor(() => expect(app().connection).toBe('connected'));
        await f.message('binding', app().bindCode, { wecomBotId: provider });
        await f.message('shared', '第二连接', { wecomBotId: provider });
        const rows = f.app.store.all("SELECT t.conversation_id,m.task_id FROM personal_wecom_messages m JOIN tasks t ON t.id=m.task_id WHERE m.message_id='shared'");
        expect(new Set(rows.map(row => row.task_id)).size).toBe(2);
        expect(new Set(rows.map(row => row.conversation_id)).size).toBe(2);
    });
    it('never adopts an App task and steers only the matching private origin after commit', async () => {
        const f = await fixture();
        await f.connect();
        await f.bind();
        const store = f.app.store, main = f.app.agents.send(f.botId, 'App 工作', id());
        await f.message('first', '企微工作');
        const root = f.task('first'), conversation = store.get('SELECT conversation_id FROM tasks WHERE id=?', root).conversation_id;
        expect(conversation).not.toBe(main.conversationId);
        expect(f.app.agents.send(f.botId, 'App 追问', id()).taskId).toBe(main.taskId);
        const wake = vi.spyOn(f.app.runtime, 'notifyAcceptedInput');
        vi.spyOn(ChatFiles.prototype, 'bind').mockImplementationOnce(() => { throw new Error('rollback'); });
        await f.message('follow', '企微追问');
        expect(wake).not.toHaveBeenCalled();
        expect(store.get("SELECT state,task_id FROM personal_wecom_messages WHERE message_id='follow'")).toMatchObject({ state: 'failed', task_id: null });
        expect(store.all('SELECT id FROM conversation_inputs WHERE task_id=?', root)).toHaveLength(1);
        await f.message('follow', '企微追问');
        expect(wake).toHaveBeenCalledExactlyOnceWith(conversation, root);
        expect(f.task('follow')).toBe(root);
        expect(store.all('SELECT task_id FROM personal_wecom_task_origins')).toEqual([{ task_id: root }]);
        f.app.agents.publish(f.botId, 'assistant', 'message', '追问回执', 'answer:follow', root);
        await vi.waitFor(() => expect(f.transport.reply).toHaveBeenCalledWith('req-follow', { markdown: '追问回执' }));
        store.run("UPDATE tasks SET status='succeeded',ended_at=? WHERE id=?", Date.now(), root);
        await f.message('next', '继续');
        expect(store.get('SELECT conversation_id FROM tasks WHERE id=?', f.task('next'))?.conversation_id).toBe(conversation);
        store.run("UPDATE tasks SET status='succeeded',ended_at=? WHERE id=?", Date.now(), f.task('next'));
        const foreign = f.app.agents.send(f.botId, 'App 话题输入', id(), store.session, { conversationId: String(conversation) });
        await f.message('separate', '另起任务');
        expect(f.task('separate')).not.toBe(foreign.taskId);
        expect(f.app.wecom.authorization({ id: foreign.taskId })).toBeUndefined();
    });
    it('reclaims failed and expired leases but not live leases or completed inputs', async () => {
        const f = await fixture();
        await f.connect();
        await f.bind();
        f.transport.download.mockRejectedValueOnce(new Error('temporary'));
        const send = () => f.message('retry', '', { attachments: [attachment] });
        await send();
        const store = f.app.store, status = () => store.get("SELECT state FROM personal_wecom_messages WHERE message_id='retry'")?.state;
        expect(status()).toBe('failed');
        store.run("UPDATE personal_wecom_messages SET state='processing',lease_token='lost',lease_until=? WHERE message_id='retry'", Date.now() + 60_000);
        await send();
        expect(f.transport.download).toHaveBeenCalledTimes(1);
        store.run("UPDATE personal_wecom_messages SET lease_until=0 WHERE message_id='retry'");
        await send();
        await send();
        expect(status()).toBe('completed');
        expect(f.transport.download).toHaveBeenCalledTimes(2);
        expect(store.all('SELECT id FROM chat_attachments WHERE message_id IS NOT NULL')).toHaveLength(1);
        expect(store.all('SELECT id FROM tasks WHERE id=?', f.task('retry'))).toHaveLength(1);
    });
    it('keeps a slow attachment ahead of text in the same chat without blocking another chat', async () => {
        const f = await fixture();
        await f.connect();
        await f.bind();
        let release;
        f.transport.download.mockImplementationOnce(() => new Promise(resolve => { release = () => resolve({ buffer: Buffer.from('attachment'), filename: 'note' }); }));
        const first = f.message('slow', '一', { attachments: [attachment] }), second = f.message('fast', '二');
        await f.message('room', '三', { chatId: 'room', chatType: 'group', mentioned: true });
        expect(f.task('room')).not.toBe('undefined');
        expect(f.app.store.get("SELECT task_id FROM personal_wecom_messages WHERE message_id='fast'")).toBeUndefined();
        release();
        await Promise.all([first, second]);
        expect(f.app.store.all('SELECT message_id FROM personal_wecom_messages WHERE task_id=? ORDER BY input_seq', f.task('fast'))).toEqual([{ message_id: 'slow' }, { message_id: 'fast' }]);
    });
    it.each(["reply", "expired", "rejected", "no request"])("delivers each Markdown chunk once (%s)", async (mode) => {
        const f = await fixture();
        await f.connect();
        await f.bind();
        f.transport.reply.mockClear();
        if (mode === 'expired')
            f.transport.reply.mockRejectedValue(new Error('request expired'));
        if (mode === 'rejected')
            f.transport.reply.mockRejectedValue({ errcode: 40001 });
        await f.message("in", "写一段", { reqId: mode === "no request" ? "" : "req-in" });
        const content = "中文🙂".repeat(600);
        f.app.agents.publish(f.botId, "assistant", "message", content, "answer:fixture", f.task("in"));
        await vi.waitFor(() => expect(f.app.store.all("SELECT 1 FROM personal_wecom_outbound WHERE message_id IS NOT NULL")).toHaveLength(2));
        f.app.wecom.scan();
        await new Promise(resolve => setImmediate(resolve));
        expect(f.transport.reply).toHaveBeenCalledTimes(mode === "no request" ? 0 : 1);
        const delivered = [...(mode === "reply" ? f.transport.reply.mock.calls : []), ...f.transport.push.mock.calls];
        expect(delivered.map(([, p]) => "markdown" in p ? p.markdown : "").join("")).toBe(content);
        for (const [chat, payload] of f.transport.push.mock.calls) {
            expect(chat).toBe("owner");
            expect("markdown" in payload && Buffer.byteLength(payload.markdown)).toBeLessThanOrEqual(4096);
        }
    });
    it("delivers system error messages back to WeCom when a task fails", async () => {
        const f = await fixture();
        await f.connect();
        await f.bind();
        f.transport.reply.mockClear();
        await f.message("fail", "执行任务");
        f.app.agents.publish(f.botId, "system", "error", "模型请求超时", "task-error:fixture", f.task("fail"));
        await vi.waitFor(() => expect(f.transport.reply).toHaveBeenCalledWith("req-fail", { markdown: "模型请求超时" }));
        await f.message('group-fail', '工作', { chatType: 'group', chatId: 'room', mentioned: true });
        f.app.agents.publish(f.botId, 'system', 'error', 'https://internal.invalid/diagnostics', 'task-error:group', f.task('group-fail'));
        await vi.waitFor(() => expect(f.transport.reply).toHaveBeenCalledWith('req-group-fail', { markdown: '任务执行失败，请在 NexBot 中查看详情' }));
        expect(JSON.stringify([...f.transport.push.mock.calls, ...f.transport.reply.mock.calls])).not.toContain('internal.invalid');
    });
    it.each(['first', 'middle'])('quarantines the entire publication after an unknown %s ACK', async (position) => {
        const f = await fixture();
        await f.connect();
        await f.bind();
        await f.message('timeout', '输出');
        f.transport.reply.mockClear();
        const timeout = new Error('Reply ack timeout');
        if (position === 'first')
            f.transport.reply.mockRejectedValueOnce(timeout);
        else
            f.transport.push.mockRejectedValueOnce(timeout);
        const answer = f.app.agents.publish(f.botId, 'assistant', 'message', 'a'.repeat(9000), 'answer:timeout', f.task('timeout'));
        await vi.waitFor(() => expect(f.app.store.get("SELECT state FROM personal_wecom_outbound WHERE answer_id=? AND state='unknown'", answer)).toBeTruthy());
        const redact = vi.spyOn(f.app.vault, 'allMaskEntries');
        await tick();
        redact.mockClear();
        f.app.wecom.scan();
        await tick();
        expect(redact).not.toHaveBeenCalled();
        expect(f.transport.reply).toHaveBeenCalledTimes(1);
        expect(f.transport.push).toHaveBeenCalledTimes(position === 'first' ? 0 : 1);
    });
    it.each(['forget', 'delete', 'rebind'])('stops the remaining chunks on %s during the first ACK', async (action) => {
        const f = await fixture();
        await f.connect();
        await f.bind();
        await f.message('multi', '输出');
        const taskId = f.task('multi'), store = f.app.store;
        f.transport.reply.mockImplementationOnce(async () => {
            if (action === 'forget')
                store.insert('memory_forgotten_tasks', { task_id: taskId });
            else if (action === 'delete')
                store.run("UPDATE conversations SET status='deleted' WHERE id=(SELECT conversation_id FROM tasks WHERE id=?)", taskId);
            else
                f.app.wecom.save({ ...f.current(), botId: store.createBot('其他助手') });
            return 'first';
        });
        f.app.agents.publish(f.botId, 'assistant', 'message', 'a'.repeat(9000), 'answer:revoked', taskId);
        await vi.waitFor(() => expect(store.get("SELECT 1 FROM personal_wecom_outbound WHERE message_id='first'")).toBeTruthy());
        f.app.wecom.scan();
        await tick();
        expect(f.transport.push).not.toHaveBeenCalled();
        expect(store.all('SELECT * FROM personal_wecom_outbound')).toHaveLength(1);
    });
    it.each([true, false])("restricts approval cards and decisions to the owner (allow=%s)", async (allow) => {
        const f = await fixture();
        await f.connect();
        await f.bind();
        await f.message("approve", "@机器人 修改", { chatType: "group", chatId: "room", mentioned: true });
        const store = f.app.store, { approvalId, args, click } = approval(f, f.task('approve'));
        await vi.waitFor(() => expect(f.transport.push).toHaveBeenCalledWith("owner", { card: expect.objectContaining({ task_id: approvalId, sub_title_text: args }) }));
        const payload = f.transport.push.mock.calls[0][1];
        if (!("card" in payload))
            throw new Error("missing approval card");
        const button = payload.card.button_list.find(b => b.text === (allow ? "同意" : "拒绝"));
        const decide = vi.spyOn(f.app.runtime, "decide");
        await click("other", button.key);
        await click("owner", button.key + "tampered");
        expect(decide).not.toHaveBeenCalled();
        await click("owner", button.key);
        await click("owner", button.key);
        expect(decide).toHaveBeenCalledTimes(1);
        expect(store.get("SELECT status FROM approvals WHERE id=?", approvalId)?.status).toBe(allow ? "approved" : "rejected");
        expect(f.transport.update).toHaveBeenCalledWith("click", expect.objectContaining({ main_title: { title: allow ? "已同意" : "已拒绝" } }), "owner");
    });
    it("revokes offline authorization on disconnect, disable and removal and rejects stale transport callbacks", async () => {
        const f = await fixture();
        await f.connect();
        await f.bind();
        await f.message("task", "工作");
        const task = { id: f.task("task"), authorized_session_id: f.app.store.session };
        const auth = () => f.app.identity.authorizeTask(task);
        expect(await auth()).toBe(true);
        // The daily dedupe cleanup must not erase the authorization anchor of a long-running task.
        f.app.store.run("DELETE FROM personal_wecom_messages WHERE message_id='task'");
        expect(await auth()).toBe(true);
        const previous = f.events();
        previous.status("idle");
        expect(await auth()).toBe(false);
        previous.status("connected");
        expect(await auth()).toBe(true);
        f.app.wecom.toggle({ ...f.current(), enabled: false });
        previous.status("connected");
        expect(await auth()).toBe(false);
        expect(f.current().connection).toBe("disabled");
        f.app.wecom.toggle({ ...f.current(), enabled: true });
        await vi.waitFor(() => expect(f.current().connection).toBe("connected"));
        expect(await auth()).toBe(true);
        f.app.wecom.remove({ ...f.current() });
        expect(await auth()).toBe(false);
        expect(f.app.wecom.isExternalTask(task.id)).toBe(true);
        expect(f.app.wecom.state().apps).toEqual([]);
        expect(f.app.store.all("SELECT * FROM personal_wecom_messages")).toEqual([]);
        await f.connect();
        await f.bind();
        expect(await auth()).toBe(false);
    });
    it('never revives a root, job or previously sent approval after changing the receiver back', async () => {
        const f = await fixture();
        await f.connect();
        await f.bind();
        await f.message('old', '工作');
        const root = f.task('old'), store = f.app.store;
        const job = f.app.jobs.start({ botId: f.botId, title: '后台', prompt: '继续', sourceKey: id(), originTaskId: root });
        const card = approval(f, job.taskId);
        await vi.waitFor(() => expect(f.transport.reply).toHaveBeenCalledWith('req-old', { card: expect.objectContaining({ task_id: card.approvalId }) }));
        expect(f.app.wecom.authorization({ id: job.taskId })).toBe(true);
        f.app.wecom.save({ ...f.current(), botId: store.createBot('替换') });
        f.app.wecom.save({ ...f.current(), botId: f.botId });
        for (const task of [root, job.taskId])
            expect(await f.app.identity.authorizeTask({ id: task, authorized_session_id: store.session })).toBe(false);
        const decide = vi.spyOn(f.app.runtime, 'decide');
        await card.click('owner', 'allow:' + card.digest);
        expect(decide).not.toHaveBeenCalled();
        f.transport.reply.mockClear();
        f.app.agents.publish(f.botId, 'assistant', 'message', '旧消息', 'answer:old', root);
        await f.message('new', '新工作');
        await tick();
        expect(f.transport.reply).not.toHaveBeenCalled();
        expect(f.transport.push).not.toHaveBeenCalled();
        expect(f.task('new')).not.toBe(root);
        expect(f.app.wecom.authorization({ id: f.task('new') })).toBe(true);
    });
    it.each([
        ['tool.' + 'a'.repeat(30), '{}'], ['agent.update', JSON.stringify({ text: '中'.repeat(113) })],
        ['secret.read', '{}'], ['agent.update', '{"access_token":"not-for-chat"}'],
    ])('requires in-app approval for undisplayable or sensitive operations: %s %s', async (tool, args) => {
        const f = await fixture();
        await f.connect();
        await f.bind();
        await f.message('approval', '工作');
        const { click, approvalId, digest } = approval(f, f.task('approval'), tool, args);
        await vi.waitFor(() => expect(f.transport.reply).toHaveBeenCalledWith('req-approval', { markdown: '请在 NexBot 中审批此操作' }));
        const decide = vi.spyOn(f.app.runtime, 'decide');
        f.app.store.run('UPDATE personal_wecom_outbound SET actionable=1 WHERE source_key=?', 'approval:' + approvalId);
        await click('owner', 'allow:' + digest);
        expect(decide).not.toHaveBeenCalled();
    });
    it('protects verified and fresh registrations but fences an expired claimant on takeover', async () => {
        const old = await fixture(false), next = await fixture();
        for (const [here, other] of [[old, next], [next, old]]) {
            here.app.wecom.otherWorkspaces = () => [other.app.wecom];
        }
        old.app.wecom.save(old.config);
        await tick();
        expect(() => next.app.wecom.save(next.config)).toThrow('此 BotID 已添加');
        const stale = old.events();
        old.app.store.run('UPDATE personal_wecom_apps SET created_at=?', Date.now() - 16 * 60_000);
        await next.connect();
        stale.status('connected');
        expect(old.current().enabled).toBe(false);
        expect(old.app.store.get('SELECT verified_at FROM personal_wecom_apps')?.verified_at).toBeNull();
        next.app.store.run('UPDATE personal_wecom_apps SET created_at=0');
        const verified = next.app.store.get('SELECT verified_at FROM personal_wecom_apps')?.verified_at;
        expect(verified).toEqual(expect.any(Number));
        next.events().status('idle');
        next.events().status('connected');
        expect(next.app.store.get('SELECT verified_at FROM personal_wecom_apps')?.verified_at).toBe(verified);
        expect(() => old.app.wecom.toggle({ ...old.current(), enabled: true })).toThrow('此 BotID 已添加');
    });
    it.each(['single', 'group'])('routes only the formal job question to the originating %s audience', async (chatType) => {
        const f = await fixture();
        await f.connect();
        await f.bind();
        const chatId = chatType === 'single' ? 'owner' : 'room';
        await f.message('origin', '开始', { chatId, chatType, mentioned: true });
        const store = f.app.store, job = f.app.jobs.start({ botId: f.botId, title: '报告', prompt: '询问', sourceKey: id(), originTaskId: f.task('origin') });
        f.app.agents.publish(f.botId, 'assistant', 'message', '中间日志', 'answer:internal', job.taskId);
        store.insert('agent_job_reports', { id: id(), job_id: job.jobId, task_id: job.taskId, state: 'question', summary: '还需信息', question: '何时开始？', automatic: 0, created_at: Date.now() });
        store.run("UPDATE tasks SET status='succeeded',ended_at=? WHERE id=?", Date.now(), job.taskId);
        f.app.jobs.settle(job.taskId);
        await vi.waitFor(() => expect(f.transport.push).toHaveBeenCalledWith(chatId, { markdown: expect.stringContaining('何时开始？') }));
        f.app.wecom.scan();
        await tick();
        expect(f.transport.push).toHaveBeenCalledTimes(1);
        expect(JSON.stringify(f.transport.reply.mock.calls)).not.toContain('中间日志');
    });
});
describe('WeCom attachment download limits', () => {
    it('accepts a maximum-size attachment with encryption padding and an encoded filename', async () => {
        const key = randomBytes(32), cipher = createCipheriv('aes-256-cbc', key, key.subarray(0, 16));
        cipher.setAutoPadding(false);
        const bytes = Buffer.alloc(attachmentLimit, 42), padding = 32 - bytes.length % 32;
        const ciphertext = Buffer.concat([cipher.update(bytes), cipher.update(Buffer.alloc(padding, padding)), cipher.final()]);
        const fetcher = vi.fn().mockResolvedValue(new Response(new Uint8Array(ciphertext), { headers: {
                'content-length': String(ciphertext.length), 'content-disposition': "attachment; filename*=UTF-8''%E7%AC%94%E8%AE%B0.txt",
            } }));
        const result = await downloadAttachment({ ...attachment, aeskey: key.toString('base64') }, { fetcher });
        expect(result.filename).toBe('笔记.txt');
        expect(result.buffer.equals(bytes)).toBe(true);
    });
    it.each([true, false])('aborts oversize ciphertext before decryption (declared size: %s)', async (declared) => {
        let signal;
        const body = new ReadableStream({ start(controller) {
                controller.enqueue(new Uint8Array(attachmentLimit));
                controller.enqueue(new Uint8Array(65537));
            } });
        const fetcher = vi.fn().mockImplementation(async (_url, init) => {
            signal = init?.signal;
            return new Response(body, { headers: declared ? { 'content-length': String(attachmentLimit + 65537) } : {} });
        });
        await expect(downloadAttachment(attachment, { fetcher })).rejects.toThrow('附件过大');
        expect(signal?.aborted).toBe(true);
        expect(body.locked).toBe(false);
    });
    it('rejects non-HTTPS, loopback/private targets and redirects to private addresses', async () => {
        await expect(downloadAttachment({ ...attachment, url: 'http://example.com/file' })).rejects.toThrow();
        await expect(downloadAttachment({ ...attachment, url: 'https://127.0.0.1/file' })).rejects.toThrow(/不允许访问本机或私有网络地址/);
        const redirectFetch = vi.fn().mockResolvedValueOnce(new Response(null, { status: 302, headers: { location: 'https://127.0.0.1/secret' } }));
        await expect(downloadAttachment(attachment, { fetcher: redirectFetch })).rejects.toThrow(/不允许访问本机或私有网络地址/);
    });
    it('enforces two downloads per connector and four across workspaces; a failure releases its slot', async () => {
        const active = [], gates = [];
        const jobs = ['a', 'a', 'a', 'b', 'b', 'c'].map((connector, index) => withDownloadSlot(connector, async () => {
            active.push(connector);
            expect(active.length).toBeLessThanOrEqual(4);
            expect(active.filter(key => key === connector).length).toBeLessThanOrEqual(2);
            await new Promise(resolve => { gates[index] = resolve; });
            active.splice(active.indexOf(connector), 1);
            if (index === 0)
                throw new Error('fixture');
        }));
        const finished = Promise.allSettled(jobs);
        expect(active).toEqual(['a', 'a', 'b', 'b']);
        gates[0]();
        await tick();
        expect(gates[2]).toBeDefined();
        gates[3]();
        await tick();
        expect(gates[5]).toBeDefined();
        for (const open of gates)
            open();
        expect((await finished).map(result => result.status)).toEqual(['rejected', ...Array(5).fill('fulfilled')]);
    });
});
