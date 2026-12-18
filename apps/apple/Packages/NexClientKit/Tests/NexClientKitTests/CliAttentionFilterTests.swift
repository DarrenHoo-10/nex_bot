import XCTest
@testable import NexClientKit

// Agent area phase 3: status filter pills, search retention in 「需要关注」, and peek message extraction.
final class CliAttentionFilterTests: XCTestCase {
    private func view(_ key: String, phase: CliAttentionPhase, since: Int = 100) -> CliAttentionView {
        let ranks: [CliAttentionPhase: Int] = [
            .error: 0, .needsYou: 10, .decide: 11, .asked: 15, .done: 20,
            .working: 30, .dispatched: 31, .reviewing: 32, .idle: 40,
        ]
        let counted = phase == .error || phase == .needsYou || phase == .decide
        return CliAttentionView(key: key, phase: phase, rank: ranks[phase] ?? 40, counted: counted, since: since)
    }

    func testNewResultsIncludeBothAskedAndDone() {
        let reply = cliSession("d1:claude:reply", title: "已回复")
        let result = cliSession("d1:claude:result", title: "已完成")
        let snapshot = CliAttentionSnapshot(sessions: [
            view(reply.key, phase: .asked),
            view(result.key, phase: .done),
        ], needsYou: 0, unread: 2)
        let filtered = CliAttentionFiltering.apply(
            active: [reply, result], query: "", matchesQuery: { _ in true },
            selectedFilter: .done, folded: false, attention: snapshot
        )
        XCTAssertEqual(filtered.chips, [CliAttentionFilterChip(filter: .done, count: 2)])
        XCTAssertEqual(filtered.displayedActive.map(\.key), [reply.key, result.key])
    }

    func testChipsMergeDispatchedAndReviewingAndOmitZeros() {
        let sErr = cliSession("d1:claude:err", title: "出错任务")
        let sNeeds = cliSession("d1:claude:needs", title: "等审批")
        let sDisp = cliSession("d1:claude:disp", title: "派活中")
        let sRev = cliSession("d1:claude:rev", title: "验收中")
        let sWork = cliSession("d1:claude:work", state: .running, title: "运行中")
        let sIdle = cliSession("d1:claude:idle", title: "空闲")

        let snapshot = CliAttentionSnapshot(sessions: [
            view(sErr.key, phase: .error),
            view(sNeeds.key, phase: .needsYou),
            view(sDisp.key, phase: .dispatched),
            view(sRev.key, phase: .reviewing),
            view(sWork.key, phase: .working),
            view(sIdle.key, phase: .idle),
        ], needsYou: 2, unread: 0)

        let chips = CliAttentionFiltering.chips(
            for: [sErr, sNeeds, sDisp, sRev, sWork, sIdle],
            attention: snapshot
        )
        XCTAssertEqual(chips, [
            CliAttentionFilterChip(filter: .error, count: 1),
            CliAttentionFilterChip(filter: .needsYou, count: 1),
            CliAttentionFilterChip(filter: .dispatched, count: 2),
        ])
        XCTAssertEqual(chips.map(\.filter.label), ["出错", "等你处理", "派活中"])
    }

    func testChipsHiddenWhenAllZeroOrAttentionNil() {
        let sWork = cliSession("d1:claude:work", state: .running, title: "运行中")
        let onlyWorking = CliAttentionSnapshot(sessions: [
            view(sWork.key, phase: .working),
        ], needsYou: 0, unread: 0)

        XCTAssertTrue(CliAttentionFiltering.chips(for: [sWork], attention: onlyWorking).isEmpty)
        XCTAssertTrue(CliAttentionFiltering.chips(for: [sWork], attention: nil).isEmpty)
        XCTAssertTrue(CliAttentionFiltering.chips(for: [], attention: onlyWorking).isEmpty)
    }

    func testFilterMatchesSelectedBucketAndCollapsesDirectory() {
        let sErr = cliSession("d1:claude:err", title: "构建失败")
        let sDecide = cliSession("d1:claude:decide", title: "是否发布")
        let sDone = cliSession("d1:claude:done", title: "跑完单测")
        let sDisp = cliSession("d1:claude:disp", title: "派活开发")
        let sRev = cliSession("d1:claude:rev", title: "Bot 验收")

        let snapshot = CliAttentionSnapshot(sessions: [
            view(sErr.key, phase: .error),
            view(sDecide.key, phase: .decide),
            view(sDone.key, phase: .done),
            view(sDisp.key, phase: .dispatched),
            view(sRev.key, phase: .reviewing),
        ], needsYou: 2, unread: 1)

        let active = [sErr, sDecide, sDone, sDisp, sRev]

        let dispatched = CliAttentionFiltering.apply(
            active: active,
            query: "",
            matchesQuery: { _ in true },
            selectedFilter: .dispatched,
            folded: false,
            attention: snapshot
        )
        XCTAssertEqual(dispatched.effectiveFilter, .dispatched)
        XCTAssertTrue(dispatched.collapsesDirectory)
        XCTAssertEqual(dispatched.displayedActive.map(\.key), [sDisp.key, sRev.key])
        // Chips still reflect all non-zero buckets so the user can switch filters directly.
        XCTAssertEqual(dispatched.chips.count, 4)

        let noneSelected = CliAttentionFiltering.apply(
            active: active,
            query: "",
            matchesQuery: { _ in true },
            selectedFilter: nil,
            folded: false,
            attention: snapshot
        )
        XCTAssertNil(noneSelected.effectiveFilter)
        XCTAssertFalse(noneSelected.collapsesDirectory)
        XCTAssertEqual(noneSelected.displayedActive.map(\.key), active.map(\.key))
    }

    func testSelectedFilterResetsWhenFoldedOrCountDropsToZero() {
        let sDone = cliSession("d1:claude:done", title: "已完成")
        let snapshot = CliAttentionSnapshot(sessions: [
            view(sDone.key, phase: .done),
        ], needsYou: 0, unread: 1)

        // Selected .error no longer has any session -> resets cleanly.
        let dropped = CliAttentionFiltering.apply(
            active: [sDone],
            query: "",
            matchesQuery: { _ in true },
            selectedFilter: .error,
            folded: false,
            attention: snapshot
        )
        XCTAssertNil(dropped.effectiveFilter)
        XCTAssertFalse(dropped.collapsesDirectory)
        XCTAssertEqual(dropped.displayedActive.map(\.key), [sDone.key])

        // Folded section clears effective filter so directory stays visible.
        let folded = CliAttentionFiltering.apply(
            active: [sDone],
            query: "",
            matchesQuery: { _ in true },
            selectedFilter: .done,
            folded: true,
            attention: snapshot
        )
        XCTAssertNil(folded.effectiveFilter)
        XCTAssertFalse(folded.collapsesDirectory)

        // When the selected session in an active filter turns idle after seen, keep the filter and session anchored
        // until selection switches away.
        let idleSnap = CliAttentionSnapshot(sessions: [
            view(sDone.key, phase: .idle),
        ], needsYou: 0, unread: 0)
        let pin = CliAttentionPin(key: sDone.key, index: 0, filter: .done, filterIndex: 0)
        let held = CliAttentionFiltering.apply(
            active: [sDone],
            query: "",
            matchesQuery: { _ in true },
            selectedFilter: .done,
            folded: false,
            attention: idleSnap,
            pin: pin,
            selectedKey: sDone.key
        )
        XCTAssertEqual(held.effectiveFilter, .done)
        XCTAssertTrue(held.collapsesDirectory)
        XCTAssertEqual(held.displayedActive.map(\.key), [sDone.key])
        XCTAssertEqual(held.chips, [CliAttentionFilterChip(filter: .done, count: 0)])
    }

    func testSearchRetainsMatchingAttentionSessionsAndUpdatesChips() {
        let s1 = cliSession("d1:claude:s1", title: "修复登录报错")
        let s2 = cliSession("d1:claude:s2", title: "修复样式问题")
        let s3 = cliSession("d1:claude:s3", title: "整理发布文档")
        let snapshot = CliAttentionSnapshot(sessions: [
            view(s1.key, phase: .error),
            view(s2.key, phase: .done),
            view(s3.key, phase: .needsYou),
        ], needsYou: 2, unread: 1)

        let result = CliAttentionFiltering.apply(
            active: [s1, s2, s3],
            query: "修复",
            matchesQuery: { CliSessions.matchesTerms($0.title, query: "修复") },
            selectedFilter: nil,
            folded: false,
            attention: snapshot
        )
        XCTAssertEqual(result.matchedActive.map(\.key), [s1.key, s2.key])
        XCTAssertEqual(result.displayedActive.map(\.key), [s1.key, s2.key])
        XCTAssertEqual(result.chips, [
            CliAttentionFilterChip(filter: .error, count: 1),
            CliAttentionFilterChip(filter: .done, count: 1),
        ])

        // Header count uses matched count while searching even when folded.
        XCTAssertEqual(
            CliAttentionFiltering.headerCount(matchedActiveCount: 2, folded: true, isSearching: true, attention: snapshot),
            2
        )
        XCTAssertEqual(
            CliAttentionFiltering.headerCount(matchedActiveCount: 3, folded: true, isSearching: false, attention: snapshot),
            2
        )
    }

    func testPeekExtractLastUserAndReplyFromConversationAndFallbacks() {
        let items: [CliItem] = [
            CliItem(id: "u1", ts: 10, kind: .user, text: "第一轮问题", turnId: "t1", turnInfo: CliTurnInfo(state: .ended, startedAt: 10, endedAt: 20, hasDetails: false, revision: "r1")),
            CliItem(id: "a1", ts: 15, kind: .assistant, text: "第一轮回答", turnId: "t1"),
            CliItem(id: "u2", ts: 30, kind: .user, text: "请检查\n多行用户消息", turnId: "t2", turnInfo: CliTurnInfo(state: .ended, startedAt: 30, endedAt: 50, hasDetails: true, revision: "r2")),
            CliItem(id: "c2", ts: 35, kind: .assistant, text: "中间说明", turnId: "t2"),
            CliItem(id: "a2", ts: 45, kind: .assistant, text: "最终回复内容\n第二行", turnId: "t2"),
        ]
        var commentaryFixed = items
        commentaryFixed[3].replyPhase = "commentary"
        commentaryFixed[4].replyPhase = "final"

        let extracted = CliSessionPeekExtract.messages(from: commentaryFixed, active: false)
        XCTAssertEqual(extracted.lastUser, "请检查 多行用户消息")
        XCTAssertEqual(extracted.lastReply, "最终回复内容\n第二行")

        // Active turn with only preview falls back to turn preview.
        let runningItems: [CliItem] = [
            CliItem(
                id: "u3", ts: 60, kind: .user, text: "", images: ["/api/cli-agents/images/abc"],
                turnId: "t3",
                turnInfo: CliTurnInfo(state: .running, startedAt: 60, endedAt: nil, hasDetails: true, revision: "r3", preview: "正在整理日志…")
            ),
        ]
        let running = CliSessionPeekExtract.messages(from: runningItems, active: true)
        XCTAssertEqual(running.lastUser, "[图片]")
        XCTAssertEqual(running.lastReply, "正在整理日志…")

        // Empty transcript falls back to launch echo if available.
        let echoed = CliSessionPeekExtract.messages(from: [], active: true, echoUserText: "帮我看一下构建日志\n谢谢")
        XCTAssertEqual(echoed.lastUser, "帮我看一下构建日志 谢谢")
        XCTAssertNil(echoed.lastReply)
    }
}
