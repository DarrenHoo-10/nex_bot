import ActivityKit
import Foundation

struct NexActivityAttributes: ActivityAttributes {
    // A digest of the login session, never a credential.
    let scope: String

    struct Item: Codable, Hashable {
        let key: String
        let phase: String
        let title: String
        let preview: String
        let since: Int
        var source: String?
        var botId: String?

        init(key: String, phase: String, title: String, preview: String, since: Int,
             source: String? = nil, botId: String? = nil) {
            self.key = key
            self.phase = phase
            self.title = title
            self.preview = preview
            self.since = since
            self.source = source
            self.botId = botId
        }
    }

    struct ContentState: Codable, Hashable {
        var working = 0
        var unread = 0
        var waiting = 0
        var phase = "idle"
        var key = ""
        var source: String?
        var botId: String?
        var items: [Item]?
    }
}
