import { publicFailureText } from "../../shared/public-errors.ts";
import { githubMonitorCapability } from "./github-monitor-capability.ts";
import { isIP } from "node:net";
import { assertPublicUrl, assertPublicUrlSync, createPublicFetch, isPrivateHostname, PublicNetGuardError } from "./net-guard.ts";
import { RemoteMcpClient, McpHttpError } from "../mcp-http.ts";
import { id, now, text } from "./store.ts";
import { ConnectorOAuth } from "./connector-oauth.ts";
import { GITHUB_API, GithubProvider, GithubProviderError, validateGithubArguments } from "./github-provider.ts";
import { GmailProvider, GmailProviderError, validateGmailArguments } from "./gmail-provider.ts";
function object(value) { return !!value && typeof value === "object" && !Array.isArray(value); }
function redactValue(value, redact) {
    if (typeof value === "string")
        return redact(value);
    if (Array.isArray(value))
        return value.map((entry) => redactValue(entry, redact));
    if (object(value))
        return Object.fromEntries(Object.entries(value).map(([key, entry]) => [redact(key), redactValue(entry, redact)]));
    return value;
}
export function connectorUrl(value, options) {
    const allowPrivate = options?.allowPrivate !== false;
    const url = new URL(text(value, 2048));
    const host = url.hostname.replace(/^\[|\]$/g, "").toLowerCase();
    if (!allowPrivate) {
        if (url.username || url.password || url.hash || url.search || url.protocol !== "https:")
            throw new Error("请使用公网 HTTPS 地址；令牌请填写在独立字段。");
        if (isPrivateHostname(host))
            throw new Error("不允许连接本机或私有网络地址");
        return url.href;
    }
    const privateHost = host === "localhost" || host === "::1" || (isIP(host) === 4 && /^127\.|^10\.|^192\.168\.|^172\.(1[6-9]|2\d|3[01])\./.test(host));
    if (url.username || url.password || url.hash || url.search || !["http:", "https:"].includes(url.protocol) || (url.protocol === "http:" && !privateHost))
        throw new Error("请使用 HTTPS 地址；本机或私有网络可使用 HTTP。令牌请填写在独立字段。");
    if (host === "0.0.0.0" || host === "::" || host.startsWith("169.254.") || (isIP(host) === 6 && /^fe[89ab]/i.test(host)))
        throw new Error("不能连接未指定地址或链路本地地址");
    return url.href;
}
export function connectorAccess(store, args) {
    const connectorId = text(args.connectorId, 100);
    // Connector tool grants were retired: every enabled connector serves every bot in the workspace.
    const row = store.get("SELECT * FROM personal_connectors WHERE id=? AND enabled=1 AND workspace_id=? AND owner_user_id=?", connectorId, store.workspace, store.owner);
    if (!row || row.kind === "wecom")
        throw new Error("连接器不存在或已停用");
    if (row.kind === "feishu" && !store.get("SELECT 1 FROM personal_feishu_apps WHERE connector_id=?", row.id))
        throw new Error("飞书应用不存在或已失效");
    if (row.provider === "gmail" && !row.credential)
        throw new Error("Gmail 授权已失效，请重新连接");
    if (row.provider === "github" && !row.credential)
        throw new Error("GitHub 授权已失效，请重新连接");
    if (args.action === "connector.call") {
        const name = text(args.tool, 200);
        if (!JSON.parse(String(row.tools_json)).some((tool) => tool.name === name))
            throw new Error("连接器没有这个工具");
        if (!object(args.parameters ?? {}) || JSON.stringify(args.parameters ?? {}).length > 32_000)
            throw new Error("连接器参数无效或过大");
        if (typeof args.connectorVersion !== "number" || !Number.isSafeInteger(args.connectorVersion)) {
            throw new Error("connector.call 缺少必填参数 connectorVersion（整数）；请将 connector.tools 返回的 connectorVersion 放在 broker 顶层。");
        }
        if (args.connectorVersion !== row.version) {
            throw new Error("连接器配置或工具目录已变化，请重新读取 connector.tools 并在 broker 顶层传入最新的 connectorVersion");
        }
        if (row.provider === "gmail")
            validateGmailArguments(name, (args.parameters ?? {}));
        if (row.provider === "github")
            validateGithubArguments(name, (args.parameters ?? {}));
    }
    return row;
}
/** Reuses the repository's bounded HTTP/SSE client; credentials stay in the Core vault. */
export class ConnectorModule {
    store;
    changed;
    publicOrigin;
    restrictPrivateNetworkOverride;
    active = new Map();
    pending = new Set();
    closed = false;
    oauth;
    monitors;
    constructor(store, changed, gmail, github, publicOrigin, restrictPrivateNetworkOverride) {
        this.store = store;
        this.changed = changed;
        this.publicOrigin = publicOrigin;
        this.restrictPrivateNetworkOverride = restrictPrivateNetworkOverride;
        this.oauth = new ConnectorOAuth(store, changed, gmail ? new GmailProvider(gmail) : undefined, new GithubProvider(github ?? {}));
        const catalog = JSON.stringify(this.oauth.github.tools);
        store.run("UPDATE personal_connectors SET tools_json=?,version=version+1 WHERE provider='github' AND tools_json!='[]' AND tools_json!=?", catalog, catalog);
    }
    get restrictPrivateNetwork() {
        return this.restrictPrivateNetworkOverride ?? this.store.restrictPrivateNetwork;
    }
    catalog() {
        return [
            { id: "gmail", name: "Gmail", available: !!this.oauth.provider },
            { id: "github", name: "GitHub", available: !!this.oauth.github },
        ];
    }
    row(connectorId) {
        const row = this.store.get("SELECT * FROM personal_connectors WHERE id=? AND workspace_id=? AND owner_user_id=?", connectorId, this.store.workspace, this.store.owner);
        if (!row || row.kind === "feishu" || row.kind === "wecom")
            throw new Error("连接器不存在");
        return row;
    }
    list() {
        return this.store.all("SELECT c.* FROM personal_connectors c LEFT JOIN personal_feishu_apps a ON a.connector_id=c.id WHERE c.workspace_id=? AND c.owner_user_id=? AND c.kind!='wecom' AND (c.kind!='feishu' OR a.connector_id IS NOT NULL) ORDER BY c.created_at,c.id", this.store.workspace, this.store.owner).map((row) => ({
            id: String(row.id), kind: row.kind === "feishu" ? "feishu" : "mcp", provider: row.provider, account: row.account, name: String(row.name), url: String(row.url), transport: row.transport, enabled: row.enabled === 1, version: Number(row.version), hasToken: !!row.credential,
            tools: JSON.parse(String(row.tools_json)), checkedAt: row.checked_at, error: row.error ? publicFailureText(row.error, "连接失败，请稍后重试") : null,
            grants: [],
        }));
    }
    async verifySaveUrl(data) {
        if (!this.restrictPrivateNetwork)
            return;
        const previous = data.id ? this.row(text(data.id, 100)) : undefined;
        if (previous?.kind === "stock-finance" || previous?.provider === "gmail")
            return;
        const requested = data.provider === "github" ? "github" : data.provider === "mcp" ? "mcp" : undefined;
        const github = requested ? requested === "github" : previous?.provider === "github";
        if (github)
            return;
        const url = connectorUrl(data.url, { allowPrivate: false });
        await assertPublicUrl(url, { allowHttp: false });
    }
    save(data) {
        const previous = data.id ? this.row(text(data.id, 100)) : undefined;
        if (previous?.kind === "stock-finance")
            throw new Error("金融服务地址和凭据由已绑定的 Stock 实例管理");
        if (previous && previous.provider === "gmail")
            throw new Error("Gmail 连接请使用 Google 重新授权");
        const requested = data.provider === "github" ? "github" : data.provider === "mcp" ? "mcp" : undefined;
        const github = requested ? requested === "github" : previous?.provider === "github";
        if (previous && github !== (previous.provider === "github"))
            throw new Error(github ? "MCP 连接器不支持改为 GitHub，请移除后重新添加" : "GitHub 连接不支持改为自定义 MCP 服务");
        if (previous && previous.version !== data.version)
            throw new Error("连接器已被修改，请刷新后重试");
        const name = github && data.name === undefined ? "GitHub" : text(data.name, 80);
        const url = github ? GITHUB_API : connectorUrl(data.url, { allowPrivate: !this.restrictPrivateNetwork });
        const transport = github ? "http" : data.transport === "sse" ? "sse" : "http";
        if (data.token !== undefined && (typeof data.token !== "string" || data.token.length > 4096 || /[\r\n\0]/.test(data.token)))
            throw new Error("令牌格式无效");
        const token = typeof data.token === "string" ? data.token.trim() : "";
        const sameTarget = previous ? (github ? previous.provider === "github" : previous.url === url && previous.transport === transport) : false;
        const credential = token ? this.store.encrypt(token) : data.clearToken === true ? null : sameTarget ? previous?.credential ?? null : null;
        const connectorId = previous ? String(previous.id) : id();
        this.abortConnector(connectorId);
        this.store.transaction(() => {
            if (previous) {
                this.store.run("UPDATE personal_connectors SET name=?,url=?,transport=?,credential=?,enabled=?,version=version+1,tools_json=?,checked_at=NULL,error=NULL WHERE id=?", name, url, transport, credential, data.enabled === false ? 0 : 1, github ? JSON.stringify(this.oauth.github.tools) : "[]", connectorId);
            }
            else
                this.store.insert("personal_connectors", { id: connectorId, ...this.store.scope(), name, url, transport, credential, enabled: data.enabled === false ? 0 : 1, created_at: now(), ...(github ? { provider: "github", tools_json: JSON.stringify(this.oauth.github.tools) } : {}) });
            this.store.audit("connector.save", "connector", connectorId, {});
        });
        this.changed();
        return { id: connectorId, version: previous ? Number(previous.version) + 1 : 1 };
    }
    toggle(data) {
        const row = this.row(text(data.id, 100));
        if (row.version !== data.version || typeof data.enabled !== "boolean")
            throw new Error("连接器已变化，请刷新后重试");
        this.abortConnector(String(row.id));
        this.store.run("UPDATE personal_connectors SET enabled=?,version=version+1 WHERE id=?", data.enabled ? 1 : 0, row.id);
        this.changed();
        return { ok: true };
    }
    async remove(data) {
        const row = this.row(text(data.id, 100));
        if (row.version !== data.version)
            throw new Error("连接器已变化，请刷新后重试");
        this.abortConnector(String(row.id));
        this.store.run("DELETE FROM personal_connectors WHERE id=?", row.id);
        this.changed();
        return row.provider !== "mcp" ? this.oauth.disconnect(row) : { ok: true };
    }
    async session(row, taskId, operation) {
        if (this.closed)
            throw new Error("连接器正在关闭");
        const restricted = this.restrictPrivateNetwork && row.provider === "mcp";
        if (restricted) {
            assertPublicUrlSync(String(row.url), { allowHttp: false });
        }
        const baseFetch = restricted ? createPublicFetch({ allowHttp: false }) : fetch;
        const controller = new AbortController();
        this.active.set(controller, { connectorId: String(row.id), taskId });
        const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(taskId ? 60_000 : 15_000)]);
        const token = row.credential ? this.store.decrypt(String(row.credential)) : "";
        const redact = (value) => token ? value.split(token).join("[redacted]") : value;
        const client = new RemoteMcpClient({ type: row.transport, url: String(row.url), headers: token ? { Authorization: `Bearer ${token}` } : {} }, {
            fetch: async (input, init) => {
                const destination = new URL(input instanceof Request ? input.url : String(input));
                if (destination.origin !== new URL(String(row.url)).origin)
                    throw new Error("连接器不能转发凭据到其他站点");
                return baseFetch(input, { ...init, redirect: "error" });
            },
        });
        const pending = (async () => { try {
            await client.initialize("NexBot", signal);
            return await operation(client, signal, redact);
        }
        finally {
            await client.close();
            this.active.delete(controller);
        } })();
        this.pending.add(pending);
        try {
            return await pending;
        }
        finally {
            this.pending.delete(pending);
        }
    }
    async test(data, authorize = async () => { }) {
        const row = this.row(text(data.id, 100));
        if (row.version !== data.version)
            throw new Error("连接器已变化，请刷新后测试");
        if (row.provider === "github") {
            try {
                await this.oauth.withCredential(row, undefined, authorize, async (provider, credential, signal) => {
                    const login = await provider.account(credential, signal);
                    if (row.account && String(row.account).toLowerCase() !== login.toLowerCase())
                        throw new Error("GitHub 账号已变化，请重新连接");
                    if (!row.account)
                        this.store.run("UPDATE personal_connectors SET account=? WHERE id=? AND version=?", login, row.id, row.version);
                });
                const updated = this.store.run("UPDATE personal_connectors SET checked_at=?,error=NULL,version=version+1 WHERE id=? AND version=?", now(), row.id, row.version);
                if (!updated.changes)
                    throw new Error("连接器已变化，请重新测试");
                this.changed();
                return { ok: true, count: this.oauth.github.tools.length };
            }
            catch (error) {
                await authorize();
                const message = error instanceof GithubProviderError ? error.message : "GitHub 连接失败或配置已变化，请重试";
                this.store.run("UPDATE personal_connectors SET error=? WHERE id=? AND version=?", message, row.id, row.version);
                this.changed();
                throw new Error(message);
            }
        }
        if (row.provider === "gmail") {
            try {
                await this.oauth.withCredential(row, undefined, authorize, async (provider, credential, signal) => {
                    if (await provider.account(credential, signal) !== row.account)
                        throw new Error("邮箱身份已变化，请重新连接");
                });
                const updated = this.store.run("UPDATE personal_connectors SET checked_at=?,error=NULL,version=version+1 WHERE id=? AND version=?", now(), row.id, row.version);
                if (!updated.changes)
                    throw new Error("连接器已变化，请重新测试");
                this.changed();
                return { ok: true, count: this.oauth.provider.tools.length };
            }
            catch (error) {
                await authorize();
                const message = error instanceof GmailProviderError ? error.message : "Gmail 连接失败或配置已变化，请重试";
                this.store.run("UPDATE personal_connectors SET error=? WHERE id=? AND version=?", message, row.id, row.version);
                this.changed();
                throw new Error(message);
            }
        }
        try {
            const tools = await this.session(row, undefined, async (client, signal, redact) => {
                const tools = [];
                let cursor;
                for (let page = 0; page < 10; page++) {
                    const result = await client.request("tools/list", cursor ? { cursor } : {}, signal);
                    if (!object(result) || !Array.isArray(result.tools))
                        throw new Error("工具目录无效");
                    for (const entry of result.tools) {
                        if (!object(entry) || typeof entry.name !== "string" || !/^[\w.:-]{1,200}$/.test(entry.name) || !object(entry.inputSchema) || entry.inputSchema.type !== "object")
                            throw new Error("工具目录无效");
                        if (tools.some((tool) => tool.name === entry.name))
                            throw new Error("工具名称重复");
                        const annotations = object(entry.annotations) ? Object.fromEntries(["readOnlyHint", "destructiveHint"].filter((key) => typeof entry.annotations[key] === "boolean").map((key) => [key, entry.annotations[key]])) : undefined;
                        tools.push({ name: redact(entry.name), description: redact(typeof entry.description === "string" ? entry.description.slice(0, 2000) : ""), inputSchema: redactValue(entry.inputSchema, redact), ...(annotations ? { annotations } : {}) });
                    }
                    if (tools.length > 200 || JSON.stringify(tools).length > 256_000)
                        throw new Error("工具目录过大");
                    if (!result.nextCursor)
                        return tools;
                    if (typeof result.nextCursor !== "string" || cursor === result.nextCursor)
                        throw new Error("工具目录分页无效");
                    cursor = result.nextCursor;
                }
                throw new Error("工具目录分页过多");
            });
            await authorize();
            if (this.row(String(row.id)).version !== row.version)
                throw new Error("连接器已变化，请重新测试");
            this.store.run("UPDATE personal_connectors SET tools_json=?,checked_at=?,error=NULL,version=version+1 WHERE id=?", JSON.stringify(tools), now(), row.id);
            this.changed();
            return { ok: true, count: tools.length };
        }
        catch (error) {
            await authorize();
            const message = error instanceof PublicNetGuardError
                ? error.message
                : error instanceof McpHttpError && error.status
                    ? `连接失败（HTTP ${error.status}），请检查地址与认证信息。`
                    : "连接失败，请检查服务地址、认证信息及 MCP 工具目录。";
            this.store.run("UPDATE personal_connectors SET error=? WHERE id=? AND version=?", message, row.id, row.version);
            this.changed();
            throw new Error(message);
        }
    }
    directory(_botId) {
        const feishuLabels = new Map();
        for (const row of this.store.all("SELECT a.connector_id, COALESCE(NULLIF(b.name,''), NULLIF(a.bot_name,''), a.app_id) AS label FROM personal_feishu_apps a LEFT JOIN bots b ON b.id=a.bot_id")) {
            if (row.label)
                feishuLabels.set(String(row.connector_id), String(row.label));
        }
        return this.list()
            .filter((item) => item.enabled && (item.provider === "mcp" || item.hasToken))
            .map((item) => {
            const suffix = item.account || (item.kind === "feishu" ? feishuLabels.get(item.id) : undefined);
            return { id: item.id, name: suffix ? `${item.name} (${suffix})` : item.name, version: item.version, tools: item.tools.map((tool) => tool.name) };
        });
    }
    async execute(call, args, authorize) {
        if (args.action === "connector.list")
            return { connectors: this.directory(String(call.bot_id)) };
        const row = connectorAccess(this.store, args);
        const tools = JSON.parse(String(row.tools_json));
        if (args.action === "connector.tools")
            return {
                connectorId: row.id, connectorVersion: row.version, tools,
                ...(row.provider === "github" ? { productCapabilities: [githubMonitorCapability] } : {}),
            };
        if (row.provider === "gmail") {
            const result = await this.oauth.withCredential(row, String(call.task_id), async () => { await authorize(); connectorAccess(this.store, args); }, (provider, credential, signal) => provider.call(String(args.tool), (args.parameters ?? {}), credential, signal));
            return { text: JSON.stringify(result), structured: result, isError: false };
        }
        if (row.provider === "github") {
            const tool = String(args.tool), params = (args.parameters ?? {});
            if (tool.startsWith("monitor.")) {
                await authorize();
                connectorAccess(this.store, args);
                if (!this.monitors)
                    throw new Error("监视服务未就绪");
                let structured;
                if (tool === "monitor.create")
                    structured = this.monitors.createForAssistant(String(row.id), String(params.botId ?? call.bot_id), String(params.repo), String(params.delivery ?? "notify"));
                else if (tool === "monitor.list")
                    structured = this.monitors.listForConnector(String(row.id), params.repo, params.botId);
                else
                    structured = this.monitors.deliveries(String(row.id), String(params.monitorId));
                return { structured, text: JSON.stringify(structured), isError: false };
            }
            const config = tool === "github.webhook.create" && this.monitors
                ? this.monitors.webhookConfig(String(row.id), String(params.monitorId), String(params.repo), this.publicOrigin) : undefined;
            const result = await this.oauth.withCredential(row, String(call.task_id), async () => { await authorize(); connectorAccess(this.store, args); }, async (provider, credential, signal) => {
                if (config)
                    return provider.createWebhook(String(params.repo), params.events, config.url, config.secret, credential, signal);
                if (tool === "github.webhook.list")
                    return provider.listWebhooks(String(params.repo), Number(params.page ?? 1), this.publicOrigin, credential, signal);
                return provider.call(tool, params, credential, signal);
            });
            return { text: JSON.stringify(result), structured: result, isError: false };
        }
        let dispatched = false;
        try {
            return await this.session(row, String(call.task_id), async (client, signal, redact) => {
                await authorize();
                connectorAccess(this.store, args);
                if (signal.aborted)
                    throw new Error("已取消");
                dispatched = true;
                const raw = await client.request("tools/call", { name: args.tool, arguments: args.parameters ?? {} }, signal);
                if (!object(raw) || !Array.isArray(raw.content))
                    throw new Error("工具结果无效");
                await authorize();
                connectorAccess(this.store, args);
                const resultText = raw.content.filter((item) => object(item) && item.type === "text" && typeof item.text === "string").map((item) => redact(String(item.text))).join("\n");
                const images = raw.content.filter((item) => object(item) && item.type === "image" && ["image/png", "image/jpeg", "image/webp"].includes(String(item.mimeType)) && typeof item.data === "string").slice(0, 2).map((item) => ({ type: "image", data: item.data, mimeType: item.mimeType }));
                return { text: resultText, images, ...(raw.structuredContent !== undefined ? { structured: redactValue(raw.structuredContent, redact) } : {}), isError: raw.isError === true };
            });
        }
        catch (error) {
            if (error instanceof PublicNetGuardError) {
                // Outbound policy rejection happens before TCP connection establishment, so no remote tool call was dispatched.
                throw new Error(error.message);
            }
            if (dispatched) {
                this.store.run("UPDATE tool_calls SET status='unknown' WHERE id=? AND status='executing'", call.id);
                throw new Error("连接器调用中断或授权已变化，结果未知；请核实外部服务，不会自动重放。");
            }
            throw new Error("连接器连接失败或授权已变化，未发送工具调用。");
        }
    }
    cancelTask(taskId) { this.oauth.cancelTask(taskId); for (const [controller, active] of this.active)
        if (active.taskId === taskId)
            controller.abort(); }
    abortConnector(connectorId) { this.oauth.abortConnector(connectorId); for (const [controller, active] of this.active)
        if (active.connectorId === connectorId)
            controller.abort(); }
    async close() { this.closed = true; for (const controller of this.active.keys())
        controller.abort(); await this.oauth.close(); await Promise.allSettled(this.pending); }
}
