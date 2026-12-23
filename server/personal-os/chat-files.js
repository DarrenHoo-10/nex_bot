import { CLI_IMAGE_MAX_BYTES, CLI_VIDEO_MAX_BYTES, cliMediaMime } from "../../shared/cli-images.ts";
import { chatArchiveMime, chatAttachmentReference, gifMime } from "../../shared/chat-attachments.ts";
import { hash, id, now, text } from "./store.ts";
export const attachmentLimit = CLI_IMAGE_MAX_BYTES;
export const videoAttachmentLimit = CLI_VIDEO_MAX_BYTES;
export const attachmentQuota = 200 * 1024 * 1024;
export function chatAttachmentName(value) {
    return text(value, 200).replace(/[\\/\r\n\0]/g, "_");
}
export function attachmentMime(bytes) {
    return cliMediaMime(bytes) ?? (bytes.subarray(0, 4).toString() === "%PDF" ? "application/pdf" : "application/octet-stream");
}
export function chatImageMime(bytes, mime) {
    return mime === "application/octet-stream" ? gifMime(bytes) ?? mime : mime;
}
const TERMINAL_TASK_STATUSES = new Set(["succeeded", "failed", "cancelled", "rejected"]);
/** Remove one attachment's inline image/link reference from a message body. */
export function withoutAttachmentReference(content, fileId) {
    const url = `/api/attachments/${text(fileId, 100)}`;
    const escaped = url.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    const reference = new RegExp(`!?\\[[^\\]\\n]*\\]\\(\\s*${escaped}(?:\\?[^)\\s]*)?(?:\\s+(?:"[^"\\n]*"|'[^'\\n]*'))?\\s*\\)`, "g");
    const cleaned = content
        .replace(reference, "")
        .replace(/^[ \t]{0,3}>[ \t]*$/gm, "")
        .replace(/^(?:[ \t]*\n)+/, "")
        .replace(/(?:\n[ \t]*)+$/, "")
        .replace(/[ \t]+$/, "")
        .replace(/\n{3,}/g, "\n\n");
    return cleaned.trim() ? cleaned : "";
}
export class ChatFiles {
    store;
    draining;
    drainAgain = false;
    inFlightUploadKeys = new Set();
    constructor(store) {
        this.store = store;
        store.db.exec("CREATE TABLE IF NOT EXISTS pending_attachment_deletions(object_key TEXT PRIMARY KEY, created_at INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, next_retry_at INTEGER NOT NULL DEFAULT 0) STRICT;");
        store.db.exec("CREATE TABLE IF NOT EXISTS pending_attachment_uploads(attachment_id TEXT NOT NULL, object_key TEXT NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY(attachment_id, object_key)) STRICT;");
        const columns = new Set(store.all("PRAGMA table_info(pending_attachment_deletions)").map((row) => String(row.name)));
        if (!columns.has("attempts"))
            store.db.exec("ALTER TABLE pending_attachment_deletions ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0;");
        if (!columns.has("next_retry_at"))
            store.db.exec("ALTER TABLE pending_attachment_deletions ADD COLUMN next_retry_at INTEGER NOT NULL DEFAULT 0;");
    }
    /** Moves any committed or pending-upload OSS keys for an attachment into pending_attachment_deletions inside the caller's transaction. */
    enqueueAttachmentDeletionInTx(fileId, at = now()) {
        const keys = new Set();
        const committed = this.store.get("SELECT object_key FROM attachment_objects WHERE attachment_id=?", fileId);
        if (typeof committed?.object_key === "string" && committed.object_key)
            keys.add(committed.object_key);
        for (const row of this.store.all("SELECT object_key FROM pending_attachment_uploads WHERE attachment_id=?", fileId)) {
            if (typeof row.object_key === "string" && row.object_key) {
                const referencedElsewhere = this.store.get("SELECT 1 FROM attachment_objects WHERE object_key=? AND attachment_id<>?", row.object_key, fileId);
                if (!referencedElsewhere)
                    keys.add(row.object_key);
            }
        }
        for (const key of keys) {
            this.store.run("INSERT INTO pending_attachment_deletions(object_key, created_at, attempts, next_retry_at) VALUES(?, ?, 0, 0) ON CONFLICT(object_key) DO UPDATE SET next_retry_at=0", key, at);
        }
        this.store.run("DELETE FROM pending_attachment_uploads WHERE attachment_id=?", fileId);
        return [...keys];
    }
    upload(data, sessionId) {
        const raw = typeof data.data === "string" ? data.data.trim() : "";
        if (!raw)
            throw new Error("文件编码无效");
        if (raw.length > Math.ceil(videoAttachmentLimit / 3) * 4)
            throw new Error("视频不能超过 25 MB");
        if (raw.length % 4 !== 0 || !/^[A-Za-z0-9+/]*={0,2}$/.test(raw))
            throw new Error("文件编码无效");
        const encoded = raw;
        const bytes = Buffer.from(encoded, "base64");
        const mime = chatImageMime(bytes, attachmentMime(bytes));
        const maxBytes = mime.startsWith("video/") ? videoAttachmentLimit : attachmentLimit;
        if (!bytes.length || bytes.length > maxBytes)
            throw new Error(mime.startsWith("video/") ? "视频不能超过 25 MB" : "文件不能超过 5 MB");
        return this.save({ botId: text(data.botId, 100), name: chatAttachmentName(data.name), mime, size: bytes.length, id: id() }, encoded, sessionId);
    }
    save(file, encoded, sessionId) {
        if (!this.store.get("SELECT id FROM bots WHERE id=? AND status='active'", file.botId))
            throw new Error("助手不存在");
        this.pruneUnbound();
        this.checkQuota(file.size);
        this.store.insert("chat_attachments", { id: file.id, bot_id: file.botId, session_id: sessionId, name: file.name, mime: file.mime, size: file.size, ciphertext: this.store.encrypt(encoded), created_at: now(), message_id: null });
        return file;
    }
    pruneUnbound() {
        const cutoff = now() - 86400_000;
        const where = "bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') AND message_id IS NULL AND created_at<? AND NOT EXISTS(SELECT 1 FROM transcript t JOIN conversations c ON c.id=t.conversation_id WHERE c.bot_id=chat_attachments.bot_id AND (t.source_key LIKE 'image:%' OR t.source_key LIKE 'attachment:%') AND instr(t.content,'/api/attachments/'||chat_attachments.id)>0) AND NOT EXISTS(SELECT 1 FROM todo_attachments ta JOIN todos td ON td.id=ta.todo_id WHERE ta.attachment_id=chat_attachments.id AND td.deleted_at IS NULL)";
        this.store.transaction(() => {
            const candidates = this.store.all(`SELECT id FROM chat_attachments WHERE ${where}`, cutoff)
                .map((row) => String(row.id))
                .filter((fileId) => !this.store.attachmentJobs.has(fileId));
            const at = now();
            for (const fileId of candidates) {
                this.enqueueAttachmentDeletionInTx(fileId, at);
                this.store.run("DELETE FROM chat_attachments WHERE id=? AND message_id IS NULL", fileId);
            }
        });
    }
    /** Asynchronously deletes queued OSS objects outside any DB transaction, with reference recheck and exponential backoff. */
    drainPendingDeletions(shouldStop = () => false) {
        if (this.draining) {
            this.drainAgain = true;
            return this.draining;
        }
        const objects = this.store.attachmentObjects;
        if (!objects?.delete)
            return Promise.resolve();
        const deleteObject = objects.delete.bind(objects);
        const MAX_CONCURRENCY = 4;
        this.draining = (async () => {
            do {
                this.drainAgain = false;
                const rows = this.store.all("SELECT object_key, attempts FROM pending_attachment_deletions WHERE next_retry_at<=? ORDER BY next_retry_at ASC, created_at ASC LIMIT 64", now());
                if (!rows.length)
                    break;
                let cursor = 0;
                const worker = async () => {
                    for (;;) {
                        if (shouldStop())
                            return;
                        const row = rows[cursor++];
                        if (!row)
                            return;
                        const key = String(row.object_key);
                        // Never delete an object key that currently has an in-flight upload/retry.
                        if (this.inFlightUploadKeys.has(key))
                            continue;
                        // If an outer transaction rolled back or re-attached this object, keep OSS intact and drop the queue entry.
                        if (this.store.get("SELECT 1 FROM attachment_objects WHERE object_key=? UNION ALL SELECT 1 FROM cli_agent_images WHERE object_key=? LIMIT 1", key, key)) {
                            this.store.run("DELETE FROM pending_attachment_deletions WHERE object_key=?", key);
                            continue;
                        }
                        try {
                            await deleteObject(key);
                            try {
                                this.store.run("DELETE FROM pending_attachment_deletions WHERE object_key=?", key);
                            }
                            catch { /* store closing */ }
                        }
                        catch (error) {
                            const nextAttempts = Number(row.attempts ?? 0) + 1;
                            const backoffMs = Math.min(60 * 60_000, 60_000 * (2 ** Math.min(nextAttempts - 1, 6)));
                            try {
                                this.store.run("UPDATE pending_attachment_deletions SET attempts=?, next_retry_at=? WHERE object_key=?", nextAttempts, now() + backoffMs, key);
                            }
                            catch { /* store closing */ }
                            console.warn("Failed to delete pending attachment object", key, error instanceof Error ? error.message : String(error));
                        }
                    }
                };
                await Promise.all(Array.from({ length: Math.min(MAX_CONCURRENCY, rows.length) }, () => worker()));
            } while (this.drainAgain && !shouldStop());
        })().catch(() => { }).finally(() => { this.draining = undefined; });
        return this.draining;
    }
    waitForPendingDeletions() {
        return this.draining ?? Promise.resolve();
    }
    references(botId, ids, sessionId) {
        if (!Array.isArray(ids) || ids.length > 5 || new Set(ids).size !== ids.length)
            throw new Error("最多添加 5 个附件");
        return ids.map((value) => {
            const row = this.store.get("SELECT id,name,session_id FROM chat_attachments WHERE id=? AND bot_id=?", text(value, 100), botId);
            if (!row || row.session_id !== sessionId)
                throw new Error("附件不可用，请重新上传");
            return chatAttachmentReference(String(row.name), String(row.id));
        }).join("\n");
    }
    bind(ids, botId, clientId) {
        const message = this.store.get("SELECT id FROM agent_messages WHERE source_key=?", `agent-input:${botId}:${clientId}`);
        if (!message)
            throw new Error("附件消息未保存");
        for (const fileId of ids)
            this.store.run("UPDATE chat_attachments SET message_id=? WHERE id=? AND bot_id=? AND message_id IS NULL", message.id, fileId, botId);
    }
    authorize(fileId, botId) {
        // Routine output has no inbox message until settlement. A Core-generated
        // image transcript is its durable ownership proof in the meantime; arbitrary
        // user/tool text containing an attachment URL is never sufficient.
        // Attachments linked to an active todo stay accessible across owner/bot
        // reassignments or message deletion.
        const row = this.store.get(`SELECT a.id,a.bot_id,a.name,a.mime,a.size,a.message_id FROM chat_attachments a WHERE a.id=? AND (
      (a.bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') AND (
        EXISTS(SELECT 1 FROM visible_agent_messages m WHERE m.id=a.message_id AND m.bot_id=a.bot_id AND instr(m.content,'/api/attachments/'||a.id)>0 AND NOT EXISTS(SELECT 1 FROM memory_forgotten_tasks f WHERE f.task_id=m.task_id))
        OR (a.message_id IS NULL AND EXISTS(SELECT 1 FROM transcript t JOIN tasks k ON k.id=t.task_id WHERE k.bot_id=a.bot_id AND t.conversation_id=k.conversation_id AND t.role='assistant' AND (t.source_key LIKE 'image:%' OR t.source_key LIKE 'attachment:%') AND instr(t.content,'/api/attachments/'||a.id)>0 AND NOT EXISTS(SELECT 1 FROM memory_forgotten_tasks f WHERE f.task_id=k.id)))
      ))
      OR EXISTS(
        SELECT 1 FROM todo_attachments ta
        JOIN todos td ON td.id=ta.todo_id
        WHERE ta.attachment_id=a.id
          AND td.workspace_id=?
          AND td.owner_user_id=?
          AND td.deleted_at IS NULL
      )
    )`, fileId, this.store.workspace, this.store.owner);
        if (!row)
            throw new Error("附件不存在或不可访问");
        if (botId && row.bot_id !== botId) {
            const assignedTodo = this.store.get(`SELECT 1 FROM todo_attachments ta
         JOIN todos td ON td.id=ta.todo_id
         WHERE ta.attachment_id=? AND td.bot_id=? AND td.workspace_id=? AND td.owner_user_id=? AND td.deleted_at IS NULL`, fileId, botId, this.store.workspace, this.store.owner);
            if (!assignedTodo)
                throw new Error("附件不存在或不可访问");
        }
        return row;
    }
    objectKey(fileId) {
        const core = this.store.get('SELECT core_id FROM workspaces').core_id;
        return `nexbot/attachments/v1/${hash(String(core))}/${text(fileId, 100)}.enc`;
    }
    checkQuota(size) {
        const total = this.store.get("SELECT (SELECT COALESCE(SUM(size),0) FROM chat_attachments) + (SELECT COALESCE(SUM(size),0) FROM cli_agent_images) AS n");
        if (Number(total?.n) + size > attachmentQuota)
            throw new Error("附件空间已满");
    }
    async writeObject(fileId, ciphertext) {
        const objects = this.store.attachmentObjects;
        if (!objects)
            throw new Error("附件存储不可用");
        const key = this.objectKey(fileId), digest = hash(ciphertext);
        await objects.put(key, ciphertext);
        const savedDigest = objects.digest ? await objects.digest(key) : hash(await objects.get(key));
        if (savedDigest !== digest)
            throw new Error("附件上传校验失败");
        return { key, digest };
    }
    async readObject(fileId, key, digest) {
        if (key !== this.objectKey(fileId) || !this.store.attachmentObjects)
            throw new Error("附件存储不可用");
        const ciphertext = await this.store.attachmentObjects.get(key);
        if (hash(ciphertext) !== digest)
            throw new Error("附件完整性校验失败");
        return ciphertext;
    }
    persist(fileId) {
        const pending = this.store.attachmentJobs.get(fileId);
        if (pending)
            return pending;
        const objects = this.store.attachmentObjects;
        if (!objects)
            return Promise.resolve();
        const job = (async () => {
            const row = this.store.get('SELECT ciphertext FROM chat_attachments WHERE id=?', fileId);
            if (!row || !row.ciphertext)
                return;
            const ciphertext = String(row.ciphertext);
            const key = this.objectKey(fileId);
            // Persist pending upload intent FIRST; only register inFlightUploadKeys right before entering try/finally
            // so a SQLite write error can never leak an entry in inFlightUploadKeys.
            this.store.run("INSERT OR IGNORE INTO pending_attachment_uploads(attachment_id, object_key, created_at) VALUES(?, ?, ?)", fileId, key, now());
            let shouldDrain = false;
            let uploadError;
            let hasUploadError = false;
            this.inFlightUploadKeys.add(key);
            try {
                let written;
                try {
                    written = await this.writeObject(fileId, ciphertext);
                }
                catch (error) {
                    hasUploadError = true;
                    uploadError = error;
                    // If the attachment row was already deleted (or superseded without an attachment_objects ref),
                    // transfer the pending upload record into pending_attachment_deletions immediately.
                    // If the original row is still intact, keep pending_attachment_uploads so later retries or deletion handle it.
                    try {
                        this.store.transaction(() => {
                            const current = this.store.get('SELECT ciphertext FROM chat_attachments WHERE id=?', fileId);
                            const referenced = this.store.get('SELECT 1 FROM attachment_objects WHERE object_key=?', key);
                            if (!current || (!referenced && current.ciphertext !== ciphertext)) {
                                this.store.run("INSERT INTO pending_attachment_deletions(object_key, created_at, attempts, next_retry_at) VALUES(?, ?, 0, 0) ON CONFLICT(object_key) DO UPDATE SET next_retry_at=0", key, now());
                                this.store.run("DELETE FROM pending_attachment_uploads WHERE attachment_id=? AND object_key=?", fileId, key);
                                shouldDrain = true;
                            }
                        });
                    }
                    catch { /* store closing or read failure */ }
                }
                if (written) {
                    this.store.transaction(() => {
                        if (this.store.get('SELECT ciphertext FROM chat_attachments WHERE id=?', fileId)?.ciphertext !== ciphertext) {
                            // Row was deleted or superseded while uploading; move to pending_attachment_deletions (rechecked before delete).
                            this.store.run("INSERT INTO pending_attachment_deletions(object_key, created_at, attempts, next_retry_at) VALUES(?, ?, 0, 0) ON CONFLICT(object_key) DO UPDATE SET next_retry_at=0", written.key, now());
                            this.store.run("DELETE FROM pending_attachment_uploads WHERE attachment_id=? AND object_key=?", fileId, key);
                            shouldDrain = true;
                            return;
                        }
                        this.store.run('INSERT INTO attachment_objects VALUES(?,?,?) ON CONFLICT(attachment_id) DO UPDATE SET object_key=excluded.object_key,ciphertext_hash=excluded.ciphertext_hash', fileId, written.key, written.digest);
                        this.store.run("UPDATE chat_attachments SET ciphertext='' WHERE id=?", fileId);
                        this.store.run("DELETE FROM pending_attachment_uploads WHERE attachment_id=? AND object_key=?", fileId, key);
                    });
                }
            }
            finally {
                this.inFlightUploadKeys.delete(key);
            }
            if (shouldDrain) {
                void this.drainPendingDeletions();
            }
            if (hasUploadError) {
                throw uploadError;
            }
        })();
        this.store.attachmentJobs.set(fileId, job);
        void job.finally(() => this.store.attachmentJobs.delete(fileId)).catch(() => { });
        return job;
    }
    async migrate(shouldStop = () => false) {
        const rows = this.store.all("SELECT id FROM chat_attachments WHERE ciphertext<>'' AND (message_id IS NOT NULL OR EXISTS(SELECT 1 FROM todo_attachments ta JOIN todos td ON td.id=ta.todo_id WHERE ta.attachment_id=chat_attachments.id AND td.deleted_at IS NULL)) AND bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') LIMIT 20");
        for (const row of rows) {
            if (shouldStop())
                break;
            await this.persist(String(row.id));
        }
        return rows.length;
    }
    async file(fileId, botId) {
        let row = this.authorize(fileId, botId);
        let ciphertext = String(this.store.get("SELECT ciphertext FROM chat_attachments WHERE id=?", fileId)?.ciphertext ?? "");
        if (!ciphertext) {
            const object = this.store.get('SELECT * FROM attachment_objects WHERE attachment_id=?', fileId);
            ciphertext = await this.readObject(fileId, object?.object_key, object?.ciphertext_hash);
            row = this.authorize(fileId, botId);
        }
        return { row, bytes: Buffer.from(this.store.decrypt(ciphertext), 'base64') };
    }
    async read(botId, fileId) {
        const attachment = this.authorize(fileId, botId);
        if (chatArchiveMime(String(attachment.name)))
            return { name: attachment.name, error: "此格式暂不支持内容解析，可下载原文件" };
        const { row, bytes } = await this.file(fileId, botId);
        return readChatFile(row, bytes);
    }
    /** Delete one sent image. Text and other attachments stay in the message;
     * a message that held only this image is removed with its attachment rows. */
    async deleteMessageImage(botId, messageId, fileId) {
        const message = this.store.get("SELECT id,content,task_id FROM visible_agent_messages WHERE id=? AND bot_id=?", messageId, botId);
        if (!message || !String(message.content).includes(`/api/attachments/${fileId}`))
            throw new Error("图片不存在或已删除");
        const attachment = this.store.get("SELECT id,mime,name FROM chat_attachments WHERE id=? AND bot_id=? AND message_id=?", fileId, botId, messageId);
        const mime = String(attachment?.mime ?? "");
        const legacyGif = mime === "application/octet-stream" && /\.gif$/i.test(String(attachment?.name ?? ""));
        if (!attachment || (!mime.startsWith("image/") && !mime.startsWith("video/") && !legacyGif))
            throw new Error("图片不存在或已删除");
        const task = message.task_id ? this.store.get("SELECT status FROM tasks WHERE id=?", String(message.task_id)) : undefined;
        if (task && !TERMINAL_TASK_STATUSES.has(String(task.status)))
            throw new Error("正在处理，稍后再删除");
        const remaining = withoutAttachmentReference(String(message.content), fileId);
        const todoLinked = "EXISTS(SELECT 1 FROM todo_attachments ta JOIN todos td ON td.id=ta.todo_id WHERE ta.attachment_id=chat_attachments.id AND td.deleted_at IS NULL)";
        const objectKeys = [];
        this.store.transaction(() => {
            const targetIds = this.store.all(`SELECT a.id FROM chat_attachments a WHERE a.bot_id=? AND ${remaining ? "a.id=?" : "a.message_id=?"} AND NOT EXISTS(SELECT 1 FROM todo_attachments ta JOIN todos td ON td.id=ta.todo_id WHERE ta.attachment_id=a.id AND td.deleted_at IS NULL)`, ...(remaining ? [botId, fileId] : [botId, messageId])).map((row) => String(row.id));
            const at = now();
            for (const targetId of targetIds) {
                objectKeys.push(...this.enqueueAttachmentDeletionInTx(targetId, at));
            }
            if (remaining) {
                this.store.run("UPDATE agent_messages SET content=? WHERE id=? AND bot_id=?", remaining, messageId, botId);
                this.store.run(`UPDATE chat_attachments SET message_id=NULL WHERE id=? AND bot_id=? AND message_id=? AND ${todoLinked}`, fileId, botId, messageId);
                this.store.run(`DELETE FROM chat_attachments WHERE id=? AND bot_id=? AND message_id=? AND NOT ${todoLinked}`, fileId, botId, messageId);
            }
            else {
                this.store.run(`UPDATE chat_attachments SET message_id=NULL WHERE message_id=? AND bot_id=? AND ${todoLinked}`, messageId, botId);
                this.store.run(`DELETE FROM chat_attachments WHERE message_id=? AND bot_id=? AND NOT ${todoLinked}`, messageId, botId);
                this.store.run("DELETE FROM agent_messages WHERE id=? AND bot_id=?", messageId, botId);
            }
        });
        if (objectKeys.length) {
            await this.drainPendingDeletions();
        }
        return { deleted: true, messageDeleted: !remaining };
    }
}
export async function readChatFile(row, bytes) {
    const mime = chatImageMime(bytes, String(row.mime));
    if (mime === "image/gif")
        return { name: row.name, mime, size: row.size, note: "这是 GIF 动图，可在对话中播放和下载。" };
    if (mime.startsWith("image/"))
        return { name: row.name, images: [{ type: "image", mimeType: mime, data: bytes.toString("base64") }] };
    if (String(row.mime).startsWith("video/"))
        return { name: row.name, mime: row.mime, size: row.size, note: "这是视频附件，已在对话中渲染展示并支持播放和下载。" };
    let content;
    if (row.mime === "application/pdf") {
        const pdfjs = await import("pdfjs-dist/legacy/build/pdf.mjs");
        const loading = pdfjs.getDocument({ data: new Uint8Array(bytes), useSystemFonts: false });
        try {
            const pdf = await loading.promise;
            content = "";
            for (let page = 1; page <= Math.min(pdf.numPages, 50) && content.length < 80000; page++)
                content += `\n[${page}]\n` + (await (await pdf.getPage(page)).getTextContent()).items.map((item) => "str" in item ? item.str : "").join(" ");
        }
        finally {
            await loading.destroy();
        }
    }
    else {
        try {
            content = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
        }
        catch {
            return { name: row.name, error: "此格式暂不支持内容解析，可下载原文件" };
        }
        if (content.includes("\0"))
            return { name: row.name, error: "此格式暂不支持内容解析，可下载原文件" };
    }
    return { name: row.name, text: content.slice(0, 80000), truncated: content.length > 80000 };
}
