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

    func testSessionReorderDragRejectsExternalPlainTextAfterCancelledDrag() throws {
        let dragA = CliSessionReorderDrag(deviceId: "d1", folderNodeId: "proj:d1:alpha", parent: nil, key: "d1:claude:a")
        // Same sibling scope with dedicated reorder item is accepted.
        XCTAssertTrue(dragA.canDrop(onto: "d1:claude:c", deviceId: "d1", folderNodeId: "proj:d1:alpha", parent: nil, hasReorderItem: true))
        // Cross-project, cross-parent, and self targets are rejected before drop.
        XCTAssertFalse(dragA.canDrop(onto: "d1:claude:c", deviceId: "d1", folderNodeId: "proj:d1:beta", parent: nil, hasReorderItem: true))
        XCTAssertFalse(dragA.canDrop(onto: "d1:claude:c", deviceId: "d1", folderNodeId: "proj:d1:alpha", parent: "d1:claude:p", hasReorderItem: true))
        XCTAssertFalse(dragA.canDrop(onto: "d1:claude:a", deviceId: "d1", folderNodeId: "proj:d1:alpha", parent: nil, hasReorderItem: true))
        // Even if dragA remains active after an Escape-cancelled drag, an external plain-text drag
        // does not advertise the dedicated reorder type and must neither show an indicator nor reorder.
        XCTAssertFalse(dragA.canDrop(onto: "d1:claude:c", deviceId: "d1", folderNodeId: "proj:d1:alpha", parent: nil, hasReorderItem: false))
        XCTAssertNil(CliSessionReorderDrag.verifiedDrop(
            data: Data("plain text from another app".utf8),
            active: dragA,
            targetKey: "d1:claude:c",
            deviceId: "d1",
            folderNodeId: "proj:d1:alpha",
            parent: nil
        ))
        // A stale drag token from an earlier drag cannot satisfy a newer drag.
        let staleData = try JSONEncoder().encode(CliSessionReorderDrag(deviceId: "d1", folderNodeId: "proj:d1:alpha", parent: nil, key: "d1:claude:a"))
        XCTAssertNil(CliSessionReorderDrag.verifiedDrop(
            data: staleData,
            active: dragA,
            targetKey: "d1:claude:c",
            deviceId: "d1",
            folderNodeId: "proj:d1:alpha",
            parent: nil
        ))
        // Matching in-process token verifies cleanly.
        let matchingData = try JSONEncoder().encode(dragA)
        XCTAssertEqual(CliSessionReorderDrag.verifiedDrop(
            data: matchingData,
            active: dragA,
            targetKey: "d1:claude:c",
            deviceId: "d1",
            folderNodeId: "proj:d1:alpha",
            parent: nil
        ), dragA)
    }
}
