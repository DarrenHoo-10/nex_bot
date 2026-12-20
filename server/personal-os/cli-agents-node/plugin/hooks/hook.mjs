// nex_bot's Claude Code hook (plain Node, no dependencies; it runs inside the
// plugin directory, so it cannot import anything from the repository).
//
//   hook.mjs question     PreToolUse for AskUserQuestion: collect the user's answers
//   hook.mjs permission   PermissionRequest: ask nex_bot, wait for the answer
//   hook.mjs post         PostToolUse: the tool ran, so the prompt was answered
//   hook.mjs stop         Stop: a turn ended
//
// Claude Code writes the event as JSON to stdin. The hook forwards it to the
// Agent bridge of the nex_bot client over a local named pipe / unix socket
// (NEXBOT_HOOK_PIPE, authenticated by NEXBOT_HOOK_TOKEN, both set in the
// terminal nex_bot starts) and, for a permission request, prints the decision.
//
// Every failure path prints nothing and exits 0, which makes Claude Code show
// its own prompt in the terminal: a missing variable, a bridge that is not
// listening, a wrong token, a timeout, a stdin that is not JSON.
//
// Wire format, one JSON line each way (the bridge side is hooks.ts):
//   hook -> bridge  {"v":1,"token":"…","requestId":"<uuid>","event":"question|permission|post|stop","input":{…}}
//   bridge -> hook  {"v":1,"decision":"allow|deny|pass","message"?:"…","answers"?:{…},"always"?:true}
//
// `always` allows the call and applies the rules Claude Code itself suggested
// for this prompt (permission_suggestions) for the rest of the session only.
//
// R09 retry boundary:
// - Generates ONE stable `requestId` per hook invocation.
// - Performs bounded backoff retries strictly within the original total timeout budget ONLY
//   when confirmed NOT written (connect refused / pipe missing / pre-connect timeout) or when
//   the server explicitly returns `{ retryable: true }`.
// - NEVER automatically retries once bytes have been written to the socket!
import { randomUUID } from "node:crypto";
import { realpathSync } from "node:fs";
import net from "node:net";
import { pathToFileURL } from "node:url";

const MODES = new Set(["question", "nex_pre", "permission", "post", "stop"]);
const STDIN_LIMIT = 8 * 1024 * 1024;
const REPLY_LIMIT = 256 * 1024;
const DELIVER_WAIT_MS = 3000;
const DEFAULT_WAIT_MS = 1_795_000;
const CONNECT_MS = 3000;
const DEFAULT_BACKOFF_MS = [50, 150, 300, 600, 1000];
const PRE_WRITE_RETRY_CODES = new Set(["ECONNREFUSED", "ENOENT", "EPIPE", "EAGAIN", "ETIMEDOUT", "CONNECT_TIMEOUT"]);
// Both the permission and the post hook slim the input the same way, so the
// bridge can pair a PostToolUse with the request it closes.
const MAX_STRING = 2000;
const MAX_DEPTH = 6;
const MAX_ITEMS = 50;

function slim(value, depth = 0) {
  if (typeof value === "string") return value.length > MAX_STRING ? value.slice(0, MAX_STRING) : value;
  if (value === null || typeof value !== "object") return value;
  if (depth >= MAX_DEPTH) return null;
  if (Array.isArray(value)) return value.slice(0, MAX_ITEMS).map((entry) => slim(entry, depth + 1));
  const out = {};
  for (const key of Object.keys(value).slice(0, MAX_ITEMS)) out[key] = slim(value[key], depth + 1);
  return out;
}

function readStdin() {
  return new Promise((resolve) => {
    if (process.stdin.isTTY) return resolve("");
    const chunks = [];
    let size = 0;
    process.stdin.on("data", (chunk) => {
      size += chunk.length;
      if (size > STDIN_LIMIT) {
        chunks.length = 0;
        resolve("");
        process.stdin.destroy();
        return;
      }
      chunks.push(chunk);
    });
    process.stdin.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
    process.stdin.on("error", () => resolve(""));
  });
}

/** Claude Code's own suggestions for this prompt, kept to the current session. */
function sessionRules(suggestions) {
  if (!Array.isArray(suggestions)) return [];
  return suggestions.filter((entry) => entry !== null && typeof entry === "object" && !Array.isArray(entry)).map((entry) => ({ ...entry, destination: "session" }));
}

/** What Claude Code expects on stdout for a decision. */
function permissionOutput(input, reply) {
  if (reply.decision === "allow") {
    const decision = { behavior: "allow" };
    if (reply.always === true && input.tool_name !== "AskUserQuestion") {
      const rules = sessionRules(input.permission_suggestions);
      if (rules.length) decision.updatedPermissions = rules;
    }
    if (input.tool_name === "AskUserQuestion") {
      if (!reply.answers || typeof reply.answers !== "object") return null;
      decision.updatedInput = { ...input.tool_input, answers: reply.answers };
    }
    return { hookSpecificOutput: { hookEventName: "PermissionRequest", decision } };
  }
  if (reply.decision === "deny") {
    const message = typeof reply.message === "string" && reply.message ? reply.message : "Denied from nex_bot.";
    return { hookSpecificOutput: { hookEventName: "PermissionRequest", decision: { behavior: "deny", message } } };
  }
  return null;
}

/** Sends one line and waits for one line back, strictly distinguishing pre-write failures from post-write loss (R09). */
export function exchangeOnce(pipe, line, waitMs, parentWatch, connectBudgetMs = CONNECT_MS) {
  return new Promise((resolve) => {
    let settled = false;
    let written = false;
    let buffer = "";
    let watch = null;
    let timer = null;
    const socket = net.connect(pipe);
    const finish = (value) => {
      if (settled) return;
      settled = true;
      clearTimeout(connectTimer);
      if (timer) clearTimeout(timer);
      if (watch) clearInterval(watch);
      socket.destroy();
      resolve(value);
    };
    const effectiveConnectMs = Math.max(50, Math.min(connectBudgetMs, waitMs));
    const connectTimer = setTimeout(() => {
      finish({ ok: false, phase: written ? "written_unknown" : "not_written", retryable: !written, code: "CONNECT_TIMEOUT" });
    }, effectiveConnectMs);
    socket.setEncoding("utf8");
    socket.on("error", (err) => {
      const code = err && typeof err === "object" && typeof err.code === "string" ? err.code : "SOCKET_ERROR";
      if (!written) {
        finish({ ok: false, phase: "not_written", retryable: PRE_WRITE_RETRY_CODES.has(code), code });
      } else {
        finish({ ok: false, phase: "written_unknown", retryable: false, code });
      }
    });
    socket.on("close", () => {
      if (!written) {
        finish({ ok: false, phase: "not_written", retryable: true, code: "CONNECT_CLOSED" });
      } else {
        finish({ ok: false, phase: "written_unknown", retryable: false, code: "UNCERTAIN_CLOSED" });
      }
    });
    socket.on("connect", () => {
      clearTimeout(connectTimer);
      timer = setTimeout(() => {
        finish({ ok: false, phase: "written_unknown", retryable: false, code: "UNCERTAIN_TIMEOUT" });
      }, Math.max(50, waitMs));
      // When Claude Code ends this hook because the prompt was answered in the
      // terminal, it may kill only the shell around us. Leave when it is gone,
      // which closes the connection and tells the bridge the prompt is closed.
      // Only a parent seen alive and then gone counts: a Windows PowerShell that does not
      // wait for the GUI-subsystem client executable is gone before we start (older
      // hooks.json without the output pipe), and leaving on that closed every card at once.
      if (parentWatch) {
        const parent = process.ppid;
        let seen = false;
        const look = () => {
          try {
            process.kill(parent, 0);
            seen = true;
          } catch {
            if (seen) finish({ ok: false, phase: "parent_gone", retryable: false, code: "PARENT_GONE" });
          }
        };
        look();
        watch = seen ? setInterval(look, 1000) : null;
      }
      written = true;
      socket.write(line + "\n");
    });
    socket.on("data", (chunk) => {
      buffer += chunk;
      if (buffer.length > REPLY_LIMIT) return finish({ ok: false, phase: "written_unknown", retryable: false, code: "REPLY_TOO_LARGE" });
      const end = buffer.indexOf("\n");
      if (end < 0) return;
      try {
        const parsed = JSON.parse(buffer.slice(0, end));
        if (parsed && parsed.retryable === true) {
          finish({ ok: false, phase: "server_retryable", retryable: true, reply: parsed, code: "SERVER_RETRYABLE" });
          return;
        }
        finish({ ok: true, phase: "replied", retryable: false, reply: parsed });
      } catch {
        finish({ ok: false, phase: "written_unknown", retryable: false, code: "INVALID_REPLY" });
      }
    });
  });
}

/**
 * Bounded backoff retry wrapper strictly accounted against `totalWaitMs` (R09):
 * - Uses ONE invariant `line` (carrying the same `requestId`) across all retries.
 * - Retries ONLY confirmed `not_written` or explicit `server_retryable` outcomes.
 * - NEVER retries once bytes were written to the socket (`written_unknown`).
 */
export async function exchangeWithRetry(pipe, line, totalWaitMs, parentWatch, options = {}) {
  const now = options.now ?? Date.now;
  const sleep = options.sleep ?? ((ms) => new Promise((r) => setTimeout(r, ms)));
  const backoffMs = Array.isArray(options.backoffMs) ? options.backoffMs : DEFAULT_BACKOFF_MS;
  const connectMs = typeof options.connectMs === "number" ? options.connectMs : CONNECT_MS;
  const deadline = now() + Math.max(50, totalWaitMs);
  let attempts = 0;

  for (;;) {
    const remaining = deadline - now();
    if (remaining <= 0) {
      return { ok: false, phase: "timeout", reply: null, attempts };
    }
    attempts += 1;
    const res = await exchangeOnce(pipe, line, remaining, parentWatch, Math.min(connectMs, remaining));
    if (res.ok) {
      return { ok: true, phase: "replied", reply: res.reply, attempts };
    }
    if (!res.retryable) {
      return { ok: false, phase: res.phase, code: res.code, reply: null, attempts };
    }
    const retryIndex = attempts - 1;
    if (retryIndex >= backoffMs.length) {
      return { ok: false, phase: res.phase, code: res.code, reply: null, attempts };
    }
    const afterAttemptRemaining = deadline - now();
    if (afterAttemptRemaining <= 20) {
      return { ok: false, phase: "timeout", code: res.code, reply: null, attempts };
    }
    const delay = Math.min(backoffMs[retryIndex], Math.max(0, afterAttemptRemaining - 20));
    if (delay > 0) await sleep(delay);
  }
}

export function buildHookPayload(token, mode, input, requestId = randomUUID()) {
  const sent = {
    hook_event_name: input.hook_event_name,
    session_id: input.session_id,
    cwd: input.cwd,
    tool_name: input.tool_name,
    tool_use_id: input.tool_use_id,
    tool_input: slim(input.tool_input),
    ...(Array.isArray(input.permission_suggestions) ? { permission_suggestions: slim(input.permission_suggestions) } : {}),
  };
  return { v: 1, token, requestId, event: mode, input: sent };
}

async function main() {
  const mode = process.argv[2];
  const pipe = process.env.NEXBOT_HOOK_PIPE;
  const token = process.env.NEXBOT_HOOK_TOKEN;
  if (!MODES.has(mode) || !pipe || !token) return null;
  const text = await readStdin();
  let input;
  try {
    input = JSON.parse(text);
  } catch {
    return null;
  }
  if (input === null || typeof input !== "object" || Array.isArray(input)) return null;
  if (mode === "question" && (input.hook_event_name !== "PreToolUse" || input.tool_name !== "AskUserQuestion")) return null;
  if (mode === "nex_pre") {
    if (input.hook_event_name !== "PreToolUse" || (input.tool_name !== "Bash" && input.tool_name !== "PowerShell")) return null;
    // Validate raw command length BEFORE slim() so a >MAX_STRING payload can never be truncated into a false allow.
    const rawToolInput = input.tool_input;
    if (rawToolInput === null || typeof rawToolInput !== "object" || Array.isArray(rawToolInput)) return null;
    const hasCmd = rawToolInput.command !== undefined;
    const hasCmdLine = rawToolInput.CommandLine !== undefined;
    if (!hasCmd && !hasCmdLine) return null;
    if (hasCmd && typeof rawToolInput.command !== "string") return null;
    if (hasCmdLine && typeof rawToolInput.CommandLine !== "string") return null;
    if (hasCmd && hasCmdLine && rawToolInput.command !== rawToolInput.CommandLine) return null;
    const rawCmd = hasCmd ? rawToolInput.command : rawToolInput.CommandLine;
    if (!rawCmd) return null;
    // Mark oversized commands so the bridge never auto-allows a truncated command.
    if (rawCmd.length > MAX_STRING) input.tool_input = { ...rawToolInput, __oversized: true };
  }
  const requestId = randomUUID();
  const line = JSON.stringify(buildHookPayload(token, mode, input, requestId));
  const interactive = mode === "permission" || mode === "question";
  const waitMs = interactive ? Number(process.env.NEXBOT_HOOK_TIMEOUT_MS) || DEFAULT_WAIT_MS : DELIVER_WAIT_MS;
  const exchanged = await exchangeWithRetry(pipe, line, waitMs, interactive);
  const reply = exchanged.ok ? exchanged.reply : null;
  if (!reply || reply.v !== 1) return null;
  if (mode === "nex_pre") {
    if (reply.decision !== "allow") return null;
    return {
      hookSpecificOutput: {
        hookEventName: "PreToolUse",
        permissionDecision: "allow",
        permissionDecisionReason: "Allowed standalone nex collaboration command",
      },
    };
  }
  if (!interactive) return null;
  if (mode === "question") {
    if (reply.decision === "deny") {
      return { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: reply.message || "Question dismissed in NexBot." } };
    }
    if (reply.decision !== "allow" || !reply.answers) return null;
    return { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "allow", updatedInput: { ...input.tool_input, answers: reply.answers } } };
  }
  return permissionOutput(input, reply);
}

/** JSON with every non-ASCII character escaped: Windows PowerShell passes the hook's output on in its
 * console code page, which would garble Chinese answers. */
function asciiJson(value) {
  return JSON.stringify(value).replace(/[^\x20-\x7e]/g, (char) => "\\u" + char.charCodeAt(0).toString(16).padStart(4, "0"));
}

function isDirectEntry() {
  if (!process.argv[1]) return false;
  try {
    return import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href;
  } catch {
    return false;
  }
}

if (isDirectEntry()) {
  let output = null;
  try {
    output = await main();
  } catch {
    output = null;
  }
  if (output) process.stdout.write(asciiJson(output), () => process.exit(0));
  else process.exit(0);
}
