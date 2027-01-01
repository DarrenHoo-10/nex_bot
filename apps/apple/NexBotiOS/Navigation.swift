import SwiftUI
import Observation
import NexClientKit

/// Categories of the Settings screen (index list pushing into each category detail screen).
enum SettingsCategory: String, CaseIterable, Hashable {
    case general = "通用", notifications = "通知", account = "账号与登录设备", model = "模型", library = "知识库", team = "协作", stats = "用量统计", connectors = "连接器", secrets = "密钥", devices = "设备", about = "关于"
    var icon: String {
        switch self { case .general: "slider.horizontal.3"; case .notifications: "bell"; case .account: "person"; case .model: "key"; case .library: "books.vertical"; case .team: "network"; case .stats: "chart.bar.xaxis"; case .connectors: "powerplug"; case .secrets: "lock"; case .devices: "cpu"; case .about: "info.circle" }
    }
}

/// Tabs of the agent detail screen.
enum AgentDetailTab: String, CaseIterable { case work = "工作", settings = "设置" }

/// Navigation of the connected app, shared (as an environment object) so any view can drive it.
/// Root is the contacts list; chats, the approvals list, settings and the other pages are pushed on top.
@MainActor @Observable
final class Navigation {
    let inbox = PhoneWaitingInbox()
    enum RootTab: String, CaseIterable, Hashable { case bot = "Bot", agent = "Agent", me = "我的" }
    enum Route: Hashable { case chat(String), approvals, settings, settingsCategory(SettingsCategory), agentDetail(String), file(bot: String, target: ChatFileTarget), todos, library, agentSessions }
    var groupTarget: NativeGroupTarget?
    var selectedTodo: String?
    var composerFocusBotID: String?
    /// Optional `document:<id>` / `memory:<id>` opened from a reply's reference card.
    var libraryItemID: String?
    /// Optional secret item deep-link when opening Settings -> 密钥 from a saved card.
    var secretFocusItemID: String?
    var secretFocusNonce = 0
    /// Active in-place topic / external group conversation per Bot, shared between `ChatView` and `AgentDetailView`.
    var openTopics: [String: String] = [:]
    var path: [Route] = []
    // Keep at most the most recent ordinary phone chat mounted. Inactive tabs
    // cannot mutate the active navigation path during a transition.
    private var parkedChat: Route?
    func phonePath(_ tab: RootTab) -> Binding<[Route]> {
        Binding(get: {
            if self.rootTab == tab { return self.path }
            if tab == .bot, let route = self.parkedChat { return [route] }
            return []
        }, set: { newPath in
            if self.rootTab == tab { self.path = newPath }
        })
    }
    /// Top-level three-tab root navigation (`Bot` / `Agent` / `我的`), aligned with Web/Android and Mac.
    var newSessionRequest = 0
    private(set) var lastWorkspace: RootTab = .bot
    var rootTab: RootTab = .bot {
        willSet {
            guard newValue != rootTab else { return }
            if rootTab != .me { lastWorkspace = rootTab }
            // Capture before SwiftUI removes the detail and closes its subscription.
            let scope = workspace.agentWorkspaceScope
            switch rootTab {
            case .bot:
                history.leave(.bot, detail: chatID, scope: scope)
                parkedChat = nil
                if !regularWidth, scope != nil, case .chat(let id)? = path.last,
                   id != workspace.financeBotID, workspace.bot(id) != nil {
                    parkedChat = .chat(id)
                }
            case .agent:
                history.leave(.agent, detail: agents.selectedKey, scope: scope) { agents.isSessionOpen($0) }
                agents.pendingNavigationKey = nil
            case .me: break
            }
            stackID = UUID()
            path = []
        }
    }
    private let workspace: WorkspaceStore
    let agents: CliAgentsModel
    private var history = ConversationTabHistory()
    /// The Agent list is unmounted while another tab is in front. Its grouped directory waits here for the return.
    @ObservationIgnored private(set) var agentDirectory = AgentSessionList.DirectoryCache()
    /// An Agent detail uses an item destination local to the list, outside `path`.
    private(set) var stackID = UUID()

    init(workspace: WorkspaceStore, agents: CliAgentsModel) {
        self.workspace = workspace
        self.agents = agents
    }
    var agentMode: Bool {
        get { rootTab == .agent }
        set { rootTab = newValue ? .agent : .bot }
    }
    /// iPad keeps Bot and Agent directories in the sidebar. The library has its own shelf.
    var regularWidth = false
    var isSplit: Bool { regularWidth && !path.contains(.library) }
    /// Callback wired by ConnectedView to switch the split-view detail root cleanly.
    var onSelectSplitBot: ((String) -> Void)?
    /// The account menu sheet.
    var showMenu = false
    /// The last selected Settings category (kept for deep links & debug hooks).
    var settingsCategory = SettingsCategory.general
    /// The tab AgentDetailView shows.
    var detailTab = AgentDetailTab.work

    /// The agent of the chat (or its detail screen) on top of the stack.
    var currentBotID: String? {
        switch path.last {
        case .chat(let id)?, .agentDetail(let id)?, .file(let id, _)?: id
        default: nil
        }
    }

    // MARK: Router

    private var chatID: String? {
        for case .chat(let id) in path.reversed() { return id }
        return nil
    }

    /// A refreshed directory can invalidate a detail after it was restored.
    var missingConversation: Bool {
        switch rootTab {
        case .bot:
            guard workspace.state != nil, let chatID else { return false }
            return workspace.bot(chatID) == nil
        case .agent:
            guard path.isEmpty, agents.loaded, let key = agents.selectedKey,
                  !CliLaunches.isLaunchKey(key) else { return false }
            if agents.deletedKeys.contains(key) || agents.workbenchMeta[key]?.deleted == true { return true }
            return agents.isSessionOpen(key) && !agents.sessions.contains { $0.key == key }
        case .me: return false
        }
    }

    /// Retapping the active tab pops to its list. A notification replaces any return target.
    func selectTab(_ tab: RootTab, target: String? = nil) {
        showMenu = false
        if rootTab == tab, target == nil {
            path = []
            if tab == .agent {
                agents.pendingNavigationKey = nil
                stackID = UUID()
            }
            return
        }
        rootTab = tab
        path = []
        let scope = workspace.agentWorkspaceScope
        switch tab {
        case .bot:
            if let id = history.resume(.bot, scope: scope, explicit: target, available: { id in
                workspace.bot(id) != nil || (target != nil && workspace.state == nil)
            }) {
                if target != nil {
                    closeTopic(botID: id)
                    workspace.openLatestChat(botID: id)
                } else {
                    workspace.select(id)
                }
                openChat(id, clearTopic: target != nil)
            }
        case .agent:
            let explicit = target ?? agents.pendingNavigationKey
            let key = history.resume(.agent, scope: scope, explicit: explicit) { key in
                if explicit != nil && !agents.loaded { return true }
                guard agents.isScopeAuthorized, let session = agents.sessions.first(where: { $0.key == key }),
                      !agents.isDeleted(session), !agents.pendingRemovalKeys.contains(key) else { return false }
                return explicit != nil || !agents.isArchived(session)
            }
            if let key {
                if agents.selectedKey != key { agents.select(key) }
            } else if explicit != nil {
                stackID = UUID()
            }
            agents.pendingNavigationKey = key
        case .me: break
        }
    }

    func resetConversations() {
        history = ConversationTabHistory()
        agentDirectory = AgentSessionList.DirectoryCache()
        parkedChat = nil
        groupTarget = nil
        openTopics.removeAll()
        path = []
        stackID = UUID()
        agents.pendingNavigationKey = nil
        composerFocusBotID = nil
    }

    func openTopic(botID: String, topicID: String) {
        openTopics[botID] = topicID
        if regularWidth {
            onSelectSplitBot?(botID)
            if path.last == .agentDetail(botID) {
                path.removeLast()
            } else if !path.isEmpty {
                path = []
            }
        } else {
            let previousRoute = path.count >= 2 ? path[path.count - 2] : nil
            if path.last == .agentDetail(botID), previousRoute == .chat(botID) {
                path.removeLast()
            } else {
                workspace.select(botID)
                path = [.chat(botID)]
            }
        }
    }

    /// A decision belongs to the originating chat, even when opened from the Agent board.
    func openWaitingDispatch(_ item: WaitingItem) -> Bool {
        guard let source = item.dispatchSource(workspace) else { return false }
        let botID = source.bot.id
        let feed = workspace.collaborations
        selectTab(.bot, target: botID)
        if let work = feed.byID[source.id] {
            feed.jump = work
            if let group = work.group { groupTarget = NativeGroupTarget(id: group.id) }
        } else {
            // Attention can arrive before the first collaboration snapshot.
            let scope = workspace.agentWorkspaceScope
            Task {
                await feed.load(.bot(botID), client: workspace.client)
                guard workspace.agentWorkspaceScope == scope, rootTab == .bot, currentBotID == botID,
                      groupTarget == nil, let work = feed.byID[source.id], work.botId == botID else { return }
                feed.jump = work
                if let group = work.group { groupTarget = NativeGroupTarget(id: group.id) }
            }
        }
        return true
    }

    func closeTopic(botID: String) {
        openTopics.removeValue(forKey: botID)
    }

    /// Pushes a route unless it is already on top.
    func push(_ route: Route) { showMenu = false; if path.last != route { path.append(route) } }
    func openChat(_ botID: String, clearTopic: Bool = true) {
        showMenu = false
        if clearTopic { closeTopic(botID: botID) }
        rootTab = .bot
        if regularWidth {
            onSelectSplitBot?(botID)
            path = []
        } else {
            path = [.chat(botID)]
        }
    }
    /// Connectors and devices are Settings categories, not pages of their own.
    func openConnectors() { openSettings(.connectors) }
    func openDevices() { openSettings(.devices) }
    /// Opens the knowledge library, optionally directly on a specific `document:<id>` or `memory:<id>` item.
    func openLibrary(itemID: String? = nil) {
        showMenu = false
        libraryItemID = itemID
        if let index = path.firstIndex(of: .library) {
            if index + 1 < path.count {
                path.removeSubrange((index + 1)...)
            }
        } else {
            path.append(.library)
        }
    }
    func openSettings(for destination: TaskAskConnectDestination) {
        switch destination {
        case .model: openSettings(.model)
        case .secrets: openSettings(.secrets)
        case .devices: openSettings(.devices)
        case .connectors: openSettings(.connectors)
        }
    }
    func openSecretsVault(_ itemID: String? = nil) {
        secretFocusItemID = itemID
        secretFocusNonce += 1
        openSettings(.secrets, direct: true)
    }
    /// Pushes the agent detail screen at the requested tab.
    func openAgentDetail(_ botID: String, tab: AgentDetailTab = .work) { detailTab = tab; push(.agentDetail(botID)) }
    /// Pushes the Settings index (when `category` is nil) or pushes directly into a Settings category
    /// with the Settings index underneath so Back returns to the index list (unless `direct` is true).
    func openSettings(_ category: SettingsCategory? = nil, direct: Bool = false) {
        showMenu = false
        guard let category else {
            if case .settingsCategory? = path.last {
                path.removeLast()
                if path.last != .settings { path.append(.settings) }
            } else if path.last != .settings {
                path.append(.settings)
            }
            return
        }
        settingsCategory = category
        if case .settingsCategory(let current)? = path.last {
            if current != category { path[path.count - 1] = .settingsCategory(category) }
            return
        }
        if !direct && path.last != .settings { path.append(.settings) }
        path.append(.settingsCategory(category))
    }
}
