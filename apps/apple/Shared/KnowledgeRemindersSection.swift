import SwiftUI
import NexClientKit

/// The shelf and message links always fetch a fresh list when presented.
struct KnowledgeRemindersSection: View {
    let workspace: WorkspaceStore
    @Binding var enabled: Bool
    let openSettings: () -> Void

    var body: some View {
        ReminderContent(workspace: workspace, active: true, inSettings: false) { view, busy, send in
            if view.enabled {
                ReminderReviewList(view: view, busy: busy, send: send)
                    .onAppear { enabled = true }
                    .onDisappear { enabled = false }
            } else {
                HStack {
                    Text("主动提醒已关闭").foregroundStyle(Theme.muted)
                    Spacer()
                    Button("去开启", action: openSettings).foregroundStyle(Theme.brand)
                }
            }
        }
    }
}

private struct ReminderReviewList: View {
    let view: KnowledgeRemindersView
    let busy: Bool
    let send: (ReminderRequest) -> Void
    @State private var showAll = false
    private let limit = 3

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("待回顾").font(.subheadline.weight(.medium))
                Text("\(view.items.count)").font(.caption.monospacedDigit()).foregroundStyle(Theme.muted)
                Spacer()
                if busy { ProgressView().controlSize(.small) }
                Button("刷新") { send(.reload) }
                    .buttonStyle(.plain).foregroundStyle(Theme.brand).disabled(busy)
            }
            if view.items.isEmpty {
                Text("暂无待回顾内容").font(.caption).foregroundStyle(Theme.muted)
            } else {
                ForEach(view.items.prefix(showAll ? view.items.count : limit)) { item in
                    ReminderReviewRow(item: item, busy: busy) { action in
                        send(.item(view.version, item.key, action))
                    }
                }
                if view.items.count > limit {
                    Button(showAll ? "收起" : "查看全部（\(view.items.count)）") { showAll.toggle() }
                        .buttonStyle(.plain).foregroundStyle(Theme.brand).frame(maxWidth: .infinity, minHeight: 44)
                }
            }
        }
    }
}

private struct ReminderReviewRow: View {
    let item: KnowledgeReminderItem
    let busy: Bool
    let perform: (KnowledgeReminderAction) -> Void
    @State private var isExpanded = false

    private struct ItemBadge: Equatable {
        enum Tone: Equatable {
            case connection
            case stale
            case conflict
            case sent
            case eligible
            case muted
        }
        let text: String
        let tone: Tone
    }

    private static func formatSourceDate(_ updatedAtMs: Double) -> String? {
        guard updatedAtMs.isFinite, updatedAtMs > 0 else { return nil }
        return Date(timeIntervalSince1970: updatedAtMs / 1000)
            .formatted(date: .numeric, time: .omitted)
    }

    private static func itemBadges(for item: KnowledgeReminderItem) -> [ItemBadge] {
        var badges: [ItemBadge] = []
        if let insight = item.insight {
            switch insight.kind {
            case .connection:
                badges.append(ItemBadge(text: "相关资料", tone: .connection))
            case .stale:
                badges.append(ItemBadge(text: "久未更新", tone: .stale))
            case .conflict:
                badges.append(ItemBadge(text: "信息不一致", tone: .conflict))
            }
        }
        if item.notified {
            badges.append(ItemBadge(text: "已提醒", tone: .sent))
        }
        if item.muted {
            badges.append(ItemBadge(text: "已静音", tone: .muted))
        } else if item.insight?.isAudit == true {
            badges.append(ItemBadge(text: "仅回顾", tone: .muted))
        } else if let high = item.high {
            if high {
                if !item.notified {
                    badges.append(ItemBadge(text: "可提醒", tone: .eligible))
                }
            } else {
                badges.append(ItemBadge(text: "仅回顾", tone: .muted))
            }
        }
        return badges
    }

    @ViewBuilder
    private func badgeView(_ badge: ItemBadge) -> some View {
        let label = Text(verbatim: badge.text)
            .font(.caption2.weight(.medium))
            .lineLimit(1)
            .fixedSize(horizontal: true, vertical: false)
        switch badge.tone {
        case .connection:
            label
                .foregroundStyle(Theme.nexAgentCache)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(Theme.nexAgentCache.opacity(0.12), in: Capsule())
        case .stale:
            label
                .foregroundStyle(Theme.approval)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(Theme.approvalSoft, in: Capsule())
        case .conflict:
            label
                .foregroundStyle(Theme.danger)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(Theme.danger.opacity(0.10), in: Capsule())
        case .sent:
            label
                .foregroundStyle(Theme.success)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(Theme.successSoft, in: Capsule())
        case .eligible:
            label
                .foregroundStyle(Theme.brandInk)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(Theme.brand.opacity(0.10), in: Capsule())
        case .muted:
            label
                .foregroundStyle(Theme.muted)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(Theme.card, in: Capsule())
        }
    }

    private var actions: some View {
        let audit = item.insight?.isAudit == true
        return HStack(spacing: 12) {
            if audit {
                Button("已复核") { perform(.reviewed) }
            } else if !item.muted {
                Button("3 天后提醒") { perform(.later) }
            }
            Menu {
                Button("忽略") { perform(.dismiss) }
                if let kind = item.kind, reminderKindNames[kind] != nil {
                    Button("不再提醒这类") { perform(.muteKind) }
                }
            } label: {
                Image(systemName: "ellipsis").frame(width: 40, height: 36).contentShape(Rectangle())
            }
            .libraryMenuStyle().accessibilityLabel("更多操作")
        }
        .buttonStyle(.plain).foregroundStyle(Theme.brand).font(.subheadline)
        .disabled(busy)
    }

    private func sourceLabelChip(_ label: String) -> some View {
        Text(verbatim: label)
            .font(.caption2.weight(.medium))
            .foregroundStyle(Theme.muted)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(Theme.secondary, in: Capsule())
            .fixedSize(horizontal: false, vertical: true)
    }

    private func insightSourceCard(_ source: KnowledgeReminderInsight.Source) -> some View {
        let label = source.label.trimmingCharacters(in: .whitespacesAndNewlines)
        let title = source.title.trimmingCharacters(in: .whitespacesAndNewlines)
        let excerpt = source.excerpt.trimmingCharacters(in: .whitespacesAndNewlines)
        let dateText = Self.formatSourceDate(source.updatedAt)

        return VStack(alignment: .leading, spacing: 4) {
            if !label.isEmpty || dateText != nil {
                ViewThatFits(in: .horizontal) {
                    HStack(alignment: .center, spacing: 6) {
                        if !label.isEmpty {
                            sourceLabelChip(label)
                        }
                        Spacer(minLength: 4)
                        if let dateText {
                            Text(verbatim: dateText)
                                .font(.caption2.monospacedDigit())
                                .foregroundStyle(Theme.muted)
                                .fixedSize()
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    VStack(alignment: .leading, spacing: 4) {
                        if !label.isEmpty {
                            sourceLabelChip(label)
                        }
                        if let dateText {
                            Text(verbatim: dateText)
                                .font(.caption2.monospacedDigit())
                                .foregroundStyle(Theme.muted)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            if !title.isEmpty {
                Text(verbatim: title)
                    .font(.caption.weight(.medium))
                    .foregroundStyle(Theme.foreground)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if !excerpt.isEmpty {
                Text(verbatim: excerpt)
                    .font(.caption)
                    .foregroundStyle(Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }

    @ViewBuilder
    private func insightDetails(_ insight: KnowledgeReminderInsight) -> some View {
        let advice = insight.advice.trimmingCharacters(in: .whitespacesAndNewlines)

        if !advice.isEmpty || !insight.sources.isEmpty {
            VStack(alignment: .leading, spacing: 8) {
                if !advice.isEmpty {
                    Text(verbatim: "建议：\(advice)")
                        .font(.caption)
                        .foregroundStyle(Theme.foreground)
                        .fixedSize(horizontal: false, vertical: true)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 6)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Theme.card.opacity(0.7), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                }

                if !insight.sources.isEmpty {
                    Button {
                        isExpanded.toggle()
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: isExpanded ? "chevron.down" : "chevron.right")
                                .font(.caption2.weight(.semibold))
                            Text(isExpanded ? "收起证据（\(insight.sources.count)）" : "查看证据（\(insight.sources.count)）")
                                .font(.caption.weight(.medium))
                                .lineLimit(1)
                                .fixedSize(horizontal: true, vertical: false)
                        }
                        .foregroundStyle(Theme.brand)
                        .padding(.vertical, 6)
                        .padding(.horizontal, 2)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)

                    if isExpanded {
                        VStack(alignment: .leading, spacing: 6) {
                            ForEach(Array(insight.sources.enumerated()), id: \.offset) { _, source in
                                insightSourceCard(source)
                            }
                        }
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    var body: some View {
        let badges = Self.itemBadges(for: item)
        return VStack(alignment: .leading, spacing: 8) {
            VStack(alignment: .leading, spacing: 4) {
                Text(verbatim: item.title)
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(item.muted ? Theme.muted : Theme.foreground)
                    .lineLimit(2)
                    .fixedSize(horizontal: false, vertical: true)
                if !badges.isEmpty {
                    OutlineFlow(spacing: 6) {
                        ForEach(badges, id: \.text) { badge in
                            badgeView(badge)
                        }
                    }
                }
                if !item.reason.isEmpty {
                    Text(verbatim: item.reason)
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            if let insight = item.insight {
                insightDetails(insight)
            }
            actions
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 12).padding(.vertical, 10)
        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10))
    }
}
