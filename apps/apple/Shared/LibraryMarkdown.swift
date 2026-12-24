import Foundation
import NexClientKit

/// The URL contains only a local array index. Neither labels nor targets in
/// user-provided Markdown can turn into an external URL or a file action.
struct LibraryPageLinks {
    struct Page {
        let index: Int
        let title: String
    }
    private var ids: [String: Page] = [:]
    private var slugs: [String: Page] = [:]
    private var titles: [String: Page] = [:]
    private var ambiguous = Set<String>()

    init() {}

    init(_ book: LibraryBook) {
        guard book.wikiBook == true else { return }
        for (index, chapter) in book.chapters.enumerated() {
            register(index, chapter.documentId, chapter.pageSlug, chapter.title)
        }
    }

    init(_ book: LibraryBookSummary?) {
        guard let book, book.wikiBook == true else { return }
        for (index, chapter) in book.chapters.enumerated() {
            register(index, chapter.documentId, chapter.pageSlug, chapter.title)
        }
    }

    private mutating func register(_ index: Int, _ id: String?, _ slug: String?, _ title: String) {
        guard let id else { return }
        let page = Page(index: index, title: title)
        ids[id] = page
        if let slug { slugs[slug.lowercased()] = page }
        let key = title.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if titles.updateValue(page, forKey: key) != nil { ambiguous.insert(key) }
    }

    func documentID(at index: Int) -> String? { ids.first { $0.value.index == index }?.key }

    func resolve(_ target: String) -> Page? {
        let key = target.lowercased()
        return ids[target] ?? slugs[key] ?? (ambiguous.contains(key) ? nil : titles[key])
    }

    static func markup(_ chapter: LibraryChapterSummary) -> String {
        let title = chapter.title.trimmingCharacters(in: .whitespacesAndNewlines)
        let hasSpecial = title.contains { $0 == "|" || $0 == "[" || $0 == "]" || $0.isNewline }
        if let slug = chapter.pageSlug, !slug.isEmpty {
            let safeSlug = slug
                .replacingOccurrences(of: #"[\[\]|\r\n]"#, with: "", options: .regularExpression)
                .trimmingCharacters(in: .whitespacesAndNewlines)
            if !safeSlug.isEmpty {
                if hasSpecial || title.isEmpty { return "[[\(safeSlug)]]" }
                return safeSlug == slugify(title) ? "[[\(title)]]" : "[[\(safeSlug)|\(title)]]"
            }
        }
        if hasSpecial, let id = chapter.documentId, !id.isEmpty,
           !id.contains(where: { $0 == "|" || $0 == "[" || $0 == "]" || $0.isNewline }) {
            return "[[\(id)]]"
        }
        let safeTitle = title
            .replacingOccurrences(of: #"[\r\n]+"#, with: " ", options: .regularExpression)
            .replacingOccurrences(of: #"[\[\]|]"#, with: "", options: .regularExpression)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        return "[[\(safeTitle)]]"
    }

    // wiki-kb.ts uses NFKC followed by JS slice(0, 64) (UTF-16).
    private static func slugify(_ title: String) -> String {
        let value = title.precomposedStringWithCompatibilityMapping.lowercased()
            .replacingOccurrences(of: #"[^\p{L}\p{N}_]+"#, with: "-", options: .regularExpression)
            .trimmingCharacters(in: CharacterSet(charactersIn: "-"))
        return String(decoding: value.utf16.prefix(64), as: UTF16.self)
    }
}

enum LibraryMarkdown {
    static func overview(_ raw: String, title: String) -> String {
        let firstLine = raw.prefix { !$0.isNewline }
        guard let match = firstLine.wholeMatch(of: /#[ \t]+(.+)/),
              match.1.trimmingCharacters(in: .whitespacesAndNewlines) == title else { return raw }
        var rest = raw[firstLine.endIndex...]
        if let first = rest.first, first.isNewline {
            rest = rest.dropFirst()
        }
        while !rest.isEmpty {
            let line = rest.prefix { !$0.isNewline }
            guard line.allSatisfy({ $0 == " " || $0 == "\t" }) else { break }
            if line.endIndex == rest.endIndex { return "" }
            rest = rest[rest.index(after: line.endIndex)...]
        }
        return String(rest)
    }

    /// A labelled link can make Core's wire-format table end prematurely.
    /// Repair the display only, retaining server anchors for navigation, citations and read receipts.
    static func readingBlocks(_ chapter: LibraryChapter, bookTitle: String) -> [LibraryBlock] {
        guard let raw = chapter.rawContent else { return chapter.blocks }
        let body = chapter.isIndex == true ? overview(raw, title: bookTitle) : raw
        guard body != raw || raw.contains(/\[\[[^\]\n]*\|/) else { return chapter.blocks }
        var cursor = body != raw && chapter.blocks.first?.kind == .heading ? 1 : 0
        return blocks(body).map { block in
            let originals = chapter.blocks
            if cursor < originals.count {
                if originals[cursor].kind != block.kind || originals[cursor].text != block.text,
                   let match = originals[cursor...].firstIndex(where: { $0.kind == block.kind && $0.text == block.text }) {
                    cursor = match
                }
            }
            let original = originals.indices.contains(cursor) ? originals[cursor] : nil
            cursor += 1
            return LibraryBlock(id: original?.id ?? block.id, text: block.text, kind: block.kind,
                                rows: block.rows, sourceIds: original?.sourceIds ?? [])
        }
    }

    private static func tableCells(_ line: String) -> [String] {
        var row = line.trimmingCharacters(in: .whitespaces)
        if row.first == "|" { row.removeFirst() }
        if row.last == "|" { row.removeLast() }
        var start = row.startIndex
        var values = [String]()
        for token in row.matches(of: /\[\[[^\[\]]+\]\]|`[^`]*`|\|/) where token.output == "|" {
            values.append(row[start..<token.range.lowerBound].trimmingCharacters(in: .whitespaces))
            start = token.range.upperBound
        }
        values.append(row[start...].trimmingCharacters(in: .whitespaces))
        return values
    }

    /// Local counterpart of documentBlocks. No server IDs or citations are
    /// synthesized for unsaved text.
    static func blocks(_ content: String) -> [LibraryBlock] {
        let lines = content.replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n").components(separatedBy: "\n")
        let bullet = /^\s*[-*+]\s+/
        let ordered = /^\s*[0-9]+[.)、]\s+/
        let fence = /^\s*(`{3,}|~{3,})/
        let heading = /^#{1,6}\s+/
        let callout = /^\[!(?:NOTE|IMPORTANT|TIP)\]\s*/.ignoresCase()
        func trim(_ text: String) -> String { text.trimmingCharacters(in: .whitespacesAndNewlines) }
        func table(_ i: Int) -> Bool {
            i + 1 < lines.count && lines[i].contains("|") && lines[i + 1].contains("|")
                && tableCells(lines[i + 1]).allSatisfy { $0.wholeMatch(of: /:?-{3,}:?/) != nil }
        }
        var result = [LibraryBlock]()
        func add(_ kind: LibraryBlock.Kind, _ text: String, _ rows: [[String]]? = nil) {
            guard !trim(text).isEmpty || rows?.isEmpty == false else { return }
            result.append(LibraryBlock(id: String(result.count), text: text, kind: kind, rows: rows))
        }
        var i = 0
        while i < lines.count {
            let line = lines[i]
            if trim(line).isEmpty { i += 1; continue }
            if let match = line.firstMatch(of: fence) {
                let marker = String(match.1)
                let language = trim(String(line[match.range.upperBound...])).lowercased()
                i += 1
                let start = i
                while i < lines.count && !trim(lines[i]).hasPrefix(marker) { i += 1 }
                add(language == "template" || language == "模板" ? .template : .code, lines[start..<i].joined(separator: "\n"))
                i += 1
            } else if let match = line.firstMatch(of: heading) {
                add(.heading, trim(String(line[match.range.upperBound...])))
                i += 1
            } else if table(i) {
                var rows = [tableCells(line)]
                i += 2
                while i < lines.count && lines[i].contains("|") {
                    let row = tableCells(lines[i])
                    guard row.count == rows[0].count else { break }
                    rows.append(row)
                    i += 1
                }
                add(.table, "", rows)
            } else if line.contains(bullet) || line.contains(ordered) {
                let unordered = line.contains(bullet)
                let pattern = unordered ? bullet : ordered
                var items = [String]()
                while i < lines.count, let match = lines[i].firstMatch(of: pattern) {
                    items.append(String(lines[i][match.range.upperBound...]))
                    i += 1
                }
                let checks = items.allSatisfy { $0.contains(/^\[ \]\s+/) }
                add(checks ? .checklist : (unordered ? .list : .ordered), "",
                    items.map { [checks ? trim(String($0.dropFirst(3))) : $0] })
            } else if line.hasPrefix(">") {
                var entries = [String]()
                while i < lines.count && lines[i].hasPrefix(">") {
                    entries.append(lines[i].replacing(/^>\s?/, with: ""))
                    i += 1
                }
                let value = entries.joined(separator: "\n")
                add(value.contains(callout) ? .callout : .quote, value.replacing(callout, with: ""))
            } else {
                let start = i
                i += 1
                while i < lines.count {
                    let next = lines[i]
                    if trim(next).isEmpty || next.hasPrefix(">") || next.contains(heading) || next.contains(fence)
                        || next.contains(bullet) || next.contains(ordered) || table(i) { break }
                    i += 1
                }
                add(.paragraph, trim(lines[start..<i].joined(separator: "\n")))
            }
        }
        if !result.isEmpty && result.allSatisfy({ $0.kind == .heading }) {
            return [LibraryBlock(id: "0", text: content, kind: .paragraph)]
        }
        return result
    }
}
