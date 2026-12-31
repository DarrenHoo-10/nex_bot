import { createHash, randomBytes, randomUUID } from "node:crypto";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { copyFileSync, createReadStream, createWriteStream, existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { listInstallProfilesStrict, spawnClientDaemon, windowsDaemonPaths } from "./nex-client-daemon.mjs";
import { RUNTIME_MANIFEST_FILENAME, verifyRuntimeDirectoryTrusted } from "./runtime-manifest-verify.mjs";

const setupPattern = /^NexBot-(\d+\.\d+\.\d+)-x64-Client-Setup\.exe$/;
const DEFAULT_CHECK_TIMEOUT_MS = 15_000;
const DEFAULT_INSTALL_FRESHNESS_TIMEOUT_MS = 4_000;
const DEFAULT_DOWNLOAD_HEADER_TIMEOUT_MS = 30_000;
const DEFAULT_DOWNLOAD_STALL_TIMEOUT_MS = 45_000;
const DEFAULT_DOWNLOAD_TOTAL_TIMEOUT_MS = 30 * 60_000;
const DEFAULT_INSTALLER_TIMEOUT_MS = 300_000;
const WATCHDOG_SECONDS = 180;

function writeStreamChunk(out, chunk, getWriteError) {
  const existing = getWriteError();
  if (existing) return Promise.reject(existing);
  if (out.destroyed || out.writableEnded) return Promise.reject(new Error("写入更新文件失败"));
  if (out.write(chunk)) return Promise.resolve();
  return new Promise((resolve, reject) => {
    const cleanup = () => {
      out.off("drain", onDrain);
      out.off("error", onError);
      out.off("close", onClose);
    };
    const onDrain = () => { cleanup(); resolve(); };
    const onError = (error) => { cleanup(); reject(error); };
    const onClose = () => { cleanup(); reject(getWriteError() ?? new Error("写入更新文件被中断")); };
    out.once("drain", onDrain);
    out.once("error", onError);
    out.once("close", onClose);
  });
}

function finishWriteStream(out, getWriteError) {
  const existing = getWriteError();
  if (existing) return Promise.reject(existing);
  return new Promise((resolve, reject) => {
    let finished = false;
    const cleanup = () => {
      out.off("finish", onFinish);
      out.off("close", onClose);
      out.off("error", onError);
    };
    const onFinish = () => {
      finished = true;
      if (out.closed) { cleanup(); resolve(); }
    };
    const onClose = () => {
      cleanup();
      const error = getWriteError();
      if (error) reject(error);
      else if (finished) resolve();
      else reject(new Error("写入更新文件未完成"));
    };
    const onError = (error) => { cleanup(); reject(error); };
    out.once("finish", onFinish);
    out.once("close", onClose);
    out.once("error", onError);
    out.end();
  });
}

function destroyWriteStream(out) {
  return new Promise((resolve) => {
    if (out.closed) { resolve(); return; }
    const timer = setTimeout(() => { out.off("close", done); resolve(); }, 2000);
    timer.unref?.();
    const done = () => { clearTimeout(timer); resolve(); };
    out.once("close", done);
    try { out.destroy(); } catch { clearTimeout(timer); out.off("close", done); resolve(); }
  });
}

function safeRemoveFile(file) {
  try { rmSync(file, { force: true }); } catch { /* ignore */ }
}

async function renameWithRetry(from, to, attempts = 5, delayMs = 200) {
  for (let i = 0; i < attempts; i++) {
    try {
      renameSync(from, to);
      return;
    } catch (error) {
      const code = error && typeof error === "object" ? error.code : undefined;
      if (i === attempts - 1 || !["EPERM", "EBUSY", "EACCES"].includes(code)) throw error;
      await new Promise((resolve) => setTimeout(resolve, delayMs * (i + 1)));
    }
  }
}

/** -1, 0 or 1 for dotted numeric versions ("0.9.79" vs "0.9.8"). */
export function compareVersions(a, b) {
  const left = String(a).split(".").map(Number), right = String(b).split(".").map(Number);
  for (let i = 0; i < Math.max(left.length, right.length); i += 1) {
    const diff = (left[i] || 0) - (right[i] || 0);
    if (diff) return diff > 0 ? 1 : -1;
  }
  return 0;
}

const publicStatuses = new Set(["idle", "checking", "current", "downloading", "ready", "installing", "error", "unsupported"]);
const publicIssues = new Set(["scope", "cleanup", "profile", "package", "network", "handoff"]);

export function handoffIssue(reason) {
  if (reason === "profile_scope_unverified") return "scope";
  if (reason === "profile_cleanup_pending") return "cleanup";
  if (reason === "installer_changed") return "package";
  return typeof reason === "string" && reason.startsWith("profile_") ? "profile" : "handoff";
}

// Never serialize updater errors, release notes or profile/installer details into the renderer.
export function publicUpdateState(state) {
  const version = (value) => typeof value === "string" && /^\d+(?:\.\d+){1,3}$/.test(value) ? value : undefined;
  const issue = publicIssues.has(state.issue) ? state.issue : state.error ? "network" : undefined;
  return {
    status: publicStatuses.has(state.status) ? state.status : "error",
    current: version(state.current),
    version: version(state.version),
    ...(Number.isFinite(state.progress) ? { progress: Math.max(0, Math.min(1, state.progress)) } : {}),
    ...(state.status === "installing" && state.waiting === true
      ? { waiting: true, canCancel: state.canCancel === true } : {}),
    ...(issue ? { issue } : {}),
  };
}

/**
 * Checks Core for a newer Windows client, downloads it in the background and
 * verifies its size and SHA-256 before offering it. Continues checking even
 * after a version is ready so newer releases replace stale staged installers.
 * Nothing is installed without the user choosing "立即更新".
 */
export class ClientUpdater {
  constructor({
    version,
    directory,
    fetch: transport = fetch,
    changed = () => {},
    now = Date.now,
    checkTimeoutMs = DEFAULT_CHECK_TIMEOUT_MS,
    downloadHeaderTimeoutMs = DEFAULT_DOWNLOAD_HEADER_TIMEOUT_MS,
    downloadStallTimeoutMs = DEFAULT_DOWNLOAD_STALL_TIMEOUT_MS,
    downloadTotalTimeoutMs = DEFAULT_DOWNLOAD_TOTAL_TIMEOUT_MS,
  }) {
    Object.assign(this, {
      version,
      directory,
      transport,
      changed,
      now,
      checkTimeoutMs,
      downloadHeaderTimeoutMs,
      downloadStallTimeoutMs,
      downloadTotalTimeoutMs,
    });
    this.status = "idle";
    this.busy = false;
    this.offer = undefined;
    this.file = undefined;
    this.readyOffer = undefined;
    this.readyFile = undefined;
    this.progress = undefined;
    this.waiting = false;
    this.error = undefined;
    this.lastCheckedAt = 0;
    this.activeCheck = undefined;
    this.activeProbe = undefined;
    this.activeBackgroundOnly = false;
  }
  state() {
    return {
      status: this.status,
      current: this.version,
      version: this.offer?.version,
      progress: this.progress,
      ...(this.status === "installing" && this.waiting ? { waiting: true } : {}),
      ...(this.issue ? { issue: this.issue } : {}),
      ...(this.canCancel ? { canCancel: true } : {}),
      error: this.error,
      notes: this.offer?.notes,
    };
  }
  set(status, extra = {}) { Object.assign(this, { waiting: false, canCancel: false, issue: undefined, ...extra, status }); this.changed(this.state()); }
  hasReadyFile() { return Boolean(this.readyOffer && this.readyFile && existsSync(this.readyFile)); }
  clearReady() {
    this.readyOffer = undefined;
    this.readyFile = undefined;
    this.file = undefined;
  }
  /**
   * Deletes installers this client no longer needs: any setup at or below the
   * running version (already installed or older), leftover partial downloads
   * and unknown files. Keep the newest installer above the running version and
   * the watchdog's log while it can still be polling. Call before the first check.
   */
  pruneDownloads() {
    if (this.busy) return [];
    let entries;
    try { entries = readdirSync(this.directory, { withFileTypes: true }); } catch { return []; }
    const newer = entries
      .map((entry) => ({ entry, match: entry.isFile() ? setupPattern.exec(entry.name) : null }))
      .filter(({ match }) => match && compareVersions(match[1], this.version) > 0)
      .sort((a, b) => compareVersions(b.match[1], a.match[1]));
    const keep = newer[0]?.entry.name;
    const removed = [];
    for (const entry of entries) {
      if (!entry.isFile() || entry.name === keep) continue;
      const file = path.join(this.directory, entry.name);
      try {
        // The new GUI can start before the watchdog reads the relaunch marker.
        if (entry.name === "updater.log" && this.now() - lstatSync(file).mtimeMs < WATCHDOG_SECONDS * 1000) continue;
        rmSync(file, { force: true });
        removed.push(entry.name);
      } catch { /* in use: next start */ }
    }
    return removed;
  }
  restoreReady(error, issue) {
    if (!this.hasReadyFile()) return false;
    this.offer = this.readyOffer;
    this.file = this.readyFile;
    this.set("ready", { progress: 1, error, issue });
    return true;
  }
  sameOffer(first, second) {
    return Boolean(first && second && first.version === second.version && first.file === second.file && first.sha256 === second.sha256 && first.size === second.size);
  }
  validateOffer(offer) {
    if (offer?.available === false) return { available: false };
    if (offer?.available !== true) throw new Error("更新信息无效");
    const installer = setupPattern.exec(offer.file);
    if (!installer || installer[1] !== offer.version || !/^[a-f0-9]{64}$/.test(offer.sha256) || !Number.isSafeInteger(offer.size) || offer.size < 1 || !String(offer.url).startsWith("https://")) throw new Error("更新信息无效");
    return { available: true, offer };
  }
  async fetchOffer(origin, timeoutMs = this.checkTimeoutMs) {
    const url = new URL("/api/client/update", origin);
    url.searchParams.set("platform", "windows");
    url.searchParams.set("version", this.version);
    url.searchParams.set("format", "nsis");
    const response = await this.transport(url, { redirect: "error", signal: AbortSignal.timeout(timeoutMs) });
    if (!response.ok) {
      await response.body?.cancel?.().catch(() => {});
      throw new Error(`HTTP ${response.status}`);
    }
    return this.validateOffer(await response.json());
  }
  digest(file) {
    return new Promise((resolve, reject) => {
      const hash = createHash("sha256");
      const stream = createReadStream(file);
      stream.on("data", (chunk) => hash.update(chunk));
      stream.once("error", reject);
      stream.once("end", () => resolve(hash.digest("hex")));
    });
  }
  async matchesFile(file, offer) {
    if (!file || !existsSync(file)) return false;
    try {
      if (statSync(file).size !== offer.size) return false;
      return (await this.digest(file)) === offer.sha256;
    } catch {
      return false;
    }
  }
  cleanupStaleFiles(keepFile) {
    if (!existsSync(this.directory)) return;
    try {
      for (const name of readdirSync(this.directory)) {
        const full = path.join(this.directory, name);
        if (keepFile && full === keepFile) continue;
        if (setupPattern.test(name) || name.endsWith(".part")) safeRemoveFile(full);
      }
    } catch {
      // Cleanup is best-effort.
    }
  }
  checkIfStale(origin, { minIntervalMs = 10 * 60_000, background = true } = {}) {
    if (this.busy) return Promise.resolve(this.state());
    if (this.lastCheckedAt > 0 && this.now() - this.lastCheckedAt < minIntervalMs) return Promise.resolve(this.state());
    return this.check(origin, { background });
  }
  check(origin, { background = false, prefetchedOffer = undefined } = {}) {
    if (this.busy && this.activeCheck) {
      if (!background) this.activeBackgroundOnly = false;
      return this.activeCheck;
    }
    this.busy = true;
    this.activeBackgroundOnly = background;
    const hadReady = this.hasReadyFile();
    if (!hadReady && this.readyOffer) this.clearReady();
    if (prefetchedOffer) {
      this.offer = prefetchedOffer;
      this.set("downloading", { progress: 0, error: undefined });
    } else if (!background || !hadReady) {
      this.set("checking", { error: undefined });
    }
    const run = (async () => {
      try {
        const probe = prefetchedOffer
          ? Promise.resolve(this.validateOffer(prefetchedOffer))
          : this.fetchOffer(origin);
        this.activeProbe = probe;
        let result;
        try {
          result = await probe;
        } finally {
          if (this.activeProbe === probe) this.activeProbe = undefined;
        }
        this.lastCheckedAt = this.now();
        if (result.available === false) {
          this.clearReady();
          this.offer = undefined;
          this.cleanupStaleFiles(undefined);
          this.set("current", { error: undefined, progress: undefined });
          return this.state();
        }
        const offer = result.offer;
        const sameReady = this.readyOffer && this.sameOffer(this.readyOffer, offer);
        const targetFile = path.join(this.directory, offer.file);
        if (await this.matchesFile(targetFile, offer)) {
          this.readyOffer = offer;
          this.readyFile = targetFile;
          this.offer = offer;
          this.file = targetFile;
          this.cleanupStaleFiles(targetFile);
          if (!background || !sameReady || this.status !== "ready" || this.error) this.set("ready", { progress: 1, error: undefined });
          return this.state();
        }
        this.offer = offer;
        await this.download(offer, targetFile);
        this.readyOffer = offer;
        this.readyFile = targetFile;
        this.file = targetFile;
        this.cleanupStaleFiles(targetFile);
        this.set("ready", { progress: 1, error: undefined });
      } catch (error) {
        const message = error instanceof Error && error.message ? error.message : "检查更新失败";
        if (this.hasReadyFile()) {
          if (this.activeBackgroundOnly) {
            if (this.status !== "ready" || this.offer !== this.readyOffer) this.restoreReady(undefined);
          } else {
            this.restoreReady(message);
          }
        } else {
          this.clearReady();
          const issue = ["更新文件大小不符", "更新文件校验失败"].includes(message) ? "package" : "network";
          this.set("error", { error: message, issue, progress: undefined });
        }
      } finally {
        this.busy = false;
        this.activeCheck = undefined;
        this.activeBackgroundOnly = false;
      }
      return this.state();
    })();
    this.activeCheck = run;
    return run;
  }
  async prepareInstall(origin, { freshnessTimeoutMs = DEFAULT_INSTALL_FRESHNESS_TIMEOUT_MS } = {}) {
    if (this.busy) {
      if (this.status === "downloading") return { action: "updating", state: this.state() };
      if (this.activeProbe) {
        try { await this.activeProbe; } catch { /* handled by activeCheck */ }
        // Let activeCheck settle its next transition (downloading / ready / current).
        await Promise.resolve();
        if (this.status === "downloading") return { action: "updating", state: this.state() };
        if (this.status === "current") return { action: "current", state: this.state() };
      } else if (this.activeCheck) {
        await this.activeCheck;
      }
    }
    if (this.status !== "ready" || !this.readyOffer || !this.readyFile) throw new Error("更新尚未就绪");
    if (origin) {
      try {
        const latest = await this.fetchOffer(origin, freshnessTimeoutMs);
        this.lastCheckedAt = this.now();
        if (latest.available === false) {
          this.clearReady();
          this.offer = undefined;
          this.cleanupStaleFiles(undefined);
          this.set("current", { error: undefined, progress: undefined });
          return { action: "current", state: this.state() };
        }
        if (!this.sameOffer(latest.offer, this.readyOffer)) {
          const nextFile = path.join(this.directory, latest.offer.file);
          if (await this.matchesFile(nextFile, latest.offer)) {
            this.readyOffer = latest.offer;
            this.readyFile = nextFile;
            this.offer = latest.offer;
            this.file = nextFile;
            this.cleanupStaleFiles(nextFile);
            this.set("ready", { progress: 1, error: undefined });
          } else {
            const download = this.check(origin, { background: false, prefetchedOffer: latest.offer });
            void download.catch(() => {});
            return { action: "updating", state: this.state(), download };
          }
        }
      } catch {
        // Offline or slow Core must not block installing an already verified local installer.
      }
    }
    if (!(await this.matchesFile(this.readyFile, this.readyOffer))) {
      this.clearReady();
      this.set("error", { error: "更新文件已丢失或损坏，请重新检查更新", issue: "package", progress: undefined });
      throw new Error("更新文件已丢失或损坏，请重新检查更新");
    }
    return { action: "install", file: this.readyFile, offer: this.readyOffer };
  }
  readChunkWithTimeout(reader, controller, abortWith, getAbortReason) {
    return new Promise((resolve, reject) => {
      let settled = false;
      const done = (fn, value) => {
        if (settled) return;
        settled = true;
        clearTimeout(stallTimer);
        controller.signal.removeEventListener("abort", onAbort);
        fn(value);
      };
      const onAbort = () => {
        const reason = getAbortReason() ?? (controller.signal.reason instanceof Error ? controller.signal.reason : new Error("下载已中止"));
        void reader.cancel(reason).catch(() => {});
        done(reject, reason);
      };
      const stallTimer = setTimeout(() => {
        abortWith("下载更新超时，请重试");
        const reason = getAbortReason() ?? new Error("下载更新超时，请重试");
        void reader.cancel(reason).catch(() => {});
        done(reject, reason);
      }, this.downloadStallTimeoutMs);
      stallTimer.unref?.();
      if (controller.signal.aborted) { onAbort(); return; }
      controller.signal.addEventListener("abort", onAbort, { once: true });
      reader.read().then(
        (result) => done(resolve, result),
        (error) => done(reject, getAbortReason() ?? error),
      );
    });
  }
  async download(offer, targetFile = path.join(this.directory, offer.file)) {
    mkdirSync(this.directory, { recursive: true });
    const partial = `${targetFile}.part`;
    if (this.status !== "downloading" || this.progress !== 0 || this.offer !== offer) {
      this.offer = offer;
      this.set("downloading", { progress: 0, error: undefined });
    }
    const controller = new AbortController();
    let abortReason;
    const abortWith = (message) => {
      if (!abortReason) abortReason = new Error(message);
      try { controller.abort(abortReason); } catch { /* ignore */ }
    };
    const totalTimer = setTimeout(() => abortWith("下载更新总时间过长，请重试"), this.downloadTotalTimeoutMs);
    totalTimer.unref?.();
    const headerTimer = setTimeout(() => abortWith("连接更新服务器超时，请重试"), this.downloadHeaderTimeoutMs);
    headerTimer.unref?.();
    let response;
    try {
      response = await this.transport(offer.url, { redirect: "error", signal: controller.signal });
    } catch (error) {
      clearTimeout(headerTimer);
      clearTimeout(totalTimer);
      throw abortReason ?? error;
    }
    clearTimeout(headerTimer);
    if (!response.ok || !response.body) {
      clearTimeout(totalTimer);
      await response.body?.cancel?.().catch(() => {});
      throw new Error(`下载返回 HTTP ${response.status}`);
    }
    const hash = createHash("sha256");
    const out = createWriteStream(partial);
    let writeError = null;
    out.on("error", (error) => { writeError = error; });
    const reader = response.body.getReader();
    let received = 0, reported = 0;
    try {
      while (true) {
        const next = await this.readChunkWithTimeout(reader, controller, abortWith, () => abortReason);
        if (next.done) break;
        const chunk = next.value;
        if (!chunk || !chunk.byteLength) continue;
        received += chunk.byteLength;
        if (received > offer.size) throw new Error("更新文件大小不符");
        hash.update(chunk);
        await writeStreamChunk(out, chunk, () => writeError);
        if (received - reported > offer.size / 50 || received === offer.size) {
          reported = received;
          this.set("downloading", { progress: Math.min(1, received / offer.size) });
        }
      }
      await finishWriteStream(out, () => writeError);
    } catch (error) {
      abortWith(error instanceof Error ? error.message : "下载中断");
      await reader.cancel().catch(() => {});
      await destroyWriteStream(out);
      safeRemoveFile(partial);
      throw abortReason ?? error;
    } finally {
      clearTimeout(totalTimer);
      try { reader.releaseLock(); } catch { /* ignore */ }
    }
    if (received !== offer.size || hash.digest("hex") !== offer.sha256) {
      safeRemoveFile(partial);
      throw new Error("更新文件校验失败");
    }
    await renameWithRetry(partial, targetFile);
  }
}

/**
 * Wait for the client to exit before NSIS replaces files in its registered directory.
 * Windows PowerShell 5.1 (ConsoleHost) exits immediately with code 0 without running
 * scripts when spawned with `detached: true` (DETACHED_PROCESS), while a direct
 * non-detached child is terminated when Electron quits. Run a short-lived hidden
 * launcher (`detached: false`) in `%TEMP%` (never `$INSTDIR`) that hands off to an
 * independent hidden PowerShell via `Start-Process`, wait for both the client and
 * lingering processes in `$INSTDIR`, run Setup with a bounded timeout, and always
 * relaunch the client afterwards.
 *
 * Remote devices depend on the client coming back: the relaunch is retried until the
 * client is seen running, and a second hidden watchdog starts the client if the updater
 * itself dies. The watchdog leaves as soon as this handoff's success line is logged.
 */
/**
 * Builds the standalone detached PowerShell updater & independent watchdog scripts without
 * spawning any process, so callers and tests can inspect the exact encoded scripts and handoff plan (S3.06).
 */
export function buildInstallerAfterExitPlan({
  downloaded,
  currentExe,
  pid,
  args,
  installerTimeoutMs = DEFAULT_INSTALLER_TIMEOUT_MS,
  logFile,
}) {
  if (!Number.isSafeInteger(pid) || pid < 1) throw new Error("无效的进程 ID");
  const quote = (value) => `'${String(value).replace(/'/g, "''")}'`;
  const launchArgs = args.map((arg) => {
    const escaped = arg.replace(/(\\*)"/g, '$1$1\\"').replace(/\\+$/, "$&$&");
    return `"${escaped}"`;
  }).join(" ");
  const argumentList = launchArgs ? ` -ArgumentList ${quote(launchArgs)}` : "";
  const resolvedLog = logFile ?? path.join(path.dirname(downloaded), "updater.log");
  const doneMarker = `handoff ${randomUUID()}: client running`;
  const shared = [
    `$logFile = ${quote(resolvedLog)}`,
    // Unique per handoff so a success line left by an earlier update never satisfies this watchdog.
    `$done = ${quote(doneMarker)}`,
    `$clientExe = ${quote(currentExe)}`,
    `function Write-UpdateLog([string]$msg) { try { Add-Content -LiteralPath $logFile -Value ("[" + (Get-Date -Format 'o') + "] " + $msg) -ErrorAction SilentlyContinue } catch {} }`,
    `function Test-Running([string]$file) { [bool](Get-Process -Name ([IO.Path]::GetFileNameWithoutExtension($file)) -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $file }) }`,
    `function Start-Client([string]$reason) {`,
    `  if (Test-Running $clientExe) { return }`,
    `  if (-not (Test-Path -LiteralPath $clientExe)) { Write-UpdateLog "client executable missing ($reason)"; return }`,
    `  try { Start-Process -FilePath $clientExe${argumentList} -WorkingDirectory $env:TEMP -ErrorAction Stop; Write-UpdateLog "client started ($reason)" }`,
    `  catch { Write-UpdateLog ("client start failed ($reason) code=" + $_.Exception.HResult) }`,
    `}`,
  ];
  const scriptLines = [
    ...shared,
    `try { Set-Location -LiteralPath $env:TEMP -ErrorAction SilentlyContinue } catch {}`,
    `Write-UpdateLog "handoff started target=${setupPattern.exec(path.basename(downloaded))?.[1] ?? "unknown"}"`,
    // Avoid Wait-Process: Windows PowerShell 5.1 calls Process.EnableRaisingEvents -> OpenProcess(PROCESS_ALL_ACCESS),
    // which fails with Win32Exception (Access Denied / STATUS_PROCESS_IS_TERMINATING) while Electron is tearing down
    // and returns immediately under -ErrorAction SilentlyContinue, causing the next Get-Process check to abort with exit 1.
    `$waitDeadline = (Get-Date).AddSeconds(60)`,
    `while (Get-Process -Id ${pid} -ErrorAction SilentlyContinue) {`,
    `  if ((Get-Date) -ge $waitDeadline) {`,
    `    Write-UpdateLog "client pid=${pid} still alive after 60s, forcing termination"`,
    `    try { Stop-Process -Id ${pid} -Force -ErrorAction SilentlyContinue } catch {}`,
    `    Start-Sleep -Milliseconds 500`,
    `    break`,
    `  }`,
    `  Start-Sleep -Milliseconds 200`,
    `}`,
    `if (Get-Process -Id ${pid} -ErrorAction SilentlyContinue) { Write-UpdateLog "client pid=${pid} did not exit within 60s"; exit 1 }`,
    `$installDir = ([IO.Path]::GetFullPath([IO.Path]::GetDirectoryName(${quote(currentExe)}))).TrimEnd('\\') + '\\'`,
    `$uninstallerName = 'Uninstall ' + [IO.Path]::GetFileName(${quote(currentExe)})`,
    `$deadline = (Get-Date).AddSeconds(5)`,
    `do {`,
    `  $left = @(Get-Process -ErrorAction SilentlyContinue | Where-Object { try { $p = $_.MainModule.FileName; $p -and ([IO.Path]::GetFileName($p) -ne $uninstallerName) -and $p.StartsWith($installDir, [StringComparison]::OrdinalIgnoreCase) } catch { $false } })`,
    `  if ($left.Count -eq 0) { break }`,
    `  Start-Sleep -Milliseconds 250`,
    `} while ((Get-Date) -lt $deadline)`,
    `foreach ($p in $left) { try { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue } catch {} }`,
    `if ($left.Count -gt 0) { Start-Sleep -Milliseconds 500 }`,
    `try {`,
    `  Write-UpdateLog "launching installer"`,
    `  $installer = Start-Process -FilePath ${quote(downloaded)} -ArgumentList '/S --updated' -WorkingDirectory $env:TEMP -PassThru -ErrorAction Stop`,
    `  try { $null = $installer.Handle } catch {}`,
    `  if (-not $installer.WaitForExit(${installerTimeoutMs})) {`,
    `    Write-UpdateLog "installer timed out after ${installerTimeoutMs}ms pid=$($installer.Id)"`,
    `    try { $tk = Start-Process -FilePath 'taskkill.exe' -ArgumentList @('/F','/T','/PID',"$($installer.Id)") -WindowStyle Hidden -PassThru -ErrorAction SilentlyContinue; if ($tk) { [void]$tk.WaitForExit(10000) } } catch {}`,
    `    try { Stop-Process -Id $installer.Id -Force -ErrorAction SilentlyContinue } catch {}`,
    `  } else {`,
    `    Write-UpdateLog "installer exited code=$($installer.ExitCode)"`,
    `  }`,
    `} catch {`,
    `  Write-UpdateLog ("installer failed code=" + $_.Exception.HResult)`,
    `} finally {`,
    `  for ($attempt = 1; $attempt -le 5 -and -not (Test-Running $clientExe); $attempt++) { Start-Client "relaunch $attempt"; Start-Sleep -Seconds 10 }`,
    `  if (Test-Running $clientExe) { Write-UpdateLog $done } else { Write-UpdateLog "client is not running after 5 relaunch attempts" }`,
    `}`,
  ];
  // Independent of the updater: once Setup has had time to finish, bring the client back if nothing else did.
  const watchdogLines = [
    ...shared,
    `$until = (Get-Date).AddSeconds(${WATCHDOG_SECONDS})`,
    `while ((Get-Date) -lt $until) {`,
    `  if ((Test-Path -LiteralPath $logFile) -and (Select-String -LiteralPath $logFile -SimpleMatch -Pattern $done -Quiet)) { exit 0 }`,
    `  Start-Sleep -Seconds 3`,
    `}`,
    `$deadline = (Get-Date).AddMinutes(20)`,
    `while ((Test-Running ${quote(downloaded)}) -and (Get-Date) -lt $deadline) { Start-Sleep -Seconds 5 }`,
    `Start-Client "watchdog"`,
  ];
  const hidden = (lines) => `Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -WindowStyle Hidden -WorkingDirectory $env:TEMP -ArgumentList @('-NoProfile','-NonInteractive','-WindowStyle','Hidden','-EncodedCommand','${Buffer.from(lines.join("\n"), "utf16le").toString("base64")}') -ErrorAction Stop`;
  const launcherCommand = `${hidden(scriptLines)}; ${hidden(watchdogLines)}`;
  return {
    launcherCommand,
    scriptLines,
    watchdogLines,
    resolvedLog,
    doneMarker,
  };
}

export async function runInstallerAfterExit({
  downloaded,
  currentExe,
  pid,
  args,
  launch = spawn,
  timeoutMs = 15_000,
  installerTimeoutMs = DEFAULT_INSTALLER_TIMEOUT_MS,
  logFile,
  cwd = os.tmpdir(),
}) {
  if (!existsSync(downloaded)) throw new Error("更新文件已丢失，请重新下载");
  const { launcherCommand: launcher } = buildInstallerAfterExitPlan({
    downloaded,
    currentExe,
    pid,
    args,
    installerTimeoutMs,
    logFile,
  });
  const child = launch(
    "powershell.exe",
    ["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", launcher],
    { detached: false, stdio: "ignore", windowsHide: true, cwd },
  );
  await new Promise((resolve, reject) => {
    let settled = false;
    const finish = (error) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (error) reject(error);
      else resolve();
    };
    const timer = setTimeout(() => {
      try { child.kill(); } catch { /* ignore */ }
      finish(new Error("启动更新程序超时"));
    }, timeoutMs);
    child.once("error", (error) => finish(error));
    child.once("exit", (code, signal) => {
      if (code === 0) finish();
      else finish(new Error(signal ? `更新启动器异常终止 (${signal})` : `无法启动更新程序 (退出码 ${code ?? "未知"})`));
    });
  });
}

// ---------------------------------------------------------------------------
// Stage 3: Standalone Windows Update Handoff Coordinator Integration (P0-04 / R08 / F03)

/**
 * Builds deterministic relaunch arguments for post-update GUI reopen:
 * strictly preserves `--profile=...` and `--origin=...`, appends `--auto-relaunch`,
 * and strips transient control flags (`--quit`, `--uninstall-stop`, duplicates).
 */
export function buildUpdateRelaunchArgs(argv = process.argv) {
  const preserved = [];
  const seenPrefixes = new Set();
  for (const raw of argv) {
    if (typeof raw !== "string") continue;
    if (raw.startsWith("--profile=") && !seenPrefixes.has("--profile=")) {
      seenPrefixes.add("--profile=");
      preserved.push(raw);
    } else if (raw.startsWith("--origin=") && !seenPrefixes.has("--origin=")) {
      seenPrefixes.add("--origin=");
      preserved.push(raw);
    }
  }
  preserved.push("--auto-relaunch");
  return preserved;
}

/** Deterministic per-install path for persistent `handoff-journal.json` outside `$INSTDIR`. */
export function resolveHandoffJournalPath({
  installDir,
  localAppData = process.env.LOCALAPPDATA || path.join(os.homedir(), "AppData", "Local"),
}) {
  const hash = createHash("sha256").update(path.resolve(installDir).toLowerCase()).digest("hex").slice(0, 16);
  return path.join(localAppData, "NexBotClient", "handoff", `handoff-journal-${hash}.json`);
}

/**
 * Preserves BOTH the verified previous runtime directory AND a separate trusted copy of its
 * `runtime-manifest.json` outside `$INSTDIR` before NSIS replaces `$INSTDIR` (F03).
 */
export function preservePreviousRuntimeSnapshot({
  sourceRuntimeDir,
  manifestPath,
  rootDigest,
  backupBaseDir,
  version = "0.0.0",
  platform = process.platform,
  arch = process.arch,
}) {
  const src = path.resolve(sourceRuntimeDir);
  const srcManifest = manifestPath ? path.resolve(manifestPath) : path.join(src, RUNTIME_MANIFEST_FILENAME);
  const verified = verifyRuntimeDirectoryTrusted(src, {
    ...(rootDigest ? { expectedRootDigest: rootDigest } : {}),
    expectedPlatform: platform,
    expectedArch: arch,
  });
  if (!verified.ok || !verified.manifest) {
    throw new Error(`无法保留旧版运行时备份：${verified.error ?? "manifest verification failed"}`);
  }
  const digest = verified.manifest.rootDigest;
  const safeVer = String(version || verified.manifest.appVersion || "0.0.0").replace(/[^0-9A-Za-z._-]/g, "_").slice(0, 32);
  const targetDir = path.join(path.resolve(backupBaseDir), `prev-${safeVer}-${digest.slice(0, 12)}`);
  const trustedManifestCopy = path.join(path.resolve(backupBaseDir), `prev-${safeVer}-${digest.slice(0, 12)}.manifest.json`);

  mkdirSync(path.resolve(backupBaseDir), { recursive: true, mode: 0o700 });
  if (existsSync(targetDir)) {
    const existingOk = verifyRuntimeDirectoryTrusted(targetDir, {
      expectedRootDigest: digest,
      expectedPlatform: platform,
      expectedArch: arch,
    });
    if (existingOk.ok && existsSync(trustedManifestCopy) && !lstatSync(trustedManifestCopy).isSymbolicLink()) {
      return {
        previousVersionPath: targetDir,
        previousManifestPath: trustedManifestCopy,
        previousAnchorRootDigest: digest,
      };
    }
    rmSync(targetDir, { recursive: true, force: true });
  }
  const nonce = randomBytes(4).toString("hex");
  const tempDir = `${targetDir}.tmp-${process.pid}-${nonce}`;
  try {
    // Electron 39's recursive cpSync can corrupt non-ASCII Windows paths.
    // Copy only the verified files, as in stageRuntimeAtomicallyTrusted.
    mkdirSync(tempDir, { mode: 0o700 });
    for (const rel of Object.keys(verified.manifest.files)) {
      const dest = path.join(tempDir, rel);
      mkdirSync(path.dirname(dest), { recursive: true, mode: 0o700 });
      copyFileSync(path.join(src, rel), dest);
    }
    copyFileSync(path.join(src, RUNTIME_MANIFEST_FILENAME), path.join(tempDir, RUNTIME_MANIFEST_FILENAME));
    const tempCheck = verifyRuntimeDirectoryTrusted(tempDir, {
      expectedRootDigest: digest,
      expectedPlatform: platform,
      expectedArch: arch,
    });
    if (!tempCheck.ok) {
      throw new Error(`旧版运行时备份复核失败：${tempCheck.error ?? "unknown"}`);
    }
    renameSync(tempDir, targetDir);
    const tempManifest = `${trustedManifestCopy}.tmp-${process.pid}-${nonce}`;
    copyFileSync(srcManifest, tempManifest);
    renameSync(tempManifest, trustedManifestCopy);
  } catch (error) {
    try { rmSync(tempDir, { recursive: true, force: true }); } catch { /* ignore */ }
    throw error;
  }
  return {
    previousVersionPath: targetDir,
    previousManifestPath: trustedManifestCopy,
    previousAnchorRootDigest: digest,
  };
}

function defaultConnectProfileIpc({ daemonModule, profileDir, runtime, fixtureMode, requireCodeSignature, platform = process.platform }) {
  let expectedSid;
  if (platform === "win32" && runtime?.winIpcHelper && existsSync(runtime.winIpcHelper)) {
    expectedSid = execFileSync(runtime.winIpcHelper, ["--current-user-sid"], {
      encoding: "utf8",
      windowsHide: true,
      timeout: 5_000,
    }).trim();
  }
  const endpoint =
    platform === "win32"
      ? daemonModule.resolveWindowsPipeName({
          userIdentity: expectedSid || os.userInfo().username,
          profileId: profileDir,
          fixtureMode: Boolean(fixtureMode),
        })
      : daemonModule.resolveSafeUnixSocketPath({
          primaryDir: path.join(profileDir, "daemon"),
          profileId: profileDir,
          profileRoot: profileDir,
        });
  return daemonModule.connectUpdateCoordinatorIpc({
    endpoint,
    platform,
    winIpcHelperPath: platform === "win32" ? runtime?.winIpcHelper : undefined,
    verifyServerPeer: (peer) => {
      if (!peer || !Number.isInteger(peer.pid) || peer.pid <= 1) return false;
      if (platform === "win32") {
        if (expectedSid && (!peer.sid || peer.sid.toLowerCase() !== expectedSid.toLowerCase())) return false;
        if (requireCodeSignature && peer.authenticodeVerified !== true) return false;
      }
      return true;
    },
  });
}

/**
 * Coordinates the pre-installer Stage 3 Windows handoff across ALL profiles registered for `installDir` (F03):
 * 1. Strictly enumerates ALL profiles via `listInstallProfilesStrict` (never skips because GUI is closed).
 * 2. Preserves the verified previous runtime & trusted manifest copy outside `$INSTDIR`.
 * 3. With idleWait, wait for busy profiles to finish while they still accept work. Then drain
 *    every active profile to safepoint (`enter_draining` -> `handoff_status` -> `prepare_handoff`,
 *    keeping `herdr-core` terminals alive!) and verifies `runtime.lock` release before launching NSIS.
 * 4. On drain timeout, cancels draining (`cancel_draining`) so old Daemons continue running and defers update.
 * 5. On stop intent (`stopAll`/`logout`/`revoked`), aborts immediately without reviving or swapping.
 * 6. Writes persistent `handoff-journal.json` (`phase: "swapping"`) and launches NSIS with preserved `--profile`/`--origin` + `--auto-relaunch`.
 */
export async function prepareWindowsUpdateHandoff({
  daemonModule,
  installDir,
  fallbackProfileDir,
  localAppData = process.env.LOCALAPPDATA || path.join(os.homedir(), "AppData", "Local"),
  targetVersion,
  currentVersion = "0.0.0",
  runtime,
  downloadedInstaller,
  currentExe,
  pid,
  argv = process.argv,
  fixtureMode = false,
  requireCodeSignature = false,
  platform = process.platform,
  arch = process.arch,
  drainTimeoutMs = 30_000,
  idleWait,
  lockReleaseTimeoutMs = 10_000,
  pollIntervalMs = 150,
  connectIpc,
  launchInstaller = runInstallerAfterExit,
  listProfilesStrict = () => listInstallProfilesStrict({ installDir, localAppData, fallbackProfileDir }),
  preservePrevious = preservePreviousRuntimeSnapshot,
}) {
  const journalPath = resolveHandoffJournalPath({ installDir, localAppData });
  const nowFn = Date.now;
  const inspection = await daemonModule.inspectInstallProfilesForHandoff({
    listProfilesStrict,
    platform,
  });

  const journal = {
    version: 1,
    handoffId: randomUUID(),
    targetVersion: String(targetVersion || "0.0.0"),
    authorizedCandidatePath: path.resolve(installDir),
    candidateManifestPath: path.join(path.resolve(installDir), "resources", "client-executor", RUNTIME_MANIFEST_FILENAME),
    candidateAnchorRootDigest: "0".repeat(64),
    previousVersionPath: runtime?.runtimeDir ? path.resolve(runtime.runtimeDir) : path.resolve(installDir),
    previousManifestPath: runtime?.runtimeDir
      ? path.join(path.resolve(runtime.runtimeDir), RUNTIME_MANIFEST_FILENAME)
      : path.join(path.resolve(installDir), "resources", "client-executor", RUNTIME_MANIFEST_FILENAME),
    previousAnchorRootDigest: runtime?.rootDigest || "0".repeat(64),
    installDir: path.resolve(installDir),
    profiles: inspection.profiles.map((p) => ({
      profileDir: p.profileDir,
      phase: p.active ? "pending" : "idle_skip",
      initialCommandSeq: p.initialCommandSeq,
      wasActiveBeforeHandoff: p.active,
      previousDaemonPid: p.ownerPid,
      previousDaemonCreateTime: p.ownerCreateTime,
      candidateDaemonPid: null,
      candidateDaemonCreateTime: null,
      endpointsVerified: false,
      error: null,
    })),
    stopIntent: false,
    phase: "inspecting",
    startedAt: nowFn(),
    updatedAt: nowFn(),
    error: null,
  };

  const persist = () => {
    journal.updatedAt = nowFn();
    daemonModule.writeHandoffJournalAtomic(journalPath, journal);
  };

  if (!inspection.canProceed) {
    journal.phase = "deferred";
    journal.error = inspection.error ?? "无法核实全部后台配置，已延后更新";
    persist();
    return { ok: false, status: "deferred", reason: inspection.reason, error: journal.error, journalPath, journal };
  }

  const relaunchArgs = buildUpdateRelaunchArgs(argv);

  if (inspection.allIdle) {
    journal.phase = "swapping";
    persist();
    await launchInstaller({ downloaded: downloadedInstaller, currentExe, pid, args: relaunchArgs });
    return { ok: true, status: "swapping", directSwap: true, relaunchArgs, journalPath, journal };
  }

  // Preserve verified previous runtime & separate trusted manifest BEFORE draining/swapping (F03).
  if (runtime?.runtimeDir && runtime?.rootDigest) {
    const backupBaseDir = path.join(localAppData, "NexBotClient", "runtime-backup");
    const preserved = preservePrevious({
      sourceRuntimeDir: runtime.runtimeDir,
      manifestPath: path.join(runtime.runtimeDir, RUNTIME_MANIFEST_FILENAME),
      rootDigest: runtime.rootDigest,
      backupBaseDir,
      version: currentVersion,
      platform,
      arch,
    });
    journal.previousVersionPath = preserved.previousVersionPath;
    journal.previousManifestPath = preserved.previousManifestPath;
    journal.previousAnchorRootDigest = preserved.previousAnchorRootDigest;
  }

  const activeRecords = journal.profiles.filter((p) => p.wasActiveBeforeHandoff);
  const ipcByProfile = new Map();
  const closeAllIpc = () => {
    for (const handle of ipcByProfile.values()) {
      try { handle.close(); } catch { /* ignore */ }
    }
    ipcByProfile.clear();
  };
  const cancelAllDraining = async () => {
    let cancelled = true;
    for (const rec of activeRecords) {
      if (rec.phase !== "draining") continue;
      const handle = ipcByProfile.get(rec.profileDir);
      // An unacknowledged release must remain visible to the caller and journal.
      try {
        if ((await handle?.cancelDraining())?.ok) rec.phase = "deferred";
        else cancelled = false;
      } catch { cancelled = false; }
    }
    return cancelled;
  };
  const connectFor = (profileDir) =>
    connectIpc
      ? connectIpc(profileDir, { role: "update_coordinator" })
      : defaultConnectProfileIpc({ daemonModule, profileDir, runtime, fixtureMode, requireCodeSignature, platform });

  const defer = async (reason, error) => {
    const released = await cancelAllDraining();
    closeAllIpc();
    journal.phase = journal.stopIntent ? "stop_preempted" : released ? "deferred" : "blocked_unverified";
    if (!released && !journal.stopIntent) {
      reason = "drain_release_unverified";
      error = "无法确认后台已恢复接收任务，请检查后台状态";
    }
    journal.error = error;
    persist();
    return { ok: false, status: journal.phase, reason, error, journalPath, journal };
  };
  const stop = (rec) => {
    rec.phase = "stop_preempted";
    journal.stopIntent = true;
    return defer("stop_intent_preempted", "检测到停止后台或退出登录指令，已取消更新");
  };
  const changed = () => defer("handoff_changed", "登录或后台状态已变化，已取消更新");
  const checkLedger = (rec) => {
    const locks = new daemonModule.ProfileLockManager(rec.profileDir, { platform });
    const result = locks.tryReadDesiredState();
    if (!result.ok) return defer("profile_ledger_corrupt", "配置目录状态账本损坏，已延后更新");
    if (daemonModule.isStopDesired(result.ledger)) return stop(rec);
    if (idleWait && (result.ledger.commandSeq !== rec.initialCommandSeq || !idleWait.stillCurrent())) return changed();
    return null;
  };
  const probe = async () => {
    let busy = false;
    for (const rec of activeRecords) {
      const failure = checkLedger(rec);
      if (failure) return { failure: await failure };
      const status = await ipcByProfile.get(rec.profileDir).handoffStatus().catch(() => null);
      const count = status?.workload?.activeTotal;
      if (!Number.isSafeInteger(count) || count < 0 || status.runtimeLockHeld === false) {
        return { failure: await defer("handoff_status_unverified", "无法核实后台任务状态，更新已延后") };
      }
      if (idleWait && (status.runtimeLockHeld !== true || status.draining !== (rec.phase === "draining") ||
          (rec.previousDaemonPid && status.daemonPid !== rec.previousDaemonPid))) {
        return { failure: await changed() };
      }
      if (count > 0) busy = true;
    }
    return { busy };
  };

  try {
    for (const rec of activeRecords) {
      const failure = checkLedger(rec);
      if (failure) return await failure;
      try {
        ipcByProfile.set(rec.profileDir, await connectFor(rec.profileDir));
      } catch (error) {
        return await defer("ipc_connect_failed", `无法连接后台服务进行安全排空，已延后更新（${error instanceof Error ? error.message : String(error)}）`);
      }
    }

    let waited = false;
    const resumeWaiting = async () => {
      // Safe only before the first prepare. Release every gate before sleeping so
      // approvals, follow-ups and other sessions can continue on the old daemon.
      if (!await cancelAllDraining()) return false;
      if (journal.phase !== "deferred") {
        journal.phase = "deferred";
        persist();
      }
      if (!idleWait.stillCurrent()) return false;
      waited = true;
      await idleWait.onWaiting?.();
      await new Promise((resolve) => setTimeout(resolve, idleWait.pollIntervalMs ?? 2_000));
      return true;
    };
    handoff: for (;;) {
      if (idleWait) {
        const { busy, failure } = await probe();
        if (failure) return failure;
        if (busy) {
          if (!await resumeWaiting()) return await changed();
          continue;
        }
        if (!idleWait.stillCurrent()) return await changed();
        if (waited) {
          // A long wait may outlive the downloaded file, the login, or even the set
          // of profiles sharing this installation. Revalidate before touching any daemon.
          if (!await idleWait.verifyInstaller()) return await defer("installer_changed", "更新文件已丢失或损坏，请重新检查更新");
          const current = await daemonModule.inspectInstallProfilesForHandoff({ listProfilesStrict, platform });
          if (!current.canProceed) return await defer(current.reason, current.error ?? "无法核实后台配置");
          if (current.profiles.length !== inspection.profiles.length ||
              !inspection.profiles.every((old) => current.profiles.some((p) =>
                p.profileDir === old.profileDir && p.active === old.active && p.ownerPid === old.ownerPid &&
                p.ownerCreateTime === old.ownerCreateTime && p.initialCommandSeq === old.initialCommandSeq &&
                p.desiredState === old.desiredState))) return await changed();
        }
      }

      journal.phase = "draining";
      persist();
      for (const rec of activeRecords) {
        const failure = checkLedger(rec);
        if (failure) return await failure;
        const drainRes = await ipcByProfile.get(rec.profileDir).enterDraining().catch(() => null);
        if (!drainRes?.ok) {
          if (drainRes?.reason === "stop_preempted") return await stop(rec);
          return await defer(drainRes?.reason || "enter_draining_failed", "后台暂无法进入排空状态，更新已延后");
        }
        if (typeof drainRes.daemonPid === "number") rec.previousDaemonPid = drainRes.daemonPid;
        if (typeof drainRes.daemonCreateTime === "string") rec.previousDaemonCreateTime = drainRes.daemonCreateTime;
        rec.phase = "draining";
        persist();
      }

      const drainDeadline = nowFn() + drainTimeoutMs;
      for (;;) {
        const { busy, failure } = await probe();
        if (failure) return failure;
        if (!busy) break;
        if (idleWait) {
          if (!await resumeWaiting()) return await changed();
          continue handoff;
        }
        if (nowFn() >= drainDeadline) return await defer("drain_timeout", "后台任务正在执行，更新已延后");
        await new Promise((resolve) => setTimeout(resolve, pollIntervalMs).unref?.());
      }

      if (idleWait?.beforeCommit) await idleWait.beforeCommit();
      for (const rec of activeRecords) {
        if (idleWait && !idleWait.stillCurrent() && !activeRecords.some((r) => r.phase === "prepared")) {
          return await changed();
        }
        // Last cancellable point. No await between the final check and first prepare.
        if (!activeRecords.some((r) => r.phase === "prepared")) idleWait?.onCommitting?.();
        const prep = await ipcByProfile.get(rec.profileDir).prepareHandoff().catch(() => null);
        if (!prep?.ok) {
          if (prep?.reason === "stop_preempted") {
            rec.phase = "stop_preempted";
            journal.stopIntent = true;
            continue;
          }
          if (!activeRecords.some((r) => r.phase === "prepared")) {
            if (idleWait && !journal.stopIntent && prep?.reason === "workload_not_drained") {
              if (!await resumeWaiting()) return await changed();
              continue handoff;
            }
            return await defer(prep?.reason || "prepare_handoff_failed", "旧后台未能完成安全交接准备，更新已延后");
          }
          await cancelAllDraining();
          closeAllIpc();
          journal.phase = "blocked_unverified";
          journal.error = "部分后台未能安全释放运行锁，已阻塞更新";
          persist();
          return { ok: false, status: "blocked_unverified", reason: prep?.reason || "prepare_handoff_failed", error: journal.error, journalPath, journal };
        }
        if (typeof prep.daemonPid === "number") rec.previousDaemonPid = prep.daemonPid;
        if (typeof prep.daemonCreateTime === "string") rec.previousDaemonCreateTime = prep.daemonCreateTime;
        rec.phase = "prepared";
        persist();
      }
      break;
    }
    closeAllIpc();

    const preparedRecords = activeRecords.filter((r) => r.phase === "prepared");
    if (preparedRecords.length === 0 && journal.stopIntent) {
      journal.phase = "stop_preempted";
      journal.error = "检测到停止后台或退出登录指令，已取消更新";
      persist();
      return { ok: false, status: "stop_preempted", reason: "stop_intent_preempted", error: journal.error, journalPath, journal };
    }

    const releaseDeadline = nowFn() + lockReleaseTimeoutMs;
    for (;;) {
      let allReleased = true;
      for (const rec of preparedRecords) {
        const locks = new daemonModule.ProfileLockManager(rec.profileDir, { platform });
        const lockProbe = await locks.inspectRuntimeLock().catch(() => ({ active: true, owner: null }));
        if (lockProbe.active) {
          allReleased = false;
          break;
        }
      }
      if (allReleased) break;
      if (nowFn() >= releaseDeadline) {
        journal.phase = "blocked_unverified";
        journal.error = "旧后台未在期限内释放运行锁，已阻塞更新以防止双写";
        persist();
        return { ok: false, status: "blocked_unverified", reason: "previous_runtime_lock_not_released", error: journal.error, journalPath, journal };
      }
      await new Promise((resolve) => setTimeout(resolve, pollIntervalMs).unref?.());
    }

    journal.phase = "swapping";
    persist();
    await launchInstaller({ downloaded: downloadedInstaller, currentExe, pid, args: relaunchArgs });
    return { ok: true, status: "swapping", directSwap: false, relaunchArgs, journalPath, journal };
  } catch (error) {
    await cancelAllDraining();
    closeAllIpc();
    journal.phase = "failed";
    journal.error = error instanceof Error ? error.message : String(error);
    persist();
    throw error;
  }
}

async function defaultLaunchHandoffDaemon({
  daemonModule,
  request,
  defaultProfileDir,
  spawnImpl,
  appVersion,
  guiExecutable,
  uninstallerExecutable,
  requireCodeSignature,
  fixtureMode,
  platform = process.platform,
}) {
  // Both versions are verified executor trees. Never fall back to Electron if a file is missing.
  const runtime = windowsDaemonPaths(path.resolve(request.runtimePath));
  for (const file of [runtime.nodePath, runtime.daemonScript, runtime.winIpcHelper]) {
    if (!lstatSync(file).isFile()) throw new Error(`后台启动文件异常：${file}`);
  }
  const profileDir = path.resolve(request.profileDir);
  const isDefault = defaultProfileDir && profileDir.toLowerCase() === path.resolve(defaultProfileDir).toLowerCase();
  // Read the same profile-local identity as clientInstanceId(), never the initiating GUI's ID.
  const idFile = path.join(profileDir, "client-instance-id");
  const machineId = existsSync(idFile) && lstatSync(idFile).isFile() ? readFileSync(idFile, "utf8").trim() : undefined;
  const child = spawnClientDaemon({
    runtime, profileDir, profileName: isDefault ? "default" : profileDir, machineId,
    appVersion, guiExecutable, uninstallerExecutable, requireCodeSignature, fixtureMode, spawnImpl,
  }, { autoRelaunch: true });
  // Route asynchronous startup errors back to the coordinator for rollback.
  await once(child, "spawn");
  if (!child.pid) {
    throw new Error("无法启动后台更新候选进程");
  }
  let processCreateTime = null;
  if (typeof daemonModule?.readProcessCreateTime === "function") {
    try {
      processCreateTime = (await daemonModule.readProcessCreateTime(child.pid, { platform })) ?? null;
    } catch {
      processCreateTime = null;
    }
  }
  return { pid: child.pid, processCreateTime };
}

/**
 * Post-installer startup finalizer: when `handoff-journal.json` is in `"swapping"`, verifies candidate
 * local readiness for all handed-off profiles (offline-decoupled!) and commits, OR rolls back to the
 * preserved verified previous staged runtime if candidate crashes or times out holding `runtime.lock` (F03).
 */
export async function finalizeWindowsUpdateHandoffAfterBoot({
  daemonModule,
  installDir,
  profileDir,
  defaultProfileDir,
  spawnImpl,
  localAppData = process.env.LOCALAPPDATA || path.join(os.homedir(), "AppData", "Local"),
  candidateRuntime,
  candidateManifestPath,
  candidateAnchorRootDigest,
  appVersion,
  guiExecutable,
  uninstallerExecutable,
  requireCodeSignature = false,
  fixtureMode = false,
  launchDaemon,
  connectIpc,
  terminateProcessVerified,
  verifyProcessExited,
  verifyRuntime,
  platform = process.platform,
  candidateReadyTimeoutMs = 30_000,
  rollbackExitTimeoutMs = 10_000,
  rollbackReadyTimeoutMs = 20_000,
  pollIntervalMs = 150,
}) {
  const journalPath = resolveHandoffJournalPath({ installDir, localAppData });
  let journal;
  try {
    journal = daemonModule.readHandoffJournalStrict(journalPath);
  } catch (error) {
    return { ok: false, status: "failed", reason: "corrupt_handoff_journal", error: error instanceof Error ? error.message : String(error) };
  }
  // A detached GUI may reopen while the verified previous daemon still owns this profile.
  // Never select a backup from a stale journal or use it to start an idle profile.
  if (journal?.phase === "rolled_back" && journal.installDir === path.resolve(installDir) &&
      journal.authorizedCandidatePath === candidateRuntime.runtimeDir && journal.candidateAnchorRootDigest === candidateRuntime.rootDigest &&
      path.dirname(journal.previousVersionPath) === path.resolve(localAppData, "NexBotClient", "runtime-backup")) {
    const rec = journal.profiles.find((p) => p.profileDir === profileDir && p.phase === "rolled_back");
    if (rec?.previousDaemonCreateTime && rec.previousDaemonPid) {
      const lock = await new daemonModule.ProfileLockManager(profileDir, { platform }).inspectRuntimeLock();
      if (lock.active && lock.owner?.pid === rec.previousDaemonPid && lock.owner.processCreateTime === rec.previousDaemonCreateTime &&
          verifyRuntimeDirectoryTrusted(journal.previousVersionPath, {
            expectedRootDigest: journal.previousAnchorRootDigest, expectedPlatform: platform, expectedArch: process.arch,
          }).ok) {
        return { ok: true, status: "none", rollbackRuntime: rollbackRuntime(journal, candidateRuntime) };
      }
    }
  }
  if (!journal || journal.phase !== "swapping") {
    return { ok: true, status: "none" };
  }
  const effectiveConnectIpc =
    connectIpc ??
    ((profileDir) =>
      defaultConnectProfileIpc({
        daemonModule,
        profileDir,
        // The Windows bridge identifies its parent only when both ends use the same helper path.
        runtime: journal.phase === "rolling_back" ? windowsDaemonPaths(journal.previousVersionPath) : candidateRuntime,
        fixtureMode,
        requireCodeSignature,
        platform,
      }));
  const effectiveLaunchDaemon =
    launchDaemon ??
    ((request) =>
      defaultLaunchHandoffDaemon({
        daemonModule,
        request,
        defaultProfileDir,
        spawnImpl,
        appVersion,
        guiExecutable,
        uninstallerExecutable,
        requireCodeSignature,
        fixtureMode,
        platform,
      }));

  // Resume `"swapping"` journal directly at Phase 4 & 5 (`completeSwappedUpdateHandoff`) so already-prepared
  // profiles actually launch candidates, enforce local readiness deadline, and run strict F03 rollback on failure!
  const result = await daemonModule.completeSwappedUpdateHandoff({
    journalPath,
    journal,
    installedVersion: appVersion ?? "",
    authorizedCandidatePath: candidateRuntime.runtimeDir,
    candidateManifestPath: candidateManifestPath ?? path.join(candidateRuntime.runtimeDir, RUNTIME_MANIFEST_FILENAME),
    candidateAnchorRootDigest: candidateAnchorRootDigest ?? candidateRuntime.rootDigest,
    connectIpc: effectiveConnectIpc,
    launchDaemon: effectiveLaunchDaemon,
    terminateProcessVerified,
    verifyProcessExited,
    verifyRuntime,
    platform,
    candidateReadyTimeoutMs,
    rollbackExitTimeoutMs,
    rollbackReadyTimeoutMs,
    pollIntervalMs,
    onCommitCleanupPrevious: (committed) => {
      if (
        committed.previousVersionPath &&
        committed.previousVersionPath !== candidateRuntime.runtimeDir &&
        committed.previousVersionPath.includes("runtime-backup")
      ) {
        try { rmSync(committed.previousVersionPath, { recursive: true, force: true }); } catch { /* ignore */ }
      }
      if (committed.previousManifestPath && committed.previousManifestPath.includes("runtime-backup")) {
        try { rmSync(committed.previousManifestPath, { force: true }); } catch { /* ignore */ }
      }
    },
  });
  // Only the just-verified rollback for this GUI profile can replace its expected IPC peer.
  if (result.status === "rolled_back" && result.journal.profiles.some((rec) =>
    rec.profileDir === profileDir && rec.phase === "rolled_back")) {
    result.rollbackRuntime = rollbackRuntime(result.journal, candidateRuntime);
  }
  return result;
}

function rollbackRuntime(journal, candidateRuntime) {
  return {
    ...windowsDaemonPaths(journal.previousVersionPath),
    rootDigest: journal.previousAnchorRootDigest,
    manifestSigned: candidateRuntime.manifestSigned,
  };
}
