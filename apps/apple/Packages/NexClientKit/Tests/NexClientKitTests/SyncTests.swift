import XCTest
@testable import NexClientKit

@MainActor
final class SyncTests: XCTestCase {
    func makeStore(_ core: StubCore) -> WorkspaceStore {
        WorkspaceStore(client: core.client(), timing: SyncTiming(debounce: 0.01, fallbackInterval: 100, backoff: Backoff(initial: 0.01, maximum: 0.01)))
    }
    /// A configurable Core with a message log per bot.
    final class Fake: @unchecked Sendable {
        let lock = NSLock()
        var sync = syncJSON(), seqs = Array(1...3), stateDelay = 0.0, feedDelay = 0.0
        var tasks: [[String: Any]] = []
        func handler(_ r: RecordedRequest) -> StubResponse {
            lock.withLock {
                switch r.path {
                case "/api/state": return .json(stateJSON(sync: sync, tasks: tasks), delay: stateDelay)
                case "/api/agents/messages":
                    let q = Dictionary(uniqueKeysWithValues: r.query.split(separator: "&").map { p -> (String, String) in let kv = p.split(separator: "="); return (String(kv[0]), String(kv[1])) })
                    if let a = q["after"].flatMap(Int.init) {
                        let page = Array(seqs.filter { $0 > a }.prefix(200))
                        return .json(feedJSON(page, sync: sync, hasMore: page.count == 200), delay: feedDelay)
                    }
                    if let b = q["before"].flatMap(Int.init) { return .json(feedJSON(Array(seqs.filter { $0 < b }.suffix(100)), sync: sync)) }
                    return .json(feedJSON(Array(seqs.suffix(100)), sync: sync))
                default: return .json(["ok": true])
                }
            }
        }
    }

    func testTaskCompletionWaitsForMatchingFeedBeforePublishing() async throws {
        let core = StubCore(), fake = Fake()
        fake.tasks = [["id": "t1", "bot_id": "b1", "origin": "owner", "status": "running"]]
        core.handle(fake.handler)
        let store = makeStore(core); store.select("b1")
        await store.refresh()
        let conv = store.conversation(for: "b1")
        XCTAssertEqual(conv.activeTask?.id, "t1")
        fake.lock.withLock {
            fake.tasks = [["id": "t1", "bot_id": "b1", "origin": "owner", "status": "succeeded"]]
            fake.seqs.append(4); fake.feedDelay = 0.3
        }
        let refresh = Task { await store.refresh() }
        for _ in 0..<100 where core.recorded("/api/state").count < 2 { try await Task.sleep(for: .milliseconds(2)) }
        try await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(conv.activeTask?.id, "t1", "Do not remove the processing row before the reply is available")
        XCTAssertEqual(conv.messages.last?.seq, 3)
        await refresh.value
        XCTAssertEqual(conv.activeTask?.status, "succeeded")
        XCTAssertEqual(conv.messages.last?.seq, 4)
    }

    func testInitialLoadAndReadReceiptOncePerSeq() async throws {
        let core = StubCore(), fake = Fake(); core.handle(fake.handler)
        let store = makeStore(core)
        store.select("b1")
        let conv = store.conversation(for: "b1")
        conv.isActive = true
        await store.refresh()
        XCTAssertEqual(conv.messages.map(\.seq), [1, 2, 3]); XCTAssertEqual(store.connection, .connected)
        await conv.markReadIfNeeded(); await conv.markReadIfNeeded()
        try await Task.sleep(for: .milliseconds(50))
        let reads = core.recorded("/api/agents/read")
        XCTAssertEqual(reads.count, 1); XCTAssertEqual(reads[0].json["seq"] as? Int, 3)
        fake.lock.withLock { fake.seqs.append(4) }
        await store.refresh()
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(conv.messages.map(\.seq), [1, 2, 3, 4])
        XCTAssertEqual(core.recorded("/api/agents/read").map { $0.json["seq"] as? Int }, [3, 4])
        XCTAssertTrue(core.recorded("/api/agents/messages").last!.query.contains("after=3"))
    }

    func testInactiveConversationDoesNotMarkRead() async throws {
        let core = StubCore(), fake = Fake(); core.handle(fake.handler)
        let store = makeStore(core); store.select("b1")
        await store.refresh(); try await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(core.recorded("/api/agents/read").count, 0)
    }

    func testHasMoreDrain() async throws {
        let core = StubCore(), fake = Fake(); fake.seqs = Array(1...450); core.handle(fake.handler)
        let store = makeStore(core); store.select("b1")
        let conv = store.conversation(for: "b1")
        await store.refresh()
        XCTAssertEqual(conv.messages.count, 100); XCTAssertEqual(conv.messages.first?.seq, 351)
        fake.lock.withLock { fake.seqs = Array(1...900) }
        await store.refresh()
        XCTAssertEqual(conv.messages.last?.seq, 900)
        XCTAssertEqual(conv.messages.count, 550, "351...900 via two after pages of 200 and 200 and 150")
        let afters = core.recorded("/api/agents/messages").map(\.query).filter { $0.contains("after=") }
        XCTAssertEqual(afters, ["bot=b1&view=window&at=1760000000450&after=450", "bot=b1&view=window&at=1760000000650&after=650", "bot=b1&view=window&at=1760000000850&after=850"])
    }

    func testLoadOlder() async throws {
        let core = StubCore(), fake = Fake(); fake.seqs = Array(1...250); core.handle(fake.handler)
        let store = makeStore(core); store.select("b1")
        let conv = store.conversation(for: "b1")
        await store.refresh()
        XCTAssertTrue(conv.hasOlder); XCTAssertEqual(conv.messages.first?.seq, 151)
        await conv.loadOlder()
        XCTAssertEqual(conv.messages.first?.seq, 51); XCTAssertEqual(conv.messages.count, 200); XCTAssertTrue(conv.hasOlder)
        await conv.loadOlder(); await conv.loadOlder()
        XCTAssertEqual(conv.messages.first?.seq, 1); XCTAssertFalse(conv.hasOlder)
        XCTAssertEqual(Set(conv.messages.map(\.seq)).count, 250)
    }

    func testResetEventClearsContent() async throws {
        let core = StubCore(), fake = Fake(); core.handle(fake.handler)
        let store = makeStore(core); store.select("b1")
        let conv = store.conversation(for: "b1"); conv.draft = "typing"
        await store.refresh()
        XCTAssertFalse(conv.messages.isEmpty)
        store.handleChange(ChangeEvent(sync: store.sync!, reset: true))
        XCTAssertTrue(conv.messages.isEmpty); XCTAssertNil(store.state); XCTAssertEqual(conv.draft, "typing")
    }

    func testCoreRestartKeepsVisibleWindowAndDraftWhileReloading() async throws {
        let core = StubCore(), fake = Fake(); fake.seqs = Array(1...150); core.handle(fake.handler)
        let store = makeStore(core); store.select("b1"); await store.refresh()
        let conv = store.conversation(for: "b1")
        await conv.loadOlder()
        conv.draft = "未发送"
        var next = try XCTUnwrap(store.sync)
        next.bootId = "boot-2"
        store.handleChange(ChangeEvent(sync: next))
        XCTAssertNotNil(store.state)
        XCTAssertEqual(conv.messages.count, 150)
        fake.lock.withLock { fake.sync = syncJSON(boot: "boot-2"); fake.seqs.append(151) }
        await store.refresh()
        XCTAssertEqual(store.sync?.bootId, "boot-2")
        XCTAssertEqual(conv.messages.map(\.seq), Array(1...151))
        XCTAssertEqual(conv.draft, "未发送")
        XCTAssertNil(store.pendingGeneration)
    }

    func testRetentionScrubsCallDetailsWithoutDiscardingTheConversation() async throws {
        let core = StubCore(), fake = Fake(); core.handle(fake.handler)
        let store = makeStore(core); store.select("b1"); await store.refresh()
        let conv = store.conversation(for: "b1")
        var row = try XCTUnwrap(conv.messages.first?.row)
        row["task_id"] = .string("old-task")
        row["stream_progress"] = .string("expired")
        conv.commit([AgentMessage(row: row)] + conv.messages.dropFirst(), sync: try XCTUnwrap(store.sync), streaming: [], hasOlder: false)
        store.todoQuickTitle = "草稿"
        store.diskCacheScope = LocalContentCache.digest("fixture-before-retention")
        let liveScope = store.agentWorkspaceScope
        var next = syncJSON(epoch: 1)
        next["callRetention"] = ["since": 0, "tasks": ["old-task"]] as [String: Any]
        let event = try JSONDecoder().decode(ChangeEvent.self, from: JSONSerialization.data(withJSONObject: next))
        store.handleChange(event)
        XCTAssertNotNil(store.state)
        XCTAssertEqual(store.todoQuickTitle, "草稿")
        XCTAssertEqual(store.agentWorkspaceScope, liveScope)
        XCTAssertNil(store.contentCacheScope)
        XCTAssertEqual(conv.messages.count, 3)
        XCTAssertEqual(conv.messages.first?.streamProgress, "")
        XCTAssertEqual(conv.refreshFrom, 1)
        fake.lock.withLock { fake.sync = next }
        await store.refresh()
        XCTAssertNil(conv.refreshFrom)
        XCTAssertEqual(conv.messages.map(\.seq), [1, 2, 3])
        XCTAssertTrue(core.recorded("/api/agents/messages").last!.query.contains("after=0"))
    }

    func testPrivacyUpdateHidesWithdrawnMessagesAndReloadsInPlace() async throws {
        let core = StubCore(), fake = Fake(); core.handle(fake.handler)
        let store = makeStore(core); store.select("b1"); await store.refresh()
        let conv = store.conversation(for: "b1"); conv.draft = "未发送"
        store.diskCacheScope = LocalContentCache.digest("fixture-before-withdrawal")
        let scope = store.agentWorkspaceScope, generation = store.workspaceGeneration
        var next = syncJSON(epoch: 2)
        next["removed"] = [["epoch": 2, "ids": ["m2"]]] as [[String: Any]]
        store.handleChange(try JSONDecoder().decode(ChangeEvent.self, from: JSONSerialization.data(withJSONObject: next)))
        XCTAssertNotNil(store.state)
        XCTAssertEqual(conv.messages.map(\.seq), [1, 3])
        XCTAssertTrue(conv.unverified)
        XCTAssertEqual(store.agentWorkspaceScope, scope); XCTAssertNil(store.contentCacheScope)
        fake.lock.withLock { fake.sync = next; fake.seqs = [1, 3] }
        await store.refresh()
        XCTAssertEqual(conv.messages.map(\.seq), [1, 3]); XCTAssertFalse(conv.unverified)
        XCTAssertEqual(conv.draft, "未发送"); XCTAssertEqual(store.workspaceGeneration, generation)
        XCTAssertTrue(core.recorded("/api/agents/messages").last!.query.contains("after=0"))
    }

    func testCoreChangeInvalidates() async throws {
        for changed in [syncJSON(core: "core-2")] {
            let core = StubCore(), fake = Fake(); core.handle(fake.handler)
            let store = makeStore(core); store.select("b1")
            let conv = store.conversation(for: "b1")
            await store.refresh()
            XCTAssertFalse(conv.messages.isEmpty)
            let event = try JSONDecoder().decode(ChangeEvent.self, from: JSONSerialization.data(withJSONObject: changed))
            store.handleChange(event)
            XCTAssertTrue(conv.messages.isEmpty, "\(changed)"); XCTAssertNil(store.state)
        }
        // A cursor-only change keeps content.
        let core = StubCore(), fake = Fake(); core.handle(fake.handler)
        let store = makeStore(core); store.select("b1"); await store.refresh()
        store.handleChange(ChangeEvent(sync: SyncIdentity(cursor: 99, privacyEpoch: 0, coreId: coreID, bootId: "boot-1")))
        XCTAssertFalse(store.conversation(for: "b1").messages.isEmpty)
    }

    func testReloadAfterEpochChangeDropsOldMessages() async throws {
        let core = StubCore(), fake = Fake(); core.handle(fake.handler)
        let store = makeStore(core); store.select("b1")
        let conv = store.conversation(for: "b1")
        await store.refresh()
        fake.lock.withLock { fake.sync = syncJSON(epoch: 1); fake.seqs = [10, 11] }
        await store.refresh()
        XCTAssertEqual(conv.messages.map(\.seq), [10, 11], "old generation messages must not be merged")
    }

    func testStaleResponseDiscarded() async throws {
        let core = StubCore(), fake = Fake(); core.handle(fake.handler)
        let store = makeStore(core); store.select("b1")
        let conv = store.conversation(for: "b1")
        fake.lock.withLock { fake.stateDelay = 0.3 }
        let slow = Task { await store.refresh() }
        try await Task.sleep(for: .milliseconds(50))
        store.handleChange(ChangeEvent(sync: SyncIdentity(coreId: coreID, bootId: "boot-1"), reset: true))  // bumps the serial
        await slow.value
        XCTAssertNil(store.state); XCTAssertTrue(conv.messages.isEmpty, "response that started before the reset is discarded")
    }

    func testNetworkFailureShowsResyncAndRecovers() async throws {
        let core = StubCore(), fake = Fake(); core.handle(fake.handler)
        let store = makeStore(core); store.select("b1")
        await store.refresh()
        core.handle { _ in StubResponse(status: 502, headers: ["Content-Type": "application/json"], body: Data(#"{"error":"bad gateway"}"#.utf8)) }
        await store.refresh()
        XCTAssertEqual(store.connection, .resyncing); XCTAssertEqual(store.notice, "正在重新同步…"); XCTAssertNotNil(store.state); XCTAssertEqual(store.conversation(for: "b1").messages.count, 3)
        core.handle(fake.handler)
        await store.refresh()
        XCTAssertEqual(store.connection, .connected); XCTAssertNil(store.notice); XCTAssertEqual(store.conversation(for: "b1").messages.count, 3)
    }

    func testUnauthorizedEndsSession() async throws {
        let core = StubCore(); core.handle { _ in .json(["error": "Unauthorized"], status: 401) }
        let store = makeStore(core)
        var ends: [SessionEnd] = []
        store.onSessionEnded = { ends.append($0) }
        store.select("b1"); await store.refresh()
        XCTAssertEqual(ends, [SessionEnd(message: WorkspaceStore.expiredMessage, deleteCredential: true)])

    }

    func testIdentityOutageReconnectsWithoutEndingSession() async {
        let core = StubCore(), fake = Fake()
        core.handle { _ in .json(["error": "身份不可用", "code": "identity_unavailable"], status: 503) }
        let store = makeStore(core)
        store.onSessionEnded = { _ in XCTFail("Identity outage ended the login") }
        await store.refresh()
        XCTAssertEqual(store.connection, .resyncing)
        core.handle(fake.handler)
        await store.refresh()
        XCTAssertEqual(store.connection, .connected)
    }

    func testRevokedEventEndsSession() async throws {
        let core = StubCore(), fake = Fake(); core.handle(fake.handler)
        let store = makeStore(core); await store.refresh()
        var ends: [SessionEnd] = []
        store.onSessionEnded = { ends.append($0) }
        store.handle(.event(SSEEvent(id: nil, event: "revoked", data: "{}")))
        XCTAssertEqual(ends.count, 1); XCTAssertTrue(ends[0].deleteCredential); XCTAssertNil(store.state)
    }

    func testStreamingTextAndSelectionOfMissingBot() async throws {
        let core = StubCore()
        core.handle { r in
            r.path == "/api/state" ? .json(stateJSON(bots: ["b1", "b2"])) : .json(feedJSON([1], streaming: [["taskId": "t", "text": "par"], ["taskId": "u", "text": ""]]))
        }
        let store = makeStore(core); store.select("b1")
        await store.refresh()
        XCTAssertEqual(store.conversation(for: "b1").streaming, [StreamingText(taskId: "t", text: "par")])
        store.select("gone"); await store.refresh()
        XCTAssertEqual(store.selectedBotID, "b1", "falls back to the first bot")
    }

    func testStreamingPresenceAcrossDeltasSnapshotsAndReset() {
        let store = makeStore(StubCore())
        let conversation = store.conversation(for: "b1")
        let sync = SyncIdentity(coreId: "core", bootId: "boot")
        XCTAssertFalse(conversation.hasStreamingReplies)
        XCTAssertTrue(conversation.appendLiveReply(taskID: "t", offset: 0, text: "🙂"))
        XCTAssertTrue(conversation.hasStreamingReplies)
        XCTAssertTrue(conversation.appendLiveReply(taskID: "t", offset: 2, text: "追加"))
        XCTAssertFalse(conversation.appendLiveReply(taskID: "t", offset: 8, text: "跳过"))
        let first = StreamingText(taskId: "t", text: "🙂追加")
        let second = StreamingText(taskId: "other", text: "另一条")
        let done = AgentMessage(row: ["role": .string("assistant"), "task_id": .string("t"), "content": .string(" 🙂追加\n")])
        conversation.commit([done], sync: sync, streaming: [first, second], hasOlder: false)
        XCTAssertEqual(conversation.streaming, [second])
        XCTAssertTrue(conversation.hasStreamingReplies)
        conversation.commit([done], sync: sync, streaming: [], hasOlder: false)
        XCTAssertFalse(conversation.hasStreamingReplies)
        conversation.commit([], sync: sync, streaming: [first], hasOlder: false)
        XCTAssertTrue(conversation.hasStreamingReplies)
        conversation.reset()
        XCTAssertFalse(conversation.hasStreamingReplies)
    }

    func testCommittedReplyDropsIdenticalStreaming() async throws {
        let core = StubCore()
        core.handle { request in
            if request.path != "/api/agents/messages" { return .json(stateJSON()) }
            var row = message(1, role: "assistant", content: "完整回复")
            row["task_id"] = "t1"
            return .json(["sync": syncJSON(), "messages": [row], "hasMore": false, "streaming": [["taskId": "t1", "text": "完整回复"], ["taskId": "t2", "text": "还在写"], ["taskId": "t3", "text": ""]]])
        }
        let store = makeStore(core); store.select("b1"); await store.refresh()
        let conv = store.conversation(for: "b1")
        XCTAssertEqual(conv.messages.last?.content, "完整回复")
        XCTAssertEqual(conv.streaming, [StreamingText(taskId: "t2", text: "还在写")])
    }

    // MARK: Sending

    func testSendRetryKeepsClientID() async throws {
        let core = StubCore(), fake = Fake()
        nonisolated(unsafe) var failing = true
        core.handle { r in
            if r.path == "/api/agents/input" && failing { failing = false; return StubResponse(status: 503, headers: ["Content-Type": "application/json"], body: Data(#"{"error":"busy"}"#.utf8)) }
            if r.path == "/api/agents/input" { return .json(["accepted": true], status: 202) }
            return fake.handler(r)
        }
        let store = makeStore(core); store.select("b1")
        let conv = store.conversation(for: "b1")
        conv.draft = "  hello  "
        let first = await conv.send()
        XCTAssertFalse(first); XCTAssertEqual(conv.sendError, "busy"); XCTAssertEqual(conv.draft, "  hello  ")
        let second = await conv.send()
        XCTAssertTrue(second); XCTAssertEqual(conv.draft, ""); XCTAssertNil(conv.sendError)
        let inputs = core.recorded("/api/agents/input").map(\.json)
        XCTAssertEqual(inputs.count, 2)
        XCTAssertEqual(inputs[0]["clientId"] as? String, inputs[1]["clientId"] as? String)
        XCTAssertNotNil(UUID(uuidString: inputs[0]["clientId"] as! String))
        XCTAssertEqual(inputs[0]["text"] as? String, "hello"); XCTAssertEqual(inputs[0]["botId"] as? String, "b1")
        conv.draft = "next"; _ = await conv.send()
        XCTAssertNotEqual(core.recorded("/api/agents/input")[2].json["clientId"] as? String, inputs[0]["clientId"] as? String)
    }

    func testSendKeepsTypingRowWhenItsReloadIsSuperseded() async throws {
        final class StateCalls: @unchecked Sendable {
            private let lock = NSLock()
            private var value = 0
            func next() -> Int { lock.withLock { value += 1; return value } }
        }
        let core = StubCore()
        let calls = StateCalls()
        core.handle { request in
            if request.path == "/api/agents/input" { return .json(["accepted": true], status: 202) }
            if request.path == "/api/state" {
                let call = calls.next()
                if call == 1 { return .json(stateJSON()) }
                if call == 2 { return .json(stateJSON(), delay: 0.3) }
                return .json(stateJSON(tasks: [["id": "t1", "bot_id": "b1", "origin": "owner", "status": "running"]]), delay: 0.6)
            }
            return .json(feedJSON([1]))
        }
        let store = makeStore(core); store.select("b1"); await store.refresh()
        let conv = store.conversation(for: "b1")
        let sending = Task { await conv.send(text: "你好") }
        for _ in 0..<200 where core.recorded("/api/state").count < 2 { try await Task.sleep(for: .milliseconds(2)) }
        let later = Task { await store.refresh() }
        for _ in 0..<200 where core.recorded("/api/state").count < 3 { try await Task.sleep(for: .milliseconds(2)) }
        let sent = await sending.value
        XCTAssertTrue(sent)
        XCTAssertTrue(conv.isSending, "a superseded reload must not drop the typing row")
        XCTAssertNil(conv.activeTask)
        await later.value
        XCTAssertFalse(conv.isSending)
        XCTAssertEqual(conv.activeTask?.id, "t1")
    }

    func testChangedTextGetsNewClientID() async throws {
        let core = StubCore(), fake = Fake()
        core.handle { r in r.path == "/api/agents/input" ? StubResponse(status: 500, headers: ["Content-Type": "application/json"], body: Data("{}".utf8)) : fake.handler(r) }
        let store = makeStore(core); let conv = store.conversation(for: "b1")
        conv.draft = "a"; _ = await conv.send(); conv.draft = "b"; _ = await conv.send()
        let ids = core.recorded("/api/agents/input").map { $0.json["clientId"] as? String }
        XCTAssertNotEqual(ids[0], ids[1])
    }

    func testCoreErrorDistinguishesOfflineUnreachableAndUncertain() {
        let offline = CoreError.wrap(URLError(.notConnectedToInternet))
        XCTAssertEqual(offline.message, "当前无网络连接，请检查网络后重试")
        XCTAssertFalse(offline.isDeliveryUncertain)

        let unreachable = CoreError.wrap(URLError(.cannotConnectToHost))
        XCTAssertEqual(unreachable.message, "无法连接服务，请稍后重试")
        XCTAssertFalse(unreachable.isDeliveryUncertain)

        let dropped = CoreError.wrap(URLError(.networkConnectionLost))
        XCTAssertEqual(dropped.message, "与服务的连接中断，结果待确认，请重试")
        XCTAssertTrue(dropped.isDeliveryUncertain)

        let timedOut = CoreError.wrap(URLError(.timedOut))
        XCTAssertEqual(timedOut.message, "服务响应超时，结果待确认，请重试")
        XCTAssertTrue(timedOut.isDeliveryUncertain)

        XCTAssertTrue(CoreError(kind: .http, message: "timeout", status: 504).isDeliveryUncertain)
        XCTAssertFalse(CoreError(kind: .http, message: "busy", status: 503).isDeliveryUncertain)
    }

    func testSendAcceptedButRefreshFailsPreservesOptimisticMessageAndClearsOnRecovery() async throws {
        let core = StubCore(), fake = Fake()
        nonisolated(unsafe) var failState = true
        nonisolated(unsafe) var acceptedClientID: String?
        core.handle { r in
            if r.path == "/api/agents/input" {
                acceptedClientID = r.json["clientId"] as? String
                return .json(["accepted": true], status: 202)
            }
            if r.path == "/api/state" && failState {
                return StubResponse(status: 502, headers: ["Content-Type": "application/json"], body: Data("{}".utf8))
            }
            if r.path == "/api/agents/messages", let cid = acceptedClientID {
                var row = message(1, role: "user", content: "重要消息")
                row["source_key"] = "agent-input:b1:\(cid)"
                return .json(["sync": syncJSON(), "messages": [row], "hasMore": false, "streaming": []])
            }
            return fake.handler(r)
        }
        let store = makeStore(core); store.select("b1")
        let conv = store.conversation(for: "b1")
        conv.draft = "重要消息"
        let sent = await conv.send()
        XCTAssertTrue(sent)
        XCTAssertEqual(conv.draft, "")
        XCTAssertFalse(conv.isSending)
        XCTAssertEqual(conv.optimisticMessages.count, 1)
        XCTAssertTrue(conv.optimisticMessages[0].accepted)
        XCTAssertEqual(conv.optimisticMessages[0].text, "重要消息")
        XCTAssertEqual(conv.sendStatus, .acceptedSyncFailed("消息已发送，同步暂失败，正在重新同步"))

        failState = false
        let recovered = await store.refresh()
        XCTAssertTrue(recovered)
        XCTAssertTrue(conv.optimisticMessages.isEmpty)
        XCTAssertNil(conv.sendStatus)
        XCTAssertNil(conv.sendError)
    }

    func testSendUncertainTimeoutKeepsDraftAndReusesClientID() async throws {
        let core = StubCore(), fake = Fake()
        nonisolated(unsafe) var timeoutFirst = true
        core.handle { r in
            if r.path == "/api/agents/input" && timeoutFirst {
                timeoutFirst = false
                return StubResponse(status: 504, headers: ["Content-Type": "application/json"], body: Data("{}".utf8))
            }
            if r.path == "/api/agents/input" { return .json(["accepted": true], status: 202) }
            return fake.handler(r)
        }
        let store = makeStore(core); store.select("b1")
        let conv = store.conversation(for: "b1")
        conv.draft = "超时重试测试"
        let first = await conv.send()
        XCTAssertFalse(first)
        XCTAssertEqual(conv.draft, "超时重试测试")
        if case .uncertain = conv.sendStatus { } else { XCTFail("expected uncertain send status, got \(String(describing: conv.sendStatus))") }
        let second = await conv.send()
        XCTAssertTrue(second)
        XCTAssertEqual(conv.draft, "")
        let ids = core.recorded("/api/agents/input").map { $0.json["clientId"] as? String }
        XCTAssertEqual(ids.count, 2)
        XCTAssertEqual(ids[0], ids[1])
    }

    func testSendDoesNotClearNewInputTypedWhileInFlight() async throws {
        let core = StubCore(), fake = Fake()
        core.handle { r in
            if r.path == "/api/agents/input" {
                return .json(["accepted": true], status: 202, delay: 0.15)
            }
            return fake.handler(r)
        }
        let store = makeStore(core); store.select("b1")
        let conv = store.conversation(for: "b1")
        conv.draft = "第一条"
        let sending = Task { await conv.send() }
        for _ in 0..<200 where core.recorded("/api/agents/input").isEmpty { try await Task.sleep(for: .milliseconds(2)) }
        conv.draft = "正在输入第二条"
        let ok = await sending.value
        XCTAssertTrue(ok)
        XCTAssertEqual(conv.draft, "正在输入第二条")
    }

    func testStopCancelsUnfinishedTask() async throws {
        let core = StubCore()
        core.handle { r in
            r.path == "/api/state" ? .json(stateJSON(tasks: [["id": "old", "bot_id": "b1", "status": "succeeded", "ended_at": 5], ["id": "job-run", "bot_id": "b1", "origin": "job", "status": "running", "ended_at": NSNull()], ["id": "run", "bot_id": "b1", "origin": "owner", "status": "running", "ended_at": NSNull()]]))
                : .json(feedJSON([1]))
        }
        let store = makeStore(core); store.select("b1"); await store.refresh()
        let conv = store.conversation(for: "b1")
        XCTAssertEqual(conv.activeTask?.id, "run"); XCTAssertTrue(conv.canStop)
        await conv.stop()
        XCTAssertEqual(core.recorded("/api/cancel").map { $0.json["taskId"] as? String }, ["run"], "the stop key stops the main chat only")
    }

    func testReplyToJobGoesToJobsInputAndKeepsTargetOnRefusal() async throws {
        let core = StubCore(), fake = Fake()
        nonisolated(unsafe) var refuse = true
        core.handle { r in
            if r.path == "/api/jobs/input" && refuse { refuse = false; return StubResponse(status: 400, headers: ["Content-Type": "application/json"], body: Data(#"{"error":"后台任务已停止，不能再补充"}"#.utf8)) }
            if r.path == "/api/jobs/input" { return .json(["jobId": "j1", "taskId": "t9"], status: 202) }
            return fake.handler(r)
        }
        let store = makeStore(core); store.select("b1")
        let conv = store.conversation(for: "b1")
        conv.replyJob = JobReplyTarget(id: "j1", title: "整理下载文件夹")
        conv.draft = "保留截图"
        let refused = await conv.send()
        XCTAssertFalse(refused); XCTAssertEqual(conv.sendError, "后台任务已停止，不能再补充")
        XCTAssertEqual(conv.draft, "保留截图"); XCTAssertEqual(conv.replyJob?.id, "j1")
        let sent = await conv.send()
        XCTAssertTrue(sent); XCTAssertEqual(conv.draft, ""); XCTAssertNil(conv.replyJob)
        let bodies = core.recorded("/api/jobs/input").map(\.json)
        XCTAssertEqual(bodies.count, 2)
        XCTAssertEqual(bodies[0]["jobId"] as? String, "j1"); XCTAssertEqual(bodies[0]["text"] as? String, "保留截图")
        XCTAssertEqual(bodies[0]["clientId"] as? String, bodies[1]["clientId"] as? String, "a retry reuses the client id")
        XCTAssertTrue(core.recorded("/api/agents/input").isEmpty, "a job reply never reaches the main chat")
        // Without a target the next send is the main chat's again; a reply never carries files.
        conv.draft = "主对话"; _ = await conv.send()
        XCTAssertEqual(core.recorded("/api/agents/input").count, 1)
    }

    func testApprovalDecisionAndSessions() async throws {
        let core = StubCore()
        let hash = String(repeating: "a", count: 64)
        core.handle { r in
            switch r.path {
            case "/api/state": var s = stateJSON(); s["approvals"] = [["id": "ap1", "argument_hash": hash, "tool_name": "device.exec", "bot_id": "b1", "arguments_json": "{}"]]; return .json(s)
            case "/api/clients": return .json(["sessions": [["session_id": "s1", "client_name": "Mac"], ["session_id": "s2", "client_name": "iPhone"]], "currentSessionId": "s1", "maxSessions": 10])
            default: return .json(["ok": true])
            }
        }
        let store = makeStore(core); await store.refresh()
        XCTAssertEqual(store.pendingApprovalCount, 1)
        try await store.decide(store.approvals[0], allow: true)
        let body = core.recorded("/api/approvals")[0].json
        XCTAssertEqual(body["id"] as? String, "ap1"); XCTAssertEqual(body["hash"] as? String, hash); XCTAssertEqual(body["allow"] as? Bool, true)
        try await store.loadSessions()
        XCTAssertEqual(store.sessions.map(\.sessionID), ["s1", "s2"]); XCTAssertEqual(store.currentSessionID, "s1"); XCTAssertEqual(store.maxClientSessions, 10)
        try await store.revokeSession("s2")
        XCTAssertEqual(core.recorded("/api/clients/revoke")[0].json["sessionId"] as? String, "s2")
    }

    func testAccountDisplayNameFromAuthStatus() async throws {
        let core = StubCore()
        core.handle { r in
            r.path == "/api/auth/status"
                ? .json(["authenticated": true, "expiresAt": 1_760_000_000_000, "account": ["displayName": "演示账号", "protocol": "native-v1", "deviceName": "Mac"]])
                : .json(["ok": true])
        }
        let store = makeStore(core)
        await store.loadAccount()
        XCTAssertEqual(store.account?.displayName, "演示账号"); XCTAssertEqual(store.account?.deviceName, "Mac")
        let signedOut = StubCore()
        signedOut.handle { _ in .json(["authenticated": false]) }
        let other = makeStore(signedOut); await other.loadAccount()
        XCTAssertNil(other.account)
    }

    func testAccountNicknameQuotaUpdateAndStateSync() async throws {
        let core = StubCore(), fake = Fake()
        core.handle { r in
            if r.path == "/api/auth/status" {
                return .json([
                    "authenticated": true,
                    "expiresAt": 1_760_000_000_000,
                    "account": [
                        "displayName": "alice",
                        "protocol": "native-v1",
                        "deviceName": "Mac",
                        "nicknameQuota": ["used": 2, "limit": 3, "remaining": 1, "window": "month"],
                    ],
                ])
            }
            if r.path == "/api/user/nickname" {
                if r.json["nickname"] as? String == "阿丽" {
                    return .json([
                        "nickname": "阿丽",
                        "isCustom": true,
                        "version": 2,
                        "quota": ["used": 3, "limit": 3, "remaining": 0, "resetAt": 1_762_592_000_000, "window": "month"],
                    ])
                }
                return .json(["error": "每月最多修改 3 次昵称，本月次数已用完", "code": "nickname_rate_limited"], status: 429)
            }
            if r.path == "/api/state" {
                return .json([
                    "sync": fake.sync,
                    "bots": [],
                    "userProfile": [
                        "nickname": "远端同步昵称",
                        "isCustom": true,
                        "version": 3,
                        "quota": ["used": 3, "limit": 3, "remaining": 0, "window": "month"],
                    ],
                ])
            }
            return fake.handler(r)
        }
        let store = makeStore(core)
        await store.loadAccount()
        XCTAssertEqual(store.account?.displayName, "alice")
        XCTAssertEqual(store.account?.nicknameQuota?.remaining, 1)

        let updated = try await store.updateUserNickname("阿丽")
        XCTAssertEqual(updated.nickname, "阿丽")
        XCTAssertEqual(core.recorded("/api/user/nickname").first?.json["nickname"] as? String, "阿丽")
        XCTAssertEqual(store.account?.displayName, "阿丽")
        XCTAssertEqual(store.account?.nicknameQuota?.remaining, 0)

        do {
            _ = try await store.updateUserNickname("再改一次")
            XCTFail("Expected HTTP 429 rate limit error")
        } catch {
            let wrapped = CoreError.wrap(error)
            XCTAssertEqual(wrapped.status, 429)
            XCTAssertTrue(wrapped.message.contains("每月最多修改 3 次"))
        }

        await store.refresh()
        XCTAssertEqual(store.state?.userProfile?.nickname, "远端同步昵称")
        XCTAssertEqual(store.account?.displayName, "远端同步昵称")
    }

    func testWarmStartKeepsSnapshotUntilSyncRevisionChanges() async throws {
        let core = StubCore(), fake = Fake()
        fake.sync["revision"] = 1
        let change = #"{"cursor":1,"privacyEpoch":0,"coreId":"core-1","bootId":"boot-1","revision":1}"#
        core.handle { r in r.path == "/api/events" ? .text("id: 1\nevent: change\ndata: \(change)\n\n") : fake.handler(r) }
        let store = WorkspaceStore(client: core.client(), timing: SyncTiming(debounce: 0.01, fallbackInterval: 100, backoff: Backoff(initial: 5, maximum: 5)))
        store.select("b1")
        await store.refresh()
        let before = core.recorded("/api/state").count
        store.start()
        defer { store.stop() }
        try await waitUntil { core.recorded("/api/events").count == 1 }
        try await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(core.recorded("/api/state").count, before)
        XCTAssertNotNil(store.state)

        fake.lock.withLock { fake.sync["revision"] = 2 }
        store.handleChange(ChangeEvent(sync: SyncIdentity(cursor: 1, coreId: coreID, bootId: "boot-1", revision: 2), reset: false))
        try await waitUntil { store.sync?.revision == 2 }
        XCTAssertEqual(core.recorded("/api/state").count, before + 1)
    }

    func testStartStopLifecycleSendsLastEventID() async throws {
        let core = StubCore(), fake = Fake()
        let change = #"{"cursor":7,"privacyEpoch":0,"coreId":"core-1","bootId":"boot-1","reset":false}"#
        core.handle { r in r.path == "/api/events" ? .text("id: 7\nevent: change\ndata: \(change)\n\n") : fake.handler(r) }
        let store = WorkspaceStore(client: core.client(), timing: SyncTiming(debounce: 0.01, fallbackInterval: 100, backoff: Backoff(initial: 5, maximum: 5)))
        store.select("b1")
        store.start()
        try await waitUntil { store.sync != nil && core.recorded("/api/events").count == 1 }
        store.stop()
        let before = core.recorded("/api/events").count
        store.start()
        try await waitUntil { core.recorded("/api/events").count > before }
        XCTAssertNil(core.recorded("/api/events")[0].headers["Last-Event-ID"])
        XCTAssertEqual(core.recorded("/api/events")[before].headers["Last-Event-ID"], "7")
        store.stop()
    }

    func testChatVisibilityRearmsUnreadAndBottomEntry() async throws {
        let core = StubCore()
        nonisolated(unsafe) var phase = 0
        core.handle { request in
            if request.path == "/api/state" {
                let bot: [String: Any] = phase == 1
                    ? ["id": "b1", "name": "助手", "unread_count": 2, "topic_unread_count": 0, "read_seq": 2]
                    : ["id": "b1", "name": "助手", "unread_count": 0, "topic_unread_count": 0, "read_seq": phase == 0 ? 2 : 4]
                var s = stateJSON(sync: syncJSON(cursor: phase + 1), bots: ["b1"])
                s["bots"] = [bot]
                s["historySeq"] = phase == 0 ? 2 : 4
                return .json(s)
            }
            if request.path == "/api/agents/messages" {
                let seqs = phase == 0 ? [1, 2] : [1, 2, 3, 4]
                var rows: [[String: Any]] = []
                for seq in seqs {
                    rows.append(message(seq, role: "assistant", content: "m-\(seq)"))
                }
                return .json(["sync": syncJSON(cursor: phase + 1), "messages": rows, "hasMore": false, "streaming": []])
            }
            return .json(["ok": true])
        }
        let store = makeStore(core)
        store.select("b1")
        await store.refresh()
        let conv = store.conversation(for: "b1")
        let revAfterInitial = conv.unreadJumpRevision
        XCTAssertNil(conv.unreadAnchorID)
        XCTAssertGreaterThan(revAfterInitial, 0)

        // Leaving chat and coming back when new unread messages arrived re-arms earliest unread on the cached conversation.
        store.setChatVisible(false)
        phase = 1
        store.setChatVisible(true)
        await store.refresh()
        XCTAssertEqual(conv.unreadAnchorID, "m3")
        let revAfterUnread = conv.unreadJumpRevision
        XCTAssertGreaterThan(revAfterUnread, revAfterInitial)

        // Leaving and returning with no unread clears the anchor and bumps revision so views jump to the last message.
        store.setChatVisible(false)
        phase = 2
        store.setChatVisible(true)
        await store.refresh()
        XCTAssertNil(conv.unreadAnchorID)
        XCTAssertGreaterThan(conv.unreadJumpRevision, revAfterUnread)
    }

    func testLatestChatReopensSameBotWithoutRestoringFirstUnreadOrClearingDraft() async throws {
        let core = StubCore()
        core.handle { request in
            if request.path == "/api/state" {
                var snapshot = stateJSON(sync: syncJSON(cursor: 41), bots: ["b1"])
                snapshot["bots"] = [["id": "b1", "name": "助手", "unread_count": 41, "read_seq": 0]]
                snapshot["historySeq"] = 41
                return .json(snapshot)
            }
            if request.path == "/api/agents/messages" {
                let rows = [40, 41].map { message($0, role: "assistant", content: "回复") }
                return .json(["sync": syncJSON(cursor: 41), "messages": rows, "hasOlder": true, "hasMore": false, "streaming": []])
            }
            return .json(["ok": true])
        }
        let store = makeStore(core)
        store.select("b1")
        let conv = store.conversation(for: "b1")
        conv.draft = "尚未发送"
        for _ in 0..<2 {
            let revision = conv.unreadJumpRevision
            store.openLatestChat(botID: "b1")
            await store.refresh()
            XCTAssertGreaterThan(conv.unreadJumpRevision, revision)
            XCTAssertNil(conv.unreadAnchorID)
            XCTAssertEqual(conv.messages.last?.seq, 41)
            XCTAssertEqual(conv.draft, "尚未发送")
        }
        XCTAssertEqual(core.recorded("/api/agents/messages").count, 2)
    }

    func testStaleCursorChangeAfterSendDoesNotClearHistory() async throws {
        let core = StubCore()
        nonisolated(unsafe) var cursor = 10
        nonisolated(unsafe) var revision = 2
        core.handle { request in
            switch request.path {
            case "/api/agents/input":
                cursor = 11
                revision = 3
                return .json(["accepted": true], status: 202)
            case "/api/state":
                var s = syncJSON(cursor: cursor)
                s["revision"] = revision
                var state = stateJSON(sync: s)
                state["historySeq"] = 3
                return .json(state)
            case "/api/agents/messages":
                var s = syncJSON(cursor: cursor)
                s["revision"] = revision
                let after = request.query.split(separator: "&").first(where: { $0.hasPrefix("after=") })
                    .flatMap { Int($0.dropFirst("after=".count)) }
                let seqs = after == nil ? [1, 2, 3] : [1, 2, 3].filter { $0 > after! }
                return .json(feedJSON(seqs, sync: s))
            default:
                return .json(["ok": true])
            }
        }
        let store = makeStore(core); store.select("b1")
        await store.refresh()
        let conv = store.conversation(for: "b1")
        XCTAssertEqual(conv.messages.map(\.seq), [1, 2, 3])

        let sent = await conv.send(text: "刚刚发出的消息")
        XCTAssertTrue(sent)
        XCTAssertEqual(store.sync?.cursor, 11)
        XCTAssertEqual(conv.messages.map(\.seq), [1, 2, 3])
        XCTAssertEqual(conv.optimisticMessages.count, 1)
        XCTAssertTrue(conv.optimisticMessages[0].accepted)

        // A delayed SSE change from before the send (smaller cursor in the same boot) must not blank the transcript.
        let stale = SyncIdentity(cursor: 10, privacyEpoch: 0, coreId: coreID, bootId: "boot-1", revision: 2)
        store.handleChange(ChangeEvent(sync: stale, reset: false))
        XCTAssertNotNil(store.state)
        XCTAssertEqual(store.sync?.cursor, 11)
        XCTAssertEqual(conv.messages.map(\.seq), [1, 2, 3])
        XCTAssertEqual(conv.optimisticMessages.count, 1)
        XCTAssertTrue(conv.optimisticMessages[0].accepted)
    }

    func testEmptySnapshotOverExistingHistoryPreservesVisibleHistoryAndAcceptedOptimistic() async throws {
        let core = StubCore()
        nonisolated(unsafe) var returnEmptyFeed = false
        nonisolated(unsafe) var epoch = 0
        nonisolated(unsafe) var cursor = 1
        core.handle { request in
            var s = syncJSON(cursor: cursor, epoch: epoch)
            s["revision"] = cursor
            if epoch == 1 {
                s["callRetention"] = ["since": 0, "tasks": ["old-task"]] as [String: Any]
            }
            switch request.path {
            case "/api/agents/input":
                cursor += 1
                return .json(["accepted": true], status: 202)
            case "/api/state":
                var state = stateJSON(sync: s)
                state["historySeq"] = 3
                return .json(state)
            case "/api/agents/messages":
                if returnEmptyFeed { return .json(feedJSON([], sync: s)) }
                var rows = [1, 2, 3].map { message($0) }
                rows[0]["task_id"] = "old-task"
                rows[0]["stream_progress"] = "expired"
                return .json(["sync": s, "messages": rows, "hasMore": false, "streaming": []])
            default:
                return .json(["ok": true])
            }
        }
        let store = makeStore(core); store.select("b1")
        await store.refresh()
        let conv = store.conversation(for: "b1")
        XCTAssertEqual(conv.messages.map(\.seq), [1, 2, 3])

        // Trigger a retention refresh that trims local history from seq 1 while Core returns an empty snapshot.
        returnEmptyFeed = true
        epoch = 1
        cursor = 2
        let retentionEvent = try JSONDecoder().decode(
            ChangeEvent.self,
            from: JSONSerialization.data(withJSONObject: [
                "cursor": 2,
                "privacyEpoch": 1,
                "coreId": coreID,
                "bootId": "boot-1",
                "revision": 2,
                "callRetention": ["since": 0, "tasks": ["old-task"]],
            ] as [String: Any])
        )
        store.handleChange(retentionEvent)
        XCTAssertEqual(conv.refreshFrom, 1)

        let sent = await conv.send(text: "不要清空历史")
        XCTAssertTrue(sent)
        XCTAssertEqual(conv.messages.map(\.seq), [1, 2, 3], "unexpected empty snapshot must keep visible history")
        XCTAssertEqual(conv.refreshFrom, 1, "keep refreshFrom armed so the next refresh retries")
        XCTAssertEqual(conv.loadedSync?.cursor, 1, "do not advance loadedSync baseline on unexpected empty snapshot")
        XCTAssertEqual(conv.optimisticMessages.count, 1)
        XCTAssertTrue(conv.optimisticMessages[0].accepted)
    }

    func testHydratedPreviewClearedByAuthoritativeEmptyHistory() async throws {
        let core = StubCore()
        core.handle { request in
            var s = syncJSON(cursor: 5)
            s["revision"] = 2
            if request.path == "/api/state" {
                var state = stateJSON(sync: s)
                state["historySeq"] = 0
                return .json(state)
            }
            return .json(feedJSON([], sync: s))
        }
        let store = makeStore(core)
        store.diskCacheScope = LocalContentCache.digest("preview-scope")
        store.select("b1")
        let conv = store.conversation(for: "b1")
        let preview = [
            AgentMessage(row: ["id": .string("m1"), "seq": .number(1), "role": .string("assistant"), "content": .string("旧缓存")]),
            AgentMessage(row: ["id": .string("m2"), "seq": .number(2), "role": .string("user"), "content": .string("旧消息")]),
        ]
        conv.hydratePreview(preview, hasOlder: false)
        XCTAssertEqual(conv.messages.map(\.seq), [1, 2])
        XCTAssertNil(conv.loadedSync)

        await store.refresh()
        XCTAssertTrue(conv.isLoaded)
        XCTAssertTrue(conv.messages.isEmpty, "authoritative empty history must clear stale hydrated preview")
        XCTAssertEqual(conv.loadedSync?.cursor, 5)
    }

    func testCrossBootAndCrossEpochStaleSyncEventsDoNotClearContent() async throws {
        let core = StubCore()
        nonisolated(unsafe) var cursor = 10
        nonisolated(unsafe) var revision = 3
        core.handle { request in
            var s = syncJSON(cursor: cursor, epoch: 1, boot: "boot-2")
            s["revision"] = revision
            switch request.path {
            case "/api/agents/input":
                cursor = 11
                revision = 4
                return .json(["accepted": true], status: 202)
            case "/api/state":
                var state = stateJSON(sync: s)
                state["historySeq"] = 3
                return .json(state)
            case "/api/agents/messages":
                let after = request.query.split(separator: "&").first(where: { $0.hasPrefix("after=") })
                    .flatMap { Int($0.dropFirst("after=".count)) }
                let seqs = after == nil ? [1, 2, 3] : [1, 2, 3].filter { $0 > after! }
                return .json(feedJSON(seqs, sync: s))
            default:
                return .json(["ok": true])
            }
        }
        let store = makeStore(core); store.select("b1")
        await store.refresh()
        let conv = store.conversation(for: "b1")
        let sent = await conv.send(text: "跨启动保护")
        XCTAssertTrue(sent)
        XCTAssertEqual(store.sync?.cursor, 11)
        XCTAssertEqual(store.sync?.privacyEpoch, 1)
        XCTAssertEqual(store.sync?.bootId, "boot-2")

        // Delayed SSE event from a previous boot with an older cursor must be discarded.
        let staleCrossBootCursor = SyncIdentity(cursor: 10, privacyEpoch: 1, coreId: coreID, bootId: "boot-1", revision: 99)
        store.handleChange(ChangeEvent(sync: staleCrossBootCursor, reset: false))
        XCTAssertNotNil(store.state)
        XCTAssertEqual(store.sync?.bootId, "boot-2")
        XCTAssertEqual(conv.messages.map(\.seq), [1, 2, 3])
        XCTAssertEqual(conv.optimisticMessages.count, 1)

        // Delayed SSE event from an older privacyEpoch (even with a larger cursor or different bootId) must be discarded.
        let staleOldEpoch = SyncIdentity(cursor: 50, privacyEpoch: 0, coreId: coreID, bootId: "boot-1", revision: 99)
        store.handleChange(ChangeEvent(sync: staleOldEpoch, reset: false))
        XCTAssertNotNil(store.state)
        XCTAssertEqual(store.sync?.privacyEpoch, 1)
        XCTAssertEqual(conv.messages.map(\.seq), [1, 2, 3])
        XCTAssertEqual(conv.optimisticMessages.count, 1)

        // A genuine fresh restart with a new bootId and reset revision=0 at the same epoch/cursor is NOT older.
        let restarted = SyncIdentity(cursor: 11, privacyEpoch: 1, coreId: coreID, bootId: "boot-3", revision: 0)
        XCTAssertFalse(restarted.isOlder(than: try XCTUnwrap(store.sync)))
    }

    func testPerformReloadFeedMismatchRejectsStalePageWithoutClearingContent() async throws {
        let core = StubCore()
        nonisolated(unsafe) var phase = 0
        core.handle { request in
            switch request.path {
            case "/api/state":
                var s = syncJSON(cursor: phase == 0 ? 10 : 11, epoch: 1, boot: "boot-2")
                s["revision"] = phase == 0 ? 3 : 4
                var state = stateJSON(sync: s)
                state["historySeq"] = phase == 0 ? 3 : 4
                return .json(state)
            case "/api/agents/messages":
                if phase == 0 {
                    var s = syncJSON(cursor: 10, epoch: 1, boot: "boot-2")
                    s["revision"] = 3
                    return .json(feedJSON([1, 2, 3], sync: s))
                }
                if phase == 1 {
                    // Delayed page from an older privacyEpoch and older bootId.
                    var staleEpoch = syncJSON(cursor: 9, epoch: 0, boot: "boot-1")
                    staleEpoch["revision"] = 2
                    return .json(feedJSON([1], sync: staleEpoch))
                }
                // Delayed page from an older bootId with the same epoch and an older cursor.
                var staleBoot = syncJSON(cursor: 10, epoch: 1, boot: "boot-1")
                staleBoot["revision"] = 99
                return .json(feedJSON([1, 2], sync: staleBoot))
            default:
                return .json(["ok": true])
            }
        }
        let store = makeStore(core); store.select("b1")
        await store.refresh()
        let conv = store.conversation(for: "b1")
        XCTAssertEqual(conv.messages.map(\.seq), [1, 2, 3])

        phase = 1
        await store.refresh()
        XCTAssertEqual(core.recorded("/api/agents/messages").count, 2)
        XCTAssertNotNil(store.state)
        XCTAssertEqual(store.sync?.privacyEpoch, 1)
        XCTAssertEqual(store.sync?.bootId, "boot-2")
        XCTAssertEqual(conv.messages.map(\.seq), [1, 2, 3], "stale feed page from older epoch must not clear content")

        phase = 2
        await store.refresh()
        XCTAssertEqual(core.recorded("/api/agents/messages").count, 3)
        XCTAssertNotNil(store.state)
        XCTAssertEqual(store.sync?.bootId, "boot-2")
        XCTAssertEqual(conv.messages.map(\.seq), [1, 2, 3], "stale feed page from older boot/cursor must not clear content")
    }

    func testGenuineNewConversationAllowsEmptyHistory() async throws {
        let core = StubCore()
        core.handle { request in
            var s = syncJSON(cursor: 1)
            s["revision"] = 1
            if request.path == "/api/state" {
                var state = stateJSON(sync: s)
                state["historySeq"] = 0
                return .json(state)
            }
            return .json(feedJSON([], sync: s))
        }
        let store = makeStore(core); store.select("b1")
        let conv = store.conversation(for: "b1")
        await store.refresh()
        XCTAssertTrue(conv.isLoaded)
        XCTAssertTrue(conv.messages.isEmpty)
        XCTAssertNotNil(conv.loadedSync)
    }

    func testSameCoreEpochInvalidationPreservesAcceptedOptimisticMessage() async throws {
        let core = StubCore()
        core.handle { request in
            switch request.path {
            case "/api/agents/input":
                return .json(["accepted": true], status: 202)
            case "/api/state":
                return .json(stateJSON(sync: syncJSON(cursor: 1)))
            case "/api/agents/messages":
                return .json(feedJSON([1, 2], sync: syncJSON(cursor: 1)))
            default:
                return .json(["ok": true])
            }
        }
        let store = makeStore(core); store.select("b1")
        await store.refresh()
        let conv = store.conversation(for: "b1")
        let sent = await conv.send(text: "已接受消息")
        XCTAssertTrue(sent)
        XCTAssertEqual(conv.optimisticMessages.count, 1)
        XCTAssertTrue(conv.optimisticMessages[0].accepted)

        let event = try JSONDecoder().decode(
            ChangeEvent.self,
            from: JSONSerialization.data(withJSONObject: syncJSON(cursor: 2, epoch: 1))
        )
        store.handleChange(event)
        XCTAssertTrue(conv.messages.isEmpty)
        XCTAssertEqual(conv.optimisticMessages.count, 1)
        XCTAssertTrue(conv.optimisticMessages[0].accepted)
    }

    func testMarkReadOptimisticallyClearsMainUnreadAndRestoresOnFailure() async throws {
        let core = StubCore()
        nonisolated(unsafe) var failRead = false
        core.handle { request in
            switch request.path {
            case "/api/state":
                var snapshot = stateJSON(sync: syncJSON(cursor: 3), bots: ["b1"])
                snapshot["bots"] = [[
                    "id": "b1",
                    "name": "助手",
                    "unread_count": 3,
                    "topic_unread_count": 1,
                    "read_seq": 1,
                ]]
                snapshot["historySeq"] = 3
                return .json(snapshot)
            case "/api/agents/messages":
                let rows = [1, 2, 3].map { message($0, role: "assistant", content: "消息 \($0)") }
                return .json(["sync": syncJSON(cursor: 3), "messages": rows, "hasMore": false, "streaming": []])
            case "/api/agents/read":
                return failRead ? .json(["error": "read failed"], status: 500) : .json(["ok": true])
            default:
                return .json(["ok": true])
            }
        }
        let store = makeStore(core)
        store.select("b1")
        let conv = store.conversation(for: "b1")
        await store.refresh()
        XCTAssertEqual(store.bot("b1")?.unreadCount, 3)
        XCTAssertEqual(store.bot("b1")?.readSeq, 1)

        // Becoming active immediately clears main unread optimistically while preserving topic unread.
        failRead = true
        conv.isActive = true
        XCTAssertEqual(store.bot("b1")?.unreadCount, 1)
        XCTAssertEqual(store.bot("b1")?.readSeq, 3)

        // After the failed read finishes, the next authoritative state refresh restores server counts.
        try await waitUntil { core.recorded("/api/agents/read").count == 1 }
        try await Task.sleep(for: .milliseconds(30))
        conv.isActive = false
        await store.refresh()
        XCTAssertEqual(store.bot("b1")?.unreadCount, 3)
        XCTAssertEqual(store.bot("b1")?.readSeq, 1)

        // Foreground resume retries markReadIfNeeded() even when isActive was already true after a transient failure.
        conv.isActive = true
        try await waitUntil { core.recorded("/api/agents/read").count == 2 }
        try await Task.sleep(for: .milliseconds(30))
        failRead = false
        store.start()
        store.handleForegroundResume(fromBackground: false)
        XCTAssertEqual(store.bot("b1")?.unreadCount, 1)
        XCTAssertEqual(store.bot("b1")?.readSeq, 3)
        try await waitUntil { core.recorded("/api/agents/read").count >= 3 }
        store.stop()
    }

    func waitUntil(_ condition: @escaping @MainActor () -> Bool) async throws {
        for _ in 0..<200 { if condition() { return }; try await Task.sleep(for: .milliseconds(10)) }
        XCTFail("timeout")
    }
}
