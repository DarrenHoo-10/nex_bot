import Foundation

/// What this iPhone wants to hear about. Core applies the rules before it sends, so they hold with the app closed.
public struct MobileNotificationRules: Codable, Equatable, Sendable {
    public enum Completion: String, Codable, CaseIterable, Identifiable, Sendable {
        case always, long, off
        public var id: String { rawValue }
        /// Turns shorter than this are usually still being watched.
        public static let longTurnSeconds = 300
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

    public init() {}

    public func isQuiet(at minutes: Int) -> Bool {
        guard quiet, quietStart != quietEnd else { return false }
        return quietStart < quietEnd ? (quietStart..<quietEnd).contains(minutes) : minutes >= quietStart || minutes < quietEnd
    }
}
