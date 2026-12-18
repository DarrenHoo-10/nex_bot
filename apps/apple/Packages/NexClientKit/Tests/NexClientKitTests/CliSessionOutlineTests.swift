import XCTest
@testable import NexClientKit

final class CliSessionOutlineTests: XCTestCase {
    private let links = ["review": "worker", "worker": "lead", "qa": "lead", "solo": "hidden"]
    private let eligible: Set<String> = ["lead", "review", "worker", "qa", "solo"]

    func testMostRecentGrandchildRaisesWholeBranchOnce() {
        let rows = CliSessionOutline.rows(ranked: ["review", "solo", "qa", "worker", "lead", "review"],
                                          eligible: eligible, parent: { links[$0] }, closed: { _ in false })
        XCTAssertEqual(rows.map(\.id), ["lead", "worker", "review", "qa", "solo"])
        XCTAssertEqual(rows.map(\.depth), [0, 1, 2, 1, 0])
        XCTAssertEqual(rows.map(\.childCount), [2, 1, 0, 0, 0])
        XCTAssertEqual(rows[1].guides, [1])
        XCTAssertEqual(rows[2].guides, [1])
        XCTAssertEqual(rows[3].guides, [])
    }

    func testSearchRetainsOnlyEligiblePathAndCollapseKeepsCount() {
        let rows = CliSessionOutline.rows(ranked: ["review", "hidden"], eligible: eligible,
                                          parent: { links[$0] }, closed: { _ in false })
        XCTAssertEqual(rows.map(\.id), ["lead", "worker", "review"])
        let folded = CliSessionOutline.rows(ranked: ["review", "qa"], eligible: eligible,
                                            parent: { links[$0] }, closed: { $0 == "worker" })
        XCTAssertEqual(folded.map(\.id), ["lead", "worker", "qa"])
        XCTAssertEqual(folded[1].childCount, 1)
    }

    func testCyclicMetadataKeepsEachSessionOnce() {
        let rows = CliSessionOutline.rows(ranked: ["a", "b", "c"], eligible: ["a", "b", "c"],
                                          parent: { ["a": "b", "b": "a", "c": "c"][$0] }, closed: { _ in false })
        XCTAssertEqual(rows.map(\.id), ["b", "a", "c"])
        XCTAssertEqual(rows.map(\.depth), [0, 1, 0])
    }
}
