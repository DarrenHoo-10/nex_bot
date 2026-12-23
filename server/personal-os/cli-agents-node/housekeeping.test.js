// Disk housekeeping against real temporary folders and git repositories.
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { cleanTempAttachments, pruneWorktrees, worktreeBases } from "./housekeeping.ts";
const DAY = 24 * 60 * 60 * 1000;
const cleanups = [];
afterEach(() => { for (const cleanup of cleanups.splice(0).reverse())
    cleanup(); });
function tempDir(prefix) {
    const root = mkdtempSync(path.join(os.tmpdir(), prefix));
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));
    return root;
}
function age(target, ms) {
    const when = new Date(Date.now() - ms);
    utimesSync(target, when, when);
}
describe("cleanTempAttachments", () => {
    it("removes week-old attachment folders and videos and keeps recent ones", async () => {
        const tmp = tempDir("nex-housekeeping-");
        const root = path.join(tmp, "nexbot-attachments");
        mkdirSync(path.join(root, "claude-old"), { recursive: true });
        writeFileSync(path.join(root, "claude-old", "a.png"), "x");
        mkdirSync(path.join(root, "codex-new"));
        mkdirSync(path.join(root, "agy-videos"));
        writeFileSync(path.join(root, "agy-videos", "old.mp4"), "x");
        writeFileSync(path.join(root, "agy-videos", "new.mp4"), "x");
        age(path.join(root, "claude-old"), 8 * DAY);
        age(path.join(root, "agy-videos", "old.mp4"), 8 * DAY);
        age(path.join(root, "agy-videos"), 30 * DAY);
        const removed = await cleanTempAttachments({ tmpdir: tmp });
        expect(removed.map((file) => path.relative(root, file)).sort()).toEqual([path.join("agy-videos", "old.mp4"), "claude-old"]);
        expect(existsSync(path.join(root, "codex-new"))).toBe(true);
        expect(existsSync(path.join(root, "agy-videos", "new.mp4"))).toBe(true);
    });
    it("does nothing when the folder is missing", async () => {
        expect(await cleanTempAttachments({ tmpdir: tempDir("nex-housekeeping-") })).toEqual([]);
    });
});
describe("worktreeBases", () => {
    it("finds the .nexbot-worktrees/<repo> folders sessions run in", () => {
        const rows = [
            { cwd: "D:\\work\\.nexbot-worktrees\\app\\feat-1234\\src", state: "idle", lastActivityAt: 0 },
            { cwd: "D:\\work\\.nexbot-worktrees\\app\\feat-5678", state: "stopped", lastActivityAt: 0 },
            { cwd: "D:\\work\\app", state: "idle", lastActivityAt: 0 },
        ];
        expect(worktreeBases(rows, "win32")).toEqual(["D:\\work\\.nexbot-worktrees\\app"]);
    });
});
describe("pruneWorktrees", () => {
    function setup() {
        const parent = tempDir("nex-housekeeping-git-");
        const repo = path.join(parent, "app");
        mkdirSync(repo);
        const env = { ...process.env, GIT_CONFIG_GLOBAL: path.join(parent, "gitconfig"), GIT_CONFIG_NOSYSTEM: "1" };
        const git = async (cwd, args) => execFileSync("git", ["-C", cwd, "-c", "user.name=t", "-c", "user.email=t@example.test", "-c", "commit.gpgsign=false", ...args], { encoding: "utf8", env, windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
        const run = (cwd, ...args) => execFileSync("git", ["-C", cwd, "-c", "user.name=t", "-c", "user.email=t@example.test", "-c", "commit.gpgsign=false", ...args], { encoding: "utf8", env, windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
        run(repo, "init", "-b", "main");
        writeFileSync(path.join(repo, "a.txt"), "a\n");
        run(repo, "add", "a.txt");
        // an old commit, so the trees branched from it look idle
        const old = new Date(Date.now() - 30 * DAY).toISOString();
        execFileSync("git", ["-C", repo, "-c", "user.name=t", "-c", "user.email=t@example.test", "-c", "commit.gpgsign=false", "commit", "-m", "init"], { env: { ...env, GIT_AUTHOR_DATE: old, GIT_COMMITTER_DATE: old }, windowsHide: true, stdio: "ignore" });
        const base = path.join(parent, ".nexbot-worktrees", "app");
        const tree = (name, branch) => {
            const dir = path.join(base, name);
            run(repo, "worktree", "add", "-b", branch, dir, "main");
            return dir;
        };
        const backdate = (dir) => {
            const gitDir = run(dir, "rev-parse", "--path-format=absolute", "--git-dir").trim();
            age(path.join(gitDir, "index"), 20 * DAY);
            age(dir, 20 * DAY);
        };
        return { repo, base, tree, backdate, git, run };
    }
    it("removes an old, clean, merged tree and its branch, and keeps the rest", async () => {
        const { repo, base, tree, backdate, git, run } = setup();
        const merged = tree("merged-aaaa1111", "feat/merged");
        const dirty = tree("dirty-bbbb2222", "feat/dirty");
        writeFileSync(path.join(dirty, "untracked.txt"), "x");
        const used = tree("used-cccc3333", "feat/used");
        tree("fresh-dddd4444", "feat/fresh");
        for (const dir of [merged, dirty, used])
            backdate(dir);
        const unmerged = tree("unmerged-eeee5555", "feat/unmerged");
        writeFileSync(path.join(unmerged, "b.txt"), "b\n");
        run(unmerged, "add", "b.txt");
        const old = new Date(Date.now() - 20 * DAY).toISOString();
        execFileSync("git", ["-C", unmerged, "-c", "user.name=t", "-c", "user.email=t@example.test", "-c", "commit.gpgsign=false", "commit", "-m", "wip"], { env: { ...process.env, GIT_CONFIG_NOSYSTEM: "1", GIT_AUTHOR_DATE: old, GIT_COMMITTER_DATE: old }, windowsHide: true, stdio: "ignore" });
        backdate(unmerged);
        const rows = [
            { cwd: used, state: "stopped", lastActivityAt: Date.now() - 30 * DAY },
            { cwd: merged, state: "stopped", lastActivityAt: Date.now() - 30 * DAY, archived: true },
        ];
        const result = await pruneWorktrees({ rows, git });
        expect(result.removed).toEqual([merged]);
        const reasons = Object.fromEntries(result.skipped.map((entry) => [path.basename(entry.dir), entry.reason]));
        expect(reasons).toEqual({
            "dirty-bbbb2222": "dirty",
            "fresh-dddd4444": "recent",
            "unmerged-eeee5555": "unmerged",
            "used-cccc3333": "in_use",
        });
        expect(existsSync(merged)).toBe(false);
        expect(existsSync(path.join(dirty, "untracked.txt"))).toBe(true);
        expect(run(repo, "branch", "--list", "feat/merged").trim()).toBe("");
        expect(run(repo, "branch", "--list", "feat/unmerged").trim()).not.toBe("");
        expect(existsSync(base)).toBe(true);
    });
    it("never touches a tree that holds a link", async () => {
        const { tree, backdate, git } = setup();
        const linked = tree("linked-ffff6666", "feat/linked");
        const target = tempDir("nex-housekeeping-target-");
        try {
            execFileSync(process.platform === "win32" ? "cmd" : "ln", process.platform === "win32" ? ["/c", "mklink", "/J", path.join(linked, "node_modules"), target] : ["-s", target, path.join(linked, "node_modules")], { stdio: "ignore", windowsHide: true });
        }
        catch {
            return; // no link support here
        }
        backdate(linked);
        const result = await pruneWorktrees({ rows: [{ cwd: linked, state: "stopped", lastActivityAt: 0, archived: true }], git });
        expect(result.removed).toEqual([]);
        expect(result.skipped).toEqual([{ dir: linked, reason: "has_link" }]);
        expect(existsSync(target)).toBe(true);
    });
});
