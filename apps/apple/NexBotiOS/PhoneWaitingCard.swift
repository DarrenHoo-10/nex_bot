import SwiftUI

/// Measure a single subtree. Resizing the keyboard must not remount the
/// answer editor, its selection, or an in-flight request.
struct WaitingScroll<Content: View>: View {
    var limit: CGFloat = .infinity
    @ViewBuilder var content: () -> Content
    @State private var measured: CGFloat?

    var body: some View {
        ScrollView {
            content()
                .frame(maxWidth: .infinity, alignment: .leading)
                .onGeometryChange(for: CGFloat.self) { ceil($0.size.height) } action: { measured = $0 }
        }
        .scrollBounceBehavior(.basedOnSize)
        .frame(maxHeight: min(limit, measured ?? limit))
    }
}

struct PhoneWaitingCard<Avatar: View, BodyContent: View>: View {
    let name: String
    let metadata: String
    let remaining: Int
    let dismiss: () -> Void
    @ViewBuilder var avatar: () -> Avatar
    @ViewBuilder var content: () -> BodyContent
    @ScaledMetric private var scale: CGFloat = 1
    @AccessibilityFocusState private var focused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(spacing: 14) {
                Capsule().fill(Theme.muted.opacity(0.65)).frame(width: 36, height: 4)
                HStack(spacing: 10) {
                    avatar().frame(width: 34, height: 34)
                    VStack(alignment: .leading, spacing: 1) {
                        Text(verbatim: name).font(Theme.font(14 * scale, weight: .semibold))
                        if !metadata.isEmpty {
                            Text(verbatim: metadata).font(Theme.font(12 * scale)).foregroundStyle(Theme.muted)
                        }
                    }
                    .lineLimit(1).frame(maxWidth: .infinity, alignment: .leading)
                    if remaining > 0 {
                        Text("还有 \(remaining) 件").font(Theme.font(12 * min(scale, 1.5)))
                            .foregroundStyle(Theme.muted).fixedSize()
                    }
                }
                .accessibilityElement(children: .combine)
                .accessibilityFocused($focused)
            }
            .fixedSize(horizontal: false, vertical: true)
            .padding(.bottom, 16)
            .contentShape(Rectangle())
            .gesture(DragGesture(minimumDistance: 12).onEnded {
                if $0.translation.height > 44 || $0.predictedEndTranslation.height > 120 { dismiss() }
            })
            WaitingScroll { content() }
        }
        .padding(.top, 8).padding(.horizontal, 18).padding(.bottom, 22)
        .foregroundStyle(Theme.ink)
        .background(Theme.card.ignoresSafeArea(edges: .bottom))
        .clipShape(UnevenRoundedRectangle(topLeadingRadius: 26, topTrailingRadius: 26))
        .background(alignment: .bottom) {
            Theme.card.frame(height: 1).ignoresSafeArea(edges: .bottom)
        }
        .accessibilityAddTraits(.isModal)
        .accessibilityAction(.escape, dismiss)
        .onAppear { focused = true }
        .privacySensitive()
    }
}

struct WaitingHeading: View {
    let title: String
    @ScaledMetric private var scale: CGFloat = 1
    var body: some View {
        Text(verbatim: title).font(Theme.font(17 * scale, weight: .semibold))
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, minHeight: 24, alignment: .leading)
            .accessibilityAddTraits(.isHeader)
            .padding(.bottom, 10)
    }
}

struct WaitingDetail: View {
    let text: String
    let limit: CGFloat
    @ScaledMetric private var scale: CGFloat = 1

    private var detail: some View {
        Text(verbatim: text)
            .font(Theme.font(13 * scale).monospaced()).lineSpacing(4)
            .textSelection(.enabled)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, minHeight: 20, alignment: .leading)
            .padding(.horizontal, 14).padding(.vertical, 12)
    }

    var body: some View {
        WaitingScroll(limit: limit) { detail }
        .background(Theme.waitingInset, in: RoundedRectangle(cornerRadius: 12))
    }
}

struct WaitingDecisionButtons: View {
    let deny: () -> Void
    let allow: () -> Void
    var primaryTitle = "允许一次"
    @ScaledMetric private var scale: CGFloat = 1

    var body: some View {
        HStack(spacing: 10) {
            action("拒绝", color: Theme.danger, fill: Theme.danger.opacity(0.10), run: deny)
            action(primaryTitle, color: Theme.primaryForeground, fill: Theme.primary, run: allow)
        }
        .padding(.top, 14)
    }

    private func action(_ title: String, color: Color, fill: Color, run: @escaping () -> Void) -> some View {
        Button(action: run) {
            Text(title).font(Theme.font(15 * scale, weight: .semibold))
                .foregroundStyle(color).minimumScaleFactor(0.75)
                .frame(maxWidth: .infinity, minHeight: 46)
                .background(fill, in: RoundedRectangle(cornerRadius: 14))
                .contentShape(Rectangle())
        }.buttonStyle(.plain)
    }
}

struct WaitingOption: View {
    let label: String
    let description: String?
    let selected: Bool
    let select: () -> Void
    @ScaledMetric private var scale: CGFloat = 1

    var body: some View {
        Button(action: select) {
            HStack {
                VStack(alignment: .leading, spacing: 0) {
                    Text(verbatim: label).font(Theme.font(15 * scale, weight: .medium)).frame(minHeight: 21)
                    if let description, !description.isEmpty {
                        Text(verbatim: description).font(Theme.font(13 * scale))
                            .foregroundStyle(Theme.muted).frame(minHeight: 18)
                    }
                }
                .multilineTextAlignment(.leading).fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 0)
                if selected { Image(systemName: "checkmark").foregroundStyle(Theme.brand) }
            }
            .padding(.horizontal, 14).padding(.vertical, 9).frame(minHeight: 52)
            .background(selected ? Theme.brandSoft : Theme.waitingInset, in: RoundedRectangle(cornerRadius: 14))
            .contentShape(Rectangle())
        }.buttonStyle(.plain)
    }
}

struct WaitingLinks<Content: View>: View {
    @ViewBuilder var content: () -> Content
    @ScaledMetric private var scale: CGFloat = 1

    var body: some View {
        OutlineFlow(spacing: 6) { content() }
            .buttonStyle(LinkStyle())
            .font(Theme.font(14 * min(scale, 1.55), weight: .medium))
            .foregroundStyle(Theme.muted)
            .padding(.horizontal, -10).padding(.top, 10)
    }

    private struct LinkStyle: ButtonStyle {
        func makeBody(configuration: Configuration) -> some View {
            configuration.label.padding(.horizontal, 10).frame(minWidth: 44, minHeight: 44)
                .contentShape(Rectangle()).opacity(configuration.isPressed ? 0.5 : 1)
        }
    }
}

struct WaitingQuestionLabel: View {
    let header: String?
    let optional: Bool
    var body: some View {
        if optional || header?.isEmpty == false {
            HStack {
                if let header, !header.isEmpty { Text(verbatim: header).foregroundStyle(Theme.brand) }
                if optional { Text("可选").foregroundStyle(Theme.muted) }
            }.font(Theme.font(12, weight: .medium)).padding(.bottom, 6)
        }
    }
}

struct WaitingGuidanceFailure: View {
    let open: () -> Void
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text("请求已拒绝，但你的说明没有送到").font(Theme.font(15)).foregroundStyle(Theme.danger)
            WaitingLinks { Button("打开会话", action: open) }
        }
    }
}
