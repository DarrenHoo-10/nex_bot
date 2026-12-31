import { ChevronRight } from "lucide-react";
import { cliPermissionLabel, type CliDeviceView } from "../../../shared/cli-agents";
import { reviewState } from "../review-phase";
import {
  isWorkerLive,
  remoteWorkerDeviceLabel,
  TEAM_RUN_STATUS_LABEL,
  TEAM_WORKER_STATUS_LABEL,
  type CliTeamRunView,
  type CliTeamWorkerView,
} from "./team";

/** Finished runs have no verified transcript boundaries. Render only their own deliveries. */
function WorkerReport({ run, worker, remoteDeviceName }: {
  run: CliTeamRunView;
  worker: CliTeamWorkerView;
  remoteDeviceName?: string;
}) {
  const failed = worker.status === "failed";
  const accepted = worker.phase === "accepted" && !failed;
  const tone = failed ? "failed" : accepted || worker.status === "reported" ? "reported" : "stopped";
  const status = (accepted ? reviewState(worker)?.label : undefined)
    ?? (isWorkerLive(worker.status) ? TEAM_RUN_STATUS_LABEL[run.status] : TEAM_WORKER_STATUS_LABEL[worker.status]);
  const report = worker.summary || (failed ? (worker.sessionKey ? "已失败" : "启动失败") : undefined);
  return (
    <div className="na-team-worker-item na-team-report" data-tone={tone}>
      <div className="na-team-worker-top">
        <strong title={worker.title}>{worker.title}</strong>
        <span className="na-team-status" data-tone={tone}>{status}</span>
      </div>
      <div className="na-team-worker-meta">
        <code>{worker.name}</code>
        {worker.role && <span>· {worker.role}</span>}
        <span>· {cliPermissionLabel(worker.engine, worker.permissions)}</span>
        {remoteDeviceName && <><span>·</span><span className="na-team-worker-device">{remoteDeviceName}</span></>}
        {worker.findingsCount ? <span>· {worker.findingsCount} 个问题</span> : null}
      </div>
      {report && <p className="na-team-history-summary">{report}</p>}
      {worker.reviewIssues?.map((issue, i) => (
        <p key={i} className="na-team-history-summary">{issue.severity.toUpperCase()} · {issue.issue}</p>
      ))}
    </div>
  );
}

export function TeamHistory({ runs, deviceById, fallbackLeadDeviceId, indent }: {
  runs: readonly CliTeamRunView[];
  deviceById: ReadonlyMap<string, Pick<CliDeviceView, "id" | "name">>;
  fallbackLeadDeviceId?: string;
  indent?: number;
}) {
  return (
    <div className="na-team-history-runs" style={{ marginInlineStart: indent }}>
      {runs.map(run => (
        <details className="na-team-history-run" key={run.id}>
          <summary className="na-team-history-run-head">
            <ChevronRight size={13} className="na-team-history-run-chevron" aria-hidden="true" />
            <strong title={run.title}>{run.title}</strong>
            {run.workers.length > 0 && <small className="na-team-history-run-count">{run.workers.length} 人</small>}
            <span className="na-team-status" data-tone={run.status === "finished" ? "reported" : "stopped"}>
              {TEAM_RUN_STATUS_LABEL[run.status]}
            </span>
          </summary>
          <div className="na-team-history-run-body">
            {run.summary?.trim() && <p className="na-team-history-summary">{run.summary}</p>}
            {run.workers.length > 0 && <div className="na-team-worker-list">
              {run.workers.map(worker => (
                <WorkerReport
                  key={worker.id}
                  run={run}
                  worker={worker}
                  remoteDeviceName={remoteWorkerDeviceLabel(worker, run.leadKey, deviceById, fallbackLeadDeviceId)}
                />
              ))}
            </div>}
          </div>
        </details>
      ))}
    </div>
  );
}
