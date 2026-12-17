import SwiftUI
import NexClientKit

/// The connected app: three top-level tabs (Bot / Agent / 我的) at the root, detail views pushed on top.
struct ConnectedView: View {
    let model: AppModel
    let workspace: WorkspaceStore
    @State private var nav = Navigation()
    @State private var preferences = ContactPreferences()
    @State private var updater = IOSAppUpdater()
    @State private var update: ClientUpdateOffer?
    @Environment(\.scenePhase) private var scenePhase
    @AppStorage("nexbot.skippedUpdate") private var skipped = ""
    @State private var agents: CliAgentsModel
    @Environment(\.openURL) private var openURL

    init(model: AppModel, workspace: WorkspaceStore) {
        self.model = model
        self.workspace = workspace
        _agents = State(initialValue: CliAgentsModel(client: { workspace.client }, cacheScope: { workspace.contentCacheScope }))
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
            .onChange(of: workspace.state?.sync.bootId) { _, _ in syncPush() }
            .onDisappear {
                if model.workspace !== workspace {
                    agents.stop()
                    RemoteNotifications.shared.stop()
                    AgentNotifier.shared.disconnect()
                }
            }
    }

    private var sceneBoundContacts: some View {
        agentStreamBoundContacts
            .onChange(of: scenePhase, initial: false, handleScenePhaseChange)
            .onChange(of: agents.notificationsOn, initial: false, handleNotificationsChange)
    }

    private var agentStreamBoundContacts: some View {
        workspaceBoundContacts
            .onChange(of: nav.rootTab, initial: false, handleNavTabChange)
            .onChange(of: nav.path, initial: false, handleNavPathChange)
    }

    private var workspaceBoundContacts: some View {
        ContactsView(model: model, workspace: workspace, agents: agents, nav: nav)
            .task(id: workspace.connection) { syncAgentStream() }
            .onChange(of: chatVisible, initial: true, handleChatVisibleChange)
            .onChange(of: workspace.contentCacheScope, initial: false, handleCacheScopeChange)
    }

    private func handleScenePhaseChange(_ previous: ScenePhase, _ next: ScenePhase) {
        if next == .active { RemoteNotifications.shared.refreshAuthorization() }
        syncAgentStream(reconnect: previous == .background && next == .active)
    }

    private func handleNotificationsChange(_: Bool, _ on: Bool) {
        RemoteNotifications.shared.setCliEnabled(on)
        syncAgentStream()
    }

    private func handleTokenChange(_ old: String?, _ new: String?) {
        if new == nil { agents.stop(); return }
        if old != nil, old != new {
            syncPush()
            syncAgentStream(reconnect: true, forceReplace: true)
        }
    }

    private func handleNavTabChange(_: Navigation.RootTab, _: Navigation.RootTab) {
        syncAgentStream()
    }

    private func handleNavPathChange(_: [Navigation.Route], _ next: [Navigation.Route]) {
        if !next.contains(.library) { nav.libraryItemID = nil }
        syncAgentStream()
    }

    private func handleChatVisibleChange(_: Bool, _ visible: Bool) {
        workspace.setChatVisible(visible)
    }

    private func handleCacheScopeChange(_ old: String?, _ new: String?) {
        if old != nil || new != nil {
            agents.invalidateCachedTranscripts(waitForScope: new == nil)
            if new != nil { syncAgentStream() }
        }
    }

    private func syncPush() {
        guard model.workspace === workspace, workspace.state != nil, let session = model.credential?.sessionId else { return }
        AgentNotifier.shared.ready(session: session)
        RemoteNotifications.shared.connect(workspace, cliEnabled: agents.notificationsOn)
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
            nav.rootTab = .bot
            preferences.selectedAgentID = botID
            workspace.showLatest(botID: botID)
            workspace.select(botID)
            nav.openChat(botID)
        }
        AgentNotifier.shared.onOpenCliSession = { key in
            nav.rootTab = .agent
            nav.path = []
            agents.start()
            agents.select(key)
            agents.pendingNavigationKey = key
        }
        workspace.onNotify = { title, body, botID, kind in
            let push = RemoteNotifications.shared
            if kind == "reply" && push.enabled && !push.replyBotIDs.contains(botID) { return }
            AgentNotifier.shared.notifyBot(title: title, body: body, botID: botID, kind: kind)
        }
        Task {
            _ = await AgentNotifier.requestAuthorization()
            syncPush()
        }
        syncAgentStream()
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
        let inAgentUI = nav.agentMode || nav.path.contains(.agentSessions)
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
