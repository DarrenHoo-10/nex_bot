import AppKit
import SwiftUI
import NexClientKit

/// Partition only the directory and attention data. Hovering must never select a
/// session, request its transcript or change its read state.
@MainActor
struct FloatingRows {
    let waiting, running, unread, recent: [CliSession]
    let loaded, disconnected: Bool
    var available: Bool { loaded && !disconnected }
    var summary: String {
        if disconnected { return "连接已断开" }
        if !loaded { return "连接中…" }
        var parts: [String] = []
        if !waiting.isEmpty { parts.append("\(waiting.count) 等你处理") }
        if !unread.isEmpty { parts.append("\(unread.count) 未读") }
        parts.append("\(running.count) 进行中")
        return parts.joined(separator: "，")
    }

    init(_ controller: FloatingPanelController) {
        let agents = controller.agents
        loaded = agents?.loaded == true && agents?.link == .open
        switch agents?.link {
        case .reconnecting, .closed, .none: disconnected = true
        default: disconnected = agents?.loadError != nil
        }
        let countedKeys = agents?.attentionCountedKeys ?? []
        let unreadKeys = agents?.attentionUnreadKeys ?? []
        var waiting: [CliSession] = [], running: [CliSession] = []
        var unread: [CliSession] = [], recent: [CliSession] = []
        for session in controller.visibleSessions() {
            let shown = CliSessions.asked(session, pending: agents?.pendingCount(for: session.key) ?? 0)
            let tone = CliSessions.tone(shown)
            if countedKeys.contains(session.key) || tone == .waiting {
                waiting.append(shown)
            } else if tone == .running {
                running.append(shown)
            } else if unreadKeys.contains(session.key) {
                unread.append(shown)
            } else if recent.count < 10 {
                recent.append(shown)
            }
        }
        self.waiting = waiting.sorted(by: CliSessions.fixedOrderPrecedes)
        self.running = running.sorted(by: CliSessions.fixedOrderPrecedes)
        self.unread = unread
        self.recent = recent
    }
}

struct FloatingAgentView: View {
    let controller: FloatingPanelController
    var body: some View {
        FloatingAgentContent(controller: controller, rows: FloatingRows(controller))
    }
}

private struct FloatingAgentContent: View {
    let controller: FloatingPanelController
    let rows: FloatingRows
    private var waiting: [CliSession] { rows.waiting }
    private var running: [CliSession] { rows.running }
    private var unread: [CliSession] { rows.unread }
    private var recent: [CliSession] { rows.recent }
    @AppStorage(AppAppearance.storageKey) private var appearanceRaw = AppAppearance.system.rawValue

    private var colorScheme: ColorScheme? {
        (AppAppearance(rawValue: appearanceRaw) ?? .system).colorScheme
    }

    private var disconnected: Bool { rows.disconnected }
    private var loaded: Bool { rows.loaded }
    private var badgeCount: Int { waiting.count + unread.count }
    private var shortcutHint: String { controller.hasToggleHotKey ? " (⌥Q)" : "" }
    private var summaryText: String { rows.summary }

    private var outerInsets: EdgeInsets {
        let pad = FloatingPanelController.outerPad
        let flushOrb = controller.mode == .orb && controller.edgeDocked && !controller.isDragging
        return EdgeInsets(
            top: pad,
            leading: (flushOrb && !controller.dockOnRight) ? 0 : pad,
            bottom: pad,
            trailing: (flushOrb && controller.dockOnRight) ? 0 : pad
        )
    }

    var body: some View {
        Group {
            switch controller.mode {
            case .orb:
                orbView
            case .list, .chat:
                expandedPanel
            }
        }
        .padding(outerInsets)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .clipped()
        .preferredColorScheme(colorScheme)
        .onKeyPress(.escape) {
            controller.handleEscape()
            return .handled
        }
    }

    // MARK: Compact orb

    private var orbView: some View {
        let size = FloatingPanelController.orbSize
        let preferences = controller.preferences
        let source = FloatingUsage.Source(
            workspace: controller.workspace?.agentWorkspaceScope, device: LocalDeviceController.shared.state.deviceID,
            local: preferences.local, visible: preferences.usage && rows.available
        )
        let account = preferences.selected(in: controller.usage.accounts, scope: source.workspace)
        let ring = preferences.weekly ? account?.weekly : account?.fiveHour
        return ZStack(alignment: .topTrailing) {
            Circle()
                .fill(.regularMaterial)
                .overlay(Circle().fill(Theme.nexAgentCanvas.opacity(0.78)))
                .overlay(Circle().strokeBorder(Theme.nexAgentBorder, lineWidth: 1))
                .overlay { BrandMark(size: preferences.usage ? 36 : 38, agent: true) }
                .overlay {
                    if preferences.usage {
                        FloatingRing(value: rows.available && account?.live == true ? ring?.remainingPercent : nil)
                    }
                }
                .frame(width: size, height: size)
                .shadow(color: .black.opacity(0.20), radius: 5, y: 2)

            if rows.available && !running.isEmpty {
                Text(running.count > 99 ? "99+" : "\(running.count)")
                    .font(Theme.font(12, weight: .semibold).monospacedDigit())
                    .foregroundStyle(.white)
                    .padding(.horizontal, running.count > 9 ? 5 : 0)
                    .frame(minWidth: 20, minHeight: 20)
                    .background(Color(red: 0.91, green: 0.20, blue: 0.27), in: Capsule())
                    .overlay(Capsule().strokeBorder(Theme.nexAgentCanvas, lineWidth: 1.5))
                    .offset(y: -3)
            }
        }
        .overlay(alignment: .bottomTrailing) {
            if disconnected || (loaded && badgeCount > 0) {
                Circle()
                    .fill(disconnected ? Theme.nexAgentMuted : !waiting.isEmpty ? Color.orange : Color.blue)
                    .frame(width: 11, height: 11)
                    .overlay(Circle().strokeBorder(Theme.nexAgentCanvas, lineWidth: 1.5))
            }
        }
        .contentShape(Rectangle())
        .accessibilityLabel("全部会话，\(summaryText)")
        .accessibilityAddTraits(.isButton)
        .accessibilityAction { controller.showList() }
        .onHover { controller.setDockHover($0) }
        .gesture(dragOrTapGesture(edge: nil) { controller.showList() })
        .task(id: source) { await controller.usage.observe(source, workspace: controller.workspace) }
    }

    // MARK: Expanded Panel

    private var expandedPanel: some View {
        let active = controller.panelKind == .chat ? controller.activeSession(for: controller.selectedKey) : nil
        return ZStack {
            VStack(spacing: 0) {
                panelHeader(active: active)
                Divider().overlay(Theme.nexAgentBorder)
                if let active, let agents = controller.agents, let workspace = controller.workspace {
                    AgentSessionDetail(
                        model: agents,
                        workspace: workspace,
                        key: active.key,
                        autoFocusComposer: true,
                        compact: true,
                        openAssistant: { botID in controller.openAssistantInMain(botID) },
                        onKeyChange: { next in controller.selectedKey = next }
                    )
                    // A nonactivating panel can have keyboard focus while the main
                    // scene is inactive or viewing a different session.
                    .onChange(of: controller.panelIsKey ? agents.attention(for: active.key) : nil, initial: true) { _, view in
                        if let view { agents.markSeenIfNeeded(view, source: .desktopAuto) }
                    }
                    .id(agents.logicalSessionIdentity(for: active.key))
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                } else {
                    sessionListBody
                }
            }
            .background(Theme.nexAgentCanvas)
            .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 18, style: .continuous)
                    .strokeBorder(Theme.nexAgentBorder, lineWidth: 1)
            )
            .shadow(color: Color.black.opacity(0.24), radius: 14, y: 6)

            if active != nil && !controller.wide {
                resizeHandles
            }
        }
    }

    private func panelHeader(active: CliSession?) -> some View {
        let title = active.flatMap { controller.agents?.displayTitle(for: $0) } ?? "全部会话"
        let hasSelected = controller.selectedKey.flatMap { controller.activeSession(for: $0) } != nil
        let isListOpen = controller.panelKind == .list
        let tone = active.map { CliSessions.tone($0) }
        let subtitle: String = if disconnected {
            summaryText
        } else if let active {
            CliSessions.statusLabel(active)
        } else {
            summaryText
        }
        let subtitleColor: Color = switch tone {
        case .running: Theme.success
        case .waiting: Theme.approval
        default: Theme.nexAgentMuted
        }

        return ZStack(alignment: .top) {
            Capsule()
                .fill(Theme.nexAgentBorder)
                .frame(width: 32, height: 3)
                .padding(.top, 5)
                .allowsHitTesting(false)

            HStack(spacing: 6) {
                HStack(spacing: 9) {
                    ZStack(alignment: .topTrailing) {
                        BrandMark(size: 26, agent: true)
                        if rows.available && badgeCount > 0 {
                            Circle()
                                .fill(Theme.approval)
                                .frame(width: 8, height: 8)
                                .overlay(Circle().strokeBorder(Theme.nexAgentCanvas, lineWidth: 1.2))
                                .offset(x: 2, y: -2)
                        }
                    }
                    VStack(alignment: .leading, spacing: 1) {
                        HStack(spacing: 4) {
                            Text(title)
                                .font(Theme.font(13.5, weight: .semibold))
                                .foregroundStyle(Theme.nexAgentInk)
                                .lineLimit(1)
                                .truncationMode(.tail)
                                .frame(maxWidth: controller.wide ? 360 : 170, alignment: .leading)
                                .help(active != nil ? title : (hasSelected ? "返回会话" : "全部会话"))
                            if active != nil || hasSelected {
                                Image(systemName: "chevron.down")
                                    .font(.system(size: 12, weight: .semibold))
                                    .foregroundStyle(Theme.nexAgentMuted)
                                    .rotationEffect(.degrees(isListOpen ? 180 : 0))
                                    .animation(.easeOut(duration: 0.16), value: isListOpen)
                                    .fixedSize()
                            }
                        }
                        Text(subtitle)
                            .font(Theme.font(12, weight: tone == .running || tone == .waiting ? .medium : .regular))
                            .foregroundStyle(subtitleColor)
                            .lineLimit(1)
                            .truncationMode(.tail)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                .padding(.horizontal, 6)
                .padding(.vertical, 4)
                .contentShape(Rectangle())
                .gesture(dragOrTapGesture(edge: nil) {
                    if active != nil {
                        controller.showList()
                    } else if let key = controller.selectedKey, controller.activeSession(for: key) != nil {
                        controller.openChat(key)
                    }
                })
                .help(active != nil ? title : (hasSelected ? "返回会话" : "全部会话"))

                HStack(spacing: 2) {
                    if active != nil {
                        headerTool(
                            symbol: controller.pinned ? "pin.fill" : "pin",
                            help: controller.pinned ? "取消置顶" : "置顶窗口",
                            active: controller.pinned
                        ) { controller.togglePinned() }

                        headerTool(
                            symbol: controller.wide ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right",
                            help: controller.wide ? "还原" : "放大"
                        ) { controller.toggleWide() }
                    }

                    headerTool(
                        symbol: "macwindow",
                        help: "返回主窗口"
                    ) { controller.returnToMain() }

                    headerTool(
                        symbol: "minus",
                        help: "收起\(shortcutHint)"
                    ) { controller.collapse() }
                }
                .layoutPriority(1)
            }
            .padding(.horizontal, 10)
            .padding(.top, 10)
            .padding(.bottom, 6)
        }
        .frame(height: 58)
        .contentShape(Rectangle())
        .gesture(dragGesture(edge: nil))
    }

    private func headerTool(symbol: String, help: String, active: Bool = false, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(active ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                .frame(width: 28, height: 28)
                .background(active ? Theme.nexAgentSoft : .clear, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(help)
        .accessibilityLabel(help)
    }

    private var sessionListBody: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 10) {
                if let agents = controller.agents, let error = agents.loadError {
                    VStack(spacing: 10) {
                        FailureNotice(text: error)
                        Button("重试") { Task { await agents.refresh() } }
                            .buttonStyle(.plain)
                            .font(Theme.font(13, weight: .medium))
                            .foregroundStyle(Theme.nexAgentAccent)
                    }
                    .frame(maxWidth: .infinity, minHeight: 280)
                } else if !loaded {
                    emptyLabel("正在读取会话…")
                } else if badgeCount == 0 && running.isEmpty && recent.isEmpty {
                    VStack(spacing: 10) {
                        Text("暂无会话")
                            .font(Theme.font(13))
                            .foregroundStyle(Theme.nexAgentMuted)
                        Button("打开 NexBot") { controller.returnToMain() }
                            .buttonStyle(.plain)
                            .font(Theme.font(13, weight: .medium))
                            .foregroundStyle(Theme.nexAgentAccent)
                    }
                    .frame(maxWidth: .infinity, minHeight: 280)
                } else {
                    sessionGroup("等你处理", rows: waiting, dot: Theme.approval)
                    sessionGroup("进行中", rows: running, dot: Theme.success)
                    sessionGroup("未读", rows: unread, dot: Theme.nexAgentAccent)
                    sessionGroup("最近会话", rows: recent, dot: Theme.nexAgentBorder)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 10)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    @ViewBuilder
    private func sessionGroup(_ title: String, rows: [CliSession], dot: Color) -> some View {
        if !rows.isEmpty {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(title)
                        .font(Theme.font(12, weight: .medium))
                        .foregroundStyle(Theme.nexAgentMuted)
                    Text("\(rows.count)")
                        .font(Theme.font(12).monospacedDigit())
                        .foregroundStyle(Theme.nexAgentMuted.opacity(0.75))
                }
                .padding(.horizontal, 8)
                .padding(.top, 4)
                .padding(.bottom, 2)

                ForEach(rows) { session in
                    let attention = controller.agents?.attention(for: session.key)
                    let badge = attention.flatMap { CliAttention.badge(for: $0) }
                    let isWaiting = attention?.counted == true || CliSessions.tone(session) == .waiting
                    let status = if case .tag(let label, _) = badge { label } else { CliSessions.statusLabel(session) }
                    Button { controller.openChat(session.key) } label: {
                        HStack(spacing: 10) {
                            Circle()
                                .fill(dot)
                                .frame(width: 7, height: 7)
                            VStack(alignment: .leading, spacing: 2) {
                                let rowTitle = controller.agents?.displayTitle(for: session) ?? session.key
                                Text(rowTitle)
                                    .font(Theme.font(13, weight: .semibold))
                                    .foregroundStyle(Theme.nexAgentInk)
                                    .lineLimit(1)
                                    .truncationMode(.tail)
                                    .help(rowTitle)
                                Text("\(agentName(session.engine)) · \(status)")
                                    .font(Theme.font(12))
                                    .foregroundStyle(isWaiting ? Theme.approval : Theme.nexAgentMuted)
                                    .lineLimit(1)
                                    .truncationMode(.tail)
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                            Image(systemName: "chevron.right")
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(Theme.nexAgentMuted)
                        }
                        .padding(.horizontal, 9)
                        .padding(.vertical, 8)
                        .background(
                            controller.selectedKey == session.key ? Theme.nexAgentInset : .clear,
                            in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                        )
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
            }
        }
    }

    private func emptyLabel(_ text: String) -> some View {
        Text(text)
            .font(Theme.font(13))
            .foregroundStyle(Theme.nexAgentMuted)
            .frame(maxWidth: .infinity, minHeight: 280)
    }

    // MARK: Resize Handles

    private var resizeHandles: some View {
        ZStack {
            resizeCorner(.nw, alignment: .topLeading)
            resizeCorner(.ne, alignment: .topTrailing)
            resizeCorner(.sw, alignment: .bottomLeading)
            resizeCorner(.se, alignment: .bottomTrailing)
        }
    }

    private func resizeCorner(_ edge: FloatingPanelController.ResizeEdge, alignment: Alignment) -> some View {
        Color.clear
            .frame(width: 14, height: 14)
            .contentShape(Rectangle())
            .gesture(dragGesture(edge: edge))
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: alignment)
    }

    // MARK: Gestures

    private func dragGesture(edge: FloatingPanelController.ResizeEdge?) -> some Gesture {
        DragGesture(minimumDistance: 3, coordinateSpace: .global)
            .onChanged { _ in
                controller.beginDragIfNeeded(edge: edge)
                controller.updateDrag()
            }
            .onEnded { _ in
                controller.endDrag()
                _ = controller.consumeDragMoved()
            }
    }

    private func dragOrTapGesture(edge: FloatingPanelController.ResizeEdge?, onTap: @escaping () -> Void) -> some Gesture {
        DragGesture(minimumDistance: 0, coordinateSpace: .global)
            .onChanged { _ in
                controller.beginDragIfNeeded(edge: edge)
                controller.updateDrag()
            }
            .onEnded { _ in
                controller.endDrag()
                if !controller.consumeDragMoved() {
                    onTap()
                }
            }
    }
}
