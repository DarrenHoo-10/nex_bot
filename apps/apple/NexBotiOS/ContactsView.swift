import SwiftUI
import NexClientKit

struct ContactsView: View {
    let model: AppModel
    let workspace: WorkspaceStore
    let agents: CliAgentsModel
    @Bindable var nav: Navigation
    @Environment(ContactPreferences.self) private var preferences
    @Environment(\.horizontalSizeClass) private var sizeClass
    @State private var query = ""
    @State private var showCreate = false
    @State private var showCreateHub = false
    @State private var pendingCreatedGroupID: String?
    @State private var groupTarget: NativeGroupTarget?
    @State private var errorText: String?
    @State private var agentTabMounted = false

    private var groups: (pinned: [Bot], rest: [Bot]) { preferences.groups(of: workspace.bots) }
    private var trimmedQuery: String { query.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var searching: Bool { !trimmedQuery.isEmpty }
    // The library supplies its own shelf navigation / outline, including on iPad.
    private var isSplit: Bool { sizeClass == .regular && nav.rootTab == .bot && !nav.path.contains(.library) }
    private var totalBotUnread: Int { workspace.bots.reduce(0) { $0 + max(0, $1.unreadCount) } }

    var body: some View {
        Group {
            if sizeClass == .regular {
                HStack(spacing: 0) {
                    if nav.sideRailOpen {
                        RootSideRail(
                            active: nav.rootTab,
                            botUnread: nav.rootTab != .bot ? totalBotUnread : 0,
                            agentWaiting: nav.rootTab != .agent ? agentWaitingCount : 0,
                            initial: accountInitial(workspace),
                            connected: workspace.connection == .connected,
                            onCollapse: { nav.sideRailOpen = false },
                            onSelect: { nav.selectTab($0) }
                        )
                    }
                    Group {
                        if isSplit {
                            NavigationSplitView {
                                sidebarColumn
                                    .background { WorkspaceSurface(kind: .stage) }
                                    .toolbar(.hidden, for: .navigationBar)
                                    .safeAreaInset(edge: .top, spacing: 0) {
                                        if workspace.state != nil, let notice = workspace.notice { NoticeBanner(text: notice) }
                                    }
                            } detail: {
                                NavigationStack(path: $nav.path) {
                                    splitDetailRoot
                                        .navigationDestination(for: Navigation.Route.self) { route in
                                            nav.destination(for: route, model: model, workspace: workspace, agents: agents)
                                        }
                                }
                            }
                        } else {
                            NavigationStack(path: $nav.path) {
                                sidebarColumn
                                    .background { WorkspaceSurface(kind: nav.rootTab == .agent ? .nexAgent : .stage) }
                                    .toolbar(.hidden, for: .navigationBar)
                                    .navigationDestination(for: Navigation.Route.self) { route in
                                        nav.destination(for: route, model: model, workspace: workspace, agents: agents)
                                    }
                                    .safeAreaInset(edge: .top, spacing: 0) {
                                        if workspace.state != nil, let notice = workspace.notice { NoticeBanner(text: notice) }
                                    }
                            }
                        }
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
                .overlay(alignment: .leading) {
                    if !nav.sideRailOpen {
                        RootSideRailExpandHandle(
                            agentSurface: nav.rootTab == .agent,
                            botUnread: nav.rootTab != .bot ? totalBotUnread : 0,
                            agentWaiting: nav.rootTab != .agent ? agentWaitingCount : 0,
                            onExpand: { nav.sideRailOpen = true }
                        )
                    }
                }
                .animation(.easeOut(duration: 0.24), value: nav.sideRailOpen)
            } else {
                NavigationStack(path: $nav.path) {
                    sidebarColumn
                        .background { WorkspaceSurface(kind: nav.rootTab == .agent ? .nexAgent : .stage) }
                        .toolbar(.hidden, for: .navigationBar)
                        .navigationDestination(for: Navigation.Route.self) { route in
                            nav.destination(for: route, model: model, workspace: workspace, agents: agents)
                        }
                        .safeAreaInset(edge: .top, spacing: 0) {
                            if workspace.state != nil, let notice = workspace.notice { NoticeBanner(text: notice) }
                        }
                        .safeAreaInset(edge: .bottom, spacing: 0) {
                            RootBottomTabBar(
                                active: nav.rootTab,
                                botUnread: nav.rootTab != .bot ? totalBotUnread : 0,
                                agentWaiting: nav.rootTab != .agent ? agentWaitingCount : 0,
                                initial: accountInitial(workspace),
                                connected: workspace.connection == .connected,
                                onSelect: { nav.selectTab($0) }
                            )
                        }
                }
            }
        }
        .onChange(of: isSplit, initial: true) { _, split in
            nav.isSplit = split
        }
        .onChange(of: nav.rootTab, initial: true) { _, tab in
            if tab == .agent && !agentTabMounted { agentTabMounted = true }
        }
        .sheet(item: $groupTarget) { NativeGroupPanel(workspace: workspace, target: $0) }
        .sheet(isPresented: $showCreateHub, onDismiss: {
            if let id = pendingCreatedGroupID {
                pendingCreatedGroupID = nil
                groupTarget = NativeGroupTarget(id: id)
            }
        }) {
            CreateHubSheet(workspace: workspace, initialMode: .menu) { id in
                workspace.select(id)
                preferences.selectedAgentID = id
                if isSplit { nav.path = [] } else { nav.openChat(id) }
            } onGroupCreated: { id in
                pendingCreatedGroupID = id
            }
        }
        .sheet(isPresented: $showCreate) {
            AgentEditorSheet(workspace: workspace) { id in
                workspace.select(id)
                preferences.selectedAgentID = id
                if isSplit { nav.path = [] } else { nav.openChat(id) }
            }
        }
        .errorAlert($errorText)
        #if DEBUG
        .task { UIDebug.shared.start() }
        #endif
        .debugCommand { command, arg in
            switch command {
            case "createagent": showCreate = true
            case "search": query = arg
            case "pinfirst": if let id = workspace.bots.first?.id { preferences.togglePin(id) }
            case "pinlast": if let id = workspace.bots.last?.id { preferences.togglePin(id) }
            default: break
            }
        }
    }

    @ViewBuilder private var sidebarColumn: some View {
        let showBot = nav.rootTab == .bot
        let showAgent = nav.rootTab == .agent
        ZStack {
            botTabColumn
                .opacity(showBot ? 1 : 0)
                .allowsHitTesting(showBot)
                .accessibilityHidden(!showBot)
                .disabled(!showBot)
                .zIndex(showBot ? 1 : 0)
            if agentTabMounted || showAgent {
                VStack(spacing: 0) {
                    header
                    AgentSessionsView(model: agents, workspace: workspace, openModelSettings: { nav.openSettings(.model) }) { id in
                        nav.rootTab = .bot
                        workspace.select(id)
                        preferences.selectedAgentID = id
                        if !isSplit { nav.openChat(id) }
                    }
                }
                .opacity(showAgent ? 1 : 0)
                .allowsHitTesting(showAgent)
                .accessibilityHidden(!showAgent)
                .disabled(!showAgent)
                .zIndex(showAgent ? 1 : 0)
            }
            if nav.rootTab == .me {
                MeView(model: model, workspace: workspace)
                    .zIndex(2)
            }
        }
    }

    private var botTabColumn: some View {
        VStack(spacing: 0) {
            header
            searchField
                .padding(.horizontal, WorkspaceDirectory.inset).padding(.bottom, WorkspaceDirectory.gap)
                .disabled(workspace.state == nil)
            VStack(spacing: 0) {
                Button { nav.selectedTodo = nil; nav.push(.todos) } label: {
                    HStack {
                        Label("待办", systemImage: "checklist")
                        Spacer(minLength: 8)
                        if let summary = workspace.state?.todoSummary {
                            TodoCountBadge(count: summary.total, attention: summary.attention)
                        }
                    }
                    .padding(.horizontal, 12)
                    .frame(maxWidth: .infinity, minHeight: WorkspaceDirectory.navigationHeight, alignment: .leading)
                    .contentShape(Rectangle())
                }
                Divider().padding(.horizontal, 12)
                Button { nav.push(.library) } label: {
                    Label("知识库", systemImage: "books.vertical")
                        .padding(.horizontal, 12)
                        .frame(maxWidth: .infinity, minHeight: WorkspaceDirectory.navigationHeight, alignment: .leading)
                        .contentShape(Rectangle())
                }
            }
            .buttonStyle(.plain).font(.system(size: 15, weight: .medium)).foregroundStyle(Theme.foreground)
            .glass(RoundedRectangle(cornerRadius: 16), strong: true, lift: .card)
            .padding(.horizontal, WorkspaceDirectory.inset).padding(.bottom, WorkspaceDirectory.gap)
            .disabled(workspace.state == nil)
            content
        }
    }

    @ViewBuilder private var splitDetailRoot: some View {
        let targetID = preferences.selectedAgentID.flatMap { id in workspace.bots.contains(where: { $0.id == id }) ? id : nil }
            ?? workspace.selectedBotID
            ?? workspace.bots.first?.id
        if let id = targetID {
            if id == workspace.financeBotID {
                FinanceTopicsView(workspace: workspace, botID: id, onOpenDetail: { nav.openAgentDetail(id) })
                    .id(id)
            } else {
                ChatView(workspace: workspace, botID: id)
                    .id(id)
            }
        } else {
            welcome
        }
    }

    @ViewBuilder private var content: some View {
        if workspace.state == nil {
            VStack(spacing: 12) {
                ProgressView()
                Text(workspace.notice ?? "正在连接…").font(.footnote).foregroundStyle(Theme.muted)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            list
        }
    }

    private var list: some View {
        let groups = groups
        let labelInset = WorkspaceDirectory.inset + WorkspaceDirectory.labelInset
        return List {
            // Groups share the heading's row: with none, a row of their own still took the list's minimum row height.
            VStack(alignment: .leading, spacing: 0) {
                HStack {
                    Text("对话").font(.footnote).foregroundStyle(Theme.muted)
                    Spacer()
                    Text("\(workspace.bots.count)").font(.footnote).foregroundStyle(Theme.muted)
                }
                .frame(minHeight: WorkspaceDirectory.labelHeight)
                if workspace.pendingApprovalCount > 0 { approvalBanner.padding(.bottom, 8) }
                NativeGroupRows(workspace: workspace, query: trimmedQuery) { groupTarget = $0 }.padding(.top, 2)
            }
            .listRowInsets(EdgeInsets(top: 0, leading: labelInset, bottom: 4, trailing: labelInset)).plainRow()
            if searching {
                ConversationSearchRows(workspace: workspace, query: trimmedQuery) { match in
                    preferences.selectedAgentID = match.botID
                    workspace.openSearchResult(match)
                    nav.openChat(match.botID)
                }
                .id(SearchIdentity(query: trimmedQuery, sync: workspace.sync))
            } else {
                if groups.pinned.isEmpty && groups.rest.isEmpty {
                    welcome.plainRow()
                }
                if !groups.pinned.isEmpty { section("置顶", groups.pinned, showHeader: true) }
                if !groups.rest.isEmpty { section("我的 Agent", groups.rest, showHeader: false) }
            }
        }
        .listStyle(.plain)
        .scrollContentBackground(.hidden)
        .refreshable { await workspace.refresh() }
    }

    @ViewBuilder private func section(_ title: String, _ bots: [Bot], showHeader: Bool) -> some View {
        if showHeader {
            Text(title).font(.caption.weight(.semibold)).foregroundStyle(Theme.muted)
                .listRowInsets(EdgeInsets(top: 8, leading: 22, bottom: 2, trailing: 22)).plainRow()
        }
        ForEach(bots) { bot in
            Button {
                preferences.selectedAgentID = bot.id
                workspace.showLatest(botID: bot.id)
                workspace.select(bot.id)
                if isSplit { nav.path = [] } else { nav.push(.chat(bot.id)) }
            } label: {
                ContactRow(bot: bot, workspace: workspace)
            }
            .buttonStyle(.plain)
            .overlay(alignment: .topTrailing) {
                if bot.row.int("memory_epoch") != nil { AssistantActionsMenu(workspace: workspace, bot: bot).padding(.trailing, 6) }
            }
            .listRowInsets(EdgeInsets(top: 3, leading: 12, bottom: 3, trailing: 12)).plainRow()
            .swipeActions(edge: .leading) {
                pinButton(bot).tint(Theme.brand)
            }
            .contextMenu {
                pinButton(bot)
                Button { nav.openAgentDetail(bot.id) } label: { Label("助手详情", systemImage: "info.circle") }
            }
        }
    }

    private func pinButton(_ bot: Bot) -> some View {
        let pinned = preferences.isPinned(bot.id)
        return Button { preferences.togglePin(bot.id) } label: {
            Label(pinned ? "取消置顶" : "置顶联系人", systemImage: pinned ? "pin.slash" : "pin")
        }
    }

    /// 创建你的第一个 Agent.
    private var welcome: some View {
        VStack(spacing: 14) {
            Spacer()
            BrandMark(size: 56)
            Text("创建你的第一个 Agent").font(.title3.weight(.bold))
            Text("给它一个名字，身份与职责可以之后补充。消息、记忆和工作会持续保留。")
                .font(.subheadline).foregroundStyle(Theme.muted).multilineTextAlignment(.center)
            Button("创建 Agent") { showCreate = true }
                .buttonStyle(PillButtonStyle(primary: true)).padding(.top, 6)
            Spacer()
            Spacer()
        }
        .padding(.horizontal, 36)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var header: some View {
        let isAgent = nav.rootTab == .agent
        return HStack(spacing: 8) {
            HStack(spacing: 8) {
                BrandMark(size: 28, agent: isAgent)
                Text(isAgent ? "NexAgent" : "NexBot")
                    .font(.system(size: 17, weight: .bold))
                    .foregroundStyle(isAgent ? Theme.nexAgentInk : Theme.foreground)
                    .lineLimit(1)
            }
            .padding(.vertical, 3)
            Spacer(minLength: 4)
            if !isAgent {
                Button { showCreateHub = true } label: {
                    Image(systemName: "plus").font(.system(size: 16, weight: .medium)).foregroundStyle(Theme.foreground)
                        .frame(width: 36, height: 36).glass(Circle(), strong: true, lift: .card)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("新建")
            }
        }
        .frame(minHeight: 44)
        .padding(.horizontal, WorkspaceDirectory.inset).padding(.vertical, WorkspaceDirectory.gap)
    }

    private var agentWaitingCount: Int {
        max(workspace.state?.cliAgents?.waiting ?? 0, agents.waitingCount)
    }

    private var searchField: some View {
        HStack(spacing: 8) {
            Image(systemName: "magnifyingglass").foregroundStyle(Theme.muted)
            TextField("搜索会话记录", text: $query)
                .textInputAutocapitalization(.never).autocorrectionDisabled()
                .accessibilityLabel("搜索会话记录")
                .onChange(of: query) { if query.count > ConversationSearch.maxLength { query = String(query.prefix(ConversationSearch.maxLength)) } }
            if !query.isEmpty {
                Button { query = "" } label: { Image(systemName: "xmark.circle.fill").foregroundStyle(Theme.muted) }
                    .buttonStyle(.plain).accessibilityLabel("清空搜索")
            }
        }
        .font(.subheadline)
        .padding(.horizontal, 12).frame(minHeight: WorkspaceDirectory.actionHeight)
        .background(Theme.wash, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
    }

    private var approvalBanner: some View {
        Button { nav.push(.approvals) } label: {
            HStack(spacing: 10) {
                Image(systemName: "checkmark.shield").foregroundStyle(Theme.approval)
                Text("\(workspace.pendingApprovalCount) 项待你批准").font(.subheadline.weight(.semibold))
                Spacer()
                Image(systemName: "chevron.right").font(.caption.weight(.semibold)).foregroundStyle(Theme.muted)
            }
            .padding(.horizontal, 14).padding(.vertical, 12)
            .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).stroke(Theme.approval.opacity(0.5)))
        }
        .buttonStyle(.plain)
    }
}

/// A new search starts when the text changes or the account's history generation does (Core restarted, privacy reset).
private struct SearchIdentity: Hashable {
    let query: String
    let coreID: String?, bootID: String?, privacyEpoch: Int?
    init(query: String, sync: SyncIdentity?) {
        self.query = query; coreID = sync?.coreId; bootID = sync?.bootId; privacyEpoch = sync?.privacyEpoch
    }
}

extension View {
    /// A list row without separator, background or default chrome.
    func plainRow() -> some View { listRowSeparator(.hidden).listRowBackground(Color.clear) }
}

struct ContactRow: View {
    let bot: Bot
    let workspace: WorkspaceStore

    private var phrase: String { workspace.state?.workingPhrase(botID: bot.id) ?? "" }

    var body: some View {
        HStack(spacing: 12) {
            workspace.avatar(of: bot, size: 40)
            VStack(alignment: .leading, spacing: 3) {
                HStack(alignment: .firstTextBaseline) {
                    Text(bot.name).font(.subheadline.weight(.semibold)).lineLimit(1)
                    Spacer()
                    if bot.row.int("memory_epoch") != nil { Spacer().frame(width: 28) }
                }
                HStack(alignment: .center) {
                    Text(preview).font(.footnote).foregroundStyle(phrase.isEmpty ? Theme.muted : Theme.identityAccent).lineLimit(1)
                    Spacer(minLength: 4)
                    if let date = bot.lastMessageAt {
                        Text(TimeFormat.formatShortTime(date)).font(.caption2).foregroundStyle(Theme.muted).fixedSize()
                    }
                    if bot.unreadCount > 0 {
                        Text(bot.unreadCount > 99 ? "99+" : "\(bot.unreadCount)")
                            .font(.caption2.weight(.bold)).foregroundStyle(Theme.primaryForeground)
                            .frame(minWidth: 18, minHeight: 18).padding(.horizontal, 2)
                            .background(Theme.primary, in: Capsule())
                            .accessibilityLabel("\(bot.unreadCount) 条未读")
                    }
                }
            }
        }
        .padding(.horizontal, 12).padding(.vertical, 10)
        .background(Theme.glassStrong, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(Theme.glassEdge))
        .contentShape(Rectangle())
    }

    /// Task phrase, else the last message, else the instructions, else 开始一段对话.
    private var preview: String {
        if !phrase.isEmpty { return phrase }
        if let last = bot.lastMessage, !last.isEmpty {
            let flat = AttachmentLink.preview(last)
            if !flat.isEmpty { return flat }
        }
        let instructions = bot.instructions.replacingOccurrences(of: "\n", with: " ").trimmingCharacters(in: .whitespaces)
        return instructions.isEmpty ? "开始一段对话" : instructions
    }
}
