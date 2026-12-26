import Foundation

// MARK: - Request values

/// Avatar choice for `bots/appearance`.
public enum AppearanceChoice: Sendable, Hashable, Encodable {
    case plush(PlushAvatar)
    /// A paired external bot (`{"kind":"external","id":"grok"|"muse"|"dot"}`); only Core sets it.
    case external(String)
    case custom(String)

    public static let externalIDs: Set<String> = ["grok", "muse", "dot"]

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        switch self {
        case .plush(let avatar):
            try c.encode("plush", forKey: .init("kind"))
            try c.encode(avatar.rawValue, forKey: .init("id"))
        case .external(let id):
            try c.encode("external", forKey: .init("kind"))
            try c.encode(id, forKey: .init("id"))
        case .custom(let id):
            try c.encode("custom", forKey: .init("kind")); try c.encode(id, forKey: .init("id"))
        }
    }
}

/// When a routine runs.
public enum RoutineSchedule: Sendable, Hashable {
    /// Every day at "HH:mm" in the routine's time zone.
    case daily(localTime: String)
    case interval(minutes: Int)
    case once(at: Date)
    public var kind: ScheduleKind { switch self { case .daily: .daily; case .interval: .interval; case .once: .once } }

    /// Editing an existing one-off may retain its original past time without scheduling another run.
    public static func acceptsOnceDate(_ date: Date, existing: Routine?, now: Date = Date()) -> Bool {
        date > now || (existing?.scheduleKind == .once && existing?.runAt == date)
    }
}

/// Body of `routines`. Omit `id` to create; pass `id` and the row's `version` to edit.
public struct RoutineDraft: Sendable, Hashable {
    public var botID: String, name: String, prompt: String
    public var schedule: RoutineSchedule
    public var timeZone: String
    public var taskKind: RoutineTaskKind?
    public var id: String?, version: Int?
    public init(botID: String, name: String, prompt: String, schedule: RoutineSchedule, timeZone: String = TimeZone.current.identifier, id: String? = nil, version: Int? = nil, taskKind: RoutineTaskKind? = nil) {
        self.botID = botID; self.name = name; self.prompt = prompt; self.schedule = schedule; self.timeZone = timeZone; self.id = id; self.version = version; self.taskKind = taskKind
    }
}

struct RoutineBody: Encodable {
    let botId: String, name: String, prompt: String, scheduleKind: String, timeZone: String
    let localTime: String?, intervalMinutes: Int?, runAt: Int?
    let id: String?, version: Int?
    let taskKind: RoutineTaskKind?
    init(_ d: RoutineDraft) {
        botId = d.botID; name = d.name; prompt = d.prompt; scheduleKind = d.schedule.kind.rawValue; timeZone = d.timeZone; id = d.id; version = d.version; taskKind = d.taskKind
        switch d.schedule {
        case .daily(let t): localTime = t; intervalMinutes = nil; runAt = nil
        case .interval(let m): localTime = nil; intervalMinutes = m; runAt = nil
        case .once(let date): localTime = nil; intervalMinutes = nil; runAt = Int((date.timeIntervalSince1970 * 1000).rounded())
        }
    }
}

/// Body of `connectors/save`. Credential rules are enforced by Core: a non-empty `token` replaces the credential,
/// `clearToken` removes it, otherwise it is kept only while the URL and transport are unchanged.
public struct ConnectorDraft: Sendable, Hashable {
    public var id: String?, version: Int?
    public var name: String, url: String
    /// `http` or `sse`.
    public var transport: String
    public var token: String?
    public var clearToken: Bool?
    public var enabled: Bool?
    public init(id: String? = nil, version: Int? = nil, name: String, url: String, transport: String = "http", token: String? = nil, clearToken: Bool? = nil, enabled: Bool? = nil) {
        self.id = id; self.version = version; self.name = name; self.url = url; self.transport = transport; self.token = token; self.clearToken = clearToken; self.enabled = enabled
    }
}
extension ConnectorDraft: Encodable {}

/// Body of `memory` (save). `documentId` and the row's version (`expectedVersion`) are set when editing.
public struct MemoryDraft: Sendable, Hashable, Encodable {
    public var botId: String, title: String, content: String
    /// `bot` or `workspace`. The scope of an existing memory cannot change.
    public var scope: String
    public var documentId: String?
    public var expectedVersion: Int
    public init(botID: String, title: String, content: String, scope: String = "bot", documentID: String? = nil, expectedVersion: Int = 0) {
        botId = botID; self.title = title; self.content = content; self.scope = scope; documentId = documentID; self.expectedVersion = expectedVersion
    }
}

/// Body of `config`. A blank `apiKey` keeps the stored one.
/// `POST /api/models/list`: query a provider's model catalog. An empty `apiKey` reuses the saved key
/// only when provider and endpoint match the saved configuration. Listing never saves anything.
public struct ModelCatalogQuery: Sendable, Hashable, Encodable {
    public var provider: String, endpoint: String, apiKey: String
    public init(provider: String, endpoint: String, apiKey: String = "") { self.provider = provider; self.endpoint = endpoint; self.apiKey = apiKey }
}

public struct ModelCatalog: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var models: [String] { row["models"]?.arrayValue?.compactMap(\.stringValue) ?? [] }
    /// Provider-reported display names keyed by model id (absent on older Cores).
    public var names: [String: String] { row["names"]?.objectValue?.compactMapValues(\.stringValue) ?? [:] }
    /// The provider returned more models than were listed (a partial catalog).
    public var hasMore: Bool { row.bool("hasMore") ?? false }
}

public struct ModelSettings: Sendable, Hashable, Encodable {
    /// `openai` or `anthropic`.
    public var provider: String
    public var model: String, endpoint: String
    public var apiKey: String?
    /// Context window override for this provider + endpoint + model. Default ``LimitSetting/preserve`` omits the field.
    public var contextWindow: LimitSetting
    /// Max output token override; independent of ``contextWindow`` (it may even exceed it).
    public var maxOutputTokens: LimitSetting
    /// Working context override (the token budget that triggers context reduction); omitted by default.
    public var contextBudget: LimitSetting
    public init(provider: String, model: String, endpoint: String, apiKey: String? = nil, contextWindow: LimitSetting = .preserve, maxOutputTokens: LimitSetting = .preserve, contextBudget: LimitSetting = .preserve) {
        self.provider = provider; self.model = model; self.endpoint = endpoint; self.apiKey = apiKey
        self.contextWindow = contextWindow; self.maxOutputTokens = maxOutputTokens; self.contextBudget = contextBudget
    }
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        try c.encode(provider, forKey: .init("provider")); try c.encode(model, forKey: .init("model")); try c.encode(endpoint, forKey: .init("endpoint"))
        try c.encodeIfPresent(apiKey, forKey: .init("apiKey"))
        func put(_ setting: LimitSetting, _ key: String) throws {
            switch setting {
            case .preserve: break
            case .automatic: try c.encodeNil(forKey: .init(key))
            case .manual(let n): try c.encode(n, forKey: .init(key))
            }
        }
        try put(contextWindow, "contextWindow"); try put(maxOutputTokens, "maxOutputTokens"); try put(contextBudget, "contextBudget")
    }
}

// MARK: - Responses

public enum MemoryLibrary {
    public enum Origin: String, Decodable, Sendable {
        case core, summary, user, assistant, tool, conversation, nexagent, manual

        public init(from decoder: Decoder) throws {
            self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .conversation
        }
    }
    public enum Scope: String, Decodable, Sendable {
        case workspace, bot, restricted

        public init(from decoder: Decoder) throws {
            self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .restricted
        }
    }
}

/// `memory/recall` result.
public struct MemoryFact: Sendable, Hashable, Identifiable {
    public var ref: String
    public var refs: [String]
    /// `bot` or `workspace`.
    public var scope: String
    public var text: String
    public var sourceClass: String
    public var id: String { ref }
    /// "共享 · 用户陈述".
    public var caption: String { "\(MemoryLabels.scope(scope)) · \(MemoryLabels.sourceClass(sourceClass))" }
}
public struct MemoryRecall: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    /// `available`, `pending`, `unavailable` or `disabled`.
    public var status: String { row.string("status") ?? "unavailable" }
    public var statusText: String { MemoryLabels.recallStatus(status) }
    public var facts: [MemoryFact] {
        row["facts"]?.arrayValue?.compactMap(\.objectValue).map {
            let ref = $0.string("ref") ?? ""
            let refs = $0["refs"]?.arrayValue?.compactMap(\.stringValue) ?? []
            return MemoryFact(ref: ref, refs: refs.isEmpty ? [ref] : refs, scope: $0.string("scope") ?? "bot", text: $0.string("text") ?? "", sourceClass: $0.string("sourceClass") ?? "")
        } ?? []
    }
}

/// One synthesized answer of `memory/reflect`.
public struct MemoryAnswer: Sendable, Hashable, Identifiable {
    public var scope: String, text: String, refs: [String]
    public var id: String { scope + text }
    /// 共享记忆综合 / 私有记忆综合.
    public var caption: String { scope == "workspace" ? "共享记忆综合" : "私有记忆综合" }
}
public struct MemoryReflection: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    /// `available` or `no_evidence`.
    public var status: String { row.string("status") ?? "no_evidence" }
    public var statusText: String { MemoryLabels.reflectStatus(status) }
    public var answers: [MemoryAnswer] {
        row["answers"]?.arrayValue?.compactMap(\.objectValue).map {
            MemoryAnswer(scope: $0.string("scope") ?? "bot", text: $0.string("text") ?? "", refs: $0["refs"]?.arrayValue?.compactMap(\.stringValue) ?? [])
        } ?? []
    }
}

/// `memory/expand` result: the source text behind a fact.
public struct MemoryExpansion: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var ref: String { row.string("ref") ?? "" }
    public var sourceClass: String { row.string("sourceClass") ?? "" }
    public var content: String { row.string("content") ?? "" }
    public var contentHash: String { row.string("contentHash") ?? "" }
}

/// `memory` (save) result.
public struct MemorySaveResult: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var documentID: String { row.string("documentId") ?? "" }
    public var version: Int { row.int("version") ?? 0 }
}

/// Snapshot of a prior stored version of a memory document.
public struct MemoryDocumentSnapshot: Decodable, Sendable, Equatable {
    public let version: Int
    public let title: String
    public let content: String
}

/// `GET /api/memory/document`: full current document plus the prior version for diffing.
public struct MemoryDocumentDetail: Decodable, Sendable, Equatable, Identifiable {
    public let id: String
    public let title: String
    public let scope: String
    public let botId: String?
    public let version: Int
    public let updatedAt: Double
    public let content: String
    public let previous: MemoryDocumentSnapshot?

    public var isShared: Bool { scope == "workspace" }
    public var scopeLabel: String { isShared ? "所有助手共享" : "仅当前助手" }
    public var updatedDate: Date? { updatedAt > 0 ? Date(timeIntervalSince1970: updatedAt / 1000) : nil }

    public var asMemory: Memory {
        Memory(row: [
            "id": .string(id),
            "title": .string(title),
            "scope": .string(scope),
            "bot_id": botId.map(JSONValue.string) ?? .null,
            "version": .number(Double(version)),
            "updated_at": .number(updatedAt),
            "content": .string(content),
        ])
    }
}

/// `memory/forget-preview`: what a forget would remove. Pass ``revision`` to `forget`.
public struct ForgetPreview: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    private func list(_ key: String) -> [String] { row[key]?.arrayValue?.compactMap(\.stringValue) ?? [] }
    public var documents: [String] { list("documents") }
    public var messages: [String] { list("messages") }
    public var tasks: [String] { list("tasks") }
    public var workspaceMemories: [String] { list("workspaceMemories") }
    public var kbBooks: [String] { list("kbBooks") }
    /// Bot ids affected.
    public var bots: [String] { list("bots") }
    public var revision: String { row.string("revision") ?? "" }
    /// The confirmation detail of the web dialog; `botNames` maps ids to names (missing ones show 已归档助手).
    public func confirmationDetail(botNames: [String: String]) -> String {
        let names = bots.map { botNames[$0] ?? "已归档助手" }
        var parts: [String]
        if workspaceMemories.isEmpty && kbBooks.isEmpty {
            parts = ["\(documents.count) 条记忆"]
        } else {
            parts = []
            if !documents.isEmpty { parts.append("\(documents.count) 份记忆文档") }
            if !workspaceMemories.isEmpty { parts.append("\(workspaceMemories.count) 条项目/工作区记忆") }
            if !kbBooks.isEmpty { parts.append("\(kbBooks.count) 本知识库") }
        }
        parts.append("\(messages.count) 条消息")
        return "将清理 \(parts.joined(separator: "、"))，并停止及清理 \(tasks.count) 项相关工作。受影响的助手：\(names.isEmpty ? "无" : names.joined(separator: "、"))。混合多个来源的回复会整条清理。"
    }
}

/// `memory/forget` result.
public struct ForgetResult: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    /// `completed` or `cleaning`.
    public var status: String { row.string("status") ?? "" }
    public var documents: Int { row.int("documents") ?? 0 }
    public var workspaceMemories: Int { row.int("workspaceMemories") ?? 0 }
    public var kbBooks: Int { row.int("kbBooks") ?? 0 }
    public var messages: Int { row.int("messages") ?? 0 }
    public var statusText: String { MemoryLabels.forgetStatus(status) }
}

/// Inline base64 preview image attached to a tool call preview (e.g. `device.computer` observation).
public struct PreviewImage: Identifiable, Hashable, Sendable {
    public let id: Int
    public let mimeType: String
    public let data: String
    public init(id: Int, mimeType: String, data: String) {
        self.id = id
        self.mimeType = mimeType
        self.data = data
    }
}

/// One identifier for the reader, original bytes and annotations. An attachment's label is never a path.
public enum ChatFileTarget: Hashable, Sendable {
    case path(CliFileRef)
    case attachment(AttachmentLink)

    public var parameter: (key: String, value: String) {
        switch self {
        case .path(let ref): ("path", ref.path)
        case .attachment(let link): ("attachmentId", link.id)
        }
    }
}

/// `preview`: a file or a tool call shown in the 资料 tab.
public struct PreviewItem: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    /// `file` or `tool`.
    public var kind: String { row.string("kind") ?? "file" }
    public var isTool: Bool { kind == "tool" }
    public var fileKind: CliFileKind {
        if let kind = row.string("fileKind") { return CliFileKind(rawValue: kind) ?? .binary }
        // Older preview endpoints only returned text, even for historical reads of binary files.
        let inferred = CliFileRefs.kindByName(title)
        return inferred == .markdown || inferred == .html ? inferred : .text
    }
    public var canDownload: Bool { row.bool("canDownload") == true }
    public var path: String? { row.string("path") }
    /// Tool-call id for tool previews, else the path.
    public var id: String { row.string("id") ?? path ?? "" }
    /// Raw `title`: the file name, or the tool name for tools.
    public var title: String { row.string("title") ?? "" }
    public var displayTitle: String { isTool ? ToolLabels.label(for: title) : title }
    public var exists: Bool { row.bool("exists") ?? true }
    public var size: Int? { row.int("size") }
    public var updatedAt: Date? { dateFromMilliseconds(row.double("updatedAt")) }
    public var status: String? { row.string("status") }
    /// Pretty tool arguments (tool previews).
    public var arguments: String? { row.string("arguments").map(prettyJSON) }
    public var createdAt: Date? { dateFromMilliseconds(row.double("createdAt")) }
    public var content: String { row.string("content") ?? "" }
    public var images: [PreviewImage] {
        guard let list = row["images"]?.arrayValue else { return [] }
        return list.enumerated().compactMap { index, entry in
            guard let obj = entry.objectValue,
                  let mime = obj.string("mimeType"), !mime.isEmpty,
                  let data = obj.string("data"), !data.isEmpty else { return nil }
            return PreviewImage(id: index, mimeType: mime, data: data)
        }
    }
    /// Card subtitle: `{path} · {size} B` for files, `{status} · {time}` for tools.
    public var subtitle: String {
        if isTool {
            return [status.map(ToolLabels.statusText), createdAt.map { TimeFormat.formatTime($0) }].compactMap { $0 }.joined(separator: " · ")
        }
        return [path, size.map { "\($0) B" }].compactMap { $0 }.joined(separator: " · ")
    }
    /// An older Core can return attachment bytes but no preview metadata or annotation revision.
    public static func legacyAttachment(name: String, bytes: Data) -> PreviewItem {
        var kind = CliFileRefs.kindByName(name)
        var content = ""
        if CliFileRefs.canHaveSource(kind, name: name) {
            if bytes.count <= 2 * 1024 * 1024, !bytes.contains(0), let text = String(data: bytes, encoding: .utf8) {
                content = text
            } else if kind != .image { kind = .binary }
        }
        return PreviewItem(row: ["title": .string(name), "fileKind": .string(kind.rawValue), "content": .string(content),
                                 "canDownload": .bool(bytes.count <= CliFileView.rawLimit), "size": .number(Double(bytes.count))])
    }

    /// Local fallback card when `preview?callId=` fails (web: `暂无输出内容`).
    public static func fallback(step: ToolStep) -> PreviewItem {
        PreviewItem(row: ["kind": .string("tool"), "id": .string(step.id), "title": .string(step.toolName), "status": .string(step.status), "content": .string(step.preview.isEmpty ? "暂无输出内容" : step.preview)])
    }
}

// MARK: - Bodies

struct IDVersion: Encodable { let id: String; let version: Int }
struct BotCreateBody: Encodable { let name: String; let instructions: String?; let appearance: AppearanceChoice? }
struct BotUpdateBody: Encodable { let id: String; let name: String; let instructions: String?; let version: Int; let expertise: [String]? }
struct AppearanceBody: Encodable { let id: String; let appearance: AppearanceChoice; let version: Int }
struct PolicyBody: Encodable { let id: String; let version: Int; let tools: [String] }
struct RoutineToggleBody: Encodable { let id: String; let version: Int; let enabled: Bool }
struct RoutineRunBody: Encodable { let id: String; let clientId: String }
struct RoutineDeleteBody: Encodable { let id: String; let version: Int }
struct JobInputBody: Encodable { let jobId: String; let text: String; let clientId: String; var taskId: String?; var version: Int? }
struct JobSplitBody: Encodable { let splitId: String }
struct JobKeepBody: Encodable { let jobId: String; let name: String; let appearance: AppearanceChoice }
struct JobIDBody: Encodable { let jobId: String; var taskId: String?; var version: Int? }
struct JobArchiveBody: Encodable, Sendable {
    struct Target: Encodable, Sendable { let id: String; let taskId: String; let version: Int }
    let botId: String
    let clientId: String
    let targets: [Target]?
    let batchId: String?
}
/// `todos/action` sent from a job's report card with the todo id and version the card shows.
struct JobTodoAction: Encodable { let id: String; let version: Int; let action: String; let clientId: String; let feedback: String? }
struct ConnectorToggleBody: Encodable { let id: String; let version: Int; let enabled: Bool }
private struct WecomConfigBody: Encodable {
    let id: String?
    let version: Int?
    let wecomBotId: String
    let secret: String
    let name: String
    let botId: String
}

struct FeishuBotBody: Encodable { let botId: String }
struct TopicBody: Encodable { let botId: String }
struct FeishuIDBody: Encodable { let id: String }
struct FeishuSaveBody: Encodable { let appId: String; let appSecret: String; let brand: String; let botId: String }
struct FeishuReceiverBody: Encodable { let id: String; let version: Int; let botId: String }
struct FeishuToggleBody: Encodable { let id: String; let version: Int; let enabled: Bool }
struct FeishuGroupBody: Encodable { let id: String; let chatId: String; let trigger: String; let replyInThread: Bool; let context: String; let version: Int; let jevConfig: FeishuJevConfig? }
struct FeishuStickerCreateBody: Encodable { let name: String; let tags: [String]; let usageHint: String; let data: String }
struct FeishuStickerUpdateBody: Encodable { let id: String; let name: String; let tags: [String]; let usageHint: String }
struct EmptyPost: Encodable {}
struct BindCodeResult: Decodable { let code: String }
struct NameBody: Encodable { let name: String }
struct IDBody: Encodable { let id: String }
struct RootBody: Encodable { let root: String }
struct ReconcileBody: Encodable { let callId: String; let version: Int }
struct BotQuery: Encodable { let botId: String; let query: String }
struct BotRef: Encodable { let botId: String; let ref: String }
struct ForgetBody: Encodable { let botId: String; let query: String; let revision: String }
struct MemoryDeleteBody: Encodable { let id: String; let version: Int }
struct UploadBody: Encodable { let botId: String; let name: String; let data: String }
private struct ArchiveUploadBody: Encodable {
    let botId: String
    let name: String
    let uploadId: String
    let size: Int
    let part: Int
    let data: String
}
private struct ArchiveUploadResult: Decodable {
    let attachment: ChatAttachment?
    let nextPart: Int?
}
private struct ArchiveUploadCancelBody: Encodable {
    let botId: String
    let uploadId: String
    let cancel = true
}
struct BotAvatarUploadBody: Encodable { let data: String }
struct ApprovalModeBody: Encodable { let id: String; let mode: String; let version: Int }
struct IDResult: Decodable, Sendable {
    let id: String
    init(from decoder: Decoder) throws { id = try decoder.container(keyedBy: AnyKey.self).lenient(.init("id"))?.stringValue ?? "" }
}
struct CountResult: Decodable, Sendable {
    let count: Int
    init(from decoder: Decoder) throws { count = try decoder.container(keyedBy: AnyKey.self).lenient(.init("count"))?.intValue ?? 0 }
}
struct MarkedResult: Decodable, Sendable {
    let marked: Bool
    init(from decoder: Decoder) throws { marked = try decoder.container(keyedBy: AnyKey.self).lenient(.init("marked"))?.boolValue ?? false }
}

// MARK: - Client calls

extension CoreClient {
    private func post<T: Decodable & Sendable, B: Encodable>(_ path: String, _ body: B, timeout: TimeInterval, as: T.Type = T.self) async throws -> T {
        try await send(request(path, query: [], body: JSONEncoder().encode(body), timeout: timeout), as: T.self)
    }

    // Agents
    /// `POST /api/bots`. Returns the new bot id.
    public func createBot(name: String, instructions: String? = nil, appearance: AppearanceChoice? = nil) async throws -> String {
        try await post("/api/bots", body: BotCreateBody(name: name, instructions: instructions, appearance: appearance), as: IDResult.self).id
    }
    /// `POST /api/bots/update`. `version` is `Bot.version`; `expertise` is only sent when non-nil.
    public func updateBot(id: String, name: String, instructions: String?, version: Int, expertise: [String]? = nil) async throws {
        try await post("/api/bots/update", body: BotUpdateBody(id: id, name: name, instructions: instructions, version: version, expertise: expertise))
    }
    /// `POST /api/bots/appearance`. `version` is `Bot.appearanceVersion`.
    public func updateAppearance(id: String, appearance: AppearanceChoice, version: Int) async throws {
        try await post("/api/bots/appearance", body: AppearanceBody(id: id, appearance: appearance, version: version))
    }
    public func updateUserAvatar(_ avatar: UserAvatarPreference) async throws {
        try await post("/api/user/avatar", body: avatar)
    }
    public func updateUserNickname(_ nickname: String) async throws -> UserProfile {
        try await post("/api/user/nickname", body: ["nickname": nickname], as: UserProfile.self)
    }
    /// Maximum byte size accepted by `POST /api/bots/avatars` (10 MiB).
    public static let botAvatarMaxBytes = 10 * 1024 * 1024
    /// Matches Core's `CUSTOM_AVATAR_ID_PATTERN` (`/^[A-Za-z0-9_-]{8,64}$/`).
    public static func isValidCustomAvatarID(_ id: String) -> Bool {
        let count = id.utf8.count
        guard count >= 8 && count <= 64 else { return false }
        return id.utf8.allSatisfy { b in
            (b >= 48 && b <= 57) || (b >= 65 && b <= 90) || (b >= 97 && b <= 122) || b == 95 || b == 45
        }
    }
    /// `POST /api/bots/avatars`: uploads a custom assistant avatar image (PNG/JPEG/WebP/GIF, up to 10 MiB).
    public func uploadBotAvatar(data: Data) async throws -> String {
        guard !data.isEmpty else {
            throw CoreError(kind: .http, message: "图片内容为空", status: 400)
        }
        guard data.count <= Self.botAvatarMaxBytes else {
            throw CoreError(kind: .http, message: "图片不能超过 10 MB", status: 400)
        }
        return try await post("/api/bots/avatars", BotAvatarUploadBody(data: data.base64EncodedString()), timeout: 120, as: IDResult.self).id
    }
    /// `GET /api/bots/avatars/:id`: fetches a custom assistant avatar's image bytes.
    public func botAvatar(id: String) async throws -> Data {
        guard Self.isValidCustomAvatarID(id) else {
            throw CoreError(kind: .http, message: "头像不存在", status: 404)
        }
        let (bytes, headers) = try await getData("/api/bots/avatars/\(id)", timeout: 120)
        guard headers["content-type"]?.hasPrefix("image/") == true, !bytes.isEmpty else {
            throw CoreError(kind: .http, message: "头像加载失败")
        }
        return bytes
    }
    /// `POST /api/bots/policy`. `version` is `Bot.policyVersion`.
    public func updatePolicy(id: String, version: Int, tools: [String]) async throws {
        try await post("/api/bots/policy", body: PolicyBody(id: id, version: version, tools: tools))
    }
    /// `POST /api/bots/archive`. `version` is `Bot.version`.
    public func archiveBot(id: String, version: Int) async throws { try await post("/api/bots/archive", body: IDVersion(id: id, version: version)) }
    /// `POST /api/agents/topic`: the agent's next message opens a new conversation episode. Returns Core's `marked`
    /// (false when the agent has no open conversation yet). While the conversation is working Core refuses
    /// ("请等待当前任务结束后再开启新话题").
    public func newTopic(bot: String) async throws -> Bool {
        try await post("/api/agents/topic", body: TopicBody(botId: bot), as: MarkedResult.self).marked
    }
    /// `POST /api/resume` for a paused task.
    public func resume(task: String) async throws { try await post("/api/resume", body: TaskBody(taskId: task)) }

    // Routines
    /// `POST /api/routines`. Returns the routine id.
    public func saveRoutine(_ draft: RoutineDraft) async throws -> String { try await post("/api/routines", body: RoutineBody(draft), as: IDResult.self).id }
    public func toggleRoutine(id: String, version: Int, enabled: Bool) async throws {
        try await post("/api/routines/toggle", body: RoutineToggleBody(id: id, version: version, enabled: enabled))
    }
    /// `POST /api/routines/run`. The same `clientID` is idempotent.
    public func runRoutine(id: String, clientID: String) async throws { try await post("/api/routines/run", body: RoutineRunBody(id: id, clientId: clientID)) }

    /// Stops future scheduling while preserving existing execution records.
    public func deleteRoutine(id: String, version: Int) async throws {
        try await post("/api/routines/delete", body: RoutineDeleteBody(id: id, version: version))
    }

    // Background jobs
    /// `POST /api/jobs/input`: the user's direct reply to a job (steers its running round or starts the next one).
    /// The same `clientID` is idempotent; Core refuses a stopped job.
    public func jobInput(jobID: String, text: String, clientID: String, expected: Job? = nil) async throws {
        try await post("/api/jobs/input", body: JobInputBody(jobId: jobID, text: text, clientId: clientID,
            taskId: expected?.archiveVersion == nil ? nil : expected?.taskID, version: expected?.archiveVersion))
    }
    /// `POST /api/jobs/stop`: stops the job for good.
    public func stopJob(jobID: String, expected: Job? = nil) async throws {
        try await post("/api/jobs/stop", body: JobIDBody(jobId: jobID,
            taskId: expected?.archiveVersion == nil ? nil : expected?.taskID, version: expected?.archiveVersion))
    }
    /// `POST /api/jobs/split/stop`: stops the parts still running; finished ones keep their result.
    public func stopSplit(id: String) async throws { try await post("/api/jobs/split/stop", body: JobSplitBody(splitId: id)) }
    /// `POST /api/jobs/keep`: makes a lasting assistant of a finished helper. Returns its id.
    public func keepJob(jobID: String, name: String, appearance: AppearanceChoice) async throws -> String {
        try await post("/api/jobs/keep", body: JobKeepBody(jobId: jobID, name: name, appearance: appearance), as: IDResult.self).id
    }
    /// `GET /api/jobs/visual`.
    public func jobVisual(id: String) async throws -> JobVisual { try await get("/api/jobs/visual", query: [("id", id)]) }
    /// `POST /api/agents/stop-all`: the main chat and every open job of the assistant.
    public func stopAll(botID: String) async throws { try await post("/api/agents/stop-all", body: TopicBody(botId: botID)) }
    /// `GET /api/jobs/detail`.
    public func jobDetail(id: String) async throws -> JobDetail { try await get("/api/jobs/detail", query: [("id", id)]) }

    // Connectors
    /// `POST /api/connectors/save`. Returns the connector id.
    public func saveConnector(_ draft: ConnectorDraft) async throws -> String { try await post("/api/connectors/save", body: draft, as: IDResult.self).id }
    /// `POST /api/connectors/test` (Core waits up to 15 s). Returns the tool count.
    public func testConnector(id: String, version: Int) async throws -> Int {
        try await post("/api/connectors/test", IDVersion(id: id, version: version), timeout: 40, as: CountResult.self).count
    }
    public func toggleConnector(id: String, version: Int, enabled: Bool) async throws {
        try await post("/api/connectors/toggle", body: ConnectorToggleBody(id: id, version: version, enabled: enabled))
    }
    public func deleteConnector(id: String, version: Int) async throws { try await post("/api/connectors/delete", body: IDVersion(id: id, version: version)) }

    public func wecomState() async throws -> WecomState { try await get("/api/wecom") }
    public func wecomSave(_ app: WecomAppView?, wecomBotID: String, secret: String, name: String, botID: String) async throws {
        let body = WecomConfigBody(id: app?.id, version: app?.version, wecomBotId: wecomBotID, secret: secret, name: name, botId: botID)
        try await post("/api/wecom/save", body: body)
    }
    public func wecomRefreshCode(_ app: WecomAppView) async throws {
        try await post("/api/wecom/bind/start", body: IDVersion(id: app.id, version: app.version))
    }
    public func wecomToggle(_ app: WecomAppView) async throws {
        try await post("/api/wecom/toggle", body: ConnectorToggleBody(id: app.id, version: app.version, enabled: !app.enabled))
    }
    public func wecomDelete(_ app: WecomAppView) async throws {
        try await post("/api/wecom/delete", body: IDVersion(id: app.id, version: app.version))
    }

    // Feishu
    /// `POST /api/feishu/register/start`: begins the scan-to-create job (QR arrives via state).
    public func feishuRegisterStart(botID: String) async throws { try await post("/api/feishu/register/start", body: FeishuBotBody(botId: botID)) }
    public func feishuRegisterCancel() async throws { try await post("/api/feishu/register/cancel", body: EmptyPost()) }
    /// `POST /api/feishu/save`: paste an existing app (owner binds later via code).
    public func feishuSave(appID: String, secret: String, brand: String, botID: String) async throws -> String {
        try await post("/api/feishu/save", body: FeishuSaveBody(appId: appID, appSecret: secret, brand: brand, botId: botID), as: IDResult.self).id
    }
    /// `POST /api/feishu/bind/start`: returns the 6-digit owner bind code.
    public func feishuBindStart(id: String) async throws -> String { try await post("/api/feishu/bind/start", body: FeishuIDBody(id: id), as: BindCodeResult.self).code }
    public func feishuUserAuthStart(id: String) async throws { try await post("/api/feishu/user-auth/start", body: FeishuIDBody(id: id)) }
    public func feishuUserAuthCancel() async throws { try await post("/api/feishu/user-auth/cancel", body: EmptyPost()) }
    public func feishuChangeReceiver(id: String, version: Int, botID: String) async throws {
        try await post("/api/feishu/receiver", body: FeishuReceiverBody(id: id, version: version, botId: botID))
    }
    public func feishuToggle(id: String, version: Int, enabled: Bool) async throws {
        try await post("/api/feishu/toggle", body: FeishuToggleBody(id: id, version: version, enabled: enabled))
    }
    public func feishuDelete(id: String, version: Int) async throws { try await post("/api/feishu/delete", body: IDVersion(id: id, version: version)) }
    /// `GET /api/feishu/groups?id=`: groups the app's bot is in. `error` carries a failed refresh; the cached list is still returned.
    public func feishuGroups(id: String) async throws -> FeishuGroupList { try await get("/api/feishu/groups", query: [("id", id)]) }
    /// `POST /api/feishu/groups/save`: one group's reply mode and context. Saving an unclaimed group claims it for the bound owner.
    public func feishuSaveGroup(id: String, chatID: String, trigger: String, replyInThread: Bool, context: String, version: Int, jevConfig: FeishuJevConfig? = nil) async throws -> FeishuGroup {
        try await post("/api/feishu/groups/save", body: FeishuGroupBody(id: id, chatId: chatID, trigger: trigger, replyInThread: replyInThread, context: context, version: version, jevConfig: jevConfig), as: FeishuGroup.self)
    }
    public func feishuStickers() async throws -> FeishuStickerList { try await get("/api/feishu/stickers") }
    public func feishuCreateSticker(name: String, tags: [String], usageHint: String, data: Data) async throws -> FeishuStickerSaved {
        try await post("/api/feishu/stickers/create", FeishuStickerCreateBody(name: name, tags: tags, usageHint: usageHint, data: data.base64EncodedString()), timeout: 60)
    }
    public func feishuUpdateSticker(id: String, name: String, tags: [String], usageHint: String) async throws -> FeishuStickerSaved {
        try await post("/api/feishu/stickers/update", body: FeishuStickerUpdateBody(id: id, name: name, tags: tags, usageHint: usageHint), as: FeishuStickerSaved.self)
    }
    public func feishuDeleteSticker(id: String) async throws {
        try await post("/api/feishu/stickers/delete", body: IDBody(id: id))
    }

    // Chat attachments and permission mode
    /// Uploads chat attachments, using bounded requests for archives up to 100 MiB.
    public func uploadAttachment(botID: String, name: String, data: Data, uploadID: String = UUID().uuidString) async throws -> ChatAttachment {
        if ChatAttachment.isArchiveFileName(name) {
            guard !data.isEmpty, data.count <= ChatAttachment.maxArchiveBytes else {
                throw CoreError(kind: .http, message: ChatAttachment.archiveTooLargeMessage, status: 400)
            }
            return try await uploadArchive(botID: botID, name: name, data: data, uploadID: uploadID)
        }
        let video = ChatAttachment.isVideoFileName(name) || Self.isVideoData(data)
        let maxBytes = video ? ChatAttachment.maxVideoBytes : ChatAttachment.maxBytes
        guard !data.isEmpty, data.count <= maxBytes else {
            throw CoreError(kind: .http, message: video ? ChatAttachment.videoTooLargeMessage : ChatAttachment.tooLargeMessage, status: 400)
        }
        return try await post("/api/attachments", UploadBody(botId: botID, name: name, data: data.base64EncodedString()), timeout: 120)
    }

    private func uploadArchive(botID: String, name: String, data: Data, uploadID: String) async throws -> ChatAttachment {
        let partSize = ChatAttachment.archivePartBytes
        let count = (data.count + partSize - 1) / partSize
        var part = 0
        while part < count {
            try Task.checkCancellation()
            let start = data.startIndex + part * partSize
            let end = min(start + partSize, data.endIndex)
            let payload = ArchiveUploadBody(botId: botID, name: name, uploadId: uploadID, size: data.count, part: part,
                                            data: data[start..<end].base64EncodedString())
            let result: ArchiveUploadResult = try await post("/api/attachments/archive", payload, timeout: 120)
            if let attachment = result.attachment { return attachment }
            guard let next = result.nextPart, next > part, next < count else { break }
            part = next
        }
        throw CoreError(kind: .http, message: "压缩包上传未完成，请重试")
    }

    func cancelArchiveUpload(botID: String, uploadID: String) async {
        try? await post("/api/attachments/archive", body: ArchiveUploadCancelBody(botId: botID, uploadId: uploadID))
    }

    static func isVideoData(_ data: Data) -> Bool {
        let bytes = Array(data.prefix(128))
        if bytes.count >= 12 && bytes[4] == 0x66 && bytes[5] == 0x74 && bytes[6] == 0x79 && bytes[7] == 0x70 {
            let major = String(bytes: bytes[8..<12], encoding: .ascii) ?? ""
            if major == "qt  " { return true }
            let excluded: Set<String> = ["heic", "heix", "hevc", "hevx", "heim", "heis", "mif1", "msf1", "avif", "avis", "M4A ", "M4B ", "M4P ", "mp4a", "jp2 ", "jpx ", "jxl "]
            if !excluded.contains(major) {
                let mp4Brands: Set<String> = ["isom", "iso2", "iso3", "iso4", "iso5", "iso6", "mp41", "mp42", "mp71", "avc1", "hvc1", "hev1", "M4V ", "M4VH", "M4VP", "3gp4", "3gp5", "3gp6", "3gp7", "3g2a", "dash", "msnv", "f4v ", "kddi", "mmp4"]
                if mp4Brands.contains(major) { return true }
                var offset = 16
                while offset + 4 <= bytes.count {
                    let brand = String(bytes: bytes[offset..<(offset + 4)], encoding: .ascii) ?? ""
                    if mp4Brands.contains(brand) || brand == "qt  " { return true }
                    offset += 4
                }
            }
        }
        if bytes.count >= 12 && bytes[0] == 0x1a && bytes[1] == 0x45 && bytes[2] == 0xdf && bytes[3] == 0xa3 {
            for i in 4..<(bytes.count - 5) where bytes[i] == 0x42 && bytes[i + 1] == 0x82 {
                let end = min(bytes.count - 4, i + 7)
                for j in (i + 2)...end where bytes[j] == 0x77 && bytes[j + 1] == 0x65 && bytes[j + 2] == 0x62 && bytes[j + 3] == 0x6d {
                    return true
                }
            }
        }
        return false
    }
    /// `GET /api/attachments/<id>` with the bearer. `filename` is decoded from `Content-Disposition` (`attachment` when absent).
    public func downloadAttachment(id: String) async throws -> (data: Data, filename: String) {
        guard !id.isEmpty, !id.contains("/"), !id.contains("?"), !id.contains("#") else { throw CoreError(kind: .http, message: "附件不存在或不可访问", status: 404) }
        let (data, headers) = try await getData("/api/attachments/" + (id.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? id))
        return (data, Self.dispositionFilename(headers["content-disposition"]) ?? "attachment")
    }
    /// `POST /api/bots/approval-mode`. `version` is `Bot.approvalModeVersion`; a stale one fails with "权限模式已变化，请刷新".
    public func updateApprovalMode(id: String, mode: ApprovalMode, version: Int) async throws {
        try await post("/api/bots/approval-mode", body: ApprovalModeBody(id: id, mode: mode.rawValue, version: version))
    }

    // Devices and node
    /// `POST /api/devices`. The token is shown only once.
    public func pairDevice(name: String) async throws -> DevicePairing { try await post("/api/devices", body: NameBody(name: name)) }
    public func revokeDevice(id: String) async throws { try await post("/api/devices/revoke", body: IDBody(id: id)) }
    /// `POST /api/node`: sets the backend-readable directory. Loopback clients only; others get 403.
    public func configureNode(root: String) async throws -> NodeState { try await post("/api/node", body: RootBody(root: root)) }
    /// `POST /api/node/reconcile`. Loopback clients only.
    public func reconcileNode(callID: String, version: Int) async throws { try await post("/api/node/reconcile", body: ReconcileBody(callId: callID, version: version)) }

    // Settings
    /// `POST /api/config`. Refused while any task runs.
    public func saveModel(_ settings: ModelSettings) async throws { try await post("/api/config", body: settings) }
    /// `POST /api/models/limits`: saved overrides and the cached catalog answer for one model. Does not go online.
    /// Owner only (403 otherwise).
    public func modelLimits(provider: String, endpoint: String, model: String) async throws -> ModelLimitInfo {
        try await post("/api/models/limits", ModelLimitQuery(provider: provider, endpoint: endpoint, model: model, force: nil), timeout: 20)
    }
    /// `POST /api/models/limits/refresh`: refreshes the public models.dev catalog (cached 24 h unless `force`), then answers
    /// like ``modelLimits(provider:endpoint:model:)`` with ``ModelLimitInfo/refresh`` set. Nothing about the user is sent to models.dev.
    public func refreshModelLimits(provider: String, endpoint: String, model: String, force: Bool = false) async throws -> ModelLimitInfo {
        try await post("/api/models/limits/refresh", ModelLimitQuery(provider: provider, endpoint: endpoint, model: model, force: force), timeout: 40)
    }
    public func listModels(_ query: ModelCatalogQuery) async throws -> ModelCatalog {
        do { return try await post("/api/models/list", query, timeout: 40) }
        catch let error as CoreError where error.status == 404 {
            throw CoreError(kind: .unsupported, message: "当前服务暂不支持获取模型列表，请手动填写模型 ID", status: 404)
        }
    }

    // Memory
    public func memoryDocument(id: String, fromVersion: Int? = nil) async throws -> MemoryDocumentDetail {
        var query: [(String, String)] = [("id", id)]
        if let fromVersion { query.append(("fromVersion", String(fromVersion))) }
        return try await get("/api/memory/document", query: query)
    }
    public func saveMemory(_ draft: MemoryDraft) async throws -> MemorySaveResult { try await post("/api/memory", body: draft) }
    public func deleteMemory(id: String, version: Int) async throws { try await post("/api/memory/delete", body: MemoryDeleteBody(id: id, version: version)) }
    public func recallMemory(bot: String, query: String) async throws -> MemoryRecall {
        try await post("/api/memory/recall", BotQuery(botId: bot, query: query), timeout: 40)
    }
    /// `POST /api/memory/reflect`. Calls the model; can take up to 120 s.
    public func reflectMemory(bot: String, query: String) async throws -> MemoryReflection {
        try await post("/api/memory/reflect", BotQuery(botId: bot, query: query), timeout: 130)
    }
    public func expandMemory(bot: String, ref: String) async throws -> MemoryExpansion { try await post("/api/memory/expand", body: BotRef(botId: bot, ref: ref)) }
    public func previewForget(bot: String, query: String) async throws -> ForgetPreview { try await post("/api/memory/forget-preview", body: BotQuery(botId: bot, query: query)) }
    /// `POST /api/memory/forget` with the preview's `revision`.
    public func forget(bot: String, query: String, revision: String) async throws -> ForgetResult {
        try await post("/api/memory/forget", body: ForgetBody(botId: bot, query: query, revision: revision))
    }

    /// `GET /api/memory/retrieval` (owner only; others get 403).
    public func retrievalSettings() async throws -> RetrievalView { try await get("/api/memory/retrieval") }
    /// `POST /api/memory/retrieval` (owner only). Core tests the settings with a real request before storing them, which
    /// takes up to 15 s; a failed test or a stale version throws Core's text. Returns the stored view of both items.
    public func saveRetrieval(_ request: RetrievalSaveRequest) async throws -> RetrievalView {
        try await post("/api/memory/retrieval", request, timeout: 40)
    }
    /// `GET /api/memory/core?botId=` (owner only).
    public func coreMemory(bot: String) async throws -> CoreMemoryView { try await get("/api/memory/core", query: [("botId", bot)]) }
    /// `POST /api/memory/core` (owner only): replaces both lists of one scope. `version` is that scope's
    /// ``CoreMemoryEntry/version``. Core refuses lines over 1500 tokens in total and a stale version. Returns the view of `bot`.
    public func saveCoreMemory(bot: String, scope: CoreMemoryScope, about: [String], topics: [CoreMemoryTopic], version: Int) async throws -> CoreMemoryView {
        try await post("/api/memory/core", CoreMemorySaveBody(botId: bot, scope: scope.rawValue, about: about, topics: topics, version: version), timeout: 20)
    }

    // Preview
    /// `GET /api/preview?path=`.
    public func preview(path: String) async throws -> PreviewItem { try await get("/api/preview", query: [("path", path)]) }

    public func preview(botID: String, target: ChatFileTarget) async throws -> PreviewItem {
        try await get("/api/preview", query: [("bot", botID), target.parameter])
    }

    public func previewRaw(botID: String, target: ChatFileTarget) async throws -> Data {
        try await getData("/api/preview/raw", query: [("bot", botID), target.parameter]).data
    }
    /// `GET /api/preview?callId=`.
    public func preview(callID: String) async throws -> PreviewItem { try await get("/api/preview", query: [("callId", callID)]) }
}

extension CoreClient {
    public func todos() async throws -> [TodoItem] {
        let list: TodoList = try await get("/api/todos")
        return list.items
    }

    public func saveTodo(_ item: TodoItem, attachmentIds: [String]? = nil) async throws -> TodoItem {
        try await post("/api/todos/save", body: TodoSaveRequest(item: item, attachmentIds: attachmentIds))
    }

    public func performTodoAction(_ action: TodoAction) async throws {
        try await post("/api/todos/action", body: action)
    }

    public func setDailyPanel(_ action: DailyPanelAction) async throws {
        struct Receipt: Decodable { let ok: Bool }
        let receipt: Receipt = try await post("/api/todos/daily-panel", body: ["action": action])
        guard receipt.ok else { throw CoreError(kind: .decoding, message: "每日面板设置未保存") }
    }
}
