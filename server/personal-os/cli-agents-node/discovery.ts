// Session discovery for the Agent bridge (plan 3.3, "merge and report"):
// runs the Claude and Codex scans on their timers, merges the results into one
// list, diffs it against what was last reported and emits `{upserts, removes}`
// at most every SESSIONS_COALESCE_MS.
import {
  MAX_SESSIONS,
  SCAN_HISTORY_MS,
  SCAN_LIVE_MS,
  SESSIONS_COALESCE_MS,
  cliRef,
  type CliSessionRef,
  type CliSessionWire,
} from "../../../shared/cli-agents.ts";
import {
  claudeConfigDirs,
  mergeClaude,
  scanHistory,
  scanLive,
  type ClaudeHistoryEntry,
  type LiveClaudeSession,
  type ScanLiveOptions,
} from "./claude.ts";
import { ClaudeDesktopSessions, claudeDesktopRoots, desktopAlwaysListed, EMPTY_DESKTOP_INDEX, type DesktopIndex } from "./claude-desktop.ts";
import { CodexScanner, codexHomes, type CodexScannerOptions } from "./codex.ts";
import type { CodexAppDb } from "./codex-app-db.ts";
import type { RepoRootLookup } from "./device-git.ts";
import type { HarnessSessionSource } from "./harness.ts";
import type { AppChat, LocalSession, SendRoute } from "./items.ts";
import { ZcodeScanner, type ZcodeScannerOptions } from "./zcode.ts";

export interface SessionsDiff {
  /** true for the first report and after resync(): `upserts` is every session and `removes` is empty */
  full: boolean;
  /** false when the scan producing this diff encountered errors (never authoritative for deletions, S1.06). */
  ok: boolean;
  upserts: CliSessionWire[];
  removes: CliSessionRef[];
}

export interface SessionDiscoveryOptions {
  /** defaults to ~/.claude plus CLAUDE_CONFIG_DIR; tests pass temp directories */
  claudeDirs?: string[];
  /** Additional Claude config directories merged with defaults without disabling Claude Desktop detection. */
  extraClaudeDirs?: string[];
  /** defaults to ~/.codex plus CODEX_HOME */
  codexHomes?: string[];
  /** Additional Codex homes merged with defaults. */
  extraCodexHomes?: string[];
  /** defaults to ~/.zcode/cli; tests pass temp directories */
  zcodeHomes?: string[];
  zcode?: ZcodeScannerOptions;
  agy?: { scan(): Promise<void>; rows(): LocalSession[] };
  /** Additional harnesses, including Pi RPC and ZCode, plus test sources. */
  extraSources?: readonly HarnessSessionSource[];
  /** Claude desktop app data folders (the sessions' archive and fork state). Defaults to the
   * platform's own folders when `claudeDirs` is not overridden, and to none otherwise. */
  claudeDesktopRoots?: string[];
  /** resolves each session's `repoRoot` with git; opt-in like the ZCode homes, so tests that
   * spell out their sources never spawn git */
  repoRoots?: RepoRootLookup;
  /** sessions that run in a nex_bot terminal: ref to herdr-core terminal address */
  nexbotTerminals?: () => ReadonlyMap<string, string>;
  terminalEffort?: (address: string) => string | undefined;
  /** NexBot is changing this session's model or effort, so Claude's own dialog is open with nothing for the user to do. */
  changingSettings?: (ref: string) => boolean;
  /** Active or paused collaboration lead refs prioritized inside `MAX_SESSIONS` without displacing other live rows. */
  activeLeadRefs?: () => ReadonlySet<CliSessionRef>;
  /** Preserve the pre-archive discovery priority of workers archived by the organizer. */
  workerArchiveHints?: () => ReadonlySet<CliSessionRef>;
  /** Maximum rows retained per snapshot (defaults to MAX_SESSIONS; tests may pass a smaller cap). */
  maxSessions?: number;
  /** Codex threads loaded in a shared app-server daemon, per CODEX_HOME: `threads` is the last known
   * set (undefined: no daemon), `refresh` asks the daemon again. Never starts one. */
  codexDaemon?: {
    threads(home: string): ReadonlySet<string> | undefined;
    refresh(home: string): Promise<void>;
  };
  codexDesktopQueue?: { refresh(): Promise<void>; supports(version: string): boolean };
  onChange?: (diff: SessionsDiff) => void;
  onError?: (error: unknown) => void;
  resolveAccountId?: (row: LocalSession) => string | undefined;
  isWorkerHome?: (row: LocalSession) => boolean;
  liveMs?: number;
  historyMs?: number;
  coalesceMs?: number;
  now?: () => number;
  claudeLive?: ScanLiveOptions;
  codex?: CodexScannerOptions;
}

type Row = LocalSession;

export class SessionDiscovery {
  private claudeDirs: string[];
  private scanners: CodexScanner[];
  private readonly zcodes: ZcodeScanner[];
  private readonly options: SessionDiscoveryOptions;
  private readonly desktop: ClaudeDesktopSessions | null;
  private readonly desktopRoots: readonly string[];
  /** the desktop app's sidebar index (sessions, earlier transcripts, deletions), from the last history scan */
  private desktopIndex: DesktopIndex = EMPTY_DESKTOP_INDEX;

  private readonly live = new Map<string, LiveClaudeSession[]>();
  private readonly history = new Map<string, ClaudeHistoryEntry[]>();
  private readonly codex = new Map<string, Row[]>();
  private readonly zcodeRows = new Map<string, Row[]>();
  private rows = new Map<string, Row>();
  /** wire JSON of the last reported rows, by ref */
  private reported = new Map<string, string>();

  private readonly baseClaudeDirs: string[];
  private readonly baseCodexHomes: string[];
  private liveTimer: NodeJS.Timeout | null = null;
  private historyTimer: NodeJS.Timeout | null = null;
  private emitTimer: NodeJS.Timeout | null = null;
  private lastEmitAt = Number.NEGATIVE_INFINITY;
  private emittedOnce = false;
  private forceFull = false;
  private stopped = true;
  private scanned = false;
  private liveBusy: Promise<void> | null = null;
  private historyBusy: Promise<void> | null = null;
  /** live session ids whose transcript was already looked for out of schedule */
  private readonly looked = new Set<string>();

  constructor(options: SessionDiscoveryOptions = {}) {
    this.options = options;
    this.baseClaudeDirs = [...(options.claudeDirs ?? claudeConfigDirs())];
    this.baseCodexHomes = [...(options.codexHomes ?? codexHomes())];
    this.claudeDirs = [...new Set([...this.baseClaudeDirs, ...(options.extraClaudeDirs ?? [])])];
    const allCodexHomes = [...new Set([...this.baseCodexHomes, ...(options.extraCodexHomes ?? [])])];
    const codexOpts: CodexScannerOptions = {
      ...options.codex,
      includeIds: () => this.includedIdsFor("codex"),
      onError: (error) => { options.codex?.onError?.(error); this.fail(error); },
    };
    this.scanners = allCodexHomes.map((home) => new CodexScanner(home, codexOpts));
    // opt-in, resolved by the bridge: tests that spell out their other sources
    // stay hermetic instead of picking up the developer's own ZCode database
    this.zcodes = (options.zcodeHomes ?? []).map((home) => new ZcodeScanner(home, options.zcode));
    const desktopRoots = options.claudeDesktopRoots ?? (options.claudeDirs ? [] : claudeDesktopRoots());
    this.desktopRoots = desktopRoots;
    this.desktop = desktopRoots.length > 0 ? new ClaudeDesktopSessions(desktopRoots) : null;
  }

  /** Claude Desktop roots configured for this discovery instance (empty in hermetic tests). */
  claudeDesktopRoots(): readonly string[] {
    return this.desktopRoots;
  }

  private includedIdsFor(engine: "claude" | "codex"): Set<string> {
    const out = new Set<string>();
    const prefix = `${engine}:`;
    for (const refs of [this.options.activeLeadRefs?.(), this.options.workerArchiveHints?.()]) {
      for (const ref of refs ?? []) {
        if (ref.startsWith(prefix)) out.add(ref.slice(prefix.length));
      }
    }
    return out;
  }

  /** Dynamically merge scanned Claude/Codex directories when accounts are added or removed. */
  setRoots(roots: { claudeDirs?: string[]; codexHomes?: string[] }): void {
    if (roots.claudeDirs) {
      const merged = [...new Set([...this.baseClaudeDirs, ...roots.claudeDirs])];
      const keep = new Set(merged);
      for (const dir of this.live.keys()) if (!keep.has(dir)) this.live.delete(dir);
      for (const dir of this.history.keys()) if (!keep.has(dir)) this.history.delete(dir);
      this.claudeDirs = merged;
    }
    if (roots.codexHomes) {
      const merged = [...new Set([...this.baseCodexHomes, ...roots.codexHomes])];
      const byHome = new Map(this.scanners.map((s) => [s.home, s]));
      const keep = new Set(merged);
      for (const home of this.codex.keys()) if (!keep.has(home)) this.codex.delete(home);
      const codexOpts: CodexScannerOptions = {
        ...this.options.codex,
        includeIds: () => this.includedIdsFor("codex"),
        onError: (error) => { this.options.codex?.onError?.(error); this.fail(error); },
      };
      this.scanners = merged.map((home) => byHome.get(home) ?? new CodexScanner(home, codexOpts));
    }
  }

  /** Drops Codex App DB's short scan cache for `home` so the next scan reflects archive/restore/delete immediately. */
  invalidateCodex(home: string): void {
    for (const scanner of this.scanners) {
      if (scanner.home === home) scanner.appDb.invalidate();
    }
  }

  /** Runs one full round, reports it, then keeps scanning on the timers. */
  async start(): Promise<void> {
    if (!this.stopped) return;
    this.stopped = false;
    try {
      await this.refresh({ flush: true });
    } catch (error) {
      this.stopped = true;
      throw error;
    }
    if (this.stopped) return;
    this.liveTimer = setInterval(() => void this.scanLiveRound(), this.options.liveMs ?? SCAN_LIVE_MS);
    this.historyTimer = setInterval(() => void this.scanHistoryRound(), this.options.historyMs ?? SCAN_HISTORY_MS);
    this.liveTimer.unref();
    this.historyTimer.unref();
  }

  stop(): void {
    this.stopped = true;
    if (this.liveTimer) clearInterval(this.liveTimer);
    if (this.historyTimer) clearInterval(this.historyTimer);
    if (this.emitTimer) clearTimeout(this.emitTimer);
    this.liveTimer = this.historyTimer = this.emitTimer = null;
  }

  /** Every session as the wire rows Core receives, newest activity first. */
  snapshot(): CliSessionWire[] {
    return [...this.rows.values()].map((r) => toWire(r, this.options.resolveAccountId));
  }

  /** One session as the wire row, or null when it is not in the list. */
  get(ref: string): CliSessionWire | null {
    const row = this.rows.get(ref);
    return row ? toWire(row, this.options.resolveAccountId) : null;
  }

  /** Device-only session rows (includes local process metadata that never goes to Core). */
  localRows(): LocalSession[] {
    return [...this.rows.values()];
  }

  /** One device-only session row, or null when absent from the list. */
  localRow(ref: string): LocalSession | null {
    return this.rows.get(ref) ?? null;
  }

  /** Recomputes the list from the scans already done (the nex_bot terminal map
   * changed) and reports the difference, at once with `flush`. */
  reapply(options: { flush?: boolean } = {}): void {
    // before the first scan finished there is nothing to report: an empty full list would wipe Core's copy
    if (this.stopped || !this.scanned) return;
    this.recompute();
    this.schedule(options.flush === true);
  }

  /** Claude's own status of a session as last read, before anything NexBot adds to it. */
  claudeLive(nativeId: string): LiveClaudeSession | undefined {
    for (const sessions of this.live.values()) {
      const found = sessions.find((session) => session.sessionId === nativeId);
      if (found) return found;
    }
    return undefined;
  }

  /** Reads that status again. A scan already under way may still store the previous one, so it goes first. */
  async readClaudeLive(nativeId: string): Promise<LiveClaudeSession | undefined> {
    await this.liveBusy;
    const dir = this.claudeDirs.find((d) => this.live.get(d)?.some((session) => session.sessionId === nativeId));
    if (dir === undefined) return undefined;
    const sessions = await scanLive(dir, this.options.claudeLive);
    const found = sessions.find((session) => session.sessionId === nativeId);
    // Missing can also mean the file was read while Claude was writing it: leave that to the regular scan.
    if (found) this.live.set(dir, sessions);
    return found;
  }

  /** The session file on this computer, or null when there is none. */
  transcriptFor(ref: string): string | null {
    const row = this.rows.get(ref);
    return row && row.transcript ? row.transcript : null;
  }

  /** How a message reaches a session outside nex_bot's terminals (device only), or null. */
  routeFor(ref: string): SendRoute | null {
    return this.rows.get(ref)?.route ?? null;
  }

  /** The App-database chat behind a row that has no session file, or null. */
  appChatFor(ref: string): { chat: AppChat; db: CodexAppDb } | null {
    const chat = this.rows.get(ref)?.appChat;
    if (!chat) return null;
    const scanner = this.scanners.find((candidate) => candidate.home === chat.home);
    return scanner ? { chat, db: scanner.appDb } : null;
  }

  /** The ZCode database behind a row with no session file, polled like an App chat. */
  zcodeChatFor(ref: string): { chat: { threadId: string }; db: ZcodeScanner["db"] } | null {
    const row = this.rows.get(ref);
    if (!row || row.engine !== "zcode") return null;
    const scanner = this.zcodes.find((candidate) => candidate.home === row.configDir);
    return scanner ? { chat: { threadId: row.nativeId }, db: scanner.db } : null;
  }

  /** Pluggable sources (AGY + any extra registered harness sources). */
  private pluggableSources(): Array<{ scan(): Promise<void>; rows(): LocalSession[]; close?(): void }> {
    return [...(this.options.agy ? [this.options.agy] : []), ...(this.options.extraSources ?? [])];
  }

  /** Stops the ZCode database handles and any pluggable sources that need cleanup. */
  closeZcode(): void {
    for (const scanner of this.zcodes) scanner.close();
    for (const source of this.options.extraSources ?? []) source.close?.();
  }

  /** The next report is a full one (after the link to Core was re-established). */
  resync(): void {
    this.forceFull = true;
    // Never emit an empty/incomplete snapshot before the initial scan completes or when the last scan had errors (S1.06).
    if (!this.scanned || !this.lastRefreshOk) return;
    this.schedule(true);
  }

  private totalScanErrors = 0;
  private liveRoundHadError = false;
  private historyRoundHadError = false;
  private lastRefreshHadError = false;
  private lastMergedCount = 0;

  get lastRefreshOk(): boolean {
    return !this.lastRefreshHadError && !this.liveRoundHadError && !this.historyRoundHadError;
  }

  /** Runs the live and history scans now and returns whether this refresh
   * completed without scan errors and whether the session list was truncated. */
  async refreshWithStatus(options: { flush?: boolean } = {}): Promise<{ ok: boolean; truncated: boolean }> {
    const errorsBefore = this.totalScanErrors;
    // live first: the history scan must also find the transcripts of the live sessions
    await this.scanLiveRound(false);
    const liveErr = this.liveRoundHadError;
    await this.scanHistoryRound(false);
    const historyErr = this.historyRoundHadError;
    await this.warmRoots();
    this.recompute();
    const hadError = this.totalScanErrors !== errorsBefore || liveErr || historyErr;
    this.lastRefreshHadError = hadError;
    this.scanned = true;
    this.schedule(options.flush === true);
    const maxSessions = this.options.maxSessions ?? MAX_SESSIONS;
    return { ok: !hadError, truncated: this.lastMergedCount > maxSessions || this.rows.size >= maxSessions };
  }

  /** Runs the live and history scans now. With `flush` the diff is reported
   * immediately instead of on the coalescing timer. */
  async refresh(options: { flush?: boolean } = {}): Promise<void> {
    await this.refreshWithStatus(options);
  }

  // -------------------------------------------------------------------------

  private now(): number {
    return (this.options.now ?? Date.now)();
  }

  private fail(error: unknown): void {
    this.totalScanErrors += 1;
    try {
      this.options.onError?.(error);
    } catch {
      // a failing error handler must not stop scanning
    }
  }

  private scanLiveRound(report = true): Promise<void> {
    if (this.liveBusy) return this.liveBusy;
    const errorsBefore = this.totalScanErrors;
    const run = (async () => {
      await Promise.all([
        this.options.codexDesktopQueue?.refresh().catch((error) => this.fail(error)),
        ...this.pluggableSources().map((source) => source.scan().catch((error) => this.fail(error))),
        ...this.claudeDirs.map(async (dir) => {
          try {
            this.live.set(dir, await scanLive(dir, this.options.claudeLive));
          } catch (error) {
            this.fail(error);
          }
        }),
        ...this.scanners.map(async (scanner) => {
          try {
            // which threads the shared daemon has loaded; a failing daemon only means "none"
            await this.options.codexDaemon?.refresh(scanner.home).catch((error) => this.fail(error));
            this.codex.set(scanner.home, await scanner.scan({ now: this.now() }));
          } catch (error) {
            this.fail(error);
          }
        }),
        ...this.zcodes.map(async (scanner) => {
          try {
            this.zcodeRows.set(scanner.home, await scanner.scan());
          } catch (error) {
            this.fail(error);
          }
        }),
      ]);
      this.liveRoundHadError = this.totalScanErrors !== errorsBefore;
      if (report && !this.stopped && this.unresolvedLive()) await this.scanHistoryRound(false);
      if (report && !this.stopped) {
        await this.warmRoots();
        if (this.stopped) return;
        this.recompute();
        this.schedule(false);
      }
    })().finally(() => {
      this.liveBusy = null;
    });
    this.liveBusy = run;
    return run;
  }

  /** A live session whose transcript the last history scan did not include. */
  private unresolvedLive(): boolean {
    let found = false;
    const stillLive = new Set<string>();
    for (const [dir, lives] of this.live) {
      const known = new Set((this.history.get(dir) ?? []).map((e) => e.sessionId));
      for (const l of lives) {
        const key = `${dir}\0${l.sessionId}`;
        stillLive.add(key);
        if (known.has(l.sessionId)) this.looked.delete(key);
        else if (!this.looked.has(key)) {
          this.looked.add(key);
          found = true;
        }
      }
    }
    for (const key of this.looked) if (!stillLive.has(key)) this.looked.delete(key);
    return found;
  }

  private scanHistoryRound(report = true): Promise<void> {
    if (this.historyBusy) return this.historyBusy;
    const errorsBefore = this.totalScanErrors;
    const run = (async () => {
      // the sidebar index first: every session it lists is read whatever its age
      try {
        if (this.desktop) this.desktopIndex = await this.desktop.scan();
      } catch (error) {
        this.fail(error);
      }
      const sidebar = desktopAlwaysListed(this.desktopIndex);
      const included = [...this.includedIdsFor("claude")];
      await Promise.all(
        this.claudeDirs.map(async (dir) => {
          try {
            const include = [...(this.live.get(dir) ?? []).map((l) => l.sessionId), ...sidebar, ...included];
            this.history.set(dir, await scanHistory(dir, { now: this.now(), include, onError: (error) => this.fail(error) }));
          } catch (error) {
            this.fail(error);
          }
        }),
      );
      this.historyRoundHadError = this.totalScanErrors !== errorsBefore;
      if (report && !this.stopped) {
        await this.warmRoots();
        if (this.stopped) return;
        this.recompute();
        this.schedule(false);
      }
    })().finally(() => {
      this.historyBusy = null;
    });
    this.historyBusy = run;
    return run;
  }

  /** Asks git for the repository root of every directory the scans found, before the list is built. */
  private async warmRoots(): Promise<void> {
    const roots = this.options.repoRoots;
    if (!roots) return;
    const cwds = new Set<string>();
    for (const lives of this.live.values()) for (const l of lives) cwds.add(l.cwd);
    for (const entries of this.history.values()) for (const e of entries) if (e.cwd) cwds.add(e.cwd);
    for (const rows of this.codex.values()) for (const r of rows) cwds.add(r.cwd);
    for (const rows of this.zcodeRows.values()) for (const r of rows) cwds.add(r.cwd);
    for (const source of this.pluggableSources()) for (const row of source.rows()) cwds.add(row.cwd);
    try {
      await roots.warm(cwds);
    } catch (error) {
      this.fail(error);
    }
  }

  private recompute(): void {
    const merged = new Map<string, Row>();
    const add = (row: Row): void => {
      let ref: string;
      try {
        ref = cliRef(row.engine, row.nativeId);
      } catch {
        return;
      }
      const existing = merged.get(ref);
      if (!existing || row.lastActivityAt > existing.lastActivityAt) {
        merged.set(ref, this.options.isWorkerHome?.(row) ? { ...row, workerSpace: true } : row);
      }
    };
    for (const dir of this.claudeDirs) {
      for (const row of mergeClaude(dir, this.live.get(dir) ?? [], this.history.get(dir) ?? [], { desktop: this.desktopIndex, now: this.now() })) add(row);
    }
    for (const rows of this.codex.values()) for (const row of rows) add(row);
    for (const rows of this.zcodeRows.values()) for (const row of rows) add(row);
    for (const source of this.pluggableSources()) for (const row of source.rows()) add(row);

    // the project each session belongs to (rows are copied: the scanners keep the originals in their caches)
    const roots = this.options.repoRoots;
    if (roots) {
      for (const [ref, row] of merged) {
        const repoRoot = roots.peek(row.cwd);
        if (repoRoot) merged.set(ref, { ...row, repoRoot });
      }
    }

    let terminals: ReadonlyMap<string, string> | undefined;
    try {
      terminals = this.options.nexbotTerminals?.();
    } catch (error) {
      this.fail(error);
    }
    // Codex threads loaded in the shared app-server daemon can be written to through it
    const daemon = this.options.codexDaemon;
    if (daemon) {
      for (const [ref, row] of merged) {
        if (row.engine !== "codex") continue;
        let loaded: ReadonlySet<string> | undefined;
        try {
          loaded = daemon.threads(row.configDir);
        } catch (error) {
          this.fail(error);
        }
        if (!loaded?.has(row.nativeId)) continue;
        const next: Row = { ...row, sendVia: "daemon", route: { via: "daemon", home: row.configDir, threadId: row.nativeId } };
        if (next.state === "stopped") next.state = "idle";
        delete next.writerUnknown;
        merged.set(ref, next);
      }
    }
    const desktopQueue = this.options.codexDesktopQueue;
    if (desktopQueue) {
      for (const [ref, row] of merged) {
        if (row.engine !== "codex" || row.sendVia || row.liveIn !== "desktop" || row.state === "stopped") continue;
        if (!row.transcript || !row.cliVersion || !desktopQueue.supports(row.cliVersion)) continue;
        merged.set(ref, { ...row, sendVia: "inbox", route: { via: "codexQueue", home: row.configDir, threadId: row.nativeId, version: row.cliVersion } });
      }
    }
    if (terminals) {
      for (const [ref, row] of merged) {
        const address = terminals.get(ref);
        if (!address) continue;
        const next: Row = { ...row, liveIn: "nexbot", terminal: address, sendVia: "terminal", effort: this.options.terminalEffort?.(address) };
        if (next.route?.via !== "inbox") delete next.route;
        // a session in a live nex_bot terminal is not stopped, whatever its files say
        if (next.state === "stopped") next.state = "idle";
        if (this.options.changingSettings?.(ref)) {
          next.state = "running";
          delete next.waitingFor;
        }
        delete next.writerUnknown;
        merged.set(ref, next);
      }
    }

    const maxSessions = this.options.maxSessions ?? MAX_SESSIONS;
    this.lastMergedCount = merged.size;
    const activeLeads = this.options.activeLeadRefs?.() ?? new Set<CliSessionRef>();
    // newest first; live non-archived sessions are never displaced, then active collaboration leads, then non-archived stopped, then archived
    const sorted = [...merged.entries()].sort((a, b) => b[1].lastActivityAt - a[1].lastActivityAt);
    const allLive = sorted.filter(([, row]) => !row.archived && row.state !== "stopped");
    const live = allLive.length <= maxSessions
      ? allLive
      : [
          ...allLive.filter(([ref]) => activeLeads.has(ref as CliSessionRef)),
          ...allLive.filter(([ref]) => !activeLeads.has(ref as CliSessionRef)),
        ].slice(0, maxSessions);
    const liveRefs = new Set(live.map(([ref]) => ref));
    const afterLiveBudget = Math.max(0, maxSessions - live.length);
    const pinnedLeads = sorted
      .filter(([ref]) => !liveRefs.has(ref) && activeLeads.has(ref as CliSessionRef))
      .slice(0, afterLiveBudget);
    const pinnedRefs = new Set(pinnedLeads.map(([ref]) => ref));
    // Moving a worker to the archive must not itself evict it from the
    // snapshot and remove the restore action. Keep its old recency rank.
    const hints = this.options.workerArchiveHints?.();
    const stopped = sorted
      .filter(([ref, row]) => row.state === "stopped" && !pinnedRefs.has(ref) &&
        (!row.archived || hints?.has(ref as CliSessionRef)))
      .slice(0, Math.max(0, afterLiveBudget - pinnedLeads.length));
    for (const [ref] of stopped) pinnedRefs.add(ref);
    const archived = sorted
      .filter(([ref, row]) => row.archived === true && !pinnedRefs.has(ref))
      .slice(0, Math.max(0, afterLiveBudget - pinnedLeads.length - stopped.length));
    const kept = new Map([...live, ...pinnedLeads, ...stopped, ...archived].sort((a, b) => b[1].lastActivityAt - a[1].lastActivityAt));
    // a fork parent is only reported when it is in the list the report carries, so the
    // reference always resolves (the cap, an archive or a window edge may have dropped it)
    for (const [ref, row] of kept) {
      const forkOk = row.forkOf === undefined || (row.forkOf !== row.nativeId && kept.has(`${row.engine}:${row.forkOf}`));
      const sideOk = row.sideOf === undefined || (row.sideOf !== row.nativeId && kept.has(`${row.engine}:${row.sideOf}`));
      if (forkOk && sideOk) continue;
      const next: Row = { ...row };
      if (!forkOk) delete next.forkOf;
      if (!sideOk) delete next.sideOf;
      kept.set(ref, next);
    }
    this.rows = kept;
  }

  /** Emits now, or arranges one emission so that reports are at least
   * coalesceMs apart; changes in between are folded into that one report. */
  private schedule(immediate: boolean): void {
    if (this.stopped && !immediate) return;
    if (this.emitTimer) {
      if (!immediate) return;
      clearTimeout(this.emitTimer);
      this.emitTimer = null;
    }
    const wait = immediate ? 0 : Math.max(0, this.lastEmitAt + (this.options.coalesceMs ?? SESSIONS_COALESCE_MS) - Date.now());
    if (wait === 0) {
      this.emit();
      return;
    }
    this.emitTimer = setTimeout(() => {
      this.emitTimer = null;
      this.emit();
    }, wait);
    this.emitTimer.unref();
  }

  private emit(): void {
    const full = !this.emittedOnce || this.forceFull;
    const ok = this.lastRefreshOk;
    const current = new Map<string, string>();
    const upserts: CliSessionWire[] = [];
    for (const [ref, row] of this.rows) {
      const wire = toWire(row, this.options.resolveAccountId);
      // A newer live timestamp can hide an entire sub-second Claude turn. Include
      // transcript growth in local change detection without putting it on the wire.
      const history = row.engine === "claude" && row.terminal && row.state === "idle"
        ? this.history.get(row.configDir)?.find(entry => entry.sessionId === row.nativeId) : undefined;
      const json = JSON.stringify(wire) + (history?.size ?? "");
      current.set(ref, json);
      if (full || this.reported.get(ref) !== json) upserts.push(wire);
    }
    const removes: CliSessionRef[] = [];
    if (!full && ok) for (const ref of this.reported.keys()) if (!current.has(ref)) removes.push(ref as CliSessionRef);
    if (!full && upserts.length === 0 && removes.length === 0) return;
    if (ok) {
      this.reported = current;
      this.emittedOnce = true;
      this.forceFull = false;
    } else {
      // Incomplete scan: keep previously reported entries and keep `forceFull` armed so the next
      // clean scan emits an authoritative full snapshot instead of silently deleting absent rows (S1.06).
      for (const [ref, json] of current) this.reported.set(ref, json);
      if (full) this.forceFull = true;
    }
    this.lastEmitAt = Date.now();
    try {
      this.options.onChange?.({ full, ok, upserts, removes });
    } catch (error) {
      this.fail(error);
    }
  }
}

/** The wire row: fixed key order, no transcript path, no undefined keys. */
function toWire(row: Row, resolveAccountId?: (row: Row) => string | undefined): CliSessionWire {
  const wire: CliSessionWire = {
    engine: row.engine,
    nativeId: row.nativeId,
    configDir: row.configDir,
    cwd: row.cwd,
    title: row.title,
    ...(row.titleSource ? { titleSource: row.titleSource } : {}),
    state: row.state,
    ...(row.createdAt !== undefined && row.createdAt > 0 ? { createdAt: Math.round(row.createdAt) } : {}),
    lastActivityAt: row.lastActivityAt,
  };
  if (row.gitBranch !== undefined) wire.gitBranch = row.gitBranch;
  if (row.waitingFor !== undefined) wire.waitingFor = row.waitingFor;
  if (row.liveIn !== undefined) wire.liveIn = row.liveIn;
  if (row.terminal !== undefined) wire.terminal = row.terminal;
  if (row.sendVia !== undefined) wire.sendVia = row.sendVia;
  if (row.repoRoot !== undefined) wire.repoRoot = row.repoRoot;
  if (row.forkOf !== undefined) wire.forkOf = row.forkOf;
  if (row.sideOf !== undefined) wire.sideOf = row.sideOf;
  if (row.model !== undefined) wire.model = row.model;
  if (row.effort !== undefined) wire.effort = row.effort;
  if (row.cliVersion !== undefined) wire.cliVersion = row.cliVersion;
  if (row.context !== undefined) wire.context = { ...row.context };
  if (row.archived === true) wire.archived = true;
  if (row.workerSpace) wire.workerSpace = true;
  if (row.writerUnknown !== undefined) wire.writerUnknown = row.writerUnknown;
  const accountId = resolveAccountId?.(row);
  if (accountId) wire.accountId = accountId;
  return wire;
}
