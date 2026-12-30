import SwiftUI
import NexClientKit

struct WaitingActions {
    let limit: CGFloat
    let inConversation: Bool
    let permission: PermissionContent?
    let later: () -> Void
    let open: () -> Void
    let busy: (Bool) -> Void
    let answered: () -> Void
    let guidanceFailed: (_ explicitlyUnknown: Bool) -> Void
}

/// The presented identity is independent of the queue head. A content change,
/// including a reissue with the same request ID, replaces the entire armed view.
struct WaitingOverlay: View {
    let agents: CliAgentsModel
    let workspace: WorkspaceStore
    let item: WaitingItem
    let items: [WaitingItem]
    var inConversation = false
    let close: () -> Void
    let next: (WaitingItem) -> Void
    let open: (Bool) -> Void
    @Environment(Navigation.self) private var nav
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var presented = false
    @State private var armed: WaitingItem?
    @State private var submitting: WaitingItem?
    @State private var completed: WaitingItem?
    @State private var remote: WaitingItem?
    @State private var discussed: WaitingItem?
    @State private var guidanceFailure: WaitingItem?
    @State private var uncertainDelivery: WaitingItem?
    @State private var syncing: WaitingItem?

    private var awaitingSnapshot: Bool { item.request != nil && !ready }
    private var pinned: Bool {
        if guidanceFailure == item { return true }
        guard uncertainDelivery == item, let request = item.request else { return false }
        if let original = agents.requests.records[request.key]?.first(where: { $0.view == request }) {
            return original.closed
        }
        return ready
    }

    private var ready: Bool { item.approval != nil ? workspace.connection == .connected : agents.waitingReady }
    private var live: Bool { items.contains(item) }
    private var busy: Bool { submitting == item }

    var body: some View {
        GeometryReader { proxy in
            ZStack(alignment: .bottom) {
                Button(action: close) {
                    Theme.shadowInk.opacity(0.34).ignoresSafeArea().contentShape(Rectangle())
                }
                .buttonStyle(.plain).keyboardShortcut(.cancelAction).accessibilityLabel("关闭")
                PhoneWaitingCard(name: item.name(agents, workspace), metadata: item.metadata(agents, workspace),
                                 remaining: items.filter { $0.id != item.id }.count, dismiss: close) {
                    item.avatar(workspace, size: 34)
                } content: {
                    if pinned {
                        WaitingGuidanceFailure { open(false) }
                    } else if !ready || live || busy {
                        VStack(alignment: .leading, spacing: 0) {
                            if awaitingSnapshot && syncing == item {
                                HStack {
                                    Text("正在同步…").foregroundStyle(Theme.muted)
                                    Button("重试") { agents.retryWaitingSnapshot() }.frame(minWidth: 44, minHeight: 44)
                                }
                                .font(Theme.font(14))
                            }
                            card(limit: proxy.size.height * 0.4)
                                .allowsHitTesting(armed == item && ready && live && !busy)
                                .disabled(armed != item || !ready || !live || busy)
                        }
                    } else {
                        WaitingHeading(title: result)
                    }
                }
                .contentShape(Rectangle())
                .onTapGesture { }
                .id(item)
                .task(id: item) {
                    armed = nil
                    try? await Task.sleep(for: .milliseconds(500))
                    if !Task.isCancelled { armed = item }
                }
                .offset(y: presented || reduceMotion ? 0 : proxy.size.height)
                .opacity(presented ? 1 : 0)
            }
        }
        .task(id: awaitingSnapshot ? item : nil) {
            syncing = nil
            guard awaitingSnapshot else { return }
            do { try await Task.sleep(for: .seconds(3)) } catch { return }
            if !Task.isCancelled { syncing = item }
        }
        .onChange(of: pinned) { _, pinned in
            if pinned { guidanceFailure = item }
        }
        .task(id: busy || pinned ? nil : item) {
            guard !busy, !pinned, let expiry = item.request?.expiresAt ?? item.approval?.row.int("expires_at") else { return }
            while expiry > PhoneWaitingInbox.now {
                do { try await Task.sleep(for: .milliseconds(min(60_000, max(1, expiry - PhoneWaitingInbox.now)))) }
                catch { return }
            }
            guard !Task.isCancelled, !busy, !pinned else { return }
            close()
        }
        .onAppear {
            withAnimation(.easeOut(duration: reduceMotion ? 0.2 : 0.32)) { presented = true }
        }
        .accessibilityElement(children: .contain)
        .accessibilityAddTraits(.isModal)
        // Resolve against the latest snapshot, including arrivals while HTTP or
        // the remote-result delay was in flight. Ignore obsolete completions.
        .onChange(of: completed) { _, finished in
            guard finished == item else { return }
            completed = nil
            nav.inbox.didAnswer(item)
            advance()
        }
        .onChange(of: remote) { _, finished in
            guard finished == item, ready, !live, !pinned else { return }
            remote = nil
            advance()
        }
        .onChange(of: discussed) { _, finished in
            guard finished == item else { return }
            discussed = nil
            open(true)
        }
        .task(id: ready && !live && !busy && !pinned ? item : nil) {
            guard ready && !live && !busy && !pinned else { return }
            try? await Task.sleep(for: .seconds(1))
            if !Task.isCancelled { remote = item }
        }
    }

    private var result: String {
        if let decision = item.board.decision, case .conflict(let message) = workspace.collaborations.submissions[decision.key] {
            return message
        }
        if let request = item.request,
           let record = agents.cards(request.key).first(where: { $0.view == request }) {
            let state = agents.cardState(record)
            if state != .pending { return state.text }
        }
        return "已处理"
    }

    private func advance() {
        if let following = WaitingQueue.next(after: item, in: items) { next(following) }
        else { close() }
    }

    @ViewBuilder private func card(limit: CGFloat) -> some View {
        let permission = item.request.flatMap { $0.kind == .permission ? nav.inbox.cache.content($0) : nil }
        let actions = WaitingActions(limit: limit, inConversation: inConversation, permission: permission, later: {
            nav.inbox.deferItem(item)
            advance()
        }, open: { open(false) }, busy: { active in
            if active { submitting = item; uncertainDelivery = nil }
            else if submitting == item { submitting = nil }
        }, answered: { completed = item }, guidanceFailed: { explicitlyUnknown in
            if explicitlyUnknown { guidanceFailure = item }
            else { uncertainDelivery = item }
        })
        if let decision = item.board.decision {
            CollaborationDecision(question: decision, workspace: workspace, busy: actions.busy, answered: actions.answered)
                .id(decision.key)
            WaitingLinks {
                Button("稍后", action: actions.later)
                Button(item.dispatchSource(workspace) == nil ? "打开会话" : "打开对话", action: actions.open)
            }
        } else if let request = item.request {
            AgentRequestCard(model: agents, record: CliRequestRecord(view: request), isModal: true,
                             onDiscuss: { discussed = item }, phone: actions)
        } else if let approval = item.approval {
            ApprovalCard(approval: approval, phone: actions, plan: workspace.state?.plan(for: approval)) { decision in
                guard workspace.connection == .connected, workspace.approvals.contains(approval),
                      (approval.row.int("expires_at") ?? Int.max) > PhoneWaitingInbox.now else { return }
                let targetApproval = approval
                let store = workspace
                Task { try? await store.decide(targetApproval, decision: decision) }
                if decision == .discuss { discussed = item }
                else { completed = item }
            }
        }
    }
}

/// Keep the same card mounted across socket updates, including remote completion.
struct ConversationWaitingOverlay: View {
    let agents: CliAgentsModel
    let workspace: WorkspaceStore
    let candidates: [WaitingItem]
    var preferredID: String?
    let minimize: (WaitingItem, Bool) -> Void
    @State private var selected: WaitingItem?
    private struct Selection: Equatable {
        let items: [WaitingItem]
        let opening: WaitingItem?
    }
    @Environment(Navigation.self) private var nav
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let items = candidates.filter { !nav.inbox.isDeferred($0) }
        ZStack {
            if let current = selected, nav.inbox.current == nil {
                WaitingOverlay(agents: agents, workspace: workspace, item: current, items: items, inConversation: true, close: {
                    selected = nil
                    minimize(current, false)
                }, next: { selected = $0 }, open: { discuss in
                    selected = nil
                    minimize(current, discuss)
                })
            }
        }
        .animation(reduceMotion ? nil : .easeOut(duration: 0.28), value: selected != nil)
        .onChange(of: Selection(items: items, opening: nav.inbox.opening), initial: true) { _, change in
            let values = change.items
            if let target = change.opening, values.contains(target) {
                nav.inbox.opening = nil
                if target.request?.kind == .permission, target.request?.permissionContent.incomplete == true {
                    selected = target
                } else {
                    selected = nil
                    minimize(target, false)
                }
            } else if let selected {
                if let updated = values.first(where: { $0.id == selected.id }) { self.selected = updated }
            } else {
                selected = values.first { $0.request?.id == preferredID } ?? values.first
            }
        }
    }
}
