import Foundation

/// `--profile=NAME` / `NEXBOT_PROFILE`, `--origin=URL` / `NEXBOT_CORE_ORIGIN`, `--fixture` / `NEXBOT_FIXTURE=1`, `--auto-relaunch`, `--daemon-agent`, and `--background-upgrade`. Arguments win over the environment.
public struct LaunchOptions: Sendable, Equatable {
    public var profile: String?
    public var origin: String?
    public var fixture: Bool
    public var autoRelaunch: Bool
    public var daemonAgent: Bool
    public var backgroundUpgrade: Bool

    public init(
        profile: String? = nil,
        origin: String? = nil,
        fixture: Bool = false,
        autoRelaunch: Bool = false,
        daemonAgent: Bool = false,
        backgroundUpgrade: Bool = false
    ) {
        self.profile = profile
        self.origin = origin
        self.fixture = fixture
        self.autoRelaunch = autoRelaunch
        self.daemonAgent = daemonAgent
        self.backgroundUpgrade = backgroundUpgrade
    }

    public static func parse(arguments: [String], environment: [String: String]) -> LaunchOptions {
        func argument(_ prefix: String) -> String? { arguments.first { $0.hasPrefix(prefix) }.map { String($0.dropFirst(prefix.count)) } }
        func nonEmpty(_ s: String?) -> String? {
            guard let trimmed = s?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty else { return nil }
            return trimmed
        }
        let rawProfile = nonEmpty(argument("--profile=") ?? environment["NEXBOT_PROFILE"])
        let normalizedProfile = normalizeProfileName(rawProfile)
        let fixture = arguments.contains("--fixture") || environment["NEXBOT_FIXTURE"] == "1" || (normalizedProfile?.hasPrefix("fixture-") == true)
        let autoRelaunch = arguments.contains("--auto-relaunch")
        let daemonAgent = arguments.contains("--daemon-agent")
        let backgroundUpgrade = arguments.contains("--background-upgrade")
        return LaunchOptions(profile: normalizedProfile,
                             origin: nonEmpty(argument("--origin=") ?? environment["NEXBOT_CORE_ORIGIN"]),
                             fixture: fixture,
                             autoRelaunch: autoRelaunch,
                             daemonAgent: daemonAgent,
                             backgroundUpgrade: backgroundUpgrade)
    }

    /// Normalizes a raw `--profile` name so empty/whitespace resolves to `nil`, and any case/whitespace
    /// variant of `"default"` resolves to the single canonical `"default"` profile (R12).
    public static func normalizeProfileName(_ raw: String?) -> String? {
        guard let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty else {
            return nil
        }
        if trimmed.lowercased() == "default" {
            return "default"
        }
        return trimmed
    }

    private static func isSafeSingleProfileComponent(_ name: String) -> Bool {
        guard !name.isEmpty, name.count <= 64, name != ".", name != ".." else { return false }
        guard !name.contains("/"), !name.contains("\\"), !name.contains(".."), !name.contains("\0") else { return false }
        return name.unicodeScalars.allSatisfy { scalar in
            (scalar.value >= 0x30 && scalar.value <= 0x39)
                || (scalar.value >= 0x41 && scalar.value <= 0x5A)
                || (scalar.value >= 0x61 && scalar.value <= 0x7A)
                || scalar == "." || scalar == "_" || scalar == "-"
        }
    }

    /// True only when `name` is a single safe custom directory component (never `"default"` in any casing, `"."`, `".."`, or a path).
    public static func isValidCustomProfileName(_ name: String) -> Bool {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed == name, trimmed.lowercased() != "default" else { return false }
        return isSafeSingleProfileComponent(trimmed)
    }

    /// True only when `name` is a single safe directory component (never `"default"`, `"."`, `".."`, or a path).
    public static func isValidFixtureProfileName(_ name: String) -> Bool {
        isValidCustomProfileName(name)
    }

    /// True ONLY when running as the canonical production default profile (omitted `--profile`, empty, or
    /// case-insensitive `"default"`, and NEVER in fixture mode, R12).
    public var isDefaultProfile: Bool {
        guard !fixture else { return false }
        guard let normalized = Self.normalizeProfileName(profile) else { return true }
        return normalized == "default"
    }

    /// Canonical profile name for storage isolation. Fixture and custom profiles NEVER fall back to `"default"`
    /// and reject unsafe path segments (P0.04 / R12).
    public var effectiveProfile: String {
        if fixture {
            if let profile, Self.isValidFixtureProfileName(profile) { return profile }
            return "fixture-pid-\(ProcessInfo.processInfo.processIdentifier)"
        }
        guard let normalized = Self.normalizeProfileName(profile) else { return "default" }
        if normalized == "default" { return "default" }
        if Self.isValidCustomProfileName(normalized) { return normalized }
        return "custom-invalid-\(ProcessInfo.processInfo.processIdentifier)"
    }

    /// Validates the effective profile name before touching storage, Keychain, or sockets (never falls back to `"default"` on invalid custom names, R12).
    public func validatedProfile() throws -> String {
        if fixture {
            return try validatedFixtureProfile()
        }
        guard let normalized = Self.normalizeProfileName(profile) else { return "default" }
        if normalized == "default" { return "default" }
        guard Self.isValidCustomProfileName(normalized) else {
            throw CoreError(kind: .unsupported, message: "自定义 --profile 名称无效，已拒绝回退到默认配置")
        }
        return normalized
    }

    /// Validates an explicit `--profile` in fixture mode before creating isolated storage.
    public func validatedFixtureProfile() throws -> String {
        guard fixture else { return try validatedProfile() }
        if let profile {
            guard Self.isValidFixtureProfileName(profile) else {
                throw CoreError(kind: .unsupported, message: "Fixture --profile must be a single safe name (not default or a path)")
            }
            return profile
        }
        return "fixture-pid-\(ProcessInfo.processInfo.processIdentifier)"
    }

    /// Builds relaunch arguments for in-place app updates: preserves original `--profile` & `--origin`
    /// (plus `--fixture` when active) and adds one-shot `--auto-relaunch` (S2.24 / Stage 3).
    public func updateRelaunchArguments() -> [String] {
        var args: [String] = []
        if let normalized = Self.normalizeProfileName(profile) {
            args.append("--profile=\(normalized)")
        }
        if let cleanOrigin = origin?.trimmingCharacters(in: .whitespacesAndNewlines), !cleanOrigin.isEmpty {
            args.append("--origin=\(cleanOrigin)")
        }
        if fixture {
            args.append("--fixture")
        }
        args.append("--auto-relaunch")
        return args
    }

    /// Options of the running process.
    public static var current: LaunchOptions { parse(arguments: CommandLine.arguments, environment: ProcessInfo.processInfo.environment) }

    /// The validated override, or nil. Throws ``CoreError`` for a malformed address.
    public func originOverride() throws -> CoreOrigin? { try origin.map { try CoreOrigin($0) } }
}
