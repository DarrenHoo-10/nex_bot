import { mkdtempSync, mkdirSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { CollectorSidecarManager, resolveCollectorBinary } from "./collector-sidecar.ts";

const tempDirs: string[] = [];

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(path.join(os.tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (tempDirs.length) {
    const dir = tempDirs.pop();
    if (dir) rmSync(dir, { recursive: true, force: true });
  }
});

describe("resolveCollectorBinary", () => {
  it("resolves packaged tokendance-collector next to client-node on Windows, macOS and Linux", () => {
    const root = makeTempDir("nexbot-collector-pkg-");
    const clientNodeDir = path.join(root, "client-executor", "client-node");
    const collectorDir = path.join(root, "client-executor", "tokendance-collector");
    mkdirSync(clientNodeDir, { recursive: true });
    mkdirSync(collectorDir, { recursive: true });

    const winExe = path.join(collectorDir, "tokendance-collector.exe");
    const macBin = path.join(collectorDir, "tokendance-collector");
    writeFileSync(winExe, "");
    writeFileSync(macBin, "");
    const moduleUrl = pathToFileURL(path.join(clientNodeDir, "client-node.js")).href;

    expect(resolveCollectorBinary({ env: {}, platform: "win32", arch: "x64", moduleUrl })).toBe(winExe);
    expect(resolveCollectorBinary({ env: {}, platform: "darwin", arch: "arm64", moduleUrl })).toBe(macBin);
    // The Linux node ships the same layout.
    expect(resolveCollectorBinary({ env: {}, platform: "linux", arch: "x64", moduleUrl })).toBe(macBin);
    // Mobile and other platforms never bundle it.
    expect(resolveCollectorBinary({ env: {}, platform: "android", arch: "arm64", moduleUrl })).toBeUndefined();
  });

  it("honors explicit env override even when packaged binary is absent", () => {
    const dir = makeTempDir("nexbot-collector-env-");
    const customBin = path.join(dir, "custom-collector");
    writeFileSync(customBin, "");
    expect(
      resolveCollectorBinary({
        env: { NEX_TOKENDANCE_COLLECTOR_BIN: customBin },
        platform: "darwin",
        arch: "arm64",
      }),
    ).toBe(customBin);
  });
});

describe("CollectorSidecarManager", () => {
  it("tracks collector-session.json freshness, registration state, and prioritizes NexBot over TokenDance", () => {
    const dir = makeTempDir("nexbot-collector-mgr-");
    const fakeBin = path.join(dir, "tokendance-collector");
    writeFileSync(fakeBin, "");

    const manager = new CollectorSidecarManager({ binaryPath: fakeBin, collectorDir: dir });
    expect(manager.available()).toBe(true);
    expect(manager.needsBootstrap("usr-1")).toBe(true);

    // Unregistered session still requests a fresh bootstrap so the sidecar gets a deviceGrantToken
    const sessionPath = path.join(dir, "collector-session.json");
    writeFileSync(sessionPath, JSON.stringify({ apiBaseUrl: "https://example.com", sessionBearer: "tok" }));
    expect(manager.hasSavedSession()).toBe(true);
    expect(manager.needsBootstrap("usr-1")).toBe(true);

    // Fresh registered collector-session.json (matching TokenDance Rust AppPaths::sidecar_session_path)
    writeFileSync(
      sessionPath,
      JSON.stringify({
        apiBaseUrl: "https://example.com",
        sessionBearer: "tok",
        registeredInstallationId: "ins_registered123",
      }),
    );
    expect(manager.needsBootstrap("usr-1")).toBe(false);

    // Stale session (> 6h) triggers a clean bootstrap refresh
    const staleDate = new Date(Date.now() - 7 * 60 * 60 * 1000);
    utimesSync(sessionPath, staleDate, staleDate);
    expect(manager.needsBootstrap("usr-1")).toBe(true);

    // Even when standalone TokenDance currently owns collection, NexBot has higher priority
    // and still bootstraps so `--owner=nexbot` can request TokenDance to yield.
    writeFileSync(path.join(dir, "collector-owner.json"), JSON.stringify({ owner: "tokendance", pid: 1234 }));
    expect(manager.owner()).toBe("tokendance");
    expect(manager.needsBootstrap("usr-1")).toBe(true);
  });
});
