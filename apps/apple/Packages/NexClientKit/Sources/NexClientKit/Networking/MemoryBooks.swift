import Foundation

// Mirrors shared/memory-library.ts. Only opaque reading coordinates and preferences
// are writable; books, excerpts and search results are never persisted.
public struct LibraryPosition: Decodable, Sendable, Equatable {
    public let chapterId, blockId: String
    public let offset: Double

    public init(chapterId: String, blockId: String, offset: Double) {
        self.chapterId = chapterId; self.blockId = blockId; self.offset = offset
    }
}

public struct LibraryWikiLink: Decodable, Sendable, Equatable {
    public let bookId, bookSlug, chapterId, pageSlug, title, linkText: String
}

public struct LibraryChapterSummary: Decodable, Sendable, Identifiable {
    public let id, title, revision: String
    public let updatedAt: Double
    public let contributors: [String]
    public var saved, unread: Bool
    public let documentId, pageSlug, summary: String?
    public let version: Int?
    public let isIndex: Bool?
}

public enum LibraryCover: String, Decodable, Sendable {
    case me, nex, invest, work, tech, travel, read, notes
}

public struct LibraryBookSummary: Decodable, Sendable, Identifiable {
    public let id, title, revision: String
    public let cover: LibraryCover
    public let scope: MemoryLibrary.Scope
    public let updatedAt: Double
    public var chapters: [LibraryChapterSummary]
    public var position: LibraryPosition?
    public let bookSlug: String?
    public let wikiBook, editable: Bool?
}

public struct MemoryShelf: Decodable, Sendable {
    public let enabled: Bool
    public var composeEnabled: Bool
    public let revision: String
    public let pendingCount: Int
    public let needsBaseline: Bool?
    public var books: [LibraryBookSummary]
}

public struct LibraryBlock: Decodable, Sendable, Identifiable {
    public enum Kind: String, Decodable, Sendable {
        case heading, paragraph, quote, code, list, ordered, table, callout, template, checklist
    }
    public let id, text: String
    public let kind: Kind
    public let rows: [[String]]?
    public let sourceIds: [String]
}

public struct LibraryChapter: Decodable, Sendable, Identifiable {
    public let id, title, revision: String
    public let updatedAt: Double
    public let contributors: [String]
    public let saved, unread: Bool
    public let blocks: [LibraryBlock]
    public let changedBlockIds: [String]
    public let documentId, pageSlug, summary, rawContent: String?
    public let version: Int?
    public let isIndex: Bool?
    public let outLinks, backLinks: [LibraryWikiLink]?
}

public struct LibraryBook: Decodable, Sendable, Identifiable {
    public struct Related: Decodable, Sendable {
        public let bookId, chapterId, title: String
    }
    public let id, title, revision: String
    public let cover: LibraryCover
    public let scope: MemoryLibrary.Scope
    public let updatedAt: Double
    public let chapters: [LibraryChapter]
    public let position: LibraryPosition?
    public let memoryCount, documentCount: Int
    public let sourceIds: [String]
    public let related: [Related]
    public let bookSlug: String?
    public let wikiBook, editable: Bool?
}

public struct LibrarySource: Decodable, Sendable, Identifiable {
    public let id, chapterId, title, content: String
    public let origin: MemoryLibrary.Origin
    public let contributor, quote: String?
    public let updatedAt: Double
}

public struct LibrarySearchHit: Decodable, Sendable {
    public let title, snippet: String
    public let bookId, chapterId, blockId, sourceId, itemId: String?
}

public struct LibraryReadingUpdate: Encodable, Sendable, Equatable {
    public struct Anchor: Encodable, Sendable, Equatable {
        public let blockId: String
        public let offset: Double
        public init(blockId: String, offset: Double) {
            self.blockId = blockId; self.offset = min(1, max(0, offset))
        }
    }
    public let bookId, chapterId, revision: String
    public let saved, seen: Bool?
    public let position: Anchor?

    public init(bookId: String, chapter: LibraryChapter, saved: Bool? = nil, seen: Bool? = nil, position: Anchor? = nil) {
        self.bookId = bookId; chapterId = chapter.id; revision = chapter.revision
        self.saved = saved; self.seen = seen; self.position = position
    }
}

extension CoreClient {
    public func memoryShelf() async throws -> MemoryShelf {
        try await get("/api/memory/library/shelf")
    }
    public func memoryBook(id: String) async throws -> LibraryBook {
        try await get("/api/memory/library/book", query: [("bookId", id)])
    }
    public func searchLibrary(query: String) async throws -> [LibrarySearchHit] {
        struct Result: Decodable, Sendable { let hits: [LibrarySearchHit] }
        let result: Result = try await post("/api/memory/library/search", body: ["query": query])
        return result.hits
    }
    public func librarySources(bookID: String, revision: String) async throws -> [LibrarySource] {
        struct Result: Decodable, Sendable { let sources: [LibrarySource] }
        let result: Result = try await post("/api/memory/library/sources", body: ["bookId": bookID, "revision": revision])
        return result.sources
    }
    private struct LibraryReceipt: Decodable, Sendable { let ok: Bool }
    public func initializeLibraryReading(revision: String) async throws {
        try await post("/api/memory/library/reading-state", body: ["initialize": revision])
    }
    public func updateLibraryReading(_ update: LibraryReadingUpdate) async throws {
        let receipt: LibraryReceipt = try await post("/api/memory/library/reading-state", body: update)
        guard receipt.ok else { throw CoreError(kind: .decoding, message: "阅读状态未保存") }
    }
    public func setLibraryComposition(enabled: Bool) async throws {
        let receipt: LibraryReceipt = try await post("/api/memory/library/options", body: ["composeEnabled": enabled])
        guard receipt.ok else { throw CoreError(kind: .decoding, message: "整理设置未保存") }
    }
    public struct LibraryCreateBookResult: Decodable, Sendable {
        public let ok: Bool
        public let bookId, slug: String
        public let warnings: [String]
    }
    public struct LibraryCreatePageResult: Decodable, Sendable {
        public let ok: Bool
        public let bookId, documentId, pageSlug: String
        public let chapterId: String?
        public let version: Int
        public let warnings: [String]
    }
    public struct LibraryUpdatePageResult: Decodable, Sendable {
        public let ok: Bool
        public let documentId: String
        public let version: Int
        public let warnings: [String]
    }
    public struct LibraryDeleteResult: Decodable, Sendable {
        public let ok: Bool
        public let kind: String
        public let count: Int
        public let bookDeleted: Bool
    }
    public func createLibraryBook(title: String, description: String? = nil, indexContent: String? = nil) async throws -> LibraryCreateBookResult {
        var payload: [String: String] = ["title": title]
        if let description, !description.isEmpty { payload["description"] = description }
        if let indexContent, !indexContent.isEmpty { payload["indexContent"] = indexContent }
        return try await post("/api/memory/library/create-book", body: payload)
    }
    public func createLibraryPage(book: String, targetKind: String? = nil, title: String, slug: String? = nil, summary: String? = nil, content: String) async throws -> LibraryCreatePageResult {
        var payload: [String: String] = ["book": book, "title": title, "content": content]
        if let targetKind, !targetKind.isEmpty { payload["targetKind"] = targetKind }
        if let slug, !slug.isEmpty { payload["slug"] = slug }
        if let summary, !summary.isEmpty { payload["summary"] = summary }
        return try await post("/api/memory/library/create-page", body: payload)
    }
    public func updateLibraryPage(book: String, targetKind: String? = nil, page: String? = nil, title: String, summary: String? = nil, content: String, expectedVersion: Int? = nil) async throws -> LibraryUpdatePageResult {
        struct Body: Encodable, Sendable {
            let book: String
            let targetKind, page, title, summary, content: String?
            let expectedVersion: Int?
        }
        return try await post("/api/memory/library/update-page", body: Body(book: book, targetKind: targetKind, page: page, title: title, summary: summary, content: content, expectedVersion: expectedVersion))
    }
    public func deleteLibraryTarget(book: String, targetKind: String? = nil, page: String? = nil, expectedVersion: Int? = nil) async throws -> LibraryDeleteResult {
        struct Body: Encodable, Sendable {
            let book: String
            let targetKind, page: String?
            let expectedVersion: Int?
        }
        let result: LibraryDeleteResult = try await post("/api/memory/library/delete", body: Body(book: book, targetKind: targetKind, page: page, expectedVersion: expectedVersion))
        guard result.ok else { throw CoreError(kind: .decoding, message: "知识库删除失败") }
        return result
    }
}
