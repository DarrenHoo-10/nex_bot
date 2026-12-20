import Foundation

// MARK: - Task references (§9.6, shared/task-references.ts)

/// Source category of one piece of retrieved material attached under a NexBot reply.
public enum TaskReferenceKind: String, Codable, Sendable, Hashable {
    case document
    case memory
    case message
    case episode
    case attachment
    case web
}

/// Destination opened when tapping a reference card's source chip.
public enum TaskReferenceTarget: Sendable, Hashable {
    /// A knowledge library item (`document:<id>` or `memory:<id>`).
    case library(itemID: String)
    /// An uploaded chat attachment (`attachment:<id>`).
    case attachment(id: String, name: String)
    /// An external http(s) web page.
    case web(URL)
}

/// One piece of material a NexBot reply drew on.
public struct TaskReference: Sendable, Hashable {
    public let kind: TaskReferenceKind
    public let title: String
    public let excerpt: String
    /// Characters in the whole piece the excerpt comes from.
    public let chars: Int
    /// Display source label: 知识库, 长期记忆, 聊天记录, 会话归档, a file name or a host.
    public let source: String
    /// Raw target string: `document:<id>`, `memory:<id>`, `attachment:<id>`, or an http(s) URL.
    public let target: String?
    public let at: Date?

    public init(
        kind: TaskReferenceKind,
        title: String,
        excerpt: String,
        chars: Int,
        source: String,
        target: String? = nil,
        at: Date? = nil
    ) {
        self.kind = kind
        self.title = title
        self.excerpt = excerpt
        self.chars = chars
        self.source = source
        self.target = target
        self.at = at
    }

    public init?(row: Row) {
        guard let kind = row.string("kind").flatMap(TaskReferenceKind.init(rawValue:)),
              let title = row.string("title"), !title.isEmpty,
              let excerpt = row.string("excerpt") else { return nil }
        self.kind = kind
        self.title = title
        self.excerpt = excerpt
        self.chars = row.int("chars") ?? 0
        self.source = row.string("source") ?? ""
        self.target = row.string("target").flatMap { $0.isEmpty ? nil : $0 }
        self.at = dateFromMilliseconds(row.double("at"))
    }

    /// Parsed actionable target for the source chip; nil for non-clickable sources (聊天记录, 会话归档).
    public var openTarget: TaskReferenceTarget? {
        guard let target, !target.isEmpty else { return nil }
        if target.hasPrefix("document:") || target.hasPrefix("memory:") {
            return .library(itemID: target)
        }
        if target.hasPrefix("attachment:") {
            let id = String(target.dropFirst("attachment:".count))
            guard !id.isEmpty else { return nil }
            return .attachment(id: id, name: source.isEmpty ? title : source)
        }
        if (target.hasPrefix("http://") || target.hasPrefix("https://")), let url = URL(string: target) {
            return .web(url)
        }
        return nil
    }
}

/// The `references` payload attached to an assistant `AgentMessage`.
public struct TaskReferences: Sendable, Hashable {
    public let items: [TaskReference]
    public let total: Int

    public init(items: [TaskReference], total: Int) {
        self.items = items
        self.total = total
    }

    public init?(row: Row?) {
        guard let row else { return nil }
        let items = row["items"]?.arrayValue?.compactMap(\.objectValue).compactMap(TaskReference.init(row:)) ?? []
        let total = row.int("total") ?? items.count
        guard total > 0 else { return nil }
        self.items = items
        self.total = total
    }
}

// MARK: - Task asks (§11.11–11.12, shared/task-asks.ts)

/// One option of a recommendation card (`ask.choice`).
public struct AskOption: Sendable, Hashable {
    public let label: String
    public let detail: String?

    public init(label: String, detail: String? = nil) {
        self.label = label
        self.detail = detail
    }

    public init?(row: Row) {
        guard let rawLabel = row.string("label") else { return nil }
        let label = rawLabel.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !label.isEmpty else { return nil }
        let rawDetail = row.string("detail")?.trimmingCharacters(in: .whitespacesAndNewlines)
        self.label = label
        self.detail = (rawDetail?.isEmpty == false) ? rawDetail : nil
    }
}

/// Which Settings screen a connection request (`ask.connect`) opens.
public enum TaskAskConnectDestination: String, Sendable, Hashable {
    case model
    case secrets
    case devices
    case connectors

    /// Matches Web `connectAsk` in `src/personal/AgentDesktop.tsx`.
    public static func destination(for tool: String) -> Self {
        if tool.range(of: #"模型|model|api ?key"#, options: [.regularExpression, .caseInsensitive]) != nil {
            return .model
        }
        if tool.range(of: #"密钥|secret|token"#, options: [.regularExpression, .caseInsensitive]) != nil {
            return .secrets
        }
        if tool.range(of: #"设备|电脑|手机|device"#, options: [.regularExpression, .caseInsensitive]) != nil {
            return .devices
        }
        return .connectors
    }
}

public enum ToolApprovalDecision: Sendable, Equatable {
    case allowOnce, allowAlways, deny, discuss
}

/// A choice card can be settled without picking an option. Core supplies the same text to the model.
public struct TaskAskReply: Sendable, Equatable {
    public enum Action: String, Sendable, Codable { case discuss, skip }
    public let id: String
    public let action: Action

    public init(id: String, action: Action) {
        self.id = id
        self.action = action
    }

    public var text: String {
        switch action {
        case .discuss: "用户想先讨论，暂不执行，请等待用户的下一条消息。"
        case .skip: "用户跳过了本次提问，请按你的最佳判断继续。"
        }
    }
}

/// A card under a NexBot reply asking the owner for a choice or a missing connection.
public struct TaskAsk: Sendable, Hashable, Identifiable {
    public enum Payload: Sendable, Hashable {
        case choice(title: String, options: [AskOption], note: String?)
        case connect(tool: String, note: String, sources: [String])
    }

    public let id: String
    public let payload: Payload

    public init(id: String, payload: Payload) {
        self.id = id
        self.payload = payload
    }

    public var isChoice: Bool {
        if case .choice = payload { return true }
        return false
    }

    public var isConnect: Bool {
        if case .connect = payload { return true }
        return false
    }

    /// Message sent when the user picks an option (`shared/task-asks.ts`: `choiceAnswer`).
    public static func choiceAnswer(_ label: String) -> String { "选「\(label)」" }

    /// Message sent when the user clicks "连好了，继续" on a connection request card.
    public static func connectReadyAnswer(_ tool: String) -> String { "\(tool)已经连好了，继续吧。" }

    /// Message sent when the user clicks "不用了" on a connection request card.
    public static func connectDeclineAnswer(_ tool: String) -> String { "先不连接\(tool)，换个办法。" }

    public init?(row: Row) {
        guard let id = row.string("id"), !id.isEmpty,
              let kind = row.string("kind") else { return nil }
        switch kind {
        case "choice":
            guard let title = row.string("title"), !title.isEmpty else { return nil }
            let options = row["options"]?.arrayValue?.compactMap(\.objectValue).compactMap(AskOption.init(row:)) ?? []
            guard !options.isEmpty else { return nil }
            let rawNote = row.string("note")?.trimmingCharacters(in: .whitespacesAndNewlines)
            let note = (rawNote?.isEmpty == false) ? rawNote : nil
            self.init(id: id, payload: .choice(title: title, options: options, note: note))
        case "connect":
            guard let tool = row.string("tool"), !tool.isEmpty else { return nil }
            let note = row.string("note") ?? ""
            let sources = row["sources"]?.arrayValue?.compactMap(\.stringValue).filter { !$0.isEmpty } ?? []
            self.init(id: id, payload: .connect(tool: tool, note: note, sources: sources))
        default:
            return nil
        }
    }
}

// MARK: - NexBot task plans (§4.2, server/personal-os/task-plans.ts)

public enum PlanStepState: String, Codable, Sendable, Hashable {
    case todo
    case running
    case done
    case failed
    case stopped

    public var label: String {
        switch self {
        case .todo: "待办"
        case .running: "进行中"
        case .done: "已完成"
        case .failed: "失败"
        case .stopped: "已停止"
        }
    }
}

public enum NexBotPlanStatus: String, Codable, Sendable, Hashable {
    case waiting
    case running
    case done
    case stopped
    case rejected
    case failed

    public var isLive: Bool { self == .waiting || self == .running }

    public var label: String {
        switch self {
        case .waiting: "等你批准"
        case .running: "运行中"
        case .done: "已完成"
        case .stopped: "已停止"
        case .rejected: "已拒绝"
        case .failed: "失败"
        }
    }
}

/// One step inside a `NexBotPlan`.
public struct NexBotPlanStep: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var title: String { row.string("title") ?? "" }
    public var detail: String? { row.string("detail").flatMap { $0.isEmpty ? nil : $0 } }
    public var note: String? { row.string("note").flatMap { $0.isEmpty ? nil : $0 } }
    public var state: PlanStepState { row.string("state").flatMap(PlanStepState.init(rawValue:)) ?? .todo }
}

/// A task plan proposed by `plan.propose` and updated by `plan.update` (`plans[]` of `/api/state`).
public struct NexBotPlan: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var id: String { callID.isEmpty ? taskID : callID }
    public var taskID: String { row.string("taskId") ?? "" }
    public var botID: String { row.string("botId") ?? "" }
    public var callID: String { row.string("callId") ?? "" }
    public var title: String { row.string("title") ?? "" }
    public var note: String? { row.string("note").flatMap { $0.isEmpty ? nil : $0 } }
    public var status: NexBotPlanStatus { row.string("status").flatMap(NexBotPlanStatus.init(rawValue:)) ?? .running }
    public var steps: [NexBotPlanStep] {
        row["steps"]?.arrayValue?.compactMap(\.objectValue).map(NexBotPlanStep.init) ?? []
    }
    public var summary: String? { row.string("summary").flatMap { $0.isEmpty ? nil : $0 } }
    public var approvalID: String? { row.string("approvalId").flatMap { $0.isEmpty ? nil : $0 } }
    public var argumentHash: String? { row.string("argumentHash").flatMap { $0.isEmpty ? nil : $0 } }
    public var startedAtMs: Double { row.double("startedAt") ?? 0 }
    public var endedAtMs: Double? { row.double("endedAt") }
    public var startedAt: Date? { dateFromMilliseconds(row.double("startedAt")) }
    public var endedAt: Date? { dateFromMilliseconds(row.double("endedAt")) }
    public var isLive: Bool { status.isLive }
    public var doneCount: Int { steps.filter { $0.state == .done }.count }
    public var currentStepNumber: Int {
        if let runningIndex = steps.firstIndex(where: { $0.state == .running }) {
            return runningIndex + 1
        }
        return min(doneCount + 1, max(steps.count, 1))
    }

    /// One-line folded summary matching `EndedPlan` in `src/personal/components/NexBotPlan.tsx`.
    public var endedSummaryLine: String {
        switch status {
        case .done:
            return summary ?? title
        case .rejected:
            return "你没有批准「\(title)」"
        case .stopped:
            let suffix = doneCount > 0 ? "，已做的改动不会自动撤回" : ""
            return "已停止 · 完成 \(doneCount) / \(steps.count) 步\(suffix)"
        case .failed:
            return "第 \(doneCount + 1) 步出错 · 完成 \(doneCount) / \(steps.count) 步"
        case .waiting, .running:
            return title
        }
    }

    /// Formats elapsed milliseconds identically to `formatElapsed` in `src/personal/ui/motion.tsx` (`m:ss` or `h:mm:ss`).
    public static func formatElapsed(milliseconds: Double) -> String {
        let total = max(0, Int((milliseconds / 1000).rounded(.down)))
        let hours = total / 3600
        let minutes = (total / 60) % 60
        let seconds = total % 60
        if hours > 0 {
            return String(format: "%d:%02d:%02d", hours, minutes, seconds)
        }
        return String(format: "%d:%02d", minutes, seconds)
    }

    /// Reconstructs a waiting plan from a pending `plan.propose` `Approval` when `state.plans` is absent.
    public static func fromApproval(_ approval: Approval) -> NexBotPlan? {
        guard approval.toolName == "plan.propose",
              let raw = approval.row.string("arguments_json"),
              let args = parseJSONText(raw)?.objectValue,
              let title = args.string("title")?.trimmingCharacters(in: .whitespacesAndNewlines), !title.isEmpty,
              let stepArray = args["steps"]?.arrayValue else { return nil }
        let steps: [JSONValue] = stepArray.compactMap { entry in
            guard let obj = entry.objectValue,
                  let text = obj.string("text")?.trimmingCharacters(in: .whitespacesAndNewlines),
                  !text.isEmpty else { return nil }
            let lines = text.split(whereSeparator: \.isNewline).map { String($0).trimmingCharacters(in: .whitespaces) }
            let stepTitle = lines.first ?? text
            let detail = lines.dropFirst().joined(separator: " ").trimmingCharacters(in: .whitespaces)
            var stepRow: Row = ["title": .string(stepTitle), "state": .string("todo")]
            if !detail.isEmpty { stepRow["detail"] = .string(detail) }
            return .object(stepRow)
        }
        guard !steps.isEmpty else { return nil }
        var planRow: Row = [
            "taskId": .string(approval.taskID),
            "botId": .string(approval.botID),
            "callId": .string(approval.row.string("call_id") ?? approval.id),
            "title": .string(title),
            "status": .string("waiting"),
            "steps": .array(steps),
            "approvalId": .string(approval.id),
            "argumentHash": .string(approval.argumentHash),
            "startedAt": .number(approval.row.double("created_at") ?? Date().timeIntervalSince1970 * 1000),
        ]
        if let note = args.string("note")?.trimmingCharacters(in: .whitespacesAndNewlines), !note.isEmpty {
            planRow["note"] = .string(note)
        }
        return NexBotPlan(row: planRow)
    }
}
