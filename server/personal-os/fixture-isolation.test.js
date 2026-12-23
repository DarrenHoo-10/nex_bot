import { existsSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { FIXTURE_MARKER, assertFixtureChildPathSafe, resolveFixtureUserData } from "../../electron/fixture-isolation.mjs";
const tempDirs = [];
function makeTempDir(prefix) {
    const dir = mkdtempSync(path.join(os.tmpdir(), prefix));
    tempDirs.push(dir);
    return dir;
}
function createDirLinkOrSkip(target, linkPath, skip) {
    try {
        symlinkSync(target, linkPath, process.platform === "win32" ? "junction" : "dir");
    }
    catch (error) {
        const code = error?.code;
        if (code === "EPERM" || code === "EACCES") {
            // Explicitly mark skipped ONLY on OS privilege restriction; any other error MUST fail the test (R6.03).
            skip();
            return;
        }
        throw error;
    }
    expect(lstatSync(linkPath).isSymbolicLink()).toBe(true);
}
afterEach(() => {
    while (tempDirs.length) {
        const dir = tempDirs.pop();
        if (dir)
            rmSync(dir, { recursive: true, force: true });
    }
});
describe("fixture directory isolation (Stage 0 / P0.04 / R6.03)", () => {
    it("creates an isolated random directory under tmpDir when --profile is omitted and validates explicit profiles", () => {
        const sandbox = makeTempDir("nexbot-fix-basic-");
        const tmpRoot = path.join(sandbox, "tmp");
        const appData = path.join(sandbox, "appdata");
        mkdirSync(tmpRoot, { recursive: true });
        mkdirSync(appData, { recursive: true });
        // Default fixture creates unique directory directly under tmpRoot with marker
        const res = resolveFixtureUserData({ profile: undefined, tmpDir: tmpRoot, appDataDir: appData, pid: 12345 });
        expect(res.fixtureHadMarker).toBe(false);
        expect(existsSync(path.join(res.effectiveUserData, FIXTURE_MARKER))).toBe(true);
        expect(path.dirname(res.effectiveUserData)).toBe(tmpRoot);
        // Outside tmpRoot / overlapping appData is refused
        expect(() => resolveFixtureUserData({ profile: path.join(appData, "NexBotClient"), tmpDir: tmpRoot, appDataDir: appData })).toThrow(/Fixture mode refused/);
        // Non-fixture profile with existing connection.bin is refused
        const prodLike = path.join(tmpRoot, "existing-real");
        mkdirSync(prodLike, { recursive: true });
        writeFileSync(path.join(prodLike, "connection.bin"), "secret");
        expect(() => resolveFixtureUserData({ profile: prodLike, tmpDir: tmpRoot, appDataDir: appData })).toThrow(/non-fixture credentials/);
        // Valid fresh explicit fixture profile creates marker and can be resumed on second run
        const validFixture = path.join(tmpRoot, "smoke-run-1", "profile");
        const first = resolveFixtureUserData({ profile: validFixture, tmpDir: tmpRoot, appDataDir: appData });
        expect(first.fixtureHadMarker).toBe(false);
        expect(existsSync(path.join(first.effectiveUserData, FIXTURE_MARKER))).toBe(true);
        const second = resolveFixtureUserData({ profile: validFixture, tmpDir: tmpRoot, appDataDir: appData });
        expect(second.fixtureHadMarker).toBe(true);
    });
    it("never writes to an external directory when a symlinked nexbot-client-fixture folder is planted in tmpDir", (ctx) => {
        const sandbox = makeTempDir("nexbot-fix-default-link-");
        const tmpRoot = path.join(sandbox, "tmp");
        const appData = path.join(sandbox, "appdata");
        const externalTarget = path.join(sandbox, "external-victim");
        mkdirSync(tmpRoot, { recursive: true });
        mkdirSync(appData, { recursive: true });
        mkdirSync(externalTarget, { recursive: true });
        const plantedLink = path.join(tmpRoot, "nexbot-client-fixture");
        createDirLinkOrSkip(externalTarget, plantedLink, () => ctx.skip());
        const res = resolveFixtureUserData({ profile: undefined, tmpDir: tmpRoot, appDataDir: appData, pid: 12345 });
        expect(res.fixtureHadMarker).toBe(false);
        expect(existsSync(path.join(res.effectiveUserData, FIXTURE_MARKER))).toBe(true);
        // External target directory MUST remain completely empty (zero writes!)
        expect(readdirSync(externalTarget)).toEqual([]);
    });
    it("rejects symlinks planted inside a reused fixture profile's devices subtree", (ctx) => {
        const sandbox = makeTempDir("nexbot-fix-sub-link-");
        const tmpRoot = path.join(sandbox, "tmp");
        const appData = path.join(sandbox, "appdata");
        const externalTarget = path.join(sandbox, "external");
        mkdirSync(tmpRoot, { recursive: true });
        mkdirSync(appData, { recursive: true });
        mkdirSync(externalTarget, { recursive: true });
        const validFixture = path.join(tmpRoot, "smoke-run-link", "profile");
        resolveFixtureUserData({ profile: validFixture, tmpDir: tmpRoot, appDataDir: appData });
        const devicesDir = path.join(validFixture, "devices");
        mkdirSync(devicesDir, { recursive: true });
        const escapeLink = path.join(devicesDir, "escape");
        createDirLinkOrSkip(externalTarget, escapeLink, () => ctx.skip());
        expect(() => resolveFixtureUserData({ profile: validFixture, tmpDir: tmpRoot, appDataDir: appData })).toThrow(/symlink/i);
        expect(() => assertFixtureChildPathSafe(devicesDir, path.join(escapeLink, "binding.bin"))).toThrow(/symlink/i);
    });
});
