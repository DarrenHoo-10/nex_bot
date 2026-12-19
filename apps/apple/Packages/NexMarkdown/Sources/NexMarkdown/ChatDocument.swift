import Foundation
import cmark_gfm
import cmark_gfm_extensions

/// Value types keep the parser implementation out of the SwiftUI view tree.
public indirect enum ChatInline: Hashable, Sendable {
    case text(String)
    case code(String)
    case emphasis([ChatInline])
    case strong([ChatInline])
    case strikethrough([ChatInline])
    case link(destination: String?, children: [ChatInline])
    case image(source: String?, alt: String)
}

public enum ChatColumnAlignment: Hashable, Sendable { case left, center, right }

public struct ChatTable: Hashable, Sendable {
    public let alignments: [ChatColumnAlignment]
    public let header: [[ChatInline]]
    public let rows: [[[ChatInline]]]
}

public struct ChatListItem: Hashable, Sendable {
    /// Nil is a regular list item; true/false is a read-only GFM task checkbox.
    public let checked: Bool?
    public let blocks: [ChatBlock]
}

public indirect enum ChatBlock: Hashable, Sendable {
    case paragraph([ChatInline])
    case heading(level: Int, content: [ChatInline])
    case code(language: String?, text: String)
    case quote([ChatBlock])
    case list(start: Int?, items: [ChatListItem])
    case table(ChatTable)
    case rule
    case literal(String)
}

/// CommonMark + GFM, including tables, tasks, autolinks and strikethrough.
/// Streaming snapshots use the same parser for the mutable suffix.
public struct ChatDocument: Equatable, Sendable {
    public let blocks: [ChatBlock]
    /// Actual HTML nodes or chart code fences use the isolated rich document.
    public let staticHTML: String?
    private static let registerExtensions: Void = cmark_gfm_core_extensions_ensure_registered()
    private final class CacheStore: @unchecked Sendable {
        struct Entry {
            let document: ChatDocument
            let bytes: Int
            var tick: UInt64
        }

        let lock = NSLock()
        var entries: [UTF8StringKey: Entry] = [:]
        var clock: UInt64 = 0
        var totalBytes = 0
        let limit = 256
        let maxEntryBytes = 200_000
        let maxTotalBytes = 4_000_000

        func get(_ source: String) -> ChatDocument? {
            let key = UTF8StringKey(source)
            lock.lock(); defer { lock.unlock() }
            guard let entry = entries[key] else { return nil }
            clock &+= 1
            entries[key]?.tick = clock
            return entry.document
        }

        func set(_ source: String, document: ChatDocument) {
            let bytes = source.utf8.count
            guard bytes <= maxEntryBytes else { return }
            let key = UTF8StringKey(source)
            lock.lock(); defer { lock.unlock() }
            clock &+= 1
            if let existing = entries[key] {
                totalBytes -= existing.bytes
            }
            entries[key] = Entry(document: document, bytes: bytes, tick: clock)
            totalBytes += bytes
            while entries.count > limit || (totalBytes > maxTotalBytes && entries.count > 1) {
                guard let victim = entries.min(by: { $0.value.tick < $1.value.tick })?.key,
                      let removed = entries.removeValue(forKey: victim) else { break }
                totalBytes -= removed.bytes
            }
        }
    }
    private static let cache = CacheStore()

    /// Non-parsing lookup in the bounded document cache.
    public static func cachedIfPresent(_ source: String) -> ChatDocument? {
        cache.get(source)
    }

    /// Publishes a settled document into the bounded cache without reparsing.
    public static func store(_ document: ChatDocument, for source: String) {
        cache.set(source, document: document)
    }

    /// Cached CommonMark + GFM parse so SwiftUI body re-evaluations skip redundant C parser runs.
    public static func cached(_ source: String) -> ChatDocument {
        if let hit = cache.get(source) { return hit }
        let parsed = ChatDocument(source)
        cache.set(source, document: parsed)
        return parsed
    }

    public init(_ source: String) {
        self.init(source, boundary: nil)
    }

    fileprivate init(blocks: [ChatBlock]) {
        self.blocks = blocks
        staticHTML = nil
    }

    fileprivate init(_ source: String, boundary: ((Int, Int) -> Void)?) {
        // Use the same GFM features as remark-gfm, without smart punctuation or
        // the non-GFM table spanning extension. Registration is once/thread-safe.
        _ = Self.registerExtensions
        guard let parser = cmark_parser_new(CMARK_OPT_DEFAULT) else { blocks = [.literal(source)]; staticHTML = nil; return }
        defer { cmark_parser_free(parser) }
        for name in ["table", "strikethrough", "autolink", "tasklist"] {
            cmark_parser_attach_syntax_extension(parser, cmark_find_syntax_extension(name))
        }
        source.withCString { cmark_parser_feed(parser, $0, source.utf8.count) }
        guard let document = cmark_parser_finish(parser) else { blocks = [.literal(source)]; staticHTML = nil; return }
        defer { cmark_node_free(document) }
        let hasBracket = source.utf8.contains(91)
        let lines: [[UInt8]]
        if hasBracket || boundary != nil {
            let normalized = source.utf8.contains(13)
                ? source.replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
                : source
            lines = normalized.split(separator: "\n", omittingEmptySubsequences: false).map { Array($0.utf8) }
        } else {
            lines = []
        }
        if hasBracket {
            Self.repairQuotedTasks(document, sourceLines: lines)
        }
        if Self.containsHTML(document), let rendered = cmark_render_html(document, CMARK_OPT_UNSAFE, cmark_parser_get_syntax_extensions(parser)) {
            staticHTML = StaticHTML.sanitize(String(cString: rendered))
            free(rendered)
        } else { staticHTML = nil }
        blocks = Self.blocks(document, sourceLines: lines)
        if let boundary, staticHTML == nil, !blocks.isEmpty {
            Self.closedPrefix(document, source: source, lines: lines, count: blocks.count, boundary: boundary)
        }
    }

    /// cmark keeps nested lists, lazy quote continuations, tables and fences inside
    /// one root child. Never split within it. A partial line like "-"/"~~~" may
    /// still lose its block status, or turn into another item of the previous list.
    private static func closedPrefix(
        _ root: Node, source: String, lines: [[UInt8]], count: Int,
        boundary: (Int, Int) -> Void
    ) {
        let nodes = children(root)
        guard nodes.count == count else { return }  // e.g. a suppressed <br> block
        if let last = nodes.last, lines.count >= 3, lines.last?.isEmpty == true,
            lines[lines.count - 2].allSatisfy({ $0 == 32 || $0 == 9 }),
            ["paragraph", "heading", "table", "thematic_break"].contains(kind(last))
        {
            boundary(source.utf8.count, count)
            return
        }
        for i in (1..<count).reversed() {
            let start = Int(cmark_node_get_start_line(nodes[i])) - 1
            let previous = nodes[i - 1]
            let end = Int(cmark_node_get_end_line(previous))
            guard start > 0, lines.indices.contains(start), end > 0, end <= start else { continue }
            let blank = lines[start - 1].allSatisfy { $0 == 32 || $0 == 9 }
            if start == lines.count - 1 {
                guard blank, let first = lines[start].first, first != 32, first != 9 else { continue }
                if kind(previous) == "list", [42, 43, 45].contains(first) || (48...57).contains(first) { continue }
            }
            // A partial GFM delimiter can still merge a candidate header back into prose.
            if !blank, kind(nodes[i]) == "table", start + 1 == lines.count - 1 { continue }
            // Count original bytes, including CRLF. Never carry String.Index across snapshots.
            var line = 0
            var offset = 0
            var afterCR = false
            for byte in source.utf8 {
                if line == start && !(afterCR && byte == 10) { break }
                if byte == 13 || (byte == 10 && !afterCR) { line += 1 }
                afterCR = byte == 13
                offset += 1
            }
            if line == start { boundary(offset, i) }
            return
        }
    }

    private typealias Node = UnsafeMutablePointer<cmark_node>

    private static func children(_ node: Node) -> [Node] {
        var result: [Node] = [], child = cmark_node_first_child(node)
        while let current = child { result.append(current); child = cmark_node_next(current) }
        return result
    }

    private static func string(_ pointer: UnsafePointer<CChar>?) -> String {
        pointer.map { String(cString: $0) } ?? ""
    }

    private static func kind(_ node: Node) -> String { string(cmark_node_get_type_string(node)) }

    private static let htmlTriggerTags: Set<String> = Set(StaticHTML.tags + ["input"]).subtracting(["br"])

    private static func containsHTML(_ node: Node) -> Bool {
        let nodeKind = kind(node)
        if nodeKind == "html_block" || nodeKind == "html_inline" {
            if containsAllowedHTMLTag(string(cmark_node_get_literal(node))) { return true }
        } else if nodeKind == "code_block",
                  string(cmark_node_get_fence_info(node)).split(whereSeparator: { $0.isWhitespace }).first == "chart" {
            return true
        }
        return children(node).contains { containsHTML($0) }
    }

    private static func isASCIIAlpha(_ b: UInt8) -> Bool {
        (b >= 65 && b <= 90) || (b >= 97 && b <= 122)
    }

    /// Only real allowed static HTML tags (excluding plain `<br>`, which native blocks handle directly)
    /// should promote a Markdown message to the isolated WKWebView renderer. Angle-bracket placeholders
    /// like `<TeamID>`, `<uid>`, or `Array<String>` stay native and remain visible.
    private static func containsAllowedHTMLTag(_ raw: String) -> Bool {
        let bytes = Array(raw.utf8)
        var i = 0
        while i < bytes.count {
            if bytes[i] == 60 { // '<'
                // Skip HTML comments <!-- ... -->
                if i + 3 < bytes.count, bytes[i + 1] == 33, bytes[i + 2] == 45, bytes[i + 3] == 45 {
                    i += 4
                    var closed = false
                    while i + 2 < bytes.count {
                        if bytes[i] == 45, bytes[i + 1] == 45, bytes[i + 2] == 62 {
                            i += 3
                            closed = true
                            break
                        }
                        i += 1
                    }
                    if !closed { break }
                    continue
                }
                var j = i + 1
                while j < bytes.count && (bytes[j] == 32 || bytes[j] == 9 || bytes[j] == 10 || bytes[j] == 13) { j += 1 }
                let start = j
                if j < bytes.count && isASCIIAlpha(bytes[j]) {
                    j += 1
                    while j < bytes.count && (isASCIIAlpha(bytes[j]) || (bytes[j] >= 48 && bytes[j] <= 57)) { j += 1 }
                    if j == bytes.count || bytes[j] == 32 || bytes[j] == 9 || bytes[j] == 10 || bytes[j] == 13 || bytes[j] == 47 || bytes[j] == 62 {
                        let tag = String(decoding: bytes[start..<j], as: UTF8.self).lowercased()
                        if htmlTriggerTags.contains(tag) { return true }
                    }
                }
            }
            i += 1
        }
        return false
    }

    private static func isBreakTag(_ raw: String) -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard trimmed.hasPrefix("<br"), trimmed.hasSuffix(">") else { return false }
        let middle = trimmed.dropFirst(3).dropLast().trimmingCharacters(in: .whitespacesAndNewlines)
        return middle.isEmpty || middle == "/"
    }

    private static func blocks(_ parent: Node, sourceLines: [[UInt8]]) -> [ChatBlock] {
        children(parent).flatMap { node -> [ChatBlock] in
            switch kind(node) {
            case "paragraph": return [.paragraph(inlines(node))]
            case "heading": return [.heading(level: Int(cmark_node_get_heading_level(node)), content: inlines(node))]
            case "code_block":
                let language = string(cmark_node_get_fence_info(node))
                return [.code(language: language.isEmpty ? nil : language, text: string(cmark_node_get_literal(node)))]
            case "block_quote": return [.quote(blocks(node, sourceLines: sourceLines))]
            case "list":
                let start = cmark_node_get_list_type(node) == CMARK_ORDERED_LIST ? Int(cmark_node_get_list_start(node)) : nil
                let items = children(node).map { item in
                    listItem(item, sourceLines: sourceLines)
                }
                return [.list(start: start, items: items)]
            case "table":
                let count = Int(cmark_gfm_extensions_get_table_columns(node))
                let alignmentBytes = cmark_gfm_extensions_get_table_alignments(node)
                let alignments: [ChatColumnAlignment] = (0..<count).map { column in
                    switch alignmentBytes?[column] { case 99: return .center; case 114: return .right; default: return .left }
                }
                let rows = children(node)
                return [.table(ChatTable(
                    alignments: alignments,
                    header: rows.first.map { children($0).map { inlines($0) } } ?? [],
                    rows: rows.dropFirst().map { row in children(row).map { inlines($0) } }
                ))]
            case "thematic_break": return [.rule]
            // Literal fallback tree; mixed markup uses the sanitized staticHTML document.
            case "html_block":
                let literal = string(cmark_node_get_literal(node))
                let nonEmptyLines = literal.split(whereSeparator: \.isNewline).map(String.init).filter { !$0.trimmingCharacters(in: .whitespaces).isEmpty }
                if !nonEmptyLines.isEmpty && nonEmptyLines.allSatisfy({ Self.isBreakTag($0) }) { return [] }
                return [.literal(literal)]
            default: return blocks(node, sourceLines: sourceLines)
            }
        }
    }

    private static func quotedTaskMarker(for paragraph: Node, sourceLines: [[UInt8]]) -> Bool? {
        let line = Int(cmark_node_get_start_line(paragraph)) - 1
        let column = Int(cmark_node_get_start_column(paragraph)) - 1
        guard sourceLines.indices.contains(line) else { return nil }
        let row = sourceLines[line]
        guard column >= 0, column + 3 <= row.count else { return nil }
        let marker = row[column + 1]
        guard row[column] == 91, (marker == 32 || marker == 120 || marker == 88), row[column + 2] == 93,
              column + 3 == row.count || row[column + 3] == 32 || row[column + 3] == 9 else { return nil }
        return marker != 32
    }

    private static func repairQuotedTasks(_ node: Node, sourceLines: [[UInt8]]) {
        if cmark_node_get_type(node) == CMARK_NODE_ITEM, kind(node) == "item",
           let paragraph = cmark_node_first_child(node), kind(paragraph) == "paragraph",
           let text = cmark_node_first_child(paragraph), kind(text) == "text",
           let checked = quotedTaskMarker(for: paragraph, sourceLines: sourceLines) {
            let raw = string(cmark_node_get_literal(text))
            let value = String(raw.dropFirst(3).drop(while: { $0 == " " || $0 == "\t" }))
            cmark_node_set_syntax_extension(node, cmark_find_syntax_extension("tasklist"))
            cmark_gfm_extensions_set_tasklist_item_checked(node, checked)
            cmark_node_set_literal(text, value)
        }
        var child = cmark_node_first_child(node)
        while let current = child {
            repairQuotedTasks(current, sourceLines: sourceLines)
            child = cmark_node_next(current)
        }
    }

    private static func listItem(_ node: Node, sourceLines: [[UInt8]]) -> ChatListItem {
        var content = blocks(node, sourceLines: sourceLines)
        if kind(node) == "tasklist" {
            return ChatListItem(checked: cmark_gfm_extensions_get_tasklist_item_checked(node), blocks: content)
        }
        // cmark's task extension can miss markers behind a quote prefix. Check
        // the original first paragraph bytes, not unescaped display text: \[x]
        // and inline code must remain ordinary list content.
        if let paragraph = cmark_node_first_child(node), kind(paragraph) == "paragraph",
           let checked = quotedTaskMarker(for: paragraph, sourceLines: sourceLines),
           case .paragraph(var inlines) = content.first, case .text(let text) = inlines.first {
            inlines[0] = .text(String(text.dropFirst(3).drop(while: { $0 == " " || $0 == "\t" })))
            content[0] = .paragraph(inlines)
            return ChatListItem(checked: checked, blocks: content)
        }
        return ChatListItem(checked: nil, blocks: content)
    }

    private static func inlines(_ parent: Node) -> [ChatInline] {
        children(parent).flatMap { node -> [ChatInline] in
            switch kind(node) {
            case "text": return [.text(string(cmark_node_get_literal(node)))]
            case "code": return [.code(string(cmark_node_get_literal(node)))]
            case "emph": return [.emphasis(inlines(node))]
            case "strong": return [.strong(inlines(node))]
            case "strikethrough": return [.strikethrough(inlines(node))]
            case "link": return [.link(destination: string(cmark_node_get_url(node)), children: inlines(node))]
            case "image": return [.image(source: string(cmark_node_get_url(node)), alt: plainText(node))]
            case "softbreak": return [.text(" ")]
            case "linebreak": return [.text("\n")]
            case "html_inline":
                let literal = string(cmark_node_get_literal(node))
                return [.text(Self.isBreakTag(literal) ? "\n" : literal)]
            default: return inlines(node)
            }
        }
    }

    private static func plainText(_ node: Node) -> String {
        if let literal = cmark_node_get_literal(node) { return string(literal) }
        return children(node).map { plainText($0) }.joined()
    }
}

/// Per-reply state. No partial snapshots are published to the shared final-document cache.
public struct ChatDocumentStream: Sendable {
    private var previous = ""
    private var document: ChatDocument?
    private var offset = 0
    private var closed = 0
    private(set) var reusedBlockCount = 0

    public init() {}

    public mutating func update(_ source: String) -> ChatDocument {
        if let document, source.utf8.elementsEqual(previous.utf8) {
            reusedBlockCount = document.blocks.count
            return document
        }
        // Reference definitions can resolve links anywhere in the document. A BOM
        // at a new fragment's start would also have different meaning for cmark.
        let independent = !source.contains("]:") && !source.contains("\u{FEFF}")
        let append = independent && offset > 0 && source.utf8.starts(with: previous.utf8)
        let start = append ? offset : 0
        let count = append ? closed : 0
        let tail = start == 0 ? source : String(decoding: source.utf8.dropFirst(start), as: UTF8.self)
        var nextOffset = start
        var nextClosed = count
        let parsed = ChatDocument(tail) { bytes, blocks in
            nextOffset += bytes
            nextClosed += blocks
        }
        let result: ChatDocument
        if parsed.staticHTML != nil {
            // The sanitized document (including chart fences) owns the whole message.
            result = start == 0 ? parsed : ChatDocument(source)
            nextOffset = 0
            nextClosed = 0
            reusedBlockCount = 0
        } else if count > 0, let document {
            result = ChatDocument(blocks: Array(document.blocks.prefix(count)) + parsed.blocks)
            reusedBlockCount = count
        } else {
            result = parsed
            reusedBlockCount = 0
        }
        previous = source
        document = result
        offset = independent ? nextOffset : 0
        closed = independent ? nextClosed : 0
        return result
    }
}
