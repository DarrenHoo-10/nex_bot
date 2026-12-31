import XCTest
import Observation
@testable import NexClientKit

// Models, frames, helpers and the HTTP client of Agent mode.

func cliSessionJSON(_ key: String = "d1:claude:s1", device: String = "d1", cwd: String = "/work/app", state: String = "idle", online: Bool = true,
                    hidden: Bool = false, archived: Bool = false, liveIn: String? = "nexbot", terminal: String? = "term-1", at: Int = 1000, title: String = "修复登录") -> [String: Any] {
    var s: [String: Any] = ["mobileNotify": true, "key": key, "deviceId": device, "hidden": hidden, "online": online, "engine": "claude", "nativeId": "s1", "configDir": "",
                            "cwd": cwd, "title": title, "state": state, "lastActivityAt": at]
    if archived { s["archived"] = true }
    if let liveIn { s["liveIn"] = liveIn }
    if let terminal { s["terminal"] = terminal }
    return s
}

func cliSession(_ key: String = "d1:claude:s1", device: String = "d1", cwd: String = "/work/app", state: CliSessionState = .idle, online: Bool = true,
                hidden: Bool = false, archived: Bool = false, liveIn: CliLiveIn? = .nexbot, terminal: String? = "term-1", at: Int = 1000, engine: CliEngine = .claude, title: String = "修复登录") -> CliSession {
    CliSession(key: key, deviceId: device, hidden: hidden, archived: archived, online: online, engine: engine, nativeId: "s1", cwd: cwd, title: title, state: state,
               liveIn: liveIn, terminal: terminal, lastActivityAt: at)
}

func cliRequest(_ id: String = "r1", key: String = "d1:claude:s1", kind: CliRequestKind = .permission, expires: Int = 10_000, questions: [CliQuestion]? = nil) -> CliRequest {
    CliRequest(id: id, key: key, kind: kind, tool: "Bash", summary: "rm -rf build", questions: questions, createdAt: 1, expiresAt: expires)
}

final class CliAgentsTests: XCTestCase {
    func testHarnessInstallRequiresExplicitDeviceSupport() throws {
        var row: [String: Any] = ["engine": "codex", "installed": false, "canUpgrade": true, "running": 0]
        XCTAssertNil(try decode(CliHarnessStatus.self, row).canInstall)
        XCTAssertNil(try decode(CliHarnessStatus.self, row).updateAvailable)
        row["updateAvailable"] = false
        XCTAssertEqual(try decode(CliHarnessStatus.self, row).updateAvailable, false)
        row["canInstall"] = true
        XCTAssertEqual(try decode(CliHarnessStatus.self, row).canInstall, true)
    }

    func testAutoApprovalUsesWorkspaceRulesAndProviderSelection() throws {
        let defaults = try decode(AutoApprovalSettings.self, ["enabled": false, "selection": NSNull(), "available": true,
                                                               "script": "", "defaultScript": "default", "version": 0] as [String: Any])
        XCTAssertNil(defaults.selection)
        XCTAssertEqual(defaults.rules, "default")
        let custom = try decode(AutoApprovalSettings.self, ["enabled": true, "available": true, "version": 2,
            "selection": ["connectionId": "primary", "model": "custom"], "script": "only read", "defaultScript": "default"] as [String: Any])
        XCTAssertEqual(custom.selection?.model, "custom")
        XCTAssertEqual(custom.rules, "only read")
    }

    func testSentPasteRangesRoundTripAndSplitBeforeAnnotations() throws {
        let text = "🙂\n\n  粘贴\n\n引用「段落」\n注释：检查"
        let item = try decode(CliItem.self, ["id": "user", "ts": 1, "kind": "user", "text": text,
                                             "pasteRanges": [["start": 4, "length": 4]]])
        let cached = try JSONDecoder().decode(CliItem.self, from: JSONEncoder().encode(item))
        let result = CliPasteRange.split(cached.text, ranges: cached.pasteRanges)
        XCTAssertEqual(result.pastes, ["  粘贴"])
        XCTAssertEqual(CliTranscript.parseSentAnnotations(result.text).text, "🙂")
        XCTAssertEqual(CliPasteRange.split(text, ranges: [.init(start: 1, length: 3)]).text, text)
        XCTAssertEqual(CliPasteRange.split(text, ranges: [.init(start: 0, length: 1)]).text, text)
    }

    func testCommandCatalogKeepsCommandAndSkillInvocationSeparate() throws {
        let old = try JSONDecoder().decode(ChatSkillCatalog.self, from: Data(#"{"skills":[]}"#.utf8))
        XCTAssertNil(old.commands)
        var session = cliSessionJSON()
        session["commands"] = [["name": "compact", "description": "压缩上下文"]]
        let decoded = try JSONDecoder().decode(CliSession.self, from: JSONSerialization.data(withJSONObject: session))
        XCTAssertEqual(decoded.commands.first?.isCommand, true)
        XCTAssertEqual(decoded.commands.first?.adding(to: "", engine: .codex), "/compact ")
        let json = #"{"skills":[{"name":"review","description":""}],"commands":[{"name":"review","description":"Review changes"}]}"#
        let catalog = try JSONDecoder().decode(ChatSkillCatalog.self, from: Data(json.utf8))
        let command = try XCTUnwrap(catalog.commands?.first).asCommand()
        let skill = try XCTUnwrap(catalog.skills.first)
        XCTAssertNotEqual(command.id, skill.id)
        XCTAssertEqual(command.adding(to: "diff", engine: .codex), "/review diff")
        XCTAssertEqual(skill.adding(to: "diff", engine: .codex), "$review diff")
    }

    func testBackgroundTaskUsesShortTitle() {
        let output = "Command running in background with ID: task-1"
        var item = CliItem(id: "job", ts: 1, kind: .tool, name: "Bash",
                           input: #"{"command":"cd \"D:/temporary worktree\" && corepack pnpm exec vite --port 5199"}"#,
                           status: .ok, output: output)
        XCTAssertEqual(CliTranscript.backgroundTaskTitle(item), "Vite 开发服务器")
        item.input = #"{"command":"pnpm test","description":"  验证\n 界面 "}"#
        XCTAssertEqual(CliTranscript.backgroundTaskTitle(item), "验证 界面")
        item.input = "node scripts/check.mjs --detail"
        XCTAssertEqual(CliTranscript.backgroundTaskTitle(item), "check.mjs")
        item.output = nil
        XCTAssertNil(CliTranscript.backgroundTaskTitle(item))
    }
    func decode<T: Decodable>(_ type: T.Type, _ object: Any) throws -> T {
        try JSONDecoder().decode(type, from: JSONSerialization.data(withJSONObject: object))
    }

    // MARK: Models

    func testTranscriptHidesCommandRecordsAndWordsModelFailures() {
        let items = [
            CliItem(id: "c1", ts: 1, kind: .user, text: "<command-name>/model</command-name>\n  <command-args>sonnet</command-args>"),
            CliItem(id: "c2", ts: 2, kind: .user, text: "<local-command-stdout>Set model to Sonnet 5.5</local-command-stdout>"),
            CliItem(id: "u1", ts: 3, kind: .user, text: "帮我做一个贪吃蛇"),
            CliItem(id: "e1", ts: 4, kind: .notice, text: "API Error: Request rejected (429) · Qoder: usage limit reached: the account's credits are used up (0 / 0 credits)", level: .error),
            CliItem(id: "e2", ts: 5, kind: .notice, text: "电脑离线", level: .error),
        ]
        let blocks = CliTranscript.group(items)
        XCTAssertEqual(blocks.map(\.id), ["u1", "e1", "e2"])
        XCTAssertEqual(blocks[1], .notice(id: "e1", level: .error, text: "模型调用失败：模型服务的额度已用完"))
        XCTAssertEqual(blocks[2], .notice(id: "e2", level: .error, text: "电脑离线"))
        XCTAssertFalse(CliTranscript.isCommandRecord("what does <command-name> mean?"))
        XCTAssertEqual(CliTranscript.modelFailureReason("API Error: 529 {\"type\":\"overloaded_error\"}"), "模型服务暂时不可用")
        XCTAssertEqual(CliTranscript.modelFailureReason("Connection error."), "连接不上模型服务")
        XCTAssertEqual(CliTranscript.modelFailureReason("API Error: 403 Request not allowed"), "模型服务拒绝了当前网络，请检查代理")
        XCTAssertEqual(CliTranscript.modelFailureReason("HTTP 500: boom"), "模型服务暂时不可用")
        XCTAssertEqual(CliTranscript.modelFailureReason("Request timed out"), "模型服务响应超时")
    }

    func testTranscriptFoldsRepeatedErrorsAndHidesRecoveredErrorsIntoDetails() {
        let grouped = CliTranscript.group([
            CliItem(id: "u1", ts: 1, kind: .user, text: "查一下"),
            CliItem(id: "e1", ts: 2, kind: .notice, text: "Connection error.", level: .error),
            CliItem(id: "e2", ts: 3, kind: .notice, text: "ECONNRESET: Connection error.", level: .error),
            CliItem(id: "e3", ts: 4, kind: .notice, text: "任务未能完成，请稍后再试。", level: .error),
            CliItem(id: "e4", ts: 5, kind: .notice, text: "任务未能完成，请稍后再试。", level: .error),
        ])
        XCTAssertEqual(grouped.map(\.id), ["u1", "e1", "e3"])
        XCTAssertEqual(grouped[1], .notice(id: "e1", level: .error, text: "模型调用失败：连接不上模型服务（×2）"))
        XCTAssertEqual(grouped[2], .notice(id: "e3", level: .error, text: "任务未能完成，请稍后再试。（×2）"))

        let legacy = CliTranscript.conversation([
            CliItem(id: "u1", ts: 1, kind: .user, text: "优化性能"),
            CliItem(id: "e1", ts: 2, kind: .notice, text: "任务未能完成，请稍后再试。", level: .error),
            CliItem(id: "e2", ts: 3, kind: .notice, text: "任务未能完成，请稍后再试。", level: .error),
            CliItem(id: "t1", ts: 4, kind: .tool, name: "Bash", input: "ls", status: .ok),
            CliItem(id: "a1", ts: 5, kind: .assistant, text: "已完成优化"),
        ], active: false)
        XCTAssertEqual(legacy.first?.items.map(\.id), ["u1", "a1"])
        XCTAssertEqual(legacy.first?.localDetails?.map(\.id), ["e1", "e2", "t1"])

        var head = CliItem(id: "u1", ts: 1, kind: .user, text: "优化性能", turnId: "t1")
        head.turnInfo = CliTurnInfo(state: .ended, startedAt: 1, endedAt: 1000, hasDetails: true, revision: "r1")
        let projectedEnded = CliTranscript.conversation([
            head,
            CliItem(id: "e1", ts: 2, kind: .notice, text: "任务未能完成，请稍后再试。", level: .error, turnId: "t1"),
            CliItem(id: "e2", ts: 3, kind: .notice, text: "任务未能完成，请稍后再试。", level: .error, turnId: "t1"),
        ], active: false)
        XCTAssertEqual(projectedEnded.first?.items.map(\.id), ["u1"])

        var failedHead = CliItem(id: "u2", ts: 1, kind: .user, text: "进度如何了", turnId: "t2")
        failedHead.turnInfo = CliTurnInfo(state: .failed, startedAt: 1, endedAt: 10, hasDetails: false, revision: "r2")
        let projectedFailed = CliTranscript.conversation([
            failedHead,
            CliItem(id: "e1", ts: 2, kind: .notice, text: "任务未能完成，请稍后再试。", level: .error, turnId: "t2"),
            CliItem(id: "e2", ts: 3, kind: .notice, text: "任务未能完成，请稍后再试。", level: .error, turnId: "t2"),
        ], active: false)
        XCTAssertEqual(projectedFailed.first?.items.map(\.id), ["u2", "e1"])
        XCTAssertEqual(projectedFailed.first?.items.last?.text, "任务未能完成，请稍后再试。（×2）")
    }

    func testTranscriptUnwrapsPastedTextAndMarksReplyConclusions() {
        let items = [
            CliItem(id: "u1", ts: 1, kind: .user, text: "<pasted_content id=\"e93a\">\n修一下\n</pasted_content id=\"e93a\">"),
            CliItem(id: "a1", ts: 2, kind: .assistant, text: "先看看"),
            CliItem(id: "a2", ts: 3, kind: .assistant, text: "改好了"),
            CliItem(id: "u2", ts: 4, kind: .user, text: "谢谢"),
        ]
        let blocks = CliTranscript.group(items)
        guard case .user(let first) = blocks[0] else { return XCTFail("expected the user's message") }
        XCTAssertEqual(first.text, "修一下")
        XCTAssertEqual(CliTranscript.replyTails(blocks), ["a2"])
        XCTAssertEqual(CliTranscript.unwrapPastedContent("what is pasted_content?"), "what is pasted_content?")
    }

    func testTranslatableRepliesAndEnglishDetection() throws {
        let streaming = [
            CliItem(id: "u1", ts: 1, kind: .user, text: "fix"),
            CliItem(id: "a1", ts: 2, kind: .assistant, text: "Checking files first."),
            CliItem(id: "t1", ts: 3, kind: .tool, name: "Read", input: "a.swift", status: .running),
            CliItem(id: "a2", ts: 4, kind: .assistant, text: "Streaming tail..."),
        ]
        XCTAssertEqual(CliTranscript.translatableReplies(streaming, running: true), ["a1"])
        XCTAssertEqual(CliTranscript.translatableReplies(streaming, running: false), ["a1", "a2"])

        var finalItem = CliItem(id: "a1", ts: 2, kind: .assistant, text: "All done.")
        finalItem.replyPhase = "final"
        let explicitFinal = [
            CliItem(id: "u1", ts: 1, kind: .user, text: "fix"),
            finalItem,
        ]
        XCTAssertEqual(CliTranscript.translatableReplies(explicitFinal, running: true), ["a1"])

        let technical = "已完成检查。\n\n### Hook failed（P1）\n\n请用 PowerShell 运行 git push origin main。"
        XCTAssertTrue(CliTranscript.hasEnglishCandidate(technical))
        XCTAssertFalse(CliTranscript.canOfferManualTranslation(technical))
        XCTAssertTrue(CliTranscript.hasEnglishCandidate("已更新 TokenDance Desktop UI 和 React。"))
        XCTAssertTrue(CliTranscript.hasEnglishCandidate("结论：Restart now."))
        XCTAssertFalse(CliTranscript.hasEnglishCandidate("检查完成。"))
        XCTAssertFalse(CliTranscript.hasEnglishCandidate("请看 `src/api.ts`：\n```ts\nconst value = true;\n```\nINFO: application started"))
        XCTAssertTrue(CliTranscript.hasEnglishCandidate("检查结果：The tests passed."))
        XCTAssertTrue(CliTranscript.canOfferManualTranslation("Please restart the server."))
        XCTAssertTrue(CliTranscript.canOfferManualTranslation("已修复。The streaming handler now translates properly."))
        XCTAssertFalse(CliTranscript.canOfferManualTranslation("已修复 `src/api.ts` 中的 React 问题。\n```ts\nconst restartServerNow = true;\n```"))
        XCTAssertFalse(CliTranscript.canOfferManualTranslation("请看下面：\n```ts\nconst unclosedStreamingCode = 1;"))
        XCTAssertFalse(CliTranscript.canOfferManualTranslation("已完成本机排查，修复了 TokenDance Desktop UI 的注册协议和配额上报问题，现在刷新页面就能看到数据了。"))
        XCTAssertFalse(CliTranscript.canOfferManualTranslation("已更新 collector-sidecar.test.ts 和 build.gradle.kts 中的配置。\n```ts\nconst fallbackRuleEnabled = true;\n```"))
        XCTAssertTrue(CliTranscript.canOfferManualTranslation("已修好。The worker now persists verdicts in collector-sidecar.test.ts."))

        let page: CliItemsPage = try decode(CliItemsPage.self, [
            "items": [],
            "more": false,
            "translationEnabled": true,
            "translationVerdicts": [
                "a1": ["verdict": "chinese", "offerManual": false, "decidedBy": "jev"]
            ]
        ])
        XCTAssertEqual(page.translationVerdicts["a1"], CliTranslationVerdict(verdict: "chinese", offerManual: false, decidedBy: "jev"))
        XCTAssertFalse(page.translationAuto)
        let autoPage: CliItemsPage = try decode(CliItemsPage.self, [
            "items": [],
            "more": false,
            "translationEnabled": true,
            "translationAuto": true,
        ])
        XCTAssertTrue(autoPage.translationAuto)
        let passiveSettings: CliTranslationSettings = try decode(CliTranslationSettings.self, [
            "available": true,
            "version": 1,
        ])
        XCTAssertFalse(passiveSettings.auto)
        let autoSettings: CliTranslationSettings = try decode(CliTranslationSettings.self, [
            "available": true,
            "version": 1,
            "auto": true,
        ])
        XCTAssertTrue(autoSettings.auto)
    }

    @MainActor
    func testTranslationRevisionChangesWithoutTogglingTheService() async throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: "translation-\(UUID().uuidString)"))
        let model = CliAgentsModel(client: { fatalError("unexpected request") }, defaults: defaults)
        model.applyTranslationEnabled(true, auto: false, version: 1)
        model.applyTranslationEnabled(true, auto: true, version: 2)
        model.applyTranslationEnabled(false, auto: false, version: 1)
        XCTAssertEqual(model.translationVersion, 2)
        model.stop()
        XCTAssertEqual(model.translationVersion, 0)
    }

    func testTranslationTagsRequireExactSourceAndRecheckExpiredFallbacks() throws {
        let source = "检查完成，含 Emoji 🚀。"
        let hash = LocalContentCache.digest(source)
        var tag: [String: Any] = [
            "verdict": "chinese", "offerManual": false, "decision": "skip", "decidedBy": "jev",
            "policyVersion": 2, "sourceHash": hash, "confidence": 0.98,
        ]
        let page = try decode(CliItemsPage.self, ["items": [], "translationVerdicts": ["msg": tag]])
        let verdict = try XCTUnwrap(page.translationVerdicts["msg"])
        XCTAssertTrue(verdict.skipsAutomaticTranslation(of: source, now: 1_000))
        XCTAssertFalse(verdict.skipsAutomaticTranslation(of: source + " Restart now.", now: 1_000))
        XCTAssertEqual(verdict.confidence, 0.98)
        let response = try decode(CliTranslationResponse.self, tag)
        XCTAssertEqual(response.tag, verdict)
        tag["decidedBy"] = "rule"
        tag["retryAt"] = 1_500
        tag.removeValue(forKey: "confidence")
        let fallback = try XCTUnwrap(try decode(CliTranslationResponse.self, tag).tag)
        XCTAssertTrue(fallback.skipsAutomaticTranslation(of: source, now: 1_499))
        XCTAssertFalse(fallback.skipsAutomaticTranslation(of: source, now: 1_500))
        tag["policyVersion"] = 1
        XCTAssertFalse(try decode(CliTranslationVerdict.self, tag).skipsAutomaticTranslation(of: source, now: 1_000))
        let legacy = CliTranslationVerdict(verdict: "chinese", offerManual: false, decidedBy: "rule")
        XCTAssertFalse(legacy.skipsAutomaticTranslation(of: source, now: 1_000))
        var needsTranslation = verdict
        needsTranslation.decision = "translate"
        XCTAssertFalse(needsTranslation.skipsAutomaticTranslation(of: source, now: 1_000))
    }

    func testOnlyPromptlessTailsGetExtendedPrefetch() {
        let tail = [
            CliItem(id: "cmd", ts: 1, kind: .user, text: "<command-name>/model</command-name>"),
            CliItem(id: "result", ts: 2, kind: .user, text: "<local-command-stdout>ok</local-command-stdout>"),
            CliItem(id: "interrupt", ts: 3, kind: .user, text: "[Request interrupted by user]"),
            CliItem(id: "t", ts: 4, kind: .tool, name: "Read")
        ]
        let prompt = CliItem(id: "u", ts: 0, kind: .user, text: "检查登录流程")
        XCTAssertEqual(CliTranscript.userTurns(tail), 0)
        XCTAssertTrue(CliTranscript.shouldLoadEarlierTurns([prompt] + tail, pages: 5))
        XCTAssertFalse(CliTranscript.shouldLoadEarlierTurns([prompt] + tail, pages: 6))
        XCTAssertTrue(CliTranscript.shouldLoadEarlierTurns(tail, pages: 6))
        XCTAssertTrue(CliTranscript.shouldLoadEarlierTurns(tail, pages: 23))
        XCTAssertFalse(CliTranscript.shouldLoadEarlierTurns(tail, pages: 24))
        XCTAssertFalse(CliTranscript.shouldLoadEarlierTurns([], pages: 0))
    }

    func testConversationUsesFirstItemMetadataAndDoesNotExposePlaceholders() throws {
        let page = try decode(CliItemsPage.self, [
            "view": "conversation", "epoch": 9, "more": true,
            "items": [
                ["id": "u", "ts": 2, "kind": "user", "text": "做个页面", "turnId": "raw",
                 "turnInfo": ["state": "ended", "startedAt": 1, "endedAt": 2501, "revision": "done", "hasDetails": true, "pages": ["/work/index.html"]]],
                ["id": "g", "ts": 3, "kind": "user", "text": "使用蓝色", "turnId": "raw"],
                ["id": "a", "ts": 4, "kind": "assistant", "text": "改好了", "replyPhase": "final", "turnId": "raw"],
                ["id": "file", "ts": 5, "kind": "assistant", "text": "index.html", "replyPhase": "artifact", "turnId": "raw"],
                ["id": "stop", "ts": 3000, "kind": "notice", "level": "info", "text": "已中断", "turnId": "interrupted",
                 "turnInfo": ["state": "aborted", "startedAt": 2700, "revision": "stop", "hasDetails": true]],
                ["id": "placeholder", "ts": 3100, "kind": "turn", "phase": "started", "turnId": "running",
                 "turnInfo": ["state": "running", "startedAt": 3100, "revision": "live", "hasDetails": true, "preview": "已定位原因", "activity": "正在读取文件"]]
            ]
        ])
        XCTAssertEqual(page.view, "conversation")
        let roundTrip = try JSONDecoder().decode([CliItem].self, from: JSONEncoder().encode(page.items))
        XCTAssertEqual(roundTrip, page.items)
        let turns = CliTranscript.conversation(roundTrip, active: true)
        XCTAssertEqual(turns.map(\.id), ["raw", "interrupted", "running"])
        XCTAssertEqual(turns.flatMap(\.items).map(\.id), ["u", "g", "a", "file", "stop"])
        XCTAssertEqual(turns.first?.conclusion?.id, "a")
        XCTAssertEqual(turns.first?.info.pages, ["/work/index.html"])
        var activeWithFinal = page.items
        activeWithFinal[0].turnInfo?.state = .running
        activeWithFinal[0].turnInfo?.preview = "不应重复显示"
        let finished = CliTranscript.conversation(activeWithFinal, active: true).first
        XCTAssertEqual(finished?.showsProgress, false)
        XCTAssertNil(finished?.preview)
        XCTAssertEqual(turns.first?.info.durationMs, 2500)
        XCTAssertEqual(turns.last?.preview, "已定位原因")
        XCTAssertEqual(turns.last?.info.activity, "正在读取文件")
        XCTAssertTrue(turns.allSatisfy { $0.localDetails == nil })
        XCTAssertFalse(CliTranscript.shouldLoadEarlierTurns(page.items, pages: 0))
    }

    func testLiveReplyReuseTracksHeaderAndSameLengthEdits() throws {
        let page = try decode(CliItemsPage.self, [
            "view": "conversation", "epoch": 1, "more": false,
            "items": [
                ["id": "h", "kind": "user", "ts": 1, "text": "旧", "turnId": "first",
                 "turnInfo": ["state": "ended", "startedAt": 1, "hasDetails": false, "revision": "done"]],
                ["id": "u", "kind": "user", "ts": 2, "text": "问题", "turnId": "last",
                 "turnInfo": ["state": "running", "startedAt": 2, "hasDetails": true, "revision": "r1"]],
                ["id": "a", "kind": "assistant", "ts": 3, "seq": 3, "text": "甲", "turnId": "last"]
            ]
        ])
        let previous = page.items
        let last = try XCTUnwrap(CliTranscript.conversation(previous, active: true).last)
        var items = previous
        items[1].turnInfo?.revision = "r2"
        items[1].turnInfo?.pages = ["/index.html"]
        items[2].text = "乙"
        func update() -> CliConversationTurn? {
            CliTranscript.updatedLiveReply(last, previous: previous, items: items, active: true)
        }
        let updated = try XCTUnwrap(update())
        let full = try XCTUnwrap(CliTranscript.conversation(items, active: true).last)
        XCTAssertEqual(updated.items, full.items)
        XCTAssertEqual(updated.info, full.info)
        XCTAssertEqual(updated.conclusion?.text, "乙")
        items[0].text = "改"
        XCTAssertNil(update())
        items[0] = previous[0]
        items[1].images = ["photo"]
        XCTAssertNil(update())
        items[1] = previous[1]
        items[1].turnInfo?.state = .ended
        XCTAssertNil(update())
        items[1] = previous[1]
        items[2].replyPhase = "final"
        XCTAssertNil(update())
        items.removeFirst()
        XCTAssertNil(update())
    }

    func testClassicLiveReplyReuseKeepsDetailsAndRejectsBoundaryChanges() throws {
        let previous = [
            CliItem(id: "old", ts: 1, kind: .user, text: "之前"),
            CliItem(id: "start", ts: 2, kind: .turn, phase: .started),
            CliItem(id: "u", ts: 3, kind: .user, text: "问题"),
            CliItem(id: "a", ts: 4, kind: .assistant, text: "回")
        ]
        let last = try XCTUnwrap(CliTranscript.conversation(previous, active: true).last)
        var next = previous
        next[3].text += "复"
        next[3].ts += 1
        let update = try XCTUnwrap(CliTranscript.updatedLiveReply(last, previous: previous, items: next, active: true))
        let full = try XCTUnwrap(CliTranscript.conversation(next, active: true).last)
        XCTAssertEqual(update.items, full.items)
        XCTAssertEqual(update.localDetails, full.localDetails)
        XCTAssertEqual(update.info, full.info)
        XCTAssertNil(CliTranscript.updatedLiveReply(last, previous: previous, items: next, active: false))
        next[3].text = " "
        XCTAssertNil(CliTranscript.updatedLiveReply(last, previous: previous, items: next, active: true))
        next[3] = CliItem(id: "a", ts: 5, kind: .tool, name: "Read")
        XCTAssertNil(CliTranscript.updatedLiveReply(last, previous: previous, items: next, active: true))
    }

    func testPendingQueueFollowsTheStreamAsItMovesToAPreview() throws {
        let page = try decode(CliItemsPage.self, [
            "view": "conversation", "epoch": 1, "more": false,
            "items": [
                ["id": "u", "kind": "user", "ts": 1, "text": "检查账号", "turnId": "t",
                 "turnInfo": ["state": "running", "startedAt": 1, "hasDetails": true, "revision": "r1", "provisionalId": "a"]],
                ["id": "a", "kind": "assistant", "ts": 5, "text": "正在查看账号列表", "turnId": "t"]
            ]
        ])
        let live = try XCTUnwrap(CliTranscript.conversation(page.items, active: true).last)
        let guide = CliItem(id: "guide:1", ts: 6, kind: .user, text: "先看本机")
        let displayed = page.items + [guide]
        XCTAssertEqual(live.pendingQueueStart(in: displayed), 2)
        var user = page.items[0]
        user.turnInfo?.provisionalId = nil
        user.turnInfo?.preview = page.items[1].text
        let preview = try XCTUnwrap(CliTranscript.conversation([user], active: true).last)
        XCTAssertEqual(preview.pendingQueueStart(in: [user]), 1)
        XCTAssertEqual(preview.pendingQueueStart(in: displayed), 3)
        user.turnInfo?.state = .ended
        XCTAssertEqual(CliTranscript.conversation([user], active: false).last?.pendingQueueStart(in: displayed), 0)
    }

    func testGuidedProgressStaysAboveTheAnnotationAndIsNotTheConclusion() throws {
        let page = try decode(CliItemsPage.self, [
            "view": "conversation", "epoch": 1, "more": false,
            "items": [
                ["id": "u", "kind": "user", "ts": 1, "text": "检查", "turnId": "t",
                 "turnInfo": ["state": "running", "startedAt": 1, "hasDetails": true, "revision": "r"]],
                ["id": "a", "kind": "assistant", "ts": 3, "text": "正在检查", "turnId": "t"],
                ["id": "g", "kind": "user", "ts": 2, "text": "引用「检查」\n注释：换个方向", "turnId": "t"],
                ["id": "b", "kind": "assistant", "ts": 4, "text": "调整后的回答", "turnId": "t", "replyPhase": "final"]
            ]
        ])
        let partial = CliTranscript.conversation(Array(page.items.prefix(3)), active: true).first
        XCTAssertNil(partial?.conclusion)
        let turn = try XCTUnwrap(CliTranscript.conversation(page.items, active: true).first)
        XCTAssertEqual(turn.items.map(\.id), ["u", "a", "g", "b"])
        XCTAssertEqual(turn.conclusion?.id, "b")
        XCTAssertEqual(CliTranscript.parseSentAnnotations(turn.items[2].text).annotations.first?.body, "换个方向")
    }

    func testClassicRunningTurnKeepsLiveTextAndHidesToolDetails() {
        let prompt = CliItem(id: "u", ts: 1, kind: .user, text: "看看")
        let maybe = CliItem(id: "a", ts: 2, kind: .assistant, text: "已完成检查")
        let tool = CliItem(id: "t", ts: 3, kind: .tool, name: "Bash", input: "private input")
        let thinking = CliItem(id: "h", ts: 4, kind: .thinking, text: "private thinking")
        let provisional = CliTranscript.conversation([prompt, maybe], active: true).first
        XCTAssertEqual(provisional?.info.provisionalId, "a")
        XCTAssertEqual(provisional?.items.last?.id, "a")
        XCTAssertNil(provisional?.preview)
        let promoted = CliTranscript.conversation([prompt, maybe], active: false).first
        XCTAssertEqual(promoted?.items.last?.id, "a")
        XCTAssertEqual(promoted?.items.last?.replyPhase, "final")
        var latest = CliItem(id: "p", ts: 5, kind: .assistant, text: "正在修复")
        latest.replyPhase = "commentary"
        let live = CliTranscript.conversation([prompt, maybe, tool, thinking, latest], active: true).first
        XCTAssertEqual(live?.items.map(\.id), ["u", "a", "p"])
        XCTAssertEqual(live?.items.last?.text, "正在修复")
        XCTAssertNil(live?.preview)
        XCTAssertEqual(live?.localDetails?.map(\.id), ["a", "t", "h", "p"])
        let error = CliItem(id: "e", ts: 6, kind: .notice, text: "电脑离线", level: .error)
        let failed = CliTranscript.conversation([prompt, maybe, tool, thinking, latest, error], active: false).first
        XCTAssertEqual(failed?.items.map(\.id), ["u", "e"])
        XCTAssertEqual(failed?.info.state, .failed)
        XCTAssertNil(failed?.preview)
    }

    func testCompactSnapshotReplacesTheWholeTurnWithoutDroppingLoadedHistory() {
        let older = CliItem(id: "old", ts: 1, kind: .user, seq: 1, turnId: "older")
        let oldFirst = CliItem(id: "placeholder", ts: 2, kind: .turn, seq: 2, turnId: "anchor")
        let provisional = CliItem(id: "draft", ts: 5, kind: .assistant, seq: 5, turnId: "anchor")
        let head = CliItem(id: "visible", ts: 4, kind: .user, seq: 4, turnId: "anchor")
        let state = CliTranscript.SyncState(epoch: 1, items: [older, oldFirst, provisional], more: false)
        let next = CliTranscript.applySnapshot(state, items: [head], more: true, epoch: 1)
        XCTAssertEqual(next.items, [older, head])
        XCTAssertFalse(next.more)
        XCTAssertEqual(CliTranscript.applySnapshot(next, items: [head], more: true, epoch: 2).items, [head])
        let huge = (0..<215).map { CliItem(id: "g\($0)", ts: $0, kind: .user, turnId: "large") }
        let history = (0..<20).map { CliItem(id: "a\($0)", ts: $0, kind: .assistant, turnId: "raw\($0)") }
        let suffix = CliTranscript.cachedSuffix(history + huge)
        XCTAssertEqual(suffix.first?.id, "a1")
        XCTAssertEqual(Array(suffix.suffix(huge.count)), huge)
    }

    func testTaskNotificationsDoNotBecomeChatBubblesOrUserTurns() throws {
        let text = "<task-notification><task-id>task-1</task-id><output-file>/private/task.log</output-file><status>completed</status><summary>private output</summary></task-notification>"
        let runtimeSubagent = "<task-notification>\n<task-id>ab1e65b3c50f512f8</task-id>\n<tool-use-id>toolu_01LySzsZLx2y73GdRpGRSote</tool-use-id>\n<output-file>/tmp/ab1e65b3c50f512f8.output</output-file>\n<status>completed</status>\n<summary>Agent finished</summary>\n</task-notification>"
        let items = try decode([CliItem].self, [
            ["kind": "notice", "id": "new", "ts": 1, "level": "info", "text": "", "taskEnd": ["id": "task-1", "state": "completed"]],
            ["kind": "notice", "id": "legacy-notice", "ts": 2, "level": "info", "text": text],
            ["kind": "user", "id": "legacy-queued", "ts": 3, "queued": true, "text": text],
            ["kind": "user", "id": "cached-runtime", "ts": 4, "text": runtimeSubagent],
            ["kind": "user", "id": "pasted", "ts": 5, "text": text],
            ["kind": "user", "id": "queued-input", "ts": 6, "queued": true, "queuedByUser": true, "text": text],
        ])
        XCTAssertEqual(CliTranscript.group(items).map(\.id), ["pasted", "queued-input"])
        XCTAssertEqual(CliTranscript.userTurns(items), 2)
        XCTAssertTrue(items.prefix(4).allSatisfy(\.text.isEmpty))
    }

    func testAgentMessagesFoldIntoActivityInsteadOfUserBubbles() throws {
        let agentXml = "<agent-message from=\"a857eeb3b739a78b5\">\nRELEASE GATE PASSED.\n</agent-message>"
        let crossXml = "<cross-session-message from=\"uds:\\\\.\\pipe\\LOCAL\\cc-msg-abc\" from-name=\"nex-bot-fa\" from-mode=\"bypass\">\nCoordination update\n</cross-session-message>"
        let items = try decode([CliItem].self, [
            ["kind": "user", "id": "u1", "ts": 1000, "text": "发版验证"],
            ["kind": "tool", "id": "t1", "ts": 2000, "name": "Bash", "input": "ls", "status": "ok"],
            ["kind": "user", "id": "q-agent", "ts": 3000, "queued": true, "queuedByUser": true, "text": agentXml],
            ["kind": "user", "id": "q-cross", "ts": 4000, "queued": true, "queuedByUser": true, "text": crossXml],
            ["kind": "assistant", "id": "a1", "ts": 8000, "text": "全部通过"],
            ["kind": "user", "id": "u2", "ts": 9000, "text": "what does <agent-message> mean?"],
        ])
        XCTAssertEqual(CliTranscript.userTurns(items), 2)
        XCTAssertEqual(items[2].kind, .tool)
        XCTAssertEqual(items[2].name, "AgentMessage")
        XCTAssertEqual(items[2].input, "子 Agent a857eeb3")
        XCTAssertEqual(items[2].output, "RELEASE GATE PASSED.")
        XCTAssertEqual(items[3].kind, .tool)
        XCTAssertEqual(items[3].name, "AgentMessage")
        XCTAssertEqual(items[3].input, "会话 nex-bot-fa")
        XCTAssertEqual(items[3].output, "Coordination update")
        let turns = CliTranscript.conversation(items, active: false)
        XCTAssertEqual(turns.flatMap(\.items).map(\.id), ["u1", "a1", "u2"])
        XCTAssertEqual(turns.first?.localDetails?.map(\.id), ["t1", "q-agent", "q-cross"])
    }

    func testFailureTextProtectsCachedRoutineErrorsAndLeavesRepliesAlone() {
        let raw = #"{"type":"error","error":{"type":"service_unavailable_error","message":"private payload"}}"#
        let report = "定时任务「示例检查」\n" + raw
        let failed = AgentMessage(row: ["role": .string("system"), "kind": .string("error"), "content": .string(report)])
        XCTAssertEqual(failed.content, "定时任务「示例检查」\n模型服务暂时繁忙，请稍后再试。")
        XCTAssertEqual(AgentMessage(row: ["role": .string("assistant"), "content": .string(raw)]).content, raw)
        XCTAssertEqual(FailureText.message("错误 token: private", fallback: "提交失败"), "提交失败")
        XCTAssertEqual(FailureText.message("模型服务连接超时。请求地址：https://example.invalid"), "服务响应超时，请稍后重试")
    }

    func testHTTPStatusWordingWithoutServerText() {
        XCTAssertEqual(CoreClient.httpError(status: 502, data: Data("<html><h1>502 Bad Gateway</h1></html>".utf8)).message, "网关连接异常（502），请稍后重试")
        XCTAssertEqual(CoreClient.httpError(status: 400, data: Data(#"{"error":"名称不能为空"}"#.utf8)).message, "名称不能为空")
    }

    func testSnapshotDropsMalformedRows() throws {
        let snapshot = try decode(CliSnapshot.self, [
            "devices": [["id": "d1", "name": "办公室", "online": true, "cliAgents": ["engines": ["claude", "gemini"], "terminal": ["name": "herdr-core", "version": "1", "ready": true]]],
                        ["id": "d2"]],
            "sessions": [cliSessionJSON(), ["key": "broken"], cliSessionJSON("d1:codex:s2")],
            "requests": [["id": "r1", "key": "d1:claude:s1", "kind": "permission", "tool": "Bash", "summary": "ls", "createdAt": 1, "expiresAt": 2], ["id": 5]],
        ])
        XCTAssertEqual(snapshot.devices.map(\.id), ["d1"])
        XCTAssertEqual(snapshot.devices[0].cliAgents?.engines, [.claude], "an unknown engine is skipped")
        XCTAssertEqual(snapshot.sessions.map(\.key), ["d1:claude:s1", "d1:codex:s2"])
        XCTAssertEqual(snapshot.requests.map(\.id), ["r1"])
    }

    func testItemsDecodePerKind() throws {
        let page = try decode(CliItemsPage.self, [
            "items": [["id": "1", "ts": 1, "kind": "user", "text": "你好", "queued": true],
                      ["id": "2", "ts": 2, "kind": "tool", "name": "Bash", "input": "ls\n-la", "status": "ok", "output": "a"],
                      ["id": "3", "ts": 3, "kind": "notice", "level": "error", "text": "失败"],
                      ["id": "4", "ts": 4, "kind": "turn", "phase": "aborted"],
                      ["id": "5", "ts": 5, "kind": "tool", "name": "Bash"]],
            "more": true,
        ])
        XCTAssertEqual(page.items.map(\.id), ["1", "2", "3", "4"], "a tool without input and status is dropped")
        XCTAssertTrue(page.more)
        XCTAssertTrue(page.items[0].queued)
        XCTAssertEqual(page.items[1].status, .ok)
        XCTAssertEqual(page.items[3].phase, .aborted)
    }

    func testSupervisionReadsGlobalOverDefaults() throws {
        let value = try decode(CliSupervision.self, [
            "defaults": ["transientRetry": true, "usageLimit": false, "wakeup": false],
            "global": ["usageLimit": true],
            "workspaces": [["cwd": "/a"], ["cwd": "/b"]],
            "actions": [["status": "pending"], ["status": "done"], ["status": "pending"]],
        ])
        XCTAssertEqual(value.settings, CliSupervisionSettings(transientRetry: true, usageLimit: true, wakeup: false))
        XCTAssertEqual(value.overrides, 2)
        XCTAssertEqual(value.pending, 2)
        let empty = try decode(CliSupervision.self, [String: Any]())
        XCTAssertEqual(empty.settings, .defaults)
    }

    func testServerMessages() throws {
        func parse(_ object: [String: Any]) -> CliServerMessage? { CliServerMessage.parse(try! JSONSerialization.data(withJSONObject: object)) }
        guard case .list(let devices, let sessions)? = parse(["type": "list", "devices": [["id": "d1", "name": "A", "online": true]], "sessions": [cliSessionJSON()]]) else { return XCTFail("list") }
        XCTAssertEqual(devices.count, 1); XCTAssertEqual(sessions.count, 1)
        guard case .listDelta(let up, let rm, let dev, _)? = parse(["type": "list.delta", "upserts": [cliSessionJSON()], "removes": ["x"]]) else { return XCTFail("delta") }
        XCTAssertEqual(up.count, 1); XCTAssertEqual(rm, ["x"]); XCTAssertNil(dev)
        guard case .items(let key, let parsedItems, let reset, let more, let epoch, let removeIds, let view, _)? = parse(["type": "items", "key": "k", "view": "conversation", "items": [["id": "u1", "ts": 10, "seq": 2000, "kind": "user", "text": "hi"]], "reset": true, "epoch": 3, "removeIds": ["live-1"]]) else { return XCTFail("items") }
        XCTAssertEqual(view, "conversation")
        XCTAssertEqual(key, "k"); XCTAssertTrue(reset); XCTAssertNil(more); XCTAssertEqual(epoch, 3); XCTAssertEqual(removeIds, ["live-1"]); XCTAssertEqual(parsedItems.first?.seq, 2000)
        guard case .termOpened(let req, let sid, let cols, let rows, let observe)? = parse(["type": "term.opened", "req": "q", "sid": 7, "cols": 100, "rows": 30, "observe": true]) else { return XCTFail("opened") }
        XCTAssertEqual([req, "\(sid)", "\(cols)", "\(rows)", "\(observe)"], ["q", "7", "100", "30", "true"])
        guard case .termClosed(_, let reason)? = parse(["type": "term.closed", "sid": 7, "reason": "exited"]) else { return XCTFail("closed") }
        XCTAssertEqual(reason, "exited")
        guard case .error(let code, let errReq, _)? = parse(["type": "error", "code": "read_only", "req": "q"]) else { return XCTFail("error") }
        XCTAssertEqual(code, "read_only"); XCTAssertEqual(errReq, "q")
        guard case .requestResolved(_, let id, let by)? = parse(["type": "request.resolved", "key": "k", "id": "r1", "by": "terminal"]) else { return XCTFail("resolved") }
        XCTAssertEqual(id, "r1"); XCTAssertEqual(by, .terminal)
        guard case .requests(let rk, let reqs)? = parse(["type": "requests", "key": "k", "requests": [
            ["id": "a", "key": "k", "kind": "permission", "tool": "T", "summary": "s", "createdAt": 1, "expiresAt": 2],
            ["id": "b", "key": "other", "kind": "permission", "tool": "T", "summary": "s", "createdAt": 1, "expiresAt": 2]]]) else { return XCTFail("requests") }
        XCTAssertEqual(rk, "k"); XCTAssertEqual(reqs.map(\.id), ["a"], "a request of another session is dropped")
        guard case .pong? = parse(["type": "pong"]) else { return XCTFail("pong") }
        XCTAssertNil(parse(["type": "mystery"]))
        XCTAssertNil(CliServerMessage.parse(Data("not json".utf8)))
    }

    func testErrorText() {
        let known = CoreError(kind: .http, message: "", status: 409, code: "open_elsewhere")
        XCTAssertEqual(CliErrorText.text(for: known), "这个会话正在电脑上运行")
        XCTAssertEqual(CliErrorText.text(for: CoreError(kind: .http, message: "设备说：忙", status: 409, code: "busy")), "设备说：忙", "Core's own wording wins")
        XCTAssertEqual(CliErrorText.text(for: CoreError(kind: .network, message: "无法连接 Core")), "无法连接 Core")
    }

    // MARK: Frames

    func testFrameRoundTrip() {
        let data = CliFrame.input(sid: 0x0102_0304, payload: Data("ls\r".utf8)).encode()
        XCTAssertEqual([UInt8](data.prefix(5)), [0x02, 0x04, 0x03, 0x02, 0x01], "type, then sid little-endian")
        XCTAssertEqual(CliFrame.decode(data), .input(sid: 0x0102_0304, payload: Data("ls\r".utf8)))
        XCTAssertEqual(CliFrame.decode(Data([0x01, 9, 0, 0, 0, 0x41])), .output(sid: 9, payload: Data([0x41])))
        XCTAssertEqual(CliFrame.decode(Data([0x01, 9, 0, 0, 0])), .output(sid: 9, payload: Data()))
    }

    func testFrameRejectsBadInput() {
        XCTAssertNil(CliFrame.decode(Data([0x01, 0, 0, 0])), "short")
        XCTAssertNil(CliFrame.decode(Data([0x09, 0, 0, 0, 0, 1])), "unknown type")
        XCTAssertNil(CliFrame.decode(Data([0x01, 0, 0, 0, 0]) + Data(count: CliFrame.payloadMax + 1)), "too large")
        XCTAssertNotNil(CliFrame.decode(Data([0x01, 0, 0, 0, 0]) + Data(count: CliFrame.payloadMax)))
    }

    func testInputFramesSplit() {
        XCTAssertTrue(CliFrame.inputFrames(sid: 1, Data()).isEmpty)
        let frames = CliFrame.inputFrames(sid: 1, Data(count: CliFrame.payloadMax * 2 + 10))
        XCTAssertEqual(frames.map { $0.count - CliFrame.headerSize }, [CliFrame.payloadMax, CliFrame.payloadMax, 10])
    }

    // MARK: Sessions

    func testLabelsAndTone() {
        XCTAssertEqual(CliSessions.statusLabel(cliSession(state: .waiting)), "等你处理")
        XCTAssertEqual(CliSessions.statusLabel(cliSession(state: .running, online: false)), "电脑离线")
        XCTAssertEqual(CliSessions.tone(cliSession(state: .running, online: false)), .offline)
        XCTAssertEqual(CliSessions.tone(cliSession(state: .stopped)), .stopped)
        XCTAssertEqual(CliSessions.folderLabel("C:\\Users\\me\\proj"), "proj")
        XCTAssertEqual(CliSessions.folderLabel("/a/b/"), "b")
        XCTAssertEqual(CliSessions.folderLabel(""), "未知目录")
        XCTAssertEqual(CliSessions.folderLabel("/"), "/")
        XCTAssertEqual(CliSessions.title(cliSession(title: "  ")), "Claude 会话")
        XCTAssertEqual(CliSessions.title(cliSession(engine: .codex, title: "")), "Codex 会话")
        XCTAssertEqual(CliSessions.title(cliSession(title: " 修复 ")), "修复")
    }

    func testDispatchComputersAndSessionNamesUseManagedDeviceIDs() {
        let id = "00000000-0000-4000-8000-000000000001"
        let windows = ManagedDevice(id: "card-1", kind: "computer", deviceId: id, name: "Windows",
                                    platform: "windows", online: true, isCurrent: true)
        var mac = ManagedDevice(id: "card-2", kind: "computer", deviceId: "mac", name: "MacBook",
                                platform: "macos", online: false, isCurrent: false, wakeable: true)
        let phone = ManagedDevice(id: "card-3", kind: "client", deviceId: "phone", name: "Phone",
                                  platform: "mobile", online: true, isCurrent: false)
        let cards = [windows, mac, phone, windows]
        let targets = CliDeviceCatalog.mergeDevices(cli: [], managed: cards, purpose: .dispatch)
        XCTAssertEqual(targets.map(\.id), [id, "mac"])
        XCTAssertEqual(targets.map(\.name), ["Windows", "MacBook"])
        XCTAssertTrue(targets[1].wakeable)
        let cli = [CliDevice(id: id, name: id, online: false)]
        let sessions = CliDeviceCatalog.mergeDevices(cli: cli, managed: cards, purpose: .sessions)
        XCTAssertEqual(sessions.first?.name, "Windows")
        XCTAssertEqual(sessions.first?.online, false)
        XCTAssertEqual(CliDeviceCatalog.deviceDisplayName(cli.first), "未知设备")
        mac.wakeable = false
        XCTAssertTrue(CliDeviceCatalog.mergeDevices(cli: cli, managed: [mac], purpose: .dispatch).isEmpty)
        let names = CliDeviceCatalog.managedComputerNames(from: [mac])
        let history = CliSessions.group(devices: [], sessions: [cliSession("mac:claude:z", device: "mac")], deviceNames: names)
        XCTAssertEqual(history.first?.device.name, "MacBook")
    }

    func testGrouping() {
        let devices = [CliDevice(id: "d2", name: "Dorm", online: false), CliDevice(id: "d1", name: "Office", online: true), CliDevice(id: "d3", name: "Spare", online: true)]
        let sessions = [
            cliSession("d1:claude:a", cwd: "/w/one", at: 10), cliSession("d1:claude:b", cwd: "/w/two", at: 30), cliSession("d1:claude:c", cwd: "/w/one", at: 20),
            cliSession("d2:claude:d", device: "d2", at: 5), cliSession("d1:claude:h", hidden: true, at: 99), cliSession("d9:claude:z", device: "d9", at: 1),
        ]
        let groups = CliSessions.group(devices: devices, sessions: sessions)
        XCTAssertEqual(groups.map(\.device.id), ["d9", "d1", "d3", "d2"], "online first, then by name; offline last")
        let office = groups[1]
        XCTAssertEqual(office.folders.map(\.cwd), ["/w/two", "/w/one"], "the folder with the latest session first")
        XCTAssertEqual(office.folders[1].sessions.map(\.key), ["d1:claude:c", "d1:claude:a"], "newest first")
        XCTAssertEqual(office.count, 3, "hidden sessions are not counted")
        XCTAssertTrue(groups[2].folders.isEmpty, "a computer without sessions stays")
        XCTAssertEqual(groups[0].device.name, "d9", "an unknown computer is named by its id")
        let all = CliSessions.group(devices: devices, sessions: sessions, showHidden: true)
        XCTAssertEqual(all.first { $0.device.id == "d1" }?.count, 4)
        XCTAssertEqual(CliSessions.hiddenCount(sessions), 1)
    }

    func testSameNamedFoldersAreOneProject() {
        let sessions = [
            cliSession("d1:claude:a", cwd: "/tmp/check/workspace", at: 10), cliSession("d1:claude:b", cwd: "/tmp/roundtrip/Workspace", at: 30),
            cliSession("d1:claude:c", cwd: "/work/nex_bot", at: 20),
        ]
        let office = CliSessions.group(devices: [CliDevice(id: "d1", name: "Office", online: true)], sessions: sessions)[0]
        XCTAssertEqual(office.folders.map(\.label), ["Workspace", "nex_bot"])
        XCTAssertEqual(office.folders[0].sessions.map(\.key), ["d1:claude:b", "d1:claude:a"])
        XCTAssertEqual(office.folders[0].cwd, "/tmp/roundtrip/Workspace", "new sessions start in the folder used last")
        XCTAssertEqual(office.folders[0].roots, ["/tmp/roundtrip/Workspace", "/tmp/check/workspace"])
    }

    func testScratchChatsGroupLastUnderUnlinkedProject() {
        XCTAssertTrue(CliSessions.isScratchCwd(""))
        XCTAssertTrue(CliSessions.isScratchCwd("   "))
        XCTAssertFalse(CliSessions.isScratchCwd("/"))
        XCTAssertTrue(CliSessions.isScratchCwd(#"C:\Users\Administrator\Documents\Codex\2026-11-18\new-chat"#))
        XCTAssertTrue(CliSessions.isScratchCwd(#"C:\Users\Administrator\.zcode\workspace\1794703687702-7d578be1-ce0d-474e-8389-aea8934f52f1"#))
        XCTAssertTrue(CliSessions.isScratchCwd(#"C:\Users\Administrator\.zcode\workspace\default"#))
        XCTAssertFalse(CliSessions.isScratchCwd(#"C:\Users\Administrator\.zcode\worktrees\c4ae\nex_bot"#))
        XCTAssertFalse(CliSessions.isScratchCwd(#"C:\Users\Administrator\.zcode\workspace\my-project"#))

        let sessions = [
            cliSession("d1:agy:empty", cwd: "", at: 90, engine: .agy),
            cliSession("d1:zcode:tmp", cwd: #"C:\Users\Administrator\.zcode\workspace\1794703687702-7d578be1-ce0d-474e-8389-aea8934f52f1"#, at: 80, engine: .zcode),
            cliSession("d1:codex:scratch", cwd: #"C:\Users\Administrator\Documents\Codex\2026-11-18\new-chat"#, at: 70, engine: .codex),
            cliSession("d1:claude:proj", cwd: "/work/nex_bot", at: 10),
        ]
        let office = CliSessions.group(devices: [CliDevice(id: "d1", name: "Office", online: true)], sessions: sessions)[0]
        XCTAssertEqual(office.folders.map(\.label), ["nex_bot", "未关联项目"])
        XCTAssertTrue(office.folders[1].scratch)
        XCTAssertEqual(office.folders[1].id, CliSessions.scratchKey)
        XCTAssertFalse(office.folders[1].id.utf8.contains(0))
        XCTAssertEqual(office.folders[1].cwd, "")
        XCTAssertEqual(office.folders[1].sessions.map(\.key), ["d1:agy:empty", "d1:zcode:tmp", "d1:codex:scratch"])
        XCTAssertEqual(CliSessions.projectLabel(sessions[0]), "未关联项目")
        XCTAssertEqual(CliSessions.projectLabel(sessions[1]), "未关联项目")
        XCTAssertEqual(CliSessions.recentCwds(sessions, deviceId: "d1"), ["/work/nex_bot"])
    }

    func testRecentProjectsUseProjectRootsForWorktrees() {
        var linked = cliSession("d1:codex:linked", cwd: "/other/worktree/src", at: 30, engine: .codex)
        linked.repoRoot = "/work/b"
        let legacy = cliSession("d1:claude:linked", cwd: "/work/a/.claude/worktrees/task/src", at: 20)
        let main = cliSession("d1:claude:main", cwd: "/work/b", at: 10)
        XCTAssertEqual(CliSessions.projectRoot(linked), "/work/b")
        XCTAssertEqual(CliSessions.projectRoot(legacy), "/work/a")
        XCTAssertEqual(CliSessions.projectRoot(cliSession(cwd: "D:\\")), "D:\\")
        XCTAssertEqual(CliSessions.recentCwds([linked, legacy, main], deviceId: "d1"), ["/work/b", "/work/a"])
    }

    func testWaitingAndAsked() {
        let a = cliSession("a", state: .running), b = cliSession("b", state: .waiting), c = cliSession("c", state: .waiting, online: false), d = cliSession("d", state: .waiting, hidden: true)
        XCTAssertEqual(CliSessions.waitingCount([a, b, c, d]), 1)
        XCTAssertEqual(CliSessions.waitingCount([a, b], asked: ["a"]), 2)
        XCTAssertEqual(CliSessions.asked(a, pending: 1).state, .waiting)
        XCTAssertEqual(CliSessions.asked(a, pending: 0).state, .running)
        XCTAssertEqual(CliSessions.asked(cliSession(online: false), pending: 1).state, .idle)
    }

    func testAttachAndComposer() {
        XCTAssertTrue(CliSessions.canAttach(cliSession()))
        XCTAssertFalse(CliSessions.canAttach(cliSession(state: .stopped)))
        XCTAssertFalse(CliSessions.canAttach(cliSession(liveIn: .terminal)))
        XCTAssertFalse(CliSessions.canAttach(cliSession(terminal: nil)))
        XCTAssertEqual(CliSessions.composerMode(cliSession(online: false)), .blocked(hint: "电脑离线"))
        XCTAssertEqual(CliSessions.composerMode(cliSession(state: .stopped)), .stopped(hint: nil))
        XCTAssertEqual(CliSessions.composerMode(cliSession(state: .running)), .send(running: true))
        XCTAssertEqual(CliSessions.composerMode(cliSession(state: .idle)), .send(running: false))
        XCTAssertEqual(CliSessions.composerMode(cliSession(liveIn: .desktop)), .blocked(hint: "在 Claude 桌面应用中打开"))
        XCTAssertEqual(CliSessions.composerMode(cliSession(liveIn: .desktop, terminal: nil, engine: .codex)), .blocked(hint: "在 Codex 桌面应用中打开"))
        XCTAssertEqual(CliSessions.composerMode(cliSession(liveIn: .terminal)), .blocked(hint: "在电脑上运行"))
        var unknown = cliSession(liveIn: .terminal); unknown.writerUnknown = true
        XCTAssertEqual(CliSessions.composerMode(unknown), .blocked(hint: "可能在电脑上打开"))
        unknown.state = .stopped
        XCTAssertEqual(CliSessions.composerMode(unknown), .stopped(hint: "可能在电脑上打开"))
        var codexApp = cliSession(state: .running, liveIn: .desktop, terminal: nil)
        codexApp.engine = .codex
        codexApp.sendVia = "inbox"
        XCTAssertEqual(CliSessions.composerMode(codexApp), .send(running: false))
        XCTAssertFalse(CliSessions.canAttach(codexApp))
        XCTAssertFalse(CliSessions.canAttach(cliSession(terminal: "")))
        XCTAssertEqual(CliSessions.composerMode(cliSession(terminal: "")), .blocked(hint: "在电脑上运行"))
    }

    func testSendStrategyAndDirectDeliveryContract() async throws {
        // Deliverable managed / channel sessions use workbench send or queue.
        let managed = cliSession(state: .idle)
        XCTAssertEqual(CliSessions.sendStrategy(for: managed, queued: false, compactBlocks: false), .workbenchSend)
        XCTAssertEqual(CliSessions.sendStrategy(for: managed, queued: true, compactBlocks: false), .workbenchQueue)
        XCTAssertEqual(CliSessions.sendStrategy(for: managed, queued: false, compactBlocks: true), .workbenchQueue)

        for (engine, via, liveIn) in [
            (CliEngine.claude, "inbox", CliLiveIn.desktop),
            (CliEngine.codex, "inbox", CliLiveIn.desktop),
            (CliEngine.codex, "daemon", CliLiveIn.terminal),
            (CliEngine.pi, "rpc", CliLiveIn.background),
            (CliEngine.agy, "acp", CliLiveIn.background),
            (CliEngine.zcode, "host", CliLiveIn.background),
        ] {
            var routed = cliSession(state: .running, liveIn: liveIn, terminal: nil, engine: engine)
            routed.sendVia = via
            XCTAssertEqual(CliSessions.sendStrategy(for: routed, queued: false, compactBlocks: false), .workbenchSend)
            XCTAssertEqual(CliSessions.sendStrategy(for: routed, queued: true, compactBlocks: false), .workbenchQueue)
        }

        // Stopped sessions auto-continue before sending, so they stay on the workbench path.
        XCTAssertEqual(CliSessions.sendStrategy(for: cliSession(state: .stopped, terminal: nil), queued: false, compactBlocks: false), .workbenchSend)
        var stoppedUnknown = cliSession(state: .stopped, terminal: nil); stoppedUnknown.writerUnknown = true
        XCTAssertEqual(CliSessions.sendStrategy(for: stoppedUnknown, queued: false, compactBlocks: false), .workbenchSend)

        // Blocked non-stopped sessions (offline, external desktop/terminal without channel, empty terminal, launch placeholder)
        // must send directly without outbox contract even if compactBlocks/queued are set.
        let blockedCases: [CliSession] = [
            cliSession(state: .idle, online: false),
            cliSession(state: .running, online: false),
            cliSession(state: .idle, liveIn: .desktop, terminal: nil, engine: .claude),
            cliSession(state: .idle, liveIn: .desktop, terminal: nil, engine: .codex),
            cliSession(state: .running, liveIn: .desktop, terminal: nil, engine: .zcode),
            cliSession(state: .idle, liveIn: .desktop, terminal: nil, engine: .agy),
            cliSession(state: .idle, liveIn: .terminal, terminal: nil, engine: .codex),
            cliSession(state: .idle, liveIn: .nexbot, terminal: ""),
            CliLaunches.row(CliLaunches.make(CliLaunchRequest(deviceId: "d1", engine: .codex, cwd: "/work"), now: 1)),
        ]
        for blocked in blockedCases {
            XCTAssertEqual(CliSessions.sendStrategy(for: blocked, queued: false, compactBlocks: false), .direct, blocked.key)
            XCTAssertEqual(CliSessions.sendStrategy(for: blocked, queued: true, compactBlocks: true), .direct, blocked.key)
        }

        // Direct cliSend omits delivery/clientMessageId/requestId so Core runs hub.send directly and surfaces rejections.
        let core = StubCore()
        var attempt = 0
        core.handle { req in
            guard req.method == "POST", req.path == "/api/cli-agents/send" else {
                return .json(["error": "unhandled"], status: 404)
            }
            attempt += 1
            switch attempt {
            case 1:
                return .json(["turn": 1, "started": true])
            case 2:
                return .json(["error": "会话正在电脑其他窗口打开，关闭后可继续", "code": "not_in_terminal"], status: 409)
            default:
                return .json(["messageId": "m-fail", "status": "failed", "queued": true])
            }
        }
        let client = core.client(token: "tok")

        let ok = try await client.cliSend(key: "d1:codex:s1", text: "直投消息")
        XCTAssertTrue(ok.dispatched)
        let firstBody = try XCTUnwrap(core.recorded("/api/cli-agents/send").first?.json)
        XCTAssertEqual(firstBody["key"] as? String, "d1:codex:s1")
        XCTAssertEqual(firstBody["text"] as? String, "直投消息")
        XCTAssertNil(firstBody["delivery"])
        XCTAssertNil(firstBody["clientMessageId"])
        XCTAssertNil(firstBody["requestId"])

        do {
            _ = try await client.cliSend(key: "d1:codex:s1", text: "失败保留")
            XCTFail("expected direct send rejection")
        } catch {
            let err = CoreError.wrap(error)
            XCTAssertEqual(err.code, "not_in_terminal")
            XCTAssertEqual(err.status, 409)
            XCTAssertEqual(CliErrorText.text(for: err), "会话正在电脑其他窗口打开，关闭后可继续")
        }

        let wb = try await client.cliSend(key: "d1:claude:s1", text: "工作台发送", clientMessageId: "c1", requestId: "r1", claudeSettings: CliClaudeSettings(model: "opus", effort: "high"))
        XCTAssertFalse(wb.dispatched)
        XCTAssertFalse(wb.enqueued)
        XCTAssertEqual(wb.messageId, "m-fail")
        let thirdBody = try XCTUnwrap(core.recorded("/api/cli-agents/send").last?.json)
        XCTAssertEqual(thirdBody["claudeSettings"] as? [String: String], ["model": "opus", "effort": "high"])
        XCTAssertEqual(thirdBody["delivery"] as? String, "send")
        XCTAssertEqual(thirdBody["clientMessageId"] as? String, "c1")
        XCTAssertEqual(thirdBody["requestId"] as? String, "r1")
    }

    func testLostSendAcknowledgementReadsReceiptWithoutRepeatingThePost() async throws {
        let core = StubCore()
        core.handle { req in
            if req.method == "POST", req.path == "/api/cli-agents/send" {
                return .json(["error": "timeout"], status: 408)
            }
            if req.method == "GET", req.path == "/api/cli-agents/send-receipt" {
                return .json(["messageId": "m1", "status": "confirmed"])
            }
            return .json(["error": "unhandled"], status: 404)
        }
        let client = core.client(token: "tok")
        let receipt = try await client.cliSend(key: "d1:claude:s1", text: "hello", clientMessageId: "c1", requestId: "r1")
        XCTAssertEqual(receipt.messageId, "m1")
        XCTAssertTrue(receipt.dispatched)
        XCTAssertEqual(core.recorded("/api/cli-agents/send").count, 1)
    }

    func testDeviceBlockerAndRecentFolders() {
        let ready = CliCapability(engines: [.claude], terminal: CliTerminalCapability(ready: true))
        XCTAssertNil(CliSessions.deviceBlocker(CliDevice(id: "d", name: "n", online: true, cliAgents: ready)))
        XCTAssertEqual(CliSessions.deviceBlocker(nil), "电脑离线")
        XCTAssertEqual(CliSessions.deviceBlocker(CliDevice(id: "d", name: "n", online: false, cliAgents: ready)), "电脑离线")
        XCTAssertEqual(CliSessions.deviceBlocker(CliDevice(id: "d", name: "n", online: true)), "未开启 Agent 会话")
        XCTAssertEqual(CliSessions.deviceBlocker(CliDevice(id: "d", name: "n", online: true, cliAgents: CliCapability(engines: [.claude], terminal: CliTerminalCapability(ready: false)))), "终端组件不可用")
        XCTAssertEqual(CliSessions.deviceBlocker(CliDevice(id: "d", name: "n", online: true, cliAgents: CliCapability(engines: [.claude], terminal: CliTerminalCapability(ready: false, error: "版本过低")))), "版本过低")
        XCTAssertEqual(CliSessions.deviceBlocker(CliDevice(id: "d", name: "n", online: true, cliAgents: CliCapability(engines: [], terminal: CliTerminalCapability(ready: true)))), "找不到可用的运行工具")
        let pi = CliDevice(id: "pi", name: "Pi", online: true, cliAgents: CliCapability(engines: [.pi], terminal: CliTerminalCapability(ready: false)))
        XCTAssertNil(CliSessions.deviceBlocker(pi, engine: .pi))
        let agy = CliDevice(id: "d", name: "n", online: true, cliAgents: CliCapability(engines: [.agy], terminal: CliTerminalCapability(ready: false)))
        XCTAssertNil(CliSessions.deviceBlocker(agy, engine: .agy))
        let zcode = CliDevice(id: "d", name: "n", online: true, cliAgents: CliCapability(engines: [.zcode], terminal: CliTerminalCapability(ready: false)))
        XCTAssertNil(CliSessions.deviceBlocker(zcode))
        XCTAssertNil(CliSessions.deviceBlocker(zcode, engine: .zcode))
        XCTAssertEqual(CliSessions.deviceBlocker(agy, engine: .zcode), "找不到 ZCode")
        // a missing CLI is named; 重新检测 only where the computer can look for its CLIs again
        let claudeOnly = CliDevice(id: "d", name: "n", online: true, cliAgents: ready)
        XCTAssertEqual(CliSessions.deviceBlocker(claudeOnly, engine: .codex), "找不到 Codex")
        XCTAssertNil(CliSessions.deviceBlocker(claudeOnly, engine: .claude))
        XCTAssertFalse(CliSessions.canReprobe(claudeOnly, engine: .codex))
        let probing = CliDevice(id: "d", name: "n", online: true, cliAgents: CliCapability(engines: [.claude], terminal: CliTerminalCapability(ready: true), features: ["probe"]))
        XCTAssertTrue(CliSessions.canReprobe(probing, engine: .codex))
        XCTAssertFalse(CliSessions.canReprobe(probing, engine: .claude))
        XCTAssertFalse(CliSessions.canReprobe(CliDevice(id: "d", name: "n", online: false, cliAgents: probing.cliAgents), engine: .codex))
        var zcodeManaged = cliSession(state: .running, liveIn: .background, terminal: nil, engine: .zcode)
        zcodeManaged.sendVia = "host"
        XCTAssertEqual(CliSessions.composerMode(zcodeManaged), .send(running: true))
        XCTAssertEqual(CliSessions.composerMode(cliSession(state: .running, liveIn: .desktop, terminal: nil, engine: .zcode)), .blocked(hint: "在 ZCode 桌面应用中打开"))
        let sessions = [cliSession("a", cwd: "/x", at: 1), cliSession("b", cwd: "/y", at: 9), cliSession("c", cwd: "/x", at: 5), cliSession("e", device: "other", cwd: "/z", at: 99)]
        XCTAssertEqual(CliSessions.recentCwds(sessions, deviceId: "d1"), ["/y", "/x"])
        XCTAssertEqual(CliSessions.recentCwds(sessions, deviceId: "d1", limit: 1), ["/y"])
    }

    func testAbsoluteCwd() {
        for ok in ["C:\\Users\\me", "c:/work", "/home/me", "\\\\server\\share", "//server/share/dir"] { XCTAssertTrue(CliSessions.isAbsoluteCwd(ok), ok) }
        for bad in ["", "relative/dir", "~/x", "C:", "C:work", "\\\\server", "\\\\?\\C:\\x", "\\\\.\\pipe\\x", "/a\0b", "ftp://x"] { XCTAssertFalse(CliSessions.isAbsoluteCwd(bad), bad) }
        XCTAssertFalse(CliSessions.isAbsoluteCwd("/" + String(repeating: "a", count: 4096)))
    }

    // MARK: Transcript

    func item(_ id: String, _ ts: Int, _ kind: CliItemKind = .assistant, text: String = "") -> CliItem { CliItem(id: id, ts: ts, kind: kind, text: text) }

    func testMergeItems() {
        let base = [item("a", 1), item("c", 3)]
        XCTAssertEqual(CliTranscript.merge(base, [item("b", 2)]).map(\.id), ["a", "b", "c"], "after the last item that is not newer")
        XCTAssertEqual(CliTranscript.merge(base, [item("d", 9)]).map(\.id), ["a", "c", "d"])
        XCTAssertEqual(CliTranscript.merge(base, [item("a", 1, text: "new")]).first?.text, "new", "same id replaces in place")
        XCTAssertEqual(CliTranscript.merge(base, [item("x", 5), item("x", 5)]).map(\.id), ["a", "c", "x"])
        XCTAssertEqual(CliTranscript.merge(base, [item("z", 1), item("z", 1)], reset: true).map(\.id), ["z"], "reset replaces and dedupes")
        let kept = CliTranscript.reset([item("a", 1), item("b", 2), item("c", 3)], [item("b", 2), item("d", 4)])
        XCTAssertEqual(kept.items.map(\.id), ["a", "b", "d"], "a reset page that starts at a shown item keeps the earlier ones")
        XCTAssertTrue(kept.kept)
        let replaced = CliTranscript.reset([item("a", 1)], [item("z", 9)])
        XCTAssertEqual(replaced.items.map(\.id), ["z"]); XCTAssertFalse(replaced.kept)
        let t0 = 1_796_826_000_000
        let guarded = CliTranscript.reset(
            [item("u0", t0, .user, text: "旧消息"), item("t1", t0 + 60_000, .tool), item("u2", t0 + 300_000, .user, text: "新消息")],
            [item("t1", t0 + 60_000, .tool)]
        )
        XCTAssertTrue(guarded.kept)
        XCTAssertEqual(guarded.items.map(\.id), ["u0", "t1", "u2"], "stale mid-history reset does not drop newer user turns")
        XCTAssertEqual(CliTranscript.prepend([item("c", 3, text: "shown")], [item("a", 1), item("c", 3, text: "old")]).map(\.text), ["", "shown"])
    }

    func testSingleItemDeltaPreservesOrderingAndPageState() {
        let first = CliItem(id: "u", ts: 1, kind: .user, text: "问题", seq: 10)
        var answer = CliItem(id: "a", ts: 2, kind: .assistant, text: "回", seq: 20)
        let base = CliTranscript.SyncState(epoch: 1, items: [first, answer], more: true)
        answer.text = "回复"
        let updated = CliTranscript.applyDelta(base, items: [answer], epoch: 2, more: false)
        XCTAssertEqual(updated, .init(epoch: 2, items: [first, answer], more: false))
        XCTAssertEqual(CliTranscript.applyDelta(updated, items: [answer]), updated)
        XCTAssertEqual(CliTranscript.applyDelta(base, items: [answer], removeIds: ["u"]).items, [answer])
        answer.seq = 5
        XCTAssertEqual(CliTranscript.applyDelta(base, items: [answer]).items, [answer, first])
    }

    func testEpochSeqSync() {
        func seqItem(_ id: String, _ ts: Int, _ seq: Int, _ kind: CliItemKind = .assistant, text: String = "") -> CliItem {
            CliItem(id: id, ts: ts, kind: kind, text: text, seq: seq)
        }
        let s0 = CliTranscript.SyncState(
            epoch: 2,
            items: [seqItem("u1", 5000, 1000, .user), seqItem("live-u2", 6000, 1500, .user), seqItem("live-a2", 6100, 1501)],
            more: true
        )
        // Stale epoch is dropped
        XCTAssertEqual(CliTranscript.applyDelta(s0, items: [seqItem("stale", 9999, 9000)], epoch: 1), s0)
        // Atomic removeIds + seq-ordered upsert ignores inverted ts
        let s1 = CliTranscript.applyDelta(s0, items: [seqItem("p-u2", 1000, 2000, .user), seqItem("p-a2", 1100, 3000)], removeIds: ["live-u2", "live-a2"], epoch: 2)
        XCTAssertEqual(s1.items.map(\.id), ["u1", "p-u2", "p-a2"])
        let s2 = CliTranscript.applyDelta(s1, items: [seqItem("mid", 9999, 2500)], epoch: 2)
        XCTAssertEqual(s2.items.map(\.id), ["u1", "p-u2", "mid", "p-a2"])

        // Same-epoch overlapping snapshot keeps older (< minP) and newer live (> maxP), preserving more=false
        let base = CliTranscript.SyncState(
            epoch: 1,
            items: [seqItem("u1", 10, 1000, .user), seqItem("u2", 20, 2000, .user), seqItem("a2", 30, 3000, text: "old"), seqItem("live", 40, 3500, .user)],
            more: false
        )
        let overlap = CliTranscript.applySnapshot(base, items: [seqItem("u2", 20, 2000, .user), seqItem("a2", 30, 3000, text: "fresh")], more: true, epoch: 1)
        XCTAssertEqual(overlap.items.map(\.id), ["u1", "u2", "a2", "live"])
        XCTAssertEqual(overlap.items[2].text, "fresh")
        XCTAssertFalse(overlap.more)

        // Disjoint newer window replaces cleanly (no middle gap)
        let gapped = CliTranscript.applySnapshot(base, items: [seqItem("u20", 200, 20_000, .user)], more: true, epoch: 1)
        XCTAssertEqual(gapped.items.map(\.id), ["u20"])
        XCTAssertTrue(gapped.more)

        // Higher epoch triggers full rewind replace
        let rewound = CliTranscript.applySnapshot(base, items: [seqItem("u1", 10, 1000, .user)], more: false, epoch: 2)
        XCTAssertEqual(rewound.epoch, 2)
        XCTAssertEqual(rewound.items.map(\.id), ["u1"])
    }

    func testGroupItems() {
        let tool = CliItem(id: "t1", ts: 2, kind: .tool, name: "Bash", input: "ls", status: .ok)
        let tool2 = CliItem(id: "t2", ts: 3, kind: .tool, name: "Read", input: "x", status: .running)
        let blocks = CliTranscript.group([
            item("u", 1, .user, text: "hi"), tool, item("th", 2, .thinking, text: "..."), tool2, item("a", 4, .assistant, text: "ok"),
            CliItem(id: "n", ts: 5, kind: .notice, text: "断开", level: .error),
            CliItem(id: "ts", ts: 6, kind: .turn, phase: .started), CliItem(id: "ab", ts: 7, kind: .turn, phase: .aborted),
        ])
        XCTAssertEqual(blocks.count, 5)
        guard case .activity(let id, let run) = blocks[1] else { return XCTFail("activity") }
        XCTAssertEqual(id, "t1"); XCTAssertEqual(run.map(\.id), ["t1", "th", "t2"])
        XCTAssertEqual(blocks[3], .notice(id: "n", level: .error, text: "断开"))
        XCTAssertEqual(blocks[4], .notice(id: "ab", level: .info, text: "已中断"))
    }

    func testToolSummary() {
        XCTAssertEqual(CliTranscript.toolSummary("ls -la\nsecond"), "ls -la")
        XCTAssertEqual(CliTranscript.toolSummary(String(repeating: "x", count: 200)).count, 120)
        XCTAssertTrue(CliTranscript.toolSummary(String(repeating: "x", count: 200)).hasSuffix("…"))
        XCTAssertEqual(CliTranscript.toolStatusText(.error), "失败")
    }

    // MARK: Requests

    func testCodexAsyncQuestionDoesNotCoverBlockingApproval() {
        let key = "d1:codex:s1"
        var store = CliRequestStore()
        var question = cliRequest("async", key: key)
        question.kind = .question
        question.tool = "request_user_input_async"
        store.setPending(key, [question, cliRequest("approval", key: key)])
        XCTAssertEqual(store.shown(key, now: 0).map(\.id), ["approval", "async"])
    }

    func testAsyncQuestionReceiptCanFollowResolutionWithoutReopeningOnReconnect() {
        let key = "d1:codex:s1"
        var question = cliRequest("codex-ask:s1:q", key: key)
        question.kind = .question
        question.tool = "request_user_input_async"
        for (outcome, expected) in [("queued", CliCardState.queued), ("unknown", .unconfirmed), ("ok", .delivered)] {
            var store = CliRequestStore()
            store.setPending(key, [question])
            store.resolve(key, question.id, by: .nexbot)
            store.markAnswered(key, question.id, .allow, outcome: outcome)
            store.setPending(key, [question])
            XCTAssertTrue(store.pending(key, now: 0).isEmpty)
            XCTAssertEqual(CliRequestStore.state(of: store.records[key]!.first!, now: 0), expected)
            var retry = question
            retry.createdAt += 1
            var merged = store
            merged.mergePending([retry])
            store.setPending(key, [retry])
            XCTAssertEqual(store.pending(key, now: 0).count, outcome == "unknown" ? 1 : 0)
            XCTAssertEqual(merged.pending(key, now: 0), store.pending(key, now: 0))
        }
    }

    func testRequestStoreLifecycle() {
        var store = CliRequestStore()
        let a = cliRequest("a"), b = cliRequest("b")
        store.setPending("d1:claude:s1", [a, b])
        XCTAssertEqual(store.pending("d1:claude:s1", now: 0).map(\.id), ["a", "b"])
        store.markAnswered("d1:claude:s1", "a", .allow)
        XCTAssertEqual(store.records["d1:claude:s1"]?.map(\.id), ["b", "a"], "a closed card moves to the end")
        XCTAssertEqual(CliRequestStore.state(of: store.records["d1:claude:s1"]![1], now: 0), .allowed)
        store.setPending("d1:claude:s1", [a, b])
        XCTAssertEqual(store.pending("d1:claude:s1", now: 0).map(\.id), ["b"], "a closed card is not reopened by a push")
        store.resolve("d1:claude:s1", "b", by: .terminal)
        XCTAssertEqual(CliRequestStore.state(of: store.records["d1:claude:s1"]!.last!, now: 0), .terminal)
        store.resolve("d1:claude:s1", "a", by: .terminal)
        XCTAssertEqual(store.records["d1:claude:s1"]?.first(where: { $0.id == "a" })?.by, .nexbot, "an answer given here is not overwritten")
        store.setPending("d1:claude:s1", [])
        XCTAssertEqual(store.records["d1:claude:s1"]?.count, 2, "closed cards stay")
        store.dropOpen()
        XCTAssertEqual(store.records["d1:claude:s1"]?.count, 2)
    }

    func testRequestStoreMergeAndOtherSessions() {
        var store = CliRequestStore()
        store.setPending("k", [cliRequest("a", key: "k"), cliRequest("x", key: "other")])
        XCTAssertEqual(store.records["k"]?.map(\.id), ["a"], "a request of another session is ignored")
        store.mergePending([cliRequest("a", key: "k"), cliRequest("c", key: "k"), cliRequest("d", key: "m")])
        XCTAssertEqual(store.records["k"]?.map(\.id), ["a", "c"])
        XCTAssertEqual(store.records["m"]?.map(\.id), ["d"])
        store.dropOpen()
        XCTAssertTrue(store.records.isEmpty)
    }

    func testCardStatesAndExpiry() {
        var store = CliRequestStore()
        store.setPending("k", [cliRequest("a", key: "k", expires: 10_000), cliRequest("q", key: "k", kind: .question, expires: 50_000)])
        let open = store.records["k"]![0]
        XCTAssertEqual(CliRequestStore.state(of: open, now: 15_000), .pending, "five seconds of grace")
        XCTAssertEqual(CliRequestStore.state(of: open, now: 15_001), .expired)
        XCTAssertEqual(store.nextExpiry(now: 0), 15_001)
        XCTAssertEqual(store.nextExpiry(now: 20_000), 55_001)
        XCTAssertEqual(store.counts(now: 20_000), ["k": 1])
        XCTAssertEqual(store.pendingViews(now: 20_000).map(\.id), ["q"])
        store.markAnswered("k", "q", .allow)
        XCTAssertEqual(CliRequestStore.state(of: store.records["k"]!.last!, now: 0), .answered)
        store.markAnswered("k", "a", .deny)
        XCTAssertEqual(CliRequestStore.state(of: store.records["k"]!.last!, now: 0), .denied)
        XCTAssertEqual(CliCardState.terminal.text, "已在终端处理")
        XCTAssertEqual(CliCardState.expired.text, "已过期")
        XCTAssertEqual(CliCardState.gone.text, "会话已结束")
    }

    func testEachCliOffersItsOwnPermissionModes() {
        let all = ["permissions", "permissionModes"]
        XCTAssertEqual(CliPermissions.modes(engine: .claude, features: all), [.plan, .ask, .edits, .full])
        XCTAssertEqual(CliPermissions.modes(engine: .codex, features: all), [.readonly, .ask, .full])
        XCTAssertEqual(CliPermissions.modes(engine: .zcode, features: all), [.plan, .ask, .edits, .full])
        XCTAssertEqual(CliPermissions.modes(engine: .agy, features: all), [.ask, .edits, .full])
        XCTAssertEqual(CliPermissions.modes(engine: .pi, features: all), [.readonly, .ask, .edits, .full])
        XCTAssertEqual(CliCompact.instructions(in: "/compact focus", engine: .pi), "focus")
        let data = Data(#"{"models":[{"id":"cloudflare/@cf/a","label":"Cloudflare"},{"id":"@bad","label":"Bad"}]}"#.utf8)
        let catalog = try? JSONDecoder().decode(CliModelCatalog.self, from: data)
        XCTAssertEqual(catalog?.models.map(\.id), ["cloudflare/@cf/a"])
        XCTAssertEqual(CliPermissions.modes(engine: .claude, features: ["permissions"]), [.ask, .full], "an older executor takes only these")
        XCTAssertTrue(CliPermissions.modes(engine: .claude, features: []).isEmpty)
        XCTAssertEqual(CliPermissions.label(engine: .codex, mode: .ask), "默认")
        XCTAssertEqual(CliPermissions.label(engine: .claude, mode: .edits), "自动接受编辑")
        let row = CliLaunches.row(CliLaunches.make(CliLaunchRequest(deviceId: "d1", engine: .claude, cwd: "/work", permissions: .plan), now: 1))
        XCTAssertEqual(row.permissions, .plan)
        let validJSON = #"{"key":"d1:claude:s1","deviceId":"d1","hidden":false,"online":true,"engine":"claude","nativeId":"s1","cwd":"/work","title":"","state":"idle","lastActivityAt":1,"permissions":"edits"}"#
        let decoded = try? JSONDecoder().decode(CliSession.self, from: Data(validJSON.utf8))
        XCTAssertEqual(decoded?.permissions, .edits)
        let unknownJSON = #"{"key":"d1:claude:s1","deviceId":"d1","hidden":false,"online":true,"engine":"claude","nativeId":"s1","cwd":"/work","title":"","state":"idle","lastActivityAt":1,"permissions":"future"}"#
        let unknownDecoded = try? JSONDecoder().decode(CliSession.self, from: Data(unknownJSON.utf8))
        XCTAssertNotNil(unknownDecoded)
        XCTAssertNil(unknownDecoded?.permissions)
    }

    func testHandledCardLeavesAfterAMoment() throws {
        var store = CliRequestStore()
        store.setPending("k", [cliRequest("a", key: "k", expires: .max / 2), cliRequest("b", key: "k", expires: .max / 2)])
        store.markAnswered("k", "a", .allow)
        let closedAt = try XCTUnwrap(store.records["k"]?.first { $0.id == "a" }?.closedAt)
        XCTAssertEqual(store.shown("k", now: closedAt).map(\.id), ["b", "a"], "open cards first, the answer still in view")
        XCTAssertEqual(store.shown("k", now: closedAt + CliRequestStore.closedShowMs).map(\.id), ["b"])
        XCTAssertEqual(store.nextExpiry(now: closedAt), closedAt + CliRequestStore.closedShowMs + 1, "the clock wakes up when it leaves")
    }

    func testTimedOutRequestStaysShownUntilDismissed() throws {
        var store = CliRequestStore()
        store.setPending("k", [cliRequest("a", key: "k", expires: 10_000)])
        store.resolve("k", "a", by: .timeout)
        let record = try XCTUnwrap(store.records["k"]?.first)
        let closedAt = try XCTUnwrap(record.closedAt)
        XCTAssertEqual(CliRequestStore.state(of: record, now: closedAt + 1_000_000), .expired)
        XCTAssertEqual(store.shown("k", now: closedAt + 1_000_000).map(\.id), ["a"])
        XCTAssertNil(store.nextExpiry(now: closedAt))

        store.dismiss("k", ids: ["a"])
        XCTAssertEqual(store.shown("k", now: closedAt), [])
        store.setPending("k", [cliRequest("a", key: "k", expires: 10_000)])
        store.mergePending([cliRequest("a", key: "k", expires: 10_000)])
        store.dropOpen()
        XCTAssertEqual(store.shown("k", now: closedAt), [])

        var local = CliRequestStore()
        local.setPending("k", [cliRequest("b", key: "k", expires: 1_000)])
        local.dismiss("k", ids: ["b"])
        local.setPending("k", [cliRequest("b", key: "k", expires: 1_000)])
        local.resolve("k", "b", by: .timeout)
        XCTAssertEqual(local.shown("k", now: 10_000), [])
        XCTAssertNil(local.nextExpiry(now: 10_000))
    }

    func testSessionWideAllow() throws {
        let json = #"{"id":"r1","key":"k","kind":"permission","tool":"Read","summary":"C:\\Temp\\a.png","detail":"{\n  \"file_path\": \"C:\\\\Temp\\\\a.png\"\n}","always":true,"createdAt":1,"expiresAt":99}"#
        let offered = try JSONDecoder().decode(CliRequest.self, from: Data(json.utf8))
        XCTAssertEqual(offered.detail, "{\n  \"file_path\": \"C:\\\\Temp\\\\a.png\"\n}")
        XCTAssertTrue(offered.offersAlways)
        let plain = try JSONDecoder().decode(CliRequest.self, from: Data(#"{"id":"r2","key":"k","kind":"permission","tool":"Bash","summary":"ls","createdAt":1,"expiresAt":99}"#.utf8))
        XCTAssertNil(plain.detail)
        XCTAssertFalse(plain.offersAlways)
        var store = CliRequestStore()
        store.setPending("k", [offered, cliRequest("r3", key: "k")])
        store.markAnswered("k", "r1", .allow, always: true)
        XCTAssertEqual(CliRequestStore.state(of: store.records["k"]!.last!, now: 0), .always)
        XCTAssertEqual(CliCardState.always.text, "本会话已允许")
        // always means nothing for a deny
        store.markAnswered("k", "r3", .deny, always: true)
        XCTAssertEqual(CliRequestStore.state(of: store.records["k"]!.last!, now: 0), .denied)
    }

    func testClosedCardsAreTrimmed() {
        var store = CliRequestStore()
        let all = (0..<15).map { cliRequest("r\($0)", key: "k") }
        store.setPending("k", all)
        for r in all { store.markAnswered("k", r.id, .allow) }
        XCTAssertEqual(store.records["k"]?.count, CliRequestStore.closedKeep)
        XCTAssertEqual(store.records["k"]?.first?.id, "r5", "the oldest are dropped")
    }

    func testQuestionAnswers() {
        let questions = [CliQuestion(question: "选哪个", options: [.init(label: "甲"), .init(label: "乙"), .init(label: "丙")], multiSelect: true),
                         CliQuestion(question: "确认吗", options: [.init(label: "是"), .init(label: "否")])]
        var selection: CliRequestStore.Selection = [:]
        XCTAssertFalse(CliRequestStore.answersComplete(questions, selection))
        selection = CliRequestStore.toggle(selection, index: 0, label: "丙", multi: true)
        selection = CliRequestStore.toggle(selection, index: 0, label: "甲", multi: true)
        XCTAssertFalse(CliRequestStore.answersComplete(questions, selection))
        selection = CliRequestStore.toggle(selection, index: 1, label: "是", multi: false)
        selection = CliRequestStore.toggle(selection, index: 1, label: "否", multi: false)
        XCTAssertTrue(CliRequestStore.answersComplete(questions, selection))
        XCTAssertEqual(CliRequestStore.answers(questions, selection), ["选哪个": "甲, 丙", "确认吗": "否"], "labels in option order, one choice replaces the other")
        selection = CliRequestStore.toggle(selection, index: 0, label: "丙", multi: true)
        XCTAssertEqual(CliRequestStore.answers(questions, selection)["选哪个"], "甲")
        selection = CliRequestStore.toggle(selection, index: 1, label: CliRequestStore.otherChoice, multi: false)
        XCTAssertFalse(CliRequestStore.answersComplete(questions, selection, other: [1: "   "]))
        XCTAssertTrue(CliRequestStore.answersComplete(questions, selection, other: [1: "自定义回复"]))
        selection = CliRequestStore.toggle(selection, index: 0, label: CliRequestStore.otherChoice, multi: true)
        XCTAssertEqual(CliRequestStore.answers(questions, selection, other: [0: "补充项", 1: "自定义回复"]), ["选哪个": "甲, 补充项", "确认吗": "自定义回复"])
        XCTAssertFalse(CliRequestStore.answersComplete(nil, [:]))

        let freeform = [
            CliQuestion(question: "版本名", options: []),
            CliQuestion(question: "可选备注", options: [], optional: true),
        ]
        XCTAssertFalse(CliRequestStore.answersComplete(freeform, [:]))
        XCTAssertTrue(CliRequestStore.answersComplete(freeform, [:], other: [0: "v2.0"]))
        XCTAssertEqual(CliRequestStore.answers(freeform, [:], other: [0: " v2.0 "]), ["版本名": "v2.0"])
    }

    // MARK: Notifications

    func testNotificationHelpers() {
        let before = CliNotify.states([cliSession("a", state: .running), cliSession("b", state: .waiting)])
        let now = [cliSession("a", state: .waiting), cliSession("b", state: .waiting), cliSession("c", state: .waiting, online: false), cliSession("d", state: .waiting, hidden: true)]
        XCTAssertEqual(CliNotify.newlyWaiting(previous: before, sessions: now).map(\.key), ["a"])
        XCTAssertTrue(CliNotify.newlyWaiting(previous: nil, sessions: now).isEmpty, "nothing on the first list")
        XCTAssertEqual(CliNotify.newRequests(previous: ["r1"], pending: [cliRequest("r1"), cliRequest("r2")]).map(\.id), ["r2"])
        XCTAssertTrue(CliNotify.newRequests(previous: nil, pending: [cliRequest("r1")]).isEmpty)
    }

    func testRequestBody() {
        XCTAssertEqual(CliNotify.requestBody(cliRequest()), "Bash rm -rf build")
        let q = CliQuestion(question: "  用哪个\n库？ ", options: [.init(label: "x")])
        XCTAssertEqual(CliNotify.requestBody(cliRequest(kind: .question, questions: [q])), "用哪个 库？")
        XCTAssertEqual(CliNotify.requestBody(CliRequest(id: "r", key: "k", kind: .question, summary: "摘要", expiresAt: 1)), "摘要")
        XCTAssertEqual(CliNotify.requestBody(CliRequest(id: "r", key: "k", kind: .question, summary: "  ", expiresAt: 1)), "等你处理")
        let long = CliNotify.requestBody(CliRequest(id: "r", key: "k", kind: .question, summary: String(repeating: "长", count: 200), expiresAt: 1))
        XCTAssertEqual(long.count, 80)
        XCTAssertTrue(long.hasSuffix("…"))
    }

    // MARK: HTTP client

    func testClientRoutes() async throws {
        let core = StubCore()
        core.handle { r in
            switch (r.method, r.path) {
            case ("GET", "/api/cli-agents"): return .json(["devices": [], "sessions": [cliSessionJSON()], "requests": []])
            case ("GET", "/api/cli-agents/items"): return .json(["items": [["id": "1", "ts": 1, "kind": "assistant", "text": "hi"]], "more": true])
            case ("GET", "/api/cli-agents/requests"): return .json(["requests": [["id": "r1", "key": "k", "kind": "permission", "tool": "T", "summary": "s", "createdAt": 1, "expiresAt": 2]]])
            case ("POST", "/api/cli-agents/start"): return .json(["key": "d1:claude:new"])
            case ("POST", "/api/cli-agents/continue"): return .json(["key": "d1:claude:next"])
            case ("POST", "/api/cli-agents/send"): return .json(["turn": 3, "started": true])
            case ("POST", "/api/cli-agents/interrupt"): return .json(["outcome": "sent"])
            case ("POST", "/api/cli-agents/hide"): return .json(["ok": true])
            case ("POST", "/api/cli-agents/answer"): return .json(["outcome": "delivered"])
            case ("POST", "/api/cli-agents/fork"): return .json(["botId": "b1", "conversationId": "c1"])
            case ("GET", "/api/cli-agents/supervision"), ("PUT", "/api/cli-agents/supervision"): return .json(["defaults": ["transientRetry": true], "global": ["wakeup": true], "workspaces": [], "actions": []])
            default: return .json(["error": "unhandled"], status: 404)
            }
        }
        let client = core.client(token: "secret")
        let snapshot = try await client.cliSnapshot()
        XCTAssertEqual(snapshot.sessions.count, 1)
        XCTAssertEqual(core.recorded("/api/cli-agents").first?.headers["Authorization"], "Bearer secret")
        let page = try await client.cliItems(key: "d1:claude:s1", before: "7")
        XCTAssertTrue(page.more)
        XCTAssertEqual(core.recorded("/api/cli-agents/items").first?.query, "key=d1:claude:s1&view=conversation&before=7")
        _ = try await client.cliTurnDetails(key: "k", turnId: "anchor&one", epoch: 9, before: "t:1")
        XCTAssertEqual(core.recorded("/api/cli-agents/items").last?.query, "key=k&view=detail&turnId=anchor%26one&epoch=9&before=t:1")
        let pending = try await client.cliRequests(key: "k")
        XCTAssertEqual(pending.map(\.id), ["r1"])
        let started = try await client.cliStart(deviceId: "d1", engine: .codex, cwd: "/work")
        XCTAssertEqual(started, "d1:claude:new")
        XCTAssertEqual(core.recorded("/api/cli-agents/start").first?.json as? [String: String], ["deviceId": "d1", "engine": "codex", "cwd": "/work"])
        let next = try await client.cliContinue(key: "k")
        XCTAssertEqual(next, "d1:claude:next")
        try await client.cliSend(key: "k", text: "你好")
        XCTAssertEqual(core.recorded("/api/cli-agents/send").first?.json as? [String: String], ["key": "k", "text": "你好"])
        try await client.cliInterrupt(key: "k")
        try await client.cliHide(key: "k", hidden: true)
        XCTAssertEqual(core.recorded("/api/cli-agents/hide").first?.json["hidden"] as? Bool, true)
        try await client.cliAnswer(id: "r1", decision: .allow, answers: ["选哪个": "甲, 丙"])
        let answer = core.recorded("/api/cli-agents/answer").first?.json
        XCTAssertEqual(answer?["decision"] as? String, "allow")
        XCTAssertEqual(answer?["answers"] as? [String: String], ["选哪个": "甲, 丙"])
        try await client.cliAnswer(id: "r2", decision: .deny)
        XCTAssertNil(core.recorded("/api/cli-agents/answer").last?.json["answers"], "no answers key for a plain decision")
        for decision in [CliDecision.discuss, .skip] {
            try await client.cliAnswer(id: "r3", decision: decision, answers: ["选哪个": "草稿"], always: true)
            let exit = try XCTUnwrap(core.recorded("/api/cli-agents/answer").last?.json)
            XCTAssertEqual(exit as? [String: String], ["id": "r3", "decision": decision.rawValue])
        }
        let fork = try await client.cliFork(key: "k", botId: "b1")
        XCTAssertEqual(fork, CliForkResult(botId: "b1", conversationId: "c1"))
        let supervision = try await client.cliSupervision()
        XCTAssertEqual(supervision.settings, CliSupervisionSettings(transientRetry: true, usageLimit: false, wakeup: true))
        _ = try await client.cliSaveSupervision(usageLimit: true)
        let put = core.recorded("/api/cli-agents/supervision").last
        XCTAssertEqual(put?.method, "PUT")
        XCTAssertEqual((put?.json["settings"] as? [String: Bool]), ["usageLimit": true])
        XCTAssertEqual(put?.headers["Authorization"], "Bearer secret")
    }

    func testNativeQueueReceiptIsNotTurnConfirmation() async throws {
        let core = StubCore()
        core.handle { _ in .json(["turn": 0, "started": false, "delivery": "unconfirmed", "status": "sent", "nativeQueued": true]) }
        let client = core.client()
        let receipt = try await client.cliSend(key: "d:codex:s", text: "next")
        XCTAssertEqual(receipt.nativeQueued, true)
        XCTAssertEqual(receipt.started, false)
        let first = try await client.cliSendFirst(key: "d:codex:s", text: "first", launchID: "stable-id")
        XCTAssertTrue(first.dispatched)
        XCTAssertEqual(first.nativeQueued, true)
    }

    func testClientErrorsCarryCoreCode() async {
        let core = StubCore()
        core.handle { _ in .json(["error": "这个会话正在电脑上运行", "code": "open_elsewhere"], status: 409) }
        do { try await core.client().cliSend(key: "k", text: "x"); XCTFail("expected a failure") } catch {
            let e = CoreError.wrap(error)
            XCTAssertEqual(e.code, "open_elsewhere"); XCTAssertEqual(e.status, 409)
            XCTAssertEqual(CliErrorText.text(for: e), "这个会话正在电脑上运行")
            XCTAssertEqual(CliAgentsModel.answerErrorText(CoreError(kind: .http, message: "x", status: 404, code: "not_found")), "请求已处理或已过期")
            XCTAssertEqual(CliAgentsModel.forkErrorText(CoreError(kind: .http, message: "", status: 404, code: "not_found")), "没有可交接的记录")
        }
    }

    func testStreamRequest() {
        let https = StubCore().client(token: "tok").cliStreamRequest()
        XCTAssertEqual(https?.url?.scheme, "wss")
        XCTAssertEqual(https?.url?.path, "/api/cli-agents/stream")
        XCTAssertEqual(https?.value(forHTTPHeaderField: "Authorization"), "Bearer tok")
        XCTAssertNil(StubCore().client(token: nil).cliStreamRequest())
        let local = CoreClient(origin: try! CoreOrigin("http://192.168.1.5:3000"), token: "t").cliStreamRequest()
        XCTAssertEqual(local?.url?.absoluteString, "ws://192.168.1.5:3000/api/cli-agents/stream")
    }

    func testArchivedSessionsAndManageRoutes() async throws {
        let decoded = try decode(CliSession.self, cliSessionJSON("d1:codex:arch", archived: true))
        XCTAssertTrue(decoded.archived)
        XCTAssertTrue(CliSessions.isArchived(decoded))
        let active = cliSession("d1:codex:act", state: .waiting)
        let archivedWaiting = cliSession("d1:codex:arch", state: .waiting, archived: true)
        XCTAssertEqual(CliSessions.waitingCount([active, archivedWaiting]), 1)
        XCTAssertEqual(CliSessions.hiddenCount([active, archivedWaiting]), 1)
        let groups = CliSessions.group(devices: [CliDevice(id: "d1", name: "Office", online: true)], sessions: [active, archivedWaiting])
        XCTAssertEqual(groups[0].count, 1)

        let core = StubCore()
        core.handle { r in
            switch (r.method, r.path) {
            case ("POST", "/api/cli-agents/sessions/archive"),
                 ("POST", "/api/cli-agents/sessions/restore"),
                 ("POST", "/api/cli-agents/sessions/delete"):
                return .json(["session": ["id": "wb-1"]])
            default: return .json(["error": "unhandled"], status: 404)
            }
        }
        let client = core.client(token: "tok")
        try await client.cliArchiveSession(key: "d1:codex:act", archived: true)
        try await client.cliArchiveSession(key: "d1:codex:act", archived: false)
        try await client.cliDeleteSession(key: "d1:codex:act")
        XCTAssertEqual(core.recorded("/api/cli-agents/sessions/archive").first?.json["key"] as? String, "d1:codex:act")
        XCTAssertEqual(core.recorded("/api/cli-agents/sessions/restore").first?.json["key"] as? String, "d1:codex:act")
        XCTAssertEqual(core.recorded("/api/cli-agents/sessions/delete").first?.json["key"] as? String, "d1:codex:act")
    }

    @MainActor
    func testDeletingLeadClearsConfirmedWorkerSelectionAndDraftsOnly() async throws {
        let suite = "cli-cascade-" + UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let lead = "d1:claude:lead", worker = "d1:claude:worker", other = "d1:claude:other"
        let core = StubCore()
        core.handle { request in
            switch request.path {
            case "/api/cli-agents/sessions/delete":
                return .json(["deletedKeys": [worker, lead]])
            case "/api/cli-agents":
                return .json(["devices": [], "sessions": [cliSessionJSON(other)], "requests": [],
                              "workbench": [], "teams": [], "deletedKeys": [lead, worker]])
            default: return .json(["error": "unhandled"], status: 404)
            }
        }
        let model = CliAgentsModel(client: { core.client() }, defaults: defaults)
        var discarded: [String] = []
        model.onSessionDeleted = { discarded.append($0) }
        model.select(worker)
        try await model.deleteWorkbenchSession(cliSession(lead))
        XCTAssertNil(model.selectedKey)
        XCTAssertEqual(discarded.sorted(), [lead, worker].sorted())
        XCTAssertEqual(model.sessions.map(\.key), [other])
        XCTAssertEqual(core.recorded("/api/cli-agents/sessions/delete").count, 1)
    }

    func testParseSentAnnotations() {
        let plain = CliTranscript.parseSentAnnotations("普通消息")
        XCTAssertEqual(plain.text, "普通消息")
        XCTAssertTrue(plain.annotations.isEmpty)

        let sideChat = CliTranscript.parseSentAnnotations("引用「某段代码」\n\n这是什么意思？")
        XCTAssertEqual(sideChat.text, "引用「某段代码」\n\n这是什么意思？")
        XCTAssertTrue(sideChat.annotations.isEmpty)

        let twoOnly = "引用「端客户端预览版已发布，」\n注释：注释\n\n引用「录验收、Android CI 均已通过。手机」\n注释：222"
        let parsed = CliTranscript.parseSentAnnotations(twoOnly)
        XCTAssertEqual(parsed.text, "")
        XCTAssertEqual(parsed.annotations, [
            CliSentAnnotation(quote: "端客户端预览版已发布，", body: "注释"),
            CliSentAnnotation(quote: "录验收、Android CI 均已通过。手机", body: "222"),
        ])
        XCTAssertEqual(CliTranscript.summarizeUserMessage(twoOnly), "2 条注释")

        let mixed = "请按注释修改\n\n引用「第一行\n第二行」\n注释：改成简洁文案\n\n附件：a.txt\n/tmp/a.txt"
        let parsedMixed = CliTranscript.parseSentAnnotations(mixed)
        XCTAssertEqual(parsedMixed.text, "请按注释修改\n\n附件：a.txt\n/tmp/a.txt")
        XCTAssertEqual(parsedMixed.annotations, [CliSentAnnotation(quote: "第一行\n第二行", body: "改成简洁文案")])
        XCTAssertEqual(CliTranscript.summarizeUserMessage("请按注释修改\n\n引用「foo」\n注释：bar"), "请按注释修改 · 1 条注释")
    }

    func testParseLeadingMemoryContext() {
        let raw = """
        <nexbot-memory-context>
        ## NexBot 自动召回记忆（nex_bot）
        - [decision] 「进行中」状态应使用亮绿色。：「进行中」状态应使用亮绿色。
        - [rule] 提交只做静态检查：严禁在此阶段构建。
        - [知识库:cli-render] 渲染管线：先剥离记忆再渲染气泡
        </nexbot-memory-context>

        1、设备在线标识应该是亮绿色
        """
        let parsed = CliTranscript.parseLeadingMemoryContext(raw)
        XCTAssertEqual(parsed.text, "1、设备在线标识应该是亮绿色")
        XCTAssertEqual(parsed.memory?.mode, .recall)
        XCTAssertEqual(parsed.memory?.heading, "自动召回记忆")
        XCTAssertEqual(parsed.memory?.project, "nex_bot")
        XCTAssertEqual(parsed.memory?.items, [
            CliRecalledMemoryItem(kind: .decision, kindLabel: "决策", title: "「进行中」状态应使用亮绿色。", snippet: ""),
            CliRecalledMemoryItem(kind: .rule, kindLabel: "规范", title: "提交只做静态检查", snippet: "严禁在此阶段构建。"),
            CliRecalledMemoryItem(kind: .kb, kindLabel: "知识库", kbSlug: "cli-render", title: "渲染管线", snippet: "先剥离记忆再渲染气泡"),
        ])
        XCTAssertEqual(CliTranscript.summarizeUserMessage(raw), "1、设备在线标识应该是亮绿色")
        XCTAssertEqual(CliTurnText.request(raw), "1、设备在线标识应该是亮绿色")
        XCTAssertEqual(CliQueuedEntry.echoText(raw), "1、设备在线标识应该是亮绿色")
        // The terminal lost a line break: still the same message.
        XCTAssertEqual(CliQueuedEntry.echoText("第一行\n第二行"), CliQueuedEntry.echoText("第一行第二行"))

        let wrapped = "<pasted_content id=\"1\"><nexbot-memory-context>\n## NexBot 项目记忆摘要（nex_bot）\n- [observation] 转义标签：内部含 <\\/nexbot-memory-context> 文本\n</nexbot-memory-context>\n\n真正的问题</pasted_content>"
        let parsedWrapped = CliTranscript.parseLeadingMemoryContext(wrapped)
        XCTAssertEqual(parsedWrapped.text, "真正的问题")
        XCTAssertEqual(parsedWrapped.memory?.mode, .index)
        XCTAssertEqual(parsedWrapped.memory?.items.first?.snippet, "内部含 </nexbot-memory-context> 文本")

        let mid = "这里提到了 <nexbot-memory-context> 标签"
        XCTAssertNil(CliTranscript.parseLeadingMemoryContext(mid).memory)
        XCTAssertEqual(CliTranscript.stripLeadingMemoryContext(mid), mid)
    }

    func testAutomationPauseRoutesAndProtocolDecoding() async throws {
        final class PauseBox: @unchecked Sendable {
            private let lock = NSLock()
            private var value = false
            var paused: Bool {
                get { lock.withLock { value } }
                set { lock.withLock { value = newValue } }
            }
        }
        let core = StubCore()
        let state = PauseBox()
        core.handle { r in
            switch (r.method, r.path) {
            case ("GET", "/api/cli-agents"):
                return .json(["devices": [], "sessions": [], "requests": [], "paused": state.paused])
            case ("GET", "/api/cli-agents/pause"):
                return .json(["paused": state.paused])
            case ("PUT", "/api/cli-agents/pause"):
                if let next = r.json["paused"] as? Bool { state.paused = next }
                return .json(["paused": state.paused])
            default:
                return .json(["error": "unhandled"], status: 404)
            }
        }
        let client = core.client(token: "tok")
        let initialPaused = try await client.cliPauseState()
        XCTAssertEqual(initialPaused, false)
        let pausedAfterSet = try await client.cliSetPaused(true)
        XCTAssertEqual(pausedAfterSet, true)
        XCTAssertEqual(core.recorded("/api/cli-agents/pause").last?.method, "PUT")
        XCTAssertEqual(core.recorded("/api/cli-agents/pause").last?.json["paused"] as? Bool, true)
        let snapshot = try await client.cliSnapshot()
        XCTAssertEqual(snapshot.paused, true)
        let pausedAfterResume = try await client.cliSetPaused(false)
        XCTAssertEqual(pausedAfterResume, false)

        let summaryWithPause = try JSONSerialization.data(withJSONObject: ["type": "summary", "waiting": 1, "running": 2, "paused": true])
        if case .summary(let waiting, let running, let paused)? = CliServerMessage.parse(summaryWithPause) {
            XCTAssertEqual(waiting, 1)
            XCTAssertEqual(running, 2)
            XCTAssertEqual(paused, true)
        } else {
            XCTFail("expected summary with paused")
        }

        let stateSummary = try decode(CliAgentsSummary.self, ["waiting": 0, "running": 1, "needsYou": 0, "paused": true])
        XCTAssertEqual(stateSummary.paused, true)

        XCTAssertEqual(CliTeamBriefing.stripFraming("[来自协作 Team，不是用户本人]\n正文内容"), "正文内容")
    }

    func testCliLaunchEchoEquatableAndTeamStatsStripping() {
        let img = CliImageUpload(name: "a.png", data: Data([1, 2, 3]))
        let echoA = CliLaunchEcho(text: "hi", localImages: [img], nativeQueued: false)
        let echoB = CliLaunchEcho(text: "hi", localImages: [img], nativeQueued: true)
        XCTAssertEqual(echoA, CliLaunchEcho(text: "hi", localImages: [img], nativeQueued: false))
        XCTAssertNotEqual(echoA, echoB)

        let worker1 = CliTeamWorkerView(
            id: "w1", runId: "r1", name: "codex-1", engine: .codex, sessionKey: "d1:codex:w1",
            title: "审查", permissions: .readonly, status: .running,
            context: CliContextUsage(used: 100, window: 1000), createdAt: 100, updatedAt: 200,
            stats: CliTeamWorkerStats(elapsedMs: 1000, tokens: 500, changes: nil, gitUnavailable: nil)
        )
        let worker2 = CliTeamWorkerView(
            id: "w1", runId: "r1", name: "codex-1", engine: .codex, sessionKey: "d1:codex:w1",
            title: "审查", permissions: .readonly, status: .running,
            context: CliContextUsage(used: 900, window: 1000), createdAt: 100, updatedAt: 5000,
            stats: CliTeamWorkerStats(elapsedMs: 9900, tokens: 4500, changes: nil, gitUnavailable: nil)
        )
        let run1 = CliTeamRunView(id: "r1", leadKey: "d1:claude:lead", status: .active, limitHit: "已满", heldCount: 1, workers: [worker1], createdAt: 100, updatedAt: 200)
        let run2 = CliTeamRunView(id: "r1", leadKey: "d1:claude:lead", status: .active, limitHit: "已满", heldCount: 1, workers: [worker2], createdAt: 100, updatedAt: 5000)
        XCTAssertEqual(run1.strippingLiveStats(), run2.strippingLiveStats())
        XCTAssertEqual(run1.strippingLiveStats().limitHit, "已满")
        XCTAssertEqual(run1.strippingLiveStats().heldCount, 1)
        XCTAssertEqual(run1.strippingLiveStats().workers.first?.permissions, .readonly)

        let runAlertChanged = CliTeamRunView(id: "r1", leadKey: "d1:claude:lead", status: .active, limitHit: "已满", heldCount: 2, workers: [worker2], createdAt: 100, updatedAt: 5000)
        XCTAssertNotEqual(run1.strippingLiveStats(), runAlertChanged.strippingLiveStats())
    }

    #if os(macOS)
    @MainActor
    func testMacDirectoryIgnoresLiveMetricsButTracksDisplayChanges() {
        let core = StubCore()
        let model = CliAgentsModel(client: { core.client(token: "tok") })
        var session = cliSession(state: .running, title: "A")
        model.handle(.message(.list(devices: [], sessions: [session])))
        nonisolated(unsafe) var changed = false
        withObservationTracking {
            _ = model.macDirectoryDisplaySessions
        } onChange: {
            changed = true
        }

        session.context = CliContextUsage(used: 256, window: 1024)
        session.telemetry = CliSessionTelemetry(liveTps: 37, streaming: true)
        model.handle(.message(.listDelta(upserts: [session], removes: [], devices: nil, summarySettingsChanged: false)))
        XCTAssertFalse(changed)
        XCTAssertEqual(model.displaySession(for: session.key)?.telemetry?.liveTps, 37)
        XCTAssertEqual(model.displaySession(for: session.key)?.context?.used, 256)

        session.title = "B"
        session.state = .waiting
        model.handle(.message(.listDelta(upserts: [session], removes: [], devices: nil, summarySettingsChanged: false)))
        XCTAssertTrue(changed)
        XCTAssertEqual(model.macDirectoryDisplaySessions.first?.title, "B")
        XCTAssertEqual(model.macDirectoryDisplaySessions.first?.state, .waiting)
        model.handle(.message(.listDelta(upserts: [], removes: [session.key], devices: nil, summarySettingsChanged: false)))
        XCTAssertTrue(model.macDirectoryDisplaySessions.isEmpty)
    }
    #endif

    @MainActor
    func testModelPerKeyObservationIsolatesUnrelatedSessionAndTeamStats() {
        let core = StubCore()
        let model = CliAgentsModel(client: { core.client(token: "tok") })
        let dev = CliDevice(
            id: "d1", name: "Mac", online: true,
            cliAgents: CliCapability(engines: [.claude, .codex], terminal: CliTerminalCapability(ready: true), features: ["compact"])
        )
        let keyA = "d1:claude:a"
        let keyB = "d1:claude:b"
        let sA = cliSession(keyA, state: .idle, at: 1000, title: "A")
        let sB = cliSession(keyB, state: .running, at: 1000, title: "B")
        model.handle(.message(.list(devices: [dev], sessions: [sA, sB])))

        let w1 = CliTeamWorkerView(
            id: "w1", runId: "r1", name: "codex-1", engine: .codex, sessionKey: keyB,
            title: "审查", permissions: .readonly, status: .running,
            context: CliContextUsage(used: 100, window: 1000), createdAt: 100, updatedAt: 200,
            stats: CliTeamWorkerStats(elapsedMs: 1000, tokens: 500, changes: nil, gitUnavailable: nil)
        )
        let run1 = CliTeamRunView(id: "r1", leadKey: keyA, status: .active, workers: [w1], createdAt: 100, updatedAt: 200)
        model.handle(.message(.team(runs: [run1], run: nil)))

        nonisolated(unsafe) var invalidatedA = false
        withObservationTracking {
            _ = model.session(for: keyA)
            _ = model.displaySession(for: keyA)
            _ = model.teamPaneRuns(forLead: keyA)
            _ = model.queueState(for: keyA)
            _ = model.hasCompact(keyA)
            _ = model.compactBlocksMessages(keyA)
            XCTAssertNil(model.compactBlocker(sA, instructions: ""))
            _ = model.transcript(keyA)
        } onChange: {
            invalidatedA = true
        }

        // Updating unrelated session B + live worker stats on A's run + B's queue revision must not invalidate A's isolated reads.
        let sB2 = cliSession(keyB, state: .running, at: 3000, title: "B")
        model.handle(.message(.listDelta(upserts: [sB2], removes: [], devices: nil, summarySettingsChanged: false)))
        let w2 = CliTeamWorkerView(
            id: "w1", runId: "r1", name: "codex-1", engine: .codex, sessionKey: keyB,
            title: "审查", permissions: .readonly, status: .running,
            context: CliContextUsage(used: 900, window: 1000), createdAt: 100, updatedAt: 3000,
            stats: CliTeamWorkerStats(elapsedMs: 9000, tokens: 4000, changes: nil, gitUnavailable: nil)
        )
        let run2 = CliTeamRunView(id: "r1", leadKey: keyA, status: .active, workers: [w2], createdAt: 100, updatedAt: 3000)
        model.handle(.message(.team(runs: nil, run: run2)))
        model.openSession(keyB)
        let qB = CliSessionQueue(sessionKey: keyB, entries: [], paused: false, pauseReason: nil)
        model.handle(.message(.queue(qB)))
        model.handle(.message(.queue(qB)))

        XCTAssertFalse(invalidatedA)
        XCTAssertEqual(model.liveTeamRuns(forLead: keyA).first?.workers.first?.stats?.elapsedMs, 9000)

        // Real status change on A's worker DOES invalidate A's isolated pane runs.
        let wDone = CliTeamWorkerView(
            id: "w1", runId: "r1", name: "codex-1", engine: .codex, sessionKey: keyB,
            title: "审查", permissions: .readonly, status: .reported,
            context: CliContextUsage(used: 900, window: 1000), createdAt: 100, updatedAt: 4000,
            stats: CliTeamWorkerStats(elapsedMs: 9000, tokens: 4000, changes: nil, gitUnavailable: nil)
        )
        let run3 = CliTeamRunView(id: "r1", leadKey: keyA, status: .active, workers: [wDone], createdAt: 100, updatedAt: 4000)
        model.handle(.message(.team(runs: nil, run: run3)))
        XCTAssertTrue(invalidatedA)
    }

    func testReconnectSnapshotGuardsEmptyAndStaleProjectedSnapshots() {
        let older = CliItem(id: "u0", ts: 1, kind: .user, text: "更早的提问", seq: 100, turnId: "t0")
        let anchor = CliItem(id: "u1", ts: 2, kind: .user, text: "当前提问", seq: 200, turnId: "t1")
        let reply = CliItem(id: "a1", ts: 3, kind: .assistant, text: "当前回复", seq: 250, turnId: "t1")
        let newer = CliItem(id: "u2", ts: 4, kind: .user, text: "更新的实时提问", seq: 300, turnId: "t2")
        let state = CliTranscript.SyncState(epoch: 2, items: [older, anchor, reply, newer], more: false)

        // Incomplete empty snapshot at the same or unknown epoch must not clear visible items.
        XCTAssertEqual(CliTranscript.applySnapshot(state, items: [], more: false, epoch: 2), state)
        XCTAssertEqual(CliTranscript.applySnapshot(state, items: [], more: false, epoch: nil), state)

        // Delayed strictly-older projected snapshot must not drop newer live turns.
        let delayedOlder = CliItem(id: "u-old", ts: 0, kind: .user, text: "延迟旧快照", seq: 50, turnId: "t-old")
        XCTAssertEqual(CliTranscript.applySnapshot(state, items: [delayedOlder], more: true, epoch: 2), state)

        // Overlapping same-epoch snapshot preserves earlier loaded pages (even when more == false) and newer live turns.
        let updatedAnchor = CliItem(id: "u1-fresh", ts: 2, kind: .user, text: "当前提问", seq: 200, turnId: "t1")
        let merged = CliTranscript.applySnapshot(state, items: [updatedAnchor], more: false, epoch: 2)
        XCTAssertEqual(merged.items.map(\.id), ["u0", "u1-fresh", "u2"])
        XCTAssertFalse(merged.more)

        // Strictly higher epoch is an authoritative rewind/reset and replaces cleanly even when empty.
        let rewound = CliTranscript.applySnapshot(state, items: [], more: false, epoch: 3)
        XCTAssertEqual(rewound.epoch, 3)
        XCTAssertTrue(rewound.items.isEmpty)
    }

    func testReconcilePendingReplacesOpenCardsAndPreservesClosedReceipts() {
        let key1 = "d1:claude:s1"
        let key2 = "d1:codex:s2"
        let gone = cliRequest("gone", key: key1)
        let still = cliRequest("still", key: key1)
        let answered = cliRequest("answered", key: key1)
        let fresh = cliRequest("fresh", key: key1)
        var asyncCard = cliRequest("codex-ask:1", key: key2, kind: .question)
        asyncCard.tool = "request_user_input_async"

        var store = CliRequestStore()
        store.setPending(key1, [gone, still, answered])
        store.markAnswered(key1, answered.id, .allow)
        store.setPending(key2, [asyncCard])
        store.resolve(key2, asyncCard.id, by: .nexbot)
        store.markAnswered(key2, asyncCard.id, .allow, outcome: "unknown")

        var reissued = asyncCard
        reissued.createdAt += 10
        store.reconcilePending([still, fresh, reissued])

        XCTAssertEqual(store.pending(key1, now: 0).map(\.id), ["still", "fresh"])
        XCTAssertEqual(store.records[key1]?.first?.id, "answered")
        XCTAssertEqual(store.records[key1]?.first?.closed, true)
        XCTAssertEqual(store.pending(key2, now: 0).map(\.id), [asyncCard.id])

        // Authoritative empty list drops open cards across sessions while preserving local closed receipts.
        store.reconcilePending([])
        XCTAssertTrue(store.pending(key1, now: 0).isEmpty)
        XCTAssertEqual(store.records[key1]?.map(\.id), ["answered"])
        XCTAssertNil(store.records[key2])
    }
}
