import ActivityKit
import NexClientKit
import SwiftUI

// Keep high-frequency session and workspace observations out of the connected root view.
struct AgentActivityObserver: View {
    let workspace: WorkspaceStore
    let agents: CliAgentsModel
    let session: String?
    @Environment(\.scenePhase) private var phase
    @AppStorage("nexbot.liveActivity") private var enabled = true
    @AppStorage(AppAppearance.storageKey) private var appearance = AppAppearance.system.rawValue

    private struct Candidate {
        let key: String
        let phase: String
        let rank: Int
        let title: String
        let preview: String
        let since: Int
        let source: String
        let botId: String?
        var team: NexActivityAttributes.Item.Team?
        var request: NexActivityAttributes.Item.Request?
    }

    private struct Input: Equatable {
        let scope: String?
        let foreground: Bool
        let state: NexActivityAttributes.ContentState?
    }

    private var input: Input {
        let scope = enabled ? session.map(AgentNotifier.activityScope) : nil
        var state: NexActivityAttributes.ContentState?
        if scope != nil {
            let workspaceState = workspace.state
            let botReady = workspaceState != nil
            var candidates: [Candidate] = []

            // 1. Core-sanitized Bot approvals, active background jobs, and unread reports (never ordinary chat).
            if let botItems = workspaceState?.activityItems {
                for item in botItems {
                    guard ["error", "needs_you", "decide", "asked", "working", "done"].contains(item.phase) else { continue }
                    candidates.append(.init(
                        key: item.key,
                        phase: item.phase,
                        rank: item.rank,
                        title: item.title,
                        preview: item.phase == "working" ? "" : item.preview,
                        since: item.since,
                        source: item.source,
                        botId: item.botId,
                        request: Self.activityRequest(from: item.request, phase: item.phase)
                    ))
                }
            }

            // 2. Agent main sessions, controlled by Live Activity unless restricted by a legacy custom scope.
            let cliEnabled = RemoteNotifications.shared.allowsActivityCli
            let agentSnapshot = cliEnabled ? agents.attention : nil
            if let snapshot = agentSnapshot {
                for item in snapshot.byKey.values where item.dispatch == nil && agents.mobileRoot(item.key) != nil {
                    guard [.error, .needsYou, .decide, .asked, .working, .done].contains(item.phase) else { continue }
                    let nowMs = Int(Date().timeIntervalSince1970 * 1000)
                    let pendingMeta = Self.cliRequestMetadata(
                        for: item,
                        pending: agents.requests.pending(item.key, now: nowMs).first?.view
                    )
                    candidates.append(.init(
                        key: item.key,
                        phase: item.phase.rawValue,
                        rank: item.rank,
                        title: CliNotify.mobileTitle(item.mobileTitle),
                        preview: item.phase == .working ? "" : (item.mobilePreview ?? ""),
                        since: item.since,
                        source: "agent",
                        botId: nil,
                        team: item.mobileTeam.map { .init(total: $0.total, done: $0.done) },
                        request: Self.activityRequest(from: pendingMeta, phase: item.phase.rawValue)
                    ))
                }
            }

            let cliSummary = workspaceState?.cliAgents
            let cliBusyInState = (cliSummary?.running ?? 0) + (cliSummary?.waiting ?? 0) + (cliSummary?.needsYou ?? 0) > 0
            let agentReady = !cliEnabled || agentSnapshot != nil || (botReady && !cliBusyInState)

            // A partial snapshot can show active work, but must not clear the other source's work.
            if (botReady && agentReady) || candidates.contains(where: { $0.phase != "done" }) {
                candidates.sort {
                    if $0.rank != $1.rank { return $0.rank < $1.rank }
                    if $0.since != $1.since { return $0.since > $1.since }
                    return $0.key < $1.key
                }
                var summary = NexActivityAttributes.ContentState()
                var details: [NexActivityAttributes.Item] = []
                for item in candidates {
                    switch item.phase {
                    case "error", "needs_you", "asked", "decide": summary.waiting += 1
                    case "working": summary.working += 1
                    case "done": summary.unread += 1
                    default: continue
                    }
                    if details.count < 2 {
                        details.append(.init(
                            key: item.key,
                            phase: item.phase,
                            title: item.title,
                            preview: item.preview,
                            since: item.since,
                            source: item.source,
                            botId: item.botId,
                            team: item.team,
                            request: item.request
                        ))
                    }
                    if summary.key.isEmpty {
                        summary.key = item.key
                        summary.phase = item.phase
                        summary.source = item.source
                        summary.botId = item.botId
                    }
                }
                summary.items = details
                summary.theme = appearance == AppAppearance.system.rawValue ? nil : appearance
                state = summary
            }
        }
        return Input(scope: scope, foreground: phase == .active, state: state)
    }

    private static func cliRequestMetadata(for item: CliAttentionView, pending: CliRequest?) -> NotificationRequestMetadata? {
        if let direct = item.request { return direct }
        guard let req = pending else { return nil }
        let kind: String = switch req.kind {
        case .permission: "permission"
        case .question: "question"
        case .secretFill, .secretReveal: "secret"
        }
        return NotificationRequestMetadata(id: req.id, kind: kind, quick: req.quick, command: req.command)
    }

    private static func activityRequest(from meta: NotificationRequestMetadata?, phase: String) -> NexActivityAttributes.Item.Request? {
        guard phase == "needs_you", let meta, !meta.id.isEmpty else { return nil }
        // Safety gate: never infer quick=true; pass true only when Core explicitly set it on a permission.
        let allowQuick: Bool? = NotificationActionPolicy.canQuickApprove(request: meta, stage: phase) ? true : nil
        return .init(id: meta.id, kind: meta.kind, quick: allowQuick, command: meta.command, hash: meta.hash)
    }

    var body: some View {
        Color.clear.frame(width: 0, height: 0)
            .onChange(of: appearance) { _, _ in RemoteNotifications.shared.appearanceChanged() }
            .onChange(of: input, initial: true) { _, next in
                guard AgentNotifier.shared.connectedWorkspace === workspace else { return }
                AgentActivity.shared.apply(scope: next.scope, foreground: next.foreground, state: next.state)
            }
    }
}

@MainActor
final class AgentActivity {
    static let shared = AgentActivity()
    typealias Card = Activity<NexActivityAttributes>
    typealias State = NexActivityAttributes.ContentState

    private var card: Card?
    private var activeScope: String?
    private var retiring = Set<String>()
    private var tokens: Task<Void, Never>?
    private var startTokens: Task<Void, Never>?
    private var incomingActivities: Task<Void, Never>?
    private var lifecycle: Task<Void, Never>?
    private var contents: Task<Void, Never>?
    private var update: Task<Void, Never>?
    private var localState: State?
    private var ending: Task<Void, Never>?
    private var endingState: State.Ending?
    private var suppressed = false

    func apply(scope: String?, foreground: Bool, state: State?) {
        guard let scope, ActivityAuthorizationInfo().areActivitiesEnabled else { stop(); return }
        if activeScope != scope {
            activeScope = scope
            observeRemoteStart(scope: scope)
        }
        if card?.attributes.scope != scope {
            detach()
            for existing in Card.activities where existing.activityState == .active || existing.activityState == .stale {
                guard !retiring.contains(existing.id) else { continue }
                if existing.attributes.scope == scope && card == nil { watch(existing) }
                else { Task { await endIfDetached(existing) } }
            }
        }
        guard let state else { return } // A reconnect is not an empty snapshot.
        let ongoing = state.working > 0 || state.waiting > 0
        if !ongoing { suppressed = false }
        if let card {
            // A scene-phase change can replay an old snapshot after APNs updated the card.
            let current = card.content.state
            let changed = localState != state
            localState = state
            guard update == nil else { return }
            let shouldUpdate = current == state ? card.activityState == .stale : changed
            guard shouldUpdate else {
                refreshEnding(for: card)
                return
            }
            cancelEnding()
            // Serialize local writes, coalescing changes while an update is in flight. If the
            // card advanced independently, don't overwrite the remote update with queued work.
            update = Task {
                var expected = current
                while !Task.isCancelled, self.card?.id == card.id, let next = self.localState,
                      card.content.state == expected {
                    nonisolated(unsafe) let target = card
                    await target.update(ActivityContent(state: next, staleDate: Date().addingTimeInterval(1800)))
                    if self.localState == next { break }
                    expected = next
                }
                guard !Task.isCancelled, self.card?.id == card.id else { return }
                self.update = nil
                self.refreshEnding(for: card)
            }
        } else if foreground && ongoing && !suppressed {
            // APNs updates an existing card. Never push-to-start for ordinary chat or passive reports.
            let attributes = NexActivityAttributes(scope: scope)
            let content = ActivityContent(state: state, staleDate: Date().addingTimeInterval(1800))
            if let created = try? Card.request(attributes: attributes, content: content, pushType: .token) {
                watch(created, localState: state)
            } else if let local = try? Card.request(attributes: attributes, content: content, pushType: nil) {
                watch(local, localState: state)
            }
        }
    }

    private func watch(_ activity: Card, localState: State? = nil) {
        card = activity
        self.localState = localState
        contents = Task {
            for await _ in activity.contentUpdates {
                guard !Task.isCancelled, self.card?.id == activity.id else { return }
                self.refreshEnding(for: activity)
            }
        }
        refreshEnding(for: activity)
        if let token = activity.pushToken { RemoteNotifications.shared.setActivityToken(token) }
        tokens = Task {
            for await token in activity.pushTokenUpdates {
                guard !Task.isCancelled, self.card?.id == activity.id else { return }
                RemoteNotifications.shared.setActivityToken(token)
            }
        }
        lifecycle = Task {
            for await state in activity.activityStateUpdates {
                guard !Task.isCancelled, self.card?.id == activity.id else { return }
                if state == .dismissed || state == .ended {
                    self.suppressed = state == .dismissed
                    self.detach()
                    return
                }
            }
        }
    }

    private func refreshEnding(for activity: Card) {
        guard update == nil else { return }
        guard let scheduled = activity.content.state.ending else { cancelEnding(); return }
        guard endingState != scheduled else { return }
        cancelEnding()
        endingState = scheduled
        ending = Task {
            try? await Task.sleep(for: scheduled.delay)
            guard !Task.isCancelled, self.card?.id == activity.id, self.endingState == scheduled,
                  self.update == nil else { return }
            self.ending = nil
            self.endingState = nil
            // The app may have slept through APNs updates. Never end new work, and give
            // a different unread report its own full grace period, even at the same count.
            guard activity.content.state.ending == scheduled else {
                self.refreshEnding(for: activity)
                return
            }
            self.detach()
            await self.endIfDetached(activity)
        }
    }

    private func cancelEnding() {
        ending?.cancel()
        ending = nil
        endingState = nil
    }

    private func detach() {
        tokens?.cancel()
        lifecycle?.cancel()
        contents?.cancel()
        update?.cancel()
        update = nil
        localState = nil
        cancelEnding()
        card = nil
        RemoteNotifications.shared.setActivityToken(nil)
    }

    private func endIfDetached(_ activity: Card) async {
        guard card?.id != activity.id, retiring.insert(activity.id).inserted else { return }
        nonisolated(unsafe) let target = activity
        await target.end(nil, dismissalPolicy: .immediate)
        retiring.remove(activity.id)
    }

    private func observeRemoteStart(scope: String) {
        startTokens?.cancel()
        incomingActivities?.cancel()
        if #available(iOS 17.2, *) {
            if let current = Card.pushToStartToken {
                RemoteNotifications.shared.setActivityStartToken(current)
            }
            startTokens = Task {
                for await token in Card.pushToStartTokenUpdates {
                    guard !Task.isCancelled, self.activeScope == scope else { return }
                    RemoteNotifications.shared.setActivityStartToken(token)
                }
            }
        }
        incomingActivities = Task {
            for await activity in Card.activityUpdates {
                guard !Task.isCancelled, self.activeScope == scope else { return }
                guard activity.activityState == .active || activity.activityState == .stale,
                      !self.retiring.contains(activity.id) else { continue }
                if activity.attributes.scope == scope {
                    if self.card == nil {
                        self.watch(activity)
                    } else if self.card?.id != activity.id {
                        Task { await self.endIfDetached(activity) }
                    }
                } else {
                    Task { await self.endIfDetached(activity) }
                }
            }
        }
    }

    struct OptimisticUpdate: Equatable, Sendable {
        let original: State
        let settled: State
    }

    /// Immediately updates the matching Live Activity item when a quick approve/deny starts,
    /// removing its buttons, moving it from `needs_you` to `working`, and decrementing `waiting`.
    /// Returns both states so a failed Core request can restore the original card cleanly.
    func applyOptimisticDecisionSettled(
        activity: Card,
        key: String,
        requestID: String,
        nowMs: Int = Int(Date().timeIntervalSince1970 * 1000)
    ) async -> OptimisticUpdate? {
        let previous = activity.content.state
        guard let next = Self.stateAfterSettlingDecision(
            previous,
            key: key,
            requestID: requestID,
            nowMs: nowMs
        ) else {
            return nil
        }
        await pushDirectUpdate(to: activity, state: next)
        return OptimisticUpdate(original: previous, settled: next)
    }

    /// Restores a previously captured Live Activity state when an action fails, only if
    /// the card has not already been superseded by a newer Core/local update.
    func restoreStateIfUnchanged(
        activity: Card,
        update: OptimisticUpdate
    ) async {
        guard activity.activityState == .active || activity.activityState == .stale else { return }
        guard activity.content.state == update.settled else { return }
        await pushDirectUpdate(to: activity, state: update.original)
    }

    private func pushDirectUpdate(to activity: Card, state: State) async {
        guard activity.activityState == .active || activity.activityState == .stale else { return }
        if card?.id == activity.id {
            update?.cancel()
            update = nil
            localState = state
            cancelEnding()
        }
        nonisolated(unsafe) let target = activity
        await target.update(ActivityContent(state: state, staleDate: Date().addingTimeInterval(1800)))
        if card?.id == activity.id {
            refreshEnding(for: activity)
        }
    }

    static func stateAfterSettlingDecision(
        _ state: State,
        key: String,
        requestID: String,
        nowMs: Int
    ) -> State? {
        guard var items = state.items,
              let index = items.firstIndex(where: { $0.key == key && $0.request?.id == requestID }) else {
            return nil
        }
        let target = items[index]
        guard target.phase == "needs_you" else { return nil }
        let updated = NexActivityAttributes.Item(
            key: target.key,
            phase: "working",
            title: target.title,
            preview: "",
            since: nowMs,
            source: target.source,
            botId: target.botId,
            team: target.team,
            request: nil
        )
        items[index] = updated
        // Re-order visible items by priority rank so any remaining waiting item surfaces first.
        items.sort { lhs, rhs in
            let lr = Self.phasePriorityRank(lhs.phase)
            let rr = Self.phasePriorityRank(rhs.phase)
            if lr != rr { return lr < rr }
            if lhs.since != rhs.since { return lhs.since > rhs.since }
            return lhs.key < rhs.key
        }
        var next = state
        next.waiting = max(0, state.waiting - 1)
        next.working = state.working + 1
        next.items = items
        if let first = items.first {
            next.key = first.key
            next.phase = first.phase
            next.source = first.source
            next.botId = first.botId
        } else {
            next.phase = next.waiting > 0 ? "needs_you" : "working"
        }
        return next
    }

    private static func phasePriorityRank(_ phase: String) -> Int {
        switch phase {
        case "error": 0
        case "needs_you": 10
        case "decide": 11
        case "asked": 15
        case "done": 20
        case "working": 30
        default: 40
        }
    }

    func stop() {
        suppressed = false
        activeScope = nil
        startTokens?.cancel()
        startTokens = nil
        incomingActivities?.cancel()
        incomingActivities = nil
        RemoteNotifications.shared.setActivityStartToken(nil)
        let existing = Card.activities
        detach()
        for old in existing { Task { await endIfDetached(old) } }
    }
}
