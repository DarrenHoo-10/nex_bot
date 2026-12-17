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
                            "title": "反馈群讨论",
                            "audience": "public",
                            "last_activity_at": 2000,
                            "message_count": 3,
                            "unread_count": 2,
                            "sourceContext": ["channel": "feishu", "chatType": "group", "chatName": "反馈群"],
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
        XCTAssertEqual(conv.topics[0].sourceLabel, "飞书 · 反馈群")
        XCTAssertEqual(conv.topics[0].contextSubtitle, "回复到飞书话题 · 反馈群")
        XCTAssertEqual(conv.timelineItems.map(\.id), ["msg:m1", "topic:feishu-topic-1", "msg:m2"])
        XCTAssertEqual(conv.unreadTopicAnchorID, "feishu-topic-1")
        XCTAssertNil(conv.unreadAnchorID)
        store.stop()
    }
}
