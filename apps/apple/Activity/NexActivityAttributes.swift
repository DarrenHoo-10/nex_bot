import ActivityKit
import Foundation

struct NexActivityAttributes: ActivityAttributes, Sendable {
    // A digest of the login session, never a credential.
    let scope: String

    struct Item: Codable, Hashable, Sendable {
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

    struct ContentState: Codable, Hashable, Sendable {
        var working = 0
        var unread = 0
        var waiting = 0
        var phase = "idle"
        var key = ""
        var source: String?
        var botId: String?
        var items: [Item]?

        /// The full unread projection identifies the timer, not just the unread count.
        enum Ending: Equatable, Sendable {
            case empty
            case unread(ContentState)

            var delay: Duration { .seconds(self == .empty ? 60 : 180) }
        }

        var ending: Ending? {
            guard working == 0, waiting == 0 else { return nil }
            return unread > 0 ? .unread(self) : .empty
        }
    }
}
