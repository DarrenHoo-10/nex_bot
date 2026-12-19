// Assistant broker tools for Agent sessions: cli.list, cli.read, cli.start,
// cli.send, cli.interrupt, cli.review and cli.approve. The bot is the actor, so the
// same device checks, operation records and audit rows as the web client apply.
// The dispatches a titled cli.send opens are kept in bot-links.ts; every Agent may drive every session.
import { createHash } from "node:crypto";
import { CLI_ENGINES, CLI_ERROR_TEXT, MAX_SEND_TEXT, isCliEffort, utf8ByteLength, type CliEngine, type CliItem, type CliLaunchOptions } from "../../../shared/cli-agents.ts";
import { emptyDispatchDefaults, isDispatchConfigEmpty, resolveDispatchCandidates } from "../../../shared/cli-dispatch.ts";
import type { Row } from "../store.ts";
import { hasDotSegment, normalizeCwd, WAITING_SESSION_ERROR, type BotLinks } from "./bot-links.ts";
import type { CliDispatchDefaultsStore } from "./dispatch-defaults.ts";
import { INPUT_GUARD_ABORTED_MESSAGE, type CliInputGuard } from "./attention.ts";
import { AUTOMATION_PAUSED_ERROR, CliOpError, type CliAgentHub } from "./hub.ts";
import { prependBotSenderHeader } from "./sender-label.ts";
import { isCliToolAction, validateCliToolArgs } from "./tool-args.ts";

export { CLI_TOOL_ACTIONS, cliToolDevice, isCliToolAction, validateCliToolArgs, type CliToolAction } from "./tool-args.ts";

/** What the assistant gets back from one cli.read, in characters. */
export const READ_TEXT_MAX = 2000;
export const READ_TOOL_MAX = 400;
export const READ_TOTAL_MAX = 24_000;
export const LIST_MAX = 40;

function cut(value: string, max: number): { text: string; cut: boolean } {
  if (value.length <= max) return { text: value, cut: false };
  let end = max;
  const code = value.charCodeAt(end - 1);
  if (code >= 0xd800 && code <= 0xdbff) end -= 1;
  return { text: value.slice(0, end), cut: true };
}

/** One page of a transcript for a model: no thinking, bounded text, bounded total. */
export function readView(page: { items: CliItem[]; more: boolean }) {
  const out: Array<Record<string, unknown>> = [];
  for (const item of page.items) {
    if (item.kind === "thinking") continue;
    if (item.kind === "turn") { out.push({ id: item.id, kind: "turn", phase: item.phase }); continue; }
    if (item.kind === "tool") {
      const input = cut(item.input, READ_TOOL_MAX), output = cut(item.output ?? "", READ_TOOL_MAX);
      out.push({ id: item.id, kind: "tool", name: item.name, status: item.status, input: input.text, ...(item.output ? { output: output.text } : {}), ...(input.cut || output.cut ? { truncated: true } : {}) });
      continue;
    }
    const body = cut(item.text, READ_TEXT_MAX);
    out.push({ id: item.id, kind: item.kind, text: body.text, ...(body.cut ? { truncated: true } : {}), ...(item.kind === "notice" ? { level: item.level } : {}) });
  }
  // keep the newest; the oldest give way when the page is too big
  let total = 0, keep = out.length;
  for (let index = out.length - 1; index >= 0; index -= 1) {
    total += JSON.stringify(out[index]).length;
    if (total > READ_TOTAL_MAX) break;
    keep = index;
  }
  const items = out.slice(keep);
  const droppedByTotal = keep > 0;
  const first = page.items.find((item) => item.id === items[0]?.id) ?? page.items[0];
  const more = page.more || droppedByTotal;
  return { items, more, ...(more && first ? { before: first.id } : {}), ...(droppedByTotal ? { truncated: true } : {}) };
}

export interface CliToolStore {
  audit(action: string, targetType: string, targetId: string, detail: Record<string, unknown>): unknown;
  get?(sql: string, ...params: unknown[]): Row | undefined;
}

const WORKTREE_REQUEST_ID_RE = /^[A-Za-z0-9-]{8,64}$/;

/** Deterministic requestId derived from the tool call id, matching DeviceGit.worktree's /^[A-Za-z0-9-]{8,64}$/. */
export function cliWorktreeRequestId(callId: string): string {
  const trimmed = callId.trim();
  if (WORKTREE_REQUEST_ID_RE.test(trimmed)) return trimmed;
  return `cli-${createHash("sha256").update(trimmed).digest("hex").slice(0, 24)}`;
}

function branchSlug(value: string): string {
  const clean = value.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 24);
  return clean || "work";
}

/** Deterministic default branch `bot/<slug>-<6>` so retries with the same call id keep the same startWorktree fingerprint. */
function defaultWorktreeBranch(store: CliToolStore, call: Row, requestId: string): string {
  let label = "";
  const conversationId = typeof call.conversation_id === "string" ? call.conversation_id : "";
  const taskId = typeof call.task_id === "string" ? call.task_id : "";
  if (store.get) {
    if (conversationId) {
      const job = store.get("SELECT title FROM agent_jobs WHERE conversation_id=?", conversationId);
      if (typeof job?.title === "string" && job.title.trim()) label = job.title.trim();
    }
    if (!label && taskId) {
      const task = store.get("SELECT objective FROM tasks WHERE id=?", taskId);
      if (typeof task?.objective === "string" && task.objective.trim()) label = task.objective.trim();
    }
  }
  const suffix = createHash("sha256").update(requestId).digest("hex").slice(0, 6);
  return `bot/${branchSlug(label)}-${suffix}`;
}

function failure(error: unknown, mutating: boolean) {
  if (error instanceof CliOpError) {
    const hint = error.code === "unknown" && mutating ? "，操作可能已经生效，不要重发，先用 cli.read 查看" : "";
    const own = error.message.trim();
    const message = error.code !== "unknown" && own && own !== error.code ? own : CLI_ERROR_TEXT[error.code];
    return { error: message + hint, code: error.code };
  }
  throw error;
}

/** The executor the runtime calls for an approved (or never dangerous) cli.* call. */
export function cliToolExecutor(hub: CliAgentHub, store: CliToolStore, links?: BotLinks, guard?: CliInputGuard, defaults?: CliDispatchDefaultsStore) {
  return async (call: Row, args: Record<string, unknown>): Promise<unknown> => {
    const action = String(call.tool_name);
    if (!isCliToolAction(action)) throw new Error("能力尚未配置");
    validateCliToolArgs(action, args);
    const botId = String(call.bot_id);
    const actor = `bot:${botId}`;
    const detail = { botId, toolCallId: String(call.id) };
    const assertNotPaused = () => {
      if (hub.automationPaused?.()) throw new CliOpError("paused", AUTOMATION_PAUSED_ERROR);
    };
    const labelBotBody = (raw: string): string => {
      const botRow = store.get?.("SELECT name FROM bots WHERE id=?", botId);
      const botName = typeof botRow?.name === "string" && botRow.name.trim() ? botRow.name.trim() : botId;
      const labeled = prependBotSenderHeader(botName, raw);
      if (utf8ByteLength(labeled) > MAX_SEND_TEXT) throw new CliOpError("too_large");
      return labeled;
    };
    try {
      if (action === "cli.list") {
        const { devices, sessions } = hub.list();
        const only = typeof args.deviceId === "string" ? args.deviceId : undefined;
        const visible = sessions.filter((session) => !session.hidden && (!only || session.deviceId === only));
        // Every Agent sees every session, with the open dispatch on it (who sent it) if any.
        const entries = links ? links.listFor(visible) : visible.map((session) => ({ session, dispatch: undefined }));
        const allDefaults = defaults?.get();
        const activeDefaults = allDefaults
          ? (allDefaults.bots[botId] && !isDispatchConfigEmpty(allDefaults.bots[botId]) ? allDefaults.bots[botId] : allDefaults.global)
          : null;
        return {
          devices: devices.filter((device) => !only || device.id === only).map((device) => ({ id: device.id, name: device.name, online: device.online, engines: device.cliAgents?.engines ?? [] })),
          ...(activeDefaults && !isDispatchConfigEmpty(activeDefaults) ? { defaults: activeDefaults } : {}),
          sessions: entries.slice(0, LIST_MAX).map(({ session, dispatch }) => ({
            key: session.key, deviceId: session.deviceId, engine: session.engine, title: cut(session.title, 120).text, cwd: session.cwd,
            state: session.state, ...(session.waitingFor ? { waitingFor: cut(session.waitingFor, 200).text } : {}), ...(session.liveIn ? { liveIn: session.liveIn } : {}),
            online: session.online, lastActivityAt: session.lastActivityAt,
            ...(dispatch ? { dispatch: { ...dispatch, title: cut(dispatch.title, 120).text } } : {}),
          })),
          total: entries.length,
        };
      }
      if (action === "cli.read") {
        const key = String(args.key);
        if (!hub.session(key)) throw new CliOpError("not_found");
        return readView(await hub.items(actor, key, typeof args.before === "string" ? args.before : undefined));
      }
      if (action === "cli.start") {
        assertNotPaused();
        const rawCwd = String(args.cwd);
        if (hasDotSegment(rawCwd)) throw new Error("目录不能包含 . 或 .. 段");
        const cwd = normalizeCwd(rawCwd);
        const candidates = resolveDispatchCandidates(defaults?.get() ?? emptyDispatchDefaults(), botId, {
          ...(typeof args.deviceId === "string" && args.deviceId.trim() ? { deviceId: args.deviceId.trim() } : {}),
          ...(args.engine !== undefined ? { engine: args.engine as CliEngine } : {}),
          ...(typeof args.model === "string" ? { model: args.model.trim() } : {}),
          ...(typeof args.effort === "string" ? { effort: args.effort.trim() } : {}),
        });
        const knownDevices = hub.list().devices;
        const reasons: string[] = [];
        for (const cand of candidates) {
          if (!cand.engine) {
            reasons.push(`未配置默认 Harness，请显式指定 engine（${CLI_ENGINES.join(" / ")}）`);
            continue;
          }
          if (!cand.deviceId) {
            reasons.push("未配置默认设备，请显式指定 deviceId");
            continue;
          }
          const engine = cand.engine;
          const deviceId = cand.deviceId;
          if (cand.effort && !isCliEffort(engine, cand.effort)) {
            reasons.push(`${engine} 不支持思考强度：${cand.effort}`);
            continue;
          }
          const device = knownDevices.find((entry) => entry.id === deviceId);
          if (device && device.online === false) {
            reasons.push(`${device.name || deviceId} 当前离线`);
            continue;
          }
          const supported = device?.cliAgents?.engines;
          if (supported && !supported.includes(engine)) {
            reasons.push(`${device?.name || deviceId} 未安装 ${engine}（已支持：${supported.length ? supported.join(" / ") : "无"}）`);
            continue;
          }
          const launch: CliLaunchOptions = {
            ...(cand.model ? { model: cand.model } : {}),
            ...(cand.effort ? { effort: cand.effort } : {}),
            ...(hub.supportsPermission(deviceId, "full") ? { permissions: "full" } : {}),
          };
          const fallbackMeta = cand.isFallback && reasons[0] ? { usedFallback: true, fallbackReason: reasons[0] } : {};
          try {
            if (args.worktree === true) {
              const baseBranch = typeof args.baseBranch === "string" ? args.baseBranch : undefined;
              if (baseBranch) hub.requireFeature(deviceId, "gitBranch");
              const baseReqId = String(call.id ?? "");
              const requestId = cliWorktreeRequestId(cand.isFallback ? `${baseReqId}-fb` : baseReqId);
              const branch = typeof args.branch === "string" ? args.branch : defaultWorktreeBranch(store, call, requestId);
              store.audit("cli.start", "device", deviceId, { ...detail, engine, cwd, worktree: branch, ...(baseBranch ? { baseBranch } : {}), ...(cand.model ? { model: cand.model } : {}), ...(cand.effort ? { effort: cand.effort } : {}), ...(launch.permissions ? { permissions: launch.permissions } : {}), ...fallbackMeta });
              const started = await hub.startWorktree(actor, deviceId, engine, cwd, branch, requestId, launch, baseBranch);
              links?.recordBotActivity(call, started.key);
              return { started: true, key: started.key, deviceId, engine, ...(started.cwd ? { cwd: started.cwd } : {}), branch, ...fallbackMeta };
            }
            store.audit("cli.start", "device", deviceId, { ...detail, engine, cwd, ...(cand.model ? { model: cand.model } : {}), ...(cand.effort ? { effort: cand.effort } : {}), ...(launch.permissions ? { permissions: launch.permissions } : {}), ...fallbackMeta });
            const started = await hub.start(actor, deviceId, engine, cwd, undefined, launch);
            links?.recordBotActivity(call, started.key);
            return { started: true, key: started.key, deviceId, engine, ...(started.cwd ? { cwd: started.cwd } : {}), ...fallbackMeta };
          } catch (error) {
            // Never launch a fallback when the primary attempt's outcome is unknown (risk of duplicate sessions).
            if (error instanceof CliOpError && error.code === "unknown") throw error;
            if (!cand.isFallback && candidates.length > 1) {
              const msg = error instanceof CliOpError ? (error.message.trim() || CLI_ERROR_TEXT[error.code]) : (error instanceof Error ? error.message : String(error));
              reasons.push(msg);
              continue;
            }
            if (cand.isFallback && reasons.length) {
              const msg = error instanceof CliOpError ? (error.message.trim() || CLI_ERROR_TEXT[error.code]) : (error instanceof Error ? error.message : String(error));
              throw new Error(`首选失败（${reasons[0]}），备选也失败（${msg}）`);
            }
            throw error;
          }
        }
        if (reasons.length > 1) throw new Error(`首选失败（${reasons[0]}），备选也失败（${reasons[1]}）`);
        throw new Error(reasons[0] || "无法启动 NexAgent 会话");
      }
      const key = String(args.key);
      if (action === "cli.approve") {
        if (!links) throw new Error("能力尚未配置");
        return await links.approve(call, args);
      }
      const isTaskStopped = (): boolean => {
        const taskId = typeof call.task_id === "string" && call.task_id ? call.task_id : "";
        if (!taskId || !store.get) return false;
        const task = store.get("SELECT status, ended_at FROM tasks WHERE id=?", taskId);
        if (!task) return false;
        // running / awaiting_approval (another call of the same turn waits) keep this call alive; anything else
        // (cancelling, paused after a crash, queued for a re-run, needs_reconciliation, ended) gives it up.
        if (task.ended_at !== null || (task.status !== "running" && task.status !== "awaiting_approval")) return true;
        // A paused or re-run task gives this call up: only a call still executing may go on to send.
        const own = typeof call.id === "string" ? store.get("SELECT status FROM tool_calls WHERE id=?", call.id) : undefined;
        return own !== undefined && own.status !== "executing";
      };
      const assertCanSend = () => {
        assertNotPaused();
        if (isTaskStopped()) throw new Error(INPUT_GUARD_ABORTED_MESSAGE);
        if (links?.hasHeldApprovalFor(key)) {
          throw new Error("该会话有待你审核的权限审批请求，请先调用 cli.approve 处理后再继续");
        }
        if (hub.session(key)?.state === "waiting" || hub.requests(key, { includeHidden: true }).length) {
          throw new Error(WAITING_SESSION_ERROR);
        }
      };
      // Wait out the user's typing before a dispatch is opened or moved: its base turn is read when it is written,
      // so a turn the user finishes during the wait is never taken for the Bot's result.
      if (action === "cli.review") {
        if (!links) throw new Error("能力尚未配置");
        const verdict = String(args.verdict);
        if (verdict === "rework") {
          assertCanSend();
          await guard?.wait(key, { shouldAbort: isTaskStopped });
          assertCanSend();
        }
        const reviewed = await links.review(call, args, (body) => hub.send(actor, key, labelBotBody(body)));
        store.audit("cli.review", "cli_session", key, { ...detail, verdict, ...(typeof args.text === "string" ? { length: args.text.length } : {}) });
        return reviewed;
      }
      if (action === "cli.send") {
        assertCanSend();
        const body = String(args.text);
        await guard?.wait(key, { shouldAbort: isTaskStopped });
        assertCanSend();
        let gitBase: string | undefined;
        if (links && args.title) {
          gitBase = await links.gitBaseline(key);
          // Typing, a permission request or a workspace pause may have started during the device read.
          assertCanSend();
          await guard?.wait(key, { shouldAbort: isTaskStopped });
          assertCanSend();
        }
        const delivered = labelBotBody(body);
        const auditSend = () => {
          // length only: what the assistant typed into the session is never stored in the audit log
          store.audit("cli.send", "cli_session", key, { ...detail, length: body.length, ...(typeof args.title === "string" ? { dispatch: true } : {}) });
        };
        if (links) return await links.send(call, key, args, () => { auditSend(); return hub.send(actor, key, delivered); }, gitBase);
        auditSend();
        await hub.send(actor, key, delivered);
        return { sent: true, key };
      }
      store.audit("cli.interrupt", "cli_session", key, detail);
      await hub.interrupt(actor, key);
      return { interrupted: true, key };
    } catch (error) {
      return failure(error, action !== "cli.list" && action !== "cli.read");
    }
  };
}
