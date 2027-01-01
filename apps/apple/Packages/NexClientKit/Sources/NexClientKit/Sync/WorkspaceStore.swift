import Foundation
import Observation

public enum ConnectionStatus: Sendable, Equatable {
    /// First connect, nothing loaded yet.
    case connecting
    case connected
    /// The link dropped; private content is hidden until the next successful sync.
    case resyncing
}

/// Timing knobs. Defaults are the values from the design; tests shrink them.
public struct SyncTiming: Sendable {
    public var debounce: Double = 0.15
    public var fallbackInterval: Double = 10
    public var backoff = Backoff()
    public init(debounce: Double = 0.15, fallbackInterval: Double = 10, backoff: Backoff = Backoff()) {
        self.debounce = debounce; self.fallbackInterval = fallbackInterval; self.backoff = backoff
    }
}

/// Why a signed-in session ended.
public struct SessionEnd: Sendable, Equatable {
    public var message: String
    /// The stored credential must be deleted (401/403/409 or a `revoked` event).
    public var deleteCredential: Bool
}

/// Authoritative verdict returned by the background Daemon when GUI hits 401 / SSE `revoked` / CLI 4401 (R05).
public enum SessionAuthResolution: Sendable, Equatable {
    case useNewerToken(StoredCredential)
    case valid
    case invalidated(reason: String)
    case networkError
}

/// Owns the `/api/state` snapshot, the sync identity, the SSE lifecycle and the per-bot ``ConversationStore``s.
@MainActor @Observable
public final class WorkspaceStore {
    public static let resyncMessage = "正在重新同步…"
    public static let expiredMessage = "此设备的登录已过期或被撤销，请重新连接。"

    /// The Core client. Its bearer token changes when the session is refreshed (see ``enableSessionRefresh(expiresAt:coreID:persist:)``),
    /// so read it at call time instead of keeping a copy.
    public private(set) var client: CoreClient
    public let libraryDeletions = LibraryDeletions()
    /// Latest snapshot; nil until the first sync and while resyncing.
    public private(set) var state: WorkspaceState? { didSet { updateFirstCreatedBot() } }
    private var cachedBots: [Bot] = [] { didSet { updateFirstCreatedBot() } }
    /// ``Bot/firstCreatedID(in:)`` of ``bots``: every avatar asks for it, so rows must not each scan the directory.
    public private(set) var firstCreatedBotID: String?
    private func updateFirstCreatedBot() {
        let next = Bot.firstCreatedID(in: bots)
        if firstCreatedBotID != next { firstCreatedBotID = next }
    }
    /// What this workspace's Bots have handed to NexAgent.
    @ObservationIgnored public let collaborations = BotCollaborationFeed()
    public private(set) var sync: SyncIdentity?
    /// The newest invalidation may precede the HTTP snapshot, especially on a slow connection.
    public private(set) var pendingGeneration: SyncIdentity?
    public private(set) var workspaceGeneration = 0
    var cacheSessionID: String?
    var diskCacheScope: String?
    public var contentCacheScope: String? { diskCacheScope }
    private var retainedAgentScope: String?
    public var agentWorkspaceScope: String? { retainedAgentScope ?? diskCacheScope }
    private static let savedScopePrefix = "nexbot.lastCacheScope.v1:"
    private static let botsCacheKey = "bots-list"
    private struct StoredBots: Codable, Sendable { var bots: [Bot]; var savedAt: Int }
    public private(set) var connection: ConnectionStatus = .connecting
    /// Human-readable status such as "正在重新同步…"; nil when healthy.
    public private(set) var notice: String?
    public var financeBotID: String? { bots.first(where: \.startsNewTopic)?.id }
    /// The bot whose conversation is kept in sync. Set with ``select(_:)``.
    public private(set) var selectedBotID: String?
    public static let defaultMaxClientSessions = 10
    public private(set) var sessions: [ClientSession] = []
    public private(set) var managedDevices: [ManagedDevice] = []
    public private(set) var currentSessionID: String?
    public private(set) var maxClientSessions: Int = WorkspaceStore.defaultMaxClientSessions
    /// The signed-in NexorAI account (display name), loaded when the store starts; nil until then or if unavailable.
    public private(set) var account: AccountStatus?
    /// Changing a model can leave translation enabled while invalidating its result text.
    public internal(set) var cliTranslationState: CliTranslationSettings?
    public var cliTranslationEnabled: Bool? { cliTranslationState.map { $0.version > 0 && $0.available } }
    var pendingAgentModels: [String: AgentModelChoice] = [:]
    var savedAgentModels: [String: AgentModelReceipt] = [:]
    /// Called once when the session ends (expired, revoked, identity unavailable).
    @ObservationIgnored private var memoryEpochs: [String: Int] = [:]
    @ObservationIgnored internal var nicknameMutationSerial = 0
    @ObservationIgnored internal var committedUserProfile: UserProfile?
    @ObservationIgnored private var accountStatusResolved = false
    @ObservationIgnored private var accountStatusUnavailable = false
    @ObservationIgnored private var accountLoadTask: Task<Void, Never>?
    @ObservationIgnored public var onSessionEnded: (@MainActor (SessionEnd) -> Void)?
    @ObservationIgnored var onAccountStatusLoaded: (@MainActor (AccountStatus) -> Void)?
    @ObservationIgnored var onAccountStatusUnavailable: (@MainActor () -> Void)?
    @ObservationIgnored var onAccountStatusFailed: (@MainActor (CoreError) -> Void)?
    @ObservationIgnored var onUserProfileUpdated: (@MainActor (UserProfile) -> Void)?
    /// Local OS notification hook for new approvals and unread replies on non-active bots.
    @ObservationIgnored public var onNotify: (@MainActor (_ title: String, _ body: String, _ botID: String, _ kind: BotNotificationKind) -> Void)?
    /// Rich local OS notification hook carrying Core-aligned metadata (`stage`, `request`, `durationMs`).
    @ObservationIgnored public var onNotifyDetails: (@MainActor (_ title: String, _ body: String, _ botID: String, _ kind: BotNotificationKind, _ details: BotNotificationDetails) -> Void)?
    /// Fired when Bot approvals resolve/expire or a Bot conversation becomes read, so delivered notifications are withdrawn.
    @ObservationIgnored public var onWithdrawNotifications: (@MainActor (_ requestIDs: [String], _ botIDs: [String]) -> Void)?
    /// Parses the newest messages off the main thread before they are published, so opening a chat does not have to do
    /// it inside the push animation. Set by the phone app; answers at once for messages it has already seen.
    @ObservationIgnored public var prepareMessages: (@Sendable ([AgentMessage]) async -> Void)?
    /// More than fill a phone screen; older rows are prepared after the chat is open.
    private static let preparedMessages = 12
    @ObservationIgnored private var notifiedApprovalIDs: Set<String> = []
    @ObservationIgnored private var notifiedApprovalOrder: [String] = []
    @ObservationIgnored private var notifiedBotSeqs: [String: Int] = [:]
    @ObservationIgnored private var streamOpenedAt: Date?

    @ObservationIgnored private var topicWindows: [String: [AgentMessage]] = [:]
    /// Topic windows kept through a privacy update that still have to be read again from their first row.
    @ObservationIgnored private var staleTopicKeys: Set<String> = []
    @ObservationIgnored private var privacyDeadline: Task<Void, Never>?
    /// Rises when such a window could not be read again in time and must leave the screen.
    public private(set) var expiredTopics = 0

    func staleTopicStart(botID: String, topicID: String) -> Int? {
        let key = botID + ":" + topicID
        return staleTopicKeys.contains(key) ? topicWindows[key]?.first?.seq : nil
    }
    func didRereadTopic(_ messages: [AgentMessage], botID: String, topicID: String) {
        let key = botID + ":" + topicID
        if staleTopicKeys.remove(key) != nil { topicWindows[key] = Array(messages.suffix(250)) }
    }
    @ObservationIgnored private var recentTopicKeys: [String] = []
    private var topicDrafts: [String: String] = [:]
    private var editingTopicMessageIDs: [String: String] = [:]
    private var pendingTopicInputs: [String: TopicInput] = [:]
    private var sendingTopicBots: Set<String> = []

    private static func topicStateKey(botID: String, topicID: String?) -> String {
        botID + ":" + (topicID ?? "new")
    }

    public func topicDraft(botID: String, topicID: String?) -> String {
        topicDrafts[Self.topicStateKey(botID: botID, topicID: topicID)] ?? ""
    }

    public func setTopicDraft(_ text: String, botID: String, topicID: String?) {
        let key = Self.topicStateKey(botID: botID, topicID: topicID)
        if text.isEmpty { topicDrafts.removeValue(forKey: key) }
        else { topicDrafts[key] = text }
    }

    public func editingTopicMessageID(botID: String, topicID: String?) -> String? {
        editingTopicMessageIDs[Self.topicStateKey(botID: botID, topicID: topicID)]
    }

    public func setEditingTopicMessageID(_ messageID: String?, botID: String, topicID: String?) {
        let key = Self.topicStateKey(botID: botID, topicID: topicID)
        if let messageID, !messageID.isEmpty { editingTopicMessageIDs[key] = messageID }
        else { editingTopicMessageIDs.removeValue(forKey: key) }
    }

    public func cancelTopicEdit(botID: String, topicID: String?) {
        let key = Self.topicStateKey(botID: botID, topicID: topicID)
        editingTopicMessageIDs.removeValue(forKey: key)
        topicDrafts.removeValue(forKey: key)
        pendingTopicInputs.removeValue(forKey: key)
    }

    public func pendingTopicInput(botID: String, topicID: String?) -> TopicInput? {
        pendingTopicInputs[Self.topicStateKey(botID: botID, topicID: topicID)]
    }

    public func setPendingTopicInput(_ input: TopicInput?, botID: String, topicID: String?) {
        let key = Self.topicStateKey(botID: botID, topicID: topicID)
        if let input { pendingTopicInputs[key] = input }
        else { pendingTopicInputs.removeValue(forKey: key) }
    }

    public func isTopicSending(botID: String) -> Bool {
        sendingTopicBots.contains(botID)
    }

    public func setTopicSending(_ sending: Bool, botID: String) {
        if sending { sendingTopicBots.insert(botID) }
        else { sendingTopicBots.remove(botID) }
    }

    /// Refreshes the full compact topic directory for `botID` without overwriting it with single-topic fetches.
    public func refreshTopics(for botID: String) async {
        guard connection == .connected, let expectedSync = sync else { return }
        guard let fetched = try? await client.financeTopics(botID: botID) else { return }
        guard sync?.sameGeneration(as: expectedSync) == true else { return }
        conversation(for: botID).setTopics(reconcileOptimisticTopics(fetched, botID: botID))
    }

    private func discardTopicDrafts(for botID: String) {
        let prefix = botID + ":"
        topicDrafts = topicDrafts.filter { !$0.key.hasPrefix(prefix) }
        editingTopicMessageIDs = editingTopicMessageIDs.filter { !$0.key.hasPrefix(prefix) }
        pendingTopicInputs = pendingTopicInputs.filter { !$0.key.hasPrefix(prefix) }
    }

    public func cachedTopicMessages(botID: String, topicID: String) -> [AgentMessage] {
        topicWindows[botID + ":" + topicID] ?? []
    }

    public func rememberTopicMessages(_ messages: [AgentMessage], botID: String, topicID: String, generation: SyncIdentity) {
        guard sync?.sameGeneration(as: generation) == true else { return }
        let key = botID + ":" + topicID
        topicWindows[key] = Array(messages.suffix(250))
        recentTopicKeys.removeAll { $0 == key }
        recentTopicKeys.append(key)
        if recentTopicKeys.count > 12 { topicWindows.removeValue(forKey: recentTopicKeys.removeFirst()) }
    }

    @ObservationIgnored var feishuGroupLists: [String: (expires: Date, value: FeishuGroupList)] = [:]

    @ObservationIgnored private var assetEpoch = 0
    @ObservationIgnored private var localAssets: [String: (expires: Date, data: Data, filename: String)] = [:]
    @ObservationIgnored private var botAvatars: [String: Data] = [:]
    @ObservationIgnored private var botAvatarOrder: [String] = []
    @ObservationIgnored private var botAvatarInFlight: [String: Task<Data, Error>] = [:]

    func cachedAsset(_ key: String, load: () async throws -> (data: Data, filename: String)) async throws -> (data: Data, filename: String) {
        let now = Date()
        if let cached = localAssets[key], cached.expires > now { return (cached.data, cached.filename) }
        let epoch = assetEpoch
        let result = try await load()
        guard assetEpoch == epoch else { throw CancellationError() }
        if result.data.count <= 2 * 1024 * 1024 {
            localAssets = localAssets.filter { $0.value.expires > now }
            if localAssets.count >= 16, let oldest = localAssets.min(by: { $0.value.expires < $1.value.expires })?.key {
                localAssets.removeValue(forKey: oldest)
            }
            localAssets[key] = (Date().addingTimeInterval(300), result.data, result.filename)
        }
        return result
    }

    func storeBotAvatar(_ id: String, data: Data) {
        guard !data.isEmpty, data.count <= CoreClient.botAvatarMaxBytes else { return }
        botAvatars[id] = data
        botAvatarOrder.removeAll { $0 == id }
        botAvatarOrder.append(id)
        while botAvatarOrder.count > 12 {
            let evicted = botAvatarOrder.removeFirst()
            botAvatars.removeValue(forKey: evicted)
        }
    }

    func cachedBotAvatar(_ id: String, load: @escaping @MainActor () async throws -> Data) async throws -> Data {
        if let cached = botAvatars[id] {
            botAvatarOrder.removeAll { $0 == id }
            botAvatarOrder.append(id)
            return cached
        }
        if let existing = botAvatarInFlight[id] {
            return try await existing.value
        }
        let epoch = assetEpoch
        let task = Task<Data, Error> { @MainActor in
            let data = try await load()
            guard self.assetEpoch == epoch else { throw CancellationError() }
            self.storeBotAvatar(id, data: data)
            return data
        }
        botAvatarInFlight[id] = task
        defer {
            if botAvatarInFlight[id] == task { botAvatarInFlight.removeValue(forKey: id) }
        }
        return try await task.value
    }

    func clearLocalAssets() {
        // Also purge the previous Core/privacy generation's statistics and pending responses.
        client.statsCache.reset()
        cancelTodoRead()
        invalidateTodoList()
        publishedTodoRevision = nil
        publishedTodos = nil
        assetEpoch += 1
        localAssets.removeAll()
        botAvatars.removeAll()
        botAvatarOrder.removeAll()
        for task in botAvatarInFlight.values { task.cancel() }
        botAvatarInFlight.removeAll()
        feishuGroupLists.removeAll()
    }

    public struct TodoListRevision: Equatable, Sendable {
        let sync: SyncIdentity
        let date: String
        let todoRev: Int?
        let invalidation: Int
        let generation: Int

        func sameDay(as other: Self) -> Bool { generation == other.generation && sync.coreId == other.sync.coreId && date == other.date }

        public static func == (lhs: Self, rhs: Self) -> Bool {
            lhs.sameDay(as: rhs) && lhs.invalidation == rhs.invalidation && lhs.todoRev == rhs.todoRev
                && (lhs.todoRev != nil || lhs.sync.cursor == rhs.sync.cursor)
        }
    }

    // Drafts live with this signed-in account, including while its state snapshot is offline.
    public var todoSearch = ""
    public var todoQuickTitle = ""
    public var todoQuickDate: String?
    @ObservationIgnored private var todoDraftIdentity: SyncIdentity?

    func clearTodoDrafts() {
        todoSearch = ""
        todoQuickTitle = ""
        todoQuickDate = nil
        todoDraftIdentity = nil
    }

    private func scopeTodoDrafts(to next: SyncIdentity) {
        if let old = todoDraftIdentity {
            if next.isOlder(than: old) { return }
            if !next.canKeepWorkspace(after: old) { clearTodoDrafts() }
        }
        todoDraftIdentity = next
    }

    public var supportsTodoInbox: Bool { state?.todoSummary != nil }
    public var todoToday: String { state?.todoSummary?.date ?? TodoDates.key(now()) }
    public var todoListRevision: TodoListRevision? {
        sync.map { TodoListRevision(sync: $0, date: todoToday, todoRev: state?.todoSummary?.rev, invalidation: todoInvalidation, generation: workspaceGeneration) }
    }
    private var publishedTodos: [TodoItem]?
    public private(set) var todoPublication = 0
    public private(set) var todoLoadError: String?
    private var todoInvalidation = 0
    private var loadedTodoRevision: TodoListRevision?
    private var publishedTodoRevision: TodoListRevision?
    @ObservationIgnored private var todoLoad: (revision: TodoListRevision, task: Task<Void, Error>)?
    @ObservationIgnored private var midnightTask: Task<Void, Never>?

    public var currentTodoItems: [TodoItem]? {
        guard let revision = todoListRevision, loadedTodoRevision == revision else { return nil }
        return todoItems
    }

    public var todoItems: [TodoItem]? {
        guard let revision = todoListRevision, publishedTodoRevision?.sameDay(as: revision) == true else { return nil }
        return publishedTodos
    }

    private func cancelTodoRead() {
        todoLoad?.task.cancel()
        todoLoad = nil
    }

    func invalidateTodoList() {
        todoInvalidation += 1
        loadedTodoRevision = nil
        todoLoadError = nil
    }

    public func loadTodos() async throws {
        guard let generation = sync else { throw CancellationError() }
        while let latest = todoListRevision, generation.sameGeneration(as: latest.sync) {
            try Task.checkCancellation()
            if loadedTodoRevision == latest { return }
            guard let pending = todoLoad else { return try await startTodoRead(latest).value }
            if pending.revision == latest { return try await pending.task.value }
            // Only a still-interested caller starts a follow-up. Re-read the key after the await.
            do { try await pending.task.value }
            catch {
                let failure = CoreError.wrap(error)
                if failure.isCancellation || failure.endsSession || failure.status == 403 { throw error }
            }
        }
        throw CancellationError()
    }

    private func startTodoRead(_ requested: TodoListRevision) -> Task<Void, Error> {
        todoLoadError = nil
        let task = Task { [client] in
            defer { if !Task.isCancelled { todoLoad = nil } }
            do {
                let items = try await client.todos()
                try Task.checkCancellation()
                guard let latest = todoListRevision, requested.sameDay(as: latest) else { return }
                publishedTodos = items
                publishedTodoRevision = requested
                todoPublication += 1
                loadedTodoRevision = requested == latest ? requested : nil
            } catch {
                guard !Task.isCancelled, let latest = todoListRevision,
                      requested.sync.sameGeneration(as: latest.sync) else { throw CancellationError() }
                let failure = report(error)
                if failure.status == 403 {
                    publishedTodos = nil
                    publishedTodoRevision = nil
                    loadedTodoRevision = nil
                }
                if !failure.isCancellation && (latest == requested || failure.endsSession || failure.status == 403) { todoLoadError = failure.message }
                throw failure
            }
        }
        todoLoad = (requested, task)
        return task
    }

    public var bots: [Bot] { state?.bots ?? cachedBots }

    public func feishuReceiverID(selection: String) -> String {
        bots.contains(where: { $0.id == selection }) ? selection : ""
    }
    public private(set) var optimisticallyHiddenApprovalIDs: Set<String> = []
    public private(set) var approvalErrors: [String: String] = [:]

    public func approvalError(for botID: String) -> String? {
        approvalErrors[botID]
    }

    public func clearApprovalError(for botID: String) {
        approvalErrors.removeValue(forKey: botID)
    }

    public var approvals: [Approval] {
        (state?.approvals ?? []).filter { !optimisticallyHiddenApprovalIDs.contains($0.id) }
    }
    public func approvalRules(botID: String) -> [ApprovalRule] { state?.approvalRules.filter { $0.botID == botID } ?? [] }
    public var pendingApprovalCount: Int { approvals.count }
    public func bot(_ id: String) -> Bot? { bots.first { $0.id == id } }
    public func hasTopics(for botID: String) -> Bool {
        (bot(botID)?.topicCount ?? 0) > 0
    }

    @ObservationIgnored private let timing: SyncTiming
    @ObservationIgnored private var conversations: [String: ConversationStore] = [:]
    @ObservationIgnored private var serial = 0
    @ObservationIgnored private var started = false
    @ObservationIgnored private(set) var ended = false
    @ObservationIgnored private var streamTask: Task<Void, Never>?
    @ObservationIgnored private var timerTask: Task<Void, Never>?
    @ObservationIgnored private var debounceTask: Task<Void, Never>?
    @ObservationIgnored private var botsSaveTask: Task<Void, Never>?
    @ObservationIgnored private var botPrefetchTask: Task<Void, Never>?
    @ObservationIgnored private var lastSavedBotsSig: String?
    @ObservationIgnored private var prefetchedBots: [String: String] = [:]
    @ObservationIgnored private var lastEventID: String?
    @ObservationIgnored private var lastFrame: Date?
    @ObservationIgnored private var chatVisible = true
    @ObservationIgnored private var visibleResources: Set<String> = []

    public func setResourceVisible(_ resource: String, _ visible: Bool) {
        let changed = visible ? visibleResources.insert(resource).inserted : visibleResources.remove(resource) != nil
        if changed { serial += 1; restartRefresh() }
    }
    @ObservationIgnored private var activeTopic: (bot: String, id: String)?
    @ObservationIgnored private var latestEntryBotID: String?
    @ObservationIgnored private var needsLiveCatchUp = true
    @ObservationIgnored private var refreshQueued = false
    @ObservationIgnored private var refreshRunning = false
    @ObservationIgnored private var lastRefreshStartedAt: Date = .distantPast
    private struct OptimisticMainRead {
        let through: Int
        let clearedMainUnread: Int
        let recordedAt: Date
    }
    private struct OptimisticTopicRead {
        let botID: String
        let topicID: String
        let through: Int
        let clearedUnread: Int
        let isExternalGroup: Bool
        let baselineCursor: Int?
        let expectedBotTopicUnread: Int
        let recordedAt: Date
    }
    struct BotPreviewSnapshot {
        let lastMessage: JSONValue?
        let lastMessageKind: JSONValue?
        let lastMessageAt: JSONValue?
        let lastMessageIsKnowledgeReminder: JSONValue?
    }
    @ObservationIgnored private var optimisticMainReads: [String: OptimisticMainRead] = [:]
    @ObservationIgnored private var optimisticTopicReads: [String: OptimisticTopicRead] = [:]
    private static let optimisticReadTTL: TimeInterval = 15
    public private(set) var topicLiveReplies: [StreamingText] = []
    public private(set) var topicRecovery = 0
    @ObservationIgnored var topicCatchUpRequired = true

    func didSyncTopic(botID: String, conversationID: String) {
        if activeTopic?.bot == botID && activeTopic?.id == conversationID { topicCatchUpRequired = false }
    }
    @ObservationIgnored private var streamEpoch = 0
    @ObservationIgnored private var tokenGeneration = 0
    /// Monotonic `(loginGeneration, tokenVersion)` currently bound to `client` (R05).
    public private(set) var sessionVersion = SessionVersion(loginGeneration: 0, tokenVersion: 0)
    /// True on macOS desktop when the background Daemon is the SOLE `/api/auth/refresh` refresher (R05).
    /// Remains false on iOS and no-executor builds so their existing refresher keeps running.
    @ObservationIgnored public var externalSessionAuthority = false
    /// Consulted before ending the session when `externalSessionAuthority == true` (R05).
    @ObservationIgnored public var onAuthCheckRequired: (@MainActor (SessionVersion) async -> SessionAuthResolution)?
    @ObservationIgnored private var authCheckTask: Task<SessionAuthResolution, Never>?
    @ObservationIgnored private var refreshTask: Task<Void, Never>?
    @ObservationIgnored private var sessionExpiry: Double?
    @ObservationIgnored private var refreshCeiling: Double?
    @ObservationIgnored private var sessionCoreID: String?
    /// The Core a saved login belongs to, until the first sync confirms it (see ``AppModel/resumesFromSavedLogin``).
    @ObservationIgnored var unverifiedCoreID: String?
    @ObservationIgnored private var persistRefresh: (@MainActor (LoginSession) async -> Void)?
    /// Clock for the refresh policy; tests replace it.
    @ObservationIgnored var now: @Sendable () -> Date = { Date() }

    /// `chatVisible` is what the first request asks for; see ``setChatVisible(_:)``.
    public init(client: CoreClient, timing: SyncTiming = SyncTiming(), chatVisible: Bool = true) {
        self.client = client; self.timing = timing; self.chatVisible = chatVisible
        libraryDeletions.configure { [weak self] id in
            guard let self else { return {} }
            return self.makeLibraryDeleteOperation(id: id)
        }
    }

    /// Reads the live client at flush time so token rotations are honored and a
    /// stale-token or cross-generation 401 cannot terminate an active session.
    private func makeLibraryDeleteOperation(id: String) -> @MainActor @Sendable () async throws -> Void {
        guard !ended else { return {} }
        let currentClient = self.client
        let capturedTokenGen = self.tokenGeneration
        let capturedSessionVersion = self.sessionVersion
        let capturedWorkspaceGen = self.workspaceGeneration
        return { [weak self] in
            do {
                try await currentClient.deleteLibraryMemory(id: id)
            } catch {
                let e = CoreError.wrap(error)
                guard let self, !self.ended, self.workspaceGeneration == capturedWorkspaceGen else {
                    throw e
                }
                if e.status == 401 {
                    if self.externalSessionAuthority {
                        let resolution = await self.verifyAuthWithAuthority(forVersion: capturedSessionVersion)
                        switch resolution {
                        case .useNewerToken, .valid:
                            throw CoreError(kind: .http, message: "登录状态已更新，请重试")
                        case .networkError:
                            throw CoreError(kind: .network, message: "网络异常，请重试")
                        case .invalidated:
                            throw e
                        }
                    } else {
                        if let task = self.refreshTask { await task.value }
                        if capturedTokenGen != self.tokenGeneration || self.ended {
                            throw CoreError(kind: .http, message: "登录状态已更新，请重试")
                        }
                        throw self.report(e)
                    }
                }
                throw self.report(e)
            }
        }
    }

    public func memoryFeed() async throws -> MemoryFeed {
        do { return try await client.memoryFeed() }
        catch { throw report(error) }
    }

    public func memoryDetail(id: String) async throws -> MemoryDetail {
        do { return try await client.memoryDetail(id: id) }
        catch { throw report(error) }
    }

    deinit { midnightTask?.cancel() }

    /// The (cached) conversation for a bot. Drafts and the send retry record live as long as the store.
    public func conversation(for botID: String) -> ConversationStore {
        if let c = conversations[botID] { return c }
        let c = ConversationStore(botID: botID, workspace: self); conversations[botID] = c; return c
    }

    public func isWaitingExternalReply(botID: String) -> Bool {
        guard let bot = bot(botID),
              bot.isExternalBot,
              bot.externalWakeStatus != "failed",
              bot.externalWakeStatus != "disabled",
              connection == .connected else { return false }
        return conversations[botID]?.isWaitingExternalReply == true
    }

    private func armConversationEntry(_ botID: String) {
        let conv = conversation(for: botID)
        if latestEntryBotID == botID {
            conv.prepareBottomEntry()
        } else if let bot = self.bot(botID), bot.unreadCount > 0 {
            let mainUnread = max(0, bot.unreadCount - bot.topicUnreadCount)
            conv.prepareUnreadJump(readSeq: bot.readSeq, mainUnread: mainUnread, topicUnread: bot.topicUnreadCount)
        } else {
            conv.prepareBottomEntry()
        }
    }

    /// Chooses the open conversation and loads it.
    public func select(_ botID: String?) {
        if latestEntryBotID != botID { latestEntryBotID = nil }
        // Choosing another contact (or none) leaves a search-result view; the open conversation keeps it. Use ``showLatest(botID:)``
        // to leave it deliberately.
        for (id, c) in conversations where id != botID && c.focusedMessageID != nil { leaveHistory(id, reload: false) }
        guard botID != selectedBotID else { return }
        if let botID {
            armConversationEntry(botID)
        }
        selectedBotID = botID
        if let botID {
            hydrateCachedHistory(for: botID)
            if let conv = conversations[botID], conv.isActive, !conv.messages.isEmpty,
               conv.pendingUnreadReadSeq == nil, conv.pendingUnreadTopicCount == 0 {
                conv.triggerMarkReadIfNeeded()
            }
        }
        // Behind another page neither the stream nor the snapshot depends on the selection; ``setChatVisible(_:)`` loads it.
        if started, chatVisible { openStream(); scheduleRefresh(after: 0) }
    }

    public func setChatVisible(_ visible: Bool) {
        guard chatVisible != visible else { return }
        chatVisible = visible
        if visible, let botID = selectedBotID,
           conversation(for: botID).pendingUnreadReadSeq == nil,
           conversation(for: botID).pendingUnreadTopicCount == 0 {
            armConversationEntry(botID)
        }
        serial += 1
        if started { openStream(); restartRefresh() }
    }

    public func watchTopic(botID: String, conversationID: String?) {
        let id = conversationID ?? ""
        guard activeTopic?.bot != botID || activeTopic?.id != id else { return }
        activeTopic = (botID, id)
        topicLiveReplies = []
        serial += 1
        if started { openStream(); restartRefresh() }
    }

    public func leaveTopics(botID: String) {
        guard activeTopic?.bot == botID else { return }
        activeTopic = nil
        topicLiveReplies = []
        serial += 1
        if started { openStream(); restartRefresh() }
    }

    public func updateTopicLiveReplies(_ replies: [StreamingText], botID: String, conversationID: String) {
        guard activeTopic?.bot == botID, activeTopic?.id == conversationID else { return }
        topicLiveReplies = replies.map { reply in
            if let live = topicLiveReplies.first(where: { $0.taskId == reply.taskId }), live.text.hasPrefix(reply.text) { return live }
            return reply
        }
    }

    /// Opens the conversation around a search hit: the window from 40 messages before it to 60 from it, see
    /// ``ConversationStore/focusedMessageID``. If the message is forgotten or archived meanwhile, the latest messages load instead.
    public func openSearchResult(_ match: ConversationMatch) {
        latestEntryBotID = nil
        for (id, c) in conversations where id != match.botID && c.focusedMessageID != nil { leaveHistory(id, reload: false) }
        serial += 1
        let conv = conversation(for: match.botID)
        conv.reset()
        conv.focusedMessageID = match.id
        selectedBotID = match.botID
        if started { openStream(); scheduleRefresh(after: 0) }
    }

    /// Ends the search-result view of `botID` and loads the latest messages.
    public func showLatest(botID: String) { leaveHistory(botID) }

    /// A tap is an explicit request for the latest reply, even for an already open chat.
    public func openLatestChat(botID: String) {
        leaveHistory(botID, reload: false)
        latestEntryBotID = botID
        if selectedBotID == botID { armConversationEntry(botID) }
        else { select(botID) }
        serial += 1
        if started, chatVisible { restartRefresh() }
    }

    /// Returns true when `botID` was in a search-result view.
    @discardableResult
    func leaveHistory(_ botID: String, reload: Bool = true) -> Bool {
        guard let conv = conversations[botID], conv.focusedMessageID != nil else { return false }
        serial += 1
        conv.reset()
        conv.focusedMessageID = nil
        if reload, started, selectedBotID == botID { scheduleRefresh(after: 0) }
        return true
    }

    // MARK: Lifecycle

    /// Re-opens the last confirmed durable scope for this login before the first Core sync returns.
    func restoreDiskCacheScope() {
        guard diskCacheScope == nil, let sessionID = cacheSessionID, !sessionID.isEmpty,
              let saved = UserDefaults.standard.string(forKey: Self.savedScopePrefix + sessionID),
              saved.utf8.count == 64,
              saved.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }) else { return }
        diskCacheScope = saved
        // The launch screen waits for this list, so authorize and read in one step.
        Task { [weak self] in
            await LocalContentCache.shared.authorize(saved, cleanup: false)
            await self?.restoreCachedBots(scope: saved)
        }
    }

    /// Opens the event stream and the fallback timer. A warm start waits for the stream's sync revision.
    public func start() {
        guard !ended, !started else { return }
        started = true
        restoreDiskCacheScope()
        if state == nil { connection = .connecting }
        openStream()
        midnightTask = Task { [weak self] in
            while !Task.isCancelled, let now = self?.now() {
                do {
                    try await TodoDates.refreshAtMidnight(after: now, serverDate: { self?.state?.todoSummary?.date },
                        sleep: { try await Task.sleep(for: .seconds($0)) },
                        refresh: { await self?.refresh() })
                } catch { return }
            }
        }
        let interval = timing.fallbackInterval
        timerTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(interval))
                guard !Task.isCancelled, let self else { return }
                // Rotate a near-expiry token first, so the poll below already uses the new one.
                await self.refreshSessionIfNeeded()
                guard !Task.isCancelled else { return }
                let staleSeconds = self.lastFrame.map { Date().timeIntervalSince($0) }
                    ?? self.streamOpenedAt.map { Date().timeIntervalSince($0) } ?? 0
                if staleSeconds >= 45 {
                    // Half-open TCP/NAT stream detected: actively reopen SSE alongside a full sync.
                    self.openStream()
                    self.scheduleRefresh()
                } else if self.lastFrame.map({ Date().timeIntervalSince($0) < 25 }) != true {
                    self.scheduleRefresh()
                }
            }
        }
        if state == nil { scheduleRefresh(after: 0) }
        if !accountStatusResolved && !accountStatusUnavailable { Task { await loadAccount() } }
        Task { await refreshSessionIfNeeded() }
    }

    /// Reopens the event stream immediately (e.g. after macOS sleep/wake).
    public func recoverAfterWake() {
        guard started, !ended else { return }
        openStream()
        if !accountStatusResolved && !accountStatusUnavailable { Task { await loadAccount() } }
        Task { await refreshSessionIfNeeded() }
    }

    /// Re-checks active read receipts and triggers an immediate catch-up sync when returning to the foreground.
    public func handleForegroundResume(fromBackground: Bool = false) {
        guard started, !ended else { return }
        if let botID = selectedBotID, let conv = conversations[botID], conv.isActive {
            conv.triggerMarkReadIfNeeded()
        }
        let staleSeconds = lastFrame.map { now().timeIntervalSince($0) }
            ?? streamOpenedAt.map { now().timeIntervalSince($0) } ?? 0
        if fromBackground {
            if staleSeconds >= 20 || connection != .connected { openStream() }
            scheduleRefresh(after: 0)
        } else if connection != .connected || refreshQueued || staleSeconds >= 20 {
            if staleSeconds >= 45 { openStream() }
            scheduleRefresh(after: 0)
        }
    }

    // MARK: Optimistic unread & sidebar preview sync

    private static func countUnreadMessages(_ messages: [AgentMessage], after readSeq: Int, through: Int) -> Int {
        messages.reduce(into: 0) { count, msg in
            guard msg.seq > readSeq, msg.seq <= through, msg.role != "user",
                  !(msg.row.string("source_key")?.hasPrefix("stock-history:") ?? false) else { return }
            count += 1
        }
    }

    func recordOptimisticMainRead(botID: String, through: Int, historySeq: Int?, messages: [AgentMessage], applyToState: Bool) {
        let currentBot = bot(botID)
        let prevReadSeq = max(0, currentBot?.readSeq ?? 0)
        let prevTotal = max(0, currentBot?.unreadCount ?? 0)
        let prevTopicUnread = max(0, currentBot?.topicUnreadCount ?? 0)
        let prevMainUnread = max(0, prevTotal - prevTopicUnread)
        let clearedMain: Int
        if let historySeq, historySeq > through {
            clearedMain = min(prevMainUnread, Self.countUnreadMessages(messages, after: prevReadSeq, through: through))
        } else {
            clearedMain = prevMainUnread
        }
        let entry = OptimisticMainRead(through: through, clearedMainUnread: clearedMain, recordedAt: now())
        optimisticMainReads[botID] = entry
        guard applyToState else { return }
        applyOptimisticMainReadToCurrentBots(botID: botID, entry: entry, historySeq: historySeq, messages: messages)
    }

    func clearOptimisticMainRead(botID: String, through: Int) {
        if optimisticMainReads[botID]?.through == through {
            optimisticMainReads.removeValue(forKey: botID)
        }
    }

    public func recordOptimisticTopicRead(botID: String, conversationID: String, through: Int, topic: FinanceTopic?) {
        let key = botID + ":" + conversationID
        let external = topic?.isExternalGroup ?? false
        let cleared = external ? 0 : max(0, topic?.unread ?? 0)
        let prevBotTopicUnread = max(0, bot(botID)?.topicUnreadCount ?? 0)
        let expectedBotTopicUnread = max(0, prevBotTopicUnread - cleared)
        let entry = OptimisticTopicRead(
            botID: botID,
            topicID: conversationID,
            through: through,
            clearedUnread: cleared,
            isExternalGroup: external,
            baselineCursor: sync?.cursor,
            expectedBotTopicUnread: expectedBotTopicUnread,
            recordedAt: now()
        )
        optimisticTopicReads[key] = entry
        if !external, cleared > 0 {
            applyOptimisticTopicReadToCurrentBots(botID: botID, cleared: cleared)
        }
        let conv = conversation(for: botID)
        if !conv.topics.isEmpty {
            let updated = Self.applyOptimisticRead(toTopics: conv.topics, topicID: conversationID, through: through)
            if updated != conv.topics { conv.setTopics(updated) }
        }
    }

    public func clearOptimisticTopicRead(botID: String, conversationID: String, through: Int) {
        let key = botID + ":" + conversationID
        if optimisticTopicReads[key]?.through == through {
            optimisticTopicReads.removeValue(forKey: key)
        }
    }

    private static func applyOptimisticRead(toTopics topics: [FinanceTopic], topicID: String, through: Int) -> [FinanceTopic] {
        guard let index = topics.firstIndex(where: { $0.id == topicID }) else { return topics }
        let target = topics[index]
        guard target.readSeq < through else { return topics }
        var row = target.row
        row["read_seq"] = .number(Double(through))
        row["unread_count"] = .number(0)
        var next = topics
        next[index] = FinanceTopic(row: row)
        return next
    }

    private func reconcileOptimisticTopics(_ topics: [FinanceTopic], botID: String) -> [FinanceTopic] {
        guard !optimisticTopicReads.isEmpty else { return topics }
        let currentNow = now()
        var next = topics
        for (key, entry) in Array(optimisticTopicReads) {
            if currentNow.timeIntervalSince(entry.recordedAt) > Self.optimisticReadTTL {
                optimisticTopicReads.removeValue(forKey: key)
                continue
            }
            guard entry.botID == botID, let index = next.firstIndex(where: { $0.id == entry.topicID }) else { continue }
            if next[index].readSeq >= entry.through {
                optimisticTopicReads.removeValue(forKey: key)
            } else {
                next = Self.applyOptimisticRead(toTopics: next, topicID: entry.topicID, through: entry.through)
            }
        }
        return next
    }

    private static func applyMainRead(to bot: Bot, entry: OptimisticMainRead, historySeq: Int?, messages: [AgentMessage]?) -> (bot: Bot, satisfied: Bool) {
        let prevReadSeq = max(0, bot.readSeq)
        if prevReadSeq >= entry.through { return (bot, true) }
        let prevTotal = max(0, bot.unreadCount)
        let prevTopicUnread = max(0, bot.topicUnreadCount)
        let prevMainUnread = max(0, prevTotal - prevTopicUnread)
        let clearedMain: Int
        if let historySeq, historySeq > entry.through {
            let inWindow = messages.map { Self.countUnreadMessages($0, after: prevReadSeq, through: entry.through) } ?? entry.clearedMainUnread
            clearedMain = min(prevMainUnread, inWindow)
        } else {
            clearedMain = prevMainUnread
        }
        let nextTotal = max(prevTopicUnread, prevTotal - clearedMain)
        var row = bot.row
        row["read_seq"] = .number(Double(max(prevReadSeq, entry.through)))
        row["unread_count"] = .number(Double(nextTotal))
        return (Bot(row: row), false)
    }

    private func applyOptimisticMainReadToCurrentBots(botID: String, entry: OptimisticMainRead, historySeq: Int?, messages: [AgentMessage]?) {
        if var s = state, let index = s.bots.firstIndex(where: { $0.id == botID }) {
            let result = Self.applyMainRead(to: s.bots[index], entry: entry, historySeq: historySeq, messages: messages)
            if !result.satisfied, result.bot != s.bots[index] {
                s.bots[index] = result.bot
                state = s
            }
        } else if let index = cachedBots.firstIndex(where: { $0.id == botID }) {
            let result = Self.applyMainRead(to: cachedBots[index], entry: entry, historySeq: historySeq, messages: messages)
            if !result.satisfied, result.bot != cachedBots[index] {
                cachedBots[index] = result.bot
            }
        }
    }

    private func applyOptimisticTopicReadToCurrentBots(botID: String, cleared: Int) {
        guard cleared > 0 else { return }
        if var s = state, let index = s.bots.firstIndex(where: { $0.id == botID }) {
            let updated = Self.deductTopicUnread(from: s.bots[index], cleared: cleared)
            if updated != s.bots[index] {
                s.bots[index] = updated
                state = s
            }
        } else if let index = cachedBots.firstIndex(where: { $0.id == botID }) {
            let updated = Self.deductTopicUnread(from: cachedBots[index], cleared: cleared)
            if updated != cachedBots[index] {
                cachedBots[index] = updated
            }
        }
    }

    private static func deductTopicUnread(from bot: Bot, cleared: Int) -> Bot {
        let prevTopic = max(0, bot.topicUnreadCount)
        let prevTotal = max(0, bot.unreadCount)
        let nextTopic = max(0, prevTopic - cleared)
        let actual = prevTopic - nextTopic
        let nextTotal = max(nextTopic, prevTotal - actual)
        guard nextTopic != prevTopic || nextTotal != prevTotal else { return bot }
        var row = bot.row
        row["topic_unread_count"] = .number(Double(nextTopic))
        row["unread_count"] = .number(Double(nextTotal))
        return Bot(row: row)
    }

    private func reconcileOptimisticReads(into snapshot: inout WorkspaceState, activeBotID: String?, activeHistory: [AgentMessage]?) {
        let currentNow = now()
        for (botID, entry) in Array(optimisticMainReads) {
            if currentNow.timeIntervalSince(entry.recordedAt) > Self.optimisticReadTTL {
                optimisticMainReads.removeValue(forKey: botID)
                continue
            }
            guard let index = snapshot.bots.firstIndex(where: { $0.id == botID }) else {
                optimisticMainReads.removeValue(forKey: botID)
                continue
            }
            let isActiveMain = activeBotID == botID && activeTopic == nil
            let result = Self.applyMainRead(
                to: snapshot.bots[index],
                entry: entry,
                historySeq: isActiveMain ? snapshot.historySeq : nil,
                messages: isActiveMain ? activeHistory : nil
            )
            if result.satisfied {
                optimisticMainReads.removeValue(forKey: botID)
            } else {
                snapshot.bots[index] = result.bot
            }
        }
        for (key, entry) in Array(optimisticTopicReads) {
            if currentNow.timeIntervalSince(entry.recordedAt) > Self.optimisticReadTTL {
                optimisticTopicReads.removeValue(forKey: key)
                continue
            }
            guard let index = snapshot.bots.firstIndex(where: { $0.id == entry.botID }) else {
                optimisticTopicReads.removeValue(forKey: key)
                continue
            }
            let cursorAdvanced = entry.baselineCursor.map { snapshot.sync.cursor > $0 } ?? false
            if cursorAdvanced, snapshot.bots[index].topicUnreadCount <= entry.expectedBotTopicUnread {
                optimisticTopicReads.removeValue(forKey: key)
                continue
            }
            if !entry.isExternalGroup, entry.clearedUnread > 0 {
                snapshot.bots[index] = Self.deductTopicUnread(from: snapshot.bots[index], cleared: entry.clearedUnread)
            }
        }
    }

    @discardableResult
    func applyOptimisticLastMessage(botID: String, content: String, createdAtMs: Int, kind: String = "message") -> BotPreviewSnapshot? {
        guard !content.isEmpty, var s = state, let index = s.bots.firstIndex(where: { $0.id == botID }) else { return nil }
        let current = s.bots[index]
        let previous = BotPreviewSnapshot(
            lastMessage: current.row["last_message"],
            lastMessageKind: current.row["last_message_kind"],
            lastMessageAt: current.row["last_message_at"],
            lastMessageIsKnowledgeReminder: current.row["last_message_is_knowledge_reminder"]
        )
        var row = current.row
        row["last_message"] = .string(content)
        row["last_message_kind"] = .string(kind)
        row["last_message_at"] = .number(Double(createdAtMs))
        row["last_message_is_knowledge_reminder"] = .number(0)
        s.bots[index] = Bot(row: row)
        state = s
        return previous
    }

    func revertOptimisticLastMessage(botID: String, expectedContent: String, expectedCreatedAtMs: Int, previous: BotPreviewSnapshot) {
        guard var s = state, let index = s.bots.firstIndex(where: { $0.id == botID }) else { return }
        let current = s.bots[index]
        guard current.row.string("last_message") == expectedContent,
              current.row.int("last_message_at") == expectedCreatedAtMs else { return }
        var row = current.row
        row["last_message"] = previous.lastMessage
        row["last_message_kind"] = previous.lastMessageKind
        row["last_message_at"] = previous.lastMessageAt
        row["last_message_is_knowledge_reminder"] = previous.lastMessageIsKnowledgeReminder
        s.bots[index] = Bot(row: row)
        state = s
    }

    private func syncLatestHistoryPreview(into snapshot: inout WorkspaceState, botID: String, messages: [AgentMessage]) {
        guard let index = snapshot.bots.firstIndex(where: { $0.id == botID }) else { return }
        guard let latest = messages.reversed().first(where: { msg in
            let sourceKey = msg.row.string("source_key") ?? ""
            if sourceKey.hasPrefix("secret-submit:") || sourceKey.hasPrefix("secret-dismiss:")
                || sourceKey.hasPrefix("job-start:") || sourceKey.hasPrefix("cli-dispatch") {
                return false
            }
            let dir = msg.row.string("a2a_direction") ?? ""
            if dir == "sent" || dir == "returned" || dir == "received" || (dir == "replied" && msg.role == "assistant") {
                return false
            }
            return !(msg.row.string("content")?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true)
        }) else { return }
        guard let createdAtMs = latest.row.double("created_at"), createdAtMs > 0 else { return }
        let currentBot = snapshot.bots[index]
        let existingAt = currentBot.row.double("last_message_at") ?? 0
        let hasExisting = !(currentBot.row.string("last_message")?.isEmpty ?? true) || existingAt > 0
        guard !hasExisting || createdAtMs > existingAt else { return }
        let rawContent = latest.row.string("content") ?? ""
        var row = currentBot.row
        row["last_message"] = .string(String(rawContent.prefix(180)))
        row["last_message_kind"] = .string(latest.kind.isEmpty ? "message" : latest.kind)
        row["last_message_at"] = .number(createdAtMs)
        let sourceKey = latest.row.string("source_key") ?? ""
        let isReminder = latest.role == "system" && sourceKey.hasPrefix("knowledge-reminder:")
            && latest.row.string("task_id") == nil && latest.conversationID == nil
        row["last_message_is_knowledge_reminder"] = .number(isReminder ? 1 : 0)
        snapshot.bots[index] = Bot(row: row)
    }

    private func openStream() {
        streamTask?.cancel()
        streamEpoch += 1
        let epoch = streamEpoch
        lastFrame = nil
        streamOpenedAt = Date()
        needsLiveCatchUp = true
        topicCatchUpRequired = true
        var query = [("incremental", "1")]
        if chatVisible {
            if let topic = activeTopic {
                if !topic.id.isEmpty { query += [("bot", topic.bot), ("conversationId", topic.id)] }
            } else if let bot = selectedBotID, bot != financeBotID {
                query.append(("bot", bot))
            }
        }
        let stream = EventStream(client: client, query: query, lastEventID: lastEventID, backoff: timing.backoff)
        streamTask = Task { [weak self] in
            for await event in stream.events() { guard let self, self.streamEpoch == epoch else { return }; self.handle(event) }
        }
    }

    // MARK: Session refresh

    /// Starts the refresh policy for this login. The session is refreshed (`POST /api/auth/refresh`) when `expiresAt`
    /// (epoch ms) is within 30 minutes, checked on the fallback tick, on ``start()`` and by ``refreshSessionIfNeeded()``.
    /// `AppModel` does this for you. `persist` runs after the new token is already in use; it must save the credential.
    public func enableSessionRefresh(expiresAt: Double, coreID: String, persist: @escaping @MainActor (LoginSession) async -> Void) {
        sessionExpiry = expiresAt; refreshCeiling = nil; sessionCoreID = coreID; persistRefresh = persist
    }

    /// Lead time before expiry at which a refresh starts (30 minutes, as on Android).
    public static let refreshLead: Double = 30 * 60_000
    /// True when `expiresAt` is in the future but at most ``refreshLead`` away.
    public static func shouldRefresh(now: Date, expiresAt: Double) -> Bool {
        let ms = now.timeIntervalSince1970 * 1000
        return expiresAt > ms && expiresAt - ms <= refreshLead
    }

    /// Applies a fresher session token pushed by the external Daemon authority, strictly monotonically
    /// by `(loginGeneration, tokenVersion)` AND strictly matching `(origin, coreId, sessionId)` (R05 / S2.21).
    /// Returns `false` on cross-origin / cross-Core / cross-session identity changes so `AppModel` tears down
    /// caches and constructs a fresh `CoreClient` instead of sending the new token to the old Core!
    @discardableResult
    public func applyExternalSession(_ credential: StoredCredential) -> Bool {
        guard client.origin.string == credential.origin else { return false }
        if let existingCore = sessionCoreID, !existingCore.isEmpty, existingCore != credential.coreId {
            return false
        }
        if let existingSid = cacheSessionID, !existingSid.isEmpty, existingSid != credential.sessionId {
            return false
        }
        let nextVer = credential.version
        if nextVer < sessionVersion { return false }
        sessionCoreID = credential.coreId
        if cacheSessionID == nil || cacheSessionID?.isEmpty == true {
            cacheSessionID = credential.sessionId
        }
        sessionVersion = nextVer
        sessionExpiry = credential.expiresAt
        if credential.token != client.token {
            tokenGeneration += 1
            client.statsCache.reset()
            client = client.withToken(credential.token)
            if started && !ended { openStream() }
        }
        return true
    }

    /// Verifies an auth error (401 / SSE `revoked` / CLI 4401) against the external Daemon authority before
    /// ever clearing credentials or ending the session (R05). Never replays writes.
    public func verifyAuthWithAuthority(forVersion version: SessionVersion) async -> SessionAuthResolution {
        if ended { return .invalidated(reason: Self.expiredMessage) }
        if sessionVersion > version { return .valid }
        if let existing = authCheckTask {
            return await existing.value
        }
        let check = onAuthCheckRequired
        let task = Task<SessionAuthResolution, Never> { @MainActor [weak self] in
            guard let self else { return .invalidated(reason: Self.expiredMessage) }
            defer { self.authCheckTask = nil }
            guard let check else {
                self.endSession(SessionEnd(message: Self.expiredMessage, deleteCredential: true))
                return .invalidated(reason: Self.expiredMessage)
            }
            let resolution = await check(version)
            guard !self.ended && !Task.isCancelled else { return .invalidated(reason: Self.expiredMessage) }
            switch resolution {
            case .useNewerToken(let cred):
                _ = self.applyExternalSession(cred)
                return .useNewerToken(cred)
            case .valid:
                return .valid
            case .networkError:
                self.offline()
                return .networkError
            case .invalidated(let reason):
                // Re-check monotonicity in case a newer token arrived concurrently during IPC check.
                if self.sessionVersion > version {
                    return .valid
                }
                self.endSession(SessionEnd(message: reason.isEmpty ? Self.expiredMessage : reason, deleteCredential: true))
                return .invalidated(reason: reason)
            }
        }
        authCheckTask = task
        return await task.value
    }

    /// Refreshes the session token when it is close to expiry; never runs two refreshes at once. 401 ends the session as
    /// usual. 409 (another rotation won), 429, network and malformed answers keep the current token and retry on the next tick.
    /// A success swaps ``client``'s token, calls the persist hook and restarts the event stream without clearing content.
    public func refreshSessionIfNeeded() async {
        // When the background Daemon owns token rotation, GUI MUST NOT call `/api/auth/refresh` (R05).
        guard !externalSessionAuthority else { return }
        if let task = refreshTask { await task.value; return }
        guard !ended, let expiry = sessionExpiry, Self.shouldRefresh(now: now(), expiresAt: expiry) else { return }
        if let ceiling = refreshCeiling, expiry <= ceiling { return }
        let task = Task { await performSessionRefresh() }
        refreshTask = task
        await task.value
    }

    private func performSessionRefresh() async {
        defer { refreshTask = nil }
        do {
            let granted = try await client.refreshSession()
            guard !granted.token.isEmpty, granted.coreId == (sessionCoreID ?? sync?.coreId ?? granted.coreId), granted.expiresAt > 0 else { return }
            guard !ended else { return }
            if Self.shouldRefresh(now: now(), expiresAt: granted.expiresAt) {
                refreshCeiling = granted.expiresAt
            } else {
                refreshCeiling = nil
            }
            let unchanged = granted.token == client.token && granted.expiresAt == sessionExpiry
            sessionExpiry = granted.expiresAt
            guard !unchanged else { return }
            if granted.token != client.token {
                tokenGeneration += 1
                client.statsCache.reset()
                client = client.withToken(granted.token)
                if started { openStream() }
            }
            await persistRefresh?(granted)
        } catch {
            let e = CoreError.wrap(error)
            if e.status == 401 { refreshTask = nil; report(e) }
        }
    }

    /// Loads ``account`` from `/api/auth/status`. Failures are surfaced via ``onAccountStatusFailed`` so unknown
    /// onboarding states never spin indefinitely behind the launch overlay.
    public func loadAccount() async {
        if let existing = accountLoadTask {
            await existing.value
            return
        }
        let task = Task { @MainActor [weak self] in
            guard let self else { return }
            await self.performLoadAccount()
        }
        accountLoadTask = task
        await task.value
        if accountLoadTask == task { accountLoadTask = nil }
    }

    private func performLoadAccount() async {
        guard !ended else { return }
        let startSerial = nicknameMutationSerial
        do {
            let status = try await client.authStatus()
            guard !ended else { return }
            guard status.authenticated else {
                onAccountStatusFailed?(CoreError(kind: .http, message: "无法确认账号状态，请重试"))
                return
            }
            var resolved = status
            if nicknameMutationSerial != startSerial, let current = account {
                resolved.displayName = current.displayName
                resolved.nicknameQuota = current.nicknameQuota
                resolved.needsNickname = current.needsNickname
                resolved.suggestedNickname = current.suggestedNickname
            }
            accountStatusResolved = true
            account = resolved
            onAccountStatusLoaded?(resolved)
        } catch {
            let e = CoreError.wrap(error)
            guard !ended, !e.isCancellation else { return }
            if let status = e.status, status == 404 || status == 405 || status == 501 {
                accountStatusUnavailable = true
                onAccountStatusUnavailable?()
                return
            }
            if e.endsSession {
                report(e)
            }
            onAccountStatusFailed?(e)
        }
    }

    /// Preserves a newer locally committed nickname profile against an older in-flight `/api/state` snapshot
    /// (started before `updateUserNickname` completed or carrying a strictly older server `version`).
    private func reconcileUserProfile(_ incoming: UserProfile?, startedNicknameSerial: Int) -> UserProfile? {
        guard let committed = committedUserProfile else { return incoming }
        guard let incoming else { return committed }
        if startedNicknameSerial != nicknameMutationSerial || incoming.version < committed.version {
            return committed
        }
        if incoming.version == committed.version, committed.needsNickname == false, incoming.needsNickname == true {
            return committed
        }
        if incoming.version > committed.version {
            committedUserProfile = incoming
        }
        return incoming
    }

    func applyUserProfile(_ profile: UserProfile) {
        // Every snapshot brings the profile back; writing equal values would refresh all observers again.
        if var s = state, s.userProfile != profile {
            s.userProfile = profile
            state = s
        }
        if var existing = account {
            existing.displayName = profile.nickname
            existing.nicknameQuota = profile.quota
            if let needs = profile.needsNickname {
                existing.needsNickname = needs
                if !needs { existing.suggestedNickname = nil }
            }
            if account != existing { account = existing }
        } else {
            account = AccountStatus(
                authenticated: true,
                displayName: profile.nickname,
                nicknameQuota: profile.quota,
                needsNickname: profile.needsNickname
            )
        }
        onUserProfileUpdated?(profile)
    }

    /// Closes the stream and timers and discards in-flight responses. Cached content is kept.
    public func stop() {
        latestEntryBotID = nil
        libraryDeletions.flush()
        started = false; serial += 1
        midnightTask?.cancel(); midnightTask = nil
        streamTask?.cancel(); timerTask?.cancel(); debounceTask?.cancel()
        botsSaveTask?.cancel(); botPrefetchTask?.cancel()
        authCheckTask?.cancel(); authCheckTask = nil
        accountLoadTask?.cancel(); accountLoadTask = nil
        streamTask = nil; timerTask = nil; debounceTask = nil
        botsSaveTask = nil; botPrefetchTask = nil
    }

    /// Permanently invalidates this workspace during account switch or teardown so late auth checks can NEVER fire `onSessionEnded` (S2.21).
    public func invalidateForTeardown() {
        ended = true
        committedUserProfile = nil
        onSessionEnded = nil
        onAuthCheckRequired = nil
        onAccountStatusLoaded = nil
        onAccountStatusUnavailable = nil
        onAccountStatusFailed = nil
        onUserProfileUpdated = nil
        stop()
    }

    // MARK: Refresh

    /// Records that Core accepted `conversation`'s send at the current reload serial.
    func noteAcceptedSend(_ conversation: ConversationStore) {
        conversation.sendAcceptedSerial = serial
    }

    /// Drops typing rows whose accept is older than this published snapshot.
    private func releaseAcceptedSends(_ request: Int) {
        for conversation in conversations.values {
            if let mark = conversation.sendAcceptedSerial, request > mark { conversation.finishSending() }
        }
    }

    /// Refreshes now (pull to refresh, after an action). Returns true when sync succeeded or was superseded.
    @discardableResult
    public func refresh() async -> Bool {
        debounceTask?.cancel(); debounceTask = nil
        refreshQueued = false
        refreshRunning = true
        lastRefreshStartedAt = now()
        defer { refreshRunning = false }
        return await reload()
    }

    func scheduleRefresh(after delay: Double? = nil) {
        guard started, !ended else { return }
        let wait: Double
        if let delay {
            wait = max(0, delay)
        } else {
            let elapsed = now().timeIntervalSince(lastRefreshStartedAt)
            wait = elapsed >= timing.debounce ? 0 : max(0, timing.debounce - elapsed)
        }
        if debounceTask != nil {
            if wait == 0 && !refreshRunning {
                debounceTask?.cancel()
                debounceTask = nil
            } else {
                refreshQueued = true
                return
            }
        }
        debounceTask = Task { [weak self] in
            if wait > 0 { try? await Task.sleep(for: .seconds(wait)) }
            guard !Task.isCancelled, let self else { return }
            self.refreshRunning = true
            self.lastRefreshStartedAt = self.now()
            await self.reload()
            self.refreshRunning = false
            guard !Task.isCancelled else { return }
            self.debounceTask = nil
            if self.refreshQueued {
                self.refreshQueued = false
                self.scheduleRefresh()
            }
        }
    }

    /// Replaces the scheduled or running refresh after `serial` moved on: the request in flight describes another page or
    /// conversation and its answer would be dropped, so queueing behind it only costs a round trip.
    private func restartRefresh() {
        debounceTask?.cancel(); debounceTask = nil
        refreshQueued = false
        scheduleRefresh(after: 0)
    }

    func handle(_ event: StreamEvent) {
        switch event {
        case .connected:
            needsLiveCatchUp = true
            if let topic = activeTopic, !topic.id.isEmpty {
                topicCatchUpRequired = true
                if state?.unfinishedTask(botID: topic.bot) != nil || !topicLiveReplies.isEmpty { topicRecovery += 1 }
            }
        case .event(let e):
            lastFrame = Date()
            if let id = e.id { lastEventID = id }
            switch e.event {
            case "change":
                guard let data = e.data.data(using: .utf8), let change = try? JSONDecoder().decode(ChangeEvent.self, from: data) else { return }
                handleChange(change)
            case "delta":
                struct Delta: Decodable { var taskId: String; var offset: Int; var text: String }
                guard chatVisible, let delta = try? JSONDecoder().decode(Delta.self, from: Data(e.data.utf8)) else { return }
                let applied: Bool
                if activeTopic != nil {
                    applied = ConversationStore.applyDelta(to: &topicLiveReplies, taskID: delta.taskId, offset: delta.offset, text: delta.text)
                } else if let botID = selectedBotID {
                    applied = conversation(for: botID).appendLiveReply(taskID: delta.taskId, offset: delta.offset, text: delta.text)
                } else { return }
                if !applied {
                    if activeTopic != nil {
                        if !topicCatchUpRequired { topicCatchUpRequired = true; topicRecovery += 1 }
                    } else if !needsLiveCatchUp { needsLiveCatchUp = true; scheduleRefresh() }
                }
            case "revoked":
                if externalSessionAuthority {
                    let captured = sessionVersion
                    Task { @MainActor [weak self] in
                        guard let self else { return }
                        let res = await self.verifyAuthWithAuthority(forVersion: captured)
                        if case .useNewerToken = res, self.started, !self.ended {
                            self.scheduleRefresh(after: 0)
                        } else if case .valid = res, self.started, !self.ended {
                            self.openStream()
                        }
                    }
                } else {
                    endSession(SessionEnd(message: Self.expiredMessage, deleteCredential: true))
                }
            default: break
            }
        case .disconnected: lastFrame = nil; offline()
        case .failed(let error): _ = report(error)
        }
    }

    func observeGeneration(_ next: SyncIdentity, legacyReset: Bool = false) {
        let previous = pendingGeneration ?? sync
        if !legacyReset, let previous, next.isOlder(than: previous) {
            return
        }
        scopeTodoDrafts(to: next)
        if legacyReset || previous.map({ !next.canKeepWorkspace(after: $0) }) == true {
            let sameCore = previous.map { !$0.coreId.isEmpty && $0.coreId == next.coreId } ?? false
            clearContent(invalidateDisk: true, preserveAcceptedOptimistic: sameCore)
            return
        }
        guard let previous, !previous.sameGeneration(as: next) else { return }
        serial += 1
        pendingGeneration = next
        needsLiveCatchUp = true
        topicCatchUpRequired = true
        guard next.isPrivacyUpdate(after: previous) else { return }
        retainedAgentScope = agentWorkspaceScope
        invalidateContentCache()
        for conversation in conversations.values { conversation.applyPrivacyUpdate(from: previous, to: next) }
        if next.isCallRetention(after: previous) {
            topicWindows = topicWindows.filter { _, rows in rows.keeping(from: previous, to: next) == rows }
            return
        }
        topicWindows = topicWindows.mapValues { $0.keeping(from: previous, to: next) }
        staleTopicKeys = Set(topicWindows.keys)
        expireUnrefreshed()
    }

    /// Content that may have been withdrawn must not outlive a quiet reload that never succeeds.
    private func expireUnrefreshed() {
        privacyDeadline?.cancel()
        privacyDeadline = Task { [weak self] in
            repeat { try? await Task.sleep(for: .seconds(10)) } while !Task.isCancelled && self?.dropUnverified() == false
        }
    }

    /// False while the open conversation waits behind another page: it is read again when it shows.
    private func dropUnverified() -> Bool {
        let openTopic = activeTopic.map { $0.bot + ":" + $0.id }
        for (id, conversation) in conversations where id != selectedBotID { conversation.dropUnverified() }
        for key in staleTopicKeys where key != openTopic {
            topicWindows.removeValue(forKey: key)
            staleTopicKeys.remove(key)
        }
        let conversation = selectedBotID.flatMap { conversations[$0] }
        guard conversation?.unverified == true || !staleTopicKeys.isEmpty else { return true }
        guard chatVisible else { return false }
        conversation?.dropUnverified()
        if let openTopic, staleTopicKeys.remove(openTopic) != nil {
            topicWindows.removeValue(forKey: openTopic)
            expiredTopics &+= 1
        }
        scheduleRefresh(after: 0)
        return true
    }

    func handleChange(_ change: ChangeEvent) {
        let legacyReset = change.reset && change.sync.revision == nil
        let liveBot = chatVisible && activeTopic == nil ? selectedBotID : nil
        let liveReply = liveBot.map { state?.unfinishedTask(botID: $0) != nil || conversations[$0]?.streaming.isEmpty == false } ?? false
        if !legacyReset, let current = pendingGeneration ?? sync, change.sync.isOlder(than: current) {
            if needsLiveCatchUp && liveReply {
                scheduleRefresh()
            } else if connection != .connected {
                connection = .connected; notice = nil
            }
            return
        }
        observeGeneration(change.sync, legacyReset: legacyReset)
        if change.sync.revision == nil || sync != change.sync || (needsLiveCatchUp && liveReply) {
            scheduleRefresh()
        } else {
            needsLiveCatchUp = false
            if connection != .connected { connection = .connected; notice = nil }
        }
    }

    private func invalidateContentCache() {
        cachedBots = []
        lastSavedBotsSig = nil
        prefetchedBots.removeAll()
        if let sessionID = cacheSessionID, !sessionID.isEmpty {
            UserDefaults.standard.removeObject(forKey: Self.savedScopePrefix + sessionID)
        }
        if let scope = diskCacheScope {
            diskCacheScope = nil
            Task { await LocalContentCache.shared.clear(scope) }
        }
        botsSaveTask?.cancel(); botsSaveTask = nil
        botPrefetchTask?.cancel(); botPrefetchTask = nil
    }

    /// Drops every cached message, streaming text and snapshot; in-flight responses become stale.
    func clearContent(invalidateDisk: Bool = true, preserveAcceptedOptimistic: Bool = false) {
        libraryDeletions.flush()
        libraryDeletions.reset()
        serial += 1
        if invalidateDisk {
            retainedAgentScope = nil
            invalidateContentCache()
        }
        else {
            botsSaveTask?.cancel(); botsSaveTask = nil
            botPrefetchTask?.cancel(); botPrefetchTask = nil
        }
        workspaceGeneration &+= 1
        state = nil; sync = nil; pendingGeneration = nil; sessions = []; managedDevices = []
        optimisticMainReads.removeAll(); optimisticTopicReads.removeAll()
        notifiedApprovalIDs.removeAll(); notifiedApprovalOrder.removeAll(); notifiedBotSeqs.removeAll()
        cliTranslationState = nil
        clearLocalAssets()
        privacyDeadline?.cancel(); privacyDeadline = nil; staleTopicKeys.removeAll()
        topicWindows.removeAll(); recentTopicKeys.removeAll(); topicLiveReplies = []
        if invalidateDisk {
            topicDrafts.removeAll(); editingTopicMessageIDs.removeAll(); pendingTopicInputs.removeAll(); sendingTopicBots.removeAll()
        }
        for c in conversations.values { c.reset(keepAcceptedOptimistic: preserveAcceptedOptimistic) }
    }

    func offline() {
        // Retain visible messages and state across transient disconnects instead of blanking
        // the active transcript; generation mismatches still clear content in `handleChange`.
        needsLiveCatchUp = true
        connection = .resyncing
        notice = Self.resyncMessage
    }

    /// Routes an error: ends the session when needed, otherwise returns it for display.
    @discardableResult
    func report(_ error: Error) -> CoreError {
        let e = CoreError.wrap(error)
        if e.endsSession {
            if externalSessionAuthority {
                let captured = sessionVersion
                Task { @MainActor [weak self] in
                    _ = await self?.verifyAuthWithAuthority(forVersion: captured)
                }
            } else if !(e.status == 401 && refreshTask != nil) {
                endSession(SessionEnd(message: Self.expiredMessage, deleteCredential: e.invalidatesCredential))
            }
        }
        return e
    }

    func endSession(_ end: SessionEnd) {
        guard !ended else { return }
        ended = true
        stop(); clearTodoDrafts(); clearContent()
        for c in conversations.values { c.discardDraft() }
        connection = .resyncing; notice = end.message
        onSessionEnded?(end)
    }

    @discardableResult
    private func reload() async -> Bool {
        let generation = tokenGeneration
        let capturedVersion = sessionVersion
        do { try await performReload(); return true }
        catch {
            let e = CoreError.wrap(error)
            if e.isCancellation { return true }
            if e.status == 401 {
                if externalSessionAuthority {
                    let resolution = await verifyAuthWithAuthority(forVersion: capturedVersion)
                    switch resolution {
                    case .useNewerToken, .valid:
                        if !ended { scheduleRefresh(after: 0); return true }
                        return false
                    case .networkError:
                        return false
                    case .invalidated:
                        return false
                    }
                }
                // A request signed with a token that was rotated meanwhile is not a lost session.
                if let task = refreshTask { await task.value }
                if generation != tokenGeneration, !ended { scheduleRefresh(after: 0); return true }
            }
            if e.endsSession { report(e) } else { offline() }
            return false
        }
    }

    private static func latestEntryTail(_ client: CoreClient, botID: String?) async -> Feed? {
        guard let botID else { return nil }
        return try? await client.feed(bot: botID)
    }

    private func performReload() async throws {
        serial += 1
        let startedAt = serial, startedNicknameSerial = nicknameMutationSerial, current = selectedBotID
        let topic = activeTopic.flatMap { $0.id.isEmpty ? nil : $0 }
        let latestEntry = chatVisible && activeTopic == nil && current != nil && latestEntryBotID == current
        let feedClient = client
        async let tail = Self.latestEntryTail(feedClient, botID: latestEntry ? current : nil)
        let next = try await client.workspaceState(page: chatVisible ? "chat" : "tasks",
            botID: chatVisible ? topic?.bot ?? current : nil, conversationID: topic?.id, resources: visibleResources.sorted())
        guard startedAt == serial else { return }
        if let expected = unverifiedCoreID {
            guard next.sync.coreId.isEmpty || next.sync.coreId == expected else {
                endSession(SessionEnd(message: "Core 身份已变化，请重新登录", deleteCredential: true))
                return
            }
            unverifiedCoreID = nil
        }
        if let existing = pendingGeneration ?? sync, next.sync.isOlder(than: existing) { return }
        observeGeneration(next.sync)
        let request = serial
        let nextBot = next.bots.first(where: { $0.id == current })
        let showingChat = chatVisible && activeTopic == nil && nextBot?.startsNewTopic != true
        let conv = showingChat ? current.map(conversation(for:)) : nil
        let target = conv?.focusedMessageID
        if let sessionID = cacheSessionID, !sessionID.isEmpty, !next.sync.coreId.isEmpty {
            let scope = LocalContentCache.digest("\(sessionID):\(next.sync.coreId):\(next.sync.privacyEpoch)")
            // Clearing the scope also removes the saved value, so an equal scope is already on disk.
            if diskCacheScope != scope {
                UserDefaults.standard.set(scope, forKey: Self.savedScopePrefix + sessionID)
                await LocalContentCache.shared.authorize(scope, retainedAgentScope: retainedAgentScope)
                guard request == serial else { return }
                diskCacheScope = scope
            }
        }
        let nextEpochs = Dictionary(uniqueKeysWithValues: next.bots.map { ($0.id, $0.row.int("memory_epoch") ?? 0) })
        for (id, epoch) in memoryEpochs where nextEpochs[id] != epoch {
            conversations[id]?.discardDraft()
            conversations[id]?.focusedMessageID = nil
            discardTopicDrafts(for: id)
        }
        memoryEpochs = nextEpochs
        var pendingRead: (conversation: ConversationStore, read: ConversationStore.PendingMarkRead)?
        if let current, let conv {
            if nextBot == nil {
                var published = next
                if let resolvedProfile = reconcileUserProfile(published.userProfile, startedNicknameSerial: startedNicknameSerial) {
                    published.userProfile = resolvedProfile
                }
                state = published; sync = published.sync; pendingGeneration = nil; connection = .connected
                if let profile = published.userProfile { applyUserProfile(profile) }
                if !accountStatusResolved && !accountStatusUnavailable { Task { await loadAccount() } }
                conv.focusedMessageID = nil; conv.reset(); selectedBotID = published.bots.first(where: { $0.row.string("replaces_id") == current })?.id ?? published.bots.first?.id; notice = nil
                releaseAcceptedSends(request)
                if selectedBotID != nil { scheduleRefresh(after: 0) }
                return
            }
            let memoryHit = !latestEntry && target == nil && conv.loadedSync?.sameDurableStore(as: next.sync) == true
            let cached = !latestEntry && !memoryHit && target == nil ? await cachedHistory(for: current) : nil
            guard request == serial, selectedBotID == current else { return }
            let cacheHit = cached?.sync.sameDurableStore(as: next.sync) == true && (cached?.sync.cursor ?? 0) <= next.sync.cursor
            let same = memoryHit || cacheHit
            var history = memoryHit ? conv.messages : cacheHit ? cached?.messages ?? [] : []
            let known = memoryHit ? conv.loadedSync : cacheHit ? cached?.sync : nil
            let feedAfterAccept = target == nil && conv.sendAcceptedSerial.map { request > $0 } == true
            let advanced = next.historySeq.map { $0 > (history.last?.seq ?? 0) } ?? (known?.cursor != next.sync.cursor)
            var feed: Feed?
            let refreshFrom = memoryHit ? conv.refreshFrom : nil
            if let refreshFrom { history.removeAll { $0.seq >= refreshFrom } }
            if latestEntry, target == nil, let page = await tail,
               page.sync.sameGeneration(as: next.sync), !page.sync.isOlder(than: next.sync),
               (page.messages.last?.seq ?? 0) >= (next.historySeq ?? 0) {
                feed = page
            } else if !same || target != nil || refreshFrom != nil || known?.bootId != next.sync.bootId || feedAfterAccept || advanced
                || (needsLiveCatchUp && (next.unfinishedTask(botID: current) != nil || !conv.streaming.isEmpty)) || next.sync.revision == nil {
                do {
                    let after = refreshFrom.map { max(0, $0 - 1) } ?? (history.last?.seq ?? 0)
                    feed = try await client.feed(bot: current, after: same ? after : nil, around: target,
                        at: target != nil || !same ? next.sync.at : history.last?.row.int("created_at") ?? 0)
                } catch {
                    guard target != nil, CoreError.wrap(error).message == messageGoneMessage else { throw error }
                    guard request == serial, selectedBotID == current else { return }
                    conv.focusedMessageID = nil
                    feed = try await client.feed(bot: current, at: next.sync.at)
                }
            }
            var older = same ? (memoryHit ? conv.hasOlder : cached?.hasOlder) : feed.map { $0.hasOlder ?? ($0.messages.count >= 100) }
            while let page = feed {
                guard request == serial, selectedBotID == current else { return }
                guard page.sync.sameGeneration(as: next.sync) else {
                    let currentSync = pendingGeneration ?? sync
                    let isStalePage = page.sync.isOlder(than: next.sync)
                        || currentSync.map { page.sync.isOlder(than: $0) } == true
                    if !isStalePage {
                        observeGeneration(page.sync)
                    }
                    scheduleRefresh(after: 0)
                    return
                }
                let last = history.last?.seq ?? 0
                history += page.messages.filter { $0.seq > last }
                guard page.hasMore, let lastRow = page.messages.last, lastRow.seq > last else { break }
                feed = try await client.feed(bot: current, after: lastRow.seq, at: lastRow.row.int("created_at") ?? 0)
            }
            guard request == serial, selectedBotID == current else { return }
            let needsTopics = target == nil && (
                hasTopics(for: current)
                || (nextBot?.topicCount ?? 0) > 0
            )
            var nextTopics: [FinanceTopic] = []
            if needsTopics {
                if let fetched = try? await client.financeTopics(botID: current) {
                    guard request == serial, selectedBotID == current else { return }
                    nextTopics = fetched
                } else {
                    guard request == serial, selectedBotID == current else { return }
                    nextTopics = conv.topics
                }
            }
            if latestEntry {
                conv.clearUnreadAnchor()
            } else if target == nil, let nextBot {
                let mainUnread = max(0, nextBot.unreadCount - nextBot.topicUnreadCount)
                let topicUnread = max(0, nextBot.topicUnreadCount)
                if conv.pendingUnreadReadSeq != nil || conv.pendingUnreadTopicCount > 0 {
                    if nextBot.unreadCount <= 0 {
                        conv.prepareBottomEntry()
                    } else if mainUnread > 0 && (conv.pendingUnreadReadSeq == nil || nextBot.readSeq > (conv.pendingUnreadReadSeq ?? 0)) {
                        conv.prepareUnreadJump(readSeq: nextBot.readSeq, mainUnread: mainUnread, topicUnread: topicUnread)
                    } else if mainUnread == 0 && conv.pendingUnreadReadSeq != nil {
                        conv.prepareUnreadJump(readSeq: nextBot.readSeq, mainUnread: 0, topicUnread: topicUnread)
                    } else if topicUnread != conv.pendingUnreadTopicCount {
                        conv.prepareUnreadJump(readSeq: nextBot.readSeq, mainUnread: mainUnread, topicUnread: topicUnread)
                    }
                } else if (!conv.isLoaded || conv.awaitingFreshUnread), nextBot.unreadCount > 0 {
                    conv.prepareUnreadJump(readSeq: nextBot.readSeq, mainUnread: mainUnread, topicUnread: topicUnread)
                }
            }
            if target == nil, let unreadReadSeq = conv.pendingUnreadReadSeq {
                var backfilled = 0
                while backfilled < 4, older == true, let first = history.first, first.seq > unreadReadSeq + 1 {
                    let page = try await client.feed(bot: current, before: first.seq, at: first.row.int("created_at"))
                    guard request == serial, selectedBotID == current else { return }
                    guard page.sync.sameGeneration(as: next.sync) else { break }
                    older = page.hasOlder ?? (page.messages.count >= 100)
                    let prepended = page.messages.filter { $0.seq < first.seq }
                    if prepended.isEmpty { older = false; break }
                    history = prepended + history
                    backfilled += 1
                }
            }
            if let prepareMessages, feed != nil {
                await prepareMessages(history.suffix(Self.preparedMessages))
                guard request == serial, selectedBotID == current else { return }
            }
            let feedSync = feed?.sync ?? next.sync
            let streaming = feed.map { page in
                page.streaming.map { partial in
                    conv.streaming.first(where: { $0.taskId == partial.taskId && $0.text.hasPrefix(partial.text) }) ?? partial
                }
            } ?? conv.streaming
            let serverExpectsHistory = (next.historySeq ?? 0) > 0
                || !(nextBot?.lastMessage?.isEmpty ?? true)
            let unexpectedEmptySnapshot = target == nil
                && history.isEmpty
                && !conv.messages.isEmpty
                && (serverExpectsHistory || conv.hasAcceptedOptimisticMessages)
            let reconciledTopics = target == nil ? reconcileOptimisticTopics(nextTopics, botID: current) : nil
            conv.commit(history, sync: feedSync, streaming: streaming, hasOlder: older, topics: reconciledTopics, preserveExistingIfEmpty: unexpectedEmptySnapshot)
            if latestEntry { latestEntryBotID = nil }
            if target == nil, feed != nil, !unexpectedEmptySnapshot, let scope = diskCacheScope {
                let page = Feed(messages: Array(history.suffix(200)), sync: feedSync, hasOlder: history.count > 200 || (older ?? false))
                Task { await LocalContentCache.shared.enqueue(page, scope: scope, key: "history:" + current) }
            }
            if conv.focusedMessageID == nil, let pending = conv.beginMarkReadIfNeeded(applyToState: false) {
                pendingRead = (conv, pending)
            }
        }
        // Keep the full compact topic/group directory fresh even for Finance Assistant (`startsNewTopic`),
        // open topics (`activeTopic != nil`), search focus, or when the work panel is visible.
        let directoryBotID = topic?.bot ?? current
        if let dirBotID = directoryBotID, let dirBot = next.bots.first(where: { $0.id == dirBotID }) {
            let alreadyFetchedFullTopics = showingChat && target == nil && dirBotID == current
            if !alreadyFetchedFullTopics {
                let dirHasTopics = dirBot.startsNewTopic || dirBot.topicCount > 0 || hasTopics(for: dirBotID)
                if dirHasTopics {
                    if let fetched = try? await client.financeTopics(botID: dirBotID) {
                        guard request == serial else { return }
                        conversation(for: dirBotID).setTopics(reconcileOptimisticTopics(fetched, botID: dirBotID))
                    }
                } else {
                    conversation(for: dirBotID).setTopics([])
                }
            }
        }
        // Publish task status and the matching transcript in one MainActor turn.
        // Otherwise a finished task hides the typing row while its reply is still loading.
        if request == serial {
            let previousState = state
            needsLiveCatchUp = false
            var published = next
            if let resolvedProfile = reconcileUserProfile(published.userProfile, startedNicknameSerial: startedNicknameSerial) {
                published.userProfile = resolvedProfile
            }
            reconcileOptimisticReads(into: &published, activeBotID: current, activeHistory: conv?.messages)
            if showingChat, target == nil, let current, let conv {
                syncLatestHistoryPreview(into: &published, botID: current, messages: conv.messages)
            }
            state = published; cachedBots = []; sync = published.sync; pendingGeneration = nil; connection = .connected; notice = nil
            if let pendingRead {
                Task { await pendingRead.conversation.finishMarkRead(pendingRead.read) }
            }
            if let profile = published.userProfile { applyUserProfile(profile) }
            if !accountStatusResolved && !accountStatusUnavailable { Task { await loadAccount() } }
            releaseAcceptedSends(request)
            scheduleBotsSave(published.bots)
            scheduleBotPrefetch(bots: published.bots, sync: published.sync)
            if let previousState {
                emitWithdrawals(previous: previousState, next: published)
                if onNotifyDetails != nil || onNotify != nil {
                    emitNotifications(previous: previousState, next: published) { title, body, botID, kind, details in
                        if let onNotifyDetails {
                            onNotifyDetails(title, body, botID, kind, details)
                        } else {
                            onNotify?(title, body, botID, kind)
                        }
                    }
                }
            } else {
                seedNotifications(published)
            }
        }
    }

    private func rememberApprovalID(_ id: String) -> Bool {
        guard notifiedApprovalIDs.insert(id).inserted else { return false }
        notifiedApprovalOrder.append(id)
        if notifiedApprovalOrder.count > 512 {
            notifiedApprovalIDs.remove(notifiedApprovalOrder.removeFirst())
        }
        return true
    }

    private func seedNotifications(_ snapshot: WorkspaceState) {
        for approval in snapshot.approvals { _ = rememberApprovalID(approval.id) }
        for bot in snapshot.bots {
            if let seq = bot.row.int("notification_seq"), seq > 0 {
                notifiedBotSeqs[bot.id] = max(notifiedBotSeqs[bot.id] ?? 0, seq)
            }
        }
    }

    private func emitWithdrawals(previous: WorkspaceState, next: WorkspaceState) {
        guard let onWithdrawNotifications else { return }
        let nextApprovalIDs = Set(next.approvals.map(\.id))
        let withdrawnRequests = previous.approvals
            .filter { !$0.isExternalGroup && !nextApprovalIDs.contains($0.id) }
            .map(\.id)
        let prevBots = Dictionary(previous.bots.map { ($0.id, $0) }, uniquingKeysWith: { _, latest in latest })
        let withdrawnBots = next.bots
            .filter { bot in
                guard bot.unreadCount == 0, let prior = prevBots[bot.id], prior.unreadCount > 0 else { return false }
                return true
            }
            .map(\.id)
        if !withdrawnRequests.isEmpty || !withdrawnBots.isEmpty {
            onWithdrawNotifications(withdrawnRequests, withdrawnBots)
        }
    }

    private func emitNotifications(
        previous: WorkspaceState,
        next: WorkspaceState,
        notify: @MainActor (String, String, String, BotNotificationKind, BotNotificationDetails) -> Void
    ) {
        let oldApprovals = Set(previous.approvals.map(\.id))
        for approval in next.approvals where !approval.isExternalGroup && !oldApprovals.contains(approval.id) {
            guard rememberApprovalID(approval.id) else { continue }
            let bot = next.bots.first(where: { $0.id == approval.botID })
            #if os(iOS)
            let action: String
            if let mobilePreview = approval.mobilePreview, !mobilePreview.isEmpty {
                action = mobilePreview
            } else if approval.isPlanProposal {
                action = "方案已整理好，可以开始吗？"
            } else if approval.toolName == "memory.forget" {
                action = "需要清理相关记忆，允许吗？"
            } else if approval.toolName == "connector.call" {
                action = "需要调用连接器，允许吗？"
            } else if approval.toolName == "agent.update" {
                action = "需要修改助手资料，允许吗？"
            } else if approval.toolName == "user.avatar" {
                action = "需要修改账号头像，允许吗？"
            } else if approval.title.isEmpty || approval.title == approval.toolName {
                action = "有一项操作待你批准"
            } else {
                action = "需要\(approval.title)，允许吗？"
            }
            // Safety gate: never infer quick=true; keep Core's explicit boolean only.
            let requestMeta = NotificationRequestMetadata(
                id: approval.id,
                kind: "permission",
                quick: approval.quick == true ? true : nil,
                command: approval.command,
                hash: approval.argumentHash.isEmpty ? nil : approval.argumentHash
            )
            notify(
                bot?.notificationTitle ?? "助手",
                action,
                approval.botID,
                .approval,
                BotNotificationDetails(stage: "needs_you", request: requestMeta, durationMs: nil)
            )
            #else
            let botName = bot?.name ?? "助手"
            notify("需要你批准", "\(botName) · \(approval.title)", approval.botID, .approval, BotNotificationDetails())
            #endif
        }
        let oldBots = Dictionary(previous.bots.map { ($0.id, $0) }, uniquingKeysWith: { _, latest in latest })
        for bot in next.bots {
            #if os(iOS)
            guard bot.unreadCount > 0 else { continue }
            let prior = oldBots[bot.id]
            guard let reply = bot.mobileReply(after: prior) else { continue }
            if let seq = reply.seq {
                guard seq > (notifiedBotSeqs[bot.id] ?? 0) else { continue }
                notifiedBotSeqs[bot.id] = seq
            }
            let inferredStage: String?
            if let stage = reply.stage, !stage.isEmpty {
                inferredStage = stage
            } else {
                switch reply.kind {
                case .report: inferredStage = "done"
                case .urgentReply: inferredStage = Self.inferredUrgentBotStage(preview: reply.body)
                case .approval: inferredStage = "needs_you"
                case .reply, .knowledgeReminder: inferredStage = nil
                }
            }
            let details = BotNotificationDetails(stage: inferredStage, request: nil, durationMs: reply.durationMs)
            if reply.kind == .knowledgeReminder {
                notify(reply.title, "有新的主动提醒，打开 NexBot 查看", bot.id, .knowledgeReminder, details)
            } else {
                notify(reply.title, reply.body, bot.id, reply.kind, details)
            }
            #else
            guard let prior = oldBots[bot.id], bot.unreadCount > prior.unreadCount else { continue }
            if bot.lastMessageIsKnowledgeReminder {
                notify(bot.notificationTitle, "有新的主动提醒，打开 NexBot 查看", bot.id, .knowledgeReminder, BotNotificationDetails())
            } else {
                let preview = bot.lastMessage.map(AttachmentLink.preview).flatMap { $0.isEmpty ? nil : $0 } ?? "收到新消息"
                notify(bot.name, preview, bot.id, .reply, BotNotificationDetails())
            }
            #endif
        }
    }

    private static func inferredUrgentBotStage(preview: String) -> String {
        let trimmed = preview.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.hasSuffix("？") || trimmed.hasSuffix("?") { return "asked" }
        let errorCues = ["错误：", "错误:", "受阻", "未完成", "未能", "出错", "失败", "异常", "中断", "超时", "不足", "无效", "拒绝", "断开", "过期", "受限", "无法"]
        if errorCues.contains(where: { trimmed.contains($0) }) { return "error" }
        return "decide"
    }

    private func cachedHistory(for bot: String) async -> Feed? {
        guard let scope = diskCacheScope else { return nil }
        let cached = await LocalContentCache.shared.load(Feed.self, scope: scope, key: "history:" + bot)
        return scope == diskCacheScope ? cached : nil
    }

    private func restoreCachedBots(scope: String) async {
        guard let saved = await LocalContentCache.shared.load(StoredBots.self, scope: scope, key: Self.botsCacheKey) else { return }
        guard state == nil, diskCacheScope == scope, cachedBots.isEmpty, !saved.bots.isEmpty else { return }
        cachedBots = saved.bots
        if let selectedBotID { hydrateCachedHistory(for: selectedBotID) }
    }

    private func hydrateCachedHistory(for botID: String) {
        guard let scope = diskCacheScope else { return }
        let conv = conversation(for: botID)
        guard conv.messages.isEmpty, conv.loadedSync == nil else { return }
        Task { [weak self] in
            guard let self, let cached = await LocalContentCache.shared.load(Feed.self, scope: scope, key: "history:" + botID) else { return }
            if let prepareMessages = self.prepareMessages { await prepareMessages(cached.messages.suffix(Self.preparedMessages)) }
            guard self.diskCacheScope == scope else { return }
            self.conversation(for: botID).hydratePreview(cached.messages, hasOlder: cached.hasOlder)
        }
    }

    private static func botStamp(_ bot: Bot) -> String {
        "\(bot.row.int("last_message_at") ?? 0)|\(bot.lastMessage ?? "")|\(bot.unreadCount)|\(bot.readSeq)"
    }

    private static func botsSignature(_ bots: [Bot]) -> String {
        bots.map { "\($0.id)|\($0.version)|\($0.name)|\(botStamp($0))" }.joined(separator: "\n")
    }

    private func scheduleBotsSave(_ bots: [Bot]) {
        guard let scope = diskCacheScope else { return }
        let sig = "\(scope)\n\(Self.botsSignature(bots))"
        guard sig != lastSavedBotsSig else { return }
        lastSavedBotsSig = sig
        botsSaveTask?.cancel()
        botsSaveTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(500))
            guard !Task.isCancelled, let self, self.diskCacheScope == scope else { return }
            let record = StoredBots(bots: bots, savedAt: Int(Date().timeIntervalSince1970 * 1000))
            await LocalContentCache.shared.enqueue(record, scope: scope, key: Self.botsCacheKey)
        }
    }

    /// Serially prefetches the latest messages of every non-topic Bot in the background after startup.
    private func scheduleBotPrefetch(bots: [Bot], sync: SyncIdentity) {
        botPrefetchTask?.cancel()
        botPrefetchTask = nil
        guard started, connection == .connected, let scope = diskCacheScope else { return }
        let activeBot = chatVisible ? selectedBotID : nil
        let targets = bots.filter { bot in
            guard !bot.startsNewTopic, bot.id != activeBot else { return false }
            return prefetchedBots["\(scope)\0\(bot.id)"] != Self.botStamp(bot)
        }
        guard !targets.isEmpty else { return }
        botPrefetchTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(2500))
            guard !Task.isCancelled, let self else { return }
            await self.runBotPrefetch(scope: scope, sync: sync, targets: targets)
        }
    }

    private func runBotPrefetch(scope: String, sync expected: SyncIdentity, targets: [Bot]) async {
        for bot in targets {
            guard !Task.isCancelled, started, connection == .connected, diskCacheScope == scope else { return }
            if chatVisible && selectedBotID == bot.id { continue }
            let stampKey = "\(scope)\0\(bot.id)"
            let stamp = Self.botStamp(bot)
            if prefetchedBots[stampKey] == stamp { continue }
            let cached = await LocalContentCache.shared.load(Feed.self, scope: scope, key: "history:" + bot.id)
            guard !Task.isCancelled, started, connection == .connected, diskCacheScope == scope else { return }
            let same = cached?.sync.sameDurableStore(as: expected) == true && (cached?.sync.cursor ?? 0) <= expected.cursor
            var history = same ? (cached?.messages ?? []) : []
            var feedSync = same ? (cached?.sync ?? expected) : expected
            var older = same ? cached?.hasOlder : nil
            var pages = 0
            do {
                var feed = try await client.feed(
                    bot: bot.id,
                    after: same ? (history.last?.seq ?? 0) : nil,
                    around: nil,
                    at: same ? (history.last?.row.int("created_at") ?? 0) : expected.at
                )
                while !Task.isCancelled {
                    guard diskCacheScope == scope else { return }
                    guard feed.sync.sameDurableStore(as: expected) else { break }
                    feedSync = feed.sync
                    if !same && pages == 0 { older = feed.hasOlder ?? (feed.messages.count >= 100) }
                    let last = history.last?.seq ?? 0
                    history += feed.messages.filter { $0.seq > last }
                    pages += 1
                    guard feed.hasMore, pages < 5, let lastRow = feed.messages.last, lastRow.seq > last else { break }
                    feed = try await client.feed(bot: bot.id, after: lastRow.seq, around: nil, at: lastRow.row.int("created_at") ?? 0)
                }
                if !Task.isCancelled, diskCacheScope == scope {
                    let stored = Feed(messages: Array(history.suffix(200)), sync: feedSync, hasOlder: history.count > 200 || (older ?? false))
                    await LocalContentCache.shared.enqueue(stored, scope: scope, key: "history:" + bot.id)
                    prefetchedBots[stampKey] = stamp
                }
            } catch {
                if Task.isCancelled { return }
            }
            try? await Task.sleep(for: .milliseconds(350))
        }
    }

    // MARK: Actions

    private nonisolated static func isApprovalGoneError(_ error: CoreError) -> Bool {
        if error.code == "not_found" || error.status == 404 { return true }
        return error.message == "审批已失效"
            || error.message == "任务、权限或审批已变化"
            || error.message == "设备授权已变化，请发送新的要求重新审批"
    }

    private nonisolated static func isTransientApprovalError(_ error: CoreError) -> Bool {
        if Self.isApprovalGoneError(error) || error.code == "unknown" { return false }
        if error.kind == .network || error.code == "timeout" { return true }
        guard let status = error.status else { return true }
        if (400..<500).contains(status) && status != 408 && status != 429 { return false }
        return status == 0 || status == 408 || status == 429 || status >= 500
    }

    private func runApprovalDecisionInBackground(
        id: String,
        botID: String?,
        operation: @escaping @Sendable () async throws -> Void
    ) async {
        if let botID { approvalErrors.removeValue(forKey: botID) }
        optimisticallyHiddenApprovalIDs.insert(id)
        let background = Task { @MainActor in
            let retryDelaysMs: [UInt64] = [600, 1500]
            var lastError: Error?
            for attempt in 0...retryDelaysMs.count {
                do {
                    try await operation()
                    await self.refresh()
                    self.optimisticallyHiddenApprovalIDs.remove(id)
                    return
                } catch {
                    lastError = error
                    let wrapped = CoreError.wrap(error)
                    if Self.isApprovalGoneError(wrapped) {
                        await self.refresh()
                        self.optimisticallyHiddenApprovalIDs.remove(id)
                        return
                    }
                    if !Self.isTransientApprovalError(wrapped) {
                        break
                    }
                    if attempt < retryDelaysMs.count {
                        try? await Task.sleep(for: .milliseconds(retryDelaysMs[attempt]))
                    }
                }
            }
            let wrapped = lastError.map { self.report($0) }
            self.optimisticallyHiddenApprovalIDs.remove(id)
            let resolvedBotID = botID ?? self.state?.approvals.first(where: { $0.id == id })?.botID ?? self.selectedBotID
            if let resolvedBotID {
                let detail = wrapped?.message ?? "请重试"
                self.approvalErrors[resolvedBotID] = detail.hasPrefix("审批") ? detail : "审批失败：\(detail)"
            }
            await self.refresh()
        }
        await background.value
    }

    /// Approve or deny. Dismisses immediately (before the first suspension point) and runs asynchronously with bounded retry.
    public func decide(_ approval: Approval, allow: Bool, remember: Bool = false) async throws {
        try await decideApproval(id: approval.id, hash: approval.argumentHash, allow: allow, remember: remember, botID: approval.botID)
    }

    public func decide(_ approval: Approval, decision: ToolApprovalDecision) async throws {
        let client = self.client
        let id = approval.id
        let hash = approval.argumentHash
        await runApprovalDecisionInBackground(id: id, botID: approval.botID) {
            try await client.decide(approval: id, hash: hash, decision: decision)
        }
    }

    /// Approve or deny by explicit approval id and committed argument hash (e.g. a waiting `NexBotPlan`).
    public func decideApproval(id: String, hash: String, allow: Bool, remember: Bool = false, botID: String? = nil) async throws {
        let client = self.client
        let resolvedBotID = botID ?? state?.approvals.first(where: { $0.id == id })?.botID
        await runApprovalDecisionInBackground(id: id, botID: resolvedBotID) {
            try await client.decide(approval: id, hash: hash, allow: allow, remember: remember)
        }
    }

    public func revokeApprovalRule(_ rule: ApprovalRule) async throws {
        do { try await client.revokeApprovalRule(id: rule.id, botID: rule.botID) } catch { throw report(error) }
        await refresh()
    }

    /// Loads `/api/clients` into ``sessions`` and ``managedDevices``.
    public func loadSessions() async throws {
        do {
            let list = try await client.clientSessions()
            sessions = list.sessions
            currentSessionID = list.currentSessionId
            if let max = list.maxSessions, max > 0 {
                maxClientSessions = max
            }
            managedDevices = list.devices ?? ManagedDevice.synthesize(from: list.sessions, currentSessionID: list.currentSessionId)
        } catch {
            throw report(error)
        }
    }

    public func revokeSession(_ id: String) async throws {
        do { try await client.revoke(sessionID: id) } catch { throw report(error) }
        try await loadSessions()
    }

    public func deleteDevice(_ device: ManagedDevice) async throws {
        do {
            try await client.deleteDevice(deviceID: device.deviceId, sessionID: device.sessionId)
        } catch let error as CoreError where error.status == 404 {
            if let sessionID = device.sessionId {
                do { try await client.revoke(sessionID: sessionID) } catch { throw report(error) }
            } else {
                throw report(error)
            }
        } catch {
            throw report(error)
        }
        try await loadSessions()
    }

    @discardableResult
    public func renameDevice(_ device: ManagedDevice, name: String) async throws -> String {
        let updated: String
        do {
            updated = try await client.renameDevice(deviceID: device.deviceId, sessionID: device.sessionId, name: name)
        } catch {
            throw report(error)
        }
        try await loadSessions()
        return updated
    }

    @discardableResult
    public func cleanOfflineDevices() async throws -> Int {
        let removed: Int
        do { removed = try await client.cleanOfflineDevices() } catch { throw report(error) }
        try await loadSessions()
        return removed
    }

    /// Wakes a sleeping cloud machine. Core answers `ok: false` with a `detail` when the wake failed.
    public func wakeDevice(_ device: ManagedDevice) async throws {
        guard let deviceID = device.deviceId, !deviceID.isEmpty else { return }
        let result: CoreClient.ExternalBotWakeResult
        do { result = try await client.wakeExternalDevice(deviceID: deviceID) } catch { throw report(error) }
        guard result.ok else {
            // Show the failed wake state before surfacing Core's reason.
            try? await loadSessions()
            let detail = result.detail?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            throw CoreError(kind: .http, message: detail.isEmpty ? "唤醒失败" : detail)
        }
        try await loadSessions()
    }

    public func sleepDevice(_ device: ManagedDevice) async throws {
        guard let deviceID = device.deviceId, !deviceID.isEmpty else { return }
        do { try await client.sleepExternalDevice(deviceID: deviceID) } catch { throw report(error) }
        try await loadSessions()
    }

    public func isDeviceOnline(_ deviceID: String) -> Bool {
        state?.onlineDevices.contains(deviceID) == true
    }

    public func linkedDeviceName(for bot: Bot) -> String {
        bot.externalLinkedDeviceID.flatMap { state?.deviceName(for: $0) } ?? "Grok 云电脑"
    }

    public func wakeExternalDevice(deviceID: String) async throws {
        let result: CoreClient.ExternalBotWakeResult
        do { result = try await client.wakeExternalDevice(deviceID: deviceID) } catch { throw report(error) }
        guard result.ok else {
            _ = await refresh()
            let detail = result.detail?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            throw CoreError(kind: .http, message: detail.isEmpty ? "唤醒失败" : detail)
        }
        _ = await refresh()
    }

    public func sleepExternalDevice(deviceID: String) async throws {
        do { try await client.sleepExternalDevice(deviceID: deviceID) } catch { throw report(error) }
        _ = await refresh()
    }
}
