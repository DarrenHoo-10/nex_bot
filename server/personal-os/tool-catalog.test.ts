import { afterEach, expect, it } from "vitest";
import { mkdtempSync, rmSync } from "node:fs";
import { randomBytes } from "node:crypto";
import os from "node:os";
import path from "node:path";
import { CoreStore } from "./store.ts";
import { actions, evaluateTool, policyTools } from "./policy.ts";
import { commonToolPrompt, missingToolArguments, searchTools, toolCatalog } from "./tool-catalog.ts";
import { brokerDeclaration, brokerParameters } from "./broker-tool.ts";
import { todoStatus } from "./tool-fields.ts";
import { tokens } from "./assistant-model.ts";
import { createPersonalApp } from "./index.ts";
import { startFakeModel } from "../runtime/pi/p0/fake-model.ts";

const cleanup: (() => Promise<unknown> | void)[] = [];
afterEach(async () => { for (const close of cleanup.splice(0).reverse()) await close(); });
function directoryFixture() {
  const dir = mkdtempSync(path.join(os.tmpdir(), "nex-tool-catalog-"));
  const store = new CoreStore(dir, randomBytes(32), "synthetic");
  cleanup.push(() => { store.close(); rmSync(dir, { recursive: true, force: true }); });
  const bot = store.createBot("查询验收");
  return { store, bot };
}

it("lists authorized tools with pagination and returns usable action-specific schemas on demand", () => {
  const { store, bot } = directoryFixture();
  const names: string[] = [];
  let offset: number | null = 0;
  while (offset !== null) {
    const page = searchTools(store, bot, { offset, limit: 10 });
    expect(page.items.every((item) => !("parameters" in item))).toBe(true);
    names.push(...page.items.map((item) => item.action));
    offset = page.nextOffset;
  }
  const hiddenMemoryAliases = new Set(["memory.search", "memory.read", "memory.forget"]);
  expect(new Set(names)).toEqual(new Set([...actions.filter((name) => !hiddenMemoryAliases.has(name)), "memory.core.update", "memory.topic", "device.linux_command", "device.phone", "job.start", "job.split", "job.keep", "job.list", "job.message", "job.stop", "job.archive", "job.restore"]));
  expect(names.length).toBe(new Set(names).size);
  for (const hidden of hiddenMemoryAliases) {
    expect(searchTools(store, bot, { query: hidden }).items.some((item) => item.action === hidden)).toBe(false);
  }
  for (const visible of ["memory.find", "memory.open", "memory.source", "memory.save", "memory.delete", "memory.write"]) {
    expect(searchTools(store, bot, { query: visible }).items[0]?.action).toBe(visible);
  }
  const memoryWriteTool = searchTools(store, bot, { query: "memory.write" }).items[0];
  expect(memoryWriteTool?.description).toContain("scope=context");
  expect(memoryWriteTool?.parameters?.properties).not.toHaveProperty("documentId");
  expect(evaluateTool(store, bot, { action: "memory.search", query: "旧查询" }).approvalRequired).toBe(false);
  expect(evaluateTool(store, bot, { action: "memory.read", documentId: "doc-1" }).approvalRequired).toBe(false);
  const result = searchTools(store, bot, { query: "routine.save" });
  expect(result.items[0]).toMatchObject({ action: "routine.save", common: false, parameters: {
    required: ["action", "name", "prompt", "scheduleKind"],
    properties: { action: { const: "routine.save" }, delaySeconds: { type: "integer" } },
  } });
  expect(result.items[0].description).toContain("最短5分钟");
  expect(result.items[0].parameters?.properties).not.toHaveProperty("todoId");
  expect(searchTools(store, bot, { query: "帮我设个定时提醒" }).items.some((item) => item.action === "routine.save")).toBe(true);
  expect(searchTools(store, bot, { query: "xyz-unmatched-987" })).toMatchObject({ items: [], total: 0, nextOffset: null });
  for (const args of [{ query: {} }, { query: "x".repeat(201) }, { offset: -1 }, { offset: 0.5 }, { limit: 11 }])
    expect(() => searchTools(store, bot, args)).toThrow();
  for (const entry of toolCatalog) {
    const origin = ["job.report", "job.progress"].includes(entry.action) ? "job" : "owner";
    const found = searchTools(store, bot, { query: entry.action }, origin).items[0];
    expect(found.action).toBe(entry.action);
    expect(Object.values(found.parameters!.properties).every((schema) => schema !== undefined)).toBe(true);
  }
  expect(searchTools(store, bot, { query: "job.report" }, "owner").items).toEqual([]);
  for (const action of ["job.archive", "job.restore"]) {
    expect(searchTools(store, bot, { query: action }, "owner").items[0].parameters?.properties).toHaveProperty("targets");
    expect(searchTools(store, bot, { query: action }, "job").items).toEqual([]);
  }
  for (const origin of ["job", "delegated", "routine"] as const) for (const query of ["job.split", "job.keep"]) expect(searchTools(store, bot, { query }, origin).items).toEqual([]);
  for (const origin of ["job", "delegated", "routine"] as const) expect(searchTools(store, bot, { query: "device.phone" }, origin).items).toEqual([]);
  expect(searchTools(store, bot, { query: "device.phone" }, "owner", false).items).toEqual([]);
  expect(searchTools(store, bot, { query: "安卓手机" }, "owner").items[0].action).toBe("device.phone");
  expect(searchTools(store, bot, { query: "job.start" }, "job").items).toHaveLength(1);
  for (const query of ["子代理", "子agent", "subagent"])
    expect(searchTools(store, bot, { query }, "owner").items.some((item) => item.action === "job.start")).toBe(true);
  const owner = searchTools(store, bot, { query: "device.computer" }, "owner").items[0];
  expect(owner.title).not.toContain("仅后台任务");
  expect(searchTools(store, bot, { query: "web.fetch" }, "owner").items[0].action).toBe("web.fetch");
  expect(commonToolPrompt(policyTools(store.get("SELECT * FROM bot_policies WHERE bot_id=?", bot)!), "owner")).toContain("web.fetch(url");
  expect(commonToolPrompt(policyTools(store.get("SELECT * FROM bot_policies WHERE bot_id=?", bot)!), "owner")).toContain("computer_use(deviceId");
  expect(commonToolPrompt(policyTools(store.get("SELECT * FROM bot_policies WHERE bot_id=?", bot)!), "owner")).toContain("job.start(title");
});

it("discovers GitHub inbound PR notifications without a connected account or connector grants", () => {
  const { store, bot } = directoryFixture();
  for (const query of ["NexBot 能不能收到 GitHub 推送？", "webhook", "回调链接"]) {
    const result = searchTools(store, bot, { query });
    expect(result.productCapabilities?.[0].description).toContain("创建 PR");
    expect(result.productCapabilities?.[0].description).toContain("账号独立工作区");
    expect(result).not.toHaveProperty("hint");
  }
  expect(searchTools(store, bot, { query: "todo.list" })).not.toHaveProperty("productCapabilities");
});

it("exposes all tools for active assistants and rejects archived or unknown assistants", () => {
  const { store, bot } = directoryFixture();
  const before = store.get("SELECT * FROM bot_policies WHERE bot_id=?", bot)!;
  expect(searchTools(store, bot, { query: "todo.delete" }).items).toHaveLength(1);
  store.run("UPDATE bot_policies SET policy_json=?,version=version+1 WHERE bot_id=?", JSON.stringify({ tools: ["memory.search"] }), bot);
  expect(evaluateTool(store, bot, { action: "tool.search", query: "todo" }).approvalRequired).toBe(false);
  expect(evaluateTool(store, bot, { action: "todo.delete", todoId: "x", expectedVersion: 1 }).approvalRequired).toBe(false);
  const current = store.get("SELECT * FROM bot_policies WHERE bot_id=?", bot)!;
  expect(current.version).toBe(Number(before.version) + 1);
  expect(policyTools(current)).toContain("todo.delete");
  expect(commonToolPrompt(policyTools(current))).toContain("todo.save(");
  store.run("UPDATE bots SET status='archived' WHERE id=?", bot);
  expect(() => searchTools(store, bot, {})).toThrow("无权");
  expect(() => searchTools(store, "unknown", {})).toThrow("无权");
});

it("discovers account avatars only in owner chats and validates changes in standard mode", () => {
  const { store, bot } = directoryFixture();
  const args = { action: "user.avatar", name: "节拍" };
  expect(() => evaluateTool(store, bot, { ...args, name: "日环" })).toThrow();
  expect(() => evaluateTool(store, bot, { ...args, on: false })).toThrow();
  expect(() => evaluateTool(store, bot, { action: args.action, on: true })).toThrow();
  expect(searchTools(store, bot, { query: "头像" }, "owner").items[0]).toMatchObject({ action: args.action, common: false });
  for (const origin of ["job", "routine", "delegated"] as const)
    expect(searchTools(store, bot, { query: args.action }, origin).items).toEqual([]);
  expect(searchTools(store, bot, { query: args.action }, "owner", false, false).items).toEqual([]);
  expect(() => evaluateTool(store, bot, { ...args, attachmentId: "other" })).toThrow();
  expect(() => evaluateTool(store, bot, { ...args, name: "https://example.test/photo" })).toThrow();
  expect(() => evaluateTool(store, bot, { action: args.action })).toThrow();
  expect(evaluateTool(store, bot, args).approvalRequired).toBe(false);
  store.run("UPDATE agent_approval_settings SET mode='standard' WHERE bot_id=?", bot);
  expect(evaluateTool(store, bot, args).approvalRequired).toBe(true);
});

it("keeps todo resident while bounding common help and the wire declaration", () => {
  const prompt = commonToolPrompt([...actions]);
  expect(prompt).toContain("todo.save(title");
  expect(prompt).toContain("todo.delete(todoId,expectedVersion)");
  expect(prompt).not.toContain("scheduleKind");
  expect(prompt).not.toContain("intervalMinutes");
  // Same estimator against the 0.9.117 tag: 1102 for owner help, 2011 for
  // the complete typed declaration. Bound the new capabilities independently.
  const ownerHelp = 1102, wire = 2011;
  expect(prompt).toContain("job.split(");
  expect(prompt).toContain("job.keep(");
  expect(prompt).toContain("cli.status(");
  expect(prompt).toContain("screens=true");
  expect(tokens(prompt)).toBeLessThanOrEqual(ownerHelp + 150);
  const boardKeys = new Set(["workId", "afterSeq", "includeClosed", "boardAction", "kind", "entryId", "supersedesId", "leaseMinutes", "refs"]);
  const { options, screens, parts, engine, deliveryId, goal, notifyBotId, ...rest } = brokerParameters.properties;
  const previous = {
    ...Object.fromEntries(Object.entries(rest).filter(([key]) => !boardKeys.has(key))),
    status: todoStatus,
    engine: { anyOf: engine.anyOf.filter(item => item.const !== "pi") },
  };
  expect(options.type).toBe("array");
  expect(screens.type).toBe("boolean");
  expect(parts.type).toBe("array");
  const wireSize = (properties: Record<string, unknown>) => tokens([{ ...brokerDeclaration[0], parameters: { ...brokerParameters, properties } }]);
  const priorWire = wireSize(previous);
  expect(priorWire).toBeLessThanOrEqual(wire);
  const withParts = wireSize({ ...previous, options, screens, parts });
  expect(withParts - priorWire).toBeLessThanOrEqual(115);
  const withPi = wireSize({ ...previous, options, screens, parts, engine });
  expect(withPi - withParts).toBeLessThanOrEqual(11);
  const withBoard = wireSize({ ...rest, options, screens, parts, engine,
    status: { anyOf: rest.status.anyOf.filter(item => ["todo", "done", "dismissed"].includes(item.const)) },
  });
  expect(withBoard - withPi).toBeLessThanOrEqual(170);
  const withWork = wireSize({ ...rest, options, screens, parts, engine, deliveryId, goal });
  expect(withWork - withBoard).toBeLessThanOrEqual(75);
  expect(tokens(brokerDeclaration) - withWork).toBeLessThanOrEqual(12);
  expect(notifyBotId.type).toBe("string");
  expect(deliveryId.type).toBe("string");
  expect(goal.type).toBe("string");
  for (const entry of toolCatalog) for (const key of entry.fields.split(" ").filter(Boolean))
    expect(brokerParameters.properties, `${entry.action}.${key}`).toHaveProperty(key);
  const { store: schemaStore, bot: schemaBot } = directoryFixture();
  const properties = (query: string) => searchTools(schemaStore, schemaBot, { query }).items[0].parameters!.properties;
  expect(properties("group.board.read")).toMatchObject({ afterSeq: { type: "integer" }, includeClosed: { type: "boolean" } });
  expect(properties("group.board.read")).not.toHaveProperty("notifyBotId");
  expect(missingToolArguments("group.board.write", {
    groupId: "g", scope: "work", boardAction: "post", kind: "finding", summary: "checked",
  })).toBeUndefined();
  expect(properties("group.board.write")).toMatchObject({
    action: { const: "group.board.write" },
    boardAction: { enum: ["post", "update", "claim", "renew", "resolve"] },
    notifyBotId: { type: "string" },
    status: { enum: ["done", "dismissed"] },
    refs: { type: "array", items: { required: ["kind", "id"] } },
  });
  expect(properties("todo.save")).toMatchObject({ status: todoStatus });
  const cliStartSchema = searchTools(schemaStore, schemaBot, { query: "cli.start" }).items[0].parameters!;
  expect(cliStartSchema.properties).toMatchObject({
    worktree: { type: "boolean" },
    branch: { type: "string" },
    baseBranch: { type: "string" },
  });
  const cliSend = searchTools(schemaStore, schemaBot, { query: "cli.send" }).items[0];
  for (const item of ["git:clean", "git:pushed", "file:<相对会话目录的路径>"]) {
    expect(cliSend.description).toContain(item);
    expect(prompt).not.toContain(item);
  }
  expect(cliSend.parameters!.properties).toMatchObject({
    dispatchId: { type: "string" },
  });
  expect(cliSend.parameters!.properties).not.toHaveProperty("shareDir");
  expect(searchTools(schemaStore, schemaBot, { query: "cli.review" }).items[0].parameters!.properties)
    .toMatchObject({ dispatchId: { type: "string" } });
  expect(searchTools(schemaStore, schemaBot, { query: "cli.approve" }).items[0].parameters!.properties)
    .toMatchObject({ key: { type: "string" }, requestId: { type: "string" }, verdict: { type: "string" }, text: { type: "string" }, always: { type: "boolean" }, dispatchId: { type: "string" } });
  expect(brokerParameters.properties).toMatchObject({
    title: { type: "string" }, sources: { type: "array", items: { type: "string" } }, note: { type: "string" },
    date: { anyOf: [{ type: "string" }, { type: "null" }] },
    query: { type: "string" }, offset: { type: "integer", minimum: 0 }, limit: { type: "integer", minimum: 1 },
  });
});

it("describes work tools separately from board and todo actions", () => {
  const { store, bot } = directoryFixture();
  for (const [action, fields, required] of [
    ["group.work.search", ["query"], []],
    ["group.work.create", ["title", "goal"], []],
    ["group.work.attach", ["workId"], ["workId"]],
    ["group.work.update", ["workId", "status"], ["workId", "status"]],
  ] as const) {
    const schema = searchTools(store, bot, { query: action }).items[0].parameters!;
    expect(schema.required).toEqual(["action", "groupId", ...required]);
    expect(Object.keys(schema.properties)).toEqual(["action", "groupId", ...fields, "deliveryId"]);
    expect(schema.properties).toMatchObject({ deliveryId: { type: "string" } });
    if (action === "group.work.update")
      expect(schema.properties).toMatchObject({ status: { enum: ["active", "waiting", "completed", "archived"] } });
    expect(missingToolArguments(action, {})).toMatchObject({ fields: ["groupId", ...required] });
    expect(missingToolArguments(action, { groupId: "g", ...Object.fromEntries(required.map(k => [k, k === "status" ? "waiting" : "w"])) })).toBeUndefined();
  }
});

it("diagnoses absent required fields without turning optional search fields into requirements", () => {
  for (const title of [undefined, null, "", "   "]) {
    expect(missingToolArguments("job.start", { action: "job.start", title })).toMatchObject({
      code: "invalid_tool_arguments", action: "job.start", fields: ["title"], error: expect.stringContaining("title"),
    });
  }
  expect(missingToolArguments("job.start", { title: "写文章" })).toBeUndefined();
  expect(missingToolArguments("tool.search", {})).toBeUndefined();
  expect(missingToolArguments("routine.toggle", { routineId: "r", expectedVersion: 0, enabled: false })).toBeUndefined();
  expect(missingToolArguments("memory.delete", { action: "memory.delete" })).toMatchObject({ fields: ["ref"] });
  expect(missingToolArguments("memory.delete", { action: "memory.delete", ref: "memory:1" })).toBeUndefined();
  expect(missingToolArguments("memory.delete", { action: "memory.delete", documentId: "memory:1" })).toBeUndefined();
});

it.each(["openai", "anthropic"] as const)("preserves query and pagination and returns different pages through the %s worker", async (provider) => {
  const dir = mkdtempSync(path.join(os.tmpdir(), "nex-tool-pages-"));
  cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
  const model = await startFakeModel(); cleanup.push(() => model.close());
  const app = await createPersonalApp({ dir, key: randomBytes(32), token: "synthetic", identity: false, memoryRuntime: false, hostDevice: false,
    modelCatalog: { fetchDisabled: true, readSnapshot: () => undefined, log: () => {} } });
  cleanup.push(() => app.close());
  app.store.saveConfig({ provider, endpoint: model.origin + "/v1", model: "grok-4.7-build-fast", apiKey: "synthetic" });
  const bot = app.store.createBot("翻页验收");
  const proposals = [
    { action: "tool.search" }, // An intentional directory request remains valid.
    { action: "tool.search", query: "", offset: 0, limit: 3 },
    { action: "tool.search", query: "", offset: 3, limit: 3 },
    { action: "tool.search", query: "job.start", offset: 0, limit: 1 },
    { action: "tool.search", query: "GitHub 创建 PR 能回调通知你吗" },
  ];
  proposals.forEach((args, i) => model.scripts.push(provider === "openai"
    ? { kind: "openai-tool", calls: [{ id: `page-${i}`, name: "broker", args: JSON.stringify(args) }] }
    : { kind: "anthropic-tool", id: `page-${i}`, name: "broker", args: JSON.stringify(args) }));
  model.scripts.push({ kind: provider === "openai" ? "openai-text" : "anthropic-text", text: "已查询两页和派发用法。" });
  const sent = app.agents.send(bot, "查看目录并翻页，再查询 job.start", `pages-${provider}`);
  const deadline = Date.now() + 40000;
  while (app.store.get("SELECT ended_at FROM tasks WHERE id=?", sent.taskId)?.ended_at == null) {
    if (Date.now() > deadline) throw new Error("隔离翻页任务超时");
    await new Promise((resolve) => setTimeout(resolve, 40));
  }
  expect(app.store.get("SELECT status FROM tasks WHERE id=?", sent.taskId)?.status).toBe("succeeded");
  const calls = app.store.all("SELECT * FROM tool_calls WHERE task_id=? ORDER BY created_at,rowid", sent.taskId);
  expect(calls.map((call) => call.status)).toEqual(proposals.map(() => "succeeded"));
  expect(calls.map((call) => JSON.parse(String(call.arguments_json)))).toEqual(proposals);
  const pages = calls.map((call) => JSON.parse(String(call.result_json)));
  expect(pages[4].productCapabilities[0].description).toContain("同时生成 Webhook");
  expect(pages[0].items).toHaveLength(5);
  expect(pages[0].nextOffset).toBe(5);
  expect(pages[1].items).toHaveLength(3);
  expect(pages[1].nextOffset).toBe(3);
  expect(pages[2].items).toHaveLength(3);
  expect(pages[2].nextOffset).toBe(6);
  expect(new Set([...pages[1].items, ...pages[2].items].map((item: { action: string }) => item.action)).size).toBe(6);
  expect(pages[3]).toMatchObject({ items: [{ action: "job.start" }], total: 1, nextOffset: null });
  expect(pages[3].items[0].parameters.required).toContain("title");
  const runtimeId = app.store.get("SELECT runtime_session_id FROM tool_calls WHERE task_id=?", sent.taskId)!.runtime_session_id;
  const projection = app.runtime.projection.load(String(runtimeId));
  expect(projection).toBeDefined();
  const projectedCalls = projection!.flatMap((entry) => entry.type === "message" && entry.message.role === "assistant"
    ? entry.message.content.filter((part) => part.type === "toolCall").map((part) => part.arguments) : []);
  expect(projectedCalls).toEqual(proposals);
}, 60000);

it.each(["openai", "anthropic"] as const)("discovers a rare action then executes its flat call through the %s worker", async (provider) => {
  const dir = mkdtempSync(path.join(os.tmpdir(), "nex-tool-discovery-"));
  cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
  const model = await startFakeModel(); cleanup.push(() => model.close());
  const app = await createPersonalApp({ dir, key: randomBytes(32), token: "synthetic", identity: false, memoryRuntime: false, hostDevice: false,
    modelCatalog: { fetchDisabled: true, readSnapshot: () => undefined, log: () => {} } });
  cleanup.push(() => app.close());
  app.store.saveConfig({ provider, endpoint: model.origin + "/v1", model: "fixture", apiKey: "synthetic" });
  const bot = app.store.createBot("工具查询验收");
  const proposals = [
    { action: "tool.search", query: "routine.save" },
    { action: "routine.save", name: "验收提醒", prompt: "提醒检查验收结果", scheduleKind: "once", delaySeconds: 86400, taskKind: "reminder" },
  ];
  proposals.forEach((args, i) => model.scripts.push(provider === "openai"
    ? { kind: "openai-tool", calls: [{ id: `call-${i}`, name: "broker", args: JSON.stringify(args) }] }
    : { kind: "anthropic-tool", id: `call-${i}`, name: "broker", args: JSON.stringify(args) }));
  model.scripts.push({ kind: provider === "openai" ? "openai-text" : "anthropic-text", text: "已安排提醒。" });
  const sent = app.agents.send(bot, "明天提醒我检查验收结果", `discovery-${provider}`);
  const until = Date.now() + 40000;
  while (app.store.get("SELECT ended_at FROM tasks WHERE id=?", sent.taskId)?.ended_at == null) {
    if (Date.now() > until) throw new Error("隔离查询任务超时");
    await new Promise((resolve) => setTimeout(resolve, 40));
  }
  expect(app.store.get("SELECT status FROM tasks WHERE id=?", sent.taskId)?.status).toBe("succeeded");
  const calls = app.store.all("SELECT * FROM tool_calls WHERE task_id=? ORDER BY created_at", sent.taskId);
  expect(calls.map((call) => [call.tool_name, call.status])).toEqual([["tool.search", "succeeded"], ["routine.save", "succeeded"]]);
  expect(JSON.parse(String(calls[0].result_json)).items[0].parameters.properties).toHaveProperty("scheduleKind");
  expect(app.store.all("SELECT * FROM agent_routines WHERE bot_id=?", bot)).toHaveLength(1);
  expect(model.requests[0].body).toContain("todo.save(title");
  const first = JSON.parse(model.requests[0].body);
  const wireSchema = provider === "openai" ? first.tools[0].function.parameters : first.tools[0].input_schema;
  expect(wireSchema).toEqual(JSON.parse(JSON.stringify(brokerParameters)));
  if (provider === "openai") expect(first.tools[0].function).not.toHaveProperty("strict");
  expect(JSON.stringify(first.messages)).not.toContain("scheduleKind");
  expect(model.requests[1].body).toContain("最短5分钟");
  expect(calls.map((call) => JSON.parse(String(call.arguments_json)))).toEqual(proposals);
  // The explicit wire schema must not drop the previous per-field type checks.
  const badArgs = [
    { action: "todo.save", title: 123 },
    { action: "tool.search", offset: "3" },
    { action: "job.start", title: "不应创建", note: null },
  ];
  badArgs.forEach((args, i) => model.scripts.push(provider === "openai"
    ? { kind: "openai-tool", calls: [{ id: `bad-field-${i}`, name: "broker", args: JSON.stringify(args) }] }
    : { kind: "anthropic-tool", id: `bad-field-${i}`, name: "broker", args: JSON.stringify(args) }));
  model.scripts.push({ kind: provider === "openai" ? "openai-text" : "anthropic-text", text: "参数无效，未保存。" });
  const bad = app.agents.send(bot, "测试错误类型的待办参数", `bad-fields-${provider}`);
  const deadline = Date.now() + 20000;
  while (app.store.get("SELECT ended_at FROM tasks WHERE id=?", bad.taskId)?.ended_at == null) {
    if (Date.now() > deadline) throw new Error("参数校验测试超时");
    await new Promise((resolve) => setTimeout(resolve, 40));
  }
  expect(app.store.all("SELECT * FROM todos")).toHaveLength(0);
  expect(app.store.all("SELECT * FROM tool_calls WHERE task_id=?", bad.taskId)).toHaveLength(0);
  expect(app.store.all("SELECT * FROM agent_jobs")).toHaveLength(0);
  const last = model.requests.at(-1)!.body;
  expect(last).toContain("工具参数类型无效");
  for (const field of ["/title", "/offset", "/note"]) expect(last).toContain(field);
  expect(last).not.toContain("Tool source mismatch");
}, 60000);
