// New sessions started from the new-session dialog. The dialog closes at once:
// the session shows in the list and the pane with the user's first message while
// the computer builds the worktree and starts the CLI, and the message is sent as
// soon as the session exists. A failure stays on the row with a retry.
import { useCallback, useEffect, useRef, useState } from "react";
import { MAX_SEND_TEXT, utf8ByteLength, type CliEngine, type CliErrorCode, type CliPermissionMode, type CliPasteRange, type CliSessionKey, type CliSessionView } from "../../../shared/cli-agents";
import { CliApiError, cliErrorText, sendMessage, startSession, uploadAttachment } from "./api";
import type { LaunchChoice } from "./CliModelMenu";
import { attachmentPreview, attachmentReferences, saveApplied, saveLaunch, savePermission, type PickedFile } from "./composer-additions";
import { useReview } from "./WorkbenchReview";
import { isLaunchKey, LAUNCH_PREFIX } from "./launch-key";

export { isLaunchKey };

export interface LaunchRequest {
  deviceId: string;
  engine: CliEngine;
  accountId?: string;
  cwd: string;
  /** Main checkout for grouping the pending row, not the directory to launch in. */
  repoRoot?: string;
  /** a new worktree on this branch; absent runs in `cwd` itself */
  branch?: string;
  /** base branch to create the new worktree from (only with `branch`) */
  baseBranch?: string;
  /** optional user-defined display name for the new worktree (blank triggers a random name on Core) */
  worktreeName?: string;
  /** switch `cwd` to this local branch before launching (only without `branch`) */
  switchBranch?: string;
  /** what happens to uncommitted changes when that switch hits a dirty tree: discard them, or let git carry them over */
  switchDirty?: "discard" | "keep";
  /** create `switchBranch` via `git switch -c` inside `cwd` when it does not exist yet */
  switchCreate?: boolean;
  /** make `cwd` first: it did not exist when it was picked */
  createDir?: boolean;
  /** the first message; may be empty */
  message: string;
  /** preserve outer whitespace when `message` carries verbatim pasted-text cards (typed text is trimmed upstream) */
  preserveWhitespace?: boolean;
  pasteRanges?: CliPasteRange[];
  /** files picked in the message box: they go to the computer once the session runs, the message names them */
  files?: File[];
  /** the computer takes uploads (`attach`); without it only small text files go inline */
  attach?: boolean;
  choice: LaunchChoice;
  /** "ask": the CLI keeps its own permission prompts; absent: the computer's default (full access) */
  permissions?: CliPermissionMode;
}

export type LaunchPhase = "starting" | "sending" | "sent" | "failed";

export interface Launch extends LaunchRequest {
  id: string;
  /** the placeholder's key in the list until the real session shows up */
  key: CliSessionKey;
  createdAt: number;
  phase: LaunchPhase;
  error?: string;
  errorCode?: CliErrorCode;
  /** the started session */
  target?: CliSessionKey;
}

/** A first message the real session's pane shows until its transcript has it. */
export interface LaunchEcho { text: string; pasteRanges?: CliPasteRange[]; at: number; images?: readonly File[] }

/** Ids that make a retry the same request: the device reuses the worktree, Core the message. */
interface Attempt { requestId: string; clientMessageId: string; sendRequestId: string; files?: PickedFile[] }

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

function launchPreview(message: string, files: readonly File[], preserveWhitespace?: boolean) {
  if (!preserveWhitespace || !message) return attachmentPreview(message, files);
  const rest = attachmentPreview("", files);
  return { text: rest.text ? `${message}\n${rest.text}` : message, images: rest.images };
}

/** The list row a launch shows as until its session is listed. */
export function launchRow(launch: Launch): CliSessionView {
  const title = launch.message.trim().split("\n")[0]?.slice(0, 80) ?? "";
  return {
    key: launch.key,
    deviceId: launch.deviceId,
    engine: launch.engine,
    nativeId: launch.key.split(":")[2] ?? launch.id,
    configDir: "",
    cwd: launch.cwd,
    repoRoot: launch.repoRoot,
    title: title || "新会话",
    ...(launch.branch || launch.switchBranch ? { gitBranch: launch.branch || launch.switchBranch } : {}),
    ...(launch.permissions ? { permissions: launch.permissions } : {}),
    ...(launch.accountId ? { accountId: launch.accountId } : {}),
    state: launch.phase === "failed" ? "stopped" : "running",
    createdAt: launch.createdAt,
    lastActivityAt: launch.createdAt,
    hidden: false,
    online: true,
  };
}

/** How far a launch got, where the session's own state would show. */
export function launchStatus(launch: Launch): string | undefined {
  if (launch.phase === "failed") return launch.target ? "发送失败" : "未启动";
  if (launch.phase === "starting") return "正在启动";
  if (launch.engine === "codex") return undefined;
  return launch.phase === "sending" ? "正在发送" : "等待会话同步";
}

/** What `git worktree add -b` and the device accept as a new branch name. */
export const BRANCH_RE = /^[a-zA-Z0-9][a-zA-Z0-9._/-]*$/;
export function branchProblem(branch: string): string | null {
  const name = branch.trim();
  if (!name) return "需要分支名称";
  if (name.length > 120 || !BRANCH_RE.test(name) || name.includes("..") || name.includes("//") || name.endsWith("/") || name.endsWith(".") || name.endsWith(".lock")) return "分支名称不合法";
  return null;
}

/** The branch a new worktree gets unless the user names one: `nexagent/` and six random characters. */
export function randomBranch(): string {
  const alphabet = "abcdefghijklmnopqrstuvwxyz0123456789";
  return "nexagent/" + Array.from(crypto.getRandomValues(new Uint8Array(6)), (byte) => alphabet[byte % alphabet.length]).join("");
}

export function useLaunches(sessions: readonly CliSessionView[], onSettled?: () => void, hasPendingRequest?: (key: CliSessionKey) => boolean) {
  const review = useReview();
  const [launches, setLaunches] = useState<Launch[]>([]);
  const attempts = useRef(new Map<string, Attempt>());
  const running = useRef(new Set<string>());
  const echoes = useRef(new Map<CliSessionKey, LaunchEcho>());
  const settled = useRef(onSettled);
  settled.current = onSettled;
  const pendingRequest = useRef(hasPendingRequest);
  pendingRequest.current = hasPendingRequest;
  const listedRef = useRef(new Set<CliSessionKey>());
  listedRef.current = new Set(sessions.map((session) => session.key));

  const patch = useCallback((id: string, delta: Partial<Launch>) => {
    setLaunches((current) => current.map((launch) => (launch.id === id ? { ...launch, ...delta } : launch)));
  }, []);

  const run = useCallback(async (launch: Launch) => {
    if (running.current.has(launch.id)) return;
    running.current.add(launch.id);
    let attempt = attempts.current.get(launch.id);
    if (!attempt) attempts.current.set(launch.id, (attempt = { requestId: crypto.randomUUID(), clientMessageId: crypto.randomUUID(), sendRequestId: crypto.randomUUID() }));
    let target = launch.target;
    try {
      const files = launch.files ?? [];
      const message = launch.preserveWhitespace ? launch.message : launch.message.trim();
      if (message.length > MAX_SEND_TEXT || utf8ByteLength(message) > MAX_SEND_TEXT) {
        throw new Error("内容太长");
      }
      if (!target) {
        patch(launch.id, { phase: "starting", error: undefined, errorCode: undefined });
        const options = {
          ...(launch.choice.model ? { model: launch.choice.model } : {}),
          ...(launch.choice.effort ? { effort: launch.choice.effort } : {}),
          ...(launch.permissions ? { permissions: launch.permissions } : {}),
          ...(launch.accountId ? { accountId: launch.accountId } : {}),
        };
        if (review && launch.branch) {
          target = await review.run("worktree-start", review.initial, { deviceId: launch.deviceId, engine: launch.engine, cwd: launch.cwd, branch: launch.branch, requestId: attempt.requestId });
          if (!target) throw new Error("未取得新会话");
        } else {
          target = (await startSession(
            launch.deviceId,
            launch.engine,
            launch.cwd,
            launch.branch
              ? {
                  worktreeBranch: launch.branch,
                  ...(launch.baseBranch ? { worktreeBaseBranch: launch.baseBranch } : {}),
                  ...(launch.worktreeName ? { worktreeName: launch.worktreeName } : {}),
                  requestId: attempt.requestId,
                  ...options,
                }
              : {
                  ...(launch.createDir ? { createDir: true } : {}),
                  ...(launch.switchBranch
                    ? {
                        branch: launch.switchBranch,
                        ...(launch.switchDirty ? { branchDirty: launch.switchDirty } : {}),
                        ...(launch.switchCreate ? { branchCreate: true } : {}),
                      }
                    : {}),
                  ...options,
                },
          )).key;
        }
        // the composer of the new session keeps the model, effort and permission mode it started with
        saveLaunch(target, launch.choice);
        // ...and its CLI already runs with them: the first message must not type them again
        saveApplied(target, launch.choice);
        if (launch.permissions) savePermission(target, { mode: launch.permissions, pending: false });
        patch(launch.id, { target });
        settled.current?.();
      }
      if (message || files.length) {
        patch(launch.id, { phase: "sending", error: undefined, errorCode: undefined });
        echoes.current.set(target, { ...launchPreview(message, files, launch.preserveWhitespace), at: launch.createdAt, pasteRanges: launch.pasteRanges });
        const key = target;
        const upload = launch.attach ? (file: File) => uploadAttachment(key, file) : false;
        if (!attempt.files) attempt.files = files.map((file) => ({ id: crypto.randomUUID(), file }));
        for (let tries = 0, promptWaits = 0; ; ) {
          try {
            // the session must be listed on the computer before files can go next to it
            const references = await attachmentReferences(attempt.files, key, upload);
            const text = [message, ...references].filter(Boolean).join("\n\n");
            if (text.length > MAX_SEND_TEXT || utf8ByteLength(text) > MAX_SEND_TEXT) {
              throw new Error("消息和附件内容超过可发送长度");
            }
            if (!echoes.current.get(key)?.images?.length) echoes.current.set(key, { text, at: launch.createdAt, pasteRanges: launch.pasteRanges });
            const outcome = await sendMessage(key, text, { delivery: "send", clientMessageId: attempt.clientMessageId, requestId: attempt.sendRequestId, pasteRanges: launch.pasteRanges });
            // A held or failed entry already lives in the queue; show it there, not as an accepted first turn.
            if (outcome.queued) echoes.current.delete(key);
            break;
          } catch (cause) {
            // the computer lists a just-started session once the CLI is up; while a startup approval
            // card (e.g. workspace trust) is open, keep waiting instead of burning through retries
            if (cause instanceof CliApiError && cause.code === "not_found") {
              if (pendingRequest.current?.(key)) {
                if (promptWaits < 1200) { promptWaits++; await wait(500); continue; }
              } else if (tries < 60) {
                tries++;
                await wait(500);
                continue;
              }
            }
            throw cause;
          }
        }
      }
      patch(launch.id, { phase: "sent" });
      settled.current?.();
    } catch (cause) {
      const errorCode = cause instanceof CliApiError ? cause.code : undefined;
      if (target) echoes.current.delete(target);
      patch(launch.id, { phase: "failed", errorCode, error: target ? cliErrorText(cause, "消息没有发出") : cliErrorText(cause, "没能启动") });
    } finally {
      running.current.delete(launch.id);
    }
  }, [patch, review]);

  const launch = useCallback((request: LaunchRequest): Launch => {
    const id = crypto.randomUUID();
    const entry: Launch = { ...request, id, key: `${request.deviceId}:${request.engine}:${LAUNCH_PREFIX}${id.slice(0, 8)}` as CliSessionKey, createdAt: Date.now(), phase: "starting" };
    setLaunches((current) => [entry, ...current]);
    // the session's pane opens at once with the first message and the model it starts with
    const initialMessage = request.preserveWhitespace ? request.message : request.message.trim();
    const first = launchPreview(initialMessage, request.files ?? [], request.preserveWhitespace);
    if ((first.text || first.images.length) && initialMessage.length <= MAX_SEND_TEXT && utf8ByteLength(initialMessage) <= MAX_SEND_TEXT) {
      echoes.current.set(entry.key, { ...first, at: entry.createdAt, pasteRanges: request.pasteRanges });
    }
    saveLaunch(entry.key, request.choice);
    void run(entry);
    return entry;
  }, [run]);

  const retry = useCallback((id: string) => {
    const entry = launches.find((launch) => launch.id === id);
    if (!entry) return;
    // If the previous attempt never showed up on the device, start a fresh session instead of resending to a missing target.
    if (entry.target && entry.errorCode === "not_found" && !listedRef.current.has(entry.target) && !pendingRequest.current?.(entry.target)) {
      const attempt = attempts.current.get(id);
      if (attempt) {
        if (!entry.branch) attempt.requestId = crypto.randomUUID();
        attempt.clientMessageId = crypto.randomUUID();
        attempt.sendRequestId = crypto.randomUUID();
      }
      const fresh: Launch = { ...entry, target: undefined, error: undefined, errorCode: undefined };
      patch(id, { target: undefined, error: undefined, errorCode: undefined });
      void run(fresh);
      return;
    }
    void run(entry);
  }, [launches, patch, run]);

  const dismiss = useCallback((id: string) => {
    if (running.current.has(id)) return;
    attempts.current.delete(id);
    const entry = launches.find((launch) => launch.id === id);
    if (entry) echoes.current.delete(entry.key);
    setLaunches((current) => current.filter((launch) => launch.id !== id));
  }, [launches]);

  // a launch whose session is listed and whose message went out is done: the real row takes over
  const listed = new Set(sessions.map((session) => session.key));
  const done = launches.filter((entry) => entry.target && listed.has(entry.target) && entry.phase === "sent");
  useEffect(() => {
    if (!done.length) return;
    const ids = new Set(done.map((entry) => entry.id));
    for (const id of ids) attempts.current.delete(id);
    for (const entry of done) echoes.current.delete(entry.key);
    setLaunches((current) => current.filter((entry) => !ids.has(entry.id)));
  }, [done.map((entry) => entry.id).join()]); // eslint-disable-line react-hooks/exhaustive-deps

  const clearEcho = useCallback((key: CliSessionKey) => {
    echoes.current.delete(key);
  }, []);

  const echo = useCallback((key: CliSessionKey) => echoes.current.get(key), []);

  return { launches, launch, retry, dismiss, done, echo, clearEcho };
}
