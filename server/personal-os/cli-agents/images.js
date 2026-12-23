import { createHmac, timingSafeEqual } from "node:crypto";
import { parseCliKey } from "../../../shared/cli-agents.ts";
import { CLI_IMAGE_PREFIX, mapCliImageLinks } from "../../../shared/cli-images.ts";
import { compressImagePreview } from "../image-preview.ts";
import { CliDirectUploads, mediaType } from "./direct-uploads.ts";
import { ChatFiles, attachmentMime } from "../chat-files.ts";
import { id, now } from "../store.ts";
import { CliOpError } from "./hub.ts";
const TICKET_TTL = 60 * 60 * 1000;
const UNPUBLISHED_TTL = 24 * 60 * 60 * 1000;
export class CliImages {
    store;
    key;
    files;
    direct;
    syncing = new Map();
    constructor(store, key) {
        this.store = store;
        this.key = key;
        this.files = new ChatFiles(store);
        this.direct = new CliDirectUploads(store, this.files);
    }
    upload(deviceId, origin, bytes) {
        const mime = mediaType(bytes);
        const fileId = id(), ciphertext = this.store.attachmentObjects?.directUpload ? "" : this.store.encrypt(bytes.toString("base64"));
        let expired = [];
        this.store.transaction(() => {
            expired = this.expireUnpublished();
            this.files.checkQuota(bytes.length);
            this.store.insert("cli_agent_images", { id: fileId, device_id: deviceId, origin, mime, size: bytes.length, ciphertext, created_at: now() });
        });
        void this.deleteObjects(expired);
        const job = this.persist(fileId, ciphertext, bytes);
        this.store.attachmentJobs.set(fileId, job);
        return job.finally(() => this.store.attachmentJobs.delete(fileId)).then(() => ({ path: CLI_IMAGE_PREFIX + fileId }));
    }
    /** Deletes image rows that were uploaded but never sent within a day and returns their stored object keys. */
    expireUnpublished() {
        const rows = this.store.all("SELECT id,object_key FROM cli_agent_images WHERE published=0 AND created_at<?", now() - UNPUBLISHED_TTL)
            .filter((row) => !this.store.attachmentJobs.has(String(row.id)));
        for (const row of rows)
            this.store.run("DELETE FROM cli_agent_images WHERE id=? AND published=0", String(row.id));
        return rows.map((row) => row.object_key).filter((key) => typeof key === "string" && key.length > 0);
    }
    async deleteObjects(keys) {
        const objects = this.store.attachmentObjects;
        if (!objects?.delete || !keys.length)
            return;
        await Promise.all(keys.map((key) => objects.delete(key).catch(() => undefined)));
    }
    /** Periodic cleanup: unsent uploads older than a day lose their row and stored object.
     * Published images are referenced by chat history and are never removed here. */
    async sweepUnpublished() {
        let expired = [];
        let count = 0;
        this.store.transaction(() => {
            const before = Number(this.store.get("SELECT COUNT(*) AS n FROM cli_agent_images")?.n ?? 0);
            expired = this.expireUnpublished();
            count = before - Number(this.store.get("SELECT COUNT(*) AS n FROM cli_agent_images")?.n ?? 0);
        });
        await this.deleteObjects(expired);
        return count;
    }
    async persist(fileId, ciphertext, bytes) {
        if (!this.store.attachmentObjects)
            return;
        try {
            if (await this.direct.storeMedia(fileId, bytes))
                return;
            const { key, digest } = await this.files.writeObject(fileId, ciphertext);
            this.store.run("UPDATE cli_agent_images SET ciphertext='',object_key=?,ciphertext_hash=? WHERE id=?", key, digest, fileId);
        }
        catch (error) {
            this.store.run("DELETE FROM cli_agent_images WHERE id=?", fileId);
            throw error;
        }
    }
    /** Queue bodies keep stable private paths. Tickets are minted only at delivery. */
    delivery(text, deviceId) {
        return mapCliImageLinks(text, (fileId) => {
            const row = this.store.get("SELECT origin FROM cli_agent_images WHERE id=? AND device_id=? AND published=1", fileId, deviceId);
            if (!row)
                throw new CliOpError("invalid", "图片不可用，请重新上传");
            const expires = now() + TICKET_TTL;
            const url = new URL(CLI_IMAGE_PREFIX + fileId, String(row.origin));
            url.searchParams.set("ticket", `${expires}.${this.signature(fileId, expires)}`);
            return url.href;
        });
    }
    publish(text, deviceId) {
        const ids = new Set();
        mapCliImageLinks(text, (fileId) => { ids.add(fileId); return ""; });
        if (ids.size > 5)
            throw new CliOpError("invalid", "最多添加 5 张图片");
        this.store.transaction(() => {
            for (const fileId of ids) {
                if (this.store.attachmentJobs.has(fileId) ||
                    this.store.run("UPDATE cli_agent_images SET published=1 WHERE id=? AND device_id=?", fileId, deviceId).changes !== 1) {
                    throw new CliOpError("invalid", "图片不可用，请重新上传");
                }
            }
        });
    }
    signature(fileId, expires) {
        return createHmac("sha256", this.key).update(`nexagent-image:${fileId}:${expires}`).digest("hex");
    }
    validTicket(fileId, ticket) {
        const match = /^(\d{13})\.([0-9a-f]{64})$/.exec(ticket);
        if (!match)
            return false;
        const expires = Number(match[1]);
        return expires > now() && timingSafeEqual(Buffer.from(match[2], "hex"), Buffer.from(this.signature(fileId, expires), "hex"));
    }
    async readForOwner(imageId, hub, actor, origin, preview) {
        const source = this.store.get("SELECT session_key,item_id,locator,file_id FROM cli_history_images WHERE id=?", imageId);
        if (!source) {
            const image = await this.read(imageId);
            if (!image || !preview || !image.mime.startsWith("image/"))
                return image;
            return { mime: "image/webp", bytes: await compressImagePreview(image.bytes) };
        }
        if (source.file_id)
            return this.read(String(source.file_id));
        const pending = this.syncing.get(imageId);
        if (pending)
            return pending;
        const key = String(source.session_key);
        const session = parseCliKey(key);
        if (!session)
            throw new CliOpError("not_found");
        const sync = async () => {
            const result = await hub.op(actor, session.deviceId, key, "history_image", {
                ref: session.ref, itemId: String(source.item_id), locator: String(source.locator),
            });
            const bytes = Buffer.from(result.data, "base64");
            const uploaded = await this.upload(session.deviceId, origin, bytes);
            const fileId = uploaded.path.slice(CLI_IMAGE_PREFIX.length);
            this.store.transaction(() => {
                if (!this.store.run("UPDATE cli_history_images SET file_id=? WHERE id=?", fileId, imageId).changes) {
                    throw new CliOpError("not_found");
                }
                this.store.run("UPDATE cli_agent_images SET published=1 WHERE id=?", fileId);
            });
            return { mime: attachmentMime(bytes), bytes };
        };
        const job = sync().finally(() => this.syncing.delete(imageId));
        this.syncing.set(imageId, job);
        return job;
    }
    deviceDownload(fileId) {
        const row = this.store.get("SELECT * FROM cli_agent_images WHERE id=? AND published=1", fileId);
        const file = row && this.direct.storedFile(fileId, row);
        return file ? this.direct.download(file) : undefined;
    }
    async read(fileId) {
        const readRow = () => this.store.get("SELECT * FROM cli_agent_images WHERE id=? AND published=1", fileId);
        const row = readRow();
        if (!row)
            return null;
        const file = this.direct.storedFile(fileId, row);
        if (file) {
            const bytes = await this.direct.read(file);
            if (mediaType(bytes) !== row.mime)
                throw new CliOpError("invalid", "媒体类型不符");
            return readRow() ? { mime: String(row.mime), bytes } : null;
        }
        const ciphertext = String(row.ciphertext) || await this.files.readObject(fileId, row.object_key, row.ciphertext_hash);
        if (!readRow())
            return null;
        return { mime: String(row.mime), bytes: Buffer.from(this.store.decrypt(ciphertext), "base64") };
    }
}
