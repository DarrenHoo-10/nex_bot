// The outbox of the open session, from the stream: Core pushes one session's
// queue on subscribe and on every change (workbench plan section 3). The
// snapshot also arrives over HTTP, so a reconnect heals from `fetchQueue`.
import { useCallback, useEffect, useRef, useState } from "react";
import { isHiddenQueueCommand, type CliSessionKey } from "../../../shared/cli-agents";
import { fetchQueue, type CliQueue, type CliQueueEntry } from "./api";
import type { CliStream } from "./stream";
import { isLaunchKey } from "./launch-key";

/** Only track chat bubbles here: claimed commands and internal `/model` / `/effort` switches won't produce a matching user record. */
export const isVisibleQueueEntry = (entry: CliQueueEntry) => !entry.command && !isHiddenQueueCommand(entry.text) && (
  entry.status === "pending" || (entry.status === "claimed" && entry.delivery !== "send") || entry.status === "uncertain" || entry.status === "failed"
);

export function useCliQueue(stream: CliStream, sessionKey: CliSessionKey, subscribe = true) {
  const [queue, setQueue] = useState<CliQueue | null>(null);
  const revision = useRef(0);
  // A command receipt, like a GET, must not revive a row the stream already finished.
  const syncQueue = useCallback(async (load: () => Promise<CliQueue>) => {
    const requested = ++revision.current;
    const snapshot = await load();
    if (revision.current === requested && snapshot.sessionKey === sessionKey) setQueue(snapshot);
  }, [sessionKey]);
  const refreshQueue = useCallback(async () => {
    if (isLaunchKey(sessionKey)) return;
    try { await syncQueue(() => fetchQueue(sessionKey)); }
    catch { /* the stream can still deliver the current queue */ }
  }, [sessionKey, syncQueue]);
  useEffect(() => {
    setQueue(null);
    if (isLaunchKey(sessionKey)) return;
    const initial = revision.current;
    const off = stream.on((event) => {
      if (event.type !== "message" || event.message.type !== "queue" || event.message.queue.sessionKey !== sessionKey) return;
      revision.current++;
      setQueue(event.message.queue);
    });
    const release = subscribe ? stream.subscribeSession(sessionKey) : undefined;
    const fallback = stream.isOpen ? setTimeout(() => {
      if (revision.current === initial) void refreshQueue();
    }, 1200) : undefined;
    if (!stream.isOpen) void refreshQueue();
    return () => {
      clearTimeout(fallback);
      revision.current++;
      off();
      release?.();
    };
  }, [stream, sessionKey, subscribe, refreshQueue]);
  return { queue: queue?.sessionKey === sessionKey ? queue : null, refreshQueue, syncQueue };
}
