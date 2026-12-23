import { publicDelegation, publicMessage, publicTask, publicToolFailure } from "./model-errors.ts";
import { httpErrorText, isSwitchSignal, publicFailureText } from "../../shared/public-errors.ts";
import { WecomModule } from "./wecom/module.ts";
import { AssistantLifecycle } from "./assistant-lifecycle.ts";
import { Readable } from "node:stream";
import { createHash } from "node:crypto";
import { HTML_PREVIEW_CSP, htmlPreviewShell } from '../../shared/html-preview-shell.mjs';
import { THEME_BOOT_SCRIPT } from "../../shared/theme-boot.ts";
const THEME_BOOT_CSP_HASH = `'sha256-${createHash("sha256").update(THEME_BOOT_SCRIPT, "utf8").digest("base64")}'`;
import { createServer } from "node:http";
import { networkInterfaces } from "node:os";
import os from "node:os";
import { createReadStream } from "node:fs";
import { readFile, stat } from "node:fs/promises";
import path from "node:path";
import { acceptedCodings, AssetEncodings, encodeJson, isCompressibleAsset } from "./http-compression.ts";
import { CoreStore, NicknameRateLimitError, connectionEndpoint, text, optionalText, id } from "./store.ts";
import { changeFileAnnotation, filePreview, previewAttachment, sharedFileBytes, sharedFileMedia } from "./file-preview.ts";
import { fileKind, fileMime } from "../../shared/cli-files.ts";
import { catalogSettings, fetchModelCatalog } from "../../shared/model-catalog.mjs";
import { TASK_CANCEL_AUTH_LOST_SUMMARY, TASK_CANCEL_USER_SUMMARY, TaskRuntime } from "./runtime.ts";
import { DeviceGateway, normalizeMachineId } from "./devices.ts";
import { CliAgentHub, CliOpError } from "./cli-agents/hub.ts";
import { CliAgentWorkbench } from "./cli-agents/workbench.ts";
import { CliAgentTeamScheduler } from "./cli-agents/team.ts";
import { CliSecretService } from "./cli-agents/secrets.ts";
import { CliTodoService } from "./cli-agents/todos.ts";
import { CliMemoryKbService } from "./cli-agents/memory-kb.ts";
import { normalizeProjectKey } from "./unified-memory.ts";
import { cliErrorResult, CliAgentRoutes, readCliAttachment } from "./cli-agents/routes.ts";
import { SITE_PREFIX, fileSessionKey } from "./cli-agents/files.ts";
import { resolveOwnerNexIdentity, TokenDanceClient, tokendanceConfigFromEnv, } from "./cli-agents/tokendance-client.ts";
import { compressImagePreview } from "./image-preview.ts";
import { skillList } from "./skills.ts";
import { CLI_OSS_MEDIA_TYPE } from "../../shared/cli-oss.ts";
import { isCollectorErrorCode } from "../../shared/cli-stats.ts";
import { CliImages } from "./cli-agents/images.ts";
import { cliImageId, isVideoMime, videoExtensionForMime } from "../../shared/cli-images.ts";
import { customAvatarId } from "../../shared/personal-appearance.ts";
import { CliAgentSupervisor } from "./cli-agents/supervisor.ts";
import { assistantModelCaller, createTriage } from "./cli-agents/triage.ts";
import { cliToolExecutor } from "./cli-agents/tools.ts";
import { CliDispatchDefaultsStore } from "./cli-agents/dispatch-defaults.ts";
import { BotLinks } from "./cli-agents/bot-links.ts";
import { CliAttention, CliInputGuard } from "./cli-agents/attention.ts";
import { AutoApproval } from "./auto-approval.ts";
import { CliNextStepService } from "./cli-agents/next-step.ts";
import { CliAgentStream } from "./cli-agents/stream.ts";
import { ComputerPreviewHub } from "./computer-preview.ts";
import { DictationStream } from "./dictation/stream.ts";
import { assertPublicUrl, canonicalIp, createPublicFetch, parseAllowedPrivateHosts, rateLimitIpKey } from "./net-guard.ts";
import { configuredDictationProvider } from "./dictation/configuration.ts";
import { installUpgrade } from "./upgrade.ts";
import { DeviceNode } from "./node.ts";
import { MessageActions } from "./message-actions.ts";
import { AgentModule, isScreenImage } from "./agents.ts";
import { TodoModule, TodoConflict } from "./todos.ts";
import { MemoryHealth } from "./memory-health.ts";
import { KnowledgeReminders } from "./knowledge-reminders.ts";
import { MemoryBookshelf } from "./memory-bookshelf.ts";
import { NexAgentMemory, projectOf } from "./nexagent-memory.ts";
import { bankFailing, bridgeFromEnvironment, projectKnowledge } from "./hindsight-bridge.ts";
import { JobModule } from "./jobs.ts";
import { DeviceLeases } from "./device-leases.ts";
import { RoutineModule } from "./routines.ts";
import { ClientIdentity, MAX_ACTIVE_CLIENT_SESSIONS } from "./clients.ts";
import { CoreIdentity } from "./identity.ts";
import { IdentityError } from "./identity-provider.ts";
import { ClientSync } from "./sync.ts";
import { directory } from "./policy.ts";
import { taskPlans } from "./task-plans.ts";
import { ConnectorModule } from "./connectors.ts";
import { FeishuModule, feishuScanPrefix, feishuScanToken } from "./feishu/module.ts";
import { sdkRegisterApp, wsTransportFactory } from "./feishu/transport.ts";
import { GOOGLE_CALLBACK } from "./gmail-provider.ts";
import { GITHUB_CALLBACK } from "./github-provider.ts";
import { GithubMonitorModule } from "./github-monitor.ts";
export { OssAttachmentObjects } from './attachment-objects.ts';
import { ChatFiles, chatImageMime, videoAttachmentLimit } from "./chat-files.ts";
import { ArchiveUploads } from "./archive-uploads.ts";
import { CLI_ATTACH_MAX_BYTES, parseCliKey } from "../../shared/cli-agents.ts";
import { requestBody as body } from "./http-body.ts";
import { modelLimitScope } from "./model-limits.ts";
import { ClientDownloadsSource } from "./client-downloads.ts";
import { documentShares, opensDocument, setDocumentShare, shareLabel } from "./memory-shares.ts";
import { approvalRuleLabel, approvalRuleScope, approvalRules, formatSecretRefsForDisplay, isApprovalRememberDisabled, revokeApprovalRule } from "./approval-rules.ts";
import { notificationText } from "./notification-preview.ts";
import { Vault, VaultError } from "./vault.ts";
import { ClientUpdateSource } from "./client-updates.ts";
import { LINUX_INSTALL_PATH, linuxInstallCommand, linuxInstallScript } from "./linux-install.ts";
import { ExternalBotModule } from "./external-bots.ts";
import { ExternalBotEcosystem } from "./external-bot-ecosystem.ts";
import { isExternalBotPlatform } from "../../shared/external-bots.ts";
import { GroupChats } from "./groups.ts";
import { StockHistory } from "./stock-history.ts";
import { StockFinance, stockConnectionFromEnv } from "./stock-finance.ts";
import { botActivityItems } from "./live-activity.ts";
import { WorkspacePush } from "./push.ts";
export async function createPersonalApp(options) {
    if (options.publicOrigin) {
        const publicUrl = new URL(options.publicOrigin);
        if (publicUrl.protocol !== "https:" || publicUrl.username || publicUrl.password || publicUrl.pathname !== "/" || publicUrl.search || publicUrl.hash)
            throw new Error("公共 Core 地址须为 HTTPS 根地址");
    }
    const hostedMultiTenant = options.accountWorkspaces === true || options.isAdmin === false;
    const isFixture = options.identity === false || Boolean(options.identity && typeof options.identity === "object" && options.identity.fixtureOrigin);
    const baseAllowPrivateWebFetch = !hostedMultiTenant || isFixture;
    const baseRestrictPrivateNetwork = options.isAdmin === false && !isFixture;
    const allowedPrivateModelHosts = parseAllowedPrivateHosts(options.allowedPrivateModelHosts ?? process.env.NEX_ALLOWED_PRIVATE_MODEL_HOSTS);
    const modelNetOptions = allowedPrivateModelHosts.length ? { allowHttp: false, allowPrivateHosts: allowedPrivateModelHosts } : { allowHttp: false };
    const store = new CoreStore(options.dir, options.key, options.token, options.modelCatalog);
    store.db.exec("CREATE TABLE IF NOT EXISTS account_flags(key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at INTEGER NOT NULL) STRICT;");
    const savedIsInternalRow = store.get("SELECT value FROM account_flags WHERE key='is_internal'");
    let persistedIsInternal = savedIsInternalRow ? savedIsInternalRow.value === "1" : undefined;
    const initialIsInternal = persistedIsInternal === true;
    store.attachmentObjects = options.attachmentObjects;
    store.isAdmin = options.isAdmin !== false;
    store.isInternal = initialIsInternal;
    store.restrictPrivateNetwork = !initialIsInternal && baseRestrictPrivateNetwork;
    store.allowedPrivateModelHosts = allowedPrivateModelHosts;
    const clients = new ClientIdentity(store, options.publicCoreId), sync = new ClientSync(store);
    const rawStock = options.stock ?? stockConnectionFromEnv();
    const stockConfig = rawStock && options.isAdmin === false ? { ...rawStock, managedAppId: undefined } : rawStock;
    const sharedFeishuAppId = options.sharedFeishuAppId ?? rawStock?.managedAppId ?? (process.env.NEX_CORE_STOCK_FEISHU_APP_ID?.trim() || undefined);
    const finance = new StockFinance(store, clients, stockConfig);
    const downloads = new ClientDownloadsSource(options.clientDownloads), updates = new ClientUpdateSource(options.releaseMirror);
    const identity = options.identity === false ? undefined : new CoreIdentity(store, clients, options.identity?.fixtureOrigin, { userServiceSecret: options.userServiceSecret });
    const localSession = (token) => token.startsWith("stock_") ? finance.locallyAllowed(token)
        : identity ? identity.locallyAllowed(token) : clients.authenticate(token);
    const authenticate = async (token) => {
        if (token.startsWith("stock_"))
            return finance.authenticate(token);
        const session = identity ? await identity.authenticate(token, finance.hasBinding()) : clients.authenticate(token);
        return session;
    };
    const streams = new Map();
    const incrementalStreams = new Map();
    let lastLegacyStreamRefresh = 0;
    const verifyingStreams = new Set();
    let closing = false;
    let wecom;
    let feishu;
    let feishuAccounts;
    let secretEventHook;
    let scheduleVaultWakeups;
    const endEventStream = (response, revoked) => {
        streams.delete(response);
        incrementalStreams.delete(response);
        response.end(revoked ? "event: revoked\ndata: {}\n\n" : undefined);
    };
    const broadcast = (legacyOnly = false) => {
        if (closing)
            return;
        sync.prune();
        const snapshot = sync.snapshot();
        for (const [response, token] of streams) {
            if (legacyOnly && incrementalStreams.has(response))
                continue;
            if (finance.hasBinding() && identity) {
                if (!verifyingStreams.has(response)) {
                    verifyingStreams.add(response);
                    void authenticate(token).then(verified => {
                        if (closing || !streams.has(response) || response.destroyed)
                            return;
                        if (!verified) {
                            endEventStream(response, true);
                            return;
                        }
                        const latest = sync.snapshot();
                        response.write(`id: ${latest.cursor}\nevent: change\ndata: ${JSON.stringify(latest)}\n\n`);
                    }, () => {
                        if (streams.has(response))
                            endEventStream(response, false);
                    }).finally(() => verifyingStreams.delete(response));
                }
                continue;
            }
            if (!localSession(token))
                endEventStream(response, true);
            else
                response.write(`id: ${snapshot.cursor}\nevent: change\ndata: ${JSON.stringify(snapshot)}\n\n`);
        }
        feishu?.scanApprovals();
        wecom?.scan();
    };
    let push;
    const changed = () => { sync.revision++; broadcast(); scheduleVaultWakeups?.(); push?.activityChanged(); };
    const vault = new Vault(store, changed);
    push = options.apns ? new WorkspacePush(store, options.apns, vault, async (sessionId) => identity ? identity.authorizeClient(sessionId) : !!clients.authenticateTokenSession(sessionId)) : undefined;
    const runtime = new TaskRuntime(store, changed);
    const applyAccountFlags = (isInternal, persist = false) => {
        if (persist && persistedIsInternal !== isInternal) {
            store.run("INSERT INTO account_flags(key,value,updated_at) VALUES('is_internal',?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at", isInternal ? "1" : "0", Date.now());
            persistedIsInternal = isInternal;
        }
        store.isInternal = isInternal;
        store.restrictPrivateNetwork = !isInternal && baseRestrictPrivateNetwork;
        runtime.allowPrivateWebFetch = baseAllowPrivateWebFetch || isInternal;
    };
    applyAccountFlags(initialIsInternal, false);
    runtime.vault = vault;
    runtime.piExtensionPaths = options.piExtensions;
    runtime.onStreamDelta = ({ botId, conversationId, ...delta }) => {
        if (closing)
            return;
        if (store.get("SELECT 1 FROM group_task_origins WHERE task_id=? AND execution=1", delta.taskId))
            return;
        const isTopic = !!store.get("SELECT 1 FROM agent_topics WHERE conversation_id=?", conversationId);
        const payload = `event: delta\ndata: ${JSON.stringify(delta)}\n\n`;
        for (const [response, scope] of incrementalStreams) {
            if (scope.botId !== botId || (scope.conversationId ? scope.conversationId !== conversationId : isTopic))
                continue;
            const token = streams.get(response);
            if (!token || response.destroyed)
                continue;
            if (!(identity ? identity.locallyAllowed(token) : clients.authenticate(token))) {
                endEventStream(response, true);
                continue;
            }
            // A stalled client reconnects and catches up from the active reply in its next window.
            if (response.writableLength > 256_000) {
                endEventStream(response, false);
                continue;
            }
            response.write(payload);
        }
        if (streams.size > incrementalStreams.size && Date.now() - lastLegacyStreamRefresh >= 1000) {
            lastLegacyStreamRefresh = Date.now();
            broadcast(true);
        }
    };
    runtime.memory.retrieval.config.defaults = options.retrieval ?? {};
    const connectors = new ConnectorModule(store, changed, options.gmail, options.github, options.publicOrigin);
    runtime.connectorExecutor = (call, args, authorize) => finance.handles(args) ? finance.execute(call, args, authorize, runtime.isTopicTask(String(call.task_id))?.audience === "public" || wecom?.isGroupTask(String(call.task_id)) ? "public" : "private") : feishu?.handles(args) ? feishu.execute(call, args, authorize) : connectors.execute(call, args, authorize);
    runtime.connectorDirectory = (botId) => connectors.directory(botId);
    runtime.isStockAssistant = (botId) => finance.connectedAssistantId() === botId;
    if (identity) {
        identity.onAccountFlags = ({ isInternal }) => applyAccountFlags(isInternal, true);
        runtime.authorizeTask = (task) => finance.hasSession(String(task.authorized_session_id)) ? finance.authorizeTask(String(task.authorized_session_id)) : identity.authorizeTask(task, finance.hasBinding());
        identity.onSessionLost = (sessionId, temporary) => {
            connectors.oauth.cancelSession(sessionId);
            cliStream.closeSession(sessionId, temporary);
            computerPreview.closeSession(sessionId, temporary);
            if (!temporary) {
                gateway.closePhoneSession(sessionId);
                dictation.closeSession(sessionId);
                cliRoutes.files.closeSession(sessionId);
                push?.refreshDevices();
            }
            for (const task of store.all("SELECT id FROM tasks WHERE authorized_session_id=? AND ended_at IS NULL", sessionId))
                runtime.cancel(String(task.id), TASK_CANCEL_AUTH_LOST_SUMMARY, "auth_lost");
            if (!store.get("SELECT id FROM user_sessions WHERE protocol='native-v1' AND revoked_at IS NULL AND expires_at>?", Date.now())) {
                for (const worker of runtime.workers.values())
                    if (!wecom?.channelAuthorize({ id: worker.taskId }) && store.get("SELECT authorized_session_id FROM tasks WHERE id=?", worker.taskId)?.authorized_session_id === store.session)
                        runtime.cancel(worker.taskId, TASK_CANCEL_AUTH_LOST_SUMMARY, "auth_lost");
            }
            changed();
        };
    }
    if (identity) {
        runtime.memory.personal.authorize = () => identity.authorizeTask({ authorized_session_id: store.session }, finance.hasBinding());
    }
    const agents = new AgentModule(store, runtime);
    const messageActions = new MessageActions(store, agents);
    const groups = new GroupChats(store, runtime, changed, options.groupJudge, runtimeId => runtime.projection.clear(runtimeId));
    runtime.groupPrompt = taskId => groups.prompt(taskId);
    runtime.groupScope = (taskId, action, args) => groups.checkToolScope(taskId, action, args);
    const privateResult = runtime.onResult;
    runtime.onResult = (task, role, content, source) => {
        if (!groups.isExecution(String(task.id)))
            privateResult?.(task, role, content, source);
    };
    const previousSettlement = runtime.onSettled;
    runtime.onSettled = taskId => { if (!groups.settle(taskId))
        previousSettlement?.(taskId); };
    runtime.groupExecutor = (call, args) => {
        const auth = store.get("SELECT authorized_session_id FROM tasks WHERE id=?", call.task_id);
        if (finance.hasSession(String(auth?.authorized_session_id)) || runtime.isExternalTask(String(call.task_id)))
            throw new IdentityError(403, "原生群操作需要 NexBot 工作区身份");
        return groups.tool(call, args);
    };
    const monitors = new GithubMonitorModule(store, changed, connectors.oauth, agents);
    connectors.monitors = monitors;
    const lifecycle = new AssistantLifecycle(store, runtime, ids => { feishu?.detachDeleted(ids); wecom?.detachDeleted(ids); });
    const stockHistory = new StockHistory(store, agents, runtime, finance);
    finance.onHistorySession = (sessionId) => stockHistory.schedule(sessionId);
    runtime.prepareConversation = (conversationId) => stockHistory.prepare(conversationId);
    stockHistory.start();
    runtime.memory.retrieval.resolveEntry = (botId, entryId, audience) => {
        const [entry] = agents.search(botId, `entry:${entryId}`, undefined, audience);
        return entry && typeof entry.content === "string" ? { id: entryId, content: entry.content } : undefined;
    };
    const files = new ChatFiles(store);
    const archiveUploads = new ArchiveUploads(files);
    const routines = new RoutineModule(store, agents);
    const leases = new DeviceLeases(store);
    const jobs = new JobModule(store, agents, leases);
    const todos = new TodoModule(store, agents, jobs);
    // Memory health: a condition that needs the owner becomes a todo in their inbox, raised again only after it cleared.
    const health = new MemoryHealth(store, (alert) => todos.notice(alert.title, alert.detail));
    runtime.memory.personal.health = health;
    const bookshelf = new MemoryBookshelf(runtime.memory);
    const reminders = new KnowledgeReminders(store, bookshelf, agents);
    if (push)
        push.allowReminder = (botId, source) => reminders.canNotify(botId, source);
    runtime.memory.personal.composeLibrary = (settings, signal) => bookshelf.composer.process(settings, signal);
    // Unified coding-agent & project memory recall: query ONLY the requested project's unified memories first,
    // falling back to legacy Hindsight read-only bridge only while a bridge is configured and no project hits exist.
    const bridge = options.isAdmin === false ? undefined : bridgeFromEnvironment();
    runtime.projectMemory = async (project, query) => {
        const localProjectKey = normalizeProjectKey(project, { fromPath: true });
        if (localProjectKey) {
            const native = await runtime.memory.unified.recall(query, {
                projectKey: localProjectKey,
                projectOnly: true,
                includeKb: false,
                limit: 8,
            });
            if (native.hits.length) {
                return native.hits.map((h) => {
                    const raw = h.title ? `${h.title}：${h.content}` : h.content;
                    return {
                        text: raw.length > 500 ? `${raw.slice(0, 499)}…` : raw,
                        type: h.kind,
                        when: h.updatedAt ? new Date(h.updatedAt).toISOString().slice(0, 10) : undefined,
                    };
                });
            }
        }
        if (bridge)
            return await projectKnowledge(bridge, project, query);
        return [];
    };
    if (bridge) {
        // The banks of the projects the user worked on in NexAgent this week are watched too: a bank that stopped taking
        // memories becomes a todo, as Core's own conditions do (memory-health.ts).
        health.external = async () => {
            const projects = [...new Set(store.all("SELECT cwd FROM cli_agent_sessions WHERE last_activity_at>=?", Date.now() - 7 * 86_400_000).map((row) => projectOf(row.cwd)))].slice(0, 8);
            const alerts = [];
            for (const project of projects) {
                const health = await bankFailing(bridge, project).catch(() => undefined);
                if (health?.failing)
                    alerts.push({ key: `hindsight:${project}`, title: `编码代理的记忆写不进去：${project}`, detail: `Hindsight 里「${project}」最近一天的写入大多失败${health.error ? `：${health.error}` : ''}。请检查 Mac 上 Hindsight 的模型密钥与服务。` });
            }
            return alerts;
        };
    }
    runtime.jobExecutor = (call, args) => jobs.tool(call, args);
    runtime.todoExecutor = (call, args) => todos.tool(call, args);
    runtime.routineExecutor = (call, args) => routines.tool(call, args);
    runtime.agentExecutor = (call, args) => args.action === "agent.feishuDelivery" ? feishu.manageDelivery(call, args) : agents.tool(call, args);
    // A change of who may see a topic is told in the conversation where the user asked for it.
    runtime.memory.personal.tree.notify = (botId, taskId, text, key) => agents.publish(botId, "system", "activity", text, key, taskId);
    wecom = new WecomModule(store, changed, agents, runtime, files, vault, options.wecom);
    feishu = new FeishuModule(store, changed, agents, runtime, {
        ...(options.feishu ?? { registerApp: sdkRegisterApp, transport: wsTransportFactory }),
        isAdmin: options.isAdmin,
        sharedAppId: sharedFeishuAppId,
        otherChannelGroup: taskId => wecom.isGroupTask(taskId),
        profileAssets: options.uiDir ? { uiDir: options.uiDir, publicOrigin: options.publicOrigin } : options.feishu?.profileAssets,
        ownershipAllowed: options.feishu?.ownershipAllowed ?? ((appId) => finance.mayUseChannel(appId)),
    }, files);
    feishu.vault = vault;
    runtime.externalChannel = taskId => wecom.isExternalTask(taskId) ? "wecom" : feishu.isExternalTask(taskId) ? "feishu" : undefined;
    agents.onProfileChanged = botId => feishu.queueProfile(botId);
    runtime.onTaskProgress = ({ taskId, text }) => { if (!closing)
        feishu.onTaskProgress(taskId, text); };
    finance.startReports(report => feishu.ingestReport(report));
    if (identity) {
        identity.boundChannelAuthorization = task => wecom.authorization(task);
        identity.channelAuthorize = task => feishu.channelAuthorize(task);
    }
    else
        runtime.localTaskAllowed = task => wecom.authorization(task) !== false;
    agents.onPublished = (botId, publication) => {
        if (closing)
            return;
        push?.published(publication.messageId);
        feishu.onPublished(botId, publication);
        wecom.scan();
        const unread = agents.contacts().reduce((count, bot) => count + Number(bot.unread_count), 0);
        process.send?.({ type: "inbox", unread, botId, name: store.get("SELECT name FROM bots WHERE id=?", botId)?.name });
    };
    let origin = "";
    let requestRouter;
    const server = createServer((request, response) => {
        void (async () => { if (!await requestRouter?.(request, response))
            await route(request, response); })().catch((error) => {
            if (response.headersSent) {
                response.end();
                return;
            }
            if (error instanceof NicknameRateLimitError) {
                json(response, error.status, { error: error.message, code: error.code, quota: error.quota });
                return;
            }
            json(response, error instanceof IdentityError || error instanceof TodoConflict ? error.status : 400, { error: error instanceof Error ? error.message : "请求失败", ...(error instanceof IdentityError && error.status === 503 ? { code: "identity_unavailable" } : {}) });
        });
    });
    const gateway = new DeviceGateway(store, () => { if (closing)
        return; runtime.completeDelegations(); runtime.startRecovered(); changed(); });
    const revokeClient = async (sessionId) => {
        if (identity)
            return identity.revoke(sessionId); // onSessionLost also unbinds the phone.
        clients.revoke(sessionId);
        gateway.closePhoneSession(sessionId);
    };
    gateway.leases = leases;
    gateway.vault = vault;
    gateway.updates = updates;
    gateway.externalChannel = runtime.externalChannel;
    // Agent mode: terminal coding-agent sessions on the user's devices (cli-agents/).
    const { pingMs, pongTimeoutMs, reauthMs, listBatchMs, attentionDebounceMs, inputGuard, ...hubTuning } = options.cliAgents ?? {};
    const cliHub = new CliAgentHub(store, gateway, () => changed(), hubTuning);
    cliHub.notificationText = (value, question, options) => notificationText(vault, value, question, options);
    gateway.cli = cliHub;
    const cliInputGuard = new CliInputGuard(inputGuard);
    cliHub.onSendObserver = (actor, key) => cliInputGuard.observeSend(actor, key);
    const externalBots = new ExternalBotModule(store, agents, gateway, changed, groups);
    const externalEcosystem = new ExternalBotEcosystem(store, externalBots, agents, gateway, groups, files, runtime.memory, todos, cliHub, changed);
    externalBots.workloadOnDevice = deviceId => cliHub.deviceWorkloads().get(deviceId);
    agents.sendExternal = (botId, content, clientId) => externalBots.sendOwnerDirectMessage(botId, content, clientId);
    runtime.delegateExternal = (req) => externalBots.delegateFromAssistant(req);
    lifecycle.onExternalDeleted = (botId, deviceId) => {
        externalBots.notifySignal(botId);
        if (deviceId)
            externalBots.forgetDevice(deviceId);
    };
    gateway.wakeInfo = deviceId => externalBots.deviceWakeInfo(deviceId);
    gateway.onWakeDevice = (deviceId, waitOnlineMs) => externalBots.wakeDevice(deviceId, { waitOnlineMs });
    cliHub.wakeableDevicesProvider = () => externalBots.wakeableDevices();
    cliHub.onWakeDevice = gateway.onWakeDevice;
    groups.isExternalBot = botId => store.isExternalBot(botId);
    groups.onExternalDelivery = (botId, groupId, preview) => externalBots.notifyGroupActivity(botId, groupId, preview);
    const cliSupervisor = new CliAgentSupervisor(cliHub, store);
    cliSupervisor.triage = createTriage(assistantModelCaller(store, (botId) => runtime.tidyModel(botId)));
    // The work Agents hand to Agent sessions (bot-links.ts).
    let notifyAttention;
    const botLinks = new BotLinks(store, cliHub, {
        inputGuard: cliInputGuard,
        systemInput: (botId, conversationId, content, sourceKey, sessionId, display) => agents.systemInput(botId, conversationId, content, sourceKey, sessionId, display),
        mainConversation: (botId) => agents.mainConversation(botId),
        publish: (botId, content, sourceKey) => { agents.publish(botId, "system", "activity", content, sourceKey); },
        changed: (scope) => { notifyAttention?.(); if (scope !== "dispatch")
            changed(); },
    });
    const cliAttention = new CliAttention(store, cliHub, botLinks, () => changed(), { debounceMs: attentionDebounceMs });
    notifyAttention = () => cliAttention.notify();
    cliSupervisor.onActionChange = notifyAttention;
    gateway.onDeviceRevoked = (deviceId) => {
        externalBots.forgetDevice(deviceId);
        store.run("UPDATE external_bots SET linked_device_id=NULL WHERE linked_device_id=?", deviceId);
        botLinks.retireDevice(deviceId);
    };
    agents.onArchive = (botId) => { botLinks.retire(botId); cliAttention.notify(); };
    const cliDispatchDefaults = new CliDispatchDefaultsStore(store);
    const cliImages = new CliImages(store, options.key);
    const cliWorkbench = new CliAgentWorkbench(cliHub, store, cliImages);
    const cliTeams = new CliAgentTeamScheduler(cliHub, store, cliWorkbench);
    const cliSecrets = new CliSecretService(cliHub, store, vault, cliWorkbench);
    push?.observe(cliHub, cliAttention);
    push?.observeBots(() => botActivityItems(store, vault));
    const cliTodos = new CliTodoService(cliHub, store, todos, { linuxCommand: () => linuxCommand() });
    // What the user decides in NexAgent coding sessions becomes part of their memory (docs/plans/memory-v2.md section 8).
    const nexagentMemory = new NexAgentMemory(store, runtime.memory, undefined, cliHub);
    runtime.memory.personal.external = async (signal) => await nexagentMemory.tick(signal);
    const cliMemoryKb = new CliMemoryKbService(store, runtime.memory, cliHub);
    const cliNextStep = new CliNextStepService(cliHub, store);
    const autoApproval = new AutoApproval(store, cliHub, runtime, vault, callId => push?.approval(callId));
    cliHub.setAutoContextProvider((cwd, prompt, signal) => nexagentMemory.autoContext(cwd, prompt, prompt.trim() ? "recall" : "index", signal));
    const inFlightWakeups = new Set();
    let wakeupScheduled = false;
    const wakeupPage = 50;
    const drainVaultWakeups = async () => {
        if (closing)
            return;
        const rows = vault.pendingWakeups(wakeupPage);
        let postponed = false;
        for (const row of rows) {
            if (closing)
                break;
            const requestId = String(row.request_id);
            if (inFlightWakeups.has(requestId))
                continue;
            const kind = String(row.target_kind);
            const targetId = String(row.target_id);
            const content = String(row.content);
            const sourceKey = String(row.source_key);
            const attempts = Number(row.attempts ?? 0);
            if (kind === "bot") {
                const activeBot = store.get("SELECT id FROM bots WHERE id=? AND workspace_id=? AND owner_user_id=? AND status='active'", targetId, store.workspace, store.owner);
                if (!activeBot) {
                    vault.markWakeupDead(requestId);
                    continue;
                }
                const rawConv = row.conversation_id ? String(row.conversation_id) : null;
                const targetConv = rawConv && (store.get("SELECT id FROM agent_jobs WHERE conversation_id=? AND bot_id=? AND stopped_at IS NULL", rawConv, targetId) ||
                    store.get("SELECT id FROM conversations WHERE id=? AND bot_id=? AND status='open'", rawConv, targetId))
                    ? rawConv
                    : String(store.get("SELECT a.conversation_id FROM assistant_conversations a JOIN conversations c ON c.id=a.conversation_id WHERE a.bot_id=? AND c.status='open'", targetId)?.conversation_id ?? "");
                if (!targetConv) {
                    vault.markWakeupDead(requestId);
                    continue;
                }
                if (store.get("SELECT id FROM agent_messages WHERE source_key=?", sourceKey) ||
                    store.get("SELECT id FROM conversation_inputs WHERE conversation_id=? AND client_message_id=?", targetConv, sourceKey)) {
                    vault.markWakeupDelivered(requestId);
                    continue;
                }
                // Deliver only when the target conversation is idle (no unfinished task / live worker). A busy one is
                // postponed with backoff so it moves behind other due rows instead of starving other sessions.
                const busyTask = store.get("SELECT id FROM tasks WHERE conversation_id=? AND ended_at IS NULL", targetConv);
                if (busyTask) {
                    vault.rescheduleWakeup(requestId, attempts);
                    postponed = true;
                    continue;
                }
                try {
                    const delivered = agents.systemInput(targetId, targetConv, content, sourceKey, String(row.session_id), null);
                    if (delivered)
                        vault.markWakeupDelivered(requestId);
                    else
                        vault.markWakeupDead(requestId);
                }
                catch {
                    vault.rescheduleWakeup(requestId, attempts);
                }
                continue;
            }
            if (kind === "cli") {
                if (cliSecrets.hasFillWaiter(requestId))
                    continue;
                inFlightWakeups.add(requestId);
                void cliSecrets
                    .deliverWakeup(requestId, targetId, content, sourceKey)
                    .then((delivered) => {
                    if (delivered)
                        vault.markWakeupDelivered(requestId);
                })
                    .catch(() => {
                    vault.rescheduleWakeup(requestId, attempts);
                })
                    .finally(() => {
                    inFlightWakeups.delete(requestId);
                });
            }
        }
        // A full page may hide due rows behind the postponed ones: take the next page right away.
        if (postponed && rows.length >= wakeupPage)
            scheduleVaultWakeups?.();
    };
    scheduleVaultWakeups = () => {
        if (closing || wakeupScheduled || !vault.hasPendingWakeups())
            return;
        wakeupScheduled = true;
        setImmediate(() => {
            wakeupScheduled = false;
            void drainVaultWakeups();
        });
    };
    runtime.onIdle = () => {
        if (closing)
            return;
        // A dispatch result postponed for a busy conversation goes out once it is idle.
        botLinks.drain();
        if (!vault.hasPendingWakeups())
            return;
        // A task ended: conversations postponed as busy may be idle now.
        vault.expediteBotWakeups();
        void drainVaultWakeups();
    };
    secretEventHook = {
        onSubmit: (submitted) => cliSecrets.onSubmit(submitted),
        onDismiss: (dismissed) => cliSecrets.onDismiss(dismissed),
        onReveal: (requestId) => cliSecrets.onReveal(requestId),
    };
    const tokendance = new TokenDanceClient(options.tokendance ?? tokendanceConfigFromEnv());
    const coreDevices = () => gateway.inventory().filter((device) => device.platform !== "android").map((device) => {
        const ident = device.identity && typeof device.identity === "object" ? device.identity : null;
        const rawOwner = ident?.collectorOwner;
        return {
            id: String(device.id),
            name: String(device.name),
            platform: String(device.platform),
            online: Boolean(device.online),
            tokendanceInstallationId: typeof ident?.tokendanceInstallationId === "string" ? ident.tokendanceInstallationId : undefined,
            collectorOwner: rawOwner === "tokendance" || rawOwner === "nexbot" || rawOwner === "none" ? rawOwner : undefined,
            collectorError: isCollectorErrorCode(ident?.collectorError) ? ident.collectorError : undefined,
        };
    });
    gateway.onCollectorBootstrap = async (_deviceId, deviceName) => {
        if (!tokendance.configured)
            return null;
        const ownerIdentity = resolveOwnerNexIdentity(store);
        if (!ownerIdentity)
            throw new Error("workspace_unlinked");
        return tokendance.bootstrapCollector(ownerIdentity, deviceName);
    };
    const cliRoutes = new CliAgentRoutes(cliHub, store, { agents, supervisor: cliSupervisor, workbench: cliWorkbench, images: cliImages, teams: cliTeams, tokendance, devices: coreDevices, hostDeviceId: () => gateway.hostDeviceId, attention: cliAttention, inputGuard: cliInputGuard, nextStep: cliNextStep, autoApproval });
    // The Host a browser may address, and the Origin its pages then carry. Shared by the HTTP routes and the stream socket.
    const hostAllowed = (host) => {
        if (!host)
            return false;
        const hosts = new Set([new URL(origin).host, `localhost:${new URL(origin).port}`]);
        if (options.host === "0.0.0.0")
            for (const entries of Object.values(networkInterfaces()))
                for (const entry of entries ?? [])
                    hosts.add(`${entry.family === "IPv6" ? `[${entry.address}]` : entry.address}:${new URL(origin).port}`);
        if (options.publicOrigin)
            hosts.add(new URL(options.publicOrigin).host);
        return hosts.has(host);
    };
    const originFor = (host) => options.publicOrigin && host === new URL(options.publicOrigin).host ? new URL(options.publicOrigin).origin : `http://${host}`;
    const deviceImageOrigin = (deviceId, fallback = options.publicOrigin ?? origin) => {
        const host = gateway.deviceHost(deviceId);
        if (host && hostAllowed(host))
            return originFor(host);
        if (deviceId === gateway.hostDeviceId)
            return origin;
        return fallback;
    };
    runtime.cliExecutor = cliToolExecutor(cliHub, store, botLinks, cliInputGuard, cliDispatchDefaults, {
        images: cliImages,
        files,
        imageOrigin: (deviceId) => deviceImageOrigin(deviceId),
    });
    // Model choices are per task. Only changing the transport of a live run can mix credentials or endpoints.
    function protectRunningConnection(connection, change) {
        if (!connection || !store.get("SELECT 1 FROM task_runs WHERE model_connection_id=? AND ended_at IS NULL LIMIT 1", connection.id))
            return;
        if (change && change.provider === connection.provider_id &&
            connectionEndpoint(change.endpoint, { allowPrivate: !store.restrictPrivateNetwork }) === connection.endpoint &&
            change.enabled !== false && (typeof change.apiKey !== "string" || !change.apiKey.trim() ||
            change.apiKey.trim() === store.connectionSecret(String(connection.id))?.apiKey))
            return;
        throw new Error("该供应商正在使用，暂不能更换连接、停用或删除");
    }
    function ownerSocketSession(session) {
        if (!session)
            return { ok: false, status: 401 };
        if (session.user_id !== store.owner || finance.hasSession(String(session.id)))
            return { ok: false, status: 403 };
        return { ok: true, sessionId: String(session.id), expiresAt: Number(session.expires_at) };
    }
    const cliStream = new CliAgentStream(cliHub, {
        hostAllowed, originFor, pingMs, pongTimeoutMs, reauthMs, listBatchMs, attention: cliAttention,
        authorize: async (token) => {
            try {
                return ownerSocketSession(await authenticate(token));
            }
            catch {
                return { ok: false, status: 503 };
            }
        },
    });
    const computerPreview = new ComputerPreviewHub(store, gateway, {
        hostAllowed,
        originFor,
        ...options.computerPreview,
        authorize: async (token) => {
            try {
                return ownerSocketSession(await authenticate(token));
            }
            catch {
                return { ok: false, status: 503 };
            }
        },
    });
    gateway.computerPreview = computerPreview;
    const previousOnSettled = runtime.onSettled;
    runtime.onSettled = (taskId) => {
        try {
            previousOnSettled?.(taskId);
        }
        finally {
            try {
                computerPreview.onTaskSettled(taskId);
            }
            catch { /* never roll back task settlement */ }
        }
    };
    // An injected provider can be shared by multiple workspace fixtures or apps. Its caller owns the transport.
    const ownedDictationProvider = options.dictationProvider === undefined ? configuredDictationProvider() : undefined;
    const dictation = new DictationStream({
        hostAllowed, originFor, session: token => ownerSocketSession(localSession(token)),
    }, options.dictationProvider ?? ownedDictationProvider, {
        maxPerWorkspace: options.accountWorkspaces ? 2 : 4,
        globalLimit: options.dictationGlobalLimit,
    });
    async function closeDictation() {
        dictation.close();
        await ownedDictationProvider?.close?.();
    }
    const handleUpgrade = installUpgrade(server, { device: gateway.handleUpgrade, stream: cliStream.handleUpgrade, computerPreview: computerPreview.handleUpgrade, dictation: dictation.handleUpgrade });
    clients.protectedSessionIds = () => gateway.onlineDeviceSessionIds();
    clients.onSessionEvicted = (sessionId) => {
        gateway.closePhoneSession(sessionId);
        cliStream.closeSession(sessionId);
        computerPreview.closeSession(sessionId);
        dictation.closeSession(sessionId);
        cliRoutes.files.closeSession(sessionId);
    };
    gateway.onCallSettled = (callId) => { runtime.deliverSettledCall(callId); jobs.callSettled(callId); };
    // A plan waits for its owner to approve it in the app: never from Feishu, a group, a background job or a public topic.
    runtime.planAllowed = task => runtime.taskOrigin(task) === "owner" && !runtime.isExternalTask(task) && !groups.isExecution(task) && !runtime.isTopicTask(task);
    const privateOwnerInput = (task, allowLocal) => {
        if (runtime.taskOrigin(task) !== "owner" || runtime.isExternalTask(task) || groups.isExecution(task) || runtime.isTopicTask(task)?.audience === "public")
            return false;
        // A system notification can enter an existing owner chat. Require an actual client input.
        const input = store.get(`SELECT t.authorized_session_id,i.sender_session_id,json_extract(i.content_json,'$.role') role
      FROM tasks t JOIN conversation_inputs i ON i.task_id=t.id WHERE t.id=? AND i.status='accepted' ORDER BY i.input_seq DESC LIMIT 1`, task);
        if (!input || input.role === "system")
            return false;
        const sessions = new Set([String(input.authorized_session_id), String(input.sender_session_id)]);
        for (const id of sessions) {
            const session = clients.authenticateTokenSession(id);
            if (finance.hasSession(id) || !session || !(session.client_name || (allowLocal && id === store.session)))
                return false;
        }
        return true;
    };
    runtime.phoneAllowed = task => privateOwnerInput(task, false);
    runtime.userAvatarAllowed = task => privateOwnerInput(task, true);
    gateway.phoneAllowed = runtime.phoneAllowed;
    runtime.deviceExecutor = (call, args) => gateway.execute(call, args);
    // Device calls are marked unsettled first, so a lease whose call the device has not confirmed stays held.
    runtime.onCancel = (taskId) => { computerPreview.onTaskCancelled(taskId); gateway.cancelTask(taskId); jobs.releaseLeases(taskId); connectors.cancelTask(taskId); finance.cancelTask(taskId); feishu?.cancelTask(taskId); };
    runtime.deviceDirectory = () => gateway.inventory();
    /** Install commands an assistant or a NexAgent session runs over SSH; the server reaches Core at its public address. */
    const linuxCommand = () => { const pairing = gateway.createPairingCode(); return { command: linuxInstallCommand(options.publicOrigin ?? origin, pairing.code), expiresAt: pairing.expiresAt }; };
    runtime.linuxCommand = linuxCommand;
    const node = new DeviceNode(store, changed, options.hostDevice !== false);
    if (options.hostComputer === false) {
        node.computer.available = () => false;
        if (node.config?.computer)
            node.config.computer = false;
    }
    const assetEncodings = new AssetEncodings();
    function json(response, status, value) {
        if (status >= 400 && value && typeof value === "object" && "error" in value) {
            const control = "code" in value && value.code === "busy" && typeof value.error === "string" && isSwitchSignal(value.error);
            if (!control)
                value = { ...value, error: publicFailureText(value.error, httpErrorText(status)) };
        }
        const { body, headers } = encodeJson(JSON.stringify(value) ?? "", response.req.headers["accept-encoding"]);
        response.writeHead(status, { "Content-Type": "application/json; charset=utf-8", "Cache-Control": "no-store", ...headers });
        response.end(body);
    }
    /** The client snapshot. `summary` drops the fields a phone never renders
     * while polling — memory bodies and the finished-work journal — and names
     * itself so a client can tell that its request was understood. Everything
     * else, including the default when `view` is absent or unknown, is what
     * every existing client already receives. */
    function stateBody(session, view, requestOrigin, page, botId, conversationId, resources) {
        const scoped = view === "workspace";
        const chat = !scoped || page === "chat" || page === "work" || page === "chat-settings";
        const taskStatus = chat || page === "tasks";
        const settings = !scoped || page === "settings" || page === "chat-settings" || resources?.split(",").includes("settings");
        const work = !scoped || page === "work" || resources?.split(",").includes("work");
        const jobSnapshot = chat ? jobs.archive.snapshot() : undefined;
        const base = store.state(view === "full", scoped);
        const stockBotId = finance.connectedAssistantId();
        const tasks = scoped ? (taskStatus ? [
            ...base.tasks.filter(task => task.ended_at == null),
            ...base.tasks.filter(task => task.ended_at != null && task.bot_id === botId && task.origin === "owner").slice(0, 12),
        ] : []) : base.tasks;
        const apnsRow = options.apns && session.client_name && session.user_id === store.owner
            ? store.get("SELECT last_error, retry_after FROM apns_devices WHERE session_id=? AND workspace_id=? AND owner_user_id=? AND bundle_id=? LIMIT 1", String(session.id), store.workspace, store.owner, options.apns.topic)
            : undefined;
        return {
            ...base,
            tasks: tasks.map(publicTask),
            delegations: chat ? base.delegations.map(publicDelegation) : [],
            ...(view === "full" ? {} : { view }),
            ...(scoped ? {
                conversations: [],
                ...(chat && botId ? { historySeq: agents.historySeq(botId, conversationId) } : {}), approvals: chat ? base.approvals : [],
                memories: chat ? base.memories : [],
                devices: settings ? base.devices : [],
            } : {}),
            ...(settings ? { connectors: connectors.list(), connectorCatalog: connectors.catalog(), connectorMonitors: monitors.list() } : {}),
            feishu: feishu.state(),
            wecom: wecom.state(),
            sync: sync.snapshot(),
            hostDeviceId: gateway.hostDeviceId,
            // Mac and iOS builds up to 0.9.81 show the memory workbench (find, synthesize, forget) only while this is present,
            // and their footnote reads its status. Memory is Core's own since the external engine was removed; this keeps those
            // builds as they were. Newer clients ignore it.
            memoryEngine: { provider: "native", status: "not_installed", revision: "native" },
            bots: agents.contacts(scoped, true).map((bot) => ({ ...bot, notification_urgent: bot.notification_urgent === 1, notification_report: bot.notification_report === 1,
                ...(bot.id === stockBotId ? { chat_mode: "topics" } : {}), ...store.botModelSelection(String(bot.id)), ...externalBots.botMetadata(String(bot.id)), approval_setting: store.get("SELECT mode FROM agent_approval_settings WHERE bot_id=?", bot.id)?.mode ?? "full", approval_setting_version: store.get("SELECT version FROM agent_approval_settings WHERE bot_id=?", bot.id)?.version ?? 0, ...agents.policyView(String(bot.id)), ...store.get("SELECT expertise_json FROM bot_public_profiles WHERE bot_id=?", bot.id) })),
            approvalRules: approvalRules(store),
            approvals: (taskStatus ? base.approvals : []).map((approval) => {
                const parsedArgs = JSON.parse(String(approval.arguments_json));
                const snapshot = JSON.parse(String(approval.authorization_snapshot_json || "{}"));
                const mismatch = snapshot.secretOriginMismatch === true;
                return {
                    ...approval,
                    review_reason: store.approvalHint("NexBot", String(approval.id)),
                    remember_disabled: snapshot.rememberDisabled === true || opensDocument(parsedArgs) || isApprovalRememberDisabled(String(approval.tool_name), { secretOriginMismatch: mismatch }),
                    remember_label: shareLabel(store, parsedArgs) ?? approvalRuleLabel(store, approvalRuleScope(parsedArgs), { secretOriginMismatch: mismatch, secretMismatchScenes: snapshot.secretMismatchScenes }),
                    display_arguments_json: JSON.stringify(formatSecretRefsForDisplay(store, parsedArgs)),
                };
            }),
            ...(settings ? { directory: directory(store) } : {}),
            // Plan progress rides on state: it changes with each tool call, after its message was published.
            plans: chat ? taskPlans(store, tasks.filter(task => !scoped || !botId || task.bot_id === botId)) : [],
            routines: work ? routines.list().filter(row => !scoped || !botId || row.bot_id === botId) : [],
            occurrences: work ? routines.occurrences().filter(row => !scoped || !botId || row.bot_id === botId) : [],
            jobHistoryBotIds: jobSnapshot?.historyBotIds ?? [],
            jobs: jobSnapshot?.jobs.filter(job => !scoped || job.botId === botId || job.endedAt == null) ?? [],
            ...(view !== "full" ? {} : { journal: store.all("SELECT * FROM agent_journal WHERE bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') ORDER BY created_at DESC LIMIT 100") }),
            onlineDevices: [...gateway.sockets.keys()],
            cliAgents: { ...cliHub.summary(), needsYou: cliAttention.counts().needsYou },
            workspaceAdmin: options.isAdmin ?? !options.publicCoreId,
            ...(options.apns && session.client_name && session.user_id === store.owner ? {
                apnsTopic: options.apns.topic,
                apnsRegistered: Boolean(apnsRow),
                ...(apnsRow && (apnsRow.last_error != null || Number(apnsRow.retry_after ?? 0) > Date.now()) ? { apnsDeliveryIssue: true } : {}),
            } : {}),
            ...(session.user_id === store.owner ? { todoSummary: todos.summary(), userAvatar: store.userAvatar(), userProfile: store.userProfile(), activityItems: botActivityItems(store, vault) } : {}),
            node: { ...node.publicState(), hosted: options.hostDevice === false },
            dataDir: options.isAdmin === false ? "" : store.dir,
            runtime: "Pi 1.0.4",
            address: requestOrigin,
            lanEnabled: options.host === "0.0.0.0",
        };
    }
    const ALLOWED_TRUST_PROXY_HEADERS = new Set(["cf-connecting-ip", "x-real-ip", "x-forwarded-for"]);
    const ANY_PROXY_HEADERS = ["x-forwarded-for", "x-real-ip", "cf-connecting-ip", "forwarded"];
    const loginAttempts = new Map();
    const pollIpAttempts = new Map();
    const pollTxnAttempts = new Map();
    const RATE_LIMIT_WINDOW_MS = 60_000;
    function consumeBucketLimit(buckets, key, limit, maxBuckets, message) {
        const at = Date.now();
        for (const [bucketKey, attempt] of buckets)
            if (at - attempt.at > RATE_LIMIT_WINDOW_MS)
                buckets.delete(bucketKey);
        const existing = buckets.get(key);
        if (existing) {
            if (existing.count >= limit)
                throw new IdentityError(429, message);
            existing.count++;
            buckets.delete(key);
            buckets.set(key, existing);
            return;
        }
        while (buckets.size >= maxBuckets) {
            const oldest = buckets.keys().next().value;
            if (oldest === undefined)
                break;
            buckets.delete(oldest);
        }
        buckets.set(key, { count: 1, at });
    }
    function consumeRateLimit(buckets, remoteAddress, limit, message) {
        consumeBucketLimit(buckets, rateLimitIpKey(remoteAddress), limit, 1000, message);
    }
    /** One budget for every credential exchange: password login and session
     * refresh both spend from it, because both are attempts to turn a secret on
     * the wire into a session. */
    function throttleLogin(remoteAddress) {
        consumeRateLimit(loginAttempts, remoteAddress, 20, "登录尝试过多，请稍后重试");
    }
    function throttlePollIp(remoteAddress) {
        consumeRateLimit(pollIpAttempts, remoteAddress, 600, "轮询请求过多，请稍后重试");
    }
    function throttlePollTransaction(transactionId) {
        consumeBucketLimit(pollTxnAttempts, transactionId, 60, 2000, "轮询请求过多，请稍后重试");
    }
    let checkingSessions = false;
    let heartbeatJob;
    void lifecycle.sweep();
    const heartbeat = setInterval(() => {
        void lifecycle.sweep();
        if (!closing) {
            try {
                identity?.prune();
            }
            catch (error) {
                console.warn("Identity prune failed", error instanceof Error ? error.message : String(error));
            }
            void files.drainPendingDeletions(() => closing);
        }
        broadcast();
        if (!identity || checkingSessions || closing)
            return;
        checkingSessions = true;
        heartbeatJob = (async () => {
            await identity.retryRevocations();
            if (closing)
                return;
            for (const token of new Set(streams.values())) {
                if (closing)
                    return;
                let revoked = false;
                try {
                    if (await authenticate(token))
                        continue;
                    revoked = true;
                }
                catch { /* Disconnect temporarily when identity cannot be verified. */ }
                for (const [response, current] of streams)
                    if (current === token)
                        endEventStream(response, revoked);
            }
            for (const worker of runtime.workers.values()) {
                if (closing)
                    return;
                const task = store.get("SELECT * FROM tasks WHERE id=?", worker.taskId);
                if (task && !await runtime.authorizeTask(task).catch(() => false))
                    runtime.cancel(worker.taskId, TASK_CANCEL_AUTH_LOST_SUMMARY, "auth_lost");
            }
        })().catch(() => { }).finally(() => { checkingSessions = false; });
    }, 15_000);
    heartbeat.unref();
    function setCookie(response, token, requestOrigin, expiresAt) {
        const maxAge = Math.max(1, Math.floor((expiresAt - Date.now()) / 1000));
        response.setHeader("Set-Cookie", `nex=${token}; HttpOnly; SameSite=Strict; Path=/; Max-Age=${maxAge}${requestOrigin.startsWith("https:") ? "; Secure" : ""}`);
    }
    async function route(request, response) {
        const url = new URL(request.url ?? "/", origin);
        // Browser requests must address this exact local server, preventing DNS
        // rebinding; Device Nodes authenticate at the dedicated upgrade endpoint.
        if (!request.headers.host || !hostAllowed(request.headers.host)) {
            json(response, 403, { error: "Invalid host" });
            return;
        }
        const requestOrigin = originFor(request.headers.host);
        response.setHeader("X-Content-Type-Options", "nosniff");
        response.setHeader("Referrer-Policy", "no-referrer");
        if (url.pathname.startsWith(feishuScanPrefix)) {
            response.setHeader("Cache-Control", "no-store");
            if (request.method !== "GET" && request.method !== "HEAD") {
                response.writeHead(405, { Allow: "GET, HEAD" });
                response.end();
                return;
            }
            const token = feishuScanToken(url.pathname);
            const target = token && feishu.registrationTarget(token);
            if (target) {
                response.writeHead(302, { Location: target });
                response.end();
                return;
            }
            response.writeHead(410, { "Content-Type": "text/plain; charset=utf-8" });
            response.end("二维码已失效，请回到 NexBot 重新生成。");
            return;
        }
        const uploadOrigin = options.attachmentObjects?.directUpload?.origin;
        response.setHeader("Content-Security-Policy", `default-src 'self'; script-src 'self' ${THEME_BOOT_CSP_HASH}; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob: https://*.feishucdn.com https://*.larksuitecdn.com https://*.feishu.cn https://*.larksuite.com; media-src 'self' data: blob:; connect-src 'self'${uploadOrigin ? ' ' + uploadOrigin : ''}; frame-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'`);
        if (url.pathname === '/html-preview.html' && request.method === 'GET') {
            response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store', 'Content-Security-Policy': HTML_PREVIEW_CSP + "; sandbox allow-scripts; frame-ancestors 'self'" });
            response.end(htmlPreviewShell());
            return;
        }
        if (url.pathname === "/health") {
            json(response, 200, { app: "NexBot", backend: "personal-os", runtime: "pi/1.0.4", attachmentStorage: options.attachmentObjects ? "oss" : "database", ...(options.accountWorkspaces ? { accountWorkspaces: true } : {}) });
            return;
        }
        const mutating = request.method !== "GET" && request.method !== "HEAD";
        if (mutating && request.headers.origin && request.headers.origin !== requestOrigin) {
            json(response, 403, { error: "Invalid origin" });
            return;
        }
        const cookieValue = (name) => request.headers.cookie?.split(";").map((v) => v.trim()).find((v) => v.startsWith(name + "="))?.slice(name.length + 1) ?? "";
        const token = request.headers.authorization?.replace(/^Bearer /, "") ?? cookieValue("nex");
        const isReadMethod = request.method === "GET" || request.method === "HEAD";
        const imageId = isReadMethod ? cliImageId(url.pathname) : undefined;
        const imageTicket = url.searchParams.get("ticket");
        function parseByteRange(header, total) {
            if (!header)
                return { kind: "none" };
            const trimmed = header.trim();
            if (!trimmed.startsWith("bytes="))
                return { kind: "none" };
            const spec = trimmed.slice(6).trim();
            if (spec.includes(","))
                return { kind: "none" };
            const match = /^(\d*)-(\d*)$/.exec(spec);
            if (!match || (!match[1] && !match[2]) || total <= 0)
                return { kind: "invalid" };
            if (!match[1]) {
                const suffix = Number(match[2]);
                if (!Number.isSafeInteger(suffix) || suffix <= 0)
                    return { kind: "invalid" };
                return { kind: "range", start: Math.max(0, total - suffix), end: total - 1 };
            }
            const start = Number(match[1]);
            const end = match[2] ? Math.min(total - 1, Number(match[2])) : total - 1;
            if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start >= total || start > end)
                return { kind: "invalid" };
            return { kind: "range", start, end };
        }
        function writeMediaBytes(bytes, headers, allowRange) {
            if (allowRange) {
                const parsed = parseByteRange(typeof request.headers.range === "string" ? request.headers.range : undefined, bytes.length);
                if (parsed.kind === "invalid") {
                    response.writeHead(416, { "Content-Range": `bytes */${bytes.length}`, "Accept-Ranges": "bytes", "Cache-Control": "no-store" });
                    response.end();
                    return;
                }
                if (parsed.kind === "range") {
                    const chunk = bytes.subarray(parsed.start, parsed.end + 1);
                    response.writeHead(206, { ...headers, "Accept-Ranges": "bytes", "Content-Range": `bytes ${parsed.start}-${parsed.end}/${bytes.length}`, "Content-Length": chunk.length });
                    response.end(request.method === "HEAD" ? undefined : chunk);
                    return;
                }
                response.writeHead(200, { ...headers, "Accept-Ranges": "bytes", "Content-Length": bytes.length });
                response.end(request.method === "HEAD" ? undefined : bytes);
                return;
            }
            response.writeHead(200, { ...headers, "Content-Length": bytes.length });
            response.end(request.method === "HEAD" ? undefined : bytes);
        }
        function streamLocalMediaFile(filePath, total, headers) {
            const parsed = parseByteRange(typeof request.headers.range === "string" ? request.headers.range : undefined, total);
            if (parsed.kind === "invalid") {
                response.writeHead(416, { "Content-Range": `bytes */${total}`, "Accept-Ranges": "bytes", "Cache-Control": "no-store" });
                response.end();
                return;
            }
            const start = parsed.kind === "range" ? parsed.start : 0;
            const end = parsed.kind === "range" ? parsed.end : Math.max(0, total - 1);
            const length = total === 0 ? 0 : end - start + 1;
            const status = parsed.kind === "range" ? 206 : 200;
            response.writeHead(status, {
                ...headers,
                "Accept-Ranges": "bytes",
                "Content-Length": length,
                ...(parsed.kind === "range" ? { "Content-Range": `bytes ${start}-${end}/${total}` } : {}),
            });
            if (request.method === "HEAD" || length === 0) {
                response.end();
                return;
            }
            const stream = createReadStream(filePath, { start, end });
            stream.on("error", () => { if (!response.destroyed)
                response.destroy(); });
            response.on("close", () => stream.destroy());
            stream.pipe(response);
        }
        async function serveCliImage(fileId, authorized, ownerSession) {
            response.setHeader("Cache-Control", "private, no-store");
            if (!await authorized()) {
                json(response, 401, { error: "Unauthorized" });
                return;
            }
            if (!ownerSession && request.method === "GET" && request.headers.accept === CLI_OSS_MEDIA_TYPE) {
                const download = cliImages.deviceDownload(fileId);
                if (download) {
                    response.writeHead(200, { "Content-Type": CLI_OSS_MEDIA_TYPE, "Vary": "Accept" });
                    response.end(JSON.stringify(download));
                    return;
                }
            }
            const previewParam = url.searchParams.get("preview") === "1";
            const downloadParam = url.searchParams.get("download") === "1";
            let image;
            try {
                image = ownerSession ? await cliImages.readForOwner(fileId, cliHub, ownerSession, options.publicOrigin ?? requestOrigin, previewParam && !downloadParam) : await cliImages.read(fileId);
            }
            catch (error) {
                if (!(error instanceof CliOpError))
                    throw error;
                const result = cliErrorResult(error.code, error.message);
                json(response, result.status, result.body);
                return;
            }
            if (!await authorized()) {
                json(response, 401, { error: "Unauthorized" });
                return;
            }
            if (!image) {
                json(response, 404, { error: "图片不存在" });
                return;
            }
            const isVideo = isVideoMime(image.mime);
            if (ownerSession && previewParam && !downloadParam) {
                response.setHeader("Vary", "Cookie, Authorization");
                response.setHeader("Cache-Control", "private, max-age=31536000, immutable");
            }
            const headers = { "Content-Type": downloadParam ? "application/octet-stream" : image.mime };
            if (downloadParam) {
                const rawName = (url.searchParams.get("name") ?? "").replace(/[\\/\r\n\0]/g, "_").trim().slice(0, 160);
                const fallbackName = isVideo ? `视频.${videoExtensionForMime(image.mime)}` : `图片.${image.mime === "image/jpeg" ? "jpg" : image.mime.split("/")[1] || "png"}`;
                headers["Content-Disposition"] = `attachment; filename*=UTF-8''${encodeURIComponent(rawName || fallbackName)}`;
                headers["Cache-Control"] = "private, no-store";
            }
            else if (isVideo) {
                headers["Content-Disposition"] = `inline; filename*=UTF-8''${encodeURIComponent(`视频.${videoExtensionForMime(image.mime)}`)}`;
            }
            writeMediaBytes(image.bytes, headers, isVideo && !downloadParam);
        }
        if (imageId && imageTicket) {
            await serveCliImage(imageId, async () => cliImages.validTicket(imageId, imageTicket));
            return;
        }
        const sendFileBytes = (result) => {
            response.writeHead(result.status, { ...result.headers, "X-Content-Type-Options": "nosniff", "Content-Length": Buffer.byteLength(result.body) });
            response.end(request.method === "HEAD" ? undefined : result.body);
        };
        // A NexAgent page preview: the capability token in the path is the only credential (files.ts).
        if (isReadMethod && url.pathname.startsWith(SITE_PREFIX)) {
            sendFileBytes(await cliRoutes.files.serveSite(url.pathname));
            return;
        }
        if (url.pathname === "/api/finance/exchange" && request.method === "POST") {
            if (options.isAdmin === false)
                throw new IdentityError(403, "仅主工作区可以交换金融会话");
            if (request.headers.origin || request.headers["sec-fetch-site"])
                throw new IdentityError(403, "金融会话交换仅供服务端使用");
            const exchange = await finance.exchange(request.headers.authorization, await body(request), () => agents.finance().botId);
            changed();
            json(response, 200, exchange);
            return;
        }
        if (url.pathname === GOOGLE_CALLBACK && request.method === "GET") {
            let connected = false;
            try {
                await connectors.oauth.callback(url.searchParams);
                connected = true;
            }
            catch { /* Details are available only to the initiating authenticated client. */ }
            response.writeHead(connected ? 200 : 400, { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store" });
            response.end(`<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Gmail · NexBot</title><body style="font:16px system-ui;margin:80px auto;padding:24px;max-width:480px"><h1>${connected ? "Gmail 已连接" : "连接未完成"}</h1><p>请返回 NexBot${connected ? " 选择可使用邮件的 Agent。" : " 查看连接状态并重试。"}</p></body></html>`);
            return;
        }
        if (url.pathname.startsWith("/hooks/github/") && request.method === "POST") {
            // GitHub webhooks：HMAC 签名校验在监视模块内完成；payload 是不可信外部资料。
            let accepted = false, reason = "unknown monitor";
            try {
                const monitorId = text(url.pathname.slice("/hooks/github/".length), 100);
                const result = await monitors.webhook(monitorId, request, String(request.headers["x-github-event"] ?? ""), String(request.headers["x-github-delivery"] ?? ""), request.headers["x-hub-signature-256"]);
                accepted = result.accepted;
                reason = result.reason ?? "";
            }
            catch {
                reason = "webhook failure";
            }
            const status = !accepted ? reason === "unknown monitor" ? 404 : reason?.includes("signature") ? 401 : reason?.includes("large") ? 413 : 400 : 202;
            json(response, status, { accepted, ...(reason ? { reason } : {}) });
            return;
        }
        if (url.pathname === GITHUB_CALLBACK && request.method === "GET") {
            let connected = false;
            try {
                await connectors.oauth.callback(url.searchParams);
                connected = true;
            }
            catch { /* Details are available only to the initiating authenticated client. */ }
            response.writeHead(connected ? 200 : 400, { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store" });
            response.end(`<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>GitHub · NexBot</title><body style="font:16px system-ui;margin:80px auto;padding:24px;max-width:480px"><h1>${connected ? "GitHub 已连接" : "连接未完成"}</h1><p>请返回 NexBot${connected ? " 查看连接状态。" : " 查看连接状态并重试。"}</p></body></html>`);
            return;
        }
        if (url.pathname.startsWith("/api/connectors/") && mutating && (!request.headers["content-type"]?.startsWith("application/json") || request.headers["sec-fetch-site"] === "cross-site")) {
            json(response, 403, { error: "Invalid connector request" });
            return;
        }
        if (url.pathname.startsWith("/api/connector-monitors/") && mutating && (!request.headers["content-type"]?.startsWith("application/json") || request.headers["sec-fetch-site"] === "cross-site")) {
            json(response, 403, { error: "Invalid connector request" });
            return;
        }
        const socketAddress = canonicalIp(request.socket.remoteAddress ?? "") ?? "";
        const isLoopbackIp = (ip) => Boolean(ip && (ip === "::1" || ip.startsWith("127.")));
        const isLocalSocket = isLoopbackIp(socketAddress);
        // Behind a trusted local reverse proxy read ONLY the single configured header (default: last hop of X-Forwarded-For),
        // with no fallback to other headers and no backward scanning across malformed hops. Proxied traffic is never loopback.
        const fromTrustedProxy = options.trustProxy === true && isLocalSocket;
        const headerString = (name) => {
            const raw = request.headers[name];
            return Array.isArray(raw) ? raw.join(",") : typeof raw === "string" ? raw : "";
        };
        const rawConfiguredHeader = process.env.NEX_CORE_TRUST_PROXY_HEADER?.trim().toLowerCase() || "";
        const trustedHeader = rawConfiguredHeader
            ? (ALLOWED_TRUST_PROXY_HEADERS.has(rawConfiguredHeader) ? rawConfiguredHeader : undefined)
            : "x-forwarded-for";
        // Presence of any proxy header key (even with an empty value) indicates forwarded context.
        const hasAnyProxyHeader = ANY_PROXY_HEADERS.some((name) => request.headers[name] !== undefined);
        const publicOriginHost = options.publicOrigin ? new URL(options.publicOrigin).host.toLowerCase() : "";
        const isLoopbackPublicOrigin = /^(?:127\.0\.0\.1|localhost|\[::1\])(?::\d+)?$/i.test(publicOriginHost);
        const hasPublicOrigin = Boolean(publicOriginHost && !isLoopbackPublicOrigin);
        const requestHost = String(request.headers.host ?? "").trim().toLowerCase();
        const isLoopbackHost = /^(?:127\.0\.0\.1|localhost|\[::1\])(?::\d+)?$/i.test(requestHost);
        // Evaluate public/forwarded context BEFORE resolving clientIp so a public Host with trustProxy=false,
        // missing/empty/invalid proxy headers, or a forwarded loopback address never attests "127.0.0.1" or gets loopback privileges.
        const viaPublicHost = Boolean(hasPublicOrigin && !isLoopbackHost);
        const forwardedContext = viaPublicHost || hasAnyProxyHeader || (options.trustProxy === true && hasPublicOrigin);
        let forwarded;
        if (fromTrustedProxy && trustedHeader) {
            const raw = headerString(trustedHeader);
            const parsedForwarded = trustedHeader === "x-forwarded-for" ? canonicalIp(raw.split(",").pop() ?? "") : canonicalIp(raw);
            forwarded = isLoopbackIp(parsedForwarded) ? undefined : parsedForwarded;
        }
        const clientIp = forwardedContext ? (fromTrustedProxy ? forwarded : undefined) : (socketAddress || undefined);
        const remoteAddress = clientIp ?? "";
        const clientContext = { ...(clientIp ? { ip: clientIp } : {}), bucket: rateLimitIpKey(clientIp) };
        const loopback = isLocalSocket && !forwardedContext;
        const privateRemote = loopback || (!forwardedContext && !options.trustProxy && /^(10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(socketAddress));
        const bootstrap = loopback ? clients.authenticate(cookieValue("nex-bootstrap")) : undefined;
        if (url.pathname.startsWith("/api/auth/") && mutating && (!request.headers["content-type"]?.startsWith("application/json") || request.headers["sec-fetch-site"] === "cross-site")) {
            json(response, 403, { error: "Invalid login request" });
            return;
        }
        // The OSS mirror, when configured, replaces GitHub links: installers download reliably in China.
        if (url.pathname === "/api/client/downloads" && request.method === "GET") {
            json(response, 200, { ...await downloads.current(), ...await updates.downloads(requestOrigin) });
            return;
        }
        if (url.pathname === "/api/client/update" && request.method === "GET") {
            json(response, 200, await updates.check(url.searchParams.get("platform") ?? "", url.searchParams.get("version") ?? "", requestOrigin, url.searchParams.get("format")));
            return;
        }
        if (url.pathname === LINUX_INSTALL_PATH && (request.method === "GET" || request.method === "HEAD")) {
            const script = linuxInstallScript(requestOrigin);
            response.writeHead(200, { "Content-Type": "text/x-shellscript; charset=utf-8", "Cache-Control": "no-store" });
            response.end(request.method === "HEAD" ? undefined : script);
            return;
        }
        const connectGuide = /^\/connect\/([a-z0-9-]+)\.md$/.exec(url.pathname);
        if (connectGuide && (request.method === "GET" || request.method === "HEAD")) {
            const target = connectGuide[1];
            if (target === "api") {
                const doc = externalEcosystem.apiGuideMarkdown(options.publicOrigin ?? requestOrigin);
                response.writeHead(200, { "Content-Type": "text/markdown; charset=utf-8", "Cache-Control": "no-store" });
                response.end(request.method === "HEAD" ? undefined : doc);
                return;
            }
            if (!isExternalBotPlatform(target)) {
                json(response, 404, { error: "Not found" });
                return;
            }
            const doc = externalBots.guideMarkdown(target, options.publicOrigin ?? requestOrigin);
            response.writeHead(200, { "Content-Type": "text/markdown; charset=utf-8", "Cache-Control": "no-store" });
            response.end(request.method === "HEAD" ? undefined : doc);
            return;
        }
        if (url.pathname === "/api/devices/hold-status" && request.method === "GET") {
            const devToken = request.headers.authorization?.replace(/^Bearer /, "") ?? "";
            const deviceId = gateway.authenticateDeviceToken(devToken);
            if (!deviceId) {
                json(response, 401, { error: "Unauthorized" });
                return;
            }
            const leaseId = url.searchParams.get("lease") ?? undefined;
            json(response, 200, externalBots.holdStatusForDevice(deviceId, leaseId, Number(url.searchParams.get("startedAt")), Number(url.searchParams.get("seq"))));
            return;
        }
        if (url.pathname.startsWith("/api/ext/v1/")) {
            response.setHeader("Cache-Control", "no-store");
            if (url.pathname === "/api/ext/v1/pair" && request.method === "POST") {
                throttleLogin(remoteAddress);
                const data = await body(request);
                json(response, 200, externalBots.pair(data, options.publicOrigin ?? requestOrigin));
                return;
            }
            if (url.pathname === "/api/ext/v1/signal" && request.method === "GET") {
                const rawKey = request.headers["x-nexbot-signal-key"];
                const signalKey = typeof rawKey === "string" ? rawKey.trim() : "";
                if (!signalKey || !externalBots.ownsSignalKey(signalKey))
                    throw new IdentityError(401, "无效的信号密钥");
                const waitParam = Number(url.searchParams.get("wait") ?? 0);
                const waitSec = Number.isFinite(waitParam) ? waitParam : 0;
                const after = url.searchParams.get("after") ?? "";
                const ac = new AbortController();
                const abort = () => ac.abort();
                request.once("close", abort);
                try {
                    const result = await externalBots.pollSignal(signalKey, { waitSec, after, signal: ac.signal });
                    if (!response.writableEnded)
                        json(response, 200, result);
                }
                finally {
                    request.off("close", abort);
                }
                return;
            }
            const extToken = /^Bearer (nbext_[A-Za-z0-9_-]+)$/.exec(request.headers.authorization ?? "")?.[1] ?? "";
            if (!extToken || !externalBots.ownsToken(extToken))
                throw new IdentityError(401, "无效的外部 Bot 令牌");
            const skipBody = url.pathname === "/api/ext/v1/wake/signing-secret" || url.pathname.endsWith("/interrupt");
            const input = mutating && !skipBody ? await body(request) : {};
            const ext = externalBots.authenticateToken(extToken);
            const ac = new AbortController();
            const abort = () => ac.abort();
            const seg = (raw) => {
                try {
                    return decodeURIComponent(raw);
                }
                catch {
                    throw new IdentityError(400, "路径参数无效");
                }
            };
            request.once("close", abort);
            try {
                if (url.pathname === "/api/ext/v1/me" && request.method === "GET") {
                    json(response, 200, externalBots.me(ext));
                    return;
                }
                if (url.pathname === "/api/ext/v1/me" && request.method === "PATCH") {
                    json(response, 200, externalBots.updateMe(ext, input));
                    return;
                }
                if (url.pathname === "/api/ext/v1/wake/signing-secret" && request.method === "POST") {
                    json(response, 200, externalBots.rotateSigningSecret(ext));
                    return;
                }
                if (url.pathname === "/api/ext/v1/wake" && request.method === "PUT") {
                    json(response, 200, await externalBots.setWake(ext, input));
                    return;
                }
                if (url.pathname === "/api/ext/v1/device/link" && request.method === "POST") {
                    json(response, 200, externalBots.linkDevice(ext, input));
                    return;
                }
                if (url.pathname === "/api/ext/v1/checkin" && request.method === "PUT") {
                    json(response, 200, externalBots.setCheckin(ext, input));
                    return;
                }
                if (url.pathname === "/api/ext/v1/inbox" && request.method === "GET") {
                    json(response, 200, externalBots.inbox(ext));
                    return;
                }
                const chatMatch = /^\/api\/ext\/v1\/chats\/([^/]+)\/messages$/.exec(url.pathname);
                if (chatMatch) {
                    const chatId = seg(chatMatch[1]);
                    if (request.method === "GET") {
                        const limit = Number(url.searchParams.get("limit") ?? 30);
                        json(response, 200, externalBots.readMessages(ext, chatId, Number.isFinite(limit) ? limit : 30));
                        return;
                    }
                    if (request.method === "POST") {
                        json(response, 200, externalBots.sendMessage(ext, chatId, input));
                        return;
                    }
                }
                // Full Nex ecosystem endpoints (bots, groups, attachments, unified memory, wiki KB, todos, devices, NexAgent CLI, MCP)
                if (url.pathname === "/api/ext/v1/attachments" && request.method === "POST") {
                    json(response, 200, await externalEcosystem.uploadAttachment(ext, input));
                    return;
                }
                const extAttReadMatch = /^\/api\/ext\/v1\/attachments\/([^/]+)\/read$/.exec(url.pathname);
                if (extAttReadMatch && request.method === "GET") {
                    json(response, 200, await externalEcosystem.readAttachment(seg(extAttReadMatch[1])));
                    return;
                }
                const extAttMatch = /^\/api\/ext\/v1\/attachments\/([^/]+)$/.exec(url.pathname);
                if (extAttMatch && request.method === "GET") {
                    const file = await externalEcosystem.downloadAttachment(seg(extAttMatch[1]));
                    response.writeHead(200, {
                        "Content-Type": file.mime || "application/octet-stream",
                        "Content-Length": file.bytes.length,
                        "Content-Disposition": `attachment; filename*=UTF-8''${encodeURIComponent(file.name)}`,
                        "X-Content-Type-Options": "nosniff",
                        "Cache-Control": "no-store",
                    });
                    response.end(file.bytes);
                    return;
                }
                const extGrpFilesMatch = /^\/api\/ext\/v1\/groups\/([^/]+)\/files$/.exec(url.pathname);
                if (extGrpFilesMatch && request.method === "POST") {
                    json(response, 200, externalEcosystem.uploadGroupFile(ext, seg(extGrpFilesMatch[1]), input));
                    return;
                }
                const extGrpFileReadMatch = /^\/api\/ext\/v1\/groups\/([^/]+)\/files\/([^/]+)\/read$/.exec(url.pathname);
                if (extGrpFileReadMatch && request.method === "GET") {
                    json(response, 200, await externalEcosystem.readGroupFile(ext, seg(extGrpFileReadMatch[1]), seg(extGrpFileReadMatch[2])));
                    return;
                }
                const extGrpFileMatch = /^\/api\/ext\/v1\/groups\/([^/]+)\/files\/([^/]+)$/.exec(url.pathname);
                if (extGrpFileMatch && request.method === "GET") {
                    const file = await externalEcosystem.downloadGroupFile(ext, seg(extGrpFileMatch[1]), seg(extGrpFileMatch[2]));
                    response.writeHead(200, {
                        "Content-Type": file.mime || "application/octet-stream",
                        "Content-Length": file.bytes.length,
                        "Content-Disposition": `attachment; filename*=UTF-8''${encodeURIComponent(file.name)}`,
                        "X-Content-Type-Options": "nosniff",
                        "Cache-Control": "no-store",
                    });
                    response.end(file.bytes);
                    return;
                }
                if (url.pathname === "/api/ext/v1/mcp" && request.method === "POST") {
                    const reply = await externalEcosystem.handleMcp(ext, input, ac.signal);
                    if (response.writableEnded)
                        return;
                    if (reply === null) {
                        response.writeHead(202);
                        response.end();
                        return;
                    }
                    json(response, 200, reply);
                    return;
                }
                if (url.pathname === "/api/ext/v1/bots" && request.method === "GET") {
                    json(response, 200, externalEcosystem.listBots(ext));
                    return;
                }
                const botMsgMatch = /^\/api\/ext\/v1\/bots\/([^/]+)\/message$/.exec(url.pathname);
                if (botMsgMatch && request.method === "POST") {
                    const result = await externalEcosystem.sendBotMessage(ext, seg(botMsgMatch[1]), input, ac.signal);
                    if (!response.writableEnded)
                        json(response, 200, result);
                    return;
                }
                const taskMatch = /^\/api\/ext\/v1\/tasks\/([^/]+)$/.exec(url.pathname);
                if (taskMatch && request.method === "GET") {
                    json(response, 200, externalEcosystem.getTask(seg(taskMatch[1])));
                    return;
                }
                if (url.pathname === "/api/ext/v1/groups" && request.method === "GET") {
                    json(response, 200, externalEcosystem.listGroups(ext));
                    return;
                }
                if (url.pathname === "/api/ext/v1/memory/recall" && request.method === "GET") {
                    const q = url.searchParams.get("q") ?? "";
                    const result = await externalEcosystem.recallMemory(q, {
                        project: url.searchParams.get("project") ?? undefined,
                        includeKb: url.searchParams.get("includeKb") === "1" || url.searchParams.get("includeKb") === "true",
                        limit: url.searchParams.has("limit") ? Number(url.searchParams.get("limit")) : undefined,
                        signal: ac.signal,
                    });
                    if (!response.writableEnded)
                        json(response, 200, result);
                    return;
                }
                if (url.pathname === "/api/ext/v1/memory") {
                    if (request.method === "GET") {
                        json(response, 200, externalEcosystem.listMemory({
                            scope: url.searchParams.get("scope") ?? undefined,
                            project: url.searchParams.get("project") ?? undefined,
                            kind: url.searchParams.get("kind") ?? undefined,
                            limit: url.searchParams.has("limit") ? Number(url.searchParams.get("limit")) : undefined,
                        }));
                        return;
                    }
                    if (request.method === "POST") {
                        json(response, 200, await externalEcosystem.createMemory(ext, input));
                        return;
                    }
                }
                const memMatch = /^\/api\/ext\/v1\/memory\/([^/]+)$/.exec(url.pathname);
                if (memMatch) {
                    const memId = seg(memMatch[1]);
                    if (request.method === "GET") {
                        json(response, 200, externalEcosystem.getMemory(memId));
                        return;
                    }
                    if (request.method === "PATCH") {
                        json(response, 200, await externalEcosystem.updateMemory(ext, memId, input));
                        return;
                    }
                }
                if (url.pathname === "/api/ext/v1/kb/books") {
                    if (request.method === "GET") {
                        json(response, 200, externalEcosystem.listKbBooks(url.searchParams.get("q") ?? undefined));
                        return;
                    }
                    if (request.method === "POST") {
                        json(response, 200, await externalEcosystem.createKbBook(ext, input));
                        return;
                    }
                }
                if (url.pathname === "/api/ext/v1/kb/search" && request.method === "GET") {
                    const result = await externalEcosystem.searchKb(url.searchParams.get("q") ?? "", {
                        book: url.searchParams.get("book") ?? undefined,
                        limit: url.searchParams.has("limit") ? Number(url.searchParams.get("limit")) : undefined,
                        signal: ac.signal,
                    });
                    if (!response.writableEnded)
                        json(response, 200, result);
                    return;
                }
                const kbTocMatch = /^\/api\/ext\/v1\/kb\/books\/([^/]+)\/toc$/.exec(url.pathname);
                if (kbTocMatch && request.method === "GET") {
                    json(response, 200, externalEcosystem.getKbToc(seg(kbTocMatch[1])));
                    return;
                }
                const kbPagesMatch = /^\/api\/ext\/v1\/kb\/books\/([^/]+)\/pages$/.exec(url.pathname);
                if (kbPagesMatch && request.method === "POST") {
                    json(response, 200, await externalEcosystem.createKbPage(ext, seg(kbPagesMatch[1]), input));
                    return;
                }
                const kbPageMatch = /^\/api\/ext\/v1\/kb\/books\/([^/]+)\/pages\/([^/]+)$/.exec(url.pathname);
                if (kbPageMatch) {
                    const bookRef = seg(kbPageMatch[1]);
                    const pageRef = seg(kbPageMatch[2]);
                    if (request.method === "GET") {
                        json(response, 200, externalEcosystem.readKbPage(bookRef, pageRef));
                        return;
                    }
                    if (request.method === "PATCH") {
                        json(response, 200, await externalEcosystem.updateKbPage(ext, bookRef, pageRef, input));
                        return;
                    }
                }
                if (url.pathname === "/api/ext/v1/todos") {
                    if (request.method === "GET") {
                        json(response, 200, externalEcosystem.listTodos(url.searchParams.get("status") ?? undefined));
                        return;
                    }
                    if (request.method === "POST") {
                        json(response, 200, externalEcosystem.createTodo(ext, input));
                        return;
                    }
                }
                const todoMatch = /^\/api\/ext\/v1\/todos\/([^/]+)$/.exec(url.pathname);
                if (todoMatch) {
                    const todoId = seg(todoMatch[1]);
                    if (request.method === "GET") {
                        json(response, 200, externalEcosystem.getTodo(todoId));
                        return;
                    }
                    if (request.method === "PATCH") {
                        json(response, 200, externalEcosystem.updateTodo(ext, todoId, input));
                        return;
                    }
                }
                if (url.pathname === "/api/ext/v1/devices" && request.method === "GET") {
                    json(response, 200, externalEcosystem.listDevices());
                    return;
                }
                if (url.pathname === "/api/ext/v1/cli/sessions" && request.method === "GET") {
                    json(response, 200, externalEcosystem.listCliSessions(url.searchParams.get("deviceId") ?? undefined));
                    return;
                }
                if (url.pathname === "/api/ext/v1/cli/sessions/start" && request.method === "POST") {
                    json(response, 200, await externalEcosystem.startCliSession(ext, input));
                    return;
                }
                const cliSendMatch = /^\/api\/ext\/v1\/cli\/sessions\/([^/]+)\/send$/.exec(url.pathname);
                if (cliSendMatch && request.method === "POST") {
                    json(response, 200, await externalEcosystem.sendCliSession(ext, seg(cliSendMatch[1]), input));
                    return;
                }
                const cliIntMatch = /^\/api\/ext\/v1\/cli\/sessions\/([^/]+)\/interrupt$/.exec(url.pathname);
                if (cliIntMatch && request.method === "POST") {
                    json(response, 200, await externalEcosystem.interruptCliSession(ext, seg(cliIntMatch[1])));
                    return;
                }
                const cliReadMatch = /^\/api\/ext\/v1\/cli\/sessions\/([^/]+)$/.exec(url.pathname);
                if (cliReadMatch && request.method === "GET") {
                    json(response, 200, await externalEcosystem.readCliSession(ext, seg(cliReadMatch[1]), url.searchParams.get("before") ?? undefined));
                    return;
                }
                json(response, 404, { error: "Not found" });
            }
            finally {
                request.off("close", abort);
            }
            return;
        }
        if (url.pathname === "/api/devices/claim" && request.method === "POST") {
            // A Linux node exchanges the one-time code from the 设备 page for its own device credential.
            if (request.headers["sec-fetch-site"] === "cross-site") {
                json(response, 403, { error: "Invalid request" });
                return;
            }
            throttleLogin(remoteAddress);
            const data = await body(request);
            const name = typeof data.name === "string" ? Array.from(data.name).filter((char) => char >= " ").join("").trim().slice(0, 80) : "";
            const pair = gateway.claimPairingCode(data.code, name, normalizeMachineId(data.machineId));
            if (!pair) {
                json(response, 404, { error: "配对码无效或已过期，请在 NexBot「设备」里重新生成" });
                return;
            }
            json(response, 200, { ...pair, coreId: clients.coreId() });
            return;
        }
        const downloadRedirect = /^\/api\/client\/installer\/(windows|mac)\/latest$/.exec(url.pathname);
        if (downloadRedirect && (request.method === "GET" || request.method === "HEAD")) {
            const location = await updates.downloadRedirect(downloadRedirect[1]);
            if (!location) {
                json(response, 404, { error: "安装包不存在" });
                return;
            }
            response.writeHead(302, { Location: location, "Cache-Control": "no-store" });
            response.end();
            return;
        }
        const installer = /^\/api\/client\/installer\/(android|ios|linux-x64|linux-arm64)\/([A-Za-z0-9._-]+)$/.exec(url.pathname);
        if (installer && request.method === "GET") {
            let found;
            try {
                found = await updates.installer(installer[1], installer[2]);
            }
            catch {
                json(response, 502, { error: "安装包暂时无法下载" });
                return;
            }
            if (!found || !found.response.body) {
                json(response, 404, { error: "安装包不存在" });
                return;
            }
            response.writeHead(200, { "Content-Type": found.type, "Content-Length": found.entry.size, "Content-Disposition": `attachment; filename="${found.entry.file}"`, "Cache-Control": "no-store" });
            Readable.fromWeb(found.response.body).on("error", () => response.destroy()).pipe(response);
            return;
        }
        if (url.pathname === "/api/client/identity" && request.method === "GET") {
            json(response, 200, identity ? { ...identity.publicConfiguration(), version: 1, coreId: clients.coreId(), loginMethods: await identity.loginMethods() } : { version: 1, coreId: clients.coreId(), mode: "local-owner", loginMethods: ["one-time-code"] });
            return;
        }
        if (identity && url.pathname === "/api/auth/status" && request.method === "GET") {
            json(response, 200, await identity.status(token, bootstrap));
            return;
        }
        if (identity && ["/api/auth/logout", "/api/client/logout"].includes(url.pathname) && request.method === "POST") {
            const session = identity.locallyAllowed(token);
            if (session) {
                connectors.oauth.cancelSession(String(session.id));
                cliStream.closeSession(String(session.id));
                computerPreview.closeSession(String(session.id));
                dictation.closeSession(String(session.id));
                cliRoutes.files.closeSession(String(session.id));
            }
            await identity.logout(token);
            response.setHeader("Set-Cookie", "nex=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0");
            changed();
            json(response, 200, { ok: true });
            return;
        }
        if (identity && url.pathname === "/api/auth/refresh" && request.method === "POST") {
            // Extending an existing bearer is not a password login: the HTTPS rule
            // that protects a password in transit does not apply, but the shared
            // attempt budget does. The response is shaped like /api/auth/respond so a
            // client has one code path for "I now have a token".
            throttleLogin(remoteAddress);
            const login = await identity.refresh(token);
            setCookie(response, login.token, requestOrigin, login.expiresAt);
            changed();
            json(response, 200, login);
            return;
        }
        if (identity && ["/api/auth/start", "/api/auth/respond"].includes(url.pathname) && request.method === "POST") {
            throttleLogin(remoteAddress);
            if (!privateRemote && !requestOrigin.startsWith("https:"))
                throw new IdentityError(426, "远程账号登录须使用 HTTPS Core 地址");
            const data = await body(request);
            // The user center rate-limits logins per client; Core signs the address it saw.
            if (url.pathname.endsWith("/start")) {
                json(response, 200, data.method === "sms" ? await identity.startSms(data, clientContext) : data.method === "browser" ? await identity.startBrowser(data, requestOrigin, clientContext) : data.method === "apple" ? await identity.startApple(data, clientContext) : identity.start(data, bootstrap, clientContext));
                return;
            }
            const login = await identity.respondLogin(data, bootstrap, clientContext);
            if ("status" in login) {
                json(response, 200, login);
                return;
            }
            setCookie(response, login.token, requestOrigin, login.expiresAt);
            runtime.startRecovered();
            changed();
            json(response, 200, login);
            return;
        }
        if (identity && url.pathname === "/api/auth/poll" && request.method === "POST") {
            // Two-tier poll budget: wide exit-IP cap for NATs plus tight per-transaction cap.
            throttlePollIp(remoteAddress);
            if (!privateRemote && !requestOrigin.startsWith("https:"))
                throw new IdentityError(426, "远程账号登录须使用 HTTPS Core 地址");
            const data = await body(request);
            if (typeof data.transactionId === "string" && /^[A-Za-z0-9_-]{8,100}$/.test(data.transactionId.trim())) {
                throttlePollTransaction(data.transactionId.trim());
            }
            const result = await identity.pollBrowser(data, clientContext);
            if ("pending" in result) {
                json(response, 202, { status: "pending" });
                return;
            }
            if ("status" in result.login) {
                json(response, 200, result.login);
                return;
            }
            setCookie(response, result.login.token, requestOrigin, result.login.expiresAt);
            runtime.startRecovered();
            changed();
            json(response, 200, result.login);
            return;
        }
        if (identity && url.pathname === "/api/auth/callback" && request.method === "GET") {
            // Settings use a wake-up page only. The authenticated client must poll the
            // user center and explicitly confirm; a browser URL cannot bind anything.
            const binding = url.searchParams.has("binding");
            const { ok, appReturn } = binding ? { ok: false, appReturn: url.searchParams.get("app") === "1" } : await identity.browserCallback(url.searchParams, clientContext);
            const title = binding ? "返回 NexBot" : ok ? "授权完成" : "登录未完成";
            const note = binding ? "请回到账号设置查看授权结果。" : ok ? "请返回 NexBot 继续。" : "请回到 NexBot 重新登录。";
            response.writeHead(200, { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store", "Referrer-Policy": "no-referrer", "X-Frame-Options": "DENY", "Content-Security-Policy": "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'" });
            response.end(`<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">${appReturn ? '<meta http-equiv="refresh" content="0;url=nexbot://auth/complete">' : ""}<title>${title} · NexBot</title><body style="font:16px system-ui;margin:80px auto;padding:24px;max-width:420px"><h1>${title}</h1><p>${note}</p>${appReturn ? '<p><a href="nexbot://auth/complete">返回 NexBot</a></p>' : ""}</body></html>`);
            return;
        }
        if (identity && url.pathname.startsWith("/api/account/") && request.method === "POST" && url.pathname !== "/api/account/delete") {
            const action = url.pathname.slice("/api/account/".length);
            if (action !== "methods" && action !== "link/start" && action !== "link/poll" && action !== "link/confirm")
                throw new IdentityError(404, "未知账号操作");
            if (!privateRemote && !requestOrigin.startsWith("https:"))
                throw new IdentityError(426, "远程账号绑定须使用 HTTPS Core 地址");
            if (!request.headers["content-type"]?.startsWith("application/json") || request.headers["sec-fetch-site"] === "cross-site")
                throw new IdentityError(403, "无效的账号请求");
            if (action === "link/start" || action === "link/confirm")
                throttleLogin(remoteAddress);
            const result = await identity.accountAction(action, token, await body(request), requestOrigin, clientContext);
            json(response, 200, result);
            return;
        }
        if (identity && url.pathname === "/api/account/delete" && request.method === "POST") {
            if (!request.headers["content-type"]?.startsWith("application/json") || request.headers["sec-fetch-site"] === "cross-site") {
                json(response, 403, { error: "Invalid request" });
                return;
            }
            throttleLogin(remoteAddress);
            if (!privateRemote && !requestOrigin.startsWith("https:"))
                throw new IdentityError(426, "远程账号注销须使用 HTTPS Core 地址");
            if ((await body(request)).confirm !== "DELETE") {
                json(response, 400, { error: "请确认注销" });
                return;
            }
            await identity.deleteAccount(token, clientContext);
            response.setHeader("Set-Cookie", "nex=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0");
            changed();
            json(response, 202, { status: "deleting" });
            return;
        }
        if (url.pathname === "/api/client/login" && request.method === "POST") {
            if (identity)
                throw new IdentityError(410, "请使用 NexorAI 账号登录");
            consumeRateLimit(loginAttempts, remoteAddress, 10, "连接尝试过多，请稍后重试");
            const data = await body(request), session = clients.login(data.code, data.name);
            setCookie(response, session.token, requestOrigin, session.expiresAt);
            changed();
            json(response, 200, session);
            return;
        }
        if (url.pathname === "/api/session" && request.method === "POST") {
            const data = await body(request);
            const local = clients.authenticate(String(data.token ?? ""));
            if (identity && local?.id === store.session && loopback) {
                response.setHeader("Set-Cookie", `nex-bootstrap=${String(data.token)}; HttpOnly; SameSite=Strict; Path=/api/; Max-Age=28800`);
                json(response, 200, { authenticated: false, coreId: clients.coreId() });
                return;
            }
            const session = await authenticate(String(data.token ?? ""));
            if (!session) {
                json(response, 401, { error: "Unauthorized" });
                return;
            }
            setCookie(response, String(data.token), requestOrigin, Number(session.expires_at));
            json(response, 200, { authenticated: true, protocol: session.protocol, sessionId: session.id, coreId: clients.coreId(), expiresAt: session.expires_at });
            return;
        }
        if (url.pathname.startsWith("/api/")) {
            const session = await authenticate(token);
            if (!session) {
                json(response, 401, { error: "Unauthorized" });
                return;
            }
            if (finance.hasSession(String(session.id))) {
                const botId = finance.connectedAssistantId();
                if (!botId)
                    throw new IdentityError(403, "此账号尚未连接金融助手");
                const route = request.method + " " + url.pathname;
                const get = ["GET /api/agents/topics", "GET /api/agents/messages", "GET /api/agents/tasks", "GET /api/agents/context"];
                const post = ["POST /api/agents/input", "POST /api/agents/read", "POST /api/agents/cancel", "POST /api/agents/retry", "POST /api/agents/edit", "POST /api/agents/delete-topic"];
                const scopedFinance = ["GET /api/agents/finance", "GET /api/agents/skills", "GET /api/finance/models", "GET /api/finance/alias",
                    "GET /api/finance/aliases", "GET /api/finance/alias/context", "POST /api/finance/alias",
                    "POST /api/finance/alias/compact", "POST /api/finance/alias/delete"];
                const allowed = get.includes(route) ? url.searchParams.get("bot") === botId : post.includes(route) ? (await body(request)).botId === botId :
                    route === "POST /api/bots/model" ? (await body(request)).id === botId : scopedFinance.includes(route);
                if (!allowed)
                    throw new IdentityError(403, "此委托只可访问本人的金融助手");
            }
            if (imageId) {
                await serveCliImage(imageId, async () => (await authenticate(token))?.user_id === store.owner, String(session.id));
                return;
            }
            const deletedBot = (id) => !!id && !!store.get("SELECT 1 FROM bots WHERE id=? AND status='deleted'", id);
            // Clients reconnect with their remembered selection. On these read-only bootstrap routes a deleted one is
            // dropped, so the client receives the live roster and moves on instead of being locked out (all shipped clients).
            if (request.method === "GET" && (url.pathname === "/api/state" || url.pathname === "/api/events")
                && (deletedBot(url.searchParams.get("bot")) || deletedBot(url.searchParams.get("botId")))) {
                for (const key of ["bot", "botId", "conversationId"])
                    url.searchParams.delete(key);
            }
            const targetBot = url.searchParams.get("botId") ?? url.searchParams.get("bot");
            if (deletedBot(targetBot))
                throw new IdentityError(404, "助手不存在");
            if (url.pathname.startsWith("/api/bots/lifecycle/")) {
                if (session.user_id !== store.owner)
                    throw new IdentityError(403, "无权管理助手");
                const operations = "/api/bots/lifecycle/operations/";
                if (request.method === "GET" && url.pathname.startsWith(operations)) {
                    json(response, 200, lifecycle.status(text(url.pathname.slice(operations.length), 100)));
                    return;
                }
                if (request.method === "POST") {
                    const input = await body(request);
                    if (!(await authenticate(token)))
                        throw new IdentityError(401, "登录已失效");
                    if (url.pathname === "/api/bots/lifecycle/preview") {
                        json(response, 200, lifecycle.preview(input));
                        return;
                    }
                    if (url.pathname === "/api/bots/lifecycle/execute") {
                        json(response, 202, lifecycle.execute(input));
                        return;
                    }
                }
                json(response, 404, { error: "Not found" });
                return;
            }
            if (url.pathname === "/api/finance/models" && request.method === "GET") {
                const botId = finance.connectedAssistantId();
                if (!botId)
                    throw new IdentityError(404, "金融助手尚未连接");
                const profile = store.get("SELECT version FROM bots WHERE id=?", botId);
                json(response, 200, { botId, version: profile?.version, selection: store.botModelSelection(botId), connections: store.connections() });
                return;
            }
            if (url.pathname === "/api/finance/channel") {
                if (options.isAdmin === false)
                    throw new IdentityError(403, "仅主工作区可以管理受管飞书通道");
                const appId = finance.config?.managedAppId;
                if (!appId || !store.get("SELECT connector_id FROM personal_feishu_apps WHERE app_id=?", appId) || session.user_id !== store.owner || finance.hasSession(String(session.id)))
                    throw new IdentityError(403, "仅受管飞书应用的工作区主人可以移交通道");
                if (request.method === "GET") {
                    json(response, 200, { ...await finance.channelOwnership(), reports: finance.reportStatus });
                    return;
                }
                if (request.method !== "POST")
                    throw new IdentityError(405, "请求方法无效");
                const input = await body(request), current = await finance.channelOwnership();
                if (current.version !== input.expectedVersion || input.appId !== appId)
                    throw new IdentityError(409, "应用或版本已变化");
                if (current.owner === "core" && input.owner === "paused")
                    await feishu.quiesceApp(appId);
                try {
                    const result = await finance.changeChannel(input.expectedVersion, input.owner);
                    if (result.owner === "core")
                        await feishu.resumeApp(appId);
                    json(response, 200, result);
                }
                catch (error) {
                    if ((await finance.channelOwnership()).owner === "core")
                        await feishu.resumeApp(appId);
                    throw error;
                }
                return;
            }
            if (url.pathname.startsWith("/api/connectors/") && session.user_id !== store.owner) {
                json(response, 403, { error: "此账号没有管理连接器的权限" });
                return;
            }
            if (url.pathname === "/api/connectors/oauth/status" && request.method === "GET") {
                json(response, 200, connectors.oauth.status(text(url.searchParams.get("id"), 100), String(session.id)));
                return;
            }
            if (isReadMethod && url.pathname.startsWith("/api/attachments/")) {
                const attachmentId = text(url.pathname.slice("/api/attachments/".length), 100);
                const attachment = files.authorize(attachmentId);
                const previewRequested = url.searchParams.get("preview") === "1";
                const isImage = previewRequested && ["image/png", "image/jpeg", "image/webp", "image/gif"].includes(String(attachment.mime));
                const isVideo = previewRequested && isVideoMime(String(attachment.mime));
                const isPreviewable = isImage || isVideo;
                // Revalidate against workspace and message authorization before reusing browser-stored bytes.
                const compact = isImage && attachment.mime !== "image/gif" && url.searchParams.get("compact") === "1";
                const etag = compact ? `"compact-v1-${attachment.id}"` : `"${attachment.id}"`;
                const cache = { "Cache-Control": "private, no-cache", "ETag": etag, "Vary": "Cookie, Authorization" };
                if (isPreviewable && !request.headers.range && request.headers["if-none-match"] === etag) {
                    response.writeHead(304, cache);
                    response.end();
                    return;
                }
                const disposition = (inline, name) => `${inline ? 'inline' : 'attachment'}; filename*=UTF-8''${encodeURIComponent(String(name))}`;
                if (request.method === "HEAD" && !previewRequested) {
                    response.writeHead(200, {
                        "Content-Type": "application/octet-stream", "Content-Length": Number(attachment.size),
                        "Content-Disposition": disposition(false, attachment.name), "X-Content-Type-Options": "nosniff", "Cache-Control": "no-store",
                    });
                    response.end();
                    return;
                }
                const { row, bytes } = await files.file(attachmentId);
                const payload = compact ? await compressImagePreview(bytes) : bytes;
                if (!await authenticate(token)) {
                    json(response, 401, { error: 'Unauthorized' });
                    return;
                }
                files.authorize(String(row.id));
                const mime = previewRequested ? chatImageMime(bytes, String(row.mime)) : String(row.mime);
                const previewImage = previewRequested && ['image/png', 'image/jpeg', 'image/webp', 'image/gif'].includes(mime);
                const previewVideo = previewRequested && isVideoMime(String(row.mime));
                const preview = previewImage || previewVideo;
                writeMediaBytes(payload, {
                    "Content-Type": compact ? "image/webp" : preview ? mime : "application/octet-stream",
                    "Content-Disposition": disposition(preview, row.name),
                    "X-Content-Type-Options": "nosniff",
                    ...(preview ? cache : { "Cache-Control": "no-store" }),
                }, previewVideo);
                return;
            }
            if (url.pathname === "/api/events") {
                const scope = url.searchParams.get("incremental") === "1" ? {
                    botId: optionalText(url.searchParams.get("bot"), 100),
                    conversationId: optionalText(url.searchParams.get("conversationId"), 100),
                } : undefined;
                const event = sync.event(Number(request.headers["last-event-id"] ?? url.searchParams.get("after") ?? 0));
                response.writeHead(200, { "Content-Type": "text/event-stream", "Cache-Control": "no-store", Connection: "keep-alive" });
                streams.set(response, token);
                if (scope)
                    incrementalStreams.set(response, scope);
                response.write(`id: ${event.cursor}\nevent: change\ndata: ${JSON.stringify(event)}\n\n`);
                response.once("close", () => { streams.delete(response); incrementalStreams.delete(response); });
                return;
            }
            if (request.method === "POST" && (url.pathname === "/api/client/push/register" || url.pathname === "/api/client/push/unregister")) {
                if (session.user_id !== store.owner || !session.client_name || !request.headers.authorization?.startsWith("Bearer ")
                    || request.headers["sec-fetch-site"] === "cross-site" || !request.headers["content-type"]?.startsWith("application/json")) {
                    throw new IdentityError(403, "仅限本人登录的客户端");
                }
                if (!push) {
                    json(response, 200, { enabled: false });
                    return;
                }
                const data = await body(request);
                if ((await authenticate(token))?.id !== session.id)
                    throw new IdentityError(401, "登录已失效");
                if (url.pathname.endsWith("/unregister"))
                    push.unregister(String(session.id));
                else
                    push.register(String(session.id), data);
                json(response, 200, { enabled: true });
                return;
            }
            if (url.pathname === "/api/external-bots/pair/status" && request.method === "GET") {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: "无权查看外部 Bot 状态" });
                    return;
                }
                json(response, 200, externalBots.pairingStatus(url.searchParams.get("code") ?? ""));
                return;
            }
            if (url.pathname === "/api/clients" && request.method === "GET") {
                const list = clients.list();
                const sessions = list.map(({ client_instance_hash: _instanceHash, ...rest }) => rest);
                json(response, 200, {
                    sessions,
                    currentSessionId: session.id,
                    maxSessions: MAX_ACTIVE_CLIENT_SESSIONS,
                    devices: gateway.managedDevices(list, String(session.id), cliHub.deviceWorkloads()),
                });
                return;
            }
            if (url.pathname === "/api/user/profile" && request.method === "GET") {
                if (session.user_id !== store.owner)
                    throw new IdentityError(403, "仅本人可查看账号资料");
                json(response, 200, store.userProfile());
                return;
            }
            if (url.pathname === "/api/memory/retrieval" && request.method === "GET") {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: "此账号没有读取记忆检索设置的权限" });
                    return;
                }
                json(response, 200, runtime.memory.retrieval.config.view());
                return;
            }
            if (url.pathname === "/api/memory/library" || url.pathname.startsWith("/api/memory/library/")) {
                if (session.user_id !== store.owner || finance.hasSession(String(session.id)))
                    throw new IdentityError(403, "此账号没有查看知识库的权限");
                if (mutating && (request.headers["sec-fetch-site"] === "cross-site" || !request.headers["content-type"]?.startsWith("application/json")))
                    throw new IdentityError(403, "请求来源无效");
                const data = request.method === "POST" ? await body(request) : {};
                if (mutating && (await authenticate(token))?.id !== session.id)
                    throw new IdentityError(401, "登录已失效");
                const path = url.pathname.slice("/api/memory/library/".length);
                if (path === "reminders") {
                    if (request.method === "GET") {
                        json(response, 200, reminders.view());
                        return;
                    }
                    if (request.method !== "POST")
                        throw new IdentityError(405, "请求方法无效");
                    const view = reminders.update(data);
                    changed();
                    json(response, 200, view);
                    return;
                }
                if (path === "shares") {
                    if (request.method === "GET") {
                        json(response, 200, documentShares(store, url.searchParams.get("documentId")));
                        return;
                    }
                    if (request.method !== "POST")
                        throw new IdentityError(405, "请求方法无效");
                    const shares = setDocumentShare(store, data, "app");
                    changed();
                    json(response, 200, shares);
                    return;
                }
                const written = await bookshelf.handleWrite(request.method ?? "GET", path, data);
                if (written !== undefined) {
                    changed();
                    json(response, 200, written);
                    return;
                }
                json(response, 200, bookshelf.handle(request.method ?? "GET", path, url.searchParams, data));
                return;
            }
            if (url.pathname === "/api/memory/items" || url.pathname.startsWith("/api/memory/items/") || url.pathname === "/api/memory/auto-context") {
                if (session.user_id !== store.owner || finance.hasSession(String(session.id)))
                    throw new IdentityError(403, "此账号没有管理记忆的权限");
                if (mutating && (request.headers["sec-fetch-site"] === "cross-site" || !request.headers["content-type"]?.startsWith("application/json")))
                    throw new IdentityError(403, "请求来源无效");
                const data = request.method === "POST" ? await body(request) : {};
                if (mutating && (await authenticate(token))?.id !== session.id)
                    throw new IdentityError(401, "登录已失效");
                if (url.pathname === "/api/memory/auto-context" && request.method === "POST") {
                    const mode = data.mode === "recall" || data.mode === "none" ? data.mode : "index";
                    const contextText = await nexagentMemory.autoContext(data.cwd, typeof data.prompt === "string" ? data.prompt : undefined, mode);
                    json(response, 200, { text: contextText });
                    return;
                }
                const sub = url.pathname === "/api/memory/items" ? "" : url.pathname.slice("/api/memory/items/".length);
                if (request.method === "GET" && sub === "") {
                    const rawProject = url.searchParams.get("project");
                    json(response, 200, {
                        items: runtime.memory.unified.list({
                            projectKey: rawProject === "all" ? null : rawProject,
                            allScopes: url.searchParams.get("all") === "1" || rawProject === "all",
                            projectOnly: url.searchParams.get("projectOnly") === "1",
                            limit: url.searchParams.get("limit") ? Number(url.searchParams.get("limit")) : 50,
                        }),
                    });
                    return;
                }
                if (request.method === "GET" && sub === "status") {
                    json(response, 200, runtime.memory.unified.status());
                    return;
                }
                if (request.method === "POST" && sub === "recall") {
                    const rawProject = typeof data.project === "string" ? data.project.trim() : undefined;
                    json(response, 200, await runtime.memory.unified.recall(text(data.query, 1000), {
                        projectKey: rawProject === "all" ? null : rawProject,
                        allScopes: data.all === true || rawProject === "all",
                        projectOnly: data.projectOnly === true,
                        includeKb: data.includeKb === true,
                        limit: typeof data.limit === "number" ? data.limit : 10,
                    }));
                    return;
                }
                if (request.method === "POST" && sub === "create") {
                    const sourceKind = typeof data.sourceKind === "string" && data.sourceKind.trim() ? data.sourceKind.trim().slice(0, 48) : "ui";
                    if (sourceKind === "session_auto" && !store.get("SELECT enabled FROM workspace_memory_settings WHERE id=1")?.enabled) {
                        json(response, 200, { created: false, skipped: "memory_disabled" });
                        return;
                    }
                    const rawExplicitProject = typeof data.project === "string" ? data.project.trim() : "";
                    if (rawExplicitProject.toLowerCase() === "all") {
                        json(response, 400, { error: "不能使用 project=all 创建记忆" });
                        return;
                    }
                    const normalizedProject = rawExplicitProject
                        ? normalizeProjectKey(rawExplicitProject)
                        : typeof data.cwd === "string" && data.cwd.trim()
                            ? (() => {
                                const p = projectOf(data.cwd);
                                return p === "未知项目" ? null : normalizeProjectKey(p, { fromPath: true });
                            })()
                            : null;
                    if (sourceKind === "session_auto" && data.scope !== "workspace" && !normalizedProject) {
                        json(response, 200, { created: false, skipped: "no_project" });
                        return;
                    }
                    const created = await runtime.memory.unified.create({
                        content: text(data.content, 10_000),
                        ...(typeof data.title === "string" ? { title: data.title } : {}),
                        ...(normalizedProject ? { projectKey: normalizedProject } : rawExplicitProject ? { projectKey: rawExplicitProject } : {}),
                        ...(typeof data.scope === "string" ? { scope: data.scope } : {}),
                        ...(typeof data.botId === "string" ? { botId: data.botId } : {}),
                        ...(typeof data.kind === "string" ? { kind: data.kind } : {}),
                        ...(Array.isArray(data.tags) ? { tags: data.tags.filter((v) => typeof v === "string") } : {}),
                        sourceKind,
                        actor: "owner",
                    });
                    changed();
                    json(response, 200, created);
                    return;
                }
                if (request.method === "POST" && sub === "update") {
                    const updated = await runtime.memory.unified.update({
                        id: text(data.id, 100),
                        ...(typeof data.title === "string" ? { title: data.title } : {}),
                        ...(typeof data.content === "string" ? { content: data.content } : {}),
                        ...(typeof data.expectedVersion === "number" ? { expectedVersion: data.expectedVersion } : {}),
                        supersede: data.supersede === true,
                        actor: "owner",
                    });
                    changed();
                    json(response, 200, updated);
                    return;
                }
                if (request.method === "POST" && sub === "delete") {
                    const deleted = runtime.memory.unified.delete(text(data.id, 100), typeof data.expectedVersion === "number" ? data.expectedVersion : undefined, "owner");
                    changed();
                    json(response, 200, deleted);
                    return;
                }
                if (request.method === "POST" && sub === "forget") {
                    const forgotten = runtime.memory.unified.forget(text(data.id, 100), typeof data.expectedVersion === "number" ? data.expectedVersion : undefined, "owner");
                    changed();
                    json(response, 200, forgotten);
                    return;
                }
                if (request.method === "POST" && sub === "embed") {
                    json(response, 200, await runtime.memory.unified.embedPending(typeof data.limit === "number" ? data.limit : 64));
                    return;
                }
                throw new IdentityError(404, "记忆接口不存在");
            }
            if (url.pathname === "/api/memory/core" && request.method === "GET") {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: "此账号没有读取核心记忆的权限" });
                    return;
                }
                json(response, 200, runtime.memory.core.view(text(url.searchParams.get("botId"), 100)));
                return;
            }
            if (url.pathname === "/api/memory/document" && request.method === "GET") {
                if (session.user_id !== store.owner || finance.hasSession(String(session.id))) {
                    json(response, 403, { error: "此账号没有读取记忆的权限" });
                    return;
                }
                const docId = text(url.searchParams.get("id"), 100);
                if (!docId) {
                    json(response, 400, { error: "缺少记忆 ID" });
                    return;
                }
                const rawFrom = url.searchParams.get("fromVersion");
                const parsedFrom = rawFrom !== null && rawFrom !== "" ? Number(rawFrom) : undefined;
                const fromVersion = parsedFrom !== undefined && Number.isSafeInteger(parsedFrom) && parsedFrom >= 0 ? parsedFrom : undefined;
                const item = runtime.memory.detail(docId, fromVersion);
                if (!item) {
                    json(response, 404, { error: "记忆不存在或已撤回" });
                    return;
                }
                json(response, 200, item);
                return;
            }
            if (url.pathname === "/api/cli-agents/file/raw" && isReadMethod) {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: "此账号没有使用 Agent 会话的权限" });
                    return;
                }
                const key = fileSessionKey(url.searchParams.get("key")), path = url.searchParams.get("path") ?? "";
                if (!key || !path || path.length > 4096) {
                    json(response, 400, { error: "参数不合法", code: "invalid" });
                    return;
                }
                const download = url.searchParams.get("download") === "1";
                if (!download) {
                    const localMedia = await cliRoutes.files.localMedia(String(session.id), key, path).catch(() => null);
                    if (localMedia) {
                        streamLocalMediaFile(localMedia.origin, localMedia.size, {
                            "Content-Type": localMedia.mime,
                            "Content-Disposition": `inline; filename*=UTF-8''${encodeURIComponent(localMedia.name)}`,
                            "Content-Security-Policy": "sandbox; default-src 'none'; media-src 'self'; style-src 'unsafe-inline'",
                            "X-Content-Type-Options": "nosniff",
                            "Cache-Control": "private, no-store",
                        });
                        return;
                    }
                }
                sendFileBytes(await cliRoutes.files.raw(String(session.id), key, path, download));
                return;
            }
            if (url.pathname.startsWith("/api/cli-agents") && !mutating) {
                const result = await cliRoutes.handle({ method: request.method ?? "GET", pathname: url.pathname, search: url.searchParams, sessionId: String(session.id), owner: session.user_id === store.owner });
                if (result) {
                    json(response, result.status, result.body);
                    return;
                }
            }
            if (url.pathname.startsWith("/api/secrets") || url.pathname.startsWith("/api/secret-requests/")) {
                if (session.user_id !== store.owner || finance.hasSession(String(session.id))) {
                    json(response, 403, { error: "此账号没有访问密钥的权限" });
                    return;
                }
                if (mutating && request.headers["sec-fetch-site"] === "cross-site") {
                    json(response, 403, { error: "无效的跨站请求" });
                    return;
                }
                const readOptionalSecretBody = async () => {
                    let size = 0;
                    const chunks = [];
                    for await (const raw of request) {
                        const buf = Buffer.from(raw);
                        size += buf.length;
                        if (size > 64_000)
                            throw new VaultError(413, "请求体过大");
                        chunks.push(buf);
                    }
                    const rawText = Buffer.concat(chunks).toString("utf8").trim();
                    if (!rawText)
                        return {};
                    let parsed;
                    try {
                        parsed = JSON.parse(rawText);
                    }
                    catch {
                        throw new VaultError(400, "请求格式无效");
                    }
                    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed))
                        throw new VaultError(400, "请求格式无效");
                    return parsed;
                };
                const deviceName = String(store.get("SELECT name FROM client_sessions WHERE session_id=?", session.id)?.name ?? "").trim() || undefined;
                const vaultSession = { sessionId: String(session.id), ...(deviceName ? { deviceName } : {}) };
                try {
                    if (url.pathname === "/api/secrets" && request.method === "GET") {
                        const query = url.searchParams.get("q") ?? url.searchParams.get("query") ?? undefined;
                        json(response, 200, { items: vault.list(query), deleted: vault.listDeleted() });
                        return;
                    }
                    const itemActionMatch = /^\/api\/secrets\/([^/]+)(?:\/(restore|reveal-ticket))?$/.exec(url.pathname);
                    if (itemActionMatch) {
                        const itemId = decodeURIComponent(itemActionMatch[1]);
                        const sub = itemActionMatch[2];
                        if (!sub && request.method === "GET") {
                            json(response, 200, vault.get(itemId));
                            return;
                        }
                        if (mutating && !await authenticate(token)) {
                            json(response, 401, { error: "登录已失效，请重新登录" });
                            return;
                        }
                        if (!sub && request.method === "PATCH") {
                            const payload = await readOptionalSecretBody();
                            const item = vault.patch(itemId, {
                                expectedVersion: payload.expectedVersion,
                                ...(payload.scene !== undefined ? { scene: payload.scene } : {}),
                                ...(payload.form !== undefined ? { form: payload.form } : {}),
                                ...(payload.values !== undefined ? { values: payload.values } : {}),
                            }, `user:${session.id}`);
                            json(response, 200, item);
                            return;
                        }
                        if (!sub && request.method === "DELETE") {
                            const payload = await readOptionalSecretBody();
                            const versionParam = url.searchParams.get("expectedVersion");
                            const expectedVersion = payload.expectedVersion !== undefined ? payload.expectedVersion : (versionParam !== null ? Number(versionParam) : undefined);
                            const item = vault.softDelete(itemId, expectedVersion, `user:${session.id}`);
                            json(response, 200, item);
                            return;
                        }
                        if (sub === "restore" && request.method === "POST") {
                            const payload = await readOptionalSecretBody();
                            const item = vault.restore(itemId, payload.expectedVersion, `user:${session.id}`);
                            json(response, 200, item);
                            return;
                        }
                        if (sub === "reveal-ticket" && request.method === "POST") {
                            const ticket = vault.ticket(itemId, vaultSession);
                            json(response, 200, ticket);
                            return;
                        }
                    }
                    const reqMatch = /^\/api\/secret-requests\/([^/]+)\/(submit|dismiss|reveal)$/.exec(url.pathname);
                    if (reqMatch && request.method === "POST") {
                        const rid = decodeURIComponent(reqMatch[1]);
                        const action = reqMatch[2];
                        const payload = await readOptionalSecretBody();
                        if (!await authenticate(token)) {
                            json(response, 401, { error: "登录已失效，请重新登录" });
                            return;
                        }
                        if (action === "submit") {
                            const submitted = vault.submit(rid, payload.values, vaultSession);
                            secretEventHook?.onSubmit(submitted);
                            void drainVaultWakeups();
                            json(response, 200, { ok: true, requestId: submitted.requestId, itemId: submitted.itemId, scene: submitted.scene, version: submitted.version });
                            return;
                        }
                        if (action === "dismiss") {
                            const dismissed = vault.dismiss(rid, vaultSession);
                            secretEventHook?.onDismiss(dismissed);
                            void drainVaultWakeups();
                            json(response, 200, { ok: true, requestId: dismissed.requestId });
                            return;
                        }
                        if (action === "reveal") {
                            const revealed = vault.revealOnce(rid, vaultSession);
                            secretEventHook?.onReveal(rid);
                            json(response, 200, revealed);
                            return;
                        }
                    }
                    json(response, 404, { error: "Not found" });
                    return;
                }
                catch (error) {
                    if (error instanceof VaultError) {
                        json(response, error.status, { error: error.message, ...(error.code ? { code: error.code } : {}) });
                        return;
                    }
                    json(response, 400, { error: "密钥操作失败" });
                    return;
                }
            }
            if (url.pathname.startsWith("/api/todos")) {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: "此账号没有管理待办的权限" });
                    return;
                }
                if (url.pathname === "/api/todos" && request.method === "GET") {
                    json(response, 200, { items: todos.list() });
                    return;
                }
            }
            if (url.pathname === "/api/wecom" && request.method === "GET") {
                json(response, 200, wecom.state());
                return;
            }
            if (url.pathname === "/api/feishu/destinations" && request.method === "GET") {
                json(response, 200, feishu.destinations());
                return;
            }
            if (url.pathname === "/api/feishu/subscriptions" && request.method === "GET") {
                json(response, 200, feishu.subscriptions());
                return;
            }
            if (url.pathname === "/api/feishu/deliveries" && request.method === "GET") {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: "仅主人可查看投递对账" });
                    return;
                }
                json(response, 200, { parts: feishu.deliveries() });
                return;
            }
            if (url.pathname === "/api/feishu/group-avatar" && request.method === "GET") {
                const image = await feishu.groupAvatar(Object.fromEntries(url.searchParams));
                if (!image) {
                    json(response, 404, { error: "群头像不可用" });
                    return;
                }
                if (!await authenticate(token)) {
                    json(response, 401, { error: "Unauthorized" });
                    return;
                }
                response.writeHead(200, { "Content-Type": image.mime, "Content-Length": image.bytes.length, "Cache-Control": "private, max-age=300", "X-Content-Type-Options": "nosniff", "Vary": "Cookie, Authorization" });
                response.end(image.bytes);
                return;
            }
            if (isReadMethod && url.pathname.startsWith("/api/bots/avatars/")) {
                const avatarId = customAvatarId(url.pathname);
                const avatar = avatarId ? store.customAvatar(avatarId) : undefined;
                if (!avatar) {
                    json(response, 404, { error: "头像不存在" });
                    return;
                }
                response.writeHead(200, {
                    "Content-Type": avatar.mime,
                    "Content-Length": avatar.bytes.length,
                    "Cache-Control": "private, max-age=31536000, immutable",
                    "X-Content-Type-Options": "nosniff",
                    "Vary": "Cookie, Authorization",
                });
                response.end(request.method === "HEAD" ? undefined : avatar.bytes);
                return;
            }
            if (url.pathname === "/api/feishu/groups" && request.method === "GET") {
                json(response, 200, await feishu.groups({ id: url.searchParams.get("id") ?? "" }));
                return;
            }
            if (url.pathname === "/api/feishu/stickers" && request.method === "GET") {
                json(response, 200, { stickers: feishu.stickers.list() });
                return;
            }
            if (isReadMethod && url.pathname === "/api/feishu/stickers/image") {
                const stickerId = text(url.searchParams.get("id"), 100);
                const image = feishu.stickers.getImage(stickerId);
                if (!image) {
                    json(response, 404, { error: "表情包图片不存在" });
                    return;
                }
                response.writeHead(200, { "Content-Type": image.mime, "Content-Length": image.bytes.length, "Cache-Control": "private, max-age=31536000, immutable", "X-Content-Type-Options": "nosniff", "Vary": "Cookie, Authorization" });
                response.end(request.method === "HEAD" ? undefined : image.bytes);
                return;
            }
            if (url.pathname === "/api/feishu/jev/defaults" && request.method === "GET") {
                json(response, 200, feishu.jevDefaults());
                return;
            }
            if (url.pathname === "/api/feishu/jev/decisions" && request.method === "GET") {
                json(response, 200, { decisions: feishu.jevDecisions({ id: url.searchParams.get("id") ?? "", chatId: url.searchParams.get("chat") ?? undefined, limit: url.searchParams.get("limit") ?? undefined }) });
                return;
            }
            if (url.pathname === "/api/feishu/accounts" && request.method === "GET") {
                json(response, 200, await feishuAccounts?.("list", {}) ?? []);
                return;
            }
            if (url.pathname === "/api/devices/binding" && request.method === "GET") {
                const deviceId = text(url.searchParams.get("id"), 100);
                const binding = gateway.bindingStatus(deviceId, { callerSessionId: String(session.id) });
                json(response, 200, binding ?? { deviceId, status: "not_found", credentialId: null, sessionId: null });
                return;
            }
            if (url.pathname === "/api/state") {
                const requested = url.searchParams.get("view");
                const view = requested === "summary" || requested === "workspace" ? requested : "full";
                json(response, 200, stateBody(session, view, requestOrigin, url.searchParams.get("page") ?? "", optionalText(url.searchParams.get("bot"), 100), optionalText(url.searchParams.get("conversationId"), 100), optionalText(url.searchParams.get("resources"), 40)));
                return;
            }
            if (url.pathname === "/api/agents/messages/destinations" && request.method === "GET") {
                if (session.user_id !== store.owner)
                    throw new IdentityError(403, "无权转发聊天记录");
                json(response, 200, { destinations: messageActions.destinations() });
                return;
            }
            if (url.pathname === "/api/agents/search" && request.method === "GET") {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: '此账号没有搜索会话的权限' });
                    return;
                }
                const result = agents.searchConversations(text(url.searchParams.get('q'), 200), url.searchParams.has('before') ? Number(url.searchParams.get('before')) : undefined);
                json(response, 200, { ...result, sync: sync.snapshot() });
                return;
            }
            if (url.pathname === '/api/finance/aliases' && request.method === 'GET') {
                json(response, 200, await stockHistory.list(String(session.id)));
                return;
            }
            if (url.pathname === '/api/finance/alias/context' && request.method === 'GET') {
                json(response, 200, await stockHistory.context(String(session.id), text(url.searchParams.get('sessionId'), 200)));
                return;
            }
            if (url.pathname === '/api/finance/alias' && request.method === 'GET') {
                const before = url.searchParams.has('before') ? Number(url.searchParams.get('before')) : undefined, after = url.searchParams.has('after') ? Number(url.searchParams.get('after')) : undefined;
                if (before !== undefined && (!Number.isSafeInteger(before) || before <= 0) || after !== undefined && (!Number.isSafeInteger(after) || after < 0 || before !== undefined))
                    throw new Error('历史消息位置无效');
                json(response, 200, await stockHistory.get(String(session.id), text(url.searchParams.get('sessionId'), 200), before, after));
                return;
            }
            if (url.pathname === '/api/agents/tasks' && request.method === 'GET') {
                json(response, 200, { tasks: agents.topicTasks(text(url.searchParams.get('bot'), 100), text(url.searchParams.get('conversationId'), 100)) });
                return;
            }
            if (url.pathname === '/api/agents/finance' && request.method === 'GET') {
                // Legacy clients call this even from ordinary chat. Discovery must never create an assistant.
                json(response, 200, { botId: finance.connectedAssistantId() ?? null });
                return;
            }
            if (url.pathname === '/api/agents/topics' && request.method === 'GET') {
                const botId = text(url.searchParams.get('bot'), 100);
                if (finance.connectedAssistantId() === botId)
                    stockHistory.schedule(String(session.id));
                json(response, 200, { topics: agents.topics(botId, url.searchParams.get("view") === "compact", optionalText(url.searchParams.get("conversationId"), 100) || undefined) });
                return;
            }
            if (url.pathname === "/api/agents/skills" && request.method === "GET") {
                json(response, 200, { skills: skillList().map(skill => ({ name: skill.id, description: skill.title })) });
                return;
            }
            if (url.pathname === "/api/agents/context" && request.method === "GET") {
                const botId = text(url.searchParams.get("bot"), 100);
                const topicId = url.searchParams.get("conversationId");
                json(response, 200, agents.contextUsage(botId, topicId ? text(topicId, 100) : undefined));
                return;
            }
            if (url.pathname === "/api/agents/messages" && request.method === "GET") {
                const botId = text(url.searchParams.get("bot"), 100), before = url.searchParams.has("before") ? Number(url.searchParams.get("before")) : undefined;
                if (before !== undefined && (!Number.isSafeInteger(before) || before <= 0))
                    throw new Error("消息位置无效");
                const after = url.searchParams.has("after") ? Number(url.searchParams.get("after")) : undefined;
                const windowed = url.searchParams.get("view") === "window";
                if (after !== undefined && (!Number.isSafeInteger(after) || after < 0 || before !== undefined))
                    throw new Error("消息位置无效");
                const around = url.searchParams.get('around');
                if (around && (before !== undefined || after !== undefined))
                    throw new Error('消息位置无效');
                const conversationId = url.searchParams.get('conversationId');
                if (conversationId && around)
                    throw new Error('话题内不支持 around');
                const at = Number(url.searchParams.get("at") || -1);
                if (windowed && (!Number.isSafeInteger(at) || at < 0 || (before === undefined && after === undefined && !around)))
                    throw new Error("需要消息时间戳游标");
                const limit = windowed ? 40 : undefined;
                // An initial page is bounded by wall time. Between pages the sequence is
                // authoritative so delayed imports with older timestamps are still delivered.
                const until = windowed && before === Number.MAX_SAFE_INTEGER ? at : undefined;
                const aroundId = around ? text(around, 100) : undefined;
                const rows = conversationId ? agents.topicMessages(botId, text(conversationId, 100), before, after, limit === undefined ? undefined : limit + 1, until) : aroundId ? agents.messagesAround(botId, aroundId) : after === undefined ? agents.messages(botId, before, limit === undefined ? undefined : limit + 1, until, windowed) : agents.messagesAfter(botId, after, limit === undefined ? undefined : limit + 1, windowed);
                const extra = limit !== undefined && !aroundId && rows.length > limit;
                const messages = extra ? (after === undefined ? rows.slice(1) : rows.slice(0, limit)) : rows;
                const aroundTarget = aroundId ? store.get("SELECT conversation_id FROM visible_agent_messages WHERE bot_id=? AND id=?", botId, aroundId) : undefined;
                const aroundConv = aroundTarget?.conversation_id == null ? null : String(aroundTarget.conversation_id);
                const aroundIsTopic = Boolean(aroundConv && store.get("SELECT 1 FROM agent_topics WHERE conversation_id=?", aroundConv));
                const streaming = [...runtime.workers.values()].flatMap(worker => {
                    const task = store.get("SELECT t.bot_id,t.conversation_id FROM tasks t JOIN agent_task_links l ON l.task_id=t.id WHERE t.id=? AND l.origin='owner'", worker.taskId);
                    if (task?.bot_id !== botId)
                        return [];
                    if (conversationId) {
                        if (task.conversation_id !== conversationId)
                            return [];
                    }
                    else if (aroundId) {
                        if (aroundIsTopic) {
                            if (task.conversation_id !== aroundConv)
                                return [];
                        }
                        else if (store.get("SELECT 1 FROM agent_topics WHERE conversation_id=?", task.conversation_id)) {
                            return [];
                        }
                    }
                    else if (windowed && store.get("SELECT 1 FROM agent_topics WHERE conversation_id=?", task.conversation_id)) {
                        return [];
                    }
                    return [{ taskId: worker.taskId, text: worker.streaming }];
                });
                json(response, 200, { sync: sync.snapshot(), messages, hasMore: after !== undefined && (windowed ? extra : messages.length === 200), ...(windowed && before !== undefined ? { hasOlder: extra } : {}), streaming });
                return;
            }
            if (url.pathname === "/api/routines/occurrence" && request.method === "GET") {
                json(response, 200, routines.occurrence(text(url.searchParams.get("id"), 256)));
                return;
            }
            if (url.pathname === "/api/jobs/history" && request.method === "GET") {
                json(response, 200, jobs.archive.page(text(url.searchParams.get("botId"), 100), {
                    scope: "history", offset: url.searchParams.get("offset"), limit: url.searchParams.get("limit"),
                }));
                return;
            }
            if (url.pathname === "/api/jobs/detail" && request.method === "GET") {
                json(response, 200, jobs.detail(text(url.searchParams.get("id"), 100)));
                return;
            }
            if (url.pathname === "/api/messages" && request.method === "GET") {
                const conv = text(url.searchParams.get("conversation"), 100);
                if (!store.get("SELECT 1 FROM conversations WHERE id=? AND status!='deleted' AND bot_id NOT IN (SELECT id FROM bots WHERE status='deleted')", conv) || store.get("SELECT 1 FROM tasks t JOIN group_task_origins o ON o.task_id=t.id WHERE t.conversation_id=? AND o.execution=1", conv))
                    throw new IdentityError(404, "会话不存在");
                json(response, 200, { messages: store.all("SELECT * FROM transcript WHERE conversation_id=? ORDER BY created_at,rowid", conv).map(publicMessage), streaming: [...runtime.workers.values()].filter((w) => store.get("SELECT conversation_id FROM tasks WHERE id=?", w.taskId)?.conversation_id === conv).map((w) => ({ taskId: w.taskId, text: w.streaming })) });
                return;
            }
            const loadPreviewAttachment = async (bot, attachmentId, hasPath, raw) => {
                if (hasPath)
                    throw new IdentityError(400, "请指定一个文件");
                const botId = text(bot, 100), id = text(attachmentId, 100);
                const source = await previewAttachment(files, botId, id, raw);
                if (!await authenticate(token))
                    throw new IdentityError(401, "登录已失效");
                files.authorize(id, botId);
                return source;
            };
            if (isReadMethod && url.pathname === "/api/preview/raw") {
                if (!targetBot || !store.get("SELECT 1 FROM bots WHERE id=? AND status!='deleted'", targetBot))
                    throw new IdentityError(404, "助手不存在");
                const download = url.searchParams.get("download") === "1";
                if (!url.searchParams.has("attachmentId")) {
                    const media = sharedFileMedia(node.config?.root, text(url.searchParams.get("path"), 1024));
                    if (media.kind === "video" || media.kind === "audio") {
                        const inline = !download;
                        streamLocalMediaFile(media.origin, media.size, {
                            "Content-Type": inline ? fileMime(media.name) : "application/octet-stream",
                            "Content-Disposition": `${inline ? "inline" : "attachment"}; filename*=UTF-8''${encodeURIComponent(media.name)}`,
                            "Content-Security-Policy": "sandbox; default-src 'none'; style-src 'unsafe-inline'", "X-Content-Type-Options": "nosniff",
                            "Cache-Control": "private, no-store",
                        });
                        return;
                    }
                }
                const { name, bytes } = url.searchParams.has("attachmentId")
                    ? await loadPreviewAttachment(targetBot, url.searchParams.get("attachmentId"), url.searchParams.has("path"), true)
                    : sharedFileBytes(node.config?.root, text(url.searchParams.get("path"), 1024));
                const kind = fileKind(name);
                const inline = !download && (kind === "image" || kind === "audio" || kind === "video");
                writeMediaBytes(bytes, {
                    "Content-Type": inline ? fileMime(name) : "application/octet-stream",
                    "Content-Disposition": `${inline ? "inline" : "attachment"}; filename*=UTF-8''${encodeURIComponent(name)}`,
                    "Content-Security-Policy": "sandbox; default-src 'none'; style-src 'unsafe-inline'", "X-Content-Type-Options": "nosniff",
                    "Cache-Control": "private, no-store",
                }, inline && kind !== "image");
                return;
            }
            if (url.pathname === "/api/preview" && request.method === "GET") {
                if (url.searchParams.has("callId")) {
                    const callId = text(url.searchParams.get("callId"), 100);
                    const call = store.get("SELECT id,task_id,bot_id,tool_name,target_kind,target_id,arguments_json,result_json,status,created_at FROM tool_calls WHERE id=? AND retention_stage<2 AND bot_id NOT IN (SELECT id FROM bots WHERE status='deleted')", callId);
                    if (!call || groups.isExecution(String(call.task_id)) || store.get("SELECT task_id FROM memory_forgotten_tasks WHERE task_id=?", call.task_id))
                        throw new Error("操作记录不存在或已遗忘");
                    let resultPreview = "";
                    let previewImages;
                    if (call.status === "failed") {
                        resultPreview = publicToolFailure(String(call.result_json ?? ""));
                    }
                    else if (call.result_json) {
                        try {
                            const parsed = JSON.parse(String(call.result_json));
                            const { images, ...rest } = (parsed && typeof parsed === "object" ? parsed : { value: parsed });
                            if ((call.tool_name === "device.computer" || call.tool_name === "device.phone") && Array.isArray(images)) {
                                const imgs = images
                                    .filter(isScreenImage)
                                    .slice(0, 1)
                                    .map((img) => ({ mimeType: img.mimeType, data: img.data }));
                                if (imgs.length)
                                    previewImages = imgs;
                            }
                            resultPreview = JSON.stringify(rest, null, 2);
                        }
                        catch {
                            resultPreview = String(call.result_json);
                        }
                    }
                    json(response, 200, { kind: "tool", id: call.id, title: call.tool_name, status: call.status, arguments: call.arguments_json, content: resultPreview.slice(0, 24_000), ...(previewImages ? { images: previewImages } : {}), createdAt: call.created_at });
                    return;
                }
                const source = url.searchParams.has("attachmentId")
                    ? await loadPreviewAttachment(targetBot, url.searchParams.get("attachmentId"), url.searchParams.has("path"), false)
                    : text(url.searchParams.get("path"), 1024);
                json(response, 200, filePreview(store, node.config?.root, source, targetBot));
                return;
            }
            if ((url.pathname === "/api/cli-agents/attach" || url.pathname === "/api/cli-agents/images") && request.method === "POST") {
                // the file itself is the body, not JSON: read it here, bounded, before the JSON reader could
                if (request.headers["sec-fetch-site"] === "cross-site") {
                    json(response, 403, { error: "Invalid request" });
                    return;
                }
                const isMediaRoute = url.pathname === "/api/cli-agents/images";
                const bytes = await readCliAttachment(request, request.headers["content-length"], isMediaRoute ? videoAttachmentLimit : CLI_ATTACH_MAX_BYTES);
                if (!bytes) {
                    json(response, 413, { error: isMediaRoute ? "视频不能超过 25 MB" : "附件不能超过 8 MB", code: "too_large" });
                    return;
                }
                if (!await authenticate(token))
                    throw new IdentityError(401, "登录已失效，请重新登录");
                const uploadKey = isMediaRoute ? parseCliKey(url.searchParams.get("key")) : null;
                const result = await cliRoutes.handle({
                    method: "POST",
                    pathname: url.pathname,
                    search: url.searchParams,
                    sessionId: String(session.id),
                    owner: session.user_id === store.owner,
                    bytes,
                    imageOrigin: uploadKey ? deviceImageOrigin(uploadKey.deviceId, options.publicOrigin ?? requestOrigin) : (options.publicOrigin ?? requestOrigin),
                });
                if (result) {
                    json(response, result.status, result.body);
                    return;
                }
            }
            if (!mutating) {
                json(response, 404, { error: "Not found" });
                return;
            }
            const data = await body(request);
            if (!await authenticate(token))
                throw new IdentityError(401, "登录已失效，请重新登录");
            if (typeof data.botId === "string" && store.get("SELECT 1 FROM bots WHERE id=? AND status='deleted'", data.botId))
                throw new IdentityError(404, "助手不存在");
            if (url.pathname === "/api/clients/invite") {
                if (identity)
                    throw new IdentityError(410, "请在其他设备使用同一账号登录");
                json(response, 200, clients.invite(data.name));
                changed();
                return;
            }
            if (url.pathname === "/api/clients/revoke") {
                const sessionId = text(data.sessionId, 100);
                await revokeClient(sessionId);
                cliStream.closeSession(sessionId);
                computerPreview.closeSession(sessionId);
                dictation.closeSession(sessionId);
                cliRoutes.files.closeSession(sessionId);
                changed();
                json(response, 200, { ok: true });
                return;
            }
            if (request.method === "POST" && (url.pathname === "/api/preview/annotations" || url.pathname === "/api/preview/annotations/delete")) {
                const source = data.attachmentId !== undefined ? await loadPreviewAttachment(data.botId, data.attachmentId, data.path !== undefined, false) : undefined;
                json(response, 200, changeFileAnnotation(store, node.config?.root, data, url.pathname.endsWith("/delete"), source));
                return;
            }
            if (url.pathname.startsWith("/api/groups/") && request.method === "POST") {
                if (session.user_id !== store.owner || finance.hasSession(String(session.id)))
                    throw new IdentityError(403, "群聊不属于此账号");
                json(response, 200, await groups.handle(url.pathname.slice("/api/groups/".length), data, { session: String(session.id) }));
                return;
            }
            if (url.pathname === "/api/client/logout") {
                connectors.oauth.cancelSession(String(session.id));
                cliStream.closeSession(String(session.id));
                computerPreview.closeSession(String(session.id));
                dictation.closeSession(String(session.id));
                cliRoutes.files.closeSession(String(session.id));
                if (session.id !== store.session)
                    await revokeClient(String(session.id));
                response.setHeader("Set-Cookie", "nex=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0");
                changed();
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/connectors/oauth/start") {
                if (data.provider !== "gmail" && data.provider !== "github")
                    throw new Error("不支持此连接器");
                json(response, 200, await connectors.oauth.begin(data, requestOrigin, String(session.id), async () => { const current = await authenticate(token); if (!current || current.id !== session.id || current.user_id !== store.owner)
                    throw new IdentityError(401, "登录已失效"); }));
                return;
            }
            if (url.pathname === "/api/connectors/oauth/cancel") {
                json(response, 200, connectors.oauth.cancel(text(data.id, 100), String(session.id)));
                return;
            }
            if (url.pathname === "/api/connectors/save") {
                if (store.restrictPrivateNetwork) {
                    await connectors.verifySaveUrl(data);
                    if (!await authenticate(token))
                        throw new IdentityError(401, "登录已失效，请重新登录");
                }
                json(response, 200, connectors.save(data));
                return;
            }
            if (url.pathname === "/api/connectors/test") {
                const authorize = async () => { if (!await authenticate(token))
                    throw new IdentityError(401, "登录已失效"); };
                const result = finance.handles({ connectorId: data.id })
                    ? await finance.testConnector(String(data.id), data.version, authorize)
                    : await connectors.test(data, authorize);
                changed();
                json(response, 200, result);
                return;
            }
            // Per-bot connector grants were retired; older clients still POST here, so acknowledge without side effects.
            if (url.pathname === "/api/connectors/grant") {
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/connectors/toggle") {
                json(response, 200, connectors.toggle(data));
                return;
            }
            if (url.pathname === "/api/connectors/delete") {
                json(response, 200, await connectors.remove(data));
                return;
            }
            if (url.pathname === "/api/connector-monitors/list") {
                json(response, 200, { monitors: monitors.list() });
                return;
            }
            if (url.pathname === "/api/connector-monitors/save") {
                json(response, 200, monitors.save(data));
                return;
            }
            if (url.pathname === "/api/connector-monitors/toggle") {
                json(response, 200, monitors.toggle(data));
                return;
            }
            if (url.pathname === "/api/connector-monitors/delete") {
                json(response, 200, monitors.delete(data));
                return;
            }
            if (url.pathname === "/api/feishu/subscriptions") {
                json(response, 200, feishu.updateSubscription(data));
                return;
            }
            if (url.pathname === "/api/feishu/deliveries/reconcile") {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: "仅主人可处理投递对账" });
                    return;
                }
                json(response, 200, await feishu.reconcileDelivery(data, String(session.user_id), async () => {
                    const current = await authenticate(token);
                    if (!current || current.user_id !== store.owner)
                        throw new IdentityError(401, "登录已失效，请重新登录");
                }));
                return;
            }
            if (["/api/feishu/accounts/bind", "/api/feishu/accounts/unbind", "/api/feishu/accounts/claim"].includes(url.pathname)) {
                if (!feishuAccounts)
                    throw new Error("账号路由未启用");
                json(response, 200, await feishuAccounts(url.pathname.split("/").at(-1), data));
                return;
            }
            if (url.pathname === "/api/feishu/register/start") {
                json(response, 200, feishu.startRegister(data));
                return;
            }
            if (url.pathname === "/api/feishu/register/cancel") {
                feishu.cancelRegister();
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/wecom/save") {
                json(response, 200, wecom.save(data));
                return;
            }
            if (url.pathname === "/api/wecom/bind/start") {
                json(response, 200, wecom.bindStart(data));
                return;
            }
            if (url.pathname === "/api/wecom/toggle") {
                json(response, 200, wecom.toggle(data));
                return;
            }
            if (url.pathname === "/api/wecom/delete") {
                json(response, 200, wecom.remove(data));
                return;
            }
            if (url.pathname === "/api/feishu/save") {
                json(response, 200, feishu.save(data));
                return;
            }
            if (url.pathname === "/api/feishu/bind/start") {
                json(response, 200, feishu.bindStart(data));
                return;
            }
            if (url.pathname === "/api/feishu/user-auth/start") {
                json(response, 200, feishu.startUserAuth(data));
                return;
            }
            if (url.pathname === "/api/feishu/user-auth/cancel") {
                feishu.cancelUserAuth();
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/feishu/receiver") {
                json(response, 200, feishu.changeReceiver(data));
                return;
            }
            if (url.pathname === "/api/feishu/groups/save") {
                json(response, 200, feishu.saveGroup(data));
                return;
            }
            if (url.pathname === "/api/feishu/jev/defaults") {
                json(response, 200, feishu.saveJevDefaults(data));
                return;
            }
            if (url.pathname === "/api/feishu/stickers/create") {
                const created = feishu.stickers.create({
                    name: String(data.name ?? ""),
                    tags: data.tags,
                    usageHint: typeof data.usageHint === "string" ? data.usageHint : "",
                    dataBase64: typeof data.data === "string" ? data.data : undefined,
                    stickerFileKey: typeof data.stickerFileKey === "string" ? data.stickerFileKey : undefined,
                    appId: typeof data.appId === "string" ? data.appId : undefined,
                });
                changed();
                json(response, 200, created);
                return;
            }
            if (url.pathname === "/api/feishu/stickers/update") {
                const updated = feishu.stickers.update(String(data.id ?? ""), { name: data.name, tags: data.tags, usageHint: data.usageHint });
                changed();
                json(response, 200, { sticker: updated });
                return;
            }
            if (url.pathname === "/api/feishu/stickers/delete") {
                const result = feishu.stickers.remove(String(data.id ?? ""));
                changed();
                json(response, 200, result);
                return;
            }
            if (url.pathname === "/api/feishu/stickers/import") {
                const items = Array.isArray(data.items) ? data.items : [];
                let createdCount = 0, existingCount = 0;
                const results = [];
                for (const rawItem of items.slice(0, 100)) {
                    const item = rawItem && typeof rawItem === "object" ? rawItem : {};
                    const res = feishu.stickers.create({
                        name: String(item.name ?? ""),
                        tags: item.tags,
                        usageHint: typeof item.usageHint === "string" ? item.usageHint : typeof item.usage === "string" ? item.usage : "",
                        dataBase64: typeof item.data === "string" ? item.data : typeof item.imageBase64 === "string" ? item.imageBase64 : undefined,
                        stickerFileKey: typeof item.stickerFileKey === "string" ? item.stickerFileKey : typeof item.fileKey === "string" ? item.fileKey : undefined,
                        appId: typeof item.appId === "string" ? item.appId : typeof data.appId === "string" ? data.appId : undefined,
                    });
                    if (res.created)
                        createdCount++;
                    else
                        existingCount++;
                    results.push(res.sticker);
                }
                changed();
                json(response, 200, { created: createdCount, existing: existingCount, stickers: results });
                return;
            }
            if (url.pathname === "/api/feishu/toggle") {
                json(response, 200, await feishu.toggle(data));
                return;
            }
            if (url.pathname === "/api/feishu/delete") {
                json(response, 200, await feishu.remove(data));
                return;
            }
            if (url.pathname === "/api/models/images") {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: '此账号没有修改模型选择的权限' });
                    return;
                }
                const result = store.saveImageModelSelection(data);
                changed();
                json(response, 200, result);
                return;
            }
            if (url.pathname === '/api/image-models/save' || url.pathname === '/api/image-models/delete') {
                json(response, 410, { error: '请刷新页面，从现有模型列表选择生图模型' });
                return;
            }
            if (url.pathname === "/api/attachments") {
                const file = files.upload(data, String(session.id));
                await files.persist(file.id);
                if (!await authenticate(token)) {
                    json(response, 401, { error: "Unauthorized" });
                    return;
                }
                json(response, 200, file);
                return;
            }
            if (url.pathname === "/api/attachments/archive") {
                const result = await archiveUploads.upload(data, String(session.id));
                if (!await authenticate(token))
                    throw new IdentityError(401, "登录已失效，请重新登录");
                json(response, 200, result);
                return;
            }
            if (url.pathname === '/api/finance/alias') {
                json(response, 202, await stockHistory.send(String(session.id), data));
                return;
            }
            if (url.pathname === '/api/finance/alias/compact') {
                json(response, 200, await stockHistory.compact(String(session.id), text(data.sessionId, 200)));
                return;
            }
            if (url.pathname === '/api/finance/alias/delete') {
                json(response, 200, await stockHistory.remove(String(session.id), text(data.sessionId, 200)));
                return;
            }
            const messageAction = url.pathname.match(/^\/api\/agents\/messages\/(delete|export|forward)$/)?.[1];
            if (messageAction === 'delete' || messageAction === 'export' || messageAction === 'forward') {
                if (session.user_id !== store.owner)
                    throw new IdentityError(403, "无权操作聊天记录");
                const result = await messageActions.apply(messageAction, data, String(session.id), async () => {
                    if ((await authenticate(token))?.user_id !== store.owner)
                        throw new IdentityError(401, "登录已失效");
                });
                if (messageAction !== 'export')
                    changed();
                json(response, messageAction === 'delete' ? 202 : 200, result);
                return;
            }
            if (url.pathname === "/api/agents/input") {
                const botId = text(data.botId, 100), clientId = text(data.clientId, 200), attachments = data.attachments ?? [];
                if (data.newConversation !== undefined && typeof data.newConversation !== 'boolean' || data.conversationId !== undefined && typeof data.conversationId !== 'string' || data.sourceContext !== undefined && (!data.sourceContext || typeof data.sourceContext !== 'object' || Array.isArray(data.sourceContext)))
                    throw new Error('话题参数无效');
                if (data.askAction !== undefined || data.askId !== undefined) {
                    if ((data.askAction !== "discuss" && data.askAction !== "skip") || data.newConversation || data.conversationId !== undefined || !Array.isArray(attachments) || attachments.length)
                        throw new Error("提问选项无效");
                    const result = agents.answerAsk(botId, text(data.askId, 100), data.askAction, clientId, String(session.id));
                    json(response, 202, result);
                    return;
                }
                const links = files.references(botId, attachments, String(session.id));
                const content = text(`${typeof data.text === "string" ? data.text.trim() : ""}${links ? "\n\n" + links : ""}`);
                const result = store.transaction(() => { const sent = agents.send(botId, content, clientId, String(session.id), { ...(data.newConversation === true ? { newConversation: true } : {}), ...(typeof data.conversationId === "string" ? { conversationId: data.conversationId } : {}), ...(data.sourceContext && typeof data.sourceContext === "object" && !Array.isArray(data.sourceContext) ? { sourceContext: data.sourceContext } : {}), ...(data.audience ? { audience: data.audience } : {}) }); files.bind(attachments, botId, clientId); return sent; });
                json(response, 202, result);
                return;
            }
            if (url.pathname === "/api/jobs/archive" || url.pathname === "/api/jobs/restore") {
                const receipt = jobs.archive.change(text(data.botId, 100), url.pathname.endsWith("/archive") ? "archive" : "restore", data, "manual", text(data.clientId, 100));
                if (receipt.changed.length)
                    changed();
                json(response, 200, receipt);
                return;
            }
            if (url.pathname === "/api/jobs/input") {
                const expected = data.taskId == null ? undefined : { taskId: text(data.taskId, 100), version: Number(data.version) };
                json(response, 202, jobs.input(text(data.jobId, 100), text(data.text), text(data.clientId, 100), "direct", String(session.id), false, expected));
                return;
            }
            if (url.pathname === "/api/jobs/stop") {
                const jobId = text(data.jobId, 100);
                if (data.taskId != null) {
                    const current = jobs.archive.get(jobId);
                    if (current.taskId !== data.taskId || current.version !== data.version || !current.canStop)
                        throw new Error("后台任务已变化，请刷新后再试");
                }
                json(response, 200, jobs.stop(jobId));
                return;
            }
            if (url.pathname === '/api/agents/delete-topic') {
                const result = stockHistory.removeTopic(text(data.botId, 100), text(data.conversationId, 100));
                changed();
                json(response, 200, result);
                return;
            }
            if (url.pathname === '/api/agents/retry') {
                json(response, 202, agents.retryTopic(text(data.botId, 100), text(data.conversationId, 100), text(data.taskId, 100), text(data.clientId, 200), String(session.id)));
                return;
            }
            if (url.pathname === '/api/agents/edit') {
                json(response, 202, agents.editTopic(text(data.botId, 100), text(data.conversationId, 100), text(data.messageId, 100), text(data.text), text(data.clientId, 200), String(session.id)));
                return;
            }
            if (url.pathname === '/api/agents/cancel') {
                json(response, 200, typeof data.messageId === 'string' ? agents.cancelMessage(text(data.botId, 100), text(data.conversationId, 100), text(data.messageId, 100)) : agents.cancelTopic(text(data.botId, 100), text(data.conversationId, 100)));
                return;
            }
            if (url.pathname === "/api/agents/stop-all") {
                json(response, 200, agents.stopAll(text(data.botId, 100)));
                return;
            }
            if (url.pathname === "/api/agents/read") {
                agents.read(text(data.botId, 100), Number(data.seq), typeof data.conversationId === "string" ? text(data.conversationId, 100) : undefined);
                changed();
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/agents/topic") {
                json(response, 200, agents.newTopic(text(data.botId, 100)));
                return;
            }
            if (url.pathname === "/api/agents/messages/image/delete") {
                const result = await files.deleteMessageImage(text(data.botId, 100), text(data.messageId, 100), text(data.attachmentId, 100));
                changed();
                json(response, 200, result);
                return;
            }
            if (url.pathname.startsWith("/api/cli-agents")) {
                const uploadKey = url.pathname === "/api/cli-agents/uploads/complete" ? parseCliKey(data.key) : null;
                const result = await cliRoutes.handle({
                    method: request.method ?? "POST", pathname: url.pathname, search: url.searchParams,
                    sessionId: String(session.id), owner: session.user_id === store.owner, data,
                    ...(uploadKey ? { imageOrigin: deviceImageOrigin(uploadKey.deviceId, options.publicOrigin ?? requestOrigin) } : {}),
                });
                if (result) {
                    json(response, result.status, result.body);
                    return;
                }
            }
            if (url.pathname === "/api/todos/save") {
                json(response, 200, todos.save(data));
                return;
            }
            if (url.pathname === "/api/todos/action") {
                json(response, 200, todos.action(data, String(session.id)));
                return;
            }
            if (url.pathname === "/api/todos/daily-panel" && request.method === "POST") {
                json(response, 200, todos.setDailyPanel(data.action));
                return;
            }
            if (url.pathname === "/api/routines") {
                json(response, 200, routines.save(data));
                return;
            }
            if (url.pathname === "/api/routines/toggle") {
                if (typeof data.enabled !== "boolean")
                    throw new Error("启用状态无效");
                routines.toggle(text(data.id, 100), Number(data.version), data.enabled);
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/routines/run") {
                routines.runNow(text(data.id, 100), text(data.clientId, 100));
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/routines/delete") {
                routines.remove(text(data.id, 100), Number(data.version));
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/models/limits" || url.pathname === "/api/models/limits/refresh") {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: "此账号没有读取模型配置的权限" });
                    return;
                }
                const scope = modelLimitScope(data);
                const refresh = url.pathname.endsWith("/refresh") ? await store.modelLimits.catalog.refresh({ force: data.force === true }) : undefined;
                if (!await authenticate(token))
                    throw new IdentityError(401, "登录已失效，请重新登录");
                const automatic = store.modelLimits.resolve(scope, { contextWindow: null, maxOutputTokens: null, contextBudget: null });
                json(response, 200, { ...store.modelLimitSettings(scope), automatic, refresh });
                return;
            }
            if (url.pathname === "/api/models/visibility") {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: "此账号没有修改模型配置的权限" });
                    return;
                }
                const result = store.saveModelVisibility(data);
                cliHub.summaryConnectionChanged(data.connectionId);
                changed();
                json(response, 200, result);
                return;
            }
            if (url.pathname.startsWith("/api/connections/")) {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: "此账号没有修改模型配置的权限" });
                    return;
                }
                if (url.pathname === "/api/connections/save") {
                    if (store.restrictPrivateNetwork) {
                        const ep = connectionEndpoint(data.endpoint, { allowPrivate: false });
                        await assertPublicUrl(ep, modelNetOptions);
                        if (!await authenticate(token))
                            throw new IdentityError(401, "登录已失效，请重新登录");
                    }
                    if (data.id)
                        protectRunningConnection(store.connection(text(data.id, 100)), data);
                    const connectionId = store.saveConnection(data);
                    cliHub.summaryConnectionChanged(connectionId);
                    changed();
                    json(response, 200, { id: connectionId });
                    return;
                }
                if (url.pathname === "/api/connections/default") {
                    store.setDefaultConnection(data);
                    changed();
                    json(response, 200, { ok: true });
                    return;
                }
                if (url.pathname === "/api/connections/remove") {
                    protectRunningConnection(store.connection(text(data.id, 100)));
                    store.removeConnection(data);
                    cliHub.summaryConnectionChanged(data.id);
                    changed();
                    json(response, 200, { ok: true });
                    return;
                }
                if (url.pathname === "/api/connections/model") {
                    const options = store.saveModelOptions(data);
                    changed();
                    json(response, 200, options);
                    return;
                }
            }
            if (url.pathname === "/api/models/list") {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: "此账号没有读取模型列表的权限" });
                    return;
                }
                // With connectionId: that provider's saved key and address (a typed key still wins); otherwise the legacy form.
                const saved = data.connectionId === undefined ? (store.config()?.configured ? store.modelConfig() : undefined) : store.connectionSecret(text(data.connectionId, 100));
                if (data.connectionId !== undefined && !saved && !(typeof data.apiKey === "string" && data.apiKey.trim()))
                    throw new Error("请先填写这个供应商的 API Key");
                const connection = data.connectionId === undefined ? undefined : store.connection(text(data.connectionId, 100));
                const settings = catalogSettings(connection && data.endpoint === undefined ? { provider: connection.provider_id, endpoint: connection.endpoint, apiKey: data.apiKey } : data, saved, { allowPrivate: !store.restrictPrivateNetwork });
                const catalogFetch = store.restrictPrivateNetwork ? createPublicFetch(modelNetOptions) : fetch;
                const result = await fetchModelCatalog(settings, catalogFetch, { allowPrivate: !store.restrictPrivateNetwork });
                store.saveModelNames(settings.provider, settings.endpoint, result.models, result.names ?? {}, !result.hasMore);
                if (!await authenticate(token))
                    throw new IdentityError(401, "登录已失效，请重新登录");
                json(response, 200, result);
                return;
            }
            if (url.pathname === "/api/config") {
                if (store.restrictPrivateNetwork) {
                    const ep = connectionEndpoint(data.endpoint, { allowPrivate: false });
                    await assertPublicUrl(ep, modelNetOptions);
                    if (!await authenticate(token))
                        throw new IdentityError(401, "登录已失效，请重新登录");
                }
                protectRunningConnection(store.defaultConnection(), data);
                store.saveConfig(data);
                cliHub.summaryConnectionChanged();
                changed();
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/external-bots/pair/start") {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: "此账号没有接入外部 Bot 的权限" });
                    return;
                }
                json(response, 200, externalBots.startPairing(data, options.publicOrigin ?? requestOrigin));
                return;
            }
            if (url.pathname === "/api/external-bots/wake") {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: "无权唤醒设备" });
                    return;
                }
                const deviceId = optionalText(data.deviceId, 100);
                const botId = optionalText(data.botId, 100);
                if (deviceId) {
                    const waitOnlineMs = typeof data.waitOnlineMs === "number" && Number.isFinite(data.waitOnlineMs) ? Math.min(60_000, Math.max(0, data.waitOnlineMs)) : 0;
                    json(response, 200, await externalBots.wakeDevice(deviceId, { waitOnlineMs, force: true }));
                    return;
                }
                if (botId) {
                    json(response, 200, await externalBots.sendWebhook(botId, { mode: "chat", chatId: "dm", botId }));
                    return;
                }
                throw new Error("请指定 deviceId 或 botId");
            }
            if (url.pathname === "/api/external-bots/sleep") {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: "无权休眠设备" });
                    return;
                }
                json(response, 200, externalBots.requestDeviceSleep(text(data.deviceId, 100)));
                return;
            }
            if (url.pathname === "/api/external-bots/remove") {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: "无权删除外部 Bot" });
                    return;
                }
                const botId = text(data.botId, 100);
                if (!store.isExternalBot(botId))
                    throw new IdentityError(404, "外部 Bot 不存在");
                const { previewId } = lifecycle.preview({ botId, action: "delete" });
                lifecycle.execute({ requestId: id(), previewId });
                json(response, 200, { ok: true });
                return;
            }
            // 0.9.94 clients may still send `main: true`; there is no main Agent any more, so it is ignored.
            if (url.pathname === "/api/bots") {
                const botId = store.createBot(text(data.name, 80), data.instructions, data.appearance);
                agents.ensure(botId);
                changed();
                json(response, 200, { id: botId });
                return;
            }
            if (url.pathname === "/api/bots/dispatches/cancel" || url.pathname === "/api/bots/dispatches/accept") {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: "此账号没有管理 Agent 关联的权限" });
                    return;
                }
                const result = url.pathname.endsWith("/accept")
                    ? botLinks.acceptDispatch(text(data.id, 128))
                    : botLinks.cancelDispatch({ id: data.id, key: data.key });
                cliAttention.flush();
                json(response, 200, { ok: true, ...result });
                return;
            }
            if (url.pathname === "/api/bots/update") {
                agents.updateProfile(data);
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/user/avatar") {
                if (request.method !== "POST" || session.user_id !== store.owner)
                    throw new IdentityError(403, "仅本人可更换账号头像");
                const avatar = store.updateUserAvatar(data);
                changed();
                json(response, 200, avatar);
                return;
            }
            if (url.pathname === "/api/user/nickname") {
                if (request.method !== "POST" || session.user_id !== store.owner)
                    throw new IdentityError(403, "仅本人可修改账号昵称");
                const profile = store.updateUserNickname(data);
                changed();
                json(response, 200, profile);
                return;
            }
            if (url.pathname === "/api/bots/avatars") {
                json(response, 200, store.saveCustomAvatar(data));
                return;
            }
            if (url.pathname === "/api/bots/appearance") {
                agents.updateAppearance(data);
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/bots/model") {
                json(response, 200, { ok: true, selection: agents.updateModel(data) });
                return;
            }
            if (url.pathname === "/api/bots/policy") {
                agents.updatePolicy(data);
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/bots/approval-mode") {
                agents.updateApprovalMode(data);
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/bots/archive") {
                agents.archive(data);
                wecom.pauseReceiver(String(data.id));
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/conversations") {
                const conversationId = store.createConversation(text(data.botId, 100));
                changed();
                json(response, 200, { id: conversationId });
                return;
            }
            if (url.pathname === "/api/input") {
                const taskId = runtime.input(text(data.conversationId, 100), text(data.text), typeof data.clientId === "string" ? data.clientId : id(), String(session.id));
                json(response, 202, { taskId });
                return;
            }
            if (url.pathname === "/api/cancel") {
                runtime.cancel(text(data.taskId, 100), TASK_CANCEL_USER_SUMMARY, "user");
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/resume") {
                runtime.resume(text(data.taskId, 100));
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/approvals") {
                if (typeof data.allow !== "boolean" || (data.remember !== undefined && typeof data.remember !== "boolean"))
                    throw new Error("审批选项无效");
                if (data.action !== undefined && data.action !== "discuss")
                    throw new Error("审批选项无效");
                runtime.decide(text(data.id, 100), text(data.hash, 100), data.allow, String(session.id), data.remember === true, data.action);
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/approvals/revoke") {
                revokeApprovalRule(store, text(data.id, 100), text(data.botId, 100));
                changed();
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/memory") {
                const result = runtime.memory.write(text(data.botId, 100), data);
                changed();
                json(response, 200, result);
                return;
            }
            if (url.pathname === '/api/memory/settings') {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: '此账号没有修改记忆设置的权限' });
                    return;
                }
                if (data.botId) {
                    throw new Error('记忆已改为统一开关，请更新客户端后设置');
                }
                json(response, 200, runtime.memory.personal.saveGlobal(data));
                return;
            }
            if (url.pathname === '/api/memory/retrieval') {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: '此账号没有修改记忆检索设置的权限' });
                    return;
                }
                const saved = await runtime.memory.retrieval.config.save(data, async () => { const current = await authenticate(token); if (!current || current.user_id !== store.owner)
                    throw new IdentityError(401, '登录已失效，请重新登录'); });
                changed();
                json(response, 200, saved);
                return;
            }
            if (url.pathname === '/api/memory/core') {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: '此账号没有修改核心记忆的权限' });
                    return;
                }
                // The owner replaces one scope's two lists; the same version check and 1500-token cap as the model's patch.
                const botId = text(data.botId, 100);
                runtime.memory.core.replace(data.scope === 'workspace' ? 'workspace' : 'bot', botId, { about: data.about, topics: data.topics }, data.version);
                changed();
                json(response, 200, runtime.memory.core.view(botId));
                return;
            }
            if (url.pathname === '/api/memory/summary') {
                if (session.user_id !== store.owner) {
                    json(response, 403, { error: '此账号没有读取记忆用量的权限' });
                    return;
                }
                json(response, 200, runtime.memory.personal.summary());
                return;
            }
            if (url.pathname === '/api/memory/monitor') {
                json(response, 200, runtime.memory.personal.monitor(text(data.botId, 100), [1, 7, 30].includes(Number(data.days)) ? Number(data.days) : 7));
                return;
            }
            if (url.pathname === '/api/memory/import') {
                if (data.fromTime !== undefined)
                    runtime.memory.personal.importDates(text(data.botId, 100), Number(data.fromTime), Number(data.toTime));
                else
                    runtime.memory.personal.importHistory(text(data.botId, 100), Number(data.from), Number(data.to));
                json(response, 200, { queued: true });
                return;
            }
            if (url.pathname === '/api/history/search') {
                json(response, 200, agents.search(text(data.botId, 100), text(data.query, 200)));
                return;
            }
            if (url.pathname === "/api/memory/delete") {
                runtime.memory.remove(text(data.id, 100), Number(data.version));
                changed();
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/memory/reflect") {
                const result = await runtime.memory.reflect(text(data.botId, 100), text(data.query, 1000));
                json(response, 200, result);
                return;
            }
            if (url.pathname === "/api/memory/recall") {
                json(response, 200, await runtime.memory.recall(text(data.botId, 100), text(data.query, 200)));
                return;
            }
            if (url.pathname === "/api/memory/expand") {
                json(response, 200, runtime.memory.expand(text(data.botId, 100), text(data.ref, 100)));
                return;
            }
            if (url.pathname === "/api/memory/forget-preview") {
                json(response, 200, runtime.memory.privacy.preview(text(data.botId, 100), data));
                return;
            }
            if (url.pathname === "/api/memory/forget") {
                json(response, 200, runtime.memory.forget(text(data.botId, 100), data, text(data.revision, 100)));
                changed();
                return;
            }
            if (url.pathname === "/api/devices") {
                const explicitMachine = normalizeMachineId(data.machineId);
                const sessionClient = !explicitMachine
                    ? store.get("SELECT client_instance_hash FROM client_sessions WHERE session_id=?", String(session.id))
                    : undefined;
                const machineKey = explicitMachine
                    ?? (typeof sessionClient?.client_instance_hash === "string" && sessionClient.client_instance_hash ? sessionClient.client_instance_hash : undefined);
                const platform = data.platform === "macos" || data.platform === "linux" || data.platform === "windows" ? data.platform : "windows";
                json(response, 200, gateway.pair(text(data.name, 80), String(session.id), platform, machineKey));
                return;
            }
            if (url.pathname === "/api/devices/phone") {
                if (request.method !== "POST" || session.user_id !== store.owner || !request.headers.authorization?.startsWith("Bearer ") || finance.hasSession(String(session.id)) || !session.client_name)
                    throw new IdentityError(403, "请在 Android 客户端登录后授权");
                if (store.get("SELECT 1 FROM devices WHERE session_id=? AND platform='android' AND status='revoked'", session.id))
                    throw new IdentityError(403, "手机授权已撤销，请重新登录");
                response.setHeader("Cache-Control", "no-store");
                json(response, 200, gateway.phoneTicket(String(session.id)));
                return;
            }
            if (url.pathname === "/api/devices/binding") {
                const deviceId = text(data.id, 100);
                const hasToken = Object.prototype.hasOwnProperty.call(data, "deviceToken") && typeof data.deviceToken === "string";
                const binding = gateway.bindingStatus(deviceId, {
                    ...(hasToken ? { deviceToken: String(data.deviceToken) } : {}),
                    callerSessionId: String(session.id),
                });
                json(response, 200, binding ?? { deviceId, status: "not_found", credentialId: null, sessionId: null, ...(hasToken ? { tokenMatchesActive: false } : {}) });
                return;
            }
            if (url.pathname === "/api/devices/revoke") {
                const deviceId = text(data.id, 100);
                const hasExpectedCred = Object.prototype.hasOwnProperty.call(data, "expectedCredentialId") && data.expectedCredentialId !== undefined;
                const hasDeviceToken = Object.prototype.hasOwnProperty.call(data, "deviceToken") && data.deviceToken !== undefined;
                const selfRevoke = data.selfRevoke === true;
                const revokeResult = gateway.revoke(deviceId, {
                    ...(hasExpectedCred ? { expectedCredentialId: typeof data.expectedCredentialId === "string" ? data.expectedCredentialId : "" } : {}),
                    ...(hasDeviceToken ? { expectedDeviceToken: typeof data.deviceToken === "string" ? data.deviceToken : "" } : {}),
                    ...(selfRevoke ? { selfRevoke: true } : {}),
                });
                json(response, 200, { ok: true, revoked: revokeResult.revoked, ...(revokeResult.reason ? { reason: revokeResult.reason } : {}) });
                return;
            }
            if (url.pathname === "/api/devices/nexbot/status") {
                const deviceId = optionalText(data.deviceId, 100);
                if (!deviceId) {
                    json(response, 400, { error: "请指定设备" });
                    return;
                }
                const refresh = data.refresh === true;
                const activeUpdates = gateway.updates ?? updates;
                try {
                    const manifest = refresh ? await activeUpdates.manifest({ force: true }) : activeUpdates.cachedManifest();
                    json(response, 200, { nexbot: gateway.deviceNexBotInfo(deviceId, manifest, refresh) });
                }
                catch (error) {
                    json(response, 400, { error: error instanceof Error ? error.message : "读取 NexBot 状态失败" });
                }
                return;
            }
            if (url.pathname === "/api/devices/nexbot/upgrade") {
                const deviceId = optionalText(data.deviceId, 100);
                if (!deviceId) {
                    json(response, 400, { error: "请指定设备" });
                    return;
                }
                const activeUpdates = gateway.updates ?? updates;
                try {
                    const result = await gateway.requestNexBotUpgrade(deviceId, {
                        origin: options.publicOrigin ?? requestOrigin,
                        updates: activeUpdates,
                    });
                    json(response, 200, result);
                }
                catch (error) {
                    json(response, 400, { error: error instanceof Error ? error.message : "发起后台升级失败" });
                }
                return;
            }
            if (url.pathname === "/api/devices/rename") {
                const deviceId = optionalText(data.deviceId, 100);
                const sessionId = optionalText(data.sessionId, 100);
                if (!deviceId && !sessionId) {
                    json(response, 400, { error: "请指定要重命名的设备" });
                    return;
                }
                try {
                    const name = deviceId ? gateway.rename(deviceId, data.name) : clients.rename(sessionId, data.name);
                    cliHub.deviceNamesChanged();
                    changed();
                    json(response, 200, { ok: true, name });
                }
                catch (error) {
                    json(response, 400, { error: error instanceof Error ? error.message : "重命名失败" });
                }
                return;
            }
            if (url.pathname === "/api/devices/delete") {
                const deviceId = optionalText(data.deviceId, 100);
                let sessionId = optionalText(data.sessionId, 100);
                if (!deviceId && !sessionId) {
                    json(response, 400, { error: "请指定要删除的设备" });
                    return;
                }
                if (sessionId && sessionId === String(session.id)) {
                    json(response, 400, { error: "不能删除当前正在使用的设备" });
                    return;
                }
                if (deviceId) {
                    const row = store.get("SELECT id,session_id FROM devices WHERE id=? AND workspace_id=? AND owner_user_id=?", deviceId, store.workspace, store.owner);
                    if (row) {
                        const linked = typeof row.session_id === "string" && row.session_id ? row.session_id : undefined;
                        if (linked && linked === String(session.id)) {
                            json(response, 400, { error: "不能删除当前正在使用的设备" });
                            return;
                        }
                        if (!sessionId && linked)
                            sessionId = linked;
                        gateway.revoke(deviceId);
                    }
                }
                if (sessionId && sessionId !== String(session.id)) {
                    try {
                        await revokeClient(sessionId);
                    }
                    catch { /* session may already be expired or revoked */ }
                    cliStream.closeSession(sessionId);
                    computerPreview.closeSession(sessionId);
                    dictation.closeSession(sessionId);
                }
                changed();
                json(response, 200, { ok: true });
                return;
            }
            if (url.pathname === "/api/devices/clean-offline") {
                const list = clients.list();
                const managed = gateway.managedDevices(list, String(session.id), cliHub.deviceWorkloads());
                let removed = 0;
                for (const item of managed) {
                    if (item.online || item.isCurrent || item.isHost || item.wakeable)
                        continue;
                    if (item.deviceId) {
                        try {
                            gateway.revoke(item.deviceId);
                        }
                        catch { /* ignore */ }
                    }
                    if (item.sessionId && item.sessionId !== String(session.id)) {
                        try {
                            await revokeClient(item.sessionId);
                        }
                        catch { /* ignore */ }
                        cliStream.closeSession(item.sessionId);
                        computerPreview.closeSession(item.sessionId);
                        dictation.closeSession(item.sessionId);
                    }
                    removed++;
                }
                if (removed > 0)
                    changed();
                json(response, 200, { ok: true, removed });
                return;
            }
            if (url.pathname === "/api/node" || url.pathname === "/api/node/reconcile") {
                if (options.hostDevice === false || !loopback || (!identity && session.id !== store.session)) {
                    json(response, 403, { error: "此账号没有配置后端设备能力的权限" });
                    return;
                }
                if (url.pathname === "/api/node")
                    json(response, 200, node.configure({ ...node.config, ...data }));
                else {
                    node.reconcile(text(data.callId, 100), Number(data.version));
                    json(response, 200, { ok: true });
                }
                return;
            }
            json(response, 404, { error: "Not found" });
            return;
        }
        if (!options.uiDir) {
            response.writeHead(404);
            response.end();
            return;
        }
        const root = path.resolve(options.uiDir), file = path.resolve(root, "." + decodeURIComponent(url.pathname === "/" ? "/index.html" : url.pathname));
        const info = file.startsWith(root + path.sep) ? await stat(file).catch(() => undefined) : undefined;
        if (!info?.isFile()) {
            response.writeHead(404);
            response.end();
            return;
        }
        const types = { ".html": "text/html; charset=utf-8", ".js": "text/javascript", ".mjs": "text/javascript", ".css": "text/css", ".svg": "image/svg+xml", ".png": "image/png", ".webp": "image/webp" };
        // Vite names everything under /assets/ by content hash, so those files can be cached indefinitely; the HTML entry must always revalidate.
        const cacheControl = url.pathname.startsWith("/assets/") ? "public, max-age=31536000, immutable"
            : /^(?:\/companions\/|\/feishu-avatars\/|\/feishu-logo\.png$)/.test(url.pathname) ? "public, max-age=300" : "no-cache";
        const isAppEntry = url.pathname === "/" || url.pathname === "/index.html" || url.pathname === "/personal.html";
        let content = await readFile(file);
        const encoding = {};
        if (isCompressibleAsset(file, content.length)) {
            encoding.Vary = "Accept-Encoding";
            const accepted = acceptedCodings(request.headers["accept-encoding"]), coding = accepted.has("br") ? "br" : accepted.has("gzip") ? "gzip" : undefined;
            const encoded = coding && await assetEncodings.encode(file, `${info.mtimeMs}:${info.size}`, coding, content).catch(() => undefined);
            if (coding && encoded) {
                content = encoded;
                encoding["Content-Encoding"] = coding;
            }
        }
        response.writeHead(200, { "Content-Type": types[path.extname(file)] ?? "application/octet-stream", "Content-Length": content.length, "Cache-Control": cacheControl, ...encoding, ...(isAppEntry ? { "Referrer-Policy": "same-origin" } : {}) });
        response.end(content);
    }
    const listen = (port) => new Promise((resolve, reject) => { server.once("error", reject); server.listen(port, options.host ?? "127.0.0.1", () => { server.off("error", reject); resolve(); }); });
    try {
        if (options.listen !== false)
            await listen(options.port ?? 0);
    }
    catch (error) {
        if (!options.strictPort && error.code === "EADDRINUSE" && options.host !== "0.0.0.0")
            await listen(0);
        else {
            autoApproval.close();
            push?.close();
            clearInterval(heartbeat);
            await identity?.close();
            await wecom.close();
            await feishu.close();
            await connectors.close();
            await monitors.close();
            await runtime.close();
            await node.close();
            computerPreview.close();
            cliStream.close();
            await closeDictation();
            cliNextStep.close();
            cliTodos.close();
            cliSecrets.close();
            cliTeams.close();
            cliWorkbench.close();
            cliSupervisor.close();
            cliAttention.close();
            botLinks.close();
            await cliHub.close();
            gateway.close();
            store.close();
            throw error;
        }
    }
    const address = server.address();
    if (options.listen === false && options.serviceOrigin)
        origin = options.serviceOrigin;
    else {
        if (!address || typeof address === "string")
            throw new Error("Server address unavailable");
        origin = `http://${options.host === "::1" ? "[::1]" : "127.0.0.1"}:${address.port}`;
    }
    // Register metadata without granting a root, shell or screen. Stable device
    // credentials are encrypted and independent of owner/client login tokens.
    const savedHost = store.get("SELECT ciphertext FROM secrets WHERE id='host-node-pair'");
    const hostPair = savedHost ? JSON.parse(store.decrypt(String(savedHost.ciphertext))) : undefined;
    if (options.hostDevice !== false && (!node.config || (hostPair && node.config.token === hostPair.token))) {
        const pair = hostPair && store.get("SELECT id FROM devices WHERE id=? AND status='bound'", hostPair.deviceId) ? hostPair : gateway.pair(os.hostname());
        gateway.hostDeviceId = pair.deviceId;
        store.run("INSERT INTO secrets VALUES('host-node-pair',?) ON CONFLICT(id) DO UPDATE SET ciphertext=excluded.ciphertext", store.encrypt(JSON.stringify(pair)));
        node.configure({ origin, token: pair.token, root: node.config?.root || os.homedir(), exec: true, computer: options.hostComputer === false ? false : node.computer.available() });
    }
    runtime.memory.personal.start();
    jobs.recover();
    groups.recover();
    cliTeams.recover();
    // A settlement that failed after its round ended is retried here rather than lost.
    const jobRecovery = setInterval(() => { if (!closing) {
        jobs.recover();
        groups.recover();
    } }, 60_000);
    jobRecovery.unref();
    const archiveJobs = () => {
        try {
            if (!closing && jobs.archive.sweep())
                changed();
        }
        catch {
            console.warn("Background job archive will retry");
        }
    };
    const jobArchiveTimer = setInterval(archiveJobs, 3600_000);
    jobArchiveTimer.unref();
    archiveJobs();
    const vaultPurge = setInterval(() => { if (!closing)
        vault.purge(); }, 10 * 60_000);
    vaultPurge.unref();
    const cliImageSweep = setInterval(() => { if (!closing)
        void cliImages.sweepUnpublished().catch(() => undefined); }, 60 * 60_000);
    cliImageSweep.unref();
    const vaultWakeupTimer = setInterval(() => { if (!closing)
        void drainVaultWakeups(); }, 5_000);
    vaultWakeupTimer.unref();
    vault.purge();
    runtime.startRecovered();
    void drainVaultWakeups();
    botLinks.recover();
    runtime.scheduleStartupMaintenance();
    let reminderJob;
    const checkReminders = () => {
        if (closing || reminderJob)
            return;
        reminderJob = reminders.tick(async () => {
            const allowed = await (runtime.memory.personal.authorize?.() ?? true);
            return allowed && !closing;
        }).then(sent => {
            if (sent && !closing)
                changed();
        }).catch(() => { console.warn("Knowledge reminder check will retry"); })
            .finally(() => { reminderJob = undefined; });
    };
    const reminderTimer = setInterval(checkReminders, 5 * 60_000);
    reminderTimer.unref();
    checkReminders();
    routines.start();
    monitors.start();
    let archiveJob;
    const archive = () => {
        if (closing)
            return;
        try {
            if (sync.pruneCalls())
                changed();
        }
        catch {
            console.warn("Call retention will retry");
        }
        try {
            archiveUploads.sweep();
        }
        catch {
            console.warn("Pending archive cleanup will retry");
        }
        if (!options.attachmentObjects || archiveJob)
            return;
        archiveJob = (async () => {
            await files.migrate(() => closing);
            await files.drainPendingDeletions(() => closing);
        })().catch(() => { console.warn("Attachment archive migration will retry"); }).finally(() => { archiveJob = undefined; });
    };
    const archiveTimer = setInterval(archive, 60000);
    archiveTimer.unref();
    archive();
    if (!options.accountWorkspaces) {
        feishu.start();
        wecom.start();
        dictation.provider?.warmup?.();
    }
    return { server, store, stateBody, vault, push, runtime, agents, externalBots, routines, jobs, todos, groups, gateway, cliHub, cliWorkbench, cliTeams, cliSecrets, cliTodos, cliMemoryKb, cliNextStep, cliSupervisor, botLinks, cliAttention, cliInputGuard, cliStream, computerPreview, dictation, cliRoutes, handleUpgrade, node, identity, connectors, monitors, finance, stockHistory, feishu, wecom, setFeishuAccounts(handler) { feishuAccounts = handler; }, setSecretEventHook(hook) { secretEventHook = hook; }, origin, handleRequest: route, changed, setRequestRouter(router) { requestRouter = router; }, async close() {
            closing = true;
            externalBots.close();
            clearInterval(reminderTimer);
            autoApproval.close();
            push?.close();
            groups.close();
            stockHistory.stop();
            clearInterval(heartbeat);
            clearInterval(archiveTimer);
            clearInterval(jobRecovery);
            clearInterval(jobArchiveTimer);
            clearInterval(vaultPurge);
            clearInterval(cliImageSweep);
            clearInterval(vaultWakeupTimer);
            vault.invalidateMaskCache();
            await archiveJob;
            await files.waitForPendingDeletions();
            await lifecycle.close();
            await reminderJob;
            await identity?.close();
            await closeDictation();
            await heartbeatJob;
            routines.close();
            await finance.close();
            await stockHistory.close();
            await wecom.close();
            await feishu.close();
            await connectors.close();
            await monitors.close();
            await runtime.memory.personal.close();
            // Upgraded sockets are not tracked by closeAllConnections, so the Agent mode and computer preview streams end their own.
            computerPreview.close();
            cliStream.close();
            cliNextStep.close();
            cliMemoryKb.close();
            cliTodos.close();
            cliSecrets.close();
            cliTeams.close();
            cliWorkbench.close();
            cliSupervisor.close();
            cliAttention.close();
            botLinks.close();
            await cliHub.close();
            gateway.close();
            await node.close();
            for (const response of streams.keys())
                response.end();
            await runtime.close();
            await new Promise((resolve) => { server.close(() => resolve()); server.closeAllConnections(); });
            await Promise.allSettled(store.attachmentJobs.values());
            try {
                archiveUploads.close();
            }
            finally {
                store.close();
            }
        } };
}
