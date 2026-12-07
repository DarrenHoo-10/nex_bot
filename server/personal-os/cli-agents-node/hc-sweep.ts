// Retires herdr-core servers nobody uses any more.
//
// Every Core origin + workspace pair gets its own herdr-core session (see
// bridge.ts `scopeFor`), started detached so its terminals outlive the client.
// Servers of other scopes (an old workspace, a dev or test Core on a random
// port) are never reconnected and would otherwise run forever. A server that
// has no live terminal holds nothing worth keeping: a client that needs it
// again simply starts it. Servers with terminals are always left alone.
import { readdirSync } from "node:fs";
import net from "node:net";
import path from "node:path";

const HASH = /^[0-9a-f]{8}$/;

/** The client endpoints of every NexBot herdr-core session on this machine. */
export function herdrCoreSockets(input: { platform: NodeJS.Platform; dataDir: string; tmpdir: string }): string[] {
  const found: string[] = [];
  if (input.platform === "win32") {
    let pipes: string[] = [];
    try {
      pipes = readdirSync("\\\\.\\pipe\\");
    } catch {
      return found;
    }
    for (const name of pipes) {
      const match = /^nexbot-hc-([0-9a-f]{8})$/.exec(name);
      if (match) found.push(`\\\\.\\pipe\\${name}`);
    }
    return found;
  }
  const inData = path.posix.join(input.dataDir.replace(/\\/g, "/"), "hc");
  for (const name of safeList(inData)) {
    if (name.endsWith(".sock") && HASH.test(name.slice(0, -5))) found.push(path.posix.join(inData, name));
  }
  const tmp = input.tmpdir.replace(/\\/g, "/");
  for (const name of safeList(tmp)) {
    const match = /^nexbot-hc-([0-9a-f]{8})\.sock$/.exec(name);
    if (match) found.push(path.posix.join(tmp, name));
  }
  return found;
}

function safeList(dir: string): string[] {
  try {
    return readdirSync(dir);
  } catch {
    return [];
  }
}

export type IdleStopOutcome = "stopped" | "busy" | "unreachable" | "unknown";

/** Asks one server for its terminals (plain JSON-RPC lines) and stops it only when none is live. */
export function stopHerdrCoreIfIdle(socket: string, timeoutMs = 3000): Promise<IdleStopOutcome> {
  return new Promise((resolve) => {
    let settled = false;
    let buffer = "";
    let stopping = false;
    const connection = net.connect(socket);
    const finish = (outcome: IdleStopOutcome) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      connection.destroy();
      resolve(outcome);
    };
    const timer = setTimeout(() => finish(stopping ? "stopped" : "unknown"), timeoutMs);
    timer.unref?.();
    const write = (id: number, method: string, params: Record<string, unknown>) => {
      try {
        connection.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
      } catch {
        finish("unknown");
      }
    };
    connection.on("error", () => finish(stopping ? "stopped" : "unreachable"));
    connection.on("close", () => finish(stopping ? "stopped" : "unknown"));
    connection.on("connect", () => write(1, "hello", {}));
    connection.on("data", (chunk: Buffer) => {
      buffer += chunk.toString("utf8");
      let newline: number;
      while ((newline = buffer.indexOf("\n")) >= 0) {
        const line = buffer.slice(0, newline).trim();
        buffer = buffer.slice(newline + 1);
        if (!line) continue;
        let message: { id?: unknown; result?: unknown; error?: unknown };
        try {
          message = JSON.parse(line) as typeof message;
        } catch {
          continue;
        }
        if (message.id === 1) {
          if (message.error) return finish("unknown");
          write(2, "terminal.list", { all: true });
        } else if (message.id === 2) {
          const terminals = (message.result as { terminals?: unknown } | undefined)?.terminals;
          if (message.error || !Array.isArray(terminals)) return finish("unknown");
          if (terminals.some((terminal) => (terminal as { state?: unknown } | null)?.state === "live")) return finish("busy");
          stopping = true;
          write(3, "server.stop", {});
        } else if (message.id === 3) {
          finish("stopped");
        }
      }
    });
  });
}

export interface SweepOptions {
  platform: NodeJS.Platform;
  dataDir: string;
  tmpdir: string;
  /** This bridge's own endpoint, which is never touched. */
  own: string;
  log?: (level: "debug" | "info" | "warn", message: string) => void;
  /** Test seams. */
  sockets?: string[];
  stop?: (socket: string) => Promise<IdleStopOutcome>;
}

/** Stops the herdr-core servers of other scopes that have no live terminal. Returns how many were stopped. */
export async function sweepIdleHerdrCores(options: SweepOptions): Promise<number> {
  const own = options.own.toLowerCase();
  const sockets = (options.sockets ?? herdrCoreSockets(options)).filter((socket) => socket.toLowerCase() !== own);
  const stop = options.stop ?? stopHerdrCoreIfIdle;
  let stopped = 0;
  for (const socket of sockets) {
    const outcome = await stop(socket).catch((): IdleStopOutcome => "unknown");
    if (outcome === "stopped") {
      stopped += 1;
      options.log?.("info", `stopped an idle herdr-core server (${socket})`);
    }
  }
  return stopped;
}
