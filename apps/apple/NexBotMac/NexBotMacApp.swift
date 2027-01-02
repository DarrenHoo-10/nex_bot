import SwiftUI
import AppKit
import NexClientKit

/// Tabs of the right "助手详情" column. 资料 was removed; its source stays in `InspectorMemoryTab.swift`, unreferenced.
enum InspectorTab: String, CaseIterable { case work = "工作", settings = "设置" }

/// Categories of the Settings window. Raw values double as the `@AppStorage("nexbot.settingsCategory")` value.
enum SettingsCategory: String, CaseIterable {
    case general = "通用", account = "账号与登录设备", model = "模型", library = "知识库", team = "协作", stats = "用量统计", connectors = "连接器", secrets = "密钥", devices = "设备", about = "关于"
    static let storageKey = "nexbot.settingsCategory"
    var icon: String {
        switch self {
        case .general: "slider.horizontal.3"; case .account: "person"; case .model: "key"; case .library: "books.vertical"; case .team: "network"; case .stats: "chart.bar.xaxis"; case .connectors: "powerplug"; case .secrets: "lock"; case .devices: "cpu"; case .about: "info.circle"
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
    /// The left sidebar is open; closed it collapses to a compact dock. Persisted under the web key `nexbot.rail` ("0" = closed).
    static let railKey = "nexbot.rail"
    var railOpen = UserDefaults.standard.string(forKey: UIState.railKey) != "0" {
        didSet { UserDefaults.standard.set(railOpen ? "1" : "0", forKey: UIState.railKey) }
    }
    var accountMenuOpen = false
    /// The sidebar search text; non-empty replaces the contact list with message hits.
    var contactSearch = ""
    /// Top-level two-mode switch (`Bot`, `Agent`) at the top of the Mac sidebar.
    enum RootTab: String, CaseIterable, Hashable { case bot = "Bot", agent = "Agent" }
    /// One main pane at a time; switching back to NexBot restores the selected conversation.
    enum Page { case conversation, todos, library, agents }
    var page = Page.conversation
    var agentsVisible: Bool { page == .agents }
    var rootTab: RootTab { page == .agents ? .agent : .bot }
    func selectTab(_ tab: RootTab) {
        accountMenuOpen = false
        switch tab {
        case .bot:
            if page != .conversation { page = .conversation }
        case .agent:
            page = .agents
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
        return UIState.railWidths.contains(saved) ? saved : 320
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
    /// Optional secret item deep-link for Settings -> 密钥.
    var secretFocusItemID: String?
    var secretFocusNonce = 0
    /// Optional `document:<id>` / `memory:<id>` deep-link when opening the knowledge library from a reply reference card.
    var libraryItemID: String?
    /// Active in-place topic / external group conversation per Bot, shared between `ConversationView` and `InspectorWorkTab`.
    var openTopics: [String: String] = [:]
    /// Active NexAgent model owned by `MainView`, referenced weakly so Settings -> 通用 stays in sync with `AccountMenu`.
    weak var activeAgents: CliAgentsModel?

    func openTopic(botID: String, topicID: String) {
        page = .conversation
        openTopics[botID] = topicID
    }

    func closeTopic(botID: String) {
        openTopics.removeValue(forKey: botID)
    }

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
    func openSecretsVault(_ itemID: String? = nil) {
        secretFocusItemID = itemID
        secretFocusNonce += 1
        openSettings(.secrets)
    }
    /// Shows the inspector at a tab (工作 after clicking a preview).
    func openInspector(_ tab: InspectorTab) { inspectorVisible = true; inspectorTab = tab }
}

/// Distinguishes interactive user `Cmd+Q` / MenuBar quit from non-interactive update install & OS logout (§4.2).
enum AppTerminationReason: Equatable, Sendable {
    case userInteractive
    case appUpdateInstall
    case systemLogout
}

@MainActor @Observable
final class TerminationCoordinator {
    static let shared = TerminationCoordinator()
    var pendingReason: AppTerminationReason = .userInteractive
    var hideMenuBarForQuit = false

    func requestQuit(reason: AppTerminationReason) {
        pendingReason = reason
        RunLoop.main.perform { MainActor.assumeIsolated { NSApp.terminate(nil) } }
    }

    func consumeReason() -> AppTerminationReason {
        let current = pendingReason
        pendingReason = .userInteractive
        return current
    }
}

/// Manages macOS reopen and termination:
/// - Interactive quit (`Cmd+Q` / MenuBar) prompts when logged in or background Daemon is active:
///   "仅关闭界面（后台继续）" (default), "完全退出并停止后台", "取消" (zero side effects).
/// - Choosing either quit option hides windows, float panel, Dock icon, and menu bar immediately,
///   then runs any cleanup asynchronously in the background before terminating.
/// - Update install & OS logout/shutdown detach GUI IPC non-interactively without prompting (§4.2).
@MainActor
final class ExecutorAppDelegate: NSObject, NSApplicationDelegate {
    weak var model: AppModel?
    private var powerOffObserver: NSObjectProtocol?
    private var isQuitting = false

    func applicationDidFinishLaunching(_ notification: Notification) {
        // S3.57: Pin running GUI bundle identity at startup before any update swap can occur.
        AppUpdater.pinRunningIdentityAtLaunch()
        if LaunchOptions.current.daemonAgent {
            // Headless `SMAppService.agent` bootstrap (`--daemon-agent --auto-relaunch`, Stage 3 / R12):
            // stay out of Dock/windows, honor `stopped_by_user`/`logged_out`/`revoked`, spawn detached Daemon if active, then exit.
            NSApp.setActivationPolicy(.accessory)
            for window in NSApp.windows { window.close() }
            Task { @MainActor in
                let code = await LocalDeviceController.shared.runHeadlessDaemonAgentBoot()
                exit(code)
            }
            return
        }
        if LaunchOptions.current.backgroundUpgrade {
            // Remote background upgrade triggered while GUI was closed: stay hidden without stealing focus.
            NSApp.setActivationPolicy(.accessory)
            for window in NSApp.windows { window.orderOut(nil) }
        }
        // Installer-image and translocated launches resolve here before normal startup may begin.
        MacLaunchGate.shared.start()
        powerOffObserver = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.willPowerOffNotification,
            object: nil,
            queue: .main
        ) { _ in
            Task { @MainActor in
                TerminationCoordinator.shared.pendingReason = .systemLogout
            }
        }
    }

    func applicationDidBecomeActive(_ notification: Notification) {
        guard !isQuitting, !LaunchOptions.current.daemonAgent else { return }
        Task { @MainActor in
            await AppUpdater.shared.installPendingLocalUpdateIfNeeded()
        }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        guard !isQuitting else { return false }
        if !flag, let main = sender.windows.first(where: { $0.identifier?.rawValue.contains("main") == true }) ?? sender.windows.first(where: { $0.canBecomeMain }) {
            main.makeKeyAndOrderFront(nil)
            sender.activate()
        }
        return true
    }

    private func hideAppImmediatelyForQuit() {
        isQuitting = true
        TerminationCoordinator.shared.hideMenuBarForQuit = true
        FloatingPanelController.shared.close()
        for window in NSApp.windows {
            window.orderOut(nil)
        }
        NSApp.setActivationPolicy(.accessory)
        NSApp.hide(nil)
    }

    private func drainLibraryDeletions(timeout: Duration = .seconds(2.5)) async {
        guard let queue = model?.workspace?.libraryDeletions, queue.hasPendingWork else { return }
        queue.flush()
        let drainTask = Task { @MainActor in
            await queue.drain()
        }
        await withTaskGroup(of: Void.self) { group in
            group.addTask {
                await drainTask.value
            }
            group.addTask {
                try? await Task.sleep(for: timeout)
            }
            _ = await group.next()
            group.cancelAll()
        }
        drainTask.cancel()
    }

    // Only enter this path once quitting is confirmed. Let a staged deletion
    // finish before AppKit tears down URLSession, bounded so slow networks never block logout/updates.
    private func finishQuit(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard let queue = model?.workspace?.libraryDeletions, queue.hasPendingWork else { return .terminateNow }
        queue.flush()
        Task { @MainActor in
            await self.drainLibraryDeletions()
            sender.reply(toApplicationShouldTerminate: true)
        }
        return .terminateLater
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        let reason = TerminationCoordinator.shared.consumeReason()
        if reason == .appUpdateInstall || reason == .systemLogout {
            // Non-interactive GUI-only detach: NEVER prompt and NEVER kill background Daemon (§4.2).
            hideAppImmediatelyForQuit()
            LocalDeviceController.shared.detachForGuiExit()
            return finishQuit(sender)
        }

        let device = LocalDeviceController.shared
        guard device.hasActiveSessionOrBackgroundDaemon() else {
            hideAppImmediatelyForQuit()
            device.detachForGuiExit()
            return finishQuit(sender)
        }

        // Interactive user quit: ask BEFORE detaching or mutating state; Cancel has ZERO side effects (§4.2).
        let alert = NSAlert()
        alert.alertStyle = .informational
        alert.messageText = "退出 NexBot"
        alert.informativeText = "选择退出方式"
        alert.addButton(withTitle: "仅关闭界面（后台继续）")
        alert.addButton(withTitle: "完全退出并停止后台")
        let cancelButton = alert.addButton(withTitle: "取消")
        cancelButton.keyEquivalent = "\u{1b}"

        let response = alert.runModal()
        switch response {
        case .alertFirstButtonReturn:
            hideAppImmediatelyForQuit()
            device.detachForGuiExit()
            return finishQuit(sender)
        case .alertSecondButtonReturn:
            hideAppImmediatelyForQuit()
            Task { @MainActor in
                await self.drainLibraryDeletions()
                let result = await device.stopAllAndVerify(timeout: 25, clearSession: false)
                if !result.verified {
                    NSLog("[NexBotMac] stopAllAndVerify did not fully verify before quit: %@", result.error ?? "unknown")
                }
                sender.reply(toApplicationShouldTerminate: true)
            }
            return .terminateLater
        default:
            // Cancel: zero side effects!
            return .terminateCancel
        }
    }
}

@main
struct NexBotMacApp: App {
    @State private var model = NexBotMacApp.makeModel()
    /// Fixture runs (via `--fixture`, `NEXBOT_FIXTURE=1`, or `--profile=fixture-*`) ALWAYS use an in-memory
    /// credential store so they never read or auto-resume production Keychain logins (P0.04).
    private static func makeModel() -> AppModel {
        let options = LaunchOptions.current
        let model: AppModel
        if options.fixture {
            model = AppModel(options: options, store: InMemoryCredentialStore(), deviceName: AppModel.defaultDeviceName())
        } else {
            #if DEBUG
            if ProcessInfo.processInfo.environment["NEXBOT_FIXTURE_MEMORY_CREDENTIALS"] == "1" {
                model = AppModel(options: options, store: InMemoryCredentialStore(), deviceName: AppModel.defaultDeviceName())
            } else {
                model = AppModel()
            }
            #else
            model = AppModel()
            #endif
        }
        // When the standalone background Daemon is bundled, Daemon is the SOLE `/api/auth/refresh` authority (R05).
        if LocalDeviceController.shared.hasBundledDaemon {
            model.externalSessionAuthority = true
            model.onBootstrapExternalSession = { await LocalDeviceController.shared.attachAndFetchActiveSession() }
            model.onCheckSessionAuth = { version in await LocalDeviceController.shared.checkSessionAuth(version: version) }
            model.onSessionConfirmedInvalidated = { cred in await LocalDeviceController.shared.handleConfirmedSessionInvalidation(for: cred) }
        }
        return model
    }
    @State private var ui = UIState()
    @State private var preferences = ContactPreferences()
    @NSApplicationDelegateAdaptor(ExecutorAppDelegate.self) private var appDelegate
    @State private var device = LocalDeviceController.shared
    @State private var termination = TerminationCoordinator.shared
    @AppStorage(AppAppearance.storageKey) private var appearance = AppAppearance.system.rawValue

    init() {
        // S3.57: Capture running GUI bundle identity ONCE at process startup so retries NEVER re-read a swapped on-disk `.app`.
        AppUpdater.pinRunningIdentityAtLaunch()
        AppAppearance.migrateLegacyIfNeeded()
        AppFonts.register()
    }

    private var preferredScheme: ColorScheme? {
        (AppAppearance(rawValue: appearance) ?? .system).colorScheme
    }

    var body: some Scene {
        Window("NexBot", id: "main") {
            RootView()
                .environment(model)
                .environment(ui)
                .environment(preferences)
                .environment(device)
                .preferredColorScheme(preferredScheme)
                .task {
                    guard !LaunchOptions.current.daemonAgent else { return }
                    appDelegate.model = model
                    guard await MacLaunchGate.shared.waitForNormalLaunch() else { return }
                    // S3.07 / S3.34: Strictly recover any pending/interrupted update handoff BEFORE normal `device.attach` / `model.start`.
                    _ = await AppUpdater.shared.runStartupHandoffGate(forceRetry: false) {
                        device.attach(model)
                        #if DEBUG
                        LocalDeviceDebug.start(device: device, model: model)
                        MBDebug.start()
                        #endif
                        await model.start()
                    }
                    await AppUpdater.shared.installPendingLocalUpdateIfNeeded()
                }
        }
        .windowStyle(.hiddenTitleBar)
        .defaultSize(width: 1440, height: 960)
        .commands {
            CommandGroup(replacing: .appSettings) {
                Button("设置…") { ui.openSettings() }
                    .keyboardShortcut(",", modifiers: .command)
                    .disabled(model.workspace == nil || model.needsNickname || model.isResolvingNicknameStatus)
            }
            CommandGroup(replacing: .newItem) {
                Button("新消息") { ui.composerFocusTick += 1 }
                    .keyboardShortcut("n", modifiers: .command)
                    .disabled(model.workspace == nil || model.needsNickname || model.isResolvingNicknameStatus)
            }
            CommandGroup(after: .toolbar) {
                Button(ui.railOpen ? "收起左栏" : "展开左栏") { ui.railOpen.toggle() }
                    .keyboardShortcut("b", modifiers: .command)
                    .disabled(model.workspace == nil || model.needsNickname || model.isResolvingNicknameStatus || ui.page == .library)
                Button("在会话中查找") { NotificationCenter.default.post(name: .nexSessionFind, object: nil) }
                    .keyboardShortcut("f", modifiers: .command)
                    .disabled(model.workspace == nil || model.needsNickname || model.isResolvingNicknameStatus)
                Button("停止当前任务") { Task { await currentConversation?.stop() } }
                    .keyboardShortcut(".", modifiers: .command)
                    .disabled(model.needsNickname || model.isResolvingNicknameStatus || currentConversation?.canStop != true)
                Button("刷新") { Task { await model.workspace?.refresh() } }
                    .keyboardShortcut("r", modifiers: .command)
                    .disabled(model.workspace == nil || model.needsNickname || model.isResolvingNicknameStatus)
            }
        }

        Window("设置", id: "settings") {
            SettingsView()
                .environment(model)
                .environment(ui)
                .environment(device)
                .preferredColorScheme(preferredScheme)
        }
        .windowResizability(.contentMinSize)
        .defaultSize(width: 1020, height: 760)

        MenuBarExtra(isInserted: Binding(get: { !termination.hideMenuBarForQuit }, set: { _ in })) {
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

/// Switches between launch, blocked update recovery, login and the connected workspace.
struct RootView: View {
    @Environment(AppModel.self) private var model
    @Environment(UIState.self) private var ui
    @Environment(LocalDeviceController.self) private var device
    @Environment(\.openWindow) private var openWindow
    @State private var updater = AppUpdater.shared
    @State private var retryingRecovery = false

    var body: some View {
        Group {
            if let blockMessage = updater.handoffBlockMessage {
                VStack(spacing: 12) {
                    Image(systemName: "exclamationmark.triangle")
                        .font(.system(size: 28))
                        .foregroundStyle(Theme.danger)
                    Text("更新恢复受阻")
                        .font(.system(size: 15, weight: .semibold))
                    Text(blockMessage)
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.muted)
                        .multilineTextAlignment(.center)
                        .frame(maxWidth: 420)
                    HStack(spacing: 10) {
                        Button(retryingRecovery ? "正在核验…" : "重试核验") {
                            retryingRecovery = true
                            Task {
                                defer { retryingRecovery = false }
                                _ = await updater.runStartupHandoffGate(forceRetry: true) {
                                    device.attach(model)
                                    #if DEBUG
                                    LocalDeviceDebug.start(device: device, model: model)
                                    MBDebug.start()
                                    #endif
                                    await model.start()
                                }
                            }
                        }
                        .disabled(retryingRecovery)
                        Button("退出") {
                            TerminationCoordinator.shared.requestQuit(reason: .appUpdateInstall)
                        }
                    }
                }
                .padding(24)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if !updater.handoffRecoveryCompleted {
                ProgressView().controlSize(.large).frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                LaunchSurface(model: model) {
                    if case .loggedOut = model.phase {
                        LoginView()
                    } else if model.phase == .connected, model.needsNickname {
                        NicknameOnboardingView(model: model, onLogout: logoutOnboardingAccount)
                            .id(model.activeSessionKey)
                    } else if model.phase == .connected, model.isResolvingNicknameStatus {
                        if let statusError = model.nicknameStatusError {
                            NicknameStatusErrorView(model: model, message: statusError, onLogout: logoutOnboardingAccount)
                                .id(model.activeSessionKey)
                        }
                    } else if model.phase == .connected, let workspace = model.workspace {
                        MainView(workspace: workspace)
                            .environment(workspace)
                    }
                }
            }
        }
        .frame(minWidth: 760, idealWidth: 1280, minHeight: 600, idealHeight: 880)
        .background(Theme.background)
        .background(WindowSizer())
        .onChange(of: ui.settingsTick) {
            guard model.workspace != nil, !model.needsNickname, !model.isResolvingNicknameStatus else { return }
            NSApp.activate()
            openWindow(id: "settings")
        }
        .onReceive(NotificationCenter.default.publisher(for: .nexOpenGeneralSettings)) { _ in
            guard model.workspace != nil, !model.needsNickname, !model.isResolvingNicknameStatus else { return }
            ui.openSettings(.general)
        }
    }

    @MainActor
    private func logoutOnboardingAccount() async -> String? {
        let expected = model.credential
        AppUpdater.shared.stop()
        let stopResult = await device.stop(revoke: true)
        guard stopResult.verified else {
            return stopResult.error ?? "部分后台任务未能确认停止，请重试退出登录"
        }
        guard stopResult.revoked != false else {
            return stopResult.error ?? "本机后台已停止，但远端设备撤销尚未确认，请联网后重试或手动撤销"
        }
        if let expected, let live = model.credential,
           (!live.sameIdentity(as: expected) || live.version > expected.version) {
            return "登录状态已更新，已取消旧会话退出"
        }
        FloatingPanelController.shared.close()
        ui.openTopics.removeAll()
        await model.logout()
        return model.workspace == nil ? nil : "退出未完成，请重试"
    }
}

extension WorkspaceStore {
    /// What an Agent's avatar and status line show.
    func companionState(_ botID: String) -> CompanionState {
        if let bot = bot(botID), bot.isExternalBot {
            if connection != .connected { return .offline }
            if bot.externalWakeStatus == "failed" { return .failed }
            if isWaitingExternalReply(botID: botID) { return .thinking }
        }
        return CompanionState(task: state?.avatarTask(botID: botID), approval: approvals.contains { $0.botID == botID && !$0.isExternalGroup }, connected: connection == .connected)
    }
    func appearance(_ bot: Bot) -> AgentAppearance { AgentAppearance.of(bot, in: bots) }
}

/// Gives the main window the web UI's 1440 x 960 on first launch, then lets AppKit remember the user's size.
struct WindowSizer: NSViewRepresentable {
    func makeNSView(context: Context) -> NSView {
        let view = NSView()
        DispatchQueue.main.async {
            guard let window = view.window else { return }
            FloatingPanelController.shared.watchMainWindow(window)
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
