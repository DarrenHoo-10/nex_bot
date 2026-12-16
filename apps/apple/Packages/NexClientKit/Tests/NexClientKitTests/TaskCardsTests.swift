import XCTest
@testable import NexClientKit

final class TaskCardsTests: XCTestCase {
    private func decode<T: Decodable>(_ type: T.Type, _ json: String) throws -> T {
        try JSONDecoder().decode(T.self, from: Data(json.utf8))
    }

    func testToolStepScreenFlag() throws {
        let withScreen = try decode(ToolStep.self, #"{"id":"s1","tool_name":"device.computer","status":"succeeded","summary":"点击保存","preview":"","created_at":1,"screen":true}"#)
        XCTAssertTrue(withScreen.screen)

        let withoutScreen = try decode(ToolStep.self, #"{"id":"s2","tool_name":"device.read","status":"succeeded","summary":"a.txt","preview":"","created_at":2}"#)
        XCTAssertFalse(withoutScreen.screen)

        let phoneStep = try decode(ToolStep.self, #"{"id":"s3","tool_name":"device.phone","status":"succeeded","summary":"截屏","preview":"","created_at":3,"screen":true}"#)
        XCTAssertTrue(phoneStep.screen)
        XCTAssertEqual(phoneStep.label, "操作安卓手机")
    }

    func testAgentMessageReferencesAndTargets() throws {
        let msg = try decode(AgentMessage.self, """
        {
          "id": "m1",
          "role": "assistant",
          "content": "这是整理结果",
          "references": {
            "total": 10,
            "items": [
              {"kind":"document","title":"评审清单","excerpt":"包含截图和交互说明","chars":128,"source":"知识库","target":"document:doc-1"},
              {"kind":"memory","title":"周会时间","excerpt":"改到下周一","chars":42,"source":"长期记忆","target":"memory:mem-2","at":1760000000000},
              {"kind":"attachment","title":"销量.csv","excerpt":"开心果,120","chars":88,"source":"销量.csv","target":"attachment:att-3"},
              {"kind":"web","title":"冷链标准","excerpt":"正文","chars":320,"source":"example.com","target":"https://example.com/post"},
              {"kind":"message","title":"你说过","excerpt":"周五评审","chars":12,"source":"聊天记录","at":1760000000000}
            ]
          }
        }
        """)
        let refs = try XCTUnwrap(msg.references)
        XCTAssertEqual(refs.total, 10)
        XCTAssertEqual(refs.items.count, 5)
        XCTAssertEqual(refs.items[0].openTarget, .library(itemID: "document:doc-1"))
        XCTAssertEqual(refs.items[1].openTarget, .library(itemID: "memory:mem-2"))
        XCTAssertEqual(refs.items[1].at, Date(timeIntervalSince1970: 1_760_000_000))
        XCTAssertEqual(refs.items[2].openTarget, .attachment(id: "att-3", name: "销量.csv"))
        XCTAssertEqual(refs.items[3].openTarget, .web(URL(string: "https://example.com/post")!))
        XCTAssertNil(refs.items[4].openTarget)
    }

    func testAgentMessageAsksAndConnectDestinations() throws {
        let msg = try decode(AgentMessage.self, """
        {
          "id": "m2",
          "role": "assistant",
          "content": "请选择方案",
          "asks": [
            {
              "id": "c1",
              "kind": "choice",
              "title": "导出格式",
              "note": "Markdown 更方便后续编辑",
              "options": [
                {"label": "Markdown", "detail": "适合文档沉淀"},
                {"label": "PDF"}
              ]
            },
            {
              "id": "k1",
              "kind": "connect",
              "tool": "GitHub",
              "note": "需要读取 PR 列表",
              "sources": ["你提到检查待审 PR"]
            }
          ]
        }
        """)
        XCTAssertEqual(msg.asks.count, 2)
        if case .choice(let title, let options, let note) = msg.asks[0].payload {
            XCTAssertEqual(title, "导出格式")
            XCTAssertEqual(note, "Markdown 更方便后续编辑")
            XCTAssertEqual(options.map(\.label), ["Markdown", "PDF"])
            XCTAssertEqual(options[0].detail, "适合文档沉淀")
            XCTAssertNil(options[1].detail)
        } else {
            XCTFail("Expected choice ask")
        }
        if case .connect(let tool, let note, let sources) = msg.asks[1].payload {
            XCTAssertEqual(tool, "GitHub")
            XCTAssertEqual(note, "需要读取 PR 列表")
            XCTAssertEqual(sources, ["你提到检查待审 PR"])
        } else {
            XCTFail("Expected connect ask")
        }

        XCTAssertEqual(TaskAsk.choiceAnswer("Markdown"), "选「Markdown」")
        XCTAssertEqual(TaskAsk.connectReadyAnswer("GitHub"), "GitHub已经连好了，继续吧。")
        XCTAssertEqual(TaskAsk.connectDeclineAnswer("GitHub"), "先不连接GitHub，换个办法。")

        XCTAssertEqual(TaskAskConnectDestination.destination(for: "OpenAI API Key"), .model)
        XCTAssertEqual(TaskAskConnectDestination.destination(for: "推理模型"), .model)
        XCTAssertEqual(TaskAskConnectDestination.destination(for: "访问密钥"), .secrets)
        XCTAssertEqual(TaskAskConnectDestination.destination(for: "Slack Token"), .secrets)
        XCTAssertEqual(TaskAskConnectDestination.destination(for: "本机电脑"), .devices)
        XCTAssertEqual(TaskAskConnectDestination.destination(for: "安卓手机"), .devices)
        XCTAssertEqual(TaskAskConnectDestination.destination(for: "Notion"), .connectors)
    }

    func testWorkspaceStatePlansAndApprovalFallback() throws {
        let state = try decode(WorkspaceState.self, """
        {
          "sync": {"coreId": "c1", "bootId": "b1"},
          "plans": [
            {
              "taskId": "t1",
              "botId": "bot-1",
              "callId": "call-1",
              "title": "调整周会时间",
              "note": "批准前不会改动日历",
              "status": "running",
              "steps": [
                {"title": "查看参会人空闲时间", "state": "done", "note": "4 人都有空"},
                {"title": "修改日历邀请", "detail": "周三 14:00 -> 周四 10:00", "state": "running"}
              ],
              "startedAt": 1760000000000
            },
            {
              "taskId": "t2",
              "botId": "bot-1",
              "callId": "call-2",
              "title": "清理旧文档",
              "status": "stopped",
              "steps": [
                {"title": "扫描过期草稿", "state": "done"},
                {"title": "删除草稿", "state": "stopped"}
              ],
              "startedAt": 1760000000000,
              "endedAt": 1760000075000
            }
          ]
        }
        """)
        XCTAssertEqual(state.plans.count, 2)
        let running = state.plans[0]
        XCTAssertTrue(running.isLive)
        XCTAssertEqual(running.currentStepNumber, 2)
        XCTAssertEqual(running.doneCount, 1)
        XCTAssertEqual(running.steps[0].note, "4 人都有空")
        XCTAssertEqual(running.steps[1].detail, "周三 14:00 -> 周四 10:00")

        let stopped = state.plans[1]
        XCTAssertFalse(stopped.isLive)
        XCTAssertEqual(stopped.endedSummaryLine, "已停止 · 完成 1 / 2 步，已做的改动不会自动撤回")
        XCTAssertEqual(NexBotPlan.formatElapsed(milliseconds: 75_000), "1:15")
        XCTAssertEqual(NexBotPlan.formatElapsed(milliseconds: 9_000), "0:09")
        XCTAssertEqual(NexBotPlan.formatElapsed(milliseconds: 3_723_000), "1:02:03")

        let approval = try decode(Approval.self, """
        {
          "id": "ap-1",
          "bot_id": "bot-1",
          "task_id": "t3",
          "call_id": "call-3",
          "tool_name": "plan.propose",
          "argument_hash": "abc123",
          "arguments_json": "{\\"title\\":\\"整理本周资料\\",\\"note\\":\\"不会发送外部消息\\",\\"steps\\":[{\\"text\\":\\"检索会议纪要\\\\n近 7 天\\",\\"done\\":false},{\\"text\\":\\"输出汇总\\",\\"done\\":false}]}"
        }
        """)
        XCTAssertTrue(approval.isPlanProposal)
        let rebuilt = try XCTUnwrap(state.plan(for: approval))
        XCTAssertEqual(rebuilt.title, "整理本周资料")
        XCTAssertEqual(rebuilt.note, "不会发送外部消息")
        XCTAssertEqual(rebuilt.status, .waiting)
        XCTAssertEqual(rebuilt.approvalID, "ap-1")
        XCTAssertEqual(rebuilt.argumentHash, "abc123")
        XCTAssertEqual(rebuilt.steps.count, 2)
        XCTAssertEqual(rebuilt.steps[0].title, "检索会议纪要")
        XCTAssertEqual(rebuilt.steps[0].detail, "近 7 天")
    }
}
