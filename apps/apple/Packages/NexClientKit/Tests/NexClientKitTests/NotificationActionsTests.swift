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
}
