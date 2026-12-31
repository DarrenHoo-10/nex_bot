import SwiftUI
import NexClientKit

// Agent area shared UI components:
// result dot, attention status pill, 16pt Bot avatar, and the session detail dispatch bar.

/// 7pt blue indicator dot for unread (`done`) session results.
struct AgentResultDot: View {
    var body: some View {
        Circle()
            .fill(Theme.attentionDone)
            .frame(width: 7, height: 7)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel("有新结果")
    }
}

/// Renders the attention status badge (capsule tag or 7pt blue dot) for a `CliAttentionView`.
struct AgentAttentionBadgeView: View {
    let view: CliAttentionView
    var asked: Int = 0

    var body: some View {
        switch CliAttention.badge(for: view, asked: asked) {
        case .tag(let text, let tone):
            let style = colors(for: tone)
            Text(text)
                .font(Theme.font(11, weight: .medium))
                .foregroundStyle(style.fg)
                .padding(.horizontal, 8)
                .padding(.vertical, 2)
                .background(style.bg, in: Capsule())
                .lineLimit(1)
        case .doneDot:
            AgentResultDot()
        case nil:
            EmptyView()
        }
    }

    private func colors(for tone: CliAttentionTone) -> (fg: Color, bg: Color) {
        switch tone {
        case .danger: (Theme.danger, Theme.danger.opacity(0.14))
        case .warn: (Theme.approval, Theme.approval.opacity(0.14))
        case .done: (Theme.attentionDone, Theme.attentionDone.opacity(0.14))
        case .success: (Theme.success, Theme.success.opacity(0.14))
        case .bot: (Theme.nexAgentInk, Theme.nexAgentInset)
        case .muted: (Theme.nexAgentMuted, Theme.nexAgentInset)
        }
    }
}

/// 16pt avatar of the Bot that dispatched work to a session.
struct AgentSmallBotAvatar: View {
    let botId: String
    let name: String
    let bots: [Bot]

    private var bot: Bot? { bots.first { $0.id == botId } }
    private var initial: String {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.first.map(String.init) ?? "?"
    }

    var body: some View {
        Group {
            if let bot {
                AgentAvatar(appearance: .of(bot, in: bots), size: 16)
            } else {
                Circle()
                    .fill(Theme.nexAgentSoft)
                    .overlay {
                        Text(initial)
                            .font(Theme.font(10, weight: .medium))
                            .foregroundStyle(Theme.nexAgentInk)
                    }
                    .frame(width: 16, height: 16)
            }
        }
        .frame(width: 16, height: 16)
        .fixedSize()
        .accessibilityHidden(true)
    }
}

/// Top bar of `AgentSessionDetail`, shown only for an open dispatch: dispatching Bot, title, status,
/// 完成标准, the `decide` question with 去回复, and 取消派活.
struct AgentDispatchBar: View {
    let view: CliAttentionView
    let dispatch: CliAttentionDispatch
    let asked: Int
    let bots: [Bot]
    let onOpenBot: (String) -> Void
    let onCancelDispatch: () -> Void

    @State private var criteriaExpanded = false
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    #endif

    private var botName: String {
        bots.first(where: { $0.id == dispatch.botId })?.name ?? dispatch.botId
    }

    private var isCompact: Bool {
        #if os(iOS)
        return horizontalSizeClass == .compact
        #else
        return false
        #endif
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if isCompact {
                compactBar
            } else {
                wideBar
            }

            if criteriaExpanded, !dispatch.doneWhen.isEmpty {
                VStack(alignment: .leading, spacing: 3) {
                    ForEach(Array(dispatch.doneWhen.enumerated()), id: \.offset) { _, item in
                        HStack(alignment: .top, spacing: 6) {
                            Text("•")
                                .font(Theme.font(12))
                                .foregroundStyle(Theme.nexAgentMuted)
                            Text(item)
                                .font(Theme.font(12.5))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                    }
                }
                .padding(.leading, 22)
            }

            if view.phase == .decide || dispatch.status == .needsUser {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    if let question = dispatch.question?.trimmingCharacters(in: .whitespacesAndNewlines), !question.isEmpty {
                        Text(question)
                            .font(Theme.font(13))
                            .foregroundStyle(Theme.nexAgentInk)
                            .lineLimit(3)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    Spacer(minLength: 4)
                    Button("去回复") {
                        onOpenBot(dispatch.botId)
                    }
                    .font(Theme.font(13, weight: .medium))
                    .foregroundStyle(Theme.nexAgentAccent)
                    .buttonStyle(.plain)
                    .fixedSize()
                }
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 7)
        .background(Theme.nexAgentSurface)
        .overlay(alignment: .bottom) {
            Rectangle().fill(Theme.nexAgentBorder).frame(height: 1)
        }
        .onChange(of: dispatch.id) { _, _ in criteriaExpanded = false }
        .onChange(of: view.key) { _, _ in criteriaExpanded = false }
    }

    private var botButton: some View {
        Button {
            onOpenBot(dispatch.botId)
        } label: {
            HStack(spacing: 6) {
                AgentSmallBotAvatar(botId: dispatch.botId, name: botName, bots: bots)
                Text(botName)
                    .font(Theme.font(13, weight: .medium))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(botName)
    }

    private var criteriaButton: some View {
        Button {
            criteriaExpanded.toggle()
        } label: {
            Text("完成标准")
                .font(Theme.font(12.5, weight: .medium))
                .foregroundStyle(Theme.nexAgentAccent)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .fixedSize()
        .accessibilityAddTraits(criteriaExpanded ? .isSelected : [])
    }

    private var moreMenu: some View {
        Menu {
            Button(role: .destructive) {
                onCancelDispatch()
            } label: {
                Label("取消派活", systemImage: "xmark.circle")
            }
        } label: {
            Image(systemName: "ellipsis")
                .font(.system(size: 13))
                .foregroundStyle(Theme.nexAgentMuted)
                .frame(width: 26, height: 24)
                .contentShape(Rectangle())
        }
        #if os(macOS)
        .menuStyle(.borderlessButton)
        .menuIndicator(.hidden)
        .fixedSize()
        #endif
        .accessibilityLabel("派活操作")
    }

    private var wideBar: some View {
        HStack(spacing: 6) {
            botButton
                .layoutPriority(1)
            if !dispatch.title.isEmpty {
                Text("· \(dispatch.title)")
                    .font(Theme.font(13))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .lineLimit(1)
                    .truncationMode(.tail)
                    .help(dispatch.title)
            }
            AgentAttentionBadgeView(view: view, asked: asked)
                .fixedSize()
            if !dispatch.doneWhen.isEmpty {
                criteriaButton
            }
            Spacer(minLength: 4)
            moreMenu
        }
    }

    private var compactBar: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                botButton
                Spacer(minLength: 4)
                AgentAttentionBadgeView(view: view, asked: asked)
                    .fixedSize()
                moreMenu
            }
            if !dispatch.title.isEmpty || !dispatch.doneWhen.isEmpty {
                HStack(spacing: 6) {
                    if !dispatch.title.isEmpty {
                        Text(dispatch.title)
                            .font(Theme.font(12.5))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .lineLimit(1)
                            .truncationMode(.tail)
                    }
                    Spacer(minLength: 4)
                    if !dispatch.doneWhen.isEmpty {
                        criteriaButton
                    }
                }
            }
        }
    }
}
