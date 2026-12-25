import Foundation

// Mirrors shared/memory-library.ts. Books, excerpts and search results are never persisted.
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

    public init(from decoder: Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .notes
    }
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
    public let kind, preview: String?
}

public struct MemoryShelf: Decodable, Sendable {
    public let enabled: Bool
    public var composeEnabled: Bool
    public let revision: String
    public let pendingCount: Int
    public let needsBaseline: Bool?
    public let remindersAvailable: Bool?
    public var books: [LibraryBookSummary]
}

public struct LibraryBlock: Decodable, Sendable, Identifiable {
    public enum Kind: String, Decodable, Sendable {
        case heading, paragraph, quote, code, list, ordered, table, callout, template, checklist

        public init(from decoder: Decoder) throws {
            self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .paragraph
        }
    }
    public let id, text: String
    public let kind: Kind
    public let rows: [[String]]?
    public let sourceIds: [String]

    public init(id: String, text: String, kind: Kind, rows: [[String]]? = nil, sourceIds: [String] = []) {
        self.id = id; self.text = text; self.kind = kind
        self.rows = rows; self.sourceIds = sourceIds
    }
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
    public let kind, preview: String?
}

/// Document visibility tier: L1 everyone (incl. group chats), L2 internal (incl. group chats), L3 owner-only.
public enum DocumentAccessLevel: String, Codable, CaseIterable, Sendable, Identifiable {
    case l1 = "L1"
    case l2 = "L2"
    case l3 = "L3"
    public var id: String { rawValue }
    public var label: String {
        switch self {
        case .l1: return "L1 公开"
        case .l2: return "L2 内部"
        case .l3: return "L3 仅自己"
        }
    }
    public var detail: String {
        switch self {
        case .l1: return "对所有人开放"
        case .l2: return "对内部与群聊开放"
        case .l3: return "仅对自己开放"
        }
    }
    public var rank: Int {
        switch self {
        case .l1: return 2
        case .l2: return 1
        case .l3: return 0
        }
    }
}

/// Access tier of a memory document.
public struct LibraryShares: Decodable, Sendable {
    public let documentId, title: String
    public let accessLevel: DocumentAccessLevel
    /// What makes the document sensitive; broadening visibility needs an explicit confirmation in NexBot.
    public let sensitiveWords: [String]
}

public struct LibrarySource: Decodable, Sendable, Identifiable {
    public let id, chapterId, title, content: String
    public let origin: MemoryLibrary.Origin
    public let contributor, quote: String?
    public let updatedAt: Double
}

public struct LibrarySearchHit: Decodable, Sendable {
    public let title, snippet: String
    public let bookId, chapterId, blockId, sourceId, itemId, memoryId: String?
}

// Keep open sets as strings. Clients only offer actions they recognize.
public struct MemoryProject: Decodable, Sendable, Identifiable {
    public struct MergedSource: Decodable, Hashable, Sendable, Identifiable {
        public let key, name: String
        public var id: String { key }

        public init(key: String, name: String) {
            self.key = key; self.name = name
        }
    }

    public let key, kind, name: String
    public let cover: LibraryCover
    public let count: Int
    public let merged: [MergedSource]?
    public var id: String { key }

    public init(key: String, kind: String, name: String, cover: LibraryCover, count: Int, merged: [MergedSource]? = nil) {
        self.key = key; self.kind = kind; self.name = name; self.cover = cover; self.count = count; self.merged = merged
    }
}

public struct MemoryEntry: Decodable, Sendable, Identifiable {
    public let id, project, title, conclusion, open: String
    public let updatedAt: Double
    public let saved: Bool
    public let scope: MemoryLibrary.Scope
    public let assistants, can: [String]
}

public struct MemoryFeed: Decodable, Sendable {
    public let enabled: Bool
    public let revision: String
    public let projects: [MemoryProject]
    public let items: [MemoryEntry]

    public init(enabled: Bool, revision: String, projects: [MemoryProject], items: [MemoryEntry]) {
        self.enabled = enabled; self.revision = revision; self.projects = projects; self.items = items
    }
}

public struct MemoryOrigin: Decodable, Sendable {
    public let title: String
    public let at: Double
    public let sessionKey: String?
}

public struct MemoryDetail: Decodable, Sendable {
    public struct Line: Decodable, Sendable {
        public let text, label: String
        public let mine: Bool
    }
    public struct Section: Decodable, Sendable {
        public let title: String
        public let lines: [Line]
    }
    public struct Page: Decodable, Sendable {
        public let bookId, chapterId, documentId: String
    }
    public let entry: MemoryEntry
    public let sections: [Section]
    public let blocks: [LibraryBlock]
    public let origins: [MemoryOrigin]
    public let page: Page?
    public let editableText: String?

    private enum CodingKeys: CodingKey { case sections, blocks, origins, page, editableText }

    public init(from decoder: Decoder) throws {
        entry = try MemoryEntry(from: decoder)
        let values = try decoder.container(keyedBy: CodingKeys.self)
        sections = try values.decode([Section].self, forKey: .sections)
        blocks = try values.decode([LibraryBlock].self, forKey: .blocks)
        origins = try values.decode([MemoryOrigin].self, forKey: .origins)
        page = try values.decodeIfPresent(Page.self, forKey: .page)
        editableText = try values.decodeIfPresent(String.self, forKey: .editableText)
    }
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

public struct CollectedMemories: Decodable, Sendable {
    public struct Item: Decodable, Sendable {
        public let id, title, source: String?
        public let updatedAt: Double?
    }

    public let total: Int?
    public let items: [Item]?
}

public struct KnowledgeReminderBot: Decodable, Sendable, Equatable, Identifiable {
    public let id, name: String

    public init(id: String, name: String) {
        self.id = id; self.name = name
    }
}

public struct KnowledgeReminderInsight: Decodable, Sendable, Equatable {
    public enum Kind: String, Decodable, Sendable, Equatable {
        case connection
        case stale
        case conflict
    }

    public struct Source: Decodable, Sendable, Equatable {
        public let label: String
        public let title: String
        public let updatedAt: Double
        public let excerpt: String

        private enum CodingKeys: String, CodingKey {
            case label, title, updatedAt, excerpt
        }

        public init(
            label: String = "",
            title: String = "",
            updatedAt: Double = 0,
            excerpt: String = ""
        ) {
            self.label = label
            self.title = title
            self.updatedAt = updatedAt
            self.excerpt = excerpt
        }

        public init(from decoder: Decoder) throws {
            let container = try decoder.container(keyedBy: CodingKeys.self)
            label = try container.decodeIfPresent(String.self, forKey: .label) ?? ""
            title = try container.decodeIfPresent(String.self, forKey: .title) ?? ""
            updatedAt = try container.decodeIfPresent(Double.self, forKey: .updatedAt) ?? 0
            excerpt = try container.decodeIfPresent(String.self, forKey: .excerpt) ?? ""
        }
    }

    public let kind: Kind
    public let advice: String
    public let sources: [Source]

    public var isAudit: Bool {
        kind == .stale || kind == .conflict
    }

    private enum CodingKeys: String, CodingKey {
        case kind, advice, sources
    }

    public init(kind: Kind, advice: String = "", sources: [Source] = []) {
        self.kind = kind
        self.advice = advice
        self.sources = sources
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        kind = try container.decode(Kind.self, forKey: .kind)
        advice = try container.decodeIfPresent(String.self, forKey: .advice) ?? ""
        sources = try container.decodeIfPresent([Source].self, forKey: .sources) ?? []
    }
}

public struct KnowledgeReminderItem: Decodable, Sendable, Equatable, Identifiable {
    public let key, title, reason: String
    public let kind: String?
    public let notified: Bool
    /// `true` means push-eligible (priority met, not necessarily delivered yet);
    /// `false` means review-only; `nil` when talking to an older Core server.
    public let high: Bool?
    public let muted: Bool
    /// Optional proactive discovery or knowledge audit detail; `nil` for standard reminders or older Core servers.
    public let insight: KnowledgeReminderInsight?
    public var id: String { key }

    private enum CodingKeys: String, CodingKey {
        case key, title, reason, notified, high, muted, insight, kind
    }

    private struct RawInsightKind: Decodable {
        let kind: String
    }

    public init(
        key: String,
        title: String,
        reason: String,
        notified: Bool,
        high: Bool? = nil,
        muted: Bool = false,
        insight: KnowledgeReminderInsight? = nil,
        kind: String? = nil
    ) {
        self.key = key
        self.title = title
        self.reason = reason
        self.notified = notified
        self.high = high
        self.muted = muted
        self.insight = insight
        self.kind = kind
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        key = try container.decode(String.self, forKey: .key)
        kind = try container.decodeIfPresent(String.self, forKey: .kind)
        title = try container.decode(String.self, forKey: .title)
        reason = try container.decode(String.self, forKey: .reason)
        notified = try container.decode(Bool.self, forKey: .notified)
        high = try container.decodeIfPresent(Bool.self, forKey: .high)
        muted = try container.decodeIfPresent(Bool.self, forKey: .muted) ?? false
        if let rawKind = try? container.decodeIfPresent(RawInsightKind.self, forKey: .insight),
           KnowledgeReminderInsight.Kind(rawValue: rawKind.kind) != nil {
            insight = try container.decode(KnowledgeReminderInsight.self, forKey: .insight)
        } else {
            insight = nil
        }
    }
}

public struct KnowledgeRemindersView: Decodable, Sendable, Equatable {
    public let version: Int
    public let enabled: Bool
    public let botId: String
    public let bots: [KnowledgeReminderBot]
    public let hour: Int
    public let timeZone: String
    public let days: Int
    public let focus: String
    public let muted: String
    public let useTopics: Bool
    /// `false` when talking to an older Core server that omits preference fields.
    public let supportsPreferences: Bool
    /// Independent optional toggles; `nil` when omitted by an older Core server.
    public let discover: Bool?
    public let audit: Bool?
    public let mutedKinds: [String]?
    public let items: [KnowledgeReminderItem]

    private enum CodingKeys: String, CodingKey {
        case version, enabled, botId, bots, hour, timeZone, days, focus, muted, useTopics, discover, audit, mutedKinds, items
    }

    public init(
        version: Int,
        enabled: Bool,
        botId: String,
        bots: [KnowledgeReminderBot],
        hour: Int,
        timeZone: String,
        days: Int,
        focus: String = "",
        muted: String = "",
        useTopics: Bool = true,
        supportsPreferences: Bool = true,
        discover: Bool? = nil,
        audit: Bool? = nil,
        mutedKinds: [String]? = nil,
        items: [KnowledgeReminderItem]
    ) {
        self.version = version
        self.enabled = enabled
        self.botId = botId
        self.bots = bots
        self.hour = hour
        self.timeZone = timeZone
        self.days = days
        self.focus = focus
        self.muted = muted
        self.useTopics = useTopics
        self.supportsPreferences = supportsPreferences
        self.discover = discover
        self.audit = audit
        self.mutedKinds = mutedKinds
        self.items = items
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        version = try container.decode(Int.self, forKey: .version)
        enabled = try container.decode(Bool.self, forKey: .enabled)
        botId = try container.decode(String.self, forKey: .botId)
        bots = try container.decode([KnowledgeReminderBot].self, forKey: .bots)
        hour = try container.decode(Int.self, forKey: .hour)
        timeZone = try container.decode(String.self, forKey: .timeZone)
        days = try container.decode(Int.self, forKey: .days)
        let decodedFocus = try container.decodeIfPresent(String.self, forKey: .focus)
        let decodedMuted = try container.decodeIfPresent(String.self, forKey: .muted)
        let decodedUseTopics = try container.decodeIfPresent(Bool.self, forKey: .useTopics)
        focus = decodedFocus ?? ""
        muted = decodedMuted ?? ""
        useTopics = decodedUseTopics ?? true
        supportsPreferences = decodedFocus != nil && decodedMuted != nil && decodedUseTopics != nil
        discover = try container.decodeIfPresent(Bool.self, forKey: .discover)
        audit = try container.decodeIfPresent(Bool.self, forKey: .audit)
        mutedKinds = try container.decodeIfPresent([String].self, forKey: .mutedKinds)
        items = try container.decode([KnowledgeReminderItem].self, forKey: .items)
    }
}

public struct KnowledgeReminderOptions: Encodable, Sendable, Equatable {
    public let version: Int
    public let enabled: Bool
    public let botId: String
    public let hour: Int
    public let timeZone: String
    public let days: Int
    public let focus: String?
    public let muted: String?
    public let useTopics: Bool?
    public let discover: Bool?
    public let audit: Bool?
    public let mutedKinds: [String]?

    public init(
        version: Int,
        enabled: Bool,
        botId: String,
        hour: Int,
        timeZone: String,
        days: Int,
        focus: String? = nil,
        muted: String? = nil,
        useTopics: Bool? = nil,
        discover: Bool? = nil,
        audit: Bool? = nil,
        mutedKinds: [String]? = nil
    ) {
        self.version = version
        self.enabled = enabled
        self.botId = botId
        self.hour = hour
        self.timeZone = timeZone
        self.days = days
        self.focus = focus
        self.muted = muted
        self.useTopics = useTopics
        self.discover = discover
        self.audit = audit
        self.mutedKinds = mutedKinds
    }
}

public enum KnowledgeReminderAction: String, Encodable, Sendable {
    case later
    case dismiss
    case reviewed
    case muteKind = "mute-kind"
}

extension CoreClient {
    public func collectedMemories() async throws -> CollectedMemories {
        try await get("/api/memory/library/collected")
    }
    public func memoryFeed() async throws -> MemoryFeed {
        try await get("/api/memory/library/memories")
    }

    public func memoryDetail(id: String) async throws -> MemoryDetail {
        try await get("/api/memory/library/memory", query: [("id", id)])
    }

    private struct EntryReceipt: Decodable, Sendable { let ok: Bool; let id: String }

    public func addLibraryMemory(text: String, project: String?) async throws -> String {
        var body = ["text": text]
        body["project"] = project
        let result: EntryReceipt = try await post("/api/memory/library/memory-add", body: body)
        guard result.ok else { throw CoreError(kind: .decoding, message: "记忆未保存") }
        return result.id
    }

    public func fixLibraryMemory(id: String, text: String, replace: Bool? = nil) async throws -> String {
        struct Body: Encodable, Sendable {
            let id, text: String
            let replace: Bool?
        }
        let result: EntryReceipt = try await post(
            "/api/memory/library/memory-fix",
            body: Body(id: id, text: text, replace: replace)
        )
        guard result.ok else { throw CoreError(kind: .decoding, message: "记忆未改正") }
        return result.id
    }

    public func moveLibraryMemory(id: String, project: String? = nil, name: String? = nil) async throws -> String {
        struct Result: Decodable, Sendable { let ok: Bool; let project: String }
        var body = ["id": id]
        if let project { body["project"] = project }
        if let name { body["name"] = name }
        let result: Result = try await post("/api/memory/library/memory-move", body: body)
        guard result.ok else { throw CoreError(kind: .decoding, message: "记忆未移动") }
        return result.project
    }

    private func changeLibrary(_ path: String, _ body: some Encodable & Sendable) async throws {
        let result: LibraryReceipt = try await post("/api/memory/library/\(path)", body: body)
        guard result.ok else { throw CoreError(kind: .decoding, message: "修改未保存") }
    }

    public func saveLibraryMemory(id: String, saved: Bool) async throws {
        struct Body: Encodable, Sendable { let id: String; let saved: Bool }
        try await changeLibrary("memory-save", Body(id: id, saved: saved))
    }

    public func resolveLibraryMemory(id: String) async throws {
        try await changeLibrary("memory-done", ["id": id])
    }

    public func deleteLibraryMemory(id: String) async throws {
        try await changeLibrary("memory-delete", ["id": id])
    }

    public func updateMemoryProject(key: String, name: String? = nil, cover: LibraryCover? = nil) async throws {
        var body = ["key": key]
        body["name"] = name
        body["cover"] = cover?.rawValue
        try await changeLibrary("project-update", body)
    }

    public func mergeMemoryProject(key: String, into: String) async throws {
        try await changeLibrary("project-merge", ["key": key, "into": into])
    }

    public func unmergeMemoryProject(key: String) async throws -> String {
        struct Result: Decodable, Sendable { let ok: Bool; let key: String }
        let result: Result = try await post("/api/memory/library/project-unmerge", body: ["key": key])
        guard result.ok else { throw CoreError(kind: .decoding, message: "项目未拆开") }
        return result.key
    }

    public func deleteMemoryProject(key: String) async throws {
        try await changeLibrary("project-delete", ["key": key])
    }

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
    public func libraryShares(documentID: String) async throws -> LibraryShares {
        try await get("/api/memory/library/shares", query: [("documentId", documentID)])
    }
    public func setLibraryShare(documentID: String, accessLevel: DocumentAccessLevel, confirmed: Bool) async throws -> LibraryShares {
        struct Body: Encodable, Sendable {
            let documentId: String
            let accessLevel: DocumentAccessLevel
            let confirmed: Bool
        }
        return try await post("/api/memory/library/shares", body: Body(documentId: documentID, accessLevel: accessLevel, confirmed: confirmed))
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
    public func knowledgeReminders() async throws -> KnowledgeRemindersView {
        try await get("/api/memory/library/reminders")
    }
    public func saveKnowledgeReminders(_ options: KnowledgeReminderOptions) async throws -> KnowledgeRemindersView {
        try await post("/api/memory/library/reminders", body: options)
    }
    public func actOnKnowledgeReminder(version: Int, key: String, action: KnowledgeReminderAction) async throws -> KnowledgeRemindersView {
        struct Body: Encodable, Sendable {
            let version: Int
            let key: String
            let action: KnowledgeReminderAction
        }
        return try await post("/api/memory/library/reminders", body: Body(version: version, key: key, action: action))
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
    public func createLibraryBook(title: String, cover: LibraryCover? = nil, description: String? = nil, indexContent: String? = nil) async throws -> LibraryCreateBookResult {
        var payload: [String: String] = ["title": title]
        payload["cover"] = cover?.rawValue
        if let description, !description.isEmpty { payload["description"] = description }
        if let indexContent, !indexContent.isEmpty { payload["indexContent"] = indexContent }
        return try await post("/api/memory/library/create-book", body: payload)
    }
    public struct LibraryUpdateBookResult: Decodable, Sendable {
        public let ok: Bool
        public let bookId, documentId: String
        public let version: Int
        public let warnings: [String]
    }
    public func updateLibraryBook(book: String, title: String? = nil, cover: LibraryCover? = nil,
                                  content: String? = nil, expectedVersion: Int? = nil) async throws -> LibraryUpdateBookResult {
        struct Body: Encodable, Sendable {
            let book: String
            let title, cover, content: String?
            let expectedVersion: Int?
        }
        let body = Body(book: book, title: title, cover: cover?.rawValue, content: content, expectedVersion: expectedVersion)
        return try await post("/api/memory/library/update-book", body: body)
    }
    public func createLibraryPage(book: String, targetKind: String? = nil, title: String, slug: String? = nil, summary: String? = nil, content: String) async throws -> LibraryCreatePageResult {
        var payload: [String: String] = ["book": book, "title": title, "content": content]
        if let targetKind, !targetKind.isEmpty { payload["targetKind"] = targetKind }
        if let slug, !slug.isEmpty { payload["slug"] = slug }
        if let summary, !summary.isEmpty { payload["summary"] = summary }
        return try await post("/api/memory/library/create-page", body: payload)
    }
    public func updateLibraryPage(book: String, targetKind: String? = nil, page: String? = nil, title: String? = nil, summary: String? = nil, content: String, expectedVersion: Int? = nil) async throws -> LibraryUpdatePageResult {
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
