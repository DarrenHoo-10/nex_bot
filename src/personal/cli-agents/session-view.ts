import { useCallback, useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import type { CliSessionKey } from "../../../shared/cli-agents";
import { isMacDesktop } from "../transcript-search";

export type SessionView = "chat" | "terminal";
const VIEWS_KEY = "nexbot.cli.sessionViews";
const MAX_VIEWS = 200;

function savedViews(): Map<string, SessionView> {
  const views = new Map<string, SessionView>();
  try {
    const entries: unknown = JSON.parse(localStorage.getItem(VIEWS_KEY) ?? "[]");
    if (Array.isArray(entries)) {
      for (const entry of entries.slice(-MAX_VIEWS)) {
        if (Array.isArray(entry) && typeof entry[0] === "string" && (entry[1] === "chat" || entry[1] === "terminal")) {
          views.set(entry[0], entry[1]);
        }
      }
    }
  } catch { /* missing or inaccessible preferences */ }
  return views;
}

export function readSessionView(key: CliSessionKey): SessionView {
  return savedViews().get(key) ?? "chat";
}

export function saveSessionView(key: CliSessionKey, view: SessionView) {
  const views = savedViews();
  views.delete(key);
  views.set(key, view);
  try { localStorage.setItem(VIEWS_KEY, JSON.stringify([...views].slice(-MAX_VIEWS))); }
  catch { /* still switch views when storage is unavailable */ }
}

function initialView(key: CliSessionKey, available: boolean) {
  const view: SessionView = available ? readSessionView(key) : "chat";
  return { key, view, mounted: view === "terminal" };
}

export function useSessionView(key: CliSessionKey, available: boolean, visible: boolean, closePanels: () => void,
  prepareTerminal?: () => Promise<CliSessionKey | undefined>) {
  const [state, setState] = useState(() => initialView(key, available && !prepareTerminal));
  const starting = useRef(false);
  const [prepared, setPrepared] = useState<CliSessionKey>();
  // A resumed session may change its key without remounting the composer.
  // Never leave chat inaccessible when the terminal disappears or changes accounts.
  if (state.key !== key || (state.mounted && (!available || prepareTerminal))) {
    setState(initialView(key, available && !prepareTerminal));
  }
  useEffect(() => {
    // The workbench can clear the handoff after the terminal start request
    // returns. Wait for the live session instead of attaching to its old key.
    if (!prepared || prepared !== key || prepareTerminal || !available) return;
    setState({ key, view: "terminal", mounted: true });
    setPrepared(undefined);
  }, [prepared, key, prepareTerminal, available]);

  const select = useCallback((view: SessionView) => {
    if (view === "terminal" && !available) return;
    closePanels();
    if (view === "terminal" && prepareTerminal) {
      if (starting.current || prepared === key) return;
      starting.current = true;
      void prepareTerminal().then(target => {
        if (!target) return;
        // The workbench push can rekey the pane before or after the HTTP response.
        saveSessionView(target, "terminal");
        setPrepared(target);
      }).finally(() => { starting.current = false; });
      return;
    }
    setPrepared(undefined);
    saveSessionView(key, view);
    setState(current => ({ key, view, mounted: view === "terminal" || current.mounted }));
  }, [key, available, closePanels, prepareTerminal, prepared]);

  useEffect(() => {
    if (state.view !== "chat" || !state.mounted) return;
    const background = () => {
      if (document.visibilityState !== "hidden") return;
      // Run TerminalView's release cleanup before the browser can freeze the tab.
      flushSync(() => setState(current => current.view === "chat" ? { ...current, mounted: false } : current));
    };
    document.addEventListener("visibilitychange", background);
    return () => document.removeEventListener("visibilitychange", background);
  }, [state.view, state.mounted]);

  const mac = isMacDesktop();
  useEffect(() => {
    if (!visible || (!available && state.view === "chat")) return;
    const toggle = (event: KeyboardEvent) => {
      const modifier = mac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey;
      if (!modifier || event.key.toLowerCase() !== "j" || event.altKey || event.shiftKey ||
          event.isComposing || event.keyCode === 229 || event.defaultPrevented || document.querySelector('dialog[open], [aria-modal="true"]')) return;
      event.preventDefault();
      event.stopPropagation(); // Ctrl+J must not reach xterm as a line feed.
      if (!event.repeat) select(state.view === "chat" ? "terminal" : "chat");
    };
    window.addEventListener("keydown", toggle, true);
    return () => window.removeEventListener("keydown", toggle, true);
  }, [available, visible, mac, state.view, select]);

  return { ...state, select, shortcut: mac ? "⌘J" : "Ctrl+J" };
}
