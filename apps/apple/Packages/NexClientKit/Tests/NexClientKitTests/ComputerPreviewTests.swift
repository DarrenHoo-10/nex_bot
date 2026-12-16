import XCTest
@testable import NexClientKit

final class ComputerPreviewTests: XCTestCase {

    // MARK: - Binary frame header parsing

    func testViewerFrameEncodeDecodeRoundTripAndByteLayout() throws {
        let jpeg = Data([0xFF, 0xD8, 0xFF, 0xE0, 0x11, 0x22, 0x33, 0xFF, 0xD9])
        let capturedAt: Double = 1_797_392_565_123.5
        let original = ComputerViewerFrame(seq: 0x0102_0304, width: 960, height: 600, capturedAt: capturedAt, jpeg: jpeg)
        let encoded = original.encode()

        XCTAssertEqual(encoded.count, ComputerPreviewProtocol.frameHeaderBytes + jpeg.count)
        let bytes = [UInt8](encoded)
        // [u8 0x21][u32 LE seq][u16 LE width][u16 LE height][f64 LE capturedAt][JPEG]
        XCTAssertEqual(bytes[0], 0x21)
        XCTAssertEqual(Array(bytes[1...4]), [0x04, 0x03, 0x02, 0x01])
        XCTAssertEqual(Array(bytes[5...6]), [0xC0, 0x03]) // 960 = 0x03C0
        XCTAssertEqual(Array(bytes[7...8]), [0x58, 0x02]) // 600 = 0x0258

        var expectedBits = capturedAt.bitPattern.littleEndian
        let expectedTsBytes = withUnsafeBytes(of: &expectedBits) { Array($0) }
        XCTAssertEqual(Array(bytes[9...16]), expectedTsBytes)
        XCTAssertEqual(Data(bytes[17...]), jpeg)

        let decoded = try XCTUnwrap(ComputerViewerFrame.decode(encoded))
        XCTAssertEqual(decoded, original)

        // Subrange Data slice with non-zero startIndex must decode identically.
        var padded = Data([0xAA, 0xBB, 0xCC])
        padded.append(encoded)
        let slice = padded.dropFirst(3)
        XCTAssertEqual(ComputerViewerFrame.decode(slice), original)
    }

    func testViewerFrameRejectsShortOrWrongKind() {
        // Empty and shorter than 17-byte header
        XCTAssertNil(ComputerViewerFrame.decode(Data()))
        XCTAssertNil(ComputerViewerFrame.decode(Data([0x21])))
        XCTAssertNil(ComputerViewerFrame.decode(Data(repeating: 0x21, count: 16)))
        // Exactly 17 bytes (missing JPEG body) must return nil per decodeViewerFrame (`byteLength <= 17`)
        XCTAssertNil(ComputerViewerFrame.decode(Data([0x21] + Array(repeating: UInt8(0), count: 16))))

        // Wrong kind byte with valid payload length
        var wrongKind = ComputerViewerFrame(seq: 1, width: 640, height: 420, capturedAt: 1000, jpeg: Data([0xFF, 0xD8])).encode()
        wrongKind[0] = 0x01
        XCTAssertNil(ComputerViewerFrame.decode(wrongKind))
        wrongKind[0] = 0x20
        XCTAssertNil(ComputerViewerFrame.decode(wrongKind))
        wrongKind[0] = 0xFF
        XCTAssertNil(ComputerViewerFrame.decode(wrongKind))
    }

    // MARK: - ViewerMessage JSON decoding

    func testViewerMessageDecodesAllVariants() throws {
        // state with all optional fields
        let liveJSON = #"{"type":"state","taskId":"t1","status":"live","deviceId":"d1","deviceName":"Fan 的 Mac mini","app":"Safari","title":"GitHub"}"#
        let liveMsg = try XCTUnwrap(ComputerViewerMessage.parse(Data(liveJSON.utf8)))
        XCTAssertEqual(liveMsg, .state(ComputerViewerStateMessage(
            taskId: "t1",
            status: .live,
            reason: nil,
            deviceId: "d1",
            deviceName: "Fan 的 Mac mini",
            app: "Safari",
            title: "GitHub"
        )))

        // paused with every ComputerPreviewPauseReason
        for pauseReason in [
            ComputerPreviewPauseReason.noWindow, .desktopScope, .windowGone,
            .windowHidden, .screenLocked, .permission, .captureFailed,
        ] {
            let json = #"{"type":"state","taskId":"t1","status":"paused","reason":"\#(pauseReason.rawValue)"}"#
            guard case .state(let st)? = ComputerViewerMessage.parse(Data(json.utf8)) else {
                return XCTFail("Expected paused state for \(pauseReason.rawValue)")
            }
            XCTAssertEqual(st.status, .paused)
            XCTAssertEqual(st.pauseReason, pauseReason)
        }

        // ended with every ComputerViewerEndReason
        for endReason in [
            ComputerViewerEndReason.finished, .cancelled, .failed,
            .deviceOffline, .sessionLost, .notFound,
        ] {
            let json = #"{"type":"state","taskId":"t1","status":"ended","reason":"\#(endReason.rawValue)"}"#
            guard case .state(let st)? = ComputerViewerMessage.parse(Data(json.utf8)) else {
                return XCTFail("Expected ended state for \(endReason.rawValue)")
            }
            XCTAssertEqual(st.status, .ended)
            XCTAssertEqual(st.endReason, endReason)
        }

        // waiting & unsupported
        let waiting = try XCTUnwrap(ComputerViewerMessage.parse(Data(#"{"type":"state","taskId":"t1","status":"waiting"}"#.utf8)))
        XCTAssertEqual(waiting, .state(ComputerViewerStateMessage(taskId: "t1", status: .waiting)))

        let unsupported = try XCTUnwrap(ComputerViewerMessage.parse(Data(#"{"type":"state","taskId":"t1","status":"unsupported"}"#.utf8)))
        XCTAssertEqual(unsupported, .state(ComputerViewerStateMessage(taskId: "t1", status: .unsupported)))

        // step (known + unknown status fallback)
        let stepJSON = #"{"type":"step","callId":"c1","text":"点击按钮「发送」","status":"running","at":1797392565000}"#
        let stepMsg = try XCTUnwrap(ComputerViewerMessage.parse(Data(stepJSON.utf8)))
        XCTAssertEqual(stepMsg, .step(ComputerViewerStep(callId: "c1", text: "点击按钮「发送」", status: .running, at: 1_797_392_565_000)))

        let unknownStepJSON = #"{"type":"step","callId":"c2","text":"未来状态","status":"future_status","at":1797392566000}"#
        let unknownStep = try XCTUnwrap(ComputerViewerMessage.parse(Data(unknownStepJSON.utf8)))
        XCTAssertEqual(unknownStep, .step(ComputerViewerStep(callId: "c2", text: "未来状态", status: .unknown, at: 1_797_392_566_000)))

        // tick & pong
        let tickMsg = try XCTUnwrap(ComputerViewerMessage.parse(Data(#"{"type":"tick","capturedAt":1797392567000}"#.utf8)))
        XCTAssertEqual(tickMsg, .tick(capturedAt: 1_797_392_567_000))

        let pongMsg = try XCTUnwrap(ComputerViewerMessage.parse(Data(#"{"type":"pong"}"#.utf8)))
        XCTAssertEqual(pongMsg, .pong)

        // Unknown / invalid JSON
        XCTAssertNil(ComputerViewerMessage.parse(Data(#"{"type":"mystery"}"#.utf8)))
        XCTAssertNil(ComputerViewerMessage.parse(Data("not json".utf8)))
    }

    // MARK: - State reducer (tick liveness, ended no reconnect, max 3 visible steps)

    func testStateMergingTickLivenessAndDelayDetection() {
        var state = ComputerPreviewState(taskId: "t1", deviceName: "Mac mini")
        state.apply(linkPhase: .open, now: 100)
        state.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .live, app: "Safari", title: "Docs")), now: 100)
        XCTAssertEqual(state.windowSubtitle, "Safari · Docs")
        var sameName = ComputerPreviewState(taskId: "t2", app: "NexComputer Fixture", title: "NexComputer Fixture")
        XCTAssertEqual(sameName.windowSubtitle, "NexComputer Fixture")
        sameName.title = nil
        XCTAssertEqual(sameName.windowSubtitle, "NexComputer Fixture")
        XCTAssertFalse(state.isDelayed(now: 105.9))
        XCTAssertTrue(state.isDelayed(now: 106.0))

        // pong does NOT refresh media activity
        state.apply(.pong, now: 106.5)
        XCTAssertTrue(state.isDelayed(now: 106.5))

        // tick refreshes activity timestamp
        state.apply(.tick(capturedAt: 1_797_000_000_000), now: 107.0)
        XCTAssertFalse(state.isDelayed(now: 112.5))
        XCTAssertTrue(state.isDelayed(now: 113.0))

        // binary frame also refreshes activity and sets hasFrame
        let frame = ComputerViewerFrame(seq: 1, width: 640, height: 420, capturedAt: 1_797_000_002_000, jpeg: Data([0xFF, 0xD8]))
        state.apply(frame: frame, now: 114.0)
        XCTAssertTrue(state.hasFrame)
        XCTAssertEqual(state.lastFrameSeq, 1)
        XCTAssertFalse(state.isDelayed(now: 119.5))
    }

    func testStateMergingKeepsLatestThreeStepsAndUpdatesInPlace() {
        var state = ComputerPreviewState(taskId: "t1")
        state.apply(.step(ComputerViewerStep(callId: "c1", text: "步骤 1", status: .done, at: 100)), now: 1)
        state.apply(.step(ComputerViewerStep(callId: "c2", text: "步骤 2", status: .done, at: 200)), now: 2)
        state.apply(.step(ComputerViewerStep(callId: "c3", text: "步骤 3", status: .done, at: 300)), now: 3)
        state.apply(.step(ComputerViewerStep(callId: "c4", text: "步骤 4", status: .running, at: 400)), now: 4)
        state.apply(.step(ComputerViewerStep(callId: "c5", text: "步骤 5", status: .running, at: 500)), now: 5)

        XCTAssertEqual(state.steps.map(\.callId), ["c5", "c4", "c3"])
        XCTAssertEqual(state.latestStep?.callId, "c5")
        XCTAssertEqual(state.earlierSteps.map(\.callId), ["c4", "c3"])

        // Updating an existing step in place does not evict older visible steps
        state.apply(.step(ComputerViewerStep(callId: "c5", text: "步骤 5（完成）", status: .done, at: 500)), now: 6)
        XCTAssertEqual(state.steps.map(\.callId), ["c5", "c4", "c3"])
        XCTAssertEqual(state.latestStep?.status, .done)
        XCTAssertEqual(state.latestStep?.text, "步骤 5（完成）")

        // Out-of-order replay of an older step is dropped
        state.apply(.step(ComputerViewerStep(callId: "c0", text: "更早步骤", status: .done, at: 50)), now: 7)
        XCTAssertEqual(state.steps.map(\.callId), ["c5", "c4", "c3"])
    }

    func testStateEndedDisablesReconnectAndClearsStopping() {
        var state = ComputerPreviewState(taskId: "t1", linkPhase: .open, viewerStatus: .live, isStopping: true)
        XCTAssertTrue(state.shouldReconnect)
        state.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .ended, reason: "cancelled")), now: 50)
        XCTAssertTrue(state.isEnded)
        XCTAssertFalse(state.shouldReconnect)
        XCTAssertFalse(state.isStopping)
        XCTAssertEqual(state.endReason, .cancelled)

        // Unauthorized close code maps to session_lost ended when not yet ended
        var authState = ComputerPreviewState(taskId: "t2", linkPhase: .connecting)
        authState.apply(linkPhase: .closed(code: ComputerPreviewStream.unauthorizedCode), now: 60)
        XCTAssertTrue(authState.isEnded)
        XCTAssertFalse(authState.shouldReconnect)
        XCTAssertEqual(authState.endReason, .sessionLost)
    }

    // MARK: - Pointer decoding & state reducer

    func testViewerStepPointerDecodesValidValuesAndSanitizesInvalidOnes() throws {
        // Valid normalized values including 0/1 boundaries
        let validCases: [(String, ComputerViewerPointer)] = [
            (#"{"x":0.25,"y":0.75}"#, ComputerViewerPointer(x: 0.25, y: 0.75)),
            (#"{"x":0,"y":0}"#, ComputerViewerPointer(x: 0, y: 0)),
            (#"{"x":1,"y":1}"#, ComputerViewerPointer(x: 1, y: 1)),
            (#"{"x":0.875,"y":0.257142857}"#, ComputerViewerPointer(x: 0.875, y: 0.257142857)),
        ]
        for (index, (pointerJSON, expected)) in validCases.enumerated() {
            let json = #"{"type":"step","callId":"ok-\#(index)","text":"点击按钮","status":"done","at":1000,"pointer":\#(pointerJSON)}"#
            let msg = try XCTUnwrap(ComputerViewerMessage.parse(Data(json.utf8)))
            guard case .step(let step) = msg else {
                return XCTFail("Expected step message for case \(index)")
            }
            XCTAssertEqual(step.callId, "ok-\(index)")
            XCTAssertEqual(step.status, .done)
            XCTAssertEqual(step.pointer, expected)
        }

        // Round-trip Codable on ComputerViewerPointer and ComputerViewerStep
        let stepWithPointer = ComputerViewerStep(
            callId: "rt-1",
            text: "点击",
            status: .done,
            at: 2000,
            pointer: ComputerViewerPointer(x: 0.4, y: 0.6)
        )
        let encoded = try JSONEncoder().encode(stepWithPointer)
        let decoded = try JSONDecoder().decode(ComputerViewerStep.self, from: encoded)
        XCTAssertEqual(decoded, stepWithPointer)

        // Legacy 4-argument initializer keeps pointer == nil
        let legacyStep = ComputerViewerStep(callId: "legacy", text: "旧步骤", status: .done, at: 3000)
        XCTAssertNil(legacyStep.pointer)

        // Invalid pointer payloads must nil out `pointer` while preserving the step itself
        let invalidPointerPayloads: [(label: String, json: String)] = [
            ("negative x", #"{"x":-0.01,"y":0.5}"#),
            ("x > 1", #"{"x":1.01,"y":0.5}"#),
            ("negative y", #"{"x":0.5,"y":-1}"#),
            ("y > 1", #"{"x":0.5,"y":2.5}"#),
            ("NaN string", #"{"x":"NaN","y":0.5}"#),
            ("Infinity string", #"{"x":0.5,"y":"Infinity"}"#),
            ("numeric string x", #"{"x":"0.5","y":0.5}"#),
            ("numeric string y", #"{"x":0.5,"y":"0.25"}"#),
            ("string pointer", #""0.5,0.5""#),
            ("missing y", #"{"x":0.5}"#),
            ("missing x", #"{"y":0.5}"#),
            ("empty object", #"{}"#),
            ("array", #"[0.5,0.5]"#),
            ("bool", #"{"x":true,"y":0.5}"#),
            ("null", #"null"#),
        ]
        for (index, item) in invalidPointerPayloads.enumerated() {
            let json = #"{"type":"step","callId":"bad-\#(index)","text":"点击按钮","status":"done","at":1000,"pointer":\#(item.json)}"#
            let msg = try XCTUnwrap(ComputerViewerMessage.parse(Data(json.utf8)), "Step must still decode for \(item.label)")
            guard case .step(let step) = msg else {
                return XCTFail("Expected step message for \(item.label)")
            }
            XCTAssertEqual(step.callId, "bad-\(index)", "callId mismatch for \(item.label)")
            XCTAssertEqual(step.text, "点击按钮")
            XCTAssertEqual(step.status, .done)
            XCTAssertNil(step.pointer, "Expected nil pointer for \(item.label)")
        }

        // Non-finite doubles (NaN / +Inf / -Inf) decoded via nonConformingFloatDecodingStrategy must also become nil
        let nonConformingDecoder = JSONDecoder()
        nonConformingDecoder.nonConformingFloatDecodingStrategy = .convertFromString(
            positiveInfinity: "Infinity",
            negativeInfinity: "-Infinity",
            nan: "NaN"
        )
        for token in ["NaN", "Infinity", "-Infinity"] {
            let json = #"{"type":"step","callId":"nf-\#(token)","text":"点击","status":"done","at":1000,"pointer":{"x":"\#(token)","y":0.5}}"#
            let msg = try nonConformingDecoder.decode(ComputerViewerMessage.self, from: Data(json.utf8))
            guard case .step(let step) = msg else {
                return XCTFail("Expected step message for non-finite \(token)")
            }
            XCTAssertNil(step.pointer, "Expected nil pointer for non-finite \(token)")
        }
    }

    func testStatePointerMarkLifecycleVisibilityAndClearing() {
        XCTAssertEqual(ComputerPreviewState.pointerMarkDuration, 1.2, accuracy: 0.0001)

        var state = ComputerPreviewState(taskId: "t1", linkPhase: .open, viewerStatus: .live, hasFrame: true)
        XCTAssertNil(state.pointerMark)
        XCTAssertFalse(state.isPointerMarkVisible(now: 100))

        // running and failed steps must NOT set pointerMark even if pointer is attached
        state.apply(.step(ComputerViewerStep(
            callId: "c-run",
            text: "点击",
            status: .running,
            at: 100,
            pointer: ComputerViewerPointer(x: 0.2, y: 0.3)
        )), now: 100)
        XCTAssertNil(state.pointerMark)

        state.apply(.step(ComputerViewerStep(
            callId: "c-fail",
            text: "点击",
            status: .failed,
            at: 200,
            pointer: ComputerViewerPointer(x: 0.2, y: 0.3)
        )), now: 101)
        XCTAssertNil(state.pointerMark)

        // done step with valid pointer records pointerMark at local `now`
        state.apply(.step(ComputerViewerStep(
            callId: "c-done-1",
            text: "点击按钮「通过审批」",
            status: .done,
            at: 300,
            pointer: ComputerViewerPointer(x: 0.875, y: 0.25)
        )), now: 200.0)
        XCTAssertEqual(
            state.pointerMark,
            ComputerPointerMark(x: 0.875, y: 0.25, callId: "c-done-1", receivedAt: 200.0)
        )

        // Visibility window: [receivedAt, receivedAt + 1.2)
        XCTAssertFalse(state.isPointerMarkVisible(now: 199.9))
        XCTAssertTrue(state.isPointerMarkVisible(now: 200.0))
        XCTAssertTrue(state.isPointerMarkVisible(now: 200.6))
        XCTAssertTrue(state.isPointerMarkVisible(now: 201.19))
        XCTAssertFalse(state.isPointerMarkVisible(now: 201.2))
        XCTAssertFalse(state.isPointerMarkVisible(now: 202.0))

        // Subsequent running/failed steps do not overwrite an existing mark
        state.apply(.step(ComputerViewerStep(
            callId: "c-run-2",
            text: "滚动",
            status: .running,
            at: 350,
            pointer: ComputerViewerPointer(x: 0.1, y: 0.1)
        )), now: 200.2)
        XCTAssertEqual(state.pointerMark?.callId, "c-done-1")

        // New done step with pointer replaces pointerMark
        state.apply(.step(ComputerViewerStep(
            callId: "c-done-2",
            text: "点击确定",
            status: .done,
            at: 400,
            pointer: ComputerViewerPointer(x: 0.5, y: 0.5)
        )), now: 200.5)
        XCTAssertEqual(
            state.pointerMark,
            ComputerPointerMark(x: 0.5, y: 0.5, callId: "c-done-2", receivedAt: 200.5)
        )

        // Transitioning to paused clears pointerMark
        state.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .paused, reason: "window_hidden")), now: 200.6)
        XCTAssertNil(state.pointerMark)
        XCTAssertFalse(state.isPointerMarkVisible(now: 200.6))

        // Transitioning to unsupported clears pointerMark
        state.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .live)), now: 210.0)
        state.apply(.step(ComputerViewerStep(
            callId: "c-done-3",
            text: "点击",
            status: .done,
            at: 500,
            pointer: ComputerViewerPointer(x: 0.3, y: 0.4)
        )), now: 210.0)
        XCTAssertNotNil(state.pointerMark)
        state.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .unsupported)), now: 210.1)
        XCTAssertNil(state.pointerMark)

        // Transitioning to ended clears pointerMark
        state.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .live)), now: 220.0)
        state.apply(.step(ComputerViewerStep(
            callId: "c-done-4",
            text: "点击",
            status: .done,
            at: 600,
            pointer: ComputerViewerPointer(x: 0.6, y: 0.7)
        )), now: 220.0)
        XCTAssertNotNil(state.pointerMark)
        state.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .ended, reason: "finished")), now: 220.1)
        XCTAssertNil(state.pointerMark)

        // Unauthorized close code also transitions to ended and clears pointerMark
        var authState = ComputerPreviewState(taskId: "t2", linkPhase: .open, viewerStatus: .live)
        authState.apply(.step(ComputerViewerStep(
            callId: "c-auth",
            text: "点击",
            status: .done,
            at: 700,
            pointer: ComputerViewerPointer(x: 0.5, y: 0.5)
        )), now: 300.0)
        XCTAssertNotNil(authState.pointerMark)
        authState.apply(linkPhase: .closed(code: ComputerPreviewStream.unauthorizedCode), now: 300.2)
        XCTAssertNil(authState.pointerMark)
    }

    // MARK: - Stream WebSocket lifecycle (ping, backoff, no reconnect after ended)

    func testCoreClientComputerStreamRequestBuildsAuthorizedWebSocketURL() throws {
        let client = CoreClient(origin: try CoreOrigin("https://core.example.test"), token: "tok-123")
        let req = try XCTUnwrap(client.computerStreamRequest(taskID: "task/42"))
        XCTAssertEqual(req.url?.scheme, "wss")
        XCTAssertEqual(req.url?.path, "/api/computer/stream")
        let items = URLComponents(url: try XCTUnwrap(req.url), resolvingAgainstBaseURL: false)?.queryItems
        XCTAssertEqual(items?.first(where: { $0.name == "taskId" })?.value, "task/42")
        XCTAssertEqual(req.value(forHTTPHeaderField: "Authorization"), "Bearer tok-123")
    }

    func testReconnectDelayBackoffRange() {
        XCTAssertEqual(
            (0..<6).map { ComputerPreviewStream.reconnectDelay(attempt: $0, random: 0) },
            [0.5, 1.0, 2.0, 4.0, 5.0, 5.0]
        )
        XCTAssertEqual(ComputerPreviewStream.reconnectDelay(attempt: 10, random: 1.0), 5.0)
        XCTAssertGreaterThanOrEqual(ComputerPreviewStream.reconnectDelay(attempt: 0, random: 1.0), 0.5)
    }

    func testStreamStopsReconnectingAfterEndedAndOnlySendsPing() async {
        let socket = PreviewFakeSocket()
        let supply = PreviewSocketSupply([socket])
        let gate = PreviewSleepGate()
        let request = URLRequest(url: URL(string: "wss://core.test/api/computer/stream?taskId=t1")!)
        let stream = ComputerPreviewStream(
            requestProvider: { request },
            makeSocket: { supply.next($0) },
            sleep: { try await gate.sleep($0) },
            random: { 0 },
            now: { 1000 }
        )
        let log = PreviewEventLog()
        let consumer = Task { for await event in stream.events { await log.add(event) } }
        defer { consumer.cancel() }

        await stream.start()
        await eventually { await stream.currentPhase() == .open }

        // Release one 15s ping tick and verify client only sends {"type":"ping"}
        await gate.releasePing()
        await eventually { socket.sentTypes() == ["ping"] }

        // Push an invalid-kind binary frame (must be ignored) followed by a valid frame
        let validFrame = ComputerViewerFrame(seq: 7, width: 640, height: 420, capturedAt: 2000, jpeg: Data([0xFF, 0xD8, 0xFF, 0xD9]))
        socket.pushData(Data([0x99, 0x01, 0x02]))
        socket.pushData(validFrame.encode())
        await eventually { await log.frames.count == 1 }
        let receivedFrame = await log.frames.first
        XCTAssertEqual(receivedFrame, validFrame)

        // Server sends ended and closes socket -> stream must NOT reconnect
        socket.pushJSON(["type": "state", "taskId": "t1", "status": "ended", "reason": "finished"])
        socket.finish(code: 1000)
        await eventually { await stream.hasEnded() }
        try? await Task.sleep(for: .milliseconds(50))

        XCTAssertEqual(supply.count, 1, "must not reconnect after receiving ended")
        let waits = await gate.reconnectWaits()
        XCTAssertTrue(waits.isEmpty)
        await stream.finish()
    }

    func testStreamReconnectsWithBackoffWhenTaskRemainsActive() async {
        let first = PreviewFakeSocket()
        let second = PreviewFakeSocket()
        let supply = PreviewSocketSupply([first, second])
        let gate = PreviewSleepGate()
        let request = URLRequest(url: URL(string: "wss://core.test/api/computer/stream?taskId=t1")!)
        let stream = ComputerPreviewStream(
            requestProvider: { request },
            makeSocket: { supply.next($0) },
            shouldReconnect: { true },
            sleep: { try await gate.sleep($0) },
            random: { 0 },
            now: { 1000 }
        )

        await stream.start()
        await eventually { await stream.currentPhase() == .open }
        first.finish(code: 1006)
        await eventually { await gate.reconnectWaits() == [0.5] }
        let phaseWhileReconnecting = await stream.currentPhase()
        XCTAssertEqual(phaseWhileReconnecting, .reconnecting)

        await gate.releaseReconnect()
        await eventually { await stream.currentPhase() == .open }
        XCTAssertEqual(supply.count, 2)
        await stream.finish()
    }

    func testStreamUnauthorizedStopsReconnecting() async {
        let socket = PreviewFakeSocket()
        let supply = PreviewSocketSupply([socket])
        let gate = PreviewSleepGate()
        let request = URLRequest(url: URL(string: "wss://core.test/api/computer/stream?taskId=t1")!)
        let stream = ComputerPreviewStream(
            requestProvider: { request },
            makeSocket: { supply.next($0) },
            sleep: { try await gate.sleep($0) },
            random: { 0 },
            now: { 1000 }
        )

        await stream.start()
        await eventually { await stream.currentPhase() == .open }
        socket.finish(code: ComputerPreviewStream.unauthorizedCode)
        await eventually { await stream.currentPhase() == .closed(code: ComputerPreviewStream.unauthorizedCode) }
        try? await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(supply.count, 1)
        let waits = await gate.reconnectWaits()
        XCTAssertTrue(waits.isEmpty)
        await stream.finish()
    }

    // MARK: - Task model compatibility & active computer task selection

    func testTaskModelCompatibilityWithMissingAndNullComputerDeviceId() throws {
        let legacyJSON = """
        {
          "sync": {"cursor": 1, "privacyEpoch": 0, "coreId": "c", "bootId": "b"},
          "bots": [{"id": "b1", "name": "工作助手"}],
          "approvals": [],
          "tasks": [
            {"id": "t-legacy", "bot_id": "b1", "status": "running", "origin": "owner", "created_at": 1000, "ended_at": null},
            {"id": "t-null", "bot_id": "b1", "status": "running", "origin": "owner", "computer_device_id": null, "created_at": 2000, "ended_at": null},
            {"id": "t-empty", "bot_id": "b1", "status": "running", "origin": "owner", "computer_device_id": "", "created_at": 3000, "ended_at": null}
          ],
          "conversations": [], "routines": [], "occurrences": [], "devices": [],
          "delegations": [], "onlineDevices": [], "connectors": [], "memories": [],
          "journal": [], "usage": [], "directory": []
        }
        """
        let state = try JSONDecoder().decode(WorkspaceState.self, from: Data(legacyJSON.utf8))
        XCTAssertEqual(state.tasks.count, 3)
        XCTAssertNil(state.tasks[0].computerDeviceId)
        XCTAssertNil(state.tasks[1].computerDeviceId)
        XCTAssertNil(state.tasks[2].computerDeviceId)
        XCTAssertNil(state.activeComputerTask(botID: "b1"))
    }

    func testActiveComputerTaskSelectionPicksMostRecentEligibleTaskAndResolvesDeviceName() throws {
        let json = """
        {
          "sync": {"cursor": 2, "privacyEpoch": 0, "coreId": "c", "bootId": "b"},
          "bots": [{"id": "b1", "name": "工作助手"}],
          "approvals": [],
          "tasks": [
            {"id": "t-ended", "bot_id": "b1", "status": "succeeded", "computer_device_id": "d1", "created_at": 5000, "ended_at": 5500},
            {"id": "t-cancelling", "bot_id": "b1", "status": "cancelling", "computer_device_id": "d1", "created_at": 4500, "ended_at": null},
            {"id": "t-old", "bot_id": "b1", "status": "running", "computer_device_id": "d1", "created_at": 2000, "ended_at": null},
            {"id": "t-new", "bot_id": "b1", "status": "awaiting_approval", "computer_device_id": "d2", "computer_device_name": "Fan 的 Mac mini", "created_at": 3000, "ended_at": null},
            {"id": "t-other-bot", "bot_id": "b2", "status": "queued", "computer_device_id": "d1", "created_at": 9000, "ended_at": null}
          ],
          "conversations": [], "routines": [], "occurrences": [],
          "devices": [
            {"id": "d1", "name": "MacBook Pro", "status": "bound"},
            {"id": "d2", "name": "Fan 的 Mac mini", "status": "bound"}
          ],
          "delegations": [], "onlineDevices": ["d1", "d2"], "connectors": [], "memories": [],
          "journal": [], "usage": [], "directory": []
        }
        """
        let state = try JSONDecoder().decode(WorkspaceState.self, from: Data(json.utf8))
        let picked = try XCTUnwrap(state.activeComputerTask(botID: "b1"))
        XCTAssertEqual(picked.id, "t-new")
        XCTAssertEqual(picked.computerDeviceId, "d2")
        XCTAssertEqual(picked.computerDeviceName, "Fan 的 Mac mini")
        XCTAssertNil(state.tasks[2].computerDeviceName)
        XCTAssertEqual(state.deviceName(for: "d2"), "Fan 的 Mac mini")
        XCTAssertNil(state.deviceName(for: "missing-device"))

        let otherBotTask = try XCTUnwrap(state.activeComputerTask(botID: "b2"))
        XCTAssertEqual(otherBotTask.id, "t-other-bot")
    }
}

private final class PreviewFakeSocket: CliSocket, @unchecked Sendable {
    private let lock = NSLock()
    private var sentMessages: [CliSocketMessage] = []
    private var queue: [Result<CliSocketMessage, Error>] = []
    private var waiter: CheckedContinuation<CliSocketMessage, Error>?
    private var dead = false
    private var code = 0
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

    func cancel() { finish(code: nil) }
    var closeCode: Int { lock.withLock { code } }

    private func deliver(_ result: Result<CliSocketMessage, Error>) {
        lock.lock()
        if let w = waiter { waiter = nil; lock.unlock(); w.resume(with: result) }
        else { queue.append(result); lock.unlock() }
    }

    func pushJSON(_ object: [String: Any]) {
        let data = try! JSONSerialization.data(withJSONObject: object)
        deliver(.success(.text(String(data: data, encoding: .utf8)!)))
    }

    func pushData(_ data: Data) {
        deliver(.success(.data(data)))
    }

    func finish(code: Int?) {
        lock.lock()
        if let code { self.code = code }
        let already = dead
        dead = true
        let w = waiter; waiter = nil
        lock.unlock()
        if !already, let w { w.resume(throwing: URLError(.networkConnectionLost)) }
    }

    func sentTypes() -> [String] {
        let msgs = lock.withLock { sentMessages }
        return msgs.compactMap { msg in
            guard case .text(let s) = msg,
                  let obj = (try? JSONSerialization.jsonObject(with: Data(s.utf8))) as? [String: Any] else { return nil }
            return obj["type"] as? String
        }
    }
}

private final class PreviewSocketSupply: @unchecked Sendable {
    private let lock = NSLock()
    private var pending: [PreviewFakeSocket]
    private(set) var made: [PreviewFakeSocket] = []
    init(_ sockets: [PreviewFakeSocket]) { pending = sockets }
    func next(_ request: URLRequest) -> PreviewFakeSocket {
        lock.withLock {
            let s = pending.isEmpty ? PreviewFakeSocket() : pending.removeFirst()
            made.append(s)
            return s
        }
    }
    var count: Int { lock.withLock { made.count } }
}

private actor PreviewSleepGate {
    private(set) var requested: [Double] = []
    private var reconnectTokens = 0
    private var pingTokens = 0

    func sleep(_ seconds: Double) async throws {
        requested.append(seconds)
        let isPing = seconds == ComputerPreviewStream.pingInterval
        while isPing ? pingTokens == 0 : reconnectTokens == 0 {
            try await Task.sleep(for: .milliseconds(2))
        }
        if isPing { pingTokens -= 1 } else { reconnectTokens -= 1 }
    }

    func releaseReconnect() { reconnectTokens += 1 }
    func releasePing() { pingTokens += 1 }
    func reconnectWaits() -> [Double] { requested.filter { $0 != ComputerPreviewStream.pingInterval } }
}

private actor PreviewEventLog {
    private(set) var events: [ComputerPreviewStream.Event] = []
    func add(_ event: ComputerPreviewStream.Event) { events.append(event) }
    var frames: [ComputerViewerFrame] {
        events.compactMap { if case .frame(let f) = $0 { return f } else { return nil } }
    }
}
