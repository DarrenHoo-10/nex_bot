import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { adapterActivitySql, dropAdapterSchema } from "./topic-schema.ts";
import os from "node:os";
import path from "node:path";
import { randomBytes } from "node:crypto";
import { afterEach, expect, it } from "vitest";
import { CoreStore } from "./store.ts";
import { MemoryModule } from "./memory.ts";
import { createPersonalApp } from "./index.ts";
import { pathToFileURL } from "node:url";
const cleanups = [];
afterEach(async () => { for (const close of cleanups.splice(0).reverse())
    await close(); });
function fixture() {
    const root = mkdtempSync(path.join(os.tmpdir(), "nex-memory-test-"));
    const store = new CoreStore(root, randomBytes(32), "synthetic-memory-token"), memory = new MemoryModule(store);
    cleanups.push(async () => { store.close(); if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith("nex-memory-test-"))
        throw new Error("Unsafe cleanup"); rmSync(root, { recursive: true, force: true }); });
    const bot = store.createBot("任意名字"), peer = store.createBot("任意同伴");
    return { store, memory, bot, peer };
}
it.skipIf(!process.env.NEX_TEST_LEGACY_BUNDLE)("migrates a genuine 0.3.3 fixture without changing existing Agents, note IDs/versions or vault secrets", async () => {
    const f = fixture(), root = path.join(f.store.dir, "legacy"), key = randomBytes(32), token = "synthetic-upgrade-token";
    const legacyCreate = (await import(pathToFileURL(path.resolve(process.env.NEX_TEST_LEGACY_BUNDLE)).href)).createPersonalApp;
    const legacy = await legacyCreate({ dir: root, key, token });
    legacy.store.saveConfig({ provider: "openai", endpoint: "http://127.0.0.1:1/v1", model: "unused-fixture", apiKey: "synthetic-upgrade-key" });
    const bots = legacy.store.all("SELECT id,name,instructions FROM bots ORDER BY id"), botId = String(bots[0].id);
    const doc = legacy.runtime.memory.write(botId, { title: "既有记忆", content: "旧发行版合成记录" });
    const vault = legacy.store.get("SELECT ciphertext FROM secrets WHERE id='model-key'").ciphertext;
    await legacy.close();
    const upgraded = await createPersonalApp({ dir: root, key, token, memoryRuntime: false });
    cleanups.push(() => upgraded.close());
    expect(upgraded.store.all("SELECT id,name,instructions FROM bots ORDER BY id")).toEqual(bots);
    expect(upgraded.runtime.memory.read(botId, String(doc.documentId))).toMatchObject({ id: doc.documentId, version: doc.version, content: "旧发行版合成记录" });
    expect(upgraded.store.get("SELECT ciphertext FROM secrets WHERE id='model-key'")?.ciphertext).toBe(vault);
    expect(upgraded.store.all("PRAGMA foreign_key_check")).toEqual([]);
});
it("checks remote activity before removing unused adapter tables and keeps local task provenance", () => {
    const db = new DatabaseSync(":memory:");
    try {
        db.exec(`
      PRAGMA foreign_keys=ON;
      CREATE TABLE bots(id TEXT PRIMARY KEY,workspace_id TEXT,owner_user_id TEXT,UNIQUE(id,workspace_id,owner_user_id));
      CREATE TABLE memberships(workspace_id TEXT,user_id TEXT,PRIMARY KEY(workspace_id,user_id));
      CREATE TABLE memory_documents(id TEXT PRIMARY KEY);
      CREATE TABLE tasks(id TEXT PRIMARY KEY);
      CREATE TABLE assistant_memory_uses(task_id TEXT,message_id TEXT,PRIMARY KEY(task_id,message_id));
      CREATE TABLE bot_lifecycle_banks(operation_id TEXT,provider_bank_id TEXT);
      CREATE TABLE secrets(id TEXT PRIMARY KEY);
    `);
        for (const file of ["memory-schema.sql", "memory-lifecycle-schema.sql"]) {
            db.exec(readFileSync(new URL(file, import.meta.url), "utf8"));
        }
        db.exec(`
      INSERT INTO memberships VALUES('w','owner');
      INSERT INTO tasks VALUES('reader');
      INSERT INTO memory_bank_bindings(id,workspace_id,owner_user_id,scope,provider_bank_id,state)
        VALUES('bank','w','owner','workspace','provider','provisioning');
      INSERT INTO memory_source_registry VALUES('source','bank','document','doc',1,'digest','user_stated','doc',NULL,1,'active');
      INSERT INTO memory_task_sources VALUES('reader','source');
      INSERT INTO memory_transfers(id,bank_id,source_id,kind,status,provider_operation_id,request_hash,created_at)
        VALUES('op','bank','source','retain','queued','provider-op','digest',1);
      INSERT INTO memory_forget_rules VALUES('forget','selector','{}','cleaning',1,NULL);
      INSERT INTO secrets VALUES('memory-plugin-settings'),('model-key');
    `);
        expect(db.prepare(adapterActivitySql).get()).toBeUndefined();
        db.exec("UPDATE memory_transfers SET attempts=1,status='unknown'");
        expect(db.prepare(adapterActivitySql).get()).toBeDefined();
        expect(db.prepare("SELECT status FROM memory_forget_rules").get()?.status).toBe("cleaning");
        db.exec("UPDATE memory_transfers SET attempts=0,status='queued'");
        db.exec(dropAdapterSchema);
        expect(db.prepare("SELECT * FROM assistant_memory_uses").get()).toMatchObject({ task_id: "reader", message_id: "document:doc" });
        expect(db.prepare("SELECT status FROM memory_forget_rules").get()?.status).toBe("completed");
        expect(db.prepare("SELECT id FROM secrets").all()).toEqual([{ id: "model-key" }]);
        expect(db.prepare("PRAGMA foreign_key_check").all()).toEqual([]);
    }
    finally {
        db.close();
    }
});
it("forgets a single document without clearing conversations or unrelated documents", () => {
    const f = fixture();
    const keep = f.memory.write(f.peer, { title: "保留", content: "无关文档" });
    const { documentId } = f.memory.write(f.bot, { title: "共享", scope: "workspace", content: "显式共享事实" });
    expect(() => f.memory.write(f.bot, { title: "配置", content: "api_key=synthetic-secret-value-123456" })).toThrow();
    const plan = f.memory.privacy.preview(f.bot, { documentId });
    expect(plan).toMatchObject({ documents: [documentId], messages: [], tasks: [], bots: [] });
    expect(f.memory.forget(f.bot, { documentId }, plan.revision)).toMatchObject({ status: "completed", documents: 1 });
    expect(() => f.memory.read(f.bot, String(documentId))).toThrow();
    expect(f.memory.read(f.peer, String(keep.documentId))).toMatchObject({ content: "无关文档" });
    expect(f.store.all("SELECT name FROM sqlite_master WHERE type='table' AND name IN ('memory_bank_bindings','memory_source_registry')")).toEqual([]);
    expect(f.store.all("PRAGMA foreign_key_check")).toEqual([]);
});
