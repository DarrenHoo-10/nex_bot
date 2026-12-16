// Isolated Core, identity and model for local web development and native client verification.
// Foreground launcher: node --experimental-strip-types scripts/fixture-native-client.mjs [--port=N]
// Never touches user data. Owns one temp root and removes only that on exit.
import { mkdtempSync, existsSync, readFileSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";
import { randomBytes } from "node:crypto";
import { pathToFileURL } from "node:url";
import { startFakeIdentity } from "../server/personal-os/testing/fake-identity.ts";
import { startFakeModel } from "../server/runtime/pi/p0/fake-model.ts";
import { startFakeMcp } from "../server/personal-os/testing/fake-mcp.ts";

const webDev = process.argv.includes("--web-dev");
const web = webDev || process.argv.includes("--web-preview");
const coreEntry = path.resolve(webDev ? "server/personal-os/index.ts" : "dist-personal/server/core/index.js");
if (!existsSync(coreEntry)) { console.error("dist-personal/server/core/index.js is missing. Run `pnpm build:core` first."); process.exit(2); }
const portArg = process.argv.find((a) => a.startsWith("--port="));
const portIndex = process.argv.indexOf("--port");
const defaultPort = webDev ? 5199 : 0;
const port = Number(portArg?.slice(7) ?? (portIndex >= 0 ? process.argv[portIndex + 1] : defaultPort));
if (!Number.isInteger(port) || port < 0 || port > 65535) { console.error("Invalid --port"); process.exit(2); }

const PASSWORD = " synthetic password ";
const root = mkdtempSync(path.join(os.tmpdir(), "nex-native-fixture-"));
const { createPersonalApp } = await import(pathToFileURL(coreEntry).href);
const identity = await startFakeIdentity();
const model = await startFakeModel();
const mcp = await startFakeMcp();

// Thin proxy in front of the fake model so `reply` can stream slowly in many deltas.
const streamQueue = [];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
// The request body is already consumed (Node then marks `req` destroyed), so only the response tells us the client left.
const waitTurnDelay = (ms, res) => new Promise((resolve) => {
  const done = () => { clearTimeout(timer); res.off("close", done); resolve(); };
  const timer = setTimeout(done, ms);
  res.once("close", done);
});
const proxy = createServer((req, res) => { void (async () => {
  const chunks = []; for await (const c of req) chunks.push(c);
  const body = Buffer.concat(chunks);
  const custom = req.method === "POST" && req.url.includes("/chat/completions") ? streamQueue.shift() : undefined;
  if (custom) {
    res.writeHead(200, { "content-type": "text/event-stream" });
    const frame = (delta, finish = null, extra = {}) => res.write(`data: ${JSON.stringify({ id: "chatcmpl-native", object: "chat.completion.chunk", choices: [{ index: 0, delta, finish_reason: finish }], ...extra })}\n\n`);
    frame({ role: "assistant", content: "" });
    const chars = [...custom]; const size = Math.max(1, Math.ceil(chars.length / 12));
    for (let i = 0; i < chars.length; i += size) { if (res.destroyed) return; frame({ content: chars.slice(i, i + size).join("") }); await sleep(450); }
    frame({}, "stop", { usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 } });
    res.end("data: [DONE]\n\n"); return;
  }
  if (req.method === "POST" && req.url.includes("/chat/completions") && model.scripts.length > 0) {
    const delayMs = model.scripts[0]?.delayMs;
    if (typeof delayMs === "number" && delayMs > 0) {
      await waitTurnDelay(delayMs, res);
      if (res.destroyed) return;
    }
  }
  if (req.method === "POST" && model.scripts.length === 0) model.scripts.push({ kind: "openai-text", text: "收到。这是夹具模型的默认回复。" });
  const upstream = await fetch(model.origin + req.url, { method: req.method, headers: { "content-type": req.headers["content-type"] ?? "application/json" }, ...(req.method === "POST" ? { body } : {}) });
  res.writeHead(upstream.status, { "content-type": upstream.headers.get("content-type") ?? "application/json" });
  res.end(Buffer.from(await upstream.arrayBuffer()));
})().catch(() => { if (!res.headersSent) res.writeHead(500); res.end(); }); });
await new Promise((r) => proxy.listen(0, "127.0.0.1", r));
const proxyOrigin = `http://127.0.0.1:${proxy.address().port}`;

let token = "synthetic-native-bootstrap", core, ui;
let closed = false;
async function cleanup() {
  if (closed) return; closed = true;
  for (const step of [() => ui?.close(), () => core?.close(), () => mcp.close(), () => new Promise((r) => { proxy.close(r); proxy.closeAllConnections(); }), () => model.close(), () => identity.close()]) await Promise.resolve().then(step).catch(() => {});
  if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith("nex-native-fixture-")) { console.error("Refusing unsafe cleanup of " + root); return; }
  rmSync(root, { recursive: true, force: true });
}
const die = async (code) => { await cleanup(); process.exit(code); };
process.on("SIGINT", () => void die(0)); process.on("SIGTERM", () => void die(0));

try {
  core = await createPersonalApp({
    dir: path.join(root, "core"), key: randomBytes(32), token,
    uiDir: path.resolve("dist-personal/server/ui"), memoryRuntime: false,
    identity: { fixtureOrigin: identity.origin }, host: "127.0.0.1", port, strictPort: Boolean(port),
    ...(web ? { hostDevice: false, modelCatalog: { fetchDisabled: true } } : {}),
  });
  if (webDev) {
    const { mountDevUi } = await import("./nexbot-dev-ui.mjs");
    ui = await mountDevUi(core);
  }
} catch (error) { console.error("Core failed to start: " + (error instanceof Error ? error.message : error)); await die(1); }

async function raw(route, data, auth = token, cookie) {
  const response = await fetch(core.origin + "/api/" + route, { headers: { ...(auth ? { Authorization: `Bearer ${auth}` } : {}), ...(cookie ? { Cookie: cookie } : {}), "Content-Type": "application/json" }, ...(data ? { method: "POST", body: JSON.stringify(data) } : {}) });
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
  await api("bots", { name: "工作助手", instructions: "整理信息、调用工具，帮助你推进每天的工作。" });
  await api("bots", { name: "研究伙伴", instructions: "关注问题的依据，整理资料和研究结论。" });
} catch (error) { console.error("Fixture setup failed: " + (error instanceof Error ? error.message : error)); await die(1); }

const bots = async () => (await api("state")).bots;
async function botByName(name) { const found = (await bots()).find((b) => b.name === name || b.id === name); if (!found) throw new Error("No such agent: " + name); return found; }
async function settle(timeout = 30_000) {
  const end = Date.now() + timeout;
  while (Date.now() < end) { await sleep(150); const s = await api("state"); if (!(s.tasks ?? []).some((t) => !t.ended_at) && !(s.approvals ?? []).length) return; }
  throw new Error("Timed out waiting for tasks to settle");
}
async function sendInput(name, text) { const bot = await botByName(name); return api("agents/input", { botId: bot.id, text, clientId: randomBytes(16).toString("hex") }); }

if (!web) {
  try { await sendInput("工作助手", "你好，请做个自我介绍。"); await settle(); await sendInput("研究伙伴", "你好，今天有什么研究计划？"); await settle(); }
  catch (error) { console.error("Seed history failed: " + (error instanceof Error ? error.message : error)); }
}

if (web) {
  console.log(`NexBot · ${core.origin}/#token=${encodeURIComponent(token)}\nLocal fixture account and model. Type quit to stop.`);
} else console.log(`
==== NexBot native-client fixture ====
Core origin : ${core.origin}
Account     : owner@example.test
Password    : ${JSON.stringify(PASSWORD)}   (leading and trailing spaces are intentional)
2nd account : other@example.test (same password). Plain createPersonalApp has no accountWorkspaces mode,
              so Core is bound to the owner identity; expect other@ to be refused at auth/respond.
Agents      : 工作助手, 研究伙伴 (each has seeded history)
Fake MCP    : ${mcp.origin}/mcp   (add it as a connector and test; tools: echo, private_tool; tools: echo, private_tool. SSE transport: ${mcp.origin}/sse)
Model       : configured (state.config present)
Temp dir    : ${root}
PID         : ${process.pid}
Commands (stdin): reply <text> | approval | devices | computer-on | computer-script <agent> <deviceName|"device name"> <jsonPath> | clear-scripts | preview-status | web-url |
                  device-exec <deviceName|"device name"> <command> | send <agent> <text> | history <agent> <n> | revoke-others | forget <agent> |
                  memory <agent> <title> | <content> | routine <agent> <name> | peer | status | quit
Ctrl-C or "quit" stops everything and removes only the temp dir.
======================================`);

async function status() {
  const s = await api("state"), clients = await api("clients");
  console.log(JSON.stringify({ bots: s.bots.map((b) => ({ id: b.id, name: b.name })), pendingApprovals: (s.approvals ?? []).map((a) => ({ id: a.id, hash: a.argument_hash, tool: a.tool_name, botId: a.bot_id, taskId: a.task_id })), sessions: clients.sessions.map((c) => ({ id: c.session_id, name: c.name, current: c.session_id === clients.currentSessionId })), pendingStreamedReplies: streamQueue.length, queuedModelScripts: model.scripts.length, sync: s.sync }, null, 1));
}
async function command(line) {
  const [cmd, ...rest] = line.trim().split(/\s+/);
  if (!cmd) return;
  // A literal \n in the argument becomes a line break, so Markdown lists can be scripted from one stdin line.
  if (cmd === "reply") { const arg = line.trim().slice(cmd.length).trim().replaceAll("\\n", "\n"); if (!arg) throw new Error("usage: reply <text>"); streamQueue.push(arg); console.log("OK next model reply streams: " + arg); }
  else if (cmd === "approval") {
    const host = (await api("state")).hostDeviceId; if (!host) throw new Error("No host device");
    model.scripts.push({ kind: "openai-tool", calls: [{ id: "fixture-" + randomBytes(4).toString("hex"), name: "broker", args: JSON.stringify({ action: "device.exec", risk: "dangerous", riskReason: "夹具审批验证", deviceId: host, command: "echo fixture-approved" }) }] }, { kind: "openai-text", text: "审批后命令已完成。" });
    console.log("OK next model turn requests an approval-gated device.exec on the host device. Now `send <agent> <text>`.");
  }
  else if (cmd === "devices") {
    const s = await api("state"), online = new Set(s.onlineDevices ?? []);
    console.log(JSON.stringify({
      hostDeviceId: s.hostDeviceId ?? null,
      node: s.node ? { computer: s.node.computer, computerSupported: s.node.computerSupported, connected: s.node.connected, hosted: s.node.hosted } : null,
      devices: (s.devices ?? []).map((d) => {
        let caps = [];
        try { caps = JSON.parse(String(d.capabilities_json ?? "[]")); } catch { caps = []; }
        return {
          id: d.id,
          name: d.name,
          status: d.status,
          online: online.has(d.id),
          isHost: d.id === s.hostDeviceId,
          computer: Array.isArray(caps) && caps.includes("device.computer"),
          computerPreview: Boolean(core.gateway?.supportsComputerPreview?.(d.id)),
        };
      }),
    }, null, 1));
  }
  else if (cmd === "clear-scripts") {
    // A stopped run leaves its remaining scripted turns queued; drop them before the next scripted run.
    const dropped = model.scripts.length; model.scripts.length = 0; streamQueue.length = 0;
    console.log(`OK cleared ${dropped} queued model turn(s)`);
  }
  // The built web UI (dist-personal/server/ui) signs in from this link; this mode also keeps the host device.
  else if (cmd === "web-url") console.log(`web ${core.origin}/#token=${encodeURIComponent(token)}`);
  else if (cmd === "preview-status") {
    console.log("preview " + JSON.stringify({ viewers: core.computerPreview?.size ?? 0, streams: core.computerPreview?.activeStreams ?? 0, droppedFromDevice: core.gateway?.droppedPreviewMessages ?? 0, droppedBackpressure: core.computerPreview?.droppedBackpressureFrames ?? 0 }));
  }
  else if (cmd === "computer-on") {
    const before = await api("state");
    if (before.node?.hosted) throw new Error("host device is disabled in --web-dev/--web-preview mode");
    await api("node", { computer: true });
    const deadline = Date.now() + 5_000;
    let latest = await api("state");
    while (Date.now() < deadline) {
      const hostId = latest.hostDeviceId;
      const hostDev = (latest.devices ?? []).find((d) => d.id === hostId);
      let caps = [];
      try { caps = JSON.parse(String(hostDev?.capabilities_json ?? "[]")); } catch { caps = []; }
      if (hostId && (latest.onlineDevices ?? []).includes(hostId) && Array.isArray(caps) && caps.includes("device.computer")) break;
      await sleep(100);
      latest = await api("state");
    }
    const hostId = latest.hostDeviceId ?? null;
    console.log("OK host computer enabled: " + JSON.stringify({
      hostDeviceId: hostId,
      computer: Boolean(latest.node?.computer),
      computerSupported: Boolean(latest.node?.computerSupported),
      connected: Boolean(latest.node?.connected),
      online: Boolean(hostId && (latest.onlineDevices ?? []).includes(hostId)),
      computerPreview: Boolean(hostId && core.gateway?.supportsComputerPreview?.(hostId)),
    }));
  }
  else if (cmd === "computer-script") {
    const parsed = line.trim().slice(cmd.length).trim().match(/^(?:"([^"]+)"|(\S+))\s+(?:"([^"]+)"|(\S+))\s+(.+)$/);
    if (!parsed) throw new Error('usage: computer-script <agent> <deviceName | "device name" | host> <jsonPath>');
    const agentName = parsed[1] ?? parsed[2];
    const deviceName = parsed[3] ?? parsed[4];
    let jsonPath = parsed[5].trim();
    if ((jsonPath.startsWith('"') && jsonPath.endsWith('"')) || (jsonPath.startsWith("'") && jsonPath.endsWith("'"))) {
      jsonPath = jsonPath.slice(1, -1);
    }
    const bot = await botByName(agentName);
    const s = await api("state");
    const bound = (s.devices ?? []).filter((d) => d.status === "bound");
    let matches = bound.filter((d) => d.name === deviceName);
    if (matches.length === 0 && deviceName === "host" && s.hostDeviceId) {
      matches = bound.filter((d) => d.id === s.hostDeviceId);
    }
    if (matches.length === 0) {
      matches = bound.filter((d) => d.id === deviceName);
    }
    if (matches.length !== 1) throw new Error(`expected one bound device named ${JSON.stringify(deviceName)}, found ${matches.length}`);
    const device = matches[0];
    const raw = JSON.parse(readFileSync(path.resolve(jsonPath), "utf8"));
    if (!Array.isArray(raw) || raw.length === 0) throw new Error("computer-script JSON must be a non-empty array of {operation, parameters?, delayMs?}");
    const steps = raw.map((entry, idx) => {
      if (!entry || typeof entry !== "object" || Array.isArray(entry)) throw new Error(`step[${idx}] must be an object`);
      if (typeof entry.operation !== "string" || !entry.operation.trim()) throw new Error(`step[${idx}].operation must be a non-empty string`);
      if (entry.parameters !== undefined && (!entry.parameters || typeof entry.parameters !== "object" || Array.isArray(entry.parameters))) {
        throw new Error(`step[${idx}].parameters must be an object`);
      }
      if (entry.delayMs !== undefined && (typeof entry.delayMs !== "number" || !Number.isFinite(entry.delayMs) || entry.delayMs < 0)) {
        throw new Error(`step[${idx}].delayMs must be a non-negative number`);
      }
      if (entry.risk !== undefined && entry.risk !== "standard" && entry.risk !== "dangerous") {
        throw new Error(`step[${idx}].risk must be "standard" or "dangerous"`);
      }
      if (entry.riskReason !== undefined && typeof entry.riskReason !== "string") {
        throw new Error(`step[${idx}].riskReason must be a string`);
      }
      return entry;
    });
    let pendingDelayMs = 0;
    for (const step of steps) {
      const callArgs = {
        deviceId: device.id,
        operation: step.operation.trim(),
        ...(step.parameters !== undefined ? { parameters: step.parameters } : {}),
        ...(step.risk !== undefined ? { risk: step.risk } : {}),
        ...(step.riskReason !== undefined ? { riskReason: step.riskReason } : {}),
      };
      model.scripts.push({
        kind: "openai-tool",
        ...(pendingDelayMs > 0 ? { delayMs: pendingDelayMs } : {}),
        calls: [{ id: "fixture-cu-" + randomBytes(4).toString("hex"), name: "computer_use", args: JSON.stringify(callArgs) }],
      });
      pendingDelayMs = typeof step.delayMs === "number" && step.delayMs > 0 ? step.delayMs : 0;
    }
    model.scripts.push({
      kind: "openai-text",
      ...(pendingDelayMs > 0 ? { delayMs: pendingDelayMs } : {}),
      text: `已完成 ${steps.length} 步电脑操作。`,
    });
    let caps = [];
    try { caps = JSON.parse(String(device.capabilities_json ?? "[]")); } catch { caps = []; }
    const warn = Array.isArray(caps) && caps.includes("device.computer")
      ? ""
      : device.id === s.hostDeviceId
        ? " (WARNING: host device does not have device.computer enabled yet; run `computer-on` first)"
        : " (WARNING: device does not currently declare device.computer)";
    console.log(`OK queued ${steps.length} computer_use step(s) for ${bot.name} on ${device.name} (${device.id}). Now \`send ${bot.name} <text>\`.${warn}`);
  }
  else if (cmd === "device-exec") {
    const parsed = line.trim().slice(cmd.length).trim().match(/^(?:"([^"]+)"|(\S+))\s+(.+)$/);
    if (!parsed) throw new Error('usage: device-exec <deviceName | "device name"> <command>');
    const name = parsed[1] ?? parsed[2], shell = parsed[3];
    const s = await api("state"), matches = (s.devices ?? []).filter((d) => d.name === name && d.status === "bound");
    if (matches.length !== 1) throw new Error(`expected one bound device named ${JSON.stringify(name)}, found ${matches.length}`);
    model.scripts.push({ kind: "openai-tool", calls: [{ id: "fixture-" + randomBytes(4).toString("hex"), name: "broker", args: JSON.stringify({ action: "device.exec", risk: "dangerous", riskReason: "夹具审批验证", deviceId: matches[0].id, command: shell }) }] }, { kind: "openai-text", text: "审批后命令已完成。" });
    console.log(`OK next model turn requests an approval-gated device.exec on ${name} (${matches[0].id}): ${shell}. Now \`send <agent> <text>\`.`);
  }
  else if (cmd === "send") { const name = rest[0], text = rest.slice(1).join(" "); if (!name || !text) throw new Error("usage: send <agent> <text>"); const r = await sendInput(name, text); console.log("OK sent " + JSON.stringify(r)); }
  else if (cmd === "history") { const name = rest[0], n = Number(rest[1]); if (!name || !(n > 0 && n <= 200)) throw new Error("usage: history <agent> <n<=200>"); for (let i = 1; i <= n; i++) { await sendInput(name, `历史消息 ${i}`); await settle(); } console.log(`OK ${n} turns added`); }
  else if (cmd === "revoke-others") {
    const { sessions, currentSessionId } = await api("clients"); let count = 0;
    for (const s of sessions) if (s.session_id !== currentSessionId && !s.revoked_at) { await api("clients/revoke", { sessionId: s.session_id }); count++; }
    console.log(`OK revoked ${count} other session(s)`);
  }
  else if (cmd === "forget") { const bot = await botByName(rest[0] ?? ""); const preview = await api("memory/forget-preview", { botId: bot.id }).catch((e) => ({ error: e.message })); console.log("forget preview (no mutation): " + JSON.stringify(preview).slice(0, 400)); }
  else if (cmd === "memory") {
    const m = line.trim().slice(cmd.length).trim().match(/^(\S+)\s+(.+?)\s*\|\s*(.+)$/); if (!m) throw new Error("usage: memory <agent> <title> | <content>");
    const bot = await botByName(m[1]); const r = await api("memory", { botId: bot.id, title: m[2], content: m[3], scope: "bot", expectedVersion: 0 }); console.log("OK memory " + JSON.stringify(r));
  }
  else if (cmd === "routine") {
    const name = rest.slice(1).join(" "); if (!rest[0] || !name) throw new Error("usage: routine <agent> <name>");
    const bot = await botByName(rest[0]); const r = await api("routines", { botId: bot.id, name, prompt: `请完成例行任务：${name}`, scheduleKind: "daily", localTime: "09:00", timeZone: Intl.DateTimeFormat().resolvedOptions().timeZone });
    console.log("OK routine " + JSON.stringify(r));
  }
  else if (cmd === "peer") {
    const peer = await botByName("研究伙伴");
    model.scripts.push({ kind: "openai-tool", calls: [{ id: "fixture-" + randomBytes(4).toString("hex"), name: "broker", args: JSON.stringify({ action: "agent.delegate", botId: peer.id, message: "请简短说明你今天的研究重点。" }) }] }, { kind: "openai-text", text: "已联系研究伙伴。" });
    console.log("OK next model turn makes 工作助手 delegate to 研究伙伴 (agent.delegate). Now `send 工作助手 <text>`.");
  }
  else if (cmd === "status") await status();
  else if (cmd === "quit" || cmd === "exit") await die(0);
  else console.log("Unknown command: " + cmd);
}
const rl = readline.createInterface({ input: process.stdin });
let chain = Promise.resolve();
rl.on("line", (line) => { chain = chain.then(() => command(line)).catch((e) => console.log("ERR " + (e instanceof Error ? e.message : e))); });
// Piped stdin that ends (not a TTY) must not tear the fixture down; stay attached until signal or `quit`.
rl.on("close", () => { chain = chain.then(() => new Promise(() => {})); setInterval(() => {}, 1 << 30); });
