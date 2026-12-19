import Foundation

public struct FinanceTopic: RowBacked, Identifiable {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var id: String { row.string("conversationId") ?? row.string("conversation_id") ?? "" }
    public var title: String { row.string("title") ?? "新话题" }
    public var audience: String { row.string("audience") ?? "private" }
    public var readSeq: Int { row.int("read_seq") ?? 0 }
    public var unread: Int { row.int("unread_count") ?? 0 }
    public var replyCount: Int { row.int("message_count") ?? 0 }
    public var lastActivityAtMs: Double { row.double("last_activity_at") ?? 0 }
    public var lastActivityAt: Date? { dateFromMilliseconds(row.double("last_activity_at")) }
    public var messages: [AgentMessage] { row["messages"]?.arrayValue?.compactMap(\.objectValue).map(AgentMessage.init) ?? [] }
    public var activeTask: Row? { row["activeTask"]?.objectValue }
    public var source: Row { row["sourceContext"]?.objectValue ?? [:] }
    /// External group chats (Feishu / WeCom groups) live silently in the right-hand inspector.
    public var isExternalGroup: Bool {
        audience == "public" || source.string("chatType") == "group"
    }
    public var isInlineGroup: Bool { source.bool("inline") == true }
    public var channel: String { source.string("channel") ?? "" }
    public var chatID: String? {
        let value = source.string("chatId")?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return value.isEmpty ? nil : value
    }
    public var chatName: String? {
        let value = source.string("chatName")?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return value.isEmpty ? nil : value
    }
    /// Title shown in the in-place context bar (uses group name for single-stream inline groups or single-topic named WeCom groups).
    public func displayTitle(in group: ExternalGroupChat? = nil) -> String {
        if isInlineGroup, let name = group?.name ?? chatName, !name.isEmpty {
            return name
        }
        if channel == "wecom", source.string("chatType") == "group",
           (group == nil || (group?.topics.count ?? 0) <= 1),
           let name = chatName, !name.isEmpty {
            return name
        }
        return title
    }
    /// Subtitle shown in the in-place context bar without duplicating the group name on inline groups.
    public func contextBarSubtitle(in group: ExternalGroupChat? = nil) -> String {
        let shown = displayTitle(in: group)
        if channel == "feishu", isInlineGroup, let name = chatName, shown == name {
            return "回复到飞书群"
        }
        if channel == "wecom", source.string("chatType") == "group",
           let name = group?.name, shown != name, name != "企业微信群" {
            return name.hasPrefix("企业微信群") ? name : "企业微信群聊 · \(name)"
        }
        return contextSubtitle
    }
    /// Compact source label aligned with Web `topicSource()` (`飞书 · <群名>` / `飞书私聊` / `飞书话题` / `私人话题`).
    public var sourceLabel: String {
        if source.string("channel") == "wecom" { return source.string("chatType") == "group" ? "企业微信群聊" : "企业微信私聊" }
        if source.string("channel") == "feishu" {
            if let name = source.string("chatName"), !name.isEmpty { return "飞书 · \(name)" }
            if source.string("chatType") == "p2p" { return "飞书私聊" }
            return "飞书话题"
        }
        return audience == "public" ? "飞书话题" : "私人话题"
    }
    /// Reply destination shown in the in-place topic context bar.
    public var contextSubtitle: String {
        if source.string("channel") == "wecom" { return sourceLabel }
        if audience == "public" {
            let label = source.bool("inline") == true ? "回复到飞书群" : "回复到飞书话题"
            if let name = source.string("chatName"), !name.isEmpty { return "\(label) · \(name)" }
            return label
        }
        return "私人话题"
    }
    /// Single-line plain preview of the newest assistant reply in this topic.
    public var lastAssistantPreview: String {
        guard let raw = messages.last(where: { $0.role == "assistant" })?.content else { return "" }
        let singleLine = raw
            .replacingOccurrences(of: #"\s+"#, with: " ", options: .regularExpression)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        guard !singleLine.isEmpty else { return "" }
        if singleLine.count <= 140 { return singleLine }
        return String(singleLine.prefix(139)) + "…"
    }
    public var destinationLabel: String {
        if source.string("channel") == "wecom" { return sourceLabel }
        if source.string("chatType") == "group" { return "飞书 · \(source.string("chatName") ?? source.string("chatId") ?? "群聊")" }
        if source.string("channel") == "feishu" { return "飞书私聊" }
        return audience == "public" ? "公开话题" : "本人私人话题"
    }

    private static func shortChatID(_ chatID: String) -> String {
        let trimmed = chatID.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.count <= 10 { return trimmed }
        return String(trimmed.suffix(6))
    }

    public static func groupExternalTopics(_ topics: [FinanceTopic]) -> [ExternalGroupChat] {
        struct Bucket {
            let channel: ExternalGroupChannel
            var name: String
            var hasExplicitName: Bool
            var topics: [FinanceTopic]
        }
        var order: [String] = []
        var buckets: [String: Bucket] = [:]
        for topic in topics where topic.isExternalGroup {
            let channel: ExternalGroupChannel = switch topic.channel {
            case "feishu": .feishu
            case "wecom": .wecom
            default: .other
            }
            let key: String
            if let chatID = topic.chatID {
                key = "\(channel.rawValue):\(chatID)"
            } else if let chatName = topic.chatName {
                key = "\(channel.rawValue):name:\(chatName)"
            } else {
                key = "\(channel.rawValue):topic:\(topic.id)"
            }
            let fallbackName: String = switch channel {
            case .wecom:
                topic.chatID.map { "企业微信群 · \(shortChatID($0))" } ?? "企业微信群"
            case .feishu:
                topic.chatID.map { "飞书群 · \(shortChatID($0))" } ?? "飞书群"
            case .other:
                topic.title.isEmpty ? "外部群聊" : topic.title
            }
            if var existing = buckets[key] {
                existing.topics.append(topic)
                if let chatName = topic.chatName, !existing.hasExplicitName {
                    existing.name = chatName
                    existing.hasExplicitName = true
                }
                buckets[key] = existing
            } else {
                order.append(key)
                buckets[key] = Bucket(
                    channel: channel,
                    name: topic.chatName ?? fallbackName,
                    hasExplicitName: topic.chatName != nil,
                    topics: [topic]
                )
            }
        }
        return order.compactMap { key -> ExternalGroupChat? in
            guard var bucket = buckets[key] else { return nil }
            bucket.topics.sort { lhs, rhs in
                if lhs.isInlineGroup != rhs.isInlineGroup { return lhs.isInlineGroup }
                return lhs.lastActivityAtMs > rhs.lastActivityAtMs
            }
            let latest = bucket.topics.reduce(0.0) { max($0, $1.lastActivityAtMs) }
            return ExternalGroupChat(
                id: key,
                channel: bucket.channel,
                name: bucket.name,
                lastActivityAtMs: latest,
                topics: bucket.topics
            )
        }
        .sorted { $0.lastActivityAtMs > $1.lastActivityAtMs }
    }
}

public enum ExternalGroupChannel: String, Equatable, Sendable {
    case feishu, wecom, other

    public var label: String {
        switch self {
        case .feishu: "飞书"
        case .wecom: "企微"
        case .other: "群聊"
        }
    }
}

public struct ExternalGroupChat: Identifiable, Equatable, Sendable {
    public let id: String
    public let channel: ExternalGroupChannel
    public let name: String
    public let lastActivityAtMs: Double
    public let topics: [FinanceTopic]

    public init(id: String, channel: ExternalGroupChannel, name: String, lastActivityAtMs: Double, topics: [FinanceTopic]) {
        self.id = id
        self.channel = channel
        self.name = name
        self.lastActivityAtMs = lastActivityAtMs
        self.topics = topics
    }

    public var lastActivityAt: Date? { dateFromMilliseconds(lastActivityAtMs) }

    public var summaryText: String {
        let count = topics.count
        if count <= 1 {
            return "\(channel.label) · \(topics.first?.replyCount ?? 0) 条消息"
        }
        let inlineCount = topics.filter(\.isInlineGroup).count
        let threadCount = count - inlineCount
        if inlineCount > 0 && threadCount > 0 {
            return "\(channel.label) · 主群 + \(threadCount) 个话题"
        }
        return "\(channel.label) · \(count) 个话题"
    }
}
public struct FinanceTopicList: Decodable, Sendable { public let topics: [FinanceTopic] }
public struct FinanceAssistant: Decodable, Sendable { public let botId: String? }
public struct FinanceTopicTasks: Decodable, Sendable {public let tasks:[AgentTask]}
public struct TopicInputResult: Decodable, Sendable { public let taskId: String?; public let conversationId: String; public let messageId: String; public let queued: Bool? }
public struct TopicSourceContext: Encodable, Sendable, Equatable {
    public let channel: String
    public init(channel: String = "nexbot") { self.channel = channel }
}

/// Retain the whole input on an uncertain response; its identifier and destination must not change on retry.
public struct TopicInput: Encodable, Sendable, Equatable {
    public let botId: String, clientId: String, text: String
    public let messageId: String?
    public let conversationId: String?
    public let newConversation: Bool?
    public let sourceContext: TopicSourceContext?
    public init(botID: String, text: String, conversationID: String?, clientID: String = UUID().uuidString, editingMessageID: String? = nil, sourceContext: TopicSourceContext? = nil) {
        messageId = editingMessageID
        botId = botID
        self.text = text
        clientId = clientID
        conversationId = conversationID
        newConversation = conversationID == nil ? true : nil
        self.sourceContext = sourceContext ?? (conversationID == nil ? TopicSourceContext(channel: "nexbot") : nil)
    }
}
public struct ChatContextUsage: Decodable, Sendable {
    public let usedTokens: Int?
    public let contextWindow: Int?
}

extension CoreClient {
    public func chatContextUsage(botID: String) async throws -> ChatContextUsage {
        try await get("/api/agents/context", query: [("bot", botID)])
    }
    public func financeAssistant() async throws -> FinanceAssistant { try await get("/api/agents/finance") }
    public func financeTopics(botID: String, conversationID: String? = nil) async throws -> [FinanceTopic] {
        var query = [("bot", botID), ("view", "compact")]
        if let conversationID { query.append(("conversationId", conversationID)) }
        let result: FinanceTopicList = try await get("/api/agents/topics", query: query)
        return result.topics
    }
    public func topicFeed(botID: String, conversationID: String, before: Int? = nil, after: Int? = nil, at: Int? = nil) async throws -> Feed {
        try await historyFeed(bot: botID, conversationID: conversationID, before: before, after: after, at: at)
    }
    public func sendTopic(_ input: TopicInput) async throws -> TopicInputResult { try await post(input.messageId == nil ? "/api/agents/input" : "/api/agents/edit",body:input) }
    public func topicTasks(botID:String,conversationID:String) async throws -> [AgentTask] {let result:FinanceTopicTasks=try await get("/api/agents/tasks",query:[("bot",botID),("conversationId",conversationID)]);return result.tasks}
    public func retryTopic(botID:String,conversationID:String,taskID:String,clientID:String) async throws -> TopicInputResult {try await post("/api/agents/retry",body:["botId":botID,"conversationId":conversationID,"taskId":taskID,"clientId":clientID])}
    public func cancelTopic(botID: String, conversationID: String) async throws { try await post("/api/agents/cancel",body:["botId":botID,"conversationId":conversationID]) }
    public func readTopic(botID: String, conversationID: String, seq: Int) async throws { try await post("/api/agents/read",body:["botId":JSONValue.string(botID),"conversationId":.string(conversationID),"seq":.number(Double(seq))]) }
}
