import NexClientKit
import SwiftUI

/// Relay chips keep their ideal width. Choices share each row equally, wrapping
/// at the same minimum as the web card, including in a narrow split view.
struct CollaborationFlow: Layout {
    var choiceWidth: CGFloat? = nil

    private func layout(_ subviews: Subviews, width: CGFloat) -> (size: CGSize, frames: [CGRect]) {
        let gap: CGFloat = choiceWidth == nil ? 3 : 8
        var frames: [CGRect] = []
        var x: CGFloat = 0, y: CGFloat = 0, height: CGFloat = 0
        let columns = choiceWidth.map { minimum in
            max(1, Int(min(CGFloat(subviews.count), (width + gap) / (minimum + gap))))
        }
        let equal = columns.map { (width + gap) / CGFloat($0) - gap }
        for view in subviews {
            let w = equal ?? min(width, view.sizeThatFits(.unspecified).width)
            if x > 0 && x + w > width + 0.01 {
                y += height + (equal == nil ? 4 : gap)
                x = 0
                height = 0
            }
            let size = view.sizeThatFits(.init(width: w, height: nil))
            frames.append(CGRect(x: x, y: y, width: w, height: size.height))
            height = max(height, size.height)
            x += w + gap
        }
        return (CGSize(width: width, height: y + height), frames)
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width.flatMap { $0.isFinite ? $0 : nil } ?? 320
        return layout(subviews, width: width).size
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        for (view, frame) in zip(subviews, layout(subviews, width: bounds.width).frames) {
            view.place(at: CGPoint(x: bounds.minX + frame.minX, y: bounds.minY + frame.minY),
                       anchor: .topLeading, proposal: .init(frame.size))
        }
    }
}

/// Always keyed by question, never by the changing collaboration snapshot.
struct CollaborationDecision: View {
    let question: BotCollaboration.Question
    let workspace: WorkspaceStore
    var inputFocus: ((Bool) -> Void)? = nil
    var busy: (Bool) -> Void = { _ in }
    var answered: () -> Void = {}
    @ScaledMetric private var scale: CGFloat = 1
    @State private var composing = false
    @State private var draft = ""
    @State private var submitting = false
    @FocusState private var focused: Bool

    private var submission: BotCollaborationFeed.Submission? { workspace.collaborations.submissions[question.key] }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            switch submission {
            case .chosen(let text):
                CollaborationAnswer(text: text)
            case .conflict(let message):
                Text(message).foregroundStyle(Theme.muted)
            default:
                Text(question.text).font(Theme.font(15 * scale, weight: .semibold)).foregroundStyle(Theme.foreground)
                    .fixedSize(horizontal: false, vertical: true)
                if !question.options.isEmpty {
                    CollaborationFlow(choiceWidth: 170 * scale) {
                        ForEach(Array(question.options.enumerated()), id: \.offset) { index, choice in
                            option(choice, primary: index == 0)
                        }
                    }
                }
                if composing || question.options.isEmpty {
                    editor
                } else {
                    Button {
                        composing = true
                        focused = true
                    } label: {
                        Text("都不合适，我自己说").font(Theme.font(13 * scale, weight: .medium))
                            .foregroundStyle(Theme.muted).frame(minHeight: 44).contentShape(Rectangle())
                    }.buttonStyle(.plain)
                }
                if case .failure(let problem) = submission {
                    Text(problem).font(Theme.font(13 * scale)).foregroundStyle(Theme.danger)
                }
            }
        }
        .padding(14).frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.approval.opacity(0.12), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .disabled(submitting)
        .onChange(of: focused) { _, value in inputFocus?(value) }
        .onDisappear { if focused { inputFocus?(false) } }
    }

    private func option(_ choice: BotCollaboration.Option, primary: Bool) -> some View {
        Button { submit(choice.label) } label: {
            VStack(alignment: .leading, spacing: 2) {
                Text(choice.label + (primary ? " · 推荐" : ""))
                    .font(Theme.font(14 * scale, weight: .semibold))
                    .foregroundStyle(primary ? Theme.primaryForeground : Theme.foreground)
                if let detail = choice.detail, !detail.isEmpty {
                    Text(detail).font(Theme.font(13 * scale))
                        .foregroundStyle(primary ? Theme.primaryForeground.opacity(0.88) : Theme.muted)
                }
            }
            .multilineTextAlignment(.leading).fixedSize(horizontal: false, vertical: true)
            .padding(.horizontal, 14).padding(.vertical, 9)
            .frame(maxWidth: .infinity, minHeight: AgentSessionLayout.isPhone ? 52 : 58, alignment: .leading)
            .background(primary ? Theme.primary : Theme.card, in: RoundedRectangle(cornerRadius: 12))
            .contentShape(Rectangle())
        }.buttonStyle(.plain)
    }

    private var editor: some View {
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        return VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 4) {
                TextField("你的决定", text: $draft, axis: .vertical)
                    .lineLimit(1...5).textFieldStyle(.plain).focused($focused).padding(.leading, 12)
                Button { submit(text) } label: {
                    Image(systemName: "arrow.up").foregroundStyle(Theme.primaryForeground)
                        .frame(width: 34, height: 34).background(Theme.primary, in: RoundedRectangle(cornerRadius: 10))
                        .frame(width: 44, height: 44).contentShape(Rectangle())
                }
                .buttonStyle(.plain).disabled(text.isEmpty || text.utf16.count > 1000).accessibilityLabel("发送")
            }
            .background(Theme.card, in: RoundedRectangle(cornerRadius: 12))
            if text.utf16.count > 1000 { Text("最多 1000 字").foregroundStyle(Theme.danger) }
        }
        .font(Theme.font(14 * scale))
    }

    private func submit(_ text: String) {
        guard !submitting, !text.isEmpty else { return }
        focused = false
        submitting = true
        busy(true)
        Task {
            defer { submitting = false; busy(false) }
            if await workspace.collaborations.decide(question, answer: text, client: workspace.client) { answered() }
        }
    }
}

struct CollaborationAnswer: View {
    let text: String
    @ScaledMetric private var size: CGFloat = 14
    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: "checkmark").foregroundStyle(Theme.success).accessibilityHidden(true)
            Text("你定的：\(text)").foregroundStyle(Theme.muted)
        }.font(Theme.font(size))
    }
}
