import XCTest
@testable import NexClientKit

// Collaboration workers that ended without ever being used are hidden, as on Web.

final class CliTeamVisibilityTests: XCTestCase {
    private func worker(_ extra: String) throws -> CliTeamWorkerView {
        let json = #"{"id":"w1","runId":"r1","name":"agy-1","engine":"agy","status":"stopped""# + extra + "}"
        return try JSONDecoder().decode(CliTeamWorkerView.self, from: Data(json.utf8))
    }

    func testPendingRequestIsOptionalAndDecodesTerminalTrust() throws {
        XCTAssertNil(try worker("").pendingRequest)
        let current = try worker(#","pendingRequest":{"id":"q1","kind":"question","tool":"TerminalPrompt","summary":"Trust?","trust":true}"#)
        XCTAssertEqual(current.pendingRequest?.kind, .question)
        XCTAssertEqual(current.pendingRequest?.trust, true)
        let permission = try worker(#","pendingRequest":{"id":"p1","kind":"permission","tool":"Bash","summary":"读取项目文件"}"#)
        XCTAssertEqual(permission.pendingRequest?.summary, "读取项目文件")
        XCTAssertNil(permission.pendingRequest?.trust)
    }

    func testOptionalWorkerStats() throws {
        XCTAssertNil(try worker("").stats)
        let current = try worker(#","stats":{"elapsedMs":720000,"tokens":38000,"changes":{"files":5,"added":120,"removed":30}}"#)
        XCTAssertEqual(current.stats?.summary, "用时 12 分 · 38K token · 未提交 5 文件 +120/-30")
        XCTAssertEqual(try worker(#","stats":{"elapsedMs":12500}"#).stats?.summary, "用时 12 秒")
        XCTAssertNil(try worker(#","stats":{"tokens":"bad"}"#).stats)
    }

    func testUnusedStoppedWorkerIsHidden() throws {
        let unused = try worker(#","unused":true"#)
        XCTAssertTrue(unused.unused)
        XCTAssertFalse(unused.isVisible)
    }

    func testStoppedWorkerThatWorkedStaysVisible() throws {
        let worked = try worker("")
        XCTAssertFalse(worked.unused)
        XCTAssertTrue(worked.isVisible)
    }

    func testFailedWorkerStaysHidden() throws {
        let json = #"{"id":"w2","runId":"r1","name":"codex-1","engine":"codex","status":"failed"}"#
        let failed = try JSONDecoder().decode(CliTeamWorkerView.self, from: Data(json.utf8))
        XCTAssertFalse(failed.isVisible)
    }

    func testDispatchCardParsesSummaryFieldsAndPointerBody() throws {
        let raw = """
        <!-- nexagent-team:{"kind":"task","heading":"主会话 → agy-1","subtitle":"跟进要求 · 修复发送草稿","role":"前端","summary":"保留失败草稿并支持重试"} -->
        [NexAgent] The lead assigned you a task. Run `nex task` to read the instructions.
        """
        let card = try XCTUnwrap(CliTeamCard.parse(raw))
        XCTAssertEqual(card.kind, .task)
        XCTAssertEqual(card.assignee, "agy-1")
        XCTAssertEqual(card.taskTitle, "修复发送草稿")
        XCTAssertEqual(card.goal, "修复发送草稿")
        XCTAssertEqual(card.brief, "保留失败草稿并支持重试")
        XCTAssertNil(card.body)
    }

    func testEscalationCardParsesWorkerBlockerAndNeedsAlias() throws {
        let raw = """
        <!-- nexagent-team:{"kind":"escalation","heading":"codex-1 · 异常升级","subtitle":"阻塞升级 · 部署验证","outcome":"failed","blocker":"缺少生产环境密钥","needs":"请提供临时只读 Token"} -->
        详细堆栈日志与排查记录
        """
        let card = try XCTUnwrap(CliTeamCard.parse(raw))
        XCTAssertEqual(card.kind, .escalation)
        XCTAssertEqual(card.workerName, "codex-1")
        XCTAssertEqual(card.taskTitle, "部署验证")
        XCTAssertEqual(card.blocker, "缺少生产环境密钥")
        XCTAssertEqual(card.needsHelp, "请提供临时只读 Token")
        XCTAssertEqual(card.body, "详细堆栈日志与排查记录")
    }
}
