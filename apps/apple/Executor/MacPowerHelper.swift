// NexBot macOS native keep-awake, wake, network, power-source and lock-state helper.
// Compiled by `scripts/build-mac-executor.mjs` and signed with plain hardened runtime (NO JIT entitlements).
// Speaks newline-delimited JSON on stdin/stdout:
//   stdout -> Node: ready, lock, wake, sleep, power, network, keep_awake, session_switch, pong
//   stdin  <- Node: { "op": "set_keep_awake", "enabled": bool, "reason": string }
//                   { "op": "ping", "id": string }
//                   { "op": "quit" }
//
// Invariants:
// - Uses ONLY kIOPMAssertionTypePreventUserIdleSystemSleep (never PreventUserIdleDisplaySleep).
// - Checks IOPMAssertionRelease return code and retains handle/active flag on failure (S1.12).
// - Treats DistributedNotificationCenter as an untrusted hint only: ALWAYS re-verifies lock state via
//   CGSessionCopyCurrentDictionary + on-screen lock-shield window check, failing closed to "unknown" (S1.02).
// - Invalidates lock state to "unknown" on willSleep and re-verifies on didWake (S1.02).
// - Uses NWPathMonitor to emit production network availability / interface change events (S1.15).
// - Respects CoreFoundation Get vs Copy ownership rules on IOPSGetProvidingPowerSourceType (S1.22).
// - Entry point stays private to satisfy Swift access control (S1.10).

import Foundation
import AppKit
import CommonCrypto
import CoreGraphics
import Darwin
import IOKit.pwr_mgt
import IOKit.ps
import Network

private let kMaxProcPathBytes = 4096

private struct PowerStatus {
    let powerSource: String
    let lowBattery: Bool
    let batteryPercent: Int?
}

private struct MacWindowAudit {
    let layer: Int
    let ownerPid: Int32
    let ownerUid: UInt32?
    let executablePath: String?
    let bundleId: String?
    let ownerName: String?
}

private struct MacFrontmostAppAudit {
    let pid: Int32
    let uid: UInt32?
    let executablePath: String?
    let bundleId: String?
    let isActive: Bool
}

private struct MacLockSnapshot {
    let currentUid: UInt32
    let hasSessionDict: Bool
    let onConsole: Bool
    let sessionUid: UInt32?
    let loginDone: Bool
    let explicitScreenLocked: Bool?
    let windows: [MacWindowAudit]?
    let frontmostApp: MacFrontmostAppAudit?
}

private struct MacLockEvaluation {
    let state: String
    let evidence: [String: Any]
}

private func isKnownLockOrScreensaverProcess(bundleId: String?, executablePath: String?, ownerName: String?, layer: Int) -> Bool {
    if bundleId == "com.apple.ScreenSaver.Engine" || bundleId == "com.apple.LockScreen" {
        return true
    }
    if let path = executablePath {
        if path.hasSuffix("/ScreenSaverEngine") || path.hasSuffix("/LockScreen") {
            return true
        }
    }
    if ownerName == "ScreenSaverEngine" || ownerName == "LockScreen" {
        return true
    }
    let isLoginWindow = bundleId == "com.apple.loginwindow"
        || (executablePath?.hasSuffix("/loginwindow") ?? false)
        || ownerName == "loginwindow"
    if isLoginWindow && layer >= 1000 {
        return true
    }
    return false
}

private func isDisallowedFrontmostProcess(bundleId: String?, executablePath: String?) -> Bool {
    let disallowedBundles: Set<String> = [
        "com.apple.loginwindow",
        "com.apple.ScreenSaver.Engine",
        "com.apple.LockScreen",
        "com.apple.SecurityAgent",
        "com.apple.CoreServicesUIAgent",
    ]
    if let bid = bundleId, disallowedBundles.contains(bid) {
        return true
    }
    if let path = executablePath {
        if path.hasSuffix("/loginwindow")
            || path.hasSuffix("/ScreenSaverEngine")
            || path.hasSuffix("/LockScreen")
            || path.hasSuffix("/SecurityAgent")
            || path.hasSuffix("/CoreServicesUIAgent") {
            return true
        }
    }
    return false
}

/// Pure, injectable macOS lock-state evaluator (S1.02).
/// Never unlocks on optional kCGWindowOwnerName alone and never ignores unnamed high-layer shields (layer >= 1000).
private func evaluateMacLockSnapshot(_ snapshot: MacLockSnapshot) -> MacLockEvaluation {
    let uidMatch = snapshot.sessionUid == snapshot.currentUid
    var hasLockShield = false
    var hasHighLayerShield = false
    var hasVerifiedDock = false
    var hasVerifiedFrontmost = false

    if let windows = snapshot.windows {
        for win in windows {
            if isKnownLockOrScreensaverProcess(
                bundleId: win.bundleId,
                executablePath: win.executablePath,
                ownerName: win.ownerName,
                layer: win.layer
            ) {
                hasLockShield = true
            } else if win.layer >= 1000 {
                // Any unknown or unnamed window at screensaver/shield layer fails closed (S1.02).
                hasHighLayerShield = true
            }
            let isDock = win.ownerUid == snapshot.currentUid
                && (win.bundleId == "com.apple.dock"
                    || win.executablePath == "/System/Library/CoreServices/Dock.app/Contents/MacOS/Dock")
            if isDock {
                hasVerifiedDock = true
            }
        }
    }

    if let front = snapshot.frontmostApp,
       front.isActive,
       front.uid == snapshot.currentUid,
       let bid = front.bundleId, !bid.isEmpty,
       let path = front.executablePath, !path.isEmpty,
       !isDisallowedFrontmostProcess(bundleId: bid, executablePath: path) {
        hasVerifiedFrontmost = true
    }

    let windowAuditNonEmpty = (snapshot.windows?.isEmpty == false)
    let state: String
    if !snapshot.hasSessionDict || !snapshot.onConsole || !snapshot.loginDone || !uidMatch {
        state = "unknown"
    } else if snapshot.explicitScreenLocked == true || hasLockShield {
        state = "locked"
    } else if !windowAuditNonEmpty || hasHighLayerShield {
        state = "unknown"
    } else if snapshot.explicitScreenLocked == false {
        state = "unlocked"
    } else {
        // When CGSSessionScreenIsLocked is omitted, require independent positive interactive desktop proof:
        // verified current-UID Dock window + verified current-UID active non-lock frontmost app + zero high-layer shields.
        state = (hasVerifiedDock && hasVerifiedFrontmost) ? "unlocked" : "unknown"
    }

    var evidence: [String: Any] = [
        "hasSessionDict": snapshot.hasSessionDict,
        "onConsole": snapshot.onConsole,
        "loginDone": snapshot.loginDone,
        "uidMatch": uidMatch,
        "windowAuditNonEmpty": windowAuditNonEmpty,
        "hasLockShield": hasLockShield,
        "hasHighLayerShield": hasHighLayerShield,
        "hasVerifiedDock": hasVerifiedDock,
        "hasVerifiedFrontmost": hasVerifiedFrontmost,
    ]
    if let explicit = snapshot.explicitScreenLocked {
        evidence["explicitScreenLocked"] = explicit
    } else {
        evidence["explicitScreenLocked"] = NSNull()
    }
    return MacLockEvaluation(state: state, evidence: evidence)
}

private final class MacPowerHelperController: NSObject {
    private let stdoutLock = NSLock()
    private var assertionID: IOPMAssertionID = 0
    private var keepAwakeActive = false
    private var keepAwakeActivity: NSObjectProtocol?
    private var baselineActivity: NSObjectProtocol?
    private var powerRunLoopSource: CFRunLoopSource?
    private var pathMonitor: NWPathMonitor?
    private let pathQueue = DispatchQueue(label: "cn.nexorai.nexbot.mac-helper.network")
    private var lastNetworkOnline: Bool?
    private var sigTermSource: DispatchSourceSignal?
    private var sigIntSource: DispatchSourceSignal?
    private var shuttingDown = false

    func start() {
        // Initialize headless AppKit connection without Dock icon so NSWorkspace wake/sleep/session notifications fire reliably.
        NSApplication.shared.setActivationPolicy(.prohibited)
        // Prevent App Nap from suspending this helper while still allowing system sleep unless keepAwakeActive is true.
        baselineActivity = ProcessInfo.processInfo.beginActivity(
            options: [.userInitiatedAllowingIdleSystemSleep, .suddenTerminationDisabled, .automaticTerminationDisabled],
            reason: "NexBot macOS power and lock-state helper"
        )

        registerNotifications()
        registerPowerSourceObserver()
        registerNetworkMonitor()
        registerSignalHandlers()
        emitReady()
        startStdinReader()
    }

    private func registerNotifications() {
        let distCenter = DistributedNotificationCenter.default()
        distCenter.addObserver(
            self,
            selector: #selector(handleScreenLocked),
            name: Notification.Name("com.apple.screenIsLocked"),
            object: nil,
            suspensionBehavior: .deliverImmediately
        )
        distCenter.addObserver(
            self,
            selector: #selector(handleScreenUnlocked),
            name: Notification.Name("com.apple.screenIsUnlocked"),
            object: nil,
            suspensionBehavior: .deliverImmediately
        )

        let wsCenter = NSWorkspace.shared.notificationCenter
        wsCenter.addObserver(self, selector: #selector(handleDidWake), name: NSWorkspace.didWakeNotification, object: nil)
        wsCenter.addObserver(self, selector: #selector(handleWillSleep), name: NSWorkspace.willSleepNotification, object: nil)
        wsCenter.addObserver(self, selector: #selector(handleSessionResigned), name: NSWorkspace.sessionDidResignActiveNotification, object: nil)
        wsCenter.addObserver(self, selector: #selector(handleSessionBecameActive), name: NSWorkspace.sessionDidBecomeActiveNotification, object: nil)
    }

    private func registerPowerSourceObserver() {
        let context = Unmanaged.passUnretained(self).toOpaque()
        if let source = IOPSNotificationCreateRunLoopSource({ ctx in
            guard let ctx else { return }
            let controller = Unmanaged<MacPowerHelperController>.fromOpaque(ctx).takeUnretainedValue()
            DispatchQueue.main.async {
                controller.handlePowerSourceChanged()
            }
        }, context)?.takeRetainedValue() {
            powerRunLoopSource = source
            CFRunLoopAddSource(CFRunLoopGetMain(), source, .defaultMode)
        }
    }

    private func registerNetworkMonitor() {
        let monitor = NWPathMonitor()
        monitor.pathUpdateHandler = { [weak self] path in
            let online = (path.status == .satisfied)
            DispatchQueue.main.async {
                guard let self, !self.shuttingDown else { return }
                let changed = self.lastNetworkOnline != online
                self.lastNetworkOnline = online
                // Emit both online/offline transitions and interface switches while online so half-open sockets probe immediately.
                self.emit([
                    "type": "network",
                    "online": online,
                    "reason": changed ? "nw_status_changed" : "nw_path_updated",
                ])
            }
        }
        monitor.start(queue: pathQueue)
        pathMonitor = monitor
    }

    private func registerSignalHandlers() {
        signal(SIGTERM, SIG_IGN)
        signal(SIGINT, SIG_IGN)
        signal(SIGPIPE, SIG_IGN)

        let term = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
        term.setEventHandler { [weak self] in self?.shutdown(reason: "sigterm") }
        term.resume()
        sigTermSource = term

        let intr = DispatchSource.makeSignalSource(signal: SIGINT, queue: .main)
        intr.setEventHandler { [weak self] in self?.shutdown(reason: "sigint") }
        intr.resume()
        sigIntSource = intr
    }

    @objc private func handleScreenLocked() {
        // Fail closed immediately on lock notification.
        emit(["type": "lock", "state": "locked", "reason": "screen_is_locked"])
    }

    @objc private func handleScreenUnlocked() {
        // NEVER trust DistributedNotificationCenter blindly (S1.02): always re-verify live session state.
        emitVerifiedLock(reason: "screen_is_unlocked_verified")
    }

    @objc private func handleDidWake() {
        // Invalidate pre-wake desktop state before re-verifying live lock state (S1.02).
        emit(["type": "lock", "state": "unknown", "reason": "did_wake_invalidate"])
        emit(["type": "wake", "reason": "did_wake"])
        handlePowerSourceChanged()
        emitVerifiedLock(reason: "did_wake_verified")
    }

    @objc private func handleWillSleep() {
        // Invalidate pre-sleep desktop state immediately (S1.02).
        emit(["type": "lock", "state": "unknown", "reason": "will_sleep"])
        emit(["type": "sleep", "reason": "will_sleep"])
    }

    @objc private func handleSessionResigned() {
        emit(["type": "session_switch", "reason": "session_resigned"])
    }

    @objc private func handleSessionBecameActive() {
        // Invalidate previous session desktop state before re-verifying (S1.02).
        emit(["type": "lock", "state": "unknown", "reason": "session_switch_invalidate"])
        emitVerifiedLock(reason: "session_became_active_verified")
    }

    private func emitVerifiedLock(reason: String) {
        let eval = evaluateMacLockSnapshot(collectMacLockSnapshot())
        emit([
            "type": "lock",
            "state": eval.state,
            "reason": reason,
            "lockEvidence": eval.evidence,
        ])
    }

    private func handlePowerSourceChanged() {
        let power = readPowerStatus()
        var payload: [String: Any] = [
            "type": "power",
            "powerSource": power.powerSource,
            "lowBattery": power.lowBattery,
        ]
        payload["batteryPercent"] = power.batteryPercent ?? NSNull()
        emit(payload)
        if power.lowBattery && keepAwakeActive {
            setKeepAwake(enabled: false, reason: "low_battery", commandID: nil)
        }
    }

    private func emitReady() {
        let power = readPowerStatus()
        let eval = evaluateMacLockSnapshot(collectMacLockSnapshot())
        var payload: [String: Any] = [
            "type": "ready",
            "platform": "darwin",
            "lockState": eval.state,
            "lockEvidence": eval.evidence,
            "powerSource": power.powerSource,
            "lowBattery": power.lowBattery,
        ]
        payload["batteryPercent"] = power.batteryPercent ?? NSNull()
        emit(payload)
    }

    private func startStdinReader() {
        DispatchQueue.global(qos: .utility).async { [weak self] in
            while let line = Swift.readLine(strippingNewline: true) {
                let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
                if trimmed.isEmpty { continue }
                guard let data = trimmed.data(using: .utf8),
                      let obj = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
                      let op = obj["op"] as? String else {
                    continue
                }
                let enabled = (obj["enabled"] as? Bool) ?? false
                let reason = (obj["reason"] as? String) ?? ""
                let id = obj["id"] as? String
                DispatchQueue.main.async {
                    self?.handleCommand(op: op, enabled: enabled, reason: reason, id: id)
                }
                if op == "quit" {
                    return
                }
            }
            DispatchQueue.main.async {
                self?.shutdown(reason: "stdin_eof")
            }
        }
    }

    private func handleCommand(op: String, enabled: Bool, reason: String, id: String?) {
        if shuttingDown { return }
        switch op {
        case "quit":
            shutdown(reason: "quit")
        case "ping":
            var payload: [String: Any] = ["type": "pong"]
            if let id, !id.isEmpty { payload["id"] = id }
            emit(payload)
        case "set_keep_awake":
            setKeepAwake(enabled: enabled, reason: reason, commandID: id)
        default:
            break
        }
    }

    private func setKeepAwake(enabled requested: Bool, reason requestedReason: String, commandID: String?) {
        var enabled = requested
        var reason = requestedReason
        if enabled {
            let power = readPowerStatus()
            if power.lowBattery {
                enabled = false
                reason = "low_battery"
            }
        }
        var errorMsg: String?
        if enabled && !keepAwakeActive {
            var nextID: IOPMAssertionID = 0
            let status = IOPMAssertionCreateWithName(
                kIOPMAssertionTypePreventUserIdleSystemSleep as CFString,
                IOPMAssertionLevel(kIOPMAssertionLevelOn),
                "NexBot background device and CLI agent execution" as CFString,
                &nextID
            )
            if status == kIOReturnSuccess {
                assertionID = nextID
                keepAwakeActive = true
                keepAwakeActivity = ProcessInfo.processInfo.beginActivity(
                    options: [.idleSystemSleepDisabled, .suddenTerminationDisabled, .automaticTerminationDisabled],
                    reason: "NexBot keep-awake active"
                )
            } else {
                errorMsg = "IOPMAssertionCreateWithName failed: \(status)"
            }
        } else if !enabled && keepAwakeActive {
            errorMsg = releaseKeepAwake()
        }
        var payload: [String: Any] = [
            "type": "keep_awake",
            "active": keepAwakeActive,
            "reason": reason,
        ]
        if let commandID, !commandID.isEmpty { payload["id"] = commandID }
        if let errorMsg { payload["error"] = errorMsg }
        emit(payload)
    }

    @discardableResult
    private func releaseKeepAwake() -> String? {
        guard keepAwakeActive else { return nil }
        if assertionID != 0 {
            let status = IOPMAssertionRelease(assertionID)
            if status != kIOReturnSuccess {
                // Keep assertionID and keepAwakeActive=true intact so supervisor sees failure and retries/restarts (S1.12).
                return "IOPMAssertionRelease failed: \(status)"
            }
            assertionID = 0
        }
        if let token = keepAwakeActivity {
            keepAwakeActivity = nil
            ProcessInfo.processInfo.endActivity(token)
        }
        keepAwakeActive = false
        return nil
    }

    private func readProcessIdentity(_ pid: Int32) -> (uid: UInt32?, executablePath: String?, bundleId: String?) {
        guard pid > 0 else { return (nil, nil, nil) }
        var bsdInfo = proc_bsdinfo()
        let bsdSize = Int32(MemoryLayout<proc_bsdinfo>.size)
        let uid: UInt32? = proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &bsdInfo, bsdSize) == bsdSize ? bsdInfo.pbi_uid : nil
        var pathBuf = [CChar](repeating: 0, count: kMaxProcPathBytes)
        let pathLen = proc_pidpath(pid, &pathBuf, UInt32(pathBuf.count))
        let executablePath: String? = pathLen > 0 ? String(cString: pathBuf) : nil
        let bundleId = NSRunningApplication(processIdentifier: pid)?.bundleIdentifier
        return (uid, executablePath, bundleId)
    }

    private func collectMacLockSnapshot() -> MacLockSnapshot {
        let currentUid = getuid()
        guard let dict = CGSessionCopyCurrentDictionary() as? [String: Any] else {
            return MacLockSnapshot(
                currentUid: currentUid,
                hasSessionDict: false,
                onConsole: false,
                sessionUid: nil,
                loginDone: false,
                explicitScreenLocked: nil,
                windows: nil,
                frontmostApp: nil
            )
        }
        let onConsole = (dict["kCGSSessionOnConsoleKey"] as? Bool)
            ?? (dict["kCGSSessionOnConsoleKey"] as? NSNumber)?.boolValue
            ?? false
        let sessionUidRaw = (dict["kCGSSessionUserIDKey"] as? Int)
            ?? (dict["kCGSSessionUserIDKey"] as? NSNumber)?.intValue
        let sessionUid = sessionUidRaw.flatMap { $0 >= 0 ? UInt32($0) : nil }
        let loginDone = (dict["kCGSessionLoginDoneKey"] as? Bool)
            ?? (dict["kCGSessionLoginDoneKey"] as? NSNumber)?.boolValue
            ?? false
        let explicitLock: Bool?
        if let b = dict["CGSSessionScreenIsLocked"] as? Bool {
            explicitLock = b
        } else if let n = dict["CGSSessionScreenIsLocked"] as? NSNumber {
            explicitLock = n.boolValue
        } else {
            explicitLock = nil
        }

        var identityCache: [Int32: (uid: UInt32?, executablePath: String?, bundleId: String?)] = [:]
        func cachedIdentity(_ pid: Int32) -> (uid: UInt32?, executablePath: String?, bundleId: String?) {
            if let hit = identityCache[pid] { return hit }
            let info = readProcessIdentity(pid)
            identityCache[pid] = info
            return info
        }

        var auditedWindows: [MacWindowAudit]? = nil
        if let rawList = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] {
            auditedWindows = rawList.map { info in
                let layer = (info[kCGWindowLayer as String] as? Int)
                    ?? (info[kCGWindowLayer as String] as? NSNumber)?.intValue
                    ?? 0
                let pid = (info[kCGWindowOwnerPID as String] as? Int32)
                    ?? (info[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value
                    ?? 0
                let ownerName = info[kCGWindowOwnerName as String] as? String
                let proc = cachedIdentity(pid)
                return MacWindowAudit(
                    layer: layer,
                    ownerPid: pid,
                    ownerUid: proc.uid,
                    executablePath: proc.executablePath,
                    bundleId: proc.bundleId,
                    ownerName: ownerName
                )
            }
        }

        var frontmostAudit: MacFrontmostAppAudit? = nil
        if let front = NSWorkspace.shared.frontmostApplication {
            let pid = front.processIdentifier
            let proc = cachedIdentity(pid)
            frontmostAudit = MacFrontmostAppAudit(
                pid: pid,
                uid: proc.uid,
                executablePath: proc.executablePath ?? front.executableURL?.path,
                bundleId: front.bundleIdentifier ?? proc.bundleId,
                isActive: front.isActive
            )
        }

        return MacLockSnapshot(
            currentUid: currentUid,
            hasSessionDict: true,
            onConsole: onConsole,
            sessionUid: sessionUid,
            loginDone: loginDone,
            explicitScreenLocked: explicitLock,
            windows: auditedWindows,
            frontmostApp: frontmostAudit
        )
    }

    private func readPowerStatus() -> PowerStatus {
        guard let snapshot = IOPSCopyPowerSourcesInfo()?.takeRetainedValue(),
              let list = IOPSCopyPowerSourcesList(snapshot)?.takeRetainedValue() as? [CFTypeRef] else {
            return PowerStatus(powerSource: "unknown", lowBattery: false, batteryPercent: nil)
        }
        var source = "unknown"
        // Core Foundation Get rule: borrowed reference — MUST use takeUnretainedValue() (S1.22).
        if let providing = IOPSGetProvidingPowerSourceType(snapshot)?.takeUnretainedValue() as String? {
            if providing == (kIOPSACPowerValue as String) {
                source = "ac"
            } else if providing == (kIOPSBatteryPowerValue as String) {
                source = "dc"
            }
        }
        if list.isEmpty {
            // Desktop Mac (Mac mini / Mac Studio / iMac) without internal battery: always AC-powered.
            return PowerStatus(powerSource: source == "unknown" ? "ac" : source, lowBattery: false, batteryPercent: nil)
        }
        var pct: Int?
        var isCharging = false
        for ps in list {
            guard let desc = IOPSGetPowerSourceDescription(snapshot, ps)?.takeUnretainedValue() as? [String: Any] else {
                continue
            }
            if source == "unknown", let state = desc[kIOPSPowerSourceStateKey as String] as? String {
                if state == (kIOPSACPowerValue as String) {
                    source = "ac"
                } else if state == (kIOPSBatteryPowerValue as String) {
                    source = "dc"
                }
            }
            if let charging = desc[kIOPSIsChargingKey as String] as? Bool {
                isCharging = charging
            }
            if let cur = desc[kIOPSCurrentCapacityKey as String] as? Int,
               let maxCap = desc[kIOPSMaxCapacityKey as String] as? Int,
               maxCap > 0 {
                pct = Int((Double(cur) / Double(maxCap)) * 100.0)
            }
        }
        let lowBattery = (source == "dc") && !isCharging && (pct.map { $0 <= 20 } ?? false)
        return PowerStatus(powerSource: source, lowBattery: lowBattery, batteryPercent: pct)
    }

    private func emit(_ payload: [String: Any]) {
        guard let data = try? JSONSerialization.data(withJSONObject: payload),
              var line = String(data: data, encoding: .utf8) else {
            return
        }
        line.append("\n")
        stdoutLock.lock()
        defer { stdoutLock.unlock() }
        if let outData = line.data(using: .utf8) {
            FileHandle.standardOutput.write(outData)
        }
    }

    private func shutdown(reason: String) {
        if shuttingDown { return }
        shuttingDown = true
        releaseKeepAwake()
        if let token = baselineActivity {
            baselineActivity = nil
            ProcessInfo.processInfo.endActivity(token)
        }
        pathMonitor?.cancel()
        pathMonitor = nil
        if let source = powerRunLoopSource {
            CFRunLoopRemoveSource(CFRunLoopGetMain(), source, .defaultMode)
            powerRunLoopSource = nil
        }
        DistributedNotificationCenter.default().removeObserver(self)
        NSWorkspace.shared.notificationCenter.removeObserver(self)
        _ = reason
        exit(0)
    }
}

/// Controlled locked detached rollback verifier & single-syscall atomic bundle swapper (`--controlled-swap-rollback`, `S3.102` / `S3.103`):
/// Pure Darwin + Foundation + CommonCrypto (ZERO AppKit initialization), used by detached `relaunch.sh` when
/// `/usr/bin/open` fails AFTER the old GUI exits. Completely replaces unconditional 2-arg `--atomic-swap-bundles`!
///
/// Five fail-closed barriers BEFORE `Darwin.renamex_np(backup, target, UInt32(RENAME_SWAP))`:
/// 1. Acquire `<baseDir>/handoff/handoff.lock` (`O_NOFOLLOW` + bounded non-blocking `flock` + inode verification).
/// 2. `O_NOFOLLOW` read `handoff-journal.json` -> match `handoffId`, non-terminal phase, expected settlement,
///    valid PID ranges (`S3.29`), and NO PID-less pending launch markers.
/// 3. Read `<baseDir>/install-profiles.json` + journal profiles -> for EVERY profile verify: `!runtime.lock` active,
///    `desired-state.json` has no pending cleanup / active residual, recorded PIDs exited, AND read-only
///    `<profileDir>/cleanup-spawn.json` has no active/pending/corrupt/contradictory (`S3.103`) reservation (ZERO nested `cleanup-spawn.lock`!).
/// 4. Positively verify `target` main bundle identity (`Info.plist` + executable SHA-256) == `expectedTargetIdentity`,
///    `backup` main bundle identity == `expectedBackupIdentity`, AND `backup` executor `runtime-manifest.json` root digest + per-file SHA-256!
/// 5. Execute single-syscall `RENAME_SWAP` AND atomically transition `handoff-journal.json` to `rolling_back`
///    awaiting previous GUI settlement while still holding `handoff.lock`!
private enum ControlledRollbackHelper {
    private struct BundleIdentity: Codable, Equatable {
        let bundleIdentifier: String
        let shortVersion: String
        let bundleVersion: String
        let executableDigest: String

        var isValid: Bool {
            guard !bundleIdentifier.isEmpty,
                  !shortVersion.isEmpty,
                  executableDigest.count == 64
            else { return false }
            // S3.137: Strictly enforce canonical lowercase 64-hex `[0-9a-f]` matching `AppBundleIdentity.isValid`!
            return executableDigest.unicodeScalars.allSatisfy { s in
                (s.value >= 0x30 && s.value <= 0x39)
                    || (s.value >= 0x61 && s.value <= 0x66)
            }
        }
    }

    private struct LockOwnerRecord: Decodable {
        let version: Int
        let purpose: String
        let pid: Int32
        let processCreateTime: String?
        let host: String
        let token: String
        let createdAt: Double
        let boot: String?
        let uptime: Int

        var isValid: Bool {
            version == 1
                && purpose == "runtime"
                && pid > 0
                && !host.isEmpty
                && UUID(uuidString: token) != nil
                && createdAt.isFinite && createdAt > 0
                && uptime >= 0
        }
    }

    private struct RegistryFile: Decodable {
        let version: Int
        let installs: [String: [String]]
        let incomplete: Bool?
    }

    private struct ArchivedCleanupExit: Decodable {
        let reservationId: String
        let pid: Int
        let processCreateTime: String?
        let verifiedExitedAtMs: Double

        func isValid() -> Bool {
            !reservationId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                && isValidProcessID(pid)
                && verifiedExitedAtMs.isFinite && verifiedExitedAtMs >= 0
        }
    }

    private struct ScopedCleanupRecordLite: Decodable {
        let version: Int
        let reservationId: String
        let pending: Bool
        let pid: Int?
        let processCreateTime: String?
        let updatedAt: Double
        let activeReservation: Bool?
        let archivedVerifiedExits: [ArchivedCleanupExit]?

        var hasActiveReservation: Bool {
            activeReservation ?? true
        }

        func isValid() -> Bool {
            guard version == 1, updatedAt.isFinite, updatedAt >= 0 else { return false }
            if hasActiveReservation {
                guard !reservationId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return false }
                if let pid {
                    guard isValidProcessID(pid) else { return false }
                } else if !pending {
                    // S3.103: Contradictory active record (`pending == false && pid == nil`) MUST fail closed!
                    return false
                }
            } else {
                guard !pending, pid == nil else { return false }
                guard let archives = archivedVerifiedExits, !archives.isEmpty else { return false }
            }
            if let archives = archivedVerifiedExits {
                guard archives.count <= 16 else { return false }
                for item in archives where !item.isValid() {
                    return false
                }
            }
            return true
        }
    }

    private struct ManifestFileEntry: Decodable {
        let sha256: String
        let size: Int
    }

    private struct RuntimeManifest: Decodable {
        let version: Int
        let files: [String: ManifestFileEntry]
        let rootDigest: String
    }

    /// 100% isomorphic mirror of `UpdateHandoffProfileRecord` (`LaunchAgentPolicy.swift:63-95`, `S3.123`):
    /// EVERY non-optional field (`profileDir`, `phase`, `initialCommandSeq`, `wasActiveBeforeHandoff`, `endpointsVerified`)
    /// is strictly required by synthesized `Codable` so `MacPowerHelper` NEVER approves a journal that O GUI cannot decode!
    private struct HandoffProfileRecordStrict: Codable {
        var profileDir: String
        var phase: String
        var initialCommandSeq: Int
        var wasActiveBeforeHandoff: Bool
        var previousDaemonPid: Int?
        var previousDaemonCreateTime: String?
        var candidateDaemonPid: Int?
        var candidateDaemonCreateTime: String?
        var endpointsVerified: Bool
        var error: String?
        var previousDaemonLaunchPending: Bool?
        var candidateDaemonLaunchPending: Bool?
        var drainingRequestSent: Bool?
        var prepareRequestSent: Bool?
        var spawnAttempted: Bool?
        var cleanupDaemonLaunchPending: Bool?
        var cleanupDaemonPid: Int?
        var cleanupDaemonCreateTime: String?
        var cleanupReservationId: String?
        var unverifiedMissingPreviousIdentity: Bool?
    }

    /// 100% isomorphic mirror of `UpdateHandoffJournal` (`LaunchAgentPolicy.swift:303-328`, `S3.123`):
    /// EVERY non-optional top-level field & validation rule matches `UpdateHandoffJournal.decodeStrict(from:)` exactly!
    private struct HandoffJournalStrict: Codable {
        var version: Int
        var kind: String?
        var handoffId: String
        var coordinatorPid: Int?
        var coordinatorCreateTime: String?
        var targetVersion: String
        var authorizedCandidatePath: String
        var candidateManifestPath: String
        var candidateAnchorRootDigest: String
        var candidateAppIdentity: BundleIdentity?
        var previousVersionPath: String
        var previousManifestPath: String
        var previousAnchorRootDigest: String
        var previousAppIdentity: BundleIdentity?
        var installDir: String
        var profiles: [HandoffProfileRecordStrict]
        var stopIntent: Bool
        var phase: String
        var pendingRelaunchSettlement: String?
        var preSwapPartialPreparedAbort: Bool?
        var startedAt: Double
        var updatedAt: Double
        var error: String?

        var effectiveKind: String {
            kind ?? "update_handoff"
        }

        func validateStrict() -> String? {
            guard version == 1 else { return "unsupported journal version" }
            if let kind, !ControlledRollbackHelper.validJournalKinds.contains(kind) {
                return "invalid journal kind"
            }
            if let coordinatorPid, !ControlledRollbackHelper.isValidProcessID(coordinatorPid) {
                return "invalid coordinatorPid"
            }
            if let pendingRelaunchSettlement,
               !ControlledRollbackHelper.validPendingRelaunchSettlements.contains(pendingRelaunchSettlement)
            {
                return "invalid pendingRelaunchSettlement"
            }
            if let candidateAppIdentity, !candidateAppIdentity.isValid {
                return "invalid candidateAppIdentity"
            }
            if let previousAppIdentity, !previousAppIdentity.isValid {
                return "invalid previousAppIdentity"
            }
            guard !handoffId.isEmpty,
                  !targetVersion.isEmpty,
                  !authorizedCandidatePath.isEmpty,
                  !candidateManifestPath.isEmpty,
                  ControlledRollbackHelper.isHexDigest64(candidateAnchorRootDigest),
                  !previousVersionPath.isEmpty,
                  !previousManifestPath.isEmpty,
                  ControlledRollbackHelper.isHexDigest64(previousAnchorRootDigest),
                  !installDir.isEmpty
            else {
                return "missing required journal fields or invalid 64-hex anchor digests"
            }
            guard ControlledRollbackHelper.validOverallPhases.contains(phase) else {
                return "invalid journal overall phase"
            }
            guard startedAt.isFinite && startedAt >= 0 && updatedAt.isFinite && updatedAt >= 0 else {
                return "invalid journal timestamps"
            }
            for profile in profiles {
                guard !profile.profileDir.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                      ControlledRollbackHelper.validProfilePhases.contains(profile.phase),
                      profile.initialCommandSeq >= 0
                else {
                    return "invalid profile entry (profileDir, phase, or initialCommandSeq)"
                }
                if let prevPid = profile.previousDaemonPid, !ControlledRollbackHelper.isValidProcessID(prevPid) {
                    return "invalid previousDaemonPid"
                }
                if let candPid = profile.candidateDaemonPid, !ControlledRollbackHelper.isValidProcessID(candPid) {
                    return "invalid candidateDaemonPid"
                }
                if let cleanPid = profile.cleanupDaemonPid, !ControlledRollbackHelper.isValidProcessID(cleanPid) {
                    return "invalid cleanupDaemonPid"
                }
            }
            return nil
        }
    }

    private static let validJournalKinds: Set<String> = [
        "update_handoff", "headless_boot_reservation",
    ]
    private static let validProfilePhases: Set<String> = [
        "pending", "idle_skip", "draining", "prepared", "prepared_restart_pending", "prepared_restarting",
        "restored_active", "cancel_draining_pending",
        "launching_candidate", "candidate_ready", "rolling_back", "rolled_back",
        "stop_preempted", "deferred", "cancelled", "blocked_unverified", "failed",
    ]
    private static let validOverallPhases: Set<String> = [
        "inspecting", "draining", "swapping", "verifying_candidates",
        "committed", "deferred", "cancelled", "rolling_back", "rolled_back",
        "stop_preempted", "blocked_unverified", "failed",
    ]
    private static let validPendingRelaunchSettlements: Set<String> = [
        "candidate_all_stopped", "previous_all_stopped",
        "previous_rollback_relaunch", "candidate_active_relaunch",
    ]
    private static let terminalOverallPhases: Set<String> = [
        "committed", "rolled_back", "cancelled", "deferred", "stop_preempted",
    ]
    private static let validDesiredStates: Set<String> = [
        "active", "draining", "stopping", "stopped_by_user", "logged_out", "revoked",
    ]
    private static let stopDesiredStates: Set<String> = [
        "stopping", "stopped_by_user", "logged_out", "revoked",
    ]
    private static let requiredExecutorFiles: [String] = [
        "node",
        "client-executor/client-node/desktop-daemon.js",
        "client-executor/client-node/node-schema.sql",
        "client-executor/mac-helper/mac-activity.node",
        "client-executor/mac-helper/nexbot-mac-helper",
    ]

    private static func fail(_ message: String, code: Int32 = 10) -> Never {
        fputs("[nexbot-mac-helper] \(message)\n", stderr)
        exit(code)
    }

    private static func isHexDigest64(_ value: String) -> Bool {
        guard value.count == 64 else { return false }
        // S3.137: Strictly enforce canonical lowercase 64-hex `[0-9a-f]` matching `UpdateHandoffJournal.isHexDigest64`!
        return value.unicodeScalars.allSatisfy { s in
            (s.value >= 0x30 && s.value <= 0x39)
                || (s.value >= 0x61 && s.value <= 0x66)
        }
    }

    private static func canonicalPath(_ raw: String) -> String {
        URL(fileURLWithPath: raw).resolvingSymlinksInPath().standardizedFileURL.path
    }

    private static func isValidProcessID(_ pid: Int) -> Bool {
        pid > 1 && Int32(exactly: pid) != nil
    }

    private static func strictInt(_ raw: Any?) -> Int? {
        guard let num = raw as? NSNumber else { return nil }
        if CFGetTypeID(num) == CFBooleanGetTypeID() { return nil }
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

    private static func strictBool(_ raw: Any?) -> Bool? {
        guard let num = raw as? NSNumber else { return nil }
        guard CFGetTypeID(num) == CFBooleanGetTypeID() else { return nil }
        return num.boolValue
    }

    private static func strictFiniteNonNegativeDouble(_ raw: Any?) -> Double? {
        guard let num = raw as? NSNumber else { return nil }
        if CFGetTypeID(num) == CFBooleanGetTypeID() { return nil }
        let val = num.doubleValue
        guard val.isFinite && val >= 0 else { return nil }
        return val
    }

    private static func normalizedCreateTime(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let collapsed = raw.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        return collapsed.isEmpty ? nil : collapsed
    }

    private static func sha256Hex(of data: Data) -> String {
        var digest = [UInt8](repeating: 0, count: Int(CC_SHA256_DIGEST_LENGTH))
        data.withUnsafeBytes { raw in
            if let base = raw.baseAddress {
                _ = CC_SHA256(base, CC_LONG(data.count), &digest)
            } else {
                _ = CC_SHA256(nil, 0, &digest)
            }
        }
        return digest.map { String(format: "%02x", $0) }.joined()
    }

    private static func readRegularFileNoFollow(at path: String, maxBytes: Int) -> (exists: Bool, data: Data?, error: String?) {
        guard !path.isEmpty, !path.contains("\0") else {
            return (false, nil, "invalid path")
        }
        let fd = open(path, O_RDONLY | O_NOFOLLOW)
        if fd < 0 {
            let err = errno
            if err == ENOENT { return (false, nil, nil) }
            if err == ELOOP { return (true, nil, "symlink refused") }
            return (true, nil, "open failed (\(err))")
        }
        defer { Darwin.close(fd) }
        var st = stat()
        guard fstat(fd, &st) == 0 else {
            return (true, nil, "fstat failed (\(errno))")
        }
        guard (st.st_mode & S_IFMT) == S_IFREG else {
            return (true, nil, "not a regular file")
        }
        var bytes = Data()
        var buffer = [UInt8](repeating: 0, count: 16384)
        while true {
            let n = buffer.withUnsafeMutableBytes { raw -> Int in
                guard let base = raw.baseAddress else { return 0 }
                return Darwin.read(fd, base, raw.count)
            }
            if n < 0 {
                if errno == EINTR { continue }
                return (true, nil, "read failed (\(errno))")
            }
            if n == 0 { break }
            bytes.append(buffer, count: n)
            if bytes.count > maxBytes {
                return (true, nil, "file exceeds size limit")
            }
        }
        return (true, bytes, nil)
    }

    private static func sha256RegularFileNoFollow(at path: String) -> (digest: String, size: Int)? {
        guard !path.isEmpty, !path.contains("\0") else { return nil }
        let fd = open(path, O_RDONLY | O_NOFOLLOW)
        guard fd >= 0 else { return nil }
        defer { Darwin.close(fd) }
        var st = stat()
        guard fstat(fd, &st) == 0, (st.st_mode & S_IFMT) == S_IFREG else { return nil }
        var ctx = CC_SHA256_CTX()
        CC_SHA256_Init(&ctx)
        var buffer = [UInt8](repeating: 0, count: 65536)
        var totalSize = 0
        while true {
            let n = buffer.withUnsafeMutableBytes { raw -> Int in
                guard let base = raw.baseAddress else { return 0 }
                return Darwin.read(fd, base, raw.count)
            }
            if n < 0 {
                if errno == EINTR { continue }
                return nil
            }
            if n == 0 { break }
            totalSize += n
            buffer.withUnsafeBytes { raw in
                if let base = raw.baseAddress {
                    _ = CC_SHA256_Update(&ctx, base, CC_LONG(n))
                }
            }
        }
        var digest = [UInt8](repeating: 0, count: Int(CC_SHA256_DIGEST_LENGTH))
        CC_SHA256_Final(&digest, &ctx)
        let hex = digest.map { String(format: "%02x", $0) }.joined()
        return (hex, totalSize)
    }

    private static func verifyTrustedBaseDirectory(_ baseURL: URL) -> Bool {
        let std = baseURL.standardizedFileURL
        var st = stat()
        guard lstat(std.path, &st) == 0, (st.st_mode & S_IFMT) == S_IFDIR else { return false }
        let comps = std.pathComponents
        var cur = URL(fileURLWithPath: "/")
        for seg in comps.dropFirst() {
            cur = cur.appendingPathComponent(seg)
            var segStat = stat()
            if lstat(cur.path, &segStat) == 0 {
                let kind = segStat.st_mode & S_IFMT
                if kind == S_IFLNK {
                    // Allow standard macOS top-level symlinks (`/var` -> `/private/var`, `/tmp` -> `/private/tmp`).
                    let p = cur.path
                    if p != "/var" && p != "/tmp" && p != "/etc" {
                        return false
                    }
                } else if kind != S_IFDIR {
                    return false
                }
            } else {
                return false
            }
        }
        return true
    }

    private static func acquireHandoffLock(baseDir: URL) -> Int32? {
        guard verifyTrustedBaseDirectory(baseDir) else { return nil }
        let stdBase = baseDir.standardizedFileURL
        let lockURL = stdBase.appendingPathComponent("handoff/handoff.lock").standardizedFileURL
        let lockDir = lockURL.deletingLastPathComponent()
        var dirStat = stat()
        if lstat(lockDir.path, &dirStat) == 0 {
            guard (dirStat.st_mode & S_IFMT) == S_IFDIR else { return nil }
        } else if errno == ENOENT {
            do {
                try FileManager.default.createDirectory(at: lockDir, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
            } catch {
                return nil
            }
        } else {
            return nil
        }
        let realBase = stdBase.resolvingSymlinksInPath().standardizedFileURL.path
        let realDir = lockDir.resolvingSymlinksInPath().standardizedFileURL.path
        guard realDir == realBase || realDir.hasPrefix(realBase + "/") else { return nil }

        var preStat = stat()
        if lstat(lockURL.path, &preStat) == 0 {
            guard (preStat.st_mode & S_IFMT) == S_IFREG else { return nil }
        } else if errno != ENOENT {
            return nil
        }

        let fd = open(lockURL.path, O_CREAT | O_RDWR | O_NOFOLLOW, 0o600)
        guard fd >= 0 else { return nil }

        let deadline = Date().addingTimeInterval(5.0)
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
                    return nil
                }
                return fd
            }
            let err = errno
            if err != EWOULDBLOCK && err != EAGAIN && err != EINTR {
                Darwin.close(fd)
                return nil
            }
            if Date() >= deadline {
                Darwin.close(fd)
                return nil
            }
            usleep(25_000)
        }
    }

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

    private static func isProcessExitedVerified(pid: Int32, expectedCreateTime: String?) -> Bool {
        guard pid > 1 else { return false }
        if kill(pid, 0) != 0 && errno == ESRCH { return true }
        if let expectedCreateTime, !expectedCreateTime.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
           let actual = readProcessCreateTime(pid: pid),
           let same = sameStartTime(expectedCreateTime, actual),
           !same {
            return true
        }
        return false
    }

    private static func isLockOwnerAlive(_ rec: LockOwnerRecord) -> Bool {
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

    private static func readBundleIdentity(appURL: URL, isFixture: Bool) -> BundleIdentity? {
        let infoURL = appURL.appendingPathComponent("Contents/Info.plist")
        let infoRes = readRegularFileNoFollow(at: infoURL.path, maxBytes: 4 * 1024 * 1024)
        guard infoRes.exists, infoRes.error == nil, let infoData = infoRes.data else { return nil }
        guard let plist = (try? PropertyListSerialization.propertyList(from: infoData, options: [], format: nil)) as? [String: Any],
              let bundleID = plist["CFBundleIdentifier"] as? String, !bundleID.isEmpty,
              let shortVersion = plist["CFBundleShortVersionString"] as? String, !shortVersion.isEmpty
        else { return nil }
        let bundleVersion = (plist["CFBundleVersion"] as? String) ?? ""
        let execName = (plist["CFBundleExecutable"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? "NexBot"
        guard !execName.contains("/"), execName != ".", execName != ".." else { return nil }
        let execURL = appURL.appendingPathComponent("Contents/MacOS", isDirectory: true).appendingPathComponent(execName)
        if let hashed = sha256RegularFileNoFollow(at: execURL.path) {
            return BundleIdentity(
                bundleIdentifier: bundleID,
                shortVersion: shortVersion,
                bundleVersion: bundleVersion,
                executableDigest: hashed.digest
            )
        }
        if isFixture {
            let buildVer = bundleVersion.isEmpty ? shortVersion : bundleVersion
            return BundleIdentity(
                bundleIdentifier: bundleID,
                shortVersion: shortVersion,
                bundleVersion: buildVer,
                executableDigest: String(repeating: "f", count: 64)
            )
        }
        return nil
    }

    private static func verifyExecutorManifest(appURL: URL, manifestPath: String, expectedDigest: String, isFixture: Bool) -> Bool {
        let execDir = appURL.appendingPathComponent("Contents/Resources/Executor", isDirectory: true)
        let effectiveManifestPath = (!manifestPath.isEmpty && FileManager.default.fileExists(atPath: manifestPath))
            ? manifestPath
            : execDir.appendingPathComponent("runtime-manifest.json").path
        let manifestRes = readRegularFileNoFollow(at: effectiveManifestPath, maxBytes: 4 * 1024 * 1024)
        if !manifestRes.exists && manifestRes.error == nil {
            return isFixture
        }
        guard manifestRes.error == nil, let raw = manifestRes.data,
              let manifest = try? JSONDecoder().decode(RuntimeManifest.self, from: raw),
              manifest.version == 1
        else { return false }
        let sortedEntries: [[Any]] = manifest.files.keys.sorted().compactMap { key in
            guard let entry = manifest.files[key] else { return nil }
            return [key, entry.sha256, entry.size]
        }
        guard let canonicalData = try? JSONSerialization.data(withJSONObject: sortedEntries, options: [.withoutEscapingSlashes]) else {
            return false
        }
        let computedRoot = sha256Hex(of: canonicalData)
        guard computedRoot == manifest.rootDigest else { return false }
        if !expectedDigest.isEmpty {
            guard isHexDigest64(expectedDigest), computedRoot == expectedDigest else { return false }
        }
        for req in requiredExecutorFiles where manifest.files[req] == nil {
            return false
        }
        let baseReal = execDir.resolvingSymlinksInPath().standardizedFileURL.path
        for (rel, expected) in manifest.files {
            guard !rel.isEmpty, !rel.hasPrefix("/"), !rel.split(separator: "/").contains(".."), !rel.contains("\0") else {
                return false
            }
            let target = execDir.appendingPathComponent(rel)
            let realTarget = target.resolvingSymlinksInPath().standardizedFileURL.path
            guard realTarget.hasPrefix(baseReal + "/") else { return false }
            guard let hashed = sha256RegularFileNoFollow(at: target.path),
                  hashed.digest == expected.sha256,
                  hashed.size == expected.size
            else { return false }
        }
        return true
    }

    private static func hasPersistedProfileState(_ profileURL: URL) -> Bool {
        let fm = FileManager.default
        let daemonDir = profileURL.appendingPathComponent("daemon", isDirectory: true)
        var daemonStat = stat()
        if lstat(daemonDir.path, &daemonStat) != 0 {
            if errno == ENOENT {
                return false
            }
            return true
        }
        if fm.fileExists(atPath: daemonDir.appendingPathComponent("desired-state.json").path) { return true }
        if let daemonEntries = try? fm.contentsOfDirectory(atPath: daemonDir.path), !daemonEntries.isEmpty { return true }
        let devicesDir = profileURL.appendingPathComponent("devices", isDirectory: true)
        if let entries = try? fm.contentsOfDirectory(atPath: devicesDir.path), !entries.isEmpty { return true }
        return false
    }

    private static func writeAtomicRegularNoFollow(data: Data, to targetURL: URL) -> Bool {
        var st = stat()
        if lstat(targetURL.path, &st) == 0 {
            guard (st.st_mode & S_IFMT) == S_IFREG else { return false }
        } else if errno != ENOENT {
            return false
        }
        let tmpURL = targetURL.deletingLastPathComponent().appendingPathComponent(".handoff-rb-\(UUID().uuidString).tmp")
        let fd = open(tmpURL.path, O_CREAT | O_EXCL | O_WRONLY | O_NOFOLLOW, 0o600)
        guard fd >= 0 else { return false }
        let wrote = data.withUnsafeBytes { raw -> Bool in
            guard let base = raw.baseAddress else { return true }
            var offset = 0
            while offset < data.count {
                let n = Darwin.write(fd, base.advanced(by: offset), data.count - offset)
                if n <= 0 {
                    if errno == EINTR { continue }
                    return false
                }
                offset += n
            }
            return fsync(fd) == 0
        }
        Darwin.close(fd)
        guard wrote else {
            unlink(tmpURL.path)
            return false
        }
        if Darwin.rename(tmpURL.path, targetURL.path) != 0 {
            unlink(tmpURL.path)
            return false
        }
        return true
    }

    static func runAndExit(args: [String]) -> Never {
        var flagValues: [String: String] = [:]
        var isFixture = false
        var i = 2
        while i < args.count {
            let arg = args[i]
            if arg == "--fixture" {
                isFixture = true
                i += 1
                continue
            }
            guard arg.hasPrefix("--"), i + 1 < args.count else {
                fail("invalid or missing value for argument: \(arg)", code: 2)
            }
            flagValues[arg] = args[i + 1]
            i += 2
        }

        guard let baseDirPath = flagValues["--base-dir"], !baseDirPath.isEmpty, !baseDirPath.contains("\0"),
              let journalPath = flagValues["--journal-path"], !journalPath.isEmpty, !journalPath.contains("\0"),
              let expectedHandoffId = flagValues["--handoff-id"], !expectedHandoffId.isEmpty,
              let expectedCoordPidRaw = flagValues["--expected-coordinator-pid"],
              let expectedCoordPid = Int(expectedCoordPidRaw), isValidProcessID(expectedCoordPid),
              let expectedCoordCreateTimeRaw = flagValues["--expected-coordinator-create-time"],
              let expectedSettlement = flagValues["--expected-settlement"],
              (expectedSettlement == "idle_swapping" || expectedSettlement == "candidate_all_stopped"),
              let expectedTargetIdentityJSON = flagValues["--expected-target-identity"],
              let expectedBackupIdentityJSON = flagValues["--expected-backup-identity"],
              let expectedBackupManifest = flagValues["--expected-backup-manifest"], !expectedBackupManifest.contains("\0"),
              let expectedBackupDigest = flagValues["--expected-backup-digest"],
              let backupPath = flagValues["--backup-app"], !backupPath.isEmpty, !backupPath.contains("\0"),
              let targetPath = flagValues["--target-app"], !targetPath.isEmpty, !targetPath.contains("\0")
        else {
            fail("missing or invalid required --controlled-swap-rollback arguments", code: 2)
        }
        let expectedCoordCreateTime = normalizedCreateTime(expectedCoordCreateTimeRaw)

        if !isFixture {
            guard isHexDigest64(expectedBackupDigest) else {
                fail("expected backup digest must be canonical lowercase 64-hex SHA-256 in production mode", code: 2)
            }
        }
        guard let targetIdData = expectedTargetIdentityJSON.data(using: .utf8),
              let backupIdData = expectedBackupIdentityJSON.data(using: .utf8),
              let expectedTargetId = try? JSONDecoder().decode(BundleIdentity.self, from: targetIdData),
              let expectedBackupId = try? JSONDecoder().decode(BundleIdentity.self, from: backupIdData),
              expectedTargetId.isValid,
              expectedBackupId.isValid,
              expectedTargetId != expectedBackupId
        else {
            fail("invalid or indistinguishable expected bundle identities", code: 2)
        }

        let baseDirURL = URL(fileURLWithPath: baseDirPath).standardizedFileURL
        let journalURL = URL(fileURLWithPath: journalPath).standardizedFileURL
        let backupURL = URL(fileURLWithPath: backupPath).standardizedFileURL
        let targetURL = URL(fileURLWithPath: targetPath).standardizedFileURL
        guard backupURL.path != targetURL.path else {
            fail("backup and target paths must differ", code: 2)
        }

        // Barrier 1: Acquire cross-process `<baseDir>/handoff/handoff.lock` (`O_NOFOLLOW` + bounded `flock` + inode match).
        guard let lockFd = acquireHandoffLock(baseDir: baseDirURL) else {
            fail("failed to acquire trusted handoff.lock", code: 11)
        }
        defer {
            _ = flock(lockFd, LOCK_UN)
            Darwin.close(lockFd)
        }

        let realBase = baseDirURL.resolvingSymlinksInPath().standardizedFileURL.path
        let realJournalDir = journalURL.deletingLastPathComponent().resolvingSymlinksInPath().standardizedFileURL.path
        guard realJournalDir == realBase || realJournalDir.hasPrefix(realBase + "/") else {
            fail("journal path escapes baseDir", code: 12)
        }

        let canonicalTarget = canonicalPath(targetURL.path)
        let canonicalBackup = canonicalPath(backupURL.path)
        guard canonicalTarget != canonicalBackup else {
            fail("canonical backup and target paths must differ", code: 2)
        }

        // Reusable strict Barrier 2 + Barrier 3 verifier (`S3.109` / `S3.110` / `S3.111` / `S3.123` / `S3.124`):
        // Executed BOTH before expensive manifest SHA-256 hashing AND AGAIN right before `RENAME_SWAP`!
        func verifyJournalAndInstallScope() -> HandoffJournalStrict {
            // Barrier 2: Strict `O_NOFOLLOW` read + GUI-isomorphic `HandoffJournalStrict` Codable validation (`S3.123`) +
            // raw JSON anti-CFBoolean/array type guard (`S3.110`) + expected exited coordinator binding (`S3.109`) +
            // mandatory O/N identity & canonical target/backup/manifest path verification (`S3.124`)!
            let journalRes = readRegularFileNoFollow(at: journalURL.path, maxBytes: 4 * 1024 * 1024)
            guard journalRes.exists, journalRes.error == nil, let journalData = journalRes.data,
                  let journalObj = (try? JSONSerialization.jsonObject(with: journalData)) as? [String: Any],
                  strictInt(journalObj["version"]) == 1,
                  strictBool(journalObj["stopIntent"]) != nil,
                  strictFiniteNonNegativeDouble(journalObj["startedAt"]) != nil,
                  strictFiniteNonNegativeDouble(journalObj["updatedAt"]) != nil,
                  let rawProfiles = journalObj["profiles"] as? [Any]
            else {
                fail("handoff-journal missing, unreadable, or fails strict raw JSON root checks", code: 13)
            }
            // S3.138: Enforce strict raw JSON integer & range guard on `coordinatorPid` and all 3 per-profile PIDs
            // BEFORE `JSONDecoder` (rejects `CFBoolean` and floating/scientific forms such as `96001.0` / `9.6001e4`!).
            if let rawCoordPid = journalObj["coordinatorPid"], !(rawCoordPid is NSNull) {
                guard let cp = strictInt(rawCoordPid), isValidProcessID(cp) else {
                    fail("handoff-journal coordinatorPid must be a strict valid integer PID", code: 15)
                }
            }
            if let rawPreSwap = journalObj["preSwapPartialPreparedAbort"], !(rawPreSwap is NSNull) {
                guard strictBool(rawPreSwap) != nil else {
                    fail("handoff-journal preSwapPartialPreparedAbort must be boolean", code: 13)
                }
            }
            for rawElem in rawProfiles {
                guard let pDict = rawElem as? [String: Any],
                      strictBool(pDict["wasActiveBeforeHandoff"]) != nil,
                      strictBool(pDict["endpointsVerified"]) != nil,
                      let seqRaw = strictInt(pDict["initialCommandSeq"]), seqRaw >= 0
                else {
                    fail("handoff-journal profiles contains non-object element or malformed required fields", code: 16)
                }
                for pidKey in ["previousDaemonPid", "candidateDaemonPid", "cleanupDaemonPid"] {
                    if let rawPid = pDict[pidKey], !(rawPid is NSNull) {
                        guard let pidVal = strictInt(rawPid), isValidProcessID(pidVal) else {
                            fail("handoff-journal profile \(pidKey) must be a strict valid integer PID", code: 16)
                        }
                    }
                }
                for boolKey in [
                    "previousDaemonLaunchPending", "candidateDaemonLaunchPending",
                    "drainingRequestSent", "prepareRequestSent", "spawnAttempted",
                    "cleanupDaemonLaunchPending", "unverifiedMissingPreviousIdentity",
                ] {
                    if let rawBool = pDict[boolKey], !(rawBool is NSNull) {
                        guard strictBool(rawBool) != nil else {
                            fail("handoff-journal profile \(boolKey) must be boolean", code: 16)
                        }
                    }
                }
            }

            let decoded: HandoffJournalStrict
            do {
                decoded = try JSONDecoder().decode(HandoffJournalStrict.self, from: journalData)
            } catch {
                fail("handoff-journal failed GUI-equivalent Codable decode: \(error.localizedDescription)", code: 13)
            }
            if let validationErr = decoded.validateStrict() {
                fail("handoff-journal failed GUI-equivalent validateStrict: \(validationErr)", code: 13)
            }
            guard decoded.handoffId == expectedHandoffId,
                  !terminalOverallPhases.contains(decoded.phase)
            else {
                fail("handoff-journal terminal or handoffId mismatch", code: 13)
            }
            guard decoded.effectiveKind == "update_handoff" else {
                fail("handoff-journal kind \(decoded.effectiveKind) is not eligible for controlled swap rollback", code: 13)
            }

            let jSettlement = decoded.pendingRelaunchSettlement
            if expectedSettlement == "idle_swapping" {
                guard decoded.phase == "swapping", jSettlement == nil else {
                    fail("idle_swapping phase/settlement mismatch (\(decoded.phase) / \(jSettlement ?? "nil"))", code: 14)
                }
            } else {
                guard decoded.phase == "verifying_candidates", jSettlement == expectedSettlement else {
                    fail("expected settlement/phase mismatch (\(decoded.phase) / \(jSettlement ?? "nil") != \(expectedSettlement))", code: 14)
                }
            }

            // S3.109: Bind exact expected coordinator PID + createTime AND positively verify coordinator has exited!
            guard let diskCoordPid = decoded.coordinatorPid,
                  isValidProcessID(diskCoordPid),
                  let diskCoordPid32 = Int32(exactly: diskCoordPid),
                  diskCoordPid == expectedCoordPid
            else {
                fail("journal coordinatorPid missing, malformed, or changed", code: 15)
            }
            let diskCoordCT = normalizedCreateTime(decoded.coordinatorCreateTime)
            if expectedCoordCreateTime != nil || diskCoordCT != nil {
                guard expectedCoordCreateTime == diskCoordCT else {
                    fail("journal coordinatorCreateTime mismatch", code: 15)
                }
            }
            guard isProcessExitedVerified(pid: diskCoordPid32, expectedCreateTime: diskCoordCT) else {
                fail("journal coordinator (\(diskCoordPid)) still alive or exit unverified", code: 15)
            }

            // S3.124 / S3.137: REQUIRE explicit non-nil canonical-lowercase `candidateAppIdentity` (N) AND
            // `previousAppIdentity` (O) in journal matching CLI params directly (NO copy-only `.normalized`!),
            // AND verify canonical `authorizedCandidatePath`/`installDir` == `targetApp`,
            // `previousVersionPath` == `backupApp` (distinct from target), and trusted old manifest/digest!
            guard let jCand = decoded.candidateAppIdentity,
                  jCand.isValid,
                  jCand == expectedTargetId
            else {
                fail("journal missing or mismatched candidateAppIdentity", code: 15)
            }
            guard let jPrev = decoded.previousAppIdentity,
                  jPrev.isValid,
                  jPrev == expectedBackupId
            else {
                fail("journal missing or mismatched previousAppIdentity", code: 15)
            }
            guard canonicalPath(decoded.authorizedCandidatePath) == canonicalTarget else {
                fail("journal authorizedCandidatePath does not match targetApp", code: 15)
            }
            guard canonicalPath(decoded.installDir) == canonicalTarget else {
                fail("journal installDir does not match targetApp", code: 15)
            }
            guard canonicalPath(decoded.previousVersionPath) == canonicalBackup,
                  canonicalPath(decoded.previousVersionPath) != canonicalTarget
            else {
                fail("journal previousVersionPath does not match backupApp or collides with targetApp", code: 15)
            }
            if !expectedBackupManifest.isEmpty {
                guard canonicalPath(decoded.previousManifestPath) == canonicalPath(expectedBackupManifest) else {
                    fail("journal previousManifestPath does not match expected backup manifest", code: 15)
                }
            }
            if !expectedBackupDigest.isEmpty {
                guard isHexDigest64(expectedBackupDigest), decoded.previousAnchorRootDigest == expectedBackupDigest else {
                    fail("journal previousAnchorRootDigest does not match expected backup digest", code: 15)
                }
            }

            // Barrier 3: Install-wide profile registry + every profile's `runtime.lock`, `desired-state.json`,
            // recorded PIDs, and read-only `<profileDir>/cleanup-spawn.json` (`S3.100`/`S3.102`/`S3.103`).
            var wasActiveByNormPath: [String: Bool] = [:]
            var profilePaths: [String] = []
            var seenNorm = Set<String>()
            func addProfilePath(_ raw: String) {
                let std = canonicalPath(raw)
                if seenNorm.insert(std).inserted {
                    profilePaths.append(raw)
                }
            }

            for p in decoded.profiles {
                let norm = canonicalPath(p.profileDir)
                wasActiveByNormPath[norm] = p.wasActiveBeforeHandoff
                addProfilePath(p.profileDir)

                // Reject ALL PID-less pending launch markers & missing original identity blocks (`S3.29`/`S3.44`/`S3.110`/`S3.132`)!
                if (p.candidateDaemonLaunchPending == true && p.candidateDaemonPid == nil)
                    || (p.previousDaemonLaunchPending == true && p.previousDaemonPid == nil)
                    || (p.cleanupDaemonLaunchPending == true && p.cleanupDaemonPid == nil)
                    || (p.phase == "launching_candidate" && p.candidateDaemonPid == nil)
                    || (p.phase == "prepared_restarting" && p.previousDaemonPid == nil)
                    || (p.unverifiedMissingPreviousIdentity == true)
                    || (decoded.effectiveKind == "headless_boot_reservation" && p.spawnAttempted != false && p.candidateDaemonPid == nil)
                {
                    fail("journal contains PID-less pending launch or unverified missing original identity record", code: 16)
                }
                for (pidOpt, ctOpt, label) in [
                    (p.candidateDaemonPid, p.candidateDaemonCreateTime, "candidateDaemonPid"),
                    (p.previousDaemonPid, p.previousDaemonCreateTime, "previousDaemonPid"),
                    (p.cleanupDaemonPid, p.cleanupDaemonCreateTime, "cleanupDaemonPid"),
                ] {
                    if let pidVal = pidOpt {
                        guard isValidProcessID(pidVal), let pid32 = Int32(exactly: pidVal),
                              isProcessExitedVerified(pid: pid32, expectedCreateTime: ctOpt)
                        else {
                            fail("journal recorded \(label) (\(pidVal)) invalid or still alive", code: 17)
                        }
                    }
                }
            }

            if !isFixture {
                let registryURL = baseDirURL.appendingPathComponent("install-profiles.json")
                let regRes = readRegularFileNoFollow(at: registryURL.path, maxBytes: 4 * 1024 * 1024)
                if regRes.error != nil {
                    fail("install-profiles.json unreadable or symlink (\(regRes.error ?? "unknown"))", code: 18)
                }
                if regRes.exists {
                    guard let regData = regRes.data,
                          let reg = try? JSONDecoder().decode(RegistryFile.self, from: regData),
                          reg.version == 1,
                          reg.incomplete != true
                    else {
                        fail("install-profiles.json corrupt or incomplete", code: 18)
                    }
                    let installKeys = Set([
                        canonicalTarget,
                        canonicalPath(decoded.installDir),
                    ])
                    for key in installKeys {
                        if let entries = reg.installs[key] {
                            for entry in entries {
                                guard !entry.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                                    fail("install-profiles.json contains blank entry", code: 18)
                                }
                                addProfilePath(entry)
                            }
                        }
                    }
                } else {
                    let fm = FileManager.default
                    let markerExists = fm.fileExists(atPath: baseDirURL.appendingPathComponent("install-profiles.json.initialized").path)
                    var hasUsedDir = false
                    if let children = try? fm.contentsOfDirectory(at: baseDirURL, includingPropertiesForKeys: nil) {
                        for child in children {
                            if fm.fileExists(atPath: child.appendingPathComponent("daemon").path)
                                || fm.fileExists(atPath: child.appendingPathComponent("devices").path)
                            {
                                hasUsedDir = true
                                break
                            }
                        }
                    }
                    if markerExists || hasUsedDir {
                        fail("install-profiles.json missing on used installation", code: 18)
                    }
                }
            }

            for dirPath in profilePaths {
                let dirURL = URL(fileURLWithPath: dirPath)
                let norm = dirURL.resolvingSymlinksInPath().standardizedFileURL.path
                let wasActive = wasActiveByNormPath[norm] ?? false

                // 3a. Strict `runtime.lock` check.
                let runtimeLockURL = dirURL.appendingPathComponent("daemon/runtime.lock")
                let lockRes = readRegularFileNoFollow(at: runtimeLockURL.path, maxBytes: 1_048_576)
                if lockRes.error != nil {
                    fail("runtime.lock unreadable or symlink in \(dirURL.lastPathComponent)", code: 19)
                }
                if lockRes.exists {
                    guard let lockData = lockRes.data,
                          let rec = try? JSONDecoder().decode(LockOwnerRecord.self, from: lockData),
                          rec.isValid
                    else {
                        fail("runtime.lock corrupt in \(dirURL.lastPathComponent)", code: 19)
                    }
                    if isLockOwnerAlive(rec) {
                        fail("runtime.lock still active (pid \(rec.pid)) in \(dirURL.lastPathComponent)", code: 20)
                    }
                }

                // 3b. Strict read-only `cleanup-spawn.json` check (`S3.100` / `S3.103`, ZERO nested `cleanup-spawn.lock`!).
                if FileManager.default.fileExists(atPath: dirURL.path) {
                    let cleanupURL = dirURL.appendingPathComponent("cleanup-spawn.json")
                    let cRes = readRegularFileNoFollow(at: cleanupURL.path, maxBytes: 1_048_576)
                    if cRes.error != nil {
                        fail("cleanup-spawn.json unreadable or symlink in \(dirURL.lastPathComponent)", code: 21)
                    }
                    if cRes.exists {
                        guard let cData = cRes.data,
                              let cRec = try? JSONDecoder().decode(ScopedCleanupRecordLite.self, from: cData),
                              cRec.isValid()
                        else {
                            fail("cleanup-spawn.json corrupt or contradictory in \(dirURL.lastPathComponent)", code: 21)
                        }
                        if cRec.hasActiveReservation {
                            if cRec.pending && cRec.pid == nil {
                                fail("cleanup-spawn.json has PID-less pending reservation in \(dirURL.lastPathComponent)", code: 22)
                            }
                            if let cPid = cRec.pid {
                                guard let cPid32 = Int32(exactly: cPid),
                                      isProcessExitedVerified(pid: cPid32, expectedCreateTime: cRec.processCreateTime)
                                else {
                                    fail("cleanup-spawn.json child (pid \(cPid)) still alive in \(dirURL.lastPathComponent)", code: 22)
                                }
                            }
                        }
                    }
                }

                // 3c. Strict `desired-state.json` check (`S3.110` — reject non-array `pendingCleanup`/`unverifiedTargets`!).
                let ledgerURL = dirURL.appendingPathComponent("daemon/desired-state.json")
                let lRes = readRegularFileNoFollow(at: ledgerURL.path, maxBytes: 4 * 1024 * 1024)
                if lRes.error != nil {
                    fail("desired-state.json unreadable or symlink in \(dirURL.lastPathComponent)", code: 23)
                }
                var desiredState = "active"
                var commandSeq = 0
                var cleanupCompletedSeq = 0
                var cleanupOutcome = "none"
                var hasUnverified = false
                if lRes.exists {
                    guard let lData = lRes.data,
                          let obj = (try? JSONSerialization.jsonObject(with: lData)) as? [String: Any],
                          strictInt(obj["version"]) == 1,
                          let ds = obj["desiredState"] as? String, validDesiredStates.contains(ds),
                          let seq = strictInt(obj["commandSeq"]), seq >= 0
                    else {
                        fail("desired-state.json corrupt in \(dirURL.lastPathComponent)", code: 23)
                    }
                    desiredState = ds
                    commandSeq = seq
                    if let rawComp = obj["cleanupCompletedSeq"], !(rawComp is NSNull) {
                        guard let cVal = strictInt(rawComp), cVal >= 0 else {
                            fail("desired-state.json invalid cleanupCompletedSeq in \(dirURL.lastPathComponent)", code: 23)
                        }
                        cleanupCompletedSeq = cVal
                    } else {
                        cleanupCompletedSeq = 0
                    }
                    if let rawOutcome = obj["cleanupOutcome"], !(rawOutcome is NSNull) {
                        guard let oVal = rawOutcome as? String else {
                            fail("desired-state.json invalid cleanupOutcome in \(dirURL.lastPathComponent)", code: 23)
                        }
                        cleanupOutcome = oVal
                    } else {
                        cleanupOutcome = "none"
                    }
                    for arrayKey in ["unverifiedTargets", "pendingCleanup"] {
                        if let rawVal = obj[arrayKey], !(rawVal is NSNull) {
                            guard let arr = rawVal as? [Any] else {
                                fail("desired-state.json \(arrayKey) must be array in \(dirURL.lastPathComponent)", code: 23)
                            }
                            if !arr.isEmpty { hasUnverified = true }
                        }
                    }
                }
                let isStopDesired = stopDesiredStates.contains(desiredState)
                let needsCleanupOnly = (desiredState == "stopping") || (isStopDesired && cleanupCompletedSeq < commandSeq)
                if needsCleanupOnly || cleanupOutcome == "in_progress" || cleanupOutcome == "partial_unknown" || hasUnverified {
                    fail("profile \(dirURL.lastPathComponent) has pending or unverified cleanup", code: 24)
                }
                if expectedSettlement == "idle_swapping" || !wasActive {
                    if (desiredState == "active" || desiredState == "draining") && hasPersistedProfileState(dirURL) {
                        fail("profile \(dirURL.lastPathComponent) has persisted active/draining residual", code: 24)
                    }
                } else if expectedSettlement == "candidate_all_stopped" && wasActive && !isStopDesired {
                    fail("previously active profile \(dirURL.lastPathComponent) is no longer stop_desired", code: 24)
                }
            }
            return decoded
        }

        // Fast fail before expensive bundle SHA-256 manifest hashing.
        _ = verifyJournalAndInstallScope()

        // Barrier 4: Positive bundle-identity proof on BOTH `targetApp` (== candidate N) AND `backupApp` (== previous O + trusted manifest)!
        var pStat = stat()
        guard lstat(backupURL.path, &pStat) == 0,
              (pStat.st_mode & S_IFMT) == S_IFDIR
        else {
            fail("backup bundle missing, symlink, or not directory", code: 25)
        }
        var tStat = stat()
        guard lstat(targetURL.path, &tStat) == 0,
              (tStat.st_mode & S_IFMT) == S_IFDIR
        else {
            fail("target bundle missing, symlink, or not directory", code: 25)
        }
        guard pStat.st_dev == tStat.st_dev else {
            fail("cross-volume atomic swap refused", code: 25)
        }
        guard let liveTargetId = readBundleIdentity(appURL: targetURL, isFixture: isFixture),
              liveTargetId == expectedTargetId
        else {
            fail("live target bundle unreadable or does not match expected candidate identity", code: 26)
        }
        guard let liveBackupId = readBundleIdentity(appURL: backupURL, isFixture: isFixture),
              liveBackupId == expectedBackupId
        else {
            fail("live backup bundle unreadable or does not match expected previous identity", code: 26)
        }
        guard verifyExecutorManifest(
            appURL: backupURL,
            manifestPath: expectedBackupManifest,
            expectedDigest: expectedBackupDigest,
            isFixture: isFixture
        ) else {
            fail("backup bundle executor manifest integrity check failed", code: 27)
        }

        // Barrier 4b (`S3.111`): Post-digest final pre-swap recheck INSIDE `handoff.lock` RIGHT BEFORE `RENAME_SWAP`!
        // Re-reads journal, verifies expected coordinator still matches & exited, re-checks install-wide locks/ledgers/
        // `cleanup-spawn.json`, and confirms `(st_dev, st_ino)` + bundle identities did not drift during SHA-256 hashing!
        var journalStrict = verifyJournalAndInstallScope()
        var pStatFinal = stat()
        guard lstat(backupURL.path, &pStatFinal) == 0,
              (pStatFinal.st_mode & S_IFMT) == S_IFDIR,
              pStatFinal.st_dev == pStat.st_dev,
              pStatFinal.st_ino == pStat.st_ino
        else {
            fail("backup bundle inode changed or vanished during manifest verification", code: 25)
        }
        var tStatFinal = stat()
        guard lstat(targetURL.path, &tStatFinal) == 0,
              (tStatFinal.st_mode & S_IFMT) == S_IFDIR,
              tStatFinal.st_dev == tStat.st_dev,
              tStatFinal.st_ino == tStat.st_ino
        else {
            fail("target bundle inode changed or vanished during manifest verification", code: 25)
        }
        guard let liveTargetIdFinal = readBundleIdentity(appURL: targetURL, isFixture: isFixture),
              liveTargetIdFinal == expectedTargetId,
              let liveBackupIdFinal = readBundleIdentity(appURL: backupURL, isFixture: isFixture),
              liveBackupIdFinal == expectedBackupId
        else {
            fail("live bundle identity drifted during manifest verification", code: 26)
        }

        // Barrier 5: Single-syscall atomic `RENAME_SWAP` + strict GUI-equivalent Codable journal handoff update under `handoff.lock` (`S3.118`/`S3.123`)!
        let rc = backupURL.path.withCString { pPtr in
            targetURL.path.withCString { tPtr in
                Darwin.renamex_np(pPtr, tPtr, UInt32(RENAME_SWAP))
            }
        }
        guard rc == 0 else {
            fail("renamex_np(RENAME_SWAP) failed (\(errno))", code: 28)
        }

        let nextSettlement = expectedSettlement == "candidate_all_stopped"
            ? "previous_all_stopped"
            : "previous_rollback_relaunch"
        journalStrict.phase = "rolling_back"
        journalStrict.previousVersionPath = targetURL.path
        journalStrict.pendingRelaunchSettlement = nextSettlement
        journalStrict.updatedAt = Date().timeIntervalSince1970 * 1000
        journalStrict.error = "重开新版应用失败，已通过受控原子交换恢复旧版本，等待旧版界面启动确认"
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        guard journalStrict.validateStrict() == nil,
              let updatedData = try? encoder.encode(journalStrict),
              writeAtomicRegularNoFollow(data: updatedData, to: journalURL)
        else {
            fail("physical swap succeeded but failed to persist rolling_back journal", code: 62)
        }
        exit(0)
    }
}

private func runMain() {
    let args = CommandLine.arguments
    if args.count >= 2 && args[1] == "--controlled-swap-rollback" {
        ControlledRollbackHelper.runAndExit(args: args)
    }
    let controller = MacPowerHelperController()
    controller.start()
    RunLoop.main.run()
}

runMain()
