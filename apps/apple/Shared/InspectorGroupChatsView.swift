import SwiftUI
import NexClientKit

/// Silent right-panel "群聊" section grouped by external group chat (Feishu / WeCom),
/// mirroring `src/personal/components/InspectorGroupChats.tsx`.
struct InspectorGroupChatsView: View {
    let workspace: WorkspaceStore
    let botID: String
    var activeTopicID: String?
    let onOpenTopic: (String) -> Void
    @State private var expanded: [String: Bool] = [:]

    private var groups: [ExternalGroupChat] {
        workspace.conversation(for: botID).externalGroups
    }

    private var switchBlocked: Bool {
        workspace.isTopicSending(botID: botID)
    }

    var body: some View {
        Group {
            if !groups.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    HStack {
                        Text("群聊")
                            .font(Theme.font(11.5, weight: .semibold))
                            .foregroundStyle(Theme.muted)
                        Spacer()
                        Text("\(groups.count) 个群")
                            .font(Theme.font(11.5))
                            .foregroundStyle(Theme.muted)
                            .monospacedDigit()
                    }
                    .padding(.horizontal, 2)
                    .padding(.top, 10)

                    VStack(alignment: .leading, spacing: 6) {
                        ForEach(groups) { group in
                            groupEntry(group)
                        }
                    }
                    .accessibilityLabel("群聊列表")
                }
                .padding(.bottom, 6)
            }
        }
        .task(id: "\(botID):\(workspace.bot(botID)?.topicCount ?? 0):\(workspace.sync?.cursor ?? 0)") {
            guard workspace.connection == .connected else { return }
            let needsDirectory = (workspace.bot(botID)?.topicCount ?? 0) > 0
                || workspace.bot(botID)?.startsNewTopic == true
                || workspace.hasTopics(for: botID)
            guard needsDirectory else { return }
            await workspace.refreshTopics(for: botID)
        }
    }

    @ViewBuilder private func groupEntry(_ group: ExternalGroupChat) -> some View {
        let single = group.topics.count == 1
        let activeTopic = activeTopicID.flatMap { id in group.topics.first { $0.id == id } }
        let isOpen = !single && (expanded[group.id] ?? (activeTopic != nil))
        let singleActive = single && activeTopic != nil
        let multiActive = !single && activeTopic != nil

        VStack(alignment: .leading, spacing: 4) {
            Button {
                if single, let first = group.topics.first {
                    guard !switchBlocked else { return }
                    onOpenTopic(first.id)
                } else {
                    withAnimation(.easeOut(duration: 0.16)) {
                        expanded[group.id] = !isOpen
                    }
                }
            } label: {
                HStack(spacing: 10) {
                    channelIcon(group.channel)
                    VStack(alignment: .leading, spacing: 2) {
                        Text(group.name)
                            .font(Theme.font(13, weight: .semibold))
                            .foregroundStyle(singleActive ? Theme.brandInk : Theme.foreground)
                            .lineLimit(1)
                        Text(group.summaryText)
                            .font(Theme.font(11.5))
                            .foregroundStyle(Theme.muted)
                            .lineLimit(1)
                    }
                    Spacer(minLength: 4)
                    HStack(spacing: 4) {
                        if let at = group.lastActivityAt {
                            Text(TimeFormat.formatShortTime(at))
                                .font(Theme.font(11))
                                .foregroundStyle(Theme.muted)
                                .monospacedDigit()
                        }
                        Image(systemName: single ? "chevron.right" : (isOpen ? "chevron.down" : "chevron.right"))
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(Theme.muted.opacity(0.75))
                    }
                }
                .padding(.horizontal, 11)
                .padding(.vertical, 9)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(
                    singleActive ? Theme.brandSoft : Theme.card,
                    in: RoundedRectangle(cornerRadius: 12, style: .continuous)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .strokeBorder(
                            singleActive
                                ? Theme.brand.opacity(0.42)
                                : multiActive ? Theme.brand.opacity(0.24) : Theme.border,
                            lineWidth: 1
                        )
                )
                .contentShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
            }
            .buttonStyle(.plain)
            .disabled(single && switchBlocked)
            .accessibilityLabel("\(group.name)，\(group.summaryText)")

            if isOpen {
                VStack(alignment: .leading, spacing: 3) {
                    ForEach(group.topics) { topic in
                        subtopicRow(topic)
                    }
                }
                .padding(.leading, 10)
                .overlay(alignment: .leading) {
                    Rectangle()
                        .fill(Theme.border)
                        .frame(width: 1.5)
                        .padding(.vertical, 4)
                }
                .padding(.leading, 14)
            }
        }
    }

    private func channelIcon(_ channel: ExternalGroupChannel) -> some View {
        let tint: Color = switch channel {
        case .feishu: Theme.brand
        case .wecom: Theme.success
        case .other: Theme.muted
        }
        let fill: Color = switch channel {
        case .feishu: Theme.brand.opacity(0.12)
        case .wecom: Theme.successSoft
        case .other: Theme.secondary
        }
        return Image(systemName: "bubble.left.and.bubble.right")
            .font(.system(size: 13, weight: .medium))
            .foregroundStyle(tint)
            .frame(width: 28, height: 28)
            .background(fill, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }

    private func subtopicRow(_ topic: FinanceTopic) -> some View {
        let isInline = topic.isInlineGroup
        let active = topic.id == activeTopicID
        let rowTitle = isInline ? "群内对话" : (topic.title.isEmpty ? "未命名话题" : topic.title)
        let meta = topic.lastActivityAt.map { "\(topic.replyCount) 条 · \(TimeFormat.formatShortTime($0))" } ?? "\(topic.replyCount) 条"

        return Button {
            guard !switchBlocked else { return }
            onOpenTopic(topic.id)
        } label: {
            HStack(spacing: 6) {
                Text(isInline ? "主群" : "话题")
                    .font(Theme.font(10.5, weight: .semibold))
                    .foregroundStyle(isInline ? Theme.brandInk : Theme.muted)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2)
                    .background(
                        isInline ? Theme.brand.opacity(0.12) : Theme.secondary,
                        in: RoundedRectangle(cornerRadius: 5, style: .continuous)
                    )
                Text(rowTitle)
                    .font(Theme.font(12.5, weight: active ? .semibold : .medium))
                    .foregroundStyle(active ? Theme.brandInk : Theme.foreground)
                    .lineLimit(1)
                Spacer(minLength: 4)
                Text(meta)
                    .font(Theme.font(11))
                    .foregroundStyle(Theme.muted)
                    .monospacedDigit()
                    .lineLimit(1)
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 7)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                active ? Theme.brandSoft : Color.clear,
                in: RoundedRectangle(cornerRadius: 9, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 9, style: .continuous)
                    .strokeBorder(active ? Theme.brand.opacity(0.35) : Color.clear, lineWidth: 1)
            )
            .contentShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
        }
        .buttonStyle(.plain)
        .disabled(switchBlocked)
        .accessibilityLabel("\(isInline ? "主群" : "话题")：\(rowTitle)，\(meta)")
    }
}

/// Horizontal sibling-topic switcher displayed below the context bar when viewing a multi-topic group.
struct GroupTopicSwitcherBar: View {
    let group: ExternalGroupChat
    let currentTopicID: String
    let onSelect: (String) -> Void

    var body: some View {
        if group.topics.count > 1 {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 6) {
                    ForEach(group.topics) { topic in
                        let active = topic.id == currentTopicID
                        let label = topic.isInlineGroup ? "主群" : (topic.title.isEmpty ? "未命名话题" : topic.title)
                        Button {
                            onSelect(topic.id)
                        } label: {
                            Text(label)
                                .font(Theme.font(12, weight: active ? .semibold : .medium))
                                .foregroundStyle(active ? Theme.brandInk : Theme.muted)
                                .lineLimit(1)
                                .frame(maxWidth: 200)
                                .padding(.horizontal, 10)
                                .padding(.vertical, 5)
                                .background(active ? Theme.brandSoft : Theme.card, in: Capsule())
                                .overlay(
                                    Capsule().strokeBorder(active ? Theme.brand.opacity(0.4) : Theme.border, lineWidth: 1)
                                )
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 4)
            }
            .frame(maxWidth: Theme.readingWidth, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
    }
}
