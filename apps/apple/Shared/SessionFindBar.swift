#if os(macOS)
import SwiftUI
import NexClientKit

extension Notification.Name {
    static let nexSessionFind = Notification.Name("nex.sessionFind")
}

/// Floating in-session fuzzy find bar for macOS (⌘F), shared by NexAgent transcripts and NexBot assistant chats.
struct SessionFindBar: View {
    enum SurfaceStyle { case nexAgent, chat }

    @Binding var query: String
    let index: Int
    let total: Int
    let focusTrigger: Int
    var activeSnippet: TranscriptSearchSnippet? = nil
    var surface: SurfaceStyle = .nexAgent
    var hasOlder: Bool = false
    var loadingOlder: Bool = false
    var onLoadOlder: (() -> Void)? = nil
    let onStep: (Int) -> Void
    let onClose: () -> Void

    @FocusState private var focused: Bool

    private var ink: Color { surface == .nexAgent ? Theme.nexAgentInk : Theme.foreground }
    private var muted: Color { surface == .nexAgent ? Theme.nexAgentMuted : Theme.muted }
    private var accent: Color { surface == .nexAgent ? Theme.nexAgentAccent : Theme.brand }
    private var background: Color { surface == .nexAgent ? Theme.nexAgentSurface : Theme.card }
    private var border: Color { surface == .nexAgent ? Theme.nexAgentBorderStrong : Theme.borderStrong }

    var body: some View {
        let countText = TranscriptSearch.formatCount(query: query, index: index, total: total)
        let isEmpty = !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && total == 0

        VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 6) {
                Image(systemName: "magnifyingglass")
                    .font(.system(size: 12))
                    .foregroundStyle(muted)

                TextField("在会话中查找…", text: $query)
                    .textFieldStyle(.plain)
                    .font(.system(size: 12.5))
                    .foregroundStyle(ink)
                    .focused($focused)
                    .frame(minWidth: 150, idealWidth: 200, maxWidth: 260)
                    .onSubmit {
                        if total > 0 { onStep(1) }
                    }
                    .onKeyPress(.return, phases: .down) { press in
                        guard press.modifiers.contains(.shift), total > 0 else { return .ignored }
                        onStep(-1)
                        return .handled
                    }
                    .onExitCommand { onClose() }

                if !countText.isEmpty {
                    Text(countText)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(isEmpty ? Theme.danger : muted)
                        .fixedSize()
                }

                if hasOlder, let onLoadOlder {
                    Button(action: onLoadOlder) {
                        HStack(spacing: 3) {
                            if loadingOlder {
                                ProgressView().controlSize(.mini)
                            } else {
                                Image(systemName: "clock.arrow.circlepath").font(.system(size: 10.5))
                            }
                            Text("更早").font(.system(size: 11))
                        }
                        .foregroundStyle(muted)
                        .padding(.horizontal, 6).padding(.vertical, 3)
                        .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).strokeBorder(border))
                    }
                    .buttonStyle(.plain)
                    .disabled(loadingOlder)
                    .help("加载更早的记录以扩大搜索范围")
                }

                Button { onStep(-1) } label: {
                    Image(systemName: "chevron.up").font(.system(size: 11.5, weight: .medium))
                        .frame(width: 22, height: 22)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(muted)
                .disabled(total <= 0)
                .help("上一处 (⇧↩)")
                .accessibilityLabel("上一处")

                Button { onStep(1) } label: {
                    Image(systemName: "chevron.down").font(.system(size: 11.5, weight: .medium))
                        .frame(width: 22, height: 22)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(muted)
                .disabled(total <= 0)
                .help("下一处 (↩)")
                .accessibilityLabel("下一处")

                Button(action: onClose) {
                    Image(systemName: "xmark").font(.system(size: 11.5, weight: .medium))
                        .frame(width: 22, height: 22)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(muted)
                .help("关闭 (Esc)")
                .accessibilityLabel("关闭查找")
            }

            if let snippet = activeSnippet, !snippet.text.isEmpty {
                Text(highlightedSnippet(snippet))
                    .font(.system(size: 11.5))
                    .foregroundStyle(muted)
                    .lineLimit(1)
                    .truncationMode(.tail)
                    .frame(maxWidth: 360, alignment: .leading)
            }
        }
        .padding(.horizontal, 10).padding(.vertical, 7)
        .background(background, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .strokeBorder(focused ? accent.opacity(0.75) : border, lineWidth: 1)
        )
        .shadow(color: Theme.shadowInk.opacity(0.16), radius: 12, y: 4)
        .onAppear { focused = true }
        .onChange(of: focusTrigger) { _, _ in focused = true }
    }

    private func highlightedSnippet(_ snippet: TranscriptSearchSnippet) -> AttributedString {
        var attributed = AttributedString(snippet.text)
        let chars = Array(snippet.text)
        let start = max(0, min(snippet.highlightStart, chars.count))
        let end = max(start, min(snippet.highlightEnd, chars.count))
        guard start < end else { return attributed }
        let startIdx = snippet.text.index(snippet.text.startIndex, offsetBy: start)
        let endIdx = snippet.text.index(snippet.text.startIndex, offsetBy: end)
        if let range = Range(startIdx..<endIdx, in: attributed) {
            attributed[range].foregroundColor = ink
            attributed[range].backgroundColor = Color.orange.opacity(0.28)
            attributed[range].font = .system(size: 11.5, weight: .semibold)
        }
        return attributed
    }
}
#endif
