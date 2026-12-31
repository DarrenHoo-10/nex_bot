import XCTest
@testable import NexClientKit

@MainActor
final class GroupBoardTests: XCTestCase {
    func testDecodesListResponseAndToleratesFutureValues() throws {
        let json = #"""
        {
          "boardSeq": 7,
          "entries": [
            {
              "id": "e1",
              "kind": "decision",
              "summary": "统一走 camelCase 协议",
              "status": "open",
              "authorId": "owner",
              "assigneeId": null,
              "version": 2,
              "updatedSeq": 7,
              "updatedAt": 1760000000000,
              "leaseUntil": null,
              "refs": [
                {"kind": "message", "id": "m1"},
                {"kind": "url", "id": "https://example.com/spec"},
                {"kind": "", "id": "bad"}
              ]
            },
            {
              "id": "e2",
              "kind": "futureKind",
              "summary": "未知类型仍可显示",
              "status": "futureStatus",
              "authorId": "bot-1",
              "version": 1,
              "updatedSeq": 5,
              "updatedAt": 1759999000000
            },
            {"id": "", "kind": "task"}
          ],
          "works": [
            {"id": "w1", "title": "**接口对齐**", "goal": "统一请求", "status": "waiting", "updatedAt": 1760000000000},
            {"id": "w2", "title": ""},
            {"id": "w3", "title": "未来工作", "status": "future", "goal": null, "updatedAt": {}},
            {"id": "", "title": "ignored"}
          ],
          "deletedIds": ["old-1"],
          "reset": false
        }
        """#
        let page = try JSONDecoder().decode(GroupBoardListResponse.self, from: Data(json.utf8))
        XCTAssertEqual(page.boardSeq, 7)
        XCTAssertEqual(page.entries.count, 2)
        XCTAssertEqual(page.entries[0].kind, .decision)
        XCTAssertEqual(page.entries[0].status, .open)
        XCTAssertEqual(page.entries[0].refs.count, 2)
        XCTAssertEqual(page.entries[0].refs[1].displayLabel(), "example.com")
        XCTAssertNil(page.entries[1].kind)
        XCTAssertEqual(page.entries[1].kindLabel(), "futureKind")
        XCTAssertNil(page.entries[1].status)
        XCTAssertEqual(page.entries[1].statusLabel(), "futureStatus")
        XCTAssertEqual(page.works?.map(\.id), ["w1", "w2", "w3"])
        XCTAssertEqual(page.works?[0].displayTitle(), "接口对齐")
        XCTAssertEqual(page.works?[0].goal, "统一请求")
        XCTAssertEqual(page.works?[0].updatedAt, 1_760_000_000_000)
        XCTAssertEqual(page.works?[0].status, .waiting)
        XCTAssertEqual(page.works?[0].optionTitle(), "等待 · 接口对齐")
        XCTAssertEqual(page.works?[0].optionTitle(labels: .en), "Waiting · 接口对齐")
        XCTAssertNil(page.works?[1].status)
        XCTAssertEqual(page.works?[1].optionTitle(), "工作 w2")
        XCTAssertNil(page.works?[2].status)
        XCTAssertEqual(page.works?[2].optionTitle(), "未来工作")
        XCTAssertEqual(page.deletedIds, ["old-1"])
        XCTAssertFalse(page.reset)
    }

    func testExplicitWorkIsReservedForOneSendAndSurvivesRetry() {
        let work = GroupBoardWork(id: "w1", title: "交付", status: .waiting)
        var choice = GroupWorkSelection()
        var first: Row = ["groupId": "g1", "clientId": "c1", "content": "继续"]
        XCTAssertNil(choice.reserve(in: &first))
        choice.select(GroupBoardWork(id: "old-root", title: "旧版"), groupID: "g1")
        XCTAssertNil(choice.reserve(in: &first))
        XCTAssertNil(first["workId"])

        choice.select(work, groupID: "g1")
        var other: Row = ["groupId": "g2", "clientId": "c2"]
        var discussion: Row = ["groupId": "g1", "clientId": "c3", "discuss": "opinion"]
        XCTAssertNil(choice.reserve(in: &other))
        XCTAssertNil(choice.reserve(in: &discussion))
        XCTAssertNil(other["workId"])
        XCTAssertNil(discussion["workId"])
        XCTAssertEqual(choice.reserve(in: &first), work)
        XCTAssertEqual(first, ["groupId": "g1", "clientId": "c1", "content": "继续", "workId": "w1"])
        var second: Row = ["groupId": "g1", "clientId": "c4"]
        XCTAssertNil(choice.reserve(in: &second))
        XCTAssertNil(second["workId"])

        choice.setSending(false, clientID: "c1")
        XCTAssertEqual(choice.next(in: "g1"), work)
        choice.setSending(true, clientID: "c1")
        XCTAssertNil(choice.next(in: "g1"))
        choice.acknowledge(clientID: "c1")
        XCTAssertNil(choice.reserve(in: &second))
        choice.select(work, groupID: "g1")
        XCTAssertEqual(choice.reserve(in: &second), work)
        choice.select(work, groupID: "g1")
        choice.acknowledge(clientID: "c4")
        XCTAssertEqual(choice.next(in: "g1"), work, "The previous receipt must not clear a fresh pick")
        choice = GroupWorkSelection()
        XCTAssertNil(choice.next(in: "g1"))
    }

    func testScopeAndActionRequestPayloads() {
        let groupFields = GroupBoardTarget.group.scopeFields(groupID: "g1")
        XCTAssertEqual(groupFields["groupId"], .string("g1"))
        XCTAssertEqual(groupFields["scope"], .string("group"))
        XCTAssertNil(groupFields["workId"])

        let workFields = GroupBoardTarget.work("w1").scopeFields(groupID: "g1")
        XCTAssertEqual(workFields["scope"], .string("work"))
        XCTAssertEqual(workFields["workId"], .string("w1"))

        let postBody = GroupBoardWriteAction.post(kind: .task, summary: "补单测")
            .body(groupID: "g1", target: .group, clientID: "cid-1")
        XCTAssertEqual(postBody["action"], .string("post"))
        XCTAssertEqual(postBody["kind"], .string("task"))
        XCTAssertEqual(postBody["summary"], .string("补单测"))
        XCTAssertEqual(postBody["clientId"], .string("cid-1"))
        XCTAssertNil(postBody["supersedesId"])
        XCTAssertNil(postBody["expectedVersion"])
        XCTAssertNil(postBody["workId"])

        let supersedeBody = GroupBoardWriteAction.post(
            kind: .decision,
            summary: "改用新方案",
            supersedes: .init(entryID: "e0", expectedVersion: 2)
        ).body(groupID: "g1", target: .group, clientID: "cid-1b")
        XCTAssertEqual(supersedeBody["action"], .string("post"))
        XCTAssertEqual(supersedeBody["supersedesId"], .string("e0"))
        XCTAssertEqual(supersedeBody["expectedVersion"], .number(2))

        let claimBody = GroupBoardWriteAction.claim(entryID: "e1", expectedVersion: 2, leaseMinutes: 15)
            .body(groupID: "g1", target: .group, clientID: "cid-c")
        XCTAssertEqual(claimBody["action"], .string("claim"))
        XCTAssertEqual(claimBody["expectedVersion"], .number(2))
        XCTAssertEqual(claimBody["leaseMinutes"], .number(15))

        let renewBody = GroupBoardWriteAction.renew(entryID: "e1", expectedVersion: 3, leaseMinutes: 30)
            .body(groupID: "g1", target: .group, clientID: "cid-r")
        XCTAssertEqual(renewBody["action"], .string("renew"))
        XCTAssertEqual(renewBody["expectedVersion"], .number(3))
        XCTAssertEqual(renewBody["leaseMinutes"], .number(30))

        let updateBody = GroupBoardWriteAction.update(entryID: "e1", expectedVersion: 3, summary: "已修改")
            .body(groupID: "g1", target: .work("w1"), clientID: "cid-2")
        XCTAssertEqual(updateBody["action"], .string("update"))
        XCTAssertEqual(updateBody["scope"], .string("work"))
        XCTAssertEqual(updateBody["workId"], .string("w1"))
        XCTAssertEqual(updateBody["entryId"], .string("e1"))
        XCTAssertEqual(updateBody["expectedVersion"], .number(3))
        XCTAssertEqual(updateBody["summary"], .string("已修改"))

        let resolveBody = GroupBoardWriteAction.resolve(entryID: "e1", expectedVersion: 4, status: .done)
            .body(groupID: "g1", target: .group, clientID: "cid-3")
        XCTAssertEqual(resolveBody["action"], .string("resolve"))
        XCTAssertEqual(resolveBody["status"], .string("done"))
        XCTAssertEqual(resolveBody["expectedVersion"], .number(4))

        let deleteBody = GroupBoardWriteAction.delete(entryID: "e1", expectedVersion: 5)
            .body(groupID: "g1", target: .group, clientID: "cid-4")
        XCTAssertEqual(deleteBody["action"], .string("delete"))
        XCTAssertEqual(deleteBody["entryId"], .string("e1"))
        XCTAssertEqual(deleteBody["expectedVersion"], .number(5))
    }

    func testMutationKeyReusesAcrossIdenticalRetriesAndRotatesOnResetOrChange() {
        var key = GroupBoardMutationKey()
        var seq = 0
        let makeID: () -> String = {
            seq += 1
            return "op-\(seq)"
        }
        let first = key.clientID(for: "sig-a", makeID: makeID)
        XCTAssertEqual(first, "op-1")
        XCTAssertEqual(key.clientID(for: "sig-a", makeID: makeID), "op-1")
        XCTAssertEqual(key.clientID(for: "sig-b", makeID: makeID), "op-2")
        key.reset()
        XCTAssertEqual(key.clientID(for: "sig-b", makeID: makeID), "op-3")
    }

    func testValidationUrlSafetyAndLabels() {
        XCTAssertEqual(GroupBoard.maxSummaryLength, 300)
        XCTAssertNil(GroupBoard.validatedSummary("   \n "))
        XCTAssertEqual(GroupBoard.validatedSummary("  任务内容  "), "任务内容")
        XCTAssertNil(GroupBoard.validatedSummary(String(repeating: "a", count: 301)))
        XCTAssertNotNil(GroupBoard.validatedSummary(String(repeating: "字", count: 300)))

        XCTAssertEqual(GroupBoard.safeExternalURL("https://example.com/a")?.absoluteString, "https://example.com/a")
        XCTAssertNil(GroupBoard.safeExternalURL("javascript:alert(1)"))
        XCTAssertNil(GroupBoard.safeExternalURL("file:///etc/passwd"))
        XCTAssertNil(GroupBoard.safeExternalURL("https://user:pass@example.com/a"))

        XCTAssertEqual(GroupBoardLabels.forLanguage("zh-CN").title, "状态板")
        XCTAssertEqual(GroupBoardLabels.forLanguage("en-US").title, "Status board")
        XCTAssertEqual(GroupBoardLabels.forLanguage(nil).title, "状态板")

        let now = Date(timeIntervalSince1970: 1_760_000_000)
        XCTAssertEqual(GroupBoard.formatLeaseRemaining(now.timeIntervalSince1970 * 1000 - 1000, now: now), "租约已到期")
        XCTAssertEqual(GroupBoard.formatLeaseRemaining(now.timeIntervalSince1970 * 1000 + 30_000, now: now), "即将到期")
        XCTAssertEqual(GroupBoard.formatLeaseRemaining(now.timeIntervalSince1970 * 1000 + 600_000, now: now), "剩余 10 分钟")
    }

    func testOlderCoreUnsupportedVersusDomain404() {
        let generic404 = CoreClient.httpError(status: 404, data: Data(#"{"error":"Not Found"}"#.utf8))
        XCTAssertTrue(GroupBoard.isUnsupportedError(generic404, scope: .group, knownSupported: false))
        XCTAssertFalse(GroupBoard.isUnsupportedError(generic404, scope: .group, knownSupported: true))

        let method405 = CoreClient.httpError(status: 405, data: Data())
        XCTAssertTrue(GroupBoard.isUnsupportedError(method405, scope: .group, knownSupported: false))

        let missingWork404 = CoreClient.httpError(status: 404, data: Data(#"{"error":"本群工作不存在"}"#.utf8))
        XCTAssertFalse(GroupBoard.isUnsupportedError(missingWork404, scope: .work, knownSupported: false))
        XCTAssertTrue(GroupBoard.isNotFoundError(missingWork404, scope: .work, knownSupported: false))
    }

    func testStoreLoadScopeSwitchAndMutations() async {
        final class Backend: @unchecked Sendable {
            private let lock = NSLock()
            var boardSeq = 1
            var retractedWorks: Set<String> = []
            var groupEntries: [[String: Any]] = [[
                "id": "e1", "kind": "task", "summary": "初版任务", "status": "open",
                "authorId": "owner", "assigneeId": NSNull(), "version": 1,
                "updatedSeq": 1, "updatedAt": 1_760_000_000_000, "refs": [],
            ]]
            var workEntries: [[String: Any]] = [[
                "id": "we1", "kind": "blocker", "summary": "工作阻塞", "status": "open",
                "authorId": "bot-1", "assigneeId": NSNull(), "version": 1,
                "updatedSeq": 2, "updatedAt": 1_760_000_001_000, "refs": [],
            ]]

            func retractWork(_ id: String) {
                lock.lock()
                defer { lock.unlock() }
                retractedWorks.insert(id)
            }

            func handle(_ req: RecordedRequest) -> StubResponse {
                lock.lock()
                defer { lock.unlock() }
                let body = req.json
                let scope = body["scope"] as? String ?? "group"
                if req.path == "/api/groups/board/list" {
                    if scope == "work" {
                        let workID = body["workId"] as? String ?? ""
                        if workID == "missing" || retractedWorks.contains(workID) {
                            return .json(["error": "本群工作不存在"], status: 404)
                        }
                        return .json(["boardSeq": boardSeq, "entries": workEntries])
                    }
                    let includeClosed = body["includeClosed"] as? Bool ?? false
                    let visible = includeClosed
                        ? groupEntries
                        : groupEntries.filter { ["open", "claimed"].contains($0["status"] as? String ?? "") }
                    return .json([
                        "boardSeq": boardSeq,
                        "entries": visible,
                        "works": [["id": "w1", "title": "首个工作"]],
                    ])
                }
                if req.path == "/api/groups/board/write" {
                    let action = body["action"] as? String ?? ""
                    boardSeq += 1
                    switch action {
                    case "post":
                        let entry: [String: Any] = [
                            "id": "e2",
                            "kind": body["kind"] as? String ?? "task",
                            "summary": body["summary"] as? String ?? "",
                            "status": "open",
                            "authorId": "owner",
                            "assigneeId": NSNull(),
                            "version": 1,
                            "updatedSeq": boardSeq,
                            "updatedAt": 1_760_000_002_000,
                            "refs": [],
                        ]
                        groupEntries.insert(entry, at: 0)
                        return .json(["boardSeq": boardSeq, "entry": entry])
                    case "update":
                        let expected = body["expectedVersion"] as? Int ?? 0
                        guard let idx = groupEntries.firstIndex(where: { ($0["id"] as? String) == (body["entryId"] as? String) }) else {
                            return .json(["error": "not found"], status: 404)
                        }
                        let currentVersion = groupEntries[idx]["version"] as? Int ?? 0
                        if expected != currentVersion {
                            return .json(["error": "conflict"], status: 409)
                        }
                        groupEntries[idx]["summary"] = body["summary"] as? String ?? ""
                        groupEntries[idx]["version"] = currentVersion + 1
                        groupEntries[idx]["updatedSeq"] = boardSeq
                        return .json(["boardSeq": boardSeq, "entry": groupEntries[idx]])
                    case "resolve":
                        guard let idx = groupEntries.firstIndex(where: { ($0["id"] as? String) == (body["entryId"] as? String) }) else {
                            return .json(["error": "not found"], status: 404)
                        }
                        groupEntries[idx]["status"] = body["status"] as? String ?? "done"
                        groupEntries[idx]["version"] = (groupEntries[idx]["version"] as? Int ?? 1) + 1
                        groupEntries[idx]["updatedSeq"] = boardSeq
                        return .json(["boardSeq": boardSeq, "entry": groupEntries[idx]])
                    case "delete":
                        guard let idx = groupEntries.firstIndex(where: { ($0["id"] as? String) == (body["entryId"] as? String) }) else {
                            return .json(["error": "not found"], status: 404)
                        }
                        groupEntries.remove(at: idx)
                        return .json(["boardSeq": boardSeq])
                    default:
                        return .json(["error": "invalid"], status: 400)
                    }
                }
                return .json(["error": "unhandled"], status: 500)
            }
        }

        let core = StubCore()
        let backend = Backend()
        core.handle { @Sendable request in backend.handle(request) }
        let client = core.client()
        let store = GroupBoardStore(groupID: "g1")

        // Initial group board load captures entries and works.
        await store.load(client: client, explicit: true)
        XCTAssertTrue(store.knownSupported)
        XCTAssertFalse(store.unsupported)
        XCTAssertEqual(store.entries.map(\.id), ["e1"])
        XCTAssertEqual(store.works.map(\.id), ["w1"])

        // Create entry.
        let created = await store.write(client: client, action: .post(kind: .decision, summary: "采用方案 A"))
        if case .succeeded(let entry) = created {
            XCTAssertEqual(entry?.id, "e2")
            XCTAssertEqual(entry?.kind, .decision)
        } else {
            XCTFail("Expected post to succeed")
        }
        XCTAssertEqual(store.entries.map(\.id), ["e2", "e1"])

        // Stale expectedVersion triggers 409 conflict and auto-refresh.
        let conflict = await store.write(
            client: client,
            action: .update(entryID: "e1", expectedVersion: 99, summary: "过期修改")
        )
        XCTAssertEqual(conflict, .conflict)
        XCTAssertEqual(store.actionError, store.labels.conflictRefreshed)

        // Resolve hides entry when includeClosed == false.
        let resolved = await store.write(
            client: client,
            action: .resolve(entryID: "e1", expectedVersion: 1, status: .done)
        )
        if case .succeeded = resolved {} else { XCTFail("Expected resolve to succeed") }
        XCTAssertEqual(store.entries.map(\.id), ["e2"])

        // Delete removes entry.
        let deleted = await store.write(client: client, action: .delete(entryID: "e2", expectedVersion: 1))
        if case .succeeded = deleted {} else { XCTFail("Expected delete to succeed") }
        XCTAssertTrue(store.entries.isEmpty)

        // Switch to work board preserves cached works list, then 404 clears retracted entries/title/loaded flag.
        store.selectTarget(.work("w1"))
        await store.load(client: client, explicit: true)
        XCTAssertTrue(store.hasLoadedCurrentScope)
        XCTAssertEqual(store.entries.map(\.id), ["we1"])
        XCTAssertEqual(store.works.map(\.id), ["w1"])
        XCTAssertEqual(store.currentScopeTitle, "首个工作")
        await store.updateWork(client: client, workID: "w1", status: .active)
        XCTAssertTrue(core.recorded("/api/groups/work").isEmpty)

        backend.retractWork("w1")
        await store.load(client: client, explicit: true)
        XCTAssertTrue(store.missingWork)
        XCTAssertFalse(store.unsupported)
        XCTAssertFalse(store.hasLoadedCurrentScope)
        XCTAssertTrue(store.entries.isEmpty)
        XCTAssertTrue(store.works.isEmpty)
        XCTAssertEqual(store.currentScopeTitle, "工作 w1")
        XCTAssertEqual(store.loadError, "本群工作不存在")
    }

    func testStoreIdempotencyKeyReusedOnTransientRetryAndRotatedForDifferentActions() async {
        final class RetryBackend: @unchecked Sendable {
            private let lock = NSLock()
            var failNext = true
            var boardSeq = 0

            func setFailNext(_ value: Bool) {
                lock.lock()
                defer { lock.unlock() }
                failNext = value
            }

            func handle(_ req: RecordedRequest) -> StubResponse {
                lock.lock()
                defer { lock.unlock() }
                if req.path == "/api/groups/board/list" {
                    return .json(["boardSeq": boardSeq, "entries": []])
                }
                if req.path == "/api/groups/board/write" {
                    if failNext {
                        failNext = false
                        return .json(["error": "temporary"], status: 503)
                    }
                    boardSeq += 1
                    let body = req.json
                    let entry: [String: Any] = [
                        "id": "e\(boardSeq)",
                        "kind": body["kind"] as? String ?? "task",
                        "summary": body["summary"] as? String ?? "",
                        "status": "open",
                        "authorId": "owner",
                        "assigneeId": NSNull(),
                        "version": 1,
                        "updatedSeq": boardSeq,
                        "updatedAt": 1_760_000_000_000 + boardSeq,
                        "refs": [],
                    ]
                    return .json(["boardSeq": boardSeq, "entry": entry])
                }
                return .json(["error": "unhandled"], status: 500)
            }
        }

        let core = StubCore()
        let backend = RetryBackend()
        core.handle { @Sendable request in backend.handle(request) }
        let client = core.client()
        let store = GroupBoardStore(groupID: "g1")

        // 1) Transient 503 fails, retry of the exact same write reuses clientId.
        let first = await store.write(client: client, action: .post(kind: .task, summary: "a|b"))
        XCTAssertEqual(first, .failed)
        let retry = await store.write(client: client, action: .post(kind: .task, summary: "a|b"))
        if case .succeeded = retry {} else { XCTFail("Expected retry to succeed") }

        // 2) Subsequent identical post after success rotates clientId.
        let second = await store.write(client: client, action: .post(kind: .task, summary: "a|b"))
        if case .succeeded = second {} else { XCTFail("Expected second post to succeed") }

        // 3) Failed write immediately followed by a DIFFERENT write gets a distinct clientId.
        backend.setFailNext(true)
        let failedOther = await store.write(client: client, action: .post(kind: .task, summary: "a|b"))
        XCTAssertEqual(failedOther, .failed)
        let differentAfterFail = await store.write(client: client, action: .post(kind: .finding, summary: "a|b"))
        if case .succeeded = differentAfterFail {} else { XCTFail("Expected different write to succeed") }

        let writes = core.recorded("/api/groups/board/write")
        XCTAssertEqual(writes.count, 5)
        let cids = writes.compactMap { $0.json["clientId"] as? String }
        XCTAssertEqual(cids.count, 5)
        XCTAssertEqual(cids[0], cids[1], "failed transient retry must reuse clientId")
        XCTAssertNotEqual(cids[1], cids[2], "new write after success must rotate clientId")
        XCTAssertNotEqual(cids[3], cids[4], "different write after failure must rotate clientId")
    }

    private func loadWork(_ core: StubCore, store: GroupBoardStore, status: String = "idle") async {
        core.handle { @Sendable req in
            guard req.path == "/api/groups/board/list" else { return .json(["error": "unexpected"], status: 400) }
            if req.json["scope"] as? String == "work" {
                return .json(["entries": [], "boardSeq": 5])
            }
            return .json([
                "entries": [], "boardSeq": 10,
                "works": [["id": "w1", "title": "目标", "status": status]],
            ])
        }
        await store.load(client: core.client(), explicit: true)
        store.selectTarget(.work("w1"))
        await store.load(client: core.client(), explicit: true)
    }

    func testWorkStatusUsesOwnerEndpointAndReceiptsWithoutChangingBoard() async throws {
        let core = StubCore()
        let client = core.client()
        let store = GroupBoardStore(groupID: "g1")
        await loadWork(core, store: store)
        XCTAssertEqual(store.currentWork?.status, .idle)
        XCTAssertEqual(GroupWorkStatus.ownerChoices, [.active, .waiting, .completed, .archived])
        await store.updateWork(client: client, workID: "w1", status: .idle)
        await store.updateWork(client: client, workID: "other", status: .active)
        XCTAssertTrue(core.recorded("/api/groups/work").isEmpty)

        core.handle { @Sendable _ in .json(["error": "temporary"], status: 503) }
        await store.updateWork(client: client, workID: "w1", status: .active)
        XCTAssertFalse(store.actionError.isEmpty)
        XCTAssertEqual(store.currentWork?.status, .idle)
        core.handle { @Sendable _ in .json(["ok": true, "workId": "w1"]) }
        await store.updateWork(client: client, workID: "w1", status: .active)
        XCTAssertEqual(store.currentWork?.status, .active)
        XCTAssertTrue(store.actionError.isEmpty)
        await store.updateWork(client: client, workID: "w1", status: .idle)
        await store.updateWork(client: client, workID: "w1", status: .active)
        await store.updateWork(client: client, workID: "w1", status: .archived)
        XCTAssertEqual(store.currentWork?.status, .archived)
        XCTAssertEqual(store.boardSeq, 5)
        XCTAssertEqual(store.target, .work("w1"))
        XCTAssertFalse(store.isMutating)
        let writes = core.recorded("/api/groups/work")
        XCTAssertEqual(writes.count, 3)
        let first = try XCTUnwrap(writes.first)
        let id = try XCTUnwrap(first.json["clientId"] as? String)
        XCTAssertFalse(id.isEmpty)
        XCTAssertEqual(first.method, "POST")
        XCTAssertEqual(first.json as? [String: String], [
            "groupId": "g1", "action": "update", "workId": "w1", "status": "active", "clientId": id,
        ])
        XCTAssertEqual(writes.dropFirst().first?.json["clientId"] as? String, id)
        XCTAssertNotEqual(writes.last?.json["clientId"] as? String, id)
        XCTAssertEqual(writes.last?.json["status"] as? String, "archived")
        XCTAssertTrue(core.recorded("/api/groups/board/write").isEmpty)
    }

    private nonisolated static func waitFor(_ signal: XCTestExpectation) async {
        let result = await XCTWaiter.fulfillment(of: [signal], timeout: 3)
        XCTAssertEqual(result, .completed)
    }

    func testDelayedGroupSnapshotCannotUndoWorkUpdate() async {
        let core = StubCore()
        let store = GroupBoardStore(groupID: "g1")
        await loadWork(core, store: store)
        let started = XCTestExpectation(description: "refreshing work metadata")
        let gate = AsyncStream<Void>.makeStream()
        defer { gate.continuation.finish() }
        core.handle { @Sendable req in
            if req.path == "/api/groups/work" { return .json(["ok": true, "workId": "w1"]) }
            if req.json["scope"] as? String == "work" { return .json(["boardSeq": 6, "entries": []]) }
            var response = StubResponse.json([
                "boardSeq": 11, "entries": [], "works": [["id": "w1", "status": "idle"]],
            ])
            response.release = gate.stream
            started.fulfill()
            return response
        }
        let refresh = Task { await store.load(client: core.client(), explicit: true) }
        await Self.waitFor(started)
        await store.updateWork(client: core.client(), workID: "w1", status: .waiting)
        gate.continuation.finish()
        await refresh.value
        XCTAssertEqual(store.currentWork?.status, .waiting)
        XCTAssertEqual(store.boardSeq, 6)
        XCTAssertFalse(store.refreshing)
    }

    func testFailedWorkUpdateKeepsBoardAvailableAndResetIgnoresLateReceipt() async {
        let core = StubCore()
        let store = GroupBoardStore(groupID: "g1")
        await loadWork(core, store: store)
        core.handle { @Sendable _ in .json(["ok": true, "workId": "another"]) }
        await store.updateWork(client: core.client(), workID: "w1", status: .waiting)
        XCTAssertFalse(store.actionError.isEmpty)
        XCTAssertEqual(store.currentWork?.status, .idle)
        core.handle { @Sendable _ in .json(["error": "Not Found"], status: 404) }
        await store.updateWork(client: core.client(), workID: "w1", status: .completed)
        XCTAssertEqual(store.actionError, store.labels.workUnsupported)
        XCTAssertFalse(store.unsupported)
        XCTAssertTrue(store.hasLoadedCurrentScope)

        let started = XCTestExpectation(description: "work status update reached Core")
        let gate = AsyncStream<Void>.makeStream()
        defer { gate.continuation.finish() }
        core.handle { @Sendable _ in
            var response = StubResponse.json(["ok": true, "workId": "w1"])
            response.release = gate.stream
            started.fulfill()
            return response
        }
        let pending = Task { await store.updateWork(client: core.client(), workID: "w1", status: .active) }
        await Self.waitFor(started)
        XCTAssertTrue(store.isMutating)
        store.selectTarget(.group)
        XCTAssertEqual(store.target, .work("w1"))
        store.reset(groupID: "g2")
        await loadWork(core, store: store, status: "waiting")
        gate.continuation.finish()
        await pending.value
        XCTAssertEqual(store.groupID, "g2")
        XCTAssertEqual(store.currentWork?.status, .waiting)
        XCTAssertFalse(store.isMutating)
        XCTAssertTrue(store.actionError.isEmpty)
    }

    func testStoreMarksOlderCoreUnsupportedAndStopsPolling() async {
        let core = StubCore()
        core.handle { @Sendable _ in .json(["error": "Not Found"], status: 404) }
        let store = GroupBoardStore(groupID: "g1")
        await store.load(client: core.client(), explicit: true)
        XCTAssertTrue(store.unsupported)
        XCTAssertTrue(store.pollingPaused)
        XCTAssertTrue(store.loadError.isEmpty)
        XCTAssertEqual(core.recorded("/api/groups/board/list").count, 1)

        // Non-explicit poll does not spam older Core.
        await store.load(client: core.client(), explicit: false)
        XCTAssertEqual(core.recorded("/api/groups/board/list").count, 1)
    }
}
