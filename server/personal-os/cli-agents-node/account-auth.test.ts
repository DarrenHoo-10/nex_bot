import { mkdtempSync, mkdirSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import type { CliAuthFlowView } from "../../../shared/cli-agents.ts";
import { CliAccountAuth } from "./account-auth.ts";
import { CliAccountManager } from "./accounts.ts";
import { CliLocalStore } from "./local-store.ts";

let root: string;
let store: CliLocalStore;

beforeEach(() => {
  root = mkdtempSync(path.join(os.tmpdir(), "cli-auth-test-"));
  store = new CliLocalStore(path.join(root, "local.db"));
});

afterEach(() => {
  store.close();
  rmSync(root, { recursive: true, force: true });
});

describe("CliAccountAuth concurrency and generation guards", () => {
  it("blocks duplicate concurrent API key submits synchronously before awaiting", async () => {
    const dir = path.join(root, "codex-work");
    mkdirSync(dir, { recursive: true });
    let releaseFindCli: (() => void) | null = null;
    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      findCli: async () => null,
    });
    const acc = await manager.upsert({ engine: "codex", name: "Work", configDir: dir, sharedHome: false });
    let callCount = 0;
    const auth = new CliAccountAuth({
      accounts: manager,
      findCli: async () => {
        callCount += 1;
        if (callCount === 2) {
          await new Promise<void>((resolve) => { releaseFindCli = resolve; });
        }
        return "codex-fake";
      },
      onUpdate: () => undefined,
      systemProxy: async () => ({}),
    });

    const started = await auth.start({ flowId: "flow-1", accountId: acc.id, method: "apikey" });
    expect(started.phase).toBe("code_input");

    const first = auth.submit({ flowId: "flow-1", value: "sk-test-1" });
    // Second submit while first is still awaiting must reject immediately because phase flipped to `submitting`.
    await expect(auth.submit({ flowId: "flow-1", value: "sk-test-2" })).rejects.toThrow(/当前阶段无法提交/);

    await auth.cancel("flow-1", "cancelled");
    (releaseFindCli as (() => void) | null)?.();
    await first;
    await auth.dispose();
  });

  it("suppresses stale cancellation events when the same flowId is restarted", async () => {
    const dir = path.join(root, "codex-work-2");
    mkdirSync(dir, { recursive: true });
    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      findCli: async () => null,
    });
    const acc = await manager.upsert({ engine: "codex", name: "Work2", configDir: dir, sharedHome: false });
    const events: CliAuthFlowView[] = [];
    const auth = new CliAccountAuth({
      accounts: manager,
      findCli: async () => "codex-fake",
      onUpdate: (ev) => events.push(ev),
      systemProxy: async () => ({}),
    });

    await auth.start({ flowId: "same-id", accountId: acc.id, method: "apikey" });
    events.length = 0;
    const restarted = await auth.start({ flowId: "same-id", accountId: acc.id, method: "apikey" });
    expect(restarted.phase).toBe("code_input");
    expect(events.some((e) => e.phase === "cancelled")).toBe(false);
    await auth.dispose();
  });

  it("rejects a superseded submit RPC instead of returning a stale view for a restarted flowId", async () => {
    const dir = path.join(root, "codex-work-3");
    mkdirSync(dir, { recursive: true });
    let releaseFindCli: (() => void) | null = null;
    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      findCli: async () => null,
    });
    const acc = await manager.upsert({ engine: "codex", name: "Work3", configDir: dir, sharedHome: false });
    let callCount = 0;
    const auth = new CliAccountAuth({
      accounts: manager,
      findCli: async () => {
        callCount += 1;
        if (callCount === 2) {
          await new Promise<void>((resolve) => { releaseFindCli = resolve; });
        }
        return "codex-fake";
      },
      onUpdate: () => undefined,
      systemProxy: async () => ({}),
    });

    await auth.start({ flowId: "reuse-id", accountId: acc.id, method: "apikey" });
    const pendingSubmit = auth.submit({ flowId: "reuse-id", value: "sk-old" });
    // Restart the same flowId while the old submit is still in flight.
    const nextFlow = await auth.start({ flowId: "reuse-id", accountId: acc.id, method: "apikey" });
    expect(nextFlow.phase).toBe("code_input");
    (releaseFindCli as (() => void) | null)?.();
    await expect(pendingSubmit).rejects.toThrow(/替换/);
    await auth.dispose();
  });

  it("rejects a superseded submit when replaced during prepareForUse", async () => {
    const dir = path.join(root, "codex-work-4");
    mkdirSync(dir, { recursive: true });
    const manager = new CliAccountManager({
      store,
      dataDir: path.join(root, "data"),
      homedir: root,
      findCli: async () => null,
    });
    const acc = await manager.upsert({ engine: "codex", name: "Work4", configDir: dir, sharedHome: false });
    let releasePrepare: (() => void) | null = null;
    let prepCalls = 0;
    const origPrepare = manager.prepareForUse.bind(manager);
    manager.prepareForUse = async (resolved) => {
      prepCalls += 1;
      if (prepCalls === 2) {
        await new Promise<void>((resolve) => { releasePrepare = resolve; });
      }
      return origPrepare(resolved);
    };
    const auth = new CliAccountAuth({
      accounts: manager,
      findCli: async () => "codex-fake",
      onUpdate: () => undefined,
      systemProxy: async () => ({}),
    });

    await auth.start({ flowId: "prep-id", accountId: acc.id, method: "apikey" });
    const pendingSubmit = auth.submit({ flowId: "prep-id", value: "sk-old" });
    await Promise.resolve();
    const restarted = await auth.start({ flowId: "prep-id", accountId: acc.id, method: "apikey" });
    expect(restarted.phase).toBe("code_input");
    (releasePrepare as (() => void) | null)?.();
    await expect(pendingSubmit).rejects.toThrow(/替换/);
    await auth.dispose();
  });
});
