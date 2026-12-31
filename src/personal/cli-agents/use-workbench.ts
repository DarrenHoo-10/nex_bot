import { useCallback, useEffect, useMemo, useRef, useState, type SetStateAction } from "react";
import type { CliDeviceView, CliSeenSource, CliSessionKey, CliSessionView } from "../../../shared/cli-agents";
import { desktop, getSessionAuthVersion, reportSuspectedAuthFailure } from "../api";
import { archiveWorkbenchSession, cliErrorText, deleteWorkbenchSession, fetchSnapshot, fetchTeams, markSeen, parseWorkbenchRows, setAutomationPause, type CliWorkbenchSession, type WorkbenchRef } from "./api";
import { CLOSE_UNAUTHORIZED, type CliStream } from "./stream";
import type { CliTeamRunView } from "./team";
import { localCacheScope } from "../local-content-cache";
import { useManagedDevices } from "../managed-devices";
import { managedComputerNames, mergeCliDevices } from "./device-directory";
import { dropMissingTranscripts, flushDirectoryCache, flushQueuedDirectoryCache, forgetTranscript, persistDirectory, readDirectory, recordSessionActivity, updateProtectedSessions } from "./transcript-cache";
import { useCliRequests } from "./use-requests";
import { mergeRun, useCliTeams } from "./use-teams";
import { isUnreadResult, type AttentionSnapshot, type CliAttentionView } from "./attention";
import { CLI_SESSIONS_REFRESH_EVENT } from "./worker-history";

const BACKGROUND_GRACE_MS = 120_000;

export function autoSeenSource(): CliSeenSource {
  if (desktop?.platform === "android") return "mobile";
  if (typeof navigator !== "undefined") {
    const ua = navigator.userAgent ?? "";
    const platform = navigator.platform ?? "";
    if (/Android|iPhone|iPad|iPod/i.test(ua) || ((navigator.maxTouchPoints ?? 0) > 1 && /Mac/i.test(platform || ua))) {
      return "mobile";
    }
  }
  return "desktop-auto";
}

/** Main and floating windows acknowledge the same turn only while it is visible and focused. */
export function useSeen(view: CliAttentionView | undefined) {
  const seen = useRef(new Set<string>());
  const key = view?.key, since = view?.since, phase = view?.phase;
  const pendingResult = view?.pendingResult, mobilePendingResult = view?.mobilePendingResult;
  useEffect(() => {
    const source = autoSeenSource();
    const pending = Boolean(pendingResult || (source === "mobile" && mobilePendingResult));
    if (!key || since === undefined || (!pending && !isUnreadResult(phase) && phase !== "error")) return;
    const result = JSON.stringify([key, since, source]);
    const read = () => {
      if (document.visibilityState !== "visible" || !document.hasFocus() || seen.current.has(result)) return;
      seen.current.add(result);
      void markSeen({ key, source }).catch(() => { seen.current.delete(result); });
    };
    read();
    window.addEventListener("focus", read);
    document.addEventListener("visibilitychange", read);
    return () => {
      window.removeEventListener("focus", read);
      document.removeEventListener("visibilitychange", read);
    };
  }, [key, since, phase, pendingResult, mobilePendingResult]);
}

/** One directory per authenticated workspace. Only the visible pane watches a device transcript. */
export function useWorkbench(stream: CliStream, active: boolean, keepAlive = false) {
  const [cliDevices, setCliDevices] = useState<CliDeviceView[]>([]);
  const [sessions, setSessions] = useState<CliSessionView[]>([]);
  const [attention, setAttention] = useState<AttentionSnapshot>();
  const [tree, setTree] = useState<CliWorkbenchSession[]>([]);
  const [runs, updateRuns] = useState<CliTeamRunView[]>([]);
  const [paused, setPaused] = useState(false);
  const [pauseBusy, setPauseBusy] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [serverLoaded, setServerLoaded] = useState(false);
  const [error, setError] = useState("");
  const [actionError, setActionError] = useState("");
  const changing = useRef(new Set<CliSessionKey>());
  const pauseInFlight = useRef(false);
  const [pendingRemoval, setPendingRemoval] = useState<ReadonlySet<CliSessionKey>>(() => new Set());
  const [status, setStatus] = useState(stream.status);
  // A device rename or reconnect should refresh names. Session/telemetry updates should not.
  const deviceKey = useMemo(() => JSON.stringify(cliDevices.map(({ id, name, online }) => [id, name, online])), [cliDevices]);
  const managed = useManagedDevices(active, deviceKey);
  const deviceNames = useMemo(() => managedComputerNames(managed), [managed]);
  const devices = useMemo(() => mergeCliDevices(cliDevices, managed, "sessions"), [cliDevices, managed]);
  const requests = useCliRequests(stream);
  const reconcileRequests = requests.reconcile;
  const currentRead = useRef<AbortController | null>(null);
  const sessionsRef = useRef(sessions);
  sessionsRef.current = sessions;
  const serverLoadedRef = useRef(serverLoaded);
  serverLoadedRef.current = serverLoaded;
  // List, tree, teams and cards are pushed separately. A late HTTP answer may fill in
  // sections that haven't arrived, but must not undo a newer push in any other section.
  const versions = useRef({ list: 0, tree: 0, teams: 0, requests: 0, pause: 0 });
  const setRuns = useCallback((change: SetStateAction<CliTeamRunView[]>) => {
    versions.current.teams++;
    updateRuns(change);
  }, []);
  const teams = useCliTeams(runs, setRuns);

  // Hydrate directory preview from durable cache before the first server snapshot arrives.
  useEffect(() => {
    const scope = localCacheScope();
    if (!scope || versions.current.list > 0) return;
    let cancelled = false;
    void readDirectory(scope).then((cached) => {
      if (cancelled || !cached || versions.current.list > 0) return;
      // Skip legacy caches written before workbench/teams were persisted so worker
      // sessions and custom titles never flash ungrouped on the first post-upgrade open.
      if (!cached.workbench || !cached.teams) return;
      recordSessionActivity(cached.sessions);
      updateProtectedSessions(scope, cached.sessions);
      if (versions.current.tree === 0) setTree(cached.workbench);
      if (versions.current.teams === 0) updateRuns(cached.teams);
      setCliDevices(cached.devices);
      setSessions(cached.sessions);
    });
    return () => { cancelled = true; };
  }, [stream]);

  // A deletion during a disconnect arrives as an omission in the next snapshot, not a delta.
  const directorySaveRef = useRef<{
    dirty: boolean;
    scope?: string;
    devices: CliDeviceView[];
    sessions: CliSessionView[];
    tree: CliWorkbenchSession[];
    runs: CliTeamRunView[];
    timer: ReturnType<typeof setTimeout> | null;
  }>({ dirty: false, devices: [], sessions: [], tree: [], runs: [], timer: null });

  const flushPendingDirectory = useCallback((urgent: boolean) => {
    const state = directorySaveRef.current;
    if (state.timer !== null) {
      clearTimeout(state.timer);
      state.timer = null;
    }
    if (!state.scope) return;
    if (!state.dirty) {
      // Even after the 3s timer handed off to the idle queue, pagehide/hide should promote any still-queued cli-dir entry.
      if (urgent) flushQueuedDirectoryCache(state.scope);
      return;
    }
    state.dirty = false;
    if (urgent) flushDirectoryCache(state.scope, state.devices, state.sessions, state.tree, state.runs);
    else persistDirectory(state.scope, state.devices, state.sessions, state.tree, state.runs);
  }, []);

  useEffect(() => {
    recordSessionActivity(sessions);
    const scope = localCacheScope();
    updateProtectedSessions(scope, sessions);
    if (!serverLoaded) return;
    if (!error) dropMissingTranscripts(stream, sessions);
    const state = directorySaveRef.current;
    if (state.dirty && state.scope && state.scope !== scope) {
      flushPendingDirectory(true);
    }
    if (!scope) return;
    state.dirty = true;
    state.scope = scope;
    state.devices = devices;
    state.sessions = sessions;
    state.tree = tree;
    state.runs = runs;
    // Fixed 3s throttle window so periodic 2s list updates do not starve persistence forever.
    if (state.timer === null) {
      state.timer = setTimeout(() => {
        state.timer = null;
        if (!state.dirty || !state.scope) return;
        state.dirty = false;
        persistDirectory(state.scope, state.devices, state.sessions, state.tree, state.runs);
      }, 3000);
    }
  }, [serverLoaded, error, stream, devices, sessions, tree, runs, flushPendingDirectory]);

  useEffect(() => {
    const onPageHide = () => flushPendingDirectory(true);
    const onVisibilityChange = () => {
      if (document.visibilityState === "hidden") flushPendingDirectory(true);
    };
    window.addEventListener("pagehide", onPageHide);
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      window.removeEventListener("pagehide", onPageHide);
      document.removeEventListener("visibilitychange", onVisibilityChange);
      flushPendingDirectory(true);
    };
  }, [flushPendingDirectory]);

  const loadSnapshot = useCallback(async (silent = false) => {
    currentRead.current?.abort();
    const controller = new AbortController();
    currentRead.current = controller;
    const before = { ...versions.current };
    if (!silent) setError("");
    try {
      const snapshot = await fetchSnapshot(controller.signal);
      if (controller.signal.aborted) return;
      const now = versions.current;
      if (snapshot.deletedKeys?.length) {
        const deletedSet = new Set<CliSessionKey>(snapshot.deletedKeys);
        for (const deleted of deletedSet) forgetTranscript(stream, deleted);
        if (before.list !== now.list) {
          setSessions((rows) => (rows.some((row) => deletedSet.has(row.key)) ? rows.filter((row) => !deletedSet.has(row.key)) : rows));
        }
      }
      if (before.list === now.list) {
        versions.current.list++;
        setCliDevices(snapshot.devices);
        setSessions(snapshot.sessions);
      }
      if (before.requests === now.requests && Array.isArray(snapshot.requests)) reconcileRequests(snapshot.requests);
      if (before.tree === now.tree) setTree(snapshot.workbench ?? []);
      if (before.pause === now.pause && typeof snapshot.paused === "boolean") setPaused(snapshot.paused);
      setLoaded(true);
      setServerLoaded(true);
      if (before.teams === now.teams) {
        // A missing field, unlike an empty array, identifies an older Core.
        const teams = snapshot.teams ?? await fetchTeams(undefined, controller.signal).catch(() => null);
        if (teams && !controller.signal.aborted && before.teams === now.teams) updateRuns(teams);
      }
    } catch (cause) {
      if (controller.signal.aborted || before.list !== versions.current.list) return;
      if (!silent || !serverLoadedRef.current) setError(cliErrorText(cause, "读取失败"));
      setLoaded(true);
    } finally {
      if (currentRead.current === controller) currentRead.current = null;
    }
  }, [reconcileRequests, stream]);
  const reload = useCallback(() => loadSnapshot(false), [loadSnapshot]);

  // A pending removal is only a directory filter. Snapshots and deltas must still update
  // the underlying sessions, and a rejected deletion must not evict a cached transcript.
  const removeFromDirectory = useCallback(async (action: "archive" | "delete", key: CliSessionKey, ref: WorkbenchRef, title: string) => {
    const pending = changing.current;
    const workers = teams.index.workerKeysByLead.get(key) ?? [];
    const keys = [key, ...workers];
    if (keys.some(k => pending.has(k))) {
      setActionError(`「${title}」有会话操作正在处理`);
      return false;
    }
    for (const k of keys) pending.add(k);
    setPendingRemoval(new Set(pending));
    try {
      // The local team index can be stale. Only remove cached transcripts
      // for keys confirmed by Core, falling back to the lead on older Cores.
      const removed = new Set([key]);
      if (action === "archive") await archiveWorkbenchSession(ref, true);
      else {
        const result = await deleteWorkbenchSession(ref);
        for (const deleted of result.deletedKeys ?? []) removed.add(deleted);
      }
      if (pending !== changing.current) return false;
      versions.current.list++;
      if (action === "delete") {
        for (const deleted of removed) forgetTranscript(stream, deleted);
        setSessions(rows => rows.filter(row => !removed.has(row.key)));
      } else {
        setSessions(rows => rows.map(row => row.key === key ? { ...row, archived: true } : row));
      }
      return removed;
    } catch (cause) {
      if (pending === changing.current) setActionError(`${action === "archive" ? "归档" : "删除"}「${title}」：${cliErrorText(cause)}`);
      return false;
    } finally {
      if (pending === changing.current) {
        for (const k of keys) pending.delete(k);
        setPendingRemoval(new Set(pending));
        void reload();
      }
    }
  }, [reload, stream, teams.index]);

  const togglePause = useCallback(async (next: boolean) => {
    if (pauseInFlight.current) return;
    pauseInFlight.current = true;
    setPauseBusy(true);
    setActionError("");
    try {
      const result = await setAutomationPause(next);
      versions.current.pause++;
      setPaused(result.paused);
    } catch (cause) {
      setActionError(cliErrorText(cause, next ? "全部暂停失败" : "恢复失败"));
    } finally {
      pauseInFlight.current = false;
      setPauseBusy(false);
    }
  }, []);

  useEffect(() => {
    setAttention(undefined);
    let streamVersion = getSessionAuthVersion();
    let sawDisconnect = stream.status === "reconnecting";
    const onRotated = () => {
      streamVersion = getSessionAuthVersion();
      stream.reopenAfterAuthRefresh();
      // The rotation refresh below covers the reopened connection; avoid a duplicate HTTP read on open.
      sawDisconnect = false;
      void reload();
    };
    window.addEventListener("nex-session-rotated", onRotated);
    const off = stream.on((event) => {
      if (event.type === "status") {
        if (event.status !== "open") setAttention(undefined);
        if (event.status === "reconnecting") {
          sawDisconnect = true;
          // Discard pre-disconnect HTTP reads so a late pre-restart snapshot cannot overwrite post-reconnect state.
          currentRead.current?.abort();
          currentRead.current = null;
        }
        if (event.status === "connecting" || event.status === "open") {
          streamVersion = getSessionAuthVersion();
        }
        if (event.status === "open" && sawDisconnect) {
          sawDisconnect = false;
          // Only HTTP carries deletedKeys (for evicting disk caches of sessions deleted while offline).
          // Starting one read at open captures pre-WS section versions so fresher WS pushes are never overwritten.
          if (!currentRead.current) void loadSnapshot(true);
        }
        setStatus(event.status === "closed" && event.code === undefined ? "idle" : event.status);
        if (event.code === CLOSE_UNAUTHORIZED) {
          sawDisconnect = false;
          currentRead.current?.abort();
          currentRead.current = null;
          reportSuspectedAuthFailure(streamVersion);
        }
        return;
      }
      if (event.type !== "message") return;
      const message = event.message;
      const revision = versions.current;
      if (message.type === "attention") {
        setAttention({
          byKey: new Map(message.sessions.map(view => [view.key, view])),
          needsYou: message.needsYou,
          unread: message.unread,
        });
      } else if (message.type === "list") {
        // Guard against an incomplete empty push wiping an already-loaded directory; verify authoritatively over HTTP.
        if (message.devices.length === 0 && message.sessions.length === 0 && serverLoadedRef.current && sessionsRef.current.length > 0) {
          if (!currentRead.current) void loadSnapshot(true);
          return;
        }
        revision.list++;
        revision.requests++;
        setCliDevices(message.devices);
        setSessions(message.sessions);
        setLoaded(true);
        setServerLoaded(true);
        setError("");
      } else if (message.type === "list.delta") {
        revision.list++;
        if (message.upserts.length || message.removes.length) {
          for (const key of message.removes) forgetTranscript(stream, key);
          const removed = new Set<string>(message.removes);
          setSessions((current) => {
            const next = new Map(current.filter((session) => !removed.has(session.key)).map((session) => [session.key, session]));
            for (const session of message.upserts) next.set(session.key, session);
            return [...next.values()];
          });
        }
        if (message.devices) setCliDevices(message.devices);
      } else if (message.type === "workbench") {
        revision.tree++;
        setTree(parseWorkbenchRows(message.sessions));
      } else if (message.type === "cli.team") {
        const { runs, run } = message;
        if (runs) setRuns(runs);
        else if (run) setRuns((current) => mergeRun(current, run));
      } else if (message.type === "summary") {
        if (typeof message.paused === "boolean") {
          revision.pause++;
          setPaused(message.paused);
        }
      } else if (message.type === "cli.accounts") {
        setCliDevices((current) => current.map((device) => (
          device.id === message.deviceId ? { ...device, accounts: message.accounts } : device
        )));
      } else if (message.type === "requests" || message.type === "request.resolved") {
        revision.requests++;
      }
    });
    const onExternalRefresh = () => { void reload(); };
    window.addEventListener(CLI_SESSIONS_REFRESH_EVENT, onExternalRefresh);
    const release = stream.subscribeList();
    setPendingRemoval(new Set());
    setActionError("");
    void reload();
    return () => {
      changing.current = new Set();
      currentRead.current?.abort();
      window.removeEventListener("nex-session-rotated", onRotated);
      window.removeEventListener(CLI_SESSIONS_REFRESH_EVENT, onExternalRefresh);
      off();
      release();
      stream.stop();
    };
  }, [stream, loadSnapshot, reload, setRuns]);

  const online = active || keepAlive;
  useEffect(() => {
    if (!online) {
      const timer = setTimeout(() => stream.stop(), BACKGROUND_GRACE_MS);
      return () => clearTimeout(timer);
    }
    const resume = stream.status === "closed";
    const before = versions.current.list;
    stream.start();
    const wake = () => stream.checkAlive();
    const visible = () => { if (document.visibilityState === "visible") wake(); };
    wake();
    // A reopened socket replays the complete directory. HTTP is only a fallback if the link stalls.
    const fallback = resume ? setTimeout(() => {
      if (versions.current.list === before && !currentRead.current) void reload();
    }, 2000) : undefined;
    window.addEventListener("online", wake);
    window.addEventListener("focus", wake);
    document.addEventListener("visibilitychange", visible);
    return () => {
      clearTimeout(fallback);
      window.removeEventListener("online", wake);
      window.removeEventListener("focus", wake);
      document.removeEventListener("visibilitychange", visible);
    };
  }, [online, stream, reload]);

  return { devices, deviceNames, sessions, setSessions, attention, tree, teams, requests, paused, pauseBusy, togglePause, loaded, serverLoaded, error, setError, status, reload,
    pendingRemoval, removeFromDirectory, actionError, setActionError };
}
