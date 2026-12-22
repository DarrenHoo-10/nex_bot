import { closeSync, constants, fstatSync, lstatSync, openSync, readFileSync } from "node:fs";
import path from "node:path";
import { strictSameProcessStart } from "./cli-agents-node/ownership.ts";
import type { PeerIdentity } from "./daemon-ipc.ts";
import { HANDOFF_JOURNAL_FILENAME } from "./update-coordinator.ts";

interface MacCandidate {
  profileDir: string;
  appVersion: string;
  nodePath: string;
  pid: number;
  createTime: string;
  parentPid: number;
  parentCreateTime: string;
}

const handoffIdPattern = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

/** Swift omits nil fields and records both process identities, unlike the Windows journal. */
function readSwiftJournal(profileDir: string, uid: number): Record<string, unknown> | null {
  const base = path.dirname(profileDir);
  const dir = path.join(base, "handoff");
  for (const entry of [base, dir]) {
    const stat = lstatSync(entry);
    if (!stat.isDirectory() || stat.uid !== uid || (stat.mode & 0o022) !== 0) return null;
  }
  const fd = openSync(path.join(dir, HANDOFF_JOURNAL_FILENAME), constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    const stat = fstatSync(fd);
    if (!stat.isFile() || stat.uid !== uid || (stat.mode & 0o022) !== 0 || stat.size > 1024 * 1024) return null;
    return JSON.parse(readFileSync(fd, "utf8"));
  } finally {
    closeSync(fd);
  }
}

/**
 * RENAME_SWAP moves the running GUI to the old bundle before it spawns us.
 * Re-read the atomically published journal on each connection: the candidate
 * PID is persisted after spawn, and this exception must expire at settlement.
 * The caller has already checked the socket UID, signature, team and bundle ID.
 */
export function matchesMacHandoffProbe(peer: PeerIdentity, candidate: MacCandidate): boolean {
  if (peer.pid !== candidate.parentPid || peer.uid === undefined || !peer.executablePath) return false;
  try {
    const journal = readSwiftJournal(candidate.profileDir, peer.uid);
    if (
      journal?.version !== 1 || journal.kind !== "update_handoff" || journal.phase !== "verifying_candidates" ||
      typeof journal.handoffId !== "string" || !handoffIdPattern.test(journal.handoffId) ||
      journal.coordinatorPid !== peer.pid ||
      strictSameProcessStart(journal.coordinatorCreateTime, candidate.parentCreateTime) !== "match" ||
      journal.targetVersion !== candidate.appVersion || !Array.isArray(journal.profiles)
    ) return false;

    const install = path.resolve(candidate.nodePath, "../../../..");
    const previous = path.join(path.dirname(install), `.NexBot-update-${journal.handoffId}.app`);
    if (
      candidate.nodePath !== path.join(install, "Contents/Resources/Executor/node") ||
      journal.installDir !== install || journal.authorizedCandidatePath !== install ||
      journal.previousVersionPath !== previous ||
      peer.executablePath !== path.join(previous, "Contents/MacOS/NexBot")
    ) return false;

    // Another profile may already be stop_preempted. Only this profile can authorize its probe.
    const profiles = journal.profiles.filter((p) => p?.profileDir === candidate.profileDir);
    const profile = profiles[0];
    return profiles.length === 1 && profile.phase === "launching_candidate" &&
      profile.wasActiveBeforeHandoff === true && profile.candidateDaemonLaunchPending === false &&
      profile.candidateDaemonPid === candidate.pid &&
      strictSameProcessStart(profile.candidateDaemonCreateTime, candidate.createTime) === "match";
  } catch {
    return false;
  }
}
