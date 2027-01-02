import NexClientKit
import SwiftUI

struct FloatingRing: View {
    let value: Double?
    var width: CGFloat = 3.2

    private var tint: Color {
        guard let value else { return Theme.nexAgentMuted }
        if value <= 5 { return Color(red: 0.89, green: 0.32, blue: 0.28) }
        if value <= 25 { return Color(red: 0.91, green: 0.60, blue: 0.18) }
        return Color(red: 0.09, green: 0.71, blue: 0.52)
    }

    var body: some View {
        ZStack {
            if let value {
                Circle().strokeBorder(value <= 5 ? tint.opacity(0.35) : Theme.nexAgentBorder, lineWidth: width)
                if value > 0 {
                    Circle().inset(by: width / 2).trim(from: 0, to: min(1, value / 100))
                        .stroke(tint, style: StrokeStyle(lineWidth: width, lineCap: .round))
                        .rotationEffect(.degrees(-90))
                }
            } else {
                Circle().strokeBorder(tint.opacity(0.6), style: StrokeStyle(lineWidth: width, dash: [width, width]))
            }
        }.padding(0.5).allowsHitTesting(false).accessibilityHidden(true)
    }
}

struct FloatingHoverCard: View {
    let controller: FloatingPanelController
    @AppStorage(AppAppearance.storageKey) private var appearanceRaw = AppAppearance.system.rawValue

    var body: some View {
        let rows = FloatingRows(controller)
        let usage = controller.preferences.usage
        VStack(spacing: 0) {
            if !rows.available {
                HStack(spacing: 12) {
                    Text(rows.summary).foregroundStyle(Theme.nexAgentMuted)
                    if rows.disconnected {
                        Button("重新连接") {
                            controller.agents?.reconnect(force: true)
                            Task { await controller.agents?.refresh() }
                        }.buttonStyle(.plain).foregroundStyle(Theme.nexAgentAccent)
                    }
                }.frame(height: 48)
            } else {
                if usage { metrics }
                if !rows.waiting.isEmpty {
                    tasks(rows.waiting, waiting: true).padding(.top, 6).padding(.bottom, 3)
                }
                if !rows.running.isEmpty {
                    HStack(spacing: 7) {
                        Circle().fill(Theme.success).frame(width: 7, height: 7)
                        Text("进行中 \(rows.running.count)").foregroundStyle(Theme.nexAgentMuted)
                        Spacer()
                    }
                    .padding(.horizontal, 16).padding(.top, 9).padding(.bottom, 4)
                    tasks(rows.running, waiting: false).padding(.bottom, 6)
                }
                if let first = rows.unread.first {
                    Divider()
                    Button { controller.openChat(first.key) } label: {
                        HStack(spacing: 7) {
                            Circle().fill(Color.blue).frame(width: 7, height: 7)
                            Text("\(rows.unread.count) 未读").foregroundStyle(Theme.nexAgentAccent)
                            Text(title(first)).lineLimit(1).foregroundStyle(Theme.nexAgentMuted)
                            Spacer(minLength: 0)
                            Image(systemName: "chevron.right").foregroundStyle(Theme.nexAgentAccent)
                        }.padding(.horizontal, 14).frame(height: 36).contentShape(Rectangle())
                    }.buttonStyle(.plain)
                } else if !usage && rows.waiting.isEmpty && rows.running.isEmpty {
                    Text("暂无进行中的任务").foregroundStyle(Theme.nexAgentMuted).frame(height: 48)
                }
            }
        }
        .font(Theme.font(12, weight: .medium))
        .frame(width: 280)
        .background(Theme.nexAgentCanvas)
        .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(Theme.nexAgentBorder))
        .shadow(color: .black.opacity(0.18), radius: 4, y: 2)
        .padding(6)
        .fixedSize()
        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { controller.resizeHover(height: $0) }
        .contentShape(Rectangle())
        .onHover { controller.setDockHover($0, card: true) }
        .preferredColorScheme((AppAppearance(rawValue: appearanceRaw) ?? .system).colorScheme)
    }

    private var metrics: some View {
        let prefs = controller.preferences
        let accounts = controller.usage.accounts
        let scope = controller.workspace?.agentWorkspaceScope
        let selected = prefs.selected(in: accounts, scope: scope)
        let title = selected?.title ?? (accounts.isEmpty && prefs.account(for: scope).isEmpty ? "暂无额度数据" : "请选择额度账号")
        let live = selected?.live == true ? selected : nil
        return HStack(spacing: 0) {
            metric("今日 Token", text: controller.usage.tokens)
                .help(prefs.local ? "本机" : "全部设备")
            Divider().frame(height: 30)
            quotaMetric("每周剩余", window: live?.weekly, ring: prefs.weekly, title: title)
            Divider().frame(height: 30)
            quotaMetric("5 小时剩余", window: live?.fiveHour, ring: !prefs.weekly, title: title)
        }
        .padding(.horizontal, 4).frame(height: 58)
        .background(Theme.nexAgentInset)
    }

    private func quotaMetric(_ label: String, window: AgentQuotaWindowInfo?, ring: Bool, title: String) -> some View {
        let value = window?.remainingPercent
        return metric(label, text: FloatingUsage.percent(value), ring: ring, value: value)
            .help(title + (window?.resetsIn.map { " · \($0) 后重置" } ?? ""))
    }

    private func metric(_ label: String, text: String, ring: Bool = false, value: Double? = nil) -> some View {
        VStack(spacing: 3) {
            Text(label).font(Theme.font(11.5)).foregroundStyle(Theme.nexAgentMuted)
            HStack(spacing: 4) {
                if ring { FloatingRing(value: value, width: 1.8).frame(width: 14, height: 14) }
                Text(text).font(Theme.font(15, weight: .semibold).monospacedDigit()).foregroundStyle(Theme.nexAgentInk)
            }
        }.lineLimit(1).frame(maxWidth: .infinity)
    }

    private func title(_ row: CliSession) -> String {
        controller.agents?.displayTitle(for: row) ?? row.key
    }

    private func tasks(_ sessions: [CliSession], waiting: Bool) -> some View {
        ScrollView {
            LazyVStack(spacing: 0) {
                ForEach(sessions) { row in
                    FloatingTaskRow(session: row, waiting: waiting, title: title(row), controller: controller)
                }
            }
        }
        .scrollBounceBehavior(.basedOnSize)
        .frame(height: CGFloat(min(sessions.count, waiting ? 2 : 3)) * 52)
        .padding(.horizontal, 6)
    }
}

private struct FloatingTaskRow: View {
    let session: CliSession
    let waiting: Bool
    let title: String
    let controller: FloatingPanelController
    @State private var hovered = false

    private var status: String {
        if let attention = controller.agents?.attention(for: session.key),
           case .tag(let label, _) = CliAttention.badge(for: attention) { return label }
        return CliSessions.statusLabel(session)
    }

    var body: some View {
        Button { controller.openChat(session.key) } label: {
            HStack(spacing: 10) {
                if waiting {
                    Image(systemName: "exclamationmark.circle").font(.system(size: 17)).foregroundStyle(Theme.approval)
                } else {
                    AgentEngineIcon(engine: session.engine, size: 22, showStatusDot: false).frame(width: 30)
                }
                VStack(alignment: .leading, spacing: 3) {
                    Text(title).font(Theme.font(13, weight: .semibold))
                        .foregroundStyle(waiting ? Theme.approval : Theme.nexAgentInk)
                    Text("\(agentName(session.engine)) · \(status)").font(Theme.font(11.5))
                        .foregroundStyle(Theme.nexAgentMuted)
                }.frame(maxWidth: .infinity, alignment: .leading).lineLimit(1)
                Image(systemName: "chevron.right").foregroundStyle(Theme.nexAgentMuted)
            }
            .padding(.horizontal, 9).frame(height: 52)
            .background(hovered ? Theme.nexAgentInset : waiting ? Color.orange.opacity(0.1) : .clear,
                        in: RoundedRectangle(cornerRadius: 11, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovered = $0 }
        .help(title)
    }
}
