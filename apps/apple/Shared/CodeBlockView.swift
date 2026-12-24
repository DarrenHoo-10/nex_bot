import Foundation
import SwiftUI
import NexClientKit
#if os(macOS)
import AppKit
#else
import UIKit
#endif

// Code blocks and unified diffs (docs/plans/2026-12-16-tone-ui-redesign.md §11),
// ported from `src/personal/ui/code-block.tsx` and `src/personal/code-block.css`.

enum CodeBlockColors {
    static let add = Theme.dynamic(light: 0x1F8A5B, dark: 0x3DD68C)
    static let del = Theme.dynamic(light: 0xD3423A, dark: 0xFF6B63)
    static let keyword = Theme.dynamic(light: 0x3569E8, dark: 0x8FB6FF)
    static let string = Theme.dynamic(light: 0xB4541A, dark: 0xF0A868)
    static let comment = Theme.foreground.opacity(0.45)
    static let gutter = Theme.foreground.opacity(0.35)
    static let addRowBackground = add.opacity(0.09)
    static let delRowBackground = del.opacity(0.08)
    static let addMarkBackground = add.opacity(0.24)
    static let delMarkBackground = del.opacity(0.22)
}

@MainActor private enum CodeAttribution {
    private static let maxHighlightedLineBytes = 8_000

    private struct LineKey: Hashable {
        let line: UTF8StringKey
        let language: String
        let sizeBits: UInt64
        let plain: Bool
        let onAccent: Bool
        let isDark: Bool
    }

    private struct DiffLineKey: Hashable {
        let pieces: [DiffPiece]
        let language: String
        let sizeBits: UInt64
        let isDark: Bool

        static func == (lhs: Self, rhs: Self) -> Bool {
            lhs.sizeBits == rhs.sizeBits && lhs.isDark == rhs.isDark && lhs.language == rhs.language
                && lhs.pieces.count == rhs.pieces.count
                && zip(lhs.pieces, rhs.pieces).allSatisfy { $0.change == $1.change && UTF8StringKey.equals($0.text, $1.text) }
        }

        func hash(into hasher: inout Hasher) {
            hasher.combine(pieces)
            hasher.combine(language)
            hasher.combine(sizeBits)
            hasher.combine(isDark)
        }
    }

    private static let lineCache = BoundedValueCache<LineKey, AttributedString>(
        countLimit: 2048,
        maxEntryCost: 8_000,
        maxTotalCost: 2_000_000
    )

    private static let diffLineCache = BoundedValueCache<DiffLineKey, AttributedString>(
        countLimit: 2048,
        maxEntryCost: 8_000,
        maxTotalCost: 2_000_000
    )

    static func attributedLine(
        _ line: String,
        language: String,
        size: CGFloat,
        plain: Bool,
        onAccent: Bool,
        isDark: Bool
    ) -> AttributedString {
        guard !line.isEmpty else {
            var space = AttributedString(" ")
            space.font = .system(size: size, design: .monospaced)
            return space
        }
        let bytes = line.utf8.count
        let renderPlain = plain || onAccent || bytes > maxHighlightedLineBytes
        let cacheable = bytes + 16 <= maxHighlightedLineBytes
        let key: LineKey? = cacheable ? LineKey(
            line: UTF8StringKey(line),
            language: renderPlain ? "" : language,
            sizeBits: Double(size).bitPattern,
            plain: renderPlain,
            onAccent: onAccent,
            isDark: isDark
        ) : nil
        if let key, let hit = lineCache.get(key) { return hit }
        let built: AttributedString
        if renderPlain {
            var attr = AttributedString(line)
            attr.font = .system(size: size, design: .monospaced)
            attr.foregroundColor = onAccent ? Theme.onUserBubble : Theme.foreground
            built = attr
        } else {
            built = attributedTokens(CodeSyntax.tokenize(line, language: language), size: size, mark: nil)
        }
        if let key { lineCache.set(built, for: key, cost: bytes + 16) }
        return built
    }

    static func attributedPieces(
        _ pieces: [DiffPiece],
        language: String,
        size: CGFloat,
        isDark: Bool
    ) -> AttributedString {
        var totalBytes = 0
        for piece in pieces { totalBytes += piece.text.utf8.count }
        guard totalBytes > 0 else {
            var space = AttributedString(" ")
            space.font = .system(size: size, design: .monospaced)
            return space
        }
        let renderPlain = totalBytes > maxHighlightedLineBytes
        let cost = totalBytes + pieces.count * 8 + 16
        let key: DiffLineKey? = cost <= maxHighlightedLineBytes ? DiffLineKey(
            pieces: pieces,
            language: renderPlain ? "" : language,
            sizeBits: Double(size).bitPattern,
            isDark: isDark
        ) : nil
        if let key, let hit = diffLineCache.get(key) { return hit }
        var out = AttributedString()
        for piece in pieces where !piece.text.isEmpty {
            if renderPlain {
                var part = AttributedString(piece.text)
                part.font = .system(size: size, design: .monospaced)
                part.foregroundColor = Theme.foreground
                if let bg = Self.markBackground(for: piece.change) {
                    part.backgroundColor = bg
                }
                out.append(part)
            } else {
                let tokens = CodeSyntax.tokenize(piece.text, language: language)
                out.append(attributedTokens(tokens, size: size, mark: piece.change))
            }
        }
        if let key { diffLineCache.set(out, for: key, cost: cost) }
        return out
    }

    private static func markBackground(for mark: DiffChange?) -> Color? {
        switch mark {
        case .add?: CodeBlockColors.addMarkBackground
        case .del?: CodeBlockColors.delMarkBackground
        case nil: nil
        }
    }

    private static func attributedTokens(
        _ tokens: [CodeToken],
        size: CGFloat,
        mark: DiffChange?
    ) -> AttributedString {
        var out = AttributedString()
        let markBackground = Self.markBackground(for: mark)
        for token in tokens {
            var part = AttributedString(token.text)
            switch token.kind {
            case .plain:
                part.font = .system(size: size, design: .monospaced)
                part.foregroundColor = Theme.foreground
            case .keyword:
                part.font = .system(size: size, design: .monospaced)
                part.foregroundColor = CodeBlockColors.keyword
            case .string, .number:
                part.font = .system(size: size, design: .monospaced)
                part.foregroundColor = CodeBlockColors.string
            case .comment:
                part.font = Font.system(size: size, design: .monospaced).italic()
                part.foregroundColor = CodeBlockColors.comment
            case .call:
                part.font = .system(size: size, weight: .semibold, design: .monospaced)
                part.foregroundColor = Theme.foreground
            }
            if let markBackground {
                part.backgroundColor = markBackground
            }
            out.append(part)
        }
        return out
    }
}

/// Non-observable prefix splitter so large code blocks count lines in UTF-8 and
/// materialize only the visible prefix until the reader asks for more.
@MainActor private final class CodeLineMemo {
    private var source: String?
    private var trimmedEnd: String.Index = "".startIndex
    private var cursor: String.Index = "".startIndex
    private var reachedEnd = false
    private var lines: [String] = []
    private var totalCount = 0

    func slice(of code: String, limit: Int) -> (lines: [String], shown: Int, total: Int) {
        if let existing = source, UTF8StringKey.equals(existing, code) {
            // Reuse previously counted and materialized prefix for byte-identical input.
        } else {
            source = code
            let end = code.hasSuffix("\n") ? code.index(before: code.endIndex) : code.endIndex
            trimmedEnd = end
            cursor = code.startIndex
            reachedEnd = false
            lines.removeAll(keepingCapacity: true)
            var count = 1
            for byte in code[..<end].utf8 where byte == 10 {
                count += 1
            }
            totalCount = count
        }
        guard let current = source else { return ([""], 1, 1) }
        let target = max(1, min(limit, totalCount))
        if lines.count < target && !reachedEnd {
            let utf8 = current.utf8
            let end = trimmedEnd
            while lines.count < target && !reachedEnd {
                var i = cursor
                while i < end && utf8[i] != 10 {
                    i = utf8.index(after: i)
                }
                lines.append(String(current[cursor..<i]))
                if i < end {
                    cursor = utf8.index(after: i)
                } else {
                    reachedEnd = true
                }
            }
        }
        return (lines, min(target, lines.count), totalCount)
    }
}

private struct CodeCopyButton: View {
    let code: String
    let ink: Color
    @State private var copied = false
    @State private var resetTask: Task<Void, Never>?

    var body: some View {
        Button {
            let clean = code.hasSuffix("\n") ? String(code.dropLast()) : code
            #if os(macOS)
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(clean, forType: .string)
            #else
            UIPasteboard.general.string = clean
            #endif
            copied = true
            resetTask?.cancel()
            resetTask = Task {
                try? await Task.sleep(for: .milliseconds(1500))
                guard !Task.isCancelled else { return }
                copied = false
            }
        } label: {
            HStack(spacing: 4) {
                Image(systemName: copied ? "checkmark" : "doc.on.doc")
                    .font(.system(size: 11, weight: copied ? .bold : .regular))
                Text(copied ? "已复制" : "复制")
                    .font(Theme.font(12, weight: .medium))
            }
            .foregroundStyle(copied ? CodeBlockColors.add : ink)
            .padding(.horizontal, 7)
            .frame(height: 24)
            .contentShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
        }
        .buttonStyle(.plain)
        .accessibilityLabel(copied ? "已复制" : "复制代码")
        .onDisappear { resetTask?.cancel() }
    }
}

#if os(macOS)
private struct CodeFoldFooter: View {
    let shown: Int
    let total: Int
    let expanded: Bool
    let pageSize: Int
    let border: Color
    let ink: Color
    let actionInk: Color
    let onExpand: (Int) -> Void
    let onCollapse: () -> Void

    var body: some View {
        let remaining = max(0, total - shown)
        let step = remaining <= pageSize + 40 ? remaining : pageSize
        VStack(spacing: 0) {
            Rectangle()
                .fill(border)
                .frame(height: 1)
            HStack(spacing: 12) {
                Text("\(shown) / \(total) 行")
                    .font(Theme.font(11.5))
                    .monospacedDigit()
                    .foregroundStyle(ink)
                Spacer(minLength: 8)
                if remaining > 0 {
                    Button(step == remaining ? "展开剩余 \(remaining) 行" : "再显示 \(step) 行") {
                        onExpand(step)
                    }
                    .buttonStyle(.plain)
                    .font(Theme.font(11.5, weight: .medium))
                    .foregroundStyle(actionInk)
                    .contentShape(Rectangle())
                }
                if expanded {
                    Button("收起", action: onCollapse)
                        .buttonStyle(.plain)
                        .font(Theme.font(11.5, weight: .medium))
                        .foregroundStyle(ink)
                        .contentShape(Rectangle())
                }
            }
            .padding(.horizontal, 12)
            .frame(height: 30)
        }
    }
}
#endif

/// A fenced code block with language header, copy button, line numbers and lightweight syntax colour.
struct CodeBlockView: View {
    #if os(macOS)
    private static let previewLineLimit = 24
    private static let expandPageSize = 200
    #endif

    let code: String
    var language: String = ""
    var fontSize: CGFloat = 14
    var onAccent: Bool = false
    #if os(macOS)
    var blockKey: MarkdownBlockKey? = nil
    #endif

    @Environment(\.colorScheme) private var colorScheme
    @State private var lineMemo = CodeLineMemo()
    #if os(macOS)
    @Environment(\.transcriptContentResize) private var contentResize
    @Environment(\.markdownBlockExpansions) private var expansions
    @State private var visibleLineLimit: Int?
    #endif

    private var codeSize: CGFloat {
        max(11.5, fontSize - 1.5)
    }

    #if os(macOS)
    private var currentLineLimit: Int {
        visibleLineLimit ?? blockKey.flatMap { expansions?.limit(for: $0) } ?? Self.previewLineLimit
    }

    private func expand(by step: Int) {
        contentResize?(.expand)
        let next = currentLineLimit + step
        visibleLineLimit = next
        if let blockKey { expansions?.setLimit(next, for: blockKey) }
    }

    private func collapse() {
        contentResize?(.collapse)
        visibleLineLimit = Self.previewLineLimit
        if let blockKey { expansions?.clear(for: blockKey) }
    }
    #endif

    var body: some View {
        #if os(macOS)
        let activeLimit = currentLineLimit
        let slice = lineMemo.slice(of: code, limit: activeLimit)
        #else
        let slice = lineMemo.slice(of: code, limit: .max)
        #endif
        let lines = slice.lines
        let shownLines = slice.shown
        let totalLines = slice.total
        let plain = totalLines > CodeSyntax.maxHighlightedLines || onAccent
        let isDark = colorScheme == .dark
        let langID = language.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let label = CodeSyntax.languageLabel(language)
        let digits = max(2, String(totalLines).count)
        let gutterWidth = CGFloat(digits) * (codeSize * 0.65) + 16
        let cardFill = onAccent ? Theme.onUserBubble.opacity(0.12) : Theme.card
        let cardBorder = onAccent ? Theme.onUserBubble.opacity(0.20) : Theme.border
        let headerInk = onAccent ? Theme.onUserBubble.opacity(0.80) : Theme.foreground.opacity(0.6)
        let gutterInk = onAccent ? Theme.onUserBubble.opacity(0.48) : CodeBlockColors.gutter
        let lineHeight = codeSize * 1.65
        #if os(macOS)
        let isLong = totalLines > Self.previewLineLimit
        let isExpanded = isLong && activeLimit > Self.previewLineLimit
        let actionInk = Theme.brandInk
        #endif

        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                Text(label)
                    .font(Theme.font(12, weight: .medium))
                    .foregroundStyle(headerInk)
                    .lineLimit(1)
                Spacer(minLength: 8)
                #if os(macOS)
                if isExpanded {
                    Button("收起", action: collapse)
                    .buttonStyle(.plain)
                    .font(Theme.font(12, weight: .medium))
                    .foregroundStyle(headerInk)
                    .padding(.horizontal, 6)
                    .frame(height: 24)
                    .contentShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                #endif
                CodeCopyButton(code: code, ink: headerInk)
            }
            .padding(.leading, 12)
            .padding(.trailing, 8)
            .frame(height: 36)

            Rectangle()
                .fill(cardBorder)
                .frame(height: 1)

            #if os(macOS)
            // Keep vertical scrolling and momentum with the enclosing scroll view on macOS.
            ScrollView(.horizontal, showsIndicators: true) {
                VStack(alignment: .leading, spacing: 0) {
                    ForEach(0..<shownLines, id: \.self) { index in
                        codeRow(
                            index: index,
                            line: lines[index],
                            langID: langID,
                            plain: plain,
                            isDark: isDark,
                            gutterWidth: gutterWidth,
                            gutterInk: gutterInk,
                            border: cardBorder,
                            lineHeight: lineHeight
                        )
                    }
                }
                .padding(.vertical, 8)
            }
            .scrollBounceBehavior(.basedOnSize, axes: .horizontal)

            if isLong {
                CodeFoldFooter(
                    shown: shownLines,
                    total: totalLines,
                    expanded: isExpanded,
                    pageSize: Self.expandPageSize,
                    border: cardBorder,
                    ink: headerInk,
                    actionInk: actionInk,
                    onExpand: expand,
                    onCollapse: collapse
                )
            }
            #else
            Group {
                if totalLines > 24 {
                    ScrollView([.horizontal, .vertical], showsIndicators: true) {
                        LazyVStack(alignment: .leading, spacing: 0) {
                            ForEach(0..<shownLines, id: \.self) { index in
                                codeRow(
                                    index: index,
                                    line: lines[index],
                                    langID: langID,
                                    plain: plain,
                                    isDark: isDark,
                                    gutterWidth: gutterWidth,
                                    gutterInk: gutterInk,
                                    border: cardBorder,
                                    lineHeight: lineHeight
                                )
                            }
                        }
                        .padding(.vertical, 8)
                    }
                    .frame(maxHeight: 440)
                } else {
                    ScrollView(.horizontal, showsIndicators: true) {
                        VStack(alignment: .leading, spacing: 0) {
                            ForEach(0..<shownLines, id: \.self) { index in
                                codeRow(
                                    index: index,
                                    line: lines[index],
                                    langID: langID,
                                    plain: plain,
                                    isDark: isDark,
                                    gutterWidth: gutterWidth,
                                    gutterInk: gutterInk,
                                    border: cardBorder,
                                    lineHeight: lineHeight
                                )
                            }
                        }
                        .padding(.vertical, 8)
                    }
                }
            }
            #endif
        }
        .frame(maxWidth: onAccent ? nil : .infinity, alignment: .leading)
        .background(cardFill, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(cardBorder, lineWidth: 1)
        )
        #if os(macOS)
        .onChange(of: totalLines) { _, count in
            if count <= Self.previewLineLimit && activeLimit != Self.previewLineLimit {
                visibleLineLimit = Self.previewLineLimit
                if let blockKey { expansions?.clear(for: blockKey) }
            }
        }
        #endif
    }

    private func codeRow(
        index: Int,
        line: String,
        langID: String,
        plain: Bool,
        isDark: Bool,
        gutterWidth: CGFloat,
        gutterInk: Color,
        border: Color,
        lineHeight: CGFloat
    ) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 0) {
            Text("\(index + 1)")
                .font(.system(size: codeSize, design: .monospaced))
                .monospacedDigit()
                .foregroundStyle(gutterInk)
                .frame(width: gutterWidth, alignment: .trailing)
                .padding(.trailing, 8)
                .overlay(alignment: .trailing) {
                    Rectangle().fill(border).frame(width: 1)
                }
                .accessibilityHidden(true)

            Text(CodeAttribution.attributedLine(line, language: langID, size: codeSize, plain: plain, onAccent: onAccent, isDark: isDark))
                .fixedSize(horizontal: true, vertical: false)
                .textSelection(.enabled)
                .padding(.leading, 12)
                .padding(.trailing, 14)
        }
        .frame(minHeight: lineHeight, alignment: .leading)
    }
}

/// Diagonal hatch bar for deleted diff lines (matches Web `repeating-linear-gradient(45deg, ...)`).
private struct DiffDeletedHatch: Shape {
    func path(in rect: CGRect) -> Path {
        var path = Path()
        let step: CGFloat = 4
        var y = -rect.width
        while y < rect.height + rect.width {
            path.move(to: CGPoint(x: 0, y: y + rect.width))
            path.addLine(to: CGPoint(x: rect.width, y: y))
            y += step
        }
        return path
    }
}

private struct DiffDeletedBar: View {
    var body: some View {
        DiffDeletedHatch()
            .stroke(CodeBlockColors.del, lineWidth: 1.5)
            .frame(width: 3)
            .clipped()
    }
}

@MainActor private final class DiffBlockMemo {
    private var file: DiffFile?
    private var maxLineNumber = 1
    private var language = ""

    func meta(for file: DiffFile) -> (maxLineNumber: Int, language: String) {
        if self.file == file {
            return (maxLineNumber, language)
        }
        var highest = 1
        for line in file.lines {
            switch line {
            case .row(let row):
                if let n = row.old { highest = max(highest, n) }
                if let n = row.cur { highest = max(highest, n) }
            case .fold(let rows):
                for row in rows {
                    if let n = row.old { highest = max(highest, n) }
                    if let n = row.cur { highest = max(highest, n) }
                }
            case .hunk:
                break
            }
        }
        self.file = file
        self.maxLineNumber = highest
        self.language = CodeSyntax.extensionLanguage(of: file.path)
        return (highest, self.language)
    }
}

/// One file's unified diff: head-truncated file path, `+N −M`, tinted add/del rows with word marks,
/// and clickable folded unchanged blocks.
struct DiffBlockView: View {
    #if os(macOS)
    private static let previewRowLimit = 18
    private static let expandPageSize = 200

    private struct VisibleDiffID: Hashable {
        let lineIndex: Int
        let subIndex: Int
    }

    private enum VisibleDiffItem: Identifiable {
        case hunk(lineIndex: Int, text: String)
        case fold(lineIndex: Int, count: Int)
        case row(lineIndex: Int, subIndex: Int, row: DiffRow)

        var id: VisibleDiffID {
            switch self {
            case .hunk(let lineIndex, _): VisibleDiffID(lineIndex: lineIndex, subIndex: -2)
            case .fold(let lineIndex, _): VisibleDiffID(lineIndex: lineIndex, subIndex: -1)
            case .row(let lineIndex, let subIndex, _): VisibleDiffID(lineIndex: lineIndex, subIndex: subIndex)
            }
        }
    }
    #endif

    let file: DiffFile
    #if os(iOS)
    var scrollsVertically = true
    #endif
    var note: String? = nil
    var fontSize: CGFloat = 13.5
    #if os(macOS)
    var blockKey: MarkdownBlockKey? = nil
    #endif

    @Environment(\.colorScheme) private var colorScheme
    @State private var containerWidth: CGFloat = 0
    @State private var memo = DiffBlockMemo()
    #if os(macOS)
    @Environment(\.transcriptContentResize) private var contentResize
    @Environment(\.markdownBlockExpansions) private var expansions
    @State private var opened: Set<Int>?
    @State private var visibleRowLimit: Int?
    #else
    @State private var opened: Set<Int> = []
    #endif

    private var codeSize: CGFloat {
        max(11.5, fontSize - 1)
    }

    #if os(macOS)
    private var currentOpened: Set<Int> {
        opened ?? blockKey.flatMap { expansions?.opened(for: $0) } ?? []
    }

    private var currentRowLimit: Int {
        visibleRowLimit ?? blockKey.flatMap { expansions?.limit(for: $0) } ?? Self.previewRowLimit
    }

    private func expand(by step: Int) {
        contentResize?(.expand)
        let next = currentRowLimit + step
        visibleRowLimit = next
        if let blockKey { expansions?.set(limit: next, opened: currentOpened, for: blockKey) }
    }

    private func openFold(at index: Int, count: Int) {
        contentResize?(.expand)
        var nextOpened = currentOpened
        nextOpened.insert(index)
        let nextLimit = currentRowLimit + min(max(0, count - 1), Self.expandPageSize)
        opened = nextOpened
        visibleRowLimit = nextLimit
        if let blockKey { expansions?.set(limit: nextLimit, opened: nextOpened, for: blockKey) }
    }

    private func collapse() {
        contentResize?(.collapse)
        opened = []
        visibleRowLimit = Self.previewRowLimit
        if let blockKey { expansions?.clear(for: blockKey) }
    }

    private func visibleSlice(limit: Int, opened: Set<Int>) -> (items: [VisibleDiffItem], total: Int) {
        var items: [VisibleDiffItem] = []
        items.reserveCapacity(min(limit, file.lines.count))
        var total = 0
        for (index, line) in file.lines.enumerated() {
            switch line {
            case .hunk(let text):
                if items.count < limit { items.append(.hunk(lineIndex: index, text: text)) }
                total += 1
            case .fold(let rows):
                if opened.contains(index) {
                    if items.count < limit {
                        let take = min(rows.count, limit - items.count)
                        for sub in 0..<take {
                            items.append(.row(lineIndex: index, subIndex: sub, row: rows[sub]))
                        }
                    }
                    total += rows.count
                } else {
                    if items.count < limit { items.append(.fold(lineIndex: index, count: rows.count)) }
                    total += 1
                }
            case .row(let row):
                if items.count < limit { items.append(.row(lineIndex: index, subIndex: 0, row: row)) }
                total += 1
            }
        }
        return (items, total)
    }
    #else
    private var visibleRowCount: Int {
        file.lines.enumerated().reduce(0) { total, pair in
            switch pair.element {
            case .row, .hunk: return total + 1
            case .fold(let rows): return total + (opened.contains(pair.offset) ? rows.count : 1)
            }
        }
    }
    #endif

    var body: some View {
        let meta = memo.meta(for: file)
        let isDark = colorScheme == .dark
        let digits = max(2, String(meta.maxLineNumber).count)
        let gutterWidth = CGFloat(digits) * (codeSize * 0.65) + 16
        let lineHeight = codeSize * 1.65
        #if os(macOS)
        let activeOpened = currentOpened
        let activeLimit = currentRowLimit
        let slice = visibleSlice(limit: activeLimit, opened: activeOpened)
        let totalVisible = slice.total
        let isLong = totalVisible > Self.previewRowLimit
        let canCollapse = (isLong && activeLimit > Self.previewRowLimit) || !activeOpened.isEmpty
        #else
        let isLong = scrollsVertically && visibleRowCount > 18
        #endif

        VStack(alignment: .leading, spacing: 0) {
            // Measure available width so row backgrounds fill the entire block even on short lines.
            Color.clear
                .frame(height: 0)
                .background(
                    GeometryReader { proxy in
                        Color.clear
                            .onAppear { recordWidth(proxy.size.width) }
                            .onChange(of: proxy.size.width) { _, w in recordWidth(w) }
                    }
                )

            HStack(spacing: 7) {
                Image(systemName: "doc.text")
                    .font(.system(size: 12.5))
                    .foregroundStyle(Theme.foreground.opacity(0.6))
                Text(file.path.isEmpty ? "改动" : file.path)
                    .font(.system(size: 12, design: .monospaced))
                    .foregroundStyle(Theme.foreground)
                    .lineLimit(1)
                    .truncationMode(.head)
                    .help(file.path)
                Spacer(minLength: 8)
                #if os(macOS)
                if canCollapse {
                    Button("收起", action: collapse)
                    .buttonStyle(.plain)
                    .font(Theme.font(11.5, weight: .medium))
                    .foregroundStyle(Theme.foreground.opacity(0.6))
                    .padding(.horizontal, 6)
                    .frame(height: 24)
                    .contentShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                #endif
                HStack(spacing: 8) {
                    Text("+\(file.added)")
                        .foregroundStyle(CodeBlockColors.add)
                    Text("−\(file.removed)")
                        .foregroundStyle(CodeBlockColors.del)
                }
                .font(.system(size: 12, design: .monospaced))
                .monospacedDigit()
                .fixedSize()
            }
            .padding(.leading, 12)
            .padding(.trailing, 10)
            .frame(height: 36)

            Rectangle()
                .fill(Theme.border)
                .frame(height: 1)

            #if os(macOS)
            // Keep vertical scrolling and momentum with the enclosing scroll view on macOS.
            ScrollView(.horizontal, showsIndicators: true) {
                VStack(alignment: .leading, spacing: 0) {
                    ForEach(slice.items) { item in
                        switch item {
                        case .hunk(_, let text):
                            diffHunk(text, gutterWidth: gutterWidth)
                        case .fold(let index, let count):
                            diffFold(count: count, gutterWidth: gutterWidth) {
                                openFold(at: index, count: count)
                            }
                        case .row(_, _, let row):
                            diffRow(row, language: meta.language, isDark: isDark, gutterWidth: gutterWidth, lineHeight: lineHeight)
                        }
                    }
                }
                .frame(minWidth: max(0, containerWidth), alignment: .leading)
                .padding(.vertical, 8)
            }
            .scrollBounceBehavior(.basedOnSize, axes: .horizontal)

            if isLong {
                CodeFoldFooter(
                    shown: slice.items.count,
                    total: totalVisible,
                    expanded: canCollapse,
                    pageSize: Self.expandPageSize,
                    border: Theme.border,
                    ink: Theme.foreground.opacity(0.55),
                    actionInk: Theme.brandInk,
                    onExpand: expand,
                    onCollapse: collapse
                )
            }
            #else
            Group {
                if isLong {
                    ScrollView([.horizontal, .vertical], showsIndicators: true) {
                        diffContent(language: meta.language, isDark: isDark, gutterWidth: gutterWidth, lineHeight: lineHeight)
                    }
                    .frame(maxHeight: 420)
                } else {
                    ScrollView(.horizontal, showsIndicators: true) {
                        diffContent(language: meta.language, isDark: isDark, gutterWidth: gutterWidth, lineHeight: lineHeight)
                    }
                }
            }
            #endif

            if let note, !note.isEmpty {
                Rectangle()
                    .fill(Theme.border)
                    .frame(height: 1)
                Text(note)
                    .font(Theme.font(12))
                    .foregroundStyle(Theme.foreground.opacity(0.5))
                    .padding(.horizontal, 12)
                    .padding(.vertical, 7)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(Theme.border, lineWidth: 1)
        )
        #if os(macOS)
        .onChange(of: totalVisible) { _, count in
            if count <= Self.previewRowLimit && activeLimit != Self.previewRowLimit {
                visibleRowLimit = Self.previewRowLimit
                if let blockKey { expansions?.set(limit: nil, opened: currentOpened, for: blockKey) }
            }
        }
        #endif
    }

    private func recordWidth(_ width: CGFloat) {
        let floored = floor(width)
        guard floored > 0, abs(floored - containerWidth) >= 1 else { return }
        containerWidth = floored
    }

    #if !os(macOS)
    private func diffContent(language: String, isDark: Bool, gutterWidth: CGFloat, lineHeight: CGFloat) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(Array(file.lines.enumerated()), id: \.offset) { index, line in
                switch line {
                case .hunk(let text):
                    diffHunk(text, gutterWidth: gutterWidth)
                case .fold(let rows):
                    if opened.contains(index) {
                        ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
                            diffRow(row, language: language, isDark: isDark, gutterWidth: gutterWidth, lineHeight: lineHeight)
                        }
                    } else {
                        diffFold(count: rows.count, gutterWidth: gutterWidth) {
                            opened.insert(index)
                        }
                    }
                case .row(let row):
                    diffRow(row, language: language, isDark: isDark, gutterWidth: gutterWidth, lineHeight: lineHeight)
                }
            }
        }
        .frame(minWidth: max(0, containerWidth), alignment: .leading)
        .padding(.vertical, 8)
    }
    #endif

    private func diffRow(_ row: DiffRow, language: String, isDark: Bool, gutterWidth: CGFloat, lineHeight: CGFloat) -> some View {
        let number = (row.kind == .del ? row.old : row.cur).map(String.init) ?? ""
        let rowBg: Color = switch row.kind {
        case .add: CodeBlockColors.addRowBackground
        case .del: CodeBlockColors.delRowBackground
        case .ctx: .clear
        }
        let numInk: Color = switch row.kind {
        case .add: CodeBlockColors.add
        case .del: CodeBlockColors.del
        case .ctx: CodeBlockColors.gutter
        }

        return HStack(alignment: .firstTextBaseline, spacing: 0) {
            Text(number)
                .font(.system(size: codeSize, design: .monospaced))
                .monospacedDigit()
                .foregroundStyle(numInk)
                .frame(width: gutterWidth, alignment: .trailing)
                .padding(.trailing, 8)
                .overlay(alignment: .trailing) {
                    Rectangle().fill(Theme.border).frame(width: 1)
                }
                .accessibilityHidden(true)

            Text(CodeAttribution.attributedPieces(row.pieces, language: language, size: codeSize, isDark: isDark))
                .fixedSize(horizontal: true, vertical: false)
                .textSelection(.enabled)
                .padding(.leading, 12)
                .padding(.trailing, 14)

            Spacer(minLength: 0)
        }
        .frame(maxWidth: .infinity, minHeight: lineHeight, alignment: .leading)
        .background(rowBg)
        .overlay(alignment: .leading) {
            if row.kind == .add {
                Rectangle().fill(CodeBlockColors.add).frame(width: 3)
            } else if row.kind == .del {
                DiffDeletedBar()
            }
        }
    }

    private func diffHunk(_ text: String, gutterWidth: CGFloat) -> some View {
        Text(text)
            .font(.system(size: 11.5, design: .monospaced))
            .foregroundStyle(Theme.foreground.opacity(0.5))
            .padding(.leading, gutterWidth + 20)
            .padding(.trailing, 12)
            .frame(maxWidth: .infinity, minHeight: 26, alignment: .leading)
            .background(Theme.secondary.opacity(0.7))
            .padding(.vertical, 2)
    }

    private func diffFold(count: Int, gutterWidth: CGFloat, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 6) {
                Image(systemName: "chevron.up.chevron.down")
                    .font(.system(size: 10))
                Text("\(count) 行未改动")
                    .font(Theme.font(11.5))
                    .monospacedDigit()
                Spacer(minLength: 0)
            }
            .foregroundStyle(Theme.foreground.opacity(0.55))
            .padding(.leading, gutterWidth + 20)
            .padding(.trailing, 12)
            .frame(maxWidth: .infinity, minHeight: 26, alignment: .leading)
            .background(Theme.secondary.opacity(0.7))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .padding(.vertical, 2)
        .accessibilityLabel("展开 \(count) 行未改动")
    }
}
