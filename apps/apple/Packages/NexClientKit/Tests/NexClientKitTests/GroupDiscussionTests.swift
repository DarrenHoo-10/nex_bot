import XCTest
@testable import NexClientKit

final class GroupDiscussionTests: XCTestCase {
    private func plan(_ answer: GroupAnswer, written: [String] = [], quote: String? = nil) -> GroupAnswer.Plan {
        answer.plan(members: ["lead", "a", "b"], lead: "lead", written: written, quoted: quote)
    }

    func testAnswerRouting() {
        XCTAssertEqual(plan(.automatic).responders, ["lead"])
        XCTAssertTrue(plan(.automatic).mentions.isEmpty)
        XCTAssertEqual(plan(.automatic, quote: "a").responders, ["a"])
        XCTAssertEqual(plan(.automatic, quote: "departed").responders, ["lead"])
        XCTAssertEqual(plan(.member("a")).mentions, ["a"])
        XCTAssertEqual(plan(.member("a"), written: ["b"], quote: "lead").responders, ["b"])
        XCTAssertEqual(plan(.everyone).responders, ["a", "b"])
        XCTAssertEqual(plan(.everyone).discuss, .opinion)
        XCTAssertTrue(plan(.everyone).mentions.isEmpty)
        XCTAssertEqual(plan(.everyone, written: ["b"]).mentions, ["b"])
        XCTAssertEqual(plan(.everyone, written: ["b"]).responders, ["b"])
        XCTAssertNil(plan(.automatic).discuss)
        XCTAssertEqual(plan(.everyone, written: ["lead", "b"]).responders, ["b"])
        XCTAssertEqual(plan(.everyone, written: ["lead", "b"]).mentions, ["b"])
        XCTAssertNil(plan(.everyone, written: ["lead"]).discuss)
        XCTAssertEqual(plan(.everyone, written: ["lead"]).responders, ["lead"])
        XCTAssertEqual(plan(.member("b"), quote: "a").mentions, ["b"])
        XCTAssertEqual(plan(.member("lead"), quote: "a").mentions, ["lead"])
        XCTAssertTrue(plan(.member("a"), quote: "a").mentions.isEmpty)
    }

    func testAngles() {
        XCTAssertEqual(NativeGroupRules.firstSentence("  做产品。第二句"), "做产品")
        XCTAssertEqual(NativeGroupRules.firstSentence("A v1.2 idea. Next."), "A v1.2 idea")
        XCTAssertEqual(NativeGroupRules.limitAngle(String(repeating: "💡", count: 45)).count, 40)
        let old = ["lead": "依据", "a": "预算"]
        XCTAssertNil(NativeGroupRules.changes(members: ["lead", "a"], angles: old, original: old))
        let changes = NativeGroupRules.changes(members: ["lead", "a", "b"],
                                               angles: ["lead": "依据", "a": " ", "b": " 进度 ", "gone": "忽略"],
                                               original: old)
        XCTAssertEqual(changes, .object(["angles": .object(["a": "", "b": "进度"])]))
    }

    private func history(angles: JSONValue? = .object([:]), discuss: JSONValue? = "opinion", part: JSONValue? = "summary",
                         canDiscuss: JSONValue? = true, archived: Bool = false, speaker: JSONValue = "a", deliveries: [Row] = []) throws -> NativeGroupHistory {
        var rules: Row = ["instructions": "", "minimum": 0.7, "margin": 0.1, "history": 8]
        rules["angles"] = angles
        let group: Row = [
            "id": "g", "name": "G", "preview": "", "memberIds": .array(["lead", "a", "b"]),
            "managerIds": .array([]), "leadId": "lead", "rules": .object(rules), "inheritsRules": true,
            "archived": .bool(archived), "version": 1, "readSeq": 0, "unread": 0,
        ]
        var owner: Row = ["id": "q", "seq": 1, "rootId": "r", "author": "我", "content": "想法", "route": "discuss",
                          "note": "", "mentions": .array([]), "files": .array([])]
        var reply = owner
        owner["discuss"] = discuss
        var opinion = owner
        opinion["discuss"] = nil
        opinion["senderId"] = speaker
        opinion["id"] = "say"
        opinion["seq"] = 2
        opinion["part"] = "opinion"
        reply["senderId"] = "lead"
        reply["id"] = "end"
        reply["seq"] = 3
        reply["part"] = part
        var page: Row = [
            "group": .object(group), "messages": .array([.object(owner), .object(opinion), .object(reply)]),
            "deliveries": .array(deliveries.map(JSONValue.object)), "hasMore": false, "manualOnly": false,
        ]
        page["canDiscuss"] = canDiscuss
        return try JSONDecoder().decode(NativeGroupHistory.self, from: JSONEncoder().encode(page))
    }

    func testOlderAndFutureFieldsAreHarmless() throws {
        let old = try history(angles: nil, discuss: nil, part: nil, canDiscuss: nil)
        XCTAssertFalse(old.canDiscuss)
        XCTAssertNil(old.latestSummary())
        XCTAssertTrue(old.activeRounds().isEmpty)
        let unknown = try history(angles: .array([]), discuss: 42, part: "review")
        XCTAssertTrue(unknown.group.rules.angles.isEmpty)
        XCTAssertNil(unknown.messages.first?.discuss)
        XCTAssertNil(unknown.messages.last?.part)
        let mixed = try history(angles: .object(["a": "预算", "b": .bool(false)]), part: "respond")
        XCTAssertEqual(mixed.group.rules.angles, ["a": "预算"])
        XCTAssertEqual(mixed.messages.last?.part, .respond)
    }

    func testOnlyExplicitTrueAllowsDiscussionAndAnotherRound() throws {
        let available = try history(angles: nil, canDiscuss: true)
        XCTAssertTrue(available.canDiscuss)
        XCTAssertEqual(available.latestSummary()?.canRespond, true)

        let unavailable: [JSONValue?] = [nil, false, .null, "true", 1]
        for flag in unavailable {
            let page = try history(angles: .object(["a": "预算"]), canDiscuss: flag)
            XCTAssertFalse(page.canDiscuss)
            let summary = try XCTUnwrap(page.latestSummary())
            XCTAssertEqual(summary.id, "end")
            XCTAssertFalse(summary.canRespond)
        }
    }

    func testLosingDiscussionResetsOnlyEveryoneAndRejectsStaleMenuChoice() {
        let selected = GroupAnswer.everyone.resolved(canDiscuss: true)
        XCTAssertEqual(selected, .everyone)
        let reset = selected.resolved(canDiscuss: false)
        XCTAssertEqual(reset, .automatic)
        XCTAssertEqual(plan(reset).responders, ["lead"])
        XCTAssertNil(plan(reset).discuss)
        XCTAssertEqual(reset.resolved(canDiscuss: true), .automatic)
        XCTAssertEqual(GroupAnswer.member("a").resolved(canDiscuss: false), .member("a"))
        XCTAssertEqual(plan(reset, written: ["b"]).responders, ["b"])
    }

    func testActionsOnlyForCurrentClosedRound() throws {
        var first = try history()
        XCTAssertEqual(first.latestSummary()?.id, "end")
        XCTAssertEqual(first.latestSummary()?.canRespond, true)
        XCTAssertEqual(try history(discuss: "respond").latestSummary()?.canRespond, false)
        XCTAssertEqual(try history(speaker: "departed").latestSummary()?.canRespond, false)
        XCTAssertEqual(try history(speaker: "lead").latestSummary()?.canRespond, false)
        XCTAssertNil(try history(archived: true).latestSummary())
        XCTAssertNil(try history(deliveries: [delivery("a", "running")]).latestSummary())
        first.messages.append(.init(sending: "later", content: "下一条", quoteId: nil, mentions: [], files: [], discuss: nil))
        XCTAssertNil(first.latestSummary())
    }

    private func delivery(_ bot: String, _ status: String) -> Row {
        ["id": .string(bot), "rootId": "r", "botId": .string(bot), "messageId": "q", "status": .string(status),
         "stage": bot == "lead" ? "summary" : "opinion", "detail": ""]
    }

    func testWaitingLeadAndFailedMembersStayInDetails() throws {
        let page = try history(part: nil, deliveries: [
            delivery("lead", "waiting"), delivery("a", "queued"), delivery("b", "failed"),
        ])
        let round = try XCTUnwrap(page.activeRounds().first)
        XCTAssertEqual(round.thinking.map(\.botId), ["a"])
        XCTAssertEqual(round.deliveries.count, 3)
        XCTAssertFalse(round.summarizing)
        let end = try history(deliveries: [delivery("lead", "running"), delivery("a", "done")])
        XCTAssertEqual(end.activeRounds().first?.summarizing, true)
        let ordinary = try history(discuss: nil, deliveries: [delivery("a", "running")])
        XCTAssertTrue(ordinary.activeRounds().isEmpty)
    }
}
