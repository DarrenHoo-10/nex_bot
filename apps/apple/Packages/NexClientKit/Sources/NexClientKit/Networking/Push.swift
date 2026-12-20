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
    }

    public static let storageKeyPrefix = "nexbot.notifications.v2."
    public static let legacyReplyKeyPrefix = "nexbot.apns.replies."
    public static let legacyCliNotifyKey = "nexbot.cliNotify"

    public var enabled: Bool
    public var cliEnabled: Bool
    public var replyScope: ReplyScope
    public var replyBotIDs: [String]
    public var mutedBotIDs: [String]
    public var legacyCustomScope: Bool

    public init(
        enabled: Bool = true,
        cliEnabled: Bool = true,
        replyScope: ReplyScope = .all,
        replyBotIDs: [String] = [],
        mutedBotIDs: [String] = [],
        legacyCustomScope: Bool = false
    ) {
        self.enabled = enabled
        self.cliEnabled = replyScope == .all ? true : cliEnabled
        self.replyScope = replyScope
        self.replyBotIDs = Array(Set(replyBotIDs.filter { !$0.isEmpty })).sorted()
        self.mutedBotIDs = Array(Set(mutedBotIDs.filter { !$0.isEmpty })).sorted()
        self.legacyCustomScope = replyScope == .selected && legacyCustomScope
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
        if on && replyScope == .all {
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
        enabled && (replyScope == .all || cliEnabled)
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
        if !kind.requiresReplyOptIn { return true }
        return isBotReplyEnabled(botID)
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

    public func registrationPayload(currentBotIDs: [String], liveActivityEnabled: Bool) -> RegistrationPayload {
        let allMode = enabled && replyScope == .all
        let muted = allMode ? Array(Set(mutedBotIDs.filter { !$0.isEmpty })).sorted() : []
        let replyIDs: [String]
        if !enabled {
            replyIDs = []
        } else if allMode {
            // Also populate current non-muted bots for graceful compatibility with older Cores.
            let mutedSet = Set(muted)
            replyIDs = Array(Set(currentBotIDs.filter { !$0.isEmpty && !mutedSet.contains($0) }).sorted().prefix(1000))
        } else {
            replyIDs = Array(Set(replyBotIDs.filter { !$0.isEmpty }).sorted().prefix(1000))
        }
        return RegistrationPayload(
            notificationsEnabled: enabled,
            cliEnabled: effectiveCliEnabled,
            replyMode: allMode ? "all" : "selected",
            replyBotIDs: replyIDs,
            mutedBotIDs: muted,
            activityBotEnabled: liveActivityEnabled,
            activityCliEnabled: liveActivityEnabled && allowsActivityCli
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

    public private(set) var generation: UInt64 = 0
    public private(set) var desired: Target?
    public private(set) var inFlight: Target?
    public private(set) var acknowledged: Target?

    public init() {}

    /// Records the newest target. Returns a job to run immediately when idle and not already
    /// acknowledged; while a request is in flight, merely updates `desired` so duplicates coalesce
    /// and completion converges to the newest target.
    public mutating func enqueue(_ target: Target) -> Job? {
        desired = target
        guard inFlight == nil else { return nil }
        if acknowledged == target { return nil }
        inFlight = target
        return Job(generation: generation, target: target)
    }

    /// Processes the outcome of `job`. Returns `accepted == false` for stale jobs from a previous
    /// generation. Never returns the same failed target to avoid busy retry loops; if `desired`
    /// moved while `job` was in flight (e.g. A -> B -> A), immediately schedules `desired`.
    public mutating func complete(_ job: Job, registered: Bool?) -> Completion {
        guard job.generation == generation, inFlight == job.target else {
            return Completion(accepted: false, next: nil)
        }
        inFlight = nil
        if registered == true {
            acknowledged = job.target
        } else {
            // An uncertain/failed or disabled attempt invalidates any earlier acknowledgement so
            // a future sync will retry rather than assuming the server still holds an older target.
            acknowledged = nil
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

    /// Drops all pending, in-flight, and acknowledged state (logout, workspace switch, revoked auth).
    public mutating func reset() {
        generation &+= 1
        desired = nil
        inFlight = nil
        acknowledged = nil
    }

    /// Clears acknowledgement and invalidates in-flight jobs (e.g. Core rebooted or token rotated)
    /// so the next `enqueue` performs a fresh upload.
    public mutating func invalidate() {
        generation &+= 1
        inFlight = nil
        acknowledged = nil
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
    let activityBotEnabled: Bool?
    let activityCliEnabled: Bool?
    let notificationsEnabled: Bool?
    let replyMode: String?
    let mutedBotIds: [String]?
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
                             mutedBotIDs: [String]? = nil) async throws -> Bool {
        let body = PushRegistration(token: token, activityToken: activityToken,
                                    activityBotEnabled: activityBotEnabled,
                                    activityCliEnabled: activityCliEnabled,
                                    notificationsEnabled: notificationsEnabled,
                                    replyMode: replyMode,
                                    mutedBotIds: mutedBotIDs,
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
