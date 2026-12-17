import SwiftUI
import NexClientKit

// Agent area phase 2 shared UI components:
// result dot, attention status pill, 16pt Bot owner avatar, Bot picker sheet,
// and the session detail top owner/dispatch bar.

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
        case .bot: (Theme.nexAgentInk, Theme.nexAgentInset)
        case .muted: (Theme.nexAgentMuted, Theme.nexAgentInset)
        }
    }
}

/// 16pt responsible Bot avatar shown after a session title or inside the owner bar.
struct AgentOwnerAvatar: View {
    let botId: String
    let name: String
    let bots: [Bot]

    private var bot: Bot? { bots.first { $0.id == botId } }
    private var label: String { "\(name) 负责" }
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
        .help(label)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(label)
    }
}

/// Sheet for picking the Bot responsible for a CLI session.
struct AgentOwnerPickerSheet: View {
    let title: String
    let bots: [Bot]
    let currentBotId: String?
    let onPick: (Bot) -> Void

    @Environment(\.dismiss) private var dismiss

    private var choices: [Bot] {
        CliAttention.ownerChoices(bots: bots, excluding: currentBotId)
    }

    var body: some View {
        #if os(macOS)
        VStack(spacing: 0) {
            HStack {
                Text(title)
                    .font(Theme.font(14, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                Spacer()
                Button("取消") { dismiss() }
                    .keyboardShortcut(.cancelAction)
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 12)
            Divider().overlay(Theme.nexAgentBorder)
            listContent
        }
        .frame(minWidth: 280, idealWidth: 320, minHeight: 180, idealHeight: 280)
        .background(Theme.nexAgentCanvas)
        #else
        NavigationStack {
            listContent
                .background(Theme.nexAgentCanvas)
                .navigationTitle(title)
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("取消") { dismiss() }
                    }
                }
        }
        .presentationDetents([.medium, .large])
        #endif
    }

    @ViewBuilder
    private var listContent: some View {
        if choices.isEmpty {
            Color.clear.frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            ScrollView {
                LazyVStack(spacing: 2) {
                    ForEach(choices) { bot in
                        Button {
                            onPick(bot)
                            dismiss()
                        } label: {
                            HStack(spacing: 10) {
                                AgentAvatar(appearance: .of(bot, in: bots), size: 22)
                                Text(bot.name)
                                    .font(Theme.font(13.5))
                                    .foregroundStyle(Theme.nexAgentInk)
                                    .lineLimit(1)
                                Spacer(minLength: 4)
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 9)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(.vertical, 6)
                .padding(.horizontal, 6)
            }
        }
    }
}

/// Top bar of `AgentSessionDetail`: responsible Bot, active dispatch title/status/criteria,
/// `decide` question + reply button, and `⋯` actions for reassigning or unlinking.
struct AgentSessionOwnerBar: View {
    let view: CliAttentionView
    let asked: Int
    let bots: [Bot]
    let onOpenBot: (String) -> Void
    let onRequestChangeOwner: () -> Void
    let onUnlink: () -> Void
    var onCancelDispatch: (() -> Void)? = nil

    @State private var criteriaExpanded = false
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    #endif

    private var resolvedOwner: (botId: String, name: String, origin: BotLinkOrigin?)? {
        if let owner = view.owner {
            return (owner.botId, owner.name, owner.origin)
        }
        if let dispatch = view.dispatch {
            let name = bots.first(where: { $0.id == dispatch.botId })?.name ?? dispatch.botId
            return (dispatch.botId, name, nil)
        }
        return nil
    }

    private var hasOwnerChoices: Bool {
        let current = view.owner?.botId ?? view.dispatch?.botId
        return !CliAttention.ownerChoices(bots: bots, excluding: current).isEmpty
    }

    private var canUnlink: Bool {
        guard let owner = view.owner else { return false }
        return owner.origin != .project
    }

    private var isCompact: Bool {
        #if os(iOS)
        return horizontalSizeClass == .compact
        #else
        return false
        #endif
    }

    var body: some View {
        if let owner = resolvedOwner {
            VStack(alignment: .leading, spacing: 6) {
                if isCompact && view.dispatch != nil {
                    compactBar(owner: owner)
                } else {
                    wideBar(owner: owner)
                }

                if criteriaExpanded, let dispatch = view.dispatch, !dispatch.doneWhen.isEmpty {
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

                if view.phase == .decide, let dispatch = view.dispatch {
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        if let question = dispatch.question, !question.isEmpty {
                            Text(question)
                                .font(Theme.font(13))
                                .foregroundStyle(Theme.nexAgentInk)
                                .lineLimit(3)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        Spacer(minLength: 4)
                        Button("去回复") {
                            onOpenBot(owner.botId)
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
            .onChange(of: view.dispatch?.id) { _, _ in criteriaExpanded = false }
            .onChange(of: view.key) { _, _ in criteriaExpanded = false }
        }
    }

    private func ownerButton(_ owner: (botId: String, name: String, origin: BotLinkOrigin?)) -> some View {
        Button {
            onOpenBot(owner.botId)
        } label: {
            HStack(spacing: 6) {
                AgentOwnerAvatar(botId: owner.botId, name: owner.name, bots: bots)
                Text("\(owner.name) 负责")
                    .font(Theme.font(13, weight: .medium))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help("\(owner.name) 负责")
    }

    private func criteriaButton(_ dispatch: CliAttentionDispatch) -> some View {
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
            Button {
                onRequestChangeOwner()
            } label: {
                Label("改由…负责", systemImage: "person.crop.circle")
            }
            .disabled(!hasOwnerChoices)

            if canUnlink {
                Button {
                    onUnlink()
                } label: {
                    Label("取消关联", systemImage: "link.badge.minus")
                }
            }

            if view.dispatch != nil, let onCancelDispatch {
                Divider()
                Button(role: .destructive) {
                    onCancelDispatch()
                } label: {
                    Label("取消派活", systemImage: "xmark.circle")
                }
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
        .accessibilityLabel("会话操作")
    }

    private func wideBar(owner: (botId: String, name: String, origin: BotLinkOrigin?)) -> some View {
        HStack(spacing: 6) {
            ownerButton(owner)
                .layoutPriority(1)
            if let dispatch = view.dispatch {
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
                    criteriaButton(dispatch)
                }
            }
            Spacer(minLength: 4)
            moreMenu
        }
    }

    private func compactBar(owner: (botId: String, name: String, origin: BotLinkOrigin?)) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                ownerButton(owner)
                Spacer(minLength: 4)
                AgentAttentionBadgeView(view: view, asked: asked)
                    .fixedSize()
                moreMenu
            }
            if let dispatch = view.dispatch, !dispatch.title.isEmpty || !dispatch.doneWhen.isEmpty {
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
                        criteriaButton(dispatch)
                    }
                }
            }
        }
    }
}
