import { useEffect, useRef } from "react";
import type { CliSessionKey, CliSessionView } from "../../../shared/cli-agents";
import { isWorkerWorking, type CliTeamRunView } from "../../../shared/cli-team";

export interface RunningSession { key: CliSessionKey; title: string; done: number; total: number }
/** What the phone's bottom bar may show when nothing waits for an answer. */
export interface AgentActivity {
  running: readonly RunningSession[];
  /** The latest session that stopped while you were elsewhere. */
  result?: { key: CliSessionKey; title: string; failed: boolean; at: number };
}

/** Publishes running sessions and fresh results. A lead counts as running while its workers are. */
export function useAgentActivity({ enabled, sessions, runByLead, isWorker, viewing, titleOf, failed, publish }: {
  enabled: boolean;
  sessions: readonly CliSessionView[];
  runByLead: ReadonlyMap<CliSessionKey, CliTeamRunView>;
  isWorker(key: CliSessionKey): boolean;
  viewing: CliSessionKey | null;
  titleOf(key: CliSessionKey): string;
  failed(key: CliSessionKey): boolean;
  publish?(activity: AgentActivity): void;
}) {
  const before = useRef<ReadonlySet<CliSessionKey>>(undefined), sent = useRef(""), result = useRef<AgentActivity["result"]>(undefined);
  useEffect(() => {
    if (!enabled || !publish) { before.current = undefined; return; }
    const running: RunningSession[] = [];
    for (const session of sessions) {
      if (session.archived || session.hidden || isWorker(session.key)) continue;
      const workers = runByLead.get(session.key)?.workers ?? [];
      if (session.state !== "running" && !workers.some(worker => isWorkerWorking(worker.status))) continue;
      running.push({ key: session.key, title: titleOf(session.key), done: workers.filter(worker => worker.status === "reported").length, total: workers.length });
    }
    const now = new Set(running.map(item => item.key)), last = before.current;
    before.current = now;
    if (last) for (const session of sessions) {
      // A session that stopped to ask something is already in the waiting queue.
      if (!last.has(session.key) || now.has(session.key) || session.state !== "idle" || session.key === viewing) continue;
      result.current = { key: session.key, title: titleOf(session.key), failed: failed(session.key), at: Date.now() };
    }
    const signature = JSON.stringify([running, result.current]);
    if (signature === sent.current) return;
    sent.current = signature;
    publish({ running, result: result.current });
  });
}
