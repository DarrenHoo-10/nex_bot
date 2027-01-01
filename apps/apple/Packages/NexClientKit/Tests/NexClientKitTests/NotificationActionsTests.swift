import XCTest
@testable import NexClientKit

final class NotificationActionsTests: XCTestCase {
    func testQuickApproveRequiresExplicitQuickTrueAndPermissionKind() {
        let valid = NotificationRequestMetadata(id: "req-1", kind: "permission", quick: true, command: true)
        XCTAssertTrue(NotificationActionPolicy.canQuickApprove(request: valid))
        XCTAssertTrue(NotificationActionPolicy.canQuickApprove(request: valid, stage: "needs_you"))

        // Missing or false `quick` must NEVER show approve buttons.
        XCTAssertFalse(NotificationActionPolicy.canQuickApprove(request: .init(id: "req-1", kind: "permission", quick: nil)))
        XCTAssertFalse(NotificationActionPolicy.canQuickApprove(request: .init(id: "req-1", kind: "permission", quick: false)))

        // Non-permission kinds or empty IDs or non-needs_you stages are rejected even if quick=true.
        XCTAssertFalse(NotificationActionPolicy.canQuickApprove(request: .init(id: "req-1", kind: "question", quick: true)))
        XCTAssertFalse(NotificationActionPolicy.canQuickApprove(request: .init(id: "req-1", kind: "secret", quick: true)))
        XCTAssertFalse(NotificationActionPolicy.canQuickApprove(request: .init(id: "", kind: "permission", quick: true)))
        XCTAssertFalse(NotificationActionPolicy.canQuickApprove(request: valid, stage: "done"))
        XCTAssertFalse(NotificationActionPolicy.canQuickApprove(request: nil))
    }

    func testSanitizedCategoryDowngradesApprovalWhenNotQuick() {
        let quickPerm = NotificationRequestMetadata(id: "r1", kind: "permission", quick: true)
        let slowPerm = NotificationRequestMetadata(id: "r1", kind: "permission", quick: false)
        let missingQuick = NotificationRequestMetadata(id: "r1", kind: "permission", quick: nil)

        XCTAssertEqual(
            NotificationActionPolicy.sanitizedCategory(rawCategory: NotificationCategoryID.approval, request: quickPerm, stage: "needs_you"),
            NotificationCategoryID.approval
        )
        XCTAssertEqual(
            NotificationActionPolicy.sanitizedCategory(rawCategory: NotificationCategoryID.approval, request: slowPerm, stage: "needs_you"),
            NotificationCategoryID.message
        )
        XCTAssertEqual(
            NotificationActionPolicy.sanitizedCategory(rawCategory: NotificationCategoryID.approval, request: missingQuick, stage: "needs_you"),
            NotificationCategoryID.message
        )
        XCTAssertEqual(
            NotificationActionPolicy.sanitizedCategory(rawCategory: NotificationCategoryID.reply, request: nil, stage: "done"),
            NotificationCategoryID.reply
        )
    }

    func testUnlockPolicy() {
        XCTAssertTrue(NotificationActionPolicy.requiresUnlock(for: .allow))
        XCTAssertTrue(NotificationActionPolicy.requiresUnlock(for: .reply))
        XCTAssertFalse(NotificationActionPolicy.requiresUnlock(for: .deny))
    }

    func testExecutionRefusesOnSessionMismatchOrLoggedOut() {
        let req = NotificationRequestMetadata(id: "req-1", kind: "permission", quick: true)
        let ctx = NotificationActionContext(pushSession: "sess-old", cliSessionKey: "dev:1", stage: "needs_you", request: req)

        XCTAssertEqual(
            NotificationActionPolicy.planExecution(action: .allow, context: ctx, activeSessionID: "sess-new"),
            .sessionMismatch
        )
        XCTAssertEqual(
            NotificationActionPolicy.planExecution(action: .deny, context: ctx, activeSessionID: nil),
            .sessionMismatch
        )
        XCTAssertEqual(
            NotificationActionPolicy.planExecution(action: .reply("hi"), context: ctx, activeSessionID: "sess-new"),
            .sessionMismatch
        )

        // Missing both pushSession and activityScope fails closed.
        let unscoped = NotificationActionContext(cliSessionKey: "dev:1", stage: "needs_you", request: req)
        XCTAssertEqual(
            NotificationActionPolicy.planExecution(action: .allow, context: unscoped, activeSessionID: "sess-new"),
            .sessionMismatch
        )
    }

    func testExecutionPlansForCliBotAndLiveActivityScope() {
        let session = "sess-live-1"
        let scope = NotificationActionPolicy.sessionScopeDigest(session)
        let req = NotificationRequestMetadata(id: "req-42", kind: "permission", quick: true, hash: "abc123")

        // CLI allow & deny via pushSession.
        let cliCtx = NotificationActionContext(pushSession: session, cliSessionKey: "dev:cli:1", stage: "needs_you", request: req)
        XCTAssertEqual(
            NotificationActionPolicy.planExecution(action: .allow, context: cliCtx, activeSessionID: session),
            .answerCli(requestID: "req-42", key: "dev:cli:1", allow: true)
        )
        XCTAssertEqual(
            NotificationActionPolicy.planExecution(action: .deny, context: cliCtx, activeSessionID: session),
            .answerCli(requestID: "req-42", key: "dev:cli:1", allow: false)
        )

        // Bot allow via Live Activity scope digest.
        let botCtx = NotificationActionContext(activityScope: scope, botID: "bot-7", stage: "needs_you", request: req)
        XCTAssertEqual(
            NotificationActionPolicy.planExecution(action: .allow, context: botCtx, activeSessionID: session),
            .decideBotApproval(requestID: "req-42", hash: "abc123", botID: "bot-7", allow: true)
        )

        // Non-quick request must never execute allow or deny.
        let nonQuickCtx = NotificationActionContext(
            pushSession: session,
            cliSessionKey: "dev:cli:1",
            stage: "needs_you",
            request: .init(id: "req-42", kind: "permission", quick: false)
        )
        XCTAssertEqual(
            NotificationActionPolicy.planExecution(action: .allow, context: nonQuickCtx, activeSessionID: session),
            .ignore
        )

        // Replies trim whitespace and ignore empty strings.
        let replyCli = NotificationActionContext(pushSession: session, cliSessionKey: "dev:cli:1", stage: "done")
        XCTAssertEqual(
            NotificationActionPolicy.planExecution(action: .reply("  继续执行  \n"), context: replyCli, activeSessionID: session),
            .sendCliMessage(key: "dev:cli:1", text: "继续执行")
        )
        XCTAssertEqual(
            NotificationActionPolicy.planExecution(action: .reply("   \n"), context: replyCli, activeSessionID: session),
            .ignore
        )

        let replyBot = NotificationActionContext(pushSession: session, botID: "bot-7")
        XCTAssertEqual(
            NotificationActionPolicy.planExecution(action: .reply("收到"), context: replyBot, activeSessionID: session),
            .sendBotInput(botID: "bot-7", text: "收到")
        )
    }

    func testFailureNoticeTruthfulCopyAndDraftPreservation() {
        let expired = NotificationActionPolicy.failureNotice(status: 404, code: "not_found", message: "请求不存在", action: .allow, targetTitle: "前端构建")
        XCTAssertTrue(expired.isStale)
        XCTAssertFalse(expired.retryable)
        XCTAssertFalse(expired.saveDraft)
        XCTAssertEqual(expired.title, "前端构建")
        XCTAssertEqual(expired.body, "该请求已处理或已过期")

        let replyFailed = NotificationActionPolicy.failureNotice(status: 503, code: nil, message: "离线", action: .reply, targetTitle: "小助手")
        XCTAssertFalse(replyFailed.isStale)
        XCTAssertTrue(replyFailed.saveDraft)
        XCTAssertFalse(replyFailed.retryable)
        XCTAssertEqual(replyFailed.body, "回复未发出，已保存到草稿")

        let authFailed = NotificationActionPolicy.failureNotice(status: 401, code: nil, message: nil, action: .allow, targetTitle: nil)
        XCTAssertEqual(authFailed.title, "NexBot")
        XCTAssertFalse(authFailed.saveDraft)
        XCTAssertFalse(authFailed.retryable)
    }

    func testWithdrawPayloadMatchingAndBounds() {
        let userInfo: [AnyHashable: Any] = [
            "aps": ["content-available": 1],
            "withdraw": [
                "requests": ["req-1", "req-2"],
                "sessions": ["dev:s1"],
                "bots": ["bot-9"],
            ],
        ]
        let payload = NotificationWithdrawPayload(userInfo: userInfo)
        XCTAssertNotNil(payload)
        XCTAssertTrue(payload!.matches(userInfo: ["request": ["id": "req-2", "kind": "permission"]]))
        XCTAssertTrue(payload!.matches(userInfo: ["requestID": "req-1"]))
        XCTAssertTrue(payload!.matches(userInfo: ["cliSessionKey": "dev:s1"]))
        XCTAssertTrue(payload!.matches(userInfo: ["botID": "bot-9"]))
        XCTAssertFalse(payload!.matches(userInfo: ["botID": "bot-other", "request": ["id": "req-other"]]))
        XCTAssertNil(NotificationWithdrawPayload(userInfo: ["withdraw": ["requests": []]]))
    }

    func testLateWithdrawKeepsNotificationsSentAfterIt() throws {
        let payload = try XCTUnwrap(NotificationWithdrawPayload(userInfo: [
            "withdraw": ["at": 1_000, "requests": ["req-1"], "sessions": ["dev:s1"], "bots": ["bot-9"]] as [String: Any],
        ]))
        XCTAssertTrue(payload.matches(userInfo: ["cliSessionKey": "dev:s1", "sentAt": 1_000]))
        XCTAssertFalse(payload.matches(userInfo: ["cliSessionKey": "dev:s1", "sentAt": 1_001]))
        XCTAssertFalse(payload.matches(userInfo: ["botID": "bot-9", "sentAt": 2_000]))
        // A settled card never comes back under the same ID, and local notifications carry no send time.
        XCTAssertTrue(payload.matches(userInfo: ["request": ["id": "req-1"], "cliSessionKey": "dev:s1", "sentAt": 2_000]))
        XCTAssertTrue(payload.matches(userInfo: ["cliSessionKey": "dev:s1"]))
    }

    func testMobileNotificationPreferenceRulesMigrationAndRegistrationPayload() throws {
        // v2 JSON without `rules` and `enabled: false` migrates to all three categories off while keeping muted bots.
        let legacyOffJSON = #"{"enabled":false,"cliEnabled":true,"replyScope":"all","replyBotIDs":[],"mutedBotIDs":["b-mute"],"legacyCustomScope":false}"#
        let decodedOff = try JSONDecoder().decode(MobileNotificationPreference.self, from: Data(legacyOffJSON.utf8))
        XCTAssertFalse(decodedOff.enabled)
        XCTAssertEqual(decodedOff.rules, .allOff)
        XCTAssertEqual(decodedOff.mutedBotIDs, ["b-mute"])

        // Editing rules updates `enabled`, clears legacyCustomScope, keeps mutedBotIDs, and emits rules + features.
        var pref = decodedOff
        pref.setRules(MobileNotificationRules(attention: true, completion: .long, replies: false, quiet: true, quietStart: 23 * 60, quietEnd: 7 * 60))
        XCTAssertTrue(pref.enabled)
        XCTAssertEqual(pref.mutedBotIDs, ["b-mute"])
        XCTAssertTrue(pref.allowsBotNotification(botID: "b-mute", kind: .approval))
        XCTAssertFalse(pref.allowsBotNotification(botID: "b-any", kind: .reply))
        XCTAssertTrue(pref.allowsBotNotification(botID: "b-any", kind: .report))

        let payload = pref.registrationPayload(currentBotIDs: ["b-any", "b-mute"], liveActivityEnabled: true, timeZone: "Asia/Shanghai")
        XCTAssertEqual(payload.features, ["withdraw"])
        XCTAssertEqual(payload.rules.attention, true)
        XCTAssertEqual(payload.rules.completion, .long)
        XCTAssertEqual(payload.rules.replies, false)
        XCTAssertEqual(payload.rules.quiet, true)
        XCTAssertEqual(payload.rules.quietStart, 23 * 60)
        XCTAssertEqual(payload.rules.quietEnd, 7 * 60)
        XCTAssertEqual(payload.rules.timeZone, "Asia/Shanghai")
        XCTAssertEqual(payload.replyBotIDs, [])
    }

    func testLocalFallbackNotificationRuleEngine() {
        // Completion: always / long (300s threshold, unknown duration defaults to allow) / off
        let always = MobileNotificationRules(attention: true, completion: .always, replies: true, quiet: false)
        XCTAssertEqual(
            MobileLocalNotificationPolicy.evaluate(rules: always, kind: .completion, durationMs: 10_000, minutesOfDay: 12 * 60),
            .deliver(quiet: false)
        )

        let longOnly = MobileNotificationRules(attention: true, completion: .long, replies: true, quiet: false)
        XCTAssertEqual(
            MobileLocalNotificationPolicy.evaluate(rules: longOnly, kind: .completion, durationMs: 299_999, minutesOfDay: 12 * 60),
            .suppress
        )
        XCTAssertEqual(
            MobileLocalNotificationPolicy.evaluate(rules: longOnly, kind: .completion, durationMs: 300_000, minutesOfDay: 12 * 60),
            .deliver(quiet: false)
        )
        XCTAssertEqual(
            MobileLocalNotificationPolicy.evaluate(rules: longOnly, kind: .completion, durationMs: nil, minutesOfDay: 12 * 60),
            .deliver(quiet: false)
        )

        let completionOff = MobileNotificationRules(attention: true, completion: .off, replies: true, quiet: false)
        XCTAssertEqual(
            MobileLocalNotificationPolicy.evaluate(rules: completionOff, kind: .completion, durationMs: 600_000, minutesOfDay: 12 * 60),
            .suppress
        )
        // Errors are attention, not completion.
        XCTAssertEqual(
            MobileLocalNotificationPolicy.evaluate(rules: completionOff, kind: MobileLocalNotificationPolicy.eventKind(for: .error, stage: "error"), durationMs: 1_000, minutesOfDay: 12 * 60),
            .deliver(quiet: false)
        )

        // Attention toggle and Bot replies toggle.
        let attentionOff = MobileNotificationRules(attention: false, completion: .always, replies: false, quiet: false)
        XCTAssertEqual(
            MobileLocalNotificationPolicy.evaluate(rules: attentionOff, kind: .attention, minutesOfDay: 12 * 60),
            .suppress
        )
        XCTAssertEqual(
            MobileLocalNotificationPolicy.evaluate(rules: attentionOff, kind: .reply, minutesOfDay: 12 * 60),
            .suppress
        )
        XCTAssertEqual(
            MobileLocalNotificationPolicy.evaluate(rules: attentionOff, kind: .completion, durationMs: 1000, minutesOfDay: 12 * 60),
            .deliver(quiet: false)
        )

        // Quiet hours crossing midnight: completion and replies suppressed; attention delivered quietly.
        let quietRules = MobileNotificationRules(attention: true, completion: .always, replies: true, quiet: true, quietStart: 22 * 60, quietEnd: 8 * 60)
        XCTAssertEqual(
            MobileLocalNotificationPolicy.evaluate(rules: quietRules, kind: .attention, minutesOfDay: 23 * 60),
            .deliver(quiet: true)
        )
        XCTAssertEqual(
            MobileLocalNotificationPolicy.evaluate(rules: quietRules, kind: .attention, minutesOfDay: 3 * 60),
            .deliver(quiet: true)
        )
        XCTAssertEqual(
            MobileLocalNotificationPolicy.evaluate(rules: quietRules, kind: .completion, durationMs: 600_000, minutesOfDay: 23 * 60),
            .suppress
        )
        XCTAssertEqual(
            MobileLocalNotificationPolicy.evaluate(rules: quietRules, kind: .reply, minutesOfDay: 3 * 60),
            .suppress
        )
        XCTAssertEqual(
            MobileLocalNotificationPolicy.evaluate(rules: quietRules, kind: .attention, minutesOfDay: 10 * 60),
            .deliver(quiet: false)
        )
        XCTAssertEqual(
            MobileLocalNotificationPolicy.evaluate(rules: quietRules, kind: .completion, durationMs: 1_000, minutesOfDay: 10 * 60),
            .deliver(quiet: false)
        )
    }

    func testLocalFallbackSubtitleAndCategoryAlignment() {
        let quickPerm = NotificationRequestMetadata(id: "r1", kind: "permission", quick: true, command: true)
        let nonQuickPerm = NotificationRequestMetadata(id: "r2", kind: "permission", quick: nil)
        let questionReq = NotificationRequestMetadata(id: "r3", kind: "question", quick: nil)
        let secretReq = NotificationRequestMetadata(id: "r4", kind: "secret", quick: nil)

        // Subtitle = 「状态 · 设备」 for Agent; 「状态」 for Bot reports/approvals; nil for ordinary Bot replies.
        XCTAssertEqual(MobileLocalNotificationPolicy.formattedSubtitle(stage: "needs_you", request: quickPerm, deviceSubtitle: "开发机"), "等你批准 · 开发机")
        XCTAssertEqual(MobileLocalNotificationPolicy.formattedSubtitle(stage: "needs_you", request: questionReq, deviceSubtitle: "开发机"), "等你回答 · 开发机")
        XCTAssertEqual(MobileLocalNotificationPolicy.formattedSubtitle(stage: "needs_you", request: secretReq, deviceSubtitle: "开发机"), "等你填密钥 · 开发机")
        XCTAssertEqual(MobileLocalNotificationPolicy.formattedSubtitle(stage: "decide", request: nil, deviceSubtitle: "开发机"), "等你定 · 开发机")
        XCTAssertEqual(MobileLocalNotificationPolicy.formattedSubtitle(stage: "error", request: nil, deviceSubtitle: "开发机"), "出错了 · 开发机")
        XCTAssertEqual(MobileLocalNotificationPolicy.formattedSubtitle(stage: "done", request: nil, deviceSubtitle: "开发机"), "有结果了 · 开发机")
        XCTAssertEqual(MobileLocalNotificationPolicy.formattedSubtitle(stage: "done", request: nil, deviceSubtitle: nil), "有结果了")
        XCTAssertNil(MobileLocalNotificationPolicy.formattedSubtitle(stage: nil, request: nil, deviceSubtitle: nil))

        // Category matches remote push safety gate: quick=true -> approval; non-quick -> message; done/asked/Bot reply -> reply.
        XCTAssertEqual(MobileLocalNotificationPolicy.categoryIdentifier(stage: "needs_you", request: quickPerm, isBot: false), NotificationCategoryID.approval)
        XCTAssertEqual(MobileLocalNotificationPolicy.categoryIdentifier(stage: "needs_you", request: nonQuickPerm, isBot: false), NotificationCategoryID.message)
        XCTAssertEqual(MobileLocalNotificationPolicy.categoryIdentifier(stage: "needs_you", request: questionReq, isBot: false), NotificationCategoryID.message)
        XCTAssertEqual(MobileLocalNotificationPolicy.categoryIdentifier(stage: "asked", request: nil, isBot: false), NotificationCategoryID.reply)
        XCTAssertEqual(MobileLocalNotificationPolicy.categoryIdentifier(stage: "done", request: nil, isBot: false), NotificationCategoryID.reply)
        XCTAssertEqual(MobileLocalNotificationPolicy.categoryIdentifier(stage: "error", request: nil, isBot: false), NotificationCategoryID.message)
        XCTAssertEqual(MobileLocalNotificationPolicy.categoryIdentifier(stage: "decide", request: nil, isBot: false), NotificationCategoryID.message)
        XCTAssertEqual(MobileLocalNotificationPolicy.categoryIdentifier(stage: nil, request: nil, isBot: true), NotificationCategoryID.reply)
    }

    func testCoreFieldAlignmentDecoding() throws {
        // Attention view with `request` and `turnDurationMs`.
        let attJSON = #"{"key":"d:c:1","phase":"done","rank":20,"counted":false,"since":100,"turnDurationMs":350000,"request":{"id":"req-1","kind":"permission","quick":true,"command":true}}"#
        let att = try JSONDecoder().decode(CliAttentionView.self, from: Data(attJSON.utf8))
        XCTAssertEqual(att.turnDurationMs, 350_000)
        XCTAssertEqual(att.request?.id, "req-1")
        XCTAssertEqual(att.request?.quick, true)
        XCTAssertEqual(att.request?.command, true)

        // Approval with `quick`, `command`, `mobile_preview`.
        let appJSON = #"{"id":"ap-1","bot_id":"b1","argument_hash":"h1","tool_name":"shell","quick":true,"command":true,"mobile_preview":"git status"}"#
        let approval = try JSONDecoder().decode(Approval.self, from: Data(appJSON.utf8))
        XCTAssertEqual(approval.quick, true)
        XCTAssertEqual(approval.command, true)
        XCTAssertEqual(approval.mobilePreview, "git status")

        // Bot with `notification_stage` and `notification_duration_ms`.
        let botJSON = #"{"id":"b1","name":"助手","notification_stage":"done","notification_duration_ms":420000}"#
        let bot = try JSONDecoder().decode(Bot.self, from: Data(botJSON.utf8))
        XCTAssertEqual(bot.notificationStage, "done")
        XCTAssertEqual(bot.notificationDurationMs, 420_000)

        // LiveActivityItem with `request.hash`.
        let itemJSON = #"{"key":"bot:b1","phase":"needs_you","rank":10,"title":"助手","preview":"ls","since":1,"source":"bot","botId":"b1","request":{"id":"ap-1","kind":"permission","quick":true,"command":true,"hash":"h1"}}"#
        let item = try JSONDecoder().decode(LiveActivityItem.self, from: Data(itemJSON.utf8))
        XCTAssertEqual(item.request?.hash, "h1")
        XCTAssertEqual(item.request?.quick, true)
    }

    @MainActor
    func testCliNotifyingProtocolPreservesDetailsThroughExistentialDispatch() {
        final class Recorder: CliNotifying {
            var received: [(kind: CliNotificationKind, details: CliNotificationDetails)] = []
            func notify(title: String, subtitle: String?, body: String, key: CliSessionKey, kind: CliNotificationKind, details: CliNotificationDetails) {
                received.append((kind, details))
            }
        }
        let recorder = Recorder()
        let existential: any CliNotifying = recorder
        let meta = NotificationRequestMetadata(id: "req-quick", kind: "permission", quick: true, command: true, hash: "h-1")
        let details = CliNotificationDetails(stage: "needs_you", request: meta, durationMs: nil)
        existential.notify(title: "构建", subtitle: "开发机", body: "git status", key: "d:c:1", kind: .request, details: details)

        XCTAssertEqual(recorder.received.count, 1)
        XCTAssertEqual(recorder.received.first?.kind, .request)
        XCTAssertEqual(recorder.received.first?.details, details)
        XCTAssertEqual(recorder.received.first?.details.request?.quick, true)
        XCTAssertEqual(recorder.received.first?.details.request?.command, true)
        XCTAssertEqual(recorder.received.first?.details.request?.hash, "h-1")
    }
}
