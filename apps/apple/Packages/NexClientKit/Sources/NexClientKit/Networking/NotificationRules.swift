import Foundation

/// What this iPhone wants to hear about. Core applies the rules before it sends, so they hold with the app closed.
public struct MobileNotificationRules: Codable, Equatable, Sendable {
    public enum Completion: String, Codable, CaseIterable, Identifiable, Sendable {
        case always, long, off
        public var id: String { rawValue }
        /// Turns shorter than this are usually still being watched.
        public static let longTurnSeconds = 300
    }

    public struct PushPayload: Codable, Equatable, Sendable {
        public let attention: Bool
        public let completion: Completion
        public let replies: Bool
        public let quiet: Bool
        public let quietStart: Int
        public let quietEnd: Int
        public let timeZone: String

        public init(
            attention: Bool,
            completion: Completion,
            replies: Bool,
            quiet: Bool,
            quietStart: Int,
            quietEnd: Int,
            timeZone: String
        ) {
            self.attention = attention
            self.completion = completion
            self.replies = replies
            self.quiet = quiet
            self.quietStart = MobileNotificationRules.clampMinutes(quietStart)
            self.quietEnd = MobileNotificationRules.clampMinutes(quietEnd)
            self.timeZone = timeZone
        }
    }

    /// Approvals, questions, decisions and failures.
    public var attention = true
    public var completion = Completion.always
    public var replies = true
    /// Inside the window results wait and requests arrive without sound.
    public var quiet = false
    /// Minutes after local midnight. The window may cross it.
    public var quietStart = 22 * 60
    public var quietEnd = 8 * 60

    public static let allOff = MobileNotificationRules(
        attention: false,
        completion: .off,
        replies: false,
        quiet: false,
        quietStart: 22 * 60,
        quietEnd: 8 * 60
    )

    public init(
        attention: Bool = true,
        completion: Completion = .always,
        replies: Bool = true,
        quiet: Bool = false,
        quietStart: Int = 22 * 60,
        quietEnd: Int = 8 * 60
    ) {
        self.attention = attention
        self.completion = completion
        self.replies = replies
        self.quiet = quiet
        self.quietStart = Self.clampMinutes(quietStart)
        self.quietEnd = Self.clampMinutes(quietEnd)
    }

    enum CodingKeys: String, CodingKey {
        case attention, completion, replies, quiet, quietStart, quietEnd
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        attention = (try? c.decodeIfPresent(Bool.self, forKey: .attention)) ?? true
        completion = (try? c.decodeIfPresent(Completion.self, forKey: .completion)) ?? .always
        replies = (try? c.decodeIfPresent(Bool.self, forKey: .replies)) ?? true
        quiet = (try? c.decodeIfPresent(Bool.self, forKey: .quiet)) ?? false
        quietStart = Self.clampMinutes((try? c.decodeIfPresent(Int.self, forKey: .quietStart)) ?? 22 * 60)
        quietEnd = Self.clampMinutes((try? c.decodeIfPresent(Int.self, forKey: .quietEnd)) ?? 8 * 60)
    }

    public static func clampMinutes(_ minutes: Int) -> Int {
        min(max(minutes, 0), 1439)
    }

    public var clamped: MobileNotificationRules {
        MobileNotificationRules(
            attention: attention,
            completion: completion,
            replies: replies,
            quiet: quiet,
            quietStart: Self.clampMinutes(quietStart),
            quietEnd: Self.clampMinutes(quietEnd)
        )
    }

    public var anyEnabled: Bool {
        attention || completion != .off || replies
    }

    public func isQuiet(at minutes: Int) -> Bool {
        guard quiet, quietStart != quietEnd else { return false }
        let start = Self.clampMinutes(quietStart)
        let end = Self.clampMinutes(quietEnd)
        let current = Self.clampMinutes(minutes)
        return start < end ? (start..<end).contains(current) : current >= start || current < end
    }

    public static func currentMinutes(now: Date = Date(), calendar: Calendar = .current) -> Int {
        let parts = calendar.dateComponents([.hour, .minute], from: now)
        return clampMinutes((parts.hour ?? 0) * 60 + (parts.minute ?? 0))
    }

    public func isQuiet(at date: Date = Date(), calendar: Calendar = .current) -> Bool {
        isQuiet(at: Self.currentMinutes(now: date, calendar: calendar))
    }

    public func pushPayload(timeZone: String = TimeZone.current.identifier) -> PushPayload {
        let normalizedZone = timeZone.isEmpty ? "UTC" : timeZone
        return PushPayload(
            attention: attention,
            completion: completion,
            replies: replies,
            quiet: quiet,
            quietStart: Self.clampMinutes(quietStart),
            quietEnd: Self.clampMinutes(quietEnd),
            timeZone: normalizedZone
        )
    }
}

/// Pure rule engine for iOS local fallback notifications, matching Core and Android `filterForRules`.
public enum MobileLocalNotificationPolicy {
    public enum EventKind: Equatable, Sendable {
        /// Approvals, questions, decisions, errors, and urgent Bot replies.
        case attention
        /// Agent turn completion (`done`) or Bot routine/job completion report.
        case completion
        /// Ordinary Bot reply.
        case reply
        /// Proactive knowledge reminder digest.
        case knowledgeReminder
    }

    public enum Decision: Equatable, Sendable {
        case suppress
        case deliver(quiet: Bool)
    }

    /// Evaluates whether a local fallback notification should be delivered and whether quiet-hours
    /// passive/silent delivery applies.
    ///
    /// - Parameters:
    ///   - rules: Active notification rules.
    ///   - kind: Semantic notification category.
    ///   - durationMs: Turn/job duration in milliseconds when known; `nil` is treated as satisfying `.long` so alerts are not missed.
    ///   - at: Current time used to evaluate the quiet-hours window.
    ///   - calendar: Calendar used to extract local hour/minute.
    public static func evaluate(
        rules: MobileNotificationRules,
        kind: EventKind,
        durationMs: Int? = nil,
        at date: Date = Date(),
        calendar: Calendar = .current
    ) -> Decision {
        evaluate(
            rules: rules,
            kind: kind,
            durationMs: durationMs,
            minutesOfDay: MobileNotificationRules.currentMinutes(now: date, calendar: calendar)
        )
    }

    /// Deterministic overload taking local minutes since midnight (`0...1439`).
    public static func evaluate(
        rules: MobileNotificationRules,
        kind: EventKind,
        durationMs: Int? = nil,
        minutesOfDay: Int
    ) -> Decision {
        let quiet = rules.isQuiet(at: minutesOfDay)
        switch kind {
        case .attention:
            guard rules.attention else { return .suppress }
            return .deliver(quiet: quiet)
        case .completion:
            if quiet { return .suppress }
            switch rules.completion {
            case .off:
                return .suppress
            case .long:
                if let durationMs, durationMs < MobileNotificationRules.Completion.longTurnSeconds * 1000 {
                    return .suppress
                }
                return .deliver(quiet: false)
            case .always:
                return .deliver(quiet: false)
            }
        case .reply:
            if quiet || !rules.replies { return .suppress }
            return .deliver(quiet: false)
        case .knowledgeReminder:
            if quiet || !rules.replies { return .suppress }
            return .deliver(quiet: false)
        }
    }

    /// Maps an Agent local notification kind into the rule-engine category.
    public static func eventKind(for cliKind: CliNotificationKind, stage: String? = nil) -> EventKind {
        if cliKind == .reply || stage == "done" {
            return .completion
        }
        return .attention
    }

    /// Maps a Bot local notification kind into the rule-engine category.
    public static func eventKind(for botKind: BotNotificationKind) -> EventKind {
        switch botKind {
        case .approval, .urgentReply: return .attention
        case .report: return .completion
        case .reply: return .reply
        case .knowledgeReminder: return .knowledgeReminder
        }
    }

    /// Formats the lock-screen subtitle matching Core (`状态 · 设备` for Agent, `状态` for Bot reports/approvals, nil for ordinary Bot replies).
    public static func formattedSubtitle(
        stage: String?,
        request: NotificationRequestMetadata?,
        deviceSubtitle: String?
    ) -> String? {
        let status = statusLabel(stage: stage, request: request)
        let device = deviceSubtitle?.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanDevice = (device?.isEmpty == false) ? device : nil
        switch (status, cleanDevice) {
        case (let s?, let d?): return "\(s) · \(d)"
        case (let s?, nil): return s
        case (nil, let d?): return d
        case (nil, nil): return nil
        }
    }

    /// Status phrase agreed with Core (`t21` section 1).
    public static func statusLabel(stage: String?, request: NotificationRequestMetadata?) -> String? {
        if let request {
            switch request.kind {
            case "permission": return "等你批准"
            case "question": return "等你回答"
            case "secret", "secret-fill", "secret-reveal": return "等你填密钥"
            default: break
            }
        }
        guard let stage, !stage.isEmpty else { return nil }
        switch stage {
        case "needs_you": return "等你批准"
        case "decide": return "等你定"
        case "asked": return "等你回答"
        case "error": return "出错了"
        case "done": return "有结果了"
        default: return nil
        }
    }

    /// Resolves `aps.category` for local fallback notifications using the same safety gate as remote pushes.
    public static func categoryIdentifier(
        stage: String?,
        request: NotificationRequestMetadata?,
        isBot: Bool
    ) -> String {
        if NotificationActionPolicy.canQuickApprove(request: request, stage: stage) {
            return NotificationCategoryID.approval
        }
        if NotificationActionPolicy.allowsReply(
            stage: stage,
            botID: isBot ? "bot" : nil,
            cliSessionKey: isBot ? nil : "cli",
            request: request
        ) {
            return NotificationCategoryID.reply
        }
        return NotificationCategoryID.message
    }
}
