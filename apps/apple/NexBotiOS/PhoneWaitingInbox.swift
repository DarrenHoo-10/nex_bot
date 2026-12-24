import NexClientKit
import SwiftUI

/// Owned by the account navigation. Only the bar, visible rows and presenter observe it.
@MainActor @Observable
final class PhoneWaitingInbox {
    var current: WaitingItem?
    var opening: WaitingItem?
    var first: WaitingItem?
    var items: [WaitingItem] = []
    var later: [WaitingItem] = []
    var snoozed: [String: CliBoardWaitingSnooze.Entry] = [:]
    var scope: String?
    var keyboard = false
    var agentCovered = false
    var notification: WaitingNotification?
    var waitForSnapshot = false
    var focus: String?
    @ObservationIgnored var boardOpen: ((CliSessionKey) -> Void)?

    static var now: Int { Int(Date().timeIntervalSince1970 * 1000) }

    func reload(_ nextScope: String?) {
        if scope != nextScope {
            current = nil
            first = nil
            opening = nil
            boardOpen = nil
            scope = nextScope
        }
        snoozed = CliBoardWaitingSnooze.load(scope: scope, now: Self.now)
    }

    func isDeferred(_ item: WaitingItem) -> Bool {
        CliBoardWaitingSnooze.isSnoozed(item.board, in: snoozed, now: Self.now)
    }

    func deferItem(_ item: WaitingItem) {
        snoozed = CliBoardWaitingSnooze.snooze(item.board, in: snoozed, now: Self.now)
        CliBoardWaitingSnooze.save(snoozed, scope: scope, now: Self.now)
    }

    func restore(_ id: String) {
        snoozed.removeValue(forKey: id)
        CliBoardWaitingSnooze.save(snoozed, scope: scope, now: Self.now)
    }

    func show(_ item: WaitingItem, nav: Navigation, fromBoard: ((CliSessionKey) -> Void)? = nil) {
        guard items.contains(item) else { return }
        boardOpen = fromBoard
        focus = fromBoard == nil ? "bar" : item.id
        if item.approval != nil || (item.request != nil && !item.board.isSecretRequest) {
            current = item
        } else {
            open(item, nav: nav)
        }
    }

    func open(_ item: WaitingItem, nav: Navigation, discuss: Bool = false) {
        opening = !discuss && current == item ? item : nil
        current = nil
        if let approval = item.approval {
            let botID = approval.isExternalGroup ? approval.rootBotID : approval.botID
            nav.selectTab(.bot, target: botID)
            if approval.isExternalGroup, let topic = approval.rootConversationID {
                nav.openTopic(botID: botID, topicID: topic)
            } else if discuss {
                nav.composerFocusBotID = botID
            }
        } else if let boardOpen {
            boardOpen(item.board.sessionKey)
        } else {
            nav.selectTab(.agent, target: item.board.sessionKey)
        }
        boardOpen = nil
    }
}

extension WaitingItem {
    @MainActor func name(_ agents: CliAgentsModel, _ workspace: WorkspaceStore) -> String {
        if let approval { return workspace.bot(approval.botID)?.name ?? "助手" }
        if let session = agents.displaySession(for: board.sessionKey) { return agents.displayTitle(for: session) }
        return request?.mobileTitle ?? agents.attention(for: board.sessionKey)?.mobileTitle ?? "Agent 会话"
    }

    @MainActor func metadata(_ agents: CliAgentsModel) -> String {
        if approval != nil { return "助手" }
        guard let session = agents.displaySession(for: board.sessionKey) else { return request?.mobileSubtitle ?? "" }
        let project = session.cwd.split(whereSeparator: { $0 == "/" || $0 == "\\" }).last.map(String.init)
        return [project, agents.device(session.deviceId)?.name].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
    }

    @MainActor @ViewBuilder func avatar(_ workspace: WorkspaceStore, size: CGFloat) -> some View {
        if let approval, let bot = workspace.bot(approval.botID) {
            workspace.avatar(of: bot, size: size, animated: false)
        } else {
            PlushTabIcon(agent: approval == nil, size: size)
        }
    }
}

struct WaitingBarHost: View {
    let agents: CliAgentsModel
    let workspace: WorkspaceStore
    let nav: Navigation
    let tab: Navigation.RootTab
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @AccessibilityFocusState private var focused: Bool
    @FocusState private var keyboardFocus: Bool

    var body: some View {
        let inbox = nav.inbox
        let visible = nav.rootTab == tab && nav.path.isEmpty && nav.groupTarget == nil
            && inbox.current == nil && !inbox.keyboard && (tab != .agent || !inbox.agentCovered)
        let item = visible ? inbox.first : nil
        VStack(spacing: 0) {
            if let item {
                PhoneWaitingBar(name: item.name(agents, workspace), line: item.line, count: inbox.items.count) {
                    item.avatar(workspace, size: 38)
                } open: {
                    inbox.show(item, nav: nav)
                }
                .focused($keyboardFocus)
                .accessibilityFocused($focused)
                .transition(.asymmetric(insertion: reduceMotion ? .opacity : .offset(y: 24).combined(with: .opacity),
                                         removal: .opacity))
            }
        }
        .animation(.easeOut(duration: item == nil ? 0.20 : 0.28), value: item != nil)
        .onChange(of: inbox.current == nil) { _, closed in
            if closed && inbox.focus == "bar" && item != nil {
                focused = true
                keyboardFocus = true
            }
        }
    }
}

/// A single subscription to existing live data. Expiry sleeps until the next deadline.
struct PhoneWaitingHost: View {
    let nav: Navigation
    let agents: CliAgentsModel
    let workspace: WorkspaceStore
    @Environment(\.scenePhase) private var phase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var wake = 0
    private var inbox: PhoneWaitingInbox { nav.inbox }

    var body: some View {
        let now = max(wake, PhoneWaitingInbox.now)
        let queue = WaitingQueue(requests: agents.requests, attention: agents.attention,
                                 approvals: workspace.approvals, snoozed: inbox.snoozed, now: now)
        let expiry = (queue.items.compactMap { $0.request?.expiresAt ?? $0.approval?.row.int("expires_at") }
                      + inbox.snoozed.values.map(\.until)).filter { $0 > now }.min()
        ZStack {
            if let current = inbox.current {
                WaitingOverlay(agents: agents, workspace: workspace, item: current, items: queue.items,
                               close: { inbox.current = nil; inbox.boardOpen = nil },
                               next: { inbox.show($0, nav: nav, fromBoard: inbox.boardOpen) },
                               open: { inbox.open(current, nav: nav, discuss: $0) })
            }
        }
        .animation(reduceMotion ? nil : .easeOut(duration: 0.28), value: inbox.current != nil)
        .onChange(of: workspace.sync?.coreId, initial: true) { _, scope in inbox.reload(scope) }
        .onChange(of: phase) { _, value in
            if value == .active { wake = PhoneWaitingInbox.now; inbox.reload(workspace.sync?.coreId) }
        }
        .onChange(of: queue, initial: true) { _, next in
            if inbox.items != next.items { inbox.items = next.items }
            if inbox.later != next.later { inbox.later = next.later }
            if let opening = inbox.opening, !next.items.contains(opening) { inbox.opening = nil }
            let first = next.first(keeping: inbox.first?.id)
            if first != inbox.first { inbox.first = first }
            if let current = inbox.current, let updated = next.items.first(where: { $0.id == current.id }), current != updated {
                inbox.current = updated
            }
            resolveNotification()
        }
        .task(id: expiry) {
            guard let expiry else { return }
            try? await Task.sleep(for: .milliseconds(max(1, expiry - PhoneWaitingInbox.now)))
            if !Task.isCancelled {
                wake = PhoneWaitingInbox.now
                inbox.snoozed = CliBoardWaitingSnooze.prune(inbox.snoozed, now: wake)
            }
        }
        .task(id: inbox.notification) {
            guard let target = inbox.notification else { return }
            resolveNotification()
            guard inbox.notification == target else { return }
            try? await Task.sleep(for: .seconds(5))
            guard !Task.isCancelled, inbox.notification == target else { return }
            inbox.notification = nil
            if let key = target.key { nav.selectTab(.agent, target: key) }
            else if let id = target.botID { nav.selectTab(.bot, target: id) }
        }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillShowNotification)) { _ in inbox.keyboard = true }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillHideNotification)) { _ in inbox.keyboard = false }
    }

    private func resolveNotification() {
        guard let target = inbox.notification else { return }
        guard let match = target.match(in: inbox.items) else {
            guard !inbox.waitForSnapshot else { return }
            if let key = target.key, agents.loaded && agents.connected {
                inbox.notification = nil
                nav.selectTab(.agent, target: key)
            } else if let id = target.botID, workspace.state != nil && workspace.connection == .connected {
                inbox.notification = nil
                nav.selectTab(.bot, target: id)
            }
            return
        }
        inbox.notification = nil
        inbox.show(match, nav: nav)
    }
}
