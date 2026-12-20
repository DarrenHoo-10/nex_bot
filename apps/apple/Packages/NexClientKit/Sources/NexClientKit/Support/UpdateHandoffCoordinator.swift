import Foundation
#if canImport(CoreFoundation)
import CoreFoundation
#endif

// MARK: - S3.08 / S3.28 / S3.38: Single-Syscall Atomic Idle-Profile `.app` Swap & Independent Relaunch Helper

/// Minimal detached relaunch script builder (`S3.08` / `S3.28` / `S3.38` / `S3.102`).
///
/// Safety guarantees:
/// - NEVER runs two-step `mv` or deletes `TARGET_APP`.
/// - Uses hardcoded absolute tool paths (`ToolPaths.production`); never reads tool paths from untrusted env vars.
/// - Runs with `set -eu` and preserves `--profile` / `--origin` / `--auto-relaunch`.
/// - NEVER emits an unconditional 2-arg `--atomic-swap-bundles` command (`S3.102`)!
/// - When `/usr/bin/open` fails AFTER the old GUI has exited and `allowSwapRollbackOnOpenFailure == true` with a
///   complete `ControlledRollbackSpec`, invokes `swapHelperPath --controlled-swap-rollback ...` which acquires
///   `handoff.lock`, re-verifies `handoffId`, non-terminal expected settlement, install-wide profile locks/ledgers/
///   `cleanup-spawn.json`, live `target` == `expectedTargetIdentity`, AND `backup` == `expectedBackupIdentity` +
///   trusted old executor manifest BEFORE single-syscall `Darwin.renamex_np(..., RENAME_SWAP)`. On ANY check failure,
///   preserves both bundles, `$WORK_DIR`, and non-terminal journal with `failed:open_failed:rollback_blocked_for_recovery`!
public enum MacRelaunchScriptBuilder {
    public static let expectedSettlementIdleSwapping = "idle_swapping"

    /// Control metadata passed to `--controlled-swap-rollback` so detached post-exit rollback NEVER bypasses
    /// `handoff.lock`, handoff generation, expected exited coordinator (`S3.109`), settlement state, install-wide
    /// cleanup checks, or bundle identities (`S3.102`).
    public struct ControlledRollbackSpec: Sendable, Equatable {
        public var baseDir: URL
        public var journalURL: URL
        public var handoffId: String
        public var expectedCoordinatorPid: Int
        public var expectedCoordinatorCreateTime: String?
        public var expectedSettlement: String
        public var expectedTargetIdentity: AppBundleIdentity
        public var expectedBackupIdentity: AppBundleIdentity
        public var expectedBackupManifestPath: String
        public var expectedBackupDigest: String
        public var isFixture: Bool

        public init(
            baseDir: URL,
            journalURL: URL,
            handoffId: String,
            expectedCoordinatorPid: Int,
            expectedCoordinatorCreateTime: String? = nil,
            expectedSettlement: String,
            expectedTargetIdentity: AppBundleIdentity,
            expectedBackupIdentity: AppBundleIdentity,
            expectedBackupManifestPath: String,
            expectedBackupDigest: String,
            isFixture: Bool = false
        ) {
            self.baseDir = baseDir
            self.journalURL = journalURL
            self.handoffId = handoffId
            self.expectedCoordinatorPid = expectedCoordinatorPid
            self.expectedCoordinatorCreateTime = expectedCoordinatorCreateTime
            self.expectedSettlement = expectedSettlement
            self.expectedTargetIdentity = expectedTargetIdentity
            self.expectedBackupIdentity = expectedBackupIdentity
            self.expectedBackupManifestPath = expectedBackupManifestPath
            self.expectedBackupDigest = expectedBackupDigest
            self.isFixture = isFixture
        }
    }

    public struct ToolPaths: Sendable, Equatable {
        public var open: String
        public var kill: String
        public var sleep: String
        public var rm: String

        public static let production = ToolPaths()

        public init(
            open: String = "/usr/bin/open",
            kill: String = "/bin/kill",
            sleep: String = "/bin/sleep",
            rm: String = "/bin/rm"
        ) {
            self.open = open
            self.kill = kill
            self.sleep = sleep
            self.rm = rm
        }
    }

    public struct Spec: Sendable, Equatable {
        public var workDir: URL
        public var targetApp: URL
        public var relaunchArgs: [String]
        public var backupApp: URL?
        public var statusFile: URL?
        public var swapHelperPath: String?
        public var fallbackRelaunchArgs: [String]?
        /// When `false` (at least one candidate Daemon is ALREADY running on the new `.app`, `S3.49`),
        /// the detached helper MUST NEVER invoke `swap-helper` to reverse-swap `.app`; instead it retries
        /// `open` boundedly and writes `failed:open_failed_candidates_active` preserving `$WORK_DIR` & `$BACKUP_OLD`!
        public var allowSwapRollbackOnOpenFailure: Bool
        /// Required full verification parameters for `--controlled-swap-rollback` (`S3.102`).
        /// When `nil`, detached `relaunch.sh` NEVER executes a reverse swap even if `allowSwapRollbackOnOpenFailure == true`!
        public var controlledRollback: ControlledRollbackSpec?
        public var tools: ToolPaths

        public init(
            workDir: URL,
            targetApp: URL,
            relaunchArgs: [String] = [],
            backupApp: URL? = nil,
            statusFile: URL? = nil,
            swapHelperPath: String? = nil,
            fallbackRelaunchArgs: [String]? = nil,
            allowSwapRollbackOnOpenFailure: Bool = true,
            controlledRollback: ControlledRollbackSpec? = nil,
            tools: ToolPaths = .production
        ) {
            self.workDir = workDir
            self.targetApp = targetApp
            self.relaunchArgs = relaunchArgs
            self.backupApp = backupApp
            self.statusFile = statusFile
            self.swapHelperPath = swapHelperPath
            self.fallbackRelaunchArgs = fallbackRelaunchArgs
            self.allowSwapRollbackOnOpenFailure = allowSwapRollbackOnOpenFailure
            self.controlledRollback = controlledRollback
            self.tools = tools
        }
    }

    public static func encodeIdentityJSON(_ identity: AppBundleIdentity) -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        guard let data = try? encoder.encode(identity),
              let text = String(data: data, encoding: .utf8)
        else { return "" }
        return text
    }

    public static func posixQuote(_ value: String) -> String {
        "'" + value.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }

    public static func renderScript(spec: Spec) -> String {
        let q = posixQuote
        let openTool = q(spec.tools.open)
        let killTool = q(spec.tools.kill)
        let sleepTool = q(spec.tools.sleep)
        let rmTool = q(spec.tools.rm)
        let statusPath = (spec.statusFile ?? spec.workDir.appendingPathComponent("relaunch-status.txt")).path

        let openArgs = spec.relaunchArgs.map(q).joined(separator: " ")
        let openCmd = openArgs.isEmpty
            ? "\(openTool) \"$TARGET_APP\""
            : "\(openTool) -a \"$TARGET_APP\" --args \(openArgs)"

        var fallbackArgs = spec.fallbackRelaunchArgs ?? spec.relaunchArgs
        if !fallbackArgs.contains("--auto-relaunch") {
            fallbackArgs.append("--auto-relaunch")
        }
        let fallbackArgsJoined = fallbackArgs.map(q).joined(separator: " ")
        let fallbackOpenCmd = fallbackArgsJoined.isEmpty
            ? "\(openTool) \"$TARGET_APP\""
            : "\(openTool) -a \"$TARGET_APP\" --args \(fallbackArgsJoined)"

        let activeControlledSpec: ControlledRollbackSpec? = {
            guard spec.allowSwapRollbackOnOpenFailure,
                  spec.backupApp != nil,
                  let helper = spec.swapHelperPath, !helper.isEmpty,
                  let ctrl = spec.controlledRollback,
                  !ctrl.handoffId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                  UpdateHandoffJournal.isValidProcessID(ctrl.expectedCoordinatorPid),
                  !ctrl.expectedSettlement.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                  ctrl.expectedTargetIdentity.isValid,
                  ctrl.expectedBackupIdentity.isValid,
                  ctrl.expectedTargetIdentity != ctrl.expectedBackupIdentity
            else { return nil }
            return ctrl
        }()

        var lines: [String] = [
            "#!/bin/sh",
            "set -eu",
            "",
            "PARENT_PID=\"${1:-}\"",
            "WORK_DIR=\(q(spec.workDir.path))",
            "TARGET_APP=\(q(spec.targetApp.path))",
            "STATUS_FILE=\(q(statusPath))",
        ]
        if let backupApp = spec.backupApp, let swapHelperPath = spec.swapHelperPath, let ctrl = activeControlledSpec {
            lines.append("BACKUP_OLD=\(q(backupApp.path))")
            lines.append("SWAP_HELPER=\(q(swapHelperPath))")
            lines.append("BASE_DIR=\(q(ctrl.baseDir.path))")
            lines.append("JOURNAL_PATH=\(q(ctrl.journalURL.path))")
            lines.append("HANDOFF_ID=\(q(ctrl.handoffId))")
            lines.append("EXPECTED_COORDINATOR_PID=\(q(String(ctrl.expectedCoordinatorPid)))")
            lines.append("EXPECTED_COORDINATOR_CREATE_TIME=\(q(ctrl.expectedCoordinatorCreateTime ?? ""))")
            lines.append("EXPECTED_SETTLEMENT=\(q(ctrl.expectedSettlement))")
            lines.append("EXPECTED_TARGET_IDENTITY=\(q(encodeIdentityJSON(ctrl.expectedTargetIdentity)))")
            lines.append("EXPECTED_BACKUP_IDENTITY=\(q(encodeIdentityJSON(ctrl.expectedBackupIdentity)))")
            lines.append("EXPECTED_BACKUP_MANIFEST=\(q(ctrl.expectedBackupManifestPath))")
            lines.append("EXPECTED_BACKUP_DIGEST=\(q(ctrl.expectedBackupDigest))")
        }
        lines += [
            "",
            "write_status() {",
            "  printf '%s\\n' \"$1\" > \"$STATUS_FILE\" || true",
            "}",
            "",
            "if [ -n \"$PARENT_PID\" ]; then",
            "  while \(killTool) -0 \"$PARENT_PID\" 2>/dev/null; do",
            "    \(sleepTool) 0.2 || true",
            "  done",
            "fi",
            "",
            "write_status \"launching\"",
            "if \(openCmd); then",
            "  write_status \"succeeded\"",
            "  \(rmTool) -rf \"$WORK_DIR\" || true",
            "  exit 0",
            "fi",
            "",
        ]

        if let ctrl = activeControlledSpec {
            let fixtureArg = ctrl.isFixture ? " --fixture" : ""
            lines += [
                "# S3.38 / S3.102 / S3.109 / S3.118: Actual /usr/bin/open failed after old GUI exited -> controlled locked verification & atomic RENAME_SWAP!",
                "if [ -x \"$SWAP_HELPER\" ] && [ -d \"$BACKUP_OLD\" ] && [ -d \"$TARGET_APP\" ]; then",
                "  HELPER_RC=0",
                "  \"$SWAP_HELPER\" --controlled-swap-rollback \\",
                "    --base-dir \"$BASE_DIR\" \\",
                "    --journal-path \"$JOURNAL_PATH\" \\",
                "    --handoff-id \"$HANDOFF_ID\" \\",
                "    --expected-coordinator-pid \"$EXPECTED_COORDINATOR_PID\" \\",
                "    --expected-coordinator-create-time \"$EXPECTED_COORDINATOR_CREATE_TIME\" \\",
                "    --expected-settlement \"$EXPECTED_SETTLEMENT\" \\",
                "    --expected-target-identity \"$EXPECTED_TARGET_IDENTITY\" \\",
                "    --expected-backup-identity \"$EXPECTED_BACKUP_IDENTITY\" \\",
                "    --expected-backup-manifest \"$EXPECTED_BACKUP_MANIFEST\" \\",
                "    --expected-backup-digest \"$EXPECTED_BACKUP_DIGEST\" \\",
                "    --backup-app \"$BACKUP_OLD\" \\",
                "    --target-app \"$TARGET_APP\"\(fixtureArg) || HELPER_RC=$?",
                "  if [ \"$HELPER_RC\" -eq 0 ]; then",
                "    write_status \"failed:open_failed:restored_previous\"",
                "    \(fallbackOpenCmd) || true",
                "    exit 60",
                "  elif [ \"$HELPER_RC\" -eq 62 ]; then",
                "    write_status \"failed:open_failed:swapped_journal_persist_failed\"",
                "    exit 62",
                "  else",
                "    write_status \"failed:open_failed:rollback_blocked_for_recovery\"",
                "    exit 60",
                "  fi",
                "else",
                "  write_status \"failed:open_failed:rollback_blocked_for_recovery\"",
                "  exit 60",
                "fi",
                "",
            ]
        } else if !spec.allowSwapRollbackOnOpenFailure {
            lines += [
                "# S3.49: Active candidate Daemon(s) are already running on the new bundle -> NEVER blind-swap back!",
                "# Retry launching the new GUI boundedly; if still failing, preserve $WORK_DIR and backup for user relaunch settlement.",
                "ATTEMPT=1",
                "while [ \"$ATTEMPT\" -le 2 ]; do",
                "  \(sleepTool) 1 || true",
                "  if \(openCmd); then",
                "    write_status \"succeeded\"",
                "    \(rmTool) -rf \"$WORK_DIR\" || true",
                "    exit 0",
                "  fi",
                "  ATTEMPT=$((ATTEMPT + 1))",
                "done",
                "write_status \"failed:open_failed_candidates_active\"",
                "exit 60",
                "",
            ]
        } else {
            lines += [
                "write_status \"failed:open_failed:rollback_blocked_for_recovery\"",
                "exit 60",
                "",
            ]
        }
        return lines.joined(separator: "\n")
    }

    @discardableResult
    public static func writeScript(to scriptURL: URL, spec: Spec) throws -> URL {
        let body = renderScript(spec: spec)
        try body.write(to: scriptURL, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: scriptURL.path)
        return scriptURL
    }
}

/// Shared production verification & atomic rollback gate mirrored by `nexbot-mac-helper --controlled-swap-rollback`
/// (`S3.102` / `S3.105` / `S3.109` / `S3.110` / `S3.111` / `S3.118`):
/// Executes ALL fail-closed checks INSIDE `<baseDir>/handoff/handoff.lock` (ZERO nested `cleanup-spawn.lock`!)
/// BEFORE allowing single-syscall `RENAME_SWAP` back to the previous bundle:
/// 1. Acquire `<baseDir>/handoff/handoff.lock` (`O_NOFOLLOW` + bounded `flock`).
/// 2. `UpdateHandoffJournal.readStrict` -> match `handoffId`, exact expected coordinator PID/createTime AND positively
///    verify that coordinator has exited (`S3.109`), non-terminal phase, exact `expectedSettlement`, and ZERO PID-less
///    pending launch records (`S3.110`).
/// 3. Positive bundle identity proof + expensive old-manifest SHA-256 verification.
/// 4. Post-digest final recheck INSIDE `handoff.lock` right before `RENAME_SWAP` (`S3.111`): re-read journal,
///    re-verify coordinator exited, re-run install-wide `verifyInstallScopeInsideHandoffLock` (registry, `runtime.lock`,
///    `desired-state.json`, read-only `cleanup-spawn.json`), and re-verify target/backup identities!
/// 5. Single-syscall `RENAME_SWAP` + strict atomic journal transition to `rolling_back` (reporting explicit
///    `.swappedJournalPersistFailed` instead of `.restoredPrevious` if post-swap journal write fails, `S3.118`)!
@MainActor
public enum ControlledDetachedRollbackGate {
    public enum Outcome: Sendable, Equatable {
        case restoredPrevious
        case swappedJournalPersistFailed(reason: String)
        case blocked(reason: String)
    }

    private static let validDesiredStates: Set<String> = [
        "active", "draining", "stopping", "stopped_by_user", "logged_out", "revoked",
    ]
    private static let stopDesiredStates: Set<String> = [
        "stopping", "stopped_by_user", "logged_out", "revoked",
    ]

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

    /// Strict raw-JSON parser for `desired-state.json` aligned with `MacPowerHelper.swift` (`S3.110`):
    /// Rejects non-array `pendingCleanup` / `unverifiedTargets` (e.g. object/string/number), negative sequences,
    /// invalid `desiredState`, boolean-for-int confusion, or non-String `cleanupOutcome` instead of silently defaulting!
    public static func parseDesiredStateStrictJSON(data: Data) throws -> RecoveryProfileLedgerState {
        guard let obj = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              strictJSONInt(obj["version"]) == 1,
              let ds = obj["desiredState"] as? String, validDesiredStates.contains(ds),
              let seq = strictJSONInt(obj["commandSeq"]), seq >= 0
        else {
            throw CoreError(kind: .decoding, message: "desired-state.json 根结构、版本、状态或序号无效")
        }
        let comp: Int
        if let rawComp = obj["cleanupCompletedSeq"], !(rawComp is NSNull) {
            guard let cVal = strictJSONInt(rawComp), cVal >= 0 else {
                throw CoreError(kind: .decoding, message: "desired-state.json cleanupCompletedSeq 类型或取值无效")
            }
            comp = cVal
        } else {
            comp = 0
        }
        let outcome: String
        if let rawOutcome = obj["cleanupOutcome"], !(rawOutcome is NSNull) {
            guard let oVal = rawOutcome as? String else {
                throw CoreError(kind: .decoding, message: "desired-state.json cleanupOutcome 类型无效")
            }
            outcome = oVal
        } else {
            outcome = "none"
        }
        var hasUnverified = false
        for key in ["unverifiedTargets", "pendingCleanup"] {
            if let rawVal = obj[key], !(rawVal is NSNull) {
                guard let arr = rawVal as? [Any] else {
                    throw CoreError(kind: .decoding, message: "desired-state.json 字段 \(key) 必须为数组")
                }
                if !arr.isEmpty { hasUnverified = true }
            }
        }
        let isStop = stopDesiredStates.contains(ds)
        let needsCleanup = (ds == "stopping") || (isStop && comp < seq)
        return RecoveryProfileLedgerState(
            desiredState: ds,
            isStopDesired: isStop,
            needsCleanupOnly: needsCleanup,
            cleanupOutcome: outcome,
            hasUnverifiedTargets: hasUnverified,
            commandSeq: seq,
            cleanupCompletedSeq: comp
        )
    }

    /// Strict raw-JSON parser for `handoff-journal.json` aligned with `MacPowerHelper.swift` (`S3.110` / `S3.137` / `S3.138`):
    /// Delegates to `UpdateHandoffJournal.decodeStrict(from:)` which enforces raw JSON integer/boolean/double guards
    /// (rejecting `96001.0`, `9.6001e4`, `true`, and mixed-type profile arrays) + canonical lowercase 64-hex digests + `validate()`!
    public static func parseJournalStrictJSON(data: Data) throws -> UpdateHandoffJournal {
        try UpdateHandoffJournal.decodeStrict(from: data)
    }

    public static func execute(
        spec: MacRelaunchScriptBuilder.ControlledRollbackSpec,
        backupApp: URL,
        targetApp: URL,
        acquireHandoffLock: @MainActor (_ baseDir: URL) async throws -> (@MainActor () -> Void) = { baseDir in
            let handle = try await UpdateHandoffLockHandle.acquire(baseDir: baseDir, timeoutSeconds: 5.0)
            return { handle.release() }
        },
        listRegisteredProfilesStrict: @escaping @MainActor () -> RecoveryProfileRegistryResult,
        inspectProfileLedger: @escaping @MainActor (_ profileDir: String) throws -> RecoveryProfileLedgerState,
        inspectRuntimeLock: @escaping @MainActor (_ profileDir: String) throws -> RecoveryLockInspection,
        isProcessExitedVerified: @escaping @MainActor (_ pid: Int32, _ createTime: String?) -> Bool,
        fileExists: @MainActor (_ path: String) -> Bool = { FileManager.default.fileExists(atPath: $0) },
        readIdentity: @MainActor (_ path: String) throws -> AppBundleIdentity = { path in
            try AppBundleIdentity.read(from: URL(fileURLWithPath: path))
        },
        verifyOldManifest: @MainActor (_ backupPath: String, _ manifestPath: String, _ expectedDigest: String) throws -> Void,
        swapBundles: @MainActor (_ partner: URL, _ target: URL) throws -> Void = { partner, target in
            try AtomicBundleSwapper.swapBundles(partner: partner, target: target)
        },
        persistSwappedJournal: (@MainActor (_ store: UpdateHandoffJournalStore, _ targetAppPath: String, _ nextSettlement: String) throws -> Void)? = nil
    ) async -> Outcome {
        guard spec.expectedTargetIdentity.isValid,
              spec.expectedBackupIdentity.isValid,
              spec.expectedTargetIdentity != spec.expectedBackupIdentity,
              UpdateHandoffJournal.isValidProcessID(spec.expectedCoordinatorPid),
              !spec.handoffId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              !spec.expectedSettlement.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        else {
            return .blocked(reason: "受控回退参数无效、缺少合法预期协调者或旧版与候选身份不可区分")
        }

        // Step 1: Acquire cross-process `handoff.lock`.
        let releaseLock: @MainActor () -> Void
        do {
            releaseLock = try await acquireHandoffLock(spec.baseDir)
        } catch {
            return .blocked(reason: "受控回退获取交接锁失败：\(CoreError.wrap(error).message)")
        }
        defer { releaseLock() }

        let verifier = UpdateHandoffProcessVerifier(
            inspectRuntimeLock: inspectRuntimeLock,
            isProcessExitedVerified: isProcessExitedVerified,
            terminateProcessVerified: { _, _ in false },
            inspectProfileLedger: inspectProfileLedger,
            listRegisteredProfilesStrict: listRegisteredProfilesStrict
        )

        @MainActor
        func verifyJournalAndInstallScope() -> (store: UpdateHandoffJournalStore?, error: String?) {
            let journal: UpdateHandoffJournal
            do {
                guard let loaded = try UpdateHandoffJournal.readStrict(from: spec.journalURL, allowedBaseDir: spec.baseDir) else {
                    return (nil, "受控回退未找到有效交接日志，已保留现场交给恢复流程")
                }
                journal = loaded
            } catch {
                return (nil, "受控回退读取交接日志失败：\(CoreError.wrap(error).message)")
            }
            guard journal.handoffId == spec.handoffId else {
                return (nil, "交接代次已变更（当前 \(journal.handoffId)，预期 \(spec.handoffId)），拒绝脱离回退交换")
            }
            guard !journal.isTerminal else {
                return (nil, "当前交接日志已处于终态（\(journal.phase)），拒绝脱离回退交换")
            }
            // S3.109: Bind exact expected coordinator AND positively verify disk coordinator has exited!
            // Prevents racing a newly-launched GUI that already claimed the same `handoffId`!
            guard let diskCoordPid = journal.coordinatorPid,
                  let diskCoordPid32 = UpdateHandoffJournal.checkedPid32(diskCoordPid),
                  diskCoordPid == spec.expectedCoordinatorPid
            else {
                return (nil, "磁盘交接日志协调者已变更或缺失（当前 \(journal.coordinatorPid.map(String.init) ?? "nil")，预期 \(spec.expectedCoordinatorPid)），拒绝脱离回退交换")
            }
            let expectedCT = HeadlessHandoffBootGate.normalizedCreateTime(spec.expectedCoordinatorCreateTime)
            let diskCT = HeadlessHandoffBootGate.normalizedCreateTime(journal.coordinatorCreateTime)
            if expectedCT != nil || diskCT != nil {
                guard expectedCT == diskCT else {
                    return (nil, "磁盘交接日志协调者创建时间已变更，拒绝脱离回退交换")
                }
            }
            guard isProcessExitedVerified(diskCoordPid32, diskCT) else {
                return (nil, "交接日志协调者（PID \(diskCoordPid)）仍存活或无法确认退出，拒绝脱离回退交换")
            }

            if spec.expectedSettlement == MacRelaunchScriptBuilder.expectedSettlementIdleSwapping {
                guard journal.phase == "swapping", journal.pendingRelaunchSettlement == nil else {
                    return (nil, "空闲直换交接阶段已变更（\(journal.phase)），拒绝脱离回退交换")
                }
            } else {
                guard journal.phase == "verifying_candidates",
                      journal.pendingRelaunchSettlement == spec.expectedSettlement
                else {
                    return (nil, "待确认重开状态或阶段不匹配（\(journal.phase) / \(journal.pendingRelaunchSettlement ?? "nil")，预期 \(spec.expectedSettlement)），拒绝脱离回退交换")
                }
            }
            // S3.124: REQUIRE explicit non-nil `candidateAppIdentity` (N) AND `previousAppIdentity` (O) in journal,
            // matching CLI params, AND verify canonical `authorizedCandidatePath`/`installDir` == `targetApp`,
            // `previousVersionPath` == `backupApp` (distinct from target), and trusted old manifest/digest!
            guard let jCand = journal.candidateAppIdentity, jCand.isValid, jCand == spec.expectedTargetIdentity else {
                return (nil, "交接日志缺少或不一致的候选主应用身份，拒绝脱离回退交换")
            }
            guard let jPrev = journal.previousAppIdentity, jPrev.isValid, jPrev == spec.expectedBackupIdentity else {
                return (nil, "交接日志缺少或不一致的旧版主应用身份，交换后旧 GUI 无法认领，拒绝脱离回退交换")
            }
            let canonicalTarget = targetApp.resolvingSymlinksInPath().standardizedFileURL.path
            let canonicalBackup = backupApp.resolvingSymlinksInPath().standardizedFileURL.path
            guard canonicalTarget != canonicalBackup else {
                return (nil, "受控回退目标目录与备份目录规范路径相同，拒绝脱离回退交换")
            }
            let canonicalAuthorized = URL(fileURLWithPath: journal.authorizedCandidatePath).resolvingSymlinksInPath().standardizedFileURL.path
            guard canonicalAuthorized == canonicalTarget else {
                return (nil, "交接日志授权目标路径（\(canonicalAuthorized)）与实际目标目录（\(canonicalTarget)）不一致，拒绝脱离回退交换")
            }
            let canonicalInstall = URL(fileURLWithPath: journal.installDir).resolvingSymlinksInPath().standardizedFileURL.path
            guard canonicalInstall == canonicalTarget else {
                return (nil, "交接日志安装路径（\(canonicalInstall)）与实际目标目录（\(canonicalTarget)）不一致，拒绝脱离回退交换")
            }
            let canonicalPrevPath = URL(fileURLWithPath: journal.previousVersionPath).resolvingSymlinksInPath().standardizedFileURL.path
            guard canonicalPrevPath == canonicalBackup && canonicalPrevPath != canonicalTarget else {
                return (nil, "交接日志旧版备份路径（\(canonicalPrevPath)）与实际备份目录（\(canonicalBackup)）不一致，拒绝脱离回退交换")
            }
            if !spec.expectedBackupManifestPath.isEmpty {
                let canonicalJournalPrevManifest = URL(fileURLWithPath: journal.previousManifestPath).resolvingSymlinksInPath().standardizedFileURL.path
                let canonicalExpectedPrevManifest = URL(fileURLWithPath: spec.expectedBackupManifestPath).resolvingSymlinksInPath().standardizedFileURL.path
                guard canonicalJournalPrevManifest == canonicalExpectedPrevManifest else {
                    return (nil, "交接日志旧版清单路径与预期备份清单不一致，拒绝脱离回退交换")
                }
            }
            if !spec.expectedBackupDigest.isEmpty {
                guard journal.previousAnchorRootDigest == spec.expectedBackupDigest else {
                    return (nil, "交接日志旧版执行器锚点摘要与预期备份摘要不一致，拒绝脱离回退交换")
                }
            }

            // S3.110: Reject ANY PID-less pending launch record inside the journal BEFORE constructing or trusting swap!
            var checkJournal = journal
            if let unrecorded = UpdateHandoffLiveGate.normalizeAndFindUnrecordedPendingLaunchError(in: &checkJournal) {
                return (nil, unrecorded.message)
            }

            let store = UpdateHandoffJournalStore(
                url: spec.journalURL,
                allowedBaseDir: spec.baseDir,
                journal: journal,
                alreadyOwnsDiskJournal: true
            )
            var emptyVerified = Set<Int>()
            var emptyAdopt = Set<Int>()
            if let scopeErr = UpdateHandoffLiveGate.verifyInstallScopeInsideHandoffLock(
                store: store,
                verifier: verifier,
                requireAllProfilesStopped: spec.expectedSettlement == UpdateHandoffJournal.settlementCandidateAllStopped,
                verifiedRolledBackIndices: &emptyVerified,
                adoptRollbackWaitIndices: &emptyAdopt
            ) {
                return (nil, scopeErr)
            }
            return (store, nil)
        }

        // Step 2: Initial strict check BEFORE expensive full-bundle manifest SHA-256 verification.
        let initialCheck = verifyJournalAndInstallScope()
        if let err = initialCheck.error {
            return .blocked(reason: err)
        }

        // Step 3: Expensive positive bundle-identity proof + full backup executor manifest SHA-256 verification.
        do {
            try UpdateHandoffLiveGate.verifyAllStopCompensationBundles(
                targetPath: targetApp.path,
                expectedCandidate: spec.expectedTargetIdentity,
                backupPath: backupApp.path,
                expectedPrevious: spec.expectedBackupIdentity,
                fileExists: fileExists,
                readIdentity: readIdentity,
                verifyOldManifest: { bp in
                    try verifyOldManifest(bp, spec.expectedBackupManifestPath, spec.expectedBackupDigest)
                }
            )
        } catch {
            return .blocked(reason: CoreError.wrap(error).message)
        }

        // Step 4 (`S3.111`): Post-digest final recheck INSIDE `handoff.lock` RIGHT BEFORE `RENAME_SWAP`!
        // Catches any profile B that published an independent cleanup reservation, acquired `runtime.lock`, or changed
        // target/backup bundle identity DURING expensive SHA-256 manifest hashing!
        let finalCheck = verifyJournalAndInstallScope()
        guard let store = finalCheck.store, finalCheck.error == nil else {
            return .blocked(reason: finalCheck.error ?? "交换前最终复核失败")
        }
        do {
            try UpdateHandoffLiveGate.verifyAllStopCompensationBundles(
                targetPath: targetApp.path,
                expectedCandidate: spec.expectedTargetIdentity,
                backupPath: backupApp.path,
                expectedPrevious: spec.expectedBackupIdentity,
                fileExists: fileExists,
                readIdentity: readIdentity,
                verifyOldManifest: { _ in }
            )
        } catch {
            return .blocked(reason: "交换前最终复核主包身份失败：\(CoreError.wrap(error).message)")
        }

        // Step 5: Single-syscall atomic `RENAME_SWAP` + strict journal handoff update (`S3.118` — NEVER swallow persist failure!)
        do {
            try swapBundles(backupApp, targetApp)
        } catch {
            return .blocked(reason: "受控回退原子交换失败：\(CoreError.wrap(error).message)")
        }
        let nextSettlement = spec.expectedSettlement == UpdateHandoffJournal.settlementCandidateAllStopped
            ? UpdateHandoffJournal.settlementPreviousAllStopped
            : UpdateHandoffJournal.settlementPreviousRollbackRelaunch
        do {
            if let customPersist = persistSwappedJournal {
                try customPersist(store, targetApp.path, nextSettlement)
            } else {
                try store.transition(
                    phase: "rolling_back",
                    error: "重开新版应用失败，已通过受控原子交换恢复旧版本，等待旧版界面启动确认"
                ) { j in
                    j.previousVersionPath = targetApp.path
                    j.pendingRelaunchSettlement = nextSettlement
                }
            }
        } catch {
            return .swappedJournalPersistFailed(
                reason: "物理回退交换已完成但交接日志推进失败，已保留现场交给恢复流程重新辨向：\(CoreError.wrap(error).message)"
            )
        }
        return .restoredPrevious
    }
}

/// Shared production coordinator for idle-profile `.app` updates (`S3.08` / `S3.10` / `S3.12` / `S3.28` / `S3.38`):
/// 1. Stages candidate `.app` into `swapPartnerApp` (same parent volume as `targetApp`), verifies required files &
///    manifest/codesign, and strictly detaches the DMG mount BEFORE touching `targetApp`.
/// 2. Acquires exclusive cross-process `handoff.lock`, re-verifies ALL install profiles are still idle, persists
///    `"swapping"` (with `previousVersionPath = swapPartnerApp.path`), and executes ONE single-syscall
///    `AtomicBundleSwapper.swapBundles(partner: swapPartnerApp, target: targetApp)` (`RENAME_SWAP`).
/// 3. Launches the detached relaunch helper (`MacRelaunchScriptBuilder` + standalone `--atomic-swap-bundles` helper);
///    if launching fails synchronously, IMMEDIATELY atomic-swaps OLD back into `targetApp`; if `/usr/bin/open` fails
///    asynchronously after old GUI exits, the standalone helper atomic-swaps OLD back (`S3.38`)!
@MainActor
public enum MacIdleBundleSwapCoordinator {
    public struct Result: Sendable, Equatable {
        public var swapped: Bool
        public var relaunchLaunched: Bool

        public init(swapped: Bool, relaunchLaunched: Bool) {
            self.swapped = swapped
            self.relaunchLaunched = relaunchLaunched
        }
    }

    public static func execute(
        store: UpdateHandoffJournalStore,
        baseDir: URL,
        candidateApp: URL,
        targetApp: URL,
        swapPartnerApp: URL,
        relaunchArgs: [String],
        acquireHandoffLock: @MainActor (_ baseDir: URL) async throws -> (@MainActor () -> Void) = { baseDir in
            let handle = try await UpdateHandoffLockHandle.acquire(baseDir: baseDir)
            return { handle.release() }
        },
        removeItem: @MainActor (_ url: URL) throws -> Void = { url in
            let fm = FileManager.default
            if fm.fileExists(atPath: url.path) {
                try fm.removeItem(at: url)
            }
        },
        copyCandidateToPartner: @MainActor (_ candidateApp: URL, _ swapPartnerApp: URL) async throws -> Void,
        verifyStagedPartner: @MainActor (_ swapPartnerApp: URL) throws -> Void,
        detachMount: @MainActor () throws -> Void,
        finalIdleRecheck: @MainActor () throws -> [UpdateHandoffProfileRecord],
        isProcessExitedVerified: (@MainActor (_ pid: Int32, _ createTime: String?) -> Bool)? = nil,
        verifyBeforeRollbackOnLaunchFailure: (@MainActor () throws -> Void)? = nil,
        swapBundles: @MainActor (_ partner: URL, _ target: URL) throws -> Void = { partner, target in
            try AtomicBundleSwapper.swapBundles(partner: partner, target: target)
        },
        launchRelaunch: @MainActor (_ targetApp: URL, _ relaunchArgs: [String]) throws -> Void,
        cleanupOnAbort: @MainActor (_ removePreviousBackup: Bool) -> Void
    ) async throws -> Result {
        // 1. Remove any leftover partner path cleanly BEFORE copying candidate.
        do {
            try removeItem(swapPartnerApp)
        } catch {
            let errMsg = "清理旧暂存应用失败，已延后更新：\(CoreError.wrap(error).message)"
            store.persistIfOwned(phase: "deferred", error: errMsg)
            cleanupOnAbort(true)
            throw CoreError(kind: .unsupported, message: errMsg)
        }

        // 2. Copy candidate `.app` into same-volume partner path WITHOUT touching `targetApp`.
        do {
            try await copyCandidateToPartner(candidateApp, swapPartnerApp)
        } catch {
            try? removeItem(swapPartnerApp)
            let errMsg = "复制新版应用到暂存目录失败，已延后更新：\(CoreError.wrap(error).message)"
            store.persistIfOwned(phase: "deferred", error: errMsg)
            cleanupOnAbort(true)
            throw CoreError(kind: .unsupported, message: errMsg)
        }

        // 3. Verify staged partner bundle structure, signature & manifest BEFORE touching `targetApp`.
        do {
            try verifyStagedPartner(swapPartnerApp)
        } catch {
            try? removeItem(swapPartnerApp)
            let errMsg = "暂存新版应用完整性校验失败，已延后更新：\(CoreError.wrap(error).message)"
            store.persistIfOwned(phase: "deferred", error: errMsg)
            cleanupOnAbort(true)
            throw CoreError(kind: .unsupported, message: errMsg)
        }

        // 4. Strictly detach DMG mount BEFORE swapping `targetApp` (S3.12: never ignore detach failure!).
        do {
            try detachMount()
        } catch {
            try? removeItem(swapPartnerApp)
            let errMsg = "卸载更新镜像失败，已延后更新：\(CoreError.wrap(error).message)"
            store.persistIfOwned(phase: "deferred", error: errMsg)
            cleanupOnAbort(true)
            throw CoreError(kind: .unsupported, message: errMsg)
        }

        // 5. Hold exclusive `handoff.lock` across final install-wide idle recheck + `"swapping"` persist + single-syscall `RENAME_SWAP`!
        let releaseLock = try await acquireHandoffLock(baseDir)
        defer { releaseLock() }

        let latestProfiles: [UpdateHandoffProfileRecord]
        do {
            latestProfiles = try finalIdleRecheck()
            // S3.100 / S3.103: Strictly inspect read-only `<profileDir>/cleanup-spawn.json` across EVERY profile
            // inside `handoff.lock` (ZERO nested `cleanup-spawn.lock`!) before forward swap!
            let exitChecker: @MainActor (Int32, String?) -> Bool = isProcessExitedVerified ?? { _, _ in false }
            for profile in latestProfiles {
                if let cleanupErr = UpdateHandoffLiveGate.checkProfileIndependentCleanupRecordReadOnly(
                    profileDir: profile.profileDir,
                    isProcessExitedVerified: exitChecker,
                    context: "空闲直接换包前"
                ) {
                    throw CoreError(kind: .unsupported, message: cleanupErr)
                }
            }
        } catch {
            try? removeItem(swapPartnerApp)
            let errMsg = CoreError.wrap(error).message
            store.persistIfOwned(phase: "deferred", error: errMsg)
            cleanupOnAbort(true)
            throw CoreError(kind: .unsupported, message: errMsg)
        }

        store.journal.profiles = latestProfiles
        store.journal.previousVersionPath = swapPartnerApp.path
        do {
            try store.transition(phase: "swapping")
        } catch {
            try? removeItem(swapPartnerApp)
            cleanupOnAbort(true)
            throw error
        }

        // Single-syscall atomic exchange: `targetApp` becomes NEW, `swapPartnerApp` becomes OLD — ZERO window where `targetApp` vanishes!
        do {
            try swapBundles(swapPartnerApp, targetApp)
        } catch {
            try? removeItem(swapPartnerApp)
            let errMsg = "原子交换新版应用失败，已保留旧版本：\(CoreError.wrap(error).message)"
            store.persistIfOwned(phase: "deferred", error: errMsg)
            cleanupOnAbort(true)
            throw CoreError(kind: .unsupported, message: errMsg)
        }

        // 6. Launch minimal detached relaunch helper; if helper creation/launch fails synchronously,
        //    re-verify install scope & positive bundle identities (`S3.101`) BEFORE reverse `RENAME_SWAP` or deleting `swapPartnerApp`!
        do {
            try launchRelaunch(targetApp, relaunchArgs)
        } catch {
            let launchErr = CoreError.wrap(error).message
            if let verifyBeforeRollback = verifyBeforeRollbackOnLaunchFailure {
                do {
                    try verifyBeforeRollback()
                } catch let verifyErr {
                    let errMsg = "启动新版应用失败且反向交换前复验未通过，已保留两个目录与非终态：\(launchErr) / \(CoreError.wrap(verifyErr).message)"
                    store.persistIfOwned(phase: "blocked_unverified", error: errMsg)
                    throw CoreError(kind: .unsupported, message: errMsg)
                }
            }
            do {
                try swapBundles(swapPartnerApp, targetApp)
            } catch let restoreErr {
                let errMsg = "启动新版应用失败且无法原子恢复旧版本：\(launchErr) / \(CoreError.wrap(restoreErr).message)"
                store.persistIfOwned(phase: "blocked_unverified", error: errMsg)
                throw CoreError(kind: .unsupported, message: errMsg)
            }
            try? removeItem(swapPartnerApp)
            store.journal.previousVersionPath = targetApp.path
            let errMsg = "启动新版应用失败，已原子恢复旧版本：\(launchErr)"
            store.persistIfOwned(phase: "rolled_back", error: errMsg)
            cleanupOnAbort(true)
            throw CoreError(kind: .unsupported, message: errMsg)
        }

        return Result(swapped: true, relaunchLaunched: true)
    }
}

// MARK: - S3.09 / S3.13 / S3.15 / S3.19 / S3.25 / S3.30 / S3.32 / S3.33 / S3.45 / S3.46: Spawn & Handoff Mutual-Exclusion Gates

/// Unified launcher error contract (`S3.45`) distinguishing pre-launch failures (zero OS process created) from
/// post-launch bootstrap failures (OS process ALREADY created via `proc.run()`, e.g., stdin key pipe write failed).
public enum DaemonSpawnError: Error, Equatable, Sendable {
    case postLaunchBootstrapFailed(pid: Int32, processCreateTime: String?, message: String)
}

/// Explicit timeout error thrown by `runScopedCleanupOnly` when a `--cleanup-only` child cannot be verified exited (`S3.46`),
/// preserving `(pid, processCreateTime)` so recovery persists it into the `blocked_unverified` journal instead of dropping it!
public struct ScopedCleanupTimeoutUnverifiedError: Error, Equatable, Sendable {
    public let pid: Int32
    public let processCreateTime: String?
    public let message: String

    public init(pid: Int32, processCreateTime: String?, message: String) {
        self.pid = pid
        self.processCreateTime = processCreateTime
        self.message = message
    }
}

/// Thrown when a `--cleanup-only` child has been created, but persisting its identity to EITHER
/// `<profileDir>/cleanup-spawn.json` OR `handoff-journal.json` (`onSpawned`) failed (`S3.61` / `S3.70`).
/// Keeps `reservationId` + `(pid, processCreateTime)` so the surviving record can repair/verify the pair once disk recovers!
public struct ScopedCleanupIdentityPersistFailedError: Error, Equatable, Sendable {
    public let reservationId: String
    public let pid: Int32
    public let processCreateTime: String?
    public let message: String

    public init(reservationId: String = "", pid: Int32, processCreateTime: String?, message: String) {
        self.reservationId = reservationId
        self.pid = pid
        self.processCreateTime = processCreateTime
        self.message = message
    }
}

/// Result of `ScopedCleanupCoordinator.run(...)` (`S3.61` / `S3.62` / `S3.69`).
public enum ScopedCleanupRunOutcome: Equatable, Sendable {
    case completed(pid: Int32, processCreateTime: String?)
    case alreadyActive
    case blocked(reason: String)
}

/// Shared per-profile serialized coordinator for ALL three macOS restricted `--cleanup-only` entry points
/// (startup recovery, GUI `needsCleanupOnly`, and offline stop wait, `S3.61` / `S3.62` / `S3.69` / `S3.70`):
/// - Serializes spawn reservation and generation-matched deletion per profile via `<profileDir>/cleanup-spawn.lock`
///   (`O_NOFOLLOW` + `flock`, NEVER acquires `handoff.lock` -> zero lock-order deadlock!).
/// - `checkExistingUnverifiedCleanup` is STRICTLY READ-ONLY (never deletes `cleanup-spawn.json` outside lock!).
/// - Every deletion re-reads under `cleanup-spawn.lock` and verifies `(reservationId, pid, processCreateTime)` via `removeIfMatching`,
///   so an earlier waiter A can NEVER delete a newer cleanup pass B's record!
/// - After OS process creation, failure to persist EITHER `cleanup-spawn.json` OR `handoff-journal.json` throws
///   `ScopedCleanupIdentityPersistFailedError` (NEVER misclassified as pre-launch uncreated!) and supports same-`reservationId` repair!
public enum ScopedCleanupCoordinator {
    private static func normalizedPath(_ path: String) -> String {
        URL(fileURLWithPath: path).standardizedFileURL.path
    }

    private static func normalizedCreateTime(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    /// STRICTLY READ-ONLY check (`S3.62` / `S3.69` / `S3.70`): NEVER deletes files!
    /// Inspects BOTH `<profileDir>/cleanup-spawn.json` (when `profileDir` exists) AND read-only `handoff-journal.json`
    /// (when provided) for any unrecorded pending or still-alive cleanup child for `profileDir`.
    /// When one record is PID-less `pending` and the peer record shares the EXACT SAME `reservationId` with a real PID (`S3.70`),
    /// verifies that real PID before allowing locked reconciliation!
    @MainActor
    public static func checkExistingUnverifiedCleanup(
        profileDir: URL?,
        handoffJournalURL: URL?,
        handoffAllowedBaseDir: URL?,
        inspectRuntimeLock: @MainActor () throws -> RecoveryLockInspection,
        isProcessExitedVerified: @MainActor (_ pid: Int32, _ createTime: String?) -> Bool
    ) -> String? {
        let targetNorm = profileDir.map { normalizedPath($0.path) }

        var journalProfiles: [UpdateHandoffProfileRecord] = []
        if let jURL = handoffJournalURL {
            do {
                if let journal = try UpdateHandoffJournal.readStrict(from: jURL, allowedBaseDir: handoffAllowedBaseDir) {
                    journalProfiles = journal.profiles.filter { p in
                        guard let targetNorm else { return true }
                        return normalizedPath(p.profileDir) == targetNorm
                    }
                }
            } catch {
                return "cleanup_journal_unreadable:\(CoreError.wrap(error).message)"
            }
        }

        var profileRec: ScopedCleanupRecord? = nil
        if let dir = profileDir, FileManager.default.fileExists(atPath: dir.path) {
            do {
                profileRec = try ScopedCleanupRecord.readStrict(in: dir)
            } catch {
                return "cleanup_spawn_record_unreadable:\(CoreError.wrap(error).message)"
            }
        }

        // 1. Check `handoff-journal.json` profile records (with same-`reservationId` peer fallback from active OR archived `cleanup-spawn.json`, `S3.70` / `S3.79`).
        for p in journalProfiles {
            if p.cleanupDaemonPid == nil && p.cleanupDaemonLaunchPending == true {
                var resolvedPeer: (pid: Int, createTime: String?)? = nil
                if let jRes = p.cleanupReservationId, !jRes.isEmpty, let rec = profileRec {
                    if rec.hasActiveReservation && rec.reservationId == jRes, let peerPid = rec.pid {
                        resolvedPeer = (peerPid, rec.processCreateTime)
                    } else if let archived = rec.archivedVerifiedExits?.first(where: { $0.reservationId == jRes }) {
                        resolvedPeer = (archived.pid, archived.processCreateTime)
                    }
                }
                if let peer = resolvedPeer {
                    guard let peerPid32 = UpdateHandoffJournal.checkedPid32(peer.pid) else {
                        return "cleanup_spawn_invalid_pid:\(peer.pid)"
                    }
                    if !isProcessExitedVerified(peerPid32, normalizedCreateTime(peer.createTime)) {
                        return "cleanup_child_still_running:pid=\(peer.pid)"
                    }
                    do {
                        if try inspectRuntimeLock().active {
                            return "cleanup_lock_still_active"
                        }
                    } catch {
                        return "cleanup_lock_unreadable:\(CoreError.wrap(error).message)"
                    }
                } else {
                    return "cleanup_journal_pending_unrecorded"
                }
            }
            if let jPid = p.cleanupDaemonPid {
                guard let jPid32 = UpdateHandoffJournal.checkedPid32(jPid) else {
                    return "cleanup_journal_invalid_pid:\(jPid)"
                }
                if !isProcessExitedVerified(jPid32, normalizedCreateTime(p.cleanupDaemonCreateTime)) {
                    return "cleanup_child_still_running:pid=\(jPid)"
                }
            }
        }

        // 2. Check per-profile `<profileDir>/cleanup-spawn.json` active reservation (archive-only records do NOT block new runs!).
        if let rec = profileRec, rec.hasActiveReservation {
            if rec.pending && rec.pid == nil {
                if let peer = journalProfiles.first(where: { $0.cleanupReservationId == rec.reservationId && $0.cleanupDaemonPid != nil }),
                   let peerPid = peer.cleanupDaemonPid
                {
                    guard let peerPid32 = UpdateHandoffJournal.checkedPid32(peerPid) else {
                        return "cleanup_journal_invalid_pid:\(peerPid)"
                    }
                    if !isProcessExitedVerified(peerPid32, normalizedCreateTime(peer.cleanupDaemonCreateTime)) {
                        return "cleanup_child_still_running:pid=\(peerPid)"
                    }
                    do {
                        if try inspectRuntimeLock().active {
                            return "cleanup_lock_still_active"
                        }
                    } catch {
                        return "cleanup_lock_unreadable:\(CoreError.wrap(error).message)"
                    }
                } else {
                    return "cleanup_spawn_pending_unrecorded"
                }
            }
            if let prevPid = rec.pid {
                guard let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid) else {
                    return "cleanup_spawn_invalid_pid:\(prevPid)"
                }
                if !isProcessExitedVerified(prevPid32, normalizedCreateTime(rec.processCreateTime)) {
                    return "cleanup_child_still_running:pid=\(prevPid)"
                }
                do {
                    if try inspectRuntimeLock().active {
                        return "cleanup_lock_still_active"
                    }
                } catch {
                    return "cleanup_lock_unreadable:\(CoreError.wrap(error).message)"
                }
            }
        }
        return nil
    }

    /// Returns the set of `cleanupReservationId` values currently still referenced as PID-less pending in `handoff-journal.json`
    /// for `profileDir`, or `nil` when `handoffJournalURL == nil` or unreadable (meaning conservatively preserve existing archives, `S3.79`).
    @MainActor
    private static func neededPendingJournalReservationIds(
        profileDir: URL,
        handoffJournalURL: URL?,
        handoffAllowedBaseDir: URL?
    ) -> Set<String>? {
        guard let jURL = handoffJournalURL else { return nil }
        do {
            guard let journal = try UpdateHandoffJournal.readStrict(from: jURL, allowedBaseDir: handoffAllowedBaseDir) else {
                return []
            }
            let targetNorm = normalizedPath(profileDir.path)
            var needed = Set<String>()
            for p in journal.profiles where normalizedPath(p.profileDir) == targetNorm {
                if p.cleanupDaemonPid == nil, p.cleanupDaemonLaunchPending == true, let resId = p.cleanupReservationId, !resId.isEmpty {
                    needed.insert(resId)
                }
            }
            return needed
        } catch {
            // Unreadable/transiently unavailable journal -> NEVER discard archive evidence!
            return nil
        }
    }

    @MainActor
    public static func run(
        profileDir: URL,
        handoffJournalURL: URL? = nil,
        handoffAllowedBaseDir: URL? = nil,
        handoffLockBaseDir: URL? = nil,
        reservationId: String = UUID().uuidString.lowercased(),
        lockTimeoutSeconds: TimeInterval = 5.0,
        waitTimeoutSeconds: TimeInterval = 15.0,
        pollIntervalNanoseconds: UInt64 = 150_000_000,
        acquireHandoffLock: (@MainActor (_ baseDir: URL, _ timeout: TimeInterval) async throws -> (@MainActor () -> Void)) = { baseDir, timeout in
            let handle = try await UpdateHandoffLockHandle.acquire(baseDir: baseDir, timeoutSeconds: timeout)
            return { handle.release() }
        },
        acquireProfileCleanupLock: (@MainActor (_ profileDir: URL, _ timeout: TimeInterval) async throws -> (@MainActor () -> Void)) = { dir, timeout in
            let handle = try await UpdateHandoffLockHandle.acquire(
                baseDir: dir,
                lockRelativePath: ScopedCleanupRecord.lockFilename,
                timeoutSeconds: timeout
            )
            return { handle.release() }
        },
        writeRecord: (@MainActor (_ record: ScopedCleanupRecord, _ profileDir: URL) throws -> Void)? = nil,
        inspectRuntimeLock: @MainActor () throws -> RecoveryLockInspection,
        isProcessExitedVerified: @MainActor (_ pid: Int32, _ createTime: String?) -> Bool,
        terminateProcessVerified: @MainActor (_ pid: Int32, _ createTime: String?) async -> Bool,
        onSpawned: (@MainActor (_ pid: Int32, _ createTime: String?) throws -> Void)? = nil,
        onSpawnedWithReservation: (@MainActor (_ reservationId: String, _ pid: Int32, _ createTime: String?) throws -> Void)? = nil,
        spawnCleanupDaemon: @MainActor () throws -> RecoverySpawnedDaemon
    ) async throws -> ScopedCleanupRunOutcome {
        try UpdateHandoffJournal.verifyTrustedBaseDirectory(profileDir)
        let effectiveReservationId = reservationId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? UUID().uuidString.lowercased()
            : reservationId
        let writeRec: @MainActor (ScopedCleanupRecord, URL) throws -> Void = writeRecord ?? { rec, dir in
            try rec.writeAtomic(in: dir)
        }

        // S3.111: Strict acyclic lock ordering `handoff.lock -> cleanup-spawn.lock` during brief reservation publish +
        // spawn + Phase 2 write! Swappers hold ONLY `handoff.lock` (read-only `cleanup-spawn.json`, NEVER `cleanup-spawn.lock`);
        // cleanup post-wait pruning holds ONLY `cleanup-spawn.lock` (NEVER `handoff.lock`). Both locks are released
        // IMMEDIATELY before entering the 15s async exit wait — ZERO deadlock cycle and ZERO swap-vs-cleanup race!
        let effectiveHandoffLockBase = handoffLockBaseDir ?? handoffAllowedBaseDir
        var releaseHandoffLock: (@MainActor () -> Void)? = nil
        if let hBase = effectiveHandoffLockBase {
            releaseHandoffLock = try await acquireHandoffLock(hBase, lockTimeoutSeconds)
        }
        @MainActor
        func releaseHandoffLockIfHeld() {
            if let release = releaseHandoffLock {
                releaseHandoffLock = nil
                release()
            }
        }
        defer { releaseHandoffLockIfHeld() }

        var releaseLock: (@MainActor () -> Void)? = try await acquireProfileCleanupLock(profileDir, lockTimeoutSeconds)
        @MainActor
        func releaseCleanupLockIfHeld() {
            if let release = releaseLock {
                releaseLock = nil
                release()
            }
        }
        @MainActor
        func releasePublishLocksIfHeld() {
            releaseCleanupLockIfHeld()
            releaseHandoffLockIfHeld()
        }
        defer { releasePublishLocksIfHeld() }

        if let blockReason = checkExistingUnverifiedCleanup(
            profileDir: profileDir,
            handoffJournalURL: handoffJournalURL,
            handoffAllowedBaseDir: handoffAllowedBaseDir,
            inspectRuntimeLock: inspectRuntimeLock,
            isProcessExitedVerified: isProcessExitedVerified
        ) {
            return .blocked(reason: blockReason)
        }

        if try inspectRuntimeLock().active {
            return .alreadyActive
        }

        // S3.69 / S3.79: Before overwriting a verified-exited stale generation A with generation B inside `cleanup-spawn.lock`,
        // archive A's verified `(reservationId, pid, processCreateTime)` whenever `handoff-journal.json` still depends on A
        // (or when `handoffJournalURL == nil`) so a later cold-start recovery can ALWAYS reconcile A instead of deadlocking!
        let neededAtStart = neededPendingJournalReservationIds(
            profileDir: profileDir,
            handoffJournalURL: handoffJournalURL,
            handoffAllowedBaseDir: handoffAllowedBaseDir
        )
        var preservedArchives: [ArchivedVerifiedCleanupExit] = []
        if let staleRec = try ScopedCleanupRecord.readStrict(in: profileDir) {
            var adding: [ArchivedVerifiedCleanupExit] = []
            if staleRec.hasActiveReservation,
               let stalePid = staleRec.pid,
               UpdateHandoffJournal.isValidProcessID(stalePid)
            {
                let shouldArchive = (neededAtStart == nil) || (neededAtStart?.contains(staleRec.reservationId) == true)
                if shouldArchive {
                    adding.append(
                        ArchivedVerifiedCleanupExit(
                            reservationId: staleRec.reservationId,
                            pid: stalePid,
                            processCreateTime: normalizedCreateTime(staleRec.processCreateTime)
                        )
                    )
                }
            }
            preservedArchives = ScopedCleanupRecord.mergedArchives(
                existing: staleRec.archivedVerifiedExits,
                adding: adding,
                keepOnly: neededAtStart
            )
            // S3.88: NEVER delete `staleRec` before writing B! Directly overwrite `cleanup-spawn.json` in ONE atomic
            // `writeRec` (`rename`) below carrying `archivedVerifiedExits: archivesOpt` so a write failure or crash
            // leaves A's original PID file 100% intact on disk and B zero-launched!
        }
        let archivesOpt: [ArchivedVerifiedCleanupExit]? = preservedArchives.isEmpty ? nil : preservedArchives

        // Phase 1: Single atomic `rename` replacing any verified-exited stale A with B's reservation + archived A (`S3.61` / `S3.69` / `S3.79` / `S3.88`).
        try writeRec(
            ScopedCleanupRecord(
                reservationId: effectiveReservationId,
                pending: true,
                pid: nil,
                processCreateTime: nil,
                activeReservation: true,
                archivedVerifiedExits: archivesOpt
            ),
            profileDir
        )

        let spawned: RecoverySpawnedDaemon
        do {
            spawned = try spawnCleanupDaemon()
        } catch let DaemonSpawnError.postLaunchBootstrapFailed(pid, createTime, message) {
            let validPid = UpdateHandoffJournal.isValidProcessID(Int(pid))
            let ct = normalizedCreateTime(createTime)
            try? writeRec(
                ScopedCleanupRecord(
                    reservationId: effectiveReservationId,
                    pending: !validPid,
                    pid: validPid ? Int(pid) : nil,
                    processCreateTime: ct,
                    error: message,
                    activeReservation: true,
                    archivedVerifiedExits: archivesOpt
                ),
                profileDir
            )
            if validPid {
                if let onSpawnedWithRes = onSpawnedWithReservation {
                    try? onSpawnedWithRes(effectiveReservationId, pid, ct)
                } else {
                    try? onSpawned?(pid, ct)
                }
            }
            releasePublishLocksIfHeld()
            let exited: Bool
            if validPid, let ct {
                let terminated = await terminateProcessVerified(pid, ct)
                exited = terminated && isProcessExitedVerified(pid, ct)
            } else {
                exited = false
            }
            let lockStillActive = (try? inspectRuntimeLock().active) ?? true
            if exited && !lockStillActive {
                if let clearLock = try? await acquireProfileCleanupLock(profileDir, lockTimeoutSeconds) {
                    defer { clearLock() }
                    let neededNow = neededPendingJournalReservationIds(
                        profileDir: profileDir,
                        handoffJournalURL: handoffJournalURL,
                        handoffAllowedBaseDir: handoffAllowedBaseDir
                    )
                    _ = try? ScopedCleanupRecord.clearActivePreservingArchivesIfMatching(
                        in: profileDir,
                        reservationId: effectiveReservationId,
                        expectedPid: validPid ? Int(pid) : nil,
                        expectedCreateTime: ct,
                        allowPendingSameReservation: true,
                        keepArchiveReservationIds: neededNow
                    )
                }
            }
            throw DaemonSpawnError.postLaunchBootstrapFailed(pid: pid, processCreateTime: ct, message: message)
        } catch {
            // Pre-launch error (zero OS process created): clear ONLY our own generation reservation while preserving archives!
            let neededNow = neededPendingJournalReservationIds(
                profileDir: profileDir,
                handoffJournalURL: handoffJournalURL,
                handoffAllowedBaseDir: handoffAllowedBaseDir
            )
            _ = try? ScopedCleanupRecord.clearActivePreservingArchivesIfMatching(
                in: profileDir,
                reservationId: effectiveReservationId,
                expectedPid: nil,
                expectedCreateTime: nil,
                allowPendingSameReservation: true,
                keepArchiveReservationIds: neededNow
            )
            throw error
        }

        // Phase 2 (`S3.61` / `S3.70` / `S3.79`): OS process WAS CREATED!
        // Persist real `(reservationId, pid, createTime)` (preserving `archivedVerifiedExits`) to BOTH `cleanup-spawn.json`
        // AND `onSpawned` (`handoff-journal.json`) BEFORE releasing `cleanup-spawn.lock` and BEFORE entering the async wait.
        // Failure of EITHER write MUST throw `ScopedCleanupIdentityPersistFailedError` (NEVER treated as pre-launch uncreated!)
        // and still attempts to persist known PID to the peer record so same-`reservationId` repair can recover cleanly!
        let spawnedValid = UpdateHandoffJournal.isValidProcessID(Int(spawned.pid))
        let spawnedCT = normalizedCreateTime(spawned.processCreateTime)
        var firstWriteErr: Error? = nil
        do {
            try writeRec(
                ScopedCleanupRecord(
                    reservationId: effectiveReservationId,
                    pending: !spawnedValid,
                    pid: spawnedValid ? Int(spawned.pid) : nil,
                    processCreateTime: spawnedCT,
                    activeReservation: true,
                    archivedVerifiedExits: archivesOpt
                ),
                profileDir
            )
        } catch {
            firstWriteErr = error
        }

        var secondWriteErr: Error? = nil
        do {
            if let onSpawnedWithRes = onSpawnedWithReservation {
                try onSpawnedWithRes(effectiveReservationId, spawned.pid, spawnedCT)
            } else if let onSpawned {
                try onSpawned(spawned.pid, spawnedCT)
            }
        } catch {
            secondWriteErr = error
        }

        if let persistErr = firstWriteErr ?? secondWriteErr {
            throw ScopedCleanupIdentityPersistFailedError(
                reservationId: effectiveReservationId,
                pid: spawned.pid,
                processCreateTime: spawnedCT,
                message: "受限仅清场子进程（PID \(spawned.pid)）已创建但身份落盘失败：\(CoreError.wrap(persistErr).message)"
            )
        }

        // Release `cleanup-spawn.lock` AND `handoff.lock` (`S3.111`) BEFORE async wait so swappers/entries immediately observe `cleanup-spawn.json`!
        releasePublishLocksIfHeld()

        let deadline = Date().addingTimeInterval(max(0.05, waitTimeoutSeconds))
        while Date() < deadline {
            let exited = spawnedValid && isProcessExitedVerified(spawned.pid, spawnedCT)
            if exited {
                let lockAfter = try inspectRuntimeLock()
                if !lockAfter.active {
                    // S3.69 / S3.79: Re-acquire lock and clear ONLY our matching active generation while preserving any needed archives!
                    let clearLock = try await acquireProfileCleanupLock(profileDir, lockTimeoutSeconds)
                    defer { clearLock() }
                    let neededNow = neededPendingJournalReservationIds(
                        profileDir: profileDir,
                        handoffJournalURL: handoffJournalURL,
                        handoffAllowedBaseDir: handoffAllowedBaseDir
                    )
                    _ = try ScopedCleanupRecord.clearActivePreservingArchivesIfMatching(
                        in: profileDir,
                        reservationId: effectiveReservationId,
                        expectedPid: spawnedValid ? Int(spawned.pid) : nil,
                        expectedCreateTime: spawnedCT,
                        keepArchiveReservationIds: neededNow
                    )
                    return .completed(pid: spawned.pid, processCreateTime: spawnedCT)
                }
            }
            try? await Task.sleep(nanoseconds: pollIntervalNanoseconds)
        }

        let terminated: Bool
        let exitedAfterTerminate: Bool
        if spawnedValid {
            terminated = await terminateProcessVerified(spawned.pid, spawnedCT)
            exitedAfterTerminate = terminated && isProcessExitedVerified(spawned.pid, spawnedCT)
        } else {
            terminated = false
            exitedAfterTerminate = false
        }
        let lockStillActive = (try? inspectRuntimeLock().active) ?? true
        if !exitedAfterTerminate || lockStillActive {
            // Keep `(reservationId, pid, processCreateTime)` persisted in `cleanup-spawn.json` so EVERY entry point blocks until verified exit!
            throw ScopedCleanupTimeoutUnverifiedError(
                pid: spawned.pid,
                processCreateTime: spawnedCT,
                message: "受限仅清场恢复超时且未能确认子进程（PID \(spawned.pid)）退出并释放锁，已持久化阻断"
            )
        }
        let clearLock = try await acquireProfileCleanupLock(profileDir, lockTimeoutSeconds)
        defer { clearLock() }
        let neededNow = neededPendingJournalReservationIds(
            profileDir: profileDir,
            handoffJournalURL: handoffJournalURL,
            handoffAllowedBaseDir: handoffAllowedBaseDir
        )
        _ = try ScopedCleanupRecord.clearActivePreservingArchivesIfMatching(
            in: profileDir,
            reservationId: effectiveReservationId,
            expectedPid: spawnedValid ? Int(spawned.pid) : nil,
            expectedCreateTime: spawnedCT,
            keepArchiveReservationIds: neededNow
        )
        throw CoreError(kind: .unsupported, message: "受限仅清场恢复超时，已中止子进程并保持阻断")
    }
}

/// Explicit launch mode for handoff / GUI / scoped cleanup Daemon spawns (`S3.46` / `S3.55`).
public enum DaemonHandoffLaunchMode: Sendable, Equatable {
    /// Standard interactive GUI Daemon spawn (neither `--auto-relaunch` nor `--cleanup-only`).
    case standard
    /// Background autostart / update handoff / rollback Daemon spawn (`--auto-relaunch`, NEVER `--cleanup-only`).
    case autoRelaunch
    /// Restricted cleanup-only pass (`--cleanup-only`, NEVER `--auto-relaunch`!).
    case cleanupOnly
}

/// Shared production CLI argument builder for macOS standard, handoff & restricted `--cleanup-only` Daemon spawns (`S3.46` / `S3.55`).
public enum DaemonLaunchArgumentsBuilder {
    public static func buildHandoffArguments(
        daemonScriptPath: String,
        profileDirPath: String,
        profileName: String,
        socketPath: String,
        mode: DaemonHandoffLaunchMode,
        appVersion: String? = nil,
        bundleID: String? = nil,
        teamID: String? = nil,
        requireCodeSignature: Bool = false,
        isFixture: Bool = false,
        machineId: String? = nil,
        appExecutablePath: String? = nil,
        currentGuiExecutablePath: String? = nil
    ) -> [String] {
        var args: [String] = [
            daemonScriptPath,
            "--profile-dir=\(profileDirPath)",
            "--profile=\(profileName)",
            "--ipc-endpoint=\(socketPath)",
        ]
        switch mode {
        case .standard:
            break
        case .autoRelaunch:
            args.append("--auto-relaunch")
        case .cleanupOnly:
            args.append("--cleanup-only")
        }
        if let appVersion, !appVersion.isEmpty {
            args.append("--app-version=\(appVersion)")
        }
        if let bundleID, !bundleID.isEmpty {
            args.append("--bundle-id=\(bundleID)")
        }
        if let teamID, !teamID.isEmpty, !isFixture {
            args.append("--team-id=\(teamID)")
        }
        if requireCodeSignature {
            args.append("--require-signature")
        }
        if isFixture {
            args.append("--fixture")
        }
        if let machineId, !machineId.isEmpty {
            args.append("--machine-id=\(machineId)")
        }
        if let appExecutablePath, !appExecutablePath.isEmpty {
            args.append("--gui-exe=\(appExecutablePath)")
            args.append("--updater-exe=\(appExecutablePath)")
            if let currentGuiExecutablePath, !currentGuiExecutablePath.isEmpty, currentGuiExecutablePath != appExecutablePath {
                args.append("--updater-exe=\(currentGuiExecutablePath)")
            }
        }
        return args
    }
}

/// Outcome of the headless (`--daemon-agent --auto-relaunch`) handoff boot gate (`S3.09`).
public enum HeadlessHandoffBootDecision: Equatable, Sendable {
    /// Base directory resolved & verified AND `handoff-journal.json` proven missing (`ENOENT`) or terminal.
    case allowBoot(journalPhase: String?)
    /// Base directory lookup/verification failed, journal corrupt/symlink/unreadable, or journal non-terminal -> MUST NOT spawn!
    case blockBoot(reason: String)
}

/// Outcome of an atomic, `handoff.lock`-protected headless Daemon spawn attempt (`S3.13` / `S3.15` / `S3.19` / `S3.32`).
public enum HeadlessLockedSpawnOutcome: Equatable, Sendable {
    /// Gate passed under lock, reservation persisted (`spawnAttempted: true`), Daemon spawned, child's `(pid, createTime)`
    /// lock ownership observed, AND reservation cleanly cleared BEFORE releasing `handoff.lock`.
    case spawned(pid: Int32)
    /// Profile already stopped or already has an active Daemon holding `runtime.lock` — no spawn needed.
    case skipped(reason: String)
    /// Base dir/lock/journal failed closed, reservation write failed (zero spawn), non-terminal handoff detected,
    /// or child failed to acquire lock / exit could not be verified (durable non-terminal reservation remains on disk).
    case blocked(reason: String)
}

/// Outcome of an atomic, `handoff.lock`-protected normal GUI connect/auto-reconnect Daemon spawn (`S3.25` / `S3.33` / `S3.55`).
public enum GuiLockedSpawnOutcome: Equatable, Sendable {
    /// Child STRICTLY observed owning `runtime.lock` under `(pid, createTime)` AND reservation cleared!
    case spawned(pid: Int32)
    /// Restricted `--cleanup-only` pass ran and exited (`S3.55`). Callers MUST NOT treat this as a normal connected
    /// Daemon — if normal connection is still desired, callers MUST re-enter the full `handoff.lock` + journal gate!
    case cleanupOnlyCompleted
    case alreadyActive
    case skipped(reason: String)
    case deferredForHandoff(reason: String)
    /// Spawned child exited before taking lock, OR unknown outcome (timeout / foreign owner / lock unreadable / missing createTime),
    /// where a durable non-terminal `blocked_unverified` reservation remains on disk BEFORE releasing `handoff.lock` (`S3.33`)!
    case blocked(reason: String)
}

/// Strictly fail-closed boot & spawn gate shared by `LocalDeviceController` and `NexClientKitTests`.
public enum HeadlessHandoffBootGate {
    public static func evaluate(
        resolveBaseDir: () throws -> URL,
        journalRelativePath: String = "handoff/\(UpdateHandoffJournal.filename)"
    ) -> HeadlessHandoffBootDecision {
        let baseDir: URL
        do {
            baseDir = try resolveBaseDir()
        } catch {
            return .blockBoot(reason: "base_dir_lookup_failed: \(CoreError.wrap(error).message)")
        }
        do {
            try UpdateHandoffJournal.verifyTrustedBaseDirectory(baseDir)
        } catch {
            return .blockBoot(reason: "base_dir_unverified: \(CoreError.wrap(error).message)")
        }
        let journalURL = baseDir.appendingPathComponent(journalRelativePath)
        do {
            guard let journal = try UpdateHandoffJournal.readStrict(from: journalURL, allowedBaseDir: baseDir) else {
                return .allowBoot(journalPhase: nil)
            }
            guard journal.isTerminal else {
                return .blockBoot(reason: "handoff_non_terminal: \(journal.phase)")
            }
            return .allowBoot(journalPhase: journal.phase)
        } catch {
            return .blockBoot(reason: "journal_read_failed: \(CoreError.wrap(error).message)")
        }
    }

    @MainActor
    @discardableResult
    public static func run(
        resolveBaseDir: () throws -> URL,
        journalRelativePath: String = "handoff/\(UpdateHandoffJournal.filename)",
        onAllowBoot: @MainActor () async -> Int32
    ) async -> (decision: HeadlessHandoffBootDecision, exitCode: Int32) {
        let decision = evaluate(resolveBaseDir: resolveBaseDir, journalRelativePath: journalRelativePath)
        switch decision {
        case .allowBoot:
            let code = await onAllowBoot()
            return (decision, code)
        case .blockBoot:
            return (decision, 1)
        }
    }

    fileprivate static func normalizedCreateTime(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let collapsed = raw.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        return collapsed.isEmpty ? nil : collapsed
    }

    /// Strict ownership check (`S3.15`): returns `true` ONLY when `runtime.lock` is active AND owned by
    /// the EXACT `(pid, createTime)` of THIS spawned child (never mistakes a foreign GUI Daemon for our child!).
    private static func isRuntimeLockOwnedBySpawnedChild(
        _ lock: RecoveryLockInspection,
        _ spawned: RecoverySpawnedDaemon
    ) -> Bool {
        guard lock.active,
              let ownerPid = lock.ownerPid,
              ownerPid == spawned.pid,
              let expectedCT = normalizedCreateTime(spawned.processCreateTime),
              let ownerCT = normalizedCreateTime(lock.ownerCreateTime)
        else { return false }
        return ownerCT == expectedCT
    }

    /// Atomic cross-process `handoff.lock`-guarded headless spawn with **reserve-before-spawn** (`S3.13`/`S3.15`/`S3.19`/`S3.30`/`S3.32`):
    /// 1. Resolves & verifies trusted base directory and acquires exclusive `handoff.lock` (fail-closed on any failure).
    /// 2. Re-evaluates `HeadlessHandoffBootGate.evaluate(...)`, `desired-state.json`, and `runtime.lock` INSIDE the lock.
    /// 3. **RESERVES FIRST (`S3.19`/`S3.32`)**: atomically persists a non-terminal `kind: "headless_boot_reservation"`
    ///    with `phase: "blocked_unverified"` and **`spawnAttempted: true`** BEFORE calling `spawnDaemon()`!
    ///    If this first write fails -> **ZERO `spawnDaemon()` calls**; if a crash or 2nd write failure leaves this
    ///    PID-less record on disk, recovery sees `spawnAttempted == true && candidateDaemonPid == nil` and stays blocked!
    /// 4. Calls `spawnDaemon()`: if `spawnDaemon()` synchronously throws (no OS process created), clears reservation
    ///    (`spawnAttempted = false`, `phase = "cancelled"`) and rethrows AFTER releasing `handoff.lock`.
    /// 5. Immediately persists `(spawned.pid, spawned.processCreateTime, spawnAttempted: true)` into the reservation!
    /// 6. Waits inside `handoff.lock` until `runtime.lock` is STRICTLY owned by `(spawned.pid, spawned.processCreateTime)`
    ///    OR child is confirmed exited; ONLY then transitions the reservation to `"cancelled"`!
    @MainActor
    public static func runLockedSpawn(
        resolveBaseDir: () throws -> URL,
        journalRelativePath: String = "handoff/\(UpdateHandoffJournal.filename)",
        profileDir: String = "",
        appBundlePath: String = "/Applications/NexBot.app",
        coordinatorPid: Int = Int(ProcessInfo.processInfo.processIdentifier),
        coordinatorCreateTime: String? = nil,
        lockObserveTimeoutSeconds: TimeInterval = 10.0,
        pollIntervalNanoseconds: UInt64 = 50_000_000,
        acquireHandoffLock: @MainActor (_ baseDir: URL) async throws -> (@MainActor () -> Void) = { baseDir in
            let handle = try await UpdateHandoffLockHandle.acquire(baseDir: baseDir)
            return { handle.release() }
        },
        writeJournal: (@MainActor (_ journal: UpdateHandoffJournal, _ url: URL, _ baseDir: URL) throws -> Void)? = nil,
        isProfileStopDesired: @MainActor () throws -> Bool,
        inspectRuntimeLock: @MainActor () throws -> RecoveryLockInspection,
        spawnDaemon: @MainActor () throws -> RecoverySpawnedDaemon,
        isProcessExitedVerified: @MainActor (_ pid: Int32, _ createTime: String?) -> Bool,
        terminateProcessVerified: @MainActor (_ pid: Int32, _ createTime: String?) async -> Bool
    ) async throws -> HeadlessLockedSpawnOutcome {
        let baseDir: URL
        do {
            baseDir = try resolveBaseDir()
            try UpdateHandoffJournal.verifyTrustedBaseDirectory(baseDir)
        } catch {
            return .blocked(reason: "base_dir_unverified: \(CoreError.wrap(error).message)")
        }

        let releaseLock: @MainActor () -> Void
        do {
            releaseLock = try await acquireHandoffLock(baseDir)
        } catch {
            return .blocked(reason: "handoff_lock_failed: \(CoreError.wrap(error).message)")
        }
        defer { releaseLock() }

        // Re-verify `handoff-journal.json` IMMEDIATELY under exclusive `handoff.lock` (closes TOCTOU!).
        let recheck = evaluate(resolveBaseDir: { baseDir }, journalRelativePath: journalRelativePath)
        guard case .allowBoot = recheck else {
            if case .blockBoot(let reason) = recheck {
                return .blocked(reason: reason)
            }
            return .blocked(reason: "handoff_recheck_blocked")
        }

        do {
            if try isProfileStopDesired() {
                return .skipped(reason: "stop_desired")
            }
            if try inspectRuntimeLock().active {
                return .skipped(reason: "runtime_lock_already_active")
            }
        } catch {
            return .blocked(reason: "profile_state_unverified: \(CoreError.wrap(error).message)")
        }

        let journalURL = baseDir.appendingPathComponent(journalRelativePath)
        let effectiveProfileDir = profileDir.isEmpty
            ? baseDir.appendingPathComponent("default", isDirectory: true).path
            : profileDir
        let zeroDigest = String(repeating: "0", count: 64)
        let manifestPath = URL(fileURLWithPath: appBundlePath)
            .appendingPathComponent("Contents/Resources/Executor/runtime-manifest.json")
            .path

        var reservation = UpdateHandoffJournal(
            kind: UpdateHandoffJournal.kindHeadlessBootReservation,
            coordinatorPid: UpdateHandoffJournal.isValidProcessID(coordinatorPid) ? coordinatorPid : nil,
            coordinatorCreateTime: normalizedCreateTime(coordinatorCreateTime),
            targetVersion: "headless-boot-reservation",
            authorizedCandidatePath: appBundlePath,
            candidateManifestPath: manifestPath,
            candidateAnchorRootDigest: zeroDigest,
            previousVersionPath: appBundlePath,
            previousManifestPath: manifestPath,
            previousAnchorRootDigest: zeroDigest,
            installDir: appBundlePath,
            profiles: [
                UpdateHandoffProfileRecord(
                    profileDir: effectiveProfileDir,
                    phase: "blocked_unverified",
                    initialCommandSeq: 0,
                    wasActiveBeforeHandoff: false,
                    candidateDaemonPid: nil,
                    candidateDaemonCreateTime: nil,
                    error: "headless_boot_reserved",
                    spawnAttempted: true
                ),
            ],
            stopIntent: false,
            phase: "blocked_unverified",
            error: "无界面启动已预约，等待确认子进程接管运行锁或退出"
        )
        var reservationOwned = false

        @MainActor
        func persistReservation(_ updated: UpdateHandoffJournal) throws {
            var copy = updated
            copy.updatedAt = Date().timeIntervalSince1970 * 1000
            if let existing = try UpdateHandoffJournal.readStrict(from: journalURL, allowedBaseDir: baseDir) {
                if reservationOwned {
                    guard existing.handoffId == copy.handoffId else {
                        throw CoreError(kind: .unsupported, message: "预约日志所有权已变更，拒绝覆盖")
                    }
                } else if !existing.isTerminal && existing.handoffId != copy.handoffId {
                    throw CoreError(kind: .unsupported, message: "存在进行中的更新交接，拒绝写入无界面预约")
                }
            }
            if let writeJournal {
                try writeJournal(copy, journalURL, baseDir)
            } else {
                try copy.writeAtomic(to: journalURL, allowedBaseDir: baseDir)
            }
            reservation = copy
            reservationOwned = true
        }

        @MainActor
        func clearReservation(returning outcome: HeadlessLockedSpawnOutcome) -> HeadlessLockedSpawnOutcome {
            var cleared = reservation
            if !cleared.profiles.isEmpty {
                cleared.profiles[0].phase = "cancelled"
                cleared.profiles[0].candidateDaemonPid = nil
                cleared.profiles[0].candidateDaemonCreateTime = nil
                cleared.profiles[0].spawnAttempted = false
                cleared.profiles[0].error = nil
            }
            cleared.phase = "cancelled"
            cleared.error = nil
            do {
                try persistReservation(cleared)
                return outcome
            } catch {
                // Reservation could NOT be cleared -> disk STILL holds the durable non-terminal block (`S3.19`)!
                return .blocked(reason: "reservation_clear_failed: \(CoreError.wrap(error).message)")
            }
        }

        // STEP 1 (`S3.19`/`S3.32`): Persist durable non-terminal reservation (`spawnAttempted: true`) BEFORE spawning — if write fails, ZERO spawn!
        do {
            try persistReservation(reservation)
        } catch {
            return .blocked(reason: "reservation_persist_failed: \(CoreError.wrap(error).message)")
        }

        // STEP 2: Spawn child. Distinguish genuine pre-launch throw from `DaemonSpawnError.postLaunchBootstrapFailed` (`S3.45`)!
        let spawned: RecoverySpawnedDaemon
        do {
            spawned = try spawnDaemon()
        } catch let DaemonSpawnError.postLaunchBootstrapFailed(pid, createTime, message) {
            // S3.45: OS process WAS ALREADY CREATED before bootstrap write failed! NEVER blindly clear reservation to `cancelled`!
            guard UpdateHandoffJournal.isValidProcessID(Int(pid)) else {
                return .blocked(reason: "post_launch_bootstrap_failed:invalid_pid:persisted_blocked_unverified")
            }
            var postBootFail = reservation
            postBootFail.profiles[0].candidateDaemonPid = Int(pid)
            postBootFail.profiles[0].candidateDaemonCreateTime = createTime
            postBootFail.profiles[0].spawnAttempted = true
            postBootFail.profiles[0].error = "post_launch_bootstrap_failed: \(message)"
            postBootFail.error = "无界面启动已创建进程（PID \(pid)）但写入启动管道失败：\(message)"
            try? persistReservation(postBootFail)
            if let spawnedCT = normalizedCreateTime(createTime) {
                var exited = isProcessExitedVerified(pid, spawnedCT)
                if !exited {
                    let terminated = await terminateProcessVerified(pid, spawnedCT)
                    if terminated {
                        exited = isProcessExitedVerified(pid, spawnedCT)
                    }
                }
                if exited {
                    let lockActive = (try? inspectRuntimeLock().active) ?? true
                    if !lockActive {
                        return clearReservation(returning: .blocked(reason: "post_launch_bootstrap_failed:child_exited"))
                    }
                }
            } else if isProcessExitedVerified(pid, nil) {
                let lockActive = (try? inspectRuntimeLock().active) ?? true
                if !lockActive {
                    return clearReservation(returning: .blocked(reason: "post_launch_bootstrap_failed:child_exited"))
                }
            }
            return .blocked(reason: "post_launch_bootstrap_failed:persisted_blocked_unverified")
        } catch {
            // Genuine pre-launch error (e.g. `MasterKeyError.keychainLocked`, zero OS process created): safe to clear reservation & rethrow.
            _ = clearReservation(returning: .skipped(reason: "spawn_threw"))
            throw error
        }

        // STEP 3 (`S3.19`/`S3.30`/`S3.32`): Record spawned child identity IMMEDIATELY while holding `handoff.lock`.
        guard UpdateHandoffJournal.isValidProcessID(Int(spawned.pid)) else {
            return .blocked(reason: "invalid_spawned_pid:persisted_blocked_unverified")
        }
        var postSpawn = reservation
        postSpawn.profiles[0].candidateDaemonPid = Int(spawned.pid)
        postSpawn.profiles[0].candidateDaemonCreateTime = spawned.processCreateTime
        postSpawn.profiles[0].spawnAttempted = true
        postSpawn.profiles[0].error = "headless_boot_spawned"
        postSpawn.error = "无界面启动已拉起子进程（PID \(spawned.pid)），等待确认持锁或退出"
        do {
            try persistReservation(postSpawn)
        } catch {
            // Disk ALREADY holds the non-terminal pre-spawn reservation (`spawnAttempted: true, candidateDaemonPid: nil`, `S3.32`)!
            // Attempt safe verified cleanup ONLY if we have a valid `createTime` — explicit branches, ZERO `await` in `||`/`&&` (`S3.30`)!
            if let spawnedCT = normalizedCreateTime(spawned.processCreateTime) {
                var cleanedUp = isProcessExitedVerified(spawned.pid, spawnedCT)
                if !cleanedUp {
                    let terminated = await terminateProcessVerified(spawned.pid, spawnedCT)
                    if terminated {
                        cleanedUp = isProcessExitedVerified(spawned.pid, spawnedCT)
                    }
                }
                if cleanedUp {
                    return clearReservation(returning: .blocked(reason: "post_spawn_persist_failed:child_terminated"))
                }
            }
            return .blocked(reason: "post_spawn_persist_failed:persisted_blocked_unverified")
        }

        // STEP 4 (`S3.15`): Without a valid `processCreateTime`, NEVER call `terminateProcessVerified`; durable reservation ALREADY holds `spawned.pid`!
        guard let spawnedCT = normalizedCreateTime(spawned.processCreateTime) else {
            if isProcessExitedVerified(spawned.pid, nil) {
                return clearReservation(returning: .blocked(reason: "daemon_create_time_missing_already_exited"))
            }
            var missingCT = reservation
            missingCT.profiles[0].error = "daemon_create_time_missing"
            missingCT.error = "无界面启动未能获取子进程（PID \(spawned.pid)）创建时间，已保持阻断"
            try? persistReservation(missingCT)
            return .blocked(reason: "daemon_create_time_missing:persisted_blocked_unverified")
        }

        // STEP 5: Hold `handoff.lock` until THIS exact spawned child `(pid, createTime)` holds `runtime.lock` (or exits)!
        let deadline = Date().addingTimeInterval(max(0.02, lockObserveTimeoutSeconds))
        var foreignLockDetected = false
        var lockReadErrorDetected = false
        while Date() < deadline {
            do {
                let liveLock = try inspectRuntimeLock()
                if isRuntimeLockOwnedBySpawnedChild(liveLock, spawned) {
                    return clearReservation(returning: .spawned(pid: spawned.pid))
                }
                if liveLock.active {
                    foreignLockDetected = true
                    break
                }
            } catch {
                lockReadErrorDetected = true
            }
            if isProcessExitedVerified(spawned.pid, spawnedCT) {
                return clearReservation(returning: .blocked(reason: "daemon_exited_before_runtime_lock"))
            }
            try? await Task.sleep(nanoseconds: pollIntervalNanoseconds)
        }

        if !foreignLockDetected {
            do {
                let finalLock = try inspectRuntimeLock()
                if isRuntimeLockOwnedBySpawnedChild(finalLock, spawned) {
                    return clearReservation(returning: .spawned(pid: spawned.pid))
                }
                if finalLock.active {
                    foreignLockDetected = true
                }
            } catch {
                lockReadErrorDetected = true
            }
        }

        let failureReason: String
        if foreignLockDetected {
            failureReason = "runtime_lock_held_by_foreign_owner"
        } else if lockReadErrorDetected {
            failureReason = "runtime_lock_inspect_failed"
        } else {
            failureReason = "daemon_lock_observe_timeout"
        }

        // Child did NOT claim `runtime.lock` under our identity: MUST verify our child's disposition BEFORE clearing reservation!
        if isProcessExitedVerified(spawned.pid, spawnedCT) {
            return clearReservation(returning: .blocked(reason: "\(failureReason):child_exited"))
        }
        let terminated = await terminateProcessVerified(spawned.pid, spawnedCT)
        if terminated {
            if isProcessExitedVerified(spawned.pid, spawnedCT) {
                return clearReservation(returning: .blocked(reason: "\(failureReason):child_terminated"))
            }
        }
        // Termination returned `false` OR exit could not be verified -> durable non-terminal reservation REMAINS on disk!
        var stuck = reservation
        stuck.profiles[0].error = "\(failureReason):terminate_unverified"
        stuck.error = "无界面启动未能确认子进程（PID \(spawned.pid)）持锁或退出（\(failureReason)），已持久化阻断"
        try? persistReservation(stuck)
        return .blocked(reason: "\(failureReason):terminate_unverified:persisted_blocked_unverified")
    }

    /// Atomic `handoff.lock`-guarded mutual-exclusion gate for normal GUI connect/auto-reconnect Daemon spawns (`S3.25` / `S3.33`):
    /// - When `needsCleanupOnly == true`: preserves the mandatory cleanup-only channel without blocking on handoff.
    /// - When `needsCleanupOnly == false`: acquires `handoff.lock`, evaluates `handoff-journal.json` (deferring if
    ///   non-terminal), writes a durable `headless_boot_reservation` (`spawnAttempted: true`) BEFORE spawn, and ONLY
    ///   returns `.spawned` when `runtime.lock` is STRICTLY owned by `(spawned.pid, spawned.processCreateTime)`!
    ///   Exits return `.blocked("spawned_exited")`; timeouts, lock read errors, foreign owners, or missing `createTime`
    ///   retain the durable `blocked_unverified` reservation on disk BEFORE releasing `handoff.lock` (`S3.33`)!
    @MainActor
    public static func runLockedGuiSpawn(
        resolveBaseDir: () throws -> URL,
        journalRelativePath: String = "handoff/\(UpdateHandoffJournal.filename)",
        profileDir: String = "",
        appBundlePath: String = "/Applications/NexBot.app",
        coordinatorPid: Int = Int(ProcessInfo.processInfo.processIdentifier),
        coordinatorCreateTime: String? = nil,
        needsCleanupOnly: Bool,
        lockTimeoutSeconds: TimeInterval = 2.0,
        lockObserveTimeoutSeconds: TimeInterval = 10.0,
        pollIntervalNanoseconds: UInt64 = 50_000_000,
        acquireHandoffLock: @MainActor (_ baseDir: URL, _ timeout: TimeInterval) async throws -> (@MainActor () -> Void) = { baseDir, timeout in
            let handle = try await UpdateHandoffLockHandle.acquire(baseDir: baseDir, timeoutSeconds: timeout)
            return { handle.release() }
        },
        writeJournal: (@MainActor (_ journal: UpdateHandoffJournal, _ url: URL, _ baseDir: URL) throws -> Void)? = nil,
        isStopBlocked: @MainActor () throws -> Bool,
        inspectRuntimeLock: @MainActor () throws -> RecoveryLockInspection,
        spawnDaemon: @MainActor () throws -> RecoverySpawnedDaemon,
        runCleanupOnly: (@MainActor () async throws -> Void)? = nil,
        isProcessExitedVerified: @MainActor (_ pid: Int32, _ createTime: String?) -> Bool,
        terminateProcessVerified: (@MainActor (_ pid: Int32, _ createTime: String?) async -> Bool)? = nil
    ) async throws -> GuiLockedSpawnOutcome {
        // S3.55 / S3.62: When `needsCleanupOnly == true`, NEVER invoke normal `spawnDaemon()` or return `.spawned`!
        // First check BOTH per-profile `cleanup-spawn.json` AND read-only `handoff-journal.json` for any unverified/live
        // cleanup child (zero duplicate `--cleanup-only` spawns across recovery/GUI/offline entries!), while still
        // permitting necessary restricted `--cleanup-only` during a non-terminal handoff when no unverified child exists.
        if needsCleanupOnly {
            if try inspectRuntimeLock().active {
                return .alreadyActive
            }
            let baseDirOpt = try? resolveBaseDir()
            let jURLOpt = baseDirOpt.map { $0.appendingPathComponent(journalRelativePath) }
            let profileURLOpt = profileDir.isEmpty ? nil : URL(fileURLWithPath: profileDir)
            if let existingBlock = ScopedCleanupCoordinator.checkExistingUnverifiedCleanup(
                profileDir: profileURLOpt,
                handoffJournalURL: jURLOpt,
                handoffAllowedBaseDir: baseDirOpt,
                inspectRuntimeLock: inspectRuntimeLock,
                isProcessExitedVerified: isProcessExitedVerified
            ) {
                return .blocked(reason: existingBlock)
            }
            guard let runCleanupOnly else {
                return .blocked(reason: "cleanup_only_launcher_unavailable")
            }
            do {
                try await runCleanupOnly()
            } catch let timeoutErr as ScopedCleanupTimeoutUnverifiedError {
                return .blocked(reason: "cleanup_only_timeout_unverified:pid=\(timeoutErr.pid):\(timeoutErr.message)")
            } catch let persistErr as ScopedCleanupIdentityPersistFailedError {
                return .blocked(reason: "cleanup_only_identity_persist_failed:pid=\(persistErr.pid):\(persistErr.message)")
            } catch let DaemonSpawnError.postLaunchBootstrapFailed(pid, _, message) {
                return .blocked(reason: "cleanup_only_post_launch_bootstrap_failed:pid=\(pid):\(message)")
            } catch {
                return .blocked(reason: "cleanup_only_failed:\(CoreError.wrap(error).message)")
            }
            return .cleanupOnlyCompleted
        }

        let baseDir: URL
        do {
            baseDir = try resolveBaseDir()
            try UpdateHandoffJournal.verifyTrustedBaseDirectory(baseDir)
        } catch {
            return .deferredForHandoff(reason: "base_dir_unverified: \(CoreError.wrap(error).message)")
        }

        let releaseLock: @MainActor () -> Void
        do {
            releaseLock = try await acquireHandoffLock(baseDir, lockTimeoutSeconds)
        } catch {
            return .deferredForHandoff(reason: "handoff_lock_busy: \(CoreError.wrap(error).message)")
        }
        defer { releaseLock() }

        let decision = evaluate(resolveBaseDir: { baseDir }, journalRelativePath: journalRelativePath)
        guard case .allowBoot = decision else {
            if case .blockBoot(let reason) = decision {
                return .deferredForHandoff(reason: reason)
            }
            return .deferredForHandoff(reason: "handoff_in_progress")
        }

        if try isStopBlocked() {
            return .skipped(reason: "stop_desired")
        }
        if try inspectRuntimeLock().active {
            return .alreadyActive
        }

        let journalURL = baseDir.appendingPathComponent(journalRelativePath)
        let effectiveProfileDir = profileDir.isEmpty
            ? baseDir.appendingPathComponent("default", isDirectory: true).path
            : profileDir
        let zeroDigest = String(repeating: "0", count: 64)
        let manifestPath = URL(fileURLWithPath: appBundlePath)
            .appendingPathComponent("Contents/Resources/Executor/runtime-manifest.json")
            .path

        var reservation = UpdateHandoffJournal(
            kind: UpdateHandoffJournal.kindHeadlessBootReservation,
            coordinatorPid: UpdateHandoffJournal.isValidProcessID(coordinatorPid) ? coordinatorPid : nil,
            coordinatorCreateTime: normalizedCreateTime(coordinatorCreateTime),
            targetVersion: "gui-boot-reservation",
            authorizedCandidatePath: appBundlePath,
            candidateManifestPath: manifestPath,
            candidateAnchorRootDigest: zeroDigest,
            previousVersionPath: appBundlePath,
            previousManifestPath: manifestPath,
            previousAnchorRootDigest: zeroDigest,
            installDir: appBundlePath,
            profiles: [
                UpdateHandoffProfileRecord(
                    profileDir: effectiveProfileDir,
                    phase: "blocked_unverified",
                    initialCommandSeq: 0,
                    wasActiveBeforeHandoff: false,
                    candidateDaemonPid: nil,
                    candidateDaemonCreateTime: nil,
                    error: "gui_boot_reserved",
                    spawnAttempted: true
                ),
            ],
            stopIntent: false,
            phase: "blocked_unverified",
            error: "普通界面启动已预约，等待确认子进程接管运行锁或退出"
        )
        var reservationOwned = false

        @MainActor
        func persistReservation(_ updated: UpdateHandoffJournal) throws {
            var copy = updated
            copy.updatedAt = Date().timeIntervalSince1970 * 1000
            if let existing = try UpdateHandoffJournal.readStrict(from: journalURL, allowedBaseDir: baseDir) {
                if reservationOwned {
                    guard existing.handoffId == copy.handoffId else {
                        throw CoreError(kind: .unsupported, message: "预约日志所有权已变更，拒绝覆盖")
                    }
                } else if !existing.isTerminal && existing.handoffId != copy.handoffId {
                    throw CoreError(kind: .unsupported, message: "存在进行中的更新交接，拒绝写入界面启动预约")
                }
            }
            if let writeJournal {
                try writeJournal(copy, journalURL, baseDir)
            } else {
                try copy.writeAtomic(to: journalURL, allowedBaseDir: baseDir)
            }
            reservation = copy
            reservationOwned = true
        }

        @MainActor
        func clearReservation(returning outcome: GuiLockedSpawnOutcome) -> GuiLockedSpawnOutcome {
            var cleared = reservation
            if !cleared.profiles.isEmpty {
                cleared.profiles[0].phase = "cancelled"
                cleared.profiles[0].candidateDaemonPid = nil
                cleared.profiles[0].candidateDaemonCreateTime = nil
                cleared.profiles[0].spawnAttempted = false
                cleared.profiles[0].error = nil
            }
            cleared.phase = "cancelled"
            cleared.error = nil
            do {
                try persistReservation(cleared)
                return outcome
            } catch {
                return .blocked(reason: "reservation_clear_failed: \(CoreError.wrap(error).message)")
            }
        }

        // STEP 1 (`S3.33`): Persist non-terminal reservation (`spawnAttempted: true`) BEFORE calling `spawnDaemon`!
        do {
            try persistReservation(reservation)
        } catch {
            return .blocked(reason: "reservation_persist_failed: \(CoreError.wrap(error).message)")
        }

        // STEP 2: Spawn child; distinguish genuine pre-launch failure from `DaemonSpawnError.postLaunchBootstrapFailed` (`S3.45`)!
        let spawned: RecoverySpawnedDaemon
        do {
            spawned = try spawnDaemon()
        } catch let DaemonSpawnError.postLaunchBootstrapFailed(pid, createTime, message) {
            // S3.45: OS process WAS ALREADY CREATED before bootstrap write failed! NEVER blindly clear reservation to `cancelled`!
            guard UpdateHandoffJournal.isValidProcessID(Int(pid)) else {
                return .blocked(reason: "post_launch_bootstrap_failed:invalid_pid:persisted_blocked_unverified")
            }
            var postBootFail = reservation
            postBootFail.profiles[0].candidateDaemonPid = Int(pid)
            postBootFail.profiles[0].candidateDaemonCreateTime = createTime
            postBootFail.profiles[0].spawnAttempted = true
            postBootFail.profiles[0].error = "post_launch_bootstrap_failed: \(message)"
            postBootFail.error = "界面启动已创建进程（PID \(pid)）但写入启动管道失败：\(message)"
            try? persistReservation(postBootFail)
            if let spawnedCT = normalizedCreateTime(createTime) {
                var exited = isProcessExitedVerified(pid, spawnedCT)
                if !exited, let terminate = terminateProcessVerified {
                    let terminated = await terminate(pid, spawnedCT)
                    if terminated {
                        exited = isProcessExitedVerified(pid, spawnedCT)
                    }
                }
                if exited {
                    let lockActive = (try? inspectRuntimeLock().active) ?? true
                    if !lockActive {
                        return clearReservation(returning: .blocked(reason: "post_launch_bootstrap_failed:child_exited"))
                    }
                }
            } else if isProcessExitedVerified(pid, nil) {
                let lockActive = (try? inspectRuntimeLock().active) ?? true
                if !lockActive {
                    return clearReservation(returning: .blocked(reason: "post_launch_bootstrap_failed:child_exited"))
                }
            }
            return .blocked(reason: "post_launch_bootstrap_failed:persisted_blocked_unverified")
        } catch {
            _ = clearReservation(returning: .skipped(reason: "spawn_threw"))
            throw error
        }

        // STEP 3: Record spawned child identity immediately while holding `handoff.lock`.
        guard UpdateHandoffJournal.isValidProcessID(Int(spawned.pid)) else {
            return .blocked(reason: "invalid_spawned_pid:persisted_blocked_unverified")
        }
        var postSpawn = reservation
        postSpawn.profiles[0].candidateDaemonPid = Int(spawned.pid)
        postSpawn.profiles[0].candidateDaemonCreateTime = spawned.processCreateTime
        postSpawn.profiles[0].spawnAttempted = true
        postSpawn.profiles[0].error = "gui_boot_spawned"
        postSpawn.error = "界面启动已拉起子进程（PID \(spawned.pid)），等待确认持锁或退出"
        do {
            try persistReservation(postSpawn)
        } catch {
            if let spawnedCT = normalizedCreateTime(spawned.processCreateTime) {
                var cleanedUp = isProcessExitedVerified(spawned.pid, spawnedCT)
                if !cleanedUp, let terminate = terminateProcessVerified {
                    let terminated = await terminate(spawned.pid, spawnedCT)
                    if terminated {
                        cleanedUp = isProcessExitedVerified(spawned.pid, spawnedCT)
                    }
                }
                if cleanedUp {
                    return clearReservation(returning: .blocked(reason: "post_spawn_persist_failed:child_terminated"))
                }
            }
            return .blocked(reason: "post_spawn_persist_failed:persisted_blocked_unverified")
        }

        // STEP 4: Missing `processCreateTime` -> NEVER return `.spawned` and NEVER kill without `createTime`!
        guard let spawnedCT = normalizedCreateTime(spawned.processCreateTime) else {
            if isProcessExitedVerified(spawned.pid, nil) {
                return clearReservation(returning: .blocked(reason: "daemon_create_time_missing_already_exited"))
            }
            var missingCT = reservation
            missingCT.profiles[0].error = "daemon_create_time_missing"
            missingCT.error = "界面启动未能获取子进程（PID \(spawned.pid)）创建时间，已保持阻断"
            try? persistReservation(missingCT)
            return .blocked(reason: "daemon_create_time_missing:persisted_blocked_unverified")
        }

        // STEP 5: Poll inside `handoff.lock` — ONLY return `.spawned` on STRICT `(ownerPid, ownerCreateTime)` match!
        let deadline = Date().addingTimeInterval(max(0.02, lockObserveTimeoutSeconds))
        var foreignLockDetected = false
        var lockReadErrorDetected = false
        while Date() < deadline {
            do {
                let liveLock = try inspectRuntimeLock()
                if isRuntimeLockOwnedBySpawnedChild(liveLock, spawned) {
                    return clearReservation(returning: .spawned(pid: spawned.pid))
                }
                if liveLock.active {
                    foreignLockDetected = true
                    break
                }
            } catch {
                lockReadErrorDetected = true
            }
            if isProcessExitedVerified(spawned.pid, spawnedCT) {
                return clearReservation(returning: .blocked(reason: "spawned_exited"))
            }
            try? await Task.sleep(nanoseconds: pollIntervalNanoseconds)
        }

        if !foreignLockDetected {
            do {
                let finalLock = try inspectRuntimeLock()
                if isRuntimeLockOwnedBySpawnedChild(finalLock, spawned) {
                    return clearReservation(returning: .spawned(pid: spawned.pid))
                }
                if finalLock.active {
                    foreignLockDetected = true
                }
            } catch {
                lockReadErrorDetected = true
            }
        }

        let failureReason: String
        if foreignLockDetected {
            failureReason = "runtime_lock_held_by_foreign_owner"
        } else if lockReadErrorDetected {
            failureReason = "runtime_lock_inspect_failed"
        } else {
            failureReason = "daemon_lock_observe_timeout"
        }

        if isProcessExitedVerified(spawned.pid, spawnedCT) {
            return clearReservation(returning: .blocked(reason: "\(failureReason):child_exited"))
        }
        if let terminate = terminateProcessVerified {
            let terminated = await terminate(spawned.pid, spawnedCT)
            if terminated {
                if isProcessExitedVerified(spawned.pid, spawnedCT) {
                    return clearReservation(returning: .blocked(reason: "\(failureReason):child_terminated"))
                }
            }
        }

        // Unknown outcome -> keep durable non-terminal `blocked_unverified` reservation on disk BEFORE releasing `handoff.lock` (`S3.33`)!
        var stuck = reservation
        stuck.profiles[0].error = "\(failureReason):unverified"
        stuck.error = "界面启动未能确认子进程（PID \(spawned.pid)）持锁或退出（\(failureReason)），已持久化阻断"
        try? persistReservation(stuck)
        return .blocked(reason: "\(failureReason):persisted_blocked_unverified")
    }
}

// MARK: - S3.07 / S3.10 / S3.11 / S3.20–S3.40: macOS Startup Recovery & Live Handoff Gates

public struct RecoveryProfileRegistryResult: Sendable, Equatable {
    public var ok: Bool
    public var profiles: [String]
    public var error: String?

    public init(ok: Bool, profiles: [String], error: String? = nil) {
        self.ok = ok
        self.profiles = profiles
        self.error = error
    }
}

/// Strict live inspection of a profile's `desired-state.json` & persisted state (`S3.10` / `S3.20` / `S3.23` / `S3.24` / `S3.59`).
public struct RecoveryProfileLedgerState: Sendable, Equatable {
    /// Real `desiredState` read from `desired-state.json` (`"active"`, `"draining"`, `"stopping"`, `"stopped_by_user"`, `"logged_out"`, `"revoked"`).
    public var desiredState: String
    public var isStopDesired: Bool
    public var needsCleanupOnly: Bool
    public var cleanupOutcome: String
    public var hasUnverifiedTargets: Bool
    public var hasPersistedActiveResidual: Bool
    public var commandSeq: Int
    public var cleanupCompletedSeq: Int

    public init(
        desiredState: String? = nil,
        isStopDesired: Bool = false,
        needsCleanupOnly: Bool = false,
        cleanupOutcome: String = "none",
        hasUnverifiedTargets: Bool = false,
        hasPersistedActiveResidual: Bool = false,
        commandSeq: Int = 0,
        cleanupCompletedSeq: Int = 0
    ) {
        self.desiredState = desiredState ?? (isStopDesired ? "stopped_by_user" : "active")
        self.isStopDesired = isStopDesired
        self.needsCleanupOnly = needsCleanupOnly
        self.cleanupOutcome = cleanupOutcome
        self.hasUnverifiedTargets = hasUnverifiedTargets
        self.hasPersistedActiveResidual = hasPersistedActiveResidual
        self.commandSeq = commandSeq
        self.cleanupCompletedSeq = cleanupCompletedSeq
    }

    /// True if stop/logout cleanup is incomplete, in progress, `partial_unknown`, behind `commandSeq`, or has unverified targets (`S3.24`).
    public var hasPendingCleanupOrUnverifiedTargets: Bool {
        needsCleanupOnly
            || cleanupOutcome == "in_progress"
            || cleanupOutcome == "partial_unknown"
            || hasUnverifiedTargets
            || (isStopDesired && commandSeq > 0 && cleanupCompletedSeq < commandSeq)
    }

    /// True if cleanup is incomplete/unverified OR a crashed `active`/`draining` persisted state remains on disk.
    public var hasPendingCleanupOrResidual: Bool {
        hasPendingCleanupOrUnverifiedTargets || hasPersistedActiveResidual
    }
}

public struct RecoveryLockInspection: Sendable, Equatable {
    public var active: Bool
    public var ownerPid: Int32?
    public var ownerCreateTime: String?

    public init(active: Bool, ownerPid: Int32? = nil, ownerCreateTime: String? = nil) {
        self.active = active
        self.ownerPid = ownerPid
        self.ownerCreateTime = ownerCreateTime
    }
}

public struct RecoveryCandidateHealth: Sendable, Equatable {
    public var localReady: Bool
    public var runtimeLockHeld: Bool
    public var dbReady: Bool
    public var stopPreempted: Bool
    /// True when the Daemon reports it is still in `draining` state (`S3.56`: must NOT be treated as a healthy restored active Daemon!).
    public var isDraining: Bool
    public var localError: String?
    public var hasLiveHerdrTerminals: Bool
    public var endpointsReclaimed: Bool
    public var endpointReclaimFailedDefinitively: Bool

    public init(
        localReady: Bool,
        runtimeLockHeld: Bool = true,
        dbReady: Bool = true,
        stopPreempted: Bool = false,
        isDraining: Bool = false,
        localError: String? = nil,
        hasLiveHerdrTerminals: Bool = false,
        endpointsReclaimed: Bool = true,
        endpointReclaimFailedDefinitively: Bool = false
    ) {
        self.localReady = localReady
        self.runtimeLockHeld = runtimeLockHeld
        self.dbReady = dbReady
        self.stopPreempted = stopPreempted
        self.isDraining = isDraining
        self.localError = localError
        self.hasLiveHerdrTerminals = hasLiveHerdrTerminals
        self.endpointsReclaimed = endpointsReclaimed
        self.endpointReclaimFailedDefinitively = endpointReclaimFailedDefinitively
    }
}

public struct RecoverySpawnedDaemon: Sendable, Equatable {
    public var pid: Int32
    public var processCreateTime: String?

    public init(pid: Int32, processCreateTime: String? = nil) {
        self.pid = pid
        self.processCreateTime = processCreateTime
    }
}

/// Outcome of the mandatory macOS startup handoff recovery gate (`S3.07` / `S3.21` / `S3.34`).
public enum UpdateHandoffBootDecision: Equatable, Sendable {
    /// Journal missing, already terminal, or cleanly recovered — normal `device.attach` & `model.start` may proceed.
    case allowNormalLaunch(finalPhase: String?, notice: String?)
    /// Corrupt/symlink/untrusted journal, active coordinator (`"coordinator_still_active"`), or unverified lock/process state — MUST block normal launch!
    case blockLaunch(phase: String, message: String)
    /// Previous `.app` was restored over the running candidate bundle and relaunched — current process MUST NOT enter normal login.
    case relaunchedPreviousApp(message: String)
}

/// Result of unified pre-swap abort gate (`S3.22` / `S3.35` / `S3.36`).
public struct PreSwapAbortResult: Equatable, Sendable {
    /// True ONLY when every `stop_preempted` profile confirmed exit+unlock+cleanup AND every `draining`/requested profile
    /// confirmed `cancelDraining == true` OR confirmed safe exit+unlock+clean ledger, converged across re-reads, AND terminal journal persisted!
    public var safeToCleanupAndFinalize: Bool
    public var finalPhase: String
    public var errorMessage: String

    public init(safeToCleanupAndFinalize: Bool, finalPhase: String, errorMessage: String) {
        self.safeToCleanupAndFinalize = safeToCleanupAndFinalize
        self.finalPhase = finalPhase
        self.errorMessage = errorMessage
    }
}

/// Result of decoupled post-swap / rollback all-`stop_preempted` bundle settlement (`S3.27` / `S3.38`).
public enum BundleSettlementAction: Equatable, Sendable {
    /// Relaunch helper launched to open matching GUI at `targetAppPath`; old GUI quits; backup stays preserved until new GUI confirms startup (`S3.38`). ZERO Daemon revival!
    case relaunchMatchingGui(finalPhase: String, targetAppPath: String, message: String)
    /// Terminal journal persisted & backups cleaned; current GUI matches disk bundle (e.g., live rollback or relaunch-launch-failure atomic restore). ZERO Daemon revival!
    case keepCurrentGui(finalPhase: String, message: String)
    /// Verification, bundle restore, or journal persistence failed — backup preserved, journal non-terminal (`blocked_unverified`).
    case blocked(message: String)
}

/// Definite pre-send failure for `cancel_draining` (`S3.151` / `S3.152`): proves ZERO `cancel_draining`
/// request bytes were written to the peer daemon (connection failed, role narrowing failed, or connected
/// Unix socket peer `(pid, createTime)` did not match the expected original daemon identity).
public enum CancelDrainingPreSendError: Error, Sendable, Equatable {
    case connectFailed(String)
    case roleNegotiationFailed(String)
    case peerIdentityMismatch(expectedPid: Int?, actualPid: Int32?, detail: String)

    public var message: String {
        switch self {
        case .connectFailed(let detail):
            return detail
        case .roleNegotiationFailed(let detail):
            return detail
        case .peerIdentityMismatch(_, _, let detail):
            return detail
        }
    }
}

@MainActor
public struct UpdateHandoffRecoveryEnvironment {
    public var journalURL: URL
    public var allowedBaseDir: URL?
    public var currentAppBundlePath: String
    /// Real identity of the currently running GUI bundle (`S3.50`): post-swap settlements MUST match both
    /// canonical `currentAppBundlePath` AND `currentAppIdentity` so foreign copies or old GUIs NEVER delete backups!
    public var currentAppIdentity: AppBundleIdentity?
    public var relaunchArgs: [String]
    public var currentProcessPid: Int
    public var currentProcessCreateTime: String?
    public var candidateReadyTimeoutSeconds: TimeInterval
    public var rollbackReadyTimeoutSeconds: TimeInterval
    public var lockReleaseTimeoutSeconds: TimeInterval
    public var cleanupGraceWindowSeconds: TimeInterval
    public var pollIntervalNanoseconds: UInt64

    /// Returns `true` when THIS exact process currently has an active install/handoff in flight for `handoffId` (`S3.34`).
    public var isSameProcessOperationActive: @MainActor (_ handoffId: String) -> Bool
    public var acquireHandoffLock: (@MainActor (_ baseDir: URL) async throws -> (@MainActor () -> Void))?
    public var listRegisteredProfilesStrict: @MainActor () -> RecoveryProfileRegistryResult
    public var isProfileStopPreempted: @MainActor (_ profileDir: String) throws -> Bool
    /// Strictly inspects `desired-state.json`, cleanup status, unverified targets, and crashed persisted residuals (`S3.10`/`S3.24`).
    public var inspectProfileLedger: @MainActor (_ profileDir: String) throws -> RecoveryProfileLedgerState
    public var inspectRuntimeLock: @MainActor (_ profileDir: String) throws -> RecoveryLockInspection
    public var cancelDraining: @MainActor (_ profileDir: String, _ appBundlePath: String) async throws -> Bool
    /// Optional same-session peer-identity-bound `cancel_draining` callback (`S3.151` / `S3.152`):
    /// binds expected original `(expectedPid, expectedCreateTime)` against the connected Unix socket's live
    /// `LOCAL_PEERPID` and process create time BEFORE writing any `cancel_draining` bytes, throwing
    /// `CancelDrainingPreSendError` on any pre-send failure (connect, role narrowing, or peer mismatch).
    public var cancelDrainingVerified: (@MainActor (_ profileDir: String, _ appBundlePath: String, _ expectedPid: Int?, _ expectedCreateTime: String?) async throws -> Bool)?
    public var verifyBundleManifest: @MainActor (_ appPath: String, _ manifestPath: String, _ expectedRootDigest: String) throws -> Void
    /// Reads main `.app` identity (`bundleIdentifier`, `shortVersion`, `bundleVersion`, executable SHA-256) to prevent swap-direction ambiguity (`S3.39`).
    public var readAppBundleIdentity: (@MainActor (_ appPath: String) throws -> AppBundleIdentity)?
    public var probeDaemonHealth: @MainActor (_ profileDir: String, _ appBundlePath: String) async throws -> RecoveryCandidateHealth?
    public var spawnDaemon: @MainActor (_ profileDir: String, _ appBundlePath: String, _ manifestPath: String, _ expectedRootDigest: String) throws -> RecoverySpawnedDaemon
    public var terminateProcessVerified: @MainActor (_ pid: Int32, _ expectedCreateTime: String?) async -> Bool
    public var isProcessExitedVerified: @MainActor (_ pid: Int32, _ expectedCreateTime: String?) -> Bool
    public var restorePreviousAppBundle: @MainActor (_ backupAppPath: String, _ targetAppPath: String, _ handoffId: String) throws -> Void
    public var relaunchAppBundle: @MainActor (_ appPath: String, _ relaunchArgs: [String]) throws -> Void
    /// Scoped cleanup-only cold-start recovery callback (`S3.40`): runs ONLY when `!inspectRuntimeLock().active` on a stopped profile with pending cleanup; NEVER starts normal sessions!
    public var runScopedCleanupOnly: (@MainActor (_ profileDir: String) async throws -> Void)?
    /// Immediate-identity-tracked scoped cleanup callback (`S3.61`): invokes `onSpawned(pid, createTime)` synchronously
    /// immediately after OS process creation so `(cleanupDaemonPid, cleanupDaemonCreateTime)` is durably persisted BEFORE the 15s wait!
    public var runScopedCleanupOnlyTracked: (@MainActor (_ profileDir: String, _ onSpawned: @escaping @MainActor (_ pid: Int32, _ createTime: String?) throws -> Void) async throws -> Void)?
    /// Generation-paired scoped cleanup callback (`S3.69` / `S3.70`): propagates `reservationId` between `handoff-journal.json` and `cleanup-spawn.json`!
    public var runScopedCleanupOnlyWithReservation: (@MainActor (_ profileDir: String, _ reservationId: String, _ onSpawned: @escaping @MainActor (_ reservationId: String, _ pid: Int32, _ createTime: String?) throws -> Void) async throws -> Void)?
    /// Optional profile cleanup-lock acquirer (`S3.69`) for generation-checked removal of `<profileDir>/cleanup-spawn.json` during recovery.
    public var acquireProfileCleanupLock: (@MainActor (_ profileDir: URL, _ timeout: TimeInterval) async throws -> (@MainActor () -> Void))?
    public var cleanupArtifacts: @MainActor (_ journal: UpdateHandoffJournal, _ removePreviousBackup: Bool) -> Void
    public var pathExists: @MainActor (_ path: String) -> Bool
    public var onStatusUpdate: @MainActor (_ message: String?) -> Void

    public init(
        journalURL: URL,
        allowedBaseDir: URL? = nil,
        currentAppBundlePath: String,
        currentAppIdentity: AppBundleIdentity? = nil,
        relaunchArgs: [String] = [],
        currentProcessPid: Int = Int(ProcessInfo.processInfo.processIdentifier),
        currentProcessCreateTime: String? = nil,
        candidateReadyTimeoutSeconds: TimeInterval = 30,
        rollbackReadyTimeoutSeconds: TimeInterval = 20,
        lockReleaseTimeoutSeconds: TimeInterval = 10,
        cleanupGraceWindowSeconds: TimeInterval? = nil,
        pollIntervalNanoseconds: UInt64 = 150_000_000,
        isSameProcessOperationActive: @escaping @MainActor (_ handoffId: String) -> Bool = { _ in false },
        acquireHandoffLock: (@MainActor (_ baseDir: URL) async throws -> (@MainActor () -> Void))? = nil,
        listRegisteredProfilesStrict: @escaping @MainActor () -> RecoveryProfileRegistryResult,
        isProfileStopPreempted: @escaping @MainActor (_ profileDir: String) throws -> Bool,
        inspectProfileLedger: (@MainActor (_ profileDir: String) throws -> RecoveryProfileLedgerState)? = nil,
        inspectRuntimeLock: @escaping @MainActor (_ profileDir: String) throws -> RecoveryLockInspection,
        cancelDraining: @escaping @MainActor (_ profileDir: String, _ appBundlePath: String) async throws -> Bool,
        cancelDrainingVerified: (@MainActor (_ profileDir: String, _ appBundlePath: String, _ expectedPid: Int?, _ expectedCreateTime: String?) async throws -> Bool)? = nil,
        verifyBundleManifest: @escaping @MainActor (_ appPath: String, _ manifestPath: String, _ expectedRootDigest: String) throws -> Void,
        readAppBundleIdentity: (@MainActor (_ appPath: String) throws -> AppBundleIdentity)? = nil,
        probeDaemonHealth: @escaping @MainActor (_ profileDir: String, _ appBundlePath: String) async throws -> RecoveryCandidateHealth?,
        spawnDaemon: @escaping @MainActor (_ profileDir: String, _ appBundlePath: String, _ manifestPath: String, _ expectedRootDigest: String) throws -> RecoverySpawnedDaemon,
        terminateProcessVerified: @escaping @MainActor (_ pid: Int32, _ expectedCreateTime: String?) async -> Bool,
        isProcessExitedVerified: @escaping @MainActor (_ pid: Int32, _ expectedCreateTime: String?) -> Bool,
        restorePreviousAppBundle: @escaping @MainActor (_ backupAppPath: String, _ targetAppPath: String, _ handoffId: String) throws -> Void,
        relaunchAppBundle: @escaping @MainActor (_ appPath: String, _ relaunchArgs: [String]) throws -> Void,
        runScopedCleanupOnly: (@MainActor (_ profileDir: String) async throws -> Void)? = nil,
        runScopedCleanupOnlyTracked: (@MainActor (_ profileDir: String, _ onSpawned: @escaping @MainActor (_ pid: Int32, _ createTime: String?) throws -> Void) async throws -> Void)? = nil,
        runScopedCleanupOnlyWithReservation: (@MainActor (_ profileDir: String, _ reservationId: String, _ onSpawned: @escaping @MainActor (_ reservationId: String, _ pid: Int32, _ createTime: String?) throws -> Void) async throws -> Void)? = nil,
        acquireProfileCleanupLock: (@MainActor (_ profileDir: URL, _ timeout: TimeInterval) async throws -> (@MainActor () -> Void))? = nil,
        cleanupArtifacts: @escaping @MainActor (_ journal: UpdateHandoffJournal, _ removePreviousBackup: Bool) -> Void,
        pathExists: @escaping @MainActor (_ path: String) -> Bool = { FileManager.default.fileExists(atPath: $0) },
        onStatusUpdate: @escaping @MainActor (_ message: String?) -> Void = { _ in }
    ) {
        self.journalURL = journalURL
        self.allowedBaseDir = allowedBaseDir
        self.currentAppBundlePath = currentAppBundlePath
        self.currentAppIdentity = currentAppIdentity
        self.relaunchArgs = relaunchArgs
        self.currentProcessPid = currentProcessPid
        self.currentProcessCreateTime = currentProcessCreateTime
        self.candidateReadyTimeoutSeconds = candidateReadyTimeoutSeconds
        self.rollbackReadyTimeoutSeconds = rollbackReadyTimeoutSeconds
        self.lockReleaseTimeoutSeconds = lockReleaseTimeoutSeconds
        self.cleanupGraceWindowSeconds = cleanupGraceWindowSeconds ?? min(5.0, lockReleaseTimeoutSeconds)
        self.pollIntervalNanoseconds = pollIntervalNanoseconds
        self.isSameProcessOperationActive = isSameProcessOperationActive
        self.acquireHandoffLock = acquireHandoffLock
        self.listRegisteredProfilesStrict = listRegisteredProfilesStrict
        self.isProfileStopPreempted = isProfileStopPreempted
        self.inspectProfileLedger = inspectProfileLedger ?? { dir in
            RecoveryProfileLedgerState(isStopDesired: try isProfileStopPreempted(dir))
        }
        self.inspectRuntimeLock = inspectRuntimeLock
        self.cancelDraining = cancelDraining
        self.cancelDrainingVerified = cancelDrainingVerified
        self.verifyBundleManifest = verifyBundleManifest
        self.readAppBundleIdentity = readAppBundleIdentity
        self.probeDaemonHealth = probeDaemonHealth
        self.spawnDaemon = spawnDaemon
        self.terminateProcessVerified = terminateProcessVerified
        self.isProcessExitedVerified = isProcessExitedVerified
        self.restorePreviousAppBundle = restorePreviousAppBundle
        self.relaunchAppBundle = relaunchAppBundle
        self.runScopedCleanupOnly = runScopedCleanupOnly
        self.runScopedCleanupOnlyTracked = runScopedCleanupOnlyTracked
        self.runScopedCleanupOnlyWithReservation = runScopedCleanupOnlyWithReservation
        self.acquireProfileCleanupLock = acquireProfileCleanupLock
        self.cleanupArtifacts = cleanupArtifacts
        self.pathExists = pathExists
        self.onStatusUpdate = onStatusUpdate
    }
}

/// Shared production boot gate (`S3.07`): executes `UpdateHandoffRecoveryCoordinator` BEFORE normal GUI startup
/// (`device.attach` / `model.start`), guaranteeing zero masking of corrupt, active-coordinator, or `blocked_unverified` handoffs.
@MainActor
public enum UpdateHandoffBootGate {
    @discardableResult
    public static func run(
        env: UpdateHandoffRecoveryEnvironment,
        onAllowNormalLaunch: @MainActor (_ finalPhase: String?, _ notice: String?) async -> Void,
        onBlockLaunch: @MainActor (_ phase: String, _ message: String) -> Void,
        onRelaunchedPreviousApp: @MainActor (_ message: String) -> Void
    ) async -> UpdateHandoffBootDecision {
        let decision = await UpdateHandoffRecoveryCoordinator.recoverIfNeeded(env: env)
        switch decision {
        case .allowNormalLaunch(let phase, let notice):
            await onAllowNormalLaunch(phase, notice)
        case .blockLaunch(let phase, let message):
            onBlockLaunch(phase, message)
        case .relaunchedPreviousApp(let message):
            onRelaunchedPreviousApp(message)
        }
        return decision
    }
}

/// Shared production verifier used uniformly across crash recovery, live updates (`AppUpdater.install`),
/// and live rollbacks (`AppUpdater.executeRollback`) (`S3.16`–`S3.40`).
@MainActor
public struct UpdateHandoffProcessVerifier {
    public var lockReleaseTimeoutSeconds: TimeInterval
    public var cleanupGraceWindowSeconds: TimeInterval
    public var pollIntervalNanoseconds: UInt64
    public var inspectRuntimeLock: @MainActor (_ profileDir: String) throws -> RecoveryLockInspection
    public var isProcessExitedVerified: @MainActor (_ pid: Int32, _ createTime: String?) -> Bool
    public var terminateProcessVerified: @MainActor (_ pid: Int32, _ createTime: String?) async -> Bool
    public var inspectProfileLedger: (@MainActor (_ profileDir: String) throws -> RecoveryProfileLedgerState)?
    public var listRegisteredProfilesStrict: (@MainActor () -> RecoveryProfileRegistryResult)?

    public init(
        lockReleaseTimeoutSeconds: TimeInterval = 10,
        cleanupGraceWindowSeconds: TimeInterval? = nil,
        pollIntervalNanoseconds: UInt64 = 150_000_000,
        inspectRuntimeLock: @escaping @MainActor (_ profileDir: String) throws -> RecoveryLockInspection,
        isProcessExitedVerified: @escaping @MainActor (_ pid: Int32, _ createTime: String?) -> Bool,
        terminateProcessVerified: @escaping @MainActor (_ pid: Int32, _ createTime: String?) async -> Bool,
        inspectProfileLedger: (@MainActor (_ profileDir: String) throws -> RecoveryProfileLedgerState)? = nil,
        listRegisteredProfilesStrict: (@MainActor () -> RecoveryProfileRegistryResult)? = nil
    ) {
        self.lockReleaseTimeoutSeconds = lockReleaseTimeoutSeconds
        self.cleanupGraceWindowSeconds = cleanupGraceWindowSeconds ?? min(5.0, lockReleaseTimeoutSeconds)
        self.pollIntervalNanoseconds = pollIntervalNanoseconds
        self.inspectRuntimeLock = inspectRuntimeLock
        self.isProcessExitedVerified = isProcessExitedVerified
        self.terminateProcessVerified = terminateProcessVerified
        self.inspectProfileLedger = inspectProfileLedger
        self.listRegisteredProfilesStrict = listRegisteredProfilesStrict
    }
}

/// Shared production F03 live & recovery gate (`S3.16`–`S3.38`):
/// - Strict `(pid, createTime)` identity matching (`S3.25`) & checked `Int32` PID validation (`S3.29`).
/// - Strict zero-`try?` ledger refresh + bounded convergence re-reads AFTER async waits (`S3.23`/`S3.36`)!
/// - Graceful cleanup wait + mandatory post-exit ledger re-read (`S3.24`).
/// - Unified aggregated pre-swap abort gate (`S3.22`/`S3.35`) cancelling all non-stopped draining siblings even if A blocks!
/// - Deferred relaunch settlement retaining `previousBackupApp` until new GUI confirms launch (`S3.27`/`S3.38`).
@MainActor
public enum UpdateHandoffLiveGate {
    private static let maxConvergenceRounds = 4

    private enum RecordedRole {
        case candidate
        case previous
        case cleanup
    }

    private struct DeduplicatedTarget {
        let pid: Int32
        let createTime: String?
        var roles: [RecordedRole]
    }

    private struct StopSnapshotItem: Equatable {
        let profileDir: String
        let isStopPreempted: Bool
        let commandSeq: Int
    }

    fileprivate static func normalizedCreateTime(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let collapsed = raw.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        return collapsed.isEmpty ? nil : collapsed
    }

    private static func normalizedPath(_ path: String) -> String {
        URL(fileURLWithPath: path).standardizedFileURL.path
    }

    private static func snapshotStopState(_ store: UpdateHandoffJournalStore) -> [StopSnapshotItem] {
        store.journal.profiles.map {
            StopSnapshotItem(
                profileDir: normalizedPath($0.profileDir),
                isStopPreempted: $0.phase == "stop_preempted",
                commandSeq: $0.initialCommandSeq
            )
        }
    }

    private static func clearRoles(_ roles: [RecordedRole], on profile: inout UpdateHandoffProfileRecord) {
        for role in roles {
            switch role {
            case .candidate:
                profile.candidateDaemonPid = nil
                profile.candidateDaemonCreateTime = nil
                profile.candidateDaemonLaunchPending = false
            case .previous:
                profile.previousDaemonPid = nil
                profile.previousDaemonCreateTime = nil
            case .cleanup:
                profile.cleanupDaemonPid = nil
                profile.cleanupDaemonCreateTime = nil
                profile.cleanupDaemonLaunchPending = nil
                profile.cleanupReservationId = nil
            }
        }
    }

    /// Shared production Phase-1 candidate launch reservation (`S3.32` / `S3.60` / `S3.78`):
    /// Persists `phase = "launching_candidate"` + `candidateDaemonLaunchPending = true` BEFORE calling `spawnDaemonForHandoff`.
    /// If persistence fails (ZERO OS process created!), immediately reverts `candidateDaemonLaunchPending = false` and
    /// `phase = "prepared"` BEFORE rethrowing so subsequent `executeRollback` NEVER converts it into a fake unknown candidate!
    public static func reserveCandidateLaunch(
        store: UpdateHandoffJournalStore,
        idx: Int
    ) throws {
        store.journal.profiles[idx].phase = "launching_candidate"
        store.journal.profiles[idx].candidateDaemonPid = nil
        store.journal.profiles[idx].candidateDaemonCreateTime = nil
        store.journal.profiles[idx].candidateDaemonLaunchPending = true
        do {
            try store.persist()
        } catch {
            store.journal.profiles[idx].candidateDaemonLaunchPending = false
            store.journal.profiles[idx].phase = "prepared"
            throw error
        }
    }

    /// Strict `(ownerPid, ownerCreateTime)` identity match (`S3.25` / `S3.29`):
    /// returns `true` ONLY when `lock.active`, `pid` is valid `> 1`, `ownerPid == pid`, AND both normalized
    /// creation times are non-empty and identical.
    public static func matchesRecordedIdentity(
        lock: RecoveryLockInspection,
        pid: Int?,
        createTime: String?
    ) -> Bool {
        guard lock.active,
              let pid,
              let expectedPid = UpdateHandoffJournal.checkedPid32(pid),
              let ownerPid = lock.ownerPid,
              ownerPid == expectedPid,
              let expectedCT = normalizedCreateTime(createTime),
              let ownerCT = normalizedCreateTime(lock.ownerCreateTime)
        else { return false }
        return ownerCT == expectedCT
    }

    /// Strictly re-reads `desired-state.json` & sequence state on EVERY journaled profile (ZERO `try?`, `S3.23` / `S3.96`)!
    /// Flips ANY profile whose disk ledger is now `isStopDesired` to `"stop_preempted"` (EVEN IF memory previously
    /// marked it `"candidate_ready"`, `"rolled_back"`, `"prepared"`, or `"draining"`!).
    /// When `preserveProfileRolesOnReadError == true` (pre-swap abort, `S3.96`), read/cleanup failures NEVER overwrite
    /// an existing profile role (`"pending"` / `"cancel_draining_pending"` / `"restored_active"` / `"prepared"`) or
    /// write a half-baked mid-abort journal without `preSwapPartialPreparedAbort`.
    public static func refreshAllStopIntentsStrict(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        preserveProfileRolesOnReadError: Bool = false
    ) -> String? {
        guard let inspectLedger = verifier.inspectProfileLedger else { return nil }
        var firstError: String?
        for idx in store.journal.profiles.indices {
            let dir = store.journal.profiles[idx].profileDir
            let profileName = URL(fileURLWithPath: dir).lastPathComponent
            let ledger: RecoveryProfileLedgerState
            do {
                ledger = try inspectLedger(dir)
            } catch {
                let errMsg = "核验停止意图时配置账本读取失败（\(profileName)）：\(CoreError.wrap(error).message)"
                store.journal.profiles[idx].error = errMsg
                if preserveProfileRolesOnReadError {
                    if firstError == nil { firstError = errMsg }
                    continue
                }
                store.journal.profiles[idx].phase = "blocked_unverified"
                store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                return errMsg
            }
            if ledger.commandSeq > store.journal.profiles[idx].initialCommandSeq {
                store.journal.profiles[idx].initialCommandSeq = ledger.commandSeq
            }
            if ledger.isStopDesired {
                store.journal.profiles[idx].phase = "stop_preempted"
                store.journal.profiles[idx].drainingRequestSent = false
                store.journal.stopIntent = true
            } else if ledger.hasPendingCleanupOrUnverifiedTargets {
                let errMsg = "配置存在未完成或未核实的停止清场（\(profileName)），已阻塞并保留备份"
                store.journal.profiles[idx].error = errMsg
                if preserveProfileRolesOnReadError {
                    if firstError == nil { firstError = errMsg }
                    continue
                }
                store.journal.profiles[idx].phase = "blocked_unverified"
                store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                return errMsg
            }
        }
        return firstError
    }

    /// Structured stop-verification failure distinguishing "all processes positively exited & unlocked, only stopped
    /// cleanup remains pending (`partial_unknown` / seq lag)" from untrusted identity/exit/foreign lock failures (`S3.136`).
    public struct StopVerifyOutcome: Sendable, Equatable {
        public let error: String
        public let retryableCleanupPending: Bool

        public init(error: String, retryableCleanupPending: Bool) {
            self.error = error
            self.retryableCleanupPending = retryableCleanupPending
        }
    }

    /// Detailed variant of `verifyProfileStoppedAndUnlocked` (`S3.16`/`S3.17`/`S3.24`/`S3.29`/`S3.136`):
    /// When `preserveRetryableHandoffOnPendingCleanup == true` and all recorded PIDs are positively verified exited AND
    /// `runtime.lock` is confirmed unlocked AND `postExitLedger.isStopDesired && postExitLedger.hasPendingCleanupOrUnverifiedTargets`,
    /// preserves the retryable on-disk handoff/settlement phase & healthy siblings and returns `retryableCleanupPending: true`
    /// instead of clobbering the journal into generic `blocked_unverified`!
    public static func verifyProfileStoppedAndUnlockedDetailed(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        idx: Int,
        includePreviousDaemon: Bool = true,
        markRollingBackIfNotPreempted: Bool = false,
        requireCleanupComplete: Bool = false,
        persistBlockImmediately: Bool = true,
        preserveRetryableHandoffOnPendingCleanup: Bool = false
    ) async -> StopVerifyOutcome? {
        let dir = store.journal.profiles[idx].profileDir
        let profileName = URL(fileURLWithPath: dir).lastPathComponent
        let mustVerifyCleanup = requireCleanupComplete || store.journal.profiles[idx].phase == "stop_preempted"

        @MainActor
        func failVerify(_ errMsg: String) -> StopVerifyOutcome {
            store.journal.profiles[idx].phase = "blocked_unverified"
            store.journal.profiles[idx].error = errMsg
            if persistBlockImmediately {
                store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
            }
            return StopVerifyOutcome(error: errMsg, retryableCleanupPending: false)
        }

        var targets: [DeduplicatedTarget] = []
        @MainActor
        func appendTarget(role: RecordedRole, rawPid: Int, rawCreateTime: String?) -> StopVerifyOutcome? {
            guard let pid32 = UpdateHandoffJournal.checkedPid32(rawPid) else {
                return failVerify("记录的后台进程号无效（\(rawPid)），已阻断并保留备份")
            }
            let normCT = normalizedCreateTime(rawCreateTime)
            if let existingIdx = targets.firstIndex(where: { $0.pid == pid32 && $0.createTime == normCT }) {
                if !targets[existingIdx].roles.contains(role) {
                    targets[existingIdx].roles.append(role)
                }
            } else {
                targets.append(DeduplicatedTarget(pid: pid32, createTime: normCT, roles: [role]))
            }
            return nil
        }
        if let candPid = store.journal.profiles[idx].candidateDaemonPid {
            if let err = appendTarget(role: .candidate, rawPid: candPid, rawCreateTime: store.journal.profiles[idx].candidateDaemonCreateTime) {
                return err
            }
        }
        if includePreviousDaemon, let prevPid = store.journal.profiles[idx].previousDaemonPid {
            if let err = appendTarget(role: .previous, rawPid: prevPid, rawCreateTime: store.journal.profiles[idx].previousDaemonCreateTime) {
                return err
            }
        }
        if let cleanupPid = store.journal.profiles[idx].cleanupDaemonPid {
            if let err = appendTarget(role: .cleanup, rawPid: cleanupPid, rawCreateTime: store.journal.profiles[idx].cleanupDaemonCreateTime) {
                return err
            }
        }

        // 0. S3.24: Give a naturally-stopping Daemon a bounded grace window to finish cleanup BEFORE escalating to SIGTERM/SIGKILL!
        if mustVerifyCleanup && verifier.cleanupGraceWindowSeconds > 0 {
            let liveWithValidCT = targets.filter { target in
                guard let ct = target.createTime else { return false }
                return !verifier.isProcessExitedVerified(target.pid, ct)
            }
            if !liveWithValidCT.isEmpty {
                let graceDeadline = Date().addingTimeInterval(verifier.cleanupGraceWindowSeconds)
                while Date() < graceDeadline {
                    let allGone = liveWithValidCT.allSatisfy { target in
                        guard let ct = target.createTime else { return false }
                        return verifier.isProcessExitedVerified(target.pid, ct)
                    }
                    if allGone { break }
                    try? await Task.sleep(nanoseconds: verifier.pollIntervalNanoseconds)
                }
            }
        }

        // 1. Verify EVERY recorded target has exited (terminating strictly by its OWN recorded `createTime` — NEVER backfilled!).
        for target in targets {
            guard let ct = target.createTime else {
                if verifier.isProcessExitedVerified(target.pid, nil) {
                    if target.roles.contains(.candidate) && store.journal.profiles[idx].phase == "launching_candidate" {
                        store.journal.profiles[idx].phase = markRollingBackIfNotPreempted ? "rolling_back" : "failed"
                    }
                    clearRoles(target.roles, on: &store.journal.profiles[idx])
                    continue
                }
                return failVerify("记录的后台进程（PID \(target.pid)）缺少创建时间，无法排除 PID 复用风险，已阻断并保留备份")
            }

            if !verifier.isProcessExitedVerified(target.pid, ct) {
                if markRollingBackIfNotPreempted && store.journal.profiles[idx].phase != "stop_preempted" {
                    store.journal.profiles[idx].phase = "rolling_back"
                }
                let terminated = await verifier.terminateProcessVerified(target.pid, ct)
                guard terminated else {
                    return failVerify("无法按 PID/创建时间确认终止后台进程（PID \(target.pid)），已阻塞以防止双写")
                }
                let exitDeadline = Date().addingTimeInterval(max(0.02, verifier.lockReleaseTimeoutSeconds))
                var exited = verifier.isProcessExitedVerified(target.pid, ct)
                while !exited && Date() < exitDeadline {
                    try? await Task.sleep(nanoseconds: verifier.pollIntervalNanoseconds)
                    exited = verifier.isProcessExitedVerified(target.pid, ct)
                }
                guard exited else {
                    return failVerify("未能确认后台进程（PID \(target.pid)）已退出，严禁继续换包或清理备份")
                }
            } else if target.roles.contains(.candidate) && store.journal.profiles[idx].phase == "launching_candidate" {
                // S3.60: Advance `launching_candidate` off even when candidate had ALREADY exited so clearing `candidateDaemonPid`
                // NEVER manufactures a false PID-less `launching_candidate` on subsequent recovery!
                store.journal.profiles[idx].phase = markRollingBackIfNotPreempted ? "rolling_back" : "failed"
            }
            clearRoles(target.roles, on: &store.journal.profiles[idx])
        }

        // 2. Strict final `runtime.lock` verification — ZERO `try?` swallowing lock read exceptions (`S3.16`)!
        let lockDeadline = Date().addingTimeInterval(max(0.02, verifier.lockReleaseTimeoutSeconds))
        var lastLockError: Error?
        var unlockedConfirmed = false
        while true {
            do {
                let liveLock = try verifier.inspectRuntimeLock(dir)
                lastLockError = nil
                if !liveLock.active {
                    unlockedConfirmed = true
                    break
                }
            } catch {
                lastLockError = error
            }
            if Date() >= lockDeadline { break }
            try? await Task.sleep(nanoseconds: verifier.pollIntervalNanoseconds)
        }
        if let lastLockError {
            return failVerify("核实运行锁释放时读取失败（\(profileName)）：\(CoreError.wrap(lastLockError).message)")
        }
        guard unlockedConfirmed else {
            return failVerify("未能确认 runtime.lock 已释放（\(profileName)），已阻塞以防止双写")
        }

        // 3. S3.24 / S3.136: Process exit != cleanup complete! Strictly re-read `desired-state.json` AFTER exit & lock release!
        if mustVerifyCleanup, let inspectLedger = verifier.inspectProfileLedger {
            let postExitLedger: RecoveryProfileLedgerState
            do {
                postExitLedger = try inspectLedger(dir)
            } catch {
                return failVerify("后台退出后无法重读停止清场账本（\(profileName)）：\(CoreError.wrap(error).message)")
            }
            if postExitLedger.commandSeq > store.journal.profiles[idx].initialCommandSeq {
                store.journal.profiles[idx].initialCommandSeq = postExitLedger.commandSeq
            }
            if postExitLedger.hasPendingCleanupOrUnverifiedTargets {
                let msg = "后台进程已退出但停止清场尚未完成或存在未核实项（\(profileName)），已保留当前交接状态与仅清场恢复通道"
                if preserveRetryableHandoffOnPendingCleanup && postExitLedger.isStopDesired {
                    store.journal.profiles[idx].phase = "stop_preempted"
                    store.journal.profiles[idx].error = msg
                    store.journal.stopIntent = true
                    do {
                        try store.persist()
                    } catch let persistErr {
                        return StopVerifyOutcome(
                            error: "\(msg)（更新清场进度落盘失败，保留原可重试交接状态：\(CoreError.wrap(persistErr).message)）",
                            retryableCleanupPending: true
                        )
                    }
                    return StopVerifyOutcome(error: msg, retryableCleanupPending: true)
                }
                return failVerify(msg)
            }
        }
        return nil
    }

    /// Verifies ALL recorded identities for `store.journal.profiles[idx]` have exited, `runtime.lock` is strictly unlocked,
    /// AND (for `stop_preempted` / `requireCleanupComplete`) gives a bounded cleanup grace window before escalating to
    /// termination and strictly re-reads `desired-state.json` afterward to confirm cleanup actually completed (`S3.16`/`S3.17`/`S3.24`/`S3.29`)!
    public static func verifyProfileStoppedAndUnlocked(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        idx: Int,
        includePreviousDaemon: Bool = true,
        markRollingBackIfNotPreempted: Bool = false,
        requireCleanupComplete: Bool = false,
        persistBlockImmediately: Bool = true
    ) async -> String? {
        await verifyProfileStoppedAndUnlockedDetailed(
            store: store,
            verifier: verifier,
            idx: idx,
            includePreviousDaemon: includePreviousDaemon,
            markRollingBackIfNotPreempted: markRollingBackIfNotPreempted,
            requireCleanupComplete: requireCleanupComplete,
            persistBlockImmediately: persistBlockImmediately,
            preserveRetryableHandoffOnPendingCleanup: false
        )?.error
    }

    /// Strict pre-flight invariant (`S3.44` / `S3.53` / `S3.54`):
    /// Rejects ANY profile with a PID-less pending launch record (`candidateDaemonLaunchPending`, `previousDaemonLaunchPending`,
    /// `cleanupDaemonLaunchPending`, legacy `phase == "launching_candidate"`, or `headless_boot_reservation` with `spawnAttempted != false`)
    /// BEFORE any stop-phase rewrite, `runScopedCleanupOnly` spawn, or terminal settlement!
    /// Normalizes legacy `phase == "launching_candidate" && candidateDaemonPid == nil` into persistent `candidateDaemonLaunchPending = true`
    /// so repeated recoveries NEVER bypass the gate after `phase` transitions to `"blocked_unverified"` (`S3.53`)!
    public static func normalizeAndFindUnrecordedPendingLaunchError(
        in journal: inout UpdateHandoffJournal
    ) -> (index: Int, message: String)? {
        let isReservation = journal.effectiveKind == UpdateHandoffJournal.kindHeadlessBootReservation
        for idx in journal.profiles.indices {
            let p = journal.profiles[idx]
            let profileName = URL(fileURLWithPath: p.profileDir).lastPathComponent
            let isLegacyLaunchingWithoutFlag = p.phase == "launching_candidate" && p.candidateDaemonLaunchPending == nil
            if p.candidateDaemonPid == nil && (p.candidateDaemonLaunchPending == true || isLegacyLaunchingWithoutFlag) {
                journal.profiles[idx].candidateDaemonLaunchPending = true
                return (
                    idx,
                    "上次交接在启动候选后台期间中断且未记录进程身份（\(profileName)），去向未知，已阻断并保留备份"
                )
            }
            if p.previousDaemonPid == nil && p.previousDaemonLaunchPending == true {
                return (
                    idx,
                    "上次更新回退在启动旧后台期间中断且未记录进程身份（\(profileName)），去向未知，已阻断并保留备份"
                )
            }
            if p.cleanupDaemonPid == nil && p.cleanupDaemonLaunchPending == true {
                return (
                    idx,
                    "上次受限仅清场子进程在启动期间中断且未记录进程身份（\(profileName)），去向未知，已阻断并保留备份"
                )
            }
            // S3.132: Persist and enforce cross-process fail-closed rejection whenever an originally-active profile
            // lacked `previousDaemonPid` without verified exit OR `prepared_restarting` claims restart with nil PID!
            if p.unverifiedMissingPreviousIdentity == true {
                return (
                    idx,
                    "原活跃配置（\(profileName)）缺少旧后台进程身份且从未证实退出，已持续阻断并保留备份以防止双写"
                )
            }
            if p.phase == "prepared_restarting" && p.previousDaemonPid == nil {
                journal.profiles[idx].unverifiedMissingPreviousIdentity = true
                return (
                    idx,
                    "待恢复配置（\(profileName)）标记已重启却缺少旧后台进程身份，去向未知，已持续阻断并保留备份"
                )
            }
            if isReservation && p.candidateDaemonPid == nil && p.spawnAttempted != false {
                journal.profiles[idx].spawnAttempted = true
                return (
                    idx,
                    journal.error ?? "启动预约已尝试拉起子进程但未记录进程身份（\(profileName)），去向未知，已保持阻断以防止双写"
                )
            }
        }
        return nil
    }

    public static func findUnrecordedPendingLaunchError(in journal: UpdateHandoffJournal) -> (index: Int, message: String)? {
        var copy = journal
        return normalizeAndFindUnrecordedPendingLaunchError(in: &copy)
    }

    /// Outcome of pre-flight missing-original-identity verification (`S3.142` / `S3.147` / `S3.148`).
    public enum MissingOriginalIdentityOutcome: Sendable, Equatable {
        /// Positively verified active (`isStopDesired == false`) originally-active pre-swap profile missing `previousDaemonPid`.
        /// `unverifiedMissingPreviousIdentity = true` has been pinned on the journal; caller MUST persist `blocked_unverified`.
        case fixedMissingIdentity(index: Int, message: String)
        /// Ledger could NOT be read (`inspectProfileLedger` threw or unavailable). Caller MUST block this run
        /// (ZERO spawn/cancel/cleanup) WITHOUT pinning `unverifiedMissingPreviousIdentity = true` or overwriting
        /// `profile.phase` / `journal.phase`, preserving the path to verify whether the profile is actually stopped!
        case ledgerReadFailed(index: Int, message: String)
    }

    /// Pre-flight missing-original-identity normalizer (`S3.142` / `S3.147` / `S3.148`):
    /// Runs BEFORE `verifyRecordedCleanupDaemonsExited` and ANY other check that may rewrite `journal.phase` to
    /// `blocked_unverified`! Identifies originally-active profiles in unverified pre-swap active roles (`"draining"`,
    /// `"cancel_draining_pending"`, `"restored_active"`, non-`inspecting` / request-sent `"pending"`, OR legacy
    /// pre-swap `"blocked_unverified"` without exit proof) — EVEN when `journal.phase == "swapping"` before bundle
    /// swap — that lack `previousDaemonPid` and are positively verified NOT stopped (`isStopDesired == false`).
    /// Strictly distinguishes transient ledger read failures (returns `.ledgerReadFailed` WITHOUT pinning the flag!)
    /// from positively active missing-PID profiles (pins `unverifiedMissingPreviousIdentity = true` and returns
    /// `.fixedMissingIdentity`), and strictly excludes protocol-verified `"prepared_restart_pending"`, `"prepared"`,
    /// `"stop_preempted"`, stopped ledgers, and legitimate post-swap roles!
    public static func normalizeMissingOriginalIdentityIfNotStopped(
        in journal: inout UpdateHandoffJournal,
        inspectProfileLedger: (@MainActor (_ profileDir: String) throws -> RecoveryProfileLedgerState)? = nil
    ) -> MissingOriginalIdentityOutcome? {
        guard journal.effectiveKind != UpdateHandoffJournal.kindHeadlessBootReservation else { return nil }
        let targetNorm = URL(fileURLWithPath: journal.authorizedCandidatePath).resolvingSymlinksInPath().standardizedFileURL.path
        let prevNorm = URL(fileURLWithPath: journal.previousVersionPath).resolvingSymlinksInPath().standardizedFileURL.path
        let swapPathNotYetMoved = (prevNorm == targetNorm)
        let isPostSwapMovedPhase = (journal.phase == "verifying_candidates" || journal.phase == "rolling_back") && !swapPathNotYetMoved

        var firstFixed: (index: Int, message: String)?
        var firstReadError: (index: Int, message: String)?

        for idx in journal.profiles.indices {
            let p = journal.profiles[idx]
            guard p.wasActiveBeforeHandoff,
                  p.previousDaemonPid == nil,
                  p.candidateDaemonPid == nil
            else { continue }
            let isUnverifiedPreSwapRole: Bool
            switch p.phase {
            case "draining", "cancel_draining_pending", "restored_active":
                // Active draining/pre-swap roles NEVER legitimately exist post-swap (even if overall `journal.phase`
                // already entered `"swapping"` before `releaseLocksAndSwap` completed!).
                isUnverifiedPreSwapRole = true
            case "pending":
                isUnverifiedPreSwapRole = !isPostSwapMovedPhase && (
                    (journal.phase != "inspecting")
                        || (p.drainingRequestSent == true)
                        || (p.prepareRequestSent == true)
                )
            case "blocked_unverified":
                // S3.147: Legacy pre-R17 dual-`blocked_unverified` disk files that lacked `unverifiedMissingPreviousIdentity`
                // yet had pre-swap request markers OR never moved the bundle path off target (no exit proof, no cleanup child).
                // Strictly excludes legitimate post-swap `blocked_unverified` (bundle moved, no pre-swap request markers)
                // and records carrying `cleanupDaemonPid`.
                isUnverifiedPreSwapRole = (p.cleanupDaemonPid == nil) && (
                    p.drainingRequestSent == true
                        || p.prepareRequestSent == true
                        || (swapPathNotYetMoved
                            && journal.pendingRelaunchSettlement == nil
                            && journal.preSwapPartialPreparedAbort != true)
                )
            default:
                // Strictly excludes protocol-verified `"prepared_restart_pending"`, `"prepared"`, `"stop_preempted"`,
                // and post-swap `"rolling_back"`, `"failed"`, `"candidate_ready"`, `"rolled_back"`.
                isUnverifiedPreSwapRole = false
            }
            guard isUnverifiedPreSwapRole else { continue }

            let profileName = URL(fileURLWithPath: p.profileDir).lastPathComponent
            guard let inspectLedger = inspectProfileLedger else {
                let msg = "原活跃换包前配置（\(profileName)）缺少旧后台进程身份且当前无法核实停止账本，已阻止本轮启动并保留重查路径"
                if firstReadError == nil {
                    firstReadError = (idx, msg)
                }
                continue
            }
            let ledger: RecoveryProfileLedgerState
            do {
                ledger = try inspectLedger(p.profileDir)
            } catch {
                // S3.148: NEVER treat a transient ledger/lock read error as "confirmed active"!
                // Block this run (ZERO spawn/cancel/cleanup) WITHOUT pinning `unverifiedMissingPreviousIdentity = true`
                // so a stopped profile needing restricted `--cleanup-only` is NOT permanently locked out!
                let msg = "原活跃换包前配置（\(profileName)）缺少旧后台进程身份且状态账本暂时不可读，已阻止本轮启动与清理并保留停止核验路径：\(CoreError.wrap(error).message)"
                if firstReadError == nil {
                    firstReadError = (idx, msg)
                }
                continue
            }
            if ledger.isStopDesired {
                // Positively stopped -> do NOT pin `unverifiedMissingPreviousIdentity`; allow later
                // lock + independent-cleanup verification and restricted `--cleanup-only` (ZERO daemon revival!).
                continue
            }

            let msg = "原活跃换包前配置（\(profileName)，阶段：\(p.phase)）缺少旧后台进程身份且从未证实退出，已固定阻断并保留备份以防止双写"
            journal.profiles[idx].unverifiedMissingPreviousIdentity = true
            journal.profiles[idx].phase = "blocked_unverified"
            journal.profiles[idx].error = msg
            journal.preSwapPartialPreparedAbort = nil
            if firstFixed == nil {
                firstFixed = (idx, msg)
            }
        }
        if let fixed = firstFixed {
            return .fixedMissingIdentity(index: fixed.index, message: fixed.message)
        }
        if let readErr = firstReadError {
            return .ledgerReadFailed(index: readErr.index, message: readErr.message)
        }
        return nil
    }

    /// Unified aggregated pre-swap abort gate covering ALL early exits (`S3.22` / `S3.23` / `S3.24` / `S3.35` / `S3.36` / `S3.48` / `S3.56`):
    /// - Pass 1 ALWAYS cancels ALL non-stopped `draining` / `drainingRequestSent` siblings FIRST so a blocked `stop_preempted`
    ///   or already-`prepared` profile A NEVER prevents cancelling draining sibling B/C (`S3.35` / `S3.48`)!
    /// - When ANY profile is already `"prepared"`, marks cancelled healthy siblings as `"restored_active"` and sets
    ///   `journal.preSwapPartialPreparedAbort = true` so subsequent recovery verifies healthy siblings WITHOUT killing them or deadlocking (`S3.56`)!
    /// - Pass 2 verifies ALL `stop_preempted` profiles (exit + unlock + cleanup) without ever cancelling them.
    /// - Pass 3 runs a bounded convergence re-read (`S3.36`) AFTER async cancellations/terminations.
    public static func abortBeforeSwap(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        requestedTerminalPhase: String,
        reason: String,
        cancelDrainingForProfile: @MainActor (_ profileDir: String) async throws -> Bool
    ) async -> PreSwapAbortResult {
        var firstBlockError: String?
        let hasUnrecordedLaunch: Bool
        if let unrecorded = normalizeAndFindUnrecordedPendingLaunchError(in: &store.journal) {
            firstBlockError = unrecorded.message
            hasUnrecordedLaunch = true
        } else {
            hasUnrecordedLaunch = false
        }
        // S3.96: Preserve each profile's original recovery role (`"pending"` / `"cancel_draining_pending"` / `"prepared"` / `"restored_active"`)
        // on transient pre-swap ledger read errors instead of overwriting it to `"blocked_unverified"` mid-abort!
        if let err = refreshAllStopIntentsStrict(store: store, verifier: verifier, preserveProfileRolesOnReadError: true) {
            if firstBlockError == nil { firstBlockError = err }
        }

        var hadPreparedProfile = false
        var hadCancelPending = false
        var hadPreparedRestartPending = false
        var hadUnrecoverableMissingIdentity = false
        var hadMissingIdentityLedgerReadError = false
        var cancelledSuccessfullyIndices: [Int] = []

        // S3.142 / S3.147 / S3.148: Fix missing original identity for positively active pre-swap profiles BEFORE Pass 1/Pass 2,
        // while keeping transient ledger read failures unpinned so stopped profiles can still reach `--cleanup-only` on retry!
        switch normalizeMissingOriginalIdentityIfNotStopped(
            in: &store.journal,
            inspectProfileLedger: verifier.inspectProfileLedger
        ) {
        case .fixedMissingIdentity(_, let msg):
            hadUnrecoverableMissingIdentity = true
            if firstBlockError == nil { firstBlockError = msg }
        case .ledgerReadFailed(_, let msg):
            hadMissingIdentityLedgerReadError = true
            if firstBlockError == nil { firstBlockError = msg }
        case nil:
            break
        }

        // Pass 1 (`S3.35` / `S3.48` / `S3.56` / `S3.71` / `S3.72`): ALWAYS attempt to cancel every non-stopped
        // `draining`, `drainingRequestSent`, or `prepareRequestSent` sibling!
        for idx in store.journal.profiles.indices {
            let phase = store.journal.profiles[idx].phase
            let reqSent = store.journal.profiles[idx].drainingRequestSent == true
            let prepSent = store.journal.profiles[idx].prepareRequestSent == true
            let dir = store.journal.profiles[idx].profileDir
            let profileName = URL(fileURLWithPath: dir).lastPathComponent

            if phase == "stop_preempted" { continue }
            if store.journal.profiles[idx].unverifiedMissingPreviousIdentity == true {
                hadUnrecoverableMissingIdentity = true
                continue
            }
            // S3.148: If an originally-active non-prepared profile lacks `previousDaemonPid` and ledger was unreadable,
            // do NOT send `cancelDrainingForProfile` or overwrite its phase!
            if store.journal.profiles[idx].wasActiveBeforeHandoff
                && store.journal.profiles[idx].previousDaemonPid == nil
                && phase != "prepared"
                && phase != "prepared_restart_pending"
            {
                hadMissingIdentityLedgerReadError = true
                continue
            }

            if phase == "prepared" || phase == "prepared_restart_pending" {
                hadPreparedProfile = true
                // S3.48 / S3.56: Preserve `"prepared"` state for subsequent recovery while ensuring overall result stays `blocked_unverified`!
                let errMsg = "部分后台已释放锁进入准备态（\(profileName)），已阻塞以防止状态不一致"
                store.journal.profiles[idx].error = errMsg
                if firstBlockError == nil { firstBlockError = errMsg }
                continue
            }

            if phase == "draining" || reqSent || prepSent {
                var cancelOk = false
                do {
                    cancelOk = try await cancelDrainingForProfile(dir)
                } catch {
                    cancelOk = false
                }
                if cancelOk {
                    // S3.113: ALWAYS mark cancelled originally-active profiles `"restored_active"` immediately in Pass 1
                    // (NEVER temporarily `"deferred"`!) so any mid-Pass-2 block/crash snapshot already holds complete recovery roles!
                    store.journal.profiles[idx].phase = store.journal.profiles[idx].wasActiveBeforeHandoff ? "restored_active" : "deferred"
                    store.journal.profiles[idx].drainingRequestSent = false
                    store.journal.profiles[idx].prepareRequestSent = nil
                    store.journal.profiles[idx].error = nil
                    if store.journal.profiles[idx].wasActiveBeforeHandoff {
                        cancelledSuccessfullyIndices.append(idx)
                    }
                    continue
                }
                // `cancelDraining` failed or returned false — check if profile stopped OR safely exited & unlocked!
                if let inspectLedger = verifier.inspectProfileLedger {
                    do {
                        let latestLedger = try inspectLedger(dir)
                        if latestLedger.commandSeq > store.journal.profiles[idx].initialCommandSeq {
                            store.journal.profiles[idx].initialCommandSeq = latestLedger.commandSeq
                        }
                        if latestLedger.isStopDesired {
                            store.journal.profiles[idx].phase = "stop_preempted"
                            store.journal.profiles[idx].drainingRequestSent = false
                            store.journal.profiles[idx].prepareRequestSent = nil
                            store.journal.stopIntent = true
                            continue
                        }
                        if latestLedger.hasPendingCleanupOrUnverifiedTargets {
                            let errMsg = "取消排空失败且存在未核实停止清场（\(profileName)），已阻塞并保留备份"
                            // S3.96: Keep `"cancel_draining_pending"` role (preserving `previousDaemonPid`/`CreateTime`) instead of opaque `"blocked_unverified"`!
                            store.journal.profiles[idx].phase = "cancel_draining_pending"
                            store.journal.profiles[idx].error = errMsg
                            hadCancelPending = true
                            if firstBlockError == nil { firstBlockError = errMsg }
                            continue
                        }
                    } catch {
                        let errMsg = "取消排空失败且无法核实账本（\(profileName)）：\(CoreError.wrap(error).message)"
                        // S3.96: Preserve `"cancel_draining_pending"` so recovery verifies original owner + real ledger once readable!
                        store.journal.profiles[idx].phase = "cancel_draining_pending"
                        store.journal.profiles[idx].error = errMsg
                        hadCancelPending = true
                        if firstBlockError == nil { firstBlockError = errMsg }
                        continue
                    }
                }
                let lockInfo: RecoveryLockInspection
                do {
                    lockInfo = try verifier.inspectRuntimeLock(dir)
                } catch {
                    let errMsg = "取消排空失败且无法核实运行锁（\(profileName)）：\(CoreError.wrap(error).message)"
                    // S3.96: Preserve `"cancel_draining_pending"` so recovery verifies original owner + non-draining IPC once readable!
                    store.journal.profiles[idx].phase = "cancel_draining_pending"
                    store.journal.profiles[idx].error = errMsg
                    hadCancelPending = true
                    if firstBlockError == nil { firstBlockError = errMsg }
                    continue
                }
                // S3.129: For an originally-active profile that was NOT already transitioned to `prepared_restart_pending`,
                // an empty lock WITHOUT a valid recorded `previousDaemonPid` MUST NEVER be treated as verified exit!
                let prevExited: Bool
                if store.journal.profiles[idx].wasActiveBeforeHandoff {
                    if let prevPid = store.journal.profiles[idx].previousDaemonPid {
                        guard let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid) else {
                            let errMsg = "旧后台进程号无效（\(prevPid)），已阻塞并保留备份"
                            store.journal.profiles[idx].phase = "blocked_unverified"
                            store.journal.profiles[idx].error = errMsg
                            hadUnrecoverableMissingIdentity = true
                            if firstBlockError == nil { firstBlockError = errMsg }
                            continue
                        }
                        prevExited = verifier.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime)
                    } else {
                        if !lockInfo.active {
                            let errMsg = "原活跃配置（\(profileName)）缺少旧后台进程号，空锁无法证明已退出，已阻塞并保留备份"
                            store.journal.profiles[idx].phase = "blocked_unverified"
                            store.journal.profiles[idx].unverifiedMissingPreviousIdentity = true
                            store.journal.profiles[idx].error = errMsg
                            hadUnrecoverableMissingIdentity = true
                            if firstBlockError == nil { firstBlockError = errMsg }
                            continue
                        }
                        prevExited = false
                    }
                } else if let prevPid = store.journal.profiles[idx].previousDaemonPid {
                    guard let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid) else {
                        let errMsg = "旧后台进程号无效（\(prevPid)），已阻塞并保留备份"
                        store.journal.profiles[idx].phase = "blocked_unverified"
                        store.journal.profiles[idx].error = errMsg
                        hadUnrecoverableMissingIdentity = true
                        if firstBlockError == nil { firstBlockError = errMsg }
                        continue
                    }
                    prevExited = verifier.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime)
                } else {
                    prevExited = true
                }
                if !lockInfo.active && prevExited {
                    // S3.72: A previously-active non-stopped profile that exited & released `runtime.lock` (e.g., `prepare_handoff`
                    // completed and exited before reply reached coordinator!) MUST enter `prepared_restart_pending` (NEVER dead-end `deferred`!)
                    // so subsequent recovery restores it on the verified OLD bundle!
                    if store.journal.profiles[idx].wasActiveBeforeHandoff {
                        let errMsg = "原活跃配置（\(profileName)）在换包前中止时已退出放锁，待恢复旧后台"
                        store.journal.profiles[idx].phase = "prepared_restart_pending"
                        store.journal.profiles[idx].previousDaemonPid = nil
                        store.journal.profiles[idx].previousDaemonCreateTime = nil
                        store.journal.profiles[idx].drainingRequestSent = false
                        store.journal.profiles[idx].prepareRequestSent = nil
                        store.journal.profiles[idx].error = errMsg
                        hadPreparedRestartPending = true
                        if firstBlockError == nil { firstBlockError = errMsg }
                    } else {
                        store.journal.profiles[idx].phase = "deferred"
                        store.journal.profiles[idx].drainingRequestSent = false
                        store.journal.profiles[idx].prepareRequestSent = nil
                        store.journal.profiles[idx].error = nil
                    }
                    continue
                }
                // S3.63 / S3.71: Reply to `cancel_draining` may have been lost AFTER the Daemon already transitioned back to active!
                // Never treat exception as success — keep overall result `blocked_unverified`, while marking this sibling
                // `"cancel_draining_pending"` (preserving its original `(previousDaemonPid, previousDaemonCreateTime)`)
                // so subsequent recovery can strictly re-verify identity, real ledger `desiredState`, and live IPC!
                let errMsg = "无法确认取消旧后台排空结果（\(profileName)），已记录待核验并阻塞以保留备份"
                store.journal.profiles[idx].phase = "cancel_draining_pending"
                store.journal.profiles[idx].error = errMsg
                hadCancelPending = true
                if firstBlockError == nil { firstBlockError = errMsg }
            }
        }

        // S3.113: Prepare `preSwapPartialPreparedAbort` & all recovered active roles BEFORE entering Pass 2's async
        // stop-verification loop so ANY intermediate disk persistence (e.g., D blocks while waiting on E!) ALREADY
        // contains `preSwapPartialPreparedAbort = true` and `restored_active` for B!
        @MainActor
        func preparePreSwapRecoveryMetadataIfSafe() {
            guard !hasUnrecordedLaunch && !hadUnrecoverableMissingIdentity && !hadMissingIdentityLedgerReadError else { return }
            for restoredIdx in cancelledSuccessfullyIndices where store.journal.profiles[restoredIdx].phase != "stop_preempted" {
                if store.journal.profiles[restoredIdx].phase != "prepared_restart_pending"
                    && store.journal.profiles[restoredIdx].phase != "cancel_draining_pending"
                    && store.journal.profiles[restoredIdx].phase != "blocked_unverified"
                {
                    store.journal.profiles[restoredIdx].phase = "restored_active"
                }
            }
            for idx in store.journal.profiles.indices where store.journal.profiles[idx].wasActiveBeforeHandoff {
                if store.journal.profiles[idx].phase == "deferred" {
                    store.journal.profiles[idx].phase = "restored_active"
                }
            }
            let hasRecoverablePreSwapRole = hadPreparedProfile
                || hadCancelPending
                || hadPreparedRestartPending
                || store.journal.profiles.contains(where: { $0.wasActiveBeforeHandoff && $0.phase != "stop_preempted" })
            if hasRecoverablePreSwapRole {
                store.journal.preSwapPartialPreparedAbort = true
            }
        }
        preparePreSwapRecoveryMetadataIfSafe()

        // Pass 2 & 3 (`S3.35`/`S3.36`/`S3.96`/`S3.113`): Verify ALL `stop_preempted` profiles AND converge across post-wait ledger re-reads!
        var converged = false
        for _ in 0..<maxConvergenceRounds {
            if let err = refreshAllStopIntentsStrict(store: store, verifier: verifier, preserveProfileRolesOnReadError: true) {
                if firstBlockError == nil { firstBlockError = err }
            }
            let beforeSnap = snapshotStopState(store)
            for idx in store.journal.profiles.indices where store.journal.profiles[idx].phase == "stop_preempted" {
                if let err = await verifyProfileStoppedAndUnlocked(
                    store: store,
                    verifier: verifier,
                    idx: idx,
                    includePreviousDaemon: true,
                    requireCleanupComplete: true,
                    persistBlockImmediately: false
                ) {
                    if firstBlockError == nil { firstBlockError = err }
                    // Persist WITH pre-prepared roles & `preSwapPartialPreparedAbort = true` BEFORE moving on to wait on next sibling!
                    preparePreSwapRecoveryMetadataIfSafe()
                    store.persistTerminalBestEffort(phase: "blocked_unverified", error: firstBlockError ?? err)
                }
            }
            if firstBlockError != nil {
                break
            }
            if let err = refreshAllStopIntentsStrict(store: store, verifier: verifier, preserveProfileRolesOnReadError: true) {
                firstBlockError = err
                break
            }
            if snapshotStopState(store) == beforeSnap {
                converged = true
                break
            }
        }
        if firstBlockError == nil && !converged {
            firstBlockError = "中止核验期间停止状态持续变化未能收敛，已阻塞并保留备份"
        }

        if let blockErr = firstBlockError {
            if hadMissingIdentityLedgerReadError
                && cancelledSuccessfullyIndices.isEmpty
                && !hadPreparedProfile
                && !hadCancelPending
                && !hadPreparedRestartPending
                && !hadUnrecoverableMissingIdentity
            {
                // S3.148: Preserve on-disk pre-swap role & phase without pinning missing-identity flag on transient ledger error!
                return PreSwapAbortResult(safeToCleanupAndFinalize: false, finalPhase: "blocked_unverified", errorMessage: blockErr)
            }
            preparePreSwapRecoveryMetadataIfSafe()
            store.persistTerminalBestEffort(phase: "blocked_unverified", error: blockErr)
            return PreSwapAbortResult(safeToCleanupAndFinalize: false, finalPhase: "blocked_unverified", errorMessage: blockErr)
        }

        // S3.125: Strictly SYNCHRONOUS (zero `await`!) post-wait re-verification of EVERY originally-active non-stopped
        // profile RIGHT BEFORE writing terminal `deferred`/`cancelled` & clearing `preSwapPartialPreparedAbort`!
        // Catches any sibling B that crashed & released `runtime.lock` (or lost lock to a foreign owner) during later
        // `await cancelDraining(A)` or `stop_preempted` waits so B is NEVER silently abandoned without recovery!
        var syncPostWaitError: String?
        for idx in store.journal.profiles.indices where store.journal.profiles[idx].wasActiveBeforeHandoff {
            if store.journal.profiles[idx].phase == "stop_preempted" { continue }
            let dir = store.journal.profiles[idx].profileDir
            let profileName = URL(fileURLWithPath: dir).lastPathComponent
            if let inspectLedger = verifier.inspectProfileLedger {
                do {
                    let syncLedger = try inspectLedger(dir)
                    if syncLedger.commandSeq > store.journal.profiles[idx].initialCommandSeq {
                        store.journal.profiles[idx].initialCommandSeq = syncLedger.commandSeq
                    }
                    if syncLedger.isStopDesired {
                        store.journal.profiles[idx].phase = "stop_preempted"
                        store.journal.profiles[idx].drainingRequestSent = false
                        store.journal.profiles[idx].prepareRequestSent = nil
                        store.journal.stopIntent = true
                        if syncPostWaitError == nil {
                            syncPostWaitError = "中止终态落盘前检测到配置收到停止指令（\(profileName)），已阻止提前清理"
                        }
                        continue
                    }
                    if syncLedger.desiredState == "draining" || syncLedger.hasPendingCleanupOrUnverifiedTargets {
                        let msg = "中止终态落盘前检测到配置仍处于排空或未核实清场（\(profileName)），已保留待核验职责"
                        store.journal.profiles[idx].phase = "cancel_draining_pending"
                        store.journal.profiles[idx].error = msg
                        hadCancelPending = true
                        if syncPostWaitError == nil { syncPostWaitError = msg }
                        continue
                    }
                } catch {
                    let msg = "中止终态落盘前无法同步复核配置账本（\(profileName)）：\(CoreError.wrap(error).message)"
                    store.journal.profiles[idx].phase = "cancel_draining_pending"
                    store.journal.profiles[idx].error = msg
                    hadCancelPending = true
                    if syncPostWaitError == nil { syncPostWaitError = msg }
                    continue
                }
            }
            let syncLock: RecoveryLockInspection
            do {
                syncLock = try verifier.inspectRuntimeLock(dir)
            } catch {
                let msg = "中止终态落盘前无法同步复核运行锁（\(profileName)）：\(CoreError.wrap(error).message)"
                store.journal.profiles[idx].phase = "cancel_draining_pending"
                store.journal.profiles[idx].error = msg
                hadCancelPending = true
                if syncPostWaitError == nil { syncPostWaitError = msg }
                continue
            }
            if !syncLock.active {
                if let prevPid = store.journal.profiles[idx].previousDaemonPid,
                   let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid)
                {
                    if verifier.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime) {
                        let msg = "原活跃配置（\(profileName)）在后续等待期间已退出放锁，待恢复旧后台"
                        store.journal.profiles[idx].phase = "prepared_restart_pending"
                        store.journal.profiles[idx].previousDaemonPid = nil
                        store.journal.profiles[idx].previousDaemonCreateTime = nil
                        store.journal.profiles[idx].drainingRequestSent = false
                        store.journal.profiles[idx].prepareRequestSent = nil
                        store.journal.profiles[idx].error = msg
                        hadPreparedRestartPending = true
                        if syncPostWaitError == nil { syncPostWaitError = msg }
                    } else if normalizedCreateTime(store.journal.profiles[idx].previousDaemonCreateTime) != nil {
                        // S3.133: Known original `(previousDaemonPid, previousDaemonCreateTime)` released lock but exit
                        // probe is transiently `false` -> keep original identity, keep healthy sibling A's `restored_active`,
                        // and keep `preSwapPartialPreparedAbort = true` so next retry restores ONLY B once exit is verified!
                        let msg = "中止终态落盘前发现原活跃配置刚放锁但尚未证实退出（\(profileName)），已保留原身份与换包前恢复职责"
                        if store.journal.profiles[idx].phase != "restored_active" {
                            store.journal.profiles[idx].phase = "cancel_draining_pending"
                        }
                        store.journal.profiles[idx].error = msg
                        hadCancelPending = true
                        if syncPostWaitError == nil { syncPostWaitError = msg }
                    } else {
                        let msg = "中止终态落盘前发现原活跃配置运行锁释放且缺少创建时间无法证实退出（\(profileName)），已阻塞并保留备份"
                        store.journal.profiles[idx].phase = "blocked_unverified"
                        store.journal.profiles[idx].error = msg
                        hadUnrecoverableMissingIdentity = true
                        if syncPostWaitError == nil { syncPostWaitError = msg }
                    }
                } else {
                    let msg = "中止终态落盘前发现原活跃配置运行锁释放且缺少旧后台进程号（\(profileName)），已阻塞并保留备份"
                    store.journal.profiles[idx].phase = "blocked_unverified"
                    if store.journal.profiles[idx].previousDaemonPid == nil {
                        store.journal.profiles[idx].unverifiedMissingPreviousIdentity = true
                    }
                    store.journal.profiles[idx].error = msg
                    hadUnrecoverableMissingIdentity = true
                    if syncPostWaitError == nil { syncPostWaitError = msg }
                }
                continue
            }
            if !matchesRecordedIdentity(
                lock: syncLock,
                pid: store.journal.profiles[idx].previousDaemonPid,
                createTime: store.journal.profiles[idx].previousDaemonCreateTime
            ) {
                if let prevPid = store.journal.profiles[idx].previousDaemonPid,
                   UpdateHandoffJournal.isValidProcessID(prevPid),
                   normalizedCreateTime(store.journal.profiles[idx].previousDaemonCreateTime) != nil
                {
                    // S3.133: Known original identity temporarily replaced by foreign owner Q -> NEVER cancel/terminate Q,
                    // preserve B's original identity, healthy A's `restored_active`, and `preSwapPartialPreparedAbort = true`!
                    let msg = "中止终态落盘前发现原活跃配置运行锁暂由异主占用（\(profileName)），已保留原身份与换包前恢复职责并阻止清理"
                    if store.journal.profiles[idx].phase != "restored_active" {
                        store.journal.profiles[idx].phase = "cancel_draining_pending"
                    }
                    store.journal.profiles[idx].error = msg
                    hadCancelPending = true
                    if syncPostWaitError == nil { syncPostWaitError = msg }
                } else {
                    let msg = "中止终态落盘前发现原活跃配置缺少有效原身份且运行锁不匹配（\(profileName)），已阻塞并保留备份"
                    store.journal.profiles[idx].phase = "blocked_unverified"
                    if store.journal.profiles[idx].previousDaemonPid == nil {
                        store.journal.profiles[idx].unverifiedMissingPreviousIdentity = true
                    }
                    store.journal.profiles[idx].error = msg
                    hadUnrecoverableMissingIdentity = true
                    if syncPostWaitError == nil { syncPostWaitError = msg }
                }
                continue
            }
        }
        if let blockErr = syncPostWaitError {
            preparePreSwapRecoveryMetadataIfSafe()
            if hadUnrecoverableMissingIdentity {
                store.journal.preSwapPartialPreparedAbort = nil
            }
            store.persistTerminalBestEffort(phase: "blocked_unverified", error: blockErr)
            return PreSwapAbortResult(safeToCleanupAndFinalize: false, finalPhase: "blocked_unverified", errorMessage: blockErr)
        }

        let activeProfiles = store.journal.profiles.filter(\.wasActiveBeforeHandoff)
        let allActiveStopped = !activeProfiles.isEmpty && activeProfiles.allSatisfy { $0.phase == "stop_preempted" }
        let finalPhase = (requestedTerminalPhase == "stop_preempted" || (store.journal.stopIntent && allActiveStopped))
            ? "stop_preempted"
            : requestedTerminalPhase
        // S3.82 HARD INVARIANT: ONLY a successfully persisted REAL terminal phase may return `safeToCleanupAndFinalize: true`!
        // If `finalPhase` is non-terminal (e.g. caller passed `"blocked_unverified"`), preserve staged artifacts AND set
        // `preSwapPartialPreparedAbort = true` whenever non-stopped originally-active profiles remain so retry never deadlocks!
        if !UpdateHandoffJournal.terminalOverallPhases.contains(finalPhase) {
            preparePreSwapRecoveryMetadataIfSafe()
            store.persistTerminalBestEffort(phase: finalPhase, error: reason)
            return PreSwapAbortResult(safeToCleanupAndFinalize: false, finalPhase: finalPhase, errorMessage: reason)
        }
        do {
            try store.transition(phase: finalPhase, error: reason) { journal in
                journal.preSwapPartialPreparedAbort = nil
            }
        } catch {
            return PreSwapAbortResult(
                safeToCleanupAndFinalize: false,
                finalPhase: "blocked_unverified",
                errorMessage: CoreError.wrap(error).message
            )
        }
        return PreSwapAbortResult(safeToCleanupAndFinalize: true, finalPhase: finalPhase, errorMessage: reason)
    }

    /// Pre-swap gate for live updates (`S3.18` / `S3.23` / `S3.24` / `S3.25` / `S3.36`):
    /// Converges across async lock/stop waits and finishes with an install-wide registry, lock & ledger sweep!
    public static func verifyReadyToSwapBeforeBundleReplace(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        preparedIndices: [Int]
    ) async -> String? {
        if let unrecorded = normalizeAndFindUnrecordedPendingLaunchError(in: &store.journal) {
            store.journal.profiles[unrecorded.index].phase = "blocked_unverified"
            store.journal.profiles[unrecorded.index].error = unrecorded.message
            store.persistTerminalBestEffort(phase: "blocked_unverified", error: unrecorded.message)
            return unrecorded.message
        }
        switch normalizeMissingOriginalIdentityIfNotStopped(
            in: &store.journal,
            inspectProfileLedger: verifier.inspectProfileLedger
        ) {
        case .fixedMissingIdentity(_, let msg):
            store.persistTerminalBestEffort(phase: "blocked_unverified", error: msg)
            return msg
        case .ledgerReadFailed(_, let msg):
            return msg
        case nil:
            break
        }
        for _ in 0..<maxConvergenceRounds {
            if let err = refreshAllStopIntentsStrict(store: store, verifier: verifier) {
                return err
            }
            let beforeSnap = snapshotStopState(store)

            let effectivePrepared = preparedIndices.filter { idx in
                idx >= 0 && idx < store.journal.profiles.count && store.journal.profiles[idx].phase == "prepared"
            }

            // 1. Wait until EVERY prepared profile strictly reports `!inspectRuntimeLock().active` (ZERO `try?`!).
            let releaseDeadline = Date().addingTimeInterval(max(0.02, verifier.lockReleaseTimeoutSeconds))
            while true {
                var allReleased = true
                var firstError: (Int, Error)?
                for idx in effectivePrepared {
                    let dir = store.journal.profiles[idx].profileDir
                    do {
                        if try verifier.inspectRuntimeLock(dir).active {
                            allReleased = false
                            break
                        }
                    } catch {
                        allReleased = false
                        firstError = (idx, error)
                        break
                    }
                }
                if allReleased { break }
                if Date() >= releaseDeadline {
                    if let (errIdx, err) = firstError {
                        let errMsg = "读取运行锁失败，已阻塞换包：\(CoreError.wrap(err).message)"
                        store.journal.profiles[errIdx].phase = "blocked_unverified"
                        store.journal.profiles[errIdx].error = errMsg
                        store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                        return errMsg
                    }
                    for idx in effectivePrepared {
                        let dir = store.journal.profiles[idx].profileDir
                        let stillActive = (try? verifier.inspectRuntimeLock(dir).active) ?? true
                        if stillActive {
                            store.journal.profiles[idx].phase = "blocked_unverified"
                            store.journal.profiles[idx].error = "旧后台未释放 runtime.lock"
                        }
                    }
                    let errMsg = "旧后台未在期限内释放运行锁，已阻塞更新以防止双写"
                    store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                    return errMsg
                }
                try? await Task.sleep(nanoseconds: verifier.pollIntervalNanoseconds)
            }

            // 2. Strictly verify EVERY `stop_preempted` profile (with convergence!).
            if let err = await verifyStopPreemptedBeforeFinalizeOrCleanup(
                store: store,
                verifier: verifier,
                includePreviousDaemon: true
            ) {
                return err
            }

            // 3. Final install-wide sweep (`S3.25`): catches any profile (e.g., B reconnecting via GUI, or newly registered)
            //    that acquired `runtime.lock` or changed ledger while waiting on A!
            var knownByNorm = [String: Int]()
            var allPaths: [String] = []
            for idx in store.journal.profiles.indices {
                let dir = store.journal.profiles[idx].profileDir
                let norm = normalizedPath(dir)
                if knownByNorm[norm] == nil {
                    knownByNorm[norm] = idx
                    allPaths.append(dir)
                }
            }
            if let listProfiles = verifier.listRegisteredProfilesStrict {
                let reg = listProfiles()
                guard reg.ok else {
                    let errMsg = reg.error ?? "换包前无法核实安装配置登记表，已阻塞换包"
                    store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                    return errMsg
                }
                for rawDir in reg.profiles {
                    let norm = normalizedPath(rawDir)
                    if knownByNorm[norm] == nil {
                        allPaths.append(rawDir)
                    }
                }
            }

            var needsAnotherPass = false
            for dir in allPaths {
                let norm = normalizedPath(dir)
                let profileName = URL(fileURLWithPath: dir).lastPathComponent
                let lockInfo: RecoveryLockInspection
                do {
                    lockInfo = try verifier.inspectRuntimeLock(dir)
                } catch {
                    let errMsg = "换包前最终复核运行锁失败（\(profileName)）：\(CoreError.wrap(error).message)"
                    if let idx = knownByNorm[norm] {
                        store.journal.profiles[idx].phase = "blocked_unverified"
                        store.journal.profiles[idx].error = errMsg
                    }
                    store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                    return errMsg
                }
                if lockInfo.active {
                    let errMsg = "换包前检测到配置重新持有运行锁（\(profileName)），已阻塞换包以防止依赖旧包"
                    if let idx = knownByNorm[norm] {
                        store.journal.profiles[idx].phase = "blocked_unverified"
                        store.journal.profiles[idx].error = errMsg
                    }
                    store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                    return errMsg
                }
                // S3.100 / S3.103: Strictly read `<profileDir>/cleanup-spawn.json` (read-only, ZERO nested `cleanup-spawn.lock`!)
                if let cleanupErr = checkProfileIndependentCleanupRecordReadOnly(
                    profileDir: dir,
                    isProcessExitedVerified: verifier.isProcessExitedVerified,
                    context: "换包前最终复核"
                ) {
                    if let idx = knownByNorm[norm] {
                        store.journal.profiles[idx].phase = "blocked_unverified"
                        store.journal.profiles[idx].error = cleanupErr
                    }
                    store.persistTerminalBestEffort(phase: "blocked_unverified", error: cleanupErr)
                    return cleanupErr
                }
                if let inspectLedger = verifier.inspectProfileLedger {
                    let ledger: RecoveryProfileLedgerState
                    do {
                        ledger = try inspectLedger(dir)
                    } catch {
                        let errMsg = "换包前最终复核账本失败（\(profileName)）：\(CoreError.wrap(error).message)"
                        if let idx = knownByNorm[norm] {
                            store.journal.profiles[idx].phase = "blocked_unverified"
                            store.journal.profiles[idx].error = errMsg
                        }
                        store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                        return errMsg
                    }
                    if ledger.hasPendingCleanupOrUnverifiedTargets {
                        let errMsg = "换包前最终复核发现未完成停止清场（\(profileName)），已阻塞换包并保留备份"
                        if let idx = knownByNorm[norm] {
                            store.journal.profiles[idx].phase = "blocked_unverified"
                            store.journal.profiles[idx].error = errMsg
                        }
                        store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                        return errMsg
                    }
                    let wasCoordinatedActive = knownByNorm[norm].map { store.journal.profiles[$0].wasActiveBeforeHandoff } ?? false
                    if !wasCoordinatedActive && ledger.hasPersistedActiveResidual {
                        let errMsg = "换包前最终复核发现未受控配置持久化活跃残留（\(profileName)），已阻塞换包"
                        if let idx = knownByNorm[norm] {
                            store.journal.profiles[idx].phase = "blocked_unverified"
                            store.journal.profiles[idx].error = errMsg
                        }
                        store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                        return errMsg
                    }
                    if ledger.isStopDesired, let idx = knownByNorm[norm], store.journal.profiles[idx].phase != "stop_preempted" {
                        store.journal.profiles[idx].phase = "stop_preempted"
                        store.journal.stopIntent = true
                        needsAnotherPass = true
                    }
                }
            }

            if !needsAnotherPass {
                if let err = refreshAllStopIntentsStrict(store: store, verifier: verifier) {
                    return err
                }
                if snapshotStopState(store) == beforeSnap {
                    return nil
                }
            }
        }

        let errMsg = "换包前停止状态持续变化未能收敛，已阻塞换包并保留备份"
        store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
        return errMsg
    }

    /// Pre-commit / pre-all-stop-preempted / pre-cleanup gate (`S3.18` / `S3.23` / `S3.24` / `S3.36` / `S3.44` / `S3.134` / `S3.136`):
    /// Rejects any PID-less pending launch first, then loops with bounded convergence re-reads so if B flips to
    /// `stopping` DURING A's async grace/termination wait, B is immediately discovered and verified BEFORE committing or deleting backup!
    public static func verifyStopPreemptedBeforeFinalizeOrCleanupDetailed(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        includePreviousDaemon: Bool = true,
        preserveProfileRolesOnReadError: Bool = false,
        preserveRetryableHandoffOnPendingCleanup: Bool = false
    ) async -> StopVerifyOutcome? {
        if let unrecorded = normalizeAndFindUnrecordedPendingLaunchError(in: &store.journal) {
            store.journal.profiles[unrecorded.index].phase = "blocked_unverified"
            store.journal.profiles[unrecorded.index].error = unrecorded.message
            store.persistTerminalBestEffort(phase: "blocked_unverified", error: unrecorded.message)
            return StopVerifyOutcome(error: unrecorded.message, retryableCleanupPending: false)
        }
        switch normalizeMissingOriginalIdentityIfNotStopped(
            in: &store.journal,
            inspectProfileLedger: verifier.inspectProfileLedger
        ) {
        case .fixedMissingIdentity(_, let msg):
            store.persistTerminalBestEffort(phase: "blocked_unverified", error: msg)
            return StopVerifyOutcome(error: msg, retryableCleanupPending: false)
        case .ledgerReadFailed(_, let msg):
            return StopVerifyOutcome(error: msg, retryableCleanupPending: false)
        case nil:
            break
        }
        for _ in 0..<maxConvergenceRounds {
            if let err = refreshAllStopIntentsStrict(
                store: store,
                verifier: verifier,
                preserveProfileRolesOnReadError: preserveProfileRolesOnReadError
            ) {
                return StopVerifyOutcome(error: err, retryableCleanupPending: false)
            }
            let beforeSnap = snapshotStopState(store)
            for idx in store.journal.profiles.indices where store.journal.profiles[idx].phase == "stop_preempted" {
                if let outcome = await verifyProfileStoppedAndUnlockedDetailed(
                    store: store,
                    verifier: verifier,
                    idx: idx,
                    includePreviousDaemon: includePreviousDaemon,
                    requireCleanupComplete: true,
                    preserveRetryableHandoffOnPendingCleanup: preserveRetryableHandoffOnPendingCleanup
                ) {
                    return outcome
                }
            }
            if let err = refreshAllStopIntentsStrict(
                store: store,
                verifier: verifier,
                preserveProfileRolesOnReadError: preserveProfileRolesOnReadError
            ) {
                return StopVerifyOutcome(error: err, retryableCleanupPending: false)
            }
            if snapshotStopState(store) == beforeSnap {
                return nil
            }
        }
        let errMsg = "最终提交前停止状态持续变化未能收敛，已阻塞提交并保留备份"
        store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
        return StopVerifyOutcome(error: errMsg, retryableCleanupPending: false)
    }

    public static func verifyStopPreemptedBeforeFinalizeOrCleanup(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        includePreviousDaemon: Bool = true,
        preserveProfileRolesOnReadError: Bool = false
    ) async -> String? {
        await verifyStopPreemptedBeforeFinalizeOrCleanupDetailed(
            store: store,
            verifier: verifier,
            includePreviousDaemon: includePreviousDaemon,
            preserveProfileRolesOnReadError: preserveProfileRolesOnReadError,
            preserveRetryableHandoffOnPendingCleanup: false
        )?.error
    }

    /// Detailed unified pre-rollback gate shared by live `executeRollback` AND crash-recovery `executeRecoveryRollback`
    /// (`S3.16` / `S3.18` / `S3.23` / `S3.24` / `S3.36` / `S3.44` / `S3.47` / `S3.136`).
    public static func verifyRollbackPreconditionsDetailed(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        includePreviousDaemonForNonPreempted: Bool = false,
        skipVerifiedRolledBackIndices: Set<Int> = [],
        adoptRollbackWaitIndices: Set<Int> = [],
        preserveRetryableHandoffOnPendingCleanup: Bool = false
    ) async -> StopVerifyOutcome? {
        if let unrecorded = normalizeAndFindUnrecordedPendingLaunchError(in: &store.journal) {
            store.journal.profiles[unrecorded.index].phase = "blocked_unverified"
            store.journal.profiles[unrecorded.index].error = unrecorded.message
            store.persistTerminalBestEffort(phase: "blocked_unverified", error: unrecorded.message)
            return StopVerifyOutcome(error: unrecorded.message, retryableCleanupPending: false)
        }
        switch normalizeMissingOriginalIdentityIfNotStopped(
            in: &store.journal,
            inspectProfileLedger: verifier.inspectProfileLedger
        ) {
        case .fixedMissingIdentity(_, let msg):
            store.persistTerminalBestEffort(phase: "blocked_unverified", error: msg)
            return StopVerifyOutcome(error: msg, retryableCleanupPending: false)
        case .ledgerReadFailed(_, let msg):
            return StopVerifyOutcome(error: msg, retryableCleanupPending: false)
        case nil:
            break
        }
        for _ in 0..<maxConvergenceRounds {
            // S3.47 / S3.153: Re-enumerate install-wide profile registry so newly discovered or initially-idle profiles are ALWAYS covered!
            // When `preserveRetryableHandoffOnPendingCleanup` is true (e.g. `rolling_back` with healthy `rolled_back` A),
            // a transient registry read failure blocks WITHOUT overwriting on-disk retryable phase to `blocked_unverified`!
            if let listProfiles = verifier.listRegisteredProfilesStrict {
                let reg = listProfiles()
                guard reg.ok else {
                    let errMsg = reg.error ?? "回退换包前无法核实安装配置登记表，已阻塞回退"
                    if !preserveRetryableHandoffOnPendingCleanup {
                        store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                    }
                    return StopVerifyOutcome(error: errMsg, retryableCleanupPending: false)
                }
                var existingSet = Set(store.journal.profiles.map { normalizedPath($0.profileDir) })
                for rawDir in reg.profiles {
                    let norm = normalizedPath(rawDir)
                    guard !existingSet.contains(norm) else { continue }
                    existingSet.insert(norm)
                    store.journal.profiles.append(
                        UpdateHandoffProfileRecord(
                            profileDir: rawDir,
                            phase: "pending",
                            initialCommandSeq: 0,
                            wasActiveBeforeHandoff: false
                        )
                    )
                }
            }

            if let err = refreshAllStopIntentsStrict(store: store, verifier: verifier) {
                return StopVerifyOutcome(error: err, retryableCleanupPending: false)
            }
            let beforeSnap = snapshotStopState(store)

            for idx in store.journal.profiles.indices {
                let isPreempted = store.journal.profiles[idx].phase == "stop_preempted"
                if !isPreempted && (adoptRollbackWaitIndices.contains(idx) || skipVerifiedRolledBackIndices.contains(idx)) {
                    continue
                }
                if !isPreempted
                    && store.journal.profiles[idx].wasActiveBeforeHandoff
                    && store.journal.profiles[idx].phase == "rolled_back"
                    && store.journal.profiles[idx].candidateDaemonPid == nil
                {
                    continue
                }

                if isPreempted {
                    // S3.47 / S3.136: Verify EVERY `stop_preempted` profile (active OR originally idle!) exited, unlocked, & finished cleanup!
                    if let outcome = await verifyProfileStoppedAndUnlockedDetailed(
                        store: store,
                        verifier: verifier,
                        idx: idx,
                        includePreviousDaemon: true,
                        markRollingBackIfNotPreempted: false,
                        requireCleanupComplete: true,
                        preserveRetryableHandoffOnPendingCleanup: preserveRetryableHandoffOnPendingCleanup
                    ) {
                        return outcome
                    }
                } else if store.journal.profiles[idx].wasActiveBeforeHandoff {
                    if let outcome = await verifyProfileStoppedAndUnlockedDetailed(
                        store: store,
                        verifier: verifier,
                        idx: idx,
                        includePreviousDaemon: includePreviousDaemonForNonPreempted,
                        markRollingBackIfNotPreempted: true,
                        requireCleanupComplete: false,
                        preserveRetryableHandoffOnPendingCleanup: false
                    ) {
                        return outcome
                    }
                } else {
                    // Initially-idle (or newly discovered) non-stopped profile: MUST NOT hold `runtime.lock` or have pending cleanup!
                    let dir = store.journal.profiles[idx].profileDir
                    let profileName = URL(fileURLWithPath: dir).lastPathComponent
                    let lockInfo: RecoveryLockInspection
                    do {
                        lockInfo = try verifier.inspectRuntimeLock(dir)
                    } catch {
                        let errMsg = "回退换包前核实空闲配置运行锁失败（\(profileName)）：\(CoreError.wrap(error).message)"
                        store.journal.profiles[idx].phase = "blocked_unverified"
                        store.journal.profiles[idx].error = errMsg
                        store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                        return StopVerifyOutcome(error: errMsg, retryableCleanupPending: false)
                    }
                    if lockInfo.active {
                        let errMsg = "回退换包前检测到空闲配置持有运行锁（\(profileName)），已阻塞回退并保留备份"
                        store.journal.profiles[idx].phase = "blocked_unverified"
                        store.journal.profiles[idx].error = errMsg
                        store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                        return StopVerifyOutcome(error: errMsg, retryableCleanupPending: false)
                    }
                }
            }

            if let err = refreshAllStopIntentsStrict(store: store, verifier: verifier) {
                return StopVerifyOutcome(error: err, retryableCleanupPending: false)
            }
            // Also confirm no newly registered profile appeared mid-wait and no profile's stop/commandSeq changed!
            var registryChanged = false
            if let listProfiles = verifier.listRegisteredProfilesStrict {
                let regAfter = listProfiles()
                guard regAfter.ok else {
                    let errMsg = regAfter.error ?? "回退换包前复核安装配置登记表失败，已阻塞回退"
                    if !preserveRetryableHandoffOnPendingCleanup {
                        store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                    }
                    return StopVerifyOutcome(error: errMsg, retryableCleanupPending: false)
                }
                let knownSet = Set(store.journal.profiles.map { normalizedPath($0.profileDir) })
                if regAfter.profiles.contains(where: { !knownSet.contains(normalizedPath($0)) }) {
                    registryChanged = true
                }
            }
            if !registryChanged && snapshotStopState(store) == beforeSnap {
                // Final synchronous lock check on ALL non-skipped profiles right before returning `nil`!
                var lockRecheckChanged = false
                for idx in store.journal.profiles.indices {
                    let isPreempted = store.journal.profiles[idx].phase == "stop_preempted"
                    if !isPreempted && (adoptRollbackWaitIndices.contains(idx) || skipVerifiedRolledBackIndices.contains(idx)) {
                        continue
                    }
                    if !isPreempted
                        && store.journal.profiles[idx].wasActiveBeforeHandoff
                        && store.journal.profiles[idx].phase == "rolled_back"
                        && store.journal.profiles[idx].candidateDaemonPid == nil
                    {
                        continue
                    }
                    let dir = store.journal.profiles[idx].profileDir
                    let profileName = URL(fileURLWithPath: dir).lastPathComponent
                    do {
                        if try verifier.inspectRuntimeLock(dir).active {
                            lockRecheckChanged = true
                            break
                        }
                    } catch {
                        let errMsg = "回退换包前最终复核运行锁失败（\(profileName)）：\(CoreError.wrap(error).message)"
                        store.journal.profiles[idx].phase = "blocked_unverified"
                        store.journal.profiles[idx].error = errMsg
                        store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                        return StopVerifyOutcome(error: errMsg, retryableCleanupPending: false)
                    }
                    // S3.100 / S3.103: Strictly inspect `<profileDir>/cleanup-spawn.json` read-only across EVERY profile
                    // (both `rbSwapLock` and `rbStopLock`, ZERO nested `cleanup-spawn.lock`!) before reverse swap!
                    if let cleanupErr = checkProfileIndependentCleanupRecordReadOnly(
                        profileDir: dir,
                        isProcessExitedVerified: verifier.isProcessExitedVerified,
                        context: "回退换包前最终复核"
                    ) {
                        store.journal.profiles[idx].phase = "blocked_unverified"
                        store.journal.profiles[idx].error = cleanupErr
                        store.persistTerminalBestEffort(phase: "blocked_unverified", error: cleanupErr)
                        return StopVerifyOutcome(error: cleanupErr, retryableCleanupPending: false)
                    }
                }
                // Also inspect read-only `cleanup-spawn.json` on any skipped profiles (e.g. adopted rollback profiles)
                // so a corrupt/pending/live independent cleanup reservation in ANY profile blocks reverse swap (`S3.100`)!
                if !lockRecheckChanged {
                    for idx in store.journal.profiles.indices {
                        let dir = store.journal.profiles[idx].profileDir
                        if let cleanupErr = checkProfileIndependentCleanupRecordReadOnly(
                            profileDir: dir,
                            isProcessExitedVerified: verifier.isProcessExitedVerified,
                            context: "回退换包前最终复核"
                        ) {
                            store.journal.profiles[idx].phase = "blocked_unverified"
                            store.journal.profiles[idx].error = cleanupErr
                            store.persistTerminalBestEffort(phase: "blocked_unverified", error: cleanupErr)
                            return StopVerifyOutcome(error: cleanupErr, retryableCleanupPending: false)
                        }
                    }
                    return nil
                }
            }
        }
        let errMsg = "回退换包前停止或运行锁状态持续变化未能收敛，已阻塞回退并保留备份"
        store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
        return StopVerifyOutcome(error: errMsg, retryableCleanupPending: false)
    }

    public static func verifyRollbackPreconditions(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        includePreviousDaemonForNonPreempted: Bool = false,
        skipVerifiedRolledBackIndices: Set<Int> = [],
        adoptRollbackWaitIndices: Set<Int> = []
    ) async -> String? {
        await verifyRollbackPreconditionsDetailed(
            store: store,
            verifier: verifier,
            includePreviousDaemonForNonPreempted: includePreviousDaemonForNonPreempted,
            skipVerifiedRolledBackIndices: skipVerifiedRolledBackIndices,
            adoptRollbackWaitIndices: adoptRollbackWaitIndices,
            preserveRetryableHandoffOnPendingCleanup: false
        )?.error
    }

    /// Mid-rollback stop-preemption gate (`S3.18` / `S3.24` / `S3.146`): when a stop arrives AFTER rollback spawned
    /// the restored old Daemon, verifies that newly spawned old Daemon exits, releases `runtime.lock`, AND completes
    /// cleanup BEFORE cleanup or terminal write — while preserving `rolling_back` + already-healthy `rolled_back`
    /// siblings whenever the stopped profile positively exited & unlocked and only ledger cleanup (`partial_unknown`) remains!
    public static func verifyRollbackStoppedDaemonReleasedDetailed(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        idx: Int
    ) async -> StopVerifyOutcome? {
        await verifyProfileStoppedAndUnlockedDetailed(
            store: store,
            verifier: verifier,
            idx: idx,
            includePreviousDaemon: true,
            markRollingBackIfNotPreempted: false,
            requireCleanupComplete: true,
            persistBlockImmediately: true,
            preserveRetryableHandoffOnPendingCleanup: store.journal.phase == "rolling_back"
        )
    }

    public static func verifyRollbackStoppedDaemonReleased(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        idx: Int
    ) async -> String? {
        await verifyRollbackStoppedDaemonReleasedDetailed(
            store: store,
            verifier: verifier,
            idx: idx
        )?.error
    }

    /// Online post-swap candidate per-profile stop verification (`S3.146`): preserves `verifying_candidates` &
    /// already-`candidate_ready` siblings when the stopped profile positively exited & unlocked with only pending
    /// ledger cleanup (`partial_unknown`), while still failing closed `blocked_unverified` on unverified exit / foreign lock!
    public static func verifyOnlineCandidateStoppedDaemonReleased(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        idx: Int
    ) async -> StopVerifyOutcome? {
        await verifyProfileStoppedAndUnlockedDetailed(
            store: store,
            verifier: verifier,
            idx: idx,
            includePreviousDaemon: true,
            markRollingBackIfNotPreempted: false,
            requireCleanupComplete: true,
            persistBlockImmediately: true,
            preserveRetryableHandoffOnPendingCleanup: store.journal.phase == "verifying_candidates"
        )
    }

    /// Online post-swap final stop-intent verification (`S3.146`): shared across online candidate finalize,
    /// `settlePostSwapActiveCandidatesRelaunch`, and online rollback finalize so healthy active siblings are NEVER
    /// deadlocked by a stopped profile that positively exited & unlocked yet still needs `--cleanup-only`!
    public static func verifyOnlinePostSwapStopsBeforeFinalize(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier
    ) async -> StopVerifyOutcome? {
        await verifyStopPreemptedBeforeFinalizeOrCleanupDetailed(
            store: store,
            verifier: verifier,
            includePreviousDaemon: true,
            preserveProfileRolesOnReadError: false,
            preserveRetryableHandoffOnPendingCleanup: store.journal.phase == "verifying_candidates"
                || store.journal.phase == "rolling_back"
        )
    }

    /// Post-swap active-candidate relaunch settlement (`S3.49` / `S3.146`):
    /// At least one candidate Daemon is ALREADY running and healthy on the new `.app`!
    /// - NEVER writes terminal `committed` or deletes `previousBackupApp` BEFORE the new target GUI confirms boot!
    /// - NEVER blind-swaps `.app` back while active candidates are running!
    /// - Persists non-terminal `phase = "verifying_candidates"` + `pendingRelaunchSettlement = "candidate_active_relaunch"`,
    ///   launches the retry-only relaunch helper (`allowSwapRollbackOnOpenFailure = false`), and if launching fails
    ///   synchronously, retains the non-terminal journal & backup and returns `.blocked(...)` so the user can retry launching the new GUI!
    public static func settlePostSwapActiveCandidatesRelaunch(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        targetAppPath: String,
        onCandidateExitedBeforeLaunch: (@MainActor (_ exitedIdx: Int, _ reason: String) async throws -> Void)? = nil,
        launchRelaunch: @MainActor (_ targetAppPath: String) throws -> Void
    ) async -> BundleSettlementAction {
        if let outcome = await verifyOnlinePostSwapStopsBeforeFinalize(
            store: store,
            verifier: verifier
        ) {
            return .blocked(message: outcome.error)
        }
        // S3.98 / S3.122: Guard against all originally-active profiles flipping to `stop_preempted` during the final
        // async wait, and perform zero-`await` synchronous re-verification of EVERY non-stopped active candidate's live
        // ledger & exact lock owner RIGHT BEFORE writing `candidate_active_relaunch` or launching the relaunch helper!
        guard store.journal.profiles.contains(where: { $0.wasActiveBeforeHandoff && $0.phase != "stop_preempted" }) else {
            let errMsg = "最终提交前所有活跃配置均已转为停止，已阻止按活跃候选结算并保留恢复现场"
            store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
            return .blocked(message: errMsg)
        }
        if let syncFailure = verifyActiveProfilesSynchronouslyBeforeSettlement(
            store: store,
            verifier: verifier,
            expectCandidateIdentity: true
        ) {
            if let exitedIdx = syncFailure.exitedCandidateIndex {
                store.journal.profiles[exitedIdx].phase = "failed"
                store.journal.profiles[exitedIdx].error = syncFailure.error
                store.persistTerminalBestEffort(phase: "verifying_candidates", error: syncFailure.error)
                if let onExited = onCandidateExitedBeforeLaunch {
                    do {
                        try await onExited(exitedIdx, syncFailure.error)
                    } catch {
                        return .blocked(message: CoreError.wrap(error).message)
                    }
                }
                return .blocked(message: syncFailure.error)
            }
            store.persistTerminalBestEffort(phase: "blocked_unverified", error: syncFailure.error)
            return .blocked(message: syncFailure.error)
        }
        let pendingMsg = "新版后台已就绪，等待新版界面启动后完成提交与备份清理"
        do {
            try store.transition(phase: "verifying_candidates", error: pendingMsg) { journal in
                journal.pendingRelaunchSettlement = UpdateHandoffJournal.settlementCandidateActiveRelaunch
            }
        } catch {
            return .blocked(message: CoreError.wrap(error).message)
        }
        do {
            try launchRelaunch(targetAppPath)
        } catch {
            let launchErr = CoreError.wrap(error).message
            let retryMsg = "新版后台已就绪但无法自动重开新版界面，已保留新版与恢复点，请手动重新打开新版应用：\(launchErr)"
            try? store.transition(phase: "verifying_candidates", error: retryMsg) { journal in
                journal.pendingRelaunchSettlement = UpdateHandoffJournal.settlementCandidateActiveRelaunch
            }
            return .blocked(message: retryMsg)
        }
        return .relaunchMatchingGui(
            finalPhase: "verifying_candidates",
            targetAppPath: targetAppPath,
            message: pendingMsg
        )
    }

    /// Zero-`await` synchronous post-wait lock & ledger recheck across ALL non-stopped originally-active profiles
    /// (`S3.98`) used right before online candidate settlement (`settlePostSwapActiveCandidatesRelaunch`) or online
    /// rollback terminal commit (`AppUpdater.executeRollback`).
    /// Returns `nil` ONLY when EVERY non-stopped active profile still has `!isStopDesired`, `!hasPendingCleanupOrUnverifiedTargets`,
    /// `desiredState != "draining"`, `lock.active == true`, and exact recorded `(pid, createTime)` identity match!
    public static func verifyActiveProfilesSynchronouslyBeforeSettlement(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        expectCandidateIdentity: Bool
    ) -> (error: String, exitedCandidateIndex: Int?)? {
        for idx in store.journal.profiles.indices where store.journal.profiles[idx].wasActiveBeforeHandoff {
            if store.journal.profiles[idx].phase == "stop_preempted" { continue }
            let dir = store.journal.profiles[idx].profileDir
            let profileName = URL(fileURLWithPath: dir).lastPathComponent
            if let inspectLedger = verifier.inspectProfileLedger {
                let syncLedger: RecoveryProfileLedgerState
                do {
                    syncLedger = try inspectLedger(dir)
                } catch {
                    return ("最终结算前同步复核配置账本失败（\(profileName)）：\(CoreError.wrap(error).message)", nil)
                }
                if syncLedger.isStopDesired || syncLedger.hasPendingCleanupOrUnverifiedTargets {
                    return ("最终结算前检测到配置停止或未完成清场变化（\(profileName)），已阻止提前结算与清理", nil)
                }
                if syncLedger.desiredState == "draining" {
                    return ("最终结算前检测到配置账本仍处于排空态（\(profileName)），已阻止提前结算与清理", nil)
                }
            }
            let syncLock: RecoveryLockInspection
            do {
                syncLock = try verifier.inspectRuntimeLock(dir)
            } catch {
                return ("最终结算前同步复核运行锁失败（\(profileName)）：\(CoreError.wrap(error).message)", nil)
            }
            let expectedPid = expectCandidateIdentity
                ? store.journal.profiles[idx].candidateDaemonPid
                : store.journal.profiles[idx].previousDaemonPid
            let expectedCT = expectCandidateIdentity
                ? store.journal.profiles[idx].candidateDaemonCreateTime
                : store.journal.profiles[idx].previousDaemonCreateTime
            if !syncLock.active {
                if expectCandidateIdentity,
                   let pid = expectedPid,
                   let pid32 = UpdateHandoffJournal.checkedPid32(pid),
                   verifier.isProcessExitedVerified(pid32, expectedCT)
                {
                    return ("最终结算前同步复核发现已就绪候选后台已退出（\(profileName)）", idx)
                }
                return ("最终结算前同步复核发现目标后台运行锁已释放（\(profileName)），已阻止提前结算与清理", nil)
            }
            guard matchesRecordedIdentity(lock: syncLock, pid: expectedPid, createTime: expectedCT) else {
                return ("最终结算前同步复核发现运行锁归属异主（\(profileName)），已阻止提前结算与清理", nil)
            }
        }
        return nil
    }

    /// Post-swap all-`stop_preempted` settlement (`S3.27` / `S3.38`): decouples bundle settlement from Daemon revival!
    /// - When `launchRelaunch` is provided (production & `S3.38` path):
    ///   1. Verifies all profiles stopped/unlocked/cleaned (with convergence!).
    ///   2. Persists **non-terminal** `pendingRelaunchSettlement = "candidate_all_stopped"` keeping `previousBackupApp`
    ///      INTACT until the newly launched GUI boots & confirms startup!
    ///   3. If `launchRelaunch` fails synchronously, IMMEDIATELY runs `restorePreviousBundleOnLaunchFailure` (atomic
    ///      `RENAME_SWAP` back to OLD so still-running OLD GUI matches disk!), cleans failed candidate, persists terminal `stop_preempted`!
    /// Shared production IPC health-probe transport mapper (`S3.94`):
    /// - Returns `nil` when `ping` or `handoffStatus` throws/times out after socket connect (or returns a non-object
    ///   truncated frame) so `candidate_active_relaunch` / `previous_rollback_relaunch` treat it as retryable
    ///   (`relaunch_settlement_probe_retryable`) rather than fabricating `localReady == false` and killing a healthy Daemon!
    /// - Strictly preserves explicit `stopPreempted`, `desiredState == "corrupt"`, `localReady == false`, `localError`,
    ///   `isDraining`, and definitive endpoint reclaim failures whenever complete responses are received.
    public static func probeDaemonHealthOverIpc(
        fetchPing: @MainActor () async throws -> JSONValue,
        fetchHandoffStatus: @MainActor () async throws -> JSONValue
    ) async -> RecoveryCandidateHealth? {
        let ping: JSONValue
        let st: JSONValue
        do {
            ping = try await fetchPing()
            st = try await fetchHandoffStatus()
        } catch {
            return nil
        }
        guard ping.objectValue != nil, st.objectValue != nil else {
            return nil
        }
        let desired = st["desiredState"]?.stringValue ?? ""
        let isDraining = (st["draining"]?.boolValue == true) || (desired == "draining")
        let stopPreempted = desired == "stopping" || desired == "stopped_by_user" || desired == "logged_out" || desired == "revoked"
        let localErr = st["localError"]?.stringValue
        let localReady = ping["ok"]?.boolValue == true && st["localReady"]?.boolValue == true && desired != "corrupt"
        let lockHeld = st["runtimeLockHeld"]?.boolValue != false
        let dbReady = st["dbReady"]?.boolValue != false
        let hasLiveTerms = (st["hasLiveHerdrTerminals"]?.boolValue == true) || (st["endpoints"]?["hasLiveHerdrTerminals"]?.boolValue == true)
        let endpointsOk = (st["endpointsReclaimed"]?.boolValue != false) && (st["endpoints"]?["allReclaimed"]?.boolValue != false)
        let streamWrong = st["endpoints"]?["streamObserver"]?["listening"]?.boolValue == true && st["endpoints"]?["streamObserver"]?["reclaimed"]?.boolValue == false
        let hookWrong = st["endpoints"]?["hookServer"]?["listening"]?.boolValue == true && st["endpoints"]?["hookServer"]?["reclaimed"]?.boolValue == false
        return RecoveryCandidateHealth(
            localReady: localReady,
            runtimeLockHeld: lockHeld,
            dbReady: dbReady,
            stopPreempted: stopPreempted,
            isDraining: isDraining,
            localError: localErr,
            hasLiveHerdrTerminals: hasLiveTerms,
            endpointsReclaimed: endpointsOk,
            endpointReclaimFailedDefinitively: streamWrong || hookWrong
        )
    }

    /// Strict positive-proof bundle identity & manifest verifier for post-swap all-stopped synchronous launch-failure
    /// compensation (`S3.85` / `S3.92`): NEVER uses `try?` to skip an unreadable or missing target directory!
    /// Requires BOTH `targetPath` (positively read as `expectedCandidate`) AND `backupPath` (positively read as
    /// `expectedPrevious` with valid old executor manifest) BEFORE allowing atomic reverse `RENAME_SWAP`.
    public static func verifyAllStopCompensationBundles(
        targetPath: String,
        expectedCandidate: AppBundleIdentity,
        backupPath: String,
        expectedPrevious: AppBundleIdentity,
        fileExists: @MainActor (_ path: String) -> Bool = { FileManager.default.fileExists(atPath: $0) },
        readIdentity: @MainActor (_ path: String) throws -> AppBundleIdentity,
        verifyOldManifest: @MainActor (_ backupPath: String) throws -> Void
    ) throws {
        guard fileExists(targetPath) else {
            throw CoreError(kind: .unsupported, message: "重开助手失败补偿前目标应用目录不存在，已中止反向交换并保留现状")
        }
        let liveTargetId: AppBundleIdentity
        do {
            liveTargetId = try readIdentity(targetPath)
        } catch {
            throw CoreError(kind: .unsupported, message: "重开助手失败补偿前无法读取目标目录主包身份，已中止反向交换并保留两个目录：\(CoreError.wrap(error).message)")
        }
        guard liveTargetId == expectedCandidate else {
            throw CoreError(kind: .unsupported, message: "重开助手失败补偿前目标目录已变更为非本次候选版本，已中止反向交换并保留现状")
        }
        guard fileExists(backupPath) else {
            throw CoreError(kind: .unsupported, message: "重开助手失败补偿前旧版备份目录不存在，已中止反向交换")
        }
        try verifyOldManifest(backupPath)
        let liveBackupId: AppBundleIdentity
        do {
            liveBackupId = try readIdentity(backupPath)
        } catch {
            throw CoreError(kind: .unsupported, message: "重开助手失败补偿前无法读取旧版备份主包身份，已中止反向交换：\(CoreError.wrap(error).message)")
        }
        guard liveBackupId == expectedPrevious else {
            throw CoreError(kind: .unsupported, message: "重开助手失败补偿前旧版备份身份与记录不一致，已中止反向交换")
        }
    }

    /// Read-only inspection of `<profileDir>/cleanup-spawn.json` (`S3.93` / `S3.100` / `S3.103`):
    /// NEVER acquires `cleanup-spawn.lock` (safe to invoke inside `handoff.lock`!).
    /// Rejects corrupt/unreadable/contradictory records, PID-less pending reservations, and live cleanup PIDs.
    public static func checkProfileIndependentCleanupRecordReadOnly(
        profileDir: String,
        isProcessExitedVerified: @MainActor (_ pid: Int32, _ createTime: String?) -> Bool,
        context: String = "交换锁内"
    ) -> String? {
        let dirURL = URL(fileURLWithPath: profileDir)
        guard FileManager.default.fileExists(atPath: dirURL.path) else { return nil }
        let profileName = dirURL.lastPathComponent
        do {
            guard let liveCleanup = try ScopedCleanupRecord.readStrict(in: dirURL),
                  liveCleanup.hasActiveReservation
            else { return nil }
            if liveCleanup.pending && liveCleanup.pid == nil {
                return "\(context)发现未记录身份的独立仅清场预约（\(profileName)），已中止交换"
            }
            if let cPid = liveCleanup.pid {
                guard let cPid32 = UpdateHandoffJournal.checkedPid32(cPid),
                      isProcessExitedVerified(cPid32, normalizedCreateTime(liveCleanup.processCreateTime))
                else {
                    return "\(context)发现仍存活的独立仅清场子进程（PID \(cPid)，\(profileName)），已中止交换"
                }
            }
            return nil
        } catch {
            return "\(context)校验独立仅清场记录失败（\(profileName)）：\(CoreError.wrap(error).message)"
        }
    }

    /// Shared lock-free install-wide verification executed INSIDE an already-held `handoff.lock` (`S3.84` / `S3.93` / `S3.100`):
    /// NEVER acquires `handoff.lock` or `cleanup-spawn.lock` (reads `<profileDir>/cleanup-spawn.json` strictly read-only!).
    /// Re-enumerates `listRegisteredProfilesStrict`, verifies EVERY journaled & newly-registered profile's ledger,
    /// `runtime.lock`, and independent `<profileDir>/cleanup-spawn.json` reservation before ANY reverse `RENAME_SWAP`!
    public static func verifyInstallScopeInsideHandoffLockDetailed(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        requireAllProfilesStopped: Bool = false,
        verifiedRolledBackIndices: inout Set<Int>,
        adoptRollbackWaitIndices: inout Set<Int>
    ) -> (error: String, isRetryableRegistryError: Bool)? {
        if let listReg = verifier.listRegisteredProfilesStrict {
            let lockedRegistry = listReg()
            guard lockedRegistry.ok else {
                return (lockedRegistry.error ?? "交换锁内无法核实安装配置登记表，已中止反向交换", true)
            }
            var lockedKnownSet = Set(store.journal.profiles.map { normalizedPath($0.profileDir) })
            for rawDir in lockedRegistry.profiles {
                let norm = normalizedPath(rawDir)
                if lockedKnownSet.insert(norm).inserted {
                    store.journal.profiles.append(
                        UpdateHandoffProfileRecord(
                            profileDir: rawDir,
                            phase: "pending",
                            initialCommandSeq: 0,
                            wasActiveBeforeHandoff: false
                        )
                    )
                }
            }
        }
        if let nonRegErr = verifyInstallScopeProfilesInsideHandoffLock(
            store: store,
            verifier: verifier,
            requireAllProfilesStopped: requireAllProfilesStopped,
            verifiedRolledBackIndices: &verifiedRolledBackIndices,
            adoptRollbackWaitIndices: &adoptRollbackWaitIndices
        ) {
            return (nonRegErr, false)
        }
        return nil
    }

    public static func verifyInstallScopeInsideHandoffLock(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        requireAllProfilesStopped: Bool = false,
        verifiedRolledBackIndices: inout Set<Int>,
        adoptRollbackWaitIndices: inout Set<Int>
    ) -> String? {
        verifyInstallScopeInsideHandoffLockDetailed(
            store: store,
            verifier: verifier,
            requireAllProfilesStopped: requireAllProfilesStopped,
            verifiedRolledBackIndices: &verifiedRolledBackIndices,
            adoptRollbackWaitIndices: &adoptRollbackWaitIndices
        )?.error
    }

    private static func verifyInstallScopeProfilesInsideHandoffLock(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        requireAllProfilesStopped: Bool = false,
        verifiedRolledBackIndices: inout Set<Int>,
        adoptRollbackWaitIndices: inout Set<Int>
    ) -> String? {
        for idx in store.journal.profiles.indices {
            let dir = store.journal.profiles[idx].profileDir
            let profileName = URL(fileURLWithPath: dir).lastPathComponent
            var freshLedger: RecoveryProfileLedgerState? = nil
            if let inspectLedger = verifier.inspectProfileLedger {
                do {
                    freshLedger = try inspectLedger(dir)
                } catch {
                    return "交换锁内读取配置账本失败（\(profileName)），已中止反向交换"
                }
            }
            let freshLock: RecoveryLockInspection
            do {
                freshLock = try verifier.inspectRuntimeLock(dir)
            } catch {
                return "交换锁内读取配置运行锁失败（\(profileName)），已中止反向交换"
            }
            if let cleanupErr = checkProfileIndependentCleanupRecordReadOnly(
                profileDir: dir,
                isProcessExitedVerified: verifier.isProcessExitedVerified,
                context: "交换锁内"
            ) {
                return cleanupErr
            }
            if let freshLedger {
                if freshLedger.commandSeq > store.journal.profiles[idx].initialCommandSeq {
                    store.journal.profiles[idx].initialCommandSeq = freshLedger.commandSeq
                }
                if freshLedger.isStopDesired {
                    store.journal.profiles[idx].phase = "stop_preempted"
                    store.journal.stopIntent = true
                    adoptRollbackWaitIndices.remove(idx)
                    verifiedRolledBackIndices.remove(idx)
                    if freshLock.active || freshLedger.hasPendingCleanupOrUnverifiedTargets {
                        return "交换锁内检测到配置（\(profileName)）正处于停止清场或仍持锁，已中止反向交换"
                    }
                    if let candPid = store.journal.profiles[idx].candidateDaemonPid {
                        guard let candPid32 = UpdateHandoffJournal.checkedPid32(candPid),
                              verifier.isProcessExitedVerified(candPid32, store.journal.profiles[idx].candidateDaemonCreateTime)
                        else {
                            return "交换锁内候选进程（PID \(candPid)）尚未确认退出，已中止反向交换"
                        }
                    }
                    if let prevPid = store.journal.profiles[idx].previousDaemonPid {
                        guard let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid),
                              verifier.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime)
                        else {
                            return "交换锁内旧后台进程（PID \(prevPid)）尚未确认退出，已中止反向交换"
                        }
                    }
                    continue
                }
            }
            if requireAllProfilesStopped {
                if freshLock.active {
                    return "交换锁内检测到配置（\(profileName)）运行锁仍被占用，已中止反向交换"
                }
                if let freshLedger, freshLedger.hasPendingCleanupOrResidual {
                    return "交换锁内检测到配置（\(profileName)）存在未核实清场或活跃残留，已中止反向交换"
                }
                if let candPid = store.journal.profiles[idx].candidateDaemonPid {
                    guard let candPid32 = UpdateHandoffJournal.checkedPid32(candPid),
                          verifier.isProcessExitedVerified(candPid32, store.journal.profiles[idx].candidateDaemonCreateTime)
                    else {
                        return "交换锁内候选进程（PID \(candPid)）尚未确认退出，已中止反向交换"
                    }
                }
                if let prevPid = store.journal.profiles[idx].previousDaemonPid {
                    guard let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid),
                          verifier.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime)
                    else {
                        return "交换锁内旧后台进程（PID \(prevPid)）尚未确认退出，已中止反向交换"
                    }
                }
            } else if !store.journal.profiles[idx].wasActiveBeforeHandoff {
                if freshLock.active || (freshLedger?.hasPendingCleanupOrResidual == true) {
                    return "交换锁内检测到原空闲或新增配置（\(profileName)）存在活动锁或活跃残留，已中止反向交换"
                }
            } else {
                if freshLedger?.hasPendingCleanupOrUnverifiedTargets == true {
                    return "交换锁内检测到配置（\(profileName)）存在未核实停止清场，已中止反向交换"
                }
                if verifiedRolledBackIndices.contains(idx) {
                    guard matchesRecordedIdentity(
                        lock: freshLock,
                        pid: store.journal.profiles[idx].previousDaemonPid,
                        createTime: store.journal.profiles[idx].previousDaemonCreateTime
                    ) else {
                        return "交换锁内复核已回退配置（\(profileName)）运行锁归属变化，已中止恢复"
                    }
                } else if !adoptRollbackWaitIndices.contains(idx) {
                    if freshLock.active {
                        return "交换锁内检测到配置（\(profileName)）运行锁仍被占用，已中止反向交换"
                    }
                    if let candPid = store.journal.profiles[idx].candidateDaemonPid {
                        guard let candPid32 = UpdateHandoffJournal.checkedPid32(candPid),
                              verifier.isProcessExitedVerified(candPid32, store.journal.profiles[idx].candidateDaemonCreateTime)
                        else {
                            return "交换锁内候选进程（PID \(candPid)）尚未确认退出，已中止反向交换"
                        }
                    }
                    if let prevPid = store.journal.profiles[idx].previousDaemonPid {
                        guard let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid),
                              verifier.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime)
                        else {
                            return "交换锁内旧后台进程（PID \(prevPid)）尚未确认退出，已中止反向交换"
                        }
                    }
                }
            }
        }
        return nil
    }

    public static func settlePostSwapAllStopPreempted(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        targetAppPath: String,
        acquireHandoffLock: (@MainActor () async throws -> (@MainActor () -> Void))? = nil,
        launchRelaunch: (@MainActor (_ targetAppPath: String) throws -> Void)? = nil,
        verifyBeforeRestoreOnLaunchFailure: (@MainActor () throws -> Void)? = nil,
        restorePreviousBundleOnLaunchFailure: (@MainActor () throws -> Void)? = nil,
        cleanupArtifacts: @MainActor (_ removePreviousBackup: Bool) -> Void
    ) async -> BundleSettlementAction {
        if let outcome = await verifyOnlinePostSwapStopsBeforeFinalize(
            store: store,
            verifier: verifier
        ) {
            return .blocked(message: outcome.error)
        }

        if let launchRelaunch {
            // S3.38: Retain `previousBackupApp` & keep journal non-terminal until the NEW GUI boots and confirms launch!
            let pendingMsg = "应用已更新至新版本，后台已按停止指令保持停止，等待新界面启动确认"
            do {
                try store.transition(phase: "verifying_candidates", error: pendingMsg) { journal in
                    journal.stopIntent = true
                    journal.pendingRelaunchSettlement = UpdateHandoffJournal.settlementCandidateAllStopped
                }
            } catch {
                return .blocked(message: CoreError.wrap(error).message)
            }

            do {
                try launchRelaunch(targetAppPath)
            } catch {
                let launchErr = CoreError.wrap(error).message
                // S3.85 / S3.92 / S3.93: Synchronous helper creation/launch failure MUST hold `handoff.lock`, re-verify
                // the FULL install scope (registry, ALL runtime locks, ledgers & read-only `cleanup-spawn.json`) via shared
                // `verifyInstallScopeInsideHandoffLock`, AND positively verify live target+backup main-bundle identity &
                // previous manifest BEFORE calling `restore()` (`RENAME_SWAP`)!
                guard let restore = restorePreviousBundleOnLaunchFailure else {
                    let errMsg = "启动新版界面重开助手失败：\(launchErr)"
                    store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                    return .blocked(message: errMsg)
                }
                var releaseRestoreLock: (@MainActor () -> Void)? = nil
                if let acquireLock = acquireHandoffLock {
                    do {
                        releaseRestoreLock = try await acquireLock()
                    } catch let lockErr {
                        let errMsg = "启动新版界面失败且无法获取更新交接锁，已保留现状与两个目录：\(launchErr) / \(CoreError.wrap(lockErr).message)"
                        store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                        return .blocked(message: errMsg)
                    }
                }
                @MainActor
                func releaseRestoreLockIfHeld() {
                    if let release = releaseRestoreLock {
                        releaseRestoreLock = nil
                        release()
                    }
                }
                defer { releaseRestoreLockIfHeld() }

                if let blockErr = await verifyStopPreemptedBeforeFinalizeOrCleanup(
                    store: store,
                    verifier: verifier,
                    includePreviousDaemon: true
                ) {
                    return .blocked(message: blockErr)
                }
                var emptyVerified = Set<Int>()
                var emptyAdopt = Set<Int>()
                if let scopeErr = verifyInstallScopeInsideHandoffLock(
                    store: store,
                    verifier: verifier,
                    requireAllProfilesStopped: true,
                    verifiedRolledBackIndices: &emptyVerified,
                    adoptRollbackWaitIndices: &emptyAdopt
                ) {
                    store.persistTerminalBestEffort(phase: "blocked_unverified", error: scopeErr)
                    return .blocked(message: scopeErr)
                }
                if let verifyBeforeRestore = verifyBeforeRestoreOnLaunchFailure {
                    do {
                        try verifyBeforeRestore()
                    } catch let verifyErr {
                        let errMsg = "启动新版界面失败且交换前主包/旧备份复验未通过，已中止反向交换并保留两个目录：\(CoreError.wrap(verifyErr).message)"
                        store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                        return .blocked(message: errMsg)
                    }
                }
                do {
                    try restore()
                } catch let restoreErr {
                    let errMsg = "启动新版界面失败且无法原子恢复旧版应用：\(launchErr) / \(CoreError.wrap(restoreErr).message)"
                    store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                    return .blocked(message: errMsg)
                }
                let restoredMsg = "启动新版界面失败，已原子恢复旧版应用且保持后台停止：\(launchErr)"
                do {
                    try store.transition(phase: "stop_preempted", error: restoredMsg) { journal in
                        journal.previousVersionPath = targetAppPath
                        journal.pendingRelaunchSettlement = nil
                    }
                } catch {
                    return .blocked(message: CoreError.wrap(error).message)
                }
                releaseRestoreLockIfHeld()
                cleanupArtifacts(true)
                return .keepCurrentGui(finalPhase: "stop_preempted", message: restoredMsg)
            }
            return .relaunchMatchingGui(finalPhase: "verifying_candidates", targetAppPath: targetAppPath, message: pendingMsg)
        }

        let msg = "应用已更新至新版本，后台已按停止指令保持停止"
        do {
            try store.transition(phase: "stop_preempted", error: msg)
        } catch {
            return .blocked(message: CoreError.wrap(error).message)
        }
        cleanupArtifacts(true)
        return .relaunchMatchingGui(finalPhase: "stop_preempted", targetAppPath: targetAppPath, message: msg)
    }

    /// Rollback all-`stop_preempted` settlement (`S3.27` / `S3.38`): decouples bundle restoration from Daemon revival!
    /// Verifies every profile stopped/unlocked/cleaned (with convergence!), atomically restores previous `.app` BEFORE
    /// writing terminal `stop_preempted` and cleaning staged artifacts, keeping/relaunching matching GUI with ZERO Daemon revival!
    public static func settleRollbackAllStopPreempted(
        store: UpdateHandoffJournalStore,
        verifier: UpdateHandoffProcessVerifier,
        restoreBundle: Bool,
        relaunchRestoredGui: Bool,
        targetAppPath: String,
        verifyPreviousBundle: @MainActor () throws -> Void,
        restorePreviousBundle: @MainActor () throws -> Void,
        cleanupArtifacts: @MainActor (_ removePreviousBackup: Bool) -> Void
    ) async -> BundleSettlementAction {
        if let outcome = await verifyOnlinePostSwapStopsBeforeFinalize(
            store: store,
            verifier: verifier
        ) {
            return .blocked(message: outcome.error)
        }
        if restoreBundle {
            do {
                try verifyPreviousBundle()
            } catch {
                let errMsg = "回退旧版本完整性校验失败：\(CoreError.wrap(error).message)"
                store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                return .blocked(message: errMsg)
            }
            do {
                try restorePreviousBundle()
            } catch {
                let errMsg = "恢复旧版本应用失败：\(CoreError.wrap(error).message)"
                store.persistTerminalBestEffort(phase: "blocked_unverified", error: errMsg)
                return .blocked(message: errMsg)
            }
        }
        let msg = "回退前检测到停止后台指令，已恢复旧版本应用并禁止复活后台"
        do {
            try store.transition(phase: "stop_preempted", error: msg) { journal in
                journal.pendingRelaunchSettlement = nil
            }
        } catch {
            return .blocked(message: CoreError.wrap(error).message)
        }
        cleanupArtifacts(true)
        if relaunchRestoredGui && restoreBundle {
            return .relaunchMatchingGui(finalPhase: "stop_preempted", targetAppPath: targetAppPath, message: msg)
        }
        return .keepCurrentGui(finalPhase: "stop_preempted", message: msg)
    }
}

/// Production crash-recovery state machine for macOS `handoff-journal.json` (`S3.07`–`S3.40`, F03).
/// Shared directly between `AppUpdater` (`NexBotMac`) and `NexClientKitTests`.
@MainActor
public enum UpdateHandoffRecoveryCoordinator {
    private static func makeVerifier(from env: UpdateHandoffRecoveryEnvironment) -> UpdateHandoffProcessVerifier {
        UpdateHandoffProcessVerifier(
            lockReleaseTimeoutSeconds: env.lockReleaseTimeoutSeconds,
            cleanupGraceWindowSeconds: env.cleanupGraceWindowSeconds,
            pollIntervalNanoseconds: env.pollIntervalNanoseconds,
            inspectRuntimeLock: env.inspectRuntimeLock,
            isProcessExitedVerified: env.isProcessExitedVerified,
            terminateProcessVerified: env.terminateProcessVerified,
            inspectProfileLedger: env.inspectProfileLedger,
            listRegisteredProfilesStrict: env.listRegisteredProfilesStrict
        )
    }

    private static func normalizedPath(_ path: String) -> String {
        URL(fileURLWithPath: path).standardizedFileURL.path
    }

    /// Canonical filesystem path resolving symlinks (`S3.50`) so alias/symlink paths match cleanly while different copies NEVER match!
    private static func canonicalPath(_ path: String) -> String {
        URL(fileURLWithPath: path).resolvingSymlinksInPath().standardizedFileURL.path
    }

    private static func normalizedCreateTime(_ raw: String?) -> String? {
        HeadlessHandoffBootGate.normalizedCreateTime(raw)
    }

    private static func isHeadlessBootReservation(_ journal: UpdateHandoffJournal) -> Bool {
        if journal.effectiveKind == UpdateHandoffJournal.kindHeadlessBootReservation {
            return true
        }
        return journal.targetVersion == "headless-boot-unverified"
            && normalizedPath(journal.previousVersionPath) == normalizedPath(journal.authorizedCandidatePath)
            && journal.profiles.allSatisfy { !$0.wasActiveBeforeHandoff }
    }

    private static func isRetryableHandoffPhase(_ journal: UpdateHandoffJournal) -> Bool {
        journal.phase == "verifying_candidates"
            || journal.phase == "rolling_back"
            || journal.phase == "draining"
            || journal.phase == "swapping"
            || journal.phase == "inspecting"
            || journal.preSwapPartialPreparedAbort == true
    }

    /// Unified predicate for preserving an in-progress handoff/settlement phase when a stopped, unlocked profile's
    /// restricted cleanup is temporarily incomplete or failed pre-spawn (`S3.135` / `S3.136`).
    /// Covers flagless `draining`, `rolling_back`, `verifying_candidates`, `inspecting`, active `swapping`,
    /// `preSwapPartialPreparedAbort == true`, and any `pendingRelaunchSettlement != nil`, while still allowing
    /// an idle-only direct `swapping` journal (zero originally-active profiles, no settlement flag) to fail closed.
    private static func shouldPreserveHandoffPhaseOnPendingCleanup(_ journal: UpdateHandoffJournal) -> Bool {
        if journal.pendingRelaunchSettlement != nil || journal.preSwapPartialPreparedAbort == true {
            return true
        }
        switch journal.phase {
        case "draining", "verifying_candidates", "rolling_back", "inspecting":
            return true
        case "swapping":
            return journal.profiles.contains(where: \.wasActiveBeforeHandoff)
        default:
            return false
        }
    }

    private static func block(
        store: UpdateHandoffJournalStore,
        env: UpdateHandoffRecoveryEnvironment,
        message: String
    ) -> UpdateHandoffBootDecision {
        store.persistTerminalBestEffort(phase: "blocked_unverified", error: message)
        env.onStatusUpdate(message)
        return .blockLaunch(phase: "blocked_unverified", message: message)
    }

    /// Strict post-swap GUI settlement binding (`S3.50` / `S3.57` / `S3.58`):
    /// Ensures ONLY the real target installation bundle (canonical path + pinned running `AppBundleIdentity`) can finalize
    /// pending relaunch settlements or commit post-swap candidate updates & delete `previousBackupApp`!
    private static func verifyRunningGuiForCandidateSettlement(
        journal: UpdateHandoffJournal,
        env: UpdateHandoffRecoveryEnvironment,
        requireCandidateIdentity: Bool
    ) -> UpdateHandoffBootDecision? {
        if canonicalPath(env.currentAppBundlePath) != canonicalPath(journal.authorizedCandidatePath) {
            let msg = "当前运行的应用路径与待确认更新目标路径不一致（\(journal.handoffId)），已保留更新状态与备份"
            env.onStatusUpdate(msg)
            return .blockLaunch(phase: "relaunch_settlement_bundle_mismatch", message: msg)
        }
        if requireCandidateIdentity {
            guard let expectedCandId = journal.candidateAppIdentity else {
                let msg = "更新交接日志缺少候选主应用身份，禁止仅凭执行器摘要提交或清理备份（\(journal.handoffId)）"
                env.onStatusUpdate(msg)
                return .blockLaunch(phase: "blocked_unverified", message: msg)
            }
            guard let runningId = env.currentAppIdentity else {
                let msg = "无法核实当前运行应用的固定身份快照（\(journal.handoffId)），已保留更新状态与备份"
                env.onStatusUpdate(msg)
                return .blockLaunch(phase: "relaunch_settlement_identity_missing", message: msg)
            }
            guard runningId == expectedCandId else {
                let msg = "当前运行的应用版本身份与待确认新版目标不一致（\(journal.handoffId)），已保留更新状态与备份"
                env.onStatusUpdate(msg)
                return .blockLaunch(phase: "relaunch_settlement_bundle_mismatch", message: msg)
            }
        }
        return nil
    }

    /// Same-`reservationId` bidirectional cross-record reconciliation (`S3.70` / `S3.79`):
    /// - Direction 1: `handoff-journal.json` retained PID-less `cleanupDaemonLaunchPending = true` (`cleanupReservationId == R`)
    ///   while `<profileDir>/cleanup-spawn.json` holds real `(pid, createTime)` under the EXACT SAME `R` (either as its
    ///   active reservation OR preserved inside `archivedVerifiedExits` after a later generation B ran, `S3.79`)
    ///   -> copy `(pid, createTime)` into `handoff-journal.json` BEFORE `normalizeAndFindUnrecordedPendingLaunchError`.
    /// - Direction 2: `handoff-journal.json` succeeded in persisting real `(pid, createTime)` (`cleanupReservationId == R`)
    ///   while first file `<profileDir>/cleanup-spawn.json` failed its PID write and remained `pending: true, pid: nil` under `R`
    ///   -> under `<profileDir>/cleanup-spawn.lock`, repair `cleanup-spawn.json` with `(pid, createTime)` (preserving any archives!).
    private static func reconcileSameReservationCleanupRecords(
        store: UpdateHandoffJournalStore,
        env: UpdateHandoffRecoveryEnvironment
    ) async -> UpdateHandoffBootDecision? {
        for idx in store.journal.profiles.indices {
            let p = store.journal.profiles[idx]
            guard let resId = p.cleanupReservationId, !resId.isEmpty else { continue }
            let dirURL = URL(fileURLWithPath: p.profileDir)
            guard FileManager.default.fileExists(atPath: dirURL.path) else { continue }

            if p.cleanupDaemonPid == nil && p.cleanupDaemonLaunchPending == true {
                if let rec = try? ScopedCleanupRecord.readStrict(in: dirURL) {
                    var matchedPid: Int? = nil
                    var matchedCT: String? = nil
                    if rec.hasActiveReservation && rec.reservationId == resId, let activePid = rec.pid,
                       UpdateHandoffJournal.isValidProcessID(activePid)
                    {
                        matchedPid = activePid
                        matchedCT = normalizedCreateTime(rec.processCreateTime)
                    } else if let archived = rec.archivedVerifiedExits?.first(where: { $0.reservationId == resId }),
                              UpdateHandoffJournal.isValidProcessID(archived.pid)
                    {
                        matchedPid = archived.pid
                        matchedCT = normalizedCreateTime(archived.processCreateTime)
                    }
                    if let realPid = matchedPid {
                        store.journal.profiles[idx].cleanupDaemonPid = realPid
                        store.journal.profiles[idx].cleanupDaemonCreateTime = matchedCT
                        store.journal.profiles[idx].cleanupDaemonLaunchPending = false
                        do {
                            try store.persist()
                        } catch {
                            return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                        }
                    }
                }
            } else if let realPid = p.cleanupDaemonPid, UpdateHandoffJournal.isValidProcessID(realPid) {
                if let rec = try? ScopedCleanupRecord.readStrict(in: dirURL),
                   rec.hasActiveReservation,
                   rec.reservationId == resId,
                   rec.pending && rec.pid == nil
                {
                    let acquireLock: @MainActor (URL, TimeInterval) async throws -> (@MainActor () -> Void) = env.acquireProfileCleanupLock ?? { targetDir, timeout in
                        let handle = try await UpdateHandoffLockHandle.acquire(
                            baseDir: targetDir,
                            lockRelativePath: ScopedCleanupRecord.lockFilename,
                            timeoutSeconds: timeout
                        )
                        return { handle.release() }
                    }
                    if let releaseRepairLock = try? await acquireLock(dirURL, max(1.0, env.lockReleaseTimeoutSeconds)) {
                        defer { releaseRepairLock() }
                        if let freshRec = try? ScopedCleanupRecord.readStrict(in: dirURL),
                           freshRec.hasActiveReservation,
                           freshRec.reservationId == resId,
                           freshRec.pending && freshRec.pid == nil
                        {
                            try? ScopedCleanupRecord(
                                reservationId: resId,
                                pending: false,
                                pid: realPid,
                                processCreateTime: normalizedCreateTime(p.cleanupDaemonCreateTime),
                                error: freshRec.error,
                                activeReservation: true,
                                archivedVerifiedExits: freshRec.archivedVerifiedExits
                            ).writeAtomic(in: dirURL)
                        }
                    }
                }
            }
        }
        return nil
    }

    /// Independent pre-recovery verification of BOTH journal-recorded AND per-profile `<profileDir>/cleanup-spawn.json`
    /// restricted `--cleanup-only` children (`S3.54` / `S3.69` / `S3.70` / `S3.79` / `S3.80` / `S3.89` / `S3.95` / `S3.104`):
    /// - Step A: Verifies any `cleanupDaemonPid` recorded in `handoff-journal.json`, prunes ONLY its matching generation
    ///   (active OR archived) inside `<profileDir>/cleanup-spawn.lock` (NEVER deleting a newer active generation B!),
    ///   and clears ONLY the dedicated `cleanupDaemon*` fields in `handoff-journal.json`.
    /// - Step B (`S3.80`): UNCONDITIONALLY scans `<profileDir>/cleanup-spawn.json` across EVERY journaled & registered
    ///   profile EVEN WHEN `handoff-journal.json` has `cleanupDaemonPid == nil`!
    /// - S3.89 / S3.95: When blocking temporarily on a live/pending cleanup child with valid identity in BOTH Step A and Step B
    ///   while the journal is in a retryable handoff/settlement phase, preserves on-disk `journal.phase` & `pendingRelaunchSettlement`
    ///   and returns `.blockLaunch(phase: "cleanup_in_progress_retryable", ...)`!
    /// - S3.104: When a cleanup child IS verified exited yet `runtime.lock` is held by an unexplained foreign owner (re-reading
    ///   `cleanup-spawn.json` confirms NO newer active generation C), returns explicit `.blockLaunch(phase: "blocked_unverified", ...)`
    ///   WITHOUT terminating the foreign owner and WITHOUT wiping retryable on-disk settlement phase!
    private static func verifyRecordedCleanupDaemonsExited(
        store: UpdateHandoffJournalStore,
        env: UpdateHandoffRecoveryEnvironment
    ) async -> UpdateHandoffBootDecision? {
        let acquireLock: @MainActor (URL, TimeInterval) async throws -> (@MainActor () -> Void) = env.acquireProfileCleanupLock ?? { targetDir, timeout in
            let handle = try await UpdateHandoffLockHandle.acquire(
                baseDir: targetDir,
                lockRelativePath: ScopedCleanupRecord.lockFilename,
                timeoutSeconds: timeout
            )
            return { handle.release() }
        }

        let preserveRetryableHandoffPhase = isRetryableHandoffPhase(store.journal)
        @MainActor
        func blockForActiveIndependentCleanup(_ message: String) -> UpdateHandoffBootDecision {
            if preserveRetryableHandoffPhase {
                env.onStatusUpdate(message)
                return .blockLaunch(phase: "cleanup_in_progress_retryable", message: message)
            }
            return block(store: store, env: env, message: message)
        }
        @MainActor
        func blockForeignLockAfterCleanupExit(_ message: String) -> UpdateHandoffBootDecision {
            if preserveRetryableHandoffPhase {
                // S3.104 + S3.95: Report explicit `blocked_unverified` for unexplained foreign lock owner
                // while keeping on-disk pending settlement phase intact (NEVER terminate foreign owner!).
                env.onStatusUpdate(message)
                return .blockLaunch(phase: "blocked_unverified", message: message)
            }
            return block(store: store, env: env, message: message)
        }

        // Step A (`S3.54` / `S3.69` / `S3.70` / `S3.95`): Reconcile & clear verified-exited journal-recorded cleanup generations (A)
        // without disturbing newer generation B or wiping retryable `verifying_candidates` / `rolling_back` / `draining` phases!
        for idx in store.journal.profiles.indices {
            guard let cleanupPid = store.journal.profiles[idx].cleanupDaemonPid else { continue }
            let dir = store.journal.profiles[idx].profileDir
            let dirURL = URL(fileURLWithPath: dir)
            let profileName = dirURL.lastPathComponent
            guard let cleanupPid32 = UpdateHandoffJournal.checkedPid32(cleanupPid) else {
                return block(store: store, env: env, message: "记录的仅清场子进程号无效（\(cleanupPid)），已阻止再次清场与启动")
            }
            let cleanupCT = store.journal.profiles[idx].cleanupDaemonCreateTime
            let cleanupResId = store.journal.profiles[idx].cleanupReservationId
            if !env.isProcessExitedVerified(cleanupPid32, cleanupCT) {
                return blockForActiveIndependentCleanup(
                    "上次受限仅清场子进程（PID \(cleanupPid)，\(profileName)）尚未确认退出，已阻止再次清场与启动"
                )
            }
            let lockInfo: RecoveryLockInspection
            do {
                lockInfo = try env.inspectRuntimeLock(dir)
            } catch {
                return block(store: store, env: env, message: "核验仅清场子进程退出后无法读取运行锁（\(profileName)），已阻止启动")
            }
            if lockInfo.active {
                if FileManager.default.fileExists(atPath: dirURL.path) {
                    do {
                        if let newer = try ScopedCleanupRecord.readStrict(in: dirURL),
                           newer.hasActiveReservation,
                           newer.reservationId != cleanupResId
                        {
                            return blockForActiveIndependentCleanup(
                                "核验仅清场期间发现更新一代独立仅清场预约（\(newer.reservationId)，\(profileName)），已保留并阻止启动"
                            )
                        }
                    } catch {
                        return block(store: store, env: env, message: "核验仅清场运行锁期间重读清场记录失败（\(profileName)）：\(CoreError.wrap(error).message)")
                    }
                }
                let ownerDesc = lockInfo.ownerPid.map(String.init) ?? "unknown"
                return blockForeignLockAfterCleanupExit(
                    "仅清场子进程（PID \(cleanupPid)，\(profileName)）已确认退出，但配置运行锁被无关联异主进程（PID \(ownerDesc)）占用，已阻止启动"
                )
            }

            if FileManager.default.fileExists(atPath: dirURL.path) {
                let releaseCleanupLock: @MainActor () -> Void
                do {
                    releaseCleanupLock = try await acquireLock(dirURL, max(1.0, env.lockReleaseTimeoutSeconds))
                } catch {
                    return blockForActiveIndependentCleanup("核验仅清场记录时无法获取配置清场锁（\(profileName)）：\(CoreError.wrap(error).message)")
                }
                defer { releaseCleanupLock() }
                do {
                    let pruneIds: Set<String> = cleanupResId.flatMap { $0.isEmpty ? nil : Set([$0]) } ?? []
                    _ = try ScopedCleanupRecord.clearActivePreservingArchivesIfMatching(
                        in: dirURL,
                        reservationId: cleanupResId,
                        expectedPid: cleanupPid,
                        expectedCreateTime: cleanupCT,
                        allowPendingSameReservation: cleanupResId != nil && !(cleanupResId?.isEmpty ?? true),
                        pruneArchiveReservationIds: pruneIds
                    )
                } catch {
                    return block(store: store, env: env, message: "核验配置清场记录失败（\(profileName)）：\(CoreError.wrap(error).message)")
                }
            }

            // Verified A exited AND lock free: clear ONLY the dedicated `cleanupDaemon*` fields (preserve candidate & previous PIDs!).
            store.journal.profiles[idx].cleanupDaemonPid = nil
            store.journal.profiles[idx].cleanupDaemonCreateTime = nil
            store.journal.profiles[idx].cleanupDaemonLaunchPending = nil
            store.journal.profiles[idx].cleanupReservationId = nil
            do {
                try store.persist()
            } catch {
                return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
            }
        }

        // Step B (`S3.80` / `S3.89` / `S3.104`): UNCONDITIONALLY verify `<profileDir>/cleanup-spawn.json` across EVERY journaled &
        // registered profile even when `handoff-journal.json` has NO `cleanupDaemonPid`.

        var profileDirsToCheck: [String] = []
        var seenNormDirs = Set<String>()
        for p in store.journal.profiles {
            let norm = normalizedPath(p.profileDir)
            if seenNormDirs.insert(norm).inserted {
                profileDirsToCheck.append(p.profileDir)
            }
        }
        let reg = env.listRegisteredProfilesStrict()
        guard reg.ok else {
            let errMsg = reg.error ?? "核验独立仅清场记录期间无法核实安装配置目录列表，已阻止启动"
            if preserveRetryableHandoffPhase {
                // S3.145: NEVER swallow the first registry enumeration failure! Block this attempt immediately while
                // keeping on-disk retryable phase (e.g. `draining` / `verifying_candidates` / `rolling_back`) intact!
                env.onStatusUpdate(errMsg)
                return .blockLaunch(phase: "blocked_unverified", message: errMsg)
            }
            return block(store: store, env: env, message: errMsg)
        }
        for rawDir in reg.profiles {
            let norm = normalizedPath(rawDir)
            if seenNormDirs.insert(norm).inserted {
                profileDirsToCheck.append(rawDir)
            }
        }

        for dir in profileDirsToCheck {
            let dirURL = URL(fileURLWithPath: dir)
            guard FileManager.default.fileExists(atPath: dirURL.path) else { continue }
            let profileName = dirURL.lastPathComponent
            let liveRecOpt: ScopedCleanupRecord?
            do {
                liveRecOpt = try ScopedCleanupRecord.readStrict(in: dirURL)
            } catch {
                return block(store: store, env: env, message: "配置目录独立仅清场记录损坏或不可信（\(profileName)）：\(CoreError.wrap(error).message)")
            }
            guard let liveRec = liveRecOpt, liveRec.hasActiveReservation else { continue }

            if liveRec.pending && liveRec.pid == nil {
                return blockForActiveIndependentCleanup(
                    "配置目录存在未记录进程身份的独立仅清场预约（\(liveRec.reservationId)，\(profileName)），已保留并阻止启动"
                )
            }
            if let bPid = liveRec.pid {
                guard let bPid32 = UpdateHandoffJournal.checkedPid32(bPid) else {
                    return block(store: store, env: env, message: "配置目录独立仅清场记录进程号无效（\(bPid)，\(profileName)），已阻止启动")
                }
                let bCT = normalizedCreateTime(liveRec.processCreateTime)
                if !env.isProcessExitedVerified(bPid32, bCT) {
                    return blockForActiveIndependentCleanup(
                        "配置目录存在仍存活的独立仅清场子进程（PID \(bPid)，\(profileName)），已保留记录并阻止启动"
                    )
                }
                let lockInfo: RecoveryLockInspection
                do {
                    lockInfo = try env.inspectRuntimeLock(dir)
                } catch {
                    return block(store: store, env: env, message: "核验独立仅清场子进程退出后无法读取运行锁（\(profileName)），已阻止启动")
                }
                if lockInfo.active {
                    // S3.104: Re-read `<profileDir>/cleanup-spawn.json` to distinguish a genuine newer active cleanup
                    // generation C from an unexplained foreign lock owner!
                    let rereadRec: ScopedCleanupRecord?
                    do {
                        rereadRec = try ScopedCleanupRecord.readStrict(in: dirURL)
                    } catch {
                        return block(store: store, env: env, message: "核验独立仅清场运行锁期间重读清场记录失败（\(profileName)）：\(CoreError.wrap(error).message)")
                    }
                    if let newer = rereadRec, newer.hasActiveReservation, newer.reservationId != liveRec.reservationId {
                        return blockForActiveIndependentCleanup(
                            "核验独立仅清场期间发现更新一代预约（\(newer.reservationId)，\(profileName)），已保留并阻止启动"
                        )
                    }
                    let ownerDesc = lockInfo.ownerPid.map(String.init) ?? "unknown"
                    return blockForeignLockAfterCleanupExit(
                        "独立仅清场子进程（PID \(bPid)，\(profileName)）已确认退出，但配置运行锁被无关联异主进程（PID \(ownerDesc)）占用，已阻止启动且不终止异主"
                    )
                }
                // Confirmed B exited AND lock free: acquire `<profileDir>/cleanup-spawn.lock` and clear ONLY matching generation B!
                let releaseCleanupLock: @MainActor () -> Void
                do {
                    releaseCleanupLock = try await acquireLock(dirURL, max(1.0, env.lockReleaseTimeoutSeconds))
                } catch {
                    return blockForActiveIndependentCleanup("清理已退出独立仅清场记录时无法获取配置清场锁（\(profileName)）：\(CoreError.wrap(error).message)")
                }
                defer { releaseCleanupLock() }
                do {
                    let cleared = try ScopedCleanupRecord.clearActivePreservingArchivesIfMatching(
                        in: dirURL,
                        reservationId: liveRec.reservationId,
                        expectedPid: bPid,
                        expectedCreateTime: bCT
                    )
                    if !cleared, let newer = try ScopedCleanupRecord.readStrict(in: dirURL), newer.hasActiveReservation {
                        return blockForActiveIndependentCleanup(
                            "清理旧清场记录期间发现更新一代独立仅清场预约（\(newer.reservationId)，\(profileName)），已保留并阻止启动"
                        )
                    }
                } catch {
                    return block(store: store, env: env, message: "清理已退出独立仅清场记录失败（\(profileName)）：\(CoreError.wrap(error).message)")
                }
            }
        }
        return nil
    }

    /// Scoped cleanup-only cold-start recovery helper (`S3.40` / `S3.46` / `S3.54` / `S3.61` / `S3.62` / `S3.69` / `S3.70`):
    /// - Generates a unique `reservationId` pairing `handoff-journal.json` with `<profileDir>/cleanup-spawn.json`.
    /// - Persists dedicated `cleanupDaemonLaunchPending = true` + `cleanupReservationId` BEFORE launching `--cleanup-only`.
    /// - On ANY post-launch persistence error (`ScopedCleanupIdentityPersistFailedError`), NEVER clears pending as "uncreated";
    ///   preserves real `(pid, createTime, reservationId)` if journal write succeeded, else retains `cleanupDaemonLaunchPending = true`!
    private static func attemptScopedCleanupOnlyIfSafe(
        store: UpdateHandoffJournalStore,
        idx: Int,
        env: UpdateHandoffRecoveryEnvironment,
        profileDir: String,
        attemptedProfiles: inout Set<String>
    ) async -> (refreshed: RecoveryProfileLedgerState?, unverifiedChildError: String?, isRetryableCleanupWait: Bool) {
        guard env.runScopedCleanupOnlyWithReservation != nil || env.runScopedCleanupOnlyTracked != nil || env.runScopedCleanupOnly != nil else { return (nil, nil, false) }
        guard idx >= 0 && idx < store.journal.profiles.count else { return (nil, nil, false) }
        // S3.54: Never launch a second cleanup child if one is already pending or recorded!
        if store.journal.profiles[idx].cleanupDaemonPid != nil || store.journal.profiles[idx].cleanupDaemonLaunchPending == true {
            let hasRecordedPid = store.journal.profiles[idx].cleanupDaemonPid != nil
            return (nil, "已存在未核实的仅清场子进程记录，禁止重复拉起清场进程", hasRecordedPid)
        }
        // S3.62 / S3.69: Strictly read-only pre-check of per-profile `cleanup-spawn.json` (NEVER deletes outside lock!).
        let profileURL = URL(fileURLWithPath: profileDir)
        if let existingBlock = ScopedCleanupCoordinator.checkExistingUnverifiedCleanup(
            profileDir: FileManager.default.fileExists(atPath: profileDir) ? profileURL : nil,
            handoffJournalURL: nil,
            handoffAllowedBaseDir: nil,
            inspectRuntimeLock: { try env.inspectRuntimeLock(profileDir) },
            isProcessExitedVerified: env.isProcessExitedVerified
        ) {
            return (nil, "检测到同配置目录已有未核实的仅清场子进程（\(existingBlock)），禁止重复拉起", false)
        }
        let norm = normalizedPath(profileDir)
        guard attemptedProfiles.insert(norm).inserted else { return (nil, nil, false) }
        let reservationId = UUID().uuidString.lowercased()
        do {
            guard try !env.inspectRuntimeLock(profileDir).active else { return (nil, nil, false) }
            store.journal.profiles[idx].cleanupDaemonLaunchPending = true
            store.journal.profiles[idx].cleanupReservationId = reservationId
            try store.persist()
        } catch {
            store.journal.profiles[idx].cleanupDaemonLaunchPending = nil
            store.journal.profiles[idx].cleanupReservationId = nil
            return (nil, nil, false)
        }
        var spawnedIdentityRecordedOnDisk = false
        @MainActor
        func persistSpawnedIdentity(resId: String, pid: Int32, createTime: String?) throws {
            guard UpdateHandoffJournal.isValidProcessID(Int(pid)) else {
                throw CoreError(kind: .unsupported, message: "受限仅清场子进程号无效（\(pid)）")
            }
            store.journal.profiles[idx].cleanupDaemonPid = Int(pid)
            store.journal.profiles[idx].cleanupDaemonCreateTime = normalizedCreateTime(createTime)
            store.journal.profiles[idx].cleanupDaemonLaunchPending = false
            store.journal.profiles[idx].cleanupReservationId = resId.isEmpty ? reservationId : resId
            do {
                try store.persist()
                spawnedIdentityRecordedOnDisk = true
            } catch {
                // S3.61: Restore in-memory state to match disk's durable `cleanupDaemonLaunchPending = true` + `cleanupReservationId` reservation!
                store.journal.profiles[idx].cleanupDaemonPid = nil
                store.journal.profiles[idx].cleanupDaemonCreateTime = nil
                store.journal.profiles[idx].cleanupDaemonLaunchPending = true
                store.journal.profiles[idx].cleanupReservationId = reservationId
                throw error
            }
        }
        do {
            if let runWithRes = env.runScopedCleanupOnlyWithReservation {
                try await runWithRes(profileDir, reservationId) { resId, pid, createTime in
                    try persistSpawnedIdentity(resId: resId, pid: pid, createTime: createTime)
                }
            } else if let runTracked = env.runScopedCleanupOnlyTracked {
                try await runTracked(profileDir) { pid, createTime in
                    try persistSpawnedIdentity(resId: reservationId, pid: pid, createTime: createTime)
                }
            } else if let runCleanup = env.runScopedCleanupOnly {
                try await runCleanup(profileDir)
            }
            let prevCleanupPending = store.journal.profiles[idx].cleanupDaemonLaunchPending
            let prevCleanupPid = store.journal.profiles[idx].cleanupDaemonPid
            let prevCleanupCT = store.journal.profiles[idx].cleanupDaemonCreateTime
            let prevCleanupResId = store.journal.profiles[idx].cleanupReservationId
            store.journal.profiles[idx].cleanupDaemonLaunchPending = nil
            store.journal.profiles[idx].cleanupDaemonPid = nil
            store.journal.profiles[idx].cleanupDaemonCreateTime = nil
            store.journal.profiles[idx].cleanupReservationId = nil
            do {
                try store.persist()
            } catch let persistErr {
                // S3.136: Restore in-memory fields to match the durable disk record!
                // When the exited child's real PID is ALREADY durably on disk (`spawnedIdentityRecordedOnDisk` + valid PID),
                // this is a transient clear-record write failure — NOT a dual PID-less unknown launch!
                // Return `isRetryableCleanupWait: true` so retryable handoff/settlement phase & healthy siblings stay intact!
                store.journal.profiles[idx].cleanupDaemonLaunchPending = prevCleanupPending
                store.journal.profiles[idx].cleanupDaemonPid = prevCleanupPid
                store.journal.profiles[idx].cleanupDaemonCreateTime = prevCleanupCT
                store.journal.profiles[idx].cleanupReservationId = prevCleanupResId
                let hasDurableVerifiablePid = spawnedIdentityRecordedOnDisk
                    && prevCleanupPid.map(UpdateHandoffJournal.isValidProcessID) == true
                return (
                    nil,
                    "受限仅清场完成后无法持久化清除已核验记录：\(CoreError.wrap(persistErr).message)",
                    hasDurableVerifiablePid
                )
            }
            guard try !env.inspectRuntimeLock(profileDir).active else { return (nil, nil, false) }
            return (try env.inspectProfileLedger(profileDir), nil, false)
        } catch let persistErr as ScopedCleanupIdentityPersistFailedError {
            // S3.61 / S3.70 / S3.95 / S3.112: Process WAS created! NEVER clear pending as "uncreated"!
            // Case 1: Journal write SUCCEEDED (`spawnedIdentityRecordedOnDisk == true`, e.g., first file `cleanup-spawn.json` failed)
            //         -> keep real `(cleanupDaemonPid, cleanupDaemonCreateTime, cleanupReservationId)` & preserve retryable phase!
            // Case 2 (`S3.112`): Journal mirror write FAILED (`spawnedIdentityRecordedOnDisk == false`), leaving durable same-`reservationId`
            //         PID-less reservation in `handoff-journal.json`, WHILE independent `<profileDir>/cleanup-spawn.json` ALREADY
            //         holds the real `(reservationId, pid, createTime)` -> preserve retryable `journal.phase` & `pendingRelaunchSettlement`
            //         (NEVER downgrade to `blocked_unverified`!) so next recovery reconciles from same-gen file and confirms healthy A!
            // Case 3: NEITHER file has a valid PID -> strictly fail-closed `blocked_unverified`!
            let effectiveResId = persistErr.reservationId.isEmpty ? reservationId : persistErr.reservationId
            if spawnedIdentityRecordedOnDisk {
                store.journal.profiles[idx].error = persistErr.message
                if isRetryableHandoffPhase(store.journal) {
                    do {
                        try store.persist()
                    } catch {
                        // Disk journal ALREADY holds durable `(cleanupDaemonPid, cleanupDaemonCreateTime, cleanupReservationId)` under the retryable phase.
                    }
                    return (nil, persistErr.message, true)
                }
                store.journal.profiles[idx].phase = "blocked_unverified"
                return (nil, persistErr.message, false)
            }
            store.journal.profiles[idx].cleanupDaemonPid = nil
            store.journal.profiles[idx].cleanupDaemonCreateTime = nil
            store.journal.profiles[idx].cleanupDaemonLaunchPending = true
            store.journal.profiles[idx].cleanupReservationId = effectiveResId
            store.journal.profiles[idx].error = persistErr.message
            if isRetryableHandoffPhase(store.journal),
               FileManager.default.fileExists(atPath: profileURL.path),
               let sidecar = try? ScopedCleanupRecord.readStrict(in: profileURL),
               (
                   (sidecar.hasActiveReservation
                       && sidecar.reservationId == effectiveResId
                       && sidecar.pid.map(UpdateHandoffJournal.isValidProcessID) == true)
                   || (sidecar.archivedVerifiedExits?.contains(where: {
                       $0.reservationId == effectiveResId && UpdateHandoffJournal.isValidProcessID($0.pid)
                   }) == true)
               )
            {
                // Sidecar durably holds matching same-gen PID! When `effectiveResId == reservationId`, disk journal ALREADY
                // holds pre-spawn `cleanupDaemonLaunchPending = true` + `effectiveResId` under the retryable phase!
                if effectiveResId == reservationId {
                    do {
                        try store.persist()
                    } catch {
                        // Disk still holds durable pre-spawn same-gen reservation under retryable phase.
                    }
                    return (nil, persistErr.message, true)
                }
                do {
                    try store.persist()
                    return (nil, persistErr.message, true)
                } catch {
                    // Could not record mismatched reservationId onto disk journal -> fall through to blocked_unverified.
                }
            }
            store.journal.profiles[idx].phase = "blocked_unverified"
            return (nil, persistErr.message, false)
        } catch let timeoutErr as ScopedCleanupTimeoutUnverifiedError {
            // S3.46 / S3.54 / S3.95 / S3.127: Preserve unverified `--cleanup-only` child identity in DEDICATED fields (NEVER overwrite
            // candidate/previous PID!). When PID is valid and the journal is in a retryable handoff/settlement phase, flush
            // real `(cleanupDaemonPid, cleanupDaemonCreateTime, cleanupReservationId)` to disk WITHOUT overwriting `journal.phase`!
            // If that optional error-message persist fails AFTER real PID was ALREADY durably persisted (`spawnedIdentityRecordedOnDisk`
            // OR matching same-gen `<profileDir>/cleanup-spawn.json`), STILL preserve retryable phase (NEVER downgrade to `blocked_unverified`!).
            if UpdateHandoffJournal.isValidProcessID(Int(timeoutErr.pid)) {
                store.journal.profiles[idx].cleanupDaemonPid = Int(timeoutErr.pid)
                store.journal.profiles[idx].cleanupDaemonCreateTime = timeoutErr.processCreateTime
                store.journal.profiles[idx].cleanupDaemonLaunchPending = false
                store.journal.profiles[idx].cleanupReservationId = reservationId
                store.journal.profiles[idx].error = timeoutErr.message
                if isRetryableHandoffPhase(store.journal) {
                    do {
                        try store.persist()
                        return (nil, timeoutErr.message, true)
                    } catch {
                        let sidecarHasMatchingPid: Bool = {
                            guard FileManager.default.fileExists(atPath: profileURL.path),
                                  let sidecar = try? ScopedCleanupRecord.readStrict(in: profileURL)
                            else { return false }
                            return (sidecar.hasActiveReservation
                                && sidecar.reservationId == reservationId
                                && sidecar.pid.map(UpdateHandoffJournal.isValidProcessID) == true)
                                || (sidecar.archivedVerifiedExits?.contains(where: {
                                    $0.reservationId == reservationId && UpdateHandoffJournal.isValidProcessID($0.pid)
                                }) == true)
                        }()
                        if spawnedIdentityRecordedOnDisk || sidecarHasMatchingPid {
                            return (nil, timeoutErr.message, true)
                        }
                    }
                }
            } else {
                store.journal.profiles[idx].cleanupDaemonLaunchPending = true
                store.journal.profiles[idx].cleanupReservationId = reservationId
            }
            store.journal.profiles[idx].phase = "blocked_unverified"
            store.journal.profiles[idx].error = timeoutErr.message
            return (nil, timeoutErr.message, false)
        } catch let DaemonSpawnError.postLaunchBootstrapFailed(pid, createTime, message) {
            let errMsg = "受限仅清场子进程（PID \(pid)）创建后启动引导失败：\(message)"
            if UpdateHandoffJournal.isValidProcessID(Int(pid)) {
                store.journal.profiles[idx].cleanupDaemonPid = Int(pid)
                store.journal.profiles[idx].cleanupDaemonCreateTime = createTime
                store.journal.profiles[idx].cleanupDaemonLaunchPending = false
                store.journal.profiles[idx].cleanupReservationId = reservationId
                store.journal.profiles[idx].error = errMsg
                if isRetryableHandoffPhase(store.journal) {
                    do {
                        try store.persist()
                        return (nil, errMsg, true)
                    } catch {
                        if spawnedIdentityRecordedOnDisk {
                            return (nil, errMsg, true)
                        }
                    }
                }
            } else {
                store.journal.profiles[idx].cleanupDaemonLaunchPending = true
                store.journal.profiles[idx].cleanupReservationId = reservationId
            }
            store.journal.profiles[idx].phase = "blocked_unverified"
            store.journal.profiles[idx].error = errMsg
            return (nil, errMsg, false)
        } catch {
            if spawnedIdentityRecordedOnDisk {
                // Child WAS spawned and its PID was persisted on disk; check whether it actually exited before clearing!
                if let recPid = store.journal.profiles[idx].cleanupDaemonPid,
                   let recPid32 = UpdateHandoffJournal.checkedPid32(recPid),
                   env.isProcessExitedVerified(recPid32, store.journal.profiles[idx].cleanupDaemonCreateTime),
                   (try? !env.inspectRuntimeLock(profileDir).active) == true {
                    let prevCleanupPending = store.journal.profiles[idx].cleanupDaemonLaunchPending
                    let prevCleanupPid = store.journal.profiles[idx].cleanupDaemonPid
                    let prevCleanupCT = store.journal.profiles[idx].cleanupDaemonCreateTime
                    let prevCleanupResId = store.journal.profiles[idx].cleanupReservationId
                    store.journal.profiles[idx].cleanupDaemonPid = nil
                    store.journal.profiles[idx].cleanupDaemonCreateTime = nil
                    store.journal.profiles[idx].cleanupDaemonLaunchPending = nil
                    store.journal.profiles[idx].cleanupReservationId = nil
                    do {
                        try store.persist()
                    } catch let persistErr {
                        store.journal.profiles[idx].cleanupDaemonLaunchPending = prevCleanupPending
                        store.journal.profiles[idx].cleanupDaemonPid = prevCleanupPid
                        store.journal.profiles[idx].cleanupDaemonCreateTime = prevCleanupCT
                        store.journal.profiles[idx].cleanupReservationId = prevCleanupResId
                        let hasDurableVerifiablePid = prevCleanupPid.map(UpdateHandoffJournal.isValidProcessID) == true
                        return (
                            nil,
                            "受限仅清场失败后无法持久化清除已退出记录：\(CoreError.wrap(persistErr).message)",
                            hasDurableVerifiablePid
                        )
                    }
                    return (nil, nil, false)
                }
                let errMsg = "受限仅清场执行异常且子进程退出未核实：\(CoreError.wrap(error).message)"
                return (nil, errMsg, isRetryableHandoffPhase(store.journal))
            }
            store.journal.profiles[idx].cleanupDaemonLaunchPending = nil
            store.journal.profiles[idx].cleanupReservationId = nil
            do {
                try store.persist()
            } catch let persistErr {
                return (nil, "受限仅清场未启动但无法持久化清除待定标记：\(CoreError.wrap(persistErr).message)", false)
            }
            return (nil, nil, false)
        }
    }

    /// Checks whether a bundle at `appPath` matches BOTH executor manifest/digest AND main `AppBundleIdentity` (`S3.39` / `S3.66`).
    /// Never approves by executor digest alone when `expectedIdentity == nil` (`S3.66`).
    private static func bundleMatchesExpected(
        appPath: String,
        manifestPath: String,
        expectedDigest: String,
        expectedIdentity: AppBundleIdentity?,
        forbiddenOtherIdentity: AppBundleIdentity?,
        env: UpdateHandoffRecoveryEnvironment
    ) -> Bool {
        guard env.pathExists(appPath) else { return false }
        guard let expectedIdentity else { return false }
        let effectiveManifest = (!manifestPath.isEmpty && env.pathExists(manifestPath))
            ? manifestPath
            : URL(fileURLWithPath: appPath)
                .appendingPathComponent("Contents/Resources/Executor/runtime-manifest.json")
                .path
        do {
            try env.verifyBundleManifest(appPath, effectiveManifest, expectedDigest)
        } catch {
            return false
        }
        if let forbiddenOtherIdentity, expectedIdentity == forbiddenOtherIdentity {
            return false
        }
        if let readIdentity = env.readAppBundleIdentity {
            do {
                let actual = try readIdentity(appPath)
                return actual == expectedIdentity
            } catch {
                return false
            }
        }
        return true
    }

    private static func hasIndistinguishableBundleIdentities(_ journal: UpdateHandoffJournal) -> Bool {
        if let prev = journal.previousAppIdentity, let cand = journal.candidateAppIdentity {
            return prev == cand
        }
        return false
    }

    /// Re-reads the install-wide profile registry (`listRegisteredProfilesStrict`) and strictly verifies
    /// EVERY registered and journaled profile's `runtime.lock`, `desired-state.json`, cleanup status, and
    /// persisted active residuals (`S3.10` / `S3.24` / `S3.40`).
    private static func reconcileProfilesAndStopIntents(
        store: UpdateHandoffJournalStore,
        env: UpdateHandoffRecoveryEnvironment,
        attemptedCleanupProfiles: inout Set<String>
    ) async -> UpdateHandoffBootDecision? {
        let preserveDrainingOnPreCancelReadError = (store.journal.phase == "draining")
        let preserveRetryableOnRegistryError = preserveDrainingOnPreCancelReadError
            || isRetryableHandoffPhase(store.journal)
            || shouldPreserveHandoffPhaseOnPendingCleanup(store.journal)
        let registry = env.listRegisteredProfilesStrict()
        guard registry.ok else {
            let errMsg = registry.error ?? "更新恢复期间无法核实安装配置目录列表，已阻止启动"
            if preserveRetryableOnRegistryError {
                // S3.134 / S3.153: Transient registry read failure in ANY retryable phase (`draining`,
                // `verifying_candidates`, `rolling_back`, `inspecting`, `swapping`, `preSwapPartialPreparedAbort`)
                // MUST block this run WITHOUT overwriting on-disk phase or healthy verified sibling identities!
                env.onStatusUpdate(errMsg)
                return .blockLaunch(phase: "blocked_unverified", message: errMsg)
            }
            return block(store: store, env: env, message: errMsg)
        }

        var existingSet = Set(store.journal.profiles.map { normalizedPath($0.profileDir) })
        var newlyDiscoveredNormPaths = Set<String>()
        var newlyDiscoveredRawDirs: [String] = []
        for rawDir in registry.profiles {
            let norm = normalizedPath(rawDir)
            guard !existingSet.contains(norm) else { continue }
            existingSet.insert(norm)
            newlyDiscoveredNormPaths.insert(norm)
            newlyDiscoveredRawDirs.append(rawDir)
            store.journal.profiles.append(
                UpdateHandoffProfileRecord(
                    profileDir: rawDir,
                    phase: "pending",
                    initialCommandSeq: 0,
                    wasActiveBeforeHandoff: false
                )
            )
        }
        // S3.145: Every newly discovered directory appearing AFTER the initial `verifyRecordedCleanupDaemonsExited`
        // scan MUST STILL undergo read-only `<profileDir>/cleanup-spawn.json` verification even when its ledger is clean
        // and `runtime.lock` is free!
        for rawDir in newlyDiscoveredRawDirs {
            if let cleanupErr = UpdateHandoffLiveGate.checkProfileIndependentCleanupRecordReadOnly(
                profileDir: rawDir,
                isProcessExitedVerified: env.isProcessExitedVerified,
                context: "更新恢复新增配置独立清场复核"
            ) {
                if isRetryableHandoffPhase(store.journal) {
                    env.onStatusUpdate(cleanupErr)
                    return .blockLaunch(phase: "cleanup_in_progress_retryable", message: cleanupErr)
                }
                return block(store: store, env: env, message: cleanupErr)
            }
        }

        for idx in store.journal.profiles.indices {
            let dir = store.journal.profiles[idx].profileDir
            let profileName = URL(fileURLWithPath: dir).lastPathComponent
            var ledgerState: RecoveryProfileLedgerState
            do {
                ledgerState = try env.inspectProfileLedger(dir)
            } catch {
                let errMsg = "更新恢复期间配置状态账本损坏或暂时不可读（\(profileName)），已阻止启动"
                if preserveDrainingOnPreCancelReadError {
                    // S3.134: Preserve on-disk `draining` phase & original profile roles before any cancel has been sent!
                    env.onStatusUpdate(errMsg)
                    return .blockLaunch(phase: "blocked_unverified", message: errMsg)
                }
                store.journal.profiles[idx].phase = "blocked_unverified"
                store.journal.profiles[idx].error = CoreError.wrap(error).message
                return block(store: store, env: env, message: errMsg)
            }

            let lockInfo: RecoveryLockInspection
            do {
                lockInfo = try env.inspectRuntimeLock(dir)
            } catch {
                let errMsg = "更新恢复期间无法核实运行锁（\(profileName)），已阻止启动"
                if preserveDrainingOnPreCancelReadError {
                    // S3.134: Preserve on-disk `draining` phase & original profile roles before any cancel has been sent!
                    env.onStatusUpdate(errMsg)
                    return .blockLaunch(phase: "blocked_unverified", message: errMsg)
                }
                store.journal.profiles[idx].phase = "blocked_unverified"
                store.journal.profiles[idx].error = CoreError.wrap(error).message
                return block(store: store, env: env, message: errMsg)
            }

            // S3.40 / S3.46: Cold-start recovery when lock is free, profile is stopped, and cleanup is still pending ->
            // execute AT MOST ONE scoped `--cleanup-only` pass (NEVER normal `device.attach`/`model.start`!) and re-read!
            if !lockInfo.active && ledgerState.isStopDesired && ledgerState.hasPendingCleanupOrUnverifiedTargets {
                let cleanupAttempt = await attemptScopedCleanupOnlyIfSafe(
                    store: store,
                    idx: idx,
                    env: env,
                    profileDir: dir,
                    attemptedProfiles: &attemptedCleanupProfiles
                )
                if let unverifiedErr = cleanupAttempt.unverifiedChildError {
                    if cleanupAttempt.isRetryableCleanupWait && isRetryableHandoffPhase(store.journal) {
                        env.onStatusUpdate(unverifiedErr)
                        return .blockLaunch(phase: "cleanup_in_progress_retryable", message: unverifiedErr)
                    }
                    return block(store: store, env: env, message: unverifiedErr)
                }
                if let refreshed = cleanupAttempt.refreshed {
                    ledgerState = refreshed
                }
            }

            if ledgerState.commandSeq > store.journal.profiles[idx].initialCommandSeq {
                store.journal.profiles[idx].initialCommandSeq = ledgerState.commandSeq
            }

            if ledgerState.isStopDesired {
                store.journal.profiles[idx].phase = "stop_preempted"
                store.journal.stopIntent = true
            }

            // S3.127 / S3.135: Unify cleanup-pending preservation with `shouldPreserveHandoffPhaseOnPendingCleanup`
            // covering flagless `draining`, `rolling_back`, `verifying_candidates` (`launching_candidate` with PID),
            // `inspecting`, active `swapping`, `preSwapPartialPreparedAbort`, and any `pendingRelaunchSettlement`!
            let preserveSettlementOnPendingCleanup = shouldPreserveHandoffPhaseOnPendingCleanup(store.journal)

            if !store.journal.profiles[idx].wasActiveBeforeHandoff {
                let isNew = newlyDiscoveredNormPaths.contains(normalizedPath(dir))
                if lockInfo.active {
                    let detail = isNew
                        ? "日志创建后新增配置目录（\(profileName)）正持有运行锁，已阻止提交并保留备份"
                        : "原空闲配置目录（\(profileName)）当前持有运行锁，已阻止提交并保留备份"
                    store.journal.profiles[idx].phase = "blocked_unverified"
                    store.journal.profiles[idx].error = detail
                    return block(store: store, env: env, message: detail)
                }
                if ledgerState.isStopDesired && ledgerState.hasPendingCleanupOrUnverifiedTargets && preserveSettlementOnPendingCleanup {
                    let detail = isNew
                        ? "日志创建后新增已停止配置目录（\(profileName)）清场尚未完成，暂不提交并保留当前交接状态"
                        : "原空闲已停止配置目录（\(profileName)）清场尚未完成，暂不提交并保留当前交接状态"
                    env.onStatusUpdate(detail)
                    return .blockLaunch(phase: "cleanup_in_progress_retryable", message: detail)
                }
                if ledgerState.hasPendingCleanupOrResidual {
                    let detail = isNew
                        ? "日志创建后新增配置目录（\(profileName)）存在未核实清场或持久化活跃残留，已阻止启动"
                        : "原空闲配置目录（\(profileName)）存在未核实清场或持久化活跃残留，已阻止启动"
                    store.journal.profiles[idx].phase = "blocked_unverified"
                    store.journal.profiles[idx].error = detail
                    return block(store: store, env: env, message: detail)
                }
            } else {
                if ledgerState.isStopDesired && !lockInfo.active && ledgerState.hasPendingCleanupOrUnverifiedTargets && preserveSettlementOnPendingCleanup {
                    let detail = "已停止配置目录（\(profileName)）受限清场尚未完成，暂不提交并保留当前交接状态与健康兄弟配置"
                    env.onStatusUpdate(detail)
                    return .blockLaunch(phase: "cleanup_in_progress_retryable", message: detail)
                }
                if (!ledgerState.isStopDesired && ledgerState.hasPendingCleanupOrUnverifiedTargets)
                    || (ledgerState.isStopDesired && !lockInfo.active && ledgerState.hasPendingCleanupOrUnverifiedTargets)
                {
                    let detail = "活跃配置目录（\(profileName)）存在未完成或未核实的停止清场，已保留备份并保持仅清场恢复通道"
                    store.journal.profiles[idx].phase = "blocked_unverified"
                    store.journal.profiles[idx].error = detail
                    return block(store: store, env: env, message: detail)
                }
            }
        }
        return nil
    }

    private enum CancelDrainingCallOutcome {
        case cancelled
        case sentOutcomeUnknown(String?)
        case preSendFailed(CancelDrainingPreSendError)
    }

    /// Invokes same-session identity-bound `cancelDrainingVerified` when wired (falling back to `cancelDraining`
    /// in legacy test doubles) and strictly separates proven pre-send failures (`CancelDrainingPreSendError`)
    /// from post-send / outcome-unknown failures (`S3.151` / `S3.152`).
    private static func invokeCancelDraining(
        env: UpdateHandoffRecoveryEnvironment,
        profileDir: String,
        appBundlePath: String,
        expectedPid: Int?,
        expectedCreateTime: String?
    ) async -> CancelDrainingCallOutcome {
        do {
            let ok: Bool
            if let verifiedCancel = env.cancelDrainingVerified {
                ok = try await verifiedCancel(profileDir, appBundlePath, expectedPid, expectedCreateTime)
            } else {
                ok = try await env.cancelDraining(profileDir, appBundlePath)
            }
            return ok ? .cancelled : .sentOutcomeUnknown(nil)
        } catch let preSend as CancelDrainingPreSendError {
            return .preSendFailed(preSend)
        } catch {
            return .sentOutcomeUnknown(CoreError.wrap(error).message)
        }
    }

    private static func terminateAndVerifyProfileLockReleased(
        store: UpdateHandoffJournalStore,
        env: UpdateHandoffRecoveryEnvironment,
        idx: Int,
        includePreviousDaemon: Bool = false,
        markRollingBackIfNotPreempted: Bool = false,
        requireCleanupComplete: Bool = false,
        persistBlockImmediately: Bool = true
    ) async -> UpdateHandoffBootDecision? {
        let verifier = makeVerifier(from: env)
        if let outcome = await UpdateHandoffLiveGate.verifyProfileStoppedAndUnlockedDetailed(
            store: store,
            verifier: verifier,
            idx: idx,
            includePreviousDaemon: includePreviousDaemon,
            markRollingBackIfNotPreempted: markRollingBackIfNotPreempted,
            requireCleanupComplete: requireCleanupComplete,
            persistBlockImmediately: persistBlockImmediately,
            preserveRetryableHandoffOnPendingCleanup: shouldPreserveHandoffPhaseOnPendingCleanup(store.journal)
        ) {
            env.onStatusUpdate(outcome.error)
            return .blockLaunch(
                phase: outcome.retryableCleanupPending ? "cleanup_in_progress_retryable" : "blocked_unverified",
                message: outcome.error
            )
        }
        return nil
    }

    private static func verifyStopPreemptedProfilesReleased(
        store: UpdateHandoffJournalStore,
        env: UpdateHandoffRecoveryEnvironment,
        includePreviousDaemon: Bool = true,
        preserveProfileRolesOnReadError: Bool = false
    ) async -> UpdateHandoffBootDecision? {
        let verifier = makeVerifier(from: env)
        if let outcome = await UpdateHandoffLiveGate.verifyStopPreemptedBeforeFinalizeOrCleanupDetailed(
            store: store,
            verifier: verifier,
            includePreviousDaemon: includePreviousDaemon,
            preserveProfileRolesOnReadError: preserveProfileRolesOnReadError,
            preserveRetryableHandoffOnPendingCleanup: shouldPreserveHandoffPhaseOnPendingCleanup(store.journal)
        ) {
            env.onStatusUpdate(outcome.error)
            return .blockLaunch(
                phase: outcome.retryableCleanupPending ? "cleanup_in_progress_retryable" : "blocked_unverified",
                message: outcome.error
            )
        }
        return nil
    }

    /// Strict startup recovery entrypoint called BEFORE `device.attach` and `model.start` (`S3.07`/`S3.20`/`S3.21`/`S3.34`).
    public static func recoverIfNeeded(env: UpdateHandoffRecoveryEnvironment) async -> UpdateHandoffBootDecision {
        var releaseClaimLock: (@MainActor () -> Void)?
        if let acquireLock = env.acquireHandoffLock, let baseDir = env.allowedBaseDir, env.pathExists(baseDir.path) {
            do {
                releaseClaimLock = try await acquireLock(baseDir)
            } catch {
                let msg = "无法获取更新交接协调锁，已阻止启动：\(CoreError.wrap(error).message)"
                env.onStatusUpdate(msg)
                return .blockLaunch(phase: "blocked_unverified", message: msg)
            }
        }
        @MainActor
        func releaseClaimLockIfHeld() {
            if let release = releaseClaimLock {
                releaseClaimLock = nil
                release()
            }
        }
        defer { releaseClaimLockIfHeld() }

        let loaded: UpdateHandoffJournal?
        do {
            loaded = try UpdateHandoffJournal.readStrict(from: env.journalURL, allowedBaseDir: env.allowedBaseDir)
        } catch {
            let msg = "更新交接日志损坏或不可信，已阻止启动：\(CoreError.wrap(error).message)"
            env.onStatusUpdate(msg)
            return .blockLaunch(phase: "blocked_unverified", message: msg)
        }

        guard let journal = loaded else {
            return .allowNormalLaunch(finalPhase: nil, notice: nil)
        }

        if journal.isTerminal {
            return .allowNormalLaunch(finalPhase: journal.phase, notice: nil)
        }

        // S3.21 / S3.34: Cross-process AND same-process coordinator ownership check BEFORE touching journal or backups!
        if let ownerPid = journal.coordinatorPid {
            guard let ownerPid32 = UpdateHandoffJournal.checkedPid32(ownerPid) else {
                let msg = "更新交接日志协调者进程号无效（\(ownerPid)），已阻止启动"
                env.onStatusUpdate(msg)
                return .blockLaunch(phase: "blocked_unverified", message: msg)
            }
            let sameProcess = ownerPid == env.currentProcessPid && (
                env.currentProcessCreateTime == nil
                    || normalizedCreateTime(journal.coordinatorCreateTime) == normalizedCreateTime(env.currentProcessCreateTime)
            )
            if sameProcess {
                // S3.34: NEVER bypass active-coordinator guard when THIS same process still has this handoff in flight!
                if env.isSameProcessOperationActive(journal.handoffId) {
                    let msg = "当前进程正在执行更新交接（\(journal.handoffId)），已阻止重入恢复"
                    env.onStatusUpdate(msg)
                    return .blockLaunch(phase: "coordinator_still_active", message: msg)
                }
            } else {
                // S3.34: Even when `coordinatorCreateTime == nil`, allow non-destructive `isProcessExitedVerified(ownerPid32, nil)`
                // which returns `true` ONLY when `kill(pid, 0)` returns `ESRCH` proving the PID does not exist at all!
                let ownerCT = normalizedCreateTime(journal.coordinatorCreateTime)
                if !env.isProcessExitedVerified(ownerPid32, ownerCT) {
                    let msg = "另一进程（PID \(ownerPid)）正在执行更新交接，请等待其完成"
                    env.onStatusUpdate(msg)
                    return .blockLaunch(phase: "coordinator_still_active", message: msg)
                }
            }
        }

        // S3.50 / S3.57 / S3.58 / S3.65 / S3.66 / S3.67 / S3.75: Unified pre-claim ownership & disk-identity gate across ALL
        // `update_handoff` phases (INCLUDING `inspecting` and `draining` which can write terminal states & run `cleanupArtifacts`!)
        // BEFORE modifying `coordinatorPid`, journal, bundle, or backups!
        // Only `headless_boot_reservation` (process-reservation-only, never mutates bundles or cleans handoff artifacts) is outside this gate.
        if !isHeadlessBootReservation(journal) {
            // Layer 1a (`S3.50` / `S3.66` / `S3.75`): Canonical installation path MUST match `authorizedCandidatePath` (zero writes on mismatch!).
            if canonicalPath(env.currentAppBundlePath) != canonicalPath(journal.authorizedCandidatePath) {
                let msg = "当前运行的应用副本与待确认更新目标安装路径不一致（\(journal.handoffId)），禁止代为接管、换包或清理备份"
                env.onStatusUpdate(msg)
                return .blockLaunch(phase: "relaunch_settlement_bundle_mismatch", message: msg)
            }
            // Layer 1b (`S3.58` / `S3.66` / `S3.75`): Pinned running GUI identity MUST ALWAYS be present (UNCONDITIONAL, even on legacy journals!).
            guard let runningId = env.currentAppIdentity else {
                let msg = "无法核实当前运行应用的固定身份快照（\(journal.handoffId)），已拒绝接管与结算并保留备份"
                env.onStatusUpdate(msg)
                return .blockLaunch(phase: "relaunch_settlement_identity_missing", message: msg)
            }
            // Layer 1c (`S3.39` / `S3.66` / `S3.75`): Reject dual-nil legacy journals (cannot prove version by executor digest alone) & indistinguishable identities!
            if journal.candidateAppIdentity == nil && journal.previousAppIdentity == nil {
                let msg = "更新交接日志缺少旧版与候选主应用身份，禁止仅凭执行器摘要提交、换包或清理备份（\(journal.handoffId)）"
                env.onStatusUpdate(msg)
                return .blockLaunch(phase: "blocked_unverified", message: msg)
            }
            if hasIndistinguishableBundleIdentities(journal) {
                let msg = "交接日志中旧版与候选主应用身份完全相同，无法安全判定方向，已阻止启动"
                env.onStatusUpdate(msg)
                return .blockLaunch(phase: "blocked_unverified", message: msg)
            }

            // Layer 2 (`S3.58` / `S3.65` / `S3.67` / `S3.75`): Compare running GUI identity against DISK MAIN-BUNDLE identity ALONE
            // (decoupled from executor manifest/codesign), strictly distinguishing readable third-party version `X` from unreadable disk!
            var diskMainId: AppBundleIdentity? = nil
            var diskMainReadable = false
            if let readIdentity = env.readAppBundleIdentity, env.pathExists(journal.authorizedCandidatePath) {
                if let parsed = try? readIdentity(journal.authorizedCandidatePath) {
                    diskMainId = parsed
                    diskMainReadable = true
                }
            }

            let isPreSwapPhase = journal.phase == "inspecting" || journal.phase == "draining"
            let isAwaitingPreviousGui = journal.pendingRelaunchSettlement == UpdateHandoffJournal.settlementPreviousAllStopped
                || journal.pendingRelaunchSettlement == UpdateHandoffJournal.settlementPreviousRollbackRelaunch
            if isAwaitingPreviousGui {
                // S3.65: If disk main bundle is readable and NOT the expected previous version (e.g., third-party X), refuse with ZERO writes!
                if diskMainReadable, let expectedPrevId = journal.previousAppIdentity, diskMainId != expectedPrevId {
                    let msg = "目标目录当前版本与待确认旧版回退目标不一致（\(journal.handoffId)），已拒绝接管并保留原状"
                    env.onStatusUpdate(msg)
                    return .blockLaunch(phase: "relaunch_settlement_bundle_mismatch", message: msg)
                }
                if let expectedPrevId = journal.previousAppIdentity, runningId == expectedPrevId {
                    // Real OLD GUI booted to finalize rollback settlement -> allow proceeding cleanly!
                } else if let candId = journal.candidateAppIdentity, runningId == candId {
                    // S3.67: Still-running NEW GUI clicked "Retry Verification" after rollback relaunch failed!
                    // NEVER allow normal launch (`device.attach`/`model.start`); at most re-attempt relaunching restored OLD GUI!
                    if diskMainReadable, let expectedPrevId = journal.previousAppIdentity, diskMainId == expectedPrevId {
                        do {
                            try env.relaunchAppBundle(journal.authorizedCandidatePath, env.relaunchArgs)
                            return .relaunchedPreviousApp(message: "已重新启动旧版本应用，正在切换")
                        } catch {
                            let msg = "当前仍为新版进程而磁盘已回退至旧版，重新启动旧版失败，请退出后手动打开应用：\(CoreError.wrap(error).message)"
                            env.onStatusUpdate(msg)
                            return .blockLaunch(phase: "relaunch_settlement_bundle_mismatch", message: msg)
                        }
                    }
                    let msg = "当前运行的新版应用无权结算旧版回退目标（\(journal.handoffId)），请退出后重新打开旧版应用"
                    env.onStatusUpdate(msg)
                    return .blockLaunch(phase: "relaunch_settlement_bundle_mismatch", message: msg)
                } else {
                    let msg = "当前运行的应用版本身份与待确认旧版回退目标不一致（\(journal.handoffId)），已保留备份"
                    env.onStatusUpdate(msg)
                    return .blockLaunch(phase: "relaunch_settlement_bundle_mismatch", message: msg)
                }
            } else if diskMainReadable, let diskId = diskMainId {
                let diskMainIsCandidate = journal.candidateAppIdentity != nil && diskId == journal.candidateAppIdentity
                let diskMainIsPrevious = journal.previousAppIdentity != nil && diskId == journal.previousAppIdentity

                if !diskMainIsCandidate && !diskMainIsPrevious {
                    // S3.65 / S3.75: Disk holds a READABLE third-party version `X` outside this handoff -> IMMEDIATELY reject with ZERO writes/swaps/deletions!
                    let msg = "目标目录当前为不属于本次更新交接的可读应用版本（\(journal.handoffId)），已拒绝接管、换包与删除"
                    env.onStatusUpdate(msg)
                    return .blockLaunch(phase: "relaunch_settlement_bundle_mismatch", message: msg)
                } else if isPreSwapPhase {
                    // S3.75: Pre-swap `inspecting`/`draining` belongs strictly to the OLD bundle; reject candidate/foreign claims!
                    guard diskMainIsPrevious, runningId == journal.previousAppIdentity else {
                        let msg = "当前运行应用或目标目录版本与换包前交接归属不一致（\(journal.handoffId)），已拒绝接管并保留原状"
                        env.onStatusUpdate(msg)
                        return .blockLaunch(phase: "relaunch_settlement_bundle_mismatch", message: msg)
                    }
                } else if diskMainIsCandidate {
                    guard runningId == journal.candidateAppIdentity else {
                        let msg = "当前运行的应用版本身份与磁盘新版主应用不一致（\(journal.handoffId)），已保留非终态与旧版备份"
                        env.onStatusUpdate(msg)
                        return .blockLaunch(phase: "relaunch_settlement_bundle_mismatch", message: msg)
                    }
                } else {
                    // `diskMainIsPrevious == true`
                    guard runningId == journal.previousAppIdentity else {
                        let msg = "当前运行的应用版本身份与磁盘旧版主应用不一致（\(journal.handoffId)），已保留备份"
                        env.onStatusUpdate(msg)
                        return .blockLaunch(phase: "relaunch_settlement_bundle_mismatch", message: msg)
                    }
                }
            } else {
                // Disk main bundle is genuinely missing/unreadable (or test omitted `readAppBundleIdentity`):
                // Only authorize recovery when `runningId` is a known participant, AND when a reader IS supplied
                // require the preserved previous backup at `previousVersionPath` to be readable as `previousAppIdentity` (`S3.65` / `S3.75`)!
                let isCandidateSettlement = journal.pendingRelaunchSettlement == UpdateHandoffJournal.settlementCandidateAllStopped
                    || journal.pendingRelaunchSettlement == UpdateHandoffJournal.settlementCandidateActiveRelaunch
                if isPreSwapPhase {
                    guard let expectedPrevId = journal.previousAppIdentity, runningId == expectedPrevId else {
                        let msg = "当前运行的应用版本身份与换包前交接旧版归属不一致（\(journal.handoffId)），已拒绝接管并保留原状"
                        env.onStatusUpdate(msg)
                        return .blockLaunch(phase: "relaunch_settlement_bundle_mismatch", message: msg)
                    }
                } else if isCandidateSettlement {
                    guard let expectedCandId = journal.candidateAppIdentity, runningId == expectedCandId else {
                        let msg = "当前运行的应用版本身份与待确认新版目标不一致（\(journal.handoffId)），已保留备份"
                        env.onStatusUpdate(msg)
                        return .blockLaunch(phase: "relaunch_settlement_bundle_mismatch", message: msg)
                    }
                } else {
                    let knownParticipant = (journal.candidateAppIdentity != nil && runningId == journal.candidateAppIdentity)
                        || (journal.previousAppIdentity != nil && runningId == journal.previousAppIdentity)
                    guard knownParticipant else {
                        let msg = "当前运行的应用版本身份不属于本次更新交接参与版本（\(journal.handoffId)），已保留备份"
                        env.onStatusUpdate(msg)
                        return .blockLaunch(phase: "relaunch_settlement_bundle_mismatch", message: msg)
                    }
                }
                if let readIdentity = env.readAppBundleIdentity {
                    let backupValid: Bool
                    if let expectedPrevId = journal.previousAppIdentity,
                       env.pathExists(journal.previousVersionPath),
                       let backupId = try? readIdentity(journal.previousVersionPath) {
                        backupValid = (backupId == expectedPrevId)
                    } else {
                        backupValid = false
                    }
                    guard backupValid else {
                        let msg = "目标目录不可读且缺少可核验的旧版主包备份（\(journal.handoffId)），已拒绝接管与换包"
                        env.onStatusUpdate(msg)
                        return .blockLaunch(phase: "relaunch_settlement_bundle_mismatch", message: msg)
                    }
                }
            }
        }

        let store = UpdateHandoffJournalStore(
            url: env.journalURL,
            allowedBaseDir: env.allowedBaseDir,
            journal: journal,
            alreadyOwnsDiskJournal: true,
            onPersistFailure: { env.onStatusUpdate($0) }
        )

        if journal.coordinatorPid != nil || env.currentProcessCreateTime != nil {
            store.journal.coordinatorPid = UpdateHandoffJournal.isValidProcessID(env.currentProcessPid) ? env.currentProcessPid : nil
            store.journal.coordinatorCreateTime = normalizedCreateTime(env.currentProcessCreateTime)
            do {
                try store.persist()
            } catch {
                let msg = CoreError.wrap(error).message
                env.onStatusUpdate(msg)
                return .blockLaunch(phase: "blocked_unverified", message: msg)
            }
        }
        releaseClaimLockIfHeld()

        // S3.70: Reconcile paired same-`reservationId` cleanup records BEFORE rejecting PID-less pending launches!
        if let reconcileBlocked = await reconcileSameReservationCleanupRecords(store: store, env: env) {
            return reconcileBlocked
        }

        // S3.44 / S3.53 / S3.54 / S3.142: Unified pre-flight rejection of ANY PID-less pending launch record OR
        // unstopped pre-swap active profile missing `previousDaemonPid` BEFORE `verifyRecordedCleanupDaemonsExited`,
        // stop-phase rewrite, `runScopedCleanupOnly`, all-stopped settlement, or partial-stop skip!
        if let unrecorded = UpdateHandoffLiveGate.normalizeAndFindUnrecordedPendingLaunchError(in: &store.journal) {
            store.journal.profiles[unrecorded.index].phase = "blocked_unverified"
            store.journal.profiles[unrecorded.index].error = unrecorded.message
            return block(store: store, env: env, message: unrecorded.message)
        }
        switch UpdateHandoffLiveGate.normalizeMissingOriginalIdentityIfNotStopped(
            in: &store.journal,
            inspectProfileLedger: env.inspectProfileLedger
        ) {
        case .fixedMissingIdentity(_, let msg):
            return block(store: store, env: env, message: msg)
        case .ledgerReadFailed(_, let msg):
            // S3.148: Transient ledger/lock read error on a missing-PID profile MUST block this run (ZERO spawn/cancel/cleanup)
            // WITHOUT pinning `unverifiedMissingPreviousIdentity = true` or overwriting on-disk phase/role so stopped profiles
            // can still reach restricted `--cleanup-only` once readable!
            env.onStatusUpdate(msg)
            return .blockLaunch(phase: "blocked_unverified", message: msg)
        case nil:
            break
        }

        // S3.54 / S3.69: Verify any previously recorded `--cleanup-only` child has exited & unlocked BEFORE running any new cleanup or recovery!
        if let cleanupBlocked = await verifyRecordedCleanupDaemonsExited(store: store, env: env) {
            return cleanupBlocked
        }

        var attemptedCleanupProfiles = Set<String>()

        // S3.20 / S3.32 / S3.40: Dedicated recovery branch for `"headless_boot_reservation"` BEFORE generic `update_handoff`!
        if isHeadlessBootReservation(store.journal) {
            return await recoverHeadlessBootReservation(
                store: store,
                env: env,
                attemptedCleanupProfiles: &attemptedCleanupProfiles
            )
        }

        switch store.journal.phase {
        case "inspecting":
            return await recoverInspecting(store: store, env: env, attemptedCleanupProfiles: &attemptedCleanupProfiles)
        case "draining":
            return await recoverDraining(store: store, env: env, attemptedCleanupProfiles: &attemptedCleanupProfiles)
        case "swapping", "verifying_candidates":
            return await recoverSwappingOrVerifying(store: store, env: env, attemptedCleanupProfiles: &attemptedCleanupProfiles)
        case "rolling_back":
            return await executeRecoveryRollback(
                store: store,
                env: env,
                reason: store.journal.error ?? "继续执行上次中断的更新回退",
                attemptedCleanupProfiles: &attemptedCleanupProfiles
            )
        case "blocked_unverified", "failed":
            return await recoverBlockedOrFailed(store: store, env: env, attemptedCleanupProfiles: &attemptedCleanupProfiles)
        default:
            return block(store: store, env: env, message: "未知更新交接阶段（\(store.journal.phase)），已阻止启动")
        }
    }

    // MARK: Dedicated Branch — `headless_boot_reservation` (`S3.19` / `S3.20` / `S3.32` / `S3.33` / `S3.40`)

    private static func recoverHeadlessBootReservation(
        store: UpdateHandoffJournalStore,
        env: UpdateHandoffRecoveryEnvironment,
        attemptedCleanupProfiles: inout Set<String>
    ) async -> UpdateHandoffBootDecision {
        guard !store.journal.profiles.isEmpty else {
            return block(store: store, env: env, message: "无界面启动预约缺少目标配置，已阻止启动")
        }

        for idx in store.journal.profiles.indices {
            let profile = store.journal.profiles[idx]
            let dir = profile.profileDir
            let profileName = URL(fileURLWithPath: dir).lastPathComponent

            // S3.32: A PID-less reservation with `spawnAttempted != false` (including 2nd-write failure / crash after spawn)
            // MUST be treated as outcome-unknown — NEVER cleared to `cancelled`!
            if profile.candidateDaemonPid == nil && profile.spawnAttempted != false {
                return block(
                    store: store,
                    env: env,
                    message: store.journal.error ?? "启动预约已尝试拉起子进程但未记录进程身份，去向未知，已保持阻断以防止双写"
                )
            }

            let lockInfo: RecoveryLockInspection
            do {
                lockInfo = try env.inspectRuntimeLock(dir)
            } catch {
                return block(store: store, env: env, message: "无界面启动预约恢复期间无法核实运行锁（\(profileName)），已阻止启动")
            }
            if lockInfo.active {
                return block(store: store, env: env, message: store.journal.error ?? "无界面启动预约对应的配置仍持有运行锁，已阻止启动以防止双写")
            }

            var ledgerState: RecoveryProfileLedgerState
            do {
                ledgerState = try env.inspectProfileLedger(dir)
            } catch {
                return block(store: store, env: env, message: "无界面启动预约恢复期间配置账本损坏（\(profileName)），已阻止启动")
            }

            // S3.40 / S3.46: Cold-start scoped `--cleanup-only` attempt when lock is free and stopped profile has pending cleanup!
            if ledgerState.isStopDesired && ledgerState.hasPendingCleanupOrUnverifiedTargets {
                let cleanupAttempt = await attemptScopedCleanupOnlyIfSafe(
                    store: store,
                    idx: idx,
                    env: env,
                    profileDir: dir,
                    attemptedProfiles: &attemptedCleanupProfiles
                )
                if let unverifiedErr = cleanupAttempt.unverifiedChildError {
                    if cleanupAttempt.isRetryableCleanupWait && isRetryableHandoffPhase(store.journal) {
                        env.onStatusUpdate(unverifiedErr)
                        return .blockLaunch(phase: "cleanup_in_progress_retryable", message: unverifiedErr)
                    }
                    return block(store: store, env: env, message: unverifiedErr)
                }
                if let refreshed = cleanupAttempt.refreshed {
                    ledgerState = refreshed
                }
            }

            if ledgerState.hasPendingCleanupOrUnverifiedTargets {
                return block(store: store, env: env, message: "无界面启动预约对应的配置存在未完成或未核实的停止清场（\(profileName)），已阻止启动")
            }

            if let candPid = profile.candidateDaemonPid {
                guard let pid32 = UpdateHandoffJournal.checkedPid32(candPid) else {
                    return block(store: store, env: env, message: "无界面启动预约记录的子进程号无效（\(candPid)），已阻止启动")
                }
                if !env.isProcessExitedVerified(pid32, profile.candidateDaemonCreateTime) {
                    return block(store: store, env: env, message: store.journal.error ?? "无界面启动预约记录的子进程（PID \(candPid)）尚未确认退出，已阻止启动")
                }
            }
        }

        for idx in store.journal.profiles.indices {
            store.journal.profiles[idx].candidateDaemonPid = nil
            store.journal.profiles[idx].candidateDaemonCreateTime = nil
            store.journal.profiles[idx].spawnAttempted = false
            store.journal.profiles[idx].phase = "cancelled"
            store.journal.profiles[idx].error = nil
        }
        do {
            try store.transition(phase: "cancelled", clearError: true)
        } catch {
            return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
        }
        return .allowNormalLaunch(finalPhase: "cancelled", notice: nil)
    }

    // MARK: Phase A — `inspecting`

    private static func recoverInspecting(
        store: UpdateHandoffJournalStore,
        env: UpdateHandoffRecoveryEnvironment,
        attemptedCleanupProfiles: inout Set<String>
    ) async -> UpdateHandoffBootDecision {
        if let blocked = await reconcileProfilesAndStopIntents(store: store, env: env, attemptedCleanupProfiles: &attemptedCleanupProfiles) {
            return blocked
        }
        if let blocked = await verifyStopPreemptedProfilesReleased(store: store, env: env, includePreviousDaemon: true) {
            return blocked
        }
        let allStoppedOrIdle = store.journal.stopIntent &&
            store.journal.profiles.allSatisfy { !$0.wasActiveBeforeHandoff || $0.phase == "stop_preempted" }
        let terminalPhase = allStoppedOrIdle ? "stop_preempted" : "cancelled"
        let msg = allStoppedOrIdle ? "更新恢复时检测到停止指令，已取消更新" : "上次更新准备中断，已取消并保留当前版本"
        do {
            try store.transition(phase: terminalPhase, error: msg)
        } catch {
            return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
        }
        env.cleanupArtifacts(store.journal, false)
        return .allowNormalLaunch(finalPhase: terminalPhase, notice: nil)
    }

    // MARK: Phase B — `draining`

    private static func recoverDraining(
        store: UpdateHandoffJournalStore,
        env: UpdateHandoffRecoveryEnvironment,
        attemptedCleanupProfiles: inout Set<String>
    ) async -> UpdateHandoffBootDecision {
        if let blocked = await reconcileProfilesAndStopIntents(store: store, env: env, attemptedCleanupProfiles: &attemptedCleanupProfiles) {
            return blocked
        }

        var hadRecoverableActive = false
        var cancelledActiveIndices: [Int] = []
        var firstDrainBlockError: String?
        var hadRecoverableCancelPending = false
        var hadExitedActiveNeedingRestart = false
        var hadPreparedRestartBlocked = false
        var hadPreCancelReadError = false
        var hadTemporaryUnverifiedOwnerOrExit = false
        var hadForeignOrUnrecoverableBlock = false

        @MainActor
        func prepareDrainingRecoveryRolesIfSafe() {
            guard !hadForeignOrUnrecoverableBlock else { return }
            for prevIdx in cancelledActiveIndices where store.journal.profiles[prevIdx].phase != "stop_preempted" {
                if store.journal.profiles[prevIdx].phase != "prepared_restart_pending"
                    && store.journal.profiles[prevIdx].phase != "cancel_draining_pending"
                    && store.journal.profiles[prevIdx].phase != "blocked_unverified"
                {
                    store.journal.profiles[prevIdx].phase = "restored_active"
                }
            }
            if hadRecoverableCancelPending || hadExitedActiveNeedingRestart || hadPreparedRestartBlocked || hadTemporaryUnverifiedOwnerOrExit || hadPreCancelReadError || !cancelledActiveIndices.isEmpty {
                store.journal.preSwapPartialPreparedAbort = true
            }
        }

        // Pass 1 (`S3.114` / `S3.115` / `S3.126` / `S3.129` / `S3.132` / `S3.133` / `S3.134` / `S3.143`): Process ALL
        // non-`stop_preempted` profiles FIRST so a subsequent `stop_preempted` failure NEVER clobbers healthy siblings!
        for idx in store.journal.profiles.indices where store.journal.profiles[idx].phase != "stop_preempted" {
            let dir = store.journal.profiles[idx].profileDir
            let profileName = URL(fileURLWithPath: dir).lastPathComponent

            // S3.143: Distinguish protocol-verified `prepared_restart_pending` (PID legitimately cleared after verified exit!)
            // BEFORE any generic lock-read error or foreign-owner check! NEVER mark it `unverifiedMissingPreviousIdentity = true`
            // or overwrite `prepared_restart_pending` — keep `prepared_restart_pending` + `preSwapPartialPreparedAbort = true`,
            // ZERO cancel/terminate on Q, ZERO launch while unreadable/occupied, so retry restarts B ONCE on verified O!
            if store.journal.profiles[idx].phase == "prepared_restart_pending" && store.journal.profiles[idx].wasActiveBeforeHandoff {
                hadRecoverableActive = true
                let prepLock: RecoveryLockInspection
                do {
                    prepLock = try env.inspectRuntimeLock(dir)
                } catch {
                    let msg = "已核实退出待重启配置（\(profileName)）暂时无法核实运行锁，保留待重启状态并阻止启动：\(CoreError.wrap(error).message)"
                    store.journal.profiles[idx].error = msg
                    hadPreparedRestartBlocked = true
                    if firstDrainBlockError == nil { firstDrainBlockError = msg }
                    continue
                }
                if prepLock.active {
                    let ownerDesc = prepLock.ownerPid.map(String.init) ?? "unknown"
                    let msg = "已核实退出待重启配置（\(profileName)）运行锁暂被异主（PID \(ownerDesc)）占用，拒绝撤销、终止或启动并保留待重启状态"
                    store.journal.profiles[idx].error = msg
                    hadPreparedRestartBlocked = true
                    if firstDrainBlockError == nil { firstDrainBlockError = msg }
                    continue
                }
                hadExitedActiveNeedingRestart = true
                continue
            }
            let lockInfo: RecoveryLockInspection
            do {
                lockInfo = try env.inspectRuntimeLock(dir)
            } catch {
                let msg = "排空恢复期间无法核实运行锁（\(profileName)）：\(CoreError.wrap(error).message)"
                if store.journal.profiles[idx].wasActiveBeforeHandoff {
                    if let prevPid = store.journal.profiles[idx].previousDaemonPid,
                       UpdateHandoffJournal.isValidProcessID(prevPid)
                    {
                        // S3.134: `cancelDraining` has NOT been sent yet! NEVER mislabel as `cancel_draining_pending` —
                        // keep original `"draining"` role + original identity so retry verifies owner and sends ONE cancel!
                        store.journal.profiles[idx].error = msg
                        hadPreCancelReadError = true
                    } else {
                        store.journal.profiles[idx].phase = "blocked_unverified"
                        if store.journal.profiles[idx].previousDaemonPid == nil {
                            store.journal.profiles[idx].unverifiedMissingPreviousIdentity = true
                        }
                        store.journal.profiles[idx].error = msg
                        hadForeignOrUnrecoverableBlock = true
                    }
                } else {
                    store.journal.profiles[idx].error = msg
                    hadPreCancelReadError = true
                }
                if firstDrainBlockError == nil { firstDrainBlockError = msg }
                continue
            }

            let needsDrainRecovery = store.journal.profiles[idx].wasActiveBeforeHandoff ||
                store.journal.profiles[idx].phase == "draining" ||
                store.journal.profiles[idx].drainingRequestSent == true ||
                lockInfo.active
            guard needsDrainRecovery else { continue }
            hadRecoverableActive = true

            // Defense-in-depth (`S3.134`): if a sibling ALREADY persisted `restored_active` on disk before a mid-pass crash,
            // verify its live lock owner, active ledger & non-draining IPC directly WITHOUT repeating `cancelDraining`!
            if store.journal.profiles[idx].phase == "restored_active" && store.journal.profiles[idx].wasActiveBeforeHandoff {
                if lockInfo.active && UpdateHandoffLiveGate.matchesRecordedIdentity(
                    lock: lockInfo,
                    pid: store.journal.profiles[idx].previousDaemonPid,
                    createTime: store.journal.profiles[idx].previousDaemonCreateTime
                ) {
                    do {
                        let checkLedger = try env.inspectProfileLedger(dir)
                        if checkLedger.isStopDesired {
                            store.journal.profiles[idx].phase = "stop_preempted"
                            store.journal.profiles[idx].drainingRequestSent = false
                            store.journal.stopIntent = true
                            continue
                        }
                        if checkLedger.desiredState != "draining" && !checkLedger.hasPendingCleanupOrUnverifiedTargets {
                            let health = try? await env.probeDaemonHealth(dir, env.currentAppBundlePath)
                            if let health,
                               health.localReady,
                               health.runtimeLockHeld,
                               health.dbReady,
                               !health.isDraining,
                               !health.stopPreempted
                            {
                                cancelledActiveIndices.append(idx)
                                continue
                            }
                        }
                    } catch {
                        let msg = "复核已恢复活跃配置账本失败（\(profileName)）：\(CoreError.wrap(error).message)"
                        store.journal.profiles[idx].error = msg
                        hadRecoverableCancelPending = true
                        if firstDrainBlockError == nil { firstDrainBlockError = msg }
                        continue
                    }
                    let msg = "已恢复配置仍处于排空或健康检查未通过（\(profileName)），保留待核验职责并阻止启动"
                    store.journal.profiles[idx].phase = "cancel_draining_pending"
                    store.journal.profiles[idx].error = msg
                    hadRecoverableCancelPending = true
                    if firstDrainBlockError == nil { firstDrainBlockError = msg }
                    continue
                }
            }

            if lockInfo.active {
                // S3.114: Strictly verify exact `(previousDaemonPid, previousDaemonCreateTime)` lock ownership
                // BEFORE issuing mutating `cancelDraining` IPC! NEVER send `cancelDraining` to a foreign owner Q
                // or a lock without recorded original identity!
                guard store.journal.profiles[idx].wasActiveBeforeHandoff,
                      UpdateHandoffLiveGate.matchesRecordedIdentity(
                          lock: lockInfo,
                          pid: store.journal.profiles[idx].previousDaemonPid,
                          createTime: store.journal.profiles[idx].previousDaemonCreateTime
                      )
                else {
                    let ownerDesc = lockInfo.ownerPid.map(String.init) ?? "unknown"
                    let msg = "排空恢复发现运行锁归属异主或缺少原进程创建时间（\(profileName)，PID \(ownerDesc)），拒绝发送撤销指令并阻止启动"
                    if store.journal.profiles[idx].wasActiveBeforeHandoff,
                       let prevPid = store.journal.profiles[idx].previousDaemonPid,
                       UpdateHandoffJournal.isValidProcessID(prevPid),
                       normalizedCreateTime(store.journal.profiles[idx].previousDaemonCreateTime) != nil
                    {
                        // S3.133: Known original identity B temporarily occupied by foreign owner Q -> ZERO cancel/terminate on Q,
                        // keep B's original identity & role (preserving healthy A's `restored_active` & `preSwapPartialPreparedAbort`)!
                        store.journal.profiles[idx].error = msg
                        hadTemporaryUnverifiedOwnerOrExit = true
                    } else {
                        store.journal.profiles[idx].phase = "blocked_unverified"
                        if store.journal.profiles[idx].wasActiveBeforeHandoff && store.journal.profiles[idx].previousDaemonPid == nil {
                            store.journal.profiles[idx].unverifiedMissingPreviousIdentity = true
                        }
                        store.journal.profiles[idx].error = msg
                        hadForeignOrUnrecoverableBlock = true
                    }
                    if firstDrainBlockError == nil { firstDrainBlockError = msg }
                    continue
                }

                // S3.154: Unify `pending` handling between normal `recoverDraining` and `recoverPreSwapPartialPreparedAbort`:
                // For an originally-active `pending` profile (whether untouched OR `drainingRequestSent == true` /
                // `prepareRequestSent == true` interrupted before reaching the daemon), inspect live ledger & health FIRST
                // after confirming exact original `(previousDaemonPid, previousDaemonCreateTime)` ownership!
                // If NOT draining and locally healthy -> promote directly to `"restored_active"` with ZERO `cancel_draining`!
                if store.journal.profiles[idx].phase == "pending" {
                    let preLedger: RecoveryProfileLedgerState
                    do {
                        preLedger = try env.inspectProfileLedger(dir)
                    } catch {
                        let msg = "排空恢复复核待处理配置账本失败（\(profileName)）：\(CoreError.wrap(error).message)"
                        store.journal.profiles[idx].error = msg
                        hadPreCancelReadError = true
                        if firstDrainBlockError == nil { firstDrainBlockError = msg }
                        continue
                    }
                    if preLedger.isStopDesired {
                        store.journal.profiles[idx].phase = "stop_preempted"
                        store.journal.profiles[idx].drainingRequestSent = false
                        store.journal.stopIntent = true
                        continue
                    }
                    if preLedger.desiredState != "draining" && !preLedger.hasPendingCleanupOrUnverifiedTargets {
                        let preHealth = try? await env.probeDaemonHealth(dir, env.currentAppBundlePath)
                        if preHealth?.stopPreempted == true {
                            store.journal.profiles[idx].phase = "stop_preempted"
                            store.journal.profiles[idx].drainingRequestSent = false
                            store.journal.stopIntent = true
                            continue
                        }
                        if let preHealth,
                           preHealth.localReady,
                           preHealth.runtimeLockHeld,
                           preHealth.dbReady,
                           !preHealth.isDraining,
                           !preHealth.stopPreempted
                        {
                            store.journal.profiles[idx].phase = "restored_active"
                            store.journal.profiles[idx].drainingRequestSent = false
                            store.journal.profiles[idx].prepareRequestSent = nil
                            store.journal.profiles[idx].error = nil
                            cancelledActiveIndices.append(idx)
                            do {
                                try store.persist()
                            } catch {
                                return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                            }
                            continue
                        }
                        // S3.151: After async `probeDaemonHealth` returned `nil` or non-ready, strictly re-verify
                        // live lock ownership AND stop state BEFORE deciding whether to send `cancel_draining`!
                        let recheckLock: RecoveryLockInspection
                        let recheckLedger: RecoveryProfileLedgerState
                        do {
                            recheckLock = try env.inspectRuntimeLock(dir)
                            recheckLedger = try env.inspectProfileLedger(dir)
                        } catch {
                            let msg = "排空恢复探活后无法复核运行锁或账本（\(profileName)），未发送撤销并保留原职责：\(CoreError.wrap(error).message)"
                            store.journal.profiles[idx].error = msg
                            hadPreCancelReadError = true
                            if firstDrainBlockError == nil { firstDrainBlockError = msg }
                            continue
                        }
                        if recheckLedger.isStopDesired {
                            store.journal.profiles[idx].phase = "stop_preempted"
                            store.journal.profiles[idx].drainingRequestSent = false
                            store.journal.stopIntent = true
                            continue
                        }
                        if !recheckLock.active {
                            guard let prevPid = store.journal.profiles[idx].previousDaemonPid,
                                  let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid),
                                  env.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime)
                            else {
                                let msg = "排空恢复探活后旧后台放锁但尚未证实退出（\(profileName)），保留原身份并阻止启动"
                                store.journal.profiles[idx].error = msg
                                hadTemporaryUnverifiedOwnerOrExit = true
                                if firstDrainBlockError == nil { firstDrainBlockError = msg }
                                continue
                            }
                            store.journal.profiles[idx].phase = "prepared_restart_pending"
                            store.journal.profiles[idx].previousDaemonPid = nil
                            store.journal.profiles[idx].previousDaemonCreateTime = nil
                            store.journal.profiles[idx].drainingRequestSent = false
                            store.journal.profiles[idx].prepareRequestSent = nil
                            store.journal.profiles[idx].error = nil
                            hadExitedActiveNeedingRestart = true
                            continue
                        }
                        guard UpdateHandoffLiveGate.matchesRecordedIdentity(
                            lock: recheckLock,
                            pid: store.journal.profiles[idx].previousDaemonPid,
                            createTime: store.journal.profiles[idx].previousDaemonCreateTime
                        ) else {
                            let ownerDesc = recheckLock.ownerPid.map(String.init) ?? "unknown"
                            let msg = "排空恢复探活后发现运行锁归属已变为异主（\(profileName)，PID \(ownerDesc)），拒绝发送撤销并保留原身份"
                            store.journal.profiles[idx].error = msg
                            hadTemporaryUnverifiedOwnerOrExit = true
                            if firstDrainBlockError == nil { firstDrainBlockError = msg }
                            continue
                        }
                        // Truly untouched `pending` (neither `drainingRequestSent` nor `prepareRequestSent`) whose ledger
                        // is active MUST NOT receive an unsolicited mutating `cancel_draining` when probe returned nil!
                        if store.journal.profiles[idx].drainingRequestSent != true && store.journal.profiles[idx].prepareRequestSent != true {
                            let msg = "未发送排空请求的活跃配置健康探活未通过（\(profileName)），保留原状态且不发送多余撤销"
                            store.journal.profiles[idx].error = msg
                            hadPreCancelReadError = true
                            if firstDrainBlockError == nil { firstDrainBlockError = msg }
                            continue
                        }
                    }
                }

                let cancelOutcome = await invokeCancelDraining(
                    env: env,
                    profileDir: dir,
                    appBundlePath: env.currentAppBundlePath,
                    expectedPid: store.journal.profiles[idx].previousDaemonPid,
                    expectedCreateTime: store.journal.profiles[idx].previousDaemonCreateTime
                )
                if case .preSendFailed(let preErr) = cancelOutcome {
                    // S3.151 / S3.152: Proven ZERO `cancel_draining` bytes written (connect/narrow/peer mismatch)!
                    // Keep original `"draining"` or `"pending" + drainingRequestSent` role (NEVER `cancel_draining_pending`!)
                    // so retry re-verifies exact P and sends the FIRST `cancel_draining`!
                    let msg = "排空恢复发送撤销前连接或对端核验失败（\(profileName)），未写出撤销指令并保留原排空职责：\(preErr.message)"
                    store.journal.profiles[idx].error = msg
                    hadPreCancelReadError = true
                    if firstDrainBlockError == nil { firstDrainBlockError = msg }
                    continue
                }
                let cancelled: Bool = {
                    if case .cancelled = cancelOutcome { return true }
                    return false
                }()
                if cancelled {
                    // S3.114 / S3.115: Re-verify live lock owner AND ledger AFTER `cancelDraining` returns `true`!
                    let postLock: RecoveryLockInspection
                    let postLedger: RecoveryProfileLedgerState
                    do {
                        postLock = try env.inspectRuntimeLock(dir)
                        postLedger = try env.inspectProfileLedger(dir)
                    } catch {
                        let msg = "撤销排空后无法复核运行锁或账本（\(profileName)），已保留待核验并阻止启动"
                        store.journal.profiles[idx].phase = "cancel_draining_pending"
                        store.journal.profiles[idx].error = msg
                        hadRecoverableCancelPending = true
                        if firstDrainBlockError == nil { firstDrainBlockError = msg }
                        continue
                    }
                    if postLedger.isStopDesired {
                        // S3.126: Defer stop-release verification to Pass 2 (`persistBlockImmediately: false`) so
                        // other active siblings finish preserving their recovery roles first!
                        store.journal.profiles[idx].phase = "stop_preempted"
                        store.journal.profiles[idx].drainingRequestSent = false
                        store.journal.stopIntent = true
                        continue
                    }
                    if !postLock.active {
                        // Exited after/during cancel -> verify exit and queue into `prepared_restart_pending` (`S3.115`)!
                        guard let prevPid = store.journal.profiles[idx].previousDaemonPid,
                              let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid),
                              env.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime)
                        else {
                            // S3.133: Known original identity released lock right after cancel but exit probe is transiently `false` ->
                            // keep original identity, keep `"cancel_draining_pending"`, preserve `preSwapPartialPreparedAbort` & healthy siblings!
                            let msg = "撤销排空后旧后台放锁但尚未确认退出（\(profileName)），已保留原身份与恢复职责并阻止启动"
                            store.journal.profiles[idx].phase = "cancel_draining_pending"
                            store.journal.profiles[idx].error = msg
                            hadRecoverableCancelPending = true
                            if firstDrainBlockError == nil { firstDrainBlockError = msg }
                            continue
                        }
                        store.journal.profiles[idx].phase = "prepared_restart_pending"
                        store.journal.profiles[idx].previousDaemonPid = nil
                        store.journal.profiles[idx].previousDaemonCreateTime = nil
                        store.journal.profiles[idx].drainingRequestSent = false
                        store.journal.profiles[idx].prepareRequestSent = nil
                        store.journal.profiles[idx].error = nil
                        hadExitedActiveNeedingRestart = true
                        continue
                    }
                    guard UpdateHandoffLiveGate.matchesRecordedIdentity(
                        lock: postLock,
                        pid: store.journal.profiles[idx].previousDaemonPid,
                        createTime: store.journal.profiles[idx].previousDaemonCreateTime
                    ) else {
                        // S3.133: Known original identity temporarily replaced by foreign owner Q after cancel ->
                        // preserve original identity & `preSwapPartialPreparedAbort` without terminating Q!
                        let msg = "撤销排空后复核发现运行锁暂由异主占用（\(profileName)），已保留原身份与恢复职责并阻止启动"
                        store.journal.profiles[idx].phase = "cancel_draining_pending"
                        store.journal.profiles[idx].error = msg
                        hadRecoverableCancelPending = true
                        if firstDrainBlockError == nil { firstDrainBlockError = msg }
                        continue
                    }
                    if postLedger.desiredState == "draining" || postLedger.hasPendingCleanupOrUnverifiedTargets {
                        let msg = "撤销排空返回成功但账本仍为排空或存在未核实清场（\(profileName)），已保留待核验并阻止启动"
                        store.journal.profiles[idx].phase = "cancel_draining_pending"
                        store.journal.profiles[idx].error = msg
                        hadRecoverableCancelPending = true
                        if firstDrainBlockError == nil { firstDrainBlockError = msg }
                        continue
                    }
                    // S3.126: Record `restored_active` immediately in Pass 1 so even a mid-recovery crash retains recovery role!
                    store.journal.profiles[idx].phase = store.journal.profiles[idx].wasActiveBeforeHandoff ? "restored_active" : "cancelled"
                    store.journal.profiles[idx].drainingRequestSent = false
                    store.journal.profiles[idx].error = nil
                    if store.journal.profiles[idx].wasActiveBeforeHandoff {
                        cancelledActiveIndices.append(idx)
                    }
                    do {
                        try store.persist()
                    } catch {
                        return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                    }
                    continue
                }
                let recheck: RecoveryLockInspection
                do {
                    recheck = try env.inspectRuntimeLock(dir)
                } catch {
                    // S3.126: Original lock owner P ALREADY passed strict pre-cancel verification; `cancelDraining` reply
                    // was lost and `inspectRuntimeLock` threw transiently! NEVER drop recovery duty into generic `blocked_unverified`!
                    // Keep `"cancel_draining_pending"` (preserving original `(previousDaemonPid, previousDaemonCreateTime)`) +
                    // `preSwapPartialPreparedAbort = true` so next boot re-verifies exact P, active ledger & live IPC!
                    let msg = "撤销排空丢回包后无法复核运行锁（\(profileName)），已保留待核验职责并阻止启动"
                    store.journal.profiles[idx].phase = "cancel_draining_pending"
                    store.journal.profiles[idx].error = msg
                    hadRecoverableCancelPending = true
                    if firstDrainBlockError == nil { firstDrainBlockError = msg }
                    continue
                }
                guard let prevPid = store.journal.profiles[idx].previousDaemonPid,
                      let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid)
                else {
                    let msg = "旧后台进程号无效或缺失（\(profileName)），已阻止启动"
                    store.journal.profiles[idx].phase = "blocked_unverified"
                    if store.journal.profiles[idx].wasActiveBeforeHandoff && store.journal.profiles[idx].previousDaemonPid == nil {
                        store.journal.profiles[idx].unverifiedMissingPreviousIdentity = true
                    }
                    store.journal.profiles[idx].error = msg
                    hadForeignOrUnrecoverableBlock = true
                    if firstDrainBlockError == nil { firstDrainBlockError = msg }
                    continue
                }
                let exited = env.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime)
                if !recheck.active && exited {
                    // S3.115: Previously-active non-stopped profile exited cleanly during/before cancel ->
                    // MUST queue into `prepared_restart_pending` so ONLY it is restored on verified OLD bundle O!
                    if store.journal.profiles[idx].wasActiveBeforeHandoff {
                        store.journal.profiles[idx].phase = "prepared_restart_pending"
                        store.journal.profiles[idx].previousDaemonPid = nil
                        store.journal.profiles[idx].previousDaemonCreateTime = nil
                        store.journal.profiles[idx].drainingRequestSent = false
                        store.journal.profiles[idx].prepareRequestSent = nil
                        store.journal.profiles[idx].error = nil
                        hadExitedActiveNeedingRestart = true
                    } else {
                        store.journal.profiles[idx].phase = "cancelled"
                        store.journal.profiles[idx].drainingRequestSent = false
                        store.journal.profiles[idx].error = nil
                    }
                    do {
                        try store.persist()
                    } catch {
                        return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                    }
                    continue
                }
                // S3.97 / S3.133: When `cancelDraining` failed/timed out and known original identity exists (whether still
                // holding lock, transiently unlocked-not-yet-exited, or temporarily replaced by foreign owner Q):
                // preserve `"cancel_draining_pending"` + original `(prevPid, prevCT)` + `preSwapPartialPreparedAbort = true`!
                if store.journal.profiles[idx].wasActiveBeforeHandoff
                    && normalizedCreateTime(store.journal.profiles[idx].previousDaemonCreateTime) != nil
                {
                    let msg = "无法确认取消旧后台排空结果且未能证实退出或锁归属异常（\(profileName)），已保留原身份与待核验职责并阻止启动"
                    store.journal.profiles[idx].phase = "cancel_draining_pending"
                    store.journal.profiles[idx].error = msg
                    hadRecoverableCancelPending = true
                    if firstDrainBlockError == nil { firstDrainBlockError = msg }
                    continue
                }
                let msg = "无法将旧后台从排空状态恢复且未能确认运行锁释放，已阻止启动"
                store.journal.profiles[idx].phase = "blocked_unverified"
                store.journal.profiles[idx].error = "无法取消旧后台排空状态且运行锁仍被占用"
                hadForeignOrUnrecoverableBlock = true
                if firstDrainBlockError == nil { firstDrainBlockError = msg }
                continue
            } else {
                // S3.129 / S3.132: Strictly distinguish already-verified `prepared_restart_pending` (protocol-cleared PID)
                // from an original `draining` / `pending` / `cancel_draining_pending` entry missing `previousDaemonPid`!
                // An empty lock WITHOUT a verified exited original PID MUST NEVER be treated as verified exit!
                if store.journal.profiles[idx].wasActiveBeforeHandoff {
                    if store.journal.profiles[idx].phase == "prepared_restart_pending" {
                        hadExitedActiveNeedingRestart = true
                        continue
                    }
                    guard let prevPid = store.journal.profiles[idx].previousDaemonPid,
                          let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid)
                    else {
                        let msg = "原活跃排空配置（\(profileName)）缺少旧后台进程号，空锁不能证明原进程已退出，已阻止重启与清理"
                        store.journal.profiles[idx].phase = "blocked_unverified"
                        if store.journal.profiles[idx].previousDaemonPid == nil {
                            store.journal.profiles[idx].unverifiedMissingPreviousIdentity = true
                        }
                        store.journal.profiles[idx].error = msg
                        hadForeignOrUnrecoverableBlock = true
                        if firstDrainBlockError == nil { firstDrainBlockError = msg }
                        continue
                    }
                    let prevCt = store.journal.profiles[idx].previousDaemonCreateTime
                    if !env.isProcessExitedVerified(prevPid32, prevCt) {
                        let msg = "未能确认旧后台进程已退出（\(profileName)），已阻止启动以防止双写"
                        if normalizedCreateTime(prevCt) != nil {
                            // S3.133: Known original identity unlocked & exit probe transiently `false` -> keep role & identity!
                            store.journal.profiles[idx].error = "旧后台进程尚未确认退出"
                            hadTemporaryUnverifiedOwnerOrExit = true
                        } else {
                            store.journal.profiles[idx].phase = "blocked_unverified"
                            store.journal.profiles[idx].error = "旧后台进程尚未确认退出"
                            hadForeignOrUnrecoverableBlock = true
                        }
                        if firstDrainBlockError == nil { firstDrainBlockError = msg }
                        continue
                    }
                    // S3.115: Verified exited & unlocked originally-active non-stopped profile -> `prepared_restart_pending`!
                    store.journal.profiles[idx].phase = "prepared_restart_pending"
                    store.journal.profiles[idx].previousDaemonPid = nil
                    store.journal.profiles[idx].previousDaemonCreateTime = nil
                    store.journal.profiles[idx].drainingRequestSent = false
                    store.journal.profiles[idx].prepareRequestSent = nil
                    store.journal.profiles[idx].error = nil
                    hadExitedActiveNeedingRestart = true
                } else {
                    store.journal.profiles[idx].phase = "cancelled"
                    store.journal.profiles[idx].drainingRequestSent = false
                    store.journal.profiles[idx].error = nil
                }
            }
        }

        // Pass 2 (`S3.126` / `S3.136`): Verify ALL `stop_preempted` profiles with `persistBlockImmediately: false` so a failing
        // stop-preempted profile D NEVER overwrites disk without `preSwapPartialPreparedAbort = true` & B's `restored_active`!
        let stopVerifier = makeVerifier(from: env)
        for idx in store.journal.profiles.indices where store.journal.profiles[idx].phase == "stop_preempted" {
            if let outcome = await UpdateHandoffLiveGate.verifyProfileStoppedAndUnlockedDetailed(
                store: store,
                verifier: stopVerifier,
                idx: idx,
                includePreviousDaemon: true,
                requireCleanupComplete: true,
                persistBlockImmediately: false,
                preserveRetryableHandoffOnPendingCleanup: shouldPreserveHandoffPhaseOnPendingCleanup(store.journal)
            ) {
                if outcome.retryableCleanupPending && firstDrainBlockError == nil {
                    if !cancelledActiveIndices.isEmpty {
                        prepareDrainingRecoveryRolesIfSafe()
                        store.persistTerminalBestEffort(phase: "blocked_unverified", error: outcome.error)
                    }
                    env.onStatusUpdate(outcome.error)
                    return .blockLaunch(phase: "cleanup_in_progress_retryable", message: outcome.error)
                }
                if firstDrainBlockError == nil { firstDrainBlockError = outcome.error }
                prepareDrainingRecoveryRolesIfSafe()
                store.persistTerminalBestEffort(phase: "blocked_unverified", error: firstDrainBlockError ?? outcome.error)
            }
        }

        if let drainErr = firstDrainBlockError {
            // S3.134 / S3.133 / S3.143: If NO sibling has been cancelled/exited/prepared-restart-blocked yet and the only
            // issue is a pre-cancel read error or temporary foreign/exit check with intact known identities, keep `draining`!
            if !hadForeignOrUnrecoverableBlock
                && !hadPreparedRestartBlocked
                && cancelledActiveIndices.isEmpty
                && !hadRecoverableCancelPending
                && !hadExitedActiveNeedingRestart
                && (hadPreCancelReadError || hadTemporaryUnverifiedOwnerOrExit)
            {
                env.onStatusUpdate(drainErr)
                return .blockLaunch(phase: "blocked_unverified", message: drainErr)
            }
            prepareDrainingRecoveryRolesIfSafe()
            return block(store: store, env: env, message: drainErr)
        }

        // S3.115: At least one originally-active non-stopped profile had already exited while healthy siblings were
        // cancelled cleanly -> transition into dedicated `recoverPreSwapPartialPreparedAbort` so ONLY the exited
        // `prepared_restart_pending` profile(s) are restarted on verified OLD bundle O while healthy siblings stay untouched!
        if hadExitedActiveNeedingRestart {
            prepareDrainingRecoveryRolesIfSafe()
            do {
                try store.transition(phase: "blocked_unverified", error: "排空恢复发现原活跃旧后台已退出，正在旧版本上恢复运行")
            } catch {
                return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
            }
            return await recoverPreSwapPartialPreparedAbort(
                store: store,
                env: env,
                attemptedCleanupProfiles: &attemptedCleanupProfiles
            )
        }

        // Prepare recovery metadata in memory BEFORE final stop-preempted wait so any block inside it preserves roles (`S3.126` / `S3.134`)!
        if !cancelledActiveIndices.isEmpty {
            prepareDrainingRecoveryRolesIfSafe()
        }
        if let blocked = await verifyStopPreemptedProfilesReleased(
            store: store,
            env: env,
            includePreviousDaemon: true,
            preserveProfileRolesOnReadError: true
        ) {
            if !cancelledActiveIndices.isEmpty,
               case .blockLaunch(let blkPhase, let blkMsg) = blocked,
               blkPhase != "cleanup_in_progress_retryable"
            {
                store.persistTerminalBestEffort(phase: "blocked_unverified", error: blkMsg)
            }
            return blocked
        }

        // S3.125 / S3.133: Strictly SYNCHRONOUS (zero `await`!) post-wait liveness recheck of EVERY originally-active non-stopped
        // profile RIGHT BEFORE writing terminal `cancelled` & cleaning up! Catches any sibling B that crashed & released
        // `runtime.lock` (or lost lock to a foreign owner) during later `await cancelDraining(A)` or `stop_preempted` waits!
        var syncRecheckBlockErr: String?
        var syncRecheckUnrecoverable = false
        for idx in store.journal.profiles.indices where store.journal.profiles[idx].wasActiveBeforeHandoff {
            if store.journal.profiles[idx].phase == "stop_preempted" { continue }
            let dir = store.journal.profiles[idx].profileDir
            let profileName = URL(fileURLWithPath: dir).lastPathComponent
            let syncLedger: RecoveryProfileLedgerState
            let syncLock: RecoveryLockInspection
            do {
                syncLedger = try env.inspectProfileLedger(dir)
                syncLock = try env.inspectRuntimeLock(dir)
            } catch {
                let msg = "排空恢复终态前同步复核配置状态失败（\(profileName)）：\(CoreError.wrap(error).message)"
                store.journal.profiles[idx].phase = "cancel_draining_pending"
                store.journal.profiles[idx].error = msg
                hadRecoverableCancelPending = true
                if syncRecheckBlockErr == nil { syncRecheckBlockErr = msg }
                continue
            }
            if syncLedger.commandSeq > store.journal.profiles[idx].initialCommandSeq {
                store.journal.profiles[idx].initialCommandSeq = syncLedger.commandSeq
            }
            if syncLedger.isStopDesired {
                store.journal.profiles[idx].phase = "stop_preempted"
                store.journal.profiles[idx].drainingRequestSent = false
                store.journal.stopIntent = true
                if syncRecheckBlockErr == nil {
                    syncRecheckBlockErr = "排空恢复终态前检测到配置收到停止指令（\(profileName)），已阻止提前清理"
                }
                continue
            }
            if syncLedger.desiredState == "draining" || syncLedger.hasPendingCleanupOrUnverifiedTargets {
                let msg = "排空恢复终态前检测到配置仍为排空或存在未核实清场（\(profileName)），已保留待核验职责"
                store.journal.profiles[idx].phase = "cancel_draining_pending"
                store.journal.profiles[idx].error = msg
                hadRecoverableCancelPending = true
                if syncRecheckBlockErr == nil { syncRecheckBlockErr = msg }
                continue
            }
            if !syncLock.active {
                if let prevPid = store.journal.profiles[idx].previousDaemonPid,
                   let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid)
                {
                    if env.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime) {
                        store.journal.profiles[idx].phase = "prepared_restart_pending"
                        store.journal.profiles[idx].previousDaemonPid = nil
                        store.journal.profiles[idx].previousDaemonCreateTime = nil
                        store.journal.profiles[idx].drainingRequestSent = false
                        store.journal.profiles[idx].prepareRequestSent = nil
                        store.journal.profiles[idx].error = nil
                        hadExitedActiveNeedingRestart = true
                    } else if normalizedCreateTime(store.journal.profiles[idx].previousDaemonCreateTime) != nil {
                        // S3.133: Known original identity released lock right before terminal commit while exit probe
                        // is transiently `false` -> keep B's original identity, healthy A's `restored_active`, and `preSwapPartialPreparedAbort`!
                        let msg = "排空恢复终态前发现旧后台刚放锁但尚未证实退出（\(profileName)），已保留原身份与恢复职责并阻止清理"
                        if store.journal.profiles[idx].phase != "restored_active" {
                            store.journal.profiles[idx].phase = "cancel_draining_pending"
                        }
                        store.journal.profiles[idx].error = msg
                        hadRecoverableCancelPending = true
                        if syncRecheckBlockErr == nil { syncRecheckBlockErr = msg }
                    } else {
                        let msg = "排空恢复终态前发现旧后台放锁且缺少创建时间无法证实退出（\(profileName)），已阻止清理与放行"
                        store.journal.profiles[idx].phase = "blocked_unverified"
                        store.journal.profiles[idx].error = msg
                        syncRecheckUnrecoverable = true
                        if syncRecheckBlockErr == nil { syncRecheckBlockErr = msg }
                    }
                } else {
                    let msg = "排空恢复终态前发现旧后台放锁且缺少旧后台进程号（\(profileName)），已阻止清理与放行"
                    store.journal.profiles[idx].phase = "blocked_unverified"
                    if store.journal.profiles[idx].previousDaemonPid == nil {
                        store.journal.profiles[idx].unverifiedMissingPreviousIdentity = true
                    }
                    store.journal.profiles[idx].error = msg
                    syncRecheckUnrecoverable = true
                    if syncRecheckBlockErr == nil { syncRecheckBlockErr = msg }
                }
                continue
            }
            if !UpdateHandoffLiveGate.matchesRecordedIdentity(
                lock: syncLock,
                pid: store.journal.profiles[idx].previousDaemonPid,
                createTime: store.journal.profiles[idx].previousDaemonCreateTime
            ) {
                if let prevPid = store.journal.profiles[idx].previousDaemonPid,
                   UpdateHandoffJournal.isValidProcessID(prevPid),
                   normalizedCreateTime(store.journal.profiles[idx].previousDaemonCreateTime) != nil
                {
                    // S3.133: Known original identity temporarily replaced by foreign owner Q -> ZERO cancel/terminate on Q,
                    // keep B's original identity, healthy A's `restored_active`, and `preSwapPartialPreparedAbort = true`!
                    let msg = "排空恢复终态前发现运行锁暂由异主占用（\(profileName)），已保留原身份与恢复职责并阻止清理"
                    if store.journal.profiles[idx].phase != "restored_active" {
                        store.journal.profiles[idx].phase = "cancel_draining_pending"
                    }
                    store.journal.profiles[idx].error = msg
                    hadRecoverableCancelPending = true
                    if syncRecheckBlockErr == nil { syncRecheckBlockErr = msg }
                } else {
                    let msg = "排空恢复终态前发现缺少有效原身份且运行锁归属异主（\(profileName)），已阻止清理与放行"
                    store.journal.profiles[idx].phase = "blocked_unverified"
                    if store.journal.profiles[idx].previousDaemonPid == nil {
                        store.journal.profiles[idx].unverifiedMissingPreviousIdentity = true
                    }
                    store.journal.profiles[idx].error = msg
                    syncRecheckUnrecoverable = true
                    if syncRecheckBlockErr == nil { syncRecheckBlockErr = msg }
                }
                continue
            }
        }
        if let err = syncRecheckBlockErr {
            if syncRecheckUnrecoverable {
                store.journal.preSwapPartialPreparedAbort = nil
            } else {
                prepareDrainingRecoveryRolesIfSafe()
            }
            return block(store: store, env: env, message: err)
        }
        if hadExitedActiveNeedingRestart {
            prepareDrainingRecoveryRolesIfSafe()
            do {
                try store.transition(phase: "blocked_unverified", error: "排空恢复终态复核发现原活跃旧后台已退出，正在旧版本上恢复运行")
            } catch {
                return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
            }
            return await recoverPreSwapPartialPreparedAbort(
                store: store,
                env: env,
                attemptedCleanupProfiles: &attemptedCleanupProfiles
            )
        }

        let activeProfiles = store.journal.profiles.filter(\.wasActiveBeforeHandoff)
        let allActiveStopped = !activeProfiles.isEmpty && activeProfiles.allSatisfy { $0.phase == "stop_preempted" }
        let terminalPhase = (store.journal.stopIntent && (!hadRecoverableActive || allActiveStopped)) ? "stop_preempted" : "cancelled"
        let msg = terminalPhase == "stop_preempted"
            ? "排空恢复时检测到停止指令，已禁止复活后台"
            : "上次更新排空中断，已恢复原后台运行"
        for idx in cancelledActiveIndices where store.journal.profiles[idx].phase == "restored_active" {
            store.journal.profiles[idx].phase = "cancelled"
        }
        do {
            try store.transition(phase: terminalPhase, error: msg) { journal in
                journal.preSwapPartialPreparedAbort = nil
            }
        } catch {
            return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
        }
        env.cleanupArtifacts(store.journal, true)
        return .allowNormalLaunch(finalPhase: terminalPhase, notice: nil)
    }

    // MARK: Phase C — `swapping` / `verifying_candidates` (`S3.32` / `S3.37` / `S3.38` / `S3.39`)

    private static func resolveCandidateManifestPath(
        journal: UpdateHandoffJournal,
        env: UpdateHandoffRecoveryEnvironment
    ) -> String {
        if !journal.candidateManifestPath.isEmpty && env.pathExists(journal.candidateManifestPath) {
            return journal.candidateManifestPath
        }
        return URL(fileURLWithPath: journal.authorizedCandidatePath)
            .appendingPathComponent("Contents/Resources/Executor/runtime-manifest.json")
            .path
    }

    private static func recoverSwappingOrVerifying(
        store: UpdateHandoffJournalStore,
        env: UpdateHandoffRecoveryEnvironment,
        attemptedCleanupProfiles: inout Set<String>
    ) async -> UpdateHandoffBootDecision {
        if let blocked = await reconcileProfilesAndStopIntents(store: store, env: env, attemptedCleanupProfiles: &attemptedCleanupProfiles) {
            return blocked
        }

        // S3.39: Reject indistinguishable previous/candidate bundle identities fail-closed!
        if hasIndistinguishableBundleIdentities(store.journal) {
            return block(store: store, env: env, message: "交接日志中旧版与候选主应用身份完全相同，无法安全判定交换方向，已阻止启动")
        }

        // 1. Offline-decoupled candidate bundle, executor manifest AND main `AppBundleIdentity` verification (`S3.39`)!
        let targetAppPath = store.journal.authorizedCandidatePath
        let candidateManifestPath = resolveCandidateManifestPath(journal: store.journal, env: env)
        let targetIsVerifiedCandidate = bundleMatchesExpected(
            appPath: targetAppPath,
            manifestPath: candidateManifestPath,
            expectedDigest: store.journal.candidateAnchorRootDigest,
            expectedIdentity: store.journal.candidateAppIdentity,
            forbiddenOtherIdentity: store.journal.previousAppIdentity,
            env: env
        )
        if !targetIsVerifiedCandidate {
            let reason = "候选应用缺失、版本身份不匹配或完整性校验失败"
            do {
                try store.transition(phase: "rolling_back", error: reason)
            } catch {
                return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
            }
            return await executeRecoveryRollback(
                store: store,
                env: env,
                reason: reason,
                attemptedCleanupProfiles: &attemptedCleanupProfiles
            )
        }

        // 2. Identify active profiles requiring candidate launch / live identity & health verification.
        //    S3.50: Re-verify running GUI path & identity BEFORE any candidate settlement or backup deletion!
        if let mismatch = verifyRunningGuiForCandidateSettlement(
            journal: store.journal,
            env: env,
            requireCandidateIdentity: true
        ) {
            return mismatch
        }
        let activeIndices = store.journal.profiles.indices.filter { store.journal.profiles[$0].wasActiveBeforeHandoff }

        // Idle direct swap (`S3.08` / `S3.28`) — no active profiles existed before handoff.
        if activeIndices.isEmpty {
            do {
                try store.transition(phase: "committed", clearError: true) { journal in
                    journal.pendingRelaunchSettlement = nil
                }
            } catch {
                return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
            }
            env.cleanupArtifacts(store.journal, true)
            return .allowNormalLaunch(finalPhase: "committed", notice: nil)
        }

        // If every previously-active profile is stop-preempted (including deferred `S3.38` relaunch settlement once NEW GUI boots!):
        // verify exit, unlock & cleanup (with convergence!), clear `pendingRelaunchSettlement`, persist terminal `stop_preempted`, THEN clean backup!
        if activeIndices.allSatisfy({ store.journal.profiles[$0].phase == "stop_preempted" }) {
            if let blocked = await verifyStopPreemptedProfilesReleased(store: store, env: env, includePreviousDaemon: true) {
                return blocked
            }
            do {
                try store.transition(phase: "stop_preempted", error: "交接恢复期间检测到停止指令，已确认新版本并禁止复活后台") { journal in
                    journal.pendingRelaunchSettlement = nil
                }
            } catch {
                return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
            }
            env.cleanupArtifacts(store.journal, true)
            return .allowNormalLaunch(finalPhase: "stop_preempted", notice: nil)
        }

        if store.journal.phase == "swapping" {
            do {
                try store.transition(phase: "verifying_candidates")
            } catch {
                return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
            }
        }

        // 3. Verify or launch candidate Daemon for each non-preempted active profile (offline-decoupled).
        for idx in activeIndices {
            if store.journal.profiles[idx].phase == "stop_preempted" {
                continue
            }
            let dir = store.journal.profiles[idx].profileDir

            do {
                if try env.isProfileStopPreempted(dir) {
                    store.journal.profiles[idx].phase = "stop_preempted"
                    store.journal.stopIntent = true
                    if let blocked = await terminateAndVerifyProfileLockReleased(
                        store: store,
                        env: env,
                        idx: idx,
                        includePreviousDaemon: true,
                        requireCleanupComplete: true
                    ) {
                        return blocked
                    }
                    try store.persist()
                    continue
                }
            } catch {
                return block(store: store, env: env, message: "候选验证期间状态账本损坏，已阻止启动")
            }

            // S3.37: NEVER blindly skip historical `candidate_ready`! Re-verify live lock owner `(candPid, candCT)` + health!
            if store.journal.profiles[idx].phase == "candidate_ready" {
                let liveLock: RecoveryLockInspection
                do {
                    liveLock = try env.inspectRuntimeLock(dir)
                } catch {
                    return block(store: store, env: env, message: "复核已就绪候选运行锁失败，已阻止提交并保留备份")
                }
                if !liveLock.active {
                    // Candidate exited after crash -> MUST NOT commit & delete old backup; roll back!
                    store.journal.profiles[idx].phase = "failed"
                    store.journal.profiles[idx].error = "曾就绪的候选后台已退出"
                    let reason = "恢复核验发现曾就绪候选后台已退出，正在回退旧版本"
                    do {
                        try store.transition(phase: "rolling_back", error: reason)
                    } catch {
                        return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                    }
                    return await executeRecoveryRollback(
                        store: store,
                        env: env,
                        reason: reason,
                        attemptedCleanupProfiles: &attemptedCleanupProfiles
                    )
                }
                guard UpdateHandoffLiveGate.matchesRecordedIdentity(
                    lock: liveLock,
                    pid: store.journal.profiles[idx].candidateDaemonPid,
                    createTime: store.journal.profiles[idx].candidateDaemonCreateTime
                ) else {
                    // Foreign lock owner -> NEVER commit, NEVER blind-kill foreign owner, block!
                    store.journal.profiles[idx].phase = "blocked_unverified"
                    store.journal.profiles[idx].error = "曾就绪候选的运行锁归属与记录身份不符"
                    return block(store: store, env: env, message: "复核曾就绪候选时发现运行锁归属异主，已阻止提交并保留备份")
                }
                let liveHealth = try? await env.probeDaemonHealth(dir, targetAppPath)
                if liveHealth == nil
                    && store.journal.pendingRelaunchSettlement == UpdateHandoffJournal.settlementCandidateActiveRelaunch
                {
                    // S3.86 (symmetric with S3.77): During post-swap NEW-GUI settlement (`candidate_active_relaunch`),
                    // live `runtime.lock` EXACTLY matches our already-ready candidate `(candidateDaemonPid, candidateDaemonCreateTime)`!
                    // A transient IPC probe unavailability (`probeDaemonHealth == nil`) MUST NOT mark `failed`, trigger
                    // `rolling_back`, or terminate a healthy candidate — keep `verifying_candidates` + `candidate_active_relaunch`
                    // + `candidate_ready` intact and return a retryable block!
                    let msg = "已核实新版候选后台运行锁归属，但健康探活暂时未响应，请重试完成更新确认"
                    env.onStatusUpdate(msg)
                    return .blockLaunch(phase: "relaunch_settlement_probe_retryable", message: msg)
                }
                if liveHealth?.stopPreempted == true {
                    store.journal.profiles[idx].phase = "stop_preempted"
                    store.journal.stopIntent = true
                    if let blocked = await terminateAndVerifyProfileLockReleased(
                        store: store,
                        env: env,
                        idx: idx,
                        includePreviousDaemon: true,
                        requireCleanupComplete: true
                    ) {
                        return blocked
                    }
                    do { try store.persist() } catch {
                        return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                    }
                    continue
                }
                // S3.139: Check explicit local fault (`localError` / `!localReady` / `!runtimeLockHeld` / `!dbReady` /
                // unreclaimed endpoints) BEFORE pure `isDraining` so draining NEVER masks a real local fault!
                let trimmedCandLocalErr = liveHealth?.localError?.trimmingCharacters(in: .whitespacesAndNewlines)
                let hasCandLocalError = trimmedCandLocalErr.map { !$0.isEmpty } ?? false
                let hasCandExplicitFault = liveHealth == nil
                    || hasCandLocalError
                    || liveHealth?.localReady != true
                    || liveHealth?.runtimeLockHeld != true
                    || liveHealth?.dbReady != true
                    || ((liveHealth?.hasLiveHerdrTerminals == true) && liveHealth?.endpointsReclaimed != true)
                if hasCandExplicitFault {
                    let faultDetail = hasCandLocalError ? (trimmedCandLocalErr ?? "曾就绪候选健康复核未通过") : "曾就绪候选健康复核未通过"
                    store.journal.profiles[idx].phase = "failed"
                    store.journal.profiles[idx].error = faultDetail
                    let reason = "恢复复核发现候选后台明确健康故障：\(faultDetail)"
                    do {
                        try store.transition(phase: "rolling_back", error: reason)
                    } catch {
                        return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                    }
                    return await executeRecoveryRollback(
                        store: store,
                        env: env,
                        reason: reason,
                        attemptedCleanupProfiles: &attemptedCleanupProfiles
                    )
                }
                if liveHealth?.isDraining == true {
                    // S3.99 / S3.139: Pure `draining == true` (no stop & no explicit local fault) MUST NEVER count as ready/committed!
                    if store.journal.pendingRelaunchSettlement == UpdateHandoffJournal.settlementCandidateActiveRelaunch {
                        let msg = "新版候选后台仍在退出排空态，暂不提交更新并保留备份，请稍后重试确认"
                        env.onStatusUpdate(msg)
                        return .blockLaunch(phase: "relaunch_settlement_probe_retryable", message: msg)
                    }
                    store.journal.profiles[idx].phase = "failed"
                    store.journal.profiles[idx].error = "曾就绪候选仍处于排空态，未完成本地就绪"
                    let reason = "恢复复核发现候选后台仍处于排空态，正在回退旧版本"
                    do {
                        try store.transition(phase: "rolling_back", error: reason)
                    } catch {
                        return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                    }
                    return await executeRecoveryRollback(
                        store: store,
                        env: env,
                        reason: reason,
                        attemptedCleanupProfiles: &attemptedCleanupProfiles
                    )
                }
                continue
            }

            // S3.32: NEVER spawn a second candidate when a prior launch persisted `launching_candidate` / `candidateDaemonLaunchPending` without recording PID!
            if store.journal.profiles[idx].candidateDaemonPid == nil
                && (store.journal.profiles[idx].candidateDaemonLaunchPending == true || store.journal.profiles[idx].phase == "launching_candidate")
            {
                let errMsg = "上次交接在启动候选后台期间中断且未记录进程身份，已阻断以防止双写"
                store.journal.profiles[idx].phase = "blocked_unverified"
                store.journal.profiles[idx].error = errMsg
                return block(store: store, env: env, message: errMsg)
            }

            let lockInfo: RecoveryLockInspection
            do {
                lockInfo = try env.inspectRuntimeLock(dir)
            } catch {
                return block(store: store, env: env, message: "候选验证期间无法核实运行锁，已阻止启动")
            }

            if !lockInfo.active {
                if let existingCandPid = store.journal.profiles[idx].candidateDaemonPid {
                    guard let candPid32 = UpdateHandoffJournal.checkedPid32(existingCandPid) else {
                        return block(store: store, env: env, message: "候选后台进程号无效（\(existingCandPid)），已阻止启动")
                    }
                    if env.isProcessExitedVerified(candPid32, store.journal.profiles[idx].candidateDaemonCreateTime) {
                        store.journal.profiles[idx].phase = "failed"
                        store.journal.profiles[idx].error = "候选后台在就绪前退出"
                        let reason = "候选后台异常退出，正在回退旧版本"
                        do {
                            try store.transition(phase: "rolling_back", error: reason)
                        } catch {
                            return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                        }
                        return await executeRecoveryRollback(
                            store: store,
                            env: env,
                            reason: reason,
                            attemptedCleanupProfiles: &attemptedCleanupProfiles
                        )
                    }
                } else {
                    // Phase 1 (`S3.32`): Persist `launching_candidate` + `candidateDaemonLaunchPending = true` BEFORE spawn!
                    store.journal.profiles[idx].phase = "launching_candidate"
                    store.journal.profiles[idx].candidateDaemonLaunchPending = true
                    do {
                        try store.persist()
                    } catch {
                        return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                    }
                    let launched: RecoverySpawnedDaemon
                    do {
                        launched = try env.spawnDaemon(
                            dir,
                            targetAppPath,
                            candidateManifestPath,
                            store.journal.candidateAnchorRootDigest
                        )
                    } catch {
                        store.journal.profiles[idx].candidateDaemonLaunchPending = false
                        store.journal.profiles[idx].phase = "failed"
                        store.journal.profiles[idx].error = CoreError.wrap(error).message
                        let reason = "候选后台启动失败，正在回退旧版本"
                        do {
                            try store.transition(phase: "rolling_back", error: reason)
                        } catch {
                            return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                        }
                        return await executeRecoveryRollback(
                            store: store,
                            env: env,
                            reason: reason,
                            attemptedCleanupProfiles: &attemptedCleanupProfiles
                        )
                    }
                    // Phase 2 (`S3.32`): Persist `(candidateDaemonPid, candidateDaemonCreateTime, candidateDaemonLaunchPending = false)` IMMEDIATELY!
                    store.journal.profiles[idx].candidateDaemonPid = Int(launched.pid)
                    store.journal.profiles[idx].candidateDaemonCreateTime = launched.processCreateTime
                    store.journal.profiles[idx].candidateDaemonLaunchPending = false
                    do {
                        try store.persist()
                    } catch {
                        return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                    }
                }
            } else {
                if store.journal.profiles[idx].candidateDaemonPid == nil {
                    if let prevPid = store.journal.profiles[idx].previousDaemonPid,
                       UpdateHandoffLiveGate.matchesRecordedIdentity(
                           lock: lockInfo,
                           pid: prevPid,
                           createTime: store.journal.profiles[idx].previousDaemonCreateTime
                       )
                    {
                        let releaseDeadline = Date().addingTimeInterval(env.lockReleaseTimeoutSeconds)
                        var released = false
                        while Date() < releaseDeadline {
                            if let st = try? env.inspectRuntimeLock(dir), !st.active {
                                released = true
                                break
                            }
                            try? await Task.sleep(nanoseconds: env.pollIntervalNanoseconds)
                        }
                        guard released else {
                            store.journal.profiles[idx].phase = "blocked_unverified"
                            store.journal.profiles[idx].error = "旧后台未释放 runtime.lock"
                            return block(store: store, env: env, message: "旧后台仍持有运行锁，已阻止启动以防止双写")
                        }
                        // Phase 1 (`S3.32`): Persist `candidateDaemonLaunchPending = true` BEFORE spawn!
                        store.journal.profiles[idx].phase = "launching_candidate"
                        store.journal.profiles[idx].candidateDaemonLaunchPending = true
                        do {
                            try store.persist()
                        } catch {
                            return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                        }
                        let launched: RecoverySpawnedDaemon
                        do {
                            launched = try env.spawnDaemon(
                                dir,
                                targetAppPath,
                                candidateManifestPath,
                                store.journal.candidateAnchorRootDigest
                            )
                        } catch {
                            store.journal.profiles[idx].candidateDaemonLaunchPending = false
                            store.journal.profiles[idx].phase = "failed"
                            store.journal.profiles[idx].error = CoreError.wrap(error).message
                            let reason = "候选后台启动失败，正在回退旧版本"
                            do {
                                try store.transition(phase: "rolling_back", error: reason)
                            } catch {
                                return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                            }
                            return await executeRecoveryRollback(
                                store: store,
                                env: env,
                                reason: reason,
                                attemptedCleanupProfiles: &attemptedCleanupProfiles
                            )
                        }
                        store.journal.profiles[idx].candidateDaemonPid = Int(launched.pid)
                        store.journal.profiles[idx].candidateDaemonCreateTime = launched.processCreateTime
                        store.journal.profiles[idx].candidateDaemonLaunchPending = false
                        do {
                            try store.persist()
                        } catch {
                            return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                        }
                    } else {
                        let ownerDesc = lockInfo.ownerPid.map(String.init) ?? "unknown"
                        let errMsg = "发现无来源证明的运行锁占用进程（PID \(ownerDesc)），拒绝认领或终止，已阻止启动"
                        store.journal.profiles[idx].phase = "blocked_unverified"
                        store.journal.profiles[idx].error = errMsg
                        return block(store: store, env: env, message: errMsg)
                    }
                }
            }

            // Poll candidate local readiness requiring STRICT `(candidateDaemonPid, candidateDaemonCreateTime)` match (`S3.25`)!
            let readyDeadline = Date().addingTimeInterval(env.candidateReadyTimeoutSeconds)
            var ready = false
            var preempted = false
            while Date() < readyDeadline {
                do {
                    if try env.isProfileStopPreempted(dir) {
                        preempted = true
                        break
                    }
                } catch {
                    return block(store: store, env: env, message: "候选验证期间状态账本损坏，已阻止启动")
                }

                if let candPid = store.journal.profiles[idx].candidateDaemonPid {
                    guard let candPid32 = UpdateHandoffJournal.checkedPid32(candPid) else {
                        return block(store: store, env: env, message: "候选后台进程号无效（\(candPid)），已阻止启动")
                    }
                    if env.isProcessExitedVerified(candPid32, store.journal.profiles[idx].candidateDaemonCreateTime) {
                        store.journal.profiles[idx].phase = "failed"
                        store.journal.profiles[idx].error = "候选后台在就绪前退出"
                        let reason = "候选后台异常退出，正在回退旧版本"
                        do {
                            try store.transition(phase: "rolling_back", error: reason)
                        } catch {
                            return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                        }
                        return await executeRecoveryRollback(
                            store: store,
                            env: env,
                            reason: reason,
                            attemptedCleanupProfiles: &attemptedCleanupProfiles
                        )
                    }
                }

                if let curLock = try? env.inspectRuntimeLock(dir),
                   UpdateHandoffLiveGate.matchesRecordedIdentity(
                       lock: curLock,
                       pid: store.journal.profiles[idx].candidateDaemonPid,
                       createTime: store.journal.profiles[idx].candidateDaemonCreateTime
                   )
                {
                    if let health = try? await env.probeDaemonHealth(dir, targetAppPath) {
                        if health.stopPreempted {
                            preempted = true
                            break
                        }
                        if let localErr = health.localError, !localErr.isEmpty {
                            store.journal.profiles[idx].phase = "failed"
                            store.journal.profiles[idx].error = localErr
                            let reason = "候选后台本地初始化失败：\(localErr)"
                            do {
                                try store.transition(phase: "rolling_back", error: reason)
                            } catch {
                                return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                            }
                            return await executeRecoveryRollback(
                                store: store,
                                env: env,
                                reason: reason,
                                attemptedCleanupProfiles: &attemptedCleanupProfiles
                            )
                        }
                        if health.localReady && health.runtimeLockHeld && health.dbReady && !health.isDraining {
                            if health.hasLiveHerdrTerminals && !health.endpointsReclaimed {
                                if health.endpointReclaimFailedDefinitively {
                                    store.journal.profiles[idx].phase = "failed"
                                    store.journal.profiles[idx].error = "候选后台未能回收原有固定端点"
                                    let reason = "候选后台未能回收原有通信端点，正在回退旧版本"
                                    do {
                                        try store.transition(phase: "rolling_back", error: reason)
                                    } catch {
                                        return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                                    }
                                    return await executeRecoveryRollback(
                                        store: store,
                                        env: env,
                                        reason: reason,
                                        attemptedCleanupProfiles: &attemptedCleanupProfiles
                                    )
                                }
                            } else {
                                store.journal.profiles[idx].phase = "candidate_ready"
                                store.journal.profiles[idx].endpointsVerified = health.endpointsReclaimed
                                store.journal.profiles[idx].error = nil
                                do {
                                    try store.persist()
                                } catch {
                                    return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                                }
                                ready = true
                                break
                            }
                        }
                    }
                }
                try? await Task.sleep(nanoseconds: env.pollIntervalNanoseconds)
            }

            if preempted {
                store.journal.profiles[idx].phase = "stop_preempted"
                store.journal.stopIntent = true
                if let blocked = await terminateAndVerifyProfileLockReleased(
                    store: store,
                    env: env,
                    idx: idx,
                    includePreviousDaemon: true,
                    requireCleanupComplete: true
                ) {
                    return blocked
                }
                do {
                    try store.persist()
                } catch {
                    return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                }
                continue
            }

            if !ready {
                store.journal.profiles[idx].phase = "failed"
                store.journal.profiles[idx].error = "候选后台未在期限内完成本地就绪"
                let reason = "候选后台就绪超时，正在回退旧版本"
                do {
                    try store.transition(phase: "rolling_back", error: reason)
                } catch {
                    return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                }
                return await executeRecoveryRollback(
                    store: store,
                    env: env,
                    reason: reason,
                    attemptedCleanupProfiles: &attemptedCleanupProfiles
                )
            }
        }

        // S3.11 / S3.14 / S3.23 / S3.24 / S3.36: Converged stop-intent reload & exit/lock/cleanup check BEFORE committing!
        if let blocked = await verifyStopPreemptedProfilesReleased(store: store, env: env, includePreviousDaemon: true) {
            return blocked
        }

        // S3.98: Strictly SYNCHRONOUS (zero `await`!) post-wait lock + ledger re-check across ALL non-stopped active
        // candidates RIGHT BEFORE writing `"committed"` & deleting old backup (catches sibling B crashing or losing
        // lock ownership DURING `probeDaemonHealth(A)` or stop waits)!
        for idx in activeIndices where store.journal.profiles[idx].phase != "stop_preempted" {
            let dir = store.journal.profiles[idx].profileDir
            let profileName = URL(fileURLWithPath: dir).lastPathComponent
            let syncLedger: RecoveryProfileLedgerState
            let syncLock: RecoveryLockInspection
            do {
                syncLedger = try env.inspectProfileLedger(dir)
                syncLock = try env.inspectRuntimeLock(dir)
            } catch {
                return block(store: store, env: env, message: "最终提交前同步复核候选状态失败（\(profileName)），已阻止提交并保留备份")
            }
            if syncLedger.isStopDesired || syncLedger.hasPendingCleanupOrUnverifiedTargets {
                return block(store: store, env: env, message: "最终提交前检测到候选配置停止或未核实清场变化（\(profileName)），已阻止提交并保留备份")
            }
            if syncLedger.desiredState == "draining" {
                if store.journal.pendingRelaunchSettlement == UpdateHandoffJournal.settlementCandidateActiveRelaunch {
                    let msg = "最终提交前候选后台账本仍处于排空态（\(profileName)），暂不提交更新并保留备份，请重试确认"
                    env.onStatusUpdate(msg)
                    return .blockLaunch(phase: "relaunch_settlement_probe_retryable", message: msg)
                }
                return block(store: store, env: env, message: "最终提交前候选后台账本仍处于排空态（\(profileName)），已阻止提交并保留备份")
            }
            if !syncLock.active {
                if let candPid = store.journal.profiles[idx].candidateDaemonPid {
                    guard let candPid32 = UpdateHandoffJournal.checkedPid32(candPid) else {
                        return block(store: store, env: env, message: "最终提交前候选进程号无效（\(candPid)），已阻止提交并保留备份")
                    }
                    if env.isProcessExitedVerified(candPid32, store.journal.profiles[idx].candidateDaemonCreateTime) {
                        store.journal.profiles[idx].phase = "failed"
                        store.journal.profiles[idx].error = "提交前复核发现候选后台已退出"
                        let reason = "最终提交前发现已就绪候选后台退出（\(profileName)），正在回退旧版本"
                        do {
                            try store.transition(phase: "rolling_back", error: reason)
                        } catch {
                            return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                        }
                        return await executeRecoveryRollback(
                            store: store,
                            env: env,
                            reason: reason,
                            attemptedCleanupProfiles: &attemptedCleanupProfiles
                        )
                    }
                }
                return block(store: store, env: env, message: "最终提交前候选后台释放运行锁但尚未确认退出（\(profileName)），已阻止提交并保留备份")
            }
            guard UpdateHandoffLiveGate.matchesRecordedIdentity(
                lock: syncLock,
                pid: store.journal.profiles[idx].candidateDaemonPid,
                createTime: store.journal.profiles[idx].candidateDaemonCreateTime
            ) else {
                store.journal.profiles[idx].phase = "blocked_unverified"
                store.journal.profiles[idx].error = "最终提交前复核发现候选运行锁归属异主"
                return block(store: store, env: env, message: "最终提交前发现候选运行锁归属异主（\(profileName)），已阻止提交并保留备份")
            }
        }

        if activeIndices.allSatisfy({ store.journal.profiles[$0].phase == "stop_preempted" }) {
            do {
                try store.transition(phase: "stop_preempted", error: "交接恢复期间检测到停止指令，已终止候选并禁止复活后台") { journal in
                    journal.pendingRelaunchSettlement = nil
                }
            } catch {
                return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
            }
            env.cleanupArtifacts(store.journal, true)
            return .allowNormalLaunch(finalPhase: "stop_preempted", notice: nil)
        }

        do {
            try store.transition(phase: "committed", clearError: true) { journal in
                journal.pendingRelaunchSettlement = nil
            }
        } catch {
            return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
        }
        env.cleanupArtifacts(store.journal, true)
        return .allowNormalLaunch(finalPhase: "committed", notice: nil)
    }

    // MARK: Phase D — `rolling_back` (`S3.26` / `S3.28` / `S3.37` / `S3.39` / `S3.40`)

    private static func executeRecoveryRollback(
        store: UpdateHandoffJournalStore,
        env: UpdateHandoffRecoveryEnvironment,
        reason: String,
        attemptedCleanupProfiles: inout Set<String>
    ) async -> UpdateHandoffBootDecision {
        if store.journal.phase != "rolling_back" {
            do {
                try store.transition(phase: "rolling_back", error: reason)
            } catch {
                return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
            }
        }

        if let blocked = await reconcileProfilesAndStopIntents(store: store, env: env, attemptedCleanupProfiles: &attemptedCleanupProfiles) {
            return blocked
        }

        // S3.39: Reject indistinguishable previous/candidate bundle identities fail-closed!
        if hasIndistinguishableBundleIdentities(store.journal) {
            return block(store: store, env: env, message: "交接日志中旧版与候选主应用身份完全相同，无法安全判定回退交换方向，已阻止恢复")
        }

        let targetAppPath = store.journal.authorizedCandidatePath
        let previousBackupPath = store.journal.previousVersionPath
        let previousManifestPath = store.journal.previousManifestPath
        let previousDigest = store.journal.previousAnchorRootDigest
        let backupDistinct = canonicalPath(previousBackupPath) != canonicalPath(targetAppPath)

        // S3.26 / S3.32: Reject any profile whose prior rollback OR candidate launch crashed before recording PID!
        for idx in store.journal.profiles.indices {
            if store.journal.profiles[idx].previousDaemonLaunchPending == true {
                let profileName = URL(fileURLWithPath: store.journal.profiles[idx].profileDir).lastPathComponent
                let errMsg = "上次更新回退在启动旧后台期间中断且未记录进程身份（\(profileName)），已阻断以防止重复启动双写"
                store.journal.profiles[idx].phase = "blocked_unverified"
                store.journal.profiles[idx].error = errMsg
                return block(store: store, env: env, message: errMsg)
            }
            if store.journal.profiles[idx].candidateDaemonPid == nil
                && store.journal.profiles[idx].candidateDaemonLaunchPending == true
            {
                let profileName = URL(fileURLWithPath: store.journal.profiles[idx].profileDir).lastPathComponent
                let errMsg = "上次交接在启动候选后台期间中断且未记录进程身份（\(profileName)），无法排除遗留候选进程，已阻断恢复"
                store.journal.profiles[idx].phase = "blocked_unverified"
                store.journal.profiles[idx].error = errMsg
                return block(store: store, env: env, message: errMsg)
            }
        }

        // S3.39: Check BOTH `previousBackupPath` AND `targetAppPath` against BOTH executor manifest AND `previousAppIdentity`!
        let backupMatchesPrevious: Bool = backupDistinct && bundleMatchesExpected(
            appPath: previousBackupPath,
            manifestPath: previousManifestPath,
            expectedDigest: previousDigest,
            expectedIdentity: store.journal.previousAppIdentity,
            forbiddenOtherIdentity: store.journal.candidateAppIdentity,
            env: env
        )
        let targetMatchesPrevious: Bool = bundleMatchesExpected(
            appPath: targetAppPath,
            manifestPath: previousManifestPath,
            expectedDigest: previousDigest,
            expectedIdentity: store.journal.previousAppIdentity,
            forbiddenOtherIdentity: store.journal.candidateAppIdentity,
            env: env
        )
        // If BOTH distinct paths claim to match previous when identities are recorded, refuse ambiguous direction!
        if backupMatchesPrevious && targetMatchesPrevious && store.journal.previousAppIdentity != nil && env.readAppBundleIdentity != nil {
            return block(store: store, env: env, message: "目标与备份应用均匹配旧版身份，无法安全判定回退交换方向，已阻止恢复")
        }
        let targetAlreadyMatchesPrevious = !backupMatchesPrevious && targetMatchesPrevious

        // S3.26: Identify profiles where prior rollback ALREADY restored previous bundle & persisted live old Daemon -> adopt!
        var adoptRollbackWaitIndices = Set<Int>()
        if targetAlreadyMatchesPrevious {
            for idx in store.journal.profiles.indices where store.journal.profiles[idx].wasActiveBeforeHandoff {
                let rec = store.journal.profiles[idx]
                guard rec.phase == "rolling_back",
                      rec.candidateDaemonPid == nil,
                      rec.previousDaemonLaunchPending == false,
                      let prevPid = rec.previousDaemonPid,
                      let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid),
                      normalizedCreateTime(rec.previousDaemonCreateTime) != nil,
                      !env.isProcessExitedVerified(prevPid32, rec.previousDaemonCreateTime)
                else { continue }
                adoptRollbackWaitIndices.insert(idx)
            }
        }

        // 1. Re-verify historical `rolled_back` profiles (`S3.37` / `S3.77` / `S3.128`) before running the unified converged pre-rollback gate (`S3.47`)!
        let isAwaitingRollbackSettlement =
            store.journal.pendingRelaunchSettlement == UpdateHandoffJournal.settlementPreviousRollbackRelaunch
            || store.journal.pendingRelaunchSettlement == UpdateHandoffJournal.settlementPreviousAllStopped
        // S3.128: A mid-rollback checkpoint where OLD bundle O is ALREADY verified at `targetAppPath` and `journal.phase == "rolling_back"`
        // (even BEFORE `pendingRelaunchSettlement` is written!) MUST also preserve per-profile `rolled_back` progress on
        // transient IPC timeout (`health == nil`) or `isDraining == true` (while still blocking foreign lock owners & explicit failures)!
        let isRetryableRollbackCheckpoint = isAwaitingRollbackSettlement
            || (targetAlreadyMatchesPrevious && store.journal.phase == "rolling_back")
        var verifiedRolledBackIndices = Set<Int>()
        for idx in store.journal.profiles.indices {
            if adoptRollbackWaitIndices.contains(idx) { continue }
            let isPreempted = store.journal.profiles[idx].phase == "stop_preempted"
            if !isPreempted && store.journal.profiles[idx].phase == "rolled_back" && store.journal.profiles[idx].candidateDaemonPid == nil {
                // S3.37: NEVER blindly trust historical `rolled_back`! Re-verify live `(previousDaemonPid, previousDaemonCreateTime)` + health!
                let dir = store.journal.profiles[idx].profileDir
                let liveLock: RecoveryLockInspection
                do {
                    liveLock = try env.inspectRuntimeLock(dir)
                } catch {
                    return block(store: store, env: env, message: "复核已回退配置运行锁失败，已阻止启动")
                }
                guard UpdateHandoffLiveGate.matchesRecordedIdentity(
                    lock: liveLock,
                    pid: store.journal.profiles[idx].previousDaemonPid,
                    createTime: store.journal.profiles[idx].previousDaemonCreateTime
                ) else {
                    store.journal.profiles[idx].phase = "blocked_unverified"
                    store.journal.profiles[idx].error = "曾标记已回退的旧后台未持锁或锁归属异主"
                    return block(store: store, env: env, message: "复核曾已回退配置时发现旧后台已退出或运行锁归属异主，已阻止启动")
                }
                let health = try? await env.probeDaemonHealth(dir, targetAppPath)
                guard let health else {
                    // S3.77 / S3.128: Lock owner EXACTLY matches our recorded restored OLD daemon; transient IPC
                    // connection/request timeout (`health == nil`) MUST NOT degrade `rolling_back` + `rolled_back` into
                    // generic `blocked_unverified` (which would deadlock retry on A's live lock)!
                    if isRetryableRollbackCheckpoint {
                        let msg = "已核实旧后台运行锁归属，但健康探活暂时未响应，保留回退进度请重试确认"
                        env.onStatusUpdate(msg)
                        return .blockLaunch(phase: "relaunch_settlement_probe_retryable", message: msg)
                    }
                    store.journal.profiles[idx].phase = "blocked_unverified"
                    store.journal.profiles[idx].error = "曾标记已回退的旧后台健康探活无响应"
                    return block(store: store, env: env, message: "复核曾已回退旧后台健康探活无响应，已阻止启动")
                }
                // S3.139: Prioritize `stopPreempted` FIRST, then explicit local failure (`localError`, `!localReady`,
                // `!runtimeLockHeld`, `!dbReady`), BEFORE pure `isDraining` so draining NEVER masks a real local fault!
                if health.stopPreempted {
                    store.journal.profiles[idx].phase = "stop_preempted"
                    store.journal.stopIntent = true
                    if let blocked = await terminateAndVerifyProfileLockReleased(
                        store: store,
                        env: env,
                        idx: idx,
                        includePreviousDaemon: true,
                        requireCleanupComplete: true
                    ) {
                        return blocked
                    }
                    do { try store.persist() } catch {
                        return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                    }
                    continue
                }
                let trimmedLocalError = health.localError?.trimmingCharacters(in: .whitespacesAndNewlines)
                let hasLocalError = trimmedLocalError.map { !$0.isEmpty } ?? false
                if hasLocalError || !health.localReady || !health.runtimeLockHeld || !health.dbReady {
                    let faultDetail = hasLocalError
                        ? (trimmedLocalError ?? "曾标记已回退的旧后台报告健康故障")
                        : "曾标记已回退的旧后台未达到本地就绪（localReady=\(health.localReady), dbReady=\(health.dbReady), runtimeLockHeld=\(health.runtimeLockHeld)）"
                    store.journal.profiles[idx].phase = "blocked_unverified"
                    store.journal.profiles[idx].error = faultDetail
                    return block(store: store, env: env, message: "复核曾已回退旧后台时报告明确健康故障：\(faultDetail)")
                }
                if health.isDraining {
                    // S3.116 / S3.128 / S3.139: Pure `draining == true` (no stop & no explicit local fault) on a lock-matched
                    // restored OLD daemon stays retryable (`relaunch_settlement_probe_retryable`) without downgrading `rolling_back`!
                    if isRetryableRollbackCheckpoint {
                        let msg = "已核实旧后台运行锁归属，但旧后台仍在退出排空态，暂不结算请重试确认"
                        env.onStatusUpdate(msg)
                        return .blockLaunch(phase: "relaunch_settlement_probe_retryable", message: msg)
                    }
                    store.journal.profiles[idx].phase = "blocked_unverified"
                    store.journal.profiles[idx].error = "曾标记已回退的旧后台仍处于排空态"
                    return block(store: store, env: env, message: "复核曾已回退旧后台时发现其仍处于排空态，已阻止启动")
                }
                verifiedRolledBackIndices.insert(idx)
            }
        }

        // 2. Unified converged pre-rollback verification across ALL registered profiles (active & initially-idle!)
        //    BEFORE ANY reverse bundle swap (`S3.23` / `S3.36` / `S3.44` / `S3.47` / `S3.136`)!
        let preSwapVerifier = makeVerifier(from: env)
        if let outcome = await UpdateHandoffLiveGate.verifyRollbackPreconditionsDetailed(
            store: store,
            verifier: preSwapVerifier,
            includePreviousDaemonForNonPreempted: true,
            skipVerifiedRolledBackIndices: verifiedRolledBackIndices,
            adoptRollbackWaitIndices: adoptRollbackWaitIndices,
            preserveRetryableHandoffOnPendingCleanup: shouldPreserveHandoffPhaseOnPendingCleanup(store.journal)
        ) {
            env.onStatusUpdate(outcome.error)
            return .blockLaunch(
                phase: outcome.retryableCleanupPending ? "cleanup_in_progress_retryable" : "blocked_unverified",
                message: outcome.error
            )
        }

        var restoreIndices: [Int] = []
        for idx in store.journal.profiles.indices where store.journal.profiles[idx].wasActiveBeforeHandoff {
            if store.journal.profiles[idx].phase == "stop_preempted" {
                adoptRollbackWaitIndices.remove(idx)
                verifiedRolledBackIndices.remove(idx)
                continue
            }
            if verifiedRolledBackIndices.contains(idx) {
                continue
            }
            restoreIndices.append(idx)
        }

        // 3. Re-read & re-verify live target + backup main-bundle identities & previous manifest AFTER all async waits
        //    and RIGHT BEFORE atomic reverse swap under `handoff.lock` (F03 / `S3.28` / `S3.39` / `S3.51` / `S3.74`)!
        var didRestoreBundle = false
        var releaseSwapLock: (@MainActor () -> Void)?
        if let acquireLock = env.acquireHandoffLock, let baseDir = env.allowedBaseDir, env.pathExists(baseDir.path) {
            do {
                releaseSwapLock = try await acquireLock(baseDir)
            } catch {
                let msg = "回退交换前无法获取更新交接协调锁，已中止交换并保留现状：\(CoreError.wrap(error).message)"
                env.onStatusUpdate(msg)
                return .blockLaunch(phase: "blocked_unverified", message: msg)
            }
        }
        @MainActor
        func releaseSwapLockIfHeld() {
            if let release = releaseSwapLock {
                releaseSwapLock = nil
                release()
            }
        }
        defer { releaseSwapLockIfHeld() }

        // S3.84 / S3.93 / S3.153: Inside already-held `handoff.lock`, reuse shared lock-free
        // `verifyInstallScopeInsideHandoffLockDetailed` to re-scan ALL registered profiles, live `runtime.lock`,
        // `desired-state.json`, and read-only `cleanup-spawn.json`, preserving retryable `rolling_back` + verified
        // siblings on transient registry read errors before refreshing `restoreIndices`!
        if let scopeOutcome = UpdateHandoffLiveGate.verifyInstallScopeInsideHandoffLockDetailed(
            store: store,
            verifier: preSwapVerifier,
            requireAllProfilesStopped: false,
            verifiedRolledBackIndices: &verifiedRolledBackIndices,
            adoptRollbackWaitIndices: &adoptRollbackWaitIndices
        ) {
            if scopeOutcome.isRetryableRegistryError && shouldPreserveHandoffPhaseOnPendingCleanup(store.journal) {
                env.onStatusUpdate(scopeOutcome.error)
                return .blockLaunch(phase: "blocked_unverified", message: scopeOutcome.error)
            }
            return block(store: store, env: env, message: scopeOutcome.error)
        }
        restoreIndices = []
        for idx in store.journal.profiles.indices where store.journal.profiles[idx].wasActiveBeforeHandoff {
            if store.journal.profiles[idx].phase == "stop_preempted" || verifiedRolledBackIndices.contains(idx) {
                continue
            }
            // S3.147 defense-in-depth: NEVER admit a profile flagged missing original identity into `restoreIndices`!
            if store.journal.profiles[idx].unverifiedMissingPreviousIdentity == true {
                let pName = URL(fileURLWithPath: store.journal.profiles[idx].profileDir).lastPathComponent
                return block(store: store, env: env, message: "原活跃配置（\(pName)）缺少旧后台进程身份且从未证实退出，严禁回退重启")
            }
            restoreIndices.append(idx)
        }

        let freshBackupMatchesPrevious: Bool = backupDistinct && bundleMatchesExpected(
            appPath: previousBackupPath,
            manifestPath: previousManifestPath,
            expectedDigest: previousDigest,
            expectedIdentity: store.journal.previousAppIdentity,
            forbiddenOtherIdentity: store.journal.candidateAppIdentity,
            env: env
        )
        let freshTargetMatchesPrevious: Bool = bundleMatchesExpected(
            appPath: targetAppPath,
            manifestPath: previousManifestPath,
            expectedDigest: previousDigest,
            expectedIdentity: store.journal.previousAppIdentity,
            forbiddenOtherIdentity: store.journal.candidateAppIdentity,
            env: env
        )
        if freshBackupMatchesPrevious && freshTargetMatchesPrevious && store.journal.previousAppIdentity != nil && env.readAppBundleIdentity != nil {
            return block(store: store, env: env, message: "交换前复核发现目标与备份应用均匹配旧版身份，无法安全判定回退交换方向，已阻止恢复")
        }
        let freshTargetAlreadyMatchesPrevious = !freshBackupMatchesPrevious && freshTargetMatchesPrevious

        if freshBackupMatchesPrevious {
            if !adoptRollbackWaitIndices.isEmpty || !verifiedRolledBackIndices.isEmpty {
                return block(store: store, env: env, message: "等待回退期间目标与旧版备份状态发生变化且存在已运行的旧后台，已中止交换并阻止恢复")
            }
            // S3.74 / S3.117: Positive target-identity proof BEFORE reverse swap (ZERO `try?` skipping unreadable targets!)
            // A candidate whose executor manifest is corrupt STILL reads its main bundle identity (`Info.plist` + executable)
            // cleanly as `candidateAppIdentity` and rolls back; an unreadable or third-party directory `X` is NEVER swapped
            // into `.NexBot-update-<handoffId>.app` for later deletion by `cleanupArtifacts`!
            if let readIdentity = env.readAppBundleIdentity {
                guard env.pathExists(targetAppPath) else {
                    return block(store: store, env: env, message: "回退交换前目标应用目录不存在，已中止反向交换并保留旧版备份")
                }
                let liveTargetId: AppBundleIdentity
                do {
                    liveTargetId = try readIdentity(targetAppPath)
                } catch {
                    return block(
                        store: store,
                        env: env,
                        message: "回退交换前无法读取目标目录主包身份，拒绝将未知目录置换为失败候选删除：\(CoreError.wrap(error).message)"
                    )
                }
                guard let expectedCandId = store.journal.candidateAppIdentity, liveTargetId == expectedCandId else {
                    return block(
                        store: store,
                        env: env,
                        message: "等待回退退出期间目标目录身份不是本次候选版本，已中止反向交换并保留双目录"
                    )
                }
            }
            do {
                try env.restorePreviousAppBundle(previousBackupPath, targetAppPath, store.journal.handoffId)
                didRestoreBundle = true
                store.journal.previousVersionPath = targetAppPath
                try store.persist()
            } catch {
                return block(
                    store: store,
                    env: env,
                    message: "恢复旧版本应用失败：\(CoreError.wrap(error).message)"
                )
            }
        } else if freshTargetAlreadyMatchesPrevious {
            // S3.51: Target ALREADY holds verified previous bundle (no swap needed). Normalize `previousVersionPath`
            // to `targetAppPath` so the persisted terminal journal never points to the deleted staged partner directory!
            if canonicalPath(store.journal.previousVersionPath) != canonicalPath(targetAppPath) {
                store.journal.previousVersionPath = targetAppPath
                do {
                    try store.persist()
                } catch {
                    return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                }
            }
        } else {
            return block(
                store: store,
                env: env,
                message: "交换前复核缺少可信旧版本备份或主应用身份/完整性校验失败，已阻止恢复"
            )
        }
        releaseSwapLockIfHeld()

        // 4. Relaunch (or adopt already-launched, `S3.26`) previous Daemons ONLY for non-preempted active profiles and verify local readiness!
        let effectiveManifestForSpawn = env.pathExists(previousManifestPath)
            ? previousManifestPath
            : URL(fileURLWithPath: targetAppPath)
                .appendingPathComponent("Contents/Resources/Executor/runtime-manifest.json")
                .path
        for idx in restoreIndices {
            let dir = store.journal.profiles[idx].profileDir
            do {
                let latestLedger = try env.inspectProfileLedger(dir)
                if latestLedger.isStopDesired {
                    store.journal.profiles[idx].phase = "stop_preempted"
                    store.journal.stopIntent = true
                    if let blocked = await terminateAndVerifyProfileLockReleased(
                        store: store,
                        env: env,
                        idx: idx,
                        includePreviousDaemon: true,
                        requireCleanupComplete: true
                    ) {
                        return blocked
                    }
                    continue
                }
            } catch {
                return block(store: store, env: env, message: "回退启动旧后台前状态账本损坏，已阻止恢复")
            }

            if !adoptRollbackWaitIndices.contains(idx) {
                store.journal.profiles[idx].phase = "rolling_back"
                store.journal.profiles[idx].candidateDaemonPid = nil
                store.journal.profiles[idx].candidateDaemonCreateTime = nil
                store.journal.profiles[idx].previousDaemonPid = nil
                store.journal.profiles[idx].previousDaemonCreateTime = nil
                store.journal.profiles[idx].previousDaemonLaunchPending = true
                do {
                    try store.persist()
                } catch {
                    return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                }

                let restored: RecoverySpawnedDaemon
                do {
                    restored = try env.spawnDaemon(dir, targetAppPath, effectiveManifestForSpawn, previousDigest)
                } catch let DaemonSpawnError.postLaunchBootstrapFailed(pid, createTime, message) {
                    // S3.128: OS process WAS created before bootstrap failure -> strictly fail closed `blocked_unverified`!
                    if UpdateHandoffJournal.isValidProcessID(Int(pid)) {
                        store.journal.profiles[idx].previousDaemonPid = Int(pid)
                        store.journal.profiles[idx].previousDaemonCreateTime = normalizedCreateTime(createTime)
                        store.journal.profiles[idx].previousDaemonLaunchPending = false
                    } else {
                        store.journal.profiles[idx].previousDaemonLaunchPending = true
                    }
                    store.journal.profiles[idx].phase = "blocked_unverified"
                    store.journal.profiles[idx].error = message
                    return block(
                        store: store,
                        env: env,
                        message: "回退启动旧版本后台创建进程后引导失败（PID \(pid)）：\(message)"
                    )
                } catch {
                    // S3.128: Explicit PRE-LAUNCH error (e.g., B's Keychain temporarily unreadable, ZERO OS process created!):
                    // Revert `previousDaemonLaunchPending = false`, keep B in `"rolling_back"` and preserve overall
                    // `"rolling_back"` + already-`"rolled_back"` sibling A's identity so next retry adopts A cleanly
                    // (ZERO terminate, ZERO respawn on A) and retries ONLY B!
                    let errMsg = "回退启动旧版本后台失败（创建前中止，已保留回退进度）：\(CoreError.wrap(error).message)"
                    store.journal.profiles[idx].previousDaemonLaunchPending = false
                    store.journal.profiles[idx].error = CoreError.wrap(error).message
                    if targetAlreadyMatchesPrevious || didRestoreBundle {
                        store.journal.profiles[idx].phase = "rolling_back"
                        do {
                            try store.transition(phase: "rolling_back", error: errMsg) { j in
                                j.previousVersionPath = targetAppPath
                            }
                            env.onStatusUpdate(errMsg)
                            return .blockLaunch(phase: "rolling_back", message: errMsg)
                        } catch {
                            // Fall through to fail-closed block if journal persist itself failed.
                        }
                    }
                    store.journal.profiles[idx].phase = "blocked_unverified"
                    return block(store: store, env: env, message: errMsg)
                }
                store.journal.profiles[idx].previousDaemonPid = Int(restored.pid)
                store.journal.profiles[idx].previousDaemonCreateTime = restored.processCreateTime
                store.journal.profiles[idx].previousDaemonLaunchPending = false
                do {
                    try store.persist()
                } catch {
                    return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                }
            }

            let rbDeadline = Date().addingTimeInterval(env.rollbackReadyTimeoutSeconds)
            var rbReady = false
            var rbLocalError: String? = nil
            while Date() < rbDeadline {
                do {
                    if try env.isProfileStopPreempted(dir) {
                        store.journal.profiles[idx].phase = "stop_preempted"
                        store.journal.stopIntent = true
                        break
                    }
                } catch {
                    return block(store: store, env: env, message: "回退等待期间状态账本损坏，已阻止恢复")
                }
                if let prevPid = store.journal.profiles[idx].previousDaemonPid,
                   let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid),
                   env.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime) {
                    break
                }
                if let curLock = try? env.inspectRuntimeLock(dir),
                   UpdateHandoffLiveGate.matchesRecordedIdentity(
                       lock: curLock,
                       pid: store.journal.profiles[idx].previousDaemonPid,
                       createTime: store.journal.profiles[idx].previousDaemonCreateTime
                   ),
                   let health = try? await env.probeDaemonHealth(dir, targetAppPath)
                {
                    if health.stopPreempted {
                        store.journal.profiles[idx].phase = "stop_preempted"
                        store.journal.stopIntent = true
                        break
                    }
                    if let localErr = health.localError?.trimmingCharacters(in: .whitespacesAndNewlines), !localErr.isEmpty {
                        rbLocalError = localErr
                        break
                    }
                    // S3.116 / S3.139: Explicitly reject `health.isDraining == true` while polling restored OLD daemon so
                    // it finishes clearing residual pre-swap `draining` ledger within the readiness window!
                    if health.localReady && health.runtimeLockHeld && health.dbReady && !health.isDraining {
                        rbReady = true
                        break
                    }
                }
                try? await Task.sleep(nanoseconds: env.pollIntervalNanoseconds)
            }
            if store.journal.profiles[idx].phase == "stop_preempted" {
                if let blocked = await terminateAndVerifyProfileLockReleased(
                    store: store,
                    env: env,
                    idx: idx,
                    includePreviousDaemon: true,
                    requireCleanupComplete: true
                ) {
                    return blocked
                }
            } else {
                guard rbReady else {
                    let detail = rbLocalError.map { "回退后的旧版本报告本地健康故障：\($0)" } ?? "回退后的旧版本未能在期限内恢复本地就绪"
                    store.journal.profiles[idx].phase = "blocked_unverified"
                    store.journal.profiles[idx].error = rbLocalError ?? detail
                    return block(
                        store: store,
                        env: env,
                        message: "\(detail)，已阻止启动"
                    )
                }
                store.journal.profiles[idx].phase = "rolled_back"
                store.journal.profiles[idx].candidateDaemonPid = nil
                store.journal.profiles[idx].candidateDaemonCreateTime = nil
                store.journal.profiles[idx].previousDaemonLaunchPending = nil
                store.journal.profiles[idx].error = nil
                do {
                    try store.persist()
                } catch {
                    return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                }
            }
        }

        // S3.23 / S3.24 / S3.36: Final converged stop-intent reload & exit/lock/cleanup verification BEFORE cleanup!
        if let blocked = await verifyStopPreemptedProfilesReleased(store: store, env: env, includePreviousDaemon: true) {
            return blocked
        }

        // S3.98: Strictly SYNCHRONOUS (zero `await`!) post-wait lock + ledger re-check across ALL non-stopped restored
        // old Daemons RIGHT BEFORE writing terminal `rolled_back` & cleaning up candidate artifacts!
        for idx in store.journal.profiles.indices where store.journal.profiles[idx].wasActiveBeforeHandoff {
            if store.journal.profiles[idx].phase == "stop_preempted" { continue }
            let dir = store.journal.profiles[idx].profileDir
            let profileName = URL(fileURLWithPath: dir).lastPathComponent
            let syncLedger: RecoveryProfileLedgerState
            let syncLock: RecoveryLockInspection
            do {
                syncLedger = try env.inspectProfileLedger(dir)
                syncLock = try env.inspectRuntimeLock(dir)
            } catch {
                return block(store: store, env: env, message: "回退结算前同步复核旧后台状态失败（\(profileName)），已阻止提前结算与清理")
            }
            if syncLedger.desiredState == "draining"
                && isRetryableRollbackCheckpoint
                && syncLock.active
                && UpdateHandoffLiveGate.matchesRecordedIdentity(
                    lock: syncLock,
                    pid: store.journal.profiles[idx].previousDaemonPid,
                    createTime: store.journal.profiles[idx].previousDaemonCreateTime
                )
            {
                let msg = "回退结算前旧后台账本仍在退出排空态（\(profileName)），暂不结算并保留回退状态，请重试确认"
                env.onStatusUpdate(msg)
                return .blockLaunch(phase: "relaunch_settlement_probe_retryable", message: msg)
            }
            if syncLedger.isStopDesired
                || syncLedger.hasPendingCleanupOrUnverifiedTargets
                || syncLedger.desiredState == "draining"
                || !syncLock.active
                || !UpdateHandoffLiveGate.matchesRecordedIdentity(
                    lock: syncLock,
                    pid: store.journal.profiles[idx].previousDaemonPid,
                    createTime: store.journal.profiles[idx].previousDaemonCreateTime
                )
            {
                return block(
                    store: store,
                    env: env,
                    message: "回退结算前同步复核发现旧后台状态、排空或运行锁归属变化（\(profileName)），已阻止提前结算与清理"
                )
            }
        }

        let activeProfiles = store.journal.profiles.filter(\.wasActiveBeforeHandoff)
        let allActivePreempted = !activeProfiles.isEmpty && activeProfiles.allSatisfy { $0.phase == "stop_preempted" }
        let finalPhase = allActivePreempted ? "stop_preempted" : "rolled_back"
        let finalNotice = allActivePreempted
            ? "回退恢复期间检测到停止后台指令，已恢复旧版本且禁止复活后台"
            : "已从中断的更新安全回退至旧版本（\(reason)）"

        // S3.67 / S3.76: Separate rollback driven by a STILL-RUNNING NEW GUI (`runningId != previousAppIdentity` -> needs GUI switch!)
        // from rollback already running inside the real OLD GUI (`runningId == previousAppIdentity`):
        // ALWAYS compare canonical paths (`canonicalPath`, matching the claim gate!) so a parent-directory symlink alias
        // NEVER turns `needsGuiSwitch` false! And when `!runningMatchesPrevious`, a path mismatch MUST block fail-closed!
        let runningMatchesPrevious: Bool
        if let expectedPrevId = store.journal.previousAppIdentity, let runningId = env.currentAppIdentity {
            runningMatchesPrevious = (runningId == expectedPrevId)
        } else {
            runningMatchesPrevious = !didRestoreBundle
        }
        let sameCanonicalInstall = canonicalPath(env.currentAppBundlePath) == canonicalPath(targetAppPath)
        if !runningMatchesPrevious && !sameCanonicalInstall {
            return block(
                store: store,
                env: env,
                message: "当前运行的应用并非目标旧版且规范安装路径不一致，禁止直接放行，请退出后从目标目录重新打开旧版应用"
            )
        }
        let needsGuiSwitch = !runningMatchesPrevious || (didRestoreBundle && sameCanonicalInstall)

        if needsGuiSwitch {
            let settlementTag = allActivePreempted
                ? UpdateHandoffJournal.settlementPreviousAllStopped
                : UpdateHandoffJournal.settlementPreviousRollbackRelaunch
            do {
                try store.transition(phase: "rolling_back", error: finalNotice) { journal in
                    journal.previousVersionPath = targetAppPath
                    journal.pendingRelaunchSettlement = settlementTag
                }
            } catch {
                return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
            }
            do {
                try env.relaunchAppBundle(targetAppPath, env.relaunchArgs)
                return .relaunchedPreviousApp(message: "已恢复旧版本应用，正在重新启动")
            } catch {
                let msg = "已恢复旧版本但无法自动重启，请退出后手动重新打开旧版应用：\(CoreError.wrap(error).message)"
                env.onStatusUpdate(msg)
                return .blockLaunch(phase: "rolling_back", message: msg)
            }
        }

        do {
            try store.transition(phase: finalPhase, error: finalNotice) { journal in
                journal.previousVersionPath = targetAppPath
                journal.pendingRelaunchSettlement = nil
            }
        } catch {
            return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
        }
        env.cleanupArtifacts(store.journal, true)
        return .allowNormalLaunch(finalPhase: finalPhase, notice: finalNotice)
    }

    // MARK: Phase E — `blocked_unverified` / `failed` (`S3.53` / `S3.54` / `S3.56`)

    /// Dedicated recovery path for `preSwapPartialPreparedAbort == true` (`S3.56`):
    /// Safely settles a pre-swap abort where profile A already reached `"prepared"` and healthy siblings B/C were
    /// cleanly restored via `cancelDraining` (`phase == "restored_active"`) — NEVER killing or waiting for healthy
    /// non-draining B/C, while blocking immediately if `targetApp` changed, a lock owner is foreign, or any sibling is still `draining`!
    private static func recoverPreSwapPartialPreparedAbort(
        store: UpdateHandoffJournalStore,
        env: UpdateHandoffRecoveryEnvironment,
        attemptedCleanupProfiles: inout Set<String>
    ) async -> UpdateHandoffBootDecision {
        // 1. Independently verify disk `targetApp` STILL strictly matches the previous version (proving ZERO bundle swap occurred!).
        if hasIndistinguishableBundleIdentities(store.journal) {
            return block(store: store, env: env, message: "交接日志中旧版与候选主应用身份相同，无法确认未发生换包，已阻止恢复")
        }
        let targetAppPath = store.journal.authorizedCandidatePath
        let targetStillPrevious = bundleMatchesExpected(
            appPath: targetAppPath,
            manifestPath: store.journal.previousManifestPath,
            expectedDigest: store.journal.previousAnchorRootDigest,
            expectedIdentity: store.journal.previousAppIdentity,
            forbiddenOtherIdentity: store.journal.candidateAppIdentity,
            env: env
        )
        guard targetStillPrevious else {
            return block(store: store, env: env, message: "无法确认目标应用仍为原旧版本，拒绝按换包前部分准备中止恢复")
        }

        // 2 & 3. Bounded convergence loop (`S3.56` / `S3.72` / `S3.73` / `S3.81` / `S3.83`):
        //        After EVERY Pass-3b restoration wait (e.g. restarting A), loop back to re-verify ALL registered
        //        profiles & EVERY originally-active non-stopped sibling (e.g. B, C) LIVE (`lockInfo` + `ledger` + IPC)
        //        so a sibling that crashed while waiting for A is detected & restored before settling `"cancelled"`!
        let maxPreSwapConvergenceRounds = 4
        var converged = false
        for _ in 0..<maxPreSwapConvergenceRounds {
            // Re-verify install-wide profile registry and ensure any newly discovered profile is idle.
            let registry = env.listRegisteredProfilesStrict()
            guard registry.ok else {
                let errMsg = registry.error ?? "恢复期间无法核实安装配置登记表，已阻止启动"
                env.onStatusUpdate(errMsg)
                return .blockLaunch(phase: "blocked_unverified", message: errMsg)
            }
            let knownSet = Set(store.journal.profiles.map { normalizedPath($0.profileDir) })
            for rawDir in registry.profiles {
                let norm = normalizedPath(rawDir)
                if knownSet.contains(norm) { continue }
                let profileName = URL(fileURLWithPath: rawDir).lastPathComponent
                if let cleanupErr = UpdateHandoffLiveGate.checkProfileIndependentCleanupRecordReadOnly(
                    profileDir: rawDir,
                    isProcessExitedVerified: env.isProcessExitedVerified,
                    context: "换包前部分中止恢复新增配置独立清场复核"
                ) {
                    env.onStatusUpdate(cleanupErr)
                    return .blockLaunch(phase: "cleanup_in_progress_retryable", message: cleanupErr)
                }
                do {
                    if try env.inspectRuntimeLock(rawDir).active {
                        return block(store: store, env: env, message: "新增配置目录（\(profileName)）正持有运行锁，已阻止自动放行")
                    }
                    if try env.inspectProfileLedger(rawDir).hasPendingCleanupOrResidual {
                        return block(store: store, env: env, message: "新增配置目录（\(profileName)）存在未核实清场或活跃残留，已阻止启动")
                    }
                } catch {
                    return block(store: store, env: env, message: "无法核实新增配置目录（\(profileName)）状态，已阻止启动")
                }
            }

            // Pass 3a — Verify ALL journaled profiles LIVE FIRST (ZERO spawns yet!):
            //   - `stop_preempted` (D): cleanup + verified exit & lock release;
            //   - `restored_active` / `cancel_draining_pending` / untouched originally-active `pending` (`S3.81`):
            //     matching `(previousDaemonPid, previousDaemonCreateTime)` lock owner, `ledger.desiredState != "draining"`,
            //     healthy & `!health.isDraining` — NEVER terminate or double-spawn! If verified exited & unlocked -> restore!
            //   - `prepared` / `prepared_restart_pending` (A): verify old PID exited & unlocked, queue for Pass 3b!
            var preparedIndicesToRestore: [Int] = []
            for idx in store.journal.profiles.indices {
                let dir = store.journal.profiles[idx].profileDir
                let profileName = URL(fileURLWithPath: dir).lastPathComponent
                var ledger: RecoveryProfileLedgerState
                do {
                    ledger = try env.inspectProfileLedger(dir)
                } catch {
                    return block(store: store, env: env, message: "部分准备中止恢复期间配置账本损坏（\(profileName)），已阻止启动")
                }
                let lockInfo: RecoveryLockInspection
                do {
                    lockInfo = try env.inspectRuntimeLock(dir)
                } catch {
                    return block(store: store, env: env, message: "部分准备中止恢复期间无法核实运行锁（\(profileName)），已阻止启动")
                }

                if store.journal.profiles[idx].candidateDaemonPid != nil {
                    return block(store: store, env: env, message: "换包前部分准备中止日志包含异常候选进程记录（\(profileName)），已阻止恢复")
                }

                if ledger.isStopDesired {
                    store.journal.profiles[idx].phase = "stop_preempted"
                    store.journal.stopIntent = true
                    if !lockInfo.active && ledger.hasPendingCleanupOrUnverifiedTargets {
                        let cleanupAttempt = await attemptScopedCleanupOnlyIfSafe(
                            store: store,
                            idx: idx,
                            env: env,
                            profileDir: dir,
                            attemptedProfiles: &attemptedCleanupProfiles
                        )
                        if let unverifiedErr = cleanupAttempt.unverifiedChildError {
                            if cleanupAttempt.isRetryableCleanupWait && isRetryableHandoffPhase(store.journal) {
                                env.onStatusUpdate(unverifiedErr)
                                return .blockLaunch(phase: "cleanup_in_progress_retryable", message: unverifiedErr)
                            }
                            return block(store: store, env: env, message: unverifiedErr)
                        }
                        if let refreshed = cleanupAttempt.refreshed {
                            ledger = refreshed
                        }
                    }
                    if let blocked = await terminateAndVerifyProfileLockReleased(
                        store: store,
                        env: env,
                        idx: idx,
                        includePreviousDaemon: true,
                        requireCleanupComplete: true
                    ) {
                        return blocked
                    }
                    continue
                }

                if ledger.hasPendingCleanupOrUnverifiedTargets {
                    return block(store: store, env: env, message: "配置存在未完成停止清场（\(profileName)），已阻止启动")
                }

                let profilePhase = store.journal.profiles[idx].phase
                // S3.144: Strictly distinguish truly untouched `pending` (`drainingRequestSent != true`) from a `pending`
                // profile captured AFTER `drainingRequestSent = true` was persisted and BEFORE `enter_draining` replied!
                let hasPendingDrainIntent = store.journal.profiles[idx].wasActiveBeforeHandoff
                    && (profilePhase == "draining"
                        || (profilePhase == "pending" && (store.journal.profiles[idx].drainingRequestSent == true || store.journal.profiles[idx].prepareRequestSent == true)))
                let isOriginalActiveUntouched = (profilePhase == "pending"
                    && store.journal.profiles[idx].wasActiveBeforeHandoff
                    && store.journal.profiles[idx].drainingRequestSent != true
                    && store.journal.profiles[idx].prepareRequestSent != true)
                if profilePhase == "restored_active" || profilePhase == "cancel_draining_pending" || isOriginalActiveUntouched {
                    // S3.56 / S3.59 / S3.63 / S3.72 / S3.73 / S3.81 / S3.83 / S3.133:
                    // - When `lockInfo.active`: live daemon MUST match recorded `(previousDaemonPid, previousDaemonCreateTime)`,
                    //   MUST NOT have `ledger.desiredState == "draining"`, and MUST pass live non-draining IPC health (ZERO terminate!).
                    // - When `!lockInfo.active`: verify recorded PID exited FIRST (even with residual `"draining"` ledger, `S3.72`!).
                    //   If fate unknown -> block preserving role & identity (`S3.133`); if verified exited & originally active -> re-queue!
                    if lockInfo.active {
                        guard UpdateHandoffLiveGate.matchesRecordedIdentity(
                            lock: lockInfo,
                            pid: store.journal.profiles[idx].previousDaemonPid,
                            createTime: store.journal.profiles[idx].previousDaemonCreateTime
                        ) else {
                            return block(store: store, env: env, message: "配置（\(profileName)）运行锁归属异主或缺少创建时间，已阻止放行")
                        }
                        if ledger.desiredState == "draining" {
                            return block(store: store, env: env, message: "配置（\(profileName)）账本仍处于排空态且进程存活，已阻止放行")
                        }
                        let health = try? await env.probeDaemonHealth(dir, targetAppPath)
                        guard let health,
                              health.localReady,
                              health.runtimeLockHeld,
                              health.dbReady,
                              !health.isDraining,
                              !health.stopPreempted
                        else {
                            return block(store: store, env: env, message: "配置（\(profileName)）仍处于排空态或健康检查未通过，已阻止放行")
                        }
                        if profilePhase == "cancel_draining_pending" || isOriginalActiveUntouched {
                            store.journal.profiles[idx].phase = "restored_active"
                            store.journal.profiles[idx].drainingRequestSent = false
                            store.journal.profiles[idx].prepareRequestSent = nil
                            store.journal.profiles[idx].error = nil
                            do {
                                try store.persist()
                            } catch {
                                return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                            }
                        }
                    } else {
                        // S3.129 / S3.132: Empty lock on `restored_active`/`cancel_draining_pending`/`pending` MUST have a valid
                        // recorded `previousDaemonPid` verified exited (NEVER treat empty lock with nil PID as exited!).
                        if store.journal.profiles[idx].wasActiveBeforeHandoff {
                            guard let prevPid = store.journal.profiles[idx].previousDaemonPid,
                                  let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid)
                            else {
                                if store.journal.profiles[idx].previousDaemonPid == nil {
                                    store.journal.profiles[idx].unverifiedMissingPreviousIdentity = true
                                }
                                store.journal.profiles[idx].phase = "blocked_unverified"
                                return block(store: store, env: env, message: "原活跃配置（\(profileName)）缺少旧后台进程号，空锁不能证明已退出，已阻止重启")
                            }
                            if !env.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime) {
                                return block(store: store, env: env, message: "配置（\(profileName)）旧后台尚未确认退出且未持锁，已阻止启动")
                            }
                            store.journal.profiles[idx].previousDaemonPid = nil
                            store.journal.profiles[idx].previousDaemonCreateTime = nil
                            store.journal.profiles[idx].drainingRequestSent = false
                            store.journal.profiles[idx].prepareRequestSent = nil
                            store.journal.profiles[idx].phase = "prepared_restart_pending"
                            preparedIndicesToRestore.append(idx)
                        } else if let prevPid = store.journal.profiles[idx].previousDaemonPid {
                            guard let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid) else {
                                return block(store: store, env: env, message: "旧后台进程号无效（\(prevPid)），已阻止启动")
                            }
                            if !env.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime) {
                                return block(store: store, env: env, message: "配置（\(profileName)）旧后台尚未确认退出且未持锁，已阻止启动")
                            }
                        }
                    }
                } else if hasPendingDrainIntent {
                    // S3.134 / S3.133 / S3.144: Uncancelled originally-active `"draining"` OR `"pending" + drainingRequestSent == true`
                    // profile preserved across a pre-cancel read error or temporary foreign lock while another sibling entered
                    // `preSwapPartialPreparedAbort`! Strictly verify exact original lock ownership FIRST (ZERO cancel on foreign Q!):
                    // - If `"pending"` with active non-draining ledger & healthy non-draining IPC -> directly promote to `restored_active`;
                    // - Otherwise send ONE `cancelDraining` and strictly re-verify lock, ledger, and live health!
                    if lockInfo.active {
                        guard let prevPid = store.journal.profiles[idx].previousDaemonPid,
                              UpdateHandoffJournal.isValidProcessID(prevPid)
                        else {
                            if store.journal.profiles[idx].previousDaemonPid == nil {
                                store.journal.profiles[idx].unverifiedMissingPreviousIdentity = true
                            }
                            store.journal.profiles[idx].phase = "blocked_unverified"
                            return block(store: store, env: env, message: "原活跃排空配置（\(profileName)）缺少旧后台进程号，已阻止撤销与放行")
                        }
                        guard UpdateHandoffLiveGate.matchesRecordedIdentity(
                            lock: lockInfo,
                            pid: prevPid,
                            createTime: store.journal.profiles[idx].previousDaemonCreateTime
                        ) else {
                            // Temporary foreign owner Q -> preserve phase + original identity + `preSwapPartialPreparedAbort` (ZERO cancel/write on Q)!
                            return block(store: store, env: env, message: "原活跃排空配置（\(profileName)）运行锁暂由异主占用，拒绝发送撤销或终止异主并阻止放行")
                        }
                        if profilePhase == "pending" && ledger.desiredState != "draining" {
                            let preHealth = try? await env.probeDaemonHealth(dir, targetAppPath)
                            if preHealth?.stopPreempted == true {
                                store.journal.profiles[idx].phase = "stop_preempted"
                                store.journal.profiles[idx].drainingRequestSent = false
                                store.journal.stopIntent = true
                                if let blocked = await terminateAndVerifyProfileLockReleased(
                                    store: store,
                                    env: env,
                                    idx: idx,
                                    includePreviousDaemon: true,
                                    requireCleanupComplete: true
                                ) {
                                    return blocked
                                }
                                continue
                            }
                            if let preHealth,
                               preHealth.localReady,
                               preHealth.runtimeLockHeld,
                               preHealth.dbReady,
                               !preHealth.isDraining,
                               !preHealth.stopPreempted
                            {
                                store.journal.profiles[idx].phase = "restored_active"
                                store.journal.profiles[idx].drainingRequestSent = false
                                store.journal.profiles[idx].prepareRequestSent = nil
                                store.journal.profiles[idx].error = nil
                                do {
                                    try store.persist()
                                } catch {
                                    return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                                }
                                continue
                            }
                            // S3.151: After async `probeDaemonHealth` returned `nil` or non-ready, strictly re-verify
                            // live `runtime.lock` ownership AND latest stop state BEFORE sending `cancel_draining`!
                            // If P exited or a same-signed foreign Q took over during the probe, ZERO `cancel_draining`
                            // bytes may be written to Q!
                            let postProbeLock: RecoveryLockInspection
                            let postProbeLedger: RecoveryProfileLedgerState
                            do {
                                postProbeLock = try env.inspectRuntimeLock(dir)
                                postProbeLedger = try env.inspectProfileLedger(dir)
                            } catch {
                                return block(store: store, env: env, message: "排空专用恢复探活后无法复核运行锁或账本（\(profileName)），未发送撤销并保留原排空职责")
                            }
                            if postProbeLedger.isStopDesired {
                                store.journal.profiles[idx].phase = "stop_preempted"
                                store.journal.profiles[idx].drainingRequestSent = false
                                store.journal.stopIntent = true
                                if let blocked = await terminateAndVerifyProfileLockReleased(
                                    store: store,
                                    env: env,
                                    idx: idx,
                                    includePreviousDaemon: true,
                                    requireCleanupComplete: true
                                ) {
                                    return blocked
                                }
                                continue
                            }
                            if !postProbeLock.active {
                                guard let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid),
                                      env.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime)
                                else {
                                    return block(store: store, env: env, message: "排空专用恢复探活后旧后台放锁但尚未证实退出（\(profileName)），未发送撤销并保留原身份")
                                }
                                store.journal.profiles[idx].previousDaemonPid = nil
                                store.journal.profiles[idx].previousDaemonCreateTime = nil
                                store.journal.profiles[idx].drainingRequestSent = false
                                store.journal.profiles[idx].prepareRequestSent = nil
                                store.journal.profiles[idx].phase = "prepared_restart_pending"
                                preparedIndicesToRestore.append(idx)
                                continue
                            }
                            guard UpdateHandoffLiveGate.matchesRecordedIdentity(
                                lock: postProbeLock,
                                pid: prevPid,
                                createTime: store.journal.profiles[idx].previousDaemonCreateTime
                            ) else {
                                return block(store: store, env: env, message: "排空专用恢复探活期间运行锁归属已变为异主（\(profileName)），拒绝发送撤销或终止异主并保留原排空职责")
                            }
                        }
                        let cancelOutcome = await invokeCancelDraining(
                            env: env,
                            profileDir: dir,
                            appBundlePath: targetAppPath,
                            expectedPid: prevPid,
                            expectedCreateTime: store.journal.profiles[idx].previousDaemonCreateTime
                        )
                        if case .preSendFailed(let preErr) = cancelOutcome {
                            // S3.151 / S3.152: Proven ZERO `cancel_draining` bytes were sent (connect/narrow/peer-identity failed)!
                            // NEVER mislabel as `cancel_draining_pending` — keep original `"draining"` or
                            // `"pending" + drainingRequestSent == true` role, original identity, healthy sibling A,
                            // and `preSwapPartialPreparedAbort = true` so next retry re-verifies P and sends ONE cancel!
                            store.journal.profiles[idx].error = preErr.message
                            return block(store: store, env: env, message: "排空专用恢复发送撤销前连接或对端核验失败（\(profileName)），未写出撤销指令并保留原排空职责：\(preErr.message)")
                        }
                        let cancelled: Bool = {
                            if case .cancelled = cancelOutcome { return true }
                            return false
                        }()
                        let postLock: RecoveryLockInspection
                        let postLedger: RecoveryProfileLedgerState
                        do {
                            postLock = try env.inspectRuntimeLock(dir)
                            postLedger = try env.inspectProfileLedger(dir)
                        } catch {
                            store.journal.profiles[idx].phase = "cancel_draining_pending"
                            return block(store: store, env: env, message: "排空专用恢复撤销后无法复核运行锁或账本（\(profileName)），已保留待核验并阻止放行")
                        }
                        if postLedger.isStopDesired {
                            store.journal.profiles[idx].phase = "stop_preempted"
                            store.journal.profiles[idx].drainingRequestSent = false
                            store.journal.stopIntent = true
                            if let blocked = await terminateAndVerifyProfileLockReleased(
                                store: store,
                                env: env,
                                idx: idx,
                                includePreviousDaemon: true,
                                requireCleanupComplete: true
                            ) {
                                return blocked
                            }
                            continue
                        }
                        if !postLock.active {
                            guard let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid),
                                  env.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime)
                            else {
                                store.journal.profiles[idx].phase = "cancel_draining_pending"
                                return block(store: store, env: env, message: "排空专用恢复撤销后旧后台放锁但尚未证实退出（\(profileName)），已保留原身份并阻止放行")
                            }
                            store.journal.profiles[idx].previousDaemonPid = nil
                            store.journal.profiles[idx].previousDaemonCreateTime = nil
                            store.journal.profiles[idx].drainingRequestSent = false
                            store.journal.profiles[idx].prepareRequestSent = nil
                            store.journal.profiles[idx].phase = "prepared_restart_pending"
                            preparedIndicesToRestore.append(idx)
                            continue
                        }
                        guard cancelled,
                              UpdateHandoffLiveGate.matchesRecordedIdentity(
                                  lock: postLock,
                                  pid: prevPid,
                                  createTime: store.journal.profiles[idx].previousDaemonCreateTime
                              ),
                              postLedger.desiredState != "draining",
                              !postLedger.hasPendingCleanupOrUnverifiedTargets
                        else {
                            store.journal.profiles[idx].phase = "cancel_draining_pending"
                            return block(store: store, env: env, message: "排空专用恢复撤销后未能确认旧后台恢复活跃（\(profileName)），已保留待核验并阻止放行")
                        }
                        let postHealth = try? await env.probeDaemonHealth(dir, targetAppPath)
                        guard let postHealth,
                              postHealth.localReady,
                              postHealth.runtimeLockHeld,
                              postHealth.dbReady,
                              !postHealth.isDraining,
                              !postHealth.stopPreempted
                        else {
                            store.journal.profiles[idx].phase = "cancel_draining_pending"
                            return block(store: store, env: env, message: "排空专用恢复撤销后旧后台健康核验未通过（\(profileName)），已保留待核验并阻止放行")
                        }
                        store.journal.profiles[idx].phase = "restored_active"
                        store.journal.profiles[idx].drainingRequestSent = false
                        store.journal.profiles[idx].prepareRequestSent = nil
                        store.journal.profiles[idx].error = nil
                        do {
                            try store.persist()
                        } catch {
                            return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                        }
                    } else {
                        guard let prevPid = store.journal.profiles[idx].previousDaemonPid,
                              let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid)
                        else {
                            if store.journal.profiles[idx].previousDaemonPid == nil {
                                store.journal.profiles[idx].unverifiedMissingPreviousIdentity = true
                            }
                            store.journal.profiles[idx].phase = "blocked_unverified"
                            return block(store: store, env: env, message: "原活跃排空配置（\(profileName)）缺少旧后台进程号，空锁不能证明已退出，已阻止重启")
                        }
                        if !env.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime) {
                            return block(store: store, env: env, message: "原活跃排空配置（\(profileName)）旧后台尚未确认退出且未持锁，已保留原身份并阻止重启")
                        }
                        store.journal.profiles[idx].previousDaemonPid = nil
                        store.journal.profiles[idx].previousDaemonCreateTime = nil
                        store.journal.profiles[idx].drainingRequestSent = false
                        store.journal.profiles[idx].prepareRequestSent = nil
                        store.journal.profiles[idx].phase = "prepared_restart_pending"
                        preparedIndicesToRestore.append(idx)
                    }
                } else if profilePhase == "prepared" || profilePhase == "prepared_restart_pending" {
                    // S3.56 / S3.64 / S3.149: Profile reached `prepared` / `prepared_restart_pending` — verify any prior
                    // old Daemon exited & lock released with `persistBlockImmediately: false` so a temporary foreign lock
                    // owner Q NEVER writes an intermediate `blocked_unverified` role to disk before persisting
                    // `prepared_restart_pending` in a SINGLE atomic write!
                    if let blocked = await terminateAndVerifyProfileLockReleased(
                        store: store,
                        env: env,
                        idx: idx,
                        includePreviousDaemon: true,
                        requireCleanupComplete: false,
                        persistBlockImmediately: false
                    ) {
                        if store.journal.profiles[idx].wasActiveBeforeHandoff {
                            store.journal.profiles[idx].phase = "prepared_restart_pending"
                        }
                        store.persistTerminalBestEffort(phase: "blocked_unverified", error: store.journal.profiles[idx].error)
                        return blocked
                    }
                    if store.journal.profiles[idx].wasActiveBeforeHandoff {
                        store.journal.profiles[idx].phase = "prepared_restart_pending"
                        preparedIndicesToRestore.append(idx)
                    }
                } else if profilePhase == "prepared_restarting" {
                    // S3.64: Profile A ALREADY spawned a fresh old Daemon and persisted `(previousDaemonPid, previousDaemonCreateTime)`
                    // right before a crash! Verify lock ownership & health and ADOPT it directly (ZERO terminate, ZERO double-spawn)!
                    if lockInfo.active {
                        guard UpdateHandoffLiveGate.matchesRecordedIdentity(
                            lock: lockInfo,
                            pid: store.journal.profiles[idx].previousDaemonPid,
                            createTime: store.journal.profiles[idx].previousDaemonCreateTime
                        ) else {
                            return block(store: store, env: env, message: "待恢复配置（\(profileName)）重启期间运行锁归属异主，已阻止自动放行")
                        }
                        if ledger.desiredState == "draining" {
                            return block(store: store, env: env, message: "待恢复配置（\(profileName)）账本仍处于排空态，已阻止自动放行")
                        }
                        let adoptDeadline = Date().addingTimeInterval(env.rollbackReadyTimeoutSeconds)
                        var adoptedHealthy = false
                        while Date() < adoptDeadline {
                            if let curLock = try? env.inspectRuntimeLock(dir),
                               UpdateHandoffLiveGate.matchesRecordedIdentity(
                                   lock: curLock,
                                   pid: store.journal.profiles[idx].previousDaemonPid,
                                   createTime: store.journal.profiles[idx].previousDaemonCreateTime
                               ),
                               let health = try? await env.probeDaemonHealth(dir, targetAppPath),
                               health.localReady && health.runtimeLockHeld && health.dbReady && !health.isDraining && !health.stopPreempted {
                                adoptedHealthy = true
                                break
                            }
                            if let prevPid = store.journal.profiles[idx].previousDaemonPid,
                               let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid),
                               env.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime) {
                                break
                            }
                            try? await Task.sleep(nanoseconds: env.pollIntervalNanoseconds)
                        }
                        guard adoptedHealthy else {
                            return block(store: store, env: env, message: "待恢复配置（\(profileName)）已创建的旧后台未通过健康核验，已阻止自动放行")
                        }
                        store.journal.profiles[idx].phase = "restored_active"
                        store.journal.profiles[idx].previousDaemonLaunchPending = nil
                        store.journal.profiles[idx].drainingRequestSent = false
                        store.journal.profiles[idx].prepareRequestSent = nil
                        store.journal.profiles[idx].error = nil
                        do {
                            try store.persist()
                        } catch {
                            return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                        }
                    } else if let prevPid = store.journal.profiles[idx].previousDaemonPid {
                        guard let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid) else {
                            return block(store: store, env: env, message: "待恢复配置旧后台进程号无效（\(prevPid)），已阻止启动")
                        }
                        if !env.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime) {
                            return block(store: store, env: env, message: "待恢复配置（\(profileName)）已创建的旧后台尚未确认退出且未持锁，已阻止重复启动")
                        }
                        store.journal.profiles[idx].previousDaemonPid = nil
                        store.journal.profiles[idx].previousDaemonCreateTime = nil
                        store.journal.profiles[idx].previousDaemonLaunchPending = nil
                        store.journal.profiles[idx].phase = "prepared_restart_pending"
                        if store.journal.profiles[idx].wasActiveBeforeHandoff {
                            preparedIndicesToRestore.append(idx)
                        }
                    } else {
                        // S3.132: `prepared_restarting` claims restart was created yet lacks `previousDaemonPid` ->
                        // NEVER downgrade into `prepared_restart_pending`! Persist `unverifiedMissingPreviousIdentity = true` and block!
                        store.journal.profiles[idx].unverifiedMissingPreviousIdentity = true
                        store.journal.profiles[idx].phase = "blocked_unverified"
                        return block(store: store, env: env, message: "待恢复配置（\(profileName)）标记正在重启却缺少旧后台进程号，去向未知，已持续阻断")
                    }
                } else {
                    // Idle / deferred / other profile: must not hold an unaccounted lock or live unverified previous PID!
                    if lockInfo.active {
                        return block(store: store, env: env, message: "配置（\(profileName)）持有未受控运行锁，已阻止自动放行")
                    }
                    if let prevPid = store.journal.profiles[idx].previousDaemonPid {
                        guard let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid) else {
                            return block(store: store, env: env, message: "旧后台进程号无效（\(prevPid)），已阻止启动")
                        }
                        if !env.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime) {
                            return block(store: store, env: env, message: "配置（\(profileName)）旧后台尚未确认退出，已阻止自动放行")
                        }
                    }
                    // S3.72 / S3.129 / S3.132: If an originally active profile was left in `deferred`/`draining` (or had `prepareRequestSent == true`),
                    // require a verified exited `previousDaemonPid` (NEVER treat empty lock with nil PID as verified exit!) before restoring on OLD bundle!
                    if store.journal.profiles[idx].wasActiveBeforeHandoff
                        && (profilePhase == "deferred" || profilePhase == "draining" || store.journal.profiles[idx].prepareRequestSent == true)
                    {
                        guard store.journal.profiles[idx].previousDaemonPid != nil else {
                            store.journal.profiles[idx].unverifiedMissingPreviousIdentity = true
                            store.journal.profiles[idx].phase = "blocked_unverified"
                            return block(store: store, env: env, message: "原活跃配置（\(profileName)）缺少旧后台进程号，空锁不能证明原进程已退出，已阻止自动重启")
                        }
                        store.journal.profiles[idx].previousDaemonPid = nil
                        store.journal.profiles[idx].previousDaemonCreateTime = nil
                        store.journal.profiles[idx].drainingRequestSent = false
                        store.journal.profiles[idx].prepareRequestSent = nil
                        store.journal.profiles[idx].phase = "prepared_restart_pending"
                        preparedIndicesToRestore.append(idx)
                    }
                }
            }

            if preparedIndicesToRestore.isEmpty {
                // S3.83 / S3.91 / S3.134: ZERO new restores needed in Pass 3a. Run stop-preempted verification preserving
                // profile roles on transient read errors, THEN perform a strictly SYNCHRONOUS (zero `await`!) lock + ledger
                // re-check across ALL originally-active non-stopped profiles!
                let phaseSnapshotBeforeStopCheck = store.journal.profiles.map(\.phase)
                if let blocked = await verifyStopPreemptedProfilesReleased(
                    store: store,
                    env: env,
                    includePreviousDaemon: true,
                    preserveProfileRolesOnReadError: true
                ) {
                    return blocked
                }
                if store.journal.profiles.map(\.phase) != phaseSnapshotBeforeStopCheck {
                    continue
                }
                var syncRecheckStable = true
                for idx in store.journal.profiles.indices where store.journal.profiles[idx].wasActiveBeforeHandoff {
                    if store.journal.profiles[idx].phase == "stop_preempted" { continue }
                    let dir = store.journal.profiles[idx].profileDir
                    let profileName = URL(fileURLWithPath: dir).lastPathComponent
                    let syncLedger: RecoveryProfileLedgerState
                    let syncLock: RecoveryLockInspection
                    do {
                        syncLedger = try env.inspectProfileLedger(dir)
                        syncLock = try env.inspectRuntimeLock(dir)
                    } catch {
                        return block(store: store, env: env, message: "收敛同步复查配置状态失败（\(profileName)），已阻止提前放行")
                    }
                    if syncLedger.isStopDesired
                        || syncLedger.desiredState == "draining"
                        || syncLedger.hasPendingCleanupOrUnverifiedTargets
                        || !syncLock.active
                        || !UpdateHandoffLiveGate.matchesRecordedIdentity(
                            lock: syncLock,
                            pid: store.journal.profiles[idx].previousDaemonPid,
                            createTime: store.journal.profiles[idx].previousDaemonCreateTime
                        )
                    {
                        syncRecheckStable = false
                        break
                    }
                }
                if syncRecheckStable {
                    converged = true
                    break
                }
                continue
            }

            // Pass 3b — Restore `prepared_restart_pending` profile(s) on verified OLD bundle, then loop to re-verify ALL siblings live!
            let effectivePrevManifest = (!store.journal.previousManifestPath.isEmpty && env.pathExists(store.journal.previousManifestPath))
                ? store.journal.previousManifestPath
                : URL(fileURLWithPath: targetAppPath)
                    .appendingPathComponent("Contents/Resources/Executor/runtime-manifest.json")
                    .path
            for idx in preparedIndicesToRestore {
                let dir = store.journal.profiles[idx].profileDir
                let profileName = URL(fileURLWithPath: dir).lastPathComponent
                // S3.150: Immediately BEFORE persisting `previousDaemonLaunchPending = true` and calling `spawnDaemon(B)`,
                // re-verify latest ledger (non-stopped & no pending cleanup), empty `runtime.lock` (catching foreign Q that
                // took B's lock during sibling A's async `probeDaemonHealth`!), AND read-only independent `cleanup-spawn.json`!
                do {
                    let latestLedger = try env.inspectProfileLedger(dir)
                    if latestLedger.isStopDesired {
                        store.journal.profiles[idx].phase = "stop_preempted"
                        store.journal.stopIntent = true
                        if let blocked = await terminateAndVerifyProfileLockReleased(
                            store: store,
                            env: env,
                            idx: idx,
                            includePreviousDaemon: true,
                            requireCleanupComplete: true
                        ) {
                            return blocked
                        }
                        continue
                    }
                    if latestLedger.hasPendingCleanupOrUnverifiedTargets {
                        store.journal.profiles[idx].phase = "prepared_restart_pending"
                        return block(store: store, env: env, message: "恢复已准备配置（\(profileName)）启动前检测到未完成停止清场，已保留待重启状态并阻止启动")
                    }
                } catch {
                    store.journal.profiles[idx].phase = "prepared_restart_pending"
                    return block(store: store, env: env, message: "恢复已准备配置（\(profileName)）前状态账本损坏，已阻止启动")
                }
                do {
                    let preSpawnLock = try env.inspectRuntimeLock(dir)
                    if preSpawnLock.active {
                        let ownerDesc = preSpawnLock.ownerPid.map(String.init) ?? "unknown"
                        store.journal.profiles[idx].phase = "prepared_restart_pending"
                        return block(store: store, env: env, message: "恢复已准备配置（\(profileName)）启动前发现运行锁已被异主（PID \(ownerDesc)）占用，零预约零启动并保留待重启状态")
                    }
                } catch {
                    store.journal.profiles[idx].phase = "prepared_restart_pending"
                    return block(store: store, env: env, message: "恢复已准备配置（\(profileName)）启动前无法核实运行锁，零预约零启动并保留待重启状态")
                }
                if let cleanupErr = UpdateHandoffLiveGate.checkProfileIndependentCleanupRecordReadOnly(
                    profileDir: dir,
                    isProcessExitedVerified: env.isProcessExitedVerified,
                    context: "恢复已准备配置启动前独立清场复核"
                ) {
                    store.journal.profiles[idx].phase = "prepared_restart_pending"
                    return block(store: store, env: env, message: cleanupErr)
                }

                store.journal.profiles[idx].phase = "prepared_restart_pending"
                store.journal.profiles[idx].previousDaemonPid = nil
                store.journal.profiles[idx].previousDaemonCreateTime = nil
                store.journal.profiles[idx].previousDaemonLaunchPending = true
                do {
                    try store.persist()
                } catch {
                    return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                }

                let restored: RecoverySpawnedDaemon
                do {
                    restored = try env.spawnDaemon(dir, targetAppPath, effectivePrevManifest, store.journal.previousAnchorRootDigest)
                } catch let DaemonSpawnError.postLaunchBootstrapFailed(pid, createTime, message) {
                    if UpdateHandoffJournal.isValidProcessID(Int(pid)) {
                        store.journal.profiles[idx].previousDaemonPid = Int(pid)
                        store.journal.profiles[idx].previousDaemonCreateTime = createTime
                        store.journal.profiles[idx].previousDaemonLaunchPending = false
                        store.journal.profiles[idx].phase = "prepared_restarting"
                    } else {
                        store.journal.profiles[idx].previousDaemonLaunchPending = true
                        store.journal.profiles[idx].phase = "prepared_restart_pending"
                    }
                    store.journal.profiles[idx].error = message
                    let termBlock = await terminateAndVerifyProfileLockReleased(
                        store: store,
                        env: env,
                        idx: idx,
                        includePreviousDaemon: true,
                        requireCleanupComplete: false,
                        persistBlockImmediately: false
                    )
                    if termBlock == nil {
                        // Verified exited & unlocked: preserve `prepared_restart_pending` so next retry restores cleanly!
                        store.journal.profiles[idx].previousDaemonPid = nil
                        store.journal.profiles[idx].previousDaemonCreateTime = nil
                        store.journal.profiles[idx].previousDaemonLaunchPending = false
                        store.journal.profiles[idx].phase = "prepared_restart_pending"
                    } else if store.journal.profiles[idx].previousDaemonPid != nil {
                        store.journal.profiles[idx].phase = "prepared_restarting"
                    } else if store.journal.profiles[idx].previousDaemonLaunchPending != true {
                        // S3.150: Spawned child WAS verified exited & PID cleared (only foreign Q held lock!) ->
                        // NEVER write PID-less `prepared_restarting`; keep `prepared_restart_pending`!
                        store.journal.profiles[idx].previousDaemonLaunchPending = false
                        store.journal.profiles[idx].phase = "prepared_restart_pending"
                    }
                    return block(store: store, env: env, message: "恢复已准备配置（\(profileName)）创建进程后引导失败：\(message)")
                } catch {
                    // S3.64: Pre-launch transient error (e.g., keychain locked, ZERO OS process created):
                    // preserve `phase = "prepared_restart_pending"` (NEVER generic `"blocked_unverified"`!) so next retry restores A!
                    store.journal.profiles[idx].previousDaemonLaunchPending = false
                    store.journal.profiles[idx].phase = "prepared_restart_pending"
                    store.journal.profiles[idx].error = CoreError.wrap(error).message
                    return block(store: store, env: env, message: "恢复已准备配置（\(profileName)）旧后台失败：\(CoreError.wrap(error).message)")
                }

                // S3.64: Persist `phase = "prepared_restarting"` + new `(pid, createTime)` IMMEDIATELY so a crash during
                // readiness wait allows the next boot to verify & adopt this healthy instance WITHOUT killing or re-spawning it!
                store.journal.profiles[idx].phase = "prepared_restarting"
                store.journal.profiles[idx].previousDaemonPid = Int(restored.pid)
                store.journal.profiles[idx].previousDaemonCreateTime = restored.processCreateTime
                store.journal.profiles[idx].previousDaemonLaunchPending = false
                do {
                    try store.persist()
                } catch {
                    return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                }

                let restoreDeadline = Date().addingTimeInterval(env.rollbackReadyTimeoutSeconds)
                var restoreReady = false
                while Date() < restoreDeadline {
                    do {
                        if try env.isProfileStopPreempted(dir) {
                            store.journal.profiles[idx].phase = "stop_preempted"
                            store.journal.stopIntent = true
                            break
                        }
                    } catch {
                        return block(store: store, env: env, message: "恢复已准备配置（\(profileName)）等待期间账本损坏，已阻止启动")
                    }
                    if let prevPid = store.journal.profiles[idx].previousDaemonPid,
                       let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid),
                       env.isProcessExitedVerified(prevPid32, store.journal.profiles[idx].previousDaemonCreateTime) {
                        break
                    }
                    if let curLock = try? env.inspectRuntimeLock(dir),
                       UpdateHandoffLiveGate.matchesRecordedIdentity(
                           lock: curLock,
                           pid: store.journal.profiles[idx].previousDaemonPid,
                           createTime: store.journal.profiles[idx].previousDaemonCreateTime
                       ),
                       let health = try? await env.probeDaemonHealth(dir, targetAppPath),
                       health.localReady && health.runtimeLockHeld && health.dbReady && !health.isDraining && !health.stopPreempted {
                        restoreReady = true
                        break
                    }
                    try? await Task.sleep(nanoseconds: env.pollIntervalNanoseconds)
                }

                if store.journal.profiles[idx].phase == "stop_preempted" {
                    if let blocked = await terminateAndVerifyProfileLockReleased(
                        store: store,
                        env: env,
                        idx: idx,
                        includePreviousDaemon: true,
                        requireCleanupComplete: true
                    ) {
                        return blocked
                    }
                } else {
                    guard restoreReady else {
                        store.journal.profiles[idx].error = "已准备配置（\(profileName)）恢复旧后台未能就绪"
                        if let blocked = await terminateAndVerifyProfileLockReleased(
                            store: store,
                            env: env,
                            idx: idx,
                            includePreviousDaemon: true,
                            requireCleanupComplete: false,
                            persistBlockImmediately: false
                        ) {
                            // S3.149 / S3.150: ONLY write `prepared_restarting` when the spawned child still has an
                            // unverified recorded `previousDaemonPid`! If the child was positively verified exited &
                            // cleared its PID (and only foreign Q still held `runtime.lock`), NEVER manufacture a
                            // PID-less `prepared_restarting` — keep `prepared_restart_pending` in a SINGLE atomic write!
                            if store.journal.profiles[idx].previousDaemonPid != nil {
                                store.journal.profiles[idx].phase = "prepared_restarting"
                            } else {
                                store.journal.profiles[idx].previousDaemonLaunchPending = false
                                store.journal.profiles[idx].phase = "prepared_restart_pending"
                            }
                            store.persistTerminalBestEffort(phase: "blocked_unverified", error: store.journal.profiles[idx].error)
                            return blocked
                        }
                        // Verified exited & unlocked after timeout: keep `prepared_restart_pending` so next retry restores cleanly (`S3.64`)!
                        store.journal.profiles[idx].previousDaemonPid = nil
                        store.journal.profiles[idx].previousDaemonCreateTime = nil
                        store.journal.profiles[idx].previousDaemonLaunchPending = false
                        store.journal.profiles[idx].phase = "prepared_restart_pending"
                        return block(store: store, env: env, message: "已准备配置（\(profileName)）恢复旧后台未能在期限内就绪，已阻止启动")
                    }
                    store.journal.profiles[idx].phase = "restored_active"
                    store.journal.profiles[idx].previousDaemonLaunchPending = nil
                    store.journal.profiles[idx].drainingRequestSent = false
                    store.journal.profiles[idx].prepareRequestSent = nil
                    store.journal.profiles[idx].error = nil
                    do {
                        try store.persist()
                    } catch {
                        return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
                    }
                }
            }
        }

        guard converged else {
            return block(store: store, env: env, message: "换包前部分中止恢复多轮核验未能收敛，已保留备份并阻止启动")
        }

        // 4. Final converged check (`S3.64` / `S3.83`): EVERY originally active profile MUST now be `"restored_active"` or `"stop_preempted"`!
        for p in store.journal.profiles where p.wasActiveBeforeHandoff {
            guard p.phase == "restored_active" || p.phase == "stop_preempted" else {
                let pName = URL(fileURLWithPath: p.profileDir).lastPathComponent
                return block(store: store, env: env, message: "配置（\(pName)）尚未完成旧后台恢复（阶段：\(p.phase)），拒绝提前宣告恢复")
            }
        }

        let notice = "上次更新在换包前中止，已核实旧版本与健康后台并恢复正常启动"
        do {
            try store.transition(phase: "cancelled", error: notice) { journal in
                journal.preSwapPartialPreparedAbort = nil
                journal.pendingRelaunchSettlement = nil
                journal.previousVersionPath = targetAppPath
            }
        } catch {
            return .blockLaunch(phase: "blocked_unverified", message: CoreError.wrap(error).message)
        }
        // Safe cleanup: `previousVersionPath == targetAppPath` (swap never occurred), so only unused staged candidate & backup dir are removed!
        env.cleanupArtifacts(store.journal, false)
        return .allowNormalLaunch(finalPhase: "cancelled", notice: notice)
    }

    private static func recoverBlockedOrFailed(
        store: UpdateHandoffJournalStore,
        env: UpdateHandoffRecoveryEnvironment,
        attemptedCleanupProfiles: inout Set<String>
    ) async -> UpdateHandoffBootDecision {
        // S3.56: Dedicated pre-swap partial-prepared abort recovery so healthy `"restored_active"` siblings NEVER deadlock!
        if store.journal.preSwapPartialPreparedAbort == true {
            return await recoverPreSwapPartialPreparedAbort(
                store: store,
                env: env,
                attemptedCleanupProfiles: &attemptedCleanupProfiles
            )
        }

        if let blocked = await reconcileProfilesAndStopIntents(store: store, env: env, attemptedCleanupProfiles: &attemptedCleanupProfiles) {
            return blocked
        }

        switch UpdateHandoffLiveGate.normalizeMissingOriginalIdentityIfNotStopped(
            in: &store.journal,
            inspectProfileLedger: env.inspectProfileLedger
        ) {
        case .fixedMissingIdentity(_, let msg):
            return block(store: store, env: env, message: msg)
        case .ledgerReadFailed(_, let msg):
            // S3.148: Transient ledger/lock read error on a missing-PID profile MUST block this run (ZERO spawn/cancel/cleanup)
            // WITHOUT pinning `unverifiedMissingPreviousIdentity = true` or overwriting on-disk phase/role so stopped profiles
            // can still reach restricted `--cleanup-only` once readable!
            env.onStatusUpdate(msg)
            return .blockLaunch(phase: "blocked_unverified", message: msg)
        case nil:
            break
        }

        for profile in store.journal.profiles {
            if profile.unverifiedMissingPreviousIdentity == true
                || (profile.phase == "prepared_restarting" && profile.previousDaemonPid == nil)
            {
                return block(
                    store: store,
                    env: env,
                    message: store.journal.error ?? "原活跃配置缺少旧后台进程身份且从未证实退出，已持续阻断以防止双写"
                )
            }
            if profile.previousDaemonLaunchPending == true {
                return block(
                    store: store,
                    env: env,
                    message: store.journal.error ?? "上次更新回退在启动旧后台时中断且未记录进程身份，已阻止启动以防止双写"
                )
            }
            let isLegacyLaunching = profile.phase == "launching_candidate" && profile.candidateDaemonLaunchPending == nil
            if profile.candidateDaemonPid == nil && (profile.candidateDaemonLaunchPending == true || isLegacyLaunching) {
                return block(
                    store: store,
                    env: env,
                    message: store.journal.error ?? "上次更新在启动候选后台时中断且未记录进程身份，已阻止启动以防止双写"
                )
            }
            if profile.cleanupDaemonPid == nil && profile.cleanupDaemonLaunchPending == true {
                return block(
                    store: store,
                    env: env,
                    message: store.journal.error ?? "上次受限仅清场进程在启动时中断且未记录进程身份，已阻止启动以防止双写"
                )
            }
            let dir = profile.profileDir
            let lockInfo: RecoveryLockInspection
            do {
                lockInfo = try env.inspectRuntimeLock(dir)
            } catch {
                return block(store: store, env: env, message: "上次更新交接处于未核实阻断态且无法检查运行锁，已阻止启动")
            }
            if lockInfo.active {
                return block(
                    store: store,
                    env: env,
                    message: store.journal.error ?? "上次更新交接的候选进程或运行锁仍未释放，已阻止启动以防止双写"
                )
            }
            if let candPid = profile.candidateDaemonPid {
                guard let candPid32 = UpdateHandoffJournal.checkedPid32(candPid) else {
                    return block(store: store, env: env, message: "候选后台进程号无效（\(candPid)），已阻止启动")
                }
                if !env.isProcessExitedVerified(candPid32, profile.candidateDaemonCreateTime) {
                    return block(
                        store: store,
                        env: env,
                        message: store.journal.error ?? "上次更新交接的候选进程尚未确认退出，已阻止启动以防止双写"
                    )
                }
            }
            if profile.phase == "stop_preempted", let prevPid = profile.previousDaemonPid {
                guard let prevPid32 = UpdateHandoffJournal.checkedPid32(prevPid) else {
                    return block(store: store, env: env, message: "旧后台进程号无效（\(prevPid)），已阻止启动")
                }
                if !env.isProcessExitedVerified(prevPid32, profile.previousDaemonCreateTime) {
                    return block(
                        store: store,
                        env: env,
                        message: store.journal.error ?? "上次更新交接中被停止抢占的旧后台尚未确认退出，已阻止启动以防止双写"
                    )
                }
            }
        }

        return await executeRecoveryRollback(
            store: store,
            env: env,
            reason: store.journal.error ?? "重新核实运行锁已释放，完成旧版本回退",
            attemptedCleanupProfiles: &attemptedCleanupProfiles
        )
    }
}
