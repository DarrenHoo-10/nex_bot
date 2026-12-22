import SwiftUI
import NexClientKit

/// Recommendation (`ask.choice`) and connection request (`ask.connect`) cards rendered under a NexBot reply
/// (docs/plans/2026-12-16-tone-ui-redesign.md §11.11–11.12).
/// `answer` is the user's next message after this reply (`nil` while there is none): once non-nil,
/// all cards settle and any picked choice is marked. Multiple connection requests stack until expanded.
struct AskCardsView: View {
    let asks: [TaskAsk]
    let answer: String?
    let busy: Bool
    /// Sends the answer as the owner's next message; false when it was not sent.
    let onAnswer: (String) async -> Bool
    var onAskReply: ((TaskAskReply) async -> Void)? = nil
    let onConnect: (TaskAskConnectDestination) -> Void

    private var choices: [(id: String, title: String, options: [AskOption], note: String?)] {
        asks.compactMap { ask in
            guard case .choice(let title, let options, let note) = ask.payload, !options.isEmpty else { return nil }
            return (ask.id, title, options, note)
        }
    }

    private var connects: [(id: String, tool: String, note: String, sources: [String])] {
        asks.compactMap { ask in
            guard case .connect(let tool, let note, let sources) = ask.payload else { return nil }
            return (ask.id, tool, note, sources)
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            ForEach(choices, id: \.id) { item in
                ChoiceAskCard(
                    title: item.title,
                    options: item.options,
                    note: item.note,
                    answer: answer,
                    busy: busy,
                    onAnswer: onAnswer,
                    onExit: { action in await onAskReply?(TaskAskReply(id: item.id, action: action)) }
                )
            }
            if !connects.isEmpty {
                ConnectAskStack(
                    connects: connects,
                    answer: answer,
                    busy: busy,
                    onAnswer: onAnswer,
                    onConnect: onConnect
                )
            }
        }
        .frame(maxWidth: 460, alignment: .leading)
        .padding(.top, 6)
    }
}

/// Resolves the owner's next message after `message`, settling any ask cards once the user has replied.
func nextUserAnswer(
    after message: AgentMessage,
    in messages: [AgentMessage],
    optimistic: [OptimisticMessage]
) -> String? {
    guard !message.asks.isEmpty else { return nil }
    if let index = messages.firstIndex(where: { $0.id == message.id }) {
        if let reply = messages[(index + 1)...].first(where: \.isFromUser) {
            return reply.content
        }
    }
    return optimistic.first?.text
}

private enum AskPalette {
    static let done = Theme.done
    static let inkPrimary = Theme.primary
    static let onInkPrimary = Theme.primaryForeground
    static let trough = Theme.secondary
}

// MARK: - Recommendation card (ask.choice)

private struct ChoiceAskCard: View {
    let title: String
    let options: [AskOption]
    let note: String?
    let answer: String?
    let busy: Bool
    /// Sends the answer as the owner's next message; false when it was not sent.
    let onAnswer: (String) async -> Bool
    let onExit: (TaskAskReply.Action) async -> Void
    @State private var picked: String?

    private var chosen: String? {
        if let picked { return picked }
        guard let trimmed = answer?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty else { return nil }
        return options.first(where: { TaskAsk.choiceAnswer($0.label) == trimmed })?.label
    }

    private var settled: Bool { answer != nil || picked != nil }

    var body: some View {
        let best = options[0]
        let others = Array(options.dropFirst())
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 7) {
                Image(systemName: "sparkles")
                    .font(.system(size: 13))
                    .foregroundStyle(Theme.muted)
                    .accessibilityHidden(true)
                Text(title)
                    .font(Theme.font(13.5, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
                    .fixedSize(horizontal: false, vertical: true)
            }

            bestOptionRow(best)

            if let note, !note.isEmpty {
                Text(note)
                    .font(Theme.font(12.5))
                    .foregroundStyle(Theme.muted)
                    .lineSpacing(2)
                    .fixedSize(horizontal: false, vertical: true)
            }

            if !others.isEmpty {
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(Array(others.enumerated()), id: \.offset) { _, option in
                        otherOptionRow(option)
                    }
                }
                .toneGlideContainer(fill: Theme.wash, cornerRadius: 10)
                .accessibilityElement(children: .contain)
                .accessibilityLabel("其他方案")
            }
            #if os(iOS)
            if !settled {
                HStack(spacing: 16) {
                    Button("先聊两句") { Task { await onExit(.discuss) } }
                    Button("跳过") { Task { await onExit(.skip) } }
                        .accessibilityHint("按你的判断继续")
                }
                .buttonStyle(.plain)
                .font(Theme.font(12.5, weight: .medium))
                .foregroundStyle(Theme.muted)
                .frame(minHeight: 44)
                .disabled(busy)
            }
            #endif
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous))
        .accessibilityElement(children: .contain)
        .accessibilityLabel("推荐：\(title)")
    }

    private func bestOptionRow(_ option: AskOption) -> some View {
        let isChosen = chosen == option.label
        return Button { pick(option.label) } label: {
            HStack(alignment: .center, spacing: 10) {
                VStack(alignment: .leading, spacing: 3) {
                    Text("推荐")
                        .font(Theme.font(11, weight: .medium))
                        .foregroundStyle(AskPalette.onInkPrimary)
                        .padding(.horizontal, 7)
                        .padding(.vertical, 2)
                        .background(AskPalette.inkPrimary, in: Capsule())
                    Text(option.label)
                        .font(Theme.font(14, weight: .semibold))
                        .foregroundStyle(Theme.foreground)
                        .fixedSize(horizontal: false, vertical: true)
                    if let detail = option.detail {
                        Text(detail)
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.muted)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)

                if isChosen {
                    Image(systemName: "checkmark")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(AskPalette.done)
                        .accessibilityLabel("已选")
                } else if !settled {
                    Text("选这个")
                        .font(Theme.font(12.5, weight: .medium))
                        .foregroundStyle(AskPalette.onInkPrimary)
                        .padding(.horizontal, 11)
                        .frame(height: 28)
                        .background(AskPalette.inkPrimary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 11)
            .background(AskPalette.trough, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.foreground.opacity(0.16), lineWidth: 1))
            .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
        #if os(macOS)
        .buttonStyle(TonePressStyle(.row))
        #else
        .buttonStyle(.plain)
        #endif
        .disabled(settled || busy)
        .opacity(settled && !isChosen ? 0.55 : 1)
    }

    private func otherOptionRow(_ option: AskOption) -> some View {
        let isChosen = chosen == option.label
        return Button { pick(option.label) } label: {
            HStack(alignment: .center, spacing: 10) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(option.label)
                        .font(Theme.font(13.5, weight: .medium))
                        .foregroundStyle(Theme.foreground)
                        .fixedSize(horizontal: false, vertical: true)
                    if let detail = option.detail {
                        Text(detail)
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.muted)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)

                if isChosen {
                    Image(systemName: "checkmark")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(AskPalette.done)
                        .accessibilityLabel("已选")
                } else if !settled {
                    Image(systemName: "chevron.right")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(Theme.muted)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
            .background(isChosen ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
        #if os(macOS)
        .buttonStyle(TonePressStyle(.row))
        #else
        .buttonStyle(.plain)
        #endif
        .toneGlideItem(id: option.label, suppressed: settled || busy || isChosen)
        .disabled(settled || busy)
        .opacity(settled && !isChosen ? 0.55 : 1)
    }

    private func pick(_ label: String) {
        guard !settled, !busy else { return }
        picked = label
        Task {
            let sent = await onAnswer(TaskAsk.choiceAnswer(label))
            if !sent { picked = nil }
        }
    }
}

// MARK: - Connection request stack (ask.connect)

private struct ConnectAskStack: View {
    let connects: [(id: String, tool: String, note: String, sources: [String])]
    let answer: String?
    let busy: Bool
    /// Sends the answer as the owner's next message; false when it was not sent.
    let onAnswer: (String) async -> Bool
    let onConnect: (TaskAskConnectDestination) -> Void
    @State private var expanded = false

    private var isStacked: Bool { !expanded && connects.count > 1 }
    private var behindCount: Int { min(connects.count - 1, 2) }

    var body: some View {
        let shown = isStacked ? Array(connects.prefix(1)) : connects
        VStack(alignment: .leading, spacing: 6) {
            ZStack(alignment: .bottom) {
                if isStacked {
                    if behindCount >= 2 {
                        stackEdge(inset: 20, offsetY: 12)
                    }
                    stackEdge(inset: 10, offsetY: 6)
                }
                VStack(alignment: .leading, spacing: 10) {
                    ForEach(shown, id: \.id) { item in
                        ConnectAskCard(
                            tool: item.tool,
                            note: item.note,
                            sources: item.sources,
                            answer: answer,
                            busy: busy,
                            onAnswer: onAnswer,
                            onConnect: onConnect
                        )
                    }
                }
            }
            .padding(.bottom, isStacked ? CGFloat(behindCount * 6) : 0)

            if isStacked {
                Button {
                    withAnimation(.easeOut(duration: 0.2)) { expanded = true }
                } label: {
                    Text("还有 \(connects.count - 1) 个连接请求")
                        .font(Theme.font(12.5))
                        .foregroundStyle(Theme.muted)
                        .padding(.horizontal, 8)
                        .frame(height: 26)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
    }

    private func stackEdge(inset: CGFloat, offsetY: CGFloat) -> some View {
        RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous)
            .fill(Theme.card)
            .overlay(RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous).strokeBorder(Theme.hairline, lineWidth: 0.5))
            .frame(height: 28)
            .padding(.horizontal, inset)
            .offset(y: offsetY)
            .shadow(color: Theme.shadowInk.opacity(0.05), radius: 6, y: 2)
            .allowsHitTesting(false)
    }
}

private struct ConnectAskCard: View {
    let tool: String
    let note: String
    let sources: [String]
    let answer: String?
    let busy: Bool
    /// Sends the answer as the owner's next message; false when it was not sent.
    let onAnswer: (String) async -> Bool
    let onConnect: (TaskAskConnectDestination) -> Void
    @State private var visited = false
    @State private var replied = false

    private var settled: Bool { answer != nil || replied }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                Image(systemName: "powerplug")
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(Theme.foreground)
                    .frame(width: 24, height: 24)
                    .background(AskPalette.trough, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 7, style: .continuous).strokeBorder(Theme.borderStrong, lineWidth: 0.5))
                    .accessibilityHidden(true)
                Text("需要连接 \(tool)")
                    .font(Theme.font(13.5, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
            }

            if !note.isEmpty {
                Text(note)
                    .font(Theme.font(12.5))
                    .foregroundStyle(Theme.muted)
                    .lineSpacing(2)
                    .fixedSize(horizontal: false, vertical: true)
            }

            if !sources.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(Array(sources.enumerated()), id: \.offset) { _, source in
                        Text(source)
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.foreground)
                            .lineLimit(1)
                            .truncationMode(.tail)
                            .padding(.horizontal, 9)
                            .padding(.vertical, 5)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(AskPalette.trough, in: UnevenRoundedRectangle(topLeadingRadius: 0, bottomLeadingRadius: 0, bottomTrailingRadius: 6, topTrailingRadius: 6))
                            .overlay(alignment: .leading) {
                                Rectangle().fill(Theme.foreground.opacity(0.22)).frame(width: 2)
                            }
                    }
                }
                .accessibilityElement(children: .contain)
                .accessibilityLabel("依据")
            }

            if !settled {
                HStack(spacing: 6) {
                    Spacer(minLength: 0)
                    Button { reply(TaskAsk.connectDeclineAnswer(tool)) } label: {
                        Text("不用了")
                            .font(Theme.font(12.5, weight: .medium))
                            .foregroundStyle(Theme.muted)
                            .padding(.horizontal, 12)
                            .frame(height: 30)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .disabled(busy)

                    if visited {
                        Button { reply(TaskAsk.connectReadyAnswer(tool)) } label: {
                            Text("连好了，继续")
                                .font(Theme.font(12.5, weight: .medium))
                                .foregroundStyle(AskPalette.onInkPrimary)
                                .padding(.horizontal, 12)
                                .frame(height: 30)
                                .background(AskPalette.inkPrimary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .disabled(busy)
                    } else {
                        Button {
                            visited = true
                            onConnect(TaskAskConnectDestination.destination(for: tool))
                        } label: {
                            Text("去连接")
                                .font(Theme.font(12.5, weight: .medium))
                                .foregroundStyle(AskPalette.onInkPrimary)
                                .padding(.horizontal, 12)
                                .frame(height: 30)
                                .background(AskPalette.inkPrimary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .disabled(busy)
                    }
                }
                .padding(.top, 2)
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous))
        .opacity(settled ? 0.7 : 1)
        .accessibilityElement(children: .contain)
        .accessibilityLabel("需要连接 \(tool)")
    }

    private func reply(_ text: String) {
        guard !settled, !busy else { return }
        replied = true
        Task {
            let sent = await onAnswer(text)
            if !sent { replied = false }
        }
    }
}
