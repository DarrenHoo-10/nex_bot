import SwiftUI
#if os(macOS)
import AppKit
#else
import UIKit
#endif

/// Surface visual tokens for pasted-text cards and preview panes across NexAgent and NexBot chat.
enum PastedTextSurface {
    case nexAgent
    case chat
}

/// A long plain-text paste (> 200 characters) held as a compact card above the composer.
struct PastedTextCard: Identifiable, Equatable, Hashable, Sendable {
    static let threshold = 200

    let id: UUID
    /// Full original pasted text, preserving newlines and indentation verbatim.
    let text: String

    init(id: UUID = UUID(), text: String) {
        self.id = id
        self.text = text
    }

    static func shouldConvert(_ text: String) -> Bool {
        text.count > threshold
    }

    /// First non-empty line for concise single-line card preview.
    var previewLine: String {
        for raw in text.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline) {
            let trimmed = raw.trimmingCharacters(in: .whitespaces)
            if !trimmed.isEmpty { return trimmed }
        }
        return text.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    var charCount: Int { text.count }
    var lineCount: Int { max(1, text.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline).count) }

    /// Combines typed draft text with the full original text of all pasted cards (preserving newlines and indentation).
    static func combine(draft: String, cards: [PastedTextCard]) -> String {
        guard !cards.isEmpty else { return draft }
        let cardTexts = cards.map(\.text)
        let hasDraft = !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        if hasDraft {
            return ([draft] + cardTexts).joined(separator: "\n\n")
        }
        return cardTexts.joined(separator: "\n\n")
    }

    /// Inserts a card's full text into the draft without altering newlines or indentation.
    static func appendToDraft(_ draft: String, cardText: String) -> String {
        if draft.isEmpty { return cardText }
        if draft.hasSuffix("\n") { return draft + cardText }
        return draft + "\n" + cardText
    }

    /// Detects a single large plain-text paste (> 200 characters) between two draft snapshots,
    /// returning the inserted substring verbatim.
    static func detectInsertedPaste(old: String, new: String) -> String? {
        guard new.count > threshold else { return nil }
        var oldStart = old.startIndex
        var newStart = new.startIndex
        while oldStart < old.endIndex, newStart < new.endIndex, old[oldStart] == new[newStart] {
            oldStart = old.index(after: oldStart)
            newStart = new.index(after: newStart)
        }
        var oldEnd = old.endIndex
        var newEnd = new.endIndex
        while oldEnd > oldStart, newEnd > newStart {
            let prevOld = old.index(before: oldEnd)
            let prevNew = new.index(before: newEnd)
            guard old[prevOld] == new[prevNew] else { break }
            oldEnd = prevOld
            newEnd = prevNew
        }
        let inserted = new[newStart..<newEnd]
        guard inserted.count > threshold else { return nil }
        return String(inserted)
    }
}

/// Strip of pasted-text cards rendered above the composer.
struct PastedTextCardStrip: View {
    let cards: [PastedTextCard]
    var surface: PastedTextSurface = .nexAgent
    var selectedID: UUID? = nil
    var disabled: Bool = false
    let onPreview: (PastedTextCard) -> Void
    let onShowInInput: (PastedTextCard) -> Void
    let onRemove: (PastedTextCard) -> Void

    private var ink: Color { surface == .nexAgent ? Theme.nexAgentInk : Theme.foreground }
    private var muted: Color { surface == .nexAgent ? Theme.nexAgentMuted : Theme.muted }
    private var accent: Color { surface == .nexAgent ? Theme.nexAgentAccent : Theme.brand }
    private var fill: Color { surface == .nexAgent ? Theme.nexAgentInset : Theme.secondary }
    private var border: Color { surface == .nexAgent ? Theme.nexAgentBorder : Theme.border }

    var body: some View {
        if !cards.isEmpty {
            VStack(alignment: .leading, spacing: 6) {
                ForEach(cards) { card in
                    let active = selectedID == card.id
                    HStack(spacing: 8) {
                        Button { onPreview(card) } label: {
                            HStack(spacing: 7) {
                                Image(systemName: "doc.text")
                                    .font(.system(size: 12.5, weight: .medium))
                                    .foregroundStyle(accent)
                                Text(card.previewLine)
                                    .font(.system(size: 12.5))
                                    .foregroundStyle(ink)
                                    .lineLimit(1)
                                    .truncationMode(.tail)
                                Text("\(card.charCount) 字")
                                    .font(.system(size: 10.5).monospacedDigit())
                                    .foregroundStyle(muted)
                                    .fixedSize()
                                Spacer(minLength: 4)
                            }
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .help("点击查看全文")
                        .accessibilityLabel("查看粘贴文本：\(card.previewLine)")

                        Button("在文本框中显示") { onShowInInput(card) }
                            .buttonStyle(.plain)
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(accent)
                            .fixedSize()
                            .disabled(disabled)

                        Button { onRemove(card) } label: {
                            Image(systemName: "xmark")
                                .font(.system(size: 10, weight: .semibold))
                                .foregroundStyle(muted)
                                .frame(width: 22, height: 22)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .disabled(disabled)
                        .help("移除")
                        .accessibilityLabel("移除粘贴文本")
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(fill, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                            .strokeBorder(active ? accent : border, lineWidth: active ? 1.5 : 1)
                    )
                }
            }
        }
    }
}

/// Full-text viewer for a pasted text card, preserving newlines and indentation verbatim.
/// Shown in the right-side pane on macOS and in a sheet on iOS.
struct PastedTextPreviewPane: View {
    let card: PastedTextCard
    var surface: PastedTextSurface = .nexAgent
    var onShowInInput: (() -> Void)? = nil
    let onClose: () -> Void
    @State private var copied = false

    private var ink: Color { surface == .nexAgent ? Theme.nexAgentInk : Theme.foreground }
    private var muted: Color { surface == .nexAgent ? Theme.nexAgentMuted : Theme.muted }
    private var accent: Color { surface == .nexAgent ? Theme.nexAgentAccent : Theme.brand }
    private var headerBg: Color { surface == .nexAgent ? Theme.nexAgentSurface : Theme.card }
    private var canvasBg: Color { surface == .nexAgent ? Theme.nexAgentNav : Theme.background }
    private var border: Color { surface == .nexAgent ? Theme.nexAgentBorder : Theme.border }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Image(systemName: "doc.text")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(accent)
                VStack(alignment: .leading, spacing: 1) {
                    Text("粘贴文本")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(ink)
                    Text("\(card.charCount) 字 · \(card.lineCount) 行")
                        .font(.system(size: 11).monospacedDigit())
                        .foregroundStyle(muted)
                }
                Spacer(minLength: 4)
                if let onShowInInput {
                    Button("在文本框中显示") { onShowInInput() }
                        .buttonStyle(.plain)
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(accent)
                        .padding(.horizontal, 8).padding(.vertical, 4)
                        .background(accent.opacity(0.12), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                Button {
                    copyToPasteboard(card.text)
                    copied = true
                    Task {
                        try? await Task.sleep(for: .milliseconds(1400))
                        copied = false
                    }
                } label: {
                    Image(systemName: copied ? "checkmark" : "doc.on.doc")
                        .font(.system(size: 12))
                        .foregroundStyle(copied ? accent : muted)
                        .frame(width: 26, height: 26)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help(copied ? "已复制" : "复制全文")
                .accessibilityLabel("复制全文")

                Button(action: onClose) {
                    Image(systemName: "xmark")
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(muted)
                        .frame(width: 26, height: 26)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help("关闭预览")
                .accessibilityLabel("关闭预览")
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 10)
            .background(headerBg)

            Divider().overlay(border)

            ScrollView {
                Text(verbatim: card.text)
                    .font(.system(size: 12.5, design: .monospaced))
                    .foregroundStyle(ink)
                    .lineSpacing(4)
                    .multilineTextAlignment(.leading)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .textSelection(.enabled)
                    .padding(14)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(canvasBg)
        }
    }

    private func copyToPasteboard(_ text: String) {
        #if os(macOS)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
        #else
        UIPasteboard.general.string = text
        #endif
    }
}
