import Foundation
import Observation

/// Shows a local notification. The app supplies the implementation.
public protocol CliNotifying: AnyObject {
    @MainActor func notify(title: String, body: String, key: CliSessionKey)
}

/// What the Agent section shows: computers, sessions, transcripts, pending requests and the live link. One HTTP snapshot, then
/// the WebSocket keeps it current.
@MainActor @Observable
public final class CliAgentsModel {
    public struct Transcript: Sendable, Equatable {
        public var epoch = 0
        public var items: [CliItem] = []
        public var more = false
        public var loaded = false
        public var loadingOlder = false
        public var olderError: String?
        public var translationEnabled = false
        public var translationVerdicts: [String: CliTranslationVerdict] = [:]
        public var error: String?
        public init() {}

        /// A disk preview omits tools and thinking; it must not participate in page reconciliation.
        fileprivate var snapshotBase: CliTranscript.SyncState {
            loaded ? .init(epoch: epoch, items: items, more: more) : .init(epoch: 0, items: [], more: false)
        }
    }

    public static let selectedKeyDefault = "nexbot.cliSelected"
    public static let notifyDefault = "nexbot.cliNotify"

    public private(set) var devices: [CliDevice] = []
    public private(set) var summarySettingsRevision = 0
    public private(set) var timelineRevision = 0
    public private(set) var sessions: [CliSession] = []
    public private(set) var workbench: [CliWorkbenchSession] = []
    public private(set) var workbenchMeta: [CliSessionKey: CliWorkbenchMeta] = [:]
    public private(set) var teams: [CliTeamRunView] = []
    public private(set) var teamIndex: CliTeamIndex = .empty
    public private(set) var deletedKeys: Set<CliSessionKey> = []
    public private(set) var requests = CliRequestStore()
    @ObservationIgnored private var listBatch: (devices: [CliDevice], sessions: [CliSession])?
    @ObservationIgnored private var fragments: [CliSessionKey: (items: [CliItem], more: Bool?, epoch: Int?, removeIds: [String]?)] = [:]
    public private(set) var queues: [CliSessionKey: CliSessionQueue] = [:]
    /// A claim can complete between two SwiftUI renders. Keep its original position and the native
    /// user records already present before dispatch until the session subscription closes.
    public struct QueueAnchor: Sendable {
        public var entry: CliQueuedEntry
        public let priorEchoIDs: Set<String>
    }
    public private(set) var queueAnchors: [CliSessionKey: [String: QueueAnchor]] = [:]
    public private(set) var telemetries: [CliSessionKey: CliSessionTelemetry] = [:]
    public private(set) var transcripts: [CliSessionKey: Transcript] = [:]
    @ObservationIgnored private var closedTranscripts: [CliSessionKey: Date] = [:]
    public private(set) var supervision: CliSupervision?
    /// New sessions being started, newest first.
    public private(set) var launches: [CliLaunch] = []
    /// The first message of a session started here, until its transcript holds it.
    public private(set) var echoes: [CliSessionKey: CliLaunchEcho] = [:]
    /// The launch key each started session was shown under, so what was typed there can follow it.
    public private(set) var launchedFrom: [CliSessionKey: CliSessionKey] = [:]
    public private(set) var link: CliAgentStream.Status = .idle
    /// Incremented whenever a new `CliAgentStream` is created so mounted terminal controllers rebind cleanly.
    public private(set) var streamRevision = 0
    /// A first list has arrived.
    public private(set) var loaded = false
    public private(set) var loadError: String?
    /// Epoch milliseconds, refreshed on every change and when a card expires.
    public private(set) var now: Int = CliAgentsModel.currentMs()

    public var showHidden = false
    public private(set) var selectedKey: CliSessionKey?
    /// One-shot navigation request (e.g. tapping a local notification on iOS) consumed by `AgentSessionsView`.
    public var pendingNavigationKey: CliSessionKey?
    public private(set) var notificationsOn: Bool
    public var notifier: (any CliNotifying)?
    /// Called when the WebSocket closes with 4401 (unauthorized/expired session).
    public var onUnauthorized: (@MainActor () -> Void)?
    /// True while the app is in front; notifications are only for when it is not.
    public var isForeground: @MainActor () -> Bool = { true }

    @ObservationIgnored private let clientProvider: @MainActor () -> CoreClient
    @ObservationIgnored private let defaults: UserDefaults
    @ObservationIgnored public private(set) var stream: CliAgentStream?
    @ObservationIgnored private var eventTask: Task<Void, Never>?
    @ObservationIgnored private var expiryTask: Task<Void, Never>?
    @ObservationIgnored private var idleTask: Task<Void, Never>?
    @ObservationIgnored private var generation = 0
    @ObservationIgnored private var workbenchGeneration = 0
    @ObservationIgnored private var teamGeneration = 0
    @ObservationIgnored private var snapshotRequest = 0
    @ObservationIgnored private var started = false
    @ObservationIgnored private var opened = false
    @ObservationIgnored private var previousStates: [CliSessionKey: CliSessionState]?
    @ObservationIgnored private var previousRequestIds: Set<String>?
    @ObservationIgnored private var subscribed: [CliSessionKey: Int] = [:]
    private struct StoredTail: Codable, Sendable {
        var marks: [String]
        var items: [CliItem]
        var epoch: Int?
        var translationEnabled: Bool?

        var persistable: StoredTail {
            let saved = items.indices.filter { items[$0].kind != .tool && items[$0].kind != .thinking }
            return StoredTail(marks: marks.count == items.count ? saved.map { marks[$0] } : [],
                              items: saved.map { items[$0] }, epoch: epoch, translationEnabled: translationEnabled)
        }
    }
    @ObservationIgnored private var cachedTails: [CliSessionKey: StoredTail] = [:]
    @ObservationIgnored private var openGeneration: [CliSessionKey: UUID] = [:]
    @ObservationIgnored private var pendingSnapshots = Set<CliSessionKey>()
    @ObservationIgnored private var readingFirstPage = Set<CliSessionKey>()
    @ObservationIgnored var contentCache = LocalContentCache.shared
    @ObservationIgnored private let cacheScope: @MainActor () -> String?
    @ObservationIgnored private var authorizedScope: String?
    @ObservationIgnored private var awaitingCacheAuthorization = false
    @ObservationIgnored private var terminal: CliTerminalController?
    @ObservationIgnored private let streamFactory: (@MainActor (CliAgentsModel) -> CliAgentStream)?
    @ObservationIgnored private var launchTasks: [String: Task<Void, Never>] = [:]
    @ObservationIgnored private var catalogs: [String: (at: Int, catalog: CliModelCatalog)] = [:]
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
    }

    public var currentClient: CoreClient { clientProvider() }

    nonisolated static func currentMs() -> Int { Int(Date().timeIntervalSince1970 * 1000) }

    // MARK: Derived

    /// Sessions as shown: one that holds a pending request reads as waiting. Sessions being started come first; a started
    /// one keeps its placeholder until its first message is out.
    public var displaySessions: [CliSession] {
        let counts = pendingCounts
        let starting = Set(launches.compactMap(\.target))
        return launches.map(CliLaunches.row) + sessions.filter { !starting.contains($0.key) }.map { CliSessions.asked($0, pending: counts[$0.key] ?? 0) }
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
        workbench = rows
        let byId = Dictionary(rows.map { ($0.id, $0) }, uniquingKeysWith: { _, latest in latest })
        var map: [CliSessionKey: CliWorkbenchMeta] = [:]
        for row in rows {
            guard let key = row.sessionKey, !key.isEmpty else { continue }
            if row.deleted, workbenchMeta[key]?.deleted != true, !deletedKeys.contains(key) { discardTranscript(key) }
            let parentKey = row.parentId.flatMap { byId[$0]?.sessionKey }
            map[key] = CliWorkbenchMeta(id: row.id, version: row.version, title: row.title, parent: parentKey, kind: row.kind, archived: row.archived, deleted: row.deleted)
        }
        workbenchMeta = map
    }

    public func displayTitle(for session: CliSession) -> String {
        if let custom = workbenchMeta[session.key]?.title {
            let trimmed = CliTranscript.summarizeUserMessage(custom).trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty { return trimmed }
        }
        if let workerTitle = teamIndex.workerBySession[session.key]?.worker.title, !workerTitle.isEmpty {
            return workerTitle
        }
        return CliSessions.title(session)
    }
    public func isDeleted(_ session: CliSession) -> Bool {
        deletedKeys.contains(session.key) || workbenchMeta[session.key]?.deleted == true
    }
    public func isArchived(_ session: CliSession) -> Bool {
        if session.archived || session.hidden { return true }
        if device(session.deviceId)?.cliAgents?.features.contains("sessionManage") == true { return false }
        return workbenchMeta[session.key]?.archived == true
    }
    public func isSideSession(_ session: CliSession) -> Bool {
        (workbenchMeta[session.key]?.kind == .side) || (session.nativeSideParentKey != nil)
    }
    public func isTeamWorker(_ session: CliSession) -> Bool {
        workbenchMeta[session.key]?.kind == .worker || teamIndex.workerBySession[session.key] != nil
    }
    public func parentKey(of session: CliSession) -> CliSessionKey? {
        if let wbParent = workbenchMeta[session.key]?.parent, !wbParent.isEmpty { return wbParent }
        if let leadKey = teamIndex.workerBySession[session.key]?.run.leadKey, !leadKey.isEmpty { return leadKey }
        return session.nativeForkParentKey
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
    public var allGroups: [CliDeviceGroup] { CliSessions.group(devices: devices, sessions: displaySessions, showHidden: true) }
    public var groups: [CliDeviceGroup] { CliSessions.group(devices: devices, sessions: displaySessions, showHidden: showHidden) }
    public var hiddenCount: Int { CliSessions.hiddenCount(sessions) }
    public var waitingCount: Int {
        let visible = sessions.filter { !isDeleted($0) && !isArchived($0) && !isSideSession($0) }
        return CliSessions.waitingCount(visible, asked: Set(pendingCounts.keys))
    }
    public var selected: CliSession? { selectedKey.flatMap { key in displaySessions.first { $0.key == key && !isDeleted($0) } } }
    public func device(_ id: String) -> CliDevice? { devices.first { $0.id == id } }
    /// The cards of a session: open ones and the ones closed lately, oldest first.
    public func cards(_ key: CliSessionKey) -> [CliRequestRecord] { requests.records[key] ?? [] }
    /// What sits above the box: open cards, and handled ones for a moment.
    public func shownCards(_ key: CliSessionKey) -> [CliRequestRecord] { requests.shown(key, now: now) }
    public func cardState(_ record: CliRequestRecord) -> CliCardState { CliRequestStore.state(of: record, now: now) }
    public func transcript(_ key: CliSessionKey) -> Transcript {
        if let transcript = transcripts[key] { return transcript }
        // A session being started has nothing to load yet: its first message is its echo.
        var empty = Transcript()
        empty.loaded = CliLaunches.isLaunchKey(key)
        return empty
    }
    public var connected: Bool { link == .open }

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
        let stream = streamFactory?(self) ?? CliAgentStream(requestProvider: { [weak self] in await self?.streamRequest() })
        self.stream = stream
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

    private func disconnect() {
        started = false
        idleTask?.cancel(); idleTask = nil
        eventTask?.cancel(); eventTask = nil
        expiryTask?.cancel(); expiryTask = nil
        snapshotRequest += 1
        teamGeneration += 1
        openGeneration.removeAll()
        pendingSnapshots.removeAll()
        readingFirstPage.removeAll()
        listBatch = nil
        fragments.removeAll()
        cachedTails.removeAll()
        for key in subscribed.keys where transcripts[key]?.loadingOlder == true { transcripts[key]?.loadingOlder = false }
        terminal?.handle(.status(.idle))
        terminal = nil
        if let stream { Task { await stream.stop() } }
        stream = nil
        link = .idle
    }

    public func stop() {
        subscribed.removeAll()
        clearWorkspace()
    }

    private func clearWorkspace() {
        disconnect()
        closedTranscripts.removeAll()
        transcripts.removeAll()
        devices = []; sessions = []; loaded = false; loadError = nil
        requests = CliRequestStore(); queues.removeAll(); queueAnchors.removeAll(); telemetries.removeAll()
        previousRequestIds = nil; previousStates = nil
        deletedKeys.removeAll(); setWorkbench([]); setTeams([])
        for task in launchTasks.values { task.cancel() }
        launchTasks.removeAll(); launches.removeAll(); launchedFrom.removeAll(); echoes.removeAll()
        catalogs.removeAll(); supervision = nil
    }

    /// The token changed or the app came back: connect again now.
    /// Pass `force: true` when credentials rotated so an already-open WebSocket is immediately replaced
    /// with the fresh token while preserving all list and session subscriptions.
    public func reconnect(force: Bool = false) {
        guard let stream else { start(); return }
        Task {
            let status = await stream.currentStatus()
            guard authorized, self.stream === stream else { return }
            if case .closed = status { await stream.reconnectNow(force: true) }
            else { await stream.reconnectNow(force: force) }
        }
    }

    private func streamRequest() -> URLRequest? { clientProvider().cliStreamRequest() }

    /// Loads the snapshot over HTTP. Native list is ignored if a newer WS list arrived while in flight,
    /// while the workbench tree uses its own independent generation so WS `list` never drops workbench metadata.
    public func refresh() async {
        guard authorized else { return }
        snapshotRequest += 1
        let request = snapshotRequest, mine = generation, wbMine = workbenchGeneration, teamMine = teamGeneration
        do {
            let snapshot = try await clientProvider().cliSnapshot()
            guard authorized, request == snapshotRequest else { return }
            let deleted = Set(snapshot.deletedKeys)
            for key in deleted.subtracting(deletedKeys) { discardTranscript(key) }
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
            guard mine == generation else { return }
            touch()
            if devices != snapshot.devices { devices = snapshot.devices }
            if sessions != snapshot.sessions { sessions = snapshot.sessions }
            requests.mergePending(snapshot.requests)
            loaded = true; loadError = nil
            settleLaunches()
            evaluateNotifications()
            scheduleExpiry()
        } catch {
            guard authorized, request == snapshotRequest, mine == generation, !loaded else { return }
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
    }

    private func mergeTeamRun(_ updated: CliTeamRunView) {
        var next = teams
        if let idx = next.firstIndex(where: { $0.id == updated.id }) {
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

    public func refreshWorkbench() async { await refresh() }

    // MARK: Selection and subscriptions

    public func select(_ key: CliSessionKey?) {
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
        if resume { start() }
    }

    public func openSession(_ key: CliSessionKey) {
        guard !CliLaunches.isLaunchKey(key), !deletedKeys.contains(key), workbenchMeta[key]?.deleted != true else { return }
        if let closed = closedTranscripts.removeValue(forKey: key), Date().timeIntervalSince(closed) >= 300 { transcripts[key] = nil }
        subscribed[key, default: 0] += 1
        if subscribed[key] == 1 { beginSubscription(key) }
    }

    private func beginSubscription(_ key: CliSessionKey) {
        guard let openingStream = stream, authorized else { return }
        let scope = authorizedScope, generation = UUID()
        openGeneration[key] = generation
        pendingSnapshots.insert(key)
        Task {
            let cached = if let scope {
                await contentCache.load(StoredTail.self, scope: scope, key: "cli-tail:" + key)
            } else { nil as StoredTail? }
            guard openGeneration[key] == generation, authorized, stream === openingStream else { return }
            cachedTails[key] = cached
            if let cached, !cached.items.isEmpty, transcripts[key] == nil {
                var preview = Transcript()
                preview.items = cached.items
                preview.translationEnabled = cached.translationEnabled ?? false
                transcripts[key] = preview
            }
            await openingStream.subscribeSession(key, known: scope == nil ? nil : cached?.marks ?? [])
            guard openGeneration[key] == generation, authorized else { return }
            if !connected { Task { await loadRequests(key, generation: generation) } }
            // A warm transcript is readable, but not proof that this subscription received its first page.
            if cached != nil || transcript(key).loaded { try? await Task.sleep(for: .milliseconds(1200)) }
            if openGeneration[key] == generation, pendingSnapshots.contains(key) { await loadTranscript(key) }
        }
    }

    private func discardTranscript(_ key: CliSessionKey) {
        if subscribed.removeValue(forKey: key) != nil, let stream { Task { await stream.unsubscribeSession(key) } }
        openGeneration[key] = nil
        pendingSnapshots.remove(key)
        readingFirstPage.remove(key)
        closedTranscripts[key] = nil
        cachedTails[key] = nil
        transcripts[key] = nil
        fragments[key] = nil
        queues[key] = nil
        queueAnchors[key] = nil
        telemetries[key] = nil
        if let scope = authorizedScope { Task { await contentCache.remove(scope: scope, key: "cli-tail:" + key) } }
    }

    public func closeSession(_ key: CliSessionKey) {
        guard !CliLaunches.isLaunchKey(key) else { return }
        guard let count = subscribed[key] else { return }
        if count <= 1 {
            subscribed[key] = nil
            openGeneration[key] = nil
            pendingSnapshots.remove(key)
            readingFirstPage.remove(key)
            let prior = cachedTails.removeValue(forKey: key)
            if var cached = transcripts[key], cached.loaded {
                cached.loadingOlder = false
                cached.olderError = nil
                if cached.items.count > 200 {
                    cached.items = Array(cached.items.suffix(200))
                    let kept = Set(cached.items.map(\.id))
                    cached.translationVerdicts = cached.translationVerdicts.filter { kept.contains($0.key) }
                    cached.more = true
                }
                if authorized, let scope = authorizedScope {
                    // Keep the last live deltas, but never attach server marks to unverified item versions.
                    let hasCurrentTail = prior.map { !$0.items.isEmpty && cached.items.suffix($0.items.count).elementsEqual($0.items) } ?? false
                    if !hasCurrentTail {
                        let tail = StoredTail(marks: [], items: cached.items, epoch: cached.epoch, translationEnabled: cached.translationEnabled)
                        Task {
                            guard authorized, scope == authorizedScope, closedTranscripts[key] != nil else { return }
                            await contentCache.enqueue(tail.persistable, scope: scope, key: "cli-tail:" + key)
                        }
                    }
                }
                transcripts[key] = cached
                closedTranscripts[key] = Date()
                if closedTranscripts.count > 8, let oldest = closedTranscripts.min(by: { $0.value < $1.value })?.key {
                    closedTranscripts.removeValue(forKey: oldest)
                    transcripts.removeValue(forKey: oldest)
                }
            } else { transcripts[key] = nil }
            queues[key] = nil
            queueAnchors[key] = nil
            fragments[key] = nil
            telemetries[key] = nil
            if let stream { Task { await stream.unsubscribeSession(key) } }
        } else { subscribed[key] = count - 1 }
    }

    private func loadTranscript(_ key: CliSessionKey) async {
        guard authorized, let generation = openGeneration[key], readingFirstPage.insert(key).inserted else { return }
        defer { if openGeneration[key] == generation { readingFirstPage.remove(key) } }
        do {
            let page = try await clientProvider().cliItems(key: key)
            guard authorized, openGeneration[key] == generation else { return }
            var t = transcript(key)
            // A reset that arrived while the HTTP read was in flight is newer, even at the same epoch.
            if pendingSnapshots.remove(key) != nil {
                let synced = CliTranscript.applySnapshot(
                    t.snapshotBase,
                    items: page.items,
                    more: page.more,
                    epoch: page.epoch
                )
                t.epoch = synced.epoch
                t.items = synced.items
                t.more = synced.more
                t.loaded = true
            }
            t.translationEnabled = page.translationEnabled
            if !page.translationVerdicts.isEmpty {
                t.translationVerdicts.merge(page.translationVerdicts) { _, newest in newest }
            }
            t.error = nil
            if transcripts[key] != t { transcripts[key] = t }
            await fillEarlierTurns(key)
        } catch {
            guard authorized, openGeneration[key] == generation else { return }
            var t = transcript(key)
            if !t.loaded { t.error = CliErrorText.text(for: error, fallback: "读取失败") }
            transcripts[key] = t
        }
    }

    private func loadRequests(_ key: CliSessionKey, generation: UUID) async {
        guard authorized, openGeneration[key] == generation, !connected,
              let list = try? await clientProvider().cliRequests(key: key),
              authorized, openGeneration[key] == generation, !connected else { return }
        touch()
        requests.mergePending(list)
        evaluateNotifications()
        scheduleExpiry()
    }

    public func reloadTranscript(_ key: CliSessionKey) {
        guard let generation = openGeneration[key], authorized else { return }
        pendingSnapshots.insert(key)
        transcripts[key]?.error = nil
        Task { if openGeneration[key] == generation { await loadTranscript(key) } }
    }

    /// A page is 40 items, which one busy turn can fill: earlier pages load until a few turns are in view.
    func fillEarlierTurns(_ key: CliSessionKey) async {
        guard let generation = openGeneration[key] else { return }
        for _ in 0..<6 {
            let t = transcript(key)
            guard authorized, openGeneration[key] == generation, t.loaded, !t.loadingOlder, t.more, t.error == nil, t.olderError == nil, CliTranscript.userTurns(t.items) < 3 else { return }
            await loadOlder(key)
        }
    }

    public func loadOlder(_ key: CliSessionKey) async {
        var t = transcript(key)
        guard authorized, let generation = openGeneration[key], t.loaded, t.more, !t.loadingOlder, let first = t.items.first else { return }
        t.loadingOlder = true
        t.olderError = nil
        transcripts[key] = t
        defer {
            if openGeneration[key] == generation {
                transcripts[key]?.loadingOlder = false
            }
        }
        do {
            let page = try await clientProvider().cliItems(key: key, before: first.id)
            guard authorized, openGeneration[key] == generation else { return }
            var next = transcript(key)
            guard next.epoch == t.epoch, next.items.first?.id == first.id else { return }
            let merged = CliTranscript.prepend(next.items, page.items)
            if page.more && merged.count == next.items.count {
                transcripts[key]?.olderError = "历史游标未前进，请重试"
                return
            }
            next.items = merged
            next.more = page.more
            if !page.translationVerdicts.isEmpty {
                next.translationVerdicts.merge(page.translationVerdicts) { _, newest in newest }
            }
            transcripts[key] = next
        } catch {
            guard openGeneration[key] == generation, subscribed[key] != nil, transcript(key).items.first?.id == first.id else { return }
            transcripts[key]?.olderError = CliErrorText.text(for: error, fallback: "更早的记录读取失败")
        }
    }

    // MARK: Actions (each throws a CoreError; `CliErrorText.text(for:)` is the line to show)

    @discardableResult public func send(_ key: CliSessionKey, text: String, revisesMessageId: String? = nil) async throws -> CliSendResult? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        guard trimmed.utf8.count <= CoreClient.cliMaxSendBytes else { throw CoreError(kind: .http, message: CliErrorText.byCode["too_large"] ?? "内容太长", status: 400, code: "too_large") }
        return try await clientProvider().cliSend(key: key, text: trimmed, revisesMessageId: revisesMessageId)
    }

    public func steer(_ key: CliSessionKey, text: String, questionId: String? = nil, interruptWaiting: Bool = false) async throws -> String? {
        try await clientProvider().cliSteer(key: key, text: text, questionId: questionId, interruptWaiting: interruptWaiting)
    }

    private func receiveQueue(_ queue: CliSessionQueue) {
        let key = queue.sessionKey
        let previous = queues[key]?.entries ?? []
        let waiting = Set(previous.filter { $0.status == "pending" || $0.status == "claimed" }.map(\.id))
        var anchors = queueAnchors[key] ?? [:]
        for entry in queue.entries {
            switch entry.status {
            case "claimed", "sent", "confirmed", "uncertain":
                guard entry.delivery != "send", entry.delivery != "steer" else { continue }
                if var anchor = anchors[entry.id] {
                    anchor.entry = entry
                    anchors[entry.id] = anchor
                } else if waiting.contains(entry.id) || entry.status == "claimed" || entry.status == "uncertain" {
                    // A new claim follows the pending snapshot before the harness accepts the text.
                    let text = CliQueuedEntry.echoText(entry.text)
                    let prior = entry.status == "claimed" && waiting.contains(entry.id) ? transcript(key).items.filter {
                        $0.kind == .user && CliQueuedEntry.echoText($0.text) == text
                    }.map(\.id) : []
                    anchors[entry.id] = QueueAnchor(entry: entry, priorEchoIDs: Set(prior))
                }
            default:
                // A rejected steer can return the entry to pending. A subsequent withdrawal is final.
                anchors[entry.id] = nil
            }
        }
        queueAnchors[key] = anchors
        queues[key] = queue
    }

    public func editQueued(_ entry: CliQueuedEntry, text: String) async throws {
        try await clientProvider().cliEditQueued(entry, text: text)
    }

    public func withdrawQueued(_ entry: CliQueuedEntry) async throws {
        try await clientProvider().cliWithdrawQueued(entry)
    }

    public func steerQueued(_ entry: CliQueuedEntry, questionId: String?, interruptWaiting: Bool) async throws -> CliQueuedEntry {
        try await clientProvider().cliSteerQueued(entry, questionId: questionId, interruptWaiting: interruptWaiting)
    }

    public func resumeQueue(_ key: CliSessionKey) async throws {
        try await clientProvider().cliResumeQueue(key: key)
    }

    @discardableResult public func enqueue(_ key: CliSessionKey, text: String, clientMessageId: UUID = UUID()) async throws -> CliSendResult {
        try await clientProvider().cliEnqueue(key: key, text: text, clientMessageId: clientMessageId)
    }

    public func imageMessage(_ key: CliSessionKey, text: String, images: [CliImageUpload]) async throws -> String {
        guard images.count <= ChatAttachment.maxCount else {
            throw CoreError(kind: .http, message: images.contains(where: \.isVideo) ? "最多添加 5 个图片或视频" : "最多添加 5 张图片", status: 400)
        }
        let caption = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !images.isEmpty else { return caption }
        let client = clientProvider()
        let links = try await withThrowingTaskGroup(of: (Int, String).self) { group in
            for (index, image) in images.enumerated() {
                group.addTask { (index, try await client.cliUploadImage(key: key, image: image)) }
            }
            var ordered = Array(repeating: "", count: images.count)
            for try await (index, link) in group { ordered[index] = link }
            return ordered
        }
        return ([caption] + links).filter { !$0.isEmpty }.joined(separator: "\n\n")
    }

    public func downloadImage(_ path: String) async throws -> Data {
        try await clientProvider().cliDownloadImage(path, workspaceID: cacheScope())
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

    public func applyTranslationEnabled(_ enabled: Bool) {
        guard authorized else { return }
        let scope = authorizedScope
        for key in transcripts.keys {
            if transcripts[key]?.translationEnabled != enabled {
                transcripts[key]?.translationEnabled = enabled
            }
        }
        for (key, var tail) in cachedTails {
            tail.translationEnabled = enabled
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
        let enabled = settings.version > 0 && settings.available
        if transcripts[key]?.translationEnabled != enabled {
            transcripts[key]?.translationEnabled = enabled
        }
        if var tail = cachedTails[key], tail.translationEnabled != enabled {
            tail.translationEnabled = enabled
            cachedTails[key] = tail
            if let scope = cacheScope() {
                let persistable = tail.persistable
                Task {
                    guard authorized, authorizedScope == scope, openGeneration[key] != nil else { return }
                    await contentCache.enqueue(persistable, scope: scope, key: "cli-tail:" + key)
                }
            }
        }
    }

    public func translateReplyOutcome(_ key: CliSessionKey, item: CliItem, manual: Bool = false, settled: Bool = false) async throws -> CliTranslationResponse {
        let scope = cacheScope()
        let cacheKey = "translation:zh:v2:" + key + ":" + item.id + ":" + LocalContentCache.digest(item.text)
        if let scope, let cached = await contentCache.load(CliTranslationResponse.self, scope: scope, key: cacheKey), scope == cacheScope() {
            if let text = cached.translation, !text.isEmpty, text != item.text { return cached }
            if !manual, let verdict = cached.verdict, verdict == "chinese" || verdict == "non_chinese" { return cached }
        }
        try Task.checkCancellation()
        let outcome = try await clientProvider().cliTranslateReplyOutcome(key: key, itemId: item.id, source: item.text, manual: manual, settled: settled)
        if let scope, scope == cacheScope() {
            let hasTranslation = outcome.translation.map { !$0.isEmpty && $0 != item.text } == true
            if hasTranslation || (!manual && outcome.verdict != nil) {
                Task { await contentCache.enqueue(outcome, scope: scope, key: cacheKey) }
            }
        }
        if let verdict = outcome.verdict, let offerManual = outcome.offerManual {
            transcripts[key]?.translationVerdicts[item.id] = CliTranslationVerdict(
                verdict: verdict,
                offerManual: offerManual,
                decidedBy: outcome.decidedBy
            )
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
        let next = try await clientProvider().cliContinue(key: key, effort: effort, model: model, permissions: permissions)
        await refresh()
        if selectedKey == key { select(next) }
        return next
    }

    // MARK: New sessions

    /// Shows a new session at once and starts it in the background: the CLI (in a new worktree when `branch` is set), then the
    /// first message. The placeholder is selected; the real session takes its place once it is listed.
    @discardableResult
    public func launch(_ request: CliLaunchRequest) -> CliSessionKey {
        let entry = CliLaunches.make(request, now: Self.currentMs())
        launches.insert(entry, at: 0)
        let preview = CliLaunches.messagePreview(request.message, images: request.images)
        let localImages = request.images.filter { !$0.isVideo }
        if !preview.isEmpty || !localImages.isEmpty { echoes[entry.key] = CliLaunchEcho(text: preview, localImages: localImages) }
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
                                                              branchCreate: request.switchCreate ? true : nil, worktreeBaseBranch: request.baseBranch, worktreeName: request.worktreeName)
                try Task.checkCancellation()
                target = key
                updateLaunch(id) { $0.target = key }
                await refresh()
            }
            try Task.checkCancellation()
            let text = request.message.trimmingCharacters(in: .whitespacesAndNewlines)
            if let target, !text.isEmpty || !request.images.isEmpty {
                updateLaunch(id) { $0.phase = .sending }
                echoes[target] = CliLaunchEcho(text: CliLaunches.messagePreview(text, images: request.images),
                                               localImages: request.images.filter { !$0.isVideo })
                var outgoing = entry.preparedMessage
                var tries = 0
                var promptWaits = 0
                while true {
                    do {
                        if outgoing == nil {
                            outgoing = try await imageMessage(target, text: text, images: request.images)
                            updateLaunch(id) { $0.preparedMessage = outgoing }
                        }
                        try Task.checkCancellation()
                        echoes[target] = CliLaunchEcho(text: outgoing ?? text)
                        let receipt = try await clientProvider().cliSendFirst(key: target, text: outgoing ?? text, launchID: sendId)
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
            if let target = entry.target { launchedFrom[target] = entry.key }
        }
        if let moved = done.first(where: { $0.key == selectedKey }) { select(moved.target) }
    }

    /// The sub-folders of a folder on a computer ("" for its drives and home folder). An executor without `dirs` lists nothing and
    /// takes a typed path as it is.
    public func dirs(deviceId: String, path: String) async throws -> CliDirListing {
        guard device(deviceId)?.cliAgents?.features.contains("dirs") == true else {
            return CliDirListing(path: path, parent: path.isEmpty ? nil : CliPaths.parent(path), exists: true, entries: [])
        }
        return try await clientProvider().cliDirs(deviceId: deviceId, path: path)
    }

    /// Local Git branches of a folder on a computer, or nil when the executor does not support branch listing or fails.
    /// Has the computer look for its CLIs again; its row is replaced at once (the pushed list brings the same) and its
    /// model lists are read afresh, so a CLI installed since it connected can start a session without a reconnect.
    public func probe(deviceId: String) async throws {
        let device = try await clientProvider().cliProbe(deviceId: deviceId)
        catalogs = catalogs.filter { !$0.key.hasPrefix("\(deviceId)\n") }
        if let device, let index = devices.firstIndex(where: { $0.id == device.id }) { devices[index] = device }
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
        return catalog.skills
    }

    /// The rows of the CLI's own `/model` picker on a computer: read from it when its executor can list them (once a minute),
    /// else the built-in suggestions.
    public func models(deviceId: String, engine: CliEngine) async -> CliModelCatalog {
        let fallback = CliModelCatalog(models: CliLaunches.fallbackModels[engine] ?? [])
        guard device(deviceId)?.cliAgents?.features.contains("models") == true else { return fallback }
        let id = "\(deviceId)\n\(engine.rawValue)"
        if let cached = catalogs[id], Self.currentMs() - cached.at < 60_000 { return cached.catalog }
        guard let catalog = try? await clientProvider().cliModels(deviceId: deviceId, engine: engine) else { return fallback }
        catalogs[id] = (Self.currentMs(), catalog)
        return catalog
    }

    public func searchSessions(_ query: String) async throws -> [CliSearchHit] {
        try await clientProvider().cliSearch(query: query)
    }

    // MARK: Workbench mutations, Git & Notes

    public func sendIdempotent(_ key: CliSessionKey, text: String, clientMessageId: String, requestId: String) async throws -> CliSendResult {
        try await clientProvider().cliSendIdempotent(key: key, text: text, clientMessageId: clientMessageId, requestId: requestId)
    }

    public func renameWorkbenchSession(_ session: CliSession, title: String, expectedId: String? = nil, expectedVersion: Int? = nil) async throws {
        let row = workbenchMeta[session.key]
        let id = expectedId ?? row?.id
        let ver = expectedVersion ?? row?.version
        try await clientProvider().cliRenameWorkbenchSession(id: id, expectedVersion: ver, key: id == nil ? session.key : nil, title: title)
        await refresh()
    }

    public func archiveWorkbenchSession(_ session: CliSession, archived: Bool) async throws {
        // Legacy hidden-only session (not natively archived and not workbench-archived): restore directly via cliHide
        // so it works even when the device is offline or lacks `sessionManage`.
        let wbArchived = workbenchMeta[session.key]?.archived == true
        if !archived && session.hidden && !session.archived && !wbArchived {
            try await clientProvider().cliHide(key: session.key, hidden: false)
            await refresh()
            return
        }
        let row = workbenchMeta[session.key]
        do {
            try await clientProvider().cliArchiveWorkbenchSession(id: row?.id, expectedVersion: row?.version, key: session.key, archived: archived)
            if !archived && session.hidden {
                try await clientProvider().cliHide(key: session.key, hidden: false)
            }
        } catch {
            await refresh()
            throw error
        }
        await refresh()
    }

    public func deleteWorkbenchSession(_ session: CliSession, expectedId: String? = nil, expectedVersion: Int? = nil) async throws {
        let row = workbenchMeta[session.key]
        let id = expectedId ?? row?.id
        let ver = expectedVersion ?? row?.version
        try await clientProvider().cliDeleteWorkbenchSession(id: id, expectedVersion: ver, key: id == nil ? session.key : nil)
        deletedKeys.insert(session.key)
        discardTranscript(session.key)
        if selectedKey == session.key { select(nil) }
        await refresh()
    }

    @discardableResult
    public func forkWorkbenchSession(_ parent: CliSession, title: String = "", kind: CliWorkbenchKind = .fork, requestId: String = UUID().uuidString, model: String? = nil, effort: String? = nil, permissions: CliPermissionMode? = nil) async throws -> CliSessionKey {
        let client = clientProvider()
        let created = try await client.cliBranchSession(parentKey: parent.key, title: title, requestId: requestId, kind: kind)
        // If a previous attempt already bound this logical row, return its key without starting a duplicate CLI.
        if let already = workbench.first(where: { $0.id == created.id }), let boundKey = already.sessionKey, !boundKey.isEmpty {
            return boundKey
        }
        do {
            // Only `.fork` copies parent transcript via `forkFrom`; `.side` starts a clean side-chat bound to `parentId`.
            let key = try await client.cliStart(deviceId: parent.deviceId, engine: parent.engine, cwd: parent.cwd, model: model, effort: effort, permissions: permissions, parentId: created.id, forkFrom: kind == .fork ? parent.key : nil)
            await refresh()
            return key
        } catch {
            await refresh()
            if let existing = workbench.first(where: { $0.id == created.id }), let boundKey = existing.sessionKey, !boundKey.isEmpty {
                return boundKey
            }
            // Leave the unbound logical row in place if error might be transient/timeout; only delete on explicit HTTP 4xx rejection.
            if let status = CoreError.wrap(error).status, (400..<500).contains(status) {
                if let orphan = workbench.first(where: { $0.id == created.id }) {
                    try? await client.cliDeleteWorkbenchSession(id: orphan.id, expectedVersion: orphan.version)
                } else {
                    try? await client.cliDeleteWorkbenchSession(id: created.id, expectedVersion: created.version)
                }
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
        try await clientProvider().cliDeleteSession(key: key)
        discardTranscript(key)
        sessions.removeAll { $0.key == key }
        if selectedKey == key { select(nil) }
        await refresh()
    }

    /// Answers a pending request. `selection` holds the chosen labels of a question; `other` holds custom "其他" text; `always` allows such calls for the rest of the session.
    public func answer(_ request: CliRequest, decision: CliDecision, selection: CliRequestStore.Selection = [:], other: CliRequestStore.OtherAnswers = [:], always: Bool = false) async throws {
        let answers = decision == .allow && request.kind == .question ? CliRequestStore.answers(request.questions ?? [], selection, other: other) : nil
        let forSession = always && decision == .allow && request.offersAlways
        try await clientProvider().cliAnswer(id: request.id, decision: decision, answers: answers, always: forSession)
        touch()
        requests.markAnswered(request.key, request.id, decision, always: forSession)
        scheduleExpiry()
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

    // MARK: Notifications

    /// The bell. Turning it on is the caller's job after the system permission was granted.
    public func setNotifications(_ on: Bool) {
        notificationsOn = on
        defaults.set(on ? "1" : "0", forKey: Self.notifyDefault)
    }

    private func evaluateNotifications() {
        let shown = displaySessions
        let pending = requests.pendingViews(now: now)
        let newRequests = CliNotify.newRequests(previous: previousRequestIds, pending: pending)
        let newlyWaiting = CliNotify.newlyWaiting(previous: previousStates, sessions: shown)
        previousRequestIds = Set(pending.map(\.id))
        previousStates = CliNotify.states(shown)
        guard notificationsOn, !isForeground(), let notifier else { return }
        var notified = Set<CliSessionKey>()
        for request in newRequests {
            let title = shown.first { $0.key == request.key }.map(CliSessions.title) ?? "Agent 会话"
            notifier.notify(title: title, body: CliNotify.requestBody(request), key: request.key)
            notified.insert(request.key)
        }
        for session in newlyWaiting where !notified.contains(session.key) {
            notifier.notify(title: CliSessions.title(session), body: "等你处理", key: session.key)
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

    public func makeTerminal(key: CliSessionKey, mode: CliTermMode = .observe) -> CliTerminalController? {
        guard let stream else { return nil }
        return CliTerminalController(stream: stream, key: key, connected: connected, mode: mode)
    }

    func handle(_ event: CliAgentStream.Event) {
        switch event {
        case .status(let status):
            fragments.removeAll()
            listBatch = nil
            link = status
            if status == .open {
                // Only HTTP carries deletedKeys. The first connection already has a snapshot in flight.
                if opened || loadError != nil {
                    let revision = streamRevision
                    Task { [weak self] in
                        guard let self, self.streamRevision == revision, self.connected else { return }
                        await self.refresh()
                    }
                }
                opened = true
            } else if case .closed(let code) = status, code == CliAgentStream.unauthorizedCode {
                onUnauthorized?()
            }
            terminal?.handle(event)
        case .output:
            terminal?.handle(event)
        case .message(let message):
            let touchesRequestsOrList: Bool = switch message {
            case .list, .listDelta, .requests, .requestResolved: true
            default: false
            }
            if touchesRequestsOrList { touch() }
            apply(message)
            if touchesRequestsOrList { scheduleExpiry() }
            switch message {
            case .termOpened, .termSize, .termClosed, .error: terminal?.handle(event)
            default: break
            }
        }
    }

    private func apply(_ message: CliServerMessage) {
        switch message {
        case .queue(let queue):
            if subscribed[queue.sessionKey] != nil, queues[queue.sessionKey] != queue { receiveQueue(queue) }
        case .telemetry(let key, let telemetry):
            guard subscribed[key] != nil else { return }
            if telemetries[key] != telemetry { telemetries[key] = telemetry }
        case .workbench(let rows):
            workbenchGeneration += 1
            setWorkbench(rows)
        case .team(let runs, let run):
            if let runs { setTeams(runs) }
            else if let run { mergeTeamRun(run) }
        case .listFragment(let devices, let sessions):
            // The selected session may be in a later frame; publishing the first chunk would unmount it.
            if let devices {
                generation += 1
                listBatch = (devices, sessions)
            } else { listBatch?.sessions.append(contentsOf: sessions) }
        case .list(let newDevices, let newSessions):
            listBatch = nil
            summarySettingsRevision &+= 1
            timelineRevision &+= 1
            generation += 1
            if devices != newDevices { devices = newDevices }
            if sessions != newSessions { sessions = newSessions }
            // the requests of every session that has some follow this list
            requests.dropOpen()
            loaded = true; loadError = nil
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
            for session in upserts {
                if let at = next.firstIndex(where: { $0.key == session.key }) { next[at] = session } else { next.append(session) }
            }
            if !removes.isEmpty {
                let gone = Set(removes)
                for key in gone { discardTranscript(key) }
                next.removeAll { gone.contains($0.key) }
            }
            if sessions != next { sessions = next }
            if let newDevices, devices != newDevices { devices = newDevices }
            settleLaunches()
            evaluateNotifications()
        case .cachedItems(let key, let items, let more, let snapshot, let epoch):
            guard authorized, let scope = authorizedScope, let generation = openGeneration[key] else { return }
            let prior = cachedTails[key]
            let cached = Dictionary(zip(prior?.marks ?? [], prior?.items ?? []), uniquingKeysWith: { _, last in last })
            let changed = Dictionary(items.map { ($0.id, $0) }, uniquingKeysWith: { _, last in last })
            let combined = snapshot.compactMap { changed[String($0.dropFirst(65))] ?? cached[$0] }
            guard combined.count == snapshot.count else { reloadTranscript(key); return }
            var t = transcript(key)
            if let epoch, epoch < t.epoch { return }
            let first = pendingSnapshots.remove(key) != nil
            let synced = CliTranscript.applySnapshot(t.snapshotBase, items: combined, more: more, epoch: epoch)
            t.epoch = synced.epoch
            t.items = synced.items
            t.more = synced.more
            t.loaded = true
            t.error = nil
            t.translationEnabled = prior?.translationEnabled ?? t.translationEnabled
            if transcripts[key] != t { transcripts[key] = t }
            let tail = StoredTail(marks: snapshot, items: combined, epoch: epoch, translationEnabled: t.translationEnabled)
            cachedTails[key] = tail
            Task {
                guard authorized, openGeneration[key] == generation else { return }
                await stream?.updateSessionKnown(key, known: snapshot)
                guard authorized, openGeneration[key] == generation else { return }
                await contentCache.enqueue(tail.persistable, scope: scope, key: "cli-tail:" + key)
                if first, openGeneration[key] == generation { await fillEarlierTurns(key) }
                if openGeneration[key] == generation { await refreshTranslationEnabled(key) }
            }
        case .itemFragment(let key, let items, let reset, let more, let epoch, let removeIds):
            guard authorized, openGeneration[key] != nil else { return }
            if reset || fragments[key] == nil { fragments[key] = ([], more, epoch, removeIds) }
            fragments[key]?.items.append(contentsOf: items)
        case .items(let key, let tail, let startsPage, let tailMore, let tailEpoch, let tailRemoveIds):
            let batch = fragments.removeValue(forKey: key)
            let reset = startsPage || batch != nil
            let items = startsPage ? tail : (batch?.items ?? []) + tail
            let more = startsPage ? tailMore : batch?.more ?? tailMore
            let epoch = startsPage ? tailEpoch : batch?.epoch ?? tailEpoch
            let removeIds = startsPage ? tailRemoveIds : batch?.removeIds ?? tailRemoveIds
            guard authorized, let generation = openGeneration[key] else { return }
            var t = transcript(key)
            if let epoch, epoch < t.epoch { return }
            let first = reset && pendingSnapshots.remove(key) != nil
            let synced = reset
                ? CliTranscript.applySnapshot(t.snapshotBase, items: items, more: more ?? false, epoch: epoch)
                : CliTranscript.applyDelta(t.snapshotBase, items: items, removeIds: removeIds, epoch: epoch, more: more)
            t.epoch = synced.epoch
            t.items = synced.items
            t.more = synced.more
            t.loaded = true; t.error = nil
            if transcripts[key] != t { transcripts[key] = t }
            if first {
                Task {
                    guard openGeneration[key] == generation else { return }
                    await fillEarlierTurns(key)
                    if openGeneration[key] == generation { await refreshTranslationEnabled(key) }
                }
            }
        case .requests(let key, let list):
            requests.setPending(key, list)
            evaluateNotifications()
        case .requestResolved(let key, let id, let by):
            requests.resolve(key, id, by: by)
        case .summary, .pong, .termOpened, .termSize, .termClosed, .error:
            break
        }
    }
}
