import AppIntents

/// The two buttons on the Live Activity. A Live Activity intent runs in the app's process, so the
/// extension only draws them. Allowing asks for Face ID on the Lock Screen, refusing does not.
struct AllowRequestIntent: LiveActivityIntent {
    static let title: LocalizedStringResource = "批准"
    static let isDiscoverable = false
    static let authenticationPolicy: IntentAuthenticationPolicy = .requiresAuthentication

    @Parameter(title: "会话") var key: String
    @Parameter(title: "请求") var request: String

    init() {}
    init(key: String, request: String) { self.key = key; self.request = request }

    func perform() async throws -> some IntentResult {
        await ActivityDecisions.shared.settle(key: key, request: request, allow: true)
        return .result()
    }
}

struct DenyRequestIntent: LiveActivityIntent {
    static let title: LocalizedStringResource = "拒绝"
    static let isDiscoverable = false

    @Parameter(title: "会话") var key: String
    @Parameter(title: "请求") var request: String

    init() {}
    init(key: String, request: String) { self.key = key; self.request = request }

    func perform() async throws -> some IntentResult {
        await ActivityDecisions.shared.settle(key: key, request: request, allow: false)
        return .result()
    }
}

/// The app installs `handler` at launch. The extension never does, and never runs an intent.
@MainActor
final class ActivityDecisions {
    static let shared = ActivityDecisions()
    var handler: ((_ key: String, _ request: String, _ allow: Bool) async -> Void)?

    func settle(key: String, request: String, allow: Bool) async {
        await handler?(key, request, allow)
    }
}
