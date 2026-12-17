import Foundation

public struct TodoSummary: Codable, Sendable, Equatable {
    public let rev: Int?
    public let date: String
    public let overdue, dueToday, review, total: Int
    public let attention, dailyPanel, dailyPanelEnabled: Bool
}

public enum DailyPanelAction: String, Encodable, Sendable { case shown, enable, disable }

public struct MessageTodo: Sendable, Equatable {
    public enum Action: String, Sendable { case save, delete }
    public let id: String
    public let action: Action

    init?(row: Row?) {
        guard let id = row?.string("id"), !id.isEmpty,
              let action = row?.string("action").flatMap(Action.init(rawValue:)) else { return nil }
        self.id = id
        self.action = action
    }
}

public enum DailyTodoGroup: String, CaseIterable, Sendable {
    case overdue = "已过期", today = "今天", review = "待验收"

    public static func snapshot(_ items: [TodoItem], on date: String) -> [Self: [String]] {
        var groups: [Self: [TodoItem]] = [:]
        for item in items {
            if let group = item.dailyGroup(on: date) { groups[group, default: []].append(item) }
        }
        groups[.overdue]?.sort { $0.date < $1.date }
        return groups.mapValues { $0.map(\.id) }
    }
}

public struct TodoMoveResult: Sendable, Equatable {
    public internal(set) var moved = 0
    public internal(set) var failed = 0
    public internal(set) var unattempted = 0

    public var message: String {
        var text = "已改到今天 \(moved) 项"
        if failed > 0 { text += "，\(failed) 项未能修改" }
        if unattempted > 0 { text += "，\(unattempted) 项需重试" }
        return text
    }
}

public struct TodoBatchResult: Sendable, Equatable {
    public internal(set) var done = 0
    public internal(set) var skipped = 0
    public internal(set) var failed = 0
    public internal(set) var unattempted = 0
    public init(done: Int = 0, skipped: Int = 0, failed: Int = 0, unattempted: Int = 0) {
        self.done = done; self.skipped = skipped; self.failed = failed; self.unattempted = unattempted
    }

    public func message(_ verb: String) -> String {
        var text = "\(verb) \(done) 项"
        if skipped > 0 { text += "，\(skipped) 项已跳过" }
        if failed > 0 { text += "，\(failed) 项未能修改" }
        if unattempted > 0 { text += "，\(unattempted) 项需重试" }
        return text
    }
}

public struct TodoStep: Codable, Sendable, Hashable {
    public var text: String
    public var done: Bool
    public init(text: String, done: Bool = false) { self.text = text; self.done = done }
}
public struct TodoAttachment: Codable, Hashable, Identifiable, Sendable {
    public var id: String
    public var name: String
    public var mime: String
    public var size: Int
    public var url: String
    public var previewUrl: String

    public init(id: String, name: String, mime: String, size: Int, url: String, previewUrl: String) {
        self.id = id
        self.name = name
        self.mime = mime
        self.size = size
        self.url = url
        self.previewUrl = previewUrl
    }

    public var isImage: Bool { mime.lowercased().hasPrefix("image/") }
}
public struct TodoItem: Codable, Sendable, Identifiable, Hashable {
    public var id: String
    public var title: String
    public var description: String
    public var owner: String
    public var date: String
    public var priority: String
    public var status: String
    public var version: Int
    public var steps: [TodoStep]
    public var attachments: [TodoAttachment]
    public var taskId: String?
    public var taskStatus: String?
    public var result: String
    public var log: [String]
    public var createdAt: Double
    public var updatedAt: Double

    enum CodingKeys: String, CodingKey {
        case id, title, description, owner, date, priority, status, version, steps, attachments, taskId, taskStatus, result, log, createdAt, updatedAt
    }

    public init(date: String = TodoDates.key(Date())) {
        id = UUID().uuidString; title = ""; description = ""; owner = "me"; self.date = date
        priority = "普通"; status = "todo"; version = 0; steps = []; attachments = []; result = ""; log = []
        createdAt = 0; updatedAt = 0
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        title = try c.decode(String.self, forKey: .title)
        description = try c.decode(String.self, forKey: .description)
        owner = try c.decode(String.self, forKey: .owner)
        date = try c.decode(String.self, forKey: .date)
        priority = try c.decode(String.self, forKey: .priority)
        status = try c.decode(String.self, forKey: .status)
        version = try c.decode(Int.self, forKey: .version)
        steps = try c.decode([TodoStep].self, forKey: .steps)
        attachments = try c.decodeIfPresent([TodoAttachment].self, forKey: .attachments) ?? []
        taskId = try c.decodeIfPresent(String.self, forKey: .taskId)
        taskStatus = try c.decodeIfPresent(String.self, forKey: .taskStatus)
        result = try c.decode(String.self, forKey: .result)
        log = try c.decode([String].self, forKey: .log)
        createdAt = try c.decode(Double.self, forKey: .createdAt)
        updatedAt = try c.decode(Double.self, forKey: .updatedAt)
    }

    public var statusTitle: String {
        switch status { case "running": "进行中"; case "review": "待验收"; case "done": "已完成"; default: "未开始" }
    }
    public func dailyGroup(on today: String) -> DailyTodoGroup? {
        if status == "review" { return .review }
        guard status != "done", !date.isEmpty else { return nil }
        if date < today { return .overdue }
        return date == today ? .today : nil
    }

    public var runningAI: Bool { status == "running" && taskId != nil }
    public func rescheduled(to date: String) -> Self {
        var item = self
        item.date = date
        return item
    }
    public func withPriority(_ priority: String) -> Self {
        var item = self
        item.priority = priority
        return item
    }
    public func matches(_ filter: String) -> Bool { filter == "all" || (filter == "running" ? ["running", "review"].contains(status) : status == filter) }
}
/// The list model retains Core's string date. Only saves translate the inbox to JSON null.
/// `attachmentIds` is omitted when nil so partial edits preserve existing attachments on Core.
struct TodoSaveRequest: Encodable {
    let item: TodoItem
    var attachmentIds: [String]? = nil

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        try c.encode(item.id, forKey: .init("id"))
        try c.encode(item.version, forKey: .init("version"))
        try c.encode(item.title, forKey: .init("title"))
        try c.encode(item.description, forKey: .init("description"))
        try c.encode(item.owner, forKey: .init("owner"))
        try c.encode(item.priority, forKey: .init("priority"))
        try c.encode(item.steps, forKey: .init("steps"))
        let date: String? = item.date.isEmpty ? nil : item.date
        try c.encode(date, forKey: .init("date"))
        if let attachmentIds {
            try c.encode(attachmentIds, forKey: .init("attachmentIds"))
        }
    }
}

public struct TodoList: Decodable, Sendable { public let items: [TodoItem] }
public struct TodoAction: Encodable, Sendable {
    public let id: String
    public let version: Int
    public let action: String
    public let clientId: String
    public let feedback: String?
    public init(_ item: TodoItem, action: String, feedback: String? = nil) {
        id = item.id; version = item.version; self.action = action; self.feedback = feedback; clientId = UUID().uuidString
    }
}
public enum TodoDates {
    public static var calendar: Calendar {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "Asia/Shanghai")!
        calendar.firstWeekday = 2
        calendar.minimumDaysInFirstWeek = 4
        return calendar
    }
    /// One wake-up three seconds into the Shanghai day, then at most three retries if Core still reports yesterday.
    @MainActor static func refreshAtMidnight(after now: Date, serverDate: @MainActor () -> String?,
                                            sleep: @MainActor (TimeInterval) async throws -> Void,
                                            refresh: @MainActor () async -> Void) async throws {
        let previousDay = now.addingTimeInterval(-3)
        let midnight = calendar.dateInterval(of: .day, for: previousDay)!.end
        let previousDate = key(previousDay)
        try await sleep(midnight.addingTimeInterval(3).timeIntervalSince(now))
        try Task.checkCancellation()
        await refresh()
        for _ in 0..<3 {
            guard serverDate() == previousDate else { return }
            try await sleep(30)
            try Task.checkCancellation()
            guard serverDate() == previousDate else { return }
            await refresh()
        }
    }

    public static func key(_ date: Date) -> String {
        let parts = calendar.dateComponents([.year, .month, .day], from: date)
        return String(format: "%04d-%02d-%02d", parts.year!, parts.month!, parts.day!)
    }
    public static func parse(_ key: String) -> Date? {
        let parts = key.split(separator: "-").compactMap { Int($0) }
        guard parts.count == 3 else { return nil }
        let date = calendar.date(from: DateComponents(year: parts[0], month: parts[1], day: parts[2], hour: 12))
        return date.flatMap { self.key($0) == key ? $0 : nil }
    }
    public static func days(_ anchor: Date, period: String) -> [Date] {
        if period == "day" { return [anchor] }
        let c = calendar
        if period == "week", let start = c.dateInterval(of: .weekOfYear, for: anchor)?.start { return (0..<7).compactMap { c.date(byAdding: .day, value: $0, to: start) } }
        guard let month = c.dateInterval(of: .month, for: anchor), let start = c.dateInterval(of: .weekOfYear, for: month.start)?.start,
              let last = c.date(byAdding: .day, value: -1, to: month.end), let end = c.dateInterval(of: .weekOfYear, for: last)?.end else { return [] }
        let count = c.dateComponents([.day], from: start, to: end).day ?? 0
        return (0..<count).compactMap { c.date(byAdding: .day, value: $0, to: start) }
    }
}
