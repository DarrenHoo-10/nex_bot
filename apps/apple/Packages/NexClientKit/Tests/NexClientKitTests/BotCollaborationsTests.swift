import XCTest
@testable import NexClientKit

final class BotCollaborationsTests: XCTestCase {
    func testDecodesCardStatesAndChoices() throws {
        let json = #"""
        {"id":"d1","botId":"b1","title":"登录接口限流","status":"running","lead":{"type":"session","sessionKey":"dev:claude:lead"},"question":null,
         "members":[
          {"name":"lead","lead":true,"engine":"claude","role":"把关","sessionKey":"dev:claude:lead","status":"running","activity":"已拆成实现和审查","round":1},
          {"name":"agy-1","lead":false,"engine":"agy","role":"实现","sessionKey":"dev:agy:w","status":"running","activity":"计数已写好","round":2},
          {"name":"codex-1","lead":false,"engine":"codex","role":"审查","sessionKey":null,"status":"reported","activity":"有问题","round":1,"findings":2}],
         "requests":[{"id":"q","key":"dev:agy:w","kind":"question","tool":"ask","summary":"","createdAt":1,"expiresAt":2,
          "questions":[{"question":"429 还是排队？","options":[{"label":"429"},{"label":"排队"}]}]}],
         "changes":{"files":6,"additions":214,"deletions":38},"createdAt":1000,"endedAt":null}
        """#
        let item = try JSONDecoder().decode(BotCollaboration.self, from: Data(json.utf8))
        XCTAssertTrue(item.open)
        XCTAssertEqual(item.state.label, "等你定")
        XCTAssertEqual(item.members.map(\.label), ["Claude", "AGY", "Codex"])
        XCTAssertEqual(item.members.map { item.state(of: $0).label }, ["带队中", "等你定", "2 个问题"])
        // Findings return to the worker by themselves, so they never use the colour that asks for the user.
        XCTAssertEqual(item.state(of: item.members[2]).tone, .running)
        XCTAssertEqual(item.currentStep, "429 还是排队？")
        XCTAssertEqual(item.facts, "6 个文件 · 审了 1 轮")
        XCTAssertEqual(item.requests.first?.inlineChoices?.first?.answers, ["429 还是排队？": "429"])
    }

    func testClosedCollaborationAndReplacedWorkersDoNotResolveToLiveSessions() throws {
        func item(_ endedAt: String, replaced: Bool = false, status: String = "reported") throws -> BotCollaboration {
            let json = #"""
            {"id":"d","botId":"b","title":"检查","status":"running","createdAt":1,"endedAt":\#(endedAt),
             "members":[{"name":"codex-1","lead":false,"role":"审查","sessionKey":"dev:codex:w","status":"\#(status)",
                         "activity":"原始报告","round":1,"replaced":\#(replaced)}]}
            """#
            return try JSONDecoder().decode(BotCollaboration.self, from: Data(json.utf8))
        }
        let current = try item("null")
        XCTAssertEqual(current.liveSessionKey(for: try XCTUnwrap(current.members.first)), "dev:codex:w")
        for closed in try [item("2"), item("null", replaced: true), item("null", status: "stopped")] {
            let member = try XCTUnwrap(closed.members.first)
            XCTAssertEqual(member.activity, "原始报告")
            XCTAssertNil(closed.liveSessionKey(for: member))
        }
    }

    func testOneAgentHasNoTeamWords() throws {
        let json = #"""
        {"id":"d2","botId":"b1","title":"查日志","status":"running","members":[
          {"name":"lead","lead":true,"engine":"codex","role":"把关","sessionKey":"dev:codex:a","status":"running","activity":"正在读取文件","round":1}],
         "requests":[],"question":null,"changes":null,"createdAt":1000,"endedAt":null}
        """#
        let item = try JSONDecoder().decode(BotCollaboration.self, from: Data(json.utf8))
        XCTAssertEqual(item.state.label, "进行中")
        XCTAssertEqual(item.state(of: item.members[0]).label, "进行中")
        XCTAssertEqual(item.currentStep, "Codex 正在读取文件")
    }

    func testReviewGateReadsFromBothSides() throws {
        let gate = #""phase":"fixing","reviewRound":1,"reviewRounds":3,"reviewIssues":[{"severity":"high","issue":"来源地址可伪造"},{"severity":"low","issue":"缺一条测试"}]"#
        let json = #"""
        {"id":"d3","botId":"b1","title":"限流","status":"running","members":[
          {"name":"lead","lead":true,"engine":"claude","role":"把关","sessionKey":null,"status":"running","activity":"","round":1},
          {"name":"agy-1","lead":false,"engine":"agy","role":"实现","sessionKey":null,"status":"running","activity":"","round":2,\#(gate)},
          {"name":"codex-1","lead":false,"engine":"codex","role":"审查","sessionKey":null,"status":"reported","activity":"","round":1,"findings":2,\#(gate)}],
         "requests":[],"question":null,"changes":null,"createdAt":1000,"endedAt":null}
        """#.replacingOccurrences(of: "\\#(gate)", with: gate)
        let item = try JSONDecoder().decode(BotCollaboration.self, from: Data(json.utf8))
        XCTAssertEqual(item.state.label, "修改中")
        XCTAssertEqual(item.members.map { item.state(of: $0).label }, ["带队中", "第 1 次修改", "2 个问题"])
        XCTAssertEqual(item.members.map(\.openIssues.count), [0, 0, 2])
        XCTAssertEqual(item.currentStep, "AGY 修改 2 个问题")
        XCTAssertEqual(item.facts, "审了 1 轮")
    }

    private func decode(_ extra: String, status: String = "running") throws -> BotCollaboration {
        let json = #"""
        {"id":"d","botId":"b","title":"限流","status":"\#(status)","createdAt":1000,
         "members":[{"name":"lead","engine":"agy","lead":true,"role":"把关","status":"running","activity":"补测试","round":1,"seenAt":789}],
         \#(extra)}
        """#
        return try JSONDecoder().decode(BotCollaboration.self, from: Data(json.utf8))
    }

    func testBeforeAndAfterPictures() throws {
        let item = try decode(#"""
        "question":"选哪种？","endedAt":2000,"shots":[
          {"name":"首页","before":{"id":"a","width":780,"height":1688},"after":{"id":"b","width":780,"height":1688},"outdated":true},
          {"name":"周报","after":{"id":"c","width":2400,"height":400}},
          {"name":"空的"},{"before":{"id":"d","width":1,"height":1}}]
        """#, status: "accepted")
        XCTAssertEqual(item.shots.map(\.name), ["首页", "周报"])
        XCTAssertEqual(item.shots[0].sides.map(\.label), ["之前", "上一版"])
        XCTAssertEqual(item.shots[1].sides.map(\.label), ["现在"])
        XCTAssertEqual(item.shots[1].ratio, 2.4)
        XCTAssertEqual(item.shots[0].before?.path, "/api/cli-agents/images/a")
        XCTAssertEqual(item.quoteText, "限流")
        XCTAssertEqual(try decode(#""endedAt":null"#).shots, [])
    }

    func testRelayWindowAndUnknownStep() throws {
        let steps = (0..<12).map { i in
            #"{"id":"\#(i)","member":"lead","engine":"new","kind":"other","state":"later","label":"准备","parallel":true,"startedAt":1000,"endedAt":null}"#
        }
        let field = #""steps":[\#(steps.joined(separator: ","))]"#
        let live = try decode(field)
        XCTAssertEqual(live.members.first?.seenAt, 789)
        XCTAssertEqual(live.relay(showAll: false).hidden, 8)
        XCTAssertEqual(live.relay(showAll: false).steps.map(\.id), ["8","9","10","11"])
        XCTAssertEqual(live.steps.first?.parallel, true)
        XCTAssertEqual(live.steps.first?.state, "later")
        let done = try decode(field + #","endedAt":5000"#, status: "accepted")
        XCTAssertEqual(done.relay(showAll: false).hidden, 11)
        XCTAssertEqual(done.relay(showAll: true).steps.count, 12)
        XCTAssertNil(done.progressLine)
        XCTAssertEqual(done.elapsed(now: 999_999), "不到 1 分钟")
        let single = try decode(#""steps":[\#(steps[0])]"#)
        XCTAssertEqual(single.relay(showAll: false).steps.map(\.id), ["0"])
        XCTAssertEqual(single.relay(showAll: true).steps.count, 1)
    }

    func testDispatchResultTakesPrecedenceOverFailedWorkerStep() throws {
        let json = #"""
        {"id":"d","botId":"b","title":"限流","status":"cancelled","createdAt":1000,"endedAt":2100,
         "members":[{"name":"lead","lead":true,"role":"把关","sessionKey":"dev:codex:a","status":"stopped","activity":"","round":1},
                    {"name":"writer","engine":"future","lead":false,"role":"写","sessionKey":"dev:future:b","status":"stopped","activity":"","round":1}],
         "steps":[{"id":"s","member":"writer","kind":"work","state":"failed","label":"出错了","startedAt":1200}]}
        """#
        let item = try JSONDecoder().decode(BotCollaboration.self, from: Data(json.utf8))
        XCTAssertEqual(item.members.map(\.label), ["lead", "writer"])
        XCTAssertNil(item.members.last?.engine)
        XCTAssertEqual(item.activeMember?.name, "lead")
        XCTAssertEqual(item.state.tone, .idle)
        XCTAssertEqual(item.state.label, "已取消")
    }

    func testClosedCardWithoutEndTimeNeverOffersAnOldDecision() throws {
        let cases: [(String, String, String, BotCollaboration.Tone)] = [
            ("completed", "completed", "已完成", .done),
            ("accepted", "completed", "已完成", .done),
            ("reviewing", "completed", "已完成", .done),
            ("failed", "failed", "失败", .failed),
            ("cancelled", "cancelled", "已取消", .idle),
        ]
        for (raw, status, label, tone) in cases {
            let item = try decode(#""endedAt":null,"question":"继续吗？","questionId":"q""#, status: raw)
            XCTAssertFalse(item.open)
            XCTAssertNil(item.decision)
            XCTAssertNil(item.progressLine)
            XCTAssertEqual(item.status, status)
            XCTAssertEqual(item.currentStep, label)
            XCTAssertEqual(item.state.tone, tone)
            XCTAssertEqual(item.quoteText, item.title)
        }
    }

    func testLegacyCardUsesExplicitReasonThenLeadResult() throws {
        func card(_ lead: String, reason: String? = nil) throws -> BotCollaboration {
            let json = #"""
            {"id":"d","botId":"b","title":"限流","status":"reviewing","createdAt":1000,"endedAt":null,
             "resultReason":"\#(reason ?? "")","members":[
              {"name":"lead","lead":true,"role":"把关","status":"\#(lead)","activity":"","round":1,"seenAt":2500},
              {"name":"writer","lead":false,"role":"实现","status":"failed","activity":"","round":1}]}
            """#
            return try JSONDecoder().decode(BotCollaboration.self, from: Data(json.utf8))
        }
        XCTAssertEqual(try card("failed").status, "failed")
        XCTAssertEqual(try card("stopped").status, "cancelled")
        XCTAssertEqual(try card("reported").status, "completed")
        XCTAssertEqual(try card("failed", reason: "end").status, "completed")
        XCTAssertEqual(try card("reported", reason: "error").status, "failed")
        XCTAssertEqual(try card("reported", reason: "interrupted").status, "cancelled")
        XCTAssertEqual(try card("reported").endedAt, 2500)
        let stepOnly = #"""
        {"id":"d","botId":"b","title":"限流","status":"reviewing","createdAt":1000,"members":[],
         "steps":[{"id":"s","member":"lead","kind":"work","state":"failed","label":"失败","startedAt":1000,"endedAt":3000}]}
        """#
        let item = try JSONDecoder().decode(BotCollaboration.self, from: Data(stepOnly.utf8))
        XCTAssertEqual(item.status, "failed")
        XCTAssertEqual(item.endedAt, 3000)
    }

    func testTeamReviewInsideAnOpenDispatchStillShowsItsRound() throws {
        let json = #"""
        {"id":"d","botId":"b","title":"限流","status":"running","createdAt":1000,"members":[
         {"name":"writer","lead":false,"role":"实现","status":"reported","activity":"","round":2,"phase":"reviewing","reviewRound":2}]}
        """#
        let item = try JSONDecoder().decode(BotCollaboration.self, from: Data(json.utf8))
        XCTAssertTrue(item.open)
        XCTAssertEqual(item.state.label, "复查中")
        XCTAssertEqual(item.state.tone, .running)
    }

    func testElapsedAndProgressLine() throws {
        let live = try decode(#""next":"  Codex 复查  ""#)
        XCTAssertEqual(live.progressLine, "AGY 补测试 · 接下来 Codex 复查")
        XCTAssertEqual(live.elapsed(now: 0), "刚开始")
        XCTAssertEqual(live.elapsed(now: 1_081_000), "18 分钟")
        XCTAssertEqual(live.elapsed(now: 3_601_000), "1 小时")
        XCTAssertEqual(live.elapsed(now: 4_801_000), "1 小时 20 分")
    }

    func testReviewActivityAndTitleFallback() throws {
        for (activity, expected) in [(" 重跑测试 ", "重跑测试"), ("", "进行中"), (" 限流 ", "进行中")] {
            let json = #"""
            {"id":"d","botId":"b","title":"限流","status":"running","createdAt":1000,"members":[
              {"name":"lead","engine":"agy","lead":true,"role":"把关","status":"running","activity":"限流","round":1},
              {"name":"reviewer","engine":"codex","lead":false,"role":"审查","status":"running","activity":"\#(activity)",
               "round":2,"phase":"reviewing","reviewRound":2,"reviewRounds":3}]}
            """#
            let item = try JSONDecoder().decode(BotCollaboration.self, from: Data(json.utf8))
            XCTAssertEqual(item.progressLine, "Codex " + expected)
        }
    }

    func testDecisionAndPendingAnswer() throws {
        let old = try decode(#""question":"怎么处理？""#, status: "needs_user")
        XCTAssertNil(old.decision)
        XCTAssertTrue(old.steps.isEmpty)
        XCTAssertNil(old.progressLine)
        let ask = #""question":"怎么处理？","questionId":"q","options":[{"label":"放行","detail":"不拦截"},{"label":"拦截"}]"#
        let live = try decode(ask, status: "needs_user")
        XCTAssertEqual(live.decision?.options.first?.detail, "不拦截")
        XCTAssertEqual(live.decision?.questionID, "q")
        for status in ["running", "needs_user"] {
            let pending = try decode(ask + #","answer":{"at":900,"pending":true,"text":"放行"}"#, status: status)
            XCTAssertNil(pending.decision)
            XCTAssertEqual(pending.state.label, "继续做")
            XCTAssertNil(pending.progressLine)
            XCTAssertEqual(pending.visibleAnswer?.text, "放行")
        }
        let reopened = try decode(ask + #","answer":{"at":900,"pending":false,"text":"放行"}"#, status: "needs_user")
        XCTAssertNotNil(reopened.decision)
        XCTAssertNil(reopened.visibleAnswer)
    }

    func testWaitingDecisionUsesStructuredOptionsWithoutChangingCLIRequests() throws {
        let choices = #""questionId":"q","options":[{"label":"先放行","detail":"无感"},{"label":"拦住"}]"#
        let raw = #"{"id":"d","botId":"b","title":"限流","status":"needs_user","question":"断开时？",\#(choices)}"#
        let dispatch = try JSONDecoder().decode(CliAttentionDispatch.self, from: Data(raw.utf8))
        let view = CliAttentionView(key: "dev:agy:w", phase: .decide, rank: 11, counted: true, since: 900, dispatch: dispatch)
        let item = try XCTUnwrap(WaitingItem(view))
        XCTAssertTrue(item.canHandleInline)
        XCTAssertEqual(item.dispatchBotID, "b")
        XCTAssertEqual(item.dispatchTitle, "限流")
        XCTAssertEqual(item.line, "断开时？")
        let row = #"{"id":"decide:d","sessionKey":"dev:agy:w","kind":"decide","text":"断开时？","dispatchId":"d",\#(choices)}"#
        let board = try JSONDecoder().decode(CliBoardWaitingItem.self, from: Data(row.utf8))
        XCTAssertEqual(board.decision, item.board.decision)
        XCTAssertEqual(board.decision?.options.first?.label, "先放行")
        XCTAssertFalse(board.isSingleChoiceQuestion)
        var legacy = view
        legacy.dispatch?.questionId = nil
        XCTAssertEqual(WaitingItem(legacy)?.canHandleInline, false)
    }

    func testDecisionConflictKeepsCoreExplanation() throws {
        for message in ["已经答过了", "问题已经更新，请看最新的", "这段对话已经结束，请直接在对话里回复"] {
            let body = try JSONEncoder().encode(["error": message])
            let problem = CoreClient.httpError(status: 409, data: body)
            XCTAssertEqual(BotCollaborationFeed.Submission.conflictResponse(problem), .conflict(message))
        }
        let missing = CoreClient.httpError(status: 409, data: Data())
        XCTAssertEqual(BotCollaborationFeed.Submission.conflictResponse(missing), .conflict("已经答过了"))
    }

    func testDispatchStatusLabels() {
        XCTAssertEqual(ToolLabels.label(for: "cli.status"), "查看派活进度")
        XCTAssertEqual(ToolLabels.phrase(for: "cli.status"), "正在查看派活进度")
        XCTAssertEqual(ToolLabels.label(for: "cli.review"), "更新派活状态")
        XCTAssertEqual(ToolLabels.phrase(for: "cli.review"), "正在更新派活状态")
    }

    func testTeamRolesAreReadButNotSentWithTargets() throws {
        let json = #"{"primary":{"deviceId":null,"engine":null,"model":"","effort":""},"fallback":null,"team":[{"role":"审查","engine":"codex","model":"","effort":""}]}"#
        let config = try JSONDecoder().decode(CliDispatchConfig.self, from: Data(json.utf8))
        XCTAssertEqual(config.team.map(\.role), ["审查"])
        XCTAssertTrue(config.isEmpty, "a Bot that only sets roles still follows the global target")
        XCTAssertFalse(String(decoding: try JSONEncoder().encode(config), as: UTF8.self).contains("team"))
    }
}
