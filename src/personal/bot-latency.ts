/**
 * Client-side monotonic E2E latency tracker for Bot replies (Web / Windows / Android).
 *
 * Rules:
 * - Uses local monotonic `performance.now()` (never wall-clock `Date.now()`).
 * - Only measures submit -> actual foreground first visible assistant body character.
 * - Excludes placeholders, empty/whitespace heartbeats, thinking/tool-only items, error rows,
 *   history/reconnect replays, and tabs/views that went hidden or navigated away before first char.
 * - Never fabricates a sample when no real foreground first-visible event occurred.
 * - Reports at most once per `(botId, taskId)`.
 */

export type ClientLatencyPlatform = "web" | "windows" | "android" | "macos" | "ios";

export interface ClientLatencySample {
  botId: string;
  taskId: string;
  firstVisibleMs: number;
  platform: ClientLatencyPlatform;
}

export interface VisibleObservation {
  role?: string;
  kind?: string;
  isReplay?: boolean;
  isPlaceholder?: boolean;
  isThinking?: boolean;
  isToolOnly?: boolean;
  foreground: boolean;
}

interface PendingSubmit {
  clientId: string;
  botId: string;
  conversationKey: string;
  submittedAt: number;
  taskId?: string;
}

const MAX_LATENCY_MS = 600_000;
const MAX_REPORTED_HISTORY = 256;

const PLACEHOLDER_TEXTS = new Set([
  "...",
  "…",
  "……",
  "思考中",
  "思考中...",
  "思考中…",
  "正在思考",
  "正在思考...",
  "正在思考…",
  "正在处理",
  "正在处理...",
  "正在处理…",
  "Thinking...",
  "Thinking…",
]);

/** Returns true iff `text` contains a genuine visible assistant body character (not empty, whitespace, or placeholder). */
export function hasVisibleAssistantBody(text: unknown): boolean {
  if (typeof text !== "string") return false;
  const trimmed = text.trim();
  if (!trimmed) return false;
  if (PLACEHOLDER_TEXTS.has(trimmed)) return false;
  return true;
}

export function detectClientPlatform(desktopPlatform?: string): ClientLatencyPlatform {
  if (desktopPlatform === "android") return "android";
  if (desktopPlatform === "win32" || desktopPlatform === "windows") return "windows";
  if (desktopPlatform === "darwin" || desktopPlatform === "macos") return "macos";
  if (typeof navigator !== "undefined") {
    const ua = navigator.userAgent || "";
    if (/Android/i.test(ua)) return "android";
    if (/Electron/i.test(ua) && /Windows/i.test(ua)) return "windows";
  }
  return "web";
}

export class BotLatencyTracker {
  private readonly now: () => number;
  private readonly pendingByClient = new Map<string, PendingSubmit>();
  private readonly pendingByTask = new Map<string, PendingSubmit>();
  private readonly reportedTasks = new Set<string>();

  constructor(now: () => number = () => performance.now()) {
    this.now = now;
  }

  /** Starts a local monotonic timer on foreground submit. Background submits are intentionally skipped. */
  beginSubmit(clientId: string, botId: string, conversationKey: string, foreground: boolean): void {
    if (!clientId || !botId || !foreground) return;
    const entry: PendingSubmit = {
      clientId,
      botId,
      conversationKey,
      submittedAt: this.now(),
    };
    this.pendingByClient.set(clientId, entry);
  }

  /** Binds the server-assigned `taskId` returned by `POST /api/agents/input`. */
  bindTask(clientId: string, taskId: string | undefined): void {
    const entry = this.pendingByClient.get(clientId);
    if (!entry) return;
    if (!taskId || this.reportedTasks.has(taskId)) {
      this.pendingByClient.delete(clientId);
      return;
    }
    entry.taskId = taskId;
    this.pendingByTask.set(taskId, entry);
  }

  cancelSubmit(clientId: string): void {
    const entry = this.pendingByClient.get(clientId);
    if (!entry) return;
    this.pendingByClient.delete(clientId);
    if (entry.taskId) this.pendingByTask.delete(entry.taskId);
  }

  /** Invalidates pending measurements (e.g. tab hidden, backgrounded, or disconnected before first char). */
  invalidateAll(): void {
    this.pendingByClient.clear();
    this.pendingByTask.clear();
  }

  /** Invalidates pending measurements outside the currently viewed conversation key. */
  invalidateOutside(activeConversationKey: string): void {
    for (const [clientId, entry] of this.pendingByClient) {
      if (entry.conversationKey !== activeConversationKey) {
        this.pendingByClient.delete(clientId);
        if (entry.taskId) this.pendingByTask.delete(entry.taskId);
      }
    }
  }

  /** Explicitly disqualifies a task (e.g. replayed history/stream text). */
  invalidateTask(taskId: string): void {
    if (!taskId) return;
    const entry = this.pendingByTask.get(taskId);
    if (entry) {
      this.pendingByTask.delete(taskId);
      this.pendingByClient.delete(entry.clientId);
    }
  }

  /**
   * Observes an actually rendered assistant body candidate.
   * Returns a sample at most once per task when all foreground/body/non-replay criteria pass.
   */
  observeVisible(
    taskId: string | undefined,
    conversationKey: string,
    text: unknown,
    obs: VisibleObservation,
    platform: ClientLatencyPlatform,
  ): ClientLatencySample | undefined {
    if (!taskId) return undefined;
    const entry = this.pendingByTask.get(taskId);
    if (!entry) return undefined;
    if (obs.isReplay) {
      this.invalidateTask(taskId);
      return undefined;
    }
    if (!obs.foreground || entry.conversationKey !== conversationKey) {
      this.invalidateTask(taskId);
      return undefined;
    }
    if (obs.isPlaceholder || obs.isThinking || obs.isToolOnly) return undefined;
    if (obs.role && obs.role !== "assistant") return undefined;
    if (obs.kind === "error" || obs.kind === "system") {
      this.invalidateTask(taskId);
      return undefined;
    }
    if (!hasVisibleAssistantBody(text)) return undefined;

    this.pendingByTask.delete(taskId);
    this.pendingByClient.delete(entry.clientId);
    if (this.reportedTasks.has(taskId)) return undefined;

    const elapsed = Math.round(this.now() - entry.submittedAt);
    if (!Number.isFinite(elapsed) || elapsed < 0 || elapsed > MAX_LATENCY_MS) return undefined;

    this.reportedTasks.add(taskId);
    if (this.reportedTasks.size > MAX_REPORTED_HISTORY) {
      const oldest = this.reportedTasks.values().next().value;
      if (oldest) this.reportedTasks.delete(oldest);
    }
    return {
      botId: entry.botId,
      taskId,
      firstVisibleMs: elapsed,
      platform,
    };
  }

  pendingCount(): number {
    return this.pendingByClient.size;
  }
}
