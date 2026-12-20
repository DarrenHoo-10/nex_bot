// State machine for one terminal stream in the browser. Pure: the view owns the
// sockets, ids and xterm; it feeds events in and acts on `needsOpen`.
//
//   idle ──start──▶ (needsOpen) ──requested──▶ (req pending) ──opened──▶ (sid pending first output) ──frame──▶ observing | controlling
//   observing | controlling ──disconnected | overflow──▶ reconnecting (needsOpen) ──▶ opened
//   observing | controlling ──closed(exited, device_offline, ...)──▶ closed
import { CREDIT_CHUNK, type CliErrorCode } from "../../../shared/cli-agents";

export type TermMode = "observe" | "control";
export type TermPhase = "idle" | "observing" | "controlling" | "reconnecting" | "closed";
export const TERM_TIMEOUT_SECONDS = 10;

export interface TermState {
  phase: TermPhase;
  /** the mode the user wants; follows the server when it answers differently */
  want: TermMode;
  /** the view should send term.open as soon as the socket is up */
  needsOpen: boolean;
  /** A manual retry restarts the clock even if the previous attempt was still pending. */
  attempt: number;
  waitSeconds: number | null;
  /** id of the term.open waiting for its term.opened */
  req: string | null;
  sid: number | null;
  mode: TermMode | null;
  cols: number;
  rows: number;
  reason: string | null;
  error: CliErrorCode | null;
}

export type TermEvent =
  | { type: "start"; want?: TermMode }
  | { type: "requested"; req: string }
  | { type: "opened"; req: string; sid: number; cols: number; rows: number; observe: boolean }
  | { type: "frame"; sid: number }
  | { type: "tick"; attempt: number; seconds: number }
  | { type: "size"; sid: number; cols: number; rows: number }
  | { type: "closed"; sid: number; reason: string }
  | { type: "error"; code: CliErrorCode; req?: string }
  | { type: "disconnected" }
  | { type: "mode"; want: TermMode }
  | { type: "stop" };

export function initialTermState(want: TermMode = "control"): TermState {
  return { phase: "idle", want, needsOpen: false, attempt: 0, waitSeconds: null, req: null, sid: null, mode: null, cols: 0, rows: 0, reason: null, error: null };
}

/** Reasons after which Core wants the browser to open the stream again. */
const REOPEN_REASONS = new Set(["overflow"]);

function reconnecting(state: TermState): TermState {
  return { ...state, phase: "reconnecting", needsOpen: true, req: null, sid: null, mode: null, reason: null,
    waitSeconds: state.waitSeconds ?? 0, attempt: state.waitSeconds === null ? state.attempt + 1 : state.attempt };
}

export function termWaitStatus(state: TermState) {
  if (state.reason === "timeout") return "timeout";
  return state.waitSeconds !== null && state.waitSeconds >= 4 ? "slow" : null;
}

export function termReducer(state: TermState, event: TermEvent): TermState {
  switch (event.type) {
    case "start":
      return { ...initialTermState(event.want ?? state.want), needsOpen: true, attempt: state.attempt + 1, waitSeconds: 0 };
    case "stop":
      return initialTermState(state.want);
    case "requested":
      return { ...state, needsOpen: false, req: event.req, error: null };
    case "opened": {
      if (event.req !== state.req) return state;
      const mode: TermMode = event.observe ? "observe" : "control";
      return { ...state, want: mode, needsOpen: false, req: null, sid: event.sid, mode, cols: event.cols, rows: event.rows, reason: null, error: null };
    }
    case "frame":
      if (event.sid !== state.sid || state.waitSeconds === null) return state;
      return { ...state, waitSeconds: null, phase: state.mode === "observe" ? "observing" : "controlling" };
    case "tick":
      if (event.attempt !== state.attempt || state.waitSeconds === null) return state;
      if (event.seconds < TERM_TIMEOUT_SECONDS) return { ...state, waitSeconds: event.seconds };
      return { ...state, phase: "closed", needsOpen: false, waitSeconds: null, req: null, sid: null, mode: null, reason: "timeout" };
    case "size":
      return event.sid === state.sid ? { ...state, cols: event.cols, rows: event.rows } : state;
    case "closed": {
      if (event.sid !== state.sid) return state;
      if (REOPEN_REASONS.has(event.reason)) return reconnecting(state);
      return { ...state, phase: "closed", needsOpen: false, waitSeconds: null, req: null, sid: null, mode: null, reason: event.reason };
    }
    case "error": {
      if (event.req !== undefined) {
        if (event.req !== state.req) return state;
        return { ...state, phase: "closed", needsOpen: false, waitSeconds: null, req: null, error: event.code };
      }
      return { ...state, error: event.code };
    }
    case "disconnected": {
      // only a stream that was live or being opened has anything to recover
      const live = state.sid !== null || state.req !== null;
      if (!live && state.phase !== "reconnecting") return state;
      return reconnecting(state);
    }
    case "mode": {
      if (event.want === state.want && state.sid !== null) return state;
      return { ...initialTermState(event.want), needsOpen: true, attempt: state.attempt + 1, waitSeconds: 0 };
    }
  }
}

/** Whether a term.opened belongs to the request the view is waiting for. */
export function acceptsOpened(state: TermState, req: string): boolean {
  return state.req !== null && state.req === req;
}

export type TermStatus = "connecting" | "reconnecting" | "observing" | "controlling" | "closed";

export function termStatus(state: TermState, connected: boolean): TermStatus {
  if (state.phase === "closed") return "closed";
  if (state.phase === "reconnecting" || (!connected && state.phase !== "idle")) return "reconnecting";
  if (state.phase === "observing") return "observing";
  if (state.phase === "controlling") return "controlling";
  return connected ? "connecting" : "reconnecting";
}

export const TERM_STATUS_TEXT: Record<TermStatus, string> = {
  connecting: "正在连接",
  reconnecting: "正在重新连接",
  observing: "只看",
  controlling: "操作中",
  closed: "已结束",
};

const CLOSE_REASON_TEXT: Record<string, string> = {
  exited: "程序已退出",
  device_offline: "电脑离线",
  paused: "本机控制已暂停",
  disabled: "Agent 会话已关闭",
  closed: "已关闭",
};

export function closeReasonText(reason: string | null): string {
  return reason ? CLOSE_REASON_TEXT[reason] ?? "终端已断开" : "";
}

/** Counts bytes xterm has finished writing and hands them back to Core in
 * `chunk` sized credits, so the device only sends as fast as this tab draws. */
export function createCreditMeter(send: (bytes: number) => void, chunk: number = CREDIT_CHUNK) {
  let pending = 0;
  return {
    wrote(bytes: number): void {
      pending += bytes;
      if (pending >= chunk) {
        const grant = pending;
        pending = 0;
        send(grant);
      }
    },
    get pending() { return pending; },
  };
}

/** Fit the remote grid without enlarging it or shrinking text below 9px. */
export function fitScale(container: number, natural: number, fontSize: number): number {
  if (!(container > 0) || !(natural > 0) || !(fontSize > 0)) return 1;
  return Math.min(1, Math.max(9 / fontSize, container / natural));
}
