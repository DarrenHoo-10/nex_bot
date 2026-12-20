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
import { CLI_ENGINES, CLI_FEATURES, MAX_SEND_TEXT, parseCliOpArgs, parseCoreCliMessage, parseDeviceCliMessage, parseServerMessage, type CliSessionRef, type DeviceCliMessage } from "../../../shared/cli-agents.ts";
import {
  buildTeamReportBrief,
  detectDirectAgentCliBypass,
  formatWorkerStats,
  isPureNexCommand,
  isSafeDirectAgentCliArgs,
  parseTeamWorker,
  summarizeFindingCounts,
} from "../../../shared/cli-team.ts";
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

async function fixture(tuning: NonNullable<AppOptions["cliAgents"]> = { graceMs: 0, opTimeoutMs: 2000 }) {
  const root = tempDir();
  const app = await createPersonalApp({
    dir: root,
    key: randomBytes(32),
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
  };
  teams.userInputGuardMs = 50;
  teams.deliveryRetryMs = 30;
  teams.nudgeDelayMs = 80;
  cleanups.push(() => app.close());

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
  return { app, root, call, get };
}

interface FakeDevice {
  id: string;
  token: string;
  ws: WebSocket;
  msgs: Array<Record<string, any>>;
  seq: number;
  sentTexts: Array<{ ref: string; text: string }>;
  started: Array<{ engine: string; cwd: string; ref: string; team?: Record<string, unknown>; permissions?: string; model?: string; effort?: string; worktree?: Record<string, unknown> }>;
  archivedOps: Array<{ ref: string; archived: boolean }>;
  interruptedRefs: string[];
  onOp: (message: Record<string, any>) => Record<string, any> | Promise<Record<string, any> | undefined> | undefined;
  send(message: unknown): void;
  sessions(upserts: unknown[], extra?: { full?: boolean; removes?: string[]; seq?: number }): void;
  turn(ref: string, turn: number): void;
  teamCall(ref: CliSessionRef | null, command: string, args?: Record<string, unknown>, requestId?: string): Promise<Record<string, any>>;
  disconnect(): Promise<void>;
  reconnect(): Promise<void>;
}

async function connectDevice(f: Awaited<ReturnType<typeof fixture>>, name = "win-dev", features = CAP.features, platform = "win32"): Promise<FakeDevice> {
  const pair = (await f.call("devices", { name })).data as { deviceId: string; token: string };
  const origin = f.app.origin.replace("http:", "ws:");
  let workerSeq = 0;

  const device: FakeDevice = {
    id: String(pair.deviceId),
    token: String(pair.token),
    ws: undefined as unknown as WebSocket,
    msgs: [],
    seq: 0,
    sentTexts: [],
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
          liveIn: engine === "agy" ? "background" : "nexbot",
          sendVia: engine === "agy" ? "acp" : "terminal",
          ...(engine === "agy" ? {} : { terminal: `hc://${nativeId}` }),
          lastActivityAt: Date.now(),
        }]);
        return {
          ok: true,
          result: { ref, ...(engine === "agy" ? {} : { terminal: `hc://${nativeId}` }), cwd },
        };
      }
      if (message.op === "send") {
        device.sentTexts.push({ ref: String(message.args.ref), text: String(message.args.text) });
        return { ok: true, result: { turn: 1, started: true, delivery: "confirmed" } };
      }
      if (message.op === "interrupt") {
        device.interruptedRefs.push(String(message.args.ref));
        return { ok: true, result: { outcome: "interrupted" } };
      }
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
    async teamCall(ref, command, args = {}, requestId) {
      const callId = `call-${Math.random().toString(36).slice(2, 10)}`;
      device.send({ type: "cli.team.call", callId, ...(requestId ? { requestId } : {}), ref, command, args });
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
        read: true,
        exec: true,
        computer: false,
        platform,
        identity: { hostname: name, supported: ["device.info"] },
        cliAgents: { ...CAP, features },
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
    expect(isPureNexCommand("nex start agy --role 实现 --title \"登录限流\" --file C:\\tmp\\plan.md")).toBe(true);
    expect(isPureNexCommand("nex start agy --cwd D:\\work\\other --title \"跨仓评审\" --file .nex-team\\review.md")).toBe(true);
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

  it("scopes native launcher credentials to devices and open, and revokes them on link loss", async () => {
    const dir = tempDir();
    const server = new HookServer({
      dir, emit: () => true, turns: new TurnTracker(() => true), active: () => true, isLive: () => true,
      enableHttpFallback: true, socketDir: dir,
      nativeOpen: async (command, args) => ({ ok: true, data: { command, ...args } }),
      teamCall: async () => ({ ok: true, text: "managed" }),
      secretCall: async () => ({ ok: true, text: "private" }),
    });
    cleanups.push(() => server.close());
    await server.start();
    const { binDir, mcpScript } = ensureTeamBin(dir, process.execPath);
    const token = server.issueOpenToken();
    const env = { ...process.env, NEX_SESSION: token, NEX_HTTP: server.httpUrl!, NEX_PIPE: undefined };
    const script = path.join(binDir, "nex.mjs");
    const spec = path.join(dir, "prompt.md");
    writeFileSync(spec, "检查入口\n仅审查");
    const devices = await runNode(script, ["devices", "--json"], env);
    expect(JSON.parse(devices.stdout)).toMatchObject({ ok: true, data: { command: "devices" } });
    const listed = await runNode(script, ["open", "--list", "--device=Mac Air", "--json"], env);
    expect(JSON.parse(listed.stdout)).toMatchObject({ ok: true, data: { command: "open", list: true, device: "Mac Air" } });
    const opened = await runNode(script, ["open", "agy", "--device", "Mac Air", "--cwd", "~/Projects/app", "--file", spec, "--json"], env);
    expect(JSON.parse(opened.stdout)).toMatchObject({ ok: true, data: { agent: "agy", device: "Mac Air", cwd: "~/Projects/app", body: "检查入口\n仅审查" } });
    for (const args of [["start", "agy"], ["secret", "list"], ["todo", "list"], ["status"]]) {
      expect((await runNode(script, args, env)).code).toBe(1);
    }
    const mcp = await runNode(mcpScript, [], { ...env, NEX_SESSION: server.sessionTokenFor("codex:managed") },
      JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "nex_open", arguments: { agent: "zcode" } } }) + "\n");
    expect(JSON.parse(mcp.stdout).result.content[0].text).toBe("managed");
    server.linkLost();
    expect((await runNode(script, ["open", "agy"], { ...env, NEX_PIPE: server.pipe })).code).toBe(1);
    expect(isPureNexCommand("nex open agy")).toBe(false);
  });

  it("builds single-launch Codex MCP flags and lead instructions", () => {
    expect(leadInstruction("off")).toBe("");
    expect(leadInstruction("prompt")).toContain("nex guide");
    expect(leadInstruction("prompt")).toContain("仅在用户要求");
    expect(leadInstruction("auto")).toContain("并行/独立审查");

    const args = codexMcpArgs({
      node: "C:\\node\\node.exe",
      mcpScript: "C:\\data\\nex-mcp.mjs",
      pipe: "\\\\.\\pipe\\nexbot-hook-test",
      sessionToken: "abc.codex:1",
      allowInAsk: true,
    });
    expect(args).toContain(`mcp_servers.${CODEX_NEX_MCP_SERVER}.tools.nex_models.approval_mode="approve"`);
    expect(args).not.toContain(`mcp_servers.${CODEX_NEX_MCP_SERVER}.tools.nex_start.approval_mode="approve"`);
    expect(args).not.toContain(`mcp_servers.${CODEX_NEX_MCP_SERVER}.tools.nex_open.approval_mode="approve"`);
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
      ["start", "codex", "--title", "测试", "--cwd", dir, "--file", specFile],
      { ...process.env, NEX_PIPE: server.pipe, NEX_SESSION: agyToken },
    );
    expect(pipeRun.code).toBe(0);
    expect(pipeRun.stdout).toContain("OK:agy:real-agy-1:start:中文任务说明 100% \"quoted\"");
    expect(seen.at(-1)).toMatchObject({ command: "start", args: { agent: "codex", cwd: dir } });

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

  it("opens standalone sessions from managed and native projects without creating a team", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const listed = await dev.teamCall(leadRef, "open", { list: true });
    expect(listed.data.agents).toEqual(expect.arrayContaining([...CLI_ENGINES]));
    expect(dev.started).toHaveLength(0);
    const managed = await dev.teamCall(leadRef, "open", { agent: "codex", model: "gpt-5.4", effort: "high", body: "检查入口" });
    expect(managed).toMatchObject({ ok: true, data: { key: `${dev.id}:codex:w-1`, queued: true } });
    expect(dev.started[0]).toMatchObject({ cwd: "C:/repo", permissions: "full", model: "gpt-5.4", effort: "high" });
    await until(() => dev.sentTexts.some((s) => s.ref === "codex:w-1" && s.text.includes("检查入口")));
    expect(dev.sentTexts[0].text).toContain("不是用户本人");
    expect(f.app.cliWorkbench.find(managed.data.key)).toMatchObject({ kind: "main", parent_id: null });
    const cwd = "C:/native";
    for (const engine of CLI_ENGINES) {
      const row = { engine, nativeId: `native-${engine}`, configDir: "C:/cfg", cwd, title: "native", state: "running",
        liveIn: engine === "zcode" ? "background" : "terminal", lastActivityAt: Date.now() };
      const key = `${dev.id}:${engine}:${row.nativeId}`;
      dev.sessions([row]);
      await until(() => f.app.cliHub.session(key)?.state === "running");
      const result = await dev.teamCall(null, "open", { agent: engine, sourceCwd: cwd });
      expect(result).toMatchObject({ ok: true, data: { deviceId: dev.id, cwd, engine, permissions: "full", queued: false } });
      expect(dev.started.at(-1)).toMatchObject({ engine, permissions: "full" });
      dev.sessions([{ ...row, state: "stopped" }]);
      await until(() => f.app.cliHub.session(key)?.state === "stopped");
    }
    expect(dev.started.every((s) => !s.team)).toBe(true);
    expect(dev.sentTexts).toHaveLength(1);
  });

  it("routes a managed launch by name and a native launch by ID, resolving ~ on the target", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const mac = await connectDevice(f, "Mac Air", CAP.features, "macos");
    const macCwd = "/Users/other/Projects/My App";
    mac.sessions([{ engine: "claude", nativeId: "outside", configDir: "/Users/other/.claude", cwd: macCwd,
      title: "private project", state: "running", liveIn: "terminal", lastActivityAt: Date.now() }], { full: true });
    await until(() => f.app.cliHub.session(`${mac.id}:claude:outside`)?.online);
    const onOp = mac.onOp;
    mac.onOp = (m) => m.op === "dirs" ? { ok: true, result: { path: "", exists: true, entries: [
      { name: "home", path: "/Users/other" }, { name: "/", path: "/" },
    ] } } : onOp(m);
    const directory = await dev.teamCall(leadRef, "devices");
    expect(directory.data.devices).toContainEqual({ id: mac.id, name: "Mac Air", platform: "macos", online: true, local: false, engines: expect.arrayContaining(["codex"]) });
    expect(JSON.stringify(directory)).not.toContain("/Users/other");
    expect(JSON.stringify(directory)).not.toContain(mac.token);
    expect((await dev.teamCall(leadRef, "open", { list: true, device: "Mac Air" })).data.deviceId).toBe(mac.id);
    expect(mac.started).toHaveLength(0);
    const result = await dev.teamCall(leadRef, "open", { device: "Mac Air", cwd: "~/Projects/My App", agent: "codex", text: "检查 macOS" });
    expect(result).toMatchObject({ ok: true, data: { key: `${mac.id}:codex:w-1`, deviceId: mac.id, cwd: macCwd, queued: true } });
    expect(mac.started).toMatchObject([{ cwd: macCwd, engine: "codex", permissions: "full" }]);
    await until(() => mac.sentTexts.some((s) => s.ref === "codex:w-1" && s.text.includes("检查 macOS")));
    expect(dev.started).toHaveLength(0);
    expect(dev.sentTexts).toHaveLength(0);
    const native = { sourceCwd: macCwd, device: dev.id, cwd: "D:\\Projects\\app", agent: "agy" };
    expect((await mac.teamCall(null, "devices", { sourceCwd: macCwd })).data.devices).toContainEqual(expect.objectContaining({ id: dev.id, local: false }));
    expect((await mac.teamCall(null, "open", { ...native, sourceCwd: "/no/live/session" })).ok).toBe(false);
    expect((await mac.teamCall(null, "open", native)).data).toMatchObject({ deviceId: dev.id, cwd: native.cwd, queued: false });
    expect(dev.started).toMatchObject([{ cwd: native.cwd, engine: "agy", permissions: "full" }]);
  });

  it("never guesses a device, remote directory or engine and never falls back to the source", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const remote = await connectDevice(f, "Build", CAP.features, "linux");
    const duplicate = await connectDevice(f, "Build", CAP.features, "linux");
    const open = (device: string, cwd?: string) => dev.teamCall(leadRef, "open", { device, agent: "codex", cwd });
    expect((await open("Build", "/repo")).error).toContain("同名");
    expect((await open("missing", "/repo")).ok).toBe(false);
    for (const cwd of [undefined, "relative", "C:/repo", "~/../other", "/repo/../other", "//host/share"]) {
      expect((await open(remote.id, cwd)).ok).toBe(false);
    }
    expect((await open(remote.id, "/repo")).data.deviceId).toBe(remote.id);
    await remote.disconnect();
    await until(() => f.app.cliHub.linkGen(remote.id) === undefined);
    expect((await open(remote.id, "/repo")).error).toContain("离线");
    expect((await open("Build", "/repo")).error).toContain("同名");
    expect(remote.started).toHaveLength(1);
    expect(duplicate.started).toHaveLength(0);
    expect(dev.started).toHaveLength(0);
  });

  it("rechecks dispatch authorization after resolving a remote home", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const remote = await connectDevice(f, "remote", CAP.features, "linux");
    const onOp = remote.onOp;
    remote.onOp = (m) => {
      if (m.op !== "dirs") return onOp(m);
      f.app.cliHub.setAutomationPaused("user", true);
      return { ok: true, result: { path: "", exists: true, entries: [{ name: "home", path: "/home/test" }] } };
    };
    const result = await dev.teamCall(leadRef, "open", { agent: "claude", device: remote.id, cwd: "~/repo" });
    expect(result.ok).toBe(false);
    expect(result.error).toContain("暂停");
    expect(remote.started).toHaveLength(0);
  });

  it("rejects forged scope, worker recursion, paused automation and invalid prompts before launching", async () => {
    const { f, dev, leadRef } = await launchFixture();
    const request = { type: "cli.team.call", callId: "open-1", ref: null, command: "start", args: { sourceCwd: "C:/repo" } };
    expect(parseDeviceCliMessage(request)).toBeNull();
    expect(parseDeviceCliMessage({ ...request, command: "open", args: { sourceCwd: "relative", cwd: "C:/repo" } })).toBeNull();
    expect(parseDeviceCliMessage({ ...request, command: "devices", args: { cwd: "C:/repo" } })).toBeNull();
    expect((await dev.teamCall(null, "open", { sourceCwd: "C:/repo", agent: "agy" })).ok).toBe(false);
    for (const args of [{ cwd: "C:/other" }, { deviceId: "another" }, { permissions: "full" }, { text: "x".repeat(MAX_SEND_TEXT) }, { effort: "never" }]) {
      expect((await dev.teamCall(leadRef, "open", { agent: "codex", ...args })).ok).toBe(false);
    }
    f.app.cliTeams.saveSettings({ dispatchMode: "off" });
    expect((await dev.teamCall(leadRef, "open", { agent: "claude" })).ok).toBe(false);
    f.app.cliTeams.saveSettings({ dispatchMode: "prompt", enabledEngines: ["agy"] });
    expect((await dev.teamCall(leadRef, "open", { agent: "claude" })).ok).toBe(false);
    await f.call("cli-agents/pause", { paused: true }, "PUT");
    expect((await dev.teamCall(leadRef, "open", { agent: "agy" })).ok).toBe(false);
    await f.call("cli-agents/pause", { paused: false }, "PUT");
    expect(dev.started).toHaveLength(0);
    expect((await dev.teamCall(leadRef, "start", { agent: "agy", title: "检查", body: "检查" })).ok).toBe(true);
    expect((await dev.teamCall(dev.started[0].ref as CliSessionRef, "open", { agent: "agy" })).ok).toBe(false);
    expect(dev.started).toHaveLength(1);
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

  it.each([
    { engine: "codex", permissions: "readonly" },
    { engine: "claude", permissions: "plan" },
  ] as const)("opens independent sessions with full access without changing the $permissions caller", async ({ engine, permissions }) => {
    const { f, dev } = await launchFixture();
    const caller = await f.app.cliHub.start("user", dev.id, engine, "C:/repo", undefined, { permissions });
    const ref = dev.started[0].ref as CliSessionRef;
    expect((await dev.teamCall(ref, "open", { list: true })).data.agents).toEqual(expect.arrayContaining([...CLI_ENGINES]));
    for (const agent of CLI_ENGINES) {
      expect(await dev.teamCall(ref, "open", { agent })).toMatchObject({ ok: true, data: { engine: agent, permissions: "full" } });
    }
    expect(dev.started.slice(1).map((s) => s.permissions)).toEqual(CLI_ENGINES.map(() => "full"));
    expect(f.app.cliHub.session(caller.key)?.permissions).toBe(permissions);
  });

  it("does not offer or launch sessions on executors that cannot take full permissions", async () => {
    const { dev, leadRef } = await launchFixture(CLI_FEATURES.filter((feature) => feature !== "permissions"));
    expect((await dev.teamCall(leadRef, "open", { list: true })).data.agents).toEqual([]);
    expect((await dev.teamCall(leadRef, "open", { agent: "codex" })).ok).toBe(false);
    expect((await dev.teamCall(leadRef, "start", { agent: "agy", title: "检查", body: "检查" })).ok).toBe(false);
    expect(dev.started).toHaveLength(0);
  });

  it("does not retry an unconfirmed launch or claim that a first message was sent", async () => {
    const { dev, leadRef } = await launchFixture();
    dev.onOp = () => ({ ok: false, error: { code: "unknown" } });
    const result = await dev.teamCall(leadRef, "open", { agent: "agy", text: "检查" });
    expect(result).toMatchObject({ ok: false, uncertain: true });
    expect(dev.msgs.filter((m) => m.op === "start")).toHaveLength(1);
    expect(dev.msgs.filter((m) => m.op === "send")).toHaveLength(0);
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

    // 4. Lead sends follow-up to agy-1 (opens round 2), AGY reports again
    const followUp = await dev.teamCall(leadRef, "send", { worker: "agy-1", body: "请修复 trustedProxies 校验" });
    expect(followUp.ok).toBe(true);
    expect(followUp.data?.followUp).toBe(true);
    await until(() => dev.sentTexts.some((s) => s.ref === agyRef && s.text.includes("trustedProxies")), "agy follow-up delivered");
    const agyReport2 = await dev.teamCall(agyRef, "report", { outcome: "succeeded", body: "已修复并补测。" });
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

    const s1 = await dev.teamCall(leadRef, "start", { agent: "agy", title: "丢失回执1", body: "恢复启动", in: "worktree" });
    expect(s1.ok).toBe(false);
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
    expect(s2.ok).toBe(false);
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

    // agy-2 reports fixes -> footer MUST direct lead to `nex send codex-1` for re-review!
    expect((await dev.teamCall(implRef, "report", { outcome: "succeeded", brief: "已修复触摸重复入队与长按空格 2 个问题。" })).ok).toBe(true);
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
    expect((await dev.teamCall(ref, "report", { outcome: "failed", body: "中断" })).ok).toBe(true);
    const path = `cli-agents/teams/${started.data.runId}/workers/codex-1/retry`;
    expect((await f.call(path, { requestId: "follow-up-only" })).status).toBe(200);
    const task = f.app.store.get("SELECT spec, launch_json FROM cli_team_tasks WHERE id LIKE 'retry_%'")!;
    expect(f.app.store.decrypt(String(task.spec))).toBe("只检查结果");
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
    expect((await dev.teamCall(agyRef, "report", { outcome: "succeeded", body: "第二轮完成" })).ok).toBe(true);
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

  it("enforces fail-closed durable receipts for mutating nex open (including ref=null native calls) while keeping devices and open --list read-only", async () => {
    const f = await fixture();
    const dev = await connectDevice(f);
    const leadRef: CliSessionRef = "claude:lead-open-idem";
    const leadKey = `${dev.id}:${leadRef}`;
    const nativeCwd = "C:/native-open-repo";
    dev.sessions([
      {
        engine: "claude", nativeId: "lead-open-idem", configDir: "C:/cfg", cwd: "C:/repo", title: "managed open",
        state: "idle", liveIn: "nexbot", sendVia: "inbox", terminal: "hc://lead-open-idem", lastActivityAt: Date.now(),
      },
      {
        engine: "codex", nativeId: "native-open-1", configDir: "C:/cfg", cwd: nativeCwd, title: "native open",
        state: "running", liveIn: "terminal", lastActivityAt: Date.now(),
      },
    ], { full: true });
    await until(() => f.app.cliHub.session(leadKey) && f.app.cliHub.session(`${dev.id}:codex:native-open-1`)?.state === "running", "sessions registered");

    // 1. Native ref === null mutating `open` with the SAME requestId across DIFFERENT callIds MUST only create once.
    const nativeReqId = "req-native-open-0001";
    const firstNative = await dev.teamCall(null, "open", { agent: "codex", sourceCwd: nativeCwd }, nativeReqId);
    expect(firstNative).toMatchObject({ ok: true, requestId: nativeReqId, data: { deviceId: dev.id, cwd: nativeCwd, engine: "codex" } });
    expect(dev.started).toHaveLength(1);

    const replayNative = await dev.teamCall(null, "open", { agent: "codex", sourceCwd: nativeCwd }, nativeReqId);
    expect(replayNative).toEqual({ ...firstNative, callId: replayNative.callId });
    expect(dev.started).toHaveLength(1);

    // 2. Managed ref mutating `open` with the SAME requestId across DIFFERENT callIds MUST also deduplicate.
    const managedReqId = "req-managed-open-0002";
    const firstManaged = await dev.teamCall(leadRef, "open", { agent: "agy" }, managedReqId);
    expect(firstManaged).toMatchObject({ ok: true, requestId: managedReqId, data: { deviceId: dev.id, cwd: "C:/repo", engine: "agy" } });
    expect(dev.started).toHaveLength(2);

    const replayManaged = await dev.teamCall(leadRef, "open", { agent: "agy" }, managedReqId);
    expect(replayManaged).toEqual({ ...firstManaged, callId: replayManaged.callId });
    expect(dev.started).toHaveLength(2);

    // 3. When underlying start returns `unknown` for a tracked `open` requestId, receipt stays `unknown`
    //    and replaying the same requestId returns explicit `unknown` without launching again.
    const origOnOp = dev.onOp;
    let unknownStartCalls = 0;
    dev.onOp = (m) => {
      if (m.op === "start") {
        unknownStartCalls += 1;
        return { ok: false, error: { code: "unknown" } };
      }
      return origOnOp(m);
    };
    const unknownReqId = "req-native-open-unk-0003";
    const unkFirst = await dev.teamCall(null, "open", { agent: "claude", sourceCwd: nativeCwd }, unknownReqId);
    expect(unkFirst).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: unknownReqId });
    expect(unknownStartCalls).toBe(1);

    dev.onOp = origOnOp;
    const unkReplay = await dev.teamCall(null, "open", { agent: "claude", sourceCwd: nativeCwd }, unknownReqId);
    expect(unkReplay).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: unknownReqId });
    expect(dev.started).toHaveLength(2);

    // 4. Receipt DB write/read failures fail closed for mutating `open` with ZERO session launches,
    //    while read-only `devices` and `open --list` keep working normally.
    const origRun = f.app.store.run.bind(f.app.store);
    f.app.store.run = ((sql: string, ...params: unknown[]) => {
      if (sql.includes("INSERT INTO cli_team_call_receipts")) {
        throw new Error("SQLITE_READONLY: receipt insert blocked");
      }
      return origRun(sql, ...(params as Parameters<typeof origRun> extends [string, ...infer R] ? R : never));
    }) as typeof f.app.store.run;

    const blockedNativeOpen = await dev.teamCall(null, "open", { agent: "agy", sourceCwd: nativeCwd }, "req-open-ins-fail-1");
    expect(blockedNativeOpen).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-open-ins-fail-1" });
    const blockedManagedOpen = await dev.teamCall(leadRef, "open", { agent: "codex" }, "req-open-ins-fail-2");
    expect(blockedManagedOpen).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-open-ins-fail-2" });
    expect(dev.started).toHaveLength(2);

    // Read-only `devices` and `open --list` bypass receipt persistence and continue succeeding even when receipts DB fails!
    f.app.store.run = origRun;
    f.app.store.run("DROP TABLE cli_team_call_receipts");

    const nativeDevices = await dev.teamCall(null, "devices", { sourceCwd: nativeCwd });
    expect(nativeDevices.ok).toBe(true);
    expect(nativeDevices.data.devices).toEqual(expect.arrayContaining([expect.objectContaining({ id: dev.id, local: true })]));

    const managedList = await dev.teamCall(leadRef, "open", { list: true });
    expect(managedList.ok).toBe(true);
    expect(managedList.data.agents).toEqual(expect.arrayContaining(["claude", "codex", "agy"]));

    const nativeList = await dev.teamCall(null, "open", { list: true, sourceCwd: nativeCwd });
    expect(nativeList.ok).toBe(true);
    expect(nativeList.data.agents).toEqual(expect.arrayContaining(["claude", "codex", "agy"]));

    const droppedMutatingOpen = await dev.teamCall(null, "open", { agent: "agy", sourceCwd: nativeCwd }, "req-open-drop-fail-3");
    expect(droppedMutatingOpen).toMatchObject({ ok: false, status: "unknown", uncertain: true, requestId: "req-open-drop-fail-3" });
    expect(dev.started).toHaveLength(2);
  });
});
