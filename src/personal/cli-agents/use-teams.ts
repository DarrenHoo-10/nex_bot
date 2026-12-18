import { useCallback, useMemo, type Dispatch, type SetStateAction } from "react";
import { cancelTeam, fetchTeams, pauseTeam, resumeTeam, retryTeamWorker, stopTeamWorker } from "./api";
import { indexTeams, type CliTeamRetryOptions, type CliTeamRunView, type TeamIndex } from "./team";

export interface UseCliTeamsResult {
  runs: readonly CliTeamRunView[];
  index: TeamIndex;
  refresh(): Promise<void>;
  pause(runId: string): Promise<void>;
  resume(runId: string): Promise<void>;
  cancel(runId: string): Promise<void>;
  stopWorker(runId: string, workerName: string): Promise<void>;
  retryWorker(runId: string, workerName: string, options?: CliTeamRetryOptions): Promise<void>;
}

export function mergeRun(current: readonly CliTeamRunView[], updated: CliTeamRunView): CliTeamRunView[] {
  const exists = current.some((run) => run.id === updated.id);
  return exists ? current.map((run) => (run.id === updated.id ? updated : run)) : [updated, ...current];
}

export function useCliTeams(runs: CliTeamRunView[], setRuns: Dispatch<SetStateAction<CliTeamRunView[]>>): UseCliTeamsResult {
  const refresh = useCallback(async () => {
    try {
      const next = await fetchTeams();
      setRuns(next);
    } catch {
      // Older Cores without /api/cli-agents/teams leave collaboration empty.
    }
  }, [setRuns]);

  const pause = useCallback(async (runId: string) => {
    const updated = await pauseTeam(runId);
    if (updated) setRuns((current) => mergeRun(current, updated));
    else await refresh();
  }, [refresh, setRuns]);

  const resume = useCallback(async (runId: string) => {
    const updated = await resumeTeam(runId);
    if (updated) setRuns((current) => mergeRun(current, updated));
    else await refresh();
  }, [refresh, setRuns]);

  const cancel = useCallback(async (runId: string) => {
    const updated = await cancelTeam(runId);
    if (updated) setRuns((current) => mergeRun(current, updated));
    else await refresh();
  }, [refresh, setRuns]);

  const stopWorker = useCallback(async (runId: string, workerName: string) => {
    const updated = await stopTeamWorker(runId, workerName);
    if (updated) setRuns((current) => mergeRun(current, updated));
    else await refresh();
  }, [refresh, setRuns]);

  const retryWorker = useCallback(async (runId: string, workerName: string, options?: CliTeamRetryOptions) => {
    const updated = await retryTeamWorker(runId, workerName, options);
    if (updated) setRuns((current) => mergeRun(current, updated));
    else await refresh();
  }, [refresh, setRuns]);

  const index = useMemo(() => indexTeams(runs), [runs]);
  return { runs, index, refresh, pause, resume, cancel, stopWorker, retryWorker };
}
