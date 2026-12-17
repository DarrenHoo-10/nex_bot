import SwiftUI
import AppKit
import NexClientKit

struct MainView: View {
    let workspace: WorkspaceStore
    @Environment(UIState.self) private var ui
    @Environment(AppModel.self) private var model
    @Environment(ContactPreferences.self) private var preferences
    @Environment(LocalDeviceController.self) private var device
    @AppStorage(NexAgentSkin.storageKey) private var nexAgentSkinRaw = NexAgentSkin.atelier.rawValue
    @State private var agents: CliAgentsModel
    @State private var dragStartRailWidth: CGFloat?
    @State private var resizeCursorPushed = false
    @State private var selectedTodo: String?
    @State private var agentsMounted = false
    @State private var conversationMounted = false
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    private let inspectorWidth: CGFloat = 296

    init(workspace: WorkspaceStore) {
        self.workspace = workspace
        _agents = State(initialValue: CliAgentsModel(client: { workspace.client }, cacheScope: { workspace.contentCacheScope }))
    }

    private var panelOpen: Bool {
        ui.page == .conversation && ui.inspectorVisible && workspace.selectedBotID.map { workspace.bot($0) != nil } == true
    }

    private var totalBotUnread: Int {
        workspace.bots.reduce(0) { $0 + max(0, $1.unreadCount) }
    }

    private var agentWaitingCount: Int {
        max(workspace.state?.cliAgents?.waiting ?? 0, agents.waitingCount)
    }

    @ViewBuilder private func contactRail(widthLimit: CGFloat, topInset: CGFloat) -> some View {
        if ui.page != .library && ui.page != .me {
            let expandedWidth = min(ui.railWidth, widthLimit)
            ZStack(alignment: .trailing) {
                ContactsList(workspace: workspace, agents: agents)
                    .frame(width: ui.railOpen ? expandedWidth : 74)
                    .padding(.top, topInset)
                    .background {
                        if ui.agentsVisible {
                            Theme.nexAgentNav
                        } else {
                            ZStack {
                                Rectangle().fill(.ultraThinMaterial)
                                Theme.sidebar
                            }
                        }
                    }
                    .overlay(alignment: .trailing) {
                        Rectangle()
                            .fill(ui.agentsVisible ? Theme.nexAgentBorder : Theme.border)
                            .frame(width: 1)
                    }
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
        }
    }

    private func columns(windowWidth: CGFloat, topInset: CGFloat) -> some View {
        let reader = AgentUI.shared.reader
        let reading = reader != nil && reader?.botID == workspace.selectedBotID && ui.page == .conversation && workspace.state != nil
        let navRailWidth: CGFloat = ui.navRailOpen ? 64 : 0
        let contentWidth = max(320, windowWidth - navRailWidth)
        let readerWidth = min(560, max(248, contentWidth * 0.32))
        let allowsInspector = !reading || contentWidth >= 1380
        // Reserve space for the inspector even in NexAgent so switching modes keeps the divider fixed.
        let reserved = ui.inspectorVisible ? inspectorWidth : 0
        let required = reading ? max(340 + reserved, 200 + readerWidth + (allowsInspector ? reserved : 0)) : 340 + reserved
        let widthLimit = max(UIState.railWidths.lowerBound, min(UIState.railWidths.upperBound, contentWidth - required))
        return HStack(spacing: 0) {
            if ui.navRailOpen {
                WorkspaceNavRail(
                    active: ui.rootTab,
                    botUnread: ui.rootTab != .bot ? totalBotUnread : 0,
                    agentWaiting: ui.rootTab != .agent ? agentWaitingCount : 0,
                    initial: workspace.account?.initial ?? "N",
                    connected: workspace.connection == .connected,
                    onCollapse: { ui.navRailOpen = false },
                    onSelect: { ui.selectTab($0) }
                )
                .padding(.top, topInset)
            }
            contactRail(widthLimit: widthLimit, topInset: topInset)
            VStack(spacing: 0) {
                ZStack {
                    if conversationMounted || ui.page == .conversation {
                        Group {
                            if let id = workspace.selectedBotID, workspace.bot(id) != nil {
                                if id == workspace.financeBotID { FinanceTopicsView(workspace: workspace, botID: id).id(id) }
                                else { ConversationView(workspace: workspace, botID: id, showsInspectorToggle: allowsInspector).id(id) }
                            } else if workspace.bots.isEmpty && workspace.state != nil { NoAgentsWelcome() }
                            else { EmptyChat(noAgents: false) }
                        }
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .opacity(ui.page == .conversation ? 1 : 0)
                        .allowsHitTesting(ui.page == .conversation)
                        .accessibilityHidden(ui.page != .conversation)
                        .disabled(ui.page != .conversation)
                        .zIndex(ui.page == .conversation ? 1 : 0)
                    }
                    if agentsMounted || ui.page == .agents {
                        AgentSessionsView(model: agents, workspace: workspace, composing: Bindable(ui).agentComposing, timelineOpen: Bindable(ui).agentTimeline, openModelSettings: { ui.openSettings(.model) }, openStatsDate: { ui.openStatsDate($0) }) { id in ui.page = .conversation; workspace.select(id) }
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                            .opacity(ui.page == .agents ? 1 : 0)
                            .allowsHitTesting(ui.page == .agents)
                            .accessibilityHidden(ui.page != .agents)
                            .disabled(ui.page != .agents)
                            .zIndex(ui.page == .agents ? 1 : 0)
                    }
                    switch ui.page {
                    case .todos:
                        TodosView(workspace: workspace, selected: $selectedTodo) { id in ui.page = .conversation; workspace.select(id) }
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                            .zIndex(2)
                    case .library:
                        MemoryLibraryView(workspace: workspace) { ui.page = .conversation }
                            .background(Theme.card)
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                            .zIndex(2)
                    case .me:
                        MacMeView(workspace: workspace)
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                            .zIndex(2)
                    case .conversation, .agents:
                        EmptyView()
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                UpdateBanner()
                NoticeBanner(workspace: workspace)
            }
            .padding(.top, topInset)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background {
                if ui.agentsVisible {
                    Theme.nexAgentCanvas.ignoresSafeArea()
                }
            }
            if reading, let reader {
                ChatFileReader(workspace: workspace, botID: reader.botID, target: reader.target) { AgentUI.shared.reader = nil }
                    .id(reader.target)
                    .frame(width: readerWidth)
                    .padding(.top, topInset)
                    .overlay(alignment: .leading) { Divider() }
            }
            if panelOpen, allowsInspector, let id = workspace.selectedBotID {
                InspectorView(workspace: workspace, botID: id)
                    .frame(width: inspectorWidth)
                    .padding(.top, topInset)
                    .background {
                        ZStack {
                            Rectangle().fill(.ultraThinMaterial)
                            Theme.sidebar
                        }
                    }
                    .overlay(alignment: .leading) {
                        Rectangle().fill(Theme.border).frame(width: 1)
                    }
                    .transition(.opacity)
            }
        }
    }

    var body: some View {
        let _ = nexAgentSkinRaw
        let motion: Animation? = reduceMotion ? nil : .easeOut(duration: 0.15)
        GeometryReader { proxy in
            // A hidden title bar can still report a safe area. Only add the missing clearance.
            columns(windowWidth: proxy.size.width, topInset: max(0, 36 - proxy.safeAreaInsets.top))
        }
        .background { WorkspaceSurface(kind: ui.agentsVisible ? .nexAgent : .stage) }
        .overlay(alignment: .leading) {
            if !ui.navRailOpen {
                WorkspaceNavRailExpandHandle(
                    agentSurface: ui.agentsVisible,
                    botUnread: ui.rootTab != .bot ? totalBotUnread : 0,
                    agentWaiting: ui.rootTab != .agent ? agentWaitingCount : 0,
                    onExpand: { ui.navRailOpen = true }
                )
            }
        }
        .animation(motion, value: ui.navRailOpen)
        .animation(motion, value: ui.railOpen)
        .animation(motion, value: ui.inspectorVisible)
        .modifier(DailyTodoPresentation(workspace: workspace) { id in
            selectedTodo = id
            ui.page = .todos
        })
        .onChange(of: ui.page == .todos) { _, visible in
            if !visible { selectedTodo = nil }
        }
        .logoutConfirmation(isPresented: Bindable(ui).logoutConfirmOpen) {
            AppUpdater.shared.stop()
            await device.stop(revoke: true)
            await model.logout()
            return model.workspace == nil
        }
        #if DEBUG
        .task { await runDebugCommands(workspace: workspace, ui: ui) }
        #endif
        .onAppear {
            agents.installNotifier()
            agents.onUnauthorized = {
                Task {
                    await workspace.refresh()
                    if workspace.connection == .connected { agents.reconnect(force: true) }
                }
            }
            AgentNotifier.shared.activeBotID = { ui.page == .conversation ? workspace.selectedBotID : nil }
            AgentNotifier.shared.onOpenBot = { botID in
                ui.page = .conversation
                workspace.showLatest(botID: botID)
                workspace.select(botID)
            }
            AgentNotifier.shared.onOpenCliSession = { key in
                ui.page = .agents
                ui.agentTimeline = false
                ui.agentComposing = nil
                agents.start()
                agents.select(key)
            }
            workspace.onNotify = { title, body, botID, kind in
                AgentNotifier.shared.notifyBot(title: title, body: body, botID: botID, kind: kind)
            }
            AppUpdater.shared.start { workspace.client }
        }
        .onDisappear {
            if model.workspace !== workspace {
                agents.stop()
                if ui.page == .library { ui.page = .conversation }
            } else if ui.agentsVisible {
                agents.suspend()
            }
            AgentUI.shared.reader = nil
            AppUpdater.shared.stop()
        }
        .onReceive(NSWorkspace.shared.notificationCenter.publisher(for: NSWorkspace.didWakeNotification)) { _ in
            workspace.recoverAfterWake()
            if ui.agentsVisible || agents.notificationsOn { agents.reconnect() }
        }
        .onChange(of: ui.page == .conversation, initial: true) { _, visible in
            if visible && !conversationMounted { conversationMounted = true }
            if !visible { AgentUI.shared.reader = nil }
            workspace.setChatVisible(visible)
        }
        .onChange(of: ui.agentsVisible, initial: true) { _, visible in
            if visible {
                if !agentsMounted { agentsMounted = true }
                agents.start()
            } else {
                agents.suspend()
            }
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active, (ui.agentsVisible || agents.notificationsOn) { agents.reconnect() }
        }
        .onChange(of: workspace.selectedBotID) { _, next in
            AgentUI.shared.reader = nil
            if let next { preferences.selectedAgentID = next }
        }
        .onChange(of: workspace.contentCacheScope) { old, new in
            AgentUI.shared.reader = nil
            if old != nil || new != nil { agents.invalidateCachedTranscripts(waitForScope: new == nil) }
        }
        .task(id: workspace.connection) { if workspace.connection == .connected, agents.notificationsOn { agents.start() } }
        .task(id: workspace.connection) {
            if workspace.connection == .connected, workspace.selectedBotID == nil {
                let saved = preferences.selectedAgentID.flatMap { workspace.bot($0) }
                if let bot = saved ?? workspace.bots.first { workspace.select(bot.id) }
            }
        }
        .onChange(of: model.credential?.token) { old, new in
            if new == nil { agents.stop(); return }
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
            Text(noAgents ? "还没有 Agent" : "选择一个 Agent").font(.system(size: 15, weight: .semibold))
            Text(noAgents ? "请先在 Core 中创建 Agent。" : "从左侧选择会话。").font(.system(size: 12)).foregroundStyle(Theme.muted)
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
                Text(notice).font(.system(size: 12)).foregroundStyle(Theme.muted)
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
/// Commands: `rail [open|close]` (the left sidebar; no argument toggles it), `snapshot <path>` (the main window as PNG), `window <width> <height>`, `select <agent name>`, `send <text>`, `approve`, `deny`, `stop`, `inspector [work|settings]` (no argument toggles the column), `logout` (opens the confirmation), `attach <path>[|<path>...]`, `unattach`, `addmenu`, `permmenu`, `modelmenu`, `closemenu`, `setmodel <id|->`, `mode full|standard`, `export <path>`, `download <id>|<path>`, `state` (results in `$NEXBOT_DEBUG_COMMAND_FILE.b.log`; the model pane takes `md limits|setlimits ctx|out|lookup|open|list`, the model list `mp search <q>|down|up|home|end|return|pick <id>|state`, the visibility editor `mv ...` and the memory pane `mm on|off|toggle|open|pick <id>|state` on `.b`), `search <text>` (sidebar field), `searchopen <text>|<n>`, `latest`, `accountmenu`, `settings [account|model|memory|connectors|devices]`, `dark`, `light`, `system`.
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
            case "accountmenu": ui.selectTab(.me)
            case "tab":
                switch arg {
                case "bot": ui.selectTab(.bot)
                case "agent": ui.selectTab(.agent)
                case "me": ui.selectTab(.me)
                default: break
                }
            case "logoutcancel": ui.logoutConfirmOpen = false
            case "logout": ui.accountMenuOpen = false; ui.logoutConfirmOpen = true
            case "settings":
                let category: SettingsCategory? = ["account": .account, "model": .model, "memory": .memory, "team": .team, "stats": .stats, "connectors": .connectors, "secrets": .secrets, "devices": .devices, "about": .about][arg]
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
            case "dark", "light", "system": UserDefaults.standard.set(parts[0], forKey: AppearanceOverride.key)
            default: break
            }
        }
    }
}
#endif
