// The request cards' state: pushes from the stream, the pending list of the
// first HTTP read, and what this page answered.
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { CliAnswerDecision, CliRequestView, CliSessionKey } from "../../../shared/cli-agents";
import { dismissRequests, dropOpen, EMPTY_STORE, markAnswered, mergePending, nextExpiry, reconcilePending, resolveRequest, setPending, type RequestStore } from "./requests";
import { answerRequest, CliApiError } from "./api";
import type { CliStream } from "./stream";

export function useCliRequests(stream: CliStream) {
  const [store, setStore] = useState<RequestStore>(EMPTY_STORE);
  const [tick, setTick] = useState(0);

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

  // the clock only moves when a card is about to expire, or the store changed
  const now = useMemo(() => Date.now(), [store, tick]);
  const expiry = useMemo(() => nextExpiry(store, now), [store, now]);
  useEffect(() => {
    if (expiry === null) return;
    const timer = setTimeout(() => setTick((value) => value + 1), Math.max(0, expiry - Date.now()) + 10);
    return () => clearTimeout(timer);
  }, [expiry]);

  const merge = useCallback((views: readonly CliRequestView[]) => setStore((current) => mergePending(current, views)), []);
  const reconcile = useCallback((views: readonly CliRequestView[]) => setStore((current) => reconcilePending(current, views)), []);
  const latest = useRef(store);
  latest.current = store;
  const answer = useCallback(async (key: CliSessionKey, id: string, decision: CliAnswerDecision, answers?: Record<string, string>, always?: boolean) => {
    const issued = (state: RequestStore) => state.get(key)?.find(r => r.view.id === id)?.view.createdAt;
    const original = issued(latest.current);
    try {
      const { outcome } = await answerRequest(id, decision, answers, always);
      setStore(current => markAnswered(current, key, id, decision, always, outcome));
    } catch (error) {
      // Check the latest queued state, even when a socket reissue and HTTP error share a render.
      if (decision === "allow" && id.startsWith("codex-ask:") && error instanceof CliApiError && error.code === "unknown") {
        setStore(current => issued(current) === original ? markAnswered(current, key, id, decision, always, "unknown") : current);
      }
      throw error;
    }
  }, []);
  const dismiss = useCallback((key: CliSessionKey, ids: readonly string[]) => setStore((current) => dismissRequests(current, key, ids)), []);
  return { store, now, merge, reconcile, answer, dismiss };
}
