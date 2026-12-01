import Foundation

// MARK: - NexBot Secrets protocol types

public enum SecretFieldType: String, Codable, Sendable, Hashable, CaseIterable {
    case text
    case email
    case url
    case password
    case multiline

    public var title: String {
        switch self {
        case .password: "密钥/密码"
        case .text: "文本"
        case .url: "网址"
        case .email: "邮箱"
        case .multiline: "多行文本"
        }
    }
}

public struct SecretField: Codable, Sendable, Hashable, Identifiable {
    public var key: String
    public var label: String
    public var type: SecretFieldType
    public var required: Bool?
    public var `default`: String?
    public var placeholder: String?

    public var id: String { key }

    public init(
        key: String,
        label: String,
        type: SecretFieldType,
        required: Bool? = nil,
        default defaultValue: String? = nil,
        placeholder: String? = nil
    ) {
        self.key = key
        self.label = label
        self.type = type
        self.required = required
        self.default = defaultValue
        self.placeholder = placeholder
    }
}

public struct SecretForm: Codable, Sendable, Hashable {
    public static let maxFields = 8
    public var fields: [SecretField]
    public init(fields: [SecretField]) { self.fields = fields }
}

public enum SecretRequestKind: String, Codable, Sendable, Hashable {
    case fill
    case reveal
}

public enum SecretRequestStatus: String, Codable, Sendable, Hashable {
    case pending
    case provided
    case dismissed
    case superseded
    case expired
    case revealed
}

public struct SecretCardView: Codable, Sendable, Hashable, Identifiable {
    public var requestId: String
    public var kind: SecretRequestKind
    public var itemId: String?
    public var scene: String
    public var form: SecretForm
    public var status: SecretRequestStatus
    public var update: Bool
    public var expiresAt: Int
    public var decidedAt: Int?
    public var decidedDevice: String?

    public var id: String { requestId }

    public init(
        requestId: String,
        kind: SecretRequestKind,
        itemId: String? = nil,
        scene: String,
        form: SecretForm,
        status: SecretRequestStatus = .pending,
        update: Bool = false,
        expiresAt: Int,
        decidedAt: Int? = nil,
        decidedDevice: String? = nil
    ) {
        self.requestId = requestId
        self.kind = kind
        self.itemId = itemId
        self.scene = scene
        self.form = form
        self.status = status
        self.update = update
        self.expiresAt = expiresAt
        self.decidedAt = decidedAt
        self.decidedDevice = decidedDevice
    }

    public static func decode(from value: JSONValue) -> SecretCardView? {
        guard case .object = value,
              let data = try? JSONEncoder().encode(value),
              let card = try? JSONDecoder().decode(SecretCardView.self, from: data)
        else { return nil }
        return card
    }
}

public struct SecretItemSummary: Codable, Sendable, Hashable, Identifiable {
    public var id: String
    public var scene: String
    public var form: SecretForm
    public var createdBy: String
    public var version: Int
    public var createdAt: Int
    public var updatedAt: Int
    public var lastUsedAt: Int?
    public var deletedAt: Int?

    public init(
        id: String,
        scene: String,
        form: SecretForm,
        createdBy: String = "",
        version: Int = 1,
        createdAt: Int = 0,
        updatedAt: Int = 0,
        lastUsedAt: Int? = nil,
        deletedAt: Int? = nil
    ) {
        self.id = id
        self.scene = scene
        self.form = form
        self.createdBy = createdBy
        self.version = version
        self.createdAt = createdAt
        self.updatedAt = updatedAt
        self.lastUsedAt = lastUsedAt
        self.deletedAt = deletedAt
    }
}

public struct SecretEventView: Codable, Sendable, Hashable, Identifiable {
    public var id: String
    public var itemId: String
    public var actor: String
    public var action: String
    public var toolCallId: String?
    public var sink: String?
    public var channel: String?
    public var createdAt: Int

    public init(
        id: String,
        itemId: String,
        actor: String,
        action: String,
        toolCallId: String? = nil,
        sink: String? = nil,
        channel: String? = nil,
        createdAt: Int
    ) {
        self.id = id
        self.itemId = itemId
        self.actor = actor
        self.action = action
        self.toolCallId = toolCallId
        self.sink = sink
        self.channel = channel
        self.createdAt = createdAt
    }
}

public struct SecretListResponse: Codable, Sendable, Hashable {
    public var items: [SecretItemSummary]
    public var deleted: [SecretItemSummary]
    public init(items: [SecretItemSummary] = [], deleted: [SecretItemSummary] = []) {
        self.items = items
        self.deleted = deleted
    }
}

public struct SecretDetailResponse: Codable, Sendable, Hashable {
    public var id: String
    public var scene: String
    public var form: SecretForm
    public var createdBy: String
    public var version: Int
    public var createdAt: Int
    public var updatedAt: Int
    public var lastUsedAt: Int?
    public var deletedAt: Int?
    public var events: [SecretEventView]
}

public struct SecretTicketResponse: Codable, Sendable, Hashable {
    public var requestId: String
    public var card: SecretCardView
}

public struct SecretSubmitResponse: Codable, Sendable, Hashable {
    public var ok: Bool
    public var requestId: String
    public var itemId: String
    public var scene: String
    public var version: Int
}

public struct SecretRevealResponse: Codable, Sendable, Hashable {
    public var itemId: String
    public var scene: String
    public var form: SecretForm
    public var values: [String: String]
    public var revealedAt: Int
    public var ttlMs: Int
}

/// Tracks foreground validity across an in-flight reveal request and display window.
public struct SecretRevealGuard: Sendable, Hashable {
    private(set) public var generation: Int = 0

    public init() {}

    /// Starts a reveal request only when the app is currently active in the foreground.
    public mutating func begin(isForeground: Bool) -> Int? {
        guard isForeground else { return nil }
        generation &+= 1
        return generation
    }

    /// Invalidates any in-flight reveal request (called on background, resign active, screen sleep, or disappear).
    public mutating func invalidate() {
        generation &+= 1
    }

    /// Returns true only when the request was never invalidated AND the app is still in the foreground.
    public func canDisplay(token: Int, isForeground: Bool) -> Bool {
        token == generation && isForeground
    }
}

/// Masks every non-newline character while preserving exact line breaks for multiline secret fields.
public enum SecretMultilineMask {
    public static func mask(_ text: String) -> String {
        guard !text.isEmpty else { return "" }
        return text
            .split(omittingEmptySubsequences: false, whereSeparator: \.isNewline)
            .map { String(repeating: "•", count: $0.count) }
            .joined(separator: "\n")
    }
}
