/// A phone shows one entry for a decision, its dispatch and any explicitly linked runs.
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
}
