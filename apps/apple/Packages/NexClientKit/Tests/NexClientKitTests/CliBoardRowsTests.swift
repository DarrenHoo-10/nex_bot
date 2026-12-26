import XCTest
@testable import NexClientKit

final class CliBoardRowsTests: XCTestCase {
    private let key = "d:codex:a"

    private var decision: CliBoardWaitingItem {
        CliBoardWaitingItem(id: "q", sessionKey: key, kind: .decide, text: "继续吗？", dispatchId: "d")
    }

    private var board: CliBoard {
        CliBoard(dispatches: [
            CliBoardDispatch(id: "d", botId: "b", botName: "助手", sessionKey: key, title: "整理", status: .needsUser, teamRunId: "legacy")
        ], runs: [
            CliBoardRun(id: "r", dispatchId: "d", leadKey: key),
            CliBoardRun(id: "legacy", leadKey: key),
            CliBoardRun(id: "other", dispatchId: "d", leadKey: "d:codex:b"),
            CliBoardRun(id: "past", dispatchId: "d", leadKey: key, status: .finished)
        ], waiting: [decision])
    }

    func testGroupsOnlyRealDecisionsAndRunsFromTheSameTab() {
        let rows = CliBoardRows(board, tab: .open, snoozed: [:], now: 0)
        XCTAssertEqual(rows.waiting, [decision])
        XCTAssertEqual(rows.decisionDispatches["q"]?.id, "d")
        XCTAssertEqual(rows.linkedRuns["d"]?.map(\.id), ["r"])
        XCTAssertEqual(rows.runs.map(\.id), ["legacy", "other"])
        XCTAssertTrue(rows.dispatches.isEmpty)
        let ended = CliBoardRows(board, tab: .ended, snoozed: [:], now: 0)
        XCTAssertEqual(ended.runs.map(\.id), ["past"])
        XCTAssertTrue(ended.waiting.isEmpty)
    }

    func testChangedQuestionAndExpiredSnoozeReturnToWaiting() {
        let saved = CliBoardWaitingSnooze.snooze(decision, in: [:], now: 10, durationMs: 10)
        let later = CliBoardRows(board, tab: .open, snoozed: saved, now: 19)
        XCTAssertEqual(later.later, [decision])
        XCTAssertTrue(later.waiting.isEmpty && later.dispatches.isEmpty)
        XCTAssertEqual(CliBoardRows(board, tab: .open, snoozed: saved, now: 20).waiting, [decision])
        var edited = board
        edited.waiting[0].text = "允许访问吗？"
        XCTAssertTrue(CliBoardRows(edited, tab: .open, snoozed: saved, now: 12).later.isEmpty)
    }

    func testDispatchSurvivesAbsentOrOccupiedWaitingRow() {
        var changed = board
        changed.waiting = []
        XCTAssertEqual(CliBoardRows(changed, tab: .open, snoozed: [:], now: 0).dispatches.map(\.id), ["d"])
        changed.waiting = [.init(id: "request:p", sessionKey: key, kind: .request, text: "审批")]
        XCTAssertEqual(CliBoardRows(changed, tab: .open, snoozed: [:], now: 0).dispatches.map(\.id), ["d"])
    }

    func testDoNotOfferActionsForAnUnrelatedDispatch() {
        var changed = board
        changed.waiting[0].sessionKey = "d:codex:b"
        let rows = CliBoardRows(changed, tab: .open, snoozed: [:], now: 0)
        XCTAssertTrue(rows.decisionDispatches.isEmpty)
        XCTAssertEqual(rows.dispatches.map(\.id), ["d"])
    }

    func testFailureTakesPriorityAndCancelledIsNotSuccessful() {
        let run = CliBoardRun(id: "r", leadKey: key, tasks: [
            CliBoardTask(id: "a", title: "读取", status: .succeeded),
            CliBoardTask(id: "b", title: "校验", status: .running),
            CliBoardTask(id: "c", title: "导出", status: .blocked),
            CliBoardTask(id: "d", title: "通知", status: .cancelled)
        ])
        XCTAssertEqual(run.focusTask?.id, "c")
        XCTAssertEqual(run.succeededCount, 1)
    }
}
