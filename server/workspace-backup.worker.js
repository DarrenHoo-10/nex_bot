import { parentPort, workerData } from "node:worker_threads";
import { createWorkspaceBackupSnapshot } from "./workspace-backup.ts";
const { dataDir, options, jobId } = workerData;
try {
    // Same snapshot and cleanup implementation; never send password/options back.
    parentPort.postMessage({ result: await createWorkspaceBackupSnapshot(dataDir, options, jobId) });
}
catch (error) {
    parentPort.postMessage({ error: error instanceof Error ? error.message : "The workspace backup could not finish." });
}
