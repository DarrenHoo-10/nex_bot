import Foundation
import CryptoKit
#if canImport(CoreFoundation)
import CoreFoundation
#endif
#if canImport(Darwin)
import Darwin
#endif

/// Four explicit states of macOS `SMAppService.agent` login item registration (Stage 3 / R12).
public enum LaunchAgentRegistrationStatus: String, Sendable, Equatable, Codable, CaseIterable {
    case enabled
    case requiresApproval
    case notRegistered
    case notFound

    /// Concise status label for UI presentation (no explanatory paragraphs).
    public var label: String {
        switch self {
        case .enabled: "已启用"
        case .requiresApproval: "需在系统设置中批准"
        case .notRegistered: "未开启"
        case .notFound: "未找到后台服务配置"
        }
    }
}

/// Enforces R12: ONLY the single canonical default profile (omitted `--profile`, empty, or
/// trimmed case-insensitive `"default"`, non-fixture) may register/query/unregister `SMAppService.agent`.
/// Custom `--profile` and `--fixture` instances MUST NEVER touch `SMAppService` or fall back to default
/// storage, Keychain accounts, or Unix sockets.
public enum LaunchAgentPolicy {
    public static func canManageLaunchAgent(options: LaunchOptions) -> Bool {
        options.isDefaultProfile && !options.fixture
    }

    public static func plistName(bundleIdentifier: String) -> String {
        "\(bundleIdentifier).daemon.plist"
    }

    public static func label(bundleIdentifier: String) -> String {
        "\(bundleIdentifier).daemon"
    }

    public static func executorKeychainAccount(for options: LaunchOptions) throws -> String {
        guard !options.fixture else {
            throw CoreError(kind: .unsupported, message: "Fixture 模式禁止访问真实钥匙串")
        }
        let validated = try options.validatedProfile()
        return "executor-key:\(validated)"
    }

    public static func credentialKeychainAccount(for options: LaunchOptions) throws -> String {
        guard !options.fixture else {
            throw CoreError(kind: .unsupported, message: "Fixture 模式禁止访问真实钥匙串")
        }
        return try options.validatedProfile()
    }

    public static func profileStorageName(for options: LaunchOptions) throws -> String {
        try options.validatedProfile()
    }
}

/// Per-profile state record inside `handoff-journal.json` (aligned with `server/personal-os/update-coordinator.ts`).
public struct UpdateHandoffProfileRecord: Codable, Sendable, Equatable {
    public var profileDir: String
    public var phase: String
    public var initialCommandSeq: Int
    public var wasActiveBeforeHandoff: Bool
    public var previousDaemonPid: Int?
    public var previousDaemonCreateTime: String?
    public var candidateDaemonPid: Int?
    public var candidateDaemonCreateTime: String?
    public var endpointsVerified: Bool
    public var error: String?
    /// Two-phase rollback spawn marker (`S3.26`): persisted `true` BEFORE spawning restored old Daemon,
    /// cleared to `false` immediately once the newly spawned `(previousDaemonPid, previousDaemonCreateTime)` is persisted.
    public var previousDaemonLaunchPending: Bool?
    /// Two-phase candidate spawn marker (`S3.32`): persisted `true` BEFORE spawning candidate Daemon,
    /// cleared to `false` immediately once `(candidateDaemonPid, candidateDaemonCreateTime)` is persisted.
    public var candidateDaemonLaunchPending: Bool?
    /// Pre-drain request tracking (`S3.35`): set `true` BEFORE sending `enter_draining` IPC so a lost reply
    /// still triggers verified `cancel_draining` during abort instead of leaving a draining Daemon behind.
    public var drainingRequestSent: Bool?
    /// Pre-prepare request tracking (`S3.72`): set `true` BEFORE sending `prepare_handoff` IPC so a lost reply
    /// after the Daemon cleanly released `runtime.lock` & exited triggers restoration instead of dead-end `deferred`!
    public var prepareRequestSent: Bool?
    /// Headless/GUI reserve-before-spawn marker (`S3.19`/`S3.32`/`S3.33`): persisted `true` BEFORE calling `spawn`
    /// so a PID-less record after crash/2nd-write failure is treated as outcome-unknown (NEVER "never started").
    public var spawnAttempted: Bool?
    /// Dedicated restricted `--cleanup-only` child tracking (`S3.54`/`S3.69`/`S3.70`): NEVER shares fields with `candidateDaemonPid`
    /// or `previousDaemonPid`; `cleanupReservationId` pairs this entry with `<profileDir>/cleanup-spawn.json` across generations!
    public var cleanupDaemonLaunchPending: Bool?
    public var cleanupDaemonPid: Int?
    public var cleanupDaemonCreateTime: String?
    public var cleanupReservationId: String?
    /// Persistent fail-closed evidence (`S3.132`): set `true` whenever an originally-active profile in a
    /// non-protocol-verified-exit state lacks `previousDaemonPid` (or `prepared_restarting` lacks `previousDaemonPid`)
    /// so repeated recoveries ALWAYS block in pre-flight and NEVER fall through to `executeRecoveryRollback` to spawn!
    public var unverifiedMissingPreviousIdentity: Bool?

    public init(
        profileDir: String,
        phase: String,
        initialCommandSeq: Int,
        wasActiveBeforeHandoff: Bool,
        previousDaemonPid: Int? = nil,
        previousDaemonCreateTime: String? = nil,
        candidateDaemonPid: Int? = nil,
        candidateDaemonCreateTime: String? = nil,
        endpointsVerified: Bool = false,
        error: String? = nil,
        previousDaemonLaunchPending: Bool? = nil,
        candidateDaemonLaunchPending: Bool? = nil,
        drainingRequestSent: Bool? = nil,
        prepareRequestSent: Bool? = nil,
        spawnAttempted: Bool? = nil,
        cleanupDaemonLaunchPending: Bool? = nil,
        cleanupDaemonPid: Int? = nil,
        cleanupDaemonCreateTime: String? = nil,
        cleanupReservationId: String? = nil,
        unverifiedMissingPreviousIdentity: Bool? = nil
    ) {
        self.profileDir = profileDir
        self.phase = phase
        self.initialCommandSeq = initialCommandSeq
        self.wasActiveBeforeHandoff = wasActiveBeforeHandoff
        self.previousDaemonPid = previousDaemonPid
        self.previousDaemonCreateTime = previousDaemonCreateTime
        self.candidateDaemonPid = candidateDaemonPid
        self.candidateDaemonCreateTime = candidateDaemonCreateTime
        self.endpointsVerified = endpointsVerified
        self.error = error
        self.previousDaemonLaunchPending = previousDaemonLaunchPending
        self.candidateDaemonLaunchPending = candidateDaemonLaunchPending
        self.drainingRequestSent = drainingRequestSent
        self.prepareRequestSent = prepareRequestSent
        self.spawnAttempted = spawnAttempted
        self.cleanupDaemonLaunchPending = cleanupDaemonLaunchPending
        self.cleanupDaemonPid = cleanupDaemonPid
        self.cleanupDaemonCreateTime = cleanupDaemonCreateTime
        self.cleanupReservationId = cleanupReservationId
        self.unverifiedMissingPreviousIdentity = unverifiedMissingPreviousIdentity
    }
}

/// Main macOS `.app` bundle identity persisted alongside executor digests (`S3.39`) so GUI-only updates with
/// identical executor `rootDigest` NEVER suffer forward/reverse swap-direction ambiguity during crash recovery.
public struct AppBundleIdentity: Codable, Sendable, Equatable {
    public var bundleIdentifier: String
    public var shortVersion: String
    public var bundleVersion: String
    /// Lowercase 64-hex SHA-256 of the main app executable (`Contents/MacOS/<CFBundleExecutable>`).
    public var executableDigest: String

    public init(
        bundleIdentifier: String,
        shortVersion: String,
        bundleVersion: String,
        executableDigest: String
    ) {
        self.bundleIdentifier = bundleIdentifier
        self.shortVersion = shortVersion
        self.bundleVersion = bundleVersion
        self.executableDigest = executableDigest.lowercased()
    }

    public var isValid: Bool {
        guard !bundleIdentifier.isEmpty,
              !shortVersion.isEmpty,
              executableDigest.count == 64
        else { return false }
        // S3.137: Strictly enforce canonical lowercase 64-hex `[0-9a-f]` across GUI & helper (reject uppercase `A-F`).
        return executableDigest.unicodeScalars.allSatisfy { s in
            (s.value >= 0x30 && s.value <= 0x39)
                || (s.value >= 0x61 && s.value <= 0x66)
        }
    }

    /// Reads `Contents/Info.plist` and hashes `Contents/MacOS/<CFBundleExecutable>` with SHA-256 (`S3.39`).
    /// Strictly rejects symlinks on `Info.plist` or main executable (pure `Foundation` + `CryptoKit`, macOS 14 & iOS 17).
    public static func read(from appBundleURL: URL) throws -> AppBundleIdentity {
        let infoURL = appBundleURL.appendingPathComponent("Contents/Info.plist")
        #if canImport(Darwin)
        var infoStat = stat()
        guard lstat(infoURL.path, &infoStat) == 0, (infoStat.st_mode & S_IFMT) == S_IFREG else {
            throw CoreError(kind: .unsupported, message: "应用包缺少有效 Info.plist")
        }
        #endif
        let infoData = try Data(contentsOf: infoURL)
        guard let plist = try PropertyListSerialization.propertyList(from: infoData, options: [], format: nil) as? [String: Any],
              let bundleID = plist["CFBundleIdentifier"] as? String, !bundleID.isEmpty,
              let shortVersion = plist["CFBundleShortVersionString"] as? String, !shortVersion.isEmpty
        else {
            throw CoreError(kind: .unsupported, message: "应用包 Info.plist 缺少有效标识或版本号")
        }
        let bundleVersion = (plist["CFBundleVersion"] as? String) ?? ""
        let execName = (plist["CFBundleExecutable"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? "NexBot"
        guard !execName.contains("/"), execName != ".", execName != ".." else {
            throw CoreError(kind: .unsupported, message: "应用包主可执行文件名无效")
        }
        let execURL = appBundleURL
            .appendingPathComponent("Contents/MacOS", isDirectory: true)
            .appendingPathComponent(execName)
        #if canImport(Darwin)
        var execStat = stat()
        guard lstat(execURL.path, &execStat) == 0, (execStat.st_mode & S_IFMT) == S_IFREG else {
            throw CoreError(kind: .unsupported, message: "应用包缺少有效主可执行文件（\(execName)）")
        }
        #endif
        let handle = try FileHandle(forReadingFrom: execURL)
        defer { try? handle.close() }
        var hasher = SHA256()
        while true {
            let chunk = try handle.read(upToCount: 65536) ?? Data()
            if chunk.isEmpty { break }
            hasher.update(data: chunk)
        }
        let digest = hasher.finalize().map { String(format: "%02x", $0) }.joined()
        return AppBundleIdentity(
            bundleIdentifier: bundleID,
            shortVersion: shortVersion,
            bundleVersion: bundleVersion,
            executableDigest: digest
        )
    }
}

/// Immutable running-process GUI bundle identity pinned ONCE at process launch (`S3.57`),
/// preventing a still-running old GUI at `/Applications/NexBot.app` from re-reading a newly swapped
/// on-disk bundle during "Retry Verification" and impersonating the new GUI!
public final class PinnedRunningAppIdentity: Sendable {
    public let canonicalBundlePath: String
    public let identity: AppBundleIdentity?

    public init(
        bundleURL: URL,
        reader: (URL) throws -> AppBundleIdentity = { try AppBundleIdentity.read(from: $0) }
    ) {
        self.canonicalBundlePath = bundleURL.resolvingSymlinksInPath().standardizedFileURL.path
        self.identity = try? reader(bundleURL)
    }

    public static func captureAtLaunch(
        bundleURL: URL,
        reader: (URL) throws -> AppBundleIdentity = { try AppBundleIdentity.read(from: $0) }
    ) -> PinnedRunningAppIdentity {
        PinnedRunningAppIdentity(bundleURL: bundleURL, reader: reader)
    }
}

/// Persistent update handoff journal (`handoff-journal.json`, schema version 1 — aligned with Node `update-coordinator.ts`, F03).
public struct UpdateHandoffJournal: Codable, Sendable, Equatable {
    public static let filename = "handoff-journal.json"

    public static let kindUpdateHandoff = "update_handoff"
    public static let kindHeadlessBootReservation = "headless_boot_reservation"
    public static let validKinds: Set<String> = [
        kindUpdateHandoff, kindHeadlessBootReservation,
    ]

    public static let validProfilePhases: Set<String> = [
        "pending", "idle_skip", "draining", "prepared", "prepared_restart_pending", "prepared_restarting",
        "restored_active", "cancel_draining_pending",
        "launching_candidate", "candidate_ready", "rolling_back", "rolled_back",
        "stop_preempted", "deferred", "cancelled", "blocked_unverified", "failed",
    ]

    public static let validOverallPhases: Set<String> = [
        "inspecting", "draining", "swapping", "verifying_candidates",
        "committed", "deferred", "cancelled", "rolling_back", "rolled_back",
        "stop_preempted", "blocked_unverified", "failed",
    ]

    public static let terminalOverallPhases: Set<String> = [
        "committed", "rolled_back", "cancelled", "deferred", "stop_preempted",
    ]

    public var isTerminal: Bool {
        Self.terminalOverallPhases.contains(phase)
    }

    /// Distinguishes update handoffs (`"update_handoff"`) from headless boot reservations (`"headless_boot_reservation"`, `S3.19`/`S3.20`).
    /// Backward-compatible with v1 journals where `kind` was omitted (defaults to `"update_handoff"`).
    public var effectiveKind: String {
        kind ?? Self.kindUpdateHandoff
    }

    /// Strictly validates a PID before converting to `Int32` (`S3.29`): rejects `<= 1` and `> Int32.max`
    /// so malformed journals NEVER trigger an uncatchable `Int32(...)` trap or false-exited `<= 1` bypass.
    public static func checkedPid32(_ pid: Int) -> Int32? {
        guard pid > 1, let exact = Int32(exactly: pid) else { return nil }
        return exact
    }

    public static func isValidProcessID(_ pid: Int) -> Bool {
        checkedPid32(pid) != nil
    }

    public static let settlementCandidateAllStopped = "candidate_all_stopped"
    public static let settlementPreviousAllStopped = "previous_all_stopped"
    public static let settlementPreviousRollbackRelaunch = "previous_rollback_relaunch"
    public static let settlementCandidateActiveRelaunch = "candidate_active_relaunch"
    public static let validPendingRelaunchSettlements: Set<String> = [
        settlementCandidateAllStopped,
        settlementPreviousAllStopped,
        settlementPreviousRollbackRelaunch,
        settlementCandidateActiveRelaunch,
    ]

    public var version: Int
    public var kind: String?
    public var handoffId: String
    public var coordinatorPid: Int?
    public var coordinatorCreateTime: String?
    public var targetVersion: String
    public var authorizedCandidatePath: String
    public var candidateManifestPath: String
    public var candidateAnchorRootDigest: String
    public var candidateAppIdentity: AppBundleIdentity?
    public var previousVersionPath: String
    public var previousManifestPath: String
    public var previousAnchorRootDigest: String
    public var previousAppIdentity: AppBundleIdentity?
    public var installDir: String
    public var profiles: [UpdateHandoffProfileRecord]
    public var stopIntent: Bool
    public var phase: String
    /// Non-nil while waiting for the newly launched matching GUI to confirm startup and finalize post-swap settlement (`S3.38`/`S3.49`).
    public var pendingRelaunchSettlement: String?
    /// Explicit discriminator for pre-swap partial-prepared aborts (`S3.56`): distinguishes an abort BEFORE bundle swap
    /// (where siblings cancelled via `cancelDraining` remain healthy `"restored_active"` old Daemons) from post-swap unknown writers!
    public var preSwapPartialPreparedAbort: Bool?
    public var startedAt: Double
    public var updatedAt: Double
    public var error: String?

    public init(
        version: Int = 1,
        kind: String? = nil,
        handoffId: String = UUID().uuidString.lowercased(),
        coordinatorPid: Int? = nil,
        coordinatorCreateTime: String? = nil,
        targetVersion: String,
        authorizedCandidatePath: String,
        candidateManifestPath: String,
        candidateAnchorRootDigest: String,
        candidateAppIdentity: AppBundleIdentity? = nil,
        previousVersionPath: String,
        previousManifestPath: String,
        previousAnchorRootDigest: String,
        previousAppIdentity: AppBundleIdentity? = nil,
        installDir: String,
        profiles: [UpdateHandoffProfileRecord] = [],
        stopIntent: Bool = false,
        phase: String = "inspecting",
        pendingRelaunchSettlement: String? = nil,
        preSwapPartialPreparedAbort: Bool? = nil,
        startedAt: Double = Date().timeIntervalSince1970 * 1000,
        updatedAt: Double = Date().timeIntervalSince1970 * 1000,
        error: String? = nil
    ) {
        self.version = version
        self.kind = kind
        self.handoffId = handoffId
        self.coordinatorPid = coordinatorPid
        self.coordinatorCreateTime = coordinatorCreateTime
        self.targetVersion = targetVersion
        self.authorizedCandidatePath = authorizedCandidatePath
        self.candidateManifestPath = candidateManifestPath
        self.candidateAnchorRootDigest = candidateAnchorRootDigest
        self.candidateAppIdentity = candidateAppIdentity
        self.previousVersionPath = previousVersionPath
        self.previousManifestPath = previousManifestPath
        self.previousAnchorRootDigest = previousAnchorRootDigest
        self.previousAppIdentity = previousAppIdentity
        self.installDir = installDir
        self.profiles = profiles
        self.stopIntent = stopIntent
        self.phase = phase
        self.pendingRelaunchSettlement = pendingRelaunchSettlement
        self.preSwapPartialPreparedAbort = preSwapPartialPreparedAbort
        self.startedAt = startedAt
        self.updatedAt = updatedAt
        self.error = error
    }

    private static func isHexDigest64(_ value: String) -> Bool {
        guard value.count == 64 else { return false }
        // S3.137: Strictly enforce canonical lowercase 64-hex `[0-9a-f]` across all anchor & executable digests.
        return value.unicodeScalars.allSatisfy { s in
            (s.value >= 0x30 && s.value <= 0x39)
                || (s.value >= 0x61 && s.value <= 0x66)
        }
    }

    private static func strictJSONInt(_ raw: Any?) -> Int? {
        guard let num = raw as? NSNumber else { return nil }
        #if canImport(CoreFoundation)
        if CFGetTypeID(num) == CFBooleanGetTypeID() { return nil }
        #else
        if type(of: num) == type(of: NSNumber(value: true)) { return nil }
        #endif
        let objCType = String(cString: num.objCType)
        switch objCType {
        case "f", "d":
            return nil
        case "Q":
            return Int(exactly: num.uint64Value)
        default:
            return Int(exactly: num.int64Value)
        }
    }

    private static func strictJSONBool(_ raw: Any?) -> Bool? {
        guard let num = raw as? NSNumber else { return nil }
        #if canImport(CoreFoundation)
        guard CFGetTypeID(num) == CFBooleanGetTypeID() else { return nil }
        #else
        guard type(of: num) == type(of: NSNumber(value: true)) else { return nil }
        #endif
        return num.boolValue
    }

    private static func strictJSONFiniteNonNegativeDouble(_ raw: Any?) -> Double? {
        guard let num = raw as? NSNumber else { return nil }
        #if canImport(CoreFoundation)
        if CFGetTypeID(num) == CFBooleanGetTypeID() { return nil }
        #else
        if type(of: num) == type(of: NSNumber(value: true)) { return nil }
        #endif
        let value = num.doubleValue
        guard value.isFinite && value >= 0 else { return nil }
        return value
    }

    /// Raw JSON type pre-guard (`S3.110` / `S3.138`) executed BEFORE `JSONDecoder` to reject booleans,
    /// floating-point/scientific integer representations (`96001.0`, `9.6001e4`), and malformed profile arrays!
    private static func validateRawJSONStructure(data: Data) throws {
        guard let obj = try JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            throw CoreError(kind: .decoding, message: "更新交接日志根结构不是 JSON 对象")
        }
        guard strictJSONInt(obj["version"]) == 1 else {
            throw CoreError(kind: .unsupported, message: "不支持的更新交接日志版本或版本字段不是严格整数")
        }
        guard strictJSONBool(obj["stopIntent"]) != nil else {
            throw CoreError(kind: .decoding, message: "更新交接日志 stopIntent 必须为布尔值")
        }
        guard strictJSONFiniteNonNegativeDouble(obj["startedAt"]) != nil,
              strictJSONFiniteNonNegativeDouble(obj["updatedAt"]) != nil
        else {
            throw CoreError(kind: .unsupported, message: "更新交接日志时间戳无效或类型错误")
        }
        if let rawCoordPid = obj["coordinatorPid"], !(rawCoordPid is NSNull) {
            guard let cp = strictJSONInt(rawCoordPid), Self.isValidProcessID(cp) else {
                throw CoreError(kind: .unsupported, message: "更新交接日志协调者进程号不是严格有效整数")
            }
        }
        if let rawPreSwap = obj["preSwapPartialPreparedAbort"], !(rawPreSwap is NSNull) {
            guard strictJSONBool(rawPreSwap) != nil else {
                throw CoreError(kind: .decoding, message: "更新交接日志 preSwapPartialPreparedAbort 必须为布尔值")
            }
        }
        guard let rawProfiles = obj["profiles"] as? [Any] else {
            throw CoreError(kind: .decoding, message: "更新交接日志缺少有效的 profiles 数组")
        }
        for elem in rawProfiles {
            guard let pDict = elem as? [String: Any] else {
                throw CoreError(kind: .decoding, message: "更新交接日志 profiles 数组包含非对象元素")
            }
            guard strictJSONBool(pDict["wasActiveBeforeHandoff"]) != nil,
                  strictJSONBool(pDict["endpointsVerified"]) != nil,
                  let seq = strictJSONInt(pDict["initialCommandSeq"]), seq >= 0
            else {
                throw CoreError(kind: .decoding, message: "更新交接日志配置条目必填字段类型无效")
            }
            for pidKey in ["previousDaemonPid", "candidateDaemonPid", "cleanupDaemonPid"] {
                if let rawPid = pDict[pidKey], !(rawPid is NSNull) {
                    guard let pidVal = strictJSONInt(rawPid), Self.isValidProcessID(pidVal) else {
                        throw CoreError(kind: .unsupported, message: "更新交接日志配置字段 \(pidKey) 不是严格有效整数进程号")
                    }
                }
            }
            for boolKey in [
                "previousDaemonLaunchPending", "candidateDaemonLaunchPending",
                "drainingRequestSent", "prepareRequestSent", "spawnAttempted",
                "cleanupDaemonLaunchPending", "unverifiedMissingPreviousIdentity",
            ] {
                if let rawBool = pDict[boolKey], !(rawBool is NSNull) {
                    guard strictJSONBool(rawBool) != nil else {
                        throw CoreError(kind: .decoding, message: "更新交接日志配置字段 \(boolKey) 必须为布尔值")
                    }
                }
            }
        }
    }

    public func validate() throws {
        guard version == 1 else {
            throw CoreError(kind: .unsupported, message: "不支持的更新交接日志版本")
        }
        if let kind, !Self.validKinds.contains(kind) {
            throw CoreError(kind: .unsupported, message: "更新交接日志类型无效")
        }
        if let coordinatorPid, !Self.isValidProcessID(coordinatorPid) {
            throw CoreError(kind: .unsupported, message: "更新交接日志协调者进程号无效")
        }
        if let pendingRelaunchSettlement, !Self.validPendingRelaunchSettlements.contains(pendingRelaunchSettlement) {
            throw CoreError(kind: .unsupported, message: "更新交接日志待重开结算标记无效")
        }
        if let candidateAppIdentity, !candidateAppIdentity.isValid {
            throw CoreError(kind: .unsupported, message: "更新交接日志候选主应用身份无效")
        }
        if let previousAppIdentity, !previousAppIdentity.isValid {
            throw CoreError(kind: .unsupported, message: "更新交接日志旧版主应用身份无效")
        }
        guard !handoffId.isEmpty,
              !targetVersion.isEmpty,
              !authorizedCandidatePath.isEmpty,
              !candidateManifestPath.isEmpty,
              Self.isHexDigest64(candidateAnchorRootDigest),
              !previousVersionPath.isEmpty,
              !previousManifestPath.isEmpty,
              Self.isHexDigest64(previousAnchorRootDigest),
              !installDir.isEmpty
        else {
            throw CoreError(kind: .unsupported, message: "更新交接日志缺少必要字段或摘要无效")
        }
        guard Self.validOverallPhases.contains(phase) else {
            throw CoreError(kind: .unsupported, message: "更新交接日志阶段无效")
        }
        guard startedAt.isFinite && startedAt >= 0 && updatedAt.isFinite && updatedAt >= 0 else {
            throw CoreError(kind: .unsupported, message: "更新交接日志时间戳无效")
        }
        for profile in profiles {
            guard !profile.profileDir.isEmpty,
                  Self.validProfilePhases.contains(profile.phase),
                  profile.initialCommandSeq >= 0
            else {
                throw CoreError(kind: .unsupported, message: "更新交接日志配置条目无效")
            }
            if let prevPid = profile.previousDaemonPid, !Self.isValidProcessID(prevPid) {
                throw CoreError(kind: .unsupported, message: "更新交接日志旧后台进程号无效")
            }
            if let candPid = profile.candidateDaemonPid, !Self.isValidProcessID(candPid) {
                throw CoreError(kind: .unsupported, message: "更新交接日志候选进程号无效")
            }
            if let cleanupPid = profile.cleanupDaemonPid, !Self.isValidProcessID(cleanupPid) {
                throw CoreError(kind: .unsupported, message: "更新交接日志仅清场进程号无效")
            }
        }
    }

    public static func decodeStrict(from data: Data) throws -> UpdateHandoffJournal {
        try validateRawJSONStructure(data: data)
        let decoded = try JSONDecoder().decode(UpdateHandoffJournal.self, from: data)
        try decoded.validate()
        return decoded
    }

    #if canImport(Darwin)
    private static let systemSymlinkRoots: Set<String> = [
        "/", "/var", "/tmp", "/etc", "/private", "/Users", "/Applications", "/Library",
    ]

    /// Fail-closed symlink, file-type, and base-directory containment check for `handoff-journal.json` (S3.02).
    private static func assertSafeJournalPath(_ url: URL, allowedBaseDir: URL? = nil, afterDirCreate: Bool = false) throws {
        let rawPath = url.path
        guard !rawPath.isEmpty, !rawPath.contains("\0") else {
            throw CoreError(kind: .unsupported, message: "更新交接日志路径无效")
        }
        let parent = url.deletingLastPathComponent()

        if let allowedBaseDir {
            let basePath = allowedBaseDir.standardizedFileURL.path
            var baseStat = stat()
            if lstat(basePath, &baseStat) == 0 {
                if (baseStat.st_mode & S_IFMT) == S_IFLNK {
                    throw CoreError(kind: .unsupported, message: "拒绝通过符号链接基准目录访问更新交接日志")
                }
                if (baseStat.st_mode & S_IFMT) != S_IFDIR {
                    throw CoreError(kind: .unsupported, message: "更新交接日志基准路径不是目录")
                }
            } else if errno != ENOENT {
                throw CoreError(kind: .unsupported, message: "无法检查更新交接日志基准目录 (\(errno))")
            }

            // Walk every path segment strictly under `allowedBaseDir` down to `parent` and reject any symlink.
            let stdBase = allowedBaseDir.standardizedFileURL
            let stdParent = parent.standardizedFileURL
            let baseComponents = stdBase.pathComponents
            let parentComponents = stdParent.pathComponents
            guard parentComponents.count >= baseComponents.count,
                  Array(parentComponents.prefix(baseComponents.count)) == baseComponents
            else {
                throw CoreError(kind: .unsupported, message: "更新交接日志路径超出允许目录范围")
            }
            var cur = stdBase
            for segment in parentComponents.dropFirst(baseComponents.count) {
                cur = cur.appendingPathComponent(segment, isDirectory: true)
                var segStat = stat()
                if lstat(cur.path, &segStat) == 0 {
                    if (segStat.st_mode & S_IFMT) == S_IFLNK {
                        throw CoreError(kind: .unsupported, message: "拒绝通过符号链接父目录访问更新交接日志")
                    }
                    if (segStat.st_mode & S_IFMT) != S_IFDIR {
                        throw CoreError(kind: .unsupported, message: "更新交接日志父路径不是目录")
                    }
                } else if errno != ENOENT {
                    throw CoreError(kind: .unsupported, message: "无法检查更新交接日志父目录 (\(errno))")
                }
            }
            if afterDirCreate {
                let realBase = stdBase.resolvingSymlinksInPath().standardizedFileURL.path
                let realParent = stdParent.resolvingSymlinksInPath().standardizedFileURL.path
                guard realParent == realBase || realParent.hasPrefix(realBase + "/") else {
                    throw CoreError(kind: .unsupported, message: "更新交接日志真实路径越界")
                }
            }
        } else {
            // Check immediate parent directory and nearest existing non-system ancestor for symlinks.
            var parentStat = stat()
            if lstat(parent.path, &parentStat) == 0 {
                if (parentStat.st_mode & S_IFMT) == S_IFLNK {
                    throw CoreError(kind: .unsupported, message: "拒绝通过符号链接父目录访问更新交接日志")
                }
                if (parentStat.st_mode & S_IFMT) != S_IFDIR {
                    throw CoreError(kind: .unsupported, message: "更新交接日志父路径不是目录")
                }
            } else if errno == ENOENT {
                var ancestor = parent.deletingLastPathComponent()
                for _ in 0..<8 {
                    let ancPath = ancestor.path
                    if Self.systemSymlinkRoots.contains(ancPath) || ancPath.isEmpty { break }
                    var ancStat = stat()
                    if lstat(ancPath, &ancStat) == 0 {
                        if (ancStat.st_mode & S_IFMT) == S_IFLNK {
                            throw CoreError(kind: .unsupported, message: "拒绝通过符号链接父目录访问更新交接日志")
                        }
                        if (ancStat.st_mode & S_IFMT) != S_IFDIR {
                            throw CoreError(kind: .unsupported, message: "更新交接日志父路径不是目录")
                        }
                        break
                    } else if errno != ENOENT {
                        throw CoreError(kind: .unsupported, message: "无法检查更新交接日志父目录 (\(errno))")
                    }
                    let next = ancestor.deletingLastPathComponent()
                    if next.path == ancPath { break }
                    ancestor = next
                }
            } else {
                throw CoreError(kind: .unsupported, message: "无法检查更新交接日志父目录 (\(errno))")
            }
        }

        // Check target file itself: reject symlinks and non-regular files (directories, FIFOs, etc.).
        var fileStat = stat()
        if lstat(rawPath, &fileStat) == 0 {
            let kind = fileStat.st_mode & S_IFMT
            if kind == S_IFLNK {
                throw CoreError(kind: .unsupported, message: "拒绝读写符号链接更新交接日志")
            }
            if kind != S_IFREG {
                throw CoreError(kind: .unsupported, message: "更新交接日志目标不是普通文件")
            }
        } else if errno != ENOENT {
            throw CoreError(kind: .unsupported, message: "无法检查更新交接日志目标 (\(errno))")
        }
    }
    #endif

    /// Strictly verifies that `baseDir` exists and is a real directory (not a symlink or non-directory,
    /// and its immediate parent is not an untrusted symlink). Used by headless boot fail-closed gate (`S3.09`).
    public static func verifyTrustedBaseDirectory(_ baseDir: URL) throws {
        let stdBase = baseDir.standardizedFileURL
        let rawPath = stdBase.path
        guard !rawPath.isEmpty, !rawPath.contains("\0") else {
            throw CoreError(kind: .unsupported, message: "更新交接基准目录路径无效")
        }
        #if canImport(Darwin)
        let parent = stdBase.deletingLastPathComponent()
        let parentPath = parent.path
        if !parentPath.isEmpty && !Self.systemSymlinkRoots.contains(parentPath) {
            var pStat = stat()
            if lstat(parentPath, &pStat) == 0 {
                let pKind = pStat.st_mode & S_IFMT
                if pKind == S_IFLNK {
                    throw CoreError(kind: .unsupported, message: "拒绝通过符号链接父目录核验更新交接基准目录")
                }
                if pKind != S_IFDIR {
                    throw CoreError(kind: .unsupported, message: "更新交接基准目录父路径不是目录")
                }
            } else {
                throw CoreError(kind: .unsupported, message: "无法核验更新交接基准目录父路径 (\(errno))")
            }
        }
        var st = stat()
        guard lstat(rawPath, &st) == 0 else {
            throw CoreError(kind: .unsupported, message: "更新交接基准目录不存在或无法访问 (\(errno))")
        }
        let kind = st.st_mode & S_IFMT
        if kind == S_IFLNK {
            throw CoreError(kind: .unsupported, message: "拒绝使用符号链接作为更新交接基准目录")
        }
        if kind != S_IFDIR {
            throw CoreError(kind: .unsupported, message: "更新交接基准路径不是目录")
        }
        #else
        var isDir: ObjCBool = false
        guard FileManager.default.fileExists(atPath: rawPath, isDirectory: &isDir), isDir.boolValue else {
            throw CoreError(kind: .unsupported, message: "更新交接基准目录不存在或不是目录")
        }
        #endif
    }

    /// Symlink-rejecting strict reader: returns `nil` ONLY on `ENOENT`; throws on target/parent symlinks or corrupt JSON.
    public static func readStrict(from url: URL, allowedBaseDir: URL? = nil) throws -> UpdateHandoffJournal? {
        #if canImport(Darwin)
        try assertSafeJournalPath(url, allowedBaseDir: allowedBaseDir, afterDirCreate: false)
        var st = stat()
        if lstat(url.path, &st) != 0 {
            if errno == ENOENT { return nil }
            throw CoreError(kind: .unsupported, message: "无法检查更新交接日志 (\(errno))")
        }
        guard (st.st_mode & S_IFMT) == S_IFREG else {
            throw CoreError(kind: .unsupported, message: "拒绝读取符号链接或非普通文件更新交接日志")
        }
        #endif
        let data = try Data(contentsOf: url)
        return try decodeStrict(from: data)
    }

    /// Fail-closed pre-flight guard for any second update coordinator (`S3.15`): throws if an existing
    /// `handoff-journal.json` is unreadable/corrupt/symlink OR currently in a non-terminal phase (including `blocked_unverified`).
    public static func assertNoPendingHandoff(at url: URL, allowedBaseDir: URL? = nil) throws {
        if let existing = try readStrict(from: url, allowedBaseDir: allowedBaseDir), !existing.isTerminal {
            throw CoreError(
                kind: .unsupported,
                message: "存在未核实或进行中的更新交接（\(existing.phase)），已阻断本次操作以防止双写"
            )
        }
    }

    /// Symlink-rejecting atomic writer (`0o600` temp file + `fsync` + atomic `rename`).
    /// Rejects target symlinks, parent directory symlinks, base-dir escape, and permission/disk failures (S3.02).
    public func writeAtomic(to url: URL, allowedBaseDir: URL? = nil) throws {
        try validate()
        let dir = url.deletingLastPathComponent()
        #if canImport(Darwin)
        try Self.assertSafeJournalPath(url, allowedBaseDir: allowedBaseDir, afterDirCreate: false)
        var dirStat = stat()
        if lstat(dir.path, &dirStat) != 0 {
            if errno == ENOENT {
                try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            } else {
                throw CoreError(kind: .unsupported, message: "无法检查更新交接日志父目录 (\(errno))")
            }
        }
        try Self.assertSafeJournalPath(url, allowedBaseDir: allowedBaseDir, afterDirCreate: true)
        #else
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        #endif
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        var data = try encoder.encode(self)
        data.append(0x0A)
        #if canImport(Darwin)
        let tmp = dir.appendingPathComponent("\(url.lastPathComponent).tmp-\(ProcessInfo.processInfo.processIdentifier)-\(UUID().uuidString.prefix(8))")
        let fd = open(tmp.path, O_CREAT | O_EXCL | O_WRONLY | O_NOFOLLOW, 0o600)
        guard fd >= 0 else {
            throw CoreError(kind: .unsupported, message: "无法创建临时更新交接日志 (\(errno))")
        }
        defer { Darwin.close(fd) }
        let wroteAll = data.withUnsafeBytes { raw -> Bool in
            guard let base = raw.baseAddress else { return true }
            var offset = 0
            while offset < data.count {
                let n = Darwin.write(fd, base.advanced(by: offset), data.count - offset)
                if n <= 0 { return false }
                offset += n
            }
            return fsync(fd) == 0
        }
        guard wroteAll else {
            unlink(tmp.path)
            throw CoreError(kind: .unsupported, message: "写入更新交接日志失败")
        }
        // Re-verify target is not a symlink immediately before atomic rename.
        try Self.assertSafeJournalPath(url, allowedBaseDir: allowedBaseDir, afterDirCreate: true)
        if rename(tmp.path, url.path) != 0 {
            let err = errno
            unlink(tmp.path)
            throw CoreError(kind: .unsupported, message: "原子提交更新交接日志失败 (\(err))")
        }
        #else
        try data.write(to: url, options: .atomic)
        #endif
    }
}

/// Strict fail-closed persistence driver shared by `AppUpdater` and `NexClientKitTests` (`S3.02` / `S3.21`).
/// Every forward phase transition MUST persist atomically to disk before any destructive action proceeds,
/// AND enforces `handoffId` compare-and-swap (CAS) ownership so no process can clobber another coordinator's journal!
public final class UpdateHandoffJournalStore {
    public let url: URL
    public let allowedBaseDir: URL?
    public var journal: UpdateHandoffJournal
    public private(set) var hasClaimedDiskOwnership: Bool
    public private(set) var lastPersistError: String?
    private let onPersistFailure: ((String) -> Void)?

    public init(
        url: URL,
        allowedBaseDir: URL? = nil,
        journal: UpdateHandoffJournal,
        alreadyOwnsDiskJournal: Bool = false,
        onPersistFailure: ((String) -> Void)? = nil
    ) {
        self.url = url
        self.allowedBaseDir = allowedBaseDir
        self.journal = journal
        self.hasClaimedDiskOwnership = alreadyOwnsDiskJournal
        self.onPersistFailure = onPersistFailure
    }

    /// Strict CAS ownership verification before every write (`S3.21`):
    /// - If this store already owns the disk journal: any existing disk journal MUST have the EXACT same `handoffId`.
    /// - If this store has NOT yet claimed disk ownership: refuses to overwrite ANY existing non-terminal journal
    ///   belonging to a different `handoffId` (corrupt/symlink journals also fail closed via `readStrict`).
    private func verifyDiskOwnershipBeforeWrite() throws {
        if let existing = try UpdateHandoffJournal.readStrict(from: url, allowedBaseDir: allowedBaseDir) {
            if hasClaimedDiskOwnership {
                guard existing.handoffId == journal.handoffId else {
                    throw CoreError(
                        kind: .unsupported,
                        message: "更新交接日志所有权已被其他交接（\(existing.handoffId)）持有，拒绝覆盖"
                    )
                }
            } else if !existing.isTerminal && existing.handoffId != journal.handoffId {
                throw CoreError(
                    kind: .unsupported,
                    message: "存在未核实或进行中的更新交接（\(existing.handoffId) / \(existing.phase)），拒绝覆盖"
                )
            }
        }
    }

    /// Atomically persists the current journal with strict CAS check; records error and RETHROWS on ANY failure.
    public func persist(nowMs: Double = Date().timeIntervalSince1970 * 1000) throws {
        journal.updatedAt = nowMs
        do {
            try verifyDiskOwnershipBeforeWrite()
            try journal.writeAtomic(to: url, allowedBaseDir: allowedBaseDir)
            hasClaimedDiskOwnership = true
        } catch {
            let msg = CoreError.wrap(error).message
            lastPersistError = msg
            onPersistFailure?(msg)
            throw CoreError(kind: .unsupported, message: "更新交接日志持久化失败，已延后更新：\(msg)")
        }
    }

    /// Mutates journal phase/error/fields and persists strictly; throws on any write or ownership failure.
    public func transition(
        phase: String? = nil,
        error: String? = nil,
        clearError: Bool = false,
        mutate: ((inout UpdateHandoffJournal) -> Void)? = nil
    ) throws {
        if let phase { journal.phase = phase }
        if clearError { journal.error = nil }
        else if let error { journal.error = error }
        mutate?(&journal)
        try persist()
    }

    /// Attempts to persist state without masking the triggering error, STILL enforcing strict `handoffId` CAS ownership
    /// (`S3.21`) so it NEVER overwrites another coordinator's non-terminal or `blocked_unverified` journal!
    public func persistTerminalBestEffort(phase: String, error: String?) {
        journal.phase = phase
        journal.error = error
        journal.updatedAt = Date().timeIntervalSince1970 * 1000
        do {
            try verifyDiskOwnershipBeforeWrite()
            try journal.writeAtomic(to: url, allowedBaseDir: allowedBaseDir)
            hasClaimedDiskOwnership = true
        } catch {
            let msg = CoreError.wrap(error).message
            lastPersistError = msg
            onPersistFailure?(msg)
        }
    }

    /// Persists only if this store has ALREADY claimed disk ownership (`hasClaimedDiskOwnership == true`, `S3.21`).
    /// Unowned preflight failures NEVER touch the shared `handoff-journal.json`!
    public func persistIfOwned(phase: String, error: String?) {
        guard hasClaimedDiskOwnership else {
            if let error { onPersistFailure?(error) }
            return
        }
        persistTerminalBestEffort(phase: phase, error: error)
    }
}

/// Cross-process exclusive coordination lock (`<baseDir>/handoff/handoff.lock`) shared by `AppUpdater`
/// and headless `SMAppService.agent` boot to eliminate update-vs-headless TOCTOU races (`S3.13`).
/// Enforces base-directory verification, symlink rejection (`O_NOFOLLOW`), non-blocking `flock(LOCK_EX | LOCK_NB)`,
/// and post-lock inode verification; fails closed on any path, permission, or timeout error.
public final class UpdateHandoffLockHandle: @unchecked Sendable {
    public static let relativePath = "handoff/handoff.lock"

    private let stateLock = NSLock()
    private var fd: Int32

    private init(fd: Int32) {
        self.fd = fd
    }

    deinit {
        release()
    }

    public func release() {
        let fdToClose: Int32 = stateLock.withLock {
            let current = fd
            fd = -1
            return current
        }
        guard fdToClose >= 0 else { return }
        #if canImport(Darwin)
        _ = flock(fdToClose, LOCK_UN)
        Darwin.close(fdToClose)
        #endif
    }

    public static func acquire(
        baseDir: URL,
        lockRelativePath: String = UpdateHandoffLockHandle.relativePath,
        timeoutSeconds: TimeInterval = 15,
        pollIntervalNanoseconds: UInt64 = 25_000_000
    ) async throws -> UpdateHandoffLockHandle {
        try UpdateHandoffJournal.verifyTrustedBaseDirectory(baseDir)
        let stdBase = baseDir.standardizedFileURL
        let lockURL = stdBase.appendingPathComponent(lockRelativePath).standardizedFileURL
        let lockDir = lockURL.deletingLastPathComponent()

        let baseComps = stdBase.pathComponents
        let dirComps = lockDir.pathComponents
        guard dirComps.count >= baseComps.count,
              Array(dirComps.prefix(baseComps.count)) == baseComps
        else {
            throw CoreError(kind: .unsupported, message: "更新交接协调锁路径超出基准目录范围")
        }

        #if canImport(Darwin)
        var cur = stdBase
        for seg in dirComps.dropFirst(baseComps.count) {
            cur = cur.appendingPathComponent(seg, isDirectory: true)
            var segStat = stat()
            if lstat(cur.path, &segStat) == 0 {
                let kind = segStat.st_mode & S_IFMT
                if kind == S_IFLNK {
                    throw CoreError(kind: .unsupported, message: "拒绝通过符号链接目录打开更新交接协调锁")
                }
                if kind != S_IFDIR {
                    throw CoreError(kind: .unsupported, message: "更新交接协调锁父路径不是目录")
                }
            } else if errno == ENOENT {
                try FileManager.default.createDirectory(at: cur, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
                var afterStat = stat()
                guard lstat(cur.path, &afterStat) == 0, (afterStat.st_mode & S_IFMT) == S_IFDIR else {
                    throw CoreError(kind: .unsupported, message: "创建更新交接协调锁目录后校验失败")
                }
            } else {
                throw CoreError(kind: .unsupported, message: "无法检查更新交接协调锁目录 (\(errno))")
            }
        }

        let realBase = stdBase.resolvingSymlinksInPath().standardizedFileURL.path
        let realDir = lockDir.resolvingSymlinksInPath().standardizedFileURL.path
        guard realDir == realBase || realDir.hasPrefix(realBase + "/") else {
            throw CoreError(kind: .unsupported, message: "更新交接协调锁真实路径越界")
        }

        var preStat = stat()
        if lstat(lockURL.path, &preStat) == 0 {
            let kind = preStat.st_mode & S_IFMT
            if kind == S_IFLNK {
                throw CoreError(kind: .unsupported, message: "拒绝打开符号链接更新交接协调锁")
            }
            if kind != S_IFREG {
                throw CoreError(kind: .unsupported, message: "更新交接协调锁目标不是普通文件")
            }
        } else if errno != ENOENT {
            throw CoreError(kind: .unsupported, message: "无法检查更新交接协调锁文件 (\(errno))")
        }

        let fd = open(lockURL.path, O_CREAT | O_RDWR | O_NOFOLLOW, 0o600)
        guard fd >= 0 else {
            throw CoreError(kind: .unsupported, message: "无法打开更新交接协调锁 (\(errno))")
        }

        let deadline = Date().addingTimeInterval(max(0.01, timeoutSeconds))
        while true {
            if flock(fd, LOCK_EX | LOCK_NB) == 0 {
                var fdStat = stat()
                var pathStat = stat()
                guard fstat(fd, &fdStat) == 0,
                      lstat(lockURL.path, &pathStat) == 0,
                      (pathStat.st_mode & S_IFMT) == S_IFREG,
                      fdStat.st_ino == pathStat.st_ino,
                      fdStat.st_dev == pathStat.st_dev
                else {
                    _ = flock(fd, LOCK_UN)
                    Darwin.close(fd)
                    throw CoreError(kind: .unsupported, message: "更新交接协调锁节点校验失败")
                }
                return UpdateHandoffLockHandle(fd: fd)
            }
            let err = errno
            if err != EWOULDBLOCK && err != EAGAIN && err != EINTR {
                Darwin.close(fd)
                throw CoreError(kind: .unsupported, message: "获取更新交接协调锁失败 (\(err))")
            }
            if Date() >= deadline {
                Darwin.close(fd)
                throw CoreError(kind: .unsupported, message: "获取更新交接协调锁超时")
            }
            try? await Task.sleep(nanoseconds: pollIntervalNanoseconds)
        }
        #else
        return UpdateHandoffLockHandle(fd: -1)
        #endif
    }
}

/// Shared production persistence-before-action stage gate used by `AppUpdater` and verified by `NexClientKitTests` (S3.02):
/// - Initial journal persistence MUST succeed before backups, draining, swapping, or candidate launch.
/// - `"draining"` persistence MUST succeed before entering drain.
/// - `"swapping"` checkpoint persistence MUST succeed BEFORE releasing locks or swapping `.app`; if writing `"swapping"`
///   fails after draining has begun, `cancelDraining()` is invoked to restore old Daemons to `"active"` and the update aborts!
public enum UpdateHandoffStageGate {
    @MainActor
    public static func runActiveHandoff<Result>(
        store: UpdateHandoffJournalStore,
        withInitialPersistLock: (@MainActor (@MainActor () throws -> Void) async throws -> Void)? = nil,
        prepareBackups: @MainActor () async throws -> Void,
        cleanupOnDrainPersistFailure: (@MainActor () -> Void)? = nil,
        drainActiveProfiles: @MainActor () async throws -> Void,
        cancelDraining: @MainActor () async -> Void,
        releaseLocksAndSwap: @MainActor () async throws -> Void,
        onPostSwapPersistFailure: (@MainActor (Error) async throws -> Never)? = nil,
        launchAndVerifyCandidates: @MainActor () async throws -> Result
    ) async throws -> Result {
        // Barrier 1: initial inspecting journal MUST persist (under cross-process `handoff.lock` when provided, S3.13)
        // before touching backups, Daemons, or `.app`.
        if let withInitialPersistLock {
            try await withInitialPersistLock {
                try store.persist()
            }
        } else {
            try store.persist()
        }
        try await prepareBackups()
        // Barrier 2: `"draining"` phase MUST persist before entering drain.
        do {
            try store.transition(phase: "draining")
        } catch {
            cleanupOnDrainPersistFailure?()
            throw error
        }
        try await drainActiveProfiles()
        // Barrier 3: `"swapping"` checkpoint MUST persist BEFORE releasing any runtime.lock or touching `.app`!
        do {
            try store.transition(phase: "swapping")
        } catch {
            await cancelDraining()
            throw error
        }
        try await releaseLocksAndSwap()
        do {
            try store.transition(phase: "verifying_candidates")
        } catch {
            if let onPostSwapPersistFailure {
                try await onPostSwapPersistFailure(error)
            }
            throw error
        }
        return try await launchAndVerifyCandidates()
    }
}

/// Single-kernel-syscall atomic bundle swapper using `Darwin.renamex_np(..., RENAME_SWAP)` (`S3.28`).
/// Because `RENAME_SWAP` exchanges two directory entries in ONE atomic VFS operation, `target` NEVER disappears
/// between two `mv` steps — eliminating the power-loss / crash window where `/Applications/NexBot.app` vanishes!
public enum AtomicBundleSwapper {
    public static func swapBundles(partner: URL, target: URL) throws {
        let partnerPath = partner.standardizedFileURL.path
        let targetPath = target.standardizedFileURL.path
        guard !partnerPath.isEmpty, !partnerPath.contains("\0"),
              !targetPath.isEmpty, !targetPath.contains("\0"),
              partnerPath != targetPath
        else {
            throw CoreError(kind: .unsupported, message: "原子交换应用目录路径无效")
        }
        #if canImport(Darwin)
        var pStat = stat()
        guard lstat(partnerPath, &pStat) == 0 else {
            throw CoreError(kind: .unsupported, message: "待交换应用目录不存在或无法访问 (\(errno))")
        }
        let pKind = pStat.st_mode & S_IFMT
        guard pKind != S_IFLNK, pKind == S_IFDIR else {
            throw CoreError(kind: .unsupported, message: "拒绝交换符号链接或非目录应用包（源）")
        }

        var tStat = stat()
        guard lstat(targetPath, &tStat) == 0 else {
            throw CoreError(kind: .unsupported, message: "目标应用目录不存在或无法访问 (\(errno))")
        }
        let tKind = tStat.st_mode & S_IFMT
        guard tKind != S_IFLNK, tKind == S_IFDIR else {
            throw CoreError(kind: .unsupported, message: "拒绝交换符号链接或非目录应用包（目标）")
        }

        guard pStat.st_dev == tStat.st_dev else {
            throw CoreError(kind: .unsupported, message: "待交换应用包不在同一卷，无法执行单系统调用原子交换")
        }

        let rc = partnerPath.withCString { pPtr in
            targetPath.withCString { tPtr in
                Darwin.renamex_np(pPtr, tPtr, UInt32(RENAME_SWAP))
            }
        }
        if rc != 0 {
            let err = errno
            throw CoreError(kind: .unsupported, message: "原子交换应用目录失败 (\(err))")
        }
        #else
        throw CoreError(kind: .unsupported, message: "当前平台不支持单系统调用原子目录交换")
        #endif
    }
}

/// Archived verified-exited cleanup identity preserved in `<profileDir>/cleanup-spawn.json` (`S3.79`)
/// so a subsequent GUI/offline cleanup pass B NEVER destroys the sole `(reservationId, pid, processCreateTime)`
/// evidence needed by cold-start recovery to reconcile a mirrored `handoff-journal.json` whose PID write failed!
public struct ArchivedVerifiedCleanupExit: Codable, Sendable, Equatable {
    public var reservationId: String
    public var pid: Int
    public var processCreateTime: String?
    public var verifiedExitedAtMs: Double

    public init(
        reservationId: String,
        pid: Int,
        processCreateTime: String? = nil,
        verifiedExitedAtMs: Double = Date().timeIntervalSince1970 * 1000
    ) {
        self.reservationId = reservationId
        self.pid = pid
        self.processCreateTime = processCreateTime
        self.verifiedExitedAtMs = verifiedExitedAtMs
    }

    public func validate() throws {
        guard !reservationId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw CoreError(kind: .unsupported, message: "归档清场退出记录缺少预约代次标识")
        }
        guard UpdateHandoffJournal.isValidProcessID(pid) else {
            throw CoreError(kind: .unsupported, message: "归档清场退出记录进程号无效")
        }
        guard verifiedExitedAtMs.isFinite && verifiedExitedAtMs >= 0 else {
            throw CoreError(kind: .unsupported, message: "归档清场退出记录时间戳无效")
        }
    }
}

/// Per-profile persisted restricted `--cleanup-only` spawn record (`<profileDir>/cleanup-spawn.json`, `S3.61` / `S3.62` / `S3.69` / `S3.70` / `S3.79`).
/// Serialized by `<profileDir>/cleanup-spawn.lock` and tagged with a unique `reservationId` generation token
/// so a waiter from an earlier cleanup pass A can NEVER delete a newer cleanup pass B's record, while
/// `archivedVerifiedExits` preserves bounded verified-exit evidence for journal reconciliation!
public struct ScopedCleanupRecord: Codable, Sendable, Equatable {
    public static let filename = "cleanup-spawn.json"
    public static let lockFilename = "cleanup-spawn.lock"
    public static let maxArchivedExits = 16

    public var version: Int
    public var reservationId: String
    public var pending: Bool
    public var pid: Int?
    public var processCreateTime: String?
    public var updatedAt: Double
    public var error: String?
    /// Separates active cleanup reservation (`nil` / `true`) from archive-only records (`false`, `S3.79`).
    public var activeReservation: Bool?
    /// Bounded archive of verified-exited cleanup generations still needed for journal reconciliation (`S3.79`).
    public var archivedVerifiedExits: [ArchivedVerifiedCleanupExit]?

    public var hasActiveReservation: Bool {
        activeReservation ?? true
    }

    public init(
        version: Int = 1,
        reservationId: String = UUID().uuidString.lowercased(),
        pending: Bool,
        pid: Int? = nil,
        processCreateTime: String? = nil,
        updatedAt: Double = Date().timeIntervalSince1970 * 1000,
        error: String? = nil,
        activeReservation: Bool? = nil,
        archivedVerifiedExits: [ArchivedVerifiedCleanupExit]? = nil
    ) {
        self.version = version
        self.reservationId = reservationId
        self.pending = pending
        self.pid = pid
        self.processCreateTime = processCreateTime
        self.updatedAt = updatedAt
        self.error = error
        self.activeReservation = activeReservation
        self.archivedVerifiedExits = archivedVerifiedExits
    }

    public func validate() throws {
        guard version == 1 else {
            throw CoreError(kind: .unsupported, message: "不支持的受限仅清场记录版本")
        }
        if hasActiveReservation {
            guard !reservationId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                throw CoreError(kind: .unsupported, message: "受限仅清场记录缺少预约代次标识")
            }
            if let pid {
                guard UpdateHandoffJournal.isValidProcessID(pid) else {
                    throw CoreError(kind: .unsupported, message: "受限仅清场记录进程号无效")
                }
            } else if !pending {
                // S3.103: Contradictory active record (`activeReservation: true` / legacy omitted, `pending: false`, `pid: nil`)
                // MUST fail closed so recovery, lock-held swap checks, and subsequent cleanup launches NEVER treat it as empty!
                throw CoreError(kind: .unsupported, message: "活跃受限仅清场记录非待定且缺少进程号，状态矛盾不可信")
            }
        } else {
            guard !pending, pid == nil else {
                throw CoreError(kind: .unsupported, message: "归档态受限仅清场记录不得包含活跃待定或进程号")
            }
            guard let archives = archivedVerifiedExits, !archives.isEmpty else {
                throw CoreError(kind: .unsupported, message: "归档态受限仅清场记录缺少归档项")
            }
        }
        if let archives = archivedVerifiedExits {
            guard archives.count <= Self.maxArchivedExits else {
                throw CoreError(kind: .unsupported, message: "受限仅清场归档退出记录数量超限")
            }
            for item in archives {
                try item.validate()
            }
        }
        guard updatedAt.isFinite && updatedAt >= 0 else {
            throw CoreError(kind: .unsupported, message: "受限仅清场记录时间戳无效")
        }
    }

    /// Deduplicates and caps archived verified exits to `maxArchivedExits` (newest kept).
    public static func mergedArchives(
        existing: [ArchivedVerifiedCleanupExit]?,
        adding: [ArchivedVerifiedCleanupExit] = [],
        pruning: Set<String> = [],
        keepOnly: Set<String>? = nil
    ) -> [ArchivedVerifiedCleanupExit] {
        var byResId: [String: ArchivedVerifiedCleanupExit] = [:]
        var order: [String] = []
        for item in (existing ?? []) + adding {
            if pruning.contains(item.reservationId) { continue }
            if let keepOnly, !keepOnly.contains(item.reservationId) { continue }
            if byResId[item.reservationId] == nil {
                order.append(item.reservationId)
            }
            byResId[item.reservationId] = item
        }
        let ordered = order.compactMap { byResId[$0] }
        if ordered.count <= maxArchivedExits { return ordered }
        return Array(ordered.suffix(maxArchivedExits))
    }

    public static func fileURL(in profileDir: URL) -> URL {
        profileDir.standardizedFileURL.appendingPathComponent(filename)
    }

    /// Reads `<profileDir>/cleanup-spawn.json` strictly via `open(..., O_RDONLY | O_NOFOLLOW)` + `fstat` (`S3.69`),
    /// eliminating `lstat`+`Data(contentsOf:)` symlink TOCTOU! Returns `nil` ONLY on `ENOENT`.
    public static func readStrict(in profileDir: URL) throws -> ScopedCleanupRecord? {
        try UpdateHandoffJournal.verifyTrustedBaseDirectory(profileDir)
        let url = fileURL(in: profileDir)
        let data: Data
        #if canImport(Darwin)
        let fd = open(url.path, O_RDONLY | O_NOFOLLOW)
        if fd < 0 {
            let err = errno
            if err == ENOENT { return nil }
            if err == ELOOP {
                throw CoreError(kind: .unsupported, message: "拒绝读取符号链接受限仅清场记录")
            }
            throw CoreError(kind: .unsupported, message: "无法打开受限仅清场记录 (\(err))")
        }
        defer { Darwin.close(fd) }
        var st = stat()
        guard fstat(fd, &st) == 0 else {
            throw CoreError(kind: .unsupported, message: "无法校验受限仅清场记录属性 (\(errno))")
        }
        guard (st.st_mode & S_IFMT) == S_IFREG else {
            throw CoreError(kind: .unsupported, message: "受限仅清场记录不是普通文件")
        }
        var bytes = Data()
        var buffer = [UInt8](repeating: 0, count: 8192)
        while true {
            let count = buffer.withUnsafeMutableBytes { rawBuf -> Int in
                guard let base = rawBuf.baseAddress else { return 0 }
                return Darwin.read(fd, base, rawBuf.count)
            }
            if count < 0 {
                if errno == EINTR { continue }
                throw CoreError(kind: .unsupported, message: "读取受限仅清场记录失败 (\(errno))")
            }
            if count == 0 { break }
            bytes.append(buffer, count: count)
            if bytes.count > 1_048_576 {
                throw CoreError(kind: .unsupported, message: "受限仅清场记录过大")
            }
        }
        data = bytes
        #else
        if !FileManager.default.fileExists(atPath: url.path) { return nil }
        data = try Data(contentsOf: url)
        #endif
        let decoded = try JSONDecoder().decode(ScopedCleanupRecord.self, from: data)
        try decoded.validate()
        return decoded
    }

    public func writeAtomic(in profileDir: URL) throws {
        try validate()
        try UpdateHandoffJournal.verifyTrustedBaseDirectory(profileDir)
        let url = Self.fileURL(in: profileDir)
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        let data = try encoder.encode(self)

        #if canImport(Darwin)
        var targetStat = stat()
        if lstat(url.path, &targetStat) == 0 {
            let kind = targetStat.st_mode & S_IFMT
            if kind == S_IFLNK {
                throw CoreError(kind: .unsupported, message: "拒绝覆写符号链接受限仅清场记录")
            }
            if kind != S_IFREG {
                throw CoreError(kind: .unsupported, message: "受限仅清场记录目标不是普通文件")
            }
        } else if errno != ENOENT {
            throw CoreError(kind: .unsupported, message: "无法检查受限仅清场记录目标 (\(errno))")
        }

        let tmpURL = profileDir.standardizedFileURL.appendingPathComponent(".cleanup-spawn-\(UUID().uuidString).tmp")
        let fd = open(tmpURL.path, O_CREAT | O_EXCL | O_WRONLY | O_NOFOLLOW, 0o600)
        guard fd >= 0 else {
            throw CoreError(kind: .unsupported, message: "无法创建受限仅清场记录临时文件 (\(errno))")
        }
        var closed = false
        defer {
            if !closed { Darwin.close(fd) }
            try? FileManager.default.removeItem(at: tmpURL)
        }
        try data.withUnsafeBytes { rawBuf in
            guard let base = rawBuf.baseAddress else { return }
            var remaining = rawBuf.count
            var offset = 0
            while remaining > 0 {
                let written = Darwin.write(fd, base.advanced(by: offset), remaining)
                if written < 0 {
                    if errno == EINTR { continue }
                    throw CoreError(kind: .unsupported, message: "写入受限仅清场记录失败 (\(errno))")
                }
                remaining -= written
                offset += written
            }
        }
        _ = fsync(fd)
        Darwin.close(fd)
        closed = true

        guard rename(tmpURL.path, url.path) == 0 else {
            throw CoreError(kind: .unsupported, message: "原子替换受限仅清场记录失败 (\(errno))")
        }
        #else
        try data.write(to: url, options: .atomic)
        #endif
    }

    public static func removeStrict(in profileDir: URL) throws {
        try UpdateHandoffJournal.verifyTrustedBaseDirectory(profileDir)
        let url = fileURL(in: profileDir)
        #if canImport(Darwin)
        var st = stat()
        if lstat(url.path, &st) != 0 {
            if errno == ENOENT { return }
            throw CoreError(kind: .unsupported, message: "无法检查待清除受限仅清场记录 (\(errno))")
        }
        let kind = st.st_mode & S_IFMT
        if kind == S_IFLNK {
            throw CoreError(kind: .unsupported, message: "拒绝删除符号链接受限仅清场记录")
        }
        guard kind == S_IFREG else {
            throw CoreError(kind: .unsupported, message: "待清除受限仅清场记录不是普通文件")
        }
        if unlink(url.path) != 0 && errno != ENOENT {
            throw CoreError(kind: .unsupported, message: "清除受限仅清场记录失败 (\(errno))")
        }
        #else
        if FileManager.default.fileExists(atPath: url.path) {
            try FileManager.default.removeItem(at: url)
        }
        #endif
    }

    /// Generation-checked deletion/clearing (`S3.69` / `S3.70` / `S3.79`): caller MUST hold `<profileDir>/cleanup-spawn.lock`!
    /// Re-reads `cleanup-spawn.json` strictly and clears the ACTIVE reservation ONLY when it matches the exact
    /// verified generation (`reservationId`) and `(expectedPid, expectedCreateTime)` — NEVER deleting a newer
    /// cleanup pass B's active record! Preserves any surviving `archivedVerifiedExits` (`S3.79`) as an archive-only
    /// record (`activeReservation: false`), deleting the file only once no archived exit entries remain.
    @discardableResult
    public static func clearActivePreservingArchivesIfMatching(
        in profileDir: URL,
        reservationId: String?,
        expectedPid: Int?,
        expectedCreateTime: String?,
        allowPendingSameReservation: Bool = false,
        pruneArchiveReservationIds: Set<String> = [],
        keepArchiveReservationIds: Set<String>? = nil
    ) throws -> Bool {
        guard let current = try readStrict(in: profileDir) else {
            return false
        }
        func normCT(_ raw: String?) -> String? {
            guard let raw else { return nil }
            let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            return trimmed.isEmpty ? nil : trimmed
        }
        let survivingArchives = mergedArchives(
            existing: current.archivedVerifiedExits,
            pruning: pruneArchiveReservationIds,
            keepOnly: keepArchiveReservationIds
        )

        // If the file is already archive-only (`!current.hasActiveReservation`), only prune matching archive IDs!
        if !current.hasActiveReservation {
            let hadMatchInArchive = reservationId.map { id in
                (current.archivedVerifiedExits ?? []).contains { $0.reservationId == id }
            } ?? false
            if survivingArchives.isEmpty {
                try removeStrict(in: profileDir)
            } else if survivingArchives != (current.archivedVerifiedExits ?? []) {
                try ScopedCleanupRecord(
                    reservationId: "archived",
                    pending: false,
                    pid: nil,
                    processCreateTime: nil,
                    activeReservation: false,
                    archivedVerifiedExits: survivingArchives
                ).writeAtomic(in: profileDir)
            }
            return hadMatchInArchive
        }

        var activeMatches = true
        if let reservationId, !reservationId.isEmpty {
            if current.reservationId != reservationId {
                activeMatches = false
            } else if allowPendingSameReservation && current.pending && current.pid == nil {
                activeMatches = true
            } else if let expectedPid {
                activeMatches = (current.pid == expectedPid)
                    && (normCT(current.processCreateTime) == normCT(expectedCreateTime))
            } else {
                activeMatches = (current.pid == nil)
            }
        } else if let expectedPid {
            activeMatches = (current.pid == expectedPid)
                && (normCT(current.processCreateTime) == normCT(expectedCreateTime))
        } else {
            activeMatches = (current.pid == nil)
        }

        if !activeMatches {
            // Active record belongs to a DIFFERENT generation B: NEVER clear B!
            // If we were also asked to prune an already-reconciled archived A, prune ONLY the archive array!
            if !pruneArchiveReservationIds.isEmpty, survivingArchives != (current.archivedVerifiedExits ?? []) {
                var updated = current
                updated.archivedVerifiedExits = survivingArchives.isEmpty ? nil : survivingArchives
                updated.updatedAt = Date().timeIntervalSince1970 * 1000
                try updated.writeAtomic(in: profileDir)
            }
            return false
        }

        if survivingArchives.isEmpty {
            try removeStrict(in: profileDir)
        } else {
            try ScopedCleanupRecord(
                reservationId: "archived",
                pending: false,
                pid: nil,
                processCreateTime: nil,
                activeReservation: false,
                archivedVerifiedExits: survivingArchives
            ).writeAtomic(in: profileDir)
        }
        return true
    }

    /// Generation-checked deletion wrapper (`S3.69` / `S3.70` / `S3.79`).
    @discardableResult
    public static func removeIfMatching(
        in profileDir: URL,
        reservationId: String?,
        expectedPid: Int?,
        expectedCreateTime: String?,
        allowPendingSameReservation: Bool = false
    ) throws -> Bool {
        try clearActivePreservingArchivesIfMatching(
            in: profileDir,
            reservationId: reservationId,
            expectedPid: expectedPid,
            expectedCreateTime: expectedCreateTime,
            allowPendingSameReservation: allowPendingSameReservation
        )
    }
}
