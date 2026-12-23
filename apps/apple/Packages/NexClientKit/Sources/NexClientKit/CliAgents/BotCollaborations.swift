import Foundation
import Observation

/// One piece of work a Bot handed to NexAgent, matching `shared/bot-collaboration.ts`.
public struct BotCollaboration: Decodable, Equatable, Identifiable, Sendable {
    public struct Member: Decodable, Equatable, Identifiable, Sendable {
        public let name: String
        public let lead: Bool
        public let engine: CliEngine
        public let role: String
        public let sessionKey: String?
        public let status: String
        public let activity: String
        public let round: Int
        public let findings: Int?
        public let phase: String?
        public let reviewRound, reviewRounds: Int?
        public let reviewIssues: [CliReviewIssue]?
        var gate: CliReviewGate? { CliReviewGate(role: role, phase: phase, round: reviewRound, rounds: reviewRounds, issues: reviewIssues) }
        /// What the reviewer sent back, until it is fixed.
        public var openIssues: [CliReviewIssue] { gate?.openIssues ?? [] }
        public var id: String { name }
        /// The name people use in a sentence.
        public var label: String { engine == .agy ? "AGY" : engine.label }
    }
    public struct Changes: Decodable, Equatable, Sendable { public let files, additions, deletions: Int }
    /// Started from a group: the lead's message there is where the card belongs, and the private chat shows none.
    public struct Group: Decodable, Equatable, Sendable { public let id, messageId: String }
    public enum Tone: Sendable { case running, waiting, done, failed, idle }

    public let id, botId, title, status: String
    public let members: [Member]
    public let requests: [CliRequest]
    public let question: String?
    public let changes: Changes?
    public let createdAt: Double
    public let endedAt: Double?
    public let group: Group?

    private enum CodingKeys: String, CodingKey { case id, botId, title, status, members, requests, question, changes, createdAt, endedAt, group }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        botId = try c.decode(String.self, forKey: .botId)
        title = try c.decode(String.self, forKey: .title)
        status = try c.decode(String.self, forKey: .status)
        members = try c.decode(LossyList<Member>.self, forKey: .members).values
        requests = (try? c.decode(LossyList<CliRequest>.self, forKey: .requests))?.values ?? []
        question = try c.decodeIfPresent(String.self, forKey: .question)
        changes = try c.decodeIfPresent(Changes.self, forKey: .changes)
        createdAt = try c.decode(Double.self, forKey: .createdAt)
        endedAt = try c.decodeIfPresent(Double.self, forKey: .endedAt)
        group = try? c.decodeIfPresent(Group.self, forKey: .group)
    }

    public var open: Bool { endedAt == nil }
    public var scope: BotCollaborationFeed.Scope { group.map { .group($0.id) } ?? .bot(botId) }
    /// One Agent on its own: roles would say nothing.
    public var alone: Bool { members.count == 1 }
    public var state: (label: String, tone: Tone) {
        if !requests.isEmpty || status == "needs_user" { return ("等你决定", .waiting) }
        switch status {
        case "accepted": return ("已完成", .done)
        case "cancelled": return ("已停止", .idle)
        case "reviewing": return ("验收中", .running)
        default:
            // With one piece under review the card can say exactly where it is.
            let gates = members.compactMap(\.gate).filter { !$0.isReviewer }
            if gates.count == 1, let label = ["reviewing": "审查中", "fixing": "修改中", "needs_decision": "裁决中"][gates[0].phase] { return (label, .running) }
            return (alone ? "进行中" : "协作中", .running)
        }
    }
    public func state(of member: Member) -> (label: String, tone: Tone) {
        if member.status == "waiting" || requests.contains(where: { $0.key == member.sessionKey }) { return ("等你决定", .waiting) }
        if member.lead, member.status == "running", members.contains(where: { $0.phase == "needs_decision" }) { return ("裁决中", .running) }
        if member.status != "failed", member.status != "stopped", let review = member.gate?.state { return review }
        switch member.status {
        case "starting": return ("准备中", .idle)
        case "running": return (member.round > 1 ? "第 \(member.round) 轮" : member.lead && !alone ? "带队中" : "进行中", .running)
        case "failed": return ("失败", .failed)
        case "stopped": return ("已停止", .idle)
        default:
            // The waiting colour means the user must act. A reviewer's findings go back to the worker by themselves.
            if let findings = member.findings, findings > 0 { return ("\(findings) 个问题", .running) }
            return ("已完成", .done)
        }
    }
    /// Who is moving the work right now, for one line outside the card: the last worker still running, else the lead.
    public var currentStep: String {
        if let request = requests.first { return request.inlineTitle }
        if status == "needs_user", let question { return question }
        let reviewers = members.filter { $0.gate?.isReviewer == true }
        if reviewers.count == 1, let reviewer = reviewers.first, let gate = reviewer.gate {
            switch gate.phase {
            case "reviewing": return "\(reviewer.label) 第 \(max(1, gate.round)) 轮审查"
            case "needs_decision": return "\(members[0].label) " + (gate.issues.isEmpty ? "决定怎么审" : "裁决剩下的问题")
            case "fixing":
                if let writer = members.first(where: { $0.phase == "fixing" && $0.gate?.isReviewer == false }) {
                    return "\(writer.label) " + (gate.issues.isEmpty ? "按审查意见修改" : "修改 \(gate.issues.count) 个问题")
                }
            default: break
            }
        }
        let running = members.filter { $0.status == "running" }
        guard let member = running.last(where: { !$0.lead }) ?? running.first else { return state.label }
        return "\(member.label) \(member.activity)"
    }
    /// "6 个文件 · 审查 2 轮"
    public var facts: String {
        let rounds = members.compactMap { $0.gate.map { $0.round > 0 ? $0.round : nil } ?? ($0.findings != nil ? $0.round : nil) }.max()
        return [changes.flatMap { $0.files > 0 ? "\($0.files) 个文件" : nil }, rounds.map { "审查 \($0) 轮" }].compactMap { $0 }.joined(separator: " · ")
    }
}

public extension CliRequest {
    struct Choice: Sendable, Equatable { public let label: String; public let decision: CliDecision; public let answers: [String: String]? }
    /// The choices offered in place, or nil when the request needs its own session.
    var inlineChoices: [Choice]? {
        switch kind {
        case .secretFill, .secretReveal: return nil
        case .permission: return [Choice(label: "允许", decision: .allow, answers: nil), Choice(label: "拒绝", decision: .deny, answers: nil)]
        case .question:
            guard let questions, questions.count == 1, !questions[0].multiSelect, (1...4).contains(questions[0].options.count) else { return nil }
            return questions[0].options.map { option in
                Choice(label: asksTrust ? (Self.refuses(option.label) ? "不信任" : "信任") : option.label, decision: .allow, answers: [questions[0].question: option.label])
            }
        }
    }
    /// The filled button. The CLIs list "No, exit" first in some dialogs, and it must never be the one that backs out.
    var primaryChoice: Int? {
        kind == .permission ? 0 : questions?.first?.options.firstIndex { !Self.refuses($0.label) }
    }
    /// A CLI asking whether it may work in a folder: always two answers, in English, with the path in the text.
    private var asksTrust: Bool {
        guard let question = questions?.first, question.header == "目录信任", question.options.count == 2 else { return false }
        return question.options.filter { Self.refuses($0.label) }.count == 1
    }
    private static func refuses(_ label: String) -> Bool {
        label.range(of: #"^(?:no\b|cancel|exit|back\b|quit|don.t|不|否|取消|退出|返回)"#, options: [.regularExpression, .caseInsensitive]) != nil
    }
    private var questionLines: [String] {
        (questions?.first?.question ?? "").split(whereSeparator: \.isNewline).map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
    }
    var inlineTitle: String { asksTrust ? "信任这个文件夹吗？" : questionLines.first ?? (summary.isEmpty ? tool : summary) }
    /// What the user should see before answering: the command, the folder, or the rest of a long question.
    var inlineDetail: String? {
        let text: String
        if kind == .permission { text = detail ?? "" }
        else if asksTrust { text = questionLines.first { $0.range(of: #"^(?:[\\/~]|[A-Za-z]:[\\/])"#, options: .regularExpression) != nil } ?? "" }
        else { text = questionLines.dropFirst().joined(separator: "\n") }
        return text.isEmpty ? nil : String(text.prefix(600))
    }
}

/// Every Bot's open collaborations and the finished ones of the chats opened so far. Cards, the bar above the composer
/// and the contact list read it; one loop refreshes it while any is open.
@MainActor @Observable public final class BotCollaborationFeed {
    private struct Page: Decodable, Sendable { let collaborations: [BotCollaboration] }
    public private(set) var byID: [String: BotCollaboration] = [:]
    /// Dispatches whose first message has been shown: their later markers fold into that card.
    public private(set) var placed: Set<String> = []
    /// Cards the reader can see right now.
    public private(set) var visible: Set<String> = []
    public struct Jump: Equatable, Sendable {
        public let botID, messageID: String
        public init(botID: String, messageID: String) { self.botID = botID; self.messageID = messageID }
    }
    /// The message a chat should scroll to. That chat clears it.
    public var jump: Jump?
    /// Whose finished work comes along with everyone's open work.
    public enum Scope: Equatable, Sendable { case bot(String), group(String) }
    @ObservationIgnored private var loading: (scope: Scope, task: Task<Void, Never>)?
    @ObservationIgnored private var loadedAt = Date.distantPast
    public init() {}

    public func place(_ id: String) { if !placed.contains(id) { placed.insert(id) } }
    public func setVisible(_ id: String, _ value: Bool) {
        if value { if !visible.contains(id) { visible.insert(id) } } else if visible.contains(id) { visible.remove(id) }
    }

    /// Open ones, whoever waits for the user first, then the newest.
    public func open(_ scope: Scope) -> [BotCollaboration] {
        byID.values.filter { item in
            guard item.open else { return false }
            switch scope {
            case .bot(let id): return item.botId == id && item.group == nil
            case .group(let id): return item.group?.id == id
            }
        }.sorted {
            let (a, b) = ($0.state.tone == .waiting, $1.state.tone == .waiting)
            return a == b ? $0.createdAt > $1.createdAt : a
        }
    }

    public func load(_ scope: Scope, client: CoreClient) async {
        if let loading {
            await loading.task.value
            if loading.scope == scope { return }
        }
        let task = Task {
            // An older Core has no such route: the chat keeps its plain markers.
            let query = switch scope {
            case .bot(let id): id.isEmpty ? [] : [("botId", id)]
            case .group(let id): [("groupId", id)]
            }
            guard let page: Page = try? await client.get("/api/bots/collaborations", query: query) else { return }
            var next = byID
            let ids = Set(page.collaborations.map(\.id))
            for item in byID.values where item.open && !ids.contains(item.id) { next[item.id] = nil }
            for item in page.collaborations { next[item.id] = item }
            if next != byID { byID = next }
        }
        loading = (scope, task)
        loadedAt = Date()
        await task.value
        if loading?.task == task { loading = nil }
    }

    /// Restarted by every workspace change, so changes arriving together share one request.
    public func follow(_ scope: Scope, client: CoreClient) async {
        let early = 1 - Date().timeIntervalSince(loadedAt)
        if early > 0 { try? await Task.sleep(for: .seconds(early)) }
        while !Task.isCancelled {
            await load(scope, client: client)
            guard byID.values.contains(where: \.open) else { return }
            try? await Task.sleep(for: .seconds(3))
        }
    }

    public func stop(_ item: BotCollaboration, client: CoreClient) async throws {
        try await client.post("/api/bots/collaborations/stop", body: ["id": item.id])
        await load(item.scope, client: client)
    }
}
