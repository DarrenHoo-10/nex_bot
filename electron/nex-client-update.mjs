import { createHash, randomUUID } from "node:crypto";
import { spawn } from "node:child_process";
import { createReadStream, createWriteStream, existsSync, mkdirSync, readdirSync, renameSync, rmSync, statSync } from "node:fs";
import os from "node:os";
import path from "node:path";

const setupPattern = /^NexBot-(\d+\.\d+\.\d+)-x64-Client-Setup\.exe$/;
const DEFAULT_CHECK_TIMEOUT_MS = 15_000;
const DEFAULT_INSTALL_FRESHNESS_TIMEOUT_MS = 4_000;
const DEFAULT_DOWNLOAD_HEADER_TIMEOUT_MS = 30_000;
const DEFAULT_DOWNLOAD_STALL_TIMEOUT_MS = 45_000;
const DEFAULT_DOWNLOAD_TOTAL_TIMEOUT_MS = 30 * 60_000;
const DEFAULT_INSTALLER_TIMEOUT_MS = 300_000;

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
    this.error = undefined;
    this.lastCheckedAt = 0;
    this.activeCheck = undefined;
    this.activeProbe = undefined;
    this.activeBackgroundOnly = false;
  }
  state() {
    return { status: this.status, current: this.version, version: this.offer?.version, progress: this.progress, error: this.error, notes: this.offer?.notes };
  }
  set(status, extra = {}) { Object.assign(this, { status, ...extra }); this.changed(this.state()); }
  hasReadyFile() { return Boolean(this.readyOffer && this.readyFile && existsSync(this.readyFile)); }
  clearReady() {
    this.readyOffer = undefined;
    this.readyFile = undefined;
    this.file = undefined;
  }
  /**
   * Deletes installers this client no longer needs: any setup at or below the
   * running version (already installed or older), leftover partial downloads
   * and unknown files. Only the newest installer above the running version is
   * kept, since it may still be offered. Call before the first check.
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
      try { rmSync(path.join(this.directory, entry.name), { force: true }); removed.push(entry.name); } catch { /* in use: next start */ }
    }
    return removed;
  }
  restoreReady(error) {
    if (!this.hasReadyFile()) return false;
    this.offer = this.readyOffer;
    this.file = this.readyFile;
    this.set("ready", { progress: 1, error });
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
        const targetFile = path.join(this.directory, offer.file);
        if (await this.matchesFile(targetFile, offer)) {
          this.readyOffer = offer;
          this.readyFile = targetFile;
          this.offer = offer;
          this.file = targetFile;
          this.cleanupStaleFiles(targetFile);
          if (!background || this.status !== "ready" || this.error) this.set("ready", { progress: 1, error: undefined });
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
          this.set("error", { error: message, progress: undefined });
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
      this.set("error", { error: "更新文件已丢失或损坏，请重新检查更新", progress: undefined });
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
  if (!Number.isSafeInteger(pid) || pid < 1) throw new Error("无效的进程 ID");
  const quote = (value) => `'${String(value).replace(/'/g, "''")}'`;
  const launchArgs = args.map((arg) => {
    const escaped = arg.replace(/(\\*)"/g, '$1$1\\"').replace(/\\+$/, "$&$&");
    return `"${escaped}"`;
  }).join(" ");
  const argumentList = launchArgs ? ` -ArgumentList ${quote(launchArgs)}` : "";
  const resolvedLog = logFile ?? path.join(path.dirname(downloaded), "updater.log");
  const shared = [
    `$logFile = ${quote(resolvedLog)}`,
    // Unique per handoff so a success line left by an earlier update never satisfies this watchdog.
    `$done = ${quote(`handoff ${randomUUID()}: client running`)}`,
    `$clientExe = ${quote(currentExe)}`,
    `function Write-UpdateLog([string]$msg) { try { Add-Content -LiteralPath $logFile -Value ("[" + (Get-Date -Format 'o') + "] " + $msg) -ErrorAction SilentlyContinue } catch {} }`,
    `function Test-Running([string]$file) { [bool](Get-Process -Name ([IO.Path]::GetFileNameWithoutExtension($file)) -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $file }) }`,
    `function Start-Client([string]$reason) {`,
    `  if (Test-Running $clientExe) { return }`,
    `  if (-not (Test-Path -LiteralPath $clientExe)) { Write-UpdateLog "client executable missing ($reason)"; return }`,
    `  try { Start-Process -FilePath $clientExe${argumentList} -WorkingDirectory $env:TEMP -ErrorAction Stop; Write-UpdateLog "client started ($reason)" }`,
    `  catch { Write-UpdateLog ("client start failed ($reason): " + $_.Exception.Message) }`,
    `}`,
  ];
  const script = [
    ...shared,
    `try { Set-Location -LiteralPath $env:TEMP -ErrorAction SilentlyContinue } catch {}`,
    `Write-UpdateLog ("handoff started pid=${pid} installer=" + ${quote(downloaded)})`,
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
    `  Write-UpdateLog ("installer failed: " + $_.Exception.Message)`,
    `} finally {`,
    `  for ($attempt = 1; $attempt -le 5 -and -not (Test-Running $clientExe); $attempt++) { Start-Client "relaunch $attempt"; Start-Sleep -Seconds 10 }`,
    `  if (Test-Running $clientExe) { Write-UpdateLog $done } else { Write-UpdateLog "client is not running after 5 relaunch attempts" }`,
    `}`,
  ];
  // Independent of the updater: once Setup has had time to finish, bring the client back if nothing else did.
  const watchdog = [
    ...shared,
    `$until = (Get-Date).AddSeconds(180)`,
    `while ((Get-Date) -lt $until) {`,
    `  if ((Test-Path -LiteralPath $logFile) -and (Select-String -LiteralPath $logFile -SimpleMatch -Pattern $done -Quiet)) { exit 0 }`,
    `  Start-Sleep -Seconds 3`,
    `}`,
    `$deadline = (Get-Date).AddMinutes(20)`,
    `while ((Test-Running ${quote(downloaded)}) -and (Get-Date) -lt $deadline) { Start-Sleep -Seconds 5 }`,
    `Start-Client "watchdog"`,
  ];
  const hidden = (lines) => `Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -WindowStyle Hidden -WorkingDirectory $env:TEMP -ArgumentList @('-NoProfile','-NonInteractive','-WindowStyle','Hidden','-EncodedCommand','${Buffer.from(lines.join("\n"), "utf16le").toString("base64")}') -ErrorAction Stop`;
  const launcher = `${hidden(script)}; ${hidden(watchdog)}`;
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
