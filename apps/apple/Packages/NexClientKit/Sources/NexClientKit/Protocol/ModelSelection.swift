import Foundation

// MARK: - Per-assistant model, visible models, unified memory

extension Bot {
    /// The model this assistant chats with (`selected_model`); nil while it follows the account default model.
    public var selectedModel: String? { row.string("selected_model").flatMap { $0.isEmpty ? nil : $0 } }
    /// Echoed as `version` by ``WorkspaceStore/setAgentModel(botID:model:)`` (`model_selection_version`, 0 until first change).
    public var modelSelectionVersion: Int { row.int("model_selection_version") ?? 0 }
    /// What the header and menus show: the assistant's own model, else the default model, else nil.
    public func effectiveModel(default defaultModel: String?) -> String? {
        selectedModel ?? defaultModel.flatMap { $0.isEmpty ? nil : $0 }
    }
}

/// `modelVisibility` of the state: which models the pickers offer for the current connection.
/// `models == nil` shows the whole provider directory; an array (possibly empty) is the saved shortlist.
public struct ModelVisibility: Sendable, Hashable, Codable {
    public var models: [String]?
    public var version: Int
    public init(models: [String]? = nil, version: Int = 0) { self.models = models; self.version = version }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        models = c.lenient(.init("models"))?.arrayValue?.compactMap(\.stringValue)
        version = c.lenient(.init("version"))?.intValue ?? 0
    }
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        if let models { try c.encode(models, forKey: .init("models")) } else { try c.encodeNil(forKey: .init("models")) }
        try c.encode(version, forKey: .init("version"))
    }
}

/// `memory/summary` and `memory/settings`: the account-wide long-term memory switch, the memory model
/// (empty follows the account default model), the backup model (empty: none) and lifetime memory token usage.
public struct MemorySummary: Sendable, Hashable, Codable {
    public struct KnowledgeQueue: Sendable, Hashable, Codable {
        public let pending, running, received, unknown: Int
        public let lastFinished: Int64?
    }
    public var knowledgeQueue: KnowledgeQueue?
    public var allowPlatformMuse = false
    public struct PlatformMemory: Sendable, Hashable, Codable {
        public var muse: Bool? = nil
        public let available: Bool
        public let label: String?
        public let model: String?
    }
    public var memoryModelSource: String = "custom"
    public var platformMemory: PlatformMemory?
    public var enabled: Bool
    public var model: String
    public var modelConnectionId: String?
    public var fallbackConnectionId: String?
    /// The backup may use another provider.
    public var fallbackModel: String
    /// The external bot that does the background work (nil: the memory model does it), and the bots that could.
    public var organizerBotId: String?
    public var organizers: [Organizer] = []
    public struct Organizer: Sendable, Hashable, Codable, Identifiable {
        public let id: String
        public let name: String
    }
    public var version: Int
    public var totalTokens: Int
    /// Some usage could not be measured: show the total as "≥ n".
    public var incomplete: Bool
    /// Optional staged Bot latency, cache, and compaction statistics (`botLatency`).
    public var botLatency: JSONValue?
    public init(enabled: Bool = false, model: String = "", modelConnectionId: String? = nil, fallbackModel: String = "", fallbackConnectionId: String? = nil, version: Int = 0, totalTokens: Int = 0, incomplete: Bool = false, botLatency: JSONValue? = nil) {
        self.enabled = enabled; self.model = model; self.modelConnectionId = modelConnectionId
        self.fallbackConnectionId = fallbackConnectionId; self.fallbackModel = fallbackModel; self.version = version; self.totalTokens = totalTokens; self.incomplete = incomplete; self.botLatency = botLatency
    }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        enabled = c.lenient(.init("enabled"))?.boolValue ?? false
        model = c.lenient(.init("model"))?.stringValue ?? ""
        modelConnectionId = c.lenient(.init("modelConnectionId"))?.stringValue
        fallbackConnectionId = c.lenient(.init("fallbackConnectionId"))?.stringValue
        fallbackModel = c.lenient(.init("fallbackModel"))?.stringValue ?? ""
        organizerBotId = c.lenient(.init("organizerBotId"))?.stringValue
        organizers = (try? c.decodeIfPresent([Organizer].self, forKey: .init("organizers"))) ?? []
        version = c.lenient(.init("version"))?.intValue ?? 0
        totalTokens = c.lenient(.init("totalTokens"))?.intValue ?? 0
        incomplete = c.lenient(.init("incomplete"))?.boolValue ?? false
        botLatency = c.lenient(.init("botLatency"))
        memoryModelSource = c.lenient(.init("memoryModelSource"))?.stringValue ?? "custom"
        knowledgeQueue = try? c.decodeIfPresent(KnowledgeQueue.self, forKey: .init("knowledgeQueue"))
        allowPlatformMuse = (try? c.decode(Bool.self, forKey: .init("allowPlatformMuse"))) ?? false
        platformMemory = try? c.decodeIfPresent(PlatformMemory.self, forKey: .init("platformMemory"))
    }
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        try c.encodeIfPresent(modelConnectionId, forKey: .init("modelConnectionId"))
        try c.encodeIfPresent(fallbackConnectionId, forKey: .init("fallbackConnectionId"))
        try c.encodeIfPresent(organizerBotId, forKey: .init("organizerBotId")); try c.encode(organizers, forKey: .init("organizers"))
        try c.encode(enabled, forKey: .init("enabled")); try c.encode(model, forKey: .init("model")); try c.encode(fallbackModel, forKey: .init("fallbackModel"))
        try c.encode(version, forKey: .init("version"))
        try c.encode(totalTokens, forKey: .init("totalTokens")); try c.encode(incomplete, forKey: .init("incomplete"))
        try c.encodeIfPresent(botLatency, forKey: .init("botLatency"))
        try c.encode(memoryModelSource, forKey: .init("memoryModelSource"))
        try c.encodeIfPresent(knowledgeQueue, forKey: .init("knowledgeQueue"))
        try c.encode(allowPlatformMuse, forKey: .init("allowPlatformMuse"))
        try c.encodeIfPresent(platformMemory, forKey: .init("platformMemory"))
    }
    /// "1,234" or "≥ 1,234" when ``incomplete``.
    public var totalLabel: String {
        let f = NumberFormatter(); f.numberStyle = .decimal; f.locale = Locale(identifier: "en_US")
        return (incomplete ? "≥ " : "") + (f.string(from: NSNumber(value: totalTokens)) ?? String(totalTokens))
    }
}

struct BotModelBody: Encodable { let id: String; let model: String; let provider: String; let endpoint: String; let version: Int }
struct ModelVisibilityBody: Encodable {
    let provider: String, endpoint: String, models: [String]?, version: Int
    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        try c.encode(provider, forKey: .init("provider")); try c.encode(endpoint, forKey: .init("endpoint"))
        if let models { try c.encode(models, forKey: .init("models")) } else { try c.encodeNil(forKey: .init("models")) }
        try c.encode(version, forKey: .init("version"))
    }
}
struct MemorySettingsBody: Encodable { let enabled: Bool; let model: String?; let modelConnectionId: String?; let fallbackModel: String?; let fallbackConnectionId: String?; let organizerBotId: String?; let memoryModelSource: String?; let allowPlatformMuse: Bool?; let version: Int }

extension CoreClient {
    /// `POST /api/bots/model`. An empty model follows the selected provider's default for new tasks.
    public func updateModel(id: String, model: String, provider: String, endpoint: String, version: Int) async throws {
        try await post("/api/bots/model", body: BotModelBody(id: id, model: model, provider: provider, endpoint: endpoint, version: version))
    }
    /// `POST /api/models/visibility` (owner only). `models == nil` shows every model. Returns the stored value.
    public func saveModelVisibility(provider: String, endpoint: String, models: [String]?, version: Int) async throws -> ModelVisibility {
        try await post("/api/models/visibility", body: ModelVisibilityBody(provider: provider, endpoint: endpoint, models: models, version: version))
    }
    /// `POST /api/models/images` (owner only, OpenAI-compatible connections): the image generation models. Returns the stored value.
    public func saveImageModelSelection(provider: String, endpoint: String, models: [String], version: Int) async throws -> ModelVisibility {
        try await post("/api/models/images", body: ModelVisibilityBody(provider: provider, endpoint: endpoint, models: models, version: version))
    }
    /// `POST /api/memory/summary` (owner only).
    public func memorySummary() async throws -> MemorySummary { try await post("/api/memory/summary", body: EmptyBody()) }
    /// `POST /api/memory/settings` (owner only). `model == nil` keeps the stored memory model; `""` follows the default model.
    /// `fallbackModel == nil` keeps the stored backup model; `""` removes it. The same goes for `organizerBotId`.
    public func saveMemorySettings(enabled: Bool, model: String?, modelConnectionId: String? = nil, fallbackModel: String? = nil, fallbackConnectionId: String? = nil, organizerBotId: String? = nil, memoryModelSource: String? = nil, allowPlatformMuse: Bool? = nil, version: Int) async throws -> MemorySummary {
        try await post("/api/memory/settings", body: MemorySettingsBody(enabled: enabled, model: model, modelConnectionId: modelConnectionId, fallbackModel: fallbackModel, fallbackConnectionId: fallbackConnectionId, organizerBotId: organizerBotId, memoryModelSource: memoryModelSource, allowPlatformMuse: allowPlatformMuse, version: version))
    }
}
