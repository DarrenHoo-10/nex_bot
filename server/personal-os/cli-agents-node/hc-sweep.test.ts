import { mkdirSync, mkdtempSync, rmSync, utimesSync, writeFileSync, existsSync } from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { randomBytes } from "node:crypto";
import { afterEach, describe, expect, it } from "vitest";
import { stopHerdrCoreIfIdle, sweepIdleHerdrCores } from "./hc-sweep.ts";
import { pruneStagedRuntimes } from "./hc.ts";

const cleanups: Array<() => void> = [];
afterEach(() => {
  for (const cleanup of cleanups.splice(0)) cleanup();
});

/** A stand-in for herdr-core's plain JSON-RPC lines: hello, terminal.list, server.stop. */
async function fakeCore(states: string[]): Promise<{ socket: string; calls: string[] }> {
  const calls: string[] = [];
  const socket = process.platform === "win32"
    ? `\\\\.\\pipe\\nexbot-hc-test-${randomBytes(4).toString("hex")}`
    : path.join(mkdtempSync(path.join(os.tmpdir(), "hc-sweep-")), "core.sock");
  const server = net.createServer((connection) => {
    let buffer = "";
    connection.on("data", (chunk) => {
      buffer += chunk.toString("utf8");
      let newline: number;
      while ((newline = buffer.indexOf("\n")) >= 0) {
        const message = JSON.parse(buffer.slice(0, newline)) as { id: number; method: string };
        buffer = buffer.slice(newline + 1);
        calls.push(message.method);
        const result = message.method === "terminal.list"
          ? { terminals: states.map((state, index) => ({ address: `t-${index}`, state })), hidden_finished: 0, machines: [] }
          : message.method === "server.stop" ? { stopped: true } : { framed: false };
        connection.write(`${JSON.stringify({ jsonrpc: "2.0", id: message.id, result })}\n`);
      }
    });
  });
  await new Promise<void>((resolve) => server.listen(socket, resolve));
  cleanups.push(() => server.close());
  return { socket, calls };
}

describe("stopping idle herdr-core servers", () => {
  it("stops a server whose terminals all finished", async () => {
    const core = await fakeCore(["finished", "finished"]);
    expect(await stopHerdrCoreIfIdle(core.socket)).toBe("stopped");
    expect(core.calls).toEqual(["hello", "terminal.list", "server.stop"]);
  });

  it("leaves a server with a live terminal alone", async () => {
    const core = await fakeCore(["finished", "live"]);
    expect(await stopHerdrCoreIfIdle(core.socket)).toBe("busy");
    expect(core.calls).not.toContain("server.stop");
  });

  it("reports a socket nobody listens on as unreachable", async () => {
    const socket = process.platform === "win32" ? `\\\\.\\pipe\\nexbot-hc-none-${randomBytes(4).toString("hex")}` : path.join(os.tmpdir(), `none-${randomBytes(4).toString("hex")}.sock`);
    expect(await stopHerdrCoreIfIdle(socket, 1000)).toBe("unreachable");
  });

  it("never touches its own server and counts what it stopped", async () => {
    const asked: string[] = [];
    const stopped = await sweepIdleHerdrCores({
      platform: "win32", dataDir: "", tmpdir: "",
      own: "\\\\.\\pipe\\nexbot-hc-aaaaaaaa",
      sockets: ["\\\\.\\pipe\\nexbot-hc-AAAAAAAA", "\\\\.\\pipe\\nexbot-hc-bbbbbbbb", "\\\\.\\pipe\\nexbot-hc-cccccccc"],
      stop: async (socket) => {
        asked.push(socket);
        return socket.endsWith("bbbbbbbb") ? "stopped" : "busy";
      },
    });
    expect(asked).toEqual(["\\\\.\\pipe\\nexbot-hc-bbbbbbbb", "\\\\.\\pipe\\nexbot-hc-cccccccc"]);
    expect(stopped).toBe(1);
  });
});

describe("pruning staged herdr-core copies", () => {
  it("removes other versions and old unfinished stages, keeps the current one and a fresh stage", () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "hc-runtime-"));
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));
    const make = (name: string) => {
      const dir = path.join(root, name);
      mkdirSync(path.join(dir, "conpty"), { recursive: true });
      writeFileSync(path.join(dir, "herdr-core.exe"), "x");
      writeFileSync(path.join(dir, "conpty", "OpenConsole.exe"), "x");
      return dir;
    };
    const current = make("0.1.21-aaaaaaaaaaaa");
    const old = make("0.1.20-bbbbbbbbbbbb");
    const staleStage = make(".stage-1-deadbeef");
    const freshStage = make(".stage-2-cafebabe");
    const hourAgo = new Date(Date.now() - 2 * 3_600_000);
    utimesSync(staleStage, hourAgo, hourAgo);
    const removed = pruneStagedRuntimes(root, current);
    expect(removed.sort()).toEqual([old, staleStage].sort());
    expect(existsSync(current)).toBe(true);
    expect(existsSync(freshStage)).toBe(true);
  });
});
