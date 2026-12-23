import { bindForwardFiles, checkForwardQuota, linkedFiles, prepareForwardFiles } from './forward-files.ts';
import { canonical, hash, id, now, text } from './store.ts';
import { vectorCache } from './vector-cache.ts';
export class MessageActions {
    store;
    agents;
    constructor(store, agents) {
        this.store = store;
        this.agents = agents;
    }
    destinations() {
        return this.store.all(`SELECT b.id botId,b.name,NULL conversationId,NULL groupId FROM bots b
      WHERE b.status='active' AND b.workspace_id=? AND b.owner_user_id=?
      UNION ALL SELECT b.id,b.name || ' · ' || c.title,c.id,NULL FROM agent_topics p
      JOIN bots b ON b.id=p.bot_id JOIN conversations c ON c.id=p.conversation_id
      WHERE b.status='active' AND b.workspace_id=? AND b.owner_user_id=? AND c.status='open'
      UNION ALL SELECT NULL,'群聊 · ' || name,NULL,id FROM native_groups WHERE archived=0
      ORDER BY name`, this.store.workspace, this.store.owner, this.store.workspace, this.store.owner);
    }
    scope(bot, group) {
        if (group != null) {
            const groupId = text(group, 100);
            if (bot != null || !this.store.get("SELECT id FROM native_groups WHERE id=?", groupId))
                throw new Error("群聊不存在");
            return { groupId };
        }
        const botId = text(bot, 100);
        this.agents.ensure(botId);
        return { botId };
    }
    selected(scope, ids) {
        const selection = JSON.stringify(ids);
        const rows = scope.groupId
            ? this.store.all("SELECT * FROM group_messages WHERE group_id=? AND id IN (SELECT value FROM json_each(?)) ORDER BY seq", scope.groupId, selection)
            : this.store.all(`SELECT m.* FROM agent_messages m WHERE m.bot_id=? AND m.id IN (SELECT value FROM json_each(?))
          AND NOT EXISTS(SELECT 1 FROM conversations c WHERE c.id=m.conversation_id AND c.status='deleted') ORDER BY m.seq`, scope.botId, selection);
        if (rows.length !== ids.length)
            throw new Error("选中的消息已变化");
        return rows;
    }
    remove(scope, rows) {
        const fresh = rows.filter(row => row.deleted_at === null);
        if (!fresh.length)
            return { ok: true };
        const jobId = id(), time = now(), selection = JSON.stringify(fresh.map(row => row.id));
        if (scope.groupId) {
            this.store.run("UPDATE group_messages SET deleted_at=? WHERE id IN (SELECT value FROM json_each(?))", time, selection);
        }
        else {
            this.store.run("UPDATE agent_messages SET deleted_at=? WHERE id IN (SELECT value FROM json_each(?))", time, selection);
        }
        this.store.insert('message_deletion_jobs', { id: jobId, bot_id: scope.botId ?? null, group_id: scope.groupId ?? null, message_ids: selection, created_at: time });
        vectorCache(this.store).invalidate();
        this.store.run('UPDATE sync_state SET privacy_epoch=privacy_epoch+1 WHERE id=1');
        return { ok: true, jobId };
    }
    entries(scope, rows, includeFileNames) {
        const names = new Map(this.store.all("SELECT id,name FROM bots").map(row => [row.id, row.name]));
        return (scope.groupId ? rows : this.agents.projectMessages(rows)).map(row => {
            const author = row.author ?? (row.role === 'user' ? '我' : row.role === 'system' ? '系统' : names.get(row.sender_bot_id ?? row.bot_id) ?? 'Agent');
            const files = scope.groupId && includeFileNames ? this.store.all("SELECT name FROM group_files WHERE message_id=? ORDER BY rowid", row.id) : [];
            const body = includeFileNames ? String(row.content).replace(/(!?)\[([^\]\n]*)\]\(\/api\/attachments\/[\w-]+\)/g, (_link, image, name) => `${image ? '图片' : '附件'}：${name || '未命名'}`) : row.content;
            const content = [body, ...files.map(file => `附件：${file.name}`)].filter(Boolean).join('\n');
            return `${author} · ${new Date(Number(row.created_at)).toISOString()}\n${content}`;
        });
    }
    forward(data, parts, session, receipt) {
        const target = this.scope(data.targetBotId, data.targetGroupId);
        if (target.groupId) {
            if (data.targetConversationId != null || !this.store.get("SELECT id FROM native_groups WHERE id=? AND archived=0", target.groupId))
                throw new Error("目标群聊不可用");
            for (const part of parts) {
                const root = id(), messageId = id();
                this.store.insert('group_roots', { id: root, session_id: session });
                this.store.insert('group_messages', { id: messageId, group_id: target.groupId, root_id: root, author: '我', content: part.content, mentions: '[]', route: 'quiet', created_at: now() });
                bindForwardFiles(this.store, part, messageId, target, session);
            }
            this.store.run('UPDATE native_groups SET updated_at=? WHERE id=?', now(), target.groupId);
        }
        else {
            const botId = target.botId;
            if (!this.store.get("SELECT id FROM bots WHERE id=? AND status='active'", botId))
                throw new Error("目标助手不可用");
            const topic = data.targetConversationId == null ? null : text(data.targetConversationId, 100);
            if (topic && this.agents.topic(botId, topic).status !== 'open')
                throw new Error("目标话题已关闭");
            parts.forEach((part, index) => {
                const messageId = this.agents.publish(botId, 'user', 'message', part.content, `forward:${receipt}:${index}`, null, null, now(), topic);
                if (!messageId)
                    throw new Error("转发消息未保存");
                bindForwardFiles(this.store, part, messageId, target, session);
            });
        }
    }
    async apply(action, data, session, reauthorize) {
        const scope = this.scope(data.botId, data.groupId);
        if (!Array.isArray(data.messageIds) || !data.messageIds.length || data.messageIds.length > 500)
            throw new Error("请选择 1 至 500 条消息");
        const ids = [...new Set(data.messageIds.map(value => text(value, 100)))].sort();
        if (action !== 'forward')
            return this.store.transaction(() => {
                const rows = this.selected(scope, ids);
                if (action === 'delete')
                    return this.remove(scope, rows);
                if (rows.some(row => row.deleted_at !== null))
                    throw new Error("选中的消息已删除");
                return { text: this.entries(scope, rows, true).join('\n\n') };
            });
        const receipt = text(data.clientId, 160);
        const digest = hash(canonical([scope, ids, data.targetBotId ?? null, data.targetGroupId ?? null, data.targetConversationId ?? null, data.mode]));
        const replay = () => {
            const existing = this.store.get("SELECT request_hash FROM message_forward_receipts WHERE id=?", receipt);
            if (existing && existing.request_hash !== digest)
                throw new Error("转发请求已变化");
            return !!existing;
        };
        if (replay())
            return { ok: true };
        if (data.mode !== 'individual' && data.mode !== 'merged')
            throw new Error("转发方式无效");
        if (this.selected(scope, ids).some(row => row.deleted_at !== null))
            throw new Error("选中的消息已删除");
        const selection = JSON.stringify(ids), group = !!scope.groupId, toGroup = data.targetGroupId != null;
        const metadata = linkedFiles(this.store, group, selection);
        const total = metadata.reduce((sum, file) => sum + Number(file.size), 0);
        checkForwardQuota(this.store, toGroup, total);
        const files = await prepareForwardFiles(this.store, group, metadata);
        await reauthorize();
        return this.store.transaction(() => {
            if (replay())
                return { ok: true };
            const rows = this.selected(scope, ids);
            if (rows.some(row => row.deleted_at !== null))
                throw new Error("选中的消息已删除");
            if (canonical(metadata) !== canonical(linkedFiles(this.store, group, selection)))
                throw new Error("附件已变化，请重新选择");
            checkForwardQuota(this.store, toGroup, total);
            const entries = this.entries(scope, rows, !group && toGroup).map((entry, index) => {
                const linked = files.filter(file => file.messageId === rows[index].id);
                for (const file of linked) {
                    if (group && !toGroup)
                        entry += `\n[${file.name.replace(/[[\]\\]/g, '_')}](/api/attachments/${file.id})`;
                    if (!group)
                        entry = entry.replaceAll('/api/attachments/' + file.original, () => toGroup ? file.name : '/api/attachments/' + file.id);
                }
                return { content: entry, files: linked };
            });
            const parts = data.mode === 'merged' ? [{ content: entries.map(entry => entry.content).join('\n\n'), files }] : entries;
            if (parts.some(part => part.content.length > 1_000_000))
                throw new Error("转发内容过长，请分批转发");
            this.forward(data, parts.map(part => ({ ...part, content: '[转发聊天记录]\n' + part.content })), session, receipt);
            this.store.insert('message_forward_receipts', { id: receipt, request_hash: digest });
            return { ok: true };
        });
    }
}
