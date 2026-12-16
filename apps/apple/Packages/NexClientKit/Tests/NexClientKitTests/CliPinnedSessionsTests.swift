import XCTest
@testable import NexClientKit

// Agent area phase 3 (macOS): pure pin list logic (cap 3, evict oldest, dedupe, prune missing, hide main, UserDefaults).
final class CliPinnedSessionsTests: XCTestCase {
    func testPinDeduplicatesAndEvictsOldestAtLimit() {
        var pinned: [CliSessionKey] = []
        pinned = CliPinnedSessions.pin("d1:claude:a", in: pinned)
        pinned = CliPinnedSessions.pin("d1:claude:b", in: pinned)
        pinned = CliPinnedSessions.pin("d1:claude:c", in: pinned)
        XCTAssertEqual(pinned, ["d1:claude:a", "d1:claude:b", "d1:claude:c"])

        // Re-pinning an existing key keeps order and does not evict anything.
        pinned = CliPinnedSessions.pin("d1:claude:a", in: pinned)
        XCTAssertEqual(pinned, ["d1:claude:a", "d1:claude:b", "d1:claude:c"])

        // Pinning a 4th key evicts the oldest ("a").
        pinned = CliPinnedSessions.pin("d1:claude:d", in: pinned)
        XCTAssertEqual(pinned, ["d1:claude:b", "d1:claude:c", "d1:claude:d"])

        // Empty and launch keys are ignored.
        XCTAssertEqual(CliPinnedSessions.pin("", in: pinned), pinned)
        XCTAssertEqual(CliPinnedSessions.pin("   ", in: pinned), pinned)
        XCTAssertEqual(CliPinnedSessions.pin("d1:claude:\(CliLaunches.keyPrefix)temp1", in: pinned), pinned)
    }

    func testUnpinAndPruneMissingSessions() {
        let initial = ["d1:claude:a", "d1:claude:b", "d1:claude:c"]
        XCTAssertEqual(CliPinnedSessions.unpin("d1:claude:b", from: initial), ["d1:claude:a", "d1:claude:c"])
        XCTAssertEqual(CliPinnedSessions.unpin("d1:claude:missing", from: initial), initial)

        let pruned = CliPinnedSessions.prune(
            ["d1:claude:gone", "d1:claude:b", "d1:claude:b", "d1:claude:c", "d1:claude:\(CliLaunches.keyPrefix)x"],
            existing: Set(["d1:claude:b", "d1:claude:c", "d1:claude:other"])
        )
        XCTAssertEqual(pruned, ["d1:claude:b", "d1:claude:c"])
    }

    func testVisibleHidesMainSessionAndResolvesActiveTab() {
        let pinned = ["d1:claude:a", "d1:claude:b", "d1:claude:c"]
        XCTAssertEqual(CliPinnedSessions.visible(pinned, excluding: "d1:claude:b"), ["d1:claude:a", "d1:claude:c"])
        XCTAssertEqual(CliPinnedSessions.visible(pinned, excluding: nil), pinned)
        XCTAssertEqual(CliPinnedSessions.visible(["d1:claude:a"], excluding: "d1:claude:a"), [])

        // Active stays when still visible; falls back to latest visible otherwise.
        let vis = ["d1:claude:a", "d1:claude:c"]
        XCTAssertEqual(CliPinnedSessions.resolveActive("d1:claude:a", in: vis), "d1:claude:a")
        XCTAssertEqual(CliPinnedSessions.resolveActive("d1:claude:b", in: vis), "d1:claude:c")
        XCTAssertEqual(CliPinnedSessions.resolveActive(nil, in: vis), "d1:claude:c")
        XCTAssertNil(CliPinnedSessions.resolveActive("d1:claude:a", in: []))
    }

    func testPersistenceRoundTripAndPruneOnLoad() throws {
        let suite = "CliPinnedSessionsTests-\(UUID().uuidString)"
        guard let defaults = UserDefaults(suiteName: suite) else {
            return XCTFail("failed to create isolated UserDefaults suite")
        }
        defer { defaults.removePersistentDomain(forName: suite) }

        XCTAssertEqual(CliPinnedSessions.load(from: defaults), [])

        CliPinnedSessions.save(["d1:claude:a", "d1:claude:b", "d1:claude:c", "d1:claude:d"], to: defaults)
        XCTAssertEqual(defaults.stringArray(forKey: CliPinnedSessions.storageKey), ["d1:claude:b", "d1:claude:c", "d1:claude:d"])
        XCTAssertEqual(CliPinnedSessions.load(from: defaults), ["d1:claude:b", "d1:claude:c", "d1:claude:d"])

        // Load with existing set drops sessions that no longer exist.
        let loaded = CliPinnedSessions.load(from: defaults, existing: Set(["d1:claude:c", "d1:claude:d"]))
        XCTAssertEqual(loaded, ["d1:claude:c", "d1:claude:d"])

        // Also supports JSON string payload (e.g. migrated or written as string).
        let jsonData = try JSONEncoder().encode(["d1:claude:x", "d1:claude:x", "d1:claude:y"])
        defaults.set(String(data: jsonData, encoding: .utf8), forKey: CliPinnedSessions.storageKey)
        XCTAssertEqual(CliPinnedSessions.load(from: defaults), ["d1:claude:x", "d1:claude:y"])

        // Saving empty clears key.
        CliPinnedSessions.save([], to: defaults)
        XCTAssertNil(defaults.object(forKey: CliPinnedSessions.storageKey))

        // Account-scoped storage keeps accounts isolated and rekey replaces in place.
        CliPinnedSessions.save(["d1:claude:a", "d1:claude:b"], to: defaults, scope: "acct-a")
        CliPinnedSessions.save(["d2:claude:x"], to: defaults, scope: "acct-b")
        XCTAssertEqual(CliPinnedSessions.load(from: defaults, scope: "acct-a"), ["d1:claude:a", "d1:claude:b"])
        XCTAssertEqual(CliPinnedSessions.load(from: defaults, scope: "acct-b"), ["d2:claude:x"])
        XCTAssertEqual(
            CliPinnedSessions.rekey(["d1:claude:a", "d1:claude:b", "d1:claude:c"], from: "d1:claude:b", to: "d1:claude:b2"),
            ["d1:claude:a", "d1:claude:b2", "d1:claude:c"]
        )
        XCTAssertEqual(
            CliPinnedSessions.rekey(["d1:claude:a", "d1:claude:b"], from: "d1:claude:b", to: "d1:claude:a"),
            ["d1:claude:a"]
        )
    }
}
