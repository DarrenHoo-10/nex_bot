import SwiftUI
import NexClientKit

/// Collapsible reference cards under a NexBot reply ("参考了 N 条资料", docs/plans/2026-12-16-tone-ui-redesign.md §9.6).
/// Tapping a source chip opens the item in the knowledge library, previews the attachment, or opens the web URL.
struct MessageReferencesView: View {
    let references: TaskReferences
    var onOpenLibrary: ((String) -> Void)? = nil
    var onOpenAttachment: ((String, String) -> Void)? = nil
    @Environment(\.openURL) private var openURL
    @State private var expanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Button {
                withAnimation(.easeOut(duration: 0.18)) { expanded.toggle() }
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "books.vertical")
                        .font(.system(size: 12))
                    Text("参考了 \(references.total) 条资料")
                        .font(.system(size: 12.5))
                        .monospacedDigit()
                    Image(systemName: "chevron.down")
                        .font(.system(size: 10.5, weight: .medium))
                        .rotationEffect(.degrees(expanded ? 180 : 0))
                }
                .foregroundStyle(Theme.muted)
                .padding(.horizontal, 6)
                .frame(height: 28)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityValue(expanded ? "已展开" : "已收起")

            if expanded {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 8) {
                        Text("全部资料")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(Theme.foreground)
                        Text(references.total.formatted())
                            .font(.system(size: 11.5, weight: .medium).monospacedDigit())
                            .foregroundStyle(Theme.muted)
                            .padding(.horizontal, 6)
                            .frame(height: 20)
                            .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).strokeBorder(Theme.border, lineWidth: 0.5))
                    }
                    .padding(.horizontal, 2)

                    ForEach(Array(references.items.enumerated()), id: \.offset) { _, item in
                        ReferenceContextCard(
                            item: item,
                            canOpen: isActionable(item),
                            onOpen: { open(item) }
                        )
                    }

                    if references.total > references.items.count {
                        Text("另有 \(references.total - references.items.count) 条，见「更多内容」")
                            .font(.system(size: 12))
                            .foregroundStyle(Theme.muted)
                            .padding(.horizontal, 2)
                    }
                }
                .frame(maxWidth: 540, alignment: .leading)
            }
        }
        .padding(.top, 4)
    }

    private func isActionable(_ item: TaskReference) -> Bool {
        switch item.openTarget {
        case .library?: onOpenLibrary != nil
        case .attachment?: onOpenAttachment != nil
        case .web?: true
        case nil: false
        }
    }

    private func open(_ item: TaskReference) {
        switch item.openTarget {
        case .library(let itemID)?:
            onOpenLibrary?(itemID)
        case .attachment(let id, let name)?:
            onOpenAttachment?(id, name)
        case .web(let url)?:
            openURL(url)
        case nil:
            break
        }
    }
}

private struct ReferenceContextCard: View {
    let item: TaskReference
    let canOpen: Bool
    let onOpen: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 7) {
                Image(systemName: "text.alignleft")
                    .font(.system(size: 10.5, weight: .semibold))
                    .foregroundStyle(Theme.muted)
                    .accessibilityHidden(true)
                Text(item.title)
                    .font(.system(size: 13.5, weight: .medium))
                    .foregroundStyle(Theme.foreground)
                    .lineLimit(1)
                Spacer(minLength: 6)
                if item.chars > 0 {
                    Text("\(item.chars.formatted()) 字")
                        .font(.system(size: 12).monospacedDigit())
                        .foregroundStyle(Theme.muted)
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
            .frame(minHeight: 38)

            Divider().overlay(Theme.border)

            Text(item.excerpt)
                .font(.system(size: 13))
                .foregroundStyle(Theme.foreground.opacity(0.78))
                .lineSpacing(3)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.horizontal, 12)
                .padding(.top, 9)
                .padding(.bottom, 6)

            HStack(spacing: 8) {
                sourceChip
                if let at = item.at {
                    Text(Self.formatMonthDay(at))
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.muted)
                }
            }
            .padding(.horizontal, 12)
            .padding(.bottom, 11)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.borderStrong, lineWidth: 0.75))
        .shadow(color: Theme.shadowInk.opacity(0.06), radius: 10, y: 4)
    }

    @ViewBuilder private var sourceChip: some View {
        let badge = Self.badge(for: item)
        let chipBody = HStack(spacing: 6) {
            Text(badge.label)
                .font(.system(size: 9, weight: .bold))
                .foregroundStyle(badge.ink)
                .padding(.horizontal, 3)
                .frame(minWidth: 15, minHeight: 15)
                .background(badge.fill, in: RoundedRectangle(cornerRadius: 4, style: .continuous))
            Text(item.source)
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(Theme.foreground.opacity(0.80))
                .lineLimit(1)
            if canOpen {
                Image(systemName: "arrow.up.right")
                    .font(.system(size: 9.5, weight: .semibold))
                    .foregroundStyle(Theme.muted)
            }
        }
        .padding(.leading, 5)
        .padding(.trailing, 9)
        .frame(height: 24)
        .background(Theme.secondary, in: Capsule())
        .overlay(Capsule().strokeBorder(Theme.borderStrong, lineWidth: 0.5))

        if canOpen {
            Button(action: onOpen) { chipBody.contentShape(Capsule()) }
                .buttonStyle(.plain)
                .accessibilityLabel("打开来源：\(item.source)")
        } else {
            chipBody
        }
    }

    private struct Badge {
        let label: String
        let fill: Color
        let ink: Color
    }

    private static let inkFill = Theme.dynamic(light: 0x1A1A17, dark: 0xF0F0EC)
    private static let onInk = Theme.dynamic(light: 0xFFFFFF, dark: 0x111110)

    private static func badge(for item: TaskReference) -> Badge {
        switch item.kind {
        case .document: return Badge(label: "知", fill: inkFill, ink: onInk)
        case .memory: return Badge(label: "忆", fill: Color(hex: 0xC98A12), ink: .white)
        case .message: return Badge(label: "聊", fill: Color(hex: 0x3569E8), ink: .white)
        case .episode: return Badge(label: "档", fill: Color(hex: 0x8A8880), ink: .white)
        case .web: return Badge(label: "网", fill: Color(hex: 0x13867F), ink: .white)
        case .attachment:
            let ext = (item.source as NSString).pathExtension.lowercased()
            switch ext {
            case "pdf": return Badge(label: "PDF", fill: Color(hex: 0xD3423A), ink: .white)
            case "csv", "xls", "xlsx", "numbers": return Badge(label: "表", fill: Color(hex: 0x1F8A5B), ink: .white)
            case "doc", "docx", "pages", "rtf": return Badge(label: "文", fill: Color(hex: 0x3569E8), ink: .white)
            case "md", "txt", "log": return Badge(label: "TXT", fill: Color(hex: 0x8A8880), ink: .white)
            case "png", "jpg", "jpeg", "gif", "webp", "heic": return Badge(label: "图", fill: Color(hex: 0x7A5AD8), ink: .white)
            default: return Badge(label: "件", fill: Color(hex: 0x8A8880), ink: .white)
            }
        }
    }

    private static func formatMonthDay(_ date: Date) -> String {
        let components = Calendar.current.dateComponents([.month, .day], from: date)
        guard let month = components.month, let day = components.day else { return "" }
        return "\(month)月\(day)日"
    }
}
