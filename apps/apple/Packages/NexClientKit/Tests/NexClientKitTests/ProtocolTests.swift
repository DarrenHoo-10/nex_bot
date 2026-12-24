import XCTest
@testable import NexClientKit

final class ProtocolTests: XCTestCase {
    func testOriginRules() throws {
        XCTAssertEqual(try CoreOrigin("https://bot.nexorai.com.cn").string, "https://bot.nexorai.com.cn")
        XCTAssertEqual(try CoreOrigin("https://Bot.Example.com:443/").string, "https://bot.example.com")
        XCTAssertEqual(try CoreOrigin("http://127.0.0.1:8080").string, "http://127.0.0.1:8080")
        XCTAssertEqual(try CoreOrigin("http://[::1]:3000").string, "http://[::1]:3000")
        for ok in ["http://localhost", "http://10.1.2.3", "http://192.168.0.5", "http://172.16.0.1", "http://172.31.255.1"] { XCTAssertNoThrow(try CoreOrigin(ok), ok) }
        for bad in ["http://example.com", "http://172.32.0.1", "http://172.15.0.1", "http://11.0.0.1", "http://192.169.0.1", "ftp://localhost", "https://u:p@example.com",
                    "https://example.com/path", "https://example.com/?q=1", "https://example.com/#x", "https://example.com?", "not a url", "", "http://10.0.0.256"] {
            XCTAssertThrowsError(try CoreOrigin(bad), bad)
        }
        XCTAssertTrue(try CoreOrigin("http://localhost:1").allowsPasswordLogin)
        XCTAssertTrue(try CoreOrigin("https://example.com").allowsPasswordLogin)
        XCTAssertEqual(CoreOrigin.default.string, "https://bot.nexorai.com.cn")
    }

    func testLaunchOptions() {
        let o = LaunchOptions.parse(arguments: ["app", "--profile=fx", "--origin=http://127.0.0.1:9"], environment: ["NEXBOT_PROFILE": "env", "NEXBOT_CORE_ORIGIN": "https://x.com"])
        XCTAssertEqual(o, LaunchOptions(profile: "fx", origin: "http://127.0.0.1:9"))
        let e = LaunchOptions.parse(arguments: ["app"], environment: ["NEXBOT_PROFILE": "env", "NEXBOT_CORE_ORIGIN": "https://x.com"])
        XCTAssertEqual(e, LaunchOptions(profile: "env", origin: "https://x.com"))
        XCTAssertEqual(LaunchOptions.parse(arguments: ["--profile="], environment: [:]).profile, nil)
        let standaloneFixture = LaunchOptions.parse(arguments: ["app", "--fixture"], environment: [:])
        XCTAssertTrue(standaloneFixture.fixture)
        XCTAssertFalse(standaloneFixture.isDefaultProfile)
        XCTAssertNotEqual(standaloneFixture.effectiveProfile, "default")
        XCTAssertTrue(standaloneFixture.effectiveProfile.hasPrefix("fixture-"))
        XCTAssertTrue(LaunchOptions.parse(arguments: ["app"], environment: ["NEXBOT_FIXTURE": "1"]).fixture)
        XCTAssertTrue(LaunchOptions.parse(arguments: ["app", "--profile=fixture-01"], environment: [:]).fixture)
        XCTAssertFalse(LaunchOptions.parse(arguments: ["app", "--profile=custom"], environment: [:]).fixture)
        XCTAssertTrue(LaunchOptions.parse(arguments: ["app"], environment: [:]).isDefaultProfile)
        XCTAssertTrue(LaunchOptions.parse(arguments: ["app", "--profile=default"], environment: [:]).isDefaultProfile)
        XCTAssertTrue(LaunchOptions.isValidFixtureProfileName("fixture-01"))
        XCTAssertFalse(LaunchOptions.isValidFixtureProfileName("default"))
        XCTAssertFalse(LaunchOptions.isValidFixtureProfileName("../escape"))
        XCTAssertFalse(LaunchOptions.isValidFixtureProfileName("nested/path"))
        XCTAssertThrowsError(try LaunchOptions(profile: "../escape", fixture: true).validatedFixtureProfile())
        XCTAssertThrowsError(try LaunchOptions(profile: "default", fixture: true).validatedFixtureProfile())
        XCTAssertEqual(try LaunchOptions(profile: "fixture-01", fixture: true).validatedFixtureProfile(), "fixture-01")
        XCTAssertThrowsError(try LaunchOptions(origin: "http://example.com").originOverride())
    }

    func decode<T: Decodable>(_ type: T.Type, _ json: String) throws -> T { try JSONDecoder().decode(T.self, from: Data(json.utf8)) }

    func testIdentityAndLoginDTOs() throws {
        let id = try decode(ClientIdentity.self, #"{"version":1,"coreId":"c1","mode":"connected","loginRequired":true,"initialized":true,"loginMethods":["password"],"provider":{"type":"nex-user","name":"X"}}"#)
        XCTAssertEqual(id, ClientIdentity(coreId: "c1", mode: "connected"))
        let local = try decode(ClientIdentity.self, #"{"version":1,"coreId":"c1","mode":"local-owner","loginMethods":["one-time-code"]}"#)
        XCTAssertFalse(local.loginRequired)
        let tx = try decode(LoginTransaction.self, #"{"transactionId":"t","bindingToken":"b","stepId":"s","challenge":"password","expiresAt":1760000000000}"#)
        XCTAssertEqual(tx.challenge, .string("password"))
        let session = try decode(LoginSession.self, #"{"token":"T","sessionId":"s1","expiresAt":1760000000000.0,"coreId":"c1","protocol":"native-v1","version":1}"#)
        XCTAssertEqual(session.expiresAt, 1_760_000_000_000)
        let check = try decode(SessionCheck.self, #"{"authenticated":true,"protocol":"native-v1","sessionId":"s1","coreId":"c1","expiresAt":17.5}"#)
        XCTAssertTrue(check.authenticated)
        XCTAssertThrowsError(try decode(LoginTransaction.self, #"{"transactionId":"t"}"#))
    }

    func testTodoSummaryFromOwnerState() throws {
        let state = try decode(WorkspaceState.self, """
        {"sync":{"coreId":"fixture","bootId":"one"},"todoSummary":{"date":"2026-12-05",
         "overdue":2,"dueToday":3,"review":1,"total":6,"attention":true,"dailyPanel":false,"dailyPanelEnabled":true}}
        """)
        let summary = try XCTUnwrap(state.todoSummary)
        XCTAssertEqual(summary.date, "2026-12-05")
        XCTAssertEqual([summary.overdue, summary.dueToday, summary.review, summary.total], [2, 3, 1, 6])
        XCTAssertTrue(summary.attention)
        XCTAssertFalse(summary.dailyPanel)
        XCTAssertTrue(summary.dailyPanelEnabled)
        XCTAssertNil(try decode(WorkspaceState.self, #"{"sync":{}}"#).todoSummary)
    }

    func testMessageTodoArrayTakesPrecedenceOverLastWrite() throws {
        let single = try decode(AgentMessage.self, #"{"todo":{"id":"a","action":"save"}}"#)
        XCTAssertEqual(single.todos.map(\.id), ["a"])
        XCTAssertEqual(single.todos.first?.action, .save)
        let multi = try decode(AgentMessage.self, """
        {"todos":[{"id":"a","action":"save"},{"id":"b","action":"delete"}],"todo":{"id":"b","action":"delete"}}
        """)
        XCTAssertEqual(multi.todos.map(\.id), ["a", "b"])
        XCTAssertEqual(multi.todos.last?.action, .delete)
        XCTAssertEqual(multi.todos.last, multi.todo)
        XCTAssertTrue(try decode(AgentMessage.self, #"{"todos":[],"todo":{"id":"b","action":"delete"}}"#).todos.isEmpty)
        XCTAssertTrue(try decode(AgentMessage.self, #"{"todo":{"id":"x","action":"unknown"}}"#).todos.isEmpty)
    }

    func testWorkspaceStateDecoding() throws {
        let json = """
        {"sync":{"cursor":12,"privacyEpoch":1.0,"coreId":"c1","bootId":"b"},"extra":{"a":1},
         "bots":[{"id":"b1","name":"小助手","instructions":"hi","version":3,"read_seq":4,"unread_count":2,"topic_count":3,"topic_unread_count":1,"last_message":"你好","last_message_at":1760000000000,"policy_version":1}],
         "approvals":[{"id":"a1","argument_hash":"\(String(repeating: "f", count: 64))","expires_at":1760000099000,"tool_name":"device.exec","arguments_json":"{\\"command\\":\\"ls\\"}","bot_id":"b1","task_id":"t1","call_id":"c"}],
         "tasks":[{"id":"t1","bot_id":"b1","origin":"owner","status":"running","active_tool":"memory.search","ended_at":null,"created_at":1760000000000},{"id":"t0","bot_id":"b1","status":"succeeded","ended_at":1760000001000,"active_tool":null}],
         "routines":[{"id":"r","enabled":1}],"devices":[],"onlineDevices":["d1"],"memories":[{"id":"m"}],"usage":[]}
        """
        let s = try decode(WorkspaceState.self, json)
        XCTAssertEqual(s.sync.privacyEpoch, 1)
        XCTAssertEqual(s.bots[0].unreadCount, 2); XCTAssertEqual(s.bots[0].readSeq, 4); XCTAssertEqual(s.bots[0].initials, "小")
        XCTAssertEqual(s.bots[0].topicCount, 3); XCTAssertEqual(s.bots[0].topicUnreadCount, 1)
        XCTAssertEqual(s.bots[0].lastMessageAt, Date(timeIntervalSince1970: 1_760_000_000))
        XCTAssertEqual(s.approvals[0].title, "执行终端命令"); XCTAssertEqual(s.approvals[0].argumentHash.count, 64)
        XCTAssertTrue(s.approvals[0].argumentsText.contains("\"command\""))
        XCTAssertEqual(s.tasks[0].phrase, "正在检索记忆")
        XCTAssertTrue(s.tasks[0].isUnfinished); XCTAssertFalse(s.tasks[1].isUnfinished)
        XCTAssertEqual(s.unfinishedTask(botID: "b1")?.id, "t1")
        XCTAssertEqual(s.routines[0].enabled, true)
        XCTAssertEqual(s.onlineDevices, ["d1"])
        XCTAssertNil(s.activityItems)
    }

    func testMemoryFeedAndDetailAllowNewWireValues() throws {
        let fields = """
        "id":"document:1","project":"p","title":"标题","conclusion":"","open":"","updatedAt":1,
        "saved":true,"scope":"future","assistants":[],"can":["fix","future"]
        """
        let feed = try decode(MemoryFeed.self, """
        {"enabled":true,"revision":"r","items":[{\(fields)}],
         "projects":[
           {"key":"p","kind":"future","name":"项目","cover":"future","count":1},
           {"key":"p2","kind":"project","name":"合并目标","cover":"tech","count":3,"merged":[{"key":"old","name":"旧项目"}]}
         ]}
        """)
        XCTAssertEqual(feed.projects.first?.cover, .notes)
        XCTAssertNil(feed.projects.first?.merged)
        XCTAssertEqual(feed.projects.last?.merged, [MemoryProject.MergedSource(key: "old", name: "旧项目")])
        XCTAssertEqual(feed.projects.last?.merged?.first?.id, "old")
        XCTAssertNil(MemoryProject(key: "日常", kind: "daily", name: "日常", cover: .notes, count: 0).merged)
        XCTAssertEqual(feed.items.first?.scope, .restricted)
        XCTAssertEqual(feed.items.first?.can, ["fix", "future"])
        let detail = try decode(MemoryDetail.self, """
        {\(fields),"sections":[],"blocks":[{"id":"b","kind":"future","text":"body","sourceIds":[]}],
         "origins":[{"title":"讨论","at":1,"sessionKey":"s"}],
         "page":{"bookId":"b","chapterId":"c","documentId":"1"}}
        """)
        XCTAssertEqual(detail.entry.id, feed.items.first?.id)
        XCTAssertEqual(detail.blocks.first?.kind, .paragraph)
        XCTAssertEqual(detail.origins.first?.sessionKey, "s")
        XCTAssertEqual(detail.page?.documentId, "1")
        XCTAssertNil(detail.editableText)
        let fullDetail = try decode(MemoryDetail.self, """
        {\(fields),"sections":[],"blocks":[],"origins":[],"editableText":"完整原文内容"}
        """)
        XCTAssertEqual(fullDetail.editableText, "完整原文内容")
        XCTAssertEqual(try decode(MemoryLibrary.Origin.self, #""future""#), .conversation)
        let hit = try decode(LibrarySearchHit.self, #"{"memoryId":"document:1","title":"标题","snippet":"摘要"}"#)
        XCTAssertEqual(hit.memoryId, detail.entry.id)
    }

    func testLibraryReminderShortcutAndMinimalTogglePayload() throws {
        let legacy = try decode(MemoryShelf.self, #"{"enabled":true,"composeEnabled":false,"revision":"r","pendingCount":0,"books":[]}"#)
        XCTAssertNil(legacy.remindersAvailable)
        let current = try decode(MemoryShelf.self, #"{"enabled":false,"composeEnabled":false,"revision":"r","pendingCount":0,"books":[],"remindersAvailable":true}"#)
        XCTAssertEqual(current.remindersAvailable, true)
        let toggle = KnowledgeReminderOptions(version: 4, enabled: true, botId: "b", hour: 10, timeZone: "Asia/Shanghai", days: 7)
        let data = try JSONEncoder().encode(toggle)
        let payload = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(Set(payload.keys), ["version", "enabled", "botId", "hour", "timeZone", "days"])
    }

    func testMobileBotReportsKeepOptInAndUseOnlyNotificationFields() throws {
        let prior = Bot(row: ["id": "b", "unread_count": 0])
        let old = try decode(Bot.self, #"{"id":"b","name":"raw name","unread_count":1,"last_message":"raw reply"}"#)
        XCTAssertEqual(old.notificationTitle, "助手")
        XCTAssertEqual(old.mobileReply(after: prior)?.title, "助手")
        XCTAssertEqual(old.mobileReply(after: prior)?.body, "发来新消息")
        XCTAssertEqual(old.mobileReply(after: prior)?.kind, .reply)
        let bot = try decode(Bot.self, """
        {"id":"b","name":"raw name","unread_count":2,"notification_title":"安全名称","notification_seq":5,
         "notification_preview":"任务暂时受阻","notification_urgent":true}
        """)
        let report = try XCTUnwrap(bot.mobileReply(after: old))
        XCTAssertEqual(bot.notificationTitle, "安全名称")
        XCTAssertEqual(report.title, "安全名称")
        XCTAssertEqual(report.body, "任务暂时受阻")
        XCTAssertTrue(report.kind.requiresReplyOptIn)
        XCTAssertFalse(report.kind.passive)
        XCTAssertFalse(report.kind.silentActive)
        XCTAssertTrue(BotNotificationKind.reply.requiresReplyOptIn)
        XCTAssertFalse(BotNotificationKind.reply.passive)
        XCTAssertTrue(BotNotificationKind.reply.silentActive)
        let reminder = try decode(Bot.self, """
        {"id":"b","unread_count":1,"notification_seq":2,"notification_is_knowledge_reminder":1,
         "last_message_is_knowledge_reminder":0,"notification_preview":"有新的主动提醒"}
        """)
        XCTAssertEqual(reminder.mobileReply(after: prior)?.kind, .knowledgeReminder)
        XCTAssertTrue(BotNotificationKind.report.requiresReplyOptIn)
        XCTAssertFalse(BotNotificationKind.report.passive)
        XCTAssertTrue(BotNotificationKind.report.silentActive)
        XCTAssertFalse(BotNotificationKind.approval.requiresReplyOptIn)
        XCTAssertTrue(BotNotificationKind.knowledgeReminder.requiresReplyOptIn)
        XCTAssertTrue(BotNotificationKind.knowledgeReminder.passive)
        XCTAssertFalse(BotNotificationKind.knowledgeReminder.silentActive)
        XCTAssertFalse(old.lastMessageIsKnowledgeReminder)
        XCTAssertTrue(try decode(Bot.self, #"{"id":"b","last_message_is_knowledge_reminder":1}"#).lastMessageIsKnowledgeReminder)
        XCTAssertFalse(try decode(Bot.self, #"{"id":"b","last_message_is_knowledge_reminder":0}"#).lastMessageIsKnowledgeReminder)
        XCTAssertTrue(try decode(Bot.self, #"{"id":"b","last_message_is_knowledge_reminder":true}"#).lastMessageIsKnowledgeReminder)
        XCTAssertFalse(try decode(Bot.self, #"{"id":"b","last_message_is_knowledge_reminder":false}"#).lastMessageIsKnowledgeReminder)
        XCTAssertNil(bot.mobileReply(after: bot), "an unchanged eligible seq is not a new reply")

        // Normal job/routine completion report carries report title and uses silentActive delivery.
        let completion = try decode(Bot.self, """
        {"id":"b","name":"raw name","unread_count":2,"notification_title":"财务助理","notification_seq":6,
         "notification_preview":"本月 18 笔账单已核对一致","notification_urgent":false,
         "notification_report":true,"notification_report_title":"财务助理 · 月度对账"}
        """)
        let completionReply = try XCTUnwrap(completion.mobileReply(after: bot))
        XCTAssertEqual(completionReply.title, "财务助理 · 月度对账")
        XCTAssertEqual(completionReply.body, "本月 18 笔账单已核对一致")
        XCTAssertEqual(completionReply.kind, .report)
        XCTAssertTrue(completionReply.kind.silentActive)

        let zeroSeqReceipt = Bot(row: ["unread_count": 3, "notification_seq": 0, "notification_preview": .null])
        XCTAssertNil(zeroSeqReceipt.mobileReply(after: bot))
        let receipt = Bot(row: ["notification_preview": .null, "notification_urgent": true])
        XCTAssertNil(receipt.mobileReply(after: bot))
    }

    func testMobileNotificationPreferenceMigrationMuteAndIsolation() {
        let suite = "nexbot-notify-pref-test-\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }

        // 1. Fresh install / untouched upgrade defaults to ALL Bots (including future ones) + Agent main sessions ON.
        let fresh = MobileNotificationPreference.loadOrMigrate(coreID: "ws-fresh", defaults: defaults)
        XCTAssertTrue(fresh.enabled)
        XCTAssertTrue(fresh.effectiveCliEnabled)
        XCTAssertEqual(fresh.replyScope, .all)
        XCTAssertFalse(fresh.legacyCustomScope)
        XCTAssertTrue(fresh.allowsBotNotification(botID: "future-bot", kind: .reply))
        XCTAssertTrue(fresh.allowsBotNotification(botID: "future-bot", kind: .report))
        XCTAssertTrue(fresh.allowsBotNotification(botID: "future-bot", kind: .approval))
        let freshPayload = fresh.registrationPayload(currentBotIDs: ["b1", "b2"], liveActivityEnabled: true)
        XCTAssertEqual(freshPayload.notificationsEnabled, true)
        XCTAssertEqual(freshPayload.cliEnabled, true)
        XCTAssertEqual(freshPayload.replyMode, "all")
        XCTAssertEqual(freshPayload.mutedBotIDs, [])
        XCTAssertEqual(freshPayload.replyBotIDs, ["b1", "b2"])
        XCTAssertEqual(freshPayload.activityBotEnabled, true)
        XCTAssertEqual(freshPayload.activityCliEnabled, true)

        // 2. Per-bot mute/restore in all mode keeps future bots enabled and approvals active; master OFF stops approvals too.
        var mutated = fresh
        mutated.toggleBotReply("b1")
        XCTAssertFalse(mutated.allowsBotNotification(botID: "b1", kind: .reply))
        XCTAssertFalse(mutated.allowsBotNotification(botID: "b1", kind: .report))
        XCTAssertTrue(mutated.allowsBotNotification(botID: "b1", kind: .approval))
        XCTAssertTrue(mutated.allowsBotNotification(botID: "brand-new-bot", kind: .reply))
        mutated.setEnabled(false)
        XCTAssertFalse(mutated.effectiveCliEnabled)
        XCTAssertFalse(mutated.allowsBotNotification(botID: "b1", kind: .approval))
        XCTAssertFalse(mutated.allowsBotNotification(botID: "b2", kind: .reply))
        let offPayload = mutated.registrationPayload(currentBotIDs: ["b1", "b2"], liveActivityEnabled: true)
        XCTAssertEqual(offPayload.notificationsEnabled, false)
        XCTAssertEqual(offPayload.cliEnabled, false)
        XCTAssertEqual(offPayload.replyBotIDs, [])
        XCTAssertEqual(offPayload.activityBotEnabled, true)
        XCTAssertEqual(offPayload.activityCliEnabled, true)
        mutated.save(coreID: "ws-fresh", defaults: defaults)
        // Restart keeps the saved choice without resetting to defaults.
        let reloaded = MobileNotificationPreference.loadOrMigrate(coreID: "ws-fresh", defaults: defaults)
        XCTAssertEqual(reloaded, mutated)

        // 3. Explicit legacy opt-out ("0" without allowlist) stays OFF and does not bleed into another workspace.
        defaults.set("0", forKey: MobileNotificationPreference.legacyCliNotifyKey)
        let optedOut = MobileNotificationPreference.loadOrMigrate(coreID: "ws-off", defaults: defaults)
        XCTAssertFalse(optedOut.enabled)
        XCTAssertFalse(optedOut.legacyCustomScope)
        let otherAccount = MobileNotificationPreference.loadOrMigrate(coreID: "ws-other", defaults: defaults)
        XCTAssertTrue(otherAccount.enabled)
        XCTAssertEqual(otherAccount.replyScope, .all)

        // 4. Legacy allowlist is preserved without widening scope, and switchToAll moves to full mode in one tap.
        defaults.set("0", forKey: MobileNotificationPreference.legacyCliNotifyKey)
        defaults.set(["bot-a"], forKey: MobileNotificationPreference.legacyReplyKeyPrefix + "ws-custom")
        var custom = MobileNotificationPreference.loadOrMigrate(coreID: "ws-custom", defaults: defaults)
        XCTAssertTrue(custom.enabled)
        XCTAssertTrue(custom.legacyCustomScope)
        XCTAssertFalse(custom.effectiveCliEnabled)
        XCTAssertFalse(custom.allowsActivityCli)
        XCTAssertTrue(custom.allowsBotNotification(botID: "bot-a", kind: .reply))
        XCTAssertFalse(custom.allowsBotNotification(botID: "bot-b", kind: .reply))
        let customPayload = custom.registrationPayload(currentBotIDs: ["bot-a", "bot-b"], liveActivityEnabled: true)
        XCTAssertEqual(customPayload.replyMode, "selected")
        XCTAssertEqual(customPayload.replyBotIDs, ["bot-a"])
        XCTAssertEqual(customPayload.activityCliEnabled, false)

        custom.switchToAll()
        XCTAssertTrue(custom.enabled)
        XCTAssertFalse(custom.legacyCustomScope)
        XCTAssertTrue(custom.effectiveCliEnabled)
        XCTAssertTrue(custom.allowsActivityCli)
        XCTAssertTrue(custom.allowsBotNotification(botID: "bot-b", kind: .reply))
    }

    func testMobilePushSyncStateConvergesABAAndCoalescesDuplicates() throws {
        var state = MobilePushSyncState<String>()

        // 1. A succeeds -> B starts -> user switches back to A while B is in flight -> final write converges to A.
        let jobA1 = try XCTUnwrap(state.enqueue("A"))
        XCTAssertEqual(jobA1.target, "A")
        let doneA1 = state.complete(jobA1, registered: true)
        XCTAssertTrue(doneA1.accepted)
        XCTAssertNil(doneA1.next)
        XCTAssertEqual(state.acknowledged, "A")
        XCTAssertNil(state.enqueue("A"), "already acknowledged target is a no-op")

        let jobB = try XCTUnwrap(state.enqueue("B"))
        XCTAssertEqual(jobB.target, "B")
        XCTAssertNil(state.enqueue("A"), "queues A behind in-flight B rather than skipping because lastUploaded == A")
        let doneB = state.complete(jobB, registered: true)
        XCTAssertTrue(doneB.accepted)
        let jobA2 = try XCTUnwrap(doneB.next)
        XCTAssertEqual(jobA2.target, "A")
        let doneA2 = state.complete(jobA2, registered: true)
        XCTAssertTrue(doneA2.accepted)
        XCTAssertNil(doneA2.next)
        XCTAssertEqual(state.acknowledged, "A")

        // 2. Slow network burst collapses repeated targets into at most one follow-up for the latest desired target.
        let slowB = try XCTUnwrap(state.enqueue("B"))
        XCTAssertNil(state.enqueue("B"))
        XCTAssertNil(state.enqueue("C"))
        XCTAssertNil(state.enqueue("C"))
        XCTAssertNil(state.enqueue("D"))
        XCTAssertNil(state.enqueue("C"))
        let afterSlowB = state.complete(slowB, registered: true)
        let nextC = try XCTUnwrap(afterSlowB.next)
        XCTAssertEqual(nextC.target, "C")
        // If desired returns to C while C is in flight, no extra write is queued after C finishes.
        XCTAssertNil(state.enqueue("D"))
        XCTAssertNil(state.enqueue("C"))
        XCTAssertNil(state.complete(nextC, registered: true).next)
        XCTAssertEqual(state.acknowledged, "C")

        // 3. Failure clears acknowledged without busy-looping; a later sync retries cleanly.
        let failD = try XCTUnwrap(state.enqueue("D"))
        let failed = state.complete(failD, registered: nil)
        XCTAssertTrue(failed.accepted)
        XCTAssertNil(failed.next, "must not busy-loop on failure when target did not move")
        XCTAssertNil(state.acknowledged)
        let retryD = try XCTUnwrap(state.enqueue("D"), "next sync retries after failure")
        XCTAssertEqual(retryD.target, "D")

        // 4. If desired moved from D -> E while D failed, immediately advances to E.
        XCTAssertNil(state.enqueue("E"))
        let retryFailed = state.complete(retryD, registered: nil)
        XCTAssertTrue(retryFailed.accepted)
        let advanceE = try XCTUnwrap(retryFailed.next)
        XCTAssertEqual(advanceE.target, "E")

        // 5. Reset (logout/workspace switch) rejects stale in-flight completions and never backfills acknowledged.
        state.reset()
        let stale = state.complete(advanceE, registered: true)
        XCTAssertFalse(stale.accepted)
        XCTAssertNil(stale.next)
        XCTAssertNil(state.acknowledged)
        XCTAssertNil(state.inFlight)

        // 6. Invalidate (reboot/token rotation) rejects stale completions and forces the next target to upload.
        let fresh = try XCTUnwrap(state.enqueue("F"))
        XCTAssertTrue(state.complete(fresh, registered: true).accepted)
        XCTAssertEqual(state.acknowledged, "F")
        let pendingG = try XCTUnwrap(state.enqueue("G"))
        state.invalidate()
        XCTAssertFalse(state.complete(pendingG, registered: true).accepted)
        XCTAssertNil(state.acknowledged)
        let reuploadF = try XCTUnwrap(state.enqueue("F"))
        XCTAssertEqual(reuploadF.target, "F")
    }

    func testMobilePreferenceAuthGuardRejectsWorkspaceSwitchAndNewerMutations() {
        var guardState = MobilePreferenceAuthGuard()
        guardState.switchScope("ws-1:core-a")
        let openPrompt = guardState.recordMutation()
        XCTAssertTrue(guardState.isSameScope(openPrompt))
        XCTAssertTrue(guardState.isCurrent(openPrompt))

        // Another user action (e.g. turning master off or toggling a bot) supersedes the pending prompt.
        let newer = guardState.recordMutation()
        XCTAssertTrue(guardState.isSameScope(openPrompt))
        XCTAssertFalse(guardState.isCurrent(openPrompt))
        XCTAssertTrue(guardState.isCurrent(newer))

        // Switching workspace invalidates both scope and currency.
        guardState.switchScope("ws-2:core-b")
        XCTAssertFalse(guardState.isSameScope(openPrompt))
        XCTAssertFalse(guardState.isCurrent(openPrompt))
        XCTAssertFalse(guardState.isSameScope(newer))

        // Logging out resets scope so no prior ticket matches.
        let ws2Ticket = guardState.recordMutation()
        XCTAssertTrue(guardState.isCurrent(ws2Ticket))
        guardState.reset()
        XCTAssertFalse(guardState.isSameScope(ws2Ticket))
        XCTAssertFalse(guardState.isCurrent(ws2Ticket))
    }

    func testActivityItemsDecoding() throws {
        let json = """
        {"sync":{"cursor":1,"coreId":"c1","bootId":"b1"},
         "activityItems":[
           {"key":"bot:b1:approval:a1","phase":"needs_you","rank":10,"title":"小助手 · 机票改签","preview":"需要调用连接器，允许吗？","since":1760000000000,"source":"bot","botId":"b1"},
           {"key":"bot:b1:job:j1","phase":"working","rank":30,"title":"小助手 · 整理报销单","preview":"","since":1760000001000,"source":"bot","botId":"b1"}
         ]}
        """
        let state = try decode(WorkspaceState.self, json)
        let items = try XCTUnwrap(state.activityItems)
        XCTAssertEqual(items.count, 2)
        XCTAssertEqual(items[0].botId, "b1")
        XCTAssertEqual(items[0].phase, "needs_you")
        XCTAssertEqual(items[0].title, "小助手 · 机票改签")
        XCTAssertEqual(items[1].phase, "working")
        XCTAssertEqual(items[1].source, "bot")
    }

    func testOnboardingUsesCurrentModelAndAnyBotsMessage() throws {
        var state = try decode(WorkspaceState.self, """
        {"sync":{},"modelStatus":{"a":{"ready":false}},"modelStatusDefault":{"ready":true},
         "bots":[{"id":"a","last_message_at":0,"last_message":""},{"id":"b"}],
         "devices":[{"kind":"phone"}],"feishu":{"apps":[]}}
        """)
        XCTAssertEqual(state.pendingOnboardingSteps(forBotID: "a"), [.model, .firstMessage, .computer, .feishu])
        XCTAssertEqual(state.pendingOnboardingSteps(forBotID: "b"), [.firstMessage, .computer, .feishu])

        state.bots[1] = Bot(row: ["id": .string("b"), "last_message": .string("你好")])
        XCTAssertEqual(state.pendingOnboardingSteps(forBotID: "a"), [.model, .computer, .feishu])
    }

    func testOnboardingCountsTimestampOfflineComputerAndFeishuApp() throws {
        var state = try decode(WorkspaceState.self, """
        {"sync":{},"modelStatus":{"a":{"ready":true}},"bots":[{"id":"a"},{"id":"b","last_message_at":123}],
         "devices":[{"id":"desktop","kind":"computer"}],"onlineDevices":[]}
        """)
        XCTAssertEqual(state.pendingOnboardingSteps(forBotID: "a"), [.feishu])
        state.feishu = FeishuState(row: ["apps": .array([.object(["id": .string("app")])])])
        XCTAssertTrue(state.pendingOnboardingSteps(forBotID: "a").isEmpty)
    }

    func testFeedAndMessages() throws {
        let json = """
        {"sync":{"cursor":3,"privacyEpoch":0,"coreId":"c","bootId":"b"},"hasMore":true,
         "messages":[{"id":"m1","seq":7.0,"role":"assistant","kind":"message","content":"done","task_id":"t1","created_at":1760000000000,
           "tool_steps":[{"id":"s","tool_name":"device.read","status":"succeeded","summary":"a.txt","preview":"{}","created_at":1}],
           "a2a_direction":"sent","a2a_peer_id":"b2"},
          {"id":"m2","seq":"8","role":"user","kind":"message","content":"hi","task_id":null}],
         "streaming":[{"taskId":"t1","text":"par"}]}
        """
        let f = try decode(Feed.self, json)
        XCTAssertTrue(f.hasMore); XCTAssertEqual(f.messages.map(\.seq), [7, 8])
        XCTAssertEqual(f.messages[0].toolSteps[0].label, "读取设备文件")
        XCTAssertEqual(f.messages[0].a2aPeerID, "b2"); XCTAssertTrue(f.messages[1].isFromUser); XCTAssertNil(f.messages[1].taskID)
        XCTAssertEqual(f.streaming, [StreamingText(taskId: "t1", text: "par")])
        let list = try decode(ClientSessionList.self, #"{"sessions":[{"session_id":"s1","client_name":"Mac","created_at":1,"expires_at":2,"last_seen_at":3,"revoked_at":null}],"currentSessionId":"s1"}"#)
        XCTAssertEqual(list.sessions[0].sessionID, "s1"); XCTAssertEqual(list.sessions[0].name, "Mac")
        let jobs = try decode(Feed.self, """
        {"sync":{"cursor":3,"privacyEpoch":0,"coreId":"c","bootId":"b"},
         "messages":[{"id":"s","seq":1,"role":"system","kind":"activity","content":"已交给后台：整理","source_key":"job-start:j1","job_id":"j1","job_title":"整理"},
          {"id":"r","seq":2,"role":"assistant","kind":"request","content":"后台任务「整理」\\n已整理\\n\\n要保留吗？","source_key":"job-report:x","job_id":"j1","job_title":"整理","job_state":"question","created_at":1760000000000},
          {"id":"u","seq":3,"role":"user","kind":"message","content":"保留","source_key":"job-input:j1:c","job_id":"j1"}]}
        """)
        XCTAssertTrue(jobs.messages[0].isJobStart); XCTAssertFalse(jobs.messages[0].isJobReport)
        XCTAssertTrue(jobs.messages[1].isJobReport); XCTAssertEqual(jobs.messages[1].jobState, "question"); XCTAssertEqual(jobs.messages[1].jobReportBody, "已整理\n\n要保留吗？")
        XCTAssertFalse(jobs.messages[2].isJobReport); XCTAssertEqual(jobs.messages[2].jobID, "j1")
        XCTAssertFalse(MessageGrouping.joins(jobs.messages[1], jobs.messages[1]), "job rows never join a reply group")
        let ev = try decode(ChangeEvent.self, #"{"cursor":5,"privacyEpoch":0,"coreId":"c","bootId":"b","reset":true}"#)
        XCTAssertTrue(ev.reset); XCTAssertEqual(ev.sync.cursor, 5)
    }

    func testLabelsAndMarkdown() {
        XCTAssertEqual(ToolLabels.label(for: "memory.search"), "检索记忆")
        XCTAssertEqual(ToolLabels.label(for: "x.y"), "x.y")
        XCTAssertEqual(ToolLabels.statusText("queued"), "排队中")
        XCTAssertEqual(ToolLabels.taskPhrase(nil), "")
        XCTAssertEqual(ToolLabels.taskPhrase(AgentTask(row: ["status": .string("cancelling")])), "正在停止…")
        XCTAssertEqual(ToolLabels.taskPhrase(AgentTask(row: ["status": .string("running")])), "执行中")
        XCTAssertEqual(ToolLabels.taskPhrase(AgentTask(row: ["status": .string("queued")])), "排队中")
        let a = Markdown.attributed("**bold** [ok](https://a.com) [bad](javascript:alert(1))\nline2")
        XCTAssertEqual(a.runs.compactMap(\.link).map(\.absoluteString), ["https://a.com"])
        XCTAssertTrue(String(a.characters).contains("\nline2"))
    }

    func testJSONValue() throws {
        let v = try JSONDecoder().decode(JSONValue.self, from: Data(#"{"a":1,"b":2.5,"c":"3","d":true,"e":null,"f":[1]}"#.utf8))
        XCTAssertEqual(v["a"]?.intValue, 1); XCTAssertEqual(v["b"]?.doubleValue, 2.5); XCTAssertEqual(v["c"]?.intValue, 3)
        XCTAssertEqual(v["a"]?.stringValue, "1"); XCTAssertEqual(v["d"]?.boolValue, true); XCTAssertNil(v["e"]?.stringValue)
    }

    func testManagedDevicesAndTelemetry() throws {
        let json = """
        {"sessions":[],"currentSessionId":"s1","devices":[
          {"id":"dev-1","kind":"computer","deviceId":"dev-1","sessionId":"s1","name":"Linux Dev","platform":"linux","osLabel":"Linux · 6.8 · x64","online":true,"isCurrent":true,"isHost":false,"lastSeenAt":1760000000000,"activeSessions":2,"engines":["claude","codex"],
           "telemetry":{"sampledAt":1760000000000,"cpuPercent":42,"cpuHistory":[30,38,42],"cpuCores":16,"cpuModel":"AMD EPYC","loadAvg":[1.2,1.5,1.1],"memUsedBytes":17179869184,"memTotalBytes":34359738368,"diskUsedBytes":107374182400,"diskTotalBytes":214748364800,"diskMount":"/","uptimeSec":7200}},
          {"id":"session:s2","kind":"client","sessionId":"s2","name":"iPhone 16 Pro","platform":"mobile","online":false,"isCurrent":false,"lastSeenAt":1759990000000,"activeSessions":0,"engines":[]}
        ]}
        """
        let list = try decode(ClientSessionList.self, json)
        XCTAssertEqual(list.devices?.count, 2)
        let dev = try XCTUnwrap(list.devices?.first)
        XCTAssertTrue(dev.isComputer)
        XCTAssertEqual(dev.platform, "linux")
        XCTAssertEqual(dev.activeSessions, 2)
        XCTAssertEqual(dev.telemetry?.cpuPercent, 42)
        XCTAssertEqual(dev.telemetry?.memPercent, 50)
        XCTAssertEqual(dev.telemetry?.diskPercent, 50)
        XCTAssertEqual(dev.telemetry?.loadAvg, [1.2, 1.5, 1.1])

        let legacy = try decode(ClientSessionList.self, #"{"sessions":[{"session_id":"s1","name":"MacBook Pro","created_at":1000,"expires_at":4102444800000,"last_seen_at":4102444800000,"revoked_at":null},{"session_id":"s2","name":"iPhone","created_at":2000,"expires_at":4102444800000,"last_seen_at":1,"revoked_at":null}],"currentSessionId":"s1"}"#)
        XCTAssertNil(legacy.devices)
        let fallback = ManagedDevice.synthesize(from: legacy.sessions, currentSessionID: legacy.currentSessionId, now: Date(timeIntervalSince1970: 1_760_000_000))
        XCTAssertEqual(fallback.count, 2)
        XCTAssertTrue(fallback[0].isCurrent)
        XCTAssertTrue(fallback[0].isComputer)
        XCTAssertEqual(fallback[1].platform, "mobile")
        XCTAssertFalse(fallback[1].online)

        // Ordering stays stable by created_at even when last_seen_at flips on a later poll.
        let stableRaw = try decode(ClientSessionList.self, #"{"sessions":[{"session_id":"a","name":"Mac A","created_at":1000,"expires_at":4102444800000,"last_seen_at":1759999990000,"revoked_at":null},{"session_id":"b","name":"Mac B","created_at":2000,"expires_at":4102444800000,"last_seen_at":1760000000000,"revoked_at":null}],"currentSessionId":"other"}"#)
        let stable = ManagedDevice.synthesize(from: stableRaw.sessions, currentSessionID: stableRaw.currentSessionId, now: Date(timeIntervalSince1970: 1_760_000_000))
        XCTAssertEqual(stable.map(\.id), ["session:a", "session:b"])
    }

    func testMobilePushSyncStatePlanSyncCoversABAEntryLogicAndCooldown() throws {
        var state = MobilePushSyncState<String>()
        let t0 = Date(timeIntervalSince1970: 1_000)

        // 1. Confirm initial target A.
        guard case .start(let jobA1) = state.planSync("A", automatic: false, now: t0) else {
            return XCTFail("expected initial start for A")
        }
        XCTAssertTrue(state.complete(jobA1, registered: true, now: t0).accepted)
        XCTAssertEqual(state.acknowledged, "A")
        // Idle sync for already-acknowledged A returns .alreadyAcknowledged without starting network work.
        XCTAssertEqual(state.planSync("A", automatic: true, now: t0.addingTimeInterval(1)), .alreadyAcknowledged)

        // 2. Regression A -> B (inFlight) -> A:
        // Turning notifications OFF (B) starts upload while acknowledged is still A.
        guard case .start(let jobB) = state.planSync("B", automatic: false, now: t0.addingTimeInterval(2)) else {
            return XCTFail("expected start for B")
        }
        XCTAssertEqual(state.inFlight, "B")
        XCTAssertEqual(state.acknowledged, "A")
        // Quickly turning notifications back ON (A) while B is in flight MUST NOT early-return as
        // alreadyAcknowledged; it must coalesce in-flight and update desired back to A!
        XCTAssertEqual(state.planSync("A", automatic: false, now: t0.addingTimeInterval(3)), .coalescedInFlight)
        XCTAssertEqual(state.desired, "A")
        // An automatic sync arriving while B is in flight also keeps desired == A.
        XCTAssertEqual(state.planSync("A", automatic: true, now: t0.addingTimeInterval(3.5)), .coalescedInFlight)
        XCTAssertEqual(state.desired, "A")
        // When B lands on the server, complete() MUST immediately schedule a follow-up upload for A!
        let doneB = state.complete(jobB, registered: true, now: t0.addingTimeInterval(4))
        XCTAssertTrue(doneB.accepted)
        let jobA2 = try XCTUnwrap(doneB.next)
        XCTAssertEqual(jobA2.target, "A")
        XCTAssertEqual(state.inFlight, "A")
        let doneA2 = state.complete(jobA2, registered: true, now: t0.addingTimeInterval(5))
        XCTAssertTrue(doneA2.accepted)
        XCTAssertNil(doneA2.next)
        XCTAssertEqual(state.acknowledged, "A")
        XCTAssertEqual(state.planSync("A", automatic: false, now: t0.addingTimeInterval(6)), .alreadyAcknowledged)

        // 3. A -> B (inFlight, fails) -> A also converges to A immediately.
        guard case .start(let jobB2) = state.planSync("B", automatic: false, now: t0.addingTimeInterval(7)) else {
            return XCTFail("expected start for B2")
        }
        XCTAssertEqual(state.planSync("A", automatic: false, now: t0.addingTimeInterval(8)), .coalescedInFlight)
        let failedB2 = state.complete(jobB2, registered: nil, now: t0.addingTimeInterval(9))
        XCTAssertTrue(failedB2.accepted)
        let jobA3 = try XCTUnwrap(failedB2.next)
        XCTAssertEqual(jobA3.target, "A")
        XCTAssertTrue(state.complete(jobA3, registered: true, now: t0.addingTimeInterval(10)).accepted)
        XCTAssertEqual(state.acknowledged, "A")

        // 4. Failure triggers automatic cooldown without busy-looping; manual sync or cooldown expiry retries.
        guard case .start(let jobC1) = state.planSync("C", automatic: false, now: t0.addingTimeInterval(11)) else {
            return XCTFail("expected start for C")
        }
        let failedC = state.complete(jobC1, registered: nil, now: t0.addingTimeInterval(12))
        XCTAssertTrue(failedC.accepted)
        XCTAssertNil(failedC.next)
        XCTAssertEqual(state.planSync("C", automatic: true, now: t0.addingTimeInterval(17), failureCooldown: 10), .deferredByCooldown)
        guard case .start(let jobC2) = state.planSync("C", automatic: true, now: t0.addingTimeInterval(22), failureCooldown: 10) else {
            return XCTFail("expected start after cooldown")
        }
        XCTAssertTrue(state.complete(jobC2, registered: true, now: t0.addingTimeInterval(23)).accepted)

        // 5. Healthy ack is NOT invalidated before maxAge, IS invalidated once stale.
        XCTAssertFalse(state.invalidateAcknowledgedIfStale(now: t0.addingTimeInterval(50), maxAge: 60))
        XCTAssertEqual(state.acknowledged, "C")
        XCTAssertTrue(state.invalidateAcknowledgedIfStale(now: t0.addingTimeInterval(83), maxAge: 60))
        XCTAssertNil(state.acknowledged)

        // 6. Server mismatch invalidates acknowledged with cooldown so a broken server cannot loop.
        let job3 = try XCTUnwrap(state.enqueue("C"))
        XCTAssertTrue(state.complete(job3, registered: true, now: t0.addingTimeInterval(84)).accepted)
        XCTAssertTrue(state.invalidateAcknowledgedForServerMismatch(now: t0.addingTimeInterval(85), cooldown: 15))
        XCTAssertNil(state.acknowledged)
        let job4 = try XCTUnwrap(state.enqueue("C"))
        XCTAssertTrue(state.complete(job4, registered: true, now: t0.addingTimeInterval(86)).accepted)
        XCTAssertFalse(state.invalidateAcknowledgedForServerMismatch(now: t0.addingTimeInterval(90), cooldown: 15))
        XCTAssertTrue(state.invalidateAcknowledgedForServerMismatch(now: t0.addingTimeInterval(100), cooldown: 15))
    }

    func testMobilePushActiveServerRegistrationPreventsDoubleFallbackOnTransientUploadFailure() {
        // Server already holds a valid alert registration; syncing liveToken transiently fails
        // (registrationConfirmed becomes false) -> must still suppress local fallback to avoid double delivery.
        XCTAssertTrue(MobilePushReadiness.hasActiveServerRegistration(
            enabled: true, authorized: true, serverRejectedDisabled: false, deviceTokenFailed: false,
            registrationConfirmed: false, serverRegistered: true, lastConfirmedAlertsEnabled: true
        ))
        // Fresh app launch where Core /api/state already reports apnsRegistered=true before local confirmation.
        XCTAssertTrue(MobilePushReadiness.hasActiveServerRegistration(
            enabled: true, authorized: true, serverRejectedDisabled: false, deviceTokenFailed: false,
            registrationConfirmed: false, serverRegistered: true, lastConfirmedAlertsEnabled: nil
        ))
        // First-ever registration failed (serverRegistered is false or nil) -> allow local fallback.
        XCTAssertFalse(MobilePushReadiness.hasActiveServerRegistration(
            enabled: true, authorized: true, serverRejectedDisabled: false, deviceTokenFailed: false,
            registrationConfirmed: false, serverRegistered: false, lastConfirmedAlertsEnabled: nil
        ))
        XCTAssertFalse(MobilePushReadiness.hasActiveServerRegistration(
            enabled: true, authorized: true, serverRejectedDisabled: false, deviceTokenFailed: false,
            registrationConfirmed: false, serverRegistered: nil, lastConfirmedAlertsEnabled: nil
        ))
        // Previous confirmed registration had alerts disabled on Core; turning alerts ON failed -> local fallback allowed.
        XCTAssertFalse(MobilePushReadiness.hasActiveServerRegistration(
            enabled: true, authorized: true, serverRejectedDisabled: false, deviceTokenFailed: false,
            registrationConfirmed: false, serverRegistered: true, lastConfirmedAlertsEnabled: false
        ))
        // Server disabled APNs or device token failed -> local fallback allowed.
        XCTAssertFalse(MobilePushReadiness.hasActiveServerRegistration(
            enabled: true, authorized: true, serverRejectedDisabled: true, deviceTokenFailed: false,
            registrationConfirmed: false, serverRegistered: true, lastConfirmedAlertsEnabled: true
        ))
        XCTAssertFalse(MobilePushReadiness.hasActiveServerRegistration(
            enabled: true, authorized: true, serverRejectedDisabled: false, deviceTokenFailed: true,
            registrationConfirmed: false, serverRegistered: true, lastConfirmedAlertsEnabled: true
        ))
    }

    func testMobilePushReadinessNeverReportsUnconfirmedOrUnavailableAsReady() {
        let base = MobilePushReadiness.Input(
            masterEnabled: true,
            system: .init(authorization: .authorized, lockScreen: .enabled, alert: .enabled, notificationCenter: .enabled),
            hasWorkspaceState: true,
            isConnected: true,
            serverApnsTopic: "cn.nexorai.nexbot.ios",
            appBundleID: "cn.nexorai.nexbot.ios",
            hasValidApnsEnvironment: true,
            serverRejectedDisabled: false,
            deviceTokenFailed: false,
            uploadFailed: false,
            hasDeviceToken: true,
            isSyncing: false,
            registrationConfirmed: true,
            serverRegistered: true,
            serverDeliveryIssue: false
        )
        XCTAssertEqual(MobilePushReadiness.resolve(base), .ready)
        XCTAssertNil(MobilePushReadiness.resolve(base).statusText)

        var off = base; off.masterEnabled = false
        XCTAssertEqual(MobilePushReadiness.resolve(off), .disabled)

        var denied = base; denied.system.authorization = .denied
        XCTAssertEqual(MobilePushReadiness.resolve(denied), .permissionDenied)
        XCTAssertEqual(MobilePushReadiness.resolve(denied).action, .openSettings)

        var notDetermined = base; notDetermined.system.authorization = .notDetermined
        XCTAssertEqual(MobilePushReadiness.resolve(notDetermined), .permissionNotDetermined)
        XCTAssertEqual(MobilePushReadiness.resolve(notDetermined).action, .requestPermission)

        var noServer = base; noServer.serverApnsTopic = nil
        XCTAssertEqual(MobilePushReadiness.resolve(noServer), .serverUnconfigured)
        XCTAssertTrue(MobilePushReadiness.resolve(noServer).isWarning)

        var mismatch = base; mismatch.serverApnsTopic = "other.bundle"
        XCTAssertEqual(MobilePushReadiness.resolve(mismatch), .bundleMismatch)

        var noEnv = base; noEnv.hasValidApnsEnvironment = false
        XCTAssertEqual(MobilePushReadiness.resolve(noEnv), .environmentMissing)

        var tokenFailed = base; tokenFailed.deviceTokenFailed = true
        XCTAssertEqual(MobilePushReadiness.resolve(tokenFailed), .deviceTokenFailed)
        XCTAssertEqual(MobilePushReadiness.resolve(tokenFailed).action, .retry)

        var uploadFailed = base; uploadFailed.uploadFailed = true
        XCTAssertEqual(MobilePushReadiness.resolve(uploadFailed), .uploadFailed)
        XCTAssertEqual(MobilePushReadiness.resolve(uploadFailed).action, .retry)

        var unconfirmed = base; unconfirmed.registrationConfirmed = false
        XCTAssertEqual(MobilePushReadiness.resolve(unconfirmed), .confirming)
        XCTAssertNotNil(MobilePushReadiness.resolve(unconfirmed).statusText)

        var serverMissing = base; serverMissing.serverRegistered = false
        XCTAssertEqual(MobilePushReadiness.resolve(serverMissing), .confirming)

        var ncOffOnly = base; ncOffOnly.system.notificationCenter = .disabled
        XCTAssertEqual(MobilePushReadiness.resolve(ncOffOnly), .notificationCenterDisabled)
        XCTAssertTrue(MobilePushReadiness.resolve(ncOffOnly).isWarning)
        XCTAssertEqual(MobilePushReadiness.resolve(ncOffOnly).action, .openSettings)
        XCTAssertEqual(MobilePushReadiness.resolve(ncOffOnly).statusText?.contains("通知中心"), true)

        var lockAndNcOffBannerOn = base
        lockAndNcOffBannerOn.system = .init(authorization: .authorized, lockScreen: .disabled, alert: .enabled, notificationCenter: .disabled)
        XCTAssertEqual(MobilePushReadiness.resolve(lockAndNcOffBannerOn), .lockScreenAndNotificationCenterDisabled)
        XCTAssertTrue(MobilePushReadiness.resolve(lockAndNcOffBannerOn).isWarning)
        XCTAssertEqual(MobilePushReadiness.resolve(lockAndNcOffBannerOn).action, .openSettings)
        XCTAssertEqual(MobilePushReadiness.resolve(lockAndNcOffBannerOn).statusText?.contains("锁屏"), true)
        XCTAssertEqual(MobilePushReadiness.resolve(lockAndNcOffBannerOn).statusText?.contains("通知中心"), true)

        var lockOff = base; lockOff.system.lockScreen = .disabled
        XCTAssertEqual(MobilePushReadiness.resolve(lockOff), .lockScreenDisabled)
        XCTAssertEqual(MobilePushReadiness.resolve(lockOff).action, .openSettings)

        var allDisplaysOff = base
        allDisplaysOff.system = .init(authorization: .authorized, lockScreen: .disabled, alert: .disabled, notificationCenter: .disabled)
        XCTAssertEqual(MobilePushReadiness.resolve(allDisplaysOff), .alertsDisabled)
        XCTAssertEqual(MobilePushReadiness.resolve(allDisplaysOff).action, .openSettings)

        var deliveryIssue = base; deliveryIssue.serverDeliveryIssue = true
        XCTAssertEqual(MobilePushReadiness.resolve(deliveryIssue), .deliveryIssue)
        XCTAssertEqual(MobilePushReadiness.resolve(deliveryIssue).action, .retry)

        var disconnected = base; disconnected.isConnected = false
        XCTAssertEqual(MobilePushReadiness.resolve(disconnected), .disconnected)
    }

    func testMobileForegroundNotificationPolicyRespectsIsolationVisibilitySilenceAndMute() {
        let allOn = MobileNotificationPreference(enabled: true, cliEnabled: true, replyScope: .all, mutedBotIDs: ["muted-bot"])
        let masterOff = MobileNotificationPreference(enabled: false, cliEnabled: true, replyScope: .all)

        // Account / session isolation fails closed.
        XCTAssertEqual(
            MobileForegroundNotificationPolicy.decide(
                activeSessionID: "sess-a", payloadSessionID: "sess-b",
                cliSessionKey: "d:claude:s1", botID: nil, botKind: nil, hasSound: false,
                isViewingCliSession: { _ in false }, activeBotID: nil, preference: allOn
            ),
            .suppress
        )
        XCTAssertEqual(
            MobileForegroundNotificationPolicy.decide(
                activeSessionID: nil, payloadSessionID: "sess-a",
                cliSessionKey: "d:claude:s1", botID: nil, botKind: nil, hasSound: false,
                isViewingCliSession: { _ in false }, activeBotID: nil, preference: allOn
            ),
            .suppress
        )

        // Foreground on Agent list / Bot tab / another CLI session shows silent active completion (.banner + .list, no sound).
        XCTAssertEqual(
            MobileForegroundNotificationPolicy.decide(
                activeSessionID: "sess-a", payloadSessionID: "sess-a",
                cliSessionKey: "d:claude:s1", botID: nil, botKind: nil,
                interruptionLevel: .active, hasSound: false,
                isViewingCliSession: { $0 == "d:claude:other" }, activeBotID: "bot-1", preference: allOn
            ),
            .present(banner: true, list: true, sound: false)
        )
        // Timely Agent error / approval with sound surfaces with banner + list + sound.
        XCTAssertEqual(
            MobileForegroundNotificationPolicy.decide(
                activeSessionID: "sess-a", payloadSessionID: "sess-a",
                cliSessionKey: "d:claude:s1", botID: nil, botKind: nil,
                interruptionLevel: .active, hasSound: true,
                isViewingCliSession: { _ in false }, activeBotID: nil, preference: allOn
            ),
            .present(banner: true, list: true, sound: true)
        )
        // A second approval in cooldown still shows a silent banner.
        XCTAssertEqual(
            MobileForegroundNotificationPolicy.decide(
                activeSessionID: "sess-a", payloadSessionID: "sess-a",
                cliSessionKey: "d:claude:s1", botID: nil, botKind: nil,
                interruptionLevel: .active, hasSound: false,
                isViewingCliSession: { _ in false }, activeBotID: nil, preference: allOn
            ),
            .present(banner: true, list: true, sound: false)
        )
        // Viewing the exact same CLI session suppresses the notification.
        XCTAssertEqual(
            MobileForegroundNotificationPolicy.decide(
                activeSessionID: "sess-a", payloadSessionID: "sess-a",
                cliSessionKey: "d:claude:s1", botID: nil, botKind: nil,
                interruptionLevel: .active, hasSound: true,
                isViewingCliSession: { $0 == "d:claude:s1" }, activeBotID: nil, preference: allOn
            ),
            .suppress
        )
        // Ordinary replies show a silent banner outside the active chat.
        XCTAssertEqual(
            MobileForegroundNotificationPolicy.decide(
                activeSessionID: "sess-a", payloadSessionID: "sess-a",
                cliSessionKey: nil, botID: "bot-1", botKind: "reply",
                interruptionLevel: .active, hasSound: false,
                isViewingCliSession: { _ in false }, activeBotID: "bot-1", preference: allOn
            ),
            .suppress
        )
        XCTAssertEqual(
            MobileForegroundNotificationPolicy.decide(
                activeSessionID: "sess-a", payloadSessionID: "sess-a",
                cliSessionKey: nil, botID: "bot-1", botKind: "reply",
                interruptionLevel: .active, hasSound: false,
                isViewingCliSession: { _ in false }, activeBotID: nil, preference: allOn
            ),
            .present(banner: true, list: true, sound: false)
        )
        // Bot task completion report (.active, no sound) shows silent banner + list when not viewing that Bot.
        XCTAssertEqual(
            MobileForegroundNotificationPolicy.decide(
                activeSessionID: "sess-a", payloadSessionID: "sess-a",
                cliSessionKey: nil, botID: "bot-1", botKind: "report",
                interruptionLevel: .active, hasSound: false,
                isViewingCliSession: { _ in false }, activeBotID: nil, preference: allOn
            ),
            .present(banner: true, list: true, sound: false)
        )
        // Muted Bot reply suppressed, while approval still surfaces with banner + list + sound.
        XCTAssertEqual(
            MobileForegroundNotificationPolicy.decide(
                activeSessionID: "sess-a", payloadSessionID: "sess-a",
                cliSessionKey: nil, botID: "muted-bot", botKind: "reply",
                interruptionLevel: .active, hasSound: false,
                isViewingCliSession: { _ in false }, activeBotID: nil, preference: allOn
            ),
            .suppress
        )
        XCTAssertEqual(
            MobileForegroundNotificationPolicy.decide(
                activeSessionID: "sess-a", payloadSessionID: "sess-a",
                cliSessionKey: nil, botID: "muted-bot", botKind: "approval",
                interruptionLevel: .active, hasSound: true,
                isViewingCliSession: { _ in false }, activeBotID: "muted-bot", preference: allOn
            ),
            .present(banner: true, list: true, sound: true)
        )
        // Master switch OFF silences CLI completions and Bot approvals alike.
        XCTAssertEqual(
            MobileForegroundNotificationPolicy.decide(
                activeSessionID: "sess-a", payloadSessionID: "sess-a",
                cliSessionKey: "d:claude:s1", botID: nil, botKind: nil, hasSound: false,
                isViewingCliSession: { _ in false }, activeBotID: nil, preference: masterOff
            ),
            .suppress
        )
        XCTAssertEqual(
            MobileForegroundNotificationPolicy.decide(
                activeSessionID: "sess-a", payloadSessionID: "sess-a",
                cliSessionKey: nil, botID: "bot-1", botKind: "approval", hasSound: true,
                isViewingCliSession: { _ in false }, activeBotID: nil, preference: masterOff
            ),
            .suppress
        )
    }

    func testWorkspaceStateDecodesOptionalApnsStatusFlags() throws {
        let withStatus = try decode(WorkspaceState.self, #"{"sync":{"coreId":"c1","bootId":"b1","revision":1},"apnsTopic":"cn.nexorai.nexbot.ios","apnsRegistered":true,"apnsDeliveryIssue":true}"#)
        XCTAssertEqual(withStatus.apnsTopic, "cn.nexorai.nexbot.ios")
        XCTAssertEqual(withStatus.apnsRegistered, true)
        XCTAssertEqual(withStatus.apnsDeliveryIssue, true)

        let legacy = try decode(WorkspaceState.self, #"{"sync":{"coreId":"c1","bootId":"b1","revision":1},"apnsTopic":"cn.nexorai.nexbot.ios"}"#)
        XCTAssertEqual(legacy.apnsTopic, "cn.nexorai.nexbot.ios")
        XCTAssertNil(legacy.apnsRegistered)
        XCTAssertNil(legacy.apnsDeliveryIssue)
    }
}

final class MarkdownBlockTests: XCTestCase {
    func testBlocks() {
        let source = "可以。我们先整理。\n\n- 确认要完成的事项\n- 用连接器获取所需信息\n  - 子项\n1. 第一步\n2) 第二步\n\n## 小结\n> 引用一\n> 引用二\n---\n```swift\nlet a = 1\n```\n第一行\n第二行"
        XCTAssertEqual(Markdown.blocks(source), [
            .paragraph("可以。我们先整理。"),
            .bullet(level: 0, text: "确认要完成的事项"), .bullet(level: 0, text: "用连接器获取所需信息"), .bullet(level: 1, text: "子项"),
            .ordered(level: 0, number: 1, text: "第一步"), .ordered(level: 0, number: 2, text: "第二步"),
            .heading(level: 2, text: "小结"), .quote("引用一\n引用二"), .rule,
            .code(language: "swift", text: "let a = 1"),
            .paragraph("第一行\n第二行"),
        ])
    }

    func testUnterminatedFenceWhileStreaming() {
        XCTAssertEqual(Markdown.blocks("看这里：\n```\nls -la"), [.paragraph("看这里："), .code(language: "", text: "ls -la")])
    }
}
