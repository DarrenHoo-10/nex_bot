import { mkdtempSync, mkdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import {
  CLAUDE_STRIP_ENV_VARS,
  CliAccountManager,
  HOST_AUTH_STRIP_ENV_VARS,
  assignEnvVars,
  stripEnvVars,
} from "./accounts.ts";
import { CliLocalStore } from "./local-store.ts";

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
