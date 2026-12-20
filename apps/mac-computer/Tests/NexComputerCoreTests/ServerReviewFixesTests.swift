import Darwin
import Foundation
import XCTest
@testable import NexComputerCore

private final class BoxedFlag: @unchecked Sendable {
    private let lock = NSLock()
    private var _value = false

    var value: Bool {
        get { lock.lock(); defer { lock.unlock() }; return _value }
        set { lock.lock(); _value = newValue; lock.unlock() }
    }
}

private final class BoxedCounter: @unchecked Sendable {
    private let lock = NSLock()
    private var _value = 0

    @discardableResult
    func increment() -> Int {
        lock.lock()
        defer { lock.unlock() }
        _value += 1
        return _value
    }

    var value: Int {
        lock.lock()
        defer { lock.unlock() }
        return _value
    }
}

private final class BoxedItems<T: Sendable>: @unchecked Sendable {
    private let lock = NSLock()
    private var items: [T] = []

    func append(_ item: T) {
        lock.lock()
        items.append(item)
        lock.unlock()
    }

    var snapshot: [T] {
        lock.lock()
        defer { lock.unlock() }
        return items
    }
}

private final class AsyncGate: @unchecked Sendable {
    private let lock = NSLock()
    private var opened = false
    private var waiters: [CheckedContinuation<Void, Never>] = []

    func wait() async {
        await withCheckedContinuation { (cont: CheckedContinuation<Void, Never>) in
            lock.lock()
            if opened {
                lock.unlock()
                cont.resume()
            } else {
                waiters.append(cont)
                lock.unlock()
            }
        }
    }

    func open() {
        lock.lock()
        opened = true
        let pending = waiters
        waiters.removeAll()
        lock.unlock()
        for cont in pending {
            cont.resume()
        }
    }
}

private struct CancellableMockMCPBackend: MCPBackend {
    let onStart: @Sendable (String) -> Void
    let onCancelled: @Sendable (String) -> Void

    func listTools() throws -> JSONValue {
        ["tools": []]
    }

    func callTool(name: String, arguments: JSONValue) throws -> JSONValue {
        ToolResult.ok("sync:\(name)").toJSON()
    }

    func callToolAsync(name: String, arguments: JSONValue) async throws -> JSONValue {
        onStart(name)
        do {
            try await Task.sleep(nanoseconds: 10_000_000_000)
            return ToolResult.ok("done:\(name)").toJSON()
        } catch {
            onCancelled(name)
            throw ToolError("user_aborted", "request cancelled")
        }
    }
}

final class ServerReviewFixesTests: XCTestCase {
    private func makeShortTempDir(mode: mode_t = 0o700) throws -> URL {
        let base = FileManager.default.temporaryDirectory
        let dir = base.appendingPathComponent("ncr-\(UUID().uuidString.prefix(8))")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        XCTAssertEqual(chmod(dir.path, mode), 0)
        return dir
    }

    private func readJSONLines(from fd: Int32, count: Int, timeoutSeconds: TimeInterval = 3.0) throws -> [JSONValue] {
        let lines = LineBuffer()
        var out: [JSONValue] = []
        var buf = [UInt8](repeating: 0, count: 4096)
        let deadline = Date().addingTimeInterval(timeoutSeconds)
        while out.count < count {
            let remaining = deadline.timeIntervalSinceNow
            if remaining <= 0 { break }
            var pfd = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
            let pr = poll(&pfd, 1, max(1, Int32(remaining * 1000)))
            if pr < 0 {
                if errno == EINTR { continue }
                break
            }
            if pr == 0 { break }
            let n = read(fd, &buf, buf.count)
            if n < 0 {
                if errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK { continue }
                break
            }
            if n == 0 { break }
            for raw in try lines.appendChecked(Data(buf[0 ..< n]), maxLineBytes: LineBuffer.defaultMaxLineBytes) {
                out.append(try JSONValue.parse(raw))
            }
        }
        return out
    }

    // MARK: #4 Emergency stop (`cancel` bypasses maxInFlight and has its own cap)

    func testCancelSucceedsWhenConnectionIsAtMaxInFlight() throws {
        let dir = try makeShortTempDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let sockPath = dir.appendingPathComponent("full.sock").path

        let entered = DispatchSemaphore(value: 0)
        let srv = SocketServer(
            path: sockPath,
            defaultDirectory: dir.appendingPathComponent("def").path,
            maxInFlightPerConnection: 2,
            maxInFlightCancelsPerConnection: 4,
            requestHandler: { line in
                let id = (try? JSONValue.parse(line))?["id"] ?? .null
                entered.signal()
                let stopped = (try? await Task.sleep(nanoseconds: 10_000_000_000)) == nil
                return Wire.resultLine(id: id, ["stopped": .bool(stopped)])
            }
        )
        try srv.start()
        defer { srv.shutdown(timeout: 1.0) }

        let fd = try XCTUnwrap(SocketClient.connect(path: sockPath))
        defer { close(fd) }
        let writer = LineWriter(fd: fd)

        // Fill all 2 normal in-flight slots.
        XCTAssertTrue(writer.write(#"{"id":1,"method":"tools/call","params":{"name":"click"}}"#))
        XCTAssertTrue(writer.write(#"{"id":2,"method":"tools/call","params":{"name":"click"}}"#))
        XCTAssertEqual(entered.wait(timeout: .now() + 2.0), .success)
        XCTAssertEqual(entered.wait(timeout: .now() + 2.0), .success)

        // 3rd normal request must still be rejected with too_many_requests.
        XCTAssertTrue(writer.write(#"{"id":3,"method":"tools/call","params":{"name":"click"}}"#))
        let thirdResp = try readJSONLines(from: fd, count: 1)
        XCTAssertEqual(thirdResp.count, 1)
        XCTAssertEqual(thirdResp[0]["id"]?.intValue, 3)
        XCTAssertEqual(thirdResp[0]["error"]?["code"]?.stringValue, "too_many_requests")

        // While all 2 normal slots are still occupied, `cancel` MUST succeed and stop request 1.
        XCTAssertTrue(writer.write(#"{"id":100,"method":"cancel","params":{"id":1}}"#))
        let cancelAndStopped = try readJSONLines(from: fd, count: 2)
        XCTAssertEqual(cancelAndStopped.count, 2)
        let byId = Dictionary(cancelAndStopped.map { ($0["id"]?.intValue ?? -1, $0) }, uniquingKeysWith: { a, _ in a })
        XCTAssertEqual(byId[100]?["result"]?["cancelled"], .bool(true))
        XCTAssertEqual(byId[1]?["result"]?["stopped"], .bool(true))
        XCTAssertNil(byId[2], "uncancelled request must keep running")
    }

    func testCancelHasDedicatedSmallCapAgainstFlooding() throws {
        var inPipe: [Int32] = [-1, -1]
        var outPipe: [Int32] = [-1, -1]
        XCTAssertEqual(pipe(&inPipe), 0)
        XCTAssertEqual(pipe(&outPipe), 0)
        defer {
            close(inPipe[0]); close(inPipe[1])
            close(outPipe[0]); close(outPipe[1])
        }

        // Fill outPipe kernel buffer so the session's LineWriter blocks on the first queued response,
        // deterministically exercising the dedicated `maxInFlightCancels` cap.
        let origFlags = fcntl(outPipe[1], F_GETFL, 0)
        XCTAssertGreaterThanOrEqual(origFlags, 0)
        XCTAssertEqual(fcntl(outPipe[1], F_SETFL, origFlags | O_NONBLOCK), 0)
        let filler = [UInt8](repeating: 0x20, count: 4096)
        var filledBytes = 0
        while true {
            let wn = Darwin.write(outPipe[1], filler, filler.count)
            if wn > 0 {
                filledBytes += wn
            } else {
                break
            }
        }
        XCTAssertGreaterThan(filledBytes, 0)
        XCTAssertEqual(fcntl(outPipe[1], F_SETFL, origFlags & ~O_NONBLOCK), 0)

        let session = try XCTUnwrap(ConnectionSession(
            inFD: inPipe[0],
            outFD: outPipe[1],
            ownsSocketFD: false,
            maxLineBytes: SocketServer.defaultMaxLineBytes,
            maxInFlight: 2,
            maxInFlightCancels: 2,
            disconnectGraceSeconds: 0.5,
            parsedHandler: { _, _, id in
                Wire.resultLine(id: id, ["ok": .bool(true)])
            },
            onClosed: { _ in }
        ))
        session.start()
        defer {
            session.requestShutdown()
            session.waitForShutdown(until: Date().addingTimeInterval(2.0))
        }

        // Send 3 cancels in a single write while outPipe is full:
        // first 2 consume the dedicated cancel cap (2); 3rd must get too_many_requests.
        let batch =
            #"{"id":10,"method":"cancel","params":{"id":999}}"# + "\n" +
            #"{"id":11,"method":"cancel","params":{"id":999}}"# + "\n" +
            #"{"id":12,"method":"cancel","params":{"id":999}}"# + "\n"
        XCTAssertTrue(batch.withCString { ptr in
            Darwin.write(inPipe[1], ptr, strlen(ptr)) == strlen(ptr)
        })

        // Give the read loop a moment to dispatch all 3 lines while writes are stalled on the full pipe.
        Thread.sleep(forTimeInterval: 0.1)

        // Drain the filler bytes and then read the 3 JSON response lines.
        var drained = 0
        var scratch = [UInt8](repeating: 0, count: 4096)
        while drained < filledBytes {
            let want = min(scratch.count, filledBytes - drained)
            let rn = read(outPipe[0], &scratch, want)
            XCTAssertGreaterThan(rn, 0)
            drained += rn
        }

        let responses = try readJSONLines(from: outPipe[0], count: 3)
        XCTAssertEqual(responses.count, 3)
        let byId = Dictionary(responses.map { ($0["id"]?.intValue ?? -1, $0) }, uniquingKeysWith: { a, _ in a })
        XCTAssertEqual(byId[10]?["result"]?["cancelled"], .bool(false))
        XCTAssertEqual(byId[11]?["result"]?["cancelled"], .bool(false))
        XCTAssertEqual(byId[12]?["error"]?["code"]?.stringValue, "too_many_requests")
    }

    // MARK: #13 Cancel lifecycle (duplicate ID, early queued cancel, completed/writing cancel)

    func testDuplicateInFlightRequestIdIsRejectedAndOriginalStaysCancellable() throws {
        let dir = try makeShortTempDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let sockPath = dir.appendingPathComponent("dup.sock").path

        let enteredCount = BoxedCounter()
        let firstEntered = DispatchSemaphore(value: 0)
        let srv = SocketServer(
            path: sockPath,
            defaultDirectory: dir.appendingPathComponent("def").path,
            parsedRequestHandler: { _, _, requestId in
                let seq = enteredCount.increment()
                if seq == 1 { firstEntered.signal() }
                let stopped = (try? await Task.sleep(nanoseconds: 10_000_000_000)) == nil
                return Wire.resultLine(id: requestId, ["seq": .int(seq), "stopped": .bool(stopped)])
            }
        )
        try srv.start()
        defer { srv.shutdown(timeout: 1.0) }

        let fd = try XCTUnwrap(SocketClient.connect(path: sockPath))
        defer { close(fd) }
        let writer = LineWriter(fd: fd)

        // Start first request with id "dup-1".
        XCTAssertTrue(writer.write(#"{"id":"dup-1","method":"tools/call","params":{"name":"click"}}"#))
        XCTAssertEqual(firstEntered.wait(timeout: .now() + 2.0), .success)

        // Send a second in-flight request with the same id "dup-1": must be rejected with original id.
        XCTAssertTrue(writer.write(#"{"id":"dup-1","method":"tools/call","params":{"name":"click"}}"#))
        let dupResp = try readJSONLines(from: fd, count: 1)
        XCTAssertEqual(dupResp.count, 1)
        XCTAssertEqual(dupResp[0]["id"]?.stringValue, "dup-1")
        XCTAssertEqual(dupResp[0]["error"]?["code"]?.stringValue, "duplicate_request_id")
        XCTAssertEqual(enteredCount.value, 1, "duplicate request must not execute handler")

        // Cancelling "dup-1" must still cancel the first original request.
        XCTAssertTrue(writer.write(#"{"id":"c1","method":"cancel","params":{"id":"dup-1"}}"#))
        let cancelPair = try readJSONLines(from: fd, count: 2)
        XCTAssertEqual(cancelPair.count, 2)
        let byId = Dictionary(cancelPair.map { ($0["id"]?.stringValue ?? "", $0) }, uniquingKeysWith: { a, _ in a })
        XCTAssertEqual(byId["c1"]?["result"]?["cancelled"], .bool(true))
        XCTAssertEqual(byId["dup-1"]?["result"]?["seq"]?.intValue, 1)
        XCTAssertEqual(byId["dup-1"]?["result"]?["stopped"], .bool(true))
    }

    func testEarlyCancelPreservesOriginalRequestIdInWireHandleAndQueuedPhase() async throws {
        // 1. Direct Wire.handle under an already-cancelled Task preserves original request id.
        let cancelledTask = Task<String, Never> {
            while !Task.isCancelled {
                await Task.yield()
            }
            return await Wire.handle(line: #"{"id":"early-99","method":"ping"}"#)
        }
        cancelledTask.cancel()
        let directResp = try JSONValue.parse(await cancelledTask.value)
        XCTAssertEqual(directResp["id"]?.stringValue, "early-99")
        XCTAssertEqual(directResp["error"]?["code"]?.stringValue, "user_aborted")

        // 2. ConnectionSession queued-phase cancel replies with original request id and never invokes handler.
        var inPipe: [Int32] = [-1, -1]
        var outPipe: [Int32] = [-1, -1]
        XCTAssertEqual(pipe(&inPipe), 0)
        XCTAssertEqual(pipe(&outPipe), 0)
        defer {
            close(inPipe[0]); close(inPipe[1])
            close(outPipe[0]); close(outPipe[1])
        }

        let startGate = AsyncGate()
        let queuedReached = DispatchSemaphore(value: 0)
        let handlerCalled = BoxedFlag()

        let session = try XCTUnwrap(ConnectionSession(
            inFD: inPipe[0],
            outFD: outPipe[1],
            ownsSocketFD: false,
            maxLineBytes: SocketServer.defaultMaxLineBytes,
            maxInFlight: 8,
            disconnectGraceSeconds: 1.0,
            parsedHandler: { line, parsed, reqId in
                handlerCalled.value = true
                return await Wire.handle(line: line, parsedRequest: parsed, requestId: reqId)
            },
            onClosed: { _ in },
            beforeTaskStart: { _ in
                queuedReached.signal()
                await startGate.wait()
            }
        ))
        session.start()
        defer {
            startGate.open()
            session.requestShutdown()
            session.waitForShutdown(until: Date().addingTimeInterval(2.0))
        }

        let writer = LineWriter(fd: inPipe[1])
        XCTAssertTrue(writer.write(#"{"id":42,"method":"ping"}"#))
        XCTAssertEqual(queuedReached.wait(timeout: .now() + 2.0), .success)

        // Cancel while still in `.queued`.
        XCTAssertTrue(writer.write(#"{"id":43,"method":"cancel","params":{"id":42}}"#))
        // Second cancel for the already-cancelled queued request must return cancelled: false.
        XCTAssertTrue(writer.write(#"{"id":44,"method":"cancel","params":{"id":42}}"#))

        let cancelResps = try readJSONLines(from: outPipe[0], count: 2)
        XCTAssertEqual(cancelResps.count, 2)
        let cancelById = Dictionary(cancelResps.map { ($0["id"]?.intValue ?? -1, $0) }, uniquingKeysWith: { a, _ in a })
        XCTAssertEqual(cancelById[43]?["result"]?["cancelled"], .bool(true))
        XCTAssertEqual(cancelById[44]?["result"]?["cancelled"], .bool(false))

        // Release start gate and verify original id 42 gets user_aborted without calling handler.
        startGate.open()
        let reqResps = try readJSONLines(from: outPipe[0], count: 1)
        XCTAssertEqual(reqResps.count, 1)
        XCTAssertEqual(reqResps[0]["id"]?.intValue, 42)
        XCTAssertEqual(reqResps[0]["error"]?["code"]?.stringValue, "user_aborted")
        XCTAssertFalse(handlerCalled.value, "request cancelled while queued must not execute handler")
    }

    func testCancelDuringCompletedWriteAndAfterCompletionReturnsFalse() throws {
        var inPipe: [Int32] = [-1, -1]
        var outPipe: [Int32] = [-1, -1]
        XCTAssertEqual(pipe(&inPipe), 0)
        XCTAssertEqual(pipe(&outPipe), 0)
        defer {
            close(inPipe[0]); close(inPipe[1])
            close(outPipe[0]); close(outPipe[1])
        }

        let writeGate = AsyncGate()
        let enteredWritePhase = DispatchSemaphore(value: 0)

        let session = try XCTUnwrap(ConnectionSession(
            inFD: inPipe[0],
            outFD: outPipe[1],
            ownsSocketFD: false,
            maxLineBytes: SocketServer.defaultMaxLineBytes,
            maxInFlight: 8,
            disconnectGraceSeconds: 1.0,
            parsedHandler: { _, _, reqId in
                Wire.resultLine(id: reqId, ["done": .bool(true)])
            },
            onClosed: { _ in },
            beforeWriteResponse: { _ in
                enteredWritePhase.signal()
                await writeGate.wait()
            }
        ))
        session.start()
        defer {
            writeGate.open()
            session.requestShutdown()
            session.waitForShutdown(until: Date().addingTimeInterval(2.0))
        }

        let writer = LineWriter(fd: inPipe[1])
        XCTAssertTrue(writer.write(#"{"id":55,"method":"ping"}"#))
        XCTAssertEqual(enteredWritePhase.wait(timeout: .now() + 2.0), .success)

        // Handler finished and phase transitioned to `.completed` (writing response).
        // Cancel now MUST report cancelled: false.
        XCTAssertTrue(writer.write(#"{"id":56,"method":"cancel","params":{"id":55}}"#))
        let writingCancel = try readJSONLines(from: outPipe[0], count: 1)
        XCTAssertEqual(writingCancel.count, 1)
        XCTAssertEqual(writingCancel[0]["id"]?.intValue, 56)
        XCTAssertEqual(writingCancel[0]["result"]?["cancelled"], .bool(false))

        // Release write gate and confirm request 55 completes with its normal response.
        writeGate.open()
        let reqResp = try readJSONLines(from: outPipe[0], count: 1)
        XCTAssertEqual(reqResp.count, 1)
        XCTAssertEqual(reqResp[0]["id"]?.intValue, 55)
        XCTAssertEqual(reqResp[0]["result"]?["done"], .bool(true))

        // Cancel after full completion MUST also report cancelled: false.
        XCTAssertTrue(writer.write(#"{"id":57,"method":"cancel","params":{"id":55}}"#))
        let afterCancel = try readJSONLines(from: outPipe[0], count: 1)
        XCTAssertEqual(afterCancel.count, 1)
        XCTAssertEqual(afterCancel[0]["id"]?.intValue, 57)
        XCTAssertEqual(afterCancel[0]["result"]?["cancelled"], .bool(false))
    }

    func testRunningRequestRepeatedCancelOnlyReportsTrueOnce() throws {
        let dir = try makeShortTempDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let sockPath = dir.appendingPathComponent("repeat-cancel.sock").path

        let entered = DispatchSemaphore(value: 0)
        let allowFinish = AsyncGate()
        let srv = SocketServer(
            path: sockPath,
            defaultDirectory: dir.appendingPathComponent("def").path,
            parsedRequestHandler: { _, _, reqId in
                entered.signal()
                await allowFinish.wait()
                return Wire.resultLine(id: reqId, ["cancelled": .bool(Task.isCancelled)])
            }
        )
        try srv.start()
        defer {
            allowFinish.open()
            srv.shutdown(timeout: 1.0)
        }

        let fd = try XCTUnwrap(SocketClient.connect(path: sockPath))
        defer { close(fd) }
        let writer = LineWriter(fd: fd)

        XCTAssertTrue(writer.write(#"{"id":66,"method":"tools/call","params":{"name":"click"}}"#))
        XCTAssertEqual(entered.wait(timeout: .now() + 2.0), .success)

        XCTAssertTrue(writer.write(#"{"id":67,"method":"cancel","params":{"id":66}}"#))
        XCTAssertTrue(writer.write(#"{"id":68,"method":"cancel","params":{"id":66}}"#))

        let resps = try readJSONLines(from: fd, count: 2)
        XCTAssertEqual(resps.count, 2)
        let byId = Dictionary(resps.map { ($0["id"]?.intValue ?? -1, $0) }, uniquingKeysWith: { a, _ in a })
        XCTAssertEqual(byId[67]?["result"]?["cancelled"], .bool(true))
        XCTAssertEqual(byId[68]?["result"]?["cancelled"], .bool(false))

        allowFinish.open()
        let finalResp = try readJSONLines(from: fd, count: 1)
        XCTAssertEqual(finalResp.count, 1)
        XCTAssertEqual(finalResp[0]["id"]?.intValue, 66)
        XCTAssertEqual(finalResp[0]["result"]?["cancelled"], .bool(true))
    }

    func testSocketClientRequestAsyncForwardsWireCancelMessageOnTaskCancel() async throws {
        let dir = try makeShortTempDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let sockPath = dir.appendingPathComponent("wire-cancel.sock").path

        let listenFD = socket(AF_UNIX, SOCK_STREAM, 0)
        XCTAssertGreaterThanOrEqual(listenFD, 0)
        defer { close(listenFD) }
        var addr = try SocketClient.address(sockPath)
        XCTAssertEqual(withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(listenFD, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }, 0)
        XCTAssertEqual(listen(listenFD, 4), 0)

        let receivedMethods = BoxedItems<JSONValue>()
        let firstReqSeen = DispatchSemaphore(value: 0)
        let cancelSeen = DispatchSemaphore(value: 0)

        DispatchQueue.global(qos: .userInitiated).async {
            let cfd = accept(listenFD, nil, nil)
            guard cfd >= 0 else { return }
            defer { close(cfd) }
            var on: Int32 = 1
            setsockopt(cfd, SOL_SOCKET, SO_NOSIGPIPE, &on, socklen_t(MemoryLayout<Int32>.size))
            let lines = LineBuffer()
            var buf = [UInt8](repeating: 0, count: 4096)
            while true {
                let n = read(cfd, &buf, buf.count)
                if n <= 0 { break }
                guard let parsed = try? lines.appendChecked(Data(buf[0 ..< n]), maxLineBytes: 4096) else { break }
                for raw in parsed {
                    guard let obj = try? JSONValue.parse(raw) else { continue }
                    receivedMethods.append(obj)
                    if obj["method"]?.stringValue == "tools/call" {
                        firstReqSeen.signal()
                    } else if obj["method"]?.stringValue == "cancel" {
                        let ackId = obj["id"] ?? .null
                        _ = LineWriter(fd: cfd).write(Wire.resultLine(id: ackId, ["cancelled": .bool(true)]))
                        cancelSeen.signal()
                        return
                    }
                }
            }
        }

        let task = Task {
            try await SocketClient.requestAsync(
                path: sockPath,
                method: "tools/call",
                params: ["name": "run_steps", "arguments": [:]],
                timeout: 10.0
            )
        }
        XCTAssertEqual(firstReqSeen.wait(timeout: .now() + 2.0), .success)
        task.cancel()

        XCTAssertEqual(cancelSeen.wait(timeout: .now() + 2.0), .success)
        do {
            _ = try await task.value
            XCTFail("expected user_aborted")
        } catch let error as ToolError {
            XCTAssertEqual(error.code, "user_aborted")
        }

        let cancelMsg = receivedMethods.snapshot.first(where: { $0["method"]?.stringValue == "cancel" })
        XCTAssertEqual(cancelMsg?["params"]?["id"]?.intValue, 1)
    }

    // MARK: #14 Idempotent stop & recycled FD protection

    func testConnectionStopIsIdempotentAndLateWriteFailureDoesNotShutdownRecycledFD() throws {
        var pair: [Int32] = [-1, -1]
        XCTAssertEqual(socketpair(AF_UNIX, SOCK_STREAM, 0, &pair), 0)
        let originalServerFD = pair[0]
        let originalClientFD = pair[1]

        let shutdownCount = BoxedCounter()
        let closeCount = BoxedCounter()
        let handlerEntered = DispatchSemaphore(value: 0)
        let releaseHandler = AsyncGate()

        let session = try XCTUnwrap(ConnectionSession(
            inFD: originalServerFD,
            outFD: originalServerFD,
            ownsSocketFD: true,
            maxLineBytes: SocketServer.defaultMaxLineBytes,
            maxInFlight: 8,
            disconnectGraceSeconds: 0.05,
            parsedHandler: { _, _, reqId in
                handlerEntered.signal()
                await releaseHandler.wait()
                return Wire.resultLine(id: reqId, ["late": .bool(true)])
            },
            onClosed: { _ in },
            socketShutdownOp: { fd in
                shutdownCount.increment()
                _ = Darwin.shutdown(fd, SHUT_RDWR)
            },
            socketCloseOp: { fd in
                closeCount.increment()
                _ = Darwin.close(fd)
            }
        ))
        session.start()

        // Send a request so a Swift task is in-flight, then abruptly disconnect the client.
        XCTAssertTrue(LineWriter(fd: originalClientFD).write(#"{"id":1,"method":"ping"}"#))
        XCTAssertEqual(handlerEntered.wait(timeout: .now() + 2.0), .success)
        close(originalClientFD)

        // Wait until the read loop drains the writer and closes `originalServerFD`.
        XCTAssertTrue(session.waitForLoopExit(until: Date().addingTimeInterval(2.0)))
        XCTAssertEqual(shutdownCount.value, 1)
        XCTAssertEqual(closeCount.value, 1)

        // Allocate a brand-new socketpair so the OS recycles `originalServerFD` (POSIX lowest available fd).
        var newPairs: [[Int32]] = []
        var recycledSide: Int32 = -1
        var peerSide: Int32 = -1
        defer {
            for p in newPairs {
                if p[0] >= 0 { close(p[0]) }
                if p[1] >= 0 { close(p[1]) }
            }
        }
        for _ in 0 ..< 16 {
            var sp: [Int32] = [-1, -1]
            XCTAssertEqual(socketpair(AF_UNIX, SOCK_STREAM, 0, &sp), 0)
            newPairs.append(sp)
            if sp[0] == originalServerFD {
                recycledSide = sp[0]
                peerSide = sp[1]
                break
            }
            if sp[1] == originalServerFD {
                recycledSide = sp[1]
                peerSide = sp[0]
                break
            }
        }
        XCTAssertEqual(recycledSide, originalServerFD, "expected OS to recycle the closed fd number")

        // Now resume the delayed task (whose writeAsync will fail and call abortFromWriteFailure)
        // and also explicitly trigger late failure/shutdown callbacks.
        releaseHandler.open()
        session.abortFromWriteFailure()
        session.requestShutdown()
        session.waitForShutdown(until: Date().addingTimeInterval(2.0))

        XCTAssertEqual(shutdownCount.value, 1, "shutdown must run at most once")
        XCTAssertEqual(closeCount.value, 1, "close must run at most once")

        // Verify the recycled socketpair is completely unaffected and still passes traffic both ways.
        let msg = Data("alive-recycled\n".utf8)
        let wn = msg.withUnsafeBytes { Darwin.write(peerSide, $0.baseAddress!, $0.count) }
        XCTAssertEqual(wn, msg.count)
        var recvBuf = [UInt8](repeating: 0, count: 64)
        let rn = read(recycledSide, &recvBuf, recvBuf.count)
        XCTAssertEqual(rn, msg.count)
        XCTAssertEqual(Data(recvBuf[0 ..< rn]), msg)
    }

    // MARK: #15 Concurrent daemon startup lock & stale dev/inode verification

    func testConcurrentSocketServerStartupAllowsOnlyOneListenerAndPreservesWinnerSocket() throws {
        let dir = try makeShortTempDir()
        defer { try? FileManager.default.removeItem(at: dir) }

        for round in 0 ..< 5 {
            let sockPath = dir.appendingPathComponent("race-\(round).sock").path

            // Pre-populate a stale socket to cover concurrent probe + stale unlink + bind + listen.
            let staleFD = socket(AF_UNIX, SOCK_STREAM, 0)
            XCTAssertGreaterThanOrEqual(staleFD, 0)
            var staleAddr = try SocketClient.address(sockPath)
            let bound = withUnsafePointer(to: &staleAddr) {
                $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                    Darwin.bind(staleFD, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
                }
            }
            XCTAssertEqual(bound, 0)
            close(staleFD)

            let contenders = 4
            let ready = DispatchSemaphore(value: 0)
            let go = DispatchSemaphore(value: 0)
            let group = DispatchGroup()
            let winners = BoxedItems<SocketServer>()
            let errorCodes = BoxedItems<String>()

            for _ in 0 ..< contenders {
                let server = SocketServer(path: sockPath, defaultDirectory: dir.appendingPathComponent("def").path)
                group.enter()
                DispatchQueue.global(qos: .userInitiated).async {
                    ready.signal()
                    go.wait()
                    do {
                        try server.start()
                        winners.append(server)
                    } catch let err as ToolError {
                        errorCodes.append(err.code)
                    } catch {
                        errorCodes.append("unexpected:\(error)")
                    }
                    group.leave()
                }
            }

            for _ in 0 ..< contenders {
                XCTAssertEqual(ready.wait(timeout: .now() + 2.0), .success)
            }
            for _ in 0 ..< contenders {
                go.signal()
            }
            XCTAssertEqual(group.wait(timeout: .now() + 5.0), .success)

            let startedServers = winners.snapshot
            defer {
                for s in startedServers { s.shutdown(timeout: 1.0) }
            }

            XCTAssertEqual(startedServers.count, 1, "round \(round): exactly one server must win")
            XCTAssertEqual(errorCodes.snapshot.count, contenders - 1)
            XCTAssertTrue(
                errorCodes.snapshot.allSatisfy { $0 == "socket_in_use" },
                "round \(round): losing contenders should get socket_in_use, got \(errorCodes.snapshot)"
            )

            // Winner's socket must still exist and answer ping.
            let ping = try SocketClient.request(path: sockPath, method: "ping", timeout: 2.0)
            XCTAssertEqual(ping["version"]?.stringValue, NexComputer.version)

            // Startup lock file must live inside the protected directory with 0600 permissions.
            var lockStat = stat()
            let lockPath = SocketServer.startLockPath(forSocketPath: sockPath)
            XCTAssertEqual(lstat(lockPath, &lockStat), 0)
            XCTAssertEqual(lockStat.st_mode & 0o777, 0o600)
        }
    }

    func testUnlinkStaleSocketRefusesWhenDevOrInodeChanged() throws {
        let dir = try makeShortTempDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let sockPath = dir.appendingPathComponent("inode.sock").path

        // Bind stale socket A and capture its identity.
        let fdA = socket(AF_UNIX, SOCK_STREAM, 0)
        XCTAssertGreaterThanOrEqual(fdA, 0)
        var addrA = try SocketClient.address(sockPath)
        XCTAssertEqual(withUnsafePointer(to: &addrA) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(fdA, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }, 0)
        var stA = stat()
        XCTAssertEqual(lstat(sockPath, &stA), 0)
        let idA = SocketServer.SocketIdentity(dev: stA.st_dev, ino: stA.st_ino)
        close(fdA)

        // Replace path with a different socket B (new inode).
        XCTAssertEqual(unlink(sockPath), 0)
        let fdB = socket(AF_UNIX, SOCK_STREAM, 0)
        XCTAssertGreaterThanOrEqual(fdB, 0)
        defer { close(fdB) }
        var addrB = try SocketClient.address(sockPath)
        XCTAssertEqual(withUnsafePointer(to: &addrB) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(fdB, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }, 0)
        var stB = stat()
        XCTAssertEqual(lstat(sockPath, &stB), 0)
        XCTAssertNotEqual(stB.st_ino, idA.ino)

        XCTAssertThrowsError(try SocketServer.unlinkStaleSocket(path: sockPath, expected: idA)) { error in
            XCTAssertEqual((error as? ToolError)?.code, "socket_in_use")
        }
        // Socket B must remain untouched.
        var stAfter = stat()
        XCTAssertEqual(lstat(sockPath, &stAfter), 0)
        XCTAssertEqual(stAfter.st_ino, stB.st_ino)
    }

    // MARK: #16 MCP cancellation & stdin EOF

    func testMCPNotificationsCancelledForwardsWireCancelWithoutBlockingReadLoop() throws {
        let dir = try makeShortTempDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let sockPath = dir.appendingPathComponent("mcp-cancel.sock").path

        let daemonStarted = DispatchSemaphore(value: 0)
        let daemonCancelled = DispatchSemaphore(value: 0)
        let sawCancel = BoxedFlag()

        let srv = SocketServer(
            path: sockPath,
            defaultDirectory: dir.appendingPathComponent("def").path,
            parsedRequestHandler: { _, _, reqId in
                daemonStarted.signal()
                do {
                    try await Task.sleep(nanoseconds: 10_000_000_000)
                } catch {
                    sawCancel.value = true
                    daemonCancelled.signal()
                    return Wire.errorLine(id: reqId, code: "user_aborted", message: "request cancelled")
                }
                return Wire.resultLine(id: reqId, ToolResult.ok("unexpected").toJSON())
            }
        )
        try srv.start()
        defer { srv.shutdown(timeout: 1.0) }

        var inPipe: [Int32] = [-1, -1]
        var outPipe: [Int32] = [-1, -1]
        XCTAssertEqual(pipe(&inPipe), 0)
        XCTAssertEqual(pipe(&outPipe), 0)
        defer {
            close(inPipe[0])
            close(outPipe[0]); close(outPipe[1])
        }

        let backend = SocketMCPBackend(socketPath: sockPath, explicitSocket: true, noLaunch: true)
        let handler = MCPHandler(backend: backend)
        let serveDone = DispatchSemaphore(value: 0)
        DispatchQueue.global(qos: .userInitiated).async {
            MCPServer.serve(inFD: inPipe[0], outFD: outPipe[1], handler: handler, disconnectGraceSeconds: 1.5)
            serveDone.signal()
        }

        let writer = LineWriter(fd: inPipe[1])
        // Start long-running MCP tool call.
        XCTAssertTrue(writer.write(#"{"jsonrpc":"2.0","id":101,"method":"tools/call","params":{"name":"run_steps","arguments":{}}}"#))
        XCTAssertEqual(daemonStarted.wait(timeout: .now() + 2.0), .success)

        // Read loop must stay responsive while request 101 is running: send `ping` and verify immediate reply.
        XCTAssertTrue(writer.write(#"{"jsonrpc":"2.0","id":102,"method":"ping"}"#))
        let pingResps = try readJSONLines(from: outPipe[0], count: 1, timeoutSeconds: 2.0)
        XCTAssertEqual(pingResps.count, 1)
        XCTAssertEqual(pingResps[0]["id"]?.intValue, 102)
        XCTAssertEqual(pingResps[0]["result"], .object([:]))

        // Send MCP notifications/cancelled for request 101: daemon task must cancel promptly.
        XCTAssertTrue(writer.write(#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":101,"reason":"user stop"}}"#))
        XCTAssertEqual(daemonCancelled.wait(timeout: .now() + 2.0), .success)
        XCTAssertTrue(sawCancel.value)

        // Another ping confirms the MCP loop stays healthy and no spurious response for 101 was emitted.
        XCTAssertTrue(writer.write(#"{"jsonrpc":"2.0","id":103,"method":"ping"}"#))
        let afterPing = try readJSONLines(from: outPipe[0], count: 1, timeoutSeconds: 2.0)
        XCTAssertEqual(afterPing.count, 1)
        XCTAssertEqual(afterPing[0]["id"]?.intValue, 103)

        close(inPipe[1])
        XCTAssertEqual(serveDone.wait(timeout: .now() + 2.0), .success)
    }

    func testMCPStdinEOFCancelsAllInFlightBackendRequests() throws {
        let dir = try makeShortTempDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let sockPath = dir.appendingPathComponent("mcp-eof.sock").path

        let startedCount = BoxedCounter()
        let twoStarted = DispatchSemaphore(value: 0)
        let cancelledCount = BoxedCounter()
        let twoCancelled = DispatchSemaphore(value: 0)

        let srv = SocketServer(
            path: sockPath,
            defaultDirectory: dir.appendingPathComponent("def").path,
            parsedRequestHandler: { _, _, reqId in
                if startedCount.increment() == 2 { twoStarted.signal() }
                do {
                    try await Task.sleep(nanoseconds: 10_000_000_000)
                } catch {
                    if cancelledCount.increment() == 2 { twoCancelled.signal() }
                    return Wire.errorLine(id: reqId, code: "user_aborted", message: "request cancelled")
                }
                return Wire.resultLine(id: reqId, ToolResult.ok("unexpected").toJSON())
            }
        )
        try srv.start()
        defer { srv.shutdown(timeout: 1.0) }

        var inPipe: [Int32] = [-1, -1]
        var outPipe: [Int32] = [-1, -1]
        XCTAssertEqual(pipe(&inPipe), 0)
        XCTAssertEqual(pipe(&outPipe), 0)
        defer {
            close(inPipe[0])
            close(outPipe[0]); close(outPipe[1])
        }

        let backend = SocketMCPBackend(socketPath: sockPath, explicitSocket: true, noLaunch: true)
        let handler = MCPHandler(backend: backend)
        let serveDone = DispatchSemaphore(value: 0)
        DispatchQueue.global(qos: .userInitiated).async {
            MCPServer.serve(inFD: inPipe[0], outFD: outPipe[1], handler: handler, disconnectGraceSeconds: 1.5)
            serveDone.signal()
        }

        let writer = LineWriter(fd: inPipe[1])
        XCTAssertTrue(writer.write(#"{"jsonrpc":"2.0","id":201,"method":"tools/call","params":{"name":"run_steps","arguments":{}}}"#))
        XCTAssertTrue(writer.write(#"{"jsonrpc":"2.0","id":202,"method":"tools/call","params":{"name":"run_steps","arguments":{}}}"#))
        XCTAssertEqual(twoStarted.wait(timeout: .now() + 2.0), .success)

        // Closing stdin must immediately cancel both in-flight daemon requests and terminate serve().
        close(inPipe[1])
        XCTAssertEqual(twoCancelled.wait(timeout: .now() + 2.0), .success)
        XCTAssertEqual(cancelledCount.value, 2)
        XCTAssertEqual(serveDone.wait(timeout: .now() + 2.0), .success)
    }

    // MARK: #17 Line length bounds for MCP input and CLI/MCP backend responses

    func testMCPServerRejectsOversizedInputLineAndCancelsInFlight() throws {
        var inPipe: [Int32] = [-1, -1]
        var outPipe: [Int32] = [-1, -1]
        XCTAssertEqual(pipe(&inPipe), 0)
        XCTAssertEqual(pipe(&outPipe), 0)
        defer {
            close(inPipe[0]); close(inPipe[1])
            close(outPipe[0]); close(outPipe[1])
        }

        let started = DispatchSemaphore(value: 0)
        let cancelled = DispatchSemaphore(value: 0)
        let backend = CancellableMockMCPBackend(
            onStart: { _ in started.signal() },
            onCancelled: { _ in cancelled.signal() }
        )
        let handler = MCPHandler(backend: backend)
        let serveDone = DispatchSemaphore(value: 0)
        DispatchQueue.global(qos: .userInitiated).async {
            MCPServer.serve(
                inFD: inPipe[0],
                outFD: outPipe[1],
                handler: handler,
                maxLineBytes: 128,
                disconnectGraceSeconds: 1.0
            )
            serveDone.signal()
        }

        let writer = LineWriter(fd: inPipe[1])
        XCTAssertTrue(writer.write(#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"slow"}}"#))
        XCTAssertEqual(started.wait(timeout: .now() + 2.0), .success)

        // Send >128 bytes without a newline: must immediately emit protocol error, cancel in-flight task, and exit.
        let oversized = Data(repeating: 0x41, count: 256)
        _ = oversized.withUnsafeBytes { Darwin.write(inPipe[1], $0.baseAddress!, $0.count) }

        XCTAssertEqual(cancelled.wait(timeout: .now() + 2.0), .success)
        XCTAssertEqual(serveDone.wait(timeout: .now() + 2.0), .success)

        let resps = try readJSONLines(from: outPipe[0], count: 1, timeoutSeconds: 2.0)
        XCTAssertEqual(resps.count, 1)
        XCTAssertEqual(resps[0]["id"], .null)
        XCTAssertEqual(resps[0]["error"]?["code"]?.intValue, -32600)
        XCTAssertTrue(resps[0]["error"]?["message"]?.stringValue?.contains("128") == true)
    }

    func testSocketClientAndMCPBackendRejectOversizedBackendResponseWithProtocolError() async throws {
        XCTAssertEqual(SocketClient.defaultMaxResponseLineBytes, 16 * 1024 * 1024)
        XCTAssertEqual(MCPServer.defaultMaxLineBytes, LineBuffer.defaultMaxLineBytes)

        let dir = try makeShortTempDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let sockPath = dir.appendingPathComponent("oversized-resp.sock").path

        // Start a raw Unix socket server that replies with an oversized line without terminating newline
        // (and checks that the client disconnects promptly).
        let listenFD = socket(AF_UNIX, SOCK_STREAM, 0)
        XCTAssertGreaterThanOrEqual(listenFD, 0)
        defer { close(listenFD) }
        var addr = try SocketClient.address(sockPath)
        XCTAssertEqual(withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(listenFD, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }, 0)
        XCTAssertEqual(listen(listenFD, 8), 0)

        let peerClosedCount = BoxedCounter()
        let threeClosed = DispatchSemaphore(value: 0)
        let stopAccept = BoxedFlag()
        defer { stopAccept.value = true }
        DispatchQueue.global(qos: .userInitiated).async {
            while !stopAccept.value {
                let cfd = accept(listenFD, nil, nil)
                guard cfd >= 0 else { break }
                var on: Int32 = 1
                setsockopt(cfd, SOL_SOCKET, SO_NOSIGPIPE, &on, socklen_t(MemoryLayout<Int32>.size))
                DispatchQueue.global(qos: .userInitiated).async {
                    defer { close(cfd) }
                    var reqBuf = [UInt8](repeating: 0, count: 1024)
                    let reqBytes = read(cfd, &reqBuf, reqBuf.count)
                    // Ignore zero-byte liveness probes from DaemonLauncher.ensureRunningAsync -> isAlive().
                    guard reqBytes > 0 else { return }
                    let bigPayload = Data("{\"id\":1,\"result\":{\"blob\":\"\(String(repeating: "x", count: 512))\"}}".utf8)
                    _ = bigPayload.withUnsafeBytes { Darwin.write(cfd, $0.baseAddress!, $0.count) }
                    // Wait for client to close the connection upon exceeding limit.
                    var pfd = pollfd(fd: cfd, events: Int16(POLLIN), revents: 0)
                    if poll(&pfd, 1, 2000) > 0 {
                        var tmp = [UInt8](repeating: 0, count: 16)
                        if read(cfd, &tmp, tmp.count) <= 0 {
                            if peerClosedCount.increment() == 3 { threeClosed.signal() }
                        }
                    }
                }
            }
        }

        // 1. Synchronous CLI SocketClient.request
        XCTAssertThrowsError(
            try SocketClient.request(path: sockPath, method: "ping", timeout: 2.0, maxResponseLineBytes: 128)
        ) { error in
            XCTAssertEqual((error as? ToolError)?.code, "protocol_error")
        }

        // 2. Async SocketClient.requestAsync
        do {
            _ = try await SocketClient.requestAsync(path: sockPath, method: "ping", timeout: 2.0, maxResponseLineBytes: 128)
            XCTFail("expected protocol_error")
        } catch let error as ToolError {
            XCTAssertEqual(error.code, "protocol_error")
        }

        // 3. SocketMCPBackend via MCPHandler
        let mcpBackend = SocketMCPBackend(
            socketPath: sockPath,
            explicitSocket: true,
            noLaunch: true,
            maxResponseLineBytes: 128
        )
        let mcpHandler = MCPHandler(backend: mcpBackend)
        let rawMCPResp = await mcpHandler.handle(
            line: #"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"get_screen_size","arguments":{}}}"#
        )
        let mcpRespStr = try XCTUnwrap(rawMCPResp)
        let mcpResp = try JSONValue.parse(mcpRespStr)
        XCTAssertEqual(mcpResp["result"]?["isError"]?.boolValue, true)
        XCTAssertEqual(mcpResp["result"]?["structuredContent"]?["error_code"]?.stringValue, "protocol_error")

        XCTAssertEqual(threeClosed.wait(timeout: .now() + 2.0), .success)
        XCTAssertEqual(peerClosedCount.value, 3, "client must close backend socket immediately on oversized response")
    }

    // MARK: R2 #1 Effective cancel bypasses saturated invalid-cancel cap under stalled writes

    func testEffectiveCancelSucceedsWhenWriteQueueStalledAndCancelSlotsFullByInvalidCancels() throws {
        var inPipe: [Int32] = [-1, -1]
        var outPipe: [Int32] = [-1, -1]
        XCTAssertEqual(pipe(&inPipe), 0)
        XCTAssertEqual(pipe(&outPipe), 0)
        defer {
            close(inPipe[0]); close(inPipe[1])
            close(outPipe[0]); close(outPipe[1])
        }

        let targetStarted = DispatchSemaphore(value: 0)
        let targetCancelled = DispatchSemaphore(value: 0)
        let session = try XCTUnwrap(ConnectionSession(
            inFD: inPipe[0],
            outFD: outPipe[1],
            ownsSocketFD: false,
            maxLineBytes: SocketServer.defaultMaxLineBytes,
            maxInFlight: 2,
            maxInFlightCancels: 2,
            disconnectGraceSeconds: 1.0,
            parsedHandler: { _, _, id in
                targetStarted.signal()
                do {
                    try await Task.sleep(nanoseconds: 10_000_000_000)
                } catch {
                    targetCancelled.signal()
                    return Wire.errorLine(id: id, code: "user_aborted", message: "request cancelled")
                }
                return Wire.resultLine(id: id, ["ok": .bool(true)])
            },
            onClosed: { _ in }
        ))
        session.start()
        defer {
            session.requestShutdown()
            session.waitForShutdown(until: Date().addingTimeInterval(2.0))
        }

        // Start running target request (id 1) before filling the output pipe.
        XCTAssertTrue(LineWriter(fd: inPipe[1]).write(#"{"id":1,"method":"tools/call","params":{"name":"run_steps"}}"#))
        XCTAssertEqual(targetStarted.wait(timeout: .now() + 2.0), .success)

        // Fill outPipe kernel buffer so LineWriter blocks on the first queued response.
        let origFlags = fcntl(outPipe[1], F_GETFL, 0)
        XCTAssertGreaterThanOrEqual(origFlags, 0)
        XCTAssertEqual(fcntl(outPipe[1], F_SETFL, origFlags | O_NONBLOCK), 0)
        let filler = [UInt8](repeating: 0x20, count: 4096)
        var filledBytes = 0
        while true {
            let wn = Darwin.write(outPipe[1], filler, filler.count)
            if wn > 0 { filledBytes += wn } else { break }
        }
        XCTAssertGreaterThan(filledBytes, 0)
        XCTAssertEqual(fcntl(outPipe[1], F_SETFL, origFlags & ~O_NONBLOCK), 0)

        // Saturate the dedicated cancel cap (2) with ineffective cancels (target 999 does not exist),
        // plus one extra ineffective cancel that hits too_many_requests.
        let invalidBatch =
            #"{"id":10,"method":"cancel","params":{"id":999}}"# + "\n" +
            #"{"id":11,"method":"cancel","params":{"id":999}}"# + "\n" +
            #"{"id":12,"method":"cancel","params":{"id":999}}"# + "\n"
        XCTAssertTrue(invalidBatch.withCString { ptr in
            Darwin.write(inPipe[1], ptr, strlen(ptr)) == strlen(ptr)
        })
        Thread.sleep(forTimeInterval: 0.1)

        // Now send an effective cancel for running request 1 while write queue is still blocked
        // and invalid cancel slots are full. Followed by a duplicate cancel for 1 (now ineffective).
        let effectiveAndRepeat =
            #"{"id":13,"method":"cancel","params":{"id":1}}"# + "\n" +
            #"{"id":14,"method":"cancel","params":{"id":1}}"# + "\n"
        XCTAssertTrue(effectiveAndRepeat.withCString { ptr in
            Darwin.write(inPipe[1], ptr, strlen(ptr)) == strlen(ptr)
        })

        // Target task MUST be cancelled immediately even before outPipe is drained!
        XCTAssertEqual(
            targetCancelled.wait(timeout: .now() + 2.0),
            .success,
            "effective cancel must cancel running task immediately even when write queue is blocked and cancel slots are full"
        )

        // Drain the filler bytes and verify every response.
        var drained = 0
        var scratch = [UInt8](repeating: 0, count: 4096)
        while drained < filledBytes {
            let want = min(scratch.count, filledBytes - drained)
            let rn = read(outPipe[0], &scratch, want)
            XCTAssertGreaterThan(rn, 0)
            drained += rn
        }

        let responses = try readJSONLines(from: outPipe[0], count: 6, timeoutSeconds: 3.0)
        XCTAssertEqual(responses.count, 6)
        let byId = Dictionary(responses.map { ($0["id"]?.intValue ?? -1, $0) }, uniquingKeysWith: { a, _ in a })
        XCTAssertEqual(byId[10]?["result"]?["cancelled"], .bool(false))
        XCTAssertEqual(byId[11]?["result"]?["cancelled"], .bool(false))
        XCTAssertEqual(byId[12]?["error"]?["code"]?.stringValue, "too_many_requests")
        XCTAssertEqual(byId[13]?["result"]?["cancelled"], .bool(true))
        XCTAssertEqual(byId[14]?["error"]?["code"]?.stringValue, "too_many_requests")
        XCTAssertEqual(byId[1]?["error"]?["code"]?.stringValue, "user_aborted")
    }

    // MARK: R2 #6 Shared in-flight request ID uniqueness across normal and control requests

    func testCancelWithDuplicateNormalRequestIdRejectedWithoutCancellingTarget() throws {
        let dir = try makeShortTempDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let sockPath = dir.appendingPathComponent("dup-cancel-id.sock").path

        let entered = DispatchSemaphore(value: 0)
        let cancelled8 = BoxedFlag()
        let srv = SocketServer(
            path: sockPath,
            defaultDirectory: dir.appendingPathComponent("def").path,
            parsedRequestHandler: { _, _, reqId in
                entered.signal()
                do {
                    try await Task.sleep(nanoseconds: 10_000_000_000)
                } catch {
                    if reqId.intValue == 8 { cancelled8.value = true }
                    return Wire.errorLine(id: reqId, code: "user_aborted", message: "request cancelled")
                }
                return Wire.resultLine(id: reqId, ["ok": .bool(true)])
            }
        )
        try srv.start()
        defer { srv.shutdown(timeout: 1.0) }

        let fd = try XCTUnwrap(SocketClient.connect(path: sockPath))
        defer { close(fd) }
        let writer = LineWriter(fd: fd)

        // Two normal in-flight requests with ids 7 and 8.
        XCTAssertTrue(writer.write(#"{"id":7,"method":"tools/call","params":{"name":"click"}}"#))
        XCTAssertTrue(writer.write(#"{"id":8,"method":"tools/call","params":{"name":"click"}}"#))
        XCTAssertEqual(entered.wait(timeout: .now() + 2.0), .success)
        XCTAssertEqual(entered.wait(timeout: .now() + 2.0), .success)

        // Cancel reusing in-flight normal request id 7 targeting 8 MUST fail with duplicate_request_id
        // and MUST NOT cancel request 8.
        XCTAssertTrue(writer.write(#"{"id":7,"method":"cancel","params":{"id":8}}"#))
        let dupResp = try readJSONLines(from: fd, count: 1, timeoutSeconds: 2.0)
        XCTAssertEqual(dupResp.count, 1)
        XCTAssertEqual(dupResp[0]["id"]?.intValue, 7)
        XCTAssertEqual(dupResp[0]["error"]?["code"]?.stringValue, "duplicate_request_id")
        Thread.sleep(forTimeInterval: 0.08)
        XCTAssertFalse(cancelled8.value, "duplicate-id cancel must not cancel target request 8")

        // A valid cancel with a fresh id (as TS NexComputerDriver.sendCancel uses) cancels 8 normally.
        XCTAssertTrue(writer.write(#"{"id":9,"method":"cancel","params":{"id":8}}"#))
        let resps8 = try readJSONLines(from: fd, count: 2, timeoutSeconds: 2.0)
        XCTAssertEqual(resps8.count, 2)
        let byId8 = Dictionary(resps8.map { ($0["id"]?.intValue ?? -1, $0) }, uniquingKeysWith: { a, _ in a })
        XCTAssertEqual(byId8[9]?["result"]?["cancelled"], .bool(true))
        XCTAssertEqual(byId8[8]?["error"]?["code"]?.stringValue, "user_aborted")
        XCTAssertTrue(cancelled8.value)

        // Original request 7 must still be alive and cancellable with another fresh id.
        XCTAssertTrue(writer.write(#"{"id":10,"method":"cancel","params":{"id":7}}"#))
        let resps7 = try readJSONLines(from: fd, count: 2, timeoutSeconds: 2.0)
        XCTAssertEqual(resps7.count, 2)
        let byId7 = Dictionary(resps7.map { ($0["id"]?.intValue ?? -1, $0) }, uniquingKeysWith: { a, _ in a })
        XCTAssertEqual(byId7[10]?["result"]?["cancelled"], .bool(true))
        XCTAssertEqual(byId7[7]?["error"]?["code"]?.stringValue, "user_aborted")
    }

    func testNormalAndControlRequestsRejectDuplicateInFlightControlIdAndReleaseAfterWrite() throws {
        var inPipe: [Int32] = [-1, -1]
        var outPipe: [Int32] = [-1, -1]
        XCTAssertEqual(pipe(&inPipe), 0)
        XCTAssertEqual(pipe(&outPipe), 0)
        defer {
            close(inPipe[0]); close(inPipe[1])
            close(outPipe[0]); close(outPipe[1])
        }

        let runningStarted = DispatchSemaphore(value: 0)
        let runningCancelled = BoxedFlag()
        let pingExecuted = BoxedCounter()
        let session = try XCTUnwrap(ConnectionSession(
            inFD: inPipe[0],
            outFD: outPipe[1],
            ownsSocketFD: false,
            maxLineBytes: SocketServer.defaultMaxLineBytes,
            maxInFlight: 4,
            maxInFlightCancels: 4,
            disconnectGraceSeconds: 1.0,
            parsedHandler: { _, parsed, id in
                if parsed?["method"]?.stringValue == "ping" {
                    pingExecuted.increment()
                    return Wire.resultLine(id: id, ["pong": .bool(true)])
                }
                runningStarted.signal()
                do {
                    try await Task.sleep(nanoseconds: 10_000_000_000)
                } catch {
                    runningCancelled.value = true
                    return Wire.errorLine(id: id, code: "user_aborted", message: "request cancelled")
                }
                return Wire.resultLine(id: id, ["ok": .bool(true)])
            },
            onClosed: { _ in }
        ))
        session.start()
        defer {
            session.requestShutdown()
            session.waitForShutdown(until: Date().addingTimeInterval(2.0))
        }

        // Start running request 1.
        XCTAssertTrue(LineWriter(fd: inPipe[1]).write(#"{"id":1,"method":"tools/call","params":{"name":"click"}}"#))
        XCTAssertEqual(runningStarted.wait(timeout: .now() + 2.0), .success)

        // Fill outPipe so control response id 50 stays in-flight waiting on write.
        let origFlags = fcntl(outPipe[1], F_GETFL, 0)
        XCTAssertGreaterThanOrEqual(origFlags, 0)
        XCTAssertEqual(fcntl(outPipe[1], F_SETFL, origFlags | O_NONBLOCK), 0)
        let filler = [UInt8](repeating: 0x20, count: 4096)
        var filledBytes = 0
        while true {
            let wn = Darwin.write(outPipe[1], filler, filler.count)
            if wn > 0 { filledBytes += wn } else { break }
        }
        XCTAssertGreaterThan(filledBytes, 0)
        XCTAssertEqual(fcntl(outPipe[1], F_SETFL, origFlags & ~O_NONBLOCK), 0)

        // While control request 50's response is queued in the stalled writer:
        // 1) Normal request with id 50 must get duplicate_request_id without running handler.
        // 2) Another cancel with id 50 targeting request 1 must get duplicate_request_id without cancelling 1.
        let batch =
            #"{"id":50,"method":"cancel","params":{"id":999}}"# + "\n" +
            #"{"id":50,"method":"ping"}"# + "\n" +
            #"{"id":50,"method":"cancel","params":{"id":1}}"# + "\n"
        XCTAssertTrue(batch.withCString { ptr in
            Darwin.write(inPipe[1], ptr, strlen(ptr)) == strlen(ptr)
        })
        Thread.sleep(forTimeInterval: 0.1)
        XCTAssertFalse(runningCancelled.value, "duplicate-id control request must not cancel request 1")
        XCTAssertEqual(pingExecuted.value, 0, "duplicate-id normal request must not run handler")

        // Drain filler bytes and read all 3 queued responses for id 50.
        var drained = 0
        var scratch = [UInt8](repeating: 0, count: 4096)
        while drained < filledBytes {
            let want = min(scratch.count, filledBytes - drained)
            let rn = read(outPipe[0], &scratch, want)
            XCTAssertGreaterThan(rn, 0)
            drained += rn
        }

        let resps = try readJSONLines(from: outPipe[0], count: 3, timeoutSeconds: 3.0)
        XCTAssertEqual(resps.count, 3)
        XCTAssertEqual(resps.filter { $0["id"]?.intValue == 50 }.count, 3)
        XCTAssertEqual(resps.filter { $0["result"]?["cancelled"] == .bool(false) }.count, 1)
        XCTAssertEqual(resps.filter { $0["error"]?["code"]?.stringValue == "duplicate_request_id" }.count, 2)
        XCTAssertFalse(runningCancelled.value)
        XCTAssertEqual(pingExecuted.value, 0)

        // Once control response 50 finished writing, id 50 MUST be released and reusable.
        // Give the writeQueue completion callback a brief moment to run releaseCancelSlot.
        Thread.sleep(forTimeInterval: 0.05)
        XCTAssertTrue(LineWriter(fd: inPipe[1]).write(#"{"id":50,"method":"ping"}"#))
        let reuseResp = try readJSONLines(from: outPipe[0], count: 1, timeoutSeconds: 2.0)
        XCTAssertEqual(reuseResp.count, 1)
        XCTAssertEqual(reuseResp[0]["id"]?.intValue, 50)
        XCTAssertEqual(reuseResp[0]["result"]?["pong"], .bool(true))
        XCTAssertEqual(pingExecuted.value, 1)

        // Confirm request 1 is still cancellable afterwards.
        XCTAssertTrue(LineWriter(fd: inPipe[1]).write(#"{"id":51,"method":"cancel","params":{"id":1}}"#))
        let finalResps = try readJSONLines(from: outPipe[0], count: 2, timeoutSeconds: 2.0)
        XCTAssertEqual(finalResps.count, 2)
        let byId = Dictionary(finalResps.map { ($0["id"]?.intValue ?? -1, $0) }, uniquingKeysWith: { a, _ in a })
        XCTAssertEqual(byId[51]?["result"]?["cancelled"], .bool(true))
        XCTAssertEqual(byId[1]?["error"]?["code"]?.stringValue, "user_aborted")
    }

    // MARK: R2 #10 Strict shared response validation (CLI sync + MCP async)

    func testSocketClientAndMCPRejectMalformedBackendResponsesWithProtocolError() async throws {
        let dir = try makeShortTempDir()
        defer { try? FileManager.default.removeItem(at: dir) }

        let validToolJSON = ToolResult.ok("done").toJSON().serialized()
        let cases: [(label: String, rawLine: String)] = [
            ("missing_result_and_error", #"{"id":1}"#),
            ("id_mismatch", #"{"id":2,"result":\#(validToolJSON)}"#),
            ("both_result_and_error", #"{"id":1,"result":\#(validToolJSON),"error":{"code":"x","message":"y"}}"#),
            ("null_result", #"{"id":1,"result":null}"#),
            ("incomplete_tool_result", #"{"id":1,"result":{}}"#),
        ]

        for (idx, testCase) in cases.enumerated() {
            let sockPath = dir.appendingPathComponent("m\(idx).sock").path
            let listenFD = socket(AF_UNIX, SOCK_STREAM, 0)
            XCTAssertGreaterThanOrEqual(listenFD, 0, testCase.label)
            defer { close(listenFD) }
            var addr = try SocketClient.address(sockPath)
            XCTAssertEqual(withUnsafePointer(to: &addr) {
                $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                    Darwin.bind(listenFD, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
                }
            }, 0, testCase.label)
            XCTAssertEqual(listen(listenFD, 8), 0, testCase.label)

            let stopAccept = BoxedFlag()
            defer { stopAccept.value = true }
            let payloadLine = testCase.rawLine
            DispatchQueue.global(qos: .userInitiated).async {
                while !stopAccept.value {
                    let cfd = accept(listenFD, nil, nil)
                    guard cfd >= 0 else { break }
                    var on: Int32 = 1
                    setsockopt(cfd, SOL_SOCKET, SO_NOSIGPIPE, &on, socklen_t(MemoryLayout<Int32>.size))
                    DispatchQueue.global(qos: .userInitiated).async {
                        defer { close(cfd) }
                        var reqBuf = [UInt8](repeating: 0, count: 4096)
                        let n = read(cfd, &reqBuf, reqBuf.count)
                        guard n > 0 else { return }
                        _ = LineWriter(fd: cfd).write(payloadLine)
                    }
                }
            }

            // 0. Non-tools/call (`ping`) must reject envelope violations too (except incomplete_tool_result where `{}` is valid for ping).
            if testCase.label != "incomplete_tool_result" {
                XCTAssertThrowsError(
                    try SocketClient.request(path: sockPath, method: "ping", timeout: 2.0),
                    testCase.label
                ) { error in
                    XCTAssertEqual((error as? ToolError)?.code, "protocol_error", testCase.label)
                }
                do {
                    _ = try await SocketClient.requestAsync(path: sockPath, method: "ping", timeout: 2.0)
                    XCTFail("expected protocol_error for ping \(testCase.label)")
                } catch let error as ToolError {
                    XCTAssertEqual(error.code, "protocol_error", testCase.label)
                }
            }

            // 1. CLI sync SocketClient.request (write tool -> protocol_error, completion 2)
            XCTAssertThrowsError(
                try SocketClient.request(
                    path: sockPath,
                    method: "tools/call",
                    params: ["name": "click", "arguments": [:]],
                    timeout: 2.0
                ),
                testCase.label
            ) { error in
                let toolErr = error as? ToolError
                XCTAssertEqual(toolErr?.code, "protocol_error", testCase.label)
                XCTAssertEqual(toolErr?.completion, 2, testCase.label)
            }

            // 2. CLI sync SocketClient.request (read tool -> protocol_error, completion 1)
            XCTAssertThrowsError(
                try SocketClient.request(
                    path: sockPath,
                    method: "tools/call",
                    params: ["name": "get_screen_size", "arguments": [:]],
                    timeout: 2.0
                ),
                testCase.label
            ) { error in
                let toolErr = error as? ToolError
                XCTAssertEqual(toolErr?.code, "protocol_error", testCase.label)
                XCTAssertEqual(toolErr?.completion, 1, testCase.label)
            }

            // 3. Async SocketClient.requestAsync (write tool -> protocol_error, completion 2)
            do {
                _ = try await SocketClient.requestAsync(
                    path: sockPath,
                    method: "tools/call",
                    params: ["name": "click", "arguments": [:]],
                    timeout: 2.0
                )
                XCTFail("expected protocol_error for \(testCase.label)")
            } catch let error as ToolError {
                XCTAssertEqual(error.code, "protocol_error", testCase.label)
                XCTAssertEqual(error.completion, 2, testCase.label)
            }

            // 4. Full MCPHandler + SocketMCPBackend path (write tool -> completion 2; read tool -> completion 1)
            let mcpBackend = SocketMCPBackend(socketPath: sockPath, explicitSocket: true, noLaunch: true)
            let mcpHandler = MCPHandler(backend: mcpBackend)

            let writeRaw = await mcpHandler.handle(
                line: #"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"click","arguments":{}}}"#
            )
            let writeResp = try JSONValue.parse(try XCTUnwrap(writeRaw))
            XCTAssertEqual(writeResp["result"]?["isError"]?.boolValue, true, testCase.label)
            XCTAssertEqual(writeResp["result"]?["structuredContent"]?["error_code"]?.stringValue, "protocol_error", testCase.label)
            XCTAssertEqual(writeResp["result"]?["structuredContent"]?["completion"]?.intValue, 2, testCase.label)

            let readRaw = await mcpHandler.handle(
                line: #"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"get_screen_size","arguments":{}}}"#
            )
            let readResp = try JSONValue.parse(try XCTUnwrap(readRaw))
            XCTAssertEqual(readResp["result"]?["isError"]?.boolValue, true, testCase.label)
            XCTAssertEqual(readResp["result"]?["structuredContent"]?["error_code"]?.stringValue, "protocol_error", testCase.label)
            XCTAssertEqual(readResp["result"]?["structuredContent"]?["completion"]?.intValue, 1, testCase.label)
        }
    }

    // MARK: R2 #15 Overlong socket path fails without leaking listening fd

    private func countOpenSocketFDs() -> Int {
        var count = 0
        var st = stat()
        for fd: Int32 in 0 ..< 4096 {
            if fstat(fd, &st) == 0 && (st.st_mode & S_IFMT) == S_IFSOCK {
                count += 1
            }
        }
        return count
    }

    func testSocketServerOverlongPathFailsWithoutLeakingSocketFDs() throws {
        let dir = try makeShortTempDir(mode: 0o700)
        defer { try? FileManager.default.removeItem(at: dir) }

        let sunPathCapacity = MemoryLayout.size(ofValue: sockaddr_un().sun_path)
        let padCount = max(1, sunPathCapacity - dir.path.utf8.count + 24)
        let longPath = dir.appendingPathComponent(String(repeating: "a", count: padCount) + ".sock").path
        XCTAssertGreaterThanOrEqual(longPath.utf8.count, sunPathCapacity)

        let socketFDsBefore = countOpenSocketFDs()
        for _ in 0 ..< 32 {
            let srv = SocketServer(path: longPath, defaultDirectory: dir.appendingPathComponent("def").path)
            XCTAssertThrowsError(try srv.start()) { error in
                let toolErr = error as? ToolError
                XCTAssertEqual(toolErr?.code, "socket_failed")
                XCTAssertTrue(toolErr?.message.contains("too long") == true)
            }
        }
        let socketFDsAfter = countOpenSocketFDs()

        XCTAssertEqual(socketFDsAfter, socketFDsBefore, "overlong socket path startup failures must not leak socket fds")
        XCTAssertFalse(
            FileManager.default.fileExists(atPath: SocketServer.startLockPath(forSocketPath: longPath)),
            "overlong socket path must fail before creating startup lock file"
        )
    }
}
