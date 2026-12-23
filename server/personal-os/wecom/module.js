import { publicFailureText } from "../../../shared/public-errors.ts";
import { randomInt } from "node:crypto";
import { looksSecret, maskText } from "../../../shared/secrets.ts";
import { appOnlyApproval, channelOrigin } from "../channel-tasks.ts";
import { attachmentLimit } from "../chat-files.ts";
import { canonical, hash, id, now, optionalText, text } from "../store.ts";
import { sdkTransport, withDownloadSlot } from "./transport.ts";
const appQuery = `SELECT a.*,c.enabled,c.version,b.name bot_name,b.status bot_status FROM personal_wecom_apps a
  JOIN personal_connectors c ON c.id=a.connector_id JOIN bots b ON b.id=a.bot_id WHERE b.status!='deleted'`;
const approvalQuery = `SELECT a.id,a.status,a.argument_hash,a.expires_at,t.task_id,t.tool_name,t.arguments_json,t.authorization_snapshot_json
  FROM approvals a JOIN tool_calls t ON t.id=a.tool_call_id`;
const day = 86_400_000;
function providerRejected(error) {
    return !!error && typeof error === "object" && "errcode" in error && typeof error.errcode === "number" && error.errcode !== 0;
}
/** Stay inside the proactive Markdown limit even when a passive reply falls back to a push. */
function chunks(content) {
    const parts = [];
    let part = "", bytes = 0;
    for (const char of content) {
        const size = Buffer.byteLength(char);
        if (bytes + size > 4096) {
            parts.push(part);
            part = "";
            bytes = 0;
        }
        part += char;
        bytes += size;
    }
    if (part)
        parts.push(part);
    return parts;
}
export class WecomModule {
    store;
    changed;
    agents;
    runtime;
    files;
    vault;
    options;
    sockets = new Map();
    chats = new Map();
    pending = new Set();
    timer;
    scanning = false;
    scanAgain = false;
    closed = false;
    lastPruned = 0;
    /** Account-workspace services share one provider-side connection per BotID. */
    otherWorkspaces = () => [];
    availableInWorkspace(botId) {
        return !this.otherWorkspaces().some(other => other.holdsRegistration(botId));
    }
    holdsRegistration(botId) {
        return !!this.store.get('SELECT 1 FROM personal_wecom_apps WHERE wecom_bot_id=? AND (verified_at IS NOT NULL OR created_at>?)', botId, now() - 15 * 60_000);
    }
    releaseExpiredRegistration(botId) {
        const app = this.store.get(appQuery + ' AND a.wecom_bot_id=? AND a.verified_at IS NULL AND a.created_at<=? AND c.enabled=1', botId, now() - 15 * 60_000);
        if (app)
            this.toggle({ id: app.connector_id, version: app.version, enabled: false });
    }
    constructor(store, changed, agents, runtime, files, vault, options = {}) {
        this.store = store;
        this.changed = changed;
        this.agents = agents;
        this.runtime = runtime;
        this.files = files;
        this.vault = vault;
        this.options = options;
    }
    state() {
        return { apps: this.store.all(appQuery + " ORDER BY a.created_at").map(row => {
                const valid = row.bind_code && Number(row.bind_expires_at) > now() && row.enabled === 1;
                return { id: String(row.connector_id), wecomBotId: String(row.wecom_bot_id), name: row.name,
                    botId: String(row.bot_id), botName: String(row.bot_name), connection: row.connection,
                    enabled: row.enabled === 1, version: Number(row.version), error: row.error ? publicFailureText(row.error, "连接失败，请稍后重试") : null, ownerBound: !!row.owner_userid,
                    bindCode: valid ? this.store.decrypt(String(row.bind_code)) : null, bindExpiresAt: valid ? Number(row.bind_expires_at) : null };
            }) };
    }
    checked(data) {
        const app = this.store.get(appQuery + " AND a.connector_id=?", text(data.id, 100));
        if (!app || app.version !== data.version)
            throw new Error("连接器已变化，请刷新后重试");
        return app;
    }
    issueCode(connectorId) {
        const code = String(randomInt(100000, 1000000));
        this.store.run("UPDATE personal_wecom_apps SET bind_code=?,bind_expires_at=?,bind_attempts=0 WHERE connector_id=?", this.store.encrypt(code), now() + 15 * 60_000, connectorId);
        return code;
    }
    save(data) {
        const app = data.id ? this.checked(data) : undefined;
        const botId = text(data.botId ?? app?.bot_id, 100);
        if (!this.store.get("SELECT 1 FROM bots WHERE id=? AND status='active' AND workspace_id=? AND owner_user_id=? AND id NOT IN (SELECT bot_id FROM external_bots)", botId, this.store.workspace, this.store.owner))
            throw new Error("助手不存在");
        const name = optionalText(data.name ?? app?.name, 80) || null;
        const secret = optionalText(data.secret, 512);
        const wecomBotId = text(data.wecomBotId ?? app?.wecom_bot_id, 128);
        const connectorId = String(app?.connector_id ?? id());
        if (app && wecomBotId !== app.wecom_bot_id)
            throw new Error("更换 BotID 需添加新连接");
        if (!app && (!secret || !this.availableInWorkspace(wecomBotId) || this.store.get("SELECT 1 FROM personal_wecom_apps WHERE wecom_bot_id=?", wecomBotId)))
            throw new Error(secret ? "此 BotID 已添加" : "请输入 Secret");
        this.store.transaction(() => {
            if (app) {
                this.store.run("UPDATE personal_wecom_apps SET name=?,bot_id=?,bot_secret=? WHERE connector_id=?", name, botId, secret ? this.store.encrypt(secret) : app.bot_secret, connectorId);
            }
            else {
                this.store.insert("personal_connectors", { id: connectorId, ...this.store.scope(), name: name || "企业微信", kind: "wecom", transport: "http", url: "wss://openws.work.weixin.qq.com", created_at: now() });
                this.store.insert("personal_wecom_apps", { connector_id: connectorId, wecom_bot_id: wecomBotId, bot_secret: this.store.encrypt(secret), name, bot_id: botId, connection: "idle", created_at: now() });
                this.issueCode(connectorId);
            }
        });
        if (!app)
            for (const other of this.otherWorkspaces())
                other.releaseExpiredRegistration(wecomBotId);
        if (!app || secret)
            this.reconnect(connectorId);
        this.changed();
        return { id: connectorId };
    }
    bindStart(data) {
        const app = this.checked(data);
        if (app.owner_userid || !app.enabled)
            throw new Error("当前连接无法生成绑定码");
        const code = this.store.transaction(() => {
            this.store.run("UPDATE personal_connectors SET version=version+1 WHERE id=?", app.connector_id);
            return this.issueCode(String(app.connector_id));
        });
        this.changed();
        return { code };
    }
    toggle(data) {
        const app = this.checked(data);
        if (typeof data.enabled !== "boolean")
            throw new Error("启用状态无效");
        if (data.enabled && app.bot_status !== "active")
            throw new Error("请选择有效的接收助手");
        if (data.enabled && !this.availableInWorkspace(String(app.wecom_bot_id)))
            throw new Error('此 BotID 已添加');
        this.store.run("UPDATE personal_connectors SET enabled=?,version=version+1 WHERE id=?", Number(data.enabled), app.connector_id);
        this.reconnect(String(app.connector_id));
        this.changed();
        return { ok: true };
    }
    remove(data) {
        const app = this.checked(data);
        this.store.run("DELETE FROM personal_connectors WHERE id=?", app.connector_id);
        this.detachDeleted([String(app.connector_id)]);
        this.changed();
        return { ok: true };
    }
    pauseReceiver(botId) {
        for (const app of this.store.all(appQuery + " AND a.bot_id=? AND c.enabled=1", botId))
            this.toggle({ id: app.connector_id, version: app.version, enabled: false });
    }
    detachDeleted(ids) {
        for (const connectorId of ids) {
            const socket = this.sockets.get(connectorId);
            this.sockets.delete(connectorId);
            socket?.transport?.close();
        }
    }
    track(work) {
        const job = work.catch(() => { if (!this.closed)
            console.warn("企业微信通道操作失败"); });
        this.pending.add(job);
        void job.then(() => this.pending.delete(job));
        return job;
    }
    start() {
        if (this.closed || this.timer)
            return;
        this.store.run("UPDATE personal_wecom_outbound SET state='unknown' WHERE state='sending'");
        for (const app of this.store.all(appQuery))
            this.reconnect(String(app.connector_id));
        const maintain = () => {
            if (now() - this.lastPruned >= 60 * 60_000) {
                this.lastPruned = now();
                this.store.run("DELETE FROM personal_wecom_messages WHERE created_at<? AND (state!='processing' OR lease_until<=?)", now() - day, now());
            }
            this.scan();
        };
        maintain();
        this.timer = setInterval(maintain, 15_000);
        this.timer.unref();
    }
    reconnect(connectorId) {
        this.detachDeleted([connectorId]);
        const app = this.store.get(appQuery + " AND a.connector_id=?", connectorId);
        if (!app || this.closed)
            return;
        if (app.enabled && app.bot_status !== "active") {
            this.store.run("UPDATE personal_connectors SET enabled=0,version=version+1 WHERE id=?", connectorId);
        }
        const enabled = app.enabled === 1 && app.bot_status === "active";
        this.store.run("UPDATE personal_wecom_apps SET connection=?,error=NULL WHERE connector_id=?", enabled ? "idle" : "disabled", connectorId);
        if (!enabled)
            return;
        if (!this.availableInWorkspace(String(app.wecom_bot_id)))
            return;
        const socket = { connected: false };
        this.sockets.set(connectorId, socket);
        const current = () => !this.closed && this.sockets.get(connectorId) === socket;
        const status = (connection, error) => {
            if (!current())
                return;
            socket.connected = connection === "connected";
            if (socket.connected && !this.availableInWorkspace(String(app.wecom_bot_id))) {
                this.detachDeleted([connectorId]);
                return;
            }
            this.store.run("UPDATE personal_wecom_apps SET connection=?,error=?,verified_at=CASE WHEN ?='connected' THEN COALESCE(verified_at,?) ELSE verified_at END WHERE connector_id=?", connection, error ?? null, connection, now(), connectorId);
            this.changed();
            if (socket.connected) {
                for (const other of this.otherWorkspaces())
                    other.releaseExpiredRegistration(String(app.wecom_bot_id));
                this.runtime.startRecovered();
            }
        };
        this.track((async () => {
            try {
                const transport = await (this.options.transport ?? sdkTransport)(String(app.wecom_bot_id), this.store.decrypt(String(app.bot_secret)), {
                    status, message: event => this.enqueue(connectorId, socket, event),
                    card: event => this.track(this.click(connectorId, socket, event)),
                });
                if (!current()) {
                    transport.close();
                    return;
                }
                socket.transport = transport;
                transport.connect();
            }
            catch {
                status("error", "企业微信连接失败，请检查配置");
            }
        })());
    }
    active(connectorId, socket) {
        if (this.closed || !socket.connected || this.sockets.get(connectorId) !== socket)
            return;
        return this.store.get(appQuery + " AND a.connector_id=? AND c.enabled=1 AND b.status='active'", connectorId);
    }
    enqueue(connectorId, socket, msg) {
        const generation = this.active(connectorId, socket)?.receiver_generation;
        if (generation == null)
            return Promise.resolve();
        const key = JSON.stringify([connectorId, msg.chatId]);
        const work = this.track((this.chats.get(key) ?? Promise.resolve()).then(() => this.receive(connectorId, socket, msg, generation)));
        this.chats.set(key, work);
        void work.then(() => { if (this.chats.get(key) === work)
            this.chats.delete(key); });
        return work;
    }
    async receive(connectorId, socket, msg, generation) {
        const app = this.active(connectorId, socket);
        if (!app || app.receiver_generation !== generation || !socket.transport || app.wecom_bot_id !== msg.wecomBotId || !msg.sender || !msg.chatId || !msg.messageId || msg.messageId.length > 190)
            return;
        if (msg.chatType === "group" ? !msg.mentioned : msg.chatType !== "single" || msg.chatId !== msg.sender)
            return;
        if (app.owner_userid ? app.owner_userid !== msg.sender : msg.chatType !== "single" || !/^\d{6}$/.test(msg.text.trim()))
            return;
        let content = msg.text.trim();
        if (msg.chatType === "group") {
            const prefix = app.name && "@" + app.name;
            content = prefix && (content === prefix || content.startsWith(prefix) && /\s/u.test(content.charAt(prefix.length)))
                ? content.slice(prefix.length).trimStart() : content.replace(/^@[^\s]+(?:\s+|$)/u, "");
        }
        if (!content && !msg.attachments.length)
            return;
        const lease = id(), at = now(), botId = String(app.bot_id);
        const clientId = 'wecom:' + hash(JSON.stringify([connectorId, msg.messageId]));
        const claimed = this.store.run(`INSERT INTO personal_wecom_messages(message_id,wecom_bot_id,chat_id,chat_type,req_id,sender_userid,created_at,state,lease_until,lease_token)
      VALUES(?,?,?,?,?,?,?,'processing',?,?) ON CONFLICT(wecom_bot_id,message_id) DO UPDATE SET state='processing',created_at=excluded.created_at,
      lease_until=excluded.lease_until,lease_token=excluded.lease_token,req_id=excluded.req_id WHERE chat_id=excluded.chat_id AND chat_type=excluded.chat_type
      AND sender_userid=excluded.sender_userid AND (state='failed' OR (state='processing' AND lease_until<=excluded.created_at))`, msg.messageId, msg.wecomBotId, msg.chatId, msg.chatType, msg.reqId || null, msg.sender, at, at + 5 * 60_000, lease);
        if (!claimed.changes)
            return;
        const finish = (state, taskId = null, seq = null) => this.store.run(`UPDATE personal_wecom_messages
      SET state=?,task_id=?,input_seq=?,lease_until=NULL,lease_token=NULL WHERE wecom_bot_id=? AND message_id=? AND lease_token=?`, state, taskId, seq, msg.wecomBotId, msg.messageId, lease).changes;
        const live = () => this.active(connectorId, socket)?.receiver_generation === generation;
        const notify = (message) => this.deliver(app, socket, msg.chatId, msg.reqId, { markdown: message }, live);
        let accepted;
        try {
            if (!app.owner_userid) {
                const bound = this.store.transaction(() => {
                    if (!finish('completed') || !app.bind_code || Number(app.bind_expires_at) <= now())
                        return false;
                    if (this.store.decrypt(String(app.bind_code)) !== msg.text.trim()) {
                        this.store.run('UPDATE personal_wecom_apps SET bind_attempts=bind_attempts+1,bind_code=CASE WHEN bind_attempts>=9 THEN NULL ELSE bind_code END WHERE connector_id=?', connectorId);
                        return false;
                    }
                    this.store.run('UPDATE personal_wecom_apps SET owner_userid=?,bind_code=NULL,bind_expires_at=NULL WHERE connector_id=?', msg.sender, connectorId);
                    return true;
                });
                if (bound) {
                    this.changed();
                    await notify('已绑定主人');
                }
                return;
            }
            if (this.store.get('SELECT 1 FROM agent_topic_inputs WHERE client_id=? AND bot_id=?', clientId, botId)) {
                finish('completed');
                return;
            }
            if (msg.attachments.length > 5)
                throw new Error("附件过多");
            const downloads = [];
            for (const file of msg.attachments) {
                const { buffer, filename } = await withDownloadSlot(connectorId, () => {
                    if (!live() || !socket.transport || !file.aeskey)
                        throw new Error('附件不可用');
                    return socket.transport.download(file);
                });
                if (!buffer.length || buffer.length > attachmentLimit)
                    throw new Error("附件过大");
                downloads.push({ data: buffer.toString("base64"), name: filename || (file.kind === "image" ? "图片" : "文件") });
            }
            const latest = this.active(connectorId, socket);
            if (!latest || latest.owner_userid !== msg.sender || latest.receiver_generation !== generation)
                throw new Error('接收助手已变化');
            accepted = this.store.transaction(() => {
                const ids = downloads.map(file => this.files.upload({ botId, ...file }, this.store.session).id);
                const input = [content, this.files.references(botId, ids, this.store.session)].filter(Boolean).join("\n");
                const sent = this.accept(app, msg, input, clientId);
                this.files.bind(ids, botId, clientId);
                if (!finish('completed', sent.taskId, sent.seq))
                    throw new Error('消息租约已变化');
                return sent;
            });
        }
        catch {
            if (finish('failed') && live())
                await notify('消息处理失败，请检查助手配置或附件后重新发送');
            return;
        }
        this.runtime.notifyAcceptedInput(accepted.conversationId, accepted.taskId);
    }
    accept(app, msg, content, clientId) {
        const botId = String(app.bot_id), scope = [app.connector_id, app.receiver_generation, msg.sender, msg.chatId];
        const matching = `o.connector_id=? AND o.receiver_generation=? AND o.sender_userid=? AND o.chat_id=? AND o.chat_type='single'`;
        const previous = msg.chatType === 'single' && this.store.get(`SELECT c.id FROM personal_wecom_task_origins o JOIN tasks t ON t.id=o.task_id
      JOIN conversations c ON c.id=t.conversation_id WHERE ${matching} AND c.status='open' AND NOT EXISTS
      (SELECT 1 FROM memory_forgotten_tasks WHERE task_id=t.id) ORDER BY o.rowid DESC LIMIT 1`, ...scope);
        let conversationId = previous ? String(previous.id) : '';
        const active = conversationId && this.store.get('SELECT id FROM tasks WHERE conversation_id=? AND ended_at IS NULL', conversationId);
        const reuse = active && this.visible(active.id) && this.store.get(`SELECT 1 FROM personal_wecom_task_origins o WHERE o.task_id=? AND ${matching}`, active.id, ...scope);
        if (!conversationId || (active && !reuse)) {
            conversationId = this.store.createConversation(botId, content.slice(0, 60));
            this.store.insert('agent_topics', { bot_id: botId, conversation_id: conversationId, audience: msg.chatType === 'single' ? 'private' : 'public',
                source_context: canonical({ channel: 'wecom', connectorId: app.connector_id, chatId: msg.chatId, chatType: msg.chatType }), created_at: now() });
        }
        if (this.store.get('SELECT 1 FROM conversation_inputs WHERE conversation_id=? AND client_message_id=?', conversationId, clientId))
            throw new Error('消息标识已使用');
        const taskId = this.store.accept(conversationId, content, clientId);
        if (!reuse)
            this.store.insert('personal_wecom_task_origins', { task_id: taskId, connector_id: app.connector_id, bot_id: botId,
                receiver_generation: app.receiver_generation, chat_id: msg.chatId, chat_type: msg.chatType, sender_userid: msg.sender });
        const messageId = this.agents.publish(botId, 'user', 'message', content, `agent-input:${botId}:${clientId}`, taskId);
        if (!messageId)
            throw new Error('企业微信消息未被接收');
        if (!reuse)
            this.store.insert('agent_task_links', { task_id: taskId, bot_id: botId, origin: 'owner', source_key: `owner-task:${taskId}` });
        this.store.insert('agent_topic_inputs', { bot_id: botId, client_id: clientId, request_hash: hash(content), conversation_id: conversationId,
            message_id: messageId, content, session_id: this.store.session, status: 'accepted', task_id: taskId });
        return { taskId, conversationId, seq: this.store.get('SELECT seq FROM agent_messages WHERE id=?', messageId).seq };
    }
    origin(taskId) {
        // The authorization receipt outlives the 24-hour message dedupe window.
        // Removing a connector leaves a destination-free tombstone, so a live app login cannot revive the task.
        return channelOrigin(this.store, taskId, current => this.store.get('SELECT * FROM personal_wecom_task_origins WHERE task_id=?', current));
    }
    isExternalTask(taskId) { return !!this.origin(taskId); }
    isGroupTask(taskId) { return this.origin(taskId)?.chat_type === "group"; }
    /** undefined means this task belongs to another authorization path. A deleted receipt still denies. */
    authorization(task) {
        const source = this.origin(String(task.id));
        if (!source)
            return undefined;
        return !!this.destination(source) && this.visible(task.id) && this.visible(source.task_id);
    }
    channelAuthorize(task) { return this.authorization(task) === true; }
    destination(source) {
        if (this.closed || !source.connector_id)
            return;
        const app = this.store.get(appQuery + " AND a.connector_id=? AND a.owner_userid=? AND a.bot_id=? AND a.receiver_generation=? AND c.enabled=1 AND b.status='active'", source.connector_id, source.sender_userid, source.bot_id, source.receiver_generation);
        if (app && this.sockets.get(String(app.connector_id))?.connected)
            return app;
    }
    async deliver(app, socket, chatId, reqId, payload, allowed) {
        const live = () => allowed() && this.active(String(app.connector_id), socket)?.receiver_generation === app.receiver_generation;
        const transport = socket.transport;
        if (!transport || !live())
            throw new Error("企业微信已断开");
        if (reqId) {
            try {
                return await transport.reply(reqId, payload);
            }
            catch (error) {
                if (!live() || !(providerRejected(error) || (error instanceof Error && /^(?:(?:reply|request|req_id) )?expired$/i.test(error.message))))
                    throw error;
            }
        }
        return transport.push(chatId, payload);
    }
    redact(value) { return maskText(value, this.vault.allMaskEntries(), { external: true }).text; }
    approvalPayload(row) {
        const tool = String(row.tool_name), args = String(row.arguments_json);
        const desc = this.redact(tool), summary = this.redact(args);
        if (appOnlyApproval(tool, args, row.authorization_snapshot_json) || looksSecret(tool + ' ' + args) || desc !== tool || summary !== args ||
            /"(?:[^"\\]*(?:password|secret|token|api[_-]?key|private[_-]?key|authorization|credential)|密码|密钥)"\s*:/i.test(args) ||
            /[\p{Cc}\p{Cf}]/u.test(desc + summary) || desc.length > 30 || summary.length > 112)
            return { markdown: '请在 NexBot 中审批此操作' };
        return { card: { card_type: 'button_interaction', task_id: String(row.id), main_title: { title: '请求审批', desc }, sub_title_text: summary,
                button_list: [{ text: '同意', style: 1, key: 'allow:' + row.argument_hash }, { text: '拒绝', style: 2, key: 'deny:' + row.argument_hash }] } };
    }
    async sendOnce(key, app, chatId, reqId, payload, allowed, answerId = null) {
        const socket = this.sockets.get(String(app.connector_id));
        if (!socket?.connected)
            return false;
        // Reserve before network I/O. WeCom has no client-supplied idempotency key for a proactive push.
        const claim = this.store.run(`INSERT INTO personal_wecom_outbound(source_key,wecom_bot_id,chat_id,created_at,answer_id,actionable) VALUES(?,?,?,?,?,?)
      ON CONFLICT(source_key) DO UPDATE SET state='sending',retry_at=NULL,actionable=excluded.actionable WHERE state='retry' AND retry_at<=excluded.created_at`, key, app.wecom_bot_id, chatId, now(), answerId, Number('card' in payload));
        if (!claim.changes)
            return this.store.get("SELECT state FROM personal_wecom_outbound WHERE source_key=?", key)?.state === "sent";
        try {
            const receipt = await this.deliver(app, socket, chatId, reqId, payload, allowed);
            this.store.run("UPDATE personal_wecom_outbound SET state='sent',message_id=? WHERE source_key=?", receipt, key);
            return true;
        }
        catch (error) {
            // A rejected push has no external effect. A lost ACK can represent a delivered message.
            const retry = providerRejected(error);
            this.store.run("UPDATE personal_wecom_outbound SET state=?,retry_at=? WHERE source_key=?", retry ? "retry" : "unknown", retry ? now() + 60_000 : null, key);
            this.store.audit("wecom.delivery.failed", "connector", String(app.connector_id), { source: key });
            return false;
        }
    }
    visible(taskId) {
        return !!this.store.get(`SELECT 1 FROM tasks t JOIN conversations c ON c.id=t.conversation_id WHERE t.id=? AND c.status!='deleted'
      AND NOT EXISTS(SELECT 1 FROM memory_forgotten_tasks WHERE task_id=t.id)`, taskId);
    }
    replyRequest(source, beforeSeq = Number.MAX_SAFE_INTEGER) {
        return String(this.store.get(`SELECT req_id FROM personal_wecom_messages WHERE task_id=? AND state='completed' AND input_seq<?
      ORDER BY input_seq DESC LIMIT 1`, source.task_id, beforeSeq)?.req_id ?? '');
    }
    scan() {
        if (this.closed || !this.sockets.size)
            return;
        if (this.scanning) {
            this.scanAgain = true;
            return;
        }
        this.scanning = true;
        this.track(Promise.resolve().then(async () => {
            if (this.closed)
                return;
            for (const row of this.store.all(`WITH candidates AS (
        SELECT a.id,NULL report_id FROM personal_wecom_task_origins o JOIN personal_wecom_apps w ON w.connector_id=o.connector_id
          AND w.bot_id=o.bot_id AND w.receiver_generation=o.receiver_generation JOIN agent_messages a ON a.task_id=o.task_id
          WHERE (a.role='assistant' AND a.kind='message' AND a.source_key LIKE 'answer:%') OR (a.role='system' AND a.kind='error')
        UNION ALL SELECT a.id,r.id FROM agent_job_reports r JOIN agent_messages a ON a.id=r.message_id AND a.task_id=r.task_id
          AND a.source_key='job-report:'||r.id WHERE a.role IN ('assistant','system'))
        SELECT a.*,p.report_id FROM candidates p JOIN agent_messages a ON a.id=p.id LEFT JOIN conversations c ON c.id=a.conversation_id
        WHERE a.deleted_at IS NULL AND (a.conversation_id IS NULL OR c.status!='deleted') AND NOT EXISTS(SELECT 1 FROM memory_forgotten_tasks WHERE task_id=a.task_id)
          AND NOT EXISTS(SELECT 1 FROM personal_wecom_outbound o WHERE o.answer_id=a.id AND
            (o.state IN ('unknown','sending') OR (o.state='retry' AND o.retry_at>?) OR (o.state='sent' AND o.source_key='answer:'||a.id)))
        ORDER BY a.created_at,a.seq`, now())) {
                const source = this.origin(String(row.task_id)), app = source && this.destination(source);
                if (!source || !app)
                    continue;
                if (row.report_id && source.chat_type === 'group' && this.runtime.isTopicTask(String(row.task_id))?.audience !== 'public')
                    continue;
                const allowed = () => !!this.destination(source) && this.visible(source.task_id) && this.visible(row.task_id) && !!this.store.get(`SELECT 1 FROM agent_messages a
          LEFT JOIN conversations c ON c.id=a.conversation_id WHERE a.id=? AND a.deleted_at IS NULL AND a.content=? AND (a.conversation_id IS NULL OR c.status!='deleted')`, row.id, row.content);
                const parts = chunks(source.chat_type === 'group' && row.role === 'system' ? '任务执行失败，请在 NexBot 中查看详情' : this.redact(String(row.content)));
                for (const [index, part] of parts.entries()) {
                    if (!allowed())
                        break;
                    const key = 'answer:' + row.id + (index === parts.length - 1 ? '' : ':' + index);
                    const reqId = index === 0 && !row.report_id ? this.replyRequest(source, row.seq) : '';
                    if (!await this.sendOnce(key, app, String(source.chat_id), reqId, { markdown: part }, allowed, String(row.id)))
                        break;
                }
            }
            for (const row of this.store.all(approvalQuery + ` WHERE a.status='pending' AND a.expires_at>? AND NOT EXISTS
        (SELECT 1 FROM personal_wecom_outbound WHERE source_key='approval:'||a.id AND (state!='retry' OR retry_at>?))`, now(), now())) {
                if (this.store.reviewingApprovals.has(String(row.id)))
                    continue;
                const source = this.origin(String(row.task_id));
                const app = source && this.destination(source);
                if (!source || !app)
                    continue;
                const owner = String(app.owner_userid), request = source.chat_type === 'single' ? this.replyRequest(source) : '';
                const allowed = () => !!this.destination(source) && this.visible(source.task_id) && this.visible(row.task_id);
                if (allowed())
                    await this.sendOnce('approval:' + row.id, app, owner, request, this.approvalPayload(row), allowed);
            }
        }).finally(() => {
            this.scanning = false;
            if (this.scanAgain) {
                this.scanAgain = false;
                this.scan();
            }
        }));
    }
    async click(connectorId, socket, frame) {
        const app = this.active(connectorId, socket), body = frame.body;
        if (!app || !body || !frame.headers.req_id || !app.owner_userid || body.aibotid !== app.wecom_bot_id || body.from.userid !== app.owner_userid || body.chattype === "group")
            return;
        const approvalId = body.event.task_id, key = body.event.event_key;
        if (!approvalId || !key)
            return;
        const row = this.store.get(approvalQuery + " WHERE a.id=?", approvalId);
        if (!row || !('card' in this.approvalPayload(row)))
            return;
        const allow = key === "allow:" + row.argument_hash;
        if (!allow && key !== "deny:" + row.argument_hash)
            return;
        const source = this.origin(String(row.task_id));
        if (!source || source.connector_id !== connectorId || !this.destination(source) || !this.visible(source.task_id) || !this.visible(row.task_id) ||
            !this.store.get("SELECT 1 FROM personal_wecom_outbound WHERE source_key=? AND wecom_bot_id=? AND chat_id=? AND actionable=1 AND state!='retry'", "approval:" + approvalId, app.wecom_bot_id, app.owner_userid))
            return;
        if (row.status === "pending")
            this.runtime.decide(approvalId, String(row.argument_hash), allow, this.store.session);
        const status = this.store.get("SELECT status FROM approvals WHERE id=?", approvalId)?.status;
        await socket.transport?.update(frame.headers.req_id, { card_type: "text_notice", task_id: approvalId,
            main_title: { title: status === "approved" || status === "consumed" ? "已同意" : status === "rejected" ? "已拒绝" : "已处理" } }, body.from.userid);
    }
    async close() {
        this.closed = true;
        clearInterval(this.timer);
        this.detachDeleted([...this.sockets.keys()]);
        await Promise.allSettled(this.pending);
        this.store.run("UPDATE personal_wecom_apps SET connection='idle',error=NULL WHERE connection!='disabled'");
    }
}
