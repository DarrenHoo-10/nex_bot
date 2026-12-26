import { StringDecoder } from "node:string_decoder";
import { killCliTree, spawnCli } from "../../procs.ts";

export type PiObject = Record<string, unknown>;
export const object = (value: unknown): PiObject =>
  value && typeof value === "object" && !Array.isArray(value) ? value as PiObject : {};
export const string = (value: unknown): string => typeof value === "string" ? value : "";
export const list = (value: unknown): PiObject[] => Array.isArray(value) ? value.map(object) : [];

// Pi only frames on LF. Unicode line and paragraph separators are valid JSON data.
export class PiLines {
  private decoder = new StringDecoder("utf8");
  private partial = "";
  private bytes = 0;

  constructor(private readonly receive: (line: string) => void, private readonly limit = 16 * 1024 * 1024) {}

  push(buffer: Buffer) {
    let start = 0;
    while (start < buffer.length) {
      const lf = buffer.indexOf(10, start);
      const end = lf === -1 ? buffer.length : lf;
      this.bytes += end - start;
      if (this.bytes > this.limit) throw new Error("Pi RPC 响应过大");
      this.partial += this.decoder.write(buffer.subarray(start, end));
      if (lf < 0) break;
      const line = this.partial + this.decoder.end();
      this.partial = "";
      this.bytes = 0;
      this.receive(line.endsWith("\r") ? line.slice(0, -1) : line);
      start = lf + 1;
    }
  }
}

interface Pending {
  resolve(data: PiObject): void;
  reject(error: Error): void;
  timer: NodeJS.Timeout;
}

export class PiRpcClient {
  private readonly child: ReturnType<typeof spawnCli>;
  private readonly pending = new Map<string, Pending>();
  private sequence = 0;
  private stopped = false;
  private closing?: Promise<void>;
  private readonly exit: Promise<void>;

  constructor(executable: string, args: string[], cwd: string, env: NodeJS.ProcessEnv,
    private readonly event: (value: PiObject) => void, private readonly lost: (error: Error) => void) {
    const child = this.child = spawnCli(executable, args, { stdio: "pipe", env, cwd });
    this.exit = new Promise(resolve => child.once("close", () => resolve()));
    const lines = new PiLines(line => this.receive(line));
    child.stderr.resume();
    child.stdout.on("data", (chunk: Buffer) => {
      try { lines.push(chunk); } catch (e) { this.fail(e as Error); void this.close(); }
    });
    child.once("error", e => this.fail(e));
    child.once("close", code => this.fail(new Error(`Pi RPC 已退出 (${code ?? "signal"})`)));
    child.stdin.on("error", e => this.fail(e));
    child.stdout.on("error", e => this.fail(e));
  }

  get pid() { return this.child.pid; }

  private receive(line: string) {
    if (this.stopped || !line) return;
    let data: PiObject;
    try { data = object(JSON.parse(line)); } catch { return; } // extension diagnostics
    if (data.type !== "response") { this.event(data); return; }
    const id = string(data.id), pending = this.pending.get(id);
    if (!pending) return;
    this.pending.delete(id);
    clearTimeout(pending.timer);
    if (data.success === true) pending.resolve(object(data.data));
    else pending.reject(new Error(string(data.error) || "Pi RPC 请求失败"));
  }

  private fail(error: Error) {
    if (this.stopped) return;
    this.stopped = true;
    for (const request of this.pending.values()) {
      clearTimeout(request.timer);
      request.reject(error);
    }
    this.pending.clear();
    this.lost(error);
  }

  request(type: string, fields: PiObject = {}, timeout = 15_000): Promise<PiObject> {
    if (this.stopped) return Promise.reject(new Error("Pi RPC 已关闭"));
    const id = `req-${++this.sequence}`;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`Pi ${type} 超时`));
      }, timeout);
      this.pending.set(id, { resolve, reject, timer });
      try { this.child.stdin.write(JSON.stringify({ ...fields, type, id }) + "\n"); }
      catch (e) { this.fail(e as Error); }
    });
  }

  respond(id: string, response: PiObject) {
    if (this.stopped) return;
    try { this.child.stdin.write(JSON.stringify({ type: "extension_ui_response", id, ...response }) + "\n"); }
    catch (e) { this.fail(e as Error); }
  }

  close(): Promise<void> {
    return this.closing ??= (async () => {
      this.child.stdin.end();
      let timer: NodeJS.Timeout | undefined;
      await Promise.race([this.exit, new Promise(resolve => { timer = setTimeout(resolve, 750); })]);
      clearTimeout(timer);
      if (this.child.exitCode === null && this.child.signalCode === null) await killCliTree(this.child);
      this.fail(new Error("Pi RPC 已关闭"));
    })();
  }
}
