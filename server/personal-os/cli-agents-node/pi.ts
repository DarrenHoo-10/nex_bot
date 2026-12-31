import { createHash, randomUUID } from "node:crypto";
import { lstat, mkdir, unlink, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import {
  CLI_COMPACT_TEXT, CLI_LIMITS, SUMMARY_MAX, cliRef, isCliEffort, isCliModel, parseDeviceCliMessage, truncateUtf8,
  type CliItem, type CliLaunchOptions, type CliOpArgs, type CliRequestResolvedBy, type CliRequestWire,
  type CliSessionWire, type CliTeamDeviceConfig, type CliTurnReason, type DeviceCliMessage, type SkillCatalog,
} from "../../../shared/cli-agents.ts";
import { CLI_IMAGE_PREFIX, mapCliImageLinks, videoExtensionForMime } from "../../../shared/cli-images.ts";
import { writeFileAtomicIfChanged } from "../../atomic.ts";
import { workerAccountRoot, workerDirectory } from "./agy-pi-worker-space.ts";
import { downloadCliMedia } from "./attachment-download.ts";
import type { HarnessSessionSource, PageableChat } from "./harness.ts";
import {
  appendItemText, buildAssistantItem, buildNoticeItem, buildThinkingItem, buildToolItem, buildUserItem, clipUnits,
  type LocalSession, type ToolItem,
} from "./items.ts";
import type { CliLocalStore } from "./local-store.ts";
import { PiCatalog, piCommands, piOutput } from "./pi-catalog.ts";
import { installPiGuard, PI_GUARD_READY, PI_PERMISSION_PREFIX, PI_READ_ONLY_TOOLS } from "./pi-guard-extension.ts";
import {
  checkPiPath, createPiSessionFile, forkPiHistory, PiError, piToolResult, piWriter, piWriterPids, piWriters, readPiHistory, samePiSessionFile, scanPiHistory, type PiHistory,
} from "./pi-native.ts";
import { object, PiRpcClient, string, type PiObject } from "./pi-rpc.ts";
import type { ReplacementControl } from "./regeneration.ts";
import { firstUserPromptTitle } from "./user-title.ts";
import { allocateOverlaySeq, overlayPage, type OverlayTurn } from "./session-ledger.ts";
import { piSkills } from "./skills.ts";
import type { StdioProxyClient } from "./stdio-proxy.ts";
import { isSafeAutoApproveNexCommand, sessionInstruction } from "./team-cli.ts";

interface PiOptions {
  dir: string;
  dataDir: string;
  store: CliLocalStore;
  platform: NodeJS.Platform;
  env: NodeJS.ProcessEnv;
  executable(): Promise<string>;
  proxy(): Promise<Record<string, string>>;
  teamConfig(): CliTeamDeviceConfig;
  teamEnv(id: string, isWorker: boolean): Promise<Record<string, string>>;
  origin(): string;
  fetch?: typeof fetch;
  changed(): void;
  emit(message: DeviceCliMessage): boolean | void;
  linked?(): boolean;
  ended(id: string, turn: number, reason: CliTurnReason, error?: string): void;
  onStreamChunk(id: string, info: { model?: string; turnStartedAt: number; text: string }): void;
  onStreamDone(id: string, info: { model?: string }): void;
  onProcessSpawned?(pid: number): void;
  onProcessExited?(pid: number): void;
  writers?: typeof piWriters;
  /** Optional detached STDIO-RPC proxy (or getter) so running Pi turns survive hot-updates. */
  stdioProxy?: StdioProxyClient | (() => StdioProxyClient | undefined);
}

interface Turn extends OverlayTurn {
  calls: Map<string, ToolItem>;
  accepted?: () => void;
  text?: Extract<CliItem, { kind: "assistant" | "thinking" }>;
  retry?: boolean;
  compacting?: boolean;
  fallback?: NodeJS.Timeout;
  abort?: NodeJS.Timeout;
}

interface Session {
  id: string;
  cwd: string;
  file: string;
  worker: boolean;
  /** Kept separate from the role so historical workers stay in the original profile. */
  workerSpace?: true;
  settings: CliLaunchOptions;
  allowed: Set<string>;
  rpc?: PiRpcClient;
  closing?: Promise<void>;
  idle?: NodeJS.Timeout;
  commands?: SkillCatalog;
  active?: Turn;
  tails: Turn[];
  at: number;
  version: number;
  turns: number;
  model?: string;
  effort?: string;
  title?: string;
  persisted?: boolean;
  forkOf?: string;
  busy?: boolean;
  compacting?: boolean;
  context?: CliSessionWire["context"];
  guarded?: boolean;
  guardToken?: string;
}

interface Pending {
  guard: boolean;
  wire: CliRequestWire;
  session: Session;
  timer: NodeJS.Timeout;
  reply(args?: CliOpArgs["answer"]): void;
}

async function piPrompt(text: string, origin: string, transport?: typeof fetch) {
  const media = new Map<string, URL>();
  const bound = URL.canParse(origin) ? new URL(origin).origin : "";
  let message = mapCliImageLinks(text, (id, original) => {
    const url = URL.canParse(original) ? new URL(original) : null;
    if (url && url.origin === bound && !url.username && !url.password && url.searchParams.has("ticket")) media.set(id, url);
    return CLI_IMAGE_PREFIX + id;
  });
  if (media.size > 5) throw new PiError("too_large", "最多添加 5 个附件");
  const images = [];
  for (const url of media.values()) {
    const { bytes, mimeType, isVideo } = await downloadCliMedia(url, transport).catch(() => { throw new PiError("invalid", "Pi 无法读取附件"); });
    if (isVideo) {
      const dir = path.join(os.tmpdir(), "nexbot-attachments", "pi-videos");
      await mkdir(dir, { recursive: true, mode: 0o700 });
      const file = path.join(dir, randomUUID() + "." + videoExtensionForMime(mimeType));
      await writeFile(file, bytes, { mode: 0o600, flag: "wx" });
      message += "\n\n附件视频：" + file;
    } else images.push({ type: "image", mimeType, data: bytes.toString("base64") });
  }
  // The composers join skill chips to the draft with blank lines. Pi splits only on a literal space.
  message = message.replace(/^(\/[\p{L}\p{N}_.:-]+)\r?\n+/u, "$1 ");
  return { message, ...(images.length ? { images } : {}) };
}

export class PiRuntime implements HarnessSessionSource, PageableChat {
  readonly id = "pi";
  private readonly sessions = new Map<string, Session>();
  private readonly requests = new Map<string, Pending>();
  private readonly processes = new Set<PiRpcClient>();
  private readonly leaves = new Map<string, string>();
  private readonly catalog: PiCatalog;
  private readonly workerDir: string;
  private native = new Map<string, LocalSession>();
  private writers: Awaited<ReturnType<typeof piWriters>> = [];
  private writersAt = 0;
  private disposed = false;
  private version: string | null = null;
  private approve?: boolean;
  private sessionIdFlag?: boolean;
  private helpText?: string;
  private scanNumber = 0;
  private linked = true;
  private readonly connecting = new Set<string>();
  // Repeated stream polls and older pages share a bounded cache of projected items only.
  private readonly pages = new Map<string, { stamp: string; items: CliItem[]; last: number }>();

  constructor(private readonly opt: PiOptions) {
    this.workerDir = workerAccountRoot(opt.dataDir, "pi", opt.dir, opt.platform);
    this.catalog = new PiCatalog(opt.dir, path.join(opt.dataDir, "pi-models-cache.json"), () => this.command());
  }

  private async historyDir(workerSpace?: true, create = false) {
    if (!workerSpace) return this.opt.dir;
    if (!await workerDirectory(this.opt.dataDir, path.join(this.workerDir, "sessions"), create)) {
      throw new PiError("invalid", "Pi 工人会话目录不可用");
    }
    return this.workerDir;
  }

  setVersion(version: string | null) {
    if (this.version !== version) {
      this.approve = undefined;
      this.sessionIdFlag = undefined;
      this.helpText = undefined;
    }
    this.version = version;
  }

  private async supportsFlag(flag: "--approve" | "--session-id", executable: string, env: NodeJS.ProcessEnv): Promise<boolean> {
    const version = /(\d+)\.(\d+)\.\d+/.exec(this.version ?? "");
    if (version && (+version[1] > 0 || +version[2] >= 83)) return true;
    const cached = flag === "--approve" ? this.approve : this.sessionIdFlag;
    if (cached !== undefined) return cached;
    const help = this.helpText ?? await piOutput(executable, ["--help"], env, 3000).catch(() => null);
    if (help === null) return false;
    this.helpText = help;
    const supported = new RegExp(`(?:^|\\s)${flag}\\b`).test(help);
    if (flag === "--approve") this.approve = supported;
    else this.sessionIdFlag = supported;
    return supported;
  }

  private async command() {
    const [executable, proxy] = await Promise.all([this.opt.executable(), this.opt.proxy()]);
    const env: NodeJS.ProcessEnv = { ...this.opt.env, ...proxy, PI_CODING_AGENT_DIR: this.opt.dir, PI_SKIP_VERSION_CHECK: "1" };
    delete env.NEXBOT_PI_PERMISSION_MODE;
    delete env.NEXBOT_PI_GUARD_TOKEN;
    return { executable, env };
  }

  models(deadline?: number) {
    return this.catalog.models([...this.sessions.values()].find(s => s.rpc)?.rpc, deadline);
  }

  async skills(id: string | undefined, cwd: string) {
    const s = id ? this.sessions.get(id) : undefined;
    if (s?.rpc) {
      const data = await s.rpc.request("get_commands").catch(() => undefined);
      if (data) s.commands = piCommands(data);
      if (s.commands) return s.commands;
    }
    return piSkills(this.opt.dir, cwd);
  }

  private async refreshWriters() {
    const owned = new Set([...this.processes].map(p => p.pid ?? 0));
    this.writers = await (this.opt.writers ?? piWriters)(this.opt.platform, owned);
    this.writersAt = Date.now();
  }

  async scan() {
    if (this.disposed) return;
    const n = ++this.scanNumber;
    await this.catalog.readWindows();
    const exists = await workerDirectory(this.opt.dataDir, path.join(this.workerDir, "sessions")).catch(() => false);
    const workerDir = exists ? this.workerDir : undefined;
    const rows = await scanPiHistory(this.opt.dir, this.opt.store, this.catalog.windows, this.leaves, workerDir);
    if (rows.size && Date.now() - this.writersAt >= 5000) await this.refreshWriters().catch(() => {});
    if (n === this.scanNumber && !this.disposed) this.native = rows;
  }

  rows(): LocalSession[] {
    const all = new Map<string, LocalSession>();
    for (const [id, row] of this.native) {
      const writer = piWriter(row, this.writers, this.opt.platform);
      const pids = writer === "explicit" ? piWriterPids(row, this.writers, this.opt.platform) : [];
      all.set(id, writer ? {
        ...row, liveIn: "terminal", state: "idle",
        ...(pids.length ? { localProcess: { pids } } : {}),
        writerUnknown: writer === "unknown",
      } : row);
    }
    for (const [id, s] of this.sessions) {
      const candidate = this.native.get(id);
      const row = candidate?.workerSpace === s.workerSpace ? candidate : undefined;
      const waiting = [...this.requests.values()].some(p => p.session === s);
      all.set(id, {
        ...row, nativeId: id, engine: "pi", configDir: this.opt.dir, cwd: s.cwd,
        ...(s.workerSpace ? { workerSpace: true } : {}),
        transcript: s.file, liveIn: "background", sendVia: "rpc",
        ...(s.rpc?.pid ? { localProcess: { pids: [s.rpc.pid] } } : {}),
        title: row?.title || s.title || "",
        state: waiting ? "waiting" : s.active || s.compacting ? "running" : "idle",
        createdAt: row?.createdAt ?? s.at, lastActivityAt: Math.max(s.at, row?.lastActivityAt ?? 0),
        model: s.model ?? row?.model, effort: s.effort ?? row?.effort, forkOf: row?.forkOf ?? s.forkOf,
        context: s.context ?? row?.context,
      });
    }
    return [...all.values()];
  }

  private async history(id: string, images = false): Promise<PiHistory | undefined> {
    const active = this.sessions.get(id);
    const row = this.native.get(id);
    const file = active ? active.file : row?.transcript;
    if (!file) return;
    try {
      const workerSpace = (active ?? row)?.workerSpace;
      const data = await readPiHistory(await this.historyDir(workerSpace), file, this.leaves.get(file), this.catalog.windows, images, workerSpace);
      if (data.row.nativeId !== id) throw new PiError("conflict", "Pi 会话文件已变化");
      if (workerSpace) {
        data.row.workerSpace = true;
        data.row.configDir = this.opt.dir;
      }
      if (active) active.persisted = true;
      return data;
    } catch (e) {
      if ((e as NodeJS.ErrnoException).code !== "ENOENT") throw e;
    }
  }

  async marker(id: string) {
    const s = this.sessions.get(id);
    const file = s?.file || this.native.get(id)?.transcript;
    const st = file ? await lstat(file).catch(() => undefined) : undefined;
    return `${st?.size}:${st?.mtimeMs}:${s?.version}`;
  }

  async page(id: string, { before, limit = 40 }: { before?: string; limit?: number } = {}) {
    const s = this.sessions.get(id);
    const snapshot = async () => {
      const file = s?.file || this.native.get(id)?.transcript;
      const st = file ? await lstat(file).catch(() => undefined) : undefined;
      const stamp = [file, st?.ino, st?.mtimeMs, st?.size, file && this.leaves.get(file)].join("\n");
      const saved = this.pages.get(id);
      if (saved?.stamp === stamp) return saved;
      const data = await this.history(id);
      const value = { stamp, items: data?.items ?? [], last: (data?.entries.length ?? 0) - 1 };
      if (st && st.size < 8 * 1024 * 1024) {
        this.pages.set(id, value);
        if (this.pages.size > 4) this.pages.delete(this.pages.keys().next().value!);
      }
      return value;
    };
    let data: ReturnType<typeof snapshot> | undefined;
    const history = () => data ??= snapshot();
    return overlayPage(async query => {
      const { items } = await history();
      const end = query.before ? items.findIndex(i => i.id === query.before) : items.length;
      return { items: end < 0 ? [] : items.slice(Math.max(0, end - query.limit), end), more: end > query.limit };
    }, async () => (await history()).last, s, { before, limit });
  }

  async imageSource(id: string, itemId: string, locator: string) {
    return (await this.history(id, true))?.images.get(itemId + "\n" + locator);
  }

  private async available(id: string) {
    const row = (await this.history(id))?.row;
    await this.refreshWriters();
    if (row && piWriter(row, this.writers, this.opt.platform)) throw new PiError("open_elsewhere", "请先退出电脑上打开此会话的 Pi");
    return row;
  }

  private session(id: string, cwd: string, file: string, worker: boolean, settings: CliLaunchOptions): Session {
    return { id, cwd, file, worker, settings, persisted: !!file, allowed: new Set(), tails: [], at: Date.now(), version: 0, turns: 0 };
  }

  async start(cwd: string, settings: CliLaunchOptions, worker = false, parent?: string, itemId?: string) {
    const id = randomUUID();
    const s = this.session(id, cwd, "", worker, settings);
    if (worker) s.workerSpace = true;
    if (parent) {
      const source = await this.history(parent);
      if (!source) throw new PiError("not_found", "未找到 Pi 分叉记录");
      s.file = await forkPiHistory(source, cwd, id, itemId, await this.historyDir(s.workerSpace, true));
      s.forkOf = parent;
    }
    try {
      await this.connect(s, !parent);
      this.sessions.set(id, s);
      this.idle(s);
      this.opt.changed();
      return id;
    } catch (error) {
      if (parent && s.file) await unlink(s.file).catch(() => {});
      throw error;
    }
  }

  async resume(row: CliSessionWire, settings: CliLaunchOptions) {
    const id = row.nativeId;
    let s = this.sessions.get(id);
    if (!s) {
      const native = this.native.get(id);
      if (!native?.transcript) throw new PiError("not_found", "未找到 Pi 会话");
      s = this.session(id, native.cwd, native.transcript, !!native.workerSpace, { permissions: "full" });
      s.workerSpace = native.workerSpace;
    }
    if (this.connecting.has(id) || s.busy || s.active || s.compacting) throw new PiError("busy", "Pi 会话正在运行");
    this.connecting.add(id);
    s.busy = true;
    clearTimeout(s.idle);
    const old = s.settings;
    try {
      if (s.closing) await s.closing;
      if (settings.permissions && settings.permissions !== (old.permissions ?? "full")) {
        await this.retire(s);
        s.allowed.clear();
      }
      s.settings = { ...old, ...settings };
      if (s.rpc) await this.configure(s, s.rpc, settings);
      else {
        const existing = this.sessions.get(id);
        if (!await this.available(id) && (!existing || s.persisted)) throw new PiError("not_found", "未找到 Pi 会话");
        if (this.sessions.get(id) !== existing) throw new PiError("busy", "Pi 会话正在连接");
        await this.connect(s, false);
      }
      this.sessions.set(id, s);
      this.opt.changed();
    } catch (error) {
      s.settings = old;
      throw error;
    } finally {
      this.connecting.delete(id);
      s.busy = false;
      if (this.sessions.get(id) === s) this.idle(s);
    }
  }

  private async connect(s: Session, fresh: boolean) {
    const { executable, env } = await this.command();
    const mode = s.settings.permissions ?? "full";
    if (mode !== "ask" && mode !== "edits" && mode !== "readonly" && mode !== "full") {
      throw new PiError("invalid", "Pi 不支持此权限模式");
    }
    if (this.disposed) throw new PiError("paused", "本机控制已暂停");
    const args = ["--mode", "rpc"];
    const bin = path.resolve(this.opt.dataDir, "cli-agents-bin");
    const dir = await this.historyDir(s.workerSpace, !s.persisted);
    const resume = !!s.file && !!await lstat(s.file).catch(() => null);
    let createdSessionFile = "";
    let expectsFile = resume;
    if (resume) {
      s.persisted = true;
      await checkPiPath(dir, s.file, s.workerSpace);
      args.push("--session", s.file);
    } else if (s.persisted) throw new PiError("not_found", "未找到 Pi 会话");
    else {
      // Pin the exact file for workers even on versions with --session-id.
      // This also prevents id lookup from opening a file in another tree.
      const hasSessionId = !s.workerSpace && await this.supportsFlag("--session-id", executable, env);
      if (hasSessionId) {
        args.push("--session-id", s.id);
      } else {
        // Upstream @mariozechner/pi-coding-agent (<0.83) lacks --session-id; pre-create a v3
        // session header so --session preserves s.id and stays aligned with teamEnv(s.id).
        createdSessionFile = await createPiSessionFile(dir, s.cwd, s.id);
        s.file = createdSessionFile;
        expectsFile = true;
        args.push("--session", s.file);
      }
    }
    try {
      if (createdSessionFile) await checkPiPath(dir, s.file, s.workerSpace);
      // --session-dir takes the immediate parent, not the agent or sessions root.
      if (s.workerSpace) args.push("--session-dir", path.dirname(s.file));
      if (fresh && !s.worker && !resume) {
        const { dispatchMode } = this.opt.teamConfig();
        const instruction = sessionInstruction(dispatchMode);
        if (instruction) {
          await mkdir(bin, { recursive: true, mode: 0o700 });
          const file = path.join(bin, `pi-system-prompt-${dispatchMode}.txt`);
          writeFileAtomicIfChanged(file, instruction, { mode: 0o600 });
          args.push("--append-system-prompt", file);
        }
      }
      Object.assign(env, await this.opt.teamEnv(s.id, s.worker));
      const token = randomUUID();
      let ready = false;
      const guarded = mode === "ask" || mode === "edits";
      s.guarded = guarded;
      s.guardToken = guarded ? token : undefined;
      if (guarded) {
        args.push("-e", await installPiGuard(bin));
        env.NEXBOT_PI_PERMISSION_MODE = mode;
        env.NEXBOT_PI_GUARD_TOKEN = token;
      } else if (mode === "readonly") args.push("--tools", PI_READ_ONLY_TOOLS.join(","));
      else if (mode === "full") {
        if (await this.supportsFlag("--approve", executable, env)) args.push("--approve");
      }
      if (this.disposed) throw new PiError("paused", "本机控制已暂停");
      let spawnedPid: number | undefined;
      let notifiedExit = false;
      const markExited = () => {
        if (notifiedExit || spawnedPid === undefined) return;
        notifiedExit = true;
        this.opt.onProcessExited?.(spawnedPid);
      };
      let rpc!: PiRpcClient;
      const onEvent = (e: PiObject) => {
        if (s.rpc !== rpc) return;
        if (e.type === "extension_ui_request") {
          if (guarded && e.method === "notify" && e.message === PI_GUARD_READY + token) ready = true;
          else this.extension(s, rpc, e, guarded ? token : undefined);
        } else this.event(s, e);
      };
      const onLost = (error: Error) => {
        this.processes.delete(rpc);
        markExited();
        if (s.rpc !== rpc) return;
        void rpc.close();
        s.rpc = undefined;
        this.cancelRequests(s);
        if (s.active) this.finish(s, s.active, error.message);
      };
      const proxyClient = this.getStdioProxy();
      rpc = proxyClient
        ? await PiRpcClient.spawnProxied(
            proxyClient,
            { executable, args, cwd: s.cwd, env, metadata: this.proxyMetadataFor(s) },
            onEvent,
            onLost,
          )
        : new PiRpcClient(executable, args, s.cwd, env, onEvent, onLost);
      this.processes.add(rpc);
      spawnedPid = rpc.pid;
      if (spawnedPid !== undefined) this.opt.onProcessSpawned?.(spawnedPid);
      s.rpc = rpc;
      const state = await rpc.request("get_state");
      if (guarded && !ready) throw new PiError("read_only", "Pi 权限扩展未加载");
      const reported = string(state.sessionFile);
      if (state.sessionId !== s.id || !path.isAbsolute(reported) ||
          (expectsFile && !await samePiSessionFile(s.file, reported, this.opt.platform))) {
        throw new PiError("conflict", "Pi 会话标识不匹配");
      }
      // Keep the discovered spelling under the configured agent directory.
      if (!expectsFile) s.file = reported;
      if (createdSessionFile) s.persisted = true;
      if (string(state.leafId)) this.leaves.set(s.file, string(state.leafId));
      await this.configure(s, rpc, s.settings, state);
      const commands = await rpc.request("get_commands", {}, 3000).catch(() => undefined);
      if (commands) s.commands = piCommands(commands);
      if (this.disposed || s.rpc !== rpc) throw new PiError("stopped", "Pi 已退出");
      void this.syncProxyMetadata(s);
    } catch (e) {
      await this.retire(s);
      if (createdSessionFile) {
        await unlink(createdSessionFile).catch(() => {});
        if (s.file === createdSessionFile) s.file = "";
        s.persisted = false;
      }
      throw e;
    }
  }

  private async configure(s: Session, rpc: PiRpcClient, settings: CliLaunchOptions, state?: PiObject) {
    let current = state ?? await rpc.request("get_state");
    const name = () => string(object(current.model).provider) + "/" + string(object(current.model).id);
    if (settings.model && settings.model !== name()) {
      const i = settings.model.indexOf("/");
      if (i <= 0) throw new PiError("invalid", "请选择 Pi 提供商和模型");
      await rpc.request("set_model", { provider: settings.model.slice(0, i), modelId: settings.model.slice(i + 1) });
      current = await rpc.request("get_state");
    }
    if (settings.effort && settings.effort !== current.thinkingLevel) {
      await rpc.request("set_thinking_level", { level: settings.effort });
      current = await rpc.request("get_state");
    }
    s.model = isCliModel(name()) ? name() : undefined;
    s.effort = isCliEffort("pi", current.thinkingLevel) ? current.thinkingLevel : undefined;
    const window = object(current.model).contextWindow;
    if (s.model && typeof window === "number") this.catalog.windows.set(s.model, window);
  }

  async send(id: string, text: string, steer = false, replacement?: ReplacementControl, plainText = false) {
    const s = this.sessions.get(id);
    if (!s) throw new PiError("stopped", "请先继续 Pi 会话");
    if (s.busy || s.compacting || (s.active && !steer && !replacement)) throw new PiError("busy", "Pi 会话正在运行");
    const active = s.active;
    if ((steer || replacement) && (!active || active.stopping || !s.rpc)) throw new PiError("turn_changed", "轮次已结束");
    s.busy = true;
    clearTimeout(s.idle);
    try {
      const prompt = plainText ? { message: text } : await piPrompt(text, this.opt.origin(), this.opt.fetch);
      if (s.closing) await s.closing;
      if (!s.rpc) {
        if (this.sessions.get(id) !== s) throw new PiError("stopped", "Pi 已停止");
        if (!await this.available(id) && s.persisted) throw new PiError("not_found", "未找到 Pi 会话");
        await this.connect(s, false);
      }
      const rpc = s.rpc;
      const bound = () => !!rpc && this.sessions.get(id) === s && s.rpc === rpc;
      if (!rpc || !bound() || s.active !== active || active?.stopping) throw new PiError("turn_changed", "轮次已变化");
      if (replacement) {
        if (!replacement.current()) throw new PiError("turn_changed", "轮次已变化");
        await replacement.interrupt();
        if (!bound() || s.active || !replacement.current()) throw new PiError("turn_changed", "轮次已变化");
      }
      if (!steer) {
        const baseUnit = ((await this.history(id))?.entries.length ?? 0) - 1;
        if (!bound() || s.active || (replacement && !replacement.current())) throw new PiError("turn_changed", "轮次已变化");
        s.active = { baseUnit, nextSlot: 0, startedAt: Date.now(), items: [], stopping: false, completed: false, calls: new Map() };
        s.tails.push(s.active);
        if (s.tails.length > 8) s.tails.shift();
        s.turns++;
        this.leaves.delete(s.file);
      }
      const t = s.active!;
      const turn = s.turns;
      const item = buildUserItem({ id: randomUUID(), ts: Date.now(), text: prompt.message });
      t.text = undefined;
      this.add(s, t, item);
      s.title ||= clipUnits(firstUserPromptTitle(item.text), CLI_LIMITS.title);
      void this.syncProxyMetadata(s);
      this.opt.changed();
      if (steer) {
        try { await rpc.request("steer", prompt); }
        catch (error) {
          t.items = t.items.filter(i => i !== item);
          s.version++;
          throw error;
        }
      } else {
        // A slash command may wait for an extension UI response before Pi sends
        // its prompt receipt. Release the send as soon as the UI owns that turn.
        const started = new Promise<void>(resolve => { t.accepted = resolve; });
        const receipt = rpc.request("prompt", prompt, 310_000).then(() => {
          if (prompt.message.startsWith("/") && s.active === t) this.fallback(s, t);
        }, (error: Error) => {
          this.finish(s, t, error.message);
          // Late failures belong to the turn. Only a failed preflight can reject send().
          return error;
        });
        const failure = await Promise.race([receipt, started]);
        t.accepted = undefined;
        if (failure) throw failure;
      }
      return { turn, started: !steer };
    } finally {
      s.busy = false;
      if (!s.active) this.idle(s);
    }
  }

  private add(s: Session, t: Turn, item: CliItem) {
    item.seq = allocateOverlaySeq(t, s.tails);
    t.items.push(item);
    s.at = Date.now();
    s.version++;
  }

  private event(s: Session, e: PiObject) {
    if (e.type === "thinking_level_changed") {
      s.effort = isCliEffort("pi", e.level) ? e.level : undefined;
      this.opt.changed();
    }
    const t = s.active;
    if (!t) return;
    const ts = Date.now();
    const notice = (text: string) => this.add(s, t, buildNoticeItem({ id: randomUUID(), ts, text, level: "info" }));
    switch (e.type) {
      case "agent_start":
        t.accepted?.();
        clearTimeout(t.fallback);
        t.retry = false;
        t.error = undefined;
        break;
      case "message_start":
        t.text = undefined;
        break;
      case "message_update": {
        const d = object(e.assistantMessageEvent);
        if (d.type === "text_delta" || d.type === "thinking_delta") {
          const kind = d.type === "text_delta" ? "assistant" : "thinking";
          if (t.text?.kind !== kind) {
            const build = kind === "assistant" ? buildAssistantItem : buildThinkingItem;
            t.text = build({ id: randomUUID(), ts, text: "" });
            this.add(s, t, t.text);
          }
          const text = string(d.delta);
          appendItemText(t.text, text);
          this.opt.onStreamChunk(s.id, { model: s.model, text, turnStartedAt: t.startedAt });
        } else if (d.type === "toolcall_end") {
          const call = object(d.toolCall);
          this.tool(s, t, string(call.id), string(call.name), call.arguments);
        }
        break;
      }
      case "message_end": {
        const m = object(e.message);
        if (m.role === "assistant") {
          const model = string(m.provider) + "/" + string(m.model);
          if (m.model && isCliModel(model)) s.model = model;
          if (m.stopReason === "error") t.error = string(m.errorMessage) || "Pi 请求失败";
          if (m.stopReason === "aborted") t.stopping = true;
        }
        break;
      }
      case "tool_execution_start":
        this.tool(s, t, string(e.toolCallId), string(e.toolName), e.args);
        break;
      case "tool_execution_update":
      case "tool_execution_end": {
        const call = this.tool(s, t, string(e.toolCallId), string(e.toolName), e.args);
        piToolResult(call, object(e.partialResult ?? e.result), e.type === "tool_execution_update" ? "running" : e.isError ? "error" : "ok");
        break;
      }
      case "compaction_start":
        clearTimeout(t.fallback);
        t.compacting = true;
        break;
      case "compaction_end":
        t.compacting = false;
        if (e.result && !e.aborted) notice(CLI_COMPACT_TEXT);
        if (!e.willRetry) this.fallback(s, t);
        break;
      case "auto_retry_start":
        clearTimeout(t.fallback);
        t.retry = true;
        break;
      case "auto_retry_end":
        t.retry = false;
        if (!e.success) {
          t.error = string(e.finalError) || t.error;
          this.fallback(s, t);
        }
        break;
      case "agent_end":
        if (e.willRetry !== true) this.fallback(s, t);
        break;
      case "agent_settled":
        this.finish(s, t);
        break;
    }
    s.version++;
  }

  private tool(s: Session, t: Turn, id: string, name: string, input: unknown) {
    const known = t.calls.get(id);
    if (known) return known;
    t.text = undefined;
    const call = buildToolItem({ id: randomUUID(), ts: Date.now(), name, input, status: "running" });
    this.add(s, t, call);
    t.calls.set(id, call);
    return call;
  }

  private fallback(s: Session, t: Turn) {
    clearTimeout(t.fallback);
    t.fallback = setTimeout(async () => {
      if (s.active !== t || !s.rpc || t.retry || t.compacting) return;
      if ([...this.requests.values()].some(r => r.session === s)) return this.fallback(s, t);
      const state = await s.rpc.request("get_state", {}, 2000).catch(() => undefined);
      if (s.active !== t || t.retry || t.compacting) return;
      if (state?.isStreaming || state?.isCompacting || state?.pendingMessageCount) return this.fallback(s, t);
      this.finish(s, t);
    }, 180);
    t.fallback.unref();
  }

  private async refreshStats(s: Session) {
    const rpc = s.rpc, turns = s.turns;
    if (!rpc) return;
    const [stats, disk] = await Promise.all([
      rpc.request("get_session_stats", {}, 3000).catch(() => undefined),
      this.history(s.id).catch(() => undefined),
    ]);
    if (s.rpc !== rpc || s.turns !== turns || s.active) return;
    // Request only entries after the latest disk entry. Asking for the entire
    // tree here would duplicate every image and can exceed the JSONL frame cap.
    const since = string(disk?.entries.at(-1)?.data.id);
    const entries = since ? await rpc.request("get_entries", { since }, 3000).catch(() => undefined) : undefined;
    if (s.rpc !== rpc || s.turns !== turns || s.active) return;
    const leaf = string(entries?.leafId);
    if (leaf) this.leaves.set(s.file, leaf);
    const data = leaf && leaf !== since ? await this.history(s.id).catch(() => undefined) : disk;
    if (s.rpc !== rpc || s.turns !== turns || s.active) return;
    if (data) this.native.set(s.id, { ...this.native.get(s.id), ...data.row });
    const context = object(stats?.contextUsage);
    const window = typeof context.contextWindow === "number" ? context.contextWindow : this.catalog.windows.get(s.model ?? "");
    s.context = data?.row.context ?? (typeof context.tokens === "number" && context.tokens > 0 ? { used: context.tokens } : undefined);
    if (s.context && window) s.context = { ...s.context, window };
    s.version++;
    this.opt.changed();
  }

  private finish(s: Session, t: Turn, error?: string) {
    if (s.active !== t) return;
    clearTimeout(t.fallback);
    clearTimeout(t.abort);
    t.completed = true;
    t.endedAt = s.at = Date.now();
    t.error = t.stopping ? undefined : error || t.error;
    if (t.error) this.add(s, t, buildNoticeItem({ id: randomUUID(), ts: s.at, level: "error", text: t.error }));
    if (t.stopping) this.add(s, t, { id: randomUUID(), ts: s.at, kind: "turn", phase: "aborted" });
    // A native error is itself persisted as a notice. Reserve the ledger's pinned
    // error overlay only for failures that never reached the transcript.
    const reason = t.stopping ? "interrupted" : t.error ? "error" : "end";
    const detail = t.error;
    if (!error && t.error) t.error = undefined;
    s.active = undefined;
    s.version++;
    void this.syncProxyMetadata(s);
    this.cancelRequests(s);
    this.opt.onStreamDone(s.id, { model: s.model });
    this.opt.changed();
    this.opt.ended(s.id, s.turns, reason, detail);
    void this.refreshStats(s);
    this.idle(s);
  }

  async interrupt(id: string) {
    const s = this.sessions.get(id), t = s?.active;
    if (s?.rpc && s.compacting) {
      await this.retire(s);
      return { outcome: "sent" };
    }
    if (!s?.rpc || !t) throw new PiError("turn_changed", "轮次已结束");
    t.stopping = true;
    this.cancelRequests(s);
    if (t.retry) void s.rpc.request("abort_retry").catch(() => {});
    t.abort ??= setTimeout(() => { if (s.active === t) void this.retire(s); }, 6000);
    t.abort.unref();
    await s.rpc.request("abort");
    if (s.active === t) this.fallback(s, t);
    return { outcome: "sent" };
  }

  async compact(row: CliSessionWire, instructions: string | undefined, deadline: number) {
    let s = this.sessions.get(row.nativeId);
    if (!s?.rpc) { await this.resume(row, {}); s = this.sessions.get(row.nativeId); }
    if (!s?.rpc || s.active || s.compacting || s.busy || Date.now() >= deadline) throw new PiError("busy", "Pi 会话正在运行");
    clearTimeout(s.idle);
    s.compacting = true;
    this.opt.changed();
    try {
      await s.rpc.request("compact", { customInstructions: instructions }, Math.max(1, deadline - Date.now()));
      this.leaves.delete(s.file);
      s.version++;
      void this.refreshStats(s);
      return { skipped: false };
    } finally {
      s.compacting = false;
      this.idle(s);
      this.opt.changed();
    }
  }


  private extension(s: Session, rpc: PiRpcClient, e: PiObject, token?: string) {
    const id = string(e.id), title = string(e.title);
    const cancel = () => rpc.respond(id, { cancelled: true });
    if (e.method === "notify") {
      if (s.active) this.add(s, s.active, buildNoticeItem({ id: randomUUID(), ts: Date.now(),
        level: e.notifyType === "error" ? "error" : "info", text: string(e.message) }));
      return;
    }
    if (!["input", "editor", "select", "confirm"].includes(string(e.method))) return;
    if (!this.isLinked() || !s.active || s.active.stopping) return cancel();
    const timeout = Math.min(300_000, typeof e.timeout === "number" && e.timeout > 0 ? Math.floor(e.timeout) : 300_000);
    const wire: CliRequestWire = {
      id: randomUUID(), ref: cliRef("pi", s.id), expiresAt: Date.now() + timeout,
      tool: "Pi", kind: "question", summary: truncateUtf8(title, SUMMARY_MAX),
    };
    let reply: Pending["reply"];
    const guard = title.startsWith(PI_PERMISSION_PREFIX);
    if (guard) {
      if (!token || e.method !== "input" || title !== PI_PERMISSION_PREFIX + token) return cancel();
      let payload: PiObject;
      try { payload = object(JSON.parse(string(e.placeholder))); } catch { return cancel(); }
      const tool = string(payload.tool), input = object(payload.input);
      if (!tool || !string(payload.toolCallId) || !payload.input) return cancel();
      const detail = JSON.stringify(input);
      const key = createHash("sha256").update(JSON.stringify([tool, input])).digest("hex");
      const allowNex = tool === "bash" && this.opt.teamConfig().allowNexInAsk &&
        isSafeAutoApproveNexCommand(string(input.command), s.cwd, this.opt.platform);
      if (allowNex || s.allowed.has(key)) {
        rpc.respond(id, { value: JSON.stringify({ decision: "allow" }) });
        return;
      }
      wire.kind = "permission";
      wire.tool = clipUnits(tool, CLI_LIMITS.requestTool);
      wire.summary = truncateUtf8(string(input.command) || string(input.path) || tool, SUMMARY_MAX);
      wire.detail = clipUnits(detail, CLI_LIMITS.requestDetail);
      wire.always = true;
      reply = args => {
        if (!args) return cancel();
        const { decision, always, message } = args;
        if (decision === "allow" && always && s.allowed.size < 128) s.allowed.add(key);
        rpc.respond(id, { value: JSON.stringify({ decision, always, message }) });
      };
    } else if (e.method === "confirm") {
      wire.kind = "permission";
      wire.detail = clipUnits(string(e.message), CLI_LIMITS.requestDetail);
      reply = args => args ? rpc.respond(id, { confirmed: args.decision === "allow" }) : cancel();
    } else {
      const options = Array.isArray(e.options) ? e.options.map(string) : [];
      const question = clipUnits(title || "Pi", CLI_LIMITS.requestQuestion);
      wire.detail = clipUnits(string(e.placeholder ?? e.prefill), CLI_LIMITS.requestDetail);
      if (options.length) wire.options = options;
      wire.questions = [{ question, options: options.map(label => ({ label })), allowOther: !options.length }];
      reply = args => {
        const answer = args?.answers?.[question] ?? Object.values(args?.answers ?? {})[0] ?? args?.message;
        if (!answer || args?.decision !== "allow" || (options.length && !options.includes(answer))) return cancel();
        rpc.respond(id, { value: answer });
      };
    }
    let count = 0;
    for (const pending of this.requests.values()) {
      if (pending.session === s && ++count >= CLI_LIMITS.requestsPerSession) return cancel();
    }
    if (!parseDeviceCliMessage({ type: "cli.request", ...wire })) return cancel();
    const timer = setTimeout(() => this.resolve(wire.id, "timeout"), timeout);
    timer.unref();
    this.requests.set(wire.id, { session: s, wire, timer, guard, reply });
    s.active.accepted?.();
    this.opt.changed();
    this.opt.emit({ type: "cli.request", ...wire });
  }

  private resolve(id: string, by: CliRequestResolvedBy, args?: CliOpArgs["answer"]) {
    const pending = this.requests.get(id);
    if (!pending) return;
    clearTimeout(pending.timer);
    this.requests.delete(id);
    pending.reply(args);
    this.opt.emit({ type: "cli.request.resolved", id, by });
    this.opt.changed();
  }

  private cancelRequests(s: Session) {
    for (const [id, r] of this.requests) if (r.session === s) this.resolve(id, "gone");
  }

  async answer(args: CliOpArgs["answer"]) {
    const pending = this.requests.get(args.id);
    if (!pending) throw new PiError("not_found", "此请求已关闭");
    this.resolve(args.id, "nexbot", args);
    // Generic Pi dialogs can only cancel or decline. Core forwards their guidance once.
    const needsGuidance = !pending.guard && args.decision === "deny" && args.message;
    return { outcome: needsGuidance ? "denied_without_reason" : "ok" };
  }

  private isLinked() { return this.linked && (this.opt.linked ? this.opt.linked() : true); }

  get pendingRequestCount() { return this.requests.size; }

  ownedPids(): ReadonlySet<number> {
    const pids = new Set<number>();
    for (const proc of this.processes) if (proc.pid) pids.add(proc.pid);
    return pids;
  }

  async refreshWritersNow() {
    if (this.disposed) return;
    await this.refreshWriters();
  }

  resolveAllAsGoneIds(): string[] {
    const ids = [...this.requests.keys()];
    for (const id of ids) this.resolve(id, "gone");
    return ids;
  }

  clearRequestsForScopeSwitch() {
    for (const [id, pending] of this.requests) {
      this.requests.delete(id);
      clearTimeout(pending.timer);
      pending.reply(undefined);
    }
    this.opt.changed();
  }

  unlink() {
    this.linked = false;
    for (const id of this.requests.keys()) this.resolve(id, "gone");
  }

  relink() { this.linked = true; }
  hasRequest(id: string) { return this.requests.has(id); }
  hasManagedSession(id: string) { return this.sessions.has(id); }
  isManagedWorker(id: string) { return this.sessions.get(id)?.worker === true; }

  private getStdioProxy(): StdioProxyClient | undefined {
    const p = this.opt.stdioProxy;
    return typeof p === "function" ? p() : p;
  }

  /** True when this Pi session runs in a detached proxy with no open local approval/dialog request. */
  canSurviveHandoff(id: string): boolean {
    if (this.disposed || !this.getStdioProxy()?.isConnected()) return false;
    const s = this.sessions.get(id);
    if (!s || !s.rpc?.isProxied || s.closing || s.busy || s.compacting) return false;
    if ([...this.requests.values()].some((r) => r.session === s)) return false;
    return true;
  }

  private proxyMetadataFor(s: Session): Record<string, unknown> {
    const active = s.active;
    return {
      sessionId: s.id,
      cwd: s.cwd,
      file: s.file,
      worker: s.worker,
      ...(s.workerSpace ? { workerSpace: true } : {}),
      settings: s.settings,
      persisted: Boolean(s.persisted),
      allowed: [...s.allowed],
      turns: s.turns,
      ...(s.model ? { model: s.model } : {}),
      ...(s.effort ? { effort: s.effort } : {}),
      ...(s.title ? { title: s.title } : {}),
      ...(s.forkOf ? { forkOf: s.forkOf } : {}),
      guarded: Boolean(s.guarded),
      ...(s.guardToken ? { guardToken: s.guardToken } : {}),
      sequence: s.rpc?.currentSequence ?? 0,
      activeTurn: active ? {
        baseUnit: active.baseUnit,
        nextSlot: active.nextSlot,
        startedAt: active.startedAt,
        stopping: active.stopping,
        retry: Boolean(active.retry),
        compacting: Boolean(active.compacting),
        items: active.items,
        callIds: [...active.calls.entries()].map(([callId, item]) => [callId, item.id]),
      } : null,
    };
  }

  private syncProxyMetadata(s: Session): Promise<void> {
    if (!s.rpc?.isProxied) return Promise.resolve();
    return s.rpc.updateMetadata(this.proxyMetadataFor(s));
  }

  /**
   * Detaches all proxied Pi processes without killing them so running turns
   * continue seamlessly across hot-updates. Non-proxied Pi children are closed normally.
   */
  async detachForHandoff() {
    if (this.disposed) return;
    this.disposed = true;
    const sessions = [...this.sessions.values()];
    await Promise.allSettled(sessions.filter(s => s.rpc?.isProxied).map(s => this.syncProxyMetadata(s)));
    for (const s of sessions) {
      clearTimeout(s.idle);
      clearTimeout(s.active?.fallback);
      clearTimeout(s.active?.abort);
      this.cancelRequests(s);
    }
    const procs = [...this.processes];
    this.processes.clear();
    this.sessions.clear();
    this.pages.clear();
    await Promise.allSettled([
      ...procs.map(rpc => (rpc.isProxied ? rpc.detach() : rpc.close())),
      this.catalog.close(),
    ]);
  }

  /** Reclaims live (or recently exited with unread output) proxied Pi sessions after daemon boot. */
  async reclaim() {
    const proxy = this.getStdioProxy();
    if (this.disposed || !proxy?.isConnected()) return;
    const summaries = await proxy.list("pi").catch(() => []);
    let reclaimedAny = false;
    for (const summary of summaries) {
      const meta = object(summary.metadata);
      const id = string(meta.sessionId);
      if (!id || this.sessions.has(id)) {
        if (!id && !summary.exited) void proxy.killProc(summary.id, 500).catch(() => {});
        continue;
      }
      const cwd = string(meta.cwd) || this.opt.dir;
      const file = string(meta.file);
      const workerSpace = meta.workerSpace === true;
      if (workerSpace && path.dirname(path.dirname(file)) !== path.join(this.workerDir, "sessions")) continue;
      const worker = workerSpace || meta.worker === true;
      const settings = object(meta.settings) as CliLaunchOptions;
      const s = this.session(id, cwd, file, worker, settings);
      if (workerSpace) s.workerSpace = true;
      s.persisted = meta.persisted === true || Boolean(file);
      s.turns = typeof meta.turns === "number" && Number.isFinite(meta.turns) ? meta.turns : 0;
      s.model = string(meta.model) || undefined;
      s.effort = string(meta.effort) || undefined;
      s.title = string(meta.title) || undefined;
      s.forkOf = string(meta.forkOf) || undefined;
      s.guarded = meta.guarded === true;
      s.guardToken = string(meta.guardToken) || undefined;
      if (Array.isArray(meta.allowed)) {
        for (const entry of meta.allowed) if (typeof entry === "string") s.allowed.add(entry);
      }

      const activeMeta = meta.activeTurn && typeof meta.activeTurn === "object" ? object(meta.activeTurn) : null;
      if (activeMeta) {
        const rawItems = Array.isArray(activeMeta.items) ? (activeMeta.items as CliItem[]) : [];
        const calls = new Map<string, ToolItem>();
        const toolById = new Map<string, ToolItem>();
        let text: Turn["text"];
        for (const item of rawItems) {
          if (item.kind === "tool") toolById.set(item.id, item);
          if (item.kind === "assistant" || item.kind === "thinking") text = item;
          else text = undefined;
        }
        if (Array.isArray(activeMeta.callIds)) {
          for (const pair of activeMeta.callIds) {
            if (Array.isArray(pair) && typeof pair[0] === "string" && typeof pair[1] === "string") {
              const found = toolById.get(pair[1]);
              if (found) calls.set(pair[0], found);
            }
          }
        }
        const turn: Turn = {
          baseUnit: typeof activeMeta.baseUnit === "number" ? activeMeta.baseUnit : -1,
          nextSlot: typeof activeMeta.nextSlot === "number" ? activeMeta.nextSlot : rawItems.length,
          startedAt: typeof activeMeta.startedAt === "number" ? activeMeta.startedAt : Date.now(),
          items: [...rawItems],
          stopping: activeMeta.stopping === true,
          completed: false,
          calls,
          text,
          retry: activeMeta.retry === true,
          compacting: activeMeta.compacting === true,
        };
        s.active = turn;
        s.tails.push(turn);
      }

      const guarded = Boolean(s.guarded);
      const token = s.guardToken;
      let rpc!: PiRpcClient;
      let notifiedExit = false;
      const onEvent = (e: PiObject) => {
        if (s.rpc !== rpc) return;
        if (e.type === "extension_ui_request") {
          if (guarded && token && e.method === "notify" && e.message === PI_GUARD_READY + token) return;
          this.extension(s, rpc, e, guarded ? token : undefined);
        } else this.event(s, e);
      };
      const onLost = (error: Error) => {
        this.processes.delete(rpc);
        if (!notifiedExit && rpc.pid !== undefined) {
          notifiedExit = true;
          this.opt.onProcessExited?.(rpc.pid);
        }
        if (s.rpc !== rpc) return;
        void rpc.close();
        s.rpc = undefined;
        this.cancelRequests(s);
        if (s.active) this.finish(s, s.active, error.message);
      };
      rpc = PiRpcClient.createAttached(
        proxy,
        summary,
        { sequence: typeof meta.sequence === "number" ? meta.sequence : 0 },
        onEvent,
        onLost,
      );
      this.processes.add(rpc);
      s.rpc = rpc;
      this.sessions.set(id, s);
      try {
        await rpc.startAttach();
        if (s.active && s.rpc === rpc) {
          const activeTurn = s.active;
          void rpc.request("get_state", {}, 3000).then((state) => {
            if (s.rpc !== rpc || s.active !== activeTurn || activeTurn.retry || activeTurn.compacting) return;
            if (!state.isStreaming && !state.isCompacting && !state.pendingMessageCount) {
              this.fallback(s, activeTurn);
            }
          }).catch(() => {});
        } else if (!s.active && s.rpc === rpc) {
          this.idle(s);
        }
        reclaimedAny = true;
      } catch {
        this.processes.delete(rpc);
        this.sessions.delete(id);
      }
    }
    if (reclaimedAny) this.opt.changed();
  }

  private idle(s: Session) {
    clearTimeout(s.idle);
    if (!s.rpc || this.disposed) return;
    s.idle = setTimeout(() => {
      if (!s.active && !s.busy && !s.compacting) void this.retire(s);
    }, s.worker ? 3600_000 : 300_000);
    s.idle.unref();
  }

  private async retire(s: Session) {
    if (s.closing) return s.closing;
    clearTimeout(s.idle);
    this.cancelRequests(s);
    const rpc = s.rpc;
    s.rpc = undefined;
    s.closing = (async () => {
      await rpc?.close();
      if (s.active) this.finish(s, s.active, "Pi 已停止");
      this.leaves.delete(s.file);
    })().finally(() => { s.closing = undefined; });
    return s.closing;
  }

  async stopSession(id: string) {
    const s = this.sessions.get(id);
    if (!s) return false;
    if (s.active) s.active.stopping = true;
    await this.retire(s);
    const data = await this.history(id).catch(() => undefined);
    if (data) this.native.set(id, { ...this.native.get(id), ...data.row, ...(s.forkOf ? { forkOf: s.forkOf } : {}) });
    this.leaves.delete(s.file);
    this.sessions.delete(id);
    this.pages.delete(id);
    this.opt.changed();
    return true;
  }

  async archiveSession(id: string, archived: boolean) {
    if (this.sessions.get(id)?.active) throw new PiError("busy", "Pi 会话正在运行");
    await this.stopSession(id);
    const row = this.native.get(id);
    if (!row) throw new PiError("not_found", "未找到 Pi 会话");
    this.opt.store.setArchived(cliRef("pi", id), archived);
    row.archived = archived;
    this.opt.changed();
  }

  async deleteSession(id: string) {
    if (this.sessions.get(id)?.active) throw new PiError("busy", "Pi 会话正在运行");
    await this.stopSession(id);
    const row = await this.available(id);
    if (!row) throw new PiError("not_found", "未找到 Pi 会话");
    await checkPiPath(await this.historyDir(row.workerSpace), row.transcript, row.workerSpace);
    await unlink(row.transcript);
    this.opt.store.setArchived(cliRef("pi", id), false);
    this.native.delete(id);
    this.pages.delete(id);
    this.scanNumber++;
    this.opt.changed();
  }

  async close() {
    if (this.disposed) return;
    this.disposed = true;
    const sessions = [...this.sessions.values()];
    await Promise.all([...sessions.map(s => this.retire(s)), ...[...this.processes].map(rpc => rpc.close()), this.catalog.close()]);
    this.sessions.clear();
    this.pages.clear();
  }
}
