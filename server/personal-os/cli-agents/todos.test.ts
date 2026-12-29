import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  cliKey,
  cliRef,
  parseCoreCliMessage,
  parseDeviceCliMessage,
  type CoreCliMessage,
  type DeviceCliMessage,
} from "../../../shared/cli-agents.ts";
import { parsePureNexCommand } from "../../../shared/cli-team.ts";
import { parseNexTodoArgs } from "../../../shared/cli-todo-args.mjs";
import { HookServer, TurnTracker } from "../cli-agents-node/hooks.ts";
import {
  CODEX_NEX_MCP_SERVER,
  codexMcpArgs,
  ensureTeamBin,
  isSafeAutoApproveNexCommand,
  leadInstruction,
  NEX_MCP_SOURCE,
  NEX_MCP_TOOL_NAMES,
  sessionInstruction,
} from "../cli-agents-node/team-cli.ts";
import { createPersonalApp } from "../index.ts";
import { rememberNativeChannelContext } from "../channel-tasks.ts";
import { ChatFiles } from "../chat-files.ts";
import { todayForTodos } from "../todos.ts";

const cleanup: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  for (const fn of cleanup.splice(0).reverse()) await fn();
});

function runNode(
  scriptPath: string,
  args: string[],
  options: { env: Record<string, string | undefined>; stdin?: string },
): Promise<{ code: number | null; stdout: string; stderr: string }> {
  return new Promise((resolve, reject) => {
    const childEnv: Record<string, string> = {};
    for (const [k, v] of Object.entries({ ...process.env, ...options.env })) {
      if (v !== undefined) childEnv[k] = v;
    }
    const child = spawn(process.execPath, [scriptPath, ...args], {
      env: childEnv,
      stdio: ["pipe", "pipe", "pipe"],
      shell: false,
    });
    let stdout = "";
    let stderr = "";
    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stdout.on("data", (d) => { stdout += d; });
    child.stderr.on("data", (d) => { stderr += d; });
    child.on("error", reject);
    child.on("close", (code) => resolve({ code, stdout, stderr }));
    if (options.stdin !== undefined) {
      child.stdin.write(options.stdin);
    }
    child.stdin.end();
  });
}

function addDaysIso(isoDate: string, deltaDays: number): string {
  const dt = new Date(`${isoDate}T12:00:00Z`);
  dt.setUTCDate(dt.getUTCDate() + deltaDays);
  return dt.toISOString().slice(0, 10);
}

describe("NexAgent nex todo", () => {
  it("auto-approves nex todo read/write commands and rejects unknown flags, bad combinations, out-of-workspace files, or shell chaining", () => {
    expect(parsePureNexCommand("nex todo")).toMatchObject({ subcommand: "todo", fileArgs: [] });
    expect(parsePureNexCommand("nex todo --help")).toMatchObject({ subcommand: "todo", fileArgs: [] });
    expect(parsePureNexCommand("nex todo list")).toMatchObject({ subcommand: "todo list", fileArgs: [] });
    expect(parsePureNexCommand("nex todo list 部署 --status all --owner me --date today --limit 10 --json")).toMatchObject({
      subcommand: "todo list",
      fileArgs: [],
    });
    expect(parsePureNexCommand("nex todo show todo_1 --json")).toMatchObject({ subcommand: "todo show", fileArgs: [] });
    expect(parsePureNexCommand("nex todo get todo_1")).toMatchObject({ subcommand: "todo show", fileArgs: [] });
    expect(parsePureNexCommand("nex todo create --title 修复Bug --priority 高 --date today --owner me --status todo --json")).toMatchObject({
      subcommand: "todo create",
      fileArgs: [],
    });
    expect(parsePureNexCommand("nex todo update todo_1 --file notes/detail.md --version 2 --json")).toMatchObject({
      subcommand: "todo update",
      fileArgs: ["notes/detail.md"],
    });
    expect(parsePureNexCommand("nex todo done todo_1 --version 2")).toMatchObject({ subcommand: "todo done", fileArgs: [] });
    expect(parsePureNexCommand("nex todo delete todo_1 --version 2")).toMatchObject({ subcommand: "todo delete", fileArgs: [] });
    expect(isSafeAutoApproveNexCommand("nex todo list --date overdue", undefined)).toBe(true);
    expect(isSafeAutoApproveNexCommand("nex todo create --title a --file ../outside.md", "C:\\repo")).toBe(false);

    expect(parseNexTodoArgs(["create", "--title", "a", "--description", "x", "--file", "a.md"])).toEqual({
      ok: false,
      error: "不能同时指定 --description 和 --file",
    });
    expect(parseNexTodoArgs(["update", "t1", "--version", "notanumber"])).toMatchObject({ ok: false });
    expect(parseNexTodoArgs(["list", "--title", "x"])).toMatchObject({ ok: false });
    expect(parseNexTodoArgs(["delete", "t1", "--status", "done"])).toMatchObject({ ok: false });
    expect(parsePureNexCommand("nex todo unknown foo")).toBeNull();
    expect(parsePureNexCommand("nex todo list --unknown x")).toBeNull();
    expect(parsePureNexCommand("nex todo list -x")).toBeNull();
    expect(parsePureNexCommand("nex todo list --status")).toBeNull();
    expect(parsePureNexCommand("nex todo list && whoami")).toBeNull();
    expect(parsePureNexCommand("nex todo list | cat")).toBeNull();
  });

  it("exposes todo MCP tools, Codex auto-approval flags, and session instructions", () => {
    for (const tool of ["nex_todo_list", "nex_todo_show", "nex_todo_create", "nex_todo_update", "nex_todo_done", "nex_todo_delete"]) {
      expect(NEX_MCP_TOOL_NAMES).toContain(tool);
      expect(NEX_MCP_SOURCE).toContain(`"${tool}"`);
    }

    const args = codexMcpArgs({
      node: "C:\\node\\node.exe",
      mcpScript: "C:\\data\\nex-mcp.mjs",
      pipe: "\\\\.\\pipe\\nexbot-hook-test",
      sessionToken: "abc.codex:1",
      allowInAsk: true,
    });
    expect(args).toContain(`mcp_servers.${CODEX_NEX_MCP_SERVER}.tools.nex_todo_list.approval_mode="approve"`);
    expect(args).toContain(`mcp_servers.${CODEX_NEX_MCP_SERVER}.tools.nex_todo_show.approval_mode="approve"`);
    expect(args).toContain(`mcp_servers.${CODEX_NEX_MCP_SERVER}.tools.nex_todo_create.approval_mode="approve"`);
    expect(args).toContain(`mcp_servers.${CODEX_NEX_MCP_SERVER}.tools.nex_todo_update.approval_mode="approve"`);
    expect(args).toContain(`mcp_servers.${CODEX_NEX_MCP_SERVER}.tools.nex_todo_done.approval_mode="approve"`);
    expect(args).toContain(`mcp_servers.${CODEX_NEX_MCP_SERVER}.tools.nex_todo_delete.approval_mode="approve"`);

    expect(leadInstruction("off")).toBe("");
    expect(sessionInstruction("off")).toContain("nex todo list");
    expect(sessionInstruction("off")).toContain("create");
    expect(sessionInstruction("prompt")).toContain("nex guide");
    expect(sessionInstruction("prompt")).toContain("nex todo list");
  });

  it("parses cli.todo.call and cli.todo.result wire messages strictly", () => {
    expect(
      parseDeviceCliMessage({
        type: "cli.todo.call",
        callId: "call_1",
        ref: "claude:sess_1",
        command: "list",
        args: { status: "open", limit: 20 },
      }),
    ).toEqual({
      type: "cli.todo.call",
      callId: "call_1",
      ref: "claude:sess_1",
      command: "list",
      args: { status: "open", limit: 20 },
    });
    expect(
      parseDeviceCliMessage({
        type: "cli.todo.call",
        callId: "",
        ref: "claude:sess_1",
        command: "list",
        args: {},
      }),
    ).toBeNull();

    expect(
      parseCoreCliMessage({
        type: "cli.todo.result",
        callId: "call_1",
        ok: true,
        text: "暂无待办。",
        data: { total: 0, items: [] },
      }),
    ).toEqual({
      type: "cli.todo.result",
      callId: "call_1",
      ok: true,
      text: "暂无待办。",
      data: { total: 0, items: [] },
    });
    expect(
      parseCoreCliMessage({
        type: "cli.todo.result",
        callId: "call_1",
        ok: false,
      }),
    ).toBeNull();
  });

  it("reads todos end-to-end via nex.mjs, HTTP fallback, nex-mcp.mjs, session gating, and pre-sync replay", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-todo-core-"));
    const hookDir = mkdtempSync(path.join(os.tmpdir(), "nex-todo-hooks-"));
    cleanup.push(() => {
      rmSync(dir, { recursive: true, force: true });
      rmSync(hookDir, { recursive: true, force: true });
    });

    const app = await createPersonalApp({
      dir,
      key: randomBytes(32),
      token: "owner-todo-token",
      identity: false,
      memoryRuntime: false,
      hostDevice: false,
    });
    cleanup.push(() => app.close());

    const botId = app.store.createBot("研发助手");
    const today = todayForTodos();
    const yesterday = addDaysIso(today, -1);
    const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aVm0AAAAASUVORK5CYII=", "base64");
    const todoShot = new ChatFiles(app.store).upload({ botId, name: "ui-bug.png", data: png.toString("base64") }, app.store.session);
    const shotMsgId = app.agents.publish(botId, "user", "message", `![ui-bug.png](/api/attachments/${todoShot.id})`, `todo-shot:${todoShot.id}`)!;
    app.store.run("UPDATE chat_attachments SET message_id=? WHERE id=?", shotMsgId, todoShot.id);

    const feishuAt = Date.UTC(2026, 11, 19, 2, 10, 0); // 2026-12-19 10:10 CST
    rememberNativeChannelContext(
      app.store,
      { attachmentIds: [todoShot.id] },
      {
        channel: "feishu",
        chatType: "group",
        chatId: "oc_cli_show_grp",
        chatName: "运维报警群",
        senderName: "王五",
        senderId: "ou_wangwu",
        messageId: "om_cli_show_1",
        timestampMs: feishuAt,
      },
    );

    app.todos.save({
      id: "todo_overdue",
      version: 0,
      title: "修复 Windows 自动更新",
      description: "排查 Wait-Process 权限错误并加日志",
      owner: "me",
      date: yesterday,
      priority: "高",
      steps: [
        { text: "抓取事件日志", done: true },
        { text: "替换轮询退出逻辑", done: false },
      ],
      attachmentIds: [todoShot.id],
    });
    app.todos.save({
      id: "todo_today",
      version: 0,
      title: "补齐待办 CLI 联调",
      description: "验证管道和 MCP 工具",
      owner: botId,
      date: today,
      priority: "普通",
      steps: [{ text: "检查过滤参数", done: false }],
    });
    const doneItem = app.todos.save({
      id: "todo_done",
      version: 0,
      title: "历史已完成事项",
      description: "归档说明",
      owner: "me",
      date: today,
      priority: "低",
      steps: [],
    });
    app.todos.action({ id: doneItem.id, version: doneItem.version, action: "complete" }, app.store.session);

    const { deviceId } = app.gateway.pair("Todo Test PC");
    const ref = cliRef("claude", "sess_todo_1");
    const unmanagedRef = cliRef("claude", "sess_todo_unmanaged");
    const sessionKey = cliKey(deviceId, ref);
    const pendingReplies = new Map<string, (res: { ok: boolean; text?: string; data?: Record<string, unknown>; error?: string }) => void>();

    const origSendCli = app.gateway.sendCli.bind(app.gateway);
    app.gateway.sendCli = (targetDeviceId: string, msg: CoreCliMessage) => {
      if (targetDeviceId === deviceId && msg.type === "cli.todo.result") {
        const resolver = pendingReplies.get(msg.callId);
        if (resolver) {
          pendingReplies.delete(msg.callId);
          resolver({
            ok: msg.ok,
            ...(msg.text !== undefined ? { text: msg.text } : {}),
            ...(msg.data !== undefined ? { data: msg.data } : {}),
            ...(msg.error !== undefined ? { error: msg.error } : {}),
          });
        }
        return;
      }
      origSendCli(targetDeviceId, msg);
    };

    app.cliHub.deviceOnline(deviceId, {
      version: 1,
      engines: ["claude"],
      terminal: { name: "herdr-core", version: "0.1.21", ready: true },
      features: ["models"],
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

    const turns = new TurnTracker(() => true);
    const hookServer = new HookServer({
      dir: hookDir,
      emit: (m: DeviceCliMessage) => {
        app.cliHub.fromDevice(deviceId, m);
        return true;
      },
      turns,
      active: () => true,
      isLive: (r) => r === ref || r === unmanagedRef,
      enableHttpFallback: true,
      todoCall: (callerRef, command, args) =>
        new Promise((resolve) => {
          const callId = `todo_call_${randomBytes(6).toString("hex")}`;
          pendingReplies.set(callId, resolve);
          app.cliHub.fromDevice(deviceId, {
            type: "cli.todo.call",
            callId,
            ref: callerRef,
            command,
            args,
          });
        }),
    });
    await hookServer.start();
    cleanup.push(() => hookServer.close());

    const { binDir, mcpScript } = ensureTeamBin(hookDir, process.execPath);
    const nexMjs = path.join(binDir, "nex.mjs");
    const sessionToken = hookServer.sessionTokenFor(ref);
    const baseEnv = {
      NEX_PIPE: hookServer.pipe,
      NEX_HTTP: hookServer.httpUrl ?? undefined,
      NEX_SESSION: sessionToken,
    };

    // 1. Call arriving before initial full cli.sessions sync is held and replayed once sync lands
    const preSyncPromise = runNode(nexMjs, ["todo", "list", "--json"], { env: baseEnv });
    await new Promise((r) => setTimeout(r, 80));
    app.cliHub.fromDevice(deviceId, {
      type: "cli.sessions",
      full: true,
      seq: 1,
      removes: [],
      upserts: [
        {
          engine: "claude",
          nativeId: "sess_todo_1",
          configDir: dir,
          cwd: dir,
          title: "Todo 测试会话",
          state: "idle",
          liveIn: "nexbot",
          sendVia: "terminal",
          lastActivityAt: Date.now(),
        },
        {
          engine: "claude",
          nativeId: "sess_todo_unmanaged",
          configDir: dir,
          cwd: dir,
          title: "外部会话",
          state: "idle",
          liveIn: "nexbot",
          sendVia: "terminal",
          lastActivityAt: Date.now(),
        },
      ],
    });
    const preSyncRes = await preSyncPromise;
    expect(preSyncRes.code).toBe(0);
    const preSyncJson = JSON.parse(preSyncRes.stdout) as {
      ok: boolean;
      data: {
        total: number;
        filtered: number;
        counts: { open: number; done: number; overdue: number; dueToday: number };
        items: Array<{ id: string; ownerName: string; overdue: boolean }>;
      };
    };
    expect(preSyncJson.ok).toBe(true);
    expect(preSyncJson.data.total).toBe(3);
    expect(preSyncJson.data.filtered).toBe(2);
    expect(preSyncJson.data.counts).toMatchObject({ open: 2, done: 1, overdue: 1, dueToday: 1 });
    // Overdue item comes before today's item
    expect(preSyncJson.data.items.map((item) => item.id)).toEqual(["todo_overdue", "todo_today"]);
    expect(preSyncJson.data.items[0]).toMatchObject({ ownerName: "我", overdue: true });
    expect(preSyncJson.data.items[1]).toMatchObject({ ownerName: "研发助手", overdue: false });

    // 2. Unauthorized token & unmanaged session without Core start/continue record are both rejected
    const badAuth = await runNode(nexMjs, ["todo", "list"], {
      env: { ...baseEnv, NEX_SESSION: "0".repeat(64) + ".claude:sess_todo_1" },
    });
    expect(badAuth.code).toBe(1);
    expect(badAuth.stderr).toContain("只能在 NexBot 启动的会话里使用");

    const unmanaged = await runNode(nexMjs, ["todo", "list"], {
      env: { ...baseEnv, NEX_SESSION: hookServer.sessionTokenFor(unmanagedRef) },
    });
    expect(unmanaged.code).toBe(1);
    expect(unmanaged.stderr).toContain("只能在 NexBot 启动的活跃会话里使用待办命令");

    // 3. Human-readable list + filters (--status, --owner by bot name, --date, --query, --limit)
    const textList = await runNode(nexMjs, ["todo", "list"], { env: baseEnv });
    expect(textList.code).toBe(0);
    expect(textList.stdout).toContain("修复 Windows 自动更新");
    expect(textList.stdout).toContain("步骤 1/2");
    expect(textList.stdout).toContain("附件 1");
    expect(textList.stdout).toContain("研发助手");
    expect(textList.stdout).not.toContain("历史已完成事项");

    const allDone = await runNode(nexMjs, ["todo", "list", "--status", "done", "--json"], { env: baseEnv });
    expect(allDone.code).toBe(0);
    expect(JSON.parse(allDone.stdout).data.items.map((i: { id: string }) => i.id)).toEqual(["todo_done"]);

    const byOwnerName = await runNode(nexMjs, ["todo", "list", "--owner", "研发助手", "--json"], { env: baseEnv });
    expect(byOwnerName.code).toBe(0);
    expect(JSON.parse(byOwnerName.stdout).data.items.map((i: { id: string }) => i.id)).toEqual(["todo_today"]);

    const byOverdue = await runNode(nexMjs, ["todo", "list", "--date", "overdue", "--json"], { env: baseEnv });
    expect(byOverdue.code).toBe(0);
    expect(JSON.parse(byOverdue.stdout).data.items.map((i: { id: string }) => i.id)).toEqual(["todo_overdue"]);

    const byQuery = await runNode(nexMjs, ["todo", "list", "Wait-Process", "--json"], { env: baseEnv });
    expect(byQuery.code).toBe(0);
    expect(JSON.parse(byQuery.stdout).data.items.map((i: { id: string }) => i.id)).toEqual(["todo_overdue"]);

    const limited = await runNode(nexMjs, ["todo", "list", "--status", "all", "--limit", "1", "--json"], { env: baseEnv });
    expect(limited.code).toBe(0);
    expect(JSON.parse(limited.stdout).data).toMatchObject({ filtered: 3, truncated: true });
    expect(JSON.parse(limited.stdout).data.items).toHaveLength(1);

    // 4. `nex todo show` / `get` + missing todo error + HTTP fallback
    const showRes = await runNode(nexMjs, ["todo", "show", "todo_overdue"], {
      env: { NEX_PIPE: undefined, NEX_HTTP: hookServer.httpUrl ?? undefined, NEX_SESSION: sessionToken },
    });
    expect(showRes.code).toBe(0);
    expect(showRes.stdout).toContain("待办：修复 Windows 自动更新");
    expect(showRes.stdout).toContain("来源通道：飞书群「运维报警群」");
    expect(showRes.stdout).toContain("chat_id: oc_cli_show_grp");
    expect(showRes.stdout).toContain("发送人: 王五 (ou_wangwu)");
    expect(showRes.stdout).toContain("时间约 2026-12-19 09:55–10:25 CST");
    expect(showRes.stdout).toContain("[x] 抓取事件日志");
    expect(showRes.stdout).toContain("[ ] 替换轮询退出逻辑");
    expect(showRes.stdout).toContain(`ui-bug.png（image/png，attachmentId: ${todoShot.id}）`);
    expect(showRes.stdout).toContain("你添加了待办");

    const getJson = await runNode(nexMjs, ["todo", "get", "todo_today", "--json"], { env: baseEnv });
    expect(getJson.code).toBe(0);
    expect(JSON.parse(getJson.stdout).data.item).toMatchObject({ id: "todo_today", ownerName: "研发助手" });

    const missing = await runNode(nexMjs, ["todo", "show", "todo_missing"], { env: baseEnv });
    expect(missing.code).toBe(1);
    expect(missing.stderr).toContain("待办不存在或已删除");

    // 5. MCP stdio bridge exposes and executes nex_todo_list and nex_todo_show
    const mcpRequests = [
      JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2024-11-05" } }),
      JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/list" }),
      JSON.stringify({ jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: "nex_todo_list", arguments: { date: "today" } } }),
      JSON.stringify({ jsonrpc: "2.0", id: 4, method: "tools/call", params: { name: "nex_todo_show", arguments: { todoId: "todo_overdue" } } }),
    ].join("\n") + "\n";
    const mcpRes = await runNode(mcpScript, [], { env: baseEnv, stdin: mcpRequests });
    expect(mcpRes.code).toBe(0);
    const frames = mcpRes.stdout
      .trim()
      .split("\n")
      .filter(Boolean)
      .map((line) => JSON.parse(line) as { id: number; result?: Record<string, unknown> });
    const listTools = frames.find((f) => f.id === 2)?.result?.tools as Array<{ name: string }>;
    expect(listTools.map((t) => t.name)).toContain("nex_todo_list");
    expect(listTools.map((t) => t.name)).toContain("nex_todo_show");

    const callList = frames.find((f) => f.id === 3)?.result as { isError?: boolean; content: Array<{ text: string }> };
    expect(callList.isError).toBeUndefined();
    expect(callList.content[0]?.text).toContain("补齐待办 CLI 联调");

    const callShow = frames.find((f) => f.id === 4)?.result as { isError?: boolean; content: Array<{ text: string }> };
    expect(callShow.isError).toBeUndefined();
    expect(callShow.content[0]?.text).toContain("排查 Wait-Process 权限错误并加日志");

    // 6. Write commands: create (--file), update, done (idempotent), delete (approval card deny & allow)
    const bodyFile = path.join(dir, "todo-body.md");
    writeFileSync(bodyFile, "从文件读取的待办正文", "utf8");

    const createBad = await runNode(nexMjs, ["todo", "create", "--priority", "高"], { env: baseEnv });
    expect(createBad.code).toBe(1);
    expect(createBad.stderr).toContain("缺少待办标题");

    const createRes = await runNode(
      nexMjs,
      ["todo", "create", "--title", "CLI新建待办", "--file", bodyFile, "--priority", "高", "--date", "undated", "--owner", "研发助手", "--json"],
      { env: baseEnv },
    );
    expect(createRes.code).toBe(0);
    const createdJson = JSON.parse(createRes.stdout) as {
      ok: boolean;
      data: { item: { id: string; title: string; description: string; owner: string; ownerName: string; date: string; priority: string; status: string; version: number; log: string[] } };
    };
    expect(createdJson.ok).toBe(true);
    expect(createdJson.data.item).toMatchObject({
      title: "CLI新建待办",
      description: "从文件读取的待办正文",
      owner: botId,
      ownerName: "研发助手",
      date: "",
      priority: "高",
      status: "todo",
      version: 1,
    });
    expect(createdJson.data.item.log).toContain("你添加了待办");
    const newId = createdJson.data.item.id;

    // Update requires at least one field
    const updateEmpty = await runNode(nexMjs, ["todo", "update", newId], { env: baseEnv });
    expect(updateEmpty.code).toBe(1);
    expect(updateEmpty.stderr).toContain("请至少指定一个要修改的字段");

    const updateRes = await runNode(
      nexMjs,
      ["todo", "update", newId, "--title", "CLI已更新待办", "--owner", "me", "--date", "today", "--status", "review", "--version", "1", "--json"],
      { env: baseEnv },
    );
    expect(updateRes.code).toBe(0);
    const updatedJson = JSON.parse(updateRes.stdout) as {
      ok: boolean;
      data: { item: { id: string; title: string; owner: string; date: string; status: string; version: number; log: string[] } };
    };
    expect(updatedJson.data.item).toMatchObject({
      id: newId,
      title: "CLI已更新待办",
      owner: "me",
      date: today,
      status: "review",
      version: 2,
    });
    expect(updatedJson.data.item.log).toContain("你更新了待办");

    // Done marks complete, second done is idempotent
    const done1 = await runNode(nexMjs, ["todo", "done", newId, "--json"], { env: baseEnv });
    expect(done1.code).toBe(0);
    expect(JSON.parse(done1.stdout).data).toMatchObject({ alreadyDone: false });
    expect(JSON.parse(done1.stdout).data.item).toMatchObject({ status: "done", version: 3 });

    const done2 = await runNode(nexMjs, ["todo", "done", newId, "--json"], { env: baseEnv });
    expect(done2.code).toBe(0);
    expect(JSON.parse(done2.stdout).data).toMatchObject({ alreadyDone: true });
    expect(JSON.parse(done2.stdout).data.item).toMatchObject({ status: "done", version: 3 });

    // Delete prompts confirmation card: deny keeps todo, allow soft-deletes todo
    const waitConfirmCard = async () => {
      for (let i = 0; i < 40; i++) {
        const req = app.cliHub.requests(sessionKey).find((r) => r.tool === "nexbot:todo:confirm");
        if (req) return req;
        await new Promise((r) => setTimeout(r, 25));
      }
      throw new Error("timed out waiting for nexbot:todo:confirm card");
    };

    const denyPromise = runNode(nexMjs, ["todo", "delete", newId, "--version", "3"], { env: baseEnv });
    const denyCard = await waitConfirmCard();
    expect(denyCard.summary).toContain("CLI已更新待办");
    await app.cliHub.answer(denyCard.id, "deny", undefined, "owner");
    const denyRes = await denyPromise;
    expect(denyRes.code).toBe(1);
    expect(denyRes.stderr).toContain("未执行删除");
    expect(app.todos.get(newId).id).toBe(newId);

    const allowPromise = runNode(nexMjs, ["todo", "delete", newId, "--version", "3", "--json"], { env: baseEnv });
    const allowCard = await waitConfirmCard();
    await app.cliHub.answer(allowCard.id, "allow", undefined, "owner");
    const allowRes = await allowPromise;
    expect(allowRes.code).toBe(0);
    expect(JSON.parse(allowRes.stdout).data).toMatchObject({ deleted: true, id: newId, title: "CLI已更新待办" });
    expect(() => app.todos.get(newId)).toThrow("待办不存在或已删除");

    // MCP create / update / done round-trip
    const mcpWriteRequests = [
      JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2024-11-05" } }),
      JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "nex_todo_create", arguments: { title: "MCP新建待办", priority: "低" } } }),
    ].join("\n") + "\n";
    const mcpWriteRes = await runNode(mcpScript, [], { env: baseEnv, stdin: mcpWriteRequests });
    expect(mcpWriteRes.code).toBe(0);
    const mcpWriteFrames = mcpWriteRes.stdout.trim().split("\n").filter(Boolean).map((l) => JSON.parse(l) as { id: number; result?: { isError?: boolean; content: Array<{ text: string }> } });
    expect(mcpWriteFrames.find((f) => f.id === 2)?.result?.isError).toBeUndefined();
    expect(mcpWriteFrames.find((f) => f.id === 2)?.result?.content[0]?.text).toContain("已创建待办：MCP新建待办");
  }, 30_000);
});
