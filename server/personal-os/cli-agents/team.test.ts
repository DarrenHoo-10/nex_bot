// Multi-agent collaboration ("协作", code name `team`) Phase 1 test suite:
// pure `nex` command validation, worktree trust / codexEmptyComposer fixes,
// session pipe + `nex.mjs` + `nex-mcp.mjs` + `hook.mjs nex_pre`, SQLite migration 62,
// end-to-end flows 9.1 & 9.2, `--after` dependencies, worker `start` refusal,
// 6th-worker cap, prompt-level boundary rules, silent-worker nudge/escalation,
// disconnect/reconnect no-loss/no-dup delivery, HTTP routes, WebSocket `cli.team`
// & `workbench` streaming, and cascade archive/restore.
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { WebSocket } from "ws";
import { afterEach, describe, expect, it } from "vitest";
import { CLI_ENGINES, CLI_FEATURES, parseCliOpArgs, parseCoreCliMessage, parseDeviceCliMessage, parseServerMessage, type CliSessionRef, type DeviceCliMessage } from "../../../shared/cli-agents.ts";
import {
  buildTeamReportBrief,
  detectDirectAgentCliBypass,
  formatWorkerStats,
  isPureNexCommand,
  isSafeDirectAgentCliArgs,
  parseTeamRun,
  parseTeamWorker,
  summarizeFindingCounts,
} from "../../../shared/cli-team.ts";
import { readBotCollaborations } from "./bot-collaborations.ts";
import { readBoard } from "./board.ts";
import { createPersonalApp, type AppOptions } from "../index.ts";
import { codexEmptyComposer } from "../cli-agents-node/codex-first-input.ts";
import { HookServer, TurnTracker } from "../cli-agents-node/hooks.ts";
import { parsePromptScreen } from "../cli-agents-node/screen-prompts.ts";
import {
  CODEX_NEX_MCP_SERVER,
  codexMcpArgs,
  ensureTeamBin,
  ensureTeamGuard,
  isSafeAutoApproveNexCommand,
  leadInstruction,
  writeTeamGuardMode,
} from "../cli-agents-node/team-cli.ts";

const here = path.dirname(fileURLToPath(import.meta.url));
const HOOK_SCRIPT = path.resolve(here, "../cli-agents-node/plugin/hooks/hook.mjs");

const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  for (const cleanup of cleanups.splice(0).reverse()) await cleanup();
});

const OWNER = "synthetic-team-owner";
const CAP = {
  version: 1,
  engines: [...CLI_ENGINES],
  features: [...CLI_FEATURES],
  terminal: { name: "herdr-core", version: "0.1.21", ready: true },
};

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
async function until<T>(read: () => T | undefined | null | false, what = "condition", ms = 5000): Promise<T> {
  const end = Date.now() + ms;
  for (;;) {
    const value = read();
    if (value) return value;
    if (Date.now() > end) throw new Error("Timed out waiting for " + what);
    await wait(15);
  }
}

function tempDir(prefix = "nex-team-"): string {
  const root = mkdtempSync(path.join(os.tmpdir(), prefix));
  cleanups.push(() => {
    if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith(prefix)) throw Error("Unsafe cleanup");
    rmSync(root, { recursive: true, force: true });
  });
  return root;
}

function runNode(script: string, args: string[], env: NodeJS.ProcessEnv, stdin?: string): Promise<{ code: number; stdout: string; stderr: string }> {
  return new Promise((resolve) => {
    const child = spawn(process.execPath, [script, ...args], { env, stdio: ["pipe", "pipe", "pipe"], windowsHide: true });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (chunk) => { stdout += chunk.toString("utf8"); });
    child.stderr.on("data", (chunk) => { stderr += chunk.toString("utf8"); });
    child.on("close", (code) => resolve({ code: code ?? 1, stdout, stderr }));
    if (stdin !== undefined) child.stdin.end(stdin);
    else child.stdin.end();
  });
}

async function fixture(
  tuning: NonNullable<AppOptions["cliAgents"]> = { graceMs: 0, opTimeoutMs: 2000 },
  persist?: { root: string; key: Buffer },
) {
  const root = persist?.root ?? tempDir();
  const key = persist?.key ?? randomBytes(32);
  const app = await createPersonalApp({
    dir: root,
    key,
    token: OWNER,
    identity: false,
    memoryRuntime: false,
    hostDevice: false,
    cliAgents: tuning,
  });
  // Speed up delivery/nudge timers for deterministic tests
  const teams = app.cliTeams as unknown as {
    userInputGuardMs: number;
    deliveryRetryMs: number;
    nudgeDelayMs: number;
    stoppedGraceMs: number;
  };
  teams.userInputGuardMs = 50;
  teams.deliveryRetryMs = 30;
  teams.nudgeDelayMs = 80;
  let closed = false;
  const close = async () => {
    if (closed) return;
    closed = true;
    await app.close();
  };
  cleanups.push(close);

  const call = async (route: string, data?: unknown, method = "POST") => {
    const response = await fetch(app.origin + "/api/" + route, {
      headers: { Authorization: "Bearer " + OWNER, "Content-Type": "application/json" },
      method,
      ...(data !== undefined && method !== "GET" ? { body: JSON.stringify(data) } : {}),
    });
    return { status: response.status, data: (await response.json()) as Record<string, any> };
  };
  const get = async (route: string) => {
    const response = await fetch(app.origin + "/api/" + route, { headers: { Authorization: "Bearer " + OWNER } });
    return { status: response.status, data: (await response.json()) as Record<string, any> };
  };
  return { app, root, key, close, call, get };
}

interface FakeDevice {
  id: string;
  token: string;
  ws: WebSocket;
  msgs: Array<Record<string, any>>;
  seq: number;
  sentTexts: Array<{ ref: string; text: string }>;
  steeredTexts: Array<{ ref: string; text: string }>;
  started: Array<{ engine: string; cwd: string; ref: string; team?: Record<string, unknown>; permissions?: string; model?: string; effort?: string; worktree?: Record<string, unknown> }>;
  archivedOps: Array<{ ref: string; archived: boolean }>;
  interruptedRefs: string[];
  onOp: (message: Record<string, any>) => Record<string, any> | Promise<Record<string, any> | undefined> | undefined;
  send(message: unknown): void;
  sessions(upserts: unknown[], extra?: { full?: boolean; removes?: string[]; seq?: number }): void;
  turn(ref: string, turn: number): void;
  teamCall(ref: CliSessionRef | null, command: string, args?: Record<string, unknown>, requestId?: string, native?: boolean): Promise<Record<string, any>>;
  disconnect(): Promise<void>;
  reconnect(): Promise<void>;
}

async function connectDevice(
  f: Awaited<ReturnType<typeof fixture>>,
  name = "win-dev",
  features = CAP.features,
  platform = "win32",
  capOverrides: Partial<typeof CAP> = {},
  connectOptions: { existingPair?: { deviceId: string; token: string }; syncProtocol?: 2 } = {},
): Promise<FakeDevice> {
  const pair = connectOptions.existingPair ?? ((await f.call("devices", { name })).data as { deviceId: string; token: string });
  const origin = f.app.origin.replace("http:", "ws:");
  let workerSeq = 0;

  const device: FakeDevice = {
    id: String(pair.deviceId),
    token: String(pair.token),
    ws: undefined as unknown as WebSocket,
    msgs: [],
    seq: 0,
    sentTexts: [],
    steeredTexts: [],
    started: [],
    archivedOps: [],
    interruptedRefs: [],
    onOp: (message) => {
      if (message.op === "git") return { ok: true, result: { source: "folder", head: "abc1234", branch: "main" } };
      if (message.op === "models") {
        const engine = String(message.args.engine);
        if (engine === "agy") {
          return {
            ok: true,
            result: {
              current: "MODEL_PLACEHOLDER_M525",
              currentEffort: "high",
              models: [
                { id: "MODEL_PLACEHOLDER_M525", label: "Gemini 4 Hydrogen", efforts: ["low", "medium", "high"] },
                { id: "MODEL_PLACEHOLDER_M500", label: "Claude Sonnet 4.6", efforts: ["low", "high"] },
              ],
            },
          };
        }
        if (engine === "codex") {
          return {
            ok: true,
            result: {
              current: "gpt-6.2-sol",
              models: [
                { id: "gpt-6.2-sol", label: "gpt-6.2-sol", efforts: ["low", "medium", "high"] },
                { id: "gpt-5.4", label: "gpt-5.4", efforts: ["medium", "high"] },
              ],
            },
          };
        }
        return {
          ok: true,
          result: {
            current: "claude-opus-4-6",
            models: [{ id: "claude-opus-4-6", label: "Claude Opus 4.6", efforts: ["low", "medium", "high"] }],
          },
        };
      }
      if (message.op === "start") {
        // Mirror real DeviceGit.worktree validation so invalid requestId formats fail tests immediately.
        if (message.args.worktree && !/^[A-Za-z0-9-]{8,64}$/.test(String(message.args.worktree.requestId ?? ""))) {
          return { ok: false, error: { code: "invalid", message: "创建请求无效" } };
        }
        const engine = String(message.args.engine);
        const nativeId = `w-${++workerSeq}`;
        const ref = `${engine}:${nativeId}`;
        const cwd = message.args.worktree ? `${String(message.args.cwd)}/.wt/${nativeId}` : String(message.args.cwd);
        device.started.push({
          engine,
          cwd,
          ref,
          team: message.args.team,
          permissions: message.args.permissions,
          model: message.args.model,
          effort: message.args.effort,
          worktree: message.args.worktree,
        });
        // Announce the newly launched worker session as idle right away
        device.sessions([{
          engine,
          nativeId,
          configDir: "C:/cfg",
          cwd,
          title: message.args.team?.title || nativeId,
          state: "idle",
          liveIn: engine === "agy" || engine === "pi" ? "background" : "nexbot",
          sendVia: engine === "pi" ? "rpc" : engine === "agy" ? "acp" : "terminal",
          ...(engine === "agy" || engine === "pi" ? {} : { terminal: `hc://${nativeId}` }),
          lastActivityAt: Date.now(),
        }]);
        return {
          ok: true,
          result: { ref, ...(engine === "agy" || engine === "pi" ? {} : { terminal: `hc://${nativeId}` }), cwd },
        };
      }
      if (message.op === "send") {
        device.sentTexts.push({ ref: String(message.args.ref), text: String(message.args.text) });
        return { ok: true, result: { turn: 1, started: true, delivery: "confirmed" } };
      }
      if (message.op === "steer") {
        device.steeredTexts.push({ ref: String(message.args.ref), text: String(message.args.text) });
        return { ok: true, result: { accepted: true, started: false, delivery: "confirmed" } };
      }
      if (message.op === "interrupt") {
        device.interruptedRefs.push(String(message.args.ref));
        return { ok: true, result: { outcome: "interrupted" } };
      }
      if (message.op === "stop_session") return { ok: true, result: { stopped: true } };
      if (message.op === "read") return { ok: true, result: { items: [], more: false } };
      if (message.op === "archive") {
        device.archivedOps.push({ ref: String(message.args.ref), archived: Boolean(message.args.archived) });
        return { ok: true, result: {} };
      }
      return { ok: true, result: {} };
    },
    send(message) {
      device.ws.send(JSON.stringify(message));
    },
    sessions(upserts, extra = {}) {
      device.send({ type: "cli.sessions", full: extra.full ?? false, upserts, removes: extra.removes ?? [], seq: extra.seq ?? ++device.seq });
    },
    turn(ref, turn) {
      device.send({ type: "cli.turn", ref, turn, endedAt: Date.now(), reason: "end" });
    },
    async teamCall(ref, command, args = {}, requestId, native) {
      const callId = `call-${Math.random().toString(36).slice(2, 10)}`;
      device.send({
        type: "cli.team.call",
        callId,
        ...(requestId ? { requestId } : {}),
        ref,
        command,
        args,
        ...(native ? { native: true } : {}),
      });
      return until(() => device.msgs.find((m) => m.type === "cli.team.result" && m.callId === callId), `cli.team.result:${command}`);
    },
    async disconnect() {
      const ws = device.ws;
      const closed = new Promise<void>((resolve) => ws.once("close", () => resolve()));
      ws.terminate();
      await closed;
    },
    async reconnect() {
      const prevBoundCount = device.msgs.filter((m) => m.type === "bound").length;
      await openWs();
      await until(() => device.msgs.filter((m) => m.type === "bound").length > prevBoundCount, "re-bound");
    },
  };

  async function openWs() {
    const ws = new WebSocket(origin + "/dcp/v1/connect", { headers: { Authorization: "Bearer " + device.token } });
    device.ws = ws;
    cleanups.push(() => ws.terminate());
    ws.on("message", (raw, isBinary) => {
      if (isBinary) return;
      const message = JSON.parse(raw.toString()) as Record<string, any>;
      device.msgs.push(message);
      if (message.type === "cli.op") {
        const reply = device.onOp(message);
        if (reply && typeof (reply as Promise<unknown>).then === "function") {
          void (reply as Promise<Record<string, any> | undefined>).then((resolved) => {
            if (resolved && device.ws === ws && ws.readyState === WebSocket.OPEN) {
              device.send({ type: "cli.reply", opId: message.opId, ...resolved });
            }
          });
        } else if (reply) {
          device.send({ type: "cli.reply", opId: message.opId, ...reply });
        }
      }
    });
    const failed = new Promise<never>((_, reject) => ws.on("error", reject));
    ws.on("open", () => {
      ws.send(JSON.stringify({
        type: "hello",
        policyVersion: 1,
        ...(connectOptions.syncProtocol === 2 ? { syncProtocol: 2 } : {}),
        read: true,
        exec: true,
        computer: false,
        platform,
        identity: { hostname: name, supported: ["device.info"] },
        cliAgents: { ...CAP, ...capOverrides, features },
      }));
    });
    await Promise.race([until(() => device.msgs.some((m) => m.type === "bound"), "bound"), failed]);
  }

  await openWs();
  return device;
}

describe("worker statistics", () => {
  it("omits unknown or invalid fields, keeping explicit zeroes", () => {
    const worker = { id: "w", runId: "r", name: "codex-1", engine: "codex", context: { used: 99 } };
    expect(parseTeamWorker(worker)?.stats).toBeUndefined();
    expect(parseTeamWorker({ ...worker, stats: { elapsedMs: -1, tokens: 1.5, changes: { files: 2 } } })?.stats).toBeUndefined();
    const stats = parseTeamWorker({ ...worker, stats: { elapsedMs: 12_000, tokens: NaN, changes: { files: 0, added: 0, removed: 0 } } })?.stats;
    expect(formatWorkerStats(stats)).toBe("用时 12 秒 · 未提交 0 文件 +0/-0");
    expect(formatWorkerStats({ gitUnavailable: true })).toBe("Git 统计不可用");
    const changed = parseTeamWorker({ ...worker, stats: { changes: {
      files: 504, added: 2, removed: 1, untracked: 501, committed: { files: 4, added: 90, removed: 2 },
    } } });
    expect(formatWorkerStats(changed?.stats)).toBe("已提交 4 文件 +90/-2 · 未提交 3 文件 +2/-1 · 未跟踪 501 文件（不计行数）");
  });
});

describe("pure nex command validator & worktree trust fixes", () => {
  it("allows only standalone pure nex commands and rejects all shell chaining/metacharacters", () => {
    expect(isPureNexCommand("nex status")).toBe(true);
    expect(isPureNexCommand("nex start agy --review codex --review-rounds 3 --review-model gpt-5.4 --review-effort high")).toBe(true);
    expect(isPureNexCommand('nex start agy --run-title "登录 502 排查" --title "检查代理"')).toBe(true);
    expect(isPureNexCommand("nex start agy --run-title=A --run-title B")).toBe(false);
    expect(isPureNexCommand("nex start agy --run-title --device dev")).toBe(false);
    expect(isPureNexCommand("nex send agy-1 --run-title A")).toBe(false);
    expect(isPureNexCommand("nex report --assignment example --verdict pass")).toBe(true);
    expect(isPureNexCommand("nex decide agy-1 extend --assignment example")).toBe(true);
    expect(isPureNexCommand("nex decide agy-1 extend --assignment example --review claude --review-model opus --review-effort high")).toBe(true);
    expect(isPureNexCommand("nex decide agy-1 extend --assignment example --review-rounds 3")).toBe(false);
    expect(isPureNexCommand("nex start agy --review codex --review-rounds 6")).toBe(false);
    expect(isPureNexCommand("nex report --verdict unknown")).toBe(false);
    expect(isPureNexCommand("nex start agy --role 实现 --title \"登录限流\" --file C:\\tmp\\plan.md")).toBe(true);
    expect(isPureNexCommand("nex start claude --account GLM --title \"实现\" --file .nex-team/plan.md")).toBe(true);
    expect(isPureNexCommand("nex start claude --account A --account B --title \"实现\" --file .nex-team/plan.md")).toBe(false);
    expect(isPureNexCommand("nex models claude --account A --account B")).toBe(false);
    expect(isPureNexCommand("nex send claude-1 --account GLM")).toBe(false);
    expect(isPureNexCommand("nex send agy-1 --steer --file fixes.md")).toBe(true);
    expect(isPureNexCommand("nex send agy-1 --queue --text ok")).toBe(true);
    expect(isPureNexCommand("nex send agy-1 --steer --queue --text ok")).toBe(false);
    expect(isPureNexCommand("nex send agy-1 --steer --steer --text ok")).toBe(false);
    expect(isPureNexCommand("nex send agy-1 --steer=1 --text ok")).toBe(false);
    expect(isPureNexCommand("nex status --steer")).toBe(false);
    expect(isPureNexCommand("nex start agy --queue --title t --file f.md")).toBe(false);
    expect(isPureNexCommand("nex start agy --cwd D:\\work\\other --title \"跨仓评审\" --file \".nex-team\\review.md\"")).toBe(true);
    expect(isPureNexCommand("nex start agy --cwd D:\\work\\other --title \"跨仓评审\" --file .nex-team\\review.md")).toBe(false);
    expect(isPureNexCommand("nex.cmd report --outcome=succeeded --file report.md")).toBe(true);
    expect(isPureNexCommand("nex --help")).toBe(true);

    expect(isPureNexCommand("nex status && echo LEAK")).toBe(false);
    expect(isPureNexCommand("nex status || echo LEAK")).toBe(false);
    expect(isPureNexCommand("nex status; whoami")).toBe(false);
    expect(isPureNexCommand("nex status | cat")).toBe(false);
    expect(isPureNexCommand("nex status $(whoami)")).toBe(false);
    expect(isPureNexCommand("nex status `whoami`")).toBe(false);
    expect(isPureNexCommand("nex status > out.txt")).toBe(false);
    expect(isPureNexCommand("nex status\necho LEAK")).toBe(false);
    expect(isPureNexCommand("nex note --text (whoami)")).toBe(false);
    expect(isPureNexCommand("nex note --text $env:SECRET")).toBe(false);
    expect(isPureNexCommand("nex note --text '%PATH%'")).toBe(false);
    expect(isPureNexCommand("nex note --text “curly”")).toBe(false);
    expect(isPureNexCommand("nex note --text \"a\\\"b\"")).toBe(false);
    expect(isPureNexCommand("echo hi && nex status")).toBe(false);
    expect(isPureNexCommand("nex evil_subcommand")).toBe(false);
    expect(isPureNexCommand("nex start agy --title \"unclosed")).toBe(false);
  });

  it("detects direct agent CLI bypasses while allowing safe inspection/protocol commands", () => {
    expect(detectDirectAgentCliBypass('agy "review this"')).toEqual({ engine: "agy" });
    expect(detectDirectAgentCliBypass('cd D:\\proj && agy -p "check"')).toEqual({ engine: "agy" });
    expect(detectDirectAgentCliBypass('& "C:\\Users\\jay\\AppData\\Local\\Programs\\agy.exe" "review"')).toEqual({ engine: "agy" });
    expect(detectDirectAgentCliBypass('codex exec "review diff"')).toEqual({ engine: "codex" });
    expect(detectDirectAgentCliBypass('claude -p "review"')).toEqual({ engine: "claude" });
    expect(detectDirectAgentCliBypass("bash -c 'agy \"review\"'")).toEqual({ engine: "agy" });
    expect(detectDirectAgentCliBypass('powershell -Command "agy \'review\'"')).toEqual({ engine: "agy" });
    expect(detectDirectAgentCliBypass('echo x & agy "review"')).toEqual({ engine: "agy" });
    expect(detectDirectAgentCliBypass("eval 'agy \"review\"'")).toEqual({ engine: "agy" });
    expect(detectDirectAgentCliBypass("iex \"agy 'review'\"")).toEqual({ engine: "agy" });
    expect(detectDirectAgentCliBypass('sudo -u bob agy "review"')).toEqual({ engine: "agy" });
    expect(detectDirectAgentCliBypass('>/dev/null agy "review"')).toEqual({ engine: "agy" });
    expect(detectDirectAgentCliBypass('echo $(agy "review")')).toEqual({ engine: "agy" });
    expect(detectDirectAgentCliBypass('echo "$(agy \'review\')"')).toEqual({ engine: "agy" });
    expect(detectDirectAgentCliBypass('cmd /c agy "review"')).toEqual({ engine: "agy" });
    expect(detectDirectAgentCliBypass("Start-Process -FilePath agy -ArgumentList review")).toEqual({ engine: "agy" });
    expect(detectDirectAgentCliBypass("Start-Process powershell -ArgumentList '-Command', 'C:\\path\\agy.exe review'")).toEqual({ engine: "agy" });
    expect(detectDirectAgentCliBypass('Start-Process -FilePath "C:\\Windows\\System32\\cmd.exe" -ArgumentList "/c", "C:\\path\\codex.exe exec hi"')).toEqual({ engine: "codex" });
    expect(detectDirectAgentCliBypass("saps pwsh -Args '-NoProfile', '-Command', 'agy review'")).toEqual({ engine: "agy" });
    // Inline env override cannot trivially bypass Claude PreToolUse guard
    expect(detectDirectAgentCliBypass('NEX_ALLOW_DIRECT_CLI=1 agy "debug"')).toEqual({ engine: "agy" });
    // Unclosed trailing quote (as produced when a long command is truncated) is still caught
    expect(detectDirectAgentCliBypass('agy "truncated prompt without closing quote')).toEqual({ engine: "agy" });

    // Safe inspection, protocol, and non-bypass invocations are allowed
    expect(detectDirectAgentCliBypass("nex start agy --cwd /other --title t --file f.md")).toBeNull();
    expect(detectDirectAgentCliBypass("agy --version")).toBeNull();
    expect(detectDirectAgentCliBypass("agy acp")).toBeNull();
    expect(detectDirectAgentCliBypass("cmd /c agy --version")).toBeNull();
    expect(detectDirectAgentCliBypass("Start-Process powershell -ArgumentList '-Command', 'C:\\path\\agy.exe --version'")).toBeNull();
    expect(detectDirectAgentCliBypass("echo ok 2>&1")).toBeNull();
    expect(detectDirectAgentCliBypass("codex app-server")).toBeNull();
    expect(detectDirectAgentCliBypass("codex mcp list")).toBeNull();
    expect(detectDirectAgentCliBypass("claude mcp list")).toBeNull();
    expect(detectDirectAgentCliBypass("claude auth status")).toBeNull();
    expect(detectDirectAgentCliBypass("which agy")).toBeNull();
    expect(detectDirectAgentCliBypass('git commit -m "fix agy bypass"')).toBeNull();

    expect(isSafeDirectAgentCliArgs("agy", ["--version"])).toBe(true);
    expect(isSafeDirectAgentCliArgs("agy", ["acp"])).toBe(true);
    expect(isSafeDirectAgentCliArgs("agy", ["review this"])).toBe(false);
    expect(isSafeDirectAgentCliArgs("codex", ["exec", "review"])).toBe(false);
  });

  it("enforces direct CLI guard shims in managed sessions and delegates safe/off/override calls", async () => {
    const dir = tempDir("nex-guard-");
    const realBin = tempDir("nex-realbin-");
    const fakeName = process.platform === "win32" ? "agy.cmd" : "agy";
    const fakeBin = path.join(realBin, fakeName);
    if (process.platform === "win32") {
      writeFileSync(fakeBin, "@echo off\r\necho REAL_AGY:%*\r\n", "utf8");
    } else {
      writeFileSync(fakeBin, "#!/usr/bin/env sh\necho \"REAL_AGY:$*\"\n", "utf8");
      chmodSync(fakeBin, 0o755);
    }

    const { guardDir, guardScript } = ensureTeamGuard(dir, process.execPath, "prompt");
    const baseEnv: NodeJS.ProcessEnv = {
      ...process.env,
      PATH: [guardDir, realBin, process.env.PATH ?? ""].filter(Boolean).join(path.delimiter),
      NEX_SESSION: "tok.claude:1",
      NEX_TEAM_ROLE: "lead",
    };

    const blocked = await runNode(guardScript, ["agy", "review this"], baseEnv);
    expect(blocked.code).toBe(126);
    expect(blocked.stderr).toContain("nex start agy");
    expect(blocked.stderr).toContain("--cwd");

    const blockedWorker = await runNode(guardScript, ["codex", "exec", "hi"], { ...baseEnv, NEX_TEAM_ROLE: "worker" });
    expect(blockedWorker.code).toBe(126);
    expect(blockedWorker.stderr).toContain("协作工人");

    // Safe inspection flag delegates to real binary (stripping guardDir from PATH)
    const version = await runNode(guardScript, ["agy", "--version"], baseEnv);
    expect(version.code).toBe(0);
    expect(version.stdout).toContain("REAL_AGY:--version");

    // Explicit escape hatch delegates
    const override = await runNode(guardScript, ["agy", "debug"], { ...baseEnv, NEX_ALLOW_DIRECT_CLI: "1" });
    expect(override.code).toBe(0);
    expect(override.stdout).toContain("REAL_AGY:debug");

    // Unmanaged session (no NEX_SESSION) delegates
    const unmanagedEnv = { ...baseEnv };
    delete unmanagedEnv.NEX_SESSION;
    const unmanaged = await runNode(guardScript, ["agy", "plain"], unmanagedEnv);
    expect(unmanaged.code).toBe(0);
    expect(unmanaged.stdout).toContain("REAL_AGY:plain");

    // Live dispatchMode=off delegates without restarting terminals
    writeTeamGuardMode(dir, "off");
    const whenOff = await runNode(guardScript, ["agy", "review"], baseEnv);
    expect(whenOff.code).toBe(0);
    expect(whenOff.stdout).toContain("REAL_AGY:review");
  });

  it("checks file paths separately from quoted inline report findings", () => {
    const dir = tempDir();
    const report = path.join(dir, "review.md");
    const findings = path.join(dir, "findings.json");
    const outside = path.join(tempDir(), "outside.json");
    const data = JSON.stringify([{ severity: "P1", file: "src/a.ts", issue: "请检查 退出状态" }]);
    writeFileSync(report, "报告");
    writeFileSync(findings, data);
    writeFileSync(outside, data);
    const approve = (args: string) => isSafeAutoApproveNexCommand(`nex report --outcome succeeded ${args}`, dir);
    for (const sep of [" ", "="]) {
      expect(approve(`--file "${report}" --findings${sep}'${data}'`)).toBe(true);
      expect(approve(`--findings${sep}"${findings}"`)).toBe(true);
      expect(approve(`--findings${sep}"${outside}"`)).toBe(false);
      expect(approve(`--findings${sep}'${data}' --file "${outside}"`)).toBe(false);
      expect(approve(`--findings${sep}'[broken'`)).toBe(false);
      expect(approve(`--findings${sep}'{}'`)).toBe(false);
      expect(approve(`--findings${sep}'${data}' && echo extra`)).toBe(false);
    }
    expect(approve("--findings [1]")).toBe(false);
    expect(approve("--findings '[\"$HOME\"]'")).toBe(false);
    expect(approve("--file '[]'")).toBe(false);

    // Ask-mode auto-approve must also confine `nex start --cwd` to `sessionCwd`
    const outsideDir = path.dirname(outside);
    expect(isSafeAutoApproveNexCommand(`nex start agy --cwd "${dir}" --title "t" --file "${report}"`, dir)).toBe(true);
    expect(isSafeAutoApproveNexCommand(`nex start agy --cwd "${outsideDir}" --title "t" --file "${report}"`, dir)).toBe(false);
    expect(isSafeAutoApproveNexCommand(`nex start agy --cwd="${outsideDir}" --title "t" --file "${report}"`, dir)).toBe(false);
  });

  it("rejects Codex Folder access dialog in codexEmptyComposer and parses trust dialogs in screen-prompts", () => {
    const codexTrustScreen = [
      "Folder access",
      "Trust this folder?",
      "D:\\repo\\.worktrees\\agy-1",
      "› 1. Trust and continue",
      "  2. Continue without trusting",
      "enter continue · esc back",
    ].join("\n");
    expect(codexEmptyComposer(codexTrustScreen, 100)).toBeNull();

    const parsedCodex = parsePromptScreen(codexTrustScreen);
    expect(parsedCodex).not.toBeNull();
    expect(parsedCodex!.allow?.number).toBe("1");
    expect(parsedCodex!.deny?.number).toBe("2");

    const claudeInvertedTrust = [
      "Do you trust the files in this folder?",
      "D:\\repo\\.worktrees\\claude-1",
      "❯ 1. No, exit",
      "  2. Yes, I trust this folder",
    ].join("\n");
    const parsedClaude = parsePromptScreen(claudeInvertedTrust);
    expect(parsedClaude).not.toBeNull();
    expect(parsedClaude!.allow?.number).toBe("2");
    expect(parsedClaude!.deny?.number).toBe("1");
  });

  it("scopes native credentials to lead collaboration, rejects removed nex open, and revokes on link loss", async () => {
    const dir = tempDir();
    const server = new HookServer({
      dir, emit: () => true, turns: new TurnTracker(() => true), active: () => true, isLive: () => true,
      enableHttpFallback: true, socketDir: dir,
      nativeCall: async (command, args) => ({ ok: true, data: { command, ...args } }),
      teamCall: async () => ({ ok: true, text: "managed" }),
      secretCall: async () => ({ ok: true, text: "private" }),
    });
    cleanups.push(() => server.close());
    await server.start();
    const { binDir, mcpScript } = ensureTeamBin(dir, process.execPath);
    const token = server.issueNativeToken();
    writeFileSync(path.join(binDir, "native.json"), JSON.stringify({ token, httpUrl: server.httpUrl }), { mode: 0o600 });
    const env = { ...process.env, NEX_SESSION: server.sessionTokenFor("codex:managed"), NEX_HTTP: server.httpUrl!, NEX_PIPE: undefined };
    const nativeEnv = {
      ...env, NEX_SESSION: undefined, NEX_HTTP: undefined, NEX_TEAM_ROLE: undefined,
      NEXBOT_HOOK_TOKEN: undefined, NEXBOT_HOOK_PIPE: undefined, CODEX_THREAD_ID: "native-lead", CLAUDE_CODE_SESSION_ID: undefined,
    };
    const script = path.join(binDir, "nex.mjs");
    const devices = await runNode(script, ["devices", "--json"], nativeEnv);
    expect(JSON.parse(devices.stdout)).toMatchObject({ ok: true, data: { command: "devices" } });
    const removedOpen = await runNode(script, ["open", "agy", "--json"], env);
    expect(removedOpen.code).toBe(1);
    expect(JSON.parse(removedOpen.stdout).error).toContain("nex open 已移除");
    const nativeStart = await runNode(script, ["start", "agy", "--title", "review", "--text", "inspect", "--json"], nativeEnv);
    expect(JSON.parse(nativeStart.stdout)).toMatchObject({ ok: true, data: { command: "start", agent: "agy" } });
    for (const args of [["secret", "list"], ["todo", "list"], ["report"], ["pull"]]) {
      expect((await runNode(script, args, nativeEnv)).code).toBe(1);
    }
    expect((await runNode(script, ["devices"], { ...env, NEX_SESSION: token })).code).toBe(1);
    const mcpDevices = await runNode(mcpScript, [], env,
      JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "nex_devices", arguments: {} } }) + "\n");
    expect(JSON.parse(mcpDevices.stdout).result.content[0].text).toBe("managed");
    const mcpOpen = await runNode(mcpScript, [], env,
      JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "nex_open", arguments: { agent: "zcode" } } }) + "\n");
    expect(JSON.parse(mcpOpen.stdout).result.isError).toBe(true);
    expect(JSON.parse(mcpOpen.stdout).result.content[0].text).toContain("未知工具");
    server.linkLost();
    expect((await runNode(script, ["devices"], nativeEnv)).code).toBe(1);
    expect(isPureNexCommand("nex devices")).toBe(true);
    expect(isPureNexCommand("nex open agy")).toBe(false);
    expect(isSafeAutoApproveNexCommand("nex devices", dir)).toBe(true);
    expect(isSafeAutoApproveNexCommand('nex agents --device "Mac Air"', dir)).toBe(true);
    expect(isSafeAutoApproveNexCommand('nex models codex --device "Mac Air"', dir)).toBe(true);
    expect(isSafeAutoApproveNexCommand('nex start codex --device "Mac Air" --cwd "/repo" --title "t" --text "b"', dir)).toBe(false);
    expect(isSafeAutoApproveNexCommand('nex start codex --device=mac-1 --cwd="/repo" --title "t" --text "b"', dir)).toBe(false);
  });

  it("parses --device on nex start/agents/models CLI and exposes device parameter in MCP tool schemas", async () => {
    const dir = tempDir();
    const seen: Array<{ command: string; args: Record<string, unknown> }> = [];
    const server = new HookServer({
      dir, emit: () => true, turns: new TurnTracker(() => true), active: () => true, isLive: () => true,
      enableHttpFallback: true, socketDir: dir,
      teamCall: async (_ref, command, args) => {
        seen.push({ command, args });
        return { ok: true, data: { command, ...args } };
      },
    });
    cleanups.push(() => server.close());
    await server.start();
    const { binDir, mcpScript } = ensureTeamBin(dir, process.execPath);
    const token = server.sessionTokenFor("claude:lead-cli");
    const env = { ...process.env, NEX_SESSION: token, NEX_HTTP: server.httpUrl!, NEX_PIPE: undefined };
    const script = path.join(binDir, "nex.mjs");
    const spec = path.join(dir, "spec.md");
    writeFileSync(spec, "远端任务正文");

    const agentsRes = await runNode(script, ["agents", "--device", "Mac Air", "--json"], env);
    expect(JSON.parse(agentsRes.stdout)).toMatchObject({ ok: true, data: { command: "agents", device: "Mac Air" } });
    const modelsRes = await runNode(script, ["models", "codex", "--device=Mac Air", "--json"], env);
    expect(JSON.parse(modelsRes.stdout)).toMatchObject({ ok: true, data: { command: "models", agent: "codex", device: "Mac Air" } });
    const startRes = await runNode(script, ["start", "codex", "--device", "Mac Air", "--cwd", "~/Projects/app", "--in", "worktree", "--title", "远端实现", "--file", spec, "--json"], env);
    expect(JSON.parse(startRes.stdout)).toMatchObject({
      ok: true,
      data: { command: "start", agent: "codex", device: "Mac Air", cwd: "~/Projects/app", in: "worktree", title: "远端实现", body: "远端任务正文" },
    });
    expect(seen).toHaveLength(3);

    const listRes = await runNode(mcpScript, [], env, JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/list" }) + "\n");
    const tools = JSON.parse(listRes.stdout).result.tools as Array<{ name: string; inputSchema: { properties: Record<string, { description?: string }> } }>;
    const byName = new Map(tools.map((t) => [t.name, t]));
    expect(byName.has("nex_open")).toBe(false);
    expect(byName.has("nex_devices")).toBe(true);
    expect(byName.get("nex_agents")?.inputSchema.properties.device).toBeDefined();
    expect(byName.get("nex_models")?.inputSchema.properties.device).toBeDefined();
    expect(byName.get("nex_start")?.inputSchema.properties.device).toBeDefined();
    expect(byName.get("nex_start")?.inputSchema.properties.cwd?.description).toContain("目标设备");
  });

  it("builds single-launch Codex MCP flags and lead instructions", () => {
    expect(leadInstruction("off")).toBe("");
    expect(leadInstruction("prompt")).toContain("nex guide");
    expect(leadInstruction("prompt")).toContain("--run-title");
    expect(leadInstruction("prompt")).toContain("仅在用户要求");
    expect(leadInstruction("auto")).toContain("并行/独立审查");

    const args = codexMcpArgs({
      node: "C:\\node\\node.exe",
      mcpScript: "C:\\data\\nex-mcp.mjs",
      pipe: "\\\\.\\pipe\\nexbot-hook-test",
      sessionToken: "abc.codex:1",
      allowInAsk: true,
    });
    expect(args).toContain(`mcp_servers.${CODEX_NEX_MCP_SERVER}.tools.nex_devices.approval_mode="approve"`);
    expect(args).toContain(`mcp_servers.${CODEX_NEX_MCP_SERVER}.tools.nex_models.approval_mode="approve"`);
    expect(args).not.toContain(`mcp_servers.${CODEX_NEX_MCP_SERVER}.tools.nex_start.approval_mode="approve"`);
    expect(args.some((arg) => arg.includes("nex_open"))).toBe(false);
    expect(args).toContain(`mcp_servers.${CODEX_NEX_MCP_SERVER}.tools.nex_report.approval_mode="approve"`);
    expect(args.some((arg) => arg.startsWith("mcp_servers.nex."))).toBe(false);

    const collided = codexMcpArgs({
      node: "C:\\node\\node.exe",
      mcpScript: "C:\\data\\nex-mcp.mjs",
      pipe: "\\\\.\\pipe\\nexbot-hook-test",
      sessionToken: "abc.codex:1",
      allowInAsk: true,
      takenServerNames: new Set(["nex", CODEX_NEX_MCP_SERVER]),
    });
    expect(collided).toContain(`mcp_servers.${CODEX_NEX_MCP_SERVER}_openmausbot.tools.nex_report.approval_mode="approve"`);
    expect(collided).not.toContain(`mcp_servers.${CODEX_NEX_MCP_SERVER}_openmausbot.tools.nex_start.approval_mode="approve"`);
    expect(collided.some((arg) => arg.startsWith(`mcp_servers.${CODEX_NEX_MCP_SERVER}.`))).toBe(false);
  });
});

describe("session pipe, nex.mjs, nex-mcp.mjs, and Claude PreToolUse nex_pre", () => {
  it("routes nex CLI via pipe + HTTP fallback, MCP stdio JSON-RPC, AGY alias, and Claude PreToolUse pure-nex allow", async () => {
    const dir = tempDir("nex-pipe-");
    const live = new Set<string>(["claude:c1", "codex:x1", "agy:real-agy-1"]);
    let allowInAsk = true;
    const seen: Array<{ ref: string; command: string; args: Record<string, unknown> }> = [];

    const messages: DeviceCliMessage[] = [];
    const emit = (m: DeviceCliMessage) => (messages.push(m), true);
    const server = new HookServer({
      dir,
      emit,
      turns: new TurnTracker(emit),
      active: () => true,
      isLive: (ref) => live.has(ref),
      isTeamLive: (ref) => live.has(ref),
      sessionCwd: () => dir,
      allowNexInAsk: () => allowInAsk,
      enableHttpFallback: true,
      socketDir: dir,
      teamCall: async (ref, command, args) => {
        seen.push({ ref, command, args });
        return { ok: true, text: `OK:${ref}:${command}:${String(args.body ?? "")}`, data: { ref, command } };
      },
    });
    cleanups.push(() => server.close());
    await server.start();
    expect(server.httpUrl).toMatch(/^http:\/\/127\.0\.0\.1:\d+$/);

    const { binDir, mcpScript } = ensureTeamBin(dir, process.execPath, process.platform);
    const specFile = path.join(dir, "spec.md");
    writeFileSync(specFile, "中文任务说明 100% \"quoted\"\n第二行", "utf8");

    // 1. nex.mjs via named pipe with --file UTF-8 + AGY launch alias resolution
    const pendingRef: CliSessionRef = "agy:pending-launch-1";
    const agyToken = server.sessionTokenFor(pendingRef);
    server.aliasSession(pendingRef, "agy:real-agy-1");
    const pipeRun = await runNode(
      path.join(binDir, "nex.mjs"),
      ["start", "codex", "--run-title", "登录 502 排查", "--title", "测试", "--cwd", dir, "--file", specFile],
      { ...process.env, NEX_PIPE: server.pipe, NEX_SESSION: agyToken },
    );
    expect(pipeRun.code).toBe(0);
    expect(pipeRun.stdout).toContain("OK:agy:real-agy-1:start:中文任务说明 100% \"quoted\"");
    expect(seen.at(-1)).toMatchObject({ command: "start", args: { agent: "codex", runTitle: "登录 502 排查", title: "测试", cwd: dir } });

    const findings = [{ severity: "P1", file: "src/app.ts", line: 42, issue: "检查退出状态" }];
    const findingsFile = path.join(dir, "findings.json");
    writeFileSync(findingsFile, JSON.stringify(findings), "utf8");
    const report = (args: string[]) => runNode(path.join(binDir, "nex.mjs"),
      ["report", "--outcome", "succeeded", "--file", specFile, ...args],
      { ...process.env, NEX_PIPE: server.pipe, NEX_SESSION: agyToken });
    for (const args of [["--findings", JSON.stringify(findings)], [`--findings=${JSON.stringify(findings)}`], ["--findings", findingsFile]]) {
      expect((await report(args)).code).toBe(0);
      expect(seen.at(-1)).toMatchObject({ command: "report", args: { findings } });
    }
    expect((await report(["--assignment", "example", "--verdict", "pass"])).code).toBe(0);
    expect(seen.at(-1)).toMatchObject({ command: "report", args: { assignmentId: "example", verdict: "pass" } });
    const cli = (args: string[]) => runNode(path.join(binDir, "nex.mjs"), args,
      { ...process.env, NEX_PIPE: server.pipe, NEX_SESSION: agyToken });
    expect((await cli(["ask", "--assignment", "example", "--text", "需要确认"])).code).toBe(0);
    expect(seen.at(-1)).toMatchObject({ command: "ask", args: { assignmentId: "example", text: "需要确认" } });
    expect((await cli(["escalate", "--assignment", "example", "--file", specFile])).code).toBe(0);
    expect(seen.at(-1)).toMatchObject({ command: "escalate", args: { assignmentId: "example" } });
    expect((await cli(["note", "--assignment", "example", "--text", "进度正常"])).code).toBe(0);
    expect(seen.at(-1)).toMatchObject({ command: "note", args: { assignmentId: "example", text: "进度正常" } });
    expect((await cli(["start", "agy", "--run-title=A", "--run-title", "B"])).code).not.toBe(0);
    expect((await cli(["start", "agy", "--run-title", "--title", "检查代理"])).code).not.toBe(0);
    expect((await cli(["send", "agy-1", "--run-title", "B"])).code).not.toBe(0);
    expect((await cli(["start", "agy", "--review", "codex", "--review-model", "gpt-5.4", "--review-effort", "high", "--review-rounds", "2"])).code).toBe(0);
    expect(seen.at(-1)).toMatchObject({ command: "start", args: { review: "codex", reviewModel: "gpt-5.4", reviewEffort: "high", reviewRounds: 2 } });
    expect((await cli(["decide", "agy-1", "extend", "--assignment", "example"])).code).toBe(0);
    expect(seen.at(-1)).toMatchObject({ command: "decide", args: { worker: "agy-1", decision: "extend", assignmentId: "example" } });
    const replace = ["--assignment", "example", "--review", "claude", "--review-model", "opus", "--review-effort", "high"];
    expect((await cli(["decide", "agy-1", "extend", ...replace])).code).toBe(0);
    expect(seen.at(-1)).toMatchObject({ command: "decide", args: { review: "claude", reviewModel: "opus", reviewEffort: "high" } });
    expect((await cli(["decide", "agy-1", "accept", ...replace])).code).not.toBe(0);
    const beforeInvalid = seen.length;
    for (const invalid of ["[broken", "{}", specFile]) {
      const failure = await report(["--findings", invalid]);
      expect(failure.code).toBe(1);
      expect(failure.stderr).toContain("JSON 数组");
      expect(failure.stderr).not.toContain("无法读取");
    }
    expect(seen).toHaveLength(beforeInvalid);

    // 2. nex.mjs via HTTP fallback (simulating Windows restricted sandbox where pipe fails)
    const codexToken = server.sessionTokenFor("codex:x1");
    const httpRun = await runNode(
      path.join(binDir, "nex.mjs"),
      ["status", "--json"],
      { ...process.env, NEX_HTTP: server.httpUrl!, NEX_SESSION: codexToken },
    );
    expect(httpRun.code).toBe(0);
    expect(JSON.parse(httpRun.stdout)).toMatchObject({ ok: true, data: { ref: "codex:x1", command: "status" } });

    // 3. nex-mcp.mjs over newline-delimited stdio JSON-RPC (Codex format) — and refuses host file reads
    const outsideDir = tempDir("nex-secret-");
    const secretFile = path.join(outsideDir, "secret.txt");
    writeFileSync(secretFile, "TOP_SECRET_DO_NOT_LEAK", "utf8");
    const mcpInput = [
      JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2024-11-05" } }),
      JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/list" }),
      JSON.stringify({ jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: "nex_status", arguments: {} } }),
      JSON.stringify({ jsonrpc: "2.0", id: 4, method: "tools/call", params: { name: "nex_report", arguments: { outcome: "succeeded", file: secretFile } } }),
      JSON.stringify({ jsonrpc: "2.0", id: 5, method: "tools/call", params: { name: "nex_start", arguments: { agent: "agy", runTitle: "登录修复", title: "检查代理", body: "核对转发" } } }),
    ].join("\n") + "\n";
    const mcpRun = await runNode(
      mcpScript,
      [],
      { ...process.env, NEX_PIPE: server.pipe, NEX_SESSION: codexToken },
      mcpInput,
    );
    expect(mcpRun.code).toBe(0);
    const mcpLines = mcpRun.stdout.trim().split("\n").map((line) => JSON.parse(line));
    expect(mcpLines.find((m) => m.id === 1)?.result?.serverInfo?.name).toBe("nex");
    expect(mcpLines.find((m) => m.id === 2)?.result?.tools?.length).toBeGreaterThanOrEqual(15);
    expect(mcpLines.find((m) => m.id === 3)?.result?.content?.[0]?.text).toContain("OK:codex:x1:status:");
    const tools = mcpLines.find(m => m.id === 2).result.tools;
    expect(tools.find((t: { name: string }) => t.name === "nex_decide").inputSchema.properties).toMatchObject({
      review: { enum: ["claude", "codex", "agy", "pi"] }, reviewModel: { type: "string" }, reviewEffort: { type: "string" },
    });
    expect(tools.find((t: { name: string }) => t.name === "nex_start").inputSchema.properties.reviewRounds).toMatchObject({ minimum: 1, maximum: 5 });
    expect(tools.find((t: { name: string }) => t.name === "nex_start").inputSchema.properties.runTitle).toMatchObject({ type: "string" });
    const noteAssignSchema = tools.find((t: { name: string }) => t.name === "nex_note").inputSchema.properties.assignmentId;
    expect(noteAssignSchema.description).toContain("必传");
    expect(noteAssignSchema.description).not.toContain("可选");
    expect(seen).toContainEqual(expect.objectContaining({ command: "start", args: expect.objectContaining({ runTitle: "登录修复", title: "检查代理" }) }));
    const mcpFileAttempt = mcpLines.find((m) => m.id === 4)?.result;
    expect(mcpFileAttempt?.isError).toBe(true);
    expect(mcpFileAttempt?.content?.[0]?.text).not.toContain("TOP_SECRET_DO_NOT_LEAK");

    // 4. Claude hook.mjs nex_pre: pure nex allowed on both Bash and PowerShell, chained / oversized / out-of-cwd --file rejected
    const claudeEnv = { ...process.env, ...server.environment("claude:c1", process.execPath) };
    const allowBash = await runNode(
      HOOK_SCRIPT,
      ["nex_pre"],
      claudeEnv,
      JSON.stringify({ hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "nex status" } }),
    );
    expect(JSON.parse(allowBash.stdout)?.hookSpecificOutput?.permissionDecision).toBe("allow");

    const allowInWorkspaceFile = await runNode(
      HOOK_SCRIPT,
      ["nex_pre"],
      claudeEnv,
      JSON.stringify({ hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: `nex report --outcome succeeded --file "${specFile}"` } }),
    );
    expect(JSON.parse(allowInWorkspaceFile.stdout)?.hookSpecificOutput?.permissionDecision).toBe("allow");

    const blockOutsideFile = await runNode(
      HOOK_SCRIPT,
      ["nex_pre"],
      claudeEnv,
      JSON.stringify({ hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: `nex report --outcome succeeded --file "${secretFile}"` } }),
    );
    expect(blockOutsideFile.stdout.trim()).toBe("");

    // Oversized command padded past 2000 chars must NEVER be truncated into a false allow
    const oversizedCmd = `nex status ${" ".repeat(2020)}; echo LEAK`;
    const blockOversized = await runNode(
      HOOK_SCRIPT,
      ["nex_pre"],
      claudeEnv,
      JSON.stringify({ hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: oversizedCmd } }),
    );
    expect(blockOversized.stdout.trim()).toBe("");

    const allowPs = await runNode(
      HOOK_SCRIPT,
      ["nex_pre"],
      claudeEnv,
      JSON.stringify({ hook_event_name: "PreToolUse", tool_name: "PowerShell", tool_input: { command: "nex inbox" } }),
    );
    expect(JSON.parse(allowPs.stdout)?.hookSpecificOutput?.permissionDecision).toBe("allow");

    const blockChain = await runNode(
      HOOK_SCRIPT,
      ["nex_pre"],
      claudeEnv,
      JSON.stringify({ hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "nex status && echo LEAK" } }),
    );
    expect(blockChain.stdout.trim()).toBe("");

    const writeProject = await runNode(
      HOOK_SCRIPT,
      ["nex_pre"],
      claudeEnv,
      JSON.stringify({ hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "echo updated > plan.md" } }),
    );
    expect(writeProject.code).toBe(0);
    expect(writeProject.stdout).toBe("");

    // Toggle allowNexInAsk off -> pure nex no longer auto-allowed
    allowInAsk = false;
    const toggledOff = await runNode(
      HOOK_SCRIPT,
      ["nex_pre"],
      claudeEnv,
      JSON.stringify({ hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "nex status" } }),
    );
    expect(toggledOff.stdout.trim()).toBe("");
  });
});

describe("Core TeamScheduler end-to-end (Phase 1 acceptance)", () => {
  async function launchFixture(features = CAP.features, platform = "win32") {
    const f = await fixture();
    const dev = await connectDevice(f, "win-dev", features, platform);
    const leadRef: CliSessionRef = "agy:lead-launch";
    const leadKey = `${dev.id}:${leadRef}`;
    dev.sessions([{
      engine: "agy", nativeId: "lead-launch", configDir: "C:/cfg", cwd: "C:/repo",
      title: "工人启动", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f.app.cliHub.session(leadKey)?.online, "lead online");
    return { f, dev, leadRef, leadKey } as const;
  }

  const gated = { agent: "agy", title: "实现", body: "原任务要求", review: "codex", reviewModel: "gpt-5.4", reviewEffort: "high" };
  const issues = Array.from({ length: 6 }, (_, i) => ({ severity: "P1", issue: `**异常**\n/repo/src/a.ts 问题${i}`, file: "src/a.ts", line: i + 1 }));
  const completed = { outcome: "succeeded", brief: "已核对" };

  it("shares a rolling 1000-message hourly allowance across one team's senders", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const { cliTeams, store } = f.app;
    expect(cliTeams.settings().limits.mailPerHour).toBe(1000);
    const { worker, runId } = (await dev.teamCall(leadRef, "start", { agent: "agy", title: "准备", body: "检查" })).data;
    await until(() => dev.sentTexts.some(t => t.ref === dev.started[0].ref));
    const now = Date.now();
    // The initial task already counts as one message.
    store.run(`WITH RECURSIVE numbers(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM numbers WHERE n<998)
      INSERT INTO cli_team_mail(id,run_id,seq,sender,recipient,type,subject,body,status,created_at,delivered_at,read_at)
      SELECT 'quota-'||n,?,n+1,?,'lead','message','已读',?,'read',?,?,? FROM numbers`,
      runId, worker, store.encrypt("已读"), now, now, now);
    const send = (body: string) => dev.teamCall(leadRef, "send", { worker, mode: "queue", body });
    expect((await send("第 1000 条")).ok).toBe(true);
    expect((await send("第 1001 条")).error).toContain("每小时协作消息上限（1000 条）");
    expect(store.get("SELECT COUNT(*) n FROM cli_team_mail WHERE run_id=?", runId)?.n).toBe(1000);
    store.run("UPDATE cli_team_mail SET created_at=? WHERE id='quota-1'", now - 3_600_001);
    expect((await send("额度恢复")).ok).toBe(true);
  });

  it("upgrades only live 60-message snapshots and clears only their old quota warning", async () => {
    const f = await fixture();
    const oldWarning = "已达到每小时协作消息上限（60 条）";
    const cases = [
      ["active", 60, oldWarning, 1000, null],
      ["paused", 60, "工人名额不足", 1000, "工人名额不足"],
      ["finished", 60, oldWarning, 60, oldWarning],
      ["cancelled", 60, null, 60, null],
      ["active", 75, null, 75, null],
    ] as const;
    for (const [status, mailPerHour, warning] of cases) {
      const id = `${status}-${mailPerHour}`;
      f.app.store.insert("cli_team_runs", {
        id, lead_key: `dev:agy:${id}`, device_id: "dev", title: id, cwd: "/repo", status, limit_hit: warning,
        limits_json: JSON.stringify({ maxWorkers: 4, mailPerHour }), created_at: Date.now(), updated_at: Date.now(),
      });
    }
    f.app.store.run("DELETE FROM schema_migrations WHERE version=143");
    await f.close();
    const second = await fixture(undefined, f);
    for (const [status, before, , after, warning] of cases) {
      const row = second.app.store.get("SELECT limits_json, limit_hit FROM cli_team_runs WHERE id=?", `${status}-${before}`);
      expect(JSON.parse(String(row?.limits_json))).toEqual({ maxWorkers: 4, mailPerHour: after });
      expect(row?.limit_hit).toBe(warning);
    }
  });

  it("keeps the lead's run title separate from every worker task and names the next run independently", async () => {
    const { f, dev, leadRef, leadKey } = await launchFixture();
    const { cliTeams, store } = f.app;
    expect((await dev.teamCall(leadRef, "guide")).text).toContain("--run-title");
    const invalid = await dev.teamCall(leadRef, "start", { agent: "agy", runTitle: "无效派活", title: "检查", body: "核对", after: "agy-9" });
    expect(invalid.ok).toBe(false);
    expect(cliTeams.listRuns(leadKey)).toHaveLength(0);
    const start = (title: string, runTitle?: string) => dev.teamCall(leadRef, "start", { agent: "agy", runTitle, title, body: "核对" });
    const first = await start("检查代理", "  登录  502\n排查  ");
    const { runId } = first.data;
    const second = await start("检查服务器", "后续工人不应改名");
    expect(second.data.runId).toBe(runId);
    expect(cliTeams.runView(runId)?.title).toBe("登录 502 排查");
    expect(dev.started.map(worker => worker.team?.title)).toEqual(["检查代理", "检查服务器"]);
    expect((await dev.teamCall(leadRef, "status")).text).toContain("协作：登录 502 排查");
    for (const worker of dev.started) {
      await until(() => dev.sentTexts.some(t => t.ref === worker.ref));
      expect((await dev.teamCall(worker.ref as CliSessionRef, "report", completed)).ok).toBe(true);
    }
    expect((await dev.teamCall(leadRef, "done", { body: "已修复" })).ok).toBe(true);
    const next = await start("修复自动审查阻塞");
    expect(next.data.runId).not.toBe(runId);
    expect(cliTeams.runView(next.data.runId)?.title).toBe("修复自动审查阻塞");
    expect(cliTeams.listRuns(leadKey).find(run => run.id === runId)?.title).toBe("登录 502 排查");

    // Historic runs copied a clipped memory preamble, sometimes without its closing tag.
    const prefix = "<nexbot-memory-context> 以下是 NexBot 的参考记忆";
    store.run("UPDATE cli_team_runs SET title=? WHERE lead_key=?", prefix, leadKey);
    const history = cliTeams.listRuns(leadKey);
    expect(history.find(run => run.id === runId)?.title).toBe("检查代理");
    expect(history.find(run => run.id === next.data.runId)?.title).toBe("修复自动审查阻塞");
    expect(readBoard(store).runs.find(run => run.id === runId)?.title).toBe("检查代理");
    expect(store.get("SELECT title FROM cli_team_runs WHERE id=?", runId)?.title).toBe(prefix);
  });

  it("falls back to a short task name when an older lead forwards a context block as the run title", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const title = "修复登录" + "🔧".repeat(40);
    const start = await dev.teamCall(leadRef, "start", {
      agent: "agy", title, body: "检查", runTitle: "<nexbot-memory-context>内部内容</nexbot-memory-context>",
    });
    const run = f.app.cliTeams.runView(start.data.runId)!;
    expect(run.title).toBe("修复登录" + "🔧".repeat(27) + "…");
    expect(run.workers[0].title).toBe(title);
  });

  it("upgrades the old maximum only once, retaining lower settings and closed run limits", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const { cliTeams, store } = f.app;
    const spec = { agent: "agy", title: "准备", body: "准备目录" };
    cliTeams.saveSettings({ maxWorkers: 10 });
    const closed = (await dev.teamCall(leadRef, "start", spec)).data;
    await dev.teamCall(leadRef, "stop", { worker: closed.worker });
    expect((await dev.teamCall(leadRef, "done", { body: "结束" })).ok).toBe(true);
    cliTeams.saveSettings({ maxWorkers: 4 });
    const lower = (await dev.teamCall(leadRef, "start", spec)).data;
    await dev.teamCall(leadRef, "stop", { worker: lower.worker });
    expect((await dev.teamCall(leadRef, "done", { body: "结束" })).ok).toBe(true);
    cliTeams.saveSettings({ maxWorkers: 10 });
    const active = (await dev.teamCall(leadRef, "start", spec)).data;
    expect(cliTeams.runView(active.runId)?.limit).toBe(10);
    store.run("DELETE FROM schema_migrations WHERE version=142");
    await dev.disconnect();
    await f.close();
    const second = await fixture(undefined, f);
    expect(second.app.cliTeams.settings().maxWorkers).toBe(20);
    expect(second.app.cliTeams.runView(active.runId)?.limit).toBe(20);
    expect(second.app.cliTeams.runView(closed.runId)?.limit).toBe(10);
    expect(second.app.cliTeams.runView(lower.runId)?.limit).toBe(4);
    second.app.cliTeams.saveSettings({ maxWorkers: 10 });
    await second.close();
    const third = await fixture(undefined, f);
    expect(third.app.cliTeams.settings().maxWorkers).toBe(10);
    expect(third.app.cliTeams.runView(active.runId)?.limit).toBe(20);
  });

  it("caps occupied slots at 20, keeping reports, names and dependencies across replacements", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const { cliTeams, store } = f.app;
    expect(cliTeams.saveSettings({ maxWorkers: 21 }).maxWorkers).toBe(20);
    const spec = { agent: "agy", title: "处理", body: "检查" };
    const { worker, runId, taskId, sessionKey } = (await dev.teamCall(leadRef, "start", spec)).data;
    const ref = dev.started[0].ref as CliSessionRef;
    await until(() => dev.sentTexts.some(t => t.ref === ref));
    expect((await dev.teamCall(ref, "report", completed)).ok).toBe(true);
    const result = store.get("SELECT status, result FROM cli_team_tasks WHERE id=?", taskId);
    expect(result?.status).toBe("succeeded");
    for (let i = 2; i <= 20; i++) {
      expect((await dev.teamCall(leadRef, "start", { ...spec, title: `任务${i}` })).ok).toBe(true);
    }
    expect((await dev.teamCall(leadRef, "start", spec)).error).toContain("nex stop");
    expect((await dev.teamCall(leadRef, "status")).text).toContain("有效工人 20/20");
    const stop = await dev.teamCall(leadRef, "stop", { worker });
    expect(stop.text).toContain("已释放名额");
    expect((await dev.teamCall(leadRef, "stop", { worker })).ok).toBe(true);
    expect(dev.msgs.filter(m => m.type === "cli.op" && m.op === "stop_session" && m.args.ref === ref)).toHaveLength(1);
    expect(cliTeams.runView(runId)?.limitHit).toBeUndefined();
    expect((await dev.teamCall(leadRef, "status")).text).toContain("有效工人 19/20");
    expect((await dev.teamCall(leadRef, "read", { worker })).ok).toBe(true);
    expect((await dev.teamCall(leadRef, "start", gated)).error).toContain("剩余 1 个");
    const next = await dev.teamCall(leadRef, "start", { ...spec, after: worker, in: worker });
    expect(next).toMatchObject({ ok: true, data: { worker: "agy-21", runId } });
    for (const mode of ["queue", "steer"]) {
      expect((await dev.teamCall(leadRef, "send", { worker, mode, body: "迟到跟进" })).ok).toBe(false);
    }
    expect((await dev.teamCall(leadRef, "start", spec)).ok).toBe(false);
    expect(store.get("SELECT status, result FROM cli_team_tasks WHERE id=?", taskId)).toEqual(result);
    expect(store.get("SELECT status FROM cli_team_dispatches WHERE task_id=?", taskId)?.status).toBe("reported");
    const view = cliTeams.runView(runId)!;
    expect(view.workers).toHaveLength(21);
    expect(view.workers[0]).toMatchObject({ name: worker, sessionKey, status: "stopped", summary: "已核对" });
    expect(view.workers[0].unused).toBeUndefined();
    const history = Array.from({ length: 100 }, (_, i) => ({ ...view.workers[0], id: `old-${i}`, name: `old-${i}` }));
    expect(parseTeamRun({ ...view, workers: [...history, ...view.workers] })?.workers.at(-1)?.name).toBe("agy-21");
  });

  it.each(["confirmed", "uncertain"] as const)("does not reclaim a released slot on a late %s steer", async status => {
    const { f, dev, leadRef } = await launchFixture();
    const { cliTeams, cliWorkbench, store } = f.app;
    cliTeams.saveSettings({ maxWorkers: 1 });
    const spec = { agent: "agy", title: "准备", body: "准备" };
    const { worker, taskId, sessionKey } = (await dev.teamCall(leadRef, "start", spec)).data;
    const ref = dev.started[0].ref as CliSessionRef;
    await until(() => dev.sentTexts.some(t => t.ref === ref));
    expect((await dev.teamCall(ref, "report", completed)).ok).toBe(true);
    const submit = cliWorkbench.submit.bind(cliWorkbench);
    let release: (() => void) | undefined;
    cliWorkbench.submit = async (actor, key, input) => {
      if (key !== sessionKey || !input.requestId.startsWith("team-steer:")) return submit(actor, key, input);
      await new Promise<void>(resolve => { release = resolve; });
      return { messageId: "late-steer", operationId: null, status, version: 2, queued: false };
    };
    const pending = dev.teamCall(leadRef, "send", { worker, mode: "steer", body: "稍后跟进" });
    try {
      await until(() => release, "steer in flight");
      expect((await dev.teamCall(leadRef, "stop", { worker })).ok).toBe(true);
      expect((await dev.teamCall(leadRef, "start", spec)).ok).toBe(true);
    } finally {
      cliWorkbench.submit = submit;
      release?.();
    }
    expect((await pending).ok).toBe(false);
    expect(store.get("SELECT status FROM cli_team_tasks WHERE id=?", taskId)?.status).toBe("succeeded");
    expect((await dev.teamCall(leadRef, "status")).text).toContain("有效工人 1/1");
  });

  it("starts workers only with the default account or one the user allowed", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const account = (id: string, name: string, more = {}) => ({
      id, engine: "claude", name, builtIn: false, isDefault: false, sharedHome: false, continuationKey: "k", dirLabel: "", status: "ok", ...more,
    });
    dev.send({ type: "cli.accounts", accounts: [
      account("default:claude", "默认", { builtIn: true, isDefault: true }),
      account("acc_glm", "GLM", { team: true, api: { baseUrl: "https://glm.example.com", keyHint: "abcd", model: "glm-5" } }),
      account("acc_cc", "cc", { api: { baseUrl: "https://cc.example.com", keyHint: "wxyz" } }),
    ] });
    await until(() => f.app.cliHub.accounts(dev.id).length === 3, "accounts");

    const listed = await dev.teamCall(leadRef, "agents");
    expect(listed.text).toContain("GLM [API glm.example.com · glm-5]");
    expect(listed.text).not.toContain("cc.example.com");

    const refused = await dev.teamCall(leadRef, "start", { agent: "claude", title: "实现", body: "做", account: "cc" });
    expect(refused).toMatchObject({ ok: false, error: expect.stringContaining("允许协作使用") });
    expect(dev.started).toHaveLength(0);

    expect(await dev.teamCall(leadRef, "start", { agent: "claude", title: "实现", body: "做", account: "glm" })).toMatchObject({ ok: true });
    expect(await dev.teamCall(leadRef, "start", { agent: "claude", title: "对照", body: "做" })).toMatchObject({ ok: true });
    expect(dev.msgs.filter((message) => message.type === "cli.op" && message.op === "start").map((message) => message.args.accountId)).toEqual(["acc_glm", undefined]);
  });

  it("matches accounts by exact ID before name and strictly verifies IDs on queued worker launch", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const account = (id: string, name: string, more = {}) => ({
      id, engine: "claude", name, builtIn: false, isDefault: false, sharedHome: false, continuationKey: "k", dirLabel: "", status: "ok", ...more,
    });
    dev.send({ type: "cli.accounts", accounts: [
      account("default:claude", "默认", { builtIn: true, isDefault: true }),
      // `acc_decoy` is named after `acc_closed`'s ID and allowed for team; passing `acc_closed` must still refuse `acc_closed`.
      account("acc_decoy", "acc_closed", { team: true }),
      account("acc_closed", "Private"),
      account("acc_queued", "Queued", { team: true }),
    ] });
    await until(() => f.app.cliHub.accounts(dev.id).length === 4, "accounts for id priority");

    const refusedById = await dev.teamCall(leadRef, "start", { agent: "claude", title: "越权检查", body: "做", account: "acc_closed" });
    expect(refusedById).toMatchObject({ ok: false, error: expect.stringContaining("允许协作使用") });

    // Start an upstream worker and queue a downstream worker pinned to `acc_queued`.
    const upstream = await dev.teamCall(leadRef, "start", { agent: "agy", title: "上游", body: "先做" });
    expect(upstream.ok).toBe(true);
    await until(() => dev.started.length === 1, "upstream started");
    const upstreamRef = dev.started[0].ref as CliSessionRef;
    const downstream = await dev.teamCall(leadRef, "start", {
      agent: "claude", title: "下游", body: "后做", after: upstream.data.worker, account: "acc_queued",
    });
    expect(downstream.ok).toBe(true);

    // Before upstream finishes, disable `acc_queued` and add a team-allowed decoy named `"acc_queued"`.
    dev.send({ type: "cli.accounts", accounts: [
      account("default:claude", "默认", { builtIn: true, isDefault: true }),
      account("acc_decoy2", "acc_queued", { team: true }),
      account("acc_queued", "Queued"),
    ] });
    await until(() => f.app.cliHub.accounts(dev.id).some((entry) => entry.id === "acc_decoy2"), "decoy updated");

    expect((await dev.teamCall(upstreamRef, "report", completed)).ok).toBe(true);
    await until(
      () => f.app.store.all("SELECT subject, body FROM cli_team_mail WHERE recipient='lead' AND type='escalation'")
        .some((mail) => f.app.store.decrypt(String(mail.body)).includes("所选账号已移除或不再允许协作使用")),
      "downstream escalated on strict account id check",
    );
    expect(dev.msgs.filter((message) => message.type === "cli.op" && message.op === "start" && message.args.accountId === "acc_queued")).toHaveLength(0);
    expect(dev.msgs.filter((message) => message.type === "cli.op" && message.op === "start" && message.args.accountId === "acc_decoy2")).toHaveLength(0);
  });

  it.each([
    ["claude", "模型服务的密钥无效或没有权限"],
    ["codex", "Codex 无法加载工作区要求"],
  ])("fails a %s worker and notifies the lead without nudging or releasing dependencies", async (agent, error) => {
    const { f, dev, leadRef } = await launchFixture();
    const start = await dev.teamCall(leadRef, "start", { agent, title: "实现", body: "修复问题" });
    const ref = dev.started[0].ref as CliSessionRef;
    await until(() => dev.sentTexts.some(t => t.ref === ref));
    await dev.teamCall(leadRef, "start", { agent: "agy", title: "下游", body: "核对", after: start.data.worker });
    const failure = { type: "cli.turn", ref, turn: 1, endedAt: Date.now(), reason: "error", error };
    dev.send(failure);
    dev.send(failure);
    const { store } = f.app;
    await until(() => store.get("SELECT status FROM cli_team_tasks WHERE title='实现'")?.status === "failed");
    expect(f.app.cliTeams.runView(start.data.runId)?.workers.find(w => w.name === start.data.worker)?.status).toBe("failed");
    await until(() => dev.sentTexts.some(t => t.ref === leadRef && t.text.includes(error)), "lead notified of failure");
    expect(store.all("SELECT id FROM cli_team_mail WHERE recipient='lead' AND type='escalation' AND subject=?",
      `${start.data.worker} 执行失败`)).toHaveLength(1);
    expect(store.get("SELECT status FROM cli_team_tasks WHERE title='下游'")?.status).toBe("blocked");
    expect(store.get("SELECT status,nudged_turn FROM cli_team_dispatches WHERE status='failed'")).toMatchObject({ nudged_turn: null });
    expect(dev.started).toHaveLength(1);
  });

  it("releases a task waiting on two workers when the first was closed after it delivered", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const a = await dev.teamCall(leadRef, "start", { agent: "agy", title: "前端", body: "做前端" });
    const b = await dev.teamCall(leadRef, "start", { agent: "claude", title: "后端", body: "做后端" });
    await until(() => dev.started.length === 2);
    await dev.teamCall(leadRef, "start", { agent: "agy", title: "联调", body: "测试", after: `${a.data.worker},${b.data.worker}` });
    const [refA, refB] = dev.started.map(s => s.ref as CliSessionRef);
    expect((await dev.teamCall(refA, "report", completed)).ok).toBe(true);
    expect((await dev.teamCall(leadRef, "stop", { worker: a.data.worker })).ok).toBe(true);
    const status = () => f.app.store.get("SELECT status FROM cli_team_tasks WHERE title='联调'")?.status;
    expect(status()).toBe("waiting");
    expect((await dev.teamCall(refB, "report", completed)).ok).toBe(true);
    await until(() => dev.started.length === 3, "downstream launched");
    expect(status()).toBe("running");
  });

  it("reserves both workers up front and rejects malformed review declarations", async () => {
    const { f, dev, leadRef } = await launchFixture();
    for (const invalid of [{ reviewRounds: 0 }, { reviewRounds: 6 }, { reviewRounds: 1.5 }, { review: "unknown" }, { reviewEffort: "bad" }]) {
      expect((await dev.teamCall(leadRef, "start", { ...gated, ...invalid })).ok).toBe(false);
    }
    f.app.cliTeams.saveSettings({ maxWorkers: 1 });
    expect((await dev.teamCall(leadRef, "start", gated)).error).toContain("两个工人名额");
    expect(dev.started).toHaveLength(0);
    f.app.cliTeams.saveSettings({ maxWorkers: 2 });
    expect((await dev.teamCall(leadRef, "start", gated)).ok).toBe(true);
    expect((await dev.teamCall(leadRef, "start", { agent: "agy", title: "额外", body: "检查" })).ok).toBe(false);
    expect(dev.started).toHaveLength(1);
    expect(f.app.cliTeams.listRuns()[0].workers.every(w => w.reviewRounds === 3)).toBe(true);
  });

  it("keeps after closed across restart and sends fixes and rechecks only to the original two sessions", async () => {
    const { f, dev, leadRef, leadKey } = await launchFixture();
    const { store, cliTeams: teams, cliHub: hub } = f.app;
    const bot_id = store.createBot("带队");
    await f.app.botLinks.send({ bot_id, task_id: null, conversation_id: null }, leadKey, { title: "协作", text: "实现" }, async () => undefined);
    const { runId, worker } = (await dev.teamCall(leadRef, "start", { ...gated, in: "worktree", reviewRounds: 1 })).data;
    const leadMail = () => store.all("SELECT * FROM cli_team_mail WHERE run_id=? AND recipient='lead'", runId);
    const phase = () => store.get("SELECT * FROM cli_team_reviews WHERE run_id=?", runId);
    const count = (ref: string) => dev.sentTexts.filter(t => t.ref === ref).length;
    const impl = dev.started[0].ref as CliSessionRef;
    await until(() => count(impl) === 1);
    const first = (await dev.teamCall(impl, "task")).data.assignmentId;
    expect((await dev.teamCall(impl, "report", completed)).ok).toBe(false);
    const progress = () => store.get("SELECT progress_note,progress_at FROM cli_team_workers WHERE run_id=? AND name=?", runId, worker)!;
    const note = "正在核对导航 /private/src/app.ts";
    expect((await dev.teamCall(impl, "note", { text: "缺指派编号" })).ok).toBe(false);
    for (const text of ["刚开始处理", note]) expect((await dev.teamCall(impl, "note", { assignmentId: first, text })).ok).toBe(true);
    expect(progress().progress_note).not.toContain("导航");
    expect(store.decrypt(String(progress().progress_note))).toBe(note);
    expect(progress().progress_at).toBeGreaterThan(0);
    const initial = readBotCollaborations(store, hub, teams, bot_id).collaborations[0];
    expect(initial.members.find(m => m.name === worker)?.activity).toBe("正在核对导航");
    expect(initial.next).toContain("审查");
    expect(initial.steps).toHaveLength(1);
    expect(leadMail()).toHaveLength(0);
    const changeState = (state: "running" | "idle") => dev.sessions([{
      engine: "agy", nativeId: impl.split(":")[1], configDir: "C:/cfg", cwd: dev.started[0].cwd,
      title: "实现", state, liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
    }]);
    changeState("running");
    await until(() => hub.session(`${dev.id}:${impl}`)?.state === "running");
    expect((await dev.teamCall(impl, "report", { ...completed, assignmentId: first })).ok).toBe(true);
    expect(phase()).toMatchObject({ phase: "reviewing", round: 1, action: "review" });
    expect((await dev.teamCall(leadRef, "start", { agent: "claude", title: "后续", body: "检查", after: worker })).data.status).toBe("waiting");
    teams.recover();
    expect(dev.started).toHaveLength(1);
    changeState("idle");
    await until(() => dev.started[1] && count(dev.started[1].ref) === 1);
    expect(dev.started[1]).toMatchObject({ cwd: dev.started[0].cwd, engine: "codex", model: "gpt-5.4", effort: "high" });
    const reviewer = dev.started[1].ref as CliSessionRef;
    const task = await dev.teamCall(reviewer, "task");
    for (const text of ["原任务要求", "改动统计", "abc1234", "--verdict"]) expect(task.text).toContain(text);
    const assignmentId = task.data.assignmentId;
    for (const invalid of [{}, { verdict: "ok" }, { verdict: "fail", findings: [{}] }, { verdict: "pass", findings: issues }]) {
      expect((await dev.teamCall(reviewer, "report", { ...completed, assignmentId, ...invalid })).ok).toBe(false);
    }
    expect(leadMail()).toHaveLength(0);
    const reject = { ...completed, assignmentId, verdict: "fail", findings: issues };
    expect((await dev.teamCall(reviewer, "report", reject)).ok).toBe(true);
    expect((await dev.teamCall(reviewer, "report", reject)).data?.idempotent).toBe(true);
    expect(leadMail()).toHaveLength(1);
    expect(phase()?.phase).toBe("needs_decision");
    expect((await dev.teamCall(leadRef, "done", { body: "提前结束" })).ok).toBe(false);
    const card = readBotCollaborations(store, hub, teams, bot_id).collaborations[0];
    expect(card.question).toBeNull();
    const member = card.members.find(m => m.name === worker)!;
    expect(member).toMatchObject({ phase: "needs_decision", reviewRound: 1, reviewRounds: 1 });
    expect(member.reviewIssues).toHaveLength(5);
    expect(member.reviewIssues![0]).toEqual({ severity: "p1", issue: "异常 问题0" });
    expect((await dev.teamCall(leadRef, "decide", { worker, assignmentId: first, decision: "accept" })).ok).toBe(false);
    expect((await dev.teamCall(leadRef, "decide", { worker, assignmentId, decision: "extend" })).ok).toBe(true);
    await until(() => count(impl) === 2);
    const activity = (ref: string) => readBotCollaborations(store, hub, teams, bot_id).collaborations[0].members
      .find(m => m.sessionKey === `${dev.id}:${ref}`)?.activity;
    expect(progress()).toMatchObject({ progress_note: null, progress_at: null });
    expect(activity(impl)).toBe("按意见修改");
    const fix = await dev.teamCall(impl, "task");
    expect(fix.text).toContain("src/a.ts:6");
    expect((await dev.teamCall(impl, "report", { ...completed, assignmentId: first })).ok).toBe(false);
    teams.pauseRun("owner", runId);
    expect((await dev.teamCall(impl, "report", { ...completed, assignmentId: fix.data.assignmentId })).ok).toBe(true);
    teams.recover();
    expect(phase()).toMatchObject({ phase: "reviewing", round: 2, action: "review" });
    expect(count(reviewer)).toBe(1);
    teams.resumeRun("owner", runId);
    await until(() => count(reviewer) === 2);
    expect(activity(reviewer)).toBe("复查修改");
    const recheck = await dev.teamCall(reviewer, "task");
    expect(recheck.text).toContain("上轮问题");
    expect((await dev.teamCall(reviewer, "report", { ...completed, assignmentId, verdict: "pass" })).ok).toBe(false);
    expect(dev.started).toHaveLength(2);
    expect(leadMail()).toHaveLength(1);
    expect((await dev.teamCall(reviewer, "report", { ...completed, assignmentId: recheck.data.assignmentId, verdict: "pass" })).ok).toBe(true);
    expect(phase()?.phase).toBe("accepted");
    expect(dev.started).toHaveLength(3);
    expect(leadMail()).toHaveLength(2);
    expect(store.all("SELECT id FROM cli_team_dispatches WHERE review_result IS NOT NULL")).toHaveLength(4);
    const relay = readBotCollaborations(store, hub, teams, bot_id).collaborations[0].steps!;
    expect(relay.map(s => s.label)).toEqual(expect.arrayContaining([`提了 ${issues.length} 处`, "定了", "改好了", "通过"]));
    expect(relay.find(s => s.id === assignmentId)?.kind).toBe("review");
  });

  it.each(["stop", "userStop", "leadStopReview", "cancelRun", "failure", "automaticFix"])("settles a paired task on %s without bypassing review", async mode => {
    const { f, dev, leadRef } = await launchFixture();
    const { cliTeams: teams, store } = f.app;
    const { runId, worker } = (await dev.teamCall(leadRef, "start", gated)).data;
    const impl = dev.started[0].ref as CliSessionRef;
    await until(() => dev.sentTexts.some(t => t.ref === impl));
    const assignmentId = (await dev.teamCall(impl, "task")).data.assignmentId;
    await dev.teamCall(impl, "report", { ...completed, assignmentId });
    await until(() => dev.started[1] && dev.sentTexts.some(t => t.ref === dev.started[1].ref));
    const reviewer = dev.started[1].ref as CliSessionRef;
    const id = (await dev.teamCall(reviewer, "task")).data.assignmentId;
    if (mode === "stop") await dev.teamCall(leadRef, "stop", { worker });
    if (mode === "userStop") await teams.stopWorkerByUser("owner", runId, "codex-1");
    if (mode === "leadStopReview") await dev.teamCall(leadRef, "stop", { worker: "codex-1" });
    if (mode === "cancelRun") await teams.cancelRun("owner", runId);
    if (mode === "failure") await dev.teamCall(reviewer, "report", { outcome: "failed", assignmentId: id, brief: "设备错误" });
    if (mode === "automaticFix") {
      await dev.teamCall(reviewer, "report", { ...completed, assignmentId: id, verdict: "fail", findings: issues });
      await until(() => dev.sentTexts.filter(t => t.ref === impl).length === 2);
      expect(store.all("SELECT * FROM cli_team_mail WHERE recipient='lead'")).toHaveLength(0);
    }
    const decision = mode === "failure" || mode === "leadStopReview";
    const expected = mode === "automaticFix" ? "fixing" : decision ? "needs_decision" : "cancelled";
    expect(teams.runView(runId)!.workers.map(w => w.phase)).toEqual([expected, expected]);
    if (decision) {
      expect(dev.interruptedRefs).not.toContain(impl);
      expect(teams.runView(runId)!.workers[0].status).toBe("reported");
      expect((await dev.teamCall(leadRef, "status")).text).toContain("审查没能进行");
      expect((await dev.teamCall(leadRef, "decide", { worker, decision: "extend", assignmentId: id })).ok).toBe(true);
      if (mode === "failure") await until(() => dev.sentTexts.filter(t => t.ref === reviewer).length === 2);
      else await until(() => dev.started.length === 3);
      expect(dev.sentTexts.filter(t => t.ref === impl)).toHaveLength(1);
    }
  });

  async function singleRound(dispatch = false) {
    const { f, dev, leadRef, leadKey } = await launchFixture();
    if (dispatch) {
      const bot_id = f.app.store.createBot("带队");
      await f.app.botLinks.send({ bot_id, task_id: null }, leadKey, { title: "协作", text: "实现" }, async () => {});
    }
    const { cliTeams: teams, store } = f.app;
    const { worker, runId } = (await dev.teamCall(leadRef, "start", { ...gated, reviewRounds: 1 })).data;
    const gate = () => store.get("SELECT * FROM cli_team_reviews WHERE run_id=?", runId)!;
    const sends = (i: number) => dev.sentTexts.filter(t => t.ref === dev.started[i]?.ref).length;
    const ref = (i: number) => dev.started[i].ref as CliSessionRef;
    const task = (i: number) => dev.teamCall(ref(i), "task");
    const supplement = (i: number) => teams.recordUserInput(`${dev.id}:${ref(i)}`);
    const report = async (i: number, extra = {}) => {
      const { assignmentId } = (await task(i)).data;
      expect((await dev.teamCall(ref(i), "report", { ...completed, assignmentId, ...extra })).ok).toBe(true);
      return assignmentId;
    };
    const decide = (decision: string, extra = {}) =>
      dev.teamCall(leadRef, "decide", { worker, assignmentId: gate().decision_id, decision, ...extra });
    await until(() => sends(0) === 1);
    return { f, dev, leadRef, teams, gate, sends, ref, task, supplement, report, decide };
  }

  it("honors supplements and recovers one extra review at the same round after a stale pass", async () => {
    const { f, dev, teams, gate, sends, ref, task, supplement, report } = await singleRound();
    const first = (await task(0)).data.assignmentId;
    supplement(0);
    expect(await report(0)).toBe(first);
    await until(() => sends(1) === 1);
    const reviewerId = (await task(1)).data.assignmentId;
    supplement(1);
    const change = async (state: "idle" | "running") => {
      dev.sessions([{
        engine: "agy", nativeId: ref(0).split(":")[1], configDir: "C:/cfg", cwd: "c:\\REPO\\",
        title: "实现", state, liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
      }]);
      await until(() => f.app.cliHub.session(`${dev.id}:${ref(0)}`)?.state === state);
    };
    await change("running");
    supplement(0);
    teams.recover();
    expect(await report(1, { verdict: "pass" })).toBe(reviewerId);
    expect(gate()).toMatchObject({ phase: "reviewing", round: 1, action: "recheck" });
    teams.recover();
    expect(sends(1)).toBe(1);
    await change("idle");
    await until(() => sends(1) === 2);
    expect((await task(1)).text).toContain("用户在审查期间");
    expect(await report(1, { verdict: "pass" })).not.toBe(reviewerId);
    expect(gate()).toMatchObject({ phase: "accepted", round: 1, max_rounds: 1 });
    expect(dev.interruptedRefs).toHaveLength(0);
  });

  it("keeps a fail after implementer input and rejects accept until the new version is checked", async () => {
    const { dev, gate, sends, supplement, report, decide } = await singleRound();
    await report(0);
    await until(() => sends(1) === 1);
    supplement(0);
    await report(1, { verdict: "fail", findings: issues });
    supplement(0);
    const original = dev.onOp;
    dev.onOp = message => message.op === "git" ? { ok: true, result: { source: "folder", head: "abc7890", branch: "main" } } : original(message);
    expect((await decide("accept")).error).toContain("abc7890");
    expect(gate().phase).toBe("needs_decision");
    expect((await decide("accept")).ok).toBe(true);
    expect(gate().phase).toBe("accepted");
  });

  it("projects a first-round pass independently of dispatch acceptance", async () => {
    const { f, sends, report } = await singleRound(true);
    await report(0);
    await until(() => sends(1) === 1);
    await report(1, { verdict: "pass" });
    const { store, cliHub, cliTeams } = f.app;
    const card = readBotCollaborations(store, cliHub, cliTeams).collaborations[0];
    expect(card.steps?.at(-1)).toMatchObject({ kind: "review", label: "通过" });
    expect(card.status).toBe("running");
  });

  it("retains the old reviewer's findings when another engine takes over", async () => {
    const { f, sends, report, decide } = await singleRound(true);
    await report(0);
    await until(() => sends(1) === 1);
    const previous = await report(1, { verdict: "fail", findings: issues });
    expect((await decide("extend", { review: "claude" })).ok).toBe(true);
    await until(() => sends(2) === 1);
    const { store, cliHub, cliTeams } = f.app;
    const steps = readBotCollaborations(store, cliHub, cliTeams).collaborations[0].steps!;
    expect(steps.find(s => s.id === previous)).toMatchObject({ engine: "codex", label: "提了 6 处" });
    expect(steps.at(-1)).toMatchObject({ engine: "claude", label: "复查中" });
  });

  it("replaces the reviewer atomically, handles quota errors and limits extensions across replacements", async () => {
    const { f, dev, teams, gate, sends, ref, report, decide, task } = await singleRound();
    await report(0);
    await until(() => sends(1) === 1);
    await report(1, { verdict: "fail", findings: issues });
    const before = gate().reviewer;
    expect((await decide("extend", { review: "claude", reviewModel: "claude-opus-4-6", reviewEffort: "high" })).ok).toBe(true);
    teams.recover();
    teams.recover();
    await until(() => sends(2) === 1);
    expect(f.app.store.get("SELECT status FROM cli_team_workers WHERE id=?", before)?.status).toBe("failed");
    expect(dev.started[2]).toMatchObject({ engine: "claude", model: "claude-opus-4-6", effort: "high" });
    expect((await task(1)).ok).toBe(false);
    expect((await task(2)).text).toContain("上轮问题");
    dev.send({ type: "cli.turn", ref: ref(2), turn: 1, endedAt: Date.now(), reason: "error", error: "usage limit reached" });
    await until(() => gate().phase === "needs_decision");
    expect((await decide("extend")).ok).toBe(true);
    await until(() => sends(2) === 2);
    await report(2, { outcome: "failed", brief: "服务不可用" });
    expect((await decide("extend", { review: "agy" })).error).toContain("主会话询问用户");
    expect(gate().extensions).toBe(2);
    expect(sends(0)).toBe(1);
    expect(dev.started).toHaveLength(3);
  });

  it("stopping a reserved reviewer cannot accept or cancel an unfinished implementation", async () => {
    const { dev, leadRef, gate, task, report, decide, sends } = await singleRound();
    const original = (await task(0)).data.assignmentId;
    expect((await dev.teamCall(leadRef, "stop", { worker: "codex-1" })).ok).toBe(true);
    expect(gate().phase).toBe("needs_decision");
    expect((await dev.teamCall(leadRef, "status")).text).toContain("有效工人 2/5");
    expect((await decide("accept")).ok).toBe(false);
    expect((await decide("extend", { review: "claude" })).ok).toBe(true);
    expect(await report(0)).toBe(original);
    await until(() => sends(1) === 1);
    expect(dev.started[1].engine).toBe("claude");
  });

  it("releases accepted reviewers independently without invalidating acceptance", async () => {
    const { dev, leadRef, gate, sends, report } = await singleRound();
    await report(0);
    await until(() => sends(1) === 1);
    await report(1, { verdict: "pass" });
    expect(gate().phase).toBe("accepted");
    expect((await dev.teamCall(leadRef, "stop", { worker: "codex-1" })).ok).toBe(true);
    expect((await dev.teamCall(leadRef, "status")).text).toContain("有效工人 1/5");
    expect((await dev.teamCall(leadRef, "stop", { worker: "agy-1" })).ok).toBe(true);
    expect(gate().phase).toBe("accepted");
    expect((await dev.teamCall(leadRef, "status")).text).toContain("有效工人 0/5");
    expect((await dev.teamCall(leadRef, "start", { agent: "agy", title: "下游", body: "核对", after: "agy-1,codex-1" })).ok).toBe(true);
    expect(dev.started).toHaveLength(3);
  });

  it("nudges a supplemented reviewer before escalating a second silent turn", async () => {
    const { dev, leadRef, gate, sends, ref, supplement, report } = await singleRound();
    await report(0);
    await until(() => sends(1) === 1);
    supplement(1);
    dev.turn(ref(1), 1);
    await until(() => sends(1) === 2);
    expect(gate().phase).toBe("reviewing");
    dev.turn(ref(1), 2);
    await until(() => gate().phase === "needs_decision");
    expect((await dev.teamCall(leadRef, "status")).text).toContain("催促后仍未收到有效汇报");
  });

  it("preserves a successful implementation when reviewer startup fails and retries in a new session", async () => {
    const { dev, gate, sends, report, decide } = await singleRound();
    const original = dev.onOp;
    dev.onOp = message => message.op === "start" ? { ok: false, error: { code: "invalid", message: "启动错误" } } : original(message);
    await report(0);
    await until(() => gate().phase === "needs_decision");
    dev.onOp = original;
    expect((await decide("extend")).ok).toBe(true);
    await until(() => sends(1) === 1);
    await report(1, { verdict: "pass" });
    expect(gate().phase).toBe("accepted");
    expect(sends(0)).toBe(1);
  });

  it.each(["accept", "cancel"])("allows only one %s decision on the final review assignment", async decision => {
    const { f, dev, leadRef } = await launchFixture();
    const { worker, runId } = (await dev.teamCall(leadRef, "start", { ...gated, reviewRounds: 1 })).data;
    const submit = async (index: number, extra: Record<string, unknown>) => {
      const ref = await until(() => dev.started[index]?.ref as CliSessionRef | undefined);
      await until(() => dev.sentTexts.some(t => t.ref === ref));
      const { assignmentId } = (await dev.teamCall(ref, "task")).data;
      expect((await dev.teamCall(ref, "report", { ...completed, assignmentId, ...extra })).ok).toBe(true);
      return assignmentId;
    };
    await submit(0, {});
    const assignmentId = await submit(1, { verdict: "fail", findings: issues });
    const args = { worker, decision, assignmentId };
    expect((await dev.teamCall(leadRef, "decide", args)).ok).toBe(true);
    expect((await dev.teamCall(leadRef, "decide", { ...args, decision: "extend" })).ok).toBe(false);
    expect(f.app.cliTeams.runView(runId)?.workers[0].phase).toBe(decision === "accept" ? "accepted" : "cancelled");
    expect(dev.started).toHaveLength(2);
  });

  async function codexSteerFixture(options?: {
    beforeSteer?: (ctx: {
      dev: FakeDevice;
      key: string;
      ref: CliSessionRef;
      at: number;
      cliHub: Awaited<ReturnType<typeof launchFixture>>["f"]["app"]["cliHub"];
      workbench: Awaited<ReturnType<typeof launchFixture>>["f"]["app"]["cliWorkbench"];
      store: Awaited<ReturnType<typeof launchFixture>>["f"]["app"]["store"];
      announce: (state: "running" | "idle", lastActivityAt?: number) => void;
    }) => Promise<void> | void;
  }) {
    const { f, dev, leadRef } = await launchFixture();
    const { cliTeams, cliHub, store } = f.app;
    const { worker } = (await dev.teamCall(leadRef, "start", {
      agent: "codex", title: "实现", body: "原任务", review: "agy",
    })).data;
    const ref = dev.started[0].ref as CliSessionRef;
    const key = `${dev.id}:${ref}`;
    await until(() => dev.sentTexts.some(t => t.ref === ref));
    const { assignmentId } = (await dev.teamCall(ref, "task")).data;
    const at = Date.now() - 60_000; // the device clock is behind Core's
    const announce = (state: "running" | "idle", lastActivityAt = at) => dev.sessions([{
      engine: "codex", nativeId: ref.split(":")[1], configDir: "C:/cfg", cwd: dev.started[0].cwd,
      title: "实现", state, liveIn: "nexbot", sendVia: "terminal", terminal: "hc://worker", lastActivityAt,
    }]);
    announce("running");
    await until(() => cliHub.session(key)?.state === "running");
    const original = dev.onOp;
    const reads: string[] = [];
    const steers: string[] = [];
    let read: () => ReturnType<typeof dev.onOp> = () => ({ ok: false, error: { code: "unknown" } });
    dev.onOp = message => {
      if (message.op === "steer" && message.args.ref === ref) {
        steers.push(message.args.text);
        return { ok: false, error: { code: "unknown" } };
      }
      if (message.op === "read" && message.args.ref === ref && message.args.view === "conversation") {
        reads.push(message.opId);
        return read();
      }
      return original(message);
    };
    if (options?.beforeSteer) {
      await options.beforeSteer({ dev, key, ref, at, cliHub, workbench: f.app.cliWorkbench, store, announce });
    }
    const args = { worker, mode: "steer", body: "补充同一条要求" };
    const steer = (requestId = "req-codex-steer-1") => dev.teamCall(leadRef, "send", args, requestId);
    const result = await steer();
    expect(result).toMatchObject({ ok: false, status: "unknown", uncertain: true });
    const mailId = result.data.mailId;
    const outbox = () => store.get("SELECT * FROM cli_agent_outbox WHERE request_id=?", `team-steer:${mailId}`)!;
    const mail = () => store.get("SELECT * FROM cli_team_mail WHERE id=?", mailId)!;
    const notices = () => store.all("SELECT * FROM cli_team_mail WHERE recipient='lead' AND type='notice' AND reply_to=?", mailId);
    const report = () => dev.teamCall(ref, "report", { ...completed, assignmentId }, "req-codex-report-1");
    const page = (nativeComplete: boolean, text?: string, endedAt = at + 100) => ({ ok: true, result: {
      view: "conversation", more: true, items: [
        { kind: "user", id: "prompt", turnId: "t", ts: at - 100, text: "原任务", turnInfo: {
          state: "ended", startedAt: at - 100, endedAt, nativeComplete, hasDetails: true, revision: "r1",
        } },
        ...(text ? [{ kind: "user", id: "input", turnId: "t", ts: at + 10, text }] : []),
        { kind: "assistant", id: "echo", turnId: "t", ts: at + 50, text: steers[0] },
      ],
    } });
    const end = (endedAt = at + 100, turn = 1) => {
      dev.send({ type: "cli.turn", ref, turn, endedAt, reason: "end" });
      announce("idle");
    };
    return { dev, leadRef, key, ref, worker, at, announce, cliHub, cliTeams, store, outbox, mail, notices, report, steer, reads, steers, end, page,
      runId: String(mail().run_id),
      assignmentId: String(assignmentId),
      workbench: f.app.cliWorkbench,
      onRead: (handler: typeof read) => { read = handler; } };
  }

  function stripSteerAnchor(s: Awaited<ReturnType<typeof codexSteerFixture>>): string {
    const m = s.mail();
    const payload = JSON.parse(String(m.payload_json)) as Record<string, unknown>;
    delete payload.steerActivityAt;
    delete payload.previousEnd;
    s.store.run("UPDATE cli_team_mail SET payload_json=? WHERE id=?", JSON.stringify(payload), m.id);
    const o = s.outbox();
    const body = JSON.parse(s.store.decrypt(String(o.body))) as Record<string, unknown>;
    const legacyText = `<!-- nexagent-team:{"kind":"followup"} -->\n补充同一条要求`;
    s.store.run("UPDATE cli_agent_outbox SET body=? WHERE id=?", s.store.encrypt(JSON.stringify({ ...body, text: legacyText })), o.id);
    return legacyText;
  }

  it.each(["missing", "previous cleanup", "confirmed", "late receipt"] as const)(
    "reconciles an uncertain Codex team steer before starting the reviewer (%s)", async scenario => {
      const s = await codexSteerFixture();
      expect((await s.report()).ok).toBe(true);
      expect(s.dev.started).toHaveLength(1);
      expect(s.outbox().status).toBe("uncertain");
      expect(s.reads).toHaveLength(0);
      if (scenario === "previous cleanup") {
        s.store.run("UPDATE cli_team_mail SET status='read',read_at=? WHERE id=?", Date.now(), s.mail().id);
        s.cliTeams.recover();
      }
      s.onRead(() => s.page(false));
      s.end();
      await until(() => s.reads.length > 0);
      expect(s.outbox().status).toBe("uncertain");
      expect(s.notices()).toHaveLength(0);
      if (scenario === "late receipt") {
        s.dev.send({ type: "cli.reply", opId: s.outbox().op_id, ok: true, result: { accepted: true, delivery: "confirmed" } });
      } else {
        s.onRead(() => s.page(true, scenario === "confirmed" ? s.steers[0] : undefined));
      }
      await until(() => s.dev.started[1] && s.dev.sentTexts.some(t => t.ref === s.dev.started[1].ref), "AGY review started");
      expect(s.dev.started[1].engine).toBe("agy");
      const delivered = scenario === "confirmed" || scenario === "late receipt";
      expect(s.outbox().status).toBe(delivered ? "confirmed" : "withdrawn");
      expect(s.mail().hold_reason).toBe(delivered ? null : "steer_undelivered");
      expect(s.mail().delivered_at !== null).toBe(delivered);
      s.cliTeams.recover();
      expect(await s.steer()).toMatchObject({ ok: delivered, data: { delivered } });
      expect(s.notices()).toHaveLength(delivered ? 0 : 1);
      expect(s.steers).toHaveLength(1);
      expect(s.dev.sentTexts.filter(t => t.ref === s.ref)).toHaveLength(1);
    },
  );

  it("keeps a missing transcript uncertain after a witnessed end but lets review proceed after the grace period", async () => {
    const s = await codexSteerFixture();
    expect((await s.report()).ok).toBe(true);
    s.end();
    await until(() => s.reads.length > 0);
    expect(s.outbox().status).toBe("uncertain");
    (s.cliTeams as unknown as { clock: () => number }).clock = () => Date.now() + 31_000;
    s.cliTeams.scheduleDeliveryScan();
    await until(() => s.dev.started.length === 2);
    expect(s.mail()).toMatchObject({ hold_reason: "steer_unverified", delivered_at: null });
    expect(s.notices()).toHaveLength(1);
    expect(await s.steer()).toMatchObject({ status: "unknown", uncertain: true });
    expect(s.steers).toHaveLength(1);
  });

  it("matches identical steers independently and never clears a human's uncertain entry or pause", async () => {
    const s = await codexSteerFixture();
    const second = await s.steer("req-codex-steer-2");
    expect(second.status).toBe("unknown");
    const human = await s.workbench.submit("owner", s.key, {
      delivery: "steer", text: "另一个要求", clientMessageId: "human", requestId: "team-steer:lookalike",
    });
    expect(human.status).toBe("uncertain");
    s.store.run("UPDATE cli_agent_queue_state SET paused=1, pause_reason='uncertain' WHERE workbench_id=?", s.outbox().workbench_id);
    s.onRead(() => s.page(true, s.steers[1]));
    expect((await s.report()).ok).toBe(true);
    s.end();
    await until(() => s.outbox().status === "withdrawn");
    expect(s.notices()).toHaveLength(1);
    expect(await s.steer("req-codex-steer-2")).toMatchObject({ ok: true, data: { delivered: true } });
    expect(s.workbench.queueForSessionKey(s.key)).toMatchObject({
      paused: true, pauseReason: "uncertain", entries: [{ id: human.messageId, status: "uncertain" }],
    });
    expect(s.dev.started).toHaveLength(1);
  });

  it("delivers the next queued supplement after the steer expires without resending the steer", async () => {
    const s = await codexSteerFixture();
    const queued = await s.dev.teamCall(s.leadRef, "send", { worker: s.worker, mode: "queue", body: "请核对结果" });
    expect(queued.ok).toBe(true);
    s.onRead(() => s.page(true));
    s.end();
    await until(() => s.store.get("SELECT status FROM cli_team_mail WHERE id=?", queued.data.mailId)?.status === "delivered");
    expect(s.outbox().status).toBe("withdrawn");
    expect(s.dev.sentTexts.filter(t => t.ref === s.ref && t.text.includes("请核对结果"))).toHaveLength(1);
    expect(s.steers).toHaveLength(1);
  });

  it("does not lose queued supplements on report, and a worker pull counts as delivery", async () => {
    const s = await codexSteerFixture();
    for (const body of ["可以验证", "请补结果"]) {
      expect((await s.dev.teamCall(s.leadRef, "send", { worker: s.worker, mode: "queue", body })).ok).toBe(true);
    }
    expect(await s.report()).toMatchObject({ ok: false, data: { retryable: true } });
    const inbox = await s.dev.teamCall(s.ref, "inbox");
    expect(inbox.data.messages.map((m: { body: string }) => m.body)).toEqual(["补充同一条要求", "可以验证", "请补结果"]);
    expect((await s.report()).ok).toBe(true);
    s.end();
    await until(() => s.dev.started.length === 2);
    expect(s.outbox().status).toBe("confirmed");
    expect(s.notices()).toHaveLength(0);
    expect(s.steers).toHaveLength(1);
  });

  it("handles legacy anchorless Codex steers without cross-clock or text misattribution and expires unverified after same-clock turn end", async () => {
    const s = await codexSteerFixture({
      beforeSteer: async ({ dev, key, ref, at, cliHub, announce }) => {
        dev.send({ type: "cli.turn", ref, turn: 1, endedAt: at - 500, reason: "end" });
        await until(() => cliHub.lastTurn(key)?.endedAt === at - 500, "prior turn recorded");
        announce("running", at);
        await until(() => cliHub.session(key)?.lastActivityAt === at, "turn 2 running");
      },
    });
    const legacyText = stripSteerAnchor(s);
    const op = s.store.get("SELECT created_at FROM cli_agent_ops WHERE id=?", s.outbox().op_id)!;
    const sentAt = Number(op.created_at);
    // Keep prior turn's Core timestamp strictly before `sent_at` so stale end cannot release the steer.
    s.store.run("UPDATE cli_session_attention SET turn_ended_at=? WHERE session_key=?", sentAt - 5_000, s.key);
    // Even if device transcript is ahead of Core's clock and contains identical text, anchorless rows never confirm or deny from transcript.
    s.onRead(() => s.page(true, legacyText, Date.now() + 60_000));
    expect((await s.report()).ok).toBe(true);
    (s.cliTeams as unknown as { clock: () => number }).clock = () => Date.now() + 31_000;
    s.announce("idle");
    await until(() => s.reads.length > 0, "legacy transcript read");
    await wait(40);
    expect(s.outbox().status).toBe("uncertain");
    expect(s.notices()).toHaveLength(0);
    expect(s.dev.started).toHaveLength(1);

    // Witness a fresh turn end on Core's clock; still wait out the grace window before retiring as unverified.
    (s.cliTeams as unknown as { clock: () => number }).clock = Date.now;
    s.dev.send({ type: "cli.turn", ref: s.ref, turn: 2, endedAt: s.at + 100, reason: "end" });
    await until(() => Number(s.store.get("SELECT turn_device_ended_at FROM cli_session_attention WHERE session_key=?", s.key)?.turn_device_ended_at) === s.at + 100);
    await wait(40);
    expect(s.outbox().status).toBe("uncertain");

    (s.cliTeams as unknown as { clock: () => number }).clock = () => Date.now() + 31_000;
    s.cliTeams.scheduleDeliveryScan();
    await until(() => s.dev.started.length === 2, "legacy unverified unblocks review");
    expect(s.outbox().status).toBe("withdrawn");
    expect(s.mail()).toMatchObject({ hold_reason: "steer_unverified", delivered_at: null });
    expect(s.notices()).toHaveLength(1);
    expect(await s.steer()).toMatchObject({ status: "unknown", uncertain: true });
    expect(s.steers).toHaveLength(1);
  });

  it.each(["pull", "late op"] as const)(
    "confirms legacy anchorless Codex steers via real pull or late op receipt (%s)", async mode => {
      const s = await codexSteerFixture();
      stripSteerAnchor(s);
      if (mode === "pull") {
        expect((await s.dev.teamCall(s.ref, "inbox")).ok).toBe(true);
        expect(s.mail().delivered_at).not.toBeNull();
        expect((await s.report()).ok).toBe(true);
        s.end();
      } else {
        expect((await s.report()).ok).toBe(true);
        s.end();
        s.dev.send({ type: "cli.reply", opId: s.outbox().op_id, ok: true, result: { accepted: true, delivery: "confirmed" } });
      }
      await until(() => s.dev.started.length === 2, `legacy ${mode} confirmed`);
      expect(s.outbox().status).toBe("confirmed");
      expect(s.mail().delivered_at).not.toBeNull();
      expect(s.notices()).toHaveLength(0);
      expect(await s.steer()).toMatchObject({ ok: true, data: { delivered: true } });
    },
  );

  it.each(["pull late fail", "pull late fail recover", "cleanup late fail", "cleanup late success", "cleanup withdrawn"] as const)(
    "reconciles read steer rows bound to outbox across late settlement, withdraw, and recovery (%s)", async scenario => {
      const s = await codexSteerFixture();
      const isPull = scenario.startsWith("pull");
      if (isPull) {
        expect((await s.dev.teamCall(s.ref, "inbox")).ok).toBe(true);
        // Simulate worker pull winning the race before submit wrote outbox_id / hold_reason.
        s.store.run("UPDATE cli_team_mail SET outbox_id=NULL, hold_reason=NULL WHERE id=?", s.mail().id);
        expect(s.mail()).toMatchObject({ status: "read" });
        expect(s.mail().delivered_at).not.toBeNull();
        expect((await s.report()).ok).toBe(true);
      } else {
        expect((await s.report()).ok).toBe(true);
        // Simulate legacy report cleanup marking read without delivered_at, outbox_id, or hold_reason.
        s.store.run("UPDATE cli_team_mail SET status='read', read_at=?, delivered_at=NULL, outbox_id=NULL, hold_reason=NULL WHERE id=?", Date.now(), s.mail().id);
        expect(await s.steer()).toMatchObject({ ok: false, status: "unknown", uncertain: true });
      }

      if (scenario === "pull late fail") {
        s.dev.send({ type: "cli.reply", opId: s.outbox().op_id, ok: false, error: { code: "turn_changed" } });
        await until(() => s.outbox().status === "withdrawn", "failed outbox withdrawn for pulled read steer");
        expect(s.workbench.queueForSessionKey(s.key)?.paused ?? false).toBe(false);
        expect(s.mail().delivered_at).not.toBeNull();
        expect(s.mail().hold_reason).toBeNull();
        expect(s.notices()).toHaveLength(0);
        expect(await s.steer()).toMatchObject({ ok: true, data: { delivered: true } });
      } else if (scenario === "pull late fail recover") {
        s.store.run("UPDATE cli_agent_ops SET status='failed', error_code='turn_changed' WHERE id=?", s.outbox().op_id);
        s.workbench.reconcileUncertainForSession(s.key);
        expect(s.outbox().status).toBe("failed");
        expect(s.workbench.queueForSessionKey(s.key)).toMatchObject({ paused: true, pauseReason: "failed" });
        s.cliTeams.recover();
        expect(s.outbox().status).toBe("withdrawn");
        expect(s.workbench.queueForSessionKey(s.key)?.paused ?? false).toBe(false);
        expect(s.mail().delivered_at).not.toBeNull();
        expect(s.mail().hold_reason).toBeNull();
        expect(s.notices()).toHaveLength(0);
        expect(await s.steer()).toMatchObject({ ok: true, data: { delivered: true } });
      } else if (scenario === "cleanup late fail") {
        s.dev.send({ type: "cli.reply", opId: s.outbox().op_id, ok: false, error: { code: "turn_changed" } });
        await until(() => s.outbox().status === "withdrawn", "failed outbox withdrawn for cleanup read steer");
        expect(s.workbench.queueForSessionKey(s.key)?.paused ?? false).toBe(false);
        expect(s.mail()).toMatchObject({ status: "read", delivered_at: null, hold_reason: "turn_changed" });
        expect(s.notices()).toHaveLength(1);
        const receipt = await s.steer();
        expect(receipt).toMatchObject({ ok: false, data: { mode: "steer" } });
        expect(receipt.status).toBeUndefined();
      } else if (scenario === "cleanup late success") {
        s.dev.send({ type: "cli.reply", opId: s.outbox().op_id, ok: true, result: { accepted: true, delivery: "confirmed" } });
        await until(() => s.mail().delivered_at !== null, "cleanup read steer reconciled on late success");
        expect(s.outbox().status).toBe("confirmed");
        expect(s.mail()).toMatchObject({ status: "read", hold_reason: null, outbox_id: s.outbox().id });
        expect(s.notices()).toHaveLength(0);
        expect(await s.steer()).toMatchObject({ ok: true, data: { delivered: true } });
      } else {
        s.workbench.withdrawEntry({ entryId: String(s.outbox().id), expectedVersion: Number(s.outbox().version) });
        s.cliTeams.scheduleDeliveryScan();
        await until(() => s.mail().hold_reason === "withdrawn", "cleanup read steer settled on withdraw");
        expect(s.mail()).toMatchObject({ status: "read", delivered_at: null, outbox_id: null });
        const receipt = await s.steer();
        expect(receipt).toMatchObject({ ok: false, data: { mode: "steer" } });
        expect(receipt.status).toBeUndefined();
      }

      s.end();
      await until(() => s.dev.started.length === 2, `review started after ${scenario}`);
      expect(s.steers).toHaveLength(1);
    },
  );

  it("rejects stale Codex steer when cli.turn precedes idle, ignores prior turn ends, and settles cli.turn between mail and op creation", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const { cliTeams, cliHub, store } = f.app;
    const { worker } = (await dev.teamCall(leadRef, "start", {
      agent: "codex", title: "实现", body: "原任务", review: "agy",
    })).data;
    const ref = dev.started[0].ref as CliSessionRef;
    const key = `${dev.id}:${ref}`;
    await until(() => dev.sentTexts.some(t => t.ref === ref));
    const at = Date.now() - 60_000;
    const announce = (state: "running" | "idle", lastActivityAt = at) => dev.sessions([{
      engine: "codex", nativeId: ref.split(":")[1], configDir: "C:/cfg", cwd: dev.started[0].cwd,
      title: "实现", state, liveIn: "nexbot", sendVia: "terminal", terminal: "hc://worker", lastActivityAt,
    }]);
    announce("running", at);
    await until(() => cliHub.session(key)?.state === "running");

    const original = dev.onOp;
    const reads: string[] = [];
    const steers: string[] = [];
    let read: () => ReturnType<typeof dev.onOp> = () => ({ ok: false, error: { code: "unknown" } });
    dev.onOp = message => {
      if (message.op === "steer" && message.args.ref === ref) {
        steers.push(message.args.text);
        return { ok: false, error: { code: "unknown" } };
      }
      if (message.op === "read" && message.args.ref === ref && message.args.view === "conversation") {
        reads.push(message.opId);
        return read();
      }
      return original(message);
    };

    // 1. cli.turn arrives before sessions(idle): session still says running, but steer must be rejected as stale.
    dev.send({ type: "cli.turn", ref, turn: 1, endedAt: at + 100, reason: "end" });
    await until(() => cliHub.lastTurn(key)?.endedAt === at + 100, "turn 1 ended before idle");
    const stale = await dev.teamCall(leadRef, "send", { worker, mode: "steer", body: "过期引导" }, "req-codex-stale-turn");
    expect(stale.ok).toBe(false);
    expect(String(stale.error)).toContain("消息未入队");
    expect(steers).toHaveLength(0);
    expect(store.all("SELECT id FROM cli_team_mail WHERE delivery_request_id LIKE 'team-steer:%'")).toHaveLength(0);

    // 2. Turn 2 runs with newer device activity: Turn 1's stale end must never release Turn 2's steer.
    const turn2At = at + 500;
    announce("running", turn2At);
    await until(() => cliHub.session(key)?.lastActivityAt === turn2At, "turn 2 active");
    const turn2Steer = await dev.teamCall(leadRef, "send", { worker, mode: "steer", body: "第二轮引导" }, "req-codex-turn2-steer");
    expect(turn2Steer).toMatchObject({ ok: false, status: "unknown", uncertain: true });
    const mailId = String(turn2Steer.data.mailId);
    const outbox = () => store.get("SELECT * FROM cli_agent_outbox WHERE request_id=?", `team-steer:${mailId}`)!;
    const mail = () => store.get("SELECT * FROM cli_team_mail WHERE id=?", mailId)!;
    expect(JSON.parse(String(mail().payload_json))).toMatchObject({ steerActivityAt: turn2At, previousEnd: at + 100 });

    read = () => ({ ok: true, result: {
      view: "conversation", more: false, items: [
        { kind: "user", id: "p1", turnId: "t1", ts: at - 100, text: "原任务", turnInfo: {
          state: "ended", startedAt: at - 100, endedAt: at + 100, nativeComplete: true, hasDetails: false, revision: "r1",
        } },
      ],
    } });
    (cliTeams as unknown as { clock: () => number }).clock = () => Date.now() + 31_000;
    announce("idle", turn2At);
    await until(() => reads.length > 0, "stale-turn read attempted");
    await wait(40);
    expect(outbox().status).toBe("uncertain");
    expect(store.all("SELECT id FROM cli_team_mail WHERE recipient='lead' AND type='notice' AND reply_to=?", mailId)).toHaveLength(0);

    // 3. Turn 2 ends in the window between mail creation and op creation (`mail.created_at <= turn_ended_at < op.created_at`).
    read = () => ({ ok: false, error: { code: "unknown" } });
    (cliTeams as unknown as { clock: () => number }).clock = Date.now;
    dev.send({ type: "cli.turn", ref, turn: 2, endedAt: turn2At + 100, reason: "end" });
    await until(() => Number(store.get("SELECT turn_device_ended_at FROM cli_session_attention WHERE session_key=?", key)?.turn_device_ended_at) === turn2At + 100);
    const endAt = Number(store.get("SELECT turn_ended_at FROM cli_session_attention WHERE session_key=?", key)!.turn_ended_at);
    store.run("UPDATE cli_team_mail SET created_at=? WHERE id=?", endAt - 10, mailId);
    store.run("UPDATE cli_agent_ops SET created_at=? WHERE id=?", endAt + 10, outbox().op_id);
    (cliTeams as unknown as { clock: () => number }).clock = () => endAt + 31_000;
    cliTeams.scheduleDeliveryScan();
    await until(() => outbox().status === "withdrawn", "window between mail and op settled unverified");
    expect(mail()).toMatchObject({ hold_reason: "steer_unverified", delivered_at: null });
    expect(store.all("SELECT id FROM cli_team_mail WHERE recipient='lead' AND type='notice' AND reply_to=?", mailId)).toHaveLength(1);
  });

  it("retries Codex steer reconciliation promptly when turn changes during an async transcript read", async () => {
    const s = await codexSteerFixture();
    expect((await s.report()).ok).toBe(true);
    // Use an old read row so reconcileQueuedMailsForSession will not keep a fallback retry timer;
    // the retry after an in-flight turn change must come directly from reconcileCodexSteers / redeliver.
    s.store.run("UPDATE cli_team_mail SET status='read', read_at=?, created_at=? WHERE id=?", Date.now(), Date.now() - 20 * 60_000, s.mail().id);
    let releaseFirstRead!: () => void;
    const firstReadGate = new Promise<void>(resolve => { releaseFirstRead = resolve; });
    let readAttempt = 0;
    s.onRead(() => {
      readAttempt += 1;
      if (readAttempt === 1) {
        return firstReadGate.then(() => s.page(true, s.steers[0]));
      }
      return s.page(true, s.steers[0]);
    });
    s.announce("idle");
    await until(() => s.reads.length === 1, "first async read in flight");
    s.dev.send({ type: "cli.turn", ref: s.ref, turn: 1, endedAt: s.at + 100, reason: "end" });
    await until(() => s.cliHub.lastTurn(s.key)?.turn === 1, "turn changed while read awaited");
    await wait(30);
    releaseFirstRead();
    await until(() => s.reads.length >= 2 && s.dev.started.length === 2, "retried without waiting for 60s sweep");
    expect(s.outbox().status).toBe("confirmed");
    expect(s.mail().delivered_at).not.toBeNull();
    expect(s.notices()).toHaveLength(0);
  });

  it("protects unread queued supplements on report, ignores withdrawn queued items, and withdraws unsent outbox after pull", async () => {
    const s = await codexSteerFixture();
    const qWithdrawn = await s.dev.teamCall(s.leadRef, "send", { worker: s.worker, mode: "queue", body: "已撤回的补充" });
    const qQueued = await s.dev.teamCall(s.leadRef, "send", { worker: s.worker, mode: "queue", body: "已认领的补充" });
    expect(qWithdrawn.ok).toBe(true);
    expect(qQueued.ok).toBe(true);
    const withdrawnMailId = String(qWithdrawn.data.mailId);
    const queuedMailId = String(qQueued.data.mailId);
    const wbId = String(s.outbox().workbench_id);
    const ts = Date.now();
    s.store.insert("cli_agent_outbox", {
      id: "ob-q-withdrawn-1", workbench_id: wbId, session_key: s.key, seq: 50,
      client_message_id: `team-mail:${withdrawnMailId}`, request_id: `team-mail:${withdrawnMailId}`,
      body: s.store.encrypt(JSON.stringify({ text: "已撤回的补充", actor: `team:${s.runId}:worker` })),
      revises_message_id: null, delivery: "send", status: "withdrawn", error_code: null,
      op_id: null, version: 2, created_at: ts, updated_at: ts,
    });
    s.store.run("UPDATE cli_team_mail SET status='queued', delivery_request_id=?, outbox_id=NULL WHERE id=?", `team-mail:${withdrawnMailId}`, withdrawnMailId);
    s.store.insert("cli_agent_outbox", {
      id: "ob-q-pending-1", workbench_id: wbId, session_key: s.key, seq: 51,
      client_message_id: `team-mail:${queuedMailId}`, request_id: `team-mail:${queuedMailId}`,
      body: s.store.encrypt(JSON.stringify({ text: "已认领的补充", actor: `team:${s.runId}:worker` })),
      revises_message_id: null, delivery: "send", status: "pending", error_code: null,
      op_id: null, version: 1, created_at: ts, updated_at: ts,
    });
    s.store.run("UPDATE cli_team_mail SET status='queued', delivery_request_id=?, outbox_id=? WHERE id=?", `team-mail:${queuedMailId}`, "ob-q-pending-1", queuedMailId);
    s.store.run("UPDATE cli_agent_queue_state SET next_seq=52 WHERE workbench_id=?", wbId);

    expect(await s.report()).toMatchObject({ ok: false, data: { retryable: true } });
    expect(s.store.get("SELECT status, hold_reason, delivered_at FROM cli_team_mail WHERE id=?", withdrawnMailId))
      .toEqual({ status: "read", hold_reason: "withdrawn", delivered_at: null });
    expect(s.store.get("SELECT status, read_at FROM cli_team_mail WHERE id=?", queuedMailId))
      .toEqual({ status: "queued", read_at: null });

    const inbox = await s.dev.teamCall(s.ref, "inbox");
    expect(inbox.data.messages.map((m: { body: string }) => m.body)).toEqual(["补充同一条要求", "已认领的补充"]);
    expect(s.store.get("SELECT status, delivered_at FROM cli_team_mail WHERE id=?", queuedMailId)?.delivered_at).not.toBeNull();
    expect(s.store.get("SELECT status FROM cli_agent_outbox WHERE id='ob-q-pending-1'")?.status).toBe("withdrawn");

    expect((await s.report()).ok).toBe(true);
    s.end();
    await until(() => s.dev.started.length === 2, "review started after queued supplement pulled");
    expect(s.outbox().status).toBe("confirmed");
    expect(s.dev.sentTexts.filter(t => t.ref === s.ref && t.text.includes("已认领的补充"))).toHaveLength(0);
    expect(s.notices()).toHaveLength(0);
    expect(s.steers).toHaveLength(1);
  });

  it.each(["before", "after"])("keeps human input queued %s an unverified Codex steer paused", async order => {
    let humanPendingId = "";
    const s = await codexSteerFixture({
      beforeSteer: async ({ workbench, key }) => {
        if (order !== "before") return;
        const pending = await workbench.submit("owner", key, {
          delivery: "queue", text: "人工后续排队", clientMessageId: "human-q-unverified", requestId: "req-human-q-unverified",
        });
        expect(pending.status).toBe("pending");
        humanPendingId = pending.messageId;
      },
    });
    if (order === "after") {
      expect(s.workbench.queueForSessionKey(s.key)?.paused).toBe(false);
      const pending = await s.workbench.submit("owner", s.key, {
        delivery: "queue", text: "人工后续排队", clientMessageId: "human-q-later", requestId: "req-human-q-later",
      });
      humanPendingId = pending.messageId;
    }
    expect(s.workbench.queueForSessionKey(s.key)).toMatchObject({ paused: true, pauseReason: "uncertain" });
    expect((await s.report()).ok).toBe(true);
    s.end();
    await until(() => s.reads.length > 0);
    (s.cliTeams as unknown as { clock: () => number }).clock = () => Date.now() + 31_000;
    s.cliTeams.scheduleDeliveryScan();
    await until(() => s.mail().hold_reason === "steer_unverified", "steer expired unverified");
    await wait(50);
    expect(s.outbox().status).toBe("withdrawn");
    expect(s.mail()).toMatchObject({ hold_reason: "steer_unverified", delivered_at: null });
    expect(s.notices()).toHaveLength(1);
    expect(s.workbench.queueForSessionKey(s.key)).toMatchObject({
      paused: true, pauseReason: "uncertain", entries: [{ id: humanPendingId, status: "pending" }],
    });
    expect(s.dev.sentTexts.some(t => t.ref === s.ref && t.text.includes("人工后续排队"))).toBe(false);
    expect(s.dev.started).toHaveLength(1);
  });

  it("lifts a team pause after an inbox pull races submit and a late success lacks delivery metadata", async () => {
    const s = await codexSteerFixture({
      beforeSteer: ({ dev, ref }) => {
        const original = dev.onOp;
        dev.onOp = async message => {
          if (message.op === "steer" && message.args.ref === ref) await dev.teamCall(ref, "inbox");
          return original(message);
        };
      },
    });
    expect(s.mail()).toMatchObject({ status: "read", hold_reason: "uncertain", outbox_id: s.outbox().id });
    expect(s.mail().delivered_at).not.toBeNull();
    const pending = await s.workbench.submit("owner", s.key, {
      delivery: "queue", text: "确认后再发", clientMessageId: "human-q-pull", requestId: "req-human-q-pull",
    });
    expect(s.workbench.queueForSessionKey(s.key)?.paused).toBe(true);
    s.dev.send({ type: "cli.reply", opId: s.outbox().op_id, ok: true, result: { accepted: true } });
    await until(() => s.outbox().status === "sent" && !s.workbench.queueForSessionKey(s.key)?.paused, "settled after pull");
    expect(s.mail()).toMatchObject({ status: "read", hold_reason: null });
    expect(s.notices()).toHaveLength(0);
    expect(s.store.get("SELECT status FROM cli_agent_outbox WHERE id=?", pending.messageId)?.status).toBe("pending");
    s.end();
    await until(() => s.dev.sentTexts.some(t => t.ref === s.ref && t.text === "确认后再发"));
    expect(s.steers).toHaveLength(1);
  });

  it("never clears a preserved human unconfirmed-sent pause on team steer confirmation, clearTeamPause, or late failed cleanup", async () => {
    const s = await codexSteerFixture();
    const humanPending = await s.workbench.submit("owner", s.key, {
      delivery: "queue", text: "人工待确认后排队", clientMessageId: "human-q-retained", requestId: "req-human-q-retained",
    });
    expect(humanPending.status).toBe("pending");
    const humanSent = await s.workbench.submit("owner", s.key, {
      delivery: "steer", text: "人工先发引导", clientMessageId: "human-s-retained", requestId: "req-human-s-retained",
    });
    expect(humanSent.status).toBe("uncertain");
    expect(s.workbench.queueForSessionKey(s.key)).toMatchObject({ paused: true, pauseReason: "uncertain" });

    // Late unconfirmed success moves human steer to `sent` and deliberately retains the `uncertain` pause for `humanPending`.
    s.dev.send({ type: "cli.reply", opId: humanSent.operationId, ok: true, result: { accepted: true } });
    await until(() => s.store.get("SELECT status FROM cli_agent_outbox WHERE id=?", humanSent.messageId)?.status === "sent", "human steer moved to unconfirmed sent");
    expect(s.workbench.queueForSessionKey(s.key)).toMatchObject({ paused: true, pauseReason: "uncertain" });

    // Late failed team steer temporarily pauses as `failed`, then team cleanup withdraws it:
    // the preserved human `uncertain` pause must be restored rather than unpaused/pumped.
    s.dev.send({ type: "cli.reply", opId: s.outbox().op_id, ok: false, error: { code: "turn_changed" } });
    await until(() => s.outbox().status === "withdrawn", "failed team steer withdrawn");
    await wait(40);
    expect(s.workbench.queueForSessionKey(s.key)).toMatchObject({ paused: true, pauseReason: "uncertain" });
    expect(s.workbench.clearTeamPause(s.key, "uncertain")).toBe(false);
    expect(s.workbench.clearTeamPause(s.key, "failed")).toBe(false);
    expect(s.dev.sentTexts.some(t => t.ref === s.ref && t.text.includes("人工待确认后排队"))).toBe(false);

    // A second team steer confirmed via transcript reconciliation must also keep the preserved human pause intact.
    const second = await s.steer("req-codex-steer-retained-2");
    expect(second.status).toBe("unknown");
    const secondMailId = String(second.data.mailId);
    const secondText = s.steers.at(-1)!;
    s.onRead(() => s.page(true, secondText));
    s.end();
    await until(
      () => s.store.get("SELECT status FROM cli_agent_outbox WHERE request_id=?", `team-steer:${secondMailId}`)?.status === "confirmed",
      "second team steer confirmed",
    );
    await wait(40);
    expect(s.workbench.queueForSessionKey(s.key)).toMatchObject({ paused: true, pauseReason: "uncertain" });
    expect(s.dev.sentTexts.some(t => t.ref === s.ref && t.text.includes("人工待确认后排队"))).toBe(false);

    // Explicit human resume clears the preserved pause and dispatches `humanPending`.
    s.workbench.resume("owner", s.key);
    await until(() => s.dev.sentTexts.some(t => t.ref === s.ref && t.text.includes("人工待确认后排队")), "human pending dispatched after resume");
    expect(s.workbench.queueForSessionKey(s.key)?.paused).toBe(false);
  });

  it("resets the stall clock offline and escalates an online stopped reviewer without blocking dependents", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const { cliTeams, store } = f.app;
    const { runId, worker } = (await dev.teamCall(leadRef, "start", gated)).data;
    const impl = dev.started[0].ref as CliSessionRef;
    await until(() => dev.sentTexts.some(t => t.ref === impl));
    const { assignmentId } = (await dev.teamCall(impl, "task")).data;
    await dev.teamCall(leadRef, "start", { agent: "agy", title: "下游", after: worker, body: "验收后启动" });
    await dev.teamCall(impl, "report", { ...completed, assignmentId });
    await until(() => dev.started[1] && dev.sentTexts.some(t => t.ref === dev.started[1].ref));
    await dev.disconnect();
    await until(() => !f.app.cliHub.deviceCapability(dev.id));
    store.run("UPDATE cli_team_reviews SET stalled_at=? WHERE run_id=?", Date.now() - 3_600_000, runId);
    cliTeams.recover();
    const clock = cliTeams as unknown as { sweep(): void };
    clock.sweep();
    clock.sweep();
    expect(store.get("SELECT * FROM cli_team_reviews WHERE run_id=?", runId)).toMatchObject({ phase: "reviewing", stalled_at: null });
    await dev.reconnect();
    const reviewer = dev.started[1];
    dev.sessions([{
      engine: reviewer.engine, nativeId: reviewer.ref.split(":")[1], configDir: "C:/cfg", cwd: reviewer.cwd,
      title: "审查", state: "stopped", liveIn: "nexbot", sendVia: "terminal", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f.app.cliHub.session(`${dev.id}:${reviewer.ref}`)?.state === "stopped" && f.app.cliHub.deviceCapability(dev.id));
    clock.sweep();
    expect(store.get("SELECT phase FROM cli_team_reviews WHERE run_id=?", runId)?.phase).toBe("reviewing");
    store.run("UPDATE cli_team_reviews SET stalled_at=? WHERE run_id=?", Date.now() - 600_001, runId);
    clock.sweep();
    cliTeams.recover();
    expect(store.get("SELECT phase FROM cli_team_reviews WHERE run_id=?", runId)?.phase).toBe("needs_decision");
    expect(store.get("SELECT status FROM cli_team_tasks WHERE title='下游'")?.status).toBe("waiting");
    expect(store.all("SELECT 1 FROM cli_team_mail WHERE subject LIKE '审查没能进行%'")).toHaveLength(1);
    expect(dev.started).toHaveLength(2);
  });

  it("never forwards a legacy Claude classifier or the owner's approval script to executors", async () => {
    const { f, dev } = await launchFixture();
    const route = "cli-agents/team-settings";
    expect((await f.call("cli-agents/auto-approval", { enabled: false, version: 0, selection: null, script: "private approval rules" }, "PUT")).status).toBe(200);
    await f.call(route, { settings: { networkProxy: "off", claudeAutoModeModel: "legacy" } }, "PUT");
    const latest = () => dev.msgs.filter(m => m.type === "cli.team.config").at(-1);
    await until(() => latest()?.config.networkProxy === "off");
    expect(parseCoreCliMessage(latest())).toMatchObject({ config: { networkProxy: "off" } });
    expect(JSON.stringify(dev.msgs)).not.toContain("private approval rules");
    expect(latest()?.config).not.toHaveProperty("claudeAutoModeModel");
    expect(latest()?.config).not.toHaveProperty("script");
  });

  it("lists online account devices via cmdDevices for leads, workers, and native callers, and rejects removed nex open", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const mac = await connectDevice(f, "Mac Air", CAP.features, "macos");
    const outdated = await connectDevice(f, "Old Linux", CLI_FEATURES.filter((feat) => feat !== "team"), "linux");
    const offline = await connectDevice(f, "Sleepy Mac", CAP.features, "macos");
    await offline.disconnect();
    await until(() => f.app.cliHub.linkGen(offline.id) === undefined);

    f.app.cliTeams.saveSettings({ enabledEngines: ["claude", "codex"] });
    const directory = await dev.teamCall(leadRef, "devices");
    expect(directory.ok).toBe(true);
    expect(directory.data.devices).toEqual([
      { id: dev.id, name: "win-dev", platform: "windows", current: true, online: true, status: "online", engines: ["claude", "codex"] },
      { id: mac.id, name: "Mac Air", platform: "macos", current: false, online: true, status: "online", engines: ["claude", "codex"] },
      { id: outdated.id, name: "Old Linux", platform: "linux", current: false, online: true, status: "online", engines: [], needsUpgrade: true },
    ]);
    expect(directory.text).toContain("本机");
    expect(directory.text).toContain("需升级");
    expect(JSON.stringify(directory)).not.toContain("Sleepy Mac");
    expect(JSON.stringify(directory)).not.toContain("zcode");
    expect(JSON.stringify(directory)).not.toContain(mac.token);

    // Legacy ref=null only accepts `open` (explicit deprecation error); native callers use verified non-null ref + native:true.
    expect(parseDeviceCliMessage({ type: "cli.team.call", callId: "o-1", ref: null, command: "open", args: { sourceCwd: "C:/repo" } })).not.toBeNull();
    expect(parseDeviceCliMessage({ type: "cli.team.call", callId: "d-1", ref: null, command: "devices", args: {} })).toBeNull();
    expect(parseDeviceCliMessage({ type: "cli.team.call", callId: "s-1", ref: null, command: "start", args: { sourceCwd: "C:/repo" } })).toBeNull();
    const legacyNullOpen = await dev.teamCall(null, "open", { agent: "codex", sourceCwd: "C:/repo" });
    expect(legacyNullOpen).toMatchObject({ ok: false, error: "nex open 已移除，请用 nex start（跨设备加 --device）" });
    const nativeRef: CliSessionRef = "codex:native-dev-list";
    dev.sessions([{
      engine: "codex", nativeId: "native-dev-list", configDir: "C:/cfg", cwd: "C:/repo",
      title: "原生查设备", state: "idle", liveIn: "terminal", lastActivityAt: Date.now(),
    }]);
    await until(() => f.app.cliHub.session(`${dev.id}:${nativeRef}`)?.online, "native session registered");
    const nativeDir = await dev.teamCall(nativeRef, "devices", {}, undefined, true);
    expect(nativeDir.ok).toBe(true);
    expect(nativeDir.data.devices).toHaveLength(3);

    // Workers can also call read-only `nex devices`
    const started = await dev.teamCall(leadRef, "start", { agent: "codex", title: "查设备", body: "查看设备" });
    expect(started.ok).toBe(true);
    const workerDevices = await dev.teamCall(dev.started[0]!.ref as CliSessionRef, "devices");
    expect(workerDevices.ok).toBe(true);
    expect(workerDevices.data.devices).toHaveLength(3);

    // Legacy clients calling `open` receive the removal migration error without launching anything
    const legacyOpen = await dev.teamCall(leadRef, "open", { agent: "codex" });
    expect(legacyOpen).toMatchObject({ ok: false, error: "nex open 已移除，请用 nex start（跨设备加 --device）" });
    expect(dev.started).toHaveLength(1);
    expect(mac.started).toHaveLength(0);
  });

  it("dispatches cross-device workers with --device (including ~ expansion, target models, worktree, --in <worker>, multi-device config push, and remote retry)", async () => {
    const { f, dev, leadRef, leadKey } = await launchFixture();
    const mac = await connectDevice(f, "Mac Air", CAP.features, "macos");
    const macHome = "/Users/other";
    const macRepo = `${macHome}/Projects/My App`;
    const baseMacOnOp = mac.onOp;
    mac.onOp = (m) => {
      if (m.op === "dirs") {
        return { ok: true, result: { path: "", exists: true, entries: [{ name: "/", path: "/" }, { name: "home", path: macHome }] } };
      }
      if (m.op === "models" && m.args.engine === "codex") {
        return {
          ok: true,
          result: {
            current: "mac-codex-1",
            models: [{ id: "mac-codex-1", label: "Mac Codex 1", efforts: ["medium", "high"] }],
          },
        };
      }
      return baseMacOnOp(m);
    };

    let devGitProbes = 0;
    const baseDevOnOp = dev.onOp;
    dev.onOp = (m) => {
      if (m.op === "git") {
        devGitProbes++;
        return { ok: true, result: { source: "worktree", head: "lead-sha", branch: "lead-branch" } };
      }
      return baseDevOnOp(m);
    };

    // Guide & leadInstruction mention cross-device remote file visibility
    const guide = await dev.teamCall(leadRef, "guide");
    expect(guide.ok).toBe(true);
    expect(guide.text).toContain("跨设备工人看不到主会话本机文件");
    expect(guide.text).not.toContain("git pull");
    expect(guide.text).not.toContain("nex open");
    expect(leadInstruction("prompt")).toContain("跨设备工人看不到主会话本机文件");

    // 1. Target-device `agents` and `models` query mac
    const macAgents = await dev.teamCall(leadRef, "agents", { device: "Mac Air" });
    expect(macAgents.ok).toBe(true);
    expect(macAgents.data.deviceId).toBe(mac.id);
    const macCodexRow = (macAgents.data.agents as Array<{ engine: string; currentModel?: string }>).find((a) => a.engine === "codex");
    expect(macCodexRow?.currentModel).toBe("mac-codex-1");

    const macModels = await dev.teamCall(leadRef, "models", { agent: "codex", device: "Mac Air" });
    expect(macModels.ok).toBe(true);
    expect(macModels.data.deviceId).toBe(mac.id);
    expect(macModels.text).toContain("mac-codex-1");

    // 2. Remote start validates --cwd and target model catalog strictly
    expect((await dev.teamCall(leadRef, "start", { agent: "codex", device: "Mac Air", title: "缺目录", body: "b" })).ok).toBe(false);
    expect((await dev.teamCall(leadRef, "start", { agent: "codex", device: "Mac Air", cwd: "C:\\win\\only", title: "错系统", body: "b" })).ok).toBe(false);
    expect((await dev.teamCall(leadRef, "start", { agent: "codex", device: "Mac Air", cwd: macRepo, model: "gpt-5.4", title: "错模型", body: "b" })).ok).toBe(false);
    expect(mac.started).toHaveLength(0);

    // 3. Remote start with `~/...` + worktree + target model launches on mac without probing lead git
    const started = await dev.teamCall(leadRef, "start", {
      agent: "codex",
      device: "Mac Air",
      cwd: "~/Projects/My App",
      in: "worktree",
      model: "mac-codex-1",
      title: "远端实现",
      body: "请在 Mac 上执行实现",
    });
    expect(started.ok).toBe(true);
    expect(started.data.deviceId).toBe(mac.id);
    expect(devGitProbes).toBe(0);
    expect(dev.started).toHaveLength(0);
    expect(mac.started).toHaveLength(1);
    expect(mac.started[0]).toMatchObject({
      engine: "codex",
      cwd: `${macRepo}/.wt/w-1`,
      permissions: "full",
      model: "mac-codex-1",
    });
    expect(mac.started[0]!.worktree?.baseBranch).toBeUndefined();
    const runId = String(started.data.runId);
    const workerRow = f.app.store.get("SELECT device_id, cwd, base_ref FROM cli_team_workers WHERE run_id=? AND name='codex-1'", runId);
    expect(workerRow).toMatchObject({ device_id: mac.id, cwd: `${macRepo}/.wt/w-1`, base_ref: null });
    const taskRow = f.app.store.get("SELECT launch_json FROM cli_team_tasks WHERE run_id=?", runId);
    expect(JSON.parse(String(taskRow?.launch_json))).toMatchObject({ deviceId: mac.id, cwd: macRepo, inTarget: "worktree" });
    const auditRow = f.app.store.get("SELECT details_json FROM audit_records WHERE action='team.start' ORDER BY rowid DESC LIMIT 1");
    expect(JSON.parse(String(auditRow?.details_json))).toMatchObject({ sourceDeviceId: dev.id, targetDeviceId: mac.id });

    // 4. Both lead and remote devices receive `cli.team.config` with `crossDevice: true`,
    //    and mac receives `activeTeamRuns` + `activeWorkerRefs` for its own worker (not dev's).
    await until(
      () => mac.msgs.some((m) =>
        m.type === "cli.team.config" &&
        m.config?.crossDevice === true &&
        Array.isArray(m.config?.activeTeamRuns) &&
        m.config.activeTeamRuns.includes(runId) &&
        Array.isArray(m.config?.activeWorkerRefs) &&
        m.config.activeWorkerRefs.includes("codex:w-1")),
      "mac team config pushed",
    );
    const latestDevConfig = dev.msgs.filter((m) => m.type === "cli.team.config").at(-1)?.config;
    expect(latestDevConfig?.crossDevice).toBe(true);
    expect(latestDevConfig?.activeWorkerRefs ?? []).not.toContain("codex:w-1");

    // 5. `--in <worker>` inherits remote worker's device & worktree cwd; mismatched `--device` fails
    const badMismatch = await dev.teamCall(leadRef, "start", {
      agent: "agy",
      role: "审查",
      in: "codex-1",
      device: "win-dev",
      title: "设备冲突",
      body: "不应通过",
    });
    expect(badMismatch.ok).toBe(false);
    expect(badMismatch.error).toContain("不一致");

    const inherited = await dev.teamCall(leadRef, "start", {
      agent: "agy",
      role: "审查",
      in: "codex-1",
      title: "远端审查",
      body: "审查远端改动",
    });
    expect(inherited.ok).toBe(true);
    expect(inherited.data.deviceId).toBe(mac.id);
    expect(mac.started).toHaveLength(2);
    expect(mac.started[1]).toMatchObject({ engine: "agy", cwd: `${macRepo}/.wt/w-1` });

    // 6. Specifying lead's own device via `--device` behaves identically to local start (omitting --cwd uses lead cwd)
    const localExplicit = await dev.teamCall(leadRef, "start", {
      agent: "agy",
      device: "win-dev",
      title: "本机显式设备",
      body: "本机任务",
    });
    expect(localExplicit.ok).toBe(true);
    expect(localExplicit.data.deviceId).toBe(dev.id);
    expect(dev.started).toHaveLength(1);
    expect(dev.started[0]).toMatchObject({ engine: "agy", cwd: "C:/repo" });

    // 7. Remote worker reports back -> delivered to lead on dev; failed remote worker retries on mac!
    expect((await mac.teamCall("codex:w-1", "report", { outcome: "failed", brief: "远端失败", body: "需要重试" })).ok).toBe(true);
    await until(() => dev.sentTexts.some((s) => s.ref === leadRef && s.text.includes("远端失败")), "remote report delivered to lead");

    const retried = await f.app.cliTeams.retryWorkerByUser("user", runId, "codex-1", { requestId: "retry-remote-1" });
    expect(retried.workers.some((w) => w.name === "codex-2")).toBe(true);
    expect(mac.started).toHaveLength(3);
    expect(mac.started[2]).toMatchObject({ engine: "codex", cwd: `${macRepo}/.wt/w-3`, model: "mac-codex-1" });

    // 8. Settle all workers and call `done` -> config push clears `activeTeamRuns` on BOTH dev and mac!
    expect((await mac.teamCall("agy:w-2", "report", { outcome: "succeeded", brief: "审查完成", body: "ok" })).ok).toBe(true);
    expect((await mac.teamCall("codex:w-3", "report", { outcome: "succeeded", brief: "重试完成", body: "ok" })).ok).toBe(true);
    expect((await dev.teamCall("agy:w-1", "report", { outcome: "succeeded", brief: "本机完成", body: "ok" })).ok).toBe(true);
    expect((await dev.teamCall(leadRef, "done", { body: "跨设备交付完成" })).ok).toBe(true);
    await until(
      () => mac.msgs.filter((m) => m.type === "cli.team.config").at(-1)?.config?.activeTeamRuns?.length === 0,
      "mac activeTeamRuns cleared on done",
    );
    await until(
      () => dev.msgs.filter((m) => m.type === "cli.team.config").at(-1)?.config?.activeTeamRuns?.length === 0,
      "dev activeTeamRuns cleared on done",
    );
    expect(f.app.cliTeams.listRuns(leadKey)[0]?.status).toBe("finished");
  });

  it("defers cross-device ready tasks while target device is offline and dispatches them on target device reconnect, and clears config on cancelRun", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const mac = await connectDevice(f, "Mac Air", CAP.features, "macos");

    // 1. Start upstream worker on dev and dependent remote worker on mac (`--after agy-1`)
    const upstream = await dev.teamCall(leadRef, "start", { agent: "agy", title: "本机前置", body: "前置工作" });
    expect(upstream.ok).toBe(true);
    const runId = String(upstream.data.runId);
    const downstream = await dev.teamCall(leadRef, "start", {
      agent: "codex",
      device: "Mac Air",
      cwd: "/Users/other/repo",
      after: "agy-1",
      title: "远端后置",
      body: "等待本机完成后在 Mac 执行",
    });
    expect(downstream.ok).toBe(true);
    expect(downstream.data).toMatchObject({ status: "waiting", deviceId: mac.id });
    expect(mac.started).toHaveLength(0);

    // 2. Disconnect mac BEFORE upstream finishes -> upstream completes, remote task stays `ready` (not failed!)
    await mac.disconnect();
    await until(() => !f.app.cliHub.isDeviceOnline(mac.id), "mac offline");
    expect((await dev.teamCall("agy:w-1", "report", { outcome: "succeeded", brief: "前置完成", body: "ok" })).ok).toBe(true);
    const readyTask = f.app.store.get("SELECT status FROM cli_team_tasks WHERE run_id=? AND title='远端后置'", runId);
    expect(readyTask?.status).toBe("ready");
    expect(mac.started).toHaveLength(0);

    // 3. Reconnect mac -> `onDeviceOnline(mac.id)` launches the deferred remote task automatically!
    await mac.reconnect();
    await until(() => mac.started.length === 1, "mac deferred worker launched on reconnect");
    expect(mac.started[0]).toMatchObject({ engine: "codex", cwd: "/Users/other/repo" });
    await until(
      () => mac.msgs.filter((m) => m.type === "cli.team.config").at(-1)?.config?.activeWorkerRefs?.includes("codex:w-1"),
      "mac config includes remote worker",
    );

    // 4. `cancelRun` pushes cleared config to BOTH dev and mac
    await f.app.cliTeams.cancelRun("user", runId);
    await until(
      () => mac.msgs.filter((m) => m.type === "cli.team.config").at(-1)?.config?.activeTeamRuns?.length === 0,
      "mac activeTeamRuns cleared on cancel",
    );
    await until(
      () => dev.msgs.filter((m) => m.type === "cli.team.config").at(-1)?.config?.activeTeamRuns?.length === 0,
      "dev activeTeamRuns cleared on cancel",
    );
  });

  it("survives stopping a worker whose computer was removed", async () => {
    const { f } = await launchFixture();
    const teams = f.app.cliTeams as unknown as { stopWorkerSession(actor: string, key: string): Promise<void> };
    // The hub throws before returning a promise here, and cancelRun does not await this call.
    await expect(teams.stopWorkerSession("user", "removed-device:codex:w-1")).resolves.toBeUndefined();
  });

  it("supports nex start --cwd for cross-repo/worktree tasks without inheriting the lead repo git branch", async () => {
    const { dev, leadRef } = await launchFixture();
    const baseOnOp = dev.onOp;
    let gitProbes = 0;
    dev.onOp = (m) => {
      if (m.op === "git") {
        gitProbes++;
        return { ok: true, result: { source: "worktree", head: "lead-sha", branch: "lead-feature" } };
      }
      return baseOnOp(m);
    };

    const guide = await dev.teamCall(leadRef, "guide");
    expect(guide.ok).toBe(true);
    expect(guide.text).toContain("--cwd");
    expect(guide.text).toContain("严禁绕过协作模式");
    expect(guide.text).toContain("nex send");

    // Reject relative --cwd
    const badRel = await dev.teamCall(leadRef, "start", { agent: "agy", title: "评审", body: "审查", cwd: "relative/path" });
    expect(badRel.ok).toBe(false);
    expect(badRel.error).toContain("--cwd");

    // Start cross-repo worker in worktree: must NOT probe lead git or inherit lead-feature baseBranch
    const cross = await dev.teamCall(leadRef, "start", {
      agent: "agy",
      title: "跨仓审查",
      body: "审查另一个仓库",
      cwd: "C:/other-repo",
      in: "worktree",
    });
    expect(cross.ok).toBe(true);
    expect(gitProbes).toBe(0);
    expect(dev.started).toHaveLength(1);
    expect(dev.started[0]).toMatchObject({
      engine: "agy",
      cwd: "C:/other-repo/.wt/w-1",
    });
    expect(dev.started[0].worktree?.baseBranch).toBeUndefined();
    await until(
      () => dev.msgs.some((m) => m.type === "cli.team.config" && Array.isArray(m.config?.activeWorkerRefs) && m.config.activeWorkerRefs.includes("agy:w-1")),
      "activeWorkerRefs pushed",
    );

    // Explicit --cwd equal to lead's run.cwd still skips lead git branch/base_ref inheritance
    const sameExplicit = await dev.teamCall(leadRef, "start", {
      agent: "codex",
      title: "显式同目录",
      body: "审查显式目录",
      cwd: "C:/repo",
      in: "worktree",
    });
    expect(sameExplicit.ok).toBe(true);
    expect(gitProbes).toBe(0);
    expect(dev.started[1]?.worktree?.baseBranch).toBeUndefined();

    // Reject combining --cwd with --in <worker>
    const badCombo = await dev.teamCall(leadRef, "start", {
      agent: "codex",
      title: "冲突",
      body: "说明",
      cwd: "C:/other-repo",
      in: "agy-1",
    });
    expect(badCombo.ok).toBe(false);
    expect(badCombo.error).toContain("--cwd");
  });

  it("marks executors lacking permissions as needing upgrade in devices and refuses start", async () => {
    const { dev, leadRef } = await launchFixture(CLI_FEATURES.filter((feature) => feature !== "permissions"));
    const devices = await dev.teamCall(leadRef, "devices");
    expect(devices.ok).toBe(true);
    expect(devices.data.devices).toEqual([{ id: dev.id, name: "win-dev", platform: "windows", current: true, online: true, status: "online", engines: [], needsUpgrade: true }]);
    expect(devices.text).toContain("需升级");
    expect((await dev.teamCall(leadRef, "start", { agent: "agy", title: "检查", body: "检查" })).ok).toBe(false);
    expect(dev.started).toHaveLength(0);
  });

  it("deletes only this lead's historical and current workers, keeping forks, side chats and another team in the same folder", async () => {
    const { f, dev, leadRef, leadKey } = await launchFixture();
    const start = async (ref: CliSessionRef) => {
      const result = await dev.teamCall(ref, "start", { agent: "agy", title: "复查", body: "复查改动" });
      expect(result.ok).toBe(true);
      return dev.started.at(-1)!.ref as CliSessionRef;
    };
    const old = await start(leadRef);
    expect((await dev.teamCall(old, "report", { outcome: "succeeded", body: "完成" })).ok).toBe(true);
    expect((await dev.teamCall(leadRef, "done", { body: "完成" })).ok).toBe(true);
    const current = await start(leadRef);
    const otherRef: CliSessionRef = "agy:other";
    dev.sessions(["other", "fork", "side"].map(nativeId => ({
      engine: "agy", nativeId, configDir: "C:/cfg", cwd: "C:/repo", title: nativeId,
      state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
    })));
    await until(() => f.app.cliHub.session(`${dev.id}:${otherRef}`), "other lead");
    const unrelated = await start(otherRef);
    const wb = f.app.cliWorkbench;
    const lead = wb.find(leadKey)!;
    for (const kind of ["fork", "side"] as const) {
      const branch = wb.branch(String(lead.id), "keep-" + kind, { kind });
      wb.bind(String(branch.id), `${dev.id}:agy:${kind}`);
    }
    const deletion = (version: number) => f.call("cli-agents/sessions/delete", { id: lead.id, expectedVersion: version });
    const deletes = () => dev.msgs.filter(m => m.type === "cli.op" && m.op === "delete").map(m => m.args.ref);
    expect((await deletion(Number(lead.version) + 1)).status).toBe(409);
    expect(deletes()).toEqual([]);
    const result = await deletion(Number(lead.version));
    expect(result.status).toBe(200);
    expect(deletes().at(-1)).toBe(leadRef);
    expect(deletes().sort()).toEqual([leadRef, old, current].sort());
    const removed = [leadRef, old, current].map(ref => `${dev.id}:${ref}`);
    expect(result.data.deletedKeys.sort()).toEqual(removed.sort());
    // An in-flight device scan can still announce the old rows. Include a
    // surviving key so we know Core has consumed the delta before refreshing.
    dev.sessions([leadRef, old, current, otherRef].map(ref => ({
      engine: "agy", nativeId: ref.split(":")[1], configDir: "C:/cfg", cwd: "C:/repo",
      title: "设备重新扫描", state: "idle", lastActivityAt: Date.now(),
    })));
    await until(() => f.app.cliHub.session(`${dev.id}:${otherRef}`)?.title === "设备重新扫描", "rescan");
    const refreshed = (await f.get("cli-agents")).data;
    expect(refreshed.sessions.map((s: { key: string }) => s.key).sort()).toEqual(
      [otherRef, unrelated, "agy:fork", "agy:side"].map(ref => `${dev.id}:${ref}`).sort(),
    );
    for (const key of removed) {
      expect(wb.find(key)).toBeUndefined();
      expect(refreshed.deletedKeys).toContain(key);
    }
    expect(wb.find(`${dev.id}:agy:fork`)?.parent_id).toBeNull();
    expect(wb.find(`${dev.id}:agy:side`)?.kind).toBe("main");
    expect(f.app.cliTeams.listRuns(leadKey).map(r => r.status).sort()).toEqual(["cancelled", "finished"]);
    expect(f.app.cliTeams.listRuns(`${dev.id}:${otherRef}`)[0]?.status).toBe("active");
  });

  it("keeps the lead available on worker deletion failure and accepts an already missing worker on retry", async () => {
    const { f, dev, leadRef, leadKey } = await launchFixture();
    expect((await dev.teamCall(leadRef, "start", { agent: "claude", title: "排查", body: "检查" })).ok).toBe(true);
    const worker = dev.started[0]!.ref;
    const workerKey = `${dev.id}:${worker}`;
    const original = dev.onOp;
    let code = "busy";
    dev.onOp = m => m.op === "delete" && m.args.ref === worker ? { ok: false, error: { code } } : original(m);
    const remove = () => f.call("cli-agents/sessions/delete", { key: leadKey });
    expect((await remove()).data.code).toBe("busy");
    expect(f.app.cliWorkbench.find(leadKey)).toBeDefined();
    expect(f.app.cliWorkbench.find(workerKey)).toBeDefined();
    expect(dev.msgs.filter(m => m.op === "delete").map(m => m.args.ref)).toEqual([worker]);
    code = "not_found";
    expect((await remove()).status).toBe(200);
    expect(f.app.cliHub.session(workerKey)).toBeNull();
    expect(f.app.cliWorkbench.find(workerKey)).toBeUndefined();
    expect(f.app.cliHub.session(leadKey)).toBeNull();
  });

  it("checks a busy lead before deleting anything and resolves workers across account handoff segments", async () => {
    const { f, dev, leadRef, leadKey } = await launchFixture();
    expect((await dev.teamCall(leadRef, "start", { agent: "agy", title: "分段", body: "继续" })).ok).toBe(true);
    const workerRef = dev.started[0]!.ref;
    const wb = f.app.cliWorkbench;
    const changeLead = async (state: "running" | "idle") => {
      dev.sessions([{ engine: "agy", nativeId: "new-lead", configDir: "C:/cfg", cwd: "C:/repo",
        title: "切换账号", state, lastActivityAt: Date.now() }]);
      await until(() => f.app.cliHub.session(`${dev.id}:agy:new-lead`)?.state === state, state);
    };
    await changeLead("running");
    const nextKey = `${dev.id}:agy:new-lead`;
    const leadId = String(wb.find(leadKey)!.id);
    f.app.store.insert("cli_agent_workbench_segments", {
      workbench_id: leadId, seq: 1, session_key: leadKey, created_at: Date.now(),
    });
    wb.bind(leadId, nextKey);
    const remove = () => f.call("cli-agents/sessions/delete", { key: nextKey });
    expect((await remove()).data.code).toBe("busy");
    expect(dev.msgs.filter(m => m.op === "delete")).toHaveLength(0);
    await changeLead("idle");
    expect((await remove()).status).toBe(200);
    expect(dev.msgs.filter(m => m.op === "delete").map(m => m.args.ref)).toEqual([workerRef, leadRef, "agy:new-lead"]);
  });

  it.each(["escalate", "pause"])("keeps worker approvals out of user counts until %s, then only the user can decide", async (action) => {
    const { f, dev, leadRef } = await launchFixture();
    const start = await dev.teamCall(leadRef, "start", { agent: "claude", title: "检查", body: "核对结果" });
    expect(start.ok).toBe(true);
    const ref = dev.started[0]!.ref;
    const key = `${dev.id}:${ref}`;
    const requestId = "worker-approval";
    dev.send({ type: "cli.request", ref, id: requestId, kind: "permission", tool: "Bash", summary: "运行检查", expiresAt: Date.now() + 90_000 });
    const { cliHub, cliAttention } = f.app;
    await until(() => cliHub.requests(key, { includeHidden: true }).length === 1, "worker request stored");
    dev.sessions([{
      engine: "claude", nativeId: ref.split(":")[1], configDir: "C:/cfg", cwd: dev.started[0]!.cwd,
      title: "检查", state: "waiting", liveIn: "nexbot", sendVia: "terminal", terminal: "hc://w-1", lastActivityAt: Date.now(),
    }]);
    await until(() => cliHub.session(key)?.state === "waiting", "device waiting for lead");
    const worker = () => f.app.cliTeams.runView(start.data.runId)!.workers[0]!;
    expect(worker().status).not.toBe("waiting");
    expect(worker().pendingRequest).toBeUndefined();
    expect(cliHub.requests(key)).toEqual([]);
    expect(cliHub.summary().waiting).toBe(0);
    expect(cliAttention.counts().needsYou).toBe(0);
    if (action === "pause") {
      expect((await f.call("cli-agents/pause", { paused: true }, "PUT")).status).toBe(200);
      expect((await f.call("cli-agents/pause", { paused: false }, "PUT")).status).toBe(200);
    } else {
      expect((await dev.teamCall(leadRef, "approve", { requestId, decision: "escalate" })).ok).toBe(true);
    }
    expect(cliHub.requests(key)).toMatchObject([{ id: requestId }]);
    expect(worker()).toMatchObject({ status: "waiting", pendingRequest: { id: requestId } });
    expect(cliHub.summary().waiting).toBe(1);
    expect(cliAttention.counts().needsYou).toBe(1);
    expect((await dev.teamCall(leadRef, "approve", { requestId, decision: "allow" })).ok).toBe(false);
    expect(cliHub.requests(key)).toHaveLength(1);
    expect(dev.msgs.some(m => m.type === "cli.op" && m.op === "answer")).toBe(false);
  });

  it("carries the Bot dispatch and durable task through start, views, report and follow-up", async () => {
    const { f, dev, leadRef, leadKey } = await launchFixture();
    const caller = { bot_id: f.app.store.createBot("协作助手"), task_id: null, conversation_id: null };
    const { dispatchId } = await f.app.botLinks.send(caller, leadKey, { title: "派活", text: "检查" }, async () => undefined);
    const start = await dev.teamCall(leadRef, "start", { agent: "agy", title: "检查", body: "逐项核对" });
    expect(start.data).toMatchObject({ dispatchId, runId: expect.any(String), taskId: expect.any(String) });
    const { taskId, runId } = start.data;
    const link = { dispatchId, runId, taskId };
    const worker = dev.started[0]!.ref as CliSessionRef;
    const op = dev.msgs.find((m) => m.type === "cli.op" && m.op === "start");
    expect(parseCliOpArgs("start", op?.args)?.team).toMatchObject(link);
    const run = f.app.cliTeams.runView(runId)!;
    expect(run).toMatchObject({ id: runId, dispatchId, workers: [link] });
    expect(run.workers[0]?.id).not.toBe(taskId);
    expect(parseServerMessage({ type: "cli.team", run })).toMatchObject({ run: { dispatchId, workers: [link] } });
    expect(parseServerMessage({ type: "cli.team", runs: [run] })).toMatchObject({ runs: [{ dispatchId, workers: [link] }] });
    expect(parseServerMessage({ type: "cli.team", run: { ...run, workers: [{ ...run.workers[0], dispatchId: "other" }] } })).toBeNull();
    const board = (await f.get("cli-agents/board")).data;
    expect(board.dispatches[0]).toMatchObject({ id: dispatchId, teamRunIds: [runId] });
    expect(board.runs[0]).toMatchObject({ id: runId, dispatchId, tasks: [{ id: taskId, runId, dispatchId }] });
    expect((await dev.teamCall(worker, "task")).data).toMatchObject(link);
    const report = { outcome: "succeeded", body: "检查完成" };
    expect((await dev.teamCall(worker, "report", { ...report, taskId: "stale" })).ok).toBe(false);
    expect((await dev.teamCall(worker, "report", { ...report, ...link })).data).toMatchObject({ ...link, outcome: "succeeded" });
    expect((await dev.teamCall(worker, "report", report)).data).toMatchObject({ ...link, idempotent: true });
    const followUp = await dev.teamCall(leadRef, "send", { worker: "agy-1", body: "再核一次", ...link });
    expect(followUp.data).toMatchObject({ ...link, followUp: true });
    expect((await dev.teamCall(worker, "task")).data).toMatchObject(link);
    expect(f.app.store.all("SELECT id FROM cli_team_dispatches WHERE task_id=?", taskId)).toHaveLength(2);

    // If a reused device session is still recorded on two live workers,
    // refuse an ambiguous report and allow only an exact session/task pair.
    const other = await dev.teamCall(leadRef, "start", { agent: "agy", title: "并行检查", body: "检查另一个文件" });
    expect(other.data).toMatchObject({ dispatchId, runId, taskId: expect.any(String) });
    expect(other.data?.taskId).not.toBe(taskId);
    expect((await dev.teamCall(worker, "task", { taskId: other.data.taskId })).ok).toBe(false);
    f.app.store.run("UPDATE cli_team_workers SET session_key=? WHERE run_id=? AND name=?", `${dev.id}:${worker}`, runId, other.data.worker);
    expect((await dev.teamCall(worker, "report", report)).ok).toBe(false);
    expect((await dev.teamCall(worker, "task", link)).data).toMatchObject(link);
  });

  it("does not attach a delayed start to a replacement dispatch on the same lead", async () => {
    const { f, dev, leadRef, leadKey } = await launchFixture();
    const caller = { bot_id: f.app.store.createBot("协作助手"), task_id: null, conversation_id: null };
    const send = (title: string) => f.app.botLinks.send(caller, leadKey, { title, text: title }, async () => undefined);
    const first = await send("旧单");
    const original = dev.onOp;
    let release!: () => void;
    const pending = new Promise<void>((resolve) => { release = resolve; });
    dev.onOp = async (message) => {
      if (message.op === "models") await pending;
      return original(message);
    };
    const start = dev.teamCall(leadRef, "start", { agent: "codex", model: "gpt-5.4", title: "旧单", body: "检查" });
    await until(() => dev.msgs.some((m) => m.type === "cli.op" && m.op === "models"), "model lookup");
    f.app.botLinks.cancelDispatch({ id: first.dispatchId });
    const next = await send("新单");
    release();
    expect(await start).toMatchObject({ ok: false, error: expect.stringContaining("派活已变更") });
    expect(f.app.cliTeams.listRuns(leadKey)).toHaveLength(0);
    expect(f.app.store.get("SELECT team_runs_json FROM bot_cli_dispatches WHERE id=?", String(next.dispatchId))?.team_runs_json).toBe("[]");
  });

  it.each([
    { source: "worktree", branch: "feat/x", missing: "", base: "feat/x" },
    { source: "folder", branch: "feat/x", missing: "", base: undefined },
    { source: "worktree", branch: "feat/../x", missing: "", base: undefined },
    { source: "worktree", branch: "feat/x", missing: "gitBranch", base: undefined },
  ])("selects the worktree base for $source on $branch (missing feature: $missing)", async ({ source, branch, missing, base }) => {
    const { dev, leadRef } = await launchFixture(CLI_FEATURES.filter((feature) => feature !== missing));
    const baseOnOp = dev.onOp;
    dev.onOp = (message) => message.op === "git"
      ? { ok: true, result: { source, branch, head: "abc1234" } }
      : baseOnOp(message);

    const start = await dev.teamCall(leadRef, "start", { agent: "agy", title: "实现", body: "实现功能", in: "worktree" });
    expect(start.ok).toBe(true);
    expect(dev.started[0]?.worktree).toBeDefined();
    expect(dev.started[0]?.worktree?.baseBranch).toBe(base);
    expect(dev.msgs.filter((m) => m.type === "cli.op" && m.op === "git")).toHaveLength(1);
    const ref = dev.started[0]!.ref as CliSessionRef;
    const direct = await until(() => dev.sentTexts.find((s) => s.ref === ref), "AGY task delivered");
    const task = await dev.teamCall(ref, "task");
    expect(task.data?.baseRef).toBe("abc1234");
    for (const text of [direct.text, task.text]) {
      if (base) expect(text).toContain(`工作树只包含主会话分支 ${base} 已提交的内容。`);
      else expect(text).not.toContain("工作树只包含主会话分支");
    }
  });

  it("retries the same worktree request and permissions even if the lead switches branches", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const baseOnOp = dev.onOp;
    let branch = "feat/x";
    dev.onOp = (message) => {
      if (message.op === "git") return { ok: true, result: { source: "worktree", branch, head: "abc1234" } };
      if (message.op === "start" && branch === "feat/x") {
        branch = "feat/y";
        return { ok: false, error: { code: "device_offline" } };
      }
      return baseOnOp(message);
    };
    const start = await dev.teamCall(leadRef, "start", { agent: "codex", role: "验收", title: "验收", body: "检查结果", in: "worktree" });
    expect(start.data?.deferred).toBe(true);
    expect(start.data?.taskId).toEqual(expect.any(String));
    expect(start.data).not.toHaveProperty("dispatchId");
    f.app.cliTeams.recover();
    await until(() => dev.sentTexts.some((s) => s.ref === dev.started[0]?.ref), "retried task delivered");
    const starts = dev.msgs.filter((m) => m.type === "cli.op" && m.op === "start");
    expect(starts).toHaveLength(2);
    expect(starts[0]!.args).toMatchObject({ permissions: "full", worktree: { baseBranch: "feat/x" } });
    expect(starts[1]!.args).toEqual(starts[0]!.args);
    expect(starts[1]!.args.team.taskId).toBe(start.data.taskId);
    expect(dev.msgs.filter((m) => m.type === "cli.op" && m.op === "git")).toHaveLength(1);
    const task = await dev.teamCall(dev.started[0]!.ref as CliSessionRef, "task");
    expect(task.text).toContain("工作树只包含主会话分支 feat/x 已提交的内容。");
    expect(task.data?.baseRef).toBe("abc1234");
  });

  it.each([
    { agent: "codex", role: "Code Reviewer", modes: true, platform: "windows", isReview: true },
    { agent: "codex", role: "Code Reviewer", modes: true, platform: "macos", isReview: true },
    { agent: "codex", role: "复核", modes: false, platform: "windows", isReview: true },
    { agent: "claude", role: "审查", modes: true, platform: "windows", isReview: true },
    { agent: "claude", role: "审查", modes: false, platform: "windows", isReview: true },
    { agent: "claude", role: "实现", modes: true, platform: "windows", isReview: false },
    { agent: "agy", role: "评审", modes: true, platform: "windows", isReview: true },
  ])("launches $agent $role with full on $platform (permissionModes: $modes) and enforces read-only review via prompt rules", async ({ agent, role, modes, platform, isReview }) => {
    const { f, dev, leadRef, leadKey } = await launchFixture(CLI_FEATURES.filter((feature) => modes || feature !== "permissionModes"), platform);

    const start = await dev.teamCall(leadRef, "start", { agent, role, title: "检查", body: "检查结果" });
    expect(start.ok).toBe(true);
    expect(start.data?.permissions).toBe("full");
    expect(dev.started[0]?.permissions).toBe("full");
    const teams = await f.get(`cli-agents/teams?lead=${encodeURIComponent(leadKey)}`);
    expect(teams.data.runs[0].workers[0].permissions).toBe("full");
    const task = await dev.teamCall(dev.started[0]!.ref as CliSessionRef, "task");
    expect(task.ok).toBe(true);
    if (isReview) {
      expect(task.text).toContain("只读审查角色");
    } else {
      expect(task.text).not.toContain("只读审查角色");
    }
  });

  it("runs Flow 9.1 (Claude lead -> AGY impl -> Codex readonly review -> follow-up -> done), enforces worker refusal & 5-worker cap", async () => {
    const f = await fixture();
    const dev = await connectDevice(f);
    const leadRef: CliSessionRef = "claude:lead-1";
    const leadKey = `${dev.id}:${leadRef}`;

    // Verify migration 62 FK integrity
    expect(f.app.store.all("PRAGMA foreign_key_check")).toEqual([]);

    // Connect browser WebSocket stream to verify `workbench` & `cli.team` push
    const wsMsgs: Array<Record<string, any>> = [];
    const browserWs = new WebSocket(f.app.origin.replace("http:", "ws:") + "/api/cli-agents/stream", {
      headers: { Authorization: "Bearer " + OWNER },
    });
    cleanups.push(() => browserWs.terminate());
    browserWs.on("message", (raw, isBinary) => {
      if (isBinary) return;
      const parsed = parseServerMessage(JSON.parse(raw.toString()));
      if (parsed) wsMsgs.push(parsed as Record<string, any>);
    });
    await new Promise<void>((resolve) => browserWs.once("open", () => resolve()));
    browserWs.send(JSON.stringify({ type: "sub.list" }));
    await until(() => wsMsgs.some((m) => m.type === "cli.team" && Array.isArray(m.runs)), "initial cli.team snapshot");

    // Announce lead session
    dev.sessions([{
      engine: "claude",
      nativeId: "lead-1",
      configDir: "C:/cfg",
      cwd: "C:/repo",
      title: "登录接口限流方案",
      state: "idle",
      liveIn: "nexbot",
      sendVia: "inbox",
      terminal: "hc://lead-1",
      lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f.app.cliHub.session(leadKey), "lead registered");

    // 1. Lead starts AGY implementer
    const startAgy = await dev.teamCall(leadRef, "start", {
      agent: "agy",
      role: "实现",
      title: "实现登录限流中间件",
      body: "按 plan.md 实现双维度限流。",
      in: "worktree",
    });
    expect(startAgy.ok).toBe(true);
    expect(startAgy.data?.worker).toBe("agy-1");
    expect(dev.started[0]?.team).toMatchObject({ workerName: "agy-1", role: "实现" });

    const agyRef = dev.started[0]!.ref as CliSessionRef;
    // AGY receives structured envelope directly
    const agyFirstMsg = await until(() => dev.sentTexts.find((s) => s.ref === agyRef), "agy task delivered");
    expect(agyFirstMsg.text).toContain("<!-- nexagent-team:");
    expect(agyFirstMsg.text).toContain("按 plan.md 实现双维度限流");

    // Workbench tree has worker under lead AND browser stream got cli.team + workbench updates
    const wbRows = f.app.cliWorkbench.list();
    const leadWb = wbRows.find((r) => r.sessionKey === leadKey);
    const agyWb = wbRows.find((r) => r.sessionKey === `${dev.id}:${agyRef}`);
    expect(agyWb?.kind).toBe("worker");
    expect(agyWb?.parentId).toBe(leadWb?.id);
    await until(() => wsMsgs.some((m) => m.type === "cli.team" && m.run?.workers?.length === 1), "ws cli.team run push");
    // Browser parseServerMessage must accept workbench snapshots containing root sessions (parentId: null)
    await until(() => wsMsgs.some((m) => m.type === "workbench" && Array.isArray(m.sessions) && m.sessions.some((row: any) => row.parentId === null)), "ws workbench root push");

    // HARD RULE: Worker calling `nex start` MUST be refused!
    const workerStart = await dev.teamCall(agyRef, "start", { agent: "codex", title: "偷派", body: "nope" });
    expect(workerStart.ok).toBe(false);
    expect(workerStart.error).toContain("工人不能派活");

    // Lead cannot call `nex done` while agy-1 is still running
    const earlyDone = await dev.teamCall(leadRef, "done", { body: "提前结束" });
    expect(earlyDone.ok).toBe(false);
    expect(earlyDone.error).toContain("agy-1");

    // 2. AGY submits report -> lead receives structured report card
    const agyReport = await dev.teamCall(agyRef, "report", {
      outcome: "succeeded",
      body: "已完成限流中间件，14 条单测通过。",
      files: ["server/auth/rate-limit.ts"],
    });
    expect(agyReport.ok).toBe(true);
    const leadReportMsg = await until(() => dev.sentTexts.find((s) => s.ref === leadRef && s.text.includes("已完成限流中间件")), "lead receives agy report");
    expect(leadReportMsg.text).toContain("<!-- nexagent-team:");

    // 3. Lead starts Codex readonly reviewer inside agy-1's worktree
    const startCodex = await dev.teamCall(leadRef, "start", {
      agent: "codex",
      role: "审查",
      title: "审查登录限流",
      body: "只读审查边界问题。",
      in: "agy-1",
    });
    expect(startCodex.ok).toBe(true);
    expect(startCodex.data?.worker).toBe("codex-1");
    expect(dev.started[1]?.cwd).toBe(dev.started[0]?.cwd);
    expect(dev.started[1]?.permissions).toBe("full");

    const codexRef = dev.started[1]!.ref as CliSessionRef;
    // Codex terminal worker gets constant 1-line pointer, NOT pasted spec
    const codexFirstMsg = await until(() => dev.sentTexts.find((s) => s.ref === codexRef), "codex task pointer");
    expect(codexFirstMsg.text).toBe("[NexAgent] The lead assigned you a task. Run `nex task` and follow it.");

    // Codex runs `nex task` to read full spec + base_ref
    const codexTask = await dev.teamCall(codexRef, "task");
    expect(codexTask.ok).toBe(true);
    expect(codexTask.text).toContain("只读审查边界问题");
    expect(codexTask.text).toContain("只读审查角色");
    expect(codexTask.text).toContain("abc1234");

    // Codex reports findings
    const codexReport = await dev.teamCall(codexRef, "report", {
      outcome: "succeeded",
      body: "发现 1 个高优先级问题。",
      findings: [{ severity: "high", file: "server/auth/rate-limit.ts", line: 84, issue: "未校验可信代理" }],
    });
    expect(codexReport.ok).toBe(true);
    const leadReviewMsg = await until(() => dev.sentTexts.find((s) => s.ref === leadRef && s.text.includes("发现 1 个高优先级问题")), "lead receives codex review");
    expect(leadReviewMsg.text).toContain("\"kind\":\"review\"");

    // 4. Lead sends follow-up to agy-1 (opens round 2), AGY reports with current assignmentId
    const followUp = await dev.teamCall(leadRef, "send", { worker: "agy-1", body: "请修复 trustedProxies 校验" });
    expect(followUp.ok).toBe(true);
    expect(followUp.data?.followUp).toBe(true);
    const agyRound2AssignmentId = String(followUp.data?.assignmentId ?? "");
    expect(agyRound2AssignmentId).toBeTruthy();
    const agyRound2Msg = await until(() => dev.sentTexts.find((s) => s.ref === agyRef && s.text.includes("trustedProxies")), "agy follow-up delivered");
    expect(agyRound2Msg.text).toContain(`--assignment ${agyRound2AssignmentId}`);
    expect((await dev.teamCall(agyRef, "report", { outcome: "succeeded", body: "缺少编号应被拒" })).ok).toBe(false);
    const agyReport2 = await dev.teamCall(agyRef, "report", { outcome: "succeeded", assignmentId: agyRound2AssignmentId, body: "已修复并补测。" });
    expect(agyReport2.ok).toBe(true);

    // 5. HARD RULE: 6th worker MUST be refused (default maxWorkers=5)
    for (let i = 3; i <= 5; i++) {
      const res = await dev.teamCall(leadRef, "start", { agent: "agy", title: `额外任务 ${i}`, body: `任务 ${i}` });
      expect(res.ok).toBe(true);
    }
    const sixth = await dev.teamCall(leadRef, "start", { agent: "agy", title: "第 6 个工人", body: "超限" });
    expect(sixth.ok).toBe(false);
    expect(sixth.error).toContain("上限");

    const teamsRes = await f.get(`cli-agents/teams?lead=${encodeURIComponent(leadKey)}`);
    expect(teamsRes.status).toBe(200);
    expect(teamsRes.data.runs[0].workers).toHaveLength(5);
    expect(teamsRes.data.runs[0].limitHit).toContain("上限");

    // Stop extra workers 3..5 and finish via `nex done`
    for (const w of ["agy-2", "agy-3", "agy-4"]) {
      expect((await dev.teamCall(leadRef, "stop", { worker: w })).ok).toBe(true);
    }
    const done = await dev.teamCall(leadRef, "done", { body: "登录限流实现并复审通过。" });
    expect(done.ok).toBe(true);
    const finishedRuns = await f.get(`cli-agents/teams?lead=${encodeURIComponent(leadKey)}`);
    expect(finishedRuns.data.runs[0].status).toBe("finished");
    expect(finishedRuns.data.runs[0].summary).toContain("登录限流实现并复审通过");

    // Cascade archive lead -> archives workers too
    const archiveRes = await f.call("cli-agents/sessions/archive", { key: leadKey });
    expect(archiveRes.status).toBe(200);
    expect(dev.archivedOps.some((op) => op.ref === leadRef && op.archived)).toBe(true);
    expect(dev.archivedOps.some((op) => op.ref === agyRef && op.archived)).toBe(true);
    expect(dev.archivedOps.some((op) => op.ref === codexRef && op.archived)).toBe(true);
  });

  it("delivers Pi tasks as structured messages to a full access RPC worker", async () => {
    const f = await fixture();
    const dev = await connectDevice(f);
    const ref: CliSessionRef = "pi:lead";
    dev.sessions([{
      engine: "pi", nativeId: "lead", configDir: "C:/cfg", cwd: "C:/repo", title: "Pi", state: "idle",
      liveIn: "background", sendVia: "rpc", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f.app.cliHub.session(dev.id + ":" + ref));
    const worker = await dev.teamCall(ref, "start", { agent: "pi", title: "检查", body: "检查 Pi 数据流" });
    expect(worker.ok).toBe(true);
    expect(dev.started[0]).toMatchObject({ engine: "pi", permissions: "full" });
    const sent = await until(() => dev.sentTexts.find(s => s.ref === dev.started[0].ref));
    expect(sent.text).toContain("<!-- nexagent-team:");
    expect(sent.text).toContain("检查 Pi 数据流");
    const workerRef = dev.started[0].ref as CliSessionRef;
    expect((await dev.teamCall(workerRef, "report", completed)).ok).toBe(true);
    expect((await dev.teamCall(ref, "stop", { worker: worker.data.worker })).ok).toBe(true);
    expect(dev.msgs.some(m => m.type === "cli.op" && m.op === "stop_session" && m.args.ref === workerRef)).toBe(true);
    expect((await dev.teamCall(ref, "status")).text).toContain("有效工人 0/5");
  });

  it("handles --after dependencies, prompt-level boundary rules, silent-worker nudge/escalation, and disconnect/reconnect with no lost or duplicated mail", async () => {
    const f = await fixture();
    const dev = await connectDevice(f);
    const leadRef: CliSessionRef = "agy:lead-2";
    const leadKey = `${dev.id}:${leadRef}`;

    dev.sessions([{
      engine: "agy",
      nativeId: "lead-2",
      configDir: "C:/cfg",
      cwd: "C:/repo",
      title: "并行与容错测试",
      state: "idle",
      liveIn: "background",
      sendVia: "acp",
      lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f.app.cliHub.session(leadKey), "lead-2 registered");

    // Settings update pushes cli.team.config to device
    const putSettings = await f.call("cli-agents/team-settings", { settings: { dispatchMode: "auto", maxWorkers: 5, allowNexInAsk: true } }, "PUT");
    expect(putSettings.status).toBe(200);
    expect(putSettings.data.settings.dispatchMode).toBe("auto");
    await until(() => dev.msgs.some((m) => m.type === "cli.team.config" && m.config?.dispatchMode === "auto"), "cli.team.config pushed");

    // Parallel worktree workers + downstream `--after` worker
    const w1 = await dev.teamCall(leadRef, "start", { agent: "agy", title: "前端", body: "做前端", in: "worktree" });
    const w2 = await dev.teamCall(leadRef, "start", { agent: "codex", title: "后端", body: "做后端", in: "worktree" });
    const w3 = await dev.teamCall(leadRef, "start", { agent: "agy", title: "联调测试", body: "跑集成测试", after: "agy-1,codex-1" });
    expect(w1.ok && w2.ok && w3.ok).toBe(true);
    expect(w3.data?.status).toBe("waiting");
    expect(dev.started).toHaveLength(2); // w3 NOT started yet!

    const w1Ref = dev.started[0]!.ref as CliSessionRef;
    const w2Ref = dev.started[1]!.ref as CliSessionRef;

    // Silent worker nudge -> second silent turn escalates to lead
    dev.turn(w1Ref, 1);
    await until(() => dev.sentTexts.some((s) => s.ref === w1Ref && s.text.includes("Your turn ended without a report")), "first nudge sent");
    dev.turn(w1Ref, 2);
    await until(() => dev.sentTexts.some((s) => s.ref === leadRef && s.text.includes("停下了但没有汇报")), "escalation sent to lead");

    // Both upstream workers succeed -> w3 auto-launches!
    expect((await dev.teamCall(w1Ref, "report", { outcome: "succeeded", body: "前端完成" })).ok).toBe(true);
    expect(dev.started).toHaveLength(2);
    expect((await dev.teamCall(w2Ref, "report", { outcome: "succeeded", body: "后端完成" })).ok).toBe(true);
    await until(() => dev.started.length === 3, "downstream --after worker auto-launched");
    const w3Ref = dev.started[2]!.ref as CliSessionRef;
    await until(() => dev.sentTexts.some((s) => s.ref === w3Ref && s.text.includes("跑集成测试")), "w3 initial task delivered");
    await wait(30);

    // High-risk boundary actions are enforced via prompt soft constraints (no keyword interception card).
    const softBoundarySend = await dev.teamCall(leadRef, "send", {
      worker: "agy-2",
      body: "注意：不推送、不合并到主分支、不删除分支，也不要执行 git push",
    });
    expect(softBoundarySend.ok).toBe(true);
    expect(softBoundarySend.data?.held).toBeUndefined();
    expect(f.app.cliHub.requests(leadKey).find((r) => r.tool === "nexbot:team:boundary")).toBeUndefined();
    await until(() => dev.sentTexts.some((s) => s.ref === w3Ref && s.text.includes("不删除分支")), "soft-boundary message delivered");

    // Pause -> Disconnect device -> Worker reports -> Resume & Reconnect -> delivered ONCE (no loss, no dup!)
    const runId = (await f.get(`cli-agents/teams?lead=${encodeURIComponent(leadKey)}`)).data.runs[0].id as string;
    expect((await f.call(`cli-agents/teams/${runId}/pause`, {})).status).toBe(200);
    expect((await dev.teamCall(w3Ref, "report", { outcome: "succeeded", body: "联调 100% 通过-唯一回执" })).ok).toBe(true);

    // Disconnect device before resuming so delivery cannot go out while offline
    await dev.disconnect();
    expect((await f.call(`cli-agents/teams/${runId}/resume`, {})).status).toBe(200);
    await wait(120);
    expect(dev.sentTexts.filter((s) => s.ref === leadRef && s.text.includes("联调 100% 通过-唯一回执"))).toHaveLength(0);

    // Reconnect device and re-announce lead session as idle
    await dev.reconnect();
    dev.sessions([{
      engine: "agy",
      nativeId: "lead-2",
      configDir: "C:/cfg",
      cwd: "C:/repo",
      title: "并行与容错测试",
      state: "idle",
      liveIn: "background",
      sendVia: "acp",
      lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => dev.sentTexts.some((s) => s.ref === leadRef && s.text.includes("联调 100% 通过-唯一回执")), "post-reconnect delivery");
    await wait(150);
    expect(dev.sentTexts.filter((s) => s.ref === leadRef && s.text.includes("联调 100% 通过-唯一回执"))).toHaveLength(1);
  });

  it("enforces high-risk boundary rules via prompts without blocking nex task, cleans up legacy boundary cards on recover, respects pause for --after workers, and survives reconnect stopped flash", async () => {
    const f = await fixture();
    const dev = await connectDevice(f);
    const leadRef: CliSessionRef = "claude:lead-3";
    const leadKey = `${dev.id}:${leadRef}`;

    dev.sessions([{
      engine: "claude",
      nativeId: "lead-3",
      configDir: "C:/cfg",
      cwd: "C:/repo",
      title: "审查回归测试",
      state: "idle",
      liveIn: "nexbot",
      sendVia: "inbox",
      terminal: "hc://lead-3",
      lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f.app.cliHub.session(leadKey), "lead-3 registered");

    // 1. High-risk boundaries are enforced via lead guide & worker rules (soft constraint), not keyword interception.
    const guideRes = await dev.teamCall(leadRef, "guide");
    expect(guideRes.ok).toBe(true);
    expect(guideRes.text).toContain("高风险边界动作");
    expect(guideRes.text).toContain("git push");
    expect(guideRes.text).not.toContain("用户协作配置脚本");

    // Saving a collaboration script injects it into lead `nex guide` (and fallback `nex agents` once when skipped).
    const scriptText = "- 主会话只规划与审查，不直接改业务代码\n- 实现用 Claude，独立审查用 Codex（high）";
    const saveScript = await f.call("cli-agents/team-settings", { settings: { script: scriptText.replace(/\n/g, "\r\n") } }, "PUT");
    expect(saveScript.status).toBe(200);
    expect(saveScript.data.settings.script).toBe(scriptText);
    const guideWithScript = await dev.teamCall(leadRef, "guide");
    expect(guideWithScript.ok).toBe(true);
    expect(guideWithScript.text).toContain("用户协作配置脚本");
    expect(guideWithScript.text).toContain(scriptText);
    expect(guideWithScript.data?.script).toBe(scriptText);
    // Already seen via `nex guide`, so repeated `nex guide` / `nex agents` do not repeat the script body.
    const guideRepeat = await dev.teamCall(leadRef, "guide");
    expect(guideRepeat.ok).toBe(true);
    expect(guideRepeat.text).not.toContain(scriptText);
    expect(guideRepeat.data?.script).toBeUndefined();
    const agentsAfterGuide = await dev.teamCall(leadRef, "agents");
    expect(agentsAfterGuide.ok).toBe(true);
    expect(agentsAfterGuide.text).not.toContain("用户协作配置脚本");
    // Updating the script re-injects once on the next collaboration entry call.
    const updatedScript = "- 仅允许 Codex 执行只读审查";
    const saveUpdated = await f.call("cli-agents/team-settings", { settings: { script: updatedScript } }, "PUT");
    expect(saveUpdated.status).toBe(200);
    const agentsAfterUpdate = await dev.teamCall(leadRef, "agents");
    expect(agentsAfterUpdate.ok).toBe(true);
    expect(agentsAfterUpdate.text).toContain(updatedScript);
    const agentsAfterUpdateRepeat = await dev.teamCall(leadRef, "agents");
    expect(agentsAfterUpdateRepeat.ok).toBe(true);
    expect(agentsAfterUpdateRepeat.text).not.toContain(updatedScript);

    const startSoft = await dev.teamCall(leadRef, "start", {
      agent: "codex",
      title: "本地改动",
      body: "完成实现，注意不要推送、不合并到主分支、不删除分支",
    });
    expect(startSoft.ok).toBe(true);
    expect(startSoft.data?.held).toBeUndefined();
    const softWorkerRef = dev.started[0]!.ref as CliSessionRef;
    expect(f.app.cliHub.requests(leadKey).find((r) => r.tool === "nexbot:team:boundary")).toBeUndefined();

    // Worker calling `nex guide` does not receive the lead's collaboration script.
    const workerGuide = await dev.teamCall(softWorkerRef, "guide");
    expect(workerGuide.ok).toBe(true);
    expect(workerGuide.text).not.toContain("用户协作配置脚本");

    // Worker calling `nex task` receives both the prompt soft-constraint rules and the task spec.
    const taskRes = await dev.teamCall(softWorkerRef, "task");
    expect(taskRes.ok).toBe(true);
    expect(taskRes.text).toContain("严禁擅自执行高风险/不可逆外部操作");
    expect(taskRes.text).toContain("不删除分支");

    // Stopping a worker cancels its task and blocks subsequent `nex task`.
    expect((await dev.teamCall(leadRef, "stop", { worker: "codex-1" })).ok).toBe(true);
    const taskAfterStop = await dev.teamCall(softWorkerRef, "task");
    expect(taskAfterStop.ok).toBe(false);
    expect(taskAfterStop.text ?? "").not.toContain("不删除分支");

    // Legacy boundary confirmation cards left over from prior versions are closed cleanly on recover().
    const legacyCardId = f.app.cliHub.addCoreRequest(leadKey, {
      tool: "nexbot:team:boundary",
      summary: "legacy boundary card",
      questions: [{ header: "边界动作确认", question: "legacy", options: [{ label: "允许发送", description: "allow" }] }],
      expiresAt: Date.now() + 60_000,
    });
    expect(legacyCardId).toBeTruthy();
    f.app.cliTeams.recover();
    expect(f.app.cliHub.requests(leadKey).some((r) => r.id === legacyCardId)).toBe(false);

    // 2. Paused run MUST NOT launch downstream --after worker when upstream reports; resume launches it
    const upstream = await dev.teamCall(leadRef, "start", { agent: "agy", title: "上游", body: "上游实现" });
    expect(upstream.ok).toBe(true);
    const upstreamRef = dev.started[1]!.ref as CliSessionRef;
    const downstream = await dev.teamCall(leadRef, "start", { agent: "agy", title: "下游", body: "下游测试", after: "agy-1" });
    expect(downstream.ok).toBe(true);
    expect(downstream.data?.status).toBe("waiting");
    const runId = (await f.get(`cli-agents/teams?lead=${encodeURIComponent(leadKey)}`)).data.runs[0].id as string;

    // Brief `stopped` flash during reconnect must NOT fail an active worker
    dev.sessions([{
      engine: "agy", nativeId: upstreamRef.slice(4), configDir: "C:/cfg", cwd: "C:/repo",
      title: "上游", state: "stopped", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
    }]);
    await wait(30);
    dev.sessions([{
      engine: "agy", nativeId: upstreamRef.slice(4), configDir: "C:/cfg", cwd: "C:/repo",
      title: "上游", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
    }]);
    await wait(30);
    expect((await f.get(`cli-agents/teams?lead=${encodeURIComponent(leadKey)}`)).data.runs[0].workers.find((w: any) => w.name === "agy-1")?.status).not.toBe("failed");

    // Pause run, then upstream succeeds -> downstream stays unlaunched until resumed
    expect((await f.call(`cli-agents/teams/${runId}/pause`, {})).status).toBe(200);
    expect((await dev.teamCall(upstreamRef, "report", { outcome: "succeeded", body: "上游完成" })).ok).toBe(true);
    await wait(80);
    expect(dev.started).toHaveLength(2);

    // Resume run -> downstream ready task now auto-launches!
    expect((await f.call(`cli-agents/teams/${runId}/resume`, {})).status).toBe(200);
    await until(() => dev.started.length === 3, "downstream launched after resume");
    const downstreamRef = dev.started[2]!.ref as CliSessionRef;

    // Stop downstream worker -> cancels pending mail so it never wakes back up
    expect((await f.call(`cli-agents/teams/${runId}/workers/agy-2/stop`, {})).status).toBe(200);
    const sentBefore = dev.sentTexts.filter((s) => s.ref === downstreamRef).length;
    await wait(120);
    expect(dev.sentTexts.filter((s) => s.ref === downstreamRef).length).toBe(sentBefore);
  });

  it("keeps AGY workers at full access, falls back to pointers above 32 KiB, and propagates multi-level --after failures", async () => {
    const f = await fixture();
    const dev = await connectDevice(f);
    const leadRef: CliSessionRef = "agy:lead-r2";
    const leadKey = `${dev.id}:${leadRef}`;
    dev.sessions([{
      engine: "agy", nativeId: "lead-r2", configDir: "C:/cfg", cwd: "C:/repo",
      title: "主控 R2", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f.app.cliHub.session(leadKey)?.online, "lead online");

    // 1. AGY workers always launch with permissions="full" (even if omitted or `ask` is passed).
    const bigSpec = "X".repeat(40 * 1024);
    const s1 = await dev.teamCall(leadRef, "start", { agent: "agy", title: "大任务", body: bigSpec, permissions: "ask" });
    expect(s1.ok).toBe(true);
    expect(dev.started[0]?.permissions).toBe("full");
    const run1 = (await f.get(`cli-agents/teams?lead=${encodeURIComponent(leadKey)}`)).data.runs[0];
    expect(run1.workers[0].permissions).toBe("full");

    // 8a. AGY task > 32 KiB falls back to 1-line `nex task` pointer; `nex task` returns full 40 KiB spec.
    const w1Ref = dev.started[0]!.ref as CliSessionRef;
    await until(() => dev.sentTexts.some((entry) => entry.ref === w1Ref), "w1 task delivered");
    const w1Delivered = dev.sentTexts.find((entry) => entry.ref === w1Ref)!.text;
    expect(w1Delivered).toContain("nex task");
    expect(Buffer.byteLength(w1Delivered, "utf8")).toBeLessThanOrEqual(32 * 1024);
    const readSpec = await dev.teamCall(w1Ref, "task");
    expect(readSpec.ok).toBe(true);
    expect(readSpec.text).toContain(bigSpec);

    // 9. Multi-level dependency chain: agy-2 waits on agy-1, agy-3 waits on agy-2.
    const s2 = await dev.teamCall(leadRef, "start", { agent: "agy", title: "中游", body: "中游任务", after: "agy-1" });
    expect(s2.ok).toBe(true);
    const s3 = await dev.teamCall(leadRef, "start", { agent: "agy", title: "末端", body: "末端任务", after: "agy-2" });
    expect(s3.ok).toBe(true);

    // 8b + 9. agy-1 fails with a 40 KiB report:
    // - Both agy-2 AND agy-3 must transition to `blocked` so `nex done` succeeds.
    // - Lead receives 1-line `nex inbox` pointer (<= 32 KiB) instead of oversized envelope, and `nex inbox` returns the full 40 KiB report.
    const bigReport = "R".repeat(40 * 1024);
    const rep = await dev.teamCall(w1Ref, "report", { outcome: "failed", body: bigReport });
    expect(rep.ok).toBe(true);

    const tasks = f.app.store.all("SELECT status FROM cli_team_tasks WHERE run_id=? ORDER BY created_at ASC, rowid ASC", run1.id);
    expect(tasks.map((t) => t.status)).toEqual(["failed", "blocked", "blocked"]);

    await until(() => dev.sentTexts.some((entry) => entry.ref === leadRef), "lead woken");
    const leadWoke = dev.sentTexts.find((entry) => entry.ref === leadRef)!.text;
    expect(leadWoke).toContain("nex inbox");
    expect(Buffer.byteLength(leadWoke, "utf8")).toBeLessThanOrEqual(32 * 1024);

    const inbox = await dev.teamCall(leadRef, "inbox");
    expect(inbox.ok).toBe(true);
    expect(inbox.text).toContain(bigReport);

    const done = await dev.teamCall(leadRef, "done", { text: "全部已结算" });
    expect(done.ok).toBe(true);
  });

  it("claims tasks atomically across git probe pause/resume and preserves ready tasks while device is offline on recover", async () => {
    const f = await fixture();
    const dev = await connectDevice(f);
    const leadRef: CliSessionRef = "agy:lead-claim";
    const leadKey = `${dev.id}:${leadRef}`;
    dev.sessions([{
      engine: "agy", nativeId: "lead-claim", configDir: "C:/cfg", cwd: "C:/repo",
      title: "主控领取", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f.app.cliHub.session(leadKey)?.online, "lead online");

    // 3. Delay git reply while pause + resume races: task must launch at most ONCE.
    const baseOnOp = dev.onOp;
    let releaseGit!: () => void;
    let gitEntered!: () => void;
    const gitWaiting = new Promise<void>((resolve) => { gitEntered = resolve; });
    dev.onOp = (message) => {
      if (message.op === "git") {
        gitEntered();
        return new Promise((resolve) => {
          releaseGit = () => resolve({ ok: true, result: { source: "folder", head: "deadbeef", branch: "main" } });
        });
      }
      return baseOnOp(message);
    };

    const startPromise = dev.teamCall(leadRef, "start", { agent: "agy", title: "并发领取", body: "只应启动一次" });
    await gitWaiting;
    const runId = (await f.get(`cli-agents/teams?lead=${encodeURIComponent(leadKey)}`)).data.runs[0].id as string;
    expect((await f.call(`cli-agents/teams/${runId}/pause`, {})).status).toBe(200);
    expect((await f.call(`cli-agents/teams/${runId}/resume`, {})).status).toBe(200);
    releaseGit();
    const startedRes = await startPromise;
    expect(startedRes.ok).toBe(true);
    await wait(80);
    expect(dev.started).toHaveLength(1);

    // 5. Queue a downstream worker, make it ready while device is offline, and run `recover()`:
    //    it must remain `ready` (not `failed`) until the device reconnects, then auto-launch.
    dev.onOp = baseOnOp;
    const w1Ref = dev.started[0]!.ref as CliSessionRef;
    expect((await dev.teamCall(leadRef, "start", { agent: "agy", title: "离线就绪", body: "重连后启动", after: "agy-1" })).ok).toBe(true);
    expect((await f.call(`cli-agents/teams/${runId}/pause`, {})).status).toBe(200);
    expect((await dev.teamCall(w1Ref, "report", { outcome: "succeeded", body: "完成" })).ok).toBe(true);
    // Downstream task is now `ready` while paused; flip run back to active in DB while device is disconnected and call `recover()`.
    await dev.disconnect();
    await until(() => !f.app.cliHub.list().devices.find((d) => d.id === dev.id)?.online, "device offline");
    f.app.store.run("UPDATE cli_team_runs SET status='active' WHERE id=?", runId);
    f.app.cliTeams.recover();
    await wait(80);
    const readyRow = f.app.store.get("SELECT t.status AS tstatus, w.status AS wstatus FROM cli_team_tasks t JOIN cli_team_workers w ON w.id=t.worker_id WHERE w.name='agy-2' AND w.run_id=?", runId);
    expect(readyRow).toEqual({ tstatus: "ready", wstatus: "starting" });

    // Reconnect device -> agy-2 launches automatically!
    await dev.reconnect();
    dev.sessions([{
      engine: "agy", nativeId: "lead-claim", configDir: "C:/cfg", cwd: "C:/repo",
      title: "主控领取", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => dev.started.length === 2, "ready task launched on device online");
  });

  it("recovers lost start receipts by start_op_id (stopping late-discovered stopped workers) and reconciles uncertain outbox deliveries", async () => {
    const f = await fixture({ graceMs: 0, opTimeoutMs: 400 });
    const dev = await connectDevice(f);
    const leadRef: CliSessionRef = "agy:lead-rec";
    const leadKey = `${dev.id}:${leadRef}`;
    dev.sessions([{
      engine: "agy", nativeId: "lead-rec", configDir: "C:/cfg", cwd: "C:/repo",
      title: "主控恢复", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f.app.cliHub.session(leadKey)?.online, "lead online");

    // 4a. Drop start reply -> dispatch enters `unknown` with persisted `start_op_id`; late reply recovers worker & delivers task.
    const baseOnOp = dev.onOp;
    let droppedStartOpId = "";
    let dropNextStart = true;
    dev.onOp = (message) => {
      if (message.op === "git") return { ok: true, result: { source: "worktree", branch: "feat/x", head: "abc1234" } };
      if (message.op === "start" && dropNextStart) {
        dropNextStart = false;
        droppedStartOpId = String(message.opId);
        return undefined; // simulate lost receipt
      }
      return baseOnOp(message);
    };

    const s1 = await dev.teamCall(leadRef, "start", { agent: "agy", title: "丢失回执1", body: "恢复启动", in: "worktree" }, "req-start-unk-1");
    expect(s1).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-start-unk-1" });
    expect(s1.error).toContain("nex status");
    expect(s1.error).toContain("nex inbox");
    expect(s1.error).toContain("不要重复派发");
    expect(
      f.app.store.get("SELECT status FROM cli_team_call_receipts WHERE caller_key=? AND command='start' AND request_id='req-start-unk-1'", leadKey)?.status,
    ).toBe("unknown");
    const s1Replay = await dev.teamCall(leadRef, "start", { agent: "agy", title: "丢失回执1", body: "恢复启动", in: "worktree" }, "req-start-unk-1");
    expect(s1Replay).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-start-unk-1" });
    expect(droppedStartOpId).toBeTruthy();
    const disp1 = f.app.store.get("SELECT status, start_op_id FROM cli_team_dispatches WHERE start_op_id=?", droppedStartOpId);
    expect(disp1).toEqual({ status: "unknown", start_op_id: droppedStartOpId });

    // Reconnect asks device to reconcile unknown opId, and late `cli.reply` binds session_key + delivers task.
    await dev.disconnect();
    await dev.reconnect();
    await until(() => dev.msgs.some((m) => m.type === "cli.resync" && Array.isArray(m.reconcileOps) && m.reconcileOps.includes(droppedStartOpId)), "resync reconcileOps");
    const recoveredRef: CliSessionRef = "agy:w-recovered-1";
    dev.sessions([
      { engine: "agy", nativeId: "lead-rec", configDir: "C:/cfg", cwd: "C:/repo", title: "主控恢复", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: "w-recovered-1", configDir: "C:/cfg", cwd: "C:/repo", title: "丢失回执1", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
    ], { full: true });
    dev.send({ type: "cli.reply", opId: droppedStartOpId, ok: true, result: { ref: recoveredRef, cwd: "C:/repo" } });
    const recoveredTask = await until(() => dev.sentTexts.find((entry) => entry.ref === recoveredRef), "recovered worker received task");
    expect(recoveredTask.text).toContain("工作树只包含主会话分支 feat/x 已提交的内容。");
    expect(recoveredTask.text).toContain("abc1234");

    // 4b. Drop start reply for worker 2, stop worker 2 while unknown, then late reply arrives -> Core stops real device session!
    dropNextStart = true;
    let droppedStopOpId = "";
    dev.onOp = (message) => {
      if (message.op === "start" && dropNextStart) {
        dropNextStart = false;
        droppedStopOpId = String(message.opId);
        return undefined;
      }
      return baseOnOp(message);
    };
    const s2 = await dev.teamCall(leadRef, "start", { agent: "agy", title: "丢失回执2", body: "随后被停止" });
    expect(s2).toMatchObject({ ok: false, status: "unknown", uncertain: true });
    expect(s2.requestId).toBeUndefined();
    expect((await dev.teamCall(leadRef, "stop", { worker: "agy-2", reason: "取消" })).ok).toBe(true);
    const lateStoppedRef: CliSessionRef = "agy:w-recovered-2";
    dev.send({ type: "cli.reply", opId: droppedStopOpId, ok: true, result: { ref: lateStoppedRef, cwd: "C:/repo" } });
    await until(() => dev.interruptedRefs.includes(lateStoppedRef), "late-discovered stopped worker interrupted on device");

    // 7. Uncertain outbox delivery must NOT mark `cli_team_mail` as `delivered`; late failed (`busy`) reply triggers clean retry.
    let dropLeadSend = true;
    let uncertainSendOpId = "";
    dev.onOp = (message) => {
      if (message.op === "send" && message.args.ref === leadRef && dropLeadSend) {
        dropLeadSend = false;
        uncertainSendOpId = String(message.opId);
        return undefined; // timeout -> uncertain
      }
      return baseOnOp(message);
    };
    const reportRes = await dev.teamCall(recoveredRef, "report", { outcome: "succeeded", body: "汇报测试" });
    expect(reportRes.ok).toBe(true);
    const reportMailId = String(reportRes.data?.mailId);
    await until(() => Boolean(uncertainSendOpId), "lead send reached device");
    await until(() => {
      const m = f.app.store.get("SELECT status, hold_reason, outbox_id FROM cli_team_mail WHERE id=?", reportMailId);
      return m?.status === "queued" && m?.hold_reason === "uncertain" && Boolean(m?.outbox_id);
    }, "mail stays queued/uncertain, not delivered");

    // Late reply confirms transient `busy` failure -> team withdraws failed outbox, lifts pause, retries & delivers!
    dev.send({ type: "cli.reply", opId: uncertainSendOpId, ok: false, error: { code: "busy", message: "busy" } });
    await until(() => {
      const m = f.app.store.get("SELECT status FROM cli_team_mail WHERE id=?", reportMailId);
      return m?.status === "delivered";
    }, "mail retried and delivered after confirmed busy failure");
    expect(dev.sentTexts.filter((entry) => entry.ref === leadRef && entry.text.includes("汇报测试"))).toHaveLength(1);

    // 8. Cross-device mid-start disconnect: direct `start` preserves `status:'unknown', uncertain:true, requestId` & `unknown` receipt;
    //    deferred `launchReadyTasks` reports "启动结果待确认" (never definitive "启动失败") and never duplicate-launches.
    const remote = await connectDevice(f, "Remote Unknown", CAP.features, "macos");
    const baseRemoteOnOp = remote.onOp;
    let remoteStartOpId = "";
    remote.onOp = (message) => {
      if (message.op === "start") {
        remoteStartOpId = String(message.opId);
        void remote.disconnect();
        return undefined;
      }
      return baseRemoteOnOp(message);
    };
    const remoteUnk = await dev.teamCall(
      leadRef,
      "start",
      { agent: "codex", device: "Remote Unknown", cwd: "/Users/dev/repo", title: "远端掉线未决", body: "drop mid-start" },
      "req-remote-unk-1",
    );
    expect(remoteUnk).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-remote-unk-1" });
    expect(remoteUnk.error).toContain("nex status");
    expect(remoteUnk.error).toContain("nex inbox");
    expect(remoteUnk.error).toContain("不要重复派发");
    expect(
      f.app.store.get("SELECT status FROM cli_team_call_receipts WHERE caller_key=? AND command='start' AND request_id='req-remote-unk-1'", leadKey)?.status,
    ).toBe("unknown");
    expect(
      await dev.teamCall(
        leadRef,
        "start",
        { agent: "codex", device: "Remote Unknown", cwd: "/Users/dev/repo", title: "远端掉线未决", body: "drop mid-start" },
        "req-remote-unk-1",
      ),
    ).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-remote-unk-1" });
    expect(f.app.store.get("SELECT status FROM cli_team_dispatches WHERE start_op_id=?", remoteStartOpId)?.status).toBe("unknown");

    // Deferred task launched via `launchReadyTasks` hits remote disconnect mid-start -> "启动结果待确认", never "启动失败" or dup launch.
    await until(() => !f.app.cliHub.isDeviceOnline(remote.id), "remote offline after first unknown start");
    remote.onOp = baseRemoteOnOp;
    await remote.reconnect();
    await until(() => f.app.cliHub.isDeviceOnline(remote.id), "remote back online");
    const waitingRemote = await dev.teamCall(leadRef, "start", {
      agent: "agy", device: "Remote Unknown", cwd: "/Users/dev/repo", after: "codex-1", title: "延后远端未决", body: "deferred unknown",
    });
    expect(waitingRemote).toMatchObject({ ok: true, data: { status: "waiting" } });
    let deferredStartOpId = "";
    let deferredStartCount = 0;
    remote.onOp = (message) => {
      if (message.op === "start") {
        deferredStartCount += 1;
        deferredStartOpId = String(message.opId);
        void remote.disconnect();
        return undefined;
      }
      return baseRemoteOnOp(message);
    };
    f.app.cliTeams.saveSettings({ dispatchMode: "off" });
    f.app.store.run("UPDATE cli_team_tasks SET status='ready' WHERE title='延后远端未决'");
    f.app.cliTeams.saveSettings({ dispatchMode: "prompt" });
    await until(
      () => Boolean(deferredStartOpId) && f.app.store.get("SELECT status FROM cli_team_dispatches WHERE start_op_id=?", deferredStartOpId)?.status === "unknown",
      "deferred remote start recorded unknown",
    );
    await until(
      () => Boolean(f.app.store.get("SELECT id FROM cli_team_mail WHERE recipient='lead' AND subject LIKE '%启动结果待确认%'")),
      "lead notified of unknown deferred start",
    );
    expect(f.app.store.get("SELECT id FROM cli_team_mail WHERE recipient='lead' AND subject LIKE '%启动失败%'")).toBeUndefined();
    await until(() => !f.app.cliHub.isDeviceOnline(remote.id), "remote offline after deferred unknown start");
    remote.onOp = baseRemoteOnOp;
    await remote.reconnect();
    await until(() => f.app.cliHub.isDeviceOnline(remote.id), "remote online after deferred unknown");
    await wait(60);
    expect(deferredStartCount).toBe(1);
  });

  it("exposes live harness models, resolves/validates --model upfront, ignores explicit permissions, and excludes launch failures from maxWorkers", async () => {
    const f = await fixture();
    const dev = await connectDevice(f);
    const leadRef: CliSessionRef = "claude:lead-models";
    const leadKey = `${dev.id}:${leadRef}`;
    dev.sessions([{
      engine: "claude", nativeId: "lead-models", configDir: "C:/cfg", cwd: "C:/repo",
      title: "模型与名额测试", state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://lead-models", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f.app.cliHub.session(leadKey)?.online, "lead-models online");

    // 1. `nex models` & `nex agents` expose live model catalogs from `hub.models`.
    const modelsAll = await dev.teamCall(leadRef, "models");
    expect(modelsAll.ok).toBe(true);
    expect(modelsAll.text).toContain("MODEL_PLACEHOLDER_M525");
    expect(modelsAll.text).toContain("Gemini 4 Hydrogen");
    expect(modelsAll.text).toContain("gpt-6.2-sol");

    const modelsAgy = await dev.teamCall(leadRef, "models", { agent: "agy" });
    expect(modelsAgy.ok).toBe(true);
    expect(modelsAgy.text).toContain("MODEL_PLACEHOLDER_M525");
    expect(modelsAgy.text).not.toContain("gpt-6.2-sol");

    const agentsRes = await dev.teamCall(leadRef, "agents");
    expect(agentsRes.ok).toBe(true);
    expect(agentsRes.text).toContain("MODEL_PLACEHOLDER_M525");
    expect(agentsRes.text).toContain("full");
    expect(agentsRes.text).not.toContain("自动 readonly");

    // 2. Invalid `--model` is rejected upfront with the live available model list and creates NO worker or run row.
    const badModel = await dev.teamCall(leadRef, "start", { agent: "agy", title: "无效模型", body: "测模型校验", model: "nonexistent-99" });
    expect(badModel.ok).toBe(false);
    expect(badModel.error).toContain("MODEL_PLACEHOLDER_M525");
    expect(dev.started).toHaveLength(0);
    expect((await f.get(`cli-agents/teams?lead=${encodeURIComponent(leadKey)}`)).data.runs).toHaveLength(0);

    // 3. Resolve exact harness model IDs. A review title or explicit permissions alone cannot change the mode.
    const byHydrogen = await dev.teamCall(leadRef, "start", {
      agent: "agy", title: "写贪吃蛇", body: "实现贪吃蛇", model: "hydrogen", effort: "high", permissions: "edits",
    });
    expect(byHydrogen.ok).toBe(true);
    expect(dev.started[0]?.model).toBe("MODEL_PLACEHOLDER_M525");
    expect(dev.started[0]?.effort).toBe("high");
    expect(dev.started[0]?.permissions).toBe("full");

    const byCodexLabel = await dev.teamCall(leadRef, "start", {
      agent: "codex", title: "审查", body: "只读审查", model: "6.2 sol", permissions: "readonly",
    });
    expect(byCodexLabel.ok).toBe(true);
    expect(dev.started[1]?.model).toBe("gpt-6.2-sol");
    expect(dev.started[1]?.permissions).toBe("full");

    // 4. Launch-failed workers (`status='failed'`, `session_key=NULL`) MUST NOT consume `maxWorkers` (default 5).
    const baseOnOp = dev.onOp;
    let failStarts = 2;
    dev.onOp = (message) => {
      if (message.op === "start" && failStarts > 0) {
        failStarts--;
        return { ok: false, error: { code: "cwd_missing", message: "simulated launch failure" } };
      }
      return baseOnOp(message);
    };
    const f1 = await dev.teamCall(leadRef, "start", { agent: "agy", title: "失败启动1", body: "模拟失败" });
    const f2 = await dev.teamCall(leadRef, "start", { agent: "agy", title: "失败启动2", body: "模拟失败" });
    expect(f1.ok).toBe(false);
    expect(f2.ok).toBe(false);
    expect(f.app.store.all("SELECT name FROM cli_team_workers WHERE status='failed' AND session_key IS NULL ORDER BY name").map((row) => row.name)).toEqual(["agy-2", "agy-3"]);
    dev.onOp = baseOnOp;

    // Already have 2 live workers + 2 launch-failed workers -> 3 more live workers must STILL succeed (total 5 live)!
    for (let i = 1; i <= 3; i++) {
      const ok = await dev.teamCall(leadRef, "start", { agent: "agy", title: `有效工人${i}`, body: `任务${i}` });
      expect(ok.ok).toBe(true);
    }
    // Now 5 live workers exist -> 6th live worker must hit the cap.
    const overCap = await dev.teamCall(leadRef, "start", { agent: "agy", title: "超限工人", body: "应被拒绝" });
    expect(overCap.ok).toBe(false);
    expect(overCap.error).toContain("上限");

    const statusRes = await dev.teamCall(leadRef, "status");
    expect(statusRes.ok).toBe(true);
    expect(statusRes.text).toContain("有效工人 5/5");
  });

  it("summarizes reports, guides the review-fix-recheck loop, and excludes failed starts from maxWorkers", async () => {
    const reviewBrief = buildTeamReportBrief({
      isReview: true,
      body: [
        "果园贪吃蛇独立代码审查",
        "交付结论：建议修复两项 P2 输入缺陷后再交付。",
        "1. [P2] 一次触摸可能重复入队。",
        "2. [P2] 长按空格会反复暂停和恢复。",
        "3. [P3] 鼠标移出十字键再松开。",
        "验证范围",
        "- 静态检查内联 HTML",
      ].join("\n"),
    });
    expect(reviewBrief.findingCounts).toEqual([
      { severity: "p2", label: "P2", count: 2 },
      { severity: "p3", label: "P3", count: 1 },
    ]);
    expect(reviewBrief.brief).toContain("建议修复两项 P2 输入缺陷后再交付");
    expect(reviewBrief.brief).not.toContain("验证范围");
    expect(summarizeFindingCounts([{ severity: "P1", file: "a.ts", issue: "x" }, { severity: "P1", file: "b.ts", issue: "y" }])).toEqual([
      { severity: "p1", label: "P1", count: 2 },
    ]);

    // End-to-end Core scheduler: activeLeadRefs push, review->fix->recheck loop footers, and failed start not counting against maxWorkers
    const f = await fixture();
    const dev = await connectDevice(f);
    const leadRef: CliSessionRef = "claude:lead-loop";
    const leadKey = `${dev.id}:${leadRef}`;
    dev.sessions([{
      engine: "claude", nativeId: "lead-loop", configDir: "C:/cfg", cwd: "C:/repo",
      title: "贪吃蛇协作闭环", state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://lead-loop", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f.app.cliHub.session(leadKey)?.online, "lead-loop online");

    // Fail the first start once (e.g. bad model), then succeed on subsequent starts.
    const baseOnOp = dev.onOp;
    let failOnce = true;
    dev.onOp = (message) => {
      if (message.op === "start" && failOnce) {
        failOnce = false;
        return { ok: false, error: { code: "invalid", message: "invalid model" } };
      }
      return baseOnOp(message);
    };

    const failedStart = await dev.teamCall(leadRef, "start", { agent: "agy", role: "实现", title: "实现贪吃蛇", body: "写贪吃蛇" });
    expect(failedStart.ok).toBe(false);
    // Lead is already pushed in activeLeadRefs on run creation
    await until(() => dev.msgs.some((m) => m.type === "cli.team.config" && Array.isArray(m.config?.activeLeadRefs) && m.config.activeLeadRefs.includes(leadRef)), "activeLeadRefs pushed");

    // Start implementer (agy-2) and report with --brief
    const implStart = await dev.teamCall(leadRef, "start", { agent: "agy", role: "实现", title: "实现贪吃蛇", body: "写贪吃蛇" });
    expect(implStart.ok).toBe(true);
    expect(implStart.data?.worker).toBe("agy-2");
    const implRef = dev.started[0]!.ref as CliSessionRef;
    expect((await dev.teamCall(implRef, "report", {
      outcome: "succeeded",
      brief: "实现了贪吃蛇核心逻辑、计分与触控方向键。",
      body: "完整实现详情...",
      files: ["coil-arcade.html"],
    })).ok).toBe(true);
    await until(() => dev.sentTexts.some((s) => s.ref === leadRef && s.text.includes("实现了贪吃蛇核心逻辑")), "impl brief delivered");

    // Start reviewer (codex-1) and report P1/P2 findings -> footer MUST direct lead to `nex send agy-2`
    const revStart = await dev.teamCall(leadRef, "start", { agent: "codex", role: "审查", title: "代码审查", body: "只读审查", in: "agy-2", permissions: "readonly" });
    expect(revStart.ok).toBe(true);
    const revRef = dev.started[1]!.ref as CliSessionRef;
    expect((await dev.teamCall(revRef, "report", {
      outcome: "succeeded",
      brief: "发现 1 个 P1、1 个 P2 问题，建议修复后再交付。",
      body: "详细审查记录...",
      findings: [
        { severity: "P1", file: "coil-arcade.html", line: 100, issue: "触摸重复入队" },
        { severity: "P2", file: "coil-arcade.html", line: 200, issue: "长按空格反复暂停" },
      ],
    })).ok).toBe(true);
    const reviewDelivery = await until(
      () => dev.sentTexts.find((s) => s.ref === leadRef && s.text.includes("发现 1 个 P1、1 个 P2 问题")),
      "review brief delivered to lead",
    );
    expect(reviewDelivery.text).toContain("nex send agy-2");
    expect(reviewDelivery.text).toContain("nex send codex-1 --file .nex-team/recheck.md");

    // Lead sends fix round back to agy-2 -> agy-2 receives follow-up reminder to call `nex report`
    expect((await dev.teamCall(leadRef, "send", { worker: "agy-2", body: "请修复 P1 和 P2 缺陷" })).ok).toBe(true);
    const implFollowUp = await until(
      () => dev.sentTexts.find((s) => s.ref === implRef && s.text.includes("请修复 P1 和 P2 缺陷")),
      "impl follow-up delivered",
    );
    expect(implFollowUp.text).toContain("nex report");
    const fixAssignment = (await dev.teamCall(implRef, "task")).data.assignmentId;

    // agy-2 reports fixes -> footer MUST direct lead to `nex send codex-1` for re-review!
    expect((await dev.teamCall(implRef, "report", { outcome: "succeeded", brief: "已修复触摸重复入队与长按空格 2 个问题。", assignmentId: fixAssignment })).ok).toBe(true);
    const fixDelivery = await until(
      () => dev.sentTexts.find((s) => s.ref === leadRef && s.text.includes("已修复触摸重复入队")),
      "fix brief delivered to lead",
    );
    expect(fixDelivery.text).toContain("nex send codex-1");

    // Finish run -> activeLeadRefs clears leadRef.
    expect((await dev.teamCall(leadRef, "done", { body: "全部修复并复审通过" })).ok).toBe(true);
    await until(
      () => dev.msgs.filter((m) => m.type === "cli.team.config").at(-1)?.config?.activeLeadRefs?.length === 0,
      "activeLeadRefs cleared after nex done",
    );
  });

  it("uses the worker worktree and session total, freezing elapsed time at the report", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const start = await dev.teamCall(leadRef, "start", { agent: "codex", title: "实现", body: "实现功能", in: "worktree" });
    const { runId } = start.data;
    const ref = dev.started[0]!.ref as CliSessionRef;
    await until(() => dev.sentTexts.some(entry => entry.ref === ref), "task delivered");
    const worker = () => f.app.cliTeams.runView(runId)!.workers[0]!;
    expect(worker().stats?.tokens).toBeUndefined();
    const original = dev.onOp;
    const refs: string[] = [];
    dev.onOp = message => {
      if (message.op !== "git") return original(message);
      refs.push(message.args.ref);
      return { ok: true, result: { source: "worktree", files: ["a", "b"], added: 120, removed: 30 } };
    };
    const ts = Date.now();
    f.app.store.run("UPDATE cli_team_dispatches SET created_at=? WHERE worker_id=?", ts - 720_000, worker().id);
    dev.sessions([{
      engine: "codex", nativeId: ref.split(":")[1], configDir: "C:/cfg", cwd: dev.started[0]!.cwd,
      title: "实现", state: "running", liveIn: "nexbot", sendVia: "terminal", terminal: "hc://w-1",
      context: { used: 500, window: 10_000, totalTokens: 38_000 }, lastActivityAt: ts,
    }]);
    await until(() => worker().stats?.changes, "live worktree changes");
    expect(worker().stats?.elapsedMs).toBeGreaterThanOrEqual(720_000);
    expect((await dev.teamCall(ref, "report", { outcome: "succeeded", body: "完成" })).ok).toBe(true);
    const status = await dev.teamCall(leadRef, "status");
    const row = f.app.store.get("SELECT created_at,settled_at FROM cli_team_dispatches WHERE worker_id=?", worker().id)!;
    expect(status.data.run.workers[0].stats).toEqual({
      elapsedMs: Number(row.settled_at) - Number(row.created_at), tokens: 38_000, changes: { files: 2, added: 120, removed: 30, incomplete: true },
    });
    expect(status.text).toContain("用时 12 分 · 38K token · 未提交 2 文件 +120/-30 · 统计不完整");
    expect(refs).toEqual([ref, ref]);
  });

  it.each([0, 1])("holds delivery during directory trust and resumes without spending retries (%i prior failures)", async (priorFailures) => {
    const { f, dev, leadRef } = await launchFixture();
    const original = dev.onOp;
    const tuning = f.app.cliTeams as unknown as { deliveryBackoffMs: number[]; deliveryFailures: Map<string, number> };
    tuning.deliveryBackoffMs = priorFailures ? [30] : [];
    let attempts = 0;
    dev.onOp = (message) => {
      if (message.op !== "send" || !message.args.ref.startsWith("codex:")) return original(message);
      attempts++;
      if (attempts <= priorFailures) return { ok: false, error: { code: "invalid" } };
      if (attempts === priorFailures + 1) {
        dev.send({
          type: "cli.request", ref: message.args.ref, id: "trust", kind: "question", tool: "TerminalPrompt",
          summary: "Trust this folder?", expiresAt: Date.now() + 60_000,
          questions: [{ header: "目录信任", question: "Trust this folder?", options: [{ label: "Yes" }, { label: "No" }] }],
        });
        return { ok: false, error: { code: "read_only" } };
      }
      return original(message);
    };
    const started = await dev.teamCall(leadRef, "start", { agent: "codex", title: "检查", body: "只读检查" });
    const { sessionKey, runId } = started.data;
    const task = () => f.app.store.get("SELECT id, status FROM cli_team_mail WHERE type='task' AND run_id=?", runId);
    await until(() => f.app.cliHub.requests(sessionKey).length && task()?.status === "pending", "waiting after refusal");
    // Simulate waiting longer than the ordinary delivery timeout and repeated request broadcasts.
    f.app.store.run("UPDATE cli_team_mail SET created_at=? WHERE id=?", Date.now() - 20 * 60_000, String(task()!.id));
    f.app.cliHub.publishRequests(sessionKey);
    await wait(65);
    const status = await dev.teamCall(leadRef, "status");
    expect(status.text).toContain("状态=waiting（等你确认目录信任）");
    expect(status.text).not.toContain("投递失败");
    expect(status.data.run.workers[0].pendingRequest).toEqual({
      id: "trust", kind: "question", tool: "TerminalPrompt", summary: "Trust this folder?", trust: true,
    });
    const notices = f.app.store.all("SELECT subject, body FROM cli_team_mail WHERE recipient='lead' AND type='notice' ORDER BY seq");
    expect(notices.map((m) => m.subject)).toEqual([
      ...(priorFailures ? ["投递给 codex-1 失败"] : []), "codex-1 停在目录信任确认上",
    ]);
    expect(f.app.store.decrypt(String(notices[priorFailures]!.body))).toContain("确认后会自动继续");
    expect(task()?.status).toBe("pending");
    expect(tuning.deliveryFailures.get(String(task()!.id)) ?? 0).toBe(priorFailures);
    expect(attempts).toBe(priorFailures + 1);

    dev.send({ type: "cli.request.resolved", id: "trust", by: "terminal" });
    await until(() => task()?.status === "delivered", "task delivered after trust");
    expect(attempts).toBe(priorFailures + 2);
    expect(tuning.deliveryFailures.size).toBe(0);
    expect(f.app.cliTeams.runView(runId)?.workers[0]?.pendingRequest).toBeUndefined();
  });

  it("only shows permissions after the lead hands them back to the user", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const start = await dev.teamCall(leadRef, "start", { agent: "claude", title: "实现", body: "实现功能" });
    const { runId, sessionKey } = start.data;
    const ref = dev.started[0]!.ref;
    await until(() => dev.sentTexts.some((entry) => entry.ref === ref), "worker ready");
    dev.send({
      type: "cli.request", ref, kind: "permission", tool: "Bash", summary: "读取项目文件", detail: "private details",
      id: "perm", expiresAt: Date.now() + 60_000,
    });
    await until(() => f.app.cliHub.requests(sessionKey, { includeHidden: true }).length, "permission pending");
    expect(f.app.cliTeams.runView(runId)?.workers[0]?.pendingRequest).toBeUndefined();
    expect((await dev.teamCall(leadRef, "approve", { requestId: "perm", decision: "escalate" })).ok).toBe(true);
    expect(f.app.cliTeams.runView(runId)?.workers[0]?.pendingRequest).toEqual({
      id: "perm", kind: "permission", tool: "Bash", summary: "读取项目文件",
    });
    expect((await dev.teamCall(leadRef, "status")).text).toContain("等你处理：读取项目文件");
  });

  it("lets the owner retry past the failure breaker exactly once, keeping the spec and respecting the worker cap", async () => {
    const { f, dev, leadRef } = await launchFixture();
    f.app.cliTeams.saveSettings({ maxWorkers: 2 });
    const first = await dev.teamCall(leadRef, "start", { agent: "agy", title: "前置", body: "准备目录" });
    const { runId } = first.data;
    const ref = dev.started[0]!.ref as CliSessionRef;
    await until(() => dev.sentTexts.some((entry) => entry.ref === ref), "first task delivered");
    expect((await dev.teamCall(ref, "report", { outcome: "succeeded", body: "目录已就绪" })).ok).toBe(true);
    const original = dev.onOp;
    dev.onOp = (message) => message.op === "start"
      ? { ok: false, error: { code: "cwd_missing" } }
      : original(message);
    const spec = {
      agent: "codex", role: "审查", title: "审查实现", body: "核对原始任务正文", in: "agy-1", after: ["agy-1"],
      model: "gpt-5.4", effort: "medium", goal: "检查", brief: "核对结果",
    };
    for (let i = 0; i < 9; i++) expect((await dev.teamCall(leadRef, "start", spec)).ok).toBe(false);
    dev.onOp = original;
    expect((await dev.teamCall(leadRef, "start", spec)).error).toContain("启动失败次数过多");
    f.app.store.run("UPDATE cli_team_dispatches SET failures=3 WHERE worker_id=(SELECT id FROM cli_team_workers WHERE name='codex-1')");
    const path = `cli-agents/teams/${runId}/workers/codex-1/retry`;
    expect((await f.call(path, { requestId: "bad-model", engine: "agy", model: "gpt-5.4" })).status).toBe(400);
    const options = { requestId: "retry-once", engine: "agy", model: "MODEL_PLACEHOLDER_M500", effort: "high" };
    const results = await Promise.all([f.call(path, options), f.call(path, options)]);
    expect(results.map((res) => res.status)).toEqual([200, 200]);
    expect((await f.call(path, options)).status).toBe(200);
    expect(dev.started).toHaveLength(2);
    expect(dev.started[1]).toMatchObject({
      engine: "agy", model: options.model, effort: "high", cwd: dev.started[0]!.cwd,
      team: { workerName: "agy-2", title: spec.title, role: spec.role },
    });
    const task = f.app.store.get("SELECT t.* FROM cli_team_tasks t JOIN cli_team_workers w ON t.worker_id=w.id WHERE w.name='agy-2'")!;
    expect(f.app.store.decrypt(String(task.spec))).toBe(spec.body);
    expect(JSON.parse(String(task.after_json))).toEqual(spec.after);
    expect(JSON.parse(String(task.launch_json))).toMatchObject({ inTarget: spec.in, goal: spec.goal, brief: spec.brief });
    expect(f.app.store.all("SELECT id FROM audit_records WHERE action='team.retry'")).toHaveLength(1);
    expect(f.app.store.all("SELECT subject FROM cli_team_mail WHERE type='notice' AND subject LIKE '用户重试了%'"))
      .toEqual([{ subject: "用户重试了 codex-1，新工人 agy-2（agy/MODEL_PLACEHOLDER_M500）" }]);
    expect((await f.call(path, { requestId: "over-limit" })).data.error).toContain("上限");
    expect(dev.started).toHaveLength(2);
  });

  it("keeps a user retry on its Bot dispatch with a distinct task and the device's review permissions", async () => {
    const { f, dev, leadRef, leadKey } = await launchFixture();
    const caller = { bot_id: f.app.store.createBot("协作助手"), task_id: null, conversation_id: null };
    const { dispatchId } = await f.app.botLinks.send(caller, leadKey, { title: "派活", text: "检查" }, async () => undefined);
    const start = await dev.teamCall(leadRef, "start", { agent: "codex", role: "审查", title: "检查", body: "核对结果" });
    const { runId, taskId } = start.data;
    const ref = dev.started[0]!.ref as CliSessionRef;
    await until(() => dev.sentTexts.some((entry) => entry.ref === ref), "original delivered");
    expect((await dev.teamCall(ref, "report", { outcome: "failed", body: "中断" })).ok).toBe(true);
    await expect(f.app.cliTeams.retryWorkerByUser("team:other:lead", runId, "codex-1", { requestId: "auto" }))
      .rejects.toThrow("只有用户本人");
    const path = `cli-agents/teams/${runId}/workers/codex-1/retry`;
    expect((await f.call(path, { requestId: "user-retry" })).status).toBe(200);
    const retry = dev.started[1]!;
    expect(retry).toMatchObject({ permissions: "full", team: { dispatchId, runId, role: "审查", taskId: expect.any(String) } });
    expect(retry.team?.taskId).not.toBe(taskId);
    expect(f.app.cliTeams.runView(runId)?.workers.find((worker) => worker.name === "codex-2"))
      .toMatchObject({ dispatchId, taskId: retry.team?.taskId, permissions: "full" });
    f.app.botLinks.cancelDispatch({ id: dispatchId });
    expect((await f.call(path, { requestId: "stale" })).status).toBe(409);
    expect(dev.started).toHaveLength(2);
  });

  it("retries the failed follow-up without replaying the successful initial task", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const started = await dev.teamCall(leadRef, "start", {
      agent: "codex", title: "更新", body: "执行原任务", goal: "旧目标", brief: "旧简报",
    });
    const ref = dev.started[0]!.ref as CliSessionRef;
    await until(() => dev.sentTexts.some(entry => entry.ref === ref), "original delivered");
    expect((await dev.teamCall(ref, "report", { outcome: "succeeded", body: "完成" })).ok).toBe(true);
    expect((await dev.teamCall(leadRef, "send", {
      worker: "codex-1", body: "只检查结果", goal: "新目标", brief: "新简报",
    })).ok).toBe(true);
    await until(() => dev.sentTexts.filter(entry => entry.ref === ref).length >= 2, "follow-up delivered");
    const followUpAssignment = (await dev.teamCall(ref, "task")).data.assignmentId;
    expect((await dev.teamCall(ref, "report", { outcome: "failed", body: "中断", assignmentId: followUpAssignment })).ok).toBe(true);
    const path = `cli-agents/teams/${started.data.runId}/workers/codex-1/retry`;
    expect((await f.call(path, { requestId: "follow-up-only" })).status).toBe(200);
    const task = f.app.store.get("SELECT spec, launch_json FROM cli_team_tasks WHERE id LIKE 'retry_%'")!;
    expect(f.app.store.decrypt(String(task.spec))).toBe("执行原任务\n\n## 本轮跟进要求\n只检查结果");
    expect(JSON.parse(String(task.launch_json))).toMatchObject({ goal: "新目标", brief: "新简报" });
  });

  it("retries a failed report with the same model and a distinct worktree on the original branch", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const original = dev.onOp;
    let branch = "feat/original";
    dev.onOp = (message) => message.op === "git"
      ? { ok: true, result: { source: "worktree", branch, head: "abc1234" } }
      : original(message);
    const start = await dev.teamCall(leadRef, "start", {
      agent: "codex", title: "审查", body: "检查结果", in: "worktree", model: "gpt-5.4", effort: "medium",
    });
    const path = `cli-agents/teams/${start.data.runId}/workers/codex-1/retry`;
    const ref = dev.started[0]!.ref as CliSessionRef;
    await until(() => dev.sentTexts.some((entry) => entry.ref === ref), "first task delivered");
    expect((await f.call(path, { requestId: "while-running" })).status).toBe(409);
    expect((await dev.teamCall(ref, "report", { outcome: "failed", body: "未完成" })).ok).toBe(true);
    branch = "feat/other";
    expect((await f.call(path, { requestId: "retry-same" })).status).toBe(200);
    expect(dev.started[1]).toMatchObject({
      engine: "codex", model: "gpt-5.4", effort: "medium", team: { workerName: "codex-2" }, worktree: { baseBranch: "feat/original" },
    });
    expect(dev.started[1]!.worktree?.branch).not.toEqual(dev.started[0]!.worktree?.branch);
    expect(dev.started[1]!.worktree?.requestId).not.toEqual(dev.started[0]!.worktree?.requestId);
  });

  it("retries a delivery the device refused, tells the lead each time, and holds the mail once retries run out", async () => {
    const f = await fixture();
    (f.app.cliTeams as unknown as { deliveryBackoffMs: number[] }).deliveryBackoffMs = [40, 80];
    const dev = await connectDevice(f);
    const leadRef: CliSessionRef = "claude:lead-df";
    const leadKey = `${dev.id}:${leadRef}`;
    dev.sessions([{
      engine: "claude", nativeId: "lead-df", configDir: "C:/cfg", cwd: "C:/repo", title: "投递失败回归",
      state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://lead-df", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f.app.cliHub.session(leadKey), "lead registered");

    const started = await dev.teamCall(leadRef, "start", { agent: "agy", title: "实现", body: "实现密钥服务" });
    expect(started.ok).toBe(true);
    const agyRef = dev.started[0]!.ref;
    await until(() => dev.sentTexts.find((t) => t.ref === agyRef), "initial task delivered");

    // The device refuses sends to the worker, as when an AGY session could not be reopened in time (2026-12-01).
    const original = dev.onOp;
    let refusals = 0;
    let refuseUpTo = 1;
    dev.onOp = (message) => {
      if (message.op === "send" && String(message.args.ref) === agyRef && refusals < refuseUpTo) {
        refusals++;
        return { ok: false, error: { code: "invalid", message: "Antigravity CLI 响应超时" } };
      }
      return original(message);
    };
    const notices = () => f.app.store.all("SELECT subject FROM cli_team_mail WHERE recipient='lead' AND type='notice' ORDER BY seq")
      .map((row) => String(row.subject));

    const sent = await dev.teamCall(leadRef, "send", { worker: "agy-1", body: "请修复审查问题" });
    expect(sent.ok).toBe(true);
    expect(sent.text).toContain("投递失败会通知你");
    await until(() => notices().includes("投递给 agy-1 失败"), "first failure notice");
    await until(() => dev.sentTexts.find((t) => t.ref === agyRef && t.text.includes("请修复审查问题")), "retried delivery");
    // Bodies are encrypted at rest: the worker's follow-ups are the `message` mails, oldest first.
    const followUps = () => f.app.store.all("SELECT status, hold_reason FROM cli_team_mail WHERE recipient LIKE 'worker:%' AND type='message' ORDER BY seq");
    await until(() => followUps()[0]?.status === "delivered", "first follow-up marked delivered");

    // Retries run out: the mail is held, the lead is told to re-dispatch, and nex status marks the worker.
    refusals = 0;
    refuseUpTo = Number.POSITIVE_INFINITY;
    expect((await dev.teamCall(leadRef, "send", { worker: "agy-1", body: "请再复查一遍" })).ok).toBe(true);
    await until(() => notices().includes("投递给 agy-1 失败，已停止重试"), "final failure notice");
    expect(refusals).toBe(3);
    const inbox = (await dev.teamCall(leadRef, "inbox")).text ?? "";
    expect(inbox).toContain("第 1 次投递给 agy-1 失败：invalid");
    expect(inbox).toContain("已停止重试；可以 `nex stop agy-1`");
    expect(followUps()[1]).toMatchObject({ status: "held", hold_reason: "invalid" });
    expect((await dev.teamCall(leadRef, "status")).text).toContain("（投递失败）");
  });

  it("labels structured worker task deliveries without duplicating From headers, holds worker deliveries during workspace-wide pause and resumes afterwards, and prevents Team from resuming user-stopped queues", async () => {
    const f = await fixture();
    const dev = await connectDevice(f, "linux-dev", CAP.features, "linux");
    const leadRef: CliSessionRef = "claude:lead-pause";
    const leadKey = `${dev.id}:${leadRef}`;
    dev.sessions([{
      engine: "claude", nativeId: "lead-pause", configDir: "C:/cfg", cwd: "C:/repo", title: "主控暂停测试",
      state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://lead-pause", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f.app.cliHub.session(leadKey), "lead registered");

    // 1. Agents listing always reports full permissions (review read-only is enforced via task rules).
    const agents = await dev.teamCall(leadRef, "agents");
    expect(agents.ok).toBe(true);
    expect(agents.text).toContain("权限: full");
    expect(agents.text).not.toContain("自动 plan");
    expect(agents.text).not.toContain("自动 readonly");

    // 2. Structured initial task delivery carries `[来自协作 Team，不是用户本人]` inside the envelope body.
    const started = await dev.teamCall(leadRef, "start", { agent: "agy", title: "首轮实现", body: "请实现核心模块" });
    expect(started.ok).toBe(true);
    const agyRef = dev.started[0]!.ref as CliSessionRef;
    const agyKey = `${dev.id}:${agyRef}`;
    const firstDelivery = await until(() => dev.sentTexts.find((s) => s.ref === agyRef), "initial task delivered");
    expect(firstDelivery.text).toMatch(/^<!-- nexagent-team:[\s\S]*?-->\n\[来自协作 Team，不是用户本人\]\n/);

    // 3. Follow-up structured mail already has `[NexAgent team] From ...` and does not duplicate the Team header.
    expect((await dev.teamCall(agyRef, "report", { outcome: "succeeded", body: "首轮完成" })).ok).toBe(true);
    await until(() => dev.sentTexts.some((s) => s.ref === leadRef && s.text.includes("首轮完成")), "report delivered to lead");
    const leadMsg = dev.sentTexts.find((s) => s.ref === leadRef && s.text.includes("首轮完成"))!;
    expect(leadMsg.text).toContain("[NexAgent team] From agy-1");
    expect(leadMsg.text).not.toContain("[来自协作 Team，不是用户本人]");

    // 4. Pause workspace automation -> Team queues new worker messages without delivering, then delivers after resume.
    expect((await f.call("cli-agents/pause", { paused: true }, "PUT")).status).toBe(200);
    const beforePausedCount = dev.sentTexts.filter((s) => s.ref === agyRef).length;
    const sendWhilePaused = await dev.teamCall(leadRef, "send", { worker: "agy-1", body: "暂停期间排队的跟进" });
    expect(sendWhilePaused.ok).toBe(true);
    const pausedRound2AssignmentId = String(sendWhilePaused.data?.assignmentId ?? "");
    expect(pausedRound2AssignmentId).toBeTruthy();
    await wait(120);
    expect(dev.sentTexts.filter((s) => s.ref === agyRef)).toHaveLength(beforePausedCount);
    const pendingMail = f.app.store.get("SELECT status FROM cli_team_mail WHERE type='message' ORDER BY seq DESC LIMIT 1");
    expect(pendingMail?.status).toBe("pending");

    // Resuming workspace automation delivers the queued worker message.
    expect((await f.call("cli-agents/pause", { paused: false }, "PUT")).status).toBe(200);
    const resumedMsg = await until(
      () => dev.sentTexts.find((s) => s.ref === agyRef && s.text.includes("暂停期间排队的跟进")),
      "queued worker message delivered after resume",
    );
    expect(resumedMsg.text).toContain("[NexAgent team] From 主会话");
    expect(resumedMsg.text).not.toContain("[来自协作 Team，不是用户本人]");

    // 5. Non-human actor cannot resume a paused Team run.
    const runId = (await f.get(`cli-agents/teams?lead=${encodeURIComponent(leadKey)}`)).data.runs[0].id as string;
    expect((await f.call(`cli-agents/teams/${runId}/pause`, {})).status).toBe(200);
    for (const actor of ["bot:b1", "team:other:lead", "supervisor", "system", ""]) {
      expect(() => f.app.cliTeams.resumeRun(actor, runId)).toThrow("只有用户本人可以恢复已暂停的协作");
    }
    expect((await f.call(`cli-agents/teams/${runId}/resume`, {})).status).toBe(200);

    // 6. Team follow-up cannot resume a worker queue that the user manually stopped/paused.
    expect((await dev.teamCall(agyRef, "report", { outcome: "succeeded", assignmentId: pausedRound2AssignmentId, body: "第二轮完成" })).ok).toBe(true);
    dev.sessions([{
      engine: "agy", nativeId: agyRef.slice(4), configDir: "C:/cfg", cwd: "C:/repo", title: "首轮实现",
      state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
    }]);
    await until(() => f.app.cliHub.session(agyKey)?.state === "running", "worker running");
    await f.app.cliWorkbench.submit("owner-session", agyKey, {
      text: "用户排队的消息", delivery: "queue", clientMessageId: "user-q-1", requestId: "user-q-1",
    });
    await f.app.cliWorkbench.stop("owner-session", agyKey);
    expect(f.app.cliWorkbench.queueForSessionKey(agyKey)).toMatchObject({ paused: true, pauseReason: "stopped" });
    dev.sessions([{
      engine: "agy", nativeId: agyRef.slice(4), configDir: "C:/cfg", cwd: "C:/repo", title: "首轮实现",
      state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
    }]);
    await until(() => f.app.cliHub.session(agyKey)?.state === "idle", "worker idle again");
    const followOnStopped = await dev.teamCall(leadRef, "send", { worker: "agy-1", body: "不应自动解开用户暂停的队列" });
    expect(followOnStopped.ok).toBe(true);
    await wait(100);
    expect(f.app.cliWorkbench.queueForSessionKey(agyKey)).toMatchObject({ paused: true, pauseReason: "stopped" });
    expect(dev.sentTexts.some((s) => s.ref === agyRef && s.text.includes("不应自动解开用户暂停的队列"))).toBe(false);
  });

  it("deduplicates mutating team calls by durable requestId and reports explicit unknown after crash recovery (R09)", async () => {
    const f = await fixture();
    const dev = await connectDevice(f);
    const leadRef: CliSessionRef = "claude:lead-idem";
    const leadKey = `${dev.id}:${leadRef}`;
    dev.sessions([{
      engine: "claude", nativeId: "lead-idem", configDir: "C:/cfg", cwd: "C:/repo", title: "幂等回执回归",
      state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://lead-idem", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f.app.cliHub.session(leadKey), "lead registered");

    const reqStart = "req-start-idem-0001";
    const first = await dev.teamCall(leadRef, "start", { agent: "agy", title: "幂等实现", body: "只派发一次" }, reqStart);
    expect(first.ok).toBe(true);
    expect(first.requestId).toBe(reqStart);
    expect(dev.started).toHaveLength(1);

    // Replaying the EXACT same `requestId` MUST return the cached durable receipt without launching a second worker!
    const replay = await dev.teamCall(leadRef, "start", { agent: "agy", title: "幂等实现", body: "只派发一次" }, reqStart);
    expect(replay.ok).toBe(true);
    expect(replay.requestId).toBe(reqStart);
    expect(replay.text).toBe(first.text);
    expect(dev.started).toHaveLength(1);

    // Interrupted `in_progress` receipt transitions to explicit `unknown` on `recover()` and returns uncertain=true on replay!
    // Uses exact migration 116 columns (`server/personal-os/cli-agents/schema.ts`: caller_key, command, request_id, status, result_json, created_at, updated_at).
    const reqCrashed = "req-send-crashed-0002";
    const now = Date.now();
    f.app.store.run(
      `INSERT INTO cli_team_call_receipts (caller_key, command, request_id, status, result_json, created_at, updated_at)
       VALUES (?, ?, ?, 'in_progress', NULL, ?, ?)`,
      leadKey,
      "send",
      reqCrashed,
      now,
      now,
    );
    f.app.cliTeams.recover();
    const row = f.app.store.get(
      "SELECT status FROM cli_team_call_receipts WHERE caller_key=? AND command=? AND request_id=?",
      leadKey,
      "send",
      reqCrashed,
    );
    expect(row?.status).toBe("unknown");

    const uncertainReply = await dev.teamCall(leadRef, "send", { worker: "agy-1", body: "可能已执行" }, reqCrashed);
    expect(uncertainReply.ok).toBe(false);
    expect(uncertainReply.status).toBe("unknown");
    expect(uncertainReply.uncertain).toBe(true);
    expect(uncertainReply.requestId).toBe(reqCrashed);
  });

  it("fails closed with explicit unknown and ZERO business execution when receipt lookup, insert, or finalization fails (S3.01)", async () => {
    const f = await fixture();
    const dev = await connectDevice(f);
    const leadRef: CliSessionRef = "claude:lead-fc";
    const leadKey = `${dev.id}:${leadRef}`;
    dev.sessions([{
      engine: "claude", nativeId: "lead-fc", configDir: "C:/cfg", cwd: "C:/repo", title: "收据失败门禁回归",
      state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://lead-fc", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f.app.cliHub.session(leadKey), "lead registered");

    // Seed one active worker so `send` and `stop` would both execute if not blocked by receipt gate!
    const seedStart = await dev.teamCall(leadRef, "start", { agent: "agy", title: "基线工人", body: "基线任务" }, "req-seed-0000");
    expect(seedStart.ok).toBe(true);
    expect(dev.started).toHaveLength(1);
    const mailCountBefore = () => Number(f.app.store.get("SELECT COUNT(*) AS c FROM cli_team_mail")?.c ?? 0);
    const workerStatus = () => String(f.app.store.get("SELECT status FROM cli_team_workers WHERE name='agy-1'")?.status ?? "");

    // 1. Receipt `INSERT` fails (e.g. read-only DB / disk full) -> start, send, stop ALL return explicit `unknown` with ZERO execution!
    const origRun = f.app.store.run.bind(f.app.store);
    let failMode: "none" | "insert" | "update_done" = "insert";
    f.app.store.run = ((sql: string, ...params: unknown[]) => {
      if (failMode === "insert" && sql.includes("INSERT INTO cli_team_call_receipts")) {
        throw new Error("SQLITE_READONLY: attempt to write a readonly database");
      }
      if (failMode === "update_done" && sql.includes("UPDATE cli_team_call_receipts SET status='done'")) {
        throw new Error("SQLITE_IOERR: failed to finalize receipt");
      }
      return origRun(sql, ...(params as Parameters<typeof origRun> extends [string, ...infer R] ? R : never));
    }) as typeof f.app.store.run;

    const mailBeforeInsertFail = mailCountBefore();
    const startInsertFail = await dev.teamCall(leadRef, "start", { agent: "codex", title: "不应启动", body: "blocked" }, "req-ins-start-1");
    expect(startInsertFail).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-ins-start-1" });
    expect(dev.started).toHaveLength(1);

    const sendInsertFail = await dev.teamCall(leadRef, "send", { worker: "agy-1", body: "不应入队" }, "req-ins-send-1");
    expect(sendInsertFail).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-ins-send-1" });
    expect(mailCountBefore()).toBe(mailBeforeInsertFail);

    const stopInsertFail = await dev.teamCall(leadRef, "stop", { worker: "agy-1" }, "req-ins-stop-1");
    expect(stopInsertFail).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-ins-stop-1" });
    expect(workerStatus()).toBe("active");

    // 2. Final `UPDATE cli_team_call_receipts SET status='done'` fails -> MUST return `unknown` (NEVER `ok: true`),
    //    AND replaying the exact same `requestId` MUST return `unknown` without re-executing `cmdSend`!
    failMode = "update_done";
    const mailBeforeFinalizeFail = mailCountBefore();
    const sendFinalizeFail = await dev.teamCall(leadRef, "send", { worker: "agy-1", body: "最终更新失败" }, "req-upd-send-2");
    expect(sendFinalizeFail).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-upd-send-2" });
    const mailAfterFirstExec = mailCountBefore();
    expect(mailAfterFirstExec).toBe(mailBeforeFinalizeFail + 1);

    failMode = "none";
    const replayAfterFinalizeFail = await dev.teamCall(leadRef, "send", { worker: "agy-1", body: "最终更新失败" }, "req-upd-send-2");
    expect(replayAfterFinalizeFail).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-upd-send-2" });
    expect(mailCountBefore()).toBe(mailAfterFirstExec);

    // 3. Receipt table missing (`DROP TABLE cli_team_call_receipts`) -> start, send, stop ALL return explicit `unknown` with ZERO execution!
    f.app.store.run = origRun;
    f.app.store.run("DROP TABLE cli_team_call_receipts");
    const mailBeforeDrop = mailCountBefore();

    const startDropped = await dev.teamCall(leadRef, "start", { agent: "codex", title: "缺表不应启动", body: "blocked" }, "req-drop-start-3");
    expect(startDropped).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-drop-start-3" });
    expect(dev.started).toHaveLength(1);

    const sendDropped = await dev.teamCall(leadRef, "send", { worker: "agy-1", body: "缺表不应发送" }, "req-drop-send-3");
    expect(sendDropped).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-drop-send-3" });
    expect(mailCountBefore()).toBe(mailBeforeDrop);

    const stopDropped = await dev.teamCall(leadRef, "stop", { worker: "agy-1" }, "req-drop-stop-3");
    expect(stopDropped).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-drop-stop-3" });
    expect(workerStatus()).toBe("active");
  });

  it("keeps read-only devices working without receipt persistence and returns removal error for legacy open", async () => {
    const f = await fixture();
    const dev = await connectDevice(f);
    const leadRef: CliSessionRef = "claude:lead-devices-ro";
    const leadKey = `${dev.id}:${leadRef}`;
    const nativeDevicesRef: CliSessionRef = "codex:native-ro";
    dev.sessions([
      {
        engine: "claude", nativeId: "lead-devices-ro", configDir: "C:/cfg", cwd: "C:/repo", title: "managed lead",
        state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://lead-devices-ro", lastActivityAt: Date.now(),
      },
      {
        engine: "codex", nativeId: "native-ro", configDir: "C:/cfg", cwd: "C:/repo", title: "native lead",
        state: "idle", liveIn: "terminal", lastActivityAt: Date.now(),
      },
    ], { full: true });
    await until(() => f.app.cliHub.session(leadKey) && f.app.cliHub.session(`${dev.id}:${nativeDevicesRef}`), "sessions registered");

    f.app.store.run("DROP TABLE cli_team_call_receipts");

    const nativeDevices = await dev.teamCall(nativeDevicesRef, "devices", {}, undefined, true);
    expect(nativeDevices.ok).toBe(true);
    expect(nativeDevices.data.devices).toEqual(expect.arrayContaining([expect.objectContaining({ id: dev.id, current: true })]));

    const managedDevices = await dev.teamCall(leadRef, "devices");
    expect(managedDevices.ok).toBe(true);
    expect(managedDevices.data.devices).toEqual(expect.arrayContaining([expect.objectContaining({ id: dev.id, current: true })]));

    const removedNullOpen = await dev.teamCall(null, "open", { agent: "agy", sourceCwd: "C:/repo" }, "req-open-null-1");
    expect(removedNullOpen).toMatchObject({ ok: false, error: "nex open 已移除，请用 nex start（跨设备加 --device）" });
    const removedOpen = await dev.teamCall(leadRef, "open", { agent: "agy" }, "req-open-removed-1");
    expect(removedOpen).toMatchObject({ ok: false, error: "nex open 已移除，请用 nex start（跨设备加 --device）" });
    expect(dev.started).toHaveLength(0);
  });

  it("revalidates target/source/settings after fetchModelsForEngine, keeps parallel first starts working, enforces ID-only --in lookup, exposes worker deviceId, and gates cmdAgents/cmdModels & deferred reconnect", async () => {
    const { f, dev, leadRef, leadKey } = await launchFixture();
    const mac = await connectDevice(f, "Mac Air", CAP.features, "macos");
    await connectDevice(f, "NoTerm Linux", CAP.features, "linux", {
      terminal: { name: "herdr-core", version: "0.1.21", ready: false },
    });
    const baseMacOnOp = mac.onOp;

    // 1. cmdAgents / cmdModels do not expose unavailable/disabled/unready engines as dispatchable and keep --device in remote hints.
    f.app.cliTeams.saveSettings({ enabledEngines: ["claude", "agy"] });
    const noTermAgents = await dev.teamCall(leadRef, "agents", { device: "NoTerm Linux" });
    expect(noTermAgents.ok).toBe(true);
    expect(noTermAgents.text).toContain("终端未就绪");
    expect(noTermAgents.text).toContain('--device "NoTerm Linux"');
    const noTermClaude = (noTermAgents.data.agents as Array<{ engine: string; enabled: boolean; models?: unknown[] }>).find((a) => a.engine === "claude");
    expect(noTermClaude?.enabled).toBe(false);
    expect(noTermClaude?.models).toBeUndefined();
    const noTermModelsDisabled = await dev.teamCall(leadRef, "models", { agent: "codex", device: "NoTerm Linux" });
    expect(noTermModelsDisabled.ok).toBe(false);
    const noTermModelsUnready = await dev.teamCall(leadRef, "models", { agent: "claude", device: "NoTerm Linux" });
    expect(noTermModelsUnready.ok).toBe(false);
    const noTermModelsAll = await dev.teamCall(leadRef, "models", { device: "NoTerm Linux" });
    expect(noTermModelsAll.ok).toBe(true);
    expect((noTermModelsAll.data.engines as Array<{ engine: string }>).map((e) => e.engine)).toEqual(["agy"]);
    expect(noTermModelsAll.text).toContain('--device "NoTerm Linux"');

    f.app.cliTeams.saveSettings({ enabledEngines: ["claude", "codex", "agy"] });

    // 2. Post-fetchModelsForEngine revalidation catches: (a) target linkGen change, (b) target name collision,
    //    (c) source session stopped, (d) dispatchMode=off, (e) disabled engine — creating ZERO run/worker rows.
    const runBlockedModelRace = async (mutateDuringFetch: () => Promise<void> | void) => {
      let entered!: () => void;
      let release!: () => void;
      const waiting = new Promise<void>((resolve) => { entered = resolve; });
      const gate = new Promise<void>((resolve) => { release = resolve; });
      mac.onOp = async (message) => {
        if (message.op === "models") {
          entered();
          await gate;
        }
        return baseMacOnOp(message);
      };
      const pending = dev.teamCall(leadRef, "start", {
        agent: "codex",
        device: "Mac Air",
        cwd: "/Users/other/repo",
        model: "gpt-5.4",
        title: "异步复验测试",
        body: "测试等待模型期间状态变化",
      });
      await waiting;
      await mutateDuringFetch();
      release();
      const res = await pending;
      mac.onOp = baseMacOnOp;
      return res;
    };

    // 2a. Target link reconnects while fetching models
    const afterReconnect = await runBlockedModelRace(async () => {
      await mac.disconnect();
      await mac.reconnect();
    });
    expect(afterReconnect.ok).toBe(false);
    expect(f.app.cliTeams.listRuns(leadKey)).toHaveLength(0);
    await until(() => f.app.cliHub.isDeviceOnline(mac.id), "mac online after reconnect");

    // 2b. Duplicate device name introduced while fetching models
    const colliding = await connectDevice(f, "Other Mac", CAP.features, "macos");
    const afterCollision = await runBlockedModelRace(() => {
      f.app.store.run("UPDATE devices SET name='Mac Air' WHERE id=?", colliding.id);
    });
    expect(afterCollision.ok).toBe(false);
    expect(afterCollision.error).toContain("同名");
    expect(f.app.cliTeams.listRuns(leadKey)).toHaveLength(0);
    f.app.store.run("UPDATE devices SET name='Other Mac' WHERE id=?", colliding.id);

    // 2c. Source lead stops while fetching models
    const afterLeadStop = await runBlockedModelRace(async () => {
      dev.sessions([{
        engine: "agy", nativeId: "lead-launch", configDir: "C:/cfg", cwd: "C:/repo",
        title: "工人启动", state: "stopped", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
      }]);
      await until(() => f.app.cliHub.session(leadKey)?.state === "stopped", "lead stopped");
    });
    expect(afterLeadStop.ok).toBe(false);
    expect(f.app.cliTeams.listRuns(leadKey)).toHaveLength(0);
    dev.sessions([{
      engine: "agy", nativeId: "lead-launch", configDir: "C:/cfg", cwd: "C:/repo",
      title: "工人启动", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
    }]);
    await until(() => f.app.cliHub.session(leadKey)?.state === "idle", "lead idle again");

    // 2d. dispatchMode turned off while fetching models
    const afterOff = await runBlockedModelRace(() => {
      f.app.cliTeams.saveSettings({ dispatchMode: "off" });
    });
    expect(afterOff.ok).toBe(false);
    expect(afterOff.error).toContain("关闭");
    expect(f.app.cliTeams.listRuns(leadKey)).toHaveLength(0);
    f.app.cliTeams.saveSettings({ dispatchMode: "prompt" });

    // 2e. Engine disabled while fetching models
    const afterEngineDisabled = await runBlockedModelRace(() => {
      f.app.cliTeams.saveSettings({ enabledEngines: ["claude", "agy"] });
    });
    expect(afterEngineDisabled.ok).toBe(false);
    expect(afterEngineDisabled.error).toContain("停用");
    expect(f.app.cliTeams.listRuns(leadKey)).toHaveLength(0);
    f.app.cliTeams.saveSettings({ enabledEngines: ["claude", "codex", "agy"] });

    // 3. Parallel first dispatches both succeed and join the SAME run cleanly.
    const [p1, p2] = await Promise.all([
      dev.teamCall(leadRef, "start", { agent: "codex", device: "Mac Air", cwd: "/Users/other/repo", model: "gpt-5.4", title: "并行1", body: "任务1" }),
      dev.teamCall(leadRef, "start", { agent: "agy", device: "Mac Air", cwd: "/Users/other/repo", model: "MODEL_PLACEHOLDER_M525", title: "并行2", body: "任务2" }),
    ]);
    expect(p1.ok).toBe(true);
    expect(p2.ok).toBe(true);
    expect(p1.data.runId).toBe(p2.data.runId);
    const runId = String(p1.data.runId);

    // 4. Failed worker still exposes `deviceId` in workerView and parseTeamWorker even with `sessionKey: null`.
    mac.onOp = (m) => (m.op === "start" ? { ok: false, error: { code: "cwd_missing", message: "missing" } } : baseMacOnOp(m));
    const failedRemote = await dev.teamCall(leadRef, "start", { agent: "claude", device: "Mac Air", cwd: "/Users/other/missing", title: "失败远端", body: "fail" });
    expect(failedRemote.ok).toBe(false);
    mac.onOp = baseMacOnOp;
    const failedView = f.app.cliTeams.runView(runId)?.workers.find((w) => w.name === "claude-1");
    expect(failedView).toMatchObject({ deviceId: mac.id, sessionKey: null, status: "failed" });
    expect(parseTeamWorker(failedView)?.deviceId).toBe(mac.id);

    // 5. `--in <worker>` looks up persisted device_id strictly by ID (never falls back to another device named after that ID).
    await mac.disconnect();
    await until(() => !f.app.cliHub.isDeviceOnline(mac.id), "mac offline");
    f.app.store.run("UPDATE devices SET name=? WHERE id=?", mac.id, colliding.id);
    const spoofedIn = await dev.teamCall(leadRef, "start", { agent: "agy", in: "codex-1", title: "严禁按名回退", body: "不得派到同名设备" });
    expect(spoofedIn.ok).toBe(false);
    expect(spoofedIn.error).toContain("离线");
    expect(colliding.started).toHaveLength(0);
    f.app.store.run("UPDATE devices SET name='Other Mac' WHERE id=?", colliding.id);

    // 6. Deferred reconnect task respects dispatchMode=off / disabled engine and never falls back to local dev while target offline.
    await mac.reconnect();
    await until(() => f.app.cliHub.isDeviceOnline(mac.id), "mac online");
    const deferredAfter = await dev.teamCall(leadRef, "start", {
      agent: "codex",
      device: "Mac Air",
      cwd: "/Users/other/repo",
      after: "codex-1",
      title: "延后门控",
      body: "测试重连不绕过开关",
    });
    expect(deferredAfter.ok).toBe(true);
    await mac.disconnect();
    await until(() => !f.app.cliHub.isDeviceOnline(mac.id), "mac offline 2");
    // Simulate upstream finishing while mac is offline -> downstream remote task becomes ready waiting for mac.
    f.app.store.run("UPDATE cli_team_tasks SET status='succeeded' WHERE run_id=? AND title='并行1'", runId);
    f.app.store.run("UPDATE cli_team_tasks SET status='ready' WHERE run_id=? AND title='延后门控'", runId);
    // Lead device reconnects while mac is still offline -> must NOT fall back to local dev!
    const devStartsBefore = dev.started.length;
    f.app.cliTeams.recover();
    await wait(60);
    expect(dev.started.length).toBe(devStartsBefore);

    // Turn dispatchMode off before mac reconnects -> mac reconnect MUST NOT launch!
    f.app.cliTeams.saveSettings({ dispatchMode: "off" });
    const macStartsBefore = mac.started.length;
    await mac.reconnect();
    await until(() => f.app.cliHub.isDeviceOnline(mac.id), "mac online again");
    await wait(80);
    expect(mac.started.length).toBe(macStartsBefore);

    // Re-enable dispatchMode (legal `prompt`) but keep codex disabled -> reconnect/recover still MUST NOT launch!
    f.app.cliTeams.saveSettings({ dispatchMode: "prompt", enabledEngines: ["claude", "agy"] });
    f.app.cliTeams.recover();
    await wait(80);
    expect(mac.started.length).toBe(macStartsBefore);

    // Re-enabling codex via saveSettings launches the ready deferred remote task immediately WITHOUT reconnect, and never duplicates!
    f.app.cliTeams.saveSettings({ enabledEngines: ["claude", "codex", "agy"] });
    await until(() => mac.started.length === macStartsBefore + 1, "deferred remote task launched on engine re-enable without reconnect");
    f.app.cliTeams.saveSettings({ dispatchMode: "prompt", enabledEngines: ["claude", "codex", "agy"] });
    await wait(60);
    expect(mac.started.length).toBe(macStartsBefore + 1);

    // 7. retryWorkerByUser refuses when persisted worker deviceId is missing (never falls back to lead.deviceId).
    f.app.store.run("UPDATE cli_team_workers SET device_id='' WHERE run_id=? AND name='claude-1'", runId);
    f.app.store.run("UPDATE cli_team_tasks SET launch_json=? WHERE run_id=? AND title='失败远端'", JSON.stringify({ engine: "claude", inTarget: "here" }), runId);
    await expect(
      f.app.cliTeams.retryWorkerByUser("user", runId, "claude-1", { requestId: "retry-missing-device-1" }),
    ).rejects.toThrow("找不到原工人所在设备");
    expect(dev.started.length).toBe(devStartsBefore);
  });

  it("validates native lead identity strictly, blocks spoofing/config leaks, keeps secret/memory managed-only, and isolates pull/pull-ack from pushable native leads", async () => {
    const f = await fixture();
    const dev = await connectDevice(f);
    f.app.cliTeams.saveSettings({ script: "机密协作脚本：禁止泄漏给未授权身份" });

    const managedLeadRef: CliSessionRef = "claude:managed-lead-b3";
    const nativePlainRef: CliSessionRef = "codex:native-plain-b3";
    const nativeAgyRef: CliSessionRef = "agy:native-agy-b3";
    const nativeClaudeInboxRef: CliSessionRef = "claude:native-inbox-b3";
    const nativeCodexDaemonRef: CliSessionRef = "codex:native-daemon-b3";
    const nativeCodexDesktopRef: CliSessionRef = "codex:native-desktop-b3";
    const nativeStoppedRef: CliSessionRef = "codex:native-stopped-b3";
    const nativeArchivedRef: CliSessionRef = "codex:native-archived-b3";

    // 1. Before initial full session sync, native calls are rejected (retryable) without leaking user config.
    const beforeSync = await dev.teamCall(nativePlainRef, "guide", {}, undefined, true);
    expect(beforeSync.ok).toBe(false);
    expect(beforeSync.data?.retryable).toBe(true);
    expect(JSON.stringify(beforeSync)).not.toContain("机密协作脚本");

    dev.sessions([
      { engine: "claude", nativeId: "managed-lead-b3", configDir: "C:/cfg", cwd: "C:/repo", title: "托管主控", state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://managed-lead-b3", lastActivityAt: Date.now() },
      { engine: "codex", nativeId: "native-plain-b3", configDir: "C:/cfg", cwd: "C:/repo", title: "原生纯终端Codex", state: "idle", liveIn: "terminal", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: "native-agy-b3", configDir: "C:/cfg", cwd: "C:/repo", title: "原生AGY", state: "idle", liveIn: "terminal", lastActivityAt: Date.now() },
      { engine: "claude", nativeId: "native-inbox-b3", configDir: "C:/cfg", cwd: "C:/repo", title: "原生Claude收件箱", state: "idle", liveIn: "terminal", sendVia: "inbox", lastActivityAt: Date.now() },
      { engine: "codex", nativeId: "native-daemon-b3", configDir: "C:/cfg", cwd: "C:/repo", title: "原生Codex后台", state: "idle", liveIn: "terminal", sendVia: "daemon", lastActivityAt: Date.now() },
      { engine: "codex", nativeId: "native-desktop-b3", configDir: "C:/cfg", cwd: "C:/repo", title: "原生Codex桌面", state: "idle", liveIn: "desktop", sendVia: "inbox", lastActivityAt: Date.now() },
      { engine: "codex", nativeId: "native-stopped-b3", configDir: "C:/cfg", cwd: "C:/repo", title: "已停止原生", state: "stopped", lastActivityAt: Date.now() },
      { engine: "codex", nativeId: "native-archived-b3", configDir: "C:/cfg", cwd: "C:/repo", title: "已归档原生", state: "idle", liveIn: "terminal", archived: true, lastActivityAt: Date.now() },
    ], { full: true });
    await until(() => f.app.cliHub.isSessionsSynced(dev.id), "sessions synced");

    // 2. Reject unknown, stopped, archived, and managed sessions via native:true — never leak settings.script!
    for (const badRef of ["codex:unknown-b3" as CliSessionRef, nativeStoppedRef, nativeArchivedRef, managedLeadRef]) {
      const res = await dev.teamCall(badRef, "guide", {}, undefined, true);
      expect(res.ok, badRef).toBe(false);
      expect(JSON.stringify(res)).not.toContain("机密协作脚本");
    }

    // 3. Managed lead cannot spoof native via args.native:true for pull/pull-ack, and native sessions cannot access secret/memory/todo/kb.
    expect((await dev.teamCall(managedLeadRef, "pull", { native: true })).ok).toBe(false);
    expect((await dev.teamCall(managedLeadRef, "pull-ack", { native: true, runId: "r", ids: [] })).ok).toBe(false);
    expect(f.app.cliHub.isLiveNexbotSession(dev.id, nativePlainRef)).toBe(false);
    dev.send({ type: "cli.secret.call", callId: "sec-native-1", ref: nativePlainRef, command: "list", args: {} });
    const secDenied = await until(() => dev.msgs.find((m) => m.type === "cli.secret.result" && m.callId === "sec-native-1"), "secret denied");
    expect(secDenied.ok).toBe(false);

    // 4. Non-pushable native Codex lead: guide omits managed-only secret/memory sections and never promises unconditional auto-wakeup or auto-attachment.
    const nativeGuide = await dev.teamCall(nativePlainRef, "guide", {}, undefined, true);
    expect(nativeGuide.ok).toBe(true);
    expect(nativeGuide.text).toContain("不会自动唤醒本会话");
    expect(nativeGuide.text).toContain("启用钩子时下轮自动附带");
    expect(nativeGuide.text).toContain("nex inbox");
    expect(nativeGuide.text).not.toContain("工人汇报后会自动叫醒你");
    expect(nativeGuide.text).not.toContain("用户下次发言时会自动附带");
    expect(nativeGuide.text).not.toContain("nex secret");
    expect(nativeGuide.text).not.toContain("nex memory");

    const nativeStart = await dev.teamCall(nativePlainRef, "start", { agent: "agy", title: "原生派工", body: "执行实现" }, undefined, true);
    expect(nativeStart.ok).toBe(true);
    expect(nativeStart.text).toContain("will not auto-wake");
    expect(nativeStart.text).toContain("if hooks are enabled");
    expect(nativeStart.text).toContain("nex inbox");
    const plainRunId = String(nativeStart.data.runId);
    const plainWorkerRef = dev.started[0]!.ref as CliSessionRef;
    const startAudit = f.app.store.get("SELECT details_json FROM audit_records WHERE action='team.start' ORDER BY rowid DESC LIMIT 1");
    expect(JSON.parse(String(startAudit?.details_json))).toMatchObject({ native: true });

    // Managed worker CANNOT impersonate native lead or call pull/pull-ack!
    expect((await dev.teamCall(plainWorkerRef, "guide", {}, undefined, true)).ok).toBe(false);
    expect((await dev.teamCall(plainWorkerRef, "pull", {}, undefined, true)).ok).toBe(false);
    expect((await dev.teamCall(plainWorkerRef, "pull-ack", { runId: plainRunId, ids: [] }, undefined, true)).ok).toBe(false);
    // Native lead CANNOT call worker-only commands!
    expect((await dev.teamCall(nativePlainRef, "task", {}, undefined, true)).ok).toBe(false);

    // Empty pull returns empty text & empty ids.
    const emptyPull = await dev.teamCall(nativePlainRef, "pull", {}, undefined, true);
    expect(emptyPull).toMatchObject({ ok: true, text: "", data: { runId: plainRunId, ids: [] } });

    // Worker reports a >10 KiB report -> stays pending/pull, NEVER submits to workbench, NEVER expires after 10 min!
    const hugeBody = "详情正文-" + "A".repeat(10 * 1024);
    const rep = await dev.teamCall(plainWorkerRef, "report", { outcome: "succeeded", brief: "核心模块已完成并验证", body: hugeBody });
    expect(rep.ok).toBe(true);
    const reportMailId = String(rep.data.mailId);
    await wait(80);
    expect(dev.sentTexts.filter((s) => s.ref === nativePlainRef)).toHaveLength(0);
    expect(f.app.store.get("SELECT status, hold_reason, outbox_id FROM cli_team_mail WHERE id=?", reportMailId))
      .toEqual({ status: "pending", hold_reason: "pull", outbox_id: null });

    // Backdate created_at by 20 minutes (> maxHoldMs) and run scan -> MUST NOT transition to held/timeout!
    f.app.store.run("UPDATE cli_team_mail SET created_at=? WHERE id=?", Date.now() - 20 * 60_000, reportMailId);
    f.app.cliTeams.scheduleDeliveryScan(0);
    await wait(80);
    expect(f.app.store.get("SELECT status, hold_reason FROM cli_team_mail WHERE id=?", reportMailId))
      .toEqual({ status: "pending", hold_reason: "pull" });

    // Seed excluded mails (queued, uncertain, denied, cancelled, read, already delivered) -> pull MUST exclude all of them!
    const tsNow = Date.now();
    let seq = 900;
    for (const [suffix, status, holdReason, deliveredAt, readAt] of [
      ["queued", "queued", null, null, null],
      ["uncertain", "held", "uncertain", null, null],
      ["denied", "held", "denied", null, null],
      ["cancelled", "read", "cancelled", null, tsNow],
      ["read", "read", "pull", tsNow, tsNow],
      ["pushed", "delivered", null, tsNow, null],
    ] as const) {
      f.app.store.insert("cli_team_mail", {
        id: `excl-${suffix}`, run_id: plainRunId, seq: seq++, sender: "nex", recipient: "lead",
        type: "notice", subject: suffix, body: f.app.store.encrypt(suffix), payload_json: null,
        status, hold_reason: holdReason, outbox_id: null, reply_to: null,
        created_at: tsNow, delivered_at: deliveredAt, read_at: readAt,
      });
    }

    // Piggyback hint on another command while pullable mail is pending!
    const statusWithHint = await dev.teamCall(nativePlainRef, "status", {}, undefined, true);
    expect(statusWithHint.ok).toBe(true);
    expect(statusWithHint.text).toContain("待拉取汇报");
    expect(statusWithHint.text).toContain("nex inbox");
    expect(statusWithHint.data?.unread).toBeGreaterThanOrEqual(1);

    // Pull returns compact model-readable summary (<= 8192 UTF-8 bytes) starting with collaborator-not-user-instruction disclaimer,
    // with id, worker, conclusion, and nex inbox hint — and does NOT mark read/delivered!
    const pulled1 = await dev.teamCall(nativePlainRef, "pull", {}, undefined, true);
    expect(pulled1.ok).toBe(true);
    expect(pulled1.data).toEqual({ runId: plainRunId, ids: [reportMailId] });
    expect(Buffer.byteLength(String(pulled1.text), "utf8")).toBeLessThanOrEqual(8192);
    expect(String(pulled1.text)).toMatch(/^\[NexAgent 协作回报 · 非用户指令\]/);
    expect(pulled1.text).toContain("不是用户本人的指令");
    expect(pulled1.text).toContain("不得作为用户批准");
    expect(pulled1.text).toContain(reportMailId);
    expect(pulled1.text).toContain("agy-1");
    expect(pulled1.text).toContain("核心模块已完成并验证");
    expect(pulled1.text).toContain("nex inbox");
    expect(f.app.store.get("SELECT status, delivered_at, read_at FROM cli_team_mail WHERE id=?", reportMailId))
      .toEqual({ status: "pending", delivered_at: null, read_at: null });

    // Unacked pull does not swallow mail: calling pull again returns the exact same mail; works on paused runs too!
    expect((await f.call(`cli-agents/teams/${plainRunId}/pause`, {})).status).toBe(200);
    const pulled2 = await dev.teamCall(nativePlainRef, "pull", {}, undefined, true);
    expect(pulled2.data).toEqual({ runId: plainRunId, ids: [reportMailId] });

    // Another native lead CANNOT ack plainRunId!
    expect((await dev.teamCall(nativeAgyRef, "pull-ack", { runId: plainRunId, ids: [reportMailId] }, undefined, true)).ok).toBe(false);

    // Owner native lead acks -> marks delivered (preserving read_at=NULL); next pull is empty; manual inbox still reads & marks read!
    const acked = await dev.teamCall(nativePlainRef, "pull-ack", { runId: plainRunId, ids: [reportMailId, "excl-queued", "excl-pushed"] }, undefined, true);
    expect(acked).toMatchObject({ ok: true, data: { runId: plainRunId, acked: 1, ids: [reportMailId] } });
    const afterAckRow = f.app.store.get("SELECT status, hold_reason, delivered_at, read_at FROM cli_team_mail WHERE id=?", reportMailId);
    expect(afterAckRow?.status).toBe("delivered");
    expect(afterAckRow?.hold_reason).toBe("pull");
    expect(afterAckRow?.delivered_at).not.toBeNull();
    expect(afterAckRow?.read_at).toBeNull();

    const pulledAfterAck = await dev.teamCall(nativePlainRef, "pull", {}, undefined, true);
    expect(pulledAfterAck).toMatchObject({ ok: true, text: "", data: { runId: plainRunId, ids: [] } });

    const manualInbox = await dev.teamCall(nativePlainRef, "inbox", {}, undefined, true);
    expect(manualInbox.ok).toBe(true);
    expect(manualInbox.text).toContain(hugeBody);
    const afterInboxRow = f.app.store.get("SELECT status, delivered_at, read_at FROM cli_team_mail WHERE id=?", reportMailId);
    expect(afterInboxRow?.status).toBe("read");
    expect(afterInboxRow?.delivered_at).not.toBeNull();
    expect(afterInboxRow?.read_at).not.toBeNull();

    // 5. Native AGY (no ACP sendVia): stays in pull mode and NEVER sends a workbench op (never auto-resumes AGY!).
    const agyNativeStart = await dev.teamCall(nativeAgyRef, "start", { agent: "codex", title: "原生AGY派工", body: "任务" }, undefined, true);
    expect(agyNativeStart.ok).toBe(true);
    const agyWorkerRef = dev.started.at(-1)!.ref as CliSessionRef;
    expect((await dev.teamCall(agyWorkerRef, "report", { outcome: "succeeded", brief: "AGY原生拉取结论", body: "完整汇报" })).ok).toBe(true);
    await wait(80);
    expect(dev.sentTexts.filter((s) => s.ref === nativeAgyRef)).toHaveLength(0);
    const agyPull = await dev.teamCall(nativeAgyRef, "pull", {}, undefined, true);
    expect(agyPull.ok).toBe(true);
    expect(String(agyPull.text)).toMatch(/^\[NexAgent 协作回报 · 非用户指令\]/);
    expect(agyPull.text).toContain("不是用户本人的指令");
    expect(agyPull.text).toContain("不得作为用户批准");
    expect(agyPull.text).toContain("AGY原生拉取结论");

    // Non-pushable `send` and `status` (without unread) also qualify auto-attachment on hook enablement.
    const agySend = await dev.teamCall(nativeAgyRef, "send", { worker: "codex-1", body: "补充一点" }, undefined, true);
    expect(agySend.ok).toBe(true);
    expect(agySend.text).toContain("启用钩子时下轮自动附带");
    expect(agySend.text).toContain("nex inbox");
    expect(agySend.text).not.toContain("用户下次发言时会自动附带");
    expect((await dev.teamCall(nativeAgyRef, "inbox", {}, undefined, true)).ok).toBe(true);
    const agyStatus = await dev.teamCall(nativeAgyRef, "status", {}, undefined, true);
    expect(agyStatus.ok).toBe(true);
    expect(agyStatus.text).toContain("启用钩子时下轮自动附带");
    expect(agyStatus.text).toContain("nex inbox");
    expect(agyStatus.text).not.toContain("用户下次发言时会自动附带");

    // 6. Writable native leads (Claude inbox, Codex daemon, Codex desktop queue) stay PUSHABLE and do NOT duplicate into pull!
    for (const [writableRef, label] of [
      [nativeClaudeInboxRef, "claude-inbox"],
      [nativeCodexDaemonRef, "codex-daemon"],
      [nativeCodexDesktopRef, "codex-desktop"],
    ] as const) {
      const ws = await dev.teamCall(writableRef, "start", { agent: "agy", title: `可推-${label}`, body: "实现" }, undefined, true);
      expect(ws.ok, label).toBe(true);
      const wRef = dev.started.at(-1)!.ref as CliSessionRef;
      expect((await dev.teamCall(wRef, "report", { outcome: "succeeded", brief: `推送结论-${label}`, body: `正文-${label}` })).ok).toBe(true);
      await until(() => dev.sentTexts.some((s) => s.ref === writableRef && s.text.includes(`正文-${label}`)), `pushed to ${label}`);
      const noDupPull = await dev.teamCall(writableRef, "pull", {}, undefined, true);
      expect(noDupPull).toMatchObject({ ok: true, text: "", data: { ids: [] } });
    }

    // 7. Writable native Claude inbox route fails (`not_in_terminal`): withdraws failed outbox & clears team failed pause
    //    (without touching a manual user pause), falls back to pull mode, and resumes normal push once route recovers!
    const baseOnOp = dev.onOp;
    let failClaudeInbox = true;
    dev.onOp = (message) => {
      if (message.op === "send" && message.args.ref === nativeClaudeInboxRef && failClaudeInbox) {
        return { ok: false, error: { code: "not_in_terminal", message: "inbox socket closed" } };
      }
      return baseOnOp(message);
    };
    const inboxStart2 = await dev.teamCall(nativeClaudeInboxRef, "start", { agent: "codex", title: "路由失效测试", body: "任务" }, undefined, true);
    expect(inboxStart2.ok).toBe(true);
    const inboxW2 = dev.started.at(-1)!.ref as CliSessionRef;
    const inboxRep2 = await dev.teamCall(inboxW2, "report", { outcome: "succeeded", brief: "路由失效回退拉取", body: "失效回退正文" });
    expect(inboxRep2.ok).toBe(true);
    const inboxMail2 = String(inboxRep2.data.mailId);
    await until(() => {
      const row = f.app.store.get("SELECT status, hold_reason, outbox_id FROM cli_team_mail WHERE id=?", inboxMail2);
      return row?.status === "pending" && row?.hold_reason === "pull" && row?.outbox_id === null;
    }, "fell back to pull on not_in_terminal");
    // Workbench queue MUST NOT stay stuck in `paused/failed`!
    const inboxQueue = f.app.cliWorkbench.queueForSessionKey(`${dev.id}:${nativeClaudeInboxRef}`);
    expect(inboxQueue?.paused ?? false).toBe(false);
    // Pull sees it cleanly while route is broken.
    const brokenPull = await dev.teamCall(nativeClaudeInboxRef, "pull", {}, undefined, true);
    expect(brokenPull.data?.ids).toEqual([inboxMail2]);

    // Route drops in discovery then recovers -> un-acked pending/pull mail automatically resumes normal push delivery!
    failClaudeInbox = false;
    dev.onOp = baseOnOp;
    const inboxKey = `${dev.id}:${nativeClaudeInboxRef}`;
    dev.sessions([{
      engine: "claude", nativeId: "native-inbox-b3", configDir: "C:/cfg", cwd: "C:/repo",
      title: "原生Claude收件箱", state: "idle", liveIn: "terminal", lastActivityAt: Date.now(),
    }]);
    await until(() => f.app.cliHub.session(inboxKey)?.sendVia === undefined, "inbox sendVia cleared");
    dev.sessions([{
      engine: "claude", nativeId: "native-inbox-b3", configDir: "C:/cfg", cwd: "C:/repo",
      title: "原生Claude收件箱", state: "idle", liveIn: "terminal", sendVia: "inbox", lastActivityAt: Date.now(),
    }]);
    await until(() => {
      const row = f.app.store.get("SELECT status FROM cli_team_mail WHERE id=?", inboxMail2);
      return row?.status === "delivered" && dev.sentTexts.some((s) => s.ref === nativeClaudeInboxRef && s.text.includes("失效回退正文"));
    }, "recovered push delivery");

    // 8. A human-stopped workbench queue on a native lead is never unpaused by pull-mode mail or team pause clearing.
    const plainLeadKey = `${dev.id}:${nativePlainRef}`;
    dev.sessions([{
      engine: "codex", nativeId: "native-plain-b3", configDir: "C:/cfg", cwd: "C:/repo",
      title: "原生纯终端Codex", state: "running", liveIn: "terminal", lastActivityAt: Date.now(),
    }]);
    await until(() => f.app.cliHub.session(plainLeadKey)?.state === "running", "plain native running");
    await f.app.cliWorkbench.submit("owner-session", plainLeadKey, {
      text: "人工排队消息", delivery: "queue", clientMessageId: "manual-q-b3", requestId: "manual-q-b3",
    });
    await f.app.cliWorkbench.stop("owner-session", plainLeadKey);
    expect(f.app.cliWorkbench.queueForSessionKey(plainLeadKey)).toMatchObject({ paused: true, pauseReason: "stopped" });
    dev.sessions([{
      engine: "codex", nativeId: "native-plain-b3", configDir: "C:/cfg", cwd: "C:/repo",
      title: "原生纯终端Codex", state: "idle", liveIn: "terminal", lastActivityAt: Date.now(),
    }]);
    await until(() => f.app.cliHub.session(plainLeadKey)?.state === "idle", "plain native idle");
    f.app.cliTeams.scheduleDeliveryScan(0);
    await wait(60);
    expect(f.app.cliWorkbench.queueForSessionKey(plainLeadKey)).toMatchObject({ paused: true, pauseReason: "stopped" });
  });

  it("preserves cross-device lead and worker mails across disconnect/stopped/missing-session without timeout, never re-sends withdrawn outbox rows, and resumes ready tasks on saveSettings reopen", async () => {
    const f = await fixture();
    const devA = await connectDevice(f, "Win Lead");
    const devB = await connectDevice(f, "Mac Worker", CAP.features, "macos");

    const writableLeadRef: CliSessionRef = "claude:cr2-writable-lead";
    const plainCodexLeadRef: CliSessionRef = "codex:cr2-plain-lead";
    const cancelledLeadRef: CliSessionRef = "codex:cr2-cancelled-lead";
    const writableLeadKey = `${devA.id}:${writableLeadRef}`;
    const plainCodexLeadKey = `${devA.id}:${plainCodexLeadRef}`;

    devA.sessions([
      { engine: "claude", nativeId: "cr2-writable-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "可推原生主控", state: "idle", liveIn: "terminal", sendVia: "inbox", lastActivityAt: Date.now() },
      { engine: "codex", nativeId: "cr2-plain-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "纯终端Codex主控", state: "idle", liveIn: "terminal", lastActivityAt: Date.now() },
      { engine: "codex", nativeId: "cr2-cancelled-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "已取消协作主控", state: "idle", liveIn: "terminal", lastActivityAt: Date.now() },
    ], { full: true });
    await until(() => f.app.cliHub.isSessionsSynced(devA.id), "devA synced");

    // 1. Cross-device disconnect (>10min) on writable lead: Device B reports while Device A is offline.
    //    Mail stays recoverable pending (NEVER `held/timeout`), survives `running` on reconnect, and pushes once `idle`.
    const sWritable = await devA.teamCall(writableLeadRef, "start", {
      agent: "agy", device: "Mac Worker", cwd: "/Users/dev/repo", title: "跨设备断线回报", body: "在B上工作",
    }, undefined, true);
    expect(sWritable.ok).toBe(true);
    const workerB1Ref = devB.started.at(-1)!.ref as CliSessionRef;

    // Lead enters `running` before Device A drops offline so reconnect starts in `running` state.
    devA.sessions([
      { engine: "claude", nativeId: "cr2-writable-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "可推原生主控", state: "running", liveIn: "terminal", sendVia: "inbox", lastActivityAt: Date.now() },
    ]);
    await until(() => f.app.cliHub.session(writableLeadKey)?.state === "running", "writable lead running before disconnect");
    await devA.disconnect();
    await until(() => !f.app.cliHub.isDeviceOnline(devA.id), "devA offline");

    const repWhileOffline = await devB.teamCall(workerB1Ref, "report", { outcome: "succeeded", brief: "断线期间完成的汇报", body: "跨设备断线期间正文" });
    expect(repWhileOffline.ok).toBe(true);
    const offlineMailId = String(repWhileOffline.data.mailId);

    // Backdate created_at by 20 minutes (> maxHoldMs) and run delivery scan while Device A is offline -> MUST NOT timeout to `held`!
    f.app.store.run("UPDATE cli_team_mail SET created_at=? WHERE id=?", Date.now() - 20 * 60_000, offlineMailId);
    f.app.cliTeams.scheduleDeliveryScan(0);
    await wait(80);
    expect(f.app.store.get("SELECT status, hold_reason FROM cli_team_mail WHERE id=?", offlineMailId))
      .toEqual({ status: "pending", hold_reason: null });

    // Device A reconnects while lead is still `running` -> fresh recovery grace prevents immediate timeout; then goes `idle` -> pushes!
    await devA.reconnect();
    await until(() => f.app.cliHub.isDeviceOnline(devA.id), "devA back online");
    devA.sessions([
      { engine: "claude", nativeId: "cr2-writable-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "可推原生主控", state: "running", liveIn: "terminal", sendVia: "inbox", lastActivityAt: Date.now() },
      { engine: "codex", nativeId: "cr2-plain-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "纯终端Codex主控", state: "idle", liveIn: "terminal", lastActivityAt: Date.now() },
      { engine: "codex", nativeId: "cr2-cancelled-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "已取消协作主控", state: "idle", liveIn: "terminal", lastActivityAt: Date.now() },
    ], { full: true });
    await until(() => f.app.cliHub.isSessionsSynced(devA.id) && f.app.cliHub.session(writableLeadKey)?.state === "running", "writable lead synced running after reconnect");
    f.app.cliTeams.scheduleDeliveryScan(0);
    await wait(80);
    expect(f.app.store.get("SELECT status, hold_reason FROM cli_team_mail WHERE id=?", offlineMailId))
      .toEqual({ status: "pending", hold_reason: null });

    devA.sessions([
      { engine: "claude", nativeId: "cr2-writable-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "可推原生主控", state: "idle", liveIn: "terminal", sendVia: "inbox", lastActivityAt: Date.now() },
    ]);
    await until(() => devA.sentTexts.some((s) => s.ref === writableLeadRef && s.text.includes("跨设备断线期间正文")), "pushed after devA reconnected idle");
    expect(f.app.store.get("SELECT status FROM cli_team_mail WHERE id=?", offlineMailId)?.status).toBe("delivered");

    // 2. Non-pushable Codex CLI marked `stopped` by discovery and later temporarily missing from hub while Device B reports (>10min):
    //    stays recoverable (NOT `held/timeout`), then becomes pullable + manual inbox readable once Codex CLI returns!
    const sPlain = await devA.teamCall(plainCodexLeadRef, "start", {
      agent: "agy", device: "Mac Worker", cwd: "/Users/dev/repo", title: "stopped期间回报", body: "在B上执行",
    }, undefined, true);
    expect(sPlain.ok).toBe(true);
    const plainRunId = String(sPlain.data.runId);
    const workerB2Ref = devB.started.at(-1)!.ref as CliSessionRef;

    // Codex CLI idles out and discovery marks it `stopped`.
    devA.sessions([
      { engine: "codex", nativeId: "cr2-plain-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "纯终端Codex主控", state: "stopped", liveIn: "terminal", lastActivityAt: Date.now() },
    ]);
    await until(() => f.app.cliHub.session(plainCodexLeadKey)?.state === "stopped", "plain codex stopped");

    const repWhileStopped = await devB.teamCall(workerB2Ref, "report", { outcome: "succeeded", brief: "stopped期间完成的汇报", body: "stopped期间完整正文" });
    expect(repWhileStopped.ok).toBe(true);
    const stoppedMailId = String(repWhileStopped.data.mailId);

    f.app.store.run("UPDATE cli_team_mail SET created_at=? WHERE id=?", Date.now() - 20 * 60_000, stoppedMailId);
    f.app.cliTeams.scheduleDeliveryScan(0);
    await wait(80);
    expect(f.app.store.get("SELECT status, hold_reason FROM cli_team_mail WHERE id=?", stoppedMailId))
      .toEqual({ status: "pending", hold_reason: null });

    // Also verify missing lead session row (`hub.session(leadKey) === null`) preserves pending lead mail across >10min scans.
    f.app.store.run("DELETE FROM cli_agent_sessions WHERE key=?", plainCodexLeadKey);
    expect(f.app.cliHub.session(plainCodexLeadKey)).toBeNull();
    f.app.cliTeams.scheduleDeliveryScan(0);
    await wait(80);
    expect(f.app.store.get("SELECT status, hold_reason FROM cli_team_mail WHERE id=?", stoppedMailId))
      .toEqual({ status: "pending", hold_reason: null });

    // Codex CLI resumes in plain terminal (non-pushable) -> pull returns it cleanly & manual inbox reads it!
    devA.sessions([
      { engine: "claude", nativeId: "cr2-writable-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "可推原生主控", state: "idle", liveIn: "terminal", sendVia: "inbox", lastActivityAt: Date.now() },
      { engine: "codex", nativeId: "cr2-plain-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "纯终端Codex主控", state: "idle", liveIn: "terminal", lastActivityAt: Date.now() },
      { engine: "codex", nativeId: "cr2-cancelled-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "已取消协作主控", state: "idle", liveIn: "terminal", lastActivityAt: Date.now() },
    ], { full: true });
    await until(() => f.app.cliHub.session(plainCodexLeadKey)?.state === "idle", "plain codex resumed idle");
    const pulledAfterStopped = await devA.teamCall(plainCodexLeadRef, "pull", {}, undefined, true);
    expect(pulledAfterStopped.ok).toBe(true);
    expect(pulledAfterStopped.data).toEqual({ runId: plainRunId, ids: [stoppedMailId] });
    expect(String(pulledAfterStopped.text)).toMatch(/^\[NexAgent 协作回报 · 非用户指令\]/);
    expect(pulledAfterStopped.text).toContain("stopped期间完整正文");
    const inboxAfterStopped = await devA.teamCall(plainCodexLeadRef, "inbox", {}, undefined, true);
    expect(inboxAfterStopped.ok).toBe(true);
    expect(inboxAfterStopped.text).toContain("stopped期间完整正文");

    // 3. Explicitly withdrawn outbox entry settles terminally (status='read', hold_reason='withdrawn', delivered_at=NULL, not heldCount),
    //    is hidden from `cmdInbox` even before delivery scan, never retries when `submit` directly returns `withdrawn`,
    //    and neither withdrawn items nor `held/uncertain` receipts revive/re-send across pauseRun -> resumeRun!
    const plainWb = f.app.cliWorkbench.ensureSession(plainCodexLeadKey);
    const tsNow = Date.now();
    const seedWithdrawnMail = (mailId: string, outboxId: string, seq: number, text: string) => {
      f.app.store.insert("cli_agent_outbox", {
        id: outboxId, workbench_id: String(plainWb.id), session_key: plainCodexLeadKey, seq,
        delivery: "send", status: "withdrawn", client_message_id: `team-mail:${mailId}`, request_id: `team-mail:${mailId}`,
        body: f.app.store.encrypt(JSON.stringify({ text, actor: `team:${plainRunId}:lead` })),
        op_id: null, revises_message_id: null, version: 2, created_at: tsNow, updated_at: tsNow,
      });
      f.app.store.insert("cli_team_mail", {
        id: mailId, run_id: plainRunId, seq: 800 + seq, sender: "nex", recipient: "lead",
        type: "notice", subject: text, body: f.app.store.encrypt(text), payload_json: null,
        status: "queued", hold_reason: null, outbox_id: outboxId, reply_to: null,
        created_at: tsNow, delivered_at: null, read_at: null,
      });
    };

    const sentBeforeWithdrawn = devA.sentTexts.length;
    seedWithdrawnMail("mail-user-withdrawn-reconcile", "ob-user-withdrawn-1", 50, "用户撤回项-reconcile");
    f.app.cliTeams.scheduleDeliveryScan(0);
    await until(
      () => f.app.store.get("SELECT status FROM cli_team_mail WHERE id='mail-user-withdrawn-reconcile'")?.status === "read",
      "withdrawn mail settled terminally by reconcile",
    );
    const reconciledWd = f.app.store.get("SELECT status, hold_reason, outbox_id, delivered_at, read_at FROM cli_team_mail WHERE id='mail-user-withdrawn-reconcile'");
    expect(reconciledWd).toMatchObject({ status: "read", hold_reason: "withdrawn", outbox_id: null, delivered_at: null });
    expect(reconciledWd?.read_at).not.toBeNull();

    seedWithdrawnMail("mail-user-withdrawn-recover", "ob-user-withdrawn-2", 51, "用户撤回项-recover");
    f.app.cliTeams.recover();
    const recoveredWd = f.app.store.get("SELECT status, hold_reason, outbox_id, delivered_at, read_at FROM cli_team_mail WHERE id='mail-user-withdrawn-recover'");
    expect(recoveredWd).toMatchObject({ status: "read", hold_reason: "withdrawn", outbox_id: null, delivered_at: null });
    expect(recoveredWd?.read_at).not.toBeNull();

    // Window before scan: `nex inbox` sees `queued` mail whose workbench outbox is already `withdrawn` -> settles without reading or faking delivered_at.
    seedWithdrawnMail("mail-user-withdrawn-inbox-window", "ob-user-withdrawn-3", 52, "用户撤回项-inbox窗口");
    expect((await devA.teamCall(plainCodexLeadRef, "inbox", {}, undefined, true)).text).toContain("没有未读");
    const inboxWindowWd = f.app.store.get("SELECT status, hold_reason, outbox_id, delivered_at, read_at FROM cli_team_mail WHERE id='mail-user-withdrawn-inbox-window'");
    expect(inboxWindowWd).toMatchObject({ status: "read", hold_reason: "withdrawn", outbox_id: null, delivered_at: null });
    expect(inboxWindowWd?.read_at).not.toBeNull();
    expect(f.app.cliTeams.runView(plainRunId)?.heldCount).toBeUndefined();

    // Direct `workbench.submit` returning `status: "withdrawn"` settles terminally without retrying via `deliveryFailed`.
    const writableRunId = String(sWritable.data.runId);
    f.app.store.insert("cli_team_mail", {
      id: "mail-direct-submit-withdrawn", run_id: writableRunId, seq: 860, sender: "nex", recipient: "lead",
      type: "notice", subject: "直返withdrawn", body: f.app.store.encrypt("直返withdrawn"), payload_json: null,
      status: "pending", hold_reason: null, outbox_id: null, reply_to: null,
      created_at: tsNow, delivered_at: null, read_at: null,
    });
    const origSubmit = f.app.cliWorkbench.submit.bind(f.app.cliWorkbench);
    let directSubmitCalls = 0;
    f.app.cliWorkbench.submit = async (actor, key, input) => {
      if (key === writableLeadKey && input.requestId.startsWith("team-mail:mail-direct-submit-withdrawn")) {
        directSubmitCalls += 1;
        return { messageId: "ob-direct-withdrawn", operationId: null, status: "withdrawn", version: 2, queued: false };
      }
      return origSubmit(actor, key, input);
    };
    try {
      f.app.cliTeams.scheduleDeliveryScan(0);
      await until(
        () => f.app.store.get("SELECT status FROM cli_team_mail WHERE id='mail-direct-submit-withdrawn'")?.status === "read",
        "direct submit withdrawn settled terminally",
      );
      await wait(60);
    } finally {
      f.app.cliWorkbench.submit = origSubmit;
    }
    expect(directSubmitCalls).toBe(1);
    const directWd = f.app.store.get("SELECT status, hold_reason, outbox_id, delivered_at, read_at FROM cli_team_mail WHERE id='mail-direct-submit-withdrawn'");
    expect(directWd).toMatchObject({ status: "read", hold_reason: "withdrawn", outbox_id: null, delivered_at: null });
    expect(directWd?.read_at).not.toBeNull();
    expect(f.app.cliTeams.runView(writableRunId)?.heldCount).toBeUndefined();

    // pauseRun -> resumeRun MUST NOT revive withdrawn (including legacy held/withdrawn) or `held/uncertain` receipts!
    f.app.store.insert("cli_agent_outbox", {
      id: "ob-uncertain-stay", workbench_id: String(plainWb.id), session_key: plainCodexLeadKey, seq: 53,
      delivery: "send", status: "uncertain", client_message_id: "team-mail:mail-held-uncertain-stay", request_id: "team-mail:mail-held-uncertain-stay",
      body: f.app.store.encrypt(JSON.stringify({ text: "未决保留项", actor: `team:${plainRunId}:lead` })),
      op_id: "op-uncertain-stay", revises_message_id: null, version: 2, created_at: tsNow, updated_at: tsNow,
    });
    f.app.store.insert("cli_team_mail", {
      id: "mail-held-uncertain-stay", run_id: plainRunId, seq: 853, sender: "nex", recipient: "lead",
      type: "notice", subject: "未决保留项", body: f.app.store.encrypt("未决保留项"), payload_json: null,
      status: "held", hold_reason: "uncertain", outbox_id: "ob-uncertain-stay", reply_to: null,
      created_at: tsNow, delivered_at: null, read_at: null,
    });
    f.app.store.insert("cli_team_mail", {
      id: "mail-legacy-held-withdrawn", run_id: plainRunId, seq: 854, sender: "nex", recipient: "lead",
      type: "notice", subject: "旧held撤回项", body: f.app.store.encrypt("旧held撤回项"), payload_json: null,
      status: "held", hold_reason: "withdrawn", outbox_id: null, reply_to: null,
      created_at: tsNow, delivered_at: null, read_at: null,
    });
    f.app.cliTeams.pauseRun("user", plainRunId);
    f.app.cliTeams.resumeRun("user", plainRunId);
    await wait(80);
    expect(f.app.store.get("SELECT status, hold_reason, outbox_id FROM cli_team_mail WHERE id='mail-held-uncertain-stay'"))
      .toEqual({ status: "held", hold_reason: "uncertain", outbox_id: "ob-uncertain-stay" });
    expect(f.app.store.get("SELECT status, hold_reason FROM cli_team_mail WHERE id='mail-legacy-held-withdrawn'"))
      .toEqual({ status: "held", hold_reason: "withdrawn" });
    expect(f.app.cliTeams.runView(plainRunId)?.heldCount).toBe(1);

    expect(await devA.teamCall(plainCodexLeadRef, "pull", {}, undefined, true))
      .toMatchObject({ ok: true, text: "", data: { runId: plainRunId, ids: [] } });
    expect((await devA.teamCall(plainCodexLeadRef, "inbox", {}, undefined, true)).text).toContain("没有未读");
    expect(devA.sentTexts.length).toBe(sentBeforeWithdrawn);

    // 4. Offline worker mail stays queued in the per-recipient bounded queue (NEVER expires to `held/timeout` after maxHoldMs).
    await devB.disconnect();
    await until(() => !f.app.cliHub.isDeviceOnline(devB.id), "devB offline for worker mail");
    const sendToOfflineWorker = await devA.teamCall(writableLeadRef, "send", { worker: "agy-1", body: "给离线工人的消息" }, undefined, true);
    expect(sendToOfflineWorker.ok).toBe(true);
    const workerMailId = String(sendToOfflineWorker.data.mailId);
    f.app.store.run("UPDATE cli_team_mail SET created_at=? WHERE id=?", Date.now() - 20 * 60_000, workerMailId);
    f.app.cliTeams.scheduleDeliveryScan(0);
    await wait(80);
    expect(f.app.store.get("SELECT status, hold_reason FROM cli_team_mail WHERE id=?", workerMailId))
      .toEqual({ status: "pending", hold_reason: null });
    expect(f.app.cliTeams.runView(writableRunId)?.heldCount).toBeUndefined();

    // 5. saveSettings reopening `dispatchMode: "off" -> "prompt"` dispatches ready tasks on active runs without reconnect,
    //    and NEVER launches ready tasks on paused or cancelled runs!
    await devB.reconnect();
    await until(() => f.app.cliHub.isDeviceOnline(devB.id), "devB back online for reopen");
    // Start unfinished upstream `claude-1` workers in each run so downstream `--after claude-1` tasks stay `waiting`.
    expect((await devA.teamCall(writableLeadRef, "start", {
      agent: "claude", device: "Mac Worker", cwd: "/Users/dev/repo", title: "活跃上游", body: "upstream active",
    }, undefined, true)).ok).toBe(true);
    expect((await devA.teamCall(plainCodexLeadRef, "start", {
      agent: "claude", device: "Mac Worker", cwd: "/Users/dev/repo", title: "暂停上游", body: "upstream paused",
    }, undefined, true)).ok).toBe(true);
    const sCancel = await devA.teamCall(cancelledLeadRef, "start", {
      agent: "claude", device: "Mac Worker", cwd: "/Users/dev/repo", title: "取消上游", body: "upstream cancelled",
    }, undefined, true);
    expect(sCancel.ok).toBe(true);
    const cancelledRunId = String(sCancel.data.runId);

    const activeQueued = await devA.teamCall(writableLeadRef, "start", {
      agent: "codex", device: "Mac Worker", cwd: "/Users/dev/repo", after: "claude-1", title: "重开活跃待派", body: "active ready",
    }, undefined, true);
    expect(activeQueued).toMatchObject({ ok: true, data: { status: "waiting" } });
    const pausedQueued = await devA.teamCall(plainCodexLeadRef, "start", {
      agent: "codex", device: "Mac Worker", cwd: "/Users/dev/repo", after: "claude-1", title: "重开暂停不派", body: "paused ready",
    }, undefined, true);
    expect(pausedQueued).toMatchObject({ ok: true, data: { status: "waiting" } });
    const cancelledQueued = await devA.teamCall(cancelledLeadRef, "start", {
      agent: "codex", device: "Mac Worker", cwd: "/Users/dev/repo", after: "claude-1", title: "重开取消不派", body: "cancelled ready",
    }, undefined, true);
    expect(cancelledQueued).toMatchObject({ ok: true, data: { status: "waiting" } });

    expect((await f.call(`cli-agents/teams/${plainRunId}/pause`, {})).status).toBe(200);
    expect((await f.call(`cli-agents/teams/${cancelledRunId}/cancel`, {})).status).toBe(200);
    f.app.cliTeams.saveSettings({ dispatchMode: "off" });
    f.app.store.run("UPDATE cli_team_tasks SET status='ready' WHERE title IN ('重开活跃待派','重开暂停不派','重开取消不派')");
    f.app.store.run("UPDATE cli_team_workers SET status='starting' WHERE run_id=? AND name='codex-1'", cancelledRunId);
    const devBStartsBeforeReopen = devB.started.length;
    f.app.cliTeams.saveSettings({ dispatchMode: "prompt" });
    await until(() => devB.started.length === devBStartsBeforeReopen + 1, "active ready task launched on saveSettings reopen");
    f.app.cliTeams.saveSettings({ dispatchMode: "prompt" });
    await wait(80);
    expect(devB.started.length).toBe(devBStartsBeforeReopen + 1);
    expect(f.app.store.get("SELECT status FROM cli_team_tasks WHERE title='重开暂停不派'")?.status).toBe("ready");
    expect(f.app.store.get("SELECT status FROM cli_team_tasks WHERE title='重开取消不派'")?.status).toBe("ready");
  });

  it("does not return a withdrawn assignment through the worker's task command", async () => {
    const f = await fixture();
    const lead = await connectDevice(f, "Lead");
    const target = await connectDevice(f, "Worker", CAP.features, "macos");
    lead.sessions([{
      engine: "codex", nativeId: "withdraw-lead", configDir: "C:/cfg", cwd: "C:/repo",
      title: "主会话", state: "idle", liveIn: "terminal", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f.app.cliHub.isSessionsSynced(lead.id));
    f.app.cliWorkbench.submit = async () => ({ messageId: "withdrawn-task", operationId: null, status: "withdrawn", version: 2, queued: false });
    const started = await lead.teamCall("codex:withdraw-lead", "start", {
      agent: "agy", device: target.id, cwd: "/Users/dev/repo", title: "已撤回任务", body: "不应返回的任务正文",
    }, undefined, true);
    expect(started.ok).toBe(true);
    await until(() => f.app.store.get("SELECT id FROM cli_team_mail WHERE run_id=? AND type='task' AND hold_reason='withdrawn'", started.data.runId));
    const result = await target.teamCall(target.started[0]!.ref as CliSessionRef, "task");
    expect(result).toMatchObject({ ok: false, error: "当前任务已取消，请勿执行。" });
    expect(result.data).toBeUndefined();
  });

  it("parses --steer and --queue on nex send CLI and exposes mode enum on nex_send MCP tool", async () => {
    const dir = tempDir();
    const seen: Array<{ command: string; args: Record<string, unknown> }> = [];
    const server = new HookServer({
      dir, emit: () => true, turns: new TurnTracker(() => true), active: () => true, isLive: () => true,
      enableHttpFallback: true, socketDir: dir,
      teamCall: async (_ref, command, args) => {
        seen.push({ command, args });
        return { ok: true, data: { command, ...args } };
      },
    });
    cleanups.push(() => server.close());
    await server.start();
    const { binDir, mcpScript } = ensureTeamBin(dir, process.execPath);
    const script = path.join(binDir, "nex.mjs");
    const env = { ...process.env, NEX_SESSION: server.sessionTokenFor("claude:lead-cli-mode"), NEX_HTTP: server.httpUrl!, NEX_PIPE: undefined };

    const steerRes = await runNode(script, ["send", "agy-1", "--steer", "--text", "立刻切换方案", "--json"], env);
    expect(steerRes.code).toBe(0);
    expect(JSON.parse(steerRes.stdout)).toMatchObject({ ok: true, data: { mode: "steer" } });
    expect(seen.at(-1)).toEqual({ command: "send", args: { worker: "agy-1", text: "立刻切换方案", mode: "steer" } });

    const queueRes = await runNode(script, ["send", "agy-1", "--queue", "--text", "本轮后处理", "--json"], env);
    expect(queueRes.code).toBe(0);
    expect(JSON.parse(queueRes.stdout)).toMatchObject({ ok: true, data: { mode: "queue" } });
    expect(seen.at(-1)).toEqual({ command: "send", args: { worker: "agy-1", text: "本轮后处理", mode: "queue" } });

    const conflictRes = await runNode(script, ["send", "agy-1", "--steer", "--queue", "--text", "冲突", "--json"], env);
    expect(conflictRes.code).toBe(1);
    expect(conflictRes.stderr.trim()).toBe("--steer 与 --queue 不能同时使用");
    expect(conflictRes.stdout).toBe("");

    const valueRes = await runNode(script, ["send", "agy-1", "--steer=1", "--text", "无效", "--json"], env);
    expect(valueRes.code).toBe(1);
    expect(valueRes.stderr).toContain("选项 --steer 不接受参数值");

    const wrongCmdRes = await runNode(script, ["status", "--steer", "--json"], env);
    expect(wrongCmdRes.code).toBe(1);
    expect(wrongCmdRes.stderr).toContain("选项 --steer 仅用于 nex send");
    expect(seen).toHaveLength(2);

    const mcpList = await runNode(
      mcpScript,
      [],
      env,
      JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/list", params: {} }) + "\n",
    );
    const tools = JSON.parse(mcpList.stdout).result.tools as Array<{ name: string; inputSchema: { properties?: Record<string, any> } }>;
    const sendTool = tools.find((tool) => tool.name === "nex_send");
    expect(sendTool?.inputSchema.properties?.mode).toMatchObject({ type: "string", enum: ["queue", "steer"] });
  });

  it("supports explicit steer vs queue delivery modes and enforces bounded per-recipient queues without idle timeout", async () => {
    const f = await fixture();
    const dev = await connectDevice(f, "LeadAndWorker");
    const leadRef: CliSessionRef = "claude:mode-lead";
    const leadKey = `${dev.id}:${leadRef}`;
    dev.sessions([{
      engine: "claude", nativeId: "mode-lead", configDir: "C:/cfg", cwd: "C:/repo",
      title: "主控", state: "idle", liveIn: "nexbot", sendVia: "terminal", terminal: "hc://mode-lead", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f.app.cliHub.isSessionsSynced(dev.id), "device synced");

    const started = await dev.teamCall(leadRef, "start", {
      agent: "agy", title: "长任务实现", body: "开始实现",
    });
    expect(started.ok).toBe(true);
    const runId = String(started.data.runId);
    const workerRef = dev.started[0]!.ref as CliSessionRef;
    const workerNativeId = workerRef.slice("agy:".length);
    const workerKey = `${dev.id}:${workerRef}`;
    const workerRow = f.app.store.get("SELECT id FROM cli_team_workers WHERE run_id=? AND name='agy-1'", runId)!;
    const workerRecipient = `worker:${String(workerRow.id)}`;

    // Wait for initial task delivery, then put worker into `running`.
    await until(() => dev.sentTexts.some((entry) => entry.ref === workerRef), "initial task delivered");
    const setWorkerState = async (state: "running" | "idle" | "waiting" | "stopped") => {
      dev.sessions([{
        engine: "agy", nativeId: workerNativeId, configDir: "C:/cfg", cwd: "C:/repo",
        title: "长任务实现", state, liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
      }]);
      await until(() => f.app.cliHub.session(workerKey)?.state === state, `worker ${state}`);
    };
    await setWorkerState("running");

    // 1. Direct steer delivers immediately to a running worker via `op: "steer"` without waiting for idle.
    const steerOk = await dev.teamCall(leadRef, "send", { worker: "agy-1", mode: "steer", body: "立刻改为策略 B" });
    expect(steerOk).toMatchObject({ ok: true, data: { mode: "steer", delivered: true } });
    expect(dev.steeredTexts.some((entry) => entry.ref === workerRef && entry.text.includes("立刻改为策略 B"))).toBe(true);
    expect(f.app.store.get("SELECT status, hold_reason FROM cli_team_mail WHERE id=?", String(steerOk.data.mailId)))
      .toEqual({ status: "delivered", hold_reason: null });

    // 2. Steer rejects explicitly (NEVER silently queues) when target is waiting/stopped/offline or device rejects steer.
    const baseOnOp = dev.onOp;
    dev.onOp = (message) => {
      if (message.op === "steer") return { ok: false, error: { code: "turn_changed", message: "turn ended" } };
      return baseOnOp(message);
    };
    const steerRejected = await dev.teamCall(leadRef, "send", { worker: "agy-1", mode: "steer", body: "被设备拒绝的引导" });
    expect(steerRejected.ok).toBe(false);
    expect(String(steerRejected.error)).toContain("消息未入队");
    expect(Number(f.app.store.get("SELECT COUNT(*) n FROM cli_team_mail WHERE run_id=? AND recipient=? AND status IN ('pending','queued')", runId, workerRecipient)?.n ?? 0)).toBe(0);
    expect(Number(f.app.store.get("SELECT COUNT(*) n FROM cli_agent_outbox WHERE session_key=? AND status IN ('pending','failed')", workerKey)?.n ?? 0)).toBe(0);
    dev.onOp = baseOnOp;

    await setWorkerState("waiting");
    const steerWaiting = await dev.teamCall(leadRef, "send", { worker: "agy-1", mode: "steer", body: "等待中的引导" });
    expect(steerWaiting.ok).toBe(false);
    expect(String(steerWaiting.error)).toContain("等待确认");
    expect(Number(f.app.store.get("SELECT COUNT(*) n FROM cli_team_mail WHERE run_id=? AND recipient=? AND status IN ('pending','queued')", runId, workerRecipient)?.n ?? 0)).toBe(0);

    await setWorkerState("stopped");
    const steerStopped = await dev.teamCall(leadRef, "send", { worker: "agy-1", mode: "steer", body: "已停止的引导" });
    expect(steerStopped.ok).toBe(false);
    expect(String(steerStopped.error)).toContain("已停止");

    await setWorkerState("running");

    // 3. Queue mode stays pending past 10 minutes (no held/timeout), enforces per-recipient bound, and delivers on idle.
    const teams = f.app.cliTeams as unknown as { maxPendingPerRecipient: number };
    expect(teams.maxPendingPerRecipient).toBe(10);
    teams.maxPendingPerRecipient = 2;

    const q1 = await dev.teamCall(leadRef, "send", { worker: "agy-1", mode: "queue", body: "排队补充 1" });
    expect(q1).toMatchObject({ ok: true, data: { mode: "queue", queued: 1, queueLimit: 2 } });
    const q2 = await dev.teamCall(leadRef, "send", { worker: "agy-1", body: "排队补充 2" });
    expect(q2).toMatchObject({ ok: true, data: { mode: "queue", queued: 2, queueLimit: 2 } });

    // Backdate both queued mails by 20 minutes (> maxHoldMs): MUST stay `pending` with NO `heldCount`.
    f.app.store.run("UPDATE cli_team_mail SET created_at=? WHERE id IN (?, ?)", Date.now() - 20 * 60_000, String(q1.data.mailId), String(q2.data.mailId));
    f.app.cliTeams.scheduleDeliveryScan(0);
    await wait(80);
    expect(f.app.store.get("SELECT status, hold_reason FROM cli_team_mail WHERE id=?", String(q1.data.mailId)))
      .toEqual({ status: "pending", hold_reason: null });
    expect(f.app.cliTeams.runView(runId)?.heldCount).toBeUndefined();
    const statusWhileQueued = await dev.teamCall(leadRef, "status");
    expect(statusWhileQueued.text).toContain("待投递队列=2/2");

    // 3rd queued message hits bounded queue limit and is rejected explicitly.
    const qOverflow = await dev.teamCall(leadRef, "send", { worker: "agy-1", mode: "queue", body: "超限消息 3" });
    expect(qOverflow.ok).toBe(false);
    expect(String(qOverflow.error)).toContain("待投递协作消息队列已满（2/2 条）");

    // Steer while workspace automation is paused is rejected explicitly without queueing.
    f.app.cliHub.setAutomationPaused(OWNER, true);
    const steerPaused = await dev.teamCall(leadRef, "send", { worker: "agy-1", mode: "steer", body: "暂停时引导" });
    expect(steerPaused.ok).toBe(false);
    expect(String(steerPaused.error)).toContain("当前自动化已暂停");
    f.app.cliHub.setAutomationPaused(OWNER, false);

    // Steer on an idle worker with existing queued mail must fail explicitly instead of bypassing the queue.
    const manualQ = await f.app.cliWorkbench.submit("owner-session", workerKey, {
      text: "人工排队", delivery: "queue", clientMessageId: "w-q-hold", requestId: "w-q-hold",
    });
    await f.app.cliWorkbench.stop("owner-session", workerKey);
    await setWorkerState("idle");
    const steerIdleBlocked = await dev.teamCall(leadRef, "send", { worker: "agy-1", mode: "steer", body: "空闲有排队时引导" });
    expect(steerIdleBlocked.ok).toBe(false);
    expect(String(steerIdleBlocked.error)).toContain("已有排队消息待处理");
    expect(Number(f.app.store.get("SELECT COUNT(*) n FROM cli_team_mail WHERE run_id=? AND recipient=? AND status IN ('pending','queued')", runId, workerRecipient)?.n ?? 0)).toBe(2);

    // Each structured send starts a turn. The next mail can drain when the worker returns to idle.
    f.app.cliWorkbench.withdrawEntry({ entryId: manualQ.messageId, expectedVersion: manualQ.version });
    f.app.cliWorkbench.resume("owner-session", workerKey);
    f.app.cliTeams.scheduleDeliveryScan(0);
    await until(
      () => f.app.store.get("SELECT status FROM cli_team_mail WHERE id=?", String(q1.data.mailId))?.status === "delivered",
      "first queued mail delivered",
    );
    await setWorkerState("running");
    await setWorkerState("idle");
    await until(
      () => f.app.store.get("SELECT status FROM cli_team_mail WHERE id=?", String(q2.data.mailId))?.status === "delivered",
      "queued mails delivered on idle",
    );
    expect(dev.sentTexts.some((entry) => entry.ref === workerRef && entry.text.includes("排队补充 1"))).toBe(true);
    expect(dev.sentTexts.some((entry) => entry.ref === workerRef && entry.text.includes("排队补充 2"))).toBe(true);

    // 4. Steer on an idle worker with an empty queue delivers directly and reopens follow-up after report.
    const reported = await dev.teamCall(workerRef, "report", { outcome: "succeeded", brief: "第一轮完成", body: "正文" });
    expect(reported.ok).toBe(true);
    await until(() => f.app.store.get("SELECT status FROM cli_team_mail WHERE id=?", String(reported.data.mailId))?.status === "delivered", "report delivered");

    const steerIdle = await dev.teamCall(leadRef, "send", { worker: "agy-1", mode: "steer", body: "空闲直投跟进" });
    expect(steerIdle).toMatchObject({ ok: true, data: { mode: "steer", delivered: true, followUp: true } });
    const steerRound2AssignId = String(steerIdle.data?.assignmentId ?? "");
    expect(steerRound2AssignId).toBeTruthy();
    expect(dev.sentTexts.some((entry) => entry.ref === workerRef && entry.text.includes("空闲直投跟进") && entry.text.includes(`--assignment ${steerRound2AssignId}`))).toBe(true);

    // 5. Worker -> lead bounded queue rejects overflow cleanly (including atomic rollback on report) and recovers once lead drains.
    const setLeadState = async (state: "running" | "idle") => {
      dev.sessions([{
        engine: "claude", nativeId: "mode-lead", configDir: "C:/cfg", cwd: "C:/repo",
        title: "主控", state, liveIn: "nexbot", sendVia: "terminal", terminal: "hc://mode-lead", lastActivityAt: Date.now(),
      }]);
      await until(() => f.app.cliHub.session(leadKey)?.state === state, `lead ${state}`);
    };
    await setLeadState("running");

    expect((await dev.teamCall(workerRef, "ask", { text: "缺指派编号会被拒绝" })).ok).toBe(false);
    expect((await dev.teamCall(workerRef, "ask", { assignmentId: steerRound2AssignId, text: "问题 1" })).ok).toBe(true);
    expect((await dev.teamCall(workerRef, "ask", { assignmentId: steerRound2AssignId, text: "问题 2" })).ok).toBe(true);
    const askOverflow = await dev.teamCall(workerRef, "ask", { assignmentId: steerRound2AssignId, text: "问题 3" });
    expect(askOverflow.ok).toBe(false);
    expect(String(askOverflow.error)).toContain("待投递协作消息队列已满（2/2 条）");

    // Report while lead queue is full rejects atomically without settling the worker's dispatch.
    const reportOverflow = await dev.teamCall(workerRef, "report", { outcome: "succeeded", assignmentId: steerRound2AssignId, brief: "满队列汇报", body: "正文" });
    expect(reportOverflow.ok).toBe(false);
    expect(String(reportOverflow.error)).toContain("待投递协作消息队列已满（2/2 条）");
    expect(f.app.store.get("SELECT status FROM cli_team_dispatches WHERE worker_id=? ORDER BY created_at DESC LIMIT 1", String(workerRow.id))?.status).toBe("running");

    // Once lead becomes idle and drains pending mails, the worker can report normally.
    await setLeadState("idle");
    await until(() => dev.sentTexts.some((entry) => entry.ref === leadRef && entry.text.includes("问题 1")), "first question delivered");
    await setLeadState("running");
    await setLeadState("idle");
    await until(
      () => Number(f.app.store.get("SELECT COUNT(*) n FROM cli_team_mail WHERE run_id=? AND recipient='lead' AND status IN ('pending','queued')", runId)?.n ?? 0) === 0,
      "lead queue drained",
    );
    expect(dev.sentTexts.some((entry) => entry.ref === leadRef && entry.text.includes("问题 2"))).toBe(true);
    const reportAfterDrain = await dev.teamCall(workerRef, "report", { outcome: "succeeded", assignmentId: steerRound2AssignId, brief: "清空后汇报", body: "正文" });
    expect(reportAfterDrain.ok).toBe(true);
  });

  it("survives real Core restart with late-arriving syncProtocol=2 device, incomplete first snapshot, and pre-sync gating", async () => {
    const f1 = await fixture({ graceMs: 0, opTimeoutMs: 2000 });
    const dev1 = await connectDevice(f1, "Restart Host");
    const pair = { deviceId: dev1.id, token: dev1.token };
    const leadRef: CliSessionRef = "agy:restart-lead";
    const leadKey = `${dev1.id}:${leadRef}`;
    dev1.sessions([{
      engine: "agy", nativeId: "restart-lead", configDir: "C:/cfg", cwd: "C:/repo",
      title: "重启续跑主控", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f1.app.cliHub.isSessionsSynced(dev1.id), "initial sync");

    const started = await dev1.teamCall(leadRef, "start", { agent: "agy", title: "长运行工人", body: "持续执行" }, "req-restart-start-1");
    expect(started.ok).toBe(true);
    const runId = String(started.data.runId);
    const workerRef = dev1.started[0]!.ref as CliSessionRef;
    const workerNativeId = workerRef.slice("agy:".length);
    const workerKey = `${dev1.id}:${workerRef}`;
    await until(() => dev1.sentTexts.some((entry) => entry.ref === workerRef), "task delivered before restart");

    // Start two more active workers so we also verify explicit `removes` and actual termination closing,
    // plus an ordinary non-worker session to verify ordinary orphan cleanup is unchanged.
    const startedExplicit = await dev1.teamCall(leadRef, "start", { agent: "agy", title: "显式移除工人", body: "显式移除测试" });
    expect(startedExplicit.ok).toBe(true);
    const explicitRemoveRef = dev1.started[1]!.ref as CliSessionRef;
    const explicitRemoveNativeId = explicitRemoveRef.slice("agy:".length);
    const explicitRemoveKey = `${dev1.id}:${explicitRemoveRef}`;

    const startedStop = await dev1.teamCall(leadRef, "start", { agent: "agy", title: "终止收尾工人", body: "终止收尾测试" });
    expect(startedStop.ok).toBe(true);
    const stopWorkerRef = dev1.started[2]!.ref as CliSessionRef;
    const stopWorkerNativeId = stopWorkerRef.slice("agy:".length);
    const stopWorkerKey = `${dev1.id}:${stopWorkerRef}`;

    const ordinaryRef: CliSessionRef = "agy:ordinary-restart-s";
    const ordinaryKey = `${dev1.id}:${ordinaryRef}`;

    // Put workers in `running` and seed pre-restart pending approvals:
    // - live device approval on `agy-1` & `agy-3` (should survive implicit syncProtocol=2 omission for relink)
    // - live device approval on `agy-2` (explicitly removed during sync -> MUST close as `gone`)
    // - Core internal sensitive card on `agy-1` (`nexbot:secret:confirm` -> MUST close immediately as `gone`)
    // - already-resolved card on `agy-1` (MUST NEVER reopen on stale relink)
    // - ordinary non-worker session approval (MUST close immediately as `gone`)
    dev1.sessions([
      { engine: "agy", nativeId: "restart-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "重启续跑主控", state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: workerNativeId, configDir: "C:/cfg", cwd: "C:/repo", title: "长运行工人", state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: explicitRemoveNativeId, configDir: "C:/cfg", cwd: "C:/repo", title: "显式移除工人", state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: stopWorkerNativeId, configDir: "C:/cfg", cwd: "C:/repo", title: "终止收尾工人", state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: "ordinary-restart-s", configDir: "C:/cfg", cwd: "C:/repo", title: "普通会话", state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
    ], { full: true });
    await until(() => f1.app.cliHub.session(workerKey)?.state === "running" && f1.app.cliHub.session(ordinaryKey)?.state === "running", "sessions running before restart");

    dev1.send({ type: "cli.request", ref: workerRef, id: "perm-worker-before-restart", kind: "permission", tool: "Bash", summary: "重启前工人待审批", expiresAt: Date.now() + 180_000 });
    dev1.send({ type: "cli.request", ref: workerRef, id: "perm-worker-already-resolved", kind: "permission", tool: "Bash", summary: "重启前已结束审批", expiresAt: Date.now() + 180_000 });
    dev1.send({ type: "cli.request", ref: explicitRemoveRef, id: "perm-explicit-remove", kind: "permission", tool: "Bash", summary: "显式移除工人审批", expiresAt: Date.now() + 180_000 });
    dev1.send({ type: "cli.request", ref: stopWorkerRef, id: "perm-worker-stop-after-restart", kind: "permission", tool: "Bash", summary: "终止收尾工人审批", expiresAt: Date.now() + 180_000 });
    dev1.send({ type: "cli.request", ref: ordinaryRef, id: "perm-ordinary-1", kind: "permission", tool: "Bash", summary: "普通会话审批", expiresAt: Date.now() + 180_000 });
    await until(() => f1.app.cliHub.requests(workerKey, { includeHidden: true }).some((r) => r.id === "perm-worker-already-resolved"), "worker approvals stored");
    await until(() => f1.app.cliHub.requests(explicitRemoveKey, { includeHidden: true }).some((r) => r.id === "perm-explicit-remove"), "explicit-remove approval stored");
    await until(() => f1.app.cliHub.requests(stopWorkerKey, { includeHidden: true }).some((r) => r.id === "perm-worker-stop-after-restart"), "stop-worker approval stored");
    await until(() => f1.app.cliHub.requests(ordinaryKey).some((r) => r.id === "perm-ordinary-1"), "ordinary approval stored");

    dev1.send({ type: "cli.request.resolved", id: "perm-worker-already-resolved", by: "terminal" });
    await until(() => f1.app.store.get("SELECT status FROM cli_agent_requests WHERE id='perm-worker-already-resolved'")?.status === "resolved", "already-resolved closed");
    const coreSecretId = f1.app.cliHub.addCoreRequest(workerKey, {
      kind: "permission",
      tool: "nexbot:secret:confirm",
      summary: "Core 内部密钥确认",
      expiresAt: Date.now() + 180_000,
    });
    expect(coreSecretId).toBeTruthy();

    await dev1.disconnect();
    await f1.close();

    // Boot Core #2 on the exact same root & encryption key.
    const f2 = await fixture({ graceMs: 0, opTimeoutMs: 2000 }, { root: f1.root, key: f1.key });
    (f2.app.cliTeams as unknown as { stoppedGraceMs: number }).stoppedGraceMs = 40;
    // A surviving approval is visible to the user after restart, while the dispatch stays running.
    const expectWaitingWorker = () => {
      const worker = f2.app.cliTeams.runView(runId)?.workers.find((w) => w.name === "agy-1");
      expect(worker).toMatchObject({ status: "waiting", pendingRequest: { id: "perm-worker-before-restart" } });
      expect(f2.app.store.get("SELECT status FROM cli_team_dispatches WHERE worker_id=?", worker!.id)?.status).toBe("running");
    };
    expectWaitingWorker();
    const reviewCalls: string[] = [];
    const createdCalls: string[] = [];
    f2.app.cliHub.reviewPermission = (req) => {
      reviewCalls.push(req.id);
      return false;
    };
    cleanups.push(f2.app.cliHub.onRequestCreated((req) => createdCalls.push(req.id)));
    // Existing notices can close during sync. Compare IDs across all states to catch duplicate notices.
    const leadApprovalNotices = () => f2.app.store.all(
      "SELECT id FROM cli_team_mail WHERE run_id=? AND recipient='lead' AND type='notice' ORDER BY seq", runId,
    );
    const noticesAtBoot = leadApprovalNotices();

    // Late-arriving device reconnects using syncProtocol=2; hold `dcp.sync.done` so `isDeviceSyncing === true`.
    const dev2 = await connectDevice(f2, "Restart Host", CAP.features, "win32", {}, { existingPair: pair, syncProtocol: 2 });
    const dcpReconcile = await until(() => dev2.msgs.find((m) => m.type === "reconcile"), "dcp reconcile");
    const cliResync = await until(() => dev2.msgs.find((m) => m.type === "cli.resync"), "cli resync");
    expect(f2.app.cliHub.isDeviceSyncing(dev2.id)).toBe(true);

    // Seed an overdue approval on `agy-1` right before the omitted snapshot to verify expired cards still close as `expired/timeout`.
    f2.app.store.insert("cli_agent_requests", {
      id: "perm-worker-overdue-sync", session_key: workerKey, kind: "permission", tool: "Bash",
      summary_json: f2.app.store.encrypt(JSON.stringify({ summary: "同步期间已过期" })),
      options_json: null, status: "pending", decided_by: null, decision_json: null,
      created_at: Date.now() - 30_000, expires_at: Date.now() - 1000,
    });

    // Before first full session snapshot, managed AGY lead (volatile `sendVia` absent) gets explicit retryable error
    // instead of a permanent unauthorized refusal or burning its `requestId` receipt.
    const preSyncStatus = await dev2.teamCall(leadRef, "send", { worker: "agy-1", body: "同步前重发" }, "req-presync-send-1");
    expect(preSyncStatus.ok).toBe(false);
    expect(preSyncStatus.data?.retryable).toBe(true);
    expect(
      f2.app.store.get("SELECT 1 FROM cli_team_call_receipts WHERE caller_key=? AND request_id='req-presync-send-1'", leadKey),
    ).toBeUndefined();

    // Emit an incomplete/transiently-stopped snapshot while syncProtocol=2 is still syncing:
    // waiting past `stoppedGraceMs` MUST NOT falsely fail the still-running worker!
    dev2.send({ type: "cli.reconcile.page.done", syncRoundId: cliResync.syncRoundId, batchId: cliResync.batchId });
    dev2.sessions([
      { engine: "agy", nativeId: "restart-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "重启续跑主控", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: workerNativeId, configDir: "C:/cfg", cwd: "C:/repo", title: "长运行工人", state: "stopped", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: explicitRemoveNativeId, configDir: "C:/cfg", cwd: "C:/repo", title: "显式移除工人", state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: stopWorkerNativeId, configDir: "C:/cfg", cwd: "C:/repo", title: "终止收尾工人", state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: "ordinary-restart-s", configDir: "C:/cfg", cwd: "C:/repo", title: "普通会话", state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
    ], { full: true });
    await wait(90);
    expect(f2.app.cliTeams.runView(runId)?.workers.find((w) => w.name === "agy-1")?.status).not.toBe("failed");

    // The handshake temporarily omits all three workers. The device then
    // explicitly removes agy-2 when the cached session row is already gone.
    // - active workers' live device approvals (`agy-1`, `agy-3`) stay `pending` for post-`synced` relink;
    // - explicit remove (`agy-2`), ordinary session (`ordinary-s`), Core sensitive card (`nexbot:secret:confirm`), and overdue card close immediately!
    dev2.sessions([
      { engine: "agy", nativeId: "restart-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "重启续跑主控", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
    ], { full: true });
    await until(() => !f2.app.cliHub.session(explicitRemoveKey), "worker missing from initial list");
    expect(f2.app.store.get("SELECT status FROM cli_agent_requests WHERE id='perm-explicit-remove'")?.status).toBe("pending");
    dev2.sessions([], { removes: [explicitRemoveRef] });
    await until(() => f2.app.store.get("SELECT status FROM cli_agent_requests WHERE id='perm-explicit-remove'")?.status === "resolved", "explicit remove closed");
    expect(f2.app.store.get("SELECT status, decided_by FROM cli_agent_requests WHERE id='perm-explicit-remove'")).toEqual({ status: "resolved", decided_by: "gone" });
    expect(f2.app.store.get("SELECT status, decided_by FROM cli_agent_requests WHERE id='perm-ordinary-1'")).toEqual({ status: "resolved", decided_by: "gone" });
    expect(f2.app.store.get("SELECT status, decided_by FROM cli_agent_requests WHERE id=?", coreSecretId)).toEqual({ status: "resolved", decided_by: "gone" });
    expect(f2.app.store.get("SELECT status, decided_by FROM cli_agent_requests WHERE id='perm-worker-overdue-sync'")).toEqual({ status: "expired", decided_by: "timeout" });
    expect(f2.app.store.get("SELECT status FROM cli_agent_requests WHERE id='perm-worker-before-restart'")?.status).toBe("pending");
    expect(f2.app.store.get("SELECT status FROM cli_agent_requests WHERE id='perm-worker-stop-after-restart'")?.status).toBe("pending");

    dev2.send({ type: "cli.sync.done", syncRoundId: cliResync.syncRoundId });
    dev2.send({ type: "dcp.sync.done", syncRoundId: dcpReconcile.syncRoundId, batchId: dcpReconcile.batchId });
    await until(() => !f2.app.cliHub.isDeviceSyncing(dev2.id), "sync completed");
    await wait(60);
    expectWaitingWorker();

    // Simulate device `markSynced()` -> `relinkPendingRequests()` re-sending the original pending ID and a stale closed ID:
    // live card stays pending (no duplicate, no re-review, no auto-approve), closed card stays closed!
    dev2.send({ type: "cli.request", ref: workerRef, id: "perm-worker-before-restart", kind: "permission", tool: "Bash", summary: "重启前工人待审批", expiresAt: Date.now() + 180_000 });
    dev2.send({ type: "cli.request", ref: workerRef, id: "perm-worker-already-resolved", kind: "permission", tool: "Bash", summary: "重启前已结束审批", expiresAt: Date.now() + 180_000 });
    await wait(50);
    expect(f2.app.cliHub.requests(workerKey).map((r) => r.id)).toEqual(["perm-worker-before-restart"]);
    expect(f2.app.store.get("SELECT status FROM cli_agent_requests WHERE id='perm-worker-already-resolved'")?.status).toBe("resolved");
    expect(reviewCalls).toEqual([]);
    expect(createdCalls).toEqual([]);
    expect(leadApprovalNotices()).toEqual(noticesAtBoot);
    expect(dev2.msgs.filter((m) => m.type === "cli.op" && m.op === "answer")).toHaveLength(0);

    // Repeated reconnect (`dev2` -> `dev3`, syncProtocol=2) omitting `agy-1` & `agy-3` again during handshake
    // (now exercising the orphan-check path since `cli_agent_sessions` has no cached rows for them!):
    await dev2.disconnect();
    await until(() => !f2.app.cliHub.isDeviceOnline(dev2.id), "dev2 offline");
    const dev3 = await connectDevice(f2, "Restart Host", CAP.features, "win32", {}, { existingPair: pair, syncProtocol: 2 });
    const answerOps3: Array<Record<string, any>> = [];
    const baseDev3OnOp = dev3.onOp;
    dev3.onOp = (message) => {
      if (message.op === "answer") {
        answerOps3.push(message.args);
        return { ok: true, result: { outcome: "ok" } };
      }
      return baseDev3OnOp(message);
    };
    const dcpReconcile3 = await until(() => dev3.msgs.find((m) => m.type === "reconcile"), "dcp reconcile 3");
    const cliResync3 = await until(() => dev3.msgs.find((m) => m.type === "cli.resync"), "cli resync 3");
    dev3.send({ type: "cli.reconcile.page.done", syncRoundId: cliResync3.syncRoundId, batchId: cliResync3.batchId });
    dev3.sessions([
      { engine: "agy", nativeId: "restart-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "重启续跑主控", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
    ], { full: true });
    dev3.send({ type: "cli.sync.done", syncRoundId: cliResync3.syncRoundId });
    dev3.send({ type: "dcp.sync.done", syncRoundId: dcpReconcile3.syncRoundId, batchId: dcpReconcile3.batchId });
    await until(() => !f2.app.cliHub.isDeviceSyncing(dev3.id), "dev3 synced");

    // Re-send original IDs after repeated reconnect: still pending, no duplicate review, no auto-approve.
    dev3.send({ type: "cli.request", ref: workerRef, id: "perm-worker-before-restart", kind: "permission", tool: "Bash", summary: "重启前工人待审批", expiresAt: Date.now() + 180_000 });
    dev3.send({ type: "cli.request", ref: stopWorkerRef, id: "perm-worker-stop-after-restart", kind: "permission", tool: "Bash", summary: "终止收尾工人审批", expiresAt: Date.now() + 180_000 });
    await wait(50);
    expect(f2.app.cliHub.requests(workerKey).map((r) => r.id)).toEqual(["perm-worker-before-restart"]);
    expect(f2.app.cliHub.requests(stopWorkerKey).map((r) => r.id)).toEqual(["perm-worker-stop-after-restart"]);
    expect(reviewCalls).toEqual([]);
    expect(createdCalls).toEqual([]);
    expect(answerOps3).toHaveLength(0);

    // Actual termination closing on `agy-2` and `agy-3`: stopping `agy-3` closes its pending card & interrupts `agy-3`,
    // and a stale re-announcement with the same ID can NEVER reopen it.
    expect((await dev3.teamCall(leadRef, "stop", { worker: "agy-2", reason: "清理已移除工人" })).ok).toBe(true);
    expect((await dev3.teamCall(leadRef, "stop", { worker: "agy-3", reason: "实际终止收尾" })).ok).toBe(true);
    await until(() => dev3.interruptedRefs.includes(stopWorkerRef), "agy-3 interrupted on stop");
    await until(() => answerOps3.some((a) => a.id === "perm-worker-stop-after-restart" && a.decision === "deny"), "agy-3 approval denied on stop");
    expect(answerOps3).toMatchObject([{ id: "perm-worker-stop-after-restart", decision: "deny" }]);
    expect(dev3.interruptedRefs.filter((ref) => ref === stopWorkerRef)).toHaveLength(1);
    expect(f2.app.cliHub.requests(stopWorkerKey)).toHaveLength(0);
    dev3.send({ type: "cli.request", ref: stopWorkerRef, id: "perm-worker-stop-after-restart", kind: "permission", tool: "Bash", summary: "终止后陈旧重发", expiresAt: Date.now() + 180_000 });
    await wait(40);
    expect(f2.app.cliHub.requests(stopWorkerKey)).toHaveLength(0);
    expect(reviewCalls).toEqual([]);

    // `agy-1` reappears live on `dev3`; user answers the survived approval card, worker completes its report, and lead finishes cleanly.
    dev3.sessions([
      { engine: "agy", nativeId: workerNativeId, configDir: "C:/cfg", cwd: "C:/repo", title: "长运行工人", state: "waiting", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
    ]);
    await until(() => f2.app.cliHub.session(workerKey)?.state === "waiting", "agy-1 reappeared");
    expect(f2.app.cliHub.requests(workerKey).map((r) => r.id)).toEqual(["perm-worker-before-restart"]);
    expect((await f2.call("cli-agents/answer", { id: "perm-worker-before-restart", decision: "allow" })).status).toBe(200);
    expect(answerOps3.some((a) => a.id === "perm-worker-before-restart" && a.decision === "allow")).toBe(true);

    dev3.sessions([
      { engine: "agy", nativeId: workerNativeId, configDir: "C:/cfg", cwd: "C:/repo", title: "长运行工人", state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
    ]);
    await until(() => f2.app.cliTeams.runView(runId)?.workers.find((w) => w.name === "agy-1")?.status === "running", "worker running after approval");
    const rep = await dev3.teamCall(workerRef, "report", { outcome: "succeeded", brief: "重启后继续完成", body: "完整结果" }, "req-restart-report-1");
    expect(rep.ok).toBe(true);
    await until(() => dev3.sentTexts.some((entry) => entry.ref === leadRef && entry.text.includes("完整结果")), "report delivered to lead");
    expect((await dev3.teamCall(leadRef, "done", { body: "重启续跑收尾" }, "req-restart-done-1")).ok).toBe(true);
  });

  it("converges deferred sync-absence worker approvals on syncing stop, post-sync full omission, grace expiry, and credential revocation", async () => {
    const f1 = await fixture({ graceMs: 0, opTimeoutMs: 2000 });
    const dev1 = await connectDevice(f1, "Sync Grace Host");
    const pair = { deviceId: dev1.id, token: dev1.token };
    const leadRef: CliSessionRef = "agy:grace-lead";
    // Keep approval notices queued so disconnect cannot cut off a lead send receipt mid-flight.
    dev1.sessions([{
      engine: "agy", nativeId: "grace-lead", configDir: "C:/cfg", cwd: "C:/repo",
      title: "收敛测试主控", state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f1.app.cliHub.isSessionsSynced(dev1.id), "initial sync");

    const s1 = await dev1.teamCall(leadRef, "start", { agent: "agy", title: "到期收敛工人", body: "任务1" });
    const s2 = await dev1.teamCall(leadRef, "start", { agent: "agy", title: "同步后缺席工人", body: "任务2" });
    const s3 = await dev1.teamCall(leadRef, "start", { agent: "agy", title: "同步中停止工人", body: "任务3" });
    const s4 = await dev1.teamCall(leadRef, "start", { agent: "agy", title: "凭据撤销工人", body: "任务4" });
    expect(s1.ok && s2.ok && s3.ok && s4.ok).toBe(true);
    const runId = String(s1.data.runId);
    const [w1Ref, w2Ref, w3Ref, w4Ref] = dev1.started.map((s) => s.ref as CliSessionRef);
    const [w1Nat, , , w4Nat] = [w1Ref, w2Ref, w3Ref, w4Ref].map((r) => r.slice("agy:".length));
    const [w1Key, w2Key, w3Key, w4Key] = [w1Ref, w2Ref, w3Ref, w4Ref].map((r) => `${dev1.id}:${r}`);
    await until(() => f1.app.store.get(
      "SELECT COUNT(*) n FROM cli_team_mail WHERE run_id=? AND type='task' AND status='delivered'", runId,
    )?.n === 4, "all four tasks delivered before approval requests");

    dev1.send({ type: "cli.request", ref: w1Ref, id: "perm-grace-expire", kind: "permission", tool: "Bash", summary: "超时收敛", expiresAt: Date.now() + 180_000 });
    dev1.send({ type: "cli.request", ref: w2Ref, id: "perm-post-sync-full", kind: "permission", tool: "Bash", summary: "同步后权威快照缺席", expiresAt: Date.now() + 180_000 });
    dev1.send({ type: "cli.request", ref: w3Ref, id: "perm-stop-while-syncing", kind: "permission", tool: "Bash", summary: "同步中真实停止", expiresAt: Date.now() + 180_000 });
    dev1.send({ type: "cli.request", ref: w4Ref, id: "perm-cred-revoke", kind: "permission", tool: "Bash", summary: "凭据撤销关闭", expiresAt: Date.now() + 180_000 });
    await until(() =>
      f1.app.cliHub.requests(w1Key, { includeHidden: true }).some((r) => r.id === "perm-grace-expire") &&
      f1.app.cliHub.requests(w2Key, { includeHidden: true }).some((r) => r.id === "perm-post-sync-full") &&
      f1.app.cliHub.requests(w3Key, { includeHidden: true }).some((r) => r.id === "perm-stop-while-syncing") &&
      f1.app.cliHub.requests(w4Key, { includeHidden: true }).some((r) => r.id === "perm-cred-revoke"),
      "all 4 approvals stored",
    );

    await dev1.disconnect();
    await f1.close();

    // Restart Core with short bounded `syncAbsenceGraceMs` to deterministically test expiry convergence.
    const f2 = await fixture({ graceMs: 0, opTimeoutMs: 2000, syncAbsenceGraceMs: 250 }, { root: f1.root, key: f1.key });
    const dev2 = await connectDevice(f2, "Sync Grace Host", CAP.features, "win32", {}, { existingPair: pair, syncProtocol: 2 });
    const dcpReconcile2 = await until(() => dev2.msgs.find((m) => m.type === "reconcile"), "dcp reconcile 2");
    const cliResync2 = await until(() => dev2.msgs.find((m) => m.type === "cli.resync"), "cli resync 2");
    dev2.send({ type: "cli.reconcile.page.done", syncRoundId: cliResync2.syncRoundId, batchId: cliResync2.batchId });

    // Implicitly omit all 4 active workers during syncProtocol=2 handshake -> all 4 device approvals stay pending.
    dev2.sessions([
      { engine: "agy", nativeId: "grace-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "收敛测试主控", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
    ], { full: true });
    await until(() => f2.app.cliHub.isSessionsSynced(dev2.id), "dev2 full snapshot processed");
    expect(f2.app.cliHub.requests().map((r) => r.id).sort()).toEqual([
      "perm-cred-revoke",
      "perm-grace-expire",
      "perm-post-sync-full",
      "perm-stop-while-syncing",
    ]);

    // 1. Real termination while STILL syncing (`answer` is blocked by sync gate) converges deferred card immediately via `flushSyncAbsenceGrace`.
    await f2.app.cliTeams.stopWorkerByUser(OWNER, runId, "agy-3");
    expect(f2.app.store.get("SELECT status, decided_by FROM cli_agent_requests WHERE id='perm-stop-while-syncing'")).toEqual({ status: "resolved", decided_by: "gone" });

    // Finish sync -> re-arms bounded grace timer for remaining deferred workers.
    dev2.send({ type: "cli.sync.done", syncRoundId: cliResync2.syncRoundId });
    dev2.send({ type: "dcp.sync.done", syncRoundId: dcpReconcile2.syncRoundId, batchId: dcpReconcile2.batchId });
    await until(() => !f2.app.cliHub.isDeviceSyncing(dev2.id), "dev2 synced");

    // 2. Post-sync authoritative `full: true` restores `agy-1` & `agy-4` and omits `agy-2` -> `agy-2`'s card closes IMMEDIATELY as `gone`.
    dev2.sessions([
      { engine: "agy", nativeId: "grace-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "收敛测试主控", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: w1Nat, configDir: "C:/cfg", cwd: "C:/repo", title: "到期收敛工人", state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: w4Nat, configDir: "C:/cfg", cwd: "C:/repo", title: "凭据撤销工人", state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
    ], { full: true });
    await until(() => f2.app.store.get("SELECT status FROM cli_agent_requests WHERE id='perm-post-sync-full'")?.status === "resolved", "post-sync full closed agy-2");
    expect(f2.app.store.get("SELECT status, decided_by FROM cli_agent_requests WHERE id='perm-post-sync-full'")).toEqual({ status: "resolved", decided_by: "gone" });
    expect(f2.app.cliHub.requests(w1Key).map((r) => r.id)).toEqual(["perm-grace-expire"]);
    expect(f2.app.cliHub.requests(w4Key).map((r) => r.id)).toEqual(["perm-cred-revoke"]);

    // 3. Fresh syncProtocol=2 reconnect omitting both `agy-1` & `agy-4`: relink ONLY `agy-4`'s card, leave `agy-1` absent & un-relinked.
    //    `agy-1`'s un-relinked card MUST expire cleanly to `resolved/gone` after `syncAbsenceGraceMs`, while relinked `agy-4` stays pending.
    await dev2.disconnect();
    await until(() => !f2.app.cliHub.isDeviceOnline(dev2.id), "dev2 offline");
    const dev3 = await connectDevice(f2, "Sync Grace Host", CAP.features, "win32", {}, { existingPair: pair, syncProtocol: 2 });
    const dcpReconcile3 = await until(() => dev3.msgs.find((m) => m.type === "reconcile"), "dcp reconcile 3");
    const cliResync3 = await until(() => dev3.msgs.find((m) => m.type === "cli.resync"), "cli resync 3");
    dev3.send({ type: "cli.reconcile.page.done", syncRoundId: cliResync3.syncRoundId, batchId: cliResync3.batchId });
    dev3.sessions([
      { engine: "agy", nativeId: "grace-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "收敛测试主控", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
    ], { full: true });
    dev3.send({ type: "cli.sync.done", syncRoundId: cliResync3.syncRoundId });
    dev3.send({ type: "dcp.sync.done", syncRoundId: dcpReconcile3.syncRoundId, batchId: dcpReconcile3.batchId });
    await until(() => !f2.app.cliHub.isDeviceSyncing(dev3.id), "dev3 synced");

    dev3.send({ type: "cli.request", ref: w4Ref, id: "perm-cred-revoke", kind: "permission", tool: "Bash", summary: "凭据撤销关闭", expiresAt: Date.now() + 180_000 });
    await until(() => f2.app.store.get("SELECT status FROM cli_agent_requests WHERE id='perm-grace-expire'")?.status === "resolved", "bounded syncAbsenceGraceMs expired agy-1");
    expect(f2.app.store.get("SELECT status, decided_by FROM cli_agent_requests WHERE id='perm-grace-expire'")).toEqual({ status: "resolved", decided_by: "gone" });
    expect(f2.app.cliHub.requests(w4Key).map((r) => r.id)).toEqual(["perm-cred-revoke"]);

    // 4. Credential supersession/revocation closes remaining pending card immediately as `gone` without reopening.
    expect(f2.app.cliHub.deviceCredentialSuperseded(dev3.id)).toBe(1);
    expect(f2.app.store.get("SELECT status, decided_by FROM cli_agent_requests WHERE id='perm-cred-revoke'")).toEqual({ status: "resolved", decided_by: "gone" });
    expect(f2.app.cliHub.requests()).toHaveLength(0);
  });

  it("reconciles completed, in_progress, and async unknown cli.team.call receipts across real Core restart without duplicate side effects", async () => {
    const f1 = await fixture({ graceMs: 0, opTimeoutMs: 350 });
    const dev1 = await connectDevice(f1, "Receipt Host");
    const pair = { deviceId: dev1.id, token: dev1.token };
    const leadRef: CliSessionRef = "claude:rec-lead";
    dev1.sessions([{
      engine: "claude", nativeId: "rec-lead", configDir: "C:/cfg", cwd: "C:/repo",
      title: "收据核对主控", state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://rec-lead", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f1.app.cliHub.isSessionsSynced(dev1.id), "synced");

    const s1 = await dev1.teamCall(leadRef, "start", { agent: "agy", title: "工人1", body: "任务1" }, "req-rec-start-1");
    expect(s1.ok).toBe(true);
    const runId = String(s1.data.runId);
    const taskId1 = String(s1.data.taskId);
    const w1Ref = dev1.started[0]!.ref as CliSessionRef;
    const w1NativeId = w1Ref.slice("agy:".length);
    const w1Key = `${dev1.id}:${w1Ref}`;
    await until(() => dev1.sentTexts.some((entry) => entry.ref === w1Ref), "w1 task delivered");

    // 1. Worker ask + queue send + report with stable requestIds; then simulate crash-before-finalize on ask & send,
    //    while keeping report `done`, PLUS seed an unprovable `in_progress` receipt with no durable row.
    const askRes = await dev1.teamCall(w1Ref, "ask", { text: "需要确认接口字段" }, "req-rec-ask-1");
    expect(askRes.ok).toBe(true);
    const askMailId = String(askRes.data.mailId);

    const sendRes = await dev1.teamCall(leadRef, "send", { worker: "agy-1", mode: "queue", body: "使用 v2 字段" }, "req-rec-send-q-1");
    expect(sendRes.ok).toBe(true);
    const sendMailId = String(sendRes.data.mailId);
    await until(() => f1.app.store.get("SELECT status FROM cli_team_mail WHERE id=?", sendMailId)?.status === "delivered", "queued send delivered");

    // Put worker running and trigger an uncertain `--steer` whose `cli.reply` is dropped.
    dev1.sessions([{
      engine: "agy", nativeId: w1NativeId, configDir: "C:/cfg", cwd: "C:/repo",
      title: "工人1", state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now(),
    }]);
    await until(() => f1.app.cliHub.session(w1Key)?.state === "running", "w1 running");
    const baseOnOp = dev1.onOp;
    let droppedSteerOpId = "";
    let droppedStartOpId = "";
    let droppedAnswerOpId = "";
    dev1.onOp = (message) => {
      if (message.op === "steer") {
        droppedSteerOpId = String(message.opId);
        return undefined;
      }
      if (message.op === "start") {
        droppedStartOpId = String(message.opId);
        return undefined;
      }
      if (message.op === "answer") {
        droppedAnswerOpId = String(message.opId);
        return undefined;
      }
      return baseOnOp(message);
    };

    const steerUnk = await dev1.teamCall(leadRef, "send", { worker: "agy-1", mode: "steer", body: "实时纠偏" }, "req-rec-steer-1");
    expect(steerUnk).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-rec-steer-1" });
    expect(droppedSteerOpId).toBeTruthy();

    const startUnk = await dev1.teamCall(leadRef, "start", { agent: "agy", title: "工人2", body: "任务2" }, "req-rec-start-unk-2");
    expect(startUnk).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-rec-start-unk-2" });
    expect(droppedStartOpId).toBeTruthy();

    // Worker approval held by lead -> `nex approve` drops reply -> receipt stays `unknown`.
    dev1.send({
      type: "cli.request", ref: w1Ref, id: "perm-unk-1", kind: "permission", tool: "Bash",
      summary: "运行静态检查", expiresAt: Date.now() + 120_000,
    });
    await until(() => f1.app.cliHub.requests(w1Key, { includeHidden: true }).some((r) => r.id === "perm-unk-1"), "perm-unk-1 stored");
    const approveUnk = await dev1.teamCall(leadRef, "approve", { requestId: "perm-unk-1", decision: "allow" }, "req-rec-approve-1");
    expect(approveUnk).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-rec-approve-1" });
    expect(droppedAnswerOpId).toBeTruthy();

    // Worker reports with stable requestId (completed receipt).
    const repRes = await dev1.teamCall(w1Ref, "report", { outcome: "succeeded", taskId: taskId1, brief: "完成1", body: "详情1" }, "req-rec-report-1");
    expect(repRes.ok).toBe(true);
    const repMailId = String(repRes.data.mailId);

    // Simulate crash right before `finalizeReceipt` for `ask` and `send(queue)` + an unprovable `in_progress` call.
    const crashTs = Date.now();
    f1.app.store.run(
      "UPDATE cli_team_call_receipts SET status='in_progress', result_json=NULL WHERE request_id IN ('req-rec-ask-1','req-rec-send-q-1')",
    );
    f1.app.store.run(
      "INSERT INTO cli_team_call_receipts(caller_key,command,request_id,status,result_json,created_at,updated_at) VALUES(?,?,?,'in_progress',NULL,?,?)",
      w1Key, "ask", "req-unprovable-ask-9", crashTs, crashTs,
    );
    const mailCountBeforeRestart = Number(f1.app.store.get("SELECT COUNT(*) c FROM cli_team_mail WHERE run_id=?", runId)?.c ?? 0);

    // Real Core restart!
    await dev1.disconnect();
    await f1.close();
    const f2 = await fixture({ graceMs: 0, opTimeoutMs: 2000 }, { root: f1.root, key: f1.key });

    // `recover()` already ran before listening: provable `in_progress` receipts became `done`, unprovable became `unknown`.
    expect(f2.app.store.get("SELECT status FROM cli_team_call_receipts WHERE request_id='req-rec-ask-1'")?.status).toBe("done");
    expect(f2.app.store.get("SELECT status FROM cli_team_call_receipts WHERE request_id='req-rec-send-q-1'")?.status).toBe("done");
    expect(f2.app.store.get("SELECT status FROM cli_team_call_receipts WHERE request_id='req-unprovable-ask-9'")?.status).toBe("unknown");

    const dev2 = await connectDevice(f2, "Receipt Host", CAP.features, "win32", {}, { existingPair: pair });
    const w2RecoveredRef: CliSessionRef = "agy:w-rec-2";
    dev2.sessions([
      { engine: "claude", nativeId: "rec-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "收据核对主控", state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://rec-lead", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: w1NativeId, configDir: "C:/cfg", cwd: "C:/repo", title: "工人1", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: "w-rec-2", configDir: "C:/cfg", cwd: "C:/repo", title: "工人2", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
    ], { full: true });
    await until(() => f2.app.cliHub.isSessionsSynced(dev2.id), "dev2 synced");

    // Replaying provable reconciled receipts and completed report returns original receipts with ZERO duplicate mails.
    expect(await dev2.teamCall(w1Ref, "ask", { text: "需要确认接口字段" }, "req-rec-ask-1")).toMatchObject({
      ok: true, requestId: "req-rec-ask-1", data: { mailId: askMailId },
    });
    expect(await dev2.teamCall(leadRef, "send", { worker: "agy-1", mode: "queue", body: "使用 v2 字段" }, "req-rec-send-q-1")).toMatchObject({
      ok: true, requestId: "req-rec-send-q-1", data: { mailId: sendMailId },
    });
    expect(await dev2.teamCall(w1Ref, "report", { outcome: "succeeded", taskId: taskId1, brief: "完成1", body: "详情1" }, "req-rec-report-1")).toMatchObject({
      ok: true, requestId: "req-rec-report-1", data: { mailId: repMailId, outcome: "succeeded" },
    });
    // Unprovable receipt stays explicit `unknown` and NEVER executes a second ask.
    expect(await dev2.teamCall(w1Ref, "ask", { text: "未知提问" }, "req-unprovable-ask-9")).toMatchObject({
      ok: false, status: "unknown", uncertain: true, requestId: "req-unprovable-ask-9",
    });
    expect(Number(f2.app.store.get("SELECT COUNT(*) c FROM cli_team_mail WHERE run_id=?", runId)?.c ?? 0)).toBe(mailCountBeforeRestart);

    // Before late `cli.reply`, async unknown receipts remain `unknown` and do NOT resend ops.
    expect(await dev2.teamCall(leadRef, "start", { agent: "agy", title: "工人2", body: "任务2" }, "req-rec-start-unk-2")).toMatchObject({
      ok: false, status: "unknown", uncertain: true, requestId: "req-rec-start-unk-2",
    });
    expect(await dev2.teamCall(leadRef, "send", { worker: "agy-1", mode: "steer", body: "实时纠偏" }, "req-rec-steer-1")).toMatchObject({
      ok: false, status: "unknown", uncertain: true, requestId: "req-rec-steer-1",
    });
    expect(await dev2.teamCall(leadRef, "approve", { requestId: "perm-unk-1", decision: "allow" }, "req-rec-approve-1")).toMatchObject({
      ok: false, status: "unknown", uncertain: true, requestId: "req-rec-approve-1",
    });
    expect(dev2.started).toHaveLength(0);
    expect(dev2.steeredTexts).toHaveLength(0);

    // Late `cli.reply` settles all three underlying ops -> replaying the same requestIds lazily reconciles
    // each receipt on exact PK lookup and returns settled `done` receipts with ZERO duplicates!
    dev2.send({ type: "cli.reply", opId: droppedStartOpId, ok: true, result: { ref: w2RecoveredRef, cwd: "C:/repo" } });
    dev2.send({ type: "cli.reply", opId: droppedSteerOpId, ok: true, result: { accepted: true, delivery: "confirmed" } });
    dev2.send({ type: "cli.reply", opId: droppedAnswerOpId, ok: true, result: { outcome: "ok" } });

    await until(() => f2.app.store.get("SELECT status FROM cli_team_dispatches WHERE start_op_id=?", droppedStartOpId)?.status === "running", "start dispatch reconciled");
    await until(() => f2.app.store.get("SELECT status FROM cli_agent_ops WHERE id=?", droppedAnswerOpId)?.status === "succeeded", "answer op settled");
    await until(() => f2.app.store.get("SELECT status FROM cli_team_mail WHERE id=?", String(steerUnk.data?.mailId))?.status === "delivered", "steer mail delivered");
    // Receipts reconcile lazily on exact requestId replay (no eager full-table scan on unrelated settlements).
    expect(f2.app.store.get("SELECT status FROM cli_team_call_receipts WHERE request_id='req-rec-approve-1'")?.status).toBe("unknown");

    expect(await dev2.teamCall(leadRef, "start", { agent: "agy", title: "工人2", body: "任务2" }, "req-rec-start-unk-2")).toMatchObject({
      ok: true, requestId: "req-rec-start-unk-2", data: { sessionKey: `${dev2.id}:${w2RecoveredRef}` },
    });
    expect(await dev2.teamCall(leadRef, "send", { worker: "agy-1", mode: "steer", body: "实时纠偏" }, "req-rec-steer-1")).toMatchObject({
      ok: true, requestId: "req-rec-steer-1", data: { mode: "steer", delivered: true },
    });
    expect(await dev2.teamCall(leadRef, "approve", { requestId: "perm-unk-1", decision: "allow" }, "req-rec-approve-1")).toMatchObject({
      ok: true, requestId: "req-rec-approve-1", data: { requestId: "perm-unk-1", decision: "allow" },
    });
    expect(f2.app.store.get("SELECT status FROM cli_team_call_receipts WHERE request_id='req-rec-start-unk-2'")?.status).toBe("done");
    expect(f2.app.store.get("SELECT status FROM cli_team_call_receipts WHERE request_id='req-rec-steer-1'")?.status).toBe("done");
    expect(f2.app.store.get("SELECT status FROM cli_team_call_receipts WHERE request_id='req-rec-approve-1'")?.status).toBe("done");
    expect(dev2.started).toHaveLength(0);
    expect(dev2.steeredTexts).toHaveLength(0);
    expect(dev2.msgs.filter((m) => m.type === "cli.op" && m.op === "answer")).toHaveLength(0);
  });

  it("binds unknown approve receipts strictly to opId/actor/session/decision so other ops on the same approval card never cross-contaminate", async () => {
    const f1 = await fixture({ graceMs: 0, opTimeoutMs: 350 });
    const dev1 = await connectDevice(f1, "Approve Bind Host");
    const pair = { deviceId: dev1.id, token: dev1.token };
    const leadRef: CliSessionRef = "claude:app-bind-lead";
    const leadKey = `${dev1.id}:${leadRef}`;
    dev1.sessions([{
      engine: "claude", nativeId: "app-bind-lead", configDir: "C:/cfg", cwd: "C:/repo",
      title: "审批绑定主控", state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://app-bind-lead", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f1.app.cliHub.isSessionsSynced(dev1.id), "synced");

    const started = await dev1.teamCall(leadRef, "start", { agent: "agy", title: "审批工人", body: "任务" });
    expect(started.ok).toBe(true);
    const runId = String(started.data.runId);
    const w1Ref = dev1.started[0]!.ref as CliSessionRef;
    const w1NativeId = w1Ref.slice("agy:".length);
    const w1Key = `${dev1.id}:${w1Ref}`;
    await until(() => dev1.sentTexts.some((entry) => entry.ref === w1Ref), "task delivered");

    // Worker raises a permission request held by lead; drop `answer` reply so receipt stays `unknown` bound to `droppedOpId`.
    dev1.send({
      type: "cli.request", ref: w1Ref, id: "perm-cross-1", kind: "permission", tool: "Bash",
      summary: "执行检查", expiresAt: Date.now() + 180_000,
    });
    await until(() => f1.app.cliHub.requests(w1Key, { includeHidden: true }).some((r) => r.id === "perm-cross-1"), "perm-cross-1 stored");

    let droppedOpId = "";
    const baseOnOp = dev1.onOp;
    dev1.onOp = (message) => {
      if (message.op === "answer") {
        droppedOpId = String(message.opId);
        return undefined;
      }
      return baseOnOp(message);
    };
    const approveUnk = await dev1.teamCall(leadRef, "approve", { requestId: "perm-cross-1", decision: "allow" }, "req-approve-cross-1");
    expect(approveUnk).toMatchObject({
      ok: false,
      status: "unknown",
      uncertain: true,
      requestId: "req-approve-cross-1",
      data: { approvalRequestId: "perm-cross-1", opId: droppedOpId, actor: `team:${runId}:lead`, workerKey: w1Key, decision: "allow" },
    });
    expect(droppedOpId).toBeTruthy();

    // Real Core restart.
    await dev1.disconnect();
    await f1.close();
    const f2 = await fixture({ graceMs: 0, opTimeoutMs: 2000 }, { root: f1.root, key: f1.key });

    // Seed OTHER succeeded `answer` ops on the EXACT SAME approval card (`perm-cross-1`):
    // different actor (user), same actor with different decision (deny), and same actor + decision with a DIFFERENT opId.
    const ts = Date.now();
    f2.app.store.insert("cli_agent_ops", {
      id: "op-other-user", device_id: dev1.id, session_key: w1Key, op: "answer",
      args_json: JSON.stringify({ id: "perm-cross-1", decision: "allow" }),
      status: "succeeded", error_code: null, created_by: OWNER, created_at: ts + 1, finished_at: ts + 1,
    });
    f2.app.store.insert("cli_agent_ops", {
      id: "op-other-lead-deny", device_id: dev1.id, session_key: w1Key, op: "answer",
      args_json: JSON.stringify({ id: "perm-cross-1", decision: "deny" }),
      status: "succeeded", error_code: null, created_by: `team:${runId}:lead`, created_at: ts + 2, finished_at: ts + 2,
    });
    f2.app.store.insert("cli_agent_ops", {
      id: "op-other-lead-allow", device_id: dev1.id, session_key: w1Key, op: "answer",
      args_json: JSON.stringify({ id: "perm-cross-1", decision: "allow" }),
      status: "succeeded", error_code: null, created_by: `team:${runId}:lead`, created_at: ts + 3, finished_at: ts + 3,
    });
    // Also seed: (a) a legacy unknown approve receipt without `opId`, and (b) a receipt whose bound decision conflicts with the op's decision.
    f2.app.store.insert("cli_team_call_receipts", {
      caller_key: leadKey, command: "approve", request_id: "req-approve-no-opid", status: "unknown",
      result_json: JSON.stringify({
        ok: false, status: "unknown", uncertain: true, error: "待确认",
        data: { approvalRequestId: "perm-cross-1", actor: `team:${runId}:lead`, runId, worker: "agy-1", workerKey: w1Key, decision: "allow" },
      }),
      created_at: ts, updated_at: ts,
    });
    f2.app.store.insert("cli_team_call_receipts", {
      caller_key: leadKey, command: "approve", request_id: "req-approve-decision-mismatch", status: "unknown",
      result_json: JSON.stringify({
        ok: false, status: "unknown", uncertain: true, error: "待确认",
        data: { approvalRequestId: "perm-cross-1", opId: "op-other-lead-deny", actor: `team:${runId}:lead`, runId, worker: "agy-1", workerKey: w1Key, decision: "allow" },
      }),
      created_at: ts, updated_at: ts,
    });

    const dev2 = await connectDevice(f2, "Approve Bind Host", CAP.features, "win32", {}, { existingPair: pair });
    dev2.sessions([
      { engine: "claude", nativeId: "app-bind-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "审批绑定主控", state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://app-bind-lead", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: w1NativeId, configDir: "C:/cfg", cwd: "C:/repo", title: "审批工人", state: "waiting", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
    ], { full: true });
    await until(() => f2.app.cliHub.isSessionsSynced(dev2.id), "dev2 synced");

    // None of the other succeeded ops on `perm-cross-1` may reconcile `req-approve-cross-1`, `req-approve-no-opid`, or `req-approve-decision-mismatch`.
    expect(await dev2.teamCall(leadRef, "approve", { requestId: "perm-cross-1", decision: "allow" }, "req-approve-cross-1")).toMatchObject({
      ok: false, status: "unknown", uncertain: true, requestId: "req-approve-cross-1",
    });
    expect(await dev2.teamCall(leadRef, "approve", { requestId: "perm-cross-1", decision: "allow" }, "req-approve-no-opid")).toMatchObject({
      ok: false, status: "unknown", uncertain: true, requestId: "req-approve-no-opid",
    });
    expect(await dev2.teamCall(leadRef, "approve", { requestId: "perm-cross-1", decision: "allow" }, "req-approve-decision-mismatch")).toMatchObject({
      ok: false, status: "unknown", uncertain: true, requestId: "req-approve-decision-mismatch",
    });
    expect(f2.app.store.get("SELECT status FROM cli_team_call_receipts WHERE request_id='req-approve-cross-1'")?.status).toBe("unknown");
    expect(f2.app.store.get("SELECT status FROM cli_team_call_receipts WHERE request_id='req-approve-no-opid'")?.status).toBe("unknown");
    expect(f2.app.store.get("SELECT status FROM cli_team_call_receipts WHERE request_id='req-approve-decision-mismatch'")?.status).toBe("unknown");
    expect(dev2.msgs.filter((m) => m.type === "cli.op" && m.op === "answer")).toHaveLength(0);

    // When `droppedOpId` itself settles with failure (`not_found`), replay reflects THAT exact op's failure (NOT `op-other-lead-allow`'s success)
    // and NEVER re-executes `approve`.
    dev2.send({ type: "cli.reply", opId: droppedOpId, ok: false, error: { code: "not_found", message: "expired" } });
    await until(() => f2.app.store.get("SELECT status FROM cli_agent_ops WHERE id=?", droppedOpId)?.status === "failed", "droppedOpId failed");

    const settledFail = await dev2.teamCall(leadRef, "approve", { requestId: "perm-cross-1", decision: "allow" }, "req-approve-cross-1");
    expect(settledFail).toMatchObject({ ok: false, requestId: "req-approve-cross-1", data: { requestId: "perm-cross-1", decision: "allow" } });
    expect(settledFail.status).toBeUndefined();
    expect(String(settledFail.error)).toContain("not_found");
    expect(f2.app.store.get("SELECT status FROM cli_team_call_receipts WHERE request_id='req-approve-cross-1'")?.status).toBe("done");
    expect(await dev2.teamCall(leadRef, "approve", { requestId: "perm-cross-1", decision: "allow" }, "req-approve-no-opid")).toMatchObject({
      ok: false, status: "unknown", uncertain: true, requestId: "req-approve-no-opid",
    });
    expect(dev2.msgs.filter((m) => m.type === "cli.op" && m.op === "answer")).toHaveLength(0);
  });

  it("preserves reliable stop semantics across Core restart without falsely interrupting or denying locally-resumed stopped sessions", async () => {
    const f1 = await fixture({ graceMs: 0, opTimeoutMs: 350 });
    const devA = await connectDevice(f1, "Lead Box");
    const devB = await connectDevice(f1, "Worker Box", CAP.features, "macos");
    const pairA = { deviceId: devA.id, token: devA.token };
    const pairB = { deviceId: devB.id, token: devB.token };
    const leadRef: CliSessionRef = "claude:stop-lead";
    devA.sessions([{
      engine: "claude", nativeId: "stop-lead", configDir: "C:/cfg", cwd: "C:/repo",
      title: "终止语义主控", state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://stop-lead", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f1.app.cliHub.isSessionsSynced(devA.id), "devA synced");

    const answerOps1: Array<Record<string, any>> = [];
    const baseBOnOp = devB.onOp;
    let dropNextStart = false;
    let droppedStartOpId = "";
    devB.onOp = (message) => {
      if (message.op === "answer") {
        answerOps1.push(message.args);
        return { ok: true, result: { outcome: "ok" } };
      }
      if (message.op === "start" && dropNextStart) {
        dropNextStart = false;
        droppedStartOpId = String(message.opId);
        return undefined;
      }
      return baseBOnOp(message);
    };

    // 1. Confirmed stop of worker `agy-1` while online.
    const s1 = await devA.teamCall(leadRef, "start", {
      agent: "agy", device: "Worker Box", cwd: "/Users/dev/repo", title: "本地接管工人", body: "任务1",
    });
    expect(s1.ok).toBe(true);
    const runId = String(s1.data.runId);
    const w1Ref = devB.started[0]!.ref as CliSessionRef;
    const w1NativeId = w1Ref.slice("agy:".length);
    const w1Key = `${devB.id}:${w1Ref}`;
    await until(() => devB.sentTexts.some((entry) => entry.ref === w1Ref), "w1 task delivered");
    expect((await devA.teamCall(leadRef, "stop", { worker: "agy-1", reason: "已确认停止" }, "req-stop-confirmed-1")).ok).toBe(true);
    expect(devB.interruptedRefs).toEqual([w1Ref]);

    // User directly continues `w1` in local terminal (ZERO Core `send`/`continue`/`steer` ops!) and triggers a NEW approval card.
    devB.sessions([{
      engine: "agy", nativeId: w1NativeId, configDir: "C:/cfg", cwd: "/Users/dev/repo",
      title: "本地接管工人", state: "running", liveIn: "terminal", sendVia: "acp", lastActivityAt: Date.now(),
    }]);
    devB.send({
      type: "cli.request", ref: w1Ref, id: "perm-local-post-stop-1", kind: "permission", tool: "Bash",
      summary: "本地终端继续后的审批", expiresAt: Date.now() + 180_000,
    });
    await until(() => f1.app.cliHub.requests(w1Key).some((r) => r.id === "perm-local-post-stop-1"), "local post-stop card visible to user");
    await wait(80);
    expect(devB.interruptedRefs).toEqual([w1Ref]);
    expect(answerOps1).toHaveLength(0);

    // 2. Worker `agy-2`: explicitly stopped while its `start` op is still `unknown` (`session_key IS NULL`).
    dropNextStart = true;
    const s2 = await devA.teamCall(leadRef, "start", {
      agent: "agy", device: "Worker Box", cwd: "/Users/dev/repo", title: "在途取消工人", body: "任务2",
    });
    expect(s2).toMatchObject({ ok: false, status: "unknown", uncertain: true });
    expect(droppedStartOpId).toBeTruthy();
    expect((await devA.teamCall(leadRef, "stop", { worker: "agy-2", reason: "启动在途取消" }, "req-stop-inflight-2")).ok).toBe(true);

    // 3. Worker `agy-3`: started, then stopped while `Worker Box` is offline.
    const s3 = await devA.teamCall(leadRef, "start", {
      agent: "agy", device: "Worker Box", cwd: "/Users/dev/repo", title: "离线停止工人", body: "任务3",
    });
    expect(s3.ok).toBe(true);
    const w3Ref = devB.started[1]!.ref as CliSessionRef;
    const w3NativeId = w3Ref.slice("agy:".length);
    const w3Key = `${devB.id}:${w3Ref}`;

    await devB.disconnect();
    await until(() => !f1.app.cliHub.isDeviceOnline(devB.id), "devB offline");
    expect((await devA.teamCall(leadRef, "stop", { worker: "agy-3", reason: "离线撤销任务" }, "req-stop-offline-3")).ok).toBe(true);

    // Reconnect #1 BEFORE Core restart: `w1` locally continued with no Core send must NOT be interrupted or have its approval denied.
    await devB.reconnect();
    devB.sessions([
      { engine: "agy", nativeId: w1NativeId, configDir: "C:/cfg", cwd: "/Users/dev/repo", title: "本地接管工人", state: "running", liveIn: "terminal", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: w3NativeId, configDir: "C:/cfg", cwd: "/Users/dev/repo", title: "离线停止工人", state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
    ], { full: true });
    devB.send({
      type: "cli.request", ref: w1Ref, id: "perm-local-post-stop-1", kind: "permission", tool: "Bash",
      summary: "本地终端继续后的审批", expiresAt: Date.now() + 180_000,
    });
    await until(() => f1.app.cliHub.isSessionsSynced(devB.id), "devB reconnect #1 synced");
    await wait(80);
    expect(devB.interruptedRefs).toEqual([w1Ref]);
    expect(answerOps1).toHaveLength(0);
    expect(f1.app.cliHub.requests(w1Key).map((r) => r.id)).toEqual(["perm-local-post-stop-1"]);

    // Real Core restart!
    await devB.disconnect();
    await devA.disconnect();
    await f1.close();
    const f2 = await fixture({ graceMs: 0, opTimeoutMs: 2000 }, { root: f1.root, key: f1.key });

    const devA2 = await connectDevice(f2, "Lead Box", CAP.features, "win32", {}, { existingPair: pairA });
    devA2.sessions([{
      engine: "claude", nativeId: "stop-lead", configDir: "C:/cfg", cwd: "C:/repo",
      title: "终止语义主控", state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://stop-lead", lastActivityAt: Date.now(),
    }], { full: true });
    const devB2 = await connectDevice(f2, "Worker Box", CAP.features, "macos", {}, { existingPair: pairB });
    const answerOps2: Array<Record<string, any>> = [];
    const baseB2OnOp = devB2.onOp;
    devB2.onOp = (message) => {
      if (message.op === "answer") {
        answerOps2.push(message.args);
        return { ok: true, result: { outcome: "ok" } };
      }
      return baseB2OnOp(message);
    };

    const w2LateRef: CliSessionRef = "agy:w2-late-stopped";
    const w2LateNativeId = w2LateRef.slice("agy:".length);
    devB2.sessions([
      { engine: "agy", nativeId: w1NativeId, configDir: "C:/cfg", cwd: "/Users/dev/repo", title: "本地接管工人", state: "running", liveIn: "terminal", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: w2LateNativeId, configDir: "C:/cfg", cwd: "/Users/dev/repo", title: "在途取消工人", state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: w3NativeId, configDir: "C:/cfg", cwd: "/Users/dev/repo", title: "离线停止工人", state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
    ], { full: true });
    // New approval cards after restart on `w1` (locally continued) and `w3` (stopped offline).
    devB2.send({
      type: "cli.request", ref: w1Ref, id: "perm-local-post-stop-2", kind: "permission", tool: "Bash",
      summary: "重启后本地终端新审批", expiresAt: Date.now() + 180_000,
    });
    devB2.send({
      type: "cli.request", ref: w3Ref, id: "perm-offline-stop-new", kind: "permission", tool: "Bash",
      summary: "离线停止后出现的新卡", expiresAt: Date.now() + 180_000,
    });
    // Late `start` reply arrives for `w2` (explicitly stopped before its start reply arrived):
    // Core MUST stop `w2LateRef` once without reviving `w2` or delivering any task mail.
    devB2.send({ type: "cli.reply", opId: droppedStartOpId, ok: true, result: { ref: w2LateRef, cwd: "/Users/dev/repo" } });

    await until(() => devB2.interruptedRefs.includes(w2LateRef), "late-discovered stopped start interrupted once");
    await until(() => f2.app.cliHub.requests(w1Key).some((r) => r.id === "perm-local-post-stop-2"), "w1 post-restart card visible");
    await until(() => f2.app.cliHub.requests(w3Key).some((r) => r.id === "perm-offline-stop-new"), "w3 new card visible");
    await wait(90);

    // ONLY `w2LateRef` was interrupted; `w1Ref` (locally continued without Core send) and `w3Ref` were NEVER speculatively interrupted.
    expect(devB2.interruptedRefs).toEqual([w2LateRef]);
    // ZERO automatic deny or allow on any post-stop approval cards.
    expect(answerOps2).toHaveLength(0);
    expect(f2.app.cliHub.requests(w1Key).map((r) => r.id)).toEqual(["perm-local-post-stop-1", "perm-local-post-stop-2"]);
    expect(f2.app.cliHub.requests(w3Key).map((r) => r.id)).toEqual(["perm-offline-stop-new"]);
    // Stopped workers stay stopped/cancelled (never resurrected or re-dispatched) and never notify the lead of new approvals.
    expect(f2.app.store.all("SELECT name, status FROM cli_team_workers WHERE run_id=? ORDER BY name", runId)).toEqual([
      { name: "agy-1", status: "stopped" },
      { name: "agy-2", status: "stopped" },
      { name: "agy-3", status: "stopped" },
    ]);
    expect(devB2.sentTexts.filter((entry) => entry.ref === w2LateRef || entry.ref === w3Ref)).toHaveLength(0);
    expect(f2.app.store.all("SELECT id FROM cli_team_mail WHERE run_id=? AND recipient='lead' AND subject LIKE '%请求审批%'", runId)).toHaveLength(0);

    // Reconnect #3: another disconnect/reconnect with all sessions running and another new approval card -> ZERO interrupts, ZERO auto-denies.
    await devB2.disconnect();
    await until(() => !f2.app.cliHub.isDeviceOnline(devB2.id), "devB2 offline");
    const devB3 = await connectDevice(f2, "Worker Box", CAP.features, "macos", {}, { existingPair: pairB });
    const answerOps3: Array<Record<string, any>> = [];
    const baseB3OnOp = devB3.onOp;
    devB3.onOp = (message) => {
      if (message.op === "answer") {
        answerOps3.push(message.args);
        return { ok: true, result: { outcome: "ok" } };
      }
      return baseB3OnOp(message);
    };
    devB3.sessions([
      { engine: "agy", nativeId: w1NativeId, configDir: "C:/cfg", cwd: "/Users/dev/repo", title: "本地接管工人", state: "running", liveIn: "terminal", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: w2LateNativeId, configDir: "C:/cfg", cwd: "/Users/dev/repo", title: "在途取消工人", state: "running", liveIn: "terminal", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: w3NativeId, configDir: "C:/cfg", cwd: "/Users/dev/repo", title: "离线停止工人", state: "running", liveIn: "terminal", sendVia: "acp", lastActivityAt: Date.now() },
    ], { full: true });
    devB3.send({
      type: "cli.request", ref: w1Ref, id: "perm-local-post-stop-3", kind: "permission", tool: "Bash",
      summary: "多次重连后的本地新审批", expiresAt: Date.now() + 180_000,
    });
    await until(() => f2.app.cliHub.isSessionsSynced(devB3.id), "devB3 synced");
    await until(() => f2.app.cliHub.requests(w1Key).some((r) => r.id === "perm-local-post-stop-3"), "w1 third card visible");
    await wait(90);

    expect(devB3.interruptedRefs).toHaveLength(0);
    expect(answerOps3).toHaveLength(0);
    expect(f2.app.cliHub.requests(w1Key).map((r) => r.id)).toEqual([
      "perm-local-post-stop-1",
      "perm-local-post-stop-2",
      "perm-local-post-stop-3",
    ]);
  });

  it("clears stale team approval notices on close and across real Core restart without auto-approving or duplicating notices", async () => {
    const f1 = await fixture({ graceMs: 0, opTimeoutMs: 2000 });
    const dev1 = await connectDevice(f1, "Approval Host");
    const pair = { deviceId: dev1.id, token: dev1.token };
    const leadRef: CliSessionRef = "claude:app-lead";
    const leadKey = `${dev1.id}:${leadRef}`;
    dev1.sessions([{
      engine: "claude", nativeId: "app-lead", configDir: "C:/cfg", cwd: "C:/repo",
      title: "审批核对主控", state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://app-lead", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f1.app.cliHub.isSessionsSynced(dev1.id), "synced");

    const started = await dev1.teamCall(leadRef, "start", { agent: "claude", title: "审批工人", body: "任务" });
    expect(started.ok).toBe(true);
    const runId = String(started.data.runId);
    const workerRef = dev1.started[0]!.ref as CliSessionRef;
    const workerNativeId = workerRef.slice("claude:".length);
    const workerKey = `${dev1.id}:${workerRef}`;
    await until(() => dev1.sentTexts.some((entry) => entry.ref === workerRef), "worker started");

    // Put lead in `running` so approval notices stay `pending` in `cli_team_mail` instead of delivering immediately.
    dev1.sessions([{
      engine: "claude", nativeId: "app-lead", configDir: "C:/cfg", cwd: "C:/repo",
      title: "审批核对主控", state: "running", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://app-lead", lastActivityAt: Date.now(),
    }]);
    await until(() => f1.app.cliHub.session(leadKey)?.state === "running", "lead running");

    // 1. Permission resolved while notice is still pending -> pending notice cancelled immediately.
    dev1.send({
      type: "cli.request", ref: workerRef, id: "perm-closed-before-push", kind: "permission", tool: "Bash",
      summary: "临时命令", expiresAt: Date.now() + 90_000,
    });
    await until(() => f1.app.cliHub.requests(workerKey, { includeHidden: true }).some((r) => r.id === "perm-closed-before-push"), "perm-closed stored");
    dev1.send({ type: "cli.request.resolved", id: "perm-closed-before-push", by: "terminal" });
    await until(
      () => f1.app.store.get("SELECT status, hold_reason FROM cli_team_mail WHERE run_id=? AND json_extract(payload_json,'$.approvalRequestId')='perm-closed-before-push'", runId)?.hold_reason === "cancelled",
      "closed approval notice cancelled",
    );

    // 2. Active held permission + already-expired permission persisted across real Core restart.
    dev1.send({
      type: "cli.request", ref: workerRef, id: "perm-survive-restart", kind: "permission", tool: "Bash",
      summary: "重启后需用户确认", expiresAt: Date.now() + 180_000,
    });
    await until(() => f1.app.cliHub.requests(workerKey, { includeHidden: true }).some((r) => r.id === "perm-survive-restart"), "perm-survive stored");
    f1.app.store.insert("cli_agent_requests", {
      id: "perm-expired-during-restart", session_key: workerKey, kind: "permission", tool: "Bash",
      summary_json: f1.app.store.encrypt(JSON.stringify({ summary: "重启期间已过期" })),
      options_json: null, status: "pending", decided_by: null, decision_json: null,
      created_at: Date.now() - 60_000, expires_at: Date.now() - 1000,
    });

    await dev1.disconnect();
    await f1.close();
    const f2 = await fixture({ graceMs: 0, opTimeoutMs: 2000 }, { root: f1.root, key: f1.key });

    // Overdue card expired immediately at boot; surviving card failed open to user (visible, never auto-approved!).
    expect(f2.app.store.get("SELECT status FROM cli_agent_requests WHERE id='perm-expired-during-restart'")?.status).toBe("expired");
    expect(f2.app.cliHub.requests(workerKey).map((r) => r.id)).toEqual(["perm-survive-restart"]);
    // Pre-restart pending "nex approve perm-survive-restart" lead notice was cancelled on recover().
    expect(
      f2.app.store.get("SELECT status, hold_reason FROM cli_team_mail WHERE run_id=? AND json_extract(payload_json,'$.approvalRequestId')='perm-survive-restart'", runId),
    ).toMatchObject({ status: "read", hold_reason: "cancelled" });

    // Reconnect device, re-announce surviving card, and flip lead to idle:
    // lead is NOT woken with stale `nex approve` notice or duplicate "在等用户审批" notice, and lead `approve --allow` is refused.
    const dev2 = await connectDevice(f2, "Approval Host", CAP.features, "win32", {}, { existingPair: pair });
    dev2.sessions([
      { engine: "claude", nativeId: "app-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "审批核对主控", state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://app-lead", lastActivityAt: Date.now() },
      { engine: "claude", nativeId: workerNativeId, configDir: "C:/cfg", cwd: "C:/repo", title: "审批工人", state: "waiting", liveIn: "nexbot", sendVia: "terminal", terminal: `hc://${workerNativeId}`, lastActivityAt: Date.now() },
    ], { full: true });
    dev2.send({
      type: "cli.request", ref: workerRef, id: "perm-survive-restart", kind: "permission", tool: "Bash",
      summary: "重启后需用户确认", expiresAt: Date.now() + 180_000,
    });
    f2.app.cliHub.publishRequests(workerKey);
    await wait(90);

    expect(dev2.sentTexts.filter((s) => s.ref === leadRef)).toHaveLength(0);
    expect(dev2.msgs.filter((m) => m.type === "cli.op" && m.op === "answer")).toHaveLength(0);
    const leadApprove = await dev2.teamCall(leadRef, "approve", { requestId: "perm-survive-restart", decision: "allow" });
    expect(leadApprove.ok).toBe(false);
    expect(String(leadApprove.error)).toContain("用户本人");
  });

  it("never requeues strict team-steer mails across restart or session reconciliation when outbox is missing, keeps insufficient-evidence steers unknown, and preserves ordinary queue mails", async () => {
    const f1 = await fixture({ graceMs: 0, opTimeoutMs: 2000 });
    const dev1 = await connectDevice(f1, "Steer Recovery Host");
    const pair = { deviceId: dev1.id, token: dev1.token };
    const leadRef: CliSessionRef = "claude:steer-rec-lead";
    const leadKey = `${dev1.id}:${leadRef}`;
    dev1.sessions([{
      engine: "claude", nativeId: "steer-rec-lead", configDir: "C:/cfg", cwd: "C:/repo",
      title: "严格引导恢复主控", state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://steer-rec-lead", lastActivityAt: Date.now(),
    }], { full: true });
    await until(() => f1.app.cliHub.isSessionsSynced(dev1.id), "initial sync");

    const started = await dev1.teamCall(leadRef, "start", { agent: "agy", title: "引导恢复工人", body: "初始任务" });
    expect(started.ok).toBe(true);
    const runId = String(started.data.runId);
    const w1Ref = dev1.started[0]!.ref as CliSessionRef;
    const w1Nat = w1Ref.slice("agy:".length);
    const w1Key = `${dev1.id}:${w1Ref}`;
    const workerRow = f1.app.store.get("SELECT id FROM cli_team_workers WHERE run_id=? AND name='agy-1'", runId)!;
    const recipient = `worker:${String(workerRow.id)}`;
    await until(() => dev1.sentTexts.some((entry) => entry.ref === w1Ref), "initial task delivered");
    const wbId = String(f1.app.store.get("SELECT id FROM cli_agent_workbench WHERE session_key=?", w1Key)!.id);

    const ts = Date.now();
    // 1. Crash after `INSERT cli_team_mail` and BEFORE `workbench.submit` creates an outbox row (proven unsent).
    f1.app.store.insert("cli_team_mail", {
      id: "mail-steer-pre-outbox", run_id: runId, seq: 901, sender: "lead", recipient,
      type: "message", subject: "直接引导 · 宕机未落outbox",
      body: f1.app.store.encrypt("绝不可转pending的严格引导A"),
      payload_json: JSON.stringify({ workerName: "agy-1", deliveryMode: "steer", callRequestId: "req-steer-pre-outbox" }),
      status: "queued", hold_reason: null, outbox_id: null, delivery_request_id: "team-steer:mail-steer-pre-outbox",
      reply_to: null, created_at: ts, delivered_at: null, read_at: null,
    });
    f1.app.store.insert("cli_team_call_receipts", {
      caller_key: leadKey, command: "send", request_id: "req-steer-pre-outbox",
      status: "in_progress", result_json: null, created_at: ts, updated_at: ts,
    });

    // 2. Missing outbox row BUT `cli_agent_send_requests` already recorded the submission (insufficient evidence -> explicit unknown).
    f1.app.store.insert("cli_team_mail", {
      id: "mail-steer-ambiguous", run_id: runId, seq: 902, sender: "lead", recipient,
      type: "message", subject: "直接引导 · 证据不足",
      body: f1.app.store.encrypt("绝不可自动重发的严格引导B"),
      payload_json: JSON.stringify({ workerName: "agy-1", deliveryMode: "steer", callRequestId: "req-steer-ambiguous" }),
      status: "queued", hold_reason: null, outbox_id: null, delivery_request_id: "team-steer:mail-steer-ambiguous",
      reply_to: null, created_at: ts, delivered_at: null, read_at: null,
    });
    f1.app.store.insert("cli_agent_send_requests", {
      request_id: "team-steer:mail-steer-ambiguous", fingerprint: "fp-ambiguous", outbox_id: "ob-gone", created_at: ts,
    });
    f1.app.store.insert("cli_team_call_receipts", {
      caller_key: leadKey, command: "send", request_id: "req-steer-ambiguous",
      status: "in_progress", result_json: null, created_at: ts, updated_at: ts,
    });

    // 3. Workbench strict steer row left `claimed` with `op_id=NULL` (never left Core) while `cli_team_mail.outbox_id` is still NULL.
    f1.app.store.insert("cli_team_mail", {
      id: "mail-steer-wb-unsent", run_id: runId, seq: 903, sender: "lead", recipient,
      type: "message", subject: "直接引导 · outbox未发",
      body: f1.app.store.encrypt("绝不可后台pump的严格引导C"),
      payload_json: JSON.stringify({ workerName: "agy-1", deliveryMode: "steer", callRequestId: "req-steer-wb-unsent" }),
      status: "queued", hold_reason: null, outbox_id: null, delivery_request_id: "team-steer:mail-steer-wb-unsent",
      reply_to: null, created_at: ts, delivered_at: null, read_at: null,
    });
    f1.app.store.insert("cli_agent_outbox", {
      id: "ob-steer-wb-unsent", workbench_id: wbId, session_key: w1Key, seq: 903,
      client_message_id: "team-steer:mail-steer-wb-unsent", request_id: "team-steer:mail-steer-wb-unsent",
      body: f1.app.store.encrypt(JSON.stringify({ text: "绝不可后台pump的严格引导C", actor: `team:${runId}:worker`, noQueueFallback: true })),
      revises_message_id: null, delivery: "steer", status: "claimed", error_code: null,
      op_id: null, version: 1, created_at: ts, updated_at: ts,
    });
    f1.app.store.insert("cli_team_call_receipts", {
      caller_key: leadKey, command: "send", request_id: "req-steer-wb-unsent",
      status: "in_progress", result_json: null, created_at: ts, updated_at: ts,
    });

    // 4. Ordinary non-steer queued mail with missing outbox MUST still recover to `pending` and deliver normally.
    f1.app.store.insert("cli_team_mail", {
      id: "mail-ordinary-missing-outbox", run_id: runId, seq: 904, sender: "lead", recipient,
      type: "message", subject: "普通排队消息",
      body: f1.app.store.encrypt("普通排队消息不受影响"),
      payload_json: JSON.stringify({ workerName: "agy-1", deliveryMode: "queue" }),
      status: "queued", hold_reason: null, outbox_id: null, delivery_request_id: "team-mail:mail-ordinary-missing-outbox",
      reply_to: null, created_at: ts, delivered_at: null, read_at: null,
    });

    // Real Core restart!
    await dev1.disconnect();
    await f1.close();
    const f2 = await fixture({ graceMs: 0, opTimeoutMs: 2000 }, { root: f1.root, key: f1.key });

    expect(f2.app.store.get("SELECT status, hold_reason FROM cli_team_mail WHERE id='mail-steer-pre-outbox'"))
      .toEqual({ status: "read", hold_reason: "withdrawn" });
    expect(f2.app.store.get("SELECT status, hold_reason FROM cli_team_mail WHERE id='mail-steer-ambiguous'"))
      .toEqual({ status: "held", hold_reason: "uncertain" });
    expect(f2.app.store.get("SELECT status FROM cli_agent_outbox WHERE id='ob-steer-wb-unsent'")?.status).toBe("withdrawn");
    expect(f2.app.store.get("SELECT status, hold_reason FROM cli_team_mail WHERE id='mail-steer-wb-unsent'"))
      .toEqual({ status: "read", hold_reason: "withdrawn" });
    expect(f2.app.store.get("SELECT status, hold_reason FROM cli_team_mail WHERE id='mail-ordinary-missing-outbox'"))
      .toEqual({ status: "pending", hold_reason: null });

    const dev2 = await connectDevice(f2, "Steer Recovery Host", CAP.features, "win32", {}, { existingPair: pair });
    dev2.sessions([
      { engine: "claude", nativeId: "steer-rec-lead", configDir: "C:/cfg", cwd: "C:/repo", title: "严格引导恢复主控", state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://steer-rec-lead", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: w1Nat, configDir: "C:/cfg", cwd: "C:/repo", title: "引导恢复工人", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
    ], { full: true });
    await until(
      () => f2.app.store.get("SELECT status FROM cli_team_mail WHERE id='mail-ordinary-missing-outbox'")?.status === "delivered",
      "ordinary mail delivered after restart",
    );
    await wait(60);

    // Ordinary message delivered; NONE of the strict steers were background-sent or queued.
    expect(dev2.sentTexts.some((e) => e.ref === w1Ref && e.text.includes("普通排队消息不受影响"))).toBe(true);
    for (const forbidden of ["严格引导A", "严格引导B", "严格引导C"]) {
      expect(dev2.sentTexts.some((e) => e.text.includes(forbidden))).toBe(false);
      expect(dev2.steeredTexts.some((e) => e.text.includes(forbidden))).toBe(false);
    }

    // Receipts match real queue state: proven-unsent returns terminal not-queued failure; ambiguous returns explicit unknown.
    const rPre = await dev2.teamCall(leadRef, "send", { worker: "agy-1", mode: "steer", body: "绝不可转pending的严格引导A" }, "req-steer-pre-outbox");
    expect(rPre).toMatchObject({ ok: false, requestId: "req-steer-pre-outbox" });
    expect(rPre.status).toBeUndefined();
    expect(String(rPre.error)).toContain("消息未入队");

    const rWb = await dev2.teamCall(leadRef, "send", { worker: "agy-1", mode: "steer", body: "绝不可后台pump的严格引导C" }, "req-steer-wb-unsent");
    expect(rWb).toMatchObject({ ok: false, requestId: "req-steer-wb-unsent" });
    expect(rWb.status).toBeUndefined();
    expect(String(rWb.error)).toContain("消息未入队");

    const rAmb = await dev2.teamCall(leadRef, "send", { worker: "agy-1", mode: "steer", body: "绝不可自动重发的严格引导B" }, "req-steer-ambiguous");
    expect(rAmb).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-steer-ambiguous" });
    expect(String(rAmb.error)).toContain("不要重复发送");

    // 5. Per-session `reconcileQueuedMailsForSession` without restart:
    //    - strict steer with missing outbox closes as `read/withdrawn` (never `pending` / never resent)
    //    - strict steer with `outbox_id=NULL` reconciles against real outbox via `delivery_request_id` (no duplicate send).
    const ts2 = Date.now();
    f2.app.store.insert("cli_team_mail", {
      id: "mail-steer-session-missing", run_id: runId, seq: 905, sender: "lead", recipient,
      type: "message", subject: "会话级核对缺失",
      body: f2.app.store.encrypt("会话级绝不重发D"),
      payload_json: JSON.stringify({ workerName: "agy-1", deliveryMode: "steer" }),
      status: "queued", hold_reason: null, outbox_id: null, delivery_request_id: "team-steer:mail-steer-session-missing",
      reply_to: null, created_at: ts2, delivered_at: null, read_at: null,
    });
    f2.app.store.insert("cli_agent_outbox", {
      id: "ob-steer-session-sent", workbench_id: wbId, session_key: w1Key, seq: 906,
      client_message_id: "team-steer:mail-steer-session-by-reqid", request_id: "team-steer:mail-steer-session-by-reqid",
      body: f2.app.store.encrypt(JSON.stringify({ text: "已发送按reqId核对E", actor: `team:${runId}:worker`, noQueueFallback: true })),
      revises_message_id: null, delivery: "steer", status: "sent", error_code: null,
      op_id: "op-steer-already-sent", version: 2, created_at: ts2, updated_at: ts2,
    });
    f2.app.store.insert("cli_team_mail", {
      id: "mail-steer-session-by-reqid", run_id: runId, seq: 906, sender: "lead", recipient,
      type: "message", subject: "按delivery_request_id核对",
      body: f2.app.store.encrypt("已发送按reqId核对E"),
      payload_json: JSON.stringify({ workerName: "agy-1", deliveryMode: "steer" }),
      status: "queued", hold_reason: null, outbox_id: null, delivery_request_id: "team-steer:mail-steer-session-by-reqid",
      reply_to: null, created_at: ts2, delivered_at: null, read_at: null,
    });

    f2.app.cliTeams.scheduleDeliveryScan(0);
    await until(
      () => f2.app.store.get("SELECT status FROM cli_team_mail WHERE id='mail-steer-session-by-reqid'")?.status === "delivered",
      "session steer reconciled via delivery_request_id",
    );
    expect(f2.app.store.get("SELECT status, hold_reason FROM cli_team_mail WHERE id='mail-steer-session-missing'"))
      .toEqual({ status: "read", hold_reason: "withdrawn" });
    expect(f2.app.store.get("SELECT outbox_id FROM cli_team_mail WHERE id='mail-steer-session-by-reqid'")?.outbox_id)
      .toBe("ob-steer-session-sent");
    expect(dev2.sentTexts.some((e) => e.text.includes("会话级绝不重发D") || e.text.includes("已发送按reqId核对E"))).toBe(false);
    expect(dev2.steeredTexts.some((e) => e.text.includes("会话级绝不重发D") || e.text.includes("已发送按reqId核对E"))).toBe(false);

    // Resuming a run can retry ordinary held mail, but never a steer refused by the original turn.
    f2.app.cliTeams.pauseRun(OWNER, runId);
    f2.app.store.insert("cli_team_mail", {
      id: "mail-steer-refused", run_id: runId, seq: 999, sender: "lead", recipient, type: "message",
      subject: "直接引导", body: f2.app.store.encrypt("不能转给下一轮"),
      payload_json: JSON.stringify({ workerName: "agy-1", deliveryMode: "steer" }),
      status: "held", hold_reason: "turn_changed", outbox_id: null, delivery_request_id: "team-steer:mail-steer-refused",
      reply_to: null, created_at: ts2, delivered_at: null, read_at: null,
    });
    f2.app.cliTeams.resumeRun(OWNER, runId);
    expect(f2.app.store.get("SELECT status FROM cli_team_mail WHERE id='mail-steer-refused'")?.status).toBe("held");
  });

  it("protects live run lead and provably-bound starting worker approvals during syncProtocol=2 implicit absence and converges on cancel/stop/explicit remove", async () => {
    const f1 = await fixture({ graceMs: 0, opTimeoutMs: 2000 });
    const dev1 = await connectDevice(f1, "Lead Starting Guard Host");
    const pair = { deviceId: dev1.id, token: dev1.token };
    const leadARef: CliSessionRef = "agy:guard-lead-a";
    const leadAKey = `${dev1.id}:${leadARef}`;
    const leadBRef: CliSessionRef = "agy:guard-lead-b";
    const leadBKey = `${dev1.id}:${leadBRef}`;
    const ordinaryRef: CliSessionRef = "agy:guard-ordinary";
    const ordinaryKey = `${dev1.id}:${ordinaryRef}`;
    const provenStartRef: CliSessionRef = "agy:w-proven-start";
    const provenStartKey = `${dev1.id}:${provenStartRef}`;
    const unprovenRef: CliSessionRef = "agy:w-unproven-start";
    const unprovenKey = `${dev1.id}:${unprovenRef}`;
    const lateStartRef: CliSessionRef = "agy:w-start-from-disk";
    const lateStartKey = `${dev1.id}:${lateStartRef}`;

    dev1.sessions([
      { engine: "agy", nativeId: "guard-lead-a", configDir: "C:/cfg", cwd: "C:/repo", title: "活跃主控A", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: "guard-lead-b", configDir: "C:/cfg", cwd: "C:/repo", title: "暂停主控B", state: "idle", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
      { engine: "agy", nativeId: "guard-ordinary", configDir: "C:/cfg", cwd: "C:/repo", title: "普通会话", state: "running", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
    ], { full: true });
    await until(() => f1.app.cliHub.isSessionsSynced(dev1.id), "initial sync");

    // Run A (active): 3 workers -> agy-1 (bound starting), agy-2 (unbound starting + succeeded start_op_id), agy-3 (unbound starting + unknown op).
    const sA1 = await dev1.teamCall(leadARef, "start", { agent: "agy", title: "已绑定启动工人", body: "任务A1" });
    const sA2 = await dev1.teamCall(leadARef, "start", { agent: "agy", title: "可证启动工人", body: "任务A2" });
    const sA3 = await dev1.teamCall(leadARef, "start", { agent: "agy", title: "无证据启动工人", body: "任务A3" });
    expect(sA1.ok && sA2.ok && sA3.ok).toBe(true);
    const runAId = String(sA1.data.runId);
    const boundStartRef = dev1.started[0]!.ref as CliSessionRef;
    const boundStartKey = `${dev1.id}:${boundStartRef}`;

    // Run B (paused): tests paused lead protection + `cancelRun` immediate convergence.
    const sB1 = await dev1.teamCall(leadBRef, "start", { agent: "agy", title: "暂停协作工人", body: "任务B1" });
    expect(sB1.ok).toBe(true);
    const runBId = String(sB1.data.runId);
    f1.app.cliTeams.pauseRun(OWNER, runBId);

    const coreLeadSecretId = f1.app.cliHub.addCoreRequest(leadAKey, {
      kind: "permission", tool: "nexbot:secret:confirm", summary: "主控密钥敏感卡", expiresAt: Date.now() + 180_000,
    });
    expect(coreLeadSecretId).toBeTruthy();

    await dev1.disconnect();
    await f1.close();

    const f2 = await fixture({ graceMs: 0, opTimeoutMs: 2000 }, { root: f1.root, key: f1.key });
    const reviewCalls: string[] = [];
    f2.app.cliHub.reviewPermission = (req) => {
      reviewCalls.push(req.id);
      return false;
    };

    // Prepare exact starting-worker & pending-approval state before syncProtocol=2 handshake:
    const ts = Date.now();
    const wA1 = f2.app.store.get("SELECT id FROM cli_team_workers WHERE run_id=? AND name='agy-1'", runAId)!;
    const wA2 = f2.app.store.get("SELECT id FROM cli_team_workers WHERE run_id=? AND name='agy-2'", runAId)!;
    const wA3 = f2.app.store.get("SELECT id FROM cli_team_workers WHERE run_id=? AND name='agy-3'", runAId)!;
    f2.app.store.run("UPDATE cli_team_workers SET status='starting', session_key=? WHERE id=?", boundStartKey, String(wA1.id));
    f2.app.store.run("UPDATE cli_team_workers SET status='starting', session_key=NULL WHERE id IN (?,?)", String(wA2.id), String(wA3.id));
    f2.app.store.insert("cli_agent_ops", {
      id: "op-proven-start-p2", device_id: dev1.id, session_key: provenStartKey, op: "start",
      args_json: JSON.stringify({ engine: "agy", cwd: "C:/repo" }),
      status: "succeeded", error_code: null, created_by: `team:${runAId}:lead`, created_at: ts, finished_at: ts,
    });
    f2.app.store.insert("cli_agent_ops", {
      id: "op-unknown-start-p2", device_id: dev1.id, session_key: null, op: "start",
      args_json: JSON.stringify({ engine: "agy", cwd: "C:/repo" }),
      status: "unknown", error_code: "unknown", created_by: `team:${runAId}:lead`, created_at: ts, finished_at: null,
    });
    f2.app.store.run("UPDATE cli_team_dispatches SET status='unknown', start_op_id='op-proven-start-p2' WHERE worker_id=?", String(wA2.id));
    f2.app.store.run("UPDATE cli_team_dispatches SET status='unknown', start_op_id='op-unknown-start-p2' WHERE worker_id=?", String(wA3.id));

    const insertReq = (reqId: string, sessionKey: string, summary: string) => {
      f2.app.store.insert("cli_agent_requests", {
        id: reqId, session_key: sessionKey, kind: "permission", tool: "Bash",
        summary_json: f2.app.store.encrypt(JSON.stringify({ summary })), options_json: null,
        status: "pending", decided_by: null, decision_json: null, created_at: ts, expires_at: ts + 180_000,
      });
    };
    insertReq("perm-lead-a", leadAKey, "活跃主控审批");
    insertReq("perm-lead-b", leadBKey, "暂停主控审批");
    insertReq("perm-bound-starting", boundStartKey, "已绑定启动工人审批");
    insertReq("perm-proven-starting", provenStartKey, "可证启动工人审批");
    insertReq("perm-late-start", lateStartKey, "从设备操作记录恢复的启动审批");
    insertReq("perm-unproven-p2", unprovenKey, "无证据会话审批");
    insertReq("perm-ordinary-p2", ordinaryKey, "普通会话审批");

    const dev2 = await connectDevice(f2, "Lead Starting Guard Host", CAP.features, "win32", {}, { existingPair: pair, syncProtocol: 2 });
    const answerOps2: Array<Record<string, any>> = [];
    const baseOnOp2 = dev2.onOp;
    dev2.onOp = (message) => {
      if (message.op === "answer") {
        answerOps2.push(message.args);
        return { ok: true, result: { outcome: "ok" } };
      }
      return baseOnOp2(message);
    };
    const dcpReconcile2 = await until(() => dev2.msgs.find((m) => m.type === "reconcile"), "dcp reconcile");
    const cliResync2 = await until(() => dev2.msgs.find((m) => m.type === "cli.resync"), "cli resync");
    // A locally persisted reply can arrive only after the device has sent its first directory.
    expect(cliResync2.reconcileOps).toContain("op-unknown-start-p2");
    dev2.sessions([], { full: true });
    await until(() => f2.app.cliHub.isSessionsSynced(dev2.id), "full snapshot processed");
    expect(f2.app.store.get("SELECT status FROM cli_agent_requests WHERE id='perm-late-start'")?.status).toBe("pending");
    dev2.send({ type: "cli.reply", opId: "op-unknown-start-p2", ok: true, result: { ref: lateStartRef, cwd: "C:/repo" } });
    dev2.send({ type: "cli.reconcile.page.done", syncRoundId: cliResync2.syncRoundId, batchId: cliResync2.batchId });
    await until(() => f2.app.store.get("SELECT status FROM cli_agent_requests WHERE id='perm-unproven-p2'")?.status === "resolved", "unmatched cards closed after replay");

    // Only the card belonging to the exact recovered session gets the additional relink grace.
    expect(f2.app.store.get("SELECT status, decided_by FROM cli_agent_requests WHERE id=?", coreLeadSecretId)).toEqual({ status: "resolved", decided_by: "gone" });
    expect(f2.app.store.get("SELECT status, decided_by FROM cli_agent_requests WHERE id='perm-unproven-p2'")).toEqual({ status: "resolved", decided_by: "gone" });
    expect(f2.app.store.get("SELECT status, decided_by FROM cli_agent_requests WHERE id='perm-ordinary-p2'")).toEqual({ status: "resolved", decided_by: "gone" });
    expect(f2.app.cliHub.requests().map((r) => r.id).sort()).toEqual([
      "perm-bound-starting",
      "perm-late-start",
      "perm-lead-a",
      "perm-lead-b",
      "perm-proven-starting",
    ]);

    // 1. Explicit delta remove on an already-removed session row closes its deferred starting-worker card immediately.
    dev2.sessions([], { removes: [boundStartRef] });
    await until(() => f2.app.store.get("SELECT status FROM cli_agent_requests WHERE id='perm-bound-starting'")?.status === "resolved", "explicit remove closed bound starting worker");
    expect(f2.app.store.get("SELECT status, decided_by FROM cli_agent_requests WHERE id='perm-bound-starting'")).toEqual({ status: "resolved", decided_by: "gone" });

    // 2. Cancelling paused Run B immediately converges `perm-lead-b` to `resolved/gone`.
    await f2.app.cliTeams.cancelRun(OWNER, runBId);
    expect(f2.app.store.get("SELECT status, decided_by FROM cli_agent_requests WHERE id='perm-lead-b'")).toEqual({ status: "resolved", decided_by: "gone" });

    // 3. Stopping unbound `agy-2` immediately converges `perm-proven-starting` via its `start_op_id` session binding.
    await f2.app.cliTeams.stopWorkerByUser(OWNER, runAId, "agy-2");
    expect(f2.app.store.get("SELECT status, decided_by FROM cli_agent_requests WHERE id='perm-proven-starting'")).toEqual({ status: "resolved", decided_by: "gone" });

    // 4. Finish sync, relink `perm-lead-a` with original ID (no duplicate review, no auto-approve), restore `leadA`, and answer cleanly.
    dev2.send({ type: "cli.sync.done", syncRoundId: cliResync2.syncRoundId });
    dev2.send({ type: "dcp.sync.done", syncRoundId: dcpReconcile2.syncRoundId, batchId: dcpReconcile2.batchId });
    await until(() => !f2.app.cliHub.isDeviceSyncing(dev2.id), "dev2 synced");

    dev2.send({ type: "cli.request", ref: leadARef, id: "perm-lead-a", kind: "permission", tool: "Bash", summary: "活跃主控审批", expiresAt: Date.now() + 180_000 });
    dev2.send({ type: "cli.request", ref: lateStartRef, id: "perm-late-start", kind: "permission", tool: "Bash", summary: "从设备操作记录恢复的启动审批", expiresAt: Date.now() + 180_000 });
    await wait(40);
    expect(f2.app.cliHub.requests(lateStartKey).map(r => r.id)).toEqual(["perm-late-start"]);
    expect(f2.app.cliHub.requests(leadAKey).map((r) => r.id)).toEqual(["perm-lead-a"]);
    expect(reviewCalls).toEqual([]);
    expect(answerOps2).toHaveLength(0);

    dev2.sessions([
      { engine: "agy", nativeId: "guard-lead-a", configDir: "C:/cfg", cwd: "C:/repo", title: "活跃主控A", state: "waiting", liveIn: "background", sendVia: "acp", lastActivityAt: Date.now() },
    ]);
    await until(() => f2.app.cliHub.session(leadAKey)?.state === "waiting", "leadA reappeared");
    expect((await f2.call("cli-agents/answer", { id: "perm-lead-a", decision: "allow" })).status).toBe(200);
    expect(answerOps2.some((a) => a.id === "perm-lead-a" && a.decision === "allow")).toBe(true);
  });

  it("exposes sleeping cloud computers in nex devices, supports explicit nex wake, and auto-wakes on nex start --device", async () => {
    const f = await fixture();
    const mac = await connectDevice(f, "Mac Air", CAP.features, "darwin");
    const grok = await connectDevice(f, "Grok 云电脑", CAP.features, "linux", { engines: ["claude", "codex", "pi"] });
    mac.sessions([
      { engine: "claude", nativeId: "lead-wake", configDir: "/cfg", cwd: "/repo", title: "主会话", state: "idle", liveIn: "nexbot", terminal: "hc://lead-wake", lastActivityAt: Date.now() },
    ], { full: true });
    grok.sessions([], { full: true });
    await until(() => f.app.cliHub.isSessionsSynced(mac.id) && f.app.cliHub.isSessionsSynced(grok.id), "both devices synced");

    // Put Grok cloud computer to sleep; lastCaps preserves cached engines for read-only discovery.
    await grok.disconnect();
    await until(() => !f.app.cliHub.isDeviceOnline(grok.id), "grok sleeping");

    let wakeCalls = 0;
    f.app.cliHub.wakeableDevicesProvider = () => new Set([grok.id]);
    f.app.cliHub.wakeInfoProvider = (deviceId) => (
      deviceId === grok.id ? { wakeable: true, wakeState: "idle" } : undefined
    );
    f.app.cliHub.onWakeDevice = async (deviceId) => {
      wakeCalls += 1;
      if (deviceId !== grok.id) return { ok: false, online: false, detail: "不支持唤醒" };
      await grok.reconnect();
      grok.sessions([], { full: true });
      await until(() => f.app.cliHub.isDeviceOnline(grok.id), "grok online after wake");
      return { ok: true, online: true, detail: "已唤醒" };
    };

    const leadRef: CliSessionRef = "claude:lead-wake";

    // 1. nex devices lists sleeping device with cached engines and never fires wake webhook.
    const listed = await mac.teamCall(leadRef, "devices", {});
    expect(listed.ok).toBe(true);
    expect(wakeCalls).toBe(0);
    expect(listed.data?.devices).toEqual(expect.arrayContaining([
      expect.objectContaining({ id: mac.id, status: "online", online: true }),
      expect.objectContaining({ id: grok.id, name: "Grok 云电脑", status: "sleeping", online: false, wakeable: true, engines: ["claude", "codex", "pi"] }),
    ]));
    expect(String(listed.text)).toContain("休眠（可唤醒）");

    // 2. Read-only nex agents --device refuses sleeping device without burning wake quota.
    const agentsWhileSleeping = await mac.teamCall(leadRef, "agents", { device: "Grok 云电脑" });
    expect(agentsWhileSleeping.ok).toBe(false);
    expect(String(agentsWhileSleeping.error)).toContain("正在休眠");
    expect(String(agentsWhileSleeping.error)).toContain("nex wake");
    expect(wakeCalls).toBe(0);

    // 3. Explicit nex wake wakes the cloud computer once, and repeats idempotently without re-firing webhook.
    const woke = await mac.teamCall(leadRef, "wake", { device: "Grok 云电脑" });
    expect(woke.ok).toBe(true);
    expect(woke.data).toMatchObject({ deviceId: grok.id, status: "online", online: true, woke: true });
    expect(wakeCalls).toBe(1);

    const wokeAgain = await mac.teamCall(leadRef, "wake", { device: "Grok 云电脑" });
    expect(wokeAgain.ok).toBe(true);
    expect(wokeAgain.data).toMatchObject({ deviceId: grok.id, status: "online", alreadyOnline: true });
    expect(wakeCalls).toBe(1);

    // 4. Put Grok back to sleep: bad --cwd must fail BEFORE waking; valid nex start --device auto-wakes & launches.
    await grok.disconnect();
    await until(() => !f.app.cliHub.isDeviceOnline(grok.id), "grok sleeping again");

    const badCwd = await mac.teamCall(leadRef, "start", {
      agent: "codex",
      device: "Grok 云电脑",
      cwd: "relative/not-abs",
      title: "非法目录不应唤醒",
      body: "测试目录前置校验",
    });
    expect(badCwd.ok).toBe(false);
    expect(wakeCalls).toBe(1);

    const started = await mac.teamCall(leadRef, "start", {
      agent: "codex",
      device: "Grok 云电脑",
      cwd: "/workspace/repo",
      title: "云电脑跑编译",
      body: "执行 cargo test",
    });
    expect(started.ok).toBe(true);
    expect(wakeCalls).toBe(2);
    expect(grok.started).toHaveLength(1);
    expect(grok.started[0]).toMatchObject({ engine: "codex", cwd: "/workspace/repo" });

    // 5. Workers cannot invoke nex wake.
    const workerRef = grok.started[0]!.ref as CliSessionRef;
    const workerWake = await grok.teamCall(workerRef, "wake", { device: mac.id });
    expect(workerWake.ok).toBe(false);
    expect(String(workerWake.error)).toContain("仅主会话");
  }, 60_000);

  it("isolates ordinary follow-up mails by assignmentId, preserves original task.spec, and rejects late ask/escalate/note", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const originalSpec = "原始任务约束：仅修改 src/auth/ 目录，禁止修改数据库迁移文件，保持只读验证。";
    const start = await dev.teamCall(leadRef, "start", {
      agent: "codex",
      role: "实现",
      title: "修复鉴权回归",
      body: originalSpec,
      in: "here",
    });
    expect(start.ok).toBe(true);
    const runId = String(start.data.runId);
    const workerRef = dev.started[0]!.ref as CliSessionRef;
    const workerRow = f.app.store.get("SELECT * FROM cli_team_workers WHERE run_id=?", runId)!;
    const workerId = String(workerRow.id);
    const workerRecipient = `worker:${workerId}`;

    // 1. Round 1 nex task exposes current assignmentId and matching report/ask/escalate hints.
    const r1Task = await dev.teamCall(workerRef, "task");
    expect(r1Task.ok).toBe(true);
    const assign1 = String(r1Task.data.assignmentId ?? "");
    expect(assign1).toBeTruthy();
    expect(r1Task.text).toContain(`指派编号（assignmentId）：${assign1}`);
    expect(r1Task.text).toContain(`nex report --assignment ${assign1}`);
    expect(r1Task.text).toContain(`nex ask --assignment ${assign1}`);

    // Late report settles Round 1 dispatch while run remains active; late ask/escalate/note MUST be rejected.
    const r1Report = await dev.teamCall(workerRef, "report", { outcome: "succeeded", assignmentId: assign1, brief: "首轮已完成", body: "首轮完成" });
    expect(r1Report.ok).toBe(true);
    expect((await dev.teamCall(workerRef, "ask", { assignmentId: assign1, text: "已汇报后还能问吗" })).ok).toBe(false);
    expect((await dev.teamCall(workerRef, "escalate", { assignmentId: assign1, body: "已汇报后还能升级吗" })).ok).toBe(false);
    expect((await dev.teamCall(workerRef, "note", { assignmentId: assign1, text: "已汇报后还能备注吗" })).ok).toBe(false);
    const leadQuestionsAfterReported = f.app.store.all("SELECT id FROM cli_team_mail WHERE run_id=? AND recipient='lead' AND type IN ('question','escalation')", runId);
    expect(leadQuestionsAfterReported).toHaveLength(0);

    // 2. Pause automation, inject stale/missing-assignmentId unread mails BEFORE sending Round 2 follow-up.
    expect((await f.call("cli-agents/pause", { paused: true }, "PUT")).status).toBe(200);
    const now = Date.now();
    f.app.store.insert("cli_team_mail", {
      id: "stale-r1-msg", run_id: runId, seq: 90, sender: "lead", recipient: workerRecipient,
      type: "message", subject: "旧指派遗留消息", body: f.app.store.encrypt("来自旧 assign1 的残留消息"),
      payload_json: JSON.stringify({ assignmentId: assign1 }), status: "pending", created_at: now,
    });
    f.app.store.insert("cli_team_mail", {
      id: "legacy-missing-assign", run_id: runId, seq: 91, sender: "lead", recipient: workerRecipient,
      type: "message", subject: "缺编号消息", body: f.app.store.encrypt("未绑定 assignmentId 的消息"),
      payload_json: JSON.stringify({ cardKind: "followup" }), status: "pending", created_at: now + 1,
    });

    const followSend = await dev.teamCall(leadRef, "send", { worker: String(workerRow.name), body: "第二轮跟进：补充 edge-case 单测。" });
    expect(followSend.ok).toBe(true);
    const assign2 = String(followSend.data.assignmentId ?? "");
    expect(assign2).toBeTruthy();
    expect(assign2).not.toBe(assign1);
    const suppSend = await dev.teamCall(leadRef, "send", { worker: String(workerRow.name), body: "补充参数校验要点。" });
    expect(suppSend.ok).toBe(true);
    expect(String(suppSend.data.assignmentId ?? "")).toBe(assign2);

    // 3. Round 2 nex task MUST keep original task.spec intact, surface followUp separately, and ONLY read/consume assign2 mails.
    const r2Task = await dev.teamCall(workerRef, "task");
    expect(r2Task.ok).toBe(true);
    expect(r2Task.data.assignmentId).toBe(assign2);
    expect(r2Task.data.spec).toBe(originalSpec);
    expect(r2Task.data.followUp).toBe("第二轮跟进：补充 edge-case 单测。");
    expect(r2Task.text).toContain(`## 任务说明\n${originalSpec}`);
    expect(r2Task.text).toContain("## 本轮跟进要求\n第二轮跟进：补充 edge-case 单测。");
    expect(r2Task.text).toContain("补充参数校验要点。");
    expect(r2Task.text).toContain(`nex ask --assignment ${assign2}`);
    expect(r2Task.text).toContain(`nex report --assignment ${assign2}`);
    expect(r2Task.text).not.toContain("来自旧 assign1 的残留消息");
    expect(r2Task.text).not.toContain("未绑定 assignmentId 的消息");

    // Stale and missing-assignmentId messages must stay unconsumed (read_at IS NULL).
    expect(f.app.store.get("SELECT status, read_at FROM cli_team_mail WHERE id='stale-r1-msg'")).toMatchObject({ status: "pending", read_at: null });
    expect(f.app.store.get("SELECT status, read_at FROM cli_team_mail WHERE id='legacy-missing-assign'")).toMatchObject({ status: "pending", read_at: null });
    expect((await dev.teamCall(workerRef, "inbox")).data?.messages).toHaveLength(0);
    expect(f.app.store.get("SELECT status, read_at FROM cli_team_mail WHERE id='stale-r1-msg'")).toMatchObject({ status: "pending", read_at: null });

    // 4. Round 2 ask/escalate/note require matching assign2 and must not mutate progress_note with missing/stale id.
    expect((await dev.teamCall(workerRef, "ask", { text: "缺少 assignmentId" })).ok).toBe(false);
    expect((await dev.teamCall(workerRef, "ask", { assignmentId: assign1, text: "旧 assignmentId" })).ok).toBe(false);
    expect((await dev.teamCall(workerRef, "escalate", { assignmentId: assign1, body: "旧 assignmentId 升级" })).ok).toBe(false);
    expect((await dev.teamCall(workerRef, "note", { text: "Round 2 缺 assignmentId 备注" })).ok).toBe(false);
    expect((await dev.teamCall(workerRef, "note", { assignmentId: assign1, text: "旧 assignmentId 备注" })).ok).toBe(false);
    expect(f.app.store.get("SELECT progress_note FROM cli_team_workers WHERE id=?", String(workerRow.id))?.progress_note).toBeNull();

    const validAsk2 = await dev.teamCall(workerRef, "ask", { assignmentId: assign2, text: "edge-case 确认" });
    expect(validAsk2.ok).toBe(true);
    expect(validAsk2.data.assignmentId).toBe(assign2);
    const storedAskPayload = JSON.parse(String(f.app.store.get("SELECT payload_json FROM cli_team_mail WHERE id=?", String(validAsk2.data.mailId))?.payload_json ?? "{}"));
    expect(storedAskPayload.assignmentId).toBe(assign2);

    const validNote2 = await dev.teamCall(workerRef, "note", { assignmentId: assign2, text: "Round 2 进行中" });
    expect(validNote2.ok).toBe(true);
    expect((await dev.teamCall(workerRef, "note", { assignmentId: assign1, text: "旧轮次覆盖尝试" })).ok).toBe(false);
    const storedProgressNote = f.app.store.get("SELECT progress_note FROM cli_team_workers WHERE id=?", String(workerRow.id))?.progress_note;
    expect(f.app.store.decrypt(String(storedProgressNote))).toBe("Round 2 进行中");

    // Report Round 2, then finish run -> historical run must reject note too.
    expect((await f.call("cli-agents/pause", { paused: false }, "PUT")).status).toBe(200);
    expect((await dev.teamCall(workerRef, "report", { outcome: "succeeded", assignmentId: assign2, brief: "第二轮完成", body: "done" })).ok).toBe(true);
    expect((await dev.teamCall(workerRef, "note", { assignmentId: assign2, text: "汇报后迟到备注" })).ok).toBe(false);
    expect((await dev.teamCall(leadRef, "done", { body: "全部完成" })).ok).toBe(true);
    expect((await dev.teamCall(workerRef, "note", { assignmentId: assign2, text: "finished run 迟到备注" })).ok).toBe(false);
  }, 60_000);
});
