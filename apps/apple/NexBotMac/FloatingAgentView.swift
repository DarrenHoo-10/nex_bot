import AppKit
import SwiftUI
import NexClientKit

/// Root SwiftUI view hosted inside `FloatingNSPanel`. Renders the compact orb,
/// hover/pinned status bar, session list, or compact `AgentSessionDetail` chat.
struct FloatingAgentView: View {
    let controller: FloatingPanelController
    private static let maxRecent = 10

    var body: some View {
        let agents = controller.agents
        let countedKeys = agents?.attentionCountedKeys ?? []
        let unreadKeys = agents?.attentionUnreadKeys ?? []
        var waiting: [CliSession] = [], running: [CliSession] = []
        var unread: [CliSession] = [], recent: [CliSession] = []
        // Partition once in recency order so the orb, bar and list use the same counts.
        for session in controller.visibleSessions() {
            let shown = CliSessions.asked(session, pending: agents?.pendingCount(for: session.key) ?? 0)
            let tone = CliSessions.tone(shown)
            if countedKeys.contains(session.key) || tone == .waiting {
                waiting.append(shown)
            } else if tone == .running {
                running.append(shown)
            } else if unreadKeys.contains(session.key) {
                unread.append(shown)
            } else if recent.count < Self.maxRecent {
                recent.append(shown)
            }
        }
        return FloatingAgentContent(
            controller: controller,
            waiting: waiting.sorted(by: CliSessions.fixedOrderPrecedes),
            running: running.sorted(by: CliSessions.fixedOrderPrecedes),
            unread: unread, recent: recent
        )
    }
}

private struct FloatingAgentContent: View {
    let controller: FloatingPanelController
    let waiting, running, unread, recent: [CliSession]
    @AppStorage(AppAppearance.storageKey) private var appearanceRaw = AppAppearance.system.rawValue

    private var colorScheme: ColorScheme? {
        (AppAppearance(rawValue: appearanceRaw) ?? .system).colorScheme
    }

    private var disconnected: Bool {
        guard let agents = controller.agents else { return true }
        if agents.loadError != nil { return true }
        switch agents.link {
        case .reconnecting, .closed: return true
        default: return false
        }
    }

    private var loaded: Bool { controller.agents?.loaded ?? false }
    private var badgeCount: Int { waiting.count + unread.count }
    private var shortcutHint: String { controller.hasToggleHotKey ? " (⌥Q)" : "" }

    private var summaryText: String {
        if controller.agents?.loadError != nil { return "读取失败" }
        if disconnected { return "正在重连" }
        if !loaded { return "连接中…" }
        var parts: [String] = []
        if !waiting.isEmpty { parts.append("\(waiting.count) 等你处理") }
        if !unread.isEmpty { parts.append("\(unread.count) 未读") }
        parts.append("\(running.count) 进行中")
        return parts.joined(separator: "，")
    }

    private var computedBarWidth: CGFloat {
        if disconnected || !loaded { return 172 }
        return 152 + (waiting.isEmpty ? 0 : 88) + (unread.isEmpty ? 0 : 68)
    }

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
            case .bar:
                barView
            case .list, .chat:
                expandedPanel
            }
        }
        .padding(outerInsets)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .clipped()
        .preferredColorScheme(colorScheme)
        .onChange(of: computedBarWidth, initial: true) { _, next in
            controller.barWidth = next
        }
        .onChange(of: badgeCount, initial: true) { _, count in
            controller.hasAlert = count > 0
        }
        .onKeyPress(.escape) {
            controller.handleEscape()
            return .handled
        }
    }

    // MARK: Compact Orb & Bar

    private var orbView: some View {
        let size = FloatingPanelController.orbSize
        let tucked = controller.edgeDocked && controller.tucked && !controller.isDragging
        let hideShift = size - FloatingPanelController.peekWidth
        let offsetX: CGFloat = if tucked {
            controller.dockOnRight ? hideShift : -hideShift
        } else if controller.edgeDocked && !controller.isDragging {
            controller.dockOnRight ? -6 : 6
        } else {
            0
        }
        let innerR: CGFloat = size / 2
        let outerR: CGFloat = tucked ? 12 : size / 2
        let pillShape = UnevenRoundedRectangle(
            cornerRadii: .init(
                topLeading: controller.dockOnRight ? innerR : outerR,
                bottomLeading: controller.dockOnRight ? innerR : outerR,
                bottomTrailing: controller.dockOnRight ? outerR : innerR,
                topTrailing: controller.dockOnRight ? outerR : innerR
            ),
            style: .continuous
        )

        return ZStack(alignment: .topTrailing) {
            pillShape
                .fill(.regularMaterial)
                .overlay(pillShape.fill(Theme.nexAgentCanvas.opacity(0.62)))
                .overlay(pillShape.strokeBorder(Theme.nexAgentBorder, lineWidth: 1))
                .overlay { BrandMark(size: 36) }
                .frame(width: size, height: size)
                .shadow(color: Color.black.opacity(tucked ? 0.14 : 0.22), radius: tucked ? 4 : 7, y: tucked ? 2 : 3)

            if badgeCount > 0 {
                Text(badgeCount > 99 ? "99+" : "\(badgeCount)")
                    .font(Theme.font(12, weight: .semibold).monospacedDigit())
                    .foregroundStyle(Theme.onInk)
                    .padding(.horizontal, badgeCount > 9 ? 5 : 0)
                    .frame(minWidth: 19, minHeight: 19)
                    .background(Theme.approval, in: Capsule())
                    .overlay(Capsule().strokeBorder(Theme.nexAgentCanvas, lineWidth: 1.5))
                    .offset(x: 2, y: -2)
            } else if disconnected {
                Circle()
                    .fill(Theme.nexAgentMuted)
                    .frame(width: 10, height: 10)
                    .overlay(Circle().strokeBorder(Theme.nexAgentCanvas, lineWidth: 1.5))
                    .offset(x: 0, y: 0)
            }
        }
        .contentShape(pillShape)
        .opacity(tucked ? 0.84 : 1)
        .offset(x: offsetX)
        .animation(controller.isDragging ? nil : .spring(response: 0.30, dampingFraction: 0.80), value: tucked)
        .animation(controller.isDragging ? nil : .spring(response: 0.30, dampingFraction: 0.80), value: controller.edgeDocked)
        .help("打开悬浮窗\(shortcutHint) · 右键设置")
        .onHover { controller.setDockHover($0) }
        .gesture(dragOrTapGesture(edge: nil) {
            if controller.consumeRevealClick() {
                controller.revealFromEdge()
            } else {
                controller.openChat(waiting.first?.key ?? unread.first?.key)
            }
        })
        .contextMenu { dockContextMenu }
    }

    private var barView: some View {
        HStack(spacing: 8) {
            if controller.dockOnRight {
                barChevron
                barStats
                BrandMark(size: 26)
            } else {
                BrandMark(size: 26)
                barStats
                barChevron
            }
        }
        .padding(.horizontal, 12)
        .frame(maxWidth: .infinity)
        .frame(height: FloatingPanelController.barHeight)
        .background(.regularMaterial, in: Capsule())
        .background(Theme.nexAgentCanvas.opacity(0.72), in: Capsule())
        .overlay(Capsule().strokeBorder(Theme.nexAgentBorder, lineWidth: 1))
        .shadow(color: Color.black.opacity(0.20), radius: 7, y: 3)
        .contentShape(Capsule())
        .help("会话列表 · 右键设置")
        .onHover { controller.setDockHover($0) }
        .gesture(dragOrTapGesture(edge: nil) { controller.showList() })
        .contextMenu { dockContextMenu }
    }

    private var barChevron: some View {
        Image(systemName: controller.dockOnRight ? "chevron.left" : "chevron.right")
            .font(.system(size: 12, weight: .semibold))
            .foregroundStyle(Theme.nexAgentMuted)
    }

    private var barStats: some View {
        HStack(spacing: 8) {
            if disconnected || !loaded {
                Text(summaryText)
                    .font(Theme.font(12.5, weight: .medium))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .lineLimit(1)
            } else {
                if !waiting.isEmpty {
                    Text("\(waiting.count) 等你处理")
                        .font(Theme.font(12.5, weight: .semibold).monospacedDigit())
                        .foregroundStyle(Theme.approval)
                        .lineLimit(1)
                    Rectangle()
                        .fill(Theme.nexAgentBorder)
                        .frame(width: 1, height: 13)
                }
                if !unread.isEmpty {
                    Text("\(unread.count) 未读")
                        .font(Theme.font(12.5, weight: .medium).monospacedDigit())
                        .foregroundStyle(Theme.nexAgentAccent)
                        .lineLimit(1)
                    Rectangle()
                        .fill(Theme.nexAgentBorder)
                        .frame(width: 1, height: 13)
                }
                Text("\(running.count) 进行中")
                    .font(Theme.font(12.5, weight: .medium).monospacedDigit())
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
            }
        }
        .frame(maxWidth: .infinity)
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
        let title = active.flatMap { controller.agents?.displayTitle(for: $0) } ?? "选择会话"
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
                        BrandMark(size: 26)
                        if badgeCount > 0 {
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
                                .help(active != nil ? title : (hasSelected ? "返回会话" : "选择会话"))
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
                .help(active != nil ? title : (hasSelected ? "返回会话" : "选择会话"))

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

    @ViewBuilder
    private var dockContextMenu: some View {
        Button {
            controller.togglePermanentBar()
        } label: {
            if controller.permanentBar {
                Label("常驻状态条", systemImage: "checkmark")
            } else {
                Text("常驻状态条")
            }
        }
        Button("会话列表") { controller.showList() }
        Button("打开 NexBot") { controller.showMainWindow(closeFloat: true) }
        Divider()
        Button("关闭悬浮窗") { controller.close() }
    }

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
