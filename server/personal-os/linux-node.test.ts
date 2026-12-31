import { spawnSync, type ChildProcess } from "node:child_process";
import { EventEmitter } from "node:events";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { PassThrough } from "node:stream";
import { afterEach, describe, expect, it, vi } from "vitest";
import { linuxInstallCommand, linuxInstallScript } from "./linux-install.ts";
import { NEX_MCP_TOOL_NAMES, sessionInstruction } from "./cli-agents-node/team-cli.ts";
import { captureLoginEnv, coreOrigin, EXIT_NOT_PAIRED, main, parseArgs, parseLoginEnv, type CommandIo } from "./linux-node.ts";

const cleanup: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  vi.useRealTimers();
  for (const step of cleanup.splice(0).reverse()) await step();
});

function io(home: string): CommandIo & { lines: string[] } {
  const lines: string[] = [];
  return { lines, out: (line) => lines.push(line), err: (line) => lines.push(line), env: { NEXBOT_NODE_HOME: home }, fetch };
}

describe("AI entry points", () => {
  it("offers the install command to NexAgent sessions", () => {
    expect(NEX_MCP_TOOL_NAMES).toContain("nex_linux_command");
    expect(sessionInstruction("off")).toContain("nex linux command");
  });
});

describe("install script", () => {
  it("quotes the Core address and parses as POSIX sh", () => {
    expect(linuxInstallCommand("https://bot.example.test/ignored", "ABCD-EFGH-JKLM")).toBe("curl -fsSL 'https://bot.example.test/api/client/linux/install.sh' | sh -s -- --code ABCD-EFGH-JKLM");
    const script = linuxInstallScript("https://bot.example.test");
    expect(script).not.toMatch(/\$\{(?!SUDO_USER:-\})/);
    const checker = ["dash", "sh"].find((shell) => spawnSync(shell, ["-c", "exit 0"]).status === 0);
    if (process.platform === "win32" || !checker) return;
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-linux-install-"));
    cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
    writeFileSync(path.join(dir, "install.sh"), script);
    const result = spawnSync(checker, ["-n", path.join(dir, "install.sh")], { encoding: "utf8" });
    expect(result.stderr).toBe("");
    expect(result.status).toBe(0);
  });
});

describe("nexbot-node command line", () => {
  it("parses commands and flags", () => {
    expect(parseArgs(["pair", "--core", "https://x.test", "--code=AB-CD", "--force"])).toEqual({ command: "pair", flags: { core: "https://x.test", code: "AB-CD", force: true } });
    expect(parseArgs([])).toEqual({ command: "help", flags: {} });
    expect(() => parseArgs(["pair", "--core"])).toThrow("--core 缺少取值");
    expect(() => parseArgs(["status", "stray"])).toThrow("未知参数");
  });

  it("accepts HTTPS or private HTTP Core addresses only", () => {
    expect(coreOrigin("https://bot.example.test/path")).toBe("https://bot.example.test");
    expect(coreOrigin("http://10.73.236.92:8799")).toBe("http://10.73.236.92:8799");
    expect(() => coreOrigin("http://bot.example.test")).toThrow();
    expect(() => coreOrigin("https://user:pw@bot.example.test")).toThrow();
  });

  it("reads the login shell environment between its markers", async () => {
    expect(parseLoginEnv(`noise NEXBOT_ENV_START_1PATH=/usr/bin\0HTTPS_PROXY=http://p:1\0_=x\0bad name=1NEXBOT_ENV_END_1 tail`, "NEXBOT_ENV_START_1", "NEXBOT_ENV_END_1"))
      .toEqual({ PATH: "/usr/bin", HTTPS_PROXY: "http://p:1" });
    expect(parseLoginEnv("no markers", "A", "B")).toBeUndefined();

    const child = Object.assign(new EventEmitter(), { stdout: new PassThrough(), pid: undefined, kill: () => true }) as unknown as ChildProcess;
    const captured = captureLoginEnv({ fallback: { HOME: "/home/u" }, shell: "/bin/bash", nonce: "n", spawnImpl: () => child });
    (child.stdout as PassThrough).end("rc noise NEXBOT_ENV_START_nPATH=/opt/bin\0NEXBOT_ENV_END_n");
    setTimeout(() => child.emit("close", 0), 10);
    expect(await captured).toEqual({ env: { HOME: "/home/u", PATH: "/opt/bin" }, source: "login-shell" });

    const silent = Object.assign(new EventEmitter(), { stdout: new PassThrough(), pid: undefined, kill: () => true }) as unknown as ChildProcess;
    expect(await captureLoginEnv({ fallback: { HOME: "/h" }, shell: "/bin/sh", timeoutMs: 20, spawnImpl: () => silent })).toEqual({ env: { HOME: "/h" }, source: "fallback" });
  });

  it("reports not paired when no credentials exist", async () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "nex-linux-node-"));
    cleanup.push(() => rmSync(root, { recursive: true, force: true }));
    const cli = io(path.join(root, "node-home"));
    expect(await main(["status", "--quiet"], cli)).toBe(EXIT_NOT_PAIRED);
  });
});
