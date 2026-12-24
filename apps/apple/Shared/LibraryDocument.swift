import SwiftUI
import NexClientKit
#if os(macOS)
import AppKit
#else
import UIKit
#endif

/// Durable navigation uses Core's identifiers. Row numbers are only for layout of a
/// single, immutable edition; they never cross the API or a reload boundary.
enum LibraryLocation: Hashable {
    case title, chapter(String), block(String, String), chapterLinks(String), related
}

struct LibraryBookmark {
    let location: LibraryLocation
    var offset: Double = 0
}

@MainActor final class LibraryRoute {
    let id = UUID()
    let bookID: String
    let chapterID, blockID: String?
    let sourceID: String?
    var openedSource = false
    let preferChange, fromSearch: Bool
    var resume: LibraryBookmark?
    var focus = false
    var outline = true
    /// A page editor or sharing sheet is open over the book.
    var editing = false

    init(bookID: String, chapterID: String? = nil, blockID: String? = nil, sourceID: String? = nil,
         preferChange: Bool = false, fromSearch: Bool = false) {
        self.bookID = bookID; self.chapterID = chapterID; self.blockID = blockID; self.sourceID = sourceID
        self.preferChange = preferChange; self.fromSearch = fromSearch
    }
}

struct LibraryMatch: Equatable {
    let line, row, column: Int
    let range: Range<Int>
    let textLength: Int
}

/// Only locally resolved page indices and numbered citations become links.
struct LibraryInline {
    let plain: String
    let styled: AttributedString

    init(_ raw: String, verbatim: Bool = false, links: LibraryPageLinks = .init()) {
        guard !verbatim, raw.contains("**") || raw.contains("`") || raw.contains("[[") else {
            plain = raw; styled = AttributedString(raw); return
        }
        var result = AttributedString()
        var start = raw.startIndex
        for match in raw.matches(of: /\*\*(.+?)\*\*|`([^`\n]+)`|\[\[([^\[\]\r\n]+)\]\]/) {
            result.append(AttributedString(String(raw[start..<match.range.lowerBound])))
            if let strong = match.output.1 {
                var fragment = LibraryInline(String(strong), links: links).styled
                fragment.inlinePresentationIntent = .stronglyEmphasized
                result.append(fragment)
            } else if let code = match.output.2 {
                var fragment = AttributedString(String(code))
                fragment.inlinePresentationIntent = .code
                fragment.backgroundColor = Theme.wash
                fragment.foregroundColor = Theme.dynamic(light: 0xB3403B, dark: 0xFFAEA2)
                result.append(fragment)
            } else if let wiki = match.output.3 {
                let pieces = wiki.split(separator: "|", maxSplits: 1, omittingEmptySubsequences: false)
                let target = pieces[0].trimmingCharacters(in: .whitespaces)
                let label = pieces.count == 2 ? pieces[1].trimmingCharacters(in: .whitespaces) : ""
                let page = links.resolve(target)
                var fragment = AttributedString(label.isEmpty ? (page?.title ?? target) : label)
                if let page {
                    fragment.link = URL(string: "nxb-page://chapter/\(page.index)")
                    fragment.foregroundColor = Theme.brandInk
                    fragment.underlineStyle = .single
                }
                result.append(fragment)
            }
            start = match.range.upperBound
        }
        result.append(AttributedString(String(raw[start...])))
        styled = result; plain = String(result.characters)
    }

    func occurrences(_ term: String) -> [Range<Int>] {
        guard !term.isEmpty else { return [] }
        var result: [Range<Int>] = []
        var start = plain.startIndex, base = 0
        while start < plain.endIndex, let hit = plain.range(of: term, options: [.caseInsensitive, .diacriticInsensitive], range: start..<plain.endIndex), !hit.isEmpty {
            let lower = base + plain.distance(from: start, to: hit.lowerBound)
            base = lower + plain.distance(from: hit.lowerBound, to: hit.upperBound)
            result.append(lower..<base)
            start = hit.upperBound
        }
        return result
    }

    func text(size: CGFloat, highlight: Range<Int>? = nil, citations: [Int] = []) -> Text {
        var body = styled
        if let highlight, highlight.upperBound <= body.characters.count {
            let start = body.characters.index(body.startIndex, offsetBy: highlight.lowerBound)
            let end = body.characters.index(start, offsetBy: highlight.count)
            body[start..<end].backgroundColor = Theme.dynamic(light: 0xFFE591, dark: 0x7A531B)
        }
        let prose = Text(body)
        guard !citations.isEmpty else { return prose }
        var notes = AttributedString()
        for number in citations {
            var marker = AttributedString("\u{2009}[\(number)]")
            marker.link = URL(string: "nxb-citation://source/\(number)")
            marker.foregroundColor = Theme.brandInk
            notes.append(marker)
        }
        return prose + Text(notes).font(Theme.font(max(11, size * 0.73), weight: .medium)).baselineOffset(size * 0.33)
    }
}

struct LibraryLine: Identifiable {
    let id: Int
    let location: LibraryLocation
    let chapter: Int?
    let kind: LibraryBlock.Kind?
    let content: LibraryInline
    let cells: [[LibraryInline]]
    let citations: [Int]
    let changed: Bool
    let heading: Bool
    let emptyOverview: Bool

    init(_ id: Int, _ location: LibraryLocation, chapter: Int? = nil, title: String, block: LibraryBlock? = nil,
         citations: [Int] = [], changed: Bool = false, links: LibraryPageLinks = .init(), emptyOverview: Bool = false) {
        self.id = id; self.location = location; self.chapter = chapter; kind = block?.kind
        self.emptyOverview = emptyOverview
        self.citations = citations; self.changed = changed
        let isLinks: Bool = { if case .chapterLinks = location { return true }; return false }()
        heading = !isLinks && (block == nil || block?.kind == .heading)
        content = LibraryInline(title, verbatim: block == nil || block?.kind == .code || block?.kind == .template, links: links)
        cells = (block?.rows ?? []).map { row in row.map { LibraryInline($0, links: links) } }
    }

    func matches(_ term: String) -> [LibraryMatch] {
        func hits(_ text: LibraryInline, row: Int = -1, col: Int = -1) -> [LibraryMatch] {
            let ranges = text.occurrences(term)
            guard !ranges.isEmpty else { return [] }
            let length = text.plain.count
            return ranges.map { LibraryMatch(line: id, row: row, column: col, range: $0, textLength: length) }
        }
        if cells.isEmpty { return hits(content) }
        return cells.indices.flatMap { row in
            cells[row].indices.flatMap { col in hits(cells[row][col], row: row, col: col) }
        }
    }
}

struct LibraryDocument {
    let book: LibraryBook
    let lines: [LibraryLine]
    let headings: [LibraryLine]
    let changes: [Int]

    init(_ book: LibraryBook) {
        self.book = book
        let numbers = Dictionary(book.sourceIds.enumerated().map { ($0.element, $0.offset + 1) }, uniquingKeysWith: min)
        let links = LibraryPageLinks(book)
        var rows = [LibraryLine(0, .title, title: book.title)]
        for (index, chapter) in book.chapters.enumerated() {
            let overview = book.wikiBook == true && chapter.isIndex == true
            let name = overview ? "总览" : chapter.title
            let blocks = book.wikiBook == true ? LibraryMarkdown.readingBlocks(chapter, bookTitle: book.title) : chapter.blocks
            let changed = Set(chapter.changedBlockIds)
            let changedHeading = chapter.unread && !changed.isEmpty && !blocks.contains { changed.contains($0.id) }
            let label = book.chapters.count > 1 ? "\(index + 1). \(name)" : name
            rows.append(LibraryLine(rows.count, .chapter(chapter.id), chapter: index, title: label,
                                    changed: changedHeading, emptyOverview: overview && blocks.isEmpty))
            var section = 0
            for block in blocks {
                if block.kind == .heading { section += 1 }
                let title = (book.chapters.count > 1 && block.kind == .heading ? "\(index + 1).\(section) " : "") + block.text
                let citations = block.sourceIds.compactMap { numbers[$0] }
                rows.append(LibraryLine(rows.count, .block(chapter.id, block.id), chapter: index, title: title, block: block,
                                        citations: citations, changed: chapter.unread && changed.contains(block.id), links: links))
            }
            if chapter.backLinks?.isEmpty == false {
                rows.append(LibraryLine(rows.count, .chapterLinks(chapter.id), chapter: index, title: ""))
            }
        }
        if !book.related.isEmpty { rows.append(LibraryLine(rows.count, .related, title: "相关文档")) }
        lines = rows
        headings = rows.filter { $0.heading && $0.id != 0 }
        changes = rows.filter(\.changed).map(\.id)
    }

    @MainActor func entry(for route: LibraryRoute) -> LibraryBookmark {
        if let resume = route.resume { return resume }
        if let block = route.blockID, let line = lines.first(where: { line in
            guard case .block(let chapter, let id) = line.location else { return false }
            return id == block && (route.chapterID == nil || route.chapterID == chapter)
        }) { return LibraryBookmark(location: line.location) }
        if let source = route.sourceID, let number = book.sourceIds.firstIndex(of: source),
           let line = lines.first(where: { line in
               guard line.citations.contains(number + 1) else { return false }
               if let id = route.chapterID, let index = line.chapter { return book.chapters[index].id == id }
               return true
           }) {
            return LibraryBookmark(location: line.location)
        }
        if let id = route.chapterID {
            if route.preferChange, let line = lines.first(where: { line in
                guard let index = line.chapter else { return false }
                return line.changed && book.chapters[index].id == id
            }) { return LibraryBookmark(location: line.location) }
            return LibraryBookmark(location: .chapter(id))
        }
        if route.fromSearch { return LibraryBookmark(location: .title) }
        if let position = book.position {
            return LibraryBookmark(location: .block(position.chapterId, position.blockId), offset: position.offset)
        }
        return LibraryBookmark(location: .title)
    }

    func resolve(_ bookmark: LibraryBookmark) -> (index: Int, offset: CGFloat) {
        if let line = lines.first(where: { $0.location == bookmark.location }) {
            return (line.id, CGFloat(min(1, max(0, bookmark.offset))))
        }
        if case .block(let chapter, _) = bookmark.location,
           let line = lines.first(where: { $0.location == .chapter(chapter) }) { return (line.id, 0) }
        return (0, 0)
    }
}

extension LibraryBook {
    var byline: String {
        var sources = [String]()
        if memoryCount > 0 { sources.append("\(memoryCount) 条记忆") }
        if documentCount > 0 { sources.append("\(documentCount) 份文档") }
        return sources.isEmpty ? "来源" : "整理自 " + sources.joined(separator: " · ")
    }
    var accessLabel: String? {
        switch scope {
        case .restricted: "受限"
        case .bot: "助手私有"
        case .workspace: nil
        }
    }
}

/// Each block lays out in the same continuous text column. Horizontal overflow is
/// restricted to a table or a code sample; checkmarks live only in the row view.
struct LibraryLineView: View {
    let line: LibraryLine
    let book: LibraryBook
    let size, width: CGFloat
    let match: LibraryMatch?
    let saved, saving: Bool
    let edit: (() -> Void)?
    let toggleSaved: () -> Void
    let open: (LibraryRoute) -> Void
    @State private var hovering = false
    @FocusState private var starFocused: Bool
    @FocusState private var editFocused: Bool

    private var highlight: Range<Int>? { match?.row == -1 ? match?.range : nil }
    private var headingSize: CGFloat { (width <= 640 ? 23 : 26) * size / 16 }

    var body: some View {
        Group {
            switch line.location {
            case .title: title
            case .chapter:
                VStack(alignment: .leading, spacing: 16) {
                    chapter
                    if line.emptyOverview {
                        Text("还没有内容").font(Theme.font(size)).foregroundStyle(Theme.muted)
                        if let edit { Button("开始写", action: edit).primaryProminentButton() }
                    }
                }
            case .chapterLinks: chapterWikiLinks
            case .related: related
            case .block: LibraryBlockView(line: line, size: size, width: width, match: match)
            }
        }
        .frame(width: width, alignment: .leading)
        .padding(.top, line.id == 0 ? 0 : line.heading ? (line.kind == .heading ? 26 : 35) : 15)
        .fixedSize(horizontal: false, vertical: true)
    }

    private var title: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 8) {
                line.content.text(size: size, highlight: highlight)
                    .font(Theme.font(size * (width <= 640 ? 1.875 : 2.1875), weight: .semibold))
                    .accessibilityAddTraits(.isHeader).textSelection(.enabled)
                editButton
                Spacer(minLength: 0)
            }.contentShape(Rectangle()).onHover { hovering = $0 }
            HStack(spacing: 7) {
                BrandMark(size: 20)
                Text("NexBot").fontWeight(.medium)
                Text("·")
                Text(verbatim: book.byline)
                if let label = book.accessLabel {
                    Image(systemName: "lock").font(.caption)
                    Text(verbatim: label)
                }
            }.font(Theme.font(max(12, size * 0.82))).foregroundStyle(Theme.muted)
        }
    }

    private var showStar: Bool {
        #if os(macOS)
        saved || saving || hovering || starFocused
        #else
        true
        #endif
    }

    @ViewBuilder private var editButton: some View {
        if let edit {
            Button(action: edit) {
                Image(systemName: "pencil").font(.system(size: size)).foregroundStyle(Theme.muted)
                    .frame(width: 38, height: 38).contentShape(Rectangle())
            }
            .buttonStyle(.plain).focused($editFocused).help("编辑").accessibilityLabel("编辑")
            #if os(macOS)
            .opacity(hovering || editFocused ? 1 : 0)
            #endif
        }
    }

    private var chapter: some View {
        HStack(spacing: 8) {
            line.content.text(size: size, highlight: highlight)
                .font(Theme.font(headingSize, weight: .semibold)).accessibilityAddTraits(.isHeader).textSelection(.enabled)
            editButton
            Button(action: toggleSaved) {
                Image(systemName: saved ? "star.fill" : "star").font(.system(size: size))
                    .foregroundStyle(saved ? Theme.approval : Theme.muted)
                    .opacity(showStar ? 1 : 0).frame(width: 38, height: 38).contentShape(Rectangle())
            }
            .buttonStyle(.plain).focused($starFocused).disabled(saving)
            .help(saved ? "取消收藏" : "收藏本章").accessibilityLabel(saved ? "取消收藏" : "收藏本章")
            Spacer(minLength: 0)
        }.contentShape(Rectangle()).onHover { hovering = $0 }
    }

    @ViewBuilder private var chapterWikiLinks: some View {
        if let chapterIdx = line.chapter, book.chapters.indices.contains(chapterIdx) {
            let current = book.chapters[chapterIdx]
            let wikiBack = current.backLinks ?? []
            VStack(alignment: .leading, spacing: 6) {
                Text("被引用").font(Theme.font(max(12, size * 0.82), weight: .semibold)).foregroundStyle(Theme.muted)
                ForEach(wikiBack.indices, id: \.self) { index in
                    let link = wikiBack[index]
                    Button { open(LibraryRoute(bookID: link.bookId, chapterID: link.chapterId)) } label: {
                        Text(verbatim: link.pageSlug == "index" ? "总览" : link.title).font(Theme.font(max(13, size * 0.9)))
                    }.buttonStyle(.plain).foregroundStyle(Theme.brandInk)
                }
            }
            .padding(.top, 8).padding(.bottom, 4)
        }
    }

    private var related: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("相关文档").font(Theme.font(headingSize, weight: .semibold)).accessibilityAddTraits(.isHeader)
            ForEach(book.related.indices, id: \.self) { index in
                let item = book.related[index]
                Button { open(LibraryRoute(bookID: item.bookId, chapterID: item.chapterId)) } label: {
                    Text(verbatim: item.title).multilineTextAlignment(.leading).font(Theme.font(size))
                }.buttonStyle(.plain).foregroundStyle(Theme.brandInk)
            }
        }
    }

}

/// Shared by the reader and the local editor preview.
struct LibraryBlockView: View {
    let line: LibraryLine
    let size, width: CGFloat
    let match: LibraryMatch?
    @State private var checked: Set<Int> = []
    @State private var copied = false
    private var highlight: Range<Int>? { match?.row == -1 ? match?.range : nil }

    private var prose: some View {
        line.content.text(size: size, highlight: highlight, citations: line.citations)
            .font(Theme.font(size)).lineSpacing(size * 0.48).textSelection(.enabled)
    }

    @ViewBuilder var body: some View {
        switch line.kind {
        case .heading:
            line.content.text(size: size, highlight: highlight, citations: line.citations)
                .font(Theme.font(size * 1.25, weight: .semibold)).accessibilityAddTraits(.isHeader).textSelection(.enabled)
        case .quote:
            prose.padding(.leading, 16).foregroundStyle(Theme.muted)
                .overlay(alignment: .leading) { Rectangle().fill(Theme.brandRing).frame(width: 3) }
        case .callout:
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                Image(systemName: "info.circle").foregroundStyle(Theme.brandInk)
                prose
            }
            .padding(14).frame(maxWidth: .infinity, alignment: .leading).background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: 9))
        case .code, .template: sample
        case .table: table
        case .list, .ordered, .checklist: list
        default: prose
        }
    }

    private var sample: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                LibraryInline(line.kind == .code ? "代码" : "模板").text(size: size, citations: line.citations)
                Spacer()
                Button {
                    #if os(macOS)
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(line.content.plain, forType: .string)
                    #else
                    UIPasteboard.general.string = line.content.plain
                    #endif
                    copied = true
                } label: { Label(copied ? "已复制" : "复制", systemImage: copied ? "checkmark" : "doc.on.doc") }
                .buttonStyle(.plain)
                .task(id: copied) {
                    if copied { try? await Task.sleep(for: .seconds(2)); if !Task.isCancelled { copied = false } }
                }
            }.font(.subheadline).foregroundStyle(Theme.muted)
            ScrollView(.horizontal) {
                line.content.text(size: size, highlight: highlight).font(.system(size: size * 0.9, design: .monospaced))
                    .lineSpacing(size * 0.42).fixedSize().textSelection(.enabled).padding(.bottom, 5)
            }
        }.padding(14).background(Theme.wash, in: RoundedRectangle(cornerRadius: 9))
    }

    private func cell(_ row: Int, _ col: Int) -> Text {
        let highlight = match?.row == row && match?.column == col ? match?.range : nil
        let last = row == line.cells.count - 1 && col == line.cells[row].count - 1
        return line.cells[row][col].text(size: size, highlight: highlight, citations: last ? line.citations : [])
    }

    @ViewBuilder private var list: some View {
        if line.cells.isEmpty { prose }
        else {
            VStack(alignment: .leading, spacing: 10) {
                ForEach(line.cells.indices, id: \.self) { row in
                    HStack(alignment: .firstTextBaseline, spacing: 9) {
                        if line.kind == .checklist {
                            Button {
                                if !checked.insert(row).inserted { checked.remove(row) }
                            } label: { Image(systemName: checked.contains(row) ? "checkmark.square.fill" : "square") }
                            .buttonStyle(.plain).foregroundStyle(Theme.brandInk)
                            .accessibilityLabel(checked.contains(row) ? "取消勾选" : "勾选")
                        } else {
                            Text(verbatim: line.kind == .ordered ? "\(row + 1)." : "•")
                                .foregroundStyle(Theme.brandInk).fontWeight(.semibold).monospacedDigit()
                        }
                        if !line.cells[row].isEmpty { cell(row, 0).lineSpacing(size * 0.45).textSelection(.enabled) }
                    }
                }
            }.font(Theme.font(size)).padding(.leading, 4)
        }
    }

    @ViewBuilder private var table: some View {
        let count = line.cells.map(\.count).max() ?? 0
        if count == 0 { prose }
        else {
            let cellWidth = max(size * 5.35, width / CGFloat(count))
            ScrollViewReader { proxy in
                ScrollView(.horizontal) {
                    VStack(spacing: 0) {
                        ForEach(line.cells.indices, id: \.self) { row in
                            if row != 0 { Divider() }
                            HStack(alignment: .top, spacing: 0) {
                                ForEach(0..<count, id: \.self) { col in
                                    Group {
                                        if line.cells[row].indices.contains(col) { cell(row, col) }
                                        else { Text("") }
                                    }
                                    .font(Theme.font(size * 0.93, weight: row == 0 ? .semibold : .regular))
                                    .lineSpacing(size * 0.32).textSelection(.enabled)
                                    .padding(.horizontal, 9).padding(.vertical, 10).frame(width: cellWidth, alignment: .leading)
                                    .id(row * count + col)
                                }
                            }
                            .background(row == 0 ? Theme.wash : Color.clear)
                            .overlay {
                                GeometryReader { frame in
                                    Path { path in
                                        for col in 1..<count {
                                            let x = CGFloat(col) * cellWidth
                                            path.move(to: CGPoint(x: x, y: 0))
                                            path.addLine(to: CGPoint(x: x, y: frame.size.height))
                                        }
                                    }.stroke(Theme.borderStrong, lineWidth: 0.7)
                                }.allowsHitTesting(false)
                            }
                        }
                    }.frame(width: cellWidth * CGFloat(count), alignment: .leading)
                }
                .onChange(of: match) { _, hit in
                    if let hit, hit.row >= 0 { proxy.scrollTo(hit.row * count + hit.column, anchor: .center) }
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: 8))
            .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Theme.borderStrong))
        }
    }
}
