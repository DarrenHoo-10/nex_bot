import SwiftUI
import Observation
import AppKit
import NexClientKit

/// The contacts sheet and the detail column belong to the same window.
@MainActor @Observable
final class MacGroupPresentation {
    var target: NativeGroupTarget?
    var isPresented = false
}

struct MainView: View {
    let workspace: WorkspaceStore
    @Environment(UIState.self) private var ui
    @Environment(AppModel.self) private var model
    @Environment(ContactPreferences.self) private var preferences
    @Environment(LocalDeviceController.self) private var device
    @Environment(\.openWindow) private var openWindow
    @Environment(\.scenePhase) private var scenePhase
    @State private var groupPresentation = MacGroupPresentation()
    @State private var groupSearch = GroupSearch()
    @State private var agents: CliAgentsModel
    @State private var dragStartRailWidth: CGFloat?
    @State private var resizeCursorPushed = false
    @State private var railPeeking = false
    @State private var railHoverInside = false
    @State private var railSuppressHoverUntilLeave = false
    @State private var railHoverTask: Task<Void, Never>?
    @State private var selectedTodo: String?
    @State private var pinnedSessions: AgentPinnedSessionsStore
    @State private var externalPeek: AgentPeekTarget?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var collaboration = CollaborationPresentation()
    private let collapsedRailWidth: CGFloat = 64

    init(workspace: WorkspaceStore) {
        self.workspace = workspace
        let floating = FloatingPanelController.shared
        let existing = floating.workspace === workspace ? floating.agents : nil
        _agents = State(initialValue: existing ?? CliAgentsModel(client: { workspace.client }, cacheScope: { workspace.agentWorkspaceScope }))
        _pinnedSessions = State(initialValue: AgentPinnedSessionsStore(scope: workspace.sync?.coreId))
    }

    private var railPeekAnimation: Animation {
        reduceMotion
            ? .linear(duration: 0.10)
            : .timingCurve(0.20, 0.92, 0.25, 1.0, duration: 0.24)
    }

    private var totalBotUnread: Int {
        workspace.bots.reduce(0) { $0 + max(0, $1.unreadCount) }
    }

    private var agentWaitingCount: Int {
        max(workspace.state?.cliAgents?.waiting ?? 0, agents.publishedWaitingCount)
    }

    private var visibleAgentSessionKeys: Set<CliSessionKey> {
        Set(pinnedSessions.pinned.filter { key in
            guard let session = agents.displaySession(for: key) else { return false }
            return !agents.isArchived(session) && !agents.isSideSession(session)
        })
    }

    private var authoritativeAgentSessionKeys: Set<CliSessionKey> {
        guard pinnedSessions.hasPinsToReconcile else { return [] }
        return agents.authoritativePinnableSessionKeys
    }

    private var pinnedScope: String? {
        let raw = workspace.sync?.coreId.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return raw.isEmpty ? nil : raw
    }

    private var mainAgentSessionKey: CliSessionKey? {
        let canViewTimeline = false
        return (ui.agentComposing == nil && !ui.agentBoard && !(canViewTimeline && ui.agentTimeline)) ? agents.selectedKey : nil
    }

    private var visiblePinnedSessions: [CliSessionKey] {
        guard ui.page == .agents, agents.loaded, agents.isScopeAuthorized, let scope = pinnedScope, pinnedSessions.scope == scope else { return [] }
        return pinnedSessions.visible(excluding: mainAgentSessionKey, existing: visibleAgentSessionKeys)
    }

    private func reconcilePinnedSessionsIfReady() {
        guard agents.loaded, agents.isScopeAuthorized, let scope = pinnedScope, pinnedSessions.scope == scope else { return }
        pinnedSessions.reconcile(existing: authoritativeAgentSessionKeys)
    }

    private var agentMultiActions: AgentSessionMultiActions {
        AgentSessionMultiActions(
            peek: { key in externalPeek = AgentPeekTarget(key: key) },
            pinRight: { key in pinnedSessions.pin(key) },
            isPinned: { key in pinnedSessions.contains(key) },
            unpin: { key in pinnedSessions.unpin(key) }
        )
    }

    private func toggleRailFromSidebar() {
        railHoverTask?.cancel()
        railHoverTask = nil
        if ui.railOpen {
            // Suppress immediate hover re-open until pointer leaves the collapsed rail.
            railSuppressHoverUntilLeave = true
            railPeeking = false
            ui.railOpen = false
        } else {
            railSuppressHoverUntilLeave = false
            railPeeking = false
            ui.railOpen = true
        }
    }

    private func setRailPeeking(_ peeking: Bool) {
        guard railPeeking != peeking else { return }
        withAnimation(railPeekAnimation) {
            railPeeking = peeking
        }
    }

    private func handleRailHover(_ inside: Bool) {
        railHoverInside = inside
        railHoverTask?.cancel()
        railHoverTask = nil
        if inside {
            guard !ui.railOpen, !railPeeking, !railSuppressHoverUntilLeave else { return }
            railHoverTask = Task { @MainActor in
                try? await Task.sleep(for: .milliseconds(110))
                guard !Task.isCancelled, railHoverInside, !ui.railOpen, !railSuppressHoverUntilLeave else { return }
                setRailPeeking(true)
            }
        } else {
            railSuppressHoverUntilLeave = false
            guard !ui.railOpen, railPeeking, !ui.accountMenuOpen else { return }
            railHoverTask = Task { @MainActor in
                try? await Task.sleep(for: .milliseconds(200))
                guard !Task.isCancelled, !railHoverInside, !ui.railOpen, !ui.accountMenuOpen else { return }
                setRailPeeking(false)
            }
        }
    }

    @ViewBuilder private func contactRail(widthLimit: CGFloat, topInset: CGFloat) -> some View {
        if ui.page != .library {
            let expandedWidth = min(ui.railWidth, widthLimit)
            let peeking = !ui.railOpen && railPeeking
            let visualWidth = (ui.railOpen || peeking) ? expandedWidth : collapsedRailWidth
            let peekShape = UnevenRoundedRectangle(
                topLeadingRadius: 0,
                bottomLeadingRadius: 0,
                bottomTrailingRadius: peeking ? 16 : 0,
                topTrailingRadius: peeking ? 16 : 0,
                style: .continuous
            )
            ZStack(alignment: .trailing) {
                ContactsList(
                    workspace: workspace,
                    agents: agents,
                    botUnread: totalBotUnread,
                    agentWaiting: agentWaitingCount,
                    isPeeking: peeking,
                    onToggleRail: toggleRailFromSidebar
                )
                    .environment(groupPresentation)
                    .environment(groupSearch)
                    .frame(width: visualWidth)
                    .padding(.top, topInset)
                    .background {
                        peekShape
                            .fill(Theme.sidebar)
                            .ignoresSafeArea()
                    }
                    .overlay {
                        if peeking {
                            peekShape
                                .strokeBorder(Theme.borderStrong, lineWidth: 0.75)
                                .ignoresSafeArea()
                        }
                    }
                    .overlay(alignment: .trailing) {
                        if !peeking {
                            Rectangle()
                                .fill(Theme.border)
                                .frame(width: 0.5)
                        }
                    }
                    .clipShape(peekShape)
                    .shadow(
                        color: peeking ? Theme.shadowInk.opacity(0.22) : .clear,
                        radius: peeking ? 24 : 0,
                        x: peeking ? 6 : 0,
                        y: peeking ? 8 : 0
                    )
                if ui.railOpen {
                    Color.clear
                        .frame(width: 8)
                        .contentShape(Rectangle())
                        .onHover { inside in
                            if inside, !resizeCursorPushed {
                                NSCursor.resizeLeftRight.push()
                                resizeCursorPushed = true
                            } else if !inside, resizeCursorPushed {
                                NSCursor.pop()
                                resizeCursorPushed = false
                            }
                        }
                        .onDisappear {
                            dragStartRailWidth = nil
                            if resizeCursorPushed {
                                NSCursor.pop()
                                resizeCursorPushed = false
                            }
                        }
                        .gesture(
                            DragGesture(minimumDistance: 2, coordinateSpace: .global)
                                .onChanged { value in
                                    let base = dragStartRailWidth ?? expandedWidth
                                    if dragStartRailWidth == nil { dragStartRailWidth = base }
                                    let width = min(widthLimit, max(UIState.railWidths.lowerBound, base + value.translation.width))
                                    if width != expandedWidth { ui.railWidth = width }
                                }
                                .onEnded { _ in
                                    dragStartRailWidth = nil
                                }
                        )
                        .offset(x: 4)
                }
            }
            .onHover(perform: handleRailHover)
            .onDisappear {
                railHoverTask?.cancel()
                railHoverTask = nil
                railHoverInside = false
                railPeeking = false
                railSuppressHoverUntilLeave = false
            }
        }
    }

    private func columns(windowWidth: CGFloat, topInset: CGFloat) -> some View {
        let reader = AgentUI.shared.reader
        let reading = reader != nil && reader?.botID == workspace.selectedBotID && ui.page == .conversation && workspace.state != nil
        let pastedPreview = AgentUI.shared.pastedTextPreview
        let previewingCard: PastedTextCard? = {
            guard !reading, let pastedPreview, pastedPreview.botID == workspace.selectedBotID,
                  ui.page == .conversation, workspace.state != nil else { return nil }
            return AgentUI.shared.pastedTextCards[pastedPreview.botID]?.first { $0.id == pastedPreview.cardID }
        }()
        let member = ui.page == .conversation && collaboration.target?.item.botId == workspace.selectedBotID
            ? collaboration.target : nil
        let showPinnedPane = !visiblePinnedSessions.isEmpty
        let contentWidth = max(320, windowWidth)
        let readerWidth = min(560, max(248, contentWidth * 0.32))
        let pinnedWidth = min(540, max(320, contentWidth * 0.38))
        let wantsDrawer = reading || previewingCard != nil
        let allowsInspector = !wantsDrawer || contentWidth >= 1380
        // A narrow window gives the member priority without clearing the reader or changing the inspector preference.
        let hasRightDrawer = wantsDrawer && (member == nil || allowsInspector)
        // Reserve space for the inspector even in NexAgent so switching modes keeps the divider fixed.
        let reserved = ui.inspectorVisible || member != nil ? InspectorView.columnWidth : 0
        let required = showPinnedPane
            ? max(340 + reserved, 260 + pinnedWidth)
            : hasRightDrawer ? max(340 + reserved, 200 + readerWidth + (allowsInspector ? reserved : 0)) : 340 + reserved
        let widthLimit = max(UIState.railWidths.lowerBound, min(UIState.railWidths.upperBound, contentWidth - required))
        let trailingDrawerTransition: AnyTransition = reduceMotion
            ? .opacity
            : .move(edge: .trailing).combined(with: .opacity)
        let expandedWidth = min(ui.railWidth, widthLimit)
        let railSlotWidth: CGFloat = ui.page == .library ? 0 : (ui.railOpen ? expandedWidth : collapsedRailWidth)
        let peeking = ui.page != .library && !ui.railOpen && railPeeking
        let railExpandAction: MacRailExpandAction? = nil
        return ZStack(alignment: .leading) {
            HStack(spacing: 0) {
                if railSlotWidth > 0 {
                    Color.clear
                        .frame(width: railSlotWidth)
                        .allowsHitTesting(false)
                }
                VStack(spacing: 0) {
                ZStack {
                    Group {
                        switch ui.page {
                        case .todos:
                            TodosView(workspace: workspace, selected: $selectedTodo) { id in ui.closeTopic(botID: id); ui.page = .conversation; workspace.select(id) }
                        case .library:
                            MemoryLibraryView(workspace: workspace, initialItemID: ui.libraryItemID) {
                                ui.libraryItemID = nil
                                ui.page = .conversation
                            }
                            .background(Theme.card)
                        case .agents:
                            AgentSessionsView(model: agents, workspace: workspace, composing: Bindable(ui).agentComposing, timelineOpen: Bindable(ui).agentTimeline, boardOpen: Bindable(ui).agentBoard, openModelSettings: { ui.openSettings(.model) }, openStatsDate: { ui.openStatsDate($0) }) { id in ui.closeTopic(botID: id); ui.page = .conversation; workspace.select(id) }
                        case .conversation:
                            if let id = workspace.selectedBotID, workspace.bot(id) != nil {
                                if id == workspace.financeBotID {
                                    if let topicID = ui.openTopics[id] {
                                        FinanceTopicsView(
                                            workspace: workspace,
                                            botID: id,
                                            conversationID: topicID,
                                            embeddedInChat: true,
                                            onBackToChat: { ui.closeTopic(botID: id) },
                                            onSelectTopic: { ui.openTopic(botID: id, topicID: $0) }
                                        )
                                        .id("\(id):\(topicID)")
                                    } else {
                                        FinanceTopicsView(workspace: workspace, botID: id).id(id)
                                    }
                                } else {
                                    ConversationView(workspace: workspace, botID: id, collaboration: collaboration,
                                                     showsInspectorToggle: allowsInspector && member == nil).id(id)
                                }
                            } else if workspace.bots.isEmpty && workspace.state != nil {
                                NoAgentsWelcome()
                                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                                    .overlay(alignment: .topLeading) {
                                        if let railExpandAction {
                                            MacRailExpandButton(action: railExpandAction)
                                                .padding(.leading, 18).padding(.top, 12)
                                        }
                                    }
                            } else {
                                EmptyChat(noAgents: false)
                                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                                    .overlay(alignment: .topLeading) {
                                        if let railExpandAction {
                                            MacRailExpandButton(action: railExpandAction)
                                                .padding(.leading, 18).padding(.top, 12)
                                        }
                                    }
                            }
                        }
                    }
                    // Pause the mounted private chat and topic read markers under the group sheet.
                    .environment(\.scenePhase, groupPresentation.isPresented ? .inactive : scenePhase)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
                .clipped()
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                UpdateBanner()
                NoticeBanner(workspace: workspace)
            }
            .padding(.top, topInset)
            .environment(\.macRailExpand, railExpandAction)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background((ui.page == .conversation || ui.page == .agents ? Theme.canvas : Theme.card).ignoresSafeArea())
            if hasRightDrawer, reading, let reader {
                ChatFileReader(workspace: workspace, botID: reader.botID, target: reader.target) { AgentUI.shared.reader = nil }
                    .id(reader.target)
                    .frame(width: readerWidth)
                    .padding(.top, topInset)
                    .overlay(alignment: .leading) { Divider() }
            } else if hasRightDrawer, let previewingCard, let botID = pastedPreview?.botID {
                PastedTextPreviewPane(
                    card: previewingCard,
                    surface: .chat,
                    onShowInInput: {
                        let conv = workspace.conversation(for: botID)
                        conv.draft = PastedTextCard.appendToDraft(conv.draft, cardText: previewingCard.text)
                        AgentUI.shared.pastedTextCards[botID]?.removeAll { $0.id == previewingCard.id }
                        AgentUI.shared.pastedTextPreview = nil
                        ui.composerFocusTick += 1
                    },
                    onRemove: {
                        AgentUI.shared.pastedTextCards[botID]?.removeAll { $0.id == previewingCard.id }
                        AgentUI.shared.pastedTextPreview = nil
                    },
                    onClose: { AgentUI.shared.pastedTextPreview = nil }
                )
                .id(previewingCard.id)
                .frame(width: readerWidth)
                .padding(.top, topInset)
                .overlay(alignment: .leading) { Divider() }
            }
            if ui.page == .conversation, let id = workspace.selectedBotID, workspace.bot(id) != nil,
               member != nil || (ui.inspectorVisible && allowsInspector) {
                Group {
                    if let member {
                        CollaborationPanel(workspace: workspace, presentation: collaboration, target: member) {
                            AgentNotifier.shared.onOpenCliSession?($0)
                        }
                        .id(member.id)
                        .environment(\.scenePhase, groupPresentation.isPresented ? .inactive : scenePhase)
                    } else {
                        InspectorView(workspace: workspace, botID: id)
                    }
                }
                .macInspectorColumn(topInset: topInset)
                .transition(trailingDrawerTransition)
            }
            if showPinnedPane {
                AgentPinnedSessionsPane(
                    model: agents,
                    workspace: workspace,
                    store: pinnedSessions,
                    mainSessionKey: mainAgentSessionKey,
                    existingKeys: visibleAgentSessionKeys,
                    openAssistant: { id in ui.closeTopic(botID: id); ui.page = .conversation; workspace.select(id) },
                    openInMain: { key in
                        ui.page = .agents
                        ui.agentTimeline = false
                        ui.agentBoard = false
                        ui.agentComposing = nil
                        agents.select(key)
                    }
                )
                .frame(width: pinnedWidth)
                .padding(.top, topInset)
                .background { Theme.nexAgentCanvas.ignoresSafeArea() }
                .overlay(alignment: .leading) {
                    Rectangle().fill(Theme.nexAgentBorder).frame(width: 1)
                }
                .transition(trailingDrawerTransition)
            }
            }
            if peeking {
                Color.black.opacity(0.04)
                    .ignoresSafeArea()
                    .onTapGesture {
                        railHoverTask?.cancel()
                        railHoverTask = nil
                        setRailPeeking(false)
                    }
                    .zIndex(15)
            }
            contactRail(widthLimit: widthLimit, topInset: topInset)
                .zIndex(20)
        }
        .agentMultiSessionActions(agentMultiActions)
        .environment(\.agentOpenFloat) { key in
            FloatingPanelController.shared.open(key: key, hideMain: true)
        }
    }

    // Apart from `body`: Xcode 16 gives up type-checking the two as one expression.
    private var stage: some View {
        let motion = ToneAnimation.sheet(reduceMotion: reduceMotion)
        return GeometryReader { proxy in
            // A hidden title bar can still report a safe area. Only add the missing clearance.
            columns(windowWidth: proxy.size.width, topInset: max(0, 36 - proxy.safeAreaInsets.top))
        }
        // A tab click should not animate the transcript, rail and inspector as they swap.
        .transaction(value: ui.agentsVisible) { $0.animation = nil }
        .background { WorkspaceSurface(kind: .stage) }
        .background { CollaborationFollower(workspace: workspace) }
        .animation(motion, value: ui.railOpen)
        .animation(motion, value: ui.inspectorVisible)
        .animation(motion, value: !visiblePinnedSessions.isEmpty)
    }

    var body: some View {
        stage
        .onChange(of: ui.railOpen) { _, open in
            if open {
                railHoverTask?.cancel()
                railHoverTask = nil
                railPeeking = false
                railSuppressHoverUntilLeave = false
            }
        }
        .onChange(of: ui.accountMenuOpen) { _, open in
            if !open && !ui.railOpen && railPeeking && !railHoverInside {
                setRailPeeking(false)
            }
        }
        .onChange(of: pinnedScope, initial: true) { _, scope in
            pinnedSessions.setScope(scope)
            reconcilePinnedSessionsIfReady()
        }
        .onChange(of: agents.loaded, initial: true) { _, _ in
            reconcilePinnedSessionsIfReady()
        }
        .onChange(of: authoritativeAgentSessionKeys) { _, _ in
            reconcilePinnedSessionsIfReady()
        }
        .sheet(item: $externalPeek) { target in
            AgentSessionPeekSheet(
                model: agents,
                bots: workspace.state?.bots ?? [],
                key: target.key,
                pinDisabled: target.key == mainAgentSessionKey,
                onOpen: {
                    ui.page = .agents
                    ui.agentTimeline = false
                    ui.agentBoard = false
                    ui.agentComposing = nil
                    agents.select(target.key)
                },
                onPinRight: {
                    pinnedSessions.pin(target.key)
                }
            )
        }
        .modifier(DailyTodoPresentation(workspace: workspace) { id in
            selectedTodo = id
            ui.page = .todos
        })
        .modifier(CompanionsUndoToastModifier {
            ui.openSettings(.general)
        })
        .onChange(of: ui.page == .todos) { _, visible in
            if !visible { selectedTodo = nil }
        }
        .onChange(of: ui.page == .library) { _, visible in
            if !visible { ui.libraryItemID = nil }
        }
        .logoutConfirmation(isPresented: Bindable(ui).logoutConfirmOpen) {
            AppUpdater.shared.stop()
            let stopResult = await device.stop(revoke: true)
            guard stopResult.verified else {
                return stopResult.error ?? "部分后台任务未能确认停止，请重试退出登录"
            }
            guard stopResult.revoked != false else {
                return stopResult.error ?? "本机后台已停止，但远端设备撤销尚未确认，请联网后重试或手动撤销"
            }
            FloatingPanelController.shared.close()
            ui.openTopics.removeAll()
            await model.logout()
            return model.workspace == nil ? nil : "退出未完成，请重试"
        }
        #if DEBUG
        .task { await runDebugCommands(workspace: workspace, ui: ui) }
        #endif
        .onAppear {
            ui.activeAgents = agents
            agents.installNotifier()
            let store = pinnedSessions
            agents.onSessionRekey = { [weak store] oldKey, newKey in
                AgentDrafts.adopt(from: oldKey, to: newKey)
                store?.rekey(from: oldKey, to: newKey)
                FloatingPanelController.shared.rekey(from: oldKey, to: newKey)
            }
            agents.onWorkspaceCleared = {
                AgentSendStore.shared.resetWorkspace()
                AgentDrafts.clearTransientWorkspace()
            }
            agents.onSessionDeleted = { key in
                AgentSendStore.shared.removeSession(key)
                AgentDrafts.removeSession(key)
            }
            FloatingPanelController.shared.attach(model: model, workspace: workspace, agents: agents, ui: ui) {
                openWindow(id: "main")
                NSApp.activate()
            }
            agents.onUnauthorized = {
                Task {
                    let ok = await model.verifyOrRefreshAuth()
                    if ok && workspace.connection == .connected { agents.reconnect(force: true) }
                }
            }
            AgentNotifier.shared.activeBotID = {
                ui.page == .conversation && !groupPresentation.isPresented ? workspace.selectedBotID : nil
            }
            AgentNotifier.shared.onOpenBot = { botID in
                groupPresentation.target = nil
                ui.closeTopic(botID: botID)
                ui.page = .conversation
                workspace.openLatestChat(botID: botID)
            }
            AgentNotifier.shared.onOpenCliSession = { key in
                groupPresentation.target = nil
                ui.page = .agents
                ui.agentTimeline = false
                ui.agentBoard = false
                ui.agentComposing = nil
                agents.start()
                agents.select(key)
                agents.refreshForNotification(key)
            }
            workspace.onNotify = { title, body, botID, kind in
                AgentNotifier.shared.notifyBot(title: title, body: body, botID: botID, kind: kind)
            }
            if AppUpdater.shared.handoffRecoveryCompleted && AppUpdater.shared.handoffBlockMessage == nil {
                AppUpdater.shared.start { workspace.client }
            }
        }
        .onDisappear {
            if model.workspace !== workspace {
                if ui.activeAgents === agents { ui.activeAgents = nil }
                FloatingPanelController.shared.detachIfMatching(workspace)
                if ui.page == .library { ui.page = .conversation }
            }
            AgentUI.shared.reader = nil
            AgentUI.shared.pastedTextPreview = nil
            AppUpdater.shared.stop()
        }
        .onReceive(NSWorkspace.shared.notificationCenter.publisher(for: NSWorkspace.didWakeNotification)) { _ in
            workspace.recoverAfterWake()
            if ui.agentsVisible || agents.notificationsOn { agents.reconnect() }
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            workspace.handleForegroundResume(fromBackground: false)
        }
        .onChange(of: ui.page == .conversation, initial: true) { _, visible in
            if !visible {
                AgentUI.shared.reader = nil
                AgentUI.shared.pastedTextPreview = nil
            }
        }
        .onChange(of: ui.page == .conversation && !groupPresentation.isPresented, initial: true) { _, visible in
            workspace.setChatVisible(visible)
        }
        .onChange(of: workspace.selectedBotID) { _, next in
            AgentUI.shared.reader = nil
            AgentUI.shared.pastedTextPreview = nil
            if let next { preferences.selectedAgentID = next }
        }
        .onChange(of: workspace.agentWorkspaceScope) { old, new in
            collaboration.close()
            AgentUI.shared.reader = nil
            AgentUI.shared.pastedTextPreview = nil
            if old != new { ui.openTopics.removeAll() }
        }
        .onChange(of: workspace.managedDevices, initial: true) { _, next in
            agents.syncManagedDevices(next)
        }
        .task(id: workspace.connection) { if workspace.connection == .connected, workspace.agentWorkspaceScope != nil { agents.start() } }
        .task(id: workspace.connection) {
            if workspace.connection == .connected, workspace.selectedBotID == nil {
                let saved = preferences.selectedAgentID.flatMap { workspace.bot($0) }
                if let bot = saved ?? workspace.bots.first { workspace.select(bot.id) }
            }
        }
        .onChange(of: model.credential?.token) { old, new in
            if new == nil {
                ui.openTopics.removeAll()
                FloatingPanelController.shared.detachIfMatching(workspace)
                return
            }
            if old != nil, old != new, (ui.agentsVisible || agents.notificationsOn || agents.link != .idle) {
                agents.reconnect(force: true)
            }
        }
    }
}

private struct EmptyChat: View {
    let noAgents: Bool
    var body: some View {
        VStack(spacing: 8) {
            Image(systemName: "bubble.left.and.bubble.right").font(.system(size: 28)).foregroundStyle(Theme.muted)
            Text(noAgents ? "还没有助手" : "选择一个助手").font(Theme.font(15, weight: .semibold))
            Text(noAgents ? "先创建一个助手。" : "从左侧选择会话。").font(Theme.font(12)).foregroundStyle(Theme.muted)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

struct NoticeBanner: View {
    let workspace: WorkspaceStore

    var body: some View {
        if let notice = workspace.notice {
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text(notice).font(Theme.font(12)).foregroundStyle(Theme.muted)
            }
            .padding(.horizontal, 16).padding(.vertical, 7)
            .glass(Capsule(), strong: true, lift: .card)
            .padding(.bottom, 8)
            .accessibilityIdentifier("connection-notice")
        }
    }
}

/// Core's message text for an error.
func message(of error: Error) -> String {
    CoreError.wrap(error).message
}

#if DEBUG
/// DEBUG-only automation: when NEXBOT_DEBUG_COMMAND_FILE is set, the file is polled and consumed line by line.
/// Commands: `rail [open|close]` (the left sidebar; no argument toggles it), `snapshot <path>` (the main window as PNG), `window <width> <height>`, `select <agent name>`, `send <text>`, `approve`, `deny`, `stop`, `inspector [work|settings]` (no argument toggles the column), `logout` (opens the confirmation), `attach <path>[|<path>...]`, `unattach`, `addmenu`, `permmenu`, `modelmenu`, `closemenu`, `setmodel <id|->`, `mode full|standard`, `export <path>`, `download <id>|<path>`, `state` (results in `$NEXBOT_DEBUG_COMMAND_FILE.b.log`; the model pane takes `md limits|setlimits ctx|out|lookup|open|list`, the model list `mp search <q>|down|up|home|end|return|pick <id>|state`, the visibility editor `mv ...` and the memory pane `mm on|off|toggle|open|pick <id>|state` on `.b`), `search <text>` (sidebar field), `searchopen <text>|<n>`, `latest`, `accountmenu`, `settings [account|model|library|connectors|devices]`, `dark`, `light`, `system`.
@MainActor func runDebugCommands(workspace: WorkspaceStore, ui: UIState) async {
    guard let path = ProcessInfo.processInfo.environment["NEXBOT_DEBUG_COMMAND_FILE"] else { return }
    while !Task.isCancelled {
        try? await Task.sleep(for: .milliseconds(400))
        guard let text = try? String(contentsOfFile: path, encoding: .utf8), !text.isEmpty else { continue }
        try? "".write(toFile: path, atomically: true, encoding: .utf8)
        for line in text.split(separator: "\n") {
            let parts = line.split(separator: " ", maxSplits: 1).map(String.init)
            let arg = parts.count > 1 ? parts[1] : ""
            switch parts.first {
            case "select": if let bot = workspace.bots.first(where: { $0.name == arg }) { workspace.select(bot.id) }
            case "send": if let id = workspace.selectedBotID { await workspace.conversation(for: id).send(text: arg) }
            case "approve", "deny": if let a = workspace.approvals.first { try? await workspace.decide(a, allow: parts.first == "approve") }
            case "stop": if let id = workspace.selectedBotID { await workspace.conversation(for: id).stop() }
            case "inspector":
                switch arg {
                case "work": ui.openInspector(.work)
                case "settings": ui.openInspector(.settings)
                default: ui.inspectorVisible.toggle()
                }
            case "rail": ui.railOpen = arg == "open" ? true : arg == "close" ? false : !ui.railOpen
            case "window":
                let size = arg.split(separator: " ").compactMap { Double($0) }
                if size.count == 2, let window = NSApp.windows.filter({ $0.isVisible && $0.contentView != nil }).max(by: { $0.frame.width < $1.frame.width }) {
                    window.setContentSize(NSSize(width: size[0], height: size[1]))
                }
            case "snapshot":
                guard let window = NSApp.windows.filter({ $0.isVisible && $0.contentView != nil }).max(by: { $0.frame.width < $1.frame.width }),
                      let image = CGWindowListCreateImage(.null, .optionIncludingWindow, CGWindowID(window.windowNumber), [.boundsIgnoreFraming, .bestResolution]),
                      let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]) else { mbLog("snapshot ERR no image"); break }
                do { try png.write(to: URL(fileURLWithPath: arg)); mbLog("snapshot \(arg) \(image.width)x\(image.height)") } catch { mbLog("snapshot ERR \(error)") }
            case "accountmenu": ui.accountMenuOpen = true
            case "tab":
                switch arg {
                case "bot": ui.selectTab(.bot)
                case "agent": ui.selectTab(.agent)
                case "me": ui.accountMenuOpen = true
                default: break
                }
            case "logoutcancel": ui.logoutConfirmOpen = false
            case "logout": ui.accountMenuOpen = false; ui.logoutConfirmOpen = true
            case "settings":
                let category: SettingsCategory? = ["general": .general, "account": .account, "model": .model, "library": .library, "memory": .library, "team": .team, "stats": .stats, "connectors": .connectors, "secrets": .secrets, "devices": .devices, "about": .about][arg]
                ui.openSettings(category)
            case "attach":
                if let id = workspace.selectedBotID { await workspace.conversation(for: id).addFiles(arg.split(separator: "|").map { URL(fileURLWithPath: String($0)) }) }
            case "unattach": if let id = workspace.selectedBotID { let c = workspace.conversation(for: id); c.attachments.last.map(c.removeAttachment) }
            case "addmenu": ui.composerMenu = .add
            case "permmenu": ui.composerMenu = .permissions
            case "modelmenu": ui.composerMenu = .models
            case "closemenu": ui.composerMenu = nil
            case "setmodel":
                // setmodel <model> ("-" follows the default) [for <agent name> via `select` first]: the ＋ menu › 模型 action.
                guard let id = workspace.selectedBotID else { break }
                do { try await workspace.setAgentModel(botID: id, model: arg == "-" ? "" : arg); mbLog("setmodel ok \(workspace.bot(id)?.selectedModel ?? "(default)")") }
                catch { mbLog("setmodel ERR \(message(of: error))") }
            case "mode":
                guard let id = workspace.selectedBotID, let mode = ApprovalMode(rawValue: arg) else { break }
                do { try await workspace.setApprovalMode(botID: id, mode: mode); mbLog("mode \(workspace.bot(id)?.approvalMode.rawValue ?? "?")") }
                catch { mbLog("mode ERR \(message(of: error))") }
            case "export":
                guard let id = workspace.selectedBotID else { break }
                do {
                    let r = try await workspace.exportMarkdown(botID: id)
                    try r.content.write(toFile: arg, atomically: true, encoding: .utf8)
                    mbLog("export \(r.filename) \(r.content.count) chars")
                } catch { mbLog("export ERR \(message(of: error))") }
            case "download":
                // download <attachment id>|<path>: the file Core returns, written without a save panel.
                guard let id = workspace.selectedBotID else { break }
                let f = arg.components(separatedBy: "|")
                guard f.count == 2 else { break }
                do { let name = try await AttachmentCard.debugDownload(AttachmentLink(id: f[0], name: ""), conversation: workspace.conversation(for: id), to: f[1]); mbLog("download \(name)") }
                catch { mbLog("download ERR \(message(of: error))") }
            case "state":
                guard let id = workspace.selectedBotID else { break }
                let c = workspace.conversation(for: id)
                mbLog("state mode=\(workspace.bot(id)?.approvalMode.rawValue ?? "?") model=\(workspace.bot(id)?.selectedModel ?? "(default)") visible=\(workspace.state?.modelVisibility.models?.joined(separator: ",") ?? "all") approvals=\(workspace.approvals.count) attachments=\(c.attachments.map { "\($0.name):\($0.isUploading ? "up" : $0.errorMessage ?? "ok")" }) err=\(c.sendError ?? "") focus=\(c.focusedMessageID ?? "-") window=\(c.messages.first?.seq ?? 0)-\(c.messages.last?.seq ?? 0) selected=\(workspace.bot(id)?.name ?? "") last=\(c.messages.last?.content ?? "")")
            case "search": ui.contactSearch = arg
            case "searchopen":
                // searchopen <query>|<n>: the n-th hit (from 0) of a search, opened like a click on its row.
                let f = arg.components(separatedBy: "|")
                do {
                    let page = try await workspace.client.searchConversations(query: f[0])
                    mbLog("searchopen \(page.results.count) hits next=\(page.nextBefore.map(String.init) ?? "-")")
                    if let n = f.count > 1 ? Int(f[1]) : 0, page.results.indices.contains(n) { workspace.openSearchResult(page.results[n]) }
                } catch { mbLog("searchopen ERR \(message(of: error))") }
            case "latest": if let id = workspace.selectedBotID { workspace.showLatest(botID: id) }
            case "dark", "light", "system": UserDefaults.standard.set(parts[0], forKey: AppAppearance.storageKey)
            default: break
            }
        }
    }
}
#endif
