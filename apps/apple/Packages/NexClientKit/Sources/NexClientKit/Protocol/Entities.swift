import Foundation

/// Parses a JSON text column (`policy_json`, `arguments_json`, ...). Nil for nil, empty or invalid text.
func parseJSONText(_ raw: String?) -> JSONValue? {
    guard let raw, let data = raw.data(using: .utf8) else { return nil }
    return try? JSONDecoder().decode(JSONValue.self, from: data)
}

/// Pretty-prints JSON text (sorted keys); returns the input unchanged when it is not JSON.
public func prettyJSON(_ raw: String) -> String {
    guard let value = parseJSONText(raw) else { return raw }
    return prettyJSON(value) ?? raw
}
public func prettyJSON(_ value: JSONValue) -> String? {
    let encoder = JSONEncoder(); encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
    return (try? encoder.encode(value)).flatMap { String(data: $0, encoding: .utf8) }
}

// MARK: - Routines

public enum ScheduleKind: String, Sendable, Codable, CaseIterable {
    case daily, interval, once
    /// Select labels of the web editor.
    public var title: String { switch self { case .daily: "每天"; case .interval: "固定间隔"; case .once: "指定时间执行一次" } }
}

public enum RoutineTaskKind: String, Sendable, Codable, CaseIterable {
    case reminder, monitor, report, action
    public var title: String { switch self { case .reminder: "提醒"; case .monitor: "巡检"; case .report: "汇总"; case .action: "执行" } }
    public static func defaultKind(for schedule: ScheduleKind) -> Self {
        switch schedule { case .once: .reminder; case .interval: .monitor; case .daily: .report }
    }
}

/// `routines[]`: a scheduled prompt of one bot. Echo ``version`` on edit and toggle.
public struct Routine: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var botID: String { row.string("bot_id") ?? "" }
    public var name: String { row.string("name") ?? "" }
    public var prompt: String { row.string("prompt") ?? "" }
    public var scheduleKind: ScheduleKind { ScheduleKind(rawValue: row.string("schedule_kind") ?? "") ?? .daily }
    public var intervalMs: Int { row.int("interval_ms") ?? 0 }
    public var intervalMinutes: Int { intervalMs / 60_000 }
    /// "HH:mm" for daily routines.
    public var localTime: String? { row.string("local_time") }
    public var timeZone: String { row.string("time_zone") ?? TimeZone.current.identifier }
    public var enabled: Bool { row.bool("enabled") ?? false }
    public var nextDueAt: Date? { dateFromMilliseconds(row.double("next_due_at")) }
    public var runAt: Date? { dateFromMilliseconds(row.double("run_at")) ?? nextDueAt }
    public var taskKind: RoutineTaskKind { RoutineTaskKind(rawValue: row.string("task_kind") ?? "") ?? .defaultKind(for: scheduleKind) }
    public var nextDueText: String { nextDueAt.map { "下次 · \(TimeFormat.formatTime($0))" } ?? "暂无下次执行" }
    public var version: Int { row.int("version") ?? 1 }
    public var createdAt: Date? { dateFromMilliseconds(row.double("created_at")) }
    /// 每天 09:00 · Asia/Shanghai / 每 60 分钟 / 一次性任务.
    public var label: String { routineLabel(self) }
}

/// Port of the web `routineLabel`.
public func routineLabel(_ routine: Routine) -> String {
    switch routine.scheduleKind {
    case .daily: "每天 \(routine.localTime ?? "") · \(routine.timeZone)"
    case .interval: "每 \(routine.intervalMinutes) 分钟"
    case .once: "一次性任务"
    }
}

/// `occurrences[]`: one scheduled or manual run of a routine, joined with the routine's `bot_id` and `name`.
public struct RoutineOccurrence: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var routineID: String { row.string("routine_id") ?? "" }
    public var routineVersion: Int { row.int("routine_version") ?? 0 }
    public var scheduledAt: Date? { dateFromMilliseconds(row.double("scheduled_at")) }
    /// `pending`, `running`, `retrying`, `succeeded`, `failed`, `cancelled` or `skipped`.
    public var status: String { row.string("status") ?? "" }
    public var taskStatus: String? { row.string("task_status") }
    public var displayStatus: String {
        if status == "skipped" || status == "retrying" { return status }
        return taskStatus.flatMap { $0.isEmpty ? nil : $0 } ?? status
    }
    public static let activeTaskStatuses: Set<String> = ["queued", "running", "retrying", "awaiting_approval", "paused", "needs_reconciliation"]
    public var statusText: String { ToolLabels.statusText(displayStatus) }
    public var prompt: String { row.string("prompt") ?? "" }
    public var reason: String? { row.string("reason") }
    public var taskKind: RoutineTaskKind? { row.string("task_kind").flatMap(RoutineTaskKind.init(rawValue:)) }
    public var startedAt: Date? { dateFromMilliseconds(row.double("started_at")) }
    public var finishedAt: Date? { dateFromMilliseconds(row.double("finished_at")) }
    public var attempt: Int { row.int("attempt") ?? 0 }
    public var maxAttempts: Int { row.int("max_attempts") ?? 5 }
    public var retryAt: Date? { dateFromMilliseconds(row.double("retry_at")) }
    public var taskID: String? { row.string("task_id") }
    public var botID: String { row.string("bot_id") ?? "" }
    public var name: String { row.string("name") ?? "" }
    /// "已完成 · 10/17 09:00" as in the web 最近执行 list.
    public var summary: String { "\(statusText) · \(scheduledAt.map { TimeFormat.formatTime($0) } ?? "")" }
}

/// Isolated subagent run returned by `GET /api/routines/occurrence`.
public struct RoutineOccurrenceDetail: Decodable, Sendable {
    public let occurrence: RoutineOccurrence
    public let task: AgentTask?
    public let messages: [AgentMessage]
    public let steps: [ToolStep]
    public let streaming: String
    public var status: String {
        if occurrence.status == "skipped" || occurrence.status == "retrying" { return occurrence.status }
        if let status = task?.status, !status.isEmpty { return status }
        return occurrence.displayStatus
    }
    public var resultSummary: String {
        let text = task?.row.string("result_summary") ?? ""
        return status == "failed" && !text.isEmpty ? FailureText.message(text) : text
    }
}

// MARK: - Background jobs

public struct JobHistoryPage: Decodable, Sendable {
    public let jobs: [Job]
    public let nextOffset: Int?
}

public struct JobArchiveReceipt: Decodable, Sendable {
    public struct Change: Decodable, Sendable { public let id: String }
    public struct Skipped: Decodable, Sendable { public let id: String; public let reason: String }
    public let batchId: String
    public let changed: [Change]
    public let skipped: [Skipped]
}

/// `jobs[]`: long work the main chat handed to its own conversation. Core derives ``stage``; clients never compute it.
public struct Job: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var botID: String { row.string("botId") ?? "" }
    public var title: String { row.string("title") ?? "" }
    /// `approval`, `question`, `review`, `blocked`, `failed`, `queued`, `running`, `done`, `dropped` or `stopped`.
    public var stage: String { row.string("stage") ?? "" }
    public var taskID: String? { row.string("taskId") }
    public var todoID: String? { row.string("todoId") }
    public var todoVersion: Int? { row.int("todoVersion") }
    public var progress: String? { row.string("progress").flatMap { $0.isEmpty ? nil : $0 } }
    public var latestReport: JobReport? { row["latestReport"]?.objectValue.map(JobReport.init) }
    public var createdAt: Date? { dateFromMilliseconds(row.double("createdAt")) }
    /// Nil while the job still needs the assistant or the user.
    public var endedAt: Date? { dateFromMilliseconds(row.double("endedAt")) }
    /// Still needs the assistant or the user (running, queued, approval, question, review, blocked, failed).
    public var isOpen: Bool { endedAt == nil && stage != "stopped" }
    /// Running or about to run: the assistant counts as working.
    public var isBusy: Bool { ["running", "queued", "approval"].contains(stage) }
    /// Its report card may still offer 停止. Failed jobs offer 重试/查看 instead.
    public var isStoppable: Bool { row["canStop"]?.boolValue ?? ["running", "queued", "approval", "question", "blocked"].contains(stage) }
    public var archiveVersion: Int? { row.int("version") }
    public var archivedAt: Date? { dateFromMilliseconds(row.double("archivedAt")) }
    public var canArchive: Bool { row["canArchive"]?.boolValue == true }
    public var canRestore: Bool { row["canRestore"]?.boolValue == true }
    /// True when this job originated inside a silent external group chat (Feishu / WeCom group).
    public var isExternalGroup: Bool { row.bool("externalGroup") ?? (row.int("externalGroup") == 1) }
    /// Set when this job is one part of a request that was split up.
    public var splitID: String? { row.string("splitId") }
    /// Its latest picture, for the split's card.
    public var visualID: String? { row.string("visualId") }
    /// The lasting assistant the user made of this helper; it may have been removed since.
    public var keptBotID: String? { row.string("keptBotId") }
    public var isFinished: Bool { stage == "done" || stage == "review" }
    public var stageText: String { Job.stageText(stage) }
    public static func stageText(_ stage: String) -> String {
        switch stage {
        case "approval": "等待批准"
        case "question": "等待你回答"
        case "review": "待验收"
        case "blocked": "受阻"
        case "failed": "失败"
        case "queued": "排队中"
        case "running": "执行中"
        case "done": "已完成"
        case "dropped": "无需处理"
        case "stopped": "已停止"
        default: stage
        }
    }
}

/// One request split into parts that run at the same time (`split` on its message). A single card shows them all.
public struct JobSplit: Sendable, Hashable, Identifiable {
    public enum Tone: Sendable { case running, waiting, done, idle }
    public let id: String
    public let title: String
    public let stopped: Bool
    public let parts: [Job]
    public init?(row: Row?) {
        guard let row, let id = row.string("id"), let parts = row["parts"]?.arrayValue else { return nil }
        self.init(id: id, title: row.string("title") ?? "", stopped: row["stopped"]?.boolValue == true, parts: parts.compactMap(\.objectValue).map(Job.init))
    }
    public init(id: String, title: String, stopped: Bool, parts: [Job]) {
        self.id = id; self.title = title; self.stopped = stopped; self.parts = parts
    }
    /// The message holds the parts as of its last load; the workspace's live jobs win.
    public func live(_ job: (String) -> Job?) -> JobSplit {
        JobSplit(id: id, title: title, stopped: stopped, parts: parts.map { job($0.id) ?? $0 })
    }
    public var state: (label: String, tone: Tone) {
        let busy = parts.filter(\.isBusy).count, done = parts.filter(\.isFinished).count
        if parts.contains(where: { $0.stage == "question" || $0.stage == "approval" }) { return ("等你定", .waiting) }
        if busy > 0 { return ("\(busy) 份在做", .running) }
        if done == parts.count { return ("做好了", .done) }
        if done > 0 { return ("做好 \(done) 份", .done) }
        return (stopped || parts.allSatisfy { $0.stage == "stopped" } ? "停了" : "没做成", .idle)
    }
    public var canStop: Bool { !stopped && parts.contains(where: \.isBusy) }
}

/// `GET /api/jobs/visual`: a self-contained page or the path of a generated image.
public struct JobVisual: Decodable, Sendable {
    public let html: String?
    public let image: String?
    public var imageID: String? { image?.split(separator: "/").last.map(String.init) }
}

/// A job's latest report as part of ``Job``.
public struct JobReport: Sendable, Hashable {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var id: String { row.string("id") ?? "" }
    /// `ready`, `question`, `blocked`, `failed` or `dropped`.
    public var state: String { row.string("state") ?? "" }
    public var summary: String {
        let text = row.string("summary") ?? ""
        return state == "failed" ? FailureText.message(text) : text
    }
    public var question: String? { row.string("question") }
    public var messageID: String? { row.string("messageId") }
}

/// `GET /api/jobs/detail`: a job's execution over all its rounds.
public struct JobDetail: Decodable, Sendable {
    public let job: Job
    public let task: AgentTask?
    public let tasks: [AgentTask]
    public let messages: [AgentMessage]
    public let steps: [ToolStep]
    public let reports: [JobRoundReport]
    public let streaming: String
}

/// One round's report in ``JobDetail``.
public struct JobRoundReport: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var taskID: String? { row.string("task_id") }
    public var state: String { row.string("state") ?? "" }
    public var summary: String {
        let text = row.string("summary") ?? ""
        return state == "failed" ? FailureText.message(text) : text
    }
    public var question: String? { row.string("question").flatMap { $0.isEmpty ? nil : $0 } }
    public var automatic: Bool { row.int("automatic") == 1 }
    public var createdAt: Date? { dateFromMilliseconds(row.double("created_at")) }
}

// MARK: - Connectors

/// One tool of a connector's catalog.
public struct ConnectorTool: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var name: String { row.string("name") ?? "" }
    public var id: String { name }
    public var toolDescription: String { row.string("description") ?? "" }
    /// Web fallback text when empty: 服务未提供工具说明.
    public var displayDescription: String { toolDescription.isEmpty ? "服务未提供工具说明" : toolDescription }
    public var inputSchema: JSONValue? { row["inputSchema"] }
    public var inputSchemaText: String { inputSchema.flatMap(prettyJSON) ?? "" }
}

/// Tools of one connector that one bot may call.
public struct ConnectorGrant: Sendable, Hashable, Codable {
    public var botID: String
    public var tools: [String]
    public init(botID: String, tools: [String]) { self.botID = botID; self.tools = tools }
}

/// `connectors[]`. Never carries the token. Echo ``version`` on every mutation.
public struct ConnectorView: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var provider: String { row.string("provider") ?? "mcp" }
    public var isGmail: Bool { provider == "gmail" }
    public var isGithub: Bool { provider == "github" }
    public var account: String? { row.string("account") }
    public var name: String { row.string("name") ?? "" }
    public var url: String { row.string("url") ?? "" }
    /// `mcp` (generic remote) or `feishu` (managed card; hidden from the MCP editor).
    public var kind: String { row.string("kind") ?? "mcp" }
    /// `http` (Streamable HTTP) or `sse`.
    public var transport: String { row.string("transport") == "sse" ? "sse" : "http" }
    public var transportLabel: String { transport == "sse" ? "SSE" : "Streamable HTTP" }
    public var enabled: Bool { row.bool("enabled") ?? true }
    public var version: Int { row.int("version") ?? 1 }
    public var hasToken: Bool { row.bool("hasToken") ?? false }
    public var tools: [ConnectorTool] { row["tools"]?.arrayValue?.compactMap(\.objectValue).map(ConnectorTool.init) ?? [] }
    /// Last successful test time; nil while untested.
    public var checkedAt: Date? { dateFromMilliseconds(row.double("checkedAt")) }
    public var error: String? { row.string("error").flatMap { $0.isEmpty ? nil : $0 } }
    public var grants: [ConnectorGrant] {
        row["grants"]?.arrayValue?.compactMap(\.objectValue).map {
            ConnectorGrant(botID: $0.string("botId") ?? "", tools: $0["tools"]?.arrayValue?.compactMap(\.stringValue) ?? [])
        } ?? []
    }
    public func grant(for botID: String) -> ConnectorGrant? { grants.first { $0.botID == botID } }
    /// List subtitle: 已停用 / 需要检查 / N 个工具 / 尚未测试.
    public var subtitle: String { !enabled ? "已停用" : error != nil ? "需要检查" : checkedAt != nil ? "\(tools.count) 个工具" : "尚未测试" }
    /// Detail chip: 已停用 / 连接异常 / 连接测试通过 / 等待测试.
    public var statusChip: String { !enabled ? "已停用" : (isGmail || isGithub) && !hasToken ? "需要重新授权" : error != nil ? "连接异常" : checkedAt != nil ? (isGmail || isGithub ? "已连接" : "连接测试通过") : "等待测试" }
    public var isReady: Bool { enabled && checkedAt != nil && error == nil && (provider == "mcp" || hasToken) }
    /// `Bearer Token · 已加密保存` or `无需令牌`.
    public var authLabel: String { isGmail ? "搜索和读取邮件" : isGithub ? "仓库、PR、CI 与 issue" : hasToken ? "Bearer Token · 已加密保存" : "无需令牌" }
}

// MARK: - Devices and node

/// `devices[]`. ``online`` comes from `onlineDevices`.
public struct Device: RowBacked {
    public let row: Row
    public let online: Bool
    public init(row: Row) { self.row = row; online = false }
    public init(row: Row, online: Bool) { self.row = row; self.online = online }
    public var name: String { row.string("name") ?? "" }
    public var platform: String? { row.string("platform") }
    /// `bound` or `revoked`.
    public var status: String { row.string("status") ?? "bound" }
    public var isBound: Bool { status != "revoked" }
    public var isRevoked: Bool { status == "revoked" }
    public var capabilities: JSONValue? { parseJSONText(row.string("capabilities_json")) ?? row["capabilities_json"] }
    /// 已撤销 / 在线 / 离线.
    public var statusText: String { isRevoked ? "已撤销" : online ? "在线" : "离线" }
}

/// `{deviceId, token}` returned once by `devices`. The token is shown only now.
public struct DevicePairing: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var deviceID: String { row.string("deviceId") ?? "" }
    public var token: String { row.string("token") ?? "" }
}

/// A device call interrupted by a restart. It is never replayed; the user confirms it stopped.
public struct UnknownCall: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var callID: String { row.string("call_id") ?? "" }
    public var id: String { callID }
    public var capability: String { row.string("capability") ?? "" }
    public var argumentsJSON: String { row.string("arguments_json") ?? "" }
    public var argumentsText: String { prettyJSON(argumentsJSON) }
    public var version: Int { row.int("version") ?? 0 }
}

/// `node`: the host-device node. Changing it needs a loopback client; remote clients show it read-only.
public struct NodeState: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var id: String { deviceID }
    public var status: String { row.string("status") ?? "" }
    public var origin: String { row.string("origin") ?? "" }
    /// Directory the backend may read; empty when unrestricted.
    public var root: String { row.string("root") ?? "" }
    public var exec: Bool { row.bool("exec") ?? false }
    public var computer: Bool { row.bool("computer") ?? false }
    public var computerSupported: Bool { row.bool("computerSupported") ?? false }
    public var deviceID: String { row.string("deviceId") ?? "" }
    public var connected: Bool { row.bool("connected") ?? false }
    public var unknownCalls: [UnknownCall] { row["unknownCalls"]?.arrayValue?.compactMap(\.objectValue).map(UnknownCall.init) ?? [] }
    /// True when Core runs with `hostDevice:false` (the user brings their own devices).
    public var hosted: Bool { row.bool("hosted") ?? false }
    /// 连接状态：ready · 终端可用 · 窗口控制暂不支持
    public var summary: String {
        "连接状态：\(status) · 终端\(exec ? "可用" : "不可用") · 窗口控制\(computerSupported ? "可用" : "暂不支持")"
    }
}

// MARK: - Model and memory service

/// `config`: the model connection. Absent from the state until configured. The API key is never returned.
public struct ModelConfig: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    /// `openai` or `anthropic`.
    public var providerID: String { row.string("provider_id") ?? "openai" }
    public var endpoint: String { row.string("endpoint") ?? "" }
    public var defaultModel: String { row.string("default_model") ?? "" }
    public var configured: Bool { row.bool("configured") ?? true }
}


// MARK: - Memory, journal, usage, delegation

/// `memories[]`: a long-term memory document. Echo ``version`` on edit and delete.
public struct Memory: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    /// `bot` (private) or `workspace` (shared with all agents).
    public var scope: String { row.string("scope") ?? "bot" }
    public var isShared: Bool { scope == "workspace" }
    /// Null for workspace memories.
    public var botID: String? { row.string("bot_id") }
    public var title: String { row.string("title") ?? "" }
    public var version: Int { row.int("version") ?? 1 }
    public var updatedAt: Date? { dateFromMilliseconds(row.double("updated_at")) }
    public var content: String { row.string("content") ?? "" }
    /// 所有助手共享 / 仅当前助手.
    public var scopeLabel: String { isShared ? "所有助手共享" : "仅当前助手" }
}

/// `journal[]`: a finished task's record.
public struct JournalEntry: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var taskID: String { row.string("task_id") ?? "" }
    public var id: String { taskID }
    public var botID: String { row.string("bot_id") ?? "" }
    public var objective: String { row.string("objective") ?? "" }
    public var result: String { row.string("result") ?? "" }
    public var createdAt: Date? { dateFromMilliseconds(row.double("created_at")) }
}

/// `usage[]`: model usage per bot.
public struct Usage: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var botID: String { row.string("bot_id") ?? "" }
    public var id: String { botID }
    public var calls: Int { row.int("calls") ?? 0 }
    public var inputTokens: Int { row.int("input_tokens") ?? 0 }
    public var outputTokens: Int { row.int("output_tokens") ?? 0 }
    public var compactInputTokens: String { Self.compactTokens(inputTokens) }
    public var compactOutputTokens: String { Self.compactTokens(outputTokens) }

    /// 950, 47.5K, 475K, 1M, 2.3B: the one token unit every screen uses.
    static func compactTokens(_ tokens: Int) -> String {
        guard tokens >= 1_000 else { return String(tokens) }
        let unit: (scale: Double, suffix: String)
        if tokens >= 1_000_000_000 {
            unit = (1_000_000_000, "B")
        } else if tokens >= 1_000_000 {
            unit = (1_000_000, "M")
        } else {
            unit = (1_000, "K")
        }
        let value = Double(tokens) / unit.scale
        let digits = value >= 100 ? 0 : 1
        let number = value.formatted(.number.precision(.fractionLength(0...digits)).grouping(.never).locale(Locale(identifier: "en_US_POSIX")))
        return number + unit.suffix
    }
}

/// `delegations[]`: an agent-to-agent hand-off (`a2a_messages`).
public struct Delegation: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var callID: String { row.string("call_id") ?? "" }
    public var parentTaskID: String { row.string("parent_task_id") ?? "" }
    public var senderBotID: String { row.string("sender_bot_id") ?? "" }
    public var receiverBotID: String { row.string("receiver_bot_id") ?? "" }
    public var childConversationID: String? { row.string("child_conversation_id") }
    public var childTaskID: String? { row.string("child_task_id") }
    public var rootTaskID: String? { row.string("root_task_id") }
    public var depth: Int { row.int("depth") ?? 0 }
    public var status: String { row.string("status") ?? "" }
    public var payload: String? { row.string("payload") }
    public var result: String? { row.string("result") }
    public var createdAt: Date? { dateFromMilliseconds(row.double("created_at")) }
    public var finishedAt: Date? { dateFromMilliseconds(row.double("finished_at")) }
}

extension WorkspaceState {
    /// Port of the web "waiting on a peer" lookup: bots reachable from `botID`'s unfinished tasks through up to three
    /// delegation levels that have a pending approval. Returns the peer bot ids.
    public func peersAwaitingApproval(for botID: String) -> [String] {
        var tasks = Set(unfinishedTasks(botID: botID).filter { !$0.isExternalGroup }.map(\.id)), peers: [String] = []
        for _ in 0..<3 {
            var next = Set<String>()
            for d in delegations where tasks.contains(d.parentTaskID) {
                if let child = d.childTaskID { next.insert(child) }
                if let child = d.childTaskID, approvals.contains(where: { $0.taskID == child && !$0.isExternalGroup }), !peers.contains(d.receiverBotID) { peers.append(d.receiverBotID) }
            }
            if next.isEmpty { break }
            tasks = next
        }
        return peers
    }
}
