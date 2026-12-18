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
