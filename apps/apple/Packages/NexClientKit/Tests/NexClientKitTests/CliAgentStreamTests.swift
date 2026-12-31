import XCTest
@testable import NexClientKit

// The WebSocket client, the terminal controller and the Agent model, on a fake socket and a stub Core.

final class FakeSocket: CliSocket, @unchecked Sendable {
    private let lock = NSLock()
    private var sentMessages: [CliSocketMessage] = []
    private var queue: [Result<CliSocketMessage, Error>] = []
    private var waiter: CheckedContinuation<CliSocketMessage, Error>?
    private var dead = false
    private var code = 0
    private var cancelledFlag = false
    let failOpen: Bool

    init(failOpen: Bool = false) { self.failOpen = failOpen }

    func resume() {}
    func opened() async throws { if failOpen { throw URLError(.cannotConnectToHost) } }
    func send(_ message: CliSocketMessage) { lock.withLock { sentMessages.append(message) } }

    func receive() async throws -> CliSocketMessage {
        try await withCheckedThrowingContinuation { (c: CheckedContinuation<CliSocketMessage, Error>) in
            lock.lock()
            if !queue.isEmpty { let r = queue.removeFirst(); lock.unlock(); c.resume(with: r) }
            else if dead { lock.unlock(); c.resume(throwing: URLError(.networkConnectionLost)) }
            else { waiter = c; lock.unlock() }
        }
    }

    func cancel() { lock.withLock { cancelledFlag = true }; finish(code: nil) }
    var closeCode: Int { lock.withLock { code } }
    var cancelled: Bool { lock.withLock { cancelledFlag } }

    private func deliver(_ result: Result<CliSocketMessage, Error>) {
        lock.lock()
        if let w = waiter { waiter = nil; lock.unlock(); w.resume(with: result) } else { queue.append(result); lock.unlock() }
    }

    /// The server sends a message.
    func push(_ object: [String: Any]) { deliver(.success(.text(String(data: try! JSONSerialization.data(withJSONObject: object), encoding: .utf8)!))) }
    func push(frame: CliFrame) { deliver(.success(.data(frame.encode()))) }
    /// The connection drops with `code`.
    func finish(code: Int?) {
        lock.lock()
        if let code { self.code = code }
        let already = dead
        dead = true
        let w = waiter; waiter = nil
        lock.unlock()
        if !already, let w { w.resume(throwing: URLError(.networkConnectionLost)) }
    }

    var sent: [CliSocketMessage] { lock.withLock { sentMessages } }
    /// The JSON messages sent, as dictionaries.
    var sentJSON: [[String: Any]] {
        sent.compactMap { if case .text(let s) = $0 { return (try? JSONSerialization.jsonObject(with: Data(s.utf8))) as? [String: Any] } else { return nil } }
    }
    func sentTypes() -> [String] { sentJSON.compactMap { $0["type"] as? String } }
    var sentFrames: [CliFrame] { sent.compactMap { if case .data(let d) = $0 { return CliFrame.decode(d) } else { return nil } } }
}

/// A sleeper the test releases by hand. Ping sleeps and reconnect waits have separate tokens.
actor SleepGate {
    private(set) var requested: [Double] = []
    private var reconnectTokens = 0, pingTokens = 0
    func sleep(_ seconds: Double) async throws {
        requested.append(seconds)
        let ping = seconds == CliAgentStream.pingInterval
        while ping ? pingTokens == 0 : reconnectTokens == 0 { try await Task.sleep(for: .milliseconds(2)) }
        if ping { pingTokens -= 1 } else { reconnectTokens -= 1 }
    }
    func releaseReconnect() { reconnectTokens += 1 }
    func releasePing() { pingTokens += 1 }
    func reconnectWaits() -> [Double] { requested.filter { $0 != CliAgentStream.pingInterval } }
}

final class SocketSupply: @unchecked Sendable {
    private let lock = NSLock()
    private var pending: [FakeSocket]
    private(set) var made: [FakeSocket] = []
    private(set) var requests: [URLRequest] = []
    init(_ sockets: [FakeSocket]) { pending = sockets }
    func next(_ request: URLRequest) -> FakeSocket {
        lock.withLock {
            requests.append(request)
            let s = pending.isEmpty ? FakeSocket() : pending.removeFirst()
            made.append(s)
            return s
        }
    }
    var count: Int { lock.withLock { made.count } }
    subscript(i: Int) -> FakeSocket { lock.withLock { made[i] } }
}

actor EventLog {
    private(set) var events: [CliAgentStream.Event] = []
    func add(_ e: CliAgentStream.Event) { events.append(e) }
    var statuses: [CliAgentStream.Status] { events.compactMap { if case .status(let s) = $0 { return s } else { return nil } } }
    var messages: [CliServerMessage] { events.compactMap { if case .message(let m) = $0 { return m } else { return nil } } }
    var outputs: [(UInt32, Data)] { events.compactMap { if case .output(let s, let d) = $0 { return (s, d) } else { return nil } } }
}

/// Polls `condition` on the caller's actor until it holds.
func eventually(timeout: Double = 3, isolation: isolated (any Actor)? = #isolation, _ condition: () async -> Bool, file: StaticString = #filePath, line: UInt = #line) async {
    let deadline = Date().addingTimeInterval(timeout)
    while Date() < deadline { if await condition() { return }; try? await Task.sleep(for: .milliseconds(5)) }
    XCTFail("condition not met in time", file: file, line: line)
}

final class CliAgentStreamTests: XCTestCase {
    let url = URLRequest(url: URL(string: "wss://core.test/api/cli-agents/stream")!)

    func makeStream(_ sockets: [FakeSocket], gate: SleepGate = SleepGate(), now: @escaping @Sendable () -> Double = { 1000 }) -> (CliAgentStream, SocketSupply, SleepGate, EventLog) {
        let supply = SocketSupply(sockets)
        let request = url
        let stream = CliAgentStream(requestProvider: { request }, makeSocket: { supply.next($0) }, sleep: { try await gate.sleep($0) }, random: { 0 }, now: now)
        let log = EventLog()
        Task { for await e in stream.events { await log.add(e) } }
        return (stream, supply, gate, log)
    }

    func testReconnectDelay() {
        XCTAssertEqual((0..<8).map { CliAgentStream.reconnectDelay(attempt: $0, random: 0) }, [1, 2, 4, 8, 16, 30, 30, 30])
        XCTAssertEqual(CliAgentStream.reconnectDelay(attempt: 0, random: 1), 1.25)
        XCTAssertEqual(CliAgentStream.reconnectDelay(attempt: 4, random: 0.5), 18)
        XCTAssertEqual(CliAgentStream.reconnectDelay(attempt: 99, random: 1), 30)
    }

    func testOpensAndSubscribes() async {
        let socket = FakeSocket()
        let (stream, supply, _, log) = makeStream([socket])
        await stream.subscribeList()
        await stream.subscribeSession("k1")
        await stream.start()
        await eventually { await stream.currentStatus() == .open }
        let statuses = await log.statuses
        XCTAssertEqual(statuses, [.connecting, .open])
        XCTAssertEqual(supply.requests.count, 1)
        XCTAssertEqual(socket.sentTypes().sorted(), ["sub.list", "sub.session"], "subscriptions made before the socket opened go out on open")
        let session = socket.sentJSON.first { $0["type"] as? String == "sub.session" }
        XCTAssertEqual(session?["sync"] as? Int, 2)
        XCTAssertEqual(session?["view"] as? String, "conversation")
        await stream.subscribeSession("k1")
        await stream.subscribeSession("k2")
        XCTAssertEqual(socket.sentTypes().filter { $0 == "sub.session" }.count, 2, "k1 again does not send twice")
        await stream.unsubscribeSession("k1")
        XCTAssertFalse(socket.sentTypes().contains("unsub.session"), "still one subscriber left")
        await stream.unsubscribeSession("k1")
        XCTAssertEqual(socket.sentJSON.last?["type"] as? String, "unsub.session")
        XCTAssertEqual(socket.sentJSON.last?["key"] as? String, "k1")
        await stream.stop()
        XCTAssertTrue(socket.cancelled)
        let idle = await stream.currentStatus()
        XCTAssertEqual(idle, .idle)
    }

    func testReconnectsAndResubscribes() async {
        let first = FakeSocket(), second = FakeSocket()
        let (stream, supply, gate, log) = makeStream([first, second])
        await stream.subscribeList()
        await stream.subscribeSession("k1")
        await stream.start()
        await eventually { await stream.currentStatus() == .open }
        first.finish(code: 1006)
        await eventually { await stream.currentStatus() == .reconnecting }
        await eventually { await gate.reconnectWaits().count == 1 }
        let firstWait = await gate.reconnectWaits()
        XCTAssertEqual(firstWait, [1.0])
        XCTAssertEqual(supply.count, 1, "waits before the next attempt")
        await gate.releaseReconnect()
        await eventually { await stream.currentStatus() == .open }
        XCTAssertEqual(supply.count, 2)
        XCTAssertEqual(second.sentTypes().sorted(), ["sub.list", "sub.session"], "subscriptions come back")
        let statuses = await log.statuses
        XCTAssertEqual(statuses, [.connecting, .open, .reconnecting, .open])
        await stream.stop()
    }

    func testBackoffGrowsUntilAMessageArrives() async {
        let a = FakeSocket(failOpen: true), b = FakeSocket(failOpen: true), c = FakeSocket()
        let (stream, _, gate, _) = makeStream([a, b, c])
        await stream.start()
        await eventually { await gate.reconnectWaits().count == 1 }
        await gate.releaseReconnect()
        await eventually { await gate.reconnectWaits().count == 2 }
        await gate.releaseReconnect()
        await eventually { await stream.currentStatus() == .open }
        let waits = await gate.reconnectWaits()
        XCTAssertEqual(waits, [1, 2])
        c.push(["type": "pong"])
        c.finish(code: 1006)
        await eventually { await gate.reconnectWaits().count == 3 }
        let after = await gate.reconnectWaits()
        XCTAssertEqual(after.last, 1, "a received message resets the counter")
        await stream.stop()
    }

    func testUnauthorizedStopsReconnecting() async {
        let socket = FakeSocket()
        let (stream, supply, gate, _) = makeStream([socket])
        await stream.start()
        await eventually { await stream.currentStatus() == .open }
        socket.finish(code: 4401)
        await eventually { await stream.currentStatus() == .closed(code: 4401) }
        await gate.releaseReconnect()
        try? await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(supply.count, 1, "no reconnect after 4401")
        let waits = await gate.reconnectWaits()
        XCTAssertTrue(waits.isEmpty)
        await stream.start()
        await eventually { await stream.currentStatus() == .open }
        XCTAssertEqual(supply.count, 2, "start tries again")
        await stream.stop()
    }

    func testMessagesAndOutput() async {
        let socket = FakeSocket()
        let (stream, _, _, log) = makeStream([socket])
        await stream.start()
        await eventually { await stream.currentStatus() == .open }
        socket.push(["type": "pong"])
        socket.push(["type": "mystery"])
        socket.push(["type": "summary", "waiting": 2, "running": 1])
        socket.push(frame: .output(sid: 3, payload: Data("hi".utf8)))
        socket.push(frame: .input(sid: 3, payload: Data("ignored".utf8)))
        await eventually { await log.outputs.count == 1 }
        let messages = await log.messages
        XCTAssertEqual(messages.count, 1, "pong and unknown messages are swallowed")
        if case .summary(let waiting, let running, let paused)? = messages.first {
            XCTAssertEqual([waiting, running], [2, 1])
            XCTAssertNil(paused)
        } else { XCTFail("summary") }
        let outputs = await log.outputs
        XCTAssertEqual(outputs.first?.0, 3)
        XCTAssertEqual(outputs.first?.1, Data("hi".utf8))
        await stream.stop()
    }

    func testAbandonedTerminalRequestIsClosed() async {
        let socket = FakeSocket()
        let (stream, _, _, log) = makeStream([socket])
        await stream.start()
        await eventually { await stream.currentStatus() == .open }
        let sent = await stream.openTerminal(req: "r1", key: "k", cols: 1000, rows: 1, observe: true)
        XCTAssertTrue(sent)
        let open = socket.sentJSON.last
        XCTAssertEqual(open?["type"] as? String, "term.open")
        XCTAssertEqual(open?["cols"] as? Int, 500, "size is clamped"); XCTAssertEqual(open?["rows"] as? Int, 5)
        XCTAssertEqual(open?["observe"] as? Bool, true)
        await stream.abandonTerminal(req: "r1")
        socket.push(["type": "term.opened", "req": "r1", "sid": 5, "cols": 100, "rows": 30, "observe": true])
        await eventually { socket.sentTypes().contains("term.close") }
        XCTAssertEqual(socket.sentJSON.last?["sid"] as? Int, 5)
        _ = await stream.openTerminal(req: "r2", key: "k", cols: 100, rows: 30, observe: false)
        socket.push(["type": "term.opened", "req": "r2", "sid": 6, "cols": 100, "rows": 30, "observe": false])
        await eventually { await log.messages.count == 1 }
        if case .termOpened(let req, let sid, _, _, _)? = await log.messages.first { XCTAssertEqual(req, "r2"); XCTAssertEqual(sid, 6) } else { XCTFail("opened") }
        await stream.stop()
    }

    func testTerminalCommands() async {
        let socket = FakeSocket()
        let (stream, _, _, _) = makeStream([socket])
        let early = await stream.sendInput(sid: 1, Data("x".utf8))
        XCTAssertFalse(early, "not open yet")
        await stream.start()
        await eventually { await stream.currentStatus() == .open }
        await stream.resizeTerminal(sid: 4, cols: 3, rows: 900)
        await stream.grantCredit(sid: 4, bytes: 32768)
        await stream.closeTerminal(sid: 4)
        let json = socket.sentJSON
        XCTAssertEqual(json[0]["type"] as? String, "term.resize")
        XCTAssertEqual(json[0]["cols"] as? Int, 20); XCTAssertEqual(json[0]["rows"] as? Int, 200)
        XCTAssertEqual(json[1]["bytes"] as? Int, 32768)
        XCTAssertEqual(json[2]["type"] as? String, "term.close")
        let ok = await stream.sendInput(sid: 4, Data(count: CliFrame.payloadMax + 1))
        XCTAssertTrue(ok)
        XCTAssertEqual(socket.sentFrames.map { if case .input(_, let p) = $0 { p.count } else { -1 } }, [CliFrame.payloadMax, 1])
        await stream.stop()
    }

    func testPingAndSilenceTimeout() async {
        let first = FakeSocket(), second = FakeSocket()
        let clock = Clock()
        let (stream, supply, gate, _) = makeStream([first, second], now: { clock.value })
        await stream.start()
        await eventually { await stream.currentStatus() == .open }
        // Simulate the first full ping interval. A packet at connect time
        // must not look like the response to the first ping.
        clock.value += CliAgentStream.pingInterval
        await gate.releasePing()
        await eventually { first.sentTypes().contains("ping") }
        clock.value += 46
        await gate.releasePing()
        await eventually { first.cancelled }
        await eventually { await gate.reconnectWaits().count == 1 }
        await gate.releaseReconnect()
        await eventually { supply.count == 2 }
        await stream.stop()
    }

    func testReconnectNowSkipsTheWait() async {
        let first = FakeSocket(), second = FakeSocket()
        let (stream, supply, gate, _) = makeStream([first, second])
        await stream.start()
        await eventually { await stream.currentStatus() == .open }
        first.finish(code: 1006)
        await eventually { await gate.reconnectWaits().count == 1 }
        await stream.reconnectNow()
        await eventually { await stream.currentStatus() == .open }
        XCTAssertEqual(supply.count, 2)
        await stream.stop()
    }

    func testNoTokenCloses() async {
        let stream = CliAgentStream(requestProvider: { nil }, makeSocket: { _ in FakeSocket() })
        await stream.start()
        await eventually { await stream.currentStatus() == .closed(code: 4401) }
    }

    func testSubscribeSessionAndUpdateKnownCapAtMaxKnownMarks() async {
        let first = FakeSocket(), second = FakeSocket()
        let (stream, supply, gate, _) = makeStream([first, second])
        let initialMarks = (0..<(CliAgentStream.maxKnownMarks + 5)).map { "m\($0)" }
        await stream.subscribeList()
        await stream.subscribeSession("k1", known: initialMarks)
        await stream.start()
        await eventually { await stream.currentStatus() == .open }

        let firstSub = first.sentJSON.first { $0["type"] as? String == "sub.session" }
        XCTAssertEqual(firstSub?["known"] as? [String], Array(initialMarks.suffix(CliAgentStream.maxKnownMarks)))

        let updatedMarks = (0..<(CliAgentStream.maxKnownMarks + 8)).map { "u\($0)" }
        await stream.updateSessionKnown("k1", known: updatedMarks)
        first.finish(code: 1001)
        await eventually { await gate.reconnectWaits().count == 1 }
        await gate.releaseReconnect()
        await eventually { await stream.currentStatus() == .open && supply.count == 2 }

        let secondSub = second.sentJSON.first { $0["type"] as? String == "sub.session" }
        XCTAssertEqual(secondSub?["known"] as? [String], Array(updatedMarks.suffix(CliAgentStream.maxKnownMarks)))
        await stream.stop()
    }
}

final class Clock: @unchecked Sendable {
    private let lock = NSLock()
    private var v = 1000.0
    var value: Double { get { lock.withLock { v } } set { lock.withLock { v = newValue } } }
}

// MARK: Terminal state machine

final class CliTermStateTests: XCTestCase {
    func opened(_ s: inout CliTermState, observe: Bool = true) {
        s.apply(.start(nil)); s.apply(.requested("r")); s.apply(.opened(req: "r", sid: 9, cols: 100, rows: 30, observe: observe))
    }

    func testOpenFlow() {
        var s = CliTermState()
        XCTAssertEqual(s.status(connected: true), .connecting)
        s.apply(.start(nil))
        XCTAssertTrue(s.needsOpen)
        s.apply(.requested("r1"))
        XCTAssertFalse(s.needsOpen)
        s.apply(.opened(req: "other", sid: 1, cols: 1, rows: 1, observe: true))
        XCTAssertNil(s.sid, "an answer to another request is ignored")
        s.apply(.opened(req: "r1", sid: 9, cols: 100, rows: 30, observe: true))
        XCTAssertEqual(s.phase, .observing); XCTAssertEqual(s.status(connected: true), .observing); XCTAssertEqual([s.cols, s.rows], [100, 30])
        s.apply(.size(sid: 8, cols: 1, rows: 1)); XCTAssertEqual(s.cols, 100)
        s.apply(.size(sid: 9, cols: 90, rows: 20)); XCTAssertEqual([s.cols, s.rows], [90, 20])
    }

    func testCloseReasons() {
        var s = CliTermState(); opened(&s)
        s.apply(.closed(sid: 9, reason: "overflow"))
        XCTAssertEqual(s.phase, .reconnecting); XCTAssertTrue(s.needsOpen)
        var t = CliTermState(); opened(&t)
        t.apply(.closed(sid: 1, reason: "exited")); XCTAssertEqual(t.phase, .observing, "another terminal's close is ignored")
        t.apply(.closed(sid: 9, reason: "exited"))
        XCTAssertEqual(t.phase, .closed); XCTAssertEqual(t.status(connected: true), .closed); XCTAssertEqual(CliTermState.closeReasonText(t.reason), "程序已退出")
        XCTAssertEqual(CliTermState.closeReasonText("device_offline"), "电脑离线")
        XCTAssertEqual(CliTermState.closeReasonText("paused"), "本机控制已暂停")
        XCTAssertEqual(CliTermState.closeReasonText("disabled"), "Agent 会话已关闭")
        XCTAssertEqual(CliTermState.closeReasonText("closed"), "已关闭")
        XCTAssertEqual(CliTermState.closeReasonText("weird"), "终端已断开")
    }

    func testErrorAndDisconnect() {
        var s = CliTermState(); s.apply(.start(nil)); s.apply(.requested("r"))
        s.apply(.error(code: "busy", req: "x")); XCTAssertEqual(s.phase, .idle, "an error of another request is ignored")
        s.apply(.error(code: "read_only", req: "r"))
        XCTAssertEqual(s.phase, .closed); XCTAssertEqual(s.errorCode, "read_only")
        var idle = CliTermState(); idle.apply(.disconnected); XCTAssertEqual(idle.phase, .idle, "nothing to lose")
        var live = CliTermState(); opened(&live)
        live.apply(.disconnected)
        XCTAssertEqual(live.phase, .reconnecting); XCTAssertTrue(live.needsOpen); XCTAssertNil(live.sid)
        XCTAssertEqual(live.status(connected: false), .reconnecting)
        XCTAssertEqual(CliTermStatus.reconnecting.text, "正在重新连接")
        XCTAssertEqual(CliTermStatus.observing.text, "只看"); XCTAssertEqual(CliTermStatus.controlling.text, "操作中"); XCTAssertEqual(CliTermStatus.closed.text, "已结束")
    }

    func testModeChangeReopens() {
        var s = CliTermState(); opened(&s)
        s.apply(.mode(.control))
        XCTAssertEqual(s.want, .control); XCTAssertTrue(s.needsOpen); XCTAssertNil(s.sid)
        s.apply(.requested("r2")); s.apply(.opened(req: "r2", sid: 10, cols: 80, rows: 24, observe: false))
        XCTAssertEqual(s.phase, .controlling); XCTAssertEqual(s.mode, .control)
    }

    func testSizeAndCredit() {
        XCTAssertEqual(CliTermState.clampSize(cols: nil, rows: nil).cols, 120)
        XCTAssertEqual(CliTermState.clampSize(cols: nil, rows: nil).rows, 36)
        XCTAssertEqual(CliTermState.clampSize(cols: 5, rows: 1000).cols, 20)
        XCTAssertEqual(CliTermState.clampSize(cols: 5, rows: 1000).rows, 200)
        var meter = CliCreditMeter()
        XCTAssertNil(meter.wrote(30_000))
        XCTAssertEqual(meter.wrote(3_000), 33_000, "credit goes back once a chunk is drawn")
        XCTAssertNil(meter.wrote(10))
    }
}

// MARK: Terminal controller

@MainActor
final class CliTerminalControllerTests: XCTestCase {
    func setUp(_ socket: FakeSocket) async -> (CliAgentStream, CliTerminalController) {
        let supply = SocketSupply([socket])
        let stream = CliAgentStream(requestProvider: { URLRequest(url: URL(string: "wss://core.test/x")!) }, makeSocket: { supply.next($0) },
                                    sleep: { try await SleepGate().sleep($0) }, random: { 0 })
        await stream.start()
        await eventually { await stream.currentStatus() == .open }
        return (stream, CliTerminalController(stream: stream, key: "k", connected: true, resizeDelay: 0.01))
    }

    func sentReq(_ socket: FakeSocket, nth: Int = 0) -> String? {
        socket.sentJSON.filter { $0["type"] as? String == "term.open" }[safe: nth]?["req"] as? String
    }

    func testObserveFlow() async {
        let socket = FakeSocket()
        let (stream, controller) = await setUp(socket)
        var opened: (Int, Int)?; var output = Data(); var resized: (Int, Int)?
        controller.onOpened = { opened = ($0, $1) }
        controller.onOutput = { output.append($0) }
        controller.onResize = { resized = ($0, $1) }
        controller.begin()
        await eventually { socket.sentTypes().contains("term.open") }
        let first = socket.sentJSON.first { $0["type"] as? String == "term.open" }!
        XCTAssertEqual(first["observe"] as? Bool, true); XCTAssertEqual(first["cols"] as? Int, 120); XCTAssertEqual(first["rows"] as? Int, 36)
        let req = sentReq(socket)!
        controller.handle(.message(.termOpened(req: req, sid: 7, cols: 100, rows: 30, observe: true)))
        XCTAssertEqual(controller.status, .observing)
        XCTAssertEqual(opened?.0, 100)
        controller.handle(.output(sid: 7, data: Data("abc".utf8)))
        controller.handle(.output(sid: 8, data: Data("zzz".utf8)))
        XCTAssertEqual(output, Data("abc".utf8), "only this terminal's output")
        controller.handle(.output(sid: 7, data: Data(count: 33_000)))
        await eventually { socket.sentTypes().contains("term.credit") }
        XCTAssertEqual(socket.sentJSON.last?["bytes"] as? Int, 33_003)
        controller.handle(.message(.termSize(sid: 7, cols: 90, rows: 20)))
        XCTAssertEqual(resized?.0, 90)
        controller.sendInput(Data("x".utf8))
        try? await Task.sleep(for: .milliseconds(30))
        XCTAssertTrue(socket.sentFrames.isEmpty, "keystrokes are dropped when only watching")
        await stream.stop()
    }

    func testReconnectOpensAgain() async {
        let socket = FakeSocket()
        let (stream, controller) = await setUp(socket)
        controller.begin()
        await eventually { sentReq(socket) != nil }
        controller.handle(.message(.termOpened(req: sentReq(socket)!, sid: 7, cols: 100, rows: 30, observe: true)))
        controller.handle(.status(.reconnecting))
        XCTAssertEqual(controller.status, .reconnecting)
        controller.handle(.status(.open))
        await eventually { sentReq(socket, nth: 1) != nil }
        controller.handle(.message(.termClosed(sid: 7, reason: "overflow")))
        XCTAssertEqual(controller.status, .reconnecting, "a closed terminal that is not current is ignored")
        controller.handle(.message(.termOpened(req: sentReq(socket, nth: 1)!, sid: 8, cols: 100, rows: 30, observe: true)))
        controller.handle(.message(.termClosed(sid: 8, reason: "exited")))
        XCTAssertEqual(controller.status, .closed)
        controller.reconnect()
        await eventually { sentReq(socket, nth: 2) != nil }
        controller.handle(.message(.error(code: "read_only", req: sentReq(socket, nth: 2), message: nil)))
        XCTAssertEqual(controller.state.errorCode, "read_only")
        await stream.stop()
    }

    func testControlMode() async {
        let socket = FakeSocket()
        let (stream, controller) = await setUp(socket)
        controller.begin()
        await eventually { sentReq(socket) != nil }
        controller.handle(.message(.termOpened(req: sentReq(socket)!, sid: 7, cols: 100, rows: 30, observe: true)))
        controller.setMode(.control)
        await eventually { sentReq(socket, nth: 1) != nil }
        XCTAssertTrue(socket.sentTypes().contains("term.close"), "the watching terminal is closed first")
        let control = socket.sentJSON.filter { $0["type"] as? String == "term.open" }[1]
        XCTAssertEqual(control["observe"] as? Bool, false)
        controller.viewResized(cols: 140, rows: 50)
        controller.handle(.message(.termOpened(req: sentReq(socket, nth: 1)!, sid: 8, cols: 100, rows: 30, observe: false)))
        XCTAssertEqual(controller.status, .controlling)
        await eventually { socket.sentTypes().contains("term.resize") }
        let resize = socket.sentJSON.last { $0["type"] as? String == "term.resize" }
        XCTAssertEqual(resize?["cols"] as? Int, 140); XCTAssertEqual(resize?["sid"] as? Int, 8)
        controller.sendInput(Data("a".utf8)); controller.sendInput(Data("b".utf8)); controller.sendInput(Data("c".utf8))
        await eventually { socket.sentFrames.count == 3 }
        XCTAssertEqual(socket.sentFrames, ["a", "b", "c"].map { CliFrame.input(sid: 8, payload: Data($0.utf8)) }, "in typing order")
        controller.stop()
        await eventually { socket.sentJSON.contains { $0["type"] as? String == "term.close" && $0["sid"] as? Int == 8 } }
        await stream.stop()
    }
}

extension Array { subscript(safe i: Int) -> Element? { indices.contains(i) ? self[i] : nil } }

// MARK: Model

@MainActor
final class CliAgentsModelTests: XCTestCase {
    final class Notes: CliNotifying {
        var sent: [(title: String, subtitle: String?, body: String, key: String, kind: CliNotificationKind)] = []
        func notify(title: String, body: String, key: CliSessionKey, kind: CliNotificationKind) {
            sent.append((title, nil, body, key, kind))
        }
        func notify(title: String, subtitle: String?, body: String, key: CliSessionKey, kind: CliNotificationKind) {
            sent.append((title, subtitle, body, key, kind))
        }
    }

    struct Rig {
        let model: CliAgentsModel, core: StubCore, socket: FakeSocket, notes: Notes
    }

    func rig(scope: String? = nil, snapshot: @escaping @Sendable (RecordedRequest) -> StubResponse = { _ in .json(["devices": [], "sessions": [], "requests": []]) }) async -> Rig {
        let core = StubCore()
        core.handle { r in r.path == "/api/cli-agents" ? snapshot(r) : .json(["items": [], "more": false, "requests": []]) }
        let socket = FakeSocket()
        let supply = SocketSupply([socket])
        let defaults = UserDefaults(suiteName: "cli-test-\(UUID().uuidString)")!
        let client = core.client()
        let provider: (@MainActor () -> String?)?
        if let scope { provider = { scope } } else { provider = nil }
        let model = CliAgentsModel(client: { client }, defaults: defaults, streamFactory: { _ in
            CliAgentStream(requestProvider: { URLRequest(url: URL(string: "wss://core.test/x")!) }, makeSocket: { supply.next($0) },
                           sleep: { try await SleepGate().sleep($0) }, random: { 0 })
        }, cacheScope: provider)
        let notes = Notes()
        model.notifier = notes
        model.start()
        await eventually { await model.stream?.currentStatus() == .open }
        await eventually { model.link == .open }
        return Rig(model: model, core: core, socket: socket, notes: notes)
    }

    func listMessage(_ sessions: [[String: Any]]) -> [String: Any] {
        ["type": "list", "devices": [["id": "d1", "name": "办公室", "online": true]], "sessions": sessions]
    }

    func testTerminalModeSurvivesFailedRecreation() async throws {
        let r = await rig()
        defer { r.model.stop() }
        let key = "d1:claude:s1"
        func create() -> CliTerminalController? {
            r.model.makeTerminal(key: key, mode: r.model.preferredTerminalMode(for: key))
        }
        XCTAssertEqual(r.model.preferredTerminalMode(for: key), .control)
        r.model.setPreferredTerminalMode(.observe, for: key)
        XCTAssertEqual(r.model.preferredTerminalMode(for: "d1:claude:s2"), .control)
        r.model.suspend(background: true)
        XCTAssertNil(create())
        r.model.start()
        let observer = try XCTUnwrap(create())
        XCTAssertFalse(observer.wantsControl)
        observer.stop()

        r.model.setPreferredTerminalMode(.control, for: key)
        let driver = try XCTUnwrap(create())
        defer { driver.stop() }
        driver.handle(.status(.open))
        let request = try XCTUnwrap(driver.state.req)
        driver.handle(.message(.termOpened(req: request, sid: 7, cols: 100, rows: 30, observe: true)))
        XCTAssertEqual(driver.status, .observing)
        XCTAssertTrue(driver.controlDeclined)
        XCTAssertEqual(r.model.preferredTerminalMode(for: key), .control)
    }

    func testTerminalModeIsScopedToWorkspaceAndSession() throws {
        let suite = "terminal-mode-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let client = StubCore().client()
        func model(_ scope: String) -> CliAgentsModel {
            CliAgentsModel(client: { client }, defaults: defaults, cacheScope: { scope })
        }
        let key = "d1:claude:s1"
        model("a").setPreferredTerminalMode(.observe, for: key)
        XCTAssertEqual(model("a").preferredTerminalMode(for: key), .observe)
        XCTAssertEqual(model("b").preferredTerminalMode(for: key), .control)
    }

    func testSnapshotThenPushedList() async {
        let r = await rig { _ in .json(["devices": [["id": "d1", "name": "办公室", "online": true]], "sessions": [cliSessionJSON()], "requests": []]) }
        await eventually { r.model.loaded }
        XCTAssertEqual(r.model.sessions.map(\.key), ["d1:claude:s1"])
        XCTAssertTrue(r.socket.sentTypes().contains("sub.list"))
        r.socket.push(listMessage([cliSessionJSON("d1:claude:s2")]))
        await eventually { r.model.sessions.map(\.key) == ["d1:claude:s2"] }
        r.socket.push(["type": "list.delta", "upserts": [cliSessionJSON("d1:claude:s3", state: "running")], "removes": ["d1:claude:s2"]])
        await eventually { r.model.sessions.map(\.key) == ["d1:claude:s3"] }
        XCTAssertEqual(r.model.groups.first?.folders.first?.sessions.first?.state, .running)
        r.model.stop()
    }

    func testFailedSteerRefreshesThePendingEntry() async throws {
        let r = await rig()
        defer { r.model.stop() }
        let key = "d1:claude:s1"
        r.model.openSession(key)
        await eventually { r.socket.sentTypes().contains("sub.session") }
        r.socket.push(["type": "queue", "queue": ["sessionKey": key, "paused": false, "entries": [
            ["id": "q1", "version": 1, "text": "check", "status": "pending"]
        ]]])
        await eventually { r.model.queues[key]?.entries.count == 1 }
        let entry = try XCTUnwrap(r.model.queues[key]?.entries.first)
        r.core.handle { request in
            if request.path == "/api/cli-agents/queue/steer" { return .json(["error": "offline"], status: 503) }
            return .json(["queue": ["sessionKey": key, "paused": false, "entries": [
                ["id": "q1", "version": 3, "text": "check", "status": "pending"]
            ]]])
        }
        do {
            _ = try await r.model.steerQueued(entry, in: key, questionId: nil, interruptWaiting: false)
            XCTFail("Expected the failed steer to be reported")
        } catch {}
        await eventually { r.model.queues[key]?.entries.first?.version == 3 }
        XCTAssertEqual(r.model.queues[key]?.entries.first?.status, "pending")
    }

    func testUncertainQueueWithdrawalDoesNotLeaveADeliveredBubble() async throws {
        let r = await rig()
        defer { r.model.stop() }
        let key = "d1:claude:s1"
        r.model.openSession(key)
        await eventually { r.socket.sentTypes().contains("sub.session") }
        func push(_ entries: [[String: Any]]) {
            r.socket.push(["type": "queue", "queue": ["sessionKey": key, "entries": entries, "paused": false]])
        }
        let local: [String: Any] = ["id": "local", "version": 3, "text": "one", "delivery": "queue", "status": "uncertain"]
        let remote: [String: Any] = ["id": "remote", "version": 3, "text": "two", "delivery": "queue", "status": "uncertain"]
        push([local, remote])
        await eventually { r.model.queueAnchors[key]?.count == 2 }
        push([local])
        await eventually { r.model.queues[key]?.entries.count == 1 }
        XCTAssertNil(r.model.queueAnchors[key]?["remote"])
        let entry = try XCTUnwrap(r.model.queues[key]?.entries.first)
        r.core.handle { _ in .json([:]) }
        try await r.model.withdrawQueued(entry, in: key)
        XCTAssertNil(r.model.queueAnchors[key]?["local"])
        XCTAssertEqual(r.model.queues[key]?.entries, [])
    }

    func testRetriedDirectSendMovesIntoTheConversation() async throws {
        let r = await rig()
        defer { r.model.stop() }
        let key = "d1:claude:s1"
        r.model.openSession(key)
        await eventually { r.socket.sentTypes().contains("sub.session") }
        func push(_ status: String, version: Int) {
            let retried: [String: Any] = ["id": "retried", "version": version, "text": "继续", "delivery": "send", "status": status]
            let mail: [String: Any] = ["id": "mail", "version": version, "text": "<!-- nexagent-team:{} -->\n完成", "delivery": "send", "status": status]
            let direct: [String: Any] = ["id": "direct", "version": 1, "text": "直接发送", "delivery": "send", "status": "claimed"]
            let entries = status == "failed" ? [retried, mail] : [retried, mail, direct]
            r.socket.push(["type": "queue", "queue": ["sessionKey": key, "entries": entries, "paused": false]])
        }
        push("failed", version: 1)
        await eventually { r.model.queues[key]?.entries.count == 2 }
        XCTAssertNil(r.model.queueAnchors[key]?["retried"])
        push("claimed", version: 2)
        await eventually { r.model.queueAnchors[key]?["retried"] != nil }
        XCTAssertNil(r.model.queueAnchors[key]?["mail"])
        XCTAssertNil(r.model.queueAnchors[key]?["direct"])
        push("failed", version: 3)
        await eventually { r.model.queueAnchors[key]?["retried"] == nil }
    }

    func testQuickReturnReusesStreamAndMemoryDoesNotSuppressFallback() async {
        let r = await rig { _ in .json(["sessions": [cliSessionJSON()], "teams": []]) }
        defer { r.model.stop() }
        await eventually { r.model.loaded }
        let key = "d1:claude:s1", stream = r.model.stream
        r.core.handle { _ in .json(["items": [["id": "a", "ts": 1, "kind": "assistant", "text": "before"]], "more": false]) }
        r.model.openSession(key)
        await eventually { r.model.transcript(key).loaded }
        r.model.closeSession(key)
        r.model.suspend()
        r.model.start()
        XCTAssertTrue(r.model.stream === stream)
        XCTAssertEqual(r.core.recorded("/api/cli-agents").count, 1)
        XCTAssertTrue(r.core.recorded("/api/cli-agents/teams").isEmpty)
        r.core.handle { _ in .json(["items": [["id": "a", "ts": 1, "kind": "assistant", "text": "after"]], "more": false]) }
        r.model.openSession(key)
        XCTAssertEqual(r.model.transcript(key).items.first?.text, "before")
        await eventually { r.model.transcript(key).items.first?.text == "after" }
        r.model.suspend(background: true)
        XCTAssertNil(r.model.stream)
        XCTAssertEqual(r.model.transcript(key).items.first?.text, "after")
        XCTAssertEqual(r.model.sessions.map(\.key), [key])
        r.model.invalidateCachedTranscripts(waitForScope: true)
        XCTAssertTrue(r.model.sessions.isEmpty)
        XCTAssertTrue(r.model.transcript(key).items.isEmpty)
    }

    func testAuthorizedDiskPreviewIsReplacedByTheFirstRealPage() async {
        struct Tail: Codable, Sendable { let marks: [String]; let items: [CliItem] }
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent("cli-preview-" + UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: folder) }
        let scope = LocalContentCache.digest(UUID().uuidString), cache = LocalContentCache(root: folder)
        let key = "d1:claude:s1", slot = "cli-tail:d1:claude:s1"
        await cache.authorize(scope)
        await cache.enqueue(Tail(marks: [], items: [CliItem(id: "old", ts: 1, kind: .user, text: "cached", seq: 99)]), scope: scope, key: slot)
        await eventually { await cache.load(Tail.self, scope: scope, key: slot) != nil }
        let r = await rig(scope: scope)
        defer { r.model.stop() }
        r.model.contentCache = cache
        r.model.openSession(key)
        await eventually { r.socket.sentTypes().contains("sub.session") }
        XCTAssertEqual(r.model.transcript(key).items.first?.text, "cached")
        XCTAssertFalse(r.model.transcript(key).loaded)
        let mark = String(repeating: "0", count: 64) + ":new"
        r.socket.push(["type": "items", "key": key, "reset": true, "snapshot": [mark], "items": [
            ["id": "new", "ts": 2, "seq": 1, "kind": "tool", "name": "read", "input": "sample", "status": "ok"]
        ]])
        await eventually { r.model.transcript(key).loaded }
        XCTAssertEqual(r.model.transcript(key).items.map(\.id), ["new"])
        XCTAssertTrue(r.core.recorded("/api/cli-agents/items").isEmpty)
        r.socket.push(["type": "list.delta", "upserts": [], "removes": [key]])
        await eventually { r.model.transcript(key).items.isEmpty }
        await eventually { await cache.load(Tail.self, scope: scope, key: slot) == nil }
    }

    func testConversationKnownHashesRestoreTheAnchorWithoutRequestingDetailsFromAPreview() async {
        struct Tail: Codable, Sendable { let marks: [String]; let items: [CliItem]; let epoch: Int; let view: String }
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent("turn-preview-" + UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: folder) }
        let scope = LocalContentCache.digest(UUID().uuidString), cache = LocalContentCache(root: folder)
        let mark = String(repeating: "1", count: 64) + ":u"
        let info = CliTurnInfo(state: .ended, startedAt: 1, endedAt: 2500, hasDetails: true, revision: "r1", pages: ["index.html"])
        let user = CliItem(id: "u", ts: 2, kind: .user, text: "检查页面", seq: 2, turnId: "raw", turnInfo: info)
        let tail = Tail(marks: [mark], items: [user], epoch: 4, view: "conversation")
        await cache.authorize(scope)
        await cache.enqueue(tail, scope: scope, key: "cli-tail:k")
        await eventually { await cache.load(Tail.self, scope: scope, key: "cli-tail:k") != nil }
        let r = await rig(scope: scope)
        defer { r.model.stop() }
        r.model.contentCache = cache
        r.model.openSession("k")
        await eventually { r.socket.sentTypes().contains("sub.session") }
        let subscription = r.socket.sentJSON.first { $0["type"] as? String == "sub.session" }
        XCTAssertEqual(subscription?["known"] as? [String], [mark])
        XCTAssertEqual(r.model.transcript("k").items, [user])
        XCTAssertFalse(r.model.transcript("k").loaded)
        let target = CliAgentsModel.ExecutionTarget(key: "k", turnId: "raw", epoch: 4)
        r.model.openDetails(target)
        XCTAssertNil(r.model.executionDetail(target))
        r.socket.push(["type": "items", "key": "k", "epoch": 4, "view": "conversation", "reset": true, "more": true,
                       "snapshot": [mark], "items": []])
        await eventually { r.model.transcript("k").loaded }
        XCTAssertEqual(r.model.transcript("k").items.first?.turnInfo, info)
        XCTAssertTrue(r.model.transcript("k").more)
        XCTAssertTrue(r.core.recorded("/api/cli-agents/items").isEmpty)
    }

    func testPrivacyInvalidationDiscardsInFlightListAndTranscript() async {
        let r = await rig { _ in .json(["sessions": [cliSessionJSON()], "teams": []], delay: 0.2) }
        defer { r.model.stop() }
        await eventually { r.core.recorded("/api/cli-agents").count == 1 }
        r.core.handle { _ in .json(["items": [["id": "late", "ts": 1, "kind": "assistant", "text": "stale"]], "more": false], delay: 0.2) }
        r.model.openSession("d1:claude:s1")
        await eventually { !r.core.recorded("/api/cli-agents/items").isEmpty }
        r.model.invalidateCachedTranscripts(waitForScope: true)
        try? await Task.sleep(for: .milliseconds(350))
        XCTAssertFalse(r.model.loaded)
        XCTAssertTrue(r.model.sessions.isEmpty)
        XCTAssertTrue(r.model.transcripts.isEmpty)
        XCTAssertNil(r.model.stream)
    }

    func testSplitListPublishesOnlyAfterTheLastFragmentAndDropsInterruptedBatches() async throws {
        let r = await rig { _ in .json(["sessions": [cliSessionJSON("selected")], "teams": []]) }
        defer { r.model.stop() }
        await eventually { r.model.loaded }
        r.model.select("selected")
        func deliver(_ frame: [String: Any]) throws {
            let data = try JSONSerialization.data(withJSONObject: frame)
            r.model.handle(.message(try XCTUnwrap(CliServerMessage.parse(data))))
        }
        var first = listMessage([cliSessionJSON("first")]); first["continues"] = true
        try deliver(first)
        try deliver(["type": "list.delta", "upserts": [cliSessionJSON("second")], "removes": [], "continues": true])
        XCTAssertEqual(r.model.sessions.map(\.key), ["selected"])
        try deliver(["type": "list.delta", "upserts": [cliSessionJSON("selected")], "removes": []])
        XCTAssertEqual(r.model.sessions.map(\.key), ["first", "second", "selected"])
        try deliver(first)
        r.model.handle(.status(.reconnecting))
        try deliver(["type": "list.delta", "upserts": [], "removes": ["first"]])
        XCTAssertEqual(r.model.sessions.map(\.key), ["second", "selected"])
    }

    func testLateSnapshotLosesToPushedList() async {
        let r = await rig { _ in .json(["devices": [], "sessions": [cliSessionJSON("old")], "requests": []], delay: 0.3) }
        r.socket.push(listMessage([cliSessionJSON("pushed")]))
        await eventually { r.model.sessions.map(\.key) == ["pushed"] }
        try? await Task.sleep(for: .milliseconds(500))
        XCTAssertEqual(r.model.sessions.map(\.key), ["pushed"], "the HTTP answer that was on its way is ignored")
        r.model.stop()
    }

    func testRequestsFlowAndAnswer() async {
        let r = await rig()
        r.socket.push(listMessage([cliSessionJSON(state: "running")]))
        await eventually { !r.model.sessions.isEmpty }
        let request: [String: Any] = ["id": "r1", "key": "d1:claude:s1", "kind": "permission", "tool": "Bash", "summary": "ls", "createdAt": 1, "expiresAt": CliAgentsModel.currentMs() + 60_000]
        r.socket.push(["type": "requests", "key": "d1:claude:s1", "requests": [request]])
        await eventually { r.model.pendingCounts["d1:claude:s1"] == 1 }
        XCTAssertEqual(r.model.selected, nil)
        XCTAssertEqual(r.model.displaySessions.first?.state, .waiting, "holding a request reads as waiting")
        XCTAssertEqual(r.model.waitingCount, 1)
        r.core.handle { $0.path == "/api/cli-agents/answer" ? .json(["outcome": "delivered"]) : .json([:]) }
        let view = r.model.cards("d1:claude:s1")[0].view
        try? await r.model.answer(view, decision: .allow)
        XCTAssertEqual(r.model.cardState(r.model.cards("d1:claude:s1")[0]), .allowed)
        XCTAssertEqual(r.model.pendingCounts["d1:claude:s1"], nil)
        r.socket.push(["type": "request.resolved", "key": "d1:claude:s1", "id": "r1", "by": "terminal"])
        try? await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(r.model.cardState(r.model.cards("d1:claude:s1")[0]), .allowed, "a closed card stays as it was answered")
        r.model.stop()
    }

    func testAnswerFailureReopensCardWithInlineErrorAndNotFoundSettlesQuietly() async {
        let r = await rig()
        r.socket.push(listMessage([cliSessionJSON()]))
        let request: [String: Any] = ["id": "r1", "key": "d1:claude:s1", "kind": "permission", "tool": "T", "summary": "s", "createdAt": 1, "expiresAt": CliAgentsModel.currentMs() + 60_000]
        r.socket.push(["type": "requests", "key": "d1:claude:s1", "requests": [request]])
        await eventually { r.model.pendingCounts["d1:claude:s1"] == 1 }
        r.core.handle { _ in .json(["error": "x", "code": "device_offline"], status: 502) }
        try? await r.model.answer(r.model.cards("d1:claude:s1")[0].view, decision: .deny)
        XCTAssertEqual(r.model.pendingCounts["d1:claude:s1"], 1)
        XCTAssertTrue(r.model.cards("d1:claude:s1").first?.reopenedAfterFailure == true)
        XCTAssertNotNil(r.model.answerError(for: "d1:claude:s1"))

        r.core.handle { _ in .json(["error": "x", "code": "not_found"], status: 404) }
        try? await r.model.answer(r.model.cards("d1:claude:s1")[0].view, decision: .deny)
        XCTAssertNil(r.model.pendingCounts["d1:claude:s1"])
        XCTAssertNil(r.model.answerError(for: "d1:claude:s1"))
        r.model.stop()
    }

    func testListDropsOpenRequestsOfAFreshSubscription() async {
        let r = await rig()
        r.socket.push(listMessage([cliSessionJSON()]))
        let request: [String: Any] = ["id": "r1", "key": "d1:claude:s1", "kind": "permission", "tool": "T", "summary": "s", "createdAt": 1, "expiresAt": CliAgentsModel.currentMs() + 60_000]
        r.socket.push(["type": "requests", "key": "d1:claude:s1", "requests": [request]])
        await eventually { r.model.pendingCounts["d1:claude:s1"] == 1 }
        r.socket.push(listMessage([cliSessionJSON()]))
        await eventually { r.model.pendingCounts.isEmpty }
        r.model.stop()
    }

    func testResetAfterInitialReadRecoversThePromptAbove54Operations() async {
        let r = await rig()
        defer { r.model.stop() }
        let tools: [[String: Any]] = (0..<54).map { i in
            ["id": "t\(i)", "ts": i + 2, "seq": i + 2, "kind": "tool", "name": "Read", "input": "file", "status": "ok"]
        }
        let prompt: [String: Any] = ["id": "u", "ts": 1, "seq": 1, "kind": "user", "text": "检查登录流程"]
        r.core.handle { req in
            if req.path == "/api/cli-agents/items", req.query.contains("before=t14") {
                return .json(["epoch": 1, "items": [prompt] + Array(tools.prefix(14)), "more": false])
            }
            return .json(["items": [], "more": false, "requests": []])
        }
        r.model.openSession("k")
        await eventually { r.model.transcript("k").loaded }
        r.socket.push(["type": "items", "key": "k", "epoch": 1, "reset": true, "more": true,
                       "continues": true, "items": Array(tools[14..<34])])
        r.socket.push(["type": "items", "key": "k", "epoch": 1, "items": Array(tools[34...])])
        await eventually { r.model.transcript("k").items.first?.id == "u" }
        XCTAssertEqual(r.model.transcript("k").items.count, 55)
        let turns = CliTranscript.conversation(r.model.transcript("k").items, active: true)
        XCTAssertEqual(turns.flatMap(\.items).map(\.id), ["u"])
        XCTAssertEqual(turns.first?.localDetails?.count, 54)
        XCTAssertFalse(r.model.transcript("k").more)
        XCTAssertEqual(r.core.recorded("/api/cli-agents/items").count, 2)
    }

    func testConversationAndDetailsPageIndependentlyAndRefreshOnlyWhileOpen() async {
        let r = await rig()
        defer { r.model.stop() }
        let path = "/api/cli-agents/items"
        let target = CliAgentsModel.ExecutionTarget(key: "k", turnId: "raw-anchor", epoch: 7)
        func prompt(_ revision: String, provisional: Bool = false) -> [String: Any] {
            var info: [String: Any] = ["state": "running", "startedAt": 1000, "hasDetails": true, "revision": revision]
            if provisional { info["provisionalId"] = "a" } else { info["preview"] = "已检查登录流程" }
            return ["id": "u", "turnId": "raw-anchor", "turnInfo": info, "ts": 1001, "seq": 2, "kind": "user", "text": "检查登录流程"]
        }
        let initial = prompt("v1", provisional: true)
        let tools: [[String: Any]] = (0..<55).map { i in
            ["id": "t\(i)", "ts": i + 1002, "kind": "tool", "name": "Read", "input": "file", "status": "ok"]
        }
        let draft: [String: Any] = ["id": "a", "turnId": "raw-anchor", "kind": "assistant", "ts": 1100, "seq": 60, "text": "已检查登录流程"]
        r.core.handle { req in
            if req.query.contains("view=detail") {
                let older = req.query.contains("before=t4")
                return .json(["epoch": 7, "view": "detail", "items": older ? Array(tools[..<4]) : Array(tools[4..<54]), "more": !older])
            }
            if req.query.contains("before=raw-anchor") {
                let older: [String: Any] = ["id": "old", "kind": "assistant", "ts": 1, "seq": 1, "text": "此前的回复", "turnId": "prior",
                                            "turnInfo": ["state": "ended", "startedAt": 1, "revision": "old", "hasDetails": false]]
                return .json(["epoch": 7, "view": "conversation", "items": [older], "more": false])
            }
            return .json(["epoch": 7, "view": "conversation", "items": [initial, draft], "more": true])
        }
        r.model.openSession("k")
        await eventually { r.model.transcript("k").loaded }
        XCTAssertEqual(r.model.transcript("k").items.map(\.id), ["u", "a"])
        XCTAssertEqual(r.core.recorded(path).map(\.query), ["key=k&view=conversation"])
        XCTAssertFalse(r.model.transcript("k").loadingOlder)
        await r.model.loadOlder("k")
        XCTAssertEqual(r.model.transcript("k").items.map(\.id), ["old", "u", "a"])
        XCTAssertEqual(r.core.recorded(path).last?.query, "key=k&view=conversation&before=raw-anchor")
        r.socket.push(["type": "items", "key": "k", "view": "conversation", "epoch": 7, "reset": true, "more": true,
                       "continues": true, "items": [initial]])
        r.socket.push(["type": "items", "key": "k", "view": "conversation", "epoch": 7, "items": [draft]])
        r.socket.push(["type": "items", "key": "k", "view": "conversation", "epoch": 7, "removeIds": ["a"], "items": [prompt("v2")]])
        await eventually { r.model.transcript("k").items.last?.turnInfo?.revision == "v2" }
        XCTAssertEqual(r.model.transcript("k").items.map(\.id), ["old", "u"])
        XCTAssertFalse(r.model.transcript("k").more)
        XCTAssertEqual(r.core.recorded(path).count, 2, "no compact prefetch or hidden detail request")

        r.model.openDetails(target)
        await eventually { r.model.executionDetail(target)?.loading == false }
        XCTAssertEqual(r.model.executionDetail(target)?.items.count, 50)
        XCTAssertEqual(r.core.recorded(path).last?.query, "key=k&view=detail&turnId=raw-anchor&epoch=7")
        r.model.loadOlderDetails(target)
        await eventually { r.model.executionDetail(target)?.items.count == 54 }
        XCTAssertEqual(r.core.recorded(path).last?.query, "key=k&view=detail&turnId=raw-anchor&epoch=7&before=t4")
        r.core.handle { _ in .json(["epoch": 7, "view": "detail", "items": Array(tools[5...]), "more": true]) }
        for revision in ["v3", "v4", "v5"] {
            r.socket.push(["type": "items", "key": "k", "view": "conversation", "epoch": 7, "items": [prompt(revision)]])
        }
        await eventually { r.model.executionDetail(target)?.revision == "v5" }
        XCTAssertEqual(r.model.executionDetail(target)?.items.map(\.id), (0..<55).map { "t\($0)" })
        XCTAssertEqual(r.model.executionDetail(target)?.more, false)
        XCTAssertEqual(r.core.recorded(path).count, 5)
        XCTAssertEqual(r.socket.sentTypes().filter { $0 == "sub.session" }.count, 1)
        r.model.closeDetails(target)
        r.model.openDetails(target)
        await eventually { r.model.executionDetail(target)?.items.count == 55 }
        XCTAssertEqual(r.core.recorded(path).count, 5, "same revision can use the previously opened details")
        r.model.closeDetails(target)
        r.socket.push(["type": "items", "key": "k", "view": "conversation", "epoch": 7, "items": [prompt("v6")]])
        await eventually { r.model.transcript("k").items.last?.turnInfo?.revision == "v6" }
        XCTAssertNil(r.model.executionDetail(target))
        XCTAssertEqual(r.core.recorded(path).count, 5)
    }

    func testActivitySummaryIsOptInAndNeverReadsTheLogOrRunsOnClassicCore() async {
        let r = await rig()
        defer { r.model.stop() }
        let path = "/api/cli-agents/items"
        r.core.handle { req in
            if req.query.contains("view=activity") {
                return .json(["view": "activity", "todos": [["title": "检查界面", "state": "进行中"]],
                              "agents": [["title": "审阅", "state": "已完成"]], "jobs": [["title": "预览服务器", "state": "运行中"]]])
            }
            return .json(["epoch": 1, "items": [], "more": false])
        }
        r.model.openSession("k")
        await eventually { r.model.transcript("k").loaded }
        let classic = await r.model.sessionActivity("k", epoch: 1)
        XCTAssertNil(classic)
        r.socket.push(["type": "items", "key": "k", "view": "conversation", "epoch": 2, "reset": true, "items": []])
        await eventually { r.model.transcript("k").view == "conversation" }
        let stale = await r.model.sessionActivity("k", epoch: 1)
        XCTAssertNil(stale)
        XCTAssertEqual(r.core.recorded(path).count, 1)
        let activity = await r.model.sessionActivity("k", epoch: 2)
        XCTAssertEqual(activity?.todos.first?.state, "进行中")
        XCTAssertEqual(activity?.agents.first?.title, "审阅")
        XCTAssertEqual(activity?.jobs.first?.title, "预览服务器")
        r.model.closeSession("k")
        let closed = await r.model.sessionActivity("k", epoch: 2)
        XCTAssertNil(closed)
        XCTAssertEqual(r.core.recorded(path).map(\.query), ["key=k&view=conversation", "view=activity&key=k"])
    }

    func testDetailRejectsWrongViewOrEpochAndDiscardsLateResponses() async {
        let r = await rig()
        defer { r.model.stop() }
        let target = CliAgentsModel.ExecutionTarget(key: "k", turnId: "marker", epoch: 3)
        let marker: [String: Any] = ["id": "marker", "kind": "turn", "phase": "started", "ts": 1, "turnId": "marker",
                                     "turnInfo": ["state": "running", "startedAt": 1, "hasDetails": true, "revision": "r"]]
        r.core.handle { _ in .json(["view": "conversation", "epoch": 3, "items": [marker], "more": false]) }
        r.model.openSession("k")
        await eventually { r.model.transcript("k").loaded }
        // An older Core ignoring view=detail must never be rendered as this turn's log.
        r.core.handle { _ in .json(["items": [["id": "other", "ts": 2, "kind": "assistant", "text": "wrong"]], "epoch": 3]) }
        r.model.openDetails(target)
        await eventually { r.model.executionDetail(target)?.error != nil }
        XCTAssertEqual(r.model.executionDetail(target)?.items, [])
        r.core.handle { _ in .json(["view": "detail", "items": [marker], "epoch": 2]) }
        r.model.retryDetails(target)
        await eventually { r.model.executionDetail(target)?.error != nil }
        XCTAssertEqual(r.model.executionDetail(target)?.items, [])
        r.core.handle { _ in .json(["view": "detail", "epoch": 3, "items": [["id": "t", "ts": 2, "kind": "thinking", "text": "late"]]], delay: 0.2) }
        r.model.retryDetails(target)
        await eventually { r.core.recorded("/api/cli-agents/items").count == 4 }
        r.model.closeDetails(target)
        XCTAssertNil(r.model.executionDetail(target))
        r.model.openDetails(target)
        await eventually { r.core.recorded("/api/cli-agents/items").count == 5 }
        r.socket.push(["type": "items", "key": "k", "view": "conversation", "epoch": 4, "reset": true, "items": [marker]])
        await eventually { r.model.transcript("k").epoch == 4 }
        XCTAssertNil(r.model.executionDetail(target))
        let replacement = CliAgentsModel.ExecutionTarget(key: "k", turnId: "marker", epoch: 4)
        r.model.openDetails(replacement)
        await eventually { r.core.recorded("/api/cli-agents/items").count == 6 }
        r.model.invalidateCachedTranscripts(waitForScope: true)
        try? await Task.sleep(for: .milliseconds(300))
        XCTAssertNil(r.model.executionDetail(replacement))
        XCTAssertTrue(r.model.transcripts.isEmpty)
    }

    func testNotificationRefreshesAnOpenTranscriptWithoutWaitingForSocketTraffic() async {
        let r = await rig()
        r.core.handle { request in
            switch request.path {
            case "/api/cli-agents/items":
                return .json(["items": [["id": "1", "ts": 1, "kind": "user", "text": "问题"]], "more": false])
            case "/api/cli-agents/requests": return .json(["requests": []])
            default: return .json(["devices": [], "sessions": [], "requests": []])
            }
        }
        r.model.openSession("k")
        await eventually { r.model.transcript("k").loaded }
        r.core.handle { request in
            if request.path == "/api/cli-agents/items" {
                return .json(["items": [
                    ["id": "1", "ts": 1, "kind": "user", "text": "问题"],
                    ["id": "2", "ts": 2, "kind": "assistant", "text": "最新回复"]
                ], "more": false])
            }
            return .json(["requests": []])
        }
        r.model.refreshForNotification("k")
        await eventually { r.model.transcript("k").items.last?.text == "最新回复" }
        XCTAssertEqual(r.core.recorded("/api/cli-agents/items").count, 2)
        r.model.stop()
    }

    func testTranscriptSubscriptionAndPaging() async {
        let r = await rig()
        r.core.handle { req in
            switch req.path {
            case "/api/cli-agents/items" where req.query.contains("before="): return .json(["items": [["id": "0", "ts": 0, "kind": "assistant", "text": "older"]], "more": false])
            case "/api/cli-agents/items": return .json(["items": [["id": "1", "ts": 1, "kind": "user", "text": "hi"]], "more": true])
            case "/api/cli-agents/requests": return .json(["requests": []])
            default: return .json(["devices": [], "sessions": [], "requests": []])
            }
        }
        r.model.openSession("k")
        await eventually { r.model.transcript("k").loaded }
        XCTAssertTrue(r.socket.sentJSON.contains { $0["type"] as? String == "sub.session" && $0["key"] as? String == "k" })
        // one user turn on the first page and more before it: the earlier page loads on its own
        await eventually { r.model.transcript("k").items.map(\.id) == ["0", "1"] }
        XCTAssertFalse(r.model.transcript("k").more)
        r.socket.push(["type": "items", "key": "k", "items": [["id": "2", "ts": 2, "kind": "assistant", "text": "yo"]]])
        await eventually { r.model.transcript("k").items.map(\.id) == ["0", "1", "2"] }
        r.socket.push(["type": "items", "key": "unwatched", "items": [["id": "9", "ts": 9, "kind": "assistant", "text": "no"]]])
        // the newest page sent again (a reconnect) keeps the earlier record
        r.socket.push(["type": "items", "key": "k", "reset": true, "items": [["id": "1", "ts": 1, "kind": "user", "text": "hi"], ["id": "2", "ts": 2, "kind": "assistant", "text": "yo!"]]])
        await eventually { r.model.transcript("k").items.last?.text == "yo!" }
        XCTAssertEqual(r.model.transcript("k").items.map(\.id), ["0", "1", "2"])
        XCTAssertTrue(r.model.transcript("unwatched").items.isEmpty)
        r.model.closeSession("k")
        await eventually { r.socket.sentTypes().contains("unsub.session") }
        XCTAssertEqual(r.model.transcript("k").items.map(\.id), ["0", "1", "2"])
        r.model.openSession("k")
        XCTAssertEqual(r.model.transcript("k").items.map(\.id), ["0", "1", "2"])
        r.model.stop()
        XCTAssertTrue(r.model.transcript("k").items.isEmpty)
    }

    func testHideRevertsOnError() async {
        let r = await rig()
        r.socket.push(listMessage([cliSessionJSON()]))
        await eventually { !r.model.sessions.isEmpty }
        r.core.handle { _ in .json(["error": "no", "code": "invalid"], status: 400) }
        do { try await r.model.setHidden("d1:claude:s1", true); XCTFail("expected failure") } catch {}
        XCTAssertFalse(r.model.sessions[0].hidden)
        r.core.handle { _ in .json(["ok": true]) }
        try? await r.model.setHidden("d1:claude:s1", true)
        XCTAssertTrue(r.model.sessions[0].hidden)
        XCTAssertTrue(r.model.groups.flatMap(\.folders).isEmpty, "hidden sessions leave the list")
        r.model.showHidden = true
        XCTAssertEqual(r.model.groups.flatMap(\.folders).count, 1)
        r.model.stop()
    }

    func testSendRules() async {
        let r = await rig()
        r.core.handle { _ in .json(["turn": 1, "started": true]) }
        try? await r.model.send("k", text: "   ")
        XCTAssertTrue(r.core.recorded("/api/cli-agents/send").isEmpty, "blank text is not sent")
        do { try await r.model.send("k", text: String(repeating: "字", count: 11_000)); XCTFail("too large") } catch {
            XCTAssertEqual(CliErrorText.text(for: error), "内容太长")
        }
        try? await r.model.send("k", text: "  你好 ")
        XCTAssertEqual(r.core.recorded("/api/cli-agents/send").first?.json["text"] as? String, "你好")
        r.model.stop()
    }

    func testCommunicationIDOnlyAddressesManagedMainSessions() async {
        let r = await rig()
        defer { r.model.stop() }
        var row = cliSession()
        let key = row.key
        r.model.handle(.message(.list(devices: [], sessions: [row])))
        XCTAssertEqual(r.model.communicationID(for: key), key)
        r.model.handle(.message(.workbench([.init(id: "logical", sessionKey: key)])))
        XCTAssertEqual(r.model.communicationID(for: key), "logical")
        for kind in [CliWorkbenchKind.worker, .fork, .side] {
            r.model.handle(.message(.workbench([.init(id: "logical", sessionKey: key, kind: kind)])))
            XCTAssertNil(r.model.communicationID(for: key))
        }
        r.model.handle(.message(.workbench([.init(id: "logical", sessionKey: key, parentId: "unlisted")])))
        XCTAssertNil(r.model.communicationID(for: key))
        r.model.handle(.message(.workbench([.init(id: "logical", sessionKey: key, hasPendingHandoff: true)])))
        XCTAssertNil(r.model.communicationID(for: key))
        r.model.handle(.message(.workbench([])))
        row.forkOf = "parent"
        r.model.handle(.message(.list(devices: [], sessions: [row])))
        XCTAssertNil(r.model.communicationID(for: key))
        row.forkOf = nil
        row.sideOf = "parent"
        r.model.handle(.message(.list(devices: [], sessions: [row])))
        XCTAssertNil(r.model.communicationID(for: key))
        row.sideOf = nil
        r.model.handle(.message(.list(devices: [], sessions: [row])))
        let worker = CliTeamWorkerView(id: "w", runId: "r", name: "worker", engine: .claude, sessionKey: key)
        let run = CliTeamRunView(id: "r", leadKey: "d2:codex:lead", status: .finished, workers: [worker])
        r.model.handle(.message(.team(runs: [run], run: nil)))
        XCTAssertNil(r.model.communicationID(for: key))

        let launch = CliSession(key: "d1:claude:launch-temp", deviceId: "d1", nativeId: "launch-temp", cwd: "/", liveIn: .nexbot)
        var pi = CliSession(key: "d2:pi:s2", deviceId: "d2", engine: .pi, nativeId: "s2", cwd: "/", liveIn: .background, sendVia: "rpc")
        r.model.handle(.message(.list(devices: [], sessions: [launch, pi])))
        XCTAssertNil(r.model.communicationID(for: launch.key))
        XCTAssertEqual(r.model.communicationID(for: pi.key), pi.key)
        pi.liveIn = .terminal
        r.model.handle(.message(.list(devices: [], sessions: [pi])))
        XCTAssertNil(r.model.communicationID(for: pi.key))
    }

    func testMessageAnswerRequiresTheLiveReviewAndOnlySendsOneDecision() async throws {
        let r = await rig()
        defer { r.model.stop() }
        let key = "d1:claude:s1"
        let request = CliRequest(id: "m", key: key, tool: "nexbot:message:confirm", summary: "向「乙」发送一条消息",
                                 detail: "发送方  甲\n通信 ID  a\n接收方  乙\n通信 ID  b\n\n正文\n", always: true,
                                 expiresAt: CliAgentsModel.currentMs() + 60_000)
        r.model.handle(.message(.list(devices: [], sessions: [cliSession()])))
        r.core.handle { _ in .json(["outcome": "queued"]) }
        var expired = request
        expired.id = "old"
        expired.expiresAt = CliAgentsModel.currentMs() - 1
        r.model.handle(.message(.requests(key: key, requests: [request, expired])))
        _ = try? await r.model.answer(expired, decision: .allow)
        var stale = request
        stale.detail = "旧正文"
        _ = try? await r.model.answer(stale, decision: .allow)
        _ = try? await r.model.answer(request, decision: .allow, always: true)
        _ = try? await r.model.answer(request, decision: .discuss)
        _ = try? await r.model.answer(request, decision: .skip)
        try? await r.model.answerBoardRequest(sessionKey: key, requestId: "m", decision: .allow)
        try? await r.model.answerTeamPermission(key: key, id: "m", decision: .allow)
        XCTAssertTrue(r.core.recorded("/api/cli-agents/answer").isEmpty)
        XCTAssertEqual(r.model.permissionDetail(key, "m"), request.detail)
        try await r.model.answerBoardRequest(sessionKey: key, requestId: "m", decision: .allow, reviewed: request)
        _ = try? await r.model.answer(request, decision: .allow)
        let calls = r.core.recorded("/api/cli-agents/answer")
        XCTAssertEqual(calls.count, 1)
        XCTAssertEqual(calls.first?.json as? [String: String], ["id": "m", "decision": "allow"])

        var missing = request
        missing.id = "missing"
        missing.detail = nil
        r.model.handle(.message(.requests(key: key, requests: [missing])))
        _ = try? await r.model.answer(missing, decision: .allow)
        _ = try await r.model.answer(missing, decision: .deny)
        XCTAssertEqual(r.core.recorded("/api/cli-agents/answer").last?.json as? [String: String],
                       ["id": "missing", "decision": "deny"])
    }

    func testMobileNotificationsRequireAnExplicitRoot() async {
        let r = await rig()
        defer { r.model.stop() }
        var unknown = cliSessionJSON("d1:claude:unknown")
        unknown.removeValue(forKey: "mobileNotify")
        var worker = cliSessionJSON("d1:claude:worker")
        worker["mobileNotify"] = false
        var fork = cliSessionJSON("d1:claude:fork")
        fork["forkOf"] = "s1"
        var side = cliSessionJSON("d1:claude:side")
        side["sideOf"] = "s1"
        r.socket.push(listMessage([cliSessionJSON(), unknown, worker, fork, side]))
        await eventually { r.model.sessions.count == 5 }
        XCTAssertNotNil(r.model.mobileRoot("d1:claude:s1"))
        for id in ["unknown", "worker", "fork", "side"] {
            XCTAssertNil(r.model.mobileRoot("d1:claude:" + id))
        }
    }

    #if os(iOS)
    func testNotificationsNeverFallBackToTheRawSessionTitle() async {
        let r = await rig { _ in .json(["devices": [], "sessions": [cliSessionJSON(state: "running")], "requests": []]) }
        defer { r.model.stop() }
        await eventually { r.model.sessions.count == 1 }
        r.model.setNotifications(true)
        r.model.isForeground = { false }
        let key = "d1:claude:s1"
        var view = CliAttentionView(key: key, phase: .working, rank: 30, counted: false, since: 1)
        view.mobileTitle = "安全标题"
        r.model.handle(.message(.attention(sessions: [view], needsYou: 0, unread: 0)))
        var waiting = cliSession(state: .waiting)
        waiting.mobileNotify = true
        r.model.handle(.message(.list(devices: [], sessions: [waiting])))
        let request = cliRequest(expires: CliAgentsModel.currentMs() + 60_000)
        r.model.handle(.message(.requests(key: key, requests: [request])))
        view.phase = .asked
        view.mobileTitle = nil
        r.model.handle(.message(.attention(sessions: [view], needsYou: 0, unread: 0)))
        XCTAssertEqual(r.notes.sent.map { $0.title }, ["安全标题", "Agent 会话", "Agent 会话"])
    }

    func testWorkerCardsNotifyOnceOnIdleLeadWithoutReplayingTheBaseline() async throws {
        let r = await rig { _ in .json(["devices": [], "sessions": [cliSessionJSON(state: "idle")], "requests": []]) }
        defer { r.model.stop() }
        await eventually { r.model.sessions.count == 1 }
        r.model.setNotifications(true, persist: false)
        r.model.isForeground = { false }
        var lead = cliSession(state: .idle)
        lead.mobileNotify = true
        r.model.handle(.message(.list(devices: [], sessions: [lead])))
        let data = Data("""
        {"key":"d1:claude:s1","phase":"needs_you","since":1,"rank":10,"counted":true,
         "mobileTitle":"主会话","workerCards":[{"id":"seed","preview":"旧卡片"}]}
        """.utf8)
        var view = try JSONDecoder().decode(CliAttentionView.self, from: data)
        XCTAssertEqual(view.workerCards.first?.id, "seed")
        r.model.handle(.message(.attention(sessions: [view], needsYou: 1, unread: 0)))
        for id in ["1", "2"] {
            view.workerCards.append(.init(id: id, preview: "工人 api：确认" + id))
            r.model.handle(.message(.attention(sessions: [view], needsYou: 1, unread: 0)))
        }
        view.workerCards.removeFirst()
        r.model.handle(.message(.attention(sessions: [view], needsYou: 1, unread: 0)))
        XCTAssertEqual(r.notes.sent.map { $0.body }, ["工人 api：确认1", "工人 api：确认2"])
        XCTAssertTrue(r.notes.sent.allSatisfy { $0.key == lead.key && $0.title == "主会话" })
    }

    func testAttentionCompletionDeduplicatesReplayedSnapshots() async {
        let r = await rig { _ in .json(["devices": [], "sessions": [cliSessionJSON(state: "idle")], "requests": []]) }
        defer { r.model.stop() }
        await eventually { r.model.sessions.count == 1 }
        r.model.setNotifications(true, persist: false)
        r.model.isForeground = { false }
        let key = "d1:claude:s1"
        var root = cliSession(state: .idle)
        root.mobileNotify = true
        r.model.handle(.message(.list(devices: [], sessions: [root])))
        // Seed initial snapshot silently.
        r.model.handle(.message(.attention(sessions: [], needsYou: 0, unread: 0)))
        var restored = CliAttentionView(key: key, phase: .done, rank: 20, counted: false, since: 10)
        restored.mobileSilent = true
        r.model.handle(.message(.attention(sessions: [restored], needsYou: 0, unread: 1)))
        XCTAssertTrue(r.notes.sent.isEmpty)
        var done = CliAttentionView(key: key, phase: .done, rank: 20, counted: false, since: 42)
        done.mobileTitle = "通知重构"
        done.mobilePreview = "结论：已完成"
        r.model.handle(.message(.attention(sessions: [done], needsYou: 0, unread: 1)))
        // Flicker through idle and replay the exact same (key, done, since=42) must not notify twice.
        r.model.handle(.message(.attention(sessions: [], needsYou: 0, unread: 0)))
        r.model.handle(.message(.attention(sessions: [done], needsYou: 0, unread: 1)))
        XCTAssertEqual(r.notes.sent.count, 1)
        XCTAssertEqual(r.notes.sent[0].title, "通知重构")
        XCTAssertEqual(r.notes.sent[0].body, "结论：已完成")
    }

    func testForegroundSessionSuppressionAndMobileCompletionsDeliverOnceOutsideActiveSession() async {
        let r = await rig { _ in .json(["devices": [], "sessions": [cliSessionJSON(state: "idle"), cliSessionJSON("d1:claude:s2", state: "idle")], "requests": []]) }
        defer { r.model.stop() }
        await eventually { r.model.sessions.count == 2 }
        r.model.setNotifications(true, persist: false)
        r.model.isForeground = { true }
        var activeKey: CliSessionKey? = "d1:claude:s1"
        r.model.suppressesNotification = { key in activeKey == key }

        var s1 = cliSession("d1:claude:s1", state: .idle)
        s1.mobileNotify = true
        var s2 = cliSession("d1:claude:s2", state: .idle)
        s2.mobileNotify = true
        r.model.handle(.message(.list(devices: [], sessions: [s1, s2])))

        // Seed initial snapshot including an old mobileCompletion -> must not notify.
        var oldComp = CliAttentionView(key: s2.key, phase: .done, rank: 20, counted: false, since: 10)
        oldComp.mobileTitle = "旧任务"
        oldComp.mobilePreview = "旧结论"
        r.model.handle(.message(.attention(sessions: [], needsYou: 0, unread: 0, mobileCompletions: [oldComp])))
        XCTAssertTrue(r.notes.sent.isEmpty)

        // Completion for the currently visible session (s1) is suppressed even in foreground.
        var visibleComp = CliAttentionView(key: s1.key, phase: .done, rank: 20, counted: false, since: 50)
        visibleComp.mobileTitle = "正在看的会话"
        visibleComp.mobilePreview = "不应打扰"
        r.model.handle(.message(.attention(sessions: [], needsYou: 0, unread: 0, mobileCompletions: [visibleComp])))
        XCTAssertTrue(r.notes.sent.isEmpty)

        // Completion for another session (s2) via mobileCompletions (desktop auto-seen) fires once silently with safe subtitle.
        var bgComp = CliAttentionView(key: s2.key, phase: .done, rank: 20, counted: false, since: 60)
        bgComp.mobileTitle = "主会话"
        bgComp.mobileSubtitle = "Studio Mac"
        bgComp.mobilePreview = "结论：电脑自动已读后手机仍收到提醒"
        r.model.handle(.message(.attention(sessions: [], needsYou: 0, unread: 0, mobileCompletions: [bgComp])))
        XCTAssertEqual(r.notes.sent.count, 1)
        XCTAssertEqual(r.notes.sent[0].key, s2.key)
        XCTAssertEqual(r.notes.sent[0].subtitle, "Studio Mac")
        XCTAssertEqual(r.notes.sent[0].body, "结论：电脑自动已读后手机仍收到提醒")
        XCTAssertEqual(r.notes.sent[0].kind, .reply)

        // Error for another session (s2) via mobileCompletions (desktop auto-seen) also fires once with error kind and omitted unsafe subtitle.
        var bgErr = CliAttentionView(key: s2.key, phase: .error, rank: 0, counted: true, since: 70, error: "HTTP 502")
        bgErr.mobileTitle = "主会话"
        bgErr.mobilePreview = "HTTP 502"
        r.model.handle(.message(.attention(sessions: [], needsYou: 0, unread: 0, mobileCompletions: [bgErr])))
        XCTAssertEqual(r.notes.sent.count, 2)
        XCTAssertEqual(r.notes.sent[1].key, s2.key)
        XCTAssertNil(r.notes.sent[1].subtitle)
        XCTAssertEqual(r.notes.sent[1].body, "出错：HTTP 502")
        XCTAssertEqual(r.notes.sent[1].kind, .error)

        // Leaving s1 later must not replay the already-suppressed (s1, done, 50), and replaying s2 must deduplicate.
        activeKey = nil
        r.model.handle(.message(.attention(sessions: [visibleComp, bgComp, bgErr], needsYou: 1, unread: 2)))
        XCTAssertEqual(r.notes.sent.count, 2)
    }
    #endif

    func testNotificationsOnlyWhenAwayAndNew() async {
        // the first look (the snapshot) is silent, even for a session that is already waiting
        let r = await rig { _ in .json(["devices": [["id": "d1", "name": "办公室", "online": true]],
                                         "sessions": [cliSessionJSON(state: "running"), cliSessionJSON("d1:claude:w", state: "waiting")], "requests": []]) }
        await eventually { r.model.sessions.count == 2 }
        r.model.setNotifications(true)
        r.model.isForeground = { false }
        r.socket.push(listMessage([cliSessionJSON(state: "running"), cliSessionJSON("d1:claude:w", state: "waiting")]))
        try? await Task.sleep(for: .milliseconds(40))
        XCTAssertTrue(r.notes.sent.isEmpty, "a session that was already waiting is not new")
        r.socket.push(["type": "list.delta", "upserts": [cliSessionJSON(state: "waiting")], "removes": []])
        await eventually { r.notes.sent.count == 1 }
        #if os(iOS)
        XCTAssertEqual(r.notes.sent[0].title, "Agent 会话")
        XCTAssertEqual(r.notes.sent[0].body, "需要你确认一下")
        #else
        XCTAssertEqual(r.notes.sent[0].title, "修复登录")
        XCTAssertEqual(r.notes.sent[0].body, "等你处理")
        #endif
        XCTAssertEqual(r.notes.sent[0].key, "d1:claude:s1")
        r.socket.push(["type": "list.delta", "upserts": [cliSessionJSON(state: "waiting")], "removes": []])
        try? await Task.sleep(for: .milliseconds(40))
        XCTAssertEqual(r.notes.sent.count, 1, "still waiting is not new")
        let request: [String: Any] = ["id": "r1", "key": "d1:claude:s1", "kind": "permission", "tool": "Bash", "summary": "rm -rf build",
                                      "mobileTitle": "安全标题", "mobilePreview": "需要清理构建目录", "createdAt": 1, "expiresAt": CliAgentsModel.currentMs() + 60_000]
        r.socket.push(["type": "requests", "key": "d1:claude:s1", "requests": [request]])
        await eventually { r.notes.sent.count == 2 }
        #if os(iOS)
        XCTAssertEqual(r.notes.sent[1].title, "安全标题")
        XCTAssertEqual(r.notes.sent[1].body, "需要清理构建目录")
        #else
        XCTAssertEqual(r.notes.sent[1].title, "修复登录")
        XCTAssertEqual(r.notes.sent[1].body, "Bash rm -rf build")
        #endif
        r.model.isForeground = { true }
        r.socket.push(["type": "list.delta", "upserts": [cliSessionJSON("d1:claude:w", state: "idle")], "removes": []])
        await eventually { r.model.sessions.contains { $0.key == "d1:claude:w" && $0.state == .idle } }
        r.socket.push(["type": "list.delta", "upserts": [cliSessionJSON("d1:claude:w", state: "waiting")], "removes": []])
        await eventually { r.model.sessions.contains { $0.key == "d1:claude:w" && $0.state == .waiting } }
        XCTAssertEqual(r.notes.sent.count, 2, "no notification while the app is in front")
        r.model.stop()
    }

    func testSelectionIsRemembered() {
        let defaults = UserDefaults(suiteName: "cli-test-\(UUID().uuidString)")!
        let client = StubCore().client()
        let model = CliAgentsModel(client: { client }, defaults: defaults)
        XCTAssertNil(model.selectedKey)
        model.select("d1:claude:s1")
        XCTAssertEqual(CliAgentsModel(client: { client }, defaults: defaults).selectedKey, "d1:claude:s1")
        model.setNotifications(true)
        XCTAssertTrue(CliAgentsModel(client: { client }, defaults: defaults).notificationsOn)
        model.setNotifications(false, persist: false)
        XCTAssertFalse(model.notificationsOn)
        XCTAssertTrue(CliAgentsModel(client: { client }, defaults: defaults).notificationsOn, "non-persisted toggle must not overwrite legacy/Mac defaults")
        model.select(nil)
        XCTAssertNil(CliAgentsModel(client: { client }, defaults: defaults).selectedKey)
    }

    func testAutomationPauseSyncsFromSummaryAndToggle() async throws {
        let r = await rig { _ in
            .json(["devices": [], "sessions": [], "requests": [], "paused": false])
        }
        r.core.handle { req in
            switch (req.method, req.path) {
            case ("GET", "/api/cli-agents"):
                return .json(["devices": [], "sessions": [], "requests": [], "paused": false])
            case ("PUT", "/api/cli-agents/pause"):
                let paused = (req.json["paused"] as? Bool) ?? false
                return .json(["paused": paused])
            default:
                return .json(["items": [], "more": false, "requests": []])
            }
        }
        XCTAssertFalse(r.model.automationPaused)
        r.socket.push(["type": "summary", "waiting": 0, "running": 0, "paused": true])
        await eventually { r.model.automationPaused }
        try await r.model.setAutomationPaused(false)
        XCTAssertFalse(r.model.automationPaused)
        XCTAssertEqual(r.core.recorded("/api/cli-agents/pause").last?.json["paused"] as? Bool, false)
        r.model.stop()
        XCTAssertFalse(r.model.automationPaused)
    }

    func testReconnectResubscribesOpenSessionCatchesUpTranscriptQueueTeamsAndRequests() async {
        let key = "d1:claude:s1"
        let workerKey = "d1:codex:w1"
        let expires = CliAgentsModel.currentMs() + 60_000
        let core = StubCore()
        core.handle { req in
            switch req.path {
            case "/api/cli-agents":
                return .json([
                    "devices": [["id": "d1", "name": "办公室", "online": true]],
                    "sessions": [cliSessionJSON(key, state: "running"), cliSessionJSON(workerKey, state: "running")],
                    "requests": [["id": "req-before", "key": key, "kind": "permission", "tool": "Bash", "summary": "重启前审批", "createdAt": 1, "expiresAt": expires]],
                    "teams": [[
                        "id": "run-1", "leadKey": key, "title": "协作联调", "status": "active", "limit": 5, "createdAt": 100, "updatedAt": 200,
                        "workers": [[
                            "id": "wk-1", "runId": "run-1", "name": "codex-1", "engine": "codex", "sessionKey": workerKey,
                            "cwd": "/work/app", "title": "补齐测试", "permissions": "full", "status": "running", "createdAt": 100, "updatedAt": 200,
                        ]],
                    ]],
                ])
            case "/api/cli-agents/items" where req.query.contains("before=t2"):
                return .json([
                    "epoch": 1, "view": "conversation", "more": false,
                    "items": [[
                        "id": "u1", "ts": 10, "seq": 100, "kind": "user", "text": "更早的问题", "turnId": "t1",
                        "turnInfo": ["state": "ended", "startedAt": 10, "endedAt": 15, "hasDetails": false, "revision": "r1"],
                    ]],
                ])
            case "/api/cli-agents/items":
                return .json([
                    "epoch": 1, "view": "conversation", "more": true,
                    "items": [
                        [
                            "id": "u2", "ts": 20, "seq": 200, "kind": "user", "text": "重启前提问", "turnId": "t2",
                            "turnInfo": ["state": "ended", "startedAt": 20, "endedAt": 25, "hasDetails": false, "revision": "r2"],
                        ],
                        ["id": "a2", "ts": 25, "seq": 250, "kind": "assistant", "text": "重启前回复", "turnId": "t2", "replyPhase": "final"],
                    ],
                ])
            case "/api/cli-agents/queue":
                return .json(["queue": ["sessionKey": key, "paused": false, "entries": [
                    ["id": "q1", "version": 1, "text": "排队追问", "status": "pending"],
                ]]])
            default:
                return .json([:])
            }
        }

        let s1 = FakeSocket(), s2 = FakeSocket()
        let supply = SocketSupply([s1, s2])
        let gate = SleepGate()
        let defaults = UserDefaults(suiteName: "cli-reconnect-\(UUID().uuidString)")!
        let client = core.client()
        let model = CliAgentsModel(client: { client }, defaults: defaults, streamFactory: { _ in
            CliAgentStream(
                requestProvider: { URLRequest(url: URL(string: "wss://core.test/x")!) },
                makeSocket: { supply.next($0) },
                sleep: { try await gate.sleep($0) },
                random: { 0 }
            )
        })
        model.reconnectCatchUpDelay = .milliseconds(30)
        defer { model.stop() }

        model.start()
        await eventually { model.connected && model.loaded }
        model.select(key)
        model.openSession(key)
        await eventually { model.transcript(key).loaded }
        await model.loadOlder(key)
        XCTAssertEqual(model.transcript(key).items.map(\.id), ["u1", "u2", "a2"])

        s1.push(["type": "queue", "queue": ["sessionKey": key, "paused": false, "entries": [
            ["id": "q1", "version": 1, "text": "排队追问", "status": "pending"],
        ]]])
        await eventually { model.queues[key]?.entries.map(\.id) == ["q1"] }
        XCTAssertEqual(model.pendingCounts[key], 1)

        // Prepare post-restart Core state: missed turn u3/a3, drained queue, updated worker status, and fresh pending request.
        core.handle { req in
            switch req.path {
            case "/api/cli-agents":
                return .json([
                    "devices": [["id": "d1", "name": "办公室", "online": true]],
                    "sessions": [cliSessionJSON(key, state: "running"), cliSessionJSON(workerKey, state: "idle")],
                    "requests": [["id": "req-after", "key": key, "kind": "permission", "tool": "Bash", "summary": "重启后审批", "createdAt": 2, "expiresAt": expires]],
                    "teams": [[
                        "id": "run-1", "leadKey": key, "title": "协作联调", "status": "active", "limit": 5, "createdAt": 100, "updatedAt": 500,
                        "workers": [[
                            "id": "wk-1", "runId": "run-1", "name": "codex-1", "engine": "codex", "sessionKey": workerKey,
                            "cwd": "/work/app", "title": "补齐测试", "permissions": "full", "status": "reported", "summary": "已汇报", "createdAt": 100, "updatedAt": 500,
                        ]],
                    ]],
                ])
            case "/api/cli-agents/items":
                return .json([
                    "epoch": 1, "view": "conversation", "more": true,
                    "items": [
                        [
                            "id": "u2", "ts": 20, "seq": 200, "kind": "user", "text": "重启前提问", "turnId": "t2",
                            "turnInfo": ["state": "ended", "startedAt": 20, "endedAt": 25, "hasDetails": false, "revision": "r2"],
                        ],
                        ["id": "a2", "ts": 25, "seq": 250, "kind": "assistant", "text": "重启前回复", "turnId": "t2", "replyPhase": "final"],
                        [
                            "id": "u3", "ts": 30, "seq": 300, "kind": "user", "text": "断线期追问", "turnId": "t3",
                            "turnInfo": ["state": "ended", "startedAt": 30, "endedAt": 35, "hasDetails": false, "revision": "r3"],
                        ],
                        ["id": "a3", "ts": 35, "seq": 350, "kind": "assistant", "text": "断线期补齐回复", "turnId": "t3", "replyPhase": "final"],
                    ],
                ])
            case "/api/cli-agents/queue":
                return .json(["queue": ["sessionKey": key, "paused": false, "entries": []]])
            default:
                return .json([:])
            }
        }

        // Core restarts: socket drops with 1001; open session, selection and loaded history stay intact.
        s1.finish(code: 1001)
        await eventually { model.link == .reconnecting }
        XCTAssertEqual(model.selectedKey, key)
        XCTAssertEqual(model.transcript(key).items.map(\.id), ["u1", "u2", "a2"])
        XCTAssertTrue(core.recorded("/api/cli-agents/answer").isEmpty)

        // Reconnect: resubscribes list + open session and catches up transcript, drained queue, teams and requests.
        await gate.releaseReconnect()
        await eventually { model.connected && supply.count == 2 }
        XCTAssertTrue(s2.sentTypes().contains("sub.list"))
        XCTAssertTrue(s2.sentJSON.contains { $0["type"] as? String == "sub.session" && $0["key"] as? String == key })

        await eventually { model.transcript(key).items.map(\.id) == ["u1", "u2", "a2", "u3", "a3"] }
        await eventually { model.queues[key]?.entries.isEmpty == true }
        await eventually { model.teams.first?.workers.first?.status == .reported }
        await eventually { model.cards(key).filter { !$0.closed }.map(\.id) == ["req-after"] }
        XCTAssertEqual(model.selectedKey, key)
        XCTAssertTrue(core.recorded("/api/cli-agents/answer").isEmpty, "disconnect must never auto-approve pending requests")
    }

    func testReconnectRejectsStaleResponsesAndEmptySnapshotsWhileHonoringDeletionAndAuthFailure() async {
        let key1 = "d1:claude:s1"
        let key2 = "d1:claude:s2"
        let expires = CliAgentsModel.currentMs() + 60_000
        let core = StubCore()
        core.handle { req in
            switch req.path {
            case "/api/cli-agents":
                return .json([
                    "devices": [["id": "d1", "name": "办公室", "online": true]],
                    "sessions": [cliSessionJSON(key1), cliSessionJSON(key2)],
                    "requests": [["id": "req-1", "key": key1, "kind": "permission", "tool": "Bash", "summary": "保留待审批", "createdAt": 1, "expiresAt": expires]],
                ])
            case "/api/cli-agents/items":
                return .json([
                    "epoch": 1, "view": "conversation", "more": false,
                    "items": [
                        [
                            "id": "u1", "ts": 10, "seq": 100, "kind": "user", "text": "初始提问", "turnId": "t1",
                            "turnInfo": ["state": "ended", "startedAt": 10, "endedAt": 15, "hasDetails": false, "revision": "r1"],
                        ],
                        ["id": "a1", "ts": 15, "seq": 150, "kind": "assistant", "text": "初始回复", "turnId": "t1", "replyPhase": "final"],
                    ],
                ])
            default:
                return .json([:])
            }
        }

        let s1 = FakeSocket(), s2 = FakeSocket()
        let supply = SocketSupply([s1, s2])
        let gate = SleepGate()
        let defaults = UserDefaults(suiteName: "cli-isolation-\(UUID().uuidString)")!
        let client = core.client()
        let model = CliAgentsModel(client: { client }, defaults: defaults, streamFactory: { _ in
            CliAgentStream(
                requestProvider: { URLRequest(url: URL(string: "wss://core.test/x")!) },
                makeSocket: { supply.next($0) },
                sleep: { try await gate.sleep($0) },
                random: { 0 }
            )
        })
        model.reconnectCatchUpDelay = .milliseconds(30)
        var unauthorizedCount = 0
        model.onUnauthorized = { unauthorizedCount += 1 }
        defer { model.stop() }

        model.start()
        await eventually { model.connected && model.loaded && model.sessions.count == 2 }
        model.openSession(key1)
        await eventually { model.transcript(key1).items.map(\.id) == ["u1", "a1"] }
        XCTAssertEqual(model.pendingCounts[key1], 1)

        // 1. Suspicious empty WS list push preserves state and verifies over HTTP.
        s1.push(["type": "list", "devices": [], "sessions": []])
        await eventually { core.recorded("/api/cli-agents").count >= 2 }
        XCTAssertEqual(model.sessions.map(\.key), [key1, key2])
        XCTAssertEqual(model.transcript(key1).items.map(\.id), ["u1", "a1"])
        XCTAssertEqual(model.pendingCounts[key1], 1)

        // 2. Late pre-disconnect HTTP snapshot and transcript reads are discarded after disconnect.
        core.handle { req in
            switch req.path {
            case "/api/cli-agents":
                return .json(["devices": [], "sessions": [], "requests": []], delay: 0.25)
            case "/api/cli-agents/items":
                return .json(["epoch": 2, "view": "conversation", "items": [], "more": false], delay: 0.25)
            default:
                return .json([:])
            }
        }
        let snapshotsBefore = core.recorded("/api/cli-agents").count
        let itemsBefore = core.recorded("/api/cli-agents/items").count
        Task { await model.refresh() }
        model.reloadTranscript(key1)
        await eventually { core.recorded("/api/cli-agents").count > snapshotsBefore && core.recorded("/api/cli-agents/items").count > itemsBefore }

        s1.finish(code: 1001)
        await eventually { model.link == .reconnecting }
        try? await Task.sleep(for: .milliseconds(350))
        XCTAssertEqual(model.sessions.map(\.key), [key1, key2], "stale pre-disconnect HTTP snapshot must be ignored")
        XCTAssertEqual(model.transcript(key1).items.map(\.id), ["u1", "a1"], "stale pre-disconnect HTTP transcript must be ignored")

        // 3. Authoritative real deletion via deletedKeys + list.delta remove cleans up session, transcript and requests.
        core.handle { req in
            switch req.path {
            case "/api/cli-agents":
                return .json([
                    "devices": [["id": "d1", "name": "办公室", "online": true]],
                    "sessions": [cliSessionJSON(key2)],
                    "requests": [],
                    "deletedKeys": [key1],
                ])
            default:
                return .json([:])
            }
        }
        await gate.releaseReconnect()
        await eventually { model.connected && model.deletedKeys.contains(key1) && model.sessions.map(\.key) == [key2] }
        XCTAssertTrue(model.transcript(key1).items.isEmpty)
        XCTAssertNil(model.pendingCounts[key1])

        s2.push(["type": "list.delta", "upserts": [], "removes": [key2]])
        await eventually { model.sessions.isEmpty }

        // 4. 4401 Unauthorized closes permanently and notifies auth handler without reconnecting.
        s2.finish(code: CliAgentStream.unauthorizedCode)
        await eventually { model.link == .closed(code: CliAgentStream.unauthorizedCode) }
        XCTAssertEqual(unauthorizedCount, 1)
        await gate.releaseReconnect()
        try? await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(supply.count, 2, "must not reconnect after 4401")
    }

    func testReconnectOfflineToOnlineListDeltaPreservesQueueCatchUpAndIsNotBlockedBySlowTranscript() async {
        let key = "d1:claude:s1"
        let core = StubCore()
        core.handle { req in
            switch req.path {
            case "/api/cli-agents":
                return .json([
                    "devices": [["id": "d1", "name": "办公室", "online": true]],
                    "sessions": [cliSessionJSON(key, state: "running", online: true)],
                    "requests": [],
                ])
            case "/api/cli-agents/items":
                return .json([
                    "epoch": 1, "view": "conversation", "more": false,
                    "items": [
                        [
                            "id": "u1", "ts": 10, "seq": 100, "kind": "user", "text": "初始问题", "turnId": "t1",
                            "turnInfo": ["state": "ended", "startedAt": 10, "endedAt": 15, "hasDetails": false, "revision": "r1"],
                        ],
                        ["id": "a1", "ts": 15, "seq": 150, "kind": "assistant", "text": "初始回复", "turnId": "t1", "replyPhase": "final"],
                    ],
                ])
            case "/api/cli-agents/queue":
                return .json(["queue": ["sessionKey": key, "paused": false, "entries": [
                    ["id": "q1", "version": 1, "text": "离线前排队消息", "status": "pending"],
                ]]])
            default:
                return .json([:])
            }
        }

        let s1 = FakeSocket(), s2 = FakeSocket()
        let supply = SocketSupply([s1, s2])
        let gate = SleepGate()
        let defaults = UserDefaults(suiteName: "cli-queue-decouple-\(UUID().uuidString)")!
        let client = core.client()
        let model = CliAgentsModel(client: { client }, defaults: defaults, streamFactory: { _ in
            CliAgentStream(
                requestProvider: { URLRequest(url: URL(string: "wss://core.test/x")!) },
                makeSocket: { supply.next($0) },
                sleep: { try await gate.sleep($0) },
                random: { 0 }
            )
        })
        model.reconnectCatchUpDelay = .milliseconds(30)
        defer { model.stop() }

        model.start()
        await eventually { model.connected && model.loaded }
        model.openSession(key)
        await eventually { model.transcript(key).items.map(\.id) == ["u1", "a1"] }
        s1.push(["type": "queue", "queue": ["sessionKey": key, "paused": false, "entries": [
            ["id": "q1", "version": 1, "text": "离线前排队消息", "status": "pending"],
        ]]])
        await eventually { model.queues[key]?.entries.map(\.id) == ["q1"] }

        // Post-restart Core: transcript read is slow (350ms), while queue drained to empty and responds immediately.
        core.handle { req in
            switch req.path {
            case "/api/cli-agents":
                return .json([
                    "devices": [["id": "d1", "name": "办公室", "online": false]],
                    "sessions": [cliSessionJSON(key, state: "running", online: false)],
                    "requests": [],
                ])
            case "/api/cli-agents/items":
                return .json([
                    "epoch": 1, "view": "conversation", "more": false,
                    "items": [
                        [
                            "id": "u1", "ts": 10, "seq": 100, "kind": "user", "text": "初始问题", "turnId": "t1",
                            "turnInfo": ["state": "ended", "startedAt": 10, "endedAt": 15, "hasDetails": false, "revision": "r1"],
                        ],
                        ["id": "a1", "ts": 15, "seq": 150, "kind": "assistant", "text": "初始回复", "turnId": "t1", "replyPhase": "final"],
                        [
                            "id": "u2", "ts": 20, "seq": 200, "kind": "user", "text": "离线前排队消息", "turnId": "t2",
                            "turnInfo": ["state": "ended", "startedAt": 20, "endedAt": 25, "hasDetails": false, "revision": "r2"],
                        ],
                        ["id": "a2", "ts": 25, "seq": 250, "kind": "assistant", "text": "重连后慢返回回复", "turnId": "t2", "replyPhase": "final"],
                    ],
                ], delay: 0.35)
            case "/api/cli-agents/queue":
                return .json(["queue": ["sessionKey": key, "paused": false, "entries": []]])
            default:
                return .json([:])
            }
        }

        s1.finish(code: 1001)
        await eventually { model.link == .reconnecting }
        await gate.releaseReconnect()
        await eventually { model.connected && supply.count == 2 }

        // Exact race: .open armed transcript + queue catch-up, then offline -> online listDelta arrives right away without a WS queue push.
        s2.push(["type": "list", "devices": [["id": "d1", "name": "办公室", "online": false]], "sessions": [cliSessionJSON(key, state: "running", online: false)]])
        s2.push(["type": "list.delta", "upserts": [cliSessionJSON(key, state: "running", online: true)], "removes": []])

        // Queue catch-up must survive the offline -> online listDelta and complete BEFORE the slow 350ms transcript read finishes.
        await eventually(timeout: 0.25) { model.queues[key]?.entries.isEmpty == true }
        XCTAssertEqual(model.transcript(key).items.map(\.id), ["u1", "a1"], "queue refresh must not wait on slow loadTranscript")

        // Slow transcript catch-up still completes independently afterward.
        await eventually { model.transcript(key).items.map(\.id) == ["u1", "a1", "u2", "a2"] }
    }

    func testUnauthorized4401DiscardsInFlightSnapshotTranscriptAndQueueReads() async {
        let key = "d1:claude:s1"
        let core = StubCore()
        core.handle { req in
            switch req.path {
            case "/api/cli-agents":
                return .json([
                    "devices": [["id": "d1", "name": "办公室", "online": true]],
                    "sessions": [cliSessionJSON(key, title: "初始会话")],
                    "requests": [],
                ])
            case "/api/cli-agents/items":
                return .json([
                    "epoch": 1, "view": "conversation", "more": false,
                    "items": [
                        [
                            "id": "u1", "ts": 10, "seq": 100, "kind": "user", "text": "初始问题", "turnId": "t1",
                            "turnInfo": ["state": "ended", "startedAt": 10, "endedAt": 15, "hasDetails": false, "revision": "r1"],
                        ],
                        ["id": "a1", "ts": 15, "seq": 150, "kind": "assistant", "text": "初始回复", "turnId": "t1", "replyPhase": "final"],
                    ],
                ])
            default:
                return .json([:])
            }
        }

        let s1 = FakeSocket()
        let supply = SocketSupply([s1])
        let gate = SleepGate()
        let defaults = UserDefaults(suiteName: "cli-4401-inflight-\(UUID().uuidString)")!
        let client = core.client()
        let model = CliAgentsModel(client: { client }, defaults: defaults, streamFactory: { _ in
            CliAgentStream(
                requestProvider: { URLRequest(url: URL(string: "wss://core.test/x")!) },
                makeSocket: { supply.next($0) },
                sleep: { try await gate.sleep($0) },
                random: { 0 }
            )
        })
        var unauthorizedCount = 0
        model.onUnauthorized = { unauthorizedCount += 1 }
        defer { model.stop() }

        model.start()
        await eventually { model.connected && model.loaded }
        model.openSession(key)
        await eventually { model.transcript(key).items.map(\.id) == ["u1", "a1"] }
        s1.push(["type": "queue", "queue": ["sessionKey": key, "paused": false, "entries": [
            ["id": "q-keep", "version": 1, "text": "原排队项", "status": "pending"],
        ]]])
        await eventually { model.queues[key]?.entries.map(\.id) == ["q-keep"] }

        // Start delayed HTTP snapshot, transcript and queue reads right before 4401 closes the stream.
        core.handle { req in
            switch req.path {
            case "/api/cli-agents":
                return .json(["devices": [], "sessions": [cliSessionJSON(key, title: "4401后过期标题")], "requests": []], delay: 0.2)
            case "/api/cli-agents/items":
                return .json([
                    "epoch": 2, "view": "conversation", "more": false,
                    "items": [["id": "u-stale", "ts": 99, "seq": 999, "kind": "user", "text": "过期转录", "turnId": "t9"]],
                ], delay: 0.2)
            case "/api/cli-agents/queue":
                return .json(["queue": ["sessionKey": key, "paused": false, "entries": []]], delay: 0.2)
            default:
                return .json([:])
            }
        }

        let snapBefore = core.recorded("/api/cli-agents").count
        let itemsBefore = core.recorded("/api/cli-agents/items").count
        let queueBefore = core.recorded("/api/cli-agents/queue").count
        Task { await model.refresh() }
        model.reloadTranscript(key)
        Task { _ = await model.refreshQueueAuthoritative(key) }
        await eventually {
            core.recorded("/api/cli-agents").count > snapBefore
                && core.recorded("/api/cli-agents/items").count > itemsBefore
                && core.recorded("/api/cli-agents/queue").count > queueBefore
        }

        // 4401 arrives while all three HTTP reads are in flight.
        s1.finish(code: CliAgentStream.unauthorizedCode)
        await eventually { model.link == .closed(code: CliAgentStream.unauthorizedCode) }
        XCTAssertEqual(unauthorizedCount, 1)

        // Wait for all three delayed HTTP responses to return and verify none of them overwrote model state.
        try? await Task.sleep(for: .milliseconds(300))
        XCTAssertEqual(model.sessions.first?.title, "初始会话")
        XCTAssertEqual(model.transcript(key).items.map(\.id), ["u1", "a1"])
        XCTAssertEqual(model.queues[key]?.entries.map(\.id), ["q-keep"])
    }
}
