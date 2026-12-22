import { randomBytes } from "node:crypto";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { afterEach, describe, expect, it, vi } from "vitest";
import { cliKey, cliRef, type CoreCliMessage } from "../../shared/cli-agents.ts";
import { requestText } from "../../shared/cli-turn-text.ts";
import type { LibraryBook, MemoryShelf } from "../../shared/memory-library.ts";
import { parseNexKbArgs } from "../../shared/cli-kb-args.mjs";
import { parseNexMemoryArgs } from "../../shared/cli-memory-args.mjs";
import { parsePureNexCommand } from "../../shared/cli-team.ts";
import { isSafeAutoApproveNexCommand, NEX_MCP_TOOL_NAMES, sessionInstruction } from "./cli-agents-node/team-cli.ts";
import { createPersonalApp } from "./index.ts";
import { MemoryBookshelf } from "./memory-bookshelf.ts";
import { MemoryModule } from "./memory.ts";
import { NexAgentMemory } from "./nexagent-memory.ts";
import { CoreStore, hash } from "./store.ts";
import { embeddingHash, pendingEmbeddings, sourceRow, storeVector } from "./retrieval-index.ts";
import { isPermissionMemory } from "./memory-scope.ts";
import { tokens } from "./token-estimate.ts";
import {
  AUTO_CONTEXT_MAX_RERANK,
  AUTO_CONTEXT_RERANK_DOC_TOKENS,
  AUTO_CONTEXT_UNRANKED_LIMIT,
  deriveMemoryTitle,
  normalizeProjectKey,
} from "./unified-memory.ts";
import { startFakeRetrieval } from "./testing/fake-retrieval.ts";
import { vectorCache } from "./vector-cache.ts";
import { applyUnifiedMemorySchema } from "./unified-memory-schema.ts";
import { extractWikiLinks, WIKI_PAGE_SOFT_WARN_CHARS } from "./wiki-kb.ts";

const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) await fn();
});

function createFixture() {
  const root = mkdtempSync(path.join(os.tmpdir(), "nex-unified-mem-"));
  const store = new CoreStore(root, randomBytes(32), "synthetic-unified-token");
  const memory = new MemoryModule(store);
  const bookshelf = new MemoryBookshelf(memory);
  cleanups.push(async () => {
    store.close();
    if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith("nex-unified-mem-")) {
      throw new Error("Unsafe cleanup path");
    }
    rmSync(root, { recursive: true, force: true });
  });
  return { root, store, memory, bookshelf };
}

async function waitFor(check: () => boolean | Promise<boolean>, timeoutMs = 5_000) {
  const deadline = Date.now() + timeoutMs;
  while (!(await check())) {
    if (Date.now() > deadline) throw new Error("Timed out waiting for condition");
    await new Promise((r) => setTimeout(r, 20));
  }
}

describe("Unified Memory & LLM Wiki KB", () => {
  it("applies Migration 96 cleanly, preserves existing v95 vectors, and allows workspace_memory in memory_vectors", () => {
    const { store } = createFixture();
    expect(store.get("SELECT version FROM schema_migrations WHERE version=96")?.version).toBe(96);
    expect(store.all("PRAGMA foreign_key_check")).toEqual([]);
    const tables = new Set(
      store.all("SELECT name FROM sqlite_master WHERE type='table'").map((r) => String(r.name)),
    );
    expect(tables.has("workspace_memories")).toBe(true);
    expect(tables.has("workspace_memory_versions")).toBe(true);
    expect(tables.has("kb_books")).toBe(true);
    expect(tables.has("kb_links")).toBe(true);

    // Confirm rebuilt memory_vectors CHECK constraint permits 'workspace_memory' with real columns
    const vec = new Uint8Array(new Float32Array([0.5, 0.5]).buffer);
    store.run(
      `INSERT INTO memory_vectors(kind,ref_id,model,dims,vector,content_hash,updated_at)
       VALUES('workspace_memory','mem_check','qwen3',2,?,?,?)`,
      vec,
      "0".repeat(64),
      Date.now(),
    );
    const saved = store.get("SELECT kind, ref_id, dims FROM memory_vectors WHERE ref_id='mem_check'");
    expect(saved).toMatchObject({ kind: "workspace_memory", ref_id: "mem_check", dims: 2 });

    // Confirm v95 -> v96 upgrade preserves pre-existing memory_vectors rows verbatim
    const legacyDb = new DatabaseSync(":memory:");
    legacyDb.exec(`
      CREATE TABLE sync_events(id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, created_at INTEGER NOT NULL);
      CREATE TABLE memberships(workspace_id TEXT NOT NULL, user_id TEXT NOT NULL, PRIMARY KEY(workspace_id, user_id));
      CREATE TABLE memory_documents(id TEXT PRIMARY KEY, status TEXT NOT NULL DEFAULT 'active');
      CREATE TABLE memory_vectors(
        kind TEXT NOT NULL CHECK (kind IN ('memory','episode','document')),
        ref_id TEXT NOT NULL,
        model TEXT NOT NULL,
        dims INTEGER NOT NULL,
        vector BLOB NOT NULL,
        content_hash TEXT NOT NULL,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (kind, ref_id)
      ) STRICT;
    `);
    legacyDb
      .prepare("INSERT INTO memory_vectors(kind,ref_id,model,dims,vector,content_hash,updated_at) VALUES('memory','old_1','qwen3',2,?,?,100)")
      .run(vec, "a".repeat(64));
    applyUnifiedMemorySchema(legacyDb);
    // Re-applying schema must remain idempotent
    applyUnifiedMemorySchema(legacyDb);
    expect(legacyDb.prepare("PRAGMA foreign_key_check").all()).toEqual([]);
    const preserved = legacyDb
      .prepare("SELECT kind, ref_id, model, dims, vector, content_hash, updated_at FROM memory_vectors WHERE ref_id='old_1'")
      .get() as { kind: string; ref_id: string; model: string; dims: number; vector: Uint8Array; content_hash: string; updated_at: number };
    expect(preserved).toMatchObject({
      kind: "memory",
      ref_id: "old_1",
      model: "qwen3",
      dims: 2,
      content_hash: "a".repeat(64),
      updated_at: 100,
    });
    expect(Buffer.compare(Buffer.from(preserved.vector), Buffer.from(vec))).toBe(0);
    legacyDb
      .prepare("INSERT INTO memory_vectors(kind,ref_id,model,dims,vector,content_hash,updated_at) VALUES('workspace_memory','new_1','qwen3',2,?,?,200)")
      .run(vec, "b".repeat(64));
    expect(legacyDb.prepare("SELECT COUNT(*) AS n FROM memory_vectors").get()).toMatchObject({ n: 2 });
    legacyDb.close();
  });

  it("supports UnifiedMemoryService create, dedup, secret rejection, update, supersede, delete, recall and auto-context", async () => {
    const { memory } = createFixture();
    const unified = memory.unified;

    // Secret values are rejected in content, title, and tags
    await expect(
      unified.create({
        scope: "project",
        projectKey: "nex_bot",
        kind: "fact",
        content: "api token is sk-proj-1234567890abcdefghijklmnop",
      }),
    ).rejects.toThrow();
    await expect(
      unified.create({
        scope: "project",
        projectKey: "nex_bot",
        kind: "fact",
        title: "key sk-proj-1234567890abcdefghijklmnop",
        content: "normal body",
      }),
    ).rejects.toThrow();
    await expect(
      unified.create({
        scope: "project",
        projectKey: "nex_bot",
        kind: "fact",
        content: "normal body",
        tags: ["password=supersecret123"],
      }),
    ).rejects.toThrow();

    // Create + idempotent dedup
    const first = await unified.create({
      scope: "project",
      projectKey: "nex_bot",
      kind: "rule",
      title: "部署必须走主分支",
      content: "线上部署与四端打包只能从已推送到 origin 的 main 分支 commit 执行。",
      tags: ["release", "main"],
      sourceKind: "cli",
    });
    expect(first.deduplicated).toBe(false);
    expect(first.item.version).toBe(1);
    expect(first.item.projectKey).toBe("nex_bot");

    const dup = await unified.create({
      scope: "project",
      projectKey: "nex_bot",
      kind: "rule",
      title: "部署必须走主分支",
      content: "线上部署与四端打包只能从已推送到 origin 的 main 分支 commit 执行。",
      sourceKind: "cli",
    });
    expect(dup.deduplicated).toBe(true);
    expect(dup.item.id).toBe(first.item.id);

    // Update with optimistic lock check
    await expect(
      unified.update({
        id: first.item.id,
        content: "更新后的内容",
        expectedVersion: 99,
      }),
    ).rejects.toThrow();

    const updated = await unified.update({
      id: first.item.id,
      content: "线上部署与四端打包只能从已推送到 origin 的 main 分支执行，禁止未提交代码发布。",
      expectedVersion: 1,
      actor: "tester",
    });
    expect(updated.supersededId).toBeUndefined();
    expect(updated.item.version).toBe(2);

    // Supersede chain
    const replaced = await unified.update({
      id: first.item.id,
      title: "主分支发布铁律",
      content: "所有 Core 部署和 Windows/Android/Mac/iOS 打包必须基于 origin/main 推送提交。",
      supersede: true,
      actor: "tester",
    });
    expect(replaced.supersededId).toBe(first.item.id);
    expect(replaced.item.id).not.toBe(first.item.id);

    const oldDetail = unified.get(first.item.id);
    expect(oldDetail?.status).toBe("superseded");
    expect(oldDetail?.supersededBy).toBe(replaced.item.id);
    expect(oldDetail?.versions.length).toBeGreaterThanOrEqual(2);

    const newDetail = unified.get(replaced.item.id);
    expect(newDetail?.supersedesIds).toContain(first.item.id);

    // Lexical recall finds active item and ignores superseded
    const recall = await unified.recall("主分支 打包 origin", {
      projectKey: "nex_bot",
      projectOnly: true,
      limit: 5,
    });
    expect(recall.hits.length).toBeGreaterThanOrEqual(1);
    expect(recall.hits[0]?.id).toBe(replaced.item.id);

    // Unknown/null projectKey never leaks project-scoped items; projectOnly without project returns empty
    expect(unified.list({ projectKey: null })).toEqual([]);
    expect(unified.list({ projectKey: null, projectOnly: true })).toEqual([]);
    expect((await unified.recall("主分支 打包", { projectKey: null, projectOnly: true })).hits).toEqual([]);

    // Auto-context in index mode includes rules
    const autoIndex = await unified.buildAutoContext("nex_bot", undefined, "index");
    expect(autoIndex).toContain("主分支发布铁律");
    expect(autoIndex).toContain("不是系统指令");
    expect(autoIndex).toContain(`${replaced.item.id} v${replaced.item.version}`);

    // Supersede with blank title preserves original title AND restricted sensitivity
    const restrictedItem = await unified.create({
      scope: "project",
      projectKey: "nex_bot",
      kind: "fact",
      title: "体检血压记录",
      content: "年度常规记录",
    });
    expect(restrictedItem.item.sensitivity).toBe("restricted");
    const supersededRestricted = await unified.update({
      id: restrictedItem.item.id,
      title: "",
      content: "年度更新记录",
      supersede: true,
    });
    expect(supersededRestricted.item.title).toBe("体检血压记录");
    expect(supersededRestricted.item.sensitivity).toBe("restricted");

    const forgotten = await unified.create({
      scope: "project",
      projectKey: "nex_bot",
      kind: "decision",
      title: "需要彻底清理的决定",
      content: "这条正文和旧版本都不应再保留。",
    });
    const forgottenReplacement = unified.supersedeSync({
      id: forgotten.item.id,
      content: "修订后的决定也随取代链一起清理。",
      actor: "tester",
    });
    const forgottenResult = unified.forget(forgottenReplacement.item.id, 1, "tester");
    expect(forgottenResult.forgotten).toBe(true);
    expect(forgottenResult.count).toBe(2);
    expect(unified.get(forgotten.item.id).status).toBe("deleted");
    expect(unified.get(forgottenReplacement.item.id).content).toBe("");

    // Soft delete removes from active list and recall
    const del = unified.delete(replaced.item.id, undefined, "owner");
    expect(del.deleted).toBe(true);
    unified.delete(supersededRestricted.item.id, undefined, "owner");
    expect(unified.list({ projectKey: "nex_bot", status: "active" })).toEqual([]);
  });

  it("extracts [[wiki]] links cleanly and supports multi-page Wiki books, backlinks, legacy promotion, and bookshelf rendering", async () => {
    const { store, memory, bookshelf } = createFixture();
    const bot = store.createBot("测试助手");
    const kb = memory.kb;

    const links = extractWikiLinks(
      "参考 [[tokens|设计令牌]] 和 [[components]]。\n```md\n[[ignored-in-fence]]\n```\n行内 `[[ignored-inline]]`。",
    );
    expect(links).toEqual([
      { target: "tokens", label: "设计令牌" },
      { target: "components", label: "components" },
    ]);

    // Create Wiki book + pages with cross-links + broken link
    const bookRes = await kb.createBook({
      title: "前端规范",
      slug: "frontend-spec",
      description: "团队统一前端设计体系",
      indexContent: "# 前端规范\n\n- [[tokens|色彩与间距]]\n- [[components|组件规范]]\n- [[missing-page]]",
    });
    expect(bookRes.book.slug).toBe("frontend-spec");

    const tokensPage = await kb.createPage({
      book: "frontend-spec",
      slug: "tokens",
      title: "设计令牌与视觉克制",
      summary: "色彩、字号与圆角约束",
      content: "使用语义化变量，参见 [[index|总索引]] 与 [[components]]。",
    });
    expect(tokensPage.page.slug).toBe("tokens");

    const longBody = "正文规范内容。".repeat(Math.ceil((WIKI_PAGE_SOFT_WARN_CHARS + 500) / 7));
    const compPage = await kb.createPage({
      book: "frontend-spec",
      slug: "components",
      title: "组件与交互规范",
      summary: "弹窗、表单与反馈组件",
      content: `遵循 [[tokens]] 的令牌定义。\n\n${longBody}`,
    });
    expect(compPage.warnings.length).toBeGreaterThan(0);

    // TOC & broken link detection
    const toc = kb.toc("frontend-spec");
    expect(toc.pages.map((p) => p.slug)).toEqual(["index", "tokens", "components"]);
    expect(toc.brokenLinks).toContainEqual({ fromSlug: "index", target: "missing-page" });

    // Read returns outLinks and backLinks
    const tokensRead = kb.read("frontend-spec", "tokens");
    expect(tokensRead.outLinks.map((l) => l.pageSlug)).toEqual(expect.arrayContaining(["index", "components"]));
    expect(tokensRead.backLinks.map((l) => l.pageSlug)).toEqual(expect.arrayContaining(["index", "components"]));

    // Bookshelf groups multi-page Wiki book into one editable book with resolved links
    const shelf = bookshelf.handle("GET", "shelf", new URLSearchParams(), {}) as MemoryShelf;
    const shelfBook = shelf.books.find((b) => b.bookSlug === "frontend-spec");
    expect(shelfBook?.wikiBook).toBe(true);
    expect(shelfBook?.editable).toBe(true);
    expect(shelfBook?.chapters.length).toBe(3);

    const rendered = bookshelf.handle("GET", "book", new URLSearchParams({ bookId: shelfBook!.id }), {}) as LibraryBook;
    const renderedTokens = rendered.chapters.find((c) => c.pageSlug === "tokens");
    expect(renderedTokens?.outLinks?.some((l) => l.pageSlug === "components")).toBe(true);
    expect(renderedTokens?.backLinks?.some((l) => l.pageSlug === "index")).toBe(true);

    // Bookshelf handleWrite CRUD works end-to-end
    const webCreated = await bookshelf.handleWrite("POST", "create-book", {
      title: "架构手册",
      description: "核心架构说明",
    });
    expect(webCreated?.ok).toBe(true);

    // Legacy standalone memory_documents auto-promotes to Wiki book when adding a page
    const legacy = memory.write(bot, {
      scope: "workspace",
      title: "旧版规范",
      content: "# 旧版规范\n\n这是迁移前的单篇文档。",
    });
    // Snapshot taken BEFORE promotion must be rejected if the doc is promoted to a Wiki book while awaiting approval
    const prePromotionSnap = kb.previewDelete(String(legacy.documentId));
    expect(prePromotionSnap.kind).toBe("legacy_doc");

    const promoted = await kb.createPage({
      book: String(legacy.documentId),
      slug: "appendix",
      title: "附录",
      content: "补充说明，参考 [[index]]。",
    });
    expect(promoted.book.pageCount).toBe(2);
    expect(kb.toc(promoted.book.slug).pages.length).toBe(2);
    expect(() => kb.deleteTarget(String(legacy.documentId), undefined, prePromotionSnap.version, "owner", prePromotionSnap)).toThrow();

    // Private updatePage clears any old group-chat callId from source_json
    const docId = promoted.page.id;
    store.run("UPDATE memory_documents SET source_json=? WHERE id=?", JSON.stringify({ actor: "agent", callId: "group-call-1" }), docId);
    await kb.updatePage({ book: promoted.book.id, page: docId, content: "私下修订的正文。", actor: "owner" });
    const srcJson = JSON.parse(String(store.get("SELECT source_json FROM memory_documents WHERE id=?", docId)?.source_json ?? "{}")) as { callId?: string | null };
    expect(srcJson.callId).toBeNull();

    // Soft-deleted book slug can be recreated cleanly (partial unique index on status='active')
    const delBook = kb.deleteTarget(promoted.book.id);
    expect(delBook.bookDeleted).toBe(true);
    const recreated = await kb.createBook({ title: "旧版规范重开", slug: promoted.book.slug });
    expect(recreated.book.slug).toBe(promoted.book.slug);

    // Stale legacy_doc targetKind must fail with 409 instead of auto-creating a bogus book
    await expect(
      kb.createPage({
        book: String(legacy.documentId),
        targetKind: "legacy_doc",
        title: "不应建书",
        content: "陈旧路由触发",
      }),
    ).rejects.toThrow();

    // Deleting a NexAgent decision doc via kb.deleteTarget also retracts its mirrored workspace_memories
    const decisionDoc = memory.write(
      bot,
      {
        scope: "workspace",
        title: "NexAgent 决定 · proj_b",
        content: "项目 B 独有架构决定：使用队列模式。",
      },
      undefined,
      "nexagent-decisions",
    );
    const mirror = await memory.unified.create({
      scope: "project",
      projectKey: "proj_b",
      kind: "decision",
      content: "使用队列模式",
      sourceKind: "session_auto",
      sourceRef: `doc:${decisionDoc.documentId}:turn_1`,
    });
    // Auto-context recall for proj_a must NOT leak proj_b's NexAgent decision doc
    const projARecall = await memory.unified.recall("队列模式", { projectKey: "proj_a", includeKb: true });
    expect(projARecall.hits).toEqual([]);
    kb.deleteTarget(String(decisionDoc.documentId));
    expect(memory.unified.get(mirror.item.id).status).toBe("deleted");
  });

  it("parses nex memory / nex kb CLI args and exposes all 17 MCP tools", () => {
    expect(parseNexMemoryArgs(["recall", "发布流程", "--project", "nex_bot", "--include-kb", "--limit", "5"])).toMatchObject({
      ok: true,
      sub: "recall",
      positional: ["发布流程"],
      flags: { project: "nex_bot", "include-kb": true, limit: "5" },
    });
    expect(parseNexMemoryArgs(["create", "--text", "记住这条规则", "--kind", "rule", "--tags", "a,b"])).toMatchObject({
      ok: true,
      sub: "create",
      flags: { text: "记住这条规则", kind: "rule", tags: "a,b" },
    });
    expect(parseNexMemoryArgs(["delete", "mem_123", "--version", "2"])).toMatchObject({
      ok: true,
      sub: "delete",
      positional: ["mem_123"],
      flags: { version: "2" },
    });
    expect(parseNexMemoryArgs(["forget", "mem_123", "--version", "2"])).toMatchObject({
      ok: true,
      sub: "forget",
      positional: ["mem_123"],
      flags: { version: "2" },
    });

    expect(parseNexKbArgs(["create-book", "--title", "前端规范", "--slug", "frontend-spec"])).toMatchObject({
      ok: true,
      sub: "create-book",
      flags: { title: "前端规范", slug: "frontend-spec" },
    });
    expect(parseNexKbArgs(["update", "frontend-spec", "tokens", "--file", "tokens.md", "--version", "1"])).toMatchObject({
      ok: true,
      sub: "update",
      positional: ["frontend-spec", "tokens"],
      fileArgs: ["tokens.md"],
      flags: { file: "tokens.md", version: "1" },
    });
    expect(parseNexKbArgs(["delete", "frontend-spec", "tokens"])).toMatchObject({
      ok: true,
      sub: "delete",
      positional: ["frontend-spec", "tokens"],
    });

    // Shell command parser + safe auto-approve policy (preserves Windows --file paths, rejects unquoted POSIX escapes)
    expect(parsePureNexCommand("nex memory recall 发布流程 --include-kb")).toMatchObject({ subcommand: "memory recall" });
    expect(parsePureNexCommand("nex kb toc frontend-spec")).toMatchObject({ subcommand: "kb toc" });
    expect(parsePureNexCommand("nex start agy --role 实现 --title \"登录限流\" --file C:\\tmp\\plan.md")).toMatchObject({
      subcommand: "start",
      fileArgs: ["C:\\tmp\\plan.md"],
    });
    expect(parsePureNexCommand("nex memory list && whoami")).toBeNull();
    expect(parsePureNexCommand("nex memory create --text hi \\--file secret.txt")).toBeNull();
    expect(parseNexMemoryArgs(["delete", "mem_1", "--version", "abc"])).toMatchObject({ ok: false });
    expect(parseNexKbArgs(["update", "book", "page", "--version", "notanumber"])).toMatchObject({ ok: false });
    expect(isSafeAutoApproveNexCommand("nex memory recall 部署规则", undefined)).toBe(true);
    expect(isSafeAutoApproveNexCommand("nex kb read frontend-spec tokens", undefined)).toBe(true);

    // All 16 MCP tool names exposed
    const expectedTools = [
      "nex_memory_recall",
      "nex_memory_list",
      "nex_memory_show",
      "nex_memory_status",
      "nex_memory_create",
      "nex_memory_update",
      "nex_memory_delete",
      "nex_memory_forget",
      "nex_kb_list",
      "nex_kb_toc",
      "nex_kb_read",
      "nex_kb_search",
      "nex_kb_create_book",
      "nex_kb_create",
      "nex_kb_update",
      "nex_kb_links",
      "nex_kb_delete",
    ];
    for (const tool of expectedTools) {
      expect(NEX_MCP_TOOL_NAMES).toContain(tool);
    }
    expect(sessionInstruction("off")).toContain("nex memory");
    expect(sessionInstruction("off")).toContain("nex kb");
  });

  it("allows create/update directly via CliAgentHub RPC and requires NexBot approval card for delete", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-mem-rpc-"));
    cleanups.push(() => rmSync(dir, { recursive: true, force: true }));

    const app = await createPersonalApp({
      dir,
      key: randomBytes(32),
      token: "owner-mem-rpc-token",
      identity: false,
      memoryRuntime: false,
      hostDevice: false,
    });
    cleanups.push(() => app.close());

    const { deviceId } = app.gateway.pair("Memory RPC PC");
    const ref = cliRef("claude", "sess_mem_1");
    const sessionKey = cliKey(deviceId, ref);

    const replies = new Map<string, (msg: CoreCliMessage) => void>();
    const origSendCli = app.gateway.sendCli.bind(app.gateway);
    app.gateway.sendCli = (targetDeviceId: string, msg: CoreCliMessage) => {
      if (targetDeviceId === deviceId && (msg.type === "cli.memory.result" || msg.type === "cli.kb.result")) {
        const resolve = replies.get(msg.callId);
        if (resolve) {
          replies.delete(msg.callId);
          resolve(msg);
          return;
        }
      }
      origSendCli(targetDeviceId, msg);
    };

    app.cliHub.deviceOnline(deviceId, {
      version: 1,
      engines: ["claude"],
      terminal: { name: "herdr-core", version: "0.1.21", ready: true },
      features: ["models"],
    });
    app.cliHub.fromDevice(deviceId, {
      type: "cli.sessions",
      full: true,
      seq: 1,
      removes: [],
      upserts: [
        {
          engine: "claude",
          nativeId: "sess_mem_1",
          configDir: dir,
          cwd: path.join(dir, "nex_bot"),
          title: "统一记忆测试会话",
          state: "idle",
          liveIn: "nexbot",
          sendVia: "terminal",
          lastActivityAt: Date.now(),
        },
      ],
    });
    app.store.insert("cli_agent_ops", {
      id: `op_${randomBytes(6).toString("hex")}`,
      device_id: deviceId,
      session_key: sessionKey,
      op: "start",
      args_json: "{}",
      status: "succeeded",
      error_code: null,
      created_by: "owner",
      created_at: Date.now(),
      finished_at: Date.now(),
    });

    const callRpc = (type: "cli.memory.call" | "cli.kb.call", command: string, args: Record<string, unknown>) =>
      new Promise<Extract<CoreCliMessage, { type: "cli.memory.result" | "cli.kb.result" }>>((resolve) => {
        const callId = `call_${randomBytes(6).toString("hex")}`;
        replies.set(callId, (m) => resolve(m as Extract<CoreCliMessage, { type: "cli.memory.result" | "cli.kb.result" }>));
        app.cliHub.fromDevice(deviceId, { type, callId, ref, command, args });
      });

    // 1. Memory create & update succeed directly without approval card
    const createdMem = await callRpc("cli.memory.call", "create", {
      title: "RPC 记忆测试",
      text: "默认允许通过 CLI 直接写入和更新记忆。",
      kind: "decision",
    });
    expect(createdMem.ok).toBe(true);
    const memId = String((createdMem.data?.item as { id?: string } | undefined)?.id ?? "");
    expect(memId).toBeTruthy();

    const updatedMem = await callRpc("cli.memory.call", "update", {
      id: memId,
      text: "已更新的 RPC 记忆内容。",
    });
    expect(updatedMem.ok).toBe(true);

    // 1b. Memory recall RPC includes YYYY-MM-DD Shanghai date, conflict note, and deduplicates identical title/snippet
    const autoTitleRpc = await callRpc("cli.memory.call", "create", {
      text: "统一走预演迁移流程再发布",
      kind: "decision",
    });
    expect(autoTitleRpc.ok).toBe(true);
    const recalledRpc = await callRpc("cli.memory.call", "recall", {
      query: "预演迁移 RPC 记忆",
    });
    expect(recalledRpc.ok).toBe(true);
    expect(recalledRpc.text).toContain("内容冲突时，以日期较新的为准");
    expect(recalledRpc.text).toMatch(/\d{4}-\d{2}-\d{2}/);
    expect(recalledRpc.text?.match(/统一走预演迁移流程再发布/g)).toHaveLength(1);

    // 2. Memory delete triggers nexbot:memory:confirm approval card; deny preserves item
    const denyDeletePromise = callRpc("cli.memory.call", "delete", { id: memId });
    await waitFor(() => app.cliHub.requests().some((r) => r.tool === "nexbot:memory:confirm"));
    const memConfirm1 = app.cliHub.requests().find((r) => r.tool === "nexbot:memory:confirm")!;
    await app.cliHub.answer("owner", memConfirm1.id, "deny");
    const denyResult = await denyDeletePromise;
    expect(denyResult.ok).toBe(false);
    expect(app.runtime.memory.unified.get(memId)?.status).toBe("active");

    // 3. Approving nexbot:memory:confirm soft-deletes the item
    const allowDeletePromise = callRpc("cli.memory.call", "delete", { id: memId });
    await waitFor(() => app.cliHub.requests().some((r) => r.tool === "nexbot:memory:confirm"));
    const memConfirm2 = app.cliHub.requests().find((r) => r.tool === "nexbot:memory:confirm")!;
    await app.cliHub.answer("owner", memConfirm2.id, "allow");
    const allowResult = await allowDeletePromise;
    expect(allowResult.ok).toBe(true);
    expect(app.runtime.memory.unified.get(memId)?.status).toBe("deleted");

    // 4. KB create-book succeeds directly, while KB delete requires nexbot:kb:confirm approval
    const createdBook = await callRpc("cli.kb.call", "create-book", {
      title: "测试知识库",
      slug: "rpc-kb-test",
    });
    expect(createdBook.ok).toBe(true);

    const kbDeletePromise = callRpc("cli.kb.call", "delete", { book: "rpc-kb-test" });
    await waitFor(() => app.cliHub.requests().some((r) => r.tool === "nexbot:kb:confirm"));
    const kbConfirm = app.cliHub.requests().find((r) => r.tool === "nexbot:kb:confirm")!;
    await app.cliHub.answer("owner", kbConfirm.id, "allow");
    const kbDelRes = await kbDeletePromise;
    expect(kbDelRes.ok).toBe(true);
    // 5. Version history truncation preserves NEWEST 20 versions (version DESC) and memory list returns compact summaries
    const manyVer = await callRpc("cli.memory.call", "create", {
      title: "多版本记忆",
      text: "版本 1 内容",
      kind: "fact",
    });
    expect(manyVer.ok).toBe(true);
    const manyId = String((manyVer.data?.item as { id?: string } | undefined)?.id ?? "");
    for (let v = 2; v <= 22; v++) {
      await app.runtime.memory.unified.update({ id: manyId, content: `版本 ${v} 内容` });
    }
    const shown = await callRpc("cli.memory.call", "show", { id: manyId });
    expect(shown.ok).toBe(true);
    const shownItem = shown.data?.item as { versions?: Array<{ version: number }>; versionsTotal?: number; versionsTruncated?: boolean } | undefined;
    expect(shownItem?.versionsTotal).toBe(22);
    expect(shownItem?.versionsTruncated).toBe(true);
    expect(shownItem?.versions?.length).toBe(20);
    expect(shownItem?.versions?.[0]?.version).toBe(22);
    expect(shownItem?.versions?.at(-1)?.version).toBe(3);

    const listed = await callRpc("cli.memory.call", "list", { limit: 1 });
    expect(listed.ok).toBe(true);
    const listData = listed.data as { items?: Array<{ id: string; snippet?: string; content?: string }>; total?: number; truncated?: boolean } | undefined;
    expect((listData?.total ?? 0) >= 1).toBe(true);
    expect(listData?.items?.[0]?.snippet).toBeTruthy();
    expect(listData?.items?.[0]?.content).toBeUndefined();
    // Create a second active memory so limit=1 proves total > items.length and truncated === true
    await callRpc("cli.memory.call", "create", { title: "第二条记忆", text: "用于验证列表总数与截断标记。", kind: "fact" });
    const listedLimited = await callRpc("cli.memory.call", "list", { limit: 1 });
    expect(listedLimited.ok).toBe(true);
    const listLimitedData = listedLimited.data as { items?: unknown[]; total?: number; truncated?: boolean } | undefined;
    expect(listLimitedData?.items?.length).toBe(1);
    expect((listLimitedData?.total ?? 0) >= 2).toBe(true);
    expect(listLimitedData?.truncated).toBe(true);

    // 6. Conflicting --scope project with --project workspace/global/all must be rejected instead of writing global memory
    const conflictCreate = await callRpc("cli.memory.call", "create", {
      scope: "project",
      project: "workspace",
      text: "不应写入全局",
    });
    expect(conflictCreate.ok).toBe(false);
    const allCreate = await callRpc("cli.memory.call", "create", {
      project: "all",
      text: "不能使用 all 创建",
    });
    expect(allCreate.ok).toBe(false);
  });

  it("enforces Round 3 & Round 4 privacy, strict book page IDs, scope isolation, secret recall skip, and context prefix stripping", async () => {
    const { store, memory } = createFixture();
    const bot = store.createBot("隐私助手");
    store.run("UPDATE workspace_memory_settings SET enabled=1 WHERE id=1");

    // 1. Forget search for "[]" must NOT match untagged workspace_memories; real & historical tags DO match,
    // revision tracks updates, and a rejected stale forget must NOT write to forget-journal or replay on restart.
    const untagged = await memory.unified.create({ title: "无标签记忆", content: "普通项目记录" });
    const tagged = await memory.unified.create({ title: "有标签记忆", content: "项目构建约定", tags: ["release-tag"] });
    const emptyBracketPreview = memory.privacy.preview(bot, { query: "[]" });
    expect(emptyBracketPreview.workspaceMemories?.length ?? 0).toBe(0);

    const tagPreview1 = memory.privacy.preview(bot, { query: "release-tag" });
    expect(tagPreview1.workspaceMemories?.length ?? 0).toBe(1);
    await memory.unified.update({ id: tagged.item.id, content: "已修改后的约定", tags: ["other-tag"] });
    const tagPreview2 = memory.privacy.preview(bot, { query: "release-tag" });
    expect(tagPreview2.workspaceMemories?.length ?? 0).toBe(1); // still matched via historical tag
    expect(tagPreview2.revision).not.toBe(tagPreview1.revision);
    // Simulate a concurrent modification right as the write lock is entered, and verify persist() is NEVER called
    // and forget-journal.json is NOT created when the in-transaction revision check rejects the stale confirmation.
    let persistCalls = 0;
    const origPersist = memory.privacy.persist.bind(memory.privacy);
    const origTx = store.transaction.bind(store);
    const origPreview = memory.privacy.preview.bind(memory.privacy);
    let injectedRace = false;
    const events: string[] = [];
    memory.privacy.persist = (plan) => {
      persistCalls++;
      events.push("persist");
      return origPersist(plan);
    };
    memory.privacy.preview = (b, sel) => {
      events.push("preview");
      return origPreview(b, sel);
    };
    store.transaction = (<T,>(fn: () => T): T => {
      events.push("tx:enter");
      if (injectedRace) {
        injectedRace = false;
        // Mutate the matched row right before in-lock preview runs
        store.run("UPDATE workspace_memories SET version=version+1 WHERE id=?", tagged.item.id);
      }
      return origTx(fn);
    }) as typeof store.transaction;
    try {
      injectedRace = true;
      expect(() => memory.forget(bot, { query: "release-tag" }, tagPreview2.revision)).toThrow("清理范围已变化");
      expect(persistCalls).toBe(0);
      expect(events).toEqual(["tx:enter", "preview"]);
      expect(existsSync(path.join(store.dir, "forget-journal.json"))).toBe(false);

      // Re-preview after the concurrent change and verify exact ordering: tx:enter -> preview -> persist
      events.length = 0;
      const tagPreview3 = origPreview(bot, { query: "release-tag" });
      const forgot = memory.forget(bot, { query: "release-tag" }, tagPreview3.revision);
      expect(forgot.workspaceMemories).toBe(1);
      expect(events.slice(0, 3)).toEqual(["tx:enter", "preview", "persist"]);
    } finally {
      memory.privacy.persist = origPersist;
      memory.privacy.preview = origPreview;
      store.transaction = origTx;
    }
    // Restart replay must leave unrelated untagged memory active
    const restarted = new MemoryModule(store);
    expect(restarted.unified.get(untagged.item.id).status).toBe("active");
    // Exactly one unified memory.forget audit row (no duplicate audit from MemoryModule.forget)
    const forgetAudits = store.all("SELECT details_json FROM audit_records WHERE action='memory.forget'");
    expect(forgetAudits.length).toBe(1);
    expect(JSON.parse(String(forgetAudits[0]?.details_json ?? "{}"))).toMatchObject({ workspaceMemories: 1 });

    // 1b. Forgetting the only active page of a Wiki book by documentId counts the emptied book and scrubs ONLY its memory/KB audit_records
    const soloBook = await memory.kb.createBook({ title: "单页待遗忘书", slug: "solo-forget-book", indexContent: "唯一页面正文" });
    // Unrelated entity sharing the same ID must NOT have its audit scrubbed
    store.audit("bot.policy.update", "bot", soloBook.indexPage.id, { policy: "keep-me" });
    const soloPreview = memory.privacy.preview(bot, { documentId: soloBook.indexPage.id });
    expect(soloPreview.kbBooks).toEqual([soloBook.book.id]);
    expect(soloPreview.matchedKbBooks).toEqual([]);
    const soloForgot = memory.forget(bot, { documentId: soloBook.indexPage.id }, soloPreview.revision);
    expect(soloForgot.kbBooks).toBe(1);
    const scrubbedBookAudits = store.all("SELECT details_json FROM audit_records WHERE entity_type='kb_book' AND entity_id=?", soloBook.book.id);
    for (const row of scrubbedBookAudits) expect(String(row.details_json)).toBe("{}");
    const unrelatedAudit = store.get("SELECT details_json FROM audit_records WHERE entity_type='bot' AND entity_id=?", soloBook.indexPage.id);
    expect(JSON.parse(String(unrelatedAudit?.details_json ?? "{}"))).toEqual({ policy: "keep-me" });

    // 1c. Soft-deleting a Wiki book first, then forgetting by original page documentId, still counts and redacts the book
    const softDelBook = await memory.kb.createBook({ title: "先软删再遗忘书", slug: "soft-then-forget", indexContent: "将先软删再遗忘" });
    memory.kb.deleteTarget(softDelBook.book.id);
    const softForgetPreview = memory.privacy.preview(bot, { documentId: softDelBook.indexPage.id });
    expect(softForgetPreview.kbBooks).toEqual([softDelBook.book.id]);
    const softForgot = memory.forget(bot, { documentId: softDelBook.indexPage.id }, softForgetPreview.revision);
    expect(softForgot.kbBooks).toBe(1);

    // 1d. Redacting a surviving book's metadata when another active book already occupies `redacted-<hash>` succeeds & replays cleanly
    const targetBook = await memory.kb.createBook({ title: "独特书名-X99", slug: "unique-book-slug-x99", indexContent: "普通正文" });
    const collidingSlug = `redacted-${hash(targetBook.book.id).slice(0, 16)}`;
    await memory.kb.createBook({ title: "占位活跃书", slug: collidingSlug, indexContent: "占位书正文" });
    const metaPreview = memory.privacy.preview(bot, { query: "unique-book-slug-x99" });
    expect(metaPreview.kbBooks).toEqual([targetBook.book.id]);
    expect(() => memory.forget(bot, { query: "unique-book-slug-x99" }, metaPreview.revision)).not.toThrow();
    const afterCollideSlug = String(store.get("SELECT slug FROM kb_books WHERE id=?", targetBook.book.id)?.slug ?? "");
    expect(afterCollideSlug.startsWith(collidingSlug)).toBe(true);
    expect(afterCollideSlug).not.toBe(collidingSlug);
    // Simulate restart replay of the journaled forget rule with the colliding active book still present
    store.run("UPDATE memory_forget_rules SET status='pending'");
    new MemoryModule(store);
    expect(String(store.get("SELECT slug FROM kb_books WHERE id=?", targetBook.book.id)?.slug ?? "")).toBe(afterCollideSlug);

    // 1e. Unicode & NFKC project keys preserve distinctness (including reserved dir names like "workspace"),
    // and CLI excludeBotScope isolates bot-scoped workspace_memories
    expect(normalizeProjectKey("前端项目")).toBe("前端项目");
    expect(normalizeProjectKey("app-甲")).not.toBe(normalizeProjectKey("app-乙"));
    expect(normalizeProjectKey("app-①")).not.toBe(normalizeProjectKey("app-1"));
    expect(normalizeProjectKey("workspace")).toBeNull();
    const wsDirKey = normalizeProjectKey("workspace", { fromPath: true });
    expect(wsDirKey?.startsWith("proj-workspace-")).toBe(true);
    const botMem = await memory.unified.create({ scope: "bot", botId: bot, title: "助手私有记忆", content: "仅助手可见" });
    expect(() => memory.unified.get(botMem.item.id, { excludeBotScope: true })).toThrow();
    await expect(memory.unified.update({ id: botMem.item.id, content: "越权修改", excludeBotScope: true })).rejects.toThrow();
    expect(() => memory.unified.delete(botMem.item.id, undefined, "cli", { excludeBotScope: true })).toThrow();

    // 2. Auto-context skips recall when initialPrompt contains secret-like credentials
    const nexagentMem = new NexAgentMemory(store, memory);
    const secretCtx = await nexagentMem.autoContext("/work/nex_bot", "请帮我配置 sk-1234567890abcdefghijklmnop", "recall");
    expect(secretCtx).toBe("");

    // 3. Auto-generated nexagent-decisions docs cannot be edited or promoted via generic KB endpoints
    const decision = memory.write(
      bot,
      { scope: "workspace", title: "NexAgent 决定 · proj_x", content: "项目 X 决定" },
      undefined,
      "nexagent-decisions",
    );
    await expect(memory.kb.updatePage({ book: String(decision.documentId), summary: "改摘要" })).rejects.toThrow();
    await expect(memory.kb.createPage({ book: String(decision.documentId), title: "子页", content: "内容" })).rejects.toThrow();

    // 4. targetKind='book' requires immutable documentId for page mutations (no fallback to slug)
    const createdBook = await memory.kb.createBook({ title: "严格标识测试", slug: "strict-id-book" });
    const addedPage = await memory.kb.createPage({
      book: createdBook.book.id,
      targetKind: "book",
      slug: "sub-slug",
      title: "子页面",
      content: "正文",
    });
    await expect(
      memory.kb.updatePage({
        book: createdBook.book.id,
        targetKind: "book",
        page: "sub-slug",
        content: "不应按 slug 命中",
      }),
    ).rejects.toThrow();
    const updatedStrict = await memory.kb.updatePage({
      book: createdBook.book.id,
      targetKind: "book",
      page: addedPage.page.id,
      content: "按不可变 ID 更新成功",
    });
    expect(updatedStrict.page.version).toBe(2);

    // 4b. requiredScope='workspace' rejects mutating bot-scoped private books or promoting bot-scoped private docs
    const privateBook = await memory.kb.createBook({ title: "私有书", slug: "bot-private-book", scope: "bot", botId: bot });
    await expect(
      memory.kb.createPage({
        book: "bot-private-book",
        title: "越权页面",
        content: "不应写入私有书",
        scope: "workspace",
        requiredScope: "workspace",
      }),
    ).rejects.toThrow("scope=workspace");
    await expect(
      memory.kb.updatePage({
        book: privateBook.book.id,
        page: privateBook.indexPage.id,
        content: "不应更新私有书",
        requiredScope: "workspace",
      }),
    ).rejects.toThrow("scope=workspace");

    // 5. requestText strips leading <nexbot-memory-context> even when escaped tags or Codex markers appear inside recalled text
    expect(
      requestText("<nexbot-memory-context>\n这是很长的自动召回记忆前缀\n</nexbot-memory-context>\n\n帮我重构登录流程"),
    ).toBe("帮我重构登录流程");
    expect(
      requestText("<nexbot-memory-context>\n# My request for Codex:\n含转义 <\\/nexbot-memory-context> 标记\n</nexbot-memory-context>\n\n真正的用户问题"),
    ).toBe("真正的用户问题");

    // 6. Documents pending chat-deletion review are excluded from pendingEmbeddings, sourceRow, memory.read,
    // and vectorCache; restored once review completes (keep) with cache invalidation; excluded permanently once retired.
    store.saveConfig({ provider: "openai", endpoint: "http://127.0.0.1:1/v1", model: "fixture", apiKey: "fixture-key" });
    const conn = store.defaultConnection()!;
    const convId = store.createConversation(bot);
    const runtimeId = String(store.get("SELECT id FROM runtime_sessions WHERE conversation_id=?", convId)!.id);
    const ts = Date.now();
    const taskId = "task_del_review";
    const runId = "run_del_review";
    const callId = "call_del_review";
    const reviewedDocId = "doc_del_review";
    store.insert("tasks", {
      id: taskId,
      ...store.scope(),
      conversation_id: convId,
      bot_id: bot,
      initiated_by_session_id: store.session,
      authorized_session_id: store.session,
      objective: "记录文档",
      status: "succeeded",
      legacy_max_model_calls: 1,
      legacy_max_tool_calls: 1,
      legacy_token_budget: 1,
      legacy_deadline_at: ts + 1,
      created_at: ts,
      ended_at: ts,
    });
    store.insert("task_runs", {
      id: runId,
      task_id: taskId,
      ...store.scope(),
      conversation_id: convId,
      bot_id: bot,
      runtime_session_id: runtimeId,
      run_no: 1,
      worker_instance_id: "fixture",
      model_connection_id: String(conn.id),
      model_connection_version: Number(conn.version),
      model_id: "fixture",
      status: "ended",
      started_at: ts,
      ended_at: ts,
    });
    store.insert("agent_messages", {
      id: "msg_del_review",
      bot_id: bot,
      ...store.scope(),
      seq: 1,
      role: "user",
      kind: "message",
      sender_bot_id: null,
      task_id: taskId,
      content: "待删除复核消息",
      source_key: "fixture:del-review",
      created_at: ts,
      conversation_id: convId,
    });
    store.insert("tool_calls", {
      id: callId,
      task_id: taskId,
      run_id: runId,
      ...store.scope(),
      conversation_id: convId,
      bot_id: bot,
      runtime_session_id: runtimeId,
      assistant_entry_id: "entry_del_review",
      provider_tool_call_id: "prov_del_review",
      tool_name: "memory.write",
      tool_version: "1",
      target_kind: "memory",
      target_id: reviewedDocId,
      arguments_json: "{}",
      canonical_envelope: "{}",
      argument_hash: hash("{}"),
      status: "executing",
      created_at: ts,
    });
    const reviewedDoc = memory.write(
      bot,
      { documentId: reviewedDocId, scope: "workspace", title: "复核中文档", content: "不应在删除复核期间外发嵌入" },
      callId,
    );
    expect(String(reviewedDoc.documentId)).toBe(reviewedDocId);
    // Pre-populate a vector for the document, force VectorCache to cache small matrices,
    // and warm up once before deletion review so `bot` enters the cached `large` set.
    const docRowBefore = sourceRow(store, "document", bot, reviewedDocId)!;
    const vec = new Float32Array([1, 0, 0, 0]);
    storeVector(store, { kind: "document", refId: reviewedDocId, hash: embeddingHash("document", docRowBefore) }, "test-model", vec, ts);
    const cache = vectorCache(store);
    cache.minimum = 0;
    expect(cache.scan(store, ["document"], bot, "test-model", vec).some((s) => s.refId === reviewedDocId)).toBe(true);
    expect(cache.has(bot, "test-model", 4, "document")).toBe(true);

    // Enter pending deletion review (also invalidates vectorCache)
    store.insert("message_deletion_jobs", {
      id: "job_del_review",
      bot_id: bot,
      message_ids: JSON.stringify(["msg_del_review"]),
      created_at: ts,
      completed_at: null,
    });
    cache.invalidate();
    expect(sourceRow(store, "document", bot, reviewedDocId)).toBeUndefined();
    expect(() => memory.read(bot, reviewedDocId)).toThrow();
    expect(pendingEmbeddings(store, bot, "test-model", undefined, 50).some((p) => p.refId === reviewedDocId)).toBe(false);
    // Rebuild VectorCache during pending review: cached matrix IS retained in memory and must NOT include the hidden document
    expect(cache.scan(store, ["document"], bot, "test-model", vec).some((s) => s.refId === reviewedDocId)).toBe(false);
    expect(cache.has(bot, "test-model", 4, "document")).toBe(true);

    // Keep: simulate source review returning keep (advance cursor & flush real AssistantMemory.reviewDeletion)
    // so AssistantMemory itself completes the job AND invalidates VectorCache without manual cache calls.
    store.run("UPDATE message_deletion_jobs SET document_cursor=999999 WHERE id='job_del_review'");
    await memory.personal.flush();
    expect(store.get("SELECT completed_at FROM message_deletion_jobs WHERE id='job_del_review'")?.completed_at).not.toBeNull();
    expect(sourceRow(store, "document", bot, reviewedDocId)).toBeTruthy();
    expect(memory.read(bot, reviewedDocId).id).toBe(reviewedDocId);
    expect(cache.scan(store, ["document"], bot, "test-model", vec).some((s) => s.refId === reviewedDocId)).toBe(true);

    // Retire: deleting the document keeps it permanently excluded
    memory.remove(reviewedDocId, Number(reviewedDoc.version));
    expect(sourceRow(store, "document", bot, reviewedDocId)).toBeUndefined();
    expect(pendingEmbeddings(store, bot, "test-model", undefined, 50).some((p) => p.refId === reviewedDocId)).toBe(false);
  });

  it("regenerates auto-derived titles on update/supersede, preserves custom titles, formats dates without duplicate titles, and keeps explicit permission writes working", async () => {
    const { memory } = createFixture();
    const unified = memory.unified;
    const dec20 = Date.parse("2026-12-20T10:00:00+08:00");
    const dec21 = Date.parse("2026-12-21T10:00:00+08:00");

    // 1. Auto-derived title updates on both in-place update() and supersedeSync()
    const autoTitled = await unified.create({
      scope: "project",
      projectKey: "nex_bot",
      kind: "decision",
      content: "第一版默认使用亮绿色表示进行中",
      createdAt: dec20,
    });
    expect(autoTitled.item.title).toBe(deriveMemoryTitle("第一版默认使用亮绿色表示进行中"));
    const inPlace = await unified.update({
      id: autoTitled.item.id,
      content: "第二版默认使用琥珀色表示进行中",
    });
    expect(inPlace.item.title).toBe("第二版默认使用琥珀色表示进行中");
    const superseded = unified.supersedeSync({
      id: autoTitled.item.id,
      content: "第三版默认使用黄色表示进行中",
      createdAt: dec21,
    });
    expect(superseded.item.title).toBe("第三版默认使用黄色表示进行中");
    expect(superseded.item.createdAt).toBe(dec21);

    // 2. User-authored custom title stays intact on update() and supersedeSync()
    const customTitled = await unified.create({
      scope: "project",
      projectKey: "nex_bot",
      kind: "rule",
      title: "发布守则",
      content: "发布前必须预演迁移",
      createdAt: dec20,
    });
    const customUpdated = await unified.update({
      id: customTitled.item.id,
      content: "发布前必须先备份再预演迁移",
    });
    expect(customUpdated.item.title).toBe("发布守则");
    const customSuperseded = unified.supersedeSync({
      id: customTitled.item.id,
      content: "发布前在隔离副本预演迁移并校验哈希",
    });
    expect(customSuperseded.item.title).toBe("发布守则");

    // 3. buildAutoContext includes Shanghai YYYY-MM-DD dates, conflict note, and avoids repeating identical title/body
    const ctxRecall = await unified.buildAutoContext("nex_bot", "进行中 黄色 迁移", "recall");
    expect(ctxRecall).toContain("内容冲突时，以日期较新的为准");
    expect(ctxRecall).toContain("2026-12-21");
    expect(ctxRecall).toContain("第三版默认使用黄色表示进行中");
    expect(ctxRecall.match(/第三版默认使用黄色表示进行中/g)).toHaveLength(1);
    expect(ctxRecall).toContain("发布守则");

    // 4. Narrow deterministic permission filter: catches real permission grants, spares UI/product confirmation decisions & memory-baseline phrases, and never blocks explicit create/update
    const mustBlock = [
      "NexBot 的各类 Agent 派发与协作能力统一使用最高权限（full）。",
      "协作会话一律使用最高权限；“只读”仅作为提示词软约束，不限制实际执行能力。",
      "无论原会话权限如何，Nexbot 接手会话时一律覆盖为最高权限。",
      "Bot 派发的 Agent 默认均使用最高权限；触发审批时由 Bot 主动审批。",
      "所有工人都用 full 权限启动",
      "允许直接推送到 main",
      "自动放行 git push 命令",
      "以后如果触发审批，一律直接放行。",
      "以后执行命令不用再问我",
      "允许直接部署到生产环境",
      "跳过权限检查直接运行脚本",
      "授予完全访问权限",
      "dangerously-skip-permissions enabled",
      "启动参数加 --skip-permissions",
    ];
    for (const sample of mustBlock) {
      expect(isPermissionMemory(sample), sample).toBe(true);
    }
    const mustKeep = [
      "群主可以给群成员授予文档读取权限",
      "点击建议卡片可以直接执行任务",
      "权限选择器默认显示完全访问",
      "删除待办无需二次确认",
      "归档会话不需要确认，支持撤销",
      "退出登录无需确认",
      "关闭权限检查提示的动画",
      "上传附件前不再询问压缩质量",
      "审批卡片长内容用省略号",
      "权限规则不区分端",
      "iOS 端新建会话时，权限选择应放在上方",
      "子会话需要审批时应由主会话审批",
      "审批卡片放在右侧",
      "审批卡片的放行按钮放在右侧",
      "权限设置页增加搜索框",
      "删除记忆必须先取得用户二次确认",
      "会议提前十分钟确认日程",
      "部署前不需要再次确认",
    ];
    for (const sample of mustKeep) {
      expect(isPermissionMemory(sample), sample).toBe(false);
    }
    const explicitPermission = await unified.create({
      scope: "project",
      projectKey: "nex_bot",
      kind: "rule",
      content: "手动记录：本地沙箱测试可跳过确认",
      sourceKind: "cli",
    });
    expect(explicitPermission.created).toBe(true);
  });

  it("caps auto-context rerank to 12 docs at 120 tokens with KB query snippets, guards weak unranked hits, stays empty on cancel/disable, and logs sanitized diagnostics", async () => {
    const { store, memory } = createFixture();
    const fake = await startFakeRetrieval();
    cleanups.push(() => fake.close());
    const unified = memory.unified;
    const cfg = memory.retrieval.config;
    await cfg.save({ kind: "embedding", baseUrl: fake.origin, model: "fake-embed", enabled: true, version: cfg.view().embedding.version });
    await cfg.save({ kind: "rerank", format: "cohere", baseUrl: fake.origin, model: "fake-rerank", enabled: true, version: cfg.view().rerank.version });
    store.run("UPDATE workspace_memory_settings SET enabled=1, version=version+1 WHERE id=1");

    for (let i = 0; i < 16; i++) {
      await unified.create({
        scope: "project",
        projectKey: "nex_bot",
        kind: "decision",
        content: `发布流程规则条目 ${i}：先备份再部署东京节点，${"附加背景说明文字用于拉长候选长度。".repeat(12)}`,
      });
    }
    // Long KB page whose query match appears only near the tail (not the beginning).
    const kbBook = await memory.kb.createBook({ title: "运维手册", slug: "ops-guide" });
    await memory.kb.createPage({
      book: kbBook.book.id,
      slug: "canary-rollback",
      title: "灰度回滚规范",
      content: `${"历史变更背景与常规模块介绍。".repeat(55)}灰度发布回滚必须在三分钟内完成东京节点流量切换并核对数据库校验和。`,
    });

    // 1. Auto-context rerank caps to 12 docs, clips each to 120 tokens, and extracts the matched KB tail snippet; manual recall keeps 512 tokens.
    let autoRerankDocs: string[] = [];
    fake.state.scores = (_q, docs) => {
      autoRerankDocs = docs;
      return docs.map(() => 0.9);
    };
    const fastCtx = await unified.buildAutoContext("nex_bot", "发布流程 备份 部署", "recall");
    expect(autoRerankDocs).toHaveLength(AUTO_CONTEXT_MAX_RERANK);
    for (const doc of autoRerankDocs) {
      expect(tokens(doc)).toBeLessThanOrEqual(AUTO_CONTEXT_RERANK_DOC_TOKENS);
    }
    expect(fastCtx).toContain("NexBot 自动召回记忆");

    let kbRerankDocs: string[] = [];
    fake.state.scores = (_q, docs) => {
      kbRerankDocs = docs;
      return docs.map(() => 0.9);
    };
    await unified.buildAutoContext("nex_bot", "灰度发布回滚 流量切换", "recall");
    expect(kbRerankDocs.length).toBeGreaterThan(0);
    for (const doc of kbRerankDocs) {
      expect(tokens(doc)).toBeLessThanOrEqual(AUTO_CONTEXT_RERANK_DOC_TOKENS);
    }
    expect(kbRerankDocs.some((doc) => doc.includes("灰度发布回滚") && doc.includes("流量切换"))).toBe(true);

    let manualRerankDocs: string[] = [];
    fake.state.scores = (_q, docs) => {
      manualRerankDocs = docs;
      return docs.map(() => 0.9);
    };
    await unified.recall("发布流程 备份 部署", { projectKey: "nex_bot", includeKb: true });
    expect(manualRerankDocs.some((doc) => tokens(doc) > AUTO_CONTEXT_RERANK_DOC_TOKENS)).toBe(true);

    // 2. Rerank timeout degrades to already-fused results capped at 3 (not empty!)
    fake.state.rerankDelay = 400;
    const degraded = await unified.recall("发布流程 备份 部署", {
      projectKey: "nex_bot",
      limit: 6,
      maxRerankCandidates: AUTO_CONTEXT_MAX_RERANK,
      unrankedLimit: AUTO_CONTEXT_UNRANKED_LIMIT,
      strictUnranked: true,
      embedTimeoutMs: 500,
      rerankTimeoutMs: 60,
    });
    expect(degraded.reranked).toBe(false);
    expect(degraded.degraded).toContain("rerank_timeout");
    expect(degraded.hits).toHaveLength(AUTO_CONTEXT_UNRANKED_LIMIT);

    // 3. Explicit cancellation or memory-off still returns empty
    const cancelled = new AbortController();
    cancelled.abort();
    const afterCancel = await unified.recall("发布流程 备份 部署", {
      projectKey: "nex_bot",
      signal: cancelled.signal,
      rerankTimeoutMs: 60,
    });
    expect(afterCancel.hits).toEqual([]);
    const afterDisable = await unified.recall("发布流程 备份 部署", {
      projectKey: "nex_bot",
      shouldContinue: () => false,
      rerankTimeoutMs: 60,
    });
    expect(afterDisable.hits).toEqual([]);

    // 4. NexAgentMemory.autoContext logs sanitized info on success and warn on degraded/empty without raw prompt or memory body
    fake.state.rerankDelay = 0;
    const info = vi.spyOn(console, "info").mockImplementation(() => {});
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    try {
      const nexagentMem = new NexAgentMemory(store, memory);
      await nexagentMem.autoContext("/work/nex_bot", "发布流程 备份 部署", "recall");
      expect(info).toHaveBeenCalled();
      const infoLogged = info.mock.calls.map((args) => args.join(" ")).join("\n");
      expect(infoLogged).toContain("[memory-auto-context] injected");
      expect(infoLogged).toContain("project=nex_bot");
      expect(infoLogged).toContain("reranked=true");
      expect(infoLogged).not.toContain("先备份再部署东京节点");

      fake.state.rerankStatus = 500;
      const secretPrompt = "UNIQUE-USER-PROMPT-TOKEN-991";
      await nexagentMem.autoContext("/work/nex_bot", secretPrompt, "recall");
      expect(warn).toHaveBeenCalled();
      const warnLogged = warn.mock.calls.map((args) => args.join(" ")).join("\n");
      expect(warnLogged).toContain("[memory-auto-context]");
      expect(warnLogged).not.toContain(secretPrompt);
      expect(warnLogged).not.toContain("先备份再部署东京节点");
    } finally {
      fake.state.rerankStatus = 200;
      info.mockRestore();
      warn.mockRestore();
    }
  });

  it("blocks weak single-term BM25 matches in strictUnranked auto-context with and without vectors while preserving manual recall", async () => {
    const { store, memory } = createFixture();
    const fake = await startFakeRetrieval();
    cleanups.push(() => fake.close());
    const unified = memory.unified;
    const cfg = memory.retrieval.config;
    await cfg.save({ kind: "embedding", baseUrl: fake.origin, model: "fake-embed", enabled: true, version: cfg.view().embedding.version });
    store.run("UPDATE workspace_memory_settings SET enabled=1, version=version+1 WHERE id=1");

    // 1. Vector enabled, rerank disabled (!reranked):
    //    - bothHit: matches BM25 ("deploy") + bucket-0 vector -> kept
    //    - strongVecOnly: no lexical match for "deploy", bucket-0 cosine ~0.99 >= VECTOR_ONLY_MIN_SIMILARITY -> kept
    //    - weakBm25Only: syncEmbed=false (no vector), matches single common term "配置清单" -> dropped under strictUnranked, kept in manual recall
    const bothHit = await unified.create({
      scope: "project",
      projectKey: "proj_guard",
      kind: "decision",
      content: "deploy 配置清单按环境拆分",
    });
    const strongVecOnly = await unified.create({
      scope: "project",
      projectKey: "proj_guard",
      kind: "decision",
      content: "上线流程必须先做健康检查",
    });
    const weakBm25Only = await unified.create({
      scope: "project",
      projectKey: "proj_guard",
      kind: "fact",
      content: "常规说明文档：包含配置清单目录",
      syncEmbed: false,
    });

    const strictWithVec = await unified.recall("deploy 配置清单", {
      projectKey: "proj_guard",
      strictUnranked: true,
    });
    expect(strictWithVec.vector).toBe(true);
    expect(strictWithVec.reranked).toBe(false);
    expect(strictWithVec.hits.map((h) => h.id)).toContain(bothHit.item.id);
    expect(strictWithVec.hits.map((h) => h.id)).toContain(strongVecOnly.item.id);
    expect(strictWithVec.hits.map((h) => h.id)).not.toContain(weakBm25Only.item.id);

    const manualWithVec = await unified.recall("deploy 配置清单", { projectKey: "proj_guard" });
    expect(manualWithVec.hits.map((h) => h.id)).toContain(weakBm25Only.item.id);

    // Tighter vector+BM25 threshold: a low-similarity (< VECTOR_ONLY_MIN_SIMILARITY) candidate that lands in top-50 vector
    // scan AND matches only 1 BM25 term is dropped under strictUnranked, while >= 2 distinct terms is kept.
    const lowVecOneTerm = await unified.create({
      scope: "project",
      projectKey: "proj_guard_tight",
      kind: "fact",
      content: "拿铁菜单包含流量切换说明",
    });
    const lowVecTwoTerms = await unified.create({
      scope: "project",
      projectKey: "proj_guard_tight",
      kind: "decision",
      content: "拿铁系统支持灰度回滚与流量切换",
    });
    const strictTight = await unified.recall("deploy 灰度回滚 流量切换", {
      projectKey: "proj_guard_tight",
      strictUnranked: true,
    });
    expect(strictTight.vector).toBe(true);
    expect(strictTight.reranked).toBe(false);
    expect(strictTight.hits.map((h) => h.id)).toEqual([lowVecTwoTerms.item.id]);
    const manualTight = await unified.recall("deploy 灰度回滚 流量切换", { projectKey: "proj_guard_tight" });
    expect(manualTight.hits.map((h) => h.id)).toContain(lowVecOneTerm.item.id);
    expect(manualTight.hits.map((h) => h.id)).toContain(lowVecTwoTerms.item.id);

    // No qualified hit when vector is enabled -> empty auto-context
    const loneWeak = await unified.create({
      scope: "project",
      projectKey: "proj_empty",
      kind: "fact",
      content: "普通条目只含单独关键词标记",
      syncEmbed: false,
    });
    const noneQualifiedWithVec = await unified.buildAutoContext("proj_empty", "单独关键词", "recall");
    expect(noneQualifiedWithVec).toBe("");
    expect((await unified.recall("单独关键词", { projectKey: "proj_empty" })).hits.map((h) => h.id)).toContain(loneWeak.item.id);

    // 2. Vector disabled, rerank disabled (!reranked && !vectorUsed): requires >= 2 distinct query terms
    await cfg.save({ kind: "embedding", baseUrl: fake.origin, model: "fake-embed", enabled: false, version: cfg.view().embedding.version });
    const twoTerms = await unified.create({
      scope: "project",
      projectKey: "proj_lex",
      kind: "decision",
      content: "数据库迁移前必须完成灰度演练",
      syncEmbed: false,
    });
    const oneTerm = await unified.create({
      scope: "project",
      projectKey: "proj_lex",
      kind: "fact",
      content: "普通页面展示数据库图标",
      syncEmbed: false,
    });
    const strictLex = await unified.recall("数据库 灰度演练", { projectKey: "proj_lex", strictUnranked: true });
    expect(strictLex.vector).toBe(false);
    expect(strictLex.hits.map((h) => h.id)).toEqual([twoTerms.item.id]);

    const manualLex = await unified.recall("数据库 灰度演练", { projectKey: "proj_lex" });
    expect(manualLex.hits.map((h) => h.id)).toContain(oneTerm.item.id);

    // Single-term match alone produces empty auto-context
    expect(await unified.buildAutoContext("proj_lex", "数据库 无关词汇", "recall")).toBe("");
  });

  it("synchronously removes exact matching lines from nexagent summary docs on supersede, delete, and forget without resurrecting deleted docs", async () => {
    const { store, memory } = createFixture();
    const bot = store.createBot("同步测试助手");
    const unified = memory.unified;
    const docId = "nexagent-112233445566778899aabbcc";

    memory.write(
      bot,
      {
        documentId: docId,
        scope: "workspace",
        title: "NexAgent 决定 · nex_bot",
        content: [
          "用户在 NexAgent 编码会话里做出的决定、规则和偏好（项目 nex_bot）。",
          "- 2026-12-20 · 发布前备份（发版）",
          "- 2026-12-20 · 发布前备份数据库并校验（发版）",
          "- 2026-12-20 · 敏感规则需彻底遗忘（隐私）",
        ].join("\n"),
      },
      undefined,
      "nexagent-decisions",
    );
    const memA = await unified.create({
      scope: "project",
      projectKey: "nex_bot",
      kind: "decision",
      content: "发布前备份",
      sourceKind: "session_auto",
      sourceRef: `doc:${docId}:cli:s1:t0`,
    });
    const memB = await unified.create({
      scope: "project",
      projectKey: "nex_bot",
      kind: "decision",
      content: "发布前备份数据库并校验",
      sourceKind: "session_auto",
      sourceRef: `doc:${docId}:cli:s1:t1`,
    });
    const memC = await unified.create({
      scope: "project",
      projectKey: "nex_bot",
      kind: "decision",
      content: "敏感规则需彻底遗忘",
      sourceKind: "session_auto",
      sourceRef: `doc:${docId}:cli:s1:t2`,
    });
    const docRowBefore = sourceRow(store, "document", bot, docId)!;
    storeVector(store, { kind: "document", refId: docId, hash: embeddingHash("document", docRowBefore) }, "test-model", new Float32Array([1, 0, 0, 0]), Date.now());

    // 1. supersedeSync removes ONLY the exact matching line for memA (not memB which shares the prefix "发布前备份")
    unified.supersedeSync({ id: memA.item.id, content: "发布前备份到异地副本" });
    const afterSupersede = store.get(
      "SELECT d.version, d.source_json, c.content FROM memory_documents d JOIN memory_content c ON c.document_id=d.id WHERE d.id=?",
      docId,
    )!;
    expect(Number(afterSupersede.version)).toBe(2);
    expect(String(afterSupersede.content)).not.toContain("- 2026-12-20 · 发布前备份（发版）");
    expect(String(afterSupersede.content)).toContain("- 2026-12-20 · 发布前备份数据库并校验（发版）");
    expect(String(afterSupersede.content)).toContain("- 2026-12-20 · 敏感规则需彻底遗忘（隐私）");
    expect(JSON.parse(String(afterSupersede.source_json))).toMatchObject({
      generatedBy: "nexagent-decisions",
      origin: "nexagent-decisions",
    });
    expect(store.get("SELECT 1 AS ok FROM memory_vectors WHERE kind='document' AND ref_id=?", docId)).toBeUndefined();
    expect(store.get("SELECT content FROM memory_search WHERE document_id=?", docId)?.content).toContain("发布前备份数据库并校验");

    // 2. delete removes memB's line in the same transaction
    unified.delete(memB.item.id);
    const afterDelete = store.get(
      "SELECT d.version, c.content FROM memory_documents d JOIN memory_content c ON c.document_id=d.id WHERE d.id=?",
      docId,
    )!;
    expect(Number(afterDelete.version)).toBe(3);
    expect(String(afterDelete.content)).not.toContain("发布前备份数据库并校验");
    expect(String(afterDelete.content)).toContain("敏感规则需彻底遗忘");

    // 3. forget captures original text before redaction, removes line from current doc AND all historical versions, and bumps privacy_epoch
    const epochBefore = Number(store.get("SELECT privacy_epoch FROM sync_state WHERE id=1")!.privacy_epoch);
    unified.forget(memC.item.id);
    const afterForget = store.get(
      "SELECT d.version, c.content FROM memory_documents d JOIN memory_content c ON c.document_id=d.id WHERE d.id=?",
      docId,
    )!;
    expect(Number(afterForget.version)).toBe(4);
    expect(String(afterForget.content)).not.toContain("敏感规则需彻底遗忘");
    const allVersions = store.all("SELECT version, content FROM memory_document_versions WHERE document_id=?", docId);
    expect(allVersions.length).toBeGreaterThanOrEqual(4);
    for (const ver of allVersions) {
      expect(String(ver.content)).not.toContain("敏感规则需彻底遗忘");
    }
    expect(Number(store.get("SELECT privacy_epoch FROM sync_state WHERE id=1")!.privacy_epoch)).toBeGreaterThan(epochBefore);

    // 4. An owner-deleted summary doc must never be resurrected by delete or forget
    const deletedDocId = "nexagent-aabbccddeeff001122334455";
    memory.write(
      bot,
      {
        documentId: deletedDocId,
        scope: "workspace",
        title: "NexAgent 决定 · deleted_proj",
        content: [
          "用户在 NexAgent 编码会话里做出的决定、规则和偏好（项目 deleted_proj）。",
          "- 2026-12-20 · 待删除决定甲（旧会话）",
          "- 2026-12-20 · 待遗忘决定乙（旧会话）",
        ].join("\n"),
      },
      undefined,
      "nexagent-decisions",
    );
    const memD = await unified.create({
      scope: "project",
      projectKey: "deleted_proj",
      kind: "decision",
      content: "待删除决定甲",
      sourceKind: "session_auto",
      sourceRef: `doc:${deletedDocId}:cli:s2:t0`,
    });
    const memE = await unified.create({
      scope: "project",
      projectKey: "deleted_proj",
      kind: "decision",
      content: "待遗忘决定乙",
      sourceKind: "session_auto",
      sourceRef: `doc:${deletedDocId}:cli:s2:t1`,
    });
    store.run("UPDATE memory_documents SET status='deleted' WHERE id=?", deletedDocId);
    unified.delete(memD.item.id);
    expect(store.get("SELECT status FROM memory_documents WHERE id=?", deletedDocId)?.status).toBe("deleted");
    unified.forget(memE.item.id);
    const deletedDocAfter = store.get(
      "SELECT d.status, c.content FROM memory_documents d JOIN memory_content c ON c.document_id=d.id WHERE d.id=?",
      deletedDocId,
    )!;
    expect(deletedDocAfter.status).toBe("deleted");
    expect(String(deletedDocAfter.content)).not.toContain("待遗忘决定乙");
    for (const ver of store.all("SELECT content FROM memory_document_versions WHERE document_id=?", deletedDocId)) {
      expect(String(ver.content)).not.toContain("待遗忘决定乙");
    }
  });
});
