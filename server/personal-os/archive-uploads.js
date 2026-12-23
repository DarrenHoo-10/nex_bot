import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { CHAT_ARCHIVE_MAX_BYTES, CHAT_ARCHIVE_PART_BYTES, chatArchiveMime } from "../../shared/chat-attachments.ts";
import { chatAttachmentName } from "./chat-files.ts";
import { hash, now, text } from "./store.ts";
const UPLOAD_ID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const STALE_MS = 60 * 60 * 1000;
function hasArchiveHeader(mime, bytes) {
    const prefix = bytes.subarray(0, 8).toString("hex");
    switch (mime) {
        case "application/zip": return /^(504b0304|504b0506|504b0708)/.test(prefix);
        case "application/vnd.rar": return /^526172211a070(?:0|100)/.test(prefix);
        case "application/x-7z-compressed": return prefix.startsWith("377abcaf271c");
        case "application/x-tar": return bytes.length >= 512 && bytes.toString("ascii", 257, 262) === "ustar";
        case "application/gzip": return prefix.startsWith("1f8b08");
        case "application/x-bzip2": return prefix.startsWith("425a68");
        case "application/x-xz": return prefix.startsWith("fd377a585a00");
        default: return false;
    }
}
/** Stages independently encrypted parts and commits through the normal attachment store. */
export class ArchiveUploads {
    files;
    pending = new Map();
    dir;
    constructor(files) {
        this.files = files;
        this.dir = join(files.store.dir, "pending-chat-archives");
    }
    partPath(uploadId, part) {
        return join(this.dir, `${uploadId}-${part}.part`);
    }
    forget(uploadId, upload) {
        this.pending.delete(uploadId);
        for (let part = 0; part < upload.digests.length; part++) {
            rmSync(this.partPath(uploadId, part), { force: true });
        }
    }
    sweep() {
        const cutoff = now() - STALE_MS;
        for (const [uploadId, pending] of this.pending) {
            if (pending.updated < cutoff)
                this.forget(uploadId, pending);
        }
        const orphan = /^([0-9a-f-]{36})-\d+\.part$/;
        if (!existsSync(this.dir))
            return;
        for (const entry of readdirSync(this.dir, { withFileTypes: true })) {
            const uploadId = entry.isFile() ? orphan.exec(entry.name)?.[1] : undefined;
            if (uploadId && UPLOAD_ID.test(uploadId) && !this.pending.has(uploadId)) {
                const path = join(this.dir, entry.name);
                if ((statSync(path, { throwIfNoEntry: false })?.mtimeMs ?? Infinity) < cutoff)
                    rmSync(path, { force: true });
            }
        }
    }
    close() {
        for (const [uploadId, pending] of this.pending)
            this.forget(uploadId, pending);
    }
    async upload(data, sessionId) {
        const uploadId = typeof data.uploadId === "string" ? data.uploadId.toLowerCase() : "";
        const botId = text(data.botId, 100);
        if (!UPLOAD_ID.test(uploadId))
            throw new Error("压缩包上传参数无效");
        if (data.cancel === true) {
            const pending = this.pending.get(uploadId);
            if (pending?.sessionId === sessionId && pending.botId === botId)
                this.forget(uploadId, pending);
            return { cancelled: true };
        }
        const name = chatAttachmentName(data.name);
        const mime = chatArchiveMime(name);
        const { size, part } = data;
        if (!mime || typeof size !== "number" || !Number.isSafeInteger(size) || size <= 0 ||
            typeof part !== "number" || !Number.isSafeInteger(part) || part < 0)
            throw new Error("压缩包上传参数无效");
        if (size > CHAT_ARCHIVE_MAX_BYTES)
            throw new Error("压缩包不能超过 100 MB");
        const count = Math.ceil(size / CHAT_ARCHIVE_PART_BYTES);
        if (part >= count)
            throw new Error("压缩包分片无效");
        const partBytes = Math.min(CHAT_ARCHIVE_PART_BYTES, size - part * CHAT_ARCHIVE_PART_BYTES);
        const encoded = data.data;
        if (typeof encoded !== "string" || encoded.length !== Math.ceil(partBytes / 3) * 4 ||
            !/^[A-Za-z0-9+/]*={0,2}$/.test(encoded))
            throw new Error("压缩包分片无效");
        const bytes = Buffer.from(encoded, "base64");
        if (bytes.length !== partBytes || (part === 0 && !hasArchiveHeader(mime, bytes)))
            throw new Error("压缩包格式或分片无效");
        const file = { id: uploadId, botId, name, mime, size };
        const { store } = this.files;
        if (!store.get("SELECT 1 FROM bots WHERE id=? AND status='active'", botId))
            throw new Error("助手不存在");
        const committed = store.get("SELECT session_id,bot_id,name,size,mime FROM chat_attachments WHERE id=?", uploadId);
        if (committed) {
            if (committed.session_id !== sessionId || committed.bot_id !== botId || committed.name !== name ||
                committed.size !== size || committed.mime !== mime)
                throw new Error("压缩包上传记录不匹配");
            await this.files.persist(uploadId);
            return { attachment: file };
        }
        let pending = this.pending.get(uploadId);
        if (!pending) {
            if (part !== 0)
                throw new Error("请从头重试上传压缩包");
            this.files.pruneUnbound();
            const reserved = [...this.pending.values()].reduce((total, upload) => total + upload.size, 0);
            this.files.checkQuota(size + reserved);
            mkdirSync(this.dir, { recursive: true, mode: 0o700 });
            pending = { sessionId, botId, name, size, digests: [], updated: now() };
            this.pending.set(uploadId, pending);
        }
        if (pending.sessionId !== sessionId || pending.botId !== botId || pending.name !== name || pending.size !== size) {
            throw new Error("压缩包上传记录不匹配");
        }
        const digest = hash(encoded);
        if (part > pending.digests.length || (part < pending.digests.length && pending.digests[part] !== digest)) {
            throw new Error("压缩包分片顺序或内容不匹配");
        }
        if (part === pending.digests.length) {
            writeFileSync(this.partPath(uploadId, part), store.encrypt(encoded), { mode: 0o600 });
            pending.digests.push(digest);
        }
        pending.updated = now();
        if (pending.digests.length < count)
            return { nextPart: pending.digests.length };
        const archive = pending.digests.map((_, index) => store.decrypt(readFileSync(this.partPath(uploadId, index), "utf8"))).join("");
        this.files.save(file, archive, sessionId);
        this.forget(uploadId, pending);
        await this.files.persist(uploadId);
        return { attachment: file };
    }
}
