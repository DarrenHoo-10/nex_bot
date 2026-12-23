import { SERVICE_BUSY } from "../../shared/public-errors.ts";
import { mkdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { randomUUID } from "node:crypto";
import { convertToLlm, createAgentSession, DefaultResourceLoader, defineTool, ModelRuntime, SessionManager, SettingsManager } from "@earendil-works/pi-coding-agent";
import { compactionFailureReason, modelConnectionError } from "./model-errors.ts";
import { modelInputBudget } from "./model-limits.ts";
import { brokerDescription, brokerParameters } from "./broker-tool.ts";
import { Check, Errors } from "typebox/value";
import { toolFields } from "./tool-fields.ts";
import { isImagePart, tokens } from './token-estimate.ts';
import { CONTEXT_OVERHEAD, OUTPUT_TRUNCATED, canReusePrefix, contextPressure, digestCandidates, dropStaleSystemEntries, editedTargets, entryPage, entryTarget, entryText, episodeStart, foldBlocked, foldable, historySource, hygieneScope, imageCandidates, rangeTarget, reductionLimits, systemMessage, systemPromptText, tailBudgetFor, tailCut, targetStart } from './context-tools.ts';
import { applyRequestPrompt } from './request-prompt.ts';
import { localContext, protectedResults, splitHistoryItems } from './context-relief.ts';
import { openAiBase } from '../../shared/model-catalog.mjs';
import { publicFetch, PublicNetGuardError } from './net-guard.ts';
import { createBuiltinPiExtensions, isBridgedExtensionTool, resolveBridgedExtensionTool } from './pi-extensions/index.ts';
let session;
let extraToolDeclarations = [];
let extensionPrompt = "";
const replies = new Map();
const projected = new Set();
let activeInvoke;
// Estimate of the payload most recently sent; reported with its receipt so Core can calibrate.
let requestEstimate;
let purpose = "answer";
let config;
let manager;
let started = false;
// The episode boundary is closed at the first model boundary of a worker only.
let episodeDone = false;
// Set while a background maintenance run is reducing; a stop request aborts it.
let maintenance;
// Set by a stop request or a disconnect: pending Core replies are rejected, which must not read as a failed summary.
let stopped = false;
let prefixSummary;
let prefixUnavailable = false;
// Reduction targets Core is backing off from: skipped in the background; a request that does not fit tries each once more.
let retryable = new Set();
// Remember failed targets across tool continuations, including the safe reason for the user.
const failedHere = new Map();
let compressionOffline = false;
function recordFailure(target, error) {
    const reason = compactionFailureReason(error);
    failedHere.set(target, reason);
    // After all configured routes have failed, don't spend the turn repeating the same outage per tool.
    if (/HTTP (?:429|5\d\d)|连接异常|服务超时/.test(reason))
        compressionOffline = true;
}
function send(event) { process.send?.(event); }
function snapshot() {
    const header = manager.getHeader();
    if (!header)
        throw new Error("Session header missing");
    return [header, ...manager.getEntries()];
}
function rpc(event) {
    return new Promise((resolve, reject) => {
        const requestId = randomUUID();
        replies.set(requestId, { resolve, reject });
        send({ ...event, requestId });
    });
}
function project(input, steering) {
    if (projected.has(input.id))
        return;
    projected.add(input.id);
    const entry = manager.getBranch().find((e) => e.type === "custom_message" && e.customType === "nex.input" && e.details?.inputId === input.id);
    if (entry?.type === "custom_message") {
        if (entry.content !== input.text || entry.details.hash !== input.hash)
            throw new Error("Input identity conflict");
        return;
    }
    const details = { inputId: input.id, hash: input.hash, seq: input.seq };
    if (steering && session)
        session.agent.steer({ role: "custom", customType: "nex.input", content: input.text, display: false, details, timestamp: Date.now() });
    else
        manager.appendCustomMessageEntry("nex.input", input.text, false, details);
}
async function execute(providerId, entryId, args, toolName, rawArgs) {
    return rpc({
        type: "tool",
        providerId,
        entryId,
        ...(toolName ? { toolName } : {}),
        ...(rawArgs ? { rawArgs } : {}),
        args,
        entries: snapshot(),
        inputs: [...projected],
    });
}
function toolContent(result) {
    const value = result && typeof result === "object" ? result : {};
    const { images, ...metadata } = value;
    return [{ type: "text", text: JSON.stringify(images ? metadata : result) }, ...(images ?? []).filter((image) => ["image/png", "image/jpeg", "image/webp"].includes(image.mimeType) && typeof image.data === "string").map((image) => ({ type: "image", data: image.data, mimeType: image.mimeType }))];
}
function serializeExtensionResult(result, isError) {
    if (result && typeof result === "object" && Array.isArray(result.content)) {
        const parts = result.content;
        const text = parts.filter((part) => part?.type === "text" && typeof part.text === "string").map((part) => part.text).join("\n").trim();
        const details = result.details;
        return {
            ...(text ? { [isError ? "error" : "text"]: text } : {}),
            ...(details !== undefined ? { details } : {}),
            ...(isError ? { isError: true } : {}),
        };
    }
    if (typeof result === "string")
        return isError ? { error: result, isError: true } : { text: result };
    if (result && typeof result === "object")
        return { ...result, ...(isError ? { isError: true } : {}) };
    return { result: result ?? null, ...(isError ? { isError: true } : {}) };
}
function withExtensionPrompt(basePrompt) {
    return extensionPrompt ? `${basePrompt}\n\n${extensionPrompt}` : basePrompt;
}
/**
 * Decide once at each model boundary. A warm fold runs before any prefix-changing edits.
 * Cold folds carry a running summary. Only the final local fallback is request-scoped.
 */
async function reduceContext(signal, maintain) {
    // Re-project at EVERY model boundary, including tool continuations. The
    // append-only transcript retains original tool outputs and old summaries.
    let messages = manager.buildSessionContext().messages;
    const clean = (input) => {
        // Capacity, not message age or individual result length, controls eviction.
        // Compaction omits old system entries; keep counting the current prompt.
        return [systemMessage(withExtensionPrompt(config.systemPrompt), extraToolDeclarations), ...input.filter(message => message.role !== 'system')];
    };
    messages = clean(messages);
    const overhead = CONTEXT_OVERHEAD;
    const extraToolTokens = tokens(extraToolDeclarations);
    // The volatile block is injected at the request boundary but still takes window space.
    const volatileTokens = tokens(config.volatilePrompt), promptTokens = tokens(withExtensionPrompt(config.systemPrompt)) + volatileTokens;
    let estimated = tokens(messages) + overhead + volatileTokens;
    const count = () => estimated;
    const limits = reductionLimits(config), { hard, soft, calibration, ceiling } = limits;
    const pressure = contextPressure(count(), config.contextWindow, limits);
    const urgent = pressure === 'urgent' || pressure === 'overflow';
    const target = maintain ? limits.target : Math.floor(config.contextWindow * (pressure === 'tidy' ? .6 : .35));
    const liveInputs = new Set([...(config.taskInputIds ?? []), ...projected]);
    // Calibration scales the count compared with those lines. Capacity checks (summarizer windows, paging
    // budgets, the window check at fetch) stay on the raw count(). A skewed receipt must never strand a request
    // that only reduction could make sendable, so the raw count reaching 90% of the window counts as over H.
    const level = () => count() * calibration;
    const unfit = () => contextPressure(count(), config.contextWindow, limits) === 'overflow';
    const aboveTarget = () => level() > target || count() >= ceiling;
    const aboveSoft = () => level() > soft || count() >= ceiling;
    const cancelled = () => !!signal?.aborted || stopped;
    // Background work and light cleanup honor backoff. A foreground fold gets one fresh attempt.
    const respectBackoff = maintain || pressure === 'tidy';
    const skip = (name) => compressionOffline || failedHere.has(name) || (respectBackoff && retryable.has(name));
    const refresh = (next = manager.buildSessionContext().messages) => {
        messages = clean(next);
        estimated = tokens(messages) + overhead + volatileTokens;
    };
    const save = async () => { await rpc({ type: 'snapshot', entries: snapshot() }); refresh(); };
    const guard = async (step) => { try {
        await step();
    }
    catch (error) {
        if (cancelled())
            throw error;
    } };
    // The summarizer shares this window and needs room for its instruction and
    // output. Every compact request targets half of it; the carried summary and
    // a single capped item can still exceed that softly without reaching the limit.
    // Batches must also fit when Core needs to retry with the current chat model.
    const tidyWindow = config.tidyWindow ?? config.contextWindow, summaryBudget = Math.floor(tidyWindow * .5), itemBudget = Math.floor(summaryBudget * .8);
    const page = (entry) => {
        const limit = Math.max(1, Math.min(12000, Math.floor(hard * .1)));
        manager.appendContextEdit(entry.id, { content: [{ type: 'text', text: JSON.stringify({ notice: '工具原文超过本次输入容量，以下为分页内容，并非完整结果。用 memory.search(query,offset,limit) 继续读取。', query: `entry:${entry.id}`, ...entryPage(entry.id, entryText(entry), 0, limit) }) }] });
    };
    // Replace one tool body with a short summary; the original entry stays intact.
    const summarizeResult = async (entry, message, imageMarker = '[图片]') => {
        const source = [{ ref: `entry:${entry.id}`, role: message.role, status: message.isError ? 'failed' : 'succeeded', content: message.content.map(part => isImagePart(part) ? { type: 'text', text: imageMarker } : part) }];
        // Alone with a 1024-token answer, a body may use most of the window.
        if (tokens(source) > Math.floor(tidyWindow * .8)) {
            page(entry);
            return;
        }
        const result = await rpc({ type: 'compact', summaryKind: 'result', entries: snapshot(), inputs: [...projected], text: JSON.stringify(source), firstEntry: entry.id, lastEntry: entry.id, contextTokens: count(), summaryMaxTokens: 1024 });
        if (signal?.aborted)
            throw new Error('压缩已取消');
        const content = [{ type: 'text', text: `工具结果摘要（${message.isError ? '失败' : '完成'}），原文 entry:${entry.id}：\n${result.summary}` }];
        if (tokens(content) < tokens(message.content))
            manager.appendContextEdit(entry.id, { content });
    };
    // attachment.read results carry the attachment only in the call; other images have no durable id.
    const imageMarkers = (items) => {
        const calls = new Map();
        for (const item of items)
            for (const message of item.messages)
                if (message.role === 'assistant')
                    for (const part of message.content)
                        if (part.type === 'toolCall')
                            calls.set(part.id, part.arguments);
        return (toolCallId) => { const call = calls.get(toolCallId), id = call?.action === 'attachment.read' ? call.attachmentId : undefined; return typeof id === 'string' && id ? `[图片 attachment:${id}]` : '[图片]'; };
    };
    const projectionOf = () => new Map(manager.buildSessionProjection().entries.map(item => [item.sourceEntry.id, item.messages]));
    // Summarize in tidy-model-window-sized batches, carrying the running summary forward; an oversized
    // item is split into referenced pieces. The last request has the given kind (an episode archive is
    // produced by the final request, which reads the running summary instead of re-reading earlier batches).
    // A batch's output cap grows with its input; a batch whose summary hits the cap is split in half and retried once.
    // If that fails too the whole fold fails and the caller installs nothing: no partial compaction.
    const foldBatches = async (source, finalKind, episode) => {
        const items = splitHistoryItems(source, itemBudget);
        const firstEntry = items[0]?.ref.slice(6);
        const carried = (done) => ({ ref: `checkpoint:${done.checkpoint}`, role: 'summary', content: done.summary });
        // One request for the items [from,to) after the carried summary. The failure is remembered by its range.
        const request = async (carry, from, to, kind) => {
            const batch = [...(carry ? [carried(carry)] : []), ...items.slice(from, to)];
            const target = rangeTarget(firstEntry, items[to - 1].ref.slice(6));
            try {
                const folded = await rpc({ type: 'compact', summaryKind: kind, partialBatch: to < items.length,
                    ...(kind === 'episode' && episode ? { episode } : {}), entries: snapshot(), inputs: [...projected], text: JSON.stringify(batch),
                    firstEntry, lastEntry: items[to - 1].ref.slice(6), contextTokens: count(),
                    summaryMaxTokens: Math.min(8192, Math.max(2048, Math.ceil(tokens(batch) * .1))) });
                failedHere.delete(target); // The second half of a split batch can recover the original range.
                return folded;
            }
            catch (error) {
                if (!cancelled())
                    recordFailure(target, error);
                throw error;
            }
        };
        let result;
        for (let start = 0; start < items.length;) {
            const carry = result ? tokens(carried(result)) : 0;
            let size = carry, end = start;
            while (end < items.length && (end === start || size + tokens(items[end]) <= summaryBudget)) {
                size += tokens(items[end]);
                end++;
            }
            const kind = end >= items.length ? finalKind : 'history';
            try {
                result = await request(result, start, end, kind);
            }
            catch (error) {
                if (cancelled() || !(error instanceof Error) || error.message !== OUTPUT_TRUNCATED || end - start < 2)
                    throw error;
                const middle = start + Math.ceil((end - start) / 2), half = await request(result, start, middle, 'history');
                if (signal?.aborted)
                    throw new Error('压缩已取消');
                result = await request(half, middle, end, kind);
            }
            if (signal?.aborted)
                throw new Error('压缩已取消');
            start = end;
        }
        if (!result)
            throw new Error('压缩来源缺失');
        return result;
    };
    // Episode boundary. When Core says the input of this run opens a new episode (a 6 h gap or an explicit new
    // topic), everything before that input is archived in one structured summary, and a compaction keeps only
    // the short "上一段要点", leaving the new episode a clean working context. Archiving never fails the turn:
    // invalid output, a failed summarizer call or a missing source leaves the episode open and the turn goes on.
    // Only a cancellation propagates. Answers only: a maintenance run has no input and so no boundary.
    const closeEpisode = async () => {
        if (episodeDone || maintain || !config.episode)
            return;
        episodeDone = true;
        try {
            const opening = manager.getBranch().find(entry => entry.type === 'custom_message' && entry.customType === 'nex.input' && entry.details?.inputId === config.episode.inputId);
            if (!opening)
                return;
            const entries = manager.buildContextEntries(), index = entries.findIndex(entry => entry.id === opening.id), earlier = entries.slice(0, Math.max(index, 0));
            if (index <= 0 || !foldable(earlier, projectionOf()))
                return;
            const source = historySource(earlier, projectionOf());
            // An archive is not held back by the backoff of a history fold that happens to start at the same entry.
            if (!source.length || foldBlocked(source, failedHere.keys()))
                return;
            const time = (entry) => { const value = entry && entry.type !== 'session' ? Date.parse(entry.timestamp) : NaN; return Number.isFinite(value) ? value : Date.now(); };
            const all = snapshot(), firstId = episodeStart(all, earlier[0]);
            const result = await foldBatches(source, 'episode', { firstEntry: firstId, lastEntry: earlier.at(-1).id, startedAt: time(all.find(entry => entry.type !== 'session' && entry.id === firstId)), endedAt: time(earlier.at(-1)) });
            manager.appendCompaction(result.summary, opening.id, count(), { checkpoint: result.checkpoint, sourceFirst: earlier[0].id, sourceLast: earlier.at(-1).id, episode: result.episode });
            await save();
        }
        catch (error) {
            if (cancelled())
                throw error;
        }
    };
    // 0. A single oversized text result cannot be sent to the summarizer either: page it, keeping the raw entry.
    const pageOversized = async () => {
        const resultBudget = hard - overhead - promptTokens - tokens(brokerParameters) - tokens(brokerDescription) - extraToolTokens - 4096;
        let paged = false;
        for (const { sourceEntry, messages: projectedMessages } of manager.buildSessionProjection().entries) {
            const message = projectedMessages[0];
            if (sourceEntry.type !== 'message' || message?.role !== 'toolResult' || tokens(message.content) <= resultBudget)
                continue;
            page(sourceEntry);
            paged = true;
        }
        if (paged)
            await save();
    };
    // 1. Individual digests of large results of turns older than the latest completed one (it and the current turn
    // stay complete: "continue comparing that list" needs the detail). A maintenance run has no input of its own
    // and keeps the latest completed turn, as the next turn will.
    const olderScope = (items) => {
        const older = hygieneScope(items, maintain);
        if (older && !maintain) {
            const current = tailCut(items.map(item => item.sourceEntry), 0, undefined, liveInputs);
            for (const item of items.slice(current))
                older.delete(item.sourceEntry.id);
        }
        return older;
    };
    const digestOlder = async () => {
        const items = manager.buildSessionProjection().entries, older = olderScope(items);
        if (!older)
            return;
        const marker = imageMarkers(items);
        for (const item of digestCandidates(items, older, editedTargets(manager.getBranch()), skip)) {
            if (!aboveTarget())
                break;
            const entry = item.sourceEntry, message = item.messages[0];
            if (message?.role !== 'toolResult')
                continue;
            const before = manager.getBranch().length;
            try {
                await summarizeResult(entry, message, marker(message.toolCallId));
                if (manager.getBranch().length !== before)
                    await save();
            }
            catch (error) {
                if (cancelled())
                    throw error;
                recordFailure(entryTarget(entry.id), error);
            }
        }
    };
    // 2. Older history folded into a summary at a turn boundary.
    let folded = false;
    const foldHistory = async (warm = false) => {
        const entries = manager.buildContextEntries();
        // Use the same conservative estimator for both trigger and retained tail.
        // Cuts are only at user turns, never between a tool call and its result.
        const projection = projectionOf();
        const index = tailCut(entries, tailBudgetFor(limits, promptTokens, extraToolTokens), projection, liveInputs);
        const first = entries[index];
        const earlier = entries.slice(0, index);
        // A leading summary alone is not folded into a summary of itself.
        if (!first || !foldable(earlier, projection) || (!warm && compressionOffline))
            return;
        const original = historySource(earlier, projection);
        if (!original.length || foldBlocked(original, respectBackoff ? [...retryable, ...failedHere.keys()] : failedHere.keys()))
            return;
        const install = async (result) => {
            if (cancelled())
                throw new Error('压缩已取消');
            manager.appendCompaction(result.summary, first.id, count(), { checkpoint: result.checkpoint, sourceFirst: earlier[0].id, sourceLast: earlier.at(-1).id });
            folded = true;
            config.cacheReceipt = undefined;
            await save();
        };
        if (warm) {
            if (!prefixSummary || prefixUnavailable || maintain)
                return;
            const prefix = clean(earlier.flatMap(entry => projection.get(entry.id) ?? []));
            const size = tokens(prefix);
            const cap = Math.min(8192, config.maxOutputTokens, Math.max(2048, Math.ceil(size * .1)));
            if (!canReusePrefix(config.cacheReceipt, size * calibration, Date.now()) ||
                size + cap + overhead >= config.contextWindow || size >= ceiling)
                return;
            const prepared = await prefixSummary(prefix, original.map(item => item.ref), cap, signal);
            if (cancelled())
                throw new Error('压缩已取消');
            if (!prepared) {
                prefixUnavailable = true;
                return;
            }
            const result = await rpc({ type: 'compact', summaryKind: 'history', entries: snapshot(), inputs: [...projected],
                text: JSON.stringify(original), firstEntry: original[0].ref.slice(6), lastEntry: original.at(-1).ref.slice(6),
                contextTokens: count(), ...prepared });
            await install(result);
            return;
        }
        // A backlog (for example, history accepted under earlier projection
        // rules) can far exceed the window. Dominant tool bodies get their own
        // summaries first so the turn summary keeps the rest of the history.
        const edited = editedTargets(manager.getBranch());
        const before = new Set(earlier.map(entry => entry.id));
        for (const { sourceEntry, messages: projectedMessages } of manager.buildSessionProjection().entries) {
            const message = projectedMessages[0];
            if (!before.has(sourceEntry.id) || sourceEntry.type !== 'message' || message?.role !== 'toolResult' || edited.has(sourceEntry.id) || tokens(message.content) <= summaryBudget / 4 || skip(entryTarget(sourceEntry.id)))
                continue;
            try {
                await summarizeResult(sourceEntry, message);
                await save();
            }
            catch (error) {
                if (cancelled())
                    throw error;
                recordFailure(entryTarget(sourceEntry.id), error);
            }
        }
        const source = historySource(earlier, projectionOf());
        // Core persists source snapshot and checkpoint before the worker changes
        // projection. Failure leaves the preceding projection intact.
        if (!source.length || compressionOffline)
            return;
        const result = await foldBatches(source, 'history');
        await install(result);
    };
    // 3. Images of older turns become text markers; the original entries keep the bytes.
    const markOldImages = async () => {
        const items = manager.buildSessionProjection().entries, older = olderScope(items);
        if (!older)
            return;
        const marker = imageMarkers(items);
        let changed = false;
        for (const item of imageCandidates(items, older)) {
            const entry = item.sourceEntry, message = item.messages[0];
            if (!message || (message.role !== 'user' && message.role !== 'toolResult' && message.role !== 'custom') || !Array.isArray(message.content))
                continue;
            const text = message.role === 'toolResult' ? marker(message.toolCallId) : '[图片]';
            manager.appendContextEdit(entry.id, { content: message.content.map(part => isImagePart(part) ? { type: 'text', text } : part) });
            changed = true;
        }
        if (changed)
            await save();
    };
    // 4. Last resort for a request that still does not fit: preserve the user's exact inputs, the newest
    // tool-call group, and any explicitly retrieved originals in this turn. Only older result bodies
    // become useful summaries; their call/result metadata remains paired.
    const trimCurrentTurn = async () => {
        const projectedEntries = manager.buildSessionProjection().entries;
        const start = tailCut(projectedEntries.map(item => item.sourceEntry), 0, undefined, liveInputs);
        const keep = protectedResults(projectedEntries, start);
        const edited = editedTargets(manager.getBranch());
        for (const [index, item] of projectedEntries.entries()) {
            if (!aboveTarget())
                break;
            const entry = item.sourceEntry, message = item.messages[0];
            if (entry.type !== 'message' || message?.role !== 'toolResult' || edited.has(entry.id) || keep(index, message.toolCallId) || tokens(message.content) < 2048 || skip(entryTarget(entry.id)))
                continue;
            try {
                await summarizeResult(entry, message);
                await save();
            }
            catch (error) {
                if (cancelled())
                    throw error;
                recordFailure(entryTarget(entry.id), error);
            }
        }
    };
    await closeEpisode();
    const reduce = maintain ? aboveSoft() : pressure !== 'none' && aboveTarget();
    if (reduce) {
        const full = maintain || pressure !== 'tidy';
        if (!maintain && full && config.cacheReceipt && !unfit())
            await guard(() => foldHistory(true));
        if (full && aboveTarget())
            await guard(pageOversized);
        if (aboveTarget())
            await guard(digestOlder);
        if (full && !folded && aboveTarget())
            await guard(foldHistory);
        if (full || aboveTarget())
            await guard(markOldImages);
        if (!maintain && urgent && aboveTarget())
            await guard(trimCurrentTurn);
    }
    refresh();
    if (!maintain && urgent && (unfit() || level() >= config.contextWindow * .85)) {
        const items = manager.buildSessionProjection().entries;
        const start = tailCut(items.map(item => item.sourceEntry), 0, undefined, liveInputs);
        const goal = Math.min(target / calibration, ceiling * .8);
        refresh(localContext(items, start, count() - goal));
    }
    return { messages, count, level, unfit, calibration, hard: Math.min(hard, ceiling), ceiling, window: config.contextWindow };
}
// Background maintenance: the reduction a turn would start with, run ahead of the turn.
async function runMaintenance() {
    maintenance = new AbortController();
    const entries = config.entries?.length;
    if (entries)
        await reduceContext(maintenance.signal, true);
    await rpc({ type: "done", entries: entries ? snapshot() : undefined, inputs: [], text: "" });
}
async function main(value) {
    config = value;
    retryable = new Set(config.blocked ?? []);
    mkdirSync(config.dir, { recursive: true });
    const cwd = path.join(config.dir, "work"), agentDir = path.join(config.dir, "pi");
    mkdirSync(cwd, { recursive: true });
    mkdirSync(agentDir, { recursive: true });
    writeFileSync(path.join(agentDir, "auth.json"), "{}", { mode: 0o600 });
    manager = SessionManager.inMemory(cwd, undefined, config.entries && dropStaleSystemEntries(config.entries));
    if (config.mode === "maintain") {
        await runMaintenance();
        return;
    }
    if (!config.entries?.length)
        for (const item of config.history ?? [])
            manager.appendCustomMessageEntry('nex.history', JSON.stringify({ historical: true, ...item }), false);
    const settled = manager.getEntries().at(-1);
    if (settled?.type === "custom" && settled.customType === "nex.settled") {
        const data = settled.data;
        if (config.inputs.every((input) => data.inputs.includes(input.id))) {
            await rpc({ type: "done", entries: snapshot(), inputs: data.inputs, text: data.text });
            process.disconnect?.();
            return;
        }
    }
    // Replay only proposals lacking a result in their original source scope.
    const branch = manager.getBranch();
    for (let index = 0; index < branch.length; index++) {
        const source = branch[index];
        if (source.type !== "message" || source.message.role !== "assistant")
            continue;
        for (const part of source.message.content) {
            if (part.type !== "toolCall")
                continue;
            const later = branch.slice(index + 1);
            const next = later.findIndex((e) => e.type === "message" && e.message.role === "assistant" && e.message.content.some((p) => p.type === "toolCall" && p.id === part.id));
            const range = next < 0 ? later : later.slice(0, next);
            if (range.some((e) => e.type === "message" && e.message.role === "toolResult" && e.message.toolCallId === part.id))
                continue;
            if (part.name === "broker") {
                const result = await execute(part.id, source.id, part.arguments);
                manager.appendMessage({ role: "toolResult", toolCallId: part.id, toolName: "broker", content: toolContent(result), isError: !!result?.isError || !!result?.error, timestamp: Date.now() });
            }
            else if (isBridgedExtensionTool(part.name)) {
                const mapped = resolveBridgedExtensionTool(part.name, part.arguments);
                if (!mapped) {
                    manager.appendMessage({ role: "toolResult", toolCallId: part.id, toolName: part.name, content: [{ type: "text", text: JSON.stringify({ error: "上次运行恢复的插件工具参数无效" }) }], isError: true, timestamp: Date.now() });
                }
                else {
                    const result = await execute(part.id, source.id, mapped, part.name, part.arguments);
                    manager.appendMessage({ role: "toolResult", toolCallId: part.id, toolName: part.name, content: toolContent(result), isError: !!result?.isError || !!result?.error, timestamp: Date.now() });
                }
            }
            else {
                manager.appendMessage({
                    role: "toolResult",
                    toolCallId: part.id,
                    toolName: part.name,
                    content: [{ type: "text", text: JSON.stringify({ error: "上次运行在执行 Pi 插件工具时意外中断，执行结果未知，请确认后重试。" }) }],
                    isError: true,
                    timestamp: Date.now(),
                });
            }
        }
    }
    // Public projection API: structured system messages are replayed by the SDK.
    // continue() deliberately skips AgentSession.prompt's prompt preparation.
    // Only the stable prompt is projected, and only when it changed; the volatile block is injected per request.
    if (systemPromptText(manager.getBranch().findLast((e) => !!systemPromptText(e))) !== config.systemPrompt)
        manager.appendMessage({ role: "system", content: config.systemPrompt, timestamp: Date.now() });
    for (const input of config.inputs)
        project(input, false);
    const runtime = await ModelRuntime.create({ authPath: path.join(agentDir, "auth.json"), modelsPath: null, allowModelNetwork: false, refreshOnCreate: false });
    const api = config.provider === "anthropic" ? "anthropic-messages" : "openai-completions";
    runtime.registerProvider("nex", { name: "NexBot API", apiKey: config.apiKey, baseUrl: config.provider === "anthropic" ? config.endpoint : openAiBase(config.endpoint), api,
        models: [{ id: config.model, name: config.model, api, reasoning: !!config.reasoning && config.reasoning !== "off",
                thinkingLevelMap: { xhigh: "xhigh", max: "max" }, input: config.imageInput === false ? ["text"] : ["text", "image"],
                cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow: config.contextWindow, maxTokens: config.maxOutputTokens }] });
    const model = runtime.getModel("nex", config.model);
    if (!model)
        throw new Error("Model registration failed");
    const broker = defineTool({ name: "broker", label: "Core Broker", description: brokerDescription,
        parameters: brokerParameters,
        execute: async (providerId) => {
            const source = manager.getBranch().findLast((entry) => entry.type === "message" && entry.message.role === "assistant" && entry.message.content.some((p) => p.type === "toolCall" && p.id === providerId && p.name === "broker"));
            if (!source || source.type !== "message" || source.message.role !== "assistant")
                throw new Error("Tool proposal source missing");
            const proposal = source.message.content.find((p) => p.type === "toolCall" && p.id === providerId && p.name === "broker");
            if (!proposal || proposal.type !== "toolCall")
                throw new Error("Tool proposal source missing");
            // The SDK passes a converted clone (e.g. 123 -> "123", optional nulls removed).
            // Validate and forward the actual model proposal, never silently change what Core
            // authorizes or break its immutable source/argument provenance check.
            const args = proposal.arguments;
            if (!Check(toolFields, args)) {
                const fields = [...Errors(toolFields, args)].slice(0, 5).map((error) => `${error.instancePath || "/"} ${error.message}`).join("; ");
                throw new Error(`工具参数类型无效：${fields}；请用 tool.search 查询用法`);
            }
            const result = await execute(providerId, source.id, args);
            return { content: toolContent(result), details: { source: "core" }, isError: !!result?.isError || !!result?.error };
        } });
    const coreBridge = {
        async executeCoreAction({ providerId, toolName, validateArgs }) {
            const source = manager.getBranch().findLast((entry) => entry.type === "message" && entry.message.role === "assistant" && entry.message.content.some((p) => p.type === "toolCall" && p.id === providerId && p.name === toolName));
            if (!source || source.type !== "message" || source.message.role !== "assistant")
                throw new Error("Tool proposal source missing");
            const proposal = source.message.content.find((p) => p.type === "toolCall" && p.id === providerId && p.name === toolName);
            if (!proposal || proposal.type !== "toolCall")
                throw new Error("Tool proposal source missing");
            const rawArgs = proposal.arguments;
            validateArgs?.(rawArgs);
            const coreArgs = resolveBridgedExtensionTool(toolName, rawArgs);
            if (!coreArgs)
                throw new Error(`${toolName} 工具参数无效`);
            const result = await execute(providerId, source.id, coreArgs, toolName, rawArgs);
            return {
                content: toolContent(result),
                details: { source: "core", extensionTool: toolName },
                isError: !!result?.isError || !!result?.error,
            };
        },
    };
    const inputBudget = modelInputBudget(config.contextWindow, config.maxOutputTokens);
    const settings = SettingsManager.inMemory({ defaultTools: [], cacheWarming: "off", defaultProjectTrust: "always", compaction: { enabled: false, reserveTokens: config.contextWindow - inputBudget, keepRecentTokens: Math.min(20_000, Math.floor(inputBudget / 3)) }, retry: { enabled: false, provider: { maxRetries: 0 } } });
    // Keep noExtensions=true to prevent ambient ~/.pi or cwd/.pi auto-scanning,
    // while explicitly loading first-party extensionFactories and NexBot-managed additionalExtensionPaths.
    const loader = new DefaultResourceLoader({
        cwd,
        agentDir,
        settingsManager: settings,
        noExtensions: true,
        noSkills: true,
        noPromptTemplates: true,
        noThemes: true,
        noContextFiles: true,
        extensionFactories: createBuiltinPiExtensions(coreBridge),
        additionalExtensionPaths: config.extensionPaths ?? [],
        systemPrompt: config.systemPrompt,
    });
    await loader.reload();
    session = (await createAgentSession({
        cwd,
        agentDir,
        model,
        modelRuntime: runtime,
        sessionManager: manager,
        settingsManager: settings,
        resourceLoader: loader,
        noTools: "builtin",
        customTools: [broker],
        thinkingLevel: config.reasoning ?? "off",
    })).session;
    await session.bindExtensions({ mode: "rpc", onError: () => { } });
    // Keep broker first so the provider prompt-cache tool prefix stays stable,
    // followed by all active Pi extension tools.
    const activeNames = session.getActiveToolNames();
    if (activeNames.includes("broker") && activeNames[0] !== "broker") {
        session.setActiveToolsByName(["broker", ...activeNames.filter((name) => name !== "broker")]);
    }
    const refreshExtensionState = () => {
        const active = new Set(session.getActiveToolNames());
        const extraTools = session.getAllTools().filter((tool) => tool.name !== "broker" && active.has(tool.name));
        extraToolDeclarations = extraTools.map((tool) => ({ name: tool.name, description: tool.description, parameters: tool.parameters }));
        const toolLines = [];
        const guidelines = new Set();
        for (const tool of extraTools) {
            const def = session.getToolDefinition(tool.name);
            const snippet = (def?.promptSnippet ?? tool.description.split(/\r?\n/)[0] ?? "").trim();
            if (snippet)
                toolLines.push(`- ${tool.name}: ${snippet}`);
            for (const rule of tool.promptGuidelines ?? []) {
                const cleaned = rule.trim();
                if (cleaned)
                    guidelines.add(cleaned);
            }
        }
        const appended = loader.getAppendSystemPrompt().map((part) => part.trim()).filter(Boolean);
        const sections = [];
        if (toolLines.length)
            sections.push(`已启用的 Pi 插件工具（可直接调用，无需经过 broker）：\n${toolLines.join("\n")}`);
        if (guidelines.size)
            sections.push(`Pi 插件使用规范：\n${[...guidelines].map((rule) => `- ${rule}`).join("\n")}`);
        if (appended.length)
            sections.push(appended.join("\n\n"));
        extensionPrompt = sections.join("\n\n");
    };
    refreshExtensionState();
    const transform = session.agent.transformContext;
    session.agent.transformContext = async (_messages, signal) => {
        refreshExtensionState();
        const state = await reduceContext(signal, false);
        // Only a request that cannot fit the input budget is an error: after the reductions that could be made
        // (failed ones are skipped and leave their originals), or when there was nothing to reduce. Being above the
        // soft threshold or the target is not.
        // Name the limit that was actually hit: the calibrated count against the input limit, or the raw count against
        // 90% of the window. Read by the user (on a job's failure card) and by the model, so it leads in plain words.
        if (state.unfit()) {
            const wan = (value) => `${(value / 10_000).toFixed(1)} 万`;
            const detail = state.level() >= state.hard ? `约 ${wan(state.level())} Token，上限 ${wan(state.hard)}` : `约 ${wan(state.count())} Token，已到模型窗口 ${wan(state.window)}的九成`;
            // An earlier failed digest may already be covered by a successful history fold.
            const live = new Set(manager.buildContextEntries().map(entry => entry.id));
            const failure = [...failedHere].findLast(([target]) => live.has(targetStart(target)));
            if (failure) {
                const reason = failure[1] ? `（${failure[1]}）` : '';
                throw new Error(`上下文自动压缩失败${reason}，预估输入仍超限（${detail}）。原文已保留，请稍后重试或检查记忆模型设置。`);
            }
            throw new Error(`资料太多，超过了模型一次能读的量（${detail}）。原文已保留，可分段读取或换用窗口更大的模型。`);
        }
        return transform ? transform(state.messages, signal) : state.messages;
    };
    const extendedBudget = config.reasoning === "max" ? 32768 : config.reasoning === "xhigh" ? 24576 : undefined;
    // Anthropic prompt caching: ask for the 1 h tier (cache_control ttl "1h" on the system prompt, the history and the
    // tools) so a conversation that comes back within the idle window of background maintenance still hits the cache.
    // The SDK reads this from the request options (or, only as a fallback, from PI_CACHE_RETENTION); other protocols have no marker to set.
    if (config.provider === "anthropic") {
        const stream = session.agent.streamFunction;
        // The SDK's budget-based Anthropic requests use the high budget for both extended levels.
        session.agent.streamFunction = (requestModel, context, options) => stream(requestModel, context, {
            ...options, cacheRetention: "long",
            ...(extendedBudget && { thinkingBudgets: { ...options?.thinkingBudgets, high: extendedBudget } }),
        });
    }
    let streamedLength = 0;
    let finalStart = 0;
    let startsParagraph = false;
    session.subscribe((event) => {
        if (event.type === "message_start" && event.message.role === "assistant")
            finalStart = streamedLength;
        if (event.type === "message_update" && event.assistantMessageEvent.type === "text_delta") {
            const delta = event.assistantMessageEvent.delta;
            if (delta) {
                const text = startsParagraph ? "\n\n" + delta : delta;
                send({ type: "delta", text });
                streamedLength += text.length;
                startsParagraph = false;
            }
        }
        if (event.type === "message_end" && event.message.role === "assistant") {
            startsParagraph = streamedLength > 0;
            const usage = event.message.usage;
            if (event.message.stopReason !== 'error' && event.message.stopReason !== 'aborted') {
                config.cacheReceipt = { at: Date.now(), tokens: usage.cacheRead + usage.cacheWrite };
            }
            send({ type: "snapshot", invokeId: activeInvoke, inputTokens: event.message.usage.input + event.message.usage.cacheRead + event.message.usage.cacheWrite, estimatedTokens: requestEstimate, cacheRead: event.message.usage.cacheRead, cacheWrite: event.message.usage.cacheWrite, outputTokens: event.message.usage.output, modelStatus: event.message.stopReason === "error" ? "failed" : event.message.stopReason === "aborted" ? "cancelled" : "succeeded" });
        }
        if (event.type === "tool_execution_start" && !event.parentToolCallId && event.toolName !== "broker" && !isBridgedExtensionTool(event.toolName)) {
            const source = manager.getBranch().findLast((entry) => entry.type === "message" && entry.message.role === "assistant" && entry.message.content.some((p) => p.type === "toolCall" && p.id === event.toolCallId));
            send({
                type: "extension_tool",
                phase: "start",
                providerId: event.toolCallId,
                entryId: source?.type === "message" ? source.id : undefined,
                toolName: event.toolName,
                args: event.args && typeof event.args === "object" && !Array.isArray(event.args) ? event.args : {},
            });
        }
        if (event.type === "tool_execution_end" && !event.parentToolCallId && event.toolName !== "broker" && !isBridgedExtensionTool(event.toolName)) {
            send({
                type: "extension_tool",
                phase: "end",
                providerId: event.toolCallId,
                toolName: event.toolName,
                result: serializeExtensionResult(event.result, event.isError),
                isError: event.isError,
            });
        }
    });
    const originalFetch = globalThis.fetch, endpoint = new URL(config.endpoint);
    let httpFailure;
    let requestFailure;
    globalThis.fetch = async (input, init) => {
        // A rejected request has no invoice. Never let the SDK's error event
        // overwrite the preceding successful request's receipt or usage.
        activeInvoke = undefined;
        requestEstimate = undefined;
        httpFailure = undefined;
        requestFailure = undefined;
        const url = new URL(typeof input === "string" ? input : input instanceof URL ? input.href : input.url);
        let sending = false;
        try {
            if (url.origin !== endpoint.origin || url.username || url.password || !url.pathname.startsWith(endpoint.pathname.replace(/\/$/, "") + "/"))
                throw new Error("Blocked model network destination");
            const permit = await rpc({ type: "request", entries: snapshot(), inputs: [...projected], purpose });
            activeInvoke = permit.invokeId;
            if (typeof init?.body !== "string")
                throw new Error("Unsupported model request body");
            const payload = JSON.parse(init.body);
            refreshExtensionState();
            // Count the refreshed prompt and recalled memory on subsequent tool continuations.
            config.systemPrompt = permit.systemPrompt;
            if (purpose === 'answer')
                config.volatilePrompt = permit.volatilePrompt;
            applyRequestPrompt(config.provider, payload, {
                volatilePrompt: purpose === 'answer' ? permit.volatilePrompt : '',
                systemPrompt: withExtensionPrompt(permit.systemPrompt),
            });
            const estimated = tokens(payload);
            requestEstimate = estimated;
            const available = Math.floor(config.contextWindow - estimated - 256);
            const outputKey = config.provider !== 'anthropic' && payload.max_completion_tokens !== undefined ? 'max_completion_tokens' : 'max_tokens';
            const requested = Number(payload[outputKey] ?? config.maxOutputTokens);
            if (available < 256 || (purpose === 'compact' && (estimated >= config.contextWindow * .9 || available < requested))) {
                throw new Error('当前请求超出上下文窗口，原文已保留');
            }
            payload[outputKey] = Math.min(requested, available);
            const body = JSON.stringify(payload);
            sending = true;
            const requestInit = { ...init, body, redirect: "error", signal: init?.signal ? AbortSignal.any([init.signal, AbortSignal.timeout(180_000)]) : AbortSignal.timeout(180_000) };
            const response = config.restrictPrivateNetwork
                ? await publicFetch(input, requestInit, {
                    allowHttp: false,
                    ...(config.allowedPrivateModelHosts?.length ? { allowPrivateHosts: config.allowedPrivateModelHosts } : {}),
                })
                : await originalFetch(input, requestInit);
            if (!response.ok)
                httpFailure = { status: response.status, address: url.origin + url.pathname };
            return response;
        }
        catch (error) {
            // Provider SDKs flatten fetch exceptions (including Core's budget or
            // policy rejection) to "Connection error." Preserve the real boundary.
            requestFailure = error instanceof PublicNetGuardError ? error : sending ? modelConnectionError(error, url) : error instanceof Error ? error : new Error("Core 拒绝了模型请求");
            throw error;
        }
    };
    // Use the same SDK serializer and provider as chat, but never enter the Agent loop.
    // Tool declarations remain part of the prefix. No proposal is dispatched or appended to the session.
    prefixSummary = async (prefix, refs, maxTokens, signal) => {
        const instruction = '仅整理以上历史，不执行工具，不回答旧请求，不推断授权。保留用户目标、有效约束、决定、工具结果与未完成事项。' +
            '仅输出 JSON {"history":"分段历史摘要"}。下列引用按消息顺序排列，按需引用原文。\n' + refs.join(' ');
        const messages = convertToLlm([...prefix, { role: 'user', content: instruction, timestamp: Date.now() }]);
        if (tokens(messages) + maxTokens + CONTEXT_OVERHEAD >= config.contextWindow)
            return;
        purpose = 'compact';
        activeInvoke = undefined;
        let receipt = { type: 'snapshot', purpose: 'compact', modelStatus: 'failed', inputTokens: 0, outputTokens: 0 };
        try {
            const result = await runtime.completeSimple(model, { messages }, {
                signal, maxTokens, maxRetries: 0, fetch: globalThis.fetch,
                reasoning: config.reasoning === 'off' ? undefined : config.reasoning,
                ...(config.provider === 'anthropic' && { cacheRetention: 'long',
                    ...(extendedBudget && { thinkingBudgets: { high: extendedBudget } }) }),
            });
            const usage = result.usage;
            receipt = { ...receipt, inputTokens: usage.input + usage.cacheRead + usage.cacheWrite,
                cacheRead: usage.cacheRead, cacheWrite: usage.cacheWrite, outputTokens: usage.output };
            if (!activeInvoke || result.stopReason !== 'stop' || result.content.some(part => part.type === 'toolCall'))
                return;
            const text = result.content.flatMap(part => part.type === 'text' ? [part.text] : []).join('').trim();
            const history = JSON.parse(text.replace(/^```(?:json)?\s*/i, '').replace(/\s*```$/, ''))?.history;
            if (typeof history !== 'string' || !history.trim() || tokens(history) >= tokens(prefix.slice(1)))
                return;
            receipt.modelStatus = 'succeeded';
            return { prefixHistory: history, invokeId: activeInvoke };
        }
        catch (error) {
            if (stopped || signal?.aborted)
                throw error;
            return;
        }
        finally {
            const invokeId = activeInvoke;
            purpose = 'answer';
            activeInvoke = undefined;
            requestEstimate = undefined;
            requestFailure = undefined;
            httpFailure = undefined;
            if (invokeId && !stopped)
                await rpc({ ...receipt, invokeId });
        }
    };
    try {
        await session.agent.continue();
        const last = manager.buildSessionContext().messages.at(-1);
        if (last?.role !== "assistant" || last.stopReason !== "stop") {
            if (httpFailure?.status === 503 || httpFailure?.status === 529)
                throw new Error(SERVICE_BUSY);
            if (httpFailure?.status === 504)
                throw new Error(`模型服务返回 504。请求地址：${httpFailure.address}`);
            if (httpFailure && httpFailure.status >= 500)
                throw new Error(`模型服务连接失败（HTTP ${httpFailure.status}）。请求地址：${httpFailure.address}`);
            const detail = last?.role === "assistant" ? last.errorMessage ?? "Model did not finish" : "Model did not finish";
            if (httpFailure?.status === 404)
                throw new Error(`模型服务返回 404。请求地址：${httpFailure.address}。请检查 API 基础地址（OpenAI 兼容地址通常包含 /v1）、API 协议和模型 ID。`);
            throw requestFailure ?? new Error(detail);
        }
        const result = last.content.filter((p) => p.type === "text").map((p) => p.text).join("\n");
        // Only entries actually consumed by the SDK are acknowledged, not the
        // volatile steering queue. New input arriving at this boundary stays pending.
        const inputs = manager.getBranch().filter((e) => e.type === "custom_message" && e.customType === "nex.input").map((e) => e.details?.inputId).filter((x) => typeof x === "string");
        manager.appendCustomEntry("nex.settled", { inputs, text: result });
        // Wait for Core's durable acknowledgement before closing IPC. A large
        // snapshot can otherwise still be buffered when the process disconnects.
        await rpc({ type: "done", entries: snapshot(), inputs, text: result, progressLength: finalStart });
    }
    catch (error) {
        throw requestFailure ?? error;
    }
    finally {
        globalThis.fetch = originalFetch;
        session.dispose();
    }
}
process.on("message", (message) => {
    if (message.type === "start" && message.config && !started) {
        started = true;
        void main(message.config).catch((error) => {
            const detail = error instanceof Error ? error.message : String(error);
            send({ type: "error", error: config?.apiKey ? detail.split(config.apiKey).join("[redacted]") : detail });
        }).finally(() => process.disconnect?.());
    }
    if (message.type === "reply" && message.requestId) {
        const pending = replies.get(message.requestId);
        replies.delete(message.requestId);
        if (message.error)
            pending?.reject(new Error(message.error));
        else
            pending?.resolve(message.result);
    }
    if (message.type === "steer" && message.input)
        project(message.input, true);
    if (message.type === "stop") {
        stopped = true;
        session?.agent.abort();
        maintenance?.abort();
        for (const p of replies.values())
            p.reject(new Error("Cancelled"));
    }
});
process.once("disconnect", () => { stopped = true; session?.agent.abort(); maintenance?.abort(); for (const p of replies.values())
    p.reject(new Error("Core disconnected")); process.exit(0); });
