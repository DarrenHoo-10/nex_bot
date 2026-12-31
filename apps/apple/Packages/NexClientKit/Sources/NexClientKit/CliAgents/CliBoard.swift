import CryptoKit
import Foundation

// Agent area phase 3: Task overview ("任务") models, lossy wire decoders and pure helpers.
// Ported from `shared/cli-board.ts`.

public enum CliBoardDispatchStatus: String, Codable, Sendable, Hashable, CaseIterable {
    case running
    case completed
    case failed
    case needsUser = "needs_user"
    case cancelled
    // Older Cores sent these instead of a terminal result.
    case accepted
    case reviewing

    public var isOpen: Bool {
        self == .running || self == .needsUser
    }

    func resolved(reason: String? = nil) -> Self {
        switch self {
        case .reviewing where reason == "error": .failed
        case .reviewing where reason == "interrupted": .cancelled
        case .reviewing, .accepted: .completed
        default: self
        }
    }

    private enum ReasonKeys: String, CodingKey {
        case resultReason, reason
        case legacyReason = "result_reason"
    }

    static func resultReason(from decoder: Decoder) -> String? {
        guard let c = try? decoder.container(keyedBy: ReasonKeys.self) else { return nil }
        for key in [ReasonKeys.resultReason, .legacyReason, .reason] {
            if let value = try? c.decode(String.self, forKey: key), !value.isEmpty { return value }
        }
        return nil
    }

    public var label: String {
        switch self {
        case .running: "派活中"
        case .completed, .accepted, .reviewing: "已完成"
        case .failed: "失败"
        case .needsUser: "待你决定"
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

public enum CliBoardWaitingKind: String, Codable, Sendable, Hashable, CaseIterable {
    case request
    case decide
    case error
}

/// One online, visible session waiting on the user in `GET /api/cli-agents/board`.
public struct CliBoardWaitingItem: Sendable, Hashable, Identifiable, Decodable {
    public var id: String
    public var sessionKey: CliSessionKey
    public var sessionTitle: String
    public var kind: CliBoardWaitingKind
    /// Verbatim prompt/summary shown to the user: tool + summary, first question, dispatch question, or error summary.
    public var text: String
    /// Core epoch ms when the item started waiting.
    public var since: Int
    /// Present when `kind == .request` is backed by a pending request in `hub.requests`.
    public var requestId: String?
    public var requestKind: CliRequestKind?
    public var tool: String?
    /// Untruncated first question text (used as the key for `POST /api/cli-agents/answer`).
    public var question: String?
    /// Preset option labels of the first question when `requestKind == .question`.
    public var options: [String]
    /// True when a `question` request has exactly one single-select question with preset options.
    public var singleChoice: Bool
    /// Bot dispatch id when `kind == .decide`.
    public var dispatchId: String?
    public var questionId: String?
    public var decisionOptions: [BotCollaboration.Option] = []
    public var decision: BotCollaboration.Question? {
        guard kind == .decide, let dispatchId, let questionId, !questionId.isEmpty, !decisionOptions.isEmpty else { return nil }
        return .init(dispatchID: dispatchId, questionID: questionId, text: question ?? text, options: decisionOptions)
    }

    public var kindLabel: String {
        switch kind {
        case .decide: "待你决定"
        case .error: "出错"
        case .request:
            switch requestKind {
            case .permission: tool == CliRequest.messageConfirmationTool ? CliRequest.messageConfirmationTitle : "待审批"
            case .question: "提问"
            case .secretFill, .secretReveal: "密钥"
            case nil: "等你处理"
            }
        }
    }

    public var isPermissionRequest: Bool {
        kind == .request && requestKind == .permission && !(requestId?.isEmpty ?? true)
    }

    public var isSingleChoiceQuestion: Bool {
        kind == .request && requestKind == .question && singleChoice
            && !(requestId?.isEmpty ?? true) && !(question?.isEmpty ?? true) && !options.isEmpty
    }

    public var isSecretRequest: Bool {
        kind == .request && (requestKind == .secretFill || requestKind == .secretReveal)
    }

    public init(
        id: String,
        sessionKey: CliSessionKey,
        sessionTitle: String = "",
        kind: CliBoardWaitingKind,
        text: String,
        since: Int = 0,
        requestId: String? = nil,
        requestKind: CliRequestKind? = nil,
        tool: String? = nil,
        question: String? = nil,
        options: [String] = [],
        singleChoice: Bool = false,
        dispatchId: String? = nil,
        questionId: String? = nil,
        decisionOptions: [BotCollaboration.Option] = []
    ) {
        self.id = id
        self.sessionKey = sessionKey
        self.sessionTitle = sessionTitle
        self.kind = kind
        self.text = text
        self.since = max(0, since)
        self.requestId = requestId
        self.requestKind = requestKind
        self.tool = tool
        self.question = question
        self.options = options
        self.singleChoice = singleChoice && requestKind == .question && !(question?.isEmpty ?? true) && !options.isEmpty
        self.dispatchId = dispatchId
        self.questionId = questionId
        self.decisionOptions = decisionOptions
    }

    enum CodingKeys: String, CodingKey {
        case id, sessionKey, sessionTitle, kind, text, since, requestId, requestKind, tool, question, options, singleChoice, dispatchId, questionId
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let rawId = (try c.decode(String.self, forKey: .id)).trimmingCharacters(in: .whitespacesAndNewlines)
        let rawKey = (try c.decode(String.self, forKey: .sessionKey)).trimmingCharacters(in: .whitespacesAndNewlines)
        let rawText = (try c.decode(String.self, forKey: .text)).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !rawId.isEmpty, rawKey.split(separator: ":").count == 3, !rawText.isEmpty else {
            throw DecodingError.dataCorruptedError(forKey: .id, in: c, debugDescription: "invalid board waiting item")
        }
        kind = try c.decode(CliBoardWaitingKind.self, forKey: .kind)
        id = String(rawId.prefix(200))
        sessionKey = rawKey
        let rawTitle = (try? c.decodeIfPresent(String.self, forKey: .sessionTitle))?.trimmingCharacters(in: .whitespacesAndNewlines)
        sessionTitle = rawTitle.map { String($0.prefix(200)) } ?? ""
        text = String(rawText.prefix(CliBoard.waitingTextMax))
        since = max(0, (try? c.decodeIfPresent(Int.self, forKey: .since)) ?? 0)
        let rawReqId = (try? c.decodeIfPresent(String.self, forKey: .requestId))?.trimmingCharacters(in: .whitespacesAndNewlines)
        requestId = rawReqId?.isEmpty == false ? String(rawReqId!.prefix(128)) : nil
        requestKind = try? c.decodeIfPresent(CliRequestKind.self, forKey: .requestKind)
        let rawTool = (try? c.decodeIfPresent(String.self, forKey: .tool))?.trimmingCharacters(in: .whitespacesAndNewlines)
        tool = rawTool?.isEmpty == false ? String(rawTool!.prefix(200)) : nil
        let rawQuestion = try? c.decodeIfPresent(String.self, forKey: .question)
        if let rawQuestion, !rawQuestion.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            question = rawQuestion
        } else {
            question = nil
        }
        options = ((try? c.decodeIfPresent(LossyList<String>.self, forKey: .options))?.values ?? [])
            .filter { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
        let rawSingle = (try? c.decodeIfPresent(Bool.self, forKey: .singleChoice)) ?? false
        singleChoice = rawSingle && requestKind == .question && question != nil && !options.isEmpty
        if kind == .decide {
            questionId = try? c.decode(String.self, forKey: .questionId)
            decisionOptions = (try? c.decode(LossyList<BotCollaboration.Option>.self, forKey: .options))?.values ?? []
        }
        let rawDispatchId = (try? c.decodeIfPresent(String.self, forKey: .dispatchId))?.trimmingCharacters(in: .whitespacesAndNewlines)
        dispatchId = rawDispatchId?.isEmpty == false ? String(rawDispatchId!.prefix(128)) : nil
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
        self.status = status.resolved()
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
        let rawStatus = try c.decode(CliBoardDispatchStatus.self, forKey: .status)
        status = rawStatus.resolved(reason: CliBoardDispatchStatus.resultReason(from: decoder))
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

private extension KeyedDecodingContainer {
    /// An absent link denotes an older Core. Invalid links cannot be used for a fallback match.
    func boardLink(_ key: Key) throws -> String? {
        guard contains(key) else { return nil }
        let value = try decode(String.self, forKey: key)
        guard !value.isEmpty, value.count <= 128, value == value.trimmingCharacters(in: .whitespacesAndNewlines) else {
            throw DecodingError.dataCorruptedError(forKey: key, in: self, debugDescription: "invalid task board link")
        }
        return value
    }
}

/// One task inside a collaboration run on the task board.
public struct CliBoardTask: Sendable, Hashable, Identifiable, Decodable {
    public var id: String
    public var runId: String?
    public var dispatchId: String?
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
        runId: String? = nil,
        dispatchId: String? = nil,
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
        self.runId = runId
        self.dispatchId = dispatchId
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
        case id, runId, dispatchId, title, role, status, workerName, sessionKey, after, note, rounds, updatedAt
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let rawId = (try c.decode(String.self, forKey: .id)).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !rawId.isEmpty else {
            throw DecodingError.dataCorruptedError(forKey: .id, in: c, debugDescription: "empty board task id")
        }
        runId = try c.boardLink(.runId)
        dispatchId = try c.boardLink(.dispatchId)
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
    public var dispatchId: String?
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
        dispatchId: String? = nil,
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
        self.dispatchId = dispatchId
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
        case id, dispatchId, leadKey, title, status, summary, heldCount, tasks, createdAt, updatedAt, finishedAt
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
        dispatchId = try c.boardLink(.dispatchId)
        leadKey = rawLeadKey
        let rawTitle = (try? c.decodeIfPresent(String.self, forKey: .title))?.trimmingCharacters(in: .whitespacesAndNewlines)
        title = rawTitle?.isEmpty == false ? String(rawTitle!.prefix(200)) : "协作"
        let rawSummary = (try? c.decodeIfPresent(String.self, forKey: .summary))?.trimmingCharacters(in: .whitespacesAndNewlines)
        summary = rawSummary?.isEmpty == false ? String(rawSummary!.prefix(4000)) : nil
        if let n = try? c.decodeIfPresent(Int.self, forKey: .heldCount), n > 0 { heldCount = n } else { heldCount = nil }
        let decoded = (try? c.decodeIfPresent(LossyList<CliBoardTask>.self, forKey: .tasks))?.values ?? []
        tasks = decoded.filter { [id, dispatchId] task in
            (task.runId == nil || task.runId == id) && (task.dispatchId == nil || task.dispatchId == dispatchId)
        }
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
    public static let maxWaiting = 30
    public static let noteMax = 200
    public static let waitingTextMax = 1000
    public static let empty = CliBoard(dispatches: [], runs: [], waiting: [], at: 0)

    public var dispatches: [CliBoardDispatch]
    public var runs: [CliBoardRun]
    /// Online, visible sessions currently waiting on the user; newest `since` first.
    public var waiting: [CliBoardWaitingItem]
    /// Core's clock (epoch ms) when the board was read.
    public var at: Int

    public init(
        dispatches: [CliBoardDispatch] = [],
        runs: [CliBoardRun] = [],
        waiting: [CliBoardWaitingItem] = [],
        at: Int = 0
    ) {
        self.dispatches = dispatches
        self.runs = runs
        self.waiting = waiting
        self.at = max(0, at)
    }

    enum CodingKeys: String, CodingKey {
        case dispatches, runs, waiting, at
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        dispatches = (try? c.decodeIfPresent(LossyList<CliBoardDispatch>.self, forKey: .dispatches))?.values ?? []
        runs = (try? c.decodeIfPresent(LossyList<CliBoardRun>.self, forKey: .runs))?.values ?? []
        waiting = Array(((try? c.decodeIfPresent(LossyList<CliBoardWaitingItem>.self, forKey: .waiting))?.values ?? []).prefix(Self.maxWaiting))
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
    /// An explicit link takes priority. For legacy matches an open dispatch takes precedence over an ended one,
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
        // Never associate a reused session with a different dispatch when the
        // original one is outside the current board window.
        for run in runs {
            if let source = run.dispatchId {
                map[run.id] = dispatches.first { $0.id == source }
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
        if let runId = dispatch.teamRunId,
           let run = runs.first(where: { $0.id == runId }),
           run.dispatchId == nil || run.dispatchId == dispatch.id { return run }
        return runs.first { $0.dispatchId == dispatch.id }
    }

    /// Sidebar badge count for the 「任务」 entry, calculated solely from already-loaded `attention` and `teams`
    /// without fetching `/api/cli-agents/board`.
    /// = sessions with an open dispatch (`running` / `needs_user`) + live runs (`active` / `paused`).
    public static func openBadgeCount(attention: CliAttentionSnapshot?, teams: [CliTeamRunView]) -> Int {
        let openDispatches = attention?.byKey.values.filter { $0.dispatch?.status.isOpen == true }.count ?? 0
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

/// Pure state & UserDefaults persistence for 1-hour "稍后" snoozing of waiting items,
/// isolated per account scope (`nexbot.cliBoardSnooze:<coreId>`).
public enum CliBoardWaitingSnooze {
    public static let storageKey = "nexbot.cliBoardSnooze"
    public static let durationMs = 60 * 60 * 1000
    public static let maxEntries = 200

    public struct Entry: Codable, Sendable, Equatable {
        public var until: Int
        public var sig: String

        public init(until: Int, sig: String) {
            self.until = until
            self.sig = sig
        }
    }

    public static func storageKey(scope: String?) -> String {
        let trimmed = scope?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return trimmed.isEmpty ? storageKey : "\(storageKey):\(trimmed)"
    }

    public static func signature(for item: CliBoardWaitingItem) -> String {
        var parts: [String] = [
            item.id,
            item.sessionKey,
            item.kind.rawValue,
            item.requestId ?? "",
            item.requestKind?.rawValue ?? "",
            item.tool ?? "",
            item.dispatchId ?? "",
            item.question ?? "",
            item.options.joined(separator: "\u{1F}"),
            item.singleChoice ? "1" : "0",
            item.text,
            String(item.since),
        ]
        if let id = item.questionId { parts.append(id) }
        let data = (try? JSONEncoder().encode(parts)) ?? Data()
        return SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    public static func prune(_ entries: [String: Entry], now nowMs: Int) -> [String: Entry] {
        var live = entries.filter { !$0.key.isEmpty && $0.value.until > nowMs &&
            $0.value.sig.utf8.count == 64 && $0.value.sig.allSatisfy(\.isHexDigit) }
        if live.count > maxEntries {
            let kept = live.sorted { $0.value.until > $1.value.until }.prefix(maxEntries)
            live = Dictionary(uniqueKeysWithValues: kept.map { ($0.key, $0.value) })
        }
        return live
    }

    public static func isSnoozed(_ item: CliBoardWaitingItem, in entries: [String: Entry], now nowMs: Int) -> Bool {
        guard let entry = entries[item.id], entry.until > nowMs else { return false }
        return entry.sig == signature(for: item)
    }

    public static func snooze(
        _ item: CliBoardWaitingItem,
        in entries: [String: Entry],
        now nowMs: Int,
        durationMs: Int = Self.durationMs
    ) -> [String: Entry] {
        var next = prune(entries, now: nowMs)
        next[item.id] = Entry(until: nowMs + durationMs, sig: signature(for: item))
        return prune(next, now: nowMs)
    }

    public static func visible(
        _ items: [CliBoardWaitingItem],
        snoozed entries: [String: Entry],
        now nowMs: Int
    ) -> [CliBoardWaitingItem] {
        items.filter { !isSnoozed($0, in: entries, now: nowMs) }
    }

    public static func load(
        from defaults: UserDefaults = .standard,
        scope: String? = nil,
        now nowMs: Int
    ) -> [String: Entry] {
        let key = storageKey(scope: scope)
        let decoded: [String: Entry]
        if let data = defaults.data(forKey: key),
           let parsed = try? JSONDecoder().decode([String: Entry].self, from: data) {
            decoded = parsed
        } else if let text = defaults.string(forKey: key),
                  let data = text.data(using: .utf8),
                  let parsed = try? JSONDecoder().decode([String: Entry].self, from: data) {
            decoded = parsed
        } else {
            return [:]
        }
        let cleaned = prune(decoded, now: nowMs)
        if cleaned.count != decoded.count {
            save(cleaned, to: defaults, scope: scope, now: nowMs)
        }
        return cleaned
    }

    public static func save(
        _ entries: [String: Entry],
        to defaults: UserDefaults = .standard,
        scope: String? = nil,
        now nowMs: Int
    ) {
        let key = storageKey(scope: scope)
        let cleaned = prune(entries, now: nowMs)
        if cleaned.isEmpty {
            defaults.removeObject(forKey: key)
        } else if let data = try? JSONEncoder().encode(cleaned) {
            defaults.set(data, forKey: key)
        }
    }
}
