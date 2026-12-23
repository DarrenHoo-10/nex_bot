import { existsSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { ChatFiles, withoutAttachmentReference } from "../chat-files.ts";
import { hash, id, now, text } from "../store.ts";
const MAX_STICKER_BYTES = 10 * 1024 * 1024;
export const MAX_STICKER_COUNT = 200;
export const MAX_STICKER_TOTAL_BYTES = 100 * 1024 * 1024;
const ALLOWED_MIMES = new Set(["image/png", "image/jpeg", "image/webp", "image/gif"]);
function extForMime(mime) {
    if (mime === "image/jpeg")
        return "jpg";
    if (mime === "image/webp")
        return "webp";
    if (mime === "image/gif")
        return "gif";
    return "png";
}
function sniffMime(bytes) {
    if (bytes.length >= 8 && bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4e && bytes[3] === 0x47)
        return "image/png";
    if (bytes.length >= 3 && bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff)
        return "image/jpeg";
    if (bytes.length >= 6 && bytes[0] === 0x47 && bytes[1] === 0x49 && bytes[2] === 0x46)
        return "image/gif";
    if (bytes.length >= 12 && bytes[0] === 0x52 && bytes[1] === 0x49 && bytes[2] === 0x46 && bytes[3] === 0x46 && bytes[8] === 0x57 && bytes[9] === 0x45 && bytes[10] === 0x42 && bytes[11] === 0x50)
        return "image/webp";
    return undefined;
}
/** Import only an image a person sent in the current NexBot conversation. */
export async function saveChatSticker(store, task, args, reauthorize) {
    const fileId = text(args.attachmentId, 100);
    const files = new ChatFiles(store);
    const assertSource = () => {
        const request = store.get(`
      SELECT m.id,m.seq,m.content FROM visible_agent_messages m
      JOIN agent_task_links l ON l.task_id=m.task_id AND l.origin='owner'
      WHERE m.task_id=? AND m.bot_id=? AND m.conversation_id=? AND m.role='user' AND m.kind='message'
        AND m.source_key LIKE 'agent-input:%'
        AND NOT EXISTS(SELECT 1 FROM personal_feishu_messages f WHERE f.task_id=m.task_id)
        AND NOT EXISTS(SELECT 1 FROM memory_forgotten_tasks f WHERE f.task_id=m.task_id)
      ORDER BY m.seq DESC LIMIT 1`, task.id, task.botId, task.conversationId);
        const instruction = request && store.all("SELECT id FROM chat_attachments WHERE message_id=?", request.id)
            .reduce((content, file) => withoutAttachmentReference(content, String(file.id)), String(request.content)).trim();
        if (!request || !instruction)
            throw new Error("请在 NexBot 聊天中明确说明要把图片加入表情包库");
        const attachment = files.authorize(fileId, task.botId);
        const source = store.get("SELECT seq FROM visible_agent_messages WHERE id=? AND bot_id=? AND conversation_id=? AND role='user' AND kind='message'", attachment.message_id, task.botId, task.conversationId);
        if (!source || Number(source.seq) > Number(request.seq))
            throw new Error("请选择当前对话中你已发送的图片");
        if (Number(attachment.size) > MAX_STICKER_BYTES)
            throw new Error("表情包图片不能超过 10 MB");
        if (!ALLOWED_MIMES.has(String(attachment.mime)) && attachment.mime !== "application/octet-stream")
            throw new Error("请选择 PNG、JPG、WebP 或 GIF 图片");
        return attachment;
    };
    assertSource();
    const { bytes } = await files.file(fileId, task.botId);
    await reauthorize();
    const attachment = assertSource();
    if (!sniffMime(bytes))
        throw new Error("请选择 PNG、JPG、WebP 或 GIF 图片");
    const suggestedName = String(attachment.name).replace(/\.[^.]+$/, "").trim().slice(0, 80);
    const name = args.name === undefined ? suggestedName || "表情包" : text(args.name, 80);
    const { sticker, created } = new FeishuStickerStore(store).create({
        name, bytes, tags: args.tags, usageHint: typeof args.usageHint === "string" ? args.usageHint : undefined,
    });
    return { ok: true, stickerId: sticker.id, name: sticker.name, created };
}
export function normalizeTags(raw) {
    const list = Array.isArray(raw)
        ? raw
        : typeof raw === "string"
            ? raw.split(/[,，、\n\r]+/)
            : [];
    const seen = new Set();
    const out = [];
    for (const item of list) {
        const clean = String(item ?? "").trim().slice(0, 32);
        if (!clean)
            continue;
        const key = clean.toLowerCase();
        if (seen.has(key))
            continue;
        seen.add(key);
        out.push(clean);
        if (out.length >= 24)
            break;
    }
    return out;
}
function parseTags(raw) {
    if (typeof raw !== "string")
        return [];
    try {
        const parsed = JSON.parse(raw);
        return Array.isArray(parsed) ? parsed.filter((v) => typeof v === "string" && !!v.trim()) : [];
    }
    catch {
        return [];
    }
}
export function decodeBase64Image(raw) {
    let payload = raw.trim();
    let declaredMime;
    const dataUri = /^data:(image\/[a-z0-9.+-]+);base64,/i.exec(payload);
    if (dataUri) {
        declaredMime = dataUri[1].toLowerCase();
        if (declaredMime === "image/jpg")
            declaredMime = "image/jpeg";
        payload = payload.slice(dataUri[0].length);
    }
    const bytes = Buffer.from(payload, "base64");
    if (!bytes.length)
        throw new Error("图片内容为空");
    if (bytes.length > MAX_STICKER_BYTES)
        throw new Error("表情包图片不能超过 10 MB");
    const sniffed = sniffMime(bytes);
    const mime = sniffed ?? declaredMime ?? "";
    if (!ALLOWED_MIMES.has(mime))
        throw new Error("仅支持 PNG / JPG / WebP / GIF 格式图片");
    return { bytes, mime };
}
/** Workspace-wide shared Feishu sticker library with per-app resource key cache. */
export class FeishuStickerStore {
    store;
    constructor(store) {
        this.store = store;
    }
    dir() {
        const target = path.join(this.store.dir, "feishu-stickers");
        mkdirSync(target, { recursive: true });
        return target;
    }
    resolveLocalPath(rel) {
        if (typeof rel !== "string" || !rel || rel.includes("..") || path.isAbsolute(rel))
            return undefined;
        const full = path.join(this.dir(), rel);
        return existsSync(full) ? full : undefined;
    }
    toView(row) {
        const stickerId = String(row.id);
        const hasImage = !!this.resolveLocalPath(row.local_path);
        return {
            id: stickerId,
            name: String(row.name),
            tags: parseTags(row.tags_json),
            usageHint: String(row.usage_hint ?? ""),
            sourceKind: row.source_kind === "feishu_sticker" ? "feishu_sticker" : "local_image",
            hasImage,
            imageUrl: hasImage ? `/api/feishu/stickers/image?id=${encodeURIComponent(stickerId)}&v=${Number(row.updated_at)}` : null,
            useCount: Number(row.use_count ?? 0),
            lastUsedAt: row.last_used_at === null || row.last_used_at === undefined ? null : Number(row.last_used_at),
            createdAt: Number(row.created_at),
            updatedAt: Number(row.updated_at),
        };
    }
    list() {
        return this.store.all("SELECT * FROM feishu_stickers ORDER BY use_count DESC, created_at DESC").map((row) => this.toView(row));
    }
    get(stickerId) {
        const row = this.store.get("SELECT * FROM feishu_stickers WHERE id=?", stickerId);
        return row ? this.toView(row) : undefined;
    }
    getImage(stickerId) {
        const row = this.store.get("SELECT local_path,mime FROM feishu_stickers WHERE id=?", stickerId);
        if (!row)
            return undefined;
        const full = this.resolveLocalPath(row.local_path);
        if (!full)
            return undefined;
        return { bytes: readFileSync(full), mime: String(row.mime || "image/png") };
    }
    getKeys(stickerId, appId) {
        const row = this.store.get("SELECT sticker_file_key,image_key FROM feishu_sticker_keys WHERE sticker_id=? AND app_id=?", stickerId, appId);
        return {
            ...(typeof row?.sticker_file_key === "string" && row.sticker_file_key ? { stickerFileKey: row.sticker_file_key } : {}),
            ...(typeof row?.image_key === "string" && row.image_key ? { imageKey: row.image_key } : {}),
        };
    }
    setKey(stickerId, appId, keys) {
        const existing = this.getKeys(stickerId, appId);
        this.store.run(`INSERT INTO feishu_sticker_keys(sticker_id,app_id,sticker_file_key,image_key,updated_at) VALUES(?,?,?,?,?)
       ON CONFLICT(sticker_id,app_id) DO UPDATE SET
         sticker_file_key=COALESCE(excluded.sticker_file_key, feishu_sticker_keys.sticker_file_key),
         image_key=COALESCE(excluded.image_key, feishu_sticker_keys.image_key),
         updated_at=excluded.updated_at`, stickerId, appId, keys.stickerFileKey ?? existing.stickerFileKey ?? null, keys.imageKey ?? existing.imageKey ?? null, now());
    }
    create(input) {
        const name = text(input.name, 80);
        const tags = normalizeTags(input.tags);
        const usageHint = typeof input.usageHint === "string" ? input.usageHint.trim().slice(0, 200) : "";
        let image;
        if (input.bytes && input.bytes.length > 0) {
            if (input.bytes.length > MAX_STICKER_BYTES)
                throw new Error("表情包图片不能超过 10 MB");
            const mime = sniffMime(input.bytes) ?? (input.mime && ALLOWED_MIMES.has(input.mime) ? input.mime : undefined);
            if (mime && ALLOWED_MIMES.has(mime))
                image = { bytes: input.bytes, mime };
        }
        else if (typeof input.dataBase64 === "string" && input.dataBase64.trim()) {
            image = decodeBase64Image(input.dataBase64);
        }
        const sourceKind = input.sourceKind === "feishu_sticker" || (!!input.stickerFileKey && !image) ? "feishu_sticker" : "local_image";
        if (!image && !input.stickerFileKey && !input.imageKey)
            throw new Error("请提供表情包图片或飞书表情标识");
        const contentHash = image
            ? hash(image.bytes.toString("base64"))
            : input.stickerFileKey
                ? hash(`feishu_sticker:${input.stickerFileKey}`)
                : hash(`feishu_image:${input.imageKey}`);
        const duplicate = this.store.get("SELECT * FROM feishu_stickers WHERE content_hash=?", contentHash);
        if (duplicate) {
            const existingId = String(duplicate.id);
            if (input.appId && (input.stickerFileKey || input.imageKey)) {
                this.setKey(existingId, input.appId, { stickerFileKey: input.stickerFileKey, imageKey: input.imageKey });
            }
            return { sticker: this.toView(duplicate), created: false };
        }
        const existingCount = Number(this.store.get("SELECT COUNT(*) AS n FROM feishu_stickers")?.n ?? 0);
        if (existingCount >= MAX_STICKER_COUNT) {
            throw new Error(`表情包数量已达上限（最多 ${MAX_STICKER_COUNT} 个）`);
        }
        if (image) {
            let totalBytes = 0;
            for (const row of this.store.all("SELECT local_path FROM feishu_stickers WHERE local_path IS NOT NULL")) {
                const full = this.resolveLocalPath(row.local_path);
                if (!full)
                    continue;
                try {
                    totalBytes += statSync(full).size;
                }
                catch { /* ignore vanished file */ }
            }
            if (totalBytes + image.bytes.length > MAX_STICKER_TOTAL_BYTES) {
                throw new Error("表情包总容量已达上限（最多 100 MB）");
            }
        }
        const stickerId = id();
        const ts = now();
        let localRel = null;
        let writtenPath;
        if (image) {
            localRel = `${stickerId}.${extForMime(image.mime)}`;
            writtenPath = path.join(this.dir(), localRel);
            writeFileSync(writtenPath, image.bytes);
        }
        try {
            this.store.transaction(() => {
                this.store.insert("feishu_stickers", {
                    id: stickerId,
                    name,
                    tags_json: JSON.stringify(tags),
                    usage_hint: usageHint,
                    source_kind: sourceKind,
                    local_path: localRel,
                    mime: image?.mime ?? "image/png",
                    content_hash: contentHash,
                    use_count: 0,
                    last_used_at: null,
                    created_at: ts,
                    updated_at: ts,
                });
                if (input.appId && (input.stickerFileKey || input.imageKey)) {
                    this.setKey(stickerId, input.appId, { stickerFileKey: input.stickerFileKey, imageKey: input.imageKey });
                }
            });
        }
        catch (error) {
            if (writtenPath)
                rmSync(writtenPath, { force: true });
            throw error;
        }
        return { sticker: this.get(stickerId), created: true };
    }
    update(stickerId, patch) {
        const existing = this.store.get("SELECT * FROM feishu_stickers WHERE id=?", text(stickerId, 100));
        if (!existing)
            throw new Error("表情包不存在");
        const name = patch.name !== undefined ? text(patch.name, 80) : String(existing.name);
        const tagsJson = patch.tags !== undefined ? JSON.stringify(normalizeTags(patch.tags)) : String(existing.tags_json);
        const usageHint = patch.usageHint !== undefined
            ? (typeof patch.usageHint === "string" ? patch.usageHint.trim().slice(0, 200) : "")
            : String(existing.usage_hint ?? "");
        this.store.run("UPDATE feishu_stickers SET name=?,tags_json=?,usage_hint=?,updated_at=? WHERE id=?", name, tagsJson, usageHint, now(), existing.id);
        return this.get(String(existing.id));
    }
    remove(stickerId) {
        const existing = this.store.get("SELECT id,local_path FROM feishu_stickers WHERE id=?", text(stickerId, 100));
        if (!existing)
            throw new Error("表情包不存在");
        const full = this.resolveLocalPath(existing.local_path);
        this.store.run("DELETE FROM feishu_stickers WHERE id=?", existing.id);
        if (full)
            rmSync(full, { force: true });
        return { ok: true };
    }
    recordUse(stickerId) {
        this.store.run("UPDATE feishu_stickers SET use_count=use_count+1,last_used_at=? WHERE id=?", now(), stickerId);
    }
    /**
     * Scores stickers by exact name (highest) > exact tag > substring/character overlap.
     * Returns undefined when nothing overlaps, so the bot can pick explicitly from available stickers.
     */
    match(query) {
        const q = query.trim().toLowerCase();
        if (!q)
            return undefined;
        const rows = this.list();
        if (!rows.length)
            return undefined;
        const tokens = q.split(/[\s,，、/]+/).filter(Boolean);
        const chars = [...new Set(q.replace(/[\s,，、/]+/g, ""))];
        let best;
        for (const sticker of rows) {
            const name = sticker.name.toLowerCase();
            const tags = sticker.tags.map((t) => t.toLowerCase());
            const hint = sticker.usageHint.toLowerCase();
            let score = 0;
            if (name === q)
                score += 1000;
            else if (tags.includes(q))
                score += 700;
            else {
                if (name.includes(q) || q.includes(name))
                    score += 350;
                for (const tag of tags) {
                    if (tag === q)
                        score += 700;
                    else if (tag.includes(q) || q.includes(tag))
                        score += 260;
                }
                if (hint && (hint.includes(q) || q.includes(hint)))
                    score += 160;
                for (const tok of tokens) {
                    if (tok.length < 1)
                        continue;
                    if (name === tok)
                        score += 200;
                    else if (name.includes(tok))
                        score += 120;
                    if (tags.includes(tok))
                        score += 180;
                    else if (tags.some((t) => t.includes(tok)))
                        score += 90;
                    if (hint.includes(tok))
                        score += 60;
                }
                if (score === 0 && chars.length >= 2) {
                    const corpus = `${name} ${tags.join(" ")} ${hint}`;
                    let overlap = 0;
                    for (const ch of chars)
                        if (corpus.includes(ch))
                            overlap++;
                    if (overlap >= 2)
                        score += overlap * 25;
                }
            }
            if (score > 0 && (!best || score > best.score))
                best = { sticker, score };
        }
        return best?.sticker;
    }
    /** Only offer stickers this app can deliver. Avoid repeating a recent sticker in the same group. */
    groupCandidates(appId, chatId, cooldownMs, message, observe) {
        const since = now() - 24 * 60 * 60_000;
        const recent = this.store.all(`SELECT json_extract(detail_json,'$.stickerId') AS sticker_id,created_at FROM feishu_task_actions
       WHERE app_id=? AND chat_id=? AND action='sticker' AND created_at>?
       UNION ALL
       SELECT json_extract(interaction_json,'$.decision.stickerId') AS sticker_id,created_at FROM feishu_jev_decisions
       WHERE app_id=? AND chat_id=? AND reason='matching_sticker' AND created_at>? AND
         (outcome IN ('sent','unconfirmed') OR (?=1 AND outcome='observed'))
       ORDER BY created_at DESC`, appId, chatId, since, appId, chatId, since, Number(observe));
        if (recent.length && Number(recent[0].created_at) > now() - cooldownMs)
            return [];
        const used = JSON.stringify([...new Set(recent.map(r => r.sticker_id).filter(Boolean))]);
        return this.store.all(`SELECT s.id,s.name,s.tags_json,s.usage_hint FROM feishu_stickers s
       LEFT JOIN feishu_sticker_keys k ON k.sticker_id=s.id AND k.app_id=?
       WHERE (s.local_path IS NOT NULL OR k.sticker_file_key IS NOT NULL OR k.image_key IS NOT NULL)
         AND s.id NOT IN (SELECT value FROM json_each(?))
       ORDER BY (instr(lower(?),lower(s.name))>0 OR EXISTS (
         SELECT 1 FROM json_each(s.tags_json) t WHERE instr(lower(?),lower(t.value))>0
       )) DESC,s.use_count DESC,s.created_at DESC,s.id LIMIT 12`, appId, used, message, message).map(s => ({ id: String(s.id), name: String(s.name), tags: parseTags(s.tags_json), usage: String(s.usage_hint) }));
    }
    /** Compact sticker index injected into Feishu task context. */
    catalogSummary(limit = 40) {
        return this.list().slice(0, limit).map((item) => ({
            id: item.id,
            name: item.name,
            tags: item.tags,
            usage: item.usageHint,
        }));
    }
}
