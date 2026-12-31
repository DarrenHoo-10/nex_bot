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

    func testSplitLiveFixesPinnedOrderWaitingFirstAndIgnoresLastActivityAt() {
        let runOlder = CliSession(key: "d1:claude:r-old", deviceId: "d1", nativeId: "r-old", cwd: "/w", state: .running, lastActivityAt: 9000, createdAt: 100)
        let runNewer = CliSession(key: "d1:claude:r-new", deviceId: "d1", nativeId: "r-new", cwd: "/w", state: .running, lastActivityAt: 2000, createdAt: 300)
        let waitOlder = CliSession(key: "d1:claude:w-old", deviceId: "d1", nativeId: "w-old", cwd: "/w", state: .waiting, lastActivityAt: 1000, createdAt: 50)
        let idleRecent = CliSession(key: "d1:claude:i-rec", deviceId: "d1", nativeId: "i-rec", cwd: "/w", state: .idle, lastActivityAt: 8000, createdAt: 10)
        let idleEarlier = CliSession(key: "d1:claude:i-old", deviceId: "d1", nativeId: "i-old", cwd: "/w", state: .idle, lastActivityAt: 3000, createdAt: 500)
        let sessions = Dictionary([runOlder, runNewer, waitOlder, idleRecent, idleEarlier].map { ($0.key, $0) }, uniquingKeysWith: { a, _ in a })
        let ranked = [runOlder, idleRecent, idleEarlier, runNewer, waitOlder].map(\.key)
        let outline = CliSessionOutline.rows(ranked: ranked, eligible: Set(sessions.keys), parent: { _ in nil }, closed: { _ in false })

        let split = CliSessionOutline.splitLive(
            outline,
            isLive: { branch in branch.contains { sessions[$0.id]?.state == .running || sessions[$0.id]?.state == .waiting } },
            isWaiting: { branch in branch.contains { sessions[$0.id]?.state == .waiting } },
            precedes: { a, b in CliSessions.fixedOrderPrecedes(sessions[a]!, sessions[b]!) }
        )

        XCTAssertEqual(split?.pinnedRoots, 3)
        XCTAssertEqual(split?.unreadRoots, 0)
        XCTAssertEqual(split?.restRoots, 2)
        // Waiting first, then running by createdAt descending (ignoring runOlder's higher lastActivityAt).
        XCTAssertEqual(split?.pinned.map(\.id), ["d1:claude:w-old", "d1:claude:r-new", "d1:claude:r-old"])
        // Remaining idle sessions keep recency order from outline.
        XCTAssertEqual(split?.rest.map(\.id), ["d1:claude:i-rec", "d1:claude:i-old"])
    }

    func testSplitLiveSeparatesUnreadBetweenPinnedAndRead() {
        let running = CliSession(key: "d1:claude:run", deviceId: "d1", nativeId: "run", cwd: "/w", state: .running, lastActivityAt: 5000, createdAt: 100)
        let unreadNew = CliSession(key: "d1:claude:u-new", deviceId: "d1", nativeId: "u-new", cwd: "/w", state: .idle, lastActivityAt: 9000, createdAt: 50)
        let unreadOld = CliSession(key: "d1:claude:u-old", deviceId: "d1", nativeId: "u-old", cwd: "/w", state: .idle, lastActivityAt: 4000, createdAt: 200)
        let read = CliSession(key: "d1:claude:read", deviceId: "d1", nativeId: "read", cwd: "/w", state: .idle, lastActivityAt: 8000, createdAt: 300)
        let sessions = Dictionary([running, unreadNew, unreadOld, read].map { ($0.key, $0) }, uniquingKeysWith: { a, _ in a })
        let unreadKeys: Set<String> = [running.key, unreadNew.key, unreadOld.key]
        let outline = CliSessionOutline.rows(
            ranked: [unreadNew, read, running, unreadOld].map(\.key),
            eligible: Set(sessions.keys),
            parent: { _ in nil },
            closed: { _ in false }
        )

        let split = CliSessionOutline.splitLive(
            outline,
            isLive: { branch in branch.contains { sessions[$0.id]?.state == .running } },
            isWaiting: { _ in false },
            isUnread: { branch in branch.contains { unreadKeys.contains($0.id) } },
            precedes: { a, b in CliSessions.fixedOrderPrecedes(sessions[a]!, sessions[b]!) }
        )

        XCTAssertEqual(split?.pinnedRoots, 1)
        XCTAssertEqual(split?.unreadRoots, 2)
        XCTAssertEqual(split?.restRoots, 1)
        XCTAssertEqual(split?.pinned.map(\.id), [running.key])
        XCTAssertEqual(split?.unread.map(\.id), [unreadNew.key, unreadOld.key])
        XCTAssertEqual(split?.rest.map(\.id), [read.key])
    }
}
