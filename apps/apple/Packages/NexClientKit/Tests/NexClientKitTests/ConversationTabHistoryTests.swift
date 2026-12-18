import XCTest
import NexClientKit

final class ConversationTabHistoryTests: XCTestCase {
    func testTabsReturnToTheirOwnLastDetailOnlyOnce() {
        var history = ConversationTabHistory()
        history.leave(.bot, detail: "bot-a", scope: "one")
        history.leave(.agent, detail: "device:cli:42", scope: "one")
        XCTAssertEqual(history.resume(.bot, scope: "one") { _ in true }, "bot-a")
        history.leave(.bot, detail: "bot-b", scope: "one")
        XCTAssertEqual(history.resume(.agent, scope: "one") { _ in true }, "device:cli:42")
        XCTAssertEqual(history.resume(.bot, scope: "one") { _ in true }, "bot-b")
        XCTAssertNil(history.resume(.bot, scope: "one") { _ in true })
    }

    func testBackToListWinsEvenWhenAgentSelectionIsStillHighlighted() {
        var history = ConversationTabHistory()
        history.leave(.bot, detail: "bot", scope: "one")
        history.leave(.bot, detail: nil, scope: "one")
        history.leave(.agent, detail: "highlighted", scope: "one") { _ in false }
        XCTAssertNil(history.resume(.bot, scope: "one") { _ in true })
        XCTAssertNil(history.resume(.agent, scope: "one") { _ in true })
    }

    func testExplicitTargetReplacesHistoryEvenIfUnavailable() {
        var history = ConversationTabHistory()
        history.leave(.agent, detail: "old", scope: "one")
        XCTAssertEqual(history.resume(.agent, scope: "one", explicit: "notification") { _ in true }, "notification")
        history.leave(.bot, detail: "old", scope: "one")
        XCTAssertNil(history.resume(.bot, scope: "one", explicit: "removed") { $0 == "old" })
        XCTAssertNil(history.resume(.bot, scope: "one") { _ in true })
    }

    func testDeletedOrArchivedDestinationFallsBackToList() {
        var history = ConversationTabHistory()
        history.leave(.agent, detail: "archived", scope: "one")
        history.leave(.bot, detail: "deleted", scope: "one")
        XCTAssertNil(history.resume(.agent, scope: "one") { _ in false })
        XCTAssertNil(history.resume(.bot, scope: "one") { _ in false })
        XCTAssertNil(history.resume(.agent, scope: "one") { _ in true })
    }

    func testWorkspaceChangeDropsBothTabsEvenWithMatchingIDs() {
        var history = ConversationTabHistory()
        history.leave(.agent, detail: "same", scope: "one")
        history.leave(.bot, detail: "same", scope: "one")
        XCTAssertNil(history.resume(.agent, scope: "two") { _ in true })
        XCTAssertNil(history.resume(.bot, scope: "one") { _ in true })
        history.leave(.bot, detail: "same", scope: nil)
        XCTAssertNil(history.resume(.bot, scope: nil) { _ in true })
    }
}
