import Foundation

/// Per-workspace mobile notification preference for iOS.
/// Fresh installs and untouched upgrades default to all Bots (including future Bots)
/// plus Agent main sessions enabled. Explicit legacy opt-outs and Bot allowlists are preserved.
public struct MobileNotificationPreference: Codable, Equatable, Sendable {
    public enum ReplyScope: String, Codable, Equatable, Sendable {
        case all
        case selected
    }

    public struct RegistrationPayload: Equatable, Sendable {
        public let notificationsEnabled: Bool
        public let cliEnabled: Bool
        public let replyMode: String
        public let replyBotIDs: [String]
        public let mutedBotIDs: [String]
        public let activityBotEnabled: Bool
        public let activityCliEnabled: Bool
        public let rules: MobileNotificationRules.PushPayload
        public let features: [String]
    }

    public static let storageKeyPrefix = "nexbot.notifications.v2."
    public static let legacyReplyKeyPrefix = "nexbot.apns.replies."
    public static let legacyCliNotifyKey = "nexbot.cliNotify"
    public static let supportedFeatures = ["withdraw"]

    public var enabled: Bool
    public var cliEnabled: Bool
    public var replyScope: ReplyScope
    public var replyBotIDs: [String]
    public var mutedBotIDs: [String]
    public var legacyCustomScope: Bool
    public var rules: MobileNotificationRules

    public init(
        enabled: Bool = true,
        cliEnabled: Bool = true,
        replyScope: ReplyScope = .all,
        replyBotIDs: [String] = [],
        mutedBotIDs: [String] = [],
        legacyCustomScope: Bool = false,
        rules: MobileNotificationRules? = nil
    ) {
        let resolvedRules = (rules ?? (enabled ? MobileNotificationRules() : .allOff)).clamped
        self.rules = resolvedRules
        self.enabled = rules != nil ? resolvedRules.anyEnabled : enabled
        self.cliEnabled = replyScope == .all ? true : cliEnabled
        self.replyScope = replyScope
        self.replyBotIDs = Array(Set(replyBotIDs.filter { !$0.isEmpty })).sorted()
        self.mutedBotIDs = Array(Set(mutedBotIDs.filter { !$0.isEmpty })).sorted()
        self.legacyCustomScope = replyScope == .selected && legacyCustomScope
    }

    enum CodingKeys: String, CodingKey {
        case enabled, cliEnabled, replyScope, replyBotIDs, mutedBotIDs, legacyCustomScope, rules
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let decodedEnabled = (try? c.decode(Bool.self, forKey: .enabled)) ?? true
        let decodedScope = (try? c.decode(ReplyScope.self, forKey: .replyScope)) ?? .all
        let decodedCli = (try? c.decode(Bool.self, forKey: .cliEnabled)) ?? true
        let decodedReply = (try? c.decode([String].self, forKey: .replyBotIDs)) ?? []
        let decodedMuted = (try? c.decode([String].self, forKey: .mutedBotIDs)) ?? []
        let decodedLegacy = (try? c.decode(Bool.self, forKey: .legacyCustomScope)) ?? false
        let decodedRules = try? c.decodeIfPresent(MobileNotificationRules.self, forKey: .rules)
        // Migrate v2 `enabled=false` to all three categories off while preserving per-bot mutes.
        let resolvedRules = (decodedRules ?? (decodedEnabled ? MobileNotificationRules() : .allOff)).clamped
        self.rules = resolvedRules
        self.enabled = decodedRules != nil ? resolvedRules.anyEnabled : decodedEnabled
        self.cliEnabled = decodedScope == .all ? true : decodedCli
        self.replyScope = decodedScope
        self.replyBotIDs = Array(Set(decodedReply.filter { !$0.isEmpty })).sorted()
        self.mutedBotIDs = Array(Set(decodedMuted.filter { !$0.isEmpty })).sorted()
        self.legacyCustomScope = decodedScope == .selected && decodedLegacy
    }

    public static func loadOrMigrate(
        coreID: String,
        defaults: UserDefaults = .standard,
        consumeLegacyCliKey: Bool = true
    ) -> MobileNotificationPreference {
        guard !coreID.isEmpty else {
            return MobileNotificationPreference(
                enabled: false,
                cliEnabled: false,
                replyScope: .selected,
                replyBotIDs: [],
                mutedBotIDs: [],
                legacyCustomScope: false
            )
        }
        let key = storageKeyPrefix + coreID
        if let data = defaults.data(forKey: key),
           let saved = try? JSONDecoder().decode(MobileNotificationPreference.self, from: data) {
            return saved
        }
        let legacyCli = defaults.string(forKey: legacyCliNotifyKey)
        let legacyReplyKey = legacyReplyKeyPrefix + coreID
        let hasLegacyReplies = defaults.object(forKey: legacyReplyKey) != nil
        let legacyReplies = Array(Set((defaults.stringArray(forKey: legacyReplyKey) ?? []).filter { !$0.isEmpty })).sorted()

        let migrated: MobileNotificationPreference
        if !hasLegacyReplies {
            if legacyCli == "0" {
                // Respect an explicit off setting from the previous version; turning it back on enters full mode.
                migrated = MobileNotificationPreference(enabled: false, cliEnabled: true, replyScope: .all)
            } else {
                // Never explicitly configured (nil) or already enabled main-session alerts ("1") with no Bot allowlist.
                migrated = MobileNotificationPreference(enabled: true, cliEnabled: true, replyScope: .all)
            }
        } else if legacyCli == "0" && legacyReplies.isEmpty {
            migrated = MobileNotificationPreference(enabled: false, cliEnabled: true, replyScope: .all)
        } else {
            // Preserve the legacy custom allowlist without widening scope; UI offers a one-tap switch to all.
            migrated = MobileNotificationPreference(
                enabled: true,
                cliEnabled: legacyCli == "1",
                replyScope: .selected,
                replyBotIDs: legacyReplies,
                mutedBotIDs: [],
                legacyCustomScope: true
            )
        }
        migrated.save(coreID: coreID, defaults: defaults)
        if consumeLegacyCliKey {
            defaults.removeObject(forKey: legacyCliNotifyKey)
        }
        return migrated
    }

    public func save(coreID: String, defaults: UserDefaults = .standard) {
        guard !coreID.isEmpty, let data = try? JSONEncoder().encode(self) else { return }
        defaults.set(data, forKey: Self.storageKeyPrefix + coreID)
    }

    public mutating func setEnabled(_ on: Bool) {
        enabled = on
        if !on {
            rules = MobileNotificationRules(
                attention: false,
                completion: .off,
                replies: false,
                quiet: rules.quiet,
                quietStart: rules.quietStart,
                quietEnd: rules.quietEnd
            )
        } else {
            if !rules.anyEnabled {
                rules.attention = true
                rules.completion = .always
                rules.replies = true
            }
            if replyScope == .all {
                cliEnabled = true
            }
        }
    }

    public mutating func setRules(_ next: MobileNotificationRules) {
        rules = next.clamped
        enabled = rules.anyEnabled
        if legacyCustomScope {
            replyScope = .all
            replyBotIDs = []
            legacyCustomScope = false
            cliEnabled = true
        }
    }

    public mutating func switchToAll() {
        enabled = true
        cliEnabled = true
        replyScope = .all
        replyBotIDs = []
        mutedBotIDs = []
        legacyCustomScope = false
        if !rules.anyEnabled {
            rules.attention = true
            rules.completion = .always
            rules.replies = true
        }
    }

    public mutating func toggleBotReply(_ botID: String) {
        guard !botID.isEmpty else { return }
        if replyScope == .all {
            var set = Set(mutedBotIDs)
            if !set.insert(botID).inserted { set.remove(botID) }
            mutedBotIDs = set.sorted()
        } else {
            var set = Set(replyBotIDs)
            if !set.insert(botID).inserted { set.remove(botID) }
            replyBotIDs = set.sorted()
        }
    }

    public var effectiveCliEnabled: Bool {
        enabled && (rules.attention || rules.completion != .off) && (replyScope == .all || cliEnabled)
    }

    public var allowsActivityCli: Bool {
        !legacyCustomScope || cliEnabled
    }

    public func isBotReplyEnabled(_ botID: String) -> Bool {
        guard enabled else { return false }
        if replyScope == .all { return !mutedBotIDs.contains(botID) }
        return replyBotIDs.contains(botID)
    }

    public func allowsBotNotification(botID: String, kind: BotNotificationKind) -> Bool {
        guard enabled else { return false }
        switch kind {
        case .approval:
            return rules.attention
        case .urgentReply:
            return rules.attention && isBotReplyEnabled(botID)
        case .report:
            return rules.completion != .off && isBotReplyEnabled(botID)
        case .reply:
            return rules.replies && isBotReplyEnabled(botID)
        case .knowledgeReminder:
            return isBotReplyEnabled(botID)
        }
    }

    public var mutedBotCount: Int {
        replyScope == .all ? mutedBotIDs.count : 0
    }

    public var customScopeSummary: String {
        let count = replyBotIDs.count
        switch (cliEnabled, count > 0) {
        case (true, true): return "当前沿用旧范围：主会话与 \(count) 个 Bot"
        case (true, false): return "当前沿用旧范围：仅提醒 Agent 主会话"
        case (false, true): return "当前沿用旧范围：仅提醒 \(count) 个已选 Bot"
        case (false, false): return "当前沿用旧范围：仅提醒待处理审批"
        }
    }

    public func registrationPayload(
        currentBotIDs: [String],
        liveActivityEnabled: Bool,
        timeZone: String = TimeZone.current.identifier
    ) -> RegistrationPayload {
        let notificationsOn = enabled && rules.anyEnabled
        let allMode = notificationsOn && replyScope == .all
        let muted = allMode ? Array(Set(mutedBotIDs.filter { !$0.isEmpty })).sorted() : []
        let replyIDs: [String]
        if !notificationsOn || !rules.replies {
            replyIDs = []
        } else if allMode {
            // Also populate current non-muted bots for graceful compatibility with older Cores.
            let mutedSet = Set(muted)
            replyIDs = Array(Set(currentBotIDs.filter { !$0.isEmpty && !mutedSet.contains($0) }).sorted().prefix(1000))
        } else {
            replyIDs = Array(Set(replyBotIDs.filter { !$0.isEmpty }).sorted().prefix(1000))
        }
        return RegistrationPayload(
            notificationsEnabled: notificationsOn,
            cliEnabled: effectiveCliEnabled,
            replyMode: allMode && rules.replies ? "all" : "selected",
            replyBotIDs: replyIDs,
            mutedBotIDs: muted,
            activityBotEnabled: liveActivityEnabled,
            activityCliEnabled: liveActivityEnabled && allowsActivityCli,
            rules: rules.pushPayload(timeZone: timeZone),
            features: Self.supportedFeatures
        )
    }
}

/// Pure serial coalescing state machine for push registration uploads.
/// Ensures A -> B -> A converges to A, collapses duplicate queued targets under slow networks,
/// stops without busy-looping on failure (retrying on a subsequent sync), and rejects stale
/// completions after workspace switch, logout, or reset.
public struct MobilePushSyncState<Target: Equatable & Sendable>: Sendable {
    public struct Job: Equatable, Sendable {
        public let generation: UInt64
        public let target: Target

        public init(generation: UInt64, target: Target) {
            self.generation = generation
            self.target = target
        }
    }

    public struct Completion: Equatable, Sendable {
        public let accepted: Bool
        public let next: Job?

        public init(accepted: Bool, next: Job?) {
            self.accepted = accepted
            self.next = next
        }
    }

    public enum SyncDecision: Equatable, Sendable {
        /// Idle and the server has already acknowledged this exact target (`desired` updated).
        case alreadyAcknowledged
        /// Idle automatic retry deferred until the failure cooldown expires.
        case deferredByCooldown
        /// Another upload is in flight; `desired` has been updated so completion converges to it.
        case coalescedInFlight
        /// Idle and ready to upload immediately (`desired` and `inFlight` set to `target`).
        case start(Job)
    }

    public private(set) var generation: UInt64 = 0
    public private(set) var desired: Target?
    public private(set) var inFlight: Target?
    public private(set) var acknowledged: Target?
    public private(set) var lastAcknowledgedAt: Date?
    public private(set) var lastFailureAt: Date?
    public private(set) var lastServerMismatchInvalidatedAt: Date?

    public init() {}

    /// Unified sync entry decision used by `RemoteNotifications.sync`.
    /// When a request is already in flight, always updates `desired` (even if `acknowledged == target`,
    /// e.g. A confirmed -> B in flight -> A selected again) so completion converges to the latest target.
    public mutating func planSync(
        _ target: Target,
        automatic: Bool,
        now: Date = Date(),
        failureCooldown: TimeInterval = 10
    ) -> SyncDecision {
        if inFlight != nil {
            desired = target
            return .coalescedInFlight
        }
        if acknowledged == target {
            desired = target
            return .alreadyAcknowledged
        }
        if automatic && desired == target && !canAttemptAutomaticSync(now: now, failureCooldown: failureCooldown) {
            return .deferredByCooldown
        }
        desired = target
        inFlight = target
        return .start(Job(generation: generation, target: target))
    }

    /// Records the newest target. Returns a job to run immediately when idle and not already
    /// acknowledged; while a request is in flight, merely updates `desired` so duplicates coalesce
    /// and completion converges to the newest target.
    public mutating func enqueue(_ target: Target) -> Job? {
        switch planSync(target, automatic: false) {
        case .start(let job): return job
        case .alreadyAcknowledged, .deferredByCooldown, .coalescedInFlight: return nil
        }
    }

    /// Processes the outcome of `job`. Returns `accepted == false` for stale jobs from a previous
    /// generation. Never returns the same failed target to avoid busy retry loops; if `desired`
    /// moved while `job` was in flight (e.g. A -> B -> A), immediately schedules `desired`.
    public mutating func complete(_ job: Job, registered: Bool?, now: Date = Date()) -> Completion {
        guard job.generation == generation, inFlight == job.target else {
            return Completion(accepted: false, next: nil)
        }
        inFlight = nil
        if registered == true {
            acknowledged = job.target
            lastAcknowledgedAt = now
            lastFailureAt = nil
        } else {
            // An uncertain/failed or disabled attempt invalidates any earlier acknowledgement so
            // a future sync will retry rather than assuming the server still holds an older target.
            acknowledged = nil
            lastAcknowledgedAt = nil
            lastFailureAt = now
        }
        guard let latest = desired, latest != job.target else {
            return Completion(accepted: true, next: nil)
        }
        if acknowledged == latest {
            return Completion(accepted: true, next: nil)
        }
        inFlight = latest
        return Completion(accepted: true, next: Job(generation: generation, target: latest))
    }

    /// Rate-limits automatic retries after a recent failure so reconnects or scene changes never busy-loop.
    public func canAttemptAutomaticSync(now: Date = Date(), failureCooldown: TimeInterval = 10) -> Bool {
        guard let lastFailureAt else { return true }
        return now.timeIntervalSince(lastFailureAt) >= failureCooldown
    }

    /// Invalidates an older acknowledgement on foreground return or reconnect (for Cores that do not
    /// report `apnsRegistered`) without disturbing an in-flight upload.
    @discardableResult
    public mutating func invalidateAcknowledgedIfStale(now: Date = Date(), maxAge: TimeInterval = 60) -> Bool {
        guard inFlight == nil, acknowledged != nil,
              let lastAcknowledgedAt, now.timeIntervalSince(lastAcknowledgedAt) >= maxAge else {
            return false
        }
        acknowledged = nil
        self.lastAcknowledgedAt = nil
        return true
    }

    /// Invalidates a local acknowledgement when Core reports the session is no longer registered,
    /// rate-limited so a server misconfiguration cannot cause an infinite re-register loop.
    @discardableResult
    public mutating func invalidateAcknowledgedForServerMismatch(now: Date = Date(), cooldown: TimeInterval = 15) -> Bool {
        guard inFlight == nil, acknowledged != nil else { return false }
        if let prev = lastServerMismatchInvalidatedAt, now.timeIntervalSince(prev) < cooldown {
            return false
        }
        acknowledged = nil
        lastAcknowledgedAt = nil
        lastServerMismatchInvalidatedAt = now
        return true
    }

    /// Drops all pending, in-flight, and acknowledged state (logout, workspace switch, revoked auth).
    public mutating func reset() {
        generation &+= 1
        desired = nil
        inFlight = nil
        acknowledged = nil
        lastAcknowledgedAt = nil
        lastFailureAt = nil
        lastServerMismatchInvalidatedAt = nil
    }

    /// Clears acknowledgement and invalidates in-flight jobs (e.g. Core rebooted or token rotated)
    /// so the next `enqueue` performs a fresh upload.
    public mutating func invalidate() {
        generation &+= 1
        inFlight = nil
        acknowledged = nil
        lastAcknowledgedAt = nil
        lastFailureAt = nil
    }
}

/// Platform-independent snapshot of iOS system notification permissions and display surfaces.
public struct MobileNotificationSystemSettings: Equatable, Sendable {
    public enum Authorization: Equatable, Sendable {
        case notDetermined
        case denied
        case authorized
        case provisional
        case ephemeral

        public var isAllowed: Bool {
            switch self {
            case .authorized, .provisional, .ephemeral: true
            case .notDetermined, .denied: false
            }
        }
    }

    public enum DisplaySetting: Equatable, Sendable {
        case notSupported
        case disabled
        case enabled
    }

    public var authorization: Authorization
    public var lockScreen: DisplaySetting
    public var alert: DisplaySetting
    public var notificationCenter: DisplaySetting

    public init(
        authorization: Authorization = .notDetermined,
        lockScreen: DisplaySetting = .notSupported,
        alert: DisplaySetting = .notSupported,
        notificationCenter: DisplaySetting = .notSupported
    ) {
        self.authorization = authorization
        self.lockScreen = lockScreen
        self.alert = alert
        self.notificationCenter = notificationCenter
    }

    public var isLockScreenDisabled: Bool {
        authorization.isAllowed && lockScreen == .disabled
    }

    public var isNotificationCenterDisabled: Bool {
        authorization.isAllowed && notificationCenter == .disabled
    }

    public var areAllDisplaysDisabled: Bool {
        authorization.isAllowed
            && lockScreen == .disabled
            && alert == .disabled
            && notificationCenter == .disabled
    }
}

/// Truthful push delivery readiness resolved from local permissions, device token, and server confirmation.
/// Never displays an unconfirmed or failed push registration as ready, and never includes raw errors or secrets.
public enum MobilePushReadiness: Equatable, Sendable {
    public enum Action: Equatable, Sendable {
        case none
        case openSettings
        case requestPermission
        case retry
    }

    case disabled
    case permissionDenied
    case permissionNotDetermined
    case serverUnconfigured
    case bundleMismatch
    case environmentMissing
    case deviceTokenFailed
    case uploadFailed
    case disconnected
    case confirming
    case deliveryIssue
    case alertsDisabled
    case lockScreenAndNotificationCenterDisabled
    case notificationCenterDisabled
    case lockScreenDisabled
    case ready

    public struct Input: Equatable, Sendable {
        public var masterEnabled: Bool
        public var system: MobileNotificationSystemSettings
        public var hasWorkspaceState: Bool
        public var isConnected: Bool
        public var serverApnsTopic: String?
        public var appBundleID: String?
        public var hasValidApnsEnvironment: Bool
        public var serverRejectedDisabled: Bool
        public var deviceTokenFailed: Bool
        public var uploadFailed: Bool
        public var hasDeviceToken: Bool
        public var isSyncing: Bool
        public var registrationConfirmed: Bool
        public var serverRegistered: Bool?
        public var serverDeliveryIssue: Bool

        public init(
            masterEnabled: Bool,
            system: MobileNotificationSystemSettings,
            hasWorkspaceState: Bool,
            isConnected: Bool,
            serverApnsTopic: String?,
            appBundleID: String?,
            hasValidApnsEnvironment: Bool,
            serverRejectedDisabled: Bool,
            deviceTokenFailed: Bool,
            uploadFailed: Bool,
            hasDeviceToken: Bool,
            isSyncing: Bool,
            registrationConfirmed: Bool,
            serverRegistered: Bool?,
            serverDeliveryIssue: Bool
        ) {
            self.masterEnabled = masterEnabled
            self.system = system
            self.hasWorkspaceState = hasWorkspaceState
            self.isConnected = isConnected
            self.serverApnsTopic = serverApnsTopic
            self.appBundleID = appBundleID
            self.hasValidApnsEnvironment = hasValidApnsEnvironment
            self.serverRejectedDisabled = serverRejectedDisabled
            self.deviceTokenFailed = deviceTokenFailed
            self.uploadFailed = uploadFailed
            self.hasDeviceToken = hasDeviceToken
            self.isSyncing = isSyncing
            self.registrationConfirmed = registrationConfirmed
            self.serverRegistered = serverRegistered
            self.serverDeliveryIssue = serverDeliveryIssue
        }
    }

    public static func resolve(_ input: Input) -> MobilePushReadiness {
        guard input.masterEnabled else { return .disabled }
        switch input.system.authorization {
        case .denied:
            return .permissionDenied
        case .notDetermined:
            return .permissionNotDetermined
        case .authorized, .provisional, .ephemeral:
            break
        }
        guard input.hasWorkspaceState else {
            return input.isConnected ? .confirming : .disconnected
        }
        if input.serverRejectedDisabled || input.serverApnsTopic == nil {
            return .serverUnconfigured
        }
        if let topic = input.serverApnsTopic, topic != input.appBundleID {
            return .bundleMismatch
        }
        if !input.hasValidApnsEnvironment {
            return .environmentMissing
        }
        if input.deviceTokenFailed {
            return .deviceTokenFailed
        }
        if input.uploadFailed {
            return .uploadFailed
        }
        if !input.isConnected {
            return .disconnected
        }
        if input.isSyncing || !input.hasDeviceToken || !input.registrationConfirmed || input.serverRegistered == false {
            return .confirming
        }
        if input.system.areAllDisplaysDisabled {
            return .alertsDisabled
        }
        if input.system.isLockScreenDisabled && input.system.isNotificationCenterDisabled {
            return .lockScreenAndNotificationCenterDisabled
        }
        if input.system.isNotificationCenterDisabled {
            return .notificationCenterDisabled
        }
        if input.system.isLockScreenDisabled {
            return .lockScreenDisabled
        }
        if input.serverDeliveryIssue {
            return .deliveryIssue
        }
        return .ready
    }

    /// True while Core already holds an active alert push registration for this session, so a
    /// transient re-upload failure (such as updating a Live Activity token) must not simultaneously
    /// turn on local fallback notifications and double-deliver.
    public static func hasActiveServerRegistration(
        enabled: Bool,
        authorized: Bool,
        serverRejectedDisabled: Bool,
        deviceTokenFailed: Bool,
        registrationConfirmed: Bool,
        serverRegistered: Bool?,
        lastConfirmedAlertsEnabled: Bool?
    ) -> Bool {
        guard enabled, authorized, !serverRejectedDisabled, !deviceTokenFailed else { return false }
        if registrationConfirmed { return true }
        guard serverRegistered == true else { return false }
        return lastConfirmedAlertsEnabled ?? true
    }

    public var statusText: String? {
        switch self {
        case .disabled, .ready: nil
        case .permissionDenied: "系统通知已关闭，请在系统设置中开启"
        case .permissionNotDetermined: "未获取系统通知权限，请先允许通知"
        case .serverUnconfigured: "服务端未配置推送，锁屏或后台无法接收"
        case .bundleMismatch: "服务端推送配置与当前应用不匹配"
        case .environmentMissing: "当前安装包未配置推送环境"
        case .deviceTokenFailed: "设备推送注册失败，锁屏或后台暂时无法接收"
        case .uploadFailed: "推送注册失败，锁屏或后台暂时无法接收"
        case .disconnected: "当前未连接服务端，恢复后重新确认推送"
        case .confirming: "正在确认推送连接…"
        case .deliveryIssue: "近期服务端推送投递异常，后台可能收不到提醒"
        case .alertsDisabled: "系统已关闭锁屏、通知中心与横幅显示，请在系统设置中开启"
        case .lockScreenAndNotificationCenterDisabled: "系统未开启锁屏与通知中心显示，仅横幅不会保留卡片"
        case .notificationCenterDisabled: "系统未开启通知中心显示，通知中心不会保留卡片"
        case .lockScreenDisabled: "系统未开启锁屏显示，锁屏时收不到提醒卡片"
        }
    }

    public var isWarning: Bool {
        switch self {
        case .disabled, .ready, .confirming, .disconnected: false
        case .permissionDenied, .permissionNotDetermined, .serverUnconfigured, .bundleMismatch,
             .environmentMissing, .deviceTokenFailed, .uploadFailed, .deliveryIssue,
             .alertsDisabled, .lockScreenAndNotificationCenterDisabled,
             .notificationCenterDisabled, .lockScreenDisabled: true
        }
    }

    public var action: Action {
        switch self {
        case .permissionDenied, .alertsDisabled, .lockScreenAndNotificationCenterDisabled,
             .notificationCenterDisabled, .lockScreenDisabled: .openSettings
        case .permissionNotDetermined: .requestPermission
        case .deviceTokenFailed, .uploadFailed, .deliveryIssue: .retry
        case .disabled, .serverUnconfigured, .bundleMismatch, .environmentMissing,
             .disconnected, .confirming, .ready: .none
        }
    }

    public var actionTitle: String? {
        switch action {
        case .openSettings: "前往设置"
        case .requestPermission: "允许通知"
        case .retry: "重试"
        case .none: nil
        }
    }

    /// Concise trailing status label for the merged 「通知」 entry row in「我的」and「设置 → 通用」.
    public static func entryStatusText(
        rules: MobileNotificationRules,
        liveActivityEnabled: Bool,
        readiness: MobilePushReadiness
    ) -> String {
        if !rules.anyEnabled {
            return liveActivityEnabled ? "仅灵动岛" : "已关闭"
        }
        switch readiness {
        case .permissionDenied, .alertsDisabled:
            return "未开启"
        case .permissionNotDetermined, .deviceTokenFailed, .uploadFailed, .deliveryIssue,
             .serverUnconfigured, .bundleMismatch, .environmentMissing,
             .lockScreenAndNotificationCenterDisabled, .notificationCenterDisabled, .lockScreenDisabled:
            return "需处理"
        case .disabled:
            return liveActivityEnabled ? "仅灵动岛" : "已关闭"
        case .disconnected, .confirming, .ready:
            return rules.quiet ? "安静时段" : "已开启"
        }
    }
}

/// Platform-independent interruption level mirroring `UNNotificationInterruptionLevel`.
public enum MobileNotificationInterruptionLevel: Equatable, Sendable {
    case passive
    case active
    case timeSensitive
    case critical
}

/// Foreground presentation decision for iOS notifications (remote APNs and local fallback).
public enum MobileForegroundNotificationDecision: Equatable, Sendable {
    case suppress
    case present(banner: Bool, list: Bool, sound: Bool)
}

public enum MobileForegroundNotificationPolicy {
    public static func decide(
        activeSessionID: String?,
        payloadSessionID: String?,
        cliSessionKey: String?,
        botID: String?,
        botKind: String?,
        interruptionLevel: MobileNotificationInterruptionLevel = .active,
        hasSound: Bool,
        isViewingCliSession: (String) -> Bool,
        activeBotID: String?,
        preference: MobileNotificationPreference?
    ) -> MobileForegroundNotificationDecision {
        // Fail closed on account/workspace mismatch or logged-out state.
        guard let activeSessionID, !activeSessionID.isEmpty,
              let payloadSessionID, payloadSessionID == activeSessionID else {
            return .suppress
        }
        let presentation: MobileForegroundNotificationDecision = switch interruptionLevel {
        case .passive:
            // Passive ordinary replies and throttled items stay quietly in Notification Center without a banner.
            .present(banner: false, list: true, sound: false)
        case .active, .timeSensitive, .critical:
            .present(banner: true, list: true, sound: hasSound)
        }
        if let cliSessionKey, !cliSessionKey.isEmpty {
            if let preference, !preference.effectiveCliEnabled {
                return .suppress
            }
            if isViewingCliSession(cliSessionKey) {
                return .suppress
            }
            return presentation
        }
        if let botID, !botID.isEmpty {
            let resolvedKind = BotNotificationKind(rawValue: botKind ?? "") ?? .reply
            if let preference, !preference.allowsBotNotification(botID: botID, kind: resolvedKind) {
                return .suppress
            }
            if activeBotID == botID && resolvedKind != .approval {
                return .suppress
            }
            return presentation
        }
        return .suppress
    }
}

/// Pure guard tracking workspace identity and mutation sequence across async authorization prompts,
/// preventing a late authorization reply from applying to another workspace or overwriting a newer choice.
public struct MobilePreferenceAuthGuard: Equatable, Sendable {
    public struct Ticket: Equatable, Sendable {
        public let scopeID: String
        public let version: UInt64
    }

    public private(set) var scopeID: String = ""
    public private(set) var version: UInt64 = 0

    public init() {}

    public mutating func switchScope(_ nextScopeID: String) {
        scopeID = nextScopeID
        version &+= 1
    }

    public mutating func reset() {
        scopeID = ""
        version &+= 1
    }

    @discardableResult
    public mutating func recordMutation() -> Ticket {
        version &+= 1
        return Ticket(scopeID: scopeID, version: version)
    }

    public func isSameScope(_ ticket: Ticket) -> Bool {
        !scopeID.isEmpty && scopeID == ticket.scopeID
    }

    public func isCurrent(_ ticket: Ticket) -> Bool {
        isSameScope(ticket) && version == ticket.version
    }
}

#if os(iOS)
private struct PushRegistration: Encodable {
    let platform = "ios"
    let token: String
    let activityToken: String?
    let startToken: String?
    let activityBotEnabled: Bool?
    let activityCliEnabled: Bool?
    let notificationsEnabled: Bool?
    let replyMode: String?
    let mutedBotIds: [String]?
    let appearance: String?
    let rules: MobileNotificationRules.PushPayload?
    let features: [String]?
    let environment: String
    let bundleId: String
    let cliEnabled: Bool
    let replyBotIds: [String]
}

private struct PushStatus: Decodable, Sendable {
    let enabled: Bool
}

extension CoreClient {
    public func registerPush(token: String, environment: String, bundleID: String,
                             cliEnabled: Bool, replyBotIDs: [String],
                             activityToken: String? = nil, activityBotEnabled: Bool? = nil,
                             activityCliEnabled: Bool? = nil,
                             notificationsEnabled: Bool? = nil,
                             replyMode: String? = nil,
                             mutedBotIDs: [String]? = nil,
                             appearance: String? = nil,
                             rules: MobileNotificationRules.PushPayload? = nil,
                             startToken: String? = nil,
                             features: [String]? = nil) async throws -> Bool {
        let body = PushRegistration(token: token, activityToken: activityToken,
                                    startToken: startToken,
                                    activityBotEnabled: activityBotEnabled,
                                    activityCliEnabled: activityCliEnabled,
                                    notificationsEnabled: notificationsEnabled,
                                    replyMode: replyMode,
                                    mutedBotIds: mutedBotIDs,
                                    appearance: appearance,
                                    rules: rules,
                                    features: features,
                                    environment: environment,
                                    bundleId: bundleID, cliEnabled: cliEnabled, replyBotIds: replyBotIDs)
        let status: PushStatus = try await post("/api/client/push/register", body: body)
        return status.enabled
    }

    public func unregisterPush() async throws {
        try await post("/api/client/push/unregister", body: EmptyBody(), timeout: 3)
    }
}
#endif
