import SwiftUI
import NexClientKit

struct PhoneWaitingRow: View {
    let name: String
    let time: String
    let line: String
    let failed: Bool
    var bot: Bot? = nil
    @Environment(WorkspaceStore.self) private var workspace
    @ScaledMetric private var scale: CGFloat = 1

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            if let bot {
                workspace.avatar(of: bot, size: 38, animated: false).accessibilityHidden(true)
            } else {
                Circle().fill(failed ? Theme.danger : Theme.approval)
                    .frame(width: 8, height: 8).padding(.top, 6 * scale)
            }
            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(verbatim: name).font(Theme.font(15 * scale, weight: .medium)).foregroundStyle(Theme.ink)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    Text(time).font(Theme.font(12 * min(scale, 1.4))).foregroundStyle(Theme.muted).fixedSize()
                }.lineLimit(1)
                Text(verbatim: line).font(Theme.font(13 * scale)).foregroundStyle(failed ? Theme.danger : Theme.approval)
                    .lineLimit(2).fixedSize(horizontal: false, vertical: true)
            }
        }
        .multilineTextAlignment(.leading)
        .padding(.vertical, 11).contentShape(Rectangle()).privacySensitive()
    }
}

struct PhoneSessionSummary: View {
    let title: String
    let time: String
    let line: String
    let waiting: Bool
    let history: Bool
    let children: Bool
    var menu = false
    @ScaledMetric private var scale: CGFloat = 1

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(verbatim: title).font(Theme.font(15 * scale, weight: .medium))
                    .foregroundStyle(history ? Theme.muted : Theme.ink)
                    .frame(maxWidth: .infinity, alignment: .leading)
                if !time.isEmpty {
                    Text(time).font(Theme.font(12 * min(scale, 1.4))).foregroundStyle(Theme.muted).fixedSize()
                }
            }
            .padding(.trailing, menu ? 32 : 0)
            Text(verbatim: line).font(Theme.font(13 * scale))
                .foregroundStyle(waiting ? Theme.approval : Theme.muted)
                .padding(.trailing, children ? 48 : 0)
        }
        .lineLimit(1)
    }
}

struct PhoneBranchCount: View {
    let count: Int
    let waiting: Bool
    var body: some View {
        HStack(spacing: 3) {
            Image(systemName: "arrow.triangle.branch")
            Text("\(count)")
        }
        .font(Theme.font(12, weight: .medium))
        .foregroundStyle(waiting ? Theme.approval : Theme.muted)
        .fixedSize()
        .padding(.trailing, 12).padding(.bottom, 10)
        .frame(minWidth: 44, minHeight: 44, alignment: .bottomTrailing)
        .contentShape(Rectangle())
    }
}

struct PhoneListSwitch: View {
    let agent: Bool
    let unread: Int
    let waiting: Int
    let select: (Bool) -> Void
    @Namespace private var selection
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @ScaledMetric private var scale: CGFloat = 1

    var body: some View {
        HStack(spacing: 2) {
            segment(false, count: unread)
            segment(true, count: waiting)
        }
        .padding(4).background(Theme.card, in: Capsule()).modifier(FloatingShadow())
        .simultaneousGesture(DragGesture(minimumDistance: 22).onEnded { drag in
            let x = drag.translation.width
            if abs(x) > 30 && abs(x) > 2 * abs(drag.translation.height) && (x < 0) != agent { select(x < 0) }
        })
        .animation(reduceMotion ? nil : .snappy(duration: 0.22), value: agent)
    }

    private func segment(_ isAgent: Bool, count: Int) -> some View {
        let selected = agent == isAgent
        return Button { select(isAgent) } label: {
            HStack(spacing: 8) {
                PlushTabIcon(agent: isAgent, size: 29)
                Text(isAgent ? "Agent" : "Bot")
                    .font(Theme.font(14 * min(scale, 1.3), weight: selected ? .semibold : .medium))
                    .foregroundStyle(selected ? Theme.ink : Theme.muted)
                if !selected && count > 0 {
                    Text(count > 99 ? "99+" : "\(count)").font(Theme.font(12, weight: .semibold))
                        .foregroundStyle(isAgent ? Theme.card : Theme.primaryForeground)
                        .padding(.horizontal, 4).frame(minWidth: 18, minHeight: 18)
                        .background(isAgent ? Theme.approval : Theme.primary, in: Capsule())
                }
            }
            .lineLimit(1).minimumScaleFactor(0.8)
            .padding(.leading, 12).padding(.trailing, 18).frame(minHeight: 44)
            .background {
                if selected {
                    Capsule().fill(Theme.sidebarAccent).matchedGeometryEffect(id: "tab", in: selection)
                }
            }
            .contentShape(Capsule())
        }
        .buttonStyle(.plain).accessibilityAddTraits(selected ? .isSelected : [])
    }
}
