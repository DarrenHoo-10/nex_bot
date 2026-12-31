import XCTest
@testable import NexClientKit

final class CliWorkerHistoryTests: XCTestCase {
    private final class AtomicCounter: @unchecked Sendable {
        private let lock = NSLock()
        private var value = 0
        func next() -> Int {
            lock.withLock {
                value += 1
                return value
            }
        }
    }

    func testPreviewSendsExactContractDeduplicatesAndSortsNewestFirst() async throws {
        let core = StubCore()
        core.handle { req in
            XCTAssertEqual(req.method, "POST")
            XCTAssertEqual(req.path, "/api/cli-agents/sessions/worker-history")
            XCTAssertEqual(req.json["action"] as? String, "preview")
            return .json([
                "items": [
                    ["key": "d1:codex:old", "title": "Old", "engine": "codex", "lastActivityAt": 100, "archived": false],
                    ["key": "d1:claude:new", "title": "New", "engine": "claude", "lastActivityAt": 300, "archived": true],
                    ["key": "d1:codex:old", "title": "Dup", "engine": "codex", "lastActivityAt": 50, "archived": true],
                    ["key": "", "title": "Bad", "engine": "codex", "lastActivityAt": 400, "archived": false],
                    ["key": "d1:custom:x", "title": "Custom", "engine": "custom-cli", "lastActivityAt": 200, "archived": false],
                ]
            ])
        }

        let items = try await core.client().cliPreviewWorkerHistory()
        XCTAssertEqual(items.map(\.key), ["d1:claude:new", "d1:custom:x", "d1:codex:old"])
        XCTAssertEqual(items[0].engineLabel, "Claude Code")
        XCTAssertEqual(items[1].engineLabel, "custom-cli")
        XCTAssertNil(items[1].parsedEngine)
    }

    func testApplyInBatchesChunksAtFiftyAndAggregatesPartialFailures() async throws {
        let core = StubCore()
        let counter = AtomicCounter()
        core.handle { req in
            XCTAssertEqual(req.method, "POST")
            XCTAssertEqual(req.path, "/api/cli-agents/sessions/worker-history")
            XCTAssertEqual(req.json["action"] as? String, "archive")
            let rawItems = req.json["items"] as? [[String: Any]] ?? []
            let batchIndex = counter.next()
            XCTAssertLessThanOrEqual(rawItems.count, CliWorkerHistory.maxBatchSize)
            let keys = rawItems.compactMap { $0["key"] as? String }
            if batchIndex == 2 {
                return .json(["succeeded": Array(keys.dropLast()), "failed": Array(keys.suffix(1))])
            }
            return .json(["succeeded": keys, "failed": []])
        }

        let targets = (0..<120).map { CliWorkerHistoryTarget(key: "d1:codex:w\($0)", lastActivityAt: 10_000 + $0) }
        let outcome = try await core.client().cliApplyWorkerHistory(action: .archive, items: targets)
        let batchSizes = core.recorded("/api/cli-agents/sessions/worker-history")
            .map { ($0.json["items"] as? [[String: Any]] ?? []).count }
        XCTAssertEqual(batchSizes, [50, 50, 20])
        XCTAssertEqual(outcome.succeeded.count, 119)
        XCTAssertEqual(outcome.failed, ["d1:codex:w99"])
        XCTAssertNil(outcome.errorMessage)
    }

    func testApplyInBatchesPreservesEarlierSuccessWhenLaterChunkFails() async throws {
        let core = StubCore()
        let counter = AtomicCounter()
        core.handle { req in
            let current = counter.next()
            let rawItems = req.json["items"] as? [[String: Any]] ?? []
            let keys = rawItems.compactMap { $0["key"] as? String }
            if current == 1 {
                return .json(["succeeded": keys, "failed": []])
            }
            return .json(["error": "上游不可用"], status: 502)
        }

        let targets = (0..<70).map { CliWorkerHistoryTarget(key: "d1:claude:w\($0)", lastActivityAt: 20_000 + $0) }
        let outcome = try await core.client().cliApplyWorkerHistory(action: .restore, items: targets)
        XCTAssertEqual(outcome.succeeded.count, 50)
        XCTAssertEqual(outcome.failed.count, 20)
        XCTAssertEqual(outcome.errorMessage, "上游不可用")
    }

    func testSelectionReconciliationFilteringAndUnsupportedDetection() {
        let items = [
            CliWorkerHistoryItem(key: "d1:codex:ok", title: "OK", engine: "codex", lastActivityAt: 300, archived: true),
            CliWorkerHistoryItem(key: "d1:codex:fail", title: "Fail", engine: "codex", lastActivityAt: 200, archived: false),
            CliWorkerHistoryItem(key: "d1:codex:other", title: "Other", engine: "codex", lastActivityAt: 100, archived: true),
        ]
        XCTAssertEqual(CliWorkerHistory.counts(in: items).total, 3)
        XCTAssertEqual(CliWorkerHistory.counts(in: items).unarchived, 1)
        XCTAssertEqual(CliWorkerHistory.counts(in: items).archived, 2)
        XCTAssertEqual(CliWorkerHistory.filter(items, by: .unarchived).map(\.key), ["d1:codex:fail"])
        XCTAssertEqual(CliWorkerHistory.filter(items, by: .archived).map(\.key), ["d1:codex:ok", "d1:codex:other"])

        let next = CliWorkerHistory.reconcileSelection(
            current: ["d1:codex:ok", "d1:codex:fail", "d1:codex:other", "d1:codex:gone"],
            succeeded: ["d1:codex:ok"],
            failed: ["d1:codex:fail"],
            refreshedItems: items
        )
        XCTAssertEqual(next, ["d1:codex:fail", "d1:codex:other"])

        XCTAssertTrue(CliWorkerHistory.isUnsupported(CoreError(kind: .http, message: "Not Found", status: 404)))
        XCTAssertFalse(CliWorkerHistory.isUnsupported(CoreError(kind: .http, message: "Not Found", status: 404, code: "not_found")))
    }

    func testLabelsFollowLocale() {
        XCTAssertEqual(CliWorkerHistoryLabels.forLocale(Locale(identifier: "zh_CN")).entry, "整理历史工人会话")
        XCTAssertEqual(CliWorkerHistoryLabels.forLocale(Locale(identifier: "zh_TW")).entry, "整理歷史工人工作階段")
        XCTAssertEqual(CliWorkerHistoryLabels.forLocale(Locale(identifier: "en_US")).entry, "Organize historical worker sessions")
    }
}
