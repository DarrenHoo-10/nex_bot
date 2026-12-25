import NexClientKit
import SwiftUI

/// Owned by the account navigation. Only the bar, visible rows and presenter observe it.
@MainActor @Observable
final class PhoneWaitingInbox {
    var current: WaitingItem?
    var opening: WaitingItem?
    var first: WaitingItem?
    var items: [WaitingItem] = [] {
        didSet {
            let next = Dictionary(grouping: items) { item in
                if let approval = item.approval { return "bot:" + approval.botID }
                return "agent:" + item.board.sessionKey
            }
            for (key, row) in rows { row.update(next[key]?.first?.line) }
            byOwner = next
        }
    }
    @ObservationIgnored private var byOwner: [String: [WaitingItem]] = [:]
    @ObservationIgnored private var rows: [String: Row] = [:]
    @ObservationIgnored let cache = WaitingRequestCache()

    @Observable fileprivate final class Row {
        var line: String?
        init(_ line: String?) { self.line = line }
        func update(_ next: String?) { if next != line { line = next } }
    }

    func line(for owner: String) -> String? {
        if let row = rows[owner] { return row.line }
        let row = Row(byOwner[owner]?.first?.line)
        rows[owner] = row
        return row.line
    }
    var later: [WaitingItem] = []
    var snoozed: [String: CliBoardWaitingSnooze.Entry] = [:]
    var scope: String?
    var keyboard = false
    var agentCovered = false
    var notification: WaitingNotification?
    enum Feedback { case deferred, done }
    var feedback: Feedback?
    var workspaceScope: String?
    var focus: String?
    @ObservationIgnored var boardOpen: ((CliSessionKey) -> Void)?

    static var now: Int { Int(Date().timeIntervalSince1970 * 1000) }

    func reload(_ nextScope: String?, workspace nextWorkspace: String?) {
        if workspaceScope != nextWorkspace || (nextScope != nil && scope != nextScope) {
            if workspaceScope != nil && (workspaceScope != nextWorkspace || scope != nil) {
                notification = nil
            }
            workspaceScope = nextWorkspace
            cache.clear()
            items = []
            rows.removeAll()
            later = []
            feedback = nil
            focus = nil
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
        if items.allSatisfy({ $0.id == item.id }) { feedback = .deferred }
        snoozed = CliBoardWaitingSnooze.snooze(item.board, in: snoozed, now: Self.now)
        CliBoardWaitingSnooze.save(snoozed, scope: scope, now: Self.now)
    }

    func didAnswer(_ item: WaitingItem) {
        if items.allSatisfy({ $0.id == item.id }) && later.isEmpty { feedback = .done }
    }

    func restoreAll() {
        feedback = nil
        for item in later { snoozed.removeValue(forKey: item.id) }
        CliBoardWaitingSnooze.save(snoozed, scope: scope, now: Self.now)
    }

    func restore(_ id: String) {
        snoozed.removeValue(forKey: id)
        CliBoardWaitingSnooze.save(snoozed, scope: scope, now: Self.now)
    }

    func showPermission(key: CliSessionKey, id: String, nav: Navigation, fallback: (CliSessionKey) -> Void) {
        if let deferred = later.first(where: { $0.request?.key == key && $0.request?.id == id && $0.request?.kind == .permission }) {
            restore(deferred.id)
            current = deferred
            boardOpen = nil
            return
        }
        guard let item = items.first(where: { $0.request?.key == key && $0.request?.id == id && $0.request?.kind == .permission }) else {
            fallback(key)
            return
        }
        show(item, nav: nav)
    }

    func show(_ item: WaitingItem, nav: Navigation, fromBoard: ((CliSessionKey) -> Void)? = nil) {
        guard items.contains(item) else { return }
        boardOpen = fromBoard
        focus = fromBoard == nil ? "bar" : item.id
        if item.canHandleInline {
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
        } else if nav.openWaitingDispatch(item) {
            opening = nil
        } else if let boardOpen {
            boardOpen(item.board.sessionKey)
        } else {
            nav.selectTab(.agent, target: item.board.sessionKey)
        }
        boardOpen = nil
    }
}

extension WaitingItem {
    @MainActor func dispatchSource(_ workspace: WorkspaceStore) -> (bot: Bot, title: String, id: String)? {
        guard board.kind == .decide, let id = board.dispatchId else { return nil }
        let work = workspace.collaborations.byID[id]
        guard let botID = dispatchBotID ?? work?.botId, let bot = workspace.bot(botID) else { return nil }
        return (bot, dispatchTitle ?? work?.title ?? "", id)
    }

    @MainActor func name(_ agents: CliAgentsModel, _ workspace: WorkspaceStore) -> String {
        if let source = dispatchSource(workspace) { return source.bot.name }
        if let approval { return workspace.bot(approval.botID)?.name ?? "助手" }
        if let session = agents.displaySession(for: board.sessionKey) { return agents.displayTitle(for: session) }
        return request?.mobileTitle ?? agents.attention(for: board.sessionKey)?.mobileTitle ?? "Agent 会话"
    }

    @MainActor func metadata(_ agents: CliAgentsModel, _ workspace: WorkspaceStore) -> String {
        if let source = dispatchSource(workspace) { return source.title }
        if approval != nil { return "助手" }
        guard let session = agents.displaySession(for: board.sessionKey) else { return request?.mobileSubtitle ?? "" }
        let project = session.cwd.split(whereSeparator: { $0 == "/" || $0 == "\\" }).last.map(String.init)
        return [project, agents.device(session.deviceId)?.name].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
    }

    @MainActor @ViewBuilder func avatar(_ workspace: WorkspaceStore, size: CGFloat) -> some View {
        if let bot = dispatchSource(workspace)?.bot ?? approval.flatMap({ workspace.bot($0.botID) }) {
            workspace.avatar(of: bot, size: size, animated: false)
        } else {
            PlushTabIcon(agent: approval == nil, size: size)
        }
    }
}

/// Bound to live requests, including snoozed ones. A same-ID change of
/// payload invalidates the cached preview even when its timestamp is reused.
@MainActor final class WaitingRequestCache {
    private struct Key: Hashable {
        let id: String
        let issued: Int
        init(_ request: CliRequest) { id = request.id; issued = request.createdAt }
    }
    private var items: [Key: WaitingItem] = [:]
    private var permissions: [Key: PermissionContent] = [:]

    func item(_ request: CliRequest) -> WaitingItem {
        let key = Key(request)
        if let value = items[key], value.request == request { return value }
        let value = WaitingItem(request)
        items[key] = value
        permissions[key] = nil
        return value
    }

    func content(_ request: CliRequest) -> PermissionContent {
        let key = Key(request)
        _ = item(request)
        if let value = permissions[key] { return value }
        let value = request.permissionContent
        permissions[key] = value
        return value
    }

    func keep(_ active: [WaitingItem]) {
        let keys = Set(active.compactMap { $0.request.map(Key.init) })
        items = items.filter { keys.contains($0.key) }
        permissions = permissions.filter { keys.contains($0.key) }
    }

    func clear() { items.removeAll(); permissions.removeAll() }
}

struct WaitingBarHost: View {
    let agents: CliAgentsModel
    let workspace: WorkspaceStore
    let nav: Navigation
    let tab: Navigation.RootTab
    let unread: Int
    let covered: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @AccessibilityFocusState private var focused: Bool
    @FocusState private var keyboardFocus: Bool

    var body: some View {
        let inbox = nav.inbox
        let visible = !covered && nav.rootTab == tab && nav.path.isEmpty && nav.groupTarget == nil
            && inbox.current == nil && !inbox.keyboard && (tab != .agent || !inbox.agentCovered)
        let item = visible ? inbox.first : nil
        VStack(spacing: 0) {
            if let item {
                let title = item.dispatchSource(workspace)?.title ?? ""
                PhoneWaitingBar(name: item.name(agents, workspace), line: title.isEmpty ? item.line : title, count: inbox.items.count) {
                    item.avatar(workspace, size: 38)
                } open: {
                    inbox.show(item, nav: nav)
                }
                .focused($keyboardFocus)
                .accessibilityFocused($focused)
                .transition(.asymmetric(insertion: reduceMotion ? .opacity : .offset(y: 24).combined(with: .opacity),
                                         removal: .opacity))
            } else if visible, let feedback = inbox.feedback {
                WaitingFeedback(done: feedback == .done, count: inbox.later.count, restore: inbox.restoreAll)
                    .transition(.opacity)
            }
            PhoneListSwitch(agent: tab == .agent, unread: unread,
                            waiting: item == nil && tab != .agent ? (inbox.items + inbox.later).filter { $0.approval == nil }.count : 0) { agent in
                if agent != (tab == .agent) { nav.selectTab(agent ? .agent : .bot) }
            }
            .chatFeedback(.selection, trigger: tab)
            .padding(.horizontal, 16).padding(.top, 10)
        }
        .animation(.easeOut(duration: 0.2), value: inbox.feedback)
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
    @Environment(\.accessibilityVoiceOverEnabled) private var voiceOver
    @State private var wake = 0

    private struct Snapshot: Equatable {
        let workspace: String?
        let core: String?
        let scoped: Bool
        let notification: WaitingNotification?
        let agentsReady: Bool
        let botsReady: Bool
        let freshNotification: CliRequest?
        let queue: WaitingQueue
    }

    // Use the last scoped items while the socket is down. In particular,
    // CliAgentsModel clears attention as soon as the link stops being open.
    private func snapshot(now: Int) -> Snapshot {
        let scope = workspace.agentWorkspaceScope
        let core = workspace.sync?.coreId ?? (scope == inbox.workspaceScope ? inbox.scope : nil)
        let sameScope = scope == inbox.workspaceScope && core == inbox.scope
        let previous = sameScope ? inbox.items + inbox.later : []
        let agentsReady = agents.waitingReady
        let botsReady = workspace.state != nil
        var live = agentsReady && sameScope
            ? WaitingQueue.agentItems(sessions: agents.sessions, workbench: agents.workbenchMeta,
                                      deleted: agents.deletedKeys, requests: agents.requests,
                                      attention: agents.attention, now: now, makeItem: inbox.cache.item)
            : previous.filter { $0.approval == nil }
        var fresh: CliRequest?
        if !agentsReady && sameScope, let target = inbox.notification,
           let key = target.key, let id = target.requestID,
           let request = agents.freshWaitingRequest(key: key, id: id, now: now) {
            fresh = request
            live.removeAll { $0.request?.id == id }
            live.append(inbox.cache.item(request))
        }
        let approvals = botsReady && sameScope ? workspace.approvals : previous.compactMap(\.approval)
        return Snapshot(workspace: scope, core: core, scoped: sameScope, notification: inbox.notification,
                        agentsReady: agentsReady, botsReady: botsReady, freshNotification: fresh,
                        queue: WaitingQueue(agents: live, approvals: approvals, snoozed: inbox.snoozed, now: now))
    }
    private var inbox: PhoneWaitingInbox { nav.inbox }

    var body: some View {
        let now = max(wake, PhoneWaitingInbox.now)
        let state = snapshot(now: now)
        let queue = state.queue
        let expiry = ((queue.items + queue.later).compactMap { $0.request?.expiresAt ?? $0.approval?.row.int("expires_at") }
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
        .onChange(of: phase, initial: true) { _, value in
            agents.setWaitingBackground(value == .background)
            if value == .background { inbox.feedback = nil }
            if value == .active {
                wake = PhoneWaitingInbox.now
                inbox.reload(state.core, workspace: state.workspace)
            }
        }
        .onChange(of: state, initial: true) { _, value in
            if !value.scoped {
                inbox.reload(value.core, workspace: value.workspace)
                return
            }
            let next = value.queue
            inbox.cache.keep(next.items + next.later)
            if !next.items.isEmpty || (inbox.feedback == .deferred && next.later.isEmpty) {
                inbox.feedback = nil
            }
            if inbox.items != next.items { inbox.items = next.items }
            if inbox.later != next.later { inbox.later = next.later }
            if let opening = inbox.opening, !next.items.contains(opening) { inbox.opening = nil }
            let first = next.first(keeping: inbox.first?.id)
            if first != inbox.first { inbox.first = first }
            if let current = inbox.current, let updated = next.items.first(where: { $0.id == current.id }), current != updated {
                inbox.current = updated
            }
            resolveNotification(value)
        }
        .task(id: inbox.feedback == .deferred && voiceOver ? nil : inbox.feedback) {
            guard let feedback = inbox.feedback, feedback != .deferred || !voiceOver else { return }
            try? await Task.sleep(for: .milliseconds(feedback == .done ? 1800 : 6000))
            if !Task.isCancelled { inbox.feedback = nil }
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
            try? await Task.sleep(for: .seconds(5))
            guard !Task.isCancelled, inbox.notification == target else { return }
            inbox.notification = nil
            if let key = target.key { nav.selectTab(.agent, target: key) }
            else if let id = target.botID { nav.selectTab(.bot, target: id) }
        }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillShowNotification)) { _ in inbox.keyboard = true }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillHideNotification)) { _ in inbox.keyboard = false }
    }

    private func resolveNotification(_ state: Snapshot) {
        guard let target = state.notification, target == inbox.notification else { return }
        let ready = target.key != nil ? state.agentsReady : state.botsReady
        // Include later items when checking uniqueness. A deferred request
        // should never redirect an old notification to a different live one.
        let candidate = target.match(in: inbox.items + inbox.later)
        let match = candidate.flatMap { inbox.items.contains($0) ? $0 : nil }
        if !ready {
            guard let fresh = state.freshNotification, fresh == match?.request else { return }
        }
        guard let match else {
            if let key = target.key {
                inbox.notification = nil
                nav.selectTab(.agent, target: key)
            } else if let id = target.botID {
                inbox.notification = nil
                nav.selectTab(.bot, target: id)
            }
            return
        }
        inbox.notification = nil
        inbox.show(match, nav: nav)
    }
}
