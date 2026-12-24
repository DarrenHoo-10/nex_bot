import SwiftUI
import NexClientKit

struct WaitingActions {
    let limit: CGFloat
    let later: () -> Void
    let open: () -> Void
    let busy: (Bool) -> Void
    let answered: () -> Void
}

/// The presented identity is independent of the queue head. A content change,
/// including a reissue with the same request ID, replaces the entire armed view.
struct WaitingOverlay: View {
    let agents: CliAgentsModel
    let workspace: WorkspaceStore
    let item: WaitingItem
    let items: [WaitingItem]
    let close: () -> Void
    let next: (WaitingItem) -> Void
    let open: (Bool) -> Void
    @Environment(Navigation.self) private var nav
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var presented = false
    @State private var armed: WaitingItem?
    @State private var submitting: WaitingItem?
    @State private var completed: WaitingItem?
    @State private var discussed: WaitingItem?

    private var live: Bool { items.contains(item) }
    private var busy: Bool { submitting == item }

    var body: some View {
        GeometryReader { proxy in
            ZStack(alignment: .bottom) {
                Button(action: close) {
                    Theme.shadowInk.opacity(0.34).ignoresSafeArea().contentShape(Rectangle())
                }
                .buttonStyle(.plain).keyboardShortcut(.cancelAction).accessibilityLabel("关闭")
                PhoneWaitingCard(name: item.name(agents, workspace), metadata: item.metadata(agents),
                                 remaining: items.filter { $0.id != item.id }.count, dismiss: close) {
                    item.avatar(workspace, size: 34)
                } content: {
                    if live || busy {
                        card(limit: proxy.size.height * 0.4)
                            .allowsHitTesting(armed == item && live && !busy)
                            .disabled(armed != item || !live || busy)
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
            advance()
        }
        .onChange(of: discussed) { _, finished in
            guard finished == item else { return }
            discussed = nil
            open(true)
        }
        .task(id: !live && !busy ? item : nil) {
            guard !live && !busy else { return }
            try? await Task.sleep(for: .seconds(1))
            if !Task.isCancelled { completed = item }
        }
    }

    private var result: String {
        if let request = item.request,
           let record = agents.cards(request.key).first(where: { $0.view == request }) {
            let state = agents.cardState(record)
            if state != .pending { return state.text }
        }
        return "已处理"
    }

    private func advance() {
        if let following = items.first(where: { $0.id != item.id }) { next(following) }
        else { close() }
    }

    @ViewBuilder private func card(limit: CGFloat) -> some View {
        let actions = WaitingActions(limit: limit, later: {
            nav.inbox.deferItem(item)
            advance()
        }, open: { open(false) }, busy: { active in
            if active { submitting = item }
            else if submitting == item { submitting = nil }
        }, answered: { completed = item })
        if let request = item.request {
            AgentRequestCard(model: agents, record: CliRequestRecord(view: request), isModal: true,
                             onDiscuss: { discussed = item }, phone: actions)
        } else if let approval = item.approval {
            ApprovalCard(approval: approval, phone: actions) { decision in
                guard workspace.approvals.contains(approval),
                      (approval.row.int("expires_at") ?? Int.max) > PhoneWaitingInbox.now else { return }
                try await workspace.decide(approval, decision: decision)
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
    let minimize: (Bool) -> Void
    @State private var selected: WaitingItem?
    @Environment(Navigation.self) private var nav
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let items = candidates.filter { !nav.inbox.isDeferred($0) }
        ZStack {
            if let current = selected, nav.inbox.current == nil {
                WaitingOverlay(agents: agents, workspace: workspace, item: current, items: items, close: {
                    selected = nil
                    minimize(false)
                }, next: { selected = $0 }, open: { discuss in
                    selected = nil
                    minimize(discuss)
                })
            }
        }
        .animation(reduceMotion ? nil : .easeOut(duration: 0.28), value: selected != nil)
        .onChange(of: items, initial: true) { _, values in
            if let target = nav.inbox.opening, values.contains(target) {
                nav.inbox.opening = nil
                selected = nil
                minimize(false)
            } else if let selected {
                if let updated = values.first(where: { $0.id == selected.id }) { self.selected = updated }
            } else {
                selected = values.first
            }
        }
    }
}
