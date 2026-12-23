import XCTest
@testable import NexClientKit

final class GroupMentionsTests: XCTestCase {
    private let members = [
        GroupMentions.Member(id: "research", name: "研究伙伴"),
        GroupMentions.Member(id: "grok", name: "Grok Bot"),
        GroupMentions.Member(id: "muse", name: "Muse"),
        GroupMentions.Member(id: "muse2", name: "Muse 备用"),
    ]

    func testReadsTypedNames() {
        XCTAssertEqual(GroupMentions.mentioned(in: "请@研究伙伴看看，再给@Grok Bot 核对", members: members), ["research", "grok"])
        XCTAssertEqual(GroupMentions.mentioned(in: "@muse 在吗", members: members), ["muse"])
        XCTAssertEqual(GroupMentions.mentioned(in: "@Muse 备用 在吗", members: members), ["muse2"])
        XCTAssertEqual(GroupMentions.mentioned(in: "发给 a@muse.com 和 @Museum", members: members), [])
    }

    func testNamesakesNeedAChoice() {
        let twins = [GroupMentions.Member(id: "a", name: "小秘"), GroupMentions.Member(id: "b", name: "小秘")]
        XCTAssertEqual(GroupMentions.mentioned(in: "@小秘 看下", members: twins), [])
        XCTAssertEqual(GroupMentions.mentioned(in: "@小秘 看下", members: twins, picked: ["b"]), ["b"])
        XCTAssertEqual(GroupMentions.mentioned(in: "看下", members: twins, picked: ["b"]), [])
    }

    func testQueryAndCompletion() {
        XCTAssertEqual(GroupMentions.query(in: "请@", members: members), "")
        XCTAssertEqual(GroupMentions.query(in: "@gr", members: members), "gr")
        XCTAssertNil(GroupMentions.query(in: "@研究伙伴 看看", members: members))
        XCTAssertNil(GroupMentions.query(in: "a@m", members: members))
        XCTAssertEqual(GroupMentions.complete("请@研", with: "研究伙伴"), "请@研究伙伴 ")
        XCTAssertEqual(GroupMentions.append("Grok", to: "请"), "请@Grok ")
        XCTAssertEqual(GroupMentions.append("Grok", to: "ask"), "ask @Grok ")
    }
}
