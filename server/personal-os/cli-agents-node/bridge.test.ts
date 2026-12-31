import { appendFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { randomBytes } from "node:crypto";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { imageDimensions } from "../../../shared/provider-icon.ts";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { CLAUDE_SETTING_DRAFT_HINT, type CliOp, type CliOpArgs, type CliSessionRef, type DeviceCliMessage } from "../../../shared/cli-agents.ts";
import { TERM_INPUT, TERM_OUTPUT, decodeTermFrame, encodeTermFrame } from "../../../shared/cli-agent-frames.ts";
import { CliAgentBridge, type CliAgentBridgeOptions } from "./bridge.ts";
import type { DaemonPeer } from "./codex-daemon.ts";
import { sealCliFile } from "../cli-oss.ts";
import { FakeHc, type FakeTerminal } from "./fake-hc.ts";
import { HcError } from "./hc.ts";
import { codexReceipt } from "./codex-first-input.ts";
import type { CommandRunner } from "./liveness.ts";
import { renderCodexNativeMcpBlock } from "./native-nex-toml.ts";
import { leadInstruction, NEX_MCP_SOURCE } from "./team-cli.ts";

const CID = (n: number) => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;
const XID = (n: number) => `019a0000-0000-7000-8000-${String(n).padStart(12, "0")}`;
const LSTART = "Sun Nov 15 09:00:00 2026";
const run: CommandRunner = async (_file, args) => ({ code: 0, stdout: args[args.length - 1].split(",").map((p) => `${p} ${LSTART}`).join("\n") });

let root: string;
let dataDir: string;
let claudeDir: string;
let codexHome: string;
let workDir: string;
let hc: FakeHc;
const bridges: CliAgentBridge[] = [];

beforeEach(() => {
  root = mkdtempSync(path.join(os.tmpdir(), "cli-bridge-"));
  dataDir = path.join(root, "data");
  claudeDir = path.join(root, "claude");
  codexHome = path.join(root, "codex");
  workDir = path.join(root, "work");
  for (const dir of [dataDir, claudeDir, codexHome, workDir]) mkdirSync(dir, { recursive: true });
  hc = new FakeHc();
});
afterEach(async () => {
  for (const bridge of bridges.splice(0)) await bridge.detach();
  rmSync(root, { recursive: true, force: true });
});

function claudeTranscript(id: string, text: string, ageMs = 60_000, cwd = workDir, home = claudeDir): string {
  const folder = path.join(home, "projects", "proj");
  mkdirSync(folder, { recursive: true });
  const file = path.join(folder, `${id}.jsonl`);
  writeFileSync(
    file,
    JSON.stringify({ type: "user", uuid: `u-${id.slice(-4)}`, timestamp: new Date(Date.now() - ageMs).toISOString(), cwd, message: { role: "user", content: text } }) + "\n",
  );
  const mtime = new Date(Date.now() - ageMs);
  utimesSync(file, mtime, mtime);
  return file;
}

function claudeLive(pid: number, id: string, status: string): void {
  mkdirSync(path.join(claudeDir, "sessions"), { recursive: true });
  writeFileSync(path.join(claudeDir, "sessions", `${pid}.json`), JSON.stringify({ pid, sessionId: id, cwd: workDir, entrypoint: "cli", status, procStart: LSTART, updatedAt: Date.now() }));
}

function codexRollout(id: string, text: string, ageMs = 3_600_000, cwd = workDir, version = "0.99.0", home = codexHome): string {
  const day = new Date(Date.now() - ageMs);
  const folder = path.join(home, "sessions", String(day.getUTCFullYear()), String(day.getUTCMonth() + 1).padStart(2, "0"), String(day.getUTCDate()).padStart(2, "0"));
  mkdirSync(folder, { recursive: true });
  const file = path.join(folder, `rollout-2026-11-15T10-00-00-${id}.jsonl`);
  const at = new Date(Date.now() - ageMs).toISOString();
  writeFileSync(
    file,
    [
      JSON.stringify({ timestamp: at, type: "session_meta", payload: { id, cwd, originator: "codex_cli_rs", source: "cli", cli_version: version } }),
      JSON.stringify({ timestamp: at, type: "event_msg", payload: { type: "user_message", message: text } }),
    ].join("\n") + "\n",
  );
  const mtime = new Date(Date.now() - ageMs);
  utimesSync(file, mtime, mtime);
  return file;
}

async function until(check: () => boolean, ms = 5000): Promise<void> {
  const end = Date.now() + ms;
  while (!check()) {
    if (Date.now() > end) throw new Error("timed out");
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
}

function setup(extra: Partial<CliAgentBridgeOptions> = {}, options: { writer?: "yes" | "no" | "unknown" } = {}) {
  const messages: DeviceCliMessage[] = [];
  const frames: Uint8Array[] = [];
  const bridge = new CliAgentBridge({
    dir: dataDir,
    hc,
    binary: path.resolve("C:\\fake\\herdr-core\\herdr-core.exe"),
    claudeDirs: [claudeDir],
    codexHomes: [codexHome],
    discovery: { claudeLive: { isAlive: () => true, start: { platform: "linux", run } }, codex: { writer: () => options.writer ?? "no" }, coalesceMs: 0, liveMs: 50, historyMs: 100 },
    resolveCli: async (engine) => `/fake/bin/${engine}`,
    cliVersion: async () => "9.9.9",
    codexHasNoDaemonFlag: async () => true,
    prepareCodexThread: async ({ cwd }) => {
      codexRollout(XID(9), "", 0, cwd);
      return XID(9);
    },
    // the `codex fork` fallback below; one test passes its own app-server fork
    forkCodexThread: async () => { throw new Error("no app server in tests"); },
    homedir: path.join(root, "home"),
    env: { CODEX_HOME: codexHome },
    rowWaitMs: 500,
    settleMs: 1000,
    readerPollMs: 40,
    coalesceMs: 5,
    // the exact-argv tests below run without the Claude plugin; the hook tests turn it on
    pluginDir: null,
    // hermetic: never read this machine's system proxy; the network tests pass their own
    systemProxy: async () => ({}),
    // never signal a real process: the fake terminals' pids belong to nobody
    endProcess: async (pid) => hc.killPid(pid),
    ...extra,
  });
  bridges.push(bridge);
  const link = {
    json: (message: DeviceCliMessage) => (messages.push(message), true),
    binary: (frame: Uint8Array) => (frames.push(frame), true),
  };
  let counter = 0;
  const call = async <K extends CliOp>(op: K, args: CliOpArgs[K], opId = `op-${++counter}`, deadlineMs = 10_000) => {
    bridge.handle({ type: "cli.op", opId, op, args, deadlineMs });
    await until(() => messages.some((m) => m.type === "cli.reply" && m.opId === opId));
    return messages.filter((m) => m.type === "cli.reply" && m.opId === opId).at(-1) as Extract<DeviceCliMessage, { type: "cli.reply" }>;
  };
  const sessions = () => bridge.sessions();
  const start = async () => {
    await bridge.prepare();
    bridge.setScope("https://core.test", "ws-1");
    bridge.link(link);
    await until(() => messages.some((m) => m.type === "cli.sessions"));
  };
  return { bridge, messages, frames, link, call, sessions, start };
}

/** The CLI writes its transcript as soon as it starts. */
function claudeWritesTranscript(): void {
  hc.onRun = (terminal) => {
    const index = terminal.argv.findIndex((arg) => arg === "--session-id" || arg === "--resume");
    const id = terminal.argv[index + 1];
    if (terminal.argv.includes("--session-id")) claudeTranscript(id, "new session", 0, terminal.cwd, terminal.env.CLAUDE_CONFIG_DIR || claudeDir);
  };
}

describe("Harness upgrades", () => {
  it("refreshes the actual release status and skips the updater when already current", async () => {
    let version = "2.1.99";
    let calls = 0;
    const t = setup({
      resolveCli: async (engine) => engine === "claude" ? "/fixture/claude" : null,
      cliVersion: async () => `${version} (Claude Code)`,
      latestHarnessVersion: async () => "2.1.100",
      updateHarness: async () => { calls++; version = "2.1.100"; return { ok: true }; },
    });
    await t.start();
    const status = async (refresh: boolean) => (await t.call("harness_status", { refresh })).result;
    expect(await status(false)).toMatchObject({ harnesses: expect.arrayContaining([
      expect.objectContaining({ engine: "claude", version: "2.1.99", updateAvailable: true }),
    ]) });
    expect(await t.call("harness_upgrade", { engine: "claude" })).toMatchObject({
      result: { ok: true, upgraded: true, current: true, previousVersion: "2.1.99", version: "2.1.100" },
    });
    expect(await status(true)).toMatchObject({ harnesses: expect.arrayContaining([
      expect.objectContaining({ engine: "claude", version: "2.1.100", updateAvailable: false }),
    ]) });
    expect(await t.call("harness_upgrade", { engine: "claude" })).toMatchObject({ result: { ok: true, upgraded: false, current: true } });
    expect(calls).toBe(1);
  });

  it.each(["1.2.4", undefined])("does not claim an unchanged version is current after exit 0 (channel: %s)", async (latest) => {
    const t = setup({
      cliVersion: async () => "codex-cli 1.2.3",
      latestHarnessVersion: async () => latest,
      updateHarness: async () => ({ ok: true }),
    });
    await t.start();
    expect(await t.call("harness_upgrade", { engine: "codex" })).toMatchObject({
      result: { ok: false, upgraded: false, previousVersion: "1.2.3", version: "1.2.3", error: expect.any(String) },
    });
  });
});

describe("Harness installation", () => {
  it("installs only a missing tool, verifies its version and reports the new capability", async () => {
    let calls = 0;
    const t = setup({
      platform: "linux",
      resolveCli: async (engine) => engine === "codex" && calls ? "/fixture/codex" : null,
      cliVersion: async () => "codex-cli 1.2.3",
      installHarness: async (engine) => { expect(engine).toBe("codex"); calls++; },
    });
    await t.start();
    const status = await t.call("harness_status", {});
    expect(status.result).toMatchObject({ harnesses: expect.arrayContaining([
      expect.objectContaining({ engine: "codex", installed: false, canInstall: true }),
      expect.objectContaining({ engine: "zcode", canInstall: false }),
    ]) });
    expect(await t.call("harness_install", { engine: "zcode" })).toMatchObject({ ok: false, error: { code: "invalid" } });
    for (let i = 0; i < 2; i++) {
      expect(await t.call("harness_install", { engine: "codex" })).toMatchObject({
        ok: true, result: {
          harness: { engine: "codex", installed: true, canInstall: false, version: "1.2.3" },
          capability: { engines: ["codex"] },
        },
      });
    }
    expect(calls).toBe(1);
  });

  it("blocks concurrent mutations and does not report a successful exit as an installed tool", async () => {
    let release!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    let started = false;
    const t = setup({
      resolveCli: async () => null,
      installHarness: async () => { started = true; await gate; },
    });
    await t.start();
    const pending = t.call("harness_install", { engine: "claude" });
    await until(() => started);
    for (const op of ["harness_install", "harness_upgrade"] as const) {
      expect(await t.call(op, { engine: "codex" })).toMatchObject({ ok: false, error: { code: "busy" } });
    }
    release();
    expect(await pending).toMatchObject({ ok: false, error: { code: "cli_missing" } });
  });
});

describe("network: follow the system proxy", () => {
  const proxyEnv = {
    HTTP_PROXY: "http://127.0.0.1:12012", http_proxy: "http://127.0.0.1:12012",
    HTTPS_PROXY: "http://127.0.0.1:12012", https_proxy: "http://127.0.0.1:12012",
    NO_PROXY: "localhost,127.0.0.1,::1", no_proxy: "localhost,127.0.0.1,::1",
  };

  it("hands a new session the system proxy, and Claude also as command-line settings over its user settings", async () => {
    const t = setup({ systemProxy: async () => proxyEnv });
    claudeWritesTranscript();
    await t.start();
    expect(await t.call("start", { engine: "claude", cwd: workDir })).toMatchObject({ ok: true });
    const run = hc.runs.at(-1)!;
    expect(run.env).toMatchObject(proxyEnv);
    const index = run.argv.indexOf("--settings");
    expect(index).toBeGreaterThan(0);
    expect(JSON.parse(readFileSync(run.argv[index + 1], "utf8"))).toEqual({ env: proxyEnv });
  });

  it("leaves every launch as configured when the setting is 不干预", async () => {
    const t = setup({ systemProxy: async () => proxyEnv });
    claudeWritesTranscript();
    await t.start();
    t.bridge.handle({ type: "cli.team.config", config: { dispatchMode: "prompt", allowNexInAsk: true, networkProxy: "off" } });
    expect(await t.call("start", { engine: "claude", cwd: workDir })).toMatchObject({ ok: true });
    const run = hc.runs.at(-1)!;
    expect(run.env?.HTTP_PROXY).toBeUndefined();
    expect(run.argv).not.toContain("--settings");
  });
});

describe("workspace auto approval", () => {
  it("does not override the native classifier, and preserves proxy settings on resume", async () => {
    claudeTranscript(CID(1), "resume");
    const proxy = { HTTPS_PROXY: "http://localhost:12012" };
    const t = setup({ systemProxy: async () => proxy });
    const settings = path.join(claudeDir, "settings.json");
    const original = JSON.stringify({ env: { CLAUDE_CODE_AUTO_MODE_MODEL: "user-default" } });
    writeFileSync(settings, original);
    await t.start();
    expect((await t.call("continue", { ref: `claude:${CID(1)}`, permissions: "ask" })).ok).toBe(true);
    const run = hc.runs.at(-1)!;
    expect(run.env?.CLAUDE_CODE_AUTO_MODE_MODEL).toBeUndefined();
    expect(run.argv).toContain("default");
    expect(JSON.parse(readFileSync(run.argv[run.argv.indexOf("--settings") + 1], "utf8"))).toEqual({ env: proxy });
    expect(readFileSync(settings, "utf8")).toBe(original);
  });
});

describe("history image transfer", () => {
  it("keeps embedded pixels off the transcript and only serves a compressed preview for its own message", async () => {
    const ref = `claude:${CID(1)}` as const;
    const file = claudeTranscript(CID(1), "history");
    // A synthetic 3072 × 64 RGB screenshot.
    const pixels = "iVBORw0KGgoAAAANSUhEUgAADAAAAABACAIAAACxq3PuAAACw0lEQVR42u3aQQ0AAAgDsUlAEtKQjo4lTarg3pfZAwAAAAAAAAAASkUCAAAAAAAAAAAwAAEAAAAAAAAAAAYgAAAAAAAAAADAAAQAAAAAAAAAAAYgAAAAAAAAAADAAAQAAAAAAAAAABiAAAAAAAAAAAAAAxAAAAAAAAAAABiAAAAAAAAAAAAAAxAAAAAAAAAAAGAAAgAAAAAAAAAAAxAAAAAAAAAAAGAAAgAAAAAAAAAADEAAAAAAAAAAAIABCAAAAAAAAAAADEAAAAAAAAAAAIABCAAAAAAAAAAAMAABAAAAAAAAAAAGIAAAAAAAAAAAMAABAAAAAAAAAAAGIAAAAAAAAAAAwAAEAAAAAAAAAAAGIAAAAAAAAAAAwAAEAAAAAAAAAAAYgAAAAAAAAAAAAAMQAAAAAAAAAAAYgAAAAAAAAAAAAAMQAAAAAAAAAABgAAIAAAAAAAAAAAxAAAAAAAAAAABgAAIAAAAAAAAAAAxAAAAAAAAAAACAAQgAAAAAAAAAAAxAAAAAAAAAAACAAQgAAAAAAAAAADAAAQAAAAAAAAAABiAAAAAAAAAAADAAAQAAAAAAAAAABiAAAAAAAAAAAMAABAAAAAAAAAAABiAVAAAAAAAAAADAAAQAAAAAAAAAABiAAAAAAAAAAAAAAxAAAAAAAAAAABiAAAAAAAAAAAAAAxAAAAAAAAAAAGAAAgAAAAAAAAAADEAAAAAAAAAAAGAAAgAAAAAAAAAADEAAAAAAAAAAAIABCAAAAAAAAAAADEAAAAAAAAAAAIABCAAAAAAAAAAAMAABAAAAAAAAAAAGIAAAAAAAAAAAMAABAAAAAAAAAAAGIAAAAAAAAAAAwAAEAAAAAAAAAAAYgAAAAAAAAAAAwAAEAAAAAAAAAAAYgAAAAAAAAAAAAAMQAAAAAAAAAAAYgAAAAAAAAAAAgB4PI+EkkRp/AUsAAAAASUVORK5CYII=";
    appendFileSync(file, JSON.stringify({ type: "user", uuid: "with-image", message: { content: [
      { type: "image", source: { type: "base64", media_type: "image/png", data: pixels } },
    ] } }) + "\n");
    const t = setup();
    await t.start();
    const page = await t.call("read", { ref });
    expect(JSON.stringify(page)).not.toContain(pixels);
    const items = (page.result?.items ?? []) as Array<{ id: string; images: string[] }>;
    const [locator] = items.find(item => item.id === "with-image")!.images;
    expect(await t.call("history_image", { ref, locator, itemId: "other" })).toMatchObject({ ok: false });
    const reply = await t.call("history_image", { ref, locator, itemId: "with-image" });
    expect(reply.ok).toBe(true);
    const bytes = Buffer.from(String(reply.result?.data), "base64");
    expect(imageDimensions(bytes, "image/webp")).toEqual({ width: 1920, height: 40 });
    expect(bytes.length).toBeLessThan(Buffer.from(pixels, "base64").length);
  });
});

describe("capability and first report", () => {
  it("reports Pi fork and upgrade support when the terminal manager is absent", async () => {
    const t = setup({ hc: undefined, binary: null, piDir: path.join(root, "pi"), resolveCli: async engine => engine === "pi" ? "/fake/bin/pi" : null });
    await t.start();
    expect(t.bridge.capability()).toMatchObject({ engines: ["pi"], forkEngines: ["pi"], terminal: { ready: false } });
    const reply = await t.call("harness_status", { refresh: false });
    expect(reply.result?.harnesses).toContainEqual(expect.objectContaining({ engine: "pi", installed: true, canUpgrade: true }));
  });

  it("reports the engines found and sends every session once linked", async () => {
    claudeTranscript(CID(1), "hello claude");
    codexRollout(XID(1), "hello codex");
    const t = setup();
    await t.bridge.prepare();
    expect(t.bridge.capability()).toMatchObject({ version: 1, engines: ["claude", "codex"], terminal: { name: "herdr-core", ready: true } });
    expect(t.bridge.state().engines).toEqual([
      { engine: "claude", version: "9.9.9" },
      { engine: "codex", version: "9.9.9" },
    ]);
    await t.start();
    const first = t.messages.find((m) => m.type === "cli.sessions") as Extract<DeviceCliMessage, { type: "cli.sessions" }>;
    expect(first.full).toBe(true);
    expect(first.upserts.map((row) => `${row.engine}:${row.nativeId}`).sort()).toEqual([`claude:${CID(1)}`, `codex:${XID(1)}`]);
    expect(first.upserts.every((row) => row.state === "stopped")).toBe(true);
    // herdr-core starts in the background after the link is up
    await until(() => hc.starts > 0);
    expect(hc.subscribes).toBe(1);
  });

  it("says herdr-core is missing when it is not installed", async () => {
    const t = setup({ hc: undefined, binary: null });
    await t.bridge.prepare();
    expect(t.bridge.capability().terminal).toMatchObject({ ready: false });
    expect(t.bridge.state().hc).toBe("error");
    await t.start();
    const reply = await t.call("start", { engine: "claude", cwd: workDir });
    expect(reply).toMatchObject({ ok: false, error: { code: "hc_unavailable" } });
  });

  it("leaves out an engine that is not installed", async () => {
    const t = setup({ resolveCli: async (engine) => (engine === "codex" ? "/fake/bin/codex" : null) });
    await t.bridge.prepare();
    expect(t.bridge.capability().engines).toEqual(["codex"]);
    await t.start();
    expect(await t.call("start", { engine: "claude", cwd: workDir })).toMatchObject({ ok: false, error: { code: "cli_missing" } });
  });

  it("finds a CLI installed since it connected when asked to look again", async () => {
    let installed = false;
    const t = setup({ resolveCli: async (engine) => (engine === "codex" || (engine === "claude" && installed) ? `/fake/bin/${engine}` : null) });
    await t.bridge.prepare();
    expect(t.bridge.capability().engines).toEqual(["codex"]);
    installed = true;
    // nothing changes until the computer is asked
    await t.bridge.prepare();
    expect(t.bridge.capability().engines).toEqual(["codex"]);
    await t.start();
    const reply = await t.call("probe", {});
    expect(reply).toMatchObject({ ok: true, result: { capability: { engines: ["claude", "codex"] } } });
    expect(t.bridge.capability().engines).toEqual(["claude", "codex"]);
  });

  it("scopes the herdr-core session to the user, profile, Core, workspace and device with a 16-hex hash", async () => {
    const seen: string[] = [];
    const t = setup({
      hc: (scope) => {
        seen.push(`${scope.session}|${scope.socket}`);
        return hc;
      },
    });
    await t.start();
    await until(() => seen.length > 0);
    expect(seen[0]).toMatch(/^nexbot-[0-9a-f]{16}\|\\\\\.\\pipe\\nexbot-hc-[0-9a-f]{16}$|^nexbot-[0-9a-f]{16}\|.*[/\\]hc[/\\][0-9a-f]{16}\.sock$/);
  });

  it("puts the herdr-core socket under the data directory, or in the temp directory when that is too long, and isolates profiles", async () => {
    const scopes: Array<{ session: string; socket: string }> = [];
    const short = setup({ platform: "linux", hc: (scope) => (scopes.push(scope), hc) });
    await short.start();
    await until(() => scopes.length > 0);
    const hash = scopes[0].session.slice("nexbot-".length);
    expect(hash).toMatch(/^[0-9a-f]{16}$/);
    const inData = `${dataDir.replace(/\\/g, "/")}/hc/${hash}.sock`;
    // a temp directory path decides which side of the 100 byte limit this lands on
    if (Buffer.byteLength(inData) <= 100) expect(scopes[0].socket).toBe(inData);
    else expect(scopes[0].socket).toBe(`${os.tmpdir().replace(/\\/g, "/")}/nexbot-hc-${hash}.sock`);

    const longDir = path.join(root, "a-rather-long-directory-name-".repeat(4));
    mkdirSync(longDir, { recursive: true });
    const far: Array<{ session: string; socket: string }> = [];
    const second = setup({ platform: "linux", dir: longDir, hc: (scope) => (far.push(scope), hc) });
    await second.start();
    await until(() => far.length > 0);
    const farHash = far[0].session.slice("nexbot-".length);
    expect(farHash).toMatch(/^[0-9a-f]{16}$/);
    expect(farHash).not.toBe(hash);
    expect(far[0].socket).toBe(`${os.tmpdir().replace(/\\/g, "/")}/nexbot-hc-${farHash}.sock`);
  });
});

describe("read and watch", () => {
  it("pages a transcript and streams new items while watched", async () => {
    const file = claudeTranscript(CID(1), "first question");
    const t = setup();
    await t.start();
    const read = await t.call("read", { ref: `claude:${CID(1)}` });
    expect(read.ok).toBe(true);
    expect(JSON.stringify(read.result)).toContain("first question");

    expect(await t.call("watch", { ref: `claude:${CID(1)}` })).toMatchObject({ ok: true });
    const initial = t.messages.find((m) => m.type === "cli.items") as Extract<DeviceCliMessage, { type: "cli.items" }>;
    expect(initial).toMatchObject({ ref: `claude:${CID(1)}`, reset: true });
    expect(JSON.stringify(initial.items)).toContain("first question");

    t.messages.length = 0;
    appendFileSync(
      file,
      JSON.stringify({ type: "assistant", uuid: "a-1", timestamp: new Date().toISOString(), message: { role: "assistant", content: [{ type: "text", text: "second answer" }] } }) + "\n",
    );
    await until(() => t.messages.some((m) => m.type === "cli.items" && JSON.stringify(m.items).includes("second answer")));

    expect(await t.call("unwatch", { ref: `claude:${CID(1)}` })).toMatchObject({ ok: true });
    t.messages.length = 0;
    appendFileSync(file, JSON.stringify({ type: "user", uuid: "u-2", timestamp: new Date().toISOString(), message: { role: "user", content: "third" } }) + "\n");
    await new Promise((resolve) => setTimeout(resolve, 200));
    expect(t.messages.filter((m) => m.type === "cli.items")).toEqual([]);
  });

  it("keeps a Codex v2 epoch through unwatch, cold read, rewatch and a late final answer", async () => {
    const id = XID(1), ref = `codex:${id}` as const;
    const file = codexRollout(id, "legacy", 0);
    const t = setup();
    const pushes = () => t.messages.filter((m): m is Extract<DeviceCliMessage, { type: "cli.items" }> => m.type === "cli.items" && m.ref === ref);
    const append = (payload: object) => appendFileSync(file, JSON.stringify({ timestamp: new Date().toISOString(), type: "event_msg", payload }) + "\n");
    await t.start();
    expect(await t.call("watch", { ref })).toMatchObject({ ok: true });
    expect(pushes()[0]).toMatchObject({ epoch: 1, reset: true });
    append({ type: "item_completed", item: { type: "UserMessage", id: "question", content: [{ type: "text", text: "prompt" }] } });
    await until(() => pushes().some(m => m.reset && m.epoch === 2));
    await t.call("unwatch", { ref });
    expect(await t.call("read", { ref })).toMatchObject({ ok: true, result: { epoch: 2 } });
    t.messages.length = 0;
    await t.call("watch", { ref });
    expect(pushes()[0]).toMatchObject({ epoch: 2, reset: true });
    append({ type: "item_completed", item: { type: "AgentMessage", id: "answer", text: "done", phase: "final_answer" } });
    append({ type: "task_complete", turn_id: "t" });
    await until(() => pushes().some(m => m.items.some(i => i.kind === "turn" && i.phase === "ended")));
    expect(pushes().every(m => m.epoch === 2)).toBe(true);
    expect(pushes().flatMap(m => m.items).map(i => i.id)).toEqual(["question", "answer", "t:ended"]);
    expect(await t.call("read", { ref, before: "answer" })).toMatchObject({ result: { epoch: 2, items: [{ id: "question" }] } });
    await t.call("unwatch", { ref });
    expect(await t.call("read", { ref, epochFloor: 7 })).toMatchObject({ result: { epoch: 7 } });
    await t.call("watch", { ref, epochFloor: 7 });
    expect(pushes().at(-1)).toMatchObject({ reset: true, epoch: 7 });
    writeFileSync(file, "");
    await until(() => pushes().some(m => m.reset && m.epoch === 8 && !m.items.length));
  });

  it("routes compact and mixed watches independently, keeping live segments until idle finalizes the answer", async () => {
    const id = CID(1), ref = `claude:${id}` as const;
    const file = claudeTranscript(id, "first question");
    claudeLive(4242, id, "busy");
    const t = setup();
    const pushes = () => t.messages.filter((m): m is Extract<DeviceCliMessage, { type: "cli.items" }> => m.type === "cli.items" && m.ref === ref);
    const assistant = (uuid: string, part: object) => appendFileSync(file, JSON.stringify({ type: "assistant", uuid, message: { content: [part] } }) + "\n");
    await t.start();
    await until(() => t.sessions().some(row => row.nativeId === id && row.state === "running"));
    expect(await t.call("watch", { ref, view: "conversation", epochFloor: 6 })).toMatchObject({ ok: true });
    expect(pushes()).toMatchObject([{ view: "conversation", reset: true, epoch: 6, items: [{ turnId: "u-0001", turnInfo: { state: "running" } }] }]);
    assistant("draft", { type: "text", text: "tentative" });
    await until(() => pushes().some(frame => frame.items.some(item => item.turnInfo?.provisionalId === "draft:0")));
    assistant("tool", { type: "tool_use", id: "tool-id", name: "Read", input: { file_path: "private.txt" } });
    await until(() => pushes().some(frame => frame.items.some(item => item.turnInfo?.hasDetails && !item.turnInfo.provisionalId)));
    expect(pushes().some(frame => frame.removeIds?.includes("draft:0"))).toBe(false);
    expect(pushes().every(frame => frame.view === "conversation" && frame.epoch === 6 && frame.items.every(item => item.kind !== "tool"))).toBe(true);
    expect(await t.call("read", { ref, view: "detail", turnId: "u-0001", epochFloor: 6 })).toMatchObject({
      ok: true, result: { view: "detail", epoch: 6, more: false, items: [{ id: "draft:0" }, { id: "tool:0" }] },
    });
    assistant("answer", { type: "text", text: "the answer" });
    await until(() => pushes().some(frame => frame.items.some(item => item.turnInfo?.provisionalId === "answer:0")));
    claudeLive(4242, id, "idle");
    await until(() => pushes().some(frame => frame.items.some(item => item.turnInfo?.state === "ended")));
    expect(pushes().at(-1)?.items).toMatchObject([{ id: "u-0001" }, { id: "answer:0", replyPhase: "final" }]);
    expect(pushes().at(-1)?.removeIds).toContain("draft:0");
    t.messages.length = 0;
    await t.call("watch", { ref, view: "both" });
    expect(pushes().map(frame => [frame.view, frame.reset, frame.epoch])).toEqual([[undefined, true, 6], ["conversation", true, 6]]);
    expect(pushes()[0].items.some(item => item.kind === "tool")).toBe(true);
    expect(pushes()[1].items.some(item => item.kind === "tool")).toBe(false);
    t.messages.length = 0;
    assistant("comment", { type: "thinking", thinking: "not a primary item" });
    await until(() => pushes().length >= 2);
    expect(pushes().filter(frame => frame.view).flatMap(frame => frame.items.map(item => item.id))).toEqual(["u-0001"]);
    expect(pushes().find(frame => !frame.view)?.items[0].kind).toBe("thinking");
    t.messages.length = 0;
    await t.call("watch", { ref });
    expect(pushes()).toMatchObject([{ reset: true, epoch: 6 }]);
    expect(pushes()[0].view).toBeUndefined();
  });

  it("does not leak a delayed database reset into a switched view or a closed subscription", async () => {
    const ref = `claude:${CID(1)}` as const;
    claudeTranscript(CID(1), "fixture");
    let unblock: (() => void) | undefined;
    const db = {
      marker: async () => "one",
      page: async () => {
        await new Promise<void>(resolve => { unblock = resolve; });
        return { items: [{ id: "q", kind: "user" as const, ts: 1, seq: 1, text: "question" }], more: false };
      },
    };
    const t = setup({ drivers: [{ id: "claude", watchSource: () => ({ db, chat: { threadId: "one" } }), read: () => db.page() }] });
    await t.start();
    const pushes = () => t.messages.filter(m => m.type === "cli.items");
    const raw = t.call("watch", { ref });
    await until(() => !!unblock);
    const compact = t.call("watch", { ref, view: "conversation" });
    unblock!();
    await Promise.all([raw, compact]);
    expect(pushes()).toMatchObject([{ reset: true, epoch: 1, view: "conversation", items: [{ turnId: "q" }] }]);
    await t.call("unwatch", { ref });
    t.messages.length = 0;
    unblock = undefined;
    const pending = t.call("watch", { ref, view: "both" });
    await until(() => !!unblock);
    await t.call("unwatch", { ref });
    (unblock as (() => void) | undefined)?.();
    await pending;
    expect(pushes()).toEqual([]);
  });

  it("summarizes activity beyond the latest raw page only for an inspector read, without sending the trace", async () => {
    const id = CID(1), ref = `claude:${id}` as const;
    const file = claudeTranscript(id, "question");
    claudeLive(4242, id, "busy");
    const entries: object[] = [{ type: "tool_use", id: "plan", name: "TodoWrite", input: { todos: [{ content: "next task", status: "in_progress" }] } }];
    for (let n = 0; n < 65; n++) entries.push({ type: "thinking", thinking: "private progress" });
    appendFileSync(file, entries.map((part, i) => JSON.stringify({ type: "assistant", uuid: `a-${i}`, message: { content: [part] } })).join("\n") + "\n");
    const t = setup();
    await t.start();
    await until(() => t.sessions().some(row => row.nativeId === id && row.state === "running"));
    await t.call("watch", { ref, view: "conversation", epochFloor: 3 });
    t.messages.length = 0;
    const reply = await t.call("read", { ref, activity: true, epochFloor: 3 });
    expect(reply).toMatchObject({ ok: true, result: { epoch: 3, items: [], more: false, activity: { todos: [{ title: "next task", state: "进行中" }], agents: [], jobs: [] } } });
    expect(JSON.stringify(reply)).not.toContain("private progress");
    expect(t.messages.some(message => message.type === "cli.items")).toBe(false);
  });

  it("fragments an intact marked Codex turn, then resets compact only at the rewind epoch", async () => {
    const id = XID(1), ref = `codex:${id}` as const;
    const file = codexRollout(id, "legacy", 0);
    const events: object[] = [{ type: "task_started", turn_id: "t" }];
    for (let n = 0; n < 205; n++) {
      events.push({ type: "item_completed", item: { type: "UserMessage", id: `u${n}`, content: [{ type: "text", text: `user ${n}` }] } });
      events.push({ type: "item_completed", item: { type: "Reasoning", id: `p${n}`, summary: ["internal"] } });
    }
    events.push({ type: "task_complete", turn_id: "t" });
    appendFileSync(file, events.map(payload => JSON.stringify({ type: "event_msg", payload })).join("\n") + "\n");
    const t = setup();
    const pushes = () => t.messages.filter((m): m is Extract<DeviceCliMessage, { type: "cli.items" }> => m.type === "cli.items" && m.ref === ref);
    await t.start();
    await t.call("watch", { ref, view: "conversation" });
    expect(pushes()).toHaveLength(2);
    expect(pushes()[0]).toMatchObject({ reset: true, continues: true, view: "conversation", epoch: 1 });
    expect(pushes()[1].continues).toBeUndefined();
    expect(pushes().every(frame => frame.view === "conversation")).toBe(true);
    const primary = pushes().flatMap(frame => frame.items);
    expect(primary).toHaveLength(205);
    expect(primary.every(item => item.kind === "user" && item.turnId === "t:started")).toBe(true);
    expect(await t.call("read", { ref, view: "conversation" })).toMatchObject({ ok: false, error: { code: "too_large" } });
    expect(await t.call("read", { ref, view: "detail", turnId: "t:started", limit: 1 })).toMatchObject({ result: { items: [{ id: "p204" }], more: true } });
    writeFileSync(file, "");
    await until(() => pushes().some(frame => frame.epoch === 2));
    expect(pushes().at(-1)).toMatchObject({ view: "conversation", reset: true, epoch: 2, items: [] });
    await t.call("unwatch", { ref });
    await t.call("watch", { ref, view: "conversation" });
    expect(pushes().at(-1)).toMatchObject({ view: "conversation", reset: true, epoch: 2, items: [] });
  });

  it("checks files only in the referenced session and rejects commands and path traversal", async () => {
    claudeTranscript(CID(1), "检查输出");
    writeFileSync(path.join(workDir, "result.txt"), "private content");
    const t = setup();
    await t.start();
    const ref = `claude:${CID(1)}` as const;
    expect(await t.call("dispatch_checks", { ref, items: ["file:result.txt", "file:missing"] })).toMatchObject({
      ok: true, result: { checks: [
        { item: "file:result.txt", ok: true, detail: "" },
        { item: "file:missing", ok: false, detail: "文件不存在" },
      ] },
    });
    for (const item of ["file:../result.txt", "git:fetch", "echo bad"]) {
      expect(await t.call("dispatch_checks", { ref, items: [item] })).toMatchObject({ ok: false, error: { code: "invalid" } });
    }
    expect(await t.call("dispatch_checks", { ref: `claude:${CID(9)}`, items: ["git:clean"] })).toMatchObject({ ok: false, error: { code: "not_found" } });
  });

  it("answers not_found for an unknown session and invalid for a garbled message", async () => {
    const t = setup();
    await t.start();
    expect(await t.call("read", { ref: `claude:${CID(9)}` })).toMatchObject({ ok: false, error: { code: "not_found" } });
    t.bridge.handle({ type: "cli.op", opId: "bad-1", op: "read", args: { ref: 42 }, deadlineMs: 1000 });
    await until(() => t.messages.some((m) => m.type === "cli.reply" && m.opId === "bad-1"));
    expect(t.messages.find((m) => m.type === "cli.reply" && m.opId === "bad-1")).toMatchObject({ ok: false, error: { code: "invalid" } });
  });

  it("answers not_found to an answer when no hook waits (hooks off)", async () => {
    const t = setup();
    await t.start();
    expect(await t.call("answer", { id: "x", decision: "allow" })).toMatchObject({ ok: false, error: { code: "not_found" } });
  });
});

describe("start with forkFrom", () => {
  it("lists the engines that can fork in the capability", async () => {
    const t = setup();
    await t.bridge.prepare();
    expect(t.bridge.capability().forkEngines).toEqual(["claude", "codex"]);
  });

  it("forks a Claude session by resuming a copy of its transcript under a new id, in the parent's directory", async () => {
    const parentFile = claudeTranscript(CID(1), "parent history");
    const other = path.join(root, "elsewhere");
    mkdirSync(other);
    const t = setup();
    await t.start();
    const reply = await t.call("start", { engine: "claude", cwd: other, forkFrom: `claude:${CID(1)}` });
    expect(reply.ok).toBe(true);
    const result = reply.result as { ref: string; terminal: string; cwd?: string };
    const newId = result.ref.slice("claude:".length);
    expect(newId).not.toBe(CID(1));
    // the branch shows the parent's history at once: `--fork-session` would write nothing before the next message
    const copy = readFileSync(path.join(path.dirname(parentFile), `${newId}.jsonl`), "utf8");
    expect(copy).toBe(readFileSync(parentFile, "utf8"));
    const terminal = hc.terminals.get(result.terminal)!;
    // a fork is a new session: full access unless the user chose "ask"
    expect(stripClaudeTeamArgs(terminal.argv)).toEqual(["/fake/bin/claude", "--resume", newId, "--effort", "high", "--dangerously-skip-permissions"]);
    // the CLI finds a transcript by its project directory: the fork runs where the parent does
    expect(terminal.cwd).toBe(path.resolve(workDir));
    expect(result.cwd).toBe(path.resolve(workDir));
    expect(terminal.labels).toEqual({
      nexbot: "1",
      "nexbot.engine": "claude",
      "nexbot.native": newId,
      "nexbot.scope": t.bridge.getScopeKey(),
      "nexbot.launchId": expect.stringMatching(/^[0-9a-f-]{36}$/),
      "nexbot.relay": "off",
    });
    expect(t.sessions().find((row) => row.nativeId === newId)).toMatchObject({ liveIn: "nexbot", terminal: result.terminal });
  });

  it("branches a Claude session from one reply: the copy ends with that reply's record", async () => {
    const parentFile = claudeTranscript(CID(1), "first question");
    const at = new Date().toISOString();
    appendFileSync(parentFile, [
      { type: "assistant", uuid: "a-1", timestamp: at, cwd: workDir, message: { role: "assistant", content: [{ type: "text", text: "first answer" }] } },
      { type: "user", uuid: "u-2", timestamp: at, cwd: workDir, message: { role: "user", content: "second question" } },
      { type: "assistant", uuid: "a-2", timestamp: at, cwd: workDir, message: { role: "assistant", content: [{ type: "text", text: "second answer" }] } },
    ].map((record) => JSON.stringify(record)).join("\n") + "\n");
    const t = setup();
    await t.start();
    const reply = await t.call("start", { engine: "claude", cwd: workDir, forkFrom: `claude:${CID(1)}`, forkAt: { itemId: "a-1:0" } });
    expect(reply.ok).toBe(true);
    const newId = (reply.result as { ref: string }).ref.slice("claude:".length);
    const copy = readFileSync(path.join(path.dirname(parentFile), `${newId}.jsonl`), "utf8");
    expect(copy).toContain("first answer");
    expect(copy).not.toContain("second question");
    // a reply the transcript does not hold launches nothing
    const runs = hc.runs.length;
    expect(await t.call("start", { engine: "claude", cwd: workDir, forkFrom: `claude:${CID(1)}`, forkAt: { itemId: "a-9:0" } }))
      .toMatchObject({ ok: false, error: { code: "not_found" } });
    expect(hc.runs).toHaveLength(runs);
  });

  it("may fork a session that is running elsewhere: the parent is only read", async () => {
    claudeTranscript(CID(1), "parent history");
    claudeLive(901, CID(1), "busy");
    const t = setup();
    await t.start();
    const reply = await t.call("start", { engine: "claude", cwd: workDir, forkFrom: `claude:${CID(1)}` });
    expect(reply.ok).toBe(true);
  });

  it("refuses a parent the device does not know, one without a local transcript and a fork inside a new worktree", async () => {
    claudeLive(902, CID(2), "idle");
    const t = setup();
    await t.start();
    expect(await t.call("start", { engine: "claude", cwd: workDir, forkFrom: `claude:${CID(9)}` })).toMatchObject({ ok: false, error: { code: "not_found" } });
    expect(await t.call("start", { engine: "claude", cwd: workDir, forkFrom: `claude:${CID(2)}` })).toMatchObject({ ok: false, error: { code: "invalid" } });
    claudeTranscript(CID(3), "parent");
    await t.bridge.refreshSessions();
    const withTree = await t.call("start", { engine: "claude", cwd: workDir, forkFrom: `claude:${CID(3)}`, worktree: { branch: "feat/x", requestId: "abcdefgh1234" } });
    expect(withTree).toMatchObject({ ok: false, error: { code: "invalid" } });
    // nothing was launched for any of them
    expect(hc.runs).toHaveLength(0);
  });

  it("refuses to fork ZCode instead of opening a blank session", async () => {
    const t = setup();
    await t.start();
    const reply = await t.call("start", { engine: "zcode", cwd: workDir, forkFrom: "zcode:abc" });
    expect(reply).toMatchObject({ ok: false, error: { code: "invalid" } });
    expect(hc.runs).toHaveLength(0);
  });

  it("forks Codex through the app server and resumes the new thread by its id", async () => {
    codexRollout(XID(1), "parent thread");
    const forks: string[] = [];
    const t = setup({
      forkCodexThread: async ({ parentId, cwd }) => {
        forks.push(parentId);
        codexRollout(XID(5), "parent thread", 0, cwd);
        return XID(5);
      },
    });
    await t.start();
    const reply = await t.call("start", { engine: "codex", cwd: workDir, forkFrom: `codex:${XID(1)}` });
    expect(reply.ok).toBe(true);
    const result = reply.result as { ref: string; terminal: string };
    expect(forks).toEqual([XID(1)]);
    // a real id at once, never a provisional `pending-` session the branch could not leave
    expect(result.ref).toBe(`codex:${XID(5)}`);
    expect(hc.terminals.get(result.terminal)!.argv.slice(0, 3)).toEqual(["/fake/bin/codex", "resume", XID(5)]);
  });

  it("branches Codex from one reply through the turn it belongs to, and never falls back to a whole-thread fork", async () => {
    codexRollout(XID(1), "parent thread");
    const asked: (string | undefined)[] = [];
    const t = setup({
      forkCodexThread: async ({ lastTurnId, cwd }) => {
        asked.push(lastTurnId);
        if (asked.length > 1) throw new Error("no app server");
        codexRollout(XID(6), "parent thread", 0, cwd);
        return XID(6);
      },
    });
    await t.start();
    const reply = await t.call("start", { engine: "codex", cwd: workDir, forkFrom: `codex:${XID(1)}`, forkAt: { itemId: "r-1", turnId: "turn-1:started" } });
    expect(reply.ok).toBe(true);
    expect(asked).toEqual(["turn-1"]);
    expect((reply.result as { ref: string }).ref).toBe(`codex:${XID(6)}`);
    // without the app server: `codex fork` would copy the whole thread, so the branch fails instead
    const runs = hc.runs.length;
    expect(await t.call("start", { engine: "codex", cwd: workDir, forkFrom: `codex:${XID(1)}`, forkAt: { itemId: "r-1", turnId: "turn-1:started" } }))
      .toMatchObject({ ok: false, error: { code: "invalid" } });
    expect(hc.runs).toHaveLength(runs);
  });

  it("falls back to `codex fork <id>` and claims the new thread by directory", async () => {
    codexRollout(XID(1), "parent thread");
    const t = setup();
    await t.start();
    hc.onRun = (_terminal, params) => {
      setTimeout(() => codexRollout(XID(2), "forked thread", 0, params.cwd), 60);
    };
    const reply = await t.call("start", { engine: "codex", cwd: workDir, forkFrom: `codex:${XID(1)}` });
    expect(reply.ok).toBe(true);
    const result = reply.result as { ref: string; terminal: string };
    expect(result.ref).toBe(`codex:${XID(2)}`);
    expect(hc.terminals.get(result.terminal)!.argv).toEqual(["/fake/bin/codex", "fork", XID(1), "-c", "model_reasoning_effort=high", "--dangerously-bypass-approvals-and-sandbox", "-c", "check_for_update_on_startup=false"]);
    expect(hc.terminals.get(result.terminal)!.cwd).toBe(path.resolve(workDir));
  });
});

describe("worker storage", () => {
  it("prepares Codex threads in the same private home used by the terminal and the scanner", async () => {
    const homes: string[] = [];
    const t = setup({
      prepareCodexThread: async ({ home, cwd }) => {
        homes.push(home);
        const id = XID(homes.length);
        codexRollout(id, "new session", 0, cwd, "0.177.3", home);
        return id;
      },
    });
    await t.start();
    for (const workerName of ["one", "two"]) {
      const reply = await t.call("start", { engine: "codex", cwd: workDir, team: { runId: "r", workerName } });
      expect(reply.ok).toBe(true);
      expect(hc.last().env.CODEX_HOME).toBe(homes.at(-1));
      expect(hc.last().env.CODEX_SQLITE_HOME).toBe(homes.at(-1));
      expect(t.sessions().find(row => row.nativeId === XID(homes.length))).toMatchObject({ workerSpace: true, configDir: homes[0] });
    }
    expect(homes[0]).not.toBe(codexHome);
    expect(homes[1]).toBe(homes[0]);
    expect(existsSync(path.join(codexHome, "sessions"))).toBe(false);
    expect((await t.call("start", { engine: "codex", cwd: workDir })).ok).toBe(true);
    expect(homes[2]).toBe(codexHome);
    expect(t.sessions().find(row => row.nativeId === XID(3))?.workerSpace).toBeUndefined();
  });

  it("discovers a Claude worker after restarting and resumes with its original private config", async () => {
    claudeWritesTranscript();
    const env = { CLAUDE_CONFIG_DIR: claudeDir, CODEX_HOME: codexHome };
    writeFileSync(path.join(claudeDir, "settings.json"), JSON.stringify({ env: { ANTHROPIC_AUTH_TOKEN: "fixture-value" } }));
    const t = setup({ env });
    await t.start();
    const reply = await t.call("start", { engine: "claude", cwd: workDir, team: { runId: "r", workerName: "one" } });
    expect(reply.ok).toBe(true);
    const { ref } = reply.result as { ref: CliSessionRef };
    const home = hc.last().env.CLAUDE_CONFIG_DIR;
    expect(home).toBeTruthy();
    expect(home).not.toBe(claudeDir);
    expect(hc.last().env.ANTHROPIC_AUTH_TOKEN).toBe("fixture-value");
    expect(hc.last().argv.join(" ")).not.toContain("fixture-value");
    expect(readFileSync(path.join(home, "settings.json"), "utf8")).not.toContain("fixture-value");
    const settings = hc.last().argv[hc.last().argv.indexOf("--settings") + 1];
    expect(JSON.parse(readFileSync(settings, "utf8")).env).toEqual({ CLAUDE_CONFIG_DIR: home });
    expect(existsSync(path.join(claudeDir, "projects"))).toBe(false);
    await t.bridge.detach();
    hc = new FakeHc();
    const restarted = setup({ env, settleMs: 0 });
    await restarted.start();
    const row = restarted.sessions().find(r => `claude:${r.nativeId}` === ref)!;
    expect(row).toMatchObject({ workerSpace: true, configDir: home, state: "stopped" });
    // The operation ledger survives a restart. Reusing op-1 would replay the start receipt.
    expect(await restarted.call("archive", { ref, archived: true, workerHistoryAt: row.lastActivityAt }, "archive-worker"))
      .toMatchObject({ ok: false, error: { code: "conflict" } });
    expect((await restarted.call("continue", { ref }, "resume-worker")).ok).toBe(true);
    expect(hc.last().env.CLAUDE_CONFIG_DIR).toBe(home);
    expect(hc.last().env.ANTHROPIC_AUTH_TOKEN).toBe("fixture-value");
  });

  it("refuses stale history cleanup and leaves live terminals alone, but allows stopped archive and restore", async () => {
    const file = claudeTranscript(CID(1), "legacy worker");
    const ref = `claude:${CID(1)}` as CliSessionRef;
    const t = setup({ settleMs: 0 });
    await t.start();
    const archive = (archived: boolean, workerHistoryAt = t.sessions()[0].lastActivityAt) =>
      t.call("archive", { ref, archived, workerHistoryAt });
    expect((await archive(true, t.sessions()[0].lastActivityAt - 1)).ok).toBe(false);
    expect(existsSync(file)).toBe(true);
    expect((await archive(true)).ok).toBe(true);
    expect(existsSync(file)).toBe(false);
    expect((await archive(false)).ok).toBe(true);
    expect(existsSync(file)).toBe(true);
    expect((await t.call("continue", { ref })).ok).toBe(true);
    expect((await archive(true)).ok).toBe(false);
    expect(hc.last().state).toBe("live");
    expect(existsSync(file)).toBe(true);
  });
});

describe("start", () => {
  it("starts a Claude session in a labelled terminal and lists it as running in nex_bot", async () => {
    claudeWritesTranscript();
    const t = setup();
    await t.start();
    const reply = await t.call("start", { engine: "claude", cwd: workDir, cols: 100, rows: 30 });
    expect(reply.ok).toBe(true);
    const result = reply.result as { ref: string; terminal: string };
    expect(result.ref).toMatch(/^claude:[0-9a-f-]{36}$/);
    const terminal = hc.terminals.get(result.terminal)!;
    expect(stripClaudeTeamArgs(terminal.argv)).toEqual(["/fake/bin/claude", "--session-id", result.ref.slice("claude:".length), "--effort", "high", "--dangerously-skip-permissions"]);
    expect(terminal.cwd).toBe(path.resolve(workDir));
    expect(terminal.labels).toEqual({
      nexbot: "1",
      "nexbot.engine": "claude",
      "nexbot.native": result.ref.slice("claude:".length),
      "nexbot.scope": t.bridge.getScopeKey(),
      "nexbot.launchId": expect.stringMatching(/^[0-9a-f-]{36}$/),
      "nexbot.relay": "off",
    });
    expect(hc.runs[0]).toMatchObject({ size: { cols: 100, rows: 30 }, keep: false });
    expect(t.sessions().find((row) => `claude:${row.nativeId}` === result.ref)).toMatchObject({ liveIn: "nexbot", terminal: result.terminal, state: "idle" });
  });

  it("answers a re-sent opId from the stored reply without starting again", async () => {
    claudeWritesTranscript();
    const t = setup();
    await t.start();
    const first = await t.call("start", { engine: "claude", cwd: workDir }, "same-op");
    t.messages.length = 0;
    t.bridge.handle({ type: "cli.op", opId: "same-op", op: "start", args: { engine: "claude", cwd: workDir }, deadlineMs: 10_000 });
    await until(() => t.messages.some((m) => m.type === "cli.reply"));
    expect(t.messages.find((m) => m.type === "cli.reply")).toEqual(first);
    expect(hc.runs).toHaveLength(1);
  });

  it("never replays an unscoped legacy receipt over a scoped reply or into another scope with the same opId", async () => {
    claudeWritesTranscript();
    const t = setup();
    await t.start();
    const opId = "legacy-collision";
    const args = { engine: "claude" as const, cwd: workDir };
    const first = await t.call("start", args, opId);
    expect(first.ok).toBe(true);
    const store = t.bridge["store"];
    store.beginOp(opId, "start");
    store.finishOp(opId, { ok: false, error: { code: "busy", message: "unscoped" } });

    t.messages.length = 0;
    expect(await t.call("start", args, opId)).toEqual(first);
    t.bridge.handle({ type: "cli.resync", reconcileOps: [opId] });
    expect(t.messages.filter((m) => m.type === "cli.reply")).toEqual([first, first]);

    t.messages.length = 0;
    t.bridge.setScope("https://core.test", "ws-b");
    t.bridge.link(t.link);
    t.bridge.handle({ type: "cli.resync", reconcileOps: [opId] });
    expect(t.messages.filter((m) => m.type === "cli.reply")).toEqual([]);
    expect(await t.call("start", args, opId)).toMatchObject({ ok: false, error: { code: "unknown" } });
    const ref = `codex:${XID(9)}` as const;
    store.rememberClientMessage(ref, "legacy-message", "same", { ok: true, result: { started: true } });
    expect(await t.call("send", { ref, text: "same", clientMessageId: "legacy-message" }, "different-op"))
      .toMatchObject({ ok: false, error: { code: "unknown" } });
    expect(hc.runs).toHaveLength(1);
  });

  it("starts once when the same opId arrives twice while it is running", async () => {
    claudeWritesTranscript();
    hc.runDelayMs = 80;
    const t = setup();
    await t.start();
    const args = { engine: "claude" as const, cwd: workDir };
    t.bridge.handle({ type: "cli.op", opId: "dup", op: "start", args, deadlineMs: 10_000 });
    t.bridge.handle({ type: "cli.op", opId: "dup", op: "start", args, deadlineMs: 10_000 });
    await until(() => t.messages.filter((m) => m.type === "cli.reply").length === 2);
    expect(hc.runs).toHaveLength(1);
    const replies = t.messages.filter((m) => m.type === "cli.reply");
    expect(replies[0]).toEqual(replies[1]);
  });

  it("refuses a missing working directory", async () => {
    const t = setup();
    await t.start();
    const reply = await t.call("start", { engine: "claude", cwd: path.join(root, "nope") });
    expect(reply).toMatchObject({ ok: false, error: { code: "cwd_missing" } });
    expect(hc.runs).toHaveLength(0);
  });

  it("retries once with a new name when herdr-core says the name is taken", async () => {
    claudeWritesTranscript();
    const t = setup();
    await t.start();
    const original = hc.run.bind(hc);
    let calls = 0;
    hc.run = async (params) => {
      calls += 1;
      if (calls === 1) throw Object.assign(new Error("taken"), { kind: "name_taken" });
      return original(params);
    };
    const reply = await t.call("start", { engine: "claude", cwd: workDir });
    expect(reply.ok).toBe(true);
    expect(calls).toBe(2);
  });

  it("reports hc_unavailable when herdr-core cannot start", async () => {
    const { HcError } = await import("./hc.ts");
    hc.unavailable = new HcError("hc_unavailable", "no server");
    const t = setup();
    await t.start();
    expect(await t.call("start", { engine: "claude", cwd: workDir })).toMatchObject({ ok: false, error: { code: "hc_unavailable" } });
    expect(t.bridge.state().hc).toBe("error");
  });

  it("advertises gitBranch and rejects combining in-place branch with createDir or worktree", async () => {
    const t = setup();
    await t.start();
    expect(t.bridge.capability().features).toContain("gitBranch");
    expect(await t.call("start", { engine: "claude", cwd: workDir, branch: "dev", createDir: true })).toMatchObject({ ok: false, error: { code: "invalid" } });
    expect(await t.call("start", { engine: "claude", cwd: workDir, branch: "dev", worktree: { branch: "feat/x", requestId: "abcdefgh1234" } })).toMatchObject({ ok: false, error: { code: "invalid" } });
    expect(hc.runs).toHaveLength(0);
  });
});

/** Strips the NexAgent collaboration flags (`--append-system-prompt-file` and `--mcp-config`) appended to Claude argv. */
function stripClaudeTeamArgs(argv: string[]): string[] {
  const out: string[] = [];
  for (let i = 0; i < argv.length; i++) {
    if ((argv[i] === "--append-system-prompt-file" || argv[i] === "--mcp-config") && typeof argv[i + 1] === "string") {
      i++;
      continue;
    }
    out.push(argv[i]);
  }
  return out;
}

/** Strips the single-launch NexAgent team overrides (`-c developer_instructions=...` and `-c mcp_servers.nexbot_cli...`) appended to Codex argv. */
function stripCodexTeamArgs(argv: string[]): string[] {
  const out: string[] = [];
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "-c" && typeof argv[i + 1] === "string" && /^(developer_instructions=|mcp_servers\.nexbot_cli(?:_openmausbot\d*)?\.)/.test(argv[i + 1])) {
      i++;
      continue;
    }
    out.push(argv[i]);
  }
  return out;
}

describe("Codex session mapping", () => {
  it("returns the saved native ID for a new chat before it has a first message", async () => {
    const t = setup({ codexReceiptMs: 30 });
    await t.start();
    const reply = await t.call("start", { engine: "codex", cwd: workDir, model: "gpt-6.2", permissions: "ask" });
    expect(reply.ok).toBe(true);
    const result = reply.result as { ref: string; terminal: string };
    expect(result.ref).toBe(`codex:${XID(9)}`);
    expect(stripCodexTeamArgs(hc.terminals.get(result.terminal)!.argv)).toEqual([
      "/fake/bin/codex", "resume", XID(9), "-m", "gpt-6.2", "-c", "model_reasoning_effort=high", "-c", "sandbox_mode=workspace-write", "-c", "approval_policy=on-request", "-c", "check_for_update_on_startup=false", "--no-daemon",
    ]);
    expect(hc.terminals.get(result.terminal)).toMatchObject({
      labels: { "nexbot.native": XID(9), "nexbot.codex-home": codexHome },
    });
    expect(t.sessions()).toContainEqual(expect.objectContaining({ nativeId: XID(9), terminal: result.terminal }));
    const terminal = hc.terminals.get(result.terminal)!;
    const pending = t.call("send", { ref: result.ref as `codex:${string}`, text: "the first message" });
    await new Promise(resolve => setTimeout(resolve, 100));
    expect(terminal.sent).toHaveLength(0);
    terminal.status = { state: "done", app: "codex" };
    terminal.screen = "› Ask Codex to do anything\n\n  GPT-6.2-Astra xhigh fast · D:\\work\\example · Example\n  ← for agents · ? for shortcuts                 ⚠ 2 warnings · f2 to view";
    await until(() => terminal.sent.length === 1);
    expect(terminal.pressed).toEqual([]);
    expect(await pending).toMatchObject({ ok: true, result: { delivery: "unconfirmed", started: false } });
  });

  it("avoids colliding with user-declared [mcp_servers.*] entries in Codex config.toml on start and continue", async () => {
    writeFileSync(
      path.join(codexHome, "config.toml"),
      [
        "[mcp_servers.nex]",
        'url = "https://mcp.example.com/mcp"',
        "",
        "[mcp_servers.nexbot_cli]",
        'url = "https://custom.example.com/mcp"',
        "",
      ].join("\n"),
    );
    const existingId = XID(2);
    codexRollout(existingId, "earlier message");
    const t = setup();
    await t.start();

    const started = await t.call("start", { engine: "codex", cwd: workDir, permissions: "full" });
    expect(started.ok).toBe(true);
    const startArgv = hc.terminals.get((started.result as { terminal: string }).terminal)!.argv;
    expect(startArgv.some((arg) => arg.startsWith("mcp_servers.nex."))).toBe(false);
    expect(startArgv.some((arg) => arg.startsWith("mcp_servers.nexbot_cli."))).toBe(false);
    expect(startArgv.some((arg) => arg.startsWith("mcp_servers.nexbot_cli_openmausbot.command="))).toBe(true);

    const continued = await t.call("continue", { ref: `codex:${existingId}`, permissions: "full" });
    expect(continued.ok).toBe(true);
    const continueArgv = hc.terminals.get((continued.result as { terminal: string }).terminal)!.argv;
    expect(continueArgv.some((arg) => arg.startsWith("mcp_servers.nex."))).toBe(false);
    expect(continueArgv.some((arg) => arg.startsWith("mcp_servers.nexbot_cli."))).toBe(false);
    expect(continueArgv.some((arg) => arg.startsWith("mcp_servers.nexbot_cli_openmausbot.command="))).toBe(true);
  });

  it("disables mcp_servers.nexbot_native on managed Codex start and continue ONLY when config.toml holds NexBot's managed block", async () => {
    const existingId = XID(3);
    codexRollout(existingId, "earlier message");
    const configPath = path.join(codexHome, "config.toml");

    // 1. NexBot-managed block -> managed Codex start & continue pass `-c mcp_servers.nexbot_native.enabled=false`.
    writeFileSync(
      configPath,
      renderCodexNativeMcpBlock({
        node: process.execPath,
        mcpScript: path.join(dataDir, "cli-agents-bin", "nex-mcp.mjs"),
      }) + "\n",
    );
    const tManaged = setup();
    await tManaged.start();
    const managedStart = await tManaged.call("start", { engine: "codex", cwd: workDir, permissions: "full" });
    expect(managedStart.ok).toBe(true);
    const managedStartArgv = hc.terminals.get((managedStart.result as { terminal: string }).terminal)!.argv;
    expect(managedStartArgv).toContain("mcp_servers.nexbot_native.enabled=false");

    const managedCont = await tManaged.call("continue", { ref: `codex:${existingId}`, permissions: "full" });
    expect(managedCont.ok).toBe(true);
    const managedContArgv = hc.terminals.get((managedCont.result as { terminal: string }).terminal)!.argv;
    expect(managedContArgv).toContain("mcp_servers.nexbot_native.enabled=false");
    await tManaged.bridge.detach();

    // 2. User-owned `[mcp_servers.nexbot_native]` (no NexBot markers) -> NEVER disabled.
    writeFileSync(
      configPath,
      ['[mcp_servers.nexbot_native]', 'command = "my-custom-mcp"', ""].join("\n"),
    );
    hc = new FakeHc();
    const tUser = setup();
    await tUser.start();
    const userStart = await tUser.call("start", { engine: "codex", cwd: workDir, permissions: "full" }, "user-start");
    expect(userStart.ok).toBe(true);
    const userStartArgv = hc.terminals.get((userStart.result as { terminal: string }).terminal)!.argv;
    expect(userStartArgv).not.toContain("mcp_servers.nexbot_native.enabled=false");

    const userCont = await tUser.call("continue", { ref: `codex:${existingId}`, permissions: "full" }, "user-continue");
    expect(userCont.ok).toBe(true);
    const userContArgv = hc.terminals.get((userCont.result as { terminal: string }).terminal)!.argv;
    expect(userContArgv).not.toContain("mcp_servers.nexbot_native.enabled=false");
  });

  it.each(["› existing local draft", "› phone message", "Warnings · 1 of 2 · Startup\nesc dismiss & close"])("delivers a phone message to a restored Codex terminal without altering its screen: %s", async (screen) => {
    const id = XID(1), ref = `codex:${id}` as const;
    codexRollout(id, "an earlier turn", 0, workDir, "0.172.0");
    let submits = 0;
    const t = setup({ managedCodexQueue: async (target, check) => {
      expect(target).toMatchObject({ home: codexHome, threadId: id, text: "phone message", version: "0.172.0" });
      await check();
      submits++;
      return true;
    } });
    await t.start();
    const resumed = await t.call("continue", { ref });
    expect(resumed.ok).toBe(true);
    const address = (resumed.result as { terminal: string }).terminal;
    const terminal = hc.terminals.get(address)!;
    terminal.labels["nexbot.codex-first-input"] = "1";
    terminal.screen = screen;
    hc.drafts.add(address);
    // Simulate a restarted bridge in the same dataDir restoring an owned terminal from launch_provenance
    await t.bridge.detach();
    const t2 = setup({ managedCodexQueue: async (target, check) => {
      expect(target).toMatchObject({ home: codexHome, threadId: id, text: "phone message", version: "0.172.0" });
      await check();
      submits++;
      return true;
    } });
    await t2.start();
    await until(() => t2.sessions().some(row => row.terminal === address));
    const args = { ref, text: "phone message" };
    const reply = await t2.call("send", args, "same-phone-operation");
    expect(reply).toMatchObject({ ok: true, result: { started: false, delivery: "unconfirmed", nativeQueued: true } });
    expect(await t2.call("send", args, "same-phone-operation")).toEqual(reply);
    expect(submits).toBe(1);
    expect(terminal.screen).toBe(screen);
    expect(terminal.sent).toEqual([]);
    expect(terminal.pressed).toEqual([]);
  });

  it.each(["empty", "immediate", "backlog", "unknown", "draft", "rebound", "shortcut"] as const)("after an interrupted turn chooses at most one delivery route: %s", async (scenario) => {
    const id = XID(1), ref = `codex:${id}` as const;
    const file = codexRollout(id, "previous message", 0, workDir, "0.172.0");
    if (scenario !== "immediate") appendFileSync(file, JSON.stringify({ type: "event_msg", payload: { type: "turn_aborted", reason: "interrupted" } }) + "\n");
    const submit = hc.sendGuarded.bind(hc);
    hc.sendGuarded = async (...args) => {
      const result = await submit(...args);
      appendFileSync(file, JSON.stringify({ type: "event_msg", payload: { type: "user_message", message: args[0].text } }) + "\n");
      return result;
    };
    let queued = 0, inspected = 0;
    const seedBridge = setup();
    await seedBridge.start();
    const resumed = await seedBridge.call("continue", { ref });
    expect(resumed.ok).toBe(true);
    const address = (resumed.result as { terminal: string }).terminal;
    const terminal = hc.terminals.get(address)!;
    terminal.status = { state: "idle", app: "codex" };
    terminal.screen = scenario === "draft" ? "› local draft" : "› Ask Codex to do anything\n  GPT-6.2 · work ·\n  1234abcd\n  ? for shortcuts";
    await seedBridge.bridge.detach();
    const t = setup({ codexInputReadyMs: 750, managedCodexQueue: async () => { queued++; return true; }, codexQueueEmpty: async (_options, home, cwd, threadId) => {
      inspected++;
      expect([home, cwd, threadId]).toEqual([codexHome, workDir, id]);
      if (scenario === "unknown") throw new Error("unavailable");
      if (scenario === "rebound") terminal.labels["nexbot.native"] = XID(2);
      return scenario !== "backlog";
    } });
    await t.start();
    await until(() => t.sessions().some(row => row.terminal === address));
    // This bridge shares durable receipts with the seed bridge's first operation.
    if (scenario === "immediate") expect(await t.call("interrupt", { ref }, "interrupt-after-resume")).toMatchObject({ ok: true, result: { outcome: "interrupted" } });
    const args = { ref, text: scenario === "shortcut" ? "!example" : "follow up" };
    const reply = await t.call("send", args, "follow-up");
    expect(await t.call("send", args, "follow-up")).toEqual(reply);
    expect([inspected, queued]).toEqual([1, 0]);
    if (scenario === "empty" || scenario === "immediate") {
      expect(reply).toMatchObject({ ok: true, result: { started: true, delivery: "confirmed" } });
      expect(terminal.sent.map(s => s.text)).toEqual([args.text]);
    } else {
      expect(reply).toMatchObject({ ok: false, error: { code: scenario === "rebound" ? "stopped" : "read_only" } });
      expect(terminal.sent).toEqual([]);
    }
    expect(terminal.pressed).toEqual([]);
  });

  it.each(["active", "draft", "blocked", "ended", "ends at write", "lost receipt", "new turn", "wrong turn", "wrong thread", "not typed"] as const)("steers a working Codex turn after a native-queued first input: %s", async (scenario) => {
    let queued = 0;
    const t = setup({ env: { CODEX_HOME: codexHome }, cliVersion: async () => "codex-cli 0.172.0", codexInputReadyMs: 700, codexReceiptMs: 100, managedCodexQueue: async (_input, check) => { await check(); queued++; return true; } });
    await t.start();
    const start = await t.call("start", { engine: "codex", cwd: workDir });
    const { ref, terminal: address } = start.result as { ref: `codex:${string}`; terminal: string };
    const term = hc.terminals.get(address)!;
    expect(await t.call("send", { ref, text: "start" })).toMatchObject({ ok: true, result: { nativeQueued: true } });
    const id = XID(9), file = codexRollout(id, "start", 0, workDir, "0.172.0");
    const event = (payload: object) => appendFileSync(file, JSON.stringify({ type: "event_msg", payload }) + "\n");
    event({ type: "task_started", turn_id: "original" });
    term.status = { state: scenario === "blocked" ? "blocked" : scenario === "ended" ? "idle" : "working", app: "codex" };
    term.screen = `• Working (2s • esc to interrupt)\n\n› ${scenario === "draft" ? "keep this draft" : "Ask Codex to do anything"}\n\n  GPT-6.2 · work\n  ← for agents · ? for shortcuts       ⚠ 3 warnings · f2 to view`;
    const { HcError } = await import("./hc.ts");
    const submit = hc.sendGuarded.bind(hc);
    hc.sendGuarded = async (params, options) => {
      await options?.beforeSend?.();
      expect(params.if).toBe("working");
      if (scenario === "ends at write") throw new HcError("status_mismatch", "now idle");
      if (scenario === "not typed") throw new HcError("unavailable", "its output has not settled", "nothing was typed");
      const sent = await submit(params);
      if (scenario === "new turn") event({ type: "task_started", turn_id: "different" });
      if (scenario !== "lost receipt") event({ type: "item_completed", thread_id: scenario === "wrong thread" ? XID(99) : id, turn_id: scenario === "new turn" || scenario === "wrong turn" ? "different" : "original", item: { type: "UserMessage", content: [{ type: "text", text: params.text }] } });
      return sent;
    };
    const args = { ref, text: "change the plan" };
    const reply = await t.call("steer", args, "guide-once");
    expect(await t.call("steer", args, "guide-once")).toEqual(reply);
    expect(queued).toBe(1); // only the initial send, never the guide
    if (scenario === "active") {
      expect(reply).toMatchObject({ ok: true, result: { accepted: true, started: false, delivery: "confirmed" } });
      expect(term.sent).toEqual([{ terminal: address, text: args.text, if: "working" }]);
    } else if (["new turn", "wrong turn", "wrong thread", "lost receipt"].includes(scenario)) {
      expect(reply).toMatchObject({ ok: false, error: { code: "unknown" } });
      expect(term.sent).toHaveLength(1);
    } else {
      expect(reply).toMatchObject({ ok: false, error: { code: scenario === "draft" || scenario === "blocked" ? "read_only" : scenario === "not typed" ? "busy" : "turn_changed" } });
      expect(term.sent).toHaveLength(0);
    }
    expect(term.pressed).toEqual([]);
  });

  it.each(["stuck", "foreign", "edited", "rebound", "reconnected", "expired", "late receipt", "malformed receipt", "partial screen"] as const)("recovers a multiline Codex steer only on a stable attributable draft: %s", async (scenario) => {
    const t = setup({ env: { CODEX_HOME: codexHome }, cliVersion: async () => "codex-cli 0.172.0", codexInputReadyMs: 700, codexReceiptMs: 250, managedCodexQueue: async (_input, check) => { await check(); return true; } });
    await t.start();
    const start = await t.call("start", { engine: "codex", cwd: workDir });
    const { ref, terminal: address } = start.result as { ref: `codex:${string}`; terminal: string };
    const term = hc.terminals.get(address)!;
    expect(await t.call("send", { ref, text: "start" })).toMatchObject({ ok: true, result: { nativeQueued: true } });
    const id = XID(9), file = codexRollout(id, "start", 0, workDir, "0.172.0");
    const event = (payload: object) => appendFileSync(file, JSON.stringify({ type: "event_msg", payload }) + "\n");
    event({ type: "task_started", turn_id: "original" });
    term.status = { state: "working", app: "codex" };
    const screen = (draft: string) => `• Working (2s • esc to interrupt)\n\n› ${draft.replaceAll("\n", "\n  ")}\n\n  GPT-6.3-Astra xhigh · work\n  NexAgent 新会话 · 11111111`;
    term.screen = screen("Ask Codex to do anything");
    const multiline = "请检查示例附件\n\n本地图片：C:\\Temp\\shot.webp\n完成后报告结果";
    const submit = hc.sendGuarded.bind(hc);
    hc.sendGuarded = async (...args) => {
      const sent = await submit(...args);
      term.screen = screen(scenario === "foreign" ? "unrelated local draft" : multiline);
      if (scenario === "malformed receipt") appendFileSync(file, "{broken}\n");
      if (scenario === "partial screen") hc.read = async () => ({ text: screen(multiline), complete: false });
      return sent;
    };
    const acknowledge = () => event({ type: "user_message", thread_id: id, message: `${multiline}\n` });
    const enter = hc.enterGuarded.bind(hc);
    let checks = 0;
    hc.enterGuarded = async (terminal, deadline, allow, signal) => {
      checks++;
      if (scenario === "edited") term.screen = screen(multiline.slice(0, multiline.lastIndexOf("\n")));
      if (scenario === "rebound") term.labels["nexbot.native"] = XID(2);
      if (scenario === "reconnected") {
        t.bridge.unlink();
        t.bridge.link(t.link);
      }
      if (scenario === "expired") await new Promise(resolve => setTimeout(resolve, Math.max(0, deadline - Date.now() + 5)));
      if (scenario === "late receipt") acknowledge();
      await enter(terminal, deadline, allow, signal);
    };
    hc.onKeys = acknowledge;
    const reply = await t.call("steer", { ref, text: multiline }, "steer-recover");
    expect(term.sent).toHaveLength(1);
    expect(checks).toBe(["foreign", "malformed receipt", "partial screen"].includes(scenario) ? 0 : 1);
    expect(term.pressed).toEqual(scenario === "stuck" ? ["enter"] : []);
    if (scenario === "stuck" || scenario === "late receipt") {
      expect(reply).toMatchObject({ ok: true, result: { accepted: true, started: false, delivery: "confirmed" } });
    } else expect(reply).toMatchObject({ ok: false, error: { code: "unknown" } });
  });

  it.each(["steer", "unknown footer", "missing turn", "draft", "approval", "lost receipt", "lost queue ack", "rebound", "answered elsewhere", "queue unavailable", "idle queue", "error queue", "error queue unavailable", "open elsewhere", "aborted", "next turn", "draft retry", "idle draft"] as const)("routes a managed async question once: %s", async scenario => {
    const id = XID(1), ref = `codex:${id}` as const;
    const file = codexRollout(id, "initial", 0, workDir, "0.177.3");
    const errorEnded = scenario === "error queue" || scenario === "error queue unavailable";
    const idle = ["lost queue ack", "rebound", "answered elsewhere", "queue unavailable", "idle queue", "idle draft", "error queue", "error queue unavailable"].includes(scenario);
    const guarded = hc.sendGuarded.bind(hc);
    hc.sendGuarded = async (params, options) => {
      const sent = await guarded(params, options);
      if (scenario !== "lost receipt") append("event_msg", { type: "user_message", thread_id: id, message: params.text.trimEnd() });
      return sent;
    };
    const queued: string[] = [];
    const t = setup({ screenPromptMs: 20, screenPromptGraceMs: 0, codexInputReadyMs: 600, codexReceiptMs: 120,
      cliVersion: async () => "codex-cli 0.177.3",
      managedCodexQueue: async (target, check) => {
        if (scenario === "queue unavailable" || scenario === "error queue unavailable") return false;
        if (scenario === "rebound") terminal.labels["nexbot.native"] = XID(2);
        if (scenario === "answered elsewhere") append("response_item", { type: "message", role: "user", content: [{ type: "input_text", text: "Mac" }] });
        await check();
        expect(target).toMatchObject({ threadId: id, home: codexHome });
        queued.push(target.text);
        if (scenario === "lost queue ack") throw new Error("lost ack");
        return true;
      } });
    await t.start();
    // Scanned terminals are read-only. Resume through the bridge so the launch identity is verified.
    const resumed = await t.call("continue", { ref });
    expect(resumed.ok).toBe(true);
    const { terminal: address } = resumed.result as { terminal: string };
    const terminal = hc.terminals.get(address)!;
    const append = (type: string, payload: object) => appendFileSync(file, JSON.stringify({ type, timestamp: new Date().toISOString(), payload }) + "\n");
    append("event_msg", { type: "task_started", turn_id: scenario === "missing turn" ? undefined : "current" });
    append("response_item", { type: "function_call", name: "request_user_input_async", call_id: "call_1",
      arguments: JSON.stringify({ questions: [{ title: "哪一端？", options: ["Android", "Mac"] }] }) });
    terminal.status = { state: scenario === "open elsewhere" ? "idle" : "working", app: "codex" };
    if (idle) {
      append("event_msg", errorEnded
        ? { type: "task_complete", turn_id: "current", last_agent_message: null, error: { message: "failed to load workspace requirements: invalid data" } }
        : { type: "task_complete", turn_id: "current" });
      terminal.status = { state: errorEnded ? "error" : "idle", app: "codex" };
    }
    const draft = ["draft", "idle draft", "draft retry"].includes(scenario);
    terminal.screen = scenario === "open elsewhere"
      ? ["🔒  This conversation is open in another app", "    Close it there and press R to continue here.", "  r retry   f fork   ←/esc command center"].join("\n")
      : ["• Queued follow-up inputs", "  ? 1 question", "    shift+← to answer",
        draft ? "› local draft" : "› Ask Codex to do anything",
        scenario === "unknown footer" ? "  unmapped footer" : "  GPT-6.3-Astra xhigh · fixture"].join("\n");
    const card = (kind: string) => t.messages.find((m): m is Extract<DeviceCliMessage, { type: "cli.request" }> => m.type === "cli.request" && m.ref === ref && m.kind === kind);
    await until(() => !!card("question") && t.sessions().some(row => row.terminal === address && row.state === (idle ? "idle" : "running")));
    if (scenario === "approval") {
      terminal.screen = "Would you like to run the following command?\n  $ pwd\n› 1. Yes, proceed (y)\n  2. No, cancel (esc)";
      await until(() => !!card("permission"));
    }
    const args = { id: card("question")!.id, decision: "allow" as const, answers: { "哪一端？": "Android" } };
    if (scenario === "aborted") append("event_msg", { type: "turn_aborted", turn_id: "current" });
    if (scenario === "next turn") append("event_msg", { type: "task_started", turn_id: "different" });
    const answer = await t.call("answer", args, "answer-once");
    expect(await t.call("answer", args, "answer-once")).toEqual(answer);
    if (scenario === "steer" || scenario === "queue unavailable" || scenario === "error queue unavailable") expect(answer).toMatchObject({ ok: true, result: { outcome: "ok" } });
    else if (scenario === "idle queue" || scenario === "error queue") expect(answer).toMatchObject({ ok: true, result: { outcome: "queued" } });
    else if (scenario === "open elsewhere") expect(answer).toMatchObject({ ok: false, error: { code: "open_elsewhere" } });
    else if (["answered elsewhere", "aborted", "next turn"].includes(scenario)) expect(answer).toMatchObject({ ok: false, error: { code: "not_found" } });
    else expect(answer).toMatchObject({ ok: false, error: { code: scenario === "rebound" ? "stopped" : scenario.startsWith("lost") ? "unknown" : "read_only" } });
    if (scenario === "error queue unavailable") {
      expect(terminal.sent[0]?.if).toBeUndefined();
    }
    if (scenario === "draft retry" || scenario === "open elsewhere") {
      expect(terminal.sent).toHaveLength(0);
      if (scenario === "open elsewhere") terminal.status = { state: "working", app: "codex" };
      terminal.screen = "› Ask Codex to do anything\n  GPT-6.3-Astra xhigh · fixture";
      expect(await t.call("answer", args, "retry")).toMatchObject({ ok: true, result: { outcome: "ok" } });
    }
    if (scenario.startsWith("lost") || scenario === "steer" || scenario === "idle queue" || scenario === "error queue") {
      t.bridge.unlink();
      t.bridge.link(t.link);
      expect(await t.call("answer", args, "duplicate")).toMatchObject({ ok: false, error: { code: "not_found" } });
    }
    expect(queued).toHaveLength(["idle queue", "error queue", "lost queue ack"].includes(scenario) ? 1 : 0);
    if (queued.length) expect(queued[0]).toContain('"answer":"Android"');
    expect(terminal.sent).toHaveLength(["steer", "queue unavailable", "error queue unavailable", "draft retry", "open elsewhere", "lost receipt"].includes(scenario) ? 1 : 0);
    expect(terminal.pressed).toEqual([]);
    if (scenario === "approval") {
      expect(await t.call("answer", { id: args.id, decision: "deny" })).toMatchObject({ ok: true });
      expect(await t.call("answer", { id: card("permission")!.id, decision: "deny" })).toMatchObject({ ok: true });
      expect(terminal.pressed).toEqual(["esc"]);
    }
  });

  it("refuses a terminal rebound to a different thread before the queue write", async () => {
    let writes = 0;
    const t = setup({ env: { CODEX_HOME: codexHome }, cliVersion: async () => "codex-cli 0.172.0", managedCodexQueue: async (_input, check) => {
      [...hc.terminals.values()][0].labels["nexbot.native"] = XID(2);
      await check(); writes++; return true;
    } });
    await t.start();
    const result = await t.call("start", { engine: "codex", cwd: workDir });
    const { ref } = result.result as { ref: `codex:${string}` };
    expect(await t.call("send", { ref, text: "only to the original" })).toMatchObject({ ok: false, error: { code: "stopped" } });
    expect(writes).toBe(0);
  });

  it("does not type or retry an ambiguous Codex native enqueue", async () => {
    let count = 0;
    const t = setup({ env: { CODEX_HOME: codexHome }, cliVersion: async () => "codex-cli 0.172.0", managedCodexQueue: async (_input, check) => { await check(); count++; throw new Error("queue receipt lost"); } });
    await t.start();
    const result = await t.call("start", { engine: "codex", cwd: workDir });
    const { ref, terminal: address } = result.result as { ref: `codex:${string}`; terminal: string };
    const reply = await t.call("send", { ref, text: "once" }, "lost-ack");
    expect(reply).toMatchObject({ ok: false, error: { code: "unknown" } });
    expect(await t.call("send", { ref, text: "once" }, "lost-ack")).toEqual(reply);
    expect(count).toBe(1);
    expect(hc.terminals.get(address)?.sent).toEqual([]);
  });

  it("confirms only a new native user record matching this submission", async () => {
    const file = codexRollout(XID(9), "same text", 0);
    const receipt = await codexReceipt(file);
    expect(receipt).not.toBeNull();
    try {
      expect(await receipt!.confirmed("same text", Date.now() + 20)).toBe(false);
      appendFileSync(file, JSON.stringify({ type: "event_msg", payload: { type: "item_completed", item: { type: "UserMessage", content: [{ type: "text", text: "same text" }] } } }) + "\n");
      expect(await receipt!.confirmed("same text", Date.now() + 1000)).toBe(true);
    } finally { await receipt?.close(); }
  });

  it("rejects an empty Codex terminal bound to a different home than its rollout", async () => {
    const t = setup({ codexInputReadyMs: 500 });
    await t.start();
    const launch = await t.call("start", { engine: "codex", cwd: workDir });
    const { ref, terminal: address } = launch.result as { ref: `codex:${string}`; terminal: string };
    const terminal = hc.terminals.get(address)!;
    terminal.status = { state: "idle", app: "codex" };
    terminal.screen = "› Ask Codex to do anything\n  GPT-6.2-Astra · worktree\n  ? for shortcuts";
    terminal.labels["nexbot.codex-home"] = path.join(root, "another-home");
    expect(await t.call("send", { ref, text: "hello" })).toMatchObject({ ok: false, error: { code: "stopped" } });
    expect(terminal.sent).toHaveLength(0);
    expect(terminal.pressed).toHaveLength(0);
  });

  it("does not type through a startup menu or submit a pre-existing draft", async () => {
    const t = setup({ codexInputReadyMs: 300 });
    await t.start();
    const launch = await t.call("start", { engine: "codex", cwd: workDir });
    const { ref, terminal: address } = launch.result as { ref: `codex:${string}`; terminal: string };
    const terminal = hc.terminals.get(address)!;
    for (const screen of ["› 1. Trust this folder\nPress Enter to continue", "› someone else's draft\nGPT-6.2-Astra · worktree"]) {
      terminal.screen = screen;
      expect(await t.call("send", { ref, text: "hello" })).toMatchObject({ ok: false });
    }
    terminal.screen = "› Ask Codex to do anything\n  GPT-6.2-Astra · worktree\n  ? for shortcuts";
    for (const state of ["blocked", "working"]) {
      terminal.status = { state, app: "codex" };
      expect(await t.call("send", { ref, text: "hello" })).toMatchObject({ ok: false, error: { code: "read_only" } });
    }
    expect(terminal.sent).toHaveLength(0);
    expect(terminal.pressed).toEqual([]);
  });

  it("claims the new rollout in the same directory, not an older session or another directory", async () => {
    codexRollout(XID(1), "old session in the same directory", 3_600_000);
    const other = path.join(root, "other");
    mkdirSync(other);
    const t = setup();
    await t.start();
    hc.onRun = (_terminal, params) => {
      setTimeout(() => {
        codexRollout(XID(7), "wrong directory", 0, other);
        codexRollout(XID(2), "the new one", 0, params.cwd);
      }, 60);
    };
    const reply = await t.call("start", { engine: "codex", cwd: workDir, forkFrom: `codex:${XID(1)}` });
    expect(reply.ok).toBe(true);
    const result = reply.result as { ref: string; terminal: string };
    expect(result.ref).toBe(`codex:${XID(2)}`);
    expect(hc.terminals.get(result.terminal)!.argv).toEqual(["/fake/bin/codex", "fork", XID(1), "-c", "model_reasoning_effort=high", "--dangerously-bypass-approvals-and-sandbox", "-c", "check_for_update_on_startup=false"]);
    expect(hc.terminals.get(result.terminal)!.labels).toMatchObject({ "nexbot.engine": "codex", "nexbot.native": "pending" });
    const rows = Object.fromEntries(t.sessions().map((row) => [row.nativeId, row]));
    expect(rows[XID(2)]).toMatchObject({ liveIn: "nexbot", terminal: result.terminal });
    expect(rows[XID(1)]?.terminal).toBeUndefined();
    expect(rows[XID(7)]?.terminal).toBeUndefined();
  });

  it("answers with a provisional ref when no session file shows up and claims it later", async () => {
    codexRollout(XID(1), "fork source");
    const t = setup();
    await t.start();
    const reply = await t.call("start", { engine: "codex", cwd: workDir, forkFrom: `codex:${XID(1)}` }, "late", 4000);
    expect(reply.ok).toBe(true);
    const result = reply.result as { ref: string; terminal: string };
    expect(result.ref).toMatch(/^codex:pending-[0-9a-f]{8}$/);
    expect(hc.terminals.get(result.terminal)!.state).toBe("live");
    // the CLI writes its file after the reply; the terminal is still claimed
    codexRollout(XID(3), "late file", 0);
    await until(() => t.sessions().some((row) => row.nativeId === XID(3) && row.terminal === result.terminal), 8000);
  }, 20_000);

  it("stops waiting for a file after the claim window", async () => {
    codexRollout(XID(1), "fork source");
    const t = setup({ codexClaimMs: 100 });
    await t.start();
    await t.call("start", { engine: "codex", cwd: workDir, forkFrom: `codex:${XID(1)}` }, "short", 4000);
    await new Promise((resolve) => setTimeout(resolve, 200));
    codexRollout(XID(4), "too late", 0);
    await t.bridge.refreshSessions();
    expect(t.sessions().find((row) => row.nativeId === XID(4))?.terminal).toBeUndefined();
  }, 20_000);
});

describe("continue", () => {
  it("resumes a stopped Claude session in a terminal and reuses it afterwards", async () => {
    claudeTranscript(CID(1), "resume me");
    const t = setup();
    await t.start();
    const reply = await t.call("continue", { ref: `claude:${CID(1)}` });
    expect(reply.ok).toBe(true);
    const result = reply.result as { ref: string; terminal: string };
    expect(result.ref).toBe(`claude:${CID(1)}`);
    expect(stripClaudeTeamArgs(hc.terminals.get(result.terminal)!.argv)).toEqual(["/fake/bin/claude", "--resume", CID(1), "--effort", "high"]);
    expect(t.sessions().find((row) => row.nativeId === CID(1))).toMatchObject({ liveIn: "nexbot", terminal: result.terminal });
    const again = await t.call("continue", { ref: `claude:${CID(1)}` });
    expect((again.result as { terminal: string }).terminal).toBe(result.terminal);
    expect(hc.runs).toHaveLength(1);
  });

  it("resumes Codex with the resume subcommand", async () => {
    codexRollout(XID(1), "resume codex");
    const t = setup();
    await t.start();
    const reply = await t.call("continue", { ref: `codex:${XID(1)}` });
    expect(reply.ok).toBe(true);
    expect(stripCodexTeamArgs(hc.last().argv)).toEqual(["/fake/bin/codex", "resume", XID(1), "-c", "model_reasoning_effort=high", "-c", "check_for_update_on_startup=false"]);
  });

  it("passes a custom config directory to the CLI", async () => {
    claudeTranscript(CID(1), "custom dir");
    const t = setup();
    await t.start();
    await t.call("continue", { ref: `claude:${CID(1)}` });
    expect(hc.last().env).toMatchObject({ CLAUDE_CONFIG_DIR: claudeDir });
  });

  it("refuses with open_elsewhere when another process runs the Claude session", async () => {
    claudeTranscript(CID(1), "busy elsewhere", 1000);
    claudeLive(4242, CID(1), "idle");
    const t = setup();
    await t.start();
    await t.bridge.refreshSessions();
    expect(t.sessions().find((row) => row.nativeId === CID(1))?.state).not.toBe("stopped");
    const reply = await t.call("continue", { ref: `claude:${CID(1)}` });
    expect(reply).toMatchObject({ ok: false, error: { code: "open_elsewhere" } });
    expect(hc.runs).toHaveLength(0);
  });

  it("notices a session that was opened elsewhere after the last report", async () => {
    claudeTranscript(CID(1), "race", 60_000);
    const t = setup();
    await t.start();
    expect(t.sessions().find((row) => row.nativeId === CID(1))?.state).toBe("stopped");
    claudeLive(5151, CID(1), "busy");
    const reply = await t.call("continue", { ref: `claude:${CID(1)}` });
    expect(reply).toMatchObject({ ok: false, error: { code: "open_elsewhere" } });
    expect(hc.runs).toHaveLength(0);
  });

  it("turns an immediate Codex exit with a writer complaint into open_elsewhere", async () => {
    codexRollout(XID(1), "maybe open elsewhere");
    const t = setup({}, { writer: "unknown" });
    await t.start();
    expect(t.sessions().find((row) => row.nativeId === XID(1))).toMatchObject({ writerUnknown: true });
    hc.onRun = (terminal) => {
      setTimeout(() => hc.exit(terminal.address, 1, "Error: session is locked by another writer"), 40);
    };
    const reply = await t.call("continue", { ref: `codex:${XID(1)}` });
    expect(reply).toMatchObject({ ok: false, error: { code: "open_elsewhere" } });
    expect(t.sessions().find((row) => row.nativeId === XID(1))?.terminal).toBeUndefined();
  });

  it("keeps a Codex terminal that survives the settle time", async () => {
    codexRollout(XID(1), "writer unknown but free");
    const t = setup({ settleMs: 300 }, { writer: "unknown" });
    await t.start();
    const reply = await t.call("continue", { ref: `codex:${XID(1)}` });
    expect(reply.ok).toBe(true);
  });

  it("queues a second continue of the same session while the first is under way and reuses its terminal", async () => {
    claudeTranscript(CID(1), "double");
    const t = setup();
    await t.start();
    const ref = `claude:${CID(1)}` as const;
    await Promise.all([t.call("continue", { ref }, "c-a"), t.call("continue", { ref }, "c-b")]);
    expect(hc.runs).toHaveLength(1);
    const result = { ref, terminal: hc.last().address };
    expect(t.messages.filter((m) => m.type === "cli.reply")).toMatchObject([
      { opId: "c-a", ok: true, result },
      { opId: "c-b", ok: true, result },
    ]);
  });
});

describe("send and interrupt", () => {
  async function running() {
    claudeTranscript(CID(1), "running");
    const t = setup();
    await t.start();
    const reply = await t.call("continue", { ref: `claude:${CID(1)}` });
    // Let the bridge observe the live terminal before simulating a crash during registration grace.
    hc.emit("snapshot", await hc.list());
    return { t, address: (reply.result as { terminal: string }).terminal, ref: `claude:${CID(1)}` as const };
  }

  it("sends the text to the terminal", async () => {
    const { t, address, ref } = await running();
    const reply = await t.call("send", { ref, text: "run the tests" });
    expect(reply).toMatchObject({ ok: true, result: { started: true } });
    expect(hc.terminals.get(address)!.sent).toMatchObject([{ text: "run the tests" }]);
  });

  it("refuses with busy while a person has an unsent draft on the computer, and sends nothing", async () => {
    const { t, address, ref } = await running();
    hc.drafts.add(address);
    const reply = await t.call("send", { ref, text: "overwrite?" });
    expect(reply).toMatchObject({ ok: false, error: { code: "busy" } });
    expect((reply.error as { message?: string }).message).toContain("电脑上有人正在输入");
    expect(hc.terminals.get(address)!.sent).toEqual([]);
    hc.drafts.clear();
    expect((await t.call("send", { ref, text: "now fine" })).ok).toBe(true);
  });

  it("does not take a re-sent send twice", async () => {
    const { t, address, ref } = await running();
    await t.call("send", { ref, text: "once" }, "send-1");
    await t.call("send", { ref, text: "once" }, "send-1");
    expect(hc.terminals.get(address)!.sent).toHaveLength(1);
  });

  it("explains why a session cannot take input", async () => {
    claudeTranscript(CID(2), "stopped one");
    claudeTranscript(CID(3), "elsewhere", 1000);
    claudeLive(777, CID(3), "idle");
    const t = setup();
    await t.start();
    await t.bridge.refreshSessions();
    expect(await t.call("send", { ref: `claude:${CID(2)}`, text: "x" })).toMatchObject({ ok: false, error: { code: "stopped" } });
    expect(await t.call("send", { ref: `claude:${CID(3)}`, text: "x" })).toMatchObject({ ok: false, error: { code: "not_in_terminal" } });
    expect(await t.call("send", { ref: `claude:${CID(9)}`, text: "x" })).toMatchObject({ ok: false, error: { code: "not_found" } });
  });

  it("rejects an empty or oversized text (the parser refuses more than 32 KiB)", async () => {
    const { t, ref } = await running();
    expect(await t.call("send", { ref, text: "" })).toMatchObject({ ok: false, error: { code: "invalid" } });
    expect(await t.call("send", { ref, text: "x".repeat(70_000) })).toMatchObject({ ok: false, error: { code: "invalid" } });
  });

  it("interrupts and resubmits only for the device's current live prompt", async () => {
    const { t, address, ref } = await running();
    const terminal = hc.terminals.get(address)!;
    claudeLive(terminal.pid!, CID(1), "busy");
    await until(() => t.sessions().some(row => row.nativeId === CID(1) && row.state === "running"));
    const args = { ref, text: "replacement", regenerateFrom: "u-0001" };
    const stale = await t.call("send", { ...args, regenerateFrom: "stale-id" }, "stale", 70_000);
    expect(stale).toMatchObject({ ok: false, error: { code: "turn_changed" } });
    expect(terminal.interrupts).toBe(0);
    expect(terminal.sent).toEqual([]);
    expect(await t.call("send", args, "replace", 70_000)).toMatchObject({ ok: true, result: { started: true } });
    expect(terminal.interrupts).toBe(1);
    expect(terminal.sent).toMatchObject([{ text: expect.stringMatching(/^\[NexAgent revision v1\].*\n---\nreplacement$/) }]);
  });

  it("interrupts the terminal", async () => {
    const { t, address, ref } = await running();
    expect(await t.call("interrupt", { ref })).toMatchObject({ ok: true, result: { outcome: "interrupted" } });
    expect(hc.terminals.get(address)!.interrupts).toBe(1);
  });

  it.each([0, 1])("recovers only a pinned abnormal exit (%i) before sending once", async code => {
    const { t, address, ref } = await running();
    hc.onRun = term => { term.status = { state: "idle" }; term.screen = "❯ \n────────\n  ? for shortcuts"; };
    hc.exit(address, code);
    await until(() => t.sessions().find(row => row.nativeId === CID(1))?.state === "stopped");
    const send = { ref, text: "human follow-up", recoverTerminal: address };
    expect(await t.call("send", { ...send, recoverTerminal: "another" })).toMatchObject({ ok: false });
    const reply = await t.call("send", send, "one-send", 70_000);
    expect(reply.ok).toBe(code !== 0);
    expect(hc.terminals.get(address)?.sent).toHaveLength(0);
    expect(hc.runs).toHaveLength(code ? 2 : 1);
    if (code) {
      expect(hc.last().labels["nexbot.native"]).toBe(CID(1));
      expect(hc.last().sent.map(p => p.text)).toEqual(["human follow-up"]);
    }
  });

  it("does not type into a permission dialog on the replacement terminal", async () => {
    const { t, address, ref } = await running();
    hc.onRun = term => { term.status = { state: "blocked" }; };
    hc.exit(address, 1);
    await until(() => t.sessions().find(row => row.nativeId === CID(1))?.state === "stopped");
    const reply = await t.call("send", { ref, text: "continue", recoverTerminal: address }, "blocked", 70_000);
    expect(reply.ok).toBe(false);
    expect(hc.runs).toHaveLength(2);
    expect(hc.last().sent).toHaveLength(0);
    expect(hc.last().pressed).toHaveLength(0);
  });

  it("learns that the terminal ended and then reports stopped", async () => {
    const { t, address, ref } = await running();
    hc.exit(address, 0);
    await until(() => t.sessions().find((row) => `claude:${row.nativeId}` === ref)?.liveIn !== "nexbot", 8000);
    expect(await t.call("send", { ref, text: "hello?" })).toMatchObject({ ok: false, error: { code: "stopped" } });
  });
});

describe("native context compaction", () => {
  async function idle(engine: "claude" | "codex") {
    const file = engine === "claude" ? claudeTranscript(CID(1), "history") : codexRollout(XID(1), "history");
    const ref: CliSessionRef = engine === "claude" ? `claude:${CID(1)}` : `codex:${XID(1)}`;
    const t = setup({ screenPromptMs: 0 });
    await t.start();
    expect((await t.call("continue", { ref })).ok).toBe(true);
    const term = hc.last();
    term.status = { state: "idle" };
    term.screen = engine === "codex" ? "› Ask a follow-up question\n  ? for shortcuts" : "❯ \n────────\n  ? for shortcuts";
    const append = (row: object) => appendFileSync(file, JSON.stringify({ timestamp: new Date().toISOString(), ...row }) + "\n");
    return { ...t, term, append, args: { ref, requestedAt: Date.now() } };
  }

  it("discovers Claude commands without sending the Markdown body or typing into the terminal", async () => {
    const { call, term, args: { ref } } = await idle("claude");
    const dir = path.join(workDir, ".claude", "commands", "project");
    mkdirSync(dir, { recursive: true });
    writeFileSync(path.join(dir, "compare.md"), "---\ndescription: Compare changes\n---\nprivate command body");
    writeFileSync(path.join(dir, "internal.md"), "---\nuser-invocable: false\n---\nprivate");
    const result = await call("skills", { engine: "claude", cwd: workDir, ref });
    expect(result).toMatchObject({ ok: true, result: { commands: [{ name: "compare", description: "Compare changes" }] } });
    expect(term.pressed).toEqual([]);
  });

  it("uses Claude's native command once, waits for its boundary and skips an already satisfied request", async () => {
    const { call, term, args, append } = await idle("claude");
    append({ type: "system", subtype: "compact_boundary", timestamp: new Date(args.requestedAt - 5000).toISOString() });
    const pending = call("compact", { ...args, instructions: " keep tests " }, "once", 300_000);
    await until(() => term.sent.length === 1);
    expect(term.sent).toEqual([{ terminal: term.address, text: "/compact keep tests", if: "idle" }]);
    append({ type: "system", subtype: "compact_boundary", sessionId: CID(1) });
    expect(await pending).toMatchObject({ ok: true, result: { skipped: false } });
    expect(await call("compact", args)).toMatchObject({ ok: true, result: { skipped: true } });
    expect(term.sent).toHaveLength(1);
  });

  it("checks the Codex composer again and never uses a queue or a message receipt", async () => {
    const { call, term, args, append } = await idle("codex");
    const empty = term.screen;
    term.screen = "› local draft\n  ? for shortcuts";
    expect(await call("compact", args)).toMatchObject({ ok: false, error: { code: "read_only" } });
    term.screen = empty;
    const pending = call("compact", args);
    await until(() => term.sent.length === 1);
    expect(term.sent).toEqual([{ terminal: term.address, text: "/compact", if: "idle" }]);
    append({ type: "event_msg", payload: { type: "item_completed", item: { type: "ContextCompaction" } } });
    expect(await pending).toMatchObject({ ok: true, result: { skipped: false } });
    expect(term.pressed).toEqual([]);
  });

  it("recovers a persistent done/idle mismatch only for the verified closed Codex turn", async () => {
    const { call, term, args, append } = await idle("codex");
    const { HcError } = await import("./hc.ts");
    append({ type: "event_msg", payload: { type: "task_complete" } });
    term.status = { state: "done" };
    term.turn = 7;
    const submit = hc.sendGuarded.bind(hc);
    const predicates: unknown[] = [];
    hc.sendGuarded = async (params, options) => {
      await options?.beforeSend?.();
      predicates.push(params.if);
      if (params.if) throw new HcError("status_mismatch", "done");
      return submit(params);
    };
    const pending = call("compact", args);
    await until(() => term.sent.length === 1);
    append({ type: "compacted", payload: {} });
    expect(await pending).toMatchObject({ ok: true });
    expect(predicates).toEqual(["idle", "idle", undefined]);
    expect(term.sent).toEqual([{ terminal: term.address, text: "/compact" }]);
    expect(term.interrupts).toBe(0);
  });

  it.each(["match", "edited", "new turn"])("finishes only the exact stuck user paste (%s)", async scenario => {
    const { call, term, args, append } = await idle("codex");
    term.turn = 8;
    const text = "one user message";
    const send = hc.sendGuarded.bind(hc);
    hc.sendGuarded = async (params, options) => {
      const result = await send(params, options);
      term.screen = "› " + text + (scenario === "edited" ? " changed" : "") + "\n  ? for shortcuts";
      if (scenario === "new turn") append({ type: "event_msg", payload: { type: "task_started" } });
      return result;
    };
    hc.onKeys = () => append({ type: "event_msg", payload: { type: "user_message", message: text } });
    const result = await call("send", { ref: args.ref, text, recoverTerminal: term.address });
    expect(result).toMatchObject({ ok: true, result: { delivery: scenario === "match" ? "confirmed" : "unconfirmed" } });
    expect(term.sent).toHaveLength(1);
    expect(term.pressed).toEqual(scenario === "match" ? ["enter"] : []);
  }, 10_000);

  it("finishes an unsubmitted /compact with Enter once and waits for its native receipt", async () => {
    const { call, term, args, append } = await idle("codex");
    term.turn = 9;
    const pending = call("compact", args);
    await until(() => term.sent.length === 1);
    term.screen = "› /compact\n  ? for shortcuts";
    hc.onKeys = () => append({ type: "compacted", payload: {} });
    expect(await pending).toMatchObject({ ok: true, result: { skipped: false } });
    expect(term.sent).toHaveLength(1);
    expect(term.pressed).toEqual(["enter"]);
  });

  it("rechecks the completed turn on a definite refusal, then sends the native command once", async () => {
    const { call, term, args, append } = await idle("codex");
    const { HcError } = await import("./hc.ts");
    term.status = { state: "done" };
    const submit = hc.sendGuarded.bind(hc);
    let attempts = 0;
    hc.sendGuarded = async (params, options) => {
      await options?.beforeSend?.();
      if (++attempts === 1) {
        term.status = { state: "idle" };
        throw new HcError("status_mismatch", "nothing was typed");
      }
      return submit(params);
    };
    const pending = call("compact", args);
    await until(() => term.sent.length === 1);
    append({ type: "compacted", payload: {} });
    expect(await pending).toMatchObject({ ok: true, result: { skipped: false } });
    expect(attempts).toBe(2);
    expect(term.sent).toEqual([{ terminal: term.address, text: "/compact", if: "idle" }]);
    expect(term.interrupts).toBe(0);
  });

  it.each(["blocked", "ambiguous", "draft", "already compacted", "persistent"])("handles a %s compact refusal without a blind resend", async scenario => {
    const { call, term, args, append } = await idle("codex");
    const { HcError } = await import("./hc.ts");
    let writes = 0;
    hc.sendGuarded = async (_params, options) => {
      await options?.beforeSend?.();
      writes++;
      if (scenario === "blocked") throw new HcError("blocked", "dialog");
      if (scenario === "ambiguous") throw new HcError("hc_draft", "timeout");
      if (scenario === "draft") term.screen = "› local draft\n  ? for shortcuts";
      if (scenario === "already compacted") append({ type: "compacted", payload: {} });
      throw new HcError("unavailable", "not ready", "nothing was typed");
    };
    const reply = await call("compact", args);
    if (scenario === "already compacted") expect(reply).toMatchObject({ ok: true, result: { skipped: true } });
    else expect(reply).toMatchObject({ ok: false, error: { code: scenario === "ambiguous" ? "unknown" : scenario === "draft" ? "read_only" : "busy" } });
    expect(writes).toBe(scenario === "persistent" ? 3 : 1);
    expect(term.interrupts).toBe(0);
    expect(term.pressed).toEqual([]);
  });

  it("does not paste after a change of terminal or an automatic compact during preflight", async () => {
    const { call, args, append, term } = await idle("claude");
    const read = hc.read.bind(hc);
    let frames = 0;
    hc.read = async address => {
      if (++frames === 2) append({ type: "system", subtype: "compact_boundary", compactMetadata: { trigger: "auto" } });
      return read(address);
    };
    expect(await call("compact", args)).toMatchObject({ ok: true, result: { skipped: true } });
    term.labels["nexbot.native"] = CID(2);
    expect(await call("compact", args)).toMatchObject({ ok: false, error: { code: "stopped" } });
    expect(term.sent).toHaveLength(0);
  });

  it("does not confirm an echo, another session's marker or an ambiguous timeout, and never replays it", async () => {
    const { call, args, append, term } = await idle("claude");
    const pending = call("compact", args, "ambiguous", 1500);
    await until(() => term.sent.length === 1);
    append({ type: "assistant", message: { content: "上下文已压缩" } });
    append({ type: "system", sessionId: CID(2), subtype: "compact_boundary" });
    expect(await pending).toMatchObject({ ok: false, error: { code: "unknown" } });
    expect(await call("compact", args, "ambiguous")).toMatchObject({ ok: false, error: { code: "unknown" } });
    expect(term.sent).toHaveLength(1);
  });

  it("never writes through a late beforeSend callback after a disconnect", async () => {
    const { call, args, bridge, link, term } = await idle("claude");
    const send = hc.sendGuarded.bind(hc);
    hc.sendGuarded = (params, options) => {
      bridge.unlink();
      bridge.link(link);
      return send(params, options);
    };
    expect(await call("compact", args)).toMatchObject({ ok: false, error: { code: "unknown" } });
    expect(term.sent).toHaveLength(0);
  });

  it("reports a native rejection as definite without returning its contents", async () => {
    const { call, args, append, term } = await idle("claude");
    const pending = call("compact", args);
    await until(() => term.sent.length === 1);
    append({ type: "user", message: { content: "<local-command-stderr>Error during compaction: private details</local-command-stderr>" } });
    const reply = await pending;
    expect(reply).toMatchObject({ ok: false, error: { code: "invalid" } });
    expect(reply.error?.message).not.toContain("private details");
  });

  it("keeps Stop available during the receipt wait, but not another dispatch", async () => {
    const { call, term, args } = await idle("codex");
    const pending = call("compact", args);
    await until(() => term.sent.length === 1);
    expect(await call("compact", args)).toMatchObject({ ok: false, error: { code: "busy" } });
    expect(await call("continue", { ref: args.ref })).toMatchObject({ ok: false, error: { code: "busy" } });
    expect(await call("interrupt", { ref: args.ref })).toMatchObject({ ok: true });
    expect(await pending).toMatchObject({ ok: false, error: { code: "unknown" } });
    expect(term.interrupts).toBe(1);
  });
});

describe("terminal streams", () => {
  async function running() {
    claudeTranscript(CID(1), "streaming");
    const t = setup();
    await t.start();
    const reply = await t.call("continue", { ref: `claude:${CID(1)}` });
    return { t, address: (reply.result as { terminal: string }).terminal, ref: `claude:${CID(1)}` as const };
  }
  const open = (t: ReturnType<typeof setup>, ref: string, sid: number, observe: boolean) => {
    t.bridge.handle({ type: "cli.term.open", sid, ref, cols: 100, rows: 30, observe });
    return until(() => t.messages.some((m) => (m.type === "cli.term.opened" || m.type === "cli.term.error") && m.sid === sid));
  };

  it("refuses to interrupt a terminal with an interactive writer", async () => {
    const { t, address, ref } = await running();
    await open(t, ref, 1, false);
    const result = await t.call("send", { ref, text: "changed", regenerateFrom: "u-0001" }, "replacement", 70_000);
    expect(result).toMatchObject({ ok: false, error: { code: "busy" } });
    expect(hc.terminals.get(address)?.interrupts).toBe(0);
  });

  it("opens a stream, relays output and input and credit", async () => {
    const { t, address, ref } = await running();
    await open(t, ref, 1, false);
    expect(t.messages.find((m) => m.type === "cli.term.opened")).toMatchObject({ sid: 1, observe: false });
    const stream = hc.streamsOf(address)[0];
    expect(stream.params).toMatchObject({ observe: false, cols: 100, rows: 30 });
    stream.push("prompt> ");
    await until(() => t.frames.length > 0);
    const frame = decodeTermFrame(t.frames[0])!;
    expect(frame).toMatchObject({ type: TERM_OUTPUT, sid: 1 });
    expect(Buffer.from(frame.payload).toString()).toBe("prompt> ");
    t.bridge.binary(encodeTermFrame(TERM_INPUT, 1, Buffer.from("ls\r")));
    expect(stream.text()).toBe("ls\r");
    t.bridge.handle({ type: "cli.term.credit", sid: 1, bytes: 1024 });
    expect(stream.acks).toEqual([1024]);
    t.bridge.handle({ type: "cli.term.resize", sid: 1, cols: 120, rows: 40 });
    expect(stream.resizes).toEqual([[120, 40]]);
    t.bridge.handle({ type: "cli.term.close", sid: 1 });
    expect(stream.closed).toBe(true);
    expect(t.bridge.streamCount()).toBe(0);
    expect(hc.terminals.get(address)!.state).toBe("live");
  });

  it("rejects input on an observing stream", async () => {
    const { t, address, ref } = await running();
    await open(t, ref, 2, true);
    t.bridge.binary(encodeTermFrame(TERM_INPUT, 2, Buffer.from("rm -rf")));
    expect(hc.streamsOf(address)[0].writes).toEqual([]);
    expect(t.messages).toContainEqual({ type: "cli.term.error", sid: 2, code: "read_only" });
  });

  it("answers not_found for an unknown session and not_in_terminal for one outside nex_bot", async () => {
    claudeTranscript(CID(5), "plain stopped");
    const t = setup();
    await t.start();
    await open(t, `claude:${CID(9)}`, 3, false);
    expect(t.messages).toContainEqual({ type: "cli.term.error", sid: 3, code: "not_found" });
    await open(t, `claude:${CID(5)}`, 4, false);
    expect(t.messages).toContainEqual({ type: "cli.term.error", sid: 4, code: "not_in_terminal" });
  });

  it("closes the stream with the exit code when the program exits", async () => {
    const { t, address, ref } = await running();
    await open(t, ref, 5, false);
    hc.exit(address, 3);
    await until(() => t.messages.some((m) => m.type === "cli.term.closed"));
    expect(t.messages.find((m) => m.type === "cli.term.closed")).toMatchObject({ sid: 5, reason: "exited", exitCode: 3 });
  });

  it("ends streams but not terminals when the link drops", async () => {
    const { t, address, ref } = await running();
    await open(t, ref, 6, false);
    t.bridge.unlink();
    expect(t.bridge.streamCount()).toBe(0);
    expect(hc.streamsOf(address)[0].closed).toBe(true);
    expect(hc.terminals.get(address)!.state).toBe("live");
    // no more output reaches a closed link
    t.messages.length = 0;
    t.bridge.link(t.link);
    await until(() => t.messages.some((m) => m.type === "cli.sessions"));
    expect(t.messages.find((m) => m.type === "cli.sessions")).toMatchObject({ full: true });
  });
});

describe("pause and detach", () => {
  it("closes streams and watches and herdr-core connection but never stops a terminal", async () => {
    claudeTranscript(CID(1), "pause me");
    const t = setup();
    await t.start();
    const started = await t.call("continue", { ref: `claude:${CID(1)}` });
    const address = (started.result as { terminal: string }).terminal;
    t.bridge.handle({ type: "cli.term.open", sid: 9, ref: `claude:${CID(1)}`, cols: 80, rows: 24, observe: false });
    await until(() => t.messages.some((m) => m.type === "cli.term.opened"));
    await t.call("watch", { ref: `claude:${CID(1)}` });

    await t.bridge.detach();
    expect(hc.streamsOf(address)[0].closed).toBe(true);
    expect(hc.closed).toBe(true);
    expect(hc.terminals.get(address)!.state).toBe("live");
    expect(hc.terminals.get(address)!.interrupts).toBe(0);

    // a detached bridge ignores everything
    const before = t.messages.length;
    t.bridge.handle({ type: "cli.op", opId: "after", op: "read", args: { ref: `claude:${CID(1)}` }, deadlineMs: 1000 });
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(t.messages.length).toBe(before);
  });

  it("keeps a running direct Codex terminal through Windows handoff and blocks unknown or relayed model paths", async () => {
    const id = XID(1);
    const file = codexRollout(id, "initial", 0, workDir, "0.177.3");
    const first = setup({ platform: "win32" });
    await first.start();
    const resumed = await first.call("continue", { ref: `codex:${id}` });
    expect(resumed.ok).toBe(true);
    const { terminal: address } = resumed.result as { terminal: string };
    const terminal = hc.terminals.get(address)!;
    expect(terminal.labels["nexbot.relay"]).toBe("off");
    terminal.status = { state: "working", app: "codex" };
    appendFileSync(file, JSON.stringify({
      type: "event_msg", timestamp: new Date().toISOString(), payload: { type: "task_started", turn_id: "live" },
    }) + "\n");
    const running = (t: ReturnType<typeof setup>) => t.sessions().some((row) =>
      row.nativeId === id && row.terminal === address && row.state === "running" && row.liveIn === "nexbot");
    await until(() => running(first) && first.bridge.handoffActiveSessionCount() === 0);
    expect(first.bridge.activeSessionCount()).toBeGreaterThan(0);
    await first.bridge.detach();
    expect(terminal.state).toBe("live");
    expect(terminal.interrupts).toBe(0);

    const second = setup({ platform: "win32" });
    await second.start();
    await until(() => running(second) && second.bridge.handoffActiveSessionCount() === 0);
    expect(hc.runs).toHaveLength(1);
    for (const relay of ["12345", undefined, "off"]) {
      if (relay) terminal.labels["nexbot.relay"] = relay;
      else delete terminal.labels["nexbot.relay"];
      hc.emit("snapshot", await hc.list());
      expect(second.bridge.handoffActiveSessionCount()).toBe(relay === "off" ? 0 : 1);
    }
    hc.emit("state", { status: "unavailable" });
    expect(second.bridge.handoffActiveSessionCount()).toBe(1);
  });

  it("finds its own terminals again after a restart", async () => {
    claudeTranscript(CID(1), "persisted");
    const first = setup();
    await first.start();
    const started = await first.call("continue", { ref: `claude:${CID(1)}`, effort: "xhigh", permissions: "full" });
    const address = (started.result as { terminal: string }).terminal;
    await first.bridge.detach();
    bridges.length = 0;

    const second = setup();
    await second.start();
    await until(() => second.sessions().find((row) => row.nativeId === CID(1))?.terminal === address);
    expect(second.sessions().find((row) => row.nativeId === CID(1))).toMatchObject({ liveIn: "nexbot", state: "idle", effort: "xhigh" });
    const again = await second.call("continue", { ref: `claude:${CID(1)}` }, "reuse-terminal");
    expect((again.result as { terminal: string }).terminal).toBe(address);
    // the mode is read back from the terminal's own arguments
    expect(await second.call("continue", { ref: `claude:${CID(1)}`, permissions: "full" }, "same-mode")).toMatchObject({ ok: true, result: { terminal: address } });
    expect(await second.call("continue", { ref: `claude:${CID(1)}`, permissions: "ask" }, "other-mode")).toMatchObject({ ok: false, error: { code: "busy" } });
    expect(hc.runs).toHaveLength(1);
  });
});

// ---------------------------------------------------------------------------
// Claude hooks (plan 7.1) and turn ends (plan 7.3)

describe("Claude hooks and turn ends", () => {
  const PLUGIN = path.join(path.dirname(fileURLToPath(import.meta.url)), "plugin");
  const BASH = { hook_event_name: "PermissionRequest", session_id: "s", tool_name: "Bash", tool_use_id: "toolu_1", tool_input: { command: "npm test" } };

  const hooked = (extra: Partial<CliAgentBridgeOptions> = {}) => setup({ pluginDir: PLUGIN, hookNode: process.execPath, hookSocketDir: root, turnFallbackMs: 60, ...extra });
  /** Windows terminals get the PowerShell copy of the plugin in the data directory (platformPlugin). */
  const pluginUsed = () => (process.platform === "win32" ? path.join(dataDir, "cli-agents-plugin") : PLUGIN);
  type Setup = ReturnType<typeof setup>;
  const requests = (t: Setup) => t.messages.filter((m): m is Extract<DeviceCliMessage, { type: "cli.request" }> => m.type === "cli.request");
  const turns = (t: Setup) => t.messages.filter((m): m is Extract<DeviceCliMessage, { type: "cli.turn" }> => m.type === "cli.turn");

  /** What the hook inside the terminal does: connects with the variables the terminal got. */
  function ask(env: Record<string, string>, event: string, input: unknown): { reply: Promise<Record<string, any> | null>; socket: net.Socket } {
    const socket = net.connect(env.NEXBOT_HOOK_PIPE);
    socket.setEncoding("utf8");
    socket.on("error", () => undefined);
    const reply = new Promise<Record<string, any> | null>((resolve) => {
      let buffer = "";
      socket.on("data", (chunk: string) => {
        buffer += chunk;
        const end = buffer.indexOf("\n");
        if (end >= 0) resolve(JSON.parse(buffer.slice(0, end)));
      });
      socket.on("close", () => resolve(null));
    });
    socket.on("connect", () => socket.write(JSON.stringify({ v: 1, token: env.NEXBOT_HOOK_TOKEN, event, input }) + "\n"));
    return { reply, socket };
  }

  async function startClaude(t: Setup) {
    claudeWritesTranscript();
    await t.start();
    const reply = await t.call("start", { engine: "claude", cwd: workDir });
    expect(reply.ok).toBe(true);
    const result = reply.result as { ref: string; terminal: string };
    return { ...result, terminal: hc.terminals.get(result.terminal)!, address: result.terminal };
  }

  it("starts Claude with the plugin and the hook variables", async () => {
    const t = hooked();
    const started = await startClaude(t);
    const id = started.ref.slice("claude:".length);
    expect(stripClaudeTeamArgs(started.terminal.argv)).toEqual(["/fake/bin/claude", "--session-id", id, "--effort", "high", "--dangerously-skip-permissions", "--plugin-dir", pluginUsed()]);
    expect(started.terminal.env).toMatchObject({ NEXBOT_HOOK_NODE: process.execPath });
    expect(started.terminal.env.NEXBOT_HOOK_TOKEN.endsWith(`.${id}`)).toBe(true);
    expect(started.terminal.env.NEXBOT_HOOK_PIPE).toBeTruthy();
  });

  it("turns a permission prompt into a card and relays the answer to the waiting hook", async () => {
    const t = hooked();
    const started = await startClaude(t);
    const conn = ask(started.terminal.env, "permission", BASH);
    const request = await until(() => requests(t).length === 1).then(() => requests(t)[0]);
    expect(request).toMatchObject({ ref: started.ref, kind: "permission", tool: "Bash", summary: "npm test" });

    const answered = await t.call("answer", { id: request.id, decision: "allow" });
    expect(answered).toMatchObject({ ok: true, result: { outcome: "ok" } });
    expect(await conn.reply).toEqual({ v: 1, decision: "allow" });

    // the request is closed now: a second answer finds nothing
    expect(await t.call("answer", { id: request.id, decision: "allow" })).toMatchObject({ ok: false, error: { code: "not_found" } });
  });

  it("relays a deny with its message and the answers of a question", async () => {
    const t = hooked();
    const started = await startClaude(t);
    const deny = ask(started.terminal.env, "permission", BASH);
    await until(() => requests(t).length === 1);
    await t.call("answer", { id: requests(t)[0].id, decision: "deny", message: "no" });
    expect(await deny.reply).toEqual({ v: 1, decision: "deny", message: "no" });

    const question = ask(started.terminal.env, "permission", { tool_name: "AskUserQuestion", tool_use_id: "q", tool_input: { questions: [{ question: "Pick?", options: [{ label: "A" }, { label: "B" }] }] } });
    await until(() => requests(t).length === 2);
    const card = requests(t)[1];
    expect(card).toMatchObject({ kind: "question", summary: "Pick?" });
    expect(await t.call("answer", { id: card.id, decision: "allow" })).toMatchObject({ ok: false, error: { code: "invalid" } });
    expect(await t.call("answer", { id: card.id, decision: "allow", answers: { "Pick?": "B" } })).toMatchObject({ ok: true });
    expect(await question.reply).toEqual({ v: 1, decision: "allow", answers: { "Pick?": "B" } });
  });

  it("closes the card as terminal when the prompt was answered at the computer", async () => {
    const t = hooked();
    const started = await startClaude(t);
    const conn = ask(started.terminal.env, "permission", BASH);
    await until(() => requests(t).length === 1);
    const post = ask(started.terminal.env, "post", { tool_name: "Bash", tool_use_id: "toolu_1", tool_input: { command: "npm test" } });
    await post.reply;
    await until(() => t.messages.some((m) => m.type === "cli.request.resolved"));
    expect(t.messages.find((m) => m.type === "cli.request.resolved")).toEqual({ type: "cli.request.resolved", id: requests(t)[0].id, by: "terminal" });
    expect(await conn.reply).toMatchObject({ decision: "pass" });
  });

  it("keeps a prompt open across a dropped link and announces it again when Core is back", async () => {
    const t = hooked();
    const started = await startClaude(t);
    const conn = ask(started.terminal.env, "permission", BASH);
    await until(() => requests(t).length === 1);
    const first = requests(t)[0];
    t.bridge.unlink();
    // a prompt that comes while the link is down waits as well (the terminal shows it meanwhile)
    const later = ask(started.terminal.env, "permission", { ...BASH, tool_use_id: "toolu_2", tool_input: { command: "npm run build" } });
    let settled = false;
    void conn.reply.then(() => (settled = true));
    void later.reply.then(() => (settled = true));
    await new Promise((resolve) => setTimeout(resolve, 150));
    expect(settled).toBe(false);
    expect(requests(t)).toHaveLength(1);

    t.bridge.link(t.link);
    await until(() => requests(t).length === 3);
    expect(requests(t).slice(1).map((r) => r.summary).sort()).toEqual(["npm run build", "npm test"]);
    expect(requests(t)[1].id === first.id || requests(t)[2].id === first.id).toBe(true);
    expect(await t.call("answer", { id: first.id, decision: "allow" })).toMatchObject({ ok: true });
    expect(await conn.reply).toEqual({ v: 1, decision: "allow" });
  });

  it("allows for the rest of the session only when Claude offered session rules", async () => {
    const t = hooked();
    const started = await startClaude(t);
    const suggested = { ...BASH, permission_suggestions: [{ type: "addRules", rules: [{ toolName: "Bash", ruleContent: "npm test" }], behavior: "allow", destination: "localSettings" }] };
    const conn = ask(started.terminal.env, "permission", suggested);
    await until(() => requests(t).length === 1);
    expect(requests(t)[0]).toMatchObject({ always: true });
    await t.call("answer", { id: requests(t)[0].id, decision: "allow", always: true });
    expect(await conn.reply).toEqual({ v: 1, decision: "allow", always: true });

    // without suggestions the card offers no "always", and an "always" answer is a plain allow
    const plain = ask(started.terminal.env, "permission", { ...BASH, tool_use_id: "toolu_3" });
    await until(() => requests(t).length === 2);
    expect(requests(t)[1].always).toBeUndefined();
    await t.call("answer", { id: requests(t)[1].id, decision: "allow", always: true });
    expect(await plain.reply).toEqual({ v: 1, decision: "allow" });
  });

  it("ignores a hook of a session whose terminal ended", async () => {
    const t = hooked();
    const started = await startClaude(t);
    hc.exit(started.address, 0);
    await until(() => t.sessions().find((row) => row.nativeId === started.ref.slice(7))?.liveIn !== "nexbot", 8000);
    expect(await ask(started.terminal.env, "permission", BASH).reply).toMatchObject({ decision: "pass" });
    expect(requests(t)).toHaveLength(0);
  });

  it("resumes with the plugin and the token of that session, and keeps Codex free of both", async () => {
    claudeTranscript(CID(1), "resume me");
    codexRollout(XID(1), "resume codex");
    const t = hooked();
    await t.start();
    await t.call("continue", { ref: `claude:${CID(1)}` });
    // a continued session keeps the CLI's own permission settings
    expect(stripClaudeTeamArgs(hc.last().argv)).toEqual(["/fake/bin/claude", "--resume", CID(1), "--effort", "high", "--plugin-dir", pluginUsed()]);
    expect(hc.last().env.NEXBOT_HOOK_TOKEN.endsWith(`.${CID(1)}`)).toBe(true);
    await t.call("continue", { ref: `codex:${XID(1)}` });
    expect(stripCodexTeamArgs(hc.last().argv)).toEqual(["/fake/bin/codex", "resume", XID(1), "-c", "model_reasoning_effort=high", "-c", "check_for_update_on_startup=false"]);
    expect(hc.last().env.NEXBOT_HOOK_PIPE).toBeUndefined();
  });

  it("starts without the plugin when it is missing, and the answer operation finds nothing", async () => {
    const t = setup({ pluginDir: path.join(root, "no-plugin") });
    const started = await startClaude(t);
    expect(started.terminal.argv).not.toContain("--plugin-dir");
    expect(started.terminal.env.NEXBOT_HOOK_PIPE).toBeUndefined();
    expect(await t.call("answer", { id: "x", decision: "allow" })).toMatchObject({ ok: false, error: { code: "not_found" } });
  });

  it("stops listening when the bridge detaches", async () => {
    const t = hooked();
    const started = await startClaude(t);
    const conn = ask(started.terminal.env, "permission", BASH);
    await until(() => requests(t).length === 1);
    await t.bridge.detach();
    expect(await conn.reply).toMatchObject({ decision: "pass" });
    const after = ask(started.terminal.env, "permission", BASH);
    expect(await after.reply).toBeNull();
  });

  it("reports the Stop hook as a turn end", async () => {
    const t = hooked();
    const started = await startClaude(t);
    expect(await ask(started.terminal.env, "stop", { hook_event_name: "Stop" }).reply).toMatchObject({ decision: "pass" });
    expect(turns(t)).toMatchObject([{ ref: started.ref, turn: 1, reason: "end" }]);
  });

  it("reports a sub-second Claude API failure once without busy, even if Stop arrives late", async () => {
    const t = hooked();
    const started = await startClaude(t);
    const id = started.ref.slice(7);
    claudeLive(4242, id, "idle");
    await t.bridge.refreshSessions();
    const file = path.join(claudeDir, "projects", "proj", id + ".jsonl");
    const failure = { type: "assistant", timestamp: new Date().toISOString(), isApiErrorMessage: true, error: "authentication_failed" };
    appendFileSync(file, JSON.stringify({ ...failure, retryAttempt: 1, maxRetries: 2 }) + "\n");
    await t.bridge.refreshSessions();
    await new Promise(resolve => setTimeout(resolve, 100));
    expect(turns(t)).toEqual([]);
    appendFileSync(file, JSON.stringify(failure) + "\n");
    await t.bridge.refreshSessions();
    await until(() => turns(t).length === 1);
    await ask(started.terminal.env, "stop", { hook_event_name: "Stop" }).reply;
    await t.bridge.refreshSessions();
    expect(turns(t)).toMatchObject([{ ref: started.ref, turn: 1, reason: "error", error: "模型服务的密钥无效或没有权限" }]);
  });

  it("falls back to the status change when no Stop hook came, once", async () => {
    const t = hooked();
    const started = await startClaude(t);
    const id = started.ref.slice(7);
    claudeLive(4242, id, "busy");
    await t.bridge.refreshSessions();
    expect(t.sessions().find((row) => row.nativeId === id)?.state).toBe("running");
    claudeLive(4242, id, "idle");
    await t.bridge.refreshSessions();
    await until(() => turns(t).length === 1);
    expect(turns(t)[0]).toMatchObject({ ref: started.ref, turn: 1, reason: "end" });
    await new Promise((resolve) => setTimeout(resolve, 250));
    expect(turns(t)).toHaveLength(1);
  });

  it("does not report the same turn again when the Stop hook came first", async () => {
    const t = hooked();
    const started = await startClaude(t);
    const id = started.ref.slice(7);
    claudeLive(4242, id, "busy");
    await t.bridge.refreshSessions();
    await ask(started.terminal.env, "stop", { hook_event_name: "Stop" }).reply;
    claudeLive(4242, id, "idle");
    await t.bridge.refreshSessions();
    await new Promise((resolve) => setTimeout(resolve, 300));
    expect(turns(t)).toHaveLength(1);
  });

  it("does not report a turn for a session that is busy again before the fallback fires", async () => {
    const t = hooked({ turnFallbackMs: 200 });
    const started = await startClaude(t);
    const id = started.ref.slice(7);
    claudeLive(4242, id, "busy");
    await t.bridge.refreshSessions();
    claudeLive(4242, id, "idle");
    await t.bridge.refreshSessions();
    claudeLive(4242, id, "busy");
    await t.bridge.refreshSessions();
    await new Promise((resolve) => setTimeout(resolve, 400));
    expect(turns(t)).toHaveLength(0);
  });

  it("reports Codex completion, interruption and terminal failure once each from a managed rollout", async () => {
    const file = codexRollout(XID(1), "codex turns");
    const t = hooked();
    await t.start();
    await t.call("continue", { ref: `codex:${XID(1)}` });
    await new Promise((resolve) => setTimeout(resolve, 250));
    const line = (type: string, at: number, error?: unknown) => JSON.stringify({ timestamp: new Date(at).toISOString(), type: "event_msg", payload: { type, turn_id: `t-${at}`, error } }) + "\n";
    const now = Date.now();
    appendFileSync(file, line("task_started", now) + line("task_complete", now + 1000));
    await until(() => turns(t).length === 1);
    appendFileSync(file, line("task_started", now + 2000) + line("turn_aborted", now + 3000));
    await until(() => turns(t).length === 2);
    const error = { message: "failed to load workspace requirements: invalid data", codex_error_info: "other" };
    appendFileSync(file, line("task_started", now + 4000) + line("stream_error", now + 4100, error)
      + line("task_complete", now + 5000, error) + line("task_started", now + 6000) + line("task_complete", now + 7000));
    await until(() => turns(t).length >= 4);
    expect(turns(t)).toMatchObject([
      { ref: `codex:${XID(1)}`, turn: 1, reason: "end", endedAt: now + 1000 },
      { ref: `codex:${XID(1)}`, turn: 2, reason: "interrupted", endedAt: now + 3000 },
      { ref: `codex:${XID(1)}`, turn: 3, reason: "error", endedAt: now + 5000, error: "Codex 无法加载工作区要求" },
      { ref: `codex:${XID(1)}`, turn: 4, reason: "end", endedAt: now + 7000 },
    ]);
  });

  it("catches fast Codex startup failures before rollout discovery without replaying old history on resume or restore", async () => {
    let clock = Date.now();
    const error = { message: "failed to load workspace requirements: invalid data", codex_error_info: "other" };
    const line = (type: string, at: number, turnId: string, err?: unknown) =>
      JSON.stringify({ timestamp: new Date(at).toISOString(), type: "event_msg", payload: { type, turn_id: turnId, last_agent_message: null, error: err } }) + "\n";

    // Resumed session with an older failure in its rollout must not replay history.
    const resumedFile = codexRollout(XID(2), "resumed", 120_000);
    appendFileSync(resumedFile, line("task_started", clock - 65_000, "old-1") + line("task_complete", clock - 60_000, "old-1", error));
    let fastFile = "";
    const t = hooked({
      now: () => clock,
      readerPollMs: 25,
      prepareCodexThread: async ({ cwd }) => {
        fastFile = codexRollout(XID(3), "", 0, cwd);
        return XID(3);
      },
    });
    await t.start();
    clock += 5_000;
    await t.call("continue", { ref: `codex:${XID(2)}` });
    await new Promise((resolve) => setTimeout(resolve, 150));
    expect(turns(t)).toEqual([]);

    // Restored terminal with registeredAt=0 must fall back to observeErrorsSince rather than epoch 0.
    const internals = t.bridge as unknown as {
      terminals: Map<string, { registeredAt: number }>;
      codexTails: Map<string, { reader: { close(): void; poll(): Promise<void> } }>;
    };
    t.bridge.unlink();
    for (const info of internals.terminals.values()) info.registeredAt = 0;
    for (const tail of internals.codexTails.values()) tail.reader.close();
    internals.codexTails.clear();
    // Reconnecting with no existing tail creates the reader and polls immediately.
    t.bridge.link(t.link);
    const restored = `codex:${XID(2)}`;
    await until(() => internals.codexTails.has(restored));
    await internals.codexTails.get(restored)!.reader.poll();
    expect(turns(t)).toEqual([]);

    // Fast startup failure written during launch before syncCodexTails attaches (even after clock advances) is caught.
    let failedAt = 0;
    hc.onRun = () => {
      failedAt = clock + 10;
      appendFileSync(fastFile, line("task_complete", failedAt, "fast-1", error));
      clock += 10_000;
    };
    const started = await t.call("start", { engine: "codex", cwd: workDir });
    expect(started.ok).toBe(true);
    await until(() => turns(t).length === 1);
    expect(turns(t)).toMatchObject([
      { ref: `codex:${XID(3)}`, turn: 1, reason: "error", endedAt: failedAt, error: "Codex 无法加载工作区要求" },
    ]);
  });

  it("recovers Codex failures across v2 format-switch resets and reconnects without firing stale errors on a newer turn", async () => {
    const file = codexRollout(XID(4), "codex reset", 60_000);
    const t = hooked({ readerPollMs: 25 });
    await t.start();
    await t.call("continue", { ref: `codex:${XID(4)}` });
    await new Promise((resolve) => setTimeout(resolve, 150));

    const now = Date.now();
    const workspaceError = { message: "failed to load workspace requirements: invalid data", codex_error_info: "other" };
    // Format switch (item_completed) + task_complete(error) + trailing non-turn compacted notice in one batch.
    appendFileSync(
      file,
      [
        JSON.stringify({
          timestamp: new Date(now + 50).toISOString(),
          type: "event_msg",
          payload: { type: "item_completed", item: { type: "AgentMessage", id: "a-1", text: "starting", phase: "commentary" } },
        }),
        JSON.stringify({
          timestamp: new Date(now + 100).toISOString(),
          type: "event_msg",
          payload: { type: "task_complete", turn_id: "reset-1", last_agent_message: null, error: workspaceError },
        }),
        JSON.stringify({ timestamp: new Date(now + 110).toISOString(), type: "compacted", payload: { message: "" } }),
      ].join("\n") + "\n",
    );
    await until(() => turns(t).length === 1);
    expect(turns(t)[0]).toMatchObject({
      ref: `codex:${XID(4)}`,
      turn: 1,
      reason: "error",
      endedAt: now + 100,
      error: "Codex 无法加载工作区要求",
    });

    // Offline failure during a dropped link is recovered once on reconnect.
    t.bridge.unlink();
    appendFileSync(
      file,
      JSON.stringify({
        timestamp: new Date(now + 500).toISOString(),
        type: "event_msg",
        payload: {
          type: "task_complete",
          turn_id: "offline-1",
          last_agent_message: null,
          error: { message: "sandbox timed out 500", codex_error_info: "sandbox_error" },
        },
      }) + "\n",
    );
    await new Promise((resolve) => setTimeout(resolve, 120));
    expect(turns(t)).toHaveLength(1);
    t.bridge.link(t.link);
    await until(() => turns(t).length === 2);
    expect(turns(t)[1]).toMatchObject({
      ref: `codex:${XID(4)}`,
      turn: 2,
      reason: "error",
      endedAt: now + 500,
      error: "Codex 沙箱执行失败",
    });

    // An older offline failure superseded by a newly started turn must not fire on reconnect.
    t.bridge.unlink();
    appendFileSync(
      file,
      [
        JSON.stringify({
          timestamp: new Date(now + 800).toISOString(),
          type: "event_msg",
          payload: { type: "task_complete", turn_id: "superseded-err", last_agent_message: null, error: workspaceError },
        }),
        JSON.stringify({
          timestamp: new Date(now + 900).toISOString(),
          type: "event_msg",
          payload: { type: "task_started", turn_id: "active-next" },
        }),
      ].join("\n") + "\n",
    );
    await new Promise((resolve) => setTimeout(resolve, 120));
    t.bridge.link(t.link);
    await new Promise((resolve) => setTimeout(resolve, 150));
    expect(turns(t)).toHaveLength(2);
  });

  it("lets a rollout supply specific error details ahead of a detail-less daemon failure and falls back when rollout stays silent", async () => {
    const file = codexRollout(XID(5), "daemon race", 60_000);
    let onLine: (line: string) => void = () => {};
    let onClose: () => void = () => {};
    let daemonReady = false;
    let closed = false;
    const push = (message: Record<string, unknown>) => onLine(JSON.stringify(message));
    const peer: DaemonPeer = {
      send: (raw) => {
        if (closed) return false;
        const msg = JSON.parse(raw) as { id?: number; method?: string };
        if (msg.id !== undefined) {
          // The terminal must own this thread before the daemon announces its completion.
          const result = msg.method === "thread/loaded/list" ? { data: [], nextCursor: null } : {};
          if (msg.method === "initialize") daemonReady = true;
          queueMicrotask(() => push({ id: msg.id, result }));
        }
        return true;
      },
      close: () => {
        if (closed) return;
        closed = true;
        onClose();
      },
      onLine: (listener) => void (onLine = listener),
      onClose: (listener) => void (onClose = listener),
    };

    const t = hooked({
      readerPollMs: 25,
      codexDaemonDetailGraceMs: 120,
      codexDaemon: { connect: async () => peer, detect: async () => true, listEveryMs: 0 },
    });
    await t.start();
    expect((await t.call("continue", { ref: `codex:${XID(5)}` })).ok).toBe(true);
    await until(() => daemonReady);
    const tails = (t.bridge as unknown as { codexTails: Map<string, { reader: { poll(): Promise<void> } }> }).codexTails;
    await until(() => tails.has(`codex:${XID(5)}`));
    await tails.get(`codex:${XID(5)}`)!.reader.poll();

    // Daemon reports status=failed without error detail first; rollout provides specific reason at a different timestamp.
    push({ method: "turn/completed", params: { threadId: XID(5), turn: { id: "race-1", status: "failed" } } });
    await new Promise((resolve) => setTimeout(resolve, 20));
    const rolloutTs = Date.now() - 50;
    appendFileSync(
      file,
      JSON.stringify({
        timestamp: new Date(rolloutTs).toISOString(),
        type: "event_msg",
        payload: {
          type: "task_complete",
          turn_id: "race-1",
          last_agent_message: null,
          error: { message: "failed to load workspace requirements: invalid data", codex_error_info: "other" },
        },
      }) + "\n",
    );
    await until(() => turns(t).length === 1);
    await new Promise((resolve) => setTimeout(resolve, 200));
    expect(turns(t)).toHaveLength(1);
    expect(turns(t)[0]).toMatchObject({
      ref: `codex:${XID(5)}`,
      turn: 1,
      reason: "error",
      endedAt: rolloutTs,
      error: "Codex 无法加载工作区要求",
    });

    // When rollout writes no failure record, the detail-less daemon failure still reports after the grace window.
    push({ method: "turn/completed", params: { threadId: XID(5), turn: { id: "race-2", status: "failed" } } });
    await until(() => turns(t).length === 2);
    expect(turns(t)[1]).toMatchObject({
      ref: `codex:${XID(5)}`,
      turn: 2,
      reason: "error",
      error: "Codex 执行失败",
    });

    // A boundary without a diagnostic must not downgrade a known failure.
    push({ method: "turn/completed", params: { threadId: XID(5), turn: { id: "race-3", status: "failed" } } });
    appendFileSync(file, JSON.stringify({
      timestamp: new Date().toISOString(), type: "event_msg", payload: { type: "task_complete", turn_id: "race-3" },
    }) + "\n");
    await until(() => turns(t).length === 3);
    expect(turns(t)[2]).toMatchObject({ turn: 3, reason: "error", error: "Codex 执行失败" });
  });
});

describe("launch options, search and attachments", () => {
  it("lists the features this executor has", async () => {
    const t = setup();
    await t.bridge.prepare();
    expect(t.bridge.capability().features).toEqual(["search", "launchOptions", "attach", "models", "dirs", "permissions", "inboxSteer", "permissionModes", "skills", "gitBranch", "sessionManage", "workerHistoryV1", "team", "teamHandoff", "files", "probe", "conversation", "compact", "regenerate", "dispatchChecks", "forkAt", "accounts", "harnesses", "terminalRecovery", "harnessUpgrade5m", "ossAttach", "claudeSettings", "harnessInstall", "accountApi", ...(process.platform === "win32" ? [] : ["accountShell"]), "agyPool"]);
  });

  it.each([["effort,xhigh_effort", "xhigh"], ["effort", "high"]])("reports the Claude launch flag after resolving %s", async (capabilities, expected) => {
    claudeWritesTranscript();
    const model = "cpa/fixture";
    const t = setup({ env: { ANTHROPIC_CUSTOM_MODEL_OPTION: model, CLAUDE_CODE_MODEL_CAPABILITIES: `${model}=${capabilities}` } });
    await t.start();
    const started = await t.call("start", { engine: "claude", cwd: workDir, model, effort: "xhigh" });
    const { terminal } = started.result as { terminal: string };
    const { argv } = hc.last();
    expect(argv[argv.indexOf("--effort") + 1]).toBe(expected);
    expect(t.sessions().find(row => row.terminal === terminal)?.effort).toBe(expected);
    expect(t.messages.some(m => m.type === "cli.sessions" && m.upserts.some(row => row.terminal === terminal && row.effort === expected))).toBe(true);
  });

  it("starts and continues with the model and effort the user picked", async () => {
    claudeWritesTranscript();
    codexRollout(XID(1), "resume codex");
    const t = setup();
    await t.start();
    const started = await t.call("start", { engine: "claude", cwd: workDir, model: "opus", effort: "max" });
    expect(started.ok).toBe(true);
    const id = (started.result as { ref: string }).ref.slice("claude:".length);
    expect(stripClaudeTeamArgs(hc.last().argv)).toEqual(["/fake/bin/claude", "--session-id", id, "--model", "opus", "--effort", "max", "--dangerously-skip-permissions"]);
    expect((await t.call("continue", { ref: `codex:${XID(1)}`, model: "gpt-6.2-sol", effort: "ultra" })).ok).toBe(true);
    expect(stripCodexTeamArgs(hc.last().argv)).toEqual(["/fake/bin/codex", "resume", XID(1), "-m", "gpt-6.2-sol", "-c", "model_reasoning_effort=ultra", "-c", "check_for_update_on_startup=false"]);
  });

  it("starts asking when the user chose ask, and continues with full access when asked", async () => {
    claudeWritesTranscript();
    claudeTranscript(CID(1), "resume me");
    codexRollout(XID(1), "resume codex");
    const t = setup();
    await t.start();
    const asked = await t.call("start", { engine: "claude", cwd: workDir, permissions: "ask" });
    expect(asked.ok).toBe(true);
    expect(stripClaudeTeamArgs(hc.last().argv)).toEqual(["/fake/bin/claude", "--session-id", (asked.result as { ref: string }).ref.slice("claude:".length), "--effort", "high", "--permission-mode", "default"]);
    expect((await t.call("continue", { ref: `claude:${CID(1)}`, permissions: "full" })).ok).toBe(true);
    expect(stripClaudeTeamArgs(hc.last().argv)).toEqual(["/fake/bin/claude", "--resume", CID(1), "--effort", "high", "--dangerously-skip-permissions"]);
    expect((await t.call("continue", { ref: `codex:${XID(1)}`, permissions: "full" })).ok).toBe(true);
    expect(stripCodexTeamArgs(hc.last().argv)).toEqual(["/fake/bin/codex", "resume", XID(1), "-c", "model_reasoning_effort=high", "--dangerously-bypass-approvals-and-sandbox", "-c", "check_for_update_on_startup=false"]);
  });

  it("honours the CLI's configured default effort when start or continue omits effort", async () => {
    claudeWritesTranscript();
    codexRollout(XID(1), "resume codex");
    mkdirSync(claudeDir, { recursive: true });
    writeFileSync(path.join(claudeDir, "settings.json"), JSON.stringify({ effortLevel: "xhigh" }));
    mkdirSync(codexHome, { recursive: true });
    writeFileSync(path.join(codexHome, "config.toml"), 'model = "gpt-6.2-sol"\nmodel_reasoning_effort = "xhigh"\n');
    const t = setup({ env: { CLAUDE_CONFIG_DIR: claudeDir, CODEX_HOME: codexHome } });
    await t.start();
    const started = await t.call("start", { engine: "claude", cwd: workDir });
    expect(started.ok).toBe(true);
    const id = (started.result as { ref: string }).ref.slice("claude:".length);
    expect(stripClaudeTeamArgs(hc.last().argv)).toEqual(["/fake/bin/claude", "--session-id", id, "--effort", "xhigh", "--dangerously-skip-permissions"]);
    expect((await t.call("continue", { ref: `codex:${XID(1)}` })).ok).toBe(true);
    expect(stripCodexTeamArgs(hc.last().argv)).toEqual(["/fake/bin/codex", "resume", XID(1), "-c", "model_reasoning_effort=xhigh", "-c", "check_for_update_on_startup=false"]);
  });

  it.each(["allow", "discuss"])("uses keys for a screen-only approval and reports when it could not forward a reason (%s)", async action => {
    claudeWritesTranscript();
    const t = setup({ screenPromptMs: 20, screenPromptGraceMs: 0 });
    await t.start();
    const started = await t.call("start", { engine: "claude", cwd: workDir, permissions: "ask" });
    const { ref, terminal } = started.result as { ref: CliSessionRef; terminal: string };
    const fake = hc.terminals.get(terminal)!;
    fake.status = "blocked";
    fake.screen = [
      "─".repeat(80),
      " Read file",
      " Read(C:\\Temp\\shot.png)",
      " Do you want to proceed?",
      " ❯ 1. Yes",
      "   2. Yes, allow reading from /c/Temp during this session",
      "   3. No",
      " Esc to cancel · Tab to amend",
    ].join("\n");
    hc.onKeys = (term) => {
      term.status = "working";
      term.screen = "● Reading…";
    };
    await until(() => t.messages.some((m) => m.type === "cli.request"));
    const card = t.messages.find((m): m is Extract<DeviceCliMessage, { type: "cli.request" }> => m.type === "cli.request")!;
    expect(card).toMatchObject({ ref, kind: "permission", tool: "Read", summary: "C:\\Temp\\shot.png", always: true });
    if (action === "discuss") {
      expect(await t.call("answer", { id: card.id, decision: "deny", message: "先聊两句" })).toMatchObject({ ok: true, result: { outcome: "denied_without_reason" } });
      expect(fake.pressed).toEqual(["3"]);
    } else {
      expect(await t.call("answer", { id: card.id, decision: "allow", always: true })).toMatchObject({ ok: true, result: { outcome: "ok" } });
      expect(fake.pressed).toEqual(["2"]);
    }
    // answered: a second answer finds nothing and no new card comes for the cleared screen
    expect(await t.call("answer", { id: card.id, decision: "allow" })).toMatchObject({ ok: false, error: { code: "not_found" } });
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(t.messages.filter((m) => m.type === "cli.request")).toHaveLength(1);
  });

  it("uses the closest advertised effort when Codex's default model does not offer high", async () => {
    const t = setup();
    codexRollout(XID(1), "resume codex");
    writeFileSync(path.join(codexHome, "config.toml"), 'model = "fixture-model"');
    writeFileSync(path.join(codexHome, "models_cache.json"), JSON.stringify({
      models: [{ slug: "fixture-model", supported_reasoning_levels: ["low", "medium"] }],
    }));
    await t.start();
    expect((await t.call("continue", { ref: `codex:${XID(1)}` })).ok).toBe(true);
    expect(stripCodexTeamArgs(hc.last().argv)).toEqual(["/fake/bin/codex", "resume", XID(1), "-c", "model_reasoning_effort=medium", "-c", "check_for_update_on_startup=false"]);
    expect(t.sessions().find(row => row.nativeId === XID(1))?.effort).toBe("medium");
  });

  it("refuses an effort the engine lacks, and fails cleanly when ZCode is unavailable", async () => {
    const t = setup();
    await t.start();
    // the device parses the op itself: a bad effort never reaches cliArgs
    expect(await t.call("start", { engine: "claude", cwd: workDir, effort: "ultra" })).toMatchObject({ ok: false, error: { code: "invalid" } });
    expect(await t.call("start", { engine: "zcode", cwd: workDir, effort: "turbo" as never })).toMatchObject({ ok: false, error: { code: "invalid" } });
    const zcode = await t.call("start", { engine: "zcode", cwd: workDir, model: "magpie/zcode/GLM-5.3-Flash" });
    expect(zcode).toMatchObject({ ok: false, error: { code: "cli_missing" } });
    expect(hc.runs).toHaveLength(0);
  });

  it("searches every listed session's messages, newest first", async () => {
    claudeTranscript(CID(1), "Deploy the main branch", 120_000);
    claudeTranscript(CID(2), "deploy something else", 60_000);
    const file = codexRollout(XID(1), "ignored event text");
    appendFileSync(file, JSON.stringify({ type: "response_item", payload: { type: "message", role: "assistant", content: [{ type: "output_text", text: "main deploy done" }] } }) + "\n");
    const t = setup();
    await t.start();
    const reply = await t.call("search", { query: "deploy MAIN" });
    expect(reply).toMatchObject({ ok: true });
    // the Claude transcripts are newer than the rollout
    expect((reply.result as { hits: unknown[] }).hits).toEqual([
      { ref: `claude:${CID(1)}`, snippet: "Deploy the main branch" },
      { ref: `codex:${XID(1)}`, snippet: "main deploy done" },
    ]);
    expect(await t.call("search", { query: "deploy", limit: 1 })).toMatchObject({ ok: true, result: { hits: [{ ref: `claude:${CID(2)}` }] } });
    expect(await t.call("search", { query: "nowhere" })).toMatchObject({ ok: true, result: { hits: [] } });
  });

  it("writes an attachment under the session's folder with a safe name and returns its absolute path", async () => {
    claudeTranscript(CID(1), "attach here");
    const attachDir = path.join(root, "attachments");
    const t = setup({ attachDir });
    await t.start();
    const data = Buffer.from("png bytes").toString("base64");
    const reply = await t.call("attach", { ref: `claude:${CID(1)}`, name: "..\\../.hidden\\evil name?.png", data });
    expect(reply.ok).toBe(true);
    const saved = (reply.result as { path: string }).path;
    expect(path.isAbsolute(saved)).toBe(true);
    expect(path.dirname(saved)).toBe(path.join(attachDir, `claude-${CID(1)}`));
    expect(path.basename(saved)).toMatch(/^[0-9a-f]{8}-evil_name_.png$/);
    expect(readFileSync(saved, "utf8")).toBe("png bytes");
    // a second file of the same name gets its own path
    const again = await t.call("attach", { ref: `claude:${CID(1)}`, name: "图 1.png", data });
    expect(path.basename((again.result as { path: string }).path)).toMatch(/^[0-9a-f]{8}-图_1.png$/);
  });

  it("authenticates the direct download before writing a device attachment", async () => {
    claudeTranscript(CID(1), "attach here");
    const secret = Buffer.alloc(32, 5);
    const data = Buffer.alloc(1024 * 1024 + 1, 9);
    const encrypted = sealCliFile(data, secret);
    const url = `https://fixture.oss-cn-beijing.aliyuncs.com/nexbot/attachments/v1/${"1".repeat(64)}/${CID(1)}.enc?OSSAccessKeyId=fixture&Expires=1999999999&Signature=test`;
    const download = { url, fileKey: secret.toString("base64"), size: data.length, etag: '"v1"' };
    const attachDir = path.join(root, "attachments");
    const transport: typeof fetch = async (input, init) => {
      expect(input).toBe(url);
      expect(new Headers(init?.headers).get("authorization")).toBeNull();
      return new Response(new Uint8Array(encrypted), { headers: { etag: download.etag } });
    };
    const t = setup({ attachDir, fetch: transport });
    await t.start();
    const ref = `claude:${CID(1)}` as const;
    const invalid = { ...download, fileKey: Buffer.alloc(32, 4).toString("base64") };
    expect(await t.call("attach", { ref, name: "file.bin", download: invalid })).toMatchObject({ ok: false });
    expect(existsSync(attachDir)).toBe(false);
    const result = await t.call("attach", { ref, name: "file.bin", download });
    expect(result.ok).toBe(true);
    expect(readFileSync((result.result as { path: string }).path).equals(data)).toBe(true);
    expect(JSON.stringify(t.messages)).not.toContain(download.fileKey);
  });

  it("refuses an attachment for an unknown session or over 8 MiB", async () => {
    claudeTranscript(CID(1), "attach here");
    const t = setup({ attachDir: path.join(root, "attachments") });
    await t.start();
    expect(await t.call("attach", { ref: `claude:${CID(9)}`, name: "a.txt", data: "aGk=" })).toMatchObject({ ok: false, error: { code: "not_found" } });
    // the longest base64 the parser takes still decodes to one byte too many
    const big = "A".repeat(Math.ceil((8 * 1024 * 1024) / 3) * 4);
    expect(await t.call("attach", { ref: `claude:${CID(1)}`, name: "big.bin", data: big })).toMatchObject({ ok: false, error: { code: "too_large" } });
    expect(existsSync(path.join(root, "attachments", `claude-${CID(1)}`))).toBe(false);
  });

  it("replaces multiline team envelopes with a fixed nex inbox pointer on terminal fallback and replays op replies on resync", async () => {
    claudeWritesTranscript();
    const t = setup();
    await t.start();
    const started = await t.call("start", { engine: "claude", cwd: workDir }, "start-team-1");
    expect(started.ok).toBe(true);
    const { ref, terminal: address } = started.result as { ref: CliOpArgs["send"]["ref"]; terminal: string };

    // 1. Managed Claude without a native inbox route must never receive raw multiline team text in PTY.
    const multilineEnvelope = `<!-- nexagent-team:{"kind":"report","heading":"agy-1"} -->\nline 1\nline 2\nline 3`;
    const sent = await t.call("send", { ref, text: multilineEnvelope }, "send-team-1");
    expect(sent.ok).toBe(true);
    expect(hc.terminals.get(address)!.sent).toEqual([{ terminal: address, text: "[NexAgent] You have a new team message. Run `nex inbox`." }]);

    // 2. Reconnecting with `cli.resync { reconcileOps }` replays stored done op replies so Core can recover lost start receipts.
    t.messages.length = 0;
    t.bridge.handle({ type: "cli.resync", reconcileOps: ["start-team-1"] });
    await until(() => t.messages.some((m) => m.type === "cli.reply" && m.opId === "start-team-1"));
    expect(t.messages.find((m) => m.type === "cli.reply" && m.opId === "start-team-1")).toMatchObject({
      ok: true,
      result: { ref, terminal: address },
    });
  });
});

describe("idle hibernation", () => {
  const HOUR = 3_600_000;
  const teamConfig = (activeTeamRuns: string[], activeLeadRefs: string[] = []) => ({
    type: "cli.team.config" as const,
    config: { dispatchMode: "prompt" as const, allowNexInAsk: false, activeLeadRefs, activeTeamRuns },
  });

  const seed = (...ns: number[]) => { for (const n of ns) claudeTranscript(CID(n), `session ${n}`, 10 * HOUR); };
  async function resumed(t: ReturnType<typeof setup>, n: number) {
    const reply = await t.call("continue", { ref: `claude:${CID(n)}` });
    expect(reply.ok).toBe(true);
    await listed();
    return (reply.result as { terminal: string }).terminal;
  }
  /** The bridge counts a terminal once herdr-core has listed it (a refresh follows each event). */
  const listed = () => new Promise((resolve) => setTimeout(resolve, 150));

  it("ends an idle terminal's CLI after the idle time, and the next continue resumes the session", async () => {
    seed(1);
    const t = setup();
    await t.start();
    const address = await resumed(t, 1);
    const pid = hc.terminals.get(address)!.pid!;
    expect(await t.bridge.sweepIdleSessions(Date.now() + 1.5 * HOUR)).toEqual([]);
    expect(await t.bridge.sweepIdleSessions(Date.now() + 3 * HOUR)).toEqual([`claude:${CID(1)}`]);
    expect(hc.killed).toEqual([pid]);
    await until(() => t.sessions().find((row) => row.nativeId === CID(1))?.state === "stopped");
    const again = await t.call("continue", { ref: `claude:${CID(1)}` });
    expect(again.ok).toBe(true);
    expect((again.result as { terminal: string }).terminal).not.toBe(address);
  });

  it("keeps a terminal someone uses or watches, and the lead of an open collaboration", async () => {
    seed(1, 2, 3);
    const t = setup();
    await t.start();
    await resumed(t, 1);
    await resumed(t, 2);
    await resumed(t, 3);
    t.bridge.handle({ type: "cli.term.open", sid: 7, ref: `claude:${CID(2)}`, cols: 100, rows: 30, observe: true });
    await until(() => t.messages.some((m) => m.type === "cli.term.opened" && m.sid === 7));
    t.bridge.handle(teamConfig([], [`claude:${CID(3)}`]));
    const later = Date.now() + 3 * HOUR;
    // a message sent "now" (in the test's future) counts as use
    expect(await t.bridge.sweepIdleSessions(later)).toEqual([`claude:${CID(1)}`]);
    expect(hc.killed).toHaveLength(1);
  });

  it("retires a worker soon after its collaboration closes, and keeps it while the run is open", async () => {
    claudeWritesTranscript();
    const t = setup();
    await t.start();
    const reply = await t.call("start", { engine: "claude", cwd: workDir, team: { runId: "run-1", workerName: "w1" } });
    expect(reply.ok).toBe(true);
    const { ref, terminal } = reply.result as { ref: string; terminal: string };
    expect(hc.terminals.get(terminal)!.labels["nexbot.team-run"]).toBe("run-1");
    await listed();
    const soon = Date.now() + 20 * 60_000;
    // an older Core says nothing about runs: workers stay
    expect(await t.bridge.sweepIdleSessions(soon)).toEqual([]);
    t.bridge.handle(teamConfig(["run-1"]));
    expect(await t.bridge.sweepIdleSessions(soon)).toEqual([]);
    t.bridge.handle(teamConfig([]));
    expect(await t.bridge.sweepIdleSessions(Date.now() + 5 * 60_000)).toEqual([]);
    expect(await t.bridge.sweepIdleSessions(soon)).toEqual([ref]);
  });

  it("above the live limit ends the longest-idle terminals first, never one used in the last minutes", async () => {
    seed(1, 2, 3, 4);
    const t = setup({ hibernate: { maxLive: 2 } });
    await t.start();
    for (const n of [1, 2, 3, 4]) await resumed(t, n);
    const now = Date.now();
    expect(await t.bridge.sweepIdleSessions(now + 5 * 60_000)).toEqual([]);
    const ended = await t.bridge.sweepIdleSessions(now + HOUR);
    expect(ended).toHaveLength(2);
    expect(hc.killed).toHaveLength(2);
    expect([...hc.terminals.values()].filter((terminal) => terminal.state === "live")).toHaveLength(2);
  });

  it("is off with hibernate: false", async () => {
    seed(1);
    const t = setup({ hibernate: false });
    await t.start();
    await resumed(t, 1);
    expect(await t.bridge.sweepIdleSessions(Date.now() + 100 * HOUR)).toEqual([]);
  });
});

describe("model relay self-heal", () => {
  const HOUR = 3_600_000;
  const listed = () => new Promise((resolve) => setTimeout(resolve, 150));
  /** The first terminal plays one an earlier client launched: its CLI calls a relay port nobody serves now. */
  const firstOnStalePort = () => {
    let runs = 0;
    hc.onRun = (terminal) => {
      if (runs++ === 0) terminal.labels["nexbot.relay"] = "5803";
    };
  };

  it("ends an idle session stuck on an unserved relay address, even with idle hibernation off, and continue resumes it", async () => {
    claudeTranscript(CID(1), "session 1", 10 * HOUR);
    firstOnStalePort();
    const t = setup({ hibernate: false });
    await t.start();
    const reply = await t.call("continue", { ref: `claude:${CID(1)}` });
    expect(reply.ok).toBe(true);
    const address = (reply.result as { terminal: string }).terminal;
    await listed();
    const pid = hc.terminals.get(address)!.pid!;
    expect(await t.bridge.sweepStaleSessions()).toEqual([`claude:${CID(1)}`]);
    expect(hc.killed).toEqual([pid]);
    await until(() => t.sessions().find((row) => row.nativeId === CID(1))?.state === "stopped");
    const again = await t.call("continue", { ref: `claude:${CID(1)}` });
    expect(again.ok).toBe(true);
    const fresh = (again.result as { terminal: string }).terminal;
    expect(fresh).not.toBe(address);
    expect(hc.terminals.get(fresh)!.labels["nexbot.relay"]).toBe("off");
    expect(await t.bridge.sweepStaleSessions()).toEqual([]);
  });

  it("resumes a session stuck on an unserved relay address before a message goes out", async () => {
    claudeTranscript(CID(2), "session 2", 10 * HOUR);
    firstOnStalePort();
    const t = setup({ hibernate: false });
    await t.start();
    const reply = await t.call("continue", { ref: `claude:${CID(2)}`, permissions: "full" });
    expect(reply.ok).toBe(true);
    const address = (reply.result as { terminal: string }).terminal;
    const sent = await t.call("send", { ref: `claude:${CID(2)}`, text: "继续" }, "send-1", 20_000);
    expect(sent).toMatchObject({ ok: true });
    expect(hc.terminals.get(address)!.state).toBe("finished");
    expect(hc.terminals.get(address)!.sent).toEqual([]);
    const fresh = hc.last();
    expect(fresh.address).not.toBe(address);
    expect(fresh.sent.map((entry) => entry.text)).toEqual(["继续"]);
    expect(fresh.argv).toContain("--dangerously-skip-permissions");
  });

  it("reports herdr-core's refusal to start a terminal as the terminal component, never as an unknown outcome", async () => {
    const { HcError } = await import("./hc.ts");
    const t = setup();
    await t.start();
    hc.run = async () => {
      throw new HcError("unavailable", "no holder: holder build 1:2:3:4 / login x is not current for core build 1:5:6:7 / login x (draining=false)");
    };
    expect(await t.call("start", { engine: "claude", cwd: workDir })).toMatchObject({ ok: false, error: { code: "hc_unavailable" } });
    hc.run = async () => {
      throw new HcError("spawn_failed", "check the program name and cwd");
    };
    expect(await t.call("start", { engine: "claude", cwd: workDir })).toMatchObject({ ok: false, error: { code: "hc_unavailable" } });
  });
});

describe("media localization and startup prompts", () => {
  it("downloads Core signed images locally for Claude and drops the ticket before sending to the terminal", async () => {
    claudeWritesTranscript();
    const imageId = "12345678-0000-4000-8000-000000000001";
    const foreignId = "12345678-0000-4000-8000-000000000002";
    const pngBytes = new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10]);
    const fetched: string[] = [];
    const fakeFetch = (async (input: string | URL | Request) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      fetched.push(url);
      return new Response(pngBytes, { status: 200, headers: { "content-type": "image/png" } });
    }) as typeof fetch;

    const t = setup({ fetch: fakeFetch, attachDir: path.join(root, "attachments") });
    await t.start();
    const started = await t.call("start", { engine: "claude", cwd: workDir });
    expect(started.ok).toBe(true);
    const { ref, terminal } = started.result as { ref: CliSessionRef; terminal: string };

    const ticket = `1799999999999.${"a".repeat(64)}`;
    const foreignTicket = `1799999999999.${"b".repeat(64)}`;
    const message = [
      `![shot.png](https://core.test/api/cli-agents/images/${imageId}?ticket=${ticket})`,
      `![foreign.png](https://evil.test/api/cli-agents/images/${foreignId}?ticket=${foreignTicket})`,
      "看下为什么",
    ].join("\n\n");
    const sent = await t.call("send", { ref, text: message });
    expect(sent.ok).toBe(true);
    expect(fetched).toEqual([`https://core.test/api/cli-agents/images/${imageId}?ticket=${ticket}`]);

    const delivered = hc.terminals.get(terminal)!.sent.at(-1)!.text;
    expect(delivered).toContain(`![shot.png](/api/cli-agents/images/${imageId})\n本地图片：`);
    expect(delivered).not.toContain("core.test/api/cli-agents/images");
    const match = /\n本地图片：([^\r\n]+)/.exec(delivered);
    expect(match).not.toBeNull();
    const savedPath = match![1]!;
    expect(existsSync(savedPath)).toBe(true);
    expect(new Uint8Array(readFileSync(savedPath))).toEqual(pngBytes);
  });

  it("fails start immediately when the managed terminal exits before the session is discovered", async () => {
    hc.onRun = (terminal) => { hc.exit(terminal.address, 1, "startup crash"); };
    const t = setup({ rowWaitMs: 500 });
    await t.start();
    const started = await t.call("start", { engine: "claude", cwd: workDir });
    expect(started).toMatchObject({ ok: false, error: { code: "stopped" } });
  });

  it.each(["idle", "done", "guarded input"])("surfaces Codex hooks before the first turn and submits the original input only once (%s)", async scenario => {
    let queued = 0;
    const guarded = scenario === "guarded input";
    const t = setup({
      screenPromptMs: 20, screenPromptGraceMs: 0, codexInputReadyMs: 3000, codexReceiptMs: 100,
      cliVersion: async () => guarded ? "codex-cli 0.171.0" : "codex-cli 0.172.0",
      managedCodexQueue: async (_input, check) => {
        // The mocked queue probe must decline the old CLI before touching the terminal.
        if (guarded) return false;
        await check(); queued++; return true;
      },
    });
    await t.start();
    const started = await t.call("start", { engine: "codex", cwd: workDir });
    const { ref, terminal } = started.result as { ref: CliSessionRef; terminal: string };
    const fake = hc.terminals.get(terminal)!;
    fake.status = { state: guarded ? "idle" : scenario, app: "codex" };
    fake.screen = [
      "  Hooks need review", "  5 hooks are new or changed.", "  Hooks can run outside the sandbox after you trust them.", "",
      "› 1. Review hooks", "  2. Trust all and continue", "  3. Continue without trusting (hooks won't run)", "",
      "  enter confirm · esc skip",
    ].join("\n");
    const send = t.call("send", { ref, text: "first message" });
    if (!guarded) expect(await send).toMatchObject({ ok: true, result: { nativeQueued: true } });
    const request = () => t.messages.find((m): m is Extract<DeviceCliMessage, { type: "cli.request" }> => m.type === "cli.request" && m.ref === ref);
    await until(() => !!request());
    const card = request()!;
    expect(card).toMatchObject({ kind: "question", tool: "TerminalPrompt" });
    expect(fake.pressed).toEqual([]);
    expect(fake.sent).toEqual([]);
    hc.onKeys = term => { term.screen = guarded ? "› Ask Codex to do anything\n  ? for shortcuts" : "Working · esc to interrupt"; };
    const question = card.questions![0]!;
    const reply = await t.call("answer", { id: card.id, decision: "allow", answers: { [question.question]: question.options[2]!.label } });
    expect(reply).toMatchObject({ ok: true, result: { outcome: "ok" } });
    expect(fake.pressed).toEqual(["down", "down", "enter"]);
    expect((await send).ok).toBe(true);
    expect(fake.sent.map(message => message.text)).toEqual(guarded ? ["first message"] : []);
    expect(queued).toBe(guarded ? 0 : 1);
  });

  it("surfaces a Claude workspace-trust startup prompt even before discovery finds a transcript", async () => {
    hc.onRun = (terminal) => {
      terminal.screen = [
        "Accessing workspace:",
        "",
        "D:\\projects\\nexbotcode",
        "",
        "Quick safety check: Is this a project you created or one you trust? (Like your own code, a well-known open source project, or work from your team).",
        "",
        "❯ 1. Yes, I trust this folder",
        "  2. No, exit",
        "",
        "Enter to confirm · Esc to cancel",
      ].join("\n");
    };
    const t = setup({ screenPromptMs: 20, screenPromptGraceMs: 0, rowWaitMs: 60 });
    await t.start();
    const started = await t.call("start", { engine: "claude", cwd: workDir });
    expect(started.ok).toBe(true);
    const { ref, terminal } = started.result as { ref: CliSessionRef; terminal: string };
    await until(() => t.messages.some((m) => m.type === "cli.request" && m.ref === ref));
    const card = t.messages.find((m): m is Extract<DeviceCliMessage, { type: "cli.request" }> => m.type === "cli.request" && m.ref === ref)!;
    expect(card.kind).toBe("question");
    expect(card.tool).toBe("TerminalPrompt");
    expect(card.questions?.[0]?.options.map((o) => o.label)).toEqual(["Yes, I trust this folder", "No, exit"]);
    const fake = hc.terminals.get(terminal)!;
    hc.onKeys = (term) => { term.screen = "❯ "; };
    // a choice card is answered with the option the user picked, as the clients send it (keyed by the question)
    const question = card.questions![0]!.question;
    expect(await t.call("answer", { id: card.id, decision: "allow" })).toMatchObject({ ok: false });
    expect(fake.pressed).toEqual([]);
    expect(await t.call("answer", { id: card.id, decision: "allow", answers: { [question]: "Yes, I trust this folder" } })).toMatchObject({ ok: true, result: { outcome: "ok" } });
    expect(fake.pressed).toEqual(["enter"]);
  });

  async function settingSession() {
    const t = setup({ screenPromptMs: 20, screenPromptGraceMs: 0, rowWaitMs: 60 });
    await t.start();
    const started = await t.call("start", { engine: "claude", cwd: workDir });
    const { ref, terminal } = started.result as { ref: CliSessionRef; terminal: string };
    const fake = hc.terminals.get(terminal)!;
    fake.status = { state: "idle" };
    fake.screen = "❯ ";
    return { ...t, fake, ref };
  }

  const slider = "❯ /effort\n Effort\n low medium high xhigh max\n ←/→ to adjust · Enter to use this session only · Esc to cancel";
  const cacheDialog = [
    " Switch model?", " Your next response will be slower and use more tokens",
    " ❯ 1. No, keep current model", "   2. Yes, switch to sonnet", " Enter to confirm · Esc to cancel",
  ].join("\n");

  it("waits for model and session-only effort receipts before sending a single user prompt", async () => {
    const t = await settingSession();
    hc.onSend = (term, { text }) => {
      if (text === "继续") return;
      term.status = { state: "blocked" };
      term.screen = text === "/model sonnet" ? cacheDialog : slider;
    };
    hc.onKeys = (term, keys) => {
      if (keys[0] === "left") {
        term.screen = slider.replace("Enter to use this session only", "s to use this session\n only · Enter to save");
        return;
      }
      term.status = { state: "idle" };
      term.screen = keys[0] === "s" ? "❯ /effort\n ⎿ Set effort level to high (this session only)\n❯ "
        : "❯ /model sonnet\n ⎿ Set model to Sonnet\n❯ ";
    };
    const result = await t.call("send", { ref: t.ref, claudeSettings: { model: "sonnet", effort: "high" }, text: "继续" });
    expect(result).toMatchObject({ ok: true, result: { started: true } });
    expect(t.fake.sent.map(item => item.text)).toEqual(["/model sonnet", "/effort", "继续"]);
    expect(t.fake.pressed).toEqual(["down", "enter", ...Array(6).fill("left"), "right", "right", "s"]);
    expect(t.messages.filter(m => m.type === "cli.request")).toHaveLength(0);
  });

  it("reports the session as running, never as waiting for the user, while Claude's own dialog is open", async () => {
    const t = await settingSession();
    const id = t.ref.slice("claude:".length);
    claudeLive(51, id, "idle");
    await t.bridge.refreshSessions();
    const states = () => t.messages.flatMap(m => m.type === "cli.sessions" ? m.upserts : []).filter(row => row.nativeId === id).map(row => row.state);
    const before = states().length;
    hc.onSend = (term, { text }) => {
      if (text === "继续") { claudeLive(51, id, "busy"); return; }
      claudeLive(51, id, "waiting");
      term.status = { state: "blocked" };
      term.screen = cacheDialog;
    };
    hc.onKeys = term => {
      claudeLive(51, id, "idle");
      term.status = { state: "idle" };
      term.screen = "❯ /model sonnet\n ⎿ Set model to Sonnet\n❯ ";
    };
    expect(await t.call("send", { ref: t.ref, claudeSettings: { model: "sonnet" }, text: "继续" })).toMatchObject({ ok: true });
    claudeLive(51, id, "idle");
    await until(() => states().at(-1) === "idle");
    expect([...new Set(states().slice(before))]).toEqual(["running", "idle"]);
  });

  it("goes on once the screen confirms, while herdr-core still waits for a turn that never starts", async () => {
    const t = await settingSession();
    const guarded = hc.sendGuarded.bind(hc);
    hc.sendGuarded = async (params, options?: { beforeSend?: () => Promise<void>; signal?: AbortSignal }) => {
      const result = await guarded(params, options);
      if (params.text === "继续") return result;
      return new Promise<never>((_, reject) => options!.signal!.addEventListener("abort", () => reject(new HcError("hc_closed", "closed")), { once: true }));
    };
    hc.onSend = (term, { text }) => { if (text !== "继续") term.screen = "❯ /model sonnet\n ⎿ Set model to Sonnet\n❯ "; };
    expect(await t.call("send", { ref: t.ref, claudeSettings: { model: "sonnet" }, text: "继续" })).toMatchObject({ ok: true, result: { started: true } });
    expect(t.fake.sent.map(item => item.text)).toEqual(["/model sonnet", "继续"]);
  });

  // Claude Code 2.1.355 on a wide terminal: the Ultracode switch shares the row with the levels.
  const wideSlider = [
    "  Effort",
    "       Faster                             Smarter",
    "       ────────────────────▲─────────────────────      Ultracode  off",
    "       low     medium     high     xhigh      max      tab to toggle",
    "  ←/→ to adjust · s to use this session only · enter to save · esc to cancel",
  ].join("\n");

  it("picks an effort when the Ultracode switch shares the slider's row", async () => {
    const t = await settingSession();
    hc.onSend = (term, { text }) => { if (text === "/effort") term.screen = wideSlider; };
    hc.onKeys = (term, keys) => {
      if (keys[0] === "s") term.screen = "❯ /effort\n ⎿ Set effort level to xhigh (this session only)\n❯ ";
    };
    expect(await t.call("send", { ref: t.ref, claudeSettings: { effort: "xhigh" }, text: "继续" })).toMatchObject({ ok: true });
    expect(t.fake.pressed).toEqual([...Array(6).fill("left"), "right", "right", "right", "s"]);
    expect(t.fake.sent.map(item => item.text)).toEqual(["/effort", "继续"]);
  });

  it("switches the model after a failed model call", async () => {
    const t = await settingSession();
    t.fake.status = { state: "error" };
    t.fake.screen = "∷ API Error: 502 status code (no body).\n────────\n❯ Send a message to try again\n────────";
    hc.onSend = (term, { text }) => { if (text !== "继续") term.screen = "❯ /model sonnet\n ⎿ Set model to Sonnet\n❯ "; };
    expect(await t.call("send", { ref: t.ref, claudeSettings: { model: "sonnet" }, text: "继续" })).toMatchObject({ ok: true });
    expect(t.fake.sent.map(item => item.text)).toEqual(["/model sonnet", "继续"]);
  });

  it("waits out a footer redraw after a finished turn", async () => {
    const t = await settingSession();
    t.fake.status = { state: "done" };
    const footer = "────────\n❯ \n────────\n ⏵⏵ bypass permissions on (shift+tab to cycle)";
    t.fake.screen = `${footer} · ← for agents`;
    setTimeout(() => { t.fake.screen = footer; }, 60);
    hc.onSend = (term, { text }) => { if (text !== "继续") term.screen = "❯ /model sonnet\n ⎿ Set model to Sonnet\n❯ "; };
    expect(await t.call("send", { ref: t.ref, claudeSettings: { model: "sonnet" }, text: "继续" })).toMatchObject({ ok: true });
  });

  it("says so when the terminal's input box holds unsent text", async () => {
    const t = await settingSession();
    t.fake.screen = "────────\n❯ half a sentence\n────────";
    expect(await t.call("send", { ref: t.ref, claudeSettings: { model: "sonnet" }, text: "继续" }))
      .toMatchObject({ ok: false, error: { code: "read_only", message: CLAUDE_SETTING_DRAFT_HINT } });
    expect(t.fake.sent).toEqual([]);
  });

  it("never approves a tool or sends the message when a tool dialog replaces the cache prompt", async () => {
    const t = await settingSession();
    hc.onSend = term => { term.screen = cacheDialog; term.status = { state: "blocked" }; };
    const guarded = hc.keysGuarded.bind(hc);
    hc.keysGuarded = async (...args) => {
      t.fake.screen = " Bash command\n $ whoami\n Do you want to proceed?\n ❯ 1. Yes\n   2. No";
      return guarded(...args);
    };
    const result = await t.call("send", { ref: t.ref, claudeSettings: { model: "sonnet" }, text: "继续" });
    expect(result).toMatchObject({ ok: false, error: { code: "read_only" } });
    expect(t.fake.pressed).toEqual([]);
    expect(t.fake.sent.map(item => item.text)).toEqual(["/model sonnet"]);
    await until(() => t.messages.some(m => m.type === "cli.request" && m.kind === "permission"));
  });

  it("rejects an old screen receipt and a new refusal rather than delivering under the old model", async () => {
    const t = await settingSession();
    t.fake.screen = "❯ /model sonnet\n ⎿ Set model to Sonnet\n❯ ";
    hc.onSend = term => { term.screen += "/model sonnet\n ⎿ Invalid model\n❯ "; };
    const result = await t.call("send", { ref: t.ref, claudeSettings: { model: "sonnet" }, text: "继续" });
    expect(result).toMatchObject({ ok: false, error: { code: "read_only" } });
    expect(t.fake.sent.map(item => item.text)).toEqual(["/model sonnet"]);
  });

  it("uses the session picker even for an older client's standalone effort switch", async () => {
    claudeWritesTranscript();
    const t = await settingSession();
    hc.onSend = term => { term.screen = slider; };
    hc.onKeys = (term, keys) => {
      if (keys[0] === "enter") term.screen = "❯ /effort\n ⎿ Set effort level to max (this session only)\n❯ ";
    };
    expect(await t.call("send", { ref: t.ref, text: "/effort max" })).toMatchObject({ ok: true, result: { started: false } });
    expect(t.fake.sent.map(item => item.text)).toEqual(["/effort"]);
    expect(t.fake.pressed.at(-1)).toBe("enter");
    expect(t.sessions().find(row => row.terminal === t.fake.address)?.effort).toBe("max");
  });
});

describe("Stage 0 scope isolation and ownership verification (P0-01 / R04)", () => {
  it("stops only terminals with launched provenance in the active scope, skipping scanned/legacy/other-scope terminals", async () => {
    claudeWritesTranscript();
    const t = setup();
    await t.start();
    t.bridge.setScope("https://core.test", "ws-a", { deviceId: "dev-a" });
    t.bridge.link(t.link);

    // 1. Launch an owned Claude terminal in scope A
    const started = await t.call("start", { engine: "claude", cwd: workDir });
    expect(started.ok).toBe(true);
    const ownedAddr = (started.result as { terminal: string }).terminal;
    const ownedTerm = hc.terminals.get(ownedAddr)!;
    expect(ownedTerm.labels["nexbot.scope"]).toBe(t.bridge.getScopeKey());
    expect(ownedTerm.labels["nexbot.launchId"]).toBeTruthy();

    // 2. Inject a legacy/scanned terminal (no scope/launchId, no provenance) and an other-scope terminal (scope B)
    const legacyId = CID(77);
    claudeTranscript(legacyId, "legacy session", 60_000);
    hc.terminals.set("t-legacy", {
      address: "t-legacy",
      name: "legacy",
      state: "live",
      argv: ["/fake/bin/claude"],
      cwd: workDir,
      cols: 120,
      rows: 36,
      pid: 7777,
      labels: { nexbot: "1", "nexbot.engine": "claude", "nexbot.native": legacyId },
      exit_code: null,
      reason: null,
      created_ms: Date.now(),
      finished_ms: null,
      env: {},
      streams: [],
      sent: [],
      interrupts: 0,
      pressed: [],
    });
    hc.terminals.set("t-other-scope", {
      address: "t-other-scope",
      name: "other",
      state: "live",
      argv: ["/fake/bin/claude"],
      cwd: workDir,
      cols: 120,
      rows: 36,
      pid: 8888,
      labels: {
        nexbot: "1",
        "nexbot.engine": "claude",
        "nexbot.native": CID(88),
        "nexbot.scope": "other-account-scope-key",
        "nexbot.launchId": "other-launch",
      },
      exit_code: null,
      reason: null,
      created_ms: Date.now(),
      finished_ms: null,
      env: {},
      streams: [],
      sent: [],
      interrupts: 0,
      pressed: [],
    });

    // stop_session on the scanned/legacy terminal refuses with conflict and NEVER kills pid 7777
    const stopLegacy = await t.call("stop_session", { ref: `claude:${legacyId}`, force: true });
    expect(stopLegacy).toMatchObject({ ok: false, error: { code: "conflict" } });
    expect(hc.killed).not.toContain(7777);
    expect(hc.terminals.get("t-legacy")!.state).toBe("live");

    // stopAllOwned kills ONLY scope A's owned terminal, skips legacy, never touches scope B
    const summary = await t.bridge.stopAllOwned();
    expect(summary.stopped).toContain(ownedAddr);
    expect(summary.skipped.some((entry) => entry.address === "t-legacy" && entry.reason === "unproven_origin")).toBe(true);
    expect(hc.killed).toContain(ownedTerm.pid!);
    expect(hc.killed).not.toContain(7777);
    expect(hc.killed).not.toContain(8888);
    expect(hc.terminals.get("t-legacy")!.state).toBe("live");
    expect(hc.terminals.get("t-other-scope")!.state).toBe("live");
  });

  it("refuses to kill an owned terminal when OS process creation time indicates PID reuse", async () => {
    claudeWritesTranscript();
    let createTime = "Sun Nov 15 09:00:00 2026";
    const t = setup({ readProcessCreateTime: async () => createTime });
    await t.start();
    const started = await t.call("start", { engine: "claude", cwd: workDir });
    expect(started.ok).toBe(true);
    const { ref, terminal } = started.result as { ref: CliSessionRef; terminal: string };
    const pid = hc.terminals.get(terminal)!.pid!;

    // Simulate OS PID reuse after launch
    createTime = "Tue Nov 17 18:45:00 2026";
    const stopRes = await t.call("stop_session", { ref, force: true });
    expect(stopRes).toMatchObject({ ok: false, error: { code: "conflict" } });
    expect(hc.killed).not.toContain(pid);
  });

  it("keeps scanned/legacy terminals read-only and blocks managed writes (P1.06)", async () => {
    const legacyId = CID(79);
    claudeTranscript(legacyId, "legacy read only", 60_000);
    hc.terminals.set("t-ro-legacy", {
      address: "t-ro-legacy",
      name: "legacy",
      state: "live",
      argv: ["/fake/bin/claude"],
      cwd: workDir,
      cols: 120,
      rows: 36,
      pid: 7979,
      labels: { nexbot: "1", "nexbot.engine": "claude", "nexbot.native": legacyId },
      exit_code: null,
      reason: null,
      created_ms: Date.now(),
      finished_ms: null,
      env: {},
      streams: [],
      sent: [],
      interrupts: 0,
      pressed: [],
    });
    const t = setup();
    await t.start();
    // Managed send MUST NOT write to the unproven legacy terminal
    const sent = await t.call("send", { ref: `claude:${legacyId}`, text: "should not deliver" });
    expect(sent.ok).toBe(false);
    expect(hc.terminals.get("t-ro-legacy")!.sent).toEqual([]);
  });

  it("stops an unclaimed Codex provisional ref via stop_session and blocks launches after stopAllOwned (P1.03 / P1.05)", async () => {
    codexRollout(XID(1), "fork source");
    const t = setup();
    await t.start();
    const reply = await t.call("start", { engine: "codex", cwd: workDir, forkFrom: `codex:${XID(1)}` }, "prov-start", 4000);
    expect(reply.ok).toBe(true);
    const { ref, terminal } = reply.result as { ref: CliSessionRef; terminal: string };
    expect(ref).toMatch(/^codex:pending-[0-9a-f]{8}$/);
    const pid = hc.terminals.get(terminal)!.pid!;

    const stopped = await t.call("stop_session", { ref, force: true });
    expect(stopped).toMatchObject({ ok: true, result: { stopped: true } });
    expect(hc.killed).toContain(pid);

    // After stopAllOwned, new launches are refused in that scope
    const summary = await t.bridge.stopAllOwned();
    expect(summary.unverified).toEqual([]);
    const blocked = await t.call("start", { engine: "claude", cwd: workDir });
    expect(blocked).toMatchObject({ ok: false, error: { code: "paused" } });
  });

  it("never backfills missing launch PID/createTime during stopAllOwned cleanup and surfaces unverified on HC list failure (P0.01 / P1.03)", async () => {
    const t = setup({ readProcessCreateTime: async () => "Sun Nov 15 09:00:00 2026" });
    await t.start();
    const scopeKey = t.bridge.getScopeKey();
    const internalStore = (t.bridge as unknown as {
      store: { recordLaunchIntent(i: { launchId: string; scopeKey: string; engine: string; nativeId: string }): void };
    }).store;
    // Simulate a crash right after recordLaunchIntent before herdr-core returned address/pid/createTime
    internalStore.recordLaunchIntent({
      launchId: "crashed-launch-1",
      scopeKey,
      engine: "claude",
      nativeId: CID(91),
    });
    // A live terminal carries the launchId label, but PID could already have been reused
    hc.terminals.set("t-crashed", {
      address: "t-crashed",
      name: "crashed",
      state: "live",
      argv: ["/fake/bin/claude"],
      cwd: workDir,
      cols: 120,
      rows: 36,
      pid: 9191,
      labels: {
        nexbot: "1",
        "nexbot.engine": "claude",
        "nexbot.native": CID(91),
        "nexbot.scope": scopeKey,
        "nexbot.launchId": "crashed-launch-1",
      },
      exit_code: null,
      reason: null,
      created_ms: Date.now(),
      finished_ms: null,
      env: {},
      streams: [],
      sent: [],
      interrupts: 0,
      pressed: [],
    });

    const summary = await t.bridge.stopAllOwned();
    expect(summary.unverified.some((u) => u.launchId === "crashed-launch-1" && u.address === "t-crashed")).toBe(true);
    expect(hc.killed).not.toContain(9191);
    expect(hc.terminals.get("t-crashed")!.state).toBe("live");
  });

  it("never generates screen prompts for scanned/legacy terminals (P1.06)", async () => {
    const legacyId = CID(92);
    claudeTranscript(legacyId, "legacy screen prompt", 60_000);
    hc.terminals.set("t-legacy-screen", {
      address: "t-legacy-screen",
      name: "legacy",
      state: "live",
      argv: ["/fake/bin/claude"],
      cwd: workDir,
      cols: 120,
      rows: 36,
      pid: 9292,
      labels: { nexbot: "1", "nexbot.engine": "claude", "nexbot.native": legacyId },
      exit_code: null,
      reason: null,
      created_ms: Date.now(),
      finished_ms: null,
      env: {},
      streams: [],
      sent: [],
      interrupts: 0,
      pressed: [],
    });
    const t = setup();
    await t.start();
    const screenTerms = (t.bridge as unknown as { screenTerminals(): Array<{ address: string }> }).screenTerminals();
    expect(screenTerms.some((term) => term.address === "t-legacy-screen")).toBe(false);
  });

  it("aborts old scope stopAllOwned when setScope switches to B during launch drain, never touching B's HC or terminals (P1.03 / R4.03)", async () => {
    const hcA = new FakeHc();
    const hcB = new FakeHc();
    const killedPids: number[] = [];
    let releaseALaunch!: () => void;
    const aLaunchGate = new Promise<void>((resolve) => { releaseALaunch = resolve; });
    let aRunStarted!: () => void;
    const aRunEntered = new Promise<void>((resolve) => { aRunStarted = resolve; });
    const origRunA = hcA.run.bind(hcA);
    hcA.run = async (params) => {
      aRunStarted();
      await aLaunchGate;
      const term = await origRunA(params);
      const fake = hcA.terminals.get(term.address);
      if (fake) fake.pid = 20_001;
      return { ...term, pid: 20_001 };
    };
    const origRunB = hcB.run.bind(hcB);
    hcB.run = async (params) => {
      const term = await origRunB(params);
      const fake = hcB.terminals.get(term.address);
      if (fake) fake.pid = 30_001;
      return { ...term, pid: 30_001 };
    };
    hcB.onRun = (terminal) => {
      const id = terminal.labels["nexbot.native"];
      if (id && id !== "pending") claudeTranscript(id, "scope b session", 0);
    };
    let selectedHc = hcA;
    const t = setup({
      hc: () => selectedHc,
      endProcess: async (pid) => {
        killedPids.push(pid);
        return hcA.killPid(pid) || hcB.killPid(pid);
      },
    });
    await t.bridge.prepare();
    t.bridge.setScope("https://core.test", "ws-a", { deviceId: "dev-a" });
    t.bridge.link(t.link);
    await until(() => t.messages.some((m) => m.type === "cli.sessions"));

    // Start a launch in scope A that blocks inside hcA.run()
    t.bridge.handle({ type: "cli.op", opId: "start-a", op: "start", args: { engine: "claude", cwd: workDir }, deadlineMs: 10_000 });
    await aRunEntered;
    const aLaunchPromise = t.bridge["inflight"].get(t.bridge["scopedOpId"]("start-a"));

    // Trigger stopAllOwned() for scope A while A's launch is still in-flight
    const stopAPromise = t.bridge.stopAllOwned();
    await Promise.resolve();

    // Switch scope to B and start B's own verified terminal on hcB while A's stopAllOwned is waiting!
    selectedHc = hcB;
    t.bridge.setScope("https://core.test", "ws-b", { deviceId: "dev-b" });
    t.bridge.link(t.link);
    const bStarted = await t.call("start", { engine: "claude", cwd: workDir }, "start-b", 10_000);
    expect(bStarted.ok).toBe(true);
    const bAddr = (bStarted.result as { terminal: string }).terminal;
    expect(hcB.terminals.get(bAddr)?.state).toBe("live");
    expect(hcB.terminals.get(bAddr)?.pid).toBe(30_001);

    // Release A's hanging launch and await A's stopAllOwned result
    releaseALaunch();
    expect(await aLaunchPromise).toMatchObject({ ok: false, error: { code: "paused" } });
    const stopAResult = await stopAPromise;
    t.bridge.handle({ type: "cli.resync", reconcileOps: ["start-a"] });
    expect(t.messages.filter((m) => m.type === "cli.reply")).toEqual([bStarted]);

    // Explicit endProcess spy MUST record zero kills, and B's terminal MUST remain untouched and live!
    expect(killedPids).toEqual([]);
    expect(hcA.killed).toEqual([]);
    expect(hcB.killed).toEqual([]);
    expect(hcB.closed).toBe(false);
    expect(hcB.terminals.get(bAddr)?.state).toBe("live");
    expect(stopAResult.stopped).not.toContain(bAddr);
    expect(stopAResult.unverified.length).toBeGreaterThan(0);
  });

  it("aborts stopAllOwned without sending signals if setScope switches during ownership createTime read (P1.03)", async () => {
    const hcA = new FakeHc();
    const hcB = new FakeHc();
    const killedPids: number[] = [];
    let createTimeCount = 0;
    let enteredVerifyRead!: () => void;
    const verifyReadEntered = new Promise<void>((resolve) => { enteredVerifyRead = resolve; });
    let releaseVerifyRead!: () => void;
    const verifyReadGate = new Promise<void>((resolve) => { releaseVerifyRead = resolve; });
    hcA.onRun = (terminal) => {
      const id = terminal.labels["nexbot.native"];
      if (id && id !== "pending") claudeTranscript(id, "scope a verify race", 0);
    };
    let selectedHc = hcA;
    const t = setup({
      hc: () => selectedHc,
      endProcess: async (pid) => {
        killedPids.push(pid);
        return hcA.killPid(pid) || hcB.killPid(pid);
      },
      readProcessCreateTime: async () => {
        createTimeCount += 1;
        if (createTimeCount >= 2) {
          enteredVerifyRead();
          await verifyReadGate;
        }
        return LSTART;
      },
    });
    await t.bridge.prepare();
    t.bridge.setScope("https://core.test", "ws-a", { deviceId: "dev-a" });
    t.bridge.link(t.link);
    await until(() => t.messages.some((m) => m.type === "cli.sessions"));

    const aStarted = await t.call("start", { engine: "claude", cwd: workDir }, "start-a", 10_000);
    expect(aStarted.ok).toBe(true);
    const stopPromise = t.bridge.stopAllOwned();
    await verifyReadEntered;

    // Switch scope to B while A's ownership verification is still awaiting OS process createTime
    selectedHc = hcB;
    t.bridge.setScope("https://core.test", "ws-b", { deviceId: "dev-b" });
    releaseVerifyRead();
    const stopResult = await stopPromise;

    expect(killedPids).toEqual([]);
    expect(stopResult.stopped).toEqual([]);
    expect(stopResult.unverified.length).toBeGreaterThan(0);
  });

  it("never drops B's HC or retries A's run on B when setScope switches during stale-core replacement (R4.01)", async () => {
    const hcA = new FakeHc();
    const hcB = new FakeHc();
    hcA.run = async () => {
      throw new HcError("unavailable", "holder binary is not current for core build");
    };
    let enteredStopIdle!: () => void;
    const stopIdleEntered = new Promise<void>((resolve) => { enteredStopIdle = resolve; });
    let releaseStopIdle!: (outcome: "stopped") => void;
    const stopIdleGate = new Promise<"stopped">((resolve) => { releaseStopIdle = resolve; });
    const stoppedSockets: string[] = [];

    let selectedHc = hcA;
    const t = setup({
      hc: () => selectedHc,
      stopIdleHc: async (socket) => {
        stoppedSockets.push(socket);
        enteredStopIdle();
        return stopIdleGate;
      },
    });
    await t.bridge.prepare();
    t.bridge.setScope("https://core.test", "ws-a", { deviceId: "dev-a" });
    t.bridge.link(t.link);
    await until(() => t.messages.some((m) => m.type === "cli.sessions"));

    // Start in scope A -> hits STALE_CORE_BUILD -> enters replaceStaleCore -> awaits stopIdleHc
    const opId = "start-stale-a";
    t.bridge.handle({ type: "cli.op", op: "start", args: { engine: "claude", cwd: workDir }, opId, deadlineMs: 10_000 });
    await stopIdleEntered;
    // setScope disconnects A's link. Observe the in-flight operation itself.
    const startAPromise = t.bridge["inflight"].get(t.bridge["scopedOpId"](opId));

    // Switch scope to B and initialize B's HC while A is waiting for stale HC stop
    selectedHc = hcB;
    t.bridge.setScope("https://core.test", "ws-b", { deviceId: "dev-b" });
    await (t.bridge as unknown as { requireHc(): Promise<unknown> }).requireHc();
    expect(hcB.closed).toBe(false);
    expect(hcB.runs).toEqual([]);

    // Now stale HC stop completes for A's old socket
    releaseStopIdle("stopped");
    expect(await startAPromise).toMatchObject({ ok: false, error: { code: "paused" } });
    expect(stoppedSockets).toHaveLength(1);
    // B's HC MUST NOT be closed and MUST NOT receive A's run params!
    expect(hcB.closed).toBe(false);
    expect(hcB.runs).toEqual([]);

    // A settled offline. Neither the initial flush nor explicit reconciliation may send its reply to B.
    const replies = () => t.messages.filter((m) => m.type === "cli.reply" && m.opId === opId);
    t.bridge.link(t.link);
    expect(replies()).toEqual([]);
    t.bridge.handle({ type: "cli.resync", reconcileOps: [opId] });
    expect(replies()).toEqual([]);
    selectedHc = hcA;
    t.bridge.setScope("https://core.test", "ws-a", { deviceId: "dev-a" });
    t.bridge.link(t.link);
    t.bridge.handle({ type: "cli.resync", reconcileOps: [opId] });
    expect(replies()).toMatchObject([{ ok: false, error: { code: "paused" } }]);
  });

  it("isolates duplicate in-flight replies and reused opIds when B links before A settles", async () => {
    const hcB = new FakeHc();
    let selected = hc;
    const t = setup({ hc: () => selected });
    await t.start();
    let rejectRun!: (error: HcError) => void;
    hc.run = () => new Promise((_, reject) => { rejectRun = reject; });
    const opId = "shared-op";
    const start = { type: "cli.op", opId, op: "start", args: { engine: "claude", cwd: workDir }, deadlineMs: 10_000 };
    t.bridge.handle(start);
    await until(() => !!rejectRun);
    t.bridge.handle(start);
    selected = hcB;
    t.bridge.setScope("https://core.test", "ws-b");
    t.bridge.link(t.link);
    const other = t.call("continue", { ref: `claude:${CID(77)}` }, opId);
    rejectRun(new HcError("spawn_failed", "scope A"));
    await other;
    await until(() => t.bridge["inflight"].size === 0);
    expect(t.messages.filter((m) => m.type === "cli.reply" && m.opId === opId))
      .toMatchObject([{ ok: false, error: { code: "not_found" } }]);
  });

  it.each([false, true])("settles a timed-out start only for its original scope (switch=%s)", async (switchScope) => {
    const t = setup();
    await t.start();
    let rejectRun!: (error: HcError) => void;
    hc.run = () => new Promise((_, reject) => { rejectRun = reject; });
    const opId = "late-start";
    const replies = () => t.messages.filter((m) => m.type === "cli.reply" && m.opId === opId);
    t.bridge.handle({ type: "cli.op", opId, op: "start", args: { engine: "claude", cwd: workDir }, deadlineMs: 1000 });
    await until(() => !!rejectRun);
    t.bridge.unlink();
    await until(() => t.bridge["lateInflight"].size === 1 && !t.bridge["inflight"].size);
    t.bridge.setScope("https://core.test", switchScope ? "ws-b" : "ws-1");
    t.bridge.link(t.link);
    expect(replies()).toEqual([]);
    if (!switchScope) t.bridge.unlink();
    rejectRun(new HcError("spawn_failed", "late start"));
    await until(() => t.bridge["lateInflight"].size === 0);
    if (switchScope) {
      expect(replies()).toEqual([]);
      t.bridge.setScope("https://core.test", "ws-1");
      t.bridge.link(t.link);
      t.bridge.handle({ type: "cli.resync", reconcileOps: [opId] });
    } else {
      t.bridge.link(t.link);
    }
    expect(replies()).toMatchObject([{ ok: false, error: { code: "hc_unavailable" } }]);
  });

  it("refuses cross-instance idle sweep/replacement while another bridge holds the cross-process endpoint lock during launch (P1.04)", async () => {
    const hc1 = new FakeHc();
    const hc2 = new FakeHc();
    let enteredRun!: () => void;
    const runEntered = new Promise<void>((resolve) => { enteredRun = resolve; });
    let releaseRun!: () => void;
    const runGate = new Promise<void>((resolve) => { releaseRun = resolve; });
    const origRun1 = hc1.run.bind(hc1);
    hc1.run = async (params) => {
      enteredRun();
      await runGate;
      return origRun1(params);
    };
    hc1.onRun = (terminal) => {
      const id = terminal.labels["nexbot.native"];
      if (id && id !== "pending") claudeTranscript(id, "cross lock test", 0);
    };

    const stopCalls: string[] = [];
    const t1 = setup({ hc: hc1 });
    await t1.bridge.prepare();
    t1.bridge.setScope("https://core.test", "ws-shared", { deviceId: "dev-shared" });
    t1.bridge.link(t1.link);
    await until(() => t1.messages.some((m) => m.type === "cli.sessions"));

    const t2 = setup({
      hc: hc2,
      stopIdleHc: async (socket) => {
        stopCalls.push(socket);
        return "stopped";
      },
    });
    await t2.bridge.prepare();
    t2.bridge.setScope("https://core.test", "ws-shared", { deviceId: "dev-shared" });

    // t1 enters launch and holds the cross-process lock on the shared scope's socket
    const launchPromise = t1.call("start", { engine: "claude", cwd: workDir }, "start-lock", 10_000);
    await runEntered;

    // While t1 holds the cross-process lock, t2 cannot acquire the same endpoint lock via getHc() or replaceStaleCore
    const t2GetHcWhileLocked = (t2.bridge as unknown as { getHc(): unknown }).getHc();
    expect(t2GetHcWhileLocked).toBeNull();
    expect(stopCalls).toEqual([]);

    releaseRun();
    const launchReply = await launchPromise;
    expect(launchReply.ok).toBe(true);

    // Once t1 finishes launch and releases the cross-process lock, t2 can register/getHc cleanly
    expect((t2.bridge as unknown as { getHc(): unknown }).getHc()).toBe(hc2);
  });

  it("keeps vanished terminal unverified and open in provenance for both stopAllOwned and single-session stop_session (P1.01)", async () => {
    claudeWritesTranscript();
    let treeExited: "exited" | "alive_or_unverified" = "alive_or_unverified";
    const t = setup({
      readProcessCreateTime: async () => "Sun Nov 15 09:00:00 2026",
      verifyProcessTreeExited: async () => treeExited,
    });
    await t.start();
    const started = await t.call("start", { engine: "claude", cwd: workDir });
    expect(started.ok).toBe(true);
    const { ref, terminal } = started.result as { ref: CliSessionRef; terminal: string };
    const pid = hc.terminals.get(terminal)!.pid!;

    // Root terminal disappears in HC while a descendant/process-group member is still alive
    hc.terminals.get(terminal)!.state = "finished";

    // Single-session stop_session MUST NOT report stopped:true while descendants are unverified (R5.03)!
    const singleStop = await t.call("stop_session", { ref, force: true });
    expect(singleStop).toMatchObject({ ok: false, error: { code: "unknown" } });
    expect(hc.killed).not.toContain(pid);

    // stopAllOwned also reports it unverified without killing the reused/gone root PID
    const summary = await t.bridge.stopAllOwned();
    expect(summary.alreadyExited).not.toContain(terminal);
    expect(summary.unverified.some((u) => u.address === terminal)).toBe(true);
    expect(hc.killed).not.toContain(pid);

    // Once read-only check confirms descendants exited, both stop_session and cleanup succeed cleanly
    treeExited = "exited";
    const singleAfter = await t.call("stop_session", { ref, force: true });
    expect(singleAfter.ok).toBe(true);
    expect(singleAfter.result).toEqual({ stopped: true });
  });

  it("reports superseded open launch L1 as unverified in stopAllOwned even after L2 reuses the same address (P1.01)", async () => {
    claudeWritesTranscript();
    const alivePids = new Set<number>();
    const t = setup({
      readProcessCreateTime: async (pid) => `create-time-${pid}`,
      verifyProcessTreeExited: async (pid) => (alivePids.has(pid) ? "alive_or_unverified" : "exited"),
    });
    await t.start();

    // Launch L1 at t-1; then root disappears in HC while L1's descendants remain alive
    const s1 = await t.call("start", { engine: "claude", cwd: workDir });
    expect(s1.ok).toBe(true);
    const { terminal: addr1 } = s1.result as { ref: CliSessionRef; terminal: string };
    const pid1 = hc.terminals.get(addr1)!.pid!;
    alivePids.add(pid1);
    hc.terminals.get(addr1)!.state = "finished";

    // Simulate L2 reusing the exact same address `addr1` with a new PID
    const origRun = hc.run.bind(hc);
    hc.run = async (params) => {
      const created = await origRun(params);
      const fake = hc.terminals.get(created.address)!;
      hc.terminals.delete(created.address);
      fake.address = addr1;
      fake.pid = pid1 + 500;
      hc.terminals.set(addr1, fake);
      return { ...created, address: addr1, pid: fake.pid };
    };
    const s2 = await t.call("start", { engine: "claude", cwd: workDir });
    expect(s2.ok).toBe(true);
    expect((s2.result as { terminal: string }).terminal).toBe(addr1);
    const pid2 = hc.terminals.get(addr1)!.pid!;
    expect(pid2).not.toBe(pid1);

    // stopAllOwned stops L2 AND MUST still verify & report L1 as unverified (never shadowed by L2!)
    const summary = await t.bridge.stopAllOwned();
    expect(summary.stopped).toContain(addr1);
    expect(hc.killed).toContain(pid2);
    expect(hc.killed).not.toContain(pid1);
    expect(summary.unverified.some((u) => u.address === addr1)).toBe(true);
  });

  it("never batch-closes open launch_provenance rows when a scanned row without launchId vanishes at the same address (P1.01 / R7.04)", async () => {
    claudeWritesTranscript();
    const alivePids = new Set<number>();
    const t = setup({
      readProcessCreateTime: async (pid) => `create-time-${pid}`,
      verifyProcessTreeExited: async (pid) => (alivePids.has(pid) ? "alive_or_unverified" : "exited"),
    });
    await t.start();
    const store = (t.bridge as unknown as {
      store: { provenanceByLaunchId(id: string): { launchId: string; endedAt: number | null } | null };
    }).store;

    // Launch L1 at addr1 (descendants stay alive -> L1 remains open in DB)
    const s1 = await t.call("start", { engine: "claude", cwd: workDir });
    expect(s1.ok).toBe(true);
    const { terminal: addr1 } = s1.result as { ref: CliSessionRef; terminal: string };
    const pid1 = hc.terminals.get(addr1)!.pid!;
    const l1LaunchId = hc.terminals.get(addr1)!.labels["nexbot.launchId"]!;
    expect(l1LaunchId).toBeTruthy();
    alivePids.add(pid1);
    hc.terminals.get(addr1)!.state = "finished";

    // Launch L2 at the same addr1; keep pid2 alive during scanned-row refresh so BOTH L1 & L2 are confirmed open beforehand (R7.04)
    const origRun = hc.run.bind(hc);
    hc.run = async (params) => {
      const created = await origRun(params);
      const fake = hc.terminals.get(created.address)!;
      hc.terminals.delete(created.address);
      fake.address = addr1;
      fake.pid = pid1 + 600;
      hc.terminals.set(addr1, fake);
      return { ...created, address: addr1, pid: fake.pid };
    };
    const s2 = await t.call("start", { engine: "claude", cwd: workDir });
    expect(s2.ok).toBe(true);
    const pid2 = hc.terminals.get(addr1)!.pid!;
    const l2LaunchId = hc.terminals.get(addr1)!.labels["nexbot.launchId"]!;
    expect(l2LaunchId).toBeTruthy();
    expect(l2LaunchId).not.toBe(l1LaunchId);
    alivePids.add(pid2);
    hc.terminals.get(addr1)!.state = "finished";

    // Now a scanned/legacy terminal (NO launchId label) occupies addr1 and gets cached by refreshTerminals
    const scannedId = CID(91);
    claudeTranscript(scannedId, "scanned takeover", 0);
    hc.terminals.set(addr1, {
      address: addr1,
      name: "scanned-reuse",
      state: "live",
      argv: ["/fake/bin/claude"],
      cwd: workDir,
      cols: 120,
      rows: 36,
      pid: pid1 + 900,
      labels: { nexbot: "1", "nexbot.engine": "claude", "nexbot.native": scannedId },
      exit_code: null,
      reason: null,
      created_ms: Date.now(),
      finished_ms: null,
      env: {},
      streams: [],
      sent: [],
      interrupts: 0,
      pressed: [],
    });
    await (t.bridge as unknown as { refreshTerminals(): Promise<void> }).refreshTerminals();
    // Lock precondition: BOTH L1 and L2 are STILL open in DB before the scanned row vanishes!
    expect(store.provenanceByLaunchId(l1LaunchId)?.endedAt).toBeNull();
    expect(store.provenanceByLaunchId(l2LaunchId)?.endedAt).toBeNull();

    // Now L2's tree exits cleanly while L1's descendants remain alive, and the scanned row vanishes
    alivePids.delete(pid2);
    hc.terminals.get(addr1)!.state = "finished";

    // First stopAllOwned: scanned row disappears -> L2 closes cleanly, L1 stays OPEN in DB and is reported by exact launchId!
    const first = await t.bridge.stopAllOwned();
    expect(first.unverified.some((u) => u.launchId === l1LaunchId && u.address === addr1)).toBe(true);
    expect(store.provenanceByLaunchId(l1LaunchId)?.endedAt).toBeNull();
    expect(store.provenanceByLaunchId(l2LaunchId)?.endedAt).not.toBeNull();

    // Second stopAllOwned: L1 MUST STILL be open in DB and reported as unverified by exact launchId!
    const second = await t.bridge.stopAllOwned();
    expect(second.unverified.some((u) => u.launchId === l1LaunchId && u.address === addr1)).toBe(true);
    expect(store.provenanceByLaunchId(l1LaunchId)?.endedAt).toBeNull();
    expect(hc.killed).not.toContain(pid1);
  });

  it("refuses single-session stop_session when a scanned row appears in list() then vanishes in get() while L1 descendants live (R7.01)", async () => {
    claudeWritesTranscript();
    const alivePids = new Set<number>();
    const t = setup({
      readProcessCreateTime: async (pid) => `create-time-${pid}`,
      verifyProcessTreeExited: async (pid) => (alivePids.has(pid) ? "alive_or_unverified" : "exited"),
    });
    await t.start();
    const store = (t.bridge as unknown as {
      store: { provenanceByLaunchId(id: string): { launchId: string; endedAt: number | null } | null };
    }).store;

    const s1 = await t.call("start", { engine: "claude", cwd: workDir });
    expect(s1.ok).toBe(true);
    const { ref, terminal: addr1 } = s1.result as { ref: CliSessionRef; terminal: string };
    const nativeId = ref.slice("claude:".length);
    const pid1 = hc.terminals.get(addr1)!.pid!;
    const l1LaunchId = hc.terminals.get(addr1)!.labels["nexbot.launchId"]!;
    alivePids.add(pid1);

    // Replace live terminal with a scanned row (NO launchId) carrying the same session ref;
    // list() returns it live, then the subsequent get() inside stop_session reports not_found!
    hc.terminals.set(addr1, {
      address: addr1,
      name: "scanned-same-ref",
      state: "live",
      argv: ["/fake/bin/claude"],
      cwd: workDir,
      cols: 120,
      rows: 36,
      pid: pid1 + 333,
      labels: { nexbot: "1", "nexbot.engine": "claude", "nexbot.native": nativeId },
      exit_code: null,
      reason: null,
      created_ms: Date.now(),
      finished_ms: null,
      env: {},
      streams: [],
      sent: [],
      interrupts: 0,
      pressed: [],
    });
    const origGet = hc.get.bind(hc);
    let vanishNextGet = true;
    hc.get = async (address) => {
      if (vanishNextGet && address === addr1) {
        vanishNextGet = false;
        hc.terminals.get(addr1)!.state = "finished";
        throw new HcError("not_found", "gone");
      }
      return origGet(address);
    };

    const reply = await t.call("stop_session", { ref, force: true });
    expect(reply).toMatchObject({ ok: false, error: { code: "unknown" } });
    expect(hc.killed).not.toContain(pid1);
    expect(store.provenanceByLaunchId(l1LaunchId)?.endedAt).toBeNull();
  });

  it("never lets a read-only observe stream's late exit delete a verified launch reusing the same address (P1.02)", async () => {
    claudeWritesTranscript();
    const legacyId = CID(88);
    claudeTranscript(legacyId, "scanned legacy", 0);
    hc.terminals.set("t-shared", {
      address: "t-shared",
      name: "legacy",
      state: "live",
      argv: ["/fake/bin/claude"],
      cwd: workDir,
      cols: 120,
      rows: 36,
      pid: 9888,
      labels: { nexbot: "1", "nexbot.engine": "claude", "nexbot.native": legacyId },
      exit_code: null,
      reason: null,
      created_ms: Date.now(),
      finished_ms: null,
      env: {},
      streams: [],
      sent: [],
      interrupts: 0,
      pressed: [],
    });
    const t = setup();
    await t.start();
    await (t.bridge as unknown as { refreshTerminals(): Promise<void> }).refreshTerminals();
    // Open an observe-only stream on the scanned terminal (no launchId)
    t.bridge.handle({ type: "cli.term.open", sid: 77, ref: `claude:${legacyId}` as CliSessionRef, cols: 100, rows: 30, observe: true });
    await until(() => (hc.terminals.get("t-shared")?.streams.length ?? 0) === 1);
    const scannedStream = hc.terminals.get("t-shared")!.streams[0]!;

    // Now a brand-new verified launch reuses "t-shared"
    const origRun = hc.run.bind(hc);
    hc.run = async (params) => {
      const created = await origRun(params);
      const fake = hc.terminals.get(created.address)!;
      hc.terminals.delete(created.address);
      fake.address = "t-shared";
      hc.terminals.set("t-shared", fake);
      return { ...created, address: "t-shared" };
    };
    const started = await t.call("start", { engine: "claude", cwd: workDir });
    expect(started.ok).toBe(true);
    const newRef = (started.result as { ref: CliSessionRef }).ref;

    // Late exit from the old observe-only scanned stream MUST NOT delete the verified launch mapping!
    scannedStream.finish("exited", 0);
    const addressFor = (t.bridge as unknown as { addressFor(r: string): string | null }).addressFor(newRef);
    expect(addressFor).toBe("t-shared");
  });

  it("refuses writable stream when same-HC address is reused by another launch during attach, sending zero input to L2 (P1.02)", async () => {
    claudeWritesTranscript();
    const t = setup();
    await t.start();

    const s1 = await t.call("start", { engine: "claude", cwd: workDir });
    expect(s1.ok).toBe(true);
    const { ref: ref1, terminal: addr } = s1.result as { ref: CliSessionRef; terminal: string };
    const l1Term = hc.terminals.get(addr)!;

    // Intercept hc.attach(): while L1's writable open is pending, replace `addr` with a different launch L2 on the SAME HC!
    const origAttach = hc.attach.bind(hc);
    let releaseAttach!: () => void;
    const attachGate = new Promise<void>((resolve) => { releaseAttach = resolve; });
    let attachEntered!: () => void;
    const attachEnteredPromise = new Promise<void>((resolve) => { attachEntered = resolve; });
    hc.attach = async (params) => {
      attachEntered();
      await attachGate;
      return origAttach(params);
    };

    t.messages.length = 0;
    t.bridge.handle({ type: "cli.term.open", sid: 88, ref: ref1, cols: 100, rows: 30, observe: false });
    await attachEnteredPromise;

    // Same HC, same generation: `addr` is now occupied by a DIFFERENT terminal L2 (different launchId & PID)!
    const l2Term: FakeTerminal = {
      ...l1Term,
      pid: (l1Term.pid ?? 1000) + 777,
      labels: { ...l1Term.labels, "nexbot.launchId": "different-launch-L2" },
      streams: [],
    };
    hc.terminals.set(addr, l2Term);
    releaseAttach();

    await until(() => t.messages.some((m) => m.type === "cli.term.error" && m.sid === 88));
    // MUST NEVER emit cli.term.opened; L2's attached stream MUST be closed; TERM_INPUT delivers ZERO bytes to L2!
    expect(t.messages.some((m) => m.type === "cli.term.opened" && m.sid === 88)).toBe(false);
    expect(l2Term.streams[0]?.closed).toBe(true);
    t.bridge.binary(encodeTermFrame(TERM_INPUT, 88, Buffer.from("rm -rf /\n")));
    expect(l2Term.streams[0]?.text() ?? "").toBe("");
  });

  it("never reports cli.term.opened or leaks sid if stream disconnects during async ownership verification (R7.03)", async () => {
    claudeWritesTranscript();
    let createReads = 0;
    let enteredVerifyRead!: () => void;
    const verifyReadEntered = new Promise<void>((resolve) => { enteredVerifyRead = resolve; });
    let releaseVerifyRead!: () => void;
    const verifyReadGate = new Promise<void>((resolve) => { releaseVerifyRead = resolve; });
    const t = setup({
      readProcessCreateTime: async () => {
        createReads += 1;
        if (createReads === 2) {
          enteredVerifyRead();
          await verifyReadGate;
        }
        return LSTART;
      },
    });
    await t.start();

    const s1 = await t.call("start", { engine: "claude", cwd: workDir });
    expect(s1.ok).toBe(true);
    const { ref, terminal: addr } = s1.result as { ref: CliSessionRef; terminal: string };

    // Open writable stream sid=99: pauses inside verifyTerminalOwnership's readProcessCreateTime
    t.messages.length = 0;
    t.bridge.handle({ type: "cli.term.open", sid: 99, ref, cols: 100, rows: 30, observe: false });
    await verifyReadEntered;

    // While process stays live, HC disconnects the stream before verification completes!
    const attachedStream = hc.terminals.get(addr)!.streams.at(-1)!;
    attachedStream.finish("disconnected", null);
    releaseVerifyRead();

    await until(() => t.messages.some((m) => m.type === "cli.term.error" && m.sid === 99));
    // MUST NOT emit cli.term.opened, MUST NOT leak sid=99, and reopening sid=99 succeeds cleanly!
    expect(t.messages.some((m) => m.type === "cli.term.opened" && m.sid === 99)).toBe(false);
    expect(t.messages.find((m) => m.type === "cli.term.error" && m.sid === 99)).toMatchObject({ code: "hc_unavailable" });
    const streams = (t.bridge as unknown as { streams: { has(sid: number): boolean } }).streams;
    expect(streams.has(99)).toBe(false);

    t.messages.length = 0;
    t.bridge.handle({ type: "cli.term.open", sid: 99, ref, cols: 100, rows: 30, observe: false });
    await until(() => t.messages.some((m) => m.type === "cli.term.opened" && m.sid === 99));
    expect(streams.has(99)).toBe(true);
  });

  it("recovers cross-process endpoint lock after dead holder/reclaimer exit and retries deferred release on SQLite failure (P1.04 / R6.01 / R7.02)", async () => {
    const t1 = setup({ hc: new FakeHc() });
    const t2 = setup({ hc: new FakeHc() });
    t1.bridge.setScope("https://core.test", "ws-reclaim", { deviceId: "dev-reclaim" });
    t2.bridge.setScope("https://core.test", "ws-reclaim", { deviceId: "dev-reclaim" });

    const socket = (t1.bridge as unknown as { scopeFor(): { socket: string } }).scopeFor().socket;
    const store1 = (t1.bridge as unknown as {
      store: {
        tryAcquireEndpointLock(s: string, pid: number, token: string, alive: (p: number) => boolean): boolean;
        releaseEndpointLock(s: string, pid: number, token: string): boolean;
      };
    }).store;

    // 1. Live holder owns the lock: another instance CANNOT take over!
    expect(store1.tryAcquireEndpointLock(socket, process.pid, "live-holder-token", () => true)).toBe(true);
    const blockedWhileLive = (t2.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(socket);
    expect(blockedWhileLive).toBeNull();

    // 2. Simulate crashed/exited holder (dead PID 999_999_999): next instance (`t1`) immediately takes over atomically,
    //    and a racing second instance (`t2`) gets `null` without breaking `t1`'s lock!
    const deadSocket = `${socket}-dead-reclaim`;
    expect(store1.tryAcquireEndpointLock(deadSocket, 999_999_999, "crashed-holder-token", () => false)).toBe(true);
    const tryAcquire1 = (t1.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(deadSocket);
    const tryAcquire2 = (t2.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(deadSocket);
    expect(Boolean(tryAcquire1)).toBe(true);
    expect(tryAcquire2).toBeNull();

    // 3. Simulate a transient SQLite failure on the FIRST release of `t1` (R7.02):
    //    - `t1` retains the pending release token (never treating it as an active re-entrant lock);
    //    - another instance `t2` STILL cannot take over while the row belongs to `process.pid`;
    //    - `t1`'s next acquire retries releasing the old token and succeeds with a new token;
    //    - an old token release NEVER deletes the new lock!
    const origRelease = store1.releaseEndpointLock.bind(store1);
    let failOnce = true;
    let firstFailedToken = "";
    store1.releaseEndpointLock = (s, pid, token) => {
      if (failOnce) {
        failOnce = false;
        firstFailedToken = token;
        return false;
      }
      return origRelease(s, pid, token);
    };
    tryAcquire1?.();
    expect(firstFailedToken).toBeTruthy();
    // Different instance `t2` still blocked while pending release hasn't cleared
    expect((t2.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(deadSocket)).toBeNull();
    // Same instance `t1` recovers on next acquire by retrying the deferred release token
    const recovered1 = (t1.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(deadSocket);
    expect(Boolean(recovered1)).toBe(true);
    // Replaying the old token MUST NOT delete `recovered1`'s new lock
    expect(origRelease(deadSocket, process.pid, firstFailedToken)).toBe(true);
    expect((t2.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(deadSocket)).toBeNull();
    // Clean release lets `t2` acquire
    recovered1?.();
    const tryAcquire2AfterRelease = (t2.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(deadSocket);
    expect(Boolean(tryAcquire2AfterRelease)).toBe(true);
    tryAcquire2AfterRelease?.();

    // 4. Full rebuild recovery when BOTH initial release AND detach() final retry fail (R7.02):
    //    old bridge `tOld` is destroyed while SQLite DELETE fails -> rebuilt bridge `tRebuilt` (same PID, same dataDir)
    //    recovers once SQLite is writable again, while a live sibling `tSibling` remains blocked and old token cannot delete new lock!
    const rebuildSocket = `${socket}-rebuild-recovery`;
    const tOld = setup({ hc: new FakeHc() });
    tOld.bridge.setScope("https://core.test", "ws-reclaim", { deviceId: "dev-reclaim" });
    const oldStore = (tOld.bridge as unknown as {
      store: { releaseEndpointLock(s: string, pid: number, token: string): boolean };
    }).store;
    const oldRelease = (tOld.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(rebuildSocket);
    expect(Boolean(oldRelease)).toBe(true);

    let abandonedToken = "";
    let failedReleaseCalls = 0;
    oldStore.releaseEndpointLock = (_s, _pid, token) => {
      abandonedToken = token;
      failedReleaseCalls += 1;
      return false; // Both initial release AND detach() final retry fail!
    };
    oldRelease?.();
    expect(failedReleaseCalls).toBe(1);
    await tOld.bridge.detach();
    expect(failedReleaseCalls).toBe(2);
    expect(abandonedToken).toBeTruthy();

    // Now SQLite is writable again: a newly rebuilt bridge in the SAME process/dataDir recovers the lock!
    const tRebuilt = setup({ hc: new FakeHc() });
    const tSibling = setup({ hc: new FakeHc() });
    tRebuilt.bridge.setScope("https://core.test", "ws-reclaim", { deviceId: "dev-reclaim" });
    tSibling.bridge.setScope("https://core.test", "ws-reclaim", { deviceId: "dev-reclaim" });
    const rebuiltLock = (tRebuilt.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(rebuildSocket);
    expect(Boolean(rebuiltLock)).toBe(true);
    // Live sibling MUST still be mutually excluded while `tRebuilt` holds the lock!
    expect((tSibling.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(rebuildSocket)).toBeNull();
    // Late replay of the abandoned old token MUST NOT delete `tRebuilt`'s new lock!
    const rebuiltStore = (tRebuilt.bridge as unknown as {
      store: { releaseEndpointLock(s: string, pid: number, token: string): boolean };
    }).store;
    expect(rebuiltStore.releaseEndpointLock(rebuildSocket, process.pid, abandonedToken)).toBe(true);
    expect((tSibling.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(rebuildSocket)).toBeNull();
    rebuiltLock?.();
    const siblingAfterRelease = (tSibling.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(rebuildSocket);
    expect(Boolean(siblingAfterRelease)).toBe(true);
    siblingAfterRelease?.();
  });

  it("cancels pre-stop idle probes on detach() so late empty list never triggers server.stop, and keeps lock held until any uncancelled stop settles (R9.01)", async () => {
    // 1. Pre-stop probe against a REAL fake herdr-core socket cancelled via detach()'s AbortSignal:
    //    even when the server sends a late empty terminal.list AFTER detach() and AFTER new bridge acquires the lock,
    //    ZERO server.stop is ever received!
    const serverCalls: string[] = [];
    let listReqId: number | null = null;
    let serverConn: net.Socket | null = null;
    let listReceived!: () => void;
    const listArrived = new Promise<void>((resolve) => { listReceived = resolve; });
    const fakeProbeSocket = process.platform === "win32"
      ? `\\\\.\\pipe\\nexbot-hc-r901-${randomBytes(4).toString("hex")}`
      : path.join(root, "r901-probe.sock");
    const probeServer = net.createServer((connection) => {
      serverConn = connection;
      let buf = "";
      connection.on("data", (chunk) => {
        buf += chunk.toString("utf8");
        let nl: number;
        while ((nl = buf.indexOf("\n")) >= 0) {
          const msg = JSON.parse(buf.slice(0, nl)) as { id: number; method: string };
          buf = buf.slice(nl + 1);
          serverCalls.push(msg.method);
          if (msg.method === "hello") {
            connection.write(`${JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { framed: false } })}\n`);
          } else if (msg.method === "terminal.list") {
            listReqId = msg.id;
            listReceived();
          }
        }
      });
    });
    await new Promise<void>((resolve) => probeServer.listen(fakeProbeSocket, resolve));
    try {
      const { stopHerdrCoreIfIdle } = await import("./hc-sweep.ts");
      const hcAbort = new FakeHc();
      hcAbort.run = async () => {
        throw new HcError("unavailable", "holder binary is not current for core build");
      };
      const tCancel = setup({
        hc: hcAbort,
        stopIdleHc: (_socket, signal) => stopHerdrCoreIfIdle(fakeProbeSocket, { timeoutMs: 5000, signal }),
      });
      await tCancel.bridge.prepare();
      tCancel.bridge.setScope("https://core.test", "ws-r901-cancel", { deviceId: "dev-r901" });
      tCancel.bridge.link(tCancel.link);
      await until(() => tCancel.messages.some((m) => m.type === "cli.sessions"));
      const cancelSocket = (tCancel.bridge as unknown as { scopeFor(): { socket: string } }).scopeFor().socket;

      tCancel.bridge.handle({ type: "cli.op", opId: "r901-cancel", op: "start", args: { engine: "claude", cwd: workDir }, deadlineMs: 10_000 });
      await listArrived;

      // detach() aborts the probe immediately before server.stop is written and releases the lock cleanly
      await tCancel.bridge.detach();
      const tAfterCancel = setup({ hc: new FakeHc() });
      tAfterCancel.bridge.setScope("https://core.test", "ws-r901-cancel", { deviceId: "dev-r901" });
      const lockAfterCancel = (tAfterCancel.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(cancelSocket);
      expect(Boolean(lockAfterCancel)).toBe(true);

      // Even if the server attempts a late empty terminal.list reply after new bridge took the lock, ZERO server.stop arrives
      const socket = serverConn as net.Socket | null;
      if (socket && listReqId !== null) {
        // The cancelled client has closed its pipe. A late write can emit EPIPE asynchronously.
        socket.once("error", (error: NodeJS.ErrnoException) => {
          if (error.code !== "EPIPE") throw error;
        });
        socket.write(`${JSON.stringify({ jsonrpc: "2.0", id: listReqId, result: { terminals: [], hidden_finished: 0, machines: [] } })}\n`);
      }
      await new Promise((r) => setTimeout(r, 40));
      expect(serverCalls).toEqual(["hello", "terminal.list"]);
      expect(serverCalls).not.toContain("server.stop");
      lockAfterCancel?.();
    } finally {
      probeServer.close();
    }

    // 2. Uncancelled in-flight stop (e.g. already wrote server.stop) outliving detach()'s 2s wait (`start`):
    //    lock MUST remain held (blocking a rebuilt bridge) until the old operation's finally actually settles,
    //    AND the confirmed-no-spawn launch provenance MUST be settled (`endedAt != null`, never stuck in `unverified`) (R9.01 / R10.01)!
    type BridgeStoreProbe = {
      isClosed: boolean;
      openProvenanceForScope(scopeKey: string): Array<{ launchId: string; address: string | null; endedAt: number | null; nativeId: string }>;
      provenanceByLaunchId(launchId: string): { launchId: string; address: string | null; endedAt: number | null } | null;
    };
    const hcSlow = new FakeHc();
    hcSlow.run = async () => {
      throw new HcError("unavailable", "holder binary is not current for core build");
    };
    let slowEntered!: () => void;
    const slowEnteredPromise = new Promise<void>((resolve) => { slowEntered = resolve; });
    let finishSlowStop!: (outcome: "unknown") => void;
    const slowStopGate = new Promise<"unknown">((resolve) => { finishSlowStop = resolve; });
    const tSlow = setup({
      hc: hcSlow,
      stopIdleHc: async () => {
        slowEntered();
        return slowStopGate;
      },
    });
    await tSlow.bridge.prepare();
    tSlow.bridge.setScope("https://core.test", "ws-r901-slow", { deviceId: "dev-r901" });
    tSlow.bridge.link(tSlow.link);
    await until(() => tSlow.messages.some((m) => m.type === "cli.sessions"));
    const slowScope = (tSlow.bridge as unknown as { scopeFor(): { socket: string }; getScopeKey(): string });
    const slowSocket = slowScope.scopeFor().socket;
    const slowScopeKey = slowScope.getScopeKey();
    const slowStore = (tSlow.bridge as unknown as { store: BridgeStoreProbe }).store;

    tSlow.bridge.handle({ type: "cli.op", opId: "r901-slow", op: "start", args: { engine: "claude", cwd: workDir }, deadlineMs: 10_000 });
    await slowEnteredPromise;
    const openBeforeDetach = slowStore.openProvenanceForScope(slowScopeKey);
    expect(openBeforeDetach).toHaveLength(1);
    const startLaunchId = openBeforeDetach[0]!.launchId;
    expect(openBeforeDetach[0]!.endedAt).toBeNull();
    expect(openBeforeDetach[0]!.address).toBeNull();

    // detach() hits its 2s wait timeout while slowStopGate is STILL unresolved: MUST NOT release the active lock!
    await tSlow.bridge.detach();
    const tRebuilt = setup({ hc: new FakeHc() });
    tRebuilt.bridge.setScope("https://core.test", "ws-r901-slow", { deviceId: "dev-r901" });
    expect((tRebuilt.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(slowSocket)).toBeNull();

    // Once the old stop finally settles, lock releases, deferred store closes, and launch provenance is ended cleanly (R10.01).
    finishSlowStop("unknown");
    let lockAfterSettle: (() => void) | null = null;
    await until(() => {
      lockAfterSettle = (tRebuilt.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(slowSocket);
      return Boolean(lockAfterSettle);
    });
    expect(Boolean(lockAfterSettle)).toBe(true);
    (lockAfterSettle as (() => void) | null)?.();
    await until(() => slowStore.isClosed);

    const rebuiltStore = (tRebuilt.bridge as unknown as { store: BridgeStoreProbe }).store;
    const startProvenance = rebuiltStore.provenanceByLaunchId(startLaunchId);
    expect(startProvenance).not.toBeNull();
    expect(typeof startProvenance?.endedAt).toBe("number");
    const rebuiltCleanup = await tRebuilt.bridge.stopAllOwned();
    expect(rebuiltCleanup.unverified).toEqual([]);

    // 3. Same slow-stop stale-HC settlement during `continue` (R10.01):
    //    both `stopAllOwned()` and `stop_session` on the existing ref MUST NOT treat the rejected continue intent as unverified!
    const contId = CID(97);
    const contRef = `claude:${contId}` as CliSessionRef;
    claudeTranscript(contId, "continue slow stop", 60_000, workDir);
    const hcSlowCont = new FakeHc();
    hcSlowCont.run = async () => {
      throw new HcError("unavailable", "holder binary is not current for core build");
    };
    let slowContEntered!: () => void;
    const slowContEnteredPromise = new Promise<void>((resolve) => { slowContEntered = resolve; });
    let finishSlowContStop!: (outcome: "unknown") => void;
    const slowContStopGate = new Promise<"unknown">((resolve) => { finishSlowContStop = resolve; });
    const tSlowCont = setup({
      hc: hcSlowCont,
      stopIdleHc: async () => {
        slowContEntered();
        return slowContStopGate;
      },
    });
    await tSlowCont.bridge.prepare();
    tSlowCont.bridge.setScope("https://core.test", "ws-r1001-continue", { deviceId: "dev-r1001" });
    tSlowCont.bridge.link(tSlowCont.link);
    await until(() => tSlowCont.messages.some((m) => m.type === "cli.sessions" && m.upserts.some((u) => u.engine === "claude" && u.nativeId === contId)));
    const contScope = (tSlowCont.bridge as unknown as { scopeFor(): { socket: string }; getScopeKey(): string });
    const contSocket = contScope.scopeFor().socket;
    const contScopeKey = contScope.getScopeKey();
    const contStore = (tSlowCont.bridge as unknown as { store: BridgeStoreProbe }).store;

    tSlowCont.bridge.handle({ type: "cli.op", opId: "r1001-continue", op: "continue", args: { ref: contRef }, deadlineMs: 10_000 });
    await slowContEnteredPromise;
    const openContBeforeDetach = contStore.openProvenanceForScope(contScopeKey);
    expect(openContBeforeDetach).toHaveLength(1);
    const contLaunchId = openContBeforeDetach[0]!.launchId;
    expect(openContBeforeDetach[0]!.endedAt).toBeNull();
    expect(openContBeforeDetach[0]!.address).toBeNull();

    await tSlowCont.bridge.detach();
    const tRebuiltCont = setup({ hc: new FakeHc() });
    await tRebuiltCont.bridge.prepare();
    tRebuiltCont.bridge.setScope("https://core.test", "ws-r1001-continue", { deviceId: "dev-r1001" });
    expect((tRebuiltCont.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(contSocket)).toBeNull();

    finishSlowContStop("unknown");
    let contLockAfterSettle: (() => void) | null = null;
    await until(() => {
      contLockAfterSettle = (tRebuiltCont.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(contSocket);
      return Boolean(contLockAfterSettle);
    });
    expect(Boolean(contLockAfterSettle)).toBe(true);
    (contLockAfterSettle as (() => void) | null)?.();
    await until(() => contStore.isClosed);

    const rebuiltContStore = (tRebuiltCont.bridge as unknown as { store: BridgeStoreProbe }).store;
    const contProvenance = rebuiltContStore.provenanceByLaunchId(contLaunchId);
    expect(contProvenance).not.toBeNull();
    expect(typeof contProvenance?.endedAt).toBe("number");
    tRebuiltCont.bridge.link(tRebuiltCont.link);
    await until(() => tRebuiltCont.messages.some((m) => m.type === "cli.sessions" && m.upserts.some((u) => u.engine === "claude" && u.nativeId === contId)));
    const stopContReply = await tRebuiltCont.call("stop_session", { ref: contRef });
    expect(stopContReply.ok).toBe(true);
    const contCleanup = await tRebuiltCont.bridge.stopAllOwned();
    expect(contCleanup.unverified).toEqual([]);

    // 4. Genuine unconfirmed launch (slow `hc.run` rejecting with an ambiguous transport error after `detach()`):
    //    MUST NOT batch-close addressless intents — provenance stays open (`endedAt === null`) and IS reported in `unverified` (R10.01)!
    const hcAmbiguous = new FakeHc();
    let ambRunEntered!: () => void;
    const ambRunEnteredPromise = new Promise<void>((resolve) => { ambRunEntered = resolve; });
    let rejectAmbRun!: (err: Error) => void;
    const ambRunGate = new Promise<never>((_resolve, reject) => { rejectAmbRun = reject; });
    hcAmbiguous.run = async () => {
      ambRunEntered();
      return ambRunGate;
    };
    const tAmb = setup({ hc: hcAmbiguous });
    await tAmb.bridge.prepare();
    tAmb.bridge.setScope("https://core.test", "ws-r1001-ambiguous", { deviceId: "dev-r1001-amb" });
    tAmb.bridge.link(tAmb.link);
    await until(() => tAmb.messages.some((m) => m.type === "cli.sessions"));
    const ambScope = (tAmb.bridge as unknown as { scopeFor(): { socket: string }; getScopeKey(): string });
    const ambSocket = ambScope.scopeFor().socket;
    const ambScopeKey = ambScope.getScopeKey();
    const ambStore = (tAmb.bridge as unknown as { store: BridgeStoreProbe }).store;

    tAmb.bridge.handle({ type: "cli.op", opId: "r1001-ambiguous", op: "start", args: { engine: "claude", cwd: workDir }, deadlineMs: 10_000 });
    await ambRunEnteredPromise;
    const openAmbBeforeDetach = ambStore.openProvenanceForScope(ambScopeKey);
    expect(openAmbBeforeDetach).toHaveLength(1);
    const ambLaunchId = openAmbBeforeDetach[0]!.launchId;

    await tAmb.bridge.detach();
    const tRebuiltAmb = setup({ hc: new FakeHc() });
    tRebuiltAmb.bridge.setScope("https://core.test", "ws-r1001-ambiguous", { deviceId: "dev-r1001-amb" });
    expect((tRebuiltAmb.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(ambSocket)).toBeNull();

    rejectAmbRun(new Error("transport reset mid-spawn"));
    let ambLockAfterSettle: (() => void) | null = null;
    await until(() => {
      ambLockAfterSettle = (tRebuiltAmb.bridge as unknown as { tryAcquireCrossProcessEndpointLock(s: string): (() => void) | null }).tryAcquireCrossProcessEndpointLock(ambSocket);
      return Boolean(ambLockAfterSettle);
    });
    expect(Boolean(ambLockAfterSettle)).toBe(true);
    (ambLockAfterSettle as (() => void) | null)?.();
    await until(() => ambStore.isClosed);

    const rebuiltAmbStore = (tRebuiltAmb.bridge as unknown as { store: BridgeStoreProbe }).store;
    const ambProvenance = rebuiltAmbStore.provenanceByLaunchId(ambLaunchId);
    expect(ambProvenance).not.toBeNull();
    expect(ambProvenance?.endedAt).toBeNull();
    const ambCleanup = await tRebuiltAmb.bridge.stopAllOwned();
    expect(ambCleanup.unverified.some((u) => u.launchId === ambLaunchId)).toBe(true);
  }, 25_000);

  it("stops auto-hibernation when scope switches mid-sweep, never hibernating a reused address in the new scope (R5.02 / R6.02)", async () => {
    const hcA = new FakeHc();
    const hcB = new FakeHc();
    const killedPids: number[] = [];
    hcA.onRun = (terminal) => {
      const id = terminal.labels["nexbot.native"];
      if (id && id !== "pending") claudeTranscript(id, "idle-a", 10 * 3_600_000);
    };
    hcB.onRun = (terminal) => {
      const id = terminal.labels["nexbot.native"];
      if (id && id !== "pending") claudeTranscript(id, "fresh-b", 0);
    };
    let selectedHc = hcA;
    let switchOnFirstKill = false;
    let targetReusedAddr = "";
    let bReusedAddr = "";
    let bFreshRef: CliSessionRef | null = null;
    const t = setup({
      hc: () => selectedHc,
      hibernate: { idleMs: 1000, minIdleMs: 500, maxLive: 20, sweepMs: 60_000 },
      endProcess: async (pid) => {
        killedPids.push(pid);
        const res = hcA.killPid(pid) || hcB.killPid(pid);
        if (switchOnFirstKill) {
          switchOnFirstKill = false;
          // Switch to scope B while sweepIdleSessions is between candidate 1 and candidate 2,
          // and start a fresh terminal reusing A's EXACT second address (`targetReusedAddr`, R6.02)!
          selectedHc = hcB;
          t.bridge.setScope("https://core.test", "ws-b", { deviceId: "dev-b" });
          t.bridge.link(t.link);
          const origRunB = hcB.run.bind(hcB);
          hcB.run = async (params) => {
            const created = await origRunB(params);
            const fake = hcB.terminals.get(created.address)!;
            hcB.terminals.delete(created.address);
            fake.address = targetReusedAddr;
            fake.pid = 55_555;
            hcB.terminals.set(targetReusedAddr, fake);
            return { ...created, address: targetReusedAddr, pid: 55_555 };
          };
          const bRes = await t.call("start", { engine: "claude", cwd: workDir }, "start-b-fresh", 10_000);
          bFreshRef = (bRes.result as { ref: CliSessionRef }).ref;
          bReusedAddr = (bRes.result as { terminal: string }).terminal;
        }
        return res;
      },
    });
    await t.bridge.prepare();
    t.bridge.setScope("https://core.test", "ws-a", { deviceId: "dev-a" });
    t.bridge.link(t.link);
    await until(() => t.messages.some((m) => m.type === "cli.sessions"));

    const s1 = await t.call("start", { engine: "claude", cwd: workDir }, "start-a1", 10_000);
    const s2 = await t.call("start", { engine: "claude", cwd: workDir }, "start-a2", 10_000);
    expect(s1.ok && s2.ok).toBe(true);
    const s1Addr = (s1.result as { terminal: string }).terminal;
    const s2Addr = (s2.result as { terminal: string }).terminal;
    const s1Pid = hcA.terminals.get(s1Addr)!.pid!;
    targetReusedAddr = s2Addr;
    // Mark both A terminals as seen by refreshing once
    await (t.bridge as unknown as { refreshTerminals(): Promise<void> }).refreshTerminals();

    switchOnFirstKill = true;
    const ended = await t.bridge.sweepIdleSessions(Date.now() + 60_000);
    expect(ended).toHaveLength(1);
    expect(bFreshRef).not.toBeNull();
    // Confirm B genuinely reused A's exact second address, ONLY A's first PID was killed, and B's terminal stays live!
    expect(bReusedAddr).toBe(s2Addr);
    expect(killedPids).toEqual([s1Pid]);
    expect(hcB.terminals.get(s2Addr)?.state).toBe("live");
  });
});

describe("Stage 3 draining active-ownership gate for callCoreTeam (S3.03 / R09)", () => {
  it("allows active lead and active team run worker follow-ups during draining but rejects unrelated writes and forbids retrying unbound sends", async () => {
    let acceptingNewWork = false;
    let continuingActiveTurn = true;
    const t = setup({
      canAcceptNewWork: () => acceptingNewWork,
      canContinueActiveTurn: () => continuingActiveTurn,
    });
    await t.start();

    const activeLeadRef: CliSessionRef = `claude:${CID(101)}`;
    const activeWorkerRef: CliSessionRef = `codex:${XID(102)}`;
    const idleLeadRef: CliSessionRef = `claude:${CID(103)}`;
    const unrelatedRef: CliSessionRef = `claude:${CID(104)}`;

    t.bridge.handle({
      type: "cli.team.config",
      config: {
        dispatchMode: "prompt",
        allowNexInAsk: true,
        activeLeadRefs: [activeLeadRef],
        activeWorkerRefs: [activeWorkerRef],
        activeTeamRuns: ["run-active-s303"],
      },
    });

    const invokeTeamCall = (ref: CliSessionRef, command: string, args: Record<string, unknown>, requestId: string) =>
      (
        t.bridge as unknown as {
          callCoreTeam(
            r: CliSessionRef,
            cmd: string,
            a: Record<string, unknown>,
            reqId?: string,
          ): Promise<{ ok: boolean; text?: string; error?: string; data?: Record<string, unknown>; requestId?: string }>;
        }
      ).callCoreTeam(ref, command, args, requestId);

    const resolveLatestTeamCall = (text: string) => {
      const msg = t.messages.filter((m): m is Extract<DeviceCliMessage, { type: "cli.team.call" }> => m.type === "cli.team.call").at(-1);
      expect(msg).toBeDefined();
      t.bridge.handle({ type: "cli.team.result", callId: msg!.callId, ok: true, text, requestId: msg!.requestId });
    };

    const teamCallCount = () => t.messages.filter((m) => m.type === "cli.team.call").length;

    // 1. Active lead follow-up `send` completes during draining.
    const leadSendPromise = invokeTeamCall(activeLeadRef, "send", { worker: "codex-1", body: "继续收尾" }, "req-lead-send");
    resolveLatestTeamCall("已发送给 codex-1");
    expect(await leadSendPromise).toMatchObject({ ok: true, text: "已发送给 codex-1" });

    // 2. Active run worker follow-up `report` completes during draining.
    const workerReportPromise = invokeTeamCall(activeWorkerRef, "report", { outcome: "succeeded", brief: "完成" }, "req-worker-report");
    resolveLatestTeamCall("汇报已提交");
    expect(await workerReportPromise).toMatchObject({ ok: true, text: "汇报已提交" });

    // 3. Both idle and unrelated sessions are rejected. Only a fully bound send is safe to retry.
    const allMutatingCommands = ["start", "send", "reply", "stop", "done", "ask", "report", "escalate", "note"] as const;
    const countBeforeRejects = teamCallCount();
    for (const ref of [idleLeadRef, unrelatedRef]) {
      for (const cmd of allMutatingCommands) {
        const reqId = `req-reject-${ref}-${cmd}`;
        const args = cmd === "send" ? { runId: "run-1", workerId: "w-1", assignmentId: "a-1", body: "继续" } : {};
        const res = await invokeTeamCall(ref, cmd, args, reqId);
        expect(res).toMatchObject({
          ok: false,
          data: { retryable: true },
          requestId: reqId,
        });
      }
      const unboundId = `req-unbound-${ref}`;
      expect(await invokeTeamCall(ref, "send", { worker: "codex-1", body: "继续" }, unboundId))
        .toMatchObject({ ok: false, data: { retryable: false }, requestId: unboundId });
    }
    expect(teamCallCount()).toBe(countBeforeRejects);

    // 4. Read-only queries (`status`) remain permitted during draining.
    const statusPromise = invokeTeamCall(idleLeadRef, "status", {}, "req-readonly-status");
    resolveLatestTeamCall("当前无进行中协作");
    expect(await statusPromise).toMatchObject({ ok: true, text: "当前无进行中协作" });

    // 5. When stopping (`canContinueActiveTurn === false`), even active lead writes are rejected immediately (non-retryable).
    continuingActiveTurn = false;
    acceptingNewWork = false;
    const countBeforeStop = teamCallCount();
    const stopRes = await invokeTeamCall(activeLeadRef, "send", { worker: "codex-1", body: "stopped" }, "req-stop-reject");
    expect(stopRes.ok).toBe(false);
    expect(stopRes.data?.retryable).toBeUndefined();
    expect(stopRes.requestId).toBe("req-stop-reject");
    expect(teamCallCount()).toBe(countBeforeStop);
  });

  it("gates cross-device --device calls on Core teamConfig.crossDevice so older Cores never silently run locally", async () => {
    const t = setup();
    await t.start();
    const leadRef: CliSessionRef = `claude:${CID(105)}`;
    const invokeTeamCall = (ref: CliSessionRef, command: string, args: Record<string, unknown>, requestId: string) =>
      (
        t.bridge as unknown as {
          callCoreTeam(
            r: CliSessionRef,
            cmd: string,
            a: Record<string, unknown>,
            reqId?: string,
          ): Promise<{ ok: boolean; text?: string; error?: string; requestId?: string }>;
        }
      ).callCoreTeam(ref, command, args, requestId);

    const teamCallCount = () => t.messages.filter((m) => m.type === "cli.team.call").length;
    const resolveLatest = (text: string) => {
      const msg = t.messages.filter((m): m is Extract<DeviceCliMessage, { type: "cli.team.call" }> => m.type === "cli.team.call").at(-1);
      expect(msg).toBeDefined();
      t.bridge.handle({ type: "cli.team.result", callId: msg!.callId, ok: true, text, requestId: msg!.requestId });
    };

    // Older Core pushes cli.team.config without `crossDevice: true`
    t.bridge.handle({ type: "cli.team.config", config: { dispatchMode: "prompt", allowNexInAsk: true } });
    const before = teamCallCount();
    for (const cmd of ["start", "agents", "models"] as const) {
      const res = await invokeTeamCall(leadRef, cmd, { device: "Mac Air" }, `req-old-${cmd}`);
      expect(res.ok).toBe(false);
      expect(res.error).toContain("Core 版本过旧");
      expect(res.requestId).toBe(`req-old-${cmd}`);
    }
    expect(teamCallCount()).toBe(before);

    // Local call without `device` still forwards to older Core
    const localPromise = invokeTeamCall(leadRef, "agents", {}, "req-local-agents");
    resolveLatest("local ok");
    expect(await localPromise).toMatchObject({ ok: true, text: "local ok" });

    // Newer Core advertises `crossDevice: true` -> `--device` calls pass through
    t.bridge.handle({ type: "cli.team.config", config: { dispatchMode: "prompt", allowNexInAsk: true, crossDevice: true } });
    const remotePromise = invokeTeamCall(leadRef, "start", { device: "Mac Air", agent: "codex", cwd: "/repo", title: "t", body: "b" }, "req-new-start");
    resolveLatest("codex-1 started");
    expect(await remotePromise).toMatchObject({ ok: true, text: "codex-1 started" });

    // Unlink + relink invalidates cached `crossDevice` until the new link pushes `cli.team.config`
    t.bridge.unlink();
    t.bridge.link(t.link);
    const countAfterUnlink = teamCallCount();
    const afterUnlink = await invokeTeamCall(leadRef, "start", { device: "Mac Air", agent: "codex", cwd: "/repo", title: "t", body: "b" }, "req-after-unlink");
    expect(afterUnlink.ok).toBe(false);
    expect(afterUnlink.error).toContain("Core 版本过旧");
    expect(teamCallCount()).toBe(countAfterUnlink);

    // Re-enabling then directly calling `link(newLink)` without `unlink()` ALSO invalidates `crossDevice`
    t.bridge.handle({ type: "cli.team.config", config: { dispatchMode: "prompt", allowNexInAsk: true, crossDevice: true } });
    const secondLink = { json: (m: DeviceCliMessage) => (t.messages.push(m), true), binary: () => true };
    t.bridge.link(secondLink);
    const countAfterRebuild = teamCallCount();
    const afterRebuild = await invokeTeamCall(leadRef, "agents", { device: "Mac Air" }, "req-after-rebuild");
    expect(afterRebuild.ok).toBe(false);
    expect(afterRebuild.error).toContain("Core 版本过旧");
    expect(teamCallCount()).toBe(countAfterRebuild);

    // Pushing fresh `crossDevice: true` on the rebuilt link restores cross-device calls
    t.bridge.handle({ type: "cli.team.config", config: { dispatchMode: "prompt", allowNexInAsk: true, crossDevice: true } });
    const rebuiltPromise = invokeTeamCall(leadRef, "agents", { device: "Mac Air" }, "req-rebuilt-ok");
    resolveLatest("mac agents");
    expect(await rebuiltPromise).toMatchObject({ ok: true, text: "mac agents" });
  });
});

describe("Claude collaboration injection and guard PATH", () => {
  it("injects system instructions, nexbot_cli MCP config, and guard PATH on Claude leads, omits lead prompt on workers, and updates guard mode live", async () => {
    claudeWritesTranscript();
    const t = setup();
    await t.start();

    const lead = await t.call("start", { engine: "claude", cwd: workDir });
    expect(lead.ok).toBe(true);
    const leadTerm = hc.terminals.get((lead.result as { terminal: string }).terminal)!;
    const promptFlag = leadTerm.argv.indexOf("--append-system-prompt-file");
    const mcpFlag = leadTerm.argv.indexOf("--mcp-config");
    expect(promptFlag).toBeGreaterThan(-1);
    expect(mcpFlag).toBeGreaterThan(-1);

    const promptText = readFileSync(leadTerm.argv[promptFlag + 1]!, "utf8");
    expect(promptText).toContain("nex start");
    expect(promptText).toContain("严禁在终端直接调用");
    expect(promptText).not.toContain("git pull");
    expect(leadInstruction("auto")).not.toContain("git pull");
    expect(NEX_MCP_SOURCE).not.toContain("git pull");
    const mcpConfig = JSON.parse(readFileSync(leadTerm.argv[mcpFlag + 1]!, "utf8")) as {
      mcpServers: { nexbot_cli: { command: string; args: string[]; env: Record<string, string> } };
    };
    expect(mcpConfig.mcpServers.nexbot_cli.args[0]).toContain("nex-mcp.mjs");
    expect(mcpConfig.mcpServers.nexbot_cli.env.NEX_SESSION).toBe(leadTerm.env.NEX_SESSION);
    expect(mcpConfig.mcpServers.nexbot_cli.env.NEX_PIPE).toBe(leadTerm.env.NEX_PIPE);
    expect(leadTerm.env.NEX_TEAM_ROLE).toBe("lead");
    const pathParts = (leadTerm.env.PATH ?? leadTerm.env.Path ?? "").split(path.delimiter);
    expect(pathParts[0]).toContain("cli-agents-guard");
    expect(pathParts[1]).toContain("cli-agents-bin");

    // Team worker gets MCP config + guard PATH, but NOT lead system prompt
    const worker = await t.call("start", {
      engine: "claude",
      cwd: workDir,
      team: { runId: "run-1", taskId: "task-1", workerName: "claude-1", title: "review" },
    });
    expect(worker.ok).toBe(true);
    const workerTerm = hc.terminals.get((worker.result as { terminal: string }).terminal)!;
    expect(workerTerm.argv).not.toContain("--append-system-prompt-file");
    expect(workerTerm.argv).toContain("--mcp-config");
    expect(workerTerm.env.NEX_TEAM_ROLE).toBe("worker");

    // Live dispatchMode update rewrites cli-agents-guard/mode.json without restarting terminals
    const modeFile = path.join(pathParts[0]!, "mode.json");
    expect(JSON.parse(readFileSync(modeFile, "utf8"))).toEqual({ dispatchMode: "prompt" });
    t.bridge.handle({ type: "cli.team.config", config: { dispatchMode: "off", allowNexInAsk: true, activeWorkerRefs: [`claude:${CID(1)}`] } });
    expect(JSON.parse(readFileSync(modeFile, "utf8"))).toEqual({ dispatchMode: "off" });

    // Resuming a session known via activeWorkerRefs keeps worker role across client restarts
    claudeTranscript(CID(1), "worker transcript");
    await t.bridge.refreshSessions();
    const resumedWorker = await t.call("continue", { ref: `claude:${CID(1)}` });
    expect(resumedWorker.ok).toBe(true);
    const resumedTerm = hc.terminals.get((resumedWorker.result as { terminal: string }).terminal)!;
    expect(resumedTerm.argv).not.toContain("--append-system-prompt-file");
    expect(resumedTerm.argv).toContain("--mcp-config");
    expect(resumedTerm.env.NEX_TEAM_ROLE).toBe("worker");
  });

  it("stops multiple independent owned terminals with bounded concurrency during stopAllOwned", async () => {
    claudeWritesTranscript();
    let inFlight = 0;
    let peakInFlight = 0;
    const t = setup({
      endProcess: async (pid) => {
        inFlight += 1;
        if (inFlight > peakInFlight) peakInFlight = inFlight;
        await new Promise((resolve) => setTimeout(resolve, 25));
        try {
          return hc.killPid(pid);
        } finally {
          inFlight -= 1;
        }
      },
    });
    await t.start();
    const terminals: string[] = [];
    for (let i = 0; i < 12; i += 1) {
      const started = await t.call("start", { engine: "claude", cwd: workDir });
      expect(started.ok).toBe(true);
      terminals.push((started.result as { terminal: string }).terminal);
    }

    const summary = await t.bridge.stopAllOwned();
    expect(summary.failed).toEqual([]);
    expect(summary.unverified).toEqual([]);
    expect(summary.stopped).toHaveLength(12);
    for (const addr of terminals) {
      expect(summary.stopped).toContain(addr);
      expect(hc.terminals.get(addr)?.state).toBe("finished");
    }
    expect(peakInFlight).toBeGreaterThan(1);
    expect(peakInFlight).toBeLessThanOrEqual(8);
  });

  it("records unverified and continues remaining targets when store.endTerminal throws during superseded and runtime provenance cleanup", async () => {
    claudeWritesTranscript();
    const t = setup({
      verifyProcessTreeExited: async () => "exited",
    });
    await t.start();
    const started = await t.call("start", { engine: "claude", cwd: workDir });
    expect(started.ok).toBe(true);
    const liveAddr = (started.result as { terminal: string }).terminal;
    const scopeKey = t.bridge.getScopeKey();

    type InternalStore = {
      recordLaunchIntent(i: { launchId: string; scopeKey: string; engine: string; nativeId: string }): void;
      completeLaunchIntent(u: { launchId: string; address: string; pid?: number | null; processCreateTime?: string | null }): void;
      endTerminal(address: string, exitCode?: number | null, scope?: { launchId?: string | null; scopeKey?: string }): void;
      provenanceByLaunchId(launchId: string): { endedAt: number | null } | null;
    };
    const store = (t.bridge as unknown as { store: InternalStore }).store;

    // Seed 10 superseded open provenances at the reused address AND 10 persisted runtime provenances
    // (more than STOP_ALL_CONCURRENCY=8 so runners must loop and continue processing remaining items after a throw).
    for (let i = 1; i <= 10; i += 1) {
      const supId = `launch-sup-err-${i}`;
      store.recordLaunchIntent({ launchId: supId, scopeKey, engine: "claude", nativeId: CID(200 + i) });
      store.completeLaunchIntent({
        launchId: supId,
        address: liveAddr,
        pid: 880_000 + i,
        processCreateTime: `2026-12-26T00:00:${String(i).padStart(2, "0")}Z`,
      });

      const rtId = `launch-rt-err-${i}`;
      store.recordLaunchIntent({ launchId: rtId, scopeKey, engine: "agy", nativeId: `rt-native-${i}` });
      store.completeLaunchIntent({
        launchId: rtId,
        address: `runtime:agy-${i}`,
        pid: 2_000_000_000 + i,
        processCreateTime: `2026-12-26T00:01:${String(i).padStart(2, "0")}Z`,
      });
    }

    const origEndTerminal = store.endTerminal.bind(store);
    store.endTerminal = (address, exitCode, scope) => {
      if (scope?.launchId === "launch-sup-err-1" || scope?.launchId === "launch-rt-err-1") {
        throw new Error("SQLITE_BUSY: simulated write failure");
      }
      origEndTerminal(address, exitCode, scope);
    };

    const summary = await t.bridge.stopAllOwned();

    // Failures MUST be recorded in unverified and refuse runtimesStatus === "verified".
    expect(summary.runtimesStatus).toBe("unverified");
    expect(summary.unverified.some((u) => u.launchId === "launch-sup-err-1")).toBe(true);
    expect(summary.unverified.some((u) => u.launchId === "launch-rt-err-1")).toBe(true);

    // Every subsequent target in both batches MUST still be processed cleanly (no abandoned items).
    for (let i = 2; i <= 10; i += 1) {
      expect(store.provenanceByLaunchId(`launch-sup-err-${i}`)?.endedAt).not.toBeNull();
      expect(store.provenanceByLaunchId(`launch-rt-err-${i}`)?.endedAt).not.toBeNull();
      expect(summary.stopped).toContain(`runtime:agy-${i}`);
    }
  });
});
