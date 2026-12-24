import SwiftUI

/// Ask the scroll view for its content height at the actual width before
/// placement. A new card never presents an unmeasured, full-height frame.
private struct WaitingViewport: Layout {
    let limit: CGFloat

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        guard let scroll = subviews.first else { return .zero }
        let ideal = scroll.sizeThatFits(ProposedViewSize(width: proposal.width, height: nil))
        return CGSize(width: ideal.width, height: min(ceil(ideal.height), limit, proposal.height ?? .infinity))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        subviews.first?.place(at: bounds.origin, anchor: .topLeading, proposal: ProposedViewSize(bounds.size))
    }
}

struct WaitingScroll<Content: View>: View {
    var limit: CGFloat = .infinity
    @ViewBuilder var content: () -> Content

    var body: some View {
        WaitingViewport(limit: limit) {
            ScrollView {
                content().frame(maxWidth: .infinity, alignment: .leading)
            }
            .scrollBounceBehavior(.basedOnSize)
        }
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

struct WaitingActionButton: View {
    let title: String
    var destructive = false
    var enabled = true
    let action: () -> Void
    @ScaledMetric private var scale: CGFloat = 1

    var body: some View {
        Button(action: action) {
            Text(title).font(Theme.font(15 * scale, weight: .semibold))
                .foregroundStyle(destructive ? Theme.danger : Theme.primaryForeground)
                .minimumScaleFactor(0.75)
                .frame(maxWidth: .infinity, minHeight: 46)
                .background(destructive ? Theme.danger.opacity(0.10) : Theme.primary, in: RoundedRectangle(cornerRadius: 14))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(!enabled)
    }
}

struct WaitingDecisionButtons: View {
    let deny: () -> Void
    let allow: () -> Void
    var primaryTitle = "允许一次"

    var body: some View {
        HStack(spacing: 10) {
            WaitingActionButton(title: "拒绝", destructive: true, action: deny)
            WaitingActionButton(title: primaryTitle, action: allow)
        }
        .padding(.top, 14)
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
            Text("请求已关闭，但不确定你的说明有没有送到").font(Theme.font(15)).foregroundStyle(Theme.danger)
            WaitingActionButton(title: "打开会话", action: open).padding(.top, 14)
        }
    }
}

/// Terminal prompts can wrap the warning onto the same line as the question.
/// Keep all original text, separating the path from the explanatory copy.
struct WaitingQuestionHeading: View {
    let question: String
    var trust = false
    var prefix = ""
    var multiSelect = false
    @ScaledMetric private var scale: CGFloat = 1

    var body: some View {
        let lines = question.split(whereSeparator: \.isNewline).map(String.init)
        let first = lines.first ?? question
        let end = trust ? first.firstIndex(where: { $0 == "?" || $0 == "？" }).map { first.index(after: $0) } : nil
        let title = end.map { String(first[..<$0]) } ?? first
        let rest = end.map { String(first[$0...]).trimmingCharacters(in: .whitespaces) } ?? ""
        let detail = (rest.isEmpty ? [] : [rest]) + lines.dropFirst()
        VStack(alignment: .leading, spacing: 0) {
            WaitingHeading(title: prefix + title + (multiSelect ? "（可多选）" : ""))
            if !detail.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(Array(detail.enumerated()), id: \.offset) { _, line in
                        contextLine(line)
                    }
                }
                .font(Theme.font(13 * scale)).foregroundStyle(Theme.muted)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.bottom, 12)
            }
        }
    }

    @ViewBuilder private func contextLine(_ line: String) -> some View {
        if let path = line.range(of: #"(?:^|\s)(?:[A-Za-z]:[/\\]|\\\\|~/|/|\.\.?/)"#, options: .regularExpression) {
            let label = line[..<path.lowerBound].trimmingCharacters(in: .whitespaces)
            if !label.isEmpty { Text(verbatim: label) }
            Text(verbatim: line[path.lowerBound...].trimmingCharacters(in: .whitespaces))
                .foregroundStyle(Theme.ink).textSelection(.enabled)
        } else {
            Text(verbatim: line)
        }
    }
}
