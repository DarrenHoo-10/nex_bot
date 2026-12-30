#!/usr/bin/env node
// Hermetic Pi substitute. Persists only after the first assistant message.
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { randomUUID } from "node:crypto";

const args = process.argv.slice(2);
if (args.includes("--help")) {
  process.stdout.write(
    process.env.PI_FIXTURE_UPSTREAM
      ? "Options:\n  --mode <mode>\n  --session <path>\n  --no-session\n"
      : "Options:\n  --mode <mode>\n  --session <path>\n  --session-id <id>\n  --approve\n  --no-session\n",
  );
  process.exit(0);
}
if (process.env.PI_FIXTURE_FAIL_STDERR) {
  process.stderr.write(process.env.PI_FIXTURE_FAIL_STDERR + "\n");
  process.exit(1);
}
if (process.env.PI_FIXTURE_UPSTREAM && (args.includes("--session-id") || args.includes("--approve"))) {
  const bad = args.includes("--session-id") ? "--session-id" : "--approve";
  process.stderr.write(`Error: Unknown option: ${bad}\n`);
  process.exit(1);
}
const flag = name => args.includes(name) ? args[args.indexOf(name) + 1] : undefined;
const out = obj => process.stdout.write(JSON.stringify(obj) + "\r\n");
const dir = process.env.PI_CODING_AGENT_DIR;
const cwd = process.cwd();
const sessionFile = flag("--session") ?? path.join(dir || cwd, "sessions", "--fake--", (flag("--session-id") ?? "cold") + ".jsonl");
const records = flag("--session") && existsSync(sessionFile)
  ? readFileSync(sessionFile, "utf8").trim().split("\n").map(row => JSON.parse(row))
  : [{ type: "session", version: 3, id: flag("--session-id"), cwd, timestamp: new Date().toISOString() }];
const sessionId = records[0].id;
const add = data => records.push({ ...data, id: randomUUID(), parentId: records.length > 1 ? records.at(-1).id : null });
const save = () => {
  mkdirSync(path.dirname(sessionFile), { recursive: true });
  writeFileSync(sessionFile, records.map(r => JSON.stringify(r)).join("\n") + "\n");
};
const token = process.env.NEXBOT_PI_GUARD_TOKEN;
if (process.env.FIXTURE_LOG) appendFileSync(process.env.FIXTURE_LOG, JSON.stringify({ args, skip: process.env.PI_SKIP_VERSION_CHECK }) + "\n");
if (flag("-e") && token && !process.env.SKIP_READY) out({ type: "extension_ui_request", method: "notify", message: "__nexbot_ready__:" + token });
let thinkingLevel = "low", model = { provider: "cpa", id: "alpha", name: "Alpha", reasoning: true, contextWindow: 10000 };
let active = false;
const finish = (text, legacy = false, stopReason = "stop") => {
  active = false;
  const message = { role: "assistant", content: [{ type: "text", text }], stopReason, usage: { input: 5, cacheRead: 5 } };
  if (text) out({ type: "message_update", assistantMessageEvent: { type: "text_delta", delta: text } });
  out({ type: "message_end", message });
  add({ type: "message", message });
  save();
  out({ type: "agent_end", willRetry: false });
  if (!legacy) out({ type: "agent_settled" });
};
function handle(cmd) {
  const send = (data = {}) => out({ type: "response", command: cmd.type, id: cmd.id, success: true, data });
  switch (cmd.type) {
    case "echo": return setTimeout(() => send({ message: cmd.message }), cmd.delay);
    case "exit": return process.exit(4);
    case "timeout": return;
    case "get_state": return send({ sessionFile: process.env.REPORTED_FILE || sessionFile, sessionId, model, thinkingLevel, isStreaming: active });
    case "set_model": model = { ...model, provider: cmd.provider, id: cmd.modelId }; return send(model);
    case "set_thinking_level": thinkingLevel = cmd.level; return send();
    case "get_available_models": return send({ models: [model, { provider: "cloudflare", id: "@cf/a/b" }] });
    case "get_entries": return send({ leafId: records.at(-1).id, entries: records.slice(1) });
    case "get_session_stats": return send({ contextUsage: { tokens: 10, contextWindow: 10000 } });
    case "get_commands": return send({ commands: [{ source: "skill", name: "skill:help" }, { source: "extension", name: "run" }] });
    case "abort": send(); return finish("", false, "aborted");
    case "compact":
      add({ type: "compaction", summary: cmd.customInstructions, tokensBefore: 123 });
      save();
      return send();
    case "extension_ui_response":
      return finish(cmd.cancelled ? "cancelled" : cmd.value ?? String(cmd.confirmed));
    case "steer":
    case "prompt": {
      if (cmd.message === "late-error" || cmd.message === "early-error") {
        const fail = () => out({ type: "response", command: cmd.type, id: cmd.id, success: false, error: cmd.message });
        if (cmd.message === "early-error") return fail();
        out({ type: "agent_start" });
        return setTimeout(fail, 25);
      }
      active = true;
      send();
      add({ type: "message", message: { role: "user", content: cmd.message } });
      out({ type: "agent_start" });
      if (cmd.message === "hold") return out({ type: "message_update", assistantMessageEvent: { type: "thinking_delta", delta: "waiting" } });
      if (cmd.message === "burst") {
        for (let i = 0; i < Number(process.env.BURST_COUNT); i++) {
          out({ type: "extension_ui_request", method: "confirm", id: "id-" + i, title: "Confirm" });
        }
        return;
      }
      if (["confirm", "input", "editor"].includes(cmd.message)) {
        return out({ type: "extension_ui_request", method: cmd.message, id: "dialog", title: "Prompt" });
      }
      if (cmd.message === "select") return out({ type: "extension_ui_request", method: "select", id: "select", title: "Choose", options: ["a", "b"] });
      if (cmd.message.startsWith("guard:")) {
        const command = cmd.message.slice(6);
        return out({ type: "extension_ui_request", id: "permission", method: "input",
          title: "__nexbot_perm__:" + (command === "spoof" ? "wrong" : token),
          placeholder: JSON.stringify({ tool: "bash", toolCallId: "t1", input: { command } }) });
      }
      return finish("reply", cmd.message === "legacy");
    }
    default: out({ id: cmd.id, type: "response", success: false, error: "unknown" });
  }
}
process.stdin.setEncoding("utf8");
let pending = "";
process.stdin.on("data", chunk => {
  const lines = (pending + chunk).split("\n");
  pending = lines.pop();
  for (const line of lines) if (line) handle(JSON.parse(line));
});
