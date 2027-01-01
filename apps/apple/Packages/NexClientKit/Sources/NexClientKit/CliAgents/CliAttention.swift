import Foundation

// Agent area: attention phases, dispatch metadata, result tracking and keyboard stepping.
// Port of `shared/cli-agents.ts` (`CliAttention*`) and `SessionList.tsx`.

/// What the Agent area shows about a session beyond its own runtime state.
public enum CliAttentionPhase: String, Sendable, Hashable, Codable, CaseIterable {
    case error
    case needsYou = "needs_you"
    case decide
    case asked
    case done
    case working
    case dispatched
    case completed
    case failed
    case cancelled
    /// Legacy wire value, resolved when constructing a session view.
    case reviewing
    case idle

    public var isUnreadResult: Bool { self == .asked || self == .done }

    public var isDispatchResult: Bool { self == .completed || self == .failed || self == .cancelled || self == .reviewing }

    fileprivate func resolved(dispatch: CliAttentionDispatch?, turnReason: String?) -> Self {
        let result: CliBoardDispatchStatus
        if let status = dispatch?.status, !status.isOpen, self == .dispatched || self == .decide || self == .reviewing {
            result = status
        } else if self == .reviewing {
            result = .reviewing
        } else {
            return self
        }
        switch result.resolved(reason: dispatch?.resultReason ?? turnReason) {
        case .failed: return .failed
        case .cancelled: return .cancelled
        default: return .completed
        }
    }
}

/// A mixed-version snapshot can still carry a just-ended dispatch.
public typealias CliAttentionDispatchStatus = CliBoardDispatchStatus

/// An active Bot dispatch attached to a CLI session.
public struct CliAttentionDispatch: Sendable, Hashable, Decodable {
    public var id: String
    public var botId: String
    public var title: String
    public var status: CliAttentionDispatchStatus
    fileprivate var resultReason: String?
    public var reworkCount: Int
    public var question: String?
    public var questionId: String?
    public var options: [BotCollaboration.Option] = []
    public var doneWhen: [String]

    public init(
        id: String,
        botId: String,
        title: String,
        status: CliAttentionDispatchStatus,
        reworkCount: Int = 0,
        question: String? = nil,
        doneWhen: [String] = []
    ) {
        self.id = id
        self.botId = botId
        self.title = title
        self.status = status
        self.reworkCount = max(0, reworkCount)
        self.question = question
        self.doneWhen = doneWhen
    }

    enum CodingKeys: String, CodingKey { case id, botId, title, status, reworkCount, question, questionId, options, doneWhen }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let id = try c.decode(String.self, forKey: .id)
        let botId = try c.decode(String.self, forKey: .botId)
        guard !id.isEmpty, !botId.isEmpty else {
            throw DecodingError.dataCorruptedError(forKey: .id, in: c, debugDescription: "empty dispatch id or botId")
        }
        self.id = id
        self.botId = botId
        self.title = try c.decodeIfPresent(String.self, forKey: .title) ?? ""
        self.status = try c.decode(CliAttentionDispatchStatus.self, forKey: .status)
        if status == .reviewing { resultReason = CliBoardDispatchStatus.resultReason(from: decoder) }
        self.reworkCount = max(0, try c.decodeIfPresent(Int.self, forKey: .reworkCount) ?? 0)
        self.question = try c.decodeIfPresent(String.self, forKey: .question)
        questionId = try? c.decode(String.self, forKey: .questionId)
        options = (try? c.decode(LossyList<BotCollaboration.Option>.self, forKey: .options))?.values ?? []
        self.doneWhen = try c.decodeIfPresent([String].self, forKey: .doneWhen) ?? []
    }
}

/// Why a client marked a CLI session as seen.
public enum CliSeenSource: String, Encodable, Sendable, Equatable {
    case explicit
    case desktopAuto = "desktop-auto"
    case mobile
}

/// One session entry in the `attention` WebSocket snapshot.
public struct CliAttentionView: Sendable, Hashable, Decodable {
    public var key: CliSessionKey
    public var phase: CliAttentionPhase
    /// Smaller first: error 0, needs_you 10, decide 11, asked 15, done 20, working 30, dispatched 31, idle or ended dispatch 40.
    public var rank: Int
    /// Counted in the Agent badge: error, needs_you, decide.
    public var counted: Bool
    /// Core epoch milliseconds when the session entered `phase`.
    public var since: Int
    /// A focused pane can mark this result read before its badge is shown.
    public var pendingResult: Bool
    /// A focused mobile pane can cancel a pending mobile completion during the 20s grace after desktop auto-seen.
    public var mobilePendingResult: Bool
    public var dispatch: CliAttentionDispatch?
    public var mobileTitle: String?
    public var mobileSubtitle: String?
    public var mobilePreview: String?
    public struct WorkerCard: Sendable, Hashable, Decodable {
        public let id: String
        public let preview: String
    }
    public var workerCards: [WorkerCard] = []
    public struct Team: Sendable, Hashable, Decodable {
        public let total: Int
        public let done: Int
    }
    /// Collaboration progress while the lead's workers are still going.
    public var mobileTeam: Team?
    public var mobileSilent = false
    /// Optional active request metadata pushed by Core for quick approve/command rendering.
    public var request: NotificationRequestMetadata?
    /// Turn duration in milliseconds (sent by Core on `done` / `error` / `asked`).
    public var turnDurationMs: Int?
    /// Last turn's error text, only kept for session errors and failed dispatches.
    public var error: String?

    public init(
        key: CliSessionKey,
        phase: CliAttentionPhase,
        rank: Int,
        counted: Bool,
        since: Int,
        pendingResult: Bool = false,
        mobilePendingResult: Bool = false,
        dispatch: CliAttentionDispatch? = nil,
        error: String? = nil,
        turnReason: String? = nil
    ) {
        // A Bot result belongs in board history. Keep independent session events
        // (particularly permissions) even if their dispatch has already ended.
        let resolved = phase.resolved(dispatch: dispatch, turnReason: turnReason)
        self.key = key
        self.phase = resolved
        self.rank = resolved.isDispatchResult ? 40 : rank
        self.counted = !resolved.isDispatchResult && counted
        self.since = since
        self.pendingResult = pendingResult
        self.mobilePendingResult = mobilePendingResult
        self.dispatch = !resolved.isDispatchResult && dispatch?.status.isOpen == true ? dispatch : nil
        self.error = resolved == .error || resolved == .failed ? error : nil
    }

    enum CodingKeys: String, CodingKey {
        case key, phase, rank, counted, since, pendingResult, mobilePendingResult, dispatch, error, turnReason, mobileTitle, mobileSubtitle, mobilePreview, workerCards, mobileTeam, mobileSilent, request, turnDurationMs
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let key = try c.decode(String.self, forKey: .key)
        guard !key.isEmpty else {
            throw DecodingError.dataCorruptedError(forKey: .key, in: c, debugDescription: "empty session key")
        }
        let rawPhase = try c.decode(String.self, forKey: .phase)
        guard let phase = CliAttentionPhase(rawValue: rawPhase == "accepted" ? "completed" : rawPhase) else {
            throw DecodingError.dataCorruptedError(forKey: .phase, in: c, debugDescription: "unknown attention phase")
        }
        let rank = try c.decode(Int.self, forKey: .rank)
        let counted = try c.decode(Bool.self, forKey: .counted)
        let since = try c.decode(Int.self, forKey: .since)
        guard rank >= 0, since >= 0 else {
            throw DecodingError.dataCorruptedError(forKey: .rank, in: c, debugDescription: "negative rank or since")
        }
        self.init(
            key: key, phase: phase, rank: rank, counted: counted, since: since,
            pendingResult: (try? c.decode(Bool.self, forKey: .pendingResult)) ?? false,
            mobilePendingResult: (try? c.decode(Bool.self, forKey: .mobilePendingResult)) ?? false,
            dispatch: try? c.decodeIfPresent(CliAttentionDispatch.self, forKey: .dispatch),
            error: try? c.decodeIfPresent(String.self, forKey: .error),
            turnReason: try? c.decodeIfPresent(String.self, forKey: .turnReason)
        )
        self.mobileTitle = try? c.decodeIfPresent(String.self, forKey: .mobileTitle)
        self.mobileSubtitle = try? c.decodeIfPresent(String.self, forKey: .mobileSubtitle)
        self.mobilePreview = try? c.decodeIfPresent(String.self, forKey: .mobilePreview)
        self.mobileSilent = (try? c.decode(Bool.self, forKey: .mobileSilent)) ?? false
        self.workerCards = (try? c.decode([WorkerCard].self, forKey: .workerCards)) ?? []
        self.mobileTeam = try? c.decodeIfPresent(Team.self, forKey: .mobileTeam)
        self.request = try? c.decodeIfPresent(NotificationRequestMetadata.self, forKey: .request)
        self.turnDurationMs = try? c.decodeIfPresent(Int.self, forKey: .turnDurationMs)
    }
}

/// Latest `attention` push keyed for fast lookups in the list and session detail.
public struct CliAttentionSnapshot: Sendable, Equatable {
    public var byKey: [CliSessionKey: CliAttentionView]
    public var needsYou: Int
    public var unread: Int

    public init(byKey: [CliSessionKey: CliAttentionView], needsYou: Int, unread: Int) {
        self.byKey = byKey
        self.needsYou = max(0, needsYou)
        self.unread = max(0, unread)
    }

    public init(sessions: [CliAttentionView], needsYou: Int, unread: Int) {
        var map: [CliSessionKey: CliAttentionView] = [:]
        map.reserveCapacity(sessions.count)
        for view in sessions {
            map[view.key] = view
        }
        self.init(byKey: map, needsYou: needsYou, unread: unread)
    }
}

/// Keep the selection in place while marking a result seen.
public struct CliAttentionPin: Sendable, Equatable {
    public var key: CliSessionKey
    public var index: Int
    public var filter: CliAttentionFilter?
    public var filterIndex: Int

    public init(
        key: CliSessionKey,
        index: Int,
        filter: CliAttentionFilter? = nil,
        filterIndex: Int? = nil
    ) {
        self.key = key
        self.index = index
        self.filter = filter
        self.filterIndex = filterIndex ?? index
    }
}

/// Semantic tone for an attention status pill.
public enum CliAttentionTone: String, Sendable, Equatable {
    case danger
    case warn
    case done
    case success
    case bot
    case muted
}

/// Visual status representation for a `CliAttentionView`.
public enum CliAttentionBadge: Sendable, Equatable {
    case tag(text: String, tone: CliAttentionTone)
    case doneDot
}

/// Indicator dot shown on the folded 「需要关注」/「进行中」 heading.
public enum CliAttentionFoldedIndicator: Sendable, Equatable {
    case none
    case needsYou
    case done
}

/// Deduplication identity for a seen mark: one per `(session key, phase since)`.
public struct CliAttentionSeenKey: Sendable, Hashable {
    public let key: CliSessionKey
    public let since: Int

    public init(key: CliSessionKey, since: Int) {
        self.key = key
        self.since = since
    }
}

/// Tracks `(key, since)` pairs already sent to `POST /api/cli-agents/seen`.
/// Concurrent calls for the same pair deduplicate; `rollback(_:)` re-enables retry after failure.
public struct CliAttentionSeenTracker: Sendable, Equatable {
    private var recorded: Set<CliAttentionSeenKey> = []

    public init() {}

    public mutating func begin(_ view: CliAttentionView, source: CliSeenSource = .explicit) -> CliAttentionSeenKey? {
        let pending = view.pendingResult || (source == .mobile && view.mobilePendingResult)
        guard pending || view.phase.isUnreadResult || view.phase == .error else { return nil }
        let token = CliAttentionSeenKey(key: view.key, since: view.since)
        guard recorded.insert(token).inserted else { return nil }
        return token
    }

    public mutating func rollback(_ token: CliAttentionSeenKey) {
        recorded.remove(token)
    }

    public mutating func reset() {
        recorded.removeAll()
    }
}

/// Pure logic for the Agent area (sorting, selection pin, section header count, badges, keyboard cycling).
public enum CliAttention {
    /// Fallback rank for a live session missing from the snapshot (matches Web `left?.rank ?? 30`).
    public static let defaultRank = 30

    /// Returned Bot turns are history, independent of unread session replies.
    public static func needsAttention(_ key: CliSessionKey, in attention: CliAttentionSnapshot?) -> Bool {
        guard let phase = attention?.byKey[key]?.phase else { return false }
        return phase != .idle && !phase.isDispatchResult
    }

    /// Orders the 「需要关注」/「进行中」 section:
    /// - Without snapshot: newest `lastActivityAt` first, pin cleared.
    /// - With snapshot: `rank` ascending, then `since` (or `lastActivityAt`) descending;
    ///   the selected session keeps the index it had when first selected (even after `seen` turns it idle)
    ///   until selection changes.
    public static func orderActive(
        _ sessions: [CliSession],
        attention: CliAttentionSnapshot?,
        selectedKey: CliSessionKey?,
        pin: CliAttentionPin?,
        allSessions: [CliSessionKey: CliSession] = [:]
    ) -> (sessions: [CliSession], nextPin: CliAttentionPin?) {
        guard let attention else {
            return (sessions.sorted { $0.lastActivityAt > $1.lastActivityAt }, nil)
        }
        var sorted = sessions.sorted { a, b in
            let left = attention.byKey[a.key]
            let right = attention.byKey[b.key]
            let leftRank = left?.rank ?? defaultRank
            let rightRank = right?.rank ?? defaultRank
            if leftRank != rightRank { return leftRank < rightRank }
            let leftSince = left?.since ?? a.lastActivityAt
            let rightSince = right?.since ?? b.lastActivityAt
            if leftSince != rightSince { return leftSince > rightSince }
            return a.lastActivityAt > b.lastActivityAt
        }

        let activePin: CliAttentionPin? = (pin?.key == selectedKey) ? pin : nil
        guard let selectedKey else {
            return (sorted, nil)
        }
        if let selectedIndex = sorted.firstIndex(where: { $0.key == selectedKey }) {
            if let anchor = activePin {
                if anchor.index != selectedIndex {
                    let current = sorted.remove(at: selectedIndex)
                    sorted.insert(current, at: min(max(0, anchor.index), sorted.count))
                }
                return (sorted, anchor)
            }
            return (sorted, CliAttentionPin(key: selectedKey, index: selectedIndex))
        }
        if let anchor = activePin, let held = allSessions[selectedKey] {
            sorted.insert(held, at: min(max(0, anchor.index), sorted.count))
            return (sorted, anchor)
        }
        return (sorted, nil)
    }

    /// Number displayed on the 「需要关注」/「进行中」 section heading.
    public static func sectionCount(activeCount: Int, folded: Bool, attention: CliAttentionSnapshot?) -> Int {
        if folded, let needsYou = attention?.needsYou, needsYou > 0 {
            return needsYou
        }
        return activeCount
    }

    /// Indicator dot on the folded section heading (`waiting` amber takes precedence over `done` blue).
    public static func foldedIndicator(
        active: [CliSession],
        attention: CliAttentionSnapshot?,
        legacyWaiting: (CliSession) -> Bool
    ) -> CliAttentionFoldedIndicator {
        if let attention {
            if active.contains(where: { attention.byKey[$0.key]?.counted == true }) {
                return .needsYou
            }
            if active.contains(where: { attention.byKey[$0.key]?.phase.isUnreadResult == true }) {
                return .done
            }
            return .none
        }
        return active.contains(where: legacyWaiting) ? .needsYou : .none
    }

    /// Status pill or blue dot for a session's attention phase. Nil for `working` and `idle`.
    public static func badge(for view: CliAttentionView, asked: Int = 0) -> CliAttentionBadge? {
        if view.phase.isDispatchResult && asked > 0 {
            return .tag(text: asked > 1 ? "等你处理 \(asked)" : "等你处理", tone: .warn)
        }
        switch view.phase {
        case .error:
            return .tag(text: "出错", tone: .danger)
        case .needsYou:
            return .tag(text: asked > 1 ? "等你处理 \(asked)" : "等你处理", tone: .warn)
        case .decide:
            return .tag(text: "待你决定", tone: .warn)
        case .asked:
            return .tag(text: "在问你", tone: .done)
        case .dispatched:
            let count = view.dispatch?.reworkCount ?? 0
            return .tag(text: count > 0 ? "续派 \(count) 次" : "派活中", tone: .bot)
        case .completed, .reviewing:
            return .tag(text: "已完成", tone: .success)
        case .failed:
            return .tag(text: "失败", tone: .danger)
        case .cancelled:
            return .tag(text: "已取消", tone: .muted)
        case .done:
            return .doneDot
        case .working, .idle:
            return nil
        }
    }

    /// Steps through `visibleKeys` by `delta` (+1 down, -1 up), wrapping around at both ends.
    public static func stepSession(
        visibleKeys: [CliSessionKey],
        selectedKey: CliSessionKey?,
        delta: Int
    ) -> CliSessionKey? {
        guard !visibleKeys.isEmpty, delta != 0 else { return nil }
        if let selectedKey, let index = visibleKeys.firstIndex(of: selectedKey) {
            let count = visibleKeys.count
            let next = ((index + delta) % count + count) % count
            return visibleKeys[next]
        }
        return delta > 0 ? visibleKeys.first : visibleKeys.last
    }
}

extension CoreClient {
    public func markSeen(key: CliSessionKey, source: CliSeenSource? = nil) async throws {
        struct Body: Encodable {
            let key: CliSessionKey
            let source: CliSeenSource?
        }
        try await post(Self.cliBase + "/seen", body: Body(key: key, source: source))
    }

    public func markAllSeen() async throws {
        struct Body: Encodable { let all: Bool }
        try await post(Self.cliBase + "/seen", body: Body(all: true))
    }
}

extension CliAgentsSummary {
    /// Cores without attention tracking only report the waiting count.
    public var badge: Int { needsYou ?? waiting }
}
