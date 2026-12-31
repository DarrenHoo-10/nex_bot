// The request cards' state: pushes from the stream, the pending list of the
// first HTTP read, and what this page answered.
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { CliAnswerDecision, CliRequestView, CliSessionKey } from "../../../shared/cli-agents";
import { dismissRequests, dropOpen, EMPTY_STORE, inferRequestGone, markAnswered, mergePending, nextExpiry, reconcilePending, reopenRequest, resolveRequest, setPending, type RequestStore } from "./requests";
import { answerRequest, CliApiError, cliErrorText, fetchSnapshot } from "./api";
import type { CliStream } from "./stream";
import { WAITING_CLI_SYNC_EVENT } from "./use-waiting-queue";
import { GUIDANCE_UNCERTAIN_TEXT } from "./waiting-queue";

/** Fired when a background approval answer fails outside the active session pane (e.g. WaitingSheet). */
export const CLI_ANSWER_ERROR_EVENT = "nex-cli-answer-error";

export interface CliAnswerErrorDetail {
  key: CliSessionKey;
  id: string;
  createdAt?: number;
  message: string;
  reopen?: boolean;
}

const ANSWER_RETRY_DELAYS_MS = [600, 1500] as const;

export type ReliableAnswerOutcome =
  | { kind: "ok"; outcome?: string }
  | { kind: "gone" }
  | { kind: "uncertain"; message: string }
  | { kind: "failed"; message: string };

function isTransientAnswerError(error: unknown): boolean {
  if (error instanceof CliApiError) {
    if (
      error.code === "not_found"
      || error.code === "invalid"
      || error.code === "conflict"
      || error.code === "unknown"
      || error.code === "device_offline"
    ) {
      return false;
    }
    if (error.code === "busy") return true;
    if (error.status === undefined || error.status === 0) return true;
    return error.status === 408 || error.status === 429 || error.status === 500
      || error.status === 502 || error.status === 503 || error.status === 504;
  }
  if (error && typeof error === "object" && "status" in error) {
    const status = (error as { status?: unknown }).status;
    if (typeof status === "number") {
      if (status >= 400 && status < 500 && status !== 408 && status !== 429) return false;
      return status === 0 || status === 408 || status === 429 || status >= 500;
    }
  }
  return true;
}

function answerFailureMessage(cause: unknown): string {
  const detail = cliErrorText(cause, "操作失败，请重试");
  return detail.startsWith("审批") ? detail : `审批失败：${detail}`;
}

function uncertainAnswerMessage(decision: CliAnswerDecision): string {
  return decision === "discuss" || decision === "skip"
    ? GUIDANCE_UNCERTAIN_TEXT
    : "审批结果未确认，请检查会话状态";
}

function waitMs(ms: number): Promise<void> {
  return new Promise((resolve) => {
    window.setTimeout(resolve, ms);
  });
}

async function isStillPendingOnCore(key: CliSessionKey, id: string, createdAt?: number): Promise<boolean | null> {
  try {
    const snapshot = await fetchSnapshot();
    const list = snapshot?.requests;
    if (!Array.isArray(list)) return null;
    return list.some((req) => req.key === key && req.id === id && (createdAt === undefined || req.createdAt === createdAt));
  } catch {
    return null;
  }
}

/**
 * Submits a CLI request answer asynchronously with bounded transient retries and
 * authoritative reconciliation so every click settles to a definite success or failure.
 */
export async function submitCliAnswerReliably(
  key: CliSessionKey,
  id: string,
  decision: CliAnswerDecision,
  answers?: Record<string, string>,
  always?: boolean,
  options?: {
    createdAt?: number;
    isAlreadySettled?: () => boolean;
    retryDelaysMs?: readonly number[];
  },
): Promise<ReliableAnswerOutcome> {
  const delays = options?.retryDelaysMs ?? ANSWER_RETRY_DELAYS_MS;
  let lastError: unknown;
  let hadTransient = false;

  for (let attempt = 0; attempt <= delays.length; attempt++) {
    if (options?.isAlreadySettled?.()) return { kind: "ok", outcome: "answered" };
    try {
      const { outcome } = await answerRequest(id, decision, answers, always);
      if (outcome === "unknown") {
        return { kind: "uncertain", message: uncertainAnswerMessage(decision) };
      }
      return { kind: "ok", outcome };
    } catch (error) {
      lastError = error;
      if (options?.isAlreadySettled?.()) return { kind: "ok", outcome: "answered" };
      if (error instanceof CliApiError && error.code === "not_found") {
        if (attempt === 0 && !hadTransient) return { kind: "gone" };
        const stillPending = await isStillPendingOnCore(key, id, options?.createdAt);
        if (stillPending === false) return { kind: "ok", outcome: "answered" };
        return { kind: "gone" };
      }
      if (error instanceof CliApiError && error.code === "unknown") {
        return { kind: "uncertain", message: uncertainAnswerMessage(decision) };
      }
      if (!isTransientAnswerError(error)) {
        return { kind: "failed", message: answerFailureMessage(error) };
      }
      hadTransient = true;
      const delay = delays[attempt];
      if (delay !== undefined) {
        await waitMs(delay);
        if (options?.isAlreadySettled?.()) return { kind: "ok", outcome: "answered" };
      }
    }
  }

  if (options?.isAlreadySettled?.()) return { kind: "ok", outcome: "answered" };
  const stillPending = await isStillPendingOnCore(key, id, options?.createdAt);
  if (stillPending === false) return { kind: "ok", outcome: "answered" };
  return { kind: "failed", message: answerFailureMessage(lastError) };
}

export function useCliRequests(stream: CliStream) {
  const [store, setStore] = useState<RequestStore>(EMPTY_STORE);
  const [errors, setErrors] = useState<ReadonlyMap<CliSessionKey, string>>(() => new Map());
  const [tick, setTick] = useState(0);

  const setSessionError = useCallback((key: CliSessionKey, message: string) => {
    setErrors((current) => {
      if (current.get(key) === message) return current;
      const next = new Map(current);
      next.set(key, message);
      return next;
    });
  }, []);

  const clearError = useCallback((key: CliSessionKey) => {
    setErrors((current) => {
      if (!current.has(key)) return current;
      const next = new Map(current);
      next.delete(key);
      return next;
    });
  }, []);

  useEffect(() => stream.on((event) => {
    if (event.type !== "message") return;
    const message = event.message;
    if (message.type === "list") {
      // Avoid clearing visible pending cards on a suspiciously empty reconnect snapshot;
      // confirmed HTTP reconciliation or an explicit list.delta remove still clears them.
      if (message.devices.length > 0 || message.sessions.length > 0) setStore(dropOpen);
    }
    else if (message.type === "requests") setStore((current) => setPending(current, message.key, message.requests));
    else if (message.type === "request.resolved") setStore((current) => resolveRequest(current, message.key, message.id, message.by));
  }), [stream]);

  // The shared sheet may settle or optimistically close a card before this session's
  // stream. Retire just that issuance so returning to the pane cannot resubmit it.
  useEffect(() => {
    const sync = (event: Event) => {
      const detail = (event as CustomEvent<Pick<CliRequestView, "key" | "id" | "createdAt"> & {
        inferredGone?: boolean;
        optimistic?: boolean;
        decision?: CliAnswerDecision;
        always?: boolean;
      }>).detail;
      if (!detail?.id) return;
      setStore(current => {
        const issue = current.get(detail.key)?.find(row => row.view.id === detail.id && row.view.createdAt === detail.createdAt);
        if (!issue) return current;
        if (detail.inferredGone) return inferRequestGone(current, detail.key, detail.id);
        if (detail.optimistic && detail.decision) {
          return markAnswered(current, detail.key, detail.id, detail.decision, detail.always, undefined, true);
        }
        // The async tool can reconcile an unknown answer by reissuing the same ID.
        const by = issue.view.tool === "request_user_input_async" ? "nexbot" : "gone";
        return resolveRequest(current, detail.key, detail.id, by);
      });
    };
    const onAnswerError = (event: Event) => {
      const detail = (event as CustomEvent<CliAnswerErrorDetail>).detail;
      if (!detail?.key || !detail.message) return;
      if (detail.reopen) {
        setStore((current) => reopenRequest(current, detail.key, detail.id, detail.createdAt));
      }
      setSessionError(detail.key, detail.message);
    };
    window.addEventListener(WAITING_CLI_SYNC_EVENT, sync);
    window.addEventListener(CLI_ANSWER_ERROR_EVENT, onAnswerError);
    return () => {
      window.removeEventListener(WAITING_CLI_SYNC_EVENT, sync);
      window.removeEventListener(CLI_ANSWER_ERROR_EVENT, onAnswerError);
    };
  }, [setSessionError]);

  // the clock only moves when a card is about to expire, or the store changed
  const now = useMemo(() => Date.now(), [store, tick]);
  const expiry = useMemo(() => nextExpiry(store, now), [store, now]);
  useEffect(() => {
    if (expiry === null) return;
    const timer = setTimeout(() => setTick((value) => value + 1), Math.max(0, expiry - Date.now()) + 10);
    return () => clearTimeout(timer);
  }, [expiry]);

  const merge = useCallback((views: readonly CliRequestView[]) => setStore((current) => mergePending(current, views)), []);
  const replacePending = useCallback((keys: readonly CliSessionKey[], views: readonly CliRequestView[]) => {
    setStore(current => keys.reduce((next, key) => setPending(next, key, views.filter(view => view.key === key)), current));
  }, []);
  const reconcile = useCallback((views: readonly CliRequestView[]) => setStore((current) => reconcilePending(current, views)), []);
  const latest = useRef(store);
  latest.current = store;
  const answer = useCallback(async (key: CliSessionKey, id: string, decision: CliAnswerDecision, answers?: Record<string, string>, always?: boolean) => {
    const issued = (state: RequestStore) => state.get(key)?.find(r => r.view.id === id)?.view.createdAt;
    const original = issued(latest.current);
    clearError(key);
    setStore(current => issued(current) === original
      ? markAnswered(current, key, id, decision, always, undefined, true)
      : current);

    void submitCliAnswerReliably(key, id, decision, answers, always, {
      createdAt: original,
      isAlreadySettled: () => {
        const rec = latest.current.get(key)?.find((row) => row.view.id === id);
        if (!rec) return false;
        if (rec.view.createdAt !== original) return true;
        return Boolean(rec.serverConfirmed);
      },
    }).then((result) => {
      if (result.kind === "ok") {
        setStore((current) => issued(current) === original
          ? markAnswered(current, key, id, decision, always, result.outcome, false)
          : current);
        return;
      }
      if (result.kind === "gone") {
        setStore((current) => issued(current) === original
          ? inferRequestGone(current, key, id)
          : current);
        return;
      }
      if (result.kind === "uncertain") {
        setStore((current) => {
          if (issued(current) !== original) return current;
          if (decision === "allow" && id.startsWith("codex-ask:")) {
            return markAnswered(current, key, id, decision, always, "unknown", false);
          }
          return resolveRequest(current, key, id, "gone");
        });
        setSessionError(key, result.message);
        return;
      }
      // Definite failure: reopen card (rendered minimized, never modal-popped) and show inline session error banner.
      setStore((current) => issued(current) === original
        ? reopenRequest(current, key, id, original)
        : current);
      setSessionError(key, result.message);
    });
  }, [clearError, setSessionError]);
  const dismiss = useCallback((key: CliSessionKey, ids: readonly string[]) => setStore((current) => dismissRequests(current, key, ids)), []);
  return { store, now, errors, clearError, merge, replacePending, reconcile, answer, dismiss };
}

// The initial stream sends request frames only for sessions that still have
// requests. Reconcile missing frames once, without replacing newer pushes.
export function usePendingRequestKeys(stream: CliStream, replace: (keys: CliSessionKey[], views: CliRequestView[]) => void) {
  const [pendingKeys, setPending] = useState<CliSessionKey[] | null>(null);
  const [exhausted, setExhausted] = useState(false);
  const retryRef = useRef<() => void>(() => {});
  const retry = useCallback(() => retryRef.current(), []);
  useEffect(() => {
    let keys: Set<CliSessionKey> | null = null;
    let timer: number | undefined;
    let read: AbortController | undefined;
    let failures = 0;
    const retryDelays = [5_000, 15_000];
    const reset = () => {
      window.clearTimeout(timer);
      read?.abort();
      read = undefined;
      failures = 0;
      keys = null;
    };
    const reconcile = async () => {
      if (!keys?.size || read) return;
      const controller = new AbortController();
      read = controller;
      window.clearTimeout(timer);
      try {
        const snapshot = await fetchSnapshot(controller.signal);
        if (controller.signal.aborted || !keys?.size) return;
        replace([...keys], snapshot.requests);
        keys.clear();
        setPending([]);
      } catch {
        if (controller.signal.aborted || !keys?.size) return;
        const delay = retryDelays[failures++];
        if (delay === undefined) setExhausted(true);
        else timer = window.setTimeout(() => void reconcile(), delay);
      } finally {
        if (read === controller) read = undefined;
      }
    };
    const restart = () => {
      if (!keys?.size) return;
      failures = 0;
      setExhausted(false);
      void reconcile();
    };
    retryRef.current = restart;
    const visible = () => {
      if (document.visibilityState === "visible" && failures) restart();
    };
    const off = stream.on(event => {
      if (event.type === "status" || (event.type === "message" && event.message.type === "list")) {
        reset();
        setExhausted(false);
        setPending(null);
      } else if (event.type === "message") {
        const msg = event.message;
        if (msg.type === "attention") {
          const waiting = new Set(msg.sessions.filter(row => row.phase === "needs_you").map(row => row.key));
          if (!keys) {
            keys = waiting;
            if (keys.size) timer = window.setTimeout(() => void reconcile(), 3_000);
          } else {
            const before = keys.size;
            for (const key of keys) if (!waiting.has(key)) keys.delete(key);
            if (keys.size === before) return;
          }
          setPending([...keys]);
        } else if ((msg.type === "requests" || msg.type === "request.resolved") && keys?.delete(msg.key)) {
          setPending([...keys]);
        }
      }
    });
    document.addEventListener("visibilitychange", visible);
    return () => {
      reset();
      retryRef.current = () => {};
      off();
      document.removeEventListener("visibilitychange", visible);
    };
  }, [stream, replace]);
  return { pendingKeys, retry: exhausted && pendingKeys?.length ? retry : undefined };
}
