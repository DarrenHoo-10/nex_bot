import { useCallback, useEffect, useRef, useState } from "react";
import type { CliSessionKey } from "../../../shared/cli-agents";
import { fetchItems } from "./api";
import { isUnreadResult } from "./attention";
import { FloatTracker, replyPreview, type FloatRow, type FloatSignal } from "./float-sessions";

interface Notice { key: CliSessionKey; text: string; waiting: boolean }

export function useFloatNotices(rows: readonly FloatRow[], loaded: boolean, chat: CliSessionKey | undefined) {
  const [tracker] = useState(() => new FloatTracker(Date.now()));
  const [unread, setUnread] = useState(() => new Map<CliSessionKey, Notice>());
  const [peek, setPeek] = useState<Notice>();
  const current = useRef(chat);
  current.current = chat;
  const pending = useRef(new Map<CliSessionKey, FloatSignal>());
  const queue = useRef(new Map<CliSessionKey, FloatSignal>());
  const reading = useRef(0);
  const lastReply = useRef(new Map<CliSessionKey, string>());
  const dismiss = useCallback(() => setPeek(undefined), []);
  const markRead = useCallback((key: CliSessionKey) => {
    pending.current.delete(key);
    queue.current.delete(key);
    setUnread(previous => {
      if (!previous.has(key)) return previous;
      const next = new Map(previous);
      next.delete(key);
      return next;
    });
    setPeek(value => value?.key === key ? undefined : value);
  }, []);

  useEffect(() => {
    if (!chat) return;
    const read = () => markRead(chat);
    read();
    window.addEventListener("focus", read);
    return () => window.removeEventListener("focus", read);
  }, [chat, markRead]);
  useEffect(() => {
    if (!peek) return;
    const timer = window.setTimeout(dismiss, 6600);
    return () => window.clearTimeout(timer);
  }, [peek, dismiss]);
  useEffect(() => {
    const work = pending.current, waiting = queue.current;
    return () => { work.clear(); waiting.clear(); };
  }, []);

  useEffect(() => {
    if (!loaded) return;
    const visible = new Map(rows.map(row => [row.key, row]));
    const currentNotice = (key: CliSessionKey, waiting: boolean) => {
      const row = visible.get(key);
      return row && (waiting ? row.tone === "waiting" : row.attention === undefined || isUnreadResult(row.attention?.phase));
    };
    for (const key of pending.current.keys()) {
      const tone = visible.get(key)?.tone;
      if (!currentNotice(key, false) || tone === "running" || tone === "waiting" || tone === "offline") {
        pending.current.delete(key);
        queue.current.delete(key);
      }
    }
    for (const key of lastReply.current.keys()) if (!visible.has(key)) lastReply.current.delete(key);
    setUnread(previous => {
      let next = previous;
      for (const [key, notice] of previous) {
        if (!currentNotice(key, notice.waiting)) {
          if (next === previous) next = new Map(previous);
          next.delete(key);
        }
      }
      return next;
    });
    setPeek(value => value && !currentNotice(value.key, value.waiting) ? undefined : value);

    function announce(key: CliSessionKey, text: string, waiting = false) {
      if (current.current === key && document.hasFocus()) return;
      const notice = { key, text, waiting };
      setUnread(previous => new Map(previous).set(key, notice));
      setPeek(notice);
    }
    // Only a just-finished session needs a one-off transcript read. No subscriptions
    // for historical sessions. A newer event or opening the chat invalidates the read.
    function drain() {
      while (reading.current < 2 && queue.current.size) {
        const signal = queue.current.values().next().value!;
        const key = signal.key;
        queue.current.delete(key);
        if (signal.kind === "waiting") continue;
        reading.current++;
        void fetchItems(key, undefined, AbortSignal.timeout(10_000)).then(({ items }) => {
          if (pending.current.get(key) !== signal) return;
          const reply = replyPreview(items, signal.since);
          if (!reply || lastReply.current.get(key) === reply.id) return;
          lastReply.current.set(key, reply.id);
          announce(key, reply.text);
        }).catch(() => { /* the status notice still works without a preview */ }).finally(() => {
          if (pending.current.get(key) === signal) pending.current.delete(key);
          reading.current--;
          drain();
        });
      }
    }
    for (const signal of tracker.observe(rows).reverse()) {
      const { key } = signal;
      if (current.current === key && document.hasFocus()) continue;
      if (signal.text) announce(key, signal.text, signal.kind === "waiting");
      if (signal.kind !== "waiting") {
        pending.current.set(key, signal);
        queue.current.set(key, signal);
      }
    }
    drain();
  }, [loaded, rows, tracker]);
  return { unread, peek, dismiss };
}
