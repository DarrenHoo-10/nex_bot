import Foundation

/// One async throwing method per user action. Mutations echo their row's version and route failures
/// through `report` (so an expired session ends the app session) and throws the ``CoreError`` with Core's Chinese
/// message. Mutations call ``WorkspaceStore/refresh()`` after success; read-only calls (recall, preview, ...) do not.
extension WorkspaceStore {
    private func missing(_ what: String) -> CoreError { CoreError(kind: .unsupported, message: what) }

    /// Runs `body`, reporting failures; optionally refreshes afterwards.
    private func act<T: Sendable>(refresh doRefresh: Bool = true, _ body: () async throws -> T) async throws -> T {
        let value: T
        do { value = try await body() } catch { throw report(error) }
        if doRefresh { await refresh() }
        return value
    }
    public func skills() async throws -> [ChatSkill] {
        let catalog: ChatSkillCatalog = try await act(refresh: false) { try await client.get("/api/agents/skills") }
        return catalog.skills
    }

    public func attachmentImage(id: String) async throws -> Data {
        guard id.wholeMatch(of: /[a-zA-Z0-9_-]+/) != nil else { throw CoreError(kind: .http, message: "图片不存在", status: 404) }
        let scope = sync.map { "\($0.coreId)/\($0.privacyEpoch)" }
        return try await act(refresh: false) { try await client.cachedImagePreview("/api/attachments/\(id)?preview=1&compact=1", workspaceID: scope) }
    }

    /// Loads the full-resolution inline preview (`/api/attachments/<id>?preview=1`) for viewing original images.
    public func attachmentFullImage(id: String) async throws -> Data {
        guard id.wholeMatch(of: /[a-zA-Z0-9_-]+/) != nil else { throw CoreError(kind: .http, message: "图片不存在", status: 404) }
        let scope = sync.map { "\($0.coreId)/\($0.privacyEpoch)" }
        return try await act(refresh: false) { try await client.cachedImagePreview("/api/attachments/\(id)?preview=1", workspaceID: scope) }
    }

    public func attachmentVideo(id: String, name: String = "视频.mp4") async throws -> (url: URL, contentType: String?) {
        guard id.wholeMatch(of: /[a-zA-Z0-9_-]+/) != nil else { throw CoreError(kind: .http, message: "视频不存在", status: 404) }
        let scope = sync.map { "\($0.coreId)/\($0.privacyEpoch)" }
        return try await act(refresh: false) { try await client.cachedVideoFile("/api/attachments/\(id)?preview=1", workspaceID: scope, suggestedName: name) }
    }

    private func currentBot(_ id: String) throws -> Bot {
        guard let b = bot(id) else { throw missing("助手不存在") }
        return b
    }
    private func currentRoutine(_ id: String) throws -> Routine {
        guard let r = state?.routines.first(where: { $0.id == id }) else { throw missing("例行任务不存在") }
        return r
    }
    private func currentConnector(_ id: String) throws -> ConnectorView {
        guard let c = state?.connectors.first(where: { $0.id == id }) else { throw missing("连接器不存在") }
        return c
    }

    // MARK: Agents

    /// Creates an agent and returns its id (select it with ``select(_:)``).
    @discardableResult
    public func createAgent(name: String, instructions: String = "", appearance: AppearanceChoice? = nil) async throws -> String {
        let id = try await act { try await client.createBot(name: name, instructions: instructions, appearance: appearance) }
        // A competing refresh can supersede the post-create directory snapshot.
        if !ended, bot(id) == nil, !Task.isCancelled { await refresh() }
        if !ended { conversation(for: id).showNewConversationPreview() }
        return id
    }
    /// Saves name and instructions; `expertise` is only sent when non-nil.
    public func updateIdentity(botID: String, name: String, instructions: String, expertise: [String]? = nil) async throws {
        let b = try currentBot(botID)
        try await act { try await client.updateBot(id: botID, name: name, instructions: instructions, version: b.version, expertise: expertise) }
    }
    public func updateAppearance(botID: String, _ choice: AppearanceChoice) async throws {
        let b = try currentBot(botID)
        try await act { try await client.updateAppearance(id: botID, appearance: choice, version: b.appearanceVersion) }
    }
    public func updateUserAvatar(_ avatar: UserAvatarPreference) async throws {
        try await act { try await client.updateUserAvatar(avatar) }
    }
    @discardableResult
    public func updateUserNickname(_ nickname: String) async throws -> UserProfile {
        let profile = try await act(refresh: false) { try await client.updateUserNickname(nickname) }
        guard !ended else { return profile }
        nicknameMutationSerial += 1
        committedUserProfile = profile
        applyUserProfile(profile)
        return profile
    }
    /// Uploads a custom avatar image (up to 10 MiB) and caches its bytes locally.
    public func uploadBotAvatar(data: Data) async throws -> String {
        let id = try await act(refresh: false) { try await client.uploadBotAvatar(data: data) }
        storeBotAvatar(id, data: data)
        if let scope = contentCacheScope, data.count <= 1_400_000 {
            Task { await LocalContentCache.shared.enqueue(data, scope: scope, key: "bot-avatar:" + id) }
        }
        return id
    }
    /// Fetches a custom assistant avatar's bytes, using memory and account-scoped local cache.
    public func botAvatar(id: String) async throws -> Data {
        guard CoreClient.isValidCustomAvatarID(id) else {
            throw CoreError(kind: .http, message: "头像不存在", status: 404)
        }
        return try await cachedBotAvatar(id) {
            let scope = self.contentCacheScope
            let key = "bot-avatar:" + id
            if let scope, let cached = await LocalContentCache.shared.load(Data.self, scope: scope, key: key), scope == self.contentCacheScope {
                return cached
            }
            let bytes = try await self.act(refresh: false) { try await self.client.botAvatar(id: id) }
            if let scope, scope == self.contentCacheScope, bytes.count <= 1_400_000 {
                Task { await LocalContentCache.shared.enqueue(bytes, scope: scope, key: key) }
            }
            return bytes
        }
    }
    public func updatePolicy(botID: String, tools: [String]) async throws {
        let b = try currentBot(botID)
        try await act { try await client.updatePolicy(id: botID, version: b.policyVersion, tools: tools) }
    }
    /// Switches 标准权限 / 完全权限. Echoes `Bot.approvalModeVersion`; a stale version throws "权限模式已变化，请刷新".
    public func setApprovalMode(botID: String, mode: ApprovalMode) async throws {
        let b = try currentBot(botID)
        try await act { try await client.updateApprovalMode(id: botID, mode: mode, version: b.approvalModeVersion) }
    }
    /// 新话题: the agent's next message opens a new conversation episode. Returns whether Core marked the boundary.
    /// Core refuses while the conversation is working ("请等待当前任务结束后再开启新话题").
    @discardableResult
    public func startNewTopic(botID: String) async throws -> Bool {
        _ = try currentBot(botID)
        return try await act { try await client.newTopic(bot: botID) }
    }
    /// Downloads a sent attachment (`AttachmentLink.id`). The suggested file name comes from Core.
    public func downloadAttachment(id: String) async throws -> (data: Data, filename: String) {
        struct Asset: Codable, Sendable { let data: Data; let filename: String }
        let scope = contentCacheScope
        let key = "attachment:" + id
        if let scope, let asset = await LocalContentCache.shared.load(Asset.self, scope: scope, key: key), scope == contentCacheScope {
            return (asset.data, asset.filename)
        }
        let asset = try await cachedAsset(key) {
            try await self.act(refresh: false) { try await self.client.downloadAttachment(id: id) }
        }
        if let scope, scope == contentCacheScope, asset.data.count <= 1_500_000 {
            let record = Asset(data: asset.data, filename: asset.filename)
            Task { await LocalContentCache.shared.enqueue(record, scope: scope, key: key) }
        }
        return asset
    }

    public func feishuGroupAvatar(path: String) async throws -> Data {
        guard path.hasPrefix("/api/feishu/group-avatar?") else { throw CoreError.invalidOrigin("头像地址无效") }
        return try await cachedAsset(path) {
            let result = try await self.client.getData(path, timeout: 15)
            return (data: result.data, filename: "")
        }.data
    }
    public func feishuStickerImage(path: String) async throws -> Data {
        guard path.hasPrefix("/api/feishu/stickers/image?") else { throw CoreError.invalidOrigin("表情包图片地址无效") }
        return try await cachedAsset(path) {
            let result = try await self.client.getData(path, timeout: 15)
            return (data: result.data, filename: "")
        }.data
    }
    public func cachedTopicFeed(botID: String, conversationID: String, before: Int? = nil, at: Int? = nil) async throws -> Feed {
        guard pendingGeneration == nil else { throw CancellationError() }
        guard let expected = sync else {
            return try await client.topicFeed(botID: botID, conversationID: conversationID, before: before, at: at)
        }
        let scope = contentCacheScope
        let key = "topic:" + botID + ":" + conversationID + ":" + (before.map { String($0) } ?? "recent")
        let cached = if let scope { await LocalContentCache.shared.load(Feed.self, scope: scope, key: key) } else { nil as Feed? }
        guard scope == contentCacheScope else { throw CancellationError() }
        if var current = cached, current.sync.sameDurableStore(as: expected) {
            let topicHead = state?.historySeq ?? -1
            if before != nil || (!topicCatchUpRequired && (current.sync.cursor == expected.cursor || topicHead == (current.messages.last?.seq ?? 0))) {
                current.sync = expected
                if before == nil { current.streaming = topicLiveReplies }
                return current
            }
        }
        let cachedRows = cached?.sync.sameDurableStore(as: expected) == true ? cached?.messages ?? [] : []
        let memory = before == nil ? cachedTopicMessages(botID: botID, topicID: conversationID) : []
        let reread = before == nil ? staleTopicStart(botID: botID, topicID: conversationID) : nil
        var messages = reread != nil ? [] : memory.isEmpty ? cachedRows : memory
        let watermark = at ?? messages.last?.row.int("created_at") ?? expected.at
        let after = reread.map { max(0, $0 - 1) }
            ?? (before == nil && (cached != nil || !messages.isEmpty) ? (messages.last?.seq ?? 0) : nil)
        var feed = try await client.topicFeed(botID: botID, conversationID: conversationID, before: before, after: after, at: watermark)
        let hasOlder = after == nil ? feed.hasOlder : cached?.hasOlder
        while true {
            guard scope == contentCacheScope, feed.sync.sameGeneration(as: expected) else { throw CancellationError() }
            let previous = messages.last?.seq ?? 0
            messages += feed.messages.filter { $0.seq > previous }
            guard before == nil, feed.hasMore, let last = feed.messages.last, last.seq > previous else { break }
            feed = try await client.topicFeed(botID: botID, conversationID: conversationID, after: last.seq, at: last.row.int("created_at"))
        }
        feed.messages = messages
        feed.hasOlder = hasOlder
        if let scope {
            let page = Feed(messages: Array(messages.suffix(200)), sync: feed.sync, hasOlder: messages.count > 200 || (hasOlder ?? (reread != nil)))
            Task { await LocalContentCache.shared.enqueue(page, scope: scope, key: key) }
        }
        if reread != nil { didRereadTopic(messages, botID: botID, topicID: conversationID) }
        didSyncTopic(botID: botID, conversationID: conversationID)
        return feed
    }

    /// Archives the agent. The store then selects the first remaining agent.
    public func archiveAgent(botID: String) async throws {
        let b = try currentBot(botID)
        try await act { try await client.archiveBot(id: botID, version: b.version) }
    }
    /// Resumes a paused task.
    public func resumeTask(_ taskID: String) async throws { try await act { try await client.resume(task: taskID) } }
    /// Stops a task (any status). Prefer ``ConversationStore/stop()`` for the open conversation.
    public func cancelTask(_ taskID: String) async throws { try await act { try await client.cancel(task: taskID) } }

    // MARK: Routines

    /// Keeps the editor's original version so concurrent changes are rejected instead of overwritten.
    @discardableResult
    public func saveRoutine(botID: String, existing: Routine? = nil, name: String, prompt: String, schedule: RoutineSchedule, timeZone: String = TimeZone.current.identifier, taskKind: RoutineTaskKind? = nil) async throws -> String {
        if case .interval(let minutes) = schedule, !(5...525_600).contains(minutes) { throw missing("间隔须为 5 分钟至 365 天") }
        var draft = RoutineDraft(botID: botID, name: name, prompt: prompt, schedule: schedule, timeZone: timeZone, taskKind: taskKind)
        if let existing { draft.id = existing.id; draft.version = existing.version }
        return try await act { try await client.saveRoutine(draft) }
    }
    /// Saves a prebuilt `RoutineDraft` (e.g. from one-sentence routine parsing).
    @discardableResult
    public func saveRoutine(_ draft: RoutineDraft) async throws -> String {
        try await saveRoutine(
            botID: draft.botID,
            name: draft.name,
            prompt: draft.prompt,
            schedule: draft.schedule,
            timeZone: draft.timeZone,
            taskKind: draft.taskKind
        )
    }
    public func setRoutineEnabled(_ routine: Routine, enabled: Bool) async throws {
        let r = (try? currentRoutine(routine.id)) ?? routine
        try await act { try await client.toggleRoutine(id: r.id, version: r.version, enabled: enabled) }
    }
    /// Runs now. Pass the same `clientID` when retrying so the run is not duplicated.
    public func runRoutine(_ routine: Routine, clientID: String = UUID().uuidString) async throws {
        try await act { try await client.runRoutine(id: routine.id, clientID: clientID) }
    }

    /// Uses the confirmed snapshot version; concurrent edits must be reviewed before deleting.
    public func deleteRoutine(_ routine: Routine) async throws {
        try await act { try await client.deleteRoutine(id: routine.id, version: routine.version) }
    }

    public func routineOccurrence(id: String) async throws -> RoutineOccurrenceDetail {
        try await act(refresh: false) { try await client.get("/api/routines/occurrence", query: [("id", id)]) }
    }

    // MARK: Background jobs

    /// Stops a background job for good (its running round is cancelled; it takes no more input).
    public func stopJob(_ jobID: String) async throws { try await act { try await client.stopJob(jobID: jobID) } }
    public func stopJob(_ job: Job) async throws { try await act { try await client.stopJob(jobID: job.id, expected: job) } }
    public func stopSplit(_ split: JobSplit) async throws { try await act { try await client.stopSplit(id: split.id) } }
    public func keepHelper(_ job: Job, name: String, appearance: AppearanceChoice) async throws -> String {
        let id = try await act { try await client.keepJob(jobID: job.id, name: name, appearance: appearance) }
        if !ended, bot(id) == nil, !Task.isCancelled { await refresh() }
        return id
    }
    public func jobVisual(id: String) async throws -> JobVisual { try await act(refresh: false) { try await client.jobVisual(id: id) } }
    public func jobHistory(botID: String, offset: Int) async throws -> JobHistoryPage {
        try await act(refresh: false) {
            try await client.get("/api/jobs/history", query: [("botId", botID), ("offset", String(offset))])
        }
    }
    public func changeJobArchive(botID: String, jobs: [Job], restore: Bool, undoBatch: String? = nil) async throws -> JobArchiveReceipt {
        let targets = try jobs.map { job -> JobArchiveBody.Target in
            guard job.botID == botID, let task = job.taskID, let version = job.archiveVersion else {
                throw missing("请刷新后台任务列表")
            }
            return JobArchiveBody.Target(id: job.id, taskId: task, version: version)
        }
        let body = JobArchiveBody(botId: botID, clientId: UUID().uuidString,
                                  targets: undoBatch == nil ? targets : nil, batchId: undoBatch)
        return try await act {
            try await client.post(restore ? "/api/jobs/restore" : "/api/jobs/archive", body: body, as: JobArchiveReceipt.self)
        }
    }
    /// Retries a failed background job by sending "再试一次" to it (matches Web `JobReportCard`).
    public func retryJob(_ job: Job) async throws {
        try await act { try await client.jobInput(jobID: job.id, text: "再试一次", clientID: UUID().uuidString, expected: job) }
    }
    /// Sends direct user input to a background job from the interactive JobChat view.
    public func sendJobInput(jobID: String, text: String, clientID: String = UUID().uuidString) async throws {
        try await act { try await client.jobInput(jobID: jobID, text: text, clientID: clientID) }
    }
    /// 停止全部: the main chat and every open background job of the assistant.
    public func stopAll(botID: String) async throws { try await act { try await client.stopAll(botID: botID) } }
    public func jobDetail(id: String) async throws -> JobDetail { try await act(refresh: false) { try await client.jobDetail(id: id) } }
    /// 验收 from a job's report card: the todo panel's own `complete`, checked against the todo version the card shows.
    public func acceptJob(_ job: Job) async throws {
        guard let todoID = job.todoID, let version = job.todoVersion else { throw missing("这项后台任务没有待办") }
        try await act { try await client.post("/api/todos/action", body: JobTodoAction(id: todoID, version: version, action: "complete", clientId: UUID().uuidString, feedback: nil)) }
    }
    /// 修改 from a job's report card: the todo panel's `start` with the revision request; it goes to the same job.
    public func reviseJob(_ job: Job, feedback: String) async throws {
        guard let todoID = job.todoID, let version = job.todoVersion else { throw missing("这项后台任务没有待办") }
        try await act { try await client.post("/api/todos/action", body: JobTodoAction(id: todoID, version: version, action: "start", clientId: UUID().uuidString, feedback: feedback)) }
    }

    // MARK: Connectors

    /// Adds (`existing == nil`) or edits a connector. `token` blank keeps the credential while URL and transport stay.
    @discardableResult
    public func saveConnector(existing: ConnectorView? = nil, name: String, url: String, transport: String, token: String = "", clearToken: Bool = false) async throws -> String {
        guard existing?.isGmail != true else { throw missing("此连接器使用 Google 授权") }
        var draft = ConnectorDraft(name: name, url: url, transport: transport, token: token, clearToken: clearToken ? true : nil, enabled: existing?.enabled ?? true)
        if let existing { draft.id = existing.id; draft.version = (try? currentConnector(existing.id))?.version ?? existing.version }
        return try await act { try await client.saveConnector(draft) }
    }
    /// Contacts the MCP server and stores its tool catalog. Returns the tool count. State reloads even on failure
    /// because Core stores the test error in the row.
    public func testConnector(_ connectorID: String) async throws -> Int {
        let c = try currentConnector(connectorID)
        do { return try await act { try await client.testConnector(id: c.id, version: c.version) } }
        catch { await refresh(); throw error }
    }
    public func setConnectorEnabled(_ connectorID: String, enabled: Bool) async throws {
        let c = try currentConnector(connectorID)
        try await act { try await client.toggleConnector(id: c.id, version: c.version, enabled: enabled) }
    }
    public func removeConnector(_ connectorID: String) async throws {
        let c = try currentConnector(connectorID)
        try await act { try await client.deleteConnector(id: c.id, version: c.version) }
    }

    public func saveWecom(_ app: WecomAppView?, wecomBotID: String, secret: String, name: String, botID: String) async throws {
        try await act { try await client.wecomSave(app, wecomBotID: wecomBotID, secret: secret, name: name, botID: botID) }
    }
    public func refreshWecomCode(_ app: WecomAppView) async throws { try await act { try await client.wecomRefreshCode(app) } }
    public func toggleWecom(_ app: WecomAppView) async throws { try await act { try await client.wecomToggle(app) } }
    public func removeWecom(_ app: WecomAppView) async throws { try await act { try await client.wecomDelete(app) } }

    // MARK: Feishu

    private func feishuApp(_ id: String) throws -> FeishuAppView {
        guard let app = state?.feishu?.app(id) else { throw missing("应用不存在") }
        return app
    }

    /// Starts the scan-to-create job; the QR URL arrives through `state.feishu.job` (poll while `needsPolling`).
    public func startFeishuRegister(botID: String) async throws {
        try await act { try await client.feishuRegisterStart(botID: botID) }
    }
    public func cancelFeishuRegister() async throws { try await act { try await client.feishuRegisterCancel() } }
    /// Pastes an existing app; returns the new connector id.
    @discardableResult
    public func saveFeishuApp(appID: String, secret: String, brand: String, botID: String) async throws -> String {
        try await act { try await client.feishuSave(appID: appID, secret: secret, brand: brand, botID: botID) }
    }
    /// Six-digit owner bind code for one app.
    public func startFeishuBind(appID: String) async throws -> String {
        let app = try feishuApp(appID)
        return try await act { try await client.feishuBindStart(id: app.id) }
    }
    /// Starts the owner device-flow authorization; the verification URL arrives through `state.feishu.userAuth`.
    public func startFeishuUserAuth(appID: String) async throws {
        let app = try feishuApp(appID)
        try await act { try await client.feishuUserAuthStart(id: app.id) }
    }
    public func cancelFeishuUserAuth() async throws { try await act { try await client.feishuUserAuthCancel() } }
    public func changeFeishuReceiver(appID: String, botID: String) async throws {
        let app = try feishuApp(appID)
        try await act { try await client.feishuChangeReceiver(id: app.id, version: app.version, botID: botID) }
    }
    public func setFeishuEnabled(appID: String, _ enabled: Bool) async throws {
        let app = try feishuApp(appID)
        try await act { try await client.feishuToggle(id: app.id, version: app.version, enabled: enabled) }
    }
    public func removeFeishu(appID: String) async throws {
        let app = try feishuApp(appID)
        try await act { try await client.feishuDelete(id: app.id, version: app.version) }
    }
    public func feishuGroups(appID: String) async throws -> FeishuGroupList {
        let app = try feishuApp(appID)
        let key = app.id + ":" + app.status
        if let cached = feishuGroupLists[key], cached.expires > Date() { return cached.value }
        let generation = sync
        let result = try await act(refresh: false) { try await client.feishuGroups(id: app.id) }
        if result.error == nil, let current = sync, generation?.sameGeneration(as: current) == true {
            if feishuGroupLists.count >= 12, let oldest = feishuGroupLists.min(by: { $0.value.expires < $1.value.expires })?.key {
                feishuGroupLists.removeValue(forKey: oldest)
            }
            feishuGroupLists[key] = (Date().addingTimeInterval(min(300, Double(result.cacheForMs ?? 300_000) / 1000)), result)
        }
        return result
    }
    public func saveFeishuGroup(appID: String, group: FeishuGroup, trigger: String, replyInThread: Bool, context: String, jevConfig: FeishuJevConfig? = nil) async throws -> FeishuGroup {
        let app = try feishuApp(appID)
        let saved = try await act { try await client.feishuSaveGroup(id: app.id, chatID: group.chatID, trigger: trigger, replyInThread: replyInThread, context: context, version: group.version, jevConfig: jevConfig) }
        feishuGroupLists = feishuGroupLists.filter { !$0.key.hasPrefix(app.id + ":") }
        return saved
    }
    public func feishuStickers() async throws -> [FeishuSticker] {
        try await act(refresh: false) { try await client.feishuStickers().stickers }
    }
    public func createFeishuSticker(name: String, tags: [String], usageHint: String, data: Data) async throws -> FeishuSticker {
        try await act(refresh: false) { try await client.feishuCreateSticker(name: name, tags: tags, usageHint: usageHint, data: data).sticker }
    }
    public func updateFeishuSticker(id: String, name: String, tags: [String], usageHint: String) async throws -> FeishuSticker {
        try await act(refresh: false) { try await client.feishuUpdateSticker(id: id, name: name, tags: tags, usageHint: usageHint).sticker }
    }
    public func deleteFeishuSticker(id: String) async throws {
        try await act(refresh: false) { try await client.feishuDeleteSticker(id: id) }
    }

    public func startConnectorAuthorization(provider: String = "gmail", connectorID: String? = nil) async throws -> ConnectorOAuthAttempt {
        guard !ended else { throw missing(Self.expiredMessage) }
        let connector = try connectorID.map { try currentConnector($0) }
        guard connector == nil || connector?.provider == provider else { throw missing("连接器类型不匹配") }
        return try await act(refresh: false) { try await client.startConnectorAuthorization(provider: provider, id: connector?.id, version: connector?.version) }
    }
    public func connectorAuthorizationStatus(id: String) async throws -> ConnectorOAuthStatus {
        guard !ended else { throw missing(Self.expiredMessage) }
        return try await act(refresh: false) { try await client.connectorAuthorizationStatus(id: id) }
    }
    public func cancelConnectorAuthorization(id: String) async {
        // Best effort after navigation/logout; do not turn a cleanup failure into UI feedback.
        try? await client.cancelConnectorAuthorization(id: id)
    }
    public func disconnectGmail(_ connectorID: String) async throws -> String? {
        let connector = try currentConnector(connectorID)
        guard connector.isGmail || connector.isGithub else { throw missing("连接器类型不匹配") }
        return try await act { try await client.disconnectConnector(id: connector.id, version: connector.version) }
    }
    public var githubMonitors: [ConnectorMonitor] { state?.connectorMonitors ?? [] }
    @discardableResult
    public func saveGithubMonitor(existing: ConnectorMonitor?, connectorId: String, botId: String, name: String, repos: [String], ciMode: String, delivery: String, intervalSeconds: Int, mutedRepos: [String], ignoreBranches: [String], enableWebhook: Bool, regenerateWebhookSecret: Bool) async throws -> ConnectorMonitorSaved {
        try await act { try await client.saveGithubMonitor(ConnectorMonitorBody(id: existing?.id, version: existing?.version, connectorId: connectorId, botId: botId, name: name, repos: repos, ciMode: ciMode, delivery: delivery, intervalSeconds: intervalSeconds, mutedRepos: mutedRepos, ignoreBranches: ignoreBranches, enableWebhook: enableWebhook, regenerateWebhookSecret: regenerateWebhookSecret)) }
    }
    public func toggleGithubMonitor(_ monitorID: String, enabled: Bool) async throws {
        let monitor = try state?.connectorMonitors.first { $0.id == monitorID } ?? { throw missing("监视配置不存在") }()
        try await act { try await client.toggleGithubMonitor(id: monitor.id, version: monitor.version, enabled: enabled) }
    }
    public func deleteGithubMonitor(_ monitorID: String) async throws {
        let monitor = try state?.connectorMonitors.first { $0.id == monitorID } ?? { throw missing("监视配置不存在") }()
        try await act { try await client.deleteGithubMonitor(id: monitor.id, version: monitor.version) }
    }
    /// Binds a GitHub personal access token and immediately contacts GitHub to discover the account.
    @discardableResult
    public func saveGithubToken(_ token: String) async throws -> Int {
        let saved = try await act(refresh: false) { try await client.saveGithubToken(token) }
        await refresh()
        return try await testConnector(saved.id)
    }

    // MARK: Devices and node

    /// Registers a device and returns the one-time pairing token.
    public func pairDevice(name: String) async throws -> DevicePairing { try await act { try await client.pairDevice(name: name) } }
    public func revokeDevice(_ deviceID: String) async throws { try await act { try await client.revokeDevice(id: deviceID) } }
    /// Sets the backend-readable directory. Only a loopback client may; others throw Core's 403 text.
    @discardableResult
    public func configureNode(root: String) async throws -> NodeState { try await act { try await client.configureNode(root: root) } }
    /// Confirms an interrupted device call stopped. Loopback clients only.
    public func reconcileNodeCall(_ callID: String) async throws {
        guard let call = state?.node?.unknownCalls.first(where: { $0.callID == callID }) else { throw missing("调用状态已变化") }
        try await act { try await client.reconcileNode(callID: callID, version: call.version) }
    }

    // MARK: Settings

    /// Saves the model connection. `contextWindow` / `maxOutputTokens` / `contextBudget` are tri-state: ``LimitSetting/preserve`` (default) keeps
    /// the saved override for this provider + endpoint + model, `.automatic` clears it, `.manual(n)` sets it.
    public func saveModel(provider: String, model: String, endpoint: String, apiKey: String = "",
                          contextWindow: LimitSetting = .preserve, maxOutputTokens: LimitSetting = .preserve, contextBudget: LimitSetting = .preserve) async throws {
        try await act { try await client.saveModel(ModelSettings(provider: provider, model: model, endpoint: endpoint, apiKey: apiKey.isEmpty ? nil : apiKey, contextWindow: contextWindow, maxOutputTokens: maxOutputTokens, contextBudget: contextBudget)) }
    }
    /// Saved overrides and the cached catalog answer for a model (read only, no state refresh, no network lookup).
    public func modelLimits(provider: String, endpoint: String, model: String) async throws -> ModelLimitInfo {
        try await act(refresh: false) { try await client.modelLimits(provider: provider, endpoint: endpoint, model: model) }
    }
    /// Online models.dev lookup (联网识别); `force` bypasses the 24 h cache. Read only on the workspace.
    public func refreshModelLimits(provider: String, endpoint: String, model: String, force: Bool = false) async throws -> ModelLimitInfo {
        try await act(refresh: false) { try await client.refreshModelLimits(provider: provider, endpoint: endpoint, model: model, force: force) }
    }
    /// Lists the provider's models for the model picker; saves nothing. Empty `apiKey` reuses the saved key.
    public func listModels(provider: String, endpoint: String, apiKey: String = "") async throws -> ModelCatalog {
        try await act(refresh: false) { try await client.listModels(ModelCatalogQuery(provider: provider, endpoint: endpoint, apiKey: apiKey)) }
    }

    // MARK: Memory

    public func collectedMemories() async throws -> CollectedMemories {
        try await act(refresh: false) { try await client.collectedMemories() }
    }
    // Library changes never invalidate the conversation feed or start a workspace reload.
    public func memoryShelf() async throws -> MemoryShelf {
        try await act(refresh: false) { try await client.memoryShelf() }
    }
    public func memoryBook(id: String) async throws -> LibraryBook {
        try await act(refresh: false) { try await client.memoryBook(id: id) }
    }
    public func searchLibrary(query: String) async throws -> [LibrarySearchHit] {
        try await act(refresh: false) { try await client.searchLibrary(query: query) }
    }
    public func librarySources(bookID: String, revision: String) async throws -> [LibrarySource] {
        try await act(refresh: false) { try await client.librarySources(bookID: bookID, revision: revision) }
    }
    public func initializeLibraryReading(revision: String) async throws {
        try await act(refresh: false) { try await client.initializeLibraryReading(revision: revision) }
    }
    public func updateLibraryReading(_ update: LibraryReadingUpdate) async throws {
        try await act(refresh: false) { try await client.updateLibraryReading(update) }
    }
    public func setLibraryComposition(enabled: Bool) async throws {
        try await act(refresh: false) { try await client.setLibraryComposition(enabled: enabled) }
    }
    public func knowledgeReminders() async throws -> KnowledgeRemindersView {
        try await act(refresh: false) { try await client.knowledgeReminders() }
    }
    public func saveKnowledgeReminders(_ options: KnowledgeReminderOptions) async throws -> KnowledgeRemindersView {
        try await act(refresh: false) { try await client.saveKnowledgeReminders(options) }
    }
    public func actOnKnowledgeReminder(version: Int, key: String, action: KnowledgeReminderAction) async throws -> KnowledgeRemindersView {
        try await act(refresh: false) { try await client.actOnKnowledgeReminder(version: version, key: key, action: action) }
    }

    /// Adds (`existing == nil`) or edits a memory. For an existing one the scope cannot change and its version is echoed.
    @discardableResult
    public func saveMemory(botID: String, existing: Memory? = nil, title: String, content: String, scope: String = "bot") async throws -> MemorySaveResult {
        let draft: MemoryDraft
        if let existing {
            let current = state?.memories.first { $0.id == existing.id } ?? existing
            draft = MemoryDraft(botID: existing.botID ?? botID, title: title, content: content, scope: existing.scope, documentID: existing.id, expectedVersion: current.version)
        } else { draft = MemoryDraft(botID: botID, title: title, content: content, scope: scope) }
        return try await act { try await client.saveMemory(draft) }
    }
    public func deleteMemory(_ memory: Memory) async throws {
        let current = state?.memories.first { $0.id == memory.id } ?? memory
        try await act { try await client.deleteMemory(id: current.id, version: current.version) }
    }
    public func recallMemory(botID: String, query: String) async throws -> MemoryRecall {
        try await act(refresh: false) { try await client.recallMemory(bot: botID, query: query) }
    }
    /// Calls the model; allow up to ~2 minutes.
    public func reflectMemory(botID: String, query: String) async throws -> MemoryReflection {
        try await act(refresh: false) { try await client.reflectMemory(bot: botID, query: query) }
    }
    public func expandMemory(botID: String, ref: String) async throws -> MemoryExpansion {
        try await act(refresh: false) { try await client.expandMemory(bot: botID, ref: ref) }
    }
    public func previewForget(botID: String, query: String) async throws -> ForgetPreview {
        try await act(refresh: false) { try await client.previewForget(bot: botID, query: query) }
    }
    /// Forgets what `preview` listed. Core rejects it when the scope changed since the preview.
    public func forget(botID: String, query: String, preview: ForgetPreview) async throws -> ForgetResult {
        try await act { try await client.forget(bot: botID, query: query, revision: preview.revision) }
    }

    // MARK: Memory retrieval and core memory (owner only)

    /// The embedding and rerank models of memory retrieval. Read only (no state refresh).
    public func retrievalSettings() async throws -> RetrievalView {
        try await act(refresh: false) { try await client.retrievalSettings() }
    }
    /// Saves one item after Core's test request succeeds, or (``RetrievalSaveRequest/useDefault(kind:version:)``) drops the
    /// user's settings. Returns the stored view of both items.
    public func saveRetrieval(_ request: RetrievalSaveRequest) async throws -> RetrievalView {
        try await act(refresh: false) { try await client.saveRetrieval(request) }
    }
    /// The always-loaded core memory of an assistant and of the workspace. Read only.
    public func coreMemory(botID: String) async throws -> CoreMemoryView {
        try await act(refresh: false) { try await client.coreMemory(bot: botID) }
    }
    /// Replaces both lists of one scope; `version` is that scope's ``CoreMemoryEntry/version`` from the last read.
    public func saveCoreMemory(botID: String, scope: CoreMemoryScope, about: [String], topics: [CoreMemoryTopic], version: Int) async throws -> CoreMemoryView {
        try await act(refresh: false) { try await client.saveCoreMemory(bot: botID, scope: scope, about: about, topics: topics, version: version) }
    }

    // MARK: Preview

    public func previewFile(path: String) async throws -> PreviewItem { try await act(refresh: false) { try await client.preview(path: path) } }
    /// Tool-call preview; on failure the caller can fall back to ``PreviewItem/fallback(step:)``.
    public func previewTool(callID: String) async throws -> PreviewItem { try await act(refresh: false) { try await client.preview(callID: callID) } }

    // MARK: Export

    /// The share text of the loaded conversation: `[M/D HH:mm] sender: content` entries joined by blank lines.
    /// Senders: 我 / 系统 / peer name or 同伴助手 / bot name or Agent. Nil when no messages are loaded.
    public func exportTranscript(botID: String, timeZone: TimeZone = .current) -> String? {
        let messages = conversation(for: botID).messages
        guard !messages.isEmpty else { return nil }
        let botName = bot(botID)?.name ?? "助手"
        return messages.map { m in
            let sender: String
            switch m.role {
            case "user": sender = "我"
            case "system": sender = "系统"
            case "peer": sender = (m.a2aPeerID ?? m.senderBotID).flatMap { bot($0)?.name } ?? "同伴助手"
            default: sender = botName
            }
            let time = m.createdAt.map { TimeFormat.formatTime($0, timeZone: timeZone) } ?? ""
            return "[\(time)] \(sender): \(m.content)"
        }.joined(separator: "\n\n")
    }

    /// The full conversation as Markdown, like the web's 下载对话: every message is fetched page by page, so it is
    /// independent of how much is loaded. Entries are `### {sender} · {M/D HH:mm}` + blank line + content, joined by `---`.
    /// Throws "对话已变化，请重新导出" when the Core generation (coreId / privacyEpoch) or the selected agent changes
    /// meanwhile, so content that was forgotten during the export is never written out.
    public func exportMarkdown(botID: String, timeZone: TimeZone = .current) async throws -> (filename: String, content: String) {
        let changed = CoreError(kind: .unsupported, message: "对话已变化，请重新导出")
        guard let initial = sync, selectedBotID == botID else { throw changed }
        let botName = bot(botID)?.name
        func stable(_ s: SyncIdentity) -> Bool { s.coreId == initial.coreId && s.privacyEpoch == initial.privacyEpoch }
        var rows: [AgentMessage] = []
        var after = 0
        do {
            while true {
                let feed = try await client.feed(bot: botID, after: after)
                guard selectedBotID == botID, stable(feed.sync) else { throw changed }
                rows += feed.messages
                guard feed.hasMore, let last = feed.messages.last else { break }
                after = last.seq
            }
            let current = try await client.state(view: .summary)
            guard selectedBotID == botID, stable(current.sync) else { throw changed }
        } catch let e as CoreError where e == changed { throw e }
        catch { throw report(error) }
        let content = rows.map { m in
            let time = m.createdAt.map { TimeFormat.formatTime($0, timeZone: timeZone) } ?? ""
            return "### \(senderLabel(m, botName: botName ?? "助手")) · \(time)\n\n\(m.content)"
        }.joined(separator: "\n\n---\n\n")
        let safe = (botName ?? "").map { "\\/:*?\"<>|".contains($0) ? "_" : String($0) }.joined()
        return ("\(safe.isEmpty ? "NexBot" : safe)-对话.md", content)
    }

    private func senderLabel(_ m: AgentMessage, botName: String) -> String {
        switch m.role {
        case "user": "我"
        case "system": "系统"
        case "peer": (m.a2aPeerID ?? m.senderBotID).flatMap { bot($0)?.name } ?? "同伴助手"
        default: botName
        }
    }
}

// MARK: - Per-assistant model, visible models and unified memory

extension WorkspaceStore {
    /// Sets the assistant's choice for new tasks. An empty model follows the provider default.
    /// Core checks the connection and model selection version, not whether a task is running.
    public func setAgentModel(botID: String, model: String) async throws {
        guard let b = bot(botID) else { throw CoreError(kind: .unsupported, message: "助手不存在") }
        guard let config = state?.config else { throw CoreError(kind: .unsupported, message: "请先配置模型连接") }
        do { try await client.updateModel(id: botID, model: model, provider: config.providerID, endpoint: config.endpoint, version: b.modelSelectionVersion) }
        catch { await refresh(); throw report(error) }
        await refresh()
    }
    /// Saves which models the pickers offer for the current connection (`nil` = all); owner only. `version` is the
    /// ``ModelVisibility/version`` the edit started from (default: the state's current one); a stale one fails with
    /// "显示模型已被修改，请重新打开设置".
    @discardableResult
    public func saveModelVisibility(models: [String]?, version: Int? = nil) async throws -> ModelVisibility {
        guard let config = state?.config else { throw CoreError(kind: .unsupported, message: "请先配置模型连接") }
        let current = version ?? state?.modelVisibility.version ?? 0
        let value: ModelVisibility
        do { value = try await client.saveModelVisibility(provider: config.providerID, endpoint: config.endpoint, models: models, version: current) }
        catch { await refresh(); throw report(error) }
        await refresh()
        return value
    }
    /// Saves the image generation models for the current connection; owner only. `version` is the
    /// ``WorkspaceState/imageModelSelection`` version the edit started from.
    @discardableResult
    public func saveImageModelSelection(models: [String], version: Int) async throws -> ModelVisibility {
        guard let config = state?.config else { throw CoreError(kind: .unsupported, message: "请先配置模型连接") }
        let value: ModelVisibility
        do { value = try await client.saveImageModelSelection(provider: config.providerID, endpoint: config.endpoint, models: models, version: version) }
        catch { await refresh(); throw report(error) }
        await refresh()
        return value
    }
    /// The account-wide memory switch, memory model and lifetime memory token usage. Read only (no state refresh).
    public func memorySummary() async throws -> MemorySummary {
        do { return try await client.memorySummary() } catch { throw report(error) }
    }
    /// Saves the unified memory switch and, when given, the memory model (`""` follows the account default model) and
    /// the backup model or the organizing bot (`""` removes it). `version` is the ``MemorySummary/version`` the caller last saw.
    public func saveMemorySettings(enabled: Bool, model: String? = nil, modelConnectionId: String? = nil, fallbackModel: String? = nil, fallbackConnectionId: String? = nil, organizerBotId: String? = nil, version: Int) async throws -> MemorySummary {
        do { return try await client.saveMemorySettings(enabled: enabled, model: model, modelConnectionId: modelConnectionId, fallbackModel: fallbackModel, fallbackConnectionId: fallbackConnectionId, organizerBotId: organizerBotId, version: version) } catch { throw report(error) }
    }
}

// MARK: - Model providers ("供应商") and reasoning effort

extension WorkspaceStore {
    /// Adds (`id == nil`) or edits a provider; returns its id. An empty key keeps the saved one. Owner only.
    @discardableResult
    public func saveConnection(id: String?, version: Int?, name: String, provider: String, endpoint: String, apiKey: String = "", enabled: Bool? = nil, defaultModel: String? = nil) async throws -> String {
        try await act { try await client.saveConnection(id: id, version: version, name: name, provider: provider, endpoint: endpoint, apiKey: apiKey, enabled: enabled, defaultModel: defaultModel) }
    }
    /// Re-saves a provider unchanged except for `enabled` / `defaultModel`.
    public func updateConnection(_ connection: ModelConnection, enabled: Bool? = nil, defaultModel: String? = nil) async throws {
        try await saveConnection(id: connection.id, version: connection.version, name: connection.name, provider: connection.provider, endpoint: connection.endpoint, enabled: enabled ?? connection.enabled, defaultModel: defaultModel)
    }
    public func setDefaultConnection(id: String, model: String? = nil, version: Int? = nil) async throws {
        try await act { try await client.setDefaultConnection(id: id, model: model, version: version) }
    }
    public func removeConnection(_ connection: ModelConnection) async throws { try await act { try await client.removeConnection(id: connection.id, version: connection.version) } }
    public func saveModelOptions(connectionID: String, model: String, version: Int, imageInput: Bool, reasoning: [ReasoningLevel], contextWindow: Int?, maxOutputTokens: Int?) async throws {
        try await act { try await client.saveModelOptions(connectionID: connectionID, model: model, version: version, imageInput: imageInput, reasoning: reasoning, contextWindow: contextWindow, maxOutputTokens: maxOutputTokens) }
    }
    /// Lists a saved provider's models with its saved key; saves nothing.
    public func listModels(connectionID: String) async throws -> ModelCatalog { try await act(refresh: false) { try await client.listModels(connectionID: connectionID) } }
    public func cliTranslationSettings() async throws -> CliTranslationSettings {
        let settings = try await act(refresh: false) { try await client.cliTranslationSettings() }
        cliTranslationState = settings
        return settings
    }

    public func saveCliTranslationSettings(_ selection: CliTranslationSelection?, version: Int) async throws -> CliTranslationSettings {
        let settings = try await act(refresh: false) { try await client.saveCliTranslationSettings(selection, version: version) }
        cliTranslationState = settings
        return settings
    }

    public func cliNextStepSettings() async throws -> CliNextStepSettings {
        cliNextStepReadGeneration &+= 1
        let readGen = cliNextStepReadGeneration
        let writeGen = cliNextStepWriteGeneration
        let hadInFlightSave = cliNextStepInFlightSaves > 0
        let settings = try await act(refresh: false) { try await client.cliNextStepSettings() }
        if !Task.isCancelled &&
            !hadInFlightSave &&
            cliNextStepInFlightSaves == 0 &&
            cliNextStepWriteGeneration == writeGen &&
            cliNextStepReadGeneration == readGen {
            cliNextStepState = settings
            return settings
        }
        return cliNextStepState ?? settings
    }

    public func saveCliNextStepSettings(enabled: Bool) async throws -> CliNextStepSettings {
        cliNextStepWriteGeneration &+= 1
        cliNextStepReadGeneration &+= 1
        let writeGen = cliNextStepWriteGeneration
        cliNextStepInFlightSaves += 1
        defer { cliNextStepInFlightSaves = max(0, cliNextStepInFlightSaves - 1) }
        let settings = try await act(refresh: false) { try await client.saveCliNextStepSettings(enabled: enabled) }
        if cliNextStepWriteGeneration == writeGen {
            cliNextStepState = settings
            cliNextStepWriteGeneration &+= 1
            cliNextStepReadGeneration &+= 1
            return settings
        }
        return cliNextStepState ?? settings
    }

    /// Saves which models a provider offers (`nil` = every model). `version` is the one the edit started from.
    @discardableResult
    public func saveModelVisibility(connectionID: String, models: [String]?, version: Int) async throws -> ModelVisibility {
        try await act { try await client.saveModelVisibility(connectionID: connectionID, models: models, version: version) }
    }
    /// Saves a provider's image generation models. `version` is the one the edit started from.
    @discardableResult
    public func saveImageModelSelection(connectionID: String, models: [String], version: Int) async throws -> ModelVisibility {
        try await act { try await client.saveImageModelSelection(connectionID: connectionID, models: models, version: version) }
    }
    private func newerModelReceipt(_ botID: String, version: Int) -> AgentModelReceipt? {
        guard let saved = savedAgentModels[botID], saved.model_selection_version > version,
              state?.connections.contains(where: { $0.id == saved.selected_connection && $0.enabled }) == true else { return nil }
        return saved
    }

    public func isSavingAgentModel(_ botID: String) -> Bool { pendingAgentModels[botID] != nil }

    public func agentModelChoice(_ botID: String) -> AgentModelChoice? {
        guard let bot = bot(botID) else { return nil }
        return pendingAgentModels[botID] ?? newerModelReceipt(botID, version: bot.modelSelectionVersion)?.choice
            ?? AgentModelChoice(connectionID: state?.connection(forBot: bot)?.id ?? "", model: bot.selectedModel ?? "", reasoning: bot.selectedReasoning)
    }

    /// Chooses an assistant's provider, model (`""` = that provider's default) and effort (`nil` keeps the stored one).
    public func setAgentModel(botID: String, connectionID: String, model: String, reasoning: String?) async throws {
        let bot = try currentBot(botID)
        try await act { try await client.updateModel(id: botID, connectionID: connectionID, model: model, reasoning: reasoning, version: bot.modelSelectionVersion) }
    }

    /// Show each choice immediately and use the confirmed version for the next write.
    public func chooseAgentModel(_ botID: String, _ choice: AgentModelChoice, onError: @escaping (String) -> Void) {
        guard let bot = bot(botID) else { return }
        let saving = isSavingAgentModel(botID)
        pendingAgentModels[botID] = choice
        guard !saving else { return }
        let version = newerModelReceipt(botID, version: bot.modelSelectionVersion)?.model_selection_version ?? bot.modelSelectionVersion
        Task {
            defer { pendingAgentModels[botID] = nil }
            var expected = version
            var next = choice
            do {
                while true {
                    if let saved = try await act(refresh: false, {
                        try await client.saveAgentModelSelection(id: botID, connectionID: next.connectionID, model: next.model, reasoning: next.reasoning, version: expected)
                    }) {
                        expected = saved.model_selection_version
                        savedAgentModels[botID] = saved
                    } else {
                        await refresh()
                        guard let latest = self.bot(botID) else { return }
                        expected = latest.modelSelectionVersion
                    }
                    guard let pending = pendingAgentModels[botID], pending != next else { return }
                    next = pending
                }
            } catch {
                onError((error as? CoreError)?.message ?? error.localizedDescription)
            }
        }
    }
}

// MARK: - Secrets

extension WorkspaceStore {
    public func listSecrets(query: String? = nil) async throws -> SecretListResponse {
        try await act(refresh: false) { try await client.listSecrets(query: query) }
    }

    public func getSecret(id: String) async throws -> SecretDetailResponse {
        try await act(refresh: false) { try await client.getSecret(id: id) }
    }

    public func patchSecret(
        id: String,
        expectedVersion: Int,
        scene: String? = nil,
        form: SecretForm? = nil,
        values: [String: String]? = nil
    ) async throws -> SecretItemSummary {
        try await act(refresh: false) {
            try await client.patchSecret(id: id, expectedVersion: expectedVersion, scene: scene, form: form, values: values)
        }
    }

    public func deleteSecret(id: String, expectedVersion: Int) async throws -> SecretItemSummary {
        try await act(refresh: false) { try await client.deleteSecret(id: id, expectedVersion: expectedVersion) }
    }

    public func restoreSecret(id: String, expectedVersion: Int) async throws -> SecretItemSummary {
        try await act(refresh: false) { try await client.restoreSecret(id: id, expectedVersion: expectedVersion) }
    }

    public func createRevealTicket(id: String) async throws -> SecretTicketResponse {
        try await act(refresh: false) { try await client.createRevealTicket(id: id) }
    }

    public func submitSecretRequest(requestId: String, values: [String: String]) async throws -> SecretSubmitResponse {
        try await act { try await client.submitSecretRequest(requestId: requestId, values: values) }
    }

    public func dismissSecretRequest(requestId: String) async throws {
        try await act { try await client.dismissSecretRequest(requestId: requestId) }
    }

    public func revealSecretRequest(requestId: String) async throws -> SecretRevealResponse {
        try await act(refresh: false) { try await client.revealSecretRequest(requestId: requestId) }
    }
}

extension WorkspaceStore {
    public func setDailyPanel(_ action: DailyPanelAction) async throws {
        try await act { try await client.setDailyPanel(action) }
    }

    @discardableResult
    public func saveTodo(_ item: TodoItem, attachmentIds: [String]? = nil) async throws -> TodoItem {
        var draft = item
        if draft.date.isEmpty && !supportsTodoInbox { draft.date = todoToday }
        return try await mutateTodos { try await client.saveTodo(draft, attachmentIds: attachmentIds) }
    }

    public func actOnTodo(_ item: TodoItem, _ action: String, feedback: String? = nil) async throws {
        try await mutateTodos { try await client.performTodoAction(TodoAction(item, action: action, feedback: feedback)) }
    }

    public func moveTodosToToday(_ items: [TodoItem]) async throws -> TodoMoveResult {
        guard let generation = sync else { throw CancellationError() }
        let today = todoToday
        let editable = items.filter { !$0.runningAI }
        return try await mutateTodos {
            var result = TodoMoveResult()
            for item in editable {
                try Task.checkCancellation()
                guard sync?.sameGeneration(as: generation) == true else { throw CancellationError() }
                do {
                    _ = try await client.saveTodo(item.rescheduled(to: today))
                    result.moved += 1
                } catch {
                    let failure = CoreError.wrap(error)
                    if failure.isCancellation || failure.endsSession || failure.kind == .identityChanged || failure.code == "identity_unavailable" {
                        throw error
                    }
                    result.failed += 1
                    if failure.status == 409 {
                        result.unattempted = editable.count - result.moved - result.failed
                        break
                    }
                }
            }
            return result
        }
    }

    public func batchActOnTodos(_ items: [TodoItem], action: String) async throws -> TodoBatchResult {
        let eligible = items.filter { item in
            if action == "complete" { return !item.runningAI && item.status != "done" }
            if action == "reopen" { return !item.runningAI && item.status == "done" }
            return true
        }
        return try await runTodoBatch(eligible, skipped: items.count - eligible.count) { item in
            try await self.client.performTodoAction(TodoAction(item, action: action))
        }
    }

    public func batchUpdateTodos(_ items: [TodoItem], date: String? = nil, priority: String? = nil) async throws -> TodoBatchResult {
        let editable = items.filter { !$0.runningAI }
        return try await runTodoBatch(editable, skipped: items.count - editable.count) { item in
            var draft = item
            if let date { draft.date = (date.isEmpty && !self.supportsTodoInbox) ? self.todoToday : date }
            if let priority { draft.priority = priority }
            _ = try await self.client.saveTodo(draft)
        }
    }

    private func runTodoBatch(_ targets: [TodoItem], skipped: Int, work: @escaping @MainActor (TodoItem) async throws -> Void) async throws -> TodoBatchResult {
        guard let generation = sync else { throw CancellationError() }
        guard !targets.isEmpty else { return TodoBatchResult(skipped: skipped) }
        return try await mutateTodos {
            var result = TodoBatchResult(skipped: skipped)
            for item in targets {
                try Task.checkCancellation()
                guard sync?.sameGeneration(as: generation) == true else { throw CancellationError() }
                do {
                    try await work(item)
                    result.done += 1
                } catch {
                    let failure = CoreError.wrap(error)
                    if failure.isCancellation || failure.endsSession || failure.kind == .identityChanged || failure.code == "identity_unavailable" {
                        throw error
                    }
                    result.failed += 1
                    if failure.status == 409 {
                        result.unattempted = targets.count - result.done - result.failed
                        break
                    }
                }
            }
            return result
        }
    }

    private func mutateTodos<T: Sendable>(_ operation: @MainActor () async throws -> T) async throws -> T {
        guard let generation = sync else { throw CancellationError() }
        let result: Result<T, Error>
        do { result = .success(try await operation()) }
        catch is CancellationError { result = .failure(CancellationError()) }
        catch { result = .failure(report(error)) }
        if sync?.sameGeneration(as: generation) == true {
            // Also reconcile partial bulk saves and version conflicts.
            let previous = todoListRevision
            await refresh()
            if sync?.sameGeneration(as: generation) == true {
                if previous == todoListRevision { invalidateTodoList() }
                try? await loadTodos()
            }
        }
        let value = try result.get()
        guard sync?.sameGeneration(as: generation) == true else { throw CancellationError() }
        return value
    }
}
