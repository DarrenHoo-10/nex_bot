import Foundation

/// Platform tag sent with foreground first-visible-character latency samples.
public enum ClientLatencyPlatform: String, Sendable, Codable {
    case macos
    case ios
    case web
    case windows
    case android

    public static var current: Self {
        #if os(macOS)
        return .macos
        #else
        return .ios
        #endif
    }
}

public struct ClientLatencySample: Sendable, Equatable {
    public let botID: String
    public let taskID: String
    public let firstVisibleMs: Int
    public let platform: ClientLatencyPlatform

    public init(botID: String, taskID: String, firstVisibleMs: Int, platform: ClientLatencyPlatform) {
        self.botID = botID
        self.taskID = taskID
        self.firstVisibleMs = firstVisibleMs
        self.platform = platform
    }
}

/// Monotonic (`ContinuousClock`) foreground E2E first-visible-character latency tracker for Apple clients.
///
/// - Uses local monotonic elapsed time (immune to wall-clock adjustments).
/// - Excludes placeholders, empty/whitespace heartbeats, thinking/tool-only items, errors,
///   replays, and inactive/backgrounded views.
/// - Never fabricates client samples from server timestamps.
/// - Reports at most once per task.
public final class BotLatencyTracker {
    private struct Pending {
        let clientID: String
        let botID: String
        let submittedAt: ContinuousClock.Instant
        var taskID: String?
    }

    private static let maxLatencyMs = 600_000
    private static let maxReportedHistory = 256
    private static let placeholderTexts: Set<String> = [
        "...", "…", "……",
        "思考中", "思考中...", "思考中…",
        "正在思考", "正在思考...", "正在思考…",
        "正在处理", "正在处理...", "正在处理…",
        "Thinking...", "Thinking…",
    ]

    private let now: () -> ContinuousClock.Instant
    private var pendingByClient: [String: Pending] = [:]
    private var pendingByTask: [String: String] = [:]
    private var reportedTasks: [String] = []
    private var reportedSet: Set<String> = []

    public init(now: @escaping () -> ContinuousClock.Instant = { ContinuousClock.now }) {
        self.now = now
    }

    public static func hasVisibleAssistantBody(_ text: String) -> Bool {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return false }
        return !placeholderTexts.contains(trimmed)
    }

    /// Starts a monotonic timer when submitted in the foreground. Background submits are ignored.
    public func beginSubmit(clientID: String, botID: String, foreground: Bool) {
        guard !clientID.isEmpty, !botID.isEmpty, foreground else { return }
        pendingByClient[clientID] = Pending(clientID: clientID, botID: botID, submittedAt: now(), taskID: nil)
    }

    public func bindTask(clientID: String, taskID: String?) {
        guard var pending = pendingByClient[clientID] else { return }
        guard let taskID, !taskID.isEmpty, !reportedSet.contains(taskID) else {
            pendingByClient.removeValue(forKey: clientID)
            return
        }
        pending.taskID = taskID
        pendingByClient[clientID] = pending
        pendingByTask[taskID] = clientID
    }

    public func cancel(clientID: String) {
        guard let pending = pendingByClient.removeValue(forKey: clientID) else { return }
        if let taskID = pending.taskID {
            pendingByTask.removeValue(forKey: taskID)
        }
    }

    public func invalidateTask(_ taskID: String) {
        guard let clientID = pendingByTask.removeValue(forKey: taskID) else { return }
        pendingByClient.removeValue(forKey: clientID)
    }

    public func invalidateAll() {
        pendingByClient.removeAll()
        pendingByTask.removeAll()
    }

    public func observeVisible(
        taskID: String?,
        text: String,
        role: String = "assistant",
        kind: String = "message",
        foreground: Bool,
        isReplay: Bool = false,
        isPlaceholder: Bool = false,
        isThinking: Bool = false,
        isToolOnly: Bool = false,
        platform: ClientLatencyPlatform = .current
    ) -> ClientLatencySample? {
        guard let taskID, let clientID = pendingByTask[taskID], let pending = pendingByClient[clientID] else {
            return nil
        }
        if isReplay || !foreground {
            invalidateTask(taskID)
            return nil
        }
        if isPlaceholder || isThinking || isToolOnly { return nil }
        if role != "assistant" { return nil }
        if kind == "error" || kind == "system" {
            invalidateTask(taskID)
            return nil
        }
        guard Self.hasVisibleAssistantBody(text) else { return nil }

        pendingByTask.removeValue(forKey: taskID)
        pendingByClient.removeValue(forKey: clientID)
        guard !reportedSet.contains(taskID) else { return nil }

        let elapsed = pending.submittedAt.duration(to: now())
        let ms = Int((Double(elapsed.components.seconds) * 1000.0 + Double(elapsed.components.attoseconds) / 1e15).rounded())
        guard ms >= 0, ms <= Self.maxLatencyMs else { return nil }

        reportedSet.insert(taskID)
        reportedTasks.append(taskID)
        if reportedTasks.count > Self.maxReportedHistory {
            let dropped = reportedTasks.removeFirst()
            reportedSet.remove(dropped)
        }
        return ClientLatencySample(botID: pending.botID, taskID: taskID, firstVisibleMs: ms, platform: platform)
    }

    public var pendingCount: Int { pendingByClient.count }
}
