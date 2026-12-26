import SwiftUI
import NexClientKit

struct LibraryDocuments: View {
    let model: LibraryModel
    let books: [LibraryBookSummary]
    let compact: Bool

    var body: some View {
        let multi = books.filter { $0.chapters.count >= 2 }
        let single = books.filter { $0.chapters.count == 1 }
        LazyVStack(alignment: .leading, spacing: 0) {
            if books.isEmpty { MemoryEmpty(title: "还没有资料") { model.beginEditing() } }
            if !multi.isEmpty {
                LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 10, alignment: .top),
                                         count: compact ? 2 : 4), spacing: 14) {
                    ForEach(multi) { book in
                        DocumentTile(book: book) { model.navigation.path.append(LibraryRoute(bookID: book.id)) }
                    }
                }.padding(.horizontal, -10).padding(.bottom, 30)
                if !single.isEmpty { Text("单篇").memoryHeading() }
            }
            ForEach(single) { book in
                LibrarySummaryRow(title: book.title, summary: book.preview ?? "", compact: compact,
                                  date: book.updatedAt, restricted: book.scope == .restricted) {
                    model.navigation.path.append(LibraryRoute(bookID: book.id))
                } menu: { EmptyView() }
            }
        }
    }
}

private struct DocumentTile: View {
    let book: LibraryBookSummary
    let open: () -> Void
    @State private var hovered = false

    var body: some View {
        Button(action: open) {
            VStack(spacing: 4) {
                FeltLibraryMark(cover: book.cover, size: 96)
                HStack(spacing: 4) {
                    Text(verbatim: book.title).memoryFont(15.5, .semibold).lineLimit(2)
                        .multilineTextAlignment(.center)
                    if book.scope == .restricted {
                        Image(systemName: "lock.fill").font(.caption).accessibilityLabel("受限")
                    }
                }.padding(.top, 8)
                Text("\(book.chapters.count) 页").memoryFont(12).foregroundStyle(Theme.muted)
            }
            .frame(maxWidth: .infinity).padding(.vertical, 17)
            .background(hovered ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: 20))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain).onHover { hovered = $0 }.help(book.title)
        .accessibilityElement(children: .combine)
    }
}

enum SavedLibraryItem: Identifiable {
    case memory(MemoryEntry)
    case page(LibraryBookSummary, LibraryChapterSummary)

    var id: [String] {
        switch self {
        case .memory(let item): [item.id]
        case .page(let book, let chapter): [book.id, chapter.id]
        }
    }

    var date: Double {
        switch self {
        case .memory(let item): item.updatedAt
        case .page(_, let chapter): chapter.updatedAt
        }
    }
}

struct SavedLibraryList: View {
    let model: LibraryModel
    let items: [SavedLibraryItem]
    let compact: Bool

    var body: some View {
        LazyVStack(alignment: .leading, spacing: 0) {
            if items.isEmpty { MemoryEmpty(title: "还没有收藏") }
            ForEach(items) { item in
                switch item {
                case .memory(let entry):
                    MemoryRow(model: model, entry: entry, compact: compact)
                case .page(let book, let chapter):
                    let title = chapter.isIndex == true ? "总览" : chapter.title
                    let summary = chapter.summary.flatMap { $0.isEmpty ? nil : $0 }
                        ?? (book.chapters.count == 1 ? (book.preview ?? "") : "")
                    LibrarySummaryRow(title: title, summary: summary,
                                      compact: compact, label: book.title, date: chapter.updatedAt,
                                      restricted: book.scope == .restricted) {
                        model.navigation.path.append(LibraryRoute(bookID: book.id, chapterID: chapter.id))
                    } menu: { EmptyView() }
                }
            }
        }
    }
}

struct MemoryMatches {
    var memories: [(entry: MemoryEntry, snippet: String)] = []
    var documents: [(book: LibraryBookSummary, hit: LibrarySearchHit)] = []
    var count: Int { memories.count + documents.count }

    init(hits: [LibrarySearchHit], entries: [MemoryEntry], books: [LibraryBookSummary]) {
        guard !hits.isEmpty else { return }
        let byID = Dictionary(entries.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
        let booksByID = Dictionary(books.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
        var seen = Set<String>()
        for hit in hits {
            if let id = hit.memoryId {
                if let entry = byID[id], seen.insert(id).inserted { memories.append((entry, hit.snippet)) }
            } else {
                let resolved: LibraryBookSummary?
                if let bookId = hit.bookId {
                    resolved = booksByID[bookId]
                } else {
                    resolved = books.first { book in
                        book.chapters.contains { chapter in
                            (hit.chapterId != nil && chapter.id == hit.chapterId)
                                || (chapter.documentId.map { hit.itemId == "document:\($0)" } ?? false)
                        }
                    }
                }
                if let book = resolved {
                    documents.append((book, hit))
                }
            }
        }
    }
}

struct MemorySearchResults: View {
    let model: LibraryModel
    let matches: MemoryMatches
    let term: String
    let compact: Bool

    var body: some View {
        LazyVStack(alignment: .leading, spacing: 0) {
            if matches.count == 0 { MemoryEmpty(title: "没有找到") }
            if !matches.memories.isEmpty {
                Text("记忆").memoryHeading()
                ForEach(matches.memories, id: \.entry.id) { item in
                    MemoryRow(model: model, entry: item.entry, compact: compact, snippet: item.snippet, query: term)
                }
            }
            if !matches.documents.isEmpty {
                Text("资料").memoryHeading().padding(.top, matches.memories.isEmpty ? 0 : 26)
                ForEach(matches.documents.indices, id: \.self) { index in
                    document(matches.documents[index])
                }
            }
        }
    }

    private func document(_ match: (book: LibraryBookSummary, hit: LibrarySearchHit)) -> some View {
        let (book, hit) = match
        let label = hit.title.contains(book.title) ? nil : book.title
        let chapterID = hit.chapterId ?? book.chapters.first(where: { chapter in
            chapter.documentId.map { hit.itemId == "document:\($0)" } ?? false
        })?.id
        return LibrarySummaryRow(title: hit.title, summary: hit.snippet, compact: compact,
                                 label: label, date: book.updatedAt,
                                 restricted: book.scope == .restricted, query: term) {
            model.navigation.path.append(LibraryRoute(bookID: book.id, chapterID: chapterID, blockID: hit.blockId,
                                                      sourceID: hit.sourceId, fromSearch: true))
        } menu: { EmptyView() }
    }
}
