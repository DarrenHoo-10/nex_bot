import SwiftUI
import AppKit
import NexClientKit

/// Persistent Mac sidebar matching `ContactSidebar.tsx`, `ModeSwitch.tsx` and `WorkspaceAccount.tsx`:
/// `Bot | Agent` segmented switch at the top, search + directory in the middle, account row at the bottom.
/// Collapses to a compact vertical dock (`UIState.railOpen`, persisted under `nexbot.rail`).
struct ContactsList: View {
    let workspace: WorkspaceStore
    let agents: CliAgentsModel
    let botUnread: Int
    let agentWaiting: Int
    var isPeeking: Bool = false
    var onToggleRail: (() -> Void)? = nil
    @Environment(UIState.self) private var ui
    @Environment(AppModel.self) private var model
    @Environment(ContactPreferences.self) private var preferences
    @AppStorage(AppAppearance.storageKey) private var appearanceRaw = AppAppearance.system.rawValue
    @FocusState private var searchFocused: Bool
    @State private var editingAvatar = false
    @State private var botSearchOpen = false
    @State private var focusSearchOnOpen = false
    @State private var searchKeyboard = ConversationSearchKeyboard()
    @State private var searchArrows = SearchArrowKeyMonitor()
    @Environment(MacGroupPresentation.self) private var groupPresentation
    @State private var pendingCreatedGroupID: String?
    // Retain the last computed directory across mode switches without keeping its UI active.
    @State private var agentDirectory = AgentSessionList.DirectoryCache()

    private var collapsed: Bool { !ui.railOpen && !isPeeking }
    private var query: String { ui.contactSearch }
    private var groups: (pinned: [Bot], rest: [Bot]) { preferences.groups(of: workspace.bots) }
    private var trimmedQuery: String { query.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var searching: Bool { !collapsed && !trimmedQuery.isEmpty }

    private func toggleRail() {
        if let onToggleRail { onToggleRail() } else { ui.railOpen.toggle() }
    }

    private var compactAgentSessions: [CliSession] {
        let starting = Set(agents.launches.compactMap(\.target))
        let removals = agents.pendingRemovalKeys
        let combined = agents.launches.map(CliLaunches.row) + agents.sessions.filter {
            !starting.contains($0.key) && !removals.contains($0.key)
        }
        let visible = combined.filter { session in
            guard !agents.isDeleted(session), !agents.isArchived(session), !agents.isSideSession(session) else { return false }
            if agents.isTeamWorker(session), session.key != agents.selectedKey { return false }
            return true
        }
        return Array(visible.sorted { $0.lastActivityAt > $1.lastActivityAt }.prefix(24))
    }

    var body: some View {
        VStack(spacing: 0) {
            topBar
            if ui.agentsVisible {
                if collapsed {
                    agentDockList
                        .transition(.opacity.combined(with: .offset(x: -8)))
                    dockAgentAdd
                        .transition(.opacity.combined(with: .offset(x: -8)))
                } else {
                    let canViewTimeline = false
                    AgentSessionList(
                        model: agents,
                        selected: ui.agentComposing == nil && !(canViewTimeline && ui.agentTimeline) && !ui.agentBoard ? agents.selectedKey : nil,
                        onSelect: { key in ui.agentTimeline = false; ui.agentBoard = false; ui.agentComposing = nil; agents.select(key) },
                        onCreate: { ui.agentTimeline = false; ui.agentBoard = false; ui.agentComposing = AgentNewTarget(session: agents.selected) },
                        onNew: { ui.agentTimeline = false; ui.agentBoard = false; ui.agentComposing = AgentNewTarget(deviceId: $0, cwd: $1) },
                        onTimeline: canViewTimeline ? { ui.agentComposing = nil; ui.agentBoard = false; ui.agentTimeline = true } : nil,
                        timelineSelected: canViewTimeline && ui.agentTimeline && ui.agentComposing == nil,
                        onBoard: { ui.agentComposing = nil; ui.agentTimeline = false; ui.agentBoard = true },
                        boardSelected: ui.agentBoard && ui.agentComposing == nil,
                        shortcutsEnabled: ui.agentComposing == nil,
                        directoryCache: agentDirectory
                    )
                    .transition(.opacity.combined(with: .offset(x: -8)))
                }
            } else {
                if !collapsed {
                    macBotToolbar
                        .disabled(workspace.state == nil)
                        .transition(.opacity.combined(with: .offset(x: -8)))
                }

                if workspace.state == nil {
                    VStack(spacing: 10) {
                        ProgressView()
                        if !collapsed { Text(workspace.notice ?? "正在连接…").font(Theme.font(12)).foregroundStyle(Theme.muted) }
                    }.frame(maxWidth: .infinity, maxHeight: .infinity)
                } else if searching {
                    NativeGroupRows(workspace: workspace, query: trimmedQuery, scrollSearch: true) { groupPresentation.target = $0 }
                    ConversationSearchResults(workspace: workspace, query: trimmedQuery, keyboard: searchKeyboard)
                        .id(SearchIdentity(query: trimmedQuery, sync: workspace.sync))
                } else {
                    let g = groups
                    let firstID = Bot.firstCreatedID(in: workspace.bots)
                    ScrollView {
                        LazyVStack(spacing: 0) {
                            NativeGroupRows(workspace: workspace, collapsed: collapsed) { groupPresentation.target = $0 }
                            section("置顶", g.pinned, firstID: firstID, showHeader: true)
                            section("我的助手", g.rest, firstID: firstID, showHeader: false)
                            if g.pinned.isEmpty && g.rest.isEmpty && !collapsed {
                                VStack(spacing: 8) {
                                    Text("你的助手会出现在这里").font(Theme.font(12)).foregroundStyle(Theme.muted)
                                    Button { AgentUI.shared.createAgent() } label: {
                                        Text("创建第一个助手").font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.brandInk).contentShape(Rectangle())
                                    }
                                    .buttonStyle(.plain)
                                }
                                .frame(maxWidth: .infinity).padding(.top, 28)
                            }
                        }
                        .toneGlideContainer(fill: Theme.hoverLens, cornerRadius: collapsed ? ToneRadius.lg : ToneRadius.md, border: Theme.hoverLensEdge)
                    }
                    .scrollIndicators(.never)
                    .padding(.horizontal, collapsed ? -8 : 0)
                    .transition(.opacity.combined(with: .offset(x: -8)))
                    if collapsed {
                        dockAdd
                            .transition(.opacity.combined(with: .offset(x: -8)))
                    }
                }
            }
            if !(ui.agentsVisible && collapsed) {
                Spacer(minLength: 0)
            }
            accountRow
        }
        .padding(.horizontal, collapsed ? 8 : WorkspaceDirectory.inset).padding(.bottom, 10)
        .frame(maxHeight: .infinity)
        .onChange(of: agents.workspaceGeneration) { _, _ in
            agentDirectory = AgentSessionList.DirectoryCache()
        }
        .modifier(AgentSheetsHost(workspace: workspace))
        .sheet(item: Bindable(groupPresentation).target) { NativeGroupPanel(workspace: workspace, target: $0) }
        .sheet(isPresented: Bindable(AgentUI.shared).showCreateHub, onDismiss: {
            if let id = pendingCreatedGroupID {
                pendingCreatedGroupID = nil
                groupPresentation.target = NativeGroupTarget(id: id)
            }
        }) {
            CreateHubSheet(workspace: workspace, initialMode: .menu) { id in
                ui.page = .conversation
                preferences.selectedAgentID = id
                workspace.select(id)
            } onGroupCreated: { id in
                pendingCreatedGroupID = id
            }
        }
        .task(id: ui.railOpen) {
            guard ui.railOpen, focusSearchOnOpen else { return }
            focusSearchOnOpen = false
            try? await Task.sleep(for: .milliseconds(80))
            guard !Task.isCancelled, !ui.agentsVisible else { return }
            botSearchOpen = true
            searchFocused = true
        }
        #if DEBUG
        .task { await runAgentDebugCommands(workspace: workspace, ui: ui, preferences: preferences) }
        #endif
    }

    // MARK: Top (Bot | Agent switch)

    @ViewBuilder private var topBar: some View {
        if collapsed {
            VStack(spacing: 8) {
                RailToggleButton(glyph: .sidebarExpand, label: "展开左栏 (⌘B)", highlighted: false) {
                    toggleRail()
                }
                .accessibilityIdentifier("rail-toggle")
                SidebarModeSwitch(
                    active: ui.rootTab,
                    botUnread: botUnread,
                    agentWaiting: agentWaiting,
                    compact: true
                ) { ui.selectTab($0) }
                Rectangle()
                    .fill(Theme.borderStrong)
                    .frame(width: 28, height: 1)
                    .padding(.vertical, 2)
            }
            .frame(maxWidth: .infinity)
            .padding(.top, 10)
            .padding(.bottom, 4)
            .transition(.opacity.combined(with: .offset(x: -6)))
        } else {
            HStack(spacing: 4) {
                RailToggleButton(
                    glyph: ui.railOpen ? .sidebarCollapse : .sidebarExpand,
                    label: ui.railOpen ? "收起左栏 (⌘B)" : "固定展开左栏 (⌘B)",
                    highlighted: isPeeking
                ) {
                    toggleRail()
                }
                .accessibilityIdentifier("rail-toggle")
                SidebarModeSwitch(
                    active: ui.rootTab,
                    botUnread: botUnread,
                    agentWaiting: agentWaiting,
                    compact: false
                ) { next in
                    if next != ui.rootTab { botSearchOpen = false; ui.contactSearch = "" }
                    ui.selectTab(next)
                }
                RailIconButton(symbol: "plus", label: ui.agentsVisible ? "新建会话" : "新建") {
                    if ui.agentsVisible {
                        ui.agentTimeline = false
                        ui.agentBoard = false
                        ui.agentComposing = AgentNewTarget(deviceId: agents.selected?.deviceId ?? agents.devices.first(where: \.online)?.id ?? agents.devices.first?.id, cwd: agents.selected.flatMap { CliSessions.projectRoot($0) })
                    } else {
                        AgentUI.shared.showCreateHub = true
                    }
                }
                .disabled(ui.agentsVisible && agents.devices.isEmpty)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .frame(height: 56)
            .transition(.opacity.combined(with: .offset(x: -8)))
        }
    }

    // MARK: Search & create

    @ViewBuilder private var macBotToolbar: some View {
        HStack(spacing: 5) {
            if botSearchOpen || searching {
                HStack(spacing: 6) {
                    Image(systemName: "magnifyingglass").font(.system(size: 11.5)).foregroundStyle(Theme.muted)
                    TextField("搜索会话记录", text: Bindable(ui).contactSearch)
                        .textFieldStyle(.plain)
                        .focusEffectDisabled()
                        .font(Theme.font(12.5))
                        .accessibilityLabel("搜索会话记录")
                        .focused($searchFocused)
                        .onSubmit { if searching { _ = searchKeyboard.handle(.enter) } }
                        .onChange(of: searchFocused, initial: true) { _, focused in
                            if focused {
                                let keyboard = searchKeyboard
                                searchArrows.install { up in keyboard.handle(up ? .up : .down) }
                            } else {
                                searchArrows.remove()
                            }
                        }
                        .onDisappear { searchArrows.remove() }
                        .onExitCommand { botSearchOpen = false; ui.contactSearch = ""; searchFocused = false }
                        .onChange(of: query) { if query.count > ConversationSearch.maxLength { ui.contactSearch = String(query.prefix(ConversationSearch.maxLength)) } }
                    if !query.isEmpty {
                        Button { ui.contactSearch = ""; searchFocused = true } label: {
                            Image(systemName: "xmark.circle.fill").font(.system(size: 11.5)).foregroundStyle(Theme.muted).contentShape(Rectangle())
                        }
                        .buttonStyle(.plain).accessibilityLabel("清空搜索")
                    }
                }
                .padding(.horizontal, 9).frame(height: 28)
                .background(Theme.nexAgentSurface, in: Capsule())
                .overlay(Capsule().strokeBorder(Theme.nexAgentBorder, lineWidth: 1))

                Button("取消") {
                    botSearchOpen = false
                    ui.contactSearch = ""
                    searchFocused = false
                }
                .font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.muted)
                .buttonStyle(.plain)
            } else {
                macBotShortcut(title: "待办", count: workspace.state?.todoSummary?.total ?? 0, attention: workspace.state?.todoSummary?.attention == true, active: ui.page == .todos) {
                    FeltTaskMark(size: 20, tone: .bot)
                } action: {
                    ui.page = .todos
                }
                macBotShortcut(title: "知识库", count: 0, attention: false, active: ui.page == .library) {
                    FeltLibraryMark(size: 23)
                } action: {
                    ui.page = .library
                }
                Spacer(minLength: 4)
                Button {
                    botSearchOpen = true
                    searchFocused = true
                } label: {
                    Image(systemName: "magnifyingglass").font(.system(size: 12.5)).foregroundStyle(Theme.muted)
                        .frame(width: 28, height: 28).contentShape(Circle())
                }
                .buttonStyle(TonePressStyle(.icon)).help("搜索会话记录").accessibilityLabel("搜索会话记录")
            }
        }
        .frame(minHeight: 36)
        .padding(.vertical, 2)
    }

    private func macBotShortcut<Icon: View>(
        title: String,
        count: Int,
        attention: Bool,
        active: Bool,
        @ViewBuilder icon: () -> Icon,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            HStack(spacing: 4) {
                icon().font(.system(size: 16)).foregroundStyle(Theme.muted)
                Text(title).font(Theme.font(13, weight: .medium)).foregroundStyle(Theme.foreground).lineLimit(1)
                TodoCountBadge(count: count, attention: attention)
                Image(systemName: "chevron.right").font(.system(size: 8.5, weight: .semibold)).foregroundStyle(Theme.muted)
            }
            .padding(.horizontal, 9).frame(height: 28)
            .background(active ? Theme.sidebarAccent : .clear, in: RoundedRectangle(cornerRadius: 8))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    @ViewBuilder private var searchRow: some View {
        if collapsed {
            Button { focusSearchOnOpen = !ui.agentsVisible; ui.railOpen = true } label: {
                Image(systemName: "magnifyingglass").font(.system(size: 14)).foregroundStyle(Theme.muted)
                    .frame(width: 38, height: 34)
                    .recessedSurface(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                    .contentShape(Rectangle())
            }
            .buttonStyle(TonePressStyle(.icon)).help("搜索会话记录").accessibilityLabel("搜索会话记录")
            .padding(.bottom, 6)
        } else {
            let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
            HStack(spacing: 4) {
                HStack(spacing: 8) {
                    Image(systemName: "magnifyingglass").font(.system(size: 12.5)).foregroundStyle(Theme.muted)
                    TextField("搜索会话记录", text: Bindable(ui).contactSearch)
                        .textFieldStyle(.plain)
                        .focusEffectDisabled()
                        .font(Theme.font(13))
                        .accessibilityLabel("搜索会话记录")
                        .focused($searchFocused)
                        .onSubmit {
                            if searching { _ = searchKeyboard.handle(.enter) }
                        }
                        // The field editor keeps ↑↓ for itself, so a key monitor takes them while the field has focus.
                        .onChange(of: searchFocused, initial: true) { _, focused in
                            if focused {
                                // Only a shown result list registers a handler, so this is a no-op while not searching.
                                let keyboard = searchKeyboard
                                searchArrows.install { up in keyboard.handle(up ? .up : .down) }
                            } else {
                                searchArrows.remove()
                            }
                        }
                        .onDisappear { searchArrows.remove() }
                        .onKeyPress(.escape) {
                            guard !ui.contactSearch.isEmpty else { return .ignored }
                            ui.contactSearch = ""
                            return .handled
                        }
                        .onExitCommand {
                            if !ui.contactSearch.isEmpty { ui.contactSearch = "" }
                        }
                        .onChange(of: query) { if query.count > ConversationSearch.maxLength { ui.contactSearch = String(query.prefix(ConversationSearch.maxLength)) } }
                    if !query.isEmpty {
                        Button { ui.contactSearch = "" } label: {
                            Image(systemName: "xmark.circle.fill").font(.system(size: 12)).foregroundStyle(Theme.muted).contentShape(Rectangle())
                        }
                        .buttonStyle(.plain).help("清空搜索").accessibilityLabel("清空搜索")
                    }
                }
                .padding(.horizontal, 10).frame(minHeight: WorkspaceDirectory.actionHeight)
                .background {
                    if searchFocused {
                        shape.fill(Theme.card)
                    } else {
                        shape.fill(Color.clear).recessedSurface(shape)
                    }
                }

                RailIconButton(symbol: "plus", label: "新建") { AgentUI.shared.showCreateHub = true }
                    .disabled(workspace.state == nil)
            }
            .padding(.bottom, WorkspaceDirectory.gap)
        }
    }

    // MARK: Bottom account row

    private var accountRow: some View {
        let userName = resolvedNickname(workspace)
        let connected = workspace.connection == .connected
        return HStack(spacing: 4) {
            WorkspaceAccountTrigger(
                userName: userName,
                workspace: workspace,
                connected: connected,
                compact: collapsed,
                expanded: ui.accountMenuOpen
            ) {
                ui.accountMenuOpen.toggle()
            }
            .popover(isPresented: Bindable(ui).accountMenuOpen, arrowEdge: collapsed ? .trailing : .bottom) {
                AccountMenu(
                    userName: userName,
                    workspace: workspace,
                    connected: connected,
                    appearanceRaw: $appearanceRaw,
                    agents: agents,
                    openSettings: { ui.openSettings() },
                    editAvatar: { ui.accountMenuOpen = false; editingAvatar = true },
                    logout: {
                        ui.accountMenuOpen = false
                        ui.logoutConfirmOpen = true
                    }
                )
            }
            if !collapsed {
                RailIconButton(symbol: "gearshape", label: "设置") { ui.openSettings() }
            }
        }
        .frame(maxWidth: .infinity, alignment: collapsed ? .center : .leading)
        .padding(.top, 8)
        .sheet(isPresented: $editingAvatar) { UserAvatarPicker(workspace: workspace) }
    }

    // MARK: Contacts

    @ViewBuilder private func section(_ title: String, _ bots: [Bot], firstID: String?, showHeader: Bool) -> some View {
        if !bots.isEmpty {
            if !collapsed && showHeader {
                Text(title).font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.muted)
                    .frame(maxWidth: .infinity, alignment: .leading).padding(.horizontal, 10).padding(.top, 8).padding(.bottom, 2)
            }
            ForEach(bots) { bot in
                let selected = ui.page == .conversation && workspace.selectedBotID == bot.id
                let appearance = AgentAppearance.of(bot, firstID: firstID)
                let select = {
                    ui.closeTopic(botID: bot.id)
                    ui.page = .conversation
                    preferences.selectedAgentID = bot.id
                    workspace.showLatest(botID: bot.id)
                    workspace.select(bot.id)
                }
                Button(action: select) {
                    if collapsed {
                        DockRow(bot: bot, appearance: appearance, state: workspace.companionState(bot.id), selected: selected)
                    } else {
                        ContactRow(bot: bot, workspace: workspace, appearance: appearance, state: workspace.companionState(bot.id),
                                   phrase: workspace.state?.workingPhrase(botID: bot.id) ?? "",
                                   selected: selected)
                    }
                }
                .buttonStyle(TonePressStyle(.row))
                .overlay(alignment: .leading) {
                    if !collapsed, bot.isExternalBot {
                        ExternalBotListAvatarButton(workspace: workspace, bot: bot) { ui.openSettings(.devices) }
                    }
                }
                .help(collapsed ? bot.name : "")
                .accessibilityLabel(bot.name)
                .accessibilityAddTraits(selected ? .isSelected : [])
                if !collapsed {
                    CollaborationJobs(workspace: workspace, scope: .bot(bot.id), select: select)
                }
            }
        }
    }

    private var agentDockList: some View {
        let items = compactAgentSessions
        let pending = agents.pendingCounts
        let selectedKey = ui.agentComposing == nil && !ui.agentBoard ? agents.selectedKey : nil
        return ScrollView {
            LazyVStack(spacing: 4) {
                ForEach(items) { session in
                    let asked = pending[session.key] ?? 0
                    let shown = CliSessions.asked(session, pending: asked)
                    let tone = asked > 0 ? CliTone.waiting : CliSessions.tone(shown)
                    let selected = selectedKey == session.key
                    let title = agents.displayTitle(for: session)
                    Button {
                        ui.agentTimeline = false
                        ui.agentBoard = false
                        ui.agentComposing = nil
                        agents.select(session.key)
                    } label: {
                        AgentDockRow(engine: session.engine, tone: tone, selected: selected)
                    }
                    .buttonStyle(TonePressStyle(.row))
                    .help(title)
                    .accessibilityLabel(title)
                    .accessibilityAddTraits(selected ? .isSelected : [])
                }
            }
            .padding(.vertical, 2)
            .toneGlideContainer(fill: Theme.hoverLens, cornerRadius: ToneRadius.lg, border: Theme.hoverLensEdge)
        }
        .scrollIndicators(.never)
        .padding(.horizontal, -8)
        .frame(maxHeight: .infinity)
    }

    private var dockAdd: some View {
        DockAddButton(label: "新建") { AgentUI.shared.showCreateHub = true }
            .disabled(workspace.state == nil)
            .padding(.top, 6)
    }

    private var dockAgentAdd: some View {
        DockAddButton(label: "新建会话") {
            ui.agentTimeline = false
            ui.agentBoard = false
            ui.agentComposing = AgentNewTarget(session: agents.selected)
        }
        .disabled(agents.devices.isEmpty)
        .padding(.top, 6)
    }
}

// MARK: - Mode Switch

/// The 220 ms glide starts and ends at rest. SwiftUI adds an interrupted
/// animation's remaining movement to the new one, preserving position and velocity.
private struct SidebarGlide: CustomAnimation {
    func animate<V: VectorArithmetic>(value: V, time: TimeInterval, context: inout AnimationContext<V>) -> V? {
        let t = max(0, time / 0.22)
        guard t < 1 else { return nil }
        let u = 1 - t
        return value.scaled(by: 1 - u * u * u * u * (1 + 4 * t))
    }
}

private struct SidebarModeSwitch: View {
    let active: UIState.RootTab
    let botUnread: Int
    let agentWaiting: Int
    let compact: Bool
    let onSelect: (UIState.RootTab) -> Void
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.layoutDirection) private var direction
    @GestureState private var dragPosition: CGFloat?

    private var target: CGFloat { active == .bot ? 0 : 1 }
    private var reversed: Bool { !compact && direction == .rightToLeft }

    var body: some View {
        GeometryReader { proxy in
            // Each half has 3 pt of outer inset and 1 pt of the centre gap.
            let step = max(2, ((compact ? proxy.size.height : proxy.size.width) - 4) / 2)
            let position = dragPosition ?? target
            let layout = compact ? AnyLayout(VStackLayout(spacing: 2)) : AnyLayout(HStackLayout(spacing: 2))
            layout {
                ForEach(UIState.RootTab.allCases, id: \.self) { mode in
                    tab(mode, position: position)
                }
            }
            .padding(3)
            .background {
                SidebarModeThumb(position: position, step: step, compact: compact, reversed: reversed)
            }
            .recessedSurface(Capsule())
            .animation(reduceMotion || dragPosition != nil ? nil : Animation(SidebarGlide()), value: position)
            .contentShape(Capsule())
            .highPriorityGesture(scrub(step: step))
            .onKeyPress(compact ? .upArrow : .leftArrow) {
                onSelect(reversed ? .agent : .bot)
                return .handled
            }
            .onKeyPress(compact ? .downArrow : .rightArrow) {
                onSelect(reversed ? .bot : .agent)
                return .handled
            }
        }
        .frame(width: compact ? 40 : nil, height: compact ? 76 : 48)
        .accessibilityElement(children: .contain)
        .accessibilityLabel("切换 Bot 或 Agent")
    }

    private func scrub(step: CGFloat) -> some Gesture {
        func position(_ value: DragGesture.Value) -> CGFloat {
            let start = compact ? value.startLocation.y : value.startLocation.x
            let distance = compact ? value.translation.height : value.translation.width
            let startTab: CGFloat = start < step + 2 ? 0 : 1
            let origin = startTab == (reversed ? 1 - target : target) ? startTab : (start - 2) / step - 0.5
            let next = origin + distance / step
            return min(1, max(0, reversed ? 1 - next : next))
        }
        return DragGesture(minimumDistance: 4)
            .updating($dragPosition) { value, state, _ in state = position(value) }
            .onEnded { value in
                let velocity = compact ? value.velocity.height : value.velocity.width
                let lead = min(0.22, max(-0.22, velocity * 0.045 / step))
                let next: UIState.RootTab = position(value) + (reversed ? -lead : lead) >= 0.5 ? .agent : .bot
                if next != active { onSelect(next) }
            }
    }

    private func tab(_ mode: UIState.RootTab, position: CGFloat) -> some View {
        let selected = active == mode
        let count = selected ? 0 : (mode == .bot ? botUnread : agentWaiting)
        let label = mode == .bot ? "Bot，\(count) 条未读" : "Agent，\(count) 个等你处理"
        return Button {
            onSelect(mode)
        } label: {
            HStack(spacing: 6) {
                SidebarModeIcon(position: position, agent: mode == .agent, compact: compact,
                                reversed: reversed, reduceMotion: reduceMotion)
                if !compact {
                    Text(mode.rawValue)
                        .font(Theme.font(15, weight: selected ? .semibold : .medium))
                        .foregroundStyle(selected ? Theme.foreground : Theme.muted)
                        .lineLimit(1)
                        .minimumScaleFactor(0.86)
                }
            }
            .frame(minWidth: 0, maxWidth: .infinity)
            .frame(height: compact ? 34 : 42)
            .contentShape(Capsule())
            .overlay(alignment: .topTrailing) {
                if count > 0 {
                    badge(count, waiting: mode == .agent)
                        .allowsHitTesting(false)
                        .transition(.opacity)
                }
            }
        }
        .buttonStyle(TonePressStyle(.button))
        .accessibilityLabel(count > 0 ? label : mode.rawValue)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .help(mode.rawValue)
    }

    @ViewBuilder private func badge(_ count: Int, waiting: Bool) -> some View {
        if compact {
            Circle().fill(waiting ? Theme.approval : Theme.brand)
                .frame(width: 8, height: 8)
                .overlay(Circle().stroke(Theme.sidebar, lineWidth: 1.5))
                .offset(x: -4, y: 4)
        } else {
            Text(count > 99 ? "99+" : "\(count)")
                .font(Theme.font(10, weight: .semibold).monospacedDigit())
                .foregroundStyle(waiting ? Theme.approval : Theme.primaryForeground)
                .padding(.horizontal, 4)
                .frame(minWidth: 15, minHeight: 15)
                .fixedSize()
                .background(waiting ? .clear : Theme.primary, in: Capsule())
                .overlay(Capsule().stroke(waiting ? .clear : Theme.sidebar, lineWidth: 1))
                .offset(y: -4)
        }
    }
}

/// A single persistent thumb stretches along its travel axis. Its frame never
/// participates in label layout, even when a badge changes from 9 to 99+.
private struct SidebarModeThumb: View, Animatable {
    nonisolated var position: CGFloat
    let step: CGFloat
    let compact: Bool
    let reversed: Bool

    nonisolated var animatableData: CGFloat {
        get { position }
        set { position = newValue }
    }

    var body: some View {
        let progress = min(1, max(0, position))
        let stretch = 0.075 * sin(.pi * progress)
        let offset = (progress - 0.5) * step * (reversed ? -1 : 1)
        Capsule()
            .fill(.clear)
            .frame(width: compact ? 34 : step - 2, height: compact ? step - 2 : 42)
            .raisedSurface(Capsule())
            .scaleEffect(x: compact ? 1 - stretch * 0.38 : 1 + stretch,
                         y: compact ? 1 + stretch : 1 - stretch * 0.38)
            .offset(x: compact ? 0 : offset, y: compact ? offset : 0)
            .allowsHitTesting(false)
    }
}

private struct SidebarModeIcon: View, Animatable {
    nonisolated var position: CGFloat
    let agent: Bool
    let compact: Bool
    let reversed: Bool
    let reduceMotion: Bool

    nonisolated var animatableData: CGFloat {
        get { position }
        set { position = newValue }
    }

    var body: some View {
        let progress = min(1, max(0, position))
        let strength = agent ? progress : 1 - progress
        let wave = reduceMotion ? 0 : sin(.pi * progress)
        let lean = wave * (agent ? -1 : 1) * (reversed ? -1 : 1)
        let gaze = CGSize(width: compact ? 0 : lean * 0.74, height: compact ? lean * 0.74 : 0)
        PlushTabIcon(agent: agent, size: compact ? 20 : 26, activation: strength, gaze: gaze)
            .rotationEffect(.degrees(3 * lean), anchor: .bottom)
            .offset(y: -1.1 * wave * strength)
    }
}

// MARK: - Account Row Trigger

private struct WorkspaceAccountTrigger: View {
    let userName: String
    let workspace: WorkspaceStore
    let connected: Bool
    let compact: Bool
    let expanded: Bool
    let action: () -> Void
    @State private var hoveringAvatar = false

    var body: some View {
        HStack(spacing: 6) {
            Button(action: action) {
                UserAvatar(workspace: workspace, size: 28, connected: connected)
                    .padding(3)
                    .background(hoveringAvatar || expanded ? Theme.wash : .clear, in: Circle())
                    .contentShape(Circle())
            }
            .buttonStyle(.plain)
            .onHover { hoveringAvatar = $0 }
            .help(compact ? userName : "账号菜单")
            .accessibilityLabel("\(userName)，账号菜单")
            if !compact {
                VStack(alignment: .leading, spacing: 1) {
                    EditableNicknameView(
                        workspace: workspace,
                        font: Theme.font(14, weight: .medium),
                        compact: true,
                        tapCount: 1,
                        dismissEditing: expanded,
                        onStartEditing: { if expanded { action() } }
                    )
                    if !connected {
                        Text("正在重新连接…")
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.muted)
                            .lineLimit(1)
                    }
                }
                .layoutPriority(1)
                Spacer(minLength: 0)
            }
        }
        .padding(.horizontal, compact ? 3 : 5)
        .padding(.vertical, 3)
        .frame(maxWidth: compact ? nil : .infinity, alignment: .leading)
        .accessibilityElement(children: .contain)
    }
}

// MARK: - Sidebar Buttons & Rows

private struct WorkspaceRailButton: View {
    let title: String
    let symbol: String
    let active: Bool
    let collapsed: Bool
    var summary: TodoSummary? = nil
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        let count = summary?.total ?? 0
        Button(action: action) {
            HStack(spacing: 10) {
                Image(systemName: symbol).font(.system(size: 16, weight: .medium)).frame(width: 20)
                    .overlay(alignment: .topTrailing) {
                        if collapsed, let summary, summary.attention {
                            TodoCountBadge(count: summary.total, attention: true)
                                .fixedSize().offset(x: 10, y: -8)
                        }
                    }
                if !collapsed {
                    Text(title).font(Theme.font(13.5, weight: active ? .semibold : .medium)).lineLimit(1)
                    Spacer(minLength: 0)
                    if let summary { TodoCountBadge(count: summary.total, attention: summary.attention).fixedSize() }
                }
            }
            .foregroundStyle(active ? Theme.foreground : (hovering ? Theme.foreground : Theme.muted))
            .padding(.horizontal, collapsed ? 0 : WorkspaceDirectory.labelInset)
            .frame(maxWidth: .infinity, minHeight: WorkspaceDirectory.navigationHeight)
            .background {
                if active {
                    shape.fill(Color.clear).raisedSurface(shape, fill: Theme.selectedRow)
                }
            }
            .contentShape(shape)
        }
        .buttonStyle(TonePressStyle(.row))
        .onHover { hovering = $0 }
        .toneGlideItem(id: title, suppressed: active)
        .help(collapsed ? title : "")
        .accessibilityLabel(count > 0 ? "\(title)，\(count) 项需要处理" : title)
        .accessibilityAddTraits(active ? .isSelected : [])
    }
}

/// Option A sidebar expand/collapse button (`> ≡` / `< ≡`) with subtle hover cue.
private struct RailToggleButton: View {
    let glyph: LucideGlyph
    let label: String
    let highlighted: Bool
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        Button(action: action) {
            LucideIcon(glyph: glyph, size: 17, lineWidth: 1.75)
                .foregroundStyle(highlighted ? Theme.brandInk : (hovering ? Theme.foreground : Theme.muted))
                .frame(width: 32, height: 32)
                .background(highlighted || hovering ? Theme.wash : .clear, in: shape)
                .contentShape(shape)
        }
        .buttonStyle(TonePressStyle(.icon))
        .onHover { hovering = $0 }
        .help(label)
        .accessibilityLabel(label)
    }
}

/// Soft rounded `+` button at the bottom of the collapsed icon rail.
private struct DockAddButton: View {
    let label: String
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 13, style: .continuous)
        Button(action: action) {
            Image(systemName: "plus")
                .font(.system(size: 16, weight: .medium))
                .foregroundStyle(Theme.foreground)
                .frame(width: 42, height: 40)
                .background(hovering ? Theme.wash : Theme.secondary, in: shape)
                .contentShape(shape)
        }
        .buttonStyle(TonePressStyle(.icon))
        .onHover { hovering = $0 }
        .help(label)
        .accessibilityLabel(label)
    }
}

/// Compact Agent session icon tile for the collapsed narrow rail.
private struct AgentDockRow: View {
    let engine: CliEngine
    let tone: CliTone
    let selected: Bool

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 13, style: .continuous)
        AgentEngineIcon(
            engine: engine,
            tone: tone,
            size: 30,
            showStatusDot: tone == .running || tone == .waiting || tone == .offline,
            dotHalo: selected ? Theme.selectedRow : Theme.sidebar
        )
        .frame(width: 44, height: 44)
        .background {
            if selected {
                shape.fill(Color.clear).raisedSurface(shape, fill: Theme.selectedRow)
            }
        }
        .contentShape(shape)
        .frame(maxWidth: .infinity)
    }
}

/// Square icon button in the sidebar (32×32 default, 10pt radius, wash on hover).
private struct RailIconButton: View {
    let symbol: String
    let label: String
    var size: CGFloat = 32
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        Button(action: action) {
            Image(systemName: symbol).font(.system(size: 14, weight: .medium))
                .foregroundStyle(hovering ? Theme.foreground : Theme.muted)
                .frame(width: size, height: size)
                .background(hovering ? Theme.wash : .clear, in: shape)
                .contentShape(shape)
        }
        .buttonStyle(TonePressStyle(.icon))
        .onHover { hovering = $0 }
        .help(label).accessibilityLabel(label)
    }
}

private struct ExternalBotListAvatarButton: View {
    let workspace: WorkspaceStore
    let bot: Bot
    let onOpenDevices: () -> Void

    var body: some View {
        ExternalBotDeviceMenu(workspace: workspace, botID: bot.id, onOpenDevices: onOpenDevices) {
            Color.clear.frame(width: 48, height: 48).contentShape(Rectangle())
        }
        .padding(.leading, 4)
        .help(bot.externalLinkedDeviceID != nil ? "唤醒或管理云电脑" : "查看连接状态")
    }
}

/// A new search starts when the text changes or the account's Core does (another Core or a restart).
private struct SearchIdentity: Hashable {
    let query: String
    let coreID: String?, bootID: String?
    init(query: String, sync: SyncIdentity?) {
        self.query = query; coreID = sync?.coreId; bootID = sync?.bootId
    }
}

struct ContactRow: View {
    let bot: Bot
    let workspace: WorkspaceStore
    let appearance: AgentAppearance
    let state: CompanionState
    let phrase: String
    let selected: Bool
    @Environment(ContactPreferences.self) private var preferences
    @State private var hovering = false

    private var hasLifecycleMenu: Bool { bot.row.int("memory_epoch") != nil }

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        HStack(spacing: 10) {
            // Sidebar contacts move only while thinking or working; idle and approval stay still.
            AgentAvatar(appearance: appearance, state: state, size: 40, animated: preferences.motionEnabled && (state == .thinking || state == .working))
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(bot.name)
                        .font(Theme.font(14, weight: .medium))
                        .foregroundStyle(Theme.foreground)
                        .lineLimit(1)
                    Spacer(minLength: 4)
                    ZStack(alignment: .trailing) {
                        if let at = bot.lastMessageAt {
                            Text(TimeFormat.formatShortTime(at))
                                .font(Theme.font(12).monospacedDigit())
                                .foregroundStyle(Theme.muted)
                                .fixedSize()
                                .opacity(hovering && hasLifecycleMenu ? 0 : 1)
                                .animation(.easeOut(duration: 0.14), value: hovering)
                        }
                        if hasLifecycleMenu {
                            AssistantActionsMenu(workspace: workspace, bot: bot)
                                .frame(height: 18)
                                .opacity(hovering ? 1 : 0)
                                .animation(.easeOut(duration: 0.14), value: hovering)
                                .allowsHitTesting(hovering)
                        }
                    }
                }
                HStack(spacing: 6) {
                    let work = workspace.collaborationLine(.bot(bot.id))
                    if let work {
                        Text(work).font(Theme.font(12.5)).foregroundStyle(Theme.approval).lineLimit(1)
                    } else if !phrase.isEmpty && workspace.collaborations.open(.bot(bot.id)).isEmpty {
                        Text(phrase).font(Theme.font(12.5)).foregroundStyle(Theme.muted).lineLimit(1)
                    } else {
                        Text(Self.preview(bot)).font(Theme.font(12.5)).foregroundStyle(Theme.muted).lineLimit(1)
                    }
                    Spacer(minLength: 4)
                    if bot.unreadCount > 0 {
                        Text(bot.unreadCount > 99 ? "99+" : "\(bot.unreadCount)")
                            .font(Theme.font(11, weight: .semibold).monospacedDigit())
                            .foregroundStyle(Theme.primaryForeground)
                            .frame(minWidth: 18, minHeight: 18).padding(.horizontal, bot.unreadCount > 9 ? 5 : 0)
                            .background(Theme.primary, in: Capsule())
                            .accessibilityLabel("\(bot.unreadCount) 条未读")
                    }
                }
            }
        }
        .padding(.horizontal, 8).padding(.vertical, 8)
        .background {
            if selected {
                shape.fill(Theme.selectedRow).overlay(shape.strokeBorder(Theme.border, lineWidth: 1))
            }
        }
        .contentShape(shape)
        .toneGlideItem(id: "bot:\(bot.id)", suppressed: selected)
        .onHover { hovering = $0 }
        .padding(.vertical, 1)
    }

    // Hovering and selecting a row should not parse attachments and Markdown again.
    private static let previews = BoundedValueCache<UTF8StringKey, String>(
        countLimit: 128, maxEntryCost: 16_384, maxTotalCost: 256_000
    )

    /// Port of the web contact preview: last message, else the instructions, else 开始一段对话.
    static func preview(_ bot: Bot) -> String {
        if let text = bot.lastMessage, !text.isEmpty {
            let key = UTF8StringKey(text)
            let preview: String
            if let hit = previews.get(key) {
                preview = hit
            } else {
                preview = AttachmentLink.preview(text)
                previews.set(preview, for: key, cost: text.utf8.count)
            }
            if !preview.isEmpty { return preview }
        }
        if !bot.instructions.isEmpty { return bot.instructions.replacingOccurrences(of: "\n", with: " ") }
        return "开始一段对话"
    }
}

/// The collapsed rail: compact avatar tile with raised selection and an unread dot.
struct DockRow: View {
    let bot: Bot
    let appearance: AgentAppearance
    let state: CompanionState
    let selected: Bool
    @Environment(ContactPreferences.self) private var preferences

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous)
        AgentAvatar(appearance: appearance, state: state, size: 38, animated: preferences.motionEnabled && (state == .thinking || state == .working))
            .padding(5)
            .background {
                if selected {
                    shape.fill(Theme.selectedRow).overlay(shape.strokeBorder(Theme.border, lineWidth: 1))
                }
            }
            .overlay(alignment: .topTrailing) {
                if bot.unreadCount > 0 {
                    Circle().fill(Theme.brand).frame(width: 9, height: 9)
                        .overlay(Circle().strokeBorder(Theme.sidebar, lineWidth: 1.5))
                        .padding(.top, 4).padding(.trailing, 4)
                        .accessibilityLabel("\(bot.unreadCount) 条未读")
                }
            }
            .contentShape(shape)
            .toneGlideItem(id: "bot:\(bot.id)", suppressed: selected)
            .frame(maxWidth: .infinity)
            .padding(.vertical, 2)
    }
}

/// ↑ / ↓ for the sidebar search results while the search field has focus. The field editor consumes arrow keys before
/// `onKeyPress` sees them, so a local key monitor takes them first; any other key, or a modified arrow, passes through.
@MainActor
final class SearchArrowKeyMonitor {
    private var token: Any?

    func install(_ onArrow: @escaping @MainActor (_ up: Bool) -> Bool) {
        remove()
        token = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            let code = event.keyCode
            guard code == 125 || code == 126 else { return event }
            let flags = event.modifierFlags.intersection([.shift, .control, .option, .command])
            guard flags.isEmpty else { return event }
            let handled = MainActor.assumeIsolated { onArrow(code == 126) }
            return handled ? nil : event
        }
    }

    func remove() {
        if let token { NSEvent.removeMonitor(token) }
        token = nil
    }
}
