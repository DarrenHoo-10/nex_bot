import XCTest
@testable import NexClientKit

final class CliBoardRowsTests: XCTestCase {
    private let key = "d:codex:a"

    func testShortHeadingsKeepOriginalTitlesForExpandedDetails() throws {
        let json = #"{"id":"r","leadKey":"d:codex:a","title":"请帮我检查两端的交互问题，参考操作录屏","shortTitle":"检查两端交互","status":"finished","tasks":[],"createdAt":10,"updatedAt":20}"#
        let run = try JSONDecoder().decode(CliBoardRun.self, from: Data(json.utf8))
        XCTAssertEqual(run.shortTitle, "检查两端交互")
        XCTAssertTrue(run.title.contains("操作录屏"))
        var session = CliSession(key: key, deviceId: "d", engine: .codex, nativeId: "a", cwd: "/", title: run.title)
        XCTAssertEqual(CliSessions.title(session), run.title)
        session.shortTitle = run.shortTitle
        let decoded = try JSONDecoder().decode(CliSession.self, from: JSONEncoder().encode(session))
        XCTAssertEqual(CliSessions.title(decoded), "检查两端交互")
        XCTAssertEqual(decoded.title, session.title)
    }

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
        XCTAssertEqual(board.openCount, 3)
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

    func testSettledRunIsNotNecessarilySuccessful() {
        var run = CliBoardRun(id: "r", leadKey: key, status: .finished)
        XCTAssertEqual(run.activityLabel, "已结束")
        XCTAssertNil(run.resultLine)
        run.tasks = [CliBoardTask(id: "a", title: "读取", status: .succeeded)]
        XCTAssertEqual(run.activityLabel, "已完成")
        run.tasks.append(CliBoardTask(id: "b", title: "校验", status: .failed, sessionKey: nil))
        XCTAssertEqual(run.activityLabel, "已结束")
        XCTAssertEqual(run.resultLine, "1 成功 · 1 失败")
        XCTAssertTrue(run.hasObstacles)
        run.status = .cancelled
        XCTAssertEqual(run.activityLabel, "已取消")
        run.status = .paused
        run.tasks.append(CliBoardTask(id: "c", title: "导出", status: .ready))
        XCTAssertEqual(run.resultLine, "1/3 成功 · 1 失败 · 1 等待中")
    }

    func testBadgeRequiresBothDispatchAndLeadIdentity() throws {
        let data = Data(#"{"id":"r","dispatchId":"d","leadKey":"d:codex:a","status":"active"}"#.utf8)
        let owned = try JSONDecoder().decode(CliTeamRunView.self, from: data)
        let attention = CliAttentionSnapshot(sessions: [
            CliAttentionView(key: key, phase: .dispatched, rank: 31, counted: false, since: 1,
                             dispatch: CliAttentionDispatch(id: "d", botId: "b", title: "整理", status: .running))
        ], needsYou: 0, unread: 0)
        XCTAssertEqual(CliBoard.openBadgeCount(attention: attention, teams: [owned]), 1)
        let other = CliTeamRunView(id: "r2", dispatchId: "d", leadKey: "d:codex:b")
        let reuse = CliTeamRunView(id: "r3", dispatchId: "previous", leadKey: key)
        XCTAssertEqual(CliBoard.openBadgeCount(attention: attention, teams: [owned, other, reuse]), 3)
    }
}
