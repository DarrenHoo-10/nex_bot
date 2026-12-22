import XCTest
@testable import NexClientKit

/// The phone opens with its saved login and shows the contact list first; see ``AppModel/resumesFromSavedLogin``.
@MainActor
final class PhoneLaunchTests: XCTestCase {
    private let timing = SyncTiming(debounce: 0.01, fallbackInterval: 100, backoff: Backoff(initial: 0.01, maximum: 0.01))

    private func model(_ core: StubCore, expiresAt: Double = 9_999_999_999_999) -> (AppModel, InMemoryCredentialStore) {
        let store = InMemoryCredentialStore(StoredCredential(origin: core.origin.string, name: "iPhone", token: "OLD", coreId: coreID,
                                                             sessionId: UUID().uuidString, expiresAt: expiresAt))
        let model = AppModel(options: LaunchOptions(), store: store, session: core.session, deviceName: "iPhone", timing: timing)
        model.resumesFromSavedLogin = true
        model.opensOnDirectory = true
        return (model, store)
    }

    private func wait(_ condition: () -> Bool) async throws {
        for _ in 0..<400 where !condition() { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertTrue(condition())
    }

    private func respond(state: StubResponse) -> (RecordedRequest) -> StubResponse {
        { r in
            switch r.path {
            case "/api/state": state
            case "/api/session": .json(["authenticated": true, "coreId": coreID, "sessionId": "s", "expiresAt": 9_999_999_999_999])
            case "/api/events": .text("")
            default: .json(["ok": true])
            }
        }
    }

    func testSavedLoginOpensWithoutTheSessionRoundTrip() async throws {
        let core = StubCore(); core.handle(respond(state: .json(stateJSON())))
        let (model, _) = model(core)
        await model.start()
        XCTAssertEqual(model.phase, .connected)
        try await wait { model.workspace?.state != nil }
        XCTAssertTrue(core.recorded("/api/session").isEmpty)
        XCTAssertEqual(core.recorded("/api/state").first?.headers["Authorization"], "Bearer OLD")
        XCTAssertEqual(model.workspace?.firstCreatedBotID, "b1")
        await model.logout()
    }

    func testRevokedLoginStillEndsAtTheLoginPage() async throws {
        let core = StubCore(); core.handle(respond(state: .json(["error": "Unauthorized"], status: 401)))
        let (model, store) = model(core)
        await model.start()
        try await wait { model.phase != .connected }
        XCTAssertEqual(model.phase, .loggedOut(error: WorkspaceStore.expiredMessage))
        XCTAssertNil(model.workspace)
        try await wait { (try? store.load()) == nil }
    }

    func testAnotherCoreBehindTheSameAddressEndsTheLogin() async throws {
        let core = StubCore(); core.handle(respond(state: .json(stateJSON(sync: syncJSON(core: "another-core")))))
        let (model, _) = model(core)
        await model.start()
        try await wait { model.phase != .connected }
        XCTAssertEqual(model.phase, .loggedOut(error: "Core 身份已变化，请重新登录"))
    }

    func testExpiredRecordAsksCoreFirst() async throws {
        let core = StubCore(); core.handle(respond(state: .json(stateJSON())))
        let (model, _) = model(core, expiresAt: 1)
        await model.start()
        XCTAssertEqual(core.recorded("/api/session").count, 1)
        XCTAssertEqual(model.phase, .connected)
        await model.logout()
    }

    /// Tapping a contact selects it behind the list, then the chat appears: one snapshot, for the chat.
    func testOpeningAChatFromTheListAsksOnce() async throws {
        let core = StubCore(); core.handle(respond(state: .json(stateJSON())))
        let store = WorkspaceStore(client: core.client(), timing: timing, chatVisible: false)
        store.start()
        try await wait { store.state != nil }
        let before = core.recorded("/api/state").count
        store.select("b1")
        try await Task.sleep(for: .milliseconds(60))
        XCTAssertEqual(core.recorded("/api/state").count, before, "nothing depends on the selection behind another page")
        store.setChatVisible(true)
        try await wait { core.recorded("/api/state").count > before }
        try await Task.sleep(for: .milliseconds(80))
        let requests = core.recorded("/api/state").dropFirst(before)
        XCTAssertEqual(requests.count, 1)
        XCTAssertTrue(requests.first?.query.contains("bot=b1") == true)
        store.stop()
    }

    /// A page change makes the request in flight useless; the next one must not wait for its answer.
    func testAPageChangeReplacesTheRequestInFlight() async throws {
        let core = StubCore()
        core.handle { r in
            switch r.path {
            case "/api/state": .json(stateJSON(), delay: r.query.contains("page=chat") ? 0 : 5)
            case "/api/events": .text("")
            case "/api/agents/messages": .json(feedJSON([1, 2]))
            default: .json(["ok": true])
            }
        }
        let store = WorkspaceStore(client: core.client(), timing: timing, chatVisible: false)
        store.start(); store.select("b1")
        try await wait { !core.recorded("/api/state").isEmpty }
        store.setChatVisible(true)
        try await wait { store.state != nil }
        store.stop()
    }

    func testHistoryIsPreparedBeforeItIsPublished() async throws {
        actor Prepared { var contents: [String] = []; func add(_ next: [String]) { contents += next } }
        let core = StubCore(), prepared = Prepared()
        core.handle { r in
            switch r.path {
            case "/api/state": .json(stateJSON())
            case "/api/agents/messages": .json(feedJSON([1, 2, 3]))
            default: .json(["ok": true])
            }
        }
        let store = WorkspaceStore(client: core.client(), timing: timing)
        store.prepareMessages = { await prepared.add($0.map(\.content)) }
        store.select("b1")
        await store.refresh()
        XCTAssertEqual(store.conversation(for: "b1").messages.count, 3)
        let contents = await prepared.contents
        XCTAssertEqual(contents, ["msg 1", "msg 2", "msg 3"])
    }

    func testMostRecentSessionsMatchAFullSort() {
        let sessions = (0..<200).map { index -> CliSession in
            var session = CliSession(key: "d:\(index)", deviceId: "d", hidden: index % 7 == 0, archived: false, online: true, engine: .claude,
                                     nativeId: "s\(index)", cwd: "/", title: "t", state: .idle)
            session.lastActivityAt = (index * 7919) % 97
            return session
        }
        let expected = sessions.filter { !$0.hidden }
            .sorted { $0.lastActivityAt != $1.lastActivityAt ? $0.lastActivityAt > $1.lastActivityAt : $0.key < $1.key }.prefix(20).map(\.key)
        XCTAssertEqual(CliAgentsModel.mostRecent(sessions, limit: 20) { !$0.hidden }.map(\.key), expected)
        XCTAssertEqual(CliAgentsModel.mostRecent([], limit: 20) { _ in true }, [])
    }

    func testPinnedGroupsKeepServerOrder() throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: "PhoneLaunchTests.\(UUID().uuidString)"))
        let preferences = ContactPreferences(defaults: defaults)
        let bots = ["a", "b", "c", "d"].map { Bot(row: ["id": .string($0), "name": .string($0)]) }
        XCTAssertEqual(preferences.groups(of: bots).rest.map(\.id), ["a", "b", "c", "d"])
        preferences.togglePin("d"); preferences.togglePin("b")
        XCTAssertEqual(preferences.groups(of: bots).pinned.map(\.id), ["b", "d"])
        XCTAssertEqual(preferences.groups(of: bots).rest.map(\.id), ["a", "c"])
    }
}
