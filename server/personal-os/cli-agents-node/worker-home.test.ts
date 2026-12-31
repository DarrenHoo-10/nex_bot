import {
  existsSync, linkSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, renameSync, rmSync,
  statSync, symlinkSync, unlinkSync, writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";
import { parse } from "smol-toml";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ResolvedAccount } from "./accounts.ts";
import { normalizeFsKey, resolveCodexHomeLayout } from "./codex-shadow-home.ts";
import { renderCodexNativeMcpBlock } from "./native-nex-toml.ts";
import { prepareWorkerHome, workerHome, workerLaunchEnv } from "./worker-home.ts";

const links = vi.hoisted(() => ({ denyFileSymlinks: false }));
vi.mock("node:fs/promises", async importOriginal => {
  const fs = await importOriginal<typeof import("node:fs/promises")>();
  const symlink: typeof fs.symlink = async (target, file, type) => {
    if (links.denyFileSymlinks && type === "file") throw Object.assign(new Error(), { code: "EPERM" });
    return fs.symlink(target, file, type);
  };
  return { ...fs, symlink };
});

const platform = process.platform;
let root: string;
let data: string;
let source: string;

beforeEach(() => {
  root = mkdtempSync(path.join(os.tmpdir(), "nex-worker-"));
  data = path.join(root, "device");
  source = path.join(root, ".claude");
  mkdirSync(source);
});

afterEach(() => {
  links.denyFileSymlinks = false;
  rmSync(root, { recursive: true, force: true });
});

function account(engine: "codex" | "claude", shared?: string): ResolvedAccount {
  const layout = engine === "codex" ? resolveCodexHomeLayout({
    sharedHome: shared ?? source, shadowHome: shared ? source : undefined, platform,
  }) : undefined;
  return {
    row: {
      id: "account-A", engine, builtIn: !shared, name: "A", isDefault: true, team: true,
      sharedHome: !!shared, mainDir: shared ?? "", configDir: source, api: null, createdAt: 1, updatedAt: 1,
    },
    effectiveDir: source, codexLayout: layout,
    continuationKey: layout?.continuationKey ?? `claude:home:${normalizeFsKey(source, platform)}`,
    managed: false, dirLabel: "Original",
  };
}

function write(dir: string, name: string, contents = "original") {
  const file = path.join(dir, name);
  mkdirSync(path.dirname(file), { recursive: true });
  writeFileSync(file, contents);
  return file;
}

function read(dir: string, name: string) {
  return readFileSync(path.join(dir, name), "utf8");
}

describe("worker homes", () => {
  it("derives a stable direct home without I/O, scoped to device, engine, account and both source paths", () => {
    const original = account("codex", path.join(root, "main"));
    const { row } = original;
    const worker = workerHome(data, original, platform);
    expect(worker.row).toBe(row);
    expect(worker.managed).toBe(true);
    expect(worker.continuationKey).not.toBe(original.continuationKey);
    expect(worker.codexLayout).toEqual({
      mode: "direct", sharedHomePath: worker.effectiveDir, effectiveHomePath: worker.effectiveDir, continuationKey: worker.continuationKey,
    });
    expect(original.codexLayout?.mode).toBe("authOverlay");
    const dir = (a: ResolvedAccount) => workerHome(data, a, platform).effectiveDir;
    expect(dir({ ...original, row: { ...row, name: "renamed", updatedAt: 2 } })).toBe(worker.effectiveDir);
    for (const other of [
      { ...original, row: { ...row, id: "B" } },
      { ...original, row: { ...row, createdAt: 2 } },
      { ...original, effectiveDir: path.join(root, "shadow2") },
      account("codex", path.join(root, "other")), account("claude"),
    ]) expect(dir(other)).not.toBe(worker.effectiveDir);
    expect(workerHome(root, original, platform).effectiveDir).not.toBe(worker.effectiveDir);
    expect(workerHome(data, account("claude"), platform).codexLayout).toBeUndefined();
    const untrusted = dir({ ...original, row: { ...row, id: "../../escaped" } });
    expect(path.dirname(untrusted)).toBe(path.join(data, "workers", "codex"));
    expect(existsSync(data)).toBe(false);
  });

  it("takes overlay login only from the shadow, shares selected resources and pins all Codex storage", async () => {
    const main = path.join(root, "shared");
    const original = account("codex", main);
    const auth = write(source, "auth.json", "shadow-login");
    write(main, "auth.json", "wrong-login");
    write(main, ".credentials.json", "mcp-login");
    const config = [
      'model = "local"', 'sqlite_home = "/other/home"', 'log_dir = "/outside"',
      '[profiles.work]', 'sqlite_home = "/other/profile"', '[mcp_servers.my_server]', 'command = "local-mcp"',
      'env = { GITHUB_TOKEN = "secret", LANG = "en" }', '[plugins."sample@market"]', "enabled = true",
      renderCodexNativeMcpBlock({ node: process.execPath, mcpScript: path.join(root, "nex-mcp.mjs") }),
    ].join("\n");
    write(main, "config.toml", config);
    const assets = ["skills/a/SKILL.md", "AGENTS.md", "plugins/cache/example/file", ".tmp/bundled-marketplaces/openai-bundled/plugin"];
    for (const file of assets) write(main, file);
    const privateFiles = [
      "sessions/rollout.jsonl", "archived_sessions/old.jsonl", "session_index.jsonl", "history.jsonl",
      "state_5.sqlite", "state_5.sqlite-wal", "sqlite/state", "thread-writer-locks/l", "auth.lock",
      "app-server-control/sock", "mcp-oauth-locks/l", "plugins/lock", ".tmp/sock", "unknown",
    ];
    for (const file of privateFiles) write(main, file);
    const worker = await prepareWorkerHome(data, original, platform);
    expect(worker).toEqual(workerHome(data, original, platform));
    const home = worker.effectiveDir;
    expect(read(home, "auth.json")).toBe("shadow-login");
    expect(statSync(path.join(home, "auth.json"), { bigint: true }).ino).toBe(statSync(auth, { bigint: true }).ino);
    expect(read(home, ".credentials.json")).toBe("mcp-login");
    for (const file of assets) expect(read(home, file)).toBe("original");
    for (const file of privateFiles) expect(existsSync(path.join(home, file))).toBe(false);
    const toml = read(home, "config.toml");
    expect(parse(toml)).toMatchObject({
      model: "local", sqlite_home: home, log_dir: path.join(home, "log"),
      mcp_servers: { my_server: { command: "local-mcp", env: { LANG: "en" } } }, plugins: { "sample@market": { enabled: true } },
    });
    expect(toml).not.toMatch(/secret|\/other|\/outside|nexbot_native/);
    write(home, "history.jsonl", "worker");
    write(home, "config.toml", 'model = "worker"');
    expect(read(main, "history.jsonl")).toBe("original");
    expect(read(main, "config.toml")).toBe(config);
    unlinkSync(auth);
    await prepareWorkerHome(data, original, platform);
    expect(existsSync(path.join(home, "auth.json"))).toBe(false);
    expect(read(home, "history.jsonl")).toBe("worker");
  });

  it("refreshes Claude settings and MCP without carrying projects or overwriting worker history", async () => {
    const original = account("claude");
    const global = JSON.stringify({
      hasCompletedOnboarding: true, projects: { private: { history: ["old"] } }, primaryApiKey: "old-key",
      mcpServers: { example: { command: "stdio", env: { API_KEY: "old-key" } } },
    });
    write(root, ".claude.json", global);
    write(source, ".credentials.json", "login");
    write(source, "settings.json", JSON.stringify({
      model: "a", enabledPlugins: { "x@y": true }, autoMemoryDirectory: "/outside", plansDirectory: "/outside",
      env: { Claude_Config_Dir: "/outside", ANTHROPIC_AUTH_TOKEN: "old-key", LANG: "en" },
    }));
    write(source, "plugins/installed_plugins.json", '{"plugins":{"x@y":[]}}');
    write(source, "commands/example.md");
    write(source, "projects/private/chat.jsonl");
    write(source, "sessions/42.json");
    const { effectiveDir: home } = await prepareWorkerHome(data, original, platform);
    expect(read(home, ".credentials.json")).toBe("login");
    expect(read(home, "commands/example.md")).toBe("original");
    expect(read(home, "plugins/installed_plugins.json")).toContain("x@y");
    expect(JSON.parse(read(home, "settings.json"))).toEqual({ model: "a", enabledPlugins: { "x@y": true }, env: { LANG: "en" } });
    expect(JSON.parse(read(home, ".claude.json"))).toEqual({ hasCompletedOnboarding: true, mcpServers: { example: { command: "stdio", env: {} } } });
    for (const name of ["projects", "sessions"]) expect(existsSync(path.join(home, name))).toBe(false);
    write(home, "projects/work/chat.jsonl", "worker");
    write(home, ".claude.json", '{"projects":{"work":{}}}');
    write(source, ".claude.json", '{"mcpServers":{"new":{"command":"new"}}}');
    write(source, "settings.json", '{"model":"b"}');
    await prepareWorkerHome(data, original, platform);
    expect(JSON.parse(read(home, ".claude.json"))).toEqual({ projects: { work: {} }, mcpServers: { new: { command: "new" } } });
    expect(read(home, "projects/work/chat.jsonl")).toBe("worker");
    expect(read(home, "settings.json")).toBe('{"model":"b"}');
    expect(read(root, ".claude.json")).toBe(global);
    const alias = { ...original, row: { ...original.row, builtIn: false, api: { baseUrl: "https://example.test", keyHint: "hint" } } };
    const api = await prepareWorkerHome(data, alias, platform);
    expect(api.effectiveDir).not.toBe(home);
    expect(existsSync(path.join(api.effectiveDir, ".credentials.json"))).toBe(false);
  });

  it("serializes concurrent refreshes, follows atomic credential rotation, and drops a removed login", async () => {
    links.denyFileSymlinks = platform === "win32";
    const original = account("codex");
    const auth = write(source, "auth.json", "first");
    write(source, "skills/a/SKILL.md");
    const prepare = () => prepareWorkerHome(data, original, platform);
    const workers = await Promise.all(Array.from({ length: 6 }, prepare));
    const home = workers[0].effectiveDir;
    expect(workers.every(row => row.effectiveDir === home)).toBe(true);
    expect(realpathSync(path.join(home, "skills"))).toBe(realpathSync(path.join(source, "skills")));
    const linked = path.join(home, "auth.json");
    if (platform === "win32") expect(lstatSync(linked).isSymbolicLink()).toBe(false);
    else expect(lstatSync(linked).isSymbolicLink()).toBe(true);
    renameSync(write(source, "next", "second"), auth);
    await Promise.all([prepare(), prepare()]);
    expect(read(home, "auth.json")).toBe("second");
    expect(statSync(linked, { bigint: true }).ino).toBe(statSync(auth, { bigint: true }).ino);
    unlinkSync(auth);
    await prepare();
    expect(lstatSync(linked, { throwIfNoEntry: false })).toBeUndefined();
  });

  it("keeps Claude authentication in the launch environment and never borrows it for an API alias", async () => {
    const original = account("claude");
    write(source, "settings.json", JSON.stringify({ env: {
      ANTHROPIC_AUTH_TOKEN: "first-login", ANTHROPIC_CUSTOM_HEADERS: "X-Auth: private-header",
      ANTHROPIC_BASE_URL: "https://one.example", ANTHROPIC_DEFAULT_SONNET_MODEL: "custom",
      CLAUDE_CONFIG_DIR: "/other", NEX_SESSION: "private-session", BASH_ENV: "ignore", LANG: "en",
    } }));
    const worker = await prepareWorkerHome(data, original, platform);
    const env = workerLaunchEnv(original);
    expect(env).toEqual({
      ANTHROPIC_AUTH_TOKEN: "first-login", ANTHROPIC_CUSTOM_HEADERS: "X-Auth: private-header",
      ANTHROPIC_BASE_URL: "https://one.example", ANTHROPIC_DEFAULT_SONNET_MODEL: "custom",
      ANTHROPIC_API_KEY: "", CLAUDE_CODE_OAUTH_TOKEN: "",
    });
    expect(workerLaunchEnv(worker)).toEqual(env);
    expect(JSON.stringify(worker)).not.toContain("first-login");
    expect(read(worker.effectiveDir, "settings.json")).not.toMatch(/first-login|private-header|private-session|one\.example/);
    const alias = { ...original, row: { ...original.row, api: { baseUrl: "https://two.example", keyHint: "hint" } } };
    expect(workerLaunchEnv(alias)).toEqual({});
    write(source, "settings.json", '{"env":{"ANTHROPIC_API_KEY":"second-login"}}');
    expect(workerLaunchEnv(worker)).toMatchObject({ ANTHROPIC_API_KEY: "second-login", ANTHROPIC_AUTH_TOKEN: "" });
    write(source, "settings.json", '{"env":{"ANTHROPIC_API_KEY":"invalid-login"');
    expect(() => workerLaunchEnv(original)).toThrow(/^无法安全读取工人账号的模型配置$/);
  });

  it("uses Codex environment references for the selected provider without dropping existing references", async () => {
    const main = path.join(root, "shared");
    const original = account("codex", main);
    write(main, "config.toml", [
      'model_provider = "local"', '[model_providers.local]', 'base_url = "https://one.example"',
      'experimental_bearer_token = "provider-key"', 'http_headers = { "X-Auth" = "private-header" }',
      'env_http_headers = { Authorization = "EXISTING_HEADER" }',
      '[model_providers.other]', 'experimental_bearer_token = "other-secret"',
      '[model_providers.external]', 'env_key = "EXTERNAL_KEY"',
    ].join("\n"));
    const worker = await prepareWorkerHome(data, original, platform);
    const config = read(worker.effectiveDir, "config.toml");
    expect(config).not.toMatch(/provider-key|private-header|other-secret/);
    const providers = parse(config).model_providers as Record<string, { env_key: string; env_http_headers: Record<string, string> }>;
    expect(providers.external.env_key).toBe("EXTERNAL_KEY");
    expect(providers.local.env_http_headers.Authorization).toBe("EXISTING_HEADER");
    expect(workerLaunchEnv(original)).toEqual({
      [providers.local.env_key]: "provider-key",
      [providers.local.env_http_headers["X-Auth"]]: "private-header",
    });
    expect(workerLaunchEnv(worker)).toEqual(workerLaunchEnv(original));
  });

  it("accepts junction-backed skills and plugins alongside existing CLI-generated resources on repeated launches", async () => {
    const original = account("claude");
    const home = workerHome(data, original, platform).effectiveDir;
    write(home, "skills/.system/SKILL.md", "local");
    write(home, "plugins/cache/local/file", "installed");
    write(home, "plugins/known_marketplaces.json", '{"local":true}');
    const external = path.join(root, "assets");
    write(external, "skills/shared/SKILL.md");
    write(external, "plugins/cache/shared/file");
    write(external, "plugins/installed_plugins.json", '{"plugins":{}}');
    write(external, "plugins/marketplaces/example/file");
    for (const dir of ["skills", "plugins"]) {
      symlinkSync(path.join(external, dir), path.join(source, dir), platform === "win32" ? "junction" : "dir");
    }
    for (let i = 0; i < 2; i++) {
      await prepareWorkerHome(data, original, platform);
      expect(read(home, "skills/.system/SKILL.md")).toBe("local");
      expect(read(home, "skills/shared/SKILL.md")).toBe("original");
      expect(read(home, "plugins/cache/local/file")).toBe("installed");
      expect(read(home, "plugins/cache/shared/file")).toBe("original");
      expect(read(home, "plugins/marketplaces/example/file")).toBe("original");
      expect(read(home, "plugins/installed_plugins.json")).toBe('{"plugins":{}}');
      expect(read(home, "plugins/known_marketplaces.json")).toBe('{"local":true}');
    }
  });

  it("rejects redirected worker roots and shared history without touching the target", async () => {
    const original = account("codex");
    await expect(prepareWorkerHome(path.join(source, "nested"), original, platform)).rejects.toThrow("工人目录");
    expect(existsSync(path.join(source, "nested"))).toBe(false);
    const home = workerHome(data, original, platform).effectiveDir;
    const history = write(source, "history.jsonl");
    mkdirSync(path.dirname(home), { recursive: true });
    symlinkSync(source, home, platform === "win32" ? "junction" : "dir");
    const prepare = () => prepareWorkerHome(data, original, platform);
    await expect(prepare()).rejects.toThrow("工人目录");
    unlinkSync(home);
    mkdirSync(home);
    linkSync(history, path.join(home, "history.jsonl"));
    await expect(prepare()).rejects.toThrow("工人目录");
    expect(read(source, "history.jsonl")).toBe("original");
    expect(existsSync(path.join(source, "config.toml"))).toBe(false);
  });

  it("refuses a resource junction into the original history even below the plugin root", async () => {
    const original = account("claude");
    write(source, "projects/personal/chat.jsonl");
    mkdirSync(path.join(source, "plugins"));
    symlinkSync(path.join(source, "projects"), path.join(source, "plugins", "cache"), platform === "win32" ? "junction" : "dir");
    await expect(prepareWorkerHome(data, original, platform)).rejects.toThrow("工人目录");
    expect(read(source, "projects/personal/chat.jsonl")).toBe("original");
  });

  it("pins app-server paths before a built-in home exists and leaves the source absent", async () => {
    source = path.join(root, "empty");
    const original = account("codex");
    const { effectiveDir: home } = await prepareWorkerHome(data, original, platform);
    expect(parse(read(home, "config.toml"))).toEqual({ sqlite_home: home, log_dir: path.join(home, "log") });
    expect(existsSync(source)).toBe(false);
  });

  it("skips only unsafe Codex MCP commands and keeps reference-based servers on repeated launches", async () => {
    const original = account("codex");
    const config = [
      'model = "local"',
      '[mcp_servers.good]', 'url = "https://example.test/mcp"', 'bearer_token_env_var = "SERVER_TOKEN"',
      '[mcp_servers.unsafe]', 'command = "local"', 'args = ["--token", "private-value"]',
      '[mcp_servers.query]', 'url = "https://example.test/mcp?api_key=private-query"',
      '[mcp_servers.invalid]', 'env_http_headers = { Authorization = "Bearer private-header" }',
    ].join("\n");
    write(source, "config.toml", config);
    for (let i = 0; i < 2; i++) {
      const worker = await prepareWorkerHome(data, original, platform);
      const toml = read(worker.effectiveDir, "config.toml");
      expect(toml).not.toContain("private-");
      expect(parse(toml).mcp_servers).toEqual({ good: { url: "https://example.test/mcp", bearer_token_env_var: "SERVER_TOKEN" } });
      expect(workerLaunchEnv(original)).toEqual({});
      expect(read(source, "config.toml")).toBe(config);
    }
  });

  it("isolates unsafe Claude MCP entries from the login, global preferences and other servers", async () => {
    const original = account("claude");
    const good = { command: "local", args: ["--stdio"] };
    const mcpServers = {
      good,
      unsafe: { command: "local", args: ["--api-key=private-arg"] },
      header: { command: "client", args: ["-H", "X-Api-Key: private-header"] },
      query: { url: "https://example.test/?access_token=private-query" },
    };
    write(source, ".mcp.json", JSON.stringify({ mcpServers }));
    write(source, ".claude.json", JSON.stringify({ hasCompletedOnboarding: true, mcpServers }));
    write(source, "settings.json", JSON.stringify({ env: { ANTHROPIC_AUTH_TOKEN: "private-login" }, mcpServers }));
    for (let i = 0; i < 2; i++) {
      const worker = await prepareWorkerHome(data, original, platform);
      for (const name of [".mcp.json", ".claude.json", "settings.json"]) {
        const content = read(worker.effectiveDir, name);
        expect(content).not.toContain("private-");
        expect(JSON.parse(content).mcpServers).toEqual({ good });
      }
      expect(JSON.parse(read(worker.effectiveDir, ".claude.json")).hasCompletedOnboarding).toBe(true);
      expect(workerLaunchEnv(worker).ANTHROPIC_AUTH_TOKEN).toBe("private-login");
    }
  });

  it("does not expose parser errors and allows a later launch after repair", async () => {
    const original = account("codex");
    write(source, "config.toml", 'token = "private-value');
    const prepare = () => prepareWorkerHome(data, original, platform);
    await expect(prepare()).rejects.toThrow(/^无法安全准备工人目录[^a-z]*$/);
    write(source, "config.toml", '[model_providers.primary]\nbase_url = "https://example.test/?token=private-value"');
    await expect(prepare()).rejects.toThrow(/^无法安全准备工人目录[^a-z]*$/);
    expect(existsSync(path.join(workerHome(data, original, platform).effectiveDir, "config.toml"))).toBe(false);
    write(source, "config.toml", 'model = "local"');
    await expect(prepare()).resolves.toEqual(workerHome(data, original, platform));
  });
});
