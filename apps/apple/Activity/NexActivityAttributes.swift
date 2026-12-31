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
        var team: Team?
        /// The card this session is stopped on, when it is something the user can settle.
        var request: Request?

        struct Request: Codable, Hashable, Sendable {
            let id: String
            /// `permission`, `question` or `secret`.
            let kind: String
            /// Core allows a plain yes or no: nothing to type, and `preview` is the whole request, short
            /// enough to be read in full on the card. A longer one can only be opened.
            var quick: Bool?
            /// `preview` is a command line.
            var command: Bool?
            /// Optional Bot approval argument hash carried by Core (`activityItems[].request.hash`).
            var hash: String?
        }

        /// Workers of a collaboration. Counts only, never names.
        struct Team: Codable, Hashable, Sendable {
            let total, done: Int
        }

        init(key: String, phase: String, title: String, preview: String, since: Int,
             source: String? = nil, botId: String? = nil, team: Team? = nil, request: Request? = nil) {
            self.key = key
            self.phase = phase
            self.title = title
            self.preview = preview
            self.since = since
            self.source = source
            self.botId = botId
            self.team = team
            self.request = request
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
        /// `light` or `dark` when the app overrides the system appearance. The widget cannot read the
        /// app's settings, so both local updates and Core pushes carry it here.
        var theme: String?

        /// Only task changes should replay the island animation. Keep private text out of the view ID.
        struct IslandUpdate: Hashable, Sendable {
            let working, waiting, unread: Int
            let key, phase: String
            let since: Int?
        }

        var islandUpdate: IslandUpdate? {
            guard phase != "error", working > 0 || waiting > 0 || unread > 0 else { return nil }
            return IslandUpdate(working: working, waiting: waiting, unread: unread,
                                key: key, phase: phase, since: items?.first?.since)
        }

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
