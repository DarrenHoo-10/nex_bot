import Foundation

/// The board shows one entry for a decision, its dispatch and any explicitly linked runs.
/// A shared session or a legacy time-overlap hint is not proof of ownership.
public struct CliBoardRows: Sendable {
    public let waiting: [CliBoardWaitingItem]
    public let later: [CliBoardWaitingItem]
    public let dispatches: [CliBoardDispatch]
    public let runs: [CliBoardRun]
    public let decisionDispatches: [String: CliBoardDispatch]
    public let linkedRuns: [String: [CliBoardRun]]

    public init(
        _ board: CliBoard, tab: CliBoardTab,
        snoozed: [String: CliBoardWaitingSnooze.Entry], now: Int
    ) {
        let section = board.section(for: tab)
        let byID = Dictionary(section.dispatches.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        var visible: [CliBoardWaitingItem] = []
        var deferred: [CliBoardWaitingItem] = []
        var decisions: [String: CliBoardDispatch] = [:]
        var claimed = Set<String>()
        if tab == .open {
            for item in board.waiting {
                if item.kind == .decide, let id = item.dispatchId, let source = byID[id],
                   source.status == .needsUser, source.sessionKey == item.sessionKey, claimed.insert(id).inserted {
                    decisions[item.id] = source
                }
                if CliBoardWaitingSnooze.isSnoozed(item, in: snoozed, now: now) {
                    deferred.append(item)
                } else {
                    visible.append(item)
                }
            }
        }

        var children: [String: [CliBoardRun]] = [:]
        var separate: [CliBoardRun] = []
        for run in section.runs {
            if let id = run.dispatchId, let source = byID[id], run.leadKey == source.sessionKey {
                children[id, default: []].append(run)
            } else {
                separate.append(run)
            }
        }

        waiting = visible
        later = deferred
        dispatches = section.dispatches.filter { !claimed.contains($0.id) }
        runs = separate
        linkedRuns = children
        decisionDispatches = decisions
    }
}

public extension CliBoardRun {
    /// Show the obstacle first, even if an earlier worker is still running.
    var focusTask: CliBoardTask? {
        tasks.first { $0.status == .failed || $0.status == .blocked }
            ?? tasks.first { $0.status == .running }
            ?? tasks.first { !$0.status.isTerminal }
    }

    var succeededCount: Int { tasks.lazy.filter { $0.status == .succeeded }.count }

    /// A lead can finish after a failed start, including one that never produced a session.
    var allSucceeded: Bool { status == .finished && !tasks.isEmpty && succeededCount == tasks.count }
    var activityLabel: String { allSucceeded ? "已完成" : status.label }

    var activityBrief: String? {
        guard !isLive, let summary, !summary.isEmpty else { return nil }
        let brief = CliTeamBriefing.buildReportBrief(
            brief: nil, body: summary, findings: [], isReview: false, outcome: nil
        ).brief.trimmingCharacters(in: .whitespacesAndNewlines)
        return brief.isEmpty || brief == shortTitle || brief == title.trimmingCharacters(in: .whitespacesAndNewlines) ? nil : brief
    }

    var hasObstacles: Bool { tasks.contains { $0.status == .failed || $0.status == .blocked } }

    var resultLine: String? {
        guard !tasks.isEmpty else { return nil }
        var counts: [CliBoardTaskStatus: Int] = [:]
        for task in tasks { counts[task.status, default: 0] += 1 }
        let successes = counts[.succeeded, default: 0]
        let running = counts[.running, default: 0]
        let waiting = counts[.waiting, default: 0] + counts[.ready, default: 0]
        var parts: [String] = []
        if isLive { parts.append("\(successes)/\(tasks.count) 成功") }
        else if successes > 0 { parts.append("\(successes) 成功") }
        if let failed = counts[.failed] { parts.append("\(failed) 失败") }
        if let blocked = counts[.blocked] { parts.append("\(blocked) 阻塞") }
        if let cancelled = counts[.cancelled] { parts.append("\(cancelled) 取消") }
        if isLive {
            if running > 0 { parts.append("\(running) 进行中") }
            if waiting > 0 { parts.append("\(waiting) 等待中") }
        } else if running + waiting > 0 {
            parts.append("\(running + waiting) 未完成")
        }
        return parts.joined(separator: " · ")
    }
}
