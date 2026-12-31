import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { ClientUpdater } from "../../electron/nex-client-update.mjs";

describe("windows ClientUpdater", () => {
  const roots: string[] = [];
  afterEach(() => { for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true }); });

  function makeOffer(version: string, payload: string) {
    const body = Buffer.from(payload, "utf8");
    return {
      body,
      offer: {
        available: true as const,
        version,
        file: `NexBot-${version}-x64-Client-Setup.exe`,
        size: body.byteLength,
        sha256: createHash("sha256").update(body).digest("hex"),
        url: `https://mirror.test/NexBot-${version}-x64-Client-Setup.exe`,
      },
    };
  }

  it("keeps checking after ready, upgrades to a newer release and removes stale installers", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-client-updater-"));
    roots.push(dir);
    const v62 = makeOffer("0.9.62", "installer-0.9.62");
    const v63 = makeOffer("0.9.63", "installer-0.9.63-newer");
    let currentOffer = v62;
    let downloadCalls = 0;

    const transport = (async (input: string | URL | Request) => {
      const url = String(input);
      if (url.includes("/api/client/update")) return new Response(JSON.stringify(currentOffer.offer), { status: 200 });
      downloadCalls++;
      return new Response(currentOffer.body, { status: 200 });
    }) as typeof fetch;

    const updater = new ClientUpdater({ version: "0.9.61", directory: dir, fetch: transport });
    const first = await updater.check("https://core.test", { background: true });
    expect(first).toMatchObject({ status: "ready", version: "0.9.62", progress: 1 });
    expect(downloadCalls).toBe(1);
    const file62 = path.join(dir, v62.offer.file);
    expect(existsSync(file62)).toBe(true);

    // A background poll may replace the package, but cannot clear a blocker for the same offer.
    updater.restoreReady(undefined, "scope");
    const same = await updater.check("https://core.test", { background: true });
    expect(same).toMatchObject({ status: "ready", version: "0.9.62", issue: "scope" });
    expect(downloadCalls).toBe(1);

    // A newer release replaces the staged installer and deletes the obsolete file.
    currentOffer = v63;
    const upgraded = await updater.check("https://core.test", { background: true });
    expect(upgraded).toMatchObject({ status: "ready", version: "0.9.63", progress: 1 });
    expect(upgraded.issue).toBeUndefined();
    expect(downloadCalls).toBe(2);
    expect(existsSync(path.join(dir, v63.offer.file))).toBe(true);
    expect(existsSync(file62)).toBe(false);
  });
});
