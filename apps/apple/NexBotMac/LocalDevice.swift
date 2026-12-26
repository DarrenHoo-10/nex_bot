import Foundation
import AppKit
import ApplicationServices
import CoreGraphics
import CryptoKit
import Darwin
import Observation
import Security
import ServiceManagement
import NexClientKit

// ABI-stable macOS <sys/un.h> socket option constants for peer PID inspection.
private let darwinSolLocal: Int32 = 0
private let darwinLocalPeerPid: Int32 = 0x002
private let maxUnixSocketUtf8Bytes = 100
private let maxReaperGenerations = 64

/// macOS TCC permissions checked inside the actual executor process (`mac-activity.node`).
struct MacComputerPermissions: Equatable, Sendable {
    var accessibility = false
    var screenRecording = false
    var checkedInExecutor = false
    var allGranted: Bool { accessibility && screenRecording }
}

/// Public state of this Mac's background Daemon & device executor.
struct LocalDeviceState: Equatable, Sendable {
    var available = false
    var name = ""
    var status = ""
    var connected = false
    var authorized = false
    var computer = false
    var computerSupported = false
    var deviceID = ""
    var credentialID = ""
    var unknownCalls: [UnknownCall] = []
    var agentSessions = AgentSessions()
    var tcc: MacComputerPermissions?

    struct AgentSessions: Equatable, Sendable {
        struct Engine: Equatable, Sendable { var engine: String; var version: String }
        var available = false
        var enabled = true
        var hc = "starting"
        var engines: [Engine] = []

        init() {}
        init(json: JSONValue?) {
            guard let row = json?.objectValue else { return }
            available = row.bool("available") ?? false
            enabled = row.bool("enabled") ?? true
            hc = row.string("hc") ?? "starting"
            engines = row["engines"]?.arrayValue?.compactMap(\.objectValue).compactMap { item in
                item.string("engine").map { Engine(engine: $0, version: item.string("version") ?? "") }
            } ?? []
        }
    }

    init(json: JSONValue? = nil) {
        guard let row = json?.objectValue else { return }
        available = row.bool("available") ?? true
        name = row.string("name") ?? ""
        status = row.string("status") ?? ""
        connected = row.bool("connected") ?? false
        authorized = row.bool("authorized") ?? false
        computer = row.bool("computer") ?? false
        computerSupported = row.bool("computerSupported") ?? false
        deviceID = row.string("deviceId") ?? ""
        credentialID = row.string("credentialId") ?? ""
        unknownCalls = row["unknownCalls"]?.arrayValue?.compactMap(\.objectValue).map(UnknownCall.init) ?? []
        agentSessions = AgentSessions(json: row["cliAgents"])
        if let tccObj = row["tcc"]?.objectValue {
            tcc = MacComputerPermissions(
                accessibility: tccObj.bool("accessibility") ?? false,
                screenRecording: tccObj.bool("screenRecording") ?? false,
                checkedInExecutor: tccObj.bool("checkedInExecutor") ?? false
            )
        }
    }
}

/// Result of a verified stop-all or logout request (F01 / S2.19: never reports `verified = true` without proof).
struct StopAllVerification: Sendable, Equatable {
    var verified: Bool
    var stage: String
    var error: String?
    var revoked: Bool? = nil
    var failedRevokeDeviceIDs: [String] = []
}

/// Controls the detached per-profile `NexBot Desktop Daemon` over OS-authenticated Unix domain socket IPC
/// (v4 plan Stage 2: §3.3, §3.4, §3.7, §4.2, F01, F02, R05, R11, P1-03).
///
/// Key invariants:
/// - Closing the GUI or quitting with "仅关闭界面（后台继续）" calls `detachForGuiExit()`, closing ONLY the
///   Unix socket; the background Daemon and all running Agent tasks continue uninterrupted.
/// - Startup, resume, network errors, and observation updates NEVER trigger `stopAllAndVerify` (S2.01).
/// - IPC connect, non-blocking bounded send, and `control.lock` polling execute off `@MainActor` (S2.22).
/// - `ProfileControlLedger` shares the exact versioned JSON schema, UTC `lstart` creation time, and chained
///   reaper election protocol of `server/personal-os/daemon-locks.ts` (S2.10 / S2.11).
/// - Silent Keychain reads (`interactionNotAllowed = true`) NEVER show modal prompts while locked, NEVER
///   generate a replacement key when `device-secrets.db` exists or directory enumeration fails, and create
///   new keys strictly add-only (`SecItemAdd`, S2.20).
@MainActor @Observable
final class LocalDeviceController {
    static let shared = LocalDeviceController()

    private(set) var state = LocalDeviceState()
    private(set) var permissions = MacComputerPermissions()
    private(set) var permissionsNeedRestart = false
    private(set) var launchAgentStatus: LaunchAgentRegistrationStatus = .notRegistered

    /// True ONLY for the canonical default non-fixture profile (R12).
    var canManageLaunchAgent: Bool {
        LaunchAgentPolicy.canManageLaunchAgent(options: launchOptions)
    }

    @ObservationIgnored private var session: StoredCredential?
    @ObservationIgnored private weak var observedModel: AppModel?
    @ObservationIgnored private var ipc: DaemonUnixIpcClient?
    @ObservationIgnored private var pending: [Int: CheckedContinuation<JSONValue, Error>] = [:]
    @ObservationIgnored private var timers: [Int: Task<Void, Never>] = [:]
    @ObservationIgnored private var nextID = 0
    @ObservationIgnored private var reconnectTask: Task<Void, Never>?
    @ObservationIgnored private var backoff = 1.0
    @ObservationIgnored private var attached: Task<Void, Never>?
    @ObservationIgnored private var unlockObserver: NSObjectProtocol?
    @ObservationIgnored private var waitingForKeychainUnlock = false
    @ObservationIgnored private var guiDetached = false
    @ObservationIgnored private var pendingAutoRelaunch: Bool
    @ObservationIgnored private var lastAuthoritativeVersion = SessionVersion(loginGeneration: 0, tokenVersion: 0)
    @ObservationIgnored private var lastCommandSeq: Int?
    @ObservationIgnored private var lastDaemonPID: pid_t?

    @ObservationIgnored private let profile: String
    @ObservationIgnored private let isFixture: Bool
    @ObservationIgnored private let launchOptions: LaunchOptions
    @ObservationIgnored private let fixtureRunID = UUID().uuidString.lowercased()
    @ObservationIgnored private var ephemeralFixtureKey: Data?
    @ObservationIgnored private var ephemeralFixtureMachineId: String?
    @ObservationIgnored private var antiAppNapActivity: NSObjectProtocol?

    init() {
        let options = LaunchOptions.current
        launchOptions = options
        isFixture = options.fixture
        profile = (try? options.validatedProfile()) ?? options.effectiveProfile
        pendingAutoRelaunch = options.autoRelaunch
        signal(SIGPIPE, SIG_IGN)
        if !isFixture && !options.daemonAgent && !MacInstallCoordinator.defersNormalLaunch,
           let dir = try? profileDirectory(createDevicesDir: false) {
            try? InstallProfileRegistry.register(profileDir: dir)
        }
        refreshLaunchAgentStatus()
        refreshPermissions(trackUpgrade: false)
        installScreenUnlockObserver()
    }

    /// True when the bundled standalone `desktop-daemon.js` runtime is packaged inside `NexBot.app`.
    var hasBundledDaemon: Bool { bundle != nil }

    /// True when GUI is currently attached to the Daemon IPC socket or a background Daemon is active.
    var isRunning: Bool { ipc?.isConnected == true || hasActiveBackgroundDaemon() }

    // MARK: Public interface

    /// Attaches to an already-running background Daemon on startup (WITHOUT spawning) and returns its live
    /// session ONLY if accepted by monotonic version checks (R05 / S2.01 / S2.21).
    func attachAndFetchActiveSession() async -> StoredCredential? {
        guard bundle != nil, !guiDetached else { return nil }
        return await tryAttachExistingDaemon(notifyModel: false)
    }

    /// Starts or updates the background Daemon for a signed-in session.
    func start(credential: StoredCredential, isNewLogin: Bool = false) async {
        reconnectTask?.cancel(); reconnectTask = nil
        guiDetached = false
        let useAutoRelaunch = pendingAutoRelaunch && !isNewLogin
        if isNewLogin {
            pendingAutoRelaunch = false
        }
        session = credential
        if credential.version > lastAuthoritativeVersion {
            lastAuthoritativeVersion = credential.version
        }
        guard bundle != nil else { state = LocalDeviceState(); return }
        if !state.available {
            state = LocalDeviceState()
            state.available = true
            state.name = credential.name
            state.status = "正在连接此电脑"
        }
        beginAntiAppNapActivity()
        if isNewLogin && canManageLaunchAgent {
            refreshLaunchAgentStatus()
            if launchAgentStatus == .notRegistered {
                try? enableLaunchAgent()
            }
        }
        await connectAndPushSession(credential, interactive: !useAutoRelaunch, isNewLogin: isNewLogin, autoRelaunch: useAutoRelaunch)
        if useAutoRelaunch {
            pendingAutoRelaunch = false
        }
    }

    /// Invoked ONLY when Core/Daemon confirms the active login has been invalidated (`AppModel.onSessionConfirmedInvalidated`, S2.01 / S2.21).
    /// Passes full `expectedIdentity` (`origin`, `coreId`, `sessionId`, `loginGeneration`, `tokenVersion`) through reconnect,
    /// live IPC `stop_all`, and offline `control.lock` so a newer login B OR same-generation rotated token V2 is NEVER stopped or deleted!
    func handleConfirmedSessionInvalidation(for expected: StoredCredential) async {
        guard !guiDetached else { return }
        guard let current = session,
              current.sameIdentity(as: expected),
              current.version <= expected.version
        else { return }
        _ = await stopAllAndVerify(timeout: 15, clearSession: true, expectedIdentity: expected)
    }

    /// Authoritative Daemon check invoked by `WorkspaceStore` / `AppModel` on 401 / SSE `revoked` / CLI 4401 (R05).
    func checkSessionAuth(version: SessionVersion) async -> SessionAuthResolution {
        guard bundle != nil else { return .invalidated(reason: WorkspaceStore.expiredMessage) }
        if ipc?.isConnected != true {
            _ = await tryAttachExistingDaemon(notifyModel: false)
        }
        guard ipc?.isConnected == true else { return .networkError }
        do {
            let reply = try await callRaw("check_session_auth", params: [
                "loginGeneration": version.loginGeneration,
                "tokenVersion": version.tokenVersion,
            ], timeout: 15)
            let action = reply["action"]?.stringValue ?? "invalidated"
            switch action {
            case "use_newer_token":
                if let cred = decodeSessionSnapshot(reply["session"]) {
                    _ = applyAuthoritativeSnapshot(cred, notifyModel: false)
                    return .useNewerToken(cred)
                }
                return .valid
            case "valid":
                return .valid
            case "network_error":
                return .networkError
            default:
                let reason = reply["reason"]?.stringValue ?? WorkspaceStore.expiredMessage
                return .invalidated(reason: reason)
            }
        } catch {
            return .networkError
        }
    }

    /// GUI-only exit: detaches ONLY the Unix socket IPC link and stops UI timers.
    /// Background Daemon and all NexBot-launched Agent tasks continue running uninterrupted (§4.2).
    func detachForGuiExit() {
        guiDetached = true
        reconnectTask?.cancel(); reconnectTask = nil
        attached?.cancel(); attached = nil
        failPending("界面已关闭")
        ipc?.close()
        ipc = nil
        endAntiAppNapActivity()
    }

    /// Stops Daemon AND synchronously terminates all NexBot-launched Agent tasks in this scope, verifying cleanup
    /// (F01 / S2.21 / S2.23: NEVER shortcuts when `desiredState == "active"` with dead `runtime.lock`, NEVER claims
    /// `verified = true` without confirmed `cleanupCompletedSeq >= targetSeq` and released `runtime.lock`, and when
    /// `expectedIdentity` is provided NEVER stops or deletes a newer/different session after re-attaching!).
    func stopAllAndVerify(
        timeout: TimeInterval = 25,
        clearSession: Bool = false,
        expectedIdentity: StoredCredential? = nil
    ) async -> StopAllVerification {
        reconnectTask?.cancel(); reconnectTask = nil
        guard let profileDir = try? profileDirectory() else {
            return StopAllVerification(verified: false, stage: "error", error: "无法定位配置目录")
        }
        let ledger = ProfileControlLedger(profileDir: profileDir)
        let lockCheck: Bool
        let stateCheck: ProfileControlLedger.DesiredState
        do {
            lockCheck = try ledger.isRuntimeLockActiveStrict()
            stateCheck = try ledger.readDesiredStateStrict()
        } catch {
            return StopAllVerification(verified: false, stage: "corrupt_ledger", error: CoreError.wrap(error).message)
        }
        if let expectedIdentity,
           (stateCheck.loginGeneration > expectedIdentity.version.loginGeneration ||
            (stateCheck.loginGeneration == expectedIdentity.version.loginGeneration &&
             (stateCheck.tokenVersion ?? 0) > expectedIdentity.version.tokenVersion)) {
            return StopAllVerification(verified: false, stage: "skipped_session_mismatch", error: nil)
        }

        // 1. Try direct IPC `stop_all` if connected or attachable when lock is active.
        if ipc?.isConnected != true && lockCheck {
            _ = await tryAttachExistingDaemon(notifyModel: false)
        }
        // Re-verify actual Daemon session (including same-generation `tokenVersion` V2 rotation!) AFTER attach BEFORE issuing `stop_all` (S2.21)!
        if let expectedIdentity, let live = session,
           (!live.sameIdentity(as: expectedIdentity) || live.version > expectedIdentity.version) {
            return StopAllVerification(verified: false, stage: "skipped_session_mismatch", error: nil)
        }
        if ipc?.isConnected == true {
            do {
                var stopParams: [String: Any] = ["clearSession": clearSession]
                if let expectedIdentity {
                    var expectedPayload: [String: Any] = [
                        "origin": expectedIdentity.origin,
                        "coreId": expectedIdentity.coreId,
                        "sessionId": expectedIdentity.sessionId,
                        "loginGeneration": expectedIdentity.version.loginGeneration,
                        "tokenVersion": expectedIdentity.version.tokenVersion,
                    ]
                    if let seq = lastCommandSeq {
                        expectedPayload["expectedCommandSeq"] = seq
                    }
                    stopParams["expectedIdentity"] = expectedPayload
                }
                let reply = try await callRaw("stop_all", params: stopParams, timeout: timeout)
                if reply["skipped"]?.boolValue == true {
                    if let snapCred = decodeSessionSnapshot(reply["session"]) {
                        _ = applyAuthoritativeSnapshot(snapCred, notifyModel: true)
                    }
                    return StopAllVerification(verified: false, stage: "skipped_session_mismatch", error: nil)
                }
                let verified = reply["verified"]?.boolValue == true
                let stage = reply["stage"]?.stringValue ?? (verified ? "cleanup_verified" : "cleanup_partial_unknown")
                let detail = formatUnverifiedDetail(reply["unverifiedTargets"])
                ipc?.close(); ipc = nil
                failPending("后台已停止")
                if verified {
                    let lockGone = await waitForRuntimeLockRelease(ledger: ledger, seconds: 5)
                    if lockGone {
                        session = nil
                        endAntiAppNapActivity()
                        state = LocalDeviceState()
                        return StopAllVerification(verified: true, stage: stage, error: nil)
                    }
                    return StopAllVerification(verified: false, stage: "cleanup_in_progress", error: "后台锁尚未释放，请稍后重试")
                }
                return StopAllVerification(
                    verified: false,
                    stage: stage,
                    error: detail ?? "部分后台任务未能确认停止，请稍后重试"
                )
            } catch {
                ipc?.close(); ipc = nil
                failPending("IPC 断开，改用离线停止通道")
            }
        }

        // Only shortcut to `already_stopped` if lock is dead AND ledger already proves verified stop (or profile never ran, S2.23).
        // When `clearSession == true` AND `daemon/session.bin` exists or cannot be stat'd (non-ENOENT), NEVER unlink `session.bin`
        // directly from GUI outside `control.lock`/`runtime.lock` (S2.21)!
        var sessionBinStat = stat()
        let sessionBinPath = profileDir.appendingPathComponent("daemon/session.bin").path
        let sessionBinPresentOrUnreadable = (lstat(sessionBinPath, &sessionBinStat) == 0) || (errno != ENOENT)
        let hasAnyState = ledger.hasPersistedProfileState()
        let alreadyVerifiedStopped =
            !lockCheck &&
            !stateCheck.needsCleanupOnly &&
            stateCheck.desiredState != "active" &&
            stateCheck.desiredState != "draining" &&
            (stateCheck.commandSeq == 0 ||
                (stateCheck.cleanupOutcome == "verified" && stateCheck.cleanupCompletedSeq >= stateCheck.commandSeq))
        if ((!lockCheck && !hasAnyState) || alreadyVerifiedStopped) && !(clearSession && sessionBinPresentOrUnreadable) {
            let latest: ProfileControlLedger.DesiredState
            do {
                latest = try ledger.readDesiredStateStrict()
            } catch {
                // Fail closed on corrupt/unreadable ledger — NEVER use `try?` to bypass checks (S2.21)!
                return StopAllVerification(verified: false, stage: "corrupt_ledger", error: CoreError.wrap(error).message)
            }
            if let expectedIdentity,
               (latest.loginGeneration > expectedIdentity.version.loginGeneration ||
                (latest.loginGeneration == expectedIdentity.version.loginGeneration &&
                 (latest.tokenVersion ?? 0) > expectedIdentity.version.tokenVersion)) {
                return StopAllVerification(verified: false, stage: "skipped_session_mismatch", error: nil)
            }
            session = nil
            endAntiAppNapActivity()
            state = LocalDeviceState()
            return StopAllVerification(verified: true, stage: "already_stopped", error: nil)
        }

        // 2. Offline F01 path: submit stop intent under short-held `control.lock` (off MainActor, S2.22)
        //    carrying full `expectedIdentity` (`maxLoginGeneration`, `maxTokenVersion`, `stopCondition`, and `clearSessionTarget`)
        //    so the `runtime.lock`-holding Daemon verifies identity/version before freezing or deleting `session.bin` (S2.09 / S2.21)!
        let clearTarget: ProfileControlLedger.ClearSessionTarget? = clearSession
            ? (expectedIdentity.map {
                ProfileControlLedger.ClearSessionTarget(
                    mode: "matching",
                    origin: $0.origin,
                    coreId: $0.coreId,
                    sessionId: $0.sessionId,
                    loginGeneration: $0.version.loginGeneration,
                    tokenVersion: $0.version.tokenVersion
                )
            } ?? ProfileControlLedger.ClearSessionTarget(mode: "all"))
            : nil
        let stopCondition: ProfileControlLedger.StopCondition? = expectedIdentity.map {
            ProfileControlLedger.StopCondition(
                origin: $0.origin,
                coreId: $0.coreId,
                sessionId: $0.sessionId,
                loginGeneration: $0.version.loginGeneration,
                tokenVersion: $0.version.tokenVersion
            )
        }
        return await submitOfflineStopAndWait(
            profileDir: profileDir,
            targetState: "stopped_by_user",
            reason: "mac_gui_stop_all_offline",
            timeout: timeout,
            expectedVersion: expectedIdentity?.version,
            expectedCommandSeq: expectedIdentity != nil ? (lastCommandSeq ?? stateCheck.commandSeq) : nil,
            clearSessionTarget: clearTarget,
            stopCondition: stopCondition
        )
    }

    /// Stops the Daemon. `revoke == true` is explicit user logout: stops owned tasks, verifies cleanup,
    /// AND performs conditional `credentialId` self-revoke strictly bound to the initiator's sampled session
    /// across re-attach, live IPC, and offline `control.lock` fallback so a late logout for A NEVER revokes
    /// or overwrites Account B (S2.19 / F02 / R5.01).
    @discardableResult
    func stop(revoke: Bool) async -> StopAllVerification {
        let ended = session
        let deviceID = state.deviceID
        let credentialID = state.credentialID
        reconnectTask?.cancel(); reconnectTask = nil

        if revoke {
            guard let profileDir = try? profileDirectory() else {
                return StopAllVerification(verified: false, stage: "error", error: "无法定位配置目录")
            }
            let ledger = ProfileControlLedger(profileDir: profileDir)
            let capturedCommandSeq = lastCommandSeq ?? (try? ledger.readDesiredStateStrict().commandSeq)
            if ipc?.isConnected != true {
                _ = await tryAttachExistingDaemon(notifyModel: false)
            }
            // Re-verify AFTER re-attaching: if Daemon already switched to Account B or rotated to a newer version,
            // skip immediately without issuing IPC `logout` or offline stop (S2.19)!
            if let ended, let live = session,
               (!live.sameIdentity(as: ended) || live.version > ended.version) {
                return StopAllVerification(verified: false, stage: "skipped_session_mismatch", error: "登录状态已更新，已取消旧会话退出")
            }
            var logoutParams: [String: Any] = [:]
            if let ended {
                var expected: [String: Any] = [
                    "origin": ended.origin,
                    "coreId": ended.coreId,
                    "sessionId": ended.sessionId,
                    "loginGeneration": ended.version.loginGeneration,
                    "tokenVersion": ended.version.tokenVersion,
                ]
                if let capturedCommandSeq {
                    expected["expectedCommandSeq"] = capturedCommandSeq
                }
                logoutParams["expectedIdentity"] = expected
            }
            if ipc?.isConnected == true {
                do {
                    let reply = try await callRaw("logout", params: logoutParams, timeout: 30)
                    if reply["skipped"]?.boolValue == true {
                        if let snapCred = decodeSessionSnapshot(reply["session"]) {
                            _ = applyAuthoritativeSnapshot(snapCred, notifyModel: true)
                        }
                        return StopAllVerification(verified: false, stage: "skipped_session_mismatch", error: "登录状态已更新，已取消旧会话退出")
                    }
                    let verified = reply["verified"]?.boolValue == true
                    // Require explicit `revoked == true` — NEVER treat missing `revoked` as confirmed (S2.19)!
                    let revoked = reply["revoked"]?.boolValue == true
                    let failedIDs = reply["failedRevokeDeviceIds"]?.arrayValue?.compactMap(\.stringValue) ?? []
                    let stage = reply["stage"]?.stringValue ?? (verified ? "cleanup_verified" : "cleanup_partial_unknown")
                    let detail = formatUnverifiedDetail(reply["unverifiedTargets"])
                    ipc?.close(); ipc = nil
                    failPending("已退出登录")
                    if verified && revoked {
                        session = nil
                        endAntiAppNapActivity()
                        state = LocalDeviceState()
                        return StopAllVerification(verified: true, stage: stage, error: nil, revoked: true, failedRevokeDeviceIDs: [])
                    }
                    if verified && !revoked {
                        return StopAllVerification(
                            verified: true,
                            stage: stage,
                            error: "本机后台已停止，但远端设备撤销尚未确认，请联网后重试或手动撤销",
                            revoked: false,
                            failedRevokeDeviceIDs: failedIDs
                        )
                    }
                    return StopAllVerification(
                        verified: false,
                        stage: stage,
                        error: detail ?? "部分后台任务未能确认停止，请重试退出登录",
                        revoked: revoked,
                        failedRevokeDeviceIDs: failedIDs
                    )
                } catch {
                    // IPC error or timeout: NEVER silently swallow — fall through to offline control.lock & verify (S2.19)!
                    ipc?.close(); ipc = nil
                    failPending("IPC 断开，改用离线注销通道")
                }
            }
            let logoutStopCondition: ProfileControlLedger.StopCondition? = ended.map {
                ProfileControlLedger.StopCondition(
                    origin: $0.origin,
                    coreId: $0.coreId,
                    sessionId: $0.sessionId,
                    loginGeneration: $0.version.loginGeneration,
                    tokenVersion: $0.version.tokenVersion
                )
            }
            let logoutClearTarget: ProfileControlLedger.ClearSessionTarget = ended.map {
                ProfileControlLedger.ClearSessionTarget(
                    mode: "matching",
                    origin: $0.origin,
                    coreId: $0.coreId,
                    sessionId: $0.sessionId,
                    loginGeneration: $0.version.loginGeneration,
                    tokenVersion: $0.version.tokenVersion
                )
            } ?? ProfileControlLedger.ClearSessionTarget(
                mode: "all",
                origin: nil,
                coreId: nil,
                sessionId: nil,
                loginGeneration: nil,
                tokenVersion: nil
            )
            var offlineRes = await submitOfflineStopAndWait(
                profileDir: profileDir,
                targetState: "logged_out",
                reason: "mac_logout_offline",
                timeout: 25,
                expectedVersion: ended?.version,
                expectedCommandSeq: ended != nil ? capturedCommandSeq : nil,
                clearSessionTarget: nil,
                stopCondition: logoutStopCondition
            )
            // If offline lock check or Daemon proved B took over, return skipped immediately without revoking or deleting `session.bin` (S2.19)!
            if offlineRes.stage == "skipped_session_mismatch" {
                offlineRes.error = "登录状态已更新，已取消旧会话退出"
                return offlineRes
            }
            var remoteRevoked = true
            var failedIDs: [String] = []
            // Fail closed on any non-ENOENT error enumerating `devices/` or inspecting `binding.bin`,
            // strictly distinguishing `devicesEnumFailed` from `hasBindingsOnDisk` (R5.01)!
            let devicesDir = profileDir.appendingPathComponent("devices", isDirectory: true)
            var devicesEnumFailed = false
            var hasBindingsOnDisk = false
            var devStat = stat()
            if lstat(devicesDir.path, &devStat) != 0 {
                if errno != ENOENT {
                    devicesEnumFailed = true
                    hasBindingsOnDisk = true
                }
            } else if (devStat.st_mode & S_IFMT) != S_IFDIR {
                devicesEnumFailed = true
                hasBindingsOnDisk = true
            } else {
                do {
                    let entries = try FileManager.default.contentsOfDirectory(at: devicesDir, includingPropertiesForKeys: nil)
                    for entry in entries {
                        var bStat = stat()
                        let bPath = entry.appendingPathComponent("binding.bin").path
                        if lstat(bPath, &bStat) == 0 {
                            hasBindingsOnDisk = true
                        } else if errno != ENOENT {
                            devicesEnumFailed = true
                            hasBindingsOnDisk = true
                        }
                    }
                } catch {
                    devicesEnumFailed = true
                    hasBindingsOnDisk = true
                }
            }
            if let ended {
                if !deviceID.isEmpty {
                    if credentialID.isEmpty {
                        // Missing credential proof cannot be confirmed revoked without risking unconditional revoke (S2.19).
                        remoteRevoked = false
                        failedIDs.append(deviceID)
                    } else {
                        let confirmed = await sendConditionalSelfRevoke(session: ended, deviceID: deviceID, credentialID: credentialID)
                        if !confirmed {
                            remoteRevoked = false
                            failedIDs.append(deviceID)
                            _ = await recordPendingRevoke(
                                profileDir: profileDir,
                                origin: ended.origin,
                                coreId: ended.coreId,
                                sessionId: ended.sessionId,
                                loginGeneration: ended.version.loginGeneration,
                                deviceID: deviceID,
                                credentialID: credentialID
                            )
                        }
                    }
                } else if hasBindingsOnDisk {
                    // Local device binding exists on disk while GUI has no in-memory `deviceID` -> fail closed rather than claiming `remoteRevoked = true` (S2.19)!
                    remoteRevoked = false
                }
                let remainingPending = await flushPendingRevokes(profileDir: profileDir, session: ended)
                if !remainingPending.isEmpty {
                    remoteRevoked = false
                    for pendingID in remainingPending where !failedIDs.contains(pendingID) {
                        failedIDs.append(pendingID)
                    }
                }
            } else {
                // Without an active session token, NEVER confirm remote revocation if pending revokes or device bindings exist (S2.19 / R5.01)!
                let pendingFile = profileDir.appendingPathComponent("daemon/pending-revokes.json")
                var pStat = stat()
                let hasPending = (lstat(pendingFile.path, &pStat) == 0) || (errno != ENOENT)
                if hasPending || hasBindingsOnDisk {
                    remoteRevoked = false
                }
            }
            if devicesEnumFailed {
                // Even if the known in-memory `deviceID` revoked cleanly, an unreadable `devices/` directory or binding MUST fail closed (R5.01)!
                remoteRevoked = false
                if !failedIDs.contains("devices_dir") {
                    failedIDs.append("devices_dir")
                }
            }
            offlineRes.revoked = remoteRevoked
            offlineRes.failedRevokeDeviceIDs = failedIDs
            if offlineRes.verified && remoteRevoked {
                // CRITICAL (S2.21): GUI NEVER deletes `daemon/session.bin` directly! If `session.bin` still exists
                // (or cannot be stat'd as ENOENT), delegate exact disk-verified deletion to the `runtime.lock`-holding
                // Daemon via `clearSessionTarget`, surfacing deletion errors or concurrent Account B takeover truthfully!
                let sessionFile = profileDir.appendingPathComponent("daemon/session.bin")
                var sStat = stat()
                let sessionStillOnDisk = (lstat(sessionFile.path, &sStat) == 0) || (errno != ENOENT)
                if sessionStillOnDisk {
                    let clearPass = await submitOfflineStopAndWait(
                        profileDir: profileDir,
                        targetState: "logged_out",
                        reason: "mac_logout_clear_session",
                        timeout: 15,
                        expectedVersion: ended?.version,
                        expectedCommandSeq: nil,
                        clearSessionTarget: logoutClearTarget,
                        stopCondition: logoutStopCondition
                    )
                    if clearPass.stage == "skipped_session_mismatch" {
                        var skipped = clearPass
                        skipped.error = "登录状态已更新，已取消旧会话退出"
                        return skipped
                    }
                    if !clearPass.verified {
                        offlineRes.verified = false
                        offlineRes.stage = clearPass.stage
                        offlineRes.error = clearPass.error ?? "未能确认清除本地登录凭据，请重试退出登录"
                        return offlineRes
                    }
                }
                if ended == nil || session == nil || (session!.sameIdentity(as: ended!) && session!.version <= ended!.version) {
                    session = nil
                    endAntiAppNapActivity()
                    state = LocalDeviceState()
                }
            } else if offlineRes.verified && !remoteRevoked {
                offlineRes.error = "本机后台已停止，但远端设备撤销尚未确认，请联网后重试或手动撤销"
            }
            return offlineRes
        }

        return await stopAllAndVerify(timeout: 20, clearSession: true)
    }

    private func submitOfflineStopAndWait(
        profileDir: URL,
        targetState: String,
        reason: String,
        timeout: TimeInterval,
        expectedVersion: SessionVersion? = nil,
        expectedCommandSeq: Int? = nil,
        clearSessionTarget: ProfileControlLedger.ClearSessionTarget? = nil,
        stopCondition: ProfileControlLedger.StopCondition? = nil
    ) async -> StopAllVerification {
        let ledger = ProfileControlLedger(profileDir: profileDir)
        let targetSeq: Int?
        do {
            // Execute `control.lock` acquisition & atomic write off `@MainActor` (S2.22 / S2.09 / S2.19 / S2.21).
            targetSeq = try await ledger.submitStopIntentAsync(
                targetState: targetState,
                reason: reason,
                maxLoginGeneration: expectedVersion?.loginGeneration,
                maxTokenVersion: expectedVersion?.tokenVersion,
                expectedCommandSeq: expectedCommandSeq,
                clearSessionTarget: clearSessionTarget,
                stopCondition: stopCondition
            )
        } catch {
            return StopAllVerification(verified: false, stage: "error", error: CoreError.wrap(error).message)
        }
        guard let targetSeq else {
            return StopAllVerification(verified: false, stage: "skipped_session_mismatch", error: nil)
        }

        let isConditional = expectedVersion != nil || stopCondition != nil
        let deadline = Date().addingTimeInterval(timeout)
        var spawnedCleanupPass = false
        while Date() < deadline {
            let current: ProfileControlLedger.DesiredState
            let lockActive: Bool
            do {
                current = try ledger.readDesiredStateStrict()
                lockActive = try ledger.isRuntimeLockActiveStrict()
            } catch {
                return StopAllVerification(verified: false, stage: "corrupt_ledger", error: CoreError.wrap(error).message)
            }
            if let expectedVersion,
               (current.loginGeneration > expectedVersion.loginGeneration ||
                (current.loginGeneration == expectedVersion.loginGeneration &&
                 (current.tokenVersion ?? 0) > expectedVersion.tokenVersion)) {
                return StopAllVerification(verified: false, stage: "skipped_session_mismatch", error: nil)
            }
            let cancelledConditional =
                current.commandSeq > targetSeq &&
                (current.desiredState == "active" ||
                 (!current.needsCleanupOnly && (current.reason?.contains("superseded") == true)))
            if isConditional && cancelledConditional {
                return StopAllVerification(verified: false, stage: "skipped_session_mismatch", error: nil)
            }
            if current.cleanupCompletedSeq >= targetSeq && current.cleanupOutcome == "verified" && !lockActive {
                // `daemon/session.bin` conditional deletion is handled strictly by the `runtime.lock`-holding Daemon
                // via `clearSessionTarget` — GUI NEVER deletes `session.bin` directly by path here (S2.21)!
                if targetState != "logged_out" {
                    session = nil
                    endAntiAppNapActivity()
                    state = LocalDeviceState()
                }
                return StopAllVerification(verified: true, stage: "cleanup_verified", error: nil)
            }
            if current.cleanupOutcome == "partial_unknown" && current.commandSeq == targetSeq {
                return StopAllVerification(
                    verified: false,
                    stage: "cleanup_partial_unknown",
                    error: "存在无法核实的后台进程，未标记为完全停止"
                )
            }
            if !lockActive && current.needsCleanupOnly && !spawnedCleanupPass {
                spawnedCleanupPass = true
                do {
                    // S3.55 / S3.62: Route offline stop cleanup through shared per-profile `ScopedCleanupCoordinator`
                    // with restricted `--cleanup-only`, checking BOTH `cleanup-spawn.json` AND `handoff-journal.json`!
                    let handoffLoc = try handoffBaseAndRelativePath()
                    let jURL = handoffLoc.baseDir.appendingPathComponent(handoffLoc.journalRelPath)
                    let remainingWait = max(1.0, deadline.timeIntervalSinceNow)
                    let outcome = try await ScopedCleanupCoordinator.run(
                        profileDir: profileDir,
                        handoffJournalURL: jURL,
                        handoffAllowedBaseDir: handoffLoc.baseDir,
                        waitTimeoutSeconds: remainingWait,
                        inspectRuntimeLock: {
                            let rec = try ledger.inspectRuntimeLockStrict()
                            return RecoveryLockInspection(active: rec.active, ownerPid: rec.ownerPid, ownerCreateTime: rec.ownerCreateTime)
                        },
                        isProcessExitedVerified: { pid, createTime in
                            Self.isProcessExitedVerified(pid: pid, expectedCreateTime: createTime)
                        },
                        terminateProcessVerified: { pid, createTime in
                            await Self.terminateProcessVerified(pid: pid, expectedCreateTime: createTime)
                        },
                        spawnCleanupDaemon: {
                            let pid = try self.spawnDaemonDetached(profileDir: profileDir, mode: .cleanupOnly)
                            return RecoverySpawnedDaemon(pid: pid, processCreateTime: Self.readProcessCreateTimePublic(pid: pid))
                        }
                    )
                    if case .blocked(let reason) = outcome {
                        return StopAllVerification(
                            verified: false,
                            stage: "cleanup_partial_unknown",
                            error: "存在未核实的受限仅清场子进程（\(reason)），已阻止重复启动"
                        )
                    }
                } catch let timeoutErr as ScopedCleanupTimeoutUnverifiedError {
                    return StopAllVerification(
                        verified: false,
                        stage: "cleanup_partial_unknown",
                        error: timeoutErr.message
                    )
                } catch let DaemonSpawnError.postLaunchBootstrapFailed(pid, _, message) {
                    return StopAllVerification(
                        verified: false,
                        stage: "cleanup_partial_unknown",
                        error: "启动受限仅清场（PID \(pid)）后引导失败：\(message)"
                    )
                } catch {
                    return StopAllVerification(
                        verified: false,
                        stage: "cleanup_partial_unknown",
                        error: "无法启动受限仅清场：\(CoreError.wrap(error).message)"
                    )
                }
            }
            try? await Task.sleep(for: .milliseconds(200))
        }
        return StopAllVerification(verified: false, stage: "stop_recorded", error: "等待后台清场超时，请稍后重试")
    }

    /// Checks whether a background Daemon currently holds `runtime.lock` or has unverified/corrupt state (S2.10).
    func hasActiveBackgroundDaemon() -> Bool {
        guard let profileDir = try? profileDirectory() else { return true }
        return ProfileControlLedger(profileDir: profileDir).hasActiveBackgroundDaemon()
    }

    /// Checks ALL profiles registered under this `.app` installation (Stage 2 unsafe-swap guard, S2.24 / R02).
    /// Fails closed (`true`) if the registry is corrupt/unreadable or ANY profile has an active lock,
    /// pending cleanup, corrupt ledger, or crashed `active`/`draining` ledger with persisted state.
    func hasAnyActiveBackgroundDaemonForInstall() -> Bool {
        let currentDir = try? profileDirectory()
        if isFixture {
            guard let currentDir else { return true }
            return ProfileControlLedger(profileDir: currentDir).hasActiveBackgroundDaemon()
        }
        let listed = InstallProfileRegistry.listProfilesStrict(fallback: currentDir)
        guard listed.ok else { return true }
        for dir in listed.profiles {
            if ProfileControlLedger(profileDir: dir).hasActiveBackgroundDaemon() {
                return true
            }
        }
        return false
    }

    // MARK: SMAppService.agent Login Autostart (Stage 3 / R12: canonical default profile ONLY)

    private func launchAgentService() -> (service: SMAppService?, status: LaunchAgentRegistrationStatus) {
        guard canManageLaunchAgent else { return (nil, .notRegistered) }
        guard let bundleID = Bundle.main.bundleIdentifier, !bundleID.isEmpty else { return (nil, .notFound) }
        let plistName = LaunchAgentPolicy.plistName(bundleIdentifier: bundleID)
        let plistURL = Bundle.main.bundleURL
            .appendingPathComponent("Contents/Library/LaunchAgents", isDirectory: true)
            .appendingPathComponent(plistName)
        guard FileManager.default.fileExists(atPath: plistURL.path) else {
            return (nil, .notFound)
        }
        let service = SMAppService.agent(plistName: plistName)
        let mapped: LaunchAgentRegistrationStatus
        switch service.status {
        case .enabled: mapped = .enabled
        case .requiresApproval: mapped = .requiresApproval
        case .notRegistered: mapped = .notRegistered
        case .notFound: mapped = .notFound
        @unknown default: mapped = .notRegistered
        }
        return (service, mapped)
    }

    func refreshLaunchAgentStatus() {
        guard canManageLaunchAgent else {
            if launchAgentStatus != .notRegistered { launchAgentStatus = .notRegistered }
            return
        }
        let (_, status) = launchAgentService()
        if status != launchAgentStatus { launchAgentStatus = status }
    }

    func enableLaunchAgent() throws {
        guard canManageLaunchAgent else {
            throw CoreError(kind: .unsupported, message: "仅默认配置支持登录时启动后台")
        }
        let (service, status) = launchAgentService()
        guard let service else {
            launchAgentStatus = status
            throw CoreError(kind: .unsupported, message: "未找到后台服务配置")
        }
        try service.register()
        refreshLaunchAgentStatus()
    }

    func disableLaunchAgent() throws {
        guard canManageLaunchAgent else {
            throw CoreError(kind: .unsupported, message: "仅默认配置支持登录时启动后台")
        }
        let (service, status) = launchAgentService()
        guard let service else {
            launchAgentStatus = status
            return
        }
        try service.unregister()
        refreshLaunchAgentStatus()
    }

    func openLoginItemsSettings() {
        guard canManageLaunchAgent else { return }
        SMAppService.openSystemSettingsLoginItems()
    }

    /// Headless launchd entry (`--daemon-agent --auto-relaunch`, Stage 3 / R12):
    /// - Refuses custom `--profile` and `--fixture` immediately.
    /// - Strictly honors `stopped_by_user` / `logged_out` / `revoked` (never revives stopped profiles).
    /// - Uses silent Keychain reads (never shows modal prompts while locked; waits up to 60s for unlock).
    private nonisolated static func headlessHandoffBaseDir() throws -> URL {
        let appSupport = try FileManager.default.url(
            for: .applicationSupportDirectory,
            in: .userDomainMask,
            appropriateFor: nil,
            create: false
        )
        return appSupport.appendingPathComponent("NexBot", isDirectory: true)
    }

    func runHeadlessDaemonAgentBoot() async -> Int32 {
        guard canManageLaunchAgent, let bundle else { return 0 }
        // S3.09 / S3.13: Strictly fail-closed headless handoff gate (initial entry check + atomic `handoff.lock` spawn).
        let (_, exitCode) = await HeadlessHandoffBootGate.run(
            resolveBaseDir: Self.headlessHandoffBaseDir,
            onAllowBoot: {
                await self.continueHeadlessDaemonAgentBoot(bundle: bundle)
            }
        )
        return exitCode
    }

    private func continueHeadlessDaemonAgentBoot(bundle: DaemonBundle) async -> Int32 {
        guard let profileDir = try? profileDirectory(createDevicesDir: false) else { return 0 }
        let ledger = ProfileControlLedger(profileDir: profileDir)
        do {
            let sessionBin = profileDir.appendingPathComponent("daemon/session.bin")
            guard FileManager.default.fileExists(atPath: sessionBin.path) else {
                return 0
            }
            try verifyBundleManifest(bundle)

            // Unified `handoff.lock`-protected reserve-before-spawn path used by BOTH direct boot AND post-screen-unlock boot
            // (`S3.13` / `S3.15` / `S3.19` / `S3.21`): persists durable non-terminal reservation BEFORE spawn, records child identity
            // immediately after spawn, verifies strict `(pid, createTime)` ownership of `runtime.lock`, and clears reservation ONLY on proof!
            let selfPid = Int(ProcessInfo.processInfo.processIdentifier)
            let selfCreateTime = Self.readProcessCreateTimePublic(pid: ProcessInfo.processInfo.processIdentifier)
            @MainActor
            func attemptLockedSpawn() async throws -> HeadlessLockedSpawnOutcome {
                try await HeadlessHandoffBootGate.runLockedSpawn(
                    resolveBaseDir: Self.headlessHandoffBaseDir,
                    profileDir: profileDir.path,
                    appBundlePath: Bundle.main.bundleURL.path,
                    coordinatorPid: selfPid,
                    coordinatorCreateTime: selfCreateTime,
                    isProfileStopDesired: {
                        try ledger.readDesiredStateStrict().isStopDesired
                    },
                    inspectRuntimeLock: {
                        let rec = try ledger.inspectRuntimeLockStrict()
                        return RecoveryLockInspection(active: rec.active, ownerPid: rec.ownerPid, ownerCreateTime: rec.ownerCreateTime)
                    },
                    spawnDaemon: {
                        let pid = try self.spawnDaemonDetached(profileDir: profileDir, mode: .autoRelaunch)
                        return RecoverySpawnedDaemon(pid: pid, processCreateTime: Self.readProcessCreateTimePublic(pid: pid))
                    },
                    isProcessExitedVerified: { pid, createTime in
                        Self.isProcessExitedVerified(pid: pid, expectedCreateTime: createTime)
                    },
                    terminateProcessVerified: { pid, createTime in
                        await Self.terminateProcessVerified(pid: pid, expectedCreateTime: createTime)
                    }
                )
            }

            func exitCode(for outcome: HeadlessLockedSpawnOutcome) -> Int32 {
                switch outcome {
                case .spawned, .skipped:
                    return 0
                case .blocked(let reason):
                    fputs("[nexbot-daemon-agent] blocked: \(reason)\n", stderr)
                    return 1
                }
            }

            do {
                return exitCode(for: try await attemptLockedSpawn())
            } catch MasterKeyError.keychainLocked {
                // `handoff.lock` has already been released by `runLockedSpawn`'s `defer` before waiting on unlock!
                let unlocked = await waitForScreenUnlock(timeoutSeconds: 60)
                guard unlocked else { return 0 }
                do {
                    return exitCode(for: try await attemptLockedSpawn())
                } catch {
                    fputs("[nexbot-daemon-agent] post-unlock spawn failed: \(CoreError.wrap(error).message)\n", stderr)
                    return 1
                }
            }
        } catch {
            return 0
        }
    }

    private func waitForScreenUnlock(timeoutSeconds: TimeInterval) async -> Bool {
        await withCheckedContinuation { (continuation: CheckedContinuation<Bool, Never>) in
            @MainActor
            final class UnlockWaiter {
                var finished = false
                var observer: NSObjectProtocol?
                let continuation: CheckedContinuation<Bool, Never>
                init(_ continuation: CheckedContinuation<Bool, Never>) { self.continuation = continuation }
                func finish(_ value: Bool) {
                    guard !finished else { return }
                    finished = true
                    if let obs = observer {
                        DistributedNotificationCenter.default().removeObserver(obs)
                        observer = nil
                    }
                    continuation.resume(returning: value)
                }
            }
            let waiter = UnlockWaiter(continuation)
            waiter.observer = DistributedNotificationCenter.default().addObserver(
                forName: Notification.Name("com.apple.screenIsUnlocked"),
                object: nil,
                queue: .main
            ) { _ in
                MainActor.assumeIsolated { waiter.finish(true) }
            }
            Task { @MainActor in
                try? await Task.sleep(for: .seconds(timeoutSeconds))
                waiter.finish(false)
            }
        }
    }

    // MARK: Stage 3 Standalone Update Coordinator Helpers (F03 / R08 / R09)

    struct HandoffProfileInspection: Sendable {
        let profileDir: URL
        let active: Bool
        let ownerPid: Int32?
        let ownerCreateTime: String?
        let initialCommandSeq: Int
        let desiredState: String
    }

    struct InstallHandoffInspection: Sendable {
        let canProceed: Bool
        let allIdle: Bool
        let profiles: [HandoffProfileInspection]
        let reason: String?
        let error: String?
    }

    /// Exposes strict install-wide profile enumeration for startup handoff crash recovery (`S3.07`).
    func listRegisteredProfilesForRecovery() -> RecoveryProfileRegistryResult {
        let currentDir = try? profileDirectory(createDevicesDir: false)
        if isFixture {
            guard let currentDir else {
                return RecoveryProfileRegistryResult(ok: false, profiles: [], error: "无法定位 Fixture 配置目录")
            }
            return RecoveryProfileRegistryResult(ok: true, profiles: [currentDir.path], error: nil)
        }
        let listed = InstallProfileRegistry.listProfilesStrict(fallback: currentDir)
        guard listed.ok else {
            return RecoveryProfileRegistryResult(
                ok: false,
                profiles: [],
                error: "无法核实所有安装配置目录，已阻止更新恢复"
            )
        }
        return RecoveryProfileRegistryResult(ok: true, profiles: listed.profiles.map(\.path), error: nil)
    }

    /// Strictly inspects ALL profiles registered under this `.app` installation (NEVER skips because GUI is closed, F03).
    func inspectInstallProfilesForHandoff() -> InstallHandoffInspection {
        let currentDir = try? profileDirectory(createDevicesDir: false)
        let profileURLs: [URL]
        if isFixture {
            guard let currentDir else {
                return InstallHandoffInspection(canProceed: false, allIdle: false, profiles: [], reason: "profile_dir_unavailable", error: "无法定位配置目录")
            }
            profileURLs = [currentDir]
        } else {
            let listed = InstallProfileRegistry.listProfilesStrict(fallback: currentDir)
            guard listed.ok else {
                return InstallHandoffInspection(
                    canProceed: false,
                    allIdle: false,
                    profiles: [],
                    reason: "install_registry_unverified",
                    error: "无法核实所有安装配置目录，已延后更新"
                )
            }
            profileURLs = listed.profiles
        }

        var inspected: [HandoffProfileInspection] = []
        for dir in profileURLs {
            let ledger = ProfileControlLedger(profileDir: dir)
            let lockInfo: (active: Bool, ownerPid: Int32?, ownerCreateTime: String?)
            let state: ProfileControlLedger.DesiredState
            do {
                lockInfo = try ledger.inspectRuntimeLockStrict()
                state = try ledger.readDesiredStateStrict()
            } catch {
                return InstallHandoffInspection(
                    canProceed: false,
                    allIdle: false,
                    profiles: inspected,
                    reason: "profile_state_corrupt",
                    error: "配置目录状态无法核实（\(dir.lastPathComponent)），已延后更新"
                )
            }
            if state.needsCleanupOnly
                || state.cleanupOutcome == "in_progress"
                || state.cleanupOutcome == "partial_unknown"
                || !state.unverifiedTargets.isEmpty
                || !state.pendingCleanup.isEmpty
            {
                return InstallHandoffInspection(
                    canProceed: false,
                    allIdle: false,
                    profiles: inspected,
                    reason: "profile_cleanup_pending",
                    error: "配置目录存在未完成或未核实的停止清场（\(dir.lastPathComponent)），已延后更新"
                )
            }
            // S3.100 / S3.103: Strictly inspect read-only `<profileDir>/cleanup-spawn.json` (ZERO nested `cleanup-spawn.lock`!)
            // so a PID-less pending or live independent cleanup child blocks forward/idle swap even when ledger & lock look clear!
            if let cleanupErr = UpdateHandoffLiveGate.checkProfileIndependentCleanupRecordReadOnly(
                profileDir: dir.path,
                isProcessExitedVerified: { pid, ct in
                    Self.isProcessExitedVerified(pid: pid, expectedCreateTime: ct)
                },
                context: "更新预检"
            ) {
                return InstallHandoffInspection(
                    canProceed: false,
                    allIdle: false,
                    profiles: inspected,
                    reason: "profile_cleanup_spawn_active",
                    error: cleanupErr
                )
            }
            if !lockInfo.active && (state.desiredState == "active" || state.desiredState == "draining") && ledger.hasPersistedProfileState() {
                return InstallHandoffInspection(
                    canProceed: false,
                    allIdle: false,
                    profiles: inspected,
                    reason: "profile_crashed_unverified",
                    error: "配置目录存在异常退出残留状态（\(dir.lastPathComponent)），已延后更新"
                )
            }
            inspected.append(HandoffProfileInspection(
                profileDir: dir,
                active: lockInfo.active,
                ownerPid: lockInfo.ownerPid,
                ownerCreateTime: lockInfo.ownerCreateTime,
                initialCommandSeq: state.commandSeq,
                desiredState: state.desiredState
            ))
        }
        return InstallHandoffInspection(
            canProceed: true,
            allIdle: inspected.allSatisfy { !$0.active },
            profiles: inspected,
            reason: nil,
            error: nil
        )
    }

    nonisolated static func isRuntimeLockActiveStrict(profileDir: URL) throws -> Bool {
        try ProfileControlLedger(profileDir: profileDir).isRuntimeLockActiveStrict()
    }

    nonisolated static func inspectRuntimeLockRecord(profileDir: URL) throws -> (active: Bool, ownerPid: Int32?, ownerCreateTime: String?) {
        try ProfileControlLedger(profileDir: profileDir).inspectRuntimeLockStrict()
    }

    nonisolated static func isProfileStopPreempted(profileDir: URL) throws -> Bool {
        try ProfileControlLedger(profileDir: profileDir).readDesiredStateStrict().isStopDesired
    }

    /// Strict full-ledger inspection of a profile during startup handoff recovery & live gates (`S3.10` / `S3.24`).
    nonisolated static func inspectProfileLedgerForRecovery(profileDir: URL) throws -> RecoveryProfileLedgerState {
        let ledger = ProfileControlLedger(profileDir: profileDir)
        let lockInfo = try ledger.inspectRuntimeLockStrict()
        let state = try ledger.readDesiredStateStrict()
        let activeResidual = !lockInfo.active
            && (state.desiredState == "active" || state.desiredState == "draining")
            && ledger.hasPersistedProfileState()
        return RecoveryProfileLedgerState(
            desiredState: state.desiredState,
            isStopDesired: state.isStopDesired,
            needsCleanupOnly: state.needsCleanupOnly,
            cleanupOutcome: state.cleanupOutcome,
            hasUnverifiedTargets: !state.unverifiedTargets.isEmpty || !state.pendingCleanup.isEmpty,
            hasPersistedActiveResidual: activeResidual,
            commandSeq: state.commandSeq,
            cleanupCompletedSeq: state.cleanupCompletedSeq
        )
    }

    @discardableResult
    nonisolated static func verifyAppBundleExecutorManifest(
        appURL: URL,
        manifestURL: URL? = nil,
        expectedRootDigest: String? = nil,
        isFixture: Bool = false
    ) throws -> String {
        let execDir = appURL.appendingPathComponent("Contents/Resources/Executor", isDirectory: true)
        let effectiveManifest = manifestURL ?? execDir.appendingPathComponent("runtime-manifest.json")
        if isFixture && !FileManager.default.fileExists(atPath: effectiveManifest.path) {
            return expectedRootDigest ?? String(repeating: "0", count: 64)
        }
        return try DaemonRuntimeManifestVerifier.verify(
            runtimeDir: execDir,
            manifestURL: effectiveManifest,
            requiredFiles: [
                "node",
                "client-executor/client-node/desktop-daemon.js",
                "client-executor/client-node/node-schema.sql",
                "client-executor/mac-helper/mac-activity.node",
                "client-executor/mac-helper/nexbot-mac-helper",
            ],
            expectedRootDigest: expectedRootDigest
        )
    }

    nonisolated static func readProcessCreateTimePublic(pid: Int32) -> String? {
        ProfileControlLedger.readProcessCreateTimePublic(pid: pid)
    }

    nonisolated static func isProcessExitedVerified(pid: Int32, expectedCreateTime: String?) -> Bool {
        ProfileControlLedger.isProcessExitedVerified(pid: pid, expectedCreateTime: expectedCreateTime)
    }

    /// Terminates a candidate process strictly by verified `(pid, processCreateTime)` (prevents PID-reuse mis-kill, F03 / S3.29).
    nonisolated static func terminateProcessVerified(pid: Int32, expectedCreateTime: String?) async -> Bool {
        guard pid > 1 else { return false }
        if isProcessExitedVerified(pid: pid, expectedCreateTime: expectedCreateTime) {
            return true
        }
        guard let expectedCreateTime, !expectedCreateTime.isEmpty else {
            return false
        }
        guard let liveStart = readProcessCreateTimePublic(pid: pid),
              ProfileControlLedger.sameStartTimePublic(expectedCreateTime, liveStart) == true
        else {
            return isProcessExitedVerified(pid: pid, expectedCreateTime: expectedCreateTime)
        }
        _ = kill(pid, SIGTERM)
        let softDeadline = Date().addingTimeInterval(3.0)
        while Date() < softDeadline {
            if isProcessExitedVerified(pid: pid, expectedCreateTime: expectedCreateTime) { return true }
            try? await Task.sleep(for: .milliseconds(100))
        }
        // Re-verify process start time immediately before SIGKILL!
        guard let liveBeforeKill = readProcessCreateTimePublic(pid: pid),
              ProfileControlLedger.sameStartTimePublic(expectedCreateTime, liveBeforeKill) == true
        else {
            return isProcessExitedVerified(pid: pid, expectedCreateTime: expectedCreateTime)
        }
        _ = kill(pid, SIGKILL)
        let hardDeadline = Date().addingTimeInterval(3.0)
        while Date() < hardDeadline {
            if isProcessExitedVerified(pid: pid, expectedCreateTime: expectedCreateTime) { return true }
            try? await Task.sleep(for: .milliseconds(100))
        }
        return isProcessExitedVerified(pid: pid, expectedCreateTime: expectedCreateTime)
    }

    /// Connects an authenticated `update_coordinator` IPC session to a profile's Daemon socket.
    func connectCoordinatorIpc(
        profileDir: URL,
        appBundleURL: URL,
        expectedPeerPid: Int32? = nil,
        expectedPeerCreateTime: String? = nil,
        wrapPreSendErrors: Bool = false
    ) async throws -> CoordinatorIpcSession {
        let execDir = appBundleURL.appendingPathComponent("Contents/Resources/Executor", isDirectory: true)
        let expectedNode = execDir.appendingPathComponent("node").resolvingSymlinksInPath().standardizedFileURL.path
        let socketPath: String
        let selfTeamID = Self.currentBundleTeamID()
        let requireSig: Bool
        do {
            socketPath = try DaemonPathSecurity.resolveSafeUnixSocketPath(profileDir: profileDir)
            requireSig = try Self.requireProductionCodeSignature(isFixture: isFixture)
        } catch {
            if wrapPreSendErrors {
                throw CancelDrainingPreSendError.connectFailed(CoreError.wrap(error).message)
            }
            throw error
        }
        return try await CoordinatorIpcSession.connect(
            socketPath: socketPath,
            expectedServerExecutable: isFixture ? nil : expectedNode,
            expectedServerTeamID: isFixture ? nil : selfTeamID,
            requireCodeSignature: requireSig,
            expectedPeerPid: expectedPeerPid,
            expectedPeerCreateTime: expectedPeerCreateTime,
            wrapPreSendErrors: wrapPreSendErrors
        )
    }

    /// Same-session peer-identity-bound `cancel_draining` (`S3.151` / `S3.152`):
    /// Verifies the connected Unix socket peer's live `(LOCAL_PEERPID, processCreateTime)` matches
    /// `(expectedPid, expectedCreateTime)` on the EXACT session BEFORE writing any `cancel_draining` bytes!
    /// Throws `CancelDrainingPreSendError` on any proven pre-send failure (connect, role narrowing, or peer mismatch),
    /// and throws regular network/protocol errors only after `cancel_draining` has been dispatched on the verified socket.
    func cancelDrainingVerified(
        profileDir: URL,
        appBundleURL: URL,
        expectedPid: Int?,
        expectedCreateTime: String?
    ) async throws -> Bool {
        guard let expPid = expectedPid,
              let expPid32 = UpdateHandoffJournal.checkedPid32(expPid),
              let expCT = expectedCreateTime?.trimmingCharacters(in: .whitespacesAndNewlines),
              !expCT.isEmpty
        else {
            throw CancelDrainingPreSendError.peerIdentityMismatch(
                expectedPid: expectedPid,
                actualPid: nil,
                detail: "发送 cancel_draining 前缺少有效的预期原进程身份（PID/创建时间），已拒绝连接写入"
            )
        }
        let session = try await connectCoordinatorIpc(
            profileDir: profileDir,
            appBundleURL: appBundleURL,
            expectedPeerPid: expPid32,
            expectedPeerCreateTime: expCT,
            wrapPreSendErrors: true
        )
        defer { session.close() }
        // Re-verify live peer identity on the exact connected socket immediately BEFORE dispatching `cancel_draining`.
        let livePeerPid = session.serverPID
        let livePeerCT = Self.readProcessCreateTimePublic(pid: livePeerPid)
        guard livePeerPid == expPid32,
              ProfileControlLedger.sameStartTimePublic(expCT, livePeerCT) == true
        else {
            throw CancelDrainingPreSendError.peerIdentityMismatch(
                expectedPid: expPid,
                actualPid: livePeerPid,
                detail: "写入 cancel_draining 前复核同会话对端身份不匹配（预期 PID \(expPid32)，实际 PID \(livePeerPid)），零字节写出"
            )
        }
        let res = try await session.cancelDraining()
        return res["ok"]?.boolValue == true
    }

    /// Launches a candidate, rolled-back previous, or restricted `--cleanup-only` Daemon for `profileDir` from `appBundleURL`,
    /// after verifying `trustedManifestURL` & `expectedRootDigest` and reading that exact profile's silent Keychain master key (F03 / R12 / S3.46).
    func spawnDaemonForHandoff(
        profileDir: URL,
        appBundleURL: URL,
        trustedManifestURL: URL,
        expectedRootDigest: String,
        cleanupOnly: Bool = false
    ) throws -> (pid: Int32, processCreateTime: String?) {
        _ = try Self.verifyAppBundleExecutorManifest(
            appURL: appBundleURL,
            manifestURL: trustedManifestURL,
            expectedRootDigest: expectedRootDigest,
            isFixture: isFixture
        )
        let execDir = appBundleURL.appendingPathComponent("Contents/Resources/Executor", isDirectory: true)
        let nodeURL = execDir.appendingPathComponent("node")
        let daemonScript = execDir.appendingPathComponent("client-executor/client-node/desktop-daemon.js")
        guard FileManager.default.isExecutableFile(atPath: nodeURL.path),
              FileManager.default.fileExists(atPath: daemonScript.path)
        else {
            throw CoreError(kind: .unsupported, message: "更新包缺少后台执行器文件")
        }

        let targetProfileName = isFixture
            ? profile
            : (LaunchOptions.normalizeProfileName(profileDir.lastPathComponent) ?? profileDir.lastPathComponent)
        let key = try masterKeySilent(profileDir: profileDir, profileNameOverride: targetProfileName)
        let socketPath = try DaemonPathSecurity.resolveSafeUnixSocketPath(profileDir: profileDir)
        let source = ProcessInfo.processInfo.environment
        var environment = ["PATH", "HOME", "TMPDIR", "SHELL", "USER", "LOGNAME", "LANG"].reduce(into: [String: String]()) {
            if let v = source[$1] { $0[$1] = v }
        }
        let info = NSDictionary(contentsOf: appBundleURL.appendingPathComponent("Contents/Info.plist"))
        let bundleID = (info?["CFBundleIdentifier"] as? String) ?? Bundle.main.bundleIdentifier
        let appVersion = (info?["CFBundleShortVersionString"] as? String) ?? (Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String)
        if let bundleID, !bundleID.isEmpty {
            environment["CUA_DRIVER_HOST_BUNDLE_ID"] = bundleID
        }
        if isFixture {
            environment["NEXBOT_FIXTURE"] = "1"
        }

        let requireSig = try Self.requireProductionCodeSignature(isFixture: isFixture)
        let resolvedMachineId: String?
        if isFixture {
            let machineId = ephemeralFixtureMachineId ?? UUID().uuidString
            ephemeralFixtureMachineId = machineId
            resolvedMachineId = machineId
        } else {
            resolvedMachineId = try? KeychainCredentialStore(profile: targetProfileName).clientInstanceId()
        }
        let appExe = appBundleURL.appendingPathComponent("Contents/MacOS/NexBot").resolvingSymlinksInPath().standardizedFileURL.path
        // S3.46: Build launch arguments via shared `DaemonLaunchArgumentsBuilder` so `--cleanup-only` NEVER passes `--auto-relaunch`!
        let args = DaemonLaunchArgumentsBuilder.buildHandoffArguments(
            daemonScriptPath: daemonScript.path,
            profileDirPath: profileDir.path,
            profileName: targetProfileName,
            socketPath: socketPath,
            mode: cleanupOnly ? .cleanupOnly : .autoRelaunch,
            appVersion: appVersion,
            bundleID: bundleID,
            teamID: Self.currentBundleTeamID(),
            requireCodeSignature: requireSig,
            isFixture: isFixture,
            machineId: resolvedMachineId,
            appExecutablePath: appExe,
            currentGuiExecutablePath: Bundle.main.executablePath
        )

        var payload = try JSONSerialization.data(withJSONObject: [
            "op": "key",
            "key": key.base64EncodedString(),
        ])
        payload.append(0x0A)

        let stdinPipe = Pipe()
        let proc = Process()
        proc.executableURL = nodeURL
        proc.arguments = args
        proc.currentDirectoryURL = FileManager.default.temporaryDirectory
        proc.environment = environment
        proc.qualityOfService = .userInitiated
        proc.standardInput = stdinPipe
        proc.standardOutput = FileHandle.nullDevice
        proc.standardError = FileHandle.standardError
        try proc.run()

        // Process is now created by OS (`S3.32` / `S3.45`): never throw after `proc.run()` so the caller always receives `(pid, createTime)`.
        try? stdinPipe.fileHandleForWriting.write(contentsOf: payload)
        try? stdinPipe.fileHandleForWriting.close()
        let pid = proc.processIdentifier
        let createTime = Self.readProcessCreateTimePublic(pid: pid)
        return (pid: pid, processCreateTime: createTime)
    }

    /// Scoped cleanup-only cold-start recovery (`S3.40` / `S3.46` / `S3.61` / `S3.62`): runs ONLY when `runtime.lock`
    /// is confirmed free and `desired-state.json` is stopped with pending/unverified cleanup.
    /// Routes through shared per-profile `ScopedCleanupCoordinator` (`<profileDir>/cleanup-spawn.lock` + `cleanup-spawn.json`),
    /// persists `(pid, createTime)` synchronously via `onSpawned` BEFORE starting the 15s async wait (`S3.61`), and
    /// checks `handoff-journal.json` when invoked outside startup recovery (`checkHandoffJournal == true`, `S3.62`).
    func runScopedCleanupOnly(
        profileDir: URL,
        appBundleURL: URL,
        timeoutSeconds: TimeInterval = 15,
        checkHandoffJournal: Bool = true,
        reservationId: String? = nil,
        onSpawned: (@MainActor (_ pid: Int32, _ createTime: String?) throws -> Void)? = nil,
        onSpawnedWithReservation: (@MainActor (_ reservationId: String, _ pid: Int32, _ createTime: String?) throws -> Void)? = nil
    ) async throws {
        let ledger = ProfileControlLedger(profileDir: profileDir)
        let lockBefore = try ledger.inspectRuntimeLockStrict()
        guard !lockBefore.active else {
            throw CoreError(kind: .unsupported, message: "配置目录运行锁仍被占用，跳过仅清场恢复")
        }
        let stateBefore = try ledger.readDesiredStateStrict()
        let hasPendingCleanup = stateBefore.needsCleanupOnly
            || stateBefore.cleanupOutcome == "in_progress"
            || stateBefore.cleanupOutcome == "partial_unknown"
            || !stateBefore.unverifiedTargets.isEmpty
            || !stateBefore.pendingCleanup.isEmpty
        guard stateBefore.isStopDesired && hasPendingCleanup else { return }

        let manifestURL = appBundleURL.appendingPathComponent("Contents/Resources/Executor/runtime-manifest.json")
        let digest = try Self.verifyAppBundleExecutorManifest(
            appURL: appBundleURL,
            manifestURL: manifestURL,
            expectedRootDigest: nil,
            isFixture: isFixture
        )

        // S3.111: ALWAYS resolve install handoff base dir for `handoff.lock -> cleanup-spawn.lock` serialization
        // during the brief reservation-publish window, even when `checkHandoffJournal == false`!
        let handoffLoc = try handoffBaseAndRelativePath()
        let handoffJournalURL: URL? = checkHandoffJournal
            ? handoffLoc.baseDir.appendingPathComponent(handoffLoc.journalRelPath)
            : nil
        let handoffAllowedBaseDir: URL? = checkHandoffJournal ? handoffLoc.baseDir : nil

        let outcome = try await ScopedCleanupCoordinator.run(
            profileDir: profileDir,
            handoffJournalURL: handoffJournalURL,
            handoffAllowedBaseDir: handoffAllowedBaseDir,
            handoffLockBaseDir: handoffLoc.baseDir,
            reservationId: reservationId ?? UUID().uuidString.lowercased(),
            waitTimeoutSeconds: max(1.0, timeoutSeconds),
            inspectRuntimeLock: {
                let rec = try ledger.inspectRuntimeLockStrict()
                return RecoveryLockInspection(active: rec.active, ownerPid: rec.ownerPid, ownerCreateTime: rec.ownerCreateTime)
            },
            isProcessExitedVerified: { pid, createTime in
                Self.isProcessExitedVerified(pid: pid, expectedCreateTime: createTime)
            },
            terminateProcessVerified: { pid, createTime in
                await Self.terminateProcessVerified(pid: pid, expectedCreateTime: createTime)
            },
            onSpawned: onSpawned,
            onSpawnedWithReservation: onSpawnedWithReservation,
            spawnCleanupDaemon: {
                let launched = try self.spawnDaemonForHandoff(
                    profileDir: profileDir,
                    appBundleURL: appBundleURL,
                    trustedManifestURL: manifestURL,
                    expectedRootDigest: digest,
                    cleanupOnly: true
                )
                return RecoverySpawnedDaemon(pid: launched.pid, processCreateTime: launched.processCreateTime)
            }
        )
        switch outcome {
        case .completed:
            return
        case .alreadyActive:
            throw CoreError(kind: .unsupported, message: "配置目录运行锁仍被占用，跳过仅清场恢复")
        case .blocked(let reason):
            throw CoreError(kind: .unsupported, message: "受限仅清场已阻止重复启动：\(reason)")
        }
    }

    /// True if either GUI has an active login or a background Daemon is active for this profile.
    func hasActiveSessionOrBackgroundDaemon() -> Bool {
        session != nil || hasActiveBackgroundDaemon()
    }

    /// Legacy shutdown entry point (only called by explicit debug/stop paths, NEVER by `AppUpdater`).
    func shutdown() async {
        _ = await stopAllAndVerify(timeout: 15, clearSession: false)
    }

    func setAgentSessions(enabled: Bool) async throws {
        guard session != nil else { throw CoreError(kind: .unsupported, message: "请等待此电脑完成登录") }
        let reply = try await callRaw("set_cli_agents", params: ["enabled": enabled], timeout: 60)
        apply(reply)
    }

    func setComputer(enabled: Bool) async throws {
        guard session != nil else { throw CoreError(kind: .unsupported, message: "请等待此电脑完成登录") }
        let reply = try await callRaw("set_computer", params: ["enabled": enabled], timeout: 60)
        apply(reply)
    }

    /// Reads current macOS TCC permissions; prefers the Daemon's in-executor self-check when available (§4.2).
    func refreshPermissions(trackUpgrade: Bool = true) {
        let guiCheck = MacComputerPermissions(
            accessibility: AXIsProcessTrusted(),
            screenRecording: CGPreflightScreenCaptureAccess(),
            checkedInExecutor: false
        )
        let effective: MacComputerPermissions
        if let execTcc = state.tcc, execTcc.checkedInExecutor {
            effective = execTcc
            if trackUpgrade,
               (!execTcc.accessibility && guiCheck.accessibility) || (!execTcc.screenRecording && guiCheck.screenRecording) {
                permissionsNeedRestart = true
            }
        } else {
            effective = guiCheck
            if trackUpgrade, isRunning,
               (!permissions.accessibility && guiCheck.accessibility) || (!permissions.screenRecording && guiCheck.screenRecording) {
                permissionsNeedRestart = true
            }
        }
        if effective != permissions { permissions = effective }
    }

    func requestComputerPermissions() {
        refreshPermissions(trackUpgrade: false)
        if !permissions.accessibility {
            let options = ["AXTrustedCheckOptionPrompt": true] as CFDictionary
            _ = AXIsProcessTrustedWithOptions(options)
        }
        if !permissions.screenRecording {
            _ = CGRequestScreenCaptureAccess()
        }
        refreshPermissions()
    }

    func openPrivacySettings(_ anchor: String) {
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(anchor)") {
            NSWorkspace.shared.open(url)
        }
    }

    /// Explicitly stops and restarts the background Daemon so newly granted TCC permissions take effect.
    func restartExecutor() async {
        guard let current = session else { return }
        permissionsNeedRestart = false
        let stopRes = await stopAllAndVerify(timeout: 20, clearSession: false)
        if !stopRes.verified {
            state.status = stopRes.error ?? "未能重启后台执行器"
            return
        }
        await start(credential: current, isNewLogin: false)
        refreshPermissions(trackUpgrade: false)
    }

    func reconcile(_ call: UnknownCall) async throws {
        guard session != nil else { throw CoreError(kind: .unsupported, message: "此电脑未连接") }
        let reply = try await callRaw("reconcile", params: ["callId": call.callID, "version": call.version], timeout: 30)
        apply(reply)
    }

    #if DEBUG
    func debugKillHost() {
        if let pid = lastDaemonPID, pid > 1 { kill(pid, SIGKILL) }
    }
    #endif

    // MARK: Following the app model (S2.01: NEVER infer stop from launching/resuming/network failure!)

    func attach(_ model: AppModel) {
        observedModel = model
        guard attached == nil else { return }
        attached = Task { @MainActor [weak self] in
            let (stream, wake) = AsyncStream<Void>.makeStream(bufferingPolicy: .bufferingNewest(1))
            @MainActor func arm() {
                withObservationTracking {
                    _ = model.credential; _ = model.phase; _ = model.workspace
                } onChange: {
                    wake.yield()
                }
            }
            arm(); wake.yield()
            for await _ in stream {
                arm()
                await self?.follow(model)
            }
        }
    }

    private func follow(_ model: AppModel) async {
        guard !guiDetached else { return }
        // Only start/sync when model is actually `.connected` with a credential.
        // Launching, resuming, network errors, and observation changes MUST NEVER stop the background Daemon (S2.01)!
        guard model.phase == .connected, let credential = model.credential else { return }
        if let current = session,
           current.sessionId == credential.sessionId,
           current.origin == credential.origin,
           current.coreId == credential.coreId {
            guard current.token != credential.token || current.expiresAt != credential.expiresAt else { return }
            if credential.version < lastAuthoritativeVersion { return }
            await connectAndPushSession(credential, interactive: true, isNewLogin: false, autoRelaunch: false)
            return
        }
        // Use explicit interactive login flag (NEVER infer new login from legacy Keychain creds lacking `loginGeneration`, S2.24)!
        let isNewLogin = model.lastLoginWasInteractive || (session != nil && session?.sameIdentity(as: credential) == false)
        await start(credential: credential, isNewLogin: isNewLogin)
    }

    // MARK: Screen unlock & Keychain retry (P1-03 / S2.20)

    private func installScreenUnlockObserver() {
        unlockObserver = DistributedNotificationCenter.default().addObserver(
            forName: NSNotification.Name("com.apple.screenIsUnlocked"),
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self, !self.guiDetached else { return }
                await self.observedModel?.retryAfterKeychainUnlock()
                if self.waitingForKeychainUnlock, let current = self.session {
                    self.waitingForKeychainUnlock = false
                    await self.connectAndPushSession(current, interactive: false, isNewLogin: false, autoRelaunch: false)
                }
            }
        }
    }

    private func beginAntiAppNapActivity() {
        guard !isFixture, antiAppNapActivity == nil else { return }
        antiAppNapActivity = ProcessInfo.processInfo.beginActivity(
            options: [.userInitiatedAllowingIdleSystemSleep, .suddenTerminationDisabled, .automaticTerminationDisabled],
            reason: "NexBot local device daemon IPC active"
        )
    }

    private func endAntiAppNapActivity() {
        guard let token = antiAppNapActivity else { return }
        antiAppNapActivity = nil
        ProcessInfo.processInfo.endActivity(token)
    }

    // MARK: Conditional self-revoke (F02 / S2.19)

    private func sendConditionalSelfRevoke(session ended: StoredCredential, deviceID: String, credentialID: String) async -> Bool {
        guard !deviceID.isEmpty, !credentialID.isEmpty, let url = URL(string: ended.origin + "/api/devices/revoke") else { return false }
        var request = URLRequest(url: url, timeoutInterval: 15)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue("Bearer \(ended.token)", forHTTPHeaderField: "Authorization")
        request.httpBody = try? JSONSerialization.data(withJSONObject: [
            "id": deviceID,
            "selfRevoke": true,
            "expectedCredentialId": credentialID,
        ])
        do {
            let (data, response) = try await Self.revokeSession.data(for: request)
            guard let http = response as? HTTPURLResponse, (200..<300).contains(http.statusCode) else { return false }
            guard let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return false }
            if obj["revoked"] as? Bool == true { return true }
            let reason = obj["reason"] as? String ?? ""
            return reason == "already_revoked" || reason == "credential_mismatch"
        } catch {
            return false
        }
    }

    private func recordPendingRevoke(
        profileDir: URL,
        origin: String,
        coreId: String,
        sessionId: String,
        loginGeneration: Int,
        deviceID: String,
        credentialID: String
    ) async -> Bool {
        let ledger = ProfileControlLedger(profileDir: profileDir)
        let daemonDir = profileDir.appendingPathComponent("daemon", isDirectory: true)
        let file = daemonDir.appendingPathComponent("pending-revokes.json")
        // Serialize under shared `control.lock` (same lock as Node Daemon), NEVER truncate, and NEVER overwrite
        // an existing unreadable/corrupt file (initialize `[]` ONLY on `ENOENT`, S2.19 / R5.01)!
        do {
            try await ledger.withControlLockAsync {
                var list: [[String: Any]] = []
                var st = stat()
                if lstat(file.path, &st) == 0 {
                    guard (st.st_mode & S_IFMT) == S_IFREG else {
                        throw CoreError(kind: .unsupported, message: "待撤销记录文件类型异常")
                    }
                    let raw = try Data(contentsOf: file)
                    guard let parsed = try JSONSerialization.jsonObject(with: raw) as? [[String: Any]] else {
                        throw CoreError(kind: .unsupported, message: "待撤销记录文件格式无效")
                    }
                    list = parsed
                } else if errno != ENOENT {
                    throw CoreError(kind: .unsupported, message: "无法检查待撤销记录文件 (\(errno))")
                }
                let exists = list.contains {
                    ($0["origin"] as? String) == origin &&
                    ($0["deviceId"] as? String) == deviceID &&
                    ($0["expectedCredentialId"] as? String) == credentialID
                }
                if !exists {
                    list.append([
                        "origin": origin,
                        "coreId": coreId,
                        "sessionId": sessionId,
                        "loginGeneration": loginGeneration,
                        "deviceId": deviceID,
                        "expectedCredentialId": credentialID,
                        "recordedAt": Int(Date().timeIntervalSince1970 * 1000),
                    ])
                }
                let encoded = try JSONSerialization.data(withJSONObject: list, options: [.prettyPrinted])
                try FileManager.default.createDirectory(at: daemonDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
                try encoded.write(to: file, options: .atomic)
            }
            return true
        } catch {
            return false
        }
    }

    private nonisolated static func pendingRevokeKey(_ entry: [String: Any]) -> String {
        let o = entry["origin"] as? String ?? ""
        let d = entry["deviceId"] as? String ?? ""
        let c = entry["expectedCredentialId"] as? String ?? ""
        return "\(o)\0\(d)\0\(c)"
    }

    private func flushPendingRevokes(profileDir: URL, session ended: StoredCredential) async -> [String] {
        let file = profileDir.appendingPathComponent("daemon/pending-revokes.json")
        var initStat = stat()
        if lstat(file.path, &initStat) != 0 {
            return errno == ENOENT ? [] : ["unreadable-pending-revokes"]
        }
        guard (initStat.st_mode & S_IFMT) == S_IFREG else {
            return ["unreadable-pending-revokes"]
        }
        guard let raw = try? Data(contentsOf: file),
              let snapshot = try? JSONSerialization.jsonObject(with: raw) as? [[String: Any]]
        else { return ["unreadable-pending-revokes"] }
        if snapshot.isEmpty { return [] }
        var settledKeys = Set<String>()
        var failedForOrigin: [String] = []
        for entry in snapshot {
            let origin = entry["origin"] as? String ?? ""
            let entryCoreId = entry["coreId"] as? String ?? ""
            let devID = entry["deviceId"] as? String ?? ""
            let credID = entry["expectedCredentialId"] as? String ?? ""
            if origin != ended.origin { continue }
            if !entryCoreId.isEmpty && entryCoreId != ended.coreId { continue }
            if devID.isEmpty || credID.isEmpty {
                if !devID.isEmpty && !failedForOrigin.contains(devID) { failedForOrigin.append(devID) }
                continue
            }
            let ok = await sendConditionalSelfRevoke(session: ended, deviceID: devID, credentialID: credID)
            if ok {
                settledKeys.insert(Self.pendingRevokeKey(entry))
            } else if !failedForOrigin.contains(devID) {
                failedForOrigin.append(devID)
            }
        }
        // Merge deletions & inspect ALL remaining same-account entries strictly under shared `control.lock`
        // so concurrent Node/Swift appends during the network wait are NEVER clobbered or overlooked (R5.01)!
        // CRITICAL: If re-reading or parsing fails inside the lock, NEVER fall back to `[]` or delete the file!
        let ledger = ProfileControlLedger(profileDir: profileDir)
        let settledCopy = settledKeys
        let targetOrigin = ended.origin
        let targetCoreId = ended.coreId
        do {
            let remainingSameAccount: [String] = try await ledger.withControlLockAsync {
                var st = stat()
                if lstat(file.path, &st) != 0 {
                    if errno == ENOENT { return [] }
                    throw CoreError(kind: .unsupported, message: "无法重读待撤销记录文件 (\(errno))")
                }
                guard (st.st_mode & S_IFMT) == S_IFREG else {
                    throw CoreError(kind: .unsupported, message: "待撤销记录文件类型异常")
                }
                let fresh = try Data(contentsOf: file)
                guard let latest = try JSONSerialization.jsonObject(with: fresh) as? [[String: Any]] else {
                    throw CoreError(kind: .unsupported, message: "待撤销记录文件解析失败")
                }
                let remaining: [[String: Any]]
                if !settledCopy.isEmpty {
                    remaining = latest.filter { !settledCopy.contains(Self.pendingRevokeKey($0)) }
                    if remaining.isEmpty {
                        try FileManager.default.removeItem(at: file)
                    } else {
                        let encoded = try JSONSerialization.data(withJSONObject: remaining, options: [.prettyPrinted])
                        try encoded.write(to: file, options: .atomic)
                    }
                } else {
                    remaining = latest
                }
                var unresolved: [String] = []
                for entry in remaining {
                    let o = entry["origin"] as? String ?? ""
                    let c = entry["coreId"] as? String ?? ""
                    if o == targetOrigin && (c.isEmpty || c == targetCoreId) {
                        let devID = entry["deviceId"] as? String ?? ""
                        let id = devID.isEmpty ? "pending-revoke" : devID
                        if !unresolved.contains(id) { unresolved.append(id) }
                    }
                }
                return unresolved
            }
            for id in remainingSameAccount where !failedForOrigin.contains(id) {
                failedForOrigin.append(id)
            }
        } catch {
            if !failedForOrigin.contains("pending-revokes-merge-failed") {
                failedForOrigin.append("pending-revokes-merge-failed")
            }
        }
        return failedForOrigin
    }

    private static let revokeSession: URLSession = {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.httpShouldSetCookies = false
        return URLSession(configuration: configuration, delegate: NoRedirects(), delegateQueue: nil)
    }()

    private final class NoRedirects: NSObject, URLSessionTaskDelegate {
        func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                        newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) { completionHandler(nil) }
    }

    // MARK: Bundle, Paths & Silent Keychain (P1-03 / S2.20 / S2.27 / R11)

    private struct DaemonBundle {
        let node: URL
        let daemonScript: URL
        let directory: URL
        let manifestURL: URL
    }

    private var bundle: DaemonBundle? {
        guard let root = Bundle.main.resourceURL?.appendingPathComponent("Executor") else { return nil }
        let node = root.appendingPathComponent("node")
        let daemonScript = root.appendingPathComponent("client-executor/client-node/desktop-daemon.js")
        let manifestURL = root.appendingPathComponent("runtime-manifest.json")
        let fm = FileManager.default
        guard fm.isExecutableFile(atPath: node.path), fm.fileExists(atPath: daemonScript.path) else { return nil }
        return DaemonBundle(node: node, daemonScript: daemonScript, directory: root, manifestURL: manifestURL)
    }

    /// Verifies EVERY file in the bundle-anchored `runtime-manifest.json` (fail-closed if missing in non-fixture builds, S2.27).
    @discardableResult
    private func verifyBundleManifest(_ bundle: DaemonBundle) throws -> String {
        if isFixture && !FileManager.default.fileExists(atPath: bundle.manifestURL.path) {
            return String(repeating: "0", count: 64)
        }
        return try DaemonRuntimeManifestVerifier.verify(
            runtimeDir: bundle.directory,
            manifestURL: bundle.manifestURL,
            requiredFiles: [
                "node",
                "client-executor/client-node/desktop-daemon.js",
                "client-executor/client-node/node-schema.sql",
                "client-executor/mac-helper/mac-activity.node",
                "client-executor/mac-helper/nexbot-mac-helper",
            ]
        )
    }

    /// `~/Library/Application Support/NexBot/<profile>` (production) or `<tmpdir>/nexbot-fixture/<profile>-<runID>` (fixture), mode 0700.
    private func profileDirectory(createDevicesDir: Bool = true) throws -> URL {
        let fm = FileManager.default
        let base = try fm.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
        let prodRoot = base.appendingPathComponent("NexBot", isDirectory: true).resolvingSymlinksInPath().standardizedFileURL
        if isFixture {
            let safeProfile = try launchOptions.validatedFixtureProfile()
            let tmpRoot = fm.temporaryDirectory.resolvingSymlinksInPath().standardizedFileURL
            let root = tmpRoot.appendingPathComponent("nexbot-fixture", isDirectory: true)
            let account = root.appendingPathComponent("\(safeProfile)-\(fixtureRunID)", isDirectory: true)
            let devices = account.appendingPathComponent("devices", isDirectory: true)
            let resolvedAccount = account.resolvingSymlinksInPath().standardizedFileURL
            guard resolvedAccount.path.hasPrefix(tmpRoot.path + "/"),
                  !resolvedAccount.path.hasPrefix(prodRoot.path)
            else {
                throw CoreError(kind: .unsupported, message: "Fixture directory must stay inside temporaryDirectory and never overlap production NexBot storage")
            }
            let urls = createDevicesDir ? [root, account, devices] : [root, account]
            for url in urls {
                try fm.createDirectory(at: url, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
                try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: url.path)
            }
            return account
        }
        // R12: validate custom `--profile` strictly; NEVER fall back an invalid custom profile to `"default"`.
        let safeProfile = try launchOptions.validatedProfile()
        let account = prodRoot.appendingPathComponent(safeProfile, isDirectory: true)
        let devices = account.appendingPathComponent("devices", isDirectory: true)
        let urls = createDevicesDir ? [prodRoot, account, devices] : [prodRoot, account]
        for url in urls {
            try fm.createDirectory(at: url, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: url.path)
        }
        return account
    }

    /// Fail-closed check for existing `device-secrets.db`: if directory enumeration fails, returns `true` so
    /// we NEVER generate a replacement master key over an existing database (S2.20).
    private func hasExistingSecretsDatabase(profileDir: URL) -> Bool {
        let devicesDir = profileDir.appendingPathComponent("devices", isDirectory: true)
        guard FileManager.default.fileExists(atPath: devicesDir.path) else { return false }
        do {
            let entries = try FileManager.default.contentsOfDirectory(at: devicesDir, includingPropertiesForKeys: nil)
            return entries.contains { FileManager.default.fileExists(atPath: $0.appendingPathComponent("device-secrets.db").path) }
        } catch {
            return true
        }
    }

    private enum MasterKeyError: Error {
        case keychainLocked(OSStatus)
    }

    /// Reads the 32-byte executor master key silently (`interactionNotAllowed = true`, ZERO modal prompts, P1-03 / S2.20).
    /// NEVER generates a replacement key when Keychain is locked (`-25308`) or when `device-secrets.db` exists;
    /// creates new keys strictly via `writeGenericPasswordAddOnly` (no delete-then-add)!
    private func masterKeySilent(profileDir: URL, profileNameOverride: String? = nil) throws -> Data {
        if isFixture {
            if let existing = ephemeralFixtureKey, existing.count == 32 { return existing }
            var bytes = [UInt8](repeating: 0, count: 32)
            guard SecRandomCopyBytes(kSecRandomDefault, 32, &bytes) == errSecSuccess else {
                throw CoreError(kind: .unsupported, message: "无法生成临时密钥")
            }
            let key = Data(bytes)
            ephemeralFixtureKey = key
            return key
        }
        let account: String
        if let overrideName = profileNameOverride {
            let trimmed = overrideName.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty else {
                throw CoreError(kind: .unsupported, message: "配置名称无效，拒绝访问默认钥匙串")
            }
            account = "executor-key:" + (LaunchOptions.normalizeProfileName(trimmed) ?? trimmed)
        } else {
            account = try LaunchAgentPolicy.executorKeychainAccount(for: launchOptions)
        }
        switch KeychainCredentialStore.readGenericPasswordSilent(service: KeychainCredentialStore.service, account: account) {
        case .found(let data):
            guard data.count == 32 else {
                throw CoreError(kind: .unsupported, message: "钥匙串中的执行器密钥已损坏，已拒绝覆盖")
            }
            return data
        case .temporarilyUnavailable(let status):
            throw MasterKeyError.keychainLocked(status)
        case .aclMismatch(let status):
            throw CoreError(kind: .unsupported, message: "钥匙串访问权限受限 (\(status))，请重新授权")
        case .corrupt:
            throw CoreError(kind: .unsupported, message: "钥匙串中的执行器密钥无法读取，已拒绝覆盖")
        case .notFound:
            if hasExistingSecretsDatabase(profileDir: profileDir) {
                throw CoreError(kind: .unsupported, message: "检测到已有凭据库但钥匙串密钥缺失，已拒绝重建")
            }
            var bytes = [UInt8](repeating: 0, count: 32)
            guard SecRandomCopyBytes(kSecRandomDefault, 32, &bytes) == errSecSuccess else {
                throw CoreError(kind: .unsupported, message: "无法生成执行器密钥")
            }
            let key = Data(bytes)
            try KeychainCredentialStore.writeGenericPasswordAddOnly(key, service: KeychainCredentialStore.service, account: account)
            return key
        }
    }

    // MARK: Daemon attach, spawn & IPC (R05 / R11 / S2.22 / S2.27 / S2.28)

    private func tryAttachExistingDaemon(notifyModel: Bool = true) async -> StoredCredential? {
        guard let bundle, let profileDir = try? profileDirectory() else { return nil }
        // Verify full runtime manifest even on attach so a tampered app bundle is rejected (S2.27).
        do { try verifyBundleManifest(bundle) } catch { return nil }
        guard let socketPath = try? DaemonPathSecurity.resolveSafeUnixSocketPath(profileDir: profileDir) else { return nil }
        guard FileManager.default.fileExists(atPath: socketPath) else { return nil }

        let expectedNode = bundle.node.resolvingSymlinksInPath().standardizedFileURL.path
        let selfTeamID = Self.currentBundleTeamID()
        let requireSig: Bool
        do {
            requireSig = try Self.requireProductionCodeSignature(isFixture: isFixture)
        } catch {
            return nil
        }

        do {
            // Connect & verify server peer strictly OFF `@MainActor` (S2.22 / S2.28).
            let client = try await DaemonUnixIpcClient.connect(
                socketPath: socketPath,
                expectedServerExecutable: isFixture ? nil : expectedNode,
                expectedServerTeamID: isFixture ? nil : selfTeamID,
                requireCodeSignature: requireSig,
                onLine: { [weak self] line in self?.receive(line) },
                onClose: { [weak self] closed in self?.ipcClosed(closed) }
            )
            ipc?.close()
            ipc = client
            lastDaemonPID = client.serverPID
            // Subscribe FIRST so live sessionChanged events arrive while snapshot is being fetched (R05).
            let sub = try await callRaw("subscribe", params: [:], timeout: 5)
            if let stateVal = sub["state"] {
                apply(stateVal)
            }
            var activeCred: StoredCredential?
            if let snapCred = decodeSessionSnapshot(sub["session"]) {
                // Only return snapshot if accepted by monotonic version check (S2.21)!
                if applyAuthoritativeSnapshot(snapCred, notifyModel: notifyModel) {
                    activeCred = snapCred
                }
            }
            await syncProtectedIdentities()
            return activeCred
        } catch {
            ipc?.close()
            ipc = nil
            return nil
        }
    }

    private func handoffBaseAndRelativePath() throws -> (baseDir: URL, journalRelPath: String) {
        let fm = FileManager.default
        if isFixture {
            let profileComponent = (try? launchOptions.validatedFixtureProfile()) ?? launchOptions.effectiveProfile
            let base = fm.temporaryDirectory.appendingPathComponent("nexbot-fixture-handoff/\(profileComponent)", isDirectory: true)
            if !fm.fileExists(atPath: base.path) {
                try fm.createDirectory(at: base, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            }
            return (base, UpdateHandoffJournal.filename)
        }
        let appSupport = try fm.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
        let base = appSupport.appendingPathComponent("NexBot", isDirectory: true)
        if !fm.fileExists(atPath: base.path) {
            try fm.createDirectory(at: base, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        }
        return (base, "handoff/\(UpdateHandoffJournal.filename)")
    }

    private func connectAndPushSession(
        _ credential: StoredCredential,
        interactive: Bool,
        isNewLogin: Bool,
        autoRelaunch: Bool
    ) async {
        guard !guiDetached else { return }
        do {
            let profileDir = try profileDirectory()
            // Capture caller's commandSeq & session version STRICTLY BEFORE attach/spawn so concurrent stops/rotations are never clobbered (S2.16).
            let capturedVersion = lastAuthoritativeVersion
            let ledgerBefore = ProfileControlLedger(profileDir: profileDir)
            var capturedSeq: Int
            if let cached = lastCommandSeq {
                capturedSeq = cached
            } else {
                capturedSeq = try ledgerBefore.readDesiredStateStrict().commandSeq
            }
            if !isFixture {
                try InstallProfileRegistry.register(profileDir: profileDir)
            }
            if ipc?.isConnected != true {
                _ = await tryAttachExistingDaemon(notifyModel: true)
            }
            if ipc?.isConnected != true {
                var currentState = try ledgerBefore.readDesiredStateStrict()
                if autoRelaunch && currentState.isStopDesired {
                    // One-shot `--auto-relaunch` MUST NEVER revive a `stopped_by_user` profile (S2.24 / R03).
                    state.connected = false
                    state.status = "后台已停止"
                    return
                }
                if interactive && !autoRelaunch && currentState.isUnscopedUserStopDeadlock {
                    let lockBefore = try ledgerBefore.inspectRuntimeLockStrict()
                    if !lockBefore.active,
                       let recoveredSeq = try await ledgerBefore.clearUnscopedUserStopDeadlockAsync(
                           expectedCommandSeq: currentState.commandSeq
                       ) {
                        if capturedSeq == currentState.commandSeq {
                            capturedSeq = recoveredSeq
                        }
                        lastCommandSeq = recoveredSeq
                        currentState = try ledgerBefore.readDesiredStateStrict()
                    }
                }
                // S3.25 / S3.31 / S3.33 / S3.55: Normal GUI connect/auto-reconnect participates in `handoff.lock` + durable
                // reserve-before-spawn protocol so unknown outcomes leave a persistent block and NEVER race updates!
                // When `needsCleanupOnly == true`, ONLY the restricted `--cleanup-only` pass runs (`runScopedCleanupOnly`);
                // any subsequent normal Daemon start MUST re-enter the full `handoff.lock` + `handoff-journal.json` gate!
                let handoffLoc = try handoffBaseAndRelativePath()
                let selfPid = ProcessInfo.processInfo.processIdentifier
                let selfCreateTime = Self.readProcessCreateTimePublic(pid: selfPid)
                @MainActor
                func runGuiSpawn(needsCleanupOnly flag: Bool) async throws -> GuiLockedSpawnOutcome {
                    try await HeadlessHandoffBootGate.runLockedGuiSpawn(
                        resolveBaseDir: { handoffLoc.baseDir },
                        journalRelativePath: handoffLoc.journalRelPath,
                        profileDir: profileDir.path,
                        appBundlePath: Bundle.main.bundleURL.path,
                        coordinatorPid: Int(selfPid),
                        coordinatorCreateTime: selfCreateTime,
                        needsCleanupOnly: flag,
                        isStopBlocked: {
                            guard autoRelaunch else { return false }
                            return try ledgerBefore.readDesiredStateStrict().isStopDesired
                        },
                        inspectRuntimeLock: {
                            let rec = try ledgerBefore.inspectRuntimeLockStrict()
                            return RecoveryLockInspection(active: rec.active, ownerPid: rec.ownerPid, ownerCreateTime: rec.ownerCreateTime)
                        },
                        spawnDaemon: {
                            let pid = try self.spawnDaemonDetached(
                                profileDir: profileDir,
                                mode: autoRelaunch ? .autoRelaunch : .standard
                            )
                            return RecoverySpawnedDaemon(pid: pid, processCreateTime: Self.readProcessCreateTimePublic(pid: pid))
                        },
                        runCleanupOnly: {
                            try await self.runScopedCleanupOnly(
                                profileDir: profileDir,
                                appBundleURL: Bundle.main.bundleURL,
                                timeoutSeconds: 15
                            )
                        },
                        isProcessExitedVerified: { pid, createTime in
                            Self.isProcessExitedVerified(pid: pid, expectedCreateTime: createTime)
                        },
                        terminateProcessVerified: { pid, createTime in
                            await Self.terminateProcessVerified(pid: pid, expectedCreateTime: createTime)
                        }
                    )
                }

                var spawnOutcome = try await runGuiSpawn(needsCleanupOnly: currentState.needsCleanupOnly)
                if case .cleanupOnlyCompleted = spawnOutcome {
                    var afterCleanup = try ledgerBefore.readDesiredStateStrict()
                    if afterCleanup.needsCleanupOnly {
                        if interactive && !autoRelaunch && afterCleanup.isUnscopedUserStopDeadlock {
                            let lockAfter = try ledgerBefore.inspectRuntimeLockStrict()
                            if !lockAfter.active,
                               let recoveredSeq = try await ledgerBefore.clearUnscopedUserStopDeadlockAsync(
                                   expectedCommandSeq: afterCleanup.commandSeq
                               ) {
                                if capturedSeq == afterCleanup.commandSeq {
                                    capturedSeq = recoveredSeq
                                }
                                lastCommandSeq = recoveredSeq
                                afterCleanup = try ledgerBefore.readDesiredStateStrict()
                            } else {
                                state.connected = false
                                state.status = "后台清场尚未完成"
                                return
                            }
                        } else {
                            state.connected = false
                            state.status = "后台清场尚未完成"
                            return
                        }
                    }
                    if !interactive && afterCleanup.isStopDesired {
                        state.connected = false
                        state.status = "后台已停止"
                        return
                    }
                    // S3.55: Restricted `--cleanup-only` exited without opening IPC/DCP; re-enter full `handoff.lock` +
                    // `handoff-journal.json` gate before spawning any normal Daemon!
                    spawnOutcome = try await runGuiSpawn(needsCleanupOnly: false)
                }
                switch spawnOutcome {
                case .deferredForHandoff:
                    state.connected = false
                    state.status = "更新交接进行中，暂缓重连"
                    scheduleReconnect()
                    return
                case .skipped:
                    state.connected = false
                    state.status = "后台已停止"
                    return
                case .blocked(let reason):
                    state.connected = false
                    let retryableCleanExit =
                        reason == "spawned_exited" ||
                        reason.hasSuffix(":child_exited") ||
                        reason.hasSuffix(":child_terminated")
                    if retryableCleanExit {
                        state.status = "后台启动超时或退出，正在重试"
                        fputs("[nexbot-gui] daemon spawn retryable block: \(reason)\n", stderr)
                        scheduleReconnect()
                    } else {
                        state.status = "后台启动未核实，已暂停重连"
                        fputs("[nexbot-gui] daemon spawn blocked: \(reason)\n", stderr)
                    }
                    return
                case .cleanupOnlyCompleted:
                    state.connected = false
                    state.status = "后台清场已完成"
                    return
                case .alreadyActive, .spawned:
                    break
                }
                let deadline = Date().addingTimeInterval(10)
                while Date() < deadline && !guiDetached && ipc?.isConnected != true {
                    try? await Task.sleep(for: .milliseconds(150))
                    _ = await tryAttachExistingDaemon(notifyModel: true)
                }
            }
            guard ipc?.isConnected == true else {
                throw CoreError(kind: .network, message: "后台服务未就绪")
            }
            let params: [String: Any] = [
                "interactive": interactive,
                "isNewLogin": isNewLogin,
                "autoRelaunch": autoRelaunch,
                "loginGeneration": capturedVersion.loginGeneration,
                "tokenVersion": capturedVersion.tokenVersion,
                "expectedCommandSeq": capturedSeq,
                "session": [
                    "origin": credential.origin,
                    "name": credential.name,
                    "token": credential.token,
                    "coreId": credential.coreId,
                    "sessionId": credential.sessionId,
                    "expiresAt": credential.expiresAt,
                ] as [String: Any],
            ]
            let reply = try await callRaw("set_session", params: params, timeout: 30)
            guard session?.sessionId == credential.sessionId else { return }
            if let stateVal = reply["state"] { apply(stateVal) }
            if let snapCred = decodeSessionSnapshot(reply["session"]) {
                _ = applyAuthoritativeSnapshot(snapCred, notifyModel: true)
            }
            if reply["accepted"]?.boolValue == false {
                let reason = reply["reason"]?.stringValue ?? ""
                state.connected = false
                state.status = reason == "non_interactive_blocked" ? "后台已停止，请手动重新连接" : "后台会话状态已更新"
                return
            }
            await syncProtectedIdentities()
            backoff = 1
        } catch MasterKeyError.keychainLocked {
            waitingForKeychainUnlock = true
            state.connected = false
            state.status = "等待系统解锁后连接"
        } catch {
            guard session?.sessionId == credential.sessionId, !guiDetached else { return }
            state.connected = false
            state.status = "此电脑连接失败，正在重试：" + CoreError.wrap(error).message
            scheduleReconnect()
        }
    }

    @discardableResult
    private func spawnDaemonDetached(profileDir: URL, mode: DaemonHandoffLaunchMode = .standard) throws -> pid_t {
        guard let bundle else { throw CoreError(kind: .unsupported, message: "此版本未包含本机执行器") }
        // Verify ALL files in bundle-anchored runtime-manifest.json before spawning (S2.27 / R11).
        try verifyBundleManifest(bundle)
        let key = try masterKeySilent(profileDir: profileDir)
        let socketPath = try DaemonPathSecurity.resolveSafeUnixSocketPath(profileDir: profileDir)
        let source = ProcessInfo.processInfo.environment
        // Minimal on purpose: no secrets from the app's own environment. The host asks the user's login shell (SHELL)
        // for the environment Agent sessions run in.
        // NEXBOT_COMPUTER_PROVIDER (native | cua) and NEX_COMPUTER_APP pick the computer driver (server/personal-os/computer.ts).
        var environment = ["PATH", "HOME", "TMPDIR", "SHELL", "USER", "LOGNAME", "LANG", "NEXBOT_COMPUTER_PROVIDER", "NEX_COMPUTER_APP"]
            .reduce(into: [String: String]()) { if let v = source[$1] { $0[$1] = v } }
        if let bundleID = Bundle.main.bundleIdentifier, !bundleID.isEmpty {
            environment["CUA_DRIVER_HOST_BUNDLE_ID"] = bundleID
        }
        if isFixture {
            environment["NEXBOT_FIXTURE"] = "1"
        }

        let requireSig = try Self.requireProductionCodeSignature(isFixture: isFixture)
        let resolvedMachineId: String?
        if isFixture {
            let machineId = ephemeralFixtureMachineId ?? UUID().uuidString
            ephemeralFixtureMachineId = machineId
            resolvedMachineId = machineId
        } else {
            resolvedMachineId = try? KeychainCredentialStore(profile: profile).clientInstanceId()
        }
        let appVersion = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
        // S3.55: Build launch arguments via shared `DaemonLaunchArgumentsBuilder` so `.cleanupOnly`
        // passes `--cleanup-only` ONLY (NEVER `--auto-relaunch` or normal interactive mode).
        let args = DaemonLaunchArgumentsBuilder.buildHandoffArguments(
            daemonScriptPath: bundle.daemonScript.path,
            profileDirPath: profileDir.path,
            profileName: profile,
            socketPath: socketPath,
            mode: mode,
            appVersion: appVersion,
            bundleID: Bundle.main.bundleIdentifier,
            teamID: Self.currentBundleTeamID(),
            requireCodeSignature: requireSig,
            isFixture: isFixture,
            machineId: resolvedMachineId,
            appExecutablePath: Bundle.main.executableURL?.resolvingSymlinksInPath().standardizedFileURL.path ?? Bundle.main.executablePath,
            currentGuiExecutablePath: nil
        )

        // S3.45: Serialize bootstrap payload BEFORE `proc.run()` so pre-launch failures throw cleanly with ZERO OS process created;
        // once `proc.run()` succeeds, any pipe-write error throws `DaemonSpawnError.postLaunchBootstrapFailed(pid:processCreateTime:message:)`
        // so callers NEVER mistake a created process for "never started" and NEVER clear reservations to `cancelled`!
        var payload = try JSONSerialization.data(withJSONObject: [
            "op": "key",
            "key": key.base64EncodedString(),
        ])
        payload.append(0x0A)

        let stdinPipe = Pipe()
        let proc = Process()
        proc.executableURL = bundle.node
        proc.arguments = args
        proc.currentDirectoryURL = FileManager.default.temporaryDirectory
        proc.environment = environment
        proc.qualityOfService = .userInitiated
        proc.standardInput = stdinPipe
        proc.standardOutput = FileHandle.nullDevice
        proc.standardError = FileHandle.standardError
        try proc.run()

        let pid = proc.processIdentifier
        lastDaemonPID = pid
        let createTime = Self.readProcessCreateTimePublic(pid: pid)
        do {
            try stdinPipe.fileHandleForWriting.write(contentsOf: payload)
            try? stdinPipe.fileHandleForWriting.close()
        } catch {
            try? stdinPipe.fileHandleForWriting.close()
            throw DaemonSpawnError.postLaunchBootstrapFailed(
                pid: pid,
                processCreateTime: createTime,
                message: CoreError.wrap(error).message
            )
        }
        return pid
    }

    private func syncProtectedIdentities() async {
        guard ipc?.isConnected == true else { return }
        var identities: [[String: Any]] = []
        var seenPids = Set<Int32>()
        let bundleID = Bundle.main.bundleIdentifier
        let execPath = Bundle.main.executablePath
        let lstartFmt = DateFormatter()
        lstartFmt.locale = Locale(identifier: "en_US_POSIX")
        lstartFmt.timeZone = TimeZone(secondsFromGMT: 0)
        lstartFmt.dateFormat = "EEE MMM d HH:mm:ss yyyy"
        func appendProtected(pid: Int32, bundle: String?, executable: String?, launchDate: Date?, label: String) {
            guard pid > 1, seenPids.insert(pid).inserted else { return }
            var entry: [String: Any] = ["pid": Int(pid), "label": label]
            if let bundle, !bundle.isEmpty { entry["bundleId"] = bundle }
            if let executable, !executable.isEmpty { entry["executablePath"] = executable }
            if let launchDate { entry["processCreateTime"] = lstartFmt.string(from: launchDate) }
            identities.append(entry)
        }
        appendProtected(
            pid: ProcessInfo.processInfo.processIdentifier,
            bundle: bundleID,
            executable: execPath,
            launchDate: NSRunningApplication.current.launchDate,
            label: "mac-app"
        )
        if let bundleID, !bundleID.isEmpty {
            for running in NSRunningApplication.runningApplications(withBundleIdentifier: bundleID) {
                appendProtected(
                    pid: running.processIdentifier,
                    bundle: running.bundleIdentifier,
                    executable: running.executableURL?.path,
                    launchDate: running.launchDate,
                    label: "mac-app-peer"
                )
            }
        }
        _ = try? await callRaw("sync_protected_identities", params: ["identities": identities], timeout: 5)
    }

    private func scheduleReconnect() {
        guard reconnectTask == nil, session != nil, !guiDetached else { return }
        let delay = backoff
        backoff = min(backoff * 2, 30)
        reconnectTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .seconds(delay))
            guard !Task.isCancelled, let self, let current = self.session, !self.guiDetached else { return }
            self.reconnectTask = nil
            await self.connectAndPushSession(current, interactive: false, isNewLogin: false, autoRelaunch: false)
        }
    }

    private func ipcClosed(_ closed: DaemonUnixIpcClient) {
        guard ipc === closed else { return }
        ipc = nil
        failPending("IPC 连接已断开")
        guard session != nil, !guiDetached else { return }
        state.connected = false
        state.status = "正在重新连接后台服务"
        scheduleReconnect()
    }

    // MARK: IPC RPC & Events (S2.22: async off-MainActor bounded send)

    private func callRaw(_ op: String, params: [String: Any], timeout: TimeInterval) async throws -> JSONValue {
        guard let ipc, ipc.isConnected else { throw CoreError(kind: .network, message: "后台服务未连接") }
        nextID += 1
        let id = nextID
        let payload: [String: Any] = ["id": id, "op": op, "params": params]
        let wireData: Data
        do {
            var encoded = try JSONSerialization.data(withJSONObject: payload)
            encoded.append(0x0A)
            wireData = encoded
        } catch {
            throw CoreError(kind: .network, message: "无法编码后台指令")
        }
        return try await withCheckedThrowingContinuation { continuation in
            pending[id] = continuation
            timers[id] = Task { @MainActor [weak self] in
                try? await Task.sleep(for: .seconds(timeout))
                guard !Task.isCancelled, let self, let waiting = self.pending.removeValue(forKey: id) else { return }
                self.timers[id] = nil
                waiting.resume(throwing: CoreError(kind: .network, message: "后台服务响应超时"))
                // Reconnect IPC only — NEVER force-kill the background Daemon on IPC timeout (§4.2)!
                if self.ipc === ipc {
                    ipc.close()
                    self.ipc = nil
                    self.scheduleReconnect()
                }
            }
            // Write strictly on the client's background write queue with bounded poll(POLLOUT) deadline (S2.22).
            ipc.sendAsync(wireData, timeout: min(timeout, 5)) { [weak self] sendError in
                guard let sendError else { return }
                DispatchQueue.main.async {
                    MainActor.assumeIsolated {
                        guard let self else { return }
                        self.timers.removeValue(forKey: id)?.cancel()
                        self.pending.removeValue(forKey: id)?.resume(throwing: sendError)
                        if self.ipc === ipc {
                            ipc.close()
                            self.ipc = nil
                            self.scheduleReconnect()
                        }
                    }
                }
            }
        }
    }

    private func failPending(_ message: String) {
        let waiting = pending; pending = [:]
        timers.values.forEach { $0.cancel() }; timers = [:]
        for (_, continuation) in waiting { continuation.resume(throwing: CoreError(kind: .network, message: message)) }
    }

    private func receive(_ line: String) {
        guard let data = line.data(using: .utf8), let message = try? JSONDecoder().decode(JSONValue.self, from: data) else { return }
        if let event = message["event"]?.stringValue {
            let payload = message["payload"]
            if event == "state" {
                apply(payload)
            } else if event == "sessionChanged" {
                if let snapCred = decodeSessionSnapshot(payload) {
                    _ = applyAuthoritativeSnapshot(snapCred, notifyModel: true)
                }
            } else if event == "remoteUpgradeRequested" {
                handleRemoteUpgradeRequested(payload)
            }
            return
        }
        guard let id = message["id"]?.intValue, let continuation = pending.removeValue(forKey: id) else { return }
        timers.removeValue(forKey: id)?.cancel()
        if message["ok"]?.boolValue == true {
            continuation.resume(returning: message["result"] ?? .object([:]))
        } else {
            continuation.resume(throwing: CoreError(kind: .unsupported, message: message["error"]?.stringValue ?? "后台执行出错"))
        }
    }

    func reportUpgradeStatus(_ report: AppUpdater.RemoteUpgradeReport) async {
        _ = try? await callRaw("report_upgrade_status", params: report.toIpcParams(), timeout: 5)
    }

    private func handleRemoteUpgradeRequested(_ payload: JSONValue?) {
        guard let row = payload?.objectValue,
              let requestId = row.string("requestId"), !requestId.isEmpty
        else { return }
        let targetVersion = row.string("targetVersion")
        let originText = session?.origin ?? row.string("origin")
        let token = session?.token
        Task { @MainActor [weak self] in
            guard let self else { return }
            guard let originText, !originText.isEmpty, let parsedOrigin = try? CoreOrigin(originText) else {
                await self.reportUpgradeStatus(AppUpdater.RemoteUpgradeReport(
                    requestId: requestId,
                    phase: "failed",
                    previousVersion: nil,
                    targetVersion: targetVersion,
                    progress: nil,
                    error: "设备尚未连接服务，无法检查更新"
                ))
                if LaunchOptions.current.backgroundUpgrade {
                    TerminationCoordinator.shared.requestQuit(reason: .appUpdateInstall)
                }
                return
            }
            let client = CoreClient(origin: parsedOrigin, token: token)
            let restarted = await AppUpdater.shared.performRemoteUpgrade(
                requestId: requestId,
                targetVersion: targetVersion,
                client: client,
                reportStatus: { [weak self] report in
                    await self?.reportUpgradeStatus(report)
                }
            )
            if !restarted && LaunchOptions.current.backgroundUpgrade {
                TerminationCoordinator.shared.requestQuit(reason: .appUpdateInstall)
            }
        }
    }

    private func decodeSessionSnapshot(_ json: JSONValue?) -> StoredCredential? {
        guard let row = json?.objectValue,
              row.string("state") == "active",
              let origin = row.string("origin"), !origin.isEmpty,
              let token = row.string("token"), !token.isEmpty,
              let coreId = row.string("coreId"), !coreId.isEmpty,
              let sessionId = row.string("sessionId"), !sessionId.isEmpty,
              let expiresAt = row["expiresAt"]?.doubleValue
        else { return nil }
        let name = row.string("name") ?? session?.name ?? AppModel.defaultDeviceName()
        let loginGen = row.int("loginGeneration") ?? 0
        let tokenVer = row.int("tokenVersion") ?? 0
        return StoredCredential(
            origin: origin,
            name: name,
            token: token,
            coreId: coreId,
            sessionId: sessionId,
            expiresAt: expiresAt,
            loginGeneration: loginGen,
            tokenVersion: tokenVer
        )
    }

    @discardableResult
    private func applyAuthoritativeSnapshot(_ next: StoredCredential, notifyModel: Bool) -> Bool {
        if next.version < lastAuthoritativeVersion { return false }
        lastAuthoritativeVersion = next.version
        session = next
        if notifyModel {
            _ = observedModel?.applyAuthoritativeSession(next)
        }
        return true
    }

    private func apply(_ json: JSONValue?) {
        if let seq = json?.objectValue?.int("commandSeq") {
            lastCommandSeq = seq
        }
        apply(LocalDeviceState(json: json))
    }
    private func apply(_ next: LocalDeviceState) {
        var value = next
        value.available = true
        if value.name.isEmpty { value.name = session?.name ?? "" }
        if value != state { state = value }
        refreshPermissions(trackUpgrade: true)
    }

    private func waitForRuntimeLockRelease(ledger: ProfileControlLedger, seconds: Double) async -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        while Date() < deadline {
            if (try? ledger.isRuntimeLockActiveStrict()) == false { return true }
            try? await Task.sleep(for: .milliseconds(100))
        }
        return (try? ledger.isRuntimeLockActiveStrict()) == false
    }

    private func formatUnverifiedDetail(_ json: JSONValue?) -> String? {
        guard let items = json?.arrayValue, !items.isEmpty else { return nil }
        return "仍有 \(items.count) 项后台任务未能确认停止"
    }

    private static func currentBundleHasValidSignature() -> Bool {
        var code: SecCode?
        guard SecCodeCopySelf(SecCSFlags(), &code) == errSecSuccess, let code else { return false }
        return SecCodeCheckValidity(code, SecCSFlags(), nil) == errSecSuccess
    }

    /// Resolves macOS IPC code-signature policy strictly: Release non-fixture builds ALWAYS require
    /// valid code signatures and throw if self-signature verification fails (NEVER silently disabling, S2.28).
    private static func requireProductionCodeSignature(isFixture: Bool) throws -> Bool {
        if isFixture { return false }
        #if DEBUG
        if ProcessInfo.processInfo.environment["NEX_ALLOW_UNSIGNED_DEV"] == "1" { return false }
        return currentBundleTeamID() != nil || currentBundleHasValidSignature()
        #else
        guard currentBundleHasValidSignature() else {
            throw CoreError(kind: .unsupported, message: "应用代码签名校验失败，已拒绝启动或连接后台服务")
        }
        return true
        #endif
    }

    private static func currentBundleTeamID() -> String? {
        var code: SecCode?
        guard SecCodeCopySelf(SecCSFlags(), &code) == errSecSuccess, let code else { return nil }
        var staticCode: SecStaticCode?
        guard SecCodeCopyStaticCode(code, SecCSFlags(), &staticCode) == errSecSuccess, let staticCode else { return nil }
        var info: CFDictionary?
        guard SecCodeCopySigningInformation(staticCode, SecCSFlags(rawValue: UInt32(kSecCSSigningInformation)), &info) == errSecSuccess,
              let dict = info as? [String: Any],
              let team = dict[kSecCodeInfoTeamIdentifier as String] as? String, !team.isEmpty
        else { return nil }
        return team
    }
}

// MARK: - Install-Scope Profile Registry (S2.24)

private enum InstallProfileRegistry {
    private struct RegistryFile: Codable {
        var version: Int
        var installs: [String: [String]]
        var incomplete: Bool?
        var incompleteReason: String?
    }

    private static func registryURL() -> URL? {
        guard let base = try? FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true) else {
            return nil
        }
        return base.appendingPathComponent("NexBot", isDirectory: true).appendingPathComponent("install-profiles.json")
    }

    private static var installKey: String {
        Bundle.main.bundleURL.resolvingSymlinksInPath().standardizedFileURL.path
    }

    private struct RegistryLockOwner: Codable {
        let pid: Int32
        let token: String
        let at: Double
    }

    private static func readRegistryLockOwner(_ lockURL: URL) -> RegistryLockOwner? {
        var st = stat()
        guard lstat(lockURL.path, &st) == 0, (st.st_mode & S_IFMT) == S_IFREG,
              let data = try? Data(contentsOf: lockURL),
              let owner = try? JSONDecoder().decode(RegistryLockOwner.self, from: data),
              owner.pid > 1, !owner.token.isEmpty
        else { return nil }
        return owner
    }

    private static func isPidAlive(_ pid: Int32) -> Bool {
        guard pid > 1 else { return false }
        if kill(pid, 0) == 0 { return true }
        return errno == EPERM
    }

    private static func publishRegistryLockAtomic(lockURL: URL, ownerBytes: Data, token: String) throws -> Bool {
        let pid = ProcessInfo.processInfo.processIdentifier
        let candidate = lockURL.deletingLastPathComponent().appendingPathComponent("\(lockURL.lastPathComponent).cand-\(pid)-\(token)")
        let fd = open(candidate.path, O_CREAT | O_EXCL | O_WRONLY, 0o600)
        guard fd >= 0 else {
            throw CoreError(kind: .unsupported, message: "无法创建安装配置登记表锁候选文件 (\(errno))")
        }
        let wrote = ownerBytes.withUnsafeBytes { raw -> Bool in
            guard let base = raw.baseAddress else { return true }
            var offset = 0
            while offset < ownerBytes.count {
                let n = Darwin.write(fd, base.advanced(by: offset), ownerBytes.count - offset)
                if n <= 0 { return false }
                offset += n
            }
            return fsync(fd) == 0
        }
        Darwin.close(fd)
        defer { unlink(candidate.path) }
        guard wrote else {
            throw CoreError(kind: .unsupported, message: "写入安装配置登记表锁候选文件失败")
        }
        if link(candidate.path, lockURL.path) == 0 {
            return true
        }
        if errno == EEXIST { return false }
        throw CoreError(kind: .unsupported, message: "发布安装配置登记表锁失败 (\(errno))")
    }

    private static func withRegistryLock<T>(url: URL, _ body: () throws -> T) throws -> T {
        let dir = url.deletingLastPathComponent()
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let lockURL = dir.appendingPathComponent("install-profiles.json.lock")
        let deadline = Date().addingTimeInterval(2.0)
        let selfPid = ProcessInfo.processInfo.processIdentifier
        let token = UUID().uuidString.lowercased()
        let ownerBytes = try JSONEncoder().encode(RegistryLockOwner(pid: selfPid, token: token, at: Date().timeIntervalSince1970 * 1000))
        while true {
            if try publishRegistryLockAtomic(lockURL: lockURL, ownerBytes: ownerBytes, token: token) {
                defer {
                    // Verify exact owner token before unlinking so a slow writer NEVER deletes a successor's lock (S2.24)!
                    if let cur = readRegistryLockOwner(lockURL), cur.pid == selfPid, cur.token == token {
                        unlink(lockURL.path)
                    }
                }
                return try body()
            }
            if let existing = readRegistryLockOwner(lockURL) {
                // NEVER steal a lock from a still-live process regardless of elapsed time (S2.24)!
                if !isPidAlive(existing.pid) {
                    if let recheck = readRegistryLockOwner(lockURL), recheck.token == existing.token, !isPidAlive(recheck.pid) {
                        unlink(lockURL.path)
                        continue
                    }
                }
            }
            // When lock record is unreadable/corrupt (`nil`), NEVER steal by age — wait until deadline and fail closed (S2.24)!
            if Date() >= deadline {
                throw CoreError(kind: .unsupported, message: "等待安装配置登记表锁超时")
            }
            Thread.sleep(forTimeInterval: 0.015)
        }
    }

    private static func initMarkerURL(for registryURL: URL) -> URL {
        registryURL.deletingLastPathComponent().appendingPathComponent("install-profiles.json.initialized")
    }

    private struct ProfileDiscovery {
        let complete: Bool
        let profiles: [String]
    }

    private static func normalizedPath(_ url: URL) -> String {
        url.resolvingSymlinksInPath().standardizedFileURL.path
    }

    private static func isInside(_ path: String, baseDir: URL) -> Bool {
        let base = normalizedPath(baseDir)
        return path == base || path.hasPrefix(base.hasSuffix("/") ? base : base + "/")
    }

    private static func isDirectory(_ url: URL) -> Bool {
        var isDir: ObjCBool = false
        return FileManager.default.fileExists(atPath: url.path, isDirectory: &isDir) && isDir.boolValue
    }

    /// Enumerates every profile carrying daemon state. An incomplete enumeration is never treated as safe.
    private static func discoverSiblingProfilesWithStateStrict(baseDir: URL, fallback: URL?) -> ProfileDiscovery {
        let fm = FileManager.default
        guard let entries = try? fm.contentsOfDirectory(at: baseDir, includingPropertiesForKeys: [.isDirectoryKey]) else {
            return ProfileDiscovery(complete: false, profiles: [])
        }
        var found: [String] = []
        func add(_ url: URL) -> Bool {
            guard isDirectory(url) else { return true }
            let path = normalizedPath(url)
            guard isInside(path, baseDir: baseDir) else { return false }
            if !found.contains(path) { found.append(path) }
            return true
        }
        if let fallback, isDirectory(fallback), !add(fallback) {
            return ProfileDiscovery(complete: false, profiles: [])
        }
        for entry in entries {
            guard isDirectory(entry) else { continue }
            if fm.fileExists(atPath: entry.appendingPathComponent("daemon").path) ||
               fm.fileExists(atPath: entry.appendingPathComponent("devices").path) {
                guard add(entry) else { return ProfileDiscovery(complete: false, profiles: []) }
            }
        }
        return ProfileDiscovery(complete: true, profiles: found)
    }

    private static func normalizedExistingProfiles(_ paths: [String], baseDir: URL) -> [String]? {
        var seen = Set<String>()
        var result: [String] = []
        for raw in paths {
            let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty else { return nil }
            let path = normalizedPath(URL(fileURLWithPath: trimmed))
            guard isInside(path, baseDir: baseDir), isDirectory(URL(fileURLWithPath: path)) else { return nil }
            if seen.insert(path).inserted { result.append(path) }
        }
        return result
    }

    private static func hasDaemonStateOrUnreadableDir(baseDir: URL, fallback: URL?) -> Bool {
        let fm = FileManager.default
        if let fallback, fm.fileExists(atPath: fallback.appendingPathComponent("daemon").path) {
            return true
        }
        guard let entries = try? fm.contentsOfDirectory(at: baseDir, includingPropertiesForKeys: nil) else {
            return fm.fileExists(atPath: baseDir.path)
        }
        for entry in entries {
            if fm.fileExists(atPath: entry.appendingPathComponent("daemon").path) {
                return true
            }
        }
        return false
    }

    /// True only when a Stage 2+ installation lost `install-profiles.json` (the `.initialized` marker or any
    /// profile's `daemon/` directory already exists, or `baseDir` cannot be enumerated). Pre-Stage-2 upgrades
    /// (only legacy `devices/` directories with neither `.initialized` nor `daemon/`) return `false` so first-time
    /// migration seeds discovered profiles cleanly without blocking future updates (S2.24).
    private static func hasUsedInstallStateWithoutRegistry(baseDir: URL, registryURL: URL, fallback: URL?) -> Bool {
        let fm = FileManager.default
        if fm.fileExists(atPath: initMarkerURL(for: registryURL).path) {
            return true
        }
        return hasDaemonStateOrUnreadableDir(baseDir: baseDir, fallback: fallback)
    }

    /// Repairs only the known 2.96 → 2.97 migration marker. Unknown or corrupt registry states stay blocked.
    private static func repairLegacyIncompleteRegistry(_ reg: inout RegistryFile, baseDir: URL, fallback: URL?) -> Bool {
        guard reg.incomplete == true, reg.incompleteReason == "registry_missing_on_used_install" else { return false }
        guard let existing = normalizedExistingProfiles(reg.installs[installKey] ?? [], baseDir: baseDir) else { return false }
        let discovery = discoverSiblingProfilesWithStateStrict(baseDir: baseDir, fallback: fallback)
        guard discovery.complete else { return false }
        var merged = existing
        for path in discovery.profiles where !merged.contains(path) { merged.append(path) }
        reg.installs[installKey] = merged
        reg.incomplete = nil
        reg.incompleteReason = nil
        return true
    }

    private static func writeRegistry(_ reg: RegistryFile, to url: URL) throws {
        let encoded = try JSONEncoder().encode(reg)
        try encoded.write(to: url, options: .atomic)
        let marker = initMarkerURL(for: url)
        if !FileManager.default.fileExists(atPath: marker.path) {
            try? Data("1\n".utf8).write(to: marker, options: .atomic)
        }
    }

    /// Repairs known legacy state while holding the same lock used by registration writes.
    /// Returns false for a fresh unused install or a state that cannot be enumerated completely.
    @discardableResult
    private static func repairLegacyStateIfPossible(fallback: URL?) -> Bool {
        guard let url = registryURL() else { return false }
        do {
            return try withRegistryLock(url: url) {
                let baseDir = url.deletingLastPathComponent()
                var st = stat()
                if lstat(url.path, &st) == 0 {
                    guard (st.st_mode & S_IFMT) == S_IFREG,
                          let data = try? Data(contentsOf: url),
                          var reg = try? JSONDecoder().decode(RegistryFile.self, from: data),
                          reg.version == 1 else { return false }
                    guard repairLegacyIncompleteRegistry(&reg, baseDir: baseDir, fallback: fallback) else { return false }
                    try writeRegistry(reg, to: url)
                    return true
                }
                guard errno == ENOENT,
                      hasUsedInstallStateWithoutRegistry(baseDir: baseDir, registryURL: url, fallback: fallback) else { return false }
                let discovery = discoverSiblingProfilesWithStateStrict(baseDir: baseDir, fallback: fallback)
                guard discovery.complete else { return false }
                var reg = RegistryFile(version: 1, installs: [:], incomplete: nil, incompleteReason: nil)
                reg.installs[installKey] = discovery.profiles
                try writeRegistry(reg, to: url)
                return true
            }
        } catch {
            return false
        }
    }

    /// Serialized, lossless registration — NEVER truncates profiles or resets a corrupt registry. The known legacy
    /// missing-registry marker is repaired only after strict profile enumeration succeeds.
    static func register(profileDir: URL) throws {
        guard let url = registryURL() else {
            throw CoreError(kind: .unsupported, message: "无法定位安装配置登记表")
        }
        let normalized = profileDir.resolvingSymlinksInPath().standardizedFileURL.path
        try withRegistryLock(url: url) {
            var reg = RegistryFile(version: 1, installs: [:], incomplete: nil, incompleteReason: nil)
            var st = stat()
            var needsWrite = false
            let baseDir = url.deletingLastPathComponent()
            if lstat(url.path, &st) == 0 {
                guard (st.st_mode & S_IFMT) == S_IFREG else {
                    throw CoreError(kind: .unsupported, message: "安装配置登记表类型异常")
                }
                let data = try Data(contentsOf: url)
                let decoded = try JSONDecoder().decode(RegistryFile.self, from: data)
                guard decoded.version == 1 else {
                    throw CoreError(kind: .unsupported, message: "安装配置登记表版本不受支持")
                }
                for (_, entries) in decoded.installs {
                    if entries.contains(where: { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }) {
                        throw CoreError(kind: .unsupported, message: "安装配置登记表包含非法条目")
                    }
                }
                reg = decoded
                if repairLegacyIncompleteRegistry(&reg, baseDir: baseDir, fallback: profileDir) { needsWrite = true }
            } else if errno == ENOENT {
                needsWrite = true
                let discovery = discoverSiblingProfilesWithStateStrict(baseDir: baseDir, fallback: profileDir)
                if discovery.complete { reg.installs[installKey] = discovery.profiles }
                if !discovery.complete && hasUsedInstallStateWithoutRegistry(baseDir: baseDir, registryURL: url, fallback: profileDir) {
                    reg.incomplete = true
                    reg.incompleteReason = "registry_missing_on_used_install"
                }
            } else {
                throw CoreError(kind: .unsupported, message: "无法读取安装配置登记表 (\(errno))")
            }
            var list = reg.installs[installKey] ?? []
            if !list.contains(normalized) {
                list.append(normalized)
                reg.installs[installKey] = list
                needsWrite = true
            }
            if needsWrite {
                try writeRegistry(reg, to: url)
            }
        }
    }

    /// Fail-closed profile enumeration: returns `ok: false` if the registry is symlinked, unreadable, corrupt,
    /// contains invalid entries, or a known legacy state cannot be repaired completely.
    static func listProfilesStrict(fallback: URL?) -> (ok: Bool, profiles: [URL]) {
        var seen = Set<String>()
        var result: [URL] = []
        func add(_ path: String) {
            let std = URL(fileURLWithPath: path).resolvingSymlinksInPath().standardizedFileURL
            if seen.insert(std.path).inserted { result.append(std) }
        }
        if let fallback { add(fallback.path) }
        guard let url = registryURL() else { return (false, result) }
        var st = stat()
        if lstat(url.path, &st) != 0 {
            if errno == ENOENT {
                if hasUsedInstallStateWithoutRegistry(baseDir: url.deletingLastPathComponent(), registryURL: url, fallback: fallback) {
                    guard repairLegacyStateIfPossible(fallback: fallback), lstat(url.path, &st) == 0 else { return (false, result) }
                } else {
                    return (true, result)
                }
            } else { return (false, result) }
        }
        guard (st.st_mode & S_IFMT) == S_IFREG else { return (false, result) }
        guard let data = try? Data(contentsOf: url),
              var reg = try? JSONDecoder().decode(RegistryFile.self, from: data),
              reg.version == 1
        else { return (false, result) }
        if reg.incomplete == true, repairLegacyStateIfPossible(fallback: fallback) {
            guard let repaired = try? Data(contentsOf: url),
                  let decoded = try? JSONDecoder().decode(RegistryFile.self, from: repaired),
                  decoded.version == 1 else { return (false, result) }
            reg = decoded
        }
        if let list = reg.installs[installKey] {
            for p in list {
                if p.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    return (false, result)
                }
                add(p)
            }
        }
        if reg.incomplete == true {
            return (false, result)
        }
        return (true, result)
    }

    static func listProfiles(fallback: URL?) -> [URL] {
        listProfilesStrict(fallback: fallback).profiles
    }
}

// MARK: - Bundle-Anchored Runtime Manifest Verification (S2.27 / R11)

private enum DaemonRuntimeManifestVerifier {
    private struct FileEntry: Decodable {
        let sha256: String
        let size: Int
    }

    private struct Manifest: Decodable {
        let version: Int
        let files: [String: FileEntry]
        let rootDigest: String
    }

    /// Verifies `runtime-manifest.json` exists (not a symlink), its `rootDigest` matches, all `requiredFiles`
    /// are present, AND EVERY file entry in `manifest.files` matches size & SHA-256 on disk (S2.27 / F03).
    @discardableResult
    static func verify(
        runtimeDir: URL,
        manifestURL: URL,
        requiredFiles: [String],
        expectedRootDigest: String? = nil
    ) throws -> String {
        var manifestStat = stat()
        guard lstat(manifestURL.path, &manifestStat) == 0,
              (manifestStat.st_mode & S_IFMT) == S_IFREG
        else {
            throw CoreError(kind: .unsupported, message: "缺少执行器完整性清单（runtime-manifest.json）")
        }
        let raw = try Data(contentsOf: manifestURL)
        let manifest = try JSONDecoder().decode(Manifest.self, from: raw)
        guard manifest.version == 1 else {
            throw CoreError(kind: .unsupported, message: "执行器清单版本不受支持")
        }
        let sortedEntries: [[Any]] = manifest.files.keys.sorted().compactMap { key in
            guard let entry = manifest.files[key] else { return nil }
            return [key, entry.sha256, entry.size]
        }
        let canonicalData = try JSONSerialization.data(withJSONObject: sortedEntries, options: [.withoutEscapingSlashes])
        let computedRoot = SHA256.hash(data: canonicalData).map { String(format: "%02x", $0) }.joined()
        guard computedRoot == manifest.rootDigest else {
            throw CoreError(kind: .unsupported, message: "执行器清单完整性校验失败")
        }
        if let expectedRootDigest, !expectedRootDigest.isEmpty {
            guard computedRoot.caseInsensitiveCompare(expectedRootDigest) == .orderedSame else {
                throw CoreError(kind: .unsupported, message: "执行器清单锚点摘要不匹配")
            }
        }
        for req in requiredFiles {
            guard manifest.files[req] != nil else {
                throw CoreError(kind: .unsupported, message: "执行器清单缺少必需文件：\(req)")
            }
        }
        let baseReal = runtimeDir.resolvingSymlinksInPath().standardizedFileURL.path
        // Verify EVERY file registered in `manifest.files`, not just `requiredFiles` (S2.27)!
        for (rel, expected) in manifest.files {
            guard !rel.isEmpty,
                  !rel.hasPrefix("/"),
                  !rel.split(separator: "/").contains(".."),
                  !rel.contains("\0")
            else {
                throw CoreError(kind: .unsupported, message: "执行器清单包含非法路径：\(rel)")
            }
            let target = runtimeDir.appendingPathComponent(rel)
            var st = stat()
            guard lstat(target.path, &st) == 0, (st.st_mode & S_IFMT) == S_IFREG else {
                throw CoreError(kind: .unsupported, message: "执行器文件缺失或为符号链接：\(rel)")
            }
            let realTarget = target.resolvingSymlinksInPath().standardizedFileURL.path
            guard realTarget.hasPrefix(baseReal + "/") else {
                throw CoreError(kind: .unsupported, message: "执行器文件路径越界：\(rel)")
            }
            let fileData = try Data(contentsOf: target)
            let actual = SHA256.hash(data: fileData).map { String(format: "%02x", $0) }.joined()
            guard actual == expected.sha256, fileData.count == expected.size else {
                throw CoreError(kind: .unsupported, message: "执行器文件校验失败：\(rel)")
            }
        }
        return computedRoot
    }
}

// MARK: - Authenticated Update Coordinator IPC Session (Stage 3 / P0-04 / R11)

final class CoordinatorIpcSession: @unchecked Sendable {
    private let client: DaemonUnixIpcClient
    private let stateLock = NSLock()
    private var nextID = 0
    private var pending: [Int: CheckedContinuation<JSONValue, Error>] = [:]
    private var closed = false

    private init(client: DaemonUnixIpcClient) {
        self.client = client
    }

    private final class CallbackBridge: @unchecked Sendable {
        private let lock = NSLock()
        private weak var target: CoordinatorIpcSession?
        func bind(_ session: CoordinatorIpcSession) { lock.withLock { target = session } }
        func onLine(_ line: String) {
            let current = lock.withLock { target }
            current?.handleLine(line)
        }
        func onClose() {
            let current = lock.withLock { target }
            current?.handleClose()
        }
    }

    var serverPID: pid_t { client.serverPID }

    static func connect(
        socketPath: String,
        expectedServerExecutable: String?,
        expectedServerTeamID: String?,
        requireCodeSignature: Bool,
        expectedPeerPid: Int32? = nil,
        expectedPeerCreateTime: String? = nil,
        wrapPreSendErrors: Bool = false
    ) async throws -> CoordinatorIpcSession {
        let bridge = CallbackBridge()
        let client: DaemonUnixIpcClient
        do {
            client = try await DaemonUnixIpcClient.connect(
                socketPath: socketPath,
                expectedServerExecutable: expectedServerExecutable,
                expectedServerTeamID: expectedServerTeamID,
                requireCodeSignature: requireCodeSignature,
                onLine: { line in bridge.onLine(line) },
                onClose: { _ in bridge.onClose() }
            )
        } catch {
            if wrapPreSendErrors {
                throw CancelDrainingPreSendError.connectFailed(CoreError.wrap(error).message)
            }
            throw error
        }
        // S3.151: Bind expected `(peerPid, createTime)` against the connected socket's `LOCAL_PEERPID` BEFORE
        // sending ANY bytes (even BEFORE `narrow_role`!) so a same-signed foreign daemon Q receives ZERO bytes!
        if expectedPeerPid != nil || expectedPeerCreateTime != nil {
            let actualPid = client.serverPID
            let trimmedExpCT = expectedPeerCreateTime?.trimmingCharacters(in: .whitespacesAndNewlines)
            let liveCT = LocalDeviceController.readProcessCreateTimePublic(pid: actualPid)
            let pidOk = (expectedPeerPid == nil) || (actualPid == expectedPeerPid)
            let ctOk: Bool
            if let trimmedExpCT {
                ctOk = !trimmedExpCT.isEmpty && ProfileControlLedger.sameStartTimePublic(trimmedExpCT, liveCT) == true
            } else {
                ctOk = true
            }
            if !pidOk || !ctOk {
                client.close()
                throw CancelDrainingPreSendError.peerIdentityMismatch(
                    expectedPid: expectedPeerPid.map(Int.init),
                    actualPid: actualPid,
                    detail: "同会话 IPC 对端身份校验失败（预期 PID \(expectedPeerPid.map(String.init) ?? "nil")，实际 PID \(actualPid)），已断开且零字节写出"
                )
            }
        }
        let session = CoordinatorIpcSession(client: client)
        bridge.bind(session)
        do {
            let narrowed = try await session.call("narrow_role", params: ["role": "update_coordinator"], timeout: 5)
            guard narrowed["ok"]?.boolValue != false else {
                session.close()
                let msg = "无法将更新通道切换为更新协调权限"
                if wrapPreSendErrors {
                    throw CancelDrainingPreSendError.roleNegotiationFailed(msg)
                }
                throw CoreError(kind: .unsupported, message: msg)
            }
            return session
        } catch let preSend as CancelDrainingPreSendError {
            session.close()
            throw preSend
        } catch {
            session.close()
            if wrapPreSendErrors {
                throw CancelDrainingPreSendError.roleNegotiationFailed(CoreError.wrap(error).message)
            }
            throw error
        }
    }

    func ping(timeout: TimeInterval = 5) async throws -> JSONValue {
        try await call("ping", params: [:], timeout: timeout)
    }

    func handoffStatus(timeout: TimeInterval = 5) async throws -> JSONValue {
        try await call("handoff_status", params: [:], timeout: timeout)
    }

    func enterDraining(timeout: TimeInterval = 10) async throws -> JSONValue {
        try await call("enter_draining", params: [:], timeout: timeout)
    }

    func cancelDraining(timeout: TimeInterval = 10) async throws -> JSONValue {
        try await call("cancel_draining", params: [:], timeout: timeout)
    }

    func prepareHandoff(timeout: TimeInterval = 30) async throws -> JSONValue {
        try await call("prepare_handoff", params: [:], timeout: timeout)
    }

    func close() {
        let waiting: [CheckedContinuation<JSONValue, Error>] = stateLock.withLock {
            guard !closed else { return [] }
            closed = true
            let all = Array(pending.values)
            pending.removeAll()
            return all
        }
        client.close()
        for c in waiting {
            c.resume(throwing: CoreError(kind: .network, message: "更新协调连接已关闭"))
        }
    }

    private func handleClose() {
        close()
    }

    private func handleLine(_ line: String) {
        guard let data = line.data(using: .utf8),
              let msg = try? JSONDecoder().decode(JSONValue.self, from: data),
              let id = msg["id"]?.intValue
        else { return }
        let cont: CheckedContinuation<JSONValue, Error>? = stateLock.withLock {
            pending.removeValue(forKey: id)
        }
        guard let cont else { return }
        if msg["ok"]?.boolValue == true {
            cont.resume(returning: msg["result"] ?? .object([:]))
        } else {
            cont.resume(throwing: CoreError(kind: .unsupported, message: msg["error"]?.stringValue ?? "后台协调指令失败"))
        }
    }

    private func call(_ op: String, params: [String: Any], timeout: TimeInterval) async throws -> JSONValue {
        let id: Int = stateLock.withLock {
            nextID += 1
            return nextID
        }
        let payload: [String: Any] = ["id": id, "op": op, "params": params]
        var encoded = try JSONSerialization.data(withJSONObject: payload)
        encoded.append(0x0A)
        let wireData = encoded
        return try await withCheckedThrowingContinuation { continuation in
            let registered: Bool = stateLock.withLock {
                guard !closed else { return false }
                pending[id] = continuation
                return true
            }
            guard registered else {
                continuation.resume(throwing: CoreError(kind: .network, message: "更新协调连接已关闭"))
                return
            }
            Task { [weak self] in
                try? await Task.sleep(for: .seconds(timeout))
                guard let self else { return }
                let expired: CheckedContinuation<JSONValue, Error>? = self.stateLock.withLock {
                    self.pending.removeValue(forKey: id)
                }
                expired?.resume(throwing: CoreError(kind: .network, message: "后台协调指令超时"))
            }
            client.sendAsync(wireData, timeout: min(timeout, 5)) { [weak self] sendError in
                guard let sendError, let self else { return }
                let failed: CheckedContinuation<JSONValue, Error>? = self.stateLock.withLock {
                    self.pending.removeValue(forKey: id)
                }
                failed?.resume(throwing: sendError)
            }
        }
    }
}

// MARK: - Safe Unix Domain Socket Path Resolution (R11 / S2.30)

private enum DaemonPathSecurity {
    static func resolveSafeUnixSocketPath(profileDir: URL) throws -> String {
        let profileId = profileDir.path
        let hash = SHA256.hash(data: Data(profileId.utf8)).map { String(format: "%02x", $0) }.joined()
        let primaryDir = profileDir.appendingPathComponent("daemon", isDirectory: true)
        if let primary = try checkCandidate(dir: primaryDir, socketName: "d.sock") {
            return primary
        }
        let prefix10 = String(hash.prefix(10))
        let suffix6 = String(hash.dropFirst(10).prefix(6))
        let fallbackDir = FileManager.default.temporaryDirectory.appendingPathComponent("nb-\(prefix10)", isDirectory: true)
        if let fallback = try checkCandidate(dir: fallbackDir, socketName: "\(suffix6).sock") {
            return fallback
        }
        throw CoreError(kind: .unsupported, message: "IPC 套接字路径超过 \(maxUnixSocketUtf8Bytes) 字节限制")
    }

    private static func checkCandidate(dir: URL, socketName: String) throws -> String? {
        let fm = FileManager.default
        if fm.fileExists(atPath: dir.path) {
            var st = stat()
            guard lstat(dir.path, &st) == 0,
                  (st.st_mode & S_IFMT) == S_IFDIR,
                  st.st_uid == getuid()
            else {
                throw CoreError(kind: .unsupported, message: "拒绝使用不安全或非当前用户的 IPC 目录")
            }
        }
        try fm.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: dir.path)
        let realDir = dir.resolvingSymlinksInPath().standardizedFileURL
        let full = realDir.appendingPathComponent(socketName).path
        if fm.fileExists(atPath: full) {
            var st = stat()
            if lstat(full, &st) == 0 {
                let kind = st.st_mode & S_IFMT
                if kind == S_IFLNK || kind != S_IFSOCK || st.st_uid != getuid() {
                    throw CoreError(kind: .unsupported, message: "拒绝连接不安全的 IPC 套接字")
                }
            }
        }
        if full.utf8.count > maxUnixSocketUtf8Bytes {
            return nil
        }
        return full
    }
}

// MARK: - Darwin OS-Authenticated Unix Socket IPC Client (R11 / S2.22 / S2.28 / R2.03)

private final class DaemonUnixIpcClient: @unchecked Sendable {
    /// Unified single-owner descriptor lifecycle box (R2.03):
    /// Guarantees `Darwin.close(fd)` runs EXACTLY ONCE strictly AFTER BOTH `readSourceCanceled == true`
    /// AND `activeWrites == 0`, so a closed fd can NEVER be reused while an async `Darwin.write`/`poll` is in flight!
    private final class FdLifecycle: @unchecked Sendable {
        let fd: Int32
        let generation: UInt64
        private let lock = NSLock()
        private var closed = false
        private var readSourceCanceled = false
        private var activeWrites = 0
        private var fdClosed = false

        init(fd: Int32, generation: UInt64) {
            self.fd = fd
            self.generation = generation
        }

        var isConnected: Bool { lock.withLock { !closed && !fdClosed } }

        func beginWrite(expectedGeneration: UInt64) -> Int32? {
            lock.withLock {
                guard !closed, !fdClosed, generation == expectedGeneration else { return nil }
                activeWrites += 1
                return fd
            }
        }

        func endWrite() {
            let shouldClose: Bool = lock.withLock {
                activeWrites = max(0, activeWrites - 1)
                guard closed, readSourceCanceled, activeWrites == 0, !fdClosed else { return false }
                fdClosed = true
                return true
            }
            if shouldClose {
                Darwin.close(fd)
            }
        }

        func markClosedAndShutdown() -> Bool {
            lock.withLock {
                guard !closed else { return false }
                closed = true
                if !fdClosed {
                    _ = Darwin.shutdown(fd, SHUT_RDWR)
                }
                return true
            }
        }

        func markReadSourceCanceled() {
            let shouldClose: Bool = lock.withLock {
                readSourceCanceled = true
                guard closed, activeWrites == 0, !fdClosed else { return false }
                fdClosed = true
                return true
            }
            if shouldClose {
                Darwin.close(fd)
            }
        }
    }

    /// Swift 6 Sendable locked generation counter (`S3.31`: eliminates nonisolated mutable `static var`).
    private final class LockedGenerationCounter: @unchecked Sendable {
        private let lock = NSLock()
        private var value: UInt64 = 0

        func next() -> UInt64 {
            lock.withLock {
                value &+= 1
                return value
            }
        }
    }

    private static let generationCounter = LockedGenerationCounter()

    let serverPID: pid_t
    private let lifecycle: FdLifecycle
    private let source: DispatchSourceRead
    private let writeQueue = DispatchQueue(label: "cn.nexorai.nexbot.daemon-ipc.write")

    var isConnected: Bool { lifecycle.isConnected }

    /// Connects and verifies peer identity strictly off `@MainActor` (S2.22 / S2.28).
    static func connect(
        socketPath: String,
        expectedServerExecutable: String?,
        expectedServerTeamID: String?,
        requireCodeSignature: Bool,
        onLine: @escaping @MainActor (String) -> Void,
        onClose: @escaping @MainActor (DaemonUnixIpcClient) -> Void
    ) async throws -> DaemonUnixIpcClient {
        try await Task.detached(priority: .userInitiated) {
            try DaemonUnixIpcClient(
                socketPath: socketPath,
                expectedServerExecutable: expectedServerExecutable,
                expectedServerTeamID: expectedServerTeamID,
                requireCodeSignature: requireCodeSignature,
                onLine: onLine,
                onClose: onClose
            )
        }.value
    }

    private init(
        socketPath: String,
        expectedServerExecutable: String?,
        expectedServerTeamID: String?,
        requireCodeSignature: Bool,
        onLine: @escaping @MainActor (String) -> Void,
        onClose: @escaping @MainActor (DaemonUnixIpcClient) -> Void
    ) throws {
        guard socketPath.utf8.count <= maxUnixSocketUtf8Bytes else {
            throw CoreError(kind: .unsupported, message: "IPC 套接字路径超长")
        }
        let sock = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard sock >= 0 else {
            throw CoreError(kind: .network, message: "无法创建 IPC 套接字")
        }

        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        addr.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        let pathBytes = Array(socketPath.utf8)
        let maxPathLen = MemoryLayout.size(ofValue: addr.sun_path)
        guard pathBytes.count < maxPathLen else {
            Darwin.close(sock)
            throw CoreError(kind: .unsupported, message: "IPC 套接字路径超长")
        }
        withUnsafeMutablePointer(to: &addr.sun_path) { ptr in
            ptr.withMemoryRebound(to: UInt8.self, capacity: maxPathLen) { buf in
                for i in 0..<pathBytes.count { buf[i] = pathBytes[i] }
                buf[pathBytes.count] = 0
            }
        }

        let connectRes = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.connect(sock, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard connectRes == 0 else {
            Darwin.close(sock)
            throw CoreError(kind: .network, message: "无法连接后台 IPC")
        }

        // Mandatory reverse server-peer verification BEFORE sending any byte (R11 / S2.28).
        guard let verifiedPid = Self.verifyServerPeer(
            fd: sock,
            expectedExecutable: expectedServerExecutable,
            expectedTeamID: expectedServerTeamID,
            requireCodeSignature: requireCodeSignature
        ) else {
            Darwin.close(sock)
            throw CoreError(kind: .unsupported, message: "后台服务身份校验失败")
        }

        // Fail connection setup immediately if O_NONBLOCK cannot be enabled (R2.03).
        let flags = fcntl(sock, F_GETFL, 0)
        guard flags >= 0, fcntl(sock, F_SETFL, flags | O_NONBLOCK) == 0 else {
            Darwin.close(sock)
            throw CoreError(kind: .network, message: "无法设置 IPC 套接字非阻塞模式")
        }

        let generation = Self.generationCounter.next()
        let lifecycle = FdLifecycle(fd: sock, generation: generation)
        self.lifecycle = lifecycle
        self.serverPID = verifiedPid

        let readQueue = DispatchQueue(label: "cn.nexorai.nexbot.daemon-ipc.read")
        let readSource = DispatchSource.makeReadSource(fileDescriptor: sock, queue: readQueue)
        self.source = readSource

        let buffer = LineBuffer()
        readSource.setEventHandler { [weak self] in
            guard let self, lifecycle.isConnected else { return }
            var chunk = [UInt8](repeating: 0, count: 8192)
            while lifecycle.isConnected {
                let n = Darwin.read(sock, &chunk, chunk.count)
                if n > 0 {
                    for line in buffer.lines(appending: Data(chunk[0..<n])) {
                        DispatchQueue.main.async { MainActor.assumeIsolated { onLine(line) } }
                    }
                } else if n == 0 {
                    self.close()
                    DispatchQueue.main.async { MainActor.assumeIsolated { onClose(self) } }
                    return
                } else {
                    if errno == EAGAIN || errno == EWOULDBLOCK { return }
                    self.close()
                    DispatchQueue.main.async { MainActor.assumeIsolated { onClose(self) } }
                    return
                }
            }
        }
        readSource.setCancelHandler {
            lifecycle.markReadSourceCanceled()
        }
        readSource.resume()
    }

    /// Bounded, non-blocking write dispatched strictly off `@MainActor` with connection-generation & fd ownership lock (S2.22 / R2.03).
    func sendAsync(_ data: Data, timeout: TimeInterval, completion: @escaping @Sendable (Error?) -> Void) {
        let lifecycle = self.lifecycle
        let expectedGen = lifecycle.generation
        writeQueue.async {
            guard let activeFd = lifecycle.beginWrite(expectedGeneration: expectedGen) else {
                completion(CoreError(kind: .network, message: "IPC 连接已关闭"))
                return
            }
            defer { lifecycle.endWrite() }
            let deadline = Date().addingTimeInterval(max(0.5, timeout))
            do {
                try data.withUnsafeBytes { rawBuf in
                    guard let base = rawBuf.baseAddress else { return }
                    var offset = 0
                    while offset < data.count {
                        guard lifecycle.isConnected else {
                            throw CoreError(kind: .network, message: "IPC 连接已关闭")
                        }
                        let written = Darwin.write(activeFd, base.advanced(by: offset), data.count - offset)
                        if written > 0 {
                            offset += written
                        } else if written < 0 && errno == EINTR {
                            continue
                        } else if written < 0 && (errno == EAGAIN || errno == EWOULDBLOCK) {
                            let remainingMs = Int32(max(0, min(100, deadline.timeIntervalSinceNow * 1000)))
                            if remainingMs <= 0 {
                                throw CoreError(kind: .network, message: "后台 IPC 写入超时")
                            }
                            var pfd = pollfd(fd: activeFd, events: Int16(POLLOUT), revents: 0)
                            let pr = Darwin.poll(&pfd, 1, remainingMs)
                            if pr < 0 && errno != EINTR {
                                throw CoreError(kind: .network, message: "后台 IPC 写入中断")
                            }
                            if (pfd.revents & Int16(POLLERR | POLLHUP | POLLNVAL)) != 0 {
                                throw CoreError(kind: .network, message: "后台 IPC 对端已断开")
                            }
                            if Date() >= deadline {
                                throw CoreError(kind: .network, message: "后台 IPC 写入超时")
                            }
                        } else {
                            throw CoreError(kind: .network, message: "无法发送后台指令")
                        }
                    }
                }
                completion(nil)
            } catch {
                completion(error)
            }
        }
    }

    func close() {
        if lifecycle.markClosedAndShutdown() {
            source.cancel()
        }
    }

    private static func verifyServerPeer(fd: Int32, expectedExecutable: String?, expectedTeamID: String?, requireCodeSignature: Bool) -> pid_t? {
        var peerUid: uid_t = 0
        var peerGid: gid_t = 0
        guard getpeereid(fd, &peerUid, &peerGid) == 0, peerUid == getuid() else { return nil }

        var peerPid: pid_t = 0
        var pidLen = socklen_t(MemoryLayout<pid_t>.size)
        guard getsockopt(fd, darwinSolLocal, darwinLocalPeerPid, &peerPid, &pidLen) == 0, peerPid > 1 else { return nil }

        if let expectedExecutable, !expectedExecutable.isEmpty {
            var pathBuf = [CChar](repeating: 0, count: 4096)
            let len = proc_pidpath(peerPid, &pathBuf, UInt32(pathBuf.count))
            guard len > 0 else { return nil }
            let actualPath = URL(fileURLWithPath: String(cString: pathBuf)).resolvingSymlinksInPath().standardizedFileURL.path
            guard actualPath.caseInsensitiveCompare(expectedExecutable) == .orderedSame else { return nil }
        }

        if requireCodeSignature || (expectedTeamID?.isEmpty == false) {
            var guest: SecCode?
            let attrs = [kSecGuestAttributePid: NSNumber(value: peerPid)] as CFDictionary
            guard SecCodeCopyGuestWithAttributes(nil, attrs, SecCSFlags(), &guest) == errSecSuccess, let guest else { return nil }
            guard SecCodeCheckValidity(guest, SecCSFlags(), nil) == errSecSuccess else { return nil }
            if let expectedTeamID, !expectedTeamID.isEmpty {
                var staticCode: SecStaticCode?
                guard SecCodeCopyStaticCode(guest, SecCSFlags(), &staticCode) == errSecSuccess, let staticCode else { return nil }
                var info: CFDictionary?
                guard SecCodeCopySigningInformation(staticCode, SecCSFlags(rawValue: UInt32(kSecCSSigningInformation)), &info) == errSecSuccess,
                      let dict = info as? [String: Any],
                      let team = dict[kSecCodeInfoTeamIdentifier as String] as? String,
                      team == expectedTeamID
                else { return nil }
            }
        }

        return peerPid
    }
}

// MARK: - Profile Control Ledger & Offline F01 Stop Channel (S2.10 / S2.11: 100% aligned with `daemon-locks.ts`)

private struct ProfileControlLedger: Sendable {
    private static let validDesiredStates: Set<String> = [
        "active", "stopping", "stopped_by_user", "logged_out", "revoked", "draining",
    ]

    struct ClearSessionTarget: Codable, Sendable {
        var mode: String
        var origin: String?
        var coreId: String?
        var sessionId: String?
        var loginGeneration: Int?
        var tokenVersion: Int?
    }

    struct StopCondition: Codable, Sendable {
        var origin: String?
        var coreId: String?
        var sessionId: String?
        var loginGeneration: Int
        var tokenVersion: Int
    }

    struct CancelRestoreState: Codable, Sendable {
        var desiredState: String
        var targetStopState: String?
        var cleanupCompletedSeq: Int
        var cleanupOutcome: String
    }

    struct DesiredState: Codable, Sendable {
        var version: Int
        var desiredState: String
        var targetStopState: String?
        var commandSeq: Int
        var loginGeneration: Int
        var tokenVersion: Int?
        var scopeKey: String?
        var pendingCleanup: [JSONValue]
        var cleanupCompletedSeq: Int
        var cleanupOutcome: String
        var unverifiedTargets: [JSONValue]
        var clearSessionTarget: ClearSessionTarget?
        var stopCondition: StopCondition?
        var cancelRestore: CancelRestoreState?
        var updatedAt: Double
        var updatedByPid: Int?
        var reason: String?

        init() {
            version = 1
            desiredState = "active"
            targetStopState = nil
            commandSeq = 0
            loginGeneration = 0
            tokenVersion = 0
            scopeKey = nil
            pendingCleanup = []
            cleanupCompletedSeq = 0
            cleanupOutcome = "none"
            unverifiedTargets = []
            clearSessionTarget = nil
            stopCondition = nil
            cancelRestore = nil
            updatedAt = Date().timeIntervalSince1970 * 1000
            updatedByPid = nil
            reason = nil
        }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            let v = try c.decode(Int.self, forKey: .version)
            guard v == 1 else { throw DecodingError.dataCorruptedError(forKey: .version, in: c, debugDescription: "Unsupported ledger version") }
            let ds = try c.decode(String.self, forKey: .desiredState)
            guard ProfileControlLedger.validDesiredStates.contains(ds) else {
                throw DecodingError.dataCorruptedError(forKey: .desiredState, in: c, debugDescription: "Invalid desiredState")
            }
            let seq = try c.decode(Int.self, forKey: .commandSeq)
            let comp = try c.decodeIfPresent(Int.self, forKey: .cleanupCompletedSeq) ?? 0
            guard seq >= 0, comp >= 0 else {
                throw DecodingError.dataCorruptedError(forKey: .commandSeq, in: c, debugDescription: "Negative sequence")
            }
            version = v
            desiredState = ds
            targetStopState = try c.decodeIfPresent(String.self, forKey: .targetStopState)
            commandSeq = seq
            loginGeneration = try c.decodeIfPresent(Int.self, forKey: .loginGeneration) ?? 0
            tokenVersion = try c.decodeIfPresent(Int.self, forKey: .tokenVersion) ?? 0
            scopeKey = try c.decodeIfPresent(String.self, forKey: .scopeKey)
            pendingCleanup = try c.decodeIfPresent([JSONValue].self, forKey: .pendingCleanup) ?? []
            cleanupCompletedSeq = comp
            cleanupOutcome = try c.decodeIfPresent(String.self, forKey: .cleanupOutcome) ?? "none"
            unverifiedTargets = try c.decodeIfPresent([JSONValue].self, forKey: .unverifiedTargets) ?? []
            clearSessionTarget = try c.decodeIfPresent(ClearSessionTarget.self, forKey: .clearSessionTarget)
            stopCondition = try c.decodeIfPresent(StopCondition.self, forKey: .stopCondition)
            cancelRestore = try c.decodeIfPresent(CancelRestoreState.self, forKey: .cancelRestore)
            updatedAt = try c.decodeIfPresent(Double.self, forKey: .updatedAt) ?? 0
            updatedByPid = try c.decodeIfPresent(Int.self, forKey: .updatedByPid)
            reason = try c.decodeIfPresent(String.self, forKey: .reason)
        }

        static let unscopedStopLedgerReason = "stop ledger lacks target scopeKey; refused cross-account cleanup sweep"

        var isStopDesired: Bool {
            desiredState == "stopping" || desiredState == "stopped_by_user" || desiredState == "logged_out" || desiredState == "revoked"
        }

        var needsCleanupOnly: Bool {
            desiredState == "stopping" || (isStopDesired && cleanupCompletedSeq < commandSeq)
        }

        var isUnscopedUserStopDeadlock: Bool {
            desiredState == "stopping" &&
            targetStopState == "stopped_by_user" &&
            scopeKey == nil &&
            pendingCleanup.isEmpty &&
            clearSessionTarget == nil &&
            cleanupOutcome == "partial_unknown" &&
            !unverifiedTargets.isEmpty &&
            unverifiedTargets.allSatisfy { item in
                guard case .object(let dict) = item,
                      let kindVal = dict["kind"],
                      let reasonVal = dict["reason"],
                      case .string(let kind) = kindVal,
                      case .string(let reason) = reasonVal else {
                    return false
                }
                return kind == "scope_unverifiable" && reason == Self.unscopedStopLedgerReason
            }
        }
    }

    /// Exact schema of `LockOwnerRecord` in `server/personal-os/daemon-locks.ts` (S2.11).
    /// Custom `encode(to:)` ALWAYS writes explicit JSON `null` for `processCreateTime` and `boot`
    /// and normalizes `boot` to lowercase for exact cross-language parity with Node.
    private struct LockOwnerRecord: Codable {
        let version: Int
        let purpose: String
        let pid: Int32
        let processCreateTime: String?
        let host: String
        let token: String
        let createdAt: Double
        let boot: String?
        let uptime: Int

        private enum CodingKeys: String, CodingKey {
            case version, purpose, pid, processCreateTime, host, token, createdAt, boot, uptime
        }

        func encode(to encoder: Encoder) throws {
            var c = encoder.container(keyedBy: CodingKeys.self)
            try c.encode(version, forKey: .version)
            try c.encode(purpose, forKey: .purpose)
            try c.encode(pid, forKey: .pid)
            if let ct = processCreateTime { try c.encode(ct, forKey: .processCreateTime) }
            else { try c.encodeNil(forKey: .processCreateTime) }
            try c.encode(host, forKey: .host)
            try c.encode(token, forKey: .token)
            try c.encode(createdAt, forKey: .createdAt)
            if let b = boot?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(), !b.isEmpty {
                try c.encode(b, forKey: .boot)
            } else {
                try c.encodeNil(forKey: .boot)
            }
            try c.encode(uptime, forKey: .uptime)
        }

        var isValid: Bool {
            version == 1 &&
            (purpose == "runtime" || purpose == "control") &&
            pid > 0 &&
            !host.isEmpty &&
            UUID(uuidString: token) != nil &&
            createdAt.isFinite && createdAt > 0 &&
            uptime >= 0
        }
    }

    /// Exact schema of `ReaperOwnerRecord` in `server/personal-os/daemon-locks.ts` (S2.11).
    private struct ReaperOwnerRecord: Codable {
        let version: Int
        let purpose: String
        let pid: Int32
        let processCreateTime: String?
        let host: String
        let token: String
        let createdAt: Double
        let boot: String?
        let uptime: Int
        let targetToken: String

        private enum CodingKeys: String, CodingKey {
            case version, purpose, pid, processCreateTime, host, token, createdAt, boot, uptime, targetToken
        }

        func encode(to encoder: Encoder) throws {
            var c = encoder.container(keyedBy: CodingKeys.self)
            try c.encode(version, forKey: .version)
            try c.encode(purpose, forKey: .purpose)
            try c.encode(pid, forKey: .pid)
            if let ct = processCreateTime { try c.encode(ct, forKey: .processCreateTime) }
            else { try c.encodeNil(forKey: .processCreateTime) }
            try c.encode(host, forKey: .host)
            try c.encode(token, forKey: .token)
            try c.encode(createdAt, forKey: .createdAt)
            if let b = boot?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(), !b.isEmpty {
                try c.encode(b, forKey: .boot)
            } else {
                try c.encodeNil(forKey: .boot)
            }
            try c.encode(uptime, forKey: .uptime)
            try c.encode(targetToken, forKey: .targetToken)
        }

        var asLockOwner: LockOwnerRecord {
            LockOwnerRecord(
                version: version,
                purpose: purpose,
                pid: pid,
                processCreateTime: processCreateTime,
                host: host,
                token: token,
                createdAt: createdAt,
                boot: boot,
                uptime: uptime
            )
        }
    }

    /// In-process per-canonical-lock-path reclaim serializer & failed-unlink token registry (S2.12).
    private final class ReclaimCoordinator: @unchecked Sendable {
        static let shared = ReclaimCoordinator()
        private let mapLock = NSLock()
        private var pathLocks: [String: NSLock] = [:]
        private var retryableTokens: [String: String] = [:]
        private var retryableOwnerTokens: [String: String] = [:]

        func withPathLock<T>(_ canonicalPath: String, _ body: () throws -> T) throws -> T {
            let lock: NSLock = mapLock.withLock {
                if let existing = pathLocks[canonicalPath] { return existing }
                let created = NSLock()
                pathLocks[canonicalPath] = created
                return created
            }
            lock.lock()
            defer { lock.unlock() }
            return try body()
        }

        func retryableToken(for key: String) -> String? {
            mapLock.withLock { retryableTokens[key] }
        }

        func setRetryableToken(_ token: String, for key: String) {
            mapLock.withLock { retryableTokens[key] = token }
        }

        func clearRetryableToken(for key: String) {
            mapLock.withLock { _ = retryableTokens.removeValue(forKey: key) }
        }

        func retryableOwnerToken(for canonicalPath: String) -> String? {
            mapLock.withLock { retryableOwnerTokens[canonicalPath] }
        }

        func setRetryableOwnerToken(_ token: String, for canonicalPath: String) {
            mapLock.withLock { retryableOwnerTokens[canonicalPath] = token }
        }

        func clearRetryableOwnerToken(for canonicalPath: String, matching token: String? = nil) {
            mapLock.withLock {
                if let token {
                    if retryableOwnerTokens[canonicalPath] == token {
                        retryableOwnerTokens.removeValue(forKey: canonicalPath)
                    }
                } else {
                    retryableOwnerTokens.removeValue(forKey: canonicalPath)
                }
            }
        }
    }

    let profileDir: URL
    var daemonDir: URL { profileDir.appendingPathComponent("daemon", isDirectory: true) }
    var runtimeLockURL: URL { daemonDir.appendingPathComponent("runtime.lock") }
    var controlLockURL: URL { daemonDir.appendingPathComponent("control.lock") }
    var desiredStateURL: URL { daemonDir.appendingPathComponent("desired-state.json") }

    private static func currentBootSessionID() -> String? {
        var size = 0
        guard sysctlbyname("kern.bootsessionuuid", nil, &size, nil, 0) == 0, size > 1 else { return nil }
        var buf = [CChar](repeating: 0, count: size)
        guard sysctlbyname("kern.bootsessionuuid", &buf, &size, nil, 0) == 0 else { return nil }
        let value = String(cString: buf).trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return value.isEmpty ? nil : value
    }

    private static func currentHostName() -> String {
        var buf = [CChar](repeating: 0, count: 256)
        if gethostname(&buf, buf.count) == 0 {
            let h = String(cString: buf).trimmingCharacters(in: .whitespacesAndNewlines)
            if !h.isEmpty { return h }
        }
        return ProcessInfo.processInfo.hostName
    }

    private static func currentUptimeMs() -> Int {
        max(0, Int(ProcessInfo.processInfo.systemUptime * 1000))
    }

    /// Reads process start time via `proc_pidinfo(PROC_PIDTBSDINFO)` formatted identically to UTC `ps -o lstart=` (S2.11).
    private static func readProcessCreateTime(pid: Int32) -> String? {
        guard pid > 0 else { return nil }
        var info = proc_bsdinfo()
        let size = Int32(MemoryLayout<proc_bsdinfo>.size)
        let res = proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, size)
        guard res == size else { return nil }
        let startDate = Date(timeIntervalSince1970: Double(info.pbi_start_tvsec))
        let fmt = DateFormatter()
        fmt.locale = Locale(identifier: "en_US_POSIX")
        fmt.timeZone = TimeZone(secondsFromGMT: 0)
        fmt.dateFormat = "EEE MMM d HH:mm:ss yyyy"
        return fmt.string(from: startDate)
    }

    private static func parseUtcStartEpoch(_ text: String?) -> TimeInterval? {
        guard let raw = text?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty else { return nil }
        let normalized = raw.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        let fmt = DateFormatter()
        fmt.locale = Locale(identifier: "en_US_POSIX")
        fmt.timeZone = TimeZone(secondsFromGMT: 0)
        fmt.dateFormat = "EEE MMM d HH:mm:ss yyyy"
        return fmt.date(from: normalized)?.timeIntervalSince1970
    }

    private static func sameStartTime(_ a: String?, _ b: String?) -> Bool? {
        guard let ea = parseUtcStartEpoch(a), let eb = parseUtcStartEpoch(b) else { return nil }
        return abs(ea - eb) <= 1.0
    }

    private static func assertNotSymlink(_ url: URL) throws {
        var st = stat()
        if lstat(url.path, &st) == 0 {
            if (st.st_mode & S_IFMT) == S_IFLNK {
                throw CoreError(kind: .unsupported, message: "拒绝使用符号链接状态文件：\(url.lastPathComponent)")
            }
        } else if errno != ENOENT {
            throw CoreError(kind: .unsupported, message: "无法检查状态文件：\(url.lastPathComponent)")
        }
    }

    private static func isLockOwnerAlive(_ rec: LockOwnerRecord) -> Bool {
        // Different host: treat as alive conservatively so we never reap another host's lock.
        if rec.host.caseInsensitiveCompare(currentHostName()) != .orderedSame { return true }
        guard rec.pid > 1 else { return false }
        if let recBoot = rec.boot, !recBoot.isEmpty,
           let curBoot = currentBootSessionID(),
           recBoot.caseInsensitiveCompare(curBoot) != .orderedSame {
            return false
        }
        if kill(rec.pid, 0) != 0 && errno == ESRCH { return false }
        if let expected = rec.processCreateTime,
           let actual = readProcessCreateTime(pid: rec.pid),
           let matches = sameStartTime(expected, actual),
           !matches {
            return false
        }
        return true
    }

    private func readLockRecordStrict(_ url: URL, expectedPurpose: String) throws -> LockOwnerRecord? {
        try Self.assertNotSymlink(url)
        let data: Data
        do {
            data = try Data(contentsOf: url)
        } catch let err as NSError where err.domain == NSCocoaErrorDomain && err.code == NSFileReadNoSuchFileError {
            return nil
        } catch {
            throw CoreError(kind: .unsupported, message: "无法读取锁文件 \(url.lastPathComponent)")
        }
        guard let rec = try? JSONDecoder().decode(LockOwnerRecord.self, from: data),
              rec.isValid,
              rec.purpose == expectedPurpose
        else {
            throw CoreError(kind: .unsupported, message: "锁文件 \(url.lastPathComponent) 已损坏")
        }
        return rec
    }

    private func readReaperRecordStrict(_ url: URL, expectedPurpose: String, targetToken: String) throws -> ReaperOwnerRecord? {
        try Self.assertNotSymlink(url)
        let data: Data
        do {
            data = try Data(contentsOf: url)
        } catch let err as NSError where err.domain == NSCocoaErrorDomain && err.code == NSFileReadNoSuchFileError {
            return nil
        } catch {
            throw CoreError(kind: .unsupported, message: "无法读取锁回收记录")
        }
        guard let rec = try? JSONDecoder().decode(ReaperOwnerRecord.self, from: data),
              rec.asLockOwner.isValid,
              rec.purpose == expectedPurpose,
              rec.targetToken == targetToken
        else {
            throw CoreError(kind: .unsupported, message: "锁回收记录已损坏")
        }
        return rec
    }

    /// Strict desired-state read: returns default ONLY on `ENOENT`; THROWS on corrupt JSON or read error (S2.10).
    func readDesiredStateStrict() throws -> DesiredState {
        try Self.assertNotSymlink(desiredStateURL)
        let data: Data
        do {
            data = try Data(contentsOf: desiredStateURL)
        } catch let err as NSError where err.domain == NSCocoaErrorDomain && err.code == NSFileReadNoSuchFileError {
            return DesiredState()
        } catch {
            throw CoreError(kind: .unsupported, message: "无法读取后台状态账本")
        }
        do {
            return try JSONDecoder().decode(DesiredState.self, from: data)
        } catch {
            throw CoreError(kind: .unsupported, message: "后台状态账本已损坏，已阻止恢复")
        }
    }

    static func readProcessCreateTimePublic(pid: Int32) -> String? {
        readProcessCreateTime(pid: pid)
    }

    static func sameStartTimePublic(_ a: String?, _ b: String?) -> Bool? {
        sameStartTime(a, b)
    }

    static func isProcessExitedVerified(pid: Int32, expectedCreateTime: String?) -> Bool {
        guard pid > 1 else { return false }
        if kill(pid, 0) != 0 && errno == ESRCH { return true }
        if let expectedCreateTime, !expectedCreateTime.isEmpty,
           let actual = readProcessCreateTime(pid: pid),
           let same = sameStartTime(expectedCreateTime, actual),
           !same {
            // PID has been reused by a different process; original process has exited!
            return true
        }
        return false
    }

    /// Strict runtime.lock check returning owner metadata (pid + createTime) for Stage 3 update coordination.
    func inspectRuntimeLockStrict() throws -> (active: Bool, ownerPid: Int32?, ownerCreateTime: String?) {
        guard let rec = try readLockRecordStrict(runtimeLockURL, expectedPurpose: "runtime") else {
            return (false, nil, nil)
        }
        let alive = Self.isLockOwnerAlive(rec)
        return (alive, alive ? rec.pid : nil, alive ? rec.processCreateTime : nil)
    }

    /// Strict runtime.lock check: returns `false` ONLY on `ENOENT`; THROWS on corrupt lock file (S2.10).
    func isRuntimeLockActiveStrict() throws -> Bool {
        try inspectRuntimeLockStrict().active
    }

    func hasPersistedProfileState() -> Bool {
        let fm = FileManager.default
        var daemonStat = stat()
        if lstat(daemonDir.path, &daemonStat) != 0 {
            if errno == ENOENT {
                // Pre-Stage-2 profile: legacy `devices/` without a `daemon/` directory means no Stage 2
                // background daemon has ever run here, so missing `runtime.lock` is not a crashed residual.
                return false
            }
            return true
        }
        if fm.fileExists(atPath: desiredStateURL.path) { return true }
        if let daemonEntries = try? fm.contentsOfDirectory(atPath: daemonDir.path), !daemonEntries.isEmpty {
            return true
        }
        let devicesDir = profileDir.appendingPathComponent("devices", isDirectory: true)
        if let entries = try? fm.contentsOfDirectory(atPath: devicesDir.path), !entries.isEmpty {
            return true
        }
        return false
    }

    /// Fail-closed check: corrupt lock/ledger, live runtime.lock, pending cleanup, OR a crashed
    /// `active`/`draining` ledger with persisted state returns `true` so unsafe swap/resume is blocked (S2.10 / S2.24).
    func hasActiveBackgroundDaemon() -> Bool {
        do {
            if try isRuntimeLockActiveStrict() { return true }
            let state = try readDesiredStateStrict()
            if state.needsCleanupOnly { return true }
            if (state.desiredState == "active" || state.desiredState == "draining") && hasPersistedProfileState() {
                return true
            }
            return false
        } catch {
            return true
        }
    }

    /// Runs a short critical section under shared `control.lock` off `@MainActor` (S2.19 / S2.21 / S2.22).
    func withControlLockAsync<T: Sendable>(_ body: @Sendable @escaping () throws -> T) async throws -> T {
        try await Task.detached(priority: .userInitiated) {
            try FileManager.default.createDirectory(at: self.daemonDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            return try self.withControlLock(body)
        }.value
    }

    /// Submits a durable stop intent under short-held `control.lock` strictly OFF `@MainActor` (S2.10 / S2.11 / S2.21 / S2.22).
    /// When `maxLoginGeneration` / `maxTokenVersion` are set (auth-invalidation stop), returns `nil` without mutating the ledger
    /// if a newer login generation OR same-generation rotated token has already taken over!
    func submitStopIntentAsync(
        targetState: String,
        reason: String,
        maxLoginGeneration: Int? = nil,
        maxTokenVersion: Int? = nil,
        expectedCommandSeq: Int? = nil,
        clearSessionTarget: ClearSessionTarget? = nil,
        stopCondition: StopCondition? = nil
    ) async throws -> Int? {
        try await Task.detached(priority: .userInitiated) {
            try self.submitStopIntentSync(
                targetState: targetState,
                reason: reason,
                maxLoginGeneration: maxLoginGeneration,
                maxTokenVersion: maxTokenVersion,
                expectedCommandSeq: expectedCommandSeq,
                clearSessionTarget: clearSessionTarget,
                stopCondition: stopCondition
            )
        }.value
    }

    private func submitStopIntentSync(
        targetState: String,
        reason: String,
        maxLoginGeneration: Int? = nil,
        maxTokenVersion: Int? = nil,
        expectedCommandSeq: Int? = nil,
        clearSessionTarget: ClearSessionTarget? = nil,
        stopCondition: StopCondition? = nil
    ) throws -> Int? {
        try FileManager.default.createDirectory(at: daemonDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        return try withControlLock {
            var state = try readDesiredStateStrict()
            let effectiveStopCondition: StopCondition? = stopCondition ?? maxLoginGeneration.map {
                StopCondition(origin: nil, coreId: nil, sessionId: nil, loginGeneration: max(0, $0), tokenVersion: max(0, maxTokenVersion ?? 0))
            }
            let effectiveMaxGen = maxLoginGeneration ?? effectiveStopCondition?.loginGeneration
            let effectiveMaxVer = maxTokenVersion ?? effectiveStopCondition?.tokenVersion
            if let maxGen = effectiveMaxGen {
                if state.loginGeneration > maxGen {
                    return nil
                }
                if state.loginGeneration == maxGen,
                   let maxVer = effectiveMaxVer,
                   (state.tokenVersion ?? 0) > maxVer {
                    return nil
                }
            }
            if let expectedCommandSeq, state.commandSeq != expectedCommandSeq {
                return nil
            }
            // CRITICAL (S2.09 / R6.01):
            // - Unconditional stops MUST clear `stopCondition` & `cancelRestore`.
            // - A later conditional stop MUST NEVER weaken an unfinished unconditional stop or an already-started/unverified cleanup.
            // - A conditional stop submitted on top of an already-clean stopped state (`stopped_by_user`/`logged_out`/`revoked`)
            //   MUST record that stopped state in `cancelRestore` so cancelling it NEVER flips the ledger back to `"active"`!
            let priorUnfinishedUnconditional = state.needsCleanupOnly && state.stopCondition == nil
            let priorHasStartedOrUnverifiedCleanup =
                state.cleanupOutcome == "in_progress" ||
                state.cleanupOutcome == "partial_unknown" ||
                !state.pendingCleanup.isEmpty ||
                !state.unverifiedTargets.isEmpty
            func stopStateRank(_ s: String?) -> Int {
                switch s {
                case "logged_out": return 3
                case "revoked": return 2
                case "stopped_by_user": return 1
                default: return 0
                }
            }
            var nextStopCondition = effectiveStopCondition
            var nextCancelRestore: CancelRestoreState? = nil
            var nextTargetState = targetState
            if effectiveStopCondition == nil {
                nextStopCondition = nil
                nextCancelRestore = nil
            } else if priorUnfinishedUnconditional || priorHasStartedOrUnverifiedCleanup {
                nextStopCondition = nil
                nextCancelRestore = nil
                if stopStateRank(state.targetStopState) > stopStateRank(targetState) {
                    nextTargetState = state.targetStopState ?? targetState
                }
            } else if state.needsCleanupOnly {
                nextCancelRestore = state.cancelRestore
            } else if state.isStopDesired {
                let stoppedState =
                    (state.desiredState == "stopped_by_user" || state.desiredState == "logged_out" || state.desiredState == "revoked")
                        ? state.desiredState
                        : (state.targetStopState ?? "stopped_by_user")
                nextCancelRestore = CancelRestoreState(
                    desiredState: stoppedState,
                    targetStopState: state.targetStopState ?? stoppedState,
                    cleanupCompletedSeq: state.cleanupCompletedSeq,
                    cleanupOutcome: state.cleanupOutcome == "verified" ? "verified" : "none"
                )
            } else {
                nextCancelRestore = CancelRestoreState(
                    desiredState: "active",
                    targetStopState: nil,
                    cleanupCompletedSeq: state.cleanupCompletedSeq,
                    cleanupOutcome: "none"
                )
            }

            state.commandSeq += 1
            state.desiredState = "stopping"
            state.targetStopState = nextTargetState
            state.cleanupOutcome = "none"
            if let clearSessionTarget {
                state.clearSessionTarget = clearSessionTarget
            }
            state.stopCondition = nextStopCondition
            state.cancelRestore = nextCancelRestore
            // Preserve prior `state.unverifiedTargets` across stop retries until exact persisted proof clears them (S2.03)!
            state.updatedAt = Date().timeIntervalSince1970 * 1000
            state.updatedByPid = Int(ProcessInfo.processInfo.processIdentifier)
            state.reason = String(reason.prefix(256))
            try writeDesiredStateAtomicSync(state)
            return state.commandSeq
        }
    }

    /// Clears ONLY the permanent unscoped offline `stopped_by_user` deadlock (`scopeKey == nil`,
    /// no pending cleanup or session-clear targets) on an explicit interactive user launch.
    func clearUnscopedUserStopDeadlockAsync(expectedCommandSeq: Int) async throws -> Int? {
        try await Task.detached(priority: .userInitiated) {
            try self.clearUnscopedUserStopDeadlockSync(expectedCommandSeq: expectedCommandSeq)
        }.value
    }

    private func clearUnscopedUserStopDeadlockSync(expectedCommandSeq: Int) throws -> Int? {
        try FileManager.default.createDirectory(at: daemonDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        return try withControlLock {
            var state = try readDesiredStateStrict()
            guard state.commandSeq == expectedCommandSeq && state.isUnscopedUserStopDeadlock else {
                return nil
            }
            state.commandSeq += 1
            state.desiredState = "active"
            state.targetStopState = nil
            state.pendingCleanup = []
            state.cleanupCompletedSeq = state.commandSeq
            state.cleanupOutcome = "none"
            state.unverifiedTargets = []
            state.clearSessionTarget = nil
            state.stopCondition = nil
            state.cancelRestore = nil
            state.updatedAt = Date().timeIntervalSince1970 * 1000
            state.updatedByPid = Int(ProcessInfo.processInfo.processIdentifier)
            state.reason = "interactive_resume_unscoped_stop_deadlock"
            try writeDesiredStateAtomicSync(state)
            return state.commandSeq
        }
    }

    private func writeDesiredStateAtomicSync(_ state: DesiredState) throws {
        try Self.assertNotSymlink(desiredStateURL)
        let encoded = try JSONEncoder().encode(state)
        let tmp = daemonDir.appendingPathComponent("desired-state.\(ProcessInfo.processInfo.processIdentifier).\(UUID().uuidString.prefix(8)).tmp")
        let fd = open(tmp.path, O_CREAT | O_EXCL | O_WRONLY, 0o600)
        guard fd >= 0 else {
            throw CoreError(kind: .unsupported, message: "无法创建临时状态文件")
        }
        defer { Darwin.close(fd) }
        let wroteAll = encoded.withUnsafeBytes { raw -> Bool in
            guard let base = raw.baseAddress else { return true }
            var offset = 0
            while offset < encoded.count {
                let n = Darwin.write(fd, base.advanced(by: offset), encoded.count - offset)
                if n <= 0 { return false }
                offset += n
            }
            var nl: UInt8 = 0x0A
            _ = Darwin.write(fd, &nl, 1)
            return fsync(fd) == 0
        }
        guard wroteAll else {
            unlink(tmp.path)
            throw CoreError(kind: .unsupported, message: "写入后台状态账本失败")
        }
        // Strictly check atomic `rename()` return value — NEVER swallow failure (S2.10)!
        if rename(tmp.path, desiredStateURL.path) != 0 {
            let err = errno
            unlink(tmp.path)
            throw CoreError(kind: .unsupported, message: "原子提交后台状态账本失败 (\(err))")
        }
    }

    private func publishAtomic<T: Encodable>(targetURL: URL, record: T, token: String) throws -> Bool {
        let pid = ProcessInfo.processInfo.processIdentifier
        let candidate = targetURL.deletingLastPathComponent().appendingPathComponent("\(targetURL.lastPathComponent).cand-\(pid)-\(token)")
        let data = try JSONEncoder().encode(record)
        let fd = open(candidate.path, O_CREAT | O_EXCL | O_WRONLY, 0o600)
        guard fd >= 0 else {
            throw CoreError(kind: .unsupported, message: "无法创建锁候选文件")
        }
        let wrote = data.withUnsafeBytes { raw -> Bool in
            guard let base = raw.baseAddress else { return true }
            var offset = 0
            while offset < data.count {
                let n = Darwin.write(fd, base.advanced(by: offset), data.count - offset)
                if n <= 0 { return false }
                offset += n
            }
            var nl: UInt8 = 0x0A
            _ = Darwin.write(fd, &nl, 1)
            return fsync(fd) == 0
        }
        Darwin.close(fd)
        defer { unlink(candidate.path) }
        guard wrote else {
            throw CoreError(kind: .unsupported, message: "无法写入锁候选文件")
        }
        if link(candidate.path, targetURL.path) == 0 {
            return true
        }
        if errno == EEXIST { return false }
        throw CoreError(kind: .unsupported, message: "发布锁失败 (\(errno))")
    }

    /// Chained deterministic single-winner reaper election matching `daemon-locks.ts` byte-for-byte (S2.11 / S2.12).
    private func claimReaperAuthority(lockURL: URL, purpose: String, expected: LockOwnerRecord, reclaimKey: String) throws -> String? {
        let selfPid = ProcessInfo.processInfo.processIdentifier
        let selfStart = Self.readProcessCreateTime(pid: selfPid)
        let retryToken = ReclaimCoordinator.shared.retryableToken(for: reclaimKey)
        var reaperURL = lockURL.deletingLastPathComponent().appendingPathComponent("\(lockURL.lastPathComponent).reap-\(expected.token)")
        for _ in 0..<maxReaperGenerations {
            let candidate = ReaperOwnerRecord(
                version: 1,
                purpose: purpose,
                pid: selfPid,
                processCreateTime: selfStart,
                host: Self.currentHostName(),
                token: UUID().uuidString.lowercased(),
                createdAt: Date().timeIntervalSince1970 * 1000,
                boot: Self.currentBootSessionID(),
                uptime: Self.currentUptimeMs(),
                targetToken: expected.token
            )
            if try publishAtomic(targetURL: reaperURL, record: candidate, token: candidate.token) {
                return candidate.token
            }
            guard let current = try readReaperRecordStrict(reaperURL, expectedPurpose: purpose, targetToken: expected.token) else {
                continue
            }
            if current.host.caseInsensitiveCompare(Self.currentHostName()) != .orderedSame {
                throw CoreError(kind: .unsupported, message: "锁正在被其他主机回收")
            }
            // ONLY reuse a same-PID reaper record matching the exact operation token left by a PRIOR
            // finished attempt that failed unlink with EBUSY/EPERM/EACCES (never concurrent callers, S2.12).
            if let retryToken,
               current.token == retryToken,
               current.pid == selfPid,
               current.targetToken == expected.token,
               Self.sameStartTime(current.processCreateTime, selfStart) == true {
                return current.token
            }
            if Self.isLockOwnerAlive(current.asLockOwner) {
                return nil
            }
            let digest = SHA256.hash(data: Data(current.token.utf8)).map { String(format: "%02x", $0) }.joined()
            reaperURL = lockURL.deletingLastPathComponent().appendingPathComponent("\(lockURL.lastPathComponent).reap-\(expected.token)-\(digest.prefix(32))")
        }
        throw CoreError(kind: .unsupported, message: "超过锁回收链深度限制")
    }

    private func retireDeadControlOwner(_ expected: LockOwnerRecord) throws -> Bool {
        let canonical = controlLockURL.resolvingSymlinksInPath().standardizedFileURL.path.lowercased()
        let reclaimKey = "\(canonical)\0\(expected.token)"
        return try ReclaimCoordinator.shared.withPathLock(canonical) {
            guard let before = try readLockRecordStrict(controlLockURL, expectedPurpose: "control"),
                  before.token == expected.token
            else {
                ReclaimCoordinator.shared.clearRetryableToken(for: reclaimKey)
                return true
            }
            guard let claimedToken = try claimReaperAuthority(lockURL: controlLockURL, purpose: "control", expected: expected, reclaimKey: reclaimKey) else {
                return false
            }
            guard let current = try readLockRecordStrict(controlLockURL, expectedPurpose: "control"),
                  current.token == expected.token
            else {
                ReclaimCoordinator.shared.clearRetryableToken(for: reclaimKey)
                return true
            }
            if Self.isLockOwnerAlive(current) { return false }
            if unlink(controlLockURL.path) != 0 {
                let err = errno
                if err == ENOENT {
                    ReclaimCoordinator.shared.clearRetryableToken(for: reclaimKey)
                    return true
                }
                if err == EBUSY || err == EPERM || err == EACCES {
                    ReclaimCoordinator.shared.setRetryableToken(claimedToken, for: reclaimKey)
                    return false
                }
                throw CoreError(kind: .unsupported, message: "回收旧控制锁失败 (\(err))")
            }
            ReclaimCoordinator.shared.clearRetryableToken(for: reclaimKey)
            return true
        }
    }

    private func withControlLock<T>(_ body: () throws -> T) throws -> T {
        let deadline = Date().addingTimeInterval(5)
        let selfPid = ProcessInfo.processInfo.processIdentifier
        let selfStart = Self.readProcessCreateTime(pid: selfPid)
        let canonical = controlLockURL.resolvingSymlinksInPath().standardizedFileURL.path.lowercased()
        while Date() < deadline {
            let owner = LockOwnerRecord(
                version: 1,
                purpose: "control",
                pid: selfPid,
                processCreateTime: selfStart,
                host: Self.currentHostName(),
                token: UUID().uuidString.lowercased(),
                createdAt: Date().timeIntervalSince1970 * 1000,
                boot: Self.currentBootSessionID(),
                uptime: Self.currentUptimeMs()
            )
            if try publishAtomic(targetURL: controlLockURL, record: owner, token: owner.token) {
                var bodyError: Error?
                var bodyResult: T?
                do {
                    bodyResult = try body()
                } catch {
                    bodyError = error
                }
                // Release strictly by token match; NEVER swallow read/unlink failures and record exact finished
                // owner token so the next same-PID call can recover sequentially without touching active siblings (S2.12).
                var releaseError: Error?
                do {
                    if let cur = try readLockRecordStrict(controlLockURL, expectedPurpose: "control"),
                       cur.token == owner.token {
                        if unlink(controlLockURL.path) != 0 && errno != ENOENT {
                            let err = errno
                            ReclaimCoordinator.shared.setRetryableOwnerToken(owner.token, for: canonical)
                            releaseError = CoreError(kind: .unsupported, message: "释放控制锁失败 (\(err))")
                        } else {
                            ReclaimCoordinator.shared.clearRetryableOwnerToken(for: canonical, matching: owner.token)
                        }
                    } else {
                        ReclaimCoordinator.shared.clearRetryableOwnerToken(for: canonical, matching: owner.token)
                    }
                } catch {
                    ReclaimCoordinator.shared.setRetryableOwnerToken(owner.token, for: canonical)
                    releaseError = error
                }
                if let bodyError { throw bodyError }
                if let releaseError { throw releaseError }
                return bodyResult!
            }
            if let existing = try readLockRecordStrict(controlLockURL, expectedPurpose: "control") {
                if !Self.isLockOwnerAlive(existing) {
                    if try retireDeadControlOwner(existing) {
                        continue
                    }
                } else if existing.pid == selfPid,
                          let failedToken = ReclaimCoordinator.shared.retryableOwnerToken(for: canonical),
                          failedToken == existing.token {
                    // Retry conditional unlink ONLY for a prior finished same-PID release that failed (S2.12).
                    let recovered: Bool = try ReclaimCoordinator.shared.withPathLock(canonical) {
                        guard let latest = try readLockRecordStrict(controlLockURL, expectedPurpose: "control"),
                              latest.pid == selfPid,
                              latest.token == failedToken
                        else {
                            ReclaimCoordinator.shared.clearRetryableOwnerToken(for: canonical, matching: failedToken)
                            return true
                        }
                        if unlink(controlLockURL.path) == 0 || errno == ENOENT {
                            ReclaimCoordinator.shared.clearRetryableOwnerToken(for: canonical, matching: failedToken)
                            return true
                        }
                        return false
                    }
                    if recovered { continue }
                }
            }
            Thread.sleep(forTimeInterval: 0.025)
        }
        throw CoreError(kind: .unsupported, message: "无法获取控制状态锁，请稍后重试")
    }
}

private final class LineBuffer: @unchecked Sendable {
    private var data = Data()
    func lines(appending chunk: Data) -> [String] {
        data.append(chunk)
        var result: [String] = []
        while let newline = data.firstIndex(of: 0x0A) {
            result.append(String(decoding: data[data.startIndex..<newline], as: UTF8.self))
            data.removeSubrange(data.startIndex...newline)
        }
        return result
    }
}
