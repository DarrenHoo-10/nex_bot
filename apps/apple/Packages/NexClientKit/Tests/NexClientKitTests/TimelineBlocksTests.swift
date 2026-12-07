import XCTest
@testable import NexClientKit

/// Same cases as shared/cli-turn-text.test.ts and src/personal/cli-agents/timeline/timeline-model.test.ts.
final class TimelineBlocksTests: XCTestCase {
    private let h = 3_600_000, m = 60_000
    private func run(_ id: String = "t", s: Int = 0, e: Int = 3_600_000, outcome: String = "open-or-end", prompt: String? = nil, reply: String? = nil,
                     plan: CliTimeline.Plan? = nil, events: [CliTimeline.Event]? = nil) -> CliTimeline.Turn {
        CliTimeline.Turn(id: id, s: s, e: e, kind: "run", outcome: outcome == "open-or-end" ? "end" : outcome, prompt: prompt, reply: reply, plan: plan, events: events)
    }
    private func wait(_ id: String = "w", s: Int = 0, e: Int = 3_600_000, outcome: String = "end", prompt: String? = nil) -> CliTimeline.Turn {
        CliTimeline.Turn(id: id, s: s, e: e, kind: "wait", outcome: outcome, prompt: prompt, reply: nil, plan: nil, events: nil)
    }
    private func one(_ turns: CliTimeline.Turn...) -> TimelineBlock { TimelineBlock(id: "x", start: 0, end: h, turns: turns) }

    func testRequestKeepsTheUsersWords() {
        let cases: [(String, String)] = [
            ("修复登录页", "修复登录页"),
            (#"<!-- nexagent-team:{"kind":"report","heading":"codex-2 · 实现","subtitle":"去掉主会话改文件的拦截"} -->"# + "\n[NexAgent team] From codex-2 · report · 去掉主会话改文件的拦截\n\n已完成。", "codex-2 汇报 · 去掉主会话改文件的拦截"),
            (#"<!-- nexagent-team:{"kind":"followup","heading":"主会话 → Codex · 实现","subtitle":"跟进要求 · 会话时"#, "跟进 · 会话时"),
            ("[NexAgent] The lead assigned you a task. Run `nex task` and follow it.", "接到任务"),
            ("[NexAgent] You have 2 new team messages. Run `nex inbox`.", "查看团队消息"),
            ("# Files mentioned by the user:\n\n## a.png: C:\\tmp\\a.png\n\n## My request for Codex:\n把按钮改成蓝色\n", "把按钮改成蓝色"),
            ("\n# Response annotations:\nEach item contains text selected", ""),
            ("<persona-context>\n实时快照", ""),
            ("<command-message>compact</command-message>\n<command-name>/compact</command-name>\n<command-args></command-args>", "/compact"),
            ("引用「没动的几个残留进程」\n注释：清理掉", "清理掉 · 没动的几个残留进程"),
            ("派给codex做吧\n\n引用「开关」\n注释：可以", "派给codex做吧"),
            ("引用「任务说明里有一句", ""),
            ("看下这个怎么优化？\n\n![截图.png](https://example.com/a.png)", "看下这个怎么优化？"),
            (#"<codex_internal_context source="user_goal">"# + "\nUser set the goal: \"建一个商城 MVP\"\nUser set goal status: \"active\".\n</codex_internal_context>", "目标 · 建一个商城 MVP"),
        ]
        for (raw, clean) in cases { XCTAssertEqual(CliTurnText.request(raw), clean, raw) }
    }

    func testReplyKeepsOnlyAWholeLine() {
        XCTAssertEqual(CliTurnText.reply("已修复登录页的空指针。还有一处。"), "已修复登录页的空指针。还有一处。")
        let full = "开头被截掉的半句话。" + String(repeating: "| a | b |\n", count: 40) + "\n**还没做的**\n- Claude 那次没出卡片，原因出在 hook 连接。"
        XCTAssertEqual(CliTurnText.reply(String(full.suffix(400))), "Claude 那次没出卡片，原因出在 hook 连接。")
        XCTAssertEqual(CliTurnText.reply(String(repeating: "好", count: 400)), "")
    }

    func testTurnsUnderAQuarterHourApartFormOneBlock() {
        let turns = [run("a", s: 0, e: 5*m), run("b", s: 12*m, e: 20*m), wait("w", s: 20*m, e: 30*m, outcome: "open"), run("c", s: 50*m, e: 60*m)]
        let list = TimelineText.blocks(turns)
        XCTAssertEqual(list.map(\.id), ["a", "c"])
        XCTAssertEqual(list.map { $0.end / m }, [30, 60])
        XCTAssertEqual(list.map(\.turns.count), [3, 1])
        let waiting = TimelineRowFacts(title: "A", state: .waiting, online: true)
        XCTAssertEqual(TimelineText.tone(waiting, list[0]), .done)
        XCTAssertEqual(TimelineText.tone(waiting, one(turns[2])), .wait)
        XCTAssertEqual(TimelineText.tone(TimelineRowFacts(title: "A", state: .running, online: true), one(run(outcome: "open"))), .live)
    }

    func testBarWordsKeepToTheFirstGroupWithWords() {
        let row = TimelineRowFacts(title: "会话时间线（第二期）", state: .running, online: true)
        XCTAssertEqual(TimelineText.barCandidates(row, one(run(outcome: "open", plan: CliTimeline.Plan(done: ["接入同步"], doing: "改侧边栏，把数字放右边")))), [
            ["接入同步；进行中：改侧边栏，把数字放右边", "进行中：改侧边栏，把数字放右边", "进行中：改侧边栏", "改侧边栏，把数字放右边", "改侧边栏"]])
        XCTAssertEqual(TimelineText.barCandidates(row, one(run(prompt: "继续", reply: "已修复登录页的空指针。还有一处。"))), [["已修复登录页的空指针。"], ["继续"]])
        XCTAssertEqual(TimelineText.barCandidates(row, one(run(prompt: "修复登录页的空指针，顺便补测试", reply: "已修复。"))).first,
                       ["修复登录页的空指针，顺便补测试", "修复登录页的空指针"])
        let followup = #"<!-- nexagent-team:{"kind":"followup","heading":"主会话 → Codex · 实现","subtitle":"跟进要求 · 会话时间线（第二期）"} -->"#
            + "\n[NexAgent team] From lead · message · 跟进要求 · 会话时间线（第二期）\n\n请修复审查意见：时间线滚动后标题错位。"
        XCTAssertEqual(TimelineText.barCandidates(row, one(run(prompt: followup))).first, ["跟进 · 请修复审查意见：时间线滚动后标题错位。", "跟进 · 请修复审查意见"])
        let clipped = #"<!-- nexagent-team:{"kind":"followup","heading":"主会话 → Codex · 实现","subtitle":"跟进要求 · 会话时间线（第二期）""#
        XCTAssertEqual(TimelineText.barCandidates(row, one(run(prompt: clipped))).first, ["跟进"])
        let waiting = TimelineRowFacts(title: "A", state: .waiting, online: true)
        let ask = wait(outcome: "open", prompt: "要执行 git push，是否继续？")
        XCTAssertEqual(TimelineText.barCandidates(waiting, one(ask)), [["要执行 git push，是否继续？", "要执行 git push", "等你处理", "等你"]])
        XCTAssertEqual(TimelineText.card(waiting, one(ask)), TimelineCard(titles: [["等你处理", "等你"]], items: [], now: "", wait: "要执行 git push，是否继续？"))
    }

    func testCardListsWhatCameAfterTheFirstRequest() {
        let row = TimelineRowFacts(title: "审查：待办改版", state: .idle, online: true)
        let again = TimelineText.card(row, one(run("1", prompt: "时间线你自己实现吧，现在这个效果太差了"),
            run("2", prompt: "时间线你自己实现吧，现在这个效果太差了，UI完全不符合要求"), run("3", prompt: "顺便看下手机端")))
        XCTAssertEqual(again.titles.first, ["时间线你自己实现吧，现在这个效果太差了", "时间线你自己实现吧"])
        XCTAssertEqual(again.items, ["顺便看下手机端"])
        let team = TimelineText.card(row, one(run("t1", prompt: "[NexAgent] The lead assigned you a task. Run `nex task` and follow it."),
            run("t2", prompt: #"<!-- nexagent-team:{"kind":"followup","heading":"主会话 → Claude · 审查","subtitle":"跟进要求 · 审查：待办改版"} -->"#,
                reply: "复审通过，没有新问题。")))
        XCTAssertEqual(team.titles.first, ["接到任务"])
        XCTAssertEqual(team.items, ["跟进", "复审通过，没有新问题。"])
        let plan = TimelineText.card(TimelineRowFacts(title: "A", state: .idle, online: true), one(
            run("b", prompt: "补上兼容逻辑，再加测试", plan: CliTimeline.Plan(done: ["补上兼容逻辑", "新增两个测试"], doing: nil)),
            run("c", prompt: "再跑一遍 lint", events: [CliTimeline.Event(ts: 0, kind: "commit", label: "提交 3f2a91c")])))
        XCTAssertEqual(plan.items, ["补上兼容逻辑", "新增两个测试", "再跑一遍 lint", "提交 3f2a91c"])
    }

    func testHoverListsTurnsWithoutRoutinePings() {
        let row = TimelineRowFacts(title: "A", state: .idle, online: true)
        let block = TimelineBlock(id: "x", start: 9*h, end: 9*h + 30*m, turns: [
            run(s: 9*h, e: 9*h + 12*m, prompt: "修复登录页", events: [CliTimeline.Event(ts: 9*h + 6*m, kind: "commit", label: "提交 abc1234")]),
            run(s: 9*h + 18*m, e: 9*h + 30*m, prompt: "[NexAgent] You have 1 new team message. Run `nex inbox`.")])
        XCTAssertEqual(TimelineText.describe(row, block, time: "17:00–17:30"), "17:00–17:30 · 30 分钟 · 2 轮\n17:00 修复登录页\n17:06 提交 abc1234")
    }

    func testRowsFollowTheSessionListAndKeepWorkersUnderTheirLead() throws {
        func row(_ key: String, _ title: String, _ state: String, _ end: Int) -> String {
            #"{"key":"\#(key)","title":"\#(title)","state":"\#(state)","turns":[{"id":"t","s":0,"e":\#(end),"kind":"run","outcome":"end"}]}"#
        }
        let json = #"{"level":"hours","now":1,"sessions":["# + [row("d:claude:a", "a", "idle", 9*h), row("d:claude:b", "b", "running", 2*h),
            row("d:codex:w", "[NexAgent] The lead assigned you a task.", "waiting", h), row("d:claude:d", "d", "running", 5*h)].joined(separator: ",") + "]}"
        let data = try JSONDecoder().decode(CliTimeline.self, from: Data(json.utf8))
        let arranged = TimelineText.arrange(data.sessions) { key in
            if key == "d:codex:w" { return (title: "实现 · 会话时间线", parent: "d:claude:a") }
            return nil
        }
        XCTAssertEqual(arranged.map(\.row.key), ["d:claude:a", "d:codex:w", "d:claude:d", "d:claude:b"])
        XCTAssertEqual(arranged.map(\.title), ["a", "实现 · 会话时间线", "d", "b"])
        XCTAssertEqual(arranged.map(\.depth), [0, 1, 0, 0])
        XCTAssertEqual(TimelineText.arrange([data.sessions[2]]) { _ in nil }.map(\.title), ["接到任务"])
        let loop = TimelineText.arrange([data.sessions[0], data.sessions[1]]) { key in
            (title: key, parent: key == "d:claude:a" ? "d:claude:b" : "d:claude:a")
        }
        XCTAssertEqual(Set(loop.map(\.row.key)), ["d:claude:a", "d:claude:b"])
    }
}
