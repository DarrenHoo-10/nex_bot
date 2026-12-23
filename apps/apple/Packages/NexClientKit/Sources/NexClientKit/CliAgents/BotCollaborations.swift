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
        public var id: String { name }
        /// The name people use in a sentence.
        public var label: String { engine == .agy ? "AGY" : engine.label }
    }
    public struct Changes: Decodable, Equatable, Sendable { public let files, additions, deletions: Int }
    public enum Tone: Sendable { case running, waiting, done, failed, idle }

    public let id, botId, title, status: String
    public let members: [Member]
    public let requests: [CliRequest]
    public let question: String?
    public let changes: Changes?
    public let createdAt: Double
    public let endedAt: Double?

    private enum CodingKeys: String, CodingKey { case id, botId, title, status, members, requests, question, changes, createdAt, endedAt }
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
    }

    public var open: Bool { endedAt == nil }
    public var state: (label: String, tone: Tone) {
        if !requests.isEmpty || status == "needs_user" { return ("等你决定", .waiting) }
        switch status {
        case "accepted": return ("已完成", .done)
        case "cancelled": return ("已取消", .idle)
        case "reviewing": return ("验收中", .running)
        default: return ("协作中", .running)
        }
    }
    public func state(of member: Member) -> (label: String, tone: Tone) {
        if member.status == "waiting" || requests.contains(where: { $0.key == member.sessionKey }) { return ("等你决定", .waiting) }
        switch member.status {
        case "starting": return ("准备中", .idle)
        case "running": return (member.round > 1 ? "第 \(member.round) 轮" : member.lead ? "带队中" : "进行中", .running)
        case "failed": return ("失败", .failed)
        case "stopped": return ("已停止", .idle)
        default:
            if let findings = member.findings, findings > 0 { return ("\(findings) 个问题", .waiting) }
            return ("已完成", .done)
        }
    }
    /// "6 个文件 · 审查 2 轮"
    public var facts: String {
        let rounds = members.filter { $0.findings != nil }.map(\.round).max()
        return [changes.map { "\($0.files) 个文件" }, rounds.map { "审查 \($0) 轮" }].compactMap { $0 }.joined(separator: " · ")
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
            return questions[0].options.map { Choice(label: $0.label, decision: .allow, answers: [questions[0].question: $0.label]) }
        }
    }
    var inlineTitle: String { questions?.first?.question ?? (summary.isEmpty ? tool : summary) }
}

/// The collaborations of the Bots on screen. Cards read it; one loop per Bot refreshes it while any is open.
@MainActor @Observable public final class BotCollaborationFeed {
    private struct Page: Decodable, Sendable { let collaborations: [BotCollaboration] }
    public private(set) var byID: [String: BotCollaboration] = [:]
    /// Dispatches whose first message has been shown: their later markers fold into that card.
    public private(set) var placed: Set<String> = []
    @ObservationIgnored private var loading: [String: Task<Void, Never>] = [:]
    public init() {}

    public func place(_ id: String) { if !placed.contains(id) { placed.insert(id) } }

    public func load(_ botID: String, client: CoreClient) async {
        if let task = loading[botID] { return await task.value }
        let task = Task {
            // An older Core has no such route: the chat keeps its plain markers.
            guard let page: Page = try? await client.get("/api/bots/collaborations", query: [("botId", botID)]) else { return }
            for item in page.collaborations where byID[item.id] != item { byID[item.id] = item }
        }
        loading[botID] = task
        await task.value
        loading[botID] = nil
    }
    public func hasOpen(_ botID: String) -> Bool { byID.values.contains { $0.botId == botID && $0.open } }
}
