import Foundation

public struct WecomState: Codable, Sendable, Hashable {
    public let apps: [WecomAppView]
    public var statusLabel: String {
        if apps.contains(where: { $0.connection == "error" }) { return "连接异常" }
        if apps.isEmpty { return "未连接" }
        if apps.allSatisfy({ !$0.enabled }) { return "已停用" }
        let connected = apps.filter { $0.connection == "connected" }.count
        if connected == apps.count { return "已连接" }
        return connected > 0 ? "部分已连接" : "未连接"
    }
}

public struct WecomAppView: RowBacked {
    public let row: Row
    public init(row: Row) { self.row = row }
    public var wecomBotID: String { row.string("wecomBotId") ?? "" }
    public var botID: String { row.string("botId") ?? "" }
    public var botName: String { row.string("botName") ?? "" }
    public var name: String? { row.string("name") }
    public var displayName: String { name ?? wecomBotID }
    public var ownerBound: Bool { row.bool("ownerBound") ?? false }
    public var bindCode: String? { row.string("bindCode") }
    public var bindExpiresAt: Date? { dateFromMilliseconds(row.double("bindExpiresAt")) }
    public var connection: String { row.string("connection") ?? "idle" }
    public var error: String? { row.string("error") }
    public var enabled: Bool { row.bool("enabled") ?? false }
    public var version: Int { row.int("version") ?? 1 }
    public var statusLabel: String {
        switch connection {
        case "connected": "已连接"
        case "disabled": "已停用"
        case "error": "连接异常"
        default: "未连接"
        }
    }
}
