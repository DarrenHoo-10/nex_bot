import Foundation
import Observation

public enum CliNotificationKind: Sendable {
    case request, waiting, decide, question, error, reply
}

/// Optional metadata accompanying a local CLI notification so iOS fallback alerts match remote pushes.
public struct CliNotificationDetails: Equatable, Sendable {
    public var stage: String?
    public var request: NotificationRequestMetadata?
    public var durationMs: Int?

    public init(stage: String? = nil, request: NotificationRequestMetadata? = nil, durationMs: Int? = nil) {
        self.stage = stage
        self.request = request
        self.durationMs = durationMs
    }
}

/// Shows a local notification. The app supplies the implementation.
public protocol CliNotifying: AnyObject {
    @MainActor func notify(title: String, subtitle: String?, body: String, key: CliSessionKey, kind: CliNotificationKind, details: CliNotificationDetails)
}

public extension CliNotifying {
    @MainActor func notify(title: String, body: String, key: CliSessionKey, kind: CliNotificationKind) {
        notify(title: title, subtitle: nil, body: body, key: key, kind: kind, details: CliNotificationDetails())
    }

    @MainActor func notify(title: String, subtitle: String?, body: String, key: CliSessionKey, kind: CliNotificationKind) {
        notify(title: title, subtitle: subtitle, body: body, key: key, kind: kind, details: CliNotificationDetails())
    }

    @MainActor func notifyRequest(title: String, subtitle: String?, body: String, key: CliSessionKey, id: String) {
        notify(
            title: title,
            subtitle: subtitle,
            body: body,
            key: key,
            kind: .request,
            details: CliNotificationDetails(
                stage: "needs_you",
                request: NotificationRequestMetadata(id: id, kind: "permission", quick: nil, command: nil)
            )
        )
    }
}

/// What the Agent section shows: computers, sessions, transcripts, pending requests and the live link. One HTTP snapshot, then
/// the WebSocket keeps it current.
@MainActor @Observable
public final class CliAgentsModel {
    public struct Transcript: Sendable, Equatable {
        public var epoch = 0 {
            didSet {
                if epoch != oldValue { automaticPages = 0; olderError = nil }
            }
        }
        fileprivate var automaticPages = 0
        public fileprivate(set) var view: String?
        fileprivate var nextBefore: String?
        fileprivate var oldestCursor: String? {
            if let nextBefore, !nextBefore.isEmpty { return nextBefore }
            let real = items.first { !$0.id.hasPrefix("evt:") }
            return view == "conversation" ? real?.turnId : real?.id
        }
        public var items: [CliItem] = []
        public var more = false
        public var loaded = false
        public var loadingOlder = false
        public var olderError: String?
        public var translationEnabled = false
        public var translationAuto = false
        public var translationVerdicts: [String: CliTranslationVerdict] = [:]
        public var error: String?
        public init() {}

        /// A disk preview omits tools and thinking; it must not participate in page reconciliation.
        fileprivate var snapshotBase: CliTranscript.SyncState {
            loaded ? .init(epoch: epoch, items: items, more: more) : .init()
        }

        fileprivate mutating func reset(items: [CliItem], more: Bool, epoch: Int?, view: String?, nextBefore: String? = nil) {
            // A server upgrade (or rollback) can change the cursor and projection without changing epoch.
            let base = self.view == view ? snapshotBase : CliTranscript.SyncState()
            if self.view != view || (epoch != nil && self.epoch != epoch) {
                automaticPages = 0; olderError = nil; translationVerdicts = [:]
            }
            let next = CliTranscript.applySnapshot(base, items: items, more: more, epoch: epoch)
            let keptOlder = !next.items.isEmpty && next.items.first?.id != items.first?.id
            self.view = view
            self.epoch = next.epoch
            self.items = next.items
            self.more = next.more || (keptOlder && self.nextBefore != nil)
            if !keptOlder || self.nextBefore == nil {
                self.nextBefore = nextBefore
            }
            loaded = true; error = nil
        }
    }

    public struct SessionQueueState: Equatable, Sendable {
        public var queue: CliSessionQueue?
        public var anchors: [String: QueueAnchor]
        public var revision: Int
        public var compactInFlight: Bool

        public init(queue: CliSessionQueue? = nil, anchors: [String: QueueAnchor] = [:], revision: Int = 0, compactInFlight: Bool = false) {
            self.queue = queue
            self.anchors = anchors
            self.revision = revision
            self.compactInFlight = compactInFlight
        }
    }

    @MainActor @Observable
    fileprivate final class KeyedBox<Value: Equatable> {
        var value: Value
        init(_ value: Value) { self.value = value }
    }

    public static let selectedKeyDefault = "nexbot.cliSelected"
    public static let notifyDefault = "nexbot.cliNotify"

    public private(set) var devices: [CliDevice] = [] {
        didSet { syncDevicesDerived() }
    }
    public private(set) var managedDeviceNames: [String: String] = [:]
    @ObservationIgnored private var rawCliDevices: [CliDevice] = []
    @ObservationIgnored private var managedDevices: [ManagedDevice]?
    @ObservationIgnored private var clientsRequest = 0
    @ObservationIgnored private var lastClientsRefreshAt = 0
    public var pendingTerminalKey: CliSessionKey?
    public private(set) var activeAuthFlows: [String: CliAuthFlowView] = [:]
    public private(set) var summarySettingsRevision = 0
    public private(set) var translationVersion = 0
    public private(set) var timelineRevision = 0
    public private(set) var sessions: [CliSession] = [] {
        didSet { syncSessionsDerived() }
    }
    #if os(macOS)
    /// The Mac directory never renders context usage or streaming token rates.
    /// Keep its snapshot stable while those fields change in the live session.
    public private(set) var macDirectorySessions: [CliSession] = []
    #endif
    public private(set) var workbench: [CliWorkbenchSession] = []
    public private(set) var workbenchMeta: [CliSessionKey: CliWorkbenchMeta] = [:] {
        didSet { syncWorkbenchDerived() }
    }
    public private(set) var teams: [CliTeamRunView] = [] {
        didSet { syncOpenTaskCount() }
    }
    public private(set) var teamIndex: CliTeamIndex = .empty {
        didSet { syncTeamBoxes() }
    }
    /// Latest `attention` push from Core; nil until received or after disconnect/reconnect/account switch.
    public private(set) var attention: CliAttentionSnapshot? {
        didSet { syncAttentionBoxes() }
    }
    /// Scalar / value-published summaries so headers & badges do not subscribe to full `attention`/`teams`/`sessions`/`now`.
    public private(set) var hasAttention = false
    public private(set) var attentionNeedsYou: Int?
    public private(set) var attentionUnread = 0
    public private(set) var attentionCountedKeys: Set<CliSessionKey> = []
    public private(set) var attentionUnreadKeys: Set<CliSessionKey> = []
    /// Non-idle attention phase per session key so the recent overview layout reacts to phase changes
    /// without subscribing to full `attention` preview/timestamp updates.
    public private(set) var attentionPhaseByKey: [CliSessionKey: CliAttentionPhase] = [:]
    public private(set) var publishedWaitingCount = 0
    public private(set) var publishedOpenTaskCount = 0
    public private(set) var publishedPendingCounts: [CliSessionKey: Int] = [:]
    /// Per-session oldest active waiting request summary (line + creation order), published only on diff
    /// so `directory()` can precompute branch waiting lines and refresh whenever request copy or order changes.
    public private(set) var publishedWaitingSummaries: [CliSessionKey: CliSessionWaitingSummary] = [:]
    /// Latest `GET /api/cli-agents/board` snapshot; nil until loaded or after disconnect/reconnect/account switch.
    public private(set) var board: CliBoard?
    /// Error text from the latest `refreshBoard()` failure, if any.
    public private(set) var boardError: String?
    /// Set by the task board view on appear/disappear to drive immediate load, 0.5s debounced updates, and 15s polling.
    public var boardVisible = false {
        didSet {
            guard boardVisible != oldValue else { return }
            updateBoardSync()
        }
    }
    /// Deduplicated session keys currently visible in the session list, for keyboard stepping.
    @ObservationIgnored public var visibleSessionKeys: [CliSessionKey] = []
    @ObservationIgnored private var seenTracker = CliAttentionSeenTracker()
    @ObservationIgnored private var seenGeneration = 0
    public private(set) var deletedKeys: Set<CliSessionKey> = [] {
        didSet { syncDeletedDerived() }
    }
    private var pendingRemovals: [CliSessionKey: UUID] = [:] {
        didSet { syncPendingRemovalsDerived() }
    }
    private var pendingHides: [CliSessionKey: Int] = [:]
    public var removalError: String?
    public private(set) var requests = CliRequestStore() {
        didSet { syncRequestsDerived() }
    }
    @ObservationIgnored private var listBatch: (devices: [CliDevice], sessions: [CliSession])?
    @ObservationIgnored private var fragments: [CliSessionKey: (items: [CliItem], reset: Bool, more: Bool?, epoch: Int?, removeIds: [String]?, view: String?, nextBefore: String?)] = [:]
    public private(set) var queues: [CliSessionKey: CliSessionQueue] = [:] {
        didSet { syncQueueBoxes() }
    }
    private var compactRequests: [CliSessionKey: UUID] = [:] {
        didSet { syncQueueBoxes() }
    }
    /// A claim can complete between two SwiftUI renders. Keep its original position and the native
    /// user records already present before dispatch until the session subscription closes.
    public struct QueueAnchor: Sendable, Equatable {
        public var entry: CliQueuedEntry
        public let priorEchoIDs: Set<String>
        public let hasPriorBoundary: Bool
        public let boundaryEpoch: Int?
        public let boundaryTailID: String?
        public var observedDeliveredAt: Int?

        public init(
            entry: CliQueuedEntry,
            priorEchoIDs: Set<String>,
            hasPriorBoundary: Bool = false,
            boundaryEpoch: Int? = nil,
            boundaryTailID: String? = nil,
            observedDeliveredAt: Int? = nil
        ) {
            self.entry = entry
            self.priorEchoIDs = priorEchoIDs
            self.hasPriorBoundary = hasPriorBoundary
            self.boundaryEpoch = boundaryEpoch
            self.boundaryTailID = boundaryTailID
            self.observedDeliveredAt = observedDeliveredAt
        }
    }
    public private(set) var workspaceGeneration: Int = 0
    public private(set) var rekeyVersion: Int = 0
    @ObservationIgnored private var rekeyTargets: [CliSessionKey: CliSessionKey] = [:]
    @ObservationIgnored private var logicalIdentities: [CliSessionKey: CliSessionKey] = [:]
    public private(set) var queueAnchors: [CliSessionKey: [String: QueueAnchor]] = [:] {
        didSet { syncQueueBoxes() }
    }
    /// Monotonic counter incremented each time a server queue snapshot is received for a session.
    public private(set) var queueRevision: [CliSessionKey: Int] = [:] {
        didSet { syncQueueBoxes() }
    }
    @ObservationIgnored private var pendingQueuePriorEchoIDs: [CliSessionKey: [String: (echoText: String, ids: Set<String>, epoch: Int, tailID: String?)]] = [:]
    public private(set) var telemetries: [CliSessionKey: CliSessionTelemetry] = [:] {
        didSet { syncTelemetryBoxes() }
    }
    public private(set) var transcripts: [CliSessionKey: Transcript] = [:] {
        didSet { syncTranscriptBoxes() }
    }
    public private(set) var suggestions: [CliSessionKey: CliSuggestion] = [:]
    @ObservationIgnored private var closedTranscripts: [CliSessionKey: Date] = [:]
    @ObservationIgnored private var nextCloseToken = 0
    @ObservationIgnored private var closeTokens: [CliSessionKey: Int] = [:]
    @ObservationIgnored private var streamSubTasks: [CliSessionKey: (id: UInt64, task: Task<Void, Never>)] = [:]
    @ObservationIgnored private var nextStreamSubID: UInt64 = 0
    public private(set) var supervision: CliSupervision?
    /// Workspace-wide automation pause toggle (Bot dispatches, Team deliveries, automatic supervision).
    public private(set) var automationPaused = false
    public private(set) var automationPauseBusy = false
    /// New sessions being started, newest first.
    public private(set) var launches: [CliLaunch] = [] {
        didSet { syncLaunchesDerived() }
    }
    /// The first message of a session started here, until its transcript holds it.
    public private(set) var echoes: [CliSessionKey: CliLaunchEcho] = [:] {
        didSet { syncEchoBoxes() }
    }
    /// The launch key each started session was shown under, so what was typed there can follow it.
    public private(set) var launchedFrom: [CliSessionKey: CliSessionKey] = [:]
    public private(set) var link: CliAgentStream.Status = .idle
    /// Incremented whenever a new `CliAgentStream` is created so mounted terminal controllers rebind cleanly.
    public private(set) var streamRevision = 0
    /// A first list has arrived.
    public private(set) var loaded = false
    public private(set) var loadError: String?
    /// Epoch milliseconds, refreshed on request/expiry events and coarsely on list updates.
    public private(set) var now: Int = CliAgentsModel.currentMs() {
        didSet {
            rawNow = now
            syncRequestsDerived()
        }
    }

    public var showHidden = false
    public private(set) var selectedKey: CliSessionKey?
    /// One-shot navigation request (e.g. tapping a local notification on iOS) consumed by `AgentSessionsView`.
    public var pendingNavigationKey: CliSessionKey?
    public private(set) var notificationsOn: Bool
    public var notifier: (any CliNotifying)?
    /// Called when the WebSocket closes with 4401 (unauthorized/expired session).
    public var onUnauthorized: (@MainActor () -> Void)?
    /// Called when a session continues or promotes to a new key so pinned tabs can follow it before pruning.
    public var onSessionRekey: (@MainActor (_ oldKey: CliSessionKey, _ newKey: CliSessionKey) -> Void)?
    /// Called when the workspace is reset (logout / account switch / stop) so app-level send/draft state clears.
    public var onWorkspaceCleared: (@MainActor () -> Void)?
    /// Called when a session is removed/deleted from the workspace so app-level send/draft state drops it.
    public var onSessionDeleted: (@MainActor (_ key: CliSessionKey) -> Void)?
    /// Fired when Core confirms a request card has been resolved, so the app can withdraw delivered notifications.
    public var onRequestResolved: (@MainActor (_ key: CliSessionKey, _ id: String) -> Void)?
    /// Fired when a session is marked seen, so the app can withdraw delivered notifications for that session.
    public var onSessionSeen: (@MainActor (_ key: CliSessionKey) -> Void)?
    /// Parses the newest replies of a stored session off the main thread before they are shown, so opening it does not do
    /// that inside the push animation. Set by the phone app.
    @ObservationIgnored public var prepareReplies: (@Sendable ([String]) async -> Void)?
    /// True while the app is in front; notifications are only for when it is not.
    public var isForeground: @MainActor () -> Bool = { true }
    /// Optional per-session suppression predicate (used on iOS so foreground notifications still surface outside the active session).
    public var suppressesNotification: (@MainActor (CliSessionKey) -> Bool)?

    @ObservationIgnored private let clientProvider: @MainActor () -> CoreClient
    @ObservationIgnored private let defaults: UserDefaults
    @ObservationIgnored public private(set) var stream: CliAgentStream?
    @ObservationIgnored private var eventTask: Task<Void, Never>?
    @ObservationIgnored private var expiryTask: Task<Void, Never>?
    @ObservationIgnored private var idleTask: Task<Void, Never>?
    @ObservationIgnored private var generation = 0
    @ObservationIgnored private var workbenchGeneration = 0
    @ObservationIgnored private var teamGeneration = 0
    @ObservationIgnored private var pauseGeneration = 0
    @ObservationIgnored private var requestsGeneration = 0
    @ObservationIgnored private var reconnectLinkGeneration = 0
    @ObservationIgnored private var reconnectTranscriptTasks: [CliSessionKey: Task<Void, Never>] = [:]
    @ObservationIgnored private var reconnectQueueTasks: [CliSessionKey: Task<Void, Never>] = [:]
    @ObservationIgnored var reconnectCatchUpDelay: Duration = .milliseconds(1200)
    @ObservationIgnored private var boardGeneration = 0
    @ObservationIgnored private var boardRequest = 0
    @ObservationIgnored private var boardDebounceTask: Task<Void, Never>?
    @ObservationIgnored private var boardPollTask: Task<Void, Never>?
    @ObservationIgnored var boardDebounceDuration: Duration = .milliseconds(500)
    @ObservationIgnored var boardPollInterval: Duration = .seconds(15)
    @ObservationIgnored var boardSleep: @Sendable (Duration) async throws -> Void = { try await Task.sleep(for: $0) }
    @ObservationIgnored private var snapshotRequest = 0
    @ObservationIgnored private var started = false
    @ObservationIgnored private var opened = false
    @ObservationIgnored private var previousStates: [CliSessionKey: CliSessionState]?
    @ObservationIgnored private var previousRequestIds: Set<String>?
    @ObservationIgnored private var notifiedAttentionEvents: Set<String> = []
    @ObservationIgnored private var notifiedAttentionOrder: [String] = []
    @ObservationIgnored private var workingStartedAt: [CliSessionKey: Int] = [:]
    @ObservationIgnored private var subscribed: [CliSessionKey: Int] = [:]
    private static let hotSessionLimit = 20
    private static let directoryCacheKey = "cli-dir"

    private nonisolated static func isPersistable(_ item: CliItem) -> Bool {
        item.kind != .tool && item.kind != .thinking && !(item.kind == .assistant && item.replyPhase == "commentary")
    }

    private struct StoredTail: Codable, Sendable {
        var marks: [String]
        var items: [CliItem]
        var epoch: Int?
        var translationEnabled: Bool?
        var translationAuto: Bool? = nil
        var view: String?
        var syncedActivityAt: Int?
        var olderCursors: [String]?

        var persistable: StoredTail {
            if view == "conversation", items.allSatisfy(CliAgentsModel.isPersistable) { return self }
            // A legacy Core sent its entire process log. Keep only conversation records on disk,
            // and keep a known hash only alongside the exact original record it described.
            let visible = Set(CliTranscript.conversation(items, active: false).flatMap(\.items).map(\.id))
            let saved = items.indices.filter { items[$0].kind == .turn || visible.contains(items[$0].id) }
            return StoredTail(marks: marks.count == items.count ? saved.map { marks[$0] } : [],
                              items: saved.map { items[$0] }, epoch: epoch, translationEnabled: translationEnabled,
                              translationAuto: translationAuto,
                              view: view, syncedActivityAt: syncedActivityAt, olderCursors: olderCursors)
        }
    }

    private struct StoredDirectory: Codable, Sendable {
        var devices: [CliDevice]
        var sessions: [CliSession]
        var workbench: [CliWorkbenchSession]?
        var teams: [CliTeamRunView]?
        var savedAt: Int
    }

    private struct StoredOlderPage: Codable, Sendable {
        var items: [CliItem]
        var more: Bool
        var epoch: Int?
        var view: String?
    }
    @ObservationIgnored private var cachedTails: [CliSessionKey: StoredTail] = [:]
    private var visibleDetails: [CliSessionKey: ExecutionDetail] = [:]
    @ObservationIgnored private let sentPreviews: NSCache<NSString, NSData> = {
        let cache = NSCache<NSString, NSData>()
        cache.countLimit = 16
        cache.totalCostLimit = 24 * 1024 * 1024
        return cache
    }()
    @ObservationIgnored private var detailTasks: [CliSessionKey: Task<Void, Never>] = [:]
    @ObservationIgnored private var recentDetails: [CliSessionKey: [StoredDetail]] = [:]
    private var openGeneration: [CliSessionKey: UUID] = [:]
    @ObservationIgnored private var pendingSnapshots = Set<CliSessionKey>()
    @ObservationIgnored private var notificationTranscript: CliSessionKey?
    @ObservationIgnored private var readingFirstPage = Set<CliSessionKey>()
    @ObservationIgnored var contentCache = LocalContentCache.shared
    @ObservationIgnored private let cacheScope: @MainActor () -> String?
    @ObservationIgnored private var authorizedScope: String?
    @ObservationIgnored private var awaitingCacheAuthorization = false
    @ObservationIgnored private var hasServerList = false
    @ObservationIgnored private var protectedSessions: (scope: String, keys: [CliSessionKey])?
    @ObservationIgnored private var directorySaveTask: Task<Void, Never>?
    @ObservationIgnored private var directorySaveDirty = false
    @ObservationIgnored private var directorySaveScope: String?
    @ObservationIgnored private var prefetchTask: Task<Void, Never>?
    @ObservationIgnored private var prefetchTaskToken: UUID?
    @ObservationIgnored private var prefetchRetryTask: Task<Void, Never>?
    @ObservationIgnored private var prefetchRetryTargetMs: Int?
    @ObservationIgnored private var prefetchTimeoutTask: Task<Void, Never>?
    @ObservationIgnored private var prefetchWindowSignature: String?
    @ObservationIgnored private var prefetchedActivity: [String: Int] = [:]
    @ObservationIgnored private var prefetchFailures: [String: (activity: Int, attempts: Int, nextRetryAt: Int)] = [:]
    @ObservationIgnored private var prefetchKey: CliSessionKey?
    @ObservationIgnored private var prefetchPrior: StoredTail?
    @ObservationIgnored private var prefetchResult: Bool?
    @ObservationIgnored private var prefetchContinuation: CheckedContinuation<Bool, Never>?
    // MARK: Per-key observation backing indexes & boxes (untracked reads avoid subscribing views to whole collections)
    @ObservationIgnored private var rawNow: Int = CliAgentsModel.currentMs()
    @ObservationIgnored private var rawDevicesById: [String: CliDevice] = [:]
    @ObservationIgnored private var rawSessions: [CliSession] = []
    @ObservationIgnored private var rawSessionsByKey: [CliSessionKey: CliSession] = [:]
    @ObservationIgnored private var rawDisplaySessionsByKey: [CliSessionKey: CliSession] = [:]
    @ObservationIgnored private var rawSideCountByParent: [CliSessionKey: Int] = [:]
    @ObservationIgnored private var rawWorkbenchMetaByKey: [CliSessionKey: CliWorkbenchMeta] = [:]
    @ObservationIgnored private var rawDeletedKeys: Set<CliSessionKey> = []
    @ObservationIgnored private var rawPendingRemovalKeys: Set<CliSessionKey> = []
    @ObservationIgnored private var rawLaunches: [CliLaunch] = []
    @ObservationIgnored private var rawRequests = CliRequestStore()
    @ObservationIgnored private var rawPendingCounts: [CliSessionKey: Int] = [:]
    @ObservationIgnored private var rawWaitingLinesByKey: [CliSessionKey: String] = [:]
    @ObservationIgnored private var rawCardsByKey: [CliSessionKey: [CliRequestRecord]] = [:]
    @ObservationIgnored private var rawShownCardsByKey: [CliSessionKey: [CliRequestRecord]] = [:]
    @ObservationIgnored private var rawCardStatesByKey: [CliSessionKey: [String: CliCardState]] = [:]
    @ObservationIgnored private var rawAttention: CliAttentionSnapshot?
    @ObservationIgnored private var rawAttentionByKey: [CliSessionKey: CliAttentionView] = [:]
    @ObservationIgnored private var rawTeams: [CliTeamRunView] = []
    @ObservationIgnored private var rawPaneRunsByLead: [CliSessionKey: [CliTeamRunView]] = [:]
    @ObservationIgnored private var rawLiveRunsByLead: [CliSessionKey: [CliTeamRunView]] = [:]
    @ObservationIgnored private var rawWorkerBindingByKey: [CliSessionKey: CliTeamWorkerBinding] = [:]
    @ObservationIgnored private var rawTranscriptsByKey: [CliSessionKey: Transcript] = [:]
    @ObservationIgnored private var rawQueueStateByKey: [CliSessionKey: SessionQueueState] = [:]
    @ObservationIgnored private var rawTelemetriesByKey: [CliSessionKey: CliSessionTelemetry] = [:]
    @ObservationIgnored private var rawEchoesByKey: [CliSessionKey: CliLaunchEcho] = [:]

    @ObservationIgnored private var sessionBoxes: [CliSessionKey: KeyedBox<CliSession?>] = [:]
    @ObservationIgnored private var displaySessionBoxes: [CliSessionKey: KeyedBox<CliSession?>] = [:]
    @ObservationIgnored private var deletedKeyBoxes: [CliSessionKey: KeyedBox<Bool>] = [:]
    @ObservationIgnored private var sideCountBoxes: [CliSessionKey: KeyedBox<Int>] = [:]
    @ObservationIgnored private var attentionBoxes: [CliSessionKey: KeyedBox<CliAttentionView?>] = [:]
    @ObservationIgnored private var workbenchMetaBoxes: [CliSessionKey: KeyedBox<CliWorkbenchMeta?>] = [:]
    @ObservationIgnored private var cardsBoxes: [CliSessionKey: KeyedBox<[CliRequestRecord]>] = [:]
    @ObservationIgnored private var shownCardsBoxes: [CliSessionKey: KeyedBox<[CliRequestRecord]>] = [:]
    @ObservationIgnored private var cardStatesBoxes: [CliSessionKey: KeyedBox<[String: CliCardState]>] = [:]
    @ObservationIgnored private var pendingCountBoxes: [CliSessionKey: KeyedBox<Int>] = [:]
    @ObservationIgnored private var waitingLineBoxes: [CliSessionKey: KeyedBox<String?>] = [:]
    @ObservationIgnored private var paneTeamRunBoxes: [CliSessionKey: KeyedBox<[CliTeamRunView]>] = [:]
    @ObservationIgnored private var liveTeamRunBoxes: [CliSessionKey: KeyedBox<[CliTeamRunView]>] = [:]
    @ObservationIgnored private var workerBindingBoxes: [CliSessionKey: KeyedBox<CliTeamWorkerBinding?>] = [:]
    @ObservationIgnored private var transcriptBoxes: [CliSessionKey: KeyedBox<Transcript>] = [:]
    @ObservationIgnored private var queueStateBoxes: [CliSessionKey: KeyedBox<SessionQueueState>] = [:]
    @ObservationIgnored private var telemetryBoxes: [CliSessionKey: KeyedBox<CliSessionTelemetry?>] = [:]
    @ObservationIgnored private var echoBoxes: [CliSessionKey: KeyedBox<CliLaunchEcho?>] = [:]
    @ObservationIgnored private var olderPageCursors: [CliSessionKey: Set<String>] = [:]
    @ObservationIgnored private var terminal: CliTerminalController?
    @ObservationIgnored private let streamFactory: (@MainActor (CliAgentsModel) -> CliAgentStream)?
    private struct InflightCatalog {
        let token: UUID
        let invalidationGeneration: Int
        let task: Task<CliModelCatalog, Error>
    }
    private static let accountCatalogEngines: Set<CliEngine> = [.codex, .claude, .agy]
    private struct AccountCatalogFingerprint: Equatable {
        let id: String
        let isDefault: Bool
        let status: CliAccountStatus
        let continuationKey: String
        let api: CliAccountApi?
        let agyPool: CliAgyPool?
    }
    @ObservationIgnored private var launchTasks: [String: Task<Void, Never>] = [:]
    @ObservationIgnored private var catalogs: [String: (at: Int, catalog: CliModelCatalog)] = [:]
    @ObservationIgnored private var catalogInflight: [String: InflightCatalog] = [:]
    private var deviceCatalogInvalidations: [String: Int] = [:]
    private var engineCatalogInvalidations: [String: Int] = [:]
    /// How long a send waits between tries while a just-started session is not listed yet.
    @ObservationIgnored var launchRetryNanos: UInt64 = 500_000_000

    public init(client: @escaping @MainActor () -> CoreClient, defaults: UserDefaults = .standard,
                streamFactory: (@MainActor (CliAgentsModel) -> CliAgentStream)? = nil,
                cacheScope: (@MainActor () -> String?)? = nil) {
        clientProvider = client; self.defaults = defaults; self.streamFactory = streamFactory
        self.cacheScope = cacheScope ?? { nil }
        let scope = cacheScope?()
        authorizedScope = scope
        awaitingCacheAuthorization = cacheScope != nil && scope == nil
        selectedKey = defaults.string(forKey: Self.selectedKeyDefault)
        notificationsOn = defaults.string(forKey: Self.notifyDefault) == "1"
        if let scope {
            Task { [weak self] in await self?.restoreCachedDirectory(scope: scope) }
        }
    }

    public var currentClient: CoreClient { clientProvider() }

    nonisolated static func currentMs() -> Int { Int(Date().timeIntervalSince1970 * 1000) }

    // MARK: Per-key Isolated Observation Helpers

    private func keyedBox<V: Equatable>(
        in map: inout [CliSessionKey: KeyedBox<V>],
        key: CliSessionKey,
        initial: @autoclosure () -> V
    ) -> KeyedBox<V> {
        if let existing = map[key] { return existing }
        let created = KeyedBox(initial())
        map[key] = created
        return created
    }

    private func defaultTranscript(for key: CliSessionKey) -> Transcript {
        if let stored = rawTranscriptsByKey[key] { return stored }
        var empty = Transcript()
        empty.loaded = CliLaunches.isLaunchKey(key)
        return empty
    }

    /// Raw session row for `key`, observing only `key` rather than the full `sessions` array.
    public func session(for key: CliSessionKey) -> CliSession? {
        keyedBox(in: &sessionBoxes, key: key, initial: rawSessionsByKey[key]).value
    }

    /// Displayable session row for `key` (applies launches, `pendingRemovals`, `launch.target`, `isDeleted`, and pending request status).
    public func displaySession(for key: CliSessionKey) -> CliSession? {
        keyedBox(in: &displaySessionBoxes, key: key, initial: rawDisplaySessionsByKey[key]).value
    }

    /// Per-session attention view, observing only `key`.
    public func attention(for key: CliSessionKey) -> CliAttentionView? {
        keyedBox(in: &attentionBoxes, key: key, initial: rawAttentionByKey[key]).value
    }

    /// Side-chat count owned by `parentKey`, observing only `parentKey`.
    public func sideSessionCount(for parentKey: CliSessionKey) -> Int {
        keyedBox(in: &sideCountBoxes, key: parentKey, initial: rawSideCountByParent[parentKey] ?? 0).value
    }

    /// Pending request count for `key`, observing only `key`.
    public func pendingCount(for key: CliSessionKey) -> Int {
        keyedBox(in: &pendingCountBoxes, key: key, initial: rawPendingCounts[key] ?? 0).value
    }

    /// Sanitized single-line waiting copy for `key` derived from `requests` via `WaitingItem.line`,
    /// shared across Mac, iPad, and iPhone and observing only `key`.
    public func waitingLine(for key: CliSessionKey) -> String? {
        keyedBox(in: &waitingLineBoxes, key: key, initial: rawWaitingLinesByKey[key]).value
    }

    /// Non-observing snapshot of sanitized waiting copy for `key` (or its active descendant branch)
    /// derived from `requests`, suitable for hover cards and previews.
    public func resolvedWaitingLine(
        for key: CliSessionKey,
        sessionsByKey: [CliSessionKey: CliSession] = [:],
        parentByKey: [CliSessionKey: CliSessionKey] = [:]
    ) -> String? {
        if let direct = rawWaitingLinesByKey[key] { return direct }
        return CliSessionOverview.resolveSessionWaitingLine(
            for: key,
            sessionsByKey: sessionsByKey,
            parentByKey: parentByKey,
            requests: rawRequests,
            now: rawNow
        )
    }

    /// Workbench metadata for `key`, observing only `key`.
    public func workbenchMeta(for key: CliSessionKey) -> CliWorkbenchMeta? {
        keyedBox(in: &workbenchMetaBoxes, key: key, initial: rawWorkbenchMetaByKey[key]).value
    }

    /// Stats-stripped worker binding for `key` (ignores volatile `elapsedMs`/`tokens`/`context` updates).
    public func workerBinding(for key: CliSessionKey) -> CliTeamWorkerBinding? {
        keyedBox(in: &workerBindingBoxes, key: key, initial: rawWorkerBindingByKey[key]).value
    }

    /// Stats-stripped team runs led by `key` for headers & transcript dispatch cards (ignores live `elapsedMs`/`tokens`/`context` updates).
    public func teamPaneRuns(forLead key: CliSessionKey) -> [CliTeamRunView] {
        keyedBox(in: &paneTeamRunBoxes, key: key, initial: rawPaneRunsByLead[key] ?? []).value
    }

    /// Full live team runs led by `key` (including `elapsedMs`/`tokens`/`context`) for open team drawers/popovers.
    public func liveTeamRuns(forLead key: CliSessionKey) -> [CliTeamRunView] {
        keyedBox(in: &liveTeamRunBoxes, key: key, initial: rawLiveRunsByLead[key] ?? []).value
    }

    /// Combined atomic queue/anchors/revision state for `key`, observing only `key`.
    public func queueState(for key: CliSessionKey) -> SessionQueueState {
        keyedBox(in: &queueStateBoxes, key: key, initial: rawQueueStateByKey[key] ?? SessionQueueState()).value
    }

    /// Per-session live streaming telemetry, observing only `key`.
    public func telemetry(for key: CliSessionKey) -> CliSessionTelemetry? {
        keyedBox(in: &telemetryBoxes, key: key, initial: rawTelemetriesByKey[key]).value
    }

    /// Per-session launch echo, observing only `key`.
    public func echo(for key: CliSessionKey) -> CliLaunchEcho? {
        keyedBox(in: &echoBoxes, key: key, initial: rawEchoesByKey[key]).value
    }

    private func isDeletedKeyIsolated(_ key: CliSessionKey) -> Bool {
        keyedBox(in: &deletedKeyBoxes, key: key, initial: rawDeletedKeys.contains(key) || rawWorkbenchMetaByKey[key]?.deleted == true).value
    }

    private func isArchivedRaw(_ session: CliSession) -> Bool {
        if session.archived || session.hidden { return true }
        if rawDevicesById[session.deviceId]?.cliAgents?.features.contains("sessionManage") == true { return false }
        return rawWorkbenchMetaByKey[session.key]?.archived == true
    }

    private func sideParentKeyRaw(of session: CliSession) -> CliSessionKey? {
        if let meta = rawWorkbenchMetaByKey[session.key], meta.kind == .side {
            return meta.parent
        }
        return session.nativeSideParentKey
    }

    private func isSideSessionRaw(_ session: CliSession) -> Bool {
        (rawWorkbenchMetaByKey[session.key]?.kind == .side) || (session.nativeSideParentKey != nil)
    }

    private func syncDevicesDerived() {
        rawDevicesById = Dictionary(devices.map { ($0.id, $0) }, uniquingKeysWith: { _, latest in latest })
        rebuildWaitingCount()
    }

    private func syncSessionsDerived() {
        rawSessions = sessions
        #if os(macOS)
        let directory = sessions.map { session in
            var row = session
            row.context = nil
            row.telemetry = nil
            return row
        }
        if macDirectorySessions != directory { macDirectorySessions = directory }
        #endif
        rawSessionsByKey = Dictionary(sessions.map { ($0.key, $0) }, uniquingKeysWith: { _, latest in latest })
        for (key, box) in sessionBoxes {
            let next = rawSessionsByKey[key]
            if box.value != next { box.value = next }
        }
        rebuildDisplayAndSideDerived()
    }

    private func syncWorkbenchDerived() {
        rawWorkbenchMetaByKey = workbenchMeta
        for (key, box) in workbenchMetaBoxes {
            let next = rawWorkbenchMetaByKey[key]
            if box.value != next { box.value = next }
        }
        syncDeletedKeyBoxes()
        rebuildDisplayAndSideDerived()
    }

    private func syncDeletedDerived() {
        rawDeletedKeys = deletedKeys
        syncDeletedKeyBoxes()
        rebuildDisplayAndSideDerived()
    }

    private func syncDeletedKeyBoxes() {
        for (key, box) in deletedKeyBoxes {
            let next = rawDeletedKeys.contains(key) || rawWorkbenchMetaByKey[key]?.deleted == true
            if box.value != next { box.value = next }
        }
    }

    private func syncPendingRemovalsDerived() {
        rawPendingRemovalKeys = Set(pendingRemovals.keys)
        rebuildDisplayAndSideDerived()
    }

    private func syncLaunchesDerived() {
        rawLaunches = launches
        syncRequestsDerived()
    }

    private func syncRequestsDerived() {
        rawRequests = requests
        var counts = rawRequests.counts(now: rawNow)
        for launch in rawLaunches {
            if let target = launch.target, let count = counts[target], count > 0 {
                counts[launch.key] = count
            }
        }
        rawPendingCounts = counts
        if publishedPendingCounts != counts { publishedPendingCounts = counts }
        for (key, box) in pendingCountBoxes {
            let next = counts[key] ?? 0
            if box.value != next { box.value = next }
        }

        var nextWaitingSummaries: [CliSessionKey: CliSessionWaitingSummary] = [:]
        var nextWaitingLines: [CliSessionKey: String] = [:]
        for key in rawRequests.records.keys {
            if let summary = CliSessionOverview.pendingWaitingSummary(for: key, in: rawRequests, now: rawNow) {
                nextWaitingSummaries[key] = summary
                nextWaitingLines[key] = summary.line
            }
        }
        for launch in rawLaunches {
            if let target = launch.target, let summary = nextWaitingSummaries[target] {
                nextWaitingSummaries[launch.key] = summary
                nextWaitingLines[launch.key] = summary.line
            }
        }
        if publishedWaitingSummaries != nextWaitingSummaries {
            publishedWaitingSummaries = nextWaitingSummaries
        }
        rawWaitingLinesByKey = nextWaitingLines
        for (key, box) in waitingLineBoxes {
            let next = nextWaitingLines[key]
            if box.value != next { box.value = next }
        }

        rawCardsByKey = rawRequests.records
        for (key, box) in cardsBoxes {
            let next = rawCardsByKey[key] ?? []
            if box.value != next { box.value = next }
        }

        var nextShown: [CliSessionKey: [CliRequestRecord]] = [:]
        var nextStates: [CliSessionKey: [String: CliCardState]] = [:]
        for (key, records) in rawRequests.records {
            let shown = rawRequests.shown(key, now: rawNow)
            if !shown.isEmpty { nextShown[key] = shown }
            var states: [String: CliCardState] = [:]
            for record in records {
                states[record.view.id] = CliRequestStore.state(of: record, now: rawNow)
            }
            if !states.isEmpty { nextStates[key] = states }
        }
        rawShownCardsByKey = nextShown
        rawCardStatesByKey = nextStates
        for (key, box) in shownCardsBoxes {
            let next = nextShown[key] ?? []
            if box.value != next { box.value = next }
        }
        for (key, box) in cardStatesBoxes {
            let next = nextStates[key] ?? [:]
            if box.value != next { box.value = next }
        }
        rebuildDisplayAndSideDerived()
    }

    private func rebuildDisplayAndSideDerived() {
        let starting = Set(rawLaunches.compactMap(\.target))
        var nextDisplay: [CliSessionKey: CliSession] = [:]
        var nextSideCounts: [CliSessionKey: Int] = [:]
        for launch in rawLaunches {
            let row = CliLaunches.row(launch)
            let deleted = rawDeletedKeys.contains(row.key) || rawWorkbenchMetaByKey[row.key]?.deleted == true
            guard !deleted else { continue }
            nextDisplay[row.key] = row
            if let parent = sideParentKeyRaw(of: row) {
                nextSideCounts[parent, default: 0] += 1
            }
        }
        for session in rawSessions {
            guard !starting.contains(session.key), !rawPendingRemovalKeys.contains(session.key) else { continue }
            let deleted = rawDeletedKeys.contains(session.key) || rawWorkbenchMetaByKey[session.key]?.deleted == true
            guard !deleted else { continue }
            let asked = CliSessions.asked(session, pending: rawPendingCounts[session.key] ?? 0)
            nextDisplay[session.key] = asked
            if let parent = sideParentKeyRaw(of: asked) {
                nextSideCounts[parent, default: 0] += 1
            }
        }
        rawDisplaySessionsByKey = nextDisplay
        rawSideCountByParent = nextSideCounts
        for (key, box) in displaySessionBoxes {
            let next = nextDisplay[key]
            if box.value != next { box.value = next }
        }
        for (parent, box) in sideCountBoxes {
            let next = nextSideCounts[parent] ?? 0
            if box.value != next { box.value = next }
        }
        rebuildWaitingCount()
    }

    private func rebuildWaitingCount() {
        let visible = rawSessions.filter { session in
            guard !rawPendingRemovalKeys.contains(session.key) else { return false }
            let deleted = rawDeletedKeys.contains(session.key) || rawWorkbenchMetaByKey[session.key]?.deleted == true
            return !deleted && !isArchivedRaw(session) && !isSideSessionRaw(session)
        }
        let next = CliSessions.waitingCount(visible, asked: Set(rawPendingCounts.keys))
        if publishedWaitingCount != next { publishedWaitingCount = next }
    }

    private func syncAttentionBoxes() {
        rawAttention = attention
        let nextByKey = attention?.byKey ?? [:]
        rawAttentionByKey = nextByKey
        let nextHas = attention != nil
        if hasAttention != nextHas { hasAttention = nextHas }
        let nextNeeds = attention?.needsYou
        if attentionNeedsYou != nextNeeds { attentionNeedsYou = nextNeeds }
        let nextUnread = attention?.unread ?? 0
        if attentionUnread != nextUnread { attentionUnread = nextUnread }
        let nextCounted = Set(nextByKey.values.filter(\.counted).map(\.key))
        if attentionCountedKeys != nextCounted { attentionCountedKeys = nextCounted }
        let nextUnreadKeys = Set(nextByKey.values.filter { $0.phase.isUnreadResult }.map(\.key))
        if attentionUnreadKeys != nextUnreadKeys { attentionUnreadKeys = nextUnreadKeys }
        var nextPhases: [CliSessionKey: CliAttentionPhase] = [:]
        nextPhases.reserveCapacity(nextByKey.count)
        for (key, view) in nextByKey where view.phase != .idle {
            nextPhases[key] = view.phase
        }
        if attentionPhaseByKey != nextPhases { attentionPhaseByKey = nextPhases }
        for (key, box) in attentionBoxes {
            let next = nextByKey[key]
            if box.value != next { box.value = next }
        }
        syncOpenTaskCount()
    }

    private func syncOpenTaskCount() {
        rawTeams = teams
        let next = CliBoard.openBadgeCount(attention: rawAttention, teams: rawTeams)
        if publishedOpenTaskCount != next { publishedOpenTaskCount = next }
    }

    private func syncTeamBoxes() {
        rawLiveRunsByLead = teamIndex.runsByLead
        var nextPaneRuns: [CliSessionKey: [CliTeamRunView]] = [:]
        for (lead, runs) in teamIndex.runsByLead {
            nextPaneRuns[lead] = runs.map { $0.strippingLiveStats() }
        }
        rawPaneRunsByLead = nextPaneRuns
        var nextWorkers: [CliSessionKey: CliTeamWorkerBinding] = [:]
        for (sessionKey, binding) in teamIndex.workerBySession {
            nextWorkers[sessionKey] = binding.strippingLiveStats()
        }
        rawWorkerBindingByKey = nextWorkers
        for (lead, box) in liveTeamRunBoxes {
            let next = rawLiveRunsByLead[lead] ?? []
            if box.value != next { box.value = next }
        }
        for (lead, box) in paneTeamRunBoxes {
            let next = rawPaneRunsByLead[lead] ?? []
            if box.value != next { box.value = next }
        }
        for (key, box) in workerBindingBoxes {
            let next = rawWorkerBindingByKey[key]
            if box.value != next { box.value = next }
        }
    }

    private func syncTranscriptBoxes() {
        rawTranscriptsByKey = transcripts
        for (key, box) in transcriptBoxes {
            let next = defaultTranscript(for: key)
            if box.value != next { box.value = next }
        }
    }

    private func syncQueueBoxes() {
        var keys = Set(queues.keys)
        keys.formUnion(queueAnchors.keys)
        keys.formUnion(queueRevision.keys)
        keys.formUnion(compactRequests.keys)
        var nextStates: [CliSessionKey: SessionQueueState] = [:]
        for key in keys {
            nextStates[key] = SessionQueueState(
                queue: queues[key],
                anchors: queueAnchors[key] ?? [:],
                revision: queueRevision[key] ?? 0,
                compactInFlight: compactRequests[key] != nil
            )
        }
        rawQueueStateByKey = nextStates
        for (key, box) in queueStateBoxes {
            let next = nextStates[key] ?? SessionQueueState()
            if box.value != next { box.value = next }
        }
    }

    private func syncTelemetryBoxes() {
        rawTelemetriesByKey = telemetries
        for (key, box) in telemetryBoxes {
            let next = rawTelemetriesByKey[key]
            if box.value != next { box.value = next }
        }
    }

    private func syncEchoBoxes() {
        rawEchoesByKey = echoes
        for (key, box) in echoBoxes {
            let next = rawEchoesByKey[key]
            if box.value != next { box.value = next }
        }
    }

    private func clearBoxMapsAfterReset() {
        sessionBoxes.removeAll()
        displaySessionBoxes.removeAll()
        deletedKeyBoxes.removeAll()
        sideCountBoxes.removeAll()
        attentionBoxes.removeAll()
        workbenchMetaBoxes.removeAll()
        cardsBoxes.removeAll()
        shownCardsBoxes.removeAll()
        cardStatesBoxes.removeAll()
        pendingCountBoxes.removeAll()
        waitingLineBoxes.removeAll()
        paneTeamRunBoxes.removeAll()
        liveTeamRunBoxes.removeAll()
        workerBindingBoxes.removeAll()
        transcriptBoxes.removeAll()
        queueStateBoxes.removeAll()
        telemetryBoxes.removeAll()
        echoBoxes.removeAll()
    }

    // MARK: Derived

    /// Sessions as shown: one that holds a pending request reads as waiting. Sessions being started come first; a started
    /// one keeps its placeholder until its first message is out.
    public var displaySessions: [CliSession] { displaySessions(from: sessions) }

    #if os(macOS)
    public var macDirectoryDisplaySessions: [CliSession] { displaySessions(from: macDirectorySessions) }
    #endif

    private func displaySessions(from sessions: [CliSession]) -> [CliSession] {
        let counts = publishedPendingCounts
        let starting = Set(launches.compactMap(\.target))
        return launches.map(CliLaunches.row) + sessions.filter { !starting.contains($0.key) && pendingRemovals[$0.key] == nil }.map { CliSessions.asked($0, pending: counts[$0.key] ?? 0) }
    }

    /// True when the current account scope is authorized so `sessions` belongs to the active account.
    public var isScopeAuthorized: Bool { authorized }

    /// Session keys temporarily hidden while a workbench archive or delete request is in flight.
    public var pendingRemovalKeys: Set<CliSessionKey> { Set(pendingRemovals.keys) }

    /// Non-archived, non-deleted, non-side session keys currently visible for display (excludes in-flight removals and hides).
    public var visiblePinnableSessionKeys: Set<CliSessionKey> {
        Set(
            displaySessions
                .filter { !isDeleted($0) && !isArchived($0) && !isSideSession($0) && !CliLaunches.isLaunchKey($0.key) }
                .map(\.key)
        )
    }

    /// Authoritative session keys eligible to stay pinned in persistence (keeps sessions with in-flight removals or optimistic hides).
    public var authoritativePinnableSessionKeys: Set<CliSessionKey> {
        Set(
            sessions
                .filter { session in
                    guard !isDeleted(session), !isSideSession(session), !CliLaunches.isLaunchKey(session.key) else {
                        return false
                    }
                    if isArchived(session) && pendingHides[session.key] == nil {
                        return false
                    }
                    return true
                }
                .map(\.key)
        )
    }

    /// The launch the selection points at, while it is being started.
    public var selectedLaunch: CliLaunch? { launches.first { $0.key == selectedKey } }

    public var pendingCounts: [CliSessionKey: Int] {
        var counts = requests.counts(now: now)
        for launch in launches {
            if let target = launch.target, let count = counts[target], count > 0 {
                counts[launch.key] = count
            }
        }
        return counts
    }

    private func setWorkbench(_ rows: [CliWorkbenchSession]) {
        guard workbench != rows else { return }
        let prevMeta = workbenchMeta
        workbench = rows
        let byId = Dictionary(rows.map { ($0.id, $0) }, uniquingKeysWith: { _, latest in latest })
        var map: [CliSessionKey: CliWorkbenchMeta] = [:]
        for row in rows {
            guard let key = row.sessionKey, !key.isEmpty else { continue }
            if row.deleted, workbenchMeta[key]?.deleted != true, !deletedKeys.contains(key) {
                discardTranscript(key, permanentlyDeleted: true)
            }
            let parentKey = row.parentId.flatMap { byId[$0]?.sessionKey }
            map[key] = CliWorkbenchMeta(
                id: row.id, version: row.version, title: row.title, parent: parentKey, parentId: row.parentId,
                kind: row.kind, archived: row.archived, deleted: row.deleted,
                activeAccountId: row.activeAccountId, hasPendingHandoff: row.hasPendingHandoff == true
            )
        }
        // Migrate send/draft state by stable workbench ID before updating selection or processing removed keys.
        for (oldKey, prev) in prevMeta where map[oldKey] == nil {
            if let moved = byId[prev.id], !moved.deleted, let movedKey = moved.sessionKey, !movedKey.isEmpty, movedKey != oldKey {
                let currentLive = resolvedRekeyTarget(for: oldKey)
                if currentLive != movedKey {
                    notifySessionRekey(from: currentLive, to: movedKey)
                }
            }
        }
        workbenchMeta = map
        if let current = selectedKey, map[current] == nil {
            if let prevId = prevMeta[current]?.id, let movedKey = byId[prevId]?.sessionKey, !movedKey.isEmpty, movedKey != current {
                select(movedKey)
            } else {
                let resolved = resolvedRekeyTarget(for: current)
                if resolved != current, map[resolved] != nil {
                    select(resolved)
                }
            }
        }
        if hasServerList { scheduleDirectoryCacheSave() }
    }

    public func displayTitle(for session: CliSession) -> String {
        let rename = workbenchMeta(for: session.key)?.title
        let binding = workerBinding(for: session.key)
        if let workerTitle = binding?.worker.title, !workerTitle.isEmpty {
            if let custom = rename {
                let trimmed = CliTranscript.summarizeUserMessage(custom)
                    .replacingOccurrences(of: #"\s+"#, with: " ", options: .regularExpression)
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                // An automatically assigned workbench title can outlive its task.
                // Preserve a user rename that doesn't match a previous task title.
                if let binding, binding.isActiveRun,
                   teamPaneRuns(forLead: binding.run.leadKey).contains(where: { run in
                       !run.status.isLive && run.workers.contains { $0.sessionKey == session.key && $0.title == custom }
                   }) {
                    return workerTitle
                }
                if !trimmed.isEmpty { return trimmed }
            }
            return workerTitle
        }
        let activeTeamTitle = teamPaneRuns(forLead: session.key).first(where: { $0.status.isLive })?.title
        return CliSessionOverview.resolveMainRowTitle(session: session, rename: rename, teamTitle: activeTeamTitle)
    }
    public func isDeleted(_ session: CliSession) -> Bool {
        isDeletedKeyIsolated(session.key)
    }
    public func isSessionKeyDeleted(_ key: CliSessionKey) -> Bool {
        isDeletedKeyIsolated(key)
    }
    public var currentWorkspaceScope: String? { cacheScope() }
    private func isWorkspaceCurrent(generation: Int, scope: String?) -> Bool {
        authorized && workspaceGeneration == generation && cacheScope() == scope
    }
    public func activeClient(generation: Int, scope: String?) -> CoreClient? {
        guard isWorkspaceCurrent(generation: generation, scope: scope) else { return nil }
        return clientProvider()
    }
    public func resolvedRekeyTarget(for key: CliSessionKey) -> CliSessionKey {
        var current = key
        var visited = Set<CliSessionKey>()
        while let next = rekeyTargets[current], visited.insert(current).inserted {
            current = next
        }
        return current
    }
    /// Stable view identity shared across launch promotion and session rekeys so SwiftUI keeps the transcript mounted.
    public func logicalSessionIdentity(for key: CliSessionKey) -> CliSessionKey {
        logicalIdentities[key] ?? launchedFrom[key] ?? key
    }
    private func notifySessionRekey(from oldKey: CliSessionKey, to newKey: CliSessionKey) {
        guard oldKey != newKey else { return }
        if rekeyTargets[oldKey] != nil {
            // `oldKey` was already superseded by a newer rekey; ignore stale rekey notifications from `oldKey`.
            return
        }
        if resolvedRekeyTarget(for: newKey) == oldKey {
            // Genuine reverse rekey from current canonical `oldKey` back to previously aliased `newKey` (e.g. A->B then B->A).
            rekeyTargets.removeValue(forKey: newKey)
        }
        let resolvedNew = resolvedRekeyTarget(for: newKey)
        guard oldKey != resolvedNew else { return }
        let identity = logicalSessionIdentity(for: oldKey)
        logicalIdentities[oldKey] = identity
        logicalIdentities[resolvedNew] = identity
        // Carry existing items into the new key as an unloaded preview (epoch 0) so continuing or rekeying a session
        // never blanks out the transcript while the new key's authoritative snapshot is on the way.
        if let prior = transcripts[oldKey], !prior.items.isEmpty, transcripts[resolvedNew]?.items.isEmpty != false {
            var preview = Transcript()
            preview.items = prior.items
            preview.view = prior.view
            preview.translationEnabled = prior.translationEnabled
            preview.translationAuto = prior.translationAuto
            preview.translationVerdicts = prior.translationVerdicts
            closedTranscripts[resolvedNew] = nil
            closeTokens[resolvedNew] = nil
            transcripts[resolvedNew] = preview
        }
        for (k, v) in rekeyTargets where v == oldKey && k != resolvedNew {
            rekeyTargets[k] = resolvedNew
        }
        rekeyTargets[oldKey] = resolvedNew
        rekeyVersion &+= 1
        onSessionRekey?(oldKey, resolvedNew)
    }
    public func isArchived(_ session: CliSession) -> Bool {
        if session.archived || session.hidden { return true }
        if device(session.deviceId)?.cliAgents?.features.contains("sessionManage") == true { return false }
        return workbenchMeta(for: session.key)?.archived == true
    }
    public func isSideSession(_ session: CliSession) -> Bool {
        (workbenchMeta(for: session.key)?.kind == .side) || (session.nativeSideParentKey != nil)
    }
    public func isTeamWorker(_ session: CliSession) -> Bool {
        workbenchMeta(for: session.key)?.kind == .worker || workerBinding(for: session.key) != nil
    }
    public func parentKey(of session: CliSession) -> CliSessionKey? {
        if let current = workerBinding(for: session.key), current.isActiveRun { return current.run.leadKey }
        if let wbParent = workbenchMeta(for: session.key)?.parent, !wbParent.isEmpty { return wbParent }
        if let leadKey = workerBinding(for: session.key)?.run.leadKey, !leadKey.isEmpty { return leadKey }
        return session.nativeForkParentKey
    }
    /// Match Core's managed sessions. A parent can be absent from the current directory snapshot.
    public func communicationID(for key: CliSessionKey) -> String? {
        guard !CliLaunches.isLaunchKey(key), displaySession(for: key) != nil, let row = session(for: key),
              !isArchived(row), row.state != .stopped, row.engine != .zcode,
              !isTeamWorker(row), !isSideSession(row), parentKey(of: row) == nil,
              attention(for: key)?.dispatch == nil,
              !row.deviceId.isEmpty, !row.nativeId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              key == "\(row.deviceId):\(row.engine.rawValue):\(row.nativeId)" else { return nil }
        let managedBackground = row.liveIn == .background &&
            ((row.engine == .pi && row.sendVia == "rpc") || (row.engine == .agy && row.sendVia == "acp"))
        guard row.liveIn == .nexbot || managedBackground else { return nil }
        guard let meta = workbenchMeta(for: key) else { return key }
        guard meta.kind == .main, meta.parentId?.isEmpty != false,
              !meta.archived, !meta.deleted, !meta.hasPendingHandoff else { return nil }
        let id = meta.id.trimmingCharacters(in: .whitespacesAndNewlines)
        return id.isEmpty ? key : id
    }
    public func sideSessions(of parentKey: CliSessionKey) -> [CliSession] {
        displaySessions.filter { s in
            guard !isDeleted(s) else { return false }
            if let meta = workbenchMeta[s.key], meta.kind == .side {
                return meta.parent == parentKey
            }
            return s.nativeSideParentKey == parentKey
        }.sorted { $0.lastActivityAt > $1.lastActivityAt }
    }
    public var allGroups: [CliDeviceGroup] { CliSessions.group(devices: devices, sessions: displaySessions, showHidden: true, deviceNames: managedDeviceNames) }
    public var groups: [CliDeviceGroup] { CliSessions.group(devices: devices, sessions: displaySessions, showHidden: showHidden, deviceNames: managedDeviceNames) }
    public var hiddenCount: Int { CliSessions.hiddenCount(sessions) }
    public var waitingCount: Int {
        let visible = sessions.filter { !isDeleted($0) && !isArchived($0) && !isSideSession($0) }
        return CliSessions.waitingCount(visible, asked: Set(pendingCounts.keys))
    }
    /// Sidebar badge count for the 「任务」 entry, derived from existing `attention` and `teams` without fetching board.
    public var openTaskCount: Int {
        CliBoard.openBadgeCount(attention: attention, teams: teams)
    }
    public var selected: CliSession? { selectedKey.flatMap { key in displaySessions.first { $0.key == key && !isDeleted($0) } } }
    public func device(_ id: String) -> CliDevice? { devices.first { $0.id == id } }
    public func deviceDisplayName(for deviceId: String) -> String {
        if let dev = device(deviceId) { return CliDeviceCatalog.deviceDisplayName(dev) }
        if let name = managedDeviceNames[deviceId], !name.isEmpty { return name }
        return CliDeviceCatalog.unknownDeviceName
    }
    /// Syncs `/api/clients` computer names from `WorkspaceStore` without replacing CLI online/capability state.
    public func syncManagedDevices(_ incoming: [ManagedDevice]) {
        guard authorized, incoming.contains(where: { $0.deviceId?.isEmpty == false }) else { return }
        clientsRequest += 1
        managedDevices = incoming
        lastClientsRefreshAt = Self.currentMs()
        recomputeMergedDevices()
    }
    private func setRawCliDevices(_ incoming: [CliDevice]) {
        let previousNames = Dictionary(rawCliDevices.map { ($0.id, $0.name) }, uniquingKeysWith: { first, _ in first })
        rawCliDevices = incoming.map { device in
            let trimmed = device.name.trimmingCharacters(in: .whitespacesAndNewlines)
            if (trimmed.isEmpty || trimmed == device.id),
               let prev = previousNames[device.id]?.trimmingCharacters(in: .whitespacesAndNewlines),
               !prev.isEmpty, prev != device.id {
                var copy = device
                copy.name = prev
                return copy
            }
            return device
        }
        recomputeMergedDevices()
    }
    private func recomputeMergedDevices() {
        let merged = CliDeviceCatalog.mergeDevices(cli: rawCliDevices, managed: managedDevices, purpose: .sessions)
        if devices != merged { devices = merged }
        let names = CliDeviceCatalog.managedComputerNames(from: managedDevices)
        if managedDeviceNames != names { managedDeviceNames = names }
    }
    private func refreshManagedDevices(force: Bool = false) async {
        guard authorized else { return }
        let nowMs = Self.currentMs()
        if !force, lastClientsRefreshAt > 0, nowMs - lastClientsRefreshAt < 30_000 { return }
        let capturedWorkspace = workspaceGeneration
        clientsRequest += 1
        let req = clientsRequest
        lastClientsRefreshAt = nowMs
        guard let list = try? await clientProvider().clientSessions(),
              let fresh = list.devices,
              authorized,
              workspaceGeneration == capturedWorkspace,
              clientsRequest == req else { return }
        managedDevices = fresh
        recomputeMergedDevices()
    }
    private func maybeRefreshManagedDevices(for incomingDevices: [CliDevice]) {
        guard authorized else { return }
        if managedDevices == nil || incomingDevices.contains(where: { managedDeviceNames[$0.id] == nil }) {
            Task { [weak self] in await self?.refreshManagedDevices(force: false) }
        }
    }
    /// The cards of a session: open ones and the ones closed lately, oldest first.
    public func cards(_ key: CliSessionKey) -> [CliRequestRecord] {
        keyedBox(in: &cardsBoxes, key: key, initial: rawCardsByKey[key] ?? []).value
    }
    /// What sits above the box: open cards, and handled ones for a moment.
    public func shownCards(_ key: CliSessionKey) -> [CliRequestRecord] {
        keyedBox(in: &shownCardsBoxes, key: key, initial: rawShownCardsByKey[key] ?? []).value
    }
    public func dismissRequests(_ key: CliSessionKey, ids: [String]) {
        guard !ids.isEmpty else { return }
        let before = requests
        requests.dismiss(key, ids: ids)
        if requests != before { scheduleExpiry() }
    }
    public func cardState(_ record: CliRequestRecord) -> CliCardState {
        let states = keyedBox(in: &cardStatesBoxes, key: record.view.key, initial: rawCardStatesByKey[record.view.key] ?? [:]).value
        return states[record.view.id] ?? CliRequestStore.state(of: record, now: rawNow)
    }
    public func transcript(_ key: CliSessionKey) -> Transcript {
        keyedBox(in: &transcriptBoxes, key: key, initial: defaultTranscript(for: key)).value
    }
    public var connected: Bool { link == .open }
    public var tracksWaitingSnapshot = false
    private var waitingConnection = WaitingConnection()
    @ObservationIgnored private var waitingRetry: Task<Void, Never>?
    @ObservationIgnored private var waitingBackground = false

    private func resetWaitingConnection() {
        waitingRetry?.cancel()
        waitingRetry = nil
        waitingConnection.reset()
    }

    public func setWaitingBackground(_ background: Bool) {
        guard tracksWaitingSnapshot, waitingBackground != background else { return }
        waitingBackground = background
        if background {
            waitingRetry?.cancel()
            waitingRetry = nil
        } else if connected && !waitingReady {
            retryWaitingSnapshot()
        }
    }

    public func retryWaitingSnapshot() {
        guard tracksWaitingSnapshot, !waitingBackground, !waitingReady else { return }
        guard connected else { reconnect(); return }
        scheduleWaitingRetry(after: 0)
    }

    private func scheduleWaitingRetry(after seconds: Int) {
        guard !waitingBackground, connected, !waitingReady else { return }
        waitingRetry?.cancel()
        let epoch = waitingConnection.epoch
        waitingRetry = Task { [weak self] in
            do { try await Task.sleep(for: .seconds(seconds)) } catch { return }
            guard let self, !Task.isCancelled, self.authorized, self.connected, !self.waitingBackground,
                  self.waitingConnection.epoch == epoch, !self.waitingReady else { return }
            await self.refreshSnapshot()
        }
    }

    public var waitingReady: Bool { connected && (tracksWaitingSnapshot ? waitingConnection.ready : loaded) }
    public func isSessionOpen(_ key: CliSessionKey) -> Bool { openGeneration[key] != nil }

    // MARK: Lifecycle

    private var authorized: Bool { !awaitingCacheAuthorization && authorizedScope == cacheScope() }

    /// Starts the live link and loads the first snapshot. Safe to call again.
    public func start() {
        let returning = idleTask != nil
        idleTask?.cancel(); idleTask = nil
        guard !started else {
            if returning, link == .reconnecting { reconnect() }
            return
        }
        started = true
        guard authorized else { return }
        if let scope = authorizedScope, !hasServerList, sessions.isEmpty {
            Task { [weak self] in await self?.restoreCachedDirectory(scope: scope) }
        }
        let stream = streamFactory?(self) ?? CliAgentStream(requestProvider: { [weak self] in await self?.streamRequest() })
        self.stream = stream
        attention = nil
        clearBoard()
        streamRevision += 1
        opened = false
        eventTask = Task { [weak self] in
            await stream.subscribeList()
            guard !Task.isCancelled else { return }
            await stream.start()
            for await event in stream.events {
                guard !Task.isCancelled, let self, self.stream === stream, self.authorized else { return }
                self.handle(event)
            }
        }
        for key in subscribed.keys { beginSubscription(key) }
        Task { [weak self] in
            guard let self, self.stream === stream else { return }
            await self.refresh()
        }
    }

    /// A quick trip to NexBot can reuse the list socket. A backgrounded phone releases it immediately.
    public func suspend(background: Bool = false) {
        guard started, !notificationsOn else { return }
        if background { disconnect(); return }
        guard idleTask == nil else { return }
        idleTask = Task { [weak self] in
            do { try await Task.sleep(for: .seconds(120)) } catch { return }
            guard !Task.isCancelled, let self, !self.notificationsOn else { return }
            self.disconnect()
        }
    }

    private func flushDirtyDirectorySaveBestEffort() {
        directorySaveTask?.cancel()
        directorySaveTask = nil
        guard directorySaveDirty, let scope = directorySaveScope, authorized, authorizedScope == scope else {
            directorySaveDirty = false
            return
        }
        directorySaveDirty = false
        let record = StoredDirectory(devices: devices, sessions: sessions, workbench: workbench, teams: teams, savedAt: Self.currentMs())
        Task { [contentCache] in
            await contentCache.enqueue(record, scope: scope, key: Self.directoryCacheKey)
        }
    }

    private func disconnect() {
        started = false
        idleTask?.cancel(); idleTask = nil
        flushDirtyDirectorySaveBestEffort()
        prefetchFailures.removeAll()
        cancelPrefetch()
        cancelReconnectCatchUps()
        eventTask?.cancel(); eventTask = nil
        expiryTask?.cancel(); expiryTask = nil
        snapshotRequest += 1
        teamGeneration += 1
        reconnectLinkGeneration &+= 1
        openGeneration.removeAll()
        pendingSnapshots.removeAll()
        notificationTranscript = nil
        readingFirstPage.removeAll()
        listBatch = nil
        fragments.removeAll()
        cachedTails.removeAll()
        for task in detailTasks.values { task.cancel() }
        detailTasks.removeAll(); visibleDetails.removeAll(); recentDetails.removeAll()
        for key in subscribed.keys where transcripts[key]?.loadingOlder == true { transcripts[key]?.loadingOlder = false }
        terminal?.handle(.status(.idle))
        terminal = nil
        if let stream { Task { await stream.stop() } }
        stream = nil
        attention = nil
        resetWaitingConnection()
        pauseBoardSync()
        link = .idle
    }

    public func stop() {
        subscribed.removeAll()
        clearWorkspace()
    }

    private func clearWorkspace() {
        workspaceGeneration &+= 1
        rekeyTargets.removeAll()
        logicalIdentities.removeAll()
        rekeyVersion = 0
        sentPreviews.removeAllObjects()
        disconnect()
        closedTranscripts.removeAll()
        closeTokens.removeAll()
        streamSubTasks.removeAll()
        transcripts.removeAll()
        olderPageCursors.removeAll()
        prefetchedActivity.removeAll()
        prefetchFailures.removeAll()
        directorySaveDirty = false
        directorySaveScope = nil
        hasServerList = false
        translationVersion = 0
        rawCliDevices = []; managedDevices = nil; managedDeviceNames = [:]; clientsRequest += 1; lastClientsRefreshAt = 0
        devices = []; sessions = []; loaded = false; loadError = nil
        requests = CliRequestStore(); queues.removeAll(); compactRequests.removeAll(); queueAnchors.removeAll(); queueRevision.removeAll(); pendingQueuePriorEchoIDs.removeAll(); telemetries.removeAll(); suggestions.removeAll()
        previousRequestIds = nil; previousStates = nil
        notifiedAttentionEvents.removeAll(); notifiedAttentionOrder.removeAll(); workingStartedAt.removeAll()
        deletedKeys.removeAll(); pendingRemovals.removeAll(); pendingHides.removeAll(); removalError = nil
        setWorkbench([]); setTeams([])
        attention = nil
        clearBoard()
        seenGeneration &+= 1
        seenTracker.reset()
        visibleSessionKeys = []
        for task in launchTasks.values { task.cancel() }
        launchTasks.removeAll(); launches.removeAll(); launchedFrom.removeAll(); echoes.removeAll()
        for entry in catalogInflight.values { entry.task.cancel() }
        catalogInflight.removeAll(); catalogs.removeAll()
        deviceCatalogInvalidations.removeAll(); engineCatalogInvalidations.removeAll()
        supervision = nil
        automationPaused = false; automationPauseBusy = false; pauseGeneration = 0; requestsGeneration = 0
        // Existing boxes were notified via property didSets above; drop old account keys cleanly.
        clearBoxMapsAfterReset()
        onWorkspaceCleared?()
    }

    /// The token changed or the app came back: connect again now.
    /// Pass `force: true` when credentials rotated so an already-open WebSocket is immediately replaced
    /// with the fresh token while preserving all list and session subscriptions.
    public func reconnect(force: Bool = false) {
        guard let stream else { start(); return }
        if force {
            resetWaitingConnection()
            attention = nil
            pauseBoardSync()
        }
        Task {
            let status = await stream.currentStatus()
            guard authorized, self.stream === stream else { return }
            if case .closed = status { await stream.reconnectNow(force: true) }
            else {
                await stream.reconnectNow(force: force)
                // an "open" socket may have died while the app was away: make sure before the user waits on it
                if !force { await stream.checkAlive() }
            }
        }
    }

    private func streamRequest() -> URLRequest? { clientProvider().cliStreamRequest() }

    /// Loads the snapshot over HTTP. Native list is ignored if a newer WS list arrived while in flight,
    /// while the workbench tree uses its own independent generation so WS `list` never drops workbench metadata.
    public func refresh() async {
        waitingRetry?.cancel()
        waitingRetry = nil
        await refreshSnapshot()
    }

    private func refreshSnapshot() async {
        guard authorized else { return }
        snapshotRequest += 1
        let waitingEpoch = tracksWaitingSnapshot && connected && !waitingConnection.ready ? waitingConnection.beginSnapshot() : nil
        let request = snapshotRequest, mine = generation, wbMine = workbenchGeneration, teamMine = teamGeneration, pauseMine = pauseGeneration, reqMine = requestsGeneration
        Task { [weak self] in await self?.refreshManagedDevices(force: true) }
        do {
            let snapshot = try await clientProvider().cliSnapshot()
            guard authorized, request == snapshotRequest else { return }
            if let waitingEpoch, !connected || waitingEpoch != waitingConnection.epoch { return }
            if pauseMine == pauseGeneration, let paused = snapshot.paused {
                automationPaused = paused
            }
            let deleted = Set(snapshot.deletedKeys)
            for key in deleted.subtracting(deletedKeys) { discardTranscript(key, permanentlyDeleted: true) }
            deletedKeys = deleted
            if wbMine == workbenchGeneration { setWorkbench(snapshot.workbench) }
            if teamMine == teamGeneration {
                if let runs = snapshot.teams { setTeams(runs) }
                else {
                    Task { [weak self] in
                        guard let self, self.snapshotRequest == request, self.teamGeneration == teamMine else { return }
                        await self.refreshTeams()
                    }
                }
            }
            if let waitingEpoch {
                var reconciled = requests
                waitingConnection.apply(snapshot.requests, epoch: waitingEpoch, to: &reconciled)
                if requests != reconciled { requests = reconciled }
                scheduleExpiry()
                // A delta can supersede the HTTP list without supplying a full
                // directory. A fragment, in contrast, has a final WS frame.
                if mine != generation && listBatch == nil && !waitingReady {
                    let delay = waitingConnection.failedAttempt()
                    scheduleWaitingRetry(after: delay)
                }
            }
            guard mine == generation, !tracksWaitingSnapshot || listBatch == nil else { return }
            touch()
            setRawCliDevices(snapshot.devices)
            if sessions != snapshot.sessions { sessions = snapshot.sessions }
            if waitingEpoch != nil { waitingConnection.finishDirectory() }
            else if reqMine == requestsGeneration { requests.reconcilePending(snapshot.requests) }
            loaded = true; loadError = nil
            directoryDidUpdate(fromServer: true)
            settleLaunches()
            evaluateNotifications()
            scheduleExpiry()
        } catch {
            guard authorized, request == snapshotRequest else { return }
            if let waitingEpoch, connected, waitingEpoch == waitingConnection.epoch, !waitingReady {
                let delay = waitingConnection.failedAttempt()
                scheduleWaitingRetry(after: delay)
            }
            guard mine == generation, !loaded else { return }
            loadError = CliErrorText.text(for: error, fallback: "读取失败")
        }
    }

    public func refreshTeams() async {
        let mine = teamGeneration
        if authorized, let runs = try? await clientProvider().cliTeams(), authorized, mine == teamGeneration {
            setTeams(runs)
        }
    }

    private func setTeams(_ runs: [CliTeamRunView]) {
        teamGeneration += 1
        guard teams != runs else { return }
        teams = runs
        teamIndex = CliTeamIndex.build(runs)
        if hasServerList { scheduleDirectoryCacheSave() }
    }

    private func mergeTeamRun(_ updated: CliTeamRunView) {
        var next = teams
        if let idx = next.firstIndex(where: { $0.id == updated.id }) {
            let prior = next[idx]
            guard prior.status.isLive || !updated.status.isLive,
                  updated.updatedAt == 0 || updated.updatedAt >= prior.updatedAt else { return }
            next[idx] = updated
        } else {
            next.insert(updated, at: 0)
        }
        setTeams(next)
    }

    public func pauseTeam(_ runId: String) async throws {
        if let updated = try await clientProvider().cliPauseTeam(runId: runId) { mergeTeamRun(updated) }
        else { await refreshTeams() }
    }

    public func resumeTeam(_ runId: String) async throws {
        if let updated = try await clientProvider().cliResumeTeam(runId: runId) { mergeTeamRun(updated) }
        else { await refreshTeams() }
    }

    public func cancelTeam(_ runId: String) async throws {
        if let updated = try await clientProvider().cliCancelTeam(runId: runId) { mergeTeamRun(updated) }
        else { await refreshTeams() }
    }

    public func stopTeamWorker(runId: String, workerName: String) async throws {
        if let updated = try await clientProvider().cliStopTeamWorker(runId: runId, workerName: workerName) { mergeTeamRun(updated) }
        else { await refreshTeams() }
    }

    public func retryTeamWorker(runId: String, workerName: String) async throws {
        if let updated = try await clientProvider().cliRetryTeamWorker(runId: runId, workerName: workerName) { mergeTeamRun(updated) }
        else { await refreshTeams() }
    }

    public func refreshWorkbench() async { await refresh() }

    // MARK: Task Board

    public func refreshBoard() async {
        guard authorized else { return }
        boardRequest += 1
        let req = boardRequest
        let gen = boardGeneration
        if board == nil { boardError = nil }
        do {
            let next = try await clientProvider().board()
            guard authorized, gen == boardGeneration, req == boardRequest else { return }
            if board != next { board = next }
            if boardError != nil { boardError = nil }
        } catch {
            guard !Task.isCancelled, authorized, gen == boardGeneration, req == boardRequest else { return }
            let coreErr = CoreError.wrap(error)
            if coreErr.status == 404 {
                boardError = "Core 版本过旧"
            } else {
                boardError = CliErrorText.text(for: error, fallback: "读取失败")
            }
        }
    }

    private func updateBoardSync() {
        if boardVisible {
            startBoardSync()
        } else {
            stopBoardSync()
        }
    }

    private func startBoardSync() {
        guard boardVisible, authorized else { return }
        boardDebounceTask?.cancel(); boardDebounceTask = nil
        boardPollTask?.cancel()
        let gen = boardGeneration
        let interval = boardPollInterval
        let sleep = boardSleep
        boardPollTask = Task { [weak self] in
            if let self, self.boardVisible, self.boardGeneration == gen {
                await self.refreshBoard()
            } else {
                return
            }
            while !Task.isCancelled {
                do { try await sleep(interval) } catch { return }
                guard !Task.isCancelled, let self, self.boardVisible, self.boardGeneration == gen else { return }
                await self.refreshBoard()
            }
        }
    }

    private func stopBoardSync() {
        boardDebounceTask?.cancel(); boardDebounceTask = nil
        boardPollTask?.cancel(); boardPollTask = nil
    }

    private func scheduleBoardRefresh() {
        guard boardVisible, authorized else { return }
        boardDebounceTask?.cancel()
        let gen = boardGeneration
        let delay = boardDebounceDuration
        let sleep = boardSleep
        boardDebounceTask = Task { [weak self] in
            do { try await sleep(delay) } catch { return }
            guard !Task.isCancelled, let self, self.boardVisible, self.boardGeneration == gen else { return }
            self.boardDebounceTask = nil
            await self.refreshBoard()
        }
    }

    private func pauseBoardSync() {
        boardGeneration &+= 1
        stopBoardSync()
    }

    private func clearBoard() {
        boardGeneration &+= 1
        stopBoardSync()
        board = nil
        boardError = nil
    }

    // MARK: Attention

    /// Sends `POST /api/cli-agents/seen { key, source? }` once per `(key, since)` for pending results, replies and errors.
    /// Rolls back on failure so the next focus / foreground transition retries silently.
    @discardableResult
    public func markSeenIfNeeded(_ view: CliAttentionView, source: CliSeenSource? = nil) -> Task<Void, Never>? {
        guard authorized, !CliLaunches.isLaunchKey(view.key),
              let token = seenTracker.begin(view, source: source ?? .explicit) else { return nil }
        let gen = seenGeneration
        let client = clientProvider()
        onSessionSeen?(token.key)
        return Task { [weak self] in
            do {
                try await client.markSeen(key: token.key, source: source)
            } catch {
                guard let self, self.seenGeneration == gen else { return }
                self.seenTracker.rollback(token)
            }
        }
    }

    /// Marks every unread session result seen (`POST /api/cli-agents/seen { all: true }`).
    public func markAllSeen() async {
        guard authorized else { return }
        try? await clientProvider().markAllSeen()
    }

    // MARK: Dispatches

    /// Cancels an open Bot dispatch (`POST /api/bots/dispatches/cancel`) and refreshes the board if visible.
    public func cancelDispatch(id: String? = nil, key: CliSessionKey? = nil) async throws {
        try await clientProvider().cancelBotDispatch(id: id, key: key)
        if boardVisible { await refreshBoard() }
    }

    /// Answers a pending request directly from the task board ("等你处理") and refreshes the board if visible.
    public func answerBoardRequest(
        sessionKey: CliSessionKey,
        requestId: String,
        decision: CliDecision,
        answers: [String: String]? = nil,
        reviewed: CliRequest? = nil
    ) async throws {
        try await submitAnswer(key: sessionKey, id: requestId, decision: decision, answers: answers, always: false, reviewed: reviewed)
        if var current = board {
            current.waiting.removeAll { $0.requestId == requestId }
            board = current
        }
        if boardVisible { await refreshBoard() }
    }

    // MARK: Selection and subscriptions

    public func select(_ key: CliSessionKey?) {
        if key != notificationTranscript { notificationTranscript = nil }
        guard selectedKey != key else { return }
        selectedKey = key
        // a session still starting has no key that outlives the app
        if CliLaunches.isLaunchKey(key) { return }
        if let key { defaults.set(key, forKey: Self.selectedKeyDefault) } else { defaults.removeObject(forKey: Self.selectedKeyDefault) }
    }

    public func invalidateCachedTranscripts(waitForScope: Bool) {
        let resume = started && idleTask == nil
        clearWorkspace()
        awaitingCacheAuthorization = waitForScope
        authorizedScope = waitForScope ? nil : cacheScope()
        if let scope = authorizedScope {
            Task { [weak self] in await self?.restoreCachedDirectory(scope: scope) }
        }
        if resume { start() }
    }

    public func openSession(_ key: CliSessionKey) {
        guard !CliLaunches.isLaunchKey(key), !deletedKeys.contains(key), workbenchMeta[key]?.deleted != true else { return }
        closeTokens.removeValue(forKey: key)
        if let closed = closedTranscripts.removeValue(forKey: key), Date().timeIntervalSince(closed) >= 300 { transcripts[key] = nil }
        subscribed[key, default: 0] += 1
        if subscribed[key] == 1 { beginSubscription(key) }
    }

    @discardableResult
    private func enqueueStreamSessionOp(for key: CliSessionKey, _ op: @escaping @Sendable () async -> Void) -> Task<Void, Never> {
        let previous = streamSubTasks[key]?.task
        nextStreamSubID &+= 1
        let id = nextStreamSubID
        let task = Task { @MainActor [weak self] in
            await previous?.value
            await op()
            if let self, self.streamSubTasks[key]?.id == id {
                self.streamSubTasks[key] = nil
            }
        }
        streamSubTasks[key] = (id, task)
        return task
    }

    private func beginSubscription(_ key: CliSessionKey) {
        guard let openingStream = stream, authorized else { return }
        let interruptedPrefetch = (prefetchKey == key)
        if interruptedPrefetch { cancelActivePrefetchTaskOnly() }
        let scope = authorizedScope, generation = UUID()
        openGeneration[key] = generation
        pendingSnapshots.insert(key)
        if notificationTranscript == key {
            refreshForNotification(key)
        }
        if interruptedPrefetch { scheduleHotPrefetch() }
        Task {
            let cached = if let scope {
                await contentCache.load(StoredTail.self, scope: scope, key: "cli-tail:" + key)
            } else { nil as StoredTail? }
            guard openGeneration[key] == generation, authorized, stream === openingStream else { return }
            cachedTails[key] = cached
            if let cursors = cached?.olderCursors, !cursors.isEmpty {
                olderPageCursors[key, default: []].formUnion(cursors)
            }
            if let cached, !cached.items.isEmpty, transcripts[key] == nil, let prepareReplies {
                await prepareReplies(cached.items.reversed().lazy.filter { $0.kind == .assistant }.prefix(12).map(\.text))
                guard openGeneration[key] == generation, authorized, stream === openingStream else { return }
            }
            if let cached, !cached.items.isEmpty, transcripts[key] == nil {
                var preview = Transcript()
                preview.items = cached.items
                preview.view = cached.view
                preview.translationEnabled = cached.translationEnabled ?? false
                preview.translationAuto = cached.translationAuto ?? false
                transcripts[key] = preview
            }
            let knownMarks = scope == nil ? nil : (cached?.marks.filter { !$0.isEmpty } ?? [])
            await enqueueStreamSessionOp(for: key) {
                await openingStream.subscribeSession(key, known: knownMarks)
            }.value
            guard openGeneration[key] == generation, authorized, stream === openingStream else { return }
            // the session's own updates come over this socket: do not wait out a silently dead one
            await openingStream.checkAlive()
            guard openGeneration[key] == generation, authorized else { return }
            if !connected { Task { await loadRequests(key, generation: generation) } }
            // A warm transcript is readable, but not proof that this subscription received its first page.
            let currentTranscript = transcript(key)
            if cached != nil || currentTranscript.loaded || !currentTranscript.items.isEmpty { try? await Task.sleep(for: .milliseconds(1200)) }
            if openGeneration[key] == generation, pendingSnapshots.contains(key) { await loadTranscript(key) }
        }
    }

    private func discardTranscript(_ key: CliSessionKey, permanentlyDeleted: Bool) {
        cancelReconnectCatchUp(for: key)
        if subscribed.removeValue(forKey: key) != nil, let stream {
            enqueueStreamSessionOp(for: key) { await stream.unsubscribeSession(key) }
        }
        openGeneration[key] = nil
        pendingSnapshots.remove(key)
        readingFirstPage.remove(key)
        closedTranscripts[key] = nil
        closeTokens[key] = nil
        cachedTails[key] = nil
        olderPageCursors[key] = nil
        transcripts[key] = nil
        fragments[key] = nil
        queues[key] = nil
        queueAnchors[key] = nil
        pendingQueuePriorEchoIDs[key] = nil
        telemetries[key] = nil
        suggestions[key] = nil
        clearDetails(key)
        if let scope = authorizedScope {
            Task { await contentCache.removeAgentSession(scope: scope, sessionKey: key) }
        }
        if permanentlyDeleted {
            onSessionDeleted?(key)
        }
    }

    public func closeSession(_ key: CliSessionKey) {
        guard !CliLaunches.isLaunchKey(key) else { return }
        guard let count = subscribed[key] else { return }
        if count <= 1 {
            cancelReconnectCatchUp(for: key)
            subscribed[key] = nil
            if openGeneration[key] != nil { openGeneration[key] = nil }
            pendingSnapshots.remove(key)
            readingFirstPage.remove(key)
            clearDetails(key)
            let prior = cachedTails.removeValue(forKey: key)
            if var cached = transcripts[key], cached.loaded {
                let suffix = CliTranscript.cachedSuffix(cached.items)
                let trimmed = suffix.count < cached.items.count
                let needsUpdate = cached.loadingOlder || cached.automaticPages != 0 || cached.olderError != nil || trimmed
                if needsUpdate {
                    cached.loadingOlder = false
                    cached.automaticPages = 0
                    cached.olderError = nil
                    if trimmed {
                        cached.items = suffix
                        let kept = Set(cached.items.map(\.id))
                        cached.translationVerdicts = cached.translationVerdicts.filter { kept.contains($0.key) }
                        cached.more = true
                    }
                    transcripts[key] = cached
                }
                nextCloseToken &+= 1
                let closeToken = nextCloseToken
                closedTranscripts[key] = Date()
                closeTokens[key] = closeToken
                if closedTranscripts.count > 8, let oldest = closedTranscripts.min(by: { $0.value < $1.value })?.key {
                    closedTranscripts.removeValue(forKey: oldest)
                    closeTokens.removeValue(forKey: oldest)
                    transcripts.removeValue(forKey: oldest)
                }
                if authorized, let scope = authorizedScope {
                    let items = cached.items
                    let epoch = cached.epoch
                    let translationEnabled = cached.translationEnabled
                    let translationAuto = cached.translationAuto
                    let view = cached.view
                    let syncedActivityAt = sessionActivity(for: key) ?? prior?.syncedActivityAt
                    let olderCursors = storedOlderCursors(for: key)
                    // Keep the last live deltas while preserving server marks for unchanged items.
                    // Compute equality, mark preservation, and legacy filtering off the main actor;
                    // the close token prevents a stale close from overwriting a newer open/close.
                    Task(priority: .utility) { @MainActor [weak self] in
                        let persistable = await Task.detached(priority: .utility) { () -> StoredTail? in
                            let hasCurrentTail = prior.map {
                                $0.view == view && $0.epoch == epoch && !$0.items.isEmpty
                                    && ($0.items == items
                                        || (items.count > $0.items.count
                                            && items.last == $0.items.last
                                            && items.suffix($0.items.count).elementsEqual($0.items)))
                            } ?? false
                            guard !hasCurrentTail else { return nil }
                            let tail = StoredTail(
                                marks: CliAgentsModel.preservedMarks(for: items, prior: prior),
                                items: items,
                                epoch: epoch,
                                translationEnabled: translationEnabled,
                                translationAuto: translationAuto,
                                view: view,
                                syncedActivityAt: syncedActivityAt,
                                olderCursors: olderCursors
                            )
                            return tail.persistable
                        }.value
                        guard let persistable, let self, self.authorized, scope == self.authorizedScope,
                              self.closedTranscripts[key] != nil, self.closeTokens[key] == closeToken else { return }
                        await self.contentCache.enqueue(persistable, scope: scope, key: "cli-tail:" + key)
                    }
                }
            } else if transcripts[key] != nil {
                transcripts[key] = nil
            }
            if queues[key] != nil { queues[key] = nil }
            if queueAnchors[key] != nil { queueAnchors[key] = nil }
            pendingQueuePriorEchoIDs[key] = nil
            fragments[key] = nil
            if telemetries[key] != nil { telemetries[key] = nil }
            if suggestions[key] != nil { suggestions[key] = nil }
            if let stream {
                enqueueStreamSessionOp(for: key) { await stream.unsubscribeSession(key) }
            }
        } else { subscribed[key] = count - 1 }
    }

    private func loadTranscript(_ key: CliSessionKey) async {
        guard authorized, let generation = openGeneration[key], readingFirstPage.insert(key).inserted else { return }
        let linkGen = reconnectLinkGeneration
        defer { if openGeneration[key] == generation, reconnectLinkGeneration == linkGen { readingFirstPage.remove(key) } }
        let settingsVersion = translationVersion
        do {
            let page = try await clientProvider().cliItems(key: key)
            guard authorized, openGeneration[key] == generation, reconnectLinkGeneration == linkGen else { return }
            var t = transcript(key)
            guard page.view == nil || page.view == "conversation", (page.epoch ?? t.epoch) >= t.epoch else { return }
            // A reset that arrived while the HTTP read was in flight is newer, even at the same epoch.
            let first = pendingSnapshots.remove(key) != nil
            if first {
                t.reset(items: page.items, more: page.more, epoch: page.epoch, view: page.view)
                t.nextBefore = page.nextBefore
            }
            if settingsVersion == translationVersion {
                t.translationEnabled = page.translationEnabled
                t.translationAuto = page.translationAuto
            }
            if !page.translationVerdicts.isEmpty {
                t.translationVerdicts.merge(page.translationVerdicts) { _, newest in newest }
            }
            t.error = nil
            publishTranscript(t, key: key, savePage: first)
            if t.view == nil { await fillEarlierTurns(key) }
        } catch {
            guard authorized, openGeneration[key] == generation, reconnectLinkGeneration == linkGen else { return }
            var t = transcript(key)
            if !t.loaded { t.error = CliErrorText.text(for: error, fallback: "读取失败") }
            transcripts[key] = t
        }
    }

    private func loadRequests(_ key: CliSessionKey, generation: UUID) async {
        let linkGen = reconnectLinkGeneration
        guard authorized, openGeneration[key] == generation, !connected, link != .closed(code: CliAgentStream.unauthorizedCode),
              let list = try? await clientProvider().cliRequests(key: key),
              authorized, openGeneration[key] == generation, reconnectLinkGeneration == linkGen, !connected,
              link != .closed(code: CliAgentStream.unauthorizedCode) else { return }
        touch()
        requests.mergePending(list)
        evaluateNotifications()
        scheduleExpiry()
    }

    /// The notification may arrive before the pane has subscribed, or on top of a warm pane.
    public func refreshForNotification(_ key: CliSessionKey) {
        guard !CliLaunches.isLaunchKey(key), !deletedKeys.contains(key), workbenchMeta[key]?.deleted != true,
              link != .closed(code: CliAgentStream.unauthorizedCode) else { return }
        guard authorized, openGeneration[key] != nil else {
            notificationTranscript = key
            return
        }
        notificationTranscript = nil
        reloadTranscript(key)
    }

    public func reloadTranscript(_ key: CliSessionKey) {
        guard let generation = openGeneration[key], authorized else { return }
        pendingSnapshots.insert(key)
        transcripts[key]?.error = nil
        Task { if openGeneration[key] == generation { await loadTranscript(key) } }
    }

    public func loadOlder(_ key: CliSessionKey) async {
        await fillEarlierTurns(key, manual: true)
    }

    /// HTTP, cached snapshots and ordinary resets share one budget. A manual
    /// read can start the same loop, but remains available after the limit.
    private func fillEarlierTurns(_ key: CliSessionKey, manual: Bool = false) async {
        guard let generation = openGeneration[key] else { return }
        let linkGen = reconnectLinkGeneration
        var requested = manual
        while authorized, openGeneration[key] == generation, reconnectLinkGeneration == linkGen, !Task.isCancelled {
            var t = transcript(key)
            guard t.loaded, t.more, !t.loadingOlder, let before = t.oldestCursor else { return }
            if !requested {
                guard t.view == nil, t.error == nil, t.olderError == nil,
                      CliTranscript.shouldLoadEarlierTurns(t.items, pages: t.automaticPages) else { return }
                t.automaticPages += 1
            }
            requested = false
            await loadOlderPage(key, transcript: t, before: before, generation: generation)
            if t.view == "conversation" { return }
        }
    }

    private func loadOlderPage(_ key: CliSessionKey, transcript current: Transcript, before: String, generation: UUID) async {
        let linkGen = reconnectLinkGeneration
        var t = current
        t.loadingOlder = true
        t.olderError = nil
        transcripts[key] = t
        defer {
            if openGeneration[key] == generation, reconnectLinkGeneration == linkGen {
                transcripts[key]?.loadingOlder = false
            }
        }
        do {
            let scope = authorizedScope
            let cacheKey = Self.olderPageKey(for: key, before: before)
            let cachedPage = if let scope {
                await contentCache.load(StoredOlderPage.self, scope: scope, key: cacheKey)
            } else { nil as StoredOlderPage? }
            guard authorized, openGeneration[key] == generation, reconnectLinkGeneration == linkGen, !Task.isCancelled else { return }
            let cachedValid: Bool
            if let cachedPage {
                let sameCachedEpoch = t.view == nil ? (cachedPage.epoch == nil || t.epoch == 0 || cachedPage.epoch == t.epoch) : cachedPage.epoch == t.epoch
                cachedValid = cachedPage.view == t.view && sameCachedEpoch
            } else { cachedValid = false }
            let page: CliItemsPage
            if cachedValid, let cachedPage {
                page = CliItemsPage(items: cachedPage.items, more: cachedPage.more, epoch: cachedPage.epoch, view: cachedPage.view)
            } else {
                page = try await clientProvider().cliItems(key: key, before: before)
            }
            guard authorized, openGeneration[key] == generation, reconnectLinkGeneration == linkGen, !Task.isCancelled else { return }
            var next = transcript(key)
            guard next.epoch == t.epoch, next.view == t.view, next.oldestCursor == before else { return }
            let crossSegment = before.hasPrefix("seg:")
            let isSegmentBoundary = crossSegment && before.hasSuffix(":")
            let sameEpoch = crossSegment || (next.view == nil ? (page.epoch == nil || next.epoch == 0 || page.epoch == next.epoch) : page.epoch == next.epoch)
            guard page.view == next.view, sameEpoch else {
                transcripts[key]?.olderError = "会话记录已变化，请重试"
                return
            }
            if !cachedValid, let scope {
                let persistableItems = page.items.filter(Self.isPersistable)
                if !persistableItems.isEmpty {
                    let stored = StoredOlderPage(items: persistableItems, more: page.more, epoch: page.epoch, view: page.view)
                    olderPageCursors[key, default: []].insert(before)
                    Task { await contentCache.enqueue(stored, scope: scope, key: cacheKey) }
                }
            }
            let shown = Set(next.items.compactMap(\.turnId))
            let older = next.view == nil ? page.items : page.items.filter { item in
                guard let id = item.turnId else { return false }
                return !shown.contains(id)
            }
            let merged = CliTranscript.prepend(next.items, older)
            if !isSegmentBoundary && page.more && merged.count == next.items.count {
                transcripts[key]?.olderError = "更早的记录读取失败，请重试"
                return
            }
            next.items = merged
            next.more = page.more
            next.nextBefore = page.nextBefore
            if !page.translationVerdicts.isEmpty {
                next.translationVerdicts.merge(page.translationVerdicts) { _, newest in newest }
            }
            transcripts[key] = next
        } catch {
            guard authorized, openGeneration[key] == generation, reconnectLinkGeneration == linkGen, subscribed[key] != nil, !Task.isCancelled,
                  transcript(key).epoch == t.epoch, transcript(key).view == t.view, transcript(key).oldestCursor == before else { return }
            transcripts[key]?.olderError = CliErrorText.text(for: error, fallback: "更早的记录读取失败")
        }
    }

    private func publishTranscript(_ next: Transcript, key: CliSessionKey, savePage: Bool = false) {
        guard transcripts[key] != next else { return }
        let previous = transcripts[key]
        transcripts[key] = next
        if previous?.epoch != next.epoch || previous?.view != next.view { clearDetails(key) }
        if let detail = visibleDetails[key] {
            if let info = turnInfo(detail.target) {
                let priorRevision = previous?.items.first { $0.turnId == detail.target.turnId && $0.turnInfo != nil }?.turnInfo?.revision
                if priorRevision != info.revision, detail.revision != info.revision {
                    requestDetails(detail.target, coalesce: true)
                }
            } else { closeDetails(detail.target) }
        }
        // Known snapshots are saved with their server hashes below. HTTP and ordinary resets
        // can only preserve server marks for items whose contents match the prior verified copy.
        if savePage, next.view == "conversation", let scope = authorizedScope, let generation = openGeneration[key] {
            let suffix = CliTranscript.cachedSuffix(next.items)
            let prior = cachedTails[key]
            let tail = StoredTail(
                marks: Self.preservedMarks(for: suffix, prior: prior),
                items: suffix,
                epoch: next.epoch,
                translationEnabled: next.translationEnabled,
                translationAuto: next.translationAuto,
                view: next.view,
                syncedActivityAt: sessionActivity(for: key) ?? prior?.syncedActivityAt,
                olderCursors: storedOlderCursors(for: key)
            )
            cachedTails[key] = tail
            Task {
                guard authorized, openGeneration[key] == generation, transcript(key).epoch == next.epoch else { return }
                await contentCache.enqueue(tail.persistable, scope: scope, key: "cli-tail:" + key)
            }
        }
    }

    /// Called only by the mounted Git inspector. A closed or re-authorized session cannot
    /// consume the response that was in flight for its predecessor.
    public func sessionActivity(_ key: CliSessionKey, epoch: Int) async -> CliSessionActivity? {
        guard authorized, let generation = openGeneration[key], let t = transcripts[key],
              t.loaded, t.view == "conversation", t.epoch == epoch else { return nil }
        let result = try? await clientProvider().cliActivity(key: key)
        guard !Task.isCancelled, authorized, generation == openGeneration[key],
              transcript(key).view == "conversation", transcript(key).epoch == epoch else { return nil }
        return result
    }

    // MARK: On-demand execution details (one HTTP reader per open pane, never a subscription)

    public struct ExecutionTarget: Hashable, Sendable, Codable {
        public let key: CliSessionKey
        public let turnId: String
        public let epoch: Int
        public init(key: CliSessionKey, turnId: String, epoch: Int) {
            self.key = key; self.turnId = turnId; self.epoch = epoch
        }
    }

    public struct ExecutionDetail: Sendable {
        public let target: ExecutionTarget
        public fileprivate(set) var items: [CliItem] = []
        public fileprivate(set) var revision: String?
        public fileprivate(set) var more = false
        public fileprivate(set) var loading = false
        public fileprivate(set) var error: String?
        fileprivate var failedOlder = false
    }

    // Command input and output stay in memory; the persistent cache is for the conversation only.
    private struct StoredDetail: Sendable {
        let target: ExecutionTarget
        let revision: String
        let items: [CliItem]
        let more: Bool
    }

    private func turnInfo(_ target: ExecutionTarget) -> CliTurnInfo? {
        guard authorized, openGeneration[target.key] != nil, let t = transcripts[target.key],
              t.loaded, t.view == "conversation", t.epoch == target.epoch else { return nil }
        return t.items.first { $0.turnId == target.turnId && $0.turnInfo != nil }?.turnInfo
    }

    public func executionDetail(_ target: ExecutionTarget) -> ExecutionDetail? {
        guard let detail = visibleDetails[target.key], detail.target == target, turnInfo(target) != nil else { return nil }
        return detail
    }

    public func openDetails(_ target: ExecutionTarget) {
        guard turnInfo(target) != nil else { return }
        if let current = visibleDetails[target.key] {
            guard current.target != target else { return }
            closeDetails(current.target)
        }
        visibleDetails[target.key] = ExecutionDetail(target: target)
        requestDetails(target)
    }

    public func closeDetails(_ target: ExecutionTarget) {
        guard visibleDetails[target.key]?.target == target else { return }
        detailTasks.removeValue(forKey: target.key)?.cancel()
        visibleDetails[target.key] = nil
    }

    private func clearDetails(_ key: CliSessionKey) {
        if let detail = visibleDetails[key] { closeDetails(detail.target) }
        recentDetails[key] = nil
    }

    public func loadOlderDetails(_ target: ExecutionTarget) { requestDetails(target, older: true) }
    public func retryDetails(_ target: ExecutionTarget) { requestDetails(target, older: executionDetail(target)?.failedOlder == true) }

    private func requestDetails(_ target: ExecutionTarget, older: Bool = false, coalesce: Bool = false) {
        let key = target.key
        guard let generation = openGeneration[key], detailTasks[key] == nil, var detail = executionDetail(target) else { return }
        let before = older ? detail.items.first?.id : nil
        if older && (!detail.more || before == nil) { return }
        detail.loading = true; detail.error = nil
        visibleDetails[key] = detail
        detailTasks[key] = Task {
            if coalesce { try? await Task.sleep(for: .milliseconds(300)) }
            guard !Task.isCancelled, openGeneration[key] == generation, let info = turnInfo(target) else { return }
            do {
                try await readDetails(target, info: info, before: before)
            } catch {
                if !Task.isCancelled, openGeneration[key] == generation, turnInfo(target)?.revision == info.revision {
                    visibleDetails[key]?.failedOlder = older
                    visibleDetails[key]?.error = "执行详情读取失败"
                }
            }
            guard !Task.isCancelled, openGeneration[key] == generation, let current = turnInfo(target) else { return }
            detailTasks[key] = nil
            visibleDetails[key]?.loading = false
            // A burst during either a tail or an older-page read schedules only one trailing read.
            if current.revision != info.revision || (older && current.revision != visibleDetails[key]?.revision) {
                requestDetails(target, coalesce: true)
            }
        }
    }

    private enum DetailReadError: Error { case invalidPage }

    private func readDetails(_ target: ExecutionTarget, info: CliTurnInfo, before: String?) async throws {
        let key = target.key
        guard var detail = executionDetail(target) else { return }
        if !info.hasDetails {
            visibleDetails[key] = ExecutionDetail(target: target, revision: info.revision)
            return
        }
        if detail.revision == nil, let saved = recentDetails[key]?.first(where: { $0.target == target && $0.revision == info.revision }) {
            visibleDetails[key] = ExecutionDetail(target: target, items: saved.items, revision: saved.revision, more: saved.more)
            return
        }
        let page = try await clientProvider().cliTurnDetails(key: key, turnId: target.turnId, epoch: target.epoch, before: before)
        // A new step in the same turn schedules a trailing read. Waiting until
        // the revision stops changing would starve an actively streaming log.
        guard !Task.isCancelled, executionDetail(target) != nil else { return }
        let expectedDetailEpoch: Int? = {
            guard target.turnId.hasPrefix("s") else { return target.epoch }
            let afterS = target.turnId.dropFirst()
            let afterSeq = afterS.drop(while: \.isNumber)
            guard afterSeq != afterS else { return target.epoch }
            if afterSeq.hasPrefix(":") { return nil }
            if afterSeq.hasPrefix("@") {
                let afterAt = afterSeq.dropFirst()
                let epochDigits = afterAt.prefix(while: \.isNumber)
                let afterEpoch = afterAt.drop(while: \.isNumber)
                if !epochDigits.isEmpty, afterEpoch.hasPrefix(":"), let parsed = Int(epochDigits) { return parsed }
            }
            return target.epoch
        }()
        guard page.view == "detail", (expectedDetailEpoch == nil || page.epoch == expectedDetailEpoch), !page.more || !page.items.isEmpty,
              page.items.allSatisfy({ $0.turnId == nil || $0.turnId == target.turnId }) else { throw DetailReadError.invalidPage }
        let incoming = CliTranscript.dedupe(page.items)
        if let before {
            guard detail.items.first?.id == before else { return }
            let merged = CliTranscript.prepend(detail.items, incoming)
            if page.more && merged.count == detail.items.count { throw DetailReadError.invalidPage }
            detail.items = merged; detail.more = page.more
        } else {
            // An overlap retains earlier reads. Across a gap expose the older-page control rather
            // than splicing a discontinuous log or implicitly fetching the whole turn.
            if page.more, let first = incoming.first, let index = detail.items.firstIndex(where: { $0.id == first.id }), index > 0 {
                detail.items = CliTranscript.prepend(incoming, Array(detail.items[..<index]))
            } else {
                detail.items = incoming; detail.more = page.more
            }
            detail.revision = info.revision
        }
        visibleDetails[key] = detail
        guard let revision = detail.revision, turnInfo(target)?.revision == revision else { return }
        let limit = 2 * CoreClient.cliDetailPageSize
        let saved = StoredDetail(target: target, revision: revision, items: Array(detail.items.suffix(limit)), more: detail.more || detail.items.count > limit)
        var recent = recentDetails[key] ?? []
        recent.removeAll { $0.target == target }
        recent.insert(saved, at: 0)
        recent = Array(recent.prefix(3))
        recentDetails[key] = recent
    }

    // MARK: Actions (each throws a CoreError; `CliErrorText.text(for:)` is the line to show)

    public func dismissSuggestion(for key: CliSessionKey) {
        if suggestions[key] != nil { suggestions[key] = nil }
    }

    @discardableResult public func send(_ key: CliSessionKey, text: String, revisesMessageId: String? = nil, clientMessageId: String? = nil, requestId: String? = nil, preserveWhitespace: Bool = false) async throws -> CliSendResult? {
        let payload = preserveWhitespace ? text : text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !payload.isEmpty else { return nil }
        guard payload.utf8.count <= CoreClient.cliMaxSendBytes else { throw CoreError(kind: .http, message: CliErrorText.byCode["too_large"] ?? "内容太长", status: 400, code: "too_large") }
        dismissSuggestion(for: key)
        return try await clientProvider().cliSend(key: key, text: payload, revisesMessageId: revisesMessageId, clientMessageId: clientMessageId, requestId: requestId)
    }

    public func steer(_ key: CliSessionKey, text: String, questionId: String? = nil, interruptWaiting: Bool = false) async throws -> String? {
        dismissSuggestion(for: key)
        return try await clientProvider().cliSteer(key: key, text: text, questionId: questionId, interruptWaiting: interruptWaiting)
    }

    public func supportsCompact(_ session: CliSession) -> Bool {
        guard !CliLaunches.isLaunchKey(session.key), !isArchived(session), !isDeleted(session),
              (session.engine == .pi && session.sendVia == "rpc" && session.liveIn == .background && session.online && session.state != .stopped) ||
                ((session.engine == .claude || session.engine == .codex) && CliSessions.canAttach(session) && session.terminal?.isEmpty == false),
              let host = device(session.deviceId), host.online else { return false }
        return host.cliAgents?.features.contains("compact") == true
    }

    public func hasCompact(_ key: CliSessionKey) -> Bool {
        let state = queueState(for: key)
        return state.compactInFlight || state.queue?.compactEntry != nil
    }

    public func compactBlocksMessages(_ key: CliSessionKey) -> Bool {
        let state = queueState(for: key)
        if state.compactInFlight { return true }
        guard let entry = state.queue?.compactEntry else { return false }
        return entry.status != "failed"
    }

    public func compactBlocker(_ session: CliSession, instructions: String, retry: CliQueuedEntry? = nil) -> String? {
        guard supportsCompact(session) else { return "当前会话不支持压缩上下文" }
        if session.engine == .codex && !instructions.isEmpty { return "Codex 压缩不接受参数" }
        if instructions.utf16.count > 4096 { return "压缩指令不能超过 4096 个字符" }
        if instructions.unicodeScalars.contains(where: { $0.properties.generalCategory == .control }) { return "压缩指令含无效字符" }
        let qState = queueState(for: session.key)
        let current = qState.queue?.compactEntry
        guard !qState.compactInFlight, current == retry, retry == nil || retry?.status == "failed" else {
            return "已有压缩请求或状态已更新"
        }
        return nil
    }

    public func compact(_ session: CliSession, instructions: String = "", retry: CliQueuedEntry? = nil) async throws {
        if let reason = compactBlocker(session, instructions: instructions, retry: retry) {
            throw CoreError(kind: .unsupported, message: reason)
        }
        let key = session.key
        let requestId = UUID(), generation = openGeneration[key]
        compactRequests[key] = requestId
        defer { if compactRequests[key] == requestId { compactRequests[key] = nil } }
        let queue = try await clientProvider().cliCompact(key: key, requestId: requestId, instructions: instructions, retry: retry)
        guard subscribed[key] != nil, openGeneration[key] == generation, queue.sessionKey == key,
              compactRequests[key] == requestId else { return }
        receiveQueue(queue)
    }

    private func receiveQueue(_ queue: CliSessionQueue) {
        let key = queue.sessionKey
        // A live claim or even completion can beat the POST response. Never restore its stale snapshot.
        if compactRequests[key] != nil, queue.compactEntry != queues[key]?.compactEntry { compactRequests[key] = nil }
        let previous = queues[key]?.entries ?? []
        let waiting = Set(previous.filter { $0.status == "pending" || $0.status == "claimed" }.map(\.id))
        // Core omits withdrawn entries. A missing uncertain row has no delivery receipt.
        let live = Set(queue.entries.map(\.id))
        var anchors = (queueAnchors[key] ?? [:]).filter { $0.value.entry.status != "uncertain" || live.contains($0.key) }
        var priorByEntry = (pendingQueuePriorEchoIDs[key] ?? [:]).filter { live.contains($0.key) }
        let currentTranscript = transcript(key)
        func currentPriorEchoIDs(for echoText: String) -> Set<String> {
            Set(currentTranscript.items.filter {
                $0.kind == .user && CliQueuedEntry.echoText($0.text) == echoText
            }.map(\.id))
        }
        for entry in queue.entries where !entry.isHiddenInQueue {
            switch entry.status {
            case "pending":
                // A rejected steer can return the entry to pending. Record the pre-claim echo boundary only when loaded.
                anchors[entry.id] = nil
                if currentTranscript.loaded {
                    let text = CliQueuedEntry.echoText(entry.text)
                    if priorByEntry[entry.id]?.echoText != text || priorByEntry[entry.id]?.epoch != currentTranscript.epoch {
                        priorByEntry[entry.id] = (
                            text,
                            currentPriorEchoIDs(for: text),
                            currentTranscript.epoch,
                            currentTranscript.items.last?.id
                        )
                    }
                } else {
                    priorByEntry[entry.id] = nil
                }
            case "claimed", "sent", "confirmed", "uncertain":
                // A direct send only gets an anchor after it waited or failed in the tray. Team mail shows as its recorded card.
                let wasInTray = anchors[entry.id] != nil || previous.contains {
                    $0.id == entry.id && ["pending", "failed", "uncertain"].contains($0.status)
                }
                guard entry.delivery != "steer",
                      entry.delivery != "send" || (wasInTray && entry.revisesMessageId == nil
                        && !entry.text.contains("<!-- nexagent-team:")) else { continue }
                // Records carry the computer's clock, which can run ahead of this one.
                let observedAt = entry.status == "uncertain" ? nil : max(Self.currentMs(), currentTranscript.items.last?.ts ?? 0)
                if var anchor = anchors[entry.id] {
                    anchor.entry = entry
                    if anchor.observedDeliveredAt == nil, let observedAt {
                        anchor.observedDeliveredAt = observedAt
                    }
                    anchors[entry.id] = anchor
                    priorByEntry[entry.id] = nil
                } else if waiting.contains(entry.id) || entry.status == "claimed" || entry.status == "uncertain" {
                    // Prefer the same-epoch pre-claim boundary captured while pending so pending -> sent jumps stay immune to clock skew.
                    let text = CliQueuedEntry.echoText(entry.text)
                    if let captured = priorByEntry.removeValue(forKey: entry.id),
                       captured.echoText == text,
                       !currentTranscript.loaded || captured.epoch == currentTranscript.epoch {
                        anchors[entry.id] = QueueAnchor(
                            entry: entry,
                            priorEchoIDs: captured.ids,
                            hasPriorBoundary: true,
                            boundaryEpoch: captured.epoch,
                            boundaryTailID: captured.tailID,
                            observedDeliveredAt: observedAt
                        )
                    } else {
                        anchors[entry.id] = QueueAnchor(
                            entry: entry,
                            priorEchoIDs: [],
                            hasPriorBoundary: false,
                            observedDeliveredAt: observedAt
                        )
                    }
                } else {
                    priorByEntry[entry.id] = nil
                }
            default:
                anchors[entry.id] = nil
                priorByEntry[entry.id] = nil
            }
        }
        pendingQueuePriorEchoIDs[key] = priorByEntry.isEmpty ? nil : priorByEntry
        queueAnchors[key] = anchors
        queues[key] = queue
        queueRevision[key, default: 0] &+= 1
    }

    public func editQueued(_ entry: CliQueuedEntry, text: String) async throws {
        try await clientProvider().cliEditQueued(entry, text: text)
    }

    public func refreshQueueIfOpen(_ key: CliSessionKey) {
        guard openGeneration[key] != nil else { return }
        refreshQueue(key)
    }

    /// Fetches a fresh queue snapshot directly from Core and applies it unconditionally when the session and workspace
    /// remain unchanged, returning `true` only when the authoritative post-receipt snapshot succeeded.
    public func refreshQueueAuthoritative(_ key: CliSessionKey) async -> Bool {
        let gen = workspaceGeneration
        let scope = cacheScope()
        let revBefore = queueRevision[key] ?? 0
        let linkGen = reconnectLinkGeneration
        guard let openGen = openGeneration[key],
              let client = activeClient(generation: gen, scope: scope) else { return false }
        do {
            let queue = try await client.cliQueue(key: key)
            guard isWorkspaceCurrent(generation: gen, scope: scope),
                  openGeneration[key] == openGen,
                  reconnectLinkGeneration == linkGen,
                  queue.sessionKey == key,
                  (queueRevision[key] ?? 0) == revBefore else { return false }
            receiveQueue(queue)
            return true
        } catch {
            return false
        }
    }

    public func refreshQueue(_ key: CliSessionKey) {
        guard let generation = openGeneration[key] else { return }
        let previous = queues[key]
        let revBefore = queueRevision[key] ?? 0
        let linkGen = reconnectLinkGeneration
        Task {
            guard authorized, openGeneration[key] == generation, reconnectLinkGeneration == linkGen,
                  let snapshot = try? await clientProvider().cliQueue(key: key), snapshot.sessionKey == key,
                  authorized, openGeneration[key] == generation, reconnectLinkGeneration == linkGen,
                  (queueRevision[key] ?? 0) == revBefore, queues[key] == previous else { return }
            receiveQueue(snapshot)
        }
    }

    public func withdrawQueued(_ entry: CliQueuedEntry, in key: CliSessionKey) async throws {
        let generation = openGeneration[key]
        try await clientProvider().cliWithdrawQueued(entry)
        guard openGeneration[key] == generation else { return }
        queueAnchors[key]?[entry.id] = nil
        pendingQueuePriorEchoIDs[key]?[entry.id] = nil
        if let queue = queues[key], queue.entries.contains(where: { $0.id == entry.id }) {
            receiveQueue(CliSessionQueue(sessionKey: key, entries: queue.entries.filter { $0.id != entry.id },
                                         paused: queue.paused, pauseReason: queue.pauseReason))
            refreshQueue(key)
        }
    }

    public func steerQueued(_ entry: CliQueuedEntry, in key: CliSessionKey, questionId: String?, interruptWaiting: Bool) async throws -> CliQueuedEntry {
        let generation = openGeneration[key]
        do {
            let result = try await clientProvider().cliSteerQueued(entry, questionId: questionId, interruptWaiting: interruptWaiting)
            if openGeneration[key] == generation, ["pending", "failed", "uncertain"].contains(result.status),
               queues[key]?.entries.first(where: { $0.id == entry.id }) != result { refreshQueue(key) }
            return result
        } catch {
            if openGeneration[key] == generation { refreshQueue(key) }
            throw error
        }
    }

    public func resumeQueue(_ key: CliSessionKey) async throws {
        try await clientProvider().cliResumeQueue(key: key)
    }

    @discardableResult public func enqueue(_ key: CliSessionKey, text: String, clientMessageId: String? = nil, requestId: String? = nil) async throws -> CliSendResult {
        try await clientProvider().cliEnqueue(key: key, text: text, clientMessageId: clientMessageId, requestId: requestId)
    }

    @discardableResult public func enqueue(_ key: CliSessionKey, text: String, clientMessageId: UUID, requestId: String? = nil) async throws -> CliSendResult {
        try await clientProvider().cliEnqueue(key: key, text: text, clientMessageId: clientMessageId, requestId: requestId)
    }

    public func imageMessage(_ key: CliSessionKey, text: String, images: [CliImageUpload], preserveWhitespace: Bool = false) async throws -> String {
        guard images.count <= ChatAttachment.maxCount else {
            throw CoreError(kind: .http, message: images.contains(where: \.isVideo) ? "最多添加 5 个图片或视频" : "最多添加 5 张图片", status: 400)
        }
        let caption = preserveWhitespace ? text : text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !images.isEmpty else { return caption }
        let gen = workspaceGeneration
        let scope = cacheScope()
        guard isWorkspaceCurrent(generation: gen, scope: scope) else { throw CancellationError() }
        let uploads = try await withThrowingTaskGroup(of: (Int, String, String).self) { group in
            for (index, image) in images.enumerated() {
                group.addTask { [weak self] in
                    guard let client = await self?.activeClient(generation: gen, scope: scope) else {
                        throw CancellationError()
                    }
                    let upload = try await client.cliUploadMedia(key: key, image: image)
                    return (index, upload.path, upload.reference)
                }
            }
            var ordered = Array(repeating: (path: "", reference: ""), count: images.count)
            for try await (index, path, reference) in group { ordered[index] = (path, reference) }
            return ordered
        }
        try Task.checkCancellation()
        guard isWorkspaceCurrent(generation: gen, scope: scope) else { throw CancellationError() }
        for (image, upload) in zip(images, uploads) where !image.isVideo {
            sentPreviews.setObject(image.data as NSData, forKey: upload.path as NSString, cost: image.data.count)
        }
        return ([caption] + uploads.map { $0.reference }).filter { !$0.isEmpty }.joined(separator: "\n\n")
    }

    public func downloadImage(_ path: String) async throws -> Data {
        if authorized, let local = sentPreviews.object(forKey: path as NSString) { return local as Data }
        return try await clientProvider().cliDownloadImage(path, workspaceID: cacheScope())
    }

    public func downloadOriginalImage(_ path: String) async throws -> (data: Data, contentType: String?) {
        try await clientProvider().cliDownloadOriginalImage(path)
    }

    public func downloadVideo(_ path: String, name: String) async throws -> (url: URL, contentType: String?) {
        try await clientProvider().cliDownloadVideo(path, name: name, workspaceID: cacheScope())
    }

    public func attachTerminalFile(_ key: CliSessionKey, name: String, data: Data) async throws -> String {
        try await clientProvider().cliAttachFile(key: key, name: name, data: data)
    }

    /// The launch echo: the message preview plus one line per attached file, like the session composer's.
    static func launchPreview(_ request: CliLaunchRequest, text: String) -> String {
        ([CliLaunches.messagePreview(text, images: request.images, preserveWhitespace: request.pasteRanges != nil)] + request.files.map { "附件：" + $0.name })
            .filter { !$0.isEmpty }.joined(separator: "\n")
    }

    /// Same as the session composer: files go to the computer through `/attach`, or inline as small text files where it is missing.
    private func launchFileRefs(_ key: CliSessionKey, deviceId: String, files: [CliLaunchFile]) async throws -> [String] {
        guard !files.isEmpty else { return [] }
        let supportsAttach = device(deviceId)?.cliAgents?.features.contains("attach") == true
        var refs: [String] = []
        for file in files {
            if supportsAttach {
                let path = try await attachTerminalFile(key, name: file.name, data: file.data)
                refs.append("附件：\(file.name)\n\(path)")
            } else if let text = CliLaunches.inlineText(file.data) {
                refs.append("文件：\(file.name)\n\(text)")
            } else {
                throw CoreError(kind: .http, message: "目前只能附加小型文本文件")
            }
        }
        return refs
    }

    public func applyTranslationEnabled(_ enabled: Bool, auto: Bool? = nil, version: Int? = nil) {
        guard authorized else { return }
        if let version {
            guard version >= translationVersion else { return }
            translationVersion = version
        }
        let scope = authorizedScope
        for key in transcripts.keys {
            if transcripts[key]?.translationEnabled != enabled {
                transcripts[key]?.translationEnabled = enabled
            }
            if let auto, transcripts[key]?.translationAuto != auto {
                transcripts[key]?.translationAuto = auto
            }
        }
        for (key, var tail) in cachedTails where tail.translationEnabled != enabled || (auto != nil && tail.translationAuto != auto) {
            tail.translationEnabled = enabled
            if let auto { tail.translationAuto = auto }
            cachedTails[key] = tail
            if let scope {
                let persistable = tail.persistable
                Task {
                    guard authorized, authorizedScope == scope, openGeneration[key] != nil else { return }
                    await contentCache.enqueue(persistable, scope: scope, key: "cli-tail:" + key)
                }
            }
        }
    }

    private func refreshTranslationEnabled(_ key: CliSessionKey) async {
        guard authorized, let generation = openGeneration[key], let settings = try? await clientProvider().cliTranslationSettings(),
              authorized, openGeneration[key] == generation else { return }
        applyTranslationEnabled(settings.version > 0 && settings.available, auto: settings.auto, version: settings.version)
    }

    public func translateReplyOutcome(_ key: CliSessionKey, item: CliItem, manual: Bool = false, settled: Bool = false) async throws -> CliTranslationResponse {
        try Task.checkCancellation()
        guard authorized, let generation = openGeneration[key], let epoch = transcripts[key]?.epoch,
              transcripts[key]?.translationEnabled == true else { throw CancellationError() }
        let version = translationVersion
        // Core's translation cache is model-scoped. A local text-only cache would mask a new model or a recovered judge.
        let outcome = try await clientProvider().cliTranslateReplyOutcome(key: key, itemId: item.id, source: item.text, manual: manual, settled: settled)
        try Task.checkCancellation()
        guard authorized, generation == openGeneration[key], version == translationVersion,
              let current = transcripts[key], current.epoch == epoch, current.translationEnabled,
              current.items.contains(where: { $0.id == item.id && $0.text.utf8.elementsEqual(item.text.utf8) }) else { throw CancellationError() }
        if let hash = outcome.sourceHash, hash != LocalContentCache.digest(item.text) { throw CancellationError() }
        if !manual, let tag = outcome.tag, tag != current.translationVerdicts[item.id] {
            transcripts[key]?.translationVerdicts[item.id] = tag
        }
        return outcome
    }

    public func translateReply(_ key: CliSessionKey, item: CliItem, manual: Bool = false, settled: Bool = false) async throws -> String? {
        try await translateReplyOutcome(key, item: item, manual: manual, settled: settled).translation
    }

    public func interrupt(_ key: CliSessionKey, requestId: String? = UUID().uuidString) async throws {
        try await clientProvider().cliInterrupt(key: key, requestId: requestId)
    }

    /// Resumes a stopped session. The new key is selected.
    @discardableResult
    public func continueSession(_ key: CliSessionKey, effort: String? = nil, model: String? = nil, permissions: CliPermissionMode? = nil) async throws -> CliSessionKey {
        try await continueSessionDetailed(key, effort: effort, model: model, permissions: permissions).key
    }

    public func continueSessionDetailed(_ key: CliSessionKey, effort: String? = nil, model: String? = nil, permissions: CliPermissionMode? = nil) async throws -> CliContinueResult {
        let gen = workspaceGeneration
        let scope = cacheScope()
        guard let client = activeClient(generation: gen, scope: scope) else { throw CancellationError() }
        let res = try await client.cliContinueDetailed(key: key, effort: effort, model: model, permissions: permissions)
        guard isWorkspaceCurrent(generation: gen, scope: scope) else { throw CancellationError() }
        if res.key != key && resolvedRekeyTarget(for: key) == key {
            notifySessionRekey(from: key, to: res.key)
        }
        await refresh()
        guard isWorkspaceCurrent(generation: gen, scope: scope) else { throw CancellationError() }
        let resolvedFromRequest = resolvedRekeyTarget(for: key)
        let finalKey = resolvedFromRequest != key ? resolvedFromRequest : resolvedRekeyTarget(for: res.key)
        if selectedKey == key || selectedKey == res.key { select(finalKey) }
        return CliContinueResult(key: finalKey, pendingHandoff: res.pendingHandoff)
    }

    public func materializeHandoff(_ key: CliSessionKey, effort: String? = nil, model: String? = nil, permissions: CliPermissionMode? = nil) async throws -> CliMaterializeResult {
        let gen = workspaceGeneration
        let scope = cacheScope()
        guard let client = activeClient(generation: gen, scope: scope) else { throw CancellationError() }
        let res = try await client.cliMaterializeHandoff(key: key, effort: effort, model: model, permissions: permissions)
        guard isWorkspaceCurrent(generation: gen, scope: scope) else { throw CancellationError() }
        if res.key != key && resolvedRekeyTarget(for: key) == key {
            notifySessionRekey(from: key, to: res.key)
        }
        await refresh()
        guard isWorkspaceCurrent(generation: gen, scope: scope) else { throw CancellationError() }
        let resolvedFromRequest = resolvedRekeyTarget(for: key)
        let finalKey = resolvedFromRequest != key ? resolvedFromRequest : resolvedRekeyTarget(for: res.key)
        if selectedKey == key || selectedKey == res.key { select(finalKey) }
        return CliMaterializeResult(key: finalKey, permissions: res.permissions)
    }

    // MARK: New sessions

    /// Shows a new session at once and starts it in the background: the CLI (in a new worktree when `branch` is set), then the
    /// first message. The placeholder is selected; the real session takes its place once it is listed.
    @discardableResult
    public func launch(_ request: CliLaunchRequest) -> CliSessionKey {
        let entry = CliLaunches.make(request, now: Self.currentMs())
        launches.insert(entry, at: 0)
        let preview = Self.launchPreview(request, text: request.message)
        let localImages = request.images.filter { !$0.isVideo }
        if !preview.isEmpty || !localImages.isEmpty { echoes[entry.key] = CliLaunchEcho(text: preview, pasteRanges: request.pasteRanges, localImages: localImages) }
        select(entry.key)
        runLaunch(entry.id)
        return entry.key
    }

    /// Tries a failed launch again; the worktree request and a started session are reused unless the previous target never appeared.
    public func retryLaunch(_ id: String) {
        if let entry = launches.first(where: { $0.id == id }),
           let target = entry.target,
           entry.errorCode == "not_found",
           !sessions.contains(where: { $0.key == target }),
           (requests.counts(now: now)[target] ?? 0) == 0 {
            updateLaunch(id) {
                $0.target = nil
                $0.errorCode = nil
                $0.preparedMessage = nil
                if $0.request.branch == nil { $0.requestId = UUID().uuidString.lowercased() }
                $0.sendId = UUID().uuidString.lowercased()
            }
        }
        runLaunch(id)
    }

    /// Drops a failed launch. A session it did start stays in the list.
    public func dismissLaunch(_ id: String) {
        guard launchTasks[id] == nil, let entry = launches.first(where: { $0.id == id }) else { return }
        launches.removeAll { $0.id == id }
        echoes[entry.key] = nil
        if selectedKey == entry.key { select(entry.target) }
    }

    private func updateLaunch(_ id: String, _ change: (inout CliLaunch) -> Void) {
        guard let at = launches.firstIndex(where: { $0.id == id }) else { return }
        change(&launches[at])
    }

    private func runLaunch(_ id: String) {
        guard launchTasks[id] == nil, launches.contains(where: { $0.id == id }) else { return }
        launchTasks[id] = Task { [weak self] in
            await self?.performLaunch(id)
            self?.launchTasks[id] = nil
        }
    }

    private func performLaunch(_ id: String) async {
        guard let entry = launches.first(where: { $0.id == id }) else { return }
        let request = entry.request
        var target = entry.target
        let sendId = entry.sendId ?? id
        updateLaunch(id) { $0.phase = .starting; $0.errorCode = nil }
        do {
            if target == nil {
                let key = try await clientProvider().cliStart(deviceId: request.deviceId, engine: request.engine, cwd: request.cwd, worktreeBranch: request.branch,
                                                              requestId: entry.requestId, model: request.model, effort: request.effort, createDir: request.createDir,
                                                              permissions: request.permissions, branch: request.switchBranch, branchDirty: request.switchDirty,
                                                              branchCreate: request.switchCreate ? true : nil, worktreeBaseBranch: request.baseBranch, worktreeName: request.worktreeName,
                                                              accountId: request.accountId)
                try Task.checkCancellation()
                target = key
                updateLaunch(id) { $0.target = key }
                await refresh()
            }
            try Task.checkCancellation()
            let preserveLaunchWhitespace = request.preserveWhitespace || request.message.contains("\n")
            let text: String
            if request.preserveWhitespace {
                text = request.message
            } else {
                let trimmed = request.message.trimmingCharacters(in: .whitespacesAndNewlines)
                text = preserveLaunchWhitespace && !trimmed.isEmpty ? request.message : trimmed
            }
            if let target, !text.isEmpty || !request.images.isEmpty || !request.files.isEmpty {
                updateLaunch(id) { $0.phase = .sending }
                echoes[target] = CliLaunchEcho(text: Self.launchPreview(request, text: text), pasteRanges: request.pasteRanges,
                                               localImages: request.images.filter { !$0.isVideo })
                var outgoing = entry.preparedMessage
                var tries = 0
                var promptWaits = 0
                while true {
                    do {
                        if outgoing == nil {
                            let withImages = request.images.isEmpty ? text : try await imageMessage(target, text: text, images: request.images, preserveWhitespace: preserveLaunchWhitespace)
                            let fileRefs = try await launchFileRefs(target, deviceId: request.deviceId, files: request.files)
                            let prepared = ([withImages] + fileRefs).filter { !$0.isEmpty }.joined(separator: "\n\n")
                            guard prepared.utf8.count <= CoreClient.cliMaxSendBytes else {
                                throw CoreError(kind: .http, message: "消息和附件内容超过可发送长度", status: 400, code: "too_large")
                            }
                            outgoing = prepared
                            updateLaunch(id) { $0.preparedMessage = outgoing }
                        }
                        try Task.checkCancellation()
                        if echoes[target]?.localImages.isEmpty == true { echoes[target] = CliLaunchEcho(text: outgoing ?? text, pasteRanges: request.pasteRanges) }
                        let receipt = try await clientProvider().cliSendFirst(key: target, text: outgoing ?? text, launchID: sendId, pasteRanges: request.pasteRanges)
                        try Task.checkCancellation()
                        if receipt.dispatched { echoes[target]?.nativeQueued = receipt.nativeQueued == true }
                        else { echoes[target] = nil }
                        break
                    } catch {
                        // the computer lists a just-started session once the CLI is up; while a startup approval
                        // card (e.g. workspace trust) is open, keep waiting instead of burning through retries
                        if CoreError.wrap(error).code == "not_found" {
                            if (requests.counts(now: now)[target] ?? 0) > 0 {
                                if promptWaits < 1200 { promptWaits += 1; try? await Task.sleep(nanoseconds: launchRetryNanos); continue }
                            } else if tries < 60 {
                                tries += 1; try? await Task.sleep(nanoseconds: launchRetryNanos); continue
                            }
                        }
                        throw error
                    }
                }
            }
            updateLaunch(id) { $0.phase = .sent; $0.errorCode = nil }
            await refresh()
            settleLaunches()
        } catch {
            guard !Task.isCancelled else { return }
            if let target { echoes[target] = nil }
            let code = CoreError.wrap(error).code
            let text = CliErrorText.text(for: error, fallback: target == nil ? "没能启动" : "消息没有发出")
            updateLaunch(id) { $0.phase = .failed(text); $0.errorCode = code }
        }
    }

    /// A launch whose session is listed and whose first message is out is done: the real row takes over.
    private func settleLaunches() {
        let listed = Set(sessions.map(\.key))
        let done = launches.filter { $0.phase == .sent && $0.target.map(listed.contains) == true }
        guard !done.isEmpty else { return }
        let ids = Set(done.map(\.id))
        launches.removeAll { ids.contains($0.id) }
        for entry in done {
            echoes[entry.key] = nil
            if let target = entry.target {
                launchedFrom[target] = entry.key
                notifySessionRekey(from: entry.key, to: target)
            }
        }
        if let moved = done.first(where: { $0.key == selectedKey }) { select(moved.target) }
    }

    /// The sub-folders of a folder on a computer ("" for its drives and home folder). An executor without `dirs` lists nothing and
    /// takes a typed path as it is.
    public func dirs(deviceId: String, path: String) async throws -> CliDirListing {
        guard let host = device(deviceId), host.wakeable || host.cliAgents?.features.contains("dirs") == true else {
            return CliDirListing(path: path, parent: path.isEmpty ? nil : CliPaths.parent(path), exists: true, entries: [])
        }
        return try await clientProvider().cliDirs(deviceId: deviceId, path: path)
    }

    /// Local Git branches of a folder on a computer, or nil when the executor does not support branch listing or fails.
    /// Has the computer look for its CLIs again; its row is replaced at once (the pushed list brings the same) and its
    /// model lists are read afresh, so a CLI installed since it connected can start a session without a reconnect.
    public func probe(deviceId: String) async throws {
        let device = try await clientProvider().cliProbe(deviceId: deviceId)
        invalidateCatalogs(forDevice: deviceId)
        if let device, let index = rawCliDevices.firstIndex(where: { $0.id == device.id }) {
            rawCliDevices[index] = device
            recomputeMergedDevices()
        }
    }

    /// Observable invalidation counter for `(deviceId, engine)` model catalogs so views automatically
    /// re-fetch after a genuine reprobe or account change without being disrupted by unrelated broadcasts.
    public func catalogInvalidationGeneration(deviceId: String, engine: CliEngine) -> Int {
        (deviceCatalogInvalidations[deviceId] ?? 0) &+ (engineCatalogInvalidations["\(deviceId)\n\(engine.rawValue)"] ?? 0)
    }

    private func invalidateCatalogs(forDevice deviceId: String, engines: Set<CliEngine>? = nil) {
        let prefix = "\(deviceId)\n"
        func matches(_ key: String) -> Bool {
            guard key.hasPrefix(prefix) else { return false }
            guard let engines else { return true }
            let rest = key.dropFirst(prefix.count)
            let engineRaw = rest.split(separator: "\n", maxSplits: 1, omittingEmptySubsequences: false).first.map(String.init) ?? ""
            guard let engine = CliEngine(rawValue: engineRaw) else { return false }
            return engines.contains(engine)
        }
        for (key, entry) in catalogInflight where matches(key) {
            entry.task.cancel()
            catalogInflight.removeValue(forKey: key)
        }
        catalogs = catalogs.filter { !matches($0.key) }
        if let engines {
            for engine in engines {
                let scopeKey = "\(deviceId)\n\(engine.rawValue)"
                engineCatalogInvalidations[scopeKey] = (engineCatalogInvalidations[scopeKey] ?? 0) &+ 1
            }
        } else {
            deviceCatalogInvalidations[deviceId] = (deviceCatalogInvalidations[deviceId] ?? 0) &+ 1
        }
    }

    internal static func changedAccountEngines(previous: [CliAccountView]?, next: [CliAccountView]) -> Set<CliEngine> {
        guard let previous else { return accountCatalogEngines }
        func fingerprint(_ list: [CliAccountView], engine: CliEngine) -> [AccountCatalogFingerprint] {
            list.filter { $0.engine == engine }
                .map { AccountCatalogFingerprint(id: $0.id, isDefault: $0.isDefault, status: $0.status, continuationKey: $0.continuationKey, api: $0.api, agyPool: $0.agyPool) }
                .sorted { $0.id < $1.id }
        }
        var changed: Set<CliEngine> = []
        for engine in accountCatalogEngines where fingerprint(previous, engine: engine) != fingerprint(next, engine: engine) {
            changed.insert(engine)
        }
        return changed
    }

    public func branches(deviceId: String, cwd: String) async -> CliGitBranches? {
        guard device(deviceId)?.cliAgents?.features.contains("gitBranch") == true else { return nil }
        return try? await clientProvider().cliBranches(deviceId: deviceId, cwd: cwd)
    }

    public func saveWorktree(deviceId: String, repoRoot: String, path: String, name: String) async throws -> CliNamedWorktree {
        try await clientProvider().cliSaveWorktree(deviceId: deviceId, repoRoot: repoRoot, path: path, name: name)
    }

    public func renameWorktree(id: String, name: String) async throws -> CliNamedWorktree {
        try await clientProvider().cliRenameWorktree(id: id, name: name)
    }

    public func deleteWorktree(id: String) async throws {
        try await clientProvider().cliDeleteWorktree(id: id)
    }

    /// Running or waiting sessions on every computer, pinned above the projects.
    public var activeSessions: [CliSession] { CliSessions.active(displaySessions) }

    public func skills(deviceId: String, engine: CliEngine, cwd: String, key: CliSessionKey? = nil) async throws -> [ChatSkill] {
        guard device(deviceId)?.cliAgents?.features.contains("skills") == true else {
            throw CoreError(kind: .unsupported, message: "请更新会话所在电脑的客户端后使用技能")
        }
        var query = [("deviceId", deviceId), ("engine", engine.rawValue), ("cwd", cwd)]
        if let key { query.append(("key", key)) }
        let catalog: ChatSkillCatalog = try await clientProvider().get("/api/cli-agents/skills", query: query)
        return catalog.skills + (catalog.commands ?? []).map { $0.asCommand() }
    }

    /// Synchronous read of a fresh cached model catalog so switching engines or opening a session
    /// never flashes a previous engine's or default catalog's model.
    public func cachedModels(deviceId: String, engine: CliEngine, accountId: String? = nil) -> CliModelCatalog? {
        guard device(deviceId)?.cliAgents?.features.contains("models") == true else {
            return CliModelCatalog(models: CliLaunches.fallbackModels[engine] ?? [])
        }
        let id = "\(deviceId)\n\(engine.rawValue)\n\(accountId ?? "")"
        guard let cached = catalogs[id], Self.currentMs() - cached.at < 60_000 else { return nil }
        return cached.catalog
    }

    /// The rows of the CLI's own `/model` picker on a computer: read from it when its executor can list them (once a minute),
    /// else the built-in suggestions. Empty catalogs are not cached so newly available or transiently empty CLIs retry on reopen.
    public func loadModels(deviceId: String, engine: CliEngine, accountId: String? = nil) async throws -> CliModelCatalog {
        let fallback = CliModelCatalog(models: CliLaunches.fallbackModels[engine] ?? [])
        guard device(deviceId)?.cliAgents?.features.contains("models") == true else { return fallback }
        let id = "\(deviceId)\n\(engine.rawValue)\n\(accountId ?? "")"
        if let cached = catalogs[id], Self.currentMs() - cached.at < 60_000 { return cached.catalog }
        let invalidationGen = catalogInvalidationGeneration(deviceId: deviceId, engine: engine)
        let entry: InflightCatalog
        if let existing = catalogInflight[id], existing.invalidationGeneration == invalidationGen {
            entry = existing
        } else {
            let token = UUID()
            let client = clientProvider()
            let task = Task<CliModelCatalog, Error> { @MainActor [weak self] in
                defer {
                    if self?.catalogInflight[id]?.token == token {
                        self?.catalogInflight.removeValue(forKey: id)
                    }
                }
                let catalog = try await client.cliModels(deviceId: deviceId, engine: engine, accountId: accountId)
                guard !Task.isCancelled,
                      let self,
                      self.catalogInflight[id]?.token == token,
                      self.catalogInvalidationGeneration(deviceId: deviceId, engine: engine) == invalidationGen else {
                    throw CancellationError()
                }
                if !catalog.models.isEmpty {
                    self.catalogs[id] = (Self.currentMs(), catalog)
                } else {
                    self.catalogs.removeValue(forKey: id)
                }
                return catalog
            }
            entry = InflightCatalog(token: token, invalidationGeneration: invalidationGen, task: task)
            catalogInflight[id] = entry
        }
        let catalog = try await entry.task.value
        try Task.checkCancellation()
        guard catalogInvalidationGeneration(deviceId: deviceId, engine: engine) == invalidationGen else {
            throw CancellationError()
        }
        return catalog
    }

    public func models(deviceId: String, engine: CliEngine, accountId: String? = nil) async -> CliModelCatalog {
        let fallback = CliModelCatalog(models: CliLaunches.fallbackModels[engine] ?? [])
        return (try? await loadModels(deviceId: deviceId, engine: engine, accountId: accountId)) ?? fallback
    }

    public func accounts(for deviceId: String, engine: CliEngine? = nil) -> [CliAccountView] {
        let all = device(deviceId)?.accounts ?? []
        guard let engine else { return all }
        return all.filter { $0.engine == engine }
    }

    public func switchAccount(key: CliSessionKey, accountId: String, forceStop: Bool = false, expectedStartOpId: String? = nil) async throws -> CliSwitchAccountResult {
        let res = try await clientProvider().cliSwitchAccount(key: key, accountId: accountId, forceStop: forceStop, expectedStartOpId: expectedStartOpId)
        await refresh()
        return res
    }

    public func searchSessions(_ query: String) async throws -> [CliSearchHit] {
        try await clientProvider().cliSearch(query: query)
    }

    // MARK: Workbench mutations, Git & Notes

    public func sendIdempotent(_ key: CliSessionKey, text: String, clientMessageId: String, requestId: String) async throws -> CliSendResult {
        try await clientProvider().cliSendIdempotent(key: key, text: text, clientMessageId: clientMessageId, requestId: requestId, queued: compactBlocksMessages(key))
    }

    public func renameWorkbenchSession(_ session: CliSession, title: String, expectedId: String? = nil, expectedVersion: Int? = nil) async throws {
        let row = workbenchMeta[session.key]
        let id = expectedId ?? row?.id
        let ver = expectedVersion ?? row?.version
        try await clientProvider().cliRenameWorkbenchSession(id: id, expectedVersion: ver, key: id == nil ? session.key : nil, title: title)
        await refresh()
    }

    public func archiveWorkbenchSession(_ session: CliSession, archived: Bool) async throws {
        if archived {
            try await removeFromDirectory(session.key, deleting: false)
            return
        }
        // Legacy hidden-only session (not natively archived and not workbench-archived): restore directly via cliHide
        // so it works even when the device is offline or lacks `sessionManage`.
        let wbArchived = workbenchMeta[session.key]?.archived == true
        if session.hidden && !session.archived && !wbArchived {
            try await clientProvider().cliHide(key: session.key, hidden: false)
            await refresh()
            return
        }
        let row = workbenchMeta[session.key]
        do {
            try await clientProvider().cliArchiveWorkbenchSession(id: row?.id, expectedVersion: row?.version, key: session.key, archived: false)
            if session.hidden {
                try await clientProvider().cliHide(key: session.key, hidden: false)
            }
        } catch {
            await refresh()
            throw error
        }
        await refresh()
    }

    public func deleteWorkbenchSession(_ session: CliSession, expectedId: String? = nil, expectedVersion: Int? = nil) async throws {
        try await removeFromDirectory(session.key, deleting: true, expectedId: expectedId, expectedVersion: expectedVersion)
    }

    // Keep incoming list updates behind a temporary filter. Only confirmed deletes may discard transcripts.
    private func removeFromDirectory(_ key: CliSessionKey, deleting: Bool, expectedId: String? = nil, expectedVersion: Int? = nil) async throws {
        let keys = Set([key] + (teamIndex.workerKeysByLead[key] ?? []))
        guard authorized else { throw CancellationError() }
        guard keys.allSatisfy({ pendingRemovals[$0] == nil }) else {
            throw CoreError(kind: .http, message: "有会话操作正在处理", status: 409)
        }
        let ticket = UUID()
        pendingRemovals.merge(keys.map { ($0, ticket) }) { _, new in new }
        defer {
            pendingRemovals = pendingRemovals.filter { $0.value != ticket }
        }
        let row = workbenchMeta[key]
        let id = expectedId ?? row?.id
        let ver = expectedVersion ?? row?.version
        var confirmed: [CliSessionKey] = []
        do {
            if deleting {
                confirmed = try await clientProvider().cliDeleteWorkbenchSession(id: id, expectedVersion: ver, key: id == nil ? key : nil)
            } else {
                try await clientProvider().cliArchiveWorkbenchSession(id: id, expectedVersion: ver, key: key, archived: true)
            }
        } catch {
            guard authorized, pendingRemovals[key] == ticket else { throw CancellationError() }
            Task { await refresh() }
            throw error
        }
        guard authorized, pendingRemovals[key] == ticket else { throw CancellationError() }
        let removed = Set(confirmed).union([key])
        if deleting {
            // Older Cores only confirm the requested key. Never erase a draft
            // solely because a cached team snapshot listed it as a worker.
            deletedKeys.formUnion(removed)
            for item in removed { discardTranscript(item, permanentlyDeleted: true) }
            sessions.removeAll { removed.contains($0.key) }
        } else if let index = sessions.firstIndex(where: { $0.key == key }) {
            sessions[index].archived = true
        }
        if let selectedKey, removed.contains(selectedKey) { select(nil) }
        await refresh()
    }

    @discardableResult
    /// `forkAt` ends a `.fork` at that reply (computers listing `forkAt` only); without it the branch carries the whole session.
    public func forkWorkbenchSession(_ parent: CliSession, title: String = "", kind: CliWorkbenchKind = .fork, requestId: String = UUID().uuidString, model: String? = nil, effort: String? = nil, permissions: CliPermissionMode? = nil, forkAt: CliForkPoint? = nil) async throws -> CliSessionKey {
        let gen = workspaceGeneration
        let scope = cacheScope()
        guard let branchClient = activeClient(generation: gen, scope: scope) else { throw CancellationError() }
        let created = try await branchClient.cliBranchSession(parentKey: parent.key, title: title, requestId: requestId, kind: kind)
        guard isWorkspaceCurrent(generation: gen, scope: scope) else { throw CancellationError() }
        // If a previous attempt already bound this logical row, return its key without starting a duplicate CLI.
        if let already = workbench.first(where: { $0.id == created.id }), let boundKey = already.sessionKey, !boundKey.isEmpty {
            return boundKey
        }
        do {
            guard let startClient = activeClient(generation: gen, scope: scope) else { throw CancellationError() }
            // Only `.fork` copies parent transcript via `forkFrom`; `.side` starts a clean side-chat bound to `parentId`.
            let key = try await startClient.cliStart(deviceId: parent.deviceId, engine: parent.engine, cwd: parent.cwd, model: model, effort: effort, permissions: permissions, parentId: created.id, forkFrom: kind == .fork ? parent.key : nil,
                                                     forkAt: kind == .fork ? forkAt : nil)
            guard isWorkspaceCurrent(generation: gen, scope: scope) else { throw CancellationError() }
            await refresh()
            guard isWorkspaceCurrent(generation: gen, scope: scope) else { throw CancellationError() }
            return key
        } catch {
            guard isWorkspaceCurrent(generation: gen, scope: scope) else { throw CancellationError() }
            await refresh()
            guard isWorkspaceCurrent(generation: gen, scope: scope) else { throw CancellationError() }
            if let existing = workbench.first(where: { $0.id == created.id }), let boundKey = existing.sessionKey, !boundKey.isEmpty {
                return boundKey
            }
            // Leave the unbound logical row in place if error might be transient/timeout; only delete on explicit HTTP 4xx rejection.
            if let status = CoreError.wrap(error).status, (400..<500).contains(status),
               let cleanupClient = activeClient(generation: gen, scope: scope) {
                if let orphan = workbench.first(where: { $0.id == created.id }) {
                    _ = try? await cleanupClient.cliDeleteWorkbenchSession(id: orphan.id, expectedVersion: orphan.version)
                } else {
                    _ = try? await cleanupClient.cliDeleteWorkbenchSession(id: created.id, expectedVersion: created.version)
                }
                guard isWorkspaceCurrent(generation: gen, scope: scope) else { throw CancellationError() }
                await refresh()
            }
            throw error
        }
    }

    public func gitInfo(for key: CliSessionKey) async throws -> CliGitInfo {
        try await clientProvider().cliGit(key: key)
    }

    /// A file on the session's computer, for the file viewer.
    public func file(_ key: CliSessionKey, path: String) async throws -> CliFileView {
        try await clientProvider().cliFile(key: key, path: path)
    }

    /// The page address that runs an HTML file of the session's computer.
    public func filePage(_ key: CliSessionKey, path: String) async throws -> URL {
        try await clientProvider().cliFilePage(key: key, path: path)
    }

    /// The bytes of an image or video on the session's computer.
    public func fileBytes(_ key: CliSessionKey, path: String) async throws -> Data {
        try await clientProvider().cliFileRaw(key: key, path: path)
    }

    public func notes(for key: CliSessionKey) async throws -> [CliNote] {
        try await clientProvider().cliNotes(key: key)
    }

    public func createNote(key: CliSessionKey, id: String = UUID().uuidString, message: String, quote: String, body: String, num: Int, start: Int? = nil, end: Int? = nil) async throws -> CliNote {
        try await clientProvider().cliCreateNote(key: key, id: id, message: message, quote: quote, body: body, num: num, start: start, end: end)
    }

    public func updateNote(id: String, expectedVersion: Int, body: String) async throws -> CliNote {
        try await clientProvider().cliUpdateNote(id: id, expectedVersion: expectedVersion, body: body)
    }

    public func deleteNote(id: String, expectedVersion: Int) async throws {
        try await clientProvider().cliDeleteNote(id: id, expectedVersion: expectedVersion)
    }

    @discardableResult
    public func startSession(deviceId: String, engine: CliEngine, cwd: String) async throws -> CliSessionKey {
        let key = try await clientProvider().cliStart(deviceId: deviceId, engine: engine, cwd: cwd)
        await refresh()
        select(key)
        return key
    }

    /// Hides or shows a session (legacy fallback). The list changes at once and goes back if Core refuses.
    public func setHidden(_ key: CliSessionKey, _ hidden: Bool) async throws {
        try await setHidden([key], hidden)
    }

    /// Hides or shows multiple sessions together in one optimistic update and one batch Core request.
    public func reorderSessions(_ orders: [CliSessionSortUpdate]) async throws {
        guard !orders.isEmpty else { return }
        let wanted = Dictionary(orders.map { ($0.key, $0.sortOrder) }, uniquingKeysWith: { _, latest in latest })
        var before: [CliSessionKey: Double?] = [:]
        var updated = sessions
        for index in updated.indices where wanted.keys.contains(updated[index].key) {
            let key = updated[index].key
            before[key] = updated[index].sortOrder
            updated[index].sortOrder = wanted[key] ?? nil
        }
        guard !before.isEmpty else { return }
        sessions = updated
        do {
            try await clientProvider().cliReorderSessions(orders)
        } catch {
            var reverted = sessions
            for index in reverted.indices where before.keys.contains(reverted[index].key) {
                reverted[index].sortOrder = before[reverted[index].key] ?? nil
            }
            sessions = reverted
            throw error
        }
    }

    public func setHidden(_ keys: [CliSessionKey], _ hidden: Bool) async throws {
        var seen: Set<CliSessionKey> = []
        let unique = keys.filter { seen.insert($0).inserted }
        guard !unique.isEmpty else { return }
        var before: [CliSessionKey: Bool] = [:]
        var updated = sessions
        for index in updated.indices where seen.contains(updated[index].key) {
            before[updated[index].key] = updated[index].hidden
            updated[index].hidden = hidden
        }
        let targetKeys = unique.filter { before[$0] != nil }
        guard !targetKeys.isEmpty else { return }
        let optimisticHiddenKeys = hidden ? targetKeys.filter { before[$0] == false } : []
        for key in optimisticHiddenKeys { pendingHides[key, default: 0] += 1 }
        defer {
            for key in optimisticHiddenKeys {
                if let count = pendingHides[key], count > 1 {
                    pendingHides[key] = count - 1
                } else {
                    pendingHides[key] = nil
                }
            }
        }
        sessions = updated
        let client = clientProvider()
        do {
            try await client.cliHide(keys: targetKeys, hidden: hidden)
        } catch {
            if targetKeys.count > 1, let coreError = error as? CoreError, coreError.code == "invalid" || coreError.status == 400 {
                let failures = await withTaskGroup(of: (CliSessionKey, (any Error)?).self) { group in
                    for key in targetKeys {
                        group.addTask {
                            do {
                                try await client.cliHide(key: key, hidden: hidden)
                                return (key, nil)
                            } catch {
                                return (key, error)
                            }
                        }
                    }
                    var failed: [(CliSessionKey, any Error)] = []
                    for await (key, err) in group {
                        if let err { failed.append((key, err)) }
                    }
                    return failed
                }
                if !failures.isEmpty {
                    let failedKeys = Set(failures.map(\.0))
                    var reverted = sessions
                    for index in reverted.indices where failedKeys.contains(reverted[index].key) {
                        if let prior = before[reverted[index].key] { reverted[index].hidden = prior }
                    }
                    sessions = reverted
                    throw failures[0].1
                }
                return
            }
            var reverted = sessions
            for index in reverted.indices where before[reverted[index].key] != nil {
                if let prior = before[reverted[index].key] { reverted[index].hidden = prior }
            }
            sessions = reverted
            throw error
        }
    }

    /// Natively archives or restores a session on its computer via Core.
    public func archiveSession(_ key: CliSessionKey, archived: Bool) async throws {
        guard let index = sessions.firstIndex(where: { $0.key == key }) else { return }
        let session = sessions[index]
        if !archived && session.hidden && !session.archived {
            try await setHidden(key, false)
            return
        }
        try await clientProvider().cliArchiveSession(key: key, archived: archived)
        if let again = sessions.firstIndex(where: { $0.key == key }) {
            sessions[again].archived = archived
            if !archived { sessions[again].hidden = false }
        }
        await refresh()
    }

    /// Permanently deletes a native session on its computer via Core.
    public func deleteSession(_ key: CliSessionKey) async throws {
        try await removeFromDirectory(key, deleting: true)
    }

    /// Answers a pending request. `selection` holds the chosen labels of a question; `other` holds custom "其他" text; `always` allows such calls for the rest of the session.
    @discardableResult public func answer(_ request: CliRequest, decision: CliDecision, selection: CliRequestStore.Selection = [:], other: CliRequestStore.OtherAnswers = [:], always: Bool = false) async throws -> String? {
        let answers = decision == .allow && request.kind == .question ? CliRequestStore.answers(request.questions ?? [], selection, other: other) : nil
        return try await submitAnswer(key: request.key, id: request.id, decision: decision, answers: answers, always: always, reviewed: request)
    }

    public func freshWaitingRequest(key: CliSessionKey, id: String, now: Int) -> CliRequest? {
        guard connected, waitingConnection.updated.contains(key), let session = session(for: key),
              session.online, !isArchived(session), !isDeleted(session), workbenchMeta(for: key)?.archived != true else { return nil }
        return requests.pending(key, now: now).first { $0.id == id && $0.view.expiresAt > now }?.view
    }

    public func permissionRequest(_ key: CliSessionKey, _ id: String) -> CliRequest? {
        requests.pending(key, now: now).first { $0.id == id && $0.view.kind == .permission && $0.view.expiresAt > now }?.view
    }

    public func permissionDetail(_ key: CliSessionKey, _ id: String) -> String? {
        permissionRequest(key, id)?.permissionDetail
    }

    public func answerTeamPermission(key: CliSessionKey, id: String, decision: CliDecision) async throws {
        try await submitAnswer(key: key, id: id, decision: decision, answers: nil, always: false)
    }

    /// Per-session inline error banners for background approval submissions that definitively failed.
    public private(set) var answerErrors: [CliSessionKey: String] = [:]

    public func answerError(for key: CliSessionKey) -> String? {
        answerErrors[key]
    }

    public func clearAnswerError(_ key: CliSessionKey) {
        answerErrors.removeValue(forKey: key)
    }

    private nonisolated static func isTransientAnswerError(_ error: Error) -> Bool {
        let wrapped = CoreError.wrap(error)
        if let code = wrapped.code, ["not_found", "invalid", "conflict", "unknown", "device_offline"].contains(code) {
            return false
        }
        if wrapped.code == "busy" || wrapped.code == "timeout" || wrapped.kind == .network { return true }
        guard let status = wrapped.status else { return true }
        if (400..<500).contains(status) && status != 408 && status != 429 { return false }
        return status == 0 || status == 408 || status == 429 || status >= 500
    }

    private nonisolated static func answerFailureBannerText(_ error: Error) -> String {
        let detail = Self.answerErrorText(error)
        return detail.hasPrefix("审批") ? detail : "审批失败：\(detail)"
    }

    private nonisolated static func uncertainAnswerText(_ decision: CliDecision) -> String {
        (decision == .discuss || decision == .skip)
            ? "请求已关闭，但不确定你的说明有没有送到"
            : "审批结果未确认，请检查会话状态"
    }

    private func isRequestStillPendingOnCore(key: CliSessionKey, id: String, createdAt: Int?) async -> Bool? {
        guard let snapshot = try? await clientProvider().cliSnapshot() else { return nil }
        return snapshot.requests.contains { req in
            req.key == key && req.id == id && (createdAt == nil || req.createdAt == createdAt)
        }
    }

    @discardableResult private func submitAnswer(
        key: CliSessionKey, id: String, decision: CliDecision, answers: [String: String]?,
        always requestedAlways: Bool, reviewed: CliRequest? = nil
    ) async throws -> String? {
        let record = requests.records[key]?.first { $0.id == id }
        if reviewed?.isMessageConfirmation == true || record?.view.isMessageConfirmation == true {
            // Only the exact live card can authorize a send. A board summary or a worker shortcut cannot.
            guard let reviewed, let record, !record.closed, !record.dismissed,
                  record.view == reviewed, reviewed.expiresAt > Self.currentMs(),
                  !requestedAlways, answers == nil,
                  decision == .deny || (decision == .allow && reviewed.permissionContent.canAllow(inConversation: false)) else {
                throw CoreError(kind: .unsupported, message: "请重新核对这条会话消息")
            }
        }
        let always = requestedAlways && decision == .allow && reviewed?.offersAlways == true
        let issued = record?.view.createdAt
        clearAnswerError(key)
        touch()
        // Optimistically settle immediately so approval cards never block on the Core -> Device round trip.
        requests.markAnswered(key, id, decision, always: always, outcome: nil, optimistic: true)
        scheduleExpiry()

        let background = Task { @MainActor () -> String? in
            let retryDelaysMs: [UInt64] = [600, 1500]
            var lastError: Error?
            var hadTransient = false

            let isAlreadySettled: () -> Bool = {
                guard let rec = self.requests.records[key]?.first(where: { $0.id == id }) else { return false }
                if rec.view.createdAt != issued { return true }
                return rec.serverConfirmed
            }

            let isSameIssuance: () -> Bool = {
                self.requests.records[key]?.first(where: { $0.id == id })?.view.createdAt == issued
            }

            for attempt in 0...retryDelaysMs.count {
                if isAlreadySettled() { return "answered" }
                do {
                    let outcome = try await self.clientProvider().cliAnswer(id: id, decision: decision, answers: answers, always: always)
                    if outcome == "unknown" {
                        if isSameIssuance() {
                            if decision == .allow, id.hasPrefix("codex-ask:") {
                                self.requests.markAnswered(key, id, decision, always: always, outcome: "unknown", optimistic: false)
                            } else {
                                self.requests.resolve(key, id, by: .gone)
                            }
                            self.scheduleExpiry()
                        }
                        self.answerErrors[key] = Self.uncertainAnswerText(decision)
                        return "unknown"
                    }
                    if isSameIssuance() {
                        self.requests.markAnswered(key, id, decision, always: always, outcome: outcome, optimistic: false)
                        self.scheduleExpiry()
                    }
                    return outcome
                } catch {
                    lastError = error
                    if isAlreadySettled() { return "answered" }
                    let wrapped = CoreError.wrap(error)
                    if wrapped.code == "not_found" {
                        if attempt > 0 || hadTransient {
                            let stillPending = await self.isRequestStillPendingOnCore(key: key, id: id, createdAt: issued)
                            if stillPending == false {
                                if isSameIssuance() {
                                    self.requests.markAnswered(key, id, decision, always: always, outcome: "answered", optimistic: false)
                                    self.scheduleExpiry()
                                }
                                return "answered"
                            }
                        }
                        if isSameIssuance() {
                            self.requests.inferGone(key, id, createdAt: issued)
                            self.scheduleExpiry()
                        }
                        return nil
                    }
                    if wrapped.code == "unknown" {
                        if isSameIssuance() {
                            if decision == .allow, id.hasPrefix("codex-ask:") {
                                self.requests.markAnswered(key, id, decision, always: always, outcome: "unknown", optimistic: false)
                            } else {
                                self.requests.resolve(key, id, by: .gone)
                            }
                            self.scheduleExpiry()
                        }
                        self.answerErrors[key] = Self.uncertainAnswerText(decision)
                        return "unknown"
                    }
                    if !Self.isTransientAnswerError(error) {
                        break
                    }
                    hadTransient = true
                    if attempt < retryDelaysMs.count {
                        try? await Task.sleep(for: .milliseconds(retryDelaysMs[attempt]))
                        if isAlreadySettled() { return "answered" }
                    }
                }
            }

            if isAlreadySettled() { return "answered" }
            if hadTransient {
                let stillPending = await self.isRequestStillPendingOnCore(key: key, id: id, createdAt: issued)
                if stillPending == false {
                    if isSameIssuance() {
                        self.requests.markAnswered(key, id, decision, always: always, outcome: "answered", optimistic: false)
                        self.scheduleExpiry()
                    }
                    return "answered"
                }
            }
            if isSameIssuance() {
                self.requests.reopen(key, id, createdAt: issued)
                self.scheduleExpiry()
            }
            if let lastError {
                self.answerErrors[key] = Self.answerFailureBannerText(lastError)
            } else {
                self.answerErrors[key] = "审批失败：请重试"
            }
            return nil
        }
        return await background.value
    }

    public nonisolated static func answerErrorText(_ error: Error) -> String {
        let e = CoreError.wrap(error)
        return e.code == "not_found" ? "请求已处理或已过期" : CliErrorText.text(for: e, fallback: "操作失败")
    }

    public func fork(_ key: CliSessionKey, botId: String, itemId: String? = nil) async throws -> CliForkResult {
        try await clientProvider().cliFork(key: key, botId: botId, itemId: itemId)
    }

    public nonisolated static func forkErrorText(_ error: Error) -> String {
        let e = CoreError.wrap(error)
        return e.code == "not_found" ? "没有可交接的记录" : CliErrorText.text(for: e, fallback: "没能交接")
    }

    // MARK: Supervision

    public func loadSupervision() async {
        if let value = try? await clientProvider().cliSupervision() { supervision = value }
    }

    public func setSupervision(transientRetry: Bool? = nil, usageLimit: Bool? = nil, wakeup: Bool? = nil,
                               triage: Bool? = nil, decide: Bool? = nil, wake: Bool? = nil) async throws {
        supervision = try await clientProvider().cliSaveSupervision(transientRetry: transientRetry, usageLimit: usageLimit, wakeup: wakeup, triage: triage, decide: decide, wake: wake)
    }

    public func setAutomationPaused(_ paused: Bool) async throws {
        guard !automationPauseBusy else { return }
        automationPauseBusy = true
        defer { automationPauseBusy = false }
        let next = try await clientProvider().cliSetPaused(paused)
        pauseGeneration += 1
        automationPaused = next
    }

    // MARK: Notifications

    /// The bell. Turning it on is the caller's job after the system permission was granted.
    public func setNotifications(_ on: Bool, persist: Bool = true) {
        notificationsOn = on
        if persist {
            defaults.set(on ? "1" : "0", forKey: Self.notifyDefault)
        }
    }

    private func rememberAttentionEvent(_ eventID: String) -> Bool {
        guard notifiedAttentionEvents.insert(eventID).inserted else { return false }
        notifiedAttentionOrder.append(eventID)
        if notifiedAttentionOrder.count > 1024 {
            notifiedAttentionEvents.remove(notifiedAttentionOrder.removeFirst())
        }
        return true
    }

    /// Fail closed until Core has classified the session, including historical team members.
    public func mobileRoot(_ key: CliSessionKey) -> CliSession? {
        guard let row = session(for: key), row.mobileNotify == true, !isArchived(row),
              !isTeamWorker(row), !isSideSession(row), parentKey(of: row) == nil,
              attention(for: key)?.dispatch == nil else { return nil }
        if let meta = workbenchMeta(for: key), meta.kind != .main || meta.archived || meta.deleted { return nil }
        return row
    }

    private func isNotificationSuppressed(for key: CliSessionKey) -> Bool {
        suppressesNotification?(key) ?? isForeground()
    }

    private func evaluateNotifications() {
        let shown = displaySessions
        let pending = requests.pendingViews(now: now)
        let newRequests = CliNotify.newRequests(previous: previousRequestIds, pending: pending)
        let newlyWaiting = CliNotify.newlyWaiting(previous: previousStates, sessions: shown)
        previousRequestIds = Set(pending.map(\.id))
        previousStates = CliNotify.states(shown)
        guard notificationsOn, let notifier else { return }
        var notified = Set<CliSessionKey>()
        for request in newRequests {
            guard !isNotificationSuppressed(for: request.key) else { continue }
            #if os(iOS)
            guard mobileRoot(request.key)?.online == true, !notified.contains(request.key),
                  rememberAttentionEvent("card:" + request.id) else { continue }
            let title = CliNotify.mobileTitle(request.mobileTitle)
            let subtitle = CliNotify.mobileSubtitle(request.mobileSubtitle)
            let body: String
            if let preview = request.mobilePreview, !preview.isEmpty {
                body = preview
            } else {
                switch request.kind {
                case .secretFill: body = "请填写密钥"
                case .secretReveal: body = "允许使用密钥吗？"
                case .question: body = "有个问题等你确认"
                case .permission: body = "有一项操作待你批准"
                }
            }
            let normalizedKind: String = switch request.kind {
            case .permission: "permission"
            case .question: "question"
            case .secretFill, .secretReveal: "secret"
            }
            // Safety gate: never infer quick=true; keep Core's explicit boolean only.
            let meta = NotificationRequestMetadata(
                id: request.id,
                kind: normalizedKind,
                quick: normalizedKind == "permission" && request.quick == true ? true : nil,
                command: request.command
            )
            notifier.notify(
                title: title,
                subtitle: subtitle,
                body: body,
                key: request.key,
                kind: .request,
                details: CliNotificationDetails(stage: "needs_you", request: meta)
            )
            #else
            let title = shown.first { $0.key == request.key }.map(CliSessions.title) ?? "Agent 会话"
            let body = CliNotify.requestBody(request)
            notifier.notify(title: title, body: body, key: request.key, kind: .request)
            #endif
            notified.insert(request.key)
        }
        for session in newlyWaiting where !notified.contains(session.key) {
            guard !isNotificationSuppressed(for: session.key) else { continue }
            #if os(iOS)
            guard mobileRoot(session.key) != nil else { continue }
            let att = attention(for: session.key)
            guard att?.workerCards.isEmpty != false else { continue }
            let title = CliNotify.mobileTitle(att?.mobileTitle)
            let subtitle = CliNotify.mobileSubtitle(att?.mobileSubtitle)
            let waitingBody = att?.mobilePreview ?? "需要你确认一下"
            let attReq = att?.request.map { req in
                NotificationRequestMetadata(
                    id: req.id,
                    kind: req.kind,
                    quick: req.kind == "permission" && req.quick == true ? true : nil,
                    command: req.command,
                    hash: req.hash
                )
            }
            notifier.notify(
                title: title,
                subtitle: subtitle,
                body: waitingBody,
                key: session.key,
                kind: .waiting,
                details: CliNotificationDetails(stage: "needs_you", request: attReq)
            )
            #else
            let title = CliSessions.title(session)
            let waitingBody = "等你处理"
            notifier.notify(title: title, body: waitingBody, key: session.key, kind: .waiting)
            #endif
        }
    }

    // MARK: Stream

    private func touch() { now = Self.currentMs() }

    /// Wakes up when the next open card expires, so the list stops showing it as pending.
    private func scheduleExpiry() {
        expiryTask?.cancel()
        guard let at = requests.nextExpiry(now: now) else { return }
        let wait = max(0.05, Double(at - Self.currentMs()) / 1000)
        expiryTask = Task { [weak self] in
            try? await Task.sleep(for: .seconds(wait))
            guard !Task.isCancelled else { return }
            self?.touch()
            self?.evaluateNotifications()
            self?.scheduleExpiry()
        }
    }

    /// The terminal view of the session in front. Stream events for terminals go to it.
    public func attach(_ controller: CliTerminalController?) {
        terminal = controller
    }

    // A server may grant observe-only access in response to a control request.
    // Only an explicit choice should change the preference for the next controller.
    private func terminalModeKey(_ key: CliSessionKey) -> String {
        "nexbot.terminal.mode." + LocalContentCache.digest("\(authorizedScope ?? ""):\(key)")
    }

    public func preferredTerminalMode(for key: CliSessionKey) -> CliTermMode {
        defaults.string(forKey: terminalModeKey(key)).flatMap(CliTermMode.init(rawValue:)) ?? .control
    }

    public func setPreferredTerminalMode(_ mode: CliTermMode, for key: CliSessionKey) {
        guard authorized else { return }
        defaults.set(mode.rawValue, forKey: terminalModeKey(key))
    }

    public func makeTerminal(key: CliSessionKey, mode: CliTermMode = .observe) -> CliTerminalController? {
        guard let stream else { return nil }
        return CliTerminalController(stream: stream, key: key, connected: connected, mode: mode)
    }

    private func cancelReconnectCatchUps() {
        for task in reconnectTranscriptTasks.values { task.cancel() }
        reconnectTranscriptTasks.removeAll()
        for task in reconnectQueueTasks.values { task.cancel() }
        reconnectQueueTasks.removeAll()
    }

    private func cancelReconnectCatchUp(for key: CliSessionKey) {
        reconnectTranscriptTasks.removeValue(forKey: key)?.cancel()
        reconnectQueueTasks.removeValue(forKey: key)?.cancel()
    }

    private func armReconnectCatchUpForOpenSessions() {
        for key in subscribed.keys {
            scheduleTranscriptReconnectCatchUp(for: key)
            scheduleQueueReconnectCatchUp(for: key)
        }
    }

    private func scheduleTranscriptReconnectCatchUp(for key: CliSessionKey) {
        guard authorized, let generation = openGeneration[key] else { return }
        pendingSnapshots.insert(key)
        let linkGen = reconnectLinkGeneration
        let delay = reconnectCatchUpDelay
        reconnectTranscriptTasks.removeValue(forKey: key)?.cancel()
        reconnectTranscriptTasks[key] = Task { [weak self] in
            do { try await Task.sleep(for: delay) } catch { return }
            guard !Task.isCancelled, let self, self.authorized,
                  self.openGeneration[key] == generation,
                  self.reconnectLinkGeneration == linkGen else { return }
            self.reconnectTranscriptTasks.removeValue(forKey: key)
            if self.pendingSnapshots.contains(key) {
                await self.loadTranscript(key)
            }
        }
    }

    private func scheduleQueueReconnectCatchUp(for key: CliSessionKey) {
        guard authorized, let generation = openGeneration[key] else { return }
        let linkGen = reconnectLinkGeneration
        let queueRevBefore = queueRevision[key] ?? 0
        let delay = reconnectCatchUpDelay
        reconnectQueueTasks.removeValue(forKey: key)?.cancel()
        reconnectQueueTasks[key] = Task { [weak self] in
            do { try await Task.sleep(for: delay) } catch { return }
            guard !Task.isCancelled, let self, self.authorized,
                  self.openGeneration[key] == generation,
                  self.reconnectLinkGeneration == linkGen else { return }
            self.reconnectQueueTasks.removeValue(forKey: key)
            if (self.queueRevision[key] ?? 0) == queueRevBefore {
                _ = await self.refreshQueueAuthoritative(key)
            }
        }
    }

    func handle(_ event: CliAgentStream.Event) {
        switch event {
        case .status(let status):
            fragments.removeAll()
            listBatch = nil
            if status != .open {
                resetWaitingConnection()
                attention = nil
                suggestions.removeAll()
                cancelPrefetch()
                cancelReconnectCatchUps()
                let isUnauthorized: Bool
                if case .closed(let code) = status, code == CliAgentStream.unauthorizedCode {
                    isUnauthorized = true
                    clearBoard()
                } else {
                    isUnauthorized = false
                    pauseBoardSync()
                }
                if status == .reconnecting || isUnauthorized {
                    // Discard pre-disconnect / pre-4401 HTTP reads so late responses cannot overwrite state after reconnect or auth expiry.
                    snapshotRequest += 1
                    teamGeneration += 1
                    requestsGeneration += 1
                    reconnectLinkGeneration &+= 1
                    readingFirstPage.removeAll()
                    for key in subscribed.keys {
                        queueRevision[key, default: 0] &+= 1
                        if transcripts[key]?.loadingOlder == true {
                            transcripts[key]?.loadingOlder = false
                        }
                    }
                }
            }
            link = status
            if status == .open {
                prefetchFailures.removeAll()
                // A first HTTP request may have started before this socket opened.
                if tracksWaitingSnapshot || opened || loadError != nil {
                    let revision = streamRevision
                    Task { [weak self] in
                        guard let self, self.streamRevision == revision, self.connected else { return }
                        await self.refresh()
                    }
                }
                if opened {
                    armReconnectCatchUpForOpenSessions()
                }
                if boardVisible, boardPollTask == nil {
                    startBoardSync()
                }
                opened = true
                if hasServerList { scheduleHotPrefetch() }
            } else if case .closed(let code) = status, code == CliAgentStream.unauthorizedCode {
                onUnauthorized?()
            }
            terminal?.handle(event)
        case .output:
            terminal?.handle(event)
        case .message(let message):
            let touchesExpiry: Bool = switch message {
            case .list, .listDelta, .requests, .requestResolved: true
            default: false
            }
            switch message {
            case .requests, .requestResolved:
                touch()
            case .list, .listDelta:
                if Self.currentMs() - rawNow >= 60_000 { touch() }
            default:
                break
            }
            apply(message)
            if touchesExpiry { scheduleExpiry() }
            switch message {
            case .termOpened, .termSize, .termClosed, .error: terminal?.handle(event)
            default: break
            }
        }
    }

    private func apply(_ message: CliServerMessage) {
        switch message {
        case .queue(let queue):
            guard subscribed[queue.sessionKey] != nil else { return }
            reconnectQueueTasks.removeValue(forKey: queue.sessionKey)?.cancel()
            if queues[queue.sessionKey] != queue {
                receiveQueue(queue)
            } else {
                queueRevision[queue.sessionKey, default: 0] &+= 1
            }
        case .telemetry(let key, let telemetry):
            guard subscribed[key] != nil else { return }
            if telemetries[key] != telemetry { telemetries[key] = telemetry }
        case .suggestion:
            break // Ignore predictions from older Core versions.
        case .workbench(let rows):
            workbenchGeneration += 1
            setWorkbench(rows)
        case .team(let runs, let run):
            if let runs { setTeams(runs) }
            else if let run { mergeTeamRun(run) }
            scheduleBoardRefresh()
        case .accounts(let deviceId, let accounts):
            let previousAccounts = devices.first { $0.id == deviceId }?.accounts
            if let idx = rawCliDevices.firstIndex(where: { $0.id == deviceId }) {
                rawCliDevices[idx].accounts = accounts
                recomputeMergedDevices()
            } else if let idx = devices.firstIndex(where: { $0.id == deviceId }) {
                var copy = devices
                copy[idx].accounts = accounts
                devices = copy
            }
            let affectedEngines = Self.changedAccountEngines(previous: previousAccounts, next: accounts)
            if !affectedEngines.isEmpty {
                invalidateCatalogs(forDevice: deviceId, engines: affectedEngines)
            }
        case .auth(let flow):
            activeAuthFlows[flow.flowId] = flow
        case .listFragment(let devices, let sessions):
            // The selected session may be in a later frame; publishing the first chunk would unmount it.
            if let devices {
                generation += 1
                if tracksWaitingSnapshot { waitingConnection.startDirectory() }
                listBatch = (devices, sessions)
            } else { listBatch?.sessions.append(contentsOf: sessions) }
        case .list(let newDevices, let newSessions):
            listBatch = nil
            // Guard against an incomplete empty push wiping an already-loaded directory; verify authoritatively over HTTP.
            if newDevices.isEmpty && newSessions.isEmpty && hasServerList && !sessions.isEmpty {
                let revision = streamRevision
                Task { [weak self] in
                    guard let self, self.streamRevision == revision, self.authorized else { return }
                    await self.refresh()
                }
                return
            }
            summarySettingsRevision &+= 1
            timelineRevision &+= 1
            generation += 1
            requestsGeneration += 1
            setRawCliDevices(newDevices)
            maybeRefreshManagedDevices(for: newDevices)
            if sessions != newSessions { sessions = newSessions }
            if !suggestions.isEmpty {
                let validKeys = Set(newSessions.filter { $0.online && $0.state != .running && !$0.archived && !$0.hidden }.map(\.key))
                for key in Array(suggestions.keys) where !validKeys.contains(key) {
                    suggestions[key] = nil
                }
            }
            // Reconciliation owns removal on phones. A request push or HTTP
            // response can precede the last directory fragment.
            if tracksWaitingSnapshot { waitingConnection.finishDirectory() }
            else { requests.dropOpen() }
            loaded = true; loadError = nil
            directoryDidUpdate(fromServer: true)
            settleLaunches()
            evaluateNotifications()
        case .listDelta(let upserts, let removes, let newDevices, let settingsChanged):
            if let batch = listBatch {
                apply(.list(devices: batch.devices, sessions: batch.sessions + upserts))
                return
            }
            if settingsChanged { summarySettingsRevision &+= 1 }
            timelineRevision &+= 1
            generation += 1
            var next = sessions
            var indexByKey: [CliSessionKey: Int] = [:]
            indexByKey.reserveCapacity(next.count)
            for (idx, existing) in next.enumerated() { indexByKey[existing.key] = idx }
            var newlyOnlineOpenKeys: [CliSessionKey] = []
            for session in upserts {
                if let at = indexByKey[session.key] {
                    if subscribed[session.key] != nil, !next[at].online, session.online {
                        newlyOnlineOpenKeys.append(session.key)
                    }
                    next[at] = session
                } else {
                    indexByKey[session.key] = next.count
                    next.append(session)
                }
                if (!session.online || session.state == .running || session.archived || session.hidden), suggestions[session.key] != nil {
                    suggestions[session.key] = nil
                }
            }
            if !removes.isEmpty {
                let gone = Set(removes)
                for key in gone { discardTranscript(key, permanentlyDeleted: false) }
                next.removeAll { gone.contains($0.key) }
            }
            if sessions != next { sessions = next }
            if let newDevices {
                setRawCliDevices(newDevices)
                maybeRefreshManagedDevices(for: newDevices)
            }
            directoryDidUpdate(fromServer: true)
            settleLaunches()
            evaluateNotifications()
            for key in newlyOnlineOpenKeys {
                scheduleTranscriptReconnectCatchUp(for: key)
            }
        case .cachedItems(let key, let items, let more, let snapshot, let epoch, let view, let nextBefore):
            fragments[key] = nil
            guard authorized, let scope = authorizedScope, view == nil || view == "conversation" else { return }
            if openGeneration[key] == nil, prefetchKey == key {
                let prior = prefetchPrior.flatMap { $0.view == view ? $0 : nil }
                let cached = Dictionary(zip(prior?.marks ?? [], prior?.items ?? []), uniquingKeysWith: { _, last in last })
                let changed = Dictionary(items.map { ($0.id, $0) }, uniquingKeysWith: { _, last in last })
                let combined = snapshot.compactMap { changed[String($0.dropFirst(65))] ?? cached[$0] }
                guard combined.count == snapshot.count else { resolvePrefetch(false); return }
                let tail = StoredTail(
                    marks: snapshot,
                    items: combined,
                    epoch: epoch,
                    translationEnabled: prior?.translationEnabled,
                    translationAuto: prior?.translationAuto,
                    view: view,
                    syncedActivityAt: sessionActivity(for: key) ?? prior?.syncedActivityAt,
                    olderCursors: prior?.olderCursors
                )
                Task { await contentCache.enqueue(tail.persistable, scope: scope, key: "cli-tail:" + key) }
                resolvePrefetch(true)
                return
            }
            guard let generation = openGeneration[key] else { return }
            var t = transcript(key)
            if let epoch, epoch < t.epoch { return }
            let prior = cachedTails[key].flatMap { $0.view == view ? $0 : nil }
            let cached = Dictionary(zip(prior?.marks ?? [], prior?.items ?? []), uniquingKeysWith: { _, last in last })
            let changed = Dictionary(items.map { ($0.id, $0) }, uniquingKeysWith: { _, last in last })
            let combined = snapshot.compactMap { changed[String($0.dropFirst(65))] ?? cached[$0] }
            guard combined.count == snapshot.count else { reloadTranscript(key); return }
            pendingSnapshots.remove(key)
            reconnectTranscriptTasks.removeValue(forKey: key)?.cancel()
            t.reset(items: combined, more: more, epoch: epoch, view: view, nextBefore: nextBefore)
            t.translationEnabled = prior?.translationEnabled ?? t.translationEnabled
            t.translationAuto = prior?.translationAuto ?? t.translationAuto
            publishTranscript(t, key: key)
            let tail = StoredTail(
                marks: snapshot,
                items: combined,
                epoch: epoch,
                translationEnabled: t.translationEnabled,
                translationAuto: t.translationAuto,
                view: view,
                syncedActivityAt: sessionActivity(for: key) ?? prior?.syncedActivityAt,
                olderCursors: storedOlderCursors(for: key) ?? prior?.olderCursors
            )
            cachedTails[key] = tail
            Task {
                guard authorized, openGeneration[key] == generation else { return }
                await stream?.updateSessionKnown(key, known: snapshot)
                guard authorized, openGeneration[key] == generation else { return }
                await contentCache.enqueue(tail.persistable, scope: scope, key: "cli-tail:" + key)
                if view == nil, more, openGeneration[key] == generation { await fillEarlierTurns(key) }
                if openGeneration[key] == generation { await refreshTranslationEnabled(key) }
            }
        case .itemFragment(let key, let items, let reset, let more, let epoch, let removeIds, let view, let nextBefore):
            guard authorized, openGeneration[key] != nil || prefetchKey == key else { return }
            if reset || fragments[key] == nil { fragments[key] = ([], reset, more, epoch, [], view, nextBefore) }
            else if let nextBefore { fragments[key]?.nextBefore = nextBefore }
            fragments[key]?.items.append(contentsOf: items)
            fragments[key]?.removeIds?.append(contentsOf: removeIds ?? [])
        case .items(let key, let tail, let startsPage, let tailMore, let tailEpoch, let tailRemoveIds, let tailView, let tailNextBefore):
            guard authorized else { return }
            if openGeneration[key] == nil, prefetchKey == key {
                if startsPage { fragments[key] = nil }
                let batch = fragments.removeValue(forKey: key)
                let reset = startsPage || batch?.reset == true
                guard reset, let scope = authorizedScope else { return }
                let items = (batch?.items ?? []) + tail
                let epoch = batch?.epoch ?? tailEpoch
                let view = batch?.view ?? tailView
                guard view == nil || view == "conversation" else { resolvePrefetch(false); return }
                let suffix = CliTranscript.cachedSuffix(items)
                let prior = prefetchPrior
                let stored = StoredTail(
                    marks: Self.preservedMarks(for: suffix, prior: prior),
                    items: suffix,
                    epoch: epoch,
                    translationEnabled: prior?.translationEnabled,
                    translationAuto: prior?.translationAuto,
                    view: view,
                    syncedActivityAt: sessionActivity(for: key) ?? prior?.syncedActivityAt,
                    olderCursors: prior?.olderCursors
                )
                Task { await contentCache.enqueue(stored.persistable, scope: scope, key: "cli-tail:" + key) }
                resolvePrefetch(true)
                return
            }
            guard let generation = openGeneration[key] else { return }
            if startsPage { fragments[key] = nil }
            let batch = fragments.removeValue(forKey: key)
            let reset = startsPage || batch?.reset == true
            let items = (batch?.items ?? []) + tail
            let more = batch?.more ?? tailMore
            let epoch = batch?.epoch ?? tailEpoch
            let view = batch?.view ?? tailView
            let nextBefore = batch?.nextBefore ?? tailNextBefore
            let removeIds = (batch?.removeIds ?? []) + (tailRemoveIds ?? [])
            var t = transcript(key)
            guard view == nil || view == "conversation", (epoch ?? t.epoch) >= t.epoch else { return }
            if let tailEpoch, tailEpoch != epoch { reloadTranscript(key); return }
            if let tailView, tailView != view { reloadTranscript(key); return }
            let first = reset && pendingSnapshots.remove(key) != nil
            if reset {
                reconnectTranscriptTasks.removeValue(forKey: key)?.cancel()
                if let priorTail = cachedTails[key] {
                    let epochChanged = epoch != nil && (priorTail.epoch ?? 0) > 0 && epoch != priorTail.epoch
                    let viewChanged = priorTail.view != nil && view != nil && priorTail.view != view
                    if epochChanged || viewChanged {
                        cachedTails[key] = nil
                        Task { [weak self] in
                            guard let self, self.authorized, self.openGeneration[key] == generation else { return }
                            await self.stream?.updateSessionKnown(key, known: [])
                        }
                    }
                }
                t.reset(items: items, more: more ?? false, epoch: epoch, view: view, nextBefore: nextBefore)
            } else {
                // Never apply a compact delta to a classic tail, a preview or a different incarnation.
                if (t.loaded && t.view != view) || (view != nil && (!t.loaded || epoch != t.epoch)) {
                    reloadTranscript(key); return
                }
                let synced = CliTranscript.applyDelta(t.snapshotBase, items: items, removeIds: removeIds, epoch: epoch, more: more)
                t.epoch = synced.epoch; t.items = synced.items; t.more = synced.more
                t.loaded = true; t.error = nil
            }
            publishTranscript(t, key: key, savePage: reset)
            let prefetch = view == nil && reset && t.more
            if first || prefetch {
                Task {
                    guard authorized, openGeneration[key] == generation else { return }
                    if prefetch { await fillEarlierTurns(key) }
                    if first, openGeneration[key] == generation { await refreshTranslationEnabled(key) }
                }
            }
        case .requests(let key, let list):
            if tracksWaitingSnapshot { waitingConnection.receivedRequests(for: key) }
            requestsGeneration += 1
            let before = requests
            requests.setPending(key, list)
            evaluateNotifications()
            if requests != before {
                scheduleBoardRefresh()
            }
        case .requestResolved(let key, let id, let by):
            if tracksWaitingSnapshot { waitingConnection.receivedResolution(id) }
            requestsGeneration += 1
            let before = requests
            requests.resolve(key, id, by: by)
            onRequestResolved?(key, id)
            if requests != before {
                scheduleBoardRefresh()
            }
        case .attention(let views, let needsYou, let unread, let mobileCompletions):
            let prevSig = Self.boardAttentionSignature(of: attention)
            let next = CliAttentionSnapshot(sessions: views, needsYou: needsYou, unread: unread)
            #if os(iOS)
            let previous = attention
            let nowMs = Self.currentMs()
            for view in views {
                if view.phase == .working {
                    if workingStartedAt[view.key] == nil {
                        workingStartedAt[view.key] = view.since > 0 ? view.since : nowMs
                    }
                } else if view.phase != .done {
                    workingStartedAt.removeValue(forKey: view.key)
                }
            }
            #endif
            if attention != next { attention = next }
            #if os(iOS)
            for view in views where !view.workerCards.isEmpty {
                for card in view.workerCards {
                    guard rememberAttentionEvent("card:" + card.id), previous != nil, notificationsOn,
                          let notifier, mobileRoot(view.key) != nil,
                          !isNotificationSuppressed(for: view.key) else { continue }
                    let matchingReq = view.request?.id == card.id ? view.request : nil
                    let meta = matchingReq.map { req in
                        NotificationRequestMetadata(
                            id: req.id,
                            kind: req.kind,
                            quick: req.kind == "permission" && req.quick == true ? true : nil,
                            command: req.command,
                            hash: req.hash
                        )
                    } ?? NotificationRequestMetadata(id: card.id, kind: "permission", quick: nil, command: nil)
                    notifier.notify(
                        title: CliNotify.mobileTitle(view.mobileTitle),
                        subtitle: CliNotify.mobileSubtitle(view.mobileSubtitle),
                        body: card.preview,
                        key: view.key,
                        kind: .request,
                        details: CliNotificationDetails(stage: "needs_you", request: meta)
                    )
                }
            }
            if previous == nil {
                for view in views where view.phase == .asked || view.phase == .decide || view.phase == .error || view.phase == .done {
                    _ = rememberAttentionEvent("\(view.key):\(view.phase.rawValue):\(view.since)")
                }
                for view in mobileCompletions where view.phase == .done || view.phase == .error {
                    _ = rememberAttentionEvent("\(view.key):\(view.phase.rawValue):\(view.since)")
                }
            }
            if notificationsOn, let previous, let notifier {
                let errorReasonCues = ["未完成", "未能", "出错", "失败", "异常", "中断", "超时", "不足", "无效", "拒绝", "断开", "过期", "受限", "无法"]
                let notifyView: (CliAttentionView, Bool) -> Void = { view, checkPrevious in
                    let eventID = "\(view.key):\(view.phase.rawValue):\(view.since)"
                    if checkPrevious {
                        let old = previous.byKey[view.key]
                        guard old?.phase != view.phase || old?.since != view.since else { return }
                    }
                    guard !view.mobileSilent, let row = self.mobileRoot(view.key),
                          self.rememberAttentionEvent(eventID),
                          !self.isNotificationSuppressed(for: row.key) else { return }
                    let text: String = switch view.phase {
                    case .error: "运行出错"
                    case .asked: "有个问题等你确认"
                    case .decide: "需要你拍板"
                    default: "查看最新回复"
                    }
                    let detail = view.mobilePreview.map { preview -> String in
                        guard view.phase == .error else { return preview }
                        let hasCue = errorReasonCues.contains { preview.contains($0) }
                        return hasCue ? preview : "出错：" + preview
                    }
                    let kind: CliNotificationKind = switch view.phase {
                    case .done: .reply
                    case .asked: .question
                    case .decide: .decide
                    default: .error
                    }
                    let durationMs: Int?
                    if view.phase == .done {
                        let localStarted = self.workingStartedAt.removeValue(forKey: view.key)
                        durationMs = view.turnDurationMs ?? localStarted.map { max(0, nowMs - $0) }
                    } else {
                        durationMs = nil
                    }
                    notifier.notify(
                        title: CliNotify.mobileTitle(view.mobileTitle),
                        subtitle: CliNotify.mobileSubtitle(view.mobileSubtitle),
                        body: detail ?? text,
                        key: row.key,
                        kind: kind,
                        details: CliNotificationDetails(
                            stage: view.phase.rawValue,
                            request: nil,
                            durationMs: durationMs
                        )
                    )
                }
                for view in views where view.phase == .asked || view.phase == .decide || view.phase == .error || view.phase == .done {
                    notifyView(view, true)
                }
                for view in mobileCompletions where view.phase == .done || view.phase == .error {
                    notifyView(view, false)
                }
            }
            #endif
            if Self.boardAttentionSignature(of: next) != prevSig {
                scheduleBoardRefresh()
            }
        case .summary(_, _, let paused):
            if let paused {
                pauseGeneration += 1
                if automationPaused != paused { automationPaused = paused }
            }
        case .error(_, let req, let message):
            if req == nil, let key = message, subscribed[key] != nil, pendingSnapshots.contains(key), let generation = openGeneration[key] {
                let linkGen = reconnectLinkGeneration
                Task { [weak self] in
                    guard let self, self.authorized, self.openGeneration[key] == generation,
                          self.reconnectLinkGeneration == linkGen else { return }
                    await self.loadTranscript(key)
                }
            }
        case .pong, .termOpened, .termSize, .termClosed:
            break
        }
    }

    // MARK: Bounded durable persistence

    private nonisolated static func preservedMarks(for items: [CliItem], prior: StoredTail?) -> [String] {
        guard let prior, prior.marks.count == prior.items.count, !prior.marks.isEmpty else { return [] }
        var indexById: [String: Int] = [:]
        indexById.reserveCapacity(prior.items.count)
        for (index, item) in prior.items.enumerated() { indexById[item.id] = index }
        let mapped = items.map { item -> String in
            guard let index = indexById[item.id], prior.items[index] == item else { return "" }
            return prior.marks[index]
        }
        return mapped.contains(where: { !$0.isEmpty }) ? mapped : []
    }

    private static func olderPageKey(for key: CliSessionKey, before: String) -> String {
        var allowed = CharacterSet.alphanumerics
        allowed.insert(charactersIn: "-._~")
        let encoded = key.addingPercentEncoding(withAllowedCharacters: allowed) ?? LocalContentCache.digest(key)
        return "cli-older:\(encoded):\(before)"
    }

    private func sessionActivity(for key: CliSessionKey) -> Int? {
        sessions.first(where: { $0.key == key })?.lastActivityAt
    }

    private func storedOlderCursors(for key: CliSessionKey) -> [String]? {
        guard let cursors = olderPageCursors[key], !cursors.isEmpty else { return nil }
        return Array(cursors)
    }

    /// The `limit` most recent sessions that pass, newest first. The directory changes every few seconds on the main
    /// actor, so keep the best few in one pass instead of sorting all of it.
    static func mostRecent(_ sessions: [CliSession], limit: Int, where eligible: (CliSession) -> Bool) -> [CliSession] {
        func newer(_ lhs: CliSession, _ rhs: CliSession) -> Bool {
            if lhs.lastActivityAt != rhs.lastActivityAt { return lhs.lastActivityAt > rhs.lastActivityAt }
            return lhs.key < rhs.key
        }
        var best: [CliSession] = []
        best.reserveCapacity(limit + 1)
        for session in sessions {
            if best.count == limit, let last = best.last, !newer(session, last) { continue }
            guard eligible(session) else { continue }
            best.insert(session, at: best.firstIndex { newer(session, $0) } ?? best.endIndex)
            if best.count > limit { best.removeLast() }
        }
        return best
    }

    private func hotSessions() -> [CliSession] {
        Self.mostRecent(sessions, limit: Self.hotSessionLimit) { !$0.archived && !$0.hidden }
    }

    private func prefetchHotWindow() -> [CliSession] {
        Self.mostRecent(sessions, limit: Self.hotSessionLimit) {
            !$0.archived
                && !$0.hidden
                && subscribed[$0.key] == nil
                && !CliLaunches.isLaunchKey($0.key)
                && $0.state != .running
        }
    }

    private func restoreCachedDirectory(scope: String) async {
        guard let cached = await contentCache.load(StoredDirectory.self, scope: scope, key: Self.directoryCacheKey) else { return }
        guard authorized, authorizedScope == scope, !hasServerList, generation == 0, sessions.isEmpty else { return }
        guard !cached.devices.isEmpty || !cached.sessions.isEmpty else { return }
        // Skip legacy caches written before workbench/teams were persisted so worker
        // sessions and custom titles never flash ungrouped on the first post-upgrade open.
        guard let cachedWorkbench = cached.workbench, let cachedTeams = cached.teams else { return }
        if workbenchGeneration == 0 {
            setWorkbench(cachedWorkbench)
        }
        if teamGeneration == 0 {
            teams = cachedTeams
            teamIndex = CliTeamIndex.build(cachedTeams)
        }
        setRawCliDevices(cached.devices)
        sessions = cached.sessions
        directoryDidUpdate(fromServer: false)
    }

    private func scheduleDirectoryCacheSave() {
        guard let scope = authorizedScope else { return }
        if directorySaveDirty, let prevScope = directorySaveScope, prevScope != scope {
            flushDirtyDirectorySaveBestEffort()
        }
        directorySaveDirty = true
        directorySaveScope = scope
        // Fixed 3s throttle window so periodic 2s list deltas do not starve directory persistence.
        if directorySaveTask == nil {
            directorySaveTask = Task { [weak self] in
                try? await Task.sleep(for: .seconds(3))
                guard !Task.isCancelled, let self else { return }
                self.directorySaveTask = nil
                guard self.directorySaveDirty, self.authorized, self.authorizedScope == scope else { return }
                self.directorySaveDirty = false
                let record = StoredDirectory(devices: self.devices, sessions: self.sessions, workbench: self.workbench, teams: self.teams, savedAt: Self.currentMs())
                await self.contentCache.enqueue(record, scope: scope, key: Self.directoryCacheKey)
            }
        }
    }

    private func directoryDidUpdate(fromServer: Bool) {
        if let scope = authorizedScope {
            let protected = hotSessions().map(\.key)
            if protectedSessions?.scope != scope || protectedSessions?.keys != protected {
                protectedSessions = (scope, protected)
                Task { if await !contentCache.setProtectedSessions(scope: scope, keys: protected) { protectedSessions = nil } }
            }
            if fromServer {
                hasServerList = true
                scheduleDirectoryCacheSave()
                scheduleHotPrefetch()
            }
        }
    }

    private static let maxPrefetchFailureRetries = 2
    private static let prefetchRetryBackoffMs = 10_000

    private func scheduleHotPrefetch() {
        guard authorized, let scope = authorizedScope, hasServerList, started, connected else {
            cancelPrefetch()
            return
        }
        let hotWindow = prefetchHotWindow()
        guard !hotWindow.isEmpty else {
            cancelPrefetch()
            return
        }
        let signature = "\(scope)\n" + hotWindow.map { "\($0.key)\0\($0.lastActivityAt)" }.joined(separator: "\n")
        // Reuse an actively running prefetch task when the fixed hot window signature is unchanged.
        if prefetchTask != nil, prefetchWindowSignature == signature { return }

        let nowMs = Self.currentMs()
        var hasReadyWork = false
        var earliestRetryAt: Int?
        for session in hotWindow {
            if subscribed[session.key] != nil { continue }
            let stampKey = "\(scope)\0\(session.key)"
            if prefetchedActivity[stampKey] == session.lastActivityAt { continue }
            if let fail = prefetchFailures[stampKey], fail.activity == session.lastActivityAt {
                if fail.attempts >= Self.maxPrefetchFailureRetries { continue }
                if nowMs < fail.nextRetryAt {
                    earliestRetryAt = earliestRetryAt.map { min($0, fail.nextRetryAt) } ?? fail.nextRetryAt
                    continue
                }
            }
            hasReadyWork = true
            break
        }

        if !hasReadyWork {
            cancelActivePrefetchTaskOnly()
            if let retryAt = earliestRetryAt {
                schedulePrefetchRetry(scope: scope, until: retryAt)
            } else {
                cancelPrefetchRetry()
            }
            return
        }

        cancelActivePrefetchTaskOnly()
        cancelPrefetchRetry()
        let token = UUID()
        prefetchTaskToken = token
        prefetchWindowSignature = signature
        prefetchTask = Task { [weak self] in
            defer {
                if let self, self.prefetchTaskToken == token {
                    self.prefetchTask = nil
                    self.prefetchTaskToken = nil
                    self.prefetchWindowSignature = nil
                }
            }
            try? await Task.sleep(for: .seconds(3))
            guard !Task.isCancelled, let self, self.prefetchTaskToken == token else { return }
            let nextRetryAt = await self.runHotPrefetch(scope: scope, hotWindow: hotWindow)
            guard !Task.isCancelled, self.prefetchTaskToken == token,
                  self.authorized, self.authorizedScope == scope, self.started, self.connected else { return }
            if let nextRetryAt {
                self.schedulePrefetchRetry(scope: scope, until: nextRetryAt)
            }
        }
    }

    private func schedulePrefetchRetry(scope: String, until targetMs: Int) {
        if prefetchRetryTask != nil, let existing = prefetchRetryTargetMs, existing <= targetMs {
            return
        }
        cancelPrefetchRetry()
        prefetchRetryTargetMs = targetMs
        let waitSeconds = max(0.1, Double(targetMs - Self.currentMs()) / 1000)
        prefetchRetryTask = Task { [weak self] in
            try? await Task.sleep(for: .seconds(waitSeconds))
            guard !Task.isCancelled, let self, self.authorized, self.authorizedScope == scope, self.started, self.connected else { return }
            self.prefetchRetryTask = nil
            self.prefetchRetryTargetMs = nil
            self.scheduleHotPrefetch()
        }
    }

    private func runHotPrefetch(scope: String, hotWindow: [CliSession]) async -> Int? {
        var earliestRetryAt: Int?
        for session in hotWindow {
            guard !Task.isCancelled, authorized, authorizedScope == scope, started, connected, let activeStream = stream else { return nil }
            if subscribed[session.key] != nil { continue }
            let stampKey = "\(scope)\0\(session.key)"
            if prefetchedActivity[stampKey] == session.lastActivityAt { continue }
            let nowMs = Self.currentMs()
            if let fail = prefetchFailures[stampKey], fail.activity == session.lastActivityAt {
                if fail.attempts >= Self.maxPrefetchFailureRetries { continue }
                if nowMs < fail.nextRetryAt {
                    earliestRetryAt = earliestRetryAt.map { min($0, fail.nextRetryAt) } ?? fail.nextRetryAt
                    continue
                }
            }
            let cached = await contentCache.load(StoredTail.self, scope: scope, key: "cli-tail:" + session.key)
            guard !Task.isCancelled, authorized, authorizedScope == scope, connected, stream === activeStream else { return nil }
            if subscribed[session.key] != nil { continue }
            if let cached, !cached.items.isEmpty, (cached.syncedActivityAt ?? 0) >= session.lastActivityAt {
                prefetchedActivity[stampKey] = session.lastActivityAt
                prefetchFailures.removeValue(forKey: stampKey)
                continue
            }
            let ok = await awaitPrefetch(key: session.key, cached: cached, stream: activeStream)
            guard !Task.isCancelled else { return nil }
            if ok {
                prefetchedActivity[stampKey] = session.lastActivityAt
                prefetchFailures.removeValue(forKey: stampKey)
            } else {
                let prev = prefetchFailures[stampKey]
                let attempts = (prev?.activity == session.lastActivityAt ? prev?.attempts ?? 0 : 0) + 1
                let retryAt = Self.currentMs() + Self.prefetchRetryBackoffMs
                prefetchFailures[stampKey] = (session.lastActivityAt, attempts, retryAt)
                if attempts < Self.maxPrefetchFailureRetries {
                    earliestRetryAt = earliestRetryAt.map { min($0, retryAt) } ?? retryAt
                }
            }
            try? await Task.sleep(for: .milliseconds(400))
        }
        return earliestRetryAt
    }

    private func awaitPrefetch(key: CliSessionKey, cached: StoredTail?, stream: CliAgentStream) async -> Bool {
        guard prefetchKey == nil else { return false }
        prefetchKey = key
        prefetchPrior = cached
        prefetchResult = nil
        let known = cached?.marks.filter { !$0.isEmpty } ?? []
        await stream.subscribeSession(key, known: known)
        var outcome = false
        if !Task.isCancelled, prefetchKey == key {
            if let immediate = prefetchResult {
                outcome = immediate
            } else {
                outcome = await withTaskCancellationHandler {
                    await withCheckedContinuation { continuation in
                        if let immediate = prefetchResult {
                            continuation.resume(returning: immediate)
                            return
                        }
                        prefetchContinuation = continuation
                        prefetchTimeoutTask?.cancel()
                        prefetchTimeoutTask = Task { @MainActor [weak self] in
                            try? await Task.sleep(for: .seconds(4))
                            guard let self, self.prefetchKey == key else { return }
                            self.resolvePrefetch(false)
                        }
                    }
                } onCancel: {
                    Task { @MainActor [weak self] in
                        guard let self, self.prefetchKey == key else { return }
                        self.resolvePrefetch(false)
                    }
                }
            }
        }
        if prefetchKey == key { clearPrefetchState() }
        await stream.unsubscribeSession(key)
        return outcome
    }

    private func resolvePrefetch(_ ok: Bool) {
        prefetchTimeoutTask?.cancel()
        prefetchTimeoutTask = nil
        prefetchResult = ok
        if let continuation = prefetchContinuation {
            prefetchContinuation = nil
            continuation.resume(returning: ok)
        }
    }

    private func clearPrefetchState() {
        prefetchTimeoutTask?.cancel()
        prefetchTimeoutTask = nil
        if let activeKey = prefetchKey { fragments[activeKey] = nil }
        prefetchKey = nil
        prefetchPrior = nil
        prefetchResult = nil
        if let continuation = prefetchContinuation {
            prefetchContinuation = nil
            continuation.resume(returning: false)
        }
    }

    private func cancelActivePrefetchTaskOnly() {
        prefetchTask?.cancel()
        prefetchTask = nil
        prefetchTaskToken = nil
        prefetchWindowSignature = nil
        clearPrefetchState()
    }

    private func cancelPrefetchRetry() {
        prefetchRetryTask?.cancel()
        prefetchRetryTask = nil
        prefetchRetryTargetMs = nil
    }

    private func cancelPrefetch() {
        cancelActivePrefetchTaskOnly()
        cancelPrefetchRetry()
    }

    private static func boardAttentionSignature(of snapshot: CliAttentionSnapshot?) -> String {
        guard let snapshot else { return "" }
        return snapshot.byKey.values
            .compactMap { view -> String? in
                if let d = view.dispatch {
                    return "\(view.key)|\(view.phase.rawValue)|\(d.id)|\(d.status.rawValue)|\(d.reworkCount)|\(d.title)|\(d.question ?? "")|\(view.error ?? "")"
                }
                switch view.phase {
                case .dispatched, .decide, .needsYou:
                    return "\(view.key)|\(view.phase.rawValue)"
                case .error:
                    return "\(view.key)|\(view.phase.rawValue)|\(view.since)|\(view.error ?? "")"
                case .asked, .done, .working, .reviewing, .completed, .failed, .cancelled, .idle:
                    return nil
                }
            }
            .sorted()
            .joined(separator: "\n")
    }
}
