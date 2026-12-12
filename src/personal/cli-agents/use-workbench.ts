import { useCallback, useEffect, useRef, useState, type SetStateAction } from "react";
import type { CliDeviceView, CliSessionView } from "../../../shared/cli-agents";
import { cliErrorText, fetchSnapshot, fetchTeams, parseWorkbenchRows, type CliWorkbenchSession } from "./api";
import { CLOSE_UNAUTHORIZED, type CliStream } from "./stream";
import type { CliTeamRunView } from "./team";
import { dropMissingTranscripts, forgetTranscript } from "./transcript-cache";
import { useCliRequests } from "./use-requests";
import { mergeRun, useCliTeams } from "./use-teams";

const BACKGROUND_GRACE_MS = 120_000;

/** One directory per authenticated workspace. Only the visible pane watches a device transcript. */
export function useWorkbench(stream: CliStream, active: boolean) {
  const [devices, setDevices] = useState<CliDeviceView[]>([]);
  const [sessions, setSessions] = useState<CliSessionView[]>([]);
  const [tree, setTree] = useState<CliWorkbenchSession[]>([]);
  const [runs, updateRuns] = useState<CliTeamRunView[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState("");
  const [status, setStatus] = useState(stream.status);
  const requests = useCliRequests(stream);
  const mergeRequests = requests.merge;
  const currentRead = useRef<AbortController | null>(null);
  // List, tree, teams and cards are pushed separately. A late HTTP answer may fill in
  // sections that haven't arrived, but must not undo a newer push in any other section.
  const versions = useRef({ list: 0, tree: 0, teams: 0, requests: 0 });
  const setRuns = useCallback((change: SetStateAction<CliTeamRunView[]>) => {
    versions.current.teams++;
    updateRuns(change);
  }, []);
  const teams = useCliTeams(runs, setRuns);

  // A deletion during a disconnect arrives as an omission in the next snapshot, not a delta.
  useEffect(() => {
    if (loaded && !error) dropMissingTranscripts(stream, sessions);
  }, [loaded, error, stream, sessions]);

  const reload = useCallback(async () => {
    currentRead.current?.abort();
    const controller = new AbortController();
    currentRead.current = controller;
    const before = { ...versions.current };
    setError("");
    try {
      const snapshot = await fetchSnapshot(controller.signal);
      if (controller.signal.aborted) return;
      const now = versions.current;
      if (before.list === now.list) {
        setDevices(snapshot.devices);
        setSessions(snapshot.sessions);
      }
      if (before.requests === now.requests) mergeRequests(snapshot.requests ?? []);
      if (before.tree === now.tree) setTree(snapshot.workbench ?? []);
      setLoaded(true);
      if (before.teams === now.teams) {
        // A missing field, unlike an empty array, identifies an older Core.
        const teams = snapshot.teams ?? await fetchTeams(undefined, controller.signal).catch(() => null);
        if (teams && !controller.signal.aborted && before.teams === now.teams) updateRuns(teams);
      }
    } catch (cause) {
      if (controller.signal.aborted || before.list !== versions.current.list) return;
      setError(cliErrorText(cause, "读取失败"));
      setLoaded(true);
    } finally {
      if (currentRead.current === controller) currentRead.current = null;
    }
  }, [mergeRequests]);

  useEffect(() => {
    const off = stream.on((event) => {
      if (event.type === "status") {
        setStatus(event.status === "closed" && event.code === undefined ? "idle" : event.status);
        if (event.code === CLOSE_UNAUTHORIZED) window.dispatchEvent(new Event("nex-session-expired"));
        return;
      }
      if (event.type !== "message") return;
      const message = event.message;
      const revision = versions.current;
      if (message.type === "list") {
        revision.list++;
        revision.requests++;
        setDevices(message.devices);
        setSessions(message.sessions);
        setLoaded(true);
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
        if (message.devices) setDevices(message.devices);
      } else if (message.type === "workbench") {
        revision.tree++;
        setTree(parseWorkbenchRows(message.sessions));
      } else if (message.type === "cli.team") {
        const { runs, run } = message;
        if (runs) setRuns(runs);
        else if (run) setRuns((current) => mergeRun(current, run));
      } else if (message.type === "requests" || message.type === "request.resolved") {
        revision.requests++;
      }
    });
    const release = stream.subscribeList();
    void reload();
    return () => {
      currentRead.current?.abort();
      off();
      release();
      stream.stop();
    };
  }, [stream, reload, setRuns]);

  useEffect(() => {
    if (!active) {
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
  }, [active, stream, reload]);

  return { devices, sessions, setSessions, tree, teams, requests, loaded, error, setError, status, reload };
}
