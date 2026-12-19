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

    private struct Candidate {
        let key: String
        let phase: String
        let rank: Int
        let title: String
        let preview: String
        let since: Int
        let source: String
        let botId: String?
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
                        botId: item.botId
                    ))
                }
            }

            // 2. Agent main sessions, only when the user opted into main-session notifications.
            let cliEnabled = agents.notificationsOn
            let agentSnapshot = cliEnabled ? agents.attention : nil
            if let snapshot = agentSnapshot {
                for item in snapshot.byKey.values where item.dispatch == nil && agents.mobileRoot(item.key) != nil {
                    guard [.error, .needsYou, .asked, .working, .done].contains(item.phase) else { continue }
                    candidates.append(.init(
                        key: item.key,
                        phase: item.phase.rawValue,
                        rank: item.rank,
                        title: item.mobileTitle ?? "Agent 会话",
                        preview: item.phase == .working ? "" : (item.mobilePreview ?? ""),
                        since: item.since,
                        source: "agent",
                        botId: nil
                    ))
                }
            }

            let cliSummary = workspaceState?.cliAgents
            let cliBusyInState = (cliSummary?.running ?? 0) + (cliSummary?.waiting ?? 0) + (cliSummary?.needsYou ?? 0) > 0
            let agentReady = !cliEnabled || agentSnapshot != nil || (botReady && !cliBusyInState)

            if (botReady && (agentReady || !candidates.isEmpty)) || agentSnapshot != nil {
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
                            botId: item.botId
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
                state = summary
            }
        }
        return Input(scope: scope, foreground: phase == .active, state: state)
    }

    var body: some View {
        Color.clear.frame(width: 0, height: 0)
            .onChange(of: input, initial: true) { _, next in
                AgentActivity.shared.apply(scope: next.scope, foreground: next.foreground, state: next.state)
            }
    }
}

@MainActor
final class AgentActivity {
    static let shared = AgentActivity()
    typealias Card = Activity<NexActivityAttributes>
    typealias State = NexActivityAttributes.ContentState

    private enum EndingMode: Equatable {
        case empty
        case unread
    }

    private var card: Card?
    private var tokens: Task<Void, Never>?
    private var lifecycle: Task<Void, Never>?
    private var ending: Task<Void, Never>?
    private var endingMode: EndingMode?
    private var endingState: State?
    private var suppressed = false

    func apply(scope: String?, foreground: Bool, state: State?) {
        guard let scope, ActivityAuthorizationInfo().areActivitiesEnabled else { stop(); return }
        if card?.attributes.scope != scope {
            detach()
            for existing in Card.activities where existing.activityState == .active || existing.activityState == .stale {
                if existing.attributes.scope == scope && card == nil { watch(existing) }
                else { Task { await existing.end(nil, dismissalPolicy: .immediate) } }
            }
        }
        guard let state else { return } // A reconnect is not an empty snapshot.
        let ongoing = state.working + state.waiting > 0
        if ongoing {
            cancelEnding()
        } else {
            suppressed = false
        }
        let content = ActivityContent(state: state, staleDate: Date().addingTimeInterval(1800))
        if let card {
            if card.content.state != state || card.activityState == .stale {
                Task { await card.update(content) }
            }
            if !ongoing {
                let mode: EndingMode = state.unread > 0 ? .unread : .empty
                let shouldReset = ending == nil || endingMode != mode || (mode == .unread && endingState != state)
                if shouldReset {
                    cancelEnding()
                    endingMode = mode
                    endingState = state
                    let delaySeconds = mode == .unread ? 180 : 60
                    ending = Task {
                        // Keep completed reports visible briefly, or let Core's read grace settle when empty.
                        try? await Task.sleep(for: .seconds(delaySeconds))
                        guard !Task.isCancelled, self.card?.id == card.id else { return }
                        self.stop()
                    }
                }
            }
        } else if foreground && ongoing && !suppressed {
            // APNs updates an existing card. Never push-to-start for ordinary chat or passive reports.
            let attributes = NexActivityAttributes(scope: scope)
            if let created = try? Card.request(attributes: attributes, content: content, pushType: .token) {
                watch(created)
            } else if let local = try? Card.request(attributes: attributes, content: content, pushType: nil) {
                watch(local)
            }
        }
    }

    private func watch(_ activity: Card) {
        card = activity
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

    private func cancelEnding() {
        ending?.cancel()
        ending = nil
        endingMode = nil
        endingState = nil
    }

    private func detach() {
        tokens?.cancel()
        lifecycle?.cancel()
        cancelEnding()
        card = nil
        RemoteNotifications.shared.setActivityToken(nil)
    }

    func stop() {
        suppressed = false
        let existing = Card.activities
        detach()
        for old in existing { Task { await old.end(nil, dismissalPolicy: .immediate) } }
    }
}
