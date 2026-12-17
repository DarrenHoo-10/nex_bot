import Foundation

// Agent area phase 3: Task overview ("任务") models, lossy wire decoders and pure helpers.
// Ported from `shared/cli-board.ts`.

public enum CliBoardDispatchStatus: String, Codable, Sendable, Hashable, CaseIterable {
    case running
    case reviewing
    case needsUser = "needs_user"
    case accepted
    case cancelled

    public var isOpen: Bool {
        switch self {
        case .running, .reviewing, .needsUser: true
        case .accepted, .cancelled: false
        }
    }

    public var label: String {
        switch self {
        case .running: "派活中"
        case .reviewing: "待验收"
        case .needsUser: "待你决定"
        case .accepted: "已验收"
        case .cancelled: "已取消"
        }
    }
}

public enum CliBoardTaskStatus: String, Codable, Sendable, Hashable, CaseIterable {
    case waiting
    case ready
    case running
    case succeeded
    case failed
    case blocked
    case cancelled

    public var isTerminal: Bool {
        switch self {
        case .succeeded, .failed, .blocked, .cancelled: true
        case .waiting, .ready, .running: false
        }
    }

    public var label: String {
        switch self {
        case .waiting: "等待中"
        case .ready: "就绪"
        case .running: "进行中"
        case .succeeded: "已完成"
        case .failed: "失败"
        case .blocked: "已阻塞"
        case .cancelled: "已取消"
        }
    }
}

public enum CliBoardTab: String, Sendable, Hashable, CaseIterable {
    case open
    case ended

    public var label: String {
        switch self {
        case .open: "进行中"
        case .ended: "已结束"
        }
    }
}

public struct CliBoardCheck: Sendable, Hashable, Decodable {
    public let item: String
    /// nil when the device could not run the check.
    public let ok: Bool?
    public let detail: String

    public var label: String {
        switch ok {
        case .some(true): "✓ \(item)"
        case .some(false): "✗ \(item) · \(detail)"
        case nil: "\(item) · \(detail)"
        }
    }
}

/// One Bot dispatch entry in `GET /api/cli-agents/board`.
public struct CliBoardDispatch: Sendable, Hashable, Identifiable, Decodable {
    public var id: String
    public var botId: String
    public var botName: String
    public var sessionKey: CliSessionKey
    public var title: String
    public var status: CliBoardDispatchStatus
    public var reworkCount: Int
    public var doneWhen: [String]
    public var checks: [CliBoardCheck]
    /// What the Bot asked the user while `status == .needsUser`.
    public var question: String?
    /// The newest collaboration run the dispatched session started as lead after this dispatch opened.
    public var teamRunId: String?
    public var teamRunIds: [String]
    public var createdAt: Int
    public var updatedAt: Int

    public var isOpen: Bool { status.isOpen }

    public init(
        id: String,
        botId: String,
        botName: String,
        sessionKey: CliSessionKey,
        title: String,
        status: CliBoardDispatchStatus,
        reworkCount: Int = 0,
        doneWhen: [String] = [],
        checks: [CliBoardCheck] = [],
        question: String? = nil,
        teamRunId: String? = nil,
        teamRunIds: [String] = [],
        createdAt: Int = 0,
        updatedAt: Int = 0
    ) {
        self.id = id
        self.botId = botId
        self.botName = botName.isEmpty ? botId : botName
        self.sessionKey = sessionKey
        self.title = title
        self.status = status
        self.reworkCount = max(0, reworkCount)
        self.doneWhen = doneWhen
        self.checks = checks
        self.question = question
        self.teamRunIds = teamRunIds
        self.teamRunId = teamRunIds.last ?? teamRunId
        self.createdAt = max(0, createdAt)
        self.updatedAt = max(0, updatedAt)
    }

    enum CodingKeys: String, CodingKey {
        case id, botId, botName, sessionKey, title, status, reworkCount, doneWhen, checks, question, teamRunId, teamRunIds, createdAt, updatedAt
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let rawId = (try c.decode(String.self, forKey: .id)).trimmingCharacters(in: .whitespacesAndNewlines)
        let rawBotId = (try c.decode(String.self, forKey: .botId)).trimmingCharacters(in: .whitespacesAndNewlines)
        let rawKey = (try c.decode(String.self, forKey: .sessionKey)).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !rawId.isEmpty, !rawBotId.isEmpty, rawKey.split(separator: ":").count == 3 else {
            throw DecodingError.dataCorruptedError(forKey: .id, in: c, debugDescription: "invalid board dispatch identity")
        }
        status = try c.decode(CliBoardDispatchStatus.self, forKey: .status)
        id = String(rawId.prefix(128))
        botId = String(rawBotId.prefix(128))
        let rawBotName = (try? c.decodeIfPresent(String.self, forKey: .botName))?.trimmingCharacters(in: .whitespacesAndNewlines)
        botName = rawBotName?.isEmpty == false ? String(rawBotName!.prefix(128)) : botId
        sessionKey = rawKey
        let rawTitle = (try? c.decodeIfPresent(String.self, forKey: .title))?.trimmingCharacters(in: .whitespacesAndNewlines)
        title = rawTitle.map { String($0.prefix(200)) } ?? ""
        reworkCount = max(0, (try? c.decodeIfPresent(Int.self, forKey: .reworkCount)) ?? 0)
        doneWhen = ((try? c.decodeIfPresent(LossyList<String>.self, forKey: .doneWhen))?.values ?? [])
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        checks = (try? c.decodeIfPresent(LossyList<CliBoardCheck>.self, forKey: .checks))?.values ?? []
        teamRunIds = ((try? c.decodeIfPresent(LossyList<String>.self, forKey: .teamRunIds))?.values ?? [])
            .map { String($0.trimmingCharacters(in: .whitespacesAndNewlines).prefix(128)) }
            .filter { !$0.isEmpty }
        let rawQuestion = (try? c.decodeIfPresent(String.self, forKey: .question))?.trimmingCharacters(in: .whitespacesAndNewlines)
        question = rawQuestion?.isEmpty == false ? String(rawQuestion!.prefix(1000)) : nil
        let rawTeamRunId = (try? c.decodeIfPresent(String.self, forKey: .teamRunId))?.trimmingCharacters(in: .whitespacesAndNewlines)
        teamRunId = teamRunIds.last ?? (rawTeamRunId?.isEmpty == false ? String(rawTeamRunId!.prefix(128)) : nil)
        createdAt = max(0, (try? c.decodeIfPresent(Int.self, forKey: .createdAt)) ?? 0)
        updatedAt = max(0, (try? c.decodeIfPresent(Int.self, forKey: .updatedAt)) ?? 0)
    }
}

/// One task inside a collaboration run on the task board.
public struct CliBoardTask: Sendable, Hashable, Identifiable, Decodable {
    public var id: String
    public var title: String
    public var role: String?
    public var status: CliBoardTaskStatus
    public var workerName: String?
    /// The worker session, once one was started.
    public var sessionKey: CliSessionKey?
    /// Ids of tasks in the same run this one waits for.
    public var after: [String]
    /// Why it failed or is blocked, or the short result once it succeeded.
    public var note: String?
    public var rounds: Int
    public var updatedAt: Int

    public init(
        id: String,
        title: String,
        role: String? = nil,
        status: CliBoardTaskStatus,
        workerName: String? = nil,
        sessionKey: CliSessionKey? = nil,
        after: [String] = [],
        note: String? = nil,
        rounds: Int = 0,
        updatedAt: Int = 0
    ) {
        self.id = id
        self.title = title.isEmpty ? (workerName ?? id) : title
        self.role = role
        self.status = status
        self.workerName = workerName
        self.sessionKey = sessionKey
        self.after = after
        self.note = note
        self.rounds = max(0, rounds)
        self.updatedAt = max(0, updatedAt)
    }

    enum CodingKeys: String, CodingKey {
        case id, title, role, status, workerName, sessionKey, after, note, rounds, updatedAt
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let rawId = (try c.decode(String.self, forKey: .id)).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !rawId.isEmpty else {
            throw DecodingError.dataCorruptedError(forKey: .id, in: c, debugDescription: "empty board task id")
        }
        status = try c.decode(CliBoardTaskStatus.self, forKey: .status)
        id = String(rawId.prefix(128))
        let rawWorkerName = (try? c.decodeIfPresent(String.self, forKey: .workerName))?.trimmingCharacters(in: .whitespacesAndNewlines)
        workerName = rawWorkerName?.isEmpty == false ? String(rawWorkerName!.prefix(64)) : nil
        let rawTitle = (try? c.decodeIfPresent(String.self, forKey: .title))?.trimmingCharacters(in: .whitespacesAndNewlines)
        title = rawTitle?.isEmpty == false ? String(rawTitle!.prefix(200)) : (workerName ?? id)
        let rawRole = (try? c.decodeIfPresent(String.self, forKey: .role))?.trimmingCharacters(in: .whitespacesAndNewlines)
        role = rawRole?.isEmpty == false ? String(rawRole!.prefix(40)) : nil
        let rawKey = (try? c.decodeIfPresent(String.self, forKey: .sessionKey))?.trimmingCharacters(in: .whitespacesAndNewlines)
        sessionKey = (rawKey?.split(separator: ":").count == 3) ? rawKey : nil
        after = ((try? c.decodeIfPresent(LossyList<String>.self, forKey: .after))?.values ?? [])
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        let rawNote = (try? c.decodeIfPresent(String.self, forKey: .note))?.trimmingCharacters(in: .whitespacesAndNewlines)
        note = rawNote?.isEmpty == false ? String(rawNote!.prefix(400)) : nil
        rounds = max(0, (try? c.decodeIfPresent(Int.self, forKey: .rounds)) ?? 0)
        updatedAt = max(0, (try? c.decodeIfPresent(Int.self, forKey: .updatedAt)) ?? 0)
    }
}

/// One collaboration run in `GET /api/cli-agents/board`.
public struct CliBoardRun: Sendable, Hashable, Identifiable, Decodable {
    public var id: String
    public var leadKey: CliSessionKey
    public var title: String
    public var status: CliTeamRunStatus
    public var summary: String?
    /// Worker starts held back by the worker limit.
    public var heldCount: Int?
    /// In creation order.
    public var tasks: [CliBoardTask]
    public var createdAt: Int
    public var updatedAt: Int
    public var finishedAt: Int?

    public var isLive: Bool { status.isLive }

    public init(
        id: String,
        leadKey: CliSessionKey,
        title: String = "协作",
        status: CliTeamRunStatus = .active,
        summary: String? = nil,
        heldCount: Int? = nil,
        tasks: [CliBoardTask] = [],
        createdAt: Int = 0,
        updatedAt: Int = 0,
        finishedAt: Int? = nil
    ) {
        self.id = id
        self.leadKey = leadKey
        self.title = title.isEmpty ? "协作" : title
        self.status = status
        self.summary = summary
        self.heldCount = heldCount.flatMap { $0 > 0 ? $0 : nil }
        self.tasks = tasks
        self.createdAt = max(0, createdAt)
        self.updatedAt = max(0, updatedAt)
        self.finishedAt = finishedAt
    }

    enum CodingKeys: String, CodingKey {
        case id, leadKey, title, status, summary, heldCount, tasks, createdAt, updatedAt, finishedAt
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let rawId = (try c.decode(String.self, forKey: .id)).trimmingCharacters(in: .whitespacesAndNewlines)
        let rawLeadKey = (try c.decode(String.self, forKey: .leadKey)).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !rawId.isEmpty, rawLeadKey.split(separator: ":").count == 3 else {
            throw DecodingError.dataCorruptedError(forKey: .id, in: c, debugDescription: "invalid board run identity")
        }
        status = try c.decode(CliTeamRunStatus.self, forKey: .status)
        id = String(rawId.prefix(128))
        leadKey = rawLeadKey
        let rawTitle = (try? c.decodeIfPresent(String.self, forKey: .title))?.trimmingCharacters(in: .whitespacesAndNewlines)
        title = rawTitle?.isEmpty == false ? String(rawTitle!.prefix(200)) : "协作"
        let rawSummary = (try? c.decodeIfPresent(String.self, forKey: .summary))?.trimmingCharacters(in: .whitespacesAndNewlines)
        summary = rawSummary?.isEmpty == false ? String(rawSummary!.prefix(4000)) : nil
        if let n = try? c.decodeIfPresent(Int.self, forKey: .heldCount), n > 0 { heldCount = n } else { heldCount = nil }
        tasks = (try? c.decodeIfPresent(LossyList<CliBoardTask>.self, forKey: .tasks))?.values ?? []
        createdAt = max(0, (try? c.decodeIfPresent(Int.self, forKey: .createdAt)) ?? 0)
        updatedAt = max(0, (try? c.decodeIfPresent(Int.self, forKey: .updatedAt)) ?? 0)
        if let f = try? c.decodeIfPresent(Int.self, forKey: .finishedAt), f >= 0 { finishedAt = f } else { finishedAt = nil }
    }

    /// Resolves `task.after` dependency ids into task titles within this run.
    public func dependencyTitles(for task: CliBoardTask) -> [String] {
        CliBoard.dependencyTitles(for: task.after, in: tasks)
    }

    /// Formatted dependency line (`等 A、B`) for a waiting task, or nil when not waiting or no dependencies.
    public func waitingText(for task: CliBoardTask) -> String? {
        guard task.status == .waiting else { return nil }
        let titles = dependencyTitles(for: task)
        return titles.isEmpty ? nil : "等 " + titles.joined(separator: "、")
    }
}

public struct CliBoardSection: Sendable, Equatable {
    public var dispatches: [CliBoardDispatch]
    public var runs: [CliBoardRun]

    public var isEmpty: Bool { dispatches.isEmpty && runs.isEmpty }
    public var count: Int { dispatches.count + runs.count }

    public init(dispatches: [CliBoardDispatch] = [], runs: [CliBoardRun] = []) {
        self.dispatches = dispatches
        self.runs = runs
    }
}

public struct CliBoardGroups: Sendable, Equatable {
    public var open: CliBoardSection
    public var ended: CliBoardSection

    public init(open: CliBoardSection = CliBoardSection(), ended: CliBoardSection = CliBoardSection()) {
        self.open = open
        self.ended = ended
    }

    public func section(for tab: CliBoardTab) -> CliBoardSection {
        switch tab {
        case .open: open
        case .ended: ended
        }
    }
}

/// Response of `GET /api/cli-agents/board`.
public struct CliBoard: Sendable, Equatable, Decodable {
    public static let recentMs = 24 * 60 * 60 * 1000
    public static let maxDispatches = 50
    public static let maxRuns = 20
    public static let noteMax = 200
    public static let empty = CliBoard(dispatches: [], runs: [], at: 0)

    public var dispatches: [CliBoardDispatch]
    public var runs: [CliBoardRun]
    /// Core's clock (epoch ms) when the board was read.
    public var at: Int

    public init(dispatches: [CliBoardDispatch] = [], runs: [CliBoardRun] = [], at: Int = 0) {
        self.dispatches = dispatches
        self.runs = runs
        self.at = max(0, at)
    }

    enum CodingKeys: String, CodingKey {
        case dispatches, runs, at
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        dispatches = (try? c.decodeIfPresent(LossyList<CliBoardDispatch>.self, forKey: .dispatches))?.values ?? []
        runs = (try? c.decodeIfPresent(LossyList<CliBoardRun>.self, forKey: .runs))?.values ?? []
        at = max(0, (try? c.decodeIfPresent(Int.self, forKey: .at)) ?? 0)
    }

    // MARK: Pure Grouping & Lookup Helpers

    /// Splits dispatches and collaboration runs into "进行中" (`open`) and "已结束" (`ended`).
    public func grouped() -> CliBoardGroups {
        CliBoardGroups(
            open: CliBoardSection(
                dispatches: dispatches.filter(\.isOpen),
                runs: runs.filter(\.isLive)
            ),
            ended: CliBoardSection(
                dispatches: dispatches.filter { !$0.isOpen },
                runs: runs.filter { !$0.isLive }
            )
        )
    }

    public func section(for tab: CliBoardTab) -> CliBoardSection {
        grouped().section(for: tab)
    }

    /// Total count of open dispatches and live collaboration runs.
    public var openCount: Int {
        dispatches.filter(\.isOpen).count + runs.filter(\.isLive).count
    }

    /// Resolves task dependency ids (`after`) to titles within `tasks`, preserving order and deduplicating.
    /// Unknown ids fall back to the raw id; blank ids are ignored.
    public static func dependencyTitles(for after: [String], in tasks: [CliBoardTask]) -> [String] {
        guard !after.isEmpty else { return [] }
        let byId = Dictionary(tasks.map { ($0.id, $0.title) }, uniquingKeysWith: { first, _ in first })
        var seen = Set<String>()
        var result: [String] = []
        result.reserveCapacity(after.count)
        for raw in after {
            let depId = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !depId.isEmpty, seen.insert(depId).inserted else { continue }
            result.append(byId[depId] ?? depId)
        }
        return result
    }

    /// Maps each `teamRunId` to its driving dispatch.
    /// When multiple dispatches reference the same run, an open dispatch takes precedence over an ended one,
    /// then the newest `updatedAt`.
    public func dispatchByTeamRunId() -> [String: CliBoardDispatch] {
        var map: [String: CliBoardDispatch] = [:]
        for dispatch in dispatches {
            let ids = dispatch.teamRunIds.isEmpty ? [dispatch.teamRunId].compactMap { $0 } : dispatch.teamRunIds
            for runId in ids where !runId.isEmpty {
                if let existing = map[runId] {
                    if dispatch.isOpen != existing.isOpen {
                        if dispatch.isOpen { map[runId] = dispatch }
                    } else if dispatch.updatedAt > existing.updatedAt {
                        map[runId] = dispatch
                    }
                } else {
                    map[runId] = dispatch
                }
            }
        }
        return map
    }

    /// The Bot dispatch driving this run, if any.
    public func drivingDispatch(for run: CliBoardRun) -> CliBoardDispatch? {
        dispatchByTeamRunId()[run.id]
    }

    /// The collaboration run associated with `dispatch.teamRunId`, if present on the board.
    public func linkedRun(for dispatch: CliBoardDispatch) -> CliBoardRun? {
        guard let runId = dispatch.teamRunId, !runId.isEmpty else { return nil }
        return runs.first { $0.id == runId }
    }

    /// Sidebar badge count for the 「任务」 entry, calculated solely from already-loaded `attention` and `teams`
    /// without fetching `/api/cli-agents/board`.
    /// = sessions with an open dispatch (`running` / `reviewing` / `needs_user`) + live runs (`active` / `paused`).
    public static func openBadgeCount(attention: CliAttentionSnapshot?, teams: [CliTeamRunView]) -> Int {
        let openDispatches = attention?.byKey.values.filter { view in
            guard let dispatch = view.dispatch else { return false }
            switch dispatch.status {
            case .running, .reviewing, .needsUser: return true
            }
        }.count ?? 0
        var seenRunIds = Set<String>()
        var liveRuns = 0
        for run in teams where run.status.isLive {
            if seenRunIds.insert(run.id).inserted { liveRuns += 1 }
        }
        return openDispatches + liveRuns
    }

    /// Concise Chinese relative timestamp (`刚刚` / `n 分钟前` / `n 小时前` / `n 天前`).
    public static func relativeTime(_ timestampMs: Int, now nowMs: Int) -> String {
        guard timestampMs > 0 else { return "" }
        let diff = max(0, nowMs - timestampMs)
        if diff < 60_000 { return "刚刚" }
        if diff < 3_600_000 { return "\(diff / 60_000) 分钟前" }
        if diff < 86_400_000 { return "\(diff / 3_600_000) 小时前" }
        return "\(diff / 86_400_000) 天前"
    }
}
