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

private enum CodeAttribution {
    static func attributedLine(
        _ line: String,
        language: String,
        size: CGFloat,
        plain: Bool,
        onAccent: Bool
    ) -> AttributedString {
        guard !line.isEmpty else {
            var space = AttributedString(" ")
            space.font = .system(size: size, design: .monospaced)
            return space
        }
        if plain || onAccent {
            var attr = AttributedString(line)
            attr.font = .system(size: size, design: .monospaced)
            attr.foregroundColor = onAccent ? .white : Theme.foreground
            return attr
        }
        return attributedTokens(CodeSyntax.tokenize(line, language: language), size: size, mark: nil)
    }

    static func attributedPieces(
        _ pieces: [DiffPiece],
        language: String,
        size: CGFloat
    ) -> AttributedString {
        let joinedEmpty = pieces.allSatisfy { $0.text.isEmpty }
        guard !joinedEmpty else {
            var space = AttributedString(" ")
            space.font = .system(size: size, design: .monospaced)
            return space
        }
        var out = AttributedString()
        for piece in pieces where !piece.text.isEmpty {
            let tokens = CodeSyntax.tokenize(piece.text, language: language)
            out.append(attributedTokens(tokens, size: size, mark: piece.change))
        }
        return out
    }

    private static func attributedTokens(
        _ tokens: [CodeToken],
        size: CGFloat,
        mark: DiffChange?
    ) -> AttributedString {
        var out = AttributedString()
        let markBackground: Color? = switch mark {
        case .add?: CodeBlockColors.addMarkBackground
        case .del?: CodeBlockColors.delMarkBackground
        case nil: nil
        }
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

/// A fenced code block with language header, copy button, line numbers and lightweight syntax colour.
struct CodeBlockView: View {
    let code: String
    var language: String = ""
    var fontSize: CGFloat = 14
    var onAccent: Bool = false

    @State private var copied = false
    @State private var resetTask: Task<Void, Never>?

    private var cleanCode: String {
        code.hasSuffix("\n") ? String(code.dropLast()) : code
    }

    private var lines: [String] {
        cleanCode.components(separatedBy: "\n")
    }

    private var codeSize: CGFloat {
        max(11.5, fontSize - 1.5)
    }

    var body: some View {
        let allLines = lines
        let plain = allLines.count > CodeSyntax.maxHighlightedLines || onAccent
        let langID = language.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let label = CodeSyntax.languageLabel(language)
        let digits = max(2, String(allLines.count).count)
        let gutterWidth = CGFloat(digits) * (codeSize * 0.65) + 16
        let cardFill = onAccent ? Theme.onUserBubble.opacity(0.12) : Theme.card
        let cardBorder = onAccent ? Theme.onUserBubble.opacity(0.20) : Theme.border
        let headerInk = onAccent ? Theme.onUserBubble.opacity(0.80) : Theme.foreground.opacity(0.6)
        let gutterInk = onAccent ? Theme.onUserBubble.opacity(0.48) : CodeBlockColors.gutter
        let lineHeight = codeSize * 1.65

        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                Text(label)
                    .font(Theme.font(12, weight: .medium))
                    .foregroundStyle(headerInk)
                    .lineLimit(1)
                Spacer(minLength: 8)
                copyButton(ink: headerInk)
            }
            .padding(.leading, 12)
            .padding(.trailing, 8)
            .frame(height: 36)

            Rectangle()
                .fill(cardBorder)
                .frame(height: 1)

            let listing = Group {
                if allLines.count > 24 {
                    ScrollView([.horizontal, .vertical], showsIndicators: true) {
                        LazyVStack(alignment: .leading, spacing: 0) {
                            ForEach(Array(allLines.enumerated()), id: \.offset) { index, line in
                                codeRow(
                                    index: index,
                                    line: line,
                                    langID: langID,
                                    plain: plain,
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
                            ForEach(Array(allLines.enumerated()), id: \.offset) { index, line in
                                codeRow(
                                    index: index,
                                    line: line,
                                    langID: langID,
                                    plain: plain,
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
            listing
        }
        .frame(maxWidth: onAccent ? nil : .infinity, alignment: .leading)
        .background(cardFill, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(cardBorder, lineWidth: 1)
        )
        .onDisappear { resetTask?.cancel() }
    }

    private func codeRow(
        index: Int,
        line: String,
        langID: String,
        plain: Bool,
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

            Text(CodeAttribution.attributedLine(line, language: langID, size: codeSize, plain: plain, onAccent: onAccent))
                .fixedSize(horizontal: true, vertical: false)
                .textSelection(.enabled)
                .padding(.leading, 12)
                .padding(.trailing, 14)
        }
        .frame(minHeight: lineHeight, alignment: .leading)
    }

    private func copyButton(ink: Color) -> some View {
        Button {
            #if os(macOS)
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(cleanCode, forType: .string)
            #else
            UIPasteboard.general.string = cleanCode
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
    }
}

/// Diagonal hatch bar for deleted diff lines (matches Web `repeating-linear-gradient(45deg, ...)`).
private struct DiffDeletedBar: View {
    var body: some View {
        Canvas { context, size in
            var path = Path()
            let step: CGFloat = 4
            var y: CGFloat = -size.width
            while y < size.height + size.width {
                path.move(to: CGPoint(x: 0, y: y + size.width))
                path.addLine(to: CGPoint(x: size.width, y: y))
                y += step
            }
            context.stroke(path, with: .color(CodeBlockColors.del), lineWidth: 1.5)
        }
        .frame(width: 3)
        .clipped()
    }
}

/// One file's unified diff: head-truncated file path, `+N −M`, tinted add/del rows with word marks,
/// and clickable folded unchanged blocks.
struct DiffBlockView: View {
    let file: DiffFile
    var note: String? = nil
    var fontSize: CGFloat = 13.5

    @State private var opened: Set<Int> = []
    @State private var containerWidth: CGFloat = 0

    private var codeSize: CGFloat {
        max(11.5, fontSize - 1)
    }

    private var language: String {
        CodeSyntax.extensionLanguage(of: file.path)
    }

    private var maxLineNumber: Int {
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
        return highest
    }

    private var visibleRowCount: Int {
        file.lines.enumerated().reduce(0) { total, pair in
            switch pair.element {
            case .row, .hunk: return total + 1
            case .fold(let rows): return total + (opened.contains(pair.offset) ? rows.count : 1)
            }
        }
    }

    var body: some View {
        let digits = max(2, String(maxLineNumber).count)
        let gutterWidth = CGFloat(digits) * (codeSize * 0.65) + 16
        let lineHeight = codeSize * 1.65
        let isLong = visibleRowCount > 18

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

            Group {
                if isLong {
                    ScrollView([.horizontal, .vertical], showsIndicators: true) {
                        diffContent(gutterWidth: gutterWidth, lineHeight: lineHeight)
                    }
                    .frame(maxHeight: 420)
                } else {
                    ScrollView(.horizontal, showsIndicators: true) {
                        diffContent(gutterWidth: gutterWidth, lineHeight: lineHeight)
                    }
                }
            }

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
    }

    private func recordWidth(_ width: CGFloat) {
        let floored = floor(width)
        guard floored > 0, abs(floored - containerWidth) >= 1 else { return }
        containerWidth = floored
    }

    private func diffContent(gutterWidth: CGFloat, lineHeight: CGFloat) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(Array(file.lines.enumerated()), id: \.offset) { index, line in
                switch line {
                case .hunk(let text):
                    diffHunk(text, gutterWidth: gutterWidth)
                case .fold(let rows):
                    if opened.contains(index) {
                        ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
                            diffRow(row, gutterWidth: gutterWidth, lineHeight: lineHeight)
                        }
                    } else {
                        diffFold(count: rows.count, gutterWidth: gutterWidth) {
                            opened.insert(index)
                        }
                    }
                case .row(let row):
                    diffRow(row, gutterWidth: gutterWidth, lineHeight: lineHeight)
                }
            }
        }
        .frame(minWidth: max(0, containerWidth), alignment: .leading)
        .padding(.vertical, 8)
    }

    private func diffRow(_ row: DiffRow, gutterWidth: CGFloat, lineHeight: CGFloat) -> some View {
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

            Text(CodeAttribution.attributedPieces(row.pieces, language: language, size: codeSize))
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
