import Foundation
import SwiftUI
import NexClientKit
import NexMarkdown
#if os(macOS)
import AppKit
#else
import UIKit
#endif

/// Byte-exact `String` key and comparator so canonically equivalent UTF-8 strings
/// (e.g. precomposed `é` vs `e` + U+0301) never collide in caches, memos, or task IDs.
struct UTF8StringKey: Hashable, Sendable {
    let raw: String

    init(_ raw: String) {
        self.raw = raw
    }

    static func equals(_ lhs: String, _ rhs: String) -> Bool {
        lhs.utf8.count == rhs.utf8.count && lhs.utf8.elementsEqual(rhs.utf8)
    }

    static func equals(_ lhs: String?, _ rhs: String?) -> Bool {
        switch (lhs, rhs) {
        case (nil, nil): true
        case (let a?, let b?): equals(a, b)
        default: false
        }
    }

    static func == (lhs: Self, rhs: Self) -> Bool {
        equals(lhs.raw, rhs.raw)
    }

    func hash(into hasher: inout Hasher) {
        hasher.combine(raw.utf8.count)
        let hashed = raw.utf8.withContiguousStorageIfAvailable { buffer -> Bool in
            hasher.combine(bytes: UnsafeRawBufferPointer(buffer))
            return true
        }
        if hashed == nil {
            Array(raw.utf8).withUnsafeBytes { hasher.combine(bytes: $0) }
        }
    }
}

private enum ChatUTF8 {
    static func inlinesEqual(_ lhs: [ChatInline], _ rhs: [ChatInline]) -> Bool {
        guard lhs.count == rhs.count else { return false }
        for (a, b) in zip(lhs, rhs) {
            switch (a, b) {
            case (.text(let x), .text(let y)), (.code(let x), .code(let y)):
                if !UTF8StringKey.equals(x, y) { return false }
            case (.emphasis(let x), .emphasis(let y)),
                 (.strong(let x), .strong(let y)),
                 (.strikethrough(let x), .strikethrough(let y)):
                if !inlinesEqual(x, y) { return false }
            case (.link(let d1, let c1), .link(let d2, let c2)):
                if !UTF8StringKey.equals(d1, d2) || !inlinesEqual(c1, c2) { return false }
            case (.image(let s1, let a1), .image(let s2, let a2)):
                if !UTF8StringKey.equals(s1, s2) || !UTF8StringKey.equals(a1, a2) { return false }
            default:
                return false
            }
        }
        return true
    }

    static func blocksEqual(_ lhs: ChatBlock, _ rhs: ChatBlock) -> Bool {
        switch (lhs, rhs) {
        case (.paragraph(let a), .paragraph(let b)):
            return inlinesEqual(a, b)
        case (.heading(let l1, let a), .heading(let l2, let b)):
            return l1 == l2 && inlinesEqual(a, b)
        case (.code(let l1, let t1), .code(let l2, let t2)):
            return UTF8StringKey.equals(l1, l2) && UTF8StringKey.equals(t1, t2)
        case (.quote(let a), .quote(let b)):
            return a.count == b.count && zip(a, b).allSatisfy { blocksEqual($0, $1) }
        case (.list(let s1, let i1), .list(let s2, let i2)):
            return s1 == s2 && i1.count == i2.count && zip(i1, i2).allSatisfy { x, y in
                x.checked == y.checked && x.blocks.count == y.blocks.count && zip(x.blocks, y.blocks).allSatisfy { blocksEqual($0, $1) }
            }
        case (.table(let t1), .table(let t2)):
            guard t1.rows.count == t2.rows.count, t1.header.count == t2.header.count,
                  t1.alignments == t2.alignments else { return false }
            for index in t1.rows.indices.reversed() {
                let a = t1.rows[index], b = t2.rows[index]
                guard a.count == b.count, zip(a, b).allSatisfy({ inlinesEqual($0, $1) }) else { return false }
            }
            return zip(t1.header, t2.header).allSatisfy { inlinesEqual($0, $1) }
        case (.rule, .rule):
            return true
        case (.literal(let a), .literal(let b)):
            return UTF8StringKey.equals(a, b)
        default:
            return false
        }
    }
}

/// Main-actor bounded LRU cache for derived view values (attributed lines, patches, table metrics).
@MainActor final class BoundedValueCache<Key: Hashable, Value> {
    private struct Entry {
        let value: Value
        let cost: Int
        var tick: UInt64
    }

    private let countLimit: Int
    private let maxEntryCost: Int
    private let maxTotalCost: Int
    private var entries: [Key: Entry] = [:]
    private var clock: UInt64 = 0
    private var totalCost = 0

    init(countLimit: Int, maxEntryCost: Int, maxTotalCost: Int) {
        self.countLimit = max(1, countLimit)
        self.maxEntryCost = max(1, maxEntryCost)
        self.maxTotalCost = max(1, maxTotalCost)
    }

    func get(_ key: Key) -> Value? {
        guard let entry = entries[key] else { return nil }
        clock &+= 1
        entries[key]?.tick = clock
        return entry.value
    }

    func set(_ value: Value, for key: Key, cost: Int) {
        let clampedCost = max(1, cost)
        guard clampedCost <= maxEntryCost else { return }
        clock &+= 1
        if let existing = entries[key] {
            totalCost -= existing.cost
        }
        entries[key] = Entry(value: value, cost: clampedCost, tick: clock)
        totalCost += clampedCost
        guard entries.count > countLimit || (totalCost > maxTotalCost && entries.count > 1) else { return }
        let targetCount = max(1, countLimit - max(1, countLimit / 4))
        let targetCost = max(1, maxTotalCost - max(1, maxTotalCost / 4))
        let ordered = entries.sorted { $0.value.tick < $1.value.tick }
        for (victim, _) in ordered {
            guard entries.count > targetCount || (totalCost > targetCost && entries.count > 1) else { break }
            if let removed = entries.removeValue(forKey: victim) {
                totalCost -= removed.cost
            }
        }
    }
}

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

private struct MarkdownContainerWidthKey: EnvironmentKey {
    static let defaultValue: CGFloat? = nil
}

extension EnvironmentValues {
    /// Known content-column width propagated from the enclosing transcript so tables compute
    /// exact column widths and heights on the first layout pass without a 340pt fallback jump.
    var markdownContainerWidth: CGFloat? {
        get { self[MarkdownContainerWidthKey.self] }
        set { self[MarkdownContainerWidthKey.self] = newValue }
    }
}

/// Shared vertical rhythm rules for live (`Text`) and settled (`ChatSelectableProseRun`) blocks.
enum ChatMarkdownLayout {
    static let tableVerticalPadding: CGFloat = 6

    static func blockSpacing(fontSize: CGFloat, inList: Bool) -> CGFloat {
        inList ? max(5, fontSize * 0.42) : max(8, fontSize * 0.66)
    }

    static func headingTopPadding(level: Int, fontSize: CGFloat) -> CGFloat {
        switch max(1, min(6, level)) {
        case 1: return fontSize * 0.9
        case 2: return fontSize * 0.8
        default: return fontSize * 0.6
        }
    }

    /// TextKit ignores `paragraphSpacingBefore` on paragraph 0, so a heading or nested list
    /// starting a prose run right after a table/code/quote/rule needs explicit top padding
    /// matching `headingView` / `listView`.
    static func proseRunLeadingTopPadding(
        firstBlock: ChatBlock?,
        startsAfterBlock: Bool,
        fontSize: CGFloat,
        listDepth: Int
    ) -> CGFloat {
        guard startsAfterBlock, let firstBlock else { return 0 }
        switch firstBlock {
        case .heading(let level, _):
            return headingTopPadding(level: level, fontSize: fontSize)
        case .list:
            return listDepth > 0 ? 2 : 0
        default:
            return 0
        }
    }
}

/// Separate recursive views keep quotes and list items as real block containers across Mac and iOS.
struct ChatMarkdownBlocks: View {
    private enum Segment {
        case prose(startIndex: Int, blocks: [ChatBlock])
        case block(index: Int, block: ChatBlock)
    }

    let blocks: [ChatBlock]
    let fontSize: CGFloat
    var hug = false
    var listDepth: Int = 0
    var unorderedDepth: Int = 0
    var inList: Bool = false
    var selectionScope: String = ""
    #if os(macOS)
    var blockPath: [Int] = []
    @Environment(\.markdownBlockExpansions) private var expansions
    #endif
    @Environment(\.agentSelectionCoordinator) private var selectionCoordinator
    @Environment(\.agentAnnotationMessageID) private var annotationMessageID
    @Environment(\.markdownIsLive) private var isLive
    @Environment(\.chatInk) private var ink
    @Environment(\.chatOnAccent) private var onAccent
    @Environment(\.chatLocalFileLinks) private var localFiles
    @Environment(\.colorScheme) private var colorScheme

    private var blockSpacing: CGFloat {
        ChatMarkdownLayout.blockSpacing(fontSize: fontSize, inList: inList)
    }

    private func segments() -> [Segment] {
        var result: [Segment] = []
        var runStart: Int? = nil
        var runBlocks: [ChatBlock] = []
        func flushRun() {
            if let start = runStart, !runBlocks.isEmpty {
                result.append(.prose(startIndex: start, blocks: runBlocks))
            }
            runStart = nil
            runBlocks = []
        }
        for (index, block) in blocks.enumerated() {
            if AgentAttributedBuilder.isMergeableProseBlock(block, onAccent: onAccent) {
                if runStart == nil { runStart = index }
                runBlocks.append(block)
            } else {
                flushRun()
                result.append(.block(index: index, block: block))
            }
        }
        flushRun()
        return result
    }

    @ViewBuilder
    private func renderSingleBlock(_ block: ChatBlock, at index: Int) -> some View {
        #if os(macOS)
        ChatMarkdownBlock(
            block: block,
            fontSize: fontSize,
            index: index,
            listDepth: listDepth,
            unorderedDepth: unorderedDepth,
            selectionScope: "\(selectionScope)b\(index).",
            blockPath: expansions != nil ? (blockPath + [index]) : []
        )
        .equatable()
        #else
        ChatMarkdownBlock(
            block: block,
            fontSize: fontSize,
            index: index,
            listDepth: listDepth,
            unorderedDepth: unorderedDepth,
            selectionScope: "\(selectionScope)b\(index)."
        )
        .equatable()
        #endif
    }

    var body: some View {
        if let coordinator = selectionCoordinator, let messageID = annotationMessageID, !isLive {
            let grouped = segments()
            VStack(alignment: .leading, spacing: blockSpacing) {
                ForEach(Array(grouped.enumerated()), id: \.offset) { _, segment in
                    switch segment {
                    case .prose(let startIndex, let runBlocks):
                        ChatSelectableProseRun(
                            messageID: messageID,
                            blockID: "\(selectionScope)r\(startIndex)",
                            blocks: runBlocks,
                            startsAfterBlock: startIndex > 0,
                            fontSize: fontSize,
                            hug: hug,
                            ink: ink,
                            onAccent: onAccent,
                            linkFiles: localFiles,
                            inList: inList,
                            listDepth: listDepth,
                            unorderedDepth: unorderedDepth,
                            isDark: colorScheme == .dark,
                            coordinator: coordinator
                        )
                    case .block(let index, let block):
                        renderSingleBlock(block, at: index)
                    }
                }
            }
        } else {
            VStack(alignment: .leading, spacing: blockSpacing) {
                ForEach(Array(blocks.enumerated()), id: \.offset) { index, block in
                    renderSingleBlock(block, at: index)
                }
            }
        }
    }
}

private struct ChatSelectableProseRun: View {
    let messageID: String
    let blockID: String
    let blocks: [ChatBlock]
    let startsAfterBlock: Bool
    let fontSize: CGFloat
    let hug: Bool
    let ink: Color
    let onAccent: Bool
    let linkFiles: Bool
    let inList: Bool
    let listDepth: Int
    let unorderedDepth: Int
    let isDark: Bool
    let coordinator: AgentSelectionCoordinator

    private var styleSignature: Int {
        var hasher = Hasher()
        hasher.combine(Double(fontSize).bitPattern)
        hasher.combine(onAccent)
        hasher.combine(linkFiles)
        hasher.combine(inList)
        hasher.combine(listDepth)
        hasher.combine(unorderedDepth)
        hasher.combine(isDark)
        hasher.combine(blocks)
        return hasher.finalize()
    }

    private var leadingTopPadding: CGFloat {
        ChatMarkdownLayout.proseRunLeadingTopPadding(
            firstBlock: blocks.first,
            startsAfterBlock: startsAfterBlock,
            fontSize: fontSize,
            listDepth: listDepth
        )
    }

    var body: some View {
        let attributed = AgentAttributedBuilder.proseRunAttributed(
            blocks,
            fontSize: fontSize,
            ink: ink,
            onAccent: onAccent,
            linkFiles: linkFiles,
            inList: inList,
            listDepth: listDepth,
            unorderedDepth: unorderedDepth
        )
        AgentSelectableText(
            messageID: messageID,
            blockID: blockID,
            attributed: attributed,
            styleSignature: styleSignature,
            hug: hug,
            coordinator: coordinator
        )
        .padding(.top, leadingTopPadding)
    }
}

private struct ChatMarkdownBlock: View, Equatable {
    let block: ChatBlock
    let fontSize: CGFloat
    let index: Int
    let listDepth: Int
    let unorderedDepth: Int
    var selectionScope: String = ""
    #if os(macOS)
    let blockPath: [Int]
    #endif
    @Environment(\.chatInk) private var ink
    @Environment(\.chatOnAccent) private var onAccent
    @Environment(\.agentSelectionCoordinator) private var selectionCoordinator
    @Environment(\.agentAnnotationMessageID) private var annotationMessageID
    @Environment(\.markdownIsLive) private var isLive
    @Environment(\.markdownContainerWidth) private var containerWidth
    @Environment(\.colorScheme) private var colorScheme

    nonisolated static func == (lhs: Self, rhs: Self) -> Bool {
        #if os(macOS)
        guard lhs.blockPath == rhs.blockPath else { return false }
        #endif
        return lhs.fontSize == rhs.fontSize && lhs.index == rhs.index
            && lhs.listDepth == rhs.listDepth && lhs.unorderedDepth == rhs.unorderedDepth
            && lhs.selectionScope == rhs.selectionScope
            && ChatUTF8.blocksEqual(lhs.block, rhs.block)
    }

    @ViewBuilder var body: some View {
        switch block {
        case .paragraph(let content):
            ChatMarkdownInline(content: content, fontSize: fontSize, selectionBlockID: "\(selectionScope)p\(index)")
        case .heading(let level, let content):
            headingView(level: level, content: content)
        case .code(let language, let text):
            #if os(macOS)
            ChatMarkdownCodeBlock(language: language, text: text, fontSize: fontSize, blockPath: blockPath)
                .padding(.vertical, 3)
            #else
            ChatMarkdownCodeBlock(language: language, text: text, fontSize: fontSize)
                .padding(.vertical, 3)
            #endif
        case .quote(let blocks):
            #if os(macOS)
            let quoted = ChatMarkdownBlocks(
                blocks: blocks,
                fontSize: fontSize,
                listDepth: listDepth,
                unorderedDepth: unorderedDepth,
                selectionScope: "\(selectionScope)q\(index).",
                blockPath: blockPath
            )
            #else
            let quoted = ChatMarkdownBlocks(
                blocks: blocks,
                fontSize: fontSize,
                listDepth: listDepth,
                unorderedDepth: unorderedDepth,
                selectionScope: "\(selectionScope)q\(index)."
            )
            #endif
            quoted
                .environment(\.chatInk, onAccent ? ink.opacity(0.9) : Theme.muted)
                .environment(\.markdownContainerWidth, containerWidth.map { max(120, $0 - 23) })
                .padding(.leading, 13)
                .padding(.trailing, 10)
                .padding(.vertical, 7)
                .frame(maxWidth: onAccent ? nil : .infinity, alignment: .leading)
                .background(
                    onAccent ? Theme.onUserBubble.opacity(0.08) : Theme.wash,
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
            #if os(macOS)
            ChatMarkdownTable(
                table: table,
                fontSize: fontSize,
                selectionScope: "\(selectionScope)t\(index).",
                blockKey: blockPath.isEmpty ? nil : MarkdownBlockKey(path: blockPath, subIndex: 0)
            )
            .padding(.vertical, ChatMarkdownLayout.tableVerticalPadding)
            #else
            ChatMarkdownTable(table: table, fontSize: fontSize, selectionScope: "\(selectionScope)t\(index).")
                .padding(.vertical, ChatMarkdownLayout.tableVerticalPadding)
            #endif
        case .rule:
            Rectangle()
                .fill(onAccent ? ink.opacity(0.32) : Theme.border)
                .frame(height: 1)
                .padding(.vertical, 6)
        case .literal(let text):
            if let coordinator = selectionCoordinator, let messageID = annotationMessageID, !isLive {
                let signature: Int = {
                    var hasher = Hasher()
                    hasher.combine(Double(fontSize).bitPattern)
                    hasher.combine(onAccent)
                    hasher.combine(colorScheme == .dark)
                    return hasher.finalize()
                }()
                AgentSelectableText(
                    messageID: messageID,
                    blockID: "\(selectionScope)lit\(index)",
                    attributed: AgentAttributedBuilder.literalAttributed(text, fontSize: fontSize, ink: ink),
                    styleSignature: signature,
                    hug: false,
                    coordinator: coordinator
                )
            } else {
                Text(text)
                    .font(Theme.font(fontSize))
                    .foregroundStyle(ink)
                    .lineSpacing(fontSize * 0.46)
                    .fixedSize(horizontal: false, vertical: true)
                    .textSelection(.enabled)
            }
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
        let topPad: CGFloat = index == 0 ? 0 : ChatMarkdownLayout.headingTopPadding(level: clamped, fontSize: fontSize)
        VStack(alignment: .leading, spacing: clamped == 1 && !onAccent ? 6 : 0) {
            ChatMarkdownInline(
                content: content,
                fontSize: fontSize * scale,
                strong: true,
                boldWeight: .semibold,
                lineSpacingFactor: 0.22,
                tracking: clamped <= 2 ? -0.2 : -0.1,
                selectionBlockID: "\(selectionScope)h\(index)"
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
                let markerWidth: CGFloat = item.checked != nil ? (fontSize + 2) : (start != nil ? max(fontSize * 1.25, 18) : 12)
                let listHorizontalInset: CGFloat = (listDepth == 0 ? 4 : 2) + markerWidth + 8
                HStack(alignment: alignBaseline ? .firstTextBaseline : .top, spacing: 8) {
                    if let checked = item.checked {
                        Group {
                            if onAccent {
                                Image(systemName: checked ? "checkmark.square.fill" : "square")
                                    .foregroundStyle(Theme.onUserBubble)
                            } else if checked {
                                Image(systemName: "checkmark.square.fill")
                                    .symbolRenderingMode(.palette)
                                    .foregroundStyle(Theme.done, Theme.brandSoft)
                            } else {
                                Image(systemName: "square")
                                    .foregroundStyle(Theme.muted)
                            }
                        }
                            .font(.system(size: fontSize))
                            .frame(width: fontSize + 2, height: fontSize * 1.45)
                            .accessibilityLabel(checked ? "已完成" : "未完成")
                    } else if let start {
                        Text("\(start + itemIndex).")
                            .font(Theme.font(fontSize * 0.94, weight: .medium).monospacedDigit())
                            .foregroundStyle(markerColor)
                            .frame(minWidth: max(fontSize * 1.25, 18), alignment: .trailing)
                    } else {
                        Text(bulletGlyph)
                            .font(Theme.font(bulletSize, weight: .medium))
                            .foregroundStyle(markerColor)
                            .frame(width: 12, alignment: .center)
                    }
                    #if os(macOS)
                    ChatMarkdownBlocks(
                        blocks: item.blocks,
                        fontSize: fontSize,
                        listDepth: listDepth + 1,
                        unorderedDepth: nextUnorderedDepth,
                        inList: true,
                        selectionScope: "\(selectionScope)l\(index).\(itemIndex).",
                        blockPath: blockPath.isEmpty ? [] : (blockPath + [itemIndex])
                    )
                    .environment(\.markdownContainerWidth, containerWidth.map { max(120, $0 - listHorizontalInset) })
                    #else
                    ChatMarkdownBlocks(
                        blocks: item.blocks,
                        fontSize: fontSize,
                        listDepth: listDepth + 1,
                        unorderedDepth: nextUnorderedDepth,
                        inList: true,
                        selectionScope: "\(selectionScope)l\(index).\(itemIndex)."
                    )
                    .environment(\.markdownContainerWidth, containerWidth.map { max(120, $0 - listHorizontalInset) })
                    #endif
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
    private struct PatchKey: Hashable {
        let explicitDiff: Bool
        let text: UTF8StringKey
    }

    private static let patchCache = BoundedValueCache<PatchKey, [DiffFile]>(
        countLimit: 128,
        maxEntryCost: 200_000,
        maxTotalCost: 2_000_000
    )

    let language: String?
    let text: String
    let fontSize: CGFloat
    #if os(macOS)
    var blockPath: [Int] = []
    #endif
    @Environment(\.chatOnAccent) private var onAccent

    private var langLabel: String {
        (language ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func parsedPatch(_ text: String, explicitDiff: Bool) -> [DiffFile] {
        let key = PatchKey(explicitDiff: explicitDiff, text: UTF8StringKey(text))
        if let hit = patchCache.get(key) { return hit }
        let files: [DiffFile] = (explicitDiff || TextDiff.looksLikePatch(text)) ? TextDiff.parsePatch(text) : []
        patchCache.set(files, for: key, cost: text.utf8.count)
        return files
    }

    var body: some View {
        let lower = langLabel.lowercased()
        let explicitDiff = lower == "diff" || lower == "patch"
        if !onAccent && (explicitDiff || lower.isEmpty) {
            let files = Self.parsedPatch(text, explicitDiff: explicitDiff)
            if !files.isEmpty {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(Array(files.enumerated()), id: \.offset) { fileIndex, file in
                        #if os(macOS)
                        DiffBlockView(
                            file: file,
                            fontSize: fontSize,
                            blockKey: blockPath.isEmpty ? nil : MarkdownBlockKey(path: blockPath, subIndex: fileIndex)
                        )
                        #else
                        DiffBlockView(file: file, fontSize: fontSize)
                        #endif
                    }
                }
            } else {
                #if os(macOS)
                CodeBlockView(
                    code: text,
                    language: langLabel,
                    fontSize: fontSize,
                    onAccent: onAccent,
                    blockKey: blockPath.isEmpty ? nil : MarkdownBlockKey(path: blockPath, subIndex: 0)
                )
                #else
                CodeBlockView(code: text, language: langLabel, fontSize: fontSize, onAccent: onAccent)
                #endif
            }
        } else {
            #if os(macOS)
            CodeBlockView(
                code: text,
                language: langLabel,
                fontSize: fontSize,
                onAccent: onAccent,
                blockKey: blockPath.isEmpty ? nil : MarkdownBlockKey(path: blockPath, subIndex: 0)
            )
            #else
            CodeBlockView(code: text, language: langLabel, fontSize: fontSize, onAccent: onAccent)
            #endif
        }
    }
}

/// Deterministic content-aware table column sizing and synchronous TextKit height measurement.
/// Giving every cell a concrete width and measuring row heights synchronously guarantees SwiftUI
/// wraps text cleanly, sizes each row to its tallest cell, and reserves full height for horizontal
/// scroll containers on the very first layout pass—preventing overlap, clipping, and scroll jumps.
enum ChatTableLayout {
    static let cellPaddingH: CGFloat = 12
    static let headerCellPaddingV: CGFloat = 10
    static let bodyCellPaddingV: CGFloat = 9
    static let headerDividerHeight: CGFloat = 1
    static let bodyDividerHeight: CGFloat = 0.5
    static let lineSpacingFactor: CGFloat = 0.36
    private static let minNarrowWidth: CGFloat = 42
    #if os(macOS)
    static let defaultContainerWidth: CGFloat = 760
    static let scrollBottomInset: CGFloat = 2
    private static let minProseWidth: CGFloat = 104
    private static let maxUnconstrainedColWidth: CGFloat = 320
    private static let maxScrollColWidth: CGFloat = 260
    #else
    static let defaultContainerWidth: CGFloat = 340
    static let scrollBottomInset: CGFloat = 6
    private static let minProseWidth: CGFloat = 116
    private static let maxUnconstrainedColWidth: CGFloat = 240
    private static let maxScrollColWidth: CGFloat = 220
    #endif

    static let liveMeasureRowLimit = 80
    static let maxCachedRowCount = 400

    private struct MetricsKey: Hashable {
        let table: ChatTable
        let fontSizeBits: UInt64
    }

    private struct CellHeightKey: Hashable {
        let content: [ChatInline]
        let widthHalfPt: Int
        let fontSizeHalfPt: Int
        let isHeader: Bool
        let usesSelectableText: Bool

        static func == (lhs: Self, rhs: Self) -> Bool {
            lhs.widthHalfPt == rhs.widthHalfPt
                && lhs.fontSizeHalfPt == rhs.fontSizeHalfPt
                && lhs.isHeader == rhs.isHeader
                && lhs.usesSelectableText == rhs.usesSelectableText
                && ChatUTF8.inlinesEqual(lhs.content, rhs.content)
        }

        func hash(into hasher: inout Hasher) {
            hasher.combine(content)
            hasher.combine(widthHalfPt)
            hasher.combine(fontSizeHalfPt)
            hasher.combine(isHeader)
            hasher.combine(usesSelectableText)
        }
    }

    struct Metrics {
        let count: Int
        let natural: [CGFloat]
        let headerFloor: [CGFloat]
    }

    @MainActor private static let metricsCache = BoundedValueCache<MetricsKey, Metrics>(
        countLimit: 64,
        maxEntryCost: 100_000,
        maxTotalCost: 500_000
    )

    @MainActor private static let cellHeightCache = BoundedValueCache<CellHeightKey, CGFloat>(
        countLimit: 2048,
        maxEntryCost: 20_000,
        maxTotalCost: 1_000_000
    )

    static func columnCount(for table: ChatTable) -> Int {
        // The GFM parser emits one alignment per column, including unaligned columns.
        max(table.header.count, table.alignments.count)
    }

    static func needsHorizontalScroll(totalWidth: CGFloat, availableWidth: CGFloat) -> Bool {
        totalWidth > availableWidth + 0.5
    }

    static func contentHash(table: ChatTable, shownRows: Int) -> Int {
        var hasher = Hasher()
        hasher.combine(table.alignments)
        hasher.combine(table.header)
        let clamped = max(0, min(shownRows, table.rows.count))
        hasher.combine(clamped)
        for rowIndex in 0..<clamped {
            hasher.combine(table.rows[rowIndex])
        }
        return hasher.finalize()
    }

    @MainActor static func measureCardHeight(
        table: ChatTable,
        columnWidths: [CGFloat],
        fontSize: CGFloat,
        shownRows: Int,
        usesSelectableText: Bool
    ) -> CGFloat {
        guard !columnWidths.isEmpty else { return 0 }
        let clampedRows = max(0, min(shownRows, table.rows.count))
        var totalHeight: CGFloat = 0

        if !table.header.isEmpty {
            totalHeight += measureRowHeight(
                cells: table.header,
                columnWidths: columnWidths,
                fontSize: fontSize,
                isHeader: true,
                usesSelectableText: usesSelectableText
            )
        }

        for rowIndex in 0..<clampedRows {
            if rowIndex > 0 || !table.header.isEmpty {
                totalHeight += (rowIndex == 0 && !table.header.isEmpty) ? headerDividerHeight : bodyDividerHeight
            }
            totalHeight += measureRowHeight(
                cells: table.rows[rowIndex],
                columnWidths: columnWidths,
                fontSize: fontSize,
                isHeader: false,
                usesSelectableText: usesSelectableText
            )
        }

        return ceil(totalHeight)
    }

    @MainActor static func measureRowHeight(
        cells: [[ChatInline]],
        columnWidths: [CGFloat],
        fontSize: CGFloat,
        isHeader: Bool,
        usesSelectableText: Bool
    ) -> CGFloat {
        let padV = isHeader ? headerCellPaddingV : bodyCellPaddingV
        var maxCellHeight: CGFloat = 0
        for column in 0..<columnWidths.count {
            let content = column < cells.count ? cells[column] : []
            let cellWidth = max(1, columnWidths[column] - cellPaddingH * 2)
            let h = measureCellHeight(
                content,
                width: cellWidth,
                fontSize: fontSize,
                isHeader: isHeader,
                usesSelectableText: usesSelectableText
            )
            if h > maxCellHeight { maxCellHeight = h }
        }
        return maxCellHeight + padV * 2
    }

    @MainActor static func measureCellHeight(
        _ content: [ChatInline],
        width: CGFloat,
        fontSize: CGFloat,
        isHeader: Bool,
        usesSelectableText: Bool
    ) -> CGFloat {
        let widthHalfPt = max(2, Int((width * 2).rounded()))
        let fontSizeHalfPt = max(2, Int((fontSize * 2).rounded()))
        let key = CellHeightKey(
            content: content,
            widthHalfPt: widthHalfPt,
            fontSizeHalfPt: fontSizeHalfPt,
            isHeader: isHeader,
            usesSelectableText: usesSelectableText
        )
        if let hit = cellHeightCache.get(key) {
            return hit
        }

        let height: CGFloat
        if content.isEmpty {
            height = emptyCellHeight(fontSize: fontSize, isHeader: isHeader, usesSelectableText: usesSelectableText)
        } else {
            let attributed = AgentAttributedBuilder.inlineAttributed(
                content,
                fontSize: fontSize,
                bold: isHeader,
                boldWeight: .semibold,
                ink: .primary,
                onAccent: false,
                linkFiles: false,
                lineSpacingFactor: lineSpacingFactor,
                alignment: .leading,
                tracking: 0
            )
            if attributed.length == 0 {
                height = emptyCellHeight(fontSize: fontSize, isHeader: isHeader, usesSelectableText: usesSelectableText)
            } else {
                let measured = AgentTextMeasurer.measure(attributed, proposedWidth: width, hug: false)
                height = max(1, ceil(measured.height))
            }
        }

        let cost = max(8, ChatMarkdownInline.plainText(content).utf8.count + 8)
        cellHeightCache.set(height, for: key, cost: cost)
        return height
    }

    @MainActor private static func emptyCellHeight(fontSize: CGFloat, isHeader: Bool, usesSelectableText: Bool) -> CGFloat {
        if usesSelectableText { return 1 }
        let platformFont = AgentAttributedBuilder.platformFont(fontSize, weight: isHeader ? .semibold : .regular)
        #if os(macOS)
        return max(1, ceil(platformFont.ascender - platformFont.descender + platformFont.leading))
        #else
        return max(1, ceil(platformFont.lineHeight))
        #endif
    }

    @MainActor static func columnWidths(
        table: ChatTable,
        fontSize: CGFloat,
        availableWidth: CGFloat,
        maxMeasureRows: Int,
        cacheable: Bool
    ) -> [CGFloat] {
        let metrics: Metrics
        if cacheable {
            metrics = cachedMetrics(table: table, fontSize: fontSize)
        } else {
            metrics = computeMetrics(table: table, fontSize: fontSize, maxRows: maxMeasureRows).metrics
        }
        return columnWidths(metrics: metrics, availableWidth: availableWidth)
    }

    @MainActor private static func cachedMetrics(table: ChatTable, fontSize: CGFloat) -> Metrics {
        let key = MetricsKey(table: table, fontSizeBits: Double(fontSize).bitPattern)
        if let hit = metricsCache.get(key) { return hit }
        let computed = computeMetrics(table: table, fontSize: fontSize, maxRows: table.rows.count)
        if computed.metrics.count > 0 {
            metricsCache.set(computed.metrics, for: key, cost: computed.cost)
        }
        return computed.metrics
    }

    private static func computeMetrics(table: ChatTable, fontSize: CGFloat, maxRows: Int) -> (metrics: Metrics, cost: Int) {
        let count = columnCount(for: table)
        guard count > 0 else { return (Metrics(count: 0, natural: [], headerFloor: []), 0) }

        var natural = Array(repeating: minNarrowWidth, count: count)
        var headerFloor = Array(repeating: minNarrowWidth, count: count)
        let sampleCount = min(table.rows.count, max(0, maxRows))
        var cost = 16

        for col in 0..<count {
            let headerW: CGFloat
            if col < table.header.count {
                let est = estimateCellWidth(table.header[col], fontSize: fontSize, strong: true)
                headerW = est.width + cellPaddingH * 2
                cost += est.cost
            } else {
                headerW = minNarrowWidth
            }
            headerFloor[col] = max(minNarrowWidth, min(ceil(headerW), 160))

            var maxW = headerW
            for rowIndex in 0..<sampleCount {
                let row = table.rows[rowIndex]
                guard col < row.count else { continue }
                let est = estimateCellWidth(row[col], fontSize: fontSize, strong: false)
                let w = est.width + cellPaddingH * 2
                cost += est.cost
                if w > maxW { maxW = w }
            }
            natural[col] = max(minNarrowWidth, ceil(maxW))
        }

        return (Metrics(count: count, natural: natural, headerFloor: headerFloor), cost)
    }

    private static func columnWidths(metrics: Metrics, availableWidth: CGFloat) -> [CGFloat] {
        let count = metrics.count
        guard count > 0 else { return [] }
        let natural = metrics.natural
        let headerFloor = metrics.headerFloor
        let targetWidth = max(200, floor(availableWidth) - 2)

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

    private static func estimateCellWidth(_ nodes: [ChatInline], fontSize: CGFloat, strong: Bool) -> (width: CGFloat, cost: Int) {
        let plain = ChatMarkdownInline.plainText(nodes)
        guard !plain.isEmpty else { return (0, 2) }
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
                if width >= 4096 {
                    width = 4096
                    break
                }
            }
            if width > maxLine { maxLine = width }
            if maxLine >= 4096 { break }
        }
        let weightFactor: CGFloat = strong ? 1.06 : 1.0
        return (maxLine * weightFactor + CGFloat(codeSpans) * 4 + 4, plain.utf8.count + 4)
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

private struct ChatTableHeightSignature: Equatable, Sendable {
    let contentHash: Int
    let shownRows: Int
    let widths: [CGFloat]
    let fontSizeBits: UInt64
    let isLive: Bool
    let usesSelectableText: Bool
    let scrollBottomInset: CGFloat
}

private struct ChatTableHeightObservation: Equatable, Sendable {
    let signature: ChatTableHeightSignature
    let height: CGFloat
}

private struct ChatMarkdownTable: View {
    #if os(macOS)
    private static let previewRowLimit = 80
    private static let expandPageSize = 120
    #endif

    let table: ChatTable
    let fontSize: CGFloat
    var selectionScope: String = ""
    #if os(macOS)
    var blockKey: MarkdownBlockKey? = nil
    @Environment(\.transcriptContentResize) private var contentResize
    @Environment(\.markdownBlockExpansions) private var expansions
    @State private var visibleRowLimit: Int?
    #endif
    @Environment(\.chatOnAccent) private var onAccent
    @Environment(\.markdownIsLive) private var isLive
    @Environment(\.markdownContainerWidth) private var environmentContainerWidth
    @Environment(\.agentSelectionCoordinator) private var selectionCoordinator
    @Environment(\.agentAnnotationMessageID) private var annotationMessageID
    @State private var availableWidth: CGFloat = 0
    @State private var measuredScrollHeight: ChatTableHeightObservation?

    private var tableFontSize: CGFloat {
        max(11.5, fontSize - 1)
    }

    private var effectiveWidth: CGFloat {
        if availableWidth > 120 { return availableWidth }
        if let env = environmentContainerWidth, env > 120 { return floor(env) }
        return ChatTableLayout.defaultContainerWidth
    }

    var body: some View {
        let totalRows = table.rows.count
        #if os(macOS)
        let currentLimit = visibleRowLimit ?? blockKey.flatMap { expansions?.limit(for: $0) } ?? Self.previewRowLimit
        let shownRows = min(totalRows, currentLimit)
        #else
        let shownRows = totalRows
        #endif
        let widths = ChatTableLayout.columnWidths(
            table: table,
            fontSize: tableFontSize,
            availableWidth: effectiveWidth,
            maxMeasureRows: isLive ? min(shownRows, ChatTableLayout.liveMeasureRowLimit) : totalRows,
            cacheable: !isLive && totalRows <= ChatTableLayout.maxCachedRowCount
        )
        let totalWidth = widths.reduce(0, +)
        let needsScroll = ChatTableLayout.needsHorizontalScroll(totalWidth: totalWidth, availableWidth: effectiveWidth)
        let scrollBottomInset = ChatTableLayout.scrollBottomInset
        let usesSelectableText = selectionCoordinator != nil && annotationMessageID != nil && !isLive

        VStack(alignment: .leading, spacing: 0) {
            Color.clear
                .frame(height: 0)
                .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width in
                    recordWidth(width)
                }

            if !widths.isEmpty {
                let card = tableCard(columnWidths: widths, totalWidth: totalWidth, shownRows: shownRows)
                    .fixedSize(horizontal: false, vertical: true)
                if needsScroll {
                    let heightSignature = ChatTableHeightSignature(
                        contentHash: ChatTableLayout.contentHash(table: table, shownRows: shownRows),
                        shownRows: shownRows,
                        widths: widths,
                        fontSizeBits: Double(tableFontSize).bitPattern,
                        isLive: isLive,
                        usesSelectableText: usesSelectableText,
                        scrollBottomInset: scrollBottomInset
                    )
                    let estimatedScrollHeight = max(
                        1,
                        ChatTableLayout.measureCardHeight(
                            table: table,
                            columnWidths: widths,
                            fontSize: tableFontSize,
                            shownRows: shownRows,
                            usesSelectableText: usesSelectableText
                        ) + scrollBottomInset
                    )
                    let resolvedScrollHeight: CGFloat = {
                        if let measured = measuredScrollHeight,
                           measured.signature == heightSignature,
                           measured.height > 0 {
                            return measured.height
                        }
                        return estimatedScrollHeight
                    }()
                    // Size the horizontal ScrollView synchronously from measured cell heights on pass 1,
                    // then refine only if SwiftUI's actual rendered height differs for the same signature.
                    ScrollView(.horizontal, showsIndicators: true) {
                        card
                            .padding(.bottom, scrollBottomInset)
                            .fixedSize(horizontal: false, vertical: true)
                            .onGeometryChange(for: ChatTableHeightObservation.self) { proxy in
                                ChatTableHeightObservation(signature: heightSignature, height: ceil(proxy.size.height))
                            } action: { observed in
                                recordMeasuredHeight(observed, currentHeight: resolvedScrollHeight)
                            }
                    }
                    .scrollBounceBehavior(.basedOnSize, axes: .horizontal)
                    .frame(height: resolvedScrollHeight, alignment: .top)
                    .clipped()
                } else {
                    card
                }
                #if os(macOS)
                if totalRows > Self.previewRowLimit {
                    let remaining = totalRows - shownRows
                    let expanded = currentLimit > Self.previewRowLimit
                    let ink = onAccent ? Theme.onUserBubble.opacity(0.76) : Theme.foreground.opacity(0.58)
                    HStack(spacing: 12) {
                        Text("\(shownRows) / \(totalRows) 行")
                            .font(Theme.font(11.5))
                            .monospacedDigit()
                            .foregroundStyle(ink)
                        Spacer(minLength: 8)
                        if remaining > 0 {
                            let step = remaining <= Self.expandPageSize + 40 ? remaining : Self.expandPageSize
                            Button(step == remaining ? "展开剩余 \(remaining) 行" : "再显示 \(step) 行") {
                                contentResize?(.expand)
                                let next = currentLimit + step
                                visibleRowLimit = next
                                if let blockKey { expansions?.setLimit(next, for: blockKey) }
                            }
                            .buttonStyle(.plain)
                            .font(Theme.font(11.5, weight: .medium))
                            .foregroundStyle(onAccent ? Theme.onUserBubble : Theme.brandInk)
                            .contentShape(Rectangle())
                        }
                        if expanded {
                            Button("收起") {
                                contentResize?(.collapse)
                                visibleRowLimit = Self.previewRowLimit
                                if let blockKey { expansions?.clear(for: blockKey) }
                            }
                            .buttonStyle(.plain)
                            .font(Theme.font(11.5, weight: .medium))
                            .foregroundStyle(ink)
                            .contentShape(Rectangle())
                        }
                    }
                    .padding(.horizontal, 4)
                    .padding(.top, 5)
                }
                #endif
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .onChange(of: needsScroll) { _, scrolling in
            if !scrolling && measuredScrollHeight != nil {
                measuredScrollHeight = nil
            }
        }
        #if os(macOS)
        .onChange(of: totalRows) { _, count in
            if count <= Self.previewRowLimit && currentLimit != Self.previewRowLimit {
                visibleRowLimit = Self.previewRowLimit
                if let blockKey { expansions?.clear(for: blockKey) }
            }
        }
        #endif
        .accessibilityLabel("表格")
    }

    private func recordWidth(_ width: CGFloat) {
        let rounded = floor(width)
        guard rounded > 120 else { return }
        if availableWidth > 120 {
            guard abs(rounded - availableWidth) >= 2 else { return }
        } else if environmentContainerWidth != nil, abs(rounded - effectiveWidth) < 2 {
            return
        }
        availableWidth = rounded
    }

    private func recordMeasuredHeight(_ observed: ChatTableHeightObservation, currentHeight: CGFloat) {
        guard observed.height > 0 else { return }
        guard abs(observed.height - currentHeight) >= 0.5 else { return }
        measuredScrollHeight = observed
    }

    private func tableCard(columnWidths: [CGFloat], totalWidth: CGFloat, shownRows: Int) -> some View {
        let borderColor = onAccent ? Theme.onUserBubble.opacity(0.28) : Theme.borderStrong
        let headerDivider = onAccent ? Theme.onUserBubble.opacity(0.26) : Theme.borderStrong
        let rowDivider = onAccent ? Theme.onUserBubble.opacity(0.14) : Theme.border
        let columnDivider = onAccent ? Theme.onUserBubble.opacity(0.14) : Theme.border
        let cardBackground = onAccent ? Theme.onUserBubble.opacity(0.08) : Theme.card

        return VStack(alignment: .leading, spacing: 0) {
            if !table.header.isEmpty {
                tableRow(table.header, columnWidths: columnWidths, isHeader: true, rowIndex: -1)
            }
            ForEach(0..<shownRows, id: \.self) { rowIndex in
                let cells = table.rows[rowIndex]
                if rowIndex > 0 || !table.header.isEmpty {
                    let isHeaderSeparator = rowIndex == 0 && !table.header.isEmpty
                    Rectangle()
                        .fill(isHeaderSeparator ? headerDivider : rowDivider)
                        .frame(
                            width: totalWidth,
                            height: isHeaderSeparator ? ChatTableLayout.headerDividerHeight : ChatTableLayout.bodyDividerHeight
                        )
                }
                tableRow(cells, columnWidths: columnWidths, isHeader: false, rowIndex: rowIndex)
            }
        }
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
        let padV = isHeader ? ChatTableLayout.headerCellPaddingV : ChatTableLayout.bodyCellPaddingV
        let rowFill: Color = if isHeader {
            onAccent ? Theme.onUserBubble.opacity(0.14) : Theme.secondary
        } else if rowIndex % 2 == 1 {
            onAccent ? Theme.onUserBubble.opacity(0.05) : Theme.secondary.opacity(0.38)
        } else {
            .clear
        }

        return HStack(alignment: .top, spacing: 0) {
            ForEach(0..<columnWidths.count, id: \.self) { column in
                let colWidth = columnWidths[column]
                let content = column < cells.count ? cells[column] : []
                ChatMarkdownInline(
                    content: content,
                    fontSize: tableFontSize,
                    strong: isHeader,
                    boldWeight: .semibold,
                    lineSpacingFactor: ChatTableLayout.lineSpacingFactor,
                    alignment: textAlignment(column),
                    selectionBlockID: "\(selectionScope)r\(rowIndex)c\(column)"
                )
                .multilineTextAlignment(textAlignment(column))
                .frame(width: max(1, colWidth - padH * 2), alignment: alignment(column))
                .padding(.horizontal, padH)
                .padding(.vertical, padV)
            }
        }
        .background(rowFill)
        .fixedSize(horizontal: false, vertical: true)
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

    private struct CacheKey: Hashable {
        let content: [ChatInline]
        let sizeBits: UInt64
        let bold: Bool
        let boldWeightTag: Int
        let onAccent: Bool
        let files: Bool
        let isDark: Bool

        static func == (lhs: Self, rhs: Self) -> Bool {
            lhs.sizeBits == rhs.sizeBits && lhs.bold == rhs.bold && lhs.boldWeightTag == rhs.boldWeightTag
                && lhs.onAccent == rhs.onAccent && lhs.files == rhs.files && lhs.isDark == rhs.isDark
                && ChatUTF8.inlinesEqual(lhs.content, rhs.content)
        }

        func hash(into hasher: inout Hasher) {
            // Canonical hash is strictly coarser than byte-exact `==`, preserving `Hashable`.
            hasher.combine(content)
            hasher.combine(sizeBits)
            hasher.combine(bold)
            hasher.combine(boldWeightTag)
            hasher.combine(onAccent)
            hasher.combine(files)
            hasher.combine(isDark)
        }
    }

    private struct Rendered {
        let attributed: AttributedString
        #if os(macOS)
        let links: [CopyableLink]
        #endif
    }

    private static let cache = BoundedValueCache<CacheKey, Rendered>(
        countLimit: 512,
        maxEntryCost: 50_000,
        maxTotalCost: 1_500_000
    )

    let content: [ChatInline]
    let fontSize: CGFloat
    var strong = false
    var boldWeight: Font.Weight = .semibold
    var lineSpacingFactor: CGFloat = 0.46
    var alignment: TextAlignment = .leading
    var tracking: CGFloat = 0
    var selectionBlockID: String? = nil
    @Environment(\.chatInk) private var ink
    @Environment(\.chatOnAccent) private var onAccent
    @Environment(\.chatLocalFileLinks) private var localFiles
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.agentSelectionCoordinator) private var selectionCoordinator
    @Environment(\.agentAnnotationMessageID) private var annotationMessageID
    @Environment(\.markdownIsLive) private var isLive

    private var selectableStyleSignature: Int {
        var hasher = Hasher()
        hasher.combine(Double(fontSize).bitPattern)
        hasher.combine(strong)
        hasher.combine(Self.weightTag(boldWeight))
        hasher.combine(Double(lineSpacingFactor).bitPattern)
        hasher.combine(onAccent)
        hasher.combine(localFiles)
        hasher.combine(colorScheme == .dark)
        hasher.combine(Double(tracking).bitPattern)
        hasher.combine(alignment == .center ? 1 : alignment == .trailing ? 2 : 0)
        hasher.combine(content)
        return hasher.finalize()
    }

    var body: some View {
        if let coordinator = selectionCoordinator, let messageID = annotationMessageID, !isLive {
            let attributed = AgentAttributedBuilder.inlineAttributed(
                content,
                fontSize: fontSize,
                bold: strong,
                boldWeight: boldWeight,
                ink: ink,
                onAccent: onAccent,
                linkFiles: localFiles,
                lineSpacingFactor: lineSpacingFactor,
                alignment: alignment,
                tracking: tracking
            )
            AgentSelectableText(
                messageID: messageID,
                blockID: selectionBlockID ?? "inline:\(UTF8StringKey(Self.plainText(content)).hashValue)",
                attributed: attributed,
                styleSignature: selectableStyleSignature,
                hug: false,
                coordinator: coordinator
            )
        } else {
            let rendered = Self.cachedRender(
                content,
                size: fontSize,
                bold: strong,
                boldWeight: boldWeight,
                onAccent: onAccent,
                files: localFiles,
                isDark: colorScheme == .dark
            )
            let textView = Text(rendered.attributed)
                .font(Theme.font(fontSize))
                .foregroundStyle(ink)
                .lineSpacing(fontSize * lineSpacingFactor)
                .fixedSize(horizontal: false, vertical: true)
                .textSelection(.enabled)
            #if os(macOS)
            let links = rendered.links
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
    }

    private static func weightTag(_ weight: Font.Weight) -> Int {
        switch weight {
        case .ultraLight: 100
        case .thin: 200
        case .light: 300
        case .medium: 500
        case .semibold: 600
        case .bold: 700
        case .heavy: 800
        case .black: 900
        default: 400
        }
    }

    private static func inlineCost(_ nodes: [ChatInline]) -> Int {
        var total = 0
        for node in nodes {
            switch node {
            case .text(let s), .code(let s): total += s.utf8.count + 4
            case .emphasis(let c), .strong(let c), .strikethrough(let c): total += 4 + inlineCost(c)
            case .link(let dest, let c): total += (dest?.utf8.count ?? 0) + 8 + inlineCost(c)
            case .image(let src, let alt): total += (src?.utf8.count ?? 0) + alt.utf8.count + 8
            }
        }
        return total
    }

    private static func cachedRender(
        _ nodes: [ChatInline],
        size: CGFloat,
        bold: Bool,
        boldWeight: Font.Weight,
        onAccent: Bool,
        files: Bool,
        isDark: Bool
    ) -> Rendered {
        let key = CacheKey(
            content: nodes,
            sizeBits: Double(size).bitPattern,
            bold: bold,
            boldWeightTag: weightTag(boldWeight),
            onAccent: onAccent,
            files: files,
            isDark: isDark
        )
        if let hit = cache.get(key) { return hit }
        #if os(macOS)
        var links: [CopyableLink] = []
        var seen = Set<String>()
        let attr = attributed(
            nodes, size: size, bold: bold, boldWeight: boldWeight,
            onAccent: onAccent, linkFiles: files, extractFiles: files,
            links: &links, seen: &seen
        )
        let rendered = Rendered(attributed: attr, links: links)
        #else
        let attr = attributed(
            nodes, size: size, bold: bold, boldWeight: boldWeight,
            onAccent: onAccent, linkFiles: files
        )
        let rendered = Rendered(attributed: attr)
        #endif
        cache.set(rendered, for: key, cost: inlineCost(nodes))
        return rendered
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

    /// Render the parser's inline tree directly in a single pass (also collecting
    /// macOS context-menu links without re-parsing file refs or URLs).
    #if os(macOS)
    private static func recordLink(
        label: String,
        target: String,
        into links: inout [CopyableLink],
        seen: inout Set<String>
    ) {
        guard !target.isEmpty, seen.insert(target).inserted else { return }
        links.append(CopyableLink(label: label, target: target))
    }

    private static func attributed(
        _ nodes: [ChatInline],
        size: CGFloat,
        bold: Bool = false,
        boldWeight: Font.Weight = .semibold,
        italic: Bool = false,
        onAccent: Bool = false,
        linkFiles: Bool = false,
        extractFiles: Bool = false,
        links: inout [CopyableLink],
        seen: inout Set<String>
    ) -> AttributedString {
        var result = AttributedString()
        for node in nodes {
            var part: AttributedString
            switch node {
            case .text(let text):
                part = linkFiles ? ChatLinks.linkedText(text, matches: CliFileRefs.find(in: text), color: onAccent ? Theme.onUserBubble : Theme.brandInk) : AttributedString(text)
            case .image(let destination, let alt):
                part = AttributedString(alt.isEmpty ? "图片" : alt)
                if linkFiles, let destination, let url = fileLink(destination, label: alt) {
                    part.link = url
                    part.foregroundColor = onAccent ? Theme.onUserBubble : Theme.brandInk
                    part.underlineStyle = .single
                }
            case .code(let text):
                part = AttributedString(text)
                part.font = .system(size: max(11, size * 0.87), weight: bold ? boldWeight : .regular, design: .monospaced)
                let fileURL: URL?
                if linkFiles {
                    let parsed = CliFileRefs.parse(text)
                    fileURL = parsed.flatMap { ChatLinks.url(for: $0) }
                    if extractFiles ? (parsed != nil) : FilePathMatcher.isFilePath(text) {
                        recordLink(label: text, target: text, into: &links, seen: &seen)
                    }
                } else {
                    let isPath = FilePathMatcher.isFilePath(text)
                    fileURL = isPath ? ChatLinks.url(forPath: text) : nil
                    if extractFiles ? (CliFileRefs.parse(text) != nil) : isPath {
                        recordLink(label: text, target: text, into: &links, seen: &seen)
                    }
                }
                if let url = fileURL {
                    part.link = url
                    part.foregroundColor = onAccent ? Theme.onUserBubble : Theme.brandInk
                    part.backgroundColor = onAccent ? Theme.onUserBubble.opacity(0.18) : Theme.brandSoft
                } else {
                    part.backgroundColor = onAccent ? Theme.onUserBubble.opacity(0.16) : Theme.wash
                }
            case .emphasis(let children):
                part = attributed(children, size: size, bold: bold, boldWeight: boldWeight, italic: true, onAccent: onAccent, linkFiles: linkFiles, extractFiles: extractFiles, links: &links, seen: &seen)
            case .strong(let children):
                part = attributed(children, size: size, bold: true, boldWeight: boldWeight, italic: italic, onAccent: onAccent, linkFiles: linkFiles, extractFiles: extractFiles, links: &links, seen: &seen)
            case .strikethrough(let children):
                part = attributed(children, size: size, bold: bold, boldWeight: boldWeight, italic: italic, onAccent: onAccent, linkFiles: linkFiles, extractFiles: extractFiles, links: &links, seen: &seen)
                part.strikethroughStyle = .single
            case .link(let destination, let children):
                var resolvedURL: URL?
                if let destination {
                    let label = plainText(children)
                    let attachmentID = AttachmentLink.inlineID(from: destination)
                    let openableURL = URL(string: destination).flatMap { Markdown.isOpenable($0) ? $0 : nil }
                    let parsedRef: CliFileRef? = (openableURL == nil && attachmentID == nil && (extractFiles || linkFiles))
                        ? CliFileRefs.parse(destination, loose: true)
                        : nil
                    // Preserve exact context-menu precedence and pre-order traversal before visiting children.
                    if attachmentID != nil {
                        recordLink(label: label, target: destination, into: &links, seen: &seen)
                    } else if let openableURL {
                        recordLink(label: label, target: openableURL.absoluteString, into: &links, seen: &seen)
                    } else if extractFiles, let parsedRef {
                        let target = destination.trimmingCharacters(in: .whitespacesAndNewlines)
                        recordLink(label: label, target: target.isEmpty ? parsedRef.path : target, into: &links, seen: &seen)
                    }
                    // Preserve exact attributed-link precedence: openable URL, then inline attachment, then local file.
                    if let openableURL {
                        resolvedURL = openableURL
                    } else if let attachmentID {
                        resolvedURL = ChatLinks.url(forAttachment: attachmentID, name: label)
                    } else if linkFiles, let parsedRef {
                        resolvedURL = ChatLinks.url(for: parsedRef)
                    }
                }
                part = attributed(children, size: size, bold: bold, boldWeight: boldWeight, italic: italic, onAccent: onAccent, linkFiles: false, extractFiles: extractFiles, links: &links, seen: &seen)
                // Trust only the destination, never a path in the label or a user-supplied private scheme.
                part.link = resolvedURL
                if part.link != nil {
                    part.foregroundColor = onAccent ? Theme.onUserBubble : Theme.brandInk
                    part.underlineStyle = .single
                }
            }
            switch node {
            case .text, .image:
                var font = Theme.font(size, weight: bold ? boldWeight : .regular)
                if italic { font = font.italic() }
                part.font = font
            default:
                break
            }
            result.append(part)
        }
        return result
    }
    #else
    private static func attributed(
        _ nodes: [ChatInline],
        size: CGFloat,
        bold: Bool = false,
        boldWeight: Font.Weight = .semibold,
        italic: Bool = false,
        onAccent: Bool = false,
        linkFiles: Bool = false
    ) -> AttributedString {
        var result = AttributedString()
        for node in nodes {
            var part: AttributedString
            switch node {
            case .text(let text):
                part = linkFiles ? ChatLinks.linkedText(text, matches: CliFileRefs.find(in: text), color: onAccent ? Theme.onUserBubble : Theme.brandInk) : AttributedString(text)
            case .image(let destination, let alt):
                part = AttributedString(alt.isEmpty ? "图片" : alt)
                if linkFiles, let destination, let url = fileLink(destination, label: alt) {
                    part.link = url
                    part.foregroundColor = onAccent ? Theme.onUserBubble : Theme.brandInk
                    part.underlineStyle = .single
                }
            case .code(let text):
                part = AttributedString(text)
                part.font = .system(size: max(11, size * 0.87), weight: bold ? boldWeight : .regular, design: .monospaced)
                let fileURL: URL? = linkFiles
                    ? CliFileRefs.parse(text).flatMap { ChatLinks.url(for: $0) }
                    : (FilePathMatcher.isFilePath(text) ? ChatLinks.url(forPath: text) : nil)
                if let url = fileURL {
                    part.link = url
                    part.foregroundColor = onAccent ? Theme.onUserBubble : Theme.brandInk
                    part.backgroundColor = onAccent ? Theme.onUserBubble.opacity(0.18) : Theme.brandSoft
                } else {
                    part.backgroundColor = onAccent ? Theme.onUserBubble.opacity(0.16) : Theme.wash
                }
            case .emphasis(let children):
                part = attributed(children, size: size, bold: bold, boldWeight: boldWeight, italic: true, onAccent: onAccent, linkFiles: linkFiles)
            case .strong(let children):
                part = attributed(children, size: size, bold: true, boldWeight: boldWeight, italic: italic, onAccent: onAccent, linkFiles: linkFiles)
            case .strikethrough(let children):
                part = attributed(children, size: size, bold: bold, boldWeight: boldWeight, italic: italic, onAccent: onAccent, linkFiles: linkFiles)
                part.strikethroughStyle = .single
            case .link(let destination, let children):
                part = attributed(children, size: size, bold: bold, boldWeight: boldWeight, italic: italic, onAccent: onAccent, linkFiles: false)
                // Trust only the destination, never a path in the label or a user-supplied private scheme.
                part.link = nil
                if let destination {
                    if let url = URL(string: destination), Markdown.isOpenable(url) { part.link = url }
                    else { part.link = fileLink(destination, label: plainText(children), allowPaths: linkFiles) }
                    if part.link != nil {
                        part.foregroundColor = onAccent ? Theme.onUserBubble : Theme.brandInk
                        part.underlineStyle = .single
                    }
                }
            }
            switch node {
            case .text, .image:
                var font = Theme.font(size, weight: bold ? boldWeight : .regular)
                if italic { font = font.italic() }
                part.font = font
            default:
                break
            }
            result.append(part)
        }
        return result
    }
    #endif
}
