import { publicFailureText } from "../../../shared/public-errors.ts";
import { appOnlyApproval, channelOrigin } from "../channel-tasks.ts";
import { randomBytes } from "node:crypto";
import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { defaultAppearance, firstCreatedBotId, parseAppearance } from "../../../shared/personal-appearance.ts";
import { chatAttachmentReference } from "../../../shared/chat-attachments.ts";
import { hasSecretInObjectKeys, hasSecretMatch, maskDeep, maskText } from "../../../shared/secrets.ts";
import { attachmentLimit, attachmentMime, ChatFiles, chatImageMime } from "../chat-files.ts";
import { now, text, id, hash, canonical } from "../store.ts";
import { connectorAccess } from "../connectors.ts";
import { groupDocuments, setDocumentShare, SHARE_TOOL, shareLabel } from "../memory-shares.ts";
import { feishuOrigins, FeishuApi, FeishuApiError, missingScope } from "./api.ts";
import { wsTransportFactory, normalizeFeishuEvent } from "./transport.ts";
import { feishuTools, parseToolCall, queryString } from "./tools.ts";
import { chatFormat, chatPayload, markdownParts, postFits } from "./chat-content.ts";
import { ensureFeishuDeliverySchema, recentFeishuChatRows, postWindowExpired, retryAt, FEISHU_UUID_WINDOW_MS } from "./delivery.ts";
import { FeishuStickerStore } from "./stickers.ts";
import { decisionStatus } from "../decisions.ts";
import { chooseGroupInteraction, evaluatePreGate, judgeGroupMessageWithJev, resolveJevConfig, sanitizeJevPatch, } from "./jev.ts";
import manifest from "./lark-scopes.json" with { type: "json" };
class DeliveryCancelled extends Error {
}
class DeliveryNeedsReconciliation extends Error {
}
const appConsumers = new Map();
const baselineEvents = ["im.message.receive_v1", "im.chat.member.bot.added_v1", "im.chat.member.bot.deleted_v1"];
const scopeManifest = manifest;
const userTokenInvalid = new Set([99991661, 99991663, 99991668, 99991671, 99991676, 99991677]);
function record(value) { return value && typeof value === "object" && !Array.isArray(value) ? value : {}; }
function pick(source, keys) {
    for (const key of keys) {
        const value = source[key];
        if (typeof value === "string" && value)
            return value;
    }
    return undefined;
}
function safe(error) { return (error instanceof Error ? error.message : String(error)).slice(0, 300); }
function sleepAbort(ms, signal) {
    return new Promise((resolve, reject) => {
        const timer = setTimeout(resolve, ms);
        signal.addEventListener("abort", () => { clearTimeout(timer); reject(new Error("aborted")); }, { once: true });
    });
}
function imageExtensionForMime(mime) {
    switch (mime.toLowerCase()) {
        case "image/jpeg":
        case "image/jpg":
            return "jpg";
        case "image/webp":
            return "webp";
        case "image/gif":
            return "gif";
        default:
            return "png";
    }
}
function extractPostBody(data) {
    return data.content
        ? data
        : record(data.zh_cn ??
            data.en_us ??
            data.ja_jp ??
            Object.values(data).find((value) => value && typeof value === "object" && "content" in value));
}
function matchesDeliveryContent(part, body) {
    const post = part.msg_type === "post";
    const received = post ? body.content_v2 ?? body.content : body.content;
    if (typeof received !== "string")
        return false;
    try {
        const actual = canonical(JSON.parse(received));
        const expected = JSON.parse(String(part.content));
        if (actual === canonical(expected))
            return true;
        // GET can return just the selected locale, with an empty default title.
        // Never accept a lossy plain-text rendering as proof of Markdown delivery.
        if (!post || !expected?.zh_cn || Object.keys(expected).length !== 1)
            return false;
        return actual === canonical(expected.zh_cn) || actual === canonical({ title: "", ...expected.zh_cn });
    }
    catch {
        return false;
    }
}
/** 从飞书 image / post 消息中按出现顺序提取所有唯一 image_key。 */
function extractImageKeys(message, limit = 10) {
    const msgType = pick(message, ["message_type", "msg_type"]) ?? "";
    if (msgType !== "image" && msgType !== "post")
        return [];
    const rawContent = typeof message.content === "string"
        ? message.content
        : typeof record(message.body).content === "string"
            ? String(record(message.body).content)
            : "";
    const data = record(safeJson(rawContent));
    if (msgType === "image") {
        const key = pick(data, ["image_key"]);
        return key ? [key] : [];
    }
    const postBody = extractPostBody(data);
    const keys = [];
    const seen = new Set();
    const walk = (value, depth = 0) => {
        if (depth > 6 || keys.length >= limit)
            return;
        if (Array.isArray(value)) {
            value.forEach((item) => walk(item, depth + 1));
            return;
        }
        const node = record(value);
        if (node.tag === "img") {
            const key = typeof node.image_key === "string" ? node.image_key.trim() : "";
            if (key && !seen.has(key)) {
                seen.add(key);
                keys.push(key);
            }
            return;
        }
        for (const child of Object.values(node))
            if (child && typeof child === "object")
                walk(child, depth + 1);
    };
    walk(postBody.content);
    return keys;
}
/** 飞书富文本（post）与文本消息的纯文本提取；传入 imageRefs 时将图片节点替换为真实附件引用。 */
function extractText(message, imageRefs) {
    const type = pick(message, ["message_type", "msg_type"]);
    const body = record(message.body);
    const data = record(safeJson(message.content ?? body.content));
    if (type === "text")
        return typeof data.text === "string" ? data.text : "";
    // Legacy content flattens Markdown. Keep it for image nodes when attaching files.
    const original = message.content_v2 ?? body.content_v2;
    const v2 = type === "post" && original && !imageRefs?.size ? extractPostBody(record(safeJson(original))) : {};
    const postBody = Array.isArray(v2.content) && v2.content.length ? v2 : extractPostBody(data);
    const out = [];
    let hasMarkdown = false;
    if (typeof postBody.title === "string" && postBody.title.trim())
        out.push(postBody.title.trim());
    const walk = (value, depth = 0) => {
        if (depth > 6)
            return;
        if (Array.isArray(value)) {
            value.forEach((item) => walk(item, depth + 1));
            return;
        }
        const node = record(value);
        const tag = typeof node.tag === "string" ? node.tag : "";
        if (tag === "md" && typeof node.text === "string") {
            hasMarkdown = true;
            out.push(node.text);
            return;
        }
        if (tag === "text" || tag === "a") {
            if (typeof node.text === "string")
                out.push(node.text);
            return;
        }
        if (tag === "at") {
            out.push(`@${typeof node.user_name === "string" ? node.user_name : "成员"}`);
            return;
        }
        if (tag === "img") {
            const key = typeof node.image_key === "string" ? node.image_key.trim() : "";
            out.push((key && imageRefs?.get(key)) || "[图片]");
            return;
        }
        if (tag === "media" || tag === "file") {
            out.push(tag === "media" ? "[视频]" : "[文件]");
            return;
        }
        for (const child of Object.values(node))
            if (child && typeof child === "object")
                walk(child, depth + 1);
    };
    walk(postBody.content);
    return hasMarkdown ? out.join("\n") : out.join(" ").replace(/[ \t]+/g, " ");
}
function resolveMentions(message, content) {
    let result = content;
    for (const entry of Array.isArray(message.mentions) ? message.mentions : []) {
        const mention = record(entry), key = pick(mention, ["key"]);
        if (!key)
            continue;
        const name = pick(mention, ["name"]);
        result = result.split(key).join(name ? `@${name}` : "@成员");
    }
    return result;
}
/** 从飞书事件或 GET /im/v1/messages/{id} 响应中提取被引用消息的纯文本摘要。 */
function extractQuotedText(message, limit = 1500, imageRefs) {
    if (message.deleted === true)
        return "[原消息已撤回]";
    const type = pick(message, ["message_type", "msg_type"]) ?? "";
    const rawContent = typeof message.content === "string"
        ? message.content
        : typeof record(message.body).content === "string"
            ? String(record(message.body).content)
            : "";
    const data = record(safeJson(rawContent));
    let extracted = "";
    if (type === "text") {
        extracted = typeof data.text === "string" ? resolveMentions(message, data.text) : "";
    }
    else if (type === "post") {
        extracted = resolveMentions(message, extractText(message, imageRefs));
    }
    else if (type === "interactive") {
        const out = [];
        const headerTitle = pick(record(record(data.header).title), ["content"]);
        const topTitle = typeof data.title === "string" ? data.title.trim() : "";
        if (headerTitle)
            out.push(headerTitle.trim());
        else if (topTitle)
            out.push(topTitle);
        const walk = (value, depth = 0) => {
            if (depth > 8)
                return;
            if (Array.isArray(value)) {
                value.forEach((item) => walk(item, depth + 1));
                return;
            }
            const node = record(value);
            const tag = typeof node.tag === "string" ? node.tag : "";
            if (tag === "action" || tag === "button")
                return;
            if (tag === "text" || tag === "a") {
                if (typeof node.text === "string" && node.text.trim())
                    out.push(node.text.trim());
                return;
            }
            if (tag === "at") {
                out.push(`@${typeof node.user_name === "string" ? node.user_name : "成员"}`);
                return;
            }
            if (tag === "lark_md" || tag === "plain_text" || tag === "markdown") {
                if (typeof node.content === "string" && node.content.trim())
                    out.push(node.content.trim());
                return;
            }
            if (tag === "img") {
                out.push("[图片]");
                return;
            }
            for (const [k, child] of Object.entries(node)) {
                if (k === "value" || k === "config" || k === "header")
                    continue;
                if (child && typeof child === "object")
                    walk(child, depth + 1);
            }
        };
        walk(data.elements ?? record(data.body).elements);
        extracted = out.join("\n");
    }
    else if (type === "image") {
        const key = pick(data, ["image_key"]);
        extracted = (key && imageRefs?.get(key)) || "[图片]";
    }
    else if (type === "file") {
        extracted = typeof data.file_name === "string" && data.file_name.trim() ? `[文件：${data.file_name.trim()}]` : "[文件]";
    }
    else if (type === "media") {
        extracted = typeof data.file_name === "string" && data.file_name.trim() ? `[视频：${data.file_name.trim()}]` : "[视频]";
    }
    else if (type === "audio") {
        extracted = "[语音]";
    }
    else if (type === "sticker") {
        extracted = "[表情]";
    }
    else if (type === "merge_forward") {
        extracted = "[合并转发消息]";
    }
    else if (type === "share_chat") {
        extracted = "[群名片]";
    }
    else if (type === "share_user") {
        extracted = "[个人名片]";
    }
    else if (rawContent) {
        extracted = resolveMentions(message, extractText({ message_type: type, content: rawContent }));
    }
    const normalized = extracted.replace(/\r\n/g, "\n").trim();
    if (!normalized)
        return "";
    return normalized.length > limit ? `${normalized.slice(0, limit).trimEnd()}…` : normalized;
}
function formatQuotedInput(quotedText, userContent) {
    const quoteLines = quotedText.split("\n").map((line, index) => `> ${index === 0 ? "引用消息：" : ""}${line}`).join("\n");
    return `${quoteLines}\n\n${userContent}`;
}
function markdownCard(markdown, actions) {
    return JSON.stringify({
        config: { wide_screen_mode: true },
        elements: [
            { tag: "div", text: { tag: "lark_md", content: markdown } },
            ...(actions?.length ? [{ tag: "hr" }, { tag: "action", actions: actions.map((a) => ({ tag: "button", text: { tag: "plain_text", content: a.text }, type: a.style ?? "default", value: a.value })) }] : []),
        ],
    });
}
/** A job report fits one Feishu message: generated images stay in the app, and anything left out says so. */
export function reportBody(content, limit = 3400) {
    let body = content.replace(/!\[[^\]]*\]\(\/api\/attachments\/[\w-]+\)|\[(?:下载图片|下载视频)\]\(\/api\/attachments\/[\w-]+\)/g, "").replace(/\n{3,}/g, "\n\n").trim();
    const partial = body !== content.trim() || body.length > limit;
    if (body.length > limit)
        body = body.slice(0, limit).trimEnd();
    return partial ? `${body}\n\n完整结果在 App 中查看` : body;
}
function splitChunks(text, limit = 3500, max = 5) {
    if (text.length <= limit)
        return [text];
    const parts = [];
    let at = 0;
    while (at < text.length && parts.length < max) {
        parts.push(text.slice(at, at + limit));
        at += limit;
    }
    if (at < text.length)
        parts[parts.length - 1] += "\n（内容过长已截断，请在 NexBot 查看完整回复）";
    return parts;
}
// Requests this module builds itself. Route literals, fixed query parameters, payload field names, msg_type and the
// card skeleton are protocol constants; only the data inside them is checked or masked for vault values.
/** Internal routes: literal segments are constants, `null` marks a dynamic segment. */
const internalRoutes = [
    ["open-apis", "im", "v1", "messages"],
    ["open-apis", "im", "v1", "messages", null],
    ["open-apis", "im", "v1", "messages", null, "reply"],
    ["open-apis", "im", "v1", "messages", null, "reactions"],
    ["open-apis", "im", "v1", "chats"],
    ["open-apis", "im", "v1", "chats", null],
];
/** Fixed query parameters of internal routes: the pattern of a constant value, or `null` when only the name is fixed. */
const internalQuery = new Map([["receive_id_type", /^chat_id$/], ["card_msg_content_type", /^user_card_content$/], ["page_size", /^\d+$/], ["page_token", null]]);
/** Field names of the message payloads this module builds. */
const internalPayloadKeys = new Set(["receive_id", "msg_type", "content", "uuid", "reply_in_thread", "reaction_type"]);
/** Inside a card this module built these hold constants: element tags, button styles and callback values. */
const cardConstantKeys = new Set(["tag", "type", "value"]);
/** The data-carrying parts of an internal request path; an unknown route is data as a whole. */
function dynamicPathParts(requestPath) {
    const at = requestPath.indexOf("?");
    const pathname = at < 0 ? requestPath : requestPath.slice(0, at);
    const segments = pathname.startsWith("/") ? pathname.slice(1).split("/") : [];
    const route = internalRoutes.find((literals) => literals.length === segments.length && literals.every((literal, index) => literal === null || literal === segments[index]));
    const parts = route ? segments.filter((_, index) => route[index] === null) : [pathname];
    if (at >= 0)
        for (const pair of requestPath.slice(at + 1).split("&")) {
            const eq = pair.indexOf("="), name = eq < 0 ? pair : pair.slice(0, eq), value = eq < 0 ? "" : pair.slice(eq + 1);
            const rule = route ? internalQuery.get(name) : undefined;
            if (rule === undefined)
                parts.push(pair);
            else if (rule === null || !rule.test(value))
                parts.push(value);
        }
    return parts;
}
/** Masks a card this module built value by value, keeping field names and constants; non-JSON is masked as text. */
function maskCard(card, entries) {
    let parsed;
    try {
        parsed = JSON.parse(card);
    }
    catch {
        parsed = undefined;
    }
    if (!parsed || typeof parsed !== "object") {
        const masked = maskText(card, entries, { external: true });
        return { value: masked.text, count: masked.count };
    }
    let count = 0;
    const walk = (node) => {
        if (typeof node === "string") {
            const masked = maskText(node, entries, { external: true });
            count += masked.count;
            return masked.text;
        }
        if (Array.isArray(node))
            return node.map(walk);
        if (node && typeof node === "object")
            return Object.fromEntries(Object.entries(node).map(([key, child]) => [key, cardConstantKeys.has(key) ? child : walk(child)]));
        return node;
    };
    const masked = walk(parsed);
    return { value: count ? JSON.stringify(masked) : card, count };
}
/** Masks a payload this module built: msg_type is a constant and a card (bare or in `content`) is masked value by value. */
function maskPayload(body, entries) {
    if (typeof body === "string")
        return maskCard(body, entries);
    if (!body || typeof body !== "object" || Array.isArray(body))
        return maskDeep(body, entries, { external: true });
    let count = 0;
    const value = {};
    for (const [key, child] of Object.entries(body)) {
        if (key === "msg_type") {
            value[key] = child;
            continue;
        }
        const masked = key === "content" ? maskPayload(child, entries) : maskDeep(child, entries, { external: true });
        value[key] = masked.value;
        count += masked.count;
    }
    return { value, count };
}
/** Messages per agent the every-second reply recovery reads in one pass; a backlog is worked through over later passes. */
export const RECOVER_BATCH = 200;
const groupCacheMs = 5 * 60_000;
const maxGroupAvatarBytes = 512 * 1024;
function groupAvatarSource(value) {
    if (!value || value.length > 2048)
        return undefined;
    try {
        const url = new URL(value);
        const cdn = [".feishucdn.com", ".larksuitecdn.com", ".larkofficecdn.com"].some(domain => url.hostname.endsWith(domain));
        if (cdn && url.protocol === "https:" && !url.port && !url.username && !url.password)
            return url.href;
    }
    catch { /* Feishu may omit the avatar field. */ }
    return undefined;
}
export const feishuScanPrefix = "/feishu/s/";
export function feishuScanToken(pathname) {
    if (!pathname.startsWith(feishuScanPrefix))
        return undefined;
    const token = pathname.slice(feishuScanPrefix.length);
    return /^[A-Za-z0-9_-]{22}$/.test(token) ? token : undefined;
}
function officialRegistrationUrl(value) {
    if (!URL.canParse(value))
        return false;
    const url = new URL(value);
    return url.protocol === "https:" && !url.username && !url.password && !url.port
        && /(?:^|\.)(?:feishu\.cn|larksuite\.com)$/.test(url.hostname);
}
/**
 * 飞书连接器：一个自建应用接入一个助手。消息经官方长连接进出，
 * 支持自由选择纯文本/卡片/表情反应/表情包回复以及 Jev 智能群聊门禁；凭据只存 vault，不进状态、日志或模型上下文。
 */
export class FeishuModule {
    store;
    changed;
    agents;
    runtime;
    options;
    stickers;
    files;
    api;
    transportFactory;
    job;
    userAuth;
    transports = new Map();
    active = new Map();
    refreshing = new Map();
    scanning = false;
    closed = false;
    draining = false;
    recovering = false;
    quiesced = new Set();
    drainWaiters = new Set();
    recoverWaiters = new Set();
    recovery;
    connecting = new Set();
    syncingProfiles = false;
    memberSyncAt = new Map();
    stickerIngestUntil = new Map();
    vault;
    constructor(store, changed, agents, runtime, options, files) {
        this.store = store;
        this.changed = changed;
        this.agents = agents;
        this.runtime = runtime;
        this.options = options;
        this.files = files ?? options.files ?? new ChatFiles(store);
        ensureFeishuDeliverySchema(store);
        this.stickers = new FeishuStickerStore(store);
        // Keep existing Feishu connectors synced with newly added built-in tools without bumping version.
        const serializedTools = JSON.stringify(feishuTools);
        store.run("UPDATE personal_connectors SET tools_json=? WHERE kind='feishu' AND tools_json!=?", serializedTools, serializedTools);
        // A process may have died after sending but before persisting the provider response.
        store.run("UPDATE feishu_delivery_parts SET state='pending' WHERE state='sending'");
        this.expireUnknownDeliveries();
        this.recovery = setInterval(() => { if (!this.closed) {
            this.recoverInbound();
            this.recoverPublished();
            void this.flushOutbox();
            void this.flushProfiles();
        } }, 1000);
        this.recovery.unref();
        this.api = new FeishuApi(options.fetchImpl);
        this.transportFactory = options.transport ?? wsTransportFactory;
    }
    state() {
        return {
            ...(this.job ? { job: { stage: this.job.stage, ...(this.job.url ? { url: this.job.url } : {}), ...(this.job.stage === "qr" && this.job.scanToken ? { scanPath: feishuScanPrefix + this.job.scanToken } : {}), ...(this.job.expiresAt ? { expiresAt: this.job.expiresAt } : {}), ...(this.job.error ? { error: publicFailureText(this.job.error, "飞书连接失败，请稍后重试") } : {}) } } : {}),
            ...(this.userAuth ? { userAuth: { id: this.userAuth.id, stage: this.userAuth.stage, ...(this.userAuth.url ? { url: this.userAuth.url } : {}), ...(this.userAuth.expiresAt ? { expiresAt: this.userAuth.expiresAt } : {}), ...(this.userAuth.error ? { error: publicFailureText(this.userAuth.error, "飞书授权失败，请稍后重试") } : {}) } } : {}),
            apps: this.store.all("SELECT a.connector_id AS id, a.app_id, a.brand, a.connection AS status, a.error, a.owner_open_id, a.bot_id, a.bot_name, a.bot_avatar, a.profile_status, a.user_token, a.user_scopes_json, a.user_token_expires_at, c.enabled, c.version FROM personal_feishu_apps a JOIN personal_connectors c ON c.id=a.connector_id WHERE a.bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') ORDER BY a.created_at")
                .map((row) => ({
                id: String(row.id), appId: String(row.app_id), brand: String(row.brand), status: String(row.status), error: row.error === null ? null : publicFailureText(row.error, "飞书连接失败，请稍后重试"),
                ownerBound: !!row.owner_open_id, botId: String(row.bot_id), botName: String(this.store.get("SELECT name FROM bots WHERE id=?", String(row.bot_id))?.name ?? ""),
                enabled: row.enabled === 1, version: Number(row.version),
                name: row.bot_name ? String(row.bot_name) : null, avatarUrl: row.bot_avatar ? String(row.bot_avatar) : null,
                profileStatus: row.profile_status ?? null,
                groupCount: Number(this.store.get("SELECT COUNT(*) n FROM feishu_group_settings WHERE app_id=? AND in_group=1", row.app_id)?.n ?? 0),
                userAuthorized: !!row.user_token, userScopes: JSON.parse(String(row.user_scopes_json ?? "[]")), userExpiresAt: row.user_token_expires_at === null ? null : Number(row.user_token_expires_at),
            })),
        };
    }
    /** 飞书来源的任务以连接为授权锚点：连接开启即允许执行。主对话派出的后台任务沿用派发它的那条飞书消息。 */
    hasSource(taskId) { return !!this.mappingFor(taskId); }
    /** 判断任务（含后台任务或委派子任务）是否源自飞书外部渠道。 */
    isExternalTask(taskId) {
        if (!taskId)
            return false;
        return !!this.mappingFor(taskId);
    }
    /** 对发往飞书的载荷统一做外部渠道脱敏，命中时只记审计次数，不记内容。internal：本模块自建的载荷，字段名、msg_type 与卡片结构保持原样。 */
    redactOutbound(appId, body, internal = false) {
        if (body === undefined || !this.vault)
            return body;
        const entries = this.vault.allMaskEntries();
        if (!entries.length)
            return body;
        const { value, count } = internal ? maskPayload(body, entries) : maskDeep(body, entries, { external: true });
        if (count > 0)
            this.store.audit("vault.feishu.mask", "feishu", appId, { count });
        return value;
    }
    /** 对发往飞书的完整文本先做脱敏，再执行分卡或截断，避免密钥被切分到边界两侧。 */
    redactOutboundText(appId, value) {
        if (!value || !this.vault)
            return value;
        const entries = this.vault.allMaskEntries();
        if (!entries.length)
            return value;
        const masked = maskText(value, entries, { external: true });
        if (masked.count > 0)
            this.store.audit("vault.feishu.mask", "feishu", appId, { count: masked.count });
        return masked.text;
    }
    /**
     * 在构造 URL 和序列化请求前检查所有动态部分：路径、查询参数或 JSON 键名含明文时直接拒绝发送。
     * internal：本模块自建的请求，路由模板、固定查询参数和载荷字段名是协议常量，只检查动态路径段、查询值和其余字段名。
     */
    assertSafeOutbound(appId, requestPath, body, query, internal = false) {
        if (!this.vault)
            return;
        const entries = this.vault.allMaskEntries();
        if (!entries.length)
            return;
        const matchesDynamic = (raw) => {
            if (!raw)
                return false;
            if (hasSecretMatch(raw, entries))
                return true;
            try {
                const decoded = decodeURIComponent(raw);
                if (decoded !== raw && hasSecretMatch(decoded, entries))
                    return true;
            }
            catch { /* malformed percent-encoding */ }
            return false;
        };
        if ((internal ? dynamicPathParts(requestPath) : [requestPath]).some(matchesDynamic)) {
            this.store.audit("vault.feishu.block", "feishu", appId, { location: "path" });
            throw new Error("飞书请求路径包含密钥明文，已拒绝发送");
        }
        if (query) {
            for (const [k, v] of Object.entries(query)) {
                if (matchesDynamic(k) || (v !== undefined && v !== null && matchesDynamic(String(v)))) {
                    this.store.audit("vault.feishu.block", "feishu", appId, { location: "query" });
                    throw new Error("飞书请求查询参数包含密钥明文，已拒绝发送");
                }
            }
            const qs = queryString(query);
            if (qs && matchesDynamic(qs)) {
                this.store.audit("vault.feishu.block", "feishu", appId, { location: "query" });
                throw new Error("飞书请求查询参数包含密钥明文，已拒绝发送");
            }
        }
        const keysLeak = internal && body && typeof body === "object" && !Array.isArray(body)
            ? Object.entries(body).some(([key, child]) => (!internalPayloadKeys.has(key) && matchesDynamic(key)) || hasSecretInObjectKeys(child, entries))
            : body !== undefined && hasSecretInObjectKeys(body, entries);
        if (keysLeak) {
            this.store.audit("vault.feishu.block", "feishu", appId, { location: "body_key" });
            throw new Error("飞书请求体字段名包含密钥明文，已拒绝发送");
        }
    }
    async channelAuthorize(task) {
        const mapping = this.mappingFor(String(task.id));
        if (!mapping)
            return false;
        const app = this.app(String(mapping.app_id));
        if (!app || app.enabled !== 1 || !await this.channelAvailable(String(mapping.app_id), "receive") || this.options.authorizeActor && !await this.options.authorizeActor(String(mapping.app_id), String(mapping.sender_open_id), String(mapping.chat_id), String(mapping.chat_type)))
            return false;
        if (mapping.chat_type === "p2p")
            return app.private_enabled !== 0 && !!app.owner_open_id && mapping.sender_open_id === app.owner_open_id;
        return !!this.store.get("SELECT chat_id FROM feishu_destinations WHERE app_id=? AND chat_id=? AND enabled=1", mapping.app_id, mapping.chat_id);
    }
    /**
     * 任务对应的飞书来源会话：沿委派父/根任务和后台任务的来源任务一路追溯到起点，访问过的任务去重防循环。
     * 飞书里直接回复回报消息时，后台任务这一轮本身就有映射。只用于来源追溯（拦截、审批卡片、审计），回复投递用 replyMappingFor。
     */
    mappingFor(taskId) {
        return channelOrigin(this.store, taskId, id => this.directMappingFor(id));
    }
    /** 直接对应某条飞书消息的任务（含排队输入被接收后的任务）。 */
    directMappingFor(taskId) {
        const direct = this.store.get("SELECT m.* FROM personal_feishu_messages m WHERE m.task_id=? ORDER BY m.created_at DESC LIMIT 1", taskId);
        if (direct)
            return direct;
        // Queued inputs retain the source receipt until their task is accepted.
        const input = this.store.get("SELECT client_id FROM agent_topic_inputs WHERE task_id=?", taskId);
        if (!input)
            return undefined;
        const candidate = this.store
            .all("SELECT * FROM personal_feishu_messages WHERE state='routed' AND task_id IS NULL")
            .find((m) => `feishu:${hash(`${m.app_id}:${m.chat_id}:${m.message_id}`)}` === input.client_id);
        if (!candidate)
            return undefined;
        this.store.run("UPDATE personal_feishu_messages SET task_id=? WHERE app_id=? AND chat_id=? AND message_id=?", taskId, candidate.app_id, candidate.chat_id, candidate.message_id);
        return { ...candidate, task_id: taskId };
    }
    /**
     * 回复投递资格：只有直接对应飞书消息的任务，以及后台任务本轮（沿用派发它的那条飞书消息）才往飞书投递。
     * 委派子任务的中间产物只参与来源追溯（拦截与审计），不进入飞书出站队列。
     */
    replyMappingFor(taskId) {
        const direct = this.directMappingFor(taskId);
        if (direct)
            return direct;
        if (this.runtime.taskRoot(taskId) !== taskId)
            return undefined;
        const job = this.jobOf(taskId);
        return job?.origin_task_id ? this.store.get("SELECT m.* FROM personal_feishu_messages m WHERE m.task_id=? ORDER BY m.created_at DESC LIMIT 1", String(job.origin_task_id)) : undefined;
    }
    /** 后台任务这一轮的标题；不是后台任务时为空。 */
    jobOf(taskId) {
        return this.store.get("SELECT j.* FROM agent_jobs j JOIN tasks t ON t.conversation_id=j.conversation_id WHERE t.id=?", this.runtime.taskRoot(taskId));
    }
    startRegister(data) {
        const botId = text(data.botId, 100);
        if (!this.store.get("SELECT id FROM bots WHERE id=? AND status='active' AND workspace_id=? AND owner_user_id=? AND id NOT IN (SELECT bot_id FROM external_bots)", botId, this.store.workspace, this.store.owner))
            throw new Error("Agent 不存在");
        if (this.job && this.job.stage !== "done" && this.job.stage !== "error")
            throw new Error("已有进行中的扫码，请先取消");
        const controller = new AbortController();
        const job = { stage: "preparing", botId, controller };
        this.job = job;
        this.changed();
        void this.registerFlow(job);
        return { started: true };
    }
    registrationTarget(token) {
        const job = this.job;
        if (this.closed || job?.stage !== "qr" || job.scanToken !== token || !job.expiresAt || job.expiresAt <= now())
            return undefined;
        return job.url;
    }
    cancelRegister() {
        if (!this.job)
            return;
        this.job.controller.abort();
        this.job = undefined;
        this.changed();
    }
    assistantProfile(botId) {
        const bot = this.store.get("SELECT b.name, a.appearance_json FROM bots b LEFT JOIN bot_appearance a ON a.bot_id=b.id WHERE b.id=? AND b.status='active'", botId);
        if (!bot)
            return undefined;
        const appearance = bot.appearance_json ? parseAppearance(JSON.parse(String(bot.appearance_json))) :
            defaultAppearance(botId, firstCreatedBotId(this.agents.contacts()));
        if (appearance.kind === "custom") {
            const custom = this.store.customAvatar(appearance.id);
            return {
                name: String(bot.name),
                file: undefined,
                assetPath: undefined,
                assetKey: `custom-${appearance.id}`,
                customAvatar: custom ? { bytes: new Uint8Array(custom.bytes), mime: custom.mime } : undefined,
            };
        }
        const key = `plush-${appearance.id}`;
        const assetPath = `/feishu-avatars/${key}.png`;
        const assets = this.options.profileAssets;
        const file = assets && path.join(assets.uiDir, assetPath);
        return {
            name: String(bot.name),
            file: file && existsSync(file) ? file : undefined,
            assetPath,
            assetKey: assetPath,
            customAvatar: undefined,
        };
    }
    queueProfile(botId) {
        this.store.run("UPDATE personal_feishu_apps SET profile_revision=profile_revision+1,profile_status='pending' WHERE bot_id=?", botId);
    }
    async flushProfiles() {
        if (this.syncingProfiles || this.closed)
            return;
        this.syncingProfiles = true;
        try {
            const pending = this.store.all("SELECT a.* FROM personal_feishu_apps a JOIN personal_connectors c ON c.id=a.connector_id JOIN bots b ON b.id=a.bot_id WHERE a.profile_status='pending' AND c.enabled=1 AND b.status='active'");
            for (const app of pending) {
                if (this.closed)
                    break;
                const isCurrent = () => !this.closed && !!this.store.get("SELECT 1 FROM personal_feishu_apps a JOIN personal_connectors c ON c.id=a.connector_id WHERE a.connector_id=? AND a.profile_revision=? AND a.profile_status='pending' AND c.enabled=1", app.connector_id, app.profile_revision);
                try {
                    if (!isCurrent())
                        continue;
                    const profile = this.assistantProfile(String(app.bot_id));
                    if (!profile)
                        continue;
                    const avatar = profile.customAvatar ?? (profile.file ? { bytes: new Uint8Array(await readFile(profile.file)), mime: "image/png" } : undefined);
                    await this.api.updateAppProfile(this.credentials(app), { name: profile.name, avatar }, () => {
                        if (!isCurrent())
                            throw new Error("飞书资料已变化");
                    });
                    if (isCurrent())
                        this.store.run("UPDATE personal_feishu_apps SET profile_status='publication' WHERE connector_id=?", app.connector_id);
                }
                catch (error) {
                    if (isCurrent())
                        this.store.run("UPDATE personal_feishu_apps SET profile_status=? WHERE connector_id=?", error instanceof FeishuApiError && error.code === 210021 ? "unsupported" : "error", app.connector_id);
                }
                if (!this.closed)
                    this.changed();
            }
        }
        finally {
            this.syncingProfiles = false;
        }
    }
    async registerFlow(job) {
        const profile = this.assistantProfile(job.botId);
        const avatar = profile?.file && profile.assetPath && this.options.profileAssets?.publicOrigin
            ? new URL(profile.assetPath, this.options.profileAssets.publicOrigin).href : undefined;
        try {
            const result = await this.options.registerApp({
                source: "nexbot", createOnly: true,
                appPreset: { name: profile?.name ?? "NexBot", desc: "NexBot 个人助手", ...(avatar ? { avatar } : {}) },
                addons: { scopes: scopeManifest.scopes, events: { items: { tenant: [...baselineEvents] } }, callbacks: { items: ["card.action.trigger"] } },
                onQRCodeReady: (info) => {
                    if (job.controller.signal.aborted)
                        return;
                    job.stage = "qr";
                    job.url = info.url;
                    job.expiresAt = now() + Math.max(0, Math.min(info.expireIn ?? 300, 900)) * 1000;
                    job.scanToken = officialRegistrationUrl(info.url) ? randomBytes(16).toString("base64url") : undefined;
                    this.changed();
                },
                signal: job.controller.signal,
            });
            if (job.controller.signal.aborted || this.closed)
                return;
            if (this.options.isAdmin === false && this.options.sharedAppId && result.client_id === this.options.sharedAppId)
                throw new Error("共享飞书应用由主工作区统一管理，不能在此工作区单独添加");
            if (this.store.get("SELECT connector_id FROM personal_feishu_apps WHERE app_id=?", result.client_id))
                throw new Error("该应用已添加");
            const currentProfile = this.assistantProfile(job.botId);
            if (!currentProfile)
                throw new Error("助手不存在");
            const connectorId = this.persistApp({ appId: result.client_id, appSecret: result.client_secret, brand: result.user_info?.tenant_brand === "lark" ? "lark" : "feishu", ownerOpenId: typeof result.user_info?.open_id === "string" ? result.user_info.open_id : null, botId: job.botId });
            if (currentProfile.name !== profile?.name || currentProfile.assetKey !== profile?.assetKey || (!avatar && currentProfile.customAvatar)) {
                this.store.run("UPDATE personal_feishu_apps SET profile_revision=1,profile_status='pending' WHERE connector_id=?", connectorId);
            }
            job.stage = "done";
            this.changed();
            void this.connect(connectorId);
        }
        catch (error) {
            if (job.controller.signal.aborted || this.closed)
                return;
            job.stage = "error";
            job.error = safe(error);
            this.changed();
        }
    }
    /** 使用已有应用（兜底）。主人绑定用绑定码完成。 */
    save(data) {
        const appId = text(data.appId, 100), appSecret = text(data.appSecret, 300), botId = text(data.botId, 100);
        const brand = data.brand === "lark" ? "lark" : "feishu";
        if (!appId.startsWith("cli_"))
            throw new Error("App ID 无效");
        if (this.options.isAdmin === false && this.options.sharedAppId && appId === this.options.sharedAppId)
            throw new Error("共享飞书应用由主工作区统一管理，不能在此工作区单独添加");
        if (this.store.get("SELECT connector_id FROM personal_feishu_apps WHERE app_id=?", appId))
            throw new Error("该应用已添加");
        if (!this.store.get("SELECT id FROM bots WHERE id=? AND status='active' AND workspace_id=? AND owner_user_id=? AND id NOT IN (SELECT bot_id FROM external_bots)", botId, this.store.workspace, this.store.owner))
            throw new Error("Agent 不存在");
        const connectorId = this.persistApp({ appId, appSecret, brand, ownerOpenId: null, botId });
        void this.connect(connectorId);
        return { id: connectorId };
    }
    persistApp(input) {
        const connectorId = id();
        this.store.transaction(() => {
            this.store.insert("personal_connectors", { id: connectorId, kind: "feishu", ...this.store.scope(), name: "飞书", url: feishuOrigins(input.brand).open, transport: "http", enabled: 1, version: 1, credential: null, tools_json: JSON.stringify(feishuTools), created_at: now() });
            this.store.insert("personal_feishu_apps", { connector_id: connectorId, app_id: input.appId, brand: input.brand, app_secret: this.store.encrypt(input.appSecret), owner_open_id: input.ownerOpenId, bot_id: input.botId, connection: "idle", created_at: now() });
            this.store.audit("feishu.app.save", "connector", connectorId, { appId: input.appId, brand: input.brand });
        });
        this.changed();
        return connectorId;
    }
    /** 生成 6 位绑定码，主人私聊机器人发送即完成绑定。只存哈希。 */
    bindStart(data) {
        const app = this.store.get("SELECT * FROM personal_feishu_apps WHERE connector_id=?", text(data.id, 100));
        if (!app)
            throw new Error("应用不存在");
        if (app.owner_open_id)
            throw new Error("已绑定主人");
        const code = String(Math.floor(100000 + Math.random() * 900000));
        this.store.run("UPDATE personal_feishu_apps SET bind_code=?,bind_expires_at=? WHERE connector_id=?", hash(code), now() + 10 * 60_000, app.connector_id);
        this.changed();
        return { code };
    }
    /** 主人身份授权：设备码流。授权账号必须与应用主人一致（未绑定时以它绑定）。 */
    startUserAuth(data) {
        const app = this.store.get("SELECT * FROM personal_feishu_apps WHERE connector_id=?", text(data.id, 100));
        if (!app)
            throw new Error("应用不存在");
        if (this.userAuth?.stage === "polling")
            throw new Error("已有进行中的授权，请先取消");
        const controller = new AbortController();
        this.userAuth = { id: String(app.connector_id), stage: "polling", controller };
        this.changed();
        void this.userAuthFlow(String(app.connector_id), controller);
        return { started: true };
    }
    cancelUserAuth() {
        if (!this.userAuth)
            return;
        this.userAuth.controller.abort();
        this.userAuth = undefined;
        this.changed();
    }
    async userAuthFlow(connectorId, controller) {
        try {
            const app = this.store.get("SELECT a.*,c.enabled FROM personal_feishu_apps a JOIN personal_connectors c ON c.id=a.connector_id WHERE a.connector_id=?", connectorId);
            if (!app)
                throw new Error("应用不存在");
            const credentials = this.credentials(app);
            const granted = JSON.parse(String(app.user_scopes_json ?? "[]"));
            const request = await this.api.deviceAuthorization(credentials, [...new Set([...granted, ...scopeManifest.scopes.user])]);
            if (controller.signal.aborted)
                return;
            this.userAuth = { ...this.userAuth, stage: "polling", url: request.verificationUriComplete ?? request.verificationUri, expiresAt: now() + request.expiresIn * 1000, controller };
            this.changed();
            const deadline = now() + request.expiresIn * 1000;
            let waitMs = this.options.devicePollMs ?? request.interval * 1000;
            while (now() < deadline) {
                await sleepAbort(waitMs, controller.signal);
                if (controller.signal.aborted)
                    return;
                const result = await this.api.tokenEndpoint(credentials, { grant_type: "urn:ietf:params:oauth:grant-type:device_code", device_code: request.deviceCode });
                if (result.pending === "authorization_pending")
                    continue;
                if (result.pending === "slow_down") {
                    waitMs = Math.min(waitMs + 5000, 60_000);
                    continue;
                }
                if (result.pending)
                    throw new Error(`授权失败：${result.pending}`);
                const grant = result.access;
                const info = await this.api.userInfo(credentials, grant.accessToken);
                const owner = String(app.owner_open_id ?? "");
                if (!owner) {
                    if (!info.openId)
                        throw new Error("授权成功但无法确认账号身份");
                    this.store.run("UPDATE personal_feishu_apps SET owner_open_id=? WHERE connector_id=?", info.openId, connectorId);
                }
                else if (info.openId !== owner)
                    throw new Error("授权账号与应用主人不一致，已丢弃令牌");
                this.store.run("UPDATE personal_feishu_apps SET user_token=?,user_scopes_json=?,user_token_expires_at=? WHERE connector_id=?", this.store.encrypt(JSON.stringify(grant)), JSON.stringify(grant.scope), grant.expiresAt, connectorId);
                this.store.audit("feishu.user.auth", "connector", connectorId, { scopes: grant.scope.length });
                this.userAuth = { id: connectorId, stage: "done", controller };
                this.changed();
                return;
            }
            throw new Error("设备授权已过期，请重新发起");
        }
        catch (error) {
            if (controller.signal.aborted)
                return;
            this.userAuth = { id: connectorId, stage: "error", controller, error: safe(error) };
            this.changed();
        }
    }
    clearUserToken(connectorId) {
        this.store.run("UPDATE personal_feishu_apps SET user_token=NULL,user_scopes_json='[]',user_token_expires_at=NULL WHERE connector_id=?", connectorId);
        this.changed();
    }
    /** 过期前 5 分钟刷新；同一应用的刷新串行。refresh 失效即清除令牌。 */
    async userAccessToken(row) {
        const stored = row.user_token ? JSON.parse(this.store.decrypt(String(row.user_token))) : null;
        const connectorId = String(row.connector_id);
        if (!stored?.accessToken || (stored.refreshExpiresAt !== undefined && stored.refreshExpiresAt <= now())) {
            if (stored)
                this.clearUserToken(connectorId);
            throw Object.assign(new Error("主人尚未完成飞书授权"), { missingUserAuth: true });
        }
        if (stored.expiresAt > now() + 5 * 60_000)
            return stored.accessToken;
        let pending = this.refreshing.get(connectorId);
        if (!pending) {
            pending = (async () => {
                const result = await this.api.tokenEndpoint(this.credentials(row), { grant_type: "refresh_token", refresh_token: stored.refreshToken });
                if (result.pending || !result.access) {
                    this.clearUserToken(connectorId);
                    return null;
                }
                const grant = { ...result.access, refreshToken: result.access.refreshToken || stored.refreshToken };
                this.store.run("UPDATE personal_feishu_apps SET user_token=?,user_scopes_json=?,user_token_expires_at=? WHERE connector_id=?", this.store.encrypt(JSON.stringify(grant)), JSON.stringify(grant.scope), grant.expiresAt, connectorId);
                return grant;
            })().finally(() => this.refreshing.delete(connectorId));
            this.refreshing.set(connectorId, pending);
        }
        const refreshed = await pending;
        if (!refreshed)
            throw Object.assign(new Error("主人尚未完成飞书授权"), { missingUserAuth: true });
        return refreshed.accessToken;
    }
    /** 通用工具是否由本模块执行（按连接器 kind 判断）。 */
    handles(args) {
        if (args.action !== "connector.call" && args.action !== "connector.tools")
            return false;
        const row = this.store.get("SELECT kind FROM personal_connectors WHERE id=?", typeof args.connectorId === "string" ? args.connectorId : "");
        return row?.kind === "feishu";
    }
    cancelTask(taskId) { for (const [controller, active] of this.active)
        if (active === taskId)
            controller.abort(); }
    async callAs(row, request, beforeSend) {
        // connectorAccess 返回的是连接器行；app_secret 在应用行里。
        const app = this.store.get("SELECT * FROM personal_feishu_apps WHERE connector_id=?", String(row.id));
        if (!app)
            throw new Error("飞书应用不存在");
        const credentials = this.credentials(app);
        this.assertSafeOutbound(String(app.app_id), request.path, request.body, request.query);
        const path = request.path + queryString(request.query);
        const maskedBody = this.redactOutbound(String(app.app_id), request.body);
        if (request.as === "bot")
            return await this.api.request(credentials, request.method, path, maskedBody, beforeSend);
        const attempt = async () => {
            const fresh = this.store.get("SELECT * FROM personal_feishu_apps WHERE connector_id=?", String(row.id));
            const token = await this.userAccessToken(fresh);
            return await this.api.userRequest(credentials, token, request.method, path, maskedBody, beforeSend);
        };
        try {
            return await attempt();
        }
        catch (error) {
            // user token 失效：刷新一次后重试；再失败按未授权返回。
            if (error instanceof FeishuApiError && userTokenInvalid.has(error.code)) {
                this.clearUserToken(String(row.id));
                return await attempt();
            }
            throw error;
        }
    }
    /** connector.call/tools 的飞书实现。授权、版本失效检查复用连接器机制。 */
    async execute(call, args, authorize) {
        if (this.closed)
            throw new Error("连接器正在关闭");
        const row = connectorAccess(this.store, args);
        if (args.action === "connector.tools")
            return { connectorId: row.id, connectorVersion: row.version, tools: feishuTools };
        if (args.tool === "feishu_delivery") {
            await authorize();
            const params = record(args.parameters);
            const value = this.manageDelivery(call, params);
            return { text: JSON.stringify(value), images: [] };
        }
        if (["feishu_send", "feishu_react", "feishu_sticker", "feishu_silence", "feishu_sticker_manage", "feishu_group_config", SHARE_TOOL].includes(String(args.tool ?? ""))) {
            return await this.executeInteractiveTool(call, args, row, authorize);
        }
        let request;
        try {
            request = parseToolCall(String(args.tool ?? ""), record(args.parameters));
        }
        catch (error) {
            return { text: `参数无效：${error instanceof Error ? error.message : "参数无效"}`, images: [], isError: true };
        }
        const controller = new AbortController();
        this.active.set(controller, String(call.task_id ?? ""));
        let dispatched = false;
        try {
            await authorize();
            connectorAccess(this.store, args);
            if (controller.signal.aborted)
                throw new Error("已取消");
            // Generic message/file/webhook writes have no verified public content view. Managed delivery uses the ledger.
            if (request.method !== "GET" && /^\/open-apis\/(im|bot|application)\//.test(request.path))
                throw new Error("消息投递必须使用已核实内容和目的地的投递通道");
            const origin = this.mappingFor(String(call.task_id ?? ""));
            if (request.as === "user" && (origin?.chat_type === "group" || this.options.otherChannelGroup?.(String(call.task_id))))
                throw new Error("群话题不能使用主人的私人飞书授权");
            const appRow = this.store.get("SELECT * FROM personal_feishu_apps WHERE connector_id=?", String(row.id));
            if (!appRow)
                throw new Error("飞书应用不存在");
            const resourceMatch = request.method === "GET" && request.as === "bot"
                ? /^\/open-apis\/im\/v1\/messages\/([^/]+)\/resources\/([^/]+)$/.exec(request.path)
                : null;
            const resourceType = typeof request.query.type === "string" ? request.query.type.trim().toLowerCase() : "";
            if (resourceMatch && (!resourceType || resourceType === "image")) {
                if (!appRow.app_secret)
                    throw new Error("飞书应用凭据未配置");
                const messageId = decodeURIComponent(resourceMatch[1]);
                const fileKey = decodeURIComponent(resourceMatch[2]);
                let media;
                try {
                    media = await this.api.downloadMessageResource(this.credentials(appRow), messageId, fileKey, "image", attachmentLimit);
                }
                catch (error) {
                    if (error instanceof FeishuApiError) {
                        const scope = missingScope(error);
                        if (scope?.layer === "app")
                            return { text: JSON.stringify({ error: "missing_scope", layer: "app", scopes: error.scopes, hint: "应用未开通该权限，需在开发者后台开通。" }), images: [], isError: true };
                    }
                    throw error;
                }
                await authorize();
                connectorAccess(this.store, args);
                const mime = chatImageMime(media.bytes, attachmentMime(media.bytes));
                if (!media.bytes.length || !mime.startsWith("image/")) {
                    return { text: JSON.stringify({ error: "not_an_image", mime, size: media.bytes.length }), images: [], isError: true };
                }
                const botId = String(call.bot_id);
                const task = call.task_id ? this.store.get("SELECT id,conversation_id,authorized_session_id FROM tasks WHERE id=?", call.task_id) : undefined;
                const ext = imageExtensionForMime(mime);
                const file = this.files.upload({ botId, name: `飞书图片.${ext}`, data: media.bytes.toString("base64") }, String(task?.authorized_session_id ?? this.store.session));
                await this.files.persist(file.id);
                if (task) {
                    this.store.message(String(task.conversation_id), String(task.id), "assistant", chatAttachmentReference(file.name, file.id), `attachment:feishu:${String(call.id)}`);
                }
                const url = `/api/attachments/${file.id}`;
                const images = ["image/png", "image/jpeg", "image/webp"].includes(mime)
                    ? [{ type: "image", mimeType: mime, data: media.bytes.toString("base64") }]
                    : [];
                return {
                    text: JSON.stringify({ attachmentId: file.id, url, name: file.name, mime: file.mime, size: file.size }),
                    images,
                };
            }
            let result;
            try {
                // Only mutating requests (POST/PUT) become unknown once actually sent on the wire.
                // Read-only GET requests (feishu_read) have no external side effect and must never lock the task.
                result = await this.callAs(row, request, () => {
                    if (request.method !== "GET")
                        dispatched = true;
                });
            }
            catch (error) {
                if (error.missingUserAuth)
                    return { text: JSON.stringify({ error: "missing_scope", layer: "user", hint: "请主人在连接器的飞书卡片完成「授权文档访问」后重试。" }), images: [], isError: true };
                if (error instanceof FeishuApiError) {
                    const scope = missingScope(error);
                    if (scope?.layer === "app")
                        return { text: JSON.stringify({ error: "missing_scope", layer: "app", scopes: error.scopes, hint: "应用未开通该权限，需在开发者后台开通。" }), images: [], isError: true };
                    if (scope?.layer === "user")
                        return { text: JSON.stringify({ error: "missing_scope", layer: "user", scopes: error.scopes, hint: "主人尚未授权该权限，请重新发起「授权文档访问」。" }), images: [], isError: true };
                }
                throw error;
            }
            await authorize();
            connectorAccess(this.store, args);
            const body = JSON.stringify(result);
            return { text: body.length > 24_000 ? body.slice(0, 24_000) + "…（已截断）" : body, images: [] };
        }
        catch (error) {
            if (error instanceof FeishuApiError)
                return { text: JSON.stringify({ error: "api", code: error.code, msg: error.message }), images: [], isError: true };
            if (dispatched) {
                this.store.run("UPDATE tool_calls SET status='unknown' WHERE id=? AND status='executing'", call.id);
                throw new Error("飞书调用中断或授权已变化，结果未知；请核实，不会自动重放。");
            }
            throw new Error(request.method === "GET" ? `飞书只读查询失败：${safe(error)}` : `飞书调用失败，未发送请求：${safe(error)}`);
        }
        finally {
            this.active.delete(controller);
        }
    }
    destinations() { return this.store.all("SELECT app_id,chat_id,chat_type,enabled,version FROM feishu_destinations ORDER BY app_id,chat_id"); }
    expireUnknownDeliveries() {
        this.store.run("UPDATE feishu_delivery_parts SET state='needs_reconciliation',error='uuid_window_expired' WHERE state='pending' AND operation='send' AND first_post_at IS NOT NULL AND (first_post_at>? OR first_post_at<=?)", now(), now() - FEISHU_UUID_WINDOW_MS);
    }
    /** This list is exposed only in the authenticated owner's private settings, never to the model. */
    deliveries() {
        this.expireUnknownDeliveries();
        return this.store.all("SELECT * FROM feishu_delivery_parts ORDER BY created_at DESC,source_key,part").filter(part => this.canReconcile(part)).map(part => ({
            ...part,
            dedupUntil: part.first_post_at == null ? null : Number(part.first_post_at) + FEISHU_UUID_WINDOW_MS,
            reconciliation: this.store.all("SELECT action,actor,evidence,message_id,recorded_at FROM feishu_delivery_reconciliations WHERE part_id=? ORDER BY recorded_at", part.id),
        }));
    }
    canReconcile(part) {
        const app = this.app(String(part.app_id));
        const destination = this.store.get("SELECT actor_open_id FROM feishu_destinations WHERE app_id=? AND chat_id=?", part.app_id, part.chat_id);
        return !!app?.owner_open_id && destination?.actor_open_id === app.owner_open_id;
    }
    recordDelivered(part, messageId, threadId) {
        this.store.transaction(() => {
            const existing = this.store.get("SELECT conversation_id FROM feishu_topic_aliases WHERE app_id=? AND chat_id=? AND alias=?", part.app_id, part.chat_id, messageId);
            if (existing && existing.conversation_id !== part.conversation_id)
                throw new DeliveryNeedsReconciliation("provider_alias_conflict");
            this.store.run("UPDATE feishu_delivery_parts SET state='sent',message_id=?,root_id=?,error=NULL WHERE id=?", messageId, part.root_id ?? null, part.id);
            this.store.run("UPDATE personal_feishu_outbound SET message_id=COALESCE(message_id,?) WHERE source_key=? AND app_id=? AND chat_id=?", messageId, part.source_key, part.app_id, part.chat_id);
            const aliasRoot = part.inline === 1 ? messageId : (part.root_id ?? messageId);
            this.store.run("INSERT OR REPLACE INTO feishu_topic_aliases(app_id,chat_id,alias,conversation_id,root_id,job_id) VALUES(?,?,?,?,?,?)", part.app_id, part.chat_id, messageId, part.conversation_id, aliasRoot, part.job_id ?? null);
            if (threadId && part.inline !== 1) {
                this.store.run("INSERT OR IGNORE INTO feishu_topic_aliases(app_id,chat_id,alias,conversation_id,root_id,job_id) VALUES(?,?,?,?,?,?)", part.app_id, part.chat_id, threadId, part.conversation_id, aliasRoot, part.job_id ?? null);
            }
            if (!String(part.source_key ?? "").startsWith("placeholder:")) {
                const app = this.app(String(part.app_id));
                const botName = String(this.store.get("SELECT name FROM bots WHERE id=?", String(app?.bot_id ?? ""))?.name ?? app?.bot_name ?? "助手");
                const msgType = String(part.msg_type || "interactive");
                const readable = extractQuotedText({ msg_type: msgType, content: String(part.content ?? "") }, 1200);
                if (readable) {
                    this.recordChatHistory({
                        appId: String(part.app_id),
                        chatId: String(part.chat_id),
                        messageId,
                        senderOpenId: String(app?.bot_open_id ?? app?.app_id ?? "bot"),
                        senderName: botName,
                        isBot: true,
                        msgType,
                        textContent: readable,
                        parentId: part.root_id ? String(part.root_id) : undefined,
                        rootId: aliasRoot ? String(aliasRoot) : undefined,
                        threadId,
                    });
                }
            }
        });
    }
    async reconcileDelivery(data, actor, authorize) {
        this.expireUnknownDeliveries();
        const part = this.store.get("SELECT * FROM feishu_delivery_parts WHERE id=?", text(data.id, 100));
        if (!part || !this.canReconcile(part))
            throw new Error("没有管理此投递的权限");
        if (part.state !== "needs_reconciliation")
            throw new Error("此分段当前无需对账，请刷新状态");
        const evidence = text(data.evidence, 2000);
        if (!evidence)
            throw new Error("请记录人工核对依据");
        const action = text(data.action, 40);
        let messageId = null;
        if (action === "delivered") {
            // Older workers derived later report roots only in memory. Recover that exact root from its receipt.
            if (Number(part.part) > 0 && !part.root_id) {
                const first = this.store.get("SELECT state,message_id FROM feishu_delivery_parts WHERE source_key=? AND app_id=? AND chat_id=? AND part=0", part.source_key, part.app_id, part.chat_id);
                if (first?.state !== "sent" || !first.message_id)
                    throw new Error("首段尚未确认送达，无法核验后续分段话题");
                part.root_id = first.message_id;
            }
            messageId = text(data.messageId, 200);
            if (!messageId || !/^om_[A-Za-z0-9_-]+$/.test(messageId))
                throw new Error("请输入有效的飞书 message_id");
            const result = await this.requestForApp(String(part.app_id), "GET", `/open-apis/im/v1/messages/${encodeURIComponent(messageId)}?card_msg_content_type=user_card_content`);
            const items = record(result.data).items;
            const message = Array.isArray(items) && items.length === 1 ? record(items[0]) : {};
            const sender = record(message.sender);
            const sameContent = matchesDeliveryContent(part, record(message.body));
            const expectedMsgType = String(part.msg_type || "interactive");
            if (message.message_id !== messageId || message.chat_id !== part.chat_id || message.msg_type !== expectedMsgType || message.deleted === true || sender.sender_type !== "app" || sender.id_type !== "app_id" || sender.id !== part.app_id || !sameContent || (part.root_id && message.root_id !== part.root_id && message.parent_id !== part.root_id))
                throw new Error("飞书消息的应用、群、发送者、话题或完整内容不匹配，未登记");
        }
        else if (action !== "not_delivered" || data.confirmedNotDelivered !== true) {
            throw new Error("必须明确核实未送达后才能重试");
        }
        if (action === "not_delivered" && !await this.channelAvailable(String(part.app_id), "send"))
            throw new Error("当前通道未允许 NexBot 发送，不能重试");
        await authorize?.();
        this.store.transaction(() => {
            const current = this.store.get("SELECT * FROM feishu_delivery_parts WHERE id=?", part.id);
            if (!current || current.state !== "needs_reconciliation" || current.uuid !== part.uuid || !this.canReconcile(current))
                throw new Error("投递状态或权限已改变，请刷新");
            if (action === "delivered")
                this.recordDelivered({ ...current, root_id: current.root_id ?? part.root_id }, messageId);
            else {
                if (!this.deliveryAllowed(current))
                    throw new Error("当前投递规则不允许重试，请先核对目的地与订阅");
                this.store.run("UPDATE feishu_delivery_parts SET state='pending',uuid=?,first_post_at=NULL,post_tracking_version=1,next_at=0,error=NULL WHERE id=?", id(), part.id);
            }
            this.store.insert("feishu_delivery_reconciliations", { id: id(), part_id: part.id, action, actor, evidence, message_id: messageId, previous_uuid: part.uuid, first_post_at: part.first_post_at ?? null, recorded_at: now() });
        });
        this.changed();
        void this.flushOutbox();
        return { id: part.id, state: action === "delivered" ? "sent" : "pending" };
    }
    subscriptions() {
        return this.store.all("SELECT * FROM feishu_subscriptions ORDER BY updated_at DESC").map((r) => ({ ...r, kinds: safeJson(r.kinds_json), scenarios: safeJson(r.scenarios_json) }));
    }
    updateSubscription(data) {
        const appId = text(data.appId, 100), chatId = text(data.chatId, 200), instanceId = text(data.instanceId, 200);
        const app = this.app(appId), destination = this.store.get("SELECT * FROM feishu_destinations WHERE app_id=? AND chat_id=? AND enabled=1", appId, chatId);
        if (!app || app.enabled !== 1 || !app.owner_open_id || !destination || destination.actor_open_id !== app.owner_open_id)
            throw new Error("目的地尚未由本人绑定");
        const audience = data.audience === "public" ? "public" : "private";
        if (destination.chat_type === "group" && audience !== "public")
            throw new Error("群目的地只允许已核实的公开视图");
        const kinds = Array.isArray(data.kinds) ? [...new Set(data.kinds.map((v) => text(v, 100)))].sort() : [];
        const scenarios = Array.isArray(data.scenarios) ? [...new Set(data.scenarios.map((v) => text(v, 100)))].sort() : ["proactive"];
        if (!kinds.length && data.enabled !== false)
            throw new Error("请选择投递内容类型");
        const key = hash(`${appId}:${chatId}:${instanceId}`);
        this.store.transaction(() => {
            const old = this.store.get("SELECT * FROM feishu_subscriptions WHERE id=?", key);
            if (old && Number(data.version) !== Number(old.version))
                throw new Error("订阅已变化，请回读后重试");
            this.store.run("INSERT INTO feishu_subscriptions(id,app_id,chat_id,instance_id,kinds_json,scenarios_json,audience,enabled,version,updated_at) VALUES(?,?,?,?,?,?,?,?,1,?) ON CONFLICT(id) DO UPDATE SET kinds_json=excluded.kinds_json,scenarios_json=excluded.scenarios_json,audience=excluded.audience,enabled=excluded.enabled,version=version+1,updated_at=excluded.updated_at", key, appId, chatId, instanceId, JSON.stringify(kinds), JSON.stringify(scenarios), audience, data.enabled === false ? 0 : 1, now());
        });
        this.changed();
        return this.store.get("SELECT * FROM feishu_subscriptions WHERE id=?", key);
    }
    /** Called only after Stock's per-user grant has verified the event and fetched a permitted view. */
    ingestReport(report) {
        const source = `report:${hash(`${report.instanceId}:${report.reportId}:${report.version}`)}`;
        let queued = 0;
        this.store.transaction(() => {
            for (const subscription of this.store.all("SELECT * FROM feishu_subscriptions WHERE instance_id=? AND enabled=1", report.instanceId)) {
                if (!safeJson(subscription.kinds_json).includes(report.kind) || !safeJson(subscription.scenarios_json).some(s => s === "all" || s === (report.scenario ?? "proactive")))
                    continue;
                const view = report.views.find((v) => v.verified && v.audience === subscription.audience);
                if (!view)
                    continue;
                const app = this.app(String(subscription.app_id));
                if (!app?.owner_open_id)
                    continue;
                if (this.store.get("SELECT id FROM feishu_delivery_parts WHERE source_key=? AND app_id=? AND chat_id=?", source, subscription.app_id, subscription.chat_id))
                    continue;
                const conversationId = report.conversationId ?? this.agents.createTopic(String(app.bot_id), { title: [report.tradingDay ?? report.reportDate, report.kind].filter(Boolean).join(" "), audience: subscription.audience === "public" ? "public" : "private", sourceContext: { instanceId: report.instanceId, reportId: report.reportId, version: report.version, tradingDay: report.tradingDay, ...(report.reportDate ? { reportDate: report.reportDate } : {}), kind: report.kind } }).id;
                const publicationKey = `feishu-report:${source}:${hash(`${subscription.app_id}:${subscription.chat_id}`)}`;
                const safeViewContent = this.redactOutboundText(String(subscription.app_id), view.content);
                this.agents.publish(String(app.bot_id), "assistant", "message", safeViewContent, publicationKey, null, null, now(), conversationId);
                if (!this.store.get("SELECT id FROM transcript WHERE source_key=?", publicationKey))
                    this.store.insert("transcript", { id: id(), conversation_id: conversationId, task_id: null, role: "assistant", content: safeViewContent, source_key: publicationKey, created_at: now() });
                splitChunks(safeViewContent).forEach((chunk, part) => this.enqueuePart({ source, appId: String(subscription.app_id), chatId: String(subscription.chat_id), conversationId, content: markdownCard(chunk), actor: String(app.owner_open_id), audience: String(subscription.audience), part, subscriptionId: String(subscription.id), subscriptionVersion: Number(subscription.version), contentKind: report.kind, scenario: report.scenario ?? "proactive" }));
                queued++;
            }
        });
        void this.flushOutbox();
        return { durable: true, queued };
    }
    credentials(row) {
        return { appId: String(row.app_id), appSecret: this.store.decrypt(String(row.app_secret)), brand: row.brand };
    }
    async connect(connectorId) {
        const app = this.store.get("SELECT a.*,c.enabled FROM personal_feishu_apps a JOIN personal_connectors c ON c.id=a.connector_id WHERE a.connector_id=?", connectorId);
        if (!app || app.enabled !== 1 || this.connecting.has(connectorId) || this.transports.has(connectorId))
            return;
        if (appConsumers.has(String(app.app_id)) && appConsumers.get(String(app.app_id)) !== this) {
            this.store.run("UPDATE personal_feishu_apps SET connection='busy' WHERE connector_id=?", connectorId);
            return;
        }
        appConsumers.set(String(app.app_id), this);
        this.connecting.add(connectorId);
        if (!await this.channelAvailable(String(app.app_id), "connect")) {
            this.connecting.delete(connectorId);
            appConsumers.delete(String(app.app_id));
            return;
        }
        const credentials = this.credentials(app);
        // 同一应用只允许一个长连接消费者：其它实例在线时不连接。
        try {
            if (await this.api.onlineInstances(credentials) > 0) {
                this.store.run("UPDATE personal_feishu_apps SET connection='busy',error=NULL WHERE connector_id=?", connectorId);
                this.changed();
                this.connecting.delete(connectorId);
                appConsumers.delete(String(app.app_id));
                return;
            }
        }
        catch {
            this.connecting.delete(connectorId);
            appConsumers.delete(String(app.app_id));
            return;
        }
        if (this.transports.has(connectorId))
            return;
        try {
            void this.api.botInfo(credentials).then((info) => {
                if (!this.closed && (info.openId || info.name || info.avatarUrl)) {
                    this.store.run("UPDATE personal_feishu_apps SET bot_open_id=COALESCE(?,bot_open_id),bot_name=COALESCE(?,bot_name),bot_avatar=COALESCE(?,bot_avatar) WHERE connector_id=?", info.openId ?? null, info.name ?? null, info.avatarUrl ?? null, connectorId);
                    this.changed();
                }
            }).catch(() => { });
            const transport = await this.transportFactory({ appId: credentials.appId, appSecret: credentials.appSecret, brand: credentials.brand }, {
                onMessage: (event) => this.options.routeInbound ? Promise.resolve(this.options.routeInbound(credentials.appId, event, "message")).then(() => { }) : this.receiveMessage(credentials.appId, event),
                onCardAction: (event) => this.options.routeInbound ? Promise.resolve(this.options.routeInbound(credentials.appId, event, "card")) : this.handleCardAction(credentials.appId, event),
            });
            if (this.closed || !this.store.get("SELECT 1 FROM personal_feishu_apps WHERE connector_id=?", connectorId)) {
                this.connecting.delete(connectorId);
                await transport.close().catch(() => { });
                return;
            }
            this.transports.set(connectorId, transport);
            this.store.run("UPDATE personal_feishu_apps SET connection='connected',error=NULL WHERE connector_id=?", connectorId);
            this.store.audit("feishu.connect", "connector", connectorId, {});
        }
        catch (error) {
            appConsumers.delete(String(app.app_id));
            this.store.run("UPDATE personal_feishu_apps SET connection='error',error=? WHERE connector_id=?", safe(error), connectorId);
        }
        this.connecting.delete(connectorId);
        this.changed();
    }
    detachDeleted(ids) {
        for (const [app, consumer] of appConsumers)
            if (consumer === this && !this.store.get("SELECT 1 FROM personal_feishu_apps WHERE app_id=?", app))
                appConsumers.delete(app);
        for (const connector of ids)
            void this.disconnect(connector, "disabled");
    }
    async disconnect(connectorId, status) {
        const app = this.store.get("SELECT app_id FROM personal_feishu_apps WHERE connector_id=?", connectorId);
        if (app && appConsumers.get(String(app.app_id)) === this)
            appConsumers.delete(String(app.app_id));
        const transport = this.transports.get(connectorId);
        this.transports.delete(connectorId);
        try {
            await transport?.close();
        }
        catch { /* 关闭失败不阻断状态更新 */ }
        this.store.run("UPDATE personal_feishu_apps SET connection=?,error=NULL WHERE connector_id=?", status, connectorId);
    }
    changeReceiver(data) {
        const id = text(data.id, 100), botId = text(data.botId, 100);
        const app = this.store.get("SELECT a.bot_id,c.version FROM personal_feishu_apps a JOIN personal_connectors c ON c.id=a.connector_id WHERE c.id=? AND c.kind='feishu'", id);
        if (!app || app.version !== Number(data.version))
            throw new Error("连接器已变化，请刷新后重试");
        if (!this.store.get("SELECT 1 FROM bots WHERE id=? AND status='active' AND workspace_id=? AND owner_user_id=? AND id NOT IN (SELECT bot_id FROM external_bots)", botId, this.store.workspace, this.store.owner))
            throw new Error("助手不存在");
        if (app.bot_id === botId)
            return { ok: true };
        this.store.transaction(() => {
            this.store.run("UPDATE personal_feishu_apps SET bot_id=?,profile_revision=profile_revision+1,profile_status='pending' WHERE connector_id=?", botId, id);
            this.store.run("UPDATE personal_connectors SET version=version+1 WHERE id=?", id);
            this.store.audit("feishu.receiver.change", "connector", id, { botId });
        });
        this.changed();
        return { ok: true };
    }
    async toggle(data) {
        const row = this.store.get("SELECT c.*,a.app_id FROM personal_connectors c JOIN personal_feishu_apps a ON a.connector_id=c.id WHERE c.id=? AND c.kind='feishu'", text(data.id, 100));
        if (!row || row.version !== Number(data.version) || typeof data.enabled !== "boolean")
            throw new Error("连接器已变化，请刷新后重试");
        this.store.run("UPDATE personal_connectors SET enabled=?,version=version+1 WHERE id=?", data.enabled ? 1 : 0, row.id);
        if (data.enabled)
            await this.connect(String(row.id));
        else
            await this.disconnect(String(row.id), "disabled");
        this.changed();
        return { ok: true };
    }
    async remove(data) {
        const row = this.store.get("SELECT c.*,a.app_id FROM personal_connectors c JOIN personal_feishu_apps a ON a.connector_id=c.id WHERE c.id=? AND c.kind='feishu'", text(data.id, 100));
        if (!row || row.version !== Number(data.version))
            throw new Error("连接器已变化，请刷新后重试");
        await this.disconnect(String(row.id), "idle");
        this.groupLists.delete(String(row.app_id));
        this.store.transaction(() => {
            this.store.run("DELETE FROM personal_feishu_messages WHERE app_id=?", row.app_id);
            this.store.run("DELETE FROM personal_feishu_outbound WHERE app_id=?", row.app_id);
            this.store.run("DELETE FROM feishu_group_settings WHERE app_id=?", row.app_id);
            this.store.run("DELETE FROM memory_document_shares WHERE channel='feishu' AND app_id=?", row.app_id);
            this.store.run("DELETE FROM feishu_users WHERE app_id=?", row.app_id);
            this.store.run("DELETE FROM feishu_chat_history WHERE app_id=?", row.app_id);
            this.store.run("DELETE FROM feishu_jev_decisions WHERE app_id=?", row.app_id);
            this.store.run("DELETE FROM feishu_task_actions WHERE app_id=?", row.app_id);
            this.store.run("DELETE FROM feishu_sticker_keys WHERE app_id=?", row.app_id);
            this.store.run("DELETE FROM personal_connectors WHERE id=?", row.id);
            this.store.audit("feishu.remove", "connector", String(row.id), {});
        });
        this.changed();
        return { ok: true };
    }
    setOwnershipGuard(guard) { this.options.ownershipAllowed = guard; }
    async channelAvailable(appId, operation) {
        if (this.quiesced.has(appId))
            return false;
        try {
            return !this.options.ownershipAllowed || await this.options.ownershipAllowed(appId, operation) === true;
        }
        catch {
            return false;
        }
    }
    manageDelivery(call, args) {
        const mapping = this.mappingFor(String(call.task_id ?? ""));
        if (this.options.otherChannelGroup?.(String(call.task_id)) || mapping && (mapping.chat_type !== "p2p" || mapping.sender_open_id !== this.app(String(mapping.app_id))?.owner_open_id))
            throw new Error("投递设置仅在本人私人话题操作");
        if (args.operation === "list")
            return this.subscriptions();
        if (args.operation !== "upsert")
            throw new Error("未知投递设置操作");
        return this.store.transaction(() => {
            const digest = hash(canonical(args)), prior = this.store.get("SELECT * FROM feishu_subscription_receipts WHERE call_id=?", call.id);
            if (prior) {
                if (prior.request_hash !== digest)
                    throw new Error("操作标识内容冲突");
                return safeJson(prior.result_json);
            }
            const result = this.updateSubscription(args);
            this.store.insert("feishu_subscription_receipts", { call_id: String(call.id), request_hash: digest, result_json: JSON.stringify(result) });
            return result;
        });
    }
    setRouting(options) { Object.assign(this.options, options); }
    app(appId) {
        return this.options.sharedApp?.(appId) ?? this.store.get("SELECT a.*,c.enabled FROM personal_feishu_apps a JOIN personal_connectors c ON c.id=a.connector_id WHERE a.app_id=?", appId);
    }
    /** Synchronous commit is the ACK boundary. Model work runs only after this returns. */
    receiveMessage(appId, raw) {
        const event = normalizeFeishuEvent(raw), envelope = record(event.message), sender = record(event.sender);
        const messageId = pick(envelope, ["message_id"]), chatId = pick(envelope, ["chat_id"]);
        const app = this.app(appId);
        if (!app || app.enabled !== 1 || !messageId || !chatId)
            return;
        const tenant = pick(sender, ["tenant_key"]);
        if (app.tenant_key && tenant !== app.tenant_key)
            return;
        const wrappedApp = pick(record(record(raw).header), ["app_id"]);
        if (wrappedApp && wrappedApp !== appId)
            return;
        for (const entry of Array.isArray(envelope.mentions) ? envelope.mentions : []) {
            const mention = record(entry);
            const mentionOpenId = pick(record(mention.id), ["open_id"]);
            const mentionName = pick(mention, ["name"]);
            if (mentionOpenId && mentionName)
                this.cacheUser(appId, mentionOpenId, mentionName);
        }
        const actor = pick(record(sender.sender_id), ["open_id"]);
        const chatType = envelope.chat_type === "group" ? "group" : "p2p";
        if (sender.sender_type !== "user") {
            // Record bot/app messages into rolling chat history so Jev and the assistant see multi-bot context.
            const msgType = pick(envelope, ["message_type", "msg_type"]) ?? "text";
            const senderId = actor ?? pick(record(sender.sender_id), ["user_id"]) ?? String(sender.sender_type ?? "bot");
            const readable = extractQuotedText(envelope, 1200) || extractText(envelope).trim();
            if (readable) {
                const isSelf = senderId === String(app.bot_open_id ?? "") || senderId === appId;
                const senderName = isSelf
                    ? String(this.store.get("SELECT name FROM bots WHERE id=?", String(app.bot_id ?? ""))?.name ?? app.bot_name ?? "助手")
                    : this.userName(appId, senderId);
                this.recordChatHistory({
                    appId,
                    chatId,
                    messageId,
                    senderOpenId: senderId,
                    senderName,
                    isBot: true,
                    msgType,
                    textContent: readable,
                    parentId: pick(envelope, ["parent_id"]),
                    rootId: pick(envelope, ["root_id"]),
                    threadId: pick(envelope, ["thread_id"]),
                    mentions: this.extractMentions(envelope),
                });
            }
            return;
        }
        if (!actor)
            return;
        this.store.run("INSERT OR IGNORE INTO personal_feishu_messages(message_id,app_id,chat_id,chat_type,sender_open_id,created_at,payload) VALUES(?,?,?,?,?,?,?)", messageId, appId, chatId, chatType, actor, now(), JSON.stringify(event));
        queueMicrotask(() => this.recoverInbound());
    }
    async recoverInbound() {
        if (this.closed || this.recovering)
            return;
        this.recovering = true;
        try {
            for (const row of this.store.all("SELECT * FROM personal_feishu_messages WHERE state IN ('pending','retry') AND payload IS NOT NULL AND next_at<=? ORDER BY created_at,rowid", now())) {
                try {
                    if (!await this.channelAvailable(String(row.app_id), "receive") || this.closed)
                        continue;
                    if (row.chat_type === "group")
                        await this.ensureGroupInfo(String(row.app_id), String(row.chat_id));
                    if (!this.closed)
                        await this.routeMessage(row);
                }
                catch (error) {
                    if (this.closed)
                        break;
                    this.store.run("UPDATE personal_feishu_messages SET state='retry',attempts=attempts+1,next_at=?,error=? WHERE app_id=? AND chat_id=? AND message_id=? AND state IN ('pending','retry')", retryAt(Number(row.attempts)), safe(error), row.app_id, row.chat_id, row.message_id);
                }
            }
            void this.flushOutbox();
        }
        finally {
            this.recovering = false;
            for (const resolve of this.recoverWaiters)
                resolve();
            this.recoverWaiters.clear();
        }
    }
    async fetchQuotedEnvelope(appId, chatId, parentId) {
        const local = this.store.get("SELECT payload FROM personal_feishu_messages WHERE app_id=? AND chat_id=? AND message_id=? AND payload IS NOT NULL", appId, chatId, parentId);
        if (local?.payload) {
            const msg = record(record(safeJson(local.payload)).message);
            if (Object.keys(msg).length > 0)
                return msg;
        }
        try {
            const result = await this.requestForApp(appId, "GET", `/open-apis/im/v1/messages/${encodeURIComponent(parentId)}?card_msg_content_type=user_card_content`);
            const items = record(result.data).items;
            const message = Array.isArray(items) && items.length > 0 ? record(items[0]) : undefined;
            if (!message || (typeof message.chat_id === "string" && message.chat_id !== chatId))
                return undefined;
            return message;
        }
        catch {
            return undefined;
        }
    }
    async downloadAndUploadImages(app, botId, requests, prefetched) {
        const ids = [];
        const refs = new Map();
        if (!requests.length || !app.app_secret)
            return { ids, refs };
        const credentials = this.credentials(app);
        const total = requests.length;
        for (let i = 0; i < requests.length; i++) {
            if (this.closed)
                break;
            const { messageId, imageKey } = requests[i];
            const cacheKey = `${messageId}:${imageKey}`;
            try {
                const media = prefetched?.get(cacheKey)
                    ?? await this.api.downloadMessageResource(credentials, messageId, imageKey, "image", attachmentLimit);
                if (this.closed)
                    break;
                if (!media.bytes.length || media.bytes.length > attachmentLimit)
                    continue;
                const ext = imageExtensionForMime(media.mime);
                const name = total > 1 ? `飞书图片_${i + 1}.${ext}` : `飞书图片.${ext}`;
                const file = this.files.upload({ botId, name, data: media.bytes.toString("base64") }, this.store.session);
                await this.files.persist(file.id).catch(() => { });
                ids.push(file.id);
                refs.set(cacheKey, chatAttachmentReference(file.name, file.id));
            }
            catch {
                // Skip failed individual downloads so remaining images and text still route cleanly.
            }
        }
        return { ids, refs };
    }
    async routeMessage(row) {
        const appId = String(row.app_id), chatId = String(row.chat_id), messageId = String(row.message_id), actor = String(row.sender_open_id);
        const app = this.app(appId);
        const ignore = () => this.store.run("UPDATE personal_feishu_messages SET state='ignored' WHERE app_id=? AND chat_id=? AND message_id=? AND state IN ('pending','retry')", appId, chatId, messageId);
        if (!app || app.enabled !== 1) {
            ignore();
            return;
        }
        const event = record(safeJson(row.payload)), envelope = record(event.message);
        const msgType = pick(envelope, ["message_type", "msg_type"]) ?? "text";
        const bodyData = record(safeJson(envelope.content));
        const imageKeys = extractImageKeys(envelope);
        const imageKey = imageKeys[0];
        const fileKey = msgType === "sticker" ? pick(bodyData, ["file_key"]) : undefined;
        const hasImage = imageKeys.length > 0 || msgType === "sticker";
        let content = extractText(envelope).trim();
        const mentionsList = this.extractMentions(envelope);
        for (const m of mentionsList)
            if (m.openId && m.name)
                this.cacheUser(appId, m.openId, m.name);
        const parentId = pick(envelope, ["parent_id"]);
        const envelopeRootId = pick(envelope, ["root_id"]);
        const threadId = pick(envelope, ["thread_id"]);
        const owner = actor === String(app.owner_open_id ?? "");
        const resolvedText = resolveMentions(envelope, content || extractQuotedText(envelope, 1200));
        // Persist every inbound message into rolling chat history before gate checks.
        const senderName = this.userName(appId, actor);
        this.recordChatHistory({
            appId,
            chatId,
            messageId,
            senderOpenId: actor,
            senderName,
            isBot: false,
            msgType,
            textContent: resolvedText || (msgType === "sticker" ? "[表情]" : msgType === "image" ? "[图片]" : ""),
            parentId,
            rootId: envelopeRootId,
            threadId,
            mentions: mentionsList,
            imageKey,
            fileKey,
        });
        if (row.chat_type === "p2p" && (!owner || app.private_enabled === 0)) {
            if (!app.owner_open_id && app.bind_code && content && app.bind_code === hash(content) && Number(app.bind_expires_at) > now()) {
                this.store.run("UPDATE personal_feishu_apps SET owner_open_id=?,bind_code=NULL,bind_expires_at=NULL WHERE connector_id=? AND owner_open_id IS NULL", actor, app.connector_id);
                void this.send(app, chatId, "已绑定主人。").catch(() => { });
            }
            ignore();
            return;
        }
        // Owner private chat silent sticker ingestion (native stickers always ingest; pure images ingest inside a 5-min session).
        if (row.chat_type === "p2p" && owner) {
            const ingestKey = `${appId}:${chatId}`;
            if (msgType === "text" && /^(?:存表情包|入库表情包|开始存表情包)$/.test(content)) {
                this.stickerIngestUntil.set(ingestKey, now() + 5 * 60_000);
                void this.send(app, chatId, "好的，接下来 5 分钟发来的图片和表情包都会静默入库。").catch(() => { });
                ignore();
                return;
            }
            if (msgType === "sticker" && fileKey) {
                await this.ingestPrivateSticker(app, chatId, messageId, { stickerFileKey: fileKey });
                ignore();
                return;
            }
            if (msgType === "image" && imageKey && (this.stickerIngestUntil.get(ingestKey) ?? 0) > now()) {
                await this.ingestPrivateSticker(app, chatId, messageId, { imageKey });
                ignore();
                return;
            }
        }
        const refs = [parentId, envelopeRootId, threadId].filter((v) => !!v);
        const lookup = (ref) => this.store.get("SELECT * FROM feishu_topic_aliases WHERE app_id=? AND chat_id=? AND alias=?", appId, chatId, ref);
        const group = row.chat_type === "group" ? this.groupSetting(appId, chatId) : undefined;
        // Regular groups default to inline quote replies (reply_in_thread = 0) unless enabled or already inside a Feishu thread.
        const inline = row.chat_type === "group" && group?.kind !== "topic" && !threadId && group?.reply_in_thread !== 1;
        // Only claim an unseen external root_id when already inside a Feishu thread (thread_id present)
        // or in p2p (child-before-root delivery). In a group main chat, quoting an unrelated human message
        // carries root_id/parent_id without thread_id; reply on the user's message itself without claiming the quoted message.
        const claimExternalRoot = !!threadId || row.chat_type === "p2p";
        const matches = (claimExternalRoot ? [...refs, messageId] : [messageId, ...(parentId ? [parentId] : [])])
            .map(lookup).filter((v) => !!v);
        // A Feishu thread can start on an inline message. Keep the original message's alias in the group.
        const inlineParent = (ref) => !inline && !ref.job_id && ref.conversation_id === group?.conversation_id;
        const aliases = matches.filter(ref => !inlineParent(ref));
        if (claimExternalRoot && new Set(aliases.map((v) => v.conversation_id)).size > 1)
            throw new Error("conflicting_topic_aliases");
        const alias = aliases[0];
        const existing = alias && (!inline || (owner && alias.job_id))
            ? this.store.get("SELECT bot_id,status FROM conversations WHERE id=?", alias.conversation_id) : undefined;
        if (existing?.status === "deleted") {
            ignore();
            return;
        }
        const receiver = String(existing?.bot_id ?? app.bot_id);
        const destination = this.store.get("SELECT * FROM feishu_destinations WHERE app_id=? AND chat_id=? AND enabled=1", appId, chatId);
        let triggerReason = row.chat_type === "p2p" ? "p2p" : "mention";
        let quotedTextForJev;
        let quotedEnvelope;
        const prefetchedImages = new Map();
        if (row.chat_type === "group") {
            // An unclaimed group cannot execute in the owner's workspace.
            if (!destination) {
                if (!owner) {
                    ignore();
                    return;
                }
                this.claimGroup({ appId, chatId, actorOpenId: actor });
            }
            const botOpenId = String(app.bot_open_id ?? "");
            const mentions = Array.isArray(envelope.mentions) ? envelope.mentions : [];
            const mentioned = !!botOpenId && mentions.some((entry) => pick(record(record(entry).id), ["open_id"]) === botOpenId);
            const mentionedOthers = mentions.some((entry) => {
                const oid = pick(record(record(entry).id), ["open_id"]);
                return !!oid && oid !== botOpenId;
            });
            // A reply to a message the bot has already seen or sent counts as joining that conversation.
            const participated = matches.length > 0;
            const trigger = String(group?.trigger ?? "topic");
            if (trigger === "jev") {
                await this.ensureGroupUsers(appId, chatId);
                if (this.closed)
                    return;
                const resolvedSenderName = this.userName(appId, actor);
                if (resolvedSenderName !== senderName) {
                    this.store.run("UPDATE feishu_chat_history SET sender_name=? WHERE app_id=? AND chat_id=? AND message_id=?", resolvedSenderName.slice(0, 80), appId, chatId, messageId);
                }
                const jevConfig = this.effectiveJevConfig(appId, chatId);
                const botName = String(this.store.get("SELECT name FROM bots WHERE id=?", receiver)?.name ?? app.bot_name ?? "助手");
                const botNames = [...new Set([botName, ...(app.bot_name ? [String(app.bot_name)] : []), ...jevConfig.aliases].map((v) => v.trim()).filter(Boolean))];
                const isReplyToBot = this.isReplyToBotMessage(appId, chatId, botOpenId, parentId, envelopeRootId);
                const cleanedForGate = this.stripMentions(envelope, content, botOpenId).trim();
                const recent = this.recentChatHistory(appId, chatId, jevConfig.jevContextCount, messageId, threadId, envelopeRootId);
                const isAssistant = (item) => item.isBot && (item.senderOpenId === botOpenId || item.senderOpenId === appId);
                const pre = evaluatePreGate({
                    recentAssistant: recent.some(item => isAssistant(item) && item.createdAt >= now() - 30 * 60_000),
                    isSelf: !!botOpenId && actor === botOpenId,
                    isOtherBot: false,
                    mentionedBot: mentioned,
                    mentionedOthers,
                    isReplyToBot,
                    text: cleanedForGate,
                    hasImage,
                    botNames,
                    config: jevConfig,
                });
                if (pre.decision === "ignore") {
                    this.recordJevDecision({ appId, chatId, messageId, senderName: resolvedSenderName, preview: resolvedText || (hasImage ? "[图片]" : ""), outcome: "ignored", reason: pre.reason });
                    ignore();
                    return;
                }
                const decider = this.options.jevDecider;
                const status = decisionStatus(this.store, "feishuInteraction");
                if (pre.decision === "allow" && !decider && !status.available) {
                    triggerReason = pre.reason;
                    this.recordJevDecision({ appId, chatId, messageId, senderName: resolvedSenderName, preview: resolvedText || (hasImage ? "[图片]" : ""), outcome: "allowed", reason: pre.reason });
                }
                else {
                    if (!decider && !status.available) {
                        this.recordJevDecision({ appId, chatId, messageId, senderName: resolvedSenderName,
                            preview: resolvedText || (hasImage ? "[图片]" : ""), outcome: "error",
                            reason: status.configured ? "jev_error" : "no_api_key",
                            error: status.configured ? "Jev 暂不可用" : "未配置 TYPESAFE_API_KEY" });
                        ignore();
                        return;
                    }
                    let imagePayload;
                    if (imageKey && app.app_secret) {
                        try {
                            imagePayload = await this.api.downloadMessageResource(this.credentials(app), messageId, imageKey, "image");
                            prefetchedImages.set(`${messageId}:${imageKey}`, imagePayload);
                        }
                        catch {
                            if (!cleanedForGate && pre.decision !== "allow") {
                                this.recordJevDecision({ appId, chatId, messageId, senderName: resolvedSenderName, preview: "[图片下载失败]", outcome: "ignored", reason: "image_download_failed" });
                                ignore();
                                return;
                            }
                        }
                    }
                    if (parentId) {
                        quotedEnvelope = await this.fetchQuotedEnvelope(appId, chatId, parentId);
                        quotedTextForJev = quotedEnvelope ? (extractQuotedText(quotedEnvelope) || undefined) : undefined;
                    }
                    if (this.closed)
                        return;
                    const recentMessages = recent.map((item) => ({
                        sender: item.senderName || item.senderOpenId,
                        is_assistant: isAssistant(item),
                        text: item.textContent,
                        mentions: item.mentions.map((m) => m.name || m.openId),
                        has_image: item.msgType === "image" || item.msgType === "sticker",
                    }));
                    try {
                        const stickers = jevConfig.banterEnabled && jevConfig.interactionStyle !== "quiet"
                            ? this.stickers.groupCandidates(appId, chatId, jevConfig.interactionStyle === "lively" ? 60_000 : 5 * 60_000, resolvedText, jevConfig.observeSocial)
                            : [];
                        const judgeInput = {
                            stickers,
                            groupName: typeof group?.name === "string" && group.name ? group.name : chatId,
                            assistantName: botName,
                            aliases: jevConfig.aliases,
                            recentMessages,
                            currentMessage: {
                                sender: resolvedSenderName,
                                text: resolvedText || (msgType === "sticker" ? "[表情]" : "[图片]"),
                                mentions: mentionsList.map((m) => m.name || m.openId),
                                is_reply_to_assistant: isReplyToBot,
                                addressed_explicitly: pre.decision === "allow",
                                ...(quotedTextForJev ? { quoted_text: quotedTextForJev } : {}),
                                has_image: hasImage,
                            },
                            ...(imagePayload ? { image: imagePayload } : {}),
                            config: jevConfig,
                        };
                        const scores = decider ? await decider(judgeInput) : await judgeGroupMessageWithJev(this.store, judgeInput);
                        if (this.closed || this.groupSetting(appId, chatId)?.version !== group?.version ||
                            canonical(this.effectiveJevConfig(appId, chatId)) !== canonical(jevConfig))
                            return;
                        const sticker = scores.sticker;
                        const assessment = sticker && !stickers.some(candidate => candidate.id === sticker.value) ? { ...scores, sticker: undefined } : scores;
                        let decision = chooseGroupInteraction(assessment, jevConfig, pre.decision === "allow");
                        if (decision.action === "react" && pre.decision !== "allow") {
                            const last = this.store.get("SELECT created_at FROM feishu_jev_decisions WHERE app_id=? AND chat_id=? AND (outcome IN ('sent','unconfirmed') OR (?=1 AND outcome='observed')) AND reason='social_ack' ORDER BY created_at DESC LIMIT 1", appId, chatId, Number(jevConfig.observeSocial));
                            const pause = { quiet: 120_000, natural: 45_000, lively: 15_000 }[jevConfig.interactionStyle];
                            if (last && Number(last.created_at) > now() - pause)
                                decision = { action: "silence", reason: "reaction_cooldown" };
                        }
                        const entry = {
                            appId, chatId, messageId, senderName: resolvedSenderName, preview: resolvedText || (hasImage ? "[图片]" : ""),
                            named: scores.named, followup: scores.followup, banter: scores.banter, reason: decision.reason,
                            interaction: { decision, scores, style: jevConfig.interactionStyle },
                        };
                        if (decision.action === "react" || decision.action === "sticker") {
                            if (jevConfig.observeSocial) {
                                this.store.transaction(() => { this.recordJevDecision({ ...entry, outcome: "observed" }); ignore(); });
                            }
                            else {
                                const claimed = this.store.transaction(() => {
                                    const result = this.store.run("UPDATE personal_feishu_messages SET state='social_claimed',trigger_reason=? WHERE app_id=? AND chat_id=? AND message_id=? AND state IN ('pending','retry')", decision.action, appId, chatId, messageId);
                                    return result.changes ? this.recordJevDecision({ ...entry, outcome: "unconfirmed" }) : undefined;
                                });
                                if (claimed)
                                    await this.deliverSocial(row, app, decision, claimed, inline, jevConfig, Number(group?.version));
                            }
                            return;
                        }
                        this.recordJevDecision({ ...entry, outcome: decision.action === "text" ? "allowed" : "ignored" });
                        if (decision.action === "silence") {
                            ignore();
                            return;
                        }
                        triggerReason = "jev_text";
                    }
                    catch (error) {
                        this.recordJevDecision({
                            appId,
                            chatId,
                            messageId,
                            senderName: resolvedSenderName,
                            preview: resolvedText || (hasImage ? "[图片]" : ""),
                            outcome: "error",
                            reason: "jev_error",
                            error: safe(error),
                        });
                        if (pre.decision !== "allow") {
                            ignore();
                            return;
                        }
                        triggerReason = pre.reason;
                    }
                }
                content = cleanedForGate || (msgType === "sticker" ? "[表情]" : hasImage ? "[图片]" : "");
                if (!content && pre.decision !== "allow") {
                    ignore();
                    return;
                }
            }
            else {
                const respond = mentioned || trigger === "never" || (trigger === "topic" && participated) || (trigger === "ambient" && mentions.length === 0);
                if (!respond) {
                    ignore();
                    return;
                }
                triggerReason = mentioned ? "mention" : trigger;
                content = this.stripMentions(envelope, content, botOpenId).trim();
                if (!content && !mentioned && !imageKeys.length) {
                    ignore();
                    return;
                }
            }
        }
        else {
            if (!content && !imageKeys.length) {
                ignore();
                return;
            }
            this.store.run("INSERT OR IGNORE INTO feishu_destinations(app_id,chat_id,chat_type,actor_open_id) VALUES(?,?,'p2p',?)", appId, chatId, actor);
        }
        const rootId = inline
            ? messageId
            : threadId
                ? envelopeRootId ?? messageId
                : alias
                    ? String(alias.root_id)
                    : (row.chat_type === "p2p" ? envelopeRootId : undefined) ?? messageId;
        const activeJob = alias?.job_id && owner && this.agents.jobs ? this.store.get("SELECT id FROM agent_jobs WHERE id=? AND bot_id=? AND stopped_at IS NULL", alias.job_id, receiver) : undefined;
        const targetConversationId = inline && !activeJob ? group?.conversation_id : alias?.conversation_id;
        const parentInConversation = !!(parentId && targetConversationId && (this.store.get("SELECT 1 FROM personal_feishu_messages WHERE app_id=? AND chat_id=? AND message_id=? AND state='routed' AND conversation_id=?", appId, chatId, parentId, targetConversationId)
            || this.store.get("SELECT 1 FROM feishu_delivery_parts WHERE app_id=? AND chat_id=? AND message_id=? AND conversation_id=?", appId, chatId, parentId, targetConversationId)));
        if (!quotedEnvelope && parentId && !activeJob && !parentInConversation) {
            quotedEnvelope = await this.fetchQuotedEnvelope(appId, chatId, parentId);
        }
        if (this.closed)
            return;
        const quotedImageKeys = quotedEnvelope && parentId && !activeJob && !parentInConversation
            ? extractImageKeys(quotedEnvelope)
            : [];
        const imageRequests = [
            ...imageKeys.map((key) => ({ messageId, imageKey: key })),
            ...(parentId ? quotedImageKeys.map((key) => ({ messageId: parentId, imageKey: key })) : []),
        ].slice(0, 10);
        const { ids: uploadedIds, refs: uploadedRefMap } = await this.downloadAndUploadImages(app, receiver, imageRequests, prefetchedImages);
        if (this.closed)
            return;
        const ownImageRefs = new Map();
        for (const key of imageKeys) {
            const ref = uploadedRefMap.get(`${messageId}:${key}`);
            if (ref)
                ownImageRefs.set(key, ref);
        }
        const quotedImageRefs = new Map();
        if (parentId) {
            for (const key of quotedImageKeys) {
                const ref = uploadedRefMap.get(`${parentId}:${key}`);
                if (ref)
                    quotedImageRefs.set(key, ref);
            }
        }
        if (msgType === "image" && ownImageRefs.size > 0) {
            content = [...ownImageRefs.values()].join("\n");
        }
        else if (msgType === "post" && ownImageRefs.size > 0) {
            const withImages = extractText(envelope, ownImageRefs).trim();
            content = row.chat_type === "group"
                ? this.stripMentions(envelope, withImages, String(app.bot_open_id ?? "")).trim()
                : withImages;
        }
        const quotedText = quotedEnvelope && !activeJob && !parentInConversation
            ? (extractQuotedText(quotedEnvelope, 1500, quotedImageRefs.size ? quotedImageRefs : undefined) || quotedTextForJev)
            : quotedTextForJev;
        if (row.chat_type === "p2p" && !content && !quotedText) {
            ignore();
            return;
        }
        const userContent = content || (quotedText ? "请查看上述引用消息" : "（在群里 @ 了你）");
        const routedContent = quotedText ? formatQuotedInput(quotedText, userContent) : userContent;
        const clientId = `feishu:${hash(appId + ":" + chatId + ":" + messageId)}`;
        const chatName = typeof group?.name === "string" && group.name ? group.name : undefined;
        let discardedAttachmentKeys = 0;
        this.store.transaction(() => {
            if (!this.store.get("SELECT 1 FROM personal_feishu_messages WHERE app_id=? AND chat_id=? AND message_id=? AND state IN ('pending','retry')", appId, chatId, messageId)) {
                for (const fileId of uploadedIds) {
                    discardedAttachmentKeys += this.files.enqueueAttachmentDeletionInTx(fileId).length;
                    this.store.run("DELETE FROM chat_attachments WHERE id=? AND message_id IS NULL", fileId);
                }
                return;
            }
            const directJob = activeJob && this.store.get("SELECT id FROM agent_jobs WHERE id=? AND bot_id=? AND stopped_at IS NULL", activeJob.id, receiver);
            // Resolve the group binding inside the same transaction as the first input and its receipt.
            // Legacy message aliases to the owner's main chat can trigger replies but never select the group conversation.
            const topic = inline
                ? this.inlineGroupTopic(appId, chatId, receiver)
                : alias ? this.store.get("SELECT conversation_id,audience FROM agent_topics WHERE conversation_id=?", alias.conversation_id) : undefined;
            const accepted = directJob && this.agents.jobs
                ? this.agents.jobs.input(String(directJob.id), userContent, clientId, "direct", this.store.session)
                : this.agents.send(receiver, routedContent, clientId, this.store.session, {
                    audience: topic ? (topic.audience === "public" ? "public" : "private") : row.chat_type === "group" ? "public" : "private",
                    ...(topic ? { conversationId: String(topic.conversation_id) } : {
                        newConversation: true,
                        sourceContext: {
                            channel: "feishu", appId, chatId, chatType: row.chat_type, actorOpenId: actor,
                            tenantKey: event.tenant_key ?? record(event.sender).tenant_key ?? null,
                            ...(chatName ? { chatName } : {}), ...(inline ? { inline: true } : {}),
                        },
                    }),
                });
            if (uploadedIds.length > 0) {
                if (directJob) {
                    const jobMsg = this.store.get("SELECT id FROM agent_messages WHERE source_key=?", `job-input:${directJob.id}:${clientId}`);
                    if (jobMsg) {
                        for (const fileId of uploadedIds) {
                            this.store.run("UPDATE chat_attachments SET message_id=? WHERE id=? AND bot_id=? AND message_id IS NULL", jobMsg.id, fileId, receiver);
                        }
                    }
                }
                else if (this.store.get("SELECT id FROM agent_messages WHERE source_key=?", `agent-input:${receiver}:${clientId}`)) {
                    this.files.bind(uploadedIds, receiver, clientId);
                }
            }
            const taskId = accepted.taskId;
            const conversationId = "conversationId" in accepted ? accepted.conversationId : String(alias.conversation_id);
            if (!directJob && !topic) {
                if (inline)
                    this.store.run(`INSERT INTO feishu_group_settings(app_id,chat_id,conversation_id,updated_at) VALUES(?,?,?,?)
          ON CONFLICT(app_id,chat_id) DO UPDATE SET conversation_id=excluded.conversation_id`, appId, chatId, conversationId, now());
                if (quotedText)
                    this.store.run("UPDATE conversations SET title=? WHERE id=?", (content ? `${content} · ${quotedText}` : quotedText).replace(/\s+/g, " ").slice(0, 60), conversationId);
            }
            const aliasRefs = claimExternalRoot ? [messageId, rootId, ...refs] : [messageId, rootId];
            for (const ref of new Set(aliasRefs)) {
                const old = lookup(ref);
                // A thread may have claimed this root before the inline event arrived. Preserve its
                // alias in either delivery order. Inline turns always use the separate group binding.
                if (old && inline && !directJob)
                    continue;
                if (old && ref !== messageId && inlineParent(old))
                    continue;
                if (old && old.conversation_id !== conversationId)
                    throw new Error("conflicting_topic_aliases");
                this.store.run("INSERT OR IGNORE INTO feishu_topic_aliases(app_id,chat_id,alias,conversation_id,root_id,job_id) VALUES(?,?,?,?,?,?)", appId, chatId, ref, conversationId, rootId, directJob?.id ?? null);
            }
            this.store.run("UPDATE personal_feishu_messages SET state='routed',task_id=?,conversation_id=?,root_id=?,parent_id=?,thread_id=?,inline=?,trigger_reason=?,error=NULL WHERE app_id=? AND chat_id=? AND message_id=?", taskId, conversationId, rootId, parentId ?? null, threadId ?? null, inline ? 1 : 0, triggerReason, appId, chatId, messageId);
        });
        if (discardedAttachmentKeys > 0)
            void this.files.drainPendingDeletions();
        this.changed();
    }
    // The inbound primary key is claimed before posting. An interrupted or ambiguous POST must never start another turn.
    async deliverSocial(row, app, decision, decisionId, inline, config, version) {
        const appId = String(app.app_id), chatId = String(row.chat_id), messageId = String(row.message_id);
        const guard = () => {
            const settings = this.groupSetting(appId, chatId);
            const part = { app_id: appId, chat_id: chatId, actor_open_id: row.sender_open_id, audience: "public", scenario: "conversation", content_kind: "answer" };
            if (!this.deliveryAllowed(part) || settings?.in_group !== 1 || settings.trigger !== "jev" || settings.version !== version ||
                canonical(this.effectiveJevConfig(appId, chatId)) !== canonical(config))
                throw new DeliveryCancelled("群互动设置或授权已变化");
        };
        try {
            if (this.options.authorizeActor && !await this.options.authorizeActor(appId, String(row.sender_open_id), chatId, "group"))
                throw new DeliveryCancelled("群授权已变化");
            guard();
            if (decision.action === "react") {
                const response = await this.requestForApp(appId, "POST", "/open-apis/im/v1/messages/" + encodeURIComponent(messageId) + "/reactions", { reaction_type: { emoji_type: decision.emoji } }, guard);
                if (!pick(record(response.data), ["reaction_id"]))
                    throw new Error("飞书表情回应结果未确认");
            }
            else {
                const sticker = this.stickers.get(decision.stickerId);
                if (!sticker)
                    throw new DeliveryCancelled("表情包已移除");
                const sent = await this.sendGroupSticker(app, chatId, sticker, messageId, !inline, { uuid: decisionId, guard });
                if (!sent)
                    throw new DeliveryCancelled("表情包本地图片缺失且无法以原生表情发送");
            }
            this.store.transaction(() => {
                this.store.run("UPDATE feishu_jev_decisions SET outcome='sent' WHERE id=?", decisionId);
                this.store.run("UPDATE personal_feishu_messages SET state='social_sent' WHERE app_id=? AND chat_id=? AND message_id=?", appId, chatId, messageId);
            });
        }
        catch (error) {
            // Leave unknown network outcomes visible for inspection; do not follow them with text or another sticker.
            const outcome = (error instanceof FeishuApiError && error.status < 500) || error instanceof DeliveryCancelled ? "error" : "unconfirmed";
            this.store.transaction(() => {
                this.store.run("UPDATE feishu_jev_decisions SET outcome=?,error=? WHERE id=?", outcome, safe(error), decisionId);
                this.store.run("UPDATE personal_feishu_messages SET state=?,error=? WHERE app_id=? AND chat_id=? AND message_id=?", "social_" + outcome, safe(error), appId, chatId, messageId);
            });
        }
    }
    groupSetting(appId, chatId) {
        return this.store.get("SELECT * FROM feishu_group_settings WHERE app_id=? AND chat_id=?", appId, chatId);
    }
    inlineGroupTopic(appId, chatId, botId) {
        return this.store.get(`SELECT t.conversation_id,t.audience FROM feishu_group_settings g
      JOIN agent_topics t ON t.conversation_id=g.conversation_id
      JOIN conversations c ON c.id=t.conversation_id
      WHERE g.app_id=? AND g.chat_id=? AND t.bot_id=? AND c.status='open' AND t.audience='public'
        AND json_extract(t.source_context,'$.inline')=1
        AND json_extract(t.source_context,'$.appId')=g.app_id AND json_extract(t.source_context,'$.chatId')=g.chat_id`, appId, chatId, botId);
    }
    groupInfoAttempts = new Map();
    /** Caches the group's name, member count and whether it is a Feishu topic group. */
    groupLists = new Map();
    pendingGroupLists = new Map();
    groupAvatars = new Map();
    progressPatches = new Map();
    lastProgressText = new Map();
    async refreshGroup(appId, chatId, name, listAvatar) {
        const result = await this.requestForApp(appId, "GET", `/open-apis/im/v1/chats/${encodeURIComponent(chatId)}`);
        const data = record(result.data);
        const topic = data.chat_mode === "topic" || data.group_message_type === "thread";
        const members = Number(data.user_count);
        this.store.run(`INSERT INTO feishu_group_settings(app_id,chat_id,name,kind,members,avatar_url,in_group,refreshed_at,updated_at) VALUES(?,?,?,?,?,?,1,?,?)
      ON CONFLICT(app_id,chat_id) DO UPDATE SET name=excluded.name,kind=excluded.kind,members=excluded.members,avatar_url=excluded.avatar_url,in_group=1,refreshed_at=excluded.refreshed_at`, appId, chatId, (pick(data, ["name"]) ?? name ?? "").slice(0, 200) || null, topic ? "topic" : "group", data.user_count != null && Number.isFinite(members) ? members : null, groupAvatarSource(pick(data, ["avatar"])) ?? listAvatar ?? null, now(), now());
    }
    /** Routing needs to know whether a group is a topic group. A failed lookup falls back to the defaults and retries later. */
    async ensureGroupInfo(appId, chatId) {
        if (this.groupSetting(appId, chatId)?.refreshed_at)
            return;
        const key = `${appId}:${chatId}`;
        if ((this.groupInfoAttempts.get(key) ?? 0) > now() - 60_000)
            return;
        this.groupInfoAttempts.set(key, now());
        try {
            await this.refreshGroup(appId, chatId);
        }
        catch {
            this.store.run("INSERT OR IGNORE INTO feishu_group_settings(app_id,chat_id,updated_at) VALUES(?,?,?)", appId, chatId, now());
        }
    }
    groupRows(appId, connectorId) {
        this.store.run("INSERT OR IGNORE INTO feishu_group_settings(app_id,chat_id,updated_at) SELECT app_id,chat_id,? FROM feishu_destinations WHERE app_id=? AND chat_type='group' AND enabled=1", now(), appId);
        const globalOverrides = this.globalJevOverrides();
        const keyConfigured = decisionStatus(this.store, "feishuInteraction").configured || !!this.options.jevDecider;
        return this.store.all("SELECT s.*,d.chat_id AS claimed FROM feishu_group_settings s LEFT JOIN feishu_destinations d ON d.app_id=s.app_id AND d.chat_id=s.chat_id AND d.chat_type='group' AND d.enabled=1 WHERE s.app_id=? AND s.in_group=1 ORDER BY s.name IS NULL,s.name,s.chat_id", appId)
            .map((row) => {
            const groupOverride = sanitizeJevPatch(safeJson(row.jev_config_json));
            const effective = resolveJevConfig(globalOverrides, groupOverride);
            return {
                chatId: String(row.chat_id), name: row.name ? String(row.name) : null, kind: String(row.kind), members: row.members == null ? null : Number(row.members),
                avatarUrl: row.avatar_url ? `/api/feishu/group-avatar?id=${encodeURIComponent(connectorId)}&chat=${encodeURIComponent(String(row.chat_id))}&v=${hash(String(row.avatar_url)).slice(0, 16)}` : null,
                claimed: !!row.claimed, trigger: String(row.trigger), replyInThread: row.reply_in_thread === 1, context: String(row.context ?? ""),
                jevConfig: effective, jevOverrides: groupOverride, jevKeyConfigured: keyConfigured,
                version: Number(row.version),
            };
        });
    }
    ownApp(connectorId) {
        const app = this.store.get("SELECT a.*,c.enabled FROM personal_feishu_apps a JOIN personal_connectors c ON c.id=a.connector_id WHERE a.connector_id=?", text(connectorId, 100));
        if (!app)
            throw new Error("应用不存在");
        return app;
    }
    async groups(data) {
        const app = this.ownApp(data.id), appId = String(app.app_id);
        let error = null;
        if (app.enabled === 1 && app.connection === "connected") {
            const cached = this.groupLists.get(appId);
            if (cached && cached.expiresAt > now())
                error = cached.error;
            else {
                let pending = this.pendingGroupLists.get(appId);
                if (!pending) {
                    pending = this.refreshGroupList(appId).then(error => {
                        this.groupLists.set(appId, { error, expiresAt: now() + (error ? 30_000 : groupCacheMs) });
                        return error;
                    }).finally(() => this.pendingGroupLists.delete(appId));
                    this.pendingGroupLists.set(appId, pending);
                }
                error = await pending;
            }
        }
        const remaining = (this.groupLists.get(appId)?.expiresAt ?? 0) - now();
        return { groups: this.groupRows(appId, String(app.connector_id)), error, cacheForMs: Math.max(0, remaining) };
    }
    async refreshGroupList(appId) {
        try {
            const seen = new Set();
            let pageToken = "";
            for (let page = 0; page < 10; page++) {
                const result = await this.requestForApp(appId, "GET", `/open-apis/im/v1/chats?page_size=100${pageToken ? `&page_token=${encodeURIComponent(pageToken)}` : ""}`);
                const list = record(result.data);
                for (const item of Array.isArray(list.items) ? list.items : []) {
                    const chat = record(item), chatId = pick(chat, ["chat_id"]);
                    if (!chatId)
                        continue;
                    seen.add(chatId);
                    const avatar = groupAvatarSource(pick(chat, ["avatar"]));
                    const cached = this.groupSetting(appId, chatId);
                    if (cached?.refreshed_at && Number(cached.refreshed_at) > now() - groupCacheMs) {
                        this.store.run("UPDATE feishu_group_settings SET in_group=1,avatar_url=COALESCE(?,avatar_url) WHERE app_id=? AND chat_id=?", avatar ?? null, appId, chatId);
                        continue;
                    }
                    await this.refreshGroup(appId, chatId, pick(chat, ["name"]), avatar).catch(() => {
                        this.store.run(`INSERT INTO feishu_group_settings(app_id,chat_id,name,avatar_url,updated_at) VALUES(?,?,?,?,?)
              ON CONFLICT(app_id,chat_id) DO UPDATE SET in_group=1,avatar_url=COALESCE(excluded.avatar_url,avatar_url)`, appId, chatId, pick(chat, ["name"]) ?? null, avatar ?? null, now());
                    });
                }
                pageToken = pick(list, ["page_token"]) ?? "";
                if (list.has_more !== true)
                    break;
                if (!pageToken || page === 9)
                    return "群列表未完整加载";
            }
            for (const row of this.store.all("SELECT chat_id FROM feishu_group_settings WHERE app_id=? AND in_group=1", appId))
                if (!seen.has(String(row.chat_id)))
                    this.store.run("UPDATE feishu_group_settings SET in_group=0 WHERE app_id=? AND chat_id=?", appId, row.chat_id);
            return null;
        }
        catch (e) {
            return safe(e);
        }
    }
    async groupAvatar(data) {
        const app = this.ownApp(data.id), chatId = text(data.chat, 100);
        const group = this.groupSetting(String(app.app_id), chatId);
        const url = group?.in_group === 1 && groupAvatarSource(typeof group.avatar_url === "string" ? group.avatar_url : undefined);
        if (!url || data.v !== hash(url).slice(0, 16))
            return undefined;
        const key = `${app.connector_id}:${chatId}:${url}`;
        const cached = this.groupAvatars.get(key);
        if (cached && cached.expiresAt > now())
            return cached.value;
        for (const [old, entry] of this.groupAvatars)
            if (entry.expiresAt <= now())
                this.groupAvatars.delete(old);
        while (this.groupAvatars.size >= 64)
            this.groupAvatars.delete(this.groupAvatars.keys().next().value);
        const entry = { expiresAt: now() + groupCacheMs, value: this.fetchGroupAvatar(url) };
        this.groupAvatars.set(key, entry);
        return entry.value;
    }
    async fetchGroupAvatar(url) {
        try {
            const response = await (this.options.fetchImpl ?? fetch)(url, { redirect: "error", signal: AbortSignal.timeout(8000) });
            const mime = response.headers.get("content-type")?.split(";")[0]?.trim() ?? "";
            if (!response.ok || !["image/png", "image/jpeg", "image/webp", "image/gif"].includes(mime) ||
                !response.body || Number(response.headers.get("content-length")) > maxGroupAvatarBytes) {
                await response.body?.cancel();
                return undefined;
            }
            const parts = [];
            let size = 0;
            const reader = response.body.getReader();
            try {
                while (true) {
                    const part = await reader.read();
                    if (part.done)
                        break;
                    size += part.value.byteLength;
                    if (size > maxGroupAvatarBytes)
                        return undefined;
                    parts.push(part.value);
                }
                return size ? { bytes: Buffer.concat(parts), mime } : undefined;
            }
            finally {
                await reader.cancel().catch(() => { });
            }
        }
        catch {
            return undefined;
        }
    }
    /** Saves one group's reply mode and context. Saving an unclaimed group lets the bound owner claim it. */
    saveGroup(data) {
        const app = this.ownApp(data.id), appId = String(app.app_id), chatId = text(data.chatId, 100);
        const trigger = String(data.trigger);
        if (!["always", "topic", "ambient", "never", "jev"].includes(trigger))
            throw new Error("触发方式无效");
        if (data.replyInThread !== undefined && typeof data.replyInThread !== "boolean")
            throw new Error("回复方式无效");
        if (typeof data.context !== "string" || data.context.length > 2000)
            throw new Error("系统上下文最多 2000 字");
        const context = data.context.trim();
        const row = this.groupSetting(appId, chatId);
        if (!row || row.in_group !== 1)
            throw new Error("群不存在，请刷新");
        if (Number(data.version) !== Number(row.version))
            throw new Error("设置已变化，请刷新后重试");
        const replyInThread = typeof data.replyInThread === "boolean" ? (data.replyInThread ? 1 : 0) : Number(row.reply_in_thread ?? 0);
        const existingJev = sanitizeJevPatch(safeJson(row.jev_config_json));
        const incomingJev = data.jevConfig !== undefined && data.jevConfig !== null ? sanitizeJevPatch(data.jevConfig) : undefined;
        const nextJev = data.jevConfig === null
            ? {}
            : incomingJev
                ? { ...existingJev, ...incomingJev, ...(incomingJev.criteria ? { criteria: { ...existingJev.criteria, ...incomingJev.criteria } } : {}) }
                : existingJev;
        this.store.transaction(() => {
            if (!this.store.get("SELECT 1 AS ok FROM feishu_destinations WHERE app_id=? AND chat_id=? AND chat_type='group' AND enabled=1", appId, chatId)) {
                if (!app.owner_open_id)
                    throw new Error("请先绑定主人");
                this.claimGroup({ appId, chatId, actorOpenId: String(app.owner_open_id) });
            }
            this.store.run("UPDATE feishu_group_settings SET trigger=?,reply_in_thread=?,context=?,jev_config_json=?,version=version+1,updated_at=? WHERE app_id=? AND chat_id=?", trigger, replyInThread, context, JSON.stringify(nextJev), now(), appId, chatId);
            this.store.audit("feishu.group.save", "connector", String(app.connector_id), { chatId, trigger, replyInThread: replyInThread === 1, context: !!context, hasJevConfig: Object.keys(nextJev).length > 0 });
        });
        this.changed();
        return this.groupRows(appId, String(app.connector_id)).find((group) => group.chatId === chatId);
    }
    claimGroup(data) {
        const app = this.app(data.appId);
        if (!app || app.enabled !== 1 || !app.owner_open_id || data.actorOpenId !== app.owner_open_id)
            throw new Error("仅已绑定主人可以绑定目的地");
        this.store.run("INSERT INTO feishu_destinations(app_id,chat_id,chat_type,actor_open_id) VALUES(?,?,'group',?) ON CONFLICT(app_id,chat_id) DO UPDATE SET actor_open_id=excluded.actor_open_id,enabled=1,version=version+1", data.appId, data.chatId, data.actorOpenId);
        this.changed();
        return { ok: true };
    }
    stripMentions(message, content, botOpenId) {
        let result = content;
        for (const entry of Array.isArray(message.mentions) ? message.mentions : []) {
            const mention = record(entry), key = pick(mention, ["key"]);
            if (!key)
                continue;
            result = result.split(key).join(pick(record(mention.id), ["open_id"]) === botOpenId ? "" : `@${pick(mention, ["name"]) ?? ""}`);
        }
        return result;
    }
    /** Best-effort interim update on the placeholder card when an owner task speaks before calling tools; serialized ahead of the durable final patch. */
    onTaskProgress(taskId, rawText) {
        if (this.closed)
            return;
        const bodyText = rawText.trim();
        if (!bodyText)
            return;
        const mapping = this.replyMappingFor(taskId);
        if (!mapping)
            return;
        const appId = String(mapping.app_id), chatId = String(mapping.chat_id);
        const placeholder = this.store.get("SELECT * FROM feishu_delivery_parts WHERE app_id=? AND chat_id=? AND source_key=? AND state='sent' AND message_id IS NOT NULL", appId, chatId, `placeholder:${appId}:${chatId}:${mapping.message_id}`);
        if (!placeholder?.message_id)
            return;
        const targetId = String(placeholder.message_id);
        const key = JSON.stringify([appId, chatId, targetId]);
        const finalQueued = () => this.store.get("SELECT 1 FROM feishu_delivery_parts WHERE app_id=? AND chat_id=? AND target_id=? AND operation='patch'", appId, chatId, targetId);
        if (finalQueued())
            return;
        const maskedProgress = this.redactOutboundText(appId, bodyText);
        const content = `${maskedProgress.length > 3200 ? `${maskedProgress.slice(0, 3200).trimEnd()}…` : maskedProgress}\n\n*正在继续处理…*`;
        if (this.lastProgressText.get(key) === content)
            return;
        this.lastProgressText.set(key, content);
        const prev = this.progressPatches.get(key) ?? Promise.resolve();
        const next = prev.catch(() => { }).then(async () => {
            // Superseded progress can be dropped, but the final reply always waits for an in-flight edit.
            if (this.lastProgressText.get(key) !== content || this.closed || this.quiesced.has(appId))
                return;
            if (finalQueued())
                return;
            if (!this.deliveryAllowed(placeholder))
                return;
            if (this.options.authorizeActor && !await this.options.authorizeActor(appId, String(placeholder.actor_open_id), chatId, placeholder.audience === "private" ? "p2p" : "group").catch(() => false))
                return;
            await this.requestForApp(appId, "PATCH", `/open-apis/im/v1/messages/${encodeURIComponent(targetId)}`, { content: markdownCard(content) }, () => {
                if (!this.deliveryAllowed(placeholder))
                    throw new DeliveryCancelled("delivery_rules_changed");
                if (finalQueued())
                    throw new DeliveryCancelled("final_reply_queued");
            });
        }).catch(() => {
            // A failed PATCH must not permanently suppress the next identical update.
            if (this.progressPatches.get(key) === next)
                this.lastProgressText.delete(key);
        }).finally(() => {
            if (this.progressPatches.get(key) === next)
                this.progressPatches.delete(key);
        });
        this.progressPatches.set(key, next);
    }
    /** A message the agent just published, by id so simultaneous topic completions cannot race. */
    onPublished(_botId, publication) {
        if (this.closed)
            return;
        const message = this.store.get("SELECT * FROM visible_agent_messages WHERE id=?", publication.messageId);
        if (message)
            this.deliverOrWait(message);
        void this.flushOutbox();
    }
    /**
     * Every second: replies whose publication was missed (Core stopped before it ran) and replies waiting for their
     * placeholder card. A cursor per agent means each message is read once; re-reading every reply ever written, each
     * with a lookup of its Feishu message, every second kept Core's main thread busy for seconds (2026-12-08).
     */
    recoverPublished() {
        for (const { message_id } of this.store.all("SELECT message_id FROM feishu_reply_waiting ORDER BY created_at LIMIT ?", RECOVER_BATCH)) {
            const message = this.store.get("SELECT * FROM visible_agent_messages WHERE id=?", message_id);
            if (!message || this.deliverReply(message) !== "wait")
                this.store.run("DELETE FROM feishu_reply_waiting WHERE message_id=?", message_id);
        }
        const inboxes = this.store.all("SELECT i.bot_id,COALESCE(c.seq,0) seq,(SELECT MAX(m.seq) FROM agent_messages m WHERE m.bot_id=i.bot_id) last FROM agent_inboxes i LEFT JOIN feishu_reply_cursors c ON c.bot_id=i.bot_id");
        for (const inbox of inboxes) {
            if (inbox.last == null || Number(inbox.last) <= Number(inbox.seq))
                continue;
            const rows = this.store.all("SELECT * FROM visible_agent_messages WHERE bot_id=? AND seq>? AND role IN ('assistant','system') AND (kind IN ('message','error') OR source_key LIKE 'job-report:%') ORDER BY seq LIMIT ?", inbox.bot_id, inbox.seq, RECOVER_BATCH);
            for (const message of rows)
                this.deliverOrWait(message);
            // A short batch reached the end, including messages the filter or the visible view skipped.
            const reached = rows.length < RECOVER_BATCH ? Number(inbox.last) : Number(rows.at(-1).seq);
            this.store.run("INSERT INTO feishu_reply_cursors(bot_id,seq) VALUES(?,?) ON CONFLICT(bot_id) DO UPDATE SET seq=excluded.seq", inbox.bot_id, reached);
        }
    }
    deliverOrWait(message) {
        if (this.deliverReply(message) === "wait")
            this.store.run("INSERT OR IGNORE INTO feishu_reply_waiting(message_id,created_at) VALUES(?,?)", message.id, now());
    }
    /** Queues a published reply for Feishu; "wait" while the placeholder card of the message it answers is still being sent. */
    deliverReply(message) {
        const source = String(message.source_key);
        if (!message.task_id || !["assistant", "system"].includes(String(message.role)) || !(message.kind === "message" || message.kind === "error" || source.startsWith("job-report:")) || source.startsWith("routine-report:") || source.startsWith("secret:"))
            return;
        const mapping = this.replyMappingFor(String(message.task_id));
        if (!mapping || this.store.get("SELECT id FROM conversations WHERE id=? AND status='deleted'", mapping.conversation_id))
            return;
        return this.queueReply(mapping, message);
    }
    enqueuePart(input) {
        const content = this.redactOutbound(input.appId, input.content, true);
        const key = hash(`${input.source}:${input.appId}:${input.chatId}:${input.part}`);
        this.store.run("INSERT OR IGNORE INTO feishu_delivery_parts(id,source_key,app_id,chat_id,conversation_id,root_id,job_id,content,msg_type,part,operation,target_id,uuid,actor_open_id,audience,subscription_id,subscription_version,content_kind,scenario,created_at,post_tracking_version,inline) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,1,?)", key, input.source, input.appId, input.chatId, input.conversationId, input.rootId ?? null, input.jobId ?? null, content, input.msgType ?? "interactive", input.part, input.targetId ? "patch" : "send", input.targetId ?? null, key.slice(0, 32), input.actor, input.audience, input.subscriptionId ?? null, input.subscriptionVersion ?? null, input.contentKind ?? null, input.scenario ?? (input.subscriptionId ? "proactive" : "conversation"), now(), input.inline ? 1 : 0);
    }
    queueReply(mapping, message) {
        if (mapping.chat_type === "group" && message.role === "system") {
            // Never leak internal system errors into public Feishu groups, and never spawn
            // standalone "通道通知" topics in NexBot (the error already lives in the originating
            // topic). Only deliver privately to Feishu p2p when the owner has an enabled DM.
            const source = `feishu-private-error:${message.source_key}`;
            const app = this.app(String(mapping.app_id));
            if (!app?.owner_open_id)
                return;
            const destination = this.store.get("SELECT chat_id FROM feishu_destinations WHERE app_id=? AND chat_type='p2p' AND actor_open_id=? AND enabled=1", mapping.app_id, app.owner_open_id);
            if (!destination)
                return;
            if (this.store.get("SELECT id FROM feishu_delivery_parts WHERE source_key=? AND app_id=? AND chat_id=?", source, mapping.app_id, destination.chat_id))
                return;
            const conversationId = String(mapping.conversation_id ?? this.store.get("SELECT conversation_id FROM tasks WHERE id=?", message.task_id)?.conversation_id ?? "");
            const safeErrorText = this.redactOutboundText(String(mapping.app_id), `出错了：${message.content}`);
            this.enqueuePart({
                source,
                appId: String(mapping.app_id),
                chatId: String(destination.chat_id),
                conversationId,
                content: JSON.stringify({ text: safeErrorText }),
                msgType: "text",
                actor: String(app.owner_open_id),
                audience: "private",
                part: 0,
            });
            return;
        }
        if (String(message.source_key).startsWith("routine-report:"))
            return;
        const report = String(message.source_key).startsWith("job-report:");
        // When the assistant already handled Feishu output explicitly via atomic tools (send/react/sticker/silence),
        // skip the automatic fallback delivery so nothing is duplicated or sent after an explicit silence.
        if (!report && message.task_id && this.store.get("SELECT 1 FROM feishu_task_actions WHERE task_id=?", message.task_id))
            return;
        const source = `reply:${message.source_key}`, appId = String(mapping.app_id), chatId = String(mapping.chat_id);
        if (this.store.get("SELECT id FROM feishu_delivery_parts WHERE source_key=? AND app_id=? AND chat_id=?", source, appId, chatId))
            return;
        const conversationId = String(mapping.conversation_id ?? this.store.get("SELECT conversation_id FROM tasks WHERE id=?", message.task_id)?.conversation_id ?? "");
        const pendingPlaceholder = !report ? this.store.get("SELECT state FROM feishu_delivery_parts WHERE app_id=? AND chat_id=? AND source_key=?", appId, chatId, `placeholder:${appId}:${chatId}:${mapping.message_id}`) : undefined;
        if (pendingPlaceholder && pendingPlaceholder.state !== "sent" && pendingPlaceholder.state !== "cancelled")
            return "wait";
        const jobId = report ? this.store.get("SELECT job_id FROM agent_job_reports WHERE id=?", String(message.source_key).slice(11))?.job_id : null;
        const rawText = report ? String(message.content) : message.role === "system" ? `出错了：${message.content}` : String(message.content);
        const safeText = this.redactOutboundText(appId, rawText);
        const format = !report && message.role === "assistant" && chatFormat(safeText) === "post" ? "post" : "text";
        const chunks = report ? [reportBody(safeText)] : format === "post" ? markdownParts(safeText) : splitChunks(safeText);
        this.store.transaction(() => {
            this.store.run("INSERT OR IGNORE INTO personal_feishu_outbound(source_key,app_id,chat_id,created_at,job_id) VALUES(?,?,?,?,?)", source, appId, chatId, now(), jobId ?? null);
            const placeholder = !report ? this.store.get("SELECT message_id FROM feishu_delivery_parts WHERE app_id=? AND chat_id=? AND source_key=? AND state='sent'", appId, chatId, `placeholder:${appId}:${chatId}:${mapping.message_id}`) : undefined;
            const context = safeJson(this.store.get("SELECT source_context FROM agent_topics WHERE conversation_id=?", conversationId)?.source_context);
            chunks.forEach((chunk, part) => {
                const useCard = report || (part === 0 && !!placeholder?.message_id);
                this.enqueuePart({
                    source,
                    appId,
                    chatId,
                    conversationId,
                    rootId: String(mapping.root_id ?? mapping.message_id),
                    ...(useCard ? { content: markdownCard(chunk), msgType: "interactive" } : chatPayload(chunk, format)),
                    actor: String(mapping.sender_open_id),
                    audience: mapping.chat_type === "group" ? "public" : "private",
                    part,
                    contentKind: typeof context.kind === "string" ? context.kind : undefined,
                    jobId: jobId ? String(jobId) : undefined,
                    inline: mapping.inline === 1 && !report,
                    ...(part === 0 && placeholder?.message_id ? { targetId: String(placeholder.message_id) } : {}),
                });
            });
        });
    }
    async requestWithCredentials(appId, method, path, body, beforeSend) {
        const app = this.store.get("SELECT a.*,c.enabled FROM personal_feishu_apps a JOIN personal_connectors c ON c.id=a.connector_id WHERE app_id=?", appId);
        if (!app || app.enabled !== 1 || !await this.channelAvailable(appId, "send"))
            throw new Error("应用已停用或通道正在移交");
        this.assertSafeOutbound(appId, path, body, undefined, true);
        const maskedBody = this.redactOutbound(appId, body, true);
        return this.api.request(this.credentials(app), method, path, maskedBody, () => {
            const current = this.store.get("SELECT c.enabled FROM personal_feishu_apps a JOIN personal_connectors c ON c.id=a.connector_id WHERE a.app_id=?", appId);
            if (this.closed || this.quiesced.has(appId) || current?.enabled !== 1)
                throw new DeliveryCancelled("channel_changed");
            beforeSend?.();
        });
    }
    async uploadImageWithCredentials(appId, bytes, mime, filename, beforeSend) {
        const local = () => this.store.get("SELECT a.*,c.enabled FROM personal_feishu_apps a JOIN personal_connectors c ON c.id=a.connector_id WHERE a.app_id=?", appId);
        const app = local();
        if (!app || app.enabled !== 1 || !await this.channelAvailable(appId, "send"))
            throw new DeliveryCancelled("channel_changed");
        return this.api.uploadImage(this.credentials(app), bytes, mime, filename, () => {
            if (this.closed || this.quiesced.has(appId) || local()?.enabled !== 1)
                throw new DeliveryCancelled("channel_changed");
            beforeSend?.();
        });
    }
    async quiesceApp(appId) {
        this.quiesced.add(appId);
        const app = this.store.get("SELECT connector_id FROM personal_feishu_apps WHERE app_id=?", appId);
        if (app)
            await this.disconnect(String(app.connector_id), "idle");
        for (const task of this.store.all("SELECT DISTINCT t.id FROM tasks t JOIN personal_feishu_messages m ON m.task_id=t.id WHERE m.app_id=? AND t.ended_at IS NULL", appId))
            this.runtime.cancel(String(task.id), "飞书通道正在移交，私人步骤已暂停");
        if (this.draining)
            await new Promise(resolve => this.drainWaiters.add(resolve));
        await Promise.allSettled(this.progressPatches.values());
    }
    async resumeApp(appId) {
        this.quiesced.delete(appId);
        if (!await this.channelAvailable(appId, "connect"))
            return;
        const app = this.store.get("SELECT connector_id FROM personal_feishu_apps WHERE app_id=?", appId);
        if (app)
            await this.connect(String(app.connector_id));
        void this.recoverInbound();
        void this.flushOutbox();
    }
    start() { for (const app of this.store.all("SELECT connector_id FROM personal_feishu_apps"))
        void this.connect(String(app.connector_id)); }
    async requestForApp(appId, method, path, body, beforeSend) {
        const app = this.app(appId);
        if (!app || app.enabled !== 1 || !await this.channelAvailable(appId, "send"))
            throw new Error("应用已停用或通道未移交");
        this.assertSafeOutbound(appId, path, body, undefined, true);
        const maskedBody = this.redactOutbound(appId, body, true);
        if (!app.app_secret && this.options.sendRequest)
            return this.options.sendRequest(appId, method, path, maskedBody, beforeSend);
        return this.api.request(this.credentials(app), method, path, maskedBody, () => {
            if (this.closed || this.quiesced.has(appId))
                throw new DeliveryCancelled("channel_changed");
            beforeSend?.();
        });
    }
    /** One synchronous predicate is reused at claim time and immediately before each provider fetch. */
    deliveryAllowed(part) {
        if (part.conversation_id && this.store.get("SELECT id FROM conversations WHERE id=? AND status='deleted'", part.conversation_id))
            return false;
        if (this.closed || this.quiesced.has(String(part.app_id)))
            return false;
        const app = this.app(String(part.app_id));
        const destination = this.store.get("SELECT * FROM feishu_destinations WHERE app_id=? AND chat_id=? AND enabled=1", part.app_id, part.chat_id);
        if (!app || app.enabled !== 1 || !destination)
            return false;
        if (this.options.destinationAllowed && !this.options.destinationAllowed(String(part.app_id), String(part.actor_open_id), String(part.chat_id), String(part.audience)))
            return false;
        if (destination.chat_type === 'group' && (part.audience !== 'public' || destination.actor_open_id !== app.owner_open_id))
            return false;
        if (part.audience === 'private' && (app.private_enabled === 0 || app.owner_open_id !== part.actor_open_id || destination.chat_type !== 'p2p' || destination.actor_open_id !== part.actor_open_id))
            return false;
        if (part.subscription_id) {
            const subscription = this.store.get("SELECT * FROM feishu_subscriptions WHERE id=?", part.subscription_id);
            if (!subscription || subscription.enabled !== 1 || subscription.app_id !== part.app_id || subscription.chat_id !== part.chat_id || subscription.audience !== part.audience)
                return false;
            const kinds = safeJson(subscription.kinds_json), scenarios = safeJson(subscription.scenarios_json);
            if (!kinds.includes(String(part.content_kind)) || !scenarios.some(value => value === 'all' || value === (part.scenario ?? 'proactive')))
                return false;
            if (Number(subscription.version) !== Number(part.subscription_version))
                this.store.run("UPDATE feishu_delivery_parts SET subscription_version=? WHERE id=?", subscription.version, part.id);
            return true;
        }
        if (destination.chat_type !== 'group')
            return true;
        const rules = this.store.all("SELECT * FROM feishu_subscriptions WHERE app_id=? AND chat_id=? AND enabled=1", part.app_id, part.chat_id).filter(row => safeJson(row.scenarios_json).some(value => value === 'all' || value === 'conversation'));
        return !rules.length || rules.some(row => row.audience === 'public' && safeJson(row.kinds_json).includes(String(part.content_kind)));
    }
    async flushOutbox() {
        if (this.draining || this.closed)
            return;
        this.expireUnknownDeliveries();
        this.draining = true;
        try {
            for (const part of this.store.all("SELECT * FROM feishu_delivery_parts WHERE state='pending' AND next_at<=? ORDER BY created_at,part", now())) {
                if (this.closed)
                    break;
                if (!await this.channelAvailable(String(part.app_id), "send"))
                    continue;
                if (!this.deliveryAllowed(part)) {
                    this.store.run("UPDATE feishu_delivery_parts SET state=?,error=? WHERE id=? AND state='pending'", part.first_post_at == null ? 'cancelled' : 'needs_reconciliation', part.first_post_at == null ? null : 'rules_changed_unknown_delivery', part.id);
                    continue;
                }
                if (this.options.authorizeActor && !await this.options.authorizeActor(String(part.app_id), String(part.actor_open_id), String(part.chat_id), part.audience === "private" ? "p2p" : "group").catch(() => false)) {
                    if (!this.deliveryAllowed(part))
                        this.store.run("UPDATE feishu_delivery_parts SET state=?,error=? WHERE id=? AND state='pending'", part.first_post_at == null ? 'cancelled' : 'needs_reconciliation', part.first_post_at == null ? null : 'rules_changed_unknown_delivery', part.id);
                    else
                        this.store.run("UPDATE feishu_delivery_parts SET next_at=? WHERE id=? AND state='pending'", retryAt(Number(part.attempts)), part.id);
                    continue;
                }
                if (Number(part.part) > 0) {
                    const previous = this.store.get("SELECT state,message_id FROM feishu_delivery_parts WHERE source_key=? AND app_id=? AND chat_id=? AND part=?", part.source_key, part.app_id, part.chat_id, Number(part.part) - 1);
                    if (!previous || previous.state !== "sent")
                        continue;
                    if (!part.root_id) {
                        const first = this.store.get("SELECT message_id FROM feishu_delivery_parts WHERE source_key=? AND app_id=? AND chat_id=? AND part=0", part.source_key, part.app_id, part.chat_id);
                        if (!first?.message_id)
                            continue;
                        part.root_id = first.message_id;
                    }
                }
                if (Number(this.store.run("UPDATE feishu_delivery_parts SET state='sending',root_id=?,attempts=attempts+1 WHERE id=? AND state='pending'", part.root_id ?? null, part.id).changes) !== 1)
                    continue;
                if (part.operation === "patch" && part.target_id) {
                    const key = JSON.stringify([part.app_id, part.chat_id, part.target_id]);
                    this.lastProgressText.delete(key);
                    await this.progressPatches.get(key)?.catch(() => { });
                    if (this.closed)
                        break;
                }
                try {
                    const path = part.operation === "patch" ? `/open-apis/im/v1/messages/${encodeURIComponent(String(part.target_id))}` : part.root_id ? `/open-apis/im/v1/messages/${encodeURIComponent(String(part.root_id))}/reply` : "/open-apis/im/v1/messages?receive_id_type=chat_id";
                    const msgType = String(part.msg_type || "interactive");
                    const result = await this.requestForApp(String(part.app_id), part.operation === "patch" ? "PATCH" : "POST", path, part.operation === "patch" ? { content: part.content } : { receive_id: part.chat_id, msg_type: msgType, content: part.content, uuid: part.uuid, ...(part.root_id && part.inline !== 1 ? { reply_in_thread: true } : {}) }, () => {
                        if (!this.deliveryAllowed(part))
                            throw new DeliveryCancelled("delivery_rules_changed");
                        if (part.operation !== "patch") {
                            const current = this.store.get("SELECT first_post_at,state,uuid FROM feishu_delivery_parts WHERE id=?", part.id);
                            if (current.state !== "sending" || current.uuid !== part.uuid)
                                throw new DeliveryCancelled("delivery_state_changed");
                            if (postWindowExpired(current))
                                throw new DeliveryNeedsReconciliation("uuid_window_expired");
                            this.store.run("UPDATE feishu_delivery_parts SET first_post_at=COALESCE(first_post_at,?),post_tracking_version=1 WHERE id=?", now(), part.id);
                        }
                    });
                    const responseData = record(result.data);
                    const sent = part.operation === "patch" ? String(part.target_id) : pick(responseData, ["message_id"]);
                    const sentThreadId = part.operation === "patch" ? undefined : pick(responseData, ["thread_id"]);
                    if (!sent)
                        throw new Error("missing_provider_receipt");
                    if (this.closed)
                        break;
                    this.recordDelivered(part, sent, sentThreadId);
                }
                catch (error) {
                    if (this.closed)
                        break;
                    const current = this.store.get("SELECT first_post_at FROM feishu_delivery_parts WHERE id=?", part.id);
                    if (error instanceof DeliveryNeedsReconciliation || (part.operation !== "patch" && postWindowExpired(current))) {
                        this.store.run("UPDATE feishu_delivery_parts SET state='needs_reconciliation',error=? WHERE id=?", error instanceof DeliveryNeedsReconciliation ? error.message : "uuid_window_expired", part.id);
                        continue;
                    }
                    if (error instanceof DeliveryCancelled || !this.deliveryAllowed(part)) {
                        this.store.run("UPDATE feishu_delivery_parts SET state=?,error=? WHERE id=? AND state='sending'", current.first_post_at == null ? 'cancelled' : 'needs_reconciliation', current.first_post_at == null ? null : 'rules_changed_unknown_delivery', part.id);
                        continue;
                    }
                    // PATCH is idempotent; invalid/deleted placeholders fall back to the same durable reply UUID.
                    if (part.operation === "patch" && error instanceof FeishuApiError && error.code === 230011)
                        this.store.run("UPDATE feishu_delivery_parts SET state='pending',operation='send',target_id=NULL,next_at=? WHERE id=?", retryAt(Number(part.attempts)), part.id);
                    else
                        this.store.run("UPDATE feishu_delivery_parts SET state='pending',next_at=? WHERE id=?", retryAt(Number(part.attempts)), part.id);
                }
            }
        }
        finally {
            this.draining = false;
            for (const resolve of this.drainWaiters)
                resolve();
            this.drainWaiters.clear();
        }
    }
    /** 有飞书来源任务等待审批时发审批卡片；changed() 触发，去重靠 outbound 表。 */
    scanApprovals() {
        if (this.closed || this.scanning)
            return;
        this.scanning = true;
        void (async () => {
            try {
                const rows = this.store.all("SELECT a.id approval_id,a.argument_hash,t.tool_name,t.arguments_json,t.authorization_snapshot_json,t.task_id FROM approvals a JOIN tool_calls t ON t.id=a.tool_call_id WHERE a.status='pending' AND a.expires_at>? AND NOT EXISTS(SELECT 1 FROM personal_feishu_outbound o WHERE o.source_key='approval:'||a.id) ORDER BY a.created_at", now());
                for (const row of rows) {
                    if (this.store.reviewingApprovals.has(String(row.approval_id)))
                        continue;
                    const mapping = this.mappingFor(String(row.task_id));
                    if (!mapping)
                        continue;
                    const job = this.jobOf(String(row.task_id));
                    const sourceKey = `approval:${row.approval_id}`;
                    const app = this.app(String(mapping.app_id));
                    if (!app || app.enabled !== 1)
                        continue;
                    const privateDestination = this.store.get("SELECT * FROM feishu_destinations WHERE app_id=? AND chat_type='p2p' AND actor_open_id=? AND enabled=1", mapping.app_id, app.owner_open_id);
                    if (!privateDestination)
                        continue;
                    const card = appOnlyApproval(row.tool_name, row.arguments_json, row.authorization_snapshot_json)
                        ? markdownCard("有一项涉及密钥的操作需要审批，请在 NexBot 应用内处理。")
                        : markdownCard(`${job ? `后台任务「${String(job.title)}」\n` : ""}${shareLabel(this.store, record(safeJson(row.arguments_json))) ?? `请求批准：${String(row.tool_name)}\n${JSON.stringify(record(safeJson(row.arguments_json))).slice(0, 800)}`}`, [
                            { text: "同意", value: { kind: "approval", id: row.approval_id, hash: row.argument_hash, decision: "allow" }, style: "primary" },
                            { text: "拒绝", value: { kind: "approval", id: row.approval_id, hash: row.argument_hash, decision: "deny" } },
                            { text: "停止任务", value: { kind: "stop", taskId: row.task_id } },
                        ]);
                    this.store.run("INSERT OR IGNORE INTO personal_feishu_outbound(source_key,app_id,chat_id,created_at) VALUES(?,?,?,?)", sourceKey, mapping.app_id, privateDestination.chat_id, now());
                    this.enqueuePart({ source: sourceKey, appId: String(mapping.app_id), chatId: String(privateDestination.chat_id), conversationId: String(mapping.conversation_id), content: card, actor: String(app.owner_open_id), audience: "private", part: 0 });
                    void this.flushOutbox();
                }
            }
            catch { /* 下次变更再试 */ }
            finally {
                this.scanning = false;
            }
        })();
    }
    /** 卡片按钮回调：只信主人本人，decide 校验参数哈希。 */
    async handleCardAction(appId, raw) {
        try {
            const event = normalizeFeishuEvent(raw);
            const operator = pick(record(event.operator), ["open_id"]);
            const value = record(record(event.action).value);
            const app = this.app(appId);
            if (!app || app.enabled !== 1)
                return { toast: { type: "error", content: "应用不存在" } };
            if (!operator || operator !== String(app.owner_open_id ?? ""))
                return { toast: { type: "error", content: "仅主人可以操作" } };
            if (value.kind === "approval") {
                const approvalId = typeof value.id === "string" ? value.id : "", digest = typeof value.hash === "string" ? value.hash : "";
                const task = this.store.get("SELECT t.task_id,t.tool_name,t.arguments_json,t.authorization_snapshot_json FROM approvals a JOIN tool_calls t ON t.id=a.tool_call_id WHERE a.id=?", approvalId);
                if (task && appOnlyApproval(task.tool_name, task.arguments_json, task.authorization_snapshot_json)) {
                    return { toast: { type: "error", content: "涉及密钥的审批请在 NexBot 应用内处理" } };
                }
                const mapping = task ? this.mappingFor(String(task.task_id)) : undefined;
                if (!mapping || mapping.app_id !== appId || !await this.channelAuthorize({ id: String(task.task_id) }))
                    return { toast: { type: "error", content: "授权已变化" } };
                try {
                    this.runtime.decide(approvalId, digest, value.decision === "allow", this.store.session);
                    this.changed();
                    return { toast: { type: "success", content: value.decision === "allow" ? "已同意" : "已拒绝" } };
                }
                catch (error) {
                    return { toast: { type: "error", content: safe(error) } };
                }
            }
            if (value.kind === "stop") {
                const taskId = typeof value.taskId === "string" ? value.taskId : "";
                if (!taskId || this.mappingFor(taskId)?.app_id !== appId || !await this.channelAuthorize({ id: taskId }))
                    return { toast: { type: "error", content: "任务不存在" } };
                // A background job is stopped as a whole, so it takes no more input.
                const job = this.store.get("SELECT j.id FROM agent_jobs j JOIN tasks t ON t.conversation_id=j.conversation_id WHERE t.id=?", taskId);
                if (job)
                    this.agents.jobs?.stop(String(job.id), "主人已在飞书停止后台任务");
                else
                    this.runtime.cancel(taskId, "主人已在飞书停止任务");
                this.changed();
                return { toast: { type: "success", content: "已停止" } };
            }
            return { toast: { type: "error", content: "未知操作" } };
        }
        catch (error) {
            return { toast: { type: "error", content: safe(error) } };
        }
    }
    globalJevOverrides() {
        const row = this.store.get("SELECT config_json FROM feishu_jev_settings WHERE id=1");
        return sanitizeJevPatch(safeJson(row?.config_json));
    }
    jevDefaults() {
        const row = this.store.get("SELECT config_json,version,updated_at FROM feishu_jev_settings WHERE id=1");
        const overrides = sanitizeJevPatch(safeJson(row?.config_json));
        return {
            config: resolveJevConfig(overrides),
            overrides,
            version: Number(row?.version ?? 1),
            updatedAt: row?.updated_at ? Number(row.updated_at) : null,
            apiKeyConfigured: decisionStatus(this.store, "feishuInteraction").configured || !!this.options.jevDecider,
        };
    }
    saveJevDefaults(data) {
        const existing = this.store.get("SELECT config_json,version FROM feishu_jev_settings WHERE id=1");
        if (existing && data.version !== undefined && Number(data.version) !== Number(existing.version)) {
            throw new Error("Jev 默认配置已变化，请刷新后重试");
        }
        const prev = sanitizeJevPatch(safeJson(existing?.config_json));
        const incoming = sanitizeJevPatch(data.config ?? data);
        const merged = data.reset === true
            ? {}
            : {
                ...prev,
                ...incoming,
                ...(incoming.criteria ? { criteria: { ...prev.criteria, ...incoming.criteria } } : {}),
            };
        const ts = now();
        if (existing) {
            this.store.run("UPDATE feishu_jev_settings SET config_json=?,version=version+1,updated_at=? WHERE id=1", JSON.stringify(merged), ts);
        }
        else {
            this.store.run("INSERT INTO feishu_jev_settings(id,config_json,version,updated_at) VALUES(1,?,1,?)", JSON.stringify(merged), ts);
        }
        this.changed();
        return this.jevDefaults();
    }
    effectiveJevConfig(appId, chatId) {
        const row = this.groupSetting(appId, chatId);
        return resolveJevConfig(this.globalJevOverrides(), safeJson(row?.jev_config_json));
    }
    recordJevDecision(entry) {
        const decisionId = id();
        this.store.insert("feishu_jev_decisions", {
            id: decisionId,
            interaction_json: entry.interaction ? JSON.stringify(entry.interaction) : null,
            app_id: entry.appId,
            chat_id: entry.chatId,
            message_id: entry.messageId,
            sender_name: entry.senderName.slice(0, 80),
            preview: entry.preview.replace(/\s+/g, " ").trim().slice(0, 160),
            outcome: entry.outcome,
            reason: entry.reason,
            named: entry.named ?? null,
            followup: entry.followup ?? null,
            banter: entry.banter ?? null,
            error: entry.error ? entry.error.slice(0, 300) : null,
            created_at: now(),
        });
        this.store.run(`DELETE FROM feishu_jev_decisions WHERE app_id=? AND chat_id=? AND id NOT IN (
        SELECT id FROM feishu_jev_decisions WHERE app_id=? AND chat_id=? ORDER BY created_at DESC, rowid DESC LIMIT 200
      )`, entry.appId, entry.chatId, entry.appId, entry.chatId);
        return decisionId;
    }
    jevDecisions(data) {
        const app = this.ownApp(data.id);
        const appId = String(app.app_id);
        const chatId = typeof data.chatId === "string" && data.chatId.trim() ? data.chatId.trim() : undefined;
        const limit = Math.max(1, Math.min(200, Number(data.limit ?? 50) || 50));
        const rows = chatId
            ? this.store.all("SELECT * FROM feishu_jev_decisions WHERE app_id=? AND chat_id=? ORDER BY created_at DESC, rowid DESC LIMIT ?", appId, chatId, limit)
            : this.store.all("SELECT * FROM feishu_jev_decisions WHERE app_id=? ORDER BY created_at DESC, rowid DESC LIMIT ?", appId, limit);
        return rows.map((row) => ({
            id: String(row.id),
            chatId: String(row.chat_id),
            messageId: String(row.message_id),
            senderName: String(row.sender_name ?? ""),
            preview: String(row.preview ?? ""),
            outcome: String(row.outcome),
            interaction: row.interaction_json ? safeJson(row.interaction_json) : null,
            reason: String(row.reason),
            named: row.named === null || row.named === undefined ? null : Number(row.named),
            followup: row.followup === null || row.followup === undefined ? null : Number(row.followup),
            banter: row.banter === null || row.banter === undefined ? null : Number(row.banter),
            error: row.error ? String(row.error) : null,
            createdAt: Number(row.created_at),
        }));
    }
    cacheUser(appId, openId, name) {
        const cleanName = name.trim().slice(0, 80);
        if (!openId || !cleanName)
            return;
        this.store.run(`INSERT INTO feishu_users(app_id,open_id,name,updated_at) VALUES(?,?,?,?)
       ON CONFLICT(app_id,open_id) DO UPDATE SET name=excluded.name,updated_at=excluded.updated_at`, appId, openId, cleanName, now());
    }
    userName(appId, openId) {
        const cached = this.store.get("SELECT name FROM feishu_users WHERE app_id=? AND open_id=?", appId, openId);
        return typeof cached?.name === "string" && cached.name ? cached.name : openId;
    }
    async ensureGroupUsers(appId, chatId) {
        const key = `${appId}:${chatId}`;
        if ((this.memberSyncAt.get(key) ?? 0) > now() - 10 * 60_000)
            return;
        this.memberSyncAt.set(key, now());
        try {
            const result = await this.requestForApp(appId, "GET", `/open-apis/im/v1/chats/${encodeURIComponent(chatId)}/members?member_id_type=open_id&page_size=100`);
            const items = record(result.data).items;
            if (!Array.isArray(items))
                return;
            for (const item of items) {
                const member = record(item);
                const openId = pick(member, ["member_id", "open_id"]);
                const name = pick(member, ["name"]);
                if (openId && name)
                    this.cacheUser(appId, openId, name);
            }
        }
        catch { /* best-effort member name enrichment */ }
    }
    async resolveMentionTarget(appId, chatId, ref) {
        const cleaned = ref.trim().replace(/^@/, "");
        if (!cleaned)
            return undefined;
        if (cleaned.startsWith("ou_")) {
            return { openId: cleaned, name: this.userName(appId, cleaned) };
        }
        const findCached = () => {
            const rows = this.store.all("SELECT open_id,name FROM feishu_users WHERE app_id=?", appId);
            const lower = cleaned.toLowerCase();
            const exact = rows.find((r) => String(r.name).toLowerCase() === lower);
            if (exact)
                return { openId: String(exact.open_id), name: String(exact.name) };
            const partial = rows.find((r) => String(r.name).toLowerCase().includes(lower));
            return partial ? { openId: String(partial.open_id), name: String(partial.name) } : undefined;
        };
        const hit = findCached();
        if (hit)
            return hit;
        await this.ensureGroupUsers(appId, chatId);
        return findCached();
    }
    extractMentions(envelope) {
        const out = [];
        for (const entry of Array.isArray(envelope.mentions) ? envelope.mentions : []) {
            const mention = record(entry);
            const openId = pick(record(mention.id), ["open_id"]) ?? "";
            const name = pick(mention, ["name"]) ?? "";
            if (openId || name)
                out.push({ openId, name });
        }
        return out;
    }
    isReplyToBotMessage(appId, chatId, botOpenId, parentId, rootId) {
        const ref = parentId || rootId;
        if (!ref)
            return false;
        const hist = this.store.get("SELECT is_bot,sender_open_id FROM feishu_chat_history WHERE app_id=? AND chat_id=? AND message_id=?", appId, chatId, ref);
        if (hist)
            return Number(hist.is_bot) === 1 && (hist.sender_open_id === botOpenId || hist.sender_open_id === appId);
        if (this.store.get("SELECT 1 FROM feishu_delivery_parts WHERE app_id=? AND chat_id=? AND message_id=?", appId, chatId, ref))
            return true;
        if (this.store.get("SELECT 1 FROM feishu_task_actions WHERE app_id=? AND chat_id=? AND message_id=? AND action IN ('send','sticker')", appId, chatId, ref))
            return true;
        return false;
    }
    recordChatHistory(entry) {
        this.store.run(`INSERT OR REPLACE INTO feishu_chat_history(app_id,chat_id,message_id,sender_open_id,sender_name,is_bot,msg_type,text_content,parent_id,root_id,thread_id,mentions_json,image_key,file_key,created_at)
       VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)`, entry.appId, entry.chatId, entry.messageId, entry.senderOpenId, entry.senderName.slice(0, 80), entry.isBot ? 1 : 0, entry.msgType, entry.textContent.slice(0, 2000), entry.parentId ?? null, entry.rootId ?? null, entry.threadId ?? null, JSON.stringify(entry.mentions ?? []), entry.imageKey ?? null, entry.fileKey ?? null, now());
        this.store.run(`DELETE FROM feishu_chat_history WHERE app_id=? AND chat_id=? AND message_id NOT IN (
        SELECT message_id FROM feishu_chat_history WHERE app_id=? AND chat_id=? ORDER BY created_at DESC, rowid DESC LIMIT 100
      )`, entry.appId, entry.chatId, entry.appId, entry.chatId);
    }
    recentChatHistory(appId, chatId, limit, excludeMessageId, threadId, rootId) {
        const cap = Math.max(1, Math.min(30, limit));
        return recentFeishuChatRows(this.store, appId, chatId, excludeMessageId ?? "", cap, { threadId, rootId }).map((row) => {
            const parsedMentions = safeJson(row.mentions_json);
            const mentions = Array.isArray(parsedMentions)
                ? parsedMentions.map((m) => ({ openId: String(record(m).openId ?? ""), name: String(record(m).name ?? "") }))
                : [];
            return {
                messageId: String(row.message_id),
                senderOpenId: String(row.sender_open_id),
                senderName: String(row.sender_name ?? ""),
                isBot: Number(row.is_bot) === 1,
                msgType: String(row.msg_type ?? "text"),
                textContent: String(row.text_content ?? ""),
                parentId: row.parent_id ? String(row.parent_id) : null,
                mentions,
                createdAt: Number(row.created_at),
            };
        });
    }
    async ingestPrivateSticker(app, _chatId, messageId, input) {
        const appId = String(app.app_id);
        let downloaded;
        if (app.app_secret) {
            try {
                if (input.imageKey) {
                    downloaded = await this.api.downloadMessageResource(this.credentials(app), messageId, input.imageKey, "image");
                }
                else if (input.stickerFileKey) {
                    downloaded = await this.api.downloadMessageResource(this.credentials(app), messageId, input.stickerFileKey, "file");
                }
            }
            catch { /* native sticker_file_key can still be stored without local bytes */ }
        }
        try {
            const suffix = (input.stickerFileKey ?? input.imageKey ?? messageId).slice(-6);
            this.stickers.create({
                name: input.stickerFileKey ? `飞书表情-${suffix}` : `表情包-${suffix}`,
                tags: [],
                usageHint: "",
                ...(downloaded ? { bytes: downloaded.bytes, mime: downloaded.mime } : {}),
                sourceKind: input.stickerFileKey ? "feishu_sticker" : "local_image",
                appId,
                stickerFileKey: input.stickerFileKey,
                imageKey: input.imageKey,
            });
            await this.requestForApp(appId, "POST", `/open-apis/im/v1/messages/${encodeURIComponent(messageId)}/reactions`, { reaction_type: { emoji_type: "OK" } }).catch(() => { });
            this.changed();
        }
        catch { /* silent ingest best-effort */ }
    }
    async executeInteractiveTool(call, args, row, authorize) {
        const tool = String(args.tool ?? "");
        const params = record(args.parameters);
        await authorize();
        connectorAccess(this.store, args);
        const app = this.store.get("SELECT a.*,c.enabled FROM personal_feishu_apps a JOIN personal_connectors c ON c.id=a.connector_id WHERE a.connector_id=?", String(row.id));
        if (!app)
            throw new Error("飞书应用不存在");
        const appId = String(app.app_id);
        const taskId = String(call.task_id ?? "");
        const origin = this.mappingFor(taskId);
        const requireOwnerPrivate = () => {
            if (this.options.otherChannelGroup?.(taskId) || origin && (origin.chat_type !== "p2p" || origin.sender_open_id !== app.owner_open_id)) {
                throw new Error("此配置工具仅限在本人私聊或 NexBot 内操作");
            }
        };
        if (tool === "feishu_sticker_manage") {
            requireOwnerPrivate();
            const op = String(params.operation ?? "");
            if (op === "list")
                return { text: JSON.stringify({ stickers: this.stickers.list() }), images: [] };
            if (op === "update") {
                const updated = this.stickers.update(String(params.sticker_id ?? ""), { name: params.name, tags: params.tags, usageHint: params.usage_hint });
                this.changed();
                return { text: JSON.stringify({ ok: true, sticker: updated }), images: [] };
            }
            if (op === "delete") {
                this.stickers.remove(String(params.sticker_id ?? ""));
                this.changed();
                return { text: JSON.stringify({ ok: true }), images: [] };
            }
            return { text: JSON.stringify({ error: "未知表情包操作" }), images: [], isError: true };
        }
        if (tool === "feishu_group_config") {
            requireOwnerPrivate();
            const op = String(params.operation ?? "");
            if (op === "get") {
                return {
                    text: JSON.stringify({
                        defaults: this.jevDefaults(),
                        groups: this.groupRows(appId, String(app.connector_id)),
                    }),
                    images: [],
                };
            }
            if (op === "update_defaults") {
                const next = this.saveJevDefaults({ config: params.jev_config ?? params });
                return { text: JSON.stringify({ ok: true, defaults: next }), images: [] };
            }
            if (op === "decisions") {
                const decisions = this.jevDecisions({
                    id: String(app.connector_id),
                    ...(typeof params.chat_id === "string" ? { chatId: params.chat_id } : {}),
                    ...(params.limit !== undefined ? { limit: params.limit } : {}),
                });
                return { text: JSON.stringify({ decisions }), images: [] };
            }
            if (op === "update_group") {
                const chatId = text(params.chat_id, 100);
                const current = this.groupSetting(appId, chatId);
                if (!current)
                    throw new Error("群不存在");
                const saved = this.saveGroup({
                    id: String(app.connector_id),
                    chatId,
                    trigger: typeof params.trigger === "string" ? params.trigger : String(current.trigger),
                    replyInThread: typeof params.reply_in_thread === "boolean" ? params.reply_in_thread : current.reply_in_thread === 1,
                    context: typeof params.context === "string" ? params.context : String(current.context ?? ""),
                    ...(params.jev_config !== undefined ? { jevConfig: params.jev_config } : {}),
                    version: Number(current.version),
                });
                return { text: JSON.stringify({ ok: true, group: saved }), images: [] };
            }
            return { text: JSON.stringify({ error: "未知群配置操作" }), images: [], isError: true };
        }
        if (tool === SHARE_TOOL) {
            requireOwnerPrivate();
            const op = String(params.operation ?? "");
            if (op === "list")
                return { text: JSON.stringify({ groups: groupDocuments(this.store, appId) }), images: [] };
            if (op === "share" || op === "unshare") {
                setDocumentShare(this.store, { documentId: params.document_id, appId, chatId: params.chat_id, shared: op === "share" }, "feishu");
                this.changed();
                return { text: JSON.stringify({ ok: true, groups: groupDocuments(this.store, appId) }), images: [] };
            }
            return { text: JSON.stringify({ error: "未知文档授权操作" }), images: [], isError: true };
        }
        // Current-chat interactive tools (feishu_send / feishu_react / feishu_sticker / feishu_silence)
        if (!origin || String(origin.app_id) !== appId) {
            return { text: JSON.stringify({ error: "当前任务不是来自该飞书会话，不能调用飞书会话交互工具" }), images: [], isError: true };
        }
        const chatId = String(origin.chat_id);
        const botName = String(this.store.get("SELECT name FROM bots WHERE id=?", String(app.bot_id ?? ""))?.name ?? app.bot_name ?? "助手");
        const recordAction = (action, messageId, detail) => {
            this.store.insert("feishu_task_actions", {
                id: id(),
                task_id: taskId,
                app_id: appId,
                chat_id: chatId,
                action,
                message_id: messageId,
                detail_json: JSON.stringify(detail),
                created_at: now(),
            });
        };
        if (tool === "feishu_silence") {
            const reason = typeof params.reason === "string" ? params.reason.trim().slice(0, 200) : "";
            recordAction("silence", null, { reason });
            return { text: JSON.stringify({ ok: true, silent: true }), images: [] };
        }
        if (tool === "feishu_react") {
            const emojiType = text(params.emoji_type, 64);
            const targetMessageId = typeof params.message_id === "string" && params.message_id.trim()
                ? params.message_id.trim()
                : String(origin.message_id);
            const res = await this.requestForApp(appId, "POST", `/open-apis/im/v1/messages/${encodeURIComponent(targetMessageId)}/reactions`, {
                reaction_type: { emoji_type: emojiType },
            });
            recordAction("react", targetMessageId, { emojiType });
            return { text: JSON.stringify({ ok: true, messageId: targetMessageId, emojiType, reactionId: pick(record(res.data), ["reaction_id"]) ?? null }), images: [] };
        }
        if (tool === "feishu_send") {
            const rawContent = this.redactOutboundText(appId, text(params.content, 16_000));
            const format = chatFormat(rawContent, params.format);
            const replyTo = typeof params.reply_to === "string" && params.reply_to.trim() ? params.reply_to.trim() : undefined;
            const replyInThread = typeof params.reply_in_thread === "boolean"
                ? params.reply_in_thread
                : !!replyTo && origin.inline !== 1;
            const rawMentions = Array.isArray(params.mentions) ? params.mentions.map((v) => String(v ?? "").trim()).filter(Boolean) : [];
            const resolvedMentions = [];
            for (const ref of rawMentions.slice(0, 10)) {
                const resolved = await this.resolveMentionTarget(appId, chatId, ref);
                if (resolved && /^ou_[\w-]+$/.test(resolved.openId) && !resolvedMentions.some((m) => m.openId === resolved.openId))
                    resolvedMentions.push(resolved);
            }
            let formatted = rawContent;
            const prepended = [];
            for (const m of resolvedMentions) {
                const name = m.name.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
                const atMarkup = `<at user_id="${m.openId}">${name}</at>`;
                const needle = `@${m.name}`;
                if (m.name && formatted.includes(needle))
                    formatted = formatted.replace(needle, () => atMarkup);
                else
                    prepended.push(atMarkup);
            }
            if (prepended.length)
                formatted = prepended.join(" ") + (format === "post" ? "\n" : " ") + formatted;
            const readableSummary = formatted.replace(/<at\s+user_id="([^"]+)">([^<]*)<\/at>/g, (_, openId, name) => "@" + (resolvedMentions.find((m) => m.openId === openId)?.name ?? name));
            const { msgType, content: payloadContent } = format === "card"
                ? { msgType: "interactive", content: markdownCard(formatted) }
                : chatPayload(formatted, format);
            // A tool invocation represents a single send. Never partially deliver it or retry as text.
            if (format === "post" && !postFits(payloadContent)) {
                return { text: JSON.stringify({ error: "飞书富文本过长，请按段落拆成多条消息发送。" }), images: [], isError: true };
            }
            const endpoint = replyTo
                ? `/open-apis/im/v1/messages/${encodeURIComponent(replyTo)}/reply`
                : "/open-apis/im/v1/messages?receive_id_type=chat_id";
            const body = replyTo
                ? { msg_type: msgType, content: payloadContent, ...(replyInThread ? { reply_in_thread: true } : {}) }
                : { receive_id: chatId, msg_type: msgType, content: payloadContent };
            const res = await this.requestForApp(appId, "POST", endpoint, body);
            const sentMessageId = pick(record(res.data), ["message_id"]) ?? "";
            recordAction("send", sentMessageId || null, { format, replyTo: replyTo ?? null, mentions: resolvedMentions.map((m) => m.name) });
            if (sentMessageId) {
                this.recordChatHistory({
                    appId,
                    chatId,
                    messageId: sentMessageId,
                    senderOpenId: String(app.bot_open_id ?? appId),
                    senderName: botName,
                    isBot: true,
                    msgType,
                    textContent: readableSummary,
                    parentId: replyTo,
                    rootId: replyTo ?? sentMessageId,
                    mentions: resolvedMentions,
                });
                if (origin.conversation_id) {
                    const aliasRoot = origin.inline === 1 ? sentMessageId : String(origin.root_id ?? sentMessageId);
                    this.store.run("INSERT OR IGNORE INTO feishu_topic_aliases(app_id,chat_id,alias,conversation_id,root_id,job_id) VALUES(?,?,?,?,?,NULL)", appId, chatId, sentMessageId, String(origin.conversation_id), aliasRoot);
                }
            }
            return { text: JSON.stringify({ ok: true, messageId: sentMessageId || null, format, replyTo: replyTo ?? null }), images: [] };
        }
        if (tool === "feishu_sticker") {
            const stickerId = typeof params.sticker_id === "string" && params.sticker_id.trim() ? params.sticker_id.trim() : undefined;
            const query = typeof params.query === "string" ? params.query.trim() : "";
            const sticker = stickerId ? this.stickers.get(stickerId) : this.stickers.match(query);
            if (!sticker) {
                return {
                    text: JSON.stringify({ ok: false, error: "未匹配到表情包", available: this.stickers.catalogSummary(25) }),
                    images: [],
                    isError: true,
                };
            }
            const replyTo = typeof params.reply_to === "string" && params.reply_to.trim() ? params.reply_to.trim() : undefined;
            const replyInThread = !!replyTo && origin.inline !== 1;
            const sent = await this.sendGroupSticker(app, chatId, sticker, replyTo, replyInThread);
            if (!sent)
                return { text: JSON.stringify({ ok: false, error: "表情包本地图片缺失且无法以原生表情发送" }), images: [], isError: true };
            const { sentMessageId, sentType } = sent;
            recordAction("sticker", sentMessageId || null, { stickerId: sticker.id, name: sticker.name, sentType, replyTo: replyTo ?? null });
            if (sentMessageId) {
                if (origin.conversation_id) {
                    const aliasRoot = origin.inline === 1 ? sentMessageId : String(origin.root_id ?? sentMessageId);
                    this.store.run("INSERT OR IGNORE INTO feishu_topic_aliases(app_id,chat_id,alias,conversation_id,root_id,job_id) VALUES(?,?,?,?,?,NULL)", appId, chatId, sentMessageId, String(origin.conversation_id), aliasRoot);
                }
            }
            return { text: JSON.stringify({ ok: true, messageId: sentMessageId || null, stickerId: sticker.id, name: sticker.name, sentType }), images: [] };
        }
        return { text: JSON.stringify({ error: "未知飞书工具" }), images: [], isError: true };
    }
    async sendGroupSticker(app, chatId, sticker, replyTo, replyInThread, delivery) {
        const appId = String(app.app_id);
        const endpoint = replyTo
            ? `/open-apis/im/v1/messages/${encodeURIComponent(replyTo)}/reply`
            : "/open-apis/im/v1/messages?receive_id_type=chat_id";
        let sentThreadId;
        const sendPayload = async (msgType, content) => {
            const body = replyTo
                ? { msg_type: msgType, content, ...(replyInThread ? { reply_in_thread: true } : {}) }
                : { receive_id: chatId, msg_type: msgType, content };
            const res = await this.requestForApp(appId, "POST", endpoint, { ...body, ...(delivery ? { uuid: delivery.uuid } : {}) }, delivery?.guard);
            const sent = pick(record(res.data), ["message_id"]);
            if (sent)
                sentThreadId = pick(record(res.data), ["thread_id"]);
            if (!sent && delivery)
                throw new Error("飞书发送结果未确认");
            return sent ?? "";
        };
        const keys = this.stickers.getKeys(sticker.id, appId);
        let sentMessageId = "";
        let sentType = "image";
        if (keys.stickerFileKey) {
            try {
                sentMessageId = await sendPayload("sticker", JSON.stringify({ file_key: keys.stickerFileKey }));
                sentType = "sticker";
            }
            catch (error) {
                // A timeout can mean Feishu accepted the native sticker. Never send a second format on an uncertain result.
                if (delivery && (!(error instanceof FeishuApiError) || error.status >= 500))
                    throw error;
            }
        }
        if (!sentMessageId) {
            let imageKey = keys.imageKey;
            if (!imageKey) {
                const img = this.stickers.getImage(sticker.id);
                if (!img)
                    return undefined;
                const bytes = new Uint8Array(img.bytes);
                const filename = sticker.id + ".png";
                if (app.app_secret)
                    imageKey = await this.uploadImageWithCredentials(appId, bytes, img.mime, filename, delivery?.guard);
                else if (this.options.uploadImage)
                    imageKey = await this.options.uploadImage(appId, bytes, img.mime, filename, delivery?.guard);
                if (!imageKey)
                    throw new Error("上传表情包图片失败");
                this.stickers.setKey(sticker.id, appId, { imageKey });
            }
            sentMessageId = await sendPayload("image", JSON.stringify({ image_key: imageKey }));
            sentType = "image";
        }
        this.stickers.recordUse(sticker.id);
        if (sentMessageId) {
            this.recordChatHistory({
                appId,
                chatId,
                messageId: sentMessageId,
                senderOpenId: String(app.bot_open_id ?? appId),
                senderName: String(this.store.get("SELECT name FROM bots WHERE id=?", app.bot_id)?.name ?? app.bot_name ?? "助手"),
                isBot: true,
                msgType: sentType,
                textContent: `[表情包：${sticker.name}]`,
                parentId: replyTo,
                rootId: replyTo ?? sentMessageId,
                threadId: sentThreadId,
            });
        }
        return { sentMessageId, sentType };
    }
    async send(app, chatId, content, replyMessageId) {
        const safeContent = this.redactOutboundText(String(app.app_id), content);
        for (const chunk of splitChunks(safeContent))
            await this.sendRaw(app, chatId, JSON.stringify({ text: chunk }), replyMessageId, "text");
    }
    /** Sends one Feishu message and returns its message_id ('' when the response carries none). */
    async sendRaw(app, chatId, content, replyMessageId, msgType = "text") {
        const credentials = this.credentials(app);
        const path = replyMessageId
            ? `/open-apis/im/v1/messages/${encodeURIComponent(replyMessageId)}/reply`
            : "/open-apis/im/v1/messages?receive_id_type=chat_id";
        const rawBody = replyMessageId ? { msg_type: msgType, content } : { receive_id: chatId, msg_type: msgType, content };
        this.assertSafeOutbound(credentials.appId, path, rawBody, undefined, true);
        const body = this.redactOutbound(credentials.appId, rawBody, true);
        const result = await this.api.request(credentials, "POST", path, body);
        return pick(record(record(result).data), ["message_id"]) ?? "";
    }
    async close() {
        this.closed = true;
        clearInterval(this.recovery);
        await Promise.all([this.draining ? new Promise(r => this.drainWaiters.add(r)) : Promise.resolve(), this.recovering ? new Promise(r => this.recoverWaiters.add(r)) : Promise.resolve(), Promise.allSettled(this.progressPatches.values())]);
        this.job?.controller.abort();
        this.job = undefined;
        this.userAuth?.controller.abort();
        this.userAuth = undefined;
        for (const transport of this.transports.values())
            await transport.close().catch(() => { });
        this.transports.clear();
        for (const [appId, owner] of appConsumers)
            if (owner === this)
                appConsumers.delete(appId);
    }
}
function safeJson(value) { try {
    return JSON.parse(String(value));
}
catch {
    return {};
} }
