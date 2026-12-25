import Foundation

/// Wire fields for group discussions are optional on older Cores. Keep unknown values local
/// to their field so that a new kind of round cannot hide the rest of the conversation.
public enum GroupDiscuss: String, Sendable { case opinion, respond }
public enum GroupPart: String, Sendable { case opinion, respond, summary }

public struct NativeGroupRules: Decodable, Equatable, Sendable {
    public let instructions: String
    public let minimum, margin: Double
    public let history: Int
    private let rawAngles: JSONValue?

    private enum CodingKeys: String, CodingKey {
        case instructions, minimum, margin, history
        case rawAngles = "angles"
    }

    public var supportsAngles: Bool { rawAngles?.objectValue != nil }
    public var angles: [String: String] {
        rawAngles?.objectValue?.compactMapValues { value in
            guard case .string(let angle) = value else { return nil }
            return angle
        } ?? [:]
    }

    public static let angleIdeas = ["有没有依据", "做不做得到，要多久", "替用户想", "专挑毛病", "算算值不值"]

    public static func limitAngle(_ text: String) -> String {
        var length = 0
        return String(text.prefix { character in
            length += character.unicodeScalars.count
            return length <= 40
        })
    }

    public static func firstSentence(_ text: String) -> String {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let end = trimmed.firstIndex { $0.isNewline || "。！？!?".contains($0) } ?? trimmed.endIndex
        let sentence = trimmed[..<end].components(separatedBy: ". ").first ?? ""
        return limitAngle(sentence.trimmingCharacters(in: .whitespaces))
    }

    /// Only send edited members. An empty string clears a prior override without pinning inherited rules.
    public static func changes(members: [String], angles: [String: String], original: [String: String] = [:]) -> JSONValue? {
        var changed: Row = [:]
        for id in members {
            let value = (angles[id] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            if value != (original[id] ?? "") { changed[id] = .string(value) }
        }
        return changed.isEmpty ? nil : .object(["angles": .object(changed)])
    }
}

public struct NativeGroup: Decodable, Identifiable, Equatable, Sendable {
    public let id, name, preview: String
    public let memberIds, managerIds: [String]
    public let rules: NativeGroupRules
    public let version, readSeq, unread: Int
    public let archived, inheritsRules: Bool
    public let leadId: String?
}

public struct NativeGroupFile: Decodable, Identifiable, Equatable, Sendable {
    public let id, name: String
    public let size: Int
}

public struct NativeGroupMessage: Decodable, Identifiable, Equatable, Sendable {
    public let id, author, route, note: String
    public private(set) var content: String
    public let seq: Int
    public let senderId, quoteId, rootId: String?
    public let mentions: [String]
    public let files: [NativeGroupFile]
    public let createdAt: Double?
    private let rawDiscuss, rawPart: JSONValue?

    private enum CodingKeys: String, CodingKey {
        case id, author, content, route, note, seq, senderId, quoteId, rootId, mentions, files, createdAt
        case rawDiscuss = "discuss", rawPart = "part"
    }

    public var discuss: GroupDiscuss? {
        guard senderId == nil, case .string(let kind) = rawDiscuss else { return nil }
        return GroupDiscuss(rawValue: kind)
    }
    public var part: GroupPart? {
        guard senderId != nil, case .string(let kind) = rawPart else { return nil }
        return GroupPart(rawValue: kind)
    }

    public init(sending id: String, content: String, quoteId: String?, mentions: [String],
                files: [NativeGroupFile], discuss: GroupDiscuss?) {
        self.id = "optimistic:" + id
        author = "我"
        self.content = content
        route = "sending"
        note = ""
        seq = .max
        senderId = nil
        rootId = nil
        self.quoteId = quoteId
        self.mentions = mentions
        self.files = files
        createdAt = Date().timeIntervalSince1970 * 1000
        rawDiscuss = discuss.map { .string($0.rawValue) }
        rawPart = nil
    }

    public func quoting(_ text: String) -> Self {
        var copy = self
        copy.content = text
        return copy
    }

    public var date: Date? { createdAt.flatMap { $0 > 0 ? Date(timeIntervalSince1970: $0 / 1000) : nil } }
}

public struct NativeGroupDelivery: Decodable, Identifiable, Equatable, Sendable {
    public let id, rootId, botId, messageId, status, stage, detail: String
    public var working: Bool { status == "queued" || status == "running" }
    public var open: Bool { working || ["paused", "needs_reconciliation", "awaiting_approval", "waiting"].contains(status) }
}

public struct NativeGroupConsent: Decodable, Equatable, Sendable {
    public let botId: String
    public let externalIds: [String]
}

public struct NativeGroupHistory: Decodable, Equatable, Sendable {
    public let group: NativeGroup
    public var messages: [NativeGroupMessage]
    public let deliveries: [NativeGroupDelivery]
    public let manualOnly, hasMore: Bool
    public let dispatchConsent: NativeGroupConsent?
    private let rawCanDiscuss: JSONValue?

    private enum CodingKeys: String, CodingKey {
        case group, messages, deliveries, manualOnly, hasMore, dispatchConsent
        case rawCanDiscuss = "canDiscuss"
    }

    /// Only an explicit true enables discussion. Older Cores omit this field.
    public var canDiscuss: Bool { rawCanDiscuss == .bool(true) }

    /// Require the opening message as well as the summary. A partial page must never
    /// offer another round on a second summary whose opening has scrolled out.
    public func latestSummary() -> (id: String, canRespond: Bool)? {
        guard !group.archived,
              let summary = messages.last(where: { $0.part == .summary }),
              let root = summary.rootId,
              let owner = messages.last(where: { $0.senderId == nil }),
              owner.rootId == root, owner.seq < summary.seq, let kind = owner.discuss,
              !deliveries.contains(where: { $0.rootId == root && $0.open }) else { return nil }
        let speakers = Set(messages.filter { $0.rootId == root && $0.part == .opinion }.compactMap(\.senderId))
        let canSpeak = group.memberIds.contains { $0 != group.leadId && speakers.contains($0) }
        return (summary.id, kind == .opinion && canDiscuss && canSpeak)
    }

    public struct Round: Identifiable, Sendable {
        public let id: String
        public let deliveries: [NativeGroupDelivery]
        public var thinking: [NativeGroupDelivery] { deliveries.filter(\.working) }
        public var summarizing: Bool { !thinking.isEmpty && thinking.allSatisfy { $0.stage == "summary" } }
    }

    /// A waiting lead has not started thinking. Keep it in the details for stop / summarize.
    public func activeRounds() -> [Round] {
        let grouped = Dictionary(grouping: deliveries.filter { $0.open || $0.status == "failed" }, by: \.rootId)
        return messages.compactMap { message in
            guard message.discuss != nil, let root = message.rootId, let rows = grouped[root],
                  rows.contains(where: \.open) else { return nil }
            return Round(id: root, deliveries: rows)
        }
    }
}

public enum GroupAnswer: Hashable, Sendable {
    case automatic, everyone, member(String)

    public func resolved(canDiscuss: Bool) -> Self {
        self == .everyone && !canDiscuss ? .automatic : self
    }

    public struct Plan: Equatable, Sendable {
        public let responders: [String]
        public let mentions: [String]
        public let discuss: GroupDiscuss?
    }

    /// The menu label and the request use the same routing. Only explicit picks and
    /// written mentions become @s. Core resolves a quote and the default lead itself.
    public func plan(members: [String], lead: String?, written: [String], quoted: String?) -> Plan {
        // The lead closes a round and never opens one. Naming only the lead is a plain question.
        let named = written.filter { $0 != lead }
        if self == .everyone, written.isEmpty || !named.isEmpty {
            return Plan(responders: named.isEmpty ? members.filter { $0 != lead } : named, mentions: named, discuss: .opinion)
        }
        if !written.isEmpty { return Plan(responders: written, mentions: written, discuss: nil) }
        let quoted = quoted.flatMap { members.contains($0) ? $0 : nil }
        if case .member(let id) = self, members.contains(id) {
            return Plan(responders: [id], mentions: id == (quoted ?? lead) ? [] : [id], discuss: nil)
        }
        if let quoted { return Plan(responders: [quoted], mentions: [], discuss: nil) }
        return Plan(responders: members.filter { $0 == lead }, mentions: [], discuss: nil)
    }
}

extension Bot {
    public var groupAngle: String { NativeGroupRules.firstSentence(instructions) }
}
