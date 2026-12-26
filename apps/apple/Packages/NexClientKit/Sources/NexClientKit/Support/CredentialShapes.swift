import Foundation

// Credential forms (docs/plans/2026-12-16-tone-ui-redesign.md §11.7),
// ported from `src/personal/credential-shapes.ts`.

public enum FeishuCredentialField: String, Sendable, Hashable {
    case appId
    case appSecret
}

public enum ProviderCredentialField: String, Sendable, Hashable {
    case name
    case endpoint
    case apiKey
}

public struct EndpointTidyResult: Sendable, Equatable {
    public let endpoint: String
    public let provider: String
    public let note: String?

    public init(endpoint: String, provider: String, note: String? = nil) {
        self.endpoint = endpoint
        self.provider = provider
        self.note = note
    }
}

public enum CredentialShapes {
    private static let feishuAppIDRegex = try! NSRegularExpression(pattern: #"^cli_[A-Za-z0-9]{8,}$"#)
    private static let feishuSecretRegex = try! NSRegularExpression(pattern: #"^[A-Za-z0-9]{24,64}$"#)
    private static let hostRegex = try! NSRegularExpression(
        pattern: #"^(?:[a-z0-9-]+\.)+[a-z]{2,6}(?::\d+)?(?:/\S*)?$"#,
        options: .caseInsensitive
    )
    private static let httpURLRegex = try! NSRegularExpression(pattern: #"^https?://\S+$"#, options: .caseInsensitive)
    private static let schemePrefixRegex = try! NSRegularExpression(pattern: #"^[a-z][a-z0-9+.-]*://"#, options: .caseInsensitive)
    private static let apiKeyRegex = try! NSRegularExpression(pattern: #"^[A-Za-z0-9][A-Za-z0-9_.:-]{19,}$"#)
    private static let trailingPathRegex = try! NSRegularExpression(
        pattern: #"/(chat/completions|messages|models)/?$"#,
        options: .caseInsensitive
    )
    private static let hasHostAndPathRegex = try! NSRegularExpression(pattern: #"^https?://[^/]+/."#, options: .caseInsensitive)
    private static let httpPrefixRegex = try! NSRegularExpression(pattern: #"^https?://"#, options: .caseInsensitive)
    private static let whitespaceRegex = try! NSRegularExpression(pattern: #"\s"#)
    private static let providerEndpointErrorRegex = try! NSRegularExpression(pattern: #"地址|URL|HTTPS|localhost"#, options: .caseInsensitive)
    private static let providerAPIKeyErrorRegex = try! NSRegularExpression(pattern: #"API Key"#, options: .caseInsensitive)
    private static let feishuAppIDErrorRegex = try! NSRegularExpression(pattern: #"App ID|已添加"#)

    private static let localHosts: Set<String> = ["127.0.0.1", "localhost", "::1", "[::1]"]

    private static func matches(_ regex: NSRegularExpression, _ text: String) -> Bool {
        regex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) != nil
    }

    public static func formatDisplayName(_ provider: String) -> String {
        switch provider {
        case "openai": "OpenAI 兼容"
        case "anthropic": "Anthropic"
        default: provider
        }
    }

    /// Distinguishes a paste/autofill replacement from single-character typing in SwiftUI fields.
    public static func isPasteLikeChange(old: String, new: String) -> Bool {
        let trimmed = new.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.count >= 8 else { return false }
        let delta = abs(new.count - old.count)
        if delta > 1 { return true }
        let oldChars = Array(old)
        let newChars = Array(new)
        var prefix = 0
        while prefix < oldChars.count && prefix < newChars.count && oldChars[prefix] == newChars[prefix] {
            prefix += 1
        }
        var suffix = 0
        while suffix < (oldChars.count - prefix) && suffix < (newChars.count - prefix)
                && oldChars[oldChars.count - 1 - suffix] == newChars[newChars.count - 1 - suffix] {
            suffix += 1
        }
        return prefix + suffix < min(oldChars.count, newChars.count)
    }

    // MARK: Feishu / Lark

    public static func feishuKind(_ raw: String) -> FeishuCredentialField? {
        let value = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if matches(feishuAppIDRegex, value) { return .appId }
        if matches(feishuSecretRegex, value) { return .appSecret }
        return nil
    }

    public static func feishuProblem(_ field: FeishuCredentialField, _ raw: String) -> String? {
        let value = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        switch field {
        case .appId:
            if value.isEmpty { return "请粘贴 App ID" }
            if !value.hasPrefix("cli_") {
                return feishuKind(value) == .appSecret ? "这像是 App Secret；App ID 以 cli_ 开头" : "App ID 以 cli_ 开头"
            }
            if matches(whitespaceRegex, value) || value.count < 12 { return "App ID 不完整，请完整复制" }
            return nil
        case .appSecret:
            if value.isEmpty { return "请粘贴 App Secret" }
            if value.hasPrefix("cli_") { return "这是 App ID，请粘贴它下方的 App Secret" }
            if matches(whitespaceRegex, value) || value.count < 16 { return "App Secret 不完整，请完整复制" }
            return nil
        }
    }

    public static func feishuErrorField(_ message: String) -> FeishuCredentialField? {
        matches(feishuAppIDErrorRegex, message) ? .appId : nil
    }

    // MARK: Model Provider

    public static func providerKind(_ raw: String) -> ProviderCredentialField? {
        let value = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if matches(httpURLRegex, value) || matches(hostRegex, value) { return .endpoint }
        if matches(apiKeyRegex, value) { return .apiKey }
        return nil
    }

    public static func sameEndpoint(_ lhs: String, _ rhs: String, provider: String) -> Bool {
        func address(_ text: String) -> String {
            tidyEndpoint(text, provider: provider).endpoint
                .replacingOccurrences(of: "/+$", with: "", options: .regularExpression)
        }
        return address(lhs) == address(rhs)
    }

    /// A pasted address made into the base URL the server joins paths onto: a missing scheme is added,
    /// and a copied request path is dropped (switching the API format when the path names the other one).
    public static func tidyEndpoint(_ raw: String, provider: String) -> EndpointTidyResult {
        var endpoint = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        var format = provider
        var notes: [String] = []

        if !endpoint.isEmpty && !matches(schemePrefixRegex, endpoint) && matches(hostRegex, endpoint) {
            endpoint = "https://\(endpoint)"
            notes.append("已补上 https://")
        }

        let range = NSRange(endpoint.startIndex..., in: endpoint)
        if let match = trailingPathRegex.firstMatch(in: endpoint, range: range),
           let fullRange = Range(match.range, in: endpoint),
           let groupRange = Range(match.range(at: 1), in: endpoint),
           matches(hasHostAndPathRegex, endpoint) {
            let dropped = "/\(endpoint[groupRange].lowercased())"
            endpoint = String(endpoint[..<fullRange.lowerBound])
            let wanted = dropped == "/chat/completions" ? "openai" : (dropped == "/messages" ? "anthropic" : format)
            notes.append("已去掉末尾的 \(dropped)")
            if wanted != format {
                format = wanted
                notes.append("API 格式改为 \(formatDisplayName(wanted))")
            }
        }

        return EndpointTidyResult(endpoint: endpoint, provider: format, note: notes.isEmpty ? nil : notes.joined(separator: "，"))
    }

    public static func providerProblem(_ field: ProviderCredentialField, _ raw: String, keySaved: Bool = false) -> String? {
        let value = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        switch field {
        case .name:
            return value.isEmpty ? "请填写名称" : nil
        case .apiKey:
            if value.isEmpty { return keySaved ? nil : "请粘贴 API Key" }
            if matches(httpPrefixRegex, value) { return "这是地址，请填到 Base URL" }
            if matches(whitespaceRegex, value) { return "API Key 不应包含空格，请重新复制" }
            return nil
        case .endpoint:
            if value.isEmpty { return "请填写 Base URL，例如 https://api.example.com/v1" }
            guard !matches(whitespaceRegex, value),
                  let comps = URLComponents(string: value),
                  let scheme = comps.scheme?.lowercased(), !scheme.isEmpty,
                  let host = comps.host, !host.isEmpty else {
                return "地址不完整，应以 https:// 开头"
            }
            if scheme != "https" && !(scheme == "http" && localHosts.contains(host.lowercased())) {
                return "须为 HTTPS；本地模型可用 http://localhost"
            }
            if !(comps.user ?? "").isEmpty || !(comps.password ?? "").isEmpty || comps.query != nil || comps.fragment != nil {
                return "地址里不能带账号、? 参数或 #"
            }
            return nil
        }
    }

    /// Which field a server error is about, so it shows beside that field.
    public static func providerErrorField(_ message: String) -> ProviderCredentialField? {
        if message.contains("名称") { return .name }
        if matches(providerAPIKeyErrorRegex, message) { return .apiKey }
        if matches(providerEndpointErrorRegex, message) { return .endpoint }
        return nil
    }
}
