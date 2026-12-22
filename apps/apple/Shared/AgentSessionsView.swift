import SwiftUI
import NexClientKit
import UniformTypeIdentifiers
#if os(macOS)
import AppKit
#else
import UIKit
#endif

extension CliTone {
    var color: Color {
        switch self {
        case .running: Theme.success
        case .waiting: Theme.approval
        case .idle: Theme.nexAgentAccent
        case .stopped, .offline: Theme.offline
        }
    }
}

/// A short status label in the colour of its tone.
struct CliChip: View {
    let text: String
    let tone: CliTone
    var customColor: Color? = nil

    var body: some View {
        let fg = customColor ?? tone.color
        Text(text).font(Theme.font(11, weight: .medium)).foregroundStyle(fg)
            .padding(.horizontal, 8).padding(.vertical, 2)
            .background(fg.opacity(0.14), in: Capsule())
    }
}

/// "NexAgent": the coding-agent workbench of the person's computers.
/// On macOS the session list lives directly in the left sidebar (`ContactsList`) so this view renders the right-hand
/// detail pane. On iOS it renders the list and pushes sessions or the new-session composer.
struct AgentSessionsView: View {
    let model: CliAgentsModel
    let workspace: WorkspaceStore
    let openModelSettings: () -> Void
    var openStatsDate: ((String) -> Void)? = nil
    /// After 交给助手: show the assistant's conversation.
    let openAssistant: (String) -> Void
    @Environment(\.scenePhase) private var scenePhase
    @State private var errorText = ""
    #if os(macOS)
    @Environment(\.macRailExpand) private var macRailExpand
    @Binding var timelineOpen: Bool
    @Binding var boardOpen: Bool
    @Binding var composing: AgentNewTarget?
    init(model: CliAgentsModel, workspace: WorkspaceStore, composing: Binding<AgentNewTarget?>, timelineOpen: Binding<Bool> = .constant(false), boardOpen: Binding<Bool> = .constant(false), openModelSettings: @escaping () -> Void, openStatsDate: ((String) -> Void)? = nil, openAssistant: @escaping (String) -> Void) {
        self.openModelSettings = openModelSettings
        self.openStatsDate = openStatsDate
        self.model = model
        self.workspace = workspace
        self._timelineOpen = timelineOpen
        self._boardOpen = boardOpen
        self._composing = composing
        self.openAssistant = openAssistant
    }
    #else
    /// the new-session page, while it is open
    @Environment(Navigation.self) private var navigation: Navigation?
    @State private var composing: AgentNewTarget?
    @State private var timelineOpen = false
    @State private var boardOpen = false
    @State private var boardSession: CliSessionKey?
    @State private var boardPeek: AgentPeekTarget?
    @State private var peekDestination: CliSessionKey?
    @State private var pushed: CliSessionKey?
    @State private var mountedStack: UUID?
    @State private var autoFocusKey: CliSessionKey?
    @State private var externalPeek: AgentPeekTarget?
    private let isActive: Bool
    private let directoryCache: AgentSessionList.DirectoryCache
    init(model: CliAgentsModel, workspace: WorkspaceStore, directoryCache: AgentSessionList.DirectoryCache, isActive: Bool = true, openModelSettings: @escaping () -> Void, openAssistant: @escaping (String) -> Void) {
        self.openModelSettings = openModelSettings
        self.model = model
        self.workspace = workspace
        self.directoryCache = directoryCache
        self.isActive = isActive
        self.openAssistant = openAssistant
    }
    #endif

    var body: some View {
        layout
            #if os(macOS)
            .task { model.start() }
            .onDisappear { model.suspend() }
            .onChange(of: scenePhase) { _, phase in
                if phase == .active { model.reconnect() }
            }
            #endif
    }

    private var linkText: String {
        switch model.link {
        case .connecting where !model.loaded: "正在连接"
        case .closed: "连接已断开"
        case .idle, .connecting, .open, .reconnecting: ""
        }
    }

    private var pauseBanner: some View {
        Group {
            if model.automationPaused {
                HStack(spacing: 8) {
                    Text("已暂停所有自动派活、协作和自动续跑，你自己发的消息不受影响。")
                        .font(.caption)
                        .foregroundStyle(Theme.nexAgentInk)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 8)
                    Button("恢复") {
                        Task {
                            errorText = ""
                            do { try await model.setAutomationPaused(false) }
                            catch { errorText = CliErrorText.text(for: error, fallback: "恢复失败") }
                        }
                    }
                    .font(.caption.weight(.medium))
                    .buttonStyle(.plain)
                    .foregroundStyle(Theme.nexAgentAccent)
                    .disabled(model.automationPauseBusy)
                }
                .padding(.horizontal, 16).padding(.vertical, 8)
                .background(Theme.nexAgentInset)
                .overlay(alignment: .bottom) { Rectangle().fill(Theme.nexAgentBorder).frame(height: 1) }
            }
        }
    }

    private var banner: some View {
        let text = !errorText.isEmpty ? errorText : (model.loadError ?? "")
        return Group {
            if !text.isEmpty || !linkText.isEmpty {
                HStack(spacing: 8) {
                    if !linkText.isEmpty {
                        ProgressView().controlSize(.small)
                        Text(linkText).font(.caption).foregroundStyle(Theme.nexAgentMuted)
                    }
                    if !text.isEmpty {
                        Text(text).font(.caption).foregroundStyle(Theme.danger)
                        Button("重新加载") { errorText = ""; Task { await model.refresh() } }
                            .font(.caption.weight(.medium)).buttonStyle(.plain).foregroundStyle(Theme.nexAgentAccent)
                    }
                    Spacer()
                }
                .padding(.horizontal, 16).padding(.vertical, 6)
                .background(Theme.nexAgentInset)
                .overlay(alignment: .bottom) { Rectangle().fill(Theme.nexAgentBorder).frame(height: 1) }
            }
        }
    }

    #if os(iOS)
    // An outgoing tab can still observe changes during the transition. Only
    // the current stack owns the request, including when reopening the same key.
    private func consumeNavigationRequest() {
        guard isActive, mountedStack == navigation?.stackID, let pending = model.pendingNavigationKey else { return }
        model.pendingNavigationKey = nil
        composing = nil
        boardOpen = false
        autoFocusKey = nil
        pushed = pending
    }

    private func list(onSelect: @escaping (CliSessionKey) -> Void) -> some View {
        let canViewTimeline = false
        return AgentSessionList(
            model: model,
            selected: composing == nil && !(canViewTimeline && timelineOpen) && !boardOpen ? model.selectedKey : nil,
            onSelect: { key in timelineOpen = false; boardOpen = false; composing = nil; onSelect(key) },
            onCreate: { timelineOpen = false; pushed = nil; composing = AgentNewTarget(session: model.selected) },
            onNew: { timelineOpen = false; pushed = nil; composing = AgentNewTarget(deviceId: $0, cwd: $1) },
            onTimeline: canViewTimeline ? { composing = nil; pushed = nil; boardOpen = false; timelineOpen = true } : nil,
            timelineSelected: canViewTimeline && timelineOpen && composing == nil,
            onBoard: { composing = nil; pushed = nil; timelineOpen = false; boardOpen = true },
            boardSelected: boardOpen && composing == nil,
            shortcutsEnabled: isActive && pushed == nil && composing == nil && !timelineOpen && !boardOpen,
            directoryCache: directoryCache
        )
    }
    #endif

    #if os(macOS)
    private var layout: some View {
        let canViewTimeline = false
        return VStack(spacing: 0) {
            pauseBanner
            Group {
                if let target = composing {
                    AgentNewSessionPage(model: model, client: workspace.client, target: target, onOpenStatsDate: openStatsDate) { _ in composing = nil }.id(target.id)
                } else if canViewTimeline && timelineOpen {
                    AgentTimelineView(model: model, client: workspace.client, openModelSettings: openModelSettings) { key in
                        timelineOpen = false
                        model.select(key)
                    }
                } else if boardOpen {
                    AgentTaskBoardView(model: model, storageScope: workspace.sync?.coreId) { key in
                        boardOpen = false
                        model.select(key)
                    }
                } else if let key = model.selectedKey, model.displaySession(for: key) != nil {
                    // Keep the same logical identity across launch -> target promotion so the transcript and composer stay mounted.
                    AgentSessionDetail(
                        model: model,
                        workspace: workspace,
                        key: key,
                        openAssistant: openAssistant
                    ) { model.select($0) }
                        .id(model.logicalSessionIdentity(for: key))
                } else {
                    VStack(spacing: 12) {
                        BrandMark(size: 40, agent: true)
                        Text("NexAgent").font(Theme.font(18, weight: .semibold)).foregroundStyle(Theme.nexAgentInk)
                        Text("选择一个会话或新建会话").font(Theme.font(13.5)).foregroundStyle(Theme.nexAgentMuted)
                        Button {
                            composing = AgentNewTarget(deviceId: model.devices.first(where: \.online)?.id ?? model.devices.first?.id, cwd: nil)
                        } label: {
                            Label("新建会话", systemImage: "plus")
                                .font(Theme.font(13, weight: .semibold))
                                .padding(.horizontal, 16).padding(.vertical, 8)
                                .background(Theme.nexAgentSolid, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                                .foregroundStyle(Theme.onInk)
                        }
                        .buttonStyle(.plain)
                        .disabled(model.devices.isEmpty)
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .overlay(alignment: .topLeading) {
                        if let macRailExpand {
                            MacRailExpandButton(action: macRailExpand)
                                .padding(.leading, 18).padding(.top, 12)
                        }
                    }
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            banner
        }
        .background(Theme.nexAgentCanvas)
    }
    #else
    private func sessionPage(_ key: CliSessionKey, selection: Binding<CliSessionKey?>) -> some View {
        SessionPath(model: model, root: key, selection: selection) { current, change in
            VStack(spacing: 0) {
                pauseBanner
                AgentSessionDetail(model: model, workspace: workspace, key: current, autoFocusComposer: autoFocusKey == current,
                                   openAssistant: openAssistant, onKeyChange: change)
                    .id(model.logicalSessionIdentity(for: current))
            }
            .background { WorkspaceSurface(kind: .nexAgent) }
            // The detail controls its own navigation bar, including the execution page.
            // Both the root and its workers are pushed outside the phone's Route stack.
            .toolbar(.hidden, for: .tabBar)
        }
    }

    /// Only a visit from a lead adds a level. Switching peers replaces that level,
    /// so Back always goes to the entry point (lead, directory or task board).
    private struct SessionPath<Page: View>: View {
        let model: CliAgentsModel
        let root: CliSessionKey
        @Binding var selection: CliSessionKey?
        let page: (CliSessionKey, @escaping (CliSessionKey) -> Void) -> Page
        @State private var child: CliSessionKey?

        private func change(from current: CliSessionKey, to next: CliSessionKey) {
            guard selection == root, current == (child ?? root), current != next else { return }
            model.select(next)
            if next == root || model.teamIndex.workerBySession[next]?.run.leadKey == root {
                child = next == root ? nil : next
            } else {
                child = nil
                selection = next
            }
        }

        var body: some View {
            page(root) { change(from: root, to: $0) }
                .navigationDestination(isPresented: Binding(
                    get: { child != nil },
                    set: { showing in
                        guard !showing, let previous = child else { return }
                        child = nil
                        if selection == root, model.selectedKey == previous { model.select(root) }
                    }
                )) {
                    if let child {
                        page(child) { change(from: child, to: $0) }
                    }
                }
                .onChange(of: model.rekeyVersion) { _, _ in
                    if let current = child {
                        let resolved = model.resolvedRekeyTarget(for: current)
                        if resolved != current { child = resolved }
                    }
                }
        }
    }

    private func showBoardSession(_ key: CliSessionKey) {
        guard boardOpen, isActive, mountedStack == navigation?.stackID else { return }
        autoFocusKey = nil
        model.select(key)
        boardSession = key
    }

    // A session entered from a task is a child of the board. Back returns to
    // the same filter and expanded rows instead of recreating the directory.
    private var boardPage: some View {
        VStack(spacing: 0) {
            pauseBanner
            AgentTaskBoardView(
                model: model, storageScope: workspace.sync?.coreId,
                onOpenSession: showBoardSession,
                onPeekSession: { boardPeek = AgentPeekTarget(key: $0) }
            )
        }
        .background { WorkspaceSurface(kind: .nexAgent) }
        .navigationTitle("任务")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar(.visible, for: .navigationBar)
        .navigationDestination(item: $boardSession) { key in
            sessionPage(key, selection: $boardSession)
        }
        .sheet(item: $boardPeek, onDismiss: {
            guard let key = peekDestination else { return }
            peekDestination = nil
            showBoardSession(key)
        }) { target in
            AgentSessionPeekSheet(model: model, bots: workspace.state?.bots ?? [], key: target.key) {
                peekDestination = target.key
            }
        }
    }

    private var layout: some View {
        VStack(spacing: 0) {
            pauseBanner
            list { key in autoFocusKey = nil; model.select(key); pushed = key }
            banner
        }
        .background { WorkspaceSurface(kind: .nexAgent) }
        .onChange(of: navigation?.newSessionRequest) { _, _ in
            guard isActive, mountedStack == navigation?.stackID, let device = model.devices.first(where: \.online) else { return }
            let selected = model.selected
            composing = selected?.online == true ? AgentNewTarget(session: selected) : AgentNewTarget(deviceId: device.id, cwd: nil)
        }
        .navigationDestination(isPresented: $timelineOpen) {
            AgentTimelineView(model: model, client: workspace.client, openModelSettings: {
                timelineOpen = false
                DispatchQueue.main.async { openModelSettings() }
            }) { key in
                model.select(key)
                timelineOpen = false
                DispatchQueue.main.async { pushed = key }
            }
            .background { WorkspaceSurface(kind: .nexAgent) }
            .navigationTitle("时间线")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar(.visible, for: .navigationBar)
        }
        .navigationDestination(isPresented: $boardOpen) {
            boardPage
        }
        .onChange(of: boardOpen) { _, open in
            if !open {
                boardSession = nil
                peekDestination = nil
                boardPeek = nil
            }
        }
        .navigationDestination(item: $pushed) { key in
            sessionPage(key, selection: $pushed)
        }
        .navigationDestination(item: $composing) { target in
            AgentNewSessionPage(model: model, client: workspace.client, target: target) { key in
                composing = nil
                autoFocusKey = key
                DispatchQueue.main.async { pushed = key }
            }
            .background { WorkspaceSurface(kind: .nexAgent) }
            .toolbar(.visible, for: .navigationBar)
            .toolbar(.hidden, for: .tabBar)
        }
        .onAppear {
            mountedStack = navigation?.stackID
            consumeNavigationRequest()
        }
        .onChange(of: isActive) { _, active in
            if active { consumeNavigationRequest() }
        }
        .onChange(of: model.pendingNavigationKey) { _, _ in
            consumeNavigationRequest()
        }
        .onChange(of: model.selectedKey) { previous, next in
            guard CliLaunches.isLaunchKey(previous) else { return }
            if boardSession == previous { boardSession = next }
            if pushed == previous {
                if autoFocusKey == previous { autoFocusKey = next }
                pushed = next
            }
        }
        .onChange(of: model.rekeyVersion) { _, _ in
            if let current = boardSession {
                let resolved = model.resolvedRekeyTarget(for: current)
                if resolved != current { boardSession = resolved }
            }
            if let current = pushed {
                let resolved = model.resolvedRekeyTarget(for: current)
                if resolved != current {
                    if autoFocusKey == current { autoFocusKey = resolved }
                    pushed = resolved
                }
            }
        }
        .agentMultiSessionActions(AgentSessionMultiActions(
            peek: { key in externalPeek = AgentPeekTarget(key: key) },
            pinRight: nil,
            isPinned: { _ in false },
            unpin: nil
        ))
        .sheet(item: $externalPeek) { target in
            AgentSessionPeekSheet(
                model: model,
                bots: workspace.state?.bots ?? [],
                key: target.key
            ) {
                composing = nil
                timelineOpen = false
                boardOpen = false
                autoFocusKey = nil
                model.select(target.key)
                pushed = target.key
            }
        }
    }
    #endif
}

#if os(iOS)
private struct AgentConnectEmptyCard: View {
    @Environment(Navigation.self) private var nav
    @Environment(\.pixelLength) private var pixel

    var body: some View {
        VStack(spacing: 0) {
            ZStack {
                Circle().fill(Theme.nexAgentInset).frame(width: 100, height: 100)
                Circle().stroke(Theme.nexAgentBorder, lineWidth: pixel).frame(width: 120, height: 120)
                PlushTabIcon(agent: true, size: 68)
                Image(systemName: "desktopcomputer").font(.system(size: 15, weight: .medium))
                    .foregroundStyle(Theme.onInk)
                    .frame(width: 36, height: 36).background(Theme.ink, in: Circle())
                    .overlay(Circle().stroke(Theme.canvas, lineWidth: 3)).offset(x: 37, y: 34)
            }
            .accessibilityHidden(true)
            Text("把电脑接进来")
                .font(Theme.font(23, weight: .semibold)).foregroundStyle(Theme.nexAgentInk)
                .padding(.top, 22).accessibilityAddTraits(.isHeader)
            Text("在电脑上登录同一个 NexBot 账号，\n就能在这里继续 Claude Code 和 Codex 会话。")
                .font(Theme.font(14)).foregroundStyle(Theme.nexAgentMuted)
                .lineSpacing(5).multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true).padding(.top, 10)
            Button { nav.openDevices() } label: {
                Label("接入电脑", systemImage: "plus")
                    .font(Theme.font(15, weight: .semibold))
                    .frame(maxWidth: 244, minHeight: 48)
                    .foregroundStyle(Theme.onInk).background(Theme.ink, in: Capsule())
            }
            .chatPress().padding(.top, 26)
            Link(destination: URL(string: "https://bot.nexorai.com.cn/#platforms")!) {
                HStack(spacing: 5) {
                    Text("下载客户端")
                    Image(systemName: "arrow.up.right").font(.system(size: 11, weight: .medium))
                }
                .font(Theme.font(14, weight: .medium)).foregroundStyle(Theme.muted)
                .frame(minHeight: 48).contentShape(Rectangle())
            }
            .chatPress()
        }
        .frame(maxWidth: .infinity).padding(.horizontal, 6).padding(.vertical, 42)
    }
}
#endif

/// A new-session button, task board, notifications, full-text search and a folded attention summary,
/// then computers (only when there are several), draggable projects, 7-day history folding, and team worker trees.
struct AgentSessionList: View {
    let model: CliAgentsModel
    let selected: CliSessionKey?
    let onSelect: (CliSessionKey) -> Void
    let onCreate: () -> Void
    let onNew: (String, String?) -> Void
    var onTimeline: (() -> Void)? = nil
    var timelineSelected = false
    var onBoard: (() -> Void)? = nil
    var boardSelected = false
    var shortcutsEnabled = true
    /// Owned by the screen that outlives this list, so returning to it does not group and sort every session again.
    var directoryCache = DirectoryCache()

    @Environment(WorkspaceStore.self) private var workspace: WorkspaceStore?
    @Environment(\.agentPinSession) private var pinSession
    @AppStorage("nexagent.activeFolded") private var activeFolded = true
    #if os(iOS)
    @AppStorage("nexagent.mobileTimeSort") private var byTime = true
    #else
    @AppStorage("nexagent.timeSort") private var byTime = true
    #endif
    @AppStorage("nexagent.projectOrder") private var projectOrderJSON = "{}"

    @State private var searchOpen = false
    @State private var filter = ""
    @State private var contentHits: [CliSessionKey: String] = [:]
    @State private var searchError = ""
    @State private var closedNodes: Set<String> = []
    @State private var earlierOpen: Set<String> = []
    @State private var teamHistoryOpen: Set<CliSessionKey> = []
    @State private var draggingProject: String?
    @State private var dropTarget: (id: String, after: Bool)?
    #if os(iOS)
    @Environment(Navigation.self) private var navigation: Navigation?
    @Environment(\.dynamicTypeSize) private var typeSize
    #endif
    @State private var draggingSession: CliSessionReorderDrag?
    @State private var sessionDropTarget: (key: CliSessionKey, after: Bool)?
    @State private var archivedMode = false
    @State private var renaming: (session: CliSession, id: String?, version: Int?)?
    @State private var renameText = ""
    @State private var confirmingArchive: CliSession?
    @State private var confirmingDelete: (session: CliSession, id: String?, version: Int?)?
    @State private var showingID: CliSession?
    @State private var pendingFork: (parentKey: CliSessionKey, title: String)?
    @State private var pendingForkRequestId: [CliSessionKey: String] = [:]
    @State private var actionBusy = false
    @State private var actionError = ""
    /// the device whose projects the manager sheet is open for
    @State private var managingDevice: String?
    @State private var selectionPin: CliAttentionPin?
    @State private var confirmingCancelDispatch: CliAttentionDispatch?
    @State private var attentionFilter: CliAttentionFilter?
    @State private var selectedDeviceID: String? = nil
    #if os(macOS)
    fileprivate struct PeekAnchor: Hashable {
        let key: CliSessionKey
        let section: String
    }
    private enum ListFocusTarget: Hashable {
        case row(PeekAnchor)
        case filter(CliAttentionFilter)
    }
    @State private var peekAnchor: PeekAnchor?
    @State private var fallbackPeek: AgentPeekTarget?
    @FocusState private var focusedListTarget: ListFocusTarget?
    #else
    @State private var peekSheetTarget: AgentPeekTarget?
    #endif
    @FocusState private var searchFocused: Bool

    private static let recentMs = 7 * 24 * 3600 * 1000
    private static let foldMin = 2

    private var query: String { filter.trimmingCharacters(in: .whitespacesAndNewlines) }

    private var projectOrder: [String: [String]] {
        guard let data = projectOrderJSON.data(using: .utf8),
              let map = try? JSONDecoder().decode([String: [String]].self, from: data) else { return [:] }
        return map
    }

    private func saveOrder(_ next: [String: [String]]) {
        guard let data = try? JSONEncoder().encode(next), let json = String(data: data, encoding: .utf8) else { return }
        projectOrderJSON = json
    }

    private func rememberVisibleProjects(_ groups: [CliDeviceGroup]) {
        guard !archivedMode else { return }
        var map = projectOrder
        var changed = false
        for group in groups {
            let current = map[group.device.id] ?? []
            let nonScratch = group.folders.filter { !$0.scratch }
            let remembered = CliSessions.rememberProjects(nonScratch, saved: current)
            if remembered != current {
                map[group.device.id] = remembered
                changed = true
            }
        }
        if changed { saveOrder(map) }
    }

    private func moveProject(deviceId: String, folders: [CliFolderGroup], moving: String, target: String, after: Bool) {
        guard moving != target else { return }
        var map = projectOrder
        let nonScratch = folders.filter { !$0.scratch }
        let current = CliSessions.rememberProjects(nonScratch, saved: map[deviceId] ?? [])
        map[deviceId] = CliSessions.moveProject(current, moving: moving, target: target, after: after)
        saveOrder(map)
    }

    private func moveSession(siblings: [CliSession], moving: CliSessionKey, target: CliSessionKey, after: Bool) {
        let updates = CliSessions.computeSessionSortUpdates(siblings: siblings, movingKey: moving, targetKey: target, after: after)
        guard !updates.isEmpty else { return }
        Task {
            do { try await model.reorderSessions(updates) }
            catch { actionError = CliErrorText.text(for: error, fallback: "调整会话顺序失败") }
        }
    }

    /// Hides or shows every session of one project in one batch; the archive view and the manager still list them.
    /// Scoped strictly to `group.device.id` so hosted cross-device workers are never mutated by another device's project action.
    private func hideProject(_ folder: CliFolderGroup, of group: CliDeviceGroup, hidden: Bool) {
        let keys = CliSessions.projectHideKeys(in: folder, deviceId: group.device.id, hidden: hidden, isArchived: { model.isArchived($0) })
        guard !keys.isEmpty else { return }
        Task {
            actionBusy = true; defer { actionBusy = false }
            do { try await model.setHidden(keys, hidden) }
            catch { actionError = CliErrorText.text(for: error) }
        }
    }

    private func remoteDeviceLabel(for session: CliSession) -> String {
        if let name = model.device(session.deviceId)?.name.trimmingCharacters(in: .whitespacesAndNewlines), !name.isEmpty {
            return name
        }
        return session.deviceId
    }

    private func matches(_ session: CliSession, folderLabel: String = "", root: String = "") -> Bool {
        guard !query.isEmpty else { return true }
        if contentHits[session.key] != nil { return true }
        let binding = model.teamIndex.workerBySession[session.key]
        let remoteDev: String = {
            guard let binding, let leadDev = binding.run.leadDeviceId, leadDev != session.deviceId else { return "" }
            return remoteDeviceLabel(for: session)
        }()
        let hay = [
            model.displayTitle(for: session),
            folderLabel,
            root,
            session.cwd,
            agentName(session.engine),
            session.gitBranch ?? "",
            binding?.worker.role ?? "",
            binding?.worker.name ?? "",
            binding?.run.title ?? "",
            remoteDev,
        ].joined(separator: " ")
        return CliSessions.matchesTerms(hay, query: query)
    }

    private func isFailedWorker(_ session: CliSession) -> Bool {
        guard let binding = model.teamIndex.workerBySession[session.key] else { return false }
        return !binding.worker.isVisible
    }

    private func isClosed(_ id: String) -> Bool {
        query.isEmpty && closedNodes.contains(id)
    }

    private func toggleNode(_ id: String) {
        if closedNodes.contains(id) { closedNodes.remove(id) } else { closedNodes.insert(id) }
    }

    private func copyToPasteboard(_ text: String) {
        #if os(macOS)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
        #else
        UIPasteboard.general.string = text
        #endif
    }

    private func canFork(_ session: CliSession) -> (allowed: Bool, reason: String?) {
        if model.isTeamWorker(session) { return (false, "协作工人会话暂不支持分支") }
        if let blocker = CliSessions.deviceBlocker(model.device(session.deviceId), engine: session.engine) {
            return (false, blocker)
        }
        let meta = model.workbenchMeta
        if let parent = model.parentKey(of: session), meta[parent]?.parent != nil {
            return (false, "已达两级分支上限")
        }
        guard let forkEngines = model.device(session.deviceId)?.cliAgents?.forkEngines else {
            return (false, "电脑端版本过旧，升级后可分叉会话")
        }
        guard forkEngines.contains(session.engine) else {
            return (false, "该运行工具暂不支持分支")
        }
        return (true, nil)
    }

    fileprivate enum TreeEntry: Identifiable {
        case session(CliSession, depth: Int, childCount: Int, guides: [Int], historyStyle: Bool, parent: CliSessionKey?)
        case pendingFork(parentKey: CliSessionKey, title: String, depth: Int, guides: [Int], hasFollowing: Bool)
        case teamHistoryToggle(leadKey: CliSessionKey, count: Int, expanded: Bool, depth: Int)
        case teamHistoryHeader(runId: String, title: String, status: String, depth: Int)

        var id: String {
            switch self {
            case .session(let s, _, _, _, _, _): "s:\(s.key)"
            case .pendingFork(let p, _, _, _, _): "fork:\(p)"
            case .teamHistoryToggle(let l, _, _, _): "th-toggle:\(l)"
            case .teamHistoryHeader(let r, _, _, _): "th-head:\(r)"
            }
        }
    }

    fileprivate struct RenderedFolder: Identifiable {
        let folder: CliFolderGroup
        let nodeId: String
        let rows: [TreeEntry]
        let olderCount: Int
        var id: String { folder.id }
    }

    fileprivate struct RenderedDevice: Identifiable {
        let group: CliDeviceGroup
        let nodeId: String
        let ownSessionCount: Int
        let folders: [RenderedFolder]
        var id: String { group.device.id }
    }

    /// A delegation belongs to its run's lead even if a restored workbench
    /// still points at a previous checkout. Ordinary forks keep their lineage.
    private func directoryParent(_ session: CliSession) -> CliSessionKey? {
        if let lead = model.teamIndex.workerBySession[session.key]?.run.leadKey, !lead.isEmpty { return lead }
        return model.parentKey(of: session)
    }

    /// Re-groups a device's sessions so team workers always sit in their lead's project folder.
    private func projectFoldersForDevice(_ all: [CliSession], order: [String]) -> [CliFolderGroup] {
        CliSessions.directoryProjectFolders(
            sessions: all,
            order: order,
            isWorker: { model.isTeamWorker($0) },
            parentOf: { directoryParent($0) }
        )
    }

    /// Filters out stale non-terminal live statuses on historical (non-active) collaboration runs
    /// while preserving terminal outcomes (`reported`, `stopped`, `failed`).
    private func effectiveWorkerStatus(_ binding: CliTeamWorkerBinding?) -> CliTeamWorkerStatus? {
        guard let binding else { return nil }
        return (binding.isActiveRun || !binding.worker.status.isLive) ? binding.worker.status : nil
    }

    private func workerLiveNow(_ s: CliSession, binding: CliTeamWorkerBinding?, pending: [CliSessionKey: Int]) -> Bool {
        let asked = pending[s.key] ?? 0
        let shown = CliSessions.asked(s, pending: asked)
        if asked > 0 || (shown.online && (shown.state == .running || shown.state == .waiting)) { return true }
        return binding?.isActiveRun == true && (binding?.worker.status == .waiting || binding?.worker.status.isWorking == true)
    }

    private func isRecentOrLive(_ s: CliSession, pending: [CliSessionKey: Int], nowMs: Int) -> Bool {
        let shown = CliSessions.asked(s, pending: pending[s.key] ?? 0)
        return s.key == selected
            || (shown.online && (shown.state == .running || shown.state == .waiting))
            || (nowMs - s.lastActivityAt) <= Self.recentMs
    }

    /// Builds the visible hierarchical tree for a folder, folding >7d history (`更早 N`) and historical team runs (`历史协作 N`).
    private func buildFolderTree(
        allEntries: [CliSession],
        folderNodeId: String,
        folderLabel: String,
        root: String,
        pending: [CliSessionKey: Int]
    ) -> (rows: [TreeEntry], totalVisible: Int, olderCount: Int) {
        let allKeys = Set(allEntries.map(\.key))
        var fullParentOf: [CliSessionKey: CliSessionKey] = [:]
        for s in allEntries {
            if let p = directoryParent(s), p != s.key, allKeys.contains(p) {
                fullParentOf[s.key] = p
            }
        }
        // Break any cycles
        for s in allEntries {
            var seen: Set<CliSessionKey> = [s.key]
            var cur = fullParentOf[s.key]
            while let p = cur {
                if p == s.key { fullParentOf[s.key] = nil; break }
                if !seen.insert(p).inserted { break }
                cur = fullParentOf[p]
            }
        }

        let visible: [CliSession]
        if query.isEmpty {
            visible = allEntries
        } else {
            let hits = allEntries.filter { matches($0, folderLabel: folderLabel, root: root) }
            var matched = Set(hits.map(\.key))
            for hit in hits {
                var cur = fullParentOf[hit.key]
                var steps = 0
                while let p = cur, !matched.contains(p), steps < 32 {
                    matched.insert(p)
                    cur = fullParentOf[p]
                    steps += 1
                }
            }
            visible = allEntries.filter { matched.contains($0.key) }
        }
        guard !visible.isEmpty else { return ([], 0, 0) }

        // 7-day history folding (when not searching or viewing archive)
        var olderCount = 0
        let shownSessions: [CliSession]
        if query.isEmpty && !archivedMode {
            let nowMs = model.now
            var keep = Set<CliSessionKey>()
            for s in visible where isRecentOrLive(s, pending: pending, nowMs: nowMs) {
                var cur: CliSessionKey? = s.key
                while let k = cur, !keep.contains(k) {
                    keep.insert(k)
                    cur = fullParentOf[k]
                }
            }
            let folded = visible.count - keep.count
            if folded >= Self.foldMin {
                olderCount = folded
                shownSessions = earlierOpen.contains(folderNodeId) ? visible : visible.filter { keep.contains($0.key) }
            } else {
                shownSessions = visible
            }
        } else {
            shownSessions = visible
        }

        let keys = Set(shownSessions.map(\.key))
        var childrenOf: [CliSessionKey: [CliSession]] = [:]
        var roots: [CliSession] = []
        for s in shownSessions {
            if let p = fullParentOf[s.key], keys.contains(p) {
                childrenOf[p, default: []].append(s)
            } else {
                roots.append(s)
            }
        }

        var out: [TreeEntry] = []
        var reachable = Set<CliSessionKey>()

        func markSubtreeReachable(_ key: CliSessionKey) {
            for kid in childrenOf[key] ?? [] where !reachable.contains(kid.key) {
                reachable.insert(kid.key)
                markSubtreeReachable(kid.key)
            }
        }

        func historicalWorker(_ session: CliSession) -> CliTeamWorkerBinding? {
            guard childrenOf[session.key] == nil, pendingFork?.parentKey != session.key,
                  let binding = model.teamIndex.workerBySession[session.key], !binding.inPrimaryGroup,
                  query.isEmpty, !archivedMode, session.key != selected,
                  !workerLiveNow(session, binding: binding, pending: pending) else { return nil }
            return binding
        }

        func visit(_ list: [CliSession], parent: CliSessionKey?, depth: Int, guides: [Int] = []) {
            var primary: [CliSession] = []
            var historical: [(session: CliSession, binding: CliTeamWorkerBinding)] = []
            for s in list {
                if parent != nil, let binding = historicalWorker(s) {
                    historical.append((s, binding))
                } else {
                    primary.append(s)
                }
            }
            primary = CliSessions.orderSessions(primary)

            for s in primary where !reachable.contains(s.key) {
                reachable.insert(s.key)
                let kids = childrenOf[s.key] ?? []
                let creatingChild = pendingFork?.parentKey == s.key
                let hasKids = !kids.isEmpty || creatingChild
                let binding = model.teamIndex.workerBySession[s.key]
                let historyStyle = parent != nil && binding != nil && binding?.isActiveRun == false
                let level = min(depth, 4)
                let extend = depth > 0 && s.key != primary.last?.key && !guides.contains(level)
                let rails = extend ? guides + [level] : guides
                var count = kids.count + (creatingChild ? 1 : 0)
                // History has its own disclosure and count below the current peers.
                let current = count - kids.lazy.filter { historicalWorker($0) != nil }.count
                if current > 0 { count = current }
                out.append(.session(s, depth: depth, childCount: count,
                                    guides: rails,
                                    historyStyle: historyStyle, parent: parent))
                if hasKids {
                    if depth < 24 && !isClosed("branch:\(s.key)") {
                        if let pf = pendingFork, pf.parentKey == s.key {
                            let pfDepth = depth + 1
                            let hasFollowing = !kids.isEmpty
                            let pfGuides = hasFollowing && pfDepth <= 4 ? rails + [pfDepth] : rails
                            out.append(.pendingFork(parentKey: s.key, title: pf.title, depth: pfDepth, guides: pfGuides, hasFollowing: hasFollowing))
                        }
                        if !kids.isEmpty { visit(kids, parent: s.key, depth: depth + 1, guides: rails) }
                    } else {
                        markSubtreeReachable(s.key)
                    }
                }
            }

            if let parent, !historical.isEmpty {
                let expanded = teamHistoryOpen.contains(parent)
                out.append(.teamHistoryToggle(leadKey: parent, count: historical.count, expanded: expanded, depth: depth))
                if expanded {
                    var byRun: [String: (run: CliTeamRunView, items: [CliSession])] = [:]
                    for entry in historical {
                        if byRun[entry.binding.run.id] == nil {
                            byRun[entry.binding.run.id] = (entry.binding.run, [])
                        }
                        byRun[entry.binding.run.id]?.items.append(entry.session)
                    }
                    let sortedRuns = byRun.values.sorted {
                        ($0.run.finishedAt ?? $0.run.updatedAt) > ($1.run.finishedAt ?? $1.run.updatedAt)
                    }
                    for bucket in sortedRuns {
                        out.append(.teamHistoryHeader(runId: bucket.run.id, title: bucket.run.title, status: bucket.run.status.label, depth: depth))
                        for item in bucket.items.sorted(by: { $0.lastActivityAt > $1.lastActivityAt }) where !reachable.contains(item.key) {
                            reachable.insert(item.key)
                            out.append(.session(item, depth: depth, childCount: 0, guides: [], historyStyle: true, parent: parent))
                        }
                    }
                } else {
                    for entry in historical { reachable.insert(entry.session.key) }
                }
            }
        }

        visit(roots, parent: nil, depth: 0)
        let cycleNodes = shownSessions.filter { !reachable.contains($0.key) }
        if !cycleNodes.isEmpty { visit(cycleNodes, parent: nil, depth: 0) }
        return (out, visible.count, olderCount)
    }

    /// Directory title, companions, sorting, projects, notifications and search. Kept out of `body`, which is
    /// otherwise too large for the type checker.
    @ViewBuilder
    private func directoryHeader(
        single: Bool,
        deviceID: String?,
        deviceOptions: [DeviceScopeOption],
        activeDeviceID: String?,
        totalCount: Int
    ) -> some View {
        #if os(iOS)
        Group {
            if searchOpen {
                HStack(spacing: 8) {
                    HStack(spacing: 8) {
                        Image(systemName: "magnifyingglass").font(.system(size: 14)).foregroundStyle(Theme.muted)
                        searchFieldInput
                        if !filter.isEmpty {
                            Button { filter = ""; searchFocused = true } label: {
                                Image(systemName: "xmark.circle.fill").foregroundStyle(Theme.muted)
                            }
                            .buttonStyle(.plain).accessibilityLabel("清除搜索")
                        }
                    }
                    .padding(.horizontal, 12).frame(minHeight: 38)
                    .background(Theme.secondary, in: Capsule())
                    .overlay(Capsule().strokeBorder(Theme.nexAgentBorder, lineWidth: 0.75))

                    Button("取消") {
                        searchOpen = false
                        filter = ""
                        searchFocused = false
                    }
                    .font(.subheadline.weight(.medium)).foregroundStyle(Theme.muted)
                    .frame(minHeight: 38).contentShape(Rectangle())
                    .buttonStyle(.plain)
                }
            } else {
                HStack(spacing: 6) {
                    if !archivedMode, let onBoard {
                        taskShortcut(action: onBoard)
                    } else {
                        Text(archivedMode ? "已归档" : byTime ? "最近会话" : "项目会话")
                            .font(.headline).foregroundStyle(Theme.ink)
                            .accessibilityAddTraits(.isHeader)
                    }
                    Spacer(minLength: 4)
                    if !archivedMode {
                        phoneModeSwitch
                    }
                    Button {
                        searchOpen = true
                        searchFocused = true
                    } label: {
                        Image(systemName: "magnifyingglass").frame(width: 40, height: 40).contentShape(Circle())
                    }
                    .accessibilityLabel("搜索会话")
                }
                .font(.body.weight(.medium)).foregroundStyle(Theme.ink)
                .chatPress(.icon)
            }
        }
        .padding(.vertical, 2)
        #else
        HStack(spacing: 5) {
            if searchOpen {
                HStack(spacing: 6) {
                    Image(systemName: "magnifyingglass").font(.system(size: 11.5)).foregroundStyle(Theme.nexAgentMuted)
                    searchFieldInput
                    if !filter.isEmpty {
                        Button { filter = ""; searchFocused = true } label: {
                            Image(systemName: "xmark.circle.fill").font(.system(size: 11.5)).foregroundStyle(Theme.nexAgentMuted)
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("清除搜索")
                    }
                }
                .padding(.horizontal, 9).frame(height: 28)
                .background(Theme.nexAgentSurface, in: Capsule())
                .overlay(Capsule().strokeBorder(Theme.nexAgentBorder, lineWidth: 1))

                Button("取消") {
                    searchOpen = false
                    filter = ""
                    searchFocused = false
                }
                .font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.nexAgentMuted)
                .buttonStyle(.plain)
                #if os(macOS)
                .padding(.top, byTime ? (WorkspaceDirectory.gap - 2) : 0)
                #endif
            } else {
                if !archivedMode, let onBoard {
                    let waiting = model.attentionNeedsYou ?? model.publishedWaitingCount
                    let open = waiting == 0 ? model.publishedOpenTaskCount : 0
                    Button(action: onBoard) {
                        HStack(spacing: 4) {
                            Image(systemName: "checklist").font(.system(size: 11.5)).foregroundStyle(Theme.nexAgentMuted)
                            Text("任务").font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                            if waiting > 0 || open > 0 {
                                Text("\(waiting > 0 ? waiting : open)")
                                    .font(Theme.font(10.5, weight: .semibold)).monospacedDigit()
                                    .padding(.horizontal, 5).padding(.vertical, 1)
                                    .foregroundStyle(waiting > 0 ? Theme.approval : Theme.nexAgentMuted)
                                    .background((waiting > 0 ? Theme.approval.opacity(0.16) : Theme.nexAgentInk.opacity(0.08)), in: Capsule())
                            }
                            Image(systemName: "chevron.right").font(.system(size: 8.5, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
                        }
                        .padding(.horizontal, 9).frame(height: 28)
                        .background(boardSelected ? Theme.nexAgentSelected : Theme.nexAgentInk.opacity(0.06), in: Capsule())
                        .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                } else {
                    Text(archivedMode ? "已归档" : byTime ? "最近" : "目录")
                        .font(Theme.font(11.5, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.leading, 4)
                }
                Spacer(minLength: 4)
                if !archivedMode, byTime, model.attentionUnread > 0 {
                    toolbarIcon("checkmark.circle", label: "全部已读", active: false) {
                        Task { await model.markAllSeen() }
                    }
                }
                if !archivedMode {
                    HStack(spacing: 1) {
                        macModeChip("最近", active: byTime) { byTime = true }
                        macModeChip("目录", active: !byTime) { byTime = false }
                    }
                    .padding(2)
                    .background(Theme.nexAgentInk.opacity(0.06), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.nexAgentBorder, lineWidth: 0.75))
                }
                toolbarIcon("magnifyingglass", label: "搜索会话", active: false) {
                    searchOpen = true
                    searchFocused = true
                }
            }
        }
        .frame(minHeight: 36)
        #endif
    }

    #if os(iOS)
    private var phoneModeSwitch: some View {
        HStack(spacing: 2) {
            modeChip("最近", active: byTime) { byTime = true }
            modeChip("目录", active: !byTime) { byTime = false }
        }
        .padding(2)
        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorder, lineWidth: 0.75))
    }

    private func modeChip(_ title: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.footnote.weight(active ? .semibold : .medium))
                .foregroundStyle(active ? Theme.ink : Theme.muted)
                .lineLimit(1)
                .fixedSize(horizontal: true, vertical: false)
                .padding(.horizontal, 10).padding(.vertical, 5)
                .background(active ? Theme.canvas : Color.clear, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(active ? .isSelected : [])
    }

    private func deviceScopeBar(options: [DeviceScopeOption], activeID: String?, total: Int) -> some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                devicePill(name: "全部", count: total, online: nil, active: activeID == nil) {
                    selectedDeviceID = nil
                }
                ForEach(options) { option in
                    devicePill(name: option.device.name, count: option.count, online: option.device.online, active: activeID == option.id) {
                        selectedDeviceID = option.id
                    }
                }
            }
            .padding(.horizontal, 2).padding(.vertical, 2)
        }
    }

    private func devicePill(name: String, count: Int, online: Bool?, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 5) {
                if let online {
                    Circle().fill(online ? Theme.deviceOnline : Theme.offline).frame(width: 6, height: 6)
                }
                Text(name).lineLimit(1)
                Text("\(count)").font(.caption).monospacedDigit().opacity(0.72)
            }
            .font(.footnote.weight(.medium))
            .foregroundStyle(active ? Theme.onInk : Theme.muted)
            .padding(.horizontal, 11).padding(.vertical, 6)
            .background(active ? Theme.ink : Theme.secondary, in: Capsule())
            .frame(minHeight: 34).contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(active ? .isSelected : [])
    }

    private func taskShortcut(action: @escaping () -> Void) -> some View {
        // Match the Agent tab's attention count. Open tasks can include the same sessions.
        let waiting = model.attentionNeedsYou ?? model.publishedWaitingCount
        let open = waiting == 0 ? model.publishedOpenTaskCount : 0
        let count = waiting > 0 ? waiting : open
        let detail = waiting > 0 ? "\(waiting) 待处理" : "\(open) 进行中"
        return Button(action: action) {
            HStack(spacing: 6) {
                Image(systemName: "checklist").accessibilityHidden(true)
                Text("任务").lineLimit(1).fixedSize(horizontal: true, vertical: false)
                if count > 0 {
                    ViewThatFits(in: .horizontal) {
                        Text(detail).lineLimit(1).fixedSize(horizontal: true, vertical: false)
                        Text(String(count)).lineLimit(1).fixedSize(horizontal: true, vertical: false)
                    }
                    .font(.footnote.weight(.medium)).monospacedDigit()
                    .foregroundStyle(waiting > 0 ? Theme.nexAgentWarn : Theme.muted)
                }
                Image(systemName: "chevron.right").font(.caption2.bold())
                    .foregroundStyle(Theme.muted).accessibilityHidden(true)
            }
            .lineLimit(1)
            .font(.subheadline.weight(.semibold)).foregroundStyle(Theme.ink)
            .padding(.horizontal, 11).padding(.vertical, 7)
            .background(Theme.secondary, in: Capsule())
            .frame(minHeight: 44).contentShape(Rectangle())
        }
        .chatPress(.row)
        .accessibilityLabel(count > 0 ? "任务，\(detail)" : "任务")
    }

    private func shortcut(_ label: String, _ icon: String, count: Int, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 7) {
                Image(systemName: icon)
                Text(label)
                if count > 0 {
                    Text(String(count)).monospacedDigit().font(.caption.weight(.semibold))
                        .foregroundStyle(Theme.onInk).padding(.horizontal, 6).frame(minHeight: 19)
                        .background(Theme.ink, in: Capsule())
                }
            }
            .foregroundStyle(Theme.ink).font(.subheadline.weight(.medium))
            .frame(maxWidth: .infinity, minHeight: 46)
            .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 15))
        }
        .chatPress(.row)
    }
    #else
    private func macModeChip(_ title: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(Theme.font(11, weight: active ? .semibold : .medium))
                .foregroundStyle(active ? Theme.nexAgentInk : Theme.nexAgentMuted)
                .padding(.horizontal, 7).frame(height: 22)
                .background(active ? Theme.nexAgentSurface : Color.clear, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(active ? .isSelected : [])
    }

    private func macDeviceScopeBar(options: [DeviceScopeOption], activeID: String?, total: Int) -> some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 5) {
                macDevicePill(name: "全部", count: total, online: nil, active: activeID == nil) { selectedDeviceID = nil }
                ForEach(options) { option in
                    macDevicePill(name: option.device.name, count: option.count, online: option.device.online, active: activeID == option.id) {
                        selectedDeviceID = option.id
                    }
                }
            }
            .padding(.vertical, 2)
        }
    }

    private func macDevicePill(name: String, count: Int, online: Bool?, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 4) {
                if let online {
                    Circle().fill(online ? Theme.deviceOnline : Theme.offline).frame(width: 5.5, height: 5.5)
                }
                Text(name).lineLimit(1)
                Text("\(count)").font(Theme.font(10)).monospacedDigit().opacity(0.72)
            }
            .font(Theme.font(11, weight: active ? .semibold : .medium))
            .foregroundStyle(active ? Theme.onInk : Theme.nexAgentMuted)
            .padding(.horizontal, 8).frame(height: 24)
            .background(active ? Theme.nexAgentInk : Theme.nexAgentInk.opacity(0.06), in: Capsule())
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(active ? .isSelected : [])
    }
    #endif

    /// Splits a recent-activity outline into live (`进行中`, waiting first then fixed order),
    /// unread (`未读`, recency order), and read (`已读`, recency order) sections, preserving
    /// collapsed branches whose descendants are still active or unread.
    private func splitRecentOutline(
        _ outline: [CliSessionOutline],
        sessions: [CliSessionKey: CliSession],
        pending: [CliSessionKey: Int],
        countedKeys: Set<CliSessionKey>,
        unreadKeys: Set<CliSessionKey>
    ) -> PhoneSplitOutline? {
        func isWaiting(_ key: CliSessionKey) -> Bool {
            guard let s = sessions[key] else { return false }
            let asked = pending[key] ?? 0
            if asked > 0 { return true }
            let shown = CliSessions.asked(s, pending: asked)
            if CliSessions.tone(shown) == .waiting { return true }
            if countedKeys.contains(key) { return true }
            if let binding = model.teamIndex.workerBySession[key],
               binding.isActiveRun && binding.worker.status == .waiting {
                return true
            }
            if let run = model.teamIndex.activeRunByLead[key], run.status.isLive,
               model.teamIndex.activeWorkingWorkers(for: key, sessionsByKey: sessions, pending: pending).waiting > 0 {
                return true
            }
            return false
        }
        func isLive(_ key: CliSessionKey) -> Bool {
            guard let s = sessions[key] else { return false }
            let asked = pending[key] ?? 0
            if asked > 0 { return true }
            let shown = CliSessions.asked(s, pending: asked)
            if shown.online && (shown.state == .running || shown.state == .waiting) { return true }
            if countedKeys.contains(key) { return true }
            if let binding = model.teamIndex.workerBySession[key],
               binding.isActiveRun && (binding.worker.status == .waiting || binding.worker.status.isWorking) {
                return true
            }
            if let run = model.teamIndex.activeRunByLead[key], run.status.isLive {
                let counts = model.teamIndex.activeWorkingWorkers(for: key, sessionsByKey: sessions, pending: pending)
                if counts.working > 0 || counts.waiting > 0 { return true }
            }
            return false
        }
        var childrenByParent: [CliSessionKey: [CliSessionKey]] = [:]
        for session in sessions.values {
            if let p = directoryParent(session), p != session.key, sessions[p] != nil {
                childrenByParent[p, default: []].append(session.key)
            }
        }
        func branchMatches(_ branch: ArraySlice<CliSessionOutline>, predicate: (CliSessionKey) -> Bool) -> Bool {
            var stack = branch.map(\.id)
            var seen: Set<CliSessionKey> = []
            while let key = stack.popLast() {
                guard seen.insert(key).inserted else { continue }
                if predicate(key) { return true }
                for kid in childrenByParent[key] ?? [] {
                    stack.append(kid)
                }
            }
            return false
        }
        guard let split = CliSessionOutline.splitLive(
            outline,
            isLive: { branchMatches($0, predicate: isLive) },
            isWaiting: { branchMatches($0, predicate: isWaiting) },
            isUnread: { branchMatches($0, predicate: { unreadKeys.contains($0) }) },
            precedes: { a, b in
                if let sa = sessions[a], let sb = sessions[b] {
                    return CliSessions.fixedOrderPrecedes(sa, sb)
                }
                return a.utf16.lexicographicallyPrecedes(b.utf16)
            }
        ) else {
            return nil
        }
        return PhoneSplitOutline(
            pinned: split.pinned,
            unread: split.unread,
            rest: split.rest,
            pinnedRoots: split.pinnedRoots,
            unreadRoots: split.unreadRoots,
            restRoots: split.restRoots
        )
    }

    /// Ancestors that have at least one descendant needing user attention or errored.
    private func childWaitingAncestors(
        sessions: [CliSessionKey: CliSession],
        pending: [CliSessionKey: Int]
    ) -> Set<CliSessionKey> {
        let countedKeys = model.attentionCountedKeys
        var parentOf: [CliSessionKey: CliSessionKey] = [:]
        for session in sessions.values {
            if let p = directoryParent(session), p != session.key, sessions[p] != nil {
                parentOf[session.key] = p
            }
        }
        var waitingAncestors: Set<CliSessionKey> = []
        for session in sessions.values {
            let asked = pending[session.key] ?? 0
            let shown = CliSessions.asked(session, pending: asked)
            let binding = model.teamIndex.workerBySession[session.key]
            let workerWaiting = binding?.isActiveRun == true && binding?.worker.status == .waiting
            let attentionCounted = countedKeys.contains(session.key)
            let leadWaiting: Bool = {
                guard let run = model.teamIndex.activeRunByLead[session.key], run.status.isLive else { return false }
                return model.teamIndex.activeWorkingWorkers(for: session.key, sessionsByKey: sessions, pending: pending).waiting > 0
            }()
            guard asked > 0 || CliSessions.tone(shown) == .waiting || workerWaiting || attentionCounted || leadWaiting else { continue }
            var seen: Set<CliSessionKey> = [session.key]
            var cursor = parentOf[session.key]
            while let p = cursor, seen.insert(p).inserted {
                waitingAncestors.insert(p)
                cursor = parentOf[p]
            }
        }
        return waitingAncestors
    }

    // The directory body is split into these pieces: as one expression it is too large for the type checker.
    /// 新建会话, 时间线 and 任务 at the top of the list.
    @ViewBuilder
    private var directoryActions: some View {
        #if os(iOS)
        if !archivedMode && !searchOpen {
            if let onTimeline {
                shortcut("时间线", "calendar.day.timeline.left",
                         count: model.sessions.lazy.filter { $0.online && !$0.hidden && $0.state == .waiting }.count,
                         action: onTimeline)
            }
        }
        if navigation?.regularWidth != false || navigation?.rootTab != .agent {
            if !archivedMode && model.devices.contains(where: \.online) {
                Button(action: onCreate) {
                    Label("新建会话", systemImage: "plus").frame(maxWidth: .infinity, minHeight: 44)
                }.chatPress().foregroundStyle(Theme.ink)
            }
        }
        #else
            if let onTimeline {
                let waiting = model.sessions.filter { $0.online && !$0.hidden && $0.state == .waiting }.count
                Button(action: onTimeline) {
                    HStack {
                        Label("时间线", systemImage: "calendar.day.timeline.left")
                        Spacer()
                        if waiting > 0 {
                            Text("\(waiting)").font(.caption2.weight(.semibold)).monospacedDigit()
                                .padding(.horizontal,6).padding(.vertical,2)
                                .foregroundStyle(Theme.approval).background(Theme.approval.opacity(0.16),in:Capsule())
                                .accessibilityLabel("\(waiting) 个等你处理")
                        }
                    }
                    .padding(.horizontal, 12).frame(minHeight: WorkspaceDirectory.navigationHeight)
                    .background(timelineSelected ? Theme.nexAgentSelected : Color.clear, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .padding(.bottom, byTime ? WorkspaceDirectory.gap : 0)
            }
        #endif
    }

    /// The search field and the error, loading and empty notices under the directory header.
    @ViewBuilder
    private func directoryNotices(groupsEmpty: Bool) -> some View {

            if !searchError.isEmpty {
                Text(searchError).font(.caption2).foregroundStyle(Theme.nexAgentMuted).padding(.horizontal, 6)
            }

            if model.removalError != nil || !actionError.isEmpty {
                HStack(spacing: 6) {
                    Text(model.removalError ?? actionError).font(.caption).foregroundStyle(Theme.danger)
                    Spacer()
                    Button {
                        if model.removalError != nil { model.removalError = nil } else { actionError = "" }
                    } label: { Image(systemName: "xmark").font(.system(size: 10)).foregroundStyle(Theme.nexAgentMuted) }.buttonStyle(.plain)
                }
                .padding(.horizontal, 6)
            }

            if !model.loaded {
                ProgressView().frame(maxWidth: .infinity).padding(.top, 24)
            } else if groupsEmpty {
                #if os(iOS)
                if model.loadError == nil, model.devices.isEmpty { AgentConnectEmptyCard() }
                #else
                Text("还没有电脑接入").font(.footnote).foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity).padding(.top, 24)
                #endif
            }
    }

    #if os(iOS)
    @ViewBuilder
    private func emptySessions(for device: CliDevice? = nil) -> some View {
        if model.loaded, model.loadError == nil, !model.devices.isEmpty {
            VStack(spacing: 0) {
                Text(model.devices.count == 1 ? "这台电脑上还没有会话" : "电脑上还没有会话")
                    .font(Theme.font(13)).foregroundStyle(Theme.nexAgentMuted)
                if device?.online ?? model.devices.contains(where: \.online) {
                    Button("新建会话") {
                        if let device { onNew(device.id, nil) } else { onCreate() }
                    }
                    .font(Theme.font(15, weight: .medium)).foregroundStyle(Theme.nexAgentInk)
                    .frame(minHeight: 44).chatPress()
                }
            }
            .frame(maxWidth: .infinity).padding(.top, 16)
        }
    }
    #endif

    /// Attention starts folded so running sessions only appear once in the directory by default.
    @ViewBuilder
    private func directorySessions(
        attentionResult: CliAttentionListResult,
        sessionsByKey: [CliSessionKey: CliSession],
        pending: [CliSessionKey: Int],
        flat: [CliSession],
        outline: [CliSessionOutline],
        phoneSplit: PhoneSplitOutline?,
        renderedDevices: [RenderedDevice],
        single: Bool,
        activeDeviceID: String?,
        archivedCount: Int
    ) -> some View {
        let matchedActive = attentionResult.matchedActive
        let displayedActive = attentionResult.displayedActive
        let activeChips = attentionResult.chips
        let effectiveFilter = attentionResult.effectiveFilter
        let collapsesDirectory = attentionResult.collapsesDirectory
            if !matchedActive.isEmpty {
                pinned(
                    displayedActive, outline: outline,
                    matchedCount: matchedActive.count,
                    chips: activeChips,
                    effectiveFilter: effectiveFilter,
                    sessionsByKey: sessionsByKey,
                    pending: pending
                )
            }

            if byTime {
                if flat.isEmpty && model.loaded {
                    if archivedMode || !query.isEmpty {
                        Text(archivedMode ? "没有已归档的会话" : "没有匹配的会话")
                            .font(.caption).foregroundStyle(Theme.nexAgentMuted)
                            .frame(maxWidth: .infinity).padding(.top, 16)
                    } else {
                        #if os(iOS)
                        emptySessions()
                        #else
                        Text("暂无会话").font(.caption).foregroundStyle(Theme.nexAgentMuted)
                            .frame(maxWidth: .infinity).padding(.top, 16)
                        #endif
                    }
                } else {
                    #if os(iOS)
                    let showDev = !single && activeDeviceID == nil
                    if let split = phoneSplit {
                        if split.pinnedRoots > 0 {
                            Text("进行中 · \(split.pinnedRoots)")
                                .font(.caption.weight(.semibold)).foregroundStyle(Theme.muted)
                                .padding(.horizontal, 8).padding(.top, 8).padding(.bottom, 2)
                            phoneOutline(split.pinned, sessions: sessionsByKey, pending: pending, active: false, showDevice: showDev)
                        }
                        if split.unreadRoots > 0 {
                            Text("未读 · \(split.unreadRoots)")
                                .font(.caption.weight(.semibold)).foregroundStyle(Theme.muted)
                                .padding(.horizontal, 8).padding(.top, split.pinnedRoots > 0 ? 10 : 8).padding(.bottom, 2)
                            phoneOutline(split.unread, sessions: sessionsByKey, pending: pending, active: false, showDevice: showDev)
                        }
                        if split.restRoots > 0 {
                            Text("已读 · \(split.restRoots)")
                                .font(.caption.weight(.semibold)).foregroundStyle(Theme.muted)
                                .padding(.horizontal, 8).padding(.top, 10).padding(.bottom, 2)
                            phoneOutline(split.rest, sessions: sessionsByKey, pending: pending, active: false, showDevice: showDev)
                        }
                    } else {
                        phoneOutline(outline, sessions: sessionsByKey, pending: pending, active: false, showDevice: showDev)
                    }
                    #else
                    let showDev = !single && activeDeviceID == nil
                    let childWaiting = childWaitingAncestors(sessions: sessionsByKey, pending: pending)
                    if let split = phoneSplit {
                        if split.pinnedRoots > 0 {
                            Text("进行中 · \(split.pinnedRoots)")
                                .font(Theme.font(12, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted.opacity(0.8))
                                .padding(.horizontal, 6).padding(.top, 2).padding(.bottom, 2)
                            macOutline(split.pinned, sessions: sessionsByKey, pending: pending, showDevice: showDev, childWaiting: childWaiting)
                        }
                        if split.unreadRoots > 0 {
                            Text("未读 · \(split.unreadRoots)")
                                .font(Theme.font(12, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted.opacity(0.8))
                                .padding(.horizontal, 6).padding(.top, split.pinnedRoots > 0 ? 8 : 2).padding(.bottom, 2)
                            macOutline(split.unread, sessions: sessionsByKey, pending: pending, showDevice: showDev, childWaiting: childWaiting)
                        }
                        if split.restRoots > 0 {
                            Text("已读 · \(split.restRoots)")
                                .font(Theme.font(12, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted.opacity(0.8))
                                .padding(.horizontal, 6).padding(.top, 8).padding(.bottom, 2)
                            macOutline(split.rest, sessions: sessionsByKey, pending: pending, showDevice: showDev, childWaiting: childWaiting)
                        }
                    } else {
                        macOutline(outline, sessions: sessionsByKey, pending: pending, showDevice: showDev, childWaiting: childWaiting)
                    }
                    #endif
                }
            } else if !collapsesDirectory {
                ForEach(renderedDevices) { rendered in device(rendered, sessions: sessionsByKey, pending: pending, single: single, activeDeviceID: activeDeviceID) }
                if query.isEmpty && !archivedMode, let targetID = single ? renderedDevices.first?.id : activeDeviceID {
                    Button { managingDevice = targetID } label: {
                        HStack(spacing: 4) {
                            Text("管理项目")
                            Image(systemName: "chevron.right").font(.caption2.bold())
                        }
                        #if os(iOS)
                        .font(.footnote).foregroundStyle(Theme.muted)
                        .frame(maxWidth: .infinity, minHeight: 40)
                        #else
                        .font(Theme.font(11.5)).foregroundStyle(Theme.nexAgentMuted)
                        .frame(maxWidth: .infinity, minHeight: 30)
                        #endif
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
                if archivedMode && archivedCount == 0 {
                    Text("没有已归档的会话")
                        .font(.caption).foregroundStyle(Theme.nexAgentMuted)
                        .frame(maxWidth: .infinity).padding(.top, 16)
                }
            }

            #if os(iOS)
            let showArchive = archivedMode || archivedCount > 0
            #else
            let showArchive = true
            #endif
            if showArchive {
                Button { archivedMode.toggle() } label: {
                    #if os(iOS)
                    HStack(spacing: 8) {
                        Image(systemName: archivedMode ? "arrow.uturn.backward" : "archivebox")
                        Text(archivedMode ? "返回会话目录" : "已归档")
                        if !archivedMode { Text("\(archivedCount)").monospacedDigit() }
                        Spacer()
                        Image(systemName: "chevron.right").font(.footnote.bold())
                    }
                    .font(.subheadline).foregroundStyle(Theme.muted)
                    .padding(.horizontal, 10).frame(minHeight: 48).contentShape(Rectangle())
                    #else
                    HStack(spacing: 6) {
                        Image(systemName: archivedMode ? "arrow.uturn.backward" : "archivebox").font(.system(size: 12))
                        Text(archivedMode ? "返回会话目录" : archivedCount > 0 ? "已归档 (\(archivedCount))" : "已归档").font(Theme.font(12))
                    }
                    .foregroundStyle(Theme.nexAgentMuted)
                    .padding(.horizontal, 6).padding(.vertical, 6)
                    .contentShape(Rectangle())
                    #endif
                }
                .buttonStyle(.plain)
                #if os(macOS)
                .padding(.top, byTime ? (WorkspaceDirectory.gap - 2) : 0)
                #endif
            }
    }

    // Compare source snapshots before asking the model for displaySessions, which itself
    // materializes an array. Array equality has a shared-storage fast path on unchanged lists.
    fileprivate struct GroupKey: Equatable {
        let owner: ObjectIdentifier
        let workspaceGeneration: Int
        let devices: [CliDevice]
        let sessions: [CliSession]
        let launches: [CliLaunch]
        let removals: Set<CliSessionKey>
        let pending: [CliSessionKey: Int]
    }

    fileprivate struct DirectoryKey: Equatable {
        let source: GroupKey
        let meta: [CliSessionKey: CliWorkbenchMeta]
        let teams: [CliTeamRunView]
        let deleted: Set<CliSessionKey>
        let attention: CliAttentionSnapshot?
        let countedKeys: Set<CliSessionKey>
        let unreadKeys: Set<CliSessionKey>
        let selected: CliSessionKey?
        let selectionPin: CliAttentionPin?
        let attentionFilter: CliAttentionFilter?
        let activeFolded: Bool
        let byTime: Bool
        let selectedDeviceID: String?
        let archived: Bool
        let query: String
        let contentHits: [CliSessionKey: String]
        let closed: Set<String>
        let earlier: Set<String>
        let teamHistory: Set<CliSessionKey>
        let projectOrder: String
        let forkParent: CliSessionKey?
        let forkTitle: String?
    }

    fileprivate struct DeviceScopeOption: Identifiable, Equatable {
        let device: CliDevice
        let count: Int
        var id: String { device.id }
    }

    fileprivate struct PhoneSplitOutline: Equatable {
        let pinned: [CliSessionOutline]
        let unread: [CliSessionOutline]
        let rest: [CliSessionOutline]
        let pinnedRoots: Int
        let unreadRoots: Int
        let restRoots: Int
    }

    fileprivate struct Directory {
        let groups: [CliDeviceGroup]
        let deviceOptions: [DeviceScopeOption]
        let activeDeviceID: String?
        let totalListedCount: Int
        let sessionsByKey: [CliSessionKey: CliSession]
        let attention: CliAttentionListResult
        let nextPin: CliAttentionPin?
        let single: Bool
        let flat: [CliSession]
        var outline: [CliSessionOutline] = []
        var phoneSplit: PhoneSplitOutline? = nil
        let devices: [RenderedDevice]
        let visibleOrder: [CliSessionKey]
        let archivedCount: Int
        let projectSignature: [String]
        #if os(macOS)
        var visibleAnchors: [PeekAnchor] = []
        #endif
    }

    @MainActor final class DirectoryCache {
        fileprivate var key: DirectoryKey?
        fileprivate var value: Directory?
        fileprivate var builtAt = 0
        fileprivate var oldestRecent: Int?
    }

    private func directory(pending: [CliSessionKey: Int]) -> Directory {
        // Read every observable dependency on hits too. The team index is derived from teams.
        let source = GroupKey(owner: ObjectIdentifier(model), workspaceGeneration: model.workspaceGeneration,
                              devices: model.devices, sessions: model.sessions,
                              launches: model.launches, removals: model.pendingRemovalKeys, pending: pending)
        let showActive = !byTime && !archivedMode
        let attention: CliAttentionSnapshot? = showActive ? model.attention : nil
        let countedKeys: Set<CliSessionKey> = (byTime && !archivedMode && query.isEmpty) ? model.attentionCountedKeys : []
        let unreadKeys: Set<CliSessionKey> = (byTime && !archivedMode && query.isEmpty) ? model.attentionUnreadKeys : []
        // Omit fields that cannot change the computed directory in recent/archived modes so
        // tapping a session or receiving attention updates does not re-sort the recent list.
        let input = DirectoryKey(
            source: source, meta: model.workbenchMeta, teams: model.teams, deleted: model.deletedKeys,
            attention: attention, countedKeys: countedKeys, unreadKeys: unreadKeys, selected: showActive ? selected : nil,
            selectionPin: showActive ? selectionPin : nil, attentionFilter: showActive ? attentionFilter : nil,
            activeFolded: showActive ? activeFolded : false, byTime: byTime, selectedDeviceID: selectedDeviceID,
            archived: archivedMode, query: query, contentHits: contentHits, closed: closedNodes,
            earlier: showActive ? earlierOpen : [], teamHistory: showActive ? teamHistoryOpen : [],
            projectOrder: byTime ? "" : projectOrderJSON,
            forkParent: byTime ? nil : pendingFork?.parentKey, forkTitle: byTime ? nil : pendingFork?.title)
        let now = showActive ? model.now : 0
        let cutoff = now - Self.recentMs
        let cache = directoryCache
        // Model time also advances on unrelated list/request notifications. Invalidate
        // for age only when a session actually crosses the seven-day folding boundary.
        if let value = cache.value, cache.key == input,
           (!showActive || (now >= cache.builtAt && (cache.oldestRecent.map({ $0 >= cutoff }) ?? true))) {
            return value
        }
        let groups: [CliDeviceGroup]
        if let value = cache.value, cache.key?.source == source {
            groups = value.groups
        } else {
            groups = CliSessions.group(devices: source.devices, sessions: model.displaySessions, showHidden: true)
        }
        let single = groups.count == 1 && groups.first?.device.online == true
        let activeDeviceID: String? = single ? nil : selectedDeviceID.flatMap { id in
            groups.contains(where: { $0.device.id == id }) ? id : nil
        }
        // Count all devices and archives while collecting rows for the active scope.
        // Each session needs only one set of visibility and workbench lookups.
        var archivedCount = 0
        var allListed: [CliSession] = []
        var projectSessions: [String: [CliSession]] = [:]
        let deviceOptions = groups.map { group -> DeviceScopeOption in
            let inScope = activeDeviceID == nil || activeDeviceID == group.device.id
            var count = 0
            for session in group.folders.lazy.flatMap(\.sessions) {
                guard !model.isDeleted(session), !model.isSideSession(session) else { continue }
                let archived = model.isArchived(session)
                let failed = isFailedWorker(session)
                if archived && !failed { archivedCount += 1 }
                guard archived == archivedMode else { continue }
                if !failed { count += 1 }
                guard inScope else { continue }
                // Failed workers can still require an answer, but stay out of project rows and counts.
                if failed {
                    guard showActive, CliAttention.needsAttention(session.key, in: attention) else { continue }
                } else if !byTime {
                    projectSessions[group.device.id, default: []].append(session)
                }
                allListed.append(session)
            }
            return DeviceScopeOption(device: group.device, count: count)
        }
        let totalListedCount = deviceOptions.reduce(0) { $0 + $1.count }
        let scopedGroups = activeDeviceID.map { id in groups.filter { $0.device.id == id } } ?? groups
        let sessionsByKey = Dictionary(allListed.map { ($0.key, $0) }, uniquingKeysWith: { a, _ in a })

        // Mobile keeps working sessions individually addressable under their lead.
        let orderedActive: (sessions: [CliSession], nextPin: CliAttentionPin?)
        let attentionResult: CliAttentionListResult
        if showActive {
            let rawActive: [CliSession] = allListed.filter { s in
                if CliAttention.needsAttention(s.key, in: attention) { return true }
                let asked = pending[s.key] ?? 0
                let shown = CliSessions.asked(s, pending: asked)
                if let binding = model.teamIndex.workerBySession[s.key] {
                    #if os(iOS)
                    if (binding.isActiveRun && binding.worker.status.isWorking) || (shown.online && shown.state == .running) { return true }
                    #endif
                    return asked > 0 || (shown.online && shown.state == .waiting) || effectiveWorkerStatus(binding) == .waiting
                }
                if shown.online && (shown.state == .running || shown.state == .waiting) { return true }
                if let activeRun = model.teamIndex.activeRunByLead[s.key], activeRun.status.isLive {
                    let counts = model.teamIndex.activeWorkingWorkers(for: s.key, sessionsByKey: sessionsByKey, pending: pending)
                    return counts.working > 0 || counts.waiting > 0
                }
                return false
            }
            orderedActive = CliAttention.orderActive(
                rawActive,
                attention: attention,
                selectedKey: selected,
                pin: selectionPin,
                allSessions: sessionsByKey
            )
            attentionResult = CliAttentionFiltering.apply(
                active: orderedActive.sessions,
                query: query,
                matchesQuery: { session in
                    let anchor: CliSession
                    if model.isTeamWorker(session), let leadKey = directoryParent(session), let lead = sessionsByKey[leadKey] {
                        anchor = lead
                    } else {
                        anchor = session
                    }
                    return matches(session, folderLabel: CliSessions.projectLabel(anchor), root: anchor.repoRoot ?? anchor.cwd)
                },
                selectedFilter: attentionFilter,
                folded: activeFolded,
                attention: attention,
                pin: selectionPin,
                selectedKey: selected
            )
        } else {
            orderedActive = ([], nil)
            attentionResult = CliAttentionListResult(matchedActive: [], chips: [], effectiveFilter: nil, displayedActive: [])
        }
        let effectiveFilter = attentionResult.effectiveFilter
        let displayedActive = attentionResult.displayedActive
        let collapsesDirectory = attentionResult.collapsesDirectory
        let nextSelectionPin: CliAttentionPin? = {
            guard var pin = orderedActive.nextPin else { return nil }
            if selectionPin?.key != pin.key || pin.filter != effectiveFilter {
                let shown = displayedActive.firstIndex(where: { $0.key == pin.key })
                // Held only in the filter it was shown in: switching to a filter it doesn't match must not pull it in.
                pin.filter = shown == nil ? nil : effectiveFilter
                pin.filterIndex = shown ?? pin.index
            }
            return pin
        }()

        let flat: [CliSession] = byTime
            ? (query.isEmpty
                ? allListed
                : allListed.filter { matches($0, folderLabel: CliSessions.projectLabel($0), root: $0.repoRoot ?? $0.cwd) })
                .sorted { $0.lastActivityAt > $1.lastActivityAt }
            : []
        let order = (byTime || collapsesDirectory) ? [:] : projectOrder
        let crossDeviceDirectory = !byTime && !collapsesDirectory && activeDeviceID == nil && scopedGroups.count > 1
        let hostedProjectSessions: [String: [CliSession]]
        if crossDeviceDirectory {
            let allProjectSessions = scopedGroups.flatMap { projectSessions[$0.device.id] ?? [] }
            hostedProjectSessions = CliSessions.partitionDirectorySessionsByDevice(
                deviceIds: scopedGroups.map(\.device.id),
                sessions: allProjectSessions,
                crossDevice: true,
                isWorker: { model.isTeamWorker($0) },
                parentOf: { directoryParent($0) }
            )
        } else {
            hostedProjectSessions = projectSessions
        }
        let renderedDevices: [RenderedDevice] = (byTime || collapsesDirectory) ? [] : scopedGroups.map { group in
            let deviceNodeId = "dev:\(group.device.id)"
            let ownCount = projectSessions[group.device.id]?.count ?? 0
            let hideDevice = true
            // Searching overrides collapse in isClosed. Hidden device headers stay expanded.
            if !hideDevice && isClosed(deviceNodeId) {
                return RenderedDevice(group: group, nodeId: deviceNodeId, ownSessionCount: ownCount, folders: [])
            }
            let folders = projectFoldersForDevice(hostedProjectSessions[group.device.id] ?? [], order: order[group.device.id] ?? []).compactMap { folder -> RenderedFolder? in
                let folderNodeId = "proj:\(group.device.id):\(folder.id)"
                if isClosed(folderNodeId) {
                    return RenderedFolder(folder: folder, nodeId: folderNodeId, rows: [], olderCount: 0)
                }
                let tree = buildFolderTree(allEntries: folder.sessions, folderNodeId: folderNodeId, folderLabel: folder.label, root: folder.cwd, pending: pending)
                guard !tree.rows.isEmpty else { return nil }
                return RenderedFolder(folder: folder, nodeId: folderNodeId, rows: tree.rows, olderCount: tree.olderCount)
            }
            return RenderedDevice(group: group, nodeId: deviceNodeId, ownSessionCount: ownCount, folders: folders)
        }
        let orderKids: ([CliSessionKey]) -> [CliSessionKey] = { keys in
            CliSessions.orderRecentChildren(keys.compactMap { sessionsByKey[$0] }).map(\.key)
        }
        #if os(macOS)
        let outline: [CliSessionOutline] = byTime && !flat.isEmpty
            ? CliSessionOutline.rows(
                ranked: flat.map(\.key),
                eligible: Set(sessionsByKey.keys),
                parent: { key in sessionsByKey[key].flatMap { directoryParent($0) } },
                closed: { key in effectiveFilter == nil && isClosed("branch:\(key)") },
                orderChildren: orderKids
            )
            : []
        let phoneSplit: PhoneSplitOutline? = (byTime && query.isEmpty && !archivedMode)
            ? splitRecentOutline(outline, sessions: sessionsByKey, pending: pending, countedKeys: countedKeys, unreadKeys: unreadKeys)
            : nil
        let visibleAnchors: [PeekAnchor] = {
            var anchors: [PeekAnchor] = []
            var seen = Set<CliSessionKey>()
            func add(_ key: CliSessionKey, section: String) {
                if seen.insert(key).inserted { anchors.append(PeekAnchor(key: key, section: section)) }
            }
            if !displayedActive.isEmpty && !activeFolded {
                for s in displayedActive { add(s.key, section: "active") }
            }
            if byTime {
                if let split = phoneSplit {
                    for item in split.pinned { add(item.id, section: "flat") }
                    for item in split.unread { add(item.id, section: "flat") }
                    for item in split.rest { add(item.id, section: "flat") }
                } else {
                    for item in outline { add(item.id, section: "flat") }
                }
            } else if !collapsesDirectory {
                for dev in renderedDevices where single || activeDeviceID != nil || !isClosed(dev.nodeId) {
                    for f in dev.folders where !isClosed(f.nodeId) {
                        for entry in f.rows {
                            if case .session(let s, _, _, _, _, _) = entry { add(s.key, section: "folder:\(f.nodeId)") }
                        }
                    }
                }
            }
            return anchors
        }()
        let visibleOrder = visibleAnchors.map(\.key)
        #else
        let ranked = byTime ? flat : activeFolded ? [] : displayedActive
        let outline = ranked.isEmpty ? [] : CliSessionOutline.rows(
            ranked: ranked.map(\.key), eligible: Set(sessionsByKey.keys),
            parent: { key in sessionsByKey[key].flatMap { directoryParent($0) } },
            closed: { key in effectiveFilter == nil && isClosed("branch:\(key)") },
            orderChildren: byTime ? orderKids : nil
        )
        let phoneSplit: PhoneSplitOutline? = (byTime && query.isEmpty && !archivedMode)
            ? splitRecentOutline(outline, sessions: sessionsByKey, pending: pending, countedKeys: countedKeys, unreadKeys: unreadKeys)
            : nil
        let visibleOrder: [CliSessionKey] = {
            var keys: [CliSessionKey] = []
            var seen = Set<CliSessionKey>()
            func add(_ key: CliSessionKey) {
                if seen.insert(key).inserted { keys.append(key) }
            }
            if let split = phoneSplit {
                for item in split.pinned { add(item.id) }
                for item in split.unread { add(item.id) }
                for item in split.rest { add(item.id) }
            } else {
                for item in outline { add(item.id) }
            }
            if !byTime && !collapsesDirectory {
                for dev in renderedDevices {
                    for f in dev.folders where !isClosed(f.nodeId) {
                        for entry in f.rows {
                            if case .session(let s, _, _, _, _, _) = entry { add(s.key) }
                        }
                    }
                }
            }
            return keys
        }()
        #endif
        let signature = groups.map { "\($0.device.id):\($0.folders.map(\.id).joined(separator: ","))" }
        var result = Directory(groups: groups, deviceOptions: deviceOptions, activeDeviceID: activeDeviceID,
                               totalListedCount: totalListedCount, sessionsByKey: sessionsByKey, attention: attentionResult,
                               nextPin: nextSelectionPin, single: single, flat: flat, devices: renderedDevices,
                               visibleOrder: visibleOrder, archivedCount: archivedCount, projectSignature: signature)
        result.outline = outline
        result.phoneSplit = phoneSplit
        #if os(macOS)
        result.visibleAnchors = visibleAnchors
        #endif
        cache.key = input
        cache.builtAt = now
        cache.oldestRecent = showActive && query.isEmpty && !collapsesDirectory
            ? allListed.lazy.map(\.lastActivityAt).filter { $0 >= cutoff }.min() : nil
        cache.value = result
        return result
    }

    var body: some View {
        let pending = model.publishedPendingCounts
        let list = directory(pending: pending)
        let groups = list.groups
        let single = list.single
        let visibleOrder = list.visibleOrder
        #if os(macOS)
        let visibleAnchors = list.visibleAnchors
        let stackSpacing: CGFloat = byTime ? 0 : WorkspaceDirectory.gap
        let sectionGapPad: CGFloat = byTime ? WorkspaceDirectory.gap : 0
        #else
        let stackSpacing: CGFloat = WorkspaceDirectory.gap
        #endif
        // Separate statements and the dialogs in their own function keep each piece small enough to type-check.
        let scroll = ScrollView {
            LazyVStack(alignment: .leading, spacing: stackSpacing) {
                directoryActions

                // Directory title, appearance, sorting, projects, notifications and search.
                let manageDeviceID = single ? groups.first?.device.id : list.activeDeviceID
                #if os(iOS)
                if onBoard != nil || !model.devices.isEmpty || !groups.isEmpty || archivedMode || searchOpen {
                    directoryHeader(single: single, deviceID: manageDeviceID, deviceOptions: list.deviceOptions, activeDeviceID: list.activeDeviceID, totalCount: list.totalListedCount)
                }
                if !single && !list.deviceOptions.isEmpty && !archivedMode && model.loaded {
                    deviceScopeBar(options: list.deviceOptions, activeID: list.activeDeviceID, total: list.totalListedCount)
                }
                #else
                directoryHeader(single: single, deviceID: manageDeviceID, deviceOptions: list.deviceOptions, activeDeviceID: list.activeDeviceID, totalCount: list.totalListedCount)
                    .padding(.bottom, sectionGapPad)
                if !single && !list.deviceOptions.isEmpty && !archivedMode && model.loaded {
                    macDeviceScopeBar(options: list.deviceOptions, activeID: list.activeDeviceID, total: list.totalListedCount)
                        .padding(.bottom, sectionGapPad)
                }
                #endif

                directoryNotices(groupsEmpty: groups.isEmpty)

                directorySessions(
                    attentionResult: list.attention,
                    sessionsByKey: list.sessionsByKey,
                    pending: pending,
                    flat: list.flat, outline: list.outline,
                    phoneSplit: list.phoneSplit,
                    renderedDevices: list.devices,
                    single: single,
                    activeDeviceID: list.activeDeviceID,
                    archivedCount: list.archivedCount
                )
            }
            #if os(iOS)
            .padding(.horizontal, WorkspaceDirectory.inset)
            #endif
            .padding(.bottom, 10)
            .toneGlideContainer(fill: Theme.hoverLens, cornerRadius: ToneRadius.md, border: Theme.hoverLensEdge)
        }
        .scrollIndicators(.never)
        #if os(iOS)
        .refreshable { [model] in await model.refresh() }
        #endif
        let observed = scroll
        .onChange(of: list.projectSignature, initial: true) { _, _ in
            rememberVisibleProjects(groups)
        }
        .onChange(of: list.nextPin, initial: true) { _, next in
            if selectionPin != next { selectionPin = next }
        }
        .onChange(of: visibleOrder, initial: true) { _, next in
            if model.visibleSessionKeys != next { model.visibleSessionKeys = next }
        }
        .onChange(of: list.attention.effectiveFilter) { _, next in
            if attentionFilter != nil && next == nil { attentionFilter = nil }
        }
        .onChange(of: activeFolded) { _, folded in
            if folded { attentionFilter = nil }
        }
        .onChange(of: byTime) { _, isByTime in
            if isByTime { attentionFilter = nil }
            draggingSession = nil
            sessionDropTarget = nil
        }
        .onChange(of: archivedMode) { _, isArchived in
            if isArchived { attentionFilter = nil }
            draggingSession = nil
            sessionDropTarget = nil
        }
        .onChange(of: query) { _, _ in
            draggingSession = nil
            sessionDropTarget = nil
        }
        .onDisappear {
            draggingSession = nil
            sessionDropTarget = nil
        }
        let keyed = observed
        #if os(macOS)
        .agentListKeyboard(
            active: shortcutsEnabled && !hasModalOpen && !searchFocused && (focusedListTarget != nil || peekAnchor != nil),
            allowInPopover: peekAnchor != nil,
            onSpace: {
                if peekAnchor != nil {
                    peekAnchor = nil
                    return true
                }
                guard case .row(let anchor) = focusedListTarget, !CliLaunches.isLaunchKey(anchor.key) else { return false }
                if visibleAnchors.contains(anchor) {
                    peekAnchor = anchor
                    return true
                }
                if let match = visibleAnchors.first(where: { $0.key == anchor.key }) {
                    peekAnchor = match
                    return true
                }
                if model.displaySessions.contains(where: { $0.key == anchor.key && !model.isDeleted($0) }) {
                    fallbackPeek = AgentPeekTarget(key: anchor.key)
                    return true
                }
                return false
            },
            onEscape: {
                if peekAnchor != nil {
                    peekAnchor = nil
                    return true
                }
                if focusedListTarget != nil, attentionFilter != nil {
                    attentionFilter = nil
                    return true
                }
                return false
            },
            onF2: {
                guard !archivedMode, peekAnchor == nil,
                      case .row(let anchor) = focusedListTarget,
                      !CliLaunches.isLaunchKey(anchor.key),
                      let target = list.sessionsByKey[anchor.key] else { return false }
                beginRename(target)
                return true
            }
        )
        #endif
        .background {
            if shortcutsEnabled {
                Group {
                    #if os(macOS)
                    Button("") { stepVisibleSession(1, visibleOrder: visibleOrder, visibleAnchors: visibleAnchors) }
                        .keyboardShortcut(.downArrow, modifiers: [.option, .command])
                    Button("") { stepVisibleSession(-1, visibleOrder: visibleOrder, visibleAnchors: visibleAnchors) }
                        .keyboardShortcut(.upArrow, modifiers: [.option, .command])
                    #else
                    Button("") { stepVisibleSession(1, visibleOrder: visibleOrder) }
                        .keyboardShortcut(.downArrow, modifiers: [.option, .command])
                    Button("") { stepVisibleSession(-1, visibleOrder: visibleOrder) }
                        .keyboardShortcut(.upArrow, modifiers: [.option, .command])
                    #endif
                }
                .opacity(0)
                .frame(width: 0, height: 0)
                .allowsHitTesting(false)
                .accessibilityHidden(true)
            }
        }
        .task(id: query) {
            contentHits = [:]
            searchError = ""
            guard !query.isEmpty else { return }
            let bounded = query.utf16.count > 200 ? String(query.prefix(200)) : query
            try? await Task.sleep(for: .milliseconds(300))
            guard !Task.isCancelled else { return }
            do {
                let hits = try await model.searchSessions(bounded)
                guard !Task.isCancelled else { return }
                var map: [CliSessionKey: String] = [:]
                for hit in hits where map[hit.key] == nil { map[hit.key] = hit.snippet }
                contentHits = map
            } catch {
                if !Task.isCancelled { searchError = "正文搜索失败，仅显示标题匹配" }
            }
        }
        return withDirectoryDialogs(keyed)
    }

    /// The rename, archive, delete, ID and dispatch dialogs and the project and peek sheets of the directory.
    private func withDirectoryDialogs<Content: View>(_ content: Content) -> some View {
        content
            .alert("重命名会话", isPresented: Binding(get: { renaming != nil }, set: { if !$0 { renaming = nil } })) {
                TextField("会话名称", text: $renameText)
                Button("取消", role: .cancel) { renaming = nil }
                Button("保存") {
                    guard let target = renaming else { return }
                    let nextTitle = renameText.trimmingCharacters(in: .whitespacesAndNewlines)
                    renaming = nil
                    guard !nextTitle.isEmpty else { return }
                    Task {
                        actionBusy = true; defer { actionBusy = false }
                        do { try await model.renameWorkbenchSession(target.session, title: nextTitle, expectedId: target.id, expectedVersion: target.version) }
                        catch { actionError = CliErrorText.text(for: error) }
                    }
                }
            }
            .alert("归档会话？", isPresented: Binding(get: { confirmingArchive != nil }, set: { if !$0 { confirmingArchive = nil } }), presenting: confirmingArchive) { target in
                Button("取消", role: .cancel) { confirmingArchive = nil }
                Button("归档会话") {
                    confirmingArchive = nil
                    let title = model.displayTitle(for: target)
                    Task {
                        do { try await model.archiveWorkbenchSession(target, archived: true) }
                        catch is CancellationError { return }
                        catch { model.removalError = "归档「\(title)」：\(CliErrorText.text(for: error))" }
                    }
                }
            } message: { target in
                let hasWorkers = !(model.teamIndex.workerKeysByLead[target.key]?.isEmpty ?? true)
                Text(hasWorkers ? "归档后会同步归档其协作工人会话，可在「已归档」中一起恢复。" : "归档后会同步隐藏电脑上的原生会话，可在「已归档」中恢复。")
            }
            .alert("删除会话？", isPresented: Binding(get: { confirmingDelete != nil }, set: { if !$0 { confirmingDelete = nil } }), presenting: confirmingDelete) { target in
                Button("取消", role: .cancel) { confirmingDelete = nil }
                Button("删除", role: .destructive) {
                    confirmingDelete = nil
                    let title = model.displayTitle(for: target.session)
                    Task {
                        do { try await model.deleteWorkbenchSession(target.session, expectedId: target.id, expectedVersion: target.version) }
                        catch is CancellationError { return }
                        catch { model.removalError = "删除「\(title)」：\(CliErrorText.text(for: error))" }
                    }
                }
            } message: { target in
                Text("将永久删除「\(model.displayTitle(for: target.session))」和它通过协作创建的子会话，无法恢复。其他分支和侧聊会保留。")
            }
            .alert("会话 ID", isPresented: Binding(get: { showingID != nil }, set: { if !$0 { showingID = nil } })) {
                Button("复制 ID") {
                    if let id = showingID?.nativeId { copyToPasteboard(id) }
                    showingID = nil
                }
                Button("关闭", role: .cancel) { showingID = nil }
            } message: {
                Text(showingID?.nativeId ?? "")
            }
            .sheet(isPresented: Binding(get: { managingDevice != nil }, set: { if !$0 { managingDevice = nil } })) {
                if let deviceId = managingDevice {
                    ProjectManagerSheet(model: model, deviceId: deviceId, order: projectOrder[deviceId] ?? []) { next in
                        var map = projectOrder
                        map[deviceId] = next
                        saveOrder(map)
                    }
                }
            }
            .alert(
                "取消派活",
                isPresented: Binding(get: { confirmingCancelDispatch != nil }, set: { if !$0 { confirmingCancelDispatch = nil } }),
                presenting: confirmingCancelDispatch
            ) { target in
                Button("取消", role: .cancel) { confirmingCancelDispatch = nil }
                Button("确认", role: .destructive) {
                    confirmingCancelDispatch = nil
                    performCancelDispatch(id: target.id)
                }
            } message: { target in
                let title = target.title.isEmpty ? "当前派活" : target.title
                Text("取消派活「\(title)」？")
            }
            #if os(iOS)
            .sheet(item: $peekSheetTarget) { target in
                AgentSessionPeekSheet(
                    model: model,
                    bots: workspace?.state?.bots ?? [],
                    key: target.key
                ) {
                    onSelect(target.key)
                }
            }
            #else
            .sheet(item: $fallbackPeek) { target in
                AgentSessionPeekSheet(
                    model: model,
                    bots: workspace?.state?.bots ?? [],
                    key: target.key,
                    pinDisabled: target.key == selected,
                    onOpen: { onSelect(target.key) },
                    onPinRight: pinSession.map { pin in { pin(target.key) } }
                )
            }
            #endif
    }

    private var hasModalOpen: Bool {
        let base = renaming != nil || confirmingArchive != nil || confirmingDelete != nil
            || showingID != nil || managingDevice != nil
            || confirmingCancelDispatch != nil
        #if os(macOS)
        return base || fallbackPeek != nil
        #else
        return base || peekSheetTarget != nil
        #endif
    }

    #if os(macOS)
    private func stepVisibleSession(_ delta: Int, visibleOrder: [CliSessionKey], visibleAnchors: [PeekAnchor]) {
        guard !hasModalOpen,
              let next = CliAttention.stepSession(visibleKeys: visibleOrder, selectedKey: selected, delta: delta) else { return }
        peekAnchor = nil
        if focusedListTarget != nil, let anchor = visibleAnchors.first(where: { $0.key == next }) {
            focusedListTarget = .row(anchor)
        }
        onSelect(next)
    }
    #else
    private func stepVisibleSession(_ delta: Int, visibleOrder: [CliSessionKey]) {
        guard !hasModalOpen,
              let next = CliAttention.stepSession(visibleKeys: visibleOrder, selectedKey: selected, delta: delta) else { return }
        onSelect(next)
    }
    #endif

    private func performCancelDispatch(id: String) {
        Task {
            actionBusy = true; defer { actionBusy = false }
            actionError = ""
            do { try await model.cancelDispatch(id: id) }
            catch { actionError = CliErrorText.text(for: error) }
        }
    }

    private func toolbarIcon(_ symbol: String, label: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 13))
                .foregroundStyle(active ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                .frame(width: 26, height: 26)
                .background(active ? Theme.nexAgentSoft : .clear, in: RoundedRectangle(cornerRadius: 6))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(label)
        .accessibilityLabel(label)
    }

    @ViewBuilder private var searchFieldInput: some View {
        let field = TextField("搜索会话标题或内容", text: $filter)
            .textFieldStyle(.plain)
            #if os(iOS)
            .font(.body).submitLabel(.search)
            #else
            .font(Theme.font(12.5))
            #endif
            .focused($searchFocused)
        #if os(macOS)
        field.onExitCommand { searchOpen = false; filter = "" }
        #else
        field
        #endif
    }

    private func pinned(
        _ active: [CliSession],
        outline: [CliSessionOutline],
        matchedCount: Int,
        chips: [CliAttentionFilterChip],
        effectiveFilter: CliAttentionFilter?,
        sessionsByKey: [CliSessionKey: CliSession],
        pending: [CliSessionKey: Int]
    ) -> some View {
        let attention = model.attention
        let sectionTitle = attention != nil ? "需要关注" : "进行中"
        let indicator = CliAttention.foldedIndicator(active: active, attention: attention) { s in
            CliSessions.asked(s, pending: pending[s.key] ?? 0).state == .waiting
                || effectiveWorkerStatus(model.teamIndex.workerBySession[s.key]) == .waiting
        }
        let headerCount = CliAttentionFiltering.headerCount(
            matchedActiveCount: matchedCount,
            folded: activeFolded,
            isSearching: !query.isEmpty,
            attention: attention
        )
        return VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 4) {
                Button { activeFolded.toggle() } label: {
                    HStack(spacing: 5) {
                        #if os(iOS)
                        Image(systemName: activeFolded ? "chevron.right" : "chevron.down").font(.caption.bold()).frame(width: 14)
                        Text(sectionTitle).font(.subheadline.weight(.semibold)).foregroundStyle(Theme.ink)
                        #else
                        Image(systemName: activeFolded ? "chevron.right" : "chevron.down").font(.system(size: 9, weight: .semibold))
                        Text(sectionTitle).font(Theme.font(11, weight: .semibold))
                        #endif
                        if activeFolded {
                            switch indicator {
                            case .needsYou:
                                Circle().fill(Theme.approval).frame(width: 6, height: 6).accessibilityLabel("有会话等你处理")
                            case .done:
                                #if os(iOS)
                                Circle().fill(Theme.success).frame(width: 7, height: 7).accessibilityLabel("有新结果")
                                #else
                                AgentResultDot()
                                #endif
                            case .none:
                                EmptyView()
                            }
                        }
                        Spacer()
                        #if os(iOS)
                        Text("\(headerCount)").font(.footnote).monospacedDigit()
                        #else
                        Text("\(headerCount)").font(Theme.font(11)).monospacedDigit()
                        #endif
                    }
                    #if os(iOS)
                    .frame(minHeight: 44)
                    #endif
                    .foregroundStyle(Theme.nexAgentMuted).padding(.horizontal, 6).padding(.vertical, 3).contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(activeFolded ? "展开\(sectionTitle)" : "收起\(sectionTitle)")
                #if os(iOS)
                .accessibilityValue("\(headerCount) 个会话")
                #endif

                if let attention, attention.unread > 0 {
                    Button("全部已读") {
                        Task { await model.markAllSeen() }
                    }
                    #if os(iOS)
                    .font(.footnote.weight(.medium)).foregroundStyle(Theme.ink)
                    .chatPress(.row)
                    #else
                    .font(Theme.font(11))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .padding(.horizontal, 6).padding(.vertical, 3)
                    .buttonStyle(.plain)
                    #endif
                }
            }

            if !activeFolded {
                if !chips.isEmpty {
                    attentionFilterBar(chips: chips, selected: effectiveFilter)
                }
                #if os(iOS)
                phoneOutline(outline, sessions: sessionsByKey, pending: pending, active: true, filtered: effectiveFilter != nil)
                #else
                ForEach(active) { session in
                    let binding = model.teamIndex.workerBySession[session.key]
                    let leadSession = binding.flatMap { sessionsByKey[$0.run.leadKey] }
                    let activeRun = model.teamIndex.activeRunByLead[session.key]
                    let counts = model.teamIndex.activeWorkingWorkers(for: session.key, sessionsByKey: sessionsByKey, pending: pending)
                    let teamSummary: TeamActivity? = activeRun.flatMap { run in
                        run.status.isLive && (counts.working > 0 || run.status == .paused) ? (counts.working, counts.waiting, run.status == .paused) : nil
                    }
                    let workerSub: String? = binding.map { b in
                        "协作 · 来自 \(leadSession.map { model.displayTitle(for: $0) } ?? b.run.title)"
                    }
                    let remoteDevice: String? = {
                        guard let binding, let leadDev = binding.run.leadDeviceId, leadDev != session.deviceId else { return nil }
                        return remoteDeviceLabel(for: session)
                    }()
                    let ctx = (binding != nil || teamSummary != nil) ? nil : CliSessions.projectLabel(session)
                    VStack(alignment: .leading, spacing: 1) {
                        row(
                            session,
                            asked: pending[session.key] ?? 0,
                            context: ctx,
                            remoteDeviceName: remoteDevice,
                            snippet: query.isEmpty ? nil : contentHits[session.key],
                            depth: 0,
                            hasChildren: false,
                            activeSection: true,
                            teamSummary: teamSummary,
                            section: "active"
                        )
                        if let workerSub {
                            Text(workerSub).font(Theme.font(11)).foregroundStyle(Theme.nexAgentMuted).lineLimit(1).padding(.leading, 48).padding(.bottom, 2)
                        }
                    }
                }
                #endif
            }
            Divider().overlay(Theme.nexAgentBorder).padding(.top, 4)
        }
    }

    private func attentionFilterStyle(_ filter: CliAttentionFilter, selected: Bool) -> (fg: Color, bg: Color, border: Color) {
        switch filter {
        case .error:
            return (Theme.danger, Theme.danger.opacity(selected ? 0.24 : 0.13), selected ? Theme.danger : .clear)
        case .needsYou, .decide:
            return (Theme.approval, Theme.approval.opacity(selected ? 0.24 : 0.13), selected ? Theme.approval : .clear)
        case .done:
            #if os(iOS)
            return (Theme.success, Theme.successSoft, selected ? Theme.success : .clear)
            #else
            return (Theme.attentionDone, Theme.attentionDone.opacity(selected ? 0.24 : 0.13), selected ? Theme.attentionDone : .clear)
            #endif
        case .dispatched:
            return (
                selected ? Theme.nexAgentAccent : Theme.nexAgentInk,
                selected ? Theme.nexAgentSoft : Theme.nexAgentInset,
                selected ? Theme.nexAgentAccent : .clear
            )
        }
    }

    private func attentionFilterBar(chips: [CliAttentionFilterChip], selected: CliAttentionFilter?) -> some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 5) {
                ForEach(chips) { chip in
                    let isSelected = selected == chip.filter
                    let style = attentionFilterStyle(chip.filter, selected: isSelected)
                    Button {
                        #if os(macOS)
                        focusedListTarget = isSelected ? nil : .filter(chip.filter)
                        #endif
                        attentionFilter = isSelected ? nil : chip.filter
                    } label: {
                        HStack(spacing: 3) {
                            Text(chip.filter.label)
                            Text("\(chip.count)").monospacedDigit()
                        }
                        #if os(iOS)
                        .font(.footnote.weight(isSelected ? .semibold : .medium))
                        .padding(.horizontal, 3).padding(.vertical, 4)
                        #else
                        .font(Theme.font(11, weight: isSelected ? .semibold : .medium))
                        #endif
                        .foregroundStyle(style.fg)
                        .padding(.horizontal, 8).padding(.vertical, 3)
                        .background(style.bg, in: Capsule())
                        .overlay(Capsule().strokeBorder(style.border, lineWidth: 1.2))
                        #if os(iOS)
                        .frame(minHeight: 44).contentShape(Rectangle())
                        #else
                        .contentShape(Capsule())
                        #endif
                    }
                    .buttonStyle(.plain)
                    #if os(macOS)
                    .focusable()
                    .focusEffectDisabled()
                    .focused($focusedListTarget, equals: .filter(chip.filter))
                    #endif
                    .accessibilityLabel("\(chip.filter.label) \(chip.count)")
                    .accessibilityAddTraits(isSelected ? .isSelected : [])
                }
            }
            .padding(.horizontal, 6)
            .padding(.vertical, 3)
        }
    }

    @ViewBuilder
    private func directoryStack<Content: View>(spacing: CGFloat, @ViewBuilder content: () -> Content) -> some View {
        LazyVStack(alignment: .leading, spacing: spacing, content: content)
    }

    private typealias TeamActivity = (working: Int, waiting: Int, paused: Bool)

    private func teamActivity(
        _ key: CliSessionKey, sessions: [CliSessionKey: CliSession], pending: [CliSessionKey: Int]
    ) -> TeamActivity? {
        guard let run = model.teamIndex.activeRunByLead[key], run.status.isLive else { return nil }
        let counts = model.teamIndex.activeWorkingWorkers(for: key, sessionsByKey: sessions, pending: pending)
        return (counts.working, counts.waiting, run.status == .paused)
    }

    private func device(_ rendered: RenderedDevice, sessions: [CliSessionKey: CliSession], pending: [CliSessionKey: Int], single: Bool, activeDeviceID: String? = nil) -> some View {
        let group = rendered.group
        let deviceNodeId = rendered.nodeId
        let hideHeader = true
        return directoryStack(spacing: 4) {
            if !hideHeader {
                #if os(iOS)
                HStack(spacing: 0) {
                    Button { toggleNode(deviceNodeId) } label: {
                        HStack(spacing: 8) {
                            Image(systemName: isClosed(deviceNodeId) ? "chevron.right" : "chevron.down")
                                .font(.caption.bold()).foregroundStyle(Theme.muted).frame(width: 14)
                            Circle().fill(group.device.online ? Theme.deviceOnline : Theme.offline).frame(width: 7, height: 7)
                            Text(group.device.name).font(.callout.weight(.semibold)).lineLimit(1)
                            Text(group.device.online ? "\(group.count)" : (group.device.wakeable ? "休眠" : "离线"))
                                .font(.footnote).monospacedDigit().foregroundStyle(Theme.muted)
                            Spacer(minLength: 0)
                        }
                        .padding(.leading, 6).frame(minHeight: 44).contentShape(Rectangle())
                    }
                    .chatPress(.row)
                    .accessibilityValue(isClosed(deviceNodeId) ? "已折叠" : "已展开")
                    if !archivedMode {
                        Button { managingDevice = group.device.id } label: {
                            Image(systemName: "slider.horizontal.3").foregroundStyle(Theme.muted)
                        }
                        .chatPress(.icon).accessibilityLabel("管理 \(group.device.name) 的项目")
                    }
                }
                .foregroundStyle(Theme.ink)
                #else
                HStack(spacing: 6) {
                    Button { toggleNode(deviceNodeId) } label: {
                        Image(systemName: isClosed(deviceNodeId) ? "chevron.right" : "chevron.down")
                            .font(.system(size: 9, weight: .semibold))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .frame(width: 14, height: 14)
                    }
                    .buttonStyle(.plain)
                    Circle().fill(group.device.online ? Theme.deviceOnline : Theme.offline).frame(width: 7, height: 7)
                    Text(group.device.name).font(Theme.font(13, weight: .semibold)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                    Text(group.device.online ? "\(group.count)" : (group.device.wakeable ? "休眠" : "离线")).font(.caption).foregroundStyle(Theme.nexAgentMuted)
                    Spacer()
                    if !archivedMode {
                        Button { managingDevice = group.device.id } label: { Image(systemName: "line.3.horizontal") }
                            .buttonStyle(.plain).foregroundStyle(Theme.nexAgentMuted)
                            .accessibilityLabel("管理 \(group.device.name) 的项目")
                            .help("管理项目")
                    }
                }
                #endif
            }
            if hideHeader || !isClosed(deviceNodeId) {
                #if os(iOS)
                if !archivedMode {
                    if query.isEmpty && rendered.folders.isEmpty && rendered.ownSessionCount == 0 {
                        emptySessions(for: group.device)
                    } else if !query.isEmpty && group.count == 0 {
                        Text("暂无会话").font(.caption).foregroundStyle(Theme.nexAgentMuted)
                    }
                }
                #endif
                #if os(macOS)
                let childWaiting = childWaitingAncestors(sessions: sessions, pending: pending)
                #endif
                ForEach(rendered.folders) { renderedFolder in
                    let folder = renderedFolder.folder
                    let folderId = folder.id
                    let folderNodeId = renderedFolder.nodeId
                    let dragPayload = "\(group.device.id)\n\(folderId)"
                    let movable = !folder.scratch && query.isEmpty && !archivedMode
                    let dropHere = dropTarget?.id == folderNodeId
                    directoryStack(spacing: 2) {
                        if dropHere && dropTarget?.after == false {
                            Rectangle().fill(Theme.nexAgentAccent).frame(height: 2).padding(.horizontal, 4)
                        }
                        folderHeader(group: group, folder: folder, folderNodeId: folderNodeId, dragPayload: dragPayload, movable: movable, showDevice: !single && activeDeviceID == nil)
                        if dropHere && dropTarget?.after == true {
                            Rectangle().fill(Theme.nexAgentAccent).frame(height: 2).padding(.horizontal, 4)
                        }

                        if !isClosed(folderNodeId) {
                            #if os(iOS)
                            VStack(alignment: .leading, spacing: 0) {
                                folderRows(renderedFolder: renderedFolder, group: group, folderNodeId: folderNodeId, sessions: sessions, pending: pending)
                            }
                            .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(Theme.nexAgentBorder, lineWidth: 1))
                            .clipShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
                            #else
                            VStack(alignment: .leading, spacing: 0) {
                                folderRows(renderedFolder: renderedFolder, group: group, folderNodeId: folderNodeId, sessions: sessions, pending: pending, childWaiting: childWaiting)
                            }
                            #endif
                        }
                    }
                    .padding(.bottom, 6)
                }
            }
            #if os(macOS)
            if group.count == 0 && !archivedMode { Text("暂无会话").font(.caption).foregroundStyle(Theme.nexAgentMuted) }
            #endif
        }
    }

    @ViewBuilder
    private func folderRows(
        renderedFolder: RenderedFolder,
        group: CliDeviceGroup,
        folderNodeId: String,
        sessions: [CliSessionKey: CliSession],
        pending: [CliSessionKey: Int],
        childWaiting: Set<CliSessionKey> = []
    ) -> some View {
        ForEach(renderedFolder.rows) { entry in
            switch entry {
            case .session(let s, let depth, let childCount, let guides, let historyStyle, let parent):
                sessionTreeRow(s, team: teamActivity(s.key, sessions: sessions, pending: pending), deviceId: group.device.id, rows: renderedFolder.rows, folderNodeId: folderNodeId, parent: parent, asked: pending[s.key] ?? 0, depth: depth, childCount: childCount, guides: guides, historyStyle: historyStyle, childWaiting: childWaiting.contains(s.key))
            case .pendingFork(_, let title, let depth, let guides, let hasFollowing):
                #if os(macOS)
                macPendingForkRow(title: title, depth: depth, guides: guides, hasFollowing: hasFollowing, inFolderCard: false)
                #else
                HStack(spacing: 7) {
                    Color.clear.frame(width: 16, height: 14)
                    ProgressView().controlSize(.mini)
                    Text(title).font(Theme.font(12.5)).foregroundStyle(Theme.nexAgentMuted).lineLimit(1)
                    Spacer()
                }
                .padding(.leading, CGFloat(min(depth, 6) * 14) + 6)
                .padding(.vertical, 6)
                #endif
            case .teamHistoryToggle(let leadKey, let count, let expanded, let depth):
                Button {
                    if expanded { teamHistoryOpen.remove(leadKey) } else { teamHistoryOpen.insert(leadKey) }
                } label: {
                    HStack(spacing: 5) {
                        Image(systemName: expanded ? "chevron.down" : "chevron.right").font(.system(size: 9, weight: .semibold))
                        #if os(iOS)
                        Text("历史协作 \(count)").font(.footnote.weight(.medium)).frame(minHeight: 44)
                        #else
                        Text("历史协作 \(count)").font(Theme.font(11.5, weight: .medium))
                        #endif
                        Spacer()
                    }
                    .foregroundStyle(Theme.nexAgentMuted)
                    .padding(.leading, CGFloat(min(depth, 6) * 14) + 22)
                    .padding(.vertical, 4)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            case .teamHistoryHeader(_, let title, let status, let depth):
                HStack(spacing: 6) {
                    Text(title).font(Theme.font(11, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted).lineLimit(1)
                    Spacer()
                    Text(status).font(Theme.font(10.5)).foregroundStyle(Theme.nexAgentMuted)
                }
                .padding(.leading, CGFloat(min(depth, 6) * 14) + 24)
                .padding(.trailing, 8).padding(.top, 4).padding(.bottom, 1)
            }
        }

        if renderedFolder.olderCount > 0 {
            let open = earlierOpen.contains(folderNodeId)
            Button {
                if open { earlierOpen.remove(folderNodeId) } else { earlierOpen.insert(folderNodeId) }
            } label: {
                HStack(spacing: 5) {
                    Image(systemName: open ? "chevron.down" : "chevron.right").font(.system(size: 9, weight: .semibold))
                    #if os(iOS)
                    Text("更早 \(renderedFolder.olderCount)").font(.footnote).frame(minHeight: 44)
                    #else
                    Text("更早 \(renderedFolder.olderCount)").font(Theme.font(11.5))
                    #endif
                    Spacer()
                }
                .foregroundStyle(Theme.nexAgentMuted)
                .padding(.leading, 22).padding(.vertical, 4)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
        }
    }

    @ViewBuilder
    private func folderHeader(group: CliDeviceGroup, folder: CliFolderGroup, folderNodeId: String, dragPayload: String, movable: Bool, showDevice: Bool = false) -> some View {
        #if os(macOS)
        let header = MacHoverScope { isHovered in
            folderHeaderContent(group: group, folder: folder, folderNodeId: folderNodeId, showDevice: showDevice, isHovered: isHovered)
        }
        .opacity(draggingProject == dragPayload ? 0.45 : 1)
        .help(folder.roots.count > 1 ? folder.roots.joined(separator: "\n") : folder.cwd)
        #else
        let header = folderHeaderContent(group: group, folder: folder, folderNodeId: folderNodeId, showDevice: showDevice, isHovered: false)
            .opacity(draggingProject == dragPayload ? 0.45 : 1)
            .help(folder.roots.count > 1 ? folder.roots.joined(separator: "\n") : folder.cwd)
        #endif

        if movable {
            header
                .draggable(dragPayload) {
                    Text(folder.label).font(Theme.font(12, weight: .semibold))
                        .padding(.horizontal, 10).padding(.vertical, 5)
                        .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 8))
                        .onAppear {
                            draggingProject = dragPayload
                            draggingSession = nil
                            sessionDropTarget = nil
                        }
                        .onDisappear { if draggingProject == dragPayload { draggingProject = nil } }
                }
                .dropDestination(for: String.self) { items, location in
                    dropTarget = nil
                    draggingProject = nil
                    guard let payload = items.first, !payload.hasPrefix("cli-session\n") else { return false }
                    let parts = payload.split(separator: "\n", maxSplits: 1).map(String.init)
                    guard parts.count == 2, parts[0] == group.device.id else { return false }
                    moveProject(deviceId: group.device.id, folders: group.folders, moving: parts[1], target: folder.id, after: location.y > 16)
                    return true
                } isTargeted: { targeted in
                    if targeted && draggingProject != nil { dropTarget = (folderNodeId, true) }
                    else if dropTarget?.id == folderNodeId { dropTarget = nil }
                }
        } else {
            header
        }
    }

    private func folderHeaderContent(group: CliDeviceGroup, folder: CliFolderGroup, folderNodeId: String, showDevice: Bool, isHovered: Bool) -> some View {
        HStack(spacing: 5) {
            #if os(iOS)
            Button { toggleNode(folderNodeId) } label: {
                HStack(spacing: 6) {
                    Image(systemName: isClosed(folderNodeId) ? "chevron.right" : "chevron.down")
                        .font(.caption.bold()).foregroundStyle(Theme.muted).frame(width: 14)
                    Text(folder.label).font(.footnote.weight(.semibold)).lineLimit(typeSize.isAccessibilitySize ? 2 : 1)
                    if showDevice {
                        Text("· \(group.device.name)\(group.device.online ? "" : (group.device.wakeable ? " (休眠)" : " (离线)"))")
                            .font(.caption).foregroundStyle(Theme.muted).opacity(0.8).lineLimit(1)
                    }
                    if query.isEmpty && isClosed(folderNodeId) {
                        Text("\(folder.sessions.count)").font(.caption).monospacedDigit()
                            .foregroundStyle(Theme.muted)
                            .padding(.horizontal, 6).padding(.vertical, 1)
                            .background(Theme.secondary, in: Capsule())
                            .lineLimit(1)
                    }
                }
                .foregroundStyle(Theme.muted)
                .frame(maxWidth: .infinity, minHeight: 38, alignment: .leading).contentShape(Rectangle())
            }
            .chatPress(.row)
            .accessibilityValue(isClosed(folderNodeId) ? "已折叠" : "已展开")
            #else
            Button { toggleNode(folderNodeId) } label: {
                Image(systemName: isClosed(folderNodeId) ? "chevron.right" : "chevron.down")
                    .font(.system(size: 9, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .frame(width: 14, height: 14)
            }
            .buttonStyle(.plain)
            Text(folder.label).font(Theme.font(12.5, weight: .semibold)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
            if showDevice {
                Text("· \(group.device.name)\(group.device.online ? "" : (group.device.wakeable ? " (休眠)" : " (离线)"))")
                    .font(Theme.font(11)).foregroundStyle(Theme.nexAgentMuted).opacity(0.8).lineLimit(1)
            }
            if query.isEmpty && isClosed(folderNodeId) {
                Text("\(folder.sessions.count)").font(Theme.font(10.5)).monospacedDigit()
                    .foregroundStyle(Theme.nexAgentMuted)
                    .padding(.horizontal, 6).padding(.vertical, 1)
                    .background(Theme.nexAgentInk.opacity(0.06), in: Capsule())
                    .lineLimit(1)
            }
            Spacer()
            #endif
            if !archivedMode && !folder.scratch && !folder.cwd.isEmpty {
                #if os(macOS)
                Button { onNew(group.device.id, folder.cwd) } label: {
                    Image(systemName: "plus").font(.system(size: 11.5)).frame(width: 22, height: 22)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain).foregroundStyle(Theme.nexAgentMuted)
                .opacity(isHovered ? 1 : 0)
                .allowsHitTesting(isHovered)
                .help("新建会话")
                .accessibilityLabel("在 \(folder.label) 中新建会话")
                #else
                Button { onNew(group.device.id, folder.cwd) } label: {
                    Image(systemName: "plus").font(.body.weight(.medium)).frame(width: 44, height: 44)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain).foregroundStyle(Theme.nexAgentMuted)
                .help("新建会话")
                .accessibilityLabel("在 \(folder.label) 中新建会话")
                #endif
            }
            if !archivedMode && !folder.scratch {
                Menu {
                    Button {
                        hideProject(folder, of: group, hidden: true)
                    } label: {
                        Label("隐藏项目", systemImage: "eye.slash")
                    }
                } label: {
                    #if os(iOS)
                    Image(systemName: "ellipsis").font(.body.weight(.medium))
                        .frame(width: 44, height: 44)
                        .contentShape(Rectangle())
                    #else
                    Image(systemName: "ellipsis").font(.system(size: 12.5))
                        .frame(width: 26, height: 26)
                        .contentShape(Rectangle())
                    #endif
                }
                #if os(macOS)
                .menuStyle(.borderlessButton)
                .menuIndicator(.hidden)
                .fixedSize()
                #endif
                .foregroundStyle(Theme.nexAgentMuted)
                .accessibilityLabel("\(folder.label) 的项目操作")
                .help("项目操作")
            }
        }
        .padding(.horizontal, 4).padding(.top, 6).padding(.bottom, 2)
        .contentShape(Rectangle())
    }

    @ViewBuilder
    private func sessionTreeRow(
        _ session: CliSession,
        team: TeamActivity?,
        deviceId: String,
        rows: [TreeEntry],
        folderNodeId: String,
        parent: CliSessionKey?,
        asked: Int,
        depth: Int,
        childCount: Int,
        guides: [Int],
        historyStyle: Bool,
        childWaiting: Bool = false
    ) -> some View {
        #if os(iOS)
        let inCard = true
        #else
        let inCard = false
        #endif
        let isRemoteHosted = session.deviceId != deviceId
        let remoteDevice = isRemoteHosted ? remoteDeviceLabel(for: session) : nil
        let hasRemoteSibling = parent != nil && rows.contains { entry in
            guard case .session(let candidate, _, _, _, let history, let rowParent) = entry,
                  !history, rowParent == parent else { return false }
            return candidate.deviceId != deviceId
        }
        let rowView = row(session, asked: asked, context: nil, remoteDeviceName: remoteDevice, snippet: contentHits[session.key], depth: depth, hasChildren: childCount > 0, childCount: childCount, guides: guides, historyStyle: historyStyle, teamSummary: team, childWaiting: childWaiting, inFolderCard: inCard, section: "folder:\(folderNodeId)")
        let movable = query.isEmpty && !archivedMode && !historyStyle && !CliLaunches.isLaunchKey(session.key) && !isRemoteHosted && !hasRemoteSibling
        if movable {
            let dropHere = sessionDropTarget?.key == session.key
            let dropAfter = sessionDropTarget?.after == true
            let canAcceptSibling: (DropInfo) -> Bool = { info in
                guard draggingProject == nil, let drag = draggingSession else { return false }
                return drag.canDrop(
                    onto: session.key,
                    deviceId: deviceId,
                    folderNodeId: folderNodeId,
                    parent: parent,
                    hasReorderItem: info.hasItemsConforming(to: [.nexSessionReorder])
                )
            }
            SessionRowDropContainer(
                targetKey: session.key,
                defaultHeight: depth == 0 ? 56 : 48,
                canAccept: canAcceptSibling,
                dropTarget: $sessionDropTarget,
                draggingSession: $draggingSession,
                onDropData: { data, expected, after in
                    guard let verified = CliSessionReorderDrag.verifiedDrop(
                        data: data,
                        active: expected,
                        targetKey: session.key,
                        deviceId: deviceId,
                        folderNodeId: folderNodeId,
                        parent: parent
                    ) else { return }
                    // Scan the folder once on drop, never once per rendered row.
                    let siblings = rows.compactMap { candidate -> CliSession? in
                        guard case .session(let row, _, _, _, let history, let rowParent) = candidate,
                              !history, rowParent == parent, row.deviceId == deviceId, !CliLaunches.isLaunchKey(row.key) else { return nil }
                        return row
                    }
                    guard siblings.contains(where: { $0.key == verified.key }) else { return }
                    moveSession(siblings: siblings, moving: verified.key, target: session.key, after: after)
                }
            ) {
                rowView
                    .opacity(draggingSession?.key == session.key && sessionDropTarget != nil ? 0.45 : 1)
                    .overlay(alignment: dropAfter ? .bottom : .top) {
                        if dropHere {
                            Rectangle().fill(Theme.nexAgentAccent).frame(height: 2).padding(.horizontal, 4)
                        }
                    }
                    .onDrag {
                        let drag = CliSessionReorderDrag(
                            deviceId: deviceId,
                            folderNodeId: folderNodeId,
                            parent: parent,
                            key: session.key
                        )
                        draggingProject = nil
                        draggingSession = drag
                        let provider = NSItemProvider()
                        let encoded = try? JSONEncoder().encode(drag)
                        provider.registerDataRepresentation(for: .nexSessionReorder, visibility: .ownProcess) { completion in
                            completion(encoded, nil)
                            return nil
                        }
                        return provider
                    } preview: {
                        Text(model.displayTitle(for: session))
                            .font(Theme.font(12, weight: .medium))
                            .lineLimit(1)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 5)
                            .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 8))
                    }
            }
        } else {
            rowView
        }
    }

    private func beginRename(_ session: CliSession) {
        guard !archivedMode, !CliLaunches.isLaunchKey(session.key), !hasModalOpen else { return }
        let frozen = model.workbenchMeta[session.key]
        renameText = model.displayTitle(for: session)
        renaming = (session, frozen?.id, frozen?.version)
    }

    @ViewBuilder
    private func sessionMenuItems(for session: CliSession, section: String) -> some View {
        let forkCheck = canFork(session)
        let isWorker = model.isTeamWorker(session)
        let dev = model.device(session.deviceId)
        let manageBlocked = dev.map { !$0.online || !($0.cliAgents?.features.contains("sessionManage") ?? false) } ?? !session.online
        let legacyHiddenOnly = session.hidden && !session.archived && model.workbenchMeta[session.key]?.archived != true

        if !CliLaunches.isLaunchKey(session.key) {
            Button {
                #if os(macOS)
                let target = PeekAnchor(key: session.key, section: section)
                Task { @MainActor in
                    try? await Task.sleep(for: .milliseconds(40))
                    peekAnchor = target
                }
                #else
                peekSheetTarget = AgentPeekTarget(key: session.key)
                #endif
            } label: { Label("速览", systemImage: "eye") }

            #if os(macOS)
            if !archivedMode, let pinSession {
                Button {
                    pinSession(session.key)
                } label: { Label("在右侧打开", systemImage: "pin") }
                .disabled(session.key == selected)
            }
            #endif

            Divider()
        }

        if archivedMode {
            Button {
                Task {
                    actionBusy = true; defer { actionBusy = false }
                    do { try await model.archiveWorkbenchSession(session, archived: false); archivedMode = false }
                    catch { actionError = CliErrorText.text(for: error) }
                }
            } label: { Label("恢复会话", systemImage: "arrow.uturn.backward") }
            .disabled(manageBlocked && !legacyHiddenOnly)

            Divider()

            Button(role: .destructive) {
                let frozen = model.workbenchMeta[session.key]
                confirmingDelete = (session, frozen?.id, frozen?.version)
            } label: { Label("删除会话", systemImage: "trash") }
            .disabled(manageBlocked)
        } else {
            if !CliLaunches.isLaunchKey(session.key), let dispatch = model.attention(for: session.key)?.dispatch {
                Button(role: .destructive) {
                    confirmingCancelDispatch = dispatch
                } label: {
                    Label("取消派活", systemImage: "xmark.circle")
                }
                .disabled(actionBusy)

                Divider()
            }

            Button {
                beginRename(session)
            } label: { Label("重命名", systemImage: "pencil") }

            if !isWorker {
                Button {
                    let reqId = pendingForkRequestId[session.key] ?? UUID().uuidString
                    pendingForkRequestId[session.key] = reqId
                    let originSelected = model.selectedKey
                    let forkTitle = model.displayTitle(for: session) + "（fork）"
                    closedNodes.remove("branch:\(session.key)")
                    pendingFork = (session.key, forkTitle)
                    Task {
                        actionBusy = true; defer { actionBusy = false; pendingFork = nil }
                        do {
                            let key = try await model.forkWorkbenchSession(session, title: forkTitle, kind: .fork, requestId: reqId)
                            pendingForkRequestId[session.key] = nil
                            if model.selectedKey == originSelected && model.displaySessions.contains(where: { $0.key == key }) {
                                onSelect(key)
                            }
                        } catch {
                            if let status = CoreError.wrap(error).status, (400..<500).contains(status) {
                                pendingForkRequestId[session.key] = nil
                            }
                            actionError = CliErrorText.text(for: error)
                        }
                    }
                } label: { Label(forkCheck.allowed ? "创建分支" : (forkCheck.reason ?? "暂不支持分支"), systemImage: "arrow.triangle.branch") }
                .disabled(!forkCheck.allowed || actionBusy)
            }

            Button {
                confirmingArchive = session
            } label: { Label("归档会话", systemImage: "archivebox") }
            .disabled(manageBlocked)

            Divider()

            Button(role: .destructive) {
                let frozen = model.workbenchMeta[session.key]
                confirmingDelete = (session, frozen?.id, frozen?.version)
            } label: { Label("删除会话", systemImage: "trash") }
            .disabled(manageBlocked)
        }

        Divider()

        Button {
            showingID = session
        } label: { Label("查看会话 ID", systemImage: "number") }
    }

    #if os(iOS)
    private func phoneOutline(
        _ outline: [CliSessionOutline], sessions: [CliSessionKey: CliSession],
        pending: [CliSessionKey: Int], active: Bool, filtered: Bool = false, showDevice: Bool = false
    ) -> some View {
        ForEach(outline) { node in
            if let session = sessions[node.id] {
                let binding = model.teamIndex.workerBySession[node.id]
                let summary = teamActivity(node.id, sessions: sessions, pending: pending)
                let projectPart: String? = CliSessions.projectLabel(session)
                let devicePart = showDevice ? model.device(session.deviceId).map { $0.online ? $0.name : "\($0.name) · \($0.wakeable ? "休眠" : "离线")" } : nil
                let joined = [projectPart, devicePart].compactMap { $0 }.joined(separator: " · ")
                let context = node.depth == 0 && binding == nil && !joined.isEmpty ? joined : nil
                let remoteDevice: String? = {
                    if node.depth > 0 {
                        if let parentKey = directoryParent(session), let parentSession = sessions[parentKey], parentSession.deviceId != session.deviceId {
                            return remoteDeviceLabel(for: session)
                        }
                        return nil
                    }
                    let remoteFromLead = binding?.run.leadDeviceId != nil && binding?.run.leadDeviceId != session.deviceId
                    return (binding != nil && (showDevice || (active && remoteFromLead))) ? remoteDeviceLabel(for: session) : nil
                }()
                row(session, asked: pending[node.id] ?? 0, context: context, remoteDeviceName: remoteDevice, snippet: contentHits[node.id],
                    depth: node.depth, hasChildren: node.childCount > 0, childCount: node.childCount,
                    guides: node.guides, historyStyle: binding?.isActiveRun == false,
                    activeSection: active, forceOpen: filtered, teamSummary: summary, section: active ? "active" : "flat")
            }
        }
    }

    /// Draw every segment in the same row-sized coordinate space. A SwiftUI
    /// overlay containing multiple guides can otherwise center each thin line.
    private struct PhoneBranchLines: View {
        let depth: Int
        let guides: [Int]
        let gap: CGFloat
        let highlight: Bool
        let compact: Bool

        func indent(_ level: Int) -> CGFloat {
            guard level > 0 else { return 0 }
            let first: CGFloat = compact ? 22 : 38
            let step: CGFloat = compact ? 14 : 26
            return first + (level > 1 ? step : 0) + CGFloat(min(max(level - 2, 0), 2)) * 11
        }

        var body: some View {
            Canvas { context, size in
                for level in guides {
                    let x = indent(level) - 11
                    var rail = Path()
                    rail.move(to: CGPoint(x: x, y: level == depth ? gap + 13 : 0))
                    rail.addLine(to: CGPoint(x: x, y: size.height))
                    context.stroke(rail, with: .color(Theme.muted.opacity(0.43)), lineWidth: 1.25)
                }
                let x = indent(depth) - 11
                var joint = Path()
                joint.move(to: CGPoint(x: x, y: 0))
                joint.addLine(to: CGPoint(x: x, y: gap + 13))
                joint.addQuadCurve(to: CGPoint(x: x + 6, y: gap + 19), control: CGPoint(x: x, y: gap + 19))
                joint.addLine(to: CGPoint(x: x + 9, y: gap + 19))
                context.stroke(joint, with: .color(highlight ? Theme.nexAgentWarn : Theme.muted.opacity(0.43)), lineWidth: 1.25)
            }
            .padding(.top, -gap)
            .allowsHitTesting(false)
            .accessibilityHidden(true)
        }
    }

    private struct PhoneStatus {
        let text: String
        let color: Color
        var marked = true
    }

    private func phoneStatus(
        badge: CliAttentionBadge?, tone: CliTone, worker: CliTeamWorkerStatus?, waitingLabel: String,
        team: TeamActivity?
    ) -> PhoneStatus {
        switch badge {
        case .tag(let text, let emphasis):
            let color: Color = switch emphasis {
            case .danger: Theme.danger
            case .warn, .done: Theme.nexAgentWarn // A question still expects a reply.
            case .bot: Theme.ink
            case .muted: Theme.muted
            }
            return PhoneStatus(text: text, color: color)
        case .doneDot: return PhoneStatus(text: "有新结果", color: Theme.success)
        case nil: break
        }
        if tone == .waiting { return PhoneStatus(text: waitingLabel, color: Theme.nexAgentWarn) }
        if worker == .failed { return PhoneStatus(text: "失败", color: Theme.danger) }
        if worker == .reported && tone == .idle { return PhoneStatus(text: "已汇报", color: Theme.success) }
        if let team {
            if team.waiting > 0 {
                let activity = team.paused ? " · 已暂停" : (team.working > 0 ? " · \(team.working) 工作中" : "")
                return PhoneStatus(text: "\(team.waiting) 待处理" + activity, color: Theme.nexAgentWarn)
            }
            if team.paused { return PhoneStatus(text: "协作已暂停", color: Theme.nexAgentWarn) }
            if team.working > 0 { return PhoneStatus(text: "\(team.working) 个 Agent 协作中", color: Theme.ink) }
        }
        if tone == .running || (tone == .idle && worker?.isWorking == true) {
            return PhoneStatus(text: worker == nil ? "运行中" : "工作中", color: Theme.ink)
        }
        return PhoneStatus(text: tone == .offline ? "电脑离线" : tone == .stopped ? "已停止" : "空闲",
                           color: Theme.muted, marked: false)
    }

    private func phoneAccount(_ session: CliSession) -> String? {
        guard let accounts = model.device(session.deviceId)?.accounts,
              accounts.lazy.filter({ $0.engine == session.engine }).prefix(2).count == 2,
              let account = resolveCliAccount(accounts, engine: session.engine,
                                             preferredId: model.workbenchMeta[session.key]?.activeAccountId ?? session.accountId),
              !account.isDefault else { return nil }
        return account.name
    }

    private struct PhoneSessionLabel: View {
        struct Identity: Hashable {
            let owner: ObjectIdentifier
            let key: CliSessionKey
            let account: String?
        }

        let model: CliAgentsModel
        let session: CliSession
        let title: String
        let status: PhoneStatus
        let workerName: String?
        let tone: CliTone
        let metadata: String
        let snippet: String?
        let asked: Int
        let history: Bool
        let depth: Int
        let selected: Bool
        let hasChildren: Bool
        private struct SnapshotItemStamp {
            let id: String
            let kind: CliItemKind
            let replyPhase: String?
            let queued: Bool
            let queuedByUser: Bool?
            let hasImages: Bool
            let sample: String
        }

        private struct SnapshotStamp {
            let view: String?
            let title: String
            let statusText: String
            let inspected: [SnapshotItemStamp]
            let foundMatch: Bool
            let tailCount: Int
        }

        /// Non-observable so recording an unchanged snapshot stamp never invalidates the row.
        @MainActor private final class SnapshotCache {
            var stamp: SnapshotStamp?
        }

        @Environment(\.dynamicTypeSize) private var typeSize
        @ScaledMetric(relativeTo: .body) private var iconSize: CGFloat = 34
        @State private var recent: String?
        @State private var snapshotCache = SnapshotCache()

        // Exclude pasted blocks, media tickets and possible credentials before cleaning Markdown.
        private static let privateText = try! NSRegularExpression(
            pattern: #"(?i)\x60{3}|<[^>]+>|://|/api/|[?&]\w+=|[A-Za-z0-9_+/=-]{28,}|(?:authorization|bearer|cookie|password|passwd|secret|token|api[_ -]?key|private[_ -]?key)\b|密码|口令|令牌|密钥|验证码|私钥|凭据|凭证"#)

        private func preview(_ raw: String?) -> String? {
            guard let raw else { return nil }
            let sample = String(raw.prefix(360)).trimmingCharacters(in: .whitespacesAndNewlines)
            guard !sample.isEmpty, !sample.hasPrefix("[NexAgent"), !sample.hasPrefix("<"),
                  !sample.hasPrefix("$ "), !sample.hasPrefix("{"),
                  Self.privateText.firstMatch(in: sample, range: NSRange(sample.startIndex..., in: sample)) == nil,
                  !CliTranscript.isInterruptRecord(sample), !CliTranscript.isCommandRecord(sample) else { return nil }
            let text = AgentTimelineBuilder.cleanPreview(sample, maxChars: 96)
            return text.isEmpty || text == title || text == status.text ? nil : text
        }

        // Sample only on appearance or directory changes. Reading the observable transcript
        // dictionary in body would subscribe every visible row to every streaming delta.
        private func readSnapshot() {
            guard let snapshot = model.transcripts[session.key], !snapshot.items.isEmpty else {
                snapshotCache.stamp = nil
                if recent != nil { recent = nil }
                return
            }
            let tail = snapshot.items.suffix(16)
            if let sampled = snapshotCache.stamp,
               sampled.view == snapshot.view,
               sampled.title == title,
               sampled.statusText == status.text,
               sampled.foundMatch ? tail.count >= sampled.inspected.count : tail.count == sampled.tailCount {
                var matched = true
                for (item, stamp) in zip(tail.reversed(), sampled.inspected) {
                    let checkText = item.kind == .assistant || item.kind == .user
                    if item.id != stamp.id
                        || item.kind != stamp.kind
                        || item.replyPhase != stamp.replyPhase
                        || item.queued != stamp.queued
                        || item.queuedByUser != stamp.queuedByUser
                        || item.images.isEmpty == stamp.hasImages
                        || (checkText && item.text.prefix(360) != stamp.sample[...]) {
                        matched = false
                        break
                    }
                }
                if matched { return }
            }
            var inspected: [SnapshotItemStamp] = []
            var next: String?
            var foundMatch = false
            for item in tail.reversed() {
                let isMessage = item.kind == .assistant || item.kind == .user
                inspected.append(SnapshotItemStamp(
                    id: item.id,
                    kind: item.kind,
                    replyPhase: item.replyPhase,
                    queued: item.queued,
                    queuedByUser: item.queuedByUser,
                    hasImages: !item.images.isEmpty,
                    sample: isMessage ? String(item.text.prefix(360)) : ""
                ))
                switch item.kind {
                case .assistant:
                    guard item.replyPhase == "final" || (item.replyPhase == nil && snapshot.view == "conversation") else { continue }
                case .user:
                    guard !item.queued || item.queuedByUser == true else { continue }
                    if item.text.isEmpty && !item.images.isEmpty {
                        next = "图片消息"
                        foundMatch = true
                    }
                default: continue
                }
                if foundMatch { break }
                if let line = preview(item.text) {
                    next = line
                    foundMatch = true
                    break
                }
            }
            snapshotCache.stamp = SnapshotStamp(
                view: snapshot.view,
                title: title,
                statusText: status.text,
                inspected: inspected,
                foundMatch: foundMatch,
                tailCount: tail.count
            )
            if recent != next { recent = next }
        }

        private var detail: String? {
            if let snippet, !snippet.isEmpty {
                let sample = String(snippet.prefix(360))
                return Self.privateText.firstMatch(in: sample, range: NSRange(sample.startIndex..., in: sample)) == nil
                    ? sample : "正文匹配"
            }
            if asked > 0, let request = model.requests.pending(session.key, now: model.now).last?.view {
                switch request.kind {
                case .question: return preview(request.questions?.first?.question) ?? preview(request.summary) ?? "等待回答"
                case .permission: return "请求操作权限"
                case .secretFill, .secretReveal: return "需要安全确认"
                }
            }
            let dispatch = model.attention(for: session.key)?.dispatch
            if dispatch?.status == .needsUser, let question = preview(dispatch?.question) { return question }
            if tone == .waiting, let reason = preview(session.waitingFor) { return reason }
            if let recent, recent != title { return recent }
            if let task = preview(dispatch?.title) { return task }
            return metadata.isEmpty ? preview(session.model) : nil
        }

        private var avatar: some View {
            AgentEngineIcon(engine: session.engine, tone: tone, size: depth > 0 ? min(iconSize * 0.62, 28) : min(iconSize, 36), showStatusDot: false)
                .overlay(alignment: .bottomTrailing) {
                    if status.marked {
                        Circle().fill(status.color).frame(width: depth > 0 ? 8 : 10, height: depth > 0 ? 8 : 10)
                            .overlay(Circle().stroke(selected ? Theme.nexAgentSelected : Theme.canvas, lineWidth: 2))
                            .offset(x: 2, y: 2)
                    }
                }
                .accessibilityHidden(true)
        }

        private func previewLine(_ text: String) -> some View {
            Text(verbatim: text).font(.subheadline).foregroundStyle(Theme.muted)
                .lineLimit(typeSize.isAccessibilitySize || snippet != nil ? 2 : 1)
        }

        var body: some View {
            let large = typeSize >= .xxLarge
            let top = large ? AnyLayout(VStackLayout(alignment: .leading, spacing: 3))
                            : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: 6))
            let time = CliBoard.relativeTime(session.lastActivityAt, now: model.now)
            let line = detail
            let child = depth > 0
            let inline = metadata.isEmpty && snippet == nil && !large
            HStack(alignment: .top, spacing: child ? 8 : 11) {
                avatar.padding(.top, child ? 1 : 3)
                VStack(alignment: .leading, spacing: 4) {
                    top {
                        Text(title).font(child ? .subheadline.weight(.medium) : .callout.weight(.semibold))
                            .foregroundStyle(history ? Theme.muted : Theme.ink)
                            .lineLimit(large ? 3 : child ? 2 : 1)
                            .frame(minWidth: large ? 0 : 60, maxWidth: .infinity, alignment: .leading)
                        if !child && !time.isEmpty {
                            Text(time).font(.caption).monospacedDigit().foregroundStyle(Theme.muted)
                                .lineLimit(1).minimumScaleFactor(0.85)
                        }
                    }
                    let showStatus = tone != .idle || status.marked || (line == nil && metadata.isEmpty)
                    let showMeta = !metadata.isEmpty
                    top {
                        if showStatus {
                            Text(status.text).font(.footnote.weight(.medium)).foregroundStyle(status.color)
                                .lineLimit(large ? 2 : 1).layoutPriority(1)
                        }
                        if showStatus && showMeta && !large {
                            Text("·").font(.footnote).foregroundStyle(Theme.muted)
                        }
                        if showMeta {
                            Text(metadata).font(.footnote).foregroundStyle(Theme.muted)
                                .lineLimit(large ? 2 : 1)
                        } else if inline, let line {
                            previewLine(line)
                        }
                    }
                    .padding(.trailing, hasChildren && (inline || line == nil) ? 48 : 0)
                    if !inline, let line, !child || tone == .waiting || snippet != nil || large {
                        previewLine(line)
                            .padding(.trailing, hasChildren ? 48 : 0)
                    }
                }
            }
            .multilineTextAlignment(.leading)
            .padding(.leading, child ? 4 : 10).padding(.vertical, child ? 7 : 11)
            .frame(maxWidth: .infinity, minHeight: child ? 48 : 64, alignment: .leading)
            .contentShape(Rectangle())
            .accessibilityElement(children: .ignore)
            .accessibilityLabel((workerName != nil ? "委派，" : child ? "第\(depth + 1)级，" : "")
                                + "\(title)，\(workerName ?? agentName(session.engine))，\(status.text)")
            .accessibilityValue([metadata, time, line ?? ""].filter { !$0.isEmpty }.joined(separator: "，"))
            .privacySensitive()
            .onAppear(perform: readSnapshot)
            .onChange(of: session.lastActivityAt) { _, _ in readSnapshot() }
            .onChange(of: status.text) { _, _ in readSnapshot() }
        }
    }

    #endif
    #if os(macOS)
    private static let macPrivateSummaryRegex = try! NSRegularExpression(
        pattern: #"(?i)\x60{3}|<[^>]+>|://|/api/|[?&]\w+=|[A-Za-z0-9_+/=-]{28,}|(?:authorization|bearer|cookie|password|passwd|secret|token|api[_ -]?key|private[_ -]?key)\b|密码|口令|令牌|密钥|验证码|私钥|凭据|凭证"#
    )

    private struct MacBranchLines: View {
        let depth: Int
        let guides: [Int]
        let highlight: Bool

        func indent(_ level: Int) -> CGFloat {
            guard level > 0 else { return 0 }
            return 31 + (level > 1 ? 23 : 0) + CGFloat(min(max(level - 2, 0), 2)) * 10
        }

        var body: some View {
            Canvas { context, size in
                for level in guides {
                    let x = indent(level) - 11
                    var rail = Path()
                    rail.move(to: CGPoint(x: x, y: level == depth ? 18 : 0))
                    rail.addLine(to: CGPoint(x: x, y: size.height))
                    context.stroke(rail, with: .color(Theme.nexAgentMuted.opacity(0.40)), lineWidth: 1.5)
                }
                let x = indent(depth) - 11
                var joint = Path()
                joint.move(to: CGPoint(x: x, y: 0))
                joint.addLine(to: CGPoint(x: x, y: 12))
                joint.addQuadCurve(to: CGPoint(x: x + 6, y: 18), control: CGPoint(x: x, y: 18))
                joint.addLine(to: CGPoint(x: x + 11, y: 18))
                context.stroke(joint, with: .color(highlight ? Theme.nexAgentWarn : Theme.nexAgentMuted.opacity(0.48)), lineWidth: 1.5)
            }
            .allowsHitTesting(false)
            .accessibilityHidden(true)
        }
    }

    private struct MacStatusInfo {
        let text: String
        let color: Color
        var dotOnly = false
    }

    private func macRootContext(for session: CliSession, showDevice: Bool) -> String? {
        let project = CliSessions.projectLabel(session)
        var parts: [String] = []
        if !project.isEmpty { parts.append(project) }
        if showDevice, let dev = model.device(session.deviceId) {
            parts.append(dev.online ? dev.name : "\(dev.name) · \(dev.wakeable ? "休眠" : "离线")")
        } else if !session.online {
            parts.append("离线")
        }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }

    private func macAccountBadgeName(for session: CliSession) -> String? {
        guard let devAccs = model.device(session.deviceId)?.accounts,
              devAccs.filter({ $0.engine == session.engine }).count > 1,
              let acc = resolveCliAccount(
                devAccs,
                engine: session.engine,
                preferredId: model.workbenchMeta(for: session.key)?.activeAccountId ?? session.accountId
              ),
              !acc.isDefault else { return nil }
        return acc.name
    }

    @ViewBuilder
    private func macOutline(
        _ outline: [CliSessionOutline],
        sessions: [CliSessionKey: CliSession],
        pending: [CliSessionKey: Int],
        showDevice: Bool,
        childWaiting: Set<CliSessionKey>
    ) -> some View {
        ForEach(outline) { node in
            // Give the lazy stack one child per node so it can count rows without building their labels.
            VStack(alignment: .leading, spacing: 0) {
                if let session = sessions[node.id] {
                    let binding = model.teamIndex.workerBySession[node.id]
                    let summary = teamActivity(node.id, sessions: sessions, pending: pending)
                    let context = node.depth == 0 && binding == nil ? macRootContext(for: session, showDevice: showDevice) : nil
                    let remoteDevice: String? = {
                        if node.depth > 0 {
                            if let parentKey = directoryParent(session), let parentSession = sessions[parentKey], parentSession.deviceId != session.deviceId {
                                return remoteDeviceLabel(for: session)
                            }
                            return nil
                        }
                        return (binding != nil && showDevice) ? remoteDeviceLabel(for: session) : nil
                    }()
                    let creatingChild = pendingFork?.parentKey == node.id
                    let effectiveChildCount = node.childCount + (creatingChild ? 1 : 0)
                    row(
                        session,
                        asked: pending[node.id] ?? 0,
                        context: context,
                        remoteDeviceName: remoteDevice,
                        snippet: contentHits[node.id],
                        depth: node.depth,
                        hasChildren: effectiveChildCount > 0,
                        childCount: effectiveChildCount,
                        guides: node.guides,
                        historyStyle: node.depth > 0 && binding?.isActiveRun == false,
                        teamSummary: summary,
                        childWaiting: childWaiting.contains(node.id),
                        section: "flat"
                    )
                    if let pf = pendingFork, pf.parentKey == node.id, !isClosed("branch:\(node.id)") {
                        let pfDepth = node.depth + 1
                        let hasFollowing = node.childCount > 0
                        let pfGuides = hasFollowing && pfDepth <= 4 ? node.guides + [pfDepth] : node.guides
                        macPendingForkRow(title: pf.title, depth: pfDepth, guides: pfGuides, hasFollowing: hasFollowing, inFolderCard: false)
                    }
                }
            }
        }
    }

    private func macPendingForkRow(
        title: String,
        depth: Int,
        guides: [Int],
        hasFollowing: Bool,
        inFolderCard: Bool
    ) -> some View {
        let lines = MacBranchLines(depth: depth, guides: guides, highlight: false)
        let indent = lines.indent(depth)
        let isGroupEnd = !hasFollowing && guides.isEmpty
        return HStack(spacing: 6) {
            ProgressView().controlSize(.mini)
                .frame(width: 24, height: 24)
            Text(title)
                .font(Theme.font(12.5))
                .foregroundStyle(Theme.nexAgentMuted)
                .lineLimit(1)
            Spacer()
        }
        .padding(.leading, indent)
        .padding(.trailing, 8)
        .padding(.vertical, 4)
        .frame(minHeight: 38)
        .background {
            let botR: CGFloat = (!inFolderCard && isGroupEnd) ? 10 : 0
            UnevenRoundedRectangle(
                topLeadingRadius: 0,
                bottomLeadingRadius: botR,
                bottomTrailingRadius: botR,
                topTrailingRadius: 0
            )
            .fill(Theme.nexAgentInk.opacity(0.025))
        }
        .overlay { lines }
    }
    #endif

    private func row(
        _ session: CliSession,
        asked: Int,
        context: String?,
        remoteDeviceName: String? = nil,
        snippet: String?,
        depth: Int,
        hasChildren: Bool,
        childCount: Int = 0,
        guides: [Int] = [],
        historyStyle: Bool = false,
        activeSection: Bool = false,
        forceOpen: Bool = false,
        teamSummary: TeamActivity? = nil,
        reserveDisclosure: Bool = true,
        childWaiting: Bool = false,
        inFolderCard: Bool = false,
        section: String = "list"
    ) -> some View {
        let bots = workspace?.state?.bots ?? []
        let binding = model.teamIndex.workerBySession[session.key]
        let baseTone = CliSessions.tone(session)
        let workerState = effectiveWorkerStatus(binding)
        let waiting = asked > 0 || baseTone == .waiting || workerState == .waiting
        #if os(macOS)
        let failedWorker = binding != nil && workerState == .failed
        let reportedWorker = binding != nil && workerState == .reported
        #endif
        let effectiveTone: CliTone = waiting ? .waiting
            : (baseTone == .running || (binding != nil && workerState == .starting && session.online)) ? .running
            : baseTone
        let waitingLabel = asked > 1 ? "等你处理 \(asked)" : "等你处理"
        let title = model.displayTitle(for: session)
        #if os(iOS)
        let attentionView = model.attention(for: session.key)
        let badge = attentionView.flatMap { CliAttention.badge(for: $0, asked: asked) }
        let branchNodeId = "branch:\(session.key)"
        let isSelected = selected == session.key
        let status = phoneStatus(badge: badge, tone: effectiveTone, worker: workerState,
                                 waitingLabel: waitingLabel, team: teamSummary)
        let workerName = binding?.worker.name
        let role = model.isTeamWorker(session) ? (binding?.worker.role ?? "协作") : nil
        let autoOpen = !query.isEmpty || forceOpen
        let folded = !autoOpen && isClosed(branchNodeId)
        let historyLabel = historyStyle && role != "历史" ? "历史" : nil
        let metadata = [historyLabel, workerName, role, remoteDeviceName, phoneAccount(session), context]
            .compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
        let highlight = depth > 0 && waiting
        let lines = PhoneBranchLines(depth: depth, guides: guides, gap: byTime ? WorkspaceDirectory.gap : 2,
                                     highlight: highlight, compact: typeSize.isAccessibilitySize)
        let indent = lines.indent(depth)
        let styled = Button {
            draggingSession = nil
            sessionDropTarget = nil
            onSelect(session.key)
        } label: {
            PhoneSessionLabel(
                model: model, session: session, title: title, status: status, workerName: workerName, tone: effectiveTone,
                metadata: metadata, snippet: query.isEmpty ? nil : snippet, asked: asked,
                history: historyStyle, depth: depth, selected: isSelected, hasChildren: hasChildren
            )
            .id(PhoneSessionLabel.Identity(owner: ObjectIdentifier(model), key: session.key,
                                           account: model.workbenchMeta[session.key]?.activeAccountId ?? session.accountId))
        }
        .chatPress(.row)
        .accessibilityAddTraits(isSelected ? .isSelected : [])
        .padding(.trailing, 12)
        .padding(.leading, indent)
        .overlay(alignment: .bottomTrailing) {
            if hasChildren {
                Button { toggleNode(branchNodeId) } label: {
                    HStack(spacing: 3) {
                        Text("\(childCount)").monospacedDigit()
                        Image(systemName: folded ? "chevron.right" : "chevron.down").font(.caption2.bold())
                    }
                    .font(.caption.weight(.semibold)).foregroundStyle(Theme.ink)
                    .padding(.horizontal, 7).padding(.vertical, 3)
                    .background(Theme.ink.opacity(0.055), in: Capsule())
                    .padding(.trailing, 12).padding(.bottom, 8)
                    .frame(minWidth: 44, minHeight: 36, alignment: .bottomTrailing)
                    .contentShape(Rectangle())
                }
                .chatPress(.icon).disabled(autoOpen)
                .accessibilityLabel(autoOpen ? "\(childCount) 个子会话已展开" : folded ? "展开 \(childCount) 个子会话" : "收起 \(childCount) 个子会话")
            }
        }
        .background {
            if hasChildren || depth > 0 {
                let start: CGFloat = depth == 0 ? 16 : 0
                let end: CGFloat = guides.isEmpty && (!hasChildren || folded) ? 16 : 0
                UnevenRoundedRectangle(topLeadingRadius: start, bottomLeadingRadius: end,
                                       bottomTrailingRadius: end, topTrailingRadius: start)
                    .fill(Theme.ink.opacity(depth > 0 ? 0.029 : 0.046))
                    .padding(.top, depth > 0 ? -lines.gap : 0)
            }
            if isSelected || highlight {
                RoundedRectangle(cornerRadius: 11, style: .continuous)
                    .fill(isSelected ? Theme.nexAgentSelected : Theme.nexAgentWarn.opacity(0.09))
                    .padding(.leading, max(0, indent - 5))
                    .padding(.trailing, 6)
            }
        }
        .overlay { if depth > 0 { lines } }
        #else
        let branchNodeId = "branch:\(session.key)"
        let isSelected = selected == session.key
        let autoOpen = !query.isEmpty || forceOpen
        let folded = !autoOpen && isClosed(branchNodeId)
        let isWorker = model.isTeamWorker(session)
        let role = binding?.worker.role ?? (isWorker ? "协作" : "")
        let rowAnchor = PeekAnchor(key: session.key, section: section)
        let accountName = macAccountBadgeName(for: session)
        let styled = MacSessionRowBody(
            model: model,
            session: session,
            asked: asked,
            effectiveTone: effectiveTone,
            workerState: workerState,
            waiting: waiting,
            waitingLabel: waitingLabel,
            failedWorker: failedWorker,
            reportedWorker: reportedWorker,
            title: title,
            isWorker: isWorker,
            role: role,
            workerSummary: binding?.worker.summary,
            accountName: accountName,
            context: context,
            remoteDeviceName: remoteDeviceName,
            snippet: snippet,
            depth: depth,
            hasChildren: hasChildren,
            childCount: childCount,
            folded: folded,
            autoOpen: autoOpen,
            guides: guides,
            historyStyle: historyStyle,
            teamSummary: teamSummary,
            childWaiting: childWaiting,
            inFolderCard: inFolderCard,
            byTime: byTime,
            isSelected: isSelected,
            isArchived: model.isArchived(session),
            isLaunch: CliLaunches.isLaunchKey(session.key),
            rowAnchor: rowAnchor,
            focusedListTarget: $focusedListTarget,
            onToggleBranch: { toggleNode(branchNodeId) },
            onSelectRow: {
                draggingSession = nil
                sessionDropTarget = nil
                if !CliLaunches.isLaunchKey(session.key) {
                    focusedListTarget = .row(rowAnchor)
                }
                onSelect(session.key)
            },
            onRenameRow: { beginRename(session) },
            menuItems: { sessionMenuItems(for: session, section: section) }
        )
        #endif

        return applyRowInteractions(styled, session: session, bots: bots, section: section)
    }

    #if os(macOS)
    /// Per-row macOS view isolating `model.attention(for:)` observation so single-row attention updates do not invalidate `AgentSessionList.body`.
    private struct MacSessionRowBody<MenuContent: View>: View {
        let model: CliAgentsModel
        let session: CliSession
        let asked: Int
        let effectiveTone: CliTone
        let workerState: CliTeamWorkerStatus?
        let waiting: Bool
        let waitingLabel: String
        let failedWorker: Bool
        let reportedWorker: Bool
        let title: String
        let isWorker: Bool
        let role: String
        let workerSummary: String?
        let accountName: String?
        let context: String?
        let remoteDeviceName: String?
        let snippet: String?
        let depth: Int
        let hasChildren: Bool
        let childCount: Int
        let folded: Bool
        let autoOpen: Bool
        let guides: [Int]
        let historyStyle: Bool
        let teamSummary: TeamActivity?
        let childWaiting: Bool
        let inFolderCard: Bool
        let byTime: Bool
        let isSelected: Bool
        let isArchived: Bool
        let isLaunch: Bool
        let rowAnchor: PeekAnchor
        var focusedListTarget: FocusState<ListFocusTarget?>.Binding
        let onToggleBranch: () -> Void
        let onSelectRow: () -> Void
        let onRenameRow: () -> Void
        @ViewBuilder let menuItems: () -> MenuContent

        private func safeSummary(_ raw: String?) -> String? {
            guard let raw else { return nil }
            let sample = String(raw.prefix(360)).trimmingCharacters(in: .whitespacesAndNewlines)
            guard !sample.isEmpty, !sample.hasPrefix("[NexAgent"), !sample.hasPrefix("<"),
                  !sample.hasPrefix("$ "), !sample.hasPrefix("{"), !sample.hasPrefix("["),
                  AgentSessionList.macPrivateSummaryRegex.firstMatch(in: sample, range: NSRange(sample.startIndex..., in: sample)) == nil else { return nil }
            let text = AgentTimelineBuilder.cleanPreview(sample, maxChars: 96)
            return text.isEmpty || text == title ? nil : text
        }

        private func statusInfo(badge: CliAttentionBadge?, hasProgress: Bool) -> MacStatusInfo? {
            switch badge {
            case .tag(let text, let emphasis):
                if effectiveTone == .waiting && emphasis != .danger && emphasis != .warn { break }
                let color: Color = switch emphasis {
                case .danger: Theme.danger
                case .warn: Theme.nexAgentWarn
                case .done: Theme.attentionDone
                case .bot: Theme.nexAgentInk
                case .muted: Theme.nexAgentMuted
                }
                return MacStatusInfo(text: text, color: color)
            case .doneDot:
                if effectiveTone == .waiting || workerState == .failed { break }
                return MacStatusInfo(text: "有新结果", color: Theme.attentionDone, dotOnly: true)
            case nil:
                break
            }
            if effectiveTone == .waiting { return MacStatusInfo(text: waitingLabel, color: Theme.nexAgentWarn) }
            if workerState == .failed { return MacStatusInfo(text: "失败", color: Theme.danger) }
            if workerState == .reported { return MacStatusInfo(text: "已汇报", color: Theme.success) }
            if effectiveTone == .running && !hasProgress {
                return MacStatusInfo(text: workerState == nil ? "运行中" : "工作中", color: Theme.success)
            }
            if effectiveTone == .offline { return MacStatusInfo(text: "电脑离线", color: Theme.nexAgentMuted) }
            return nil
        }

        @ViewBuilder
        private func statusView(_ info: MacStatusInfo?) -> some View {
            if let info {
                if info.dotOnly {
                    AgentResultDot()
                } else {
                    Text(info.text)
                        .font(Theme.font(11.5, weight: .semibold))
                        .foregroundStyle(info.color)
                        .lineLimit(1)
                        .fixedSize()
                }
            }
        }

        @ViewBuilder
        private var iconButton: some View {
            let iconSize: CGFloat = depth == 0 ? 24 : 20
            let buttonSize: CGFloat = depth == 0 ? 30 : 24
            let radius: CGFloat = depth == 0 ? 8 : 7
            let halo = isSelected ? Theme.nexAgentSelected : (inFolderCard && depth == 0 ? Theme.nexAgentSurface : Theme.nexAgentNav)
            if isLaunch {
                AgentEngineIcon(engine: session.engine, tone: effectiveTone, size: iconSize, failed: failedWorker, reported: reportedWorker, dotHalo: halo)
                    .frame(width: buttonSize, height: buttonSize)
            } else {
                MacHoverScope { iconHovered in
                    Menu {
                        menuItems()
                    } label: {
                        AgentEngineIcon(engine: session.engine, tone: effectiveTone, size: iconSize, failed: failedWorker, reported: reportedWorker, dotHalo: halo)
                            .scaleEffect(iconHovered ? 1.05 : 1)
                            .shadow(color: iconHovered ? Color.black.opacity(0.12) : .clear, radius: 3, y: 1)
                            .frame(width: buttonSize, height: buttonSize)
                            .background(
                                iconHovered ? Theme.nexAgentInk.opacity(0.09) : Color.clear,
                                in: RoundedRectangle(cornerRadius: radius, style: .continuous)
                            )
                            .contentShape(RoundedRectangle(cornerRadius: radius, style: .continuous))
                    }
                    .menuStyle(.button)
                    .buttonStyle(.plain)
                    .menuIndicator(.hidden)
                    .fixedSize()
                    .animation(.easeOut(duration: 0.12), value: iconHovered)
                    .help("会话操作 · \(agentName(session.engine))")
                    .accessibilityLabel("\(title) 的操作")
                }
            }
        }

        private func expandPill(waiting: Bool) -> some View {
            MacHoverScope { pillHovered in
                Button(action: onToggleBranch) {
                    HStack(spacing: 2) {
                        Text("\(childCount)").monospacedDigit()
                        Image(systemName: folded ? "chevron.right" : "chevron.down")
                            .font(.system(size: 9, weight: .semibold))
                    }
                    .font(Theme.font(11.5, weight: .semibold))
                    .foregroundStyle(waiting ? Theme.nexAgentWarn : Theme.nexAgentInk)
                    .padding(.horizontal, 6).padding(.vertical, 1.5)
                    .background(
                        waiting
                            ? Theme.nexAgentWarn.opacity(pillHovered ? 0.20 : 0.13)
                            : Theme.nexAgentInk.opacity(pillHovered ? 0.12 : 0.065),
                        in: Capsule()
                    )
                    .frame(minWidth: 28, minHeight: 18)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .disabled(autoOpen)
                .help((autoOpen ? "搜索时自动展开" : folded ? "展开 \(childCount) 个子会话" : "收起 \(childCount) 个子会话") + (waiting ? "，有待处理" : ""))
                .accessibilityLabel((autoOpen ? "\(childCount) 个子会话已展开" : folded ? "展开 \(childCount) 个子会话" : "收起 \(childCount) 个子会话") + (waiting ? "，有待处理" : ""))
            }
        }

        @ViewBuilder
        private func rowCopy(
            isError: Bool,
            subline: String?,
            detail: String?,
            timeText: String,
            status: MacStatusInfo?,
            childFallbackStatus: String,
            hasChildWaiting: Bool
        ) -> some View {
            if isWorker {
                VStack(alignment: .leading, spacing: 2) {
                    Text(title)
                        .font(Theme.font(13, weight: isSelected ? .semibold : .medium))
                        .foregroundStyle(historyStyle ? Theme.nexAgentMuted : Theme.nexAgentInk)
                        .lineLimit(2)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .allowsHitTesting(false)
                        .accessibilityHidden(true)
                    HStack(spacing: 5) {
                        HStack(spacing: 5) {
                            if let status {
                                statusView(status)
                            } else if !childFallbackStatus.isEmpty {
                                Text(childFallbackStatus)
                                    .font(Theme.font(11.5, weight: .medium))
                                    .foregroundStyle(Theme.nexAgentMuted)
                                    .lineLimit(1)
                                    .fixedSize()
                            }
                            Text([agentName(session.engine), (role.isEmpty || role == "协作") ? nil : role, remoteDeviceName].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · "))
                                .font(Theme.font(11.5))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .lineLimit(1)
                            if let accountName {
                                Text(accountName)
                                    .font(Theme.font(10.5))
                                    .foregroundStyle(Theme.nexAgentMuted)
                                    .padding(.horizontal, 5).padding(.vertical, 1)
                                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 4, style: .continuous))
                                    .lineLimit(1)
                            }
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .allowsHitTesting(false)
                        .accessibilityHidden(true)
                        if hasChildren {
                            expandPill(waiting: hasChildWaiting)
                        }
                    }
                    if let detail, waiting || isError {
                        Text(detail)
                            .font(Theme.font(11.5))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .lineLimit(2)
                            .allowsHitTesting(false)
                            .accessibilityHidden(true)
                    }
                }
                .multilineTextAlignment(.leading)
            } else {
                let isRoot = depth == 0
                VStack(alignment: .leading, spacing: 2) {
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Text(title)
                            .font(Theme.font(isRoot ? 14 : 13, weight: isSelected ? .semibold : .medium))
                            .foregroundStyle(historyStyle ? Theme.nexAgentMuted : Theme.nexAgentInk)
                            .lineLimit(isRoot ? 1 : 2)
                            .frame(maxWidth: .infinity, alignment: .leading)
                        if let accountName {
                            Text(accountName)
                                .font(Theme.font(10.5))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .padding(.horizontal, 5).padding(.vertical, 1)
                                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 4, style: .continuous))
                                .lineLimit(1)
                        }
                        if isRoot && !timeText.isEmpty {
                            Text(timeText)
                                .font(Theme.font(11)).monospacedDigit()
                                .foregroundStyle(Theme.nexAgentMuted)
                                .lineLimit(1)
                                .fixedSize()
                        }
                    }
                    .allowsHitTesting(false)
                    .accessibilityHidden(true)
                    if subline != nil || status != nil || hasChildren {
                        HStack(spacing: 6) {
                            HStack(spacing: 6) {
                                if let status {
                                    statusView(status)
                                    if subline != nil && !status.dotOnly {
                                        Text("·")
                                            .font(Theme.font(isRoot ? 12 : 11.5))
                                            .foregroundStyle(Theme.nexAgentMuted)
                                    }
                                }
                                if let subline {
                                    Text(subline)
                                        .font(Theme.font(isRoot ? 12 : 11.5))
                                        .foregroundStyle(Theme.nexAgentMuted)
                                        .lineLimit(1)
                                }
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .allowsHitTesting(false)
                            .accessibilityHidden(true)
                            if hasChildren {
                                expandPill(waiting: hasChildWaiting)
                            }
                        }
                    }
                }
                .multilineTextAlignment(.leading)
            }
        }

        var body: some View {
            let attentionView = model.attention(for: session.key)
            let badge = attentionView.flatMap { CliAttention.badge(for: $0, asked: asked) }
            let isError = attentionView?.phase == .error
            let detail: String? = (snippet == nil || snippet?.isEmpty == true)
                ? (safeSummary(attentionView?.error)
                    ?? safeSummary(waiting ? session.waitingFor : nil)
                    ?? safeSummary(attentionView?.dispatch?.question)
                    ?? safeSummary(attentionView?.dispatch?.title)
                    ?? safeSummary(workerSummary))
                : nil
            let progress: String? = {
                guard let ts = teamSummary, ts.working > 0 || ts.waiting > 0 || ts.paused else { return nil }
                var parts: [String] = []
                if ts.waiting > 0 { parts.append("\(ts.waiting) 项待处理") }
                if ts.paused { parts.append("协作已暂停") }
                else if ts.working > 0 { parts.append("\(ts.working) 个 Agent 工作中") }
                return parts.joined(separator: " · ")
            }()
            let summaryText = (waiting || isError) ? detail : (progress ?? detail)
            let subline: String? = {
                guard !isWorker else { return nil }
                if depth == 0 {
                    let parts = [context, summaryText].compactMap { $0 }.filter { !$0.isEmpty }
                    return parts.isEmpty ? nil : parts.joined(separator: " · ")
                }
                return summaryText
            }()
            let timeText = (depth == 0 && !isWorker && byTime && session.lastActivityAt > 1_000_000_000_000)
                ? CliBoard.relativeTime(session.lastActivityAt, now: model.now)
                : ""
            let status = statusInfo(badge: badge, hasProgress: progress != nil)
            let childFallbackStatus = workerState?.label ?? CliSessions.statusLabel(session)
            let statusLabelForA11y = status?.text ?? (waiting ? waitingLabel : CliSessions.statusLabel(session))
            let hasChildWaiting = childWaiting || (teamSummary?.waiting ?? 0) > 0
            let highlight = depth > 0 && waiting
            let lines = MacBranchLines(depth: depth, guides: guides, highlight: highlight)
            let indent = lines.indent(depth)
            let isGroupEnd = guides.isEmpty && (!hasChildren || folded)

            let rowHitShape = RoundedRectangle(cornerRadius: inFolderCard ? 0 : 10, style: .continuous)

            MacHoverScope { isHovered in
                VStack(alignment: .leading, spacing: 2) {
                    HStack(alignment: depth > 0 ? .top : .center, spacing: 6) {
                        if isLaunch {
                            iconButton
                                .padding(.top, depth > 0 ? 2 : 0)
                                .allowsHitTesting(false)
                        } else {
                            iconButton
                                .padding(.top, depth > 0 ? 2 : 0)
                        }

                        rowCopy(
                            isError: isError,
                            subline: subline,
                            detail: detail,
                            timeText: timeText,
                            status: status,
                            childFallbackStatus: childFallbackStatus,
                            hasChildWaiting: hasChildWaiting
                        )
                        .padding(.vertical, 2)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    if let snippet, !snippet.isEmpty {
                        Text(snippet)
                            .font(Theme.font(11.5))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .lineLimit(2)
                            .padding(.leading, depth == 0 ? 36 : 30)
                            .allowsHitTesting(false)
                    }
                }
                .padding(.leading, depth > 0 ? indent : 5)
                .padding(.trailing, 6)
                .padding(.vertical, 4)
                .frame(maxWidth: .infinity, minHeight: depth == 0 ? 44 : 38, alignment: .leading)
                .background {
                    // Full-row hit target behind the interactive menu icon and branch toggle pill.
                    Button(action: onSelectRow) {
                        Color.clear
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                            .contentShape(rowHitShape)
                    }
                    .buttonStyle(.plain)
                    .simultaneousGesture(TapGesture(count: 2).onEnded { onRenameRow() })
                    .focusable(!isLaunch)
                    .focusEffectDisabled()
                    .focused(focusedListTarget, equals: .row(rowAnchor))
                    .accessibilityLabel([title, agentName(session.engine), remoteDeviceName, statusLabelForA11y].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: "，"))
                    .accessibilityAddTraits(isSelected ? .isSelected : [])
                }
                .background {
                    if hasChildren || depth > 0 {
                        let topR: CGFloat = (!inFolderCard && depth == 0) ? 10 : 0
                        let botR: CGFloat = (!inFolderCard && isGroupEnd) ? 10 : 0
                        let fillOpacity: Double = (inFolderCard && depth == 0) ? 0 : (depth > 0 ? 0.025 : 0.042)
                        if fillOpacity > 0 {
                            UnevenRoundedRectangle(
                                topLeadingRadius: topR,
                                bottomLeadingRadius: botR,
                                bottomTrailingRadius: botR,
                                topTrailingRadius: topR
                            )
                            .fill(Theme.nexAgentInk.opacity(fillOpacity))
                        }
                    }
                    if isSelected {
                        let topR: CGFloat = inFolderCard ? 0 : (depth == 0 ? 10 : 0)
                        let botR: CGFloat = inFolderCard ? 0 : (isGroupEnd ? 10 : 0)
                        UnevenRoundedRectangle(
                            topLeadingRadius: topR,
                            bottomLeadingRadius: botR,
                            bottomTrailingRadius: botR,
                            topTrailingRadius: topR
                        )
                        .fill(Theme.nexAgentSelected)
                    } else if highlight {
                        RoundedRectangle(cornerRadius: 8, style: .continuous)
                            .fill(Theme.nexAgentWarn.opacity(0.10))
                            .padding(.leading, max(0, indent - 2))
                            .padding(.trailing, 4)
                            .padding(.vertical, 2)
                    } else if isHovered && inFolderCard {
                        Rectangle().fill(Theme.wash)
                    }
                }
                .overlay { if depth > 0 { lines } }
                .contentShape(rowHitShape)
                .toneGlideItem(id: rowAnchor, suppressed: isSelected || highlight || inFolderCard)
            }
            .padding(.top, (!inFolderCard && depth == 0) ? (hasChildren ? 4 : 2) : 0)
            .opacity(isArchived ? 0.65 : historyStyle ? 0.78 : 1)
            .help([agentName(session.engine), remoteDeviceName, CliSessions.statusLabel(session)].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · "))
        }
    }
    #endif

    @ViewBuilder
    private func applyRowInteractions<Content: View>(
        _ content: Content,
        session: CliSession,
        bots: [Bot],
        section: String
    ) -> some View {
        if CliLaunches.isLaunchKey(session.key) {
            content
        } else {
            #if os(iOS)
            content.contextMenu {
                sessionMenuItems(for: session, section: section)
            } preview: {
                AgentSessionPeekPreview(model: model, bots: bots, key: session.key)
            }
            #else
            let anchor = PeekAnchor(key: session.key, section: section)
            content
                .contextMenu {
                    sessionMenuItems(for: session, section: section)
                }
                .popover(
                    isPresented: Binding(
                        get: { peekAnchor == anchor },
                        set: { if !$0 && peekAnchor == anchor { peekAnchor = nil } }
                    ),
                    arrowEdge: .trailing
                ) {
                    AgentSessionPeekView(
                        model: model,
                        bots: bots,
                        key: session.key,
                        allowAsyncLoad: true,
                        showActions: true,
                        pinDisabled: session.key == selected,
                        onOpen: { onSelect(session.key) },
                        onPinRight: pinSession.map { pin in { pin(session.key) } },
                        onClose: { peekAnchor = nil }
                    )
                    .frame(width: 360)
                    .frame(maxHeight: 460)
                }
            #endif
        }
    }
}

#if os(macOS)
/// Keeps pointer hover state local to a single sidebar row instead of invalidating the entire list.
private struct MacHoverScope<Content: View>: View {
    @ViewBuilder let content: (Bool) -> Content
    @State private var hovering = false

    var body: some View {
        content(hovering)
            .onHover { inside in
                if hovering != inside { hovering = inside }
            }
            .onDisappear {
                if hovering { hovering = false }
            }
    }
}
#endif

/// GPU-composited pulsing ring mounted only while a session is `.running` and Reduce Motion is off.
private struct RunningPulseRing: View {
    let color: Color
    let size: CGFloat
    let maxScale: CGFloat
    let startOpacity: Double
    @State private var pulsing = false

    var body: some View {
        Circle()
            .stroke(color.opacity(pulsing ? 0 : startOpacity), lineWidth: 1.5)
            .frame(width: size, height: size)
            .scaleEffect(pulsing ? maxScale : 1.0)
            .allowsHitTesting(false)
            .onAppear {
                pulsing = false
                withAnimation(.easeInOut(duration: 1.8).repeatForever(autoreverses: false)) {
                    pulsing = true
                }
            }
            .onDisappear { pulsing = false }
    }
}

/// Official brand Harness mark tile matching `HarnessMark.tsx` & `harnessBrand.ts`,
/// with a calm live status indicator dot when running, waiting, or failed.
struct AgentEngineIcon: View {
    let engine: CliEngine
    var tone: CliTone = .idle
    var size: CGFloat = 18
    var failed: Bool = false
    var reported: Bool = false
    var showStatusDot: Bool = true
    var dotHalo: Color? = nil
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var assetName: String {
        switch engine {
        case .claude: "HarnessClaude"
        case .codex: "HarnessCodex"
        case .agy: "HarnessAgy"
        case .zcode: "HarnessZCode"
        }
    }

    private var tileBackground: Color {
        switch engine {
        case .claude: Color(hex: 0xFAF9F5)
        case .codex: Color.white
        case .agy: Color.white
        case .zcode: Color(hex: 0x171717)
        }
    }

    private var tileBorder: Color {
        switch engine {
        case .claude: Color(hex: 0xE8E0D6)
        case .codex: Color(hex: 0xE4E4E7)
        case .agy: Color(hex: 0xDCE4F2)
        case .zcode: Theme.dynamic(light: 0x000000, dark: 0xFFFFFF, lightAlpha: 0, darkAlpha: 0.16)
        }
    }

    var body: some View {
        let radius = max(4, size * 0.28)
        let glyphSize = size * 0.68
        let dotSize: CGFloat = size >= 28 ? 8 : (size >= 22 ? 7 : 6.5)
        let haloColor = dotHalo ?? Theme.nexAgentSurface
        let haloWidth: CGFloat = size >= 24 ? 1.8 : 1.2
        ZStack(alignment: .bottomTrailing) {
            RoundedRectangle(cornerRadius: radius, style: .continuous)
                .fill(tileBackground)
                .overlay(RoundedRectangle(cornerRadius: radius, style: .continuous).strokeBorder(tileBorder, lineWidth: 0.75))
                .overlay {
                    Image(assetName)
                        .renderingMode(.original)
                        .resizable()
                        .scaledToFit()
                        .frame(width: glyphSize, height: glyphSize)
                }
                .frame(width: size, height: size)
                .opacity(tone == .offline ? 0.45 : 1)

            if showStatusDot && failed {
                Circle()
                    .fill(Theme.danger)
                    .frame(width: dotSize, height: dotSize)
                    .overlay(Circle().stroke(haloColor, lineWidth: haloWidth))
                    .offset(x: 2, y: 2)
            } else if showStatusDot && (tone == .running || tone == .waiting) {
                Circle()
                    .fill(tone == .running ? Theme.success : Theme.approval)
                    .frame(width: dotSize, height: dotSize)
                    .overlay(Circle().stroke(haloColor, lineWidth: haloWidth))
                    .overlay {
                        if tone == .running && !reduceMotion {
                            RunningPulseRing(color: Theme.success, size: dotSize, maxScale: 1.85, startOpacity: 0.45)
                        }
                    }
                    .offset(x: 2, y: 2)
            } else if showStatusDot && reported {
                Circle()
                    .fill(Theme.success)
                    .frame(width: dotSize, height: dotSize)
                    .overlay(Circle().stroke(haloColor, lineWidth: haloWidth))
                    .offset(x: 2, y: 2)
            }
        }
        .accessibilityHidden(true)
    }
}

/// A session's state as a dot; idle and stopped show none (a clear dot keeps titles aligned).
struct AgentStateDot: View {
    let tone: CliTone
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    var body: some View {
        Circle()
            .fill(tone == .running ? Theme.success : tone == .waiting ? Theme.approval : .clear)
            .frame(width: 8, height: 8)
            .overlay {
                if tone == .running && !reduceMotion {
                    RunningPulseRing(color: Theme.success, size: 8, maxScale: 2.0, startOpacity: 0.35)
                }
            }
            .accessibilityHidden(true)
    }
}

/// One project row of the manager sheet.
struct ManagedProject: Identifiable {
    let key: String
    let label: String
    let root: String
    let scratch: Bool
    let sessions: Int
    let hidden: Bool
    var id: String { key }
}

/// Device-level project manager: drag to reorder, pick projects to batch hide or show.
/// Hidden projects stay listed here so they can be shown again.
struct ProjectManagerSheet: View {
    let model: CliAgentsModel
    let deviceId: String
    let order: [String]
    let onReorder: ([String]) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var picked: Set<String> = []
    @State private var dragging: String?
    @State private var busy = false
    @State private var error = ""

    private var device: CliDevice? { model.devices.first { $0.id == deviceId } }

    private var managerProjects: [ManagedProject] {
        let group = model.allGroups.first { $0.device.id == deviceId }
        let rows = (group?.folders.flatMap { $0.sessions } ?? []).filter { !model.isDeleted($0) && !model.isSideSession($0) }
        var byKey: [String: (label: String, root: String, scratch: Bool, sessions: [CliSession], latest: Double)] = [:]
        for session in rows {
            let key = managerProjectKey(of: session)
            let scratch = CliSessions.isScratchCwd(session.cwd)
            let root = session.repoRoot?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let path = root.isEmpty ? CliSessions.worktreeRoot(session.cwd) : CliSessions.stripLongPath(root)
            if var at = byKey[key] {
                if Double(session.lastActivityAt) >= at.latest {
                    at.label = scratch ? CliSessions.scratchLabel : CliSessions.folderLabel(path)
                    at.root = scratch ? "" : path
                    at.latest = Double(session.lastActivityAt)
                }
                at.sessions.append(session)
                byKey[key] = at
            } else {
                byKey[key] = (
                    label: scratch ? CliSessions.scratchLabel : CliSessions.folderLabel(path),
                    root: scratch ? "" : path,
                    scratch: scratch,
                    sessions: [session],
                    latest: Double(session.lastActivityAt)
                )
            }
        }
        let grouped = byKey.map { key, entry in
            (
                project: ManagedProject(
                    key: key,
                    label: entry.label,
                    root: entry.root,
                    scratch: entry.scratch,
                    sessions: entry.sessions.count,
                    hidden: !entry.sessions.isEmpty && entry.sessions.allSatisfy { model.isArchived($0) }
                ),
                latest: entry.latest
            )
        }
        let known = grouped.filter { !$0.project.scratch && order.contains($0.project.key) }
            .sorted { (order.firstIndex(of: $0.project.key) ?? Int.max) < (order.firstIndex(of: $1.project.key) ?? Int.max) }
            .map(\.project)
        // unremembered visible projects lead the list; unremembered hidden ones sit below known projects
        let freshVisible = grouped.filter { !$0.project.scratch && !$0.project.hidden && !order.contains($0.project.key) }
            .sorted { $0.latest > $1.latest || $0.project.label < $1.project.label }
            .map(\.project)
        let freshHidden = grouped.filter { !$0.project.scratch && $0.project.hidden && !order.contains($0.project.key) }
            .sorted { $0.latest > $1.latest || $0.project.label < $1.project.label }
            .map(\.project)
        let scratch = grouped.filter { $0.project.scratch }.map(\.project)
        return freshVisible + known + freshHidden + scratch
    }

    private var pickedVisible: [ManagedProject] { managerProjects.filter { picked.contains($0.key) && !$0.hidden } }
    private var pickedHidden: [ManagedProject] { managerProjects.filter { picked.contains($0.key) && $0.hidden } }
    private var allPicked: Bool { !managerProjects.isEmpty && managerProjects.allSatisfy { picked.contains($0.key) } }

    private func toggleAll() {
        if allPicked { picked = [] }
        else { picked = Set(managerProjects.map(\.key)) }
    }

    var body: some View {
        let hideLabel = pickedVisible.isEmpty ? "隐藏" : "隐藏 (\(pickedVisible.count))"
        let showLabel = pickedHidden.isEmpty ? "显示" : "显示 (\(pickedHidden.count))"
        #if os(macOS)
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Text("管理项目").font(Theme.font(15, weight: .semibold)).foregroundStyle(Theme.nexAgentInk)
                Text(device?.name ?? "").font(Theme.font(12)).foregroundStyle(Theme.nexAgentMuted)
                Spacer()
                if busy { ProgressView().controlSize(.small) }
                Button { setHiddenProjects(true) } label: { Label(hideLabel, systemImage: "eye.slash") }
                    .disabled(pickedVisible.isEmpty || busy)
                Button { setHiddenProjects(false) } label: { Label(showLabel, systemImage: "eye") }
                    .disabled(pickedHidden.isEmpty || busy)
                Button("完成") { dismiss() }
            }
            .padding(.horizontal, 16).padding(.vertical, 12)
            if !managerProjects.isEmpty {
                selectionBar
            }
            if !error.isEmpty {
                Text(error).font(.caption).foregroundStyle(Theme.danger).padding(.horizontal, 16).padding(.bottom, 6)
            }
            List(managerProjects) { project in
                managerRow(project)
            }
            .listStyle(.plain)
            .scrollBounceBehavior(.basedOnSize)
        }
        .frame(minWidth: 420, minHeight: 380)
        .background(Theme.nexAgentCanvas)
        #else
        NavigationStack {
            VStack(spacing: 0) {
                if !managerProjects.isEmpty {
                    selectionBar
                }
                if !error.isEmpty {
                    Text(error).font(.caption).foregroundStyle(Theme.danger).padding(.horizontal, 16).padding(.vertical, 6)
                }
                List(managerProjects) { project in
                    managerRow(project)
                }
                .listStyle(.plain)
                .scrollBounceBehavior(.basedOnSize)
            }
            .background(Theme.nexAgentCanvas)
            .navigationTitle("管理项目")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Text(device?.name ?? "").font(Theme.font(12)).foregroundStyle(Theme.nexAgentMuted)
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button("完成") { dismiss() }
                }
                ToolbarItem(placement: .bottomBar) {
                    HStack {
                        Button { setHiddenProjects(true) } label: { Label(hideLabel, systemImage: "eye.slash") }
                            .disabled(pickedVisible.isEmpty || busy)
                        Spacer()
                        Button { setHiddenProjects(false) } label: { Label(showLabel, systemImage: "eye") }
                            .disabled(pickedHidden.isEmpty || busy)
                    }
                }
            }
            .overlay { if busy { ProgressView() } }
            .interactiveDismissDisabled(busy)
        }
        #endif
    }

    private var selectionBar: some View {
        HStack {
            Button(action: toggleAll) {
                HStack(spacing: 6) {
                    Image(systemName: allPicked ? "checkmark.square.fill" : "square")
                        .font(.system(size: 14))
                        .foregroundStyle(allPicked ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                    Text("全选").font(Theme.font(12.5, weight: .medium)).foregroundStyle(Theme.nexAgentInk)
                }
            }
            .buttonStyle(.plain)
            Spacer()
            Text(picked.isEmpty ? "\(managerProjects.count) 个项目" : "已选 \(picked.count) / \(managerProjects.count)")
                .font(Theme.font(12))
                .foregroundStyle(Theme.nexAgentMuted)
                .monospacedDigit()
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 7)
    }

    @ViewBuilder
    private func managerRow(_ project: ManagedProject) -> some View {
        let base = HStack(spacing: 10) {
            if project.scratch {
                Color.clear.frame(width: 22, height: 22)
            } else {
                Image(systemName: "line.3.horizontal").font(.system(size: 12)).foregroundStyle(Theme.nexAgentMuted)
            }
            Image(systemName: picked.contains(project.key) ? "checkmark.square.fill" : "square")
                .font(.system(size: 15))
                .foregroundStyle(picked.contains(project.key) ? Theme.nexAgentAccent : Theme.nexAgentMuted)
            VStack(alignment: .leading, spacing: 2) {
                Text(project.label).font(Theme.font(13.5, weight: .medium)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                if !project.root.isEmpty {
                    Text(project.root).font(Theme.font(10.5)).foregroundStyle(Theme.nexAgentMuted).lineLimit(1)
                }
            }
            Spacer()
            if project.hidden {
                Text("已隐藏").font(Theme.font(10.5, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
                    .padding(.horizontal, 7).padding(.vertical, 2)
                    .background(Theme.nexAgentSoft, in: Capsule())
            }
            Text("\(project.sessions)").font(Theme.font(11)).foregroundStyle(Theme.nexAgentMuted).monospacedDigit()
        }
        base
            .contentShape(Rectangle())
            .onTapGesture { toggle(project.key) }
            .opacity(project.hidden ? 0.62 : 1)
            .opacity(dragging == project.key ? 0.45 : 1)
            .onDrag { dragging = project.key; return NSItemProvider(object: project.key as NSString) }
            .onDrop(of: [.text], delegate: ProjectDropDelegate(target: project.key, dragging: $dragging) { moving, after in
                dropOn(moving, target: project.key, after: after)
            })
            .listRowBackground(Color.clear)
            .listRowInsets(EdgeInsets(top: 4, leading: 12, bottom: 4, trailing: 12))
    }

    private func toggle(_ key: String) {
        if picked.contains(key) { picked.remove(key) } else { picked.insert(key) }
    }

    private func dropOn(_ moving: String, target: String, after: Bool) {
        guard moving != target, !target.hasPrefix(CliSessions.scratchKey) else { return }
        let visible = managerProjects.filter { !$0.scratch }.map(\.key)
        let seen = Set(visible)
        var next = (visible + order.filter { !seen.contains($0) }).filter { $0 != moving }
        guard let index = next.firstIndex(of: target) else { return }
        next.insert(moving, at: index + (after ? 1 : 0))
        onReorder(next)
        dragging = nil
    }

    private func setHiddenProjects(_ hidden: Bool) {
        let targets = hidden ? pickedVisible : pickedHidden
        let keys = targets.flatMap { sessionsOf($0) }.filter { model.isArchived($0) != hidden }.map(\.key)
        guard !keys.isEmpty else { picked = []; return }
        Task {
            busy = true; defer { busy = false }
            error = ""
            do {
                try await model.setHidden(keys, hidden)
                picked = []
            } catch {
                self.error = CliErrorText.text(for: error)
            }
        }
    }

    private func sessionsOf(_ project: ManagedProject) -> [CliSession] {
        let group = model.allGroups.first { $0.device.id == deviceId }
        return (group?.folders.flatMap { $0.sessions } ?? [])
            .filter { !model.isDeleted($0) && !model.isSideSession($0) && managerProjectKey(of: $0) == project.key }
    }

    /// The manager's project key for one session (same derivation as `managerProjects`).
    private func managerProjectKey(of session: CliSession) -> String {
        let root = session.repoRoot?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let candidate = root.isEmpty ? session.cwd : root
        if CliSessions.isScratchCwd(candidate) { return CliSessions.scratchKey }
        let path = root.isEmpty ? CliSessions.worktreeRoot(session.cwd) : CliSessions.stripLongPath(root)
        return CliSessions.folderLabel(path).lowercased()
    }
}

private extension UTType {
    static let nexSessionReorder = UTType(exportedAs: CliSessionReorderDrag.typeIdentifier, conformingTo: .data)
}

private struct SessionRowDropContainer<Content: View>: View {
    let targetKey: CliSessionKey
    let defaultHeight: CGFloat
    let canAccept: (DropInfo) -> Bool
    @Binding var dropTarget: (key: CliSessionKey, after: Bool)?
    @Binding var draggingSession: CliSessionReorderDrag?
    let onDropData: @MainActor (Data, CliSessionReorderDrag, Bool) -> Void
    @ViewBuilder let content: () -> Content
    @State private var measuredHeight: CGFloat

    init(
        targetKey: CliSessionKey,
        defaultHeight: CGFloat,
        canAccept: @escaping (DropInfo) -> Bool,
        dropTarget: Binding<(key: CliSessionKey, after: Bool)?>,
        draggingSession: Binding<CliSessionReorderDrag?>,
        onDropData: @escaping @MainActor (Data, CliSessionReorderDrag, Bool) -> Void,
        @ViewBuilder content: @escaping () -> Content
    ) {
        self.targetKey = targetKey
        self.defaultHeight = defaultHeight
        self.canAccept = canAccept
        self._dropTarget = dropTarget
        self._draggingSession = draggingSession
        self.onDropData = onDropData
        self.content = content
        self._measuredHeight = State(initialValue: defaultHeight)
    }

    var body: some View {
        let midpoint = max(measuredHeight, defaultHeight) / 2
        content()
            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { next in
                if next > 0 && abs(next - measuredHeight) > 0.5 { measuredHeight = next }
            }
            .onDrop(
                of: [.nexSessionReorder],
                delegate: SessionRowDropDelegate(
                    targetKey: targetKey,
                    midpoint: midpoint,
                    canAccept: canAccept,
                    dropTarget: $dropTarget,
                    draggingSession: $draggingSession,
                    onDropData: onDropData
                )
            )
    }
}

@MainActor
private struct SessionRowDropDelegate: DropDelegate {
    let targetKey: CliSessionKey
    let midpoint: CGFloat
    let canAccept: (DropInfo) -> Bool
    @Binding var dropTarget: (key: CliSessionKey, after: Bool)?
    @Binding var draggingSession: CliSessionReorderDrag?
    let onDropData: @MainActor (Data, CliSessionReorderDrag, Bool) -> Void

    func validateDrop(info: DropInfo) -> Bool {
        canAccept(info)
    }

    func dropEntered(info: DropInfo) {
        guard canAccept(info) else { return }
        dropTarget = (targetKey, info.location.y > midpoint)
    }

    func dropUpdated(info: DropInfo) -> DropProposal? {
        guard canAccept(info) else {
            if dropTarget?.key == targetKey { dropTarget = nil }
            return DropProposal(operation: .forbidden)
        }
        let after = info.location.y > midpoint
        if dropTarget?.key != targetKey || dropTarget?.after != after {
            dropTarget = (targetKey, after)
        }
        return DropProposal(operation: .move)
    }

    func dropExited(info: DropInfo) {
        if dropTarget?.key == targetKey { dropTarget = nil }
    }

    func performDrop(info: DropInfo) -> Bool {
        let after = info.location.y > midpoint
        dropTarget = nil
        guard canAccept(info),
              let expected = draggingSession,
              let provider = info.itemProviders(for: [.nexSessionReorder]).first else {
            return false
        }
        draggingSession = nil
        let finish = onDropData
        // Start loading synchronously before `performDrop` returns, as required by SwiftUI `DropDelegate`.
        _ = provider.loadDataRepresentation(for: .nexSessionReorder) { data, _ in
            guard let data else { return }
            Task { @MainActor in
                finish(data, expected, after)
            }
        }
        return true
    }
}

private struct ProjectDropDelegate: DropDelegate {
    let target: String
    @Binding var dragging: String?
    let onDrop: (String, Bool) -> Void

    func dropUpdated(info: DropInfo) -> DropProposal? { DropProposal(operation: .move) }

    func performDrop(info: DropInfo) -> Bool {
        guard let provider = info.itemProviders(for: [.text]).first else { return false }
        let after = info.location.y > 24
        provider.loadObject(ofClass: NSString.self) { object, _ in
            guard let key = object as? String else { return }
            DispatchQueue.main.async { onDrop(key, after) }
        }
        return true
    }
}
