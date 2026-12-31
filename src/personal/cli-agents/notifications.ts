// "等你处理" notifications. Permission is asked for only when the user turns
// the bell on; a notification is shown only while the page is hidden.
import type { CliRequestView, CliSessionKey, CliSessionState, CliSessionView } from "../../../shared/cli-agents";
import { sessionTitle } from "./session-model";
import { MESSAGE_CONFIRM_TITLE, MESSAGE_CONFIRM_TOOL } from "./requests";

const STORE_KEY = "nexbot.cliNotify";

export type AndroidNotificationCompletion = "always" | "long" | "off";

export interface AndroidNotificationRules {
  attention: boolean;
  completion: AndroidNotificationCompletion;
  replies: boolean;
  quiet: boolean;
  quietStart: number;
  quietEnd: number;
}

export interface AndroidNotificationState {
  enabled: boolean;
  permission: boolean;
  explicit?: boolean;
  rules?: AndroidNotificationRules;
}

interface AndroidNotifyBridge {
  platform?: string;
  setCliNotifyPreference?(enabled: boolean): Promise<unknown>;
  notificationState?(): Promise<AndroidNotificationState>;
  setNotificationRules?(rules: AndroidNotificationRules): Promise<AndroidNotificationState>;
}

export function anyAndroidRuleEnabled(rules: AndroidNotificationRules): boolean {
  return rules.attention || rules.completion !== "off" || rules.replies;
}

export function clampNotificationMinutes(minutes: number): number {
  if (!Number.isFinite(minutes)) return 0;
  return Math.min(1439, Math.max(0, Math.trunc(minutes)));
}

export function formatMinutesHHMM(minutes: number): string {
  const clamped = clampNotificationMinutes(minutes);
  const hh = String(Math.floor(clamped / 60)).padStart(2, "0");
  const mm = String(clamped % 60).padStart(2, "0");
  return `${hh}:${mm}`;
}

export function parseMinutesHHMM(value: string, fallback: number): number {
  const match = /^(\d{1,2}):(\d{2})$/.exec(value.trim());
  if (!match) return clampNotificationMinutes(fallback);
  const h = Number(match[1]);
  const m = Number(match[2]);
  if (h < 0 || h > 23 || m < 0 || m > 59) return clampNotificationMinutes(fallback);
  return h * 60 + m;
}

function androidBridge(): AndroidNotifyBridge | undefined {
  if (typeof window === "undefined") return undefined;
  const host = (window as unknown as { nex?: AndroidNotifyBridge }).nex;
  return host?.platform === "android" ? host : undefined;
}

export function isAndroidPlatform(): boolean {
  return androidBridge() !== undefined;
}

export function supportsUnifiedAndroidNotifications(state: AndroidNotificationState | undefined): boolean {
  return typeof state?.explicit === "boolean";
}

/** On Android, the OS notification permission gates delivery; respect an explicit "0" opt-out. */
export function isAndroidCliNotifyEnabled(): boolean {
  try { return localStorage.getItem(STORE_KEY) !== "0"; } catch { return true; }
}

/** Reconciles stored WebView preference with Android's per-account native preference.
 * - New APK (`typeof state.explicit === "boolean"`): native persistence wins once explicitly set;
 *   an untouched account migrates a legacy `localStorage` `"0"` opt-out once.
 * - Legacy APK (missing `explicit` or `notificationState` unsupported): preserves legacy sync by
 *   pushing `isAndroidCliNotifyEnabled()` whenever native is unset or disagrees. */
export async function reconcileAndroidNotifyPreference(): Promise<void> {
  const bridge = androidBridge();
  if (!bridge?.setCliNotifyPreference) return;
  const desired = isAndroidCliNotifyEnabled();
  if (!bridge.notificationState) {
    await bridge.setCliNotifyPreference(desired).catch(() => undefined);
    return;
  }
  let state: AndroidNotificationState | undefined;
  try {
    state = await bridge.notificationState();
  } catch {
    await bridge.setCliNotifyPreference(desired).catch(() => undefined);
    return;
  }
  if (!supportsUnifiedAndroidNotifications(state)) {
    if (!state || state.enabled !== desired) {
      await bridge.setCliNotifyPreference(desired).catch(() => undefined);
    }
    return;
  }
  if (state?.explicit) {
    try { localStorage.setItem(STORE_KEY, state.enabled ? "1" : "0"); } catch { /* storage unavailable */ }
    return;
  }
  let stored: string | null = null;
  try { stored = localStorage.getItem(STORE_KEY); } catch { /* storage unavailable */ }
  if (stored === "0") {
    await bridge.setCliNotifyPreference(false).catch(() => undefined);
  } else if (state && !state.enabled) {
    await bridge.setCliNotifyPreference(true).catch(() => undefined);
  }
}

export function syncAndroidCliNotifyPreference(): void {
  void reconcileAndroidNotifyPreference();
}

/** Updates the Android notification preference and writes `localStorage` only after native confirms. */
export async function setAndroidNotificationsEnabled(enabled: boolean): Promise<void> {
  const bridge = androidBridge();
  if (bridge?.setCliNotifyPreference) {
    await bridge.setCliNotifyPreference(enabled);
  }
  try { localStorage.setItem(STORE_KEY, enabled ? "1" : "0"); } catch { /* storage unavailable */ }
}

/** Updates full Android notification rules on the native side and mirrors enabled flag to `localStorage`. */
export async function setAndroidNotificationRules(rules: AndroidNotificationRules): Promise<AndroidNotificationState | undefined> {
  const bridge = androidBridge();
  const normalized: AndroidNotificationRules = {
    ...rules,
    quietStart: clampNotificationMinutes(rules.quietStart),
    quietEnd: clampNotificationMinutes(rules.quietEnd),
  };
  let latest: AndroidNotificationState | undefined;
  if (bridge?.setNotificationRules) {
    latest = await bridge.setNotificationRules(normalized);
  }
  const enabled = latest ? latest.enabled : anyAndroidRuleEnabled(normalized);
  try { localStorage.setItem(STORE_KEY, enabled ? "1" : "0"); } catch { /* storage unavailable */ }
  return latest;
}

export function notificationsSupported(): boolean {
  return typeof Notification !== "undefined";
}

/** The user turned the bell on and the browser still allows it. */
export function notificationsEnabled(): boolean {
  if (!notificationsSupported() || Notification.permission !== "granted") return false;
  try { return localStorage.getItem(STORE_KEY) === "1"; } catch { return false; }
}

/** Call from a click only: this is what asks the browser for permission. */
export async function enableNotifications(): Promise<boolean> {
  if (isAndroidPlatform()) {
    try {
      await setAndroidNotificationsEnabled(true);
      return true;
    } catch {
      return false;
    }
  }
  if (!notificationsSupported()) return false;
  let permission = Notification.permission;
  if (permission === "default") permission = await Notification.requestPermission();
  const granted = permission === "granted";
  try { localStorage.setItem(STORE_KEY, granted ? "1" : "0"); } catch { /* storage unavailable */ }
  return granted;
}

export function disableNotifications(): void {
  try { localStorage.setItem(STORE_KEY, "0"); } catch { /* storage unavailable */ }
  const bridge = androidBridge();
  if (bridge?.setCliNotifyPreference) {
    void bridge.setCliNotifyPreference(false).catch(() => undefined);
  }
}

export function sessionStates(sessions: readonly CliSessionView[]): Map<string, CliSessionState> {
  return new Map(sessions.map((session) => [session.key, session.state]));
}

/** Sessions that are waiting now and were not before. Nothing on the first
 * list (`previous` null): they were already waiting when the page opened. */
export function newlyWaiting(previous: ReadonlyMap<string, CliSessionState> | null, sessions: readonly CliSessionView[]): CliSessionView[] {
  if (!previous) return [];
  return sessions.filter((session) => session.online && !session.hidden && session.state === "waiting" && previous.get(session.key) !== "waiting");
}

/** Shows one notification when the page is not in front. Returns whether it did. */
export function notifyWaiting(session: CliSessionView, open: (key: CliSessionKey) => void): boolean {
  if (!notificationsEnabled() || !document.hidden) return false;
  const note = new Notification(sessionTitle(session), { body: "等你处理", tag: session.key });
  note.onclick = () => {
    window.focus();
    open(session.key);
    note.close();
  };
  return true;
}

/** Requests pending now that were not before; nothing on the first look. */
export function newRequests(previous: ReadonlySet<string> | null, pending: readonly CliRequestView[]): CliRequestView[] {
  if (!previous) return [];
  return pending.filter((request) => !previous.has(request.id));
}

const BODY_MAX = 80;

/** What the notification says: the tool and what it wants, or the first question. */
export function requestBody(request: CliRequestView): string {
  const tool = request.tool === MESSAGE_CONFIRM_TOOL ? MESSAGE_CONFIRM_TITLE : request.tool;
  const text = request.kind === "question" ? request.questions?.[0]?.question || request.summary : `${tool} ${request.summary}`.trim();
  const line = text.replace(/\s+/g, " ").trim();
  return line.length > BODY_MAX ? `${line.slice(0, BODY_MAX - 1)}…` : line || "等你处理";
}

/** One notification per new request while the page is hidden. The tag is the
 * session's, so it replaces that session's "等你处理" notification. */
export function notifyRequest(request: CliRequestView, session: CliSessionView | undefined, open: (key: CliSessionKey) => void): boolean {
  if (!notificationsEnabled() || !document.hidden) return false;
  const title = session ? sessionTitle(session) : "Agent 会话";
  const note = new Notification(title, { body: requestBody(request), tag: request.key });
  note.onclick = () => {
    window.focus();
    open(request.key);
    note.close();
  };
  return true;
}
