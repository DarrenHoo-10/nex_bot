import SwiftUI
import AppKit
import NexClientKit

/// Tabs of the right "助手详情" column. 资料 was removed; its source stays in `InspectorMemoryTab.swift`, unreferenced.
enum InspectorTab: String, CaseIterable { case work = "工作", settings = "设置" }

/// Categories of the Settings window. Raw values double as the `@AppStorage("nexbot.settingsCategory")` value.
enum SettingsCategory: String, CaseIterable {
    case account = "账号与登录设备", model = "模型", memory = "长期记忆", team = "协作", stats = "用量统计", connectors = "连接器", secrets = "密钥", devices = "设备", about = "关于"
    static let storageKey = "nexbot.settingsCategory"
    var icon: String {
        switch self {
        case .account: "person"; case .model: "key"; case .memory: "sparkles"; case .team: "network"; case .stats: "chart.bar.xaxis"; case .connectors: "powerplug"; case .secrets: "lock"; case .devices: "cpu"; case .about: "info.circle"
        }
    }
}

/// UI-only state shared between the window, commands and menu bar. It is also the navigation router: any view can
/// call `openSettings(_:)` or `openInspector(_:)`.
@MainActor @Observable
final class UIState {
    /// Incremented by ⌘N; the composer focuses itself when it changes.
    var composerFocusTick = 0
    var inspectorVisible = true
    var inspectorTab = InspectorTab.work
    /// The left sidebar is open; closed it is an avatar-only dock. Persisted under the web key `nexbot.rail` ("0" = closed).
    static let railKey = "nexbot.rail"
    var railOpen = UserDefaults.standard.string(forKey: UIState.railKey) != "0" {
        didSet { UserDefaults.standard.set(railOpen ? "1" : "0", forKey: UIState.railKey) }
    }
    /// The far-left 3-tab navigation rail (`Bot` / `Agent` / `我的`) is open; persisted under `nexbot.navRail` ("0" = closed).
    static let navRailKey = "nexbot.navRail"
    var navRailOpen = UserDefaults.standard.string(forKey: UIState.navRailKey) != "0" {
        didSet { UserDefaults.standard.set(navRailOpen ? "1" : "0", forKey: UIState.navRailKey) }
    }
    var accountMenuOpen = false
    /// The sidebar search text; non-empty replaces the contact list with message hits.
    var contactSearch = ""
    /// Top-level three-tab navigation (`Bot`, `Agent`, `我的`) in the far-left rail.
    enum RootTab: String, CaseIterable, Hashable { case bot = "Bot", agent = "Agent", me = "我的" }
    /// One main pane at a time; switching back to NexBot restores the selected conversation.
    enum Page { case conversation, todos, library, agents, me }
    var page = Page.conversation
    var agentsVisible: Bool { page == .agents }
    var rootTab: RootTab {
        switch page {
        case .agents: .agent
        case .me: .me
        case .conversation, .todos, .library: .bot
        }
    }
    func selectTab(_ tab: RootTab) {
        accountMenuOpen = false
        switch tab {
        case .bot:
            if page == .agents || page == .me || page == .library { page = .conversation }
        case .agent:
            page = .agents
        case .me:
            page = .me
        }
    }
    func toggleMode() { page = agentsVisible ? .conversation : .agents }
    var agentTimeline = false
    var agentBoard = false
    /// The open NexAgent new-session composer target, shared between the left rail and detail pane.
    var agentComposing: AgentNewTarget?
    /// Both modes reuse the saved NexAgent width. Window constraints only affect the rendered width.
    static let railWidthKey = "nexagent.railWidth"
    static let railWidths: ClosedRange<CGFloat> = 220...520
    var railWidth: CGFloat = {
        let saved = CGFloat(UserDefaults.standard.double(forKey: UIState.railWidthKey))
        return UIState.railWidths.contains(saved) ? saved : 252
    }() {
        didSet { UserDefaults.standard.set(Double(railWidth), forKey: UIState.railWidthKey) }
    }
    /// The open composer popover (＋ menu, permission or model); DEBUG commands set it for screenshots.
    var composerMenu: ComposerMenuKind?
    /// The in-app 退出当前账号？ dialog of the main window.
    var logoutConfirmOpen = false
    /// Incremented to open the settings window.
    var settingsTick = 0
    /// Optional YYYY-MM-DD date deep-link for Settings -> 用量统计.
    var statsFocusDate: String?
    var statsFocusNonce = 0
    /// Optional `document:<id>` / `memory:<id>` deep-link when opening the knowledge library from a reply reference card.
    var libraryItemID: String?

    /// Opens the knowledge library, optionally directly on a specific `document:<id>` or `memory:<id>` item.
    func openLibrary(itemID: String? = nil) {
        libraryItemID = itemID
        page = .library
    }

    /// Opens the Settings window, optionally at a category (e.g. 模型 from the 驱动模型 pill, 连接器 from the composer).
    func openSettings(_ category: SettingsCategory? = nil) {
        accountMenuOpen = false
        if let category { UserDefaults.standard.set(category.rawValue, forKey: SettingsCategory.storageKey) }
        settingsTick += 1
    }
    func openSettings(for destination: TaskAskConnectDestination) {
        switch destination {
        case .model: openSettings(.model)
        case .secrets: openSettings(.secrets)
        case .devices: openSettings(.devices)
        case .connectors: openSettings(.connectors)
        }
    }
    func openStatsDate(_ date: String) {
        statsFocusDate = date
        statsFocusNonce += 1
        openSettings(.stats)
    }
    /// Shows the inspector at a tab (工作 after clicking a preview).
    func openInspector(_ tab: InspectorTab) { inspectorVisible = true; inspectorTab = tab }
}

/// App-wide appearance override stored in `@AppStorage("nexbot.dark")`: "system", "light" or "dark".
enum AppearanceOverride {
    static let key = "nexbot.dark"
    static func scheme(_ raw: String) -> ColorScheme? { raw == "dark" ? .dark : raw == "light" ? .light : nil }
}

/// Quitting stops the bundled executor first (without revoking the device), so no `node` child is left behind.
final class ExecutorAppDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if !flag, let main = sender.windows.first(where: { $0.identifier?.rawValue.contains("main") == true }) ?? sender.windows.first(where: { $0.canBecomeMain }) {
            main.makeKeyAndOrderFront(nil)
            sender.activate()
        }
        return true
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard LocalDeviceController.shared.isRunning else { return .terminateNow }
        Task { @MainActor in
            await LocalDeviceController.shared.shutdown()
            sender.reply(toApplicationShouldTerminate: true)
        }
        return .terminateLater
    }
}

@main
struct NexBotMacApp: App {
    @State private var model = NexBotMacApp.makeModel()
    /// DEBUG fixture runs may keep the session in memory (`NEXBOT_FIXTURE_MEMORY_CREDENTIALS=1`):
    /// the Keychain refuses access while the screen is locked (-25308).
    private static func makeModel() -> AppModel {
        #if DEBUG
        if ProcessInfo.processInfo.environment["NEXBOT_FIXTURE_MEMORY_CREDENTIALS"] == "1", LaunchOptions.current.profile?.hasPrefix("fixture-") == true {
            return AppModel(options: .current, store: InMemoryCredentialStore(), deviceName: AppModel.defaultDeviceName())
        }
        #endif
        return AppModel()
    }
    @State private var ui = UIState()
    @State private var preferences = ContactPreferences()
    @NSApplicationDelegateAdaptor(ExecutorAppDelegate.self) private var appDelegate
    @State private var device = LocalDeviceController.shared
    @AppStorage(AppearanceOverride.key) private var appearance = "system"

    var body: some Scene {
        Window("NexBot", id: "main") {
            RootView()
                .environment(model)
                .environment(ui)
                .environment(preferences)
                .environment(device)
                .preferredColorScheme(AppearanceOverride.scheme(appearance))
                .task {
                    device.attach(model)
                    #if DEBUG
                    LocalDeviceDebug.start(device: device, model: model)
                    MBDebug.start()
                    #endif
                    await model.start()
                }
        }
        .windowStyle(.hiddenTitleBar)
        .defaultSize(width: 1440, height: 960)
        .commands {
            CommandGroup(replacing: .appSettings) {
                Button("设置…") { ui.openSettings() }.keyboardShortcut(",", modifiers: .command)
            }
            CommandGroup(replacing: .newItem) {
                Button("新消息") { ui.composerFocusTick += 1 }
                    .keyboardShortcut("n", modifiers: .command)
                    .disabled(model.workspace == nil)
            }
            CommandGroup(after: .toolbar) {
                Button("在会话中查找") { NotificationCenter.default.post(name: .nexSessionFind, object: nil) }
                    .keyboardShortcut("f", modifiers: .command)
                    .disabled(model.workspace == nil)
                Button("停止当前任务") { Task { await currentConversation?.stop() } }
                    .keyboardShortcut(".", modifiers: .command)
                    .disabled(currentConversation?.canStop != true)
                Button("刷新") { Task { await model.workspace?.refresh() } }
                    .keyboardShortcut("r", modifiers: .command)
                    .disabled(model.workspace == nil)
            }
        }

        Window("设置", id: "settings") {
            SettingsView()
                .environment(model)
                .environment(ui)
                .environment(device)
                .preferredColorScheme(AppearanceOverride.scheme(appearance))
        }
        .windowResizability(.contentMinSize)
        .defaultSize(width: 1020, height: 760)

        MenuBarExtra {
            MenuBarContent()
                .environment(model)
                .environment(ui)
                .environment(device)
        } label: {
            MenuBarLabel(count: model.workspace?.pendingApprovalCount ?? 0)
        }
    }

    private var currentConversation: ConversationStore? {
        guard let ws = model.workspace, let id = ws.selectedBotID else { return nil }
        return ws.conversation(for: id)
    }
}

/// Switches between launch, login and the connected workspace.
struct RootView: View {
    @Environment(AppModel.self) private var model
    @Environment(UIState.self) private var ui
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Group {
            switch model.phase {
            case .launching:
                ProgressView().controlSize(.large).frame(maxWidth: .infinity, maxHeight: .infinity)
            case .resuming, .loggedOut:
                LoginView()
            case .connected:
                if let workspace = model.workspace {
                    MainView(workspace: workspace)
                        .environment(workspace)
                } else {
                    ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
        }
        .frame(minWidth: 760, idealWidth: 1280, minHeight: 600, idealHeight: 880)
        .background(Theme.background)
        .background(WindowSizer())
        .onChange(of: ui.settingsTick) { NSApp.activate(); openWindow(id: "settings") }
    }
}

/// The account avatar of the web sidebar: blue gradient circle (emerald in NexAgent mode) with initial and green online dot.
struct PersonAvatar: View {
    var initial = "N"
    var size: CGFloat = 34
    var online = true
    var agentMode = false

    var body: some View {
        let colors: [Color] = agentMode
            ? [Color(hex: 0x38BA72), Color(hex: 0x097246)]
            : [Color(hex: 0x5285FF), Color(hex: 0x2859DC)]
        Circle()
            .fill(LinearGradient(colors: colors, startPoint: .topLeading, endPoint: .bottomTrailing))
            .frame(width: size, height: size)
            .overlay(Text(initial).font(.system(size: size * 0.42, weight: .semibold)).foregroundStyle(.white))
            .overlay(alignment: .bottomTrailing) {
                if online { Circle().fill(Theme.success).frame(width: size * 0.3, height: size * 0.3)
                    .overlay(Circle().stroke(Theme.background, lineWidth: 2)) }
            }
            .accessibilityHidden(true)
    }
}

extension WorkspaceStore {
    /// What an Agent's avatar and status line show.
    func companionState(_ botID: String) -> CompanionState {
        CompanionState(task: state?.avatarTask(botID: botID), approval: approvals.contains { $0.botID == botID }, connected: connection == .connected)
    }
    func appearance(_ bot: Bot) -> AgentAppearance { AgentAppearance.of(bot, in: bots) }
}

/// Gives the main window the web UI's 1440 x 960 on first launch, then lets AppKit remember the user's size.
struct WindowSizer: NSViewRepresentable {
    func makeNSView(context: Context) -> NSView {
        let view = NSView()
        DispatchQueue.main.async {
            guard let window = view.window else { return }
            let key = "NSWindow Frame NexBotMain"
            let fresh = UserDefaults.standard.string(forKey: key) == nil
            window.setFrameAutosaveName("NexBotMain")
            if fresh {
                let visible = window.screen?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 960)
                window.setContentSize(NSSize(width: min(1440, visible.width), height: min(960, visible.height)))
                window.center()
            }
        }
        return view
    }
    func updateNSView(_ nsView: NSView, context: Context) {}
}
