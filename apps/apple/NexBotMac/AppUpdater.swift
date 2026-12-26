import SwiftUI
import AppKit
import NexClientKit

/// Checks Core for a newer Mac build after sign-in and every six hours, downloads the DMG in the background
/// and offers it only once its size and SHA-256 match. Installing mounts the DMG, checks the app inside is
/// NexBot at the offered version, coordinates all registered background profiles safely, swaps the bundle via
/// single-syscall `RENAME_SWAP`, and relaunches the matching app.
@MainActor @Observable
final class AppUpdater {
    static let shared = AppUpdater()
    /// Immutable process-launch GUI bundle identity captured ONCE at startup (`S3.57`),
    /// NEVER re-read from `Bundle.main.bundleURL` on retry (so a still-running old GUI
    /// cannot impersonate a newly swapped on-disk `.app` at `/Applications/NexBot.app`!).
    private static let pinnedRunningIdentity: PinnedRunningAppIdentity = {
        let isFixture = LaunchOptions.current.fixture
        return PinnedRunningAppIdentity.captureAtLaunch(bundleURL: Bundle.main.bundleURL) { url in
            try AppUpdater.readBundleIdentity(appURL: url, isFixture: isFixture)
        }
    }()

    static func pinRunningIdentityAtLaunch() {
        _ = pinnedRunningIdentity
    }

    enum Status: Equatable { case idle, checking, current, downloading(String, Double?), ready(String), failed(String) }
    private(set) var status = Status.idle
    private(set) var installing = false
    private(set) var checkError: String?
    private(set) var localInstallError: String?
    private(set) var handoffBootDecision: UpdateHandoffBootDecision?
    private(set) var handoffBlockMessage: String?
    private(set) var handoffRecoveryCompleted = false
    @ObservationIgnored private var normalLaunchEntered = false
    @ObservationIgnored private var activeInstallHandoffId: String?
    @ObservationIgnored private var inFlightRecoveryTask: Task<UpdateHandoffBootDecision, Never>?
    @ObservationIgnored private var file: URL?
    @ObservationIgnored private var readyOffer: ClientUpdateOffer?
    @ObservationIgnored private var localCandidateVersion: String?
    @ObservationIgnored private var loop: Task<Void, Never>?
    @ObservationIgnored private var checking = false
    @ObservationIgnored private var remoteUpgradeProgressReporter: (@MainActor (String, Double) -> Void)?
    @ObservationIgnored private var remoteUpgradeLastProgress: Double = -1
    @ObservationIgnored private var remoteUpgradeInFlight = false
    let current = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? ""

    /// Mandatory startup gate (`S3.07` / `S3.20` / `S3.21` / `S3.34` / `S3.39` / `S3.40`):
    /// - Coalesces concurrent calls via `inFlightRecoveryTask` and skips redundant re-entry when normal launch already succeeded (unless `forceRetry == true`).
    /// - Refuses to overwrite or recover an active same-process `install()` (`activeInstallHandoffId != nil`).
    /// - Reads `handoff-journal.json` strictly via `UpdateHandoffJournal.readStrict` under cross-process `handoff.lock` BEFORE normal `device.attach` / `model.start`.
    @discardableResult
    func runStartupHandoffGate(
        forceRetry: Bool = false,
        onAllowNormalLaunch: @escaping @MainActor () async -> Void
    ) async -> UpdateHandoffBootDecision {
        if let existingTask = inFlightRecoveryTask {
            return await existingTask.value
        }
        if !forceRetry && normalLaunchEntered && handoffBlockMessage == nil {
            return handoffBootDecision ?? .allowNormalLaunch(finalPhase: nil, notice: nil)
        }
        if activeInstallHandoffId != nil {
            return .blockLaunch(phase: "coordinator_still_active", message: "当前进程正在执行更新交接，已暂停启动恢复核验")
        }

        let task = Task { @MainActor [weak self] () -> UpdateHandoffBootDecision in
            guard let self else {
                return .blockLaunch(phase: "blocked_unverified", message: "更新恢复协调器已释放")
            }
            let options = LaunchOptions.current
            let journalLoc: (url: URL, baseDir: URL)
            do {
                journalLoc = try Self.handoffJournalLocation(options: options)
            } catch {
                let msg = "无法定位更新交接日志目录，已阻止启动：\(CoreError.wrap(error).message)"
                self.handoffRecoveryCompleted = true
                self.handoffBlockMessage = msg
                self.handoffBootDecision = .blockLaunch(phase: "blocked_unverified", message: msg)
                self.checkError = msg
                self.status = .failed(msg)
                return .blockLaunch(phase: "blocked_unverified", message: msg)
            }

            // S3.57: Use the immutable launch-pinned running GUI identity (NEVER re-read `Bundle.main.bundleURL` on retry!).
            let pinnedIdentity = Self.pinnedRunningIdentity
            let targetBundle = URL(fileURLWithPath: pinnedIdentity.canonicalBundlePath)
            let selfPid = ProcessInfo.processInfo.processIdentifier
            let selfCreateTime = LocalDeviceController.readProcessCreateTimePublic(pid: selfPid)
            let env = UpdateHandoffRecoveryEnvironment(
                journalURL: journalLoc.url,
                allowedBaseDir: journalLoc.baseDir,
                currentAppBundlePath: pinnedIdentity.canonicalBundlePath,
                currentAppIdentity: pinnedIdentity.identity,
                relaunchArgs: options.updateRelaunchArguments(),
                currentProcessPid: Int(selfPid),
                currentProcessCreateTime: selfCreateTime,
                isSameProcessOperationActive: { [weak self] hid in
                    self?.activeInstallHandoffId == hid
                },
                acquireHandoffLock: { baseDir in
                    let handle = try await UpdateHandoffLockHandle.acquire(baseDir: baseDir)
                    return { handle.release() }
                },
                listRegisteredProfilesStrict: {
                    LocalDeviceController.shared.listRegisteredProfilesForRecovery()
                },
                isProfileStopPreempted: { profileDir in
                    try LocalDeviceController.isProfileStopPreempted(profileDir: URL(fileURLWithPath: profileDir))
                },
                inspectProfileLedger: { profileDir in
                    try LocalDeviceController.inspectProfileLedgerForRecovery(profileDir: URL(fileURLWithPath: profileDir))
                },
                inspectRuntimeLock: { profileDir in
                    let rec = try LocalDeviceController.inspectRuntimeLockRecord(profileDir: URL(fileURLWithPath: profileDir))
                    return RecoveryLockInspection(active: rec.active, ownerPid: rec.ownerPid, ownerCreateTime: rec.ownerCreateTime)
                },
                cancelDraining: { profileDir, appBundlePath in
                    let handle = try await LocalDeviceController.shared.connectCoordinatorIpc(
                        profileDir: URL(fileURLWithPath: profileDir),
                        appBundleURL: URL(fileURLWithPath: appBundlePath),
                        wrapPreSendErrors: true
                    )
                    defer { handle.close() }
                    let res = try await handle.cancelDraining()
                    return res["ok"]?.boolValue == true
                },
                cancelDrainingVerified: { profileDir, appBundlePath, expectedPid, expectedCreateTime in
                    try await LocalDeviceController.shared.cancelDrainingVerified(
                        profileDir: URL(fileURLWithPath: profileDir),
                        appBundleURL: URL(fileURLWithPath: appBundlePath),
                        expectedPid: expectedPid,
                        expectedCreateTime: expectedCreateTime
                    )
                },
                verifyBundleManifest: { appPath, manifestPath, expectedRootDigest in
                    let appURL = URL(fileURLWithPath: appPath)
                    let manifestURL = URL(fileURLWithPath: manifestPath)
                    guard FileManager.default.fileExists(atPath: appURL.appendingPathComponent("Contents/Info.plist").path) else {
                        throw CoreError(kind: .unsupported, message: "应用包缺少 Info.plist")
                    }
                    if !options.fixture {
                        _ = try Self.run("/usr/bin/codesign", ["--verify", "--deep", "--strict", appURL.path])
                    }
                    _ = try LocalDeviceController.verifyAppBundleExecutorManifest(
                        appURL: appURL,
                        manifestURL: manifestURL,
                        expectedRootDigest: expectedRootDigest,
                        isFixture: options.fixture
                    )
                },
                readAppBundleIdentity: { appPath in
                    try Self.readBundleIdentity(appURL: URL(fileURLWithPath: appPath), isFixture: options.fixture)
                },
                probeDaemonHealth: { profileDir, appBundlePath in
                    guard let probe = try? await LocalDeviceController.shared.connectCoordinatorIpc(
                        profileDir: URL(fileURLWithPath: profileDir),
                        appBundleURL: URL(fileURLWithPath: appBundlePath)
                    ) else {
                        return nil
                    }
                    defer { probe.close() }
                    // S3.94: Use shared `probeDaemonHealthOverIpc` so a post-connect `ping()` or `handoffStatus()`
                    // timeout returns `nil` (retryable!) rather than fabricating `localReady == false`!
                    return await UpdateHandoffLiveGate.probeDaemonHealthOverIpc(
                        fetchPing: { try await probe.ping() },
                        fetchHandoffStatus: { try await probe.handoffStatus() }
                    )
                },
                spawnDaemon: { profileDir, appBundlePath, manifestPath, expectedRootDigest in
                    let launched = try LocalDeviceController.shared.spawnDaemonForHandoff(
                        profileDir: URL(fileURLWithPath: profileDir),
                        appBundleURL: URL(fileURLWithPath: appBundlePath),
                        trustedManifestURL: URL(fileURLWithPath: manifestPath),
                        expectedRootDigest: expectedRootDigest
                    )
                    return RecoverySpawnedDaemon(pid: launched.pid, processCreateTime: launched.processCreateTime)
                },
                terminateProcessVerified: { pid, expectedCreateTime in
                    await LocalDeviceController.terminateProcessVerified(pid: pid, expectedCreateTime: expectedCreateTime)
                },
                isProcessExitedVerified: { pid, expectedCreateTime in
                    LocalDeviceController.isProcessExitedVerified(pid: pid, expectedCreateTime: expectedCreateTime)
                },
                restorePreviousAppBundle: { backupAppPath, targetAppPath, _ in
                    // S3.28: Single-kernel-syscall atomic directory swap (`Darwin.renamex_np(..., RENAME_SWAP)`)!
                    try AtomicBundleSwapper.swapBundles(
                        partner: URL(fileURLWithPath: backupAppPath),
                        target: URL(fileURLWithPath: targetAppPath)
                    )
                },
                relaunchAppBundle: { appPath, relaunchArgs in
                    let work = FileManager.default.temporaryDirectory.appendingPathComponent("NexBotRollbackRelaunch-\(UUID().uuidString)", isDirectory: true)
                    try FileManager.default.createDirectory(at: work, withIntermediateDirectories: true)
                    try Self.launchDetachedRelaunch(
                        work: work,
                        target: URL(fileURLWithPath: appPath),
                        relaunchArgs: relaunchArgs,
                        backupApp: nil,
                        isFixture: options.fixture
                    )
                },
                runScopedCleanupOnly: { profileDir in
                    try await LocalDeviceController.shared.runScopedCleanupOnly(
                        profileDir: URL(fileURLWithPath: profileDir),
                        appBundleURL: targetBundle,
                        checkHandoffJournal: false
                    )
                },
                runScopedCleanupOnlyTracked: { profileDir, onSpawned in
                    try await LocalDeviceController.shared.runScopedCleanupOnly(
                        profileDir: URL(fileURLWithPath: profileDir),
                        appBundleURL: targetBundle,
                        checkHandoffJournal: false,
                        onSpawned: onSpawned
                    )
                },
                runScopedCleanupOnlyWithReservation: { profileDir, reservationId, onSpawnedWithRes in
                    try await LocalDeviceController.shared.runScopedCleanupOnly(
                        profileDir: URL(fileURLWithPath: profileDir),
                        appBundleURL: targetBundle,
                        checkHandoffJournal: false,
                        reservationId: reservationId,
                        onSpawnedWithReservation: onSpawnedWithRes
                    )
                },
                cleanupArtifacts: { journal, removePreviousBackup in
                    let fm = FileManager.default
                    let targetURL = URL(fileURLWithPath: journal.authorizedCandidatePath)
                    let targetCanonical = targetURL.resolvingSymlinksInPath().standardizedFileURL.path
                    let parentDir = targetURL.deletingLastPathComponent()
                    let stagedCandidate = parentDir.appendingPathComponent(".NexBot-update-\(journal.handoffId).app")
                    let stagedCanonical = stagedCandidate.resolvingSymlinksInPath().standardizedFileURL.path
                    let legacyBackup = parentDir.appendingPathComponent(".NexBot-previous-\(journal.handoffId).app")
                    let prevURL = URL(fileURLWithPath: journal.previousVersionPath).standardizedFileURL
                    let prevCanonical = prevURL.resolvingSymlinksInPath().standardizedFileURL.path
                    if removePreviousBackup || prevCanonical != stagedCanonical {
                        try? fm.removeItem(at: stagedCandidate)
                    }
                    try? fm.removeItem(at: URL(fileURLWithPath: stagedCandidate.path + ".open-failed"))
                    try? fm.removeItem(at: URL(fileURLWithPath: stagedCandidate.path + ".detach-failed"))
                    if removePreviousBackup {
                        try? fm.removeItem(at: legacyBackup)
                        if prevCanonical != targetCanonical {
                            try? fm.removeItem(at: prevURL)
                        }
                        if let backupDir = try? Self.handoffBackupDirURL(handoffId: journal.handoffId, options: options) {
                            try? fm.removeItem(at: backupDir)
                        }
                    }
                },
                onStatusUpdate: { [weak self] msg in
                    if let msg { self?.checkError = msg }
                }
            )

            let decision = await UpdateHandoffBootGate.run(
                env: env,
                onAllowNormalLaunch: { [weak self] _, notice in
                    guard let self, !self.normalLaunchEntered else { return }
                    self.normalLaunchEntered = true
                    self.handoffBlockMessage = nil
                    self.handoffRecoveryCompleted = true
                    if let notice { self.checkError = notice }
                    await onAllowNormalLaunch()
                },
                onBlockLaunch: { [weak self] _, message in
                    self?.handoffRecoveryCompleted = true
                    self?.handoffBlockMessage = message
                    self?.checkError = message
                    self?.status = .failed(message)
                },
                onRelaunchedPreviousApp: { [weak self] message in
                    self?.handoffRecoveryCompleted = true
                    self?.handoffBlockMessage = message
                    self?.checkError = message
                    TerminationCoordinator.shared.requestQuit(reason: .appUpdateInstall)
                }
            )
            self.handoffBootDecision = decision
            return decision
        }
        inFlightRecoveryTask = task
        defer { inFlightRecoveryTask = nil }
        return await task.value
    }

    func start(client: @escaping @MainActor () -> CoreClient) {
        guard handoffBlockMessage == nil, loop == nil else { return }
        loop = Task { [weak self] in
            while !Task.isCancelled {
                await self?.check(client(), background: true)
                try? await Task.sleep(for: .seconds(30 * 60))
            }
        }
    }
    func stop() {
        loop?.cancel(); loop = nil
        file = nil
        readyOffer = nil
        localCandidateVersion = nil
        localInstallError = nil
        checkError = nil
        if !installing { status = .idle }
    }

    func check(_ client: CoreClient, background: Bool = false) async {
        guard !checking, !installing else { return }
        if localCandidateVersion != nil {
            if let file, FileManager.default.fileExists(atPath: file.path) { return }
            localCandidateVersion = nil
        }
        checking = true
        let hadReady = readyOffer != nil && file.map { FileManager.default.fileExists(atPath: $0.path) } == true
        if !hadReady {
            file = nil
            readyOffer = nil
        }
        if !background { checkError = nil }
        if !background || !hadReady { status = .checking }
        defer { checking = false }
        do {
            guard let offer = try await client.clientUpdate(platform: "mac", current: current) else {
                file = nil
                readyOffer = nil
                checkError = nil
                status = .current
                return
            }
            if hadReady, let existing = readyOffer, existing.version == offer.version, existing.sha256 == offer.sha256,
               let existingFile = file, FileManager.default.fileExists(atPath: existingFile.path) {
                checkError = nil
                if !background || status != .ready(offer.version) { status = .ready(offer.version) }
                return
            }
            status = .downloading(offer.version, 0)
            let dir = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0].appendingPathComponent("NexBotUpdates", isDirectory: true)
            let name = "NexBot-\(offer.version).dmg"
            let version = offer.version
            let downloaded = try await client.downloadUpdate(offer, to: dir.appendingPathComponent(name)) { fraction in
                Task { @MainActor [weak self] in
                    if case .downloading(let v, _) = self?.status, v == version {
                        self?.status = .downloading(version, fraction)
                        self?.remoteUpgradeProgressReporter?(version, fraction)
                    }
                }
            }
            for old in (try? FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil)) ?? [] where old.lastPathComponent != name {
                try? FileManager.default.removeItem(at: old)
            }
            file = downloaded
            readyOffer = offer
            checkError = nil
            status = .ready(offer.version)
        } catch {
            if Task.isCancelled {
                if let existing = readyOffer, let existingFile = file, FileManager.default.fileExists(atPath: existingFile.path) {
                    status = .ready(existing.version)
                } else {
                    status = .idle
                }
                return
            }
            let message = (error as? CoreError)?.message ?? "检查更新失败"
            if let existing = readyOffer, let existingFile = file, FileManager.default.fileExists(atPath: existingFile.path) {
                status = .ready(existing.version)
                if !background { checkError = message }
            } else {
                file = nil
                readyOffer = nil
                status = .failed(message)
            }
        }
    }

    struct RemoteUpgradeReport: Sendable {
        let requestId: String
        let phase: String
        let previousVersion: String?
        let targetVersion: String?
        let progress: Double?
        let error: String?

        func toIpcParams() -> [String: Any] {
            var map: [String: Any] = [
                "requestId": requestId,
                "phase": phase,
            ]
            if let previousVersion, !previousVersion.isEmpty { map["previousVersion"] = previousVersion }
            if let targetVersion, !targetVersion.isEmpty { map["targetVersion"] = targetVersion }
            if let progress { map["progress"] = progress }
            if let error, !error.isEmpty { map["error"] = error }
            return map
        }
    }

    /// Remote background upgrade triggered from the Devices page via `desktop-daemon` IPC.
    /// Returns `true` when the app is quitting/restarting into the updated bundle.
    @discardableResult
    func performRemoteUpgrade(
        requestId: String,
        targetVersion: String?,
        client: CoreClient,
        reportStatus: @escaping @MainActor (RemoteUpgradeReport) async -> Void
    ) async -> Bool {
        guard !remoteUpgradeInFlight, !installing else { return false }
        remoteUpgradeInFlight = true
        remoteUpgradeLastProgress = -1
        let previousVersion = current
        remoteUpgradeProgressReporter = { [weak self] version, fraction in
            guard let self else { return }
            if fraction <= 0 || fraction >= 1 || abs(fraction - self.remoteUpgradeLastProgress) >= 0.04 {
                self.remoteUpgradeLastProgress = fraction
                let report = RemoteUpgradeReport(
                    requestId: requestId,
                    phase: "downloading",
                    previousVersion: previousVersion,
                    targetVersion: version,
                    progress: fraction,
                    error: nil
                )
                Task { @MainActor in
                    await reportStatus(report)
                }
            }
        }
        defer {
            remoteUpgradeProgressReporter = nil
            remoteUpgradeLastProgress = -1
            remoteUpgradeInFlight = false
        }

        func makeReport(
            phase: String,
            version: String? = nil,
            progress: Double? = nil,
            error: String? = nil
        ) -> RemoteUpgradeReport {
            RemoteUpgradeReport(
                requestId: requestId,
                phase: phase,
                previousVersion: previousVersion,
                targetVersion: version ?? targetVersion,
                progress: progress,
                error: error
            )
        }

        await reportStatus(makeReport(phase: "checking"))
        await check(client, background: false)
        switch status {
        case .current:
            await reportStatus(makeReport(phase: "succeeded", version: current, progress: 1))
            return false
        case .failed(let message):
            await reportStatus(makeReport(phase: "failed", error: message))
            return false
        case .ready(let version):
            await reportStatus(makeReport(phase: "installing", version: version, progress: 1))
            do {
                try await install(onBeforeQuit: {
                    await reportStatus(makeReport(phase: "restarting", version: version, progress: 1))
                    try? await Task.sleep(for: .milliseconds(250))
                })
                return true
            } catch {
                let message = (error as? CoreError)?.message ?? error.localizedDescription
                await reportStatus(makeReport(phase: "failed", version: version, error: message))
                return false
            }
        default:
            await reportStatus(makeReport(phase: "failed", error: checkError ?? "更新尚未就绪"))
            return false
        }
    }

    func install(onBeforeQuit: (@MainActor () async -> Void)? = nil) async throws {
        guard case .ready(let version) = status, let file, !installing, inFlightRecoveryTask == nil else { return }
        guard MacInstallCoordinator.isUpdatableInstall(Bundle.main.bundleURL) else {
            throw CoreError(kind: .unsupported, message: "当前从安装镜像运行，请打开已安装的 NexBot 后再更新")
        }
        localInstallError = nil
        installing = true
        var handedOff = false
        defer {
            activeInstallHandoffId = nil
            if !handedOff { installing = false }
        }

        let target = Bundle.main.bundleURL
        let bundleID = Bundle.main.bundleIdentifier ?? ""
        let options = LaunchOptions.current
        let relaunchArgs = options.updateRelaunchArguments()
        let journalLoc = try Self.handoffJournalLocation(options: options, createBaseDir: true)
        let handoffID = UUID().uuidString.lowercased()
        activeInstallHandoffId = handoffID
        let selfPid = ProcessInfo.processInfo.processIdentifier
        let selfCreateTime = LocalDeviceController.readProcessCreateTimePublic(pid: selfPid)

        // 1. Mount DMG and verify candidate `.app` signature + bundle-anchored `runtime-manifest.json` BEFORE touching any Daemon (F03).
        let prepared = try await Task.detached {
            try Self.mountAndVerifyCandidate(dmg: file, version: version, bundleID: bundleID, isFixture: options.fixture)
        }.value
        var keepWorkForRelaunch = false
        var mountDetached = false
        defer {
            if !keepWorkForRelaunch {
                if !mountDetached {
                    Self.cleanupPreparedMount(prepared.mount, work: prepared.work)
                } else {
                    try? FileManager.default.removeItem(at: prepared.work)
                }
            }
        }

        // 2. Inspect ALL profiles registered for this `.app` installation (NEVER skip because GUI is closed, F03).
        //    S3.21: Unowned preflight failure NEVER writes to the shared `handoff-journal.json`!
        let inspection = LocalDeviceController.shared.inspectInstallProfilesForHandoff()
        guard inspection.canProceed else {
            let errMsg = inspection.error ?? "无法核实所有后台配置，已延后更新"
            checkError = errMsg
            throw CoreError(kind: .unsupported, message: errMsg)
        }

        let previousRootDigest = (try? LocalDeviceController.verifyAppBundleExecutorManifest(appURL: target, isFixture: options.fixture))
            ?? String(repeating: "0", count: 64)
        let previousAppIdentity = try Self.readBundleIdentity(appURL: target, isFixture: options.fixture)
        let previousManifestOrig = target.appendingPathComponent("Contents/Resources/Executor/runtime-manifest.json")

        let initialJournal = UpdateHandoffJournal(
            kind: UpdateHandoffJournal.kindUpdateHandoff,
            handoffId: handoffID,
            coordinatorPid: Int(selfPid),
            coordinatorCreateTime: selfCreateTime,
            targetVersion: version,
            authorizedCandidatePath: target.path,
            candidateManifestPath: target.appendingPathComponent("Contents/Resources/Executor/runtime-manifest.json").path,
            candidateAnchorRootDigest: prepared.candidateRootDigest,
            candidateAppIdentity: prepared.candidateIdentity,
            previousVersionPath: target.path,
            previousManifestPath: previousManifestOrig.path,
            previousAnchorRootDigest: previousRootDigest,
            previousAppIdentity: previousAppIdentity,
            installDir: target.path,
            profiles: inspection.profiles.map { p in
                UpdateHandoffProfileRecord(
                    profileDir: p.profileDir.path,
                    phase: p.active ? "pending" : "idle_skip",
                    initialCommandSeq: p.initialCommandSeq,
                    wasActiveBeforeHandoff: p.active,
                    previousDaemonPid: p.ownerPid.map(Int.init),
                    previousDaemonCreateTime: p.ownerCreateTime
                )
            },
            stopIntent: false,
            phase: "inspecting"
        )
        // Strict CAS + fail-closed journal store (`S3.02` / `S3.21`).
        let journalStore = UpdateHandoffJournalStore(
            url: journalLoc.url,
            allowedBaseDir: journalLoc.baseDir,
            journal: initialJournal
        ) { [weak self] msg in
            self?.checkError = msg
        }

        let parentDir = target.deletingLastPathComponent()
        let backupRoot = try Self.handoffBackupDirURL(handoffId: handoffID, options: options)
        let previousManifestCopy = backupRoot.appendingPathComponent("previous-runtime-manifest.json")
        let candidateManifestCopy = backupRoot.appendingPathComponent("candidate-runtime-manifest.json")
        // Same-volume partner bundle path used for single-syscall `Darwin.renamex_np(..., RENAME_SWAP)` (`S3.28`):
        // holds verified NEW candidate BEFORE forward swap, and verified OLD bundle AFTER forward swap!
        let swapPartnerApp = parentDir.appendingPathComponent(".NexBot-update-\(handoffID).app")

        // 3. Fast path: single-syscall atomic `.app` swap ONLY when ALL registered profiles are confirmed idle (`S3.08`/`S3.10`/`S3.21`/`S3.28`)!
        if inspection.allIdle {
            // Barrier 1 (`S3.02`/`S3.13`/`S3.15`/`S3.21`): acquire `handoff.lock`, verify NO existing non-terminal/blocked
            // journal, re-verify `allIdle`, and claim ownership via `"inspecting"` — unowned failure NEVER writes shared journal!
            do {
                let initLock = try await UpdateHandoffLockHandle.acquire(baseDir: journalLoc.baseDir)
                defer { initLock.release() }
                try UpdateHandoffJournal.assertNoPendingHandoff(at: journalLoc.url, allowedBaseDir: journalLoc.baseDir)
                let lockedInspect = LocalDeviceController.shared.inspectInstallProfilesForHandoff()
                guard lockedInspect.canProceed && lockedInspect.allIdle else {
                    let errMsg = lockedInspect.error ?? "检测到后台刚启动或配置状态不可核实，请重试更新"
                    checkError = errMsg
                    throw CoreError(kind: .unsupported, message: errMsg)
                }
                journalStore.journal.profiles = lockedInspect.profiles.map { p in
                    UpdateHandoffProfileRecord(
                        profileDir: p.profileDir.path,
                        phase: p.active ? "pending" : "idle_skip",
                        initialCommandSeq: p.initialCommandSeq,
                        wasActiveBeforeHandoff: p.active,
                        previousDaemonPid: p.ownerPid.map(Int.init),
                        previousDaemonCreateTime: p.ownerCreateTime
                    )
                }
                try journalStore.persist()
            }

            // Preserve trusted manifest copies for both previous and candidate versions BEFORE touching `target`.
            do {
                let fm = FileManager.default
                try fm.createDirectory(at: backupRoot, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
                if fm.fileExists(atPath: previousManifestOrig.path) {
                    try? fm.removeItem(at: previousManifestCopy)
                    try fm.copyItem(at: previousManifestOrig, to: previousManifestCopy)
                }
                let candManifestOrig = prepared.app.appendingPathComponent("Contents/Resources/Executor/runtime-manifest.json")
                if fm.fileExists(atPath: candManifestOrig.path) {
                    try? fm.removeItem(at: candidateManifestCopy)
                    try fm.copyItem(at: candManifestOrig, to: candidateManifestCopy)
                }
            } catch {
                try? FileManager.default.removeItem(at: backupRoot)
                let errMsg = "准备直接换包校验清单失败，已延后更新：\(CoreError.wrap(error).message)"
                journalStore.persistIfOwned(phase: "deferred", error: errMsg)
                throw CoreError(kind: .unsupported, message: errMsg)
            }
            journalStore.journal.previousManifestPath = previousManifestCopy.path
            journalStore.journal.candidateManifestPath = candidateManifestCopy.path

            // S3.28: Single-syscall atomic idle swap via shared `MacIdleBundleSwapCoordinator` (ZERO two-step `mv` window!).
            _ = try await MacIdleBundleSwapCoordinator.execute(
                store: journalStore,
                baseDir: journalLoc.baseDir,
                candidateApp: prepared.app,
                targetApp: target,
                swapPartnerApp: swapPartnerApp,
                relaunchArgs: relaunchArgs,
                copyCandidateToPartner: { candURL, partnerURL in
                    try await Task.detached {
                        _ = try Self.run("/usr/bin/ditto", [candURL.path, partnerURL.path])
                    }.value
                },
                verifyStagedPartner: { partnerURL in
                    let fm = FileManager.default
                    guard fm.fileExists(atPath: partnerURL.appendingPathComponent("Contents/Info.plist").path) else {
                        throw CoreError(kind: .unsupported, message: "暂存新版应用缺少 Info.plist")
                    }
                    if !options.fixture {
                        guard fm.fileExists(atPath: partnerURL.appendingPathComponent("Contents/MacOS/NexBot").path) else {
                            throw CoreError(kind: .unsupported, message: "暂存新版应用缺少可执行文件")
                        }
                        _ = try Self.run("/usr/bin/codesign", ["--verify", "--deep", "--strict", partnerURL.path])
                    }
                    _ = try LocalDeviceController.verifyAppBundleExecutorManifest(
                        appURL: partnerURL,
                        manifestURL: candidateManifestCopy,
                        expectedRootDigest: prepared.candidateRootDigest,
                        isFixture: options.fixture
                    )
                    let stagedIdentity = try Self.readBundleIdentity(appURL: partnerURL, isFixture: options.fixture)
                    guard stagedIdentity == prepared.candidateIdentity else {
                        throw CoreError(kind: .unsupported, message: "暂存新版应用包身份与预期候选不一致")
                    }
                },
                detachMount: {
                    try Self.strictDetachMount(prepared.mount)
                    mountDetached = true
                },
                finalIdleRecheck: {
                    let finalRecheck = LocalDeviceController.shared.inspectInstallProfilesForHandoff()
                    guard finalRecheck.canProceed && finalRecheck.allIdle else {
                        throw CoreError(
                            kind: .unsupported,
                            message: finalRecheck.error ?? "检测到后台刚启动或配置状态不可核实，请重试更新"
                        )
                    }
                    return finalRecheck.profiles.map { p in
                        UpdateHandoffProfileRecord(
                            profileDir: p.profileDir.path,
                            phase: p.active ? "pending" : "idle_skip",
                            initialCommandSeq: p.initialCommandSeq,
                            wasActiveBeforeHandoff: p.active,
                            previousDaemonPid: p.ownerPid.map(Int.init),
                            previousDaemonCreateTime: p.ownerCreateTime
                        )
                    }
                },
                isProcessExitedVerified: { pid, ct in
                    LocalDeviceController.isProcessExitedVerified(pid: pid, expectedCreateTime: ct)
                },
                verifyBeforeRollbackOnLaunchFailure: {
                    // S3.100 / S3.101: Inside already-held `handoff.lock`, strictly re-verify install-wide idle/cleanup state
                    // AND positively prove live `target` == `candidateIdentity` & `swapPartnerApp` == `previousAppIdentity` +
                    // valid old executor manifest BEFORE reverse `RENAME_SWAP` or deleting `swapPartnerApp`!
                    let recheck = LocalDeviceController.shared.inspectInstallProfilesForHandoff()
                    guard recheck.canProceed && recheck.allIdle else {
                        throw CoreError(
                            kind: .unsupported,
                            message: recheck.error ?? "反向交换前检测到后台或独立清场活动，已中止交换并保留现状"
                        )
                    }
                    try UpdateHandoffLiveGate.verifyAllStopCompensationBundles(
                        targetPath: target.path,
                        expectedCandidate: prepared.candidateIdentity,
                        backupPath: swapPartnerApp.path,
                        expectedPrevious: previousAppIdentity,
                        readIdentity: { path in
                            try Self.readBundleIdentity(appURL: URL(fileURLWithPath: path), isFixture: options.fixture)
                        },
                        verifyOldManifest: { backupPath in
                            _ = try LocalDeviceController.verifyAppBundleExecutorManifest(
                                appURL: URL(fileURLWithPath: backupPath),
                                manifestURL: previousManifestCopy,
                                expectedRootDigest: previousRootDigest,
                                isFixture: options.fixture
                            )
                        }
                    )
                },
                launchRelaunch: { targetURL, args in
                    try Self.launchDetachedRelaunch(
                        work: prepared.work,
                        target: targetURL,
                        relaunchArgs: args,
                        backupApp: swapPartnerApp,
                        controlledRollback: MacRelaunchScriptBuilder.ControlledRollbackSpec(
                            baseDir: journalLoc.baseDir,
                            journalURL: journalLoc.url,
                            handoffId: handoffID,
                            expectedCoordinatorPid: Int(selfPid),
                            expectedCoordinatorCreateTime: selfCreateTime,
                            expectedSettlement: MacRelaunchScriptBuilder.expectedSettlementIdleSwapping,
                            expectedTargetIdentity: prepared.candidateIdentity,
                            expectedBackupIdentity: previousAppIdentity,
                            expectedBackupManifestPath: previousManifestCopy.path,
                            expectedBackupDigest: previousRootDigest,
                            isFixture: options.fixture
                        ),
                        isFixture: options.fixture
                    )
                },
                cleanupOnAbort: { removePrev in
                    if removePrev {
                        try? FileManager.default.removeItem(at: backupRoot)
                    }
                }
            )
            keepWorkForRelaunch = true
            handedOff = true
            await onBeforeQuit?()
            TerminationCoordinator.shared.requestQuit(reason: .appUpdateInstall)
            return
        }

        // 4. Active background profile(s) exist (even if GUI is closed): run full Stage 3 safepoint handoff via `UpdateHandoffStageGate` (S3.02 / F03)!

        var ipcByProfile: [String: CoordinatorIpcSession] = [:]
        @MainActor
        func closeAllIpc() {
            for session in ipcByProfile.values { session.close() }
            ipcByProfile.removeAll()
        }
        @MainActor
        func cleanupStagedArtifacts(removePreviousBackup: Bool) {
            if removePreviousBackup {
                try? FileManager.default.removeItem(at: swapPartnerApp)
                try? FileManager.default.removeItem(at: backupRoot)
            } else if journalStore.journal.previousVersionPath == target.path {
                // Forward swap has NOT occurred yet, so `swapPartnerApp` only holds the staged candidate.
                try? FileManager.default.removeItem(at: swapPartnerApp)
            }
        }

        // Shared F03 multi-PID exit, strict `runtime.lock`, strict ledger & registry verifier (`S3.16`–`S3.29`).
        let liveProcessVerifier = UpdateHandoffProcessVerifier(
            lockReleaseTimeoutSeconds: 10,
            cleanupGraceWindowSeconds: 5,
            pollIntervalNanoseconds: 150_000_000,
            inspectRuntimeLock: { profileDir in
                let rec = try LocalDeviceController.inspectRuntimeLockRecord(profileDir: URL(fileURLWithPath: profileDir))
                return RecoveryLockInspection(active: rec.active, ownerPid: rec.ownerPid, ownerCreateTime: rec.ownerCreateTime)
            },
            isProcessExitedVerified: { pid, createTime in
                LocalDeviceController.isProcessExitedVerified(pid: pid, expectedCreateTime: createTime)
            },
            terminateProcessVerified: { pid, createTime in
                await LocalDeviceController.terminateProcessVerified(pid: pid, expectedCreateTime: createTime)
            },
            inspectProfileLedger: { profileDir in
                try LocalDeviceController.inspectProfileLedgerForRecovery(profileDir: URL(fileURLWithPath: profileDir))
            },
            listRegisteredProfilesStrict: {
                LocalDeviceController.shared.listRegisteredProfilesForRecovery()
            }
        )

        // Unified pre-swap abort gate (`S3.22` / `S3.23` / `S3.24`) covering ALL early exits before bundle swap!
        @MainActor
        func abortPreSwap(requestedPhase: String, reason: String) async throws -> Never {
            let abortResult = await UpdateHandoffLiveGate.abortBeforeSwap(
                store: journalStore,
                verifier: liveProcessVerifier,
                requestedTerminalPhase: requestedPhase,
                reason: reason,
                cancelDrainingForProfile: { profileDir in
                    guard let handle = ipcByProfile[profileDir] else { return false }
                    let res = try await handle.cancelDraining()
                    return res["ok"]?.boolValue == true
                }
            )
            closeAllIpc()
            if abortResult.safeToCleanupAndFinalize {
                cleanupStagedArtifacts(removePreviousBackup: true)
            }
            throw CoreError(kind: .unsupported, message: abortResult.errorMessage)
        }

        // Strict F03 rollback helper — reuses `UpdateHandoffLiveGate` for ALL active & `stop_preempted` profiles,
        // two-phase old-Daemon spawn persistence (`S3.26`), decoupled all-stop bundle settlement (`S3.27`),
        // and single-syscall atomic `RENAME_SWAP` restore (`S3.28`)!
        @MainActor
        func executeRollback(failureReason: String, failureMessage: String, restoreBundle: Bool = true) async throws -> Never {
            journalStore.persistTerminalBestEffort(phase: "rolling_back", error: failureMessage)

            // 5a. Refresh ALL stop intents strictly FIRST (`S3.23`), then verify EVERY active & `stop_preempted` profile exited, unlocked, & cleaned (`S3.146`)!
            if let outcome = await UpdateHandoffLiveGate.verifyRollbackPreconditionsDetailed(
                store: journalStore,
                verifier: liveProcessVerifier,
                preserveRetryableHandoffOnPendingCleanup: true
            ) {
                throw CoreError(kind: .unsupported, message: outcome.error)
            }

            // 5b. Compute `restoreIndices` AFTER strict stop-intent refresh (stop/logout/revoke ALWAYS forbids revival!).
            var restoreIndices: [Int] = []
            for idx in journalStore.journal.profiles.indices where journalStore.journal.profiles[idx].wasActiveBeforeHandoff {
                if journalStore.journal.profiles[idx].phase == "stop_preempted" || journalStore.journal.profiles[idx].phase == "rolled_back" {
                    continue
                }
                restoreIndices.append(idx)
            }

            // 5b-ii. S3.27 / S3.47: If ALL active profiles are `stop_preempted` -> hold `handoff.lock` across final
            //        install-wide rollback verification + atomic restore BEFORE writing terminal `stop_preempted` & cleaning staged candidate!
            if restoreIndices.isEmpty {
                let rbStopLock = try await UpdateHandoffLockHandle.acquire(baseDir: journalLoc.baseDir)
                defer { rbStopLock.release() }
                if let outcome = await UpdateHandoffLiveGate.verifyRollbackPreconditionsDetailed(
                    store: journalStore,
                    verifier: liveProcessVerifier,
                    preserveRetryableHandoffOnPendingCleanup: true
                ) {
                    throw CoreError(kind: .unsupported, message: outcome.error)
                }
                let settlement = await UpdateHandoffLiveGate.settleRollbackAllStopPreempted(
                    store: journalStore,
                    verifier: liveProcessVerifier,
                    restoreBundle: restoreBundle,
                    relaunchRestoredGui: false,
                    targetAppPath: target.path,
                    verifyPreviousBundle: {
                        // S3.74 / S3.101: Positive bundle-identity proof via shared `verifyAllStopCompensationBundles`
                        // (ZERO `try?` skipping unreadable/foreign targets!) — target MUST read as `candidateIdentity`
                        // (still succeeds when only candidate executor manifest is corrupt!) and backup MUST read as
                        // `previousAppIdentity` with valid old executor manifest!
                        try UpdateHandoffLiveGate.verifyAllStopCompensationBundles(
                            targetPath: target.path,
                            expectedCandidate: prepared.candidateIdentity,
                            backupPath: swapPartnerApp.path,
                            expectedPrevious: previousAppIdentity,
                            readIdentity: { path in
                                try Self.readBundleIdentity(appURL: URL(fileURLWithPath: path), isFixture: options.fixture)
                            },
                            verifyOldManifest: { backupPath in
                                _ = try LocalDeviceController.verifyAppBundleExecutorManifest(
                                    appURL: URL(fileURLWithPath: backupPath),
                                    manifestURL: previousManifestCopy,
                                    expectedRootDigest: previousRootDigest,
                                    isFixture: options.fixture
                                )
                            }
                        )
                    },
                    restorePreviousBundle: {
                        try AtomicBundleSwapper.swapBundles(partner: swapPartnerApp, target: target)
                        journalStore.journal.previousVersionPath = target.path
                    },
                    cleanupArtifacts: { removePrev in
                        cleanupStagedArtifacts(removePreviousBackup: removePrev)
                    }
                )
                switch settlement {
                case .keepCurrentGui(_, let msg), .relaunchMatchingGui(_, _, let msg):
                    throw CoreError(kind: .unsupported, message: msg)
                case .blocked(let msg):
                    throw CoreError(kind: .unsupported, message: msg)
                }
            }

            // 5c. Re-verify preserved previous `.app` against preserved `previousManifestCopy`, `previousRootDigest`, AND `previousAppIdentity` (F03 / S3.39)!
            let verifyAppTarget = restoreBundle ? swapPartnerApp : target
            do {
                _ = try LocalDeviceController.verifyAppBundleExecutorManifest(
                    appURL: verifyAppTarget,
                    manifestURL: previousManifestCopy,
                    expectedRootDigest: previousRootDigest,
                    isFixture: options.fixture
                )
                let verifiedPrevIdentity = try Self.readBundleIdentity(appURL: verifyAppTarget, isFixture: options.fixture)
                guard verifiedPrevIdentity == previousAppIdentity else {
                    throw CoreError(kind: .unsupported, message: "旧版本应用身份与记录不一致")
                }
            } catch {
                let errMsg = "回退旧版本完整性校验失败：\(CoreError.wrap(error).message)"
                journalStore.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                throw CoreError(kind: .unsupported, message: errMsg)
            }

            // 5d. Hold exclusive `handoff.lock` across final install-wide rollback re-verification, live target+backup
            //     identity re-check (`S3.74`), AND single-syscall atomic restore (`S3.28` / `S3.47`)!
            if restoreBundle {
                let rbSwapLock = try await UpdateHandoffLockHandle.acquire(baseDir: journalLoc.baseDir)
                defer { rbSwapLock.release() }
                if let outcome = await UpdateHandoffLiveGate.verifyRollbackPreconditionsDetailed(
                    store: journalStore,
                    verifier: liveProcessVerifier,
                    preserveRetryableHandoffOnPendingCleanup: true
                ) {
                    throw CoreError(kind: .unsupported, message: outcome.error)
                }
                do {
                    // S3.74 / S3.101: Positive bundle-identity proof via shared `verifyAllStopCompensationBundles`
                    // AFTER all async waits and RIGHT BEFORE `RENAME_SWAP` (ZERO `try?` skipping unreadable targets!)
                    try UpdateHandoffLiveGate.verifyAllStopCompensationBundles(
                        targetPath: target.path,
                        expectedCandidate: prepared.candidateIdentity,
                        backupPath: swapPartnerApp.path,
                        expectedPrevious: previousAppIdentity,
                        readIdentity: { path in
                            try Self.readBundleIdentity(appURL: URL(fileURLWithPath: path), isFixture: options.fixture)
                        },
                        verifyOldManifest: { backupPath in
                            _ = try LocalDeviceController.verifyAppBundleExecutorManifest(
                                appURL: URL(fileURLWithPath: backupPath),
                                manifestURL: previousManifestCopy,
                                expectedRootDigest: previousRootDigest,
                                isFixture: options.fixture
                            )
                        }
                    )
                    try AtomicBundleSwapper.swapBundles(partner: swapPartnerApp, target: target)
                    journalStore.journal.previousVersionPath = target.path
                    try journalStore.persist()
                } catch {
                    let errMsg = "恢复旧版本应用失败：\(CoreError.wrap(error).message)"
                    journalStore.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                    throw CoreError(kind: .unsupported, message: errMsg)
                }
            }

            // 5e. Relaunch previous Daemons using two-phase persistence (`S3.26`), strict ledger checks (`S3.23`),
            //     and strict `(pid, createTime)` identity matching (`S3.25`)!
            for idx in restoreIndices {
                let dir = URL(fileURLWithPath: journalStore.journal.profiles[idx].profileDir)
                let stopBeforeRestoreSpawn: Bool
                do {
                    stopBeforeRestoreSpawn = try LocalDeviceController.isProfileStopPreempted(profileDir: dir)
                } catch {
                    let errMsg = "回退启动旧后台前状态账本损坏，已阻断恢复：\(CoreError.wrap(error).message)"
                    journalStore.journal.profiles[idx].phase = "blocked_unverified"
                    journalStore.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                    throw CoreError(kind: .unsupported, message: errMsg)
                }
                if stopBeforeRestoreSpawn {
                    journalStore.journal.profiles[idx].phase = "stop_preempted"
                    journalStore.journal.stopIntent = true
                    if let blockErr = await UpdateHandoffLiveGate.verifyRollbackStoppedDaemonReleased(
                        store: journalStore,
                        verifier: liveProcessVerifier,
                        idx: idx
                    ) {
                        throw CoreError(kind: .unsupported, message: blockErr)
                    }
                    journalStore.persistTerminalBestEffort(phase: "rolling_back", error: failureMessage)
                    continue
                }

                // Phase 1 (`S3.26`): Persist `previousDaemonLaunchPending = true` BEFORE calling `spawnDaemonForHandoff`!
                journalStore.journal.profiles[idx].phase = "rolling_back"
                journalStore.journal.profiles[idx].candidateDaemonPid = nil
                journalStore.journal.profiles[idx].candidateDaemonCreateTime = nil
                journalStore.journal.profiles[idx].candidateDaemonLaunchPending = nil
                journalStore.journal.profiles[idx].previousDaemonPid = nil
                journalStore.journal.profiles[idx].previousDaemonCreateTime = nil
                journalStore.journal.profiles[idx].previousDaemonLaunchPending = true
                do {
                    try journalStore.persist()
                } catch {
                    throw CoreError(kind: .unsupported, message: CoreError.wrap(error).message)
                }

                let restored: (pid: Int32, processCreateTime: String?)
                do {
                    restored = try LocalDeviceController.shared.spawnDaemonForHandoff(
                        profileDir: dir,
                        appBundleURL: target,
                        trustedManifestURL: previousManifestCopy,
                        expectedRootDigest: previousRootDigest
                    )
                } catch let DaemonSpawnError.postLaunchBootstrapFailed(pid, createTime, message) {
                    // S3.128: Process WAS created before bootstrap failure -> strictly fail closed `blocked_unverified`!
                    if UpdateHandoffJournal.isValidProcessID(Int(pid)) {
                        journalStore.journal.profiles[idx].previousDaemonPid = Int(pid)
                        journalStore.journal.profiles[idx].previousDaemonCreateTime = createTime
                        journalStore.journal.profiles[idx].previousDaemonLaunchPending = false
                    } else {
                        journalStore.journal.profiles[idx].previousDaemonLaunchPending = true
                    }
                    journalStore.journal.profiles[idx].phase = "blocked_unverified"
                    journalStore.journal.profiles[idx].error = message
                    let errMsg = "回退启动旧版本创建进程后引导失败（PID \(pid)）：\(message)"
                    journalStore.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                    throw CoreError(kind: .unsupported, message: errMsg)
                } catch {
                    // S3.128: Pre-launch error (e.g., B's Keychain temporarily unreadable, ZERO OS process created!):
                    // Revert `previousDaemonLaunchPending = false`, keep B in `"rolling_back"`, and preserve overall
                    // `"rolling_back"` + any already-`"rolled_back"` sibling A so retry adopts A cleanly & retries ONLY B!
                    journalStore.journal.profiles[idx].previousDaemonLaunchPending = false
                    journalStore.journal.profiles[idx].phase = "rolling_back"
                    journalStore.journal.profiles[idx].error = CoreError.wrap(error).message
                    let errMsg = "回退启动旧版本失败（创建前中止，已保留回退进度）：\(CoreError.wrap(error).message)"
                    journalStore.persistTerminalBestEffort(phase: "rolling_back", error: errMsg)
                    throw CoreError(kind: .unsupported, message: errMsg)
                }

                // Phase 2 (`S3.26`): Persist newly spawned `(previousDaemonPid, previousDaemonCreateTime)` IMMEDIATELY BEFORE waiting!
                journalStore.journal.profiles[idx].previousDaemonPid = Int(restored.pid)
                journalStore.journal.profiles[idx].previousDaemonCreateTime = restored.processCreateTime
                journalStore.journal.profiles[idx].previousDaemonLaunchPending = false
                do {
                    try journalStore.persist()
                } catch {
                    throw CoreError(kind: .unsupported, message: CoreError.wrap(error).message)
                }

                let rbDeadline = Date().addingTimeInterval(20)
                var rbReady = false
                var rbLocalError: String? = nil
                while Date() < rbDeadline {
                    // S3.23: Strict ledger check (ZERO `try?`!) during rollback readiness polling!
                    do {
                        if try LocalDeviceController.isProfileStopPreempted(profileDir: dir) {
                            journalStore.journal.profiles[idx].phase = "stop_preempted"
                            journalStore.journal.stopIntent = true
                            break
                        }
                    } catch {
                        let errMsg = "回退等待期间状态账本损坏，已阻断恢复：\(CoreError.wrap(error).message)"
                        journalStore.journal.profiles[idx].phase = "blocked_unverified"
                        journalStore.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                        throw CoreError(kind: .unsupported, message: errMsg)
                    }
                    if LocalDeviceController.isProcessExitedVerified(pid: restored.pid, expectedCreateTime: restored.processCreateTime) {
                        break
                    }
                    // S3.25 / S3.116 / S3.139: Require STRICT `(ownerPid, ownerCreateTime)` identity match AND shared IPC
                    // health check prioritizing `stopPreempted` & explicit `localError` BEFORE pure `isDraining`!
                    if let rec = try? LocalDeviceController.inspectRuntimeLockRecord(profileDir: dir),
                       UpdateHandoffLiveGate.matchesRecordedIdentity(
                           lock: RecoveryLockInspection(active: rec.active, ownerPid: rec.ownerPid, ownerCreateTime: rec.ownerCreateTime),
                           pid: Int(restored.pid),
                           createTime: restored.processCreateTime
                       ),
                       let probe = try? await LocalDeviceController.shared.connectCoordinatorIpc(profileDir: dir, appBundleURL: target) {
                        defer { probe.close() }
                        if let health = await UpdateHandoffLiveGate.probeDaemonHealthOverIpc(
                            fetchPing: { try await probe.ping() },
                            fetchHandoffStatus: { try await probe.handoffStatus() }
                        ) {
                            if health.stopPreempted {
                                journalStore.journal.profiles[idx].phase = "stop_preempted"
                                journalStore.journal.stopIntent = true
                                break
                            }
                            if let localErr = health.localError?.trimmingCharacters(in: .whitespacesAndNewlines), !localErr.isEmpty {
                                rbLocalError = localErr
                                break
                            }
                            if health.localReady && health.runtimeLockHeld && health.dbReady && !health.isDraining {
                                rbReady = true
                                break
                            }
                        }
                    }
                    try? await Task.sleep(for: .milliseconds(150))
                }
                if journalStore.journal.profiles[idx].phase == "stop_preempted" {
                    if let blockErr = await UpdateHandoffLiveGate.verifyRollbackStoppedDaemonReleased(
                        store: journalStore,
                        verifier: liveProcessVerifier,
                        idx: idx
                    ) {
                        throw CoreError(kind: .unsupported, message: blockErr)
                    }
                } else {
                    if !rbReady {
                        let errMsg = rbLocalError.map { "回退后的旧版本报告本地健康故障：\($0)" } ?? "回退后的旧版本未能在期限内恢复本地就绪"
                        journalStore.journal.profiles[idx].phase = "blocked_unverified"
                        journalStore.journal.profiles[idx].error = rbLocalError ?? errMsg
                        journalStore.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                        throw CoreError(kind: .unsupported, message: errMsg)
                    }
                    journalStore.journal.profiles[idx].phase = "rolled_back"
                    journalStore.journal.profiles[idx].previousDaemonLaunchPending = nil
                    journalStore.journal.profiles[idx].error = nil
                }
                journalStore.persistTerminalBestEffort(phase: "rolling_back", error: failureMessage)
            }

            // Final gate BEFORE deleting staged candidate or writing terminal state: strictly reload ALL stop intents
            // and verify EVERY `stop_preempted` profile exited, unlocked, & completed cleanup (`S3.18`/`S3.23`/`S3.24`/`S3.146`),
            // preserving `rolling_back` + healthy `rolled_back` siblings when a stopped profile positively exited & unlocked
            // with only pending ledger cleanup (`partial_unknown`), followed by zero-`await` sync re-verification (`S3.98`)!
            if let outcome = await UpdateHandoffLiveGate.verifyOnlinePostSwapStopsBeforeFinalize(
                store: journalStore,
                verifier: liveProcessVerifier
            ) {
                throw CoreError(kind: .unsupported, message: outcome.error)
            }
            if let syncFailure = UpdateHandoffLiveGate.verifyActiveProfilesSynchronouslyBeforeSettlement(
                store: journalStore,
                verifier: liveProcessVerifier,
                expectCandidateIdentity: false
            ) {
                journalStore.persistTerminalBestEffort(phase: "blocked_unverified", error: syncFailure.error)
                throw CoreError(kind: .unsupported, message: syncFailure.error)
            }

            let allEndedPreempted = journalStore.journal.profiles.filter(\.wasActiveBeforeHandoff).allSatisfy { $0.phase == "stop_preempted" }
            let finalPhase = allEndedPreempted ? "stop_preempted" : "rolled_back"
            do {
                try journalStore.transition(phase: finalPhase, error: "\(failureMessage)（原因：\(failureReason)）")
            } catch {
                throw CoreError(kind: .unsupported, message: CoreError.wrap(error).message)
            }
            cleanupStagedArtifacts(removePreviousBackup: true)
            throw CoreError(kind: .unsupported, message: failureMessage)
        }

        var preparedIndices: [Int] = []

        try await UpdateHandoffStageGate.runActiveHandoff(
            store: journalStore,
            withInitialPersistLock: { persistInitial in
                // S3.13 / S3.15 / S3.21: Hold cross-process `handoff.lock`, verify NO existing non-terminal/blocked journal,
                // re-inspect profiles & claim ownership via `"inspecting"` — unowned preflight failure NEVER writes shared journal!
                let initLock = try await UpdateHandoffLockHandle.acquire(baseDir: journalLoc.baseDir)
                defer { initLock.release() }
                try UpdateHandoffJournal.assertNoPendingHandoff(at: journalLoc.url, allowedBaseDir: journalLoc.baseDir)
                let lockedInspect = LocalDeviceController.shared.inspectInstallProfilesForHandoff()
                guard lockedInspect.canProceed else {
                    let errMsg = lockedInspect.error ?? "无法核实所有后台配置，已延后更新"
                    self.checkError = errMsg
                    throw CoreError(kind: .unsupported, message: errMsg)
                }
                journalStore.journal.profiles = lockedInspect.profiles.map { p in
                    UpdateHandoffProfileRecord(
                        profileDir: p.profileDir.path,
                        phase: p.active ? "pending" : "idle_skip",
                        initialCommandSeq: p.initialCommandSeq,
                        wasActiveBeforeHandoff: p.active,
                        previousDaemonPid: p.ownerPid.map(Int.init),
                        previousDaemonCreateTime: p.ownerCreateTime
                    )
                }
                try persistInitial()
            },
            prepareBackups: {
                // Stage verified candidate `.app` into same-volume `swapPartnerApp` & preserve trusted manifest copies BEFORE draining (F03 / S3.28).
                // `target` stays untouched as the live previous `.app` until single-syscall `RENAME_SWAP` turns `swapPartnerApp` into the previous backup!
                do {
                    try await Task.detached {
                        let fm = FileManager.default
                        try fm.createDirectory(at: backupRoot, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
                        if fm.fileExists(atPath: previousManifestOrig.path) {
                            try? fm.removeItem(at: previousManifestCopy)
                            try fm.copyItem(at: previousManifestOrig, to: previousManifestCopy)
                        }
                        _ = try LocalDeviceController.verifyAppBundleExecutorManifest(
                            appURL: target,
                            manifestURL: previousManifestCopy,
                            expectedRootDigest: previousRootDigest,
                            isFixture: options.fixture
                        )

                        try? fm.removeItem(at: swapPartnerApp)
                        try Self.run("/usr/bin/ditto", [prepared.app.path, swapPartnerApp.path])
                        let candManifestOrig = prepared.app.appendingPathComponent("Contents/Resources/Executor/runtime-manifest.json")
                        if fm.fileExists(atPath: candManifestOrig.path) {
                            try? fm.removeItem(at: candidateManifestCopy)
                            try fm.copyItem(at: candManifestOrig, to: candidateManifestCopy)
                        }
                        _ = try LocalDeviceController.verifyAppBundleExecutorManifest(
                            appURL: swapPartnerApp,
                            manifestURL: candidateManifestCopy,
                            expectedRootDigest: prepared.candidateRootDigest,
                            isFixture: options.fixture
                        )
                        let stagedIdentity = try Self.readBundleIdentity(appURL: swapPartnerApp, isFixture: options.fixture)
                        guard stagedIdentity == prepared.candidateIdentity else {
                            throw CoreError(kind: .unsupported, message: "暂存新版应用包身份与预期候选不一致")
                        }
                    }.value
                } catch {
                    cleanupStagedArtifacts(removePreviousBackup: true)
                    let errMsg = "准备更新或旧版备份校验失败，已延后更新：\(CoreError.wrap(error).message)"
                    journalStore.persistIfOwned(phase: "deferred", error: errMsg)
                    throw CoreError(kind: .unsupported, message: errMsg)
                }
                journalStore.journal.previousVersionPath = target.path
                journalStore.journal.previousManifestPath = previousManifestCopy.path
                journalStore.journal.candidateManifestPath = candidateManifestCopy.path
            },
            cleanupOnDrainPersistFailure: {
                cleanupStagedArtifacts(removePreviousBackup: true)
            },
            drainActiveProfiles: {
                // 4a. Enter `draining` on EVERY active profile and wait for safepoint (workload == 0) before releasing any lock.
                //     EVERY early exit routes through unified `abortPreSwap` (`S3.22`) with ZERO `try?` ledger reads (`S3.23`)!
                for i in journalStore.journal.profiles.indices where journalStore.journal.profiles[i].wasActiveBeforeHandoff {
                    let profileURL = URL(fileURLWithPath: journalStore.journal.profiles[i].profileDir)
                    let stopPreempted: Bool
                    do {
                        stopPreempted = try LocalDeviceController.isProfileStopPreempted(profileDir: profileURL)
                    } catch {
                        try await abortPreSwap(requestedPhase: "blocked_unverified", reason: "排空前状态账本读取失败：\(CoreError.wrap(error).message)")
                    }
                    if stopPreempted {
                        journalStore.journal.profiles[i].phase = "stop_preempted"
                        journalStore.journal.stopIntent = true
                        try await abortPreSwap(requestedPhase: "stop_preempted", reason: "检测到停止后台或退出登录指令，更新已取消")
                    }
                    let handle: CoordinatorIpcSession
                    do {
                        handle = try await LocalDeviceController.shared.connectCoordinatorIpc(profileDir: profileURL, appBundleURL: target)
                    } catch {
                        try await abortPreSwap(requestedPhase: "deferred", reason: "无法连接后台服务进行安全排空，已延后更新")
                    }
                    ipcByProfile[profileURL.path] = handle
                    // S3.35: Mark `drainingRequestSent = true` BEFORE sending `enter_draining` IPC so timeout/lost-reply
                    // ALWAYS triggers `cancel_draining` in `abortPreSwap` and NEVER leaves the Daemon stuck in `draining`!
                    journalStore.journal.profiles[i].drainingRequestSent = true
                    do {
                        try journalStore.persist()
                    } catch {
                        journalStore.journal.profiles[i].drainingRequestSent = false
                        try await abortPreSwap(requestedPhase: "deferred", reason: CoreError.wrap(error).message)
                    }
                    // S3.43: `handle.enterDraining()` returns `JSONValue` enum — check `.objectValue` explicitly!
                    let drainRes: JSONValue
                    do {
                        drainRes = try await handle.enterDraining()
                    } catch {
                        try await abortPreSwap(requestedPhase: "deferred", reason: "进入排空通信中断，已取消排空并延后更新：\(CoreError.wrap(error).message)")
                    }
                    guard let drainObj = drainRes.objectValue else {
                        try await abortPreSwap(requestedPhase: "deferred", reason: "进入排空回包格式无效，更新已延后")
                    }
                    guard drainObj["ok"]?.boolValue == true else {
                        let reason = drainObj["reason"]?.stringValue ?? ""
                        if reason == "stop_preempted" {
                            journalStore.journal.profiles[i].phase = "stop_preempted"
                            journalStore.journal.profiles[i].drainingRequestSent = false
                            journalStore.journal.stopIntent = true
                            try await abortPreSwap(requestedPhase: "stop_preempted", reason: "检测到停止后台或退出登录指令，更新已取消")
                        }
                        try await abortPreSwap(requestedPhase: "deferred", reason: "后台暂无法进入排空状态，更新已延后")
                    }
                    if let pid = drainObj["daemonPid"]?.intValue { journalStore.journal.profiles[i].previousDaemonPid = pid }
                    if let ct = drainObj["daemonCreateTime"]?.stringValue { journalStore.journal.profiles[i].previousDaemonCreateTime = ct }
                    journalStore.journal.profiles[i].phase = "draining"
                    do {
                        try journalStore.persist()
                    } catch {
                        try await abortPreSwap(requestedPhase: "deferred", reason: CoreError.wrap(error).message)
                    }
                }

                // Poll until ALL draining profiles reach safepoint (activeTotal == 0) or 30s timeout expires.
                let drainDeadline = Date().addingTimeInterval(30)
                while true {
                    var allDrained = true
                    var hadStatusFailure = false
                    var observedActiveTotal = 0
                    for i in journalStore.journal.profiles.indices where journalStore.journal.profiles[i].wasActiveBeforeHandoff {
                        let profileURL = URL(fileURLWithPath: journalStore.journal.profiles[i].profileDir)
                        let stopPreempted: Bool
                        do {
                            stopPreempted = try LocalDeviceController.isProfileStopPreempted(profileDir: profileURL)
                        } catch {
                            try await abortPreSwap(requestedPhase: "blocked_unverified", reason: "排空期间状态账本读取失败：\(CoreError.wrap(error).message)")
                        }
                        if stopPreempted {
                            journalStore.journal.profiles[i].phase = "stop_preempted"
                            journalStore.journal.stopIntent = true
                            try await abortPreSwap(requestedPhase: "stop_preempted", reason: "排空期间检测到停止后台指令，更新已取消")
                        }
                        guard let handle = ipcByProfile[profileURL.path] else {
                            allDrained = false
                            hadStatusFailure = true
                            continue
                        }
                        let st: JSONValue
                        do {
                            st = try await handle.handoffStatus()
                        } catch {
                            allDrained = false
                            hadStatusFailure = true
                            continue
                        }
                        let desired = st["desiredState"]?.stringValue ?? ""
                        if desired == "stopping" || desired == "stopped_by_user" || desired == "logged_out" || desired == "revoked" {
                            journalStore.journal.profiles[i].phase = "stop_preempted"
                            journalStore.journal.stopIntent = true
                            try await abortPreSwap(requestedPhase: "stop_preempted", reason: "排空期间检测到停止后台指令，更新已取消")
                        }
                        let activeTotal = st["workload"]?["activeTotal"]?.intValue ?? 0
                        if activeTotal > 0 {
                            allDrained = false
                            observedActiveTotal += activeTotal
                        }
                    }
                    if allDrained { break }
                    if Date() >= drainDeadline {
                        let reason = (hadStatusFailure && observedActiveTotal == 0)
                            ? "无法查询后台排空状态，更新已延后"
                            : "后台任务正在执行，更新已延后"
                        try await abortPreSwap(requestedPhase: "deferred", reason: reason)
                    }
                    try? await Task.sleep(for: .milliseconds(150))
                }
            },
            cancelDraining: {
                // Invoked by `UpdateHandoffStageGate` if persisting `"swapping"` checkpoint fails BEFORE releasing any lock (`S3.02`/`S3.22`)!
                let abortRes = await UpdateHandoffLiveGate.abortBeforeSwap(
                    store: journalStore,
                    verifier: liveProcessVerifier,
                    requestedTerminalPhase: "deferred",
                    reason: "无法持久化换包检查点，已取消排空",
                    cancelDrainingForProfile: { profileDir in
                        guard let handle = ipcByProfile[profileDir] else { return false }
                        let res = try await handle.cancelDraining()
                        return res["ok"]?.boolValue == true
                    }
                )
                closeAllIpc()
                if abortRes.safeToCleanupAndFinalize {
                    cleanupStagedArtifacts(removePreviousBackup: true)
                }
            },
            releaseLocksAndSwap: {
                // 4b. Call `prepare_handoff` on each draining Daemon (keeps `herdr-core` terminals alive!) and verify `runtime.lock` release.
                for i in journalStore.journal.profiles.indices where journalStore.journal.profiles[i].wasActiveBeforeHandoff {
                    let profileURL = URL(fileURLWithPath: journalStore.journal.profiles[i].profileDir)
                    let stopPreempted: Bool
                    do {
                        stopPreempted = try LocalDeviceController.isProfileStopPreempted(profileDir: profileURL)
                    } catch {
                        let anyPrepared = journalStore.journal.profiles.contains { $0.phase == "prepared" }
                        journalStore.journal.profiles[i].phase = "blocked_unverified"
                        // S3.48: ALWAYS aggregate-cancel remaining non-stopped `draining` siblings BEFORE closing IPC!
                        try await abortPreSwap(
                            requestedPhase: "blocked_unverified",
                            reason: anyPrepared
                                ? "部分后台准备期间状态账本读取失败：\(CoreError.wrap(error).message)"
                                : "交接准备前状态账本读取失败：\(CoreError.wrap(error).message)"
                        )
                    }
                    if stopPreempted {
                        journalStore.journal.profiles[i].phase = "stop_preempted"
                        journalStore.journal.stopIntent = true
                        continue
                    }
                    guard let handle = ipcByProfile[profileURL.path] else { continue }
                    // S3.72 / S3.82: Durably record `prepareRequestSent = true` BEFORE sending `prepare_handoff` so a lost reply
                    // after the daemon already prepared & exited NEVER leaves an originally-active profile stuck in `deferred`!
                    // If this pre-send persist fails (request NOT sent!), revert `prepareRequestSent = false` and abort cleanly!
                    journalStore.journal.profiles[i].prepareRequestSent = true
                    do {
                        try journalStore.persist()
                    } catch {
                        journalStore.journal.profiles[i].prepareRequestSent = false
                        let anyPrepared = journalStore.journal.profiles.contains {
                            $0.phase == "prepared" || $0.phase == "prepared_restart_pending"
                        }
                        try await abortPreSwap(
                            requestedPhase: anyPrepared ? "blocked_unverified" : "deferred",
                            reason: "写入交接准备请求标记失败，已撤销其余排空并保留旧版本：\(CoreError.wrap(error).message)"
                        )
                    }
                    let prep: JSONValue
                    do {
                        prep = try await handle.prepareHandoff()
                    } catch {
                        let anyPrepared = journalStore.journal.profiles.contains { $0.phase == "prepared" }
                        try await abortPreSwap(
                            requestedPhase: anyPrepared ? "blocked_unverified" : "deferred",
                            reason: anyPrepared
                                ? "部分后台准备交接通信中断，已撤销其余排空并阻塞更新以防止双写"
                                : "旧后台准备交接通信中断，更新已延后"
                        )
                    }
                    if prep["ok"]?.boolValue != true {
                        let reason = prep["reason"]?.stringValue ?? "prepare_handoff_failed"
                        if reason == "stop_preempted" {
                            journalStore.journal.profiles[i].phase = "stop_preempted"
                            journalStore.journal.stopIntent = true
                            continue
                        }
                        let anyPrepared = journalStore.journal.profiles.contains { $0.phase == "prepared" }
                        // S3.22 / S3.48 / S3.72: ALWAYS route through unified `abortPreSwap` BEFORE closing IPC so every remaining
                        // non-stopped `draining` sibling receives verified `cancelDraining` while `prepared` / lost-reply-exited
                        // active profiles keep their recovery state & backups stay preserved (`blocked_unverified`)!
                        try await abortPreSwap(
                            requestedPhase: anyPrepared ? "blocked_unverified" : "deferred",
                            reason: anyPrepared
                                ? "部分后台未能安全释放运行锁，已撤销其余排空并阻塞更新以防止双写"
                                : "旧后台未能完成安全交接准备，更新已延后"
                        )
                    }
                    if let pid = prep["daemonPid"]?.intValue { journalStore.journal.profiles[i].previousDaemonPid = pid }
                    if let ct = prep["daemonCreateTime"]?.stringValue { journalStore.journal.profiles[i].previousDaemonCreateTime = ct }
                    journalStore.journal.profiles[i].phase = "prepared"
                    do {
                        try journalStore.persist()
                    } catch {
                        // S3.48: Aggregate-cancel remaining non-stopped `draining` siblings BEFORE closing IPC!
                        try await abortPreSwap(
                            requestedPhase: "blocked_unverified",
                            reason: "交接日志写入失败，已撤销其余排空并保留旧版本：\(CoreError.wrap(error).message)"
                        )
                    }
                }
                closeAllIpc()

                preparedIndices = journalStore.journal.profiles.indices.filter { journalStore.journal.profiles[$0].phase == "prepared" }
                if preparedIndices.isEmpty && journalStore.journal.stopIntent {
                    // S3.18 / S3.24 / S3.146: Verify ALL `stop_preempted` old Daemons exited, unlocked, & completed cleanup BEFORE deleting backup!
                    if let outcome = await UpdateHandoffLiveGate.verifyStopPreemptedBeforeFinalizeOrCleanupDetailed(
                        store: journalStore,
                        verifier: liveProcessVerifier,
                        includePreviousDaemon: true,
                        preserveRetryableHandoffOnPendingCleanup: true
                    ) {
                        throw CoreError(kind: .unsupported, message: outcome.error)
                    }
                    let errMsg = "所有活跃配置均收到停止指令，更新已取消"
                    do {
                        try journalStore.transition(phase: "stop_preempted", error: errMsg)
                    } catch {
                        throw CoreError(kind: .unsupported, message: CoreError.wrap(error).message)
                    }
                    cleanupStagedArtifacts(removePreviousBackup: true)
                    throw CoreError(kind: .unsupported, message: errMsg)
                }

                // Pre-swap verification outside `handoff.lock` first (allows graceful wait on stopping Daemons).
                if let blockErr = await UpdateHandoffLiveGate.verifyReadyToSwapBeforeBundleReplace(
                    store: journalStore,
                    verifier: liveProcessVerifier,
                    preparedIndices: preparedIndices
                ) {
                    throw CoreError(kind: .unsupported, message: blockErr)
                }

                // 4c. S3.25 + S3.28: Hold exclusive cross-process `handoff.lock` across FINAL install-wide recheck,
                //     `"swapping"` persistence, AND single-syscall atomic `RENAME_SWAP`!
                //     Eliminates any window where profile B's GUI or headless agent revives an old Daemon right before swap!
                let swapLock = try await UpdateHandoffLockHandle.acquire(baseDir: journalLoc.baseDir)
                defer { swapLock.release() }

                if let blockErr = await UpdateHandoffLiveGate.verifyReadyToSwapBeforeBundleReplace(
                    store: journalStore,
                    verifier: liveProcessVerifier,
                    preparedIndices: preparedIndices
                ) {
                    throw CoreError(kind: .unsupported, message: blockErr)
                }
                preparedIndices = journalStore.journal.profiles.indices.filter { journalStore.journal.profiles[$0].phase == "prepared" }
                if preparedIndices.isEmpty {
                    let errMsg = "换包前所有活跃配置均收到停止指令，更新已取消"
                    do {
                        try journalStore.transition(phase: "stop_preempted", error: errMsg)
                    } catch {
                        throw CoreError(kind: .unsupported, message: CoreError.wrap(error).message)
                    }
                    cleanupStagedArtifacts(removePreviousBackup: true)
                    throw CoreError(kind: .unsupported, message: errMsg)
                }

                // Record `previousVersionPath = swapPartnerApp.path` (which atomically becomes the verified OLD bundle upon `RENAME_SWAP`)!
                journalStore.journal.previousVersionPath = swapPartnerApp.path
                do {
                    try journalStore.transition(phase: "swapping")
                } catch {
                    journalStore.journal.previousVersionPath = target.path
                    swapLock.release()
                    try await executeRollback(
                        failureReason: "journal_persist_failed",
                        failureMessage: "无法写入换包交接日志，已保留旧版本并恢复运行",
                        restoreBundle: false
                    )
                }
                do {
                    try AtomicBundleSwapper.swapBundles(partner: swapPartnerApp, target: target)
                } catch {
                    journalStore.journal.previousVersionPath = target.path
                    swapLock.release()
                    try await executeRollback(
                        failureReason: "swap_failed",
                        failureMessage: "替换新版应用失败，已保留旧版本",
                        restoreBundle: false
                    )
                }
            },
            onPostSwapPersistFailure: { _ in
                try await executeRollback(failureReason: "journal_persist_failed", failureMessage: "换包后交接日志写入失败，已回退旧版本")
            },
            launchAndVerifyCandidates: {
                // 4d. Launch candidate Daemons & verify offline-decoupled local readiness within 30s deadline (F03 / R09 / S3.23 / S3.25).
                for idx in preparedIndices {
                    let dir = URL(fileURLWithPath: journalStore.journal.profiles[idx].profileDir)
                    let stopPreemptedBeforeSpawn: Bool
                    do {
                        stopPreemptedBeforeSpawn = try LocalDeviceController.isProfileStopPreempted(profileDir: dir)
                    } catch {
                        let errMsg = "候选启动前状态账本读取失败：\(CoreError.wrap(error).message)"
                        journalStore.journal.profiles[idx].phase = "blocked_unverified"
                        journalStore.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                        throw CoreError(kind: .unsupported, message: errMsg)
                    }
                    if stopPreemptedBeforeSpawn {
                        journalStore.journal.profiles[idx].phase = "stop_preempted"
                        journalStore.journal.stopIntent = true
                        if let outcome = await UpdateHandoffLiveGate.verifyOnlineCandidateStoppedDaemonReleased(
                            store: journalStore,
                            verifier: liveProcessVerifier,
                            idx: idx
                        ) {
                            throw CoreError(kind: .unsupported, message: outcome.error)
                        }
                        journalStore.persistTerminalBestEffort(phase: "verifying_candidates", error: nil)
                        continue
                    }
                    // Phase 1 (`S3.32` / `S3.60` / `S3.78`): Use shared production `UpdateHandoffLiveGate.reserveCandidateLaunch`
                    // so a first-write failure (ZERO OS process created) cleanly reverts `phase` off `"launching_candidate"`
                    // and clears `candidateDaemonLaunchPending = false` before rolling back!
                    do {
                        try UpdateHandoffLiveGate.reserveCandidateLaunch(store: journalStore, idx: idx)
                    } catch {
                        try await executeRollback(failureReason: "journal_persist_failed", failureMessage: "候选启动日志写入失败，已回退旧版本")
                    }
                    let launched: (pid: Int32, processCreateTime: String?)
                    do {
                        launched = try LocalDeviceController.shared.spawnDaemonForHandoff(
                            profileDir: dir,
                            appBundleURL: target,
                            trustedManifestURL: candidateManifestCopy,
                            expectedRootDigest: prepared.candidateRootDigest
                        )
                    } catch let DaemonSpawnError.postLaunchBootstrapFailed(pid, ct, msg) {
                        if UpdateHandoffJournal.isValidProcessID(Int(pid)) {
                            journalStore.journal.profiles[idx].candidateDaemonPid = Int(pid)
                            journalStore.journal.profiles[idx].candidateDaemonCreateTime = ct
                            journalStore.journal.profiles[idx].candidateDaemonLaunchPending = false
                        } else {
                            journalStore.journal.profiles[idx].candidateDaemonLaunchPending = true
                        }
                        journalStore.journal.profiles[idx].phase = "failed"
                        journalStore.journal.profiles[idx].error = msg
                        journalStore.persistTerminalBestEffort(phase: "verifying_candidates", error: msg)
                        try await executeRollback(failureReason: "candidate_launch_failed", failureMessage: "新版后台创建后引导失败，已回退旧版本")
                    } catch {
                        journalStore.journal.profiles[idx].candidateDaemonLaunchPending = false
                        journalStore.journal.profiles[idx].phase = "failed"
                        journalStore.journal.profiles[idx].error = CoreError.wrap(error).message
                        journalStore.persistTerminalBestEffort(phase: "verifying_candidates", error: journalStore.journal.profiles[idx].error)
                        try await executeRollback(failureReason: "candidate_launch_failed", failureMessage: "新版后台启动失败，已回退旧版本")
                    }
                    // Phase 2 (`S3.32`): Persist newly spawned `(candidateDaemonPid, candidateDaemonCreateTime)` & clear pending flag IMMEDIATELY!
                    journalStore.journal.profiles[idx].candidateDaemonPid = Int(launched.pid)
                    journalStore.journal.profiles[idx].candidateDaemonCreateTime = launched.processCreateTime
                    journalStore.journal.profiles[idx].candidateDaemonLaunchPending = false
                    do {
                        try journalStore.persist()
                    } catch {
                        try await executeRollback(failureReason: "journal_persist_failed", failureMessage: "候选进程日志写入失败，已回退旧版本")
                    }

                    let readyDeadline = Date().addingTimeInterval(30)
                    var ready = false
                    var preempted = false
                    // Keep only a stage code in the rollback journal, never raw IPC payloads.
                    var waitingFor = "runtime_lock"
                    while Date() < readyDeadline {
                        // S3.23: Strict ledger check (ZERO `try?`!) during candidate readiness wait!
                        do {
                            if try LocalDeviceController.isProfileStopPreempted(profileDir: dir) {
                                preempted = true
                                break
                            }
                        } catch {
                            let errMsg = "候选就绪等待期间状态账本读取失败：\(CoreError.wrap(error).message)"
                            journalStore.journal.profiles[idx].phase = "blocked_unverified"
                            journalStore.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                            throw CoreError(kind: .unsupported, message: errMsg)
                        }
                        if LocalDeviceController.isProcessExitedVerified(pid: launched.pid, expectedCreateTime: journalStore.journal.profiles[idx].candidateDaemonCreateTime) {
                            journalStore.journal.profiles[idx].phase = "failed"
                            journalStore.journal.profiles[idx].error = "新版后台在就绪前退出"
                            journalStore.persistTerminalBestEffort(phase: "verifying_candidates", error: journalStore.journal.profiles[idx].error)
                            try await executeRollback(failureReason: "candidate_crashed", failureMessage: "新版后台启动异常，已回退旧版本")
                        }
                        // S3.25: Require STRICT `(ownerPid, ownerCreateTime)` identity match before probing candidate health!
                        waitingFor = "runtime_lock"
                        if let lockInfo = try? LocalDeviceController.inspectRuntimeLockRecord(profileDir: dir),
                           UpdateHandoffLiveGate.matchesRecordedIdentity(
                               lock: RecoveryLockInspection(active: lockInfo.active, ownerPid: lockInfo.ownerPid, ownerCreateTime: lockInfo.ownerCreateTime),
                               pid: Int(launched.pid),
                               createTime: launched.processCreateTime
                           )
                        {
                            waitingFor = "coordinator_ipc"
                            if let probe = try? await LocalDeviceController.shared.connectCoordinatorIpc(
                                profileDir: dir,
                                appBundleURL: target,
                                expectedPeerPid: launched.pid,
                                expectedPeerCreateTime: launched.processCreateTime
                            ) {
                                defer { probe.close() }
                                waitingFor = "health_reply"
                                // S3.94 / S3.99: Use shared production IPC health mapper and explicitly reject `health.isDraining == true`!
                                if let health = await UpdateHandoffLiveGate.probeDaemonHealthOverIpc(
                                    fetchPing: { try await probe.ping() },
                                    fetchHandoffStatus: { try await probe.handoffStatus() }
                                ) {
                                    if health.stopPreempted {
                                        preempted = true
                                        break
                                    }
                                    if let localErr = health.localError, !localErr.isEmpty {
                                        journalStore.journal.profiles[idx].phase = "failed"
                                        journalStore.journal.profiles[idx].error = localErr
                                        journalStore.persistTerminalBestEffort(phase: "verifying_candidates", error: localErr)
                                        try await executeRollback(failureReason: "candidate_local_error", failureMessage: "新版后台本地初始化失败，已回退旧版本")
                                    }
                                    waitingFor = "local_ready"
                                    if health.localReady && health.runtimeLockHeld && health.dbReady && !health.isDraining {
                                        if health.hasLiveHerdrTerminals && !health.endpointsReclaimed {
                                            waitingFor = "endpoints"
                                            if health.endpointReclaimFailedDefinitively {
                                                journalStore.journal.profiles[idx].phase = "failed"
                                                journalStore.journal.profiles[idx].error = "候选后台未能回收原有固定端点"
                                                journalStore.persistTerminalBestEffort(phase: "verifying_candidates", error: journalStore.journal.profiles[idx].error)
                                                try await executeRollback(failureReason: "endpoints_not_reclaimed", failureMessage: "新版后台未能回收原有通信端点，已回退旧版本")
                                            }
                                        } else {
                                            journalStore.journal.profiles[idx].phase = "candidate_ready"
                                            journalStore.journal.profiles[idx].candidateDaemonLaunchPending = nil
                                            journalStore.journal.profiles[idx].endpointsVerified = health.endpointsReclaimed
                                            journalStore.journal.profiles[idx].error = nil
                                            ready = true
                                            do {
                                                try journalStore.persist()
                                            } catch {
                                                try await executeRollback(failureReason: "journal_persist_failed", failureMessage: "候选就绪日志写入失败，已回退旧版本")
                                            }
                                            break
                                        }
                                    }
                                }
                            }
                        }
                        try? await Task.sleep(for: .milliseconds(150))
                    }

                    if preempted {
                        journalStore.journal.profiles[idx].phase = "stop_preempted"
                        journalStore.journal.stopIntent = true
                        if let outcome = await UpdateHandoffLiveGate.verifyOnlineCandidateStoppedDaemonReleased(
                            store: journalStore,
                            verifier: liveProcessVerifier,
                            idx: idx
                        ) {
                            throw CoreError(kind: .unsupported, message: outcome.error)
                        }
                        journalStore.persistTerminalBestEffort(phase: "verifying_candidates", error: nil)
                        continue
                    }
                    if !ready {
                        journalStore.journal.profiles[idx].phase = "failed"
                        journalStore.journal.profiles[idx].error = "新版后台未在 30 秒内完成本地就绪"
                        journalStore.persistTerminalBestEffort(phase: "verifying_candidates", error: journalStore.journal.profiles[idx].error)
                        try await executeRollback(failureReason: "candidate_ready_timeout, stage=\(waitingFor)", failureMessage: "新版后台启动超时，已回退旧版本")
                    }
                }

                // S3.18 / S3.23 / S3.24 / S3.146: Strictly reload ALL stop intents (catching A flipping to `stopping` while waiting on B!)
                // and verify EVERY `stop_preempted` profile exited, unlocked, & completed cleanup BEFORE committing or deleting backup,
                // preserving `verifying_candidates` + healthy `candidate_ready` siblings when a stopped profile exited & unlocked with `partial_unknown`!
                if let outcome = await UpdateHandoffLiveGate.verifyOnlinePostSwapStopsBeforeFinalize(
                    store: journalStore,
                    verifier: liveProcessVerifier
                ) {
                    throw CoreError(kind: .unsupported, message: outcome.error)
                }

                // S3.27 / S3.38 / S3.85: If ALL prepared profiles became `stop_preempted` AFTER swap, retain `previousBackupApp`
                // until NEW GUI confirms boot via `pendingRelaunchSettlement = "candidate_all_stopped"`, and on synchronous
                // relaunch helper failure hold `handoff.lock` + re-verify live `target` (still candidate, NEVER third-party X!)
                // & `swapPartnerApp` (still trusted previousAppIdentity + previous manifest) BEFORE atomic reverse swap!
                if !preparedIndices.isEmpty && preparedIndices.allSatisfy({ journalStore.journal.profiles[$0].phase == "stop_preempted" }) {
                    let settlement = await UpdateHandoffLiveGate.settlePostSwapAllStopPreempted(
                        store: journalStore,
                        verifier: liveProcessVerifier,
                        targetAppPath: target.path,
                        acquireHandoffLock: {
                            let handle = try await UpdateHandoffLockHandle.acquire(baseDir: journalLoc.baseDir)
                            return { handle.release() }
                        },
                        launchRelaunch: { appPath in
                            try Self.launchDetachedRelaunch(
                                work: prepared.work,
                                target: URL(fileURLWithPath: appPath),
                                relaunchArgs: relaunchArgs,
                                backupApp: swapPartnerApp,
                                controlledRollback: MacRelaunchScriptBuilder.ControlledRollbackSpec(
                                    baseDir: journalLoc.baseDir,
                                    journalURL: journalLoc.url,
                                    handoffId: handoffID,
                                    expectedCoordinatorPid: Int(selfPid),
                                    expectedCoordinatorCreateTime: selfCreateTime,
                                    expectedSettlement: UpdateHandoffJournal.settlementCandidateAllStopped,
                                    expectedTargetIdentity: prepared.candidateIdentity,
                                    expectedBackupIdentity: previousAppIdentity,
                                    expectedBackupManifestPath: previousManifestCopy.path,
                                    expectedBackupDigest: previousRootDigest,
                                    isFixture: options.fixture
                                ),
                                isFixture: options.fixture
                            )
                        },
                        verifyBeforeRestoreOnLaunchFailure: {
                            // S3.85 / S3.92: Strictly positive-proof verification via shared `verifyAllStopCompensationBundles`
                            // (ZERO `try?` skipping unreadable targets!) — target MUST still read as `candidateIdentity`
                            // and backup MUST still read as `previousAppIdentity` with valid old executor manifest!
                            try UpdateHandoffLiveGate.verifyAllStopCompensationBundles(
                                targetPath: target.path,
                                expectedCandidate: prepared.candidateIdentity,
                                backupPath: swapPartnerApp.path,
                                expectedPrevious: previousAppIdentity,
                                readIdentity: { path in
                                    try Self.readBundleIdentity(appURL: URL(fileURLWithPath: path), isFixture: options.fixture)
                                },
                                verifyOldManifest: { backupPath in
                                    _ = try LocalDeviceController.verifyAppBundleExecutorManifest(
                                        appURL: URL(fileURLWithPath: backupPath),
                                        manifestURL: previousManifestCopy,
                                        expectedRootDigest: previousRootDigest,
                                        isFixture: options.fixture
                                    )
                                }
                            )
                        },
                        restorePreviousBundleOnLaunchFailure: {
                            try AtomicBundleSwapper.swapBundles(partner: swapPartnerApp, target: target)
                            journalStore.journal.previousVersionPath = target.path
                        },
                        cleanupArtifacts: { removePrev in
                            cleanupStagedArtifacts(removePreviousBackup: removePrev)
                        }
                    )
                    switch settlement {
                    case .relaunchMatchingGui:
                        keepWorkForRelaunch = true
                        Self.detachMountOnly(prepared.mount)
                        mountDetached = true
                        handedOff = true
                        await onBeforeQuit?()
                        TerminationCoordinator.shared.requestQuit(reason: .appUpdateInstall)
                        return
                    case .keepCurrentGui(_, let msg):
                        throw CoreError(kind: .unsupported, message: msg)
                    case .blocked(let msg):
                        throw CoreError(kind: .unsupported, message: msg)
                    }
                }

                // 5. S3.49 / S3.98 / S3.122: At least one candidate Daemon is active & healthy on NEW `.app`!
                //    `settlePostSwapActiveCandidatesRelaunch` runs the final async stop-verification wait AND THEN
                //    performs the zero-`await` synchronous active-candidate recheck RIGHT BEFORE writing
                //    `pendingRelaunchSettlement = "candidate_active_relaunch"` or launching the detached relaunch helper,
                //    invoking `executeRollback` if any active candidate exited during the final stop wait!
                //    Defer terminal `"committed"` & deletion of `previousBackupApp` until the NEW target GUI confirms boot,
                //    and NEVER blind-swap `.app` back while candidates run!
                let activeSettlement = await UpdateHandoffLiveGate.settlePostSwapActiveCandidatesRelaunch(
                    store: journalStore,
                    verifier: liveProcessVerifier,
                    targetAppPath: target.path,
                    onCandidateExitedBeforeLaunch: { _, _ in
                        try await executeRollback(
                            failureReason: "candidate_crashed",
                            failureMessage: "最终提交前发现新版后台退出，已回退旧版本"
                        )
                    },
                    launchRelaunch: { appPath in
                        try Self.launchDetachedRelaunch(
                            work: prepared.work,
                            target: URL(fileURLWithPath: appPath),
                            relaunchArgs: relaunchArgs,
                            backupApp: swapPartnerApp,
                            allowSwapRollbackOnOpenFailure: false,
                            isFixture: options.fixture
                        )
                    }
                )
                switch activeSettlement {
                case .relaunchMatchingGui:
                    keepWorkForRelaunch = true
                    Self.detachMountOnly(prepared.mount)
                    mountDetached = true
                    handedOff = true
                    await onBeforeQuit?()
                    TerminationCoordinator.shared.requestQuit(reason: .appUpdateInstall)
                    return
                case .keepCurrentGui(_, let msg):
                    throw CoreError(kind: .unsupported, message: msg)
                case .blocked(let msg):
                    throw CoreError(kind: .unsupported, message: msg)
                }
            }
        )
    }

    nonisolated private static func handoffJournalLocation(
        options: LaunchOptions,
        createBaseDir: Bool = false
    ) throws -> (url: URL, baseDir: URL) {
        let fm = FileManager.default
        let baseDir: URL
        let handoffDir: URL
        if options.fixture {
            let profileComponent = (try? options.validatedFixtureProfile()) ?? options.effectiveProfile
            baseDir = fm.temporaryDirectory.appendingPathComponent("nexbot-fixture-handoff/\(profileComponent)", isDirectory: true)
            handoffDir = baseDir
        } else {
            let appSupport = try fm.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: createBaseDir)
            baseDir = appSupport.appendingPathComponent("NexBot", isDirectory: true)
            handoffDir = baseDir.appendingPathComponent("handoff", isDirectory: true)
        }
        if createBaseDir && !fm.fileExists(atPath: baseDir.path) {
            try fm.createDirectory(at: baseDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        }
        return (url: handoffDir.appendingPathComponent(UpdateHandoffJournal.filename), baseDir: baseDir)
    }

    nonisolated private static func handoffBackupDirURL(handoffId: String, options: LaunchOptions) throws -> URL {
        let fm = FileManager.default
        if options.fixture {
            let profileComponent = (try? options.validatedFixtureProfile()) ?? options.effectiveProfile
            return fm.temporaryDirectory.appendingPathComponent("nexbot-fixture-backup/\(profileComponent)/\(handoffId)", isDirectory: true)
        }
        let appSupport = try fm.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
        return appSupport.appendingPathComponent("NexBot/runtime-backup/\(handoffId)", isDirectory: true)
    }

    /// Installs a newer build that an installer-image launch staged for this installation, through the same verified
    /// handoff, background drain, atomic swap and rollback as a downloaded update.
    func installPendingLocalUpdateIfNeeded() async {
        let options = LaunchOptions.current
        guard !options.fixture, !options.daemonAgent, normalLaunchEntered, handoffBlockMessage == nil,
              !installing, !checking, inFlightRecoveryTask == nil, activeInstallHandoffId == nil,
              MacInstallCoordinator.isUpdatableInstall(Bundle.main.bundleURL),
              let pending = MacInstallCoordinator.takePendingLocalUpdate(installedBundle: Bundle.main.bundleURL)
        else { return }
        file = pending.app
        readyOffer = nil
        localCandidateVersion = pending.version
        checkError = nil
        status = .ready(pending.version)
        do {
            try await install()
        } catch {
            localInstallError = (error as? CoreError)?.message ?? "安装更新失败"
        }
    }

    nonisolated private static func strictDetachMount(_ mount: URL?) throws {
        guard let mount else { return }
        if (try? run("/usr/bin/hdiutil", ["detach", "-quiet", mount.path])) != nil {
            return
        }
        if (try? run("/usr/bin/hdiutil", ["detach", "-force", "-quiet", mount.path])) != nil {
            return
        }
        throw CoreError(kind: .unsupported, message: "卸载更新镜像失败")
    }

    nonisolated private static func detachMountOnly(_ mount: URL?) {
        guard let mount else { return }
        _ = try? run("/usr/bin/hdiutil", ["detach", "-quiet", mount.path])
    }

    nonisolated private static func cleanupPreparedMount(_ mount: URL?, work: URL) {
        if let mount {
            _ = try? run("/usr/bin/hdiutil", ["detach", "-quiet", mount.path])
        }
        try? FileManager.default.removeItem(at: work)
    }

    /// Reads main `.app` identity (`bundleIdentifier`, `shortVersion`, `bundleVersion`, main executable SHA-256) (`S3.39`).
    /// Production ALWAYS enforces `AppBundleIdentity.read(from:)` strictly; only `--fixture` synthetic test bundles
    /// lacking a compiled Mach-O executable may fall back to Info.plist fields.
    nonisolated private static func readBundleIdentity(appURL: URL, isFixture: Bool) throws -> AppBundleIdentity {
        do {
            return try AppBundleIdentity.read(from: appURL)
        } catch {
            guard isFixture else { throw error }
            let infoURL = appURL.appendingPathComponent("Contents/Info.plist")
            guard let info = NSDictionary(contentsOf: infoURL),
                  let bid = info["CFBundleIdentifier"] as? String, !bid.isEmpty,
                  let shortVer = info["CFBundleShortVersionString"] as? String, !shortVer.isEmpty
            else {
                throw error
            }
            let buildVer = (info["CFBundleVersion"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? shortVer
            return AppBundleIdentity(
                bundleIdentifier: bid,
                shortVersion: shortVer,
                bundleVersion: buildVer,
                executableDigest: String(repeating: "f", count: 64)
            )
        }
    }

    /// Mounts the DMG (or copies a locally staged `.app` into private work space) and validates the candidate app's
    /// Info.plist, deep codesign, `AppBundleIdentity`, AND bundle-anchored `runtime-manifest.json`.
    nonisolated private static func mountAndVerifyCandidate(
        dmg: URL,
        version: String,
        bundleID: String,
        isFixture: Bool
    ) throws -> (app: URL, mount: URL?, work: URL, candidateRootDigest: String, candidateIdentity: AppBundleIdentity) {
        let work = FileManager.default.temporaryDirectory.appendingPathComponent("NexBotUpdate-\(UUID().uuidString)", isDirectory: true)
        let mount: URL?
        let app: URL
        if dmg.pathExtension.lowercased() == "app" {
            mount = nil
            let candidateDir = work.appendingPathComponent("candidate", isDirectory: true)
            try FileManager.default.createDirectory(at: candidateDir, withIntermediateDirectories: true)
            app = candidateDir.appendingPathComponent("NexBot.app")
            do {
                try run("/usr/bin/ditto", [dmg.path, app.path])
            } catch {
                try? FileManager.default.removeItem(at: work)
                throw error
            }
        } else {
            let mountPoint = work.appendingPathComponent("mount", isDirectory: true)
            try FileManager.default.createDirectory(at: mountPoint, withIntermediateDirectories: true)
            try run("/usr/bin/hdiutil", ["attach", "-nobrowse", "-readonly", "-noautoopen", "-mountpoint", mountPoint.path, dmg.path])
            mount = mountPoint
            app = mountPoint.appendingPathComponent("NexBot.app")
        }
        let info = NSDictionary(contentsOf: app.appendingPathComponent("Contents/Info.plist"))
        guard info?["CFBundleIdentifier"] as? String == bundleID, info?["CFBundleShortVersionString"] as? String == version,
              (try? run("/usr/bin/codesign", ["--verify", "--deep", "--strict", app.path])) != nil else {
            detachMountOnly(mount)
            try? FileManager.default.removeItem(at: work)
            throw CoreError(kind: .http, message: "更新文件不是有效的 NexBot", status: 0)
        }
        let digest: String
        let identity: AppBundleIdentity
        do {
            digest = try LocalDeviceController.verifyAppBundleExecutorManifest(appURL: app, isFixture: isFixture)
            identity = try Self.readBundleIdentity(appURL: app, isFixture: isFixture)
        } catch {
            detachMountOnly(mount)
            try? FileManager.default.removeItem(at: work)
            throw error
        }
        return (app: app, mount: mount, work: work, candidateRootDigest: digest, candidateIdentity: identity)
    }

    /// Launches minimal detached relaunch helper (`S3.08` / `S3.28` / `S3.38` / `S3.49` / `S3.102`).
    /// - When `backupApp != nil && allowSwapRollbackOnOpenFailure == true` (idle / all-stopped swaps with ZERO active candidates):
    ///   REQUIRES a complete `controlledRollback` spec and stages `nexbot-mac-helper` (`--controlled-swap-rollback`) into
    ///   `work/swap-helper` so post-exit `/usr/bin/open` failure verifies `handoff.lock`, generation, settlement, install-wide
    ///   cleanup/locks, and positive bundle identities + old manifest BEFORE single-syscall `Darwin.renamex_np(..., RENAME_SWAP)`!
    /// - When `allowSwapRollbackOnOpenFailure == false` (active-candidate update, `S3.49`): NEVER invokes `swap-helper` while
    ///   candidates run; retries `open` boundedly and preserves `$WORK_DIR` & `backupApp` with `failed:open_failed_candidates_active`!
    nonisolated private static func launchDetachedRelaunch(
        work: URL,
        target: URL,
        relaunchArgs: [String],
        backupApp: URL? = nil,
        allowSwapRollbackOnOpenFailure: Bool = true,
        controlledRollback: MacRelaunchScriptBuilder.ControlledRollbackSpec? = nil,
        isFixture: Bool = false
    ) throws {
        var swapHelperPath: String?
        if allowSwapRollbackOnOpenFailure, let backupApp, controlledRollback != nil {
            let helperRel = "Contents/Resources/Executor/client-executor/mac-helper/nexbot-mac-helper"
            let candidates = [
                backupApp.appendingPathComponent(helperRel),
                target.appendingPathComponent(helperRel),
                Bundle.main.bundleURL.appendingPathComponent(helperRel),
            ]
            let fm = FileManager.default
            if let sourceHelper = candidates.first(where: { fm.isExecutableFile(atPath: $0.path) }) {
                let stagedHelper = work.appendingPathComponent("swap-helper")
                try? fm.removeItem(at: stagedHelper)
                try fm.copyItem(at: sourceHelper, to: stagedHelper)
                try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: stagedHelper.path)
                swapHelperPath = stagedHelper.path
            } else if !isFixture {
                throw CoreError(kind: .unsupported, message: "缺少受控原子回退助手，无法安全重开新版应用")
            }
        }
        let statusFile = work.appendingPathComponent("relaunch-status.txt")
        let spec = MacRelaunchScriptBuilder.Spec(
            workDir: work,
            targetApp: target,
            relaunchArgs: relaunchArgs,
            backupApp: backupApp,
            statusFile: statusFile,
            swapHelperPath: swapHelperPath,
            fallbackRelaunchArgs: relaunchArgs,
            allowSwapRollbackOnOpenFailure: allowSwapRollbackOnOpenFailure,
            controlledRollback: controlledRollback,
            tools: .production
        )
        let script = try MacRelaunchScriptBuilder.writeScript(to: work.appendingPathComponent("relaunch.sh"), spec: spec)
        let helper = Process()
        helper.executableURL = URL(fileURLWithPath: "/bin/sh")
        helper.arguments = [script.path, String(ProcessInfo.processInfo.processIdentifier)]
        try helper.run()
    }

    @discardableResult
    nonisolated private static func run(_ tool: String, _ arguments: [String]) throws -> Int32 {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: tool)
        process.arguments = arguments
        process.standardOutput = FileHandle.nullDevice; process.standardError = FileHandle.nullDevice
        try process.run(); process.waitUntilExit()
        guard process.terminationStatus == 0 else { throw CoreError(kind: .http, message: "安装更新失败", status: 0) }
        return process.terminationStatus
    }
}

/// "新版本 x 已就绪 [立即更新]" below the workspace once a verified update is downloaded.
struct UpdateBanner: View {
    @State private var updater = AppUpdater.shared
    @State private var error: String?

    var body: some View {
        if case .ready(let version) = updater.status {
            HStack(spacing: 10) {
                Text("新版本 \(version) 已就绪").font(Theme.font(12)).foregroundStyle(Theme.foreground)
                if let error = error ?? updater.localInstallError {
                    Text(error).font(Theme.font(12)).foregroundStyle(Theme.danger)
                }
                Spacer()
                Button(updater.installing ? "正在更新…" : "立即更新") {
                    error = nil
                    Task { do { try await updater.install() } catch { self.error = (error as? CoreError)?.message ?? "安装更新失败" } }
                }
                .disabled(updater.installing)
            }
            .padding(.horizontal, 14).padding(.vertical, 8)
            .background(Theme.card)
            .overlay(alignment: .bottom) { Hairline(vertical: false) }
            .onChange(of: updater.installing) { _, installing in
                if installing { error = nil }
            }
        }
    }
}
