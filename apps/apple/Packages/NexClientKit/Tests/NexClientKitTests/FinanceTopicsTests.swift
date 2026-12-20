import XCTest
@testable import NexClientKit

final class FinanceTopicsTests:XCTestCase {
    func testTopicIdentityAudienceAndPreview() throws {
        let topic=try JSONDecoder().decode(FinanceTopic.self,from:Data(#"{"conversationId":"topic-a","title":"收盘","audience":"public","unread_count":2,"message_count":4,"sourceContext":{"channel":"feishu","chatType":"group","chatId":"group-a"},"messages":[{"id":"m1","seq":1,"role":"assistant","content":"公开复盘"}],"activeTask":{"id":"task-a","status":"running"}}"#.utf8))
        XCTAssertEqual(topic.id,"topic-a");XCTAssertEqual(topic.unread,2);XCTAssertEqual(topic.messages.first?.content,"公开复盘")
        XCTAssertEqual(topic.destinationLabel,"飞书 · group-a");XCTAssertEqual(topic.activeTask?.string("id"),"task-a")
    }
    func testInlineFeishuGroupSubtitle() {
        var source: Row = ["channel": .string("feishu"), "chatType": .string("group"), "inline": .bool(true)]
        func subtitle() -> String {
            FinanceTopic(row: ["audience": .string("public"), "sourceContext": .object(source)]).contextSubtitle
        }
        XCTAssertEqual(subtitle(), "回复到飞书群")
        source["chatName"] = .string("反馈群")
        XCTAssertEqual(subtitle(), "回复到飞书群 · 反馈群")
        source["inline"] = nil
        XCTAssertEqual(subtitle(), "回复到飞书话题 · 反馈群")
    }
    func testStableFirstSendAndQueuedReplyContracts() async throws {
        let core=StubCore()
        core.handle {request in
            if request.path == "/api/agents/input" || request.path == "/api/agents/edit" {return .json(["conversationId":"topic-a","messageId":"input-a","taskId":NSNull(),"queued":true],status:202)}
            return .json(["ok":true])
        }
        let client=core.client(),input=TopicInput(botID:"finance",text:"研究",conversationID:nil,clientID:"stable-input")
        let first=try await client.sendTopic(input),replay=try await client.sendTopic(input)
        XCTAssertEqual(first.conversationId,replay.conversationId);XCTAssertTrue(first.queued == true);XCTAssertNil(first.taskId)
        let requests=core.recorded("/api/agents/input")
        XCTAssertEqual(requests.map{$0.json["clientId"] as? String},["stable-input","stable-input"])
        XCTAssertEqual(requests[0].json["newConversation"] as? Bool,true);XCTAssertNil(requests[0].json["conversationId"])
        _ = try await client.sendTopic(TopicInput(botID:"finance",text:"追问",conversationID:"topic-a",clientID:"follow"))
        XCTAssertEqual(core.recorded("/api/agents/input").last?.json["conversationId"] as? String,"topic-a")
        _ = try await client.sendTopic(TopicInput(botID:"finance",text:"修订",conversationID:"topic-a",clientID:"edit",editingMessageID:"input-a"))
        XCTAssertEqual(core.recorded("/api/agents/edit").last?.json["messageId"] as? String,"input-a")
        try await client.cancelTopic(botID:"finance",conversationID:"topic-a")
        try await client.readTopic(botID:"finance",conversationID:"topic-a",seq:9)
        XCTAssertEqual(core.recorded("/api/agents/cancel").last?.json["conversationId"] as? String,"topic-a")
        XCTAssertEqual(core.recorded("/api/agents/read").last?.json["seq"] as? Int,9)
    }
    @MainActor func testWorkspaceLoadsChatModeWithoutChangingTheSelectedAssistant() async throws {
        let core = StubCore()
        core.handle { request in
            if request.path == "/api/agents/messages" { return .json(feedJSON([])) }
            if request.path == "/api/agents/topics" { return .json(["topics": []]) }
            var snapshot = stateJSON()
            snapshot["bots"] = [
                ["id": "first", "name": "金融助手", "topic_count": 2],
                ["id": "stock", "name": "研究", "chat_mode": "topics"],
            ]
            return .json(snapshot)
        }
        let store = WorkspaceStore(client: core.client())
        store.select("first")
        await store.refresh()
        XCTAssertEqual(store.financeBotID, "stock")
        XCTAssertEqual(store.selectedBotID, "first")
        XCTAssertEqual(store.bot("first")?.startsNewTopic, false)
        XCTAssertEqual(store.feishuReceiverID(selection: ""), "")
        XCTAssertEqual(store.feishuReceiverID(selection: "first"), "first")
        XCTAssertEqual(store.feishuReceiverID(selection: "deleted"), "")
        XCTAssertTrue(core.recorded("/api/agents/finance").isEmpty)
        store.stop()
    }

    @MainActor func testHasTopicsRecognisesTopicCountAndFeishuApps() async throws {
        let core = StubCore()
        core.handle { _ in
            .json([
                "sync": syncJSON(),
                "bots": [
                    ["id": "plain", "name": "普通助手", "unread_count": 0, "read_seq": 0, "topic_count": 0, "topic_unread_count": 0],
                    ["id": "forked", "name": "开发专家", "unread_count": 2, "read_seq": 1, "topic_count": 1, "topic_unread_count": 2],
                    ["id": "feishu-bot", "name": "飞书助手", "unread_count": 0, "read_seq": 0, "topic_count": 0, "topic_unread_count": 0],
                ],
                "feishu": [
                    "apps": [
                        ["id": "f1", "appId": "cli_1", "brand": "feishu", "status": "connected", "ownerBound": true, "botId": "feishu-bot", "botName": "飞书助手", "enabled": true, "version": 1],
                    ],
                ],
                "approvals": [], "tasks": [], "routines": [], "devices": [], "conversations": [], "onlineDevices": [], "memories": [],
            ])
        }
        let store = WorkspaceStore(client: core.client())
        await store.refresh()
        XCTAssertFalse(store.hasTopics(for: "plain"))
        XCTAssertTrue(store.hasTopics(for: "forked"))
        XCTAssertEqual(store.bot("forked")?.topicUnreadCount, 2)
        XCTAssertFalse(store.hasTopics(for: "feishu-bot"))
        store.stop()
    }

    @MainActor func testInlineTopicTimelineAndUnreadTopicAnchor() async throws {
        let core = StubCore()
        core.handle { request in
            if request.path == "/api/state" {
                return .json([
                    "sync": syncJSON(cursor: 3),
                    "bots": [
                        ["id": "feishu-bot", "name": "飞书助手", "unread_count": 2, "read_seq": 1, "topic_count": 1, "topic_unread_count": 2],
                    ],
                    "feishu": [
                        "apps": [
                            ["id": "f1", "appId": "cli_1", "brand": "feishu", "status": "connected", "ownerBound": true, "botId": "feishu-bot", "botName": "飞书助手", "enabled": true, "version": 1],
                        ],
                    ],
                    "approvals": [], "tasks": [], "routines": [], "devices": [], "conversations": [], "onlineDevices": [], "memories": [],
                ])
            }
            if request.path == "/api/agents/messages" {
                return .json([
                    "sync": syncJSON(cursor: 3),
                    "messages": [
                        ["id": "m1", "bot_id": "feishu-bot", "seq": 1, "role": "assistant", "kind": "message", "content": "主聊天旧消息", "created_at": 1000],
                        ["id": "m2", "bot_id": "feishu-bot", "seq": 2, "role": "assistant", "kind": "message", "content": "主聊天新消息", "created_at": 3000],
                    ],
                    "hasMore": false,
                    "streaming": [],
                ])
            }
            if request.path == "/api/agents/topics" {
                return .json([
                    "topics": [
                        [
                            "conversationId": "feishu-topic-1",
                            "title": "私聊排查",
                            "audience": "private",
                            "last_activity_at": 2000,
                            "message_count": 3,
                            "unread_count": 2,
                            "sourceContext": ["channel": "feishu", "chatType": "p2p"],
                            "messages": [["id": "tm1", "seq": 10, "role": "assistant", "content": "已定位并修复"]],
                        ],
                    ],
                ])
            }
            return .json(["ok": true])
        }
        let store = WorkspaceStore(client: core.client())
        store.select("feishu-bot")
        await store.refresh()
        let conv = store.conversation(for: "feishu-bot")
        XCTAssertEqual(conv.topics.count, 1)
        XCTAssertEqual(conv.topics[0].sourceLabel, "飞书私聊")
        XCTAssertEqual(conv.topics[0].contextSubtitle, "私人话题")
        XCTAssertEqual(conv.timelineItems.map(\.id), ["msg:m1", "topic:feishu-topic-1", "msg:m2"])
        XCTAssertEqual(conv.unreadTopicAnchorID, "feishu-topic-1")
        XCTAssertNil(conv.unreadAnchorID)
        store.stop()
    }

    @MainActor func testExternalGroupTopicsMoveOutOfTimelineAndGroupByChat() async throws {
        let core = StubCore()
        core.handle { request in
            if request.path == "/api/state" {
                return .json([
                    "sync": syncJSON(cursor: 3),
                    "bots": [
                        ["id": "dev-bot", "name": "开发专家", "unread_count": 0, "read_seq": 0, "topic_count": 4, "topic_unread_count": 0],
                    ],
                    "approvals": [], "tasks": [], "routines": [], "devices": [], "conversations": [], "onlineDevices": [], "memories": [],
                ])
            }
            if request.path == "/api/agents/messages" {
                return .json([
                    "sync": syncJSON(cursor: 3),
                    "messages": [],
                    "hasMore": false,
                    "streaming": [],
                ])
            }
            if request.path == "/api/agents/topics" {
                return .json([
                    "topics": [
                        [
                            "conversationId": "feishu-inline",
                            "title": "键盘收回去的bug还没修复",
                            "audience": "public",
                            "last_activity_at": 3000,
                            "message_count": 22,
                            "unread_count": 0,
                            "sourceContext": ["channel": "feishu", "chatType": "group", "chatId": "oc_feedback", "chatName": "nex_bot问题反馈群", "inline": true],
                        ],
                        [
                            "conversationId": "feishu-oncall-inline",
                            "title": "值班主群对话",
                            "audience": "public",
                            "last_activity_at": 2000,
                            "message_count": 8,
                            "unread_count": 0,
                            "sourceContext": ["channel": "feishu", "chatType": "group", "chatId": "oc_oncall", "chatName": "研发值班群", "inline": true],
                        ],
                        [
                            "conversationId": "feishu-oncall-thread",
                            "title": "告警排查",
                            "audience": "public",
                            "last_activity_at": 4000,
                            "message_count": 5,
                            "unread_count": 0,
                            "sourceContext": ["channel": "feishu", "chatType": "group", "chatId": "oc_oncall", "chatName": "研发值班群"],
                        ],
                        [
                            "conversationId": "wecom-group-a1",
                            "title": "企微订单异常",
                            "audience": "public",
                            "last_activity_at": 2600,
                            "message_count": 5,
                            "unread_count": 0,
                            "sourceContext": ["channel": "wecom", "chatType": "group", "chatId": "wr_alpha_001122"],
                        ],
                        [
                            "conversationId": "wecom-group-a2",
                            "title": "企微退款核对",
                            "audience": "public",
                            "last_activity_at": 2400,
                            "message_count": 4,
                            "unread_count": 0,
                            "sourceContext": ["channel": "wecom", "chatType": "group", "chatId": "wr_alpha_001122"],
                        ],
                        [
                            "conversationId": "wecom-group-b",
                            "title": "企微合作咨询",
                            "audience": "public",
                            "last_activity_at": 2200,
                            "message_count": 3,
                            "unread_count": 0,
                            "sourceContext": ["channel": "wecom", "chatType": "group", "chatId": "wr_beta_998877"],
                        ],
                    ],
                ])
            }
            return .json(["ok": true])
        }
        let store = WorkspaceStore(client: core.client())
        store.select("dev-bot")
        await store.refresh()
        let conv = store.conversation(for: "dev-bot")
        XCTAssertTrue(conv.timelineItems.isEmpty)
        XCTAssertTrue(conv.timelineIsEmpty)
        XCTAssertNil(conv.unreadTopicAnchorID)
        let groups = conv.externalGroups
        XCTAssertEqual(groups.map(\.name), ["研发值班群", "nex_bot问题反馈群", "企业微信群 · 001122", "企业微信群 · 998877"])
        XCTAssertEqual(groups[0].topics.map(\.id), ["feishu-oncall-inline", "feishu-oncall-thread"])
        XCTAssertEqual(groups[0].summaryText, "飞书 · 主群 + 1 个话题")
        XCTAssertEqual(groups[1].summaryText, "飞书 · 22 条消息")
        XCTAssertEqual(groups[2].summaryText, "企微 · 2 个话题")
        XCTAssertEqual(groups[3].summaryText, "企微 · 3 条消息")
        XCTAssertEqual(groups[1].topics[0].displayTitle(in: groups[1]), "nex_bot问题反馈群")
        XCTAssertEqual(groups[1].topics[0].contextBarSubtitle(in: groups[1]), "回复到飞书群")
        XCTAssertEqual(groups[0].topics[1].displayTitle(in: groups[0]), "告警排查")
        XCTAssertEqual(groups[0].topics[1].contextBarSubtitle(in: groups[0]), "回复到飞书话题 · 研发值班群")
        XCTAssertEqual(groups[2].topics[0].displayTitle(in: groups[2]), "企微订单异常")
        XCTAssertEqual(groups[2].topics[0].contextBarSubtitle(in: groups[2]), "企业微信群 · 001122")
        XCTAssertEqual(groups[3].topics[0].displayTitle(in: groups[3]), "企微合作咨询")

        // Per-topic draft, edit target & pending retry input survive switching between sibling topics and Core restarts.
        store.setTopicDraft("草稿 A", botID: "dev-bot", topicID: "feishu-oncall-thread")
        store.setEditingTopicMessageID("msg-edit-1", botID: "dev-bot", topicID: "feishu-oncall-thread")
        let pendingA = TopicInput(botID: "dev-bot", text: "草稿 A", conversationID: "feishu-oncall-thread", clientID: "retry-a", editingMessageID: "msg-edit-1")
        store.setPendingTopicInput(pendingA, botID: "dev-bot", topicID: "feishu-oncall-thread")
        store.setTopicDraft("草稿 B", botID: "dev-bot", topicID: "feishu-oncall-inline")
        XCTAssertEqual(store.topicDraft(botID: "dev-bot", topicID: "feishu-oncall-thread"), "草稿 A")
        XCTAssertEqual(store.editingTopicMessageID(botID: "dev-bot", topicID: "feishu-oncall-thread"), "msg-edit-1")
        XCTAssertEqual(store.pendingTopicInput(botID: "dev-bot", topicID: "feishu-oncall-thread")?.clientId, "retry-a")
        XCTAssertEqual(store.topicDraft(botID: "dev-bot", topicID: "feishu-oncall-inline"), "草稿 B")
        // Same durable store restart (invalidateDisk: false) must preserve drafts, edit target & idempotent retry clientId.
        store.clearContent(invalidateDisk: false)
        XCTAssertEqual(store.topicDraft(botID: "dev-bot", topicID: "feishu-oncall-thread"), "草稿 A")
        XCTAssertEqual(store.editingTopicMessageID(botID: "dev-bot", topicID: "feishu-oncall-thread"), "msg-edit-1")
        XCTAssertEqual(store.pendingTopicInput(botID: "dev-bot", topicID: "feishu-oncall-thread")?.clientId, "retry-a")
        store.cancelTopicEdit(botID: "dev-bot", topicID: "feishu-oncall-thread")
        XCTAssertEqual(store.topicDraft(botID: "dev-bot", topicID: "feishu-oncall-thread"), "")
        XCTAssertNil(store.editingTopicMessageID(botID: "dev-bot", topicID: "feishu-oncall-thread"))
        XCTAssertNil(store.pendingTopicInput(botID: "dev-bot", topicID: "feishu-oncall-thread"))
        // Durable store switch clears remaining drafts.
        store.clearContent(invalidateDisk: true)
        XCTAssertEqual(store.topicDraft(botID: "dev-bot", topicID: "feishu-oncall-inline"), "")
        store.stop()
    }

    @MainActor func testFinanceAssistantLoadsExternalGroupsAndSilencesGroupJobsTasksAndApprovals() async throws {
        let core = StubCore()
        var phase = 0
        core.handle { request in
            if request.path == "/api/state" {
                let approvals: [[String: Any]] = phase == 0 ? [] : [
                    ["id": "ap-group", "bot_id": "stock", "root_bot_id": "stock", "conversation_id": "stock-group-1", "root_conversation_id": "stock-group-1", "task_id": "t1", "tool_name": "skill.delete", "argument_hash": "h1", "arguments_json": "{}", "external_group": 1],
                    ["id": "ap-group-delegated", "bot_id": "peer", "root_bot_id": "stock", "conversation_id": "child-peer-1", "root_conversation_id": "stock-group-1", "task_id": "t-peer", "tool_name": "skill.delete", "argument_hash": "h-peer", "arguments_json": "{}", "external_group": 1],
                    ["id": "ap-priv", "bot_id": "stock", "root_bot_id": "stock", "conversation_id": "priv-1", "root_conversation_id": "priv-1", "task_id": "t2", "tool_name": "skill.delete", "argument_hash": "h2", "arguments_json": "{}", "external_group": 0],
                ]
                return .json([
                    "sync": syncJSON(cursor: phase + 1),
                    "bots": [
                        ["id": "stock", "name": "金融助手", "chat_mode": "topics", "unread_count": 0, "read_seq": 0, "topic_count": 1, "topic_unread_count": 0],
                        ["id": "peer", "name": "研发助手", "unread_count": 0, "read_seq": 0, "topic_count": 0, "topic_unread_count": 0],
                    ],
                    "jobs": [
                        ["id": "j-group", "botId": "stock", "title": "群任务", "stage": "running", "createdAt": 1000, "externalGroup": true],
                        ["id": "j-priv", "botId": "stock", "title": "私聊任务", "stage": "running", "createdAt": 2000, "externalGroup": false],
                    ],
                    "approvals": approvals,
                    "tasks": [
                        ["id": "t1", "bot_id": "stock", "conversation_id": "stock-group-1", "root_conversation_id": "stock-group-1", "origin": "owner", "status": "running", "objective": "群内运行", "computer_device_id": "dev-1", "computer_device_name": "Mac mini", "external_group": 1],
                    ],
                    "routines": [], "devices": [["id": "dev-1", "name": "Mac mini", "platform": "macos"]], "conversations": [], "onlineDevices": [], "memories": [],
                ])
            }
            if request.path == "/api/agents/topics" {
                return .json([
                    "topics": [
                        [
                            "conversationId": "stock-group-1",
                            "title": "盘面讨论",
                            "audience": "public",
                            "last_activity_at": 5000,
                            "message_count": 7,
                            "unread_count": 0,
                            "sourceContext": ["channel": "feishu", "chatType": "group", "chatId": "oc_stock", "chatName": "投研群", "inline": true],
                        ],
                    ],
                ])
            }
            return .json(["ok": true])
        }
        var notified: [(String, String)] = []
        let store = WorkspaceStore(client: core.client())
        store.onNotify = { _, body, botID, kind in notified.append((botID, "\(kind):\(body)")) }
        store.select("stock")
        await store.refresh()
        XCTAssertEqual(store.conversation(for: "stock").externalGroups.map(\.name), ["投研群"])
        XCTAssertEqual(store.state?.openJobs(botID: "stock").count, 2)
        XCTAssertEqual(store.state?.badgeOpenJobs(botID: "stock").map(\.id), ["j-priv"])
        // External-group running task and external-group job do not override contact workingPhrase or leak into main-chat computer preview.
        XCTAssertEqual(store.state?.workingPhrase(botID: "stock"), "后台任务：私聊任务")
        XCTAssertNil(store.state?.mainUnfinishedTask(botID: "stock"))
        XCTAssertNil(store.state?.activeComputerTask(botID: "stock"))
        XCTAssertEqual(store.state?.activeComputerTask(botID: "stock", conversationID: "stock-group-1")?.id, "t1")
        XCTAssertNil(store.state?.activeComputerTask(botID: "stock", conversationID: "stock-group-2"))
        XCTAssertTrue(CoreError(kind: .decoding, message: "decode").isDeliveryUncertain)

        phase = 1
        await store.refresh()
        XCTAssertEqual(notified.count, 1)
        let groupApproval = store.state?.approvals.first(where: { $0.id == "ap-group" })
        XCTAssertEqual(groupApproval?.isExternalGroup, true)
        XCTAssertEqual(groupApproval?.rootConversationID, "stock-group-1")
        XCTAssertEqual(groupApproval?.rootBotID, "stock")
        let delegatedApproval = store.state?.approvals.first(where: { $0.id == "ap-group-delegated" })
        XCTAssertEqual(delegatedApproval?.botID, "peer")
        XCTAssertEqual(delegatedApproval?.rootBotID, "stock")
        XCTAssertEqual(delegatedApproval?.rootConversationID, "stock-group-1")
        XCTAssertEqual(delegatedApproval?.isExternalGroup, true)
        XCTAssertEqual(store.state?.approvals.first(where: { $0.id == "ap-priv" })?.isExternalGroup, false)
        store.stop()
    }

    @MainActor func testCoreRestartBetweenStateAndFeedPreservesTopicDraftsAndRetryID() async throws {
        let core = StubCore()
        let lock = NSLock()
        var currentCore = coreID
        var currentBoot = "boot-2"
        var injectStateFeedBootRace = true
        var injectLoadOlderBootRace = true
        var loadOlderBootRaceTriggered = false
        core.handle { request in
            lock.lock(); defer { lock.unlock() }
            if request.path == "/api/state" {
                let boot = injectStateFeedBootRace ? "boot-1" : currentBoot
                injectStateFeedBootRace = false
                return .json(stateJSON(sync: syncJSON(cursor: 2, core: currentCore, boot: boot)))
            }
            if request.path == "/api/agents/messages" {
                let beforeValue = URLComponents(string: "https://stub.test?\(request.query)")?
                    .queryItems?
                    .first(where: { $0.name == "before" })?
                    .value
                if beforeValue == "10", injectLoadOlderBootRace {
                    injectLoadOlderBootRace = false
                    loadOlderBootRaceTriggered = true
                    currentBoot = "boot-3"
                }
                return .json([
                    "sync": syncJSON(cursor: 2, core: currentCore, boot: currentBoot),
                    "messages": [message(10)],
                    "hasMore": false,
                    "hasOlder": true,
                    "streaming": [],
                ])
            }
            return .json(["ok": true])
        }
        let store = WorkspaceStore(client: core.client())
        store.select("b1")
        store.setTopicDraft("未发草稿", botID: "b1", topicID: "topic-1")
        store.setEditingTopicMessageID("msg-q-1", botID: "b1", topicID: "topic-1")
        store.setPendingTopicInput(
            TopicInput(botID: "b1", text: "未发草稿", conversationID: "topic-1", clientID: "cid-boot-race", editingMessageID: "msg-q-1"),
            botID: "b1",
            topicID: "topic-1"
        )

        // First refresh hits boot-1 (/api/state) vs boot-2 (/api/agents/messages): same durable store must keep drafts & retry ID.
        await store.refresh()
        XCTAssertFalse(lock.withLock { loadOlderBootRaceTriggered })
        XCTAssertEqual(store.topicDraft(botID: "b1", topicID: "topic-1"), "未发草稿")
        XCTAssertEqual(store.editingTopicMessageID(botID: "b1", topicID: "topic-1"), "msg-q-1")
        XCTAssertEqual(store.pendingTopicInput(botID: "b1", topicID: "topic-1")?.clientId, "cid-boot-race")

        // Second refresh settles on boot-2 with hasOlder = true; loadOlder (before=10) hits boot-3 and must still preserve drafts & retry ID.
        await store.refresh()
        XCTAssertFalse(lock.withLock { loadOlderBootRaceTriggered })
        XCTAssertEqual(store.sync?.bootId, "boot-2")
        XCTAssertEqual(store.conversation(for: "b1").hasOlder, true)
        await store.conversation(for: "b1").loadOlder()
        XCTAssertTrue(lock.withLock { loadOlderBootRaceTriggered })
        XCTAssertEqual(store.sync?.bootId, "boot-3")
        XCTAssertEqual(store.topicDraft(botID: "b1", topicID: "topic-1"), "未发草稿")
        XCTAssertEqual(store.editingTopicMessageID(botID: "b1", topicID: "topic-1"), "msg-q-1")
        XCTAssertEqual(store.pendingTopicInput(botID: "b1", topicID: "topic-1")?.clientId, "cid-boot-race")

        // Switching to a different durable store (coreId change) clears topic drafts & pending retry state.
        lock.withLock {
            currentCore = "core-2"
            currentBoot = "boot-4"
        }
        await store.refresh()
        XCTAssertEqual(store.topicDraft(botID: "b1", topicID: "topic-1"), "")
        XCTAssertNil(store.editingTopicMessageID(botID: "b1", topicID: "topic-1"))
        XCTAssertNil(store.pendingTopicInput(botID: "b1", topicID: "topic-1"))
        store.stop()
    }
}
