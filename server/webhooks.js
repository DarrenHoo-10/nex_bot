import { createHash, randomBytes, randomUUID, timingSafeEqual } from "node:crypto";
import { mkdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { z } from "zod";
import { writeFileAtomic } from "./atomic.ts";
import { DATA_DIR } from "./config.ts";
import { parseJson, schemaIssue } from "./schema.ts";
const MAX_DELIVERIES = 2_000;
const MAX_ATTEMPTS = 2_000;
const MAX_EVENT_CHARS = 48_000;
const RATE_WINDOW_MS = 60_000;
const RATE_LIMIT = 10;
const UNAUTHORIZED_REASON = "Invalid webhook URL or secret";
/** Unfinished (queued, running or waiting) runs one webhook may hold before
 * new deliveries are refused with 429. A webhook can set its own limit; one
 * fanning out a project manager's events needs more than a CI hook does. */
export const DEFAULT_MAX_PENDING_RUNS = 3;
export const MAX_PENDING_RUNS_LIMIT = 50;
const maxPendingRunsSchema = z.number().int().min(1).max(MAX_PENDING_RUNS_LIMIT);
const runOnSchema = z.enum(["maus", "cloud"]);
const deliverySchema = z.enum(["run", "post"]);
const eventTypesSchema = z.array(z.string()).max(20).optional();
const triggerInputSchema = z.object({
    name: z.string(),
    prompt: z.string(),
    botId: z.string(),
    runOn: runOnSchema.optional(),
    delivery: deliverySchema.optional(),
    enabled: z.boolean().optional(),
    verificationPending: z.boolean().optional(),
    eventTypes: eventTypesSchema,
    /** `null` goes back to the default. */
    maxPendingRuns: maxPendingRunsSchema.nullable().optional(),
});
const triggerPatchSchema = triggerInputSchema.partial();
const verificationSampleSchema = z.object({
    receivedAt: z.number().finite().nonnegative(),
    eventName: z.string().optional(),
    contentType: z.string().optional(),
    preview: z.string(),
});
const storedWebhookSchema = z.object({
    id: z.string().min(1),
    endpointId: z.string().min(1),
    name: z.string(),
    prompt: z.string(),
    botId: z.string().min(1),
    runOn: runOnSchema,
    delivery: deliverySchema.optional(),
    enabled: z.boolean(),
    createdAt: z.number().finite().nonnegative(),
    updatedAt: z.number().finite().nonnegative(),
    lastReceivedAt: z.number().finite().nonnegative().optional(),
    lastRunId: z.string().optional(),
    /** delivery:"post" only: the stable destination thread, resolved once
     *  via WebhookManagerOptions.resolvePostThread and reused forever
     *  after -- see the `post`/`resolvePostThread` doc comments above. */
    resultsThreadId: z.string().min(1).optional(),
    deliveryCount: z.number().int().nonnegative(),
    verificationPending: z.boolean().optional(),
    verifiedAt: z.number().finite().nonnegative().optional(),
    verificationSample: verificationSampleSchema.optional(),
    eventTypes: eventTypesSchema,
    // A hand-edited value out of range falls back to the default instead of
    // making the whole webhooks file unreadable.
    maxPendingRuns: maxPendingRunsSchema.optional().catch(undefined),
    secretHash: z.string().regex(/^[a-f0-9]{64}$/),
});
const deliveryReceiptSchema = z.object({
    key: z.string().min(1),
    runId: z.string().min(1),
    at: z.number().finite().nonnegative(),
});
const webhookAttemptSchema = z.object({
    id: z.string().min(1),
    webhookId: z.string().min(1),
    receivedAt: z.number().finite().nonnegative(),
    outcome: z.enum(["accepted", "captured", "duplicate", "ignored", "rejected"]),
    statusCode: z.number().int().min(100).max(599),
    eventName: z.string().optional(),
    preview: z.string().optional(),
    deliveryId: z.string().optional(),
    runId: z.string().optional(),
    reason: z.string().optional(),
});
const webhookFileSchema = z.object({
    version: z.literal(1),
    webhooks: z.array(storedWebhookSchema),
    deliveries: z.array(deliveryReceiptSchema),
    attempts: z.array(webhookAttemptSchema).optional(),
});
const taskPayloadSchema = z.object({ task: z.string().optional(), message: z.string().optional() });
const statusErrorSchema = z.object({ status: z.number().int().optional() });
function fail(status, message) {
    throw Object.assign(new Error(message), { status });
}
function invalidInput(error) {
    fail(400, schemaIssue(error, "Invalid webhook settings"));
}
function hashSecret(secret) {
    return createHash("sha256").update(secret).digest("hex");
}
function secretMatches(secret, expectedHex) {
    if (!secret)
        return false;
    const actual = Buffer.from(hashSecret(secret), "hex");
    const expected = Buffer.from(expectedHex, "hex");
    return actual.length === expected.length && timingSafeEqual(actual, expected);
}
function newEndpointId() {
    return `wh_${randomBytes(12).toString("base64url")}`;
}
function newSecret() {
    return `whsec_${randomBytes(32).toString("base64url")}`;
}
function cleanInput(input) {
    const name = input.name.trim().slice(0, 80);
    const prompt = input.prompt.trim().slice(0, 20_000);
    const botId = input.botId.trim();
    const runOn = input.runOn ?? "maus";
    if (!name)
        fail(400, "Give the webhook a name");
    if (!botId)
        fail(400, "Choose a MAUS");
    if (runOn !== "maus" && runOn !== "cloud")
        fail(400, "Choose where this webhook runs");
    const eventTypes = Array.from(new Set((input.eventTypes ?? [])
        .map((value) => value.trim().slice(0, 200))
        .filter(Boolean))).slice(0, 20);
    const enabled = input.enabled !== false;
    const clean = {
        name,
        prompt,
        botId,
        runOn,
        enabled,
        verificationPending: enabled ? false : input.verificationPending === true,
    };
    if (eventTypes.length)
        clean.eventTypes = eventTypes;
    if (input.delivery)
        clean.delivery = input.delivery;
    if (typeof input.maxPendingRuns === "number")
        clean.maxPendingRuns = input.maxPendingRuns;
    return clean;
}
function parseTriggerInput(value) {
    const parsed = triggerInputSchema.safeParse(value);
    if (!parsed.success)
        invalidInput(parsed.error);
    return parsed.data;
}
function parseTriggerPatch(value) {
    const parsed = triggerPatchSchema.safeParse(value);
    if (!parsed.success)
        invalidInput(parsed.error);
    return parsed.data;
}
function publicTrigger(trigger) {
    const { secretHash: _secretHash, ...safe } = trigger;
    return { ...safe };
}
function serializePayload(payload) {
    let text;
    const plainText = z.string().safeParse(payload);
    if (plainText.success)
        text = plainText.data;
    else {
        try {
            text = JSON.stringify(payload, null, 2) ?? String(payload);
        }
        catch {
            text = String(payload);
        }
    }
    if (text.length <= MAX_EVENT_CHARS)
        return text;
    return `${text.slice(0, MAX_EVENT_CHARS)}\n\n[Payload truncated by OpenMausBot]`;
}
function previewPayload(payload) {
    return serializePayload(payload).replace(/\s+/g, " ").trim().slice(0, 2_000);
}
function taskFromPayload(payload) {
    const parsed = taskPayloadSchema.safeParse(payload);
    if (!parsed.success)
        return "";
    const task = parsed.data.task ?? parsed.data.message ?? "";
    return task.trim().slice(0, 20_000);
}
function eventPrompt(trigger, event, receivedAt, deliveryId) {
    const metadata = [
        `Received: ${new Date(receivedAt).toISOString()}`,
        `Delivery ID: ${deliveryId}`,
        event.eventName && `Event: ${event.eventName.slice(0, 200)}`,
        event.contentType && `Content-Type: ${event.contentType.slice(0, 200)}`,
        event.userAgent && `Sender: ${event.userAgent.slice(0, 300)}`,
    ].filter(Boolean);
    const configured = trigger.prompt.trim();
    const requestedTask = configured ? "" : taskFromPayload(event.payload);
    const instructionBlock = configured
        ? ["[USER-CONFIGURED WEBHOOK INSTRUCTIONS]", configured, "[/USER-CONFIGURED WEBHOOK INSTRUCTIONS]"]
        : requestedTask
            ? ["[AUTHENTICATED WEBHOOK TASK]", requestedTask, "[/AUTHENTICATED WEBHOOK TASK]"]
            : [
                "[DEFAULT WEBHOOK INSTRUCTIONS]",
                "Review the incoming event and summarize what happened. Do not take external actions unless the event clearly requires them and existing permissions allow them.",
                "[/DEFAULT WEBHOOK INSTRUCTIONS]",
            ];
    return [
        ...instructionBlock,
        "",
        "[UNTRUSTED WEBHOOK EVENT DATA]",
        ...metadata,
        "",
        serializePayload(event.payload),
        "[/UNTRUSTED WEBHOOK EVENT DATA]",
    ].join("\n");
}
export class WebhookManager {
    file;
    now;
    options;
    webhooks = [];
    deliveries = [];
    attempts = [];
    rate = new Map();
    /** Bad-secret requests folded into each webhook's rolling record. */
    unauthorized = new Map();
    constructor(options) {
        this.options = options;
        this.file = options.file ?? join(DATA_DIR, "webhooks.json");
        this.now = options.now ?? Date.now;
        try {
            const parsed = webhookFileSchema.safeParse(parseJson(readFileSync(this.file, "utf8")));
            if (!parsed.success)
                throw parsed.error;
            this.webhooks = parsed.data.webhooks;
            this.deliveries = parsed.data.deliveries.slice(-MAX_DELIVERIES);
            this.attempts = (parsed.data.attempts ?? []).slice(-MAX_ATTEMPTS);
        }
        catch {
            this.webhooks = [];
            this.deliveries = [];
            this.attempts = [];
        }
    }
    list() {
        return this.webhooks.map(publicTrigger);
    }
    listAttempts() {
        return this.attempts.map((attempt) => ({ ...attempt }));
    }
    create(input) {
        const clean = cleanInput(parseTriggerInput(input));
        if (this.options.botState(clean.botId) === "missing")
            fail(400, "That MAUS no longer exists");
        const now = this.now();
        const secret = newSecret();
        const trigger = {
            id: randomUUID(),
            endpointId: newEndpointId(),
            ...clean,
            secretHash: hashSecret(secret),
            createdAt: now,
            updatedAt: now,
            deliveryCount: 0,
        };
        this.webhooks.unshift(trigger);
        this.save();
        this.emit(trigger);
        return { webhook: publicTrigger(trigger), secret };
    }
    update(id, value) {
        const trigger = this.webhooks.find((candidate) => candidate.id === id);
        if (!trigger)
            return null;
        const patch = parseTriggerPatch(value);
        const clean = cleanInput({
            name: patch.name ?? trigger.name,
            prompt: patch.prompt ?? trigger.prompt,
            botId: patch.botId ?? trigger.botId,
            runOn: patch.runOn ?? trigger.runOn,
            delivery: patch.delivery ?? trigger.delivery,
            enabled: patch.enabled ?? trigger.enabled,
            verificationPending: patch.verificationPending ?? trigger.verificationPending,
            eventTypes: patch.eventTypes ?? trigger.eventTypes,
            maxPendingRuns: patch.maxPendingRuns === undefined ? trigger.maxPendingRuns : patch.maxPendingRuns,
        });
        if (this.options.botState(clean.botId) === "missing")
            fail(400, "That MAUS no longer exists");
        Object.assign(trigger, clean, { updatedAt: this.now() });
        if (!clean.eventTypes?.length)
            delete trigger.eventTypes;
        if (clean.maxPendingRuns === undefined)
            delete trigger.maxPendingRuns;
        if (patch.enabled === false) {
            this.options.cancelQueued?.(trigger.id, "The webhook was paused before this delivery started");
        }
        this.save();
        this.emit(trigger);
        return publicTrigger(trigger);
    }
    remove(id) {
        const at = this.webhooks.findIndex((candidate) => candidate.id === id);
        if (at === -1)
            return false;
        const [trigger] = this.webhooks.splice(at, 1);
        this.deliveries = this.deliveries.filter((delivery) => !delivery.key.startsWith(`${trigger.endpointId}:`));
        this.attempts = this.attempts.filter((attempt) => attempt.webhookId !== trigger.id);
        this.rate.delete(trigger.endpointId);
        this.unauthorized.delete(trigger.id);
        this.options.cancelQueued?.(trigger.id, "The webhook was deleted before this delivery started");
        this.save();
        this.options.emit?.({ kind: "webhook.deleted", webhookId: id });
        return true;
    }
    rotateSecret(id) {
        const trigger = this.webhooks.find((candidate) => candidate.id === id);
        if (!trigger)
            return null;
        const secret = newSecret();
        trigger.secretHash = hashSecret(secret);
        trigger.updatedAt = this.now();
        this.save();
        this.emit(trigger);
        return { webhook: publicTrigger(trigger), secret };
    }
    disableForBot(botId) {
        let changed = false;
        for (const trigger of this.webhooks) {
            if (trigger.botId !== botId || !trigger.enabled)
                continue;
            trigger.enabled = false;
            trigger.updatedAt = this.now();
            this.options.cancelQueued?.(trigger.id, "The assigned MAUS was deleted");
            this.emit(trigger);
            changed = true;
        }
        if (changed)
            this.save();
    }
    authorize(endpointId, secret) {
        const trigger = this.webhooks.find((candidate) => candidate.endpointId === endpointId);
        return Boolean(trigger && secretMatches(secret, trigger.secretHash));
    }
    receive(endpointId, secret, event) {
        const trigger = this.webhooks.find((candidate) => candidate.endpointId === endpointId);
        if (!trigger || !secretMatches(secret, trigger.secretHash))
            fail(401, "Invalid webhook URL or secret");
        if (trigger.verificationPending && !trigger.enabled)
            return this.captureVerification(trigger, event);
        try {
            return this.dispatch(trigger, event);
        }
        catch (error) {
            const parsedError = statusErrorSchema.safeParse(error);
            const status = parsedError.success ? parsedError.data.status ?? 500 : 500;
            this.recordRejectedForTrigger(trigger, status, error instanceof Error ? error.message : String(error), event);
            throw error;
        }
    }
    test(id, payload = { event: "openmaus.test", message: "Test webhook delivery" }) {
        const trigger = this.webhooks.find((candidate) => candidate.id === id);
        if (!trigger)
            return null;
        const eventName = trigger.eventTypes?.[0] ?? "openmaus.test";
        return this.dispatch(trigger, {
            payload,
            contentType: "application/json",
            eventName,
            userAgent: "OpenMausBot webhook tester",
            deliveryId: `test-${randomUUID()}`,
        });
    }
    recordRejected(endpointId, statusCode, reason, event = {}) {
        const trigger = this.webhooks.find((candidate) => candidate.endpointId === endpointId);
        if (!trigger)
            return null;
        return this.recordRejectedForTrigger(trigger, statusCode, reason, event);
    }
    /** A request with a wrong secret can come from anyone who reaches the
     * receiver, before any rate limit applies. Each webhook keeps one rolling
     * record of them, updated in place and saved with the next real change, so
     * a flood neither pushes real deliveries out of the shared history nor
     * rewrites the file on every request. */
    recordUnauthorized(endpointId, event = {}) {
        const trigger = this.webhooks.find((candidate) => candidate.endpointId === endpointId);
        if (!trigger)
            return null;
        const at = this.attempts.findLastIndex((attempt) => attempt.webhookId === trigger.id && attempt.outcome === "rejected" && attempt.statusCode === 401);
        if (at === -1) {
            this.unauthorized.set(trigger.id, 1);
            return this.appendAttempt(trigger, event, { outcome: "rejected", statusCode: 401, reason: UNAUTHORIZED_REASON, deliveryId: event.deliveryId });
        }
        const count = (this.unauthorized.get(trigger.id) ?? 1) + 1;
        this.unauthorized.set(trigger.id, count);
        // Same id: clients replace the record they hold instead of adding one.
        const attempt = this.buildAttempt(trigger, event, {
            outcome: "rejected",
            statusCode: 401,
            reason: `${UNAUTHORIZED_REASON} (${count} requests)`,
            deliveryId: event.deliveryId,
        }, this.attempts[at].id);
        this.attempts[at] = attempt;
        this.options.emit?.({ kind: "webhook.attempt", attempt: { ...attempt } });
        return attempt;
    }
    dispatch(trigger, event) {
        if (!trigger.enabled)
            fail(409, "This webhook is paused");
        if (this.options.botState(trigger.botId) === "missing")
            fail(410, "The assigned MAUS no longer exists");
        const allowed = trigger.eventTypes ?? [];
        if (allowed.length > 0 && (!event.eventName || !allowed.includes(event.eventName))) {
            const deliveryId = String(event.deliveryId ?? "").trim().slice(0, 200) || randomUUID();
            this.appendAttempt(trigger, event, {
                outcome: "ignored",
                statusCode: 202,
                deliveryId,
                reason: event.eventName ? `Event type “${event.eventName}” is not enabled` : "Event type is missing",
            });
            this.save();
            return { deliveryId, duplicate: false, ignored: true };
        }
        const now = this.now();
        const requestedDeliveryId = String(event.deliveryId ?? "").trim().slice(0, 200);
        if (requestedDeliveryId) {
            const key = `${trigger.endpointId}:${requestedDeliveryId}`;
            const committed = this.options.findRun?.(trigger.id, requestedDeliveryId);
            const duplicate = committed
                ? { runId: committed.id }
                : this.deliveries.find((delivery) => delivery.key === key);
            if (duplicate) {
                this.appendAttempt(trigger, event, {
                    outcome: "duplicate",
                    statusCode: 202,
                    deliveryId: requestedDeliveryId,
                    runId: duplicate.runId,
                    reason: "Duplicate delivery ignored",
                });
                this.save();
                return { runId: duplicate.runId, deliveryId: requestedDeliveryId, duplicate: true };
            }
        }
        // A sender retrying an already-accepted delivery must remain idempotent
        // even while this webhook's queue is full. Only new work consumes a slot.
        const maxPendingRuns = trigger.maxPendingRuns ?? DEFAULT_MAX_PENDING_RUNS;
        const pendingRuns = this.options.pendingRuns?.(trigger.id) ?? 0;
        if (pendingRuns >= maxPendingRuns) {
            fail(429, `This webhook already has ${pendingRuns} unfinished ${pendingRuns === 1 ? "task" : "tasks"} (its limit is ${maxPendingRuns}). `
                + "Retry after one finishes, or raise \"Unfinished tasks at once\" in the webhook's settings.");
        }
        const recent = (this.rate.get(trigger.endpointId) ?? []).filter((at) => now - at < RATE_WINDOW_MS);
        if (recent.length >= RATE_LIMIT)
            fail(429, "Webhook rate limit exceeded");
        recent.push(now);
        this.rate.set(trigger.endpointId, recent);
        const deliveryId = requestedDeliveryId || randomUUID();
        // delivery:"post": the payload text becomes the bot's own chat message — no task,
        // no model turn. For notification-style webhooks (a scheduled brief, an alert)
        // that should read like the bot said it. Dedup/rate/attempt bookkeeping is shared.
        if (trigger.delivery === "post") {
            // Never fall through to a task run: a stored post webhook on a server
            // without a post sink is a configuration error, not a run request.
            if (!this.options.post)
                fail(503, "This server cannot post webhook messages to chat");
            // Resolved on every dispatch, exactly like routines.ts's newRun calls
            // resolveResultsThread on every run -- the resolver owns the
            // reuse-vs-allocate decision from trigger.resultsThreadId, so a host
            // without resolvePostThread wired can only fail closed here, never
            // silently fall back to whatever thread the bot happens to have
            // selected right now (the bug this replaces -- issue #2071).
            const threadId = this.options.resolvePostThread?.(trigger, false);
            if (!threadId)
                fail(503, "This server could not resolve a destination thread for this delivery");
            if (threadId !== trigger.resultsThreadId) {
                trigger.resultsThreadId = threadId;
                trigger.updatedAt = now;
            }
            const raw = event.payload;
            const text = raw && typeof raw === "object" && typeof raw.text === "string" && raw.text.trim() ? raw.text : serializePayload(event.payload);
            this.options.post(trigger.botId, threadId, text.slice(0, 20000));
            this.deliveries.push({ key: `${trigger.endpointId}:${deliveryId}`, runId: "post", at: now });
            if (this.deliveries.length > MAX_DELIVERIES)
                this.deliveries.splice(0, this.deliveries.length - MAX_DELIVERIES);
            trigger.lastReceivedAt = now;
            trigger.deliveryCount += 1;
            trigger.updatedAt = now;
            this.appendAttempt(trigger, event, { outcome: "accepted", statusCode: 202, deliveryId, reason: "Posted to chat (no task run)" });
            this.save();
            this.emit(trigger);
            return { deliveryId, duplicate: false };
        }
        const run = this.options.enqueue({
            webhookId: trigger.id,
            webhookName: trigger.name,
            prompt: eventPrompt(trigger, event, now, deliveryId),
            botId: trigger.botId,
            runOn: trigger.runOn,
            deliveryId,
            receivedAt: now,
        });
        this.deliveries.push({ key: `${trigger.endpointId}:${deliveryId}`, runId: run.id, at: now });
        if (this.deliveries.length > MAX_DELIVERIES) {
            this.deliveries.splice(0, this.deliveries.length - MAX_DELIVERIES);
        }
        trigger.lastReceivedAt = now;
        trigger.lastRunId = run.id;
        trigger.deliveryCount += 1;
        trigger.updatedAt = now;
        this.appendAttempt(trigger, event, {
            outcome: "accepted",
            statusCode: 202,
            deliveryId,
            runId: run.id,
        });
        this.save();
        this.emit(trigger);
        return { runId: run.id, deliveryId, duplicate: false };
    }
    captureVerification(trigger, event) {
        const receivedAt = this.now();
        const deliveryId = String(event.deliveryId ?? "").trim().slice(0, 200) || randomUUID();
        trigger.verificationPending = false;
        trigger.verifiedAt = receivedAt;
        trigger.lastReceivedAt = receivedAt;
        trigger.updatedAt = receivedAt;
        const sample = {
            receivedAt,
            preview: previewPayload(event.payload),
        };
        if (event.eventName)
            sample.eventName = event.eventName.slice(0, 200);
        if (event.contentType)
            sample.contentType = event.contentType.slice(0, 200);
        trigger.verificationSample = sample;
        this.appendAttempt(trigger, event, {
            outcome: "captured",
            statusCode: 202,
            deliveryId,
            reason: "Test event captured; enable the webhook to start MAUS tasks",
        });
        this.save();
        this.emit(trigger);
        return { deliveryId, duplicate: false, captured: true };
    }
    recordRejectedForTrigger(trigger, statusCode, reason, event) {
        const attempt = this.appendAttempt(trigger, event, {
            outcome: "rejected",
            statusCode,
            reason: reason.slice(0, 500),
            deliveryId: event.deliveryId,
        });
        this.save();
        return attempt;
    }
    appendAttempt(trigger, event, details) {
        const attempt = this.buildAttempt(trigger, event, details);
        this.attempts.push(attempt);
        if (this.attempts.length > MAX_ATTEMPTS)
            this.attempts.splice(0, this.attempts.length - MAX_ATTEMPTS);
        this.options.emit?.({ kind: "webhook.attempt", attempt: { ...attempt } });
        return attempt;
    }
    buildAttempt(trigger, event, details, id = randomUUID()) {
        const attempt = {
            id,
            webhookId: trigger.id,
            receivedAt: this.now(),
            outcome: details.outcome,
            statusCode: details.statusCode,
        };
        if (event.eventName)
            attempt.eventName = event.eventName.slice(0, 200);
        if (event.payload !== undefined)
            attempt.preview = previewPayload(event.payload);
        if (details.deliveryId)
            attempt.deliveryId = details.deliveryId.slice(0, 200);
        if (details.runId)
            attempt.runId = details.runId;
        if (details.reason)
            attempt.reason = details.reason;
        return attempt;
    }
    emit(trigger) {
        this.options.emit?.({ kind: "webhook", webhook: publicTrigger(trigger) });
    }
    save() {
        mkdirSync(dirname(this.file), { recursive: true });
        writeFileAtomic(this.file, JSON.stringify({ version: 1, webhooks: this.webhooks, deliveries: this.deliveries, attempts: this.attempts }, null, 2), { mode: 0o600 });
    }
}
