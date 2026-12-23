import { randomBytes } from "node:crypto";
import { CLI_ATTACH_MAX_BYTES, CLI_ATTACH_NAME_MAX } from "../../../shared/cli-agents.ts";
import { CLI_OSS_UPLOAD_THRESHOLD, CLI_OSS_PREFIX_BYTES, cliOssSize } from "../../../shared/cli-oss.ts";
import { openCliFile, sealCliFile } from "../cli-oss.ts";
import { attachmentLimit, attachmentMime, videoAttachmentLimit } from "../chat-files.ts";
import { id, now } from "../store.ts";
import { CliOpError } from "./hub.ts";
const FORM_TTL = 10 * 60_000;
const CLEANUP_GRACE = 5 * 60_000;
const ENVELOPE = "oss-gcm-v1:";
export function mediaType(bytes, size = bytes.length) {
    if (!bytes.length)
        throw new CliOpError("too_large", "媒体文件不能为空");
    const mime = attachmentMime(bytes);
    const video = mime.startsWith("video/");
    if (!video && !mime.startsWith("image/"))
        throw new CliOpError("invalid", "请上传 PNG、JPEG、WebP 图片或 MP4、WebM、MOV 视频");
    if (size > (video ? videoAttachmentLimit : attachmentLimit))
        throw new CliOpError("too_large", video ? "视频不能超过 25 MB" : "图片不能超过 5 MB");
    return mime;
}
/** Only the Core-generated object key ever reaches the storage client. The submitted
 * object URL is a receipt to compare, never an address to fetch. */
export class CliDirectUploads {
    store;
    files;
    receiving = new Set();
    constructor(store, files) {
        this.store = store;
        this.files = files;
    }
    prepare(sessionId, key, data) {
        const { kind, size, name } = data;
        if ((kind !== "images" && kind !== "attach") || typeof size !== "number" || !Number.isSafeInteger(size) || size < 1 ||
            typeof name !== "string" || !name.trim() || name.length > CLI_ATTACH_NAME_MAX)
            throw new CliOpError("invalid");
        if (size > (kind === "images" ? videoAttachmentLimit : CLI_ATTACH_MAX_BYTES))
            throw new CliOpError("too_large");
        const objects = this.store.attachmentObjects;
        const direct = objects?.directUpload;
        if (!direct || !objects.delete || size <= CLI_OSS_UPLOAD_THRESHOLD)
            return { mode: "core" };
        if (kind === "images")
            this.files.checkQuota(size);
        const created = now();
        const count = this.store.get("SELECT count(*) AS n FROM pending_attachment_deletions WHERE attempts=0 AND next_retry_at>?", created);
        if (Number(count?.n) >= 64)
            throw new CliOpError("busy", "待处理的上传过多，请稍后重试");
        const fileId = id(), objectKey = this.files.objectKey(fileId);
        const fileKey = randomBytes(32).toString("base64"), expires = created + FORM_TTL;
        const grant = { purpose: "cli-upload-v1", sessionId, key, kind, name, size, fileId, expires, fileKey };
        const fields = direct.form(objectKey, cliOssSize(size), expires);
        // Persist cleanup before handing out the policy. A crash or abandoned browser
        // leaves an expiring object, never an untracked blob.
        this.store.insert("pending_attachment_deletions", {
            object_key: objectKey, created_at: created, attempts: 0, next_retry_at: expires + CLEANUP_GRACE,
        });
        return { mode: "oss", objectUrl: direct.origin + "/" + objectKey, fields, fileKey, ticket: this.store.encrypt(JSON.stringify(grant)) };
    }
    async complete(sessionId, key, deviceId, origin, data) {
        const direct = this.store.attachmentObjects?.directUpload;
        if (!direct || typeof data.ticket !== "string" || data.ticket.length > 8192)
            throw new CliOpError("invalid");
        let grant;
        try {
            grant = JSON.parse(this.store.decrypt(data.ticket));
        }
        catch {
            throw new CliOpError("invalid", "上传凭证无效");
        }
        if (grant?.purpose !== "cli-upload-v1" || grant.sessionId !== sessionId || grant.key !== key || grant.expires <= now()) {
            throw new CliOpError("invalid", "上传凭证无效或已过期");
        }
        const { fileId, fileKey, expires, size } = grant;
        const objectKey = this.files.objectKey(fileId);
        if (data.objectUrl !== direct.origin + "/" + objectKey)
            throw new CliOpError("invalid", "附件地址不匹配");
        const cleanupAt = expires + CLEANUP_GRACE;
        if (this.receiving.has(fileId) || !this.store.get("SELECT 1 FROM pending_attachment_deletions WHERE object_key=? AND attempts=0 AND next_retry_at=?", objectKey, cleanupAt))
            throw new CliOpError("conflict", "上传凭证已经使用");
        this.receiving.add(fileId);
        try {
            let prefix, etag;
            try {
                const header = await direct.prefix(objectKey, cliOssSize(CLI_OSS_PREFIX_BYTES), cliOssSize(size));
                prefix = openCliFile(header.data, fileKey, CLI_OSS_PREFIX_BYTES);
                etag = header.etag;
            }
            catch {
                throw new CliOpError("invalid", "附件读取或校验失败，请重新上传");
            }
            if (expires <= now())
                throw new CliOpError("invalid", "上传凭证已过期");
            if (grant.kind === "attach") {
                // Consume once before dispatch. Keep cleanup scheduled beyond policy expiry
                // so a replay of the signed POST cannot recreate an already deleted object.
                const claimed = this.store.run("UPDATE pending_attachment_deletions SET next_retry_at=? WHERE object_key=? AND attempts=0 AND next_retry_at=?", expires + 60_000, objectKey, cleanupAt);
                if (!claimed.changes)
                    throw new CliOpError("conflict");
                return { kind: "attach", name: grant.name, file: { objectKey, size, fileKey, etag } };
            }
            const mime = mediaType(prefix, size);
            const ciphertext = ENVELOPE + this.store.encrypt(fileKey);
            this.store.transaction(() => {
                this.files.checkQuota(size);
                const claimed = this.store.run("DELETE FROM pending_attachment_deletions WHERE object_key=? AND attempts=0 AND next_retry_at=?", objectKey, cleanupAt);
                if (!claimed.changes)
                    throw new CliOpError("conflict");
                this.store.insert("cli_agent_images", {
                    id: fileId, device_id: deviceId, origin, mime, size, ciphertext,
                    object_key: objectKey, ciphertext_hash: etag, created_at: now(),
                });
            });
            return { kind: "images", fileId };
        }
        finally {
            this.receiving.delete(fileId);
        }
    }
    /** Small files sent via Core also use an individual key, so the device never
     * needs the workspace key to read a new media object. */
    async storeMedia(fileId, bytes) {
        const direct = this.store.attachmentObjects?.directUpload;
        if (!direct)
            return false;
        const objectKey = this.files.objectKey(fileId);
        const secret = randomBytes(32);
        const data = sealCliFile(bytes, secret);
        const created = now();
        this.store.insert("pending_attachment_deletions", {
            object_key: objectKey, created_at: created, attempts: 0, next_retry_at: created + CLEANUP_GRACE,
        });
        const etag = await direct.write(objectKey, data);
        const ciphertext = ENVELOPE + this.store.encrypt(secret.toString("base64"));
        this.store.transaction(() => {
            const saved = this.store.run("UPDATE cli_agent_images SET ciphertext=?,object_key=?,ciphertext_hash=? WHERE id=?", ciphertext, objectKey, etag, fileId);
            if (!saved.changes)
                throw new CliOpError("not_found");
            this.store.run("DELETE FROM pending_attachment_deletions WHERE object_key=?", objectKey);
        });
        return true;
    }
    storedFile(fileId, row) {
        const envelope = String(row.ciphertext);
        if (!envelope.startsWith(ENVELOPE))
            return undefined;
        const objectKey = this.files.objectKey(fileId);
        const size = Number(row.size);
        if (objectKey !== row.object_key || !Number.isSafeInteger(size) || size < 1 || size > videoAttachmentLimit)
            throw new Error("附件存储不可用");
        return { objectKey, fileKey: this.store.decrypt(envelope.slice(ENVELOPE.length)), size, etag: String(row.ciphertext_hash) };
    }
    download(file) {
        const direct = this.store.attachmentObjects?.directUpload;
        if (!direct)
            throw new CliOpError("invalid", "附件存储不可用");
        const { objectKey, ...metadata } = file;
        return { ...metadata, url: direct.signedGet(objectKey) };
    }
    async read(file) {
        const direct = this.store.attachmentObjects?.directUpload;
        if (!direct)
            throw new CliOpError("invalid", "附件存储不可用");
        const data = await direct.read(file.objectKey, cliOssSize(file.size), file.etag);
        return openCliFile(data, file.fileKey, file.size);
    }
}
