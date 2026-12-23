// Assistant broker tools for Agent sessions: cli.list, cli.read, cli.start,
// cli.send, cli.interrupt, cli.review and cli.approve. The bot is the actor, so the
// same device checks, operation records and audit rows as the web client apply.
// The dispatches a titled cli.send opens are kept in bot-links.ts; every Agent may drive every session.
import { createHash } from "node:crypto";
import { CLI_ENGINES, CLI_ERROR_TEXT, MAX_SEND_TEXT, isCliEffort, parseCliKey, utf8ByteLength } from "../../../shared/cli-agents.ts";
import { emptyDispatchDefaults, isDispatchConfigEmpty, resolveDispatchCandidates } from "../../../shared/cli-dispatch.ts";
import { CLI_IMAGE_MAX_BYTES, CLI_VIDEO_MAX_BYTES, cliImageReference, cliMediaMime, mapCliImageLinks } from "../../../shared/cli-images.ts";
import { formatNativeChannelHint, resolveNativeChannelContext } from "../channel-tasks.ts";
import { hasDotSegment, normalizeCwd, WAITING_SESSION_ERROR } from "./bot-links.ts";
import { INPUT_GUARD_ABORTED_MESSAGE } from "./attention.ts";
import { AUTOMATION_PAUSED_ERROR, CliOpError, DISPATCH_PERMISSIONS } from "./hub.ts";
import { prependBotSenderHeader } from "./sender-label.ts";
import { MAX_CLI_ATTACHMENTS, isCliToolAction, normalizeCliAttachmentIds, validateCliToolArgs } from "./tool-args.ts";
export { CLI_TOOL_ACTIONS, cliToolDevice, isCliToolAction, validateCliToolArgs } from "./tool-args.ts";
/** What the assistant gets back from one cli.read, in characters. */
export const READ_TEXT_MAX = 2000;
export const READ_TOOL_MAX = 400;
export const READ_TOTAL_MAX = 24_000;
export const LIST_MAX = 40;
function cut(value, max) {
    if (value.length <= max)
        return { text: value, cut: false };
    let end = max;
    const code = value.charCodeAt(end - 1);
    if (code >= 0xd800 && code <= 0xdbff)
        end -= 1;
    return { text: value.slice(0, end), cut: true };
}
/** One page of a transcript for a model: no thinking, bounded text, bounded total. */
export function readView(page) {
    const out = [];
    for (const item of page.items) {
        if (item.kind === "thinking")
            continue;
        if (item.kind === "turn") {
            out.push({ id: item.id, kind: "turn", phase: item.phase });
            continue;
        }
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
        if (total > READ_TOTAL_MAX)
            break;
        keep = index;
    }
    const items = out.slice(keep);
    const droppedByTotal = keep > 0;
    const first = page.items.find((item) => item.id === items[0]?.id) ?? page.items[0];
    const more = page.more || droppedByTotal;
    return { items, more, ...(more && first ? { before: first.id } : {}), ...(droppedByTotal ? { truncated: true } : {}) };
}
const CHAT_ATTACHMENT_LINK_RE = /!?\[([^\]\n]*)\]\(\s*(?:https?:\/\/[^\s/()]+)?\/api\/attachments\/([A-Za-z0-9_-]{1,100})(?:\?[^)\s]*)?\s*\)/g;
const CHAT_ATTACHMENT_URL_RE = /\/api\/attachments\/([A-Za-z0-9_-]{1,100})/g;
const WORKTREE_REQUEST_ID_RE = /^[A-Za-z0-9-]{8,64}$/;
/** Deterministic requestId derived from the tool call id, matching DeviceGit.worktree's /^[A-Za-z0-9-]{8,64}$/. */
export function cliWorktreeRequestId(callId) {
    const trimmed = callId.trim();
    if (WORKTREE_REQUEST_ID_RE.test(trimmed))
        return trimmed;
    return `cli-${createHash("sha256").update(trimmed).digest("hex").slice(0, 24)}`;
}
function branchSlug(value) {
    const clean = value.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 24);
    return clean || "work";
}
/** Deterministic default branch `bot/<slug>-<6>` so retries with the same call id keep the same startWorktree fingerprint. */
function defaultWorktreeBranch(store, call, requestId) {
    let label = "";
    const conversationId = typeof call.conversation_id === "string" ? call.conversation_id : "";
    const taskId = typeof call.task_id === "string" ? call.task_id : "";
    if (store.get) {
        if (conversationId) {
            const job = store.get("SELECT title FROM agent_jobs WHERE conversation_id=?", conversationId);
            if (typeof job?.title === "string" && job.title.trim())
                label = job.title.trim();
        }
        if (!label && taskId) {
            const task = store.get("SELECT objective FROM tasks WHERE id=?", taskId);
            if (typeof task?.objective === "string" && task.objective.trim())
                label = task.objective.trim();
        }
    }
    const suffix = createHash("sha256").update(requestId).digest("hex").slice(0, 6);
    return `bot/${branchSlug(label)}-${suffix}`;
}
function failure(error, mutating) {
    if (error instanceof CliOpError) {
        const hint = error.code === "unknown" && mutating ? "，操作可能已经生效，不要重发，先用 cli.read 查看" : "";
        const own = error.message.trim();
        const message = error.code !== "unknown" && own && own !== error.code ? own : CLI_ERROR_TEXT[error.code];
        return { error: message + hint, code: error.code };
    }
    throw error;
}
/** The executor the runtime calls for an approved (or never dangerous) cli.* call. */
export function cliToolExecutor(hub, store, links, guard, defaults, media) {
    return async (call, args) => {
        const action = String(call.tool_name);
        if (!isCliToolAction(action))
            throw new Error("能力尚未配置");
        validateCliToolArgs(action, args);
        const botId = String(call.bot_id);
        const actor = `bot:${botId}`;
        const detail = { botId, toolCallId: String(call.id) };
        const assertNotPaused = () => {
            if (hub.automationPaused?.())
                throw new CliOpError("paused", AUTOMATION_PAUSED_ERROR);
        };
        const labelBotBody = (raw) => {
            const botRow = store.get?.("SELECT name FROM bots WHERE id=?", botId);
            const botName = typeof botRow?.name === "string" && botRow.name.trim() ? botRow.name.trim() : botId;
            const labeled = prependBotSenderHeader(botName, raw);
            if (utf8ByteLength(labeled) > MAX_SEND_TEXT)
                throw new CliOpError("too_large");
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
                if (!hub.session(key))
                    throw new CliOpError("not_found");
                return readView(await hub.items(actor, key, typeof args.before === "string" ? args.before : undefined));
            }
            if (action === "cli.start") {
                assertNotPaused();
                const rawCwd = String(args.cwd);
                if (hasDotSegment(rawCwd))
                    throw new Error("目录不能包含 . 或 .. 段");
                const cwd = normalizeCwd(rawCwd);
                const candidates = resolveDispatchCandidates(defaults?.get() ?? emptyDispatchDefaults(), botId, {
                    ...(typeof args.deviceId === "string" && args.deviceId.trim() ? { deviceId: args.deviceId.trim() } : {}),
                    ...(args.engine !== undefined ? { engine: args.engine } : {}),
                    ...(typeof args.model === "string" ? { model: args.model.trim() } : {}),
                    ...(typeof args.effort === "string" ? { effort: args.effort.trim() } : {}),
                });
                const knownDevices = hub.list().devices;
                const reasons = [];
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
                    if (device && device.online === false && !device.wakeable) {
                        reasons.push(`${device.name || deviceId} 当前离线`);
                        continue;
                    }
                    const supported = device?.cliAgents?.engines;
                    if (supported && !supported.includes(engine)) {
                        reasons.push(`${device?.name || deviceId} 未安装 ${engine}（已支持：${supported.length ? supported.join(" / ") : "无"}）`);
                        continue;
                    }
                    const launch = {
                        ...(cand.model ? { model: cand.model } : {}),
                        ...(cand.effort ? { effort: cand.effort } : {}),
                        permissions: DISPATCH_PERMISSIONS,
                    };
                    const fallbackMeta = cand.isFallback && reasons[0] ? { usedFallback: true, fallbackReason: reasons[0] } : {};
                    try {
                        hub.requireFeature(deviceId, "permissions");
                        if (args.worktree === true) {
                            const baseBranch = typeof args.baseBranch === "string" ? args.baseBranch : undefined;
                            if (baseBranch)
                                hub.requireFeature(deviceId, "gitBranch");
                            const baseReqId = String(call.id ?? "");
                            const requestId = cliWorktreeRequestId(cand.isFallback ? `${baseReqId}-fb` : baseReqId);
                            const branch = typeof args.branch === "string" ? args.branch : defaultWorktreeBranch(store, call, requestId);
                            store.audit("cli.start", "device", deviceId, { ...detail, engine, cwd, worktree: branch, ...(baseBranch ? { baseBranch } : {}), ...launch, ...fallbackMeta });
                            const started = await hub.startWorktree(actor, deviceId, engine, cwd, branch, requestId, launch, baseBranch);
                            links?.recordBotActivity(call, started.key);
                            return { started: true, key: started.key, deviceId, engine, ...(started.cwd ? { cwd: started.cwd } : {}), branch, ...fallbackMeta };
                        }
                        store.audit("cli.start", "device", deviceId, { ...detail, engine, cwd, ...launch, ...fallbackMeta });
                        const started = await hub.start(actor, deviceId, engine, cwd, undefined, launch);
                        links?.recordBotActivity(call, started.key);
                        return { started: true, key: started.key, deviceId, engine, ...(started.cwd ? { cwd: started.cwd } : {}), ...fallbackMeta };
                    }
                    catch (error) {
                        // Never launch a fallback when the primary attempt's outcome is unknown (risk of duplicate sessions).
                        if (error instanceof CliOpError && error.code === "unknown")
                            throw error;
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
                if (reasons.length > 1)
                    throw new Error(`首选失败（${reasons[0]}），备选也失败（${reasons[1]}）`);
                throw new Error(reasons[0] || "无法启动 NexAgent 会话");
            }
            const key = String(args.key);
            if (action === "cli.approve") {
                if (!links)
                    throw new Error("能力尚未配置");
                return await links.approve(call, args);
            }
            const isTaskStopped = () => {
                const taskId = typeof call.task_id === "string" && call.task_id ? call.task_id : "";
                if (!taskId || !store.get)
                    return false;
                const task = store.get("SELECT status, ended_at FROM tasks WHERE id=?", taskId);
                if (!task)
                    return false;
                // running / awaiting_approval (another call of the same turn waits) keep this call alive; anything else
                // (cancelling, paused after a crash, queued for a re-run, needs_reconciliation, ended) gives it up.
                if (task.ended_at !== null || (task.status !== "running" && task.status !== "awaiting_approval"))
                    return true;
                // A paused or re-run task gives this call up: only a call still executing may go on to send.
                const own = typeof call.id === "string" ? store.get("SELECT status FROM tool_calls WHERE id=?", call.id) : undefined;
                return own !== undefined && own.status !== "executing";
            };
            const assertCanSend = () => {
                assertNotPaused();
                if (isTaskStopped())
                    throw new Error(INPUT_GUARD_ABORTED_MESSAGE);
                if (links?.hasHeldApprovalFor(key)) {
                    throw new Error("该会话有待你审核的权限审批请求，请先调用 cli.approve 处理后再继续");
                }
                if (hub.session(key)?.state === "waiting" || hub.requests(key, { includeHidden: true }).length) {
                    throw new Error(WAITING_SESSION_ERROR);
                }
            };
            const deviceId = parseCliKey(key).deviceId;
            const prepareCliMedia = async (rawText, rawAttachmentIds, inheritContext) => {
                const existingCliIds = new Set();
                mapCliImageLinks(rawText, (fileId) => {
                    existingCliIds.add(fileId);
                    return "";
                });
                const explicitIds = rawAttachmentIds !== undefined ? normalizeCliAttachmentIds(rawAttachmentIds) : undefined;
                if (!media) {
                    if (explicitIds?.length)
                        throw new Error("当前环境不支持向 NexAgent 传递媒体附件");
                    return { privateBody: rawText, attached: [], hasCliMedia: existingCliIds.size > 0 };
                }
                const origin = media.imageOrigin(deviceId);
                const bridged = new Map();
                const totalMedia = () => existingCliIds.size + bridged.size;
                const bridgeOne = async (fileId, strict) => {
                    const cached = bridged.get(fileId);
                    if (cached)
                        return cached;
                    if (totalMedia() >= MAX_CLI_ATTACHMENTS) {
                        if (strict)
                            throw new Error(`最多向 NexAgent 传递 ${MAX_CLI_ATTACHMENTS} 个图片或视频`);
                        return null;
                    }
                    let loaded;
                    try {
                        loaded = await media.files.file(fileId, botId);
                    }
                    catch (error) {
                        if (strict)
                            throw error;
                        return null;
                    }
                    const mime = cliMediaMime(loaded.bytes);
                    if (!mime) {
                        if (strict) {
                            const name = String(loaded.row.name || fileId);
                            throw new Error(`附件「${name}」不是 NexAgent 支持的图片或视频格式（仅支持 PNG、JPEG、WebP 图片或 MP4、WebM、MOV 视频）`);
                        }
                        return null;
                    }
                    const maxBytes = mime.startsWith("video/") ? CLI_VIDEO_MAX_BYTES : CLI_IMAGE_MAX_BYTES;
                    if (loaded.bytes.length > maxBytes) {
                        if (strict)
                            throw new Error(mime.startsWith("video/") ? "视频不能超过 25 MB" : "图片不能超过 5 MB");
                        return null;
                    }
                    const uploaded = await media.images.upload(deviceId, origin, loaded.bytes);
                    const entry = {
                        attachmentId: fileId,
                        name: String(loaded.row.name || (mime.startsWith("video/") ? "video.mp4" : "image.png")),
                        path: uploaded.path,
                    };
                    bridged.set(fileId, entry);
                    return entry;
                };
                const explicitSet = new Set(explicitIds ?? []);
                const inlineIds = [];
                for (const match of rawText.matchAll(CHAT_ATTACHMENT_LINK_RE)) {
                    const fileId = match[2];
                    if (fileId && !inlineIds.includes(fileId))
                        inlineIds.push(fileId);
                }
                for (const fileId of inlineIds) {
                    await bridgeOne(fileId, explicitSet.has(fileId));
                }
                const replacedInlineIds = new Set();
                const rewrittenText = inlineIds.length
                    ? rawText.replace(CHAT_ATTACHMENT_LINK_RE, (full, alt, fileId) => {
                        const entry = bridged.get(fileId);
                        if (!entry)
                            return full;
                        replacedInlineIds.add(fileId);
                        return cliImageReference(alt.trim() || entry.name, entry.path);
                    })
                    : rawText;
                const appendedRefs = [];
                if (explicitIds) {
                    for (const fileId of explicitIds) {
                        const entry = await bridgeOne(fileId, true);
                        if (entry && !replacedInlineIds.has(fileId)) {
                            appendedRefs.push(cliImageReference(entry.name, entry.path));
                        }
                    }
                }
                else if (inheritContext && bridged.size === 0) {
                    const contextIds = [];
                    const pushContextId = (fileId) => {
                        if (fileId && !contextIds.includes(fileId))
                            contextIds.push(fileId);
                    };
                    const conversationId = typeof call.conversation_id === "string" ? call.conversation_id : "";
                    if (conversationId && store.get && store.all) {
                        const job = store.get("SELECT todo_id FROM agent_jobs WHERE conversation_id=? AND todo_id IS NOT NULL LIMIT 1", conversationId);
                        if (job?.todo_id) {
                            const rows = store.all(`SELECT ta.attachment_id FROM todo_attachments ta
                 JOIN todos td ON td.id = ta.todo_id
                 WHERE ta.todo_id = ? AND td.deleted_at IS NULL
                 ORDER BY ta.sort_order ASC, ta.created_at ASC`, job.todo_id);
                            for (const row of rows)
                                pushContextId(String(row.attachment_id ?? ""));
                        }
                    }
                    const taskId = typeof call.task_id === "string" ? call.task_id : "";
                    if (!contextIds.length && taskId && store.all) {
                        const userMessages = store.all("SELECT content FROM visible_agent_messages WHERE task_id=? AND role='user' ORDER BY seq ASC", taskId);
                        for (const msg of userMessages) {
                            for (const match of String(msg.content ?? "").matchAll(CHAT_ATTACHMENT_URL_RE)) {
                                if (match[1])
                                    pushContextId(match[1]);
                            }
                        }
                        if (!contextIds.length) {
                            const transcriptRows = store.all("SELECT content FROM transcript WHERE task_id=? AND role='user' ORDER BY created_at ASC, rowid ASC", taskId);
                            for (const row of transcriptRows) {
                                for (const match of String(row.content ?? "").matchAll(CHAT_ATTACHMENT_URL_RE)) {
                                    if (match[1])
                                        pushContextId(match[1]);
                                }
                            }
                        }
                    }
                    for (const fileId of contextIds) {
                        if (totalMedia() >= MAX_CLI_ATTACHMENTS)
                            break;
                        const entry = await bridgeOne(fileId, false);
                        if (entry)
                            appendedRefs.push(cliImageReference(entry.name, entry.path));
                    }
                }
                const privateBody = appendedRefs.length
                    ? `${rewrittenText.trimEnd()}\n\n${appendedRefs.join("\n")}`
                    : rewrittenText;
                return {
                    privateBody,
                    attached: [...bridged.values()],
                    hasCliMedia: existingCliIds.size > 0 || bridged.size > 0,
                };
            };
            const deliverBody = (privateBody, hasCliMedia) => {
                const labeled = labelBotBody(privateBody);
                if (!hasCliMedia || !media)
                    return hub.send(actor, key, labeled);
                media.images.publish(labeled, deviceId);
                const wireText = media.images.delivery(labeled, deviceId);
                if (utf8ByteLength(wireText) > MAX_SEND_TEXT)
                    throw new CliOpError("too_large");
                return hub.send(actor, key, wireText);
            };
            // Wait out the user's typing before a dispatch is opened or moved: its base turn is read when it is written,
            // so a turn the user finishes during the wait is never taken for the Bot's result.
            if (action === "cli.review") {
                if (!links)
                    throw new Error("能力尚未配置");
                const verdict = String(args.verdict);
                let preparedMedia;
                if (verdict === "rework") {
                    assertCanSend();
                    await guard?.wait(key, { shouldAbort: isTaskStopped });
                    assertCanSend();
                    preparedMedia = await prepareCliMedia(String(args.text), args.attachmentIds, false);
                    labelBotBody(preparedMedia.privateBody);
                }
                const reviewArgs = preparedMedia && preparedMedia.privateBody !== args.text
                    ? { ...args, text: preparedMedia.privateBody }
                    : args;
                const reviewed = await links.review(call, reviewArgs, (body) => deliverBody(body, preparedMedia?.hasCliMedia ?? false));
                store.audit("cli.review", "cli_session", key, {
                    ...detail,
                    verdict,
                    ...(typeof args.text === "string" ? { length: args.text.length } : {}),
                    ...(preparedMedia?.attached.length ? { imageCount: preparedMedia.attached.length } : {}),
                });
                return preparedMedia?.attached.length
                    ? { ...reviewed, attachedImages: preparedMedia.attached.length }
                    : reviewed;
            }
            if (action === "cli.send") {
                assertCanSend();
                const body = String(args.text);
                await guard?.wait(key, { shouldAbort: isTaskStopped });
                assertCanSend();
                let gitBase;
                if (links && args.title) {
                    gitBase = await links.gitBaseline(key);
                    // Typing, a permission request or a workspace pause may have started during the device read.
                    assertCanSend();
                    await guard?.wait(key, { shouldAbort: isTaskStopped });
                    assertCanSend();
                }
                const isDispatch = typeof args.title === "string" && Boolean(args.title.trim());
                const preparedMedia = await prepareCliMedia(body, args.attachmentIds, isDispatch);
                let privateBody = preparedMedia.privateBody;
                if (isDispatch && store.get) {
                    const channelCtx = resolveNativeChannelContext({ get: (sql, ...params) => store.get(sql, ...params) }, {
                        taskId: typeof call.task_id === "string" ? call.task_id : null,
                        conversationId: typeof call.conversation_id === "string" ? call.conversation_id : null,
                    });
                    if (channelCtx && !privateBody.includes(channelCtx.chatId) && !privateBody.includes("来源通道：")) {
                        const candidate = `${privateBody.trimEnd()}\n\n${formatNativeChannelHint(channelCtx)}`;
                        const ticketHeadroom = preparedMedia.hasCliMedia ? MAX_CLI_ATTACHMENTS * 200 : 0;
                        // Keep the optional channel pointer only when it fits inside MAX_SEND_TEXT (leaving headroom for signed media tickets).
                        try {
                            if (utf8ByteLength(labelBotBody(candidate)) + ticketHeadroom <= MAX_SEND_TEXT) {
                                privateBody = candidate;
                            }
                        }
                        catch {
                            // Skip the optional hint if the prompt is already near MAX_SEND_TEXT.
                        }
                    }
                }
                labelBotBody(privateBody);
                const auditSend = () => {
                    // length only: what the assistant typed into the session is never stored in the audit log
                    store.audit("cli.send", "cli_session", key, {
                        ...detail,
                        length: body.length,
                        ...(typeof args.title === "string" ? { dispatch: true } : {}),
                        ...(preparedMedia.attached.length ? { imageCount: preparedMedia.attached.length } : {}),
                    });
                };
                const sendArgs = privateBody === body ? args : { ...args, text: privateBody };
                if (links) {
                    const sent = await links.send(call, key, sendArgs, () => {
                        auditSend();
                        return deliverBody(privateBody, preparedMedia.hasCliMedia);
                    }, gitBase);
                    return preparedMedia.attached.length ? { ...sent, attachedImages: preparedMedia.attached.length } : sent;
                }
                auditSend();
                await deliverBody(privateBody, preparedMedia.hasCliMedia);
                return preparedMedia.attached.length
                    ? { sent: true, key, attachedImages: preparedMedia.attached.length }
                    : { sent: true, key };
            }
            store.audit("cli.interrupt", "cli_session", key, detail);
            await hub.interrupt(actor, key);
            return { interrupted: true, key };
        }
        catch (error) {
            return failure(error, action !== "cli.list" && action !== "cli.read");
        }
    };
}
