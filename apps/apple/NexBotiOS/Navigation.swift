import SwiftUI
import Observation
import NexClientKit

/// Categories of the Settings screen (index list pushing into each category detail screen).
enum SettingsCategory: String, CaseIterable, Hashable {
    case account = "账号与登录设备", model = "模型", memory = "长期记忆", team = "协作", stats = "用量统计", connectors = "连接器", secrets = "密钥", devices = "设备", about = "关于"
    var icon: String {
        switch self { case .account: "person"; case .model: "key"; case .memory: "sparkles"; case .team: "network"; case .stats: "chart.bar.xaxis"; case .connectors: "powerplug"; case .secrets: "lock"; case .devices: "cpu"; case .about: "info.circle" }
    }
}

/// Tabs of the agent detail screen.
enum AgentDetailTab: String, CaseIterable { case work = "工作", settings = "设置" }

/// Navigation of the connected app, shared (as an environment object) so any view can drive it.
/// Root is the contacts list; chats, the approvals list, settings and the other pages are pushed on top.
@MainActor @Observable
final class Navigation {
    enum RootTab: String, CaseIterable, Hashable { case bot = "Bot", agent = "Agent", me = "我的" }
    enum Route: Hashable { case chat(String), approvals, settings, settingsCategory(SettingsCategory), agentDetail(String), file(bot: String, target: ChatFileTarget), todos, library, agentSessions }
    var selectedTodo: String?
    /// Optional `document:<id>` / `memory:<id>` opened from a reply's reference card.
    var libraryItemID: String?
    var path: [Route] = []
    /// Top-level three-tab root navigation (`Bot` / `Agent` / `我的`), aligned with Web/Android and Mac.
    var rootTab: RootTab = .bot
    /// Whether the iPad regular-width left 3-tab rail is expanded (persisted under `nexbot.navRail`).
    static let navRailKey = "nexbot.navRail"
    var sideRailOpen = UserDefaults.standard.string(forKey: Navigation.navRailKey) != "0" {
        didSet { UserDefaults.standard.set(sideRailOpen ? "1" : "0", forKey: Navigation.navRailKey) }
    }
    var agentMode: Bool {
        get { rootTab == .agent }
        set { rootTab = newValue ? .agent : .bot }
    }
    /// Whether iPad split-view is active (contacts in sidebar, active chat at detail root).
    var isSplit = false
    /// Callback wired by ConnectedView to switch the split-view detail root cleanly.
    var onSelectSplitBot: ((String) -> Void)?
    /// The account menu sheet.
    var showMenu = false
    /// The last selected Settings category (kept for deep links & debug hooks).
    var settingsCategory = SettingsCategory.account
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

    /// Switches top-level root tabs (`Bot`, `Agent`, `我的`) and returns to that tab's root.
    func selectTab(_ tab: RootTab) {
        showMenu = false
        if rootTab != tab {
            rootTab = tab
            path = []
        } else if !path.isEmpty {
            path = []
        }
    }

    /// Pushes a route unless it is already on top.
    func push(_ route: Route) { showMenu = false; if path.last != route { path.append(route) } }
    func openChat(_ botID: String) {
        showMenu = false
        if isSplit {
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
        libraryItemID = itemID
        push(.library)
    }
    func openSettings(for destination: TaskAskConnectDestination) {
        switch destination {
        case .model: openSettings(.model)
        case .secrets: openSettings(.secrets)
        case .devices: openSettings(.devices)
        case .connectors: openSettings(.connectors)
        }
    }
    /// Pushes the agent detail screen at the requested tab.
    func openAgentDetail(_ botID: String, tab: AgentDetailTab = .work) { detailTab = tab; push(.agentDetail(botID)) }
    /// Pushes the Settings index (when `category` is nil) or pushes directly into a Settings category
    /// with the Settings index underneath so Back returns to the index list.
    func openSettings(_ category: SettingsCategory? = nil) {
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
        if path.last != .settings { path.append(.settings) }
        path.append(.settingsCategory(category))
    }

    /// The screen for a route. Kept here so the route table has one owner.
    @ViewBuilder
    func destination(for route: Route, model: AppModel, workspace: WorkspaceStore, agents: CliAgentsModel) -> some View {
        switch route {
        case .chat(let id):
            if id == workspace.financeBotID {
                FinanceTopicsView(workspace: workspace, botID: id, onOpenDetail: { self.openAgentDetail(id) })
            } else {
                ChatView(workspace: workspace, botID: id)
            }
        case .approvals: ApprovalsView(workspace: workspace)
        case .todos:
            TodosView(workspace: workspace, selected: Bindable(self).selectedTodo) { id in workspace.select(id); self.openChat(id) }
                .navigationTitle("待办")
                .navigationBarTitleDisplayMode(.inline)
                .toolbarRole(.editor)
                .toolbar(.visible, for: .navigationBar)
                .toolbarBackground(Theme.background, for: .navigationBar)
        case .library:
            MemoryLibraryView(workspace: workspace, initialItemID: libraryItemID) {
                self.libraryItemID = nil
                if self.path.last == .library { self.path.removeLast() }
            }
            .navigationBarBackButtonHidden()
            .toolbar(.hidden, for: .navigationBar)
        case .agentSessions:
            AgentSessionsView(model: agents, workspace: workspace, openModelSettings: { self.openSettings(.model) }) { id in workspace.select(id); self.openChat(id) }
                .navigationTitle("NexAgent")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar(.visible, for: .navigationBar)
        case .settings: SettingsView(model: model, workspace: workspace)
        case .settingsCategory(let category): SettingsDetailView(model: model, workspace: workspace, category: category)
        case .agentDetail(let id): AgentDetailView(workspace: workspace, botID: id)
        case .file(let bot, let target): ChatFileReader(workspace: workspace, botID: bot, target: target).navigationTitle("文件预览").navigationBarTitleDisplayMode(.inline)
        }
    }
}
