// The request cards' state: pushes from the stream, the pending list of the
// first HTTP read, and what this page answered.
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { CliAnswerDecision, CliRequestView, CliSessionKey } from "../../../shared/cli-agents";
import { dismissRequests, dropOpen, EMPTY_STORE, markAnswered, mergePending, nextExpiry, resolveRequest, setPending, type RequestStore } from "./requests";
import { answerRequest, CliApiError, fetchSnapshot } from "./api";
import type { CliStream } from "./stream";
import { WAITING_CLI_SYNC_EVENT } from "./use-waiting-queue";

export function useCliRequests(stream: CliStream) {
  const [store, setStore] = useState<RequestStore>(EMPTY_STORE);
  const [tick, setTick] = useState(0);

  useEffect(() => stream.on((event) => {
    if (event.type !== "message") return;
    const message = event.message;
    if (message.type === "list") setStore(dropOpen);
    else if (message.type === "requests") setStore((current) => setPending(current, message.key, message.requests));
    else if (message.type === "request.resolved") setStore((current) => resolveRequest(current, message.key, message.id, message.by));
  }), [stream]);

  // The shared sheet may receive a definitive reply before this session's
  // stream. Retire just that issuance so returning to the pane cannot resubmit it.
  useEffect(() => {
    const sync = (event: Event) => {
      const detail = (event as CustomEvent<Pick<CliRequestView, "key" | "id" | "createdAt">>).detail;
      if (!detail?.id) return;
      setStore(current => {
        const issue = current.get(detail.key)?.find(row => row.view.id === detail.id && row.view.createdAt === detail.createdAt);
        if (!issue) return current;
        // The async tool can reconcile an unknown answer by reissuing the same ID.
        const by = issue.view.tool === "request_user_input_async" ? "nexbot" : "gone";
        return resolveRequest(current, detail.key, detail.id, by);
      });
    };
    window.addEventListener(WAITING_CLI_SYNC_EVENT, sync);
    return () => window.removeEventListener(WAITING_CLI_SYNC_EVENT, sync);
  }, []);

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
  const latest = useRef(store);
  latest.current = store;
  const answer = useCallback(async (key: CliSessionKey, id: string, decision: CliAnswerDecision, answers?: Record<string, string>, always?: boolean) => {
    const issued = (state: RequestStore) => state.get(key)?.find(r => r.view.id === id)?.view.createdAt;
    const original = issued(latest.current);
    try {
      const { outcome } = await answerRequest(id, decision, answers, always);
      if (outcome === "unknown") throw new CliApiError("暂时无法确认是否送达", "unknown");
      setStore(current => issued(current) === original ? markAnswered(current, key, id, decision, always, outcome) : current);
    } catch (error) {
      // Check the latest queued state, even when a socket reissue and HTTP error share a render.
      if (error instanceof CliApiError && (error.code === "not_found" || error.code === "unknown")) {
        setStore(current => {
          if (issued(current) !== original) return current;
          if (error.code === "unknown" && decision === "allow" && id.startsWith("codex-ask:")) {
            return markAnswered(current, key, id, decision, always, "unknown");
          }
          return resolveRequest(current, key, id, "gone");
        });
      }
      throw error;
    }
  }, []);
  const dismiss = useCallback((key: CliSessionKey, ids: readonly string[]) => setStore((current) => dismissRequests(current, key, ids)), []);
  return { store, now, merge, replacePending, answer, dismiss };
}

// The initial stream sends request frames only for sessions that still have
// requests. Reconcile missing frames once, without replacing newer pushes.
export function usePendingRequestKeys(stream: CliStream, replace: (keys: CliSessionKey[], views: CliRequestView[]) => void) {
  const [pending, setPending] = useState<CliSessionKey[] | null>(null);
  useEffect(() => {
    let keys: Set<CliSessionKey> | null = null;
    let timer: number | undefined;
    let read: AbortController | undefined;
    let failed = false;
    const reset = () => {
      window.clearTimeout(timer);
      read?.abort();
      read = undefined;
      failed = false;
      keys = null;
    };
    const reconcile = async () => {
      if (!keys?.size || read) return;
      const controller = new AbortController();
      read = controller;
      failed = false;
      try {
        const snapshot = await fetchSnapshot(controller.signal);
        if (controller.signal.aborted || !keys?.size) return;
        replace([...keys], snapshot.requests);
        keys.clear();
        setPending([]);
      } catch {
        if (!controller.signal.aborted) failed = true;
      } finally {
        if (read === controller) read = undefined;
      }
    };
    const visible = () => {
      if (failed && document.visibilityState === "visible") void reconcile();
    };
    const off = stream.on(event => {
      if (event.type === "status" || (event.type === "message" && event.message.type === "list")) {
        reset();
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
      off();
      document.removeEventListener("visibilitychange", visible);
    };
  }, [stream, replace]);
  return pending;
}
