import XCTest
@testable import NexClientKit

final class CliSessionOutlineTests: XCTestCase {
    private let links = ["review": "worker", "worker": "lead", "qa": "lead", "orphan": "hidden"]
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
        let rows = CliSessionOutline.rows(ranked: ["review", "hidden", "orphan"], eligible: eligible.union(["orphan"]),
                                          parent: { links[$0] }, closed: { _ in false })
        XCTAssertEqual(rows.map(\.id), ["lead", "worker", "review"])
        let folded = CliSessionOutline.rows(ranked: ["review", "qa"], eligible: eligible,
                                            parent: { links[$0] }, closed: { $0 == "worker" })
        XCTAssertEqual(folded.map(\.id), ["lead", "worker", "qa"])
        XCTAssertEqual(folded[1].childCount, 1)
    }

    func testCyclicMetadataAndDescendantsAreNotPromoted() {
        let links = ["a": "b", "b": "a", "c": "c", "d": "a"]
        let rows = CliSessionOutline.rows(ranked: ["d", "a", "b", "c", "solo"], eligible: ["a", "b", "c", "d", "solo"],
                                          parent: { links[$0] }, closed: { _ in false })
        XCTAssertEqual(rows.map(\.id), ["solo"])
    }

    func testDeepProjectSearchPreservesPathAndSortsRootsIndependentlyOfHits() {
        let keys = (0...48).map { "node-\($0)" }
        let parents = Dictionary(uniqueKeysWithValues: zip(keys.dropFirst(), keys))
        let rows = CliSessionOutline.rows(
            ranked: ["node-48", "first"], eligible: Set(keys + ["first"]),
            parent: { parents[$0] }, closed: { _ in false }, orderRoots: { $0.sorted() }
        )
        XCTAssertEqual(rows.map(\.id), ["first"] + keys)
        XCTAssertEqual(rows.last?.depth, 48)
        XCTAssertEqual(rows.last?.rootKey, "node-0")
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

    func testOrderChildrenKeepsSiblingOrderStableWhileRootFollowsActivity() {
        let rows = CliSessionOutline.rows(
            ranked: ["older", "solo", "newer", "lead"],
            eligible: ["lead", "older", "newer", "solo"],
            parent: { ["older": "lead", "newer": "lead"][$0] },
            closed: { _ in false },
            orderChildren: { siblings in
                let rank = ["newer": 0, "older": 1]
                return siblings.sorted { (rank[$0] ?? 99) < (rank[$1] ?? 99) }
            }
        )
        XCTAssertEqual(rows.map(\.id), ["lead", "newer", "older", "solo"])
        XCTAssertEqual(rows.map(\.depth), [0, 1, 1, 0])
        XCTAssertEqual(rows[1].guides, [1])
        XCTAssertEqual(rows[2].guides, [])
    }

    func testOrderRecentChildrenIgnoresLastActivityAtOnTiesAndMissingCreatedAt() {
        let sameA = CliSession(key: "d1:claude:a", deviceId: "d1", nativeId: "a", cwd: "/w", lastActivityAt: 100, createdAt: 1000)
        let sameB = CliSession(key: "d1:claude:b", deviceId: "d1", nativeId: "b", cwd: "/w", lastActivityAt: 9000, createdAt: 1000)
        XCTAssertEqual(CliSessions.orderRecentChildren([sameB, sameA]).map(\.key), ["d1:claude:a", "d1:claude:b"])

        let missingA = CliSession(key: "d1:claude:x1", deviceId: "d1", nativeId: "x1", cwd: "/w", lastActivityAt: 100, createdAt: nil)
        let missingB = CliSession(key: "d1:claude:x2", deviceId: "d1", nativeId: "x2", cwd: "/w", lastActivityAt: 9000, createdAt: nil)
        XCTAssertEqual(CliSessions.orderRecentChildren([missingB, missingA]).map(\.key), ["d1:claude:x1", "d1:claude:x2"])

        let tiedA = CliSession(key: "d1:claude:t1", deviceId: "d1", nativeId: "t1", cwd: "/w", lastActivityAt: 100, createdAt: 200, sortOrder: 500)
        let tiedB = CliSession(key: "d1:claude:t2", deviceId: "d1", nativeId: "t2", cwd: "/w", lastActivityAt: 9000, createdAt: 200, sortOrder: 500)
        XCTAssertEqual(CliSessions.orderRecentChildren([tiedB, tiedA]).map(\.key), ["d1:claude:t1", "d1:claude:t2"])
    }

    func testNilOrderChildrenPreservesAttentionRankedChildPriority() {
        // Attention mode (`orderChildren: nil`): earlier-created waiting child stays ahead of newer idle sibling.
        let rows = CliSessionOutline.rows(
            ranked: ["waitingOlder", "idleNewer", "lead"],
            eligible: ["lead", "waitingOlder", "idleNewer"],
            parent: { ["waitingOlder": "lead", "idleNewer": "lead"][$0] },
            closed: { _ in false },
            orderChildren: nil
        )
        XCTAssertEqual(rows.map(\.id), ["lead", "waitingOlder", "idleNewer"])
    }

    func testBranchClosedDefaultsByModeAndOverrides() {
        // Recent mode defaults to collapsed regardless of history or active flag.
        XCTAssertTrue(CliSessionOutline.isBranchClosed(
            manualFolded: nil, recentMode: true, archivedMode: false, activeSection: false, hasHistory: false, isSearching: false
        ))
        XCTAssertTrue(CliSessionOutline.isBranchClosed(
            manualFolded: nil, recentMode: true, archivedMode: false, activeSection: true, hasHistory: false, isSearching: false
        ))
        XCTAssertTrue(CliSessionOutline.isBranchClosed(
            manualFolded: nil, recentMode: true, archivedMode: false, activeSection: false, hasHistory: true, isSearching: false
        ))

        // Directory mode keeps legacy behavior: ordinary branches open, completed history runs folded unless active.
        XCTAssertFalse(CliSessionOutline.isBranchClosed(
            manualFolded: nil, recentMode: false, archivedMode: false, activeSection: false, hasHistory: false, isSearching: false
        ))
        XCTAssertTrue(CliSessionOutline.isBranchClosed(
            manualFolded: nil, recentMode: false, archivedMode: false, activeSection: false, hasHistory: true, isSearching: false
        ))
        XCTAssertFalse(CliSessionOutline.isBranchClosed(
            manualFolded: nil, recentMode: false, archivedMode: false, activeSection: true, hasHistory: true, isSearching: false
        ))

        // Archived mode keeps legacy behavior (expanded by default) even when recentMode is true.
        XCTAssertFalse(CliSessionOutline.isBranchClosed(
            manualFolded: nil, recentMode: true, archivedMode: true, activeSection: false, hasHistory: true, isSearching: false
        ))
        XCTAssertFalse(CliSessionOutline.isBranchClosed(
            manualFolded: nil, recentMode: false, archivedMode: true, activeSection: false, hasHistory: true, isSearching: false
        ))

        // Manual user choices always take precedence when not searching.
        XCTAssertFalse(CliSessionOutline.isBranchClosed(
            manualFolded: false, recentMode: true, archivedMode: false, activeSection: false, hasHistory: true, isSearching: false
        ))
        XCTAssertTrue(CliSessionOutline.isBranchClosed(
            manualFolded: true, recentMode: false, archivedMode: false, activeSection: true, hasHistory: false, isSearching: false
        ))
        XCTAssertTrue(CliSessionOutline.isBranchClosed(
            manualFolded: true, recentMode: true, archivedMode: true, activeSection: false, hasHistory: false, isSearching: false
        ))

        // Search always expands branches, overriding both mode defaults and manual collapse.
        XCTAssertFalse(CliSessionOutline.isBranchClosed(
            manualFolded: nil, recentMode: true, archivedMode: false, activeSection: false, hasHistory: false, isSearching: true
        ))
        XCTAssertFalse(CliSessionOutline.isBranchClosed(
            manualFolded: true, recentMode: true, archivedMode: false, activeSection: false, hasHistory: true, isSearching: true
        ))
        XCTAssertFalse(CliSessionOutline.isBranchClosed(
            manualFolded: true, recentMode: false, archivedMode: false, activeSection: false, hasHistory: true, isSearching: true
        ))
    }

    func testRecentOutlineHidesChildrenByDefaultAndExpandsOnManualOpenOrSearch() {
        let parents = ["child-a": "root-1", "child-b": "root-1", "grandchild": "child-a"]
        let allKeys: Set<String> = ["root-1", "child-a", "child-b", "grandchild", "root-2"]
        let ranked = ["grandchild", "child-b", "root-1", "root-2"]

        // Default Recent mode: only roots are visible; root keeps its direct child count.
        let collapsed = CliSessionOutline.rows(
            ranked: ranked,
            eligible: allKeys,
            parent: { parents[$0] },
            closed: { _ in
                CliSessionOutline.isBranchClosed(
                    manualFolded: nil, recentMode: true, archivedMode: false, isSearching: false
                )
            }
        )
        XCTAssertEqual(collapsed.map(\.id), ["root-1", "root-2"])
        XCTAssertEqual(collapsed.first?.childCount, 2)

        // Manually expanding root-1 (e.g. clicking count pill or creating a fork) shows direct children only.
        let manual: [String: Bool] = ["root-1": false]
        let rootExpanded = CliSessionOutline.rows(
            ranked: ranked,
            eligible: allKeys,
            parent: { parents[$0] },
            closed: { key in
                CliSessionOutline.isBranchClosed(
                    manualFolded: manual[key], recentMode: true, archivedMode: false, isSearching: false
                )
            }
        )
        XCTAssertEqual(rootExpanded.map(\.id), ["root-1", "child-a", "child-b", "root-2"])
        XCTAssertEqual(rootExpanded[1].childCount, 1)

        // Searching expands the full matching path even if root-1 was manually collapsed.
        let searching = CliSessionOutline.rows(
            ranked: ["grandchild"],
            eligible: allKeys,
            parent: { parents[$0] },
            closed: { key in
                CliSessionOutline.isBranchClosed(
                    manualFolded: key == "root-1" ? true : nil, recentMode: true, archivedMode: false, isSearching: true
                )
            }
        )
        XCTAssertEqual(searching.map(\.id), ["root-1", "child-a", "grandchild"])
    }
}
