import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { CoreStore } from "../store.ts";
import { CliImages } from "./images.ts";

const DAY = 24 * 60 * 60 * 1000;

describe("CliImages.sweepUnpublished", () => {
  const cleanups: Array<() => void> = [];
  afterEach(() => { for (const cleanup of cleanups.splice(0).reverse()) cleanup(); });

  function setup() {
    const root = mkdtempSync(path.join(os.tmpdir(), "cli-images-"));
    const store = new CoreStore(root, randomBytes(32), "synthetic");
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));
    cleanups.push(() => store.close());
    const deleted: string[] = [];
    store.attachmentObjects = {
      async put() {},
      async get() { return ""; },
      async delete(key) { deleted.push(key); },
    };
    const images = new CliImages(store, randomBytes(32));
    const add = (id: string, published: number, age: number, objectKey = "") => store.insert("cli_agent_images", {
      id, device_id: "d1", origin: "https://core.test", mime: "image/png", size: 10, ciphertext: "", object_key: objectKey, ciphertext_hash: "", published, created_at: Date.now() - age,
    });
    return { store, images, deleted, add };
  }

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
