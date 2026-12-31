import Foundation
import Observation

/// One piece of work a Bot handed to NexAgent, matching `shared/bot-collaboration.ts`.
public struct BotCollaboration: Decodable, Equatable, Identifiable, Sendable {
    public struct Member: Decodable, Equatable, Identifiable, Sendable {
        public let name: String
        public let lead: Bool
        private let engineName: String?
        public var engine: CliEngine? { engineName.flatMap(CliEngine.init(rawValue:)) }
        private enum CodingKeys: String, CodingKey {
            case engineName = "engine"
            case name, lead, role, sessionKey, status, activity, round, findings, seenAt, phase, reviewRound, reviewRounds, reviewIssues, replaced
        }
        public let role: String
        public let sessionKey: String?
        public let replaced: Bool?
        public let status: String
        public let activity: String
        public let round: Int
        public let findings: Int?
        public let seenAt: Double?
        public let phase: String?
        public let reviewRound, reviewRounds: Int?
        public let reviewIssues: [CliReviewIssue]?
        var gate: CliReviewGate? { CliReviewGate(role: role, phase: phase, round: reviewRound, rounds: reviewRounds, issues: reviewIssues) }
        /// What the reviewer sent back, until it is fixed.
        public var openIssues: [CliReviewIssue] { gate?.openIssues ?? [] }
        public var id: String { name }
        /// The name people use in a sentence.
        public var label: String { engine == .agy ? "AGY" : (engine?.label ?? name) }
    }
    // Open strings preserve a future kind/state and let the UI use its neutral style.
    public struct Step: Decodable, Equatable, Identifiable, Sendable {
        public let id, member, kind, state, label: String
        public let engine: String?
        public let parallel: Bool?
        public let startedAt: Double
        public let endedAt: Double?
    }
    public struct Option: Decodable, Hashable, Sendable {
        public let label: String
        public let detail: String?
    }
    public struct Answer: Decodable, Equatable, Sendable {
        public let text: String
        public let at: Double
        public let pending: Bool
    }
    public struct Question: Hashable, Sendable {
        public let dispatchID, questionID, text: String
        public let options: [Option]
        public struct Key: Hashable, Sendable {
            public let dispatchID, questionID: String
        }
        public var key: Key { Key(dispatchID: dispatchID, questionID: questionID) }
    }
    public struct Changes: Decodable, Equatable, Sendable { public let files, additions, deletions: Int }
    /// A picture Core keeps.
    public struct Shot: Decodable, Equatable, Identifiable, Sendable {
        public let id: String
        public let width, height: Double
        public var path: String { "/api/cli-agents/images/\(id)" }
    }
    /// What one place looked like before and after the work. Something new has no `before`.
    public struct Shots: Decodable, Equatable, Identifiable, Sendable {
        public let name: String
        public let before, after: Shot?
        public let outdated: Bool?
        public var id: String { name }
        public var sides: [(shot: Shot, label: String)] {
            [before.map { ($0, "之前") }, after.map { ($0, outdated == true ? "上一版" : "现在") }].compactMap { $0 }
        }
        /// One frame for both sides, so they line up; a very long page is cut at the bottom.
        public var ratio: Double {
            guard let shot = after ?? before, shot.width > 0, shot.height > 0 else { return 1 }
            return min(2.4, max(0.46, shot.width / shot.height))
        }
    }
    /// Started from a group: the lead's message there is where the card belongs, and the private chat shows none.
    public struct Group: Decodable, Equatable, Sendable { public let id, messageId: String }
    public enum Tone: Sendable { case running, waiting, done, failed, idle }

    public let id, botId, title, status: String
    public let members: [Member]
    public let requests: [CliRequest]
    public let question: String?
    public let questionId, next: String?
    public let options: [Option]
    public let steps: [Step]
    public let answer: Answer?
    public let changes: Changes?
    public let shots: [Shots]
    public let createdAt: Double
    public let endedAt: Double?
    public let group: Group?

    private enum CodingKeys: String, CodingKey { case id, botId, title, status, members, requests, question, questionId, next, options, steps, answer, changes, shots, createdAt, endedAt, group }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        botId = try c.decode(String.self, forKey: .botId)
        title = try c.decode(String.self, forKey: .title)
        let rawStatus = try c.decode(String.self, forKey: .status)
        members = try c.decode(LossyList<Member>.self, forKey: .members).values
        requests = (try? c.decode(LossyList<CliRequest>.self, forKey: .requests))?.values ?? []
        question = try c.decodeIfPresent(String.self, forKey: .question)
        questionId = try? c.decode(String.self, forKey: .questionId)
        next = try? c.decode(String.self, forKey: .next)
        options = (try? c.decode(LossyList<Option>.self, forKey: .options))?.values ?? []
        steps = (try? c.decode(LossyList<Step>.self, forKey: .steps))?.values ?? []
        let lead = members.first(where: \.lead)
        let last = steps.last
        var reason = CliBoardDispatchStatus.resultReason(from: decoder)
        if rawStatus == "reviewing", reason == nil {
            // Legacy feeds projected the result onto the lead. A worker's failed
            // attempt may already have been resolved by a later round.
            let outcome = lead?.status ?? (last?.member == "lead" ? last?.state : nil)
            if outcome == "failed" { reason = "error" }
            if outcome == "stopped" { reason = "interrupted" }
        }
        let resolved = CliBoardDispatchStatus(rawValue: rawStatus)?.resolved(reason: reason)
        status = resolved?.rawValue ?? rawStatus
        answer = try? c.decode(Answer.self, forKey: .answer)
        changes = try c.decodeIfPresent(Changes.self, forKey: .changes)
        shots = ((try? c.decode(LossyList<Shots>.self, forKey: .shots))?.values ?? []).filter { $0.before != nil || $0.after != nil }
        createdAt = try c.decode(Double.self, forKey: .createdAt)
        let end = try c.decodeIfPresent(Double.self, forKey: .endedAt)
        endedAt = end ?? (resolved?.isOpen == false ? last?.endedAt ?? lead?.seenAt : nil)
        group = try? c.decodeIfPresent(Group.self, forKey: .group)
    }

    public var needsDecision: Bool { open && status == "needs_user" && answer?.pending != true }
    /// Core retains the previous answer even when it reopens a question.
    public var visibleAnswer: Answer? { needsDecision || !requests.isEmpty ? nil : answer }
    public var decision: Question? {
        guard needsDecision, let question, let questionId, !questionId.isEmpty else { return nil }
        return Question(dispatchID: id, questionID: questionId, text: question, options: options)
    }

    public func relay(showAll: Bool) -> (hidden: Int, steps: ArraySlice<Step>) {
        let cut = showAll ? 0 : max(0, steps.count - (open ? 4 : 1))
        return (cut, steps.dropFirst(cut))
    }

    public func elapsed(now: Double) -> String {
        let minutes = Int(exactly: (max(0, (endedAt ?? now) - createdAt) / 60_000).rounded(.down)) ?? 0
        if minutes == 0 { return open ? "刚开始" : "不到 1 分钟" }
        if minutes < 60 { return "\(minutes) 分钟" }
        return "\(minutes / 60) 小时" + (minutes % 60 == 0 ? "" : " \(minutes % 60) 分")
    }

    /// When the marker is on an older page, start with the person waiting for
    /// the owner, then the latest active step, then a working member.
    public var activeMember: Member? {
        if let key = requests.first?.key, let person = members.first(where: { $0.sessionKey == key }) { return person }
        for step in steps.reversed() where step.state == "waiting" || step.state == "active" {
            if let person = members.first(where: { $0.name == step.member && $0.sessionKey != nil }) { return person }
        }
        let running = members.filter { $0.status == "running" && $0.sessionKey != nil }
        return running.last(where: { !$0.lead }) ?? running.first ?? members.first(where: { $0.sessionKey != nil }) ?? members.first
    }

    public var progressLine: String? {
        // Right after an answer the Bot has it, and no Agent has started on it yet.
        guard open, state.tone != .waiting, answer?.pending != true else { return nil }
        let upcoming = next?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return currentStep + (upcoming.isEmpty ? "" : " · 接下来 " + upcoming)
    }

    public var open: Bool { endedAt == nil && CliBoardDispatchStatus(rawValue: status)?.isOpen == true }

    /// A dispatch can remain visible after its workers' native keys have moved on.
    public func liveSessionKey(for member: Member) -> String? {
        guard open, member.replaced != true, member.status != "stopped", member.status != "failed" else { return nil }
        return member.sessionKey
    }

    /// What a reply from the card quotes.
    public var quoteText: String { open ? question ?? title : title }
    public var scope: BotCollaborationFeed.Scope { group.map { .group($0.id) } ?? .bot(botId) }
    /// One Agent on its own: roles would say nothing.
    public var alone: Bool { members.count == 1 }
    public var state: (label: String, tone: Tone) {
        if open && (!requests.isEmpty || needsDecision) { return ("等你定", .waiting) }
        if open && answer?.pending == true { return ("继续做", .running) }
        switch status {
        case "failed": return ("失败", .failed)
        case "completed": return ("已完成", .done)
        case "cancelled": return ("已取消", .idle)
        default:
            // With one piece under review the card can say exactly where it is.
            let gates = members.compactMap(\.gate).filter { !$0.isReviewer }
            if gates.count == 1 {
                let gate = gates[0]
                if gate.phase == "reviewing" { return (gate.round > 1 ? "复查中" : "审查中", .running) }
                if gate.phase == "fixing" { return ("修改中", .running) }
                if gate.phase == "needs_decision" { return ("裁决中", .running) }
            }
            let active = steps.filter { $0.state == "active" }
            if active.count == 1 {
                switch active[0].kind {
                case "review":
                    let repeated = steps.contains { $0.kind == "review" && $0.id != active[0].id }
                    return (repeated ? "复查中" : "审查中", .running)
                case "fix": return ("修改中", .running)
                case "lead": return ("把关中", .running)
                default: break
                }
            }
            return (alone ? "进行中" : "协作中", .running)
        }
    }
    public func state(of member: Member) -> (label: String, tone: Tone) {
        if member.status == "waiting" || requests.contains(where: { $0.key == member.sessionKey }) { return ("等你定", .waiting) }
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
        guard open else { return state.label }
        if let request = requests.first { return request.inlineTitle }
        if needsDecision, let question { return question }
        let reviewers = members.filter { $0.gate?.isReviewer == true }
        if reviewers.count == 1, let reviewer = reviewers.first, let gate = reviewer.gate {
            switch gate.phase {
            case "reviewing": return activityLine(for: reviewer)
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
        return activityLine(for: member)
    }

    private func activityLine(for member: Member) -> String {
        let activity = member.activity.trimmingCharacters(in: .whitespacesAndNewlines)
        let repeatsTitle = activity == title.trimmingCharacters(in: .whitespacesAndNewlines)
        return member.label + " " + (activity.isEmpty || repeatsTitle ? "进行中" : activity)
    }
    /// "6 个文件 · 审了 2 轮"
    public var facts: String {
        let rounds = members.compactMap { $0.gate.map { $0.round > 0 ? $0.round : nil } ?? ($0.findings != nil ? $0.round : nil) }.max()
        return [changes.flatMap { $0.files > 0 ? "\($0.files) 个文件" : nil }, rounds.map { "审了 \($0) 轮" }].compactMap { $0 }.joined(separator: " · ")
    }
}

public extension CliRequest {
    struct Choice: Sendable, Equatable { public let label: String; public let decision: CliDecision; public let answers: [String: String]? }
    /// The choices offered in place, or nil when the request needs its own session.
    var inlineChoices: [Choice]? {
        if isMessageConfirmation { return nil }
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
    var inlineTitle: String {
        if isMessageConfirmation { return permissionPreview }
        return asksTrust ? "信任这个文件夹吗？" : questionLines.first ?? (summary.isEmpty ? tool : summary)
    }
    /// What the user should see before answering: the command, the folder, or the rest of a long question.
    var inlineDetail: String? {
        if isMessageConfirmation { return detail }
        let text: String
        if kind == .permission { text = detail ?? "" }
        else if asksTrust { text = questionLines.first { $0.range(of: #"^(?:[\\/~]|[A-Za-z]:[\\/])"#, options: .regularExpression) != nil } ?? "" }
        else { text = questionLines.dropFirst().joined(separator: "\n") }
        return text.isEmpty ? nil : String(text.prefix(600))
    }
}

/// Every Bot's open collaborations and the finished ones of the chats opened so far.
/// One loop refreshes the chat cards while any collaboration is open.
@MainActor @Observable public final class BotCollaborationFeed {
    private struct Page: Decodable, Sendable { let collaborations: [BotCollaboration] }
    public private(set) var byID: [String: BotCollaboration] = [:]
    /// Dispatches whose first message has been shown: their later markers fold into that card.
    public private(set) var placed: Set<String> = []
    /// Cards the reader can see right now.
    public private(set) var visible: Set<String> = []
    /// Set before selecting the chat, consumed after its first page is laid out.
    public var jump: BotCollaboration?
    public enum Submission: Sendable, Equatable {
        case chosen(String), conflict(String), failure(String)

        static func conflictResponse(_ problem: CoreError) -> Self {
            let message = problem.message.trimmingCharacters(in: .whitespacesAndNewlines)
            // CoreClient uses the generic HTTP status text when no displayable detail arrived.
            return .conflict(message.isEmpty || message == CoreError.statusText(409) ? "已经答过了" : message)
        }
    }
    public private(set) var submissions: [BotCollaboration.Question.Key: Submission] = [:]
    public private(set) var lastConflict: BotCollaboration.Question.Key?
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
            if a != b { return a }
            return $0.createdAt == $1.createdAt ? $0.id < $1.id : $0.createdAt > $1.createdAt
        }
    }

    public func load(_ scope: Scope, client: CoreClient) async {
        while let loading {
            await loading.task.value
            if self.loading?.task == loading.task { self.loading = nil }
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

    /// Shared by chat, the waiting inbox and the board. Lock before the first suspension,
    /// even if the same question is mounted twice or a sheet is being dismissed.
    public func decide(_ question: BotCollaboration.Question, answer: String, client: CoreClient) async -> Bool {
        let text = answer.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return false }
        if case .chosen = submissions[question.key] { return false }
        if case .conflict = submissions[question.key] { return false }
        let scope = byID[question.dispatchID]?.scope ?? .bot("")
        submissions[question.key] = .chosen(text)
        do {
            try await client.post("/api/bots/collaborations/decide", body: [
                "id": question.dispatchID, "questionId": question.questionID, "answer": text
            ])
        } catch {
            let problem = CoreError.wrap(error)
            guard problem.status == 409 else {
                submissions[question.key] = .failure(problem.message)
                return false
            }
            submissions[question.key] = .conflictResponse(problem)
            lastConflict = question.key
        }
        // A GET already on the wire may still contain the old question.
        if let prior = loading {
            await prior.task.value
            if loading?.task == prior.task { loading = nil }
        }
        await load(scope, client: client)
        if case .conflict = submissions[question.key] { return false }
        return true
    }

    public func stop(_ item: BotCollaboration, client: CoreClient) async throws {
        try await client.post("/api/bots/collaborations/stop", body: ["id": item.id])
        await load(item.scope, client: client)
    }
}
