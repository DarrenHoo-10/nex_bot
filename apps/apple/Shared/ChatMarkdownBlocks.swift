import Foundation
import SwiftUI
import NexClientKit
import NexMarkdown
#if os(macOS)
import AppKit
#else
import UIKit
#endif

/// URL schemes used by native Markdown blocks for previewable file paths and inline Core attachments.
enum ChatLinks {
    static let scheme = "nexbot-file"
    static let attachmentScheme = "nexbot-attachment"

    static func url(forPath path: String, line: Int? = nil, endLine: Int? = nil) -> URL? {
        var c = URLComponents()
        c.scheme = scheme
        c.host = "preview"
        var items = [URLQueryItem(name: "path", value: path)]
        if let line {
            items.append(URLQueryItem(name: "line", value: String(line)))
            if let endLine, endLine >= line { items.append(URLQueryItem(name: "endLine", value: String(endLine))) }
        }
        c.queryItems = items
        return c.url
    }

    /// A file reference as a chip link, carrying its line.
    static func url(for ref: CliFileRef) -> URL? {
        url(forPath: ref.path, line: ref.line, endLine: ref.endLine)
    }

    @MainActor static func sentFileText(_ text: String, enabled: Bool) -> AttributedString {
        guard enabled else { return AttributedString(text) }
        return linkedText(text, matches: CliFileRefs.sentFiles(in: text), color: Theme.nexAgentAccent)
    }

    static func linkedText(_ text: String, matches: [CliFileRefs.TextMatch], color: Color) -> AttributedString {
        guard !matches.isEmpty else { return AttributedString(text) }
        var result = AttributedString(), cursor = text.startIndex
        for (range, label, ref) in matches {
            guard let link = url(for: ref) else { continue }
            result.append(AttributedString(String(text[cursor..<range.lowerBound])))
            var part = AttributedString(label)
            part.link = link
            part.foregroundColor = color
            part.underlineStyle = .single
            result.append(part)
            cursor = range.upperBound
        }
        result.append(AttributedString(String(text[cursor...])))
        return result
    }

    /// The file path of a chip link, nil for ordinary links.
    static func path(from url: URL) -> String? {
        guard url.scheme == scheme else { return nil }
        return URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "path" }?.value
    }

    /// The file and lines of a chip link, nil for ordinary links.
    static func fileRef(from url: URL) -> CliFileRef? {
        guard let file = Self.path(from: url), !file.isEmpty else { return nil }
        let items = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems ?? []
        func number(_ name: String) -> Int? {
            guard let value = items.first(where: { $0.name == name })?.value, let parsed = Int(value), parsed > 0 else { return nil }
            return parsed
        }
        let line = number("line")
        return CliFileRef(path: file, line: line, endLine: line == nil ? nil : number("endLine"))
    }

    static func url(forAttachment id: String, name: String) -> URL? {
        var c = URLComponents()
        c.scheme = attachmentScheme
        c.host = "preview"
        c.queryItems = [
            URLQueryItem(name: "id", value: id),
            URLQueryItem(name: "name", value: name),
        ]
        return c.url
    }

    /// The attachment id and display name of an inline `/api/attachments/<id>` link.
    static func attachment(from url: URL) -> AttachmentLink? {
        guard url.scheme == attachmentScheme else { return nil }
        let items = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems ?? []
        guard let id = items.first(where: { $0.name == "id" })?.value, !id.isEmpty else { return nil }
        let name = items.first(where: { $0.name == "name" })?.value ?? "附件"
        return AttachmentLink(id: id, name: name.isEmpty ? "附件" : name)
    }
}

private struct ChatLocalFileLinksKey: EnvironmentKey { static let defaultValue = false }
extension EnvironmentValues {
    /// Enable only inside a transcript or reader that handles the generated local file links.
    var chatLocalFileLinks: Bool {
        get { self[ChatLocalFileLinksKey.self] }
        set { self[ChatLocalFileLinksKey.self] = newValue }
    }
}

extension View {
    func chatFileLinks(_ open: @escaping @MainActor (ChatFileTarget) -> Void) -> some View {
        environment(\.chatLocalFileLinks, true)
            .environment(\.openURL, OpenURLAction { url in
                let target: ChatFileTarget
                if let file = ChatLinks.fileRef(from: url) { target = .path(file) }
                else if let link = ChatLinks.attachment(from: url) { target = .attachment(link) }
                else { return Markdown.isOpenable(url) ? .systemAction : .discarded }
                Task { @MainActor in open(target) }
                return .handled
            })
    }
}

/// Separate recursive views keep quotes and list items as real block containers across Mac and iOS.
struct ChatMarkdownBlocks: View {
    let blocks: [ChatBlock]
    let fontSize: CGFloat
    var listDepth: Int = 0
    var unorderedDepth: Int = 0
    var inList: Bool = false

    private var blockSpacing: CGFloat {
        inList ? max(5, fontSize * 0.42) : max(8, fontSize * 0.66)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: blockSpacing) {
            ForEach(Array(blocks.enumerated()), id: \.offset) { index, block in
                ChatMarkdownBlock(
                    block: block,
                    fontSize: fontSize,
                    index: index,
                    listDepth: listDepth,
                    unorderedDepth: unorderedDepth
                )
            }
        }
    }
}

private struct ChatMarkdownBlock: View {
    let block: ChatBlock
    let fontSize: CGFloat
    let index: Int
    let listDepth: Int
    let unorderedDepth: Int
    @Environment(\.chatInk) private var ink
    @Environment(\.chatOnAccent) private var onAccent

    @ViewBuilder var body: some View {
        switch block {
        case .paragraph(let content):
            ChatMarkdownInline(content: content, fontSize: fontSize)
        case .heading(let level, let content):
            headingView(level: level, content: content)
        case .code(let language, let text):
            ChatMarkdownCodeBlock(language: language, text: text, fontSize: fontSize)
                .padding(.vertical, 3)
        case .quote(let blocks):
            ChatMarkdownBlocks(
                blocks: blocks,
                fontSize: fontSize,
                listDepth: listDepth,
                unorderedDepth: unorderedDepth
            )
            .environment(\.chatInk, onAccent ? ink.opacity(0.9) : Theme.muted)
            .padding(.leading, 13)
            .padding(.trailing, 10)
            .padding(.vertical, 7)
            .frame(maxWidth: onAccent ? nil : .infinity, alignment: .leading)
            .background(
                onAccent ? Color.white.opacity(0.08) : Theme.wash,
                in: RoundedRectangle(cornerRadius: 8, style: .continuous)
            )
            .overlay(alignment: .leading) {
                RoundedRectangle(cornerRadius: 1.5, style: .continuous)
                    .fill(onAccent ? ink.opacity(0.55) : Theme.borderStrong)
                    .frame(width: 3)
            }
            .padding(.vertical, 2)
        case .list(let start, let items):
            listView(start: start, items: items)
        case .table(let table):
            ChatMarkdownTable(table: table, fontSize: fontSize)
                .padding(.vertical, 4)
        case .rule:
            Rectangle()
                .fill(onAccent ? ink.opacity(0.32) : Theme.border)
                .frame(height: 1)
                .padding(.vertical, 6)
        case .literal(let text):
            Text(text)
                .font(.system(size: fontSize))
                .foregroundStyle(ink)
                .lineSpacing(fontSize * 0.46)
                .fixedSize(horizontal: false, vertical: true)
                .textSelection(.enabled)
        }
    }

    @ViewBuilder private func headingView(level: Int, content: [ChatInline]) -> some View {
        let clamped = max(1, min(6, level))
        let scale: CGFloat = switch clamped {
        case 1: 1.28
        case 2: 1.15
        case 3: 1.05
        default: 1.0
        }
        let topPad: CGFloat = if index == 0 {
            0
        } else {
            switch clamped {
            case 1: fontSize * 0.9
            case 2: fontSize * 0.8
            default: fontSize * 0.6
            }
        }
        VStack(alignment: .leading, spacing: clamped == 1 && !onAccent ? 6 : 0) {
            ChatMarkdownInline(
                content: content,
                fontSize: fontSize * scale,
                strong: true,
                boldWeight: clamped == 1 ? .bold : .semibold,
                lineSpacingFactor: 0.22
            )
            .tracking(clamped <= 2 ? -0.2 : -0.1)
            if clamped == 1 && !onAccent {
                Rectangle()
                    .fill(Theme.border)
                    .frame(height: 1)
            }
        }
        .padding(.top, topPad)
        .padding(.bottom, clamped <= 2 ? 1 : 0)
    }

    @ViewBuilder private func listView(start: Int?, items: [ChatListItem]) -> some View {
        let isOrdered = start != nil
        let nextUnorderedDepth = isOrdered ? unorderedDepth : unorderedDepth + 1
        let itemSpacing: CGFloat = listDepth == 0 ? (isOrdered ? 9 : 7) : 5
        let markerColor = onAccent ? ink.opacity(0.78) : Theme.muted
        let bulletGlyph: String = switch unorderedDepth {
        case 0: "•"
        case 1: "◦"
        default: "▪"
        }
        let bulletSize: CGFloat = unorderedDepth >= 2 ? fontSize * 0.72 : fontSize * 0.95

        VStack(alignment: .leading, spacing: itemSpacing) {
            ForEach(Array(items.enumerated()), id: \.offset) { itemIndex, item in
                let alignBaseline = item.checked == nil && startsWithTextBlock(item.blocks.first)
                HStack(alignment: alignBaseline ? .firstTextBaseline : .top, spacing: 8) {
                    if let checked = item.checked {
                        Image(systemName: checked ? "checkmark.square.fill" : "square")
                            .foregroundStyle(onAccent ? .white : (checked ? Theme.brand : Theme.muted))
                            .font(.system(size: fontSize))
                            .frame(width: fontSize + 2, height: fontSize * 1.45)
                            .accessibilityLabel(checked ? "已完成" : "未完成")
                    } else if let start {
                        Text("\(start + itemIndex).")
                            .font(.system(size: fontSize * 0.94, weight: .medium).monospacedDigit())
                            .foregroundStyle(markerColor)
                            .frame(minWidth: max(fontSize * 1.25, 18), alignment: .trailing)
                    } else {
                        Text(bulletGlyph)
                            .font(.system(size: bulletSize, weight: .medium))
                            .foregroundStyle(markerColor)
                            .frame(width: 12, alignment: .center)
                    }
                    ChatMarkdownBlocks(
                        blocks: item.blocks,
                        fontSize: fontSize,
                        listDepth: listDepth + 1,
                        unorderedDepth: nextUnorderedDepth,
                        inList: true
                    )
                }
            }
        }
        .padding(.leading, listDepth == 0 ? 4 : 2)
        .padding(.top, listDepth > 0 ? 2 : 0)
    }

    private func startsWithTextBlock(_ block: ChatBlock?) -> Bool {
        switch block {
        case .paragraph, .heading, .literal: true
        default: false
        }
    }
}

private struct ChatMarkdownCodeBlock: View {
    let language: String?
    let text: String
    let fontSize: CGFloat
    @Environment(\.chatOnAccent) private var onAccent
    @State private var copied = false

    private var langLabel: String {
        (language ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private var showHeader: Bool {
        !onAccent && (!langLabel.isEmpty || text.contains("\n"))
    }

    var body: some View {
        let codeSize = max(11.5, fontSize - 1.5)
        let cardFill = onAccent ? Color.white.opacity(0.14) : Theme.secondary
        let cardBorder = onAccent ? Color.white.opacity(0.22) : Theme.border

        VStack(alignment: .leading, spacing: 0) {
            if showHeader {
                HStack(spacing: 8) {
                    if !langLabel.isEmpty {
                        Text(langLabel)
                            .font(.system(size: 11, weight: .medium, design: .monospaced))
                            .foregroundStyle(Theme.muted)
                    }
                    Spacer(minLength: 8)
                    copyButton
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 6)
                Rectangle()
                    .fill(Theme.border)
                    .frame(height: 1)
            }

            HStack(alignment: .top, spacing: 0) {
                ScrollView(.horizontal, showsIndicators: true) {
                    Text(text)
                        .font(.system(size: codeSize, design: .monospaced))
                        .foregroundStyle(onAccent ? .white : Theme.foreground)
                        .lineSpacing(4.5)
                        .fixedSize(horizontal: false, vertical: true)
                        .textSelection(.enabled)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 11)
                }
                if !onAccent && !showHeader {
                    copyButton
                        .padding(.trailing, 10)
                        .padding(.top, 9)
                }
            }
        }
        .frame(maxWidth: onAccent ? nil : .infinity, alignment: .leading)
        .background(cardFill, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .strokeBorder(cardBorder, lineWidth: 1)
        )
    }

    private var copyButton: some View {
        Button {
            #if os(macOS)
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(text, forType: .string)
            #else
            UIPasteboard.general.string = text
            #endif
            copied = true
            Task {
                try? await Task.sleep(for: .milliseconds(1400))
                copied = false
            }
        } label: {
            HStack(spacing: 4) {
                Image(systemName: copied ? "checkmark" : "doc.on.doc")
                    .font(.system(size: 11))
                Text(copied ? "已复制" : "复制")
                    .font(.system(size: 11, weight: .medium))
            }
            .foregroundStyle(copied ? Theme.success : Theme.muted)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(copied ? "已复制代码" : "复制代码")
    }
}

/// Deterministic content-aware table column sizing.
/// Giving every cell a concrete width guarantees SwiftUI wraps text cleanly and sizes each row
/// to its tallest cell, preventing vertical row overlap inside horizontal scroll views.
private enum ChatTableLayout {
    static let cellPaddingH: CGFloat = 12
    private static let minNarrowWidth: CGFloat = 42
    #if os(macOS)
    static let defaultContainerWidth: CGFloat = 760
    private static let minProseWidth: CGFloat = 104
    private static let maxUnconstrainedColWidth: CGFloat = 320
    private static let maxScrollColWidth: CGFloat = 260
    #else
    static let defaultContainerWidth: CGFloat = 340
    private static let minProseWidth: CGFloat = 116
    private static let maxUnconstrainedColWidth: CGFloat = 240
    private static let maxScrollColWidth: CGFloat = 220
    #endif

    static func columnCount(for table: ChatTable) -> Int {
        max(table.header.count, table.rows.map(\.count).max() ?? 0)
    }

    static func columnWidths(table: ChatTable, fontSize: CGFloat, availableWidth: CGFloat) -> [CGFloat] {
        let count = columnCount(for: table)
        guard count > 0 else { return [] }

        let targetWidth = max(200, floor(availableWidth) - 2)
        var natural = Array(repeating: minNarrowWidth, count: count)
        var headerFloor = Array(repeating: minNarrowWidth, count: count)

        for col in 0..<count {
            let headerW: CGFloat
            if col < table.header.count {
                headerW = estimateCellWidth(table.header[col], fontSize: fontSize, strong: true) + cellPaddingH * 2
            } else {
                headerW = minNarrowWidth
            }
            headerFloor[col] = max(minNarrowWidth, min(ceil(headerW), 160))

            var maxW = headerW
            for row in table.rows where col < row.count {
                let w = estimateCellWidth(row[col], fontSize: fontSize, strong: false) + cellPaddingH * 2
                if w > maxW { maxW = w }
            }
            natural[col] = max(minNarrowWidth, ceil(maxW))
        }

        let minCol: [CGFloat] = (0..<count).map { col in
            if natural[col] <= 80 {
                return natural[col]
            }
            if natural[col] <= 130 {
                return max(headerFloor[col], min(natural[col], 96))
            }
            return max(headerFloor[col], minProseWidth)
        }

        let preferred: [CGFloat] = (0..<count).map { col in
            min(max(minCol[col], natural[col]), maxUnconstrainedColWidth)
        }

        let sumPreferred = preferred.reduce(0, +)
        if sumPreferred <= targetWidth {
            var widths = preferred
            var spare = targetWidth - sumPreferred
            if spare > 4 {
                let needs = (0..<count).map { max(CGFloat(0), natural[$0] - widths[$0]) }
                let totalNeed = needs.reduce(0, +)
                if totalNeed > 0 {
                    for col in 0..<count where needs[col] > 0 {
                        let share = min(needs[col], floor(spare * (needs[col] / totalNeed)))
                        widths[col] += share
                    }
                    spare = targetWidth - widths.reduce(0, +)
                    if spare > 0, let widest = (0..<count).max(by: { needs[$0] < needs[$1] }), needs[widest] > 0 {
                        widths[widest] += min(spare, max(0, natural[widest] - widths[widest]))
                    }
                }
            }
            return widths
        }

        let sumMin = minCol.reduce(0, +)
        if sumMin <= targetWidth {
            let extra = targetWidth - sumMin
            let weights: [Double] = (0..<count).map { col in
                let demand = max(0, min(natural[col], 480) - minCol[col])
                return demand > 0 ? pow(Double(demand), 0.85) : 0
            }
            let totalWeight = weights.reduce(0, +)
            var widths = minCol
            if totalWeight > 0 {
                for col in 0..<count {
                    widths[col] += floor(extra * CGFloat(weights[col] / totalWeight))
                }
            } else {
                let each = floor(extra / CGFloat(count))
                for col in 0..<count { widths[col] += each }
            }
            let remainder = targetWidth - widths.reduce(0, +)
            if remainder > 0, let targetCol = (0..<count).max(by: { natural[$0] < natural[$1] }) {
                widths[targetCol] += remainder
            }
            return widths
        }

        return (0..<count).map { col in
            min(max(minCol[col], natural[col]), maxScrollColWidth)
        }
    }

    private static func estimateCellWidth(_ nodes: [ChatInline], fontSize: CGFloat, strong: Bool) -> CGFloat {
        let plain = ChatMarkdownInline.plainText(nodes)
        guard !plain.isEmpty else { return 0 }
        let codeSpans = countCodeSpans(nodes)
        var maxLine: CGFloat = 0
        for line in plain.split(separator: "\n", omittingEmptySubsequences: false) {
            var width: CGFloat = 0
            for scalar in line.unicodeScalars {
                switch scalar {
                case " ", ".", ",", ":", ";", "i", "l", "1", "'", "\"", "|":
                    width += fontSize * 0.36
                case "A"..."Z", "@", "%", "#", "w", "m":
                    width += fontSize * 0.72
                default:
                    width += isWideScalar(scalar) ? fontSize * 1.03 : fontSize * 0.58
                }
            }
            if width > maxLine { maxLine = width }
        }
        let weightFactor: CGFloat = strong ? 1.06 : 1.0
        return maxLine * weightFactor + CGFloat(codeSpans) * 4 + 4
    }

    private static func countCodeSpans(_ nodes: [ChatInline]) -> Int {
        nodes.reduce(0) { sum, node in
            switch node {
            case .code: return sum + 1
            case .emphasis(let c), .strong(let c), .strikethrough(let c), .link(_, let c):
                return sum + countCodeSpans(c)
            case .text, .image:
                return sum
            }
        }
    }

    private static func isWideScalar(_ scalar: UnicodeScalar) -> Bool {
        switch scalar.value {
        case 0x1100...0x115F,
             0x2018...0x201F,
             0x2E80...0x303F,
             0x3040...0x9FFF,
             0xAC00...0xD7AF,
             0xF900...0xFAFF,
             0xFE10...0xFE6F,
             0xFF00...0xFF60,
             0xFFE0...0xFFE6,
             0x1F300...0x1FAFF,
             0x20000...0x2FA1F:
            return true
        default:
            return false
        }
    }
}

private struct ChatMarkdownTable: View {
    let table: ChatTable
    let fontSize: CGFloat
    @Environment(\.chatOnAccent) private var onAccent
    @State private var availableWidth: CGFloat = 0

    private var tableFontSize: CGFloat {
        max(11.5, fontSize - 1)
    }

    private var effectiveWidth: CGFloat {
        availableWidth > 120 ? availableWidth : ChatTableLayout.defaultContainerWidth
    }

    var body: some View {
        let widths = ChatTableLayout.columnWidths(table: table, fontSize: tableFontSize, availableWidth: effectiveWidth)
        let totalWidth = widths.reduce(0, +)
        let needsScroll = totalWidth > effectiveWidth + 1

        VStack(alignment: .leading, spacing: 0) {
            Color.clear
                .frame(height: 0)
                .background(
                    GeometryReader { proxy in
                        Color.clear
                            .onAppear { recordWidth(proxy.size.width) }
                            .onChange(of: proxy.size.width) { _, width in recordWidth(width) }
                    }
                )

            if !widths.isEmpty {
                let card = tableCard(columnWidths: widths, totalWidth: totalWidth)
                if needsScroll {
                    ScrollView(.horizontal, showsIndicators: true) {
                        card
                            .padding(.bottom, 2)
                    }
                } else {
                    card
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityLabel("表格")
    }

    private func recordWidth(_ width: CGFloat) {
        let rounded = floor(width)
        guard rounded > 120, abs(rounded - availableWidth) >= 2 else { return }
        availableWidth = rounded
    }

    private func tableCard(columnWidths: [CGFloat], totalWidth: CGFloat) -> some View {
        let borderColor = onAccent ? Color.white.opacity(0.28) : Theme.borderStrong
        let headerDivider = onAccent ? Color.white.opacity(0.26) : Theme.borderStrong
        let rowDivider = onAccent ? Color.white.opacity(0.14) : Theme.border
        let cardBackground = onAccent ? Color.white.opacity(0.08) : Theme.card

        return VStack(alignment: .leading, spacing: 0) {
            if !table.header.isEmpty {
                tableRow(table.header, columnWidths: columnWidths, isHeader: true, rowIndex: -1)
            }
            ForEach(Array(table.rows.enumerated()), id: \.offset) { rowIndex, cells in
                if rowIndex > 0 || !table.header.isEmpty {
                    Rectangle()
                        .fill(rowIndex == 0 && !table.header.isEmpty ? headerDivider : rowDivider)
                        .frame(width: totalWidth, height: rowIndex == 0 && !table.header.isEmpty ? 1 : 0.5)
                }
                tableRow(cells, columnWidths: columnWidths, isHeader: false, rowIndex: rowIndex)
            }
        }
        .frame(width: totalWidth, alignment: .leading)
        .background(cardBackground)
        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .strokeBorder(borderColor, lineWidth: 1)
        )
    }

    private func tableRow(_ cells: [[ChatInline]], columnWidths: [CGFloat], isHeader: Bool, rowIndex: Int) -> some View {
        let padH = ChatTableLayout.cellPaddingH
        let padV: CGFloat = isHeader ? 10 : 9
        let columnDivider = onAccent ? Color.white.opacity(0.14) : Theme.border
        let rowFill: Color = if isHeader {
            onAccent ? Color.white.opacity(0.16) : Theme.secondary
        } else if rowIndex % 2 == 1 {
            onAccent ? Color.white.opacity(0.05) : Theme.secondary.opacity(0.38)
        } else {
            .clear
        }

        return HStack(alignment: .top, spacing: 0) {
            ForEach(Array(columnWidths.enumerated()), id: \.offset) { column, colWidth in
                let content = column < cells.count ? cells[column] : []
                ChatMarkdownInline(
                    content: content,
                    fontSize: tableFontSize,
                    strong: isHeader,
                    boldWeight: .semibold,
                    lineSpacingFactor: 0.36
                )
                .multilineTextAlignment(textAlignment(column))
                .frame(width: max(1, colWidth - padH * 2), alignment: alignment(column))
                .padding(.horizontal, padH)
                .padding(.vertical, padV)
            }
        }
        .background(rowFill)
        .overlay(alignment: .topLeading) {
            if columnWidths.count > 1 {
                GeometryReader { geo in
                    Path { path in
                        var x: CGFloat = 0
                        for idx in 0..<(columnWidths.count - 1) {
                            x += columnWidths[idx]
                            path.move(to: CGPoint(x: x, y: 0))
                            path.addLine(to: CGPoint(x: x, y: geo.size.height))
                        }
                    }
                    .stroke(columnDivider, lineWidth: 0.5)
                }
                .allowsHitTesting(false)
            }
        }
    }

    private func alignment(_ column: Int) -> Alignment {
        guard table.alignments.indices.contains(column) else { return .leading }
        switch table.alignments[column] {
        case .left: return .leading
        case .center: return .center
        case .right: return .trailing
        }
    }

    private func textAlignment(_ column: Int) -> TextAlignment {
        guard table.alignments.indices.contains(column) else { return .leading }
        switch table.alignments[column] {
        case .left: return .leading
        case .center: return .center
        case .right: return .trailing
        }
    }
}

private struct ChatMarkdownInline: View {
    private struct CopyableLink: Hashable {
        let label: String
        let target: String
    }

    let content: [ChatInline]
    let fontSize: CGFloat
    var strong = false
    var boldWeight: Font.Weight = .semibold
    var lineSpacingFactor: CGFloat = 0.46
    @Environment(\.chatInk) private var ink
    @Environment(\.chatOnAccent) private var onAccent
    @Environment(\.chatLocalFileLinks) private var localFiles

    var body: some View {
        let textView = Text(Self.attributed(content, size: fontSize, bold: strong, boldWeight: boldWeight, onAccent: onAccent, files: localFiles))
            .font(.system(size: fontSize))
            .foregroundStyle(ink)
            .lineSpacing(fontSize * lineSpacingFactor)
            .fixedSize(horizontal: false, vertical: true)
            .textSelection(.enabled)
        #if os(macOS)
        let links = Self.extractLinks(content, files: localFiles)
        if links.isEmpty {
            textView
        } else {
            textView.contextMenu {
                if links.count == 1, let only = links.first {
                    Button {
                        Self.copyToPasteboard(only.target)
                    } label: {
                        Label("复制链接", systemImage: "link")
                    }
                } else {
                    ForEach(links, id: \.self) { link in
                        Button {
                            Self.copyToPasteboard(link.target)
                        } label: {
                            Label("复制链接：\(Self.shortLabel(link))", systemImage: "link")
                        }
                    }
                }
                Divider()
                Button {
                    Self.copyToPasteboard(Self.plainText(content))
                } label: {
                    Label("复制文本", systemImage: "doc.on.doc")
                }
            }
        }
        #else
        textView
        #endif
    }

    #if os(macOS)
    private static func copyToPasteboard(_ text: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }

    private static func shortLabel(_ link: CopyableLink) -> String {
        let raw = link.label.isEmpty ? link.target : link.label
        let cleaned = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        return cleaned.count > 40 ? String(cleaned.prefix(39)) + "…" : cleaned
    }

    private static func extractLinks(_ nodes: [ChatInline], files: Bool) -> [CopyableLink] {
        var out: [CopyableLink] = []
        var seen = Set<String>()
        func add(label: String, target: String) {
            guard !target.isEmpty, seen.insert(target).inserted else { return }
            out.append(CopyableLink(label: label, target: target))
        }
        func walk(_ list: [ChatInline]) {
            for node in list {
                switch node {
                case .code(let text):
                    let matched = files ? (CliFileRefs.parse(text) != nil) : FilePathMatcher.isFilePath(text)
                    if matched { add(label: text, target: text) }
                case .emphasis(let children), .strong(let children), .strikethrough(let children):
                    walk(children)
                case .link(let destination, let children):
                    let label = plainText(children)
                    if let destination {
                        if AttachmentLink.inlineID(from: destination) != nil {
                            add(label: label, target: destination)
                        } else if let url = URL(string: destination), Markdown.isOpenable(url) {
                            add(label: label, target: url.absoluteString)
                        } else if files, let ref = CliFileRefs.parse(destination, loose: true) {
                            let target = destination.trimmingCharacters(in: .whitespacesAndNewlines)
                            add(label: label, target: target.isEmpty ? ref.path : target)
                        }
                    }
                    walk(children)
                case .text, .image:
                    break
                }
            }
        }
        walk(nodes)
        return out
    }
    #endif

    nonisolated static func plainText(_ nodes: [ChatInline]) -> String {
        nodes.map { node in
            switch node {
            case .text(let s), .code(let s): return s
            case .emphasis(let c), .strong(let c), .strikethrough(let c), .link(_, let c): return plainText(c)
            case .image(_, let alt): return alt
            }
        }.joined()
    }

    private static func fileLink(_ destination: String, label: String, allowPaths: Bool = true) -> URL? {
        if let id = AttachmentLink.inlineID(from: destination) { return ChatLinks.url(forAttachment: id, name: label) }
        guard allowPaths, let ref = CliFileRefs.parse(destination, loose: true) else { return nil }
        return ChatLinks.url(for: ref)
    }

    /// Render the parser's inline tree directly: no second parser can lose GFM
    /// strikethrough, reference links, escaping or formatting inside table cells.
    private static func attributed(
        _ nodes: [ChatInline],
        size: CGFloat,
        bold: Bool = false,
        boldWeight: Font.Weight = .semibold,
        italic: Bool = false,
        onAccent: Bool = false,
        files: Bool = false
    ) -> AttributedString {
        var result = AttributedString()
        for node in nodes {
            var part: AttributedString
            switch node {
            case .text(let text):
                part = files ? ChatLinks.linkedText(text, matches: CliFileRefs.find(in: text), color: onAccent ? .white : Theme.brandInk) : AttributedString(text)
            case .image(let destination, let alt):
                part = AttributedString(alt.isEmpty ? "图片" : alt)
                if files, let destination, let url = fileLink(destination, label: alt) {
                    part.link = url
                    part.foregroundColor = onAccent ? .white : Theme.brandInk
                    part.underlineStyle = .single
                }
            case .code(let text):
                part = AttributedString(text)
                part.font = .system(size: max(11, size * 0.87), weight: bold ? boldWeight : .regular, design: .monospaced)
                let fileURL: URL? = files
                    ? CliFileRefs.parse(text).flatMap { ChatLinks.url(for: $0) }
                    : (FilePathMatcher.isFilePath(text) ? ChatLinks.url(forPath: text) : nil)
                if let url = fileURL {
                    part.link = url
                    part.foregroundColor = onAccent ? .white : Theme.brandInk
                    part.backgroundColor = onAccent ? Color.white.opacity(0.22) : Theme.brandSoft
                } else {
                    part.backgroundColor = onAccent ? Color.white.opacity(0.20) : Theme.wash
                }
            case .emphasis(let children):
                part = attributed(children, size: size, bold: bold, boldWeight: boldWeight, italic: true, onAccent: onAccent, files: files)
            case .strong(let children):
                part = attributed(children, size: size, bold: true, boldWeight: boldWeight, italic: italic, onAccent: onAccent, files: files)
            case .strikethrough(let children):
                part = attributed(children, size: size, bold: bold, boldWeight: boldWeight, italic: italic, onAccent: onAccent, files: files)
                part.strikethroughStyle = .single
            case .link(let destination, let children):
                part = attributed(children, size: size, bold: bold, boldWeight: boldWeight, italic: italic, onAccent: onAccent, files: false)
                // Trust only the destination, never a path in the label or a user-supplied private scheme.
                part.link = nil
                if let destination {
                    if let url = URL(string: destination), Markdown.isOpenable(url) { part.link = url }
                    else { part.link = fileLink(destination, label: plainText(children), allowPaths: files) }
                    if part.link != nil {
                        part.foregroundColor = onAccent ? .white : Theme.brandInk
                        part.underlineStyle = .single
                    }
                }
            }
            switch node {
            case .text, .image:
                var font = Font.system(size: size, weight: bold ? boldWeight : .regular)
                if italic { font = font.italic() }
                part.font = font
            default:
                break
            }
            result.append(part)
        }
        return result
    }
}
