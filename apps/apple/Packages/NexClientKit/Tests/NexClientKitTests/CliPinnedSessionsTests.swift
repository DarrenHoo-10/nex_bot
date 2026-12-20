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

    func testLegacyMigrationPreservesAccountAPinsWhenAccountBOpensFirst() {
        let suite = "CliPinnedSessionsTests-\(UUID().uuidString)"
        guard let defaults = UserDefaults(suiteName: suite) else {
            return XCTFail("failed to create isolated UserDefaults suite")
        }
        defer { defaults.removePersistentDomain(forName: suite) }

        // Legacy global pins belong to account A.
        defaults.set(["d1:claude:a1", "d1:claude:a2"], forKey: CliPinnedSessions.storageKey)

        // Account B loads and confirms its own sessions first: A's legacy pins must stay untouched.
        XCTAssertEqual(CliPinnedSessions.load(from: defaults, scope: "acct-b"), [])
        XCTAssertEqual(defaults.stringArray(forKey: CliPinnedSessions.storageKey), ["d1:claude:a1", "d1:claude:a2"])

        let bReconciled = CliPinnedSessions.reconcile(
            [],
            in: defaults,
            scope: "acct-b",
            existing: Set(["d2:claude:b1"])
        )
        XCTAssertEqual(bReconciled, [])
        XCTAssertNil(defaults.object(forKey: CliPinnedSessions.storageKey(scope: "acct-b")))
        XCTAssertEqual(defaults.stringArray(forKey: CliPinnedSessions.storageKey), ["d1:claude:a1", "d1:claude:a2"])

        // Switching back to account A recovers its legacy pins and removes the now-empty legacy key.
        XCTAssertEqual(CliPinnedSessions.load(from: defaults, scope: "acct-a"), [])
        let aReconciled = CliPinnedSessions.reconcile(
            [],
            in: defaults,
            scope: "acct-a",
            existing: Set(["d1:claude:a1", "d1:claude:a2", "d1:claude:a3"])
        )
        XCTAssertEqual(aReconciled, ["d1:claude:a1", "d1:claude:a2"])
        XCTAssertEqual(CliPinnedSessions.load(from: defaults, scope: "acct-a"), ["d1:claude:a1", "d1:claude:a2"])
        XCTAssertNil(defaults.object(forKey: CliPinnedSessions.storageKey))
    }

    func testLegacyMigrationSplitsMixedAccountPinsAndMergesWithoutOverwriting() throws {
        let suite = "CliPinnedSessionsTests-\(UUID().uuidString)"
        guard let defaults = UserDefaults(suiteName: suite) else {
            return XCTFail("failed to create isolated UserDefaults suite")
        }
        defer { defaults.removePersistentDomain(forName: suite) }

        // Legacy key holds mixed pins for both account A and account B (JSON-encoded string format).
        let mixedPayload = try JSONEncoder().encode([
            "d1:claude:a1", "d2:claude:b1", "d1:claude:a2", "d2:claude:b2",
        ])
        defaults.set(String(data: mixedPayload, encoding: .utf8), forKey: CliPinnedSessions.storageKey)

        // Account B already has a scoped pin; migration merges B's legacy pins without overwriting it.
        CliPinnedSessions.save(["d2:claude:b3"], to: defaults, scope: "acct-b")
        let bCurrent = CliPinnedSessions.load(from: defaults, scope: "acct-b")
        let bMerged = CliPinnedSessions.reconcile(
            bCurrent,
            in: defaults,
            scope: "acct-b",
            existing: Set(["d2:claude:b1", "d2:claude:b2", "d2:claude:b3"])
        )
        XCTAssertEqual(bMerged, ["d2:claude:b1", "d2:claude:b2", "d2:claude:b3"])
        XCTAssertEqual(CliPinnedSessions.load(from: defaults, scope: "acct-b"), ["d2:claude:b1", "d2:claude:b2", "d2:claude:b3"])
        // Account A's unclaimed pins remain in legacy storage.
        XCTAssertEqual(defaults.stringArray(forKey: CliPinnedSessions.storageKey), ["d1:claude:a1", "d1:claude:a2"])

        // Account A also already has scoped pins (including overlap a2 and a stale entry); stale entry prunes and legacy merges.
        CliPinnedSessions.save(["d1:claude:stale", "d1:claude:a2", "d1:claude:a3"], to: defaults, scope: "acct-a")
        let aCurrent = CliPinnedSessions.load(from: defaults, scope: "acct-a")
        let aMerged = CliPinnedSessions.reconcile(
            aCurrent,
            in: defaults,
            scope: "acct-a",
            existing: Set(["d1:claude:a1", "d1:claude:a2", "d1:claude:a3"])
        )
        XCTAssertEqual(aMerged, ["d1:claude:a1", "d1:claude:a2", "d1:claude:a3"])
        XCTAssertEqual(CliPinnedSessions.load(from: defaults, scope: "acct-a"), ["d1:claude:a1", "d1:claude:a2", "d1:claude:a3"])
        XCTAssertNil(defaults.object(forKey: CliPinnedSessions.storageKey))

        // Full scoped list is not overwritten by legacy pins, while claimed legacy keys are still removed.
        defaults.set(["d1:claude:a1"], forKey: CliPinnedSessions.storageKey)
        CliPinnedSessions.save(["d1:claude:a2", "d1:claude:a3", "d1:claude:a4"], to: defaults, scope: "acct-a")
        let keptFull = CliPinnedSessions.migrateLegacy(
            in: defaults,
            scope: "acct-a",
            existing: Set(["d1:claude:a1", "d1:claude:a2", "d1:claude:a3", "d1:claude:a4"])
        )
        XCTAssertEqual(keptFull, ["d1:claude:a2", "d1:claude:a3", "d1:claude:a4"])
        XCTAssertNil(defaults.object(forKey: CliPinnedSessions.storageKey))
    }

    @MainActor
    func testFailedArchiveDeleteAndHideRollbackKeepPinnedSessionsWhileConfirmedMutationsPrune() async throws {
        let suite = "CliPinnedSessionsTests-\(UUID().uuidString)"
        guard let defaults = UserDefaults(suiteName: suite) else {
            return XCTFail("failed to create isolated UserDefaults suite")
        }
        defer { defaults.removePersistentDomain(forName: suite) }

        let key1 = "d1:claude:s1"
        let key2 = "d1:claude:s2"

        final class MockState: @unchecked Sendable {
            private let lock = NSLock()
            var sessions: [[String: Any]]
            var archiveStatus = 500
            var deleteStatus = 500
            var hideStatus = 500
            var release: AsyncStream<Void>?

            init(sessions: [[String: Any]]) {
                self.sessions = sessions
            }

            func update(_ body: (MockState) -> Void) {
                lock.withLock { body(self) }
            }

            func snapshot() -> (sessions: [[String: Any]], archiveStatus: Int, deleteStatus: Int, hideStatus: Int, release: AsyncStream<Void>?) {
                lock.withLock { (sessions, archiveStatus, deleteStatus, hideStatus, release) }
            }
        }

        let mockState = MockState(sessions: [
            cliSessionJSON(key1, title: "会话一"),
            cliSessionJSON(key2, title: "会话二"),
        ])

        let core = StubCore()
        core.handle { request in
            let snap = mockState.snapshot()
            switch request.path {
            case "/api/cli-agents":
                let device: [String: Any] = [
                    "id": "d1", "name": "Mac", "online": true,
                    "cliAgents": ["engines": ["claude"], "features": ["sessionManage"]],
                ]
                return .json(["devices": [device], "sessions": snap.sessions, "requests": [], "workbench": [], "teams": []])
            case "/api/cli-agents/sessions/archive":
                var res: StubResponse = snap.archiveStatus == 200
                    ? .json(["ok": true])
                    : .json(["error": "归档失败"], status: snap.archiveStatus)
                res.release = snap.release
                return res
            case "/api/cli-agents/sessions/delete":
                var res: StubResponse = snap.deleteStatus == 200
                    ? .json(["ok": true])
                    : .json(["error": "删除失败"], status: snap.deleteStatus)
                res.release = snap.release
                return res
            case "/api/cli-agents/hide":
                var res: StubResponse = snap.hideStatus == 200
                    ? .json(["ok": true])
                    : .json(["error": "隐藏失败"], status: snap.hideStatus)
                res.release = snap.release
                return res
            default:
                return .json(["ok": true])
            }
        }

        let model = CliAgentsModel(client: { core.client() }, defaults: defaults)
        await model.refresh()
        XCTAssertTrue(model.loaded)

        let scope = "acct-a"
        CliPinnedSessions.save([key1, key2], to: defaults, scope: scope)
        var pinned = CliPinnedSessions.load(from: defaults, scope: scope)
        let session1 = try XCTUnwrap(model.sessions.first { $0.key == key1 })
        let session2 = try XCTUnwrap(model.sessions.first { $0.key == key2 })

        // 1. Archive failure: temporarily hidden during in-flight request, never pruned from persistence, restored after failure.
        do {
            var releaseArchive: AsyncStream<Void>.Continuation!
            let stream = AsyncStream<Void> { releaseArchive = $0 }
            mockState.update {
                $0.archiveStatus = 409
                $0.release = stream
            }
            let task = Task { try await model.archiveWorkbenchSession(session1, archived: true) }
            for _ in 0..<50 where !model.pendingRemovalKeys.contains(key1) {
                try await Task.sleep(for: .milliseconds(5))
            }
            XCTAssertTrue(model.pendingRemovalKeys.contains(key1))
            XCTAssertFalse(model.visiblePinnableSessionKeys.contains(key1), "in-flight archive hides session from display")
            XCTAssertTrue(model.authoritativePinnableSessionKeys.contains(key1), "in-flight archive must not remove authoritative key")

            pinned = CliPinnedSessions.reconcile(pinned, in: defaults, scope: scope, existing: model.authoritativePinnableSessionKeys)
            XCTAssertEqual(pinned, [key1, key2])
            XCTAssertEqual(CliPinnedSessions.load(from: defaults, scope: scope), [key1, key2])

            releaseArchive.yield()
            releaseArchive.finish()
            do {
                try await task.value
                XCTFail("expected archive failure")
            } catch {}

            // Let the failure-triggered background refresh settle before the next step.
            for _ in 0..<50 where core.recorded("/api/cli-agents").count < 2 {
                try await Task.sleep(for: .milliseconds(5))
            }
            await Task.yield()

            XCTAssertFalse(model.pendingRemovalKeys.contains(key1))
            XCTAssertTrue(model.visiblePinnableSessionKeys.contains(key1), "failed archive restores display")
            XCTAssertTrue(model.authoritativePinnableSessionKeys.contains(key1))
            pinned = CliPinnedSessions.reconcile(pinned, in: defaults, scope: scope, existing: model.authoritativePinnableSessionKeys)
            XCTAssertEqual(pinned, [key1, key2])
            XCTAssertEqual(CliPinnedSessions.load(from: defaults, scope: scope), [key1, key2])
        }

        // 2. Delete failure: temporarily hidden during in-flight request, kept in persistence after failure.
        do {
            var releaseDelete: AsyncStream<Void>.Continuation!
            let stream = AsyncStream<Void> { releaseDelete = $0 }
            mockState.update {
                $0.deleteStatus = 500
                $0.release = stream
            }
            let task = Task { try await model.deleteWorkbenchSession(session1) }
            for _ in 0..<50 where !model.pendingRemovalKeys.contains(key1) {
                try await Task.sleep(for: .milliseconds(5))
            }
            XCTAssertTrue(model.pendingRemovalKeys.contains(key1))
            XCTAssertFalse(model.visiblePinnableSessionKeys.contains(key1))
            XCTAssertTrue(model.authoritativePinnableSessionKeys.contains(key1))

            pinned = CliPinnedSessions.reconcile(pinned, in: defaults, scope: scope, existing: model.authoritativePinnableSessionKeys)
            XCTAssertEqual(pinned, [key1, key2])

            releaseDelete.yield()
            releaseDelete.finish()
            do {
                try await task.value
                XCTFail("expected delete failure")
            } catch {}

            // Let the failure-triggered background refresh settle before starting the optimistic hide test.
            for _ in 0..<50 where core.recorded("/api/cli-agents").count < 3 {
                try await Task.sleep(for: .milliseconds(5))
            }
            await Task.yield()

            XCTAssertFalse(model.pendingRemovalKeys.contains(key1))
            XCTAssertTrue(model.visiblePinnableSessionKeys.contains(key1))
            XCTAssertTrue(model.authoritativePinnableSessionKeys.contains(key1))
            pinned = CliPinnedSessions.reconcile(pinned, in: defaults, scope: scope, existing: model.authoritativePinnableSessionKeys)
            XCTAssertEqual(pinned, [key1, key2])
            XCTAssertEqual(CliPinnedSessions.load(from: defaults, scope: scope), [key1, key2])
        }

        // 3. Optimistic hide error rollback: hidden from display in flight, rolled back on error, pin kept.
        do {
            var releaseHide: AsyncStream<Void>.Continuation!
            let stream = AsyncStream<Void> { releaseHide = $0 }
            mockState.update {
                $0.hideStatus = 500
                $0.release = stream
            }
            let task = Task { try await model.setHidden([key1], true) }
            for _ in 0..<50 where core.recorded("/api/cli-agents/hide").isEmpty {
                try await Task.sleep(for: .milliseconds(5))
            }
            XCTAssertFalse(model.visiblePinnableSessionKeys.contains(key1), "optimistic hide hides session from display")
            XCTAssertTrue(model.authoritativePinnableSessionKeys.contains(key1), "unconfirmed optimistic hide must not prune persistence")

            pinned = CliPinnedSessions.reconcile(pinned, in: defaults, scope: scope, existing: model.authoritativePinnableSessionKeys)
            XCTAssertEqual(pinned, [key1, key2])

            releaseHide.yield()
            releaseHide.finish()
            do {
                try await task.value
                XCTFail("expected hide failure")
            } catch {}

            XCTAssertTrue(model.visiblePinnableSessionKeys.contains(key1), "rolled-back hide restores display")
            XCTAssertTrue(model.authoritativePinnableSessionKeys.contains(key1))
            pinned = CliPinnedSessions.reconcile(pinned, in: defaults, scope: scope, existing: model.authoritativePinnableSessionKeys)
            XCTAssertEqual(pinned, [key1, key2])
            XCTAssertEqual(CliPinnedSessions.load(from: defaults, scope: scope), [key1, key2])
        }

        // 4. Confirmed archive and confirmed delete permanently unpin.
        mockState.update {
            $0.archiveStatus = 200
            $0.release = nil
            $0.sessions = [
                cliSessionJSON(key1, archived: true, title: "会话一"),
                cliSessionJSON(key2, title: "会话二"),
            ]
        }
        try await model.archiveWorkbenchSession(session1, archived: true)
        XCTAssertFalse(model.authoritativePinnableSessionKeys.contains(key1))
        pinned = CliPinnedSessions.reconcile(pinned, in: defaults, scope: scope, existing: model.authoritativePinnableSessionKeys)
        XCTAssertEqual(pinned, [key2])
        XCTAssertEqual(CliPinnedSessions.load(from: defaults, scope: scope), [key2])

        mockState.update {
            $0.deleteStatus = 200
            $0.release = nil
            $0.sessions = [
                cliSessionJSON(key1, archived: true, title: "会话一"),
            ]
        }
        try await model.deleteWorkbenchSession(session2)
        XCTAssertFalse(model.authoritativePinnableSessionKeys.contains(key2))
        pinned = CliPinnedSessions.reconcile(pinned, in: defaults, scope: scope, existing: model.authoritativePinnableSessionKeys)
        XCTAssertEqual(pinned, [])
        XCTAssertNil(defaults.object(forKey: CliPinnedSessions.storageKey(scope: scope)))
    }
}
