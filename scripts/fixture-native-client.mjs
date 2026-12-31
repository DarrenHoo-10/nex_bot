// Isolated lightweight mock Core, identity and model for local web development and design previews.
// Foreground launcher: node --experimental-transform-types scripts/fixture-native-client.mjs [--web-dev] [--design] [--web-preview] [--port=N]
// Never touches user data. Owns one temp root and removes only that on exit.
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";
import { randomBytes } from "node:crypto";
import { startFakeIdentity } from "./testing/fake-identity.ts";
import { startFakeModel } from "../server/runtime/pi/p0/fake-model.ts";
import { startFakeMcp } from "./testing/fake-mcp.ts";
import { createMockCore } from "./mock-core.mjs";

const webDev = process.argv.includes("--web-dev");
const design = webDev && process.argv.includes("--design");
const web = webDev || process.argv.includes("--web-preview");
const portArg = process.argv.find((a) => a.startsWith("--port="));
const portIndex = process.argv.indexOf("--port");
const defaultPort = webDev ? 5199 : 0;
const port = Number(portArg?.slice(7) ?? (portIndex >= 0 ? process.argv[portIndex + 1] : defaultPort));
if (!Number.isInteger(port) || port < 0 || port > 65535) { console.error("Invalid --port"); process.exit(2); }

const PASSWORD = " synthetic password ";
const root = mkdtempSync(path.join(os.tmpdir(), "nex-native-fixture-"));
const identity = await startFakeIdentity();
const model = await startFakeModel();
const mcp = await startFakeMcp();

const streamQueue = [];
const DESIGN_REPLY = "好的，我先把要点理一下。\n\n这周最要紧的是**设计评审**：周五下午之前把新版会话页的截图和交互说明发出去，评审时重点看计划卡、侧栏切换和深色模式。\n\n其余几件事可以放到下周，需要我先起草评审议程吗？";
const DESIGN_MEMORIES = [
  ["设计评审会", "设计评审会每周五 15:00 开，参会人：产品、设计、前端、测试 4 人。\n会前一天把新版截图和交互说明发到群里，评审时逐项过清单。"],
  ["评审清单", "# 评审清单\n- 计划卡的批准、停止和结果行\n- 侧栏 Bot / Agent 切换\n- 深色模式对比度\n- 流式回复的光标和吐字节奏"],
  ["深色模式规范", "深色主题的完成对勾用绿色 #3dd68c，浅色主题用墨色。正文与背景的对比度不低于 4.5:1，评审时用取色器抽查。"],
];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const proxy = createServer((req, res) => {
  void (async () => {
    const chunks = [];
    for await (const c of req) chunks.push(c);
    const body = Buffer.concat(chunks);
    const chat = req.method === "POST" && req.url?.includes("/chat/completions");
    const custom = chat ? streamQueue.shift() ?? (design && !model.scripts.length ? DESIGN_REPLY : undefined) : undefined;
    if (custom) {
      if (/"stream"\s*:\s*true/.test(String(body))) {
        res.writeHead(200, { "content-type": "text/event-stream" });
        const frame = (delta, finish = null, extra = {}) =>
          res.write(`data: ${JSON.stringify({ id: "chatcmpl-native", object: "chat.completion.chunk", choices: [{ index: 0, delta, finish_reason: finish }], ...extra })}\n\n`);
        frame({ role: "assistant", content: "" });
        const chars = [...custom];
        const size = Math.max(1, Math.ceil(chars.length / 12));
        for (let i = 0; i < chars.length; i += size) {
          if (res.destroyed) return;
          frame({ content: chars.slice(i, i + size).join("") });
          await sleep(110);
        }
        frame({}, "stop", { usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 } });
        res.end("data: [DONE]\n\n");
        return;
      }
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ id: "chatcmpl-native", choices: [{ index: 0, message: { role: "assistant", content: custom }, finish_reason: "stop" }] }));
      return;
    }
    if (req.method === "POST" && model.scripts.length === 0) model.scripts.push({ kind: "openai-text", text: "收到。这是夹具模型的默认回复。" });
    const upstream = await fetch(model.origin + req.url, {
      method: req.method,
      headers: { "content-type": req.headers["content-type"] ?? "application/json" },
      ...(req.method === "POST" ? { body } : {}),
    });
    res.writeHead(upstream.status, { "content-type": upstream.headers.get("content-type") ?? "application/json" });
    res.end(Buffer.from(await upstream.arrayBuffer()));
  })().catch(() => {
    if (!res.headersSent) res.writeHead(500);
    res.end();
  });
});
await new Promise((r) => proxy.listen(0, "127.0.0.1", r));
const proxyOrigin = `http://127.0.0.1:${proxy.address().port}`;

let token = "synthetic-native-bootstrap";
let core;
let ui;
let closed = false;

async function cleanup() {
  if (closed) return;
  closed = true;
  for (const step of [
    () => ui?.close(),
    () => core?.close(),
    () => mcp.close(),
    () => new Promise((r) => { proxy.close(r); proxy.closeAllConnections(); }),
    () => model.close(),
    () => identity.close(),
  ]) {
    await Promise.resolve().then(step).catch(() => {});
  }
  if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith("nex-native-fixture-")) {
    console.error("Refusing unsafe cleanup of " + root);
    return;
  }
  rmSync(root, { recursive: true, force: true });
}
const die = async (code) => { await cleanup(); process.exit(code); };
process.on("SIGINT", () => void die(0));
process.on("SIGTERM", () => void die(0));

try {
  core = await createMockCore({
    dir: path.join(root, "core"),
    token,
    uiDir: path.resolve("dist-personal/server/ui"),
    identity: { fixtureOrigin: identity.origin },
    host: "127.0.0.1",
    port,
  });
} catch (error) {
  console.error("Mock Core failed to start: " + (error instanceof Error ? error.message : error));
  await die(1);
}

async function raw(route, data, auth = token, cookie) {
  const response = await fetch(core.origin + "/api/" + route, {
    headers: {
      ...(auth ? { Authorization: `Bearer ${auth}` } : {}),
      ...(cookie ? { Cookie: cookie } : {}),
      "Content-Type": "application/json",
    },
    ...(data ? { method: "POST", body: JSON.stringify(data) } : {}),
  });
  const value = await response.json().catch(() => ({}));
  if (!response.ok) throw new Error(`${route}: ${response.status} ${value.error ?? ""}`);
  return value;
}
const api = (route, data) => raw(route, data);

try {
  const bootstrap = await fetch(core.origin + "/api/session", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ token }) });
  const cookie = bootstrap.headers.get("set-cookie").split(";", 1)[0];
  const transaction = await raw("auth/start", { account: "owner@example.test", name: "fixture-controller" }, null, cookie);
  token = (await raw("auth/respond", { ...transaction, password: PASSWORD }, null, cookie)).token;
  await api("config", { provider: "openai", endpoint: proxyOrigin + "/v1", model: "fixture-model", apiKey: "synthetic-only" });
  const assistant = await api("bots", { name: "工作助手", instructions: "整理信息、调用工具，帮助你推进每天的工作。" });
  const research = await api("bots", { name: "研究伙伴", instructions: "关注问题的依据，整理资料和研究结论。" });
  if (design) {
    for (const [title, content] of DESIGN_MEMORIES) core.store.seedMemory(assistant.id, title, content, "bot");
    core.store.seedMemory(research.id, "访谈记录要点", "5 位用户里有 3 位希望在回复下面直接看到依据；2 位觉得计划卡太长，想默认折叠。", "bot");
    core.store.seedMemory(assistant.id, "团队周会安排", "周一 10:00 例会，每人 3 分钟同步本周重点；有阻塞的事项会后单独约。", "workspace");
    for (const bot of (await api("state")).bots) await api("bots/approval-mode", { id: bot.id, mode: "standard", version: Number(bot.approval_setting_version ?? 0) });
    core.store.seedMessage(research.id, "assistant", "两份访谈记录已经整理好了。");
    core.store.seedMessage(assistant.id, "user", "帮我整理一下今天的工作安排。");
    core.store.seedMessage(assistant.id, "assistant", "上午先看访谈记录，下午留给设计评审。\n\n1. **10:00** 整理用户反馈，标出需要复核的问题。\n2. **14:30** 评审新版会话页。\n3. **16:00** 把结论发给设计团队。");
  }
  if (webDev) {
    const { mountDevUi } = await import("./nexbot-dev-ui.mjs");
    ui = await mountDevUi(core, design ? token : undefined);
  }
} catch (error) {
  console.error("Fixture setup failed: " + (error instanceof Error ? error.message : error));
  await die(1);
}

const bots = async () => (await api("state")).bots;
async function botByName(name) {
  const found = (await bots()).find((b) => b.name === name || b.id === name);
  if (!found) throw new Error("No such agent: " + name);
  return found;
}
async function sendInput(name, text) {
  const bot = await botByName(name);
  return api("agents/input", { botId: bot.id, text, clientId: randomBytes(16).toString("hex") });
}

if (!web) {
  try {
    await sendInput("工作助手", "你好，请做个自我介绍。");
    await sendInput("研究伙伴", "你好，今天有什么研究计划？");
  } catch (error) {
    console.error("Seed history failed: " + (error instanceof Error ? error.message : error));
  }
}

if (design) {
  if (process.env.NEXBOT_PREVIEW_GATE === "1") console.log(`DESIGN_COOKIE nex-design-${new URL(core.origin).port}=${token}`);
  console.log(`NexBot · ${core.origin}/preview\nNexAgent · ${core.origin}/preview/agent\nLocal design preview with synthetic data. Type quit to stop.`);
} else if (web) {
  console.log(`NexBot · ${core.origin}/#token=${encodeURIComponent(token)}\nLocal fixture account and model. Type quit to stop.`);
} else {
  console.log(`
==== NexBot local mock fixture ====
Core origin : ${core.origin}
Account     : owner@example.test
Password    : ${JSON.stringify(PASSWORD)}
Agents      : 工作助手, 研究伙伴
Fake MCP    : ${mcp.origin}/mcp
Temp dir    : ${root}
PID         : ${process.pid}
Commands (stdin): reply <text> | devices | clear-scripts | web-url | send <agent> <text> | history <agent> <n> |
                  revoke-others | memory <agent> <title> | <content> | routine <agent> <name> | status | quit
===================================`);
}

async function status() {
  const s = await api("state");
  const clients = await api("clients");
  console.log(JSON.stringify({
    bots: s.bots.map((b) => ({ id: b.id, name: b.name })),
    sessions: clients.sessions.map((c) => ({ id: c.session_id, name: c.name, current: c.session_id === clients.currentSessionId })),
    pendingStreamedReplies: streamQueue.length,
    queuedModelScripts: model.scripts.length,
    sync: s.sync,
  }, null, 1));
}

async function command(line) {
  const [cmd, ...rest] = line.trim().split(/\s+/);
  if (!cmd) return;
  if (cmd === "reply") {
    const arg = line.trim().slice(cmd.length).trim().replaceAll("\\n", "\n");
    if (!arg) throw new Error("usage: reply <text>");
    streamQueue.push(arg);
    console.log("OK next model reply streams: " + arg);
  } else if (cmd === "devices") {
    const s = await api("state");
    const online = new Set(s.onlineDevices ?? []);
    console.log(JSON.stringify({
      devices: (s.devices ?? []).map((d) => ({ id: d.id, name: d.name, status: d.status, online: online.has(d.id) })),
    }, null, 1));
  } else if (cmd === "clear-scripts") {
    const dropped = model.scripts.length;
    model.scripts.length = 0;
    streamQueue.length = 0;
    console.log(`OK cleared ${dropped} queued model turn(s)`);
  } else if (cmd === "web-url") {
    console.log(`web ${core.origin}/#token=${encodeURIComponent(token)}`);
  } else if (cmd === "send") {
    const name = rest[0];
    const text = rest.slice(1).join(" ");
    if (!name || !text) throw new Error("usage: send <agent> <text>");
    const r = await sendInput(name, text);
    console.log("OK sent " + JSON.stringify(r));
  } else if (cmd === "history") {
    const name = rest[0];
    const n = Number(rest[1]);
    if (!name || !(n > 0 && n <= 200)) throw new Error("usage: history <agent> <n<=200>");
    for (let i = 1; i <= n; i++) await sendInput(name, `历史消息 ${i}`);
    console.log(`OK ${n} turns added`);
  } else if (cmd === "revoke-others") {
    const { sessions, currentSessionId } = await api("clients");
    let count = 0;
    for (const s of sessions) {
      if (s.session_id !== currentSessionId && !s.revoked_at) {
        await api("clients/revoke", { sessionId: s.session_id });
        count++;
      }
    }
    console.log(`OK revoked ${count} other session(s)`);
  } else if (cmd === "memory") {
    const m = line.trim().slice(cmd.length).trim().match(/^(\S+)\s+(.+?)\s*\|\s*(.+)$/);
    if (!m) throw new Error("usage: memory <agent> <title> | <content>");
    const bot = await botByName(m[1]);
    const r = await api("memory", { botId: bot.id, title: m[2], content: m[3], scope: "bot", expectedVersion: 0 });
    console.log("OK memory " + JSON.stringify(r));
  } else if (cmd === "routine") {
    const name = rest.slice(1).join(" ");
    if (!rest[0] || !name) throw new Error("usage: routine <agent> <name>");
    const bot = await botByName(rest[0]);
    const r = await api("routines", { botId: bot.id, name, prompt: `请完成例行任务：${name}`, scheduleKind: "daily", localTime: "09:00", timeZone: Intl.DateTimeFormat().resolvedOptions().timeZone });
    console.log("OK routine " + JSON.stringify(r));
  } else if (cmd === "status") {
    await status();
  } else if (cmd === "quit" || cmd === "exit") {
    await die(0);
  } else {
    console.log("Unknown command: " + cmd);
  }
}

const rl = readline.createInterface({ input: process.stdin });
let chain = Promise.resolve();
rl.on("line", (line) => { chain = chain.then(() => command(line)).catch((e) => console.log("ERR " + (e instanceof Error ? e.message : e))); });
rl.on("close", () => { chain = chain.then(() => new Promise(() => {})); setInterval(() => {}, 1 << 30); });
