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
        XCTAssertEqual(item.state.label, "等你决定")
        XCTAssertEqual(item.members.map(\.label), ["Claude", "AGY", "Codex"])
        XCTAssertEqual(item.members.map { item.state(of: $0).label }, ["带队中", "等你决定", "2 个问题"])
        // Findings return to the worker by themselves, so they never use the colour that asks for the user.
        XCTAssertEqual(item.state(of: item.members[2]).tone, .running)
        XCTAssertEqual(item.currentStep, "429 还是排队？")
        XCTAssertEqual(item.facts, "6 个文件 · 审查 1 轮")
        XCTAssertEqual(item.requests.first?.inlineChoices?.first?.answers, ["429 还是排队？": "429"])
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
        XCTAssertEqual(item.facts, "审查 1 轮")
    }

    func testTeamRolesAreReadButNotSentWithTargets() throws {
        let json = #"{"primary":{"deviceId":null,"engine":null,"model":"","effort":""},"fallback":null,"team":[{"role":"审查","engine":"codex","model":"","effort":""}]}"#
        let config = try JSONDecoder().decode(CliDispatchConfig.self, from: Data(json.utf8))
        XCTAssertEqual(config.team.map(\.role), ["审查"])
        XCTAssertTrue(config.isEmpty, "a Bot that only sets roles still follows the global target")
        XCTAssertFalse(String(decoding: try JSONEncoder().encode(config), as: UTF8.self).contains("team"))
    }
}
