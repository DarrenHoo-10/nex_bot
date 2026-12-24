import SwiftUI
import NexClientKit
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

/// Visual layout for `PastedTextCardStrip`. The compact chip layout is shared by NexBot and NexAgent.
enum PastedTextCardStyle: Equatable, Sendable {
    case detailed
    case compact
}

/// A long plain-text paste (> 200 Unicode scalar values) held as a compact card above the composer.
struct PastedTextCard: Identifiable, Equatable, Hashable, Sendable {
    static let threshold = 200
    static let minimalLabel = "粘贴文本"
    private static let whitespaceScalars = CharacterSet.whitespacesAndNewlines

    let id: UUID
    /// Full original pasted text, preserving newlines and indentation verbatim.
    let text: String
    /// UTF-8 byte length cached once on creation and capped at `CoreClient.cliMaxSendBytes + 1`.
    let cappedUTF8Bytes: Int

    init(id: UUID = UUID(), text: String) {
        self.id = id
        self.text = text
        self.cappedUTF8Bytes = Self.cappedUTF8Count(of: text, limit: CoreClient.cliMaxSendBytes)
    }

    /// Strictly more than `threshold` (200) Unicode scalar values; inspects at most 201 scalars.
    static func shouldConvert(_ text: String) -> Bool {
        var seen = 0
        for _ in text.unicodeScalars {
            seen += 1
            if seen > threshold { return true }
        }
        return false
    }

    /// UTF-8 byte length capped at `limit + 1`. Uses O(1) length for native contiguous UTF-8 storage
    /// and stops after `limit + 1` bytes otherwise (e.g. bridged NSString).
    static func cappedUTF8Count(of text: String, limit: Int) -> Int {
        guard limit >= 0 else { return 0 }
        let cap = limit < Int.max ? limit + 1 : Int.max
        if let contiguous = text.utf8.withContiguousStorageIfAvailable({ $0.count }) {
            return min(contiguous, cap)
        }
        var count = 0
        for _ in text.utf8 {
            count += 1
            if count >= cap { return cap }
        }
        return count
    }

    @inline(__always)
    private static func isWhitespaceScalar(_ scalar: Unicode.Scalar) -> Bool {
        if scalar.value < 0x80 {
            return scalar.value == 0x20 || (scalar.value >= 0x09 && scalar.value <= 0x0D)
        }
        return whitespaceScalars.contains(scalar)
    }

    /// True if `text` contains a scalar outside `CharacterSet.whitespacesAndNewlines`, without copying.
    static func hasNonWhitespace(_ text: String) -> Bool {
        text.unicodeScalars.contains { !isWhitespaceScalar($0) }
    }

    /// Equivalent to `text.trimmingCharacters(in: .whitespacesAndNewlines) == "/"` without copying.
    static func isBareSlash(_ text: String) -> Bool {
        var sawSlash = false
        for scalar in text.unicodeScalars {
            if isWhitespaceScalar(scalar) { continue }
            if !sawSlash && scalar == "/" {
                sawSlash = true
            } else {
                return false
            }
        }
        return sawSlash
    }

    /// Checks whether joining `extraParts` (summing to `extraBytes` UTF-8 bytes), `draft` (trimmed only
    /// when `cards` is empty), and `cards` with `"\n\n"` strictly exceeds `limit` UTF-8 bytes, without
    /// concatenating strings or re-scanning `cards`.
    static func exceedsUTF8Limit(
        extraBytes: Int = 0,
        extraParts: Int = 0,
        draft: String,
        hasDraft: Bool,
        cards: [PastedTextCard],
        limit: Int = CoreClient.cliMaxSendBytes
    ) -> Bool {
        let parts = extraParts + (hasDraft ? 1 : 0) + cards.count
        var total = extraBytes + (parts > 1 ? (parts - 1) * 2 : 0)
        if total > limit { return true }
        for card in cards {
            total += card.cappedUTF8Bytes
            if total > limit { return true }
        }
        guard hasDraft else { return false }
        let remaining = limit - total
        if cappedUTF8Count(of: draft, limit: remaining) <= remaining { return false }
        guard cards.isEmpty else { return true }
        return cappedUTF8Count(of: draft.trimmingCharacters(in: .whitespacesAndNewlines), limit: remaining) > remaining
    }

    /// First non-empty line for concise single-line card preview.
    var previewLine: String {
        for raw in text.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline) {
            let trimmed = raw.trimmingCharacters(in: .whitespaces)
            if !trimmed.isEmpty {
                return trimmed.count > 36 ? String(trimmed.prefix(35)) + "…" : trimmed
            }
        }
        return text.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    var charCount: Int { text.count }
    var lineCount: Int { max(1, text.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline).count) }

    static func ranges(after prefix: [String], cards: [PastedTextCard]) -> [CliPasteRange]? {
        guard !cards.isEmpty else { return nil }
        var start = prefix.reduce(0) { $0 + $1.utf16.count + 2 }
        return cards.map { card in
            let length = card.text.utf16.count
            defer { start += length + 2 }
            return CliPasteRange(start: start, length: length)
        }
    }

    /// Combines typed draft text with the full original text of all pasted cards (preserving newlines and indentation).
    static func combine(draft: String, cards: [PastedTextCard]) -> String {
        guard !cards.isEmpty else { return draft }
        let cardTexts = cards.map(\.text)
        if hasNonWhitespace(draft) {
            return ([draft] + cardTexts).joined(separator: "\n\n")
        }
        return cardTexts.joined(separator: "\n\n")
    }

    /// Inserts a card's full text into the draft without altering newlines or indentation.
    static func appendToDraft(_ draft: String, cardText: String) -> String {
        if draft.isEmpty { return cardText }
        if draft.unicodeScalars.last == "\n" { return draft + cardText }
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
    var style: PastedTextCardStyle = .compact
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
            if style == .compact {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        ForEach(Array(cards.enumerated()), id: \.element.id) { index, card in
                            minimalCard(card, index: index, total: cards.count)
                        }
                    }
                }
                .scrollBounceBehavior(.basedOnSize)
                .fixedSize(horizontal: false, vertical: true)
            } else {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(cards) { card in
                        detailedCard(card)
                    }
                }
            }
        }
    }

    private func minimalCard(_ card: PastedTextCard, index: Int, total: Int) -> some View {
        let active = selectedID == card.id
        #if os(macOS)
        let cornerRadius: CGFloat = 9
        let chipHeight: CGFloat = 28
        let removeWidth: CGFloat = 22
        let leadingPad: CGFloat = 9
        let trailingPad: CGFloat = 2
        #else
        let cornerRadius: CGFloat = 10
        let chipHeight: CGFloat = 34
        let removeWidth: CGFloat = 28
        let leadingPad: CGFloat = 10
        let trailingPad: CGFloat = 4
        #endif
        let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
        let previewLabel = total > 1 ? "查看第 \(index + 1) 段\(PastedTextCard.minimalLabel)" : "查看\(PastedTextCard.minimalLabel)"
        let removeLabel = total > 1 ? "移除第 \(index + 1) 段\(PastedTextCard.minimalLabel)" : "移除\(PastedTextCard.minimalLabel)"
        return HStack(spacing: 2) {
            Button { onPreview(card) } label: {
                HStack(spacing: 5) {
                    Image(systemName: "doc.text")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(accent)
                    Text(PastedTextCard.minimalLabel)
                        .font(Theme.font(12.5, weight: .medium))
                        .foregroundStyle(ink)
                        .lineLimit(1)
                        .fixedSize()
                }
                .padding(.leading, leadingPad)
                .padding(.trailing, trailingPad)
                .frame(minHeight: chipHeight)
                .contentShape(Rectangle())
            }
            .buttonStyle(TonePressStyle(.button))
            .help("点击查看全文")
            .accessibilityLabel(previewLabel)

            Button { onRemove(card) } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(muted)
                    .frame(width: removeWidth, height: chipHeight)
                    .contentShape(Rectangle())
            }
            .buttonStyle(TonePressStyle(.icon))
            .disabled(disabled)
            .opacity(disabled ? 0.45 : 1)
            .help("移除")
            .accessibilityLabel(removeLabel)
        }
        .padding(.trailing, 2)
        .background(fill, in: shape)
        .overlay(
            shape.strokeBorder(active ? accent : border, lineWidth: active ? 1.5 : 1)
        )
        .fixedSize()
    }

    private func detailedCard(_ card: PastedTextCard) -> some View {
        let active = selectedID == card.id
        return HStack(spacing: 8) {
            Button { onPreview(card) } label: {
                HStack(spacing: 7) {
                    Image(systemName: "doc.text")
                        .font(.system(size: 12.5, weight: .medium))
                        .foregroundStyle(accent)
                    Text(card.previewLine)
                        .font(Theme.font(12.5))
                        .foregroundStyle(ink)
                        .lineLimit(1)
                        .truncationMode(.tail)
                    Text("\(card.charCount) 字")
                        .font(Theme.font(10.5).monospacedDigit())
                        .foregroundStyle(muted)
                        .fixedSize()
                    Spacer(minLength: 4)
                }
                .contentShape(Rectangle())
            }
            .chatPress()
            .help("点击查看全文")
            .accessibilityLabel("查看粘贴文本：\(card.previewLine)")

            Button("在文本框中显示") { onShowInInput(card) }
                .chatPress()
                .font(Theme.font(11.5, weight: .medium))
                .foregroundStyle(accent)
                .fixedSize()
                .disabled(disabled)

            Button { onRemove(card) } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(muted)
                    .frame(width: 22, height: 22)
                    .contentShape(Rectangle()).hitSlop()
            }
            .chatPress()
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

/// Full-text viewer for a pasted text card, preserving newlines and indentation verbatim.
/// Shown in the right-side pane on macOS and in a sheet on iOS.
struct PastedTextPreviewPane: View {
    let card: PastedTextCard
    var surface: PastedTextSurface = .nexAgent
    var showsMetadata: Bool? = nil
    var actionsDisabled: Bool = false
    var onShowInInput: (() -> Void)? = nil
    var onRemove: (() -> Void)? = nil
    let onClose: () -> Void
    @State private var copied = false
    @State private var copyResetTask: Task<Void, Never>?

    private var ink: Color { surface == .nexAgent ? Theme.nexAgentInk : Theme.foreground }
    private var muted: Color { surface == .nexAgent ? Theme.nexAgentMuted : Theme.muted }
    private var accent: Color { surface == .nexAgent ? Theme.nexAgentAccent : Theme.brand }
    private var headerBg: Color { surface == .nexAgent ? Theme.nexAgentSurface : Theme.card }
    private var canvasBg: Color { surface == .nexAgent ? Theme.nexAgentNav : Theme.background }
    private var border: Color { surface == .nexAgent ? Theme.nexAgentBorder : Theme.border }
    private var shouldShowMetadata: Bool {
        if let showsMetadata { return showsMetadata }
        #if os(iOS)
        return surface != .nexAgent
        #else
        return true
        #endif
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Image(systemName: "doc.text")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(accent)
                VStack(alignment: .leading, spacing: 1) {
                    Text(PastedTextCard.minimalLabel)
                        .font(Theme.font(13, weight: .semibold))
                        .foregroundStyle(ink)
                        .lineLimit(1)
                        .fixedSize()
                    if shouldShowMetadata {
                        Text("\(card.charCount) 字 · \(card.lineCount) 行")
                            .font(Theme.font(11).monospacedDigit())
                            .foregroundStyle(muted)
                    }
                }
                Spacer(minLength: 4)
                if let onShowInInput {
                    Button(shouldShowMetadata ? "在文本框中显示" : "展开编辑") { onShowInInput() }
                        .chatPress()
                        .font(Theme.font(11.5, weight: .medium))
                        .foregroundStyle(accent)
                        .lineLimit(1)
                        .fixedSize()
                        .padding(.horizontal, 8).padding(.vertical, 4)
                        .background(accent.opacity(0.12), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                        .disabled(actionsDisabled)
                        .opacity(actionsDisabled ? 0.45 : 1)
                }
                if let onRemove {
                    Button {
                        onRemove()
                        onClose()
                    } label: {
                        Image(systemName: "trash")
                            .font(.system(size: 12))
                            .foregroundStyle(muted)
                            .frame(width: 26, height: 26)
                            .contentShape(Rectangle()).hitSlop()
                    }
                    .chatPress()
                    .disabled(actionsDisabled)
                    .opacity(actionsDisabled ? 0.45 : 1)
                    .help("移除")
                    .accessibilityLabel("移除粘贴文本")
                }
                Button {
                    copyToPasteboard(card.text)
                    copied = true
                    copyResetTask?.cancel()
                    copyResetTask = Task {
                        do { try await Task.sleep(for: .milliseconds(1400)) } catch { return }
                        copied = false
                    }
                } label: {
                    Image(systemName: copied ? "checkmark" : "doc.on.doc")
                        .font(.system(size: 12))
                        .foregroundStyle(copied ? accent : muted)
                        .frame(width: 26, height: 26)
                        .contentShape(Rectangle())
                }
                .chatPress()
                .help(copied ? "已复制" : "复制全文")
                .accessibilityLabel("复制全文")

                Button(action: onClose) {
                    Image(systemName: "xmark")
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(muted)
                        .frame(width: 26, height: 26)
                        .contentShape(Rectangle()).hitSlop()
                }
                .chatPress()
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
        .onChange(of: card.id) { _, _ in
            copyResetTask?.cancel()
            copyResetTask = nil
            copied = false
        }
        .onDisappear {
            copyResetTask?.cancel()
            copyResetTask = nil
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
