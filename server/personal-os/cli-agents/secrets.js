// NexAgent `nex secret` Core service.
// Bridges device-forwarded `cli.secret.call` RPCs to the user's Vault, projects
// pending secret fill/reveal cards into CliAgentHub requests, prompts for user
// confirmation on destructive/overwrite CLI calls (`put --update`, `delete`),
// and wakes CLI sessions when the user completes a fill card.
//
// Plaintext iron law: NEVER log request args, material responses, or values;
// `material` is returned strictly in-memory over the encrypted DCP socket and
// never written to any ledger table.
import { randomUUID } from "node:crypto";
import { cliKey, parseCliKey, } from "../../../shared/cli-agents.ts";
import { SECRET_ID_RE, } from "../../../shared/secrets.ts";
import { now } from "../store.ts";
import { VaultError } from "../vault.ts";
const CONFIRM_TOOL_PREFIX = "nexbot:secret:";
const CONFIRM_TOOL = "nexbot:secret:confirm";
const CLI_SECRET_PREFIX = "cli:";
const DEFAULT_WAIT_MS = 540_000;
const CONFIRM_TTL_MS = 10 * 60_000;
/** How long a `--wait` answer may go unacknowledged before the session wakeup delivers it instead. */
const ACK_WAIT_MS = 30_000;
function asKey(value) {
    return value;
}
function parseSessionKeyFromRequester(requester) {
    if (!requester.startsWith(CLI_SECRET_PREFIX))
        return null;
    const candidate = requester.slice(CLI_SECRET_PREFIX.length);
    return parseCliKey(candidate) ? asKey(candidate) : null;
}
function formatItemLine(item) {
    const fields = item.form.fields.map((f) => `${f.key}(${f.type})`).join(", ");
    return `${item.id}  v${item.version}  ${item.scene}  [${fields}]`;
}
export class CliSecretService {
    hub;
    store;
    vault;
    workbench;
    fillWaiters = new Map();
    /** `--wait` answers handed to the hub whose CLI has not acknowledged them; their wakeup stays queued meanwhile. */
    ackWaiters = new Map();
    confirmWaiters = new Map();
    unsubCall;
    unsubAnswer;
    constructor(hub, store, vault, workbench) {
        this.hub = hub;
        this.store = store;
        this.vault = vault;
        this.workbench = workbench;
        this.unsubCall = hub.onSecretCall((deviceId, ref, command, args) => this.handle(deviceId, ref, command, args));
        this.unsubAnswer = hub.onCoreAnswer(async (request, decision) => {
            const waiter = this.confirmWaiters.get(request.id);
            if (waiter) {
                this.confirmWaiters.delete(request.id);
                clearTimeout(waiter.timer);
                waiter.resolve(decision === "allow");
            }
            return { outcome: "ok" };
        }, CONFIRM_TOOL_PREFIX);
        hub.secretRequestsProvider = (key) => this.pendingCards(key);
    }
    close() {
        this.unsubCall();
        this.unsubAnswer();
        if (this.hub.secretRequestsProvider)
            this.hub.secretRequestsProvider = null;
        for (const [id, waiter] of this.fillWaiters) {
            clearTimeout(waiter.timer);
            waiter.resolve({ status: "timeout" });
            this.fillWaiters.delete(id);
        }
        for (const waiter of this.ackWaiters.values())
            clearTimeout(waiter.timer);
        this.ackWaiters.clear();
        for (const [id, waiter] of this.confirmWaiters) {
            clearTimeout(waiter.timer);
            waiter.resolve(false);
            this.confirmWaiters.delete(id);
        }
    }
    /** Lists pending secret fill/reveal cards belonging to CLI sessions for hub.requests(). */
    pendingCards(key) {
        const ts = now();
        const rows = key
            ? this.store.all("SELECT * FROM vault_requests WHERE status='pending' AND expires_at>? AND cli_request_id IS NOT NULL AND requester=? ORDER BY created_at,id", ts, `${CLI_SECRET_PREFIX}${key}`)
            : this.store.all("SELECT * FROM vault_requests WHERE status='pending' AND expires_at>? AND cli_request_id IS NOT NULL AND requester LIKE 'cli:%' ORDER BY created_at,id", ts);
        const views = [];
        for (const row of rows) {
            const sessionKey = parseSessionKeyFromRequester(String(row.requester ?? ""));
            const cliRequestId = typeof row.cli_request_id === "string" ? row.cli_request_id : "";
            if (!sessionKey || !cliRequestId)
                continue;
            const card = this.vault.cardViewForCliRequest(cliRequestId);
            if (!card || card.status !== "pending")
                continue;
            views.push(this.toRequestView(sessionKey, cliRequestId, card, Number(row.created_at)));
        }
        return views;
    }
    toRequestView(sessionKey, cliRequestId, card, createdAt) {
        return {
            id: cliRequestId,
            key: sessionKey,
            kind: card.kind === "reveal" ? "secret-reveal" : "secret-fill",
            tool: card.kind === "reveal" ? "nexbot:secret:reveal" : "nexbot:secret:fill",
            summary: card.scene,
            secret: card,
            createdAt,
            expiresAt: card.expiresAt,
        };
    }
    /** Returns true while an in-memory `--wait` call is waiting for this fill card, or for its CLI to acknowledge the answer. */
    hasFillWaiter(requestId) {
        return this.fillWaiters.has(requestId) || this.ackWaiters.has(requestId);
    }
    /** The card's wakeup now waits for the CLI that got the `--wait` answer to acknowledge it. */
    awaitAck(requestId, sessionKey) {
        if (!sessionKey)
            return;
        const timer = setTimeout(() => this.releaseAck(requestId), ACK_WAIT_MS);
        timer.unref?.();
        this.ackWaiters.set(requestId, { sessionKey, timer });
    }
    /** The answer did not reach the CLI (or it never said so): the durable wakeup delivers it instead. */
    releaseAck(requestId) {
        const waiter = this.ackWaiters.get(requestId);
        if (!waiter)
            return;
        this.ackWaiters.delete(requestId);
        clearTimeout(waiter.timer);
        this.hub.changed();
    }
    /** Delivers one durable CLI wakeup via workbench queue; returns true on acceptance. */
    async deliverWakeup(requestId, sessionKeyRaw, text, sourceKey) {
        if (this.hasFillWaiter(requestId))
            return false;
        if (!parseCliKey(sessionKeyRaw)) {
            this.vault.markWakeupDead(requestId);
            return false;
        }
        const sessionKey = asKey(sessionKeyRaw);
        await this.workbench.submit(`secret:${requestId}`, sessionKey, {
            text,
            delivery: "queue",
            clientMessageId: sourceKey,
            requestId: sourceKey,
        });
        return true;
    }
    /** Called from HTTP `/api/secret-requests/:id/submit`. */
    onSubmit(submitted) {
        const sessionKey = parseSessionKeyFromRequester(submitted.requester);
        const waiter = this.fillWaiters.get(submitted.requestId);
        if (waiter) {
            this.fillWaiters.delete(submitted.requestId);
            clearTimeout(waiter.timer);
            this.awaitAck(submitted.requestId, sessionKey);
            waiter.resolve({ status: "provided", submitted });
        }
        if (sessionKey && submitted.cliRequestId) {
            this.hub.notifyRequestResolved(sessionKey, submitted.cliRequestId, "nexbot");
            this.hub.notifyRequestsChanged(sessionKey);
        }
    }
    /** Called from HTTP `/api/secret-requests/:id/dismiss`. */
    onDismiss(dismissed) {
        const sessionKey = parseSessionKeyFromRequester(dismissed.requester);
        const waiter = this.fillWaiters.get(dismissed.requestId);
        if (waiter) {
            this.fillWaiters.delete(dismissed.requestId);
            clearTimeout(waiter.timer);
            this.awaitAck(dismissed.requestId, sessionKey);
            waiter.resolve({ status: "dismissed" });
        }
        if (sessionKey && dismissed.cliRequestId) {
            this.hub.notifyRequestResolved(sessionKey, dismissed.cliRequestId, "nexbot");
            this.hub.notifyRequestsChanged(sessionKey);
        }
    }
    /** Called from HTTP `/api/secret-requests/:id/reveal`. */
    onReveal(requestId) {
        const row = this.store.get("SELECT requester, cli_request_id FROM vault_requests WHERE id=?", requestId);
        if (!row || typeof row.cli_request_id !== "string")
            return;
        const sessionKey = parseSessionKeyFromRequester(String(row.requester ?? ""));
        if (!sessionKey)
            return;
        this.hub.notifyRequestResolved(sessionKey, row.cli_request_id, "nexbot");
        this.hub.notifyRequestsChanged(sessionKey);
    }
    async requestConfirmation(sessionKey, summary, detail) {
        const requestId = this.hub.addCoreRequest(sessionKey, {
            kind: "permission",
            tool: CONFIRM_TOOL,
            summary,
            ...(detail ? { detail } : {}),
            expiresAt: now() + CONFIRM_TTL_MS,
        });
        if (!requestId)
            throw new VaultError(400, "无法发起确认卡片，请确认当前会话在线");
        return await new Promise((resolve) => {
            const timer = setTimeout(() => {
                if (!this.confirmWaiters.delete(requestId))
                    return;
                this.hub.closeCoreRequest(requestId, "timeout");
                resolve(false);
            }, DEFAULT_WAIT_MS);
            timer.unref?.();
            this.confirmWaiters.set(requestId, { resolve, timer });
        });
    }
    handle = async (deviceId, ref, command, args) => {
        const sessionKey = cliKey(deviceId, ref);
        const requester = `${CLI_SECRET_PREFIX}${sessionKey}`;
        const actor = `cli-session:${sessionKey}`;
        try {
            switch (command) {
                case "list": {
                    const query = typeof args.query === "string" ? args.query : undefined;
                    const items = this.vault.list(query);
                    const text = items.length
                        ? items.map(formatItemLine).join("\n")
                        : query?.trim()
                            ? `没有匹配「${query.trim()}」的密钥。`
                            : "暂无已保存的密钥。";
                    return { ok: true, text, data: { items } };
                }
                case "show": {
                    const itemId = typeof args.itemId === "string" ? args.itemId : typeof args.id === "string" ? args.id : "";
                    const detail = this.vault.get(itemId);
                    const lines = [
                        `${detail.id}  v${detail.version}  ${detail.scene}`,
                        "字段：" + detail.form.fields.map((f) => `${f.key}(${f.label}, ${f.type}${f.required ? ", 必填" : ""})`).join("、"),
                        `最近使用：${detail.lastUsedAt ? new Date(detail.lastUsedAt).toISOString() : "无"}`,
                    ];
                    return { ok: true, text: lines.join("\n"), data: { item: detail } };
                }
                case "request": {
                    const cliRequestId = `sec-req-${randomUUID()}`;
                    const form = args.form !== undefined ? args.form : args.fields !== undefined ? { fields: args.fields } : undefined;
                    const created = this.vault.createFill({
                        requester,
                        scene: args.scene,
                        form,
                        itemId: args.itemId ?? args.update,
                        expectedVersion: args.expectedVersion ?? args.version,
                        cliRequestId,
                    });
                    this.hub.notifyRequestsChanged(sessionKey);
                    if (args.wait === true) {
                        const timeoutMs = typeof args.timeoutMs === "number" && Number.isFinite(args.timeoutMs)
                            ? Math.max(1_000, Math.min(DEFAULT_WAIT_MS, Math.round(args.timeoutMs)))
                            : DEFAULT_WAIT_MS;
                        const outcome = await new Promise((resolve) => {
                            const timer = setTimeout(() => {
                                if (!this.fillWaiters.delete(created.requestId))
                                    return;
                                resolve({ status: "timeout" });
                            }, timeoutMs);
                            timer.unref?.();
                            this.fillWaiters.set(created.requestId, { resolve, timer });
                        });
                        // The CLI acknowledges with `ack <requestId>`; until then the card's wakeup stays queued.
                        const undelivered = () => this.releaseAck(created.requestId);
                        if (outcome.status === "provided") {
                            const s = outcome.submitted;
                            return {
                                ok: true,
                                text: `已保存「${s.scene}」（${s.itemId}，v${s.version}）`,
                                data: { status: "provided", requestId: created.requestId, itemId: s.itemId, scene: s.scene, version: s.version, fields: s.form.fields.map((f) => f.key) },
                                undelivered,
                            };
                        }
                        if (outcome.status === "dismissed") {
                            return { ok: false, error: "用户取消了密钥填写", data: { status: "dismissed", requestId: created.requestId }, undelivered };
                        }
                        return { ok: false, error: "等待用户填写超时" };
                    }
                    return {
                        ok: true,
                        text: `已在 NexBot 发起填写卡「${created.card.scene}」（${created.requestId}），填写完成后将自动通知当前会话。`,
                        data: { requestId: created.requestId, status: "pending", scene: created.card.scene, update: created.card.update },
                    };
                }
                case "ack": {
                    // The CLI printed a `--wait` answer: the wakeup queued for that card is no longer needed.
                    const requestId = typeof args.requestId === "string" ? args.requestId : "";
                    const waiter = this.ackWaiters.get(requestId);
                    if (waiter && waiter.sessionKey === sessionKey) {
                        this.ackWaiters.delete(requestId);
                        clearTimeout(waiter.timer);
                        this.vault.markWakeupDelivered(requestId);
                    }
                    return { ok: true };
                }
                case "reveal": {
                    const itemId = typeof args.itemId === "string" ? args.itemId : typeof args.id === "string" ? args.id : "";
                    const cliRequestId = `sec-req-${randomUUID()}`;
                    const created = this.vault.createReveal({ requester, itemId, cliRequestId });
                    this.hub.notifyRequestsChanged(sessionKey);
                    return {
                        ok: true,
                        text: `已在 NexBot 发起查看卡「${created.card.scene}」（${created.requestId}），由用户在应用中查看。`,
                        data: { requestId: created.requestId, status: "pending", scene: created.card.scene },
                    };
                }
                case "material": {
                    const rawId = typeof args.itemId === "string" ? args.itemId.trim() : "";
                    if (!SECRET_ID_RE.test(rawId))
                        throw new VaultError(400, "密钥 ID 格式无效");
                    const item = this.vault.get(rawId);
                    if (item.deletedAt !== null)
                        throw new VaultError(404, "密钥已删除");
                    const hasExplicitFields = Array.isArray(args.fields) && args.fields.length > 0;
                    const requestedFields = hasExplicitFields
                        ? args.fields.map((entry) => String(entry).trim()).filter(Boolean)
                        : item.form.fields.map((f) => f.key);
                    const refs = requestedFields.map((field) => ({ itemId: rawId, field }));
                    const resolved = this.vault.resolve(refs, actor, "cli-run", "app", null, { skipEmpty: !hasExplicitFields });
                    const values = {};
                    for (const field of requestedFields) {
                        const val = resolved.material.get(`${rawId}.${field}`);
                        if (val !== undefined)
                            values[field] = val;
                    }
                    return {
                        ok: true,
                        data: {
                            itemId: rawId,
                            scene: item.scene,
                            values,
                            mask: resolved.mask,
                        },
                    };
                }
                case "put": {
                    const targetId = typeof args.itemId === "string" && args.itemId.trim()
                        ? args.itemId.trim()
                        : typeof args.update === "string" && args.update.trim()
                            ? args.update.trim()
                            : undefined;
                    const form = args.form !== undefined ? args.form : args.fields !== undefined ? { fields: args.fields } : undefined;
                    if (targetId) {
                        const existing = this.vault.get(targetId);
                        if (existing.deletedAt !== null)
                            throw new VaultError(404, "密钥已删除");
                        const allowed = await this.requestConfirmation(sessionKey, `更新密钥「${existing.scene}」（${targetId}）`, `由当前 NexAgent 会话发起的密钥更新请求。`);
                        if (!allowed)
                            return { ok: false, error: "用户拒绝了密钥更新" };
                    }
                    const saved = this.vault.putDirect({
                        requester,
                        actor,
                        ...(targetId ? { itemId: targetId } : {}),
                        ...(args.expectedVersion !== undefined ? { expectedVersion: args.expectedVersion } : args.version !== undefined ? { expectedVersion: args.version } : {}),
                        ...(args.scene !== undefined ? { scene: args.scene } : {}),
                        ...(form !== undefined ? { form } : {}),
                        values: args.values,
                    });
                    return {
                        ok: true,
                        text: `已保存「${saved.scene}」（${saved.id}，v${saved.version}）`,
                        data: { item: saved },
                    };
                }
                case "rename": {
                    const itemId = typeof args.itemId === "string" ? args.itemId : typeof args.id === "string" ? args.id : "";
                    const expectedVersion = args.expectedVersion ?? args.version;
                    const updated = this.vault.rename(itemId, expectedVersion, args.scene, actor);
                    return {
                        ok: true,
                        text: `已重命名为「${updated.scene}」（${updated.id}，v${updated.version}）`,
                        data: { item: updated },
                    };
                }
                case "delete": {
                    const itemId = typeof args.itemId === "string" ? args.itemId : typeof args.id === "string" ? args.id : "";
                    const expectedVersion = args.expectedVersion ?? args.version;
                    const existing = this.vault.get(itemId);
                    if (existing.deletedAt !== null)
                        throw new VaultError(404, "密钥已删除");
                    const allowed = await this.requestConfirmation(sessionKey, `删除密钥「${existing.scene}」（${existing.id}）`, "删除后将移入最近删除，30 天内可在设置页恢复。");
                    if (!allowed)
                        return { ok: false, error: "用户拒绝了密钥删除" };
                    const deleted = this.vault.softDelete(itemId, expectedVersion, actor);
                    return {
                        ok: true,
                        text: `已删除「${deleted.scene}」（${deleted.id}），30 天内可在设置页恢复。`,
                        data: { item: deleted },
                    };
                }
                default:
                    return { ok: false, error: `未知密钥命令：${command}` };
            }
        }
        catch (error) {
            if (error instanceof VaultError) {
                return { ok: false, error: error.message };
            }
            return { ok: false, error: "密钥操作失败" };
        }
    };
}
