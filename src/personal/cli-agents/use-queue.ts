// The outbox of the open session, from the stream: Core pushes one session's
// queue on subscribe and on every change (workbench plan section 3). The
// snapshot also arrives over HTTP, so a reconnect heals from `fetchQueue`.
import { useCallback, useEffect, useRef, useState } from "react";
import { isHiddenQueueCommand, type CliSessionKey } from "../../../shared/cli-agents";
import { fetchQueue, type CliQueue, type CliQueueEntry } from "./api";
import { CLOSE_UNAUTHORIZED, type CliStream } from "./stream";
import { isLaunchKey } from "./launch-key";

/** Commands and internal `/model` / `/effort` switches won't produce a matching user record. */
const isChatEntry = (entry: CliQueueEntry) => !entry.command && !isHiddenQueueCommand(entry.text);
/** What the tray holds: messages waiting their turn, and ones that failed. */
export const isVisibleQueueEntry = (entry: CliQueueEntry) => isChatEntry(entry) &&
  (entry.status === "pending" || entry.status === "uncertain" || entry.status === "failed");
/** Core has taken the message. People only see queued, output, or failed, so delivery, setting changes and
 * resuming already count as output: the message sits in the conversation. Team mail only shows as its recorded card. */
export const isOutgoingQueueEntry = (entry: CliQueueEntry) => isChatEntry(entry) && entry.status === "claimed" &&
  !entry.revisesMessageId && !/^\s*<!--\s*nexagent-team:/.test(entry.text);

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
    let sawDisconnect = stream.status === "reconnecting";
    let reconnectFallback: ReturnType<typeof setTimeout> | undefined;
    const clearReconnectFallback = () => {
      if (reconnectFallback !== undefined) {
        clearTimeout(reconnectFallback);
        reconnectFallback = undefined;
      }
    };
    const off = stream.on((event) => {
      if (event.type === "status") {
        clearReconnectFallback();
        if (event.status === "closed" && event.code === CLOSE_UNAUTHORIZED) {
          sawDisconnect = false;
          // Invalidate any pre-4401 HTTP queue read and initial fallback timer.
          revision.current++;
        } else if (event.status === "reconnecting") {
          sawDisconnect = true;
          // Invalidate pre-disconnect HTTP reads so a late response cannot overwrite post-reconnect queue state.
          revision.current++;
        } else if (event.status === "open" && sawDisconnect) {
          sawDisconnect = false;
          const atOpen = ++revision.current;
          // Core omits a `queue` push on `sub.session` when the outbox drained to empty while disconnected.
          reconnectFallback = setTimeout(() => {
            reconnectFallback = undefined;
            if (revision.current === atOpen) void refreshQueue();
          }, 1200);
        }
        return;
      }
      if (event.type !== "message" || event.message.type !== "queue" || event.message.queue.sessionKey !== sessionKey) return;
      clearReconnectFallback();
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
      clearReconnectFallback();
      revision.current++;
      off();
      release?.();
    };
  }, [stream, sessionKey, subscribe, refreshQueue]);
  return { queue: queue?.sessionKey === sessionKey ? queue : null, refreshQueue, syncQueue };
}
