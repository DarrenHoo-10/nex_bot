import { randomBytes, randomUUID } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { CoreStore } from "./store.ts";
import { Vault, VaultError } from "./vault.ts";
import { SECRET_FILL_TTL_MS, SECRET_PURGE_MS, SECRET_REVEAL_TTL_MS } from "../../shared/secrets.ts";

const tempDirs: string[] = [];

function makeStore() {
  const dir = mkdtempSync(path.join(os.tmpdir(), "nexbot-vault-test-"));
  tempDirs.push(dir);
  const key = randomBytes(32);
  const store = new CoreStore(dir, key, "test-token");
  return { dir, key, store };
}

afterEach(() => {
  for (const dir of tempDirs.splice(0)) {
    try {
      rmSync(dir, { recursive: true, force: true });
    } catch {
      /* ignore cleanup race */
    }
  }
});

describe("Vault service and migration 65", () => {
  it("applies migration 65 on empty db and upgrades an existing v64 db", () => {
    const { dir, key, store } = makeStore();
    expect(store.get("SELECT version FROM schema_migrations WHERE version=65")).toBeTruthy();
    expect(store.get("SELECT name FROM sqlite_master WHERE type='table' AND name='vault_items'")).toBeTruthy();
    expect(store.get("SELECT name FROM sqlite_master WHERE type='table' AND name='vault_requests'")).toBeTruthy();
    expect(store.get("SELECT name FROM sqlite_master WHERE type='table' AND name='vault_events'")).toBeTruthy();

    // Simulate a pre-65 database by dropping migration 65 and reopening CoreStore
    store.db.exec("DROP TABLE vault_events; DROP TABLE vault_requests; DROP TABLE vault_items; DELETE FROM schema_migrations WHERE version=65;");
    store.close();

    const upgraded = new CoreStore(dir, key, "test-token");
    expect(upgraded.get("SELECT version FROM schema_migrations WHERE version=65")).toBeTruthy();
    expect(upgraded.get("SELECT name FROM sqlite_master WHERE type='table' AND name='vault_items'")).toBeTruthy();
    upgraded.close();
  });

  it("handles create, update, patch, rename, softDelete, restore and version conflicts", () => {
    let clock = 1_700_000_000_000;
    const { store } = makeStore();
    try {
      const vault = new Vault(store, () => {}, () => clock);
      const fill = vault.createFill({
        requester: "bot:assistant-1",
        scene: "DeepSeek API",
        form: {
          fields: [
            { key: "base_url", label: "Base URL", type: "url", default: "https://api.deepseek.com" },
            { key: "api_key", label: "API Key", type: "password" },
          ],
        },
        conversationId: "conv-1",
      });
      expect(fill.status).toBe("pending");
      expect(fill.card.update).toBe(false);

      const submitted = vault.submit(
        fill.requestId,
        { base_url: "https://api.deepseek.com", api_key: "sk-live-secret-0001" },
        { sessionId: "sess-1", deviceName: "MacBook" },
      );
      expect(submitted.itemId).toMatch(/^sec_[a-z2-7]{12}$/);
      expect(submitted.version).toBe(1);

      // List returns metadata only, never values
      const listed = vault.list("deepseek");
      expect(listed).toHaveLength(1);
      expect(JSON.stringify(listed)).not.toContain("sk-live-secret-0001");

      // Duplicate scene on create fails with existing sec_id
      expect(() =>
        vault.createFill({
          requester: "bot:assistant-2",
          scene: "deepseek api",
          form: { fields: [{ key: "api_key", label: "Key", type: "password" }] },
        }),
      ).toThrow(submitted.itemId);

      // Update via fill card keeps existing value when empty and requires new field
      clock += 1000;
      const updFill = vault.createFill({
        requester: "bot:assistant-1",
        itemId: submitted.itemId,
        expectedVersion: 1,
        form: {
          fields: [
            { key: "base_url", label: "Base URL", type: "url" },
            { key: "api_key", label: "API Key", type: "password" },
            { key: "org_id", label: "组织 ID", type: "text" },
          ],
        },
      });
      expect(updFill.card.update).toBe(true);
      expect(() =>
        vault.submit(updFill.requestId, { base_url: "", api_key: "" }, { sessionId: "sess-1" }),
      ).toThrow(/组织 ID/);

      const updated = vault.submit(
        updFill.requestId,
        { base_url: "", api_key: "", org_id: "org-123" },
        { sessionId: "sess-1" },
      );
      expect(updated.version).toBe(2);

      // Verify old api_key preserved & org_id added
      const resolved = vault.resolve(
        [
          { itemId: submitted.itemId, field: "api_key" },
          { itemId: submitted.itemId, field: "org_id" },
        ],
        "bot:assistant-2",
        "exec",
        "app",
      );
      expect(resolved.material.get(`${submitted.itemId}.api_key`)).toBe("sk-live-secret-0001");
      expect(resolved.material.get(`${submitted.itemId}.org_id`)).toBe("org-123");

      // Rename with wrong version fails
      expect(() => vault.rename(submitted.itemId, 1, "DeepSeek V3", "bot:assistant-1")).toThrow(VaultError);
      const renamed = vault.rename(submitted.itemId, 2, "DeepSeek V3", "bot:assistant-1");
      expect(renamed.version).toBe(3);
      expect(renamed.scene).toBe("DeepSeek V3");

      // Patch updates values
      const patched = vault.patch(
        submitted.itemId,
        { expectedVersion: 3, values: { api_key: "sk-live-secret-0002" } },
        "user:sess-1",
      );
      expect(patched.version).toBe(4);

      // Soft delete blocks resolve and allows restore
      const deleted = vault.softDelete(submitted.itemId, 4, "user:sess-1");
      expect(deleted.deletedAt).not.toBeNull();
      expect(vault.list()).toHaveLength(0);
      expect(vault.listDeleted()).toHaveLength(1);
      expect(() =>
        vault.resolve([{ itemId: submitted.itemId, field: "api_key" }], "bot:1", "exec", "app"),
      ).toThrow(/已删除/);

      const restored = vault.restore(submitted.itemId, deleted.version, "user:sess-1");
      expect(restored.deletedAt).toBeNull();
      expect(restored.version).toBe(6);
      expect(vault.list()).toHaveLength(1);
    } finally {
      store.close();
    }
  });

  it("supersedes same-scene pending fills and enforces 3 pending fills per conversation", () => {
    const { store } = makeStore();
    try {
      const vault = new Vault(store);
      const form = { fields: [{ key: "api_key", label: "API Key", type: "password" as const }] };
      const first = vault.createFill({ requester: "bot:1", scene: "OpenAI", form, conversationId: "c1" });
      const second = vault.createFill({ requester: "bot:1", scene: "OpenAI", form, conversationId: "c1" });
      expect(vault.getRequest(first.requestId)?.status).toBe("superseded");
      expect(vault.getRequest(second.requestId)?.status).toBe("pending");

      vault.createFill({ requester: "bot:1", scene: "Anthropic", form, conversationId: "c1" });
      vault.createFill({ requester: "bot:1", scene: "Gemini", form, conversationId: "c1" });
      // 4th distinct pending card in same conversation rejected
      expect(() =>
        vault.createFill({ requester: "bot:1", scene: "Cohere", form, conversationId: "c1" }),
      ).toThrow(/上限/);
    } finally {
      store.close();
    }
  });

  it("enforces one-time reveal, 409 on replay, 10-minute TTL, and hourly rate limit", async () => {
    let clock = 1_700_000_000_000;
    const { store } = makeStore();
    try {
      const vault = new Vault(store, () => {}, () => clock);
      const item = vault.putDirect({
        requester: "user",
        actor: "user:s1",
        scene: "QQ 邮箱",
        form: {
          fields: [
            { key: "email", label: "邮箱", type: "email" },
            { key: "password", label: "密码", type: "password" },
          ],
        },
        values: { email: "me@qq.com", password: "qq-secret-password" },
      });

      const revealReq = vault.createReveal({ requester: "bot:1", itemId: item.id, conversationId: "c1" });
      expect(revealReq.card.expiresAt).toBe(clock + SECRET_REVEAL_TTL_MS);

      // Concurrent attempts: only one succeeds, the other gets 409
      const results = await Promise.allSettled([
        Promise.resolve().then(() => vault.revealOnce(revealReq.requestId, { sessionId: "s1", deviceName: "iPhone" })),
        Promise.resolve().then(() => vault.revealOnce(revealReq.requestId, { sessionId: "s2", deviceName: "Mac" })),
      ]);
      const ok = results.filter((r) => r.status === "fulfilled");
      const failed = results.filter((r) => r.status === "rejected");
      expect(ok).toHaveLength(1);
      expect(failed).toHaveLength(1);
      const err = (failed[0] as PromiseRejectedResult).reason as VaultError;
      expect(err.status).toBe(409);
      expect(err.message).toContain("已在");

      // Expired reveal card returns 409
      const expiredReq = vault.createReveal({ requester: "bot:1", itemId: item.id });
      clock += SECRET_REVEAL_TTL_MS + 1;
      expect(() => vault.revealOnce(expiredReq.requestId, { sessionId: "s1" })).toThrow(/已过期/);

      // Rate limit: 19 more reveals succeed (total 20 in window), 21st gets 429
      for (let i = 0; i < 19; i++) {
        const t = vault.ticket(item.id, { sessionId: "s1" });
        vault.revealOnce(t.requestId, { sessionId: "s1" });
      }
      const blocked = vault.ticket(item.id, { sessionId: "s1" });
      let limitErr: VaultError | undefined;
      try {
        vault.revealOnce(blocked.requestId, { sessionId: "s1" });
      } catch (e) {
        limitErr = e as VaultError;
      }
      expect(limitErr?.status).toBe(429);
    } finally {
      store.close();
    }
  });

  it("expires pending requests and purges soft-deleted items and secrets after 30 days", () => {
    let clock = 1_700_000_000_000;
    const { store } = makeStore();
    try {
      const vault = new Vault(store, () => {}, () => clock);
      const fill = vault.createFill({
        requester: "bot:1",
        scene: "Temp Key",
        form: { fields: [{ key: "api_key", label: "Key", type: "password" }] },
      });
      const item = vault.putDirect({
        requester: "user",
        actor: "user:s1",
        scene: "Old Key",
        form: { fields: [{ key: "api_key", label: "Key", type: "password" }] },
        values: { api_key: "old-secret-value" },
      });
      vault.createReveal({ requester: "bot:1", itemId: item.id });
      vault.softDelete(item.id, 1, "user:s1");

      clock += SECRET_FILL_TTL_MS + 1;
      const firstPurge = vault.purge(clock);
      expect(firstPurge.expiredRequests).toBe(1);
      expect(firstPurge.purgedItems).toBe(0);
      expect(vault.getRequest(fill.requestId)?.status).toBe("expired");

      clock += SECRET_PURGE_MS;
      const secondPurge = vault.purge(clock);
      expect(secondPurge.purgedItems).toBe(1);
      expect(store.get("SELECT id FROM vault_items WHERE id=?", item.id)).toBeUndefined();
      expect(store.get("SELECT id FROM secrets WHERE id=?", `vault:${item.id}`)).toBeUndefined();
      expect(store.get("SELECT action FROM vault_events WHERE item_id=? AND action='purge'", item.id)).toBeTruthy();
    } finally {
      store.close();
    }
  });

  it("rejects tampered/swapped ciphertext without leaking secrets", () => {
    const { store } = makeStore();
    try {
      const vault = new Vault(store);
      const form = { fields: [{ key: "api_key", label: "Key", type: "password" as const }] };
      const a = vault.putDirect({ requester: "user", actor: "user:1", scene: "A", form, values: { api_key: "secret-AAAA" } });
      const b = vault.putDirect({ requester: "user", actor: "user:1", scene: "B", form, values: { api_key: "secret-BBBB" } });

      // Swap ciphertexts in secrets table
      const cipherB = store.get("SELECT ciphertext FROM secrets WHERE id=?", `vault:${b.id}`)!.ciphertext;
      store.run("UPDATE secrets SET ciphertext=? WHERE id=?", cipherB, `vault:${a.id}`);

      expect(() => vault.resolve([{ itemId: a.id, field: "api_key" }], "bot:1", "exec", "app")).toThrow(/校验失败/);
    } finally {
      store.close();
    }
  });

  it("canary check: plaintext never appears in core.db or core.db-wal binary bytes", () => {
    const { dir, store } = makeStore();
    const canary = `NEXBOT-CANARY-${randomUUID()}`;
    try {
      const vault = new Vault(store);
      const fill = vault.createFill({
        requester: "bot:canary",
        scene: "Canary Service",
        form: {
          fields: [
            { key: "url", label: "URL", type: "url", default: "https://canary.example.com" },
            { key: "api_key", label: "API Key", type: "password" },
          ],
        },
        conversationId: "conv-canary",
      });
      const submitted = vault.submit(
        fill.requestId,
        { url: "https://canary.example.com", api_key: canary },
        { sessionId: "sess-canary", deviceName: "TestPC" },
      );
      const resolved = vault.resolve([{ itemId: submitted.itemId, field: "api_key" }], "bot:canary", "fetch", "app");
      expect(resolved.material.get(`${submitted.itemId}.api_key`)).toBe(canary);

      const reveal = vault.createReveal({ requester: "bot:canary", itemId: submitted.itemId });
      const revealed = vault.revealOnce(reveal.requestId, { sessionId: "sess-canary", deviceName: "TestPC" });
      expect(revealed.values.api_key).toBe(canary);

      const dbBytes = readFileSync(path.join(dir, "core.db"));
      expect(dbBytes.includes(Buffer.from(canary, "utf8"))).toBe(false);
      const walPath = path.join(dir, "core.db-wal");
      if (existsSync(walPath)) {
        const walBytes = readFileSync(walPath);
        expect(walBytes.includes(Buffer.from(canary, "utf8"))).toBe(false);
      }
    } finally {
      store.close();
    }
  });
});
