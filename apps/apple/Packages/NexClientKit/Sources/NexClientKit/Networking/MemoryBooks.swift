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

public struct LibraryChapterSummary: Decodable, Sendable, Identifiable {
    public let id, title, revision: String
    public let updatedAt: Double
    public let contributors: [String]
    public var saved, unread: Bool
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
}
