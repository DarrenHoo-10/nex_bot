import SwiftUI
import NexClientKit

/// The connected app: three top-level tabs (Bot / Agent / 我的) at the root, detail views pushed on top.
struct ConnectedView: View {
    let model: AppModel
    let workspace: WorkspaceStore

    var body: some View {
        ConnectedWorkspace(model: model, workspace: workspace)
            .id(ObjectIdentifier(workspace))
    }
}

private struct ConnectedWorkspace: View {
    let model: AppModel
    let workspace: WorkspaceStore
    @State private var nav: Navigation
    @State private var preferences = ContactPreferences()
    @State private var updater = IOSAppUpdater()
    @State private var update: ClientUpdateOffer?
    @State private var mainBotOpened = false
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.horizontalSizeClass) private var sizeClass
    @AppStorage("nexbot.skippedUpdate") private var skipped = ""
    @State private var agents: CliAgentsModel
    @Environment(\.openURL) private var openURL

    init(model: AppModel, workspace: WorkspaceStore) {
        self.model = model
        self.workspace = workspace
        let agents = CliAgentsModel(client: { workspace.client }, cacheScope: { workspace.contentCacheScope })
        _agents = State(initialValue: agents)
        _nav = State(initialValue: Navigation(workspace: workspace, agents: agents))
    }

    private var chatVisible: Bool {
        if case .file? = nav.path.last { return false }
        return nav.rootTab == .bot && (nav.isSplit ? nav.path.isEmpty : nav.currentBotID != nil)
    }

    var body: some View {
        lifecycleBoundContacts
            .environment(workspace)
            .environment(nav)
            .environment(preferences)
            .environment(updater)
            .modifier(DailyTodoPresentation(workspace: workspace) { id in
                mainBotOpened = true
                nav.rootTab = .bot
                nav.selectedTodo = id
                nav.push(.todos)
            })
            // iOS cannot install itself: tell the person once per version and link the installer.
            .task(id: scenePhase) { await pollUpdates() }
            .iosToneConfirmSheet(
                // Swiping the sheet away counts as 稍后: this version is not offered again.
                isPresented: Binding(get: { update != nil }, set: { if !$0 { if let version = update?.version { skipped = version }; update = nil } }),
                title: "新版本 \(update?.version ?? "") 可用",
                confirmTitle: "下载",
                cancelTitle: "稍后",
                onCancel: {
                    skipped = update?.version ?? ""
                    update = nil
                },
                onConfirm: {
                    if let url = update?.url { openURL(url) }
                    update = nil
                }
            )
        #if DEBUG
            .task { await DebugHooks.runCommands(model: model, workspace: workspace, nav: nav) }
        #endif
    }

    private var lifecycleBoundContacts: some View {
        sceneBoundContacts
            .onChange(of: model.credential?.token, initial: false, handleTokenChange)
            .onAppear(perform: configureLifecycle)
            .onDisappear { if model.workspace !== workspace { agents.stop() } }
    }

    private var sceneBoundContacts: some View {
        agentStreamBoundContacts
            .onChange(of: scenePhase, initial: false, handleScenePhaseChange)
            .onChange(of: agents.notificationsOn, initial: false, handleNotificationsChange)
    }

    private var agentStreamBoundContacts: some View {
        workspaceBoundContacts
            .onChange(of: inAgentUI) { _, _ in syncAgentStream() }
            .onChange(of: nav.path) { _, next in
                if !next.contains(.library) { nav.libraryItemID = nil }
            }
    }

    private var workspaceBoundContacts: some View {
        ContactsView(model: model, workspace: workspace, agents: agents, nav: nav)
            .task(id: workspace.connection) { syncAgentStream() }
            .onChange(of: workspace.state != nil, initial: false) { _, ready in
                if ready { openMainBotIfNeeded() }
            }
            .onChange(of: chatVisible, initial: true, handleChatVisibleChange)
            .onChange(of: workspace.contentCacheScope, initial: false, handleCacheScopeChange)
    }

    private func handleScenePhaseChange(_ previous: ScenePhase, _ next: ScenePhase) {
        syncAgentStream(reconnect: previous == .background && next == .active)
    }

    private func handleNotificationsChange(_: Bool, _: Bool) {
        syncAgentStream()
    }

    private func handleTokenChange(_ old: String?, _ new: String?) {
        if new == nil { agents.stop(); return }
        if old != nil, old != new {
            syncAgentStream(reconnect: true, forceReplace: true)
        }
    }

    private var inAgentUI: Bool { nav.agentMode || nav.path.contains(.agentSessions) }

    private func handleChatVisibleChange(_: Bool, _ visible: Bool) {
        workspace.setChatVisible(visible)
    }

    private func handleCacheScopeChange(_ old: String?, _ new: String?) {
        if old != nil {
            nav.resetConversations()
            preferences.selectedAgentID = nil
            workspace.select(nil)
            // Do not carry subscriptions for the old workspace into the new stream.
            agents.stop()
            agents.select(nil)
        }
        if old != nil || new != nil {
            agents.invalidateCachedTranscripts(waitForScope: new == nil)
            if new != nil { syncAgentStream() }
        }
    }

    private func configureLifecycle() {
        agents.installNotifier()
        agents.onUnauthorized = {
            Task {
                await workspace.refresh()
                if workspace.connection == .connected { agents.reconnect(force: true) }
            }
        }
        nav.onSelectSplitBot = { botID in
            preferences.selectedAgentID = botID
            workspace.select(botID)
        }
        AgentNotifier.shared.activeBotID = { nav.rootTab != .bot || nav.path.last == .library ? nil : (nav.currentBotID ?? workspace.selectedBotID) }
        AgentNotifier.shared.onOpenBot = { botID in
            guard model.workspace === workspace else { return }
            mainBotOpened = true
            nav.selectTab(.bot, target: botID)
            if workspace.selectedBotID == botID { preferences.selectedAgentID = botID }
        }
        AgentNotifier.shared.onOpenCliSession = { key in
            guard model.workspace === workspace else { return }
            mainBotOpened = true
            nav.selectTab(.agent, target: key)
        }
        workspace.onNotify = { title, body, botID, kind in
            AgentNotifier.shared.notifyBot(title: title, body: body, botID: botID, kind: kind)
        }
        #if DEBUG
        if ProcessInfo.processInfo.environment["NEXBOT_FIXTURE_AUTOLOGIN_ACCOUNT"] == nil {
            Task { _ = await AgentNotifier.requestAuthorization() }
        }
        #else
        Task { _ = await AgentNotifier.requestAuthorization() }
        #endif
        syncAgentStream()
        openMainBotIfNeeded()
    }

    private func openMainBotIfNeeded() {
        guard workspace.state != nil, !mainBotOpened else { return }
        mainBotOpened = true
        let hasFocusedTarget = workspace.bots.contains { workspace.conversation(for: $0.id).focusedMessageID != nil }
        guard nav.rootTab == .bot, nav.path.isEmpty, !hasFocusedTarget else { return }
        guard let main = workspace.bots.first(where: \.isMain) else { return }
        preferences.selectedAgentID = main.id
        workspace.select(main.id)
        if sizeClass == .regular {
            nav.path = []
        } else {
            nav.path = [.chat(main.id)]
        }
    }

    private func pollUpdates() async {
        guard scenePhase == .active, !updater.isStoreDistribution else { return }
        while !Task.isCancelled {
            if let offer = await updater.checkIfDue(workspace.client), offer.version != skipped {
                update = offer
            }
            try? await Task.sleep(for: .seconds(5 * 60))
        }
    }

    /// Pushing a session hides the list, so only the persistent root owns the phone's stream.
    private func syncAgentStream(reconnect: Bool = false, forceReplace: Bool = false) {
        if !agents.notificationsOn && (!inAgentUI || scenePhase == .background) {
            agents.suspend(background: scenePhase == .background)
        } else if workspace.contentCacheScope != nil {
            agents.start()
            if reconnect { agents.reconnect(force: forceReplace) }
        }
    }
}

/// Banner for Core connection state, e.g. 正在重新同步….
struct NoticeBanner: View {
    let text: String
    var body: some View {
        HStack(spacing: 8) {
            ProgressView()
            Text(text).font(.footnote).foregroundStyle(Theme.muted)
        }
        .padding(.horizontal, 14).padding(.vertical, 7)
        .iosToneFloatingSurface(Capsule())
        .frame(maxWidth: .infinity).padding(.vertical, 4)
    }
}
