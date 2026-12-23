import { createHash, createHmac, randomBytes } from "node:crypto";
import { EventEmitter } from "node:events";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ClientUpdater, compareVersions, runInstallerAfterExit } from "../../electron/nex-client-update.mjs";
import { ClientUpdateSource, manifestKey, newerVersion, OssReleaseMirror, parseManifest } from "./client-updates.ts";
import { createPersonalApp } from "./index.ts";
const sha = "a".repeat(64);
const manifest = {
    version: 1, tag: "nexbot-v0.9.9-preview.1", publishedAt: "2026-10-22T02:00:00Z", notes: "修复若干问题",
    platforms: {
        windows: { version: "0.9.9", file: "NexBot-0.9.9-x64-Client-Portable.exe", key: "nexbot/releases/nexbot-v0.9.9-preview.1/NexBot-0.9.9-x64-Client-Portable.exe", size: 1024, sha256: sha },
        android: { version: "0.2.9", file: "nexbot-0.2.9-debug.apk", key: "nexbot/releases/nexbot-v0.9.9-preview.1/nexbot-0.2.9-debug.apk", size: 2048, sha256: sha },
    },
};
const apk = Buffer.alloc(2048, 7);
const mirror = {
    manifest: async () => parseManifest(manifest), signedUrl: (key) => `https://mirror.test/${key}?signed`,
    download: async (key) => { if (key !== manifest.platforms.android.key)
        throw new Error("unexpected key"); return new Response(apk); },
};
describe("client updates", () => {
    it("compares x.y.z versions numerically and never treats malformed versions as newer", () => {
        expect(newerVersion("0.9.10", "0.9.9")).toBe(true);
        expect(newerVersion("0.9.9", "0.9.9")).toBe(false);
        expect(newerVersion("0.9.8", "0.9.9")).toBe(false);
        expect(newerVersion("1.0.0-beta", "0.9.9")).toBe(false);
        expect(newerVersion("0.9.9", "unknown")).toBe(true);
    });
    it("exposes verified Apple distribution channels while keeping the downloadable installer for existing clients", async () => {
        const file = manifest.platforms.android;
        const invite = "https://testflight.apple.com/join/Example1";
        const store = "https://apps.apple.com/app/id6842043105";
        const apple = (testFlightUrl, appStoreUrl = store) => parseManifest({ ...manifest, platforms: {
                mac: { ...file, notarized: true }, ios: { ...file, testFlightUrl, appStoreUrl },
            } });
        const source = new ClientUpdateSource({ ...mirror, manifest: async () => apple(invite) });
        expect((await source.downloads())?.mac?.notarized).toBe(true);
        expect((await source.downloads())?.ios?.testFlightUrl).toBe(invite);
        expect((await source.downloads())?.ios?.appStoreUrl).toBe(store);
        expect((await source.check("ios", "0.2.8", "https://core.test")).url).toContain("/api/client/installer/ios/");
        expect(apple("https://example.test/join/Example1", "https://example.test/app/id1")?.platforms.ios).toMatchObject({ version: file.version });
        expect(apple("https://example.test/join/Example1")?.platforms.ios?.testFlightUrl).toBeUndefined();
        expect(apple(invite, "https://example.test/app/id1")?.platforms.ios?.appStoreUrl).toBeUndefined();
    });
    it("drops manifest entries that could send a client elsewhere or fail verification", () => {
        const parsed = parseManifest({ ...manifest, platforms: {
                ...manifest.platforms,
                mac: { version: "0.2.4", file: "NexBot.dmg", key: "https://evil.test/NexBot.dmg", size: 1, sha256: sha },
                ios: { version: "0.2.4", file: "NexBot.ipa", key: "nexbot/releases/t/NexBot.ipa", size: 1, sha256: "not-a-digest" },
            } });
        expect(Object.keys(parsed.platforms)).toEqual(["windows", "android"]);
        expect(parseManifest({ version: 2, tag: "x", platforms: {} })).toBeUndefined();
    });
    it("signs mirror URLs with OSS query authentication and refuses other keys", () => {
        const secret = "synthetic-secret";
        const mirrorUrl = new OssReleaseMirror({ endpoint: "oss-cn-hangzhou.aliyuncs.com", bucket: "fixture-bucket", accessKeyId: "synthetic-id", accessKeySecret: secret }, fetch, () => 1_000_000_000_000);
        const url = new URL(mirrorUrl.signedUrl(manifest.platforms.windows.key, 3600));
        expect(url.origin).toBe("https://fixture-bucket.oss-cn-hangzhou.aliyuncs.com");
        expect(url.pathname).toBe("/" + manifest.platforms.windows.key);
        expect(url.searchParams.get("Expires")).toBe("1000003600");
        expect(url.searchParams.get("Signature")).toBe(createHmac("sha1", secret).update(`GET\n\n\n1000003600\n/fixture-bucket/${manifest.platforms.windows.key}`).digest("base64"));
        expect(() => mirrorUrl.signedUrl("nexbot/attachments/v1/secret.enc")).toThrow();
        expect(new URL(mirrorUrl.signedUrl(manifestKey)).pathname).toBe("/" + manifestKey);
    });
    it("downloads relayed installers with header signing, which OSS accepts for .apk", async () => {
        const secret = "synthetic-secret", seen = [];
        const transport = (async (url, init) => { seen.push({ url, headers: init?.headers }); return new Response("ok"); });
        const oss = new OssReleaseMirror({ endpoint: "oss-cn-hangzhou.aliyuncs.com", bucket: "fixture-bucket", accessKeyId: "synthetic-id", accessKeySecret: secret }, transport, () => 1_000_000_000_000);
        await oss.download(manifest.platforms.android.key);
        const date = new Date(1_000_000_000_000).toUTCString();
        expect(seen[0].url).toBe(`https://fixture-bucket.oss-cn-hangzhou.aliyuncs.com/${manifest.platforms.android.key}`);
        expect(seen[0].headers).toEqual({ Date: date, Authorization: `OSS synthetic-id:${createHmac("sha1", secret).update(`GET\n\n\n${date}\n/fixture-bucket/${manifest.platforms.android.key}`).digest("base64")}` });
        await expect(oss.download("nexbot/attachments/v1/x.enc")).rejects.toThrow();
    });
    it("offers a newer version with its digest and a signed URL, and nothing when current", async () => {
        const source = new ClientUpdateSource(mirror);
        expect(await source.check("windows", "0.9.8")).toMatchObject({ available: true, version: "0.9.9", sha256: sha, size: 1024, url: `https://mirror.test/${manifest.platforms.windows.key}?signed`, notes: "修复若干问题" });
        expect(await source.check("windows", "0.9.9")).toEqual({ platform: "windows", current: "0.9.9", available: false });
        expect(await source.check("mac", "0.2.3")).toEqual({ platform: "mac", current: "0.2.3", available: false });
        await expect(source.check("plan9", "1.0.0")).rejects.toThrow("不支持的平台");
        expect(await new ClientUpdateSource(undefined).check("windows", "0.9.8")).toMatchObject({ available: false });
    });
    it("offers Windows updates in the requested format and prefers Setup for public downloads", async () => {
        const file = "NexBot-0.9.10-x64-Client-Setup.exe";
        const setup = { version: "0.9.10", file, key: `nexbot/releases/nexbot-v0.9.10-preview.1/${file}`, size: 2048, sha256: sha };
        const source = new ClientUpdateSource({ ...mirror, manifest: async () => parseManifest({
                ...manifest, platforms: { ...manifest.platforms, "windows-setup": setup },
            }) });
        expect(await source.check("windows", "0.9.8")).toMatchObject({ available: true, file: manifest.platforms.windows.file });
        expect(await source.check("windows", "0.9.9")).toMatchObject({ available: false });
        expect(await source.check("windows", "0.9.9", undefined, "nsis")).toMatchObject({ available: true, file, url: mirror.signedUrl(setup.key) });
        expect(await source.check("windows", "0.9.10", undefined, "nsis")).toMatchObject({ available: false });
        expect(await new ClientUpdateSource(mirror).check("windows", "0.9.8", undefined, "nsis")).toMatchObject({ available: false });
        expect((await source.downloads())?.windows).toMatchObject({ name: file, version: "0.9.10" });
    });
    it("gives each platform its own release's tag, notes and date after a partial release", async () => {
        const appleKey = (file) => `nexbot/releases/nexbot-apple-v0.2.5-preview.1/${file}`;
        const partial = {
            version: 1, tag: "nexbot-apple-v0.2.5-preview.1", publishedAt: "2026-10-23T02:00:00Z", notes: "Apple 更新",
            platforms: {
                // written before entries carried their own details: the tag comes from the key, and the manifest's notes are another release's
                windows: manifest.platforms.windows,
                // written by the current publisher
                android: { ...manifest.platforms.android, tag: "nexbot-v0.9.9-preview.1", notes: "修复若干问题", publishedAt: "2026-10-22T02:00:00Z" },
                mac: { version: "0.2.5", file: "NexBot-0.2.5-mac-arm64.dmg", key: appleKey("NexBot-0.2.5-mac-arm64.dmg"), size: 4096, sha256: sha },
                ios: { version: "0.2.5", file: "NexBot-0.2.5-ios-unsigned.ipa", key: appleKey("NexBot-0.2.5-ios-unsigned.ipa"), size: 4096, sha256: sha, tag: "../evil" },
            },
        };
        const source = new ClientUpdateSource({ manifest: async () => parseManifest(partial), signedUrl: mirror.signedUrl });
        expect(await source.check("windows", "0.9.8")).toMatchObject({ version: "0.9.9", tag: "nexbot-v0.9.9-preview.1", notes: "", publishedAt: "" });
        expect(await source.check("android", "0.2.8")).toMatchObject({ tag: "nexbot-v0.9.9-preview.1", notes: "修复若干问题", publishedAt: "2026-10-22T02:00:00Z" });
        expect(await source.check("mac", "0.2.4")).toMatchObject({ tag: "nexbot-apple-v0.2.5-preview.1", notes: "Apple 更新", publishedAt: "2026-10-23T02:00:00Z" });
        expect((await source.check("ios", "0.2.4")).tag).toBe("nexbot-apple-v0.2.5-preview.1");
        const downloads = await source.downloads();
        expect(downloads?.windows?.tag).toBe("nexbot-v0.9.9-preview.1");
        expect(downloads?.mac?.tag).toBe("nexbot-apple-v0.2.5-preview.1");
    });
    it("keeps the last good manifest through an outage", async () => {
        let calls = 0, at = 0;
        const flaky = { manifest: async () => { if (++calls > 1)
                throw new Error("offline"); return parseManifest(manifest); }, signedUrl: mirror.signedUrl };
        const source = new ClientUpdateSource(flaky, () => at);
        expect((await source.check("android", "0.2.8")).available).toBe(true);
        at = 10 * 60_000;
        expect((await source.check("android", "0.2.8")).version).toBe("0.2.9");
    });
});
describe("client update routes", () => {
    const roots = [];
    const apps = [];
    afterEach(async () => { for (const app of apps.splice(0))
        await app.close(); for (const root of roots.splice(0))
        rmSync(root, { recursive: true, force: true }); });
    it("answers update checks and prefers mirrored downloads without signing in", async () => {
        const root = mkdtempSync(path.join(os.tmpdir(), "nex-client-update-"));
        roots.push(root);
        const github = async () => new Response("[]", { status: 200, headers: { "Content-Type": "application/json" } });
        const app = await createPersonalApp({ dir: path.join(root, "core"), key: randomBytes(32), token: "synthetic-token", identity: false, releaseMirror: mirror, clientDownloads: { fetch: github } });
        apps.push(app);
        // OSS refuses .apk/.ipa on its default domain, so Android and iOS download through Core.
        const update = await (await fetch(`${app.origin}/api/client/update?platform=android&version=0.2.8`)).json();
        expect(update).toMatchObject({ available: true, version: "0.2.9", url: `${app.origin}/api/client/installer/android/nexbot-0.2.9-debug.apk` });
        const installer = await fetch(update.url);
        expect(installer.status).toBe(200);
        expect(installer.headers.get("content-type")).toBe("application/vnd.android.package-archive");
        expect(Buffer.from(await installer.arrayBuffer()).equals(apk)).toBe(true);
        expect((await fetch(`${app.origin}/api/client/installer/android/nexbot-0.2.8-debug.apk`)).status).toBe(404);
        expect((await fetch(`${app.origin}/api/client/installer/windows/NexBot-0.9.9-x64-Client-Portable.exe`)).status).not.toBe(200);
        const downloads = await (await fetch(`${app.origin}/api/client/downloads`)).json();
        expect(downloads.windows).toMatchObject({ version: "0.9.9", url: `${app.origin}/api/client/installer/windows/latest` });
        const redirect = await fetch(`${app.origin}/api/client/installer/windows/latest`, { redirect: "manual" });
        expect(redirect.status).toBe(302);
        expect(redirect.headers.get("location")).toBe(`https://mirror.test/${manifest.platforms.windows.key}?signed`);
        expect(redirect.headers.get("cache-control")).toBe("no-store");
        expect((await fetch(`${app.origin}/api/client/installer/windows/latest`, { method: "HEAD", redirect: "manual" })).status).toBe(302);
        expect((await fetch(`${app.origin}/api/client/installer/mac/latest`, { redirect: "manual" })).status).toBe(404);
    });
});
describe("windows client installer handoff", () => {
    const roots = [];
    afterEach(() => { for (const root of roots.splice(0))
        rmSync(root, { recursive: true, force: true }); });
    function makeInstallerFile() {
        const root = mkdtempSync(path.join(os.tmpdir(), "nex-client-handoff-"));
        roots.push(root);
        const file = path.join(root, "NexBot-0.9.62-x64-Client-Setup.exe");
        writeFileSync(file, "stub");
        return file;
    }
    function makeFakeChild() {
        const emitter = new EventEmitter();
        return Object.assign(emitter, { kill: vi.fn() });
    }
    it("hands off to an independent hidden PowerShell via Start-Process without DETACHED_PROCESS", async () => {
        const downloaded = makeInstallerFile();
        const calls = [];
        const launch = vi.fn((command, args, options) => {
            calls.push({ command, args, options });
            const child = makeFakeChild();
            queueMicrotask(() => child.emit("exit", 0, null));
            return child;
        });
        await runInstallerAfterExit({
            downloaded,
            currentExe: "D:\\harness\\nexbot\\NexBot Client.exe",
            pid: 4242,
            args: ["--profile=C:\\Users\\demo's\\profile", "--origin=https://bot.nexorai.com.cn"],
            launch,
        });
        expect(calls).toHaveLength(1);
        expect(calls[0].command).toBe("powershell.exe");
        expect(calls[0].options).toEqual({ detached: false, stdio: "ignore", windowsHide: true, cwd: os.tmpdir() });
        expect(calls[0].args.slice(0, 5)).toEqual(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command"]);
        const launcherCommand = calls[0].args[5];
        expect(launcherCommand).toContain("Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -WindowStyle Hidden -WorkingDirectory $env:TEMP");
        expect(launcherCommand).toContain("-ErrorAction Stop");
        const encodedMatch = /'-EncodedCommand','([A-Za-z0-9+/=]+)'/.exec(launcherCommand);
        expect(encodedMatch).not.toBeNull();
        const decoded = Buffer.from(encodedMatch[1], "base64").toString("utf16le");
        expect(decoded).toContain("Set-Location -LiteralPath $env:TEMP");
        expect(decoded).not.toContain("Wait-Process");
        expect(decoded).toContain("while (Get-Process -Id 4242 -ErrorAction SilentlyContinue)");
        expect(decoded).toContain("if (Get-Process -Id 4242 -ErrorAction SilentlyContinue)");
        expect(decoded).toContain(`Start-Process -FilePath '${downloaded.replace(/'/g, "''")}' -ArgumentList '/S --updated' -WorkingDirectory $env:TEMP -PassThru -ErrorAction Stop`);
        expect(decoded).toContain("$installer.WaitForExit(300000)");
        expect(decoded).toContain('Write-UpdateLog "handoff started target=0.9.62"');
        expect(decoded).not.toMatch(/Write-UpdateLog .*installer=|\$_\.Exception\.Message/);
        expect(decoded).toContain("taskkill.exe");
        expect(decoded).toContain("$clientExe = 'D:\\harness\\nexbot\\NexBot Client.exe'");
        expect(decoded).toContain("Start-Process -FilePath $clientExe -ArgumentList");
        expect(decoded).toContain("--profile=C:\\Users\\demo''s\\profile");
        expect(decoded).toContain("--origin=https://bot.nexorai.com.cn");
        // The relaunch is retried until the client runs, then this handoff's success line is logged.
        expect(decoded).toContain("for ($attempt = 1; $attempt -le 5 -and -not (Test-Running $clientExe); $attempt++)");
        expect(decoded).toContain("if (Test-Running $clientExe) { Write-UpdateLog $done }");
        // A second hidden PowerShell is the watchdog: it leaves on the success line, otherwise starts the client.
        const scripts = [...launcherCommand.matchAll(/'-EncodedCommand','([A-Za-z0-9+/=]+)'/g)]
            .map((match) => Buffer.from(match[1], "base64").toString("utf16le"));
        expect(scripts).toHaveLength(2);
        const watchdog = scripts[1];
        const done = /\$done = '(handoff [0-9a-f-]{36}: client running)'/.exec(decoded)?.[1];
        expect(done).toBeDefined();
        expect(watchdog).toContain(`$done = '${done}'`);
        expect(watchdog).toContain("Select-String -LiteralPath $logFile -SimpleMatch -Pattern $done -Quiet)) { exit 0 }");
        expect(watchdog).toContain(`while ((Test-Running '${downloaded.replace(/'/g, "''")}')`);
        expect(watchdog).toContain('Start-Client "watchdog"');
        expect(watchdog).toContain("--origin=https://bot.nexorai.com.cn");
    });
    it("rejects when the installer file is missing or the launcher fails or times out", async () => {
        const launch = vi.fn();
        await expect(runInstallerAfterExit({
            downloaded: path.join(os.tmpdir(), "nonexistent-nexbot-setup.exe"),
            currentExe: "D:\\harness\\nexbot\\NexBot Client.exe",
            pid: 4242,
            args: [],
            launch,
        })).rejects.toThrow("更新文件已丢失");
        expect(launch).not.toHaveBeenCalled();
        const downloaded = makeInstallerFile();
        await expect(runInstallerAfterExit({
            downloaded,
            currentExe: "D:\\harness\\nexbot\\NexBot Client.exe",
            pid: 4242,
            args: [],
            launch: () => {
                const child = makeFakeChild();
                queueMicrotask(() => child.emit("exit", 1, null));
                return child;
            },
        })).rejects.toThrow("无法启动更新程序 (退出码 1)");
        const hangingChild = makeFakeChild();
        await expect(runInstallerAfterExit({
            downloaded,
            currentExe: "D:\\harness\\nexbot\\NexBot Client.exe",
            pid: 4242,
            args: [],
            timeoutMs: 25,
            launch: () => hangingChild,
        })).rejects.toThrow("启动更新程序超时");
        expect(hangingChild.kill).toHaveBeenCalledTimes(1);
    });
});
describe("windows ClientUpdater", () => {
    const roots = [];
    afterEach(() => { for (const root of roots.splice(0))
        rmSync(root, { recursive: true, force: true }); });
    function makeOffer(version, payload) {
        const body = Buffer.from(payload, "utf8");
        return {
            body,
            offer: {
                available: true,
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
        const transport = (async (input) => {
            const url = String(input);
            if (url.includes("/api/client/update"))
                return new Response(JSON.stringify(currentOffer.offer), { status: 200 });
            downloadCalls++;
            return new Response(currentOffer.body, { status: 200 });
        });
        const updater = new ClientUpdater({ version: "0.9.61", directory: dir, fetch: transport });
        const first = await updater.check("https://core.test", { background: true });
        expect(first).toMatchObject({ status: "ready", version: "0.9.62", progress: 1 });
        expect(downloadCalls).toBe(1);
        const file62 = path.join(dir, v62.offer.file);
        expect(existsSync(file62)).toBe(true);
        // Same version on re-check does not re-download.
        const same = await updater.check("https://core.test", { background: true });
        expect(same).toMatchObject({ status: "ready", version: "0.9.62" });
        expect(downloadCalls).toBe(1);
        // A newer release replaces the staged installer and deletes the obsolete file.
        currentOffer = v63;
        const upgraded = await updater.check("https://core.test", { background: true });
        expect(upgraded).toMatchObject({ status: "ready", version: "0.9.63", progress: 1 });
        expect(downloadCalls).toBe(2);
        expect(existsSync(path.join(dir, v63.offer.file))).toBe(true);
        expect(existsSync(file62)).toBe(false);
    });
    it("preserves a ready installer on re-check failure and only surfaces errors for manual checks", async () => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-client-updater-"));
        roots.push(dir);
        const v62 = makeOffer("0.9.62", "installer-0.9.62");
        let failCheck = false;
        const transport = (async (input) => {
            const url = String(input);
            if (url.includes("/api/client/update")) {
                if (failCheck)
                    return new Response("unavailable", { status: 503 });
                return new Response(JSON.stringify(v62.offer), { status: 200 });
            }
            return new Response(v62.body, { status: 200 });
        });
        const updater = new ClientUpdater({ version: "0.9.61", directory: dir, fetch: transport });
        await updater.check("https://core.test", { background: true });
        failCheck = true;
        const bg = await updater.check("https://core.test", { background: true });
        expect(bg).toMatchObject({ status: "ready", version: "0.9.62", error: undefined });
        const manual = await updater.check("https://core.test", { background: false });
        expect(manual).toMatchObject({ status: "ready", version: "0.9.62", error: "HTTP 503" });
    });
    it("switches to downloading a newer release on prepareInstall, and falls back to local install when offline", async () => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-client-updater-"));
        roots.push(dir);
        const v62 = makeOffer("0.9.62", "installer-0.9.62");
        const v63 = makeOffer("0.9.63", "installer-0.9.63-fresh");
        let mode = "v62";
        const transport = (async (input) => {
            const url = String(input);
            if (url.includes("/api/client/update")) {
                if (mode === "offline")
                    throw new Error("offline");
                const active = mode === "v63" ? v63 : v62;
                return new Response(JSON.stringify(active.offer), { status: 200 });
            }
            const active = url.includes("0.9.63") ? v63 : v62;
            return new Response(active.body, { status: 200 });
        });
        const updater = new ClientUpdater({ version: "0.9.61", directory: dir, fetch: transport });
        await updater.check("https://core.test", { background: true });
        // Offline Core still permits installing the already verified local installer.
        mode = "offline";
        const offlinePrepared = await updater.prepareInstall("https://core.test");
        expect(offlinePrepared.action).toBe("install");
        if (offlinePrepared.action === "install")
            expect(offlinePrepared.file).toBe(path.join(dir, v62.offer.file));
        // Newer release on Core switches to downloading instead of installing the stale build.
        mode = "v63";
        const freshPrepared = await updater.prepareInstall("https://core.test");
        expect(freshPrepared.action).toBe("updating");
        if (freshPrepared.action === "updating" && freshPrepared.download)
            await freshPrepared.download;
        expect(updater.state()).toMatchObject({ status: "ready", version: "0.9.63" });
        expect(existsSync(path.join(dir, v63.offer.file))).toBe(true);
        expect(existsSync(path.join(dir, v62.offer.file))).toBe(false);
    });
    it("aborts stalled downloads so the updater never gets stuck and recovers on the next check", async () => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-client-updater-"));
        roots.push(dir);
        const v62 = makeOffer("0.9.62", "installer-complete-payload");
        let stall = true;
        const transport = (async (input) => {
            const url = String(input);
            if (url.includes("/api/client/update"))
                return new Response(JSON.stringify(v62.offer), { status: 200 });
            if (stall) {
                const stream = new ReadableStream({
                    start(controller) {
                        controller.enqueue(v62.body.subarray(0, 4));
                        // Never enqueue again or close — simulates a half-open stalled TCP connection.
                    },
                });
                return new Response(stream, { status: 200 });
            }
            return new Response(v62.body, { status: 200 });
        });
        const updater = new ClientUpdater({ version: "0.9.61", directory: dir, fetch: transport, downloadStallTimeoutMs: 60 });
        const stalled = await updater.check("https://core.test", { background: false });
        expect(stalled.status).toBe("error");
        expect(stalled.error).toContain("超时");
        expect(updater.busy).toBe(false);
        expect(existsSync(path.join(dir, `${v62.offer.file}.part`))).toBe(false);
        stall = false;
        const recovered = await updater.check("https://core.test", { background: false });
        expect(recovered).toMatchObject({ status: "ready", version: "0.9.62", progress: 1 });
    });
});
describe("windows client update downloads", () => {
    const roots = [];
    afterEach(() => { for (const root of roots.splice(0))
        rmSync(root, { recursive: true, force: true }); });
    it("compares dotted versions numerically", () => {
        expect(compareVersions("0.9.79", "0.9.8")).toBe(1);
        expect(compareVersions("0.9.8", "0.9.79")).toBe(-1);
        expect(compareVersions("0.9.79", "0.9.79")).toBe(0);
    });
    it("keeps only the newest installer above the running version", () => {
        const root = mkdtempSync(path.join(os.tmpdir(), "nex-client-downloads-"));
        roots.push(root);
        const dir = path.join(root, "updates");
        mkdirSync(dir);
        for (const name of [
            "NexBot-0.9.70-x64-Client-Setup.exe",
            "NexBot-0.9.79-x64-Client-Setup.exe",
            "NexBot-0.9.80-x64-Client-Setup.exe",
            "NexBot-0.9.81-x64-Client-Setup.exe",
            "NexBot-0.9.81-x64-Client-Setup.exe.part",
            "stray.tmp",
        ])
            writeFileSync(path.join(dir, name), "x");
        mkdirSync(path.join(dir, "folder"));
        const updater = new ClientUpdater({ version: "0.9.79", directory: dir });
        expect(updater.pruneDownloads().sort()).toEqual([
            "NexBot-0.9.70-x64-Client-Setup.exe",
            "NexBot-0.9.79-x64-Client-Setup.exe",
            "NexBot-0.9.80-x64-Client-Setup.exe",
            "NexBot-0.9.81-x64-Client-Setup.exe.part",
            "stray.tmp",
        ]);
        expect(readdirSync(dir).sort()).toEqual(["NexBot-0.9.81-x64-Client-Setup.exe", "folder"]);
    });
    it("preserves the relaunch marker for the watchdog and prunes it on a later startup", () => {
        const directory = mkdtempSync(path.join(os.tmpdir(), "nex-client-watchdog-"));
        roots.push(directory);
        const log = path.join(directory, "updater.log");
        writeFileSync(log, "handoff test: client running");
        const written = statSync(log).mtimeMs;
        let now = written + 179_000;
        const updater = new ClientUpdater({ version: "0.9.110", directory, now: () => now });
        expect(updater.pruneDownloads()).toEqual([]);
        expect(existsSync(log)).toBe(true);
        now = written + 181_000;
        expect(updater.pruneDownloads()).toEqual(["updater.log"]);
    });
    it("tolerates a missing downloads folder", () => {
        const root = mkdtempSync(path.join(os.tmpdir(), "nex-client-downloads-"));
        roots.push(root);
        expect(new ClientUpdater({ version: "0.9.79", directory: path.join(root, "missing") }).pruneDownloads()).toEqual([]);
    });
});
