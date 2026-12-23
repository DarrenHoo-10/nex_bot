// Named worktree aliases: Core SQLite persistence, path normalization, stale
// detection, route enrichment (`/branches`, `/sessions/git`), and CRUD routes.
import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { classifyWorktreePath, normalizeWorktreePathKey, parseCliGitBranches, suggestWorktreeAlias, } from "../../../shared/cli-agents.ts";
import { CoreStore } from "../store.ts";
import { CliAgentRoutes } from "./routes.ts";
import { CliWorktreeAliasStore } from "./worktree-aliases.ts";
const cleanups = [];
afterEach(() => {
    for (const fn of cleanups.splice(0).reverse())
        fn();
});
function tempStore() {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-wt-aliases-"));
    const store = new CoreStore(dir, randomBytes(32), "test-token");
    cleanups.push(() => {
        store.close();
        rmSync(dir, { recursive: true, force: true });
    });
    return store;
}
describe("worktree path helpers", () => {
    it("normalizes separators, long-path prefixes, and case", () => {
        expect(normalizeWorktreePathKey("\\\\?\\D:\\ProgrammingProjects\\nex_bot\\")).toBe("d:/programmingprojects/nex_bot");
        expect(normalizeWorktreePathKey("d:/ProgrammingProjects/nex_bot")).toBe("d:/programmingprojects/nex_bot");
        expect(normalizeWorktreePathKey("/Users/dev/repo/")).toBe("/users/dev/repo");
    });
    it("classifies local worktrees vs third-party tool / team worktrees", () => {
        expect(classifyWorktreePath("D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\feat-long-term-opt-bb68a288"))
            .toEqual({ kind: "local", folder: "feat-long-term-opt-bb68a288" });
        expect(classifyWorktreePath("C:\\Users\\Admin\\.codex\\worktrees\\4e67\\nex_bot"))
            .toEqual({ kind: "tool", tool: "Codex", folder: "4e67/nex_bot" });
        expect(classifyWorktreePath("C:\\Users\\Admin\\.gemini\\antigravity\\worktrees\\nex_bot\\opt_ui"))
            .toEqual({ kind: "tool", tool: "Gemini", folder: "opt_ui" });
        expect(classifyWorktreePath("/work/repo/.claude/worktrees/quick"))
            .toEqual({ kind: "tool", tool: "Claude", folder: "quick" });
        expect(suggestWorktreeAlias({ path: "/work/wt/feat-long-term", branch: "feat/long-term-opt" }))
            .toBe("long term opt");
    });
});
describe("CliWorktreeAliasStore & routes", () => {
    it("persists aliases, merges live branch & stale flags, and renames/removes without touching disk", () => {
        const store = tempStore();
        const aliases = new CliWorktreeAliasStore(store);
        const repo = "D:\\ProgrammingProjects\\nex_bot";
        const wt1 = "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\feat-long-term-opt-bb68a288";
        const wt2 = "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\old-deleted-wt";
        const saved1 = aliases.upsert({ deviceId: "dev1", repoRoot: repo, path: wt1, name: "长期优化工作树" });
        const saved2 = aliases.upsert({ deviceId: "dev1", repoRoot: repo, path: wt2, name: "已删除工作树" });
        // Upserting the same path with different separator/casing updates the existing row
        const updated1 = aliases.upsert({
            deviceId: "dev1",
            repoRoot: "d:/ProgrammingProjects/nex_bot/",
            path: "d:/ProgrammingProjects/.nexbot-worktrees/nex_bot/feat-long-term-opt-bb68a288",
            name: "长期优化主树",
        });
        expect(updated1.id).toBe(saved1.id);
        const merged = aliases.listForRepo("dev1", repo, [
            { path: repo, branch: "main" },
            { path: wt1, branch: "feat/long-term-opt" },
        ]);
        expect(merged).toHaveLength(2);
        expect(merged[0]).toMatchObject({ id: saved1.id, name: "长期优化主树", branch: "feat/long-term-opt" });
        expect(merged[0].stale).toBeUndefined();
        expect(merged[1]).toMatchObject({ id: saved2.id, name: "已删除工作树", stale: true });
        const renamed = aliases.rename(saved1.id, "长期优化工作树");
        expect(renamed?.name).toBe("长期优化工作树");
        expect(aliases.findByPath("dev1", wt1)?.name).toBe("长期优化工作树");
        expect(aliases.remove(saved2.id)).toBe(true);
        expect(aliases.remove("missing")).toBe(false);
        expect(aliases.listForRepo("dev1", repo)).toHaveLength(1);
    });
    it("enriches /branches and /sessions/git and validates /start branchCreate", async () => {
        const store = tempStore();
        const repo = "/work/repo";
        const wt = "/work/.nexbot-worktrees/repo/long-term";
        const hub = {
            branches: vi.fn().mockResolvedValue({
                git: true,
                current: "main",
                branches: ["main", "feat/long-term"],
                worktrees: [
                    { path: repo, branch: "main" },
                    { path: wt, branch: "feat/long-term" },
                ],
            }),
            git: vi.fn().mockResolvedValue({
                source: "worktree",
                project: repo,
                worktree: wt,
                branch: "feat/long-term",
                head: "d15f04cb",
                files: [],
                added: 0,
                removed: 0,
            }),
            session: vi.fn().mockReturnValue({ cwd: wt }),
            start: vi.fn().mockResolvedValue({ key: "dev1:claude:s1" }),
        };
        const routes = new CliAgentRoutes(hub, store);
        const saved = await routes.handle({
            method: "POST",
            pathname: "/api/cli-agents/worktrees",
            search: new URLSearchParams(),
            sessionId: "sess1",
            owner: true,
            data: { deviceId: "dev1", repoRoot: repo, path: wt, name: "长期优化工作树" },
        });
        expect(saved?.status).toBe(200);
        const worktreeId = saved?.body?.worktree?.id ?? "";
        expect(worktreeId).not.toBe("");
        const branchesRes = await routes.handle({
            method: "GET",
            pathname: "/api/cli-agents/branches",
            search: new URLSearchParams({ deviceId: "dev1", cwd: repo }),
            sessionId: "sess1",
            owner: true,
        });
        expect(branchesRes?.status).toBe(200);
        const parsed = parseCliGitBranches(branchesRes?.body);
        expect(parsed?.repoRoot).toBe(repo);
        expect(parsed?.namedWorktrees).toHaveLength(1);
        expect(parsed?.namedWorktrees?.[0]).toMatchObject({
            id: worktreeId,
            name: "长期优化工作树",
            branch: "feat/long-term",
        });
        const gitRes = await routes.handle({
            method: "GET",
            pathname: "/api/cli-agents/sessions/git",
            search: new URLSearchParams({ key: "dev1:claude:s1" }),
            sessionId: "sess1",
            owner: true,
        });
        expect(gitRes?.status).toBe(200);
        expect(gitRes?.body?.worktreeName).toBe("长期优化工作树");
        // branchCreate without branch is rejected
        const badStart = await routes.handle({
            method: "POST",
            pathname: "/api/cli-agents/start",
            search: new URLSearchParams(),
            sessionId: "sess1",
            owner: true,
            data: { deviceId: "dev1", engine: "claude", cwd: wt, branchCreate: true },
        });
        expect(badStart?.status).toBe(400);
        // branchCreate with branch forwards to hub.start
        const goodStart = await routes.handle({
            method: "POST",
            pathname: "/api/cli-agents/start",
            search: new URLSearchParams(),
            sessionId: "sess1",
            owner: true,
            data: { deviceId: "dev1", engine: "claude", cwd: wt, branch: "feat/opt-2", branchCreate: true },
        });
        expect(goodStart?.status).toBe(200);
        expect(hub.start).toHaveBeenCalledWith("sess1", "dev1", "claude", wt, undefined, {}, false, "feat/opt-2", undefined, undefined, undefined, true);
    });
    it("auto-saves new worktrees with custom or random names and orders by last_used_at descending", async () => {
        const store = tempStore();
        const repo = "/work/repo";
        const wtCustom = "/work/.nexbot-worktrees/repo/feat-pay-11111111";
        const wtRandom = "/work/.nexbot-worktrees/repo/feat-rnd-22222222";
        const startWorktree = vi.fn()
            .mockResolvedValueOnce({ key: "dev1:claude:s-custom", cwd: wtCustom })
            .mockResolvedValueOnce({ key: "dev1:claude:s-random", cwd: wtRandom })
            .mockResolvedValueOnce({ key: "dev1:claude:s-random", cwd: wtRandom });
        const hub = {
            branches: vi.fn().mockResolvedValue({
                git: true,
                current: "main",
                branches: ["main", "feat/pay", "feat/rnd"],
                worktrees: [
                    { path: repo, branch: "main" },
                    { path: wtCustom, branch: "feat/pay" },
                    { path: wtRandom, branch: "feat/rnd" },
                ],
            }),
            session: vi.fn((key) => {
                if (key === "dev1:claude:s-custom")
                    return { deviceId: "dev1", cwd: wtCustom, repoRoot: repo };
                if (key === "dev1:claude:s-random")
                    return { deviceId: "dev1", cwd: wtRandom, repoRoot: repo };
                return undefined;
            }),
            startWorktree,
            send: vi.fn().mockResolvedValue({ turn: 1, started: true }),
        };
        const routes = new CliAgentRoutes(hub, store);
        // 1. Custom worktreeName is persisted automatically
        const customStart = await routes.handle({
            method: "POST",
            pathname: "/api/cli-agents/start",
            search: new URLSearchParams(),
            sessionId: "sess1",
            owner: true,
            data: {
                deviceId: "dev1",
                engine: "claude",
                cwd: repo,
                worktreeBranch: "feat/pay",
                worktreeName: "支付重构",
                requestId: "req-custom-1",
            },
        });
        expect(customStart?.status).toBe(200);
        // 2. Omitting worktreeName auto-generates a random name and persists it
        const randomStart = await routes.handle({
            method: "POST",
            pathname: "/api/cli-agents/start",
            search: new URLSearchParams(),
            sessionId: "sess1",
            owner: true,
            data: {
                deviceId: "dev1",
                engine: "claude",
                cwd: repo,
                worktreeBranch: "feat/rnd",
                requestId: "req-random-1",
            },
        });
        expect(randomStart?.status).toBe(200);
        const list1 = parseCliGitBranches((await routes.handle({
            method: "GET",
            pathname: "/api/cli-agents/branches",
            search: new URLSearchParams({ deviceId: "dev1", cwd: repo }),
            sessionId: "sess1",
            owner: true,
        }))?.body);
        expect(list1?.namedWorktrees).toHaveLength(2);
        const randomEntry = list1?.namedWorktrees?.find((entry) => entry.path === wtRandom);
        expect(randomEntry?.name).toMatch(/^工作树-[a-z0-9]{6}$/);
        // Retry of the random worktree without a custom name preserves its generated name
        await routes.handle({
            method: "POST",
            pathname: "/api/cli-agents/start",
            search: new URLSearchParams(),
            sessionId: "sess1",
            owner: true,
            data: {
                deviceId: "dev1",
                engine: "claude",
                cwd: repo,
                worktreeBranch: "feat/rnd",
                requestId: "req-random-1",
            },
        });
        const afterRetry = parseCliGitBranches((await routes.handle({
            method: "GET",
            pathname: "/api/cli-agents/branches",
            search: new URLSearchParams({ deviceId: "dev1", cwd: repo }),
            sessionId: "sess1",
            owner: true,
        }))?.body);
        expect(afterRetry?.namedWorktrees?.find((entry) => entry.path === wtRandom)?.name).toBe(randomEntry?.name);
        // 3. Explicit recency check: make custom older, then send a message in custom -> moves back to #1
        store.run("UPDATE cli_worktree_aliases SET last_used_at = 1000, updated_at = 1000 WHERE path = ?", wtCustom);
        store.run("UPDATE cli_worktree_aliases SET last_used_at = 2000, updated_at = 2000 WHERE path = ?", wtRandom);
        // Renaming the older worktree does not disturb last_used_at recency ordering
        const customId = afterRetry.namedWorktrees.find((entry) => entry.path === wtCustom).id;
        await routes.handle({
            method: "POST",
            pathname: "/api/cli-agents/worktrees/rename",
            search: new URLSearchParams(),
            sessionId: "sess1",
            owner: true,
            data: { id: customId, name: "支付核心重构" },
        });
        const afterRename = parseCliGitBranches((await routes.handle({
            method: "GET",
            pathname: "/api/cli-agents/branches",
            search: new URLSearchParams({ deviceId: "dev1", cwd: repo }),
            sessionId: "sess1",
            owner: true,
        }))?.body);
        expect(afterRename?.namedWorktrees?.map((entry) => entry.path)).toEqual([wtRandom, wtCustom]);
        // Sending a message to the session inside wtCustom updates last_used_at and moves it to the top
        const sendRes = await routes.handle({
            method: "POST",
            pathname: "/api/cli-agents/send",
            search: new URLSearchParams(),
            sessionId: "sess1",
            owner: true,
            data: { key: "dev1:claude:s-custom", text: "继续" },
        });
        expect(sendRes?.status).toBe(200);
        const afterSend = parseCliGitBranches((await routes.handle({
            method: "GET",
            pathname: "/api/cli-agents/branches",
            search: new URLSearchParams({ deviceId: "dev1", cwd: repo }),
            sessionId: "sess1",
            owner: true,
        }))?.body);
        expect(afterSend?.namedWorktrees?.map((entry) => entry.name)).toEqual(["支付核心重构", randomEntry.name]);
        // Rejects worktreeName without worktreeBranch
        const badName = await routes.handle({
            method: "POST",
            pathname: "/api/cli-agents/start",
            search: new URLSearchParams(),
            sessionId: "sess1",
            owner: true,
            data: { deviceId: "dev1", engine: "claude", cwd: repo, worktreeName: "孤立名称" },
        });
        expect(badName?.status).toBe(400);
    });
});
