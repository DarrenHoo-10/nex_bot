import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CoreStore } from "../store.ts";
import { OssAttachmentObjects } from "../attachment-objects.ts";
import { ChatFiles } from "../chat-files.ts";
import { CliImages } from "./images.ts";
const DAY = 24 * 60 * 60 * 1000;
describe("CliImages.sweepUnpublished", () => {
    const cleanups = [];
    afterEach(() => { for (const cleanup of cleanups.splice(0).reverse())
        cleanup(); });
    function setup() {
        const root = mkdtempSync(path.join(os.tmpdir(), "cli-images-"));
        const store = new CoreStore(root, randomBytes(32), "synthetic");
        cleanups.push(() => rmSync(root, { recursive: true, force: true }));
        cleanups.push(() => store.close());
        const deleted = [];
        store.attachmentObjects = {
            async put() { },
            async get() { return ""; },
            async delete(key) { deleted.push(key); },
        };
        const images = new CliImages(store, randomBytes(32));
        const add = (id, published, age, objectKey = "") => store.insert("cli_agent_images", {
            id, device_id: "d1", origin: "https://core.test", mime: "image/png", size: 10, ciphertext: "", object_key: objectKey, ciphertext_hash: "", published, created_at: Date.now() - age,
        });
        return { store, images, deleted, add };
    }
    it("cleans abandoned grants only after expiry and keeps adopted media out of the deletion queue", async () => {
        const { store, images } = setup();
        const deleted = [];
        store.attachmentObjects = new OssAttachmentObjects({
            endpoint: "oss-cn-beijing.aliyuncs.com", bucket: "fixture", accessKeyId: "fixture", accessKeySecret: "synthetic",
        }, async (url, init) => {
            if (init?.method === "DELETE")
                deleted.push(new URL(String(url)).pathname.slice(1));
            return new Response(null, { status: 200, headers: { etag: '"version1"' } });
        });
        const files = new ChatFiles(store);
        const key = "device:agy:session";
        const plan = images.direct.prepare("owner", key, { name: "file.bin", kind: "attach", size: 1024 * 1024 + 1 });
        if (plan.mode !== "oss")
            throw new Error("Missing direct upload");
        const receipt = { ticket: plan.ticket, objectUrl: plan.objectUrl };
        await expect(images.direct.complete("other", key, "device", "https://core.test", receipt)).rejects.toMatchObject({ code: "invalid" });
        const { path: saved } = await images.upload("device", "https://core.test", Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]));
        images.publish("![photo](" + saved + ")", "device");
        const fileId = saved.split("/").at(-1);
        expect(images.deviceDownload(fileId)?.size).toBe(8);
        await files.drainPendingDeletions();
        expect(deleted).toEqual([]);
        const later = Date.now() + 20 * 60_000;
        const clock = vi.spyOn(Date, "now").mockReturnValue(later);
        try {
            await expect(images.direct.complete("owner", key, "device", "https://core.test", receipt)).rejects.toThrow("上传凭证无效或已过期");
            await files.drainPendingDeletions();
            expect(deleted).toEqual([plan.fields.key]);
            expect(store.all("SELECT * FROM pending_attachment_deletions")).toEqual([]);
        }
        finally {
            clock.mockRestore();
        }
    });
    it("removes stale unsent uploads with their stored objects and keeps everything else", async () => {
        const { store, images, deleted, add } = setup();
        add("stale", 0, 2 * DAY, "nexbot/attachments/v1/a/stale.enc");
        add("stale-inline", 0, 2 * DAY);
        add("fresh", 0, 60_000, "nexbot/attachments/v1/a/fresh.enc");
        add("sent", 1, 30 * DAY, "nexbot/attachments/v1/a/sent.enc");
        expect(await images.sweepUnpublished()).toBe(2);
        expect(store.all("SELECT id FROM cli_agent_images ORDER BY id").map((row) => row.id)).toEqual(["fresh", "sent"]);
        expect(deleted).toEqual(["nexbot/attachments/v1/a/stale.enc"]);
    });
    it("leaves an upload whose object write is still running", async () => {
        const { store, images, add } = setup();
        add("uploading", 0, 2 * DAY);
        store.attachmentJobs.set("uploading", Promise.resolve());
        expect(await images.sweepUnpublished()).toBe(0);
        expect(store.get("SELECT id FROM cli_agent_images")).toEqual({ id: "uploading" });
    });
});
