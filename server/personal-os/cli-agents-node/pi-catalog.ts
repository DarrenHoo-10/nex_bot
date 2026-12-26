import { readFile, stat } from "node:fs/promises";
import path from "node:path";
import {
  CLI_EFFORTS, CLI_MODEL_LIMITS, SKILL_LIMIT, isCliEffort, isCliModel, parseCliModelCatalog, skillCommandName,
  type CliModelCatalog, type CliModelOption, type SkillCatalog, type SkillOption,
} from "../../../shared/cli-agents.ts";
import { writeFileAtomicIfChanged } from "../../atomic.ts";
import { execCli } from "../../procs.ts";
import { PiRpcClient, list, object, string, type PiObject } from "./pi-rpc.ts";

const labels = new Map(Object.entries({
  anthropic: "Anthropic", openai: "OpenAI", google: "Google", deepseek: "DeepSeek", "openai-codex": "OpenAI Codex",
}));

async function config(file: string) {
  try {
    if ((await stat(file)).size > 4 * 1024 * 1024) return {};
    return object(JSON.parse(await readFile(file, "utf8")));
  } catch { return {}; }
}

export function piCommands(data: PiObject): SkillCatalog {
  const skills: SkillOption[] = [], commands: SkillOption[] = [];
  for (const c of list(data.commands)) {
    const name = string(c.name);
    const rows = c.source === "skill" ? skills : commands;
    if (rows.length < SKILL_LIMIT && skillCommandName.test(name)) rows.push({ name, description: string(c.description).slice(0, 300) });
  }
  return { skills, commands };
}

export function piModels(models: PiObject[], providers: PiObject, auth: PiObject, settings: PiObject, windows: Map<string, number>) {
  const rows: CliModelOption[] = [];
  const current = `${string(settings.defaultProvider)}/${string(settings.defaultModel)}`;
  for (const m of models) {
    const provider = string(m.provider), id = provider + "/" + string(m.id);
    if (!isCliModel(id) || !m.id) continue;
    const plan = object(auth[provider]).type === "oauth";
    if (typeof m.contextWindow === "number" && m.contextWindow > 0) windows.set(id, m.contextWindow);
    rows.push({
      id, label: string(m.name) || string(m.id), provider,
      providerLabel: string(object(providers[provider]).name) || labels.get(provider) || provider,
      providerKind: plan ? "plan" : "api", providerBadge: plan ? "订阅" : "API",
      efforts: m.reasoning ? CLI_EFFORTS.pi.filter(level => object(m.thinkingLevelMap)[level] !== null) : [],
    });
  }
  if (rows.length > CLI_MODEL_LIMITS.models) {
    const preferred = new Set([current, ...Object.keys(providers).flatMap(p => list(object(providers[p]).models).map(m => p + "/" + string(m.id)))]);
    rows.sort((a, b) => Number(preferred.has(b.id)) - Number(preferred.has(a.id)));
  }
  return parseCliModelCatalog({ models: rows.slice(0, CLI_MODEL_LIMITS.models), current: settings.defaultModel ? current : undefined,
    currentEffort: isCliEffort("pi", settings.defaultThinkingLevel) ? settings.defaultThinkingLevel : undefined }) ?? { models: [] };
}

export function piOutput(executable: string, args: string[], env: NodeJS.ProcessEnv, timeout: number): Promise<string> {
  return new Promise((resolve, reject) => {
    execCli(executable, args, { env, timeout, maxBuffer: 2 * 1024 * 1024 }, (err, stdout) => err ? reject(err) : resolve(stdout));
  });
}

export function parsePiModelList(text: string): PiObject[] {
  const rows: PiObject[] = [];
  for (const line of text.split("\n")) {
    const [provider, id, context, , thinking] = line.trim().split(/\s+/);
    if (thinking !== "yes" && thinking !== "no") continue;
    const match = /^(\d+(?:\.\d+)?)([KM]?)$/i.exec(context);
    const suffix = match?.[2].toUpperCase();
    const size = match ? Math.round(Number(match[1]) * (suffix === "M" ? 1_000_000 : suffix === "K" ? 1000 : 1)) : 0;
    rows.push({ provider, id, reasoning: thinking === "yes", ...(Number.isSafeInteger(size) && size > 0 ? { contextWindow: size } : {}) });
  }
  return rows;
}

export class PiCatalog {
  readonly windows = new Map<string, number>();
  private cache?: { key: string; expires: number; value: CliModelCatalog };
  private loading?: Promise<CliModelCatalog>;
  private cold?: PiRpcClient;
  private closed = false;
  private modelConfigStamp?: string;

  constructor(private readonly dir: string, private readonly file: string,
    private readonly command: () => Promise<{ executable: string; env: NodeJS.ProcessEnv }>) {}

  // Discovery also runs when Pi is not installed. Local metadata suffices for
  // historical context windows without spawning a process or reading auth.
  async readWindows() {
    const modelsFile = path.join(this.dir, "models.json");
    const stamp = await stat(modelsFile).then(s => s.mtimeMs + ":" + s.size, () => "");
    if (this.modelConfigStamp === stamp) return;
    if (this.modelConfigStamp === undefined) {
      const disk = await config(this.file);
      if (string(disk.key).startsWith("[" + JSON.stringify(this.dir) + ",")) {
        for (const [id, size] of Object.entries(object(disk.windows))) if (typeof size === "number") this.windows.set(id, size);
      }
    }
    this.modelConfigStamp = stamp;
    for (const [provider, spec] of Object.entries(object((await config(modelsFile)).providers))) {
      for (const m of list(object(spec).models)) {
        if (m.id && typeof m.contextWindow === "number") this.windows.set(provider + "/" + m.id, m.contextWindow);
      }
    }
  }

  async close() {
    this.closed = true;
    await this.cold?.close();
  }

  models(active?: PiRpcClient, deadline = Date.now() + 20_000) {
    return this.loading ??= this.load(active, deadline).finally(() => { this.loading = undefined; });
  }

  private async load(active: PiRpcClient | undefined, deadline: number) {
    const files = ["models.json", "auth.json", "settings.json", "models-store.json"].map(f => path.join(this.dir, f));
    const key = JSON.stringify([this.dir, ...await Promise.all(files.map(f => stat(f).then(s => [s.mtimeMs, s.size], () => null)))]);
    if (this.cache?.key === key && Date.now() < this.cache.expires) return this.cache.value;
    const disk = await config(this.file);
    const known = disk.key === key ? parseCliModelCatalog(disk.value) : null;
    if (known) {
      for (const [id, size] of Object.entries(object(disk.windows))) if (typeof size === "number") this.windows.set(id, size);
      if (Number(disk.savedAt) + 60_000 > Date.now()) return known;
    }
    const timeout = (max: number) => Math.max(1, Math.min(max, deadline - Date.now() - 250));
    try {
      const [models, auth, settings] = await Promise.all(files.slice(0, 3).map(config));
      const rows = await this.fetch(active, timeout);
      const value = piModels(rows, object(models.providers), auth, settings, this.windows);
      this.cache = { key, expires: Date.now() + 60_000, value };
      // Never persist raw provider configuration, RPC models (headers) or credentials.
      try {
        writeFileAtomicIfChanged(this.file, JSON.stringify({ key, savedAt: Date.now(), value, windows: Object.fromEntries(this.windows) }), { mode: 0o600 });
      } catch { /* read-only data directory */ }
      return value;
    } catch (error) {
      if (known) return known;
      throw error;
    }
  }

  private async fetch(active: PiRpcClient | undefined, timeout: (ms: number) => number) {
    if (active) {
      try { return list((await active.request("get_available_models", {}, timeout(4000))).models); } catch { /* cold probe */ }
    }
    const { executable, env } = await this.command();
    if (this.closed) throw new Error("Pi 已关闭");
    try {
      const rpc = this.cold = new PiRpcClient(executable, ["--mode", "rpc", "--no-session", "--offline"], process.cwd(), env,
        e => { if (e.type === "extension_ui_request") rpc.respond(string(e.id), { cancelled: true }); }, () => {});
      return list((await rpc.request("get_available_models", {}, timeout(8000))).models);
    } catch (error) {
      if (this.closed) throw error;
      const text = await piOutput(executable, ["--list-models"], env, timeout(5000));
      const rows = parsePiModelList(text);
      if (!rows.length) throw error;
      return rows;
    } finally {
      await this.cold?.close();
      this.cold = undefined;
    }
  }
}
