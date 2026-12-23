import { mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { pruneGuidedLogs } from "../log-retention.ts";
describe("pruneGuidedLogs", () => {
    const roots = [];
    afterEach(() => { for (const root of roots.splice(0))
        rmSync(root, { recursive: true, force: true }); });
    it("keeps the newest guided logs and leaves other files alone", () => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "omb-logs-"));
        roots.push(dir);
        for (let i = 1; i <= 5; i += 1)
            writeFileSync(path.join(dir, `server-${1000 + i}-${i}.log`), "x");
        writeFileSync(path.join(dir, "notes.log"), "x");
        mkdirSync(path.join(dir, "server-9999-1.log.d"));
        expect(pruneGuidedLogs(dir, 2).sort()).toEqual(["server-1001-1.log", "server-1002-2.log", "server-1003-3.log"]);
        expect(readdirSync(dir).sort()).toEqual(["notes.log", "server-1004-4.log", "server-1005-5.log", "server-9999-1.log.d"]);
    });
    it("returns nothing for a missing folder", () => {
        expect(pruneGuidedLogs(path.join(os.tmpdir(), `omb-missing-${Date.now()}`))).toEqual([]);
    });
});
