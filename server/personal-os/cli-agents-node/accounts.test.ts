import { existsSync, linkSync, mkdtempSync, mkdirSync, readFileSync, renameSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { CLI_ACCOUNT_LIMITS, type CliSessionWire } from "../../../shared/cli-agents.ts";
import { removeApiFiles } from "./account-api.ts";
import { createAccountQuotaProbe } from "./account-quota.ts";
import {
  AccountConfigError,
  CLAUDE_STRIP_ENV_VARS,
  CliAccountManager,
  HOST_AUTH_STRIP_ENV_VARS,
  assignEnvVars,
  stripEnvVars,
  type ResolvedAccount,
} from "./accounts.ts";
import {
  AGY_LEGACY_TOKEN_FILE,
  probeAgyUsage,
  readAgyTokenFile,
  type AgyExecFn,
  type AgyUsageProbeResult,
  type ProbeAgyUsageOptions,
} from "./agy-profile.ts";
import type { AgyAccountTarget, AgyRuntime } from "./agy.ts";
import { prepareAgyResume, resolveAgyResumeAccount } from "./bridge.ts";
import type { CodexDaemons } from "./codex-daemon.ts";
import type { SessionDiscovery } from "./discovery.ts";
import { createDefaultHarnessDrivers, type HarnessDriverHost } from "./harness-drivers.ts";
import { CliLocalStore } from "./local-store.ts";
import type { ZcodeRuntime } from "./zcode-runtime.ts";

let root: string;
let store: CliLocalStore;

beforeEach(() => {
  root = mkdtempSync(path.join(os.tmpdir(), "cli-accounts-test-"));
  store = new CliLocalStore(path.join(root, "local.db"));
});

afterEach(() => {
  store.close();
  rmSync(root, { recursive: true, force: true });
});

describe("cli account env isolation and config serialization", () => {
  it("strips CLAUDE_CODE_OAUTH_TOKEN and other host auth vars case-insensitively on Windows", () => {
    expect(HOST_AUTH_STRIP_ENV_VARS).toContain("CLAUDE_CODE_OAUTH_TOKEN");
    expect(CLAUDE_STRIP_ENV_VARS).toContain("CLAUDECODE");

    const env: NodeJS.ProcessEnv = {
      Claude_Code_OAuth_Token: "secret",
      anthropic_api_key: "sk-ant",
      CLAUDECODE: "1",
      KEEP_ME: "ok",
    };
    stripEnvVars(env, [...CLAUDE_STRIP_ENV_VARS, ...HOST_AUTH_STRIP_ENV_VARS], "win32");
    expect(env).toEqual({ KEEP_ME: "ok" });

    assignEnvVars(env, { CLAUDE_CONFIG_DIR: "C:\\a" }, "win32");
    env.claude_config_dir = "C:\\stale";
    assignEnvVars(env, { CLAUDE_CONFIG_DIR: "C:\\b" }, "win32");
    expect(env.CLAUDE_CONFIG_DIR).toBe("C:\\b");
    expect(env.claude_config_dir).toBeUndefined();
  });

  it("serializes concurrent upserts targeting the same directory", async () => {
    const dir = path.join(root, "claude-work");
    mkdirSync(dir, { recursive: true });
    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      findCli: async () => null,
    });

    const results = await Promise.allSettled([
      manager.upsert({ engine: "claude", name: "Work A", configDir: dir }),
      manager.upsert({ engine: "claude", name: "Work B", configDir: dir }),
    ]);
    const fulfilled = results.filter((r) => r.status === "fulfilled");
    const rejected = results.filter((r) => r.status === "rejected");
    expect(fulfilled).toHaveLength(1);
    expect(rejected).toHaveLength(1);
  });

  it("re-checks canonical directory and rejects symlinked credential files in prepareForUse", async () => {
    const dirA = path.join(root, "claude-a");
    const dirB = path.join(root, "claude-b");
    mkdirSync(dirA, { recursive: true });
    mkdirSync(dirB, { recursive: true });
    writeFileSync(path.join(dirA, ".credentials.json"), "{}");

    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      findCli: async () => null,
    });
    const accA = await manager.upsert({ engine: "claude", name: "A", configDir: dirA });
    const accB = await manager.upsert({ engine: "claude", name: "B", configDir: dirB });
    expect(accA.id).not.toBe(accB.id);

    let linked = false;
    try {
      symlinkSync(path.join(dirA, ".credentials.json"), path.join(dirB, ".credentials.json"));
      linked = true;
    } catch {
      // Unprivileged Windows environments without Developer Mode cannot create file symlinks.
    }
    if (linked) {
      const resolvedB = manager.resolveById(accB.id, "claude")!;
      await expect(manager.prepareForUse(resolvedB)).rejects.toThrow(/符号链接/);
    }
  });

  it("serves session account bindings from the in-memory map", () => {
    store.setSessionAccount("claude:s1", "acc_1");
    expect(store.getSessionAccount("claude:s1")).toBe("acc_1");
    expect(store.getSessionAccount("claude:missing")).toBeNull();
  });

  it("does not overwrite newer status with stale in-flight probe results", async () => {
    const dir = path.join(root, "claude-p");
    mkdirSync(dir, { recursive: true });
    let releaseSlow: (() => void) | null = null;
    let slowStarted: (() => void) | null = null;
    const waitSlowStarted = new Promise<void>((resolve) => { slowStarted = resolve; });
    let calls = 0;
    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      findCli: async () => {
        calls += 1;
        if (calls === 2) {
          slowStarted?.();
          await new Promise<void>((resolve) => { releaseSlow = resolve; });
        }
        return null;
      },
    });
    const acc = await manager.upsert({ engine: "claude", name: "P", configDir: dir });
    const resolved = manager.resolveById(acc.id, "claude")!;
    // Start a slow probe while account has no credentials (would resolve to "unauth").
    const slowProbe = manager.probeOne(resolved, false, true);
    await waitSlowStarted;
    // Meanwhile mark the account logged in ("ok"), bumping its per-account version.
    manager.markStatus(acc.id, "ok");
    expect(manager.listViews().find((v) => v.id === acc.id)?.status).toBe("ok");
    // Release the stale probe and verify it cannot overwrite "ok" with "unauth".
    (releaseSlow as (() => void) | null)?.();
    await slowProbe;
    expect(calls).toBe(2);
    expect(manager.listViews().find((v) => v.id === acc.id)?.status).toBe("ok");
  });

  it("reports ambiguous in matchByConfigDirStrict when a custom shared-home Codex account shares the default dir", async () => {
    const defaultCodex = path.join(root, ".codex");
    const shadowDir = path.join(root, "codex-work");
    mkdirSync(defaultCodex, { recursive: true });
    mkdirSync(shadowDir, { recursive: true });
    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      env: {},
      findCli: async () => null,
    });
    expect(manager.matchByConfigDirStrict("codex", defaultCodex).kind).toBe("unique");
    await manager.upsert({ engine: "codex", name: "Work", configDir: shadowDir, sharedHome: true });
    const strict = manager.matchByConfigDirStrict("codex", defaultCodex);
    expect(strict.kind).toBe("ambiguous");
    if (strict.kind === "ambiguous") expect(strict.accounts).toHaveLength(2);
  });
});

describe("API accounts", () => {
  const KEY = "sk-synthetic-000000000abcd";
  const manager = (extra: Partial<ConstructorParameters<typeof CliAccountManager>[0]> = {}) => new CliAccountManager({
    store, dataDir: path.join(root, "data"), homedir: root, env: {}, findCli: async () => null, systemProxy: async () => ({}),
    checkApi: async () => ({ ok: true, models: ["glm-5"] }), ...extra,
  });

  it("keeps the key in one private file and out of the view and the database", async () => {
    const accounts = manager();
    const view = await accounts.upsert({ engine: "claude", name: "GLM", team: true, api: { baseUrl: "https://glm.example.com", key: KEY, model: "glm-5" } });
    expect(view).toMatchObject({ status: "ok", team: true, api: { baseUrl: "https://glm.example.com", keyHint: "abcd", model: "glm-5" } });
    expect(JSON.stringify([accounts.listViews(), store.listAccounts()])).not.toContain(KEY);
    expect(accounts.apiModels(accounts.resolveById(view.id, "claude")!)).toEqual(["glm-5"]);

    const { env, dir } = accounts.claudeLaunchSettings(accounts.resolveById(view.id, "claude")!)!;
    expect(env).toMatchObject({
      ANTHROPIC_BASE_URL: "https://glm.example.com", ANTHROPIC_AUTH_TOKEN: KEY, ANTHROPIC_API_KEY: "",
      ANTHROPIC_CUSTOM_HEADERS: `x-api-key: ${KEY}`, ANTHROPIC_MODEL: "glm-5", ANTHROPIC_DEFAULT_HAIKU_MODEL: "glm-5",
    });

    // An omitted key keeps the saved one, and removing the account removes it.
    await accounts.upsert({ id: view.id, engine: "claude", name: "GLM 2", api: { baseUrl: "https://new.example.com" } });
    expect(accounts.claudeLaunchSettings(accounts.resolveById(view.id, "claude")!)!.env).toMatchObject({ ANTHROPIC_BASE_URL: "https://new.example.com", ANTHROPIC_AUTH_TOKEN: KEY });
    await accounts.remove(view.id);
    expect(existsSync(path.join(dir, "api.json"))).toBe(false);
  });

  it("works in the default folder without claiming the sign-in's chats", async () => {
    const accounts = manager();
    const { id } = await accounts.upsert({ engine: "claude", name: "cc", api: { baseUrl: "https://a.example.com", key: KEY } });
    await accounts.upsert({ engine: "claude", name: "cc2", api: { baseUrl: "https://b.example.com", key: KEY } });
    const resolved = accounts.resolveById(id, "claude")!;
    expect(resolved.continuationKey).toBe(accounts.resolveById(undefined, "claude")!.continuationKey);
    expect(accounts.matchByConfigDirStrict("claude", path.join(root, ".claude"))).toMatchObject({ kind: "unique", account: { row: { builtIn: true } } });
  });

  it("gives Codex its key in the account's own home and only moves the built-in provider's address", async () => {
    const accounts = manager();
    const { id } = await accounts.upsert({ engine: "codex", name: "cx", api: { baseUrl: "https://c.example.com/v1", key: KEY } });
    const resolved = accounts.resolveById(id, "codex")!;
    expect(JSON.parse(readFileSync(path.join(resolved.effectiveDir, "auth.json"), "utf8"))).toEqual({ auth_mode: "apikey", OPENAI_API_KEY: KEY });
    const args = accounts.extraLaunchArgs(resolved);
    expect(args).toEqual(expect.arrayContaining(['openai_base_url="https://c.example.com/v1"', 'model_provider="openai"']));
    expect(args.join(" ")).not.toContain(KEY);
    expect(accounts.matchByConfigDirStrict("codex", path.join(root, ".codex")).kind).toBe("unique");
    await accounts.remove(id);
    expect(existsSync(path.join(resolved.effectiveDir, "auth.json"))).toBe(false);
  });

  it("warns about a refused key without marking the account signed out", async () => {
    const view = await manager({ checkApi: async () => ({ ok: false, models: [] }) })
      .upsert({ engine: "claude", name: "cc", api: { baseUrl: "https://a.example.com", key: KEY } });
    expect(view).toMatchObject({ status: "unknown", statusDetail: "密钥被拒绝" });
  });

  it("imports chosen aliases once and never returns their keys", async () => {
    const accounts = manager({ readShell: async () => ({
      aliases: `alias cc='API_TIMEOUT_MS=1 ANTHROPIC_BASE_URL=https://a.example.com ANTHROPIC_AUTH_TOKEN=${KEY} claude'`, functions: "", env: {},
    }) });
    await accounts.upsert({ engine: "claude", name: "CC", api: { baseUrl: "https://other.example.com", key: "sk-other-00000000" } });
    const [found] = await accounts.scanShell();
    expect(found).toMatchObject({ name: "cc", keyHint: "abcd", added: false });
    const saved = await accounts.importShell([found!.id]);
    const imported = saved.find((entry) => entry.name === "cc 2")!;
    expect(JSON.stringify([found, saved])).not.toContain(KEY);
    const { env } = accounts.claudeLaunchSettings(accounts.resolveById(imported.id, "claude")!)!;
    expect(env).toMatchObject({ API_TIMEOUT_MS: "1", ANTHROPIC_AUTH_TOKEN: KEY });
    expect(env).not.toHaveProperty("ANTHROPIC_CUSTOM_HEADERS");
    expect((await accounts.scanShell())[0]!.added).toBe(true);
    expect(await accounts.importShell([found!.id])).toHaveLength(saved.length);
  });

  it("cleans stale Claude launch settings on key/baseUrl edit while preserving active files and api.json", async () => {
    const accounts = manager();
    const view = await accounts.upsert({ engine: "claude", name: "GLM", api: { baseUrl: "https://glm.example.com", key: KEY } });
    const { dir } = accounts.claudeLaunchSettings(accounts.resolveById(view.id, "claude")!)!;
    const staleObserver = path.join(dir, "claude-deadbeef.json");
    const staleLaunch = path.join(dir, "claude-launch-1234567890abcdef.json");
    const activeObserver = path.join(dir, "claude-cafebabe.json");
    writeFileSync(staleObserver, "{}");
    writeFileSync(staleLaunch, "{}");
    writeFileSync(activeObserver, "{}");

    await accounts.upsert(
      { id: view.id, engine: "claude", name: "GLM", api: { baseUrl: "https://glm-new.example.com", key: "sk-synthetic-new0000009999" } },
      { activeLaunchFiles: () => new Set([activeObserver]) },
    );
    expect(existsSync(path.join(dir, "api.json"))).toBe(true);
    expect(existsSync(activeObserver)).toBe(true);
    expect(existsSync(staleObserver)).toBe(false);
    expect(existsSync(staleLaunch)).toBe(false);
  });

  it("restores savedSecret in api.json if editing an existing API account fails before DB commit", async () => {
    const accounts = manager();
    const view = await accounts.upsert({ engine: "claude", name: "GLM", api: { baseUrl: "https://glm.example.com", key: KEY } });
    const spy = vi.spyOn(store, "upsertAccount").mockImplementationOnce(() => {
      throw new Error("sqlite busy");
    });
    await expect(accounts.upsert({
      id: view.id,
      engine: "claude",
      name: "GLM",
      api: { baseUrl: "https://glm2.example.com", key: "sk-synthetic-rotated-key" },
    })).rejects.toThrow("sqlite busy");
    spy.mockRestore();

    const { env } = accounts.claudeLaunchSettings(accounts.resolveById(view.id, "claude")!)!;
    expect(env.ANTHROPIC_AUTH_TOKEN).toBe(KEY);
  });

  it("omits -c model=... from Codex extraLaunchArgs when an explicit model is already passed", async () => {
    const accounts = manager();
    const { id } = await accounts.upsert({ engine: "codex", name: "cx", api: { baseUrl: "https://c.example.com/v1", key: KEY, model: "gpt-default" } });
    const resolved = accounts.resolveById(id, "codex")!;
    expect(accounts.extraLaunchArgs(resolved)).toContain('model="gpt-default"');
    expect(accounts.extraLaunchArgs(resolved, { omitModel: true })).not.toContain('model="gpt-default"');
    expect(accounts.extraLaunchArgs(resolved, { omitModel: true })).toContain('openai_base_url="https://c.example.com/v1"');
  });

  it("pre-checks capacity and syncs snapshot on partial importShell failure", async () => {
    const badPath = path.join(root, "not-a-dir");
    writeFileSync(badPath, "file");
    const onChanged = vi.fn();
    const accounts = manager({
      onChanged,
      readShell: async () => ({
        aliases: [
          `alias good='ANTHROPIC_BASE_URL=https://good.example.com ANTHROPIC_AUTH_TOKEN=${KEY} claude'`,
          `alias bad='CLAUDE_CONFIG_DIR=${badPath} ANTHROPIC_BASE_URL=https://bad.example.com ANTHROPIC_AUTH_TOKEN=sk-synthetic-bad0000001 claude'`,
        ].join("\n"),
        functions: "",
        env: {},
      }),
    });
    const scanned = await accounts.scanShell();
    expect(scanned).toHaveLength(2);
    onChanged.mockClear();
    await expect(accounts.importShell(scanned.map((entry) => entry.id))).rejects.toThrow(/已导入 1 个，1 个失败/);
    expect(onChanged).toHaveBeenCalled();
    expect(accounts.listViews().some((entry) => entry.name === "good")).toBe(true);

    const existing = store.listAccounts().length;
    const filler = vi.spyOn(store, "listAccounts").mockReturnValue(
      Array.from({ length: CLI_ACCOUNT_LIMITS.perDevice }, (_, idx) => ({
        id: `acc_fill_${idx}`,
        engine: "claude",
        name: `Fill ${idx}`,
        builtIn: false,
        isDefault: false,
        sharedHome: false,
        mainDir: "",
        configDir: "",
        api: null,
        team: false,
        createdAt: 1,
        updatedAt: 1,
      })),
    );
    await expect(accounts.importShell([scanned.find((entry) => entry.name === "bad")!.id])).rejects.toThrow(
      new RegExp(`最多配置 ${CLI_ACCOUNT_LIMITS.perDevice}`),
    );
    filler.mockRestore();
    expect(store.listAccounts().length).toBe(existing);
  });
});

describe("Antigravity CLI account isolation and probing", () => {
  it("injects file token storage flags only for non-built-in agy accounts and strips host AGY overrides", async () => {
    const dir = path.join(root, "agy-work");
    mkdirSync(dir, { recursive: true });
    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      env: {},
      findCli: async () => null,
      systemProxy: async () => ({}),
    });
    const acc = await manager.upsert({ engine: "agy", name: "Work", configDir: dir });
    const custom = manager.resolveById(acc.id, "agy")!;
    const builtIn = manager.resolveById("default:agy", "agy")!;

    const baseEnv: NodeJS.ProcessEnv = {
      HOME: root,
      ANTIGRAVITY_GEMINI_DIR: "/host/g",
      ANTIGRAVITY_APP_DATA_DIR: "/host/app",
      ANTIGRAVITY_CREDENTIAL_SCOPE: "host",
      AGY_ACP_CCPA_PROJECT: "proj",
      AGY_ACP_ENABLE_OAUTH: "1",
    };
    const customEnv = manager.buildIsolatedEnv(custom, baseEnv);
    expect(customEnv.AGY_CLI_FORCE_FILE_TOKEN_STORAGE).toBe("1");
    expect(customEnv.AGY_ACP_FORCE_FILE_STORAGE).toBe("1");
    expect(customEnv.SSH_CONNECTION).toBe("127.0.0.1 0 127.0.0.1 0");
    expect(customEnv.ANTIGRAVITY_GEMINI_DIR).toBeUndefined();
    expect(customEnv.ANTIGRAVITY_APP_DATA_DIR).toBeUndefined();
    expect(customEnv.ANTIGRAVITY_CREDENTIAL_SCOPE).toBeUndefined();
    expect(customEnv.AGY_ACP_CCPA_PROJECT).toBeUndefined();
    expect(customEnv.AGY_ACP_ENABLE_OAUTH).toBeUndefined();

    const builtInEnv = manager.buildIsolatedEnv(builtIn, { HOME: root });
    expect(builtInEnv.AGY_CLI_FORCE_FILE_TOKEN_STORAGE).toBeUndefined();
    expect(builtInEnv.AGY_ACP_FORCE_FILE_STORAGE).toBeUndefined();
  });

  it("short-circuits missing-token non-built-in agy to unauth without spawning, and keeps cached weekly on failure", async () => {
    const dir = path.join(root, "agy-probe");
    mkdirSync(dir, { recursive: true });
    const probeAgy = vi.fn(async (_opts: ProbeAgyUsageOptions): Promise<AgyUsageProbeResult> => ({ kind: "failed" }));
    const probeQuota = vi.fn(async () => undefined);
    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      env: {},
      findCli: async () => "/fake/agy",
      systemProxy: async () => ({}),
      probeAgyUsage: probeAgy,
      probeQuota,
    });
    const acc = await manager.upsert({ engine: "agy", name: "Probe", configDir: dir });
    const resolved = manager.resolveById(acc.id, "agy")!;

    const missing = await manager.probeOne(resolved, true, true);
    expect(missing.status).toBe("unauth");
    expect(probeAgy).not.toHaveBeenCalled();
    expect(probeQuota).not.toHaveBeenCalled();

    writeFileSync(path.join(resolved.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "tok" }));
    const weekly = [{ provider: "Gemini", usedPercent: 39.21, observedAt: 1_700_000_000_000 }];
    probeAgy.mockResolvedValueOnce({ kind: "ok", weekly });
    const okView = await manager.probeOne(resolved, true, true);
    expect(okView.status).toBe("ok");
    expect(okView.weekly).toEqual(weekly);
    expect(probeAgy).toHaveBeenCalledTimes(1);
    expect(probeQuota).not.toHaveBeenCalled();

    probeAgy.mockResolvedValueOnce({ kind: "failed" });
    const failedView = await manager.probeOne(resolved, true, true);
    expect(failedView.status).toBe("ok");
    expect(failedView.weekly).toEqual(weekly);
    expect(probeAgy).toHaveBeenCalledTimes(2);
    expect(probeQuota).not.toHaveBeenCalled();
  });

  it("probes built-in agy via probeAgyUsage and returns ok with weekly quota", async () => {
    const weekly = [{ provider: "Claude and GPT", usedPercent: 12.5, observedAt: 1_700_000_000_000 }];
    const probeAgy = vi.fn(async (_opts: ProbeAgyUsageOptions): Promise<AgyUsageProbeResult> => ({ kind: "ok", weekly }));
    const probeQuota = vi.fn(async () => undefined);
    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      env: {},
      findCli: async () => "/fake/agy",
      systemProxy: async () => ({}),
      probeAgyUsage: probeAgy,
      probeQuota,
    });
    const builtIn = manager.resolveById("default:agy", "agy")!;
    const view = await manager.probeOne(builtIn, true, true);
    expect(view.status).toBe("ok");
    expect(view.weekly).toEqual(weekly);
    expect(probeAgy).toHaveBeenCalledTimes(1);
    expect(probeAgy.mock.calls[0][0].builtIn).toBe(true);
    expect(probeQuota).not.toHaveBeenCalled();
  });

  it("rejects symlinked antigravity-oauth-token files in prepareForUse", async () => {
    const dirA = path.join(root, "agy-a");
    const dirB = path.join(root, "agy-b");
    mkdirSync(dirA, { recursive: true });
    mkdirSync(dirB, { recursive: true });
    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      env: {},
      findCli: async () => null,
      systemProxy: async () => ({}),
    });
    const accA = await manager.upsert({ engine: "agy", name: "A", configDir: dirA });
    const accB = await manager.upsert({ engine: "agy", name: "B", configDir: dirB });
    const resolvedA = manager.resolveById(accA.id, "agy")!;
    const resolvedB = manager.resolveById(accB.id, "agy")!;
    writeFileSync(path.join(resolvedA.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "a" }));

    let linked = false;
    try {
      symlinkSync(
        path.join(resolvedA.effectiveDir, AGY_LEGACY_TOKEN_FILE),
        path.join(resolvedB.effectiveDir, AGY_LEGACY_TOKEN_FILE),
      );
      linked = true;
    } catch {
      // Unprivileged Windows environments without Developer Mode cannot create file symlinks.
    }
    if (linked) {
      await expect(manager.prepareForUse(resolvedB)).rejects.toThrow(/符号链接/);
    }

    const dirC = path.join(root, "agy-c");
    mkdirSync(dirC, { recursive: true });
    const accC = await manager.upsert({ engine: "agy", name: "C", configDir: dirC });
    const resolvedC = manager.resolveById(accC.id, "agy")!;
    let hardLinked = false;
    try {
      linkSync(
        path.join(resolvedA.effectiveDir, AGY_LEGACY_TOKEN_FILE),
        path.join(resolvedC.effectiveDir, AGY_LEGACY_TOKEN_FILE),
      );
      hardLinked = true;
    } catch {
      // Skip where filesystem does not permit hardlinks.
    }
    if (hardLinked) {
      await expect(manager.prepareForUse(resolvedC)).rejects.toThrow(/硬链接/);
    }
  });

  it("reserves ~/.gemini even when ANTIGRAVITY_CLI_CONFIG_DIR is overridden and respects defaultAgyDir", async () => {
    const overridden = path.join(root, "custom-default-agy");
    const explicitDefault = path.join(root, "bridge-agy-dir");
    const hostGemini = path.join(root, ".gemini");
    mkdirSync(overridden, { recursive: true });
    mkdirSync(explicitDefault, { recursive: true });
    mkdirSync(hostGemini, { recursive: true });

    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      env: { ANTIGRAVITY_CLI_CONFIG_DIR: overridden },
      defaultAgyDir: explicitDefault,
      findCli: async () => null,
      systemProxy: async () => ({}),
    });
    expect(manager.resolveById("default:agy", "agy")?.effectiveDir).toBe(path.resolve(explicitDefault));
    await expect(manager.upsert({ engine: "agy", name: "Host", configDir: hostGemini })).rejects.toThrow(/系统默认 Antigravity/);
    await expect(manager.upsert({ engine: "agy", name: "Override", configDir: overridden })).rejects.toThrow(/系统默认 Antigravity/);
  });

  it("clears cached weekly on changed/resetQuota and caches empty weekly [] on SUCCESS", async () => {
    const dir = path.join(root, "agy-cache");
    mkdirSync(dir, { recursive: true });
    const probeAgy = vi.fn(async (_opts: ProbeAgyUsageOptions): Promise<AgyUsageProbeResult> => ({ kind: "ok", weekly: [] }));
    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      env: {},
      findCli: async () => "/fake/agy",
      systemProxy: async () => ({}),
      probeAgyUsage: probeAgy,
    });
    const acc = await manager.upsert({ engine: "agy", name: "Cache", configDir: dir });
    const resolved = manager.resolveById(acc.id, "agy")!;
    const tokenPath = path.join(resolved.effectiveDir, AGY_LEGACY_TOKEN_FILE);
    writeFileSync(tokenPath, JSON.stringify({ access_token: "t1" }));

    // SUCCESS with empty weekly [] should be cached and avoid re-probing within PROBE_CACHE_MS.
    const emptyView = await manager.probeOne(resolved, true, true);
    expect(emptyView.status).toBe("ok");
    expect(emptyView.weekly).toBeUndefined();
    expect(probeAgy).toHaveBeenCalledTimes(1);
    await manager.probeOne(resolved, true, false);
    expect(probeAgy).toHaveBeenCalledTimes(1);

    // Populate weekly, then verify markStatus(..., { resetQuota: true }) clears it.
    const weekly = [{ provider: "Gemini", usedPercent: 30, observedAt: 1_700_000_000_000 }];
    probeAgy.mockResolvedValueOnce({ kind: "ok", weekly });
    expect((await manager.probeOne(resolved, true, true)).weekly).toEqual(weekly);
    manager.markStatus(acc.id, "ok", undefined, { resetQuota: true });
    expect(manager.listViews().find((v) => v.id === acc.id)?.weekly).toBeUndefined();

    // Populate weekly again, then verify `changed` clears weekly while staying ok if token remains.
    probeAgy.mockResolvedValueOnce({ kind: "ok", weekly });
    expect((await manager.probeOne(resolved, true, true)).weekly).toEqual(weekly);
    probeAgy.mockResolvedValueOnce({ kind: "changed" });
    const changedOk = await manager.probeOne(resolved, true, true);
    expect(changedOk.status).toBe("ok");
    expect(changedOk.weekly).toBeUndefined();

    // When `changed` happens and the token was deleted, status becomes unauth.
    probeAgy.mockImplementationOnce(async () => {
      rmSync(tokenPath, { force: true });
      return { kind: "changed" };
    });
    const changedUnauth = await manager.probeOne(resolved, true, false);
    expect(changedUnauth.status).toBe("unauth");
    expect(changedUnauth.weekly).toBeUndefined();
    manager.dispose();
  });

  it("revalidates token on non-forced cache hits, guards mismatched tokenKey, and skips expired probeAll", async () => {
    const dir = path.join(root, "agy-reval");
    mkdirSync(dir, { recursive: true });
    const probeAgy = vi.fn(async (_opts: ProbeAgyUsageOptions): Promise<AgyUsageProbeResult> => ({ kind: "ok", weekly: [] }));
    const findCli = vi.fn(async () => "/fake/agy");
    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      env: {},
      findCli,
      systemProxy: async () => ({}),
      probeAgyUsage: probeAgy,
    });
    const acc = await manager.upsert({ engine: "agy", name: "Reval", configDir: dir });
    const resolved = manager.resolveById(acc.id, "agy")!;
    const tokenPath = path.join(resolved.effectiveDir, AGY_LEGACY_TOKEN_FILE);

    writeFileSync(tokenPath, JSON.stringify({ access_token: "a" }));
    const weeklyA = [{ provider: "Gemini", usedPercent: 10, observedAt: 1_700_000_000_000 }];
    probeAgy.mockResolvedValueOnce({ kind: "ok", weekly: weeklyA });
    expect((await manager.probeOne(resolved, true, true)).weekly).toEqual(weeklyA);

    // Non-forced cache hit when token rotated: drops old weekly and re-probes.
    writeFileSync(tokenPath, JSON.stringify({ access_token: "b" }));
    const tokenB = (await readAgyTokenFile(resolved.effectiveDir, {}))!;
    const keyB = `${tokenB.fileName}:${tokenB.fingerprint}`;
    const weeklyB = [{ provider: "Gemini", usedPercent: 80, observedAt: 1_700_000_000_000 }];
    // Simulate a probe result tagged with stale tokenKey `wrong`: must not attach weeklyB to token B.
    probeAgy.mockResolvedValueOnce({ kind: "ok", weekly: weeklyB, tokenKey: `${AGY_LEGACY_TOKEN_FILE}:stale` });
    const mismatched = await manager.probeOne(resolved, true, false);
    expect(mismatched.status).toBe("ok");
    expect(mismatched.weekly).toBeUndefined();

    // Matching tokenKey stores weeklyB (and because mismatch skipped cache, non-forced re-probes).
    probeAgy.mockResolvedValueOnce({ kind: "ok", weekly: weeklyB, tokenKey: keyB });
    const matched = await manager.probeOne(resolved, true, false);
    expect(matched.status).toBe("ok");
    expect(matched.weekly).toEqual(weeklyB);

    // Deleting the token turns the next non-forced cache hit directly into unauth without spawning.
    const callsBeforeDelete = probeAgy.mock.calls.length;
    rmSync(tokenPath, { force: true });
    const deleted = await manager.probeOne(resolved, true, false);
    expect(deleted.status).toBe("unauth");
    expect(deleted.weekly).toBeUndefined();
    expect(probeAgy).toHaveBeenCalledTimes(callsBeforeDelete);

    // Expired deadlineAt stops probeAll from dispatching probes.
    const findCallsBefore = findCli.mock.calls.length;
    await manager.probeAll({ includeQuota: true, emit: false, force: true, deadlineAt: Date.now() - 10 });
    expect(findCli).toHaveBeenCalledTimes(findCallsBefore);
    manager.dispose();
  });

  it("verifies directory before reading token on non-forced cache hits and detects symlink swap / deletion", async () => {
    const dir = path.join(root, "agy-cache-dir");
    const otherDir = path.join(root, "agy-other-dir");
    mkdirSync(dir, { recursive: true });
    mkdirSync(otherDir, { recursive: true });
    const weekly = [{ provider: "Gemini", usedPercent: 25, observedAt: 1_700_000_000_000 }];
    const probeAgy = vi.fn(async (_opts: ProbeAgyUsageOptions): Promise<AgyUsageProbeResult> => ({ kind: "ok", weekly }));
    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      env: {},
      findCli: async () => "/fake/agy",
      systemProxy: async () => ({}),
      probeAgyUsage: probeAgy,
    });
    const acc = await manager.upsert({ engine: "agy", name: "SwapTarget", configDir: dir });
    const otherAcc = await manager.upsert({ engine: "agy", name: "Other", configDir: otherDir });
    const resolved = manager.resolveById(acc.id, "agy")!;
    const otherResolved = manager.resolveById(otherAcc.id, "agy")!;
    writeFileSync(path.join(resolved.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "own" }));
    writeFileSync(path.join(otherResolved.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "other" }));

    const initial = await manager.probeOne(resolved, true, true);
    expect(initial.status).toBe("ok");
    expect(initial.weekly).toEqual(weekly);
    probeAgy.mockClear();

    // Swapping the parent directory to a symlink pointing at another account must return conflict without probing.
    rmSync(dir, { recursive: true, force: true });
    let linked = false;
    try {
      symlinkSync(otherDir, dir, process.platform === "win32" ? "junction" : "dir");
      linked = true;
    } catch {
      // Skip symlink sub-check where filesystem permissions disallow directory links.
    }
    if (linked) {
      const swapped = await manager.probeOne(resolved, true, false);
      expect(swapped.status).toBe("conflict");
      expect(swapped.weekly).toBeUndefined();
      expect(probeAgy).not.toHaveBeenCalled();

      // Recovering to a real directory clears cached conflict on the next non-forced probe.
      rmSync(dir, { recursive: true, force: true });
      mkdirSync(resolved.effectiveDir, { recursive: true });
      writeFileSync(path.join(resolved.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "own" }));
      const recovered = await manager.probeOne(resolved, true, false);
      expect(recovered.status).toBe("ok");
      expect(probeAgy).toHaveBeenCalledTimes(1);
      probeAgy.mockClear();
    } else {
      mkdirSync(resolved.effectiveDir, { recursive: true });
      writeFileSync(path.join(resolved.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "own" }));
    }

    // Deleting the custom directory turns a non-forced cache hit into missing without probing.
    rmSync(dir, { recursive: true, force: true });
    const missing = await manager.probeOne(resolved, true, false);
    expect(missing.status).toBe("missing");
    expect(missing.weekly).toBeUndefined();
    expect(probeAgy).not.toHaveBeenCalled();
    manager.dispose();
  });

  it("forwards deadlineAt to probeQuota in probeAll and skips expired Codex/Claude/AGY quota probes", async () => {
    const codexDir = path.join(root, "codex-q");
    const claudeDir = path.join(root, "claude-q");
    const agyDir = path.join(root, "agy-q");
    mkdirSync(codexDir, { recursive: true });
    mkdirSync(claudeDir, { recursive: true });
    mkdirSync(agyDir, { recursive: true });

    const seenQuotaDeadlines: Array<number | undefined> = [];
    const seenAgyOpts: ProbeAgyUsageOptions[] = [];
    const probeQuota = vi.fn(
      async (_resolved: ResolvedAccount, _executable: string | null, deadlineAt?: number) => {
        seenQuotaDeadlines.push(deadlineAt);
        return undefined;
      },
    );
    const probeAgy = vi.fn(async (opts: ProbeAgyUsageOptions): Promise<AgyUsageProbeResult> => {
      seenAgyOpts.push(opts);
      return { kind: "ok", weekly: [] };
    });
    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      env: {},
      findCli: async () => "/fake/cli",
      systemProxy: async () => ({}),
      probeQuota,
      probeAgyUsage: probeAgy,
    });

    const codexAcc = await manager.upsert({ engine: "codex", name: "CodexQ", configDir: codexDir, sharedHome: false });
    const claudeAcc = await manager.upsert({ engine: "claude", name: "ClaudeQ", configDir: claudeDir });
    const agyAcc = await manager.upsert({ engine: "agy", name: "AgyQ", configDir: agyDir });
    const codexResolved = manager.resolveById(codexAcc.id, "codex")!;
    const claudeResolved = manager.resolveById(claudeAcc.id, "claude")!;
    const agyResolved = manager.resolveById(agyAcc.id, "agy")!;

    writeFileSync(path.join(codexResolved.effectiveDir, "auth.json"), JSON.stringify({ OPENAI_API_KEY: "sk-test" }));
    writeFileSync(
      path.join(claudeResolved.effectiveDir, ".credentials.json"),
      JSON.stringify({ claudeAiOauth: { accessToken: "tok" } }),
    );
    writeFileSync(path.join(agyResolved.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "tok" }));

    const deadlineAt = Date.now() + 20_000;
    await manager.probeAll({ includeQuota: true, emit: false, force: true, deadlineAt });
    expect(seenQuotaDeadlines).toContain(deadlineAt);
    expect(seenAgyOpts.some((o) => !o.builtIn && o.deadlineAt === deadlineAt && Boolean(o.initialIdentity))).toBe(true);

    // Expired deadlineAt prevents createAccountQuotaProbe from launching Codex/Claude/AGY quota probes.
    const proxySpy = vi.fn(async () => ({}));
    const fetchSpy = vi.spyOn(globalThis, "fetch");
    try {
      const quotaFn = createAccountQuotaProbe(manager, {}, proxySpy);
      const expired = Date.now() - 10;
      expect(await quotaFn(codexResolved, "/fake/codex", expired)).toBeUndefined();
      expect(await quotaFn(claudeResolved, "/fake/claude", expired)).toBeUndefined();
      expect(await quotaFn(agyResolved, "/fake/agy", expired)).toBeUndefined();
      expect(fetchSpy).not.toHaveBeenCalled();
      expect(proxySpy).not.toHaveBeenCalled();
    } finally {
      fetchSpy.mockRestore();
    }

    // remove() runs assertIdleBeforeCommit inside config lock before mutating SQLite.
    await expect(
      manager.remove(agyAcc.id, {
        assertIdleBeforeCommit: () => {
          throw new Error("still busy");
        },
      }),
    ).rejects.toThrow("still busy");
    expect(manager.resolveById(agyAcc.id, "agy")).not.toBeNull();
    manager.dispose();
  });

  it("rejects ambiguous continue and sendOutside when custom agy dir overlaps built-in default even with inferred row.accountId", async () => {
    const sharedGemini = path.join(root, "shared-gemini");
    const sharedAppDir = path.join(sharedGemini, "antigravity-cli");
    const desktopDir = path.join(root, "desktop-agy");
    const cwd = path.join(root, "work");
    mkdirSync(sharedAppDir, { recursive: true });
    mkdirSync(desktopDir, { recursive: true });
    mkdirSync(cwd, { recursive: true });

    // Simulate a custom agy account saved before ANTIGRAVITY_CLI_CONFIG_DIR moved onto the same directory.
    store.ensureBuiltInAccount("agy", "default:agy", false);
    store.upsertAccount({
      id: "acc_custom",
      engine: "agy",
      name: "Custom",
      builtIn: false,
      isDefault: false,
      sharedHome: false,
      mainDir: "",
      configDir: sharedGemini,
    });
    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      env: {},
      defaultAgyDir: sharedAppDir,
      findCli: async () => null,
      systemProxy: async () => ({}),
    });

    // Discovery's non-strict helper infers "default:agy" on ambiguity; resume/sendOutside must NOT treat it as authoritative.
    expect(manager.matchByConfigDir("agy", sharedAppDir)).toBe("default:agy");
    expect(manager.matchByConfigDirStrict("agy", sharedAppDir).kind).toBe("ambiguous");

    const refOverlap = "agy:00000000-0000-4000-8000-000000000001" as const;
    const refDesktop = "agy:00000000-0000-4000-8000-000000000002" as const;
    expect(() =>
      resolveAgyResumeAccount(manager, store, process.platform, refOverlap, sharedAppDir, undefined, "default:agy"),
    ).toThrow(/对应多个账号/);
    expect(
      resolveAgyResumeAccount(manager, store, process.platform, refDesktop, desktopDir, undefined, undefined),
    ).toBeNull();
    expect(() =>
      resolveAgyResumeAccount(manager, store, process.platform, refDesktop, desktopDir, undefined, "acc_deleted"),
    ).toThrow(/账号不存在/);

    const resumeSpy = vi.fn(async (_row: unknown, _settings: unknown, _target?: AgyAccountTarget) => {});
    const sendSpy = vi.fn(async () => ({ turn: 1, started: true }));
    const host: HarnessDriverHost = {
      platform: process.platform,
      env: {},
      homedir: root,
      discovery: undefined as unknown as SessionDiscovery,
      pi: undefined as unknown as HarnessDriverHost["pi"],
      shouldProbePi: false,
      agy: { resume: resumeSpy, send: sendSpy } as unknown as AgyRuntime,
      zcode: undefined as unknown as ZcodeRuntime,
      codexDaemons: undefined as unknown as CodexDaemons,
      codexDesktopQueue: undefined,
      zcodeHomes: undefined,
      zcodeHost: undefined,
      inboxConfirmMs: undefined,
      shouldProbeAgy: true,
      shouldProbeZcode: false,
      fail: (_code, message) => new Error(message ?? "failed"),
      probeCli: async () => ({ available: false, version: null }),
      findCli: async () => null,
      addressFor: () => null,
      firstCodexGate: () => undefined,
      awaitRow: async () => {},
      scheduleRefresh: () => {},
      setAgyNeedsUpdate: () => {},
      prepareAgyResume: (ref, configDir, explicitAccountId, rowAccountId, launch) =>
        prepareAgyResume(manager, store, process.platform, ref, configDir, explicitAccountId, rowAccountId, launch),
    };
    const agyDriver = createDefaultHarnessDrivers(host).get("agy")!;

    const overlapRow: CliSessionWire = {
      engine: "agy",
      nativeId: "00000000-0000-4000-8000-000000000001",
      cwd,
      configDir: sharedAppDir,
      title: "Overlap",
      state: "idle",
      liveIn: "terminal",
      lastActivityAt: Date.now(),
      accountId: "default:agy",
    };
    await expect(agyDriver.continueSession!({ ref: refOverlap }, overlapRow, 10_000)).rejects.toThrow(/对应多个账号/);
    await expect(agyDriver.sendOutside!({ ref: refOverlap, text: "hello" }, overlapRow)).rejects.toThrow(/对应多个账号/);
    expect(resumeSpy).not.toHaveBeenCalled();
    expect(sendSpy).not.toHaveBeenCalled();

    const desktopRow: CliSessionWire = {
      engine: "agy",
      nativeId: "00000000-0000-4000-8000-000000000002",
      cwd,
      configDir: desktopDir,
      title: "Desktop",
      state: "idle",
      liveIn: "desktop",
      lastActivityAt: Date.now(),
    };
    await agyDriver.continueSession!({ ref: refDesktop }, desktopRow, 10_000);
    expect(resumeSpy).toHaveBeenLastCalledWith(desktopRow, {}, undefined);
    await agyDriver.sendOutside!({ ref: refDesktop, text: "hello" }, desktopRow);
    expect(resumeSpy).toHaveBeenCalledTimes(2);
    expect(resumeSpy).toHaveBeenLastCalledWith(desktopRow, {}, undefined);
    expect(sendSpy).toHaveBeenCalledWith(desktopRow.nativeId, "hello");
    manager.dispose();
  });

  it("returns conflict without invoking exec when agy parent dir is swapped during delayed systemProxy", async () => {
    const geminiDir = path.join(root, "agy-proxy-swap");
    const otherGemini = path.join(root, "agy-proxy-other");
    mkdirSync(geminiDir, { recursive: true });
    mkdirSync(otherGemini, { recursive: true });

    const execSpy = vi.fn<AgyExecFn>((_cli, _args, _opts, cb) => {
      cb(null, JSON.stringify({ status: "SUCCESS", command: { name: "usage", data: { groups: [] } } }), "");
    });
    let swapDuringProxy = false;
    const systemProxy = vi.fn(async () => {
      if (swapDuringProxy) {
        swapDuringProxy = false;
        const displaced = path.join(root, "agy-proxy-displaced");
        renameSync(geminiDir, displaced);
        try {
          symlinkSync(otherGemini, geminiDir, process.platform === "win32" ? "junction" : "dir");
        } catch {
          mkdirSync(path.join(geminiDir, "antigravity-cli"), { recursive: true });
          writeFileSync(
            path.join(geminiDir, "antigravity-cli", AGY_LEGACY_TOKEN_FILE),
            JSON.stringify({ access_token: "swapped" }),
          );
        }
      }
      return {};
    });
    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      env: {},
      findCli: async () => "/fake/agy",
      systemProxy,
      probeAgyUsage: (opts) => probeAgyUsage({ ...opts, exec: execSpy }),
    });

    const acc = await manager.upsert({ engine: "agy", name: "SwapProxy", configDir: geminiDir });
    const otherAcc = await manager.upsert({ engine: "agy", name: "OtherProxy", configDir: otherGemini });
    const resolved = manager.resolveById(acc.id, "agy")!;
    const otherResolved = manager.resolveById(otherAcc.id, "agy")!;
    writeFileSync(path.join(resolved.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "own" }));
    writeFileSync(path.join(otherResolved.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "other" }));

    swapDuringProxy = true;
    const view = await manager.probeOne(resolved, true, true);
    expect(view.status).toBe("conflict");
    expect(view.weekly).toBeUndefined();
    expect(execSpy).not.toHaveBeenCalled();
    manager.dispose();
  });
});

describe("account removal ordering and busy-file retry", () => {
  const fsError = (code: string, target: string): NodeJS.ErrnoException =>
    Object.assign(new Error(`${code}: cannot unlink '${target}'`), { code });

  const seedImportedPool = () => {
    const dir = path.join(root, ".config", "agy-rotate-client");
    mkdirSync(dir, { recursive: true });
    writeFileSync(
      path.join(dir, "config.json"),
      JSON.stringify({ server: "https://pool.example.test", machine_id: "m-test-1" }),
    );
    writeFileSync(path.join(dir, "machine.token"), "tok-synthetic-pool\n");
  };

  const makeManager = (extra: Partial<ConstructorParameters<typeof CliAccountManager>[0]> = {}) =>
    new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      env: {},
      findCli: async () => null,
      systemProxy: async () => ({}),
      checkApi: async () => ({ ok: true, models: [] }),
      removeRetryDelaysMs: [1, 1, 1],
      ...extra,
    });

  it("retries transient EBUSY / EPERM locks and removes the account once deletion succeeds", async () => {
    seedImportedPool();
    let attempts = 0;
    const onChanged = vi.fn();
    const manager = makeManager({
      onChanged,
      removeFile: async (target) => {
        attempts += 1;
        if (attempts === 1) throw fsError("EBUSY", target);
        if (attempts === 2) throw fsError("EPERM", target);
        await rm(target, { force: true });
      },
    });
    const view = await manager.upsert(
      { engine: "agy", name: "Pool Transient", agyPool: { gatewayUrl: "https://pool.example.test", importLocal: true } },
      { probe: false },
    );
    const poolFile = path.join(root, "data", "cli-accounts", "agy", view.id, "pool.json");
    expect(existsSync(poolFile)).toBe(true);
    onChanged.mockClear();

    expect(await manager.remove(view.id)).toBe(true);
    expect(attempts).toBe(3);
    expect(existsSync(poolFile)).toBe(false);
    expect(store.getAccount(view.id)).toBeNull();
    expect(manager.listViews().some((acc) => acc.id === view.id)).toBe(false);
    expect(onChanged).toHaveBeenCalledTimes(1);
    manager.dispose();
  });

  it("keeps the account record on persistent EACCES lock with no path in the error, then removes cleanly on retry", async () => {
    seedImportedPool();
    let locked = true;
    let attempts = 0;
    const onChanged = vi.fn();
    const manager = makeManager({
      onChanged,
      removeRetryDelaysMs: [1, 2, 3],
      removeFile: async (target) => {
        attempts += 1;
        if (locked) throw fsError("EACCES", target);
        await rm(target, { force: true });
      },
    });
    const view = await manager.upsert(
      { engine: "agy", name: "Pool Locked", agyPool: { gatewayUrl: "https://pool.example.test", importLocal: true } },
      { probe: false },
    );
    const poolFile = path.join(root, "data", "cli-accounts", "agy", view.id, "pool.json");
    expect(existsSync(poolFile)).toBe(true);
    onChanged.mockClear();

    let caught: unknown;
    try {
      await manager.remove(view.id);
    } catch (error) {
      caught = error;
    }
    expect(caught).toBeInstanceOf(AccountConfigError);
    expect((caught as AccountConfigError).code).toBe("conflict");
    expect((caught as AccountConfigError).message).toBe("凭证文件被占用，请重试");
    expect((caught as AccountConfigError).message).not.toContain(root);
    expect((caught as AccountConfigError).message).not.toContain("pool.json");
    expect(attempts).toBe(4); // 1 initial attempt + 3 retries
    expect(existsSync(poolFile)).toBe(true);
    expect(store.getAccount(view.id)).not.toBeNull();
    expect(manager.listViews().some((acc) => acc.id === view.id)).toBe(true);
    expect(onChanged).not.toHaveBeenCalled();

    locked = false;
    expect(await manager.remove(view.id)).toBe(true);
    expect(attempts).toBe(5);
    expect(existsSync(poolFile)).toBe(false);
    expect(store.getAccount(view.id)).toBeNull();
    expect(manager.listViews().some((acc) => acc.id === view.id)).toBe(false);
    expect(onChanged).toHaveBeenCalledTimes(1);
    manager.dispose();
  });

  it("throws immediately without retrying on non-busy fs errors and keeps the account record", async () => {
    seedImportedPool();
    let attempts = 0;
    const manager = makeManager({
      removeFile: async (target) => {
        attempts += 1;
        throw fsError("EIO", target);
      },
    });
    const view = await manager.upsert(
      { engine: "agy", name: "Pool EIO", agyPool: { gatewayUrl: "https://pool.example.test", importLocal: true } },
      { probe: false },
    );
    const poolFile = path.join(root, "data", "cli-accounts", "agy", view.id, "pool.json");

    let caught: unknown;
    try {
      await manager.remove(view.id);
    } catch (error) {
      caught = error;
    }
    expect(caught).toBeInstanceOf(AccountConfigError);
    expect((caught as AccountConfigError).message).not.toContain(root);
    expect((caught as AccountConfigError).message).not.toContain("pool.json");
    expect(attempts).toBe(1);
    expect(existsSync(poolFile)).toBe(true);
    expect(store.getAccount(view.id)).not.toBeNull();
    manager.dispose();
  });

  it("checks onBeforeRemove and assertIdleBeforeCommit before touching any credential files", async () => {
    seedImportedPool();
    const order: string[] = [];
    const removeFile = vi.fn(async (target: string) => {
      order.push("removeFile");
      await rm(target, { force: true });
    });
    const manager = makeManager({ removeFile });
    const view = await manager.upsert(
      { engine: "agy", name: "Pool Busy Session", agyPool: { gatewayUrl: "https://pool.example.test", importLocal: true } },
      { probe: false },
    );
    const poolFile = path.join(root, "data", "cli-accounts", "agy", view.id, "pool.json");

    await expect(
      manager.remove(view.id, {
        onBeforeRemove: async () => {
          order.push("onBeforeRemove");
        },
        assertIdleBeforeCommit: () => {
          order.push("assertIdleBeforeCommit");
          throw new Error("active session");
        },
      }),
    ).rejects.toThrow("active session");
    expect(order).toEqual(["onBeforeRemove", "assertIdleBeforeCommit"]);
    expect(removeFile).not.toHaveBeenCalled();
    expect(existsSync(poolFile)).toBe(true);
    expect(store.getAccount(view.id)).not.toBeNull();

    // Passing idle checks executes hooks in order, then removes files, then deletes the DB row.
    order.length = 0;
    const removeAccountSpy = vi.spyOn(store, "removeAccount");
    removeAccountSpy.mockImplementation((id) => {
      order.push("store.removeAccount");
      return CliLocalStore.prototype.removeAccount.call(store, id);
    });
    expect(
      await manager.remove(view.id, {
        onBeforeRemove: async () => {
          order.push("onBeforeRemove");
        },
        assertIdleBeforeCommit: () => {
          order.push("assertIdleBeforeCommit");
        },
      }),
    ).toBe(true);
    removeAccountSpy.mockRestore();
    expect(order).toEqual(["onBeforeRemove", "assertIdleBeforeCommit", "removeFile", "store.removeAccount"]);
    expect(existsSync(poolFile)).toBe(false);
    manager.dispose();
  });

  it("preserves Codex API credentials when auth.json is locked, succeeds on retry, and still blocks built-in removal", async () => {
    let lockAuth = true;
    const manager = makeManager({
      removeFile: async (target) => {
        if (lockAuth && path.basename(target) === "auth.json") throw fsError("EBUSY", target);
        await rm(target, { force: true });
      },
    });
    await expect(manager.remove("default:agy")).rejects.toMatchObject({
      code: "not_found",
      message: "无法移除默认或不存在的账号",
    });

    const view = await manager.upsert(
      { engine: "codex", name: "Codex Locked", api: { baseUrl: "https://api.example.test/v1", key: "sk-synthetic-0000000001234" } },
      { probe: false },
    );
    const resolved = manager.resolveById(view.id, "codex")!;
    const authFile = path.join(resolved.effectiveDir, "auth.json");
    const apiFile = path.join(root, "data", "cli-accounts", "codex", view.id, "api.json");
    expect(existsSync(authFile)).toBe(true);
    expect(existsSync(apiFile)).toBe(true);

    await expect(manager.remove(view.id)).rejects.toMatchObject({
      code: "conflict",
      message: "凭证文件被占用，请重试",
    });
    expect(existsSync(authFile)).toBe(true);
    expect(existsSync(apiFile)).toBe(true);
    expect(store.getAccount(view.id)).not.toBeNull();

    lockAuth = false;
    expect(await manager.remove(view.id)).toBe(true);
    expect(existsSync(authFile)).toBe(false);
    expect(existsSync(apiFile)).toBe(false);
    expect(store.getAccount(view.id)).toBeNull();
    manager.dispose();
  });

  it("removeApiFiles does not follow symlinks or descend into CLI subdirectories", async () => {
    const dir = path.join(root, "api-dir");
    const nested = path.join(dir, "home");
    const outside = path.join(root, "outside");
    mkdirSync(nested, { recursive: true });
    mkdirSync(outside, { recursive: true });
    writeFileSync(path.join(dir, "api.json"), '{"key":"k"}');
    writeFileSync(path.join(nested, "keep.json"), '{"keep":true}');
    writeFileSync(path.join(outside, "target.json"), '{"outside":true}');

    let fileLinkCreated = false;
    let dirLinkCreated = false;
    try {
      symlinkSync(path.join(outside, "target.json"), path.join(dir, "link.json"));
      fileLinkCreated = true;
    } catch {
      // Skip where symlink creation is restricted.
    }
    const dirLink = path.join(root, "api-dir-link");
    try {
      symlinkSync(outside, dirLink, process.platform === "win32" ? "junction" : "dir");
      dirLinkCreated = true;
    } catch {
      // Skip where symlink creation is restricted.
    }

    await removeApiFiles(dir);
    expect(existsSync(path.join(dir, "api.json"))).toBe(false);
    expect(existsSync(path.join(nested, "keep.json"))).toBe(true);
    if (fileLinkCreated) {
      expect(existsSync(path.join(dir, "link.json"))).toBe(true);
      expect(existsSync(path.join(outside, "target.json"))).toBe(true);
    }
    if (dirLinkCreated) {
      await removeApiFiles(dirLink);
      expect(existsSync(path.join(outside, "target.json"))).toBe(true);
    }
  });

  it("blocks resolveById and bumps accountVersion synchronously while removal awaits file deletion, then finishes cleanly", async () => {
    seedImportedPool();
    let releaseRemove!: () => void;
    let notifyStarted!: () => void;
    const removeStarted = new Promise<void>((resolve) => { notifyStarted = resolve; });
    const removeGate = new Promise<void>((resolve) => { releaseRemove = resolve; });
    let observedInRemoveFile: { resolvedById: ResolvedAccount | null; version: number; defaultId?: string } | null = null;

    const manager = makeManager({
      removeFile: async (target) => {
        observedInRemoveFile = {
          resolvedById: manager.resolveById(view.id, "agy"),
          version: manager.accountVersion(view.id),
          defaultId: manager.resolveById(undefined, "agy")?.row.id,
        };
        notifyStarted();
        await removeGate;
        await rm(target, { force: true });
      },
    });
    const view = await manager.upsert(
      { engine: "agy", name: "Pool InFlight", agyPool: { gatewayUrl: "https://pool.example.test", importLocal: true } },
      { probe: false },
    );
    const versionBefore = manager.accountVersion(view.id);
    const ref = "agy:00000000-0000-4000-8000-000000000099" as const;
    store.setSessionAccount(ref, view.id);

    const removePromise = manager.remove(view.id);
    await removeStarted;

    // Immediately after assertIdleBeforeCommit (before removeFile settles), resolveById is null and version bumped.
    expect(observedInRemoveFile).toEqual({
      resolvedById: null,
      version: versionBefore + 1,
      defaultId: "default:agy",
    });
    expect(manager.resolveById(view.id, "agy")).toBeNull();
    expect(manager.accountVersion(view.id)).toBe(versionBefore + 1);
    expect(manager.resolveById(undefined, "agy")?.row.id).toBe("default:agy");
    // List views and allResolved stay intact while removing so the UI does not flicker.
    expect(manager.allResolved("agy").some((acc) => acc.row.id === view.id)).toBe(true);
    expect(manager.listViews().some((acc) => acc.id === view.id)).toBe(true);
    // Resume/send paths relying on resolveById reject the account while removing.
    const launchSpy = vi.fn(async () => "launched");
    await expect(
      prepareAgyResume(manager, store, process.platform, ref, "", view.id, undefined, launchSpy),
    ).rejects.toThrow(/账号不存在/);
    await expect(
      prepareAgyResume(manager, store, process.platform, ref, "", undefined, undefined, launchSpy),
    ).rejects.toThrow(/已被移除/);
    expect(launchSpy).not.toHaveBeenCalled();

    releaseRemove();
    expect(await removePromise).toBe(true);
    expect(store.getAccount(view.id)).toBeNull();
    expect(manager.resolveById(view.id, "agy")).toBeNull();
    expect(manager.listViews().some((acc) => acc.id === view.id)).toBe(false);
    manager.dispose();
  });

  it("restores resolveById, bumps version again, refreshes probe status after partial-delete failure, and allows retry removal", async () => {
    seedImportedPool();
    let failRemoval = true;
    let versionDuringRemove = -1;
    let resolvedDuringRemove: ResolvedAccount | null = {} as ResolvedAccount;

    const manager = makeManager({
      removeRetryDelaysMs: [1],
      removeFile: async (target) => {
        versionDuringRemove = manager.accountVersion(view.id);
        resolvedDuringRemove = manager.resolveById(view.id, "agy");
        if (failRemoval) {
          // Simulate pool.json disappearing before a busy failure aborts removal.
          await rm(target, { force: true });
          throw fsError("EBUSY", target);
        }
        await rm(target, { force: true });
      },
    });
    const view = await manager.upsert(
      { engine: "agy", name: "Pool FailRecover", agyPool: { gatewayUrl: "https://pool.example.test", importLocal: true } },
      { probe: false },
    );
    // Seed a fresh cached "ok" status before removal fails.
    manager.markStatus(view.id, "ok");
    expect(manager.listViews().find((acc) => acc.id === view.id)?.status).toBe("ok");
    const versionBefore = manager.accountVersion(view.id);

    await expect(manager.remove(view.id)).rejects.toMatchObject({
      code: "conflict",
      message: "凭证文件被占用，请重试",
    });
    expect(resolvedDuringRemove).toBeNull();
    expect(versionDuringRemove).toBe(versionBefore + 1);
    // After failure, account is removed from `removing`, version bumped again, and resolveById recovers.
    expect(manager.accountVersion(view.id)).toBe(versionBefore + 2);
    expect(manager.resolveById(view.id, "agy")?.row.id).toBe(view.id);
    expect(manager.listViews().some((acc) => acc.id === view.id)).toBe(true);

    // Next non-forced probe must not stay stuck on cached "ok" when pool.json was already deleted.
    const viewsAfterProbe = await manager.probeAll({ id: view.id });
    const probed = viewsAfterProbe.find((acc) => acc.id === view.id);
    expect(probed?.status).toBe("conflict");
    expect(probed?.statusDetail).toBe("账号池未接入，请重新接入");

    // Retrying removal now succeeds cleanly.
    failRemoval = false;
    expect(await manager.remove(view.id)).toBe(true);
    expect(store.getAccount(view.id)).toBeNull();
    expect(manager.resolveById(view.id, "agy")).toBeNull();
    manager.dispose();
  });

  it("falls back default resolution to the built-in account while removing a non-built-in default account", async () => {
    seedImportedPool();
    const otherGemini = path.join(root, "agy-other-custom");
    mkdirSync(otherGemini, { recursive: true });
    let releaseRemove!: () => void;
    let notifyStarted!: () => void;
    const removeStarted = new Promise<void>((resolve) => { notifyStarted = resolve; });
    const removeGate = new Promise<void>((resolve) => { releaseRemove = resolve; });

    const manager = makeManager({
      removeFile: async (target) => {
        notifyStarted();
        await removeGate;
        await rm(target, { force: true });
      },
    });
    const customOther = await manager.upsert({ engine: "agy", name: "Other AGY", configDir: otherGemini }, { probe: false });
    const poolDefault = await manager.upsert(
      { engine: "agy", name: "Pool Default", agyPool: { gatewayUrl: "https://pool.example.test", importLocal: true } },
      { probe: false },
    );
    expect(customOther.builtIn).toBe(false);
    await manager.setDefault(poolDefault.id);
    expect(manager.resolveById(undefined, "agy")?.row.id).toBe(poolDefault.id);

    const removePromise = manager.remove(poolDefault.id);
    await removeStarted;

    // During removal of the non-built-in default account, default resolution falls back to the built-in account.
    expect(manager.resolveById(poolDefault.id, "agy")).toBeNull();
    const fallback = manager.resolveById(undefined, "agy");
    expect(fallback?.row.id).toBe("default:agy");
    expect(fallback?.row.builtIn).toBe(true);

    releaseRemove();
    expect(await removePromise).toBe(true);
    expect(manager.resolveById(undefined, "agy")?.row.id).toBe("default:agy");
    manager.dispose();
  });
});
