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
