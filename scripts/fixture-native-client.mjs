// Isolated Core, identity and model for local web development and native client verification.
// Foreground launcher: node --experimental-strip-types scripts/fixture-native-client.mjs [--port=N]
// Never touches user data. Owns one temp root and removes only that on exit.
import { mkdtempSync, existsSync, readFileSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { pathToFileURL } from "node:url";
import { startFakeIdentity } from "../server/personal-os/testing/fake-identity.ts";
import { startFakeModel } from "../server/runtime/pi/p0/fake-model.ts";
import { startFakeMcp } from "../server/personal-os/testing/fake-mcp.ts";

const webDev = process.argv.includes("--web-dev");
const design = webDev && process.argv.includes("--design");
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
const DESIGN_REPLY = "好的，我先把要点理一下。\n\n这周最要紧的是**设计评审**：周五下午之前把新版会话页的截图和交互说明发出去，评审时重点看计划卡、侧栏切换和深色模式。\n\n其余几件事可以放到下周，需要我先起草评审议程吗？";
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
// The request body is already consumed (Node then marks `req` destroyed), so only the response tells us the client left.
const waitTurnDelay = (ms, res) => new Promise((resolve) => {
  const done = () => { clearTimeout(timer); res.off("close", done); resolve(); };
  const timer = setTimeout(done, ms);
  res.once("close", done);
});
// Design preview: asking to move a meeting runs a whole NexBot plan (plan.propose, then plan.update
// step by step once approved), paced so each step can be watched.
const PLAN_REQUEST = /挪|改到|改期/;
const PLAN_STEPS = ["查看 4 位参会人的日历", "修改日程\n12月18日 周五 15:00 → 12月21日 周一 10:00", "给参会人发更新通知", "同步到你的待办"];
const PLAN_NOTES = ["4 人都有空", "已改到周一 10:00", "已通知 4 人", "已加进下周一"];
function paced(script, ms) { return Object.defineProperty(script, "waitFor", { get: () => sleep(ms), enumerable: true }); }
function planRun() {
  const call = (args) => [{ id: "plan-" + randomBytes(4).toString("hex"), name: "broker", args: JSON.stringify(args) }];
  const steps = (done) => PLAN_STEPS.map((text, index) => ({ text, done: index < done }));
  return [
    { kind: "openai-tool", text: "下周一上午 10 点 4 个人都有空。改期会给参会人发更新通知，按这个计划来：",
      calls: call({ action: "plan.propose", title: "把设计评审会改到下周一 10:00", steps: steps(0), note: "批准前不会改动日历" }) },
    ...PLAN_STEPS.map((_, index) => paced({ kind: "openai-tool", calls: call({ action: "plan.update", steps: steps(index + 1), note: PLAN_NOTES[index],
      ...(index === PLAN_STEPS.length - 1 ? { summary: "已改到 12月21日 周一 10:00，已通知 4 人" } : {}) }) }, 1700)),
    paced({ kind: "openai-text", text: "改好了：设计评审会挪到 **12月21日 周一 10:00**，4 位参会人都收到了更新通知，待办也同步了。" }, 900),
  ];
}
// Asking to delete the seeded skill raises a tool approval (skill.delete waits in standard mode).
const DELETE_REQUEST = /删掉|删除/;
const DESIGN_SKILL = "design-weekly-report";
const designBots = [];
// Put the skill back on every ask, so the approval can be tried again after an approved delete.
function seedDesignSkill() {
  for (const botId of designBots) core.store.run("INSERT OR REPLACE INTO bot_skills(id,bot_id,title,content,version) VALUES(?,?,?,?,1)", DESIGN_SKILL, botId, "周报整理", "每周五把本周完成的事整理成周报。");
}
function deleteRun() {
  seedDesignSkill();
  return [
    { kind: "openai-tool", text: "删除前需要你确认一下：", calls: [{ id: "skill-" + randomBytes(4).toString("hex"), name: "broker", args: JSON.stringify({ action: "skill.delete", skillId: DESIGN_SKILL, expectedVersion: 1 }) }] },
    paced({ kind: "openai-text", text: "好的，已按你的选择处理。" }, 400),
  ];
}
// Asking what was decided before looks it up in memory, so the reply carries reference cards (§9.6).
const LOOKUP_REQUEST = /上次|记得|之前|查一下/;
const DESIGN_MEMORIES = [
  ["设计评审会", "设计评审会每周五 15:00 开，参会人：产品、设计、前端、测试 4 人。\n会前一天把新版截图和交互说明发到群里，评审时逐项过清单。"],
  ["评审清单", "# 评审清单\n- 计划卡的批准、停止和结果行\n- 侧栏 Bot / Agent 切换\n- 深色模式对比度\n- 流式回复的光标和吐字节奏"],
  ["深色模式规范", "深色主题的完成对勾用绿色 #3dd68c，浅色主题用墨色。正文与背景的对比度不低于 4.5:1，评审时用取色器抽查。"],
];
function lookupRun() {
  return [
    { kind: "openai-tool", text: "我翻一下之前的记录。", calls: [{ id: "look-" + randomBytes(4).toString("hex"), name: "broker", args: JSON.stringify({ action: "memory.search", query: "评审" }) }] },
    paced({ kind: "openai-text", text: "上次定的是：设计评审会**每周五 15:00** 开，产品、设计、前端、测试 4 人参加，会前一天把截图和交互说明发到群里。清单上各项的进度：\n\n| 评审项 | 负责人 | 状态 | 备注 |\n|---|---|---|---|\n| 计划卡 | 设计 | 已定稿 | 批准、停止和结果行 |\n| 侧栏切换 | 前端 | 评审中 | Bot / Agent 两栏 |\n| 深色模式对比度 | 测试 | 待抽查 | 不低于 4.5:1 |\n| 流式光标 | 前端 | 已定稿 | 停顿后闪两下消失 |" }, 300),
  ];
}
// Operating the computer shows its latest screen in the reply (§11.8). The preview has no device, so the
// turn makes one harmless call and its device.computer calls, with drawn screens, are written beside it.
const COMPUTER_REQUEST = /在电脑上/;
function computerRun() {
  return [
    { kind: "openai-tool", text: "我在电脑上打开看看。", calls: [{ id: "pc-" + randomBytes(4).toString("hex"), name: "broker", args: JSON.stringify({ action: "todo.list" }) }] },
    paced({ kind: "openai-text", text: "打开了访谈记录。第 3 位用户的原话是：「回复下面直接给我看依据，我就不用再去翻聊天记录了。」" }, 300),
  ];
}
const QUOTES = ["想在手机上也能看到计划进度。", "希望能一键把结论发到群里。", "回复下面直接给我看依据，我就不用再去翻聊天记录了。", "计划卡太长了，默认折叠会更好。", "深色模式下对勾看不太清。"];
function screenSvg(stage) {
  const font = "font-family=\"-apple-system, 'PingFang SC', 'Microsoft YaHei', sans-serif\"";
  const rows = QUOTES.map((quote, index) => {
    const y = 236 + index * 92, hit = stage === 2 && index === 2;
    return `${hit ? `<rect x="214" y="${y - 30}" width="852" height="74" rx="10" fill="#fff1b8"/>` : ""}<text x="232" y="${y}" ${font} font-size="15" font-weight="600" fill="#6b6a63">第 ${index + 1} 位用户</text><text x="232" y="${y + 28}" ${font} font-size="18" fill="#1a1a17">${quote}</text>`;
  }).join("");
  const cursor = [[700, 150], [520, 448], [760, 448]][stage];
  return `<svg xmlns="http://www.w3.org/2000/svg" width="1280" height="800" viewBox="0 0 1280 800"><defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#d8d2c4"/><stop offset="1" stop-color="#a9a291"/></linearGradient></defs><rect width="1280" height="800" fill="url(#g)"/><rect width="1280" height="28" fill="#f4f1ea" opacity=".82"/><text x="22" y="19" ${font} font-size="13" fill="#1a1a17">文稿    文件    编辑    显示    窗口</text><text x="1180" y="19" ${font} font-size="13" fill="#1a1a17">周三 10:24</text><rect x="160" y="64" width="960" height="680" rx="12" fill="#fdfdfc" stroke="#000" stroke-opacity=".12"/><circle cx="186" cy="90" r="6" fill="#ff5f57"/><circle cx="206" cy="90" r="6" fill="#febc2e"/><circle cx="226" cy="90" r="6" fill="#28c840"/><text x="640" y="95" text-anchor="middle" ${font} font-size="14" font-weight="600" fill="#3a3a35">访谈记录</text><line x1="160" y1="116" x2="1120" y2="116" stroke="#000" stroke-opacity=".08"/><text x="232" y="168" ${font} font-size="26" font-weight="700" fill="#1a1a17">用户访谈 · 第 1 轮</text>${rows}<path transform="translate(${cursor[0]} ${cursor[1]}) scale(1.3)" d="M4 4.7a.5.5 0 0 1 .65-.65l16 6.5a.5.5 0 0 1-.06.95l-6.12 1.58a2 2 0 0 0-1.44 1.43l-1.58 6.13a.5.5 0 0 1-.95.06z" fill="#111318" stroke="#fff" stroke-width="1.3"/></svg>`;
}
function seedComputerSteps(botId) {
  const base = core.store.get("SELECT * FROM tool_calls WHERE bot_id=? AND tool_name='todo.list' ORDER BY created_at DESC LIMIT 1", botId);
  if (!base) throw new Error("no call to write the screens beside");
  const steps = [["launch_app", { name: "访谈记录" }], ["click", { x: 520, y: 448 }], ["get_window_state", { query: "第 3 位用户" }]];
  steps.forEach(([operation, parameters], stage) => {
    const args = JSON.stringify({ operation, parameters });
    const result = JSON.stringify({ ok: true, images: [{ mimeType: "image/svg+xml", data: Buffer.from(screenSvg(stage)).toString("base64") }] });
    const sha = (value) => createHash("sha256").update(value).digest("hex");
    const row = { ...base, id: randomUUID(), provider_tool_call_id: `${base.provider_tool_call_id}-pc${stage}`, tool_name: "device.computer", target_kind: "device", target_id: "design-mac", arguments_json: args, argument_hash: sha(args), result_json: result, result_hash: sha(result), created_at: Number(base.created_at) + 1 + stage };
    const columns = Object.keys(row);
    core.store.run(`INSERT INTO tool_calls(${columns.join(",")}) VALUES(${columns.map(() => "?").join(",")})`, ...columns.map((column) => row[column]));
  });
}
// Asking from a reply (§11.11–11.12): a recommendation with alternatives, and two connection requests that stack.
const CHOICE_REQUEST = /选哪|哪个方案|怎么选/;
const CONNECT_REQUEST = /约一下|日历/;
function askRun(choice) {
  const call = (args) => ({ id: "ask-" + randomBytes(4).toString("hex"), name: "broker", args: JSON.stringify(args) });
  return choice ? [
    { kind: "openai-tool", text: "我列一下能选的时间。", calls: [call({ action: "ask.choice", title: "评审会改到哪天", fields: [{ label: "周一上午 10:00", detail: "4 人都有空，会前能留半天准备" }, { label: "周二下午 3:00", detail: "测试同学要请假半天" }, { label: "周五照常", detail: "新版截图还差两张" }], note: "周一上午人最齐，改动也最少。" })] },
    paced({ kind: "openai-text", text: "我比较推荐周一上午，你定一下就去改。" }, 300),
  ] : [
    { kind: "openai-tool", text: "我看一下还缺什么。", calls: [call({ action: "ask.connect", tool: "飞书日历", note: "要看 4 位参会人下周的空闲时间，才能挑出都有空的时段。", sources: ["你说：帮我约一下下周的评审会", "现在只能看到你自己的日程"] }), call({ action: "ask.connect", tool: "邮箱", note: "测试同学不在飞书里，会议邀请要用邮件发。", sources: ["参会人里有 1 位外部同学"] })] },
    paced({ kind: "openai-text", text: "要约这个会，我还缺两个连接，连好后我就接着排。" }, 300),
  ];
}
function lastUserText(body) {
  try {
    const last = JSON.parse(String(body)).messages?.at(-1);
    return last?.role === "user" ? JSON.stringify(last.content) : "";
  } catch { return ""; }
}
const proxy = createServer((req, res) => { void (async () => {
  const chunks = []; for await (const c of req) chunks.push(c);
  const body = Buffer.concat(chunks);
  const chat = req.method === "POST" && req.url.includes("/chat/completions");
  if (design && chat && !model.scripts.length && PLAN_REQUEST.test(lastUserText(body))) model.scripts.push(...planRun());
  else if (design && chat && !model.scripts.length && DELETE_REQUEST.test(lastUserText(body))) model.scripts.push(...deleteRun());
  else if (design && chat && !model.scripts.length && COMPUTER_REQUEST.test(lastUserText(body))) model.scripts.push(...computerRun());
  else if (design && chat && !model.scripts.length && CHOICE_REQUEST.test(lastUserText(body))) model.scripts.push(...askRun(true));
  else if (design && chat && !model.scripts.length && CONNECT_REQUEST.test(lastUserText(body))) model.scripts.push(...askRun(false));
  else if (design && chat && !model.scripts.length && LOOKUP_REQUEST.test(lastUserText(body))) model.scripts.push(...lookupRun());
  // The design preview answers at a reading pace, so the streaming edge can be seen.
  const custom = chat ? streamQueue.shift() ?? (design && !model.scripts.length && /"stream"\s*:\s*true/.test(String(body)) ? DESIGN_REPLY : undefined) : undefined;
  if (custom) {
    res.writeHead(200, { "content-type": "text/event-stream" });
    const frame = (delta, finish = null, extra = {}) => res.write(`data: ${JSON.stringify({ id: "chatcmpl-native", object: "chat.completion.chunk", choices: [{ index: 0, delta, finish_reason: finish }], ...extra })}\n\n`);
    frame({ role: "assistant", content: "" });
    const chars = [...custom], paced = custom === DESIGN_REPLY;
    const size = paced ? 3 : Math.max(1, Math.ceil(chars.length / 12));
    for (let i = 0; i < chars.length; i += size) { if (res.destroyed) return; frame({ content: chars.slice(i, i + size).join("") }); await sleep(paced ? 110 : 450); }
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
  const assistant = await api("bots", { name: "工作助手", instructions: "整理信息、调用工具，帮助你推进每天的工作。" });
  const research = await api("bots", { name: "研究伙伴", instructions: "关注问题的依据，整理资料和研究结论。" });
  if (design) {
    designBots.push(assistant.id, research.id);
    // Knowledge documents for the reference cards and the knowledge library.
    for (const [title, content] of DESIGN_MEMORIES) core.runtime.memory.write(assistant.id, { title, content, scope: "bot" });
    // More rows for the library's table view: another assistant's, a shared one and a NexAgent decision log.
    core.runtime.memory.write(research.id, { title: "访谈记录要点", content: "5 位用户里有 3 位希望在回复下面直接看到依据；2 位觉得计划卡太长，想默认折叠。", scope: "bot" });
    core.runtime.memory.write(assistant.id, { title: "团队周会安排", content: "周一 10:00 例会，每人 3 分钟同步本周重点；有阻塞的事项会后单独约。", scope: "workspace" });
    core.runtime.memory.write(assistant.id, { title: "发版检查清单", content: "发版决定记录\n- 只从 main 发布\n- 四端一起打包\n- 发布后核对线上版本号和下载链接", scope: "bot" }, undefined, "nexagent-decisions");
    for (const bot of (await api("state")).bots) await api("bots/approval-mode", { id: bot.id, mode: "standard", version: Number(bot.approval_setting_version ?? 0) });
    seedDesignSkill();
    core.agents.publish(research.id, "assistant", "message", "两份访谈记录已经整理好了。", "design-research");
    core.agents.publish(assistant.id, "user", "message", "帮我整理一下今天的工作安排。", "design-user");
    core.agents.publish(assistant.id, "assistant", "message", "上午先看访谈记录，下午留给设计评审。\n\n1. **10:00** 整理用户反馈，标出需要复核的问题。\n2. **14:30** 评审新版会话页。\n3. **16:00** 把结论发给设计团队。", "design-reply");
  }
  if (webDev) {
    const { mountDevUi } = await import("./nexbot-dev-ui.mjs");
    ui = await mountDevUi(core, design ? token : undefined);
  }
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

if (design) {
  // A finished plan in the history, so its folded result line shows without running one.
  try {
    await sendInput("工作助手", "把周五的评审会挪到下周一上午");
    let approval;
    for (let i = 0; i < 100 && !approval; i++) { await sleep(150); approval = (await api("state")).approvals?.find((a) => a.tool_name === "plan.propose"); }
    if (!approval) throw new Error("no plan was proposed");
    await api("approvals", { id: approval.id, hash: approval.argument_hash, allow: true });
    await settle(60_000);
  } catch (error) { console.error("Design plan seed failed: " + (error instanceof Error ? error.message : error)); }
  // A reply that looked things up, last in the history. Waiting a little lets the plan's messages count as
  // earlier material rather than this turn's own question.
  try {
    await sleep(5500);
    await sendInput("工作助手", "上次评审会定了什么？");
    await settle(30_000);
  } catch (error) { console.error("Design lookup seed failed: " + (error instanceof Error ? error.message : error)); }
  try {
    await sendInput("研究伙伴", "在电脑上打开访谈记录，看看第 3 位用户的原话");
    await settle(30_000);
    seedComputerSteps((await botByName("研究伙伴")).id);
  } catch (error) { console.error("Design computer seed failed: " + (error instanceof Error ? error.message : error)); }
  for (const [name, text] of [["研究伙伴", "评审会放到哪天好？你看选哪个"], ["工作助手", "帮我约一下下周的评审会"]]) {
    try { await sendInput(name, text); await settle(30_000); }
    catch (error) { console.error("Design ask seed failed: " + (error instanceof Error ? error.message : error)); }
  }
  try {
    const workBot = await botByName("工作助手");
    const { registerPreviewCollaborations, PREVIEW_COLLAB_DISPATCH_ID, PREVIEW_COLLAB_LEAD_KEY } = await import("./preview-nexagent-team.mjs");
    registerPreviewCollaborations(workBot.id);
    const nowMs = Date.now();
    core.store.run(
      "INSERT OR IGNORE INTO bot_cli_dispatches (id, bot_id, session_key, title, status, sent_at, created_at, updated_at) VALUES (?, ?, ?, ?, 'running', ?, ?, ?)",
      PREVIEW_COLLAB_DISPATCH_ID, workBot.id, PREVIEW_COLLAB_LEAD_KEY, "登录接口限流方案", nowMs, nowMs, nowMs,
    );
    core.agents.publish(workBot.id, "assistant", "message", "已派发到 NexAgent：登录接口限流方案", `cli-dispatch-start:${PREVIEW_COLLAB_DISPATCH_ID}`);
  } catch (error) { console.error("Design collaboration seed failed: " + (error instanceof Error ? error.message : error)); }
}
if (design) {
  // The remote preview's gate signs requests in with this synthetic session itself (scripts/preview-remote.mjs).
  if (process.env.NEXBOT_PREVIEW_GATE === "1") console.log(`DESIGN_COOKIE nex-design-${new URL(core.origin).port}=${token}`);
  console.log(`NexBot · ${core.origin}/preview\nNexAgent · ${core.origin}/preview/agent\nLocal design preview with synthetic data. Type quit to stop.`);
} else if (web) {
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
