import Foundation
import Observation
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

/// Device-local AGY account-pool connection. The machine token never leaves the computer.
public struct CliAgyPool: Sendable, Hashable, Codable {
    public var gatewayUrl: String

    public init(gatewayUrl: String) {
        self.gatewayUrl = gatewayUrl
    }

    /// Host (with non-default port) matching web `accountHost(gatewayUrl)`.
    public var host: String {
        Self.displayHost(for: gatewayUrl)
    }

    /// Hostname without IPv6 brackets, matching web `poolDefaultName(gatewayUrl)`.
    public var defaultName: String {
        Self.defaultName(for: gatewayUrl)
    }
}

/// Upsert payload for an AGY account-pool entry.
/// The one-time access code stays in memory only and is redacted from descriptions.
public struct CliAgyPoolInput: Sendable, Hashable, Encodable, CustomStringConvertible, CustomDebugStringConvertible {
    public var gatewayUrl: String
    public var accessCode: String?
    /// Import the existing `~/.config/agy-rotate-client` registration on this computer (read-only).
    public var importLocal: Bool?

    public init(gatewayUrl: String, accessCode: String? = nil, importLocal: Bool? = nil) {
        self.gatewayUrl = gatewayUrl
        let trimmed = accessCode?.trimmingCharacters(in: .whitespacesAndNewlines)
        self.accessCode = (trimmed?.isEmpty == false) ? trimmed : nil
        self.importLocal = importLocal == true ? true : nil
    }

    private enum CodingKeys: String, CodingKey {
        case gatewayUrl
        case accessCode
        case importLocal
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(gatewayUrl, forKey: .gatewayUrl)
        if let accessCode, !accessCode.isEmpty {
            try container.encode(accessCode, forKey: .accessCode)
        }
        if importLocal == true {
            try container.encode(true, forKey: .importLocal)
        }
    }

    public var description: String {
        "CliAgyPoolInput(gatewayUrl: \(gatewayUrl), hasAccessCode: \(accessCode != nil), importLocal: \(importLocal == true))"
    }

    public var debugDescription: String { description }
}

/// Local `agy-rotate-client` installation detected on the computer. Never contains tokens.
public struct CliAgyPoolLocalImport: Sendable, Hashable, Decodable {
    public var available: Bool
    public var gatewayUrl: String?
    public var added: Bool?

    public init(available: Bool, gatewayUrl: String? = nil, added: Bool? = nil) {
        self.available = available
        self.gatewayUrl = gatewayUrl
        self.added = added
    }
}

public enum CliAgyPoolStatusTone: String, Sendable, Hashable {
    case warn
    case danger
}

public enum CliAgyPoolNextAction: String, Sendable, Hashable {
    case none
    case reconnect
    case loginLocal
}

public struct CliAgyPoolStatus: Sendable, Hashable {
    public let label: String
    public let tone: CliAgyPoolStatusTone
    public let action: CliAgyPoolNextAction

    public init(label: String, tone: CliAgyPoolStatusTone, action: CliAgyPoolNextAction) {
        self.label = label
        self.tone = tone
        self.action = action
    }
}

// MARK: - Validation, Formatting & Status Rules

public extension CliAgyPool {
    static let defaultAgyAccountId = "default:agy"
    static let maxUrlLength = 16_384
    static let maxAccessCodeLength = 4_096

    private static let cmdMetaCharacters = Set("&|<>^%!\"\r\n")

    private struct ParsedGateway {
        let scheme: String
        /// Lowercased unbracketed host (compressed RFC 5952 IPv6 or ASCII DNS/IPv4).
        let unbracketedHost: String
        let isIPv6: Bool
        /// Non-default port (`nil` when omitted or matching scheme default 443/80).
        let port: Int?
        /// Path without trailing slashes (`""` for root).
        let normalizedPath: String

        var bracketedHost: String {
            isIPv6 ? "[\(unbracketedHost)]" : unbracketedHost
        }

        var displayHost: String {
            if let port { return "\(bracketedHost):\(port)" }
            return bracketedHost
        }

        var normalizedUrl: String {
            "\(scheme)://\(displayHost)\(normalizedPath)"
        }
    }

    /// Validates and normalizes an AGY account-pool gateway URL.
    /// Accepts `https://` everywhere and `http://` only for loopback (`localhost`, `127.0.0.1`, `[::1]`).
    /// Never looser than web `cliAgyPoolGatewayUrl` (`shared/cli-accounts.ts`) or Core `accounts.rs`.
    static func normalizedGatewayUrl(_ value: String) -> String? {
        parseGateway(value, allowNonLoopbackHttp: false)?.normalizedUrl
    }

    /// Default account name derived from the gateway URL hostname (without IPv6 brackets).
    /// Matches web `poolDefaultName`.
    static func defaultName(for raw: String) -> String {
        parseGateway(raw, allowNonLoopbackHttp: true)?.unbracketedHost ?? ""
    }

    /// Compact host (including non-default port, with IPv6 brackets) for display.
    /// Matches web `accountHost`.
    static func displayHost(for raw: String) -> String {
        parseGateway(raw, allowNonLoopbackHttp: true)?.displayHost ?? raw
    }

    /// Validates an access code (visible ASCII only, matching Core `accounts.rs` and `shared/cli-accounts.ts`).
    static func isValidAccessCode(_ raw: String) -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.count <= maxAccessCodeLength else { return false }
        return trimmed.unicodeScalars.allSatisfy { $0.value >= 0x21 && $0.value <= 0x7E }
    }

    /// Pure status + tone + next-action mapping for an AGY account-pool account.
    /// Mirrors web `accountStatusMeta` (`AccountWeeklyQuota.tsx`) and `agyPoolAccountAction`.
    static func status(for account: CliAccountView) -> CliAgyPoolStatus? {
        guard account.agyPool != nil else { return nil }
        return status(status: account.status, detail: account.statusDetail)
    }

    /// Pure status + tone + next-action mapping from raw account status & detail.
    static func status(status: CliAccountStatus, detail rawDetail: String?) -> CliAgyPoolStatus? {
        let detail = rawDetail ?? ""
        if status == .ok && detail.isEmpty { return nil }

        let nextAction = action(status: status, detail: detail)
        if detail.contains("令牌已失效") || detail.contains("身份不匹配") {
            return CliAgyPoolStatus(label: "令牌失效", tone: .danger, action: nextAction)
        }
        if detail.contains("额度已用尽") {
            return CliAgyPoolStatus(label: "额度用尽", tone: .warn, action: nextAction)
        }
        if detail.contains("本机 Antigravity") {
            return CliAgyPoolStatus(label: "需登录本机", tone: .warn, action: nextAction)
        }
        if detail.contains("未安装") {
            return CliAgyPoolStatus(label: "未安装 AGY", tone: .warn, action: nextAction)
        }
        if detail.contains("未接入") {
            return CliAgyPoolStatus(label: "未接入", tone: .danger, action: nextAction)
        }
        if detail.contains("无法连接") || detail.contains("心跳") {
            return CliAgyPoolStatus(label: "不可达", tone: .warn, action: nextAction)
        }
        switch status {
        case .unauth:
            return CliAgyPoolStatus(label: "令牌失效", tone: .danger, action: nextAction)
        case .conflict:
            return CliAgyPoolStatus(label: "未接入", tone: .danger, action: nextAction)
        case .missing:
            return CliAgyPoolStatus(label: "未安装 AGY", tone: .warn, action: nextAction)
        case .ok, .unknown:
            return CliAgyPoolStatus(label: detail.isEmpty ? "不可达" : detail, tone: .warn, action: nextAction)
        }
    }

    /// Pure next-action helper shared by list rows, new-session prompts, and initial-route routing.
    static func action(for account: CliAccountView) -> CliAgyPoolNextAction {
        guard account.agyPool != nil else { return .none }
        return action(status: account.status, detail: account.statusDetail)
    }

    static func action(status: CliAccountStatus, detail rawDetail: String?) -> CliAgyPoolNextAction {
        let detail = rawDetail ?? ""
        switch status {
        case .unauth:
            return detail.contains("本机 Antigravity") ? .loginLocal : .reconnect
        case .conflict, .missing:
            return .reconnect
        case .ok, .unknown:
            return .none
        }
    }

    /// Action button label for the given pool action.
    static func actionLabel(for action: CliAgyPoolNextAction) -> String? {
        switch action {
        case .none: nil
        case .reconnect: "重新接入"
        case .loginLocal: "登录本机"
        }
    }

    /// Fallback representation for the built-in local Antigravity account (`default:agy`).
    static func defaultAgyAccountFallback() -> CliAccountView {
        CliAccountView(
            id: defaultAgyAccountId,
            engine: .agy,
            name: "默认",
            builtIn: true,
            isDefault: true,
            sharedHome: false,
            continuationKey: "",
            dirLabel: "",
            status: .unauth
        )
    }

    /// Blocking issue message and action button label for New Session (mirrors web `newSessionAccountIssue`).
    static func newSessionIssue(engineLabel: String, account: CliAccountView) -> CliNewSessionAccountIssue? {
        guard account.status == .unauth || account.status == .missing || account.status == .conflict else { return nil }
        if account.api != nil {
            return CliNewSessionAccountIssue(
                message: "\(engineLabel)「\(account.name)」\(account.statusDetail ?? "配置不可用")",
                actionLabel: "编辑配置"
            )
        }
        if account.agyPool != nil {
            let st = status(for: account)
            let nextAction = action(for: account)
            return CliNewSessionAccountIssue(
                message: "\(engineLabel)「\(account.name)」\(st?.label ?? "不可用")",
                actionLabel: nextAction == .loginLocal ? "登录本机" : "重新接入"
            )
        }
        let suffix = account.status == .unauth ? "未登录" : account.status == .missing ? "目录缺失" : "配置冲突"
        return CliNewSessionAccountIssue(
            message: "\(engineLabel)「\(account.name)」\(suffix)",
            actionLabel: "前往登录"
        )
    }

    /// Form validation returning either a normalized submission or a Chinese user-facing error message.
    static func validateForm(
        rawUrl: String,
        rawName: String,
        rawCode: String,
        editing: CliAccountView?
    ) -> Result<CliAgyPoolFormSubmission, CliAgyPoolFormError> {
        let trimmedUrl = rawUrl.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedUrl.isEmpty else {
            return .failure(.message("请输入账号池地址"))
        }
        guard let normalizedUrl = normalizedGatewayUrl(trimmedUrl) else {
            return .failure(.message("账号池地址必须是 HTTPS，本机回环地址可使用 HTTP"))
        }
        let trimmedName = rawName.trimmingCharacters(in: .whitespacesAndNewlines)
        let resolvedName = trimmedName.isEmpty ? defaultName(for: normalizedUrl) : trimmedName
        guard !resolvedName.isEmpty else {
            return .failure(.message("请输入名称"))
        }
        let trimmedCode = rawCode.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmedCode.isEmpty && !isValidAccessCode(trimmedCode) {
            return .failure(.message("接入码仅支持英文可见字符，不能包含空白"))
        }
        let urlChanged = editing?.agyPool != nil && editing?.agyPool?.gatewayUrl != normalizedUrl
        if (editing == nil || urlChanged) && trimmedCode.isEmpty {
            return .failure(.message("请输入接入码，或使用本机已接入的账号池"))
        }
        let metadataOnly = editing != nil && !urlChanged && trimmedCode.isEmpty && editing?.status == .ok
        return .success(CliAgyPoolFormSubmission(
            gatewayUrl: normalizedUrl,
            name: resolvedName,
            accessCode: trimmedCode.isEmpty ? nil : trimmedCode,
            metadataOnly: metadataOnly
        ))
    }

    // MARK: Internal strict URL parser

    private static func parseGateway(_ rawInput: String, allowNonLoopbackHttp: Bool) -> ParsedGateway? {
        guard rawInput.count <= maxUrlLength, !rawInput.contains("\0") else { return nil }
        let trimmed = rawInput.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }

        // Reject whitespace, control characters, non-ASCII (e.g. IDN / non-ASCII paths where Foundation
        // diverges from WHATWG punycode/percent-encoding), cmd.exe metacharacters, backslashes, `?`, and `#`.
        for scalar in trimmed.unicodeScalars {
            if scalar.value < 0x21 || scalar.value > 0x7E { return nil }
        }
        for ch in trimmed {
            if ch.isWhitespace || cmdMetaCharacters.contains(ch) || ch == "\\" || ch == "?" || ch == "#" {
                return nil
            }
        }

        // Require explicit `https://` or `http://` (rejects `https:host`, `https:/host`, `https:///path`).
        guard let schemeSep = trimmed.range(of: "://") else { return nil }
        let scheme = String(trimmed[..<schemeSep.lowerBound]).lowercased()
        guard scheme == "https" || scheme == "http" else { return nil }

        let remainder = trimmed[schemeSep.upperBound...]
        guard !remainder.isEmpty, remainder.first != "/" else { return nil }

        let authority: Substring
        let rawPath: Substring
        if let slashIdx = remainder.firstIndex(of: "/") {
            authority = remainder[..<slashIdx]
            rawPath = remainder[slashIdx...]
        } else {
            authority = remainder
            rawPath = ""
        }

        // Refuse credentials (`user:pass@`, `user@`, `@host`).
        guard !authority.isEmpty, !authority.contains("@") else { return nil }

        // Split host and optional port from authority.
        let unbracketedHost: String
        let isIPv6: Bool
        let portString: Substring?

        if authority.first == "[" {
            guard let closeBracket = authority.firstIndex(of: "]") else { return nil }
            let rawIPv6 = String(authority[authority.index(after: authority.startIndex)..<closeBracket])
            guard let canonicalIPv6 = canonicalizeIPv6(rawIPv6) else { return nil }
            unbracketedHost = canonicalIPv6
            isIPv6 = true

            let afterBracket = authority[authority.index(after: closeBracket)...]
            if afterBracket.isEmpty {
                portString = nil
            } else if afterBracket.first == ":" {
                portString = afterBracket.dropFirst()
            } else {
                return nil
            }
        } else {
            if let colon = authority.firstIndex(of: ":") {
                let hostPart = authority[..<colon]
                let rest = authority[authority.index(after: colon)...]
                // Multiple colons outside brackets are invalid.
                guard !rest.contains(":") else { return nil }
                guard let validHost = validateAsciiHost(String(hostPart)) else { return nil }
                unbracketedHost = validHost
                isIPv6 = false
                portString = rest
            } else {
                guard let validHost = validateAsciiHost(String(authority)) else { return nil }
                unbracketedHost = validHost
                isIPv6 = false
                portString = nil
            }
        }

        // Validate optional port (strictly 1...65535; empty port `host:` rejected).
        var normalizedPort: Int? = nil
        if let portString {
            guard !portString.isEmpty,
                  portString.allSatisfy({ $0 >= "0" && $0 <= "9" }),
                  let value = Int(portString),
                  (1...65_535).contains(value) else {
                return nil
            }
            if !((scheme == "https" && value == 443) || (scheme == "http" && value == 80)) {
                normalizedPort = value
            }
        }

        let isLoopback = unbracketedHost == "localhost" || unbracketedHost == "127.0.0.1" || unbracketedHost == "::1"
        if !allowNonLoopbackHttp {
            guard scheme == "https" || (scheme == "http" && isLoopback) else { return nil }
        }

        // Validate path: reject dot segments (`.` / `..`) so Foundation and WHATWG never disagree.
        var path = String(rawPath)
        if !path.isEmpty {
            let segments = path.split(separator: "/", omittingEmptySubsequences: false)
            if segments.contains(".") || segments.contains("..") {
                return nil
            }
            while path.hasSuffix("/") {
                path.removeLast()
            }
        }

        let parsed = ParsedGateway(
            scheme: scheme,
            unbracketedHost: unbracketedHost,
            isIPv6: isIPv6,
            port: normalizedPort,
            normalizedPath: path
        )

        // Final sanity check with Foundation URLComponents.
        guard let components = URLComponents(string: parsed.normalizedUrl),
              components.user == nil,
              components.password == nil,
              components.query == nil,
              components.fragment == nil,
              components.url != nil else {
            return nil
        }

        return parsed
    }

    private static func canonicalizeIPv6(_ raw: String) -> String? {
        guard !raw.isEmpty, raw.count <= 45 else { return nil }
        guard raw.allSatisfy({ $0.isHexDigit || $0 == ":" || $0 == "." }) else { return nil }
        var addr = in6_addr()
        let ok = raw.withCString { inet_pton(AF_INET6, $0, &addr) }
        guard ok == 1 else { return nil }
        var buffer = [CChar](repeating: 0, count: Int(INET6_ADDRSTRLEN))
        guard inet_ntop(AF_INET6, &addr, &buffer, socklen_t(INET6_ADDRSTRLEN)) != nil else { return nil }
        let len = buffer.firstIndex(of: 0) ?? buffer.count
        let bytes = buffer[..<len].map { UInt8(bitPattern: $0) }
        return String(decoding: bytes, as: UTF8.self).lowercased()
    }

    private static func validateAsciiHost(_ raw: String) -> String? {
        guard !raw.isEmpty else { return nil }
        let lower = raw.lowercased()
        guard lower.allSatisfy({ ($0 >= "a" && $0 <= "z") || ($0 >= "0" && $0 <= "9") || $0 == "-" || $0 == "." || $0 == "_" }) else {
            return nil
        }
        // Reject leading dot or consecutive dots (`a..b`, `.example.test`).
        guard !lower.hasPrefix("."), !lower.contains("..") else { return nil }

        let strippedTrailingDot = lower.hasSuffix(".") ? String(lower.dropLast()) : lower
        guard !strippedTrailingDot.isEmpty else { return nil }
        let labels = strippedTrailingDot.split(separator: ".")
        guard let lastLabel = labels.last, !lastLabel.isEmpty else { return nil }

        // WHATWG parses any host whose final label is numeric (decimal/hex/octal) as IPv4.
        // Only accept strict canonical dotted-quad IPv4 (`a.b.c.d`, 0..255, no shorthand like `127.1` or `0x7f000001`).
        let lastLooksNumeric = lastLabel.allSatisfy({ $0 >= "0" && $0 <= "9" })
            || (lastLabel.hasPrefix("0x") && lastLabel.count > 2 && lastLabel.dropFirst(2).allSatisfy(\.isHexDigit))
        if lastLooksNumeric {
            guard !lower.hasSuffix("."), labels.count == 4 else { return nil }
            for part in labels {
                guard !part.isEmpty, part.count <= 3,
                      part.allSatisfy({ $0 >= "0" && $0 <= "9" }),
                      !(part.count > 1 && part.first == "0"),
                      let octet = Int(part), (0...255).contains(octet) else {
                    return nil
                }
            }
            return lower
        }

        // Standard DNS labels (allow `_` to match web/WHATWG `pool_1.example.test`).
        for label in labels {
            guard !label.isEmpty, !label.hasPrefix("-"), !label.hasSuffix("-") else { return nil }
        }
        return lower
    }
}

public struct CliNewSessionAccountIssue: Equatable, Sendable {
    public let message: String
    public let actionLabel: String

    public init(message: String, actionLabel: String) {
        self.message = message
        self.actionLabel = actionLabel
    }
}

public struct CliAgyPoolFormSubmission: Equatable, Sendable, CustomStringConvertible, CustomDebugStringConvertible {
    public let gatewayUrl: String
    public let name: String
    public let accessCode: String?
    public let metadataOnly: Bool

    public init(gatewayUrl: String, name: String, accessCode: String?, metadataOnly: Bool) {
        self.gatewayUrl = gatewayUrl
        self.name = name
        self.accessCode = accessCode
        self.metadataOnly = metadataOnly
    }

    public var description: String {
        "CliAgyPoolFormSubmission(gatewayUrl: \(gatewayUrl), name: \(name), hasAccessCode: \(accessCode != nil), metadataOnly: \(metadataOnly))"
    }

    public var debugDescription: String { description }
}

public enum CliAgyPoolFormError: Error, LocalizedError, Equatable, Sendable {
    case message(String)

    public var errorDescription: String? {
        switch self {
        case .message(let text): text
        }
    }
}

// MARK: - 5-Step Connection Flow State Machine

public enum CliAgyPoolConnectMode: String, Sendable, Hashable {
    case code
    case importLocal = "import"
    case edit
}

public enum CliAgyPoolStepKey: String, CaseIterable, Sendable, Hashable {
    case install
    case login
    case register
    case heartbeat
    case models

    public static let ordered: [CliAgyPoolStepKey] = [.install, .login, .register, .heartbeat, .models]
}

public enum CliAgyPoolStepStatus: String, Sendable, Hashable {
    case pending
    case running
    case done
    case error

    public var accessibilityLabel: String {
        switch self {
        case .pending: "等待中"
        case .running: "进行中"
        case .done: "已完成"
        case .error: "失败"
        }
    }
}

public struct CliAgyPoolStepState: Sendable, Hashable, Identifiable {
    public let key: CliAgyPoolStepKey
    public let label: String
    public var status: CliAgyPoolStepStatus
    public var detail: String?

    public var id: CliAgyPoolStepKey { key }

    public init(key: CliAgyPoolStepKey, label: String, status: CliAgyPoolStepStatus = .pending, detail: String? = nil) {
        self.key = key
        self.label = label
        self.status = status
        self.detail = detail
    }

    public static func initialSteps(mode: CliAgyPoolConnectMode) -> [CliAgyPoolStepState] {
        let registerLabel: String = switch mode {
        case .importLocal: "导入本机账号池"
        case .edit: "更新账号池配置"
        case .code: "注册账号池"
        }
        return [
            CliAgyPoolStepState(key: .install, label: "检查 Antigravity CLI"),
            CliAgyPoolStepState(key: .login, label: "检查本机登录"),
            CliAgyPoolStepState(key: .register, label: registerLabel),
            CliAgyPoolStepState(key: .heartbeat, label: "确认连接"),
            CliAgyPoolStepState(key: .models, label: "读取模型列表"),
        ]
    }
}

public struct CliAgyPoolConnectState: Sendable, Hashable {
    public let mode: CliAgyPoolConnectMode
    public let gatewayUrl: String
    public let accountName: String
    public let team: Bool
    public var accountId: String?
    public var modelCount: Int?
    public var needsLogin: Bool
    public var failedStep: CliAgyPoolStepKey?
    public var canRetry: Bool
    public var canBackToForm: Bool
    public var done: Bool
    public var steps: [CliAgyPoolStepState]

    public init(
        mode: CliAgyPoolConnectMode,
        gatewayUrl: String,
        accountName: String,
        team: Bool,
        accountId: String? = nil,
        modelCount: Int? = nil,
        needsLogin: Bool = false,
        failedStep: CliAgyPoolStepKey? = nil,
        canRetry: Bool = false,
        canBackToForm: Bool = false,
        done: Bool = false,
        steps: [CliAgyPoolStepState]
    ) {
        self.mode = mode
        self.gatewayUrl = gatewayUrl
        self.accountName = accountName
        self.team = team
        self.accountId = accountId
        self.modelCount = modelCount
        self.needsLogin = needsLogin
        self.failedStep = failedStep
        self.canRetry = canRetry
        self.canBackToForm = canBackToForm
        self.done = done
        self.steps = steps
    }

    /// Accessibility announcement describing step index, title, status, and optional detail.
    public func stepAccessibilityLabel(at index: Int) -> String {
        guard steps.indices.contains(index) else { return "" }
        let step = steps[index]
        var parts = ["第 \(index + 1) 步，共 \(steps.count) 步", step.label, step.status.accessibilityLabel]
        if let detail = step.detail, !detail.isEmpty {
            parts.append(detail)
        }
        return parts.joined(separator: "，")
    }
}

public struct CliAgyPoolConnectDependencies: Sendable {
    public var fetchHarnesses: @Sendable () async throws -> [CliHarnessStatus]
    public var installAgy: @Sendable () async throws -> CliHarnessStatus
    public var probeAccount: @Sendable (_ accountId: String) async throws -> [CliAccountView]
    public var upsertAccount: @Sendable (_ input: CliAccountUpsertInput) async throws -> CliAccountView
    public var fetchModels: @Sendable (_ accountId: String) async throws -> CliModelCatalog
    public var fetchAccounts: @Sendable () async throws -> [CliAccountView]
    public var scanPoolImport: @Sendable () async throws -> CliAgyPoolLocalImport
    public var onAccountsUpdated: @MainActor @Sendable ([CliAccountView]) -> Void
    public var onPoolImportUpdated: @MainActor @Sendable (CliAgyPoolLocalImport) -> Void
    public var fallbackAccounts: @MainActor @Sendable () -> [CliAccountView]
    public var errorText: @Sendable (_ error: Error) -> String

    public init(
        fetchHarnesses: @escaping @Sendable () async throws -> [CliHarnessStatus],
        installAgy: @escaping @Sendable () async throws -> CliHarnessStatus,
        probeAccount: @escaping @Sendable (_ accountId: String) async throws -> [CliAccountView],
        upsertAccount: @escaping @Sendable (_ input: CliAccountUpsertInput) async throws -> CliAccountView,
        fetchModels: @escaping @Sendable (_ accountId: String) async throws -> CliModelCatalog,
        fetchAccounts: @escaping @Sendable () async throws -> [CliAccountView] = { [] },
        scanPoolImport: @escaping @Sendable () async throws -> CliAgyPoolLocalImport = { CliAgyPoolLocalImport(available: false) },
        onAccountsUpdated: @escaping @MainActor @Sendable ([CliAccountView]) -> Void = { _ in },
        onPoolImportUpdated: @escaping @MainActor @Sendable (CliAgyPoolLocalImport) -> Void = { _ in },
        fallbackAccounts: @escaping @MainActor @Sendable () -> [CliAccountView] = { [] },
        errorText: @escaping @Sendable (_ error: Error) -> String = { CliErrorText.text(for: $0, fallback: "接入失败") }
    ) {
        self.fetchHarnesses = fetchHarnesses
        self.installAgy = installAgy
        self.probeAccount = probeAccount
        self.upsertAccount = upsertAccount
        self.fetchModels = fetchModels
        self.fetchAccounts = fetchAccounts
        self.scanPoolImport = scanPoolImport
        self.onAccountsUpdated = onAccountsUpdated
        self.onPoolImportUpdated = onPoolImportUpdated
        self.fallbackAccounts = fallbackAccounts
        self.errorText = errorText
    }

    public static func live(
        client: CoreClient,
        deviceId: String,
        supportsPool: Bool,
        fallbackAccounts: @escaping @MainActor @Sendable () -> [CliAccountView],
        onAccountsUpdated: @escaping @MainActor @Sendable ([CliAccountView]) -> Void,
        onPoolImportUpdated: @escaping @MainActor @Sendable (CliAgyPoolLocalImport) -> Void
    ) -> CliAgyPoolConnectDependencies {
        CliAgyPoolConnectDependencies(
            fetchHarnesses: { try await client.cliHarnessStatus(deviceId: deviceId) },
            installAgy: { try await client.cliInstallHarness(deviceId: deviceId, engine: .agy) },
            probeAccount: { accountId in
                try await client.cliProbeAccounts(deviceId: deviceId, id: accountId, includeQuota: false)
            },
            upsertAccount: { input in
                try await client.cliUpsertAccount(deviceId: deviceId, input: input)
            },
            fetchModels: { accountId in
                try await client.cliModels(deviceId: deviceId, engine: .agy, accountId: accountId)
            },
            fetchAccounts: { try await client.cliAccounts(deviceId: deviceId) },
            scanPoolImport: {
                guard supportsPool else { return CliAgyPoolLocalImport(available: false) }
                return try await client.cliScanAgyPool(deviceId: deviceId)
            },
            onAccountsUpdated: onAccountsUpdated,
            onPoolImportUpdated: onPoolImportUpdated,
            fallbackAccounts: fallbackAccounts
        )
    }
}

private enum CliAgyPoolFlowError: Error, LocalizedError {
    case message(String)
    var errorDescription: String? {
        switch self {
        case .message(let text): text
        }
    }
}

/// Drives the 5-step AGY account-pool connection flow (mirrors web `runPoolConnect`).
/// - One-time access codes live in memory only, are retained on register failure/timeout so the user
///   can retry directly (matching web), and are wiped immediately once registration succeeds or when
///   the flow is cancelled / reset. Once registration succeeds, no retry path calls `upsertAccount` again.
/// - Generation tracking gates every state update and both background tasks (failure-branch account
///   refresh and success-branch local pool scan) so cancelled, dismissed, retried, or superseded runs
///   never mutate current UI state.
@MainActor
@Observable
public final class CliAgyPoolConnector {
    public private(set) var progress: CliAgyPoolConnectState?
    public private(set) var isRunning = false

    @ObservationIgnored private var dependencies: CliAgyPoolConnectDependencies?
    @ObservationIgnored private var onAccessCodeConsumed: (@MainActor () -> Void)?
    @ObservationIgnored private var runGeneration = 0
    @ObservationIgnored private var activeTask: Task<Void, Never>?
    @ObservationIgnored private var refreshTask: Task<Void, Never>?
    @ObservationIgnored private var scanTask: Task<Void, Never>?
    @ObservationIgnored private var pendingResume: (@MainActor () -> Void)?
    @ObservationIgnored private var pendingAccessCode: String?
    @ObservationIgnored private var registerSucceededForRun = false
    @ObservationIgnored private var activeOptions: RunOptions?

    private struct RunOptions {
        let mode: CliAgyPoolConnectMode
        let gatewayUrl: String
        let accountName: String
        let team: Bool
        var existingId: String?
        let existingIsDefault: Bool
        let includeTeam: Bool
    }

    public init(
        dependencies: CliAgyPoolConnectDependencies? = nil,
        onAccessCodeConsumed: (@MainActor () -> Void)? = nil
    ) {
        self.dependencies = dependencies
        self.onAccessCodeConsumed = onAccessCodeConsumed
    }

    /// For unit tests to verify the one-time access code has been wiped from memory.
    internal var hasPendingAccessCode: Bool { pendingAccessCode != nil }

    public func configure(
        dependencies: CliAgyPoolConnectDependencies,
        onAccessCodeConsumed: (@MainActor () -> Void)? = nil
    ) {
        self.dependencies = dependencies
        self.onAccessCodeConsumed = onAccessCodeConsumed
    }

    public func start(
        mode: CliAgyPoolConnectMode,
        gatewayUrl: String,
        accountName: String,
        team: Bool,
        accessCode: String? = nil,
        existingId: String? = nil,
        existingIsDefault: Bool = false,
        includeTeam: Bool = true
    ) {
        let trimmedCode = accessCode?.trimmingCharacters(in: .whitespacesAndNewlines)
        pendingAccessCode = (trimmedCode?.isEmpty == false) ? trimmedCode : nil
        registerSucceededForRun = false
        let options = RunOptions(
            mode: mode,
            gatewayUrl: gatewayUrl,
            accountName: accountName,
            team: team,
            existingId: existingId,
            existingIsDefault: existingIsDefault,
            includeTeam: includeTeam
        )
        activeOptions = options
        launch(options: options, startFrom: .install, prevSteps: nil)
    }

    /// Resumes from step 3 (`register`) after local Antigravity Google sign-in succeeds.
    /// Idempotent: calling from both push and poll paths invokes continuation at most once.
    @discardableResult
    public func resumeAfterLocalLogin() -> Bool {
        guard progress?.needsLogin == true, let resume = pendingResume else { return false }
        pendingResume = nil
        resume()
        return true
    }

    /// Retries from the failed step. Once registration has succeeded, retries resume from
    /// post-registration steps and never call `upsertAccount` again.
    public func retry() {
        guard !isRunning, let state = progress, let failedStep = state.failedStep, state.canRetry, var options = activeOptions else {
            return
        }
        options.existingId = state.accountId ?? options.existingId
        let safeStartStep: CliAgyPoolStepKey
        if registerSucceededForRun && (failedStep == .install || failedStep == .login || failedStep == .register) {
            safeStartStep = .heartbeat
        } else {
            safeStartStep = failedStep
        }
        activeOptions = options
        launch(options: options, startFrom: safeStartStep, prevSteps: state.steps)
    }

    /// Returns from failed progress to the pool form (when no registration completed in this run).
    public func backToForm() {
        invalidateActiveRun(clearAccessCode: true)
        progress = nil
    }

    /// Cancels any active run and background tasks, drops pending login resumption, and wipes in-memory access code.
    public func cancel() {
        invalidateActiveRun(clearAccessCode: true)
        progress = nil
    }

    /// Awaits completion of the current async run task (for deterministic unit tests).
    internal func waitForCurrentStep() async {
        await activeTask?.value
    }

    /// Awaits completion of any background refresh task started on failure (for deterministic unit tests).
    internal func waitForBackgroundRefresh() async {
        await refreshTask?.value
    }

    /// Awaits completion of any background pool-import scan task started on success (for deterministic unit tests).
    internal func waitForBackgroundScan() async {
        await scanTask?.value
    }

    private func invalidateActiveRun(clearAccessCode: Bool) {
        runGeneration &+= 1
        activeTask?.cancel()
        activeTask = nil
        refreshTask?.cancel()
        refreshTask = nil
        scanTask?.cancel()
        scanTask = nil
        pendingResume = nil
        isRunning = false
        if clearAccessCode {
            pendingAccessCode = nil
            registerSucceededForRun = false
            activeOptions = nil
        }
    }

    private func launch(options: RunOptions, startFrom: CliAgyPoolStepKey, prevSteps: [CliAgyPoolStepState]?) {
        runGeneration &+= 1
        let myRunId = runGeneration
        activeTask?.cancel()
        refreshTask?.cancel()
        refreshTask = nil
        scanTask?.cancel()
        scanTask = nil
        pendingResume = nil

        let startIdx = CliAgyPoolStepKey.ordered.firstIndex(of: startFrom) ?? 0
        let baseSteps = prevSteps ?? CliAgyPoolStepState.initialSteps(mode: options.mode)
        var steps = baseSteps.enumerated().map { idx, step -> CliAgyPoolStepState in
            if idx < startIdx {
                return CliAgyPoolStepState(key: step.key, label: step.label, status: .done, detail: step.detail)
            }
            return CliAgyPoolStepState(key: step.key, label: step.label, status: .pending, detail: nil)
        }

        isRunning = true
        pushProgress(options: options, connectedId: options.existingId, steps: steps)

        activeTask = Task { @MainActor [weak self] in
            guard let self else { return }
            await self.execute(runId: myRunId, options: options, startIdx: startIdx, startFrom: startFrom, steps: &steps)
        }
    }

    private func pushProgress(
        options: RunOptions,
        connectedId: String?,
        steps: [CliAgyPoolStepState],
        needsLogin: Bool = false,
        failedStep: CliAgyPoolStepKey? = nil,
        done: Bool = false,
        modelCount: Int? = nil
    ) {
        let canRetry = failedStep != nil
        let canBackToForm = failedStep != nil && !registerSucceededForRun
        progress = CliAgyPoolConnectState(
            mode: options.mode,
            gatewayUrl: options.gatewayUrl,
            accountName: options.accountName,
            team: options.team,
            accountId: connectedId,
            modelCount: modelCount,
            needsLogin: needsLogin,
            failedStep: failedStep,
            canRetry: canRetry,
            canBackToForm: canBackToForm,
            done: done,
            steps: steps
        )
    }

    private func execute(
        runId: Int,
        options: RunOptions,
        startIdx: Int,
        startFrom: CliAgyPoolStepKey,
        steps: inout [CliAgyPoolStepState]
    ) async {
        guard let deps = dependencies else {
            if runGeneration == runId { isRunning = false }
            return
        }

        var connectedId = options.existingId

        func isCurrent() -> Bool {
            runGeneration == runId && !Task.isCancelled
        }

        func setStep(_ key: CliAgyPoolStepKey, _ status: CliAgyPoolStepStatus, detail: String? = nil) {
            guard isCurrent() else { return }
            if let idx = steps.firstIndex(where: { $0.key == key }) {
                steps[idx].status = status
                steps[idx].detail = detail
            }
            pushProgress(options: options, connectedId: connectedId, steps: steps)
        }

        defer {
            if runGeneration == runId {
                isRunning = false
            }
        }

        do {
            // 1. Ensure Antigravity CLI is installed (auto-install if absent).
            if startIdx <= 0 {
                setStep(.install, .running)
                let harnesses = (try? await deps.fetchHarnesses()) ?? []
                guard isCurrent() else { return }
                let agy = harnesses.first(where: { $0.engine == .agy })
                if agy?.installed != true {
                    setStep(.install, .running, detail: "正在安装 Antigravity CLI…")
                    let installed = try await deps.installAgy()
                    guard isCurrent() else { return }
                    let ver = installed.version.flatMap { $0.isEmpty ? nil : "v\($0)" } ?? "已安装"
                    setStep(.install, .done, detail: ver)
                } else {
                    let ver = agy?.version.flatMap { $0.isEmpty ? nil : "v\($0)" } ?? "已安装"
                    setStep(.install, .done, detail: ver)
                }
            }

            // 2. Ensure this computer has a local Antigravity Google sign-in.
            if startIdx <= 1 {
                setStep(.login, .running)
                let builtInId = CliAgyPool.defaultAgyAccountId
                let probed = (try? await deps.probeAccount(builtInId)) ?? deps.fallbackAccounts()
                guard isCurrent() else { return }
                if let builtIn = probed.first(where: { $0.id == builtInId }), builtIn.status == .unauth {
                    setStep(.login, .running, detail: "需要先登录本机 Antigravity")
                    pushProgress(options: options, connectedId: connectedId, steps: steps, needsLogin: true)
                    let capturedSteps = steps.map { step -> CliAgyPoolStepState in
                        step.key == .login ? CliAgyPoolStepState(key: step.key, label: step.label, status: .done, detail: "已登录") : step
                    }
                    var resumedOptions = options
                    resumedOptions.existingId = connectedId
                    pendingResume = { [weak self] in
                        guard let self, self.runGeneration == runId else { return }
                        self.launch(options: resumedOptions, startFrom: .register, prevSteps: capturedSteps)
                    }
                    return
                }
                setStep(.login, .done, detail: "已就绪")
            }

            // 3. Register / import / update pool account.
            // Keep the access code on failure/timeout so the user can retry directly; wipe it immediately once registration succeeds.
            if startIdx <= 2 && !registerSucceededForRun {
                setStep(.register, .running)
                let codeToSend = pendingAccessCode
                let poolInput = CliAgyPoolInput(
                    gatewayUrl: options.gatewayUrl,
                    accessCode: codeToSend,
                    importLocal: options.mode == .importLocal ? true : nil
                )
                let upsert = CliAccountUpsertInput(
                    id: connectedId,
                    engine: .agy,
                    name: options.accountName,
                    agyPool: poolInput,
                    team: (options.includeTeam && !options.existingIsDefault) ? options.team : nil
                )
                let saved = try await deps.upsertAccount(upsert)
                guard isCurrent() else { return }
                connectedId = saved.id
                activeOptions?.existingId = saved.id
                registerSucceededForRun = true
                pendingAccessCode = nil
                onAccessCodeConsumed?()
                setStep(.register, .done, detail: options.mode == .importLocal ? "已导入" : "已注册")
            }

            // 4. Confirm machine token with heartbeat.
            if startIdx <= 3 {
                guard let accountId = connectedId else {
                    throw CliAgyPoolFlowError.message("账号未保存")
                }
                setStep(.heartbeat, .running)
                let probedList = try await deps.probeAccount(accountId)
                guard isCurrent() else { return }
                guard let probed = probedList.first(where: { $0.id == accountId }), probed.status == .ok else {
                    let detail = probedList.first(where: { $0.id == accountId })?.statusDetail
                    let msg = (detail?.isEmpty == false) ? detail! : "账号池连接确认失败"
                    throw CliAgyPoolFlowError.message(msg)
                }
                setStep(.heartbeat, .done, detail: "正常")
            }

            // 5. Read model list through the account pool.
            if startIdx <= 4 {
                guard let accountId = connectedId else {
                    throw CliAgyPoolFlowError.message("账号未保存")
                }
                setStep(.models, .running)
                let catalog = try await deps.fetchModels(accountId)
                guard isCurrent() else { return }
                guard !catalog.models.isEmpty else {
                    throw CliAgyPoolFlowError.message("账号池未返回可用模型")
                }
                setStep(.models, .done, detail: "\(catalog.models.count) 个模型")
                if let latestAccounts = try? await deps.fetchAccounts() {
                    guard isCurrent() else { return }
                    deps.onAccountsUpdated(latestAccounts)
                }
                guard isCurrent() else { return }
                pushProgress(options: options, connectedId: connectedId, steps: steps, done: true, modelCount: catalog.models.count)
                scanTask?.cancel()
                scanTask = Task { @MainActor [weak self] in
                    guard let self, self.runGeneration == runId, !Task.isCancelled else { return }
                    guard let latestImport = try? await deps.scanPoolImport() else { return }
                    guard self.runGeneration == runId, !Task.isCancelled else { return }
                    deps.onPoolImportUpdated(latestImport)
                }
            }
        } catch is CancellationError {
            return
        } catch {
            guard isCurrent() else { return }
            let failedStep = steps.first(where: { $0.status == .running })?.key ?? startFrom
            let message: String
            if let flowError = error as? CliAgyPoolFlowError {
                message = flowError.localizedDescription
            } else {
                message = deps.errorText(error)
            }
            if let idx = steps.firstIndex(where: { $0.key == failedStep }) {
                steps[idx].status = .error
                steps[idx].detail = message
            }
            pushProgress(options: options, connectedId: connectedId, steps: steps, failedStep: failedStep)
            if connectedId != nil {
                refreshTask?.cancel()
                refreshTask = Task { @MainActor [weak self] in
                    guard let self, self.runGeneration == runId, !Task.isCancelled else { return }
                    guard let latestAccounts = try? await deps.fetchAccounts() else { return }
                    guard self.runGeneration == runId, !Task.isCancelled else { return }
                    deps.onAccountsUpdated(latestAccounts)
                }
            }
        }
    }
}
