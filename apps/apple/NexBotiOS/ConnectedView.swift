import SwiftUI
import NexClientKit

/// The connected app: three top-level tabs (Bot / Agent / 我的) at the root, detail views pushed on top.
struct ConnectedView: View {
    let model: AppModel
    let workspace: WorkspaceStore

    @Environment(\.openFirstAssistant) private var openFirstAssistant

    var body: some View {
        ConnectedWorkspace(model: model, workspace: workspace, openFirstAssistant: openFirstAssistant)
            .id(ObjectIdentifier(workspace))
    }
}

private struct ConnectedWorkspace: View {
    let model: AppModel
    let workspace: WorkspaceStore
    @State private var nav: Navigation
    @State private var awaitingFirstAssistant: Bool
    @State private var preferences = ContactPreferences()
    @State private var updater = IOSAppUpdater()
    @State private var update: ClientUpdateOffer?
    @Environment(\.scenePhase) private var scenePhase
    @AppStorage("nexbot.skippedUpdate") private var skipped = ""
    @AppStorage("nexbot.liveActivity") private var liveActivity = true
    @State private var agents: CliAgentsModel
    @State private var activityReady = false
    @Environment(\.openURL) private var openURL

    init(model: AppModel, workspace: WorkspaceStore, openFirstAssistant: Bool) {
        self.model = model
        self.workspace = workspace
        let agents = CliAgentsModel(client: { workspace.client }, cacheScope: { workspace.agentWorkspaceScope })
        agents.tracksWaitingSnapshot = AgentSessionLayout.isPhone
        agents.setNotifications(false, persist: false)
        _agents = State(initialValue: agents)
        let navigation = Navigation(workspace: workspace, agents: agents)
        if openFirstAssistant, let id = workspace.firstCreatedBotID { navigation.openChat(id) }
        _awaitingFirstAssistant = State(initialValue: openFirstAssistant && workspace.firstCreatedBotID == nil && workspace.state == nil)
        _nav = State(initialValue: navigation)
    }

    private var chatVisible: Bool {
        guard nav.groupTarget == nil else { return false }
        if case .file? = nav.path.last { return false }
        return nav.rootTab == .bot && (nav.isSplit ? nav.path.isEmpty : nav.currentBotID != nil)
    }

    private func openGeneralSettings() {
        if !nav.regularWidth && nav.rootTab == .agent {
            nav.rootTab = .me
        }
        nav.openSettings(.general, direct: true)
    }

    var body: some View {
        lifecycleBoundContacts
            .background { CollaborationFollower(workspace: workspace) }
            .background {
                if activityReady && model.workspace === workspace {
                    AgentActivityObserver(workspace: workspace, agents: agents, session: model.credential?.sessionId)
                }
            }
            .environment(workspace)
            .environment(nav)
            .environment(preferences)
            .environment(updater)
            .modifier(DailyTodoPresentation(workspace: workspace) { id in
                nav.rootTab = .bot
                nav.selectedTodo = id
                nav.push(.todos)
            })
            .modifier(CompanionsUndoToastModifier {
                openGeneralSettings()
            })
            .onReceive(NotificationCenter.default.publisher(for: .nexOpenGeneralSettings)) { _ in
                openGeneralSettings()
            }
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
            .onChange(of: model.credential?.sessionId) { _, _ in syncPush() }
            .onAppear(perform: configureLifecycle)
            .onChange(of: workspace.state?.sync.bootId) { _, _ in syncPush() }
            .onChange(of: workspace.state?.sync.coreId) { _, _ in syncPush() }
            .onChange(of: workspace.state?.apnsTopic) { _, _ in syncPush() }
            .onChange(of: workspace.state?.apnsRegistered) { _, _ in syncPush() }
            .onChange(of: workspace.state?.apnsDeliveryIssue) { _, _ in syncPush() }
            .onChange(of: workspace.connection) { previous, next in
                syncPush(reconnected: previous != .connected && next == .connected)
            }
            .onChange(of: workspace.bots.map(\.id)) { _, _ in syncPush() }
            .onChange(of: workspace.state != nil) { _, loaded in
                guard loaded, awaitingFirstAssistant else { return }
                awaitingFirstAssistant = false
                guard nav.path.isEmpty, nav.rootTab == .bot, nav.groupTarget == nil,
                      let id = workspace.firstCreatedBotID else { return }
                nav.openChat(id)
            }
            .onDisappear {
                if model.workspace !== workspace {
                    agents.stop()
                    if AgentNotifier.shared.connectedWorkspace === workspace {
                        RemoteNotifications.shared.stop()
                        AgentActivity.shared.stop()
                        AgentNotifier.shared.disconnect()
                    }
                }
            }
    }

    private var sceneBoundContacts: some View {
        agentStreamBoundContacts
            .onChange(of: scenePhase, initial: false, handleScenePhaseChange)
            .onChange(of: RemoteNotifications.shared.effectiveCliEnabled, initial: true, handleNotificationsChange)
            .onChange(of: liveActivity, initial: false, handleLiveActivityChange)
    }

    private var agentStreamBoundContacts: some View {
        workspaceBoundContacts
            .onChange(of: nav.rootTab) { awaitingFirstAssistant = false }
            .onChange(of: nav.path) { _, next in
                awaitingFirstAssistant = false
                if !next.contains(.library) { nav.libraryItemID = nil }
            }
    }

    private var workspaceBoundContacts: some View {
        ContactsView(model: model, workspace: workspace, agents: agents, nav: nav)
            .task(id: workspace.connection) { syncAgentStream() }
            .onChange(of: chatVisible, initial: true, handleChatVisibleChange)
            .onChange(of: workspace.agentWorkspaceScope, initial: false, handleCacheScopeChange)
            .onChange(of: workspace.managedDevices, initial: true) { _, next in
                agents.syncManagedDevices(next)
            }
    }

    private func handleScenePhaseChange(_ previous: ScenePhase, _ next: ScenePhase) {
        if next == .active {
            workspace.handleForegroundResume(fromBackground: previous == .background)
            RemoteNotifications.shared.handleForegroundResume(fromBackground: previous == .background)
        }
        syncAgentStream(reconnect: previous == .background && next == .active)
    }

    private func handleNotificationsChange(_: Bool, _ on: Bool) {
        agents.setNotifications(on, persist: false)
        syncAgentStream()
    }

    private func handleLiveActivityChange(_: Bool, _ on: Bool) {
        RemoteNotifications.shared.setLiveActivityEnabled(on)
    }

    private func handleTokenChange(_ old: String?, _ new: String?) {
        if new == nil {
            agents.stop()
            if AgentNotifier.shared.connectedWorkspace === workspace { AgentActivity.shared.stop() }
            return
        }
        if old != nil, old != new {
            syncPush()
            syncAgentStream(reconnect: true, forceReplace: true)
        }
    }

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

    private func syncPush(reconnected: Bool = false) {
        guard model.workspace === workspace,
              AgentNotifier.shared.connectedWorkspace === workspace, let session = model.credential?.sessionId else { return }
        AgentNotifier.shared.ready(session: session)
        NotificationActionRunner.shared.restorePendingDrafts(for: workspace, sessionID: session)
        RemoteNotifications.shared.connect(
            workspace,
            sessionID: session,
            liveActivityEnabled: liveActivity,
            reconnected: reconnected
        )
        agents.setNotifications(RemoteNotifications.shared.effectiveCliEnabled, persist: false)
    }

    private func configureLifecycle() {
        guard model.workspace === workspace else { return }
        let notifier = AgentNotifier.shared
        if let previous = notifier.connectedWorkspace, previous !== workspace {
            RemoteNotifications.shared.stop()
            AgentActivity.shared.stop()
            notifier.disconnect()
        }
        notifier.connectedWorkspace = workspace
        workspace.prepareMessages = { messages in
            await ReplyPresentation.prepare(messages.reversed().lazy.filter { !$0.isFromUser }.map(\.content))
        }
        agents.prepareReplies = { await ReplyPresentation.prepareMarkdown($0) }
        // Only mount the observer after retiring the previous workspace's activity.
        activityReady = true
        agents.installNotifier()
        agents.onSessionRekey = { oldKey, newKey in
            AgentDrafts.adopt(from: oldKey, to: newKey)
        }
        agents.onWorkspaceCleared = {
            AgentSendStore.shared.resetWorkspace()
            AgentDrafts.clearTransientWorkspace()
        }
        agents.onSessionDeleted = { key in
            AgentSendStore.shared.removeSession(key)
            AgentDrafts.removeSession(key)
            AgentNotifier.shared.withdrawDelivered(NotificationWithdrawPayload(sessions: [key]))
        }
        agents.onRequestResolved = { _, id in
            AgentNotifier.shared.withdrawDelivered(NotificationWithdrawPayload(requests: [id]))
        }
        agents.onSessionSeen = { key in
            AgentNotifier.shared.withdrawDelivered(NotificationWithdrawPayload(sessions: [key]))
        }
        workspace.onWithdrawNotifications = { requestIDs, botIDs in
            AgentNotifier.shared.withdrawDelivered(NotificationWithdrawPayload(requests: requestIDs, bots: botIDs))
        }
        agents.onUnauthorized = { [weak agents, weak workspace] in
            Task {
                guard let workspace else { return }
                await workspace.refresh()
                if workspace.connection == .connected { agents?.reconnect(force: true) }
            }
        }
        nav.onSelectSplitBot = { botID in
            preferences.selectedAgentID = botID
            workspace.select(botID)
        }
        AgentNotifier.shared.activeBotID = {
            guard nav.groupTarget == nil, !nav.showMenu, nav.rootTab == .bot else { return nil }
            let activeID: String?
            if nav.isSplit {
                if nav.path.isEmpty {
                    activeID = preferences.selectedAgentID.flatMap { id in workspace.bots.contains(where: { $0.id == id }) ? id : nil }
                        ?? workspace.selectedBotID.flatMap { workspace.bot($0)?.id }
                        ?? workspace.bots.first?.id
                } else if case .chat(let id)? = nav.path.last {
                    activeID = id
                } else {
                    activeID = nil
                }
            } else if case .chat(let id)? = nav.path.last {
                activeID = id
            } else {
                activeID = nil
            }
            guard let activeID else { return nil }
            // Finance bot's root view without an open topic is a topic list, not an active conversation.
            if activeID == workspace.financeBotID && nav.openTopics[activeID] == nil {
                return nil
            }
            return activeID
        }
        AgentNotifier.shared.currentNotificationPreference = {
            RemoteNotifications.shared.hasLoadedPreference ? RemoteNotifications.shared.preference : nil
        }
        AgentNotifier.shared.onOpenWaiting = { target in
            guard model.workspace === workspace, UIDevice.current.userInterfaceIdiom == .phone else { return false }
            nav.groupTarget = nil
            nav.showMenu = false
            nav.inbox.current = nil
            nav.inbox.boardOpen = nil
            agents.start()
            nav.inbox.notification = target
            return true
        }
        AgentNotifier.shared.onOpenBot = { botID in
            guard model.workspace === workspace else { return }
            AgentNotifier.shared.withdrawDelivered(NotificationWithdrawPayload(bots: [botID]))
            nav.inbox.notification = nil
            nav.inbox.current = nil
            nav.inbox.boardOpen = nil
            nav.groupTarget = nil
            nav.selectTab(.bot, target: botID)
            if workspace.selectedBotID == botID { preferences.selectedAgentID = botID }
        }
        AgentNotifier.shared.onOpenCliSession = { key in
            guard model.workspace === workspace else { return }
            AgentNotifier.shared.withdrawDelivered(NotificationWithdrawPayload(sessions: [key]))
            nav.inbox.notification = nil
            nav.inbox.current = nil
            nav.inbox.boardOpen = nil
            nav.groupTarget = nil
            agents.start()
            nav.selectTab(.agent, target: key)
            if agents.selectedKey == key { agents.refreshForNotification(key) }
        }
        workspace.onNotifyDetails = { [weak model, weak workspace] title, body, botID, kind, details in
            guard let workspace, model?.workspace === workspace else { return }
            guard RemoteNotifications.shared.allowsLocalBotNotification(botID: botID, kind: kind) else { return }
            AgentNotifier.shared.notifyBot(title: title, body: body, botID: botID, kind: kind, details: details)
        }
        Task {
            #if DEBUG
            guard ProcessInfo.processInfo.environment["NEXBOT_FIXTURE_AUTOLOGIN_ACCOUNT"] == nil else { return }
            #endif
            _ = await AgentNotifier.requestAuthorization()
            RemoteNotifications.shared.refreshAuthorization()
            syncPush()
        }
        syncPush()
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
    /// Keep it running while the app is foregrounded so hot NexAgent sessions prefetch on launch.
    private func syncAgentStream(reconnect: Bool = false, forceReplace: Bool = false) {
        if !agents.notificationsOn && scenePhase == .background {
            agents.suspend(background: true)
        } else if workspace.agentWorkspaceScope != nil {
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
