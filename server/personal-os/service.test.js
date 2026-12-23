import { mkdirSync, mkdtempSync, rmSync, readFileSync, writeFileSync, statSync, symlinkSync } from "node:fs";
import path from "node:path";
import os from "node:os";
import { randomBytes } from "node:crypto";
import { afterEach, expect, it } from "vitest";
import { createPersonalApp } from "./index.ts";
import { serviceAppOptions, serviceOptions, serviceVault, serviceLock } from "./service.ts";
const directories = [];
const apps = [];
function fixture() { const dir = mkdtempSync(path.join(os.tmpdir(), "nex-service-fixture-")); directories.push(dir); return dir; }
afterEach(async () => {
    for (const app of apps.splice(0))
        await app.close();
    for (const dir of directories.splice(0))
        rmSync(dir, { recursive: true, force: true });
});
it("preserves the backend vault across restarts and never accepts a public or malformed key file", () => {
    const dir = fixture(), key = serviceVault(dir, "");
    expect(key).toHaveLength(32);
    expect(serviceVault(dir, "")).toEqual(key);
    if (process.platform !== "win32")
        expect(statSync(path.join(dir, "vault-key.bin")).mode & 0o077).toBe(0);
    expect(() => serviceVault(dir, "bad-key")).toThrow();
    const supplied = randomBytes(32).toString("base64");
    expect(serviceVault(dir, supplied).toString("base64")).toBe(supplied);
    if (process.platform === "win32")
        return;
    const other = fixture();
    symlinkSync(path.join(dir, "vault-key.bin"), path.join(other, "vault-key.bin"));
    expect(() => serviceVault(other, "")).toThrow("私有文件");
});
it("excludes a second service from the same database, then releases only its own lock", () => {
    const dir = fixture(), release = serviceLock(dir);
    expect(() => serviceLock(dir)).toThrow("已有后端");
    const original = readFileSync(path.join(dir, "service.lock"), "utf8");
    writeFileSync(path.join(dir, "service.lock"), JSON.stringify({ pid: process.pid, nonce: "another-owner" }));
    release();
    expect(readFileSync(path.join(dir, "service.lock"), "utf8")).toContain("another-owner");
    writeFileSync(path.join(dir, "service.lock"), original);
    release();
    const next = serviceLock(dir);
    next();
});
it("restricts test identity to an explicit disposable directory and validates listening configuration", () => {
    const dir = fixture();
    expect(serviceOptions(["start", `--data-dir=${dir}`], {})).toMatchObject({ host: "127.0.0.1", port: 8799, headless: false });
    expect(serviceOptions(["start", "--headless", `--data-dir=${dir}`], {})).toMatchObject({ host: "127.0.0.1", port: 8799, headless: true });
    expect(serviceOptions(["start", `--data-dir=${dir}`], { NEX_CORE_HEADLESS: "1" })).toMatchObject({ headless: true });
    expect(serviceOptions(["init", "--fixture", `--data-dir=${dir}`], { NEX_IDENTITY_FIXTURE_URL: "http://127.0.0.1:5555" })).toMatchObject({ command: "init", fixtureOrigin: "http://127.0.0.1:5555" });
    expect(() => serviceOptions(["start", `--data-dir=${dir}`], { NEX_IDENTITY_FIXTURE_URL: "http://127.0.0.1:5555" })).toThrow("生产后端");
    expect(() => serviceOptions(["start", "--fixture", "--data-dir=/tmp/regular-service"], { NEX_IDENTITY_FIXTURE_URL: "http://127.0.0.1:5555" })).toThrow();
    expect(() => serviceOptions(["start", "--host=example.com"], {})).toThrow();
    expect(() => serviceOptions(["start", "--port=NaN"], {})).toThrow();
});
it("omits uiDir and disables host computer control in headless mode while preserving host device execution", () => {
    const dir = fixture(), resources = path.join(dir, "resources"), key = randomBytes(32);
    const normal = serviceAppOptions(serviceOptions(["start", `--data-dir=${dir}`], {}), { resources, key, token: "tok", env: {} });
    expect(normal.uiDir).toBe(path.join(resources, "ui"));
    expect("hostComputer" in normal).toBe(false);
    expect("hostDevice" in normal).toBe(false);
    const headless = serviceAppOptions(serviceOptions(["start", "--headless", `--data-dir=${dir}`], {}), { resources, key, token: "tok", env: {} });
    expect("uiDir" in headless).toBe(false);
    expect(headless.uiDir).toBeUndefined();
    expect(headless.hostComputer).toBe(false);
    expect("hostDevice" in headless).toBe(false);
});
it("serves static UI only in normal mode and keeps host exec while disabling host computer in headless mode", async () => {
    const dir = fixture(), resources = path.join(dir, "resources"), uiDir = path.join(resources, "ui");
    mkdirSync(uiDir, { recursive: true });
    writeFileSync(path.join(uiDir, "index.html"), "<!doctype html><title>NexBot UI</title>");
    const token = "synthetic-service-token";
    const normalOpts = serviceAppOptions(serviceOptions(["start", `--data-dir=${path.join(dir, "normal")}`, "--port=0"], {}), { resources, key: randomBytes(32), token, env: {} });
    const headlessOpts = serviceAppOptions(serviceOptions(["start", "--headless", `--data-dir=${path.join(dir, "headless")}`, "--port=0"], {}), { resources, key: randomBytes(32), token, env: {} });
    const normalApp = await createPersonalApp({
        ...normalOpts,
        hostDevice: false,
        identity: false,
        memoryRuntime: false,
        dictationProvider: null,
        modelCatalog: { fetchDisabled: true },
    });
    apps.push(normalApp);
    const normalUi = await fetch(`${normalApp.origin}/`);
    expect(normalUi.status).toBe(200);
    expect(await normalUi.text()).toContain("NexBot UI");
    const headlessApp = await createPersonalApp({
        ...headlessOpts,
        identity: false,
        memoryRuntime: false,
        dictationProvider: null,
        modelCatalog: { fetchDisabled: true },
    });
    apps.push(headlessApp);
    const headlessUi = await fetch(`${headlessApp.origin}/`);
    expect(headlessUi.status).toBe(404);
    const health = await fetch(`${headlessApp.origin}/health`);
    expect(health.status).toBe(200);
    const stateRes = await fetch(`${headlessApp.origin}/api/state`, {
        headers: { Authorization: `Bearer ${token}` },
    });
    expect(stateRes.status).toBe(200);
    const state = await stateRes.json();
    expect(state.hostDeviceId).toBeTruthy();
    expect(state.node.hosted).toBe(false);
    expect(state.node.exec).toBe(true);
    expect(state.node.computer).toBe(false);
    expect(state.node.computerSupported).toBe(false);
    const enableComputer = await fetch(`${headlessApp.origin}/api/node`, {
        method: "POST",
        headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
        body: JSON.stringify({ computer: true }),
    });
    expect(enableComputer.status).toBe(400);
});
