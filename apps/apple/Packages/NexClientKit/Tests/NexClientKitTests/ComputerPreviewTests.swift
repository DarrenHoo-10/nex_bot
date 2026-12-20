import XCTest
@testable import NexClientKit

final class ComputerPreviewTests: XCTestCase {

    /// Builds a minimal baseline JPEG (SOI + SOF0 + EOI) carrying `width` x `height`.
    private static func makeMinimalJPEG(width: Int, height: Int, trailingPadding: Int = 0) -> Data {
        var bytes: [UInt8] = [
            0xFF, 0xD8,
            0xFF, 0xC0,
            0x00, 0x0B,
            0x08,
            UInt8((height >> 8) & 0xFF), UInt8(height & 0xFF),
            UInt8((width >> 8) & 0xFF), UInt8(width & 0xFF),
            0x01,
            0x01, 0x11, 0x00,
        ]
        if trailingPadding > 0 {
            bytes.append(contentsOf: repeatElement(UInt8(0x00), count: trailingPadding))
        }
        bytes.append(contentsOf: [0xFF, 0xD9])
        return Data(bytes)
    }

    // MARK: - Binary frame header parsing

    func testViewerFrameEncodeDecodeRoundTripAndByteLayout() throws {
        let jpeg = Self.makeMinimalJPEG(width: 960, height: 600)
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
        var wrongKind = ComputerViewerFrame(seq: 1, width: 640, height: 420, capturedAt: 1000, jpeg: Self.makeMinimalJPEG(width: 640, height: 420)).encode()
        wrongKind[0] = 0x01
        XCTAssertNil(ComputerViewerFrame.decode(wrongKind))
        wrongKind[0] = 0x20
        XCTAssertNil(ComputerViewerFrame.decode(wrongKind))
        wrongKind[0] = 0xFF
        XCTAssertNil(ComputerViewerFrame.decode(wrongKind))
    }

    func testViewerFrameEnforcesMaxJpegBytesAndFiniteTimestamp() throws {
        // Exact 1.5 MB JPEG boundary is accepted
        let baseJpeg = Self.makeMinimalJPEG(width: 960, height: 600)
        let exactPayload = Self.makeMinimalJPEG(
            width: 960,
            height: 600,
            trailingPadding: ComputerPreviewProtocol.maxJpegBytes - baseJpeg.count
        )
        XCTAssertEqual(exactPayload.count, ComputerPreviewProtocol.maxJpegBytes)
        let exactEncoded = ComputerViewerFrame(seq: 11, width: 960, height: 600, capturedAt: 1234, jpeg: exactPayload).encode()
        let exactDecoded = try XCTUnwrap(ComputerViewerFrame.decode(exactEncoded))
        XCTAssertEqual(exactDecoded.seq, 11)
        XCTAssertEqual(exactDecoded.jpeg.count, ComputerPreviewProtocol.maxJpegBytes)

        // 1 byte over 1.5 MB is rejected before copying JPEG bytes
        let oversizedPayload = Self.makeMinimalJPEG(
            width: 960,
            height: 600,
            trailingPadding: ComputerPreviewProtocol.maxJpegBytes - baseJpeg.count + 1
        )
        let oversizedEncoded = ComputerViewerFrame(seq: 12, width: 960, height: 600, capturedAt: 1234, jpeg: oversizedPayload).encode()
        XCTAssertNil(ComputerViewerFrame.decode(oversizedEncoded))

        // Non-finite or negative capturedAt values are rejected; 0 is accepted
        let validJpeg = Self.makeMinimalJPEG(width: 640, height: 420)
        for badTs in [Double.nan, Double.infinity, -Double.infinity, -0.1, -1000] {
            let badEncoded = ComputerViewerFrame(seq: 13, width: 640, height: 420, capturedAt: badTs, jpeg: validJpeg).encode()
            XCTAssertNil(ComputerViewerFrame.decode(badEncoded))
        }
        let zeroTs = ComputerViewerFrame(seq: 14, width: 640, height: 420, capturedAt: 0, jpeg: validJpeg).encode()
        XCTAssertEqual(ComputerViewerFrame.decode(zeroTs)?.capturedAt, 0)
    }

    func testParseJpegDimensionsAndDecodeDimensionValidation() throws {
        // SOF0 and SOF2 after APP0, fill bytes, and standalone restart marker
        let complex = Data([
            0xFF, 0xD8,
            0xFF, 0xE0, 0x00, 0x04, 0xAA, 0xBB,
            0xFF, 0xFF, 0xD0,
            0xFF, 0xFF, 0xC2, 0x00, 0x0B, 0x08,
            0x02, 0x58, // height 600
            0x03, 0x20, // width 800
            0x01, 0x01, 0x11, 0x00,
            0xFF, 0xD9,
        ])
        let parsed = try XCTUnwrap(ComputerPreviewProtocol.parseJpegDimensions(complex))
        XCTAssertEqual(parsed.width, 800)
        XCTAssertEqual(parsed.height, 600)

        // Slice with non-zero startIndex parses identically
        let slice = (Data([0x00, 0x01, 0x02]) + complex).dropFirst(3)
        let sliceParsed = try XCTUnwrap(ComputerPreviewProtocol.parseJpegDimensions(slice))
        XCTAssertEqual(sliceParsed.width, 800)
        XCTAssertEqual(sliceParsed.height, 600)

        // Malformed JPEG headers rejected
        XCTAssertNil(ComputerPreviewProtocol.parseJpegDimensions(Data()))
        XCTAssertNil(ComputerPreviewProtocol.parseJpegDimensions(Data([0x00, 0x00, 0xFF, 0xC0])))
        XCTAssertNil(ComputerPreviewProtocol.parseJpegDimensions(Data([0xFF, 0xD8, 0xFF, 0xD9])))
        XCTAssertNil(ComputerPreviewProtocol.parseJpegDimensions(Data([0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x02])))
        XCTAssertNil(ComputerPreviewProtocol.parseJpegDimensions(Data([0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x06, 0x08, 0x01, 0x00, 0x01])))
        XCTAssertNil(ComputerPreviewProtocol.parseJpegDimensions(Self.makeMinimalJPEG(width: 0, height: 100)))
        XCTAssertNil(ComputerPreviewProtocol.parseJpegDimensions(Self.makeMinimalJPEG(width: 100, height: 0)))

        // Mismatch between header and JPEG SOF dimensions
        let mismatched = ComputerViewerFrame(
            seq: 1, width: 640, height: 420, capturedAt: 100,
            jpeg: Self.makeMinimalJPEG(width: 800, height: 600)
        ).encode()
        XCTAssertNil(ComputerViewerFrame.decode(mismatched))

        // Zero, edge > 4096, and pixel count > 4_194_304 rejected
        let invalidDims: [(UInt16, UInt16)] = [
            (0, 100), (100, 0),
            (4097, 1), (1, 4097),
            (2049, 2048), (4096, 1025),
        ]
        for (w, h) in invalidDims {
            let encoded = ComputerViewerFrame(
                seq: 2, width: w, height: h, capturedAt: 100,
                jpeg: Self.makeMinimalJPEG(width: Int(w), height: Int(h))
            ).encode()
            XCTAssertNil(ComputerViewerFrame.decode(encoded), "Expected rejection for \(w)x\(h)")
        }

        // Exact pixel boundaries accepted
        for (w, h) in [(UInt16(2048), UInt16(2048)), (UInt16(4096), UInt16(1024))] {
            let encoded = ComputerViewerFrame(
                seq: 3, width: w, height: h, capturedAt: 100,
                jpeg: Self.makeMinimalJPEG(width: Int(w), height: Int(h))
            ).encode()
            XCTAssertNotNil(ComputerViewerFrame.decode(encoded), "Expected acceptance for \(w)x\(h)")
        }
    }

    // MARK: - LatestFrameDecoder (no starvation, coalescing, instance isolation)

    func testLatestFrameDecoderDoesNotStarveWhenNewFramesArriveAndCoalescesMiddle() {
        let frame1Started = DispatchSemaphore(value: 0)
        let releaseFrame1 = DispatchSemaphore(value: 0)
        let allDelivered = XCTestExpectation(description: "frames 1 and 3 delivered")
        allDelivered.expectedFulfillmentCount = 2

        let recorder = PreviewDecoderRecorder()
        let decoder = LatestFrameDecoder<UInt32>(
            decode: { frame in
                recorder.recordDecoded(frame.seq)
                if frame.seq == 1 {
                    frame1Started.signal()
                    releaseFrame1.wait()
                }
                return frame.seq
            },
            onDecoded: { decoded in
                if recorder.commit(decoded) {
                    allDelivered.fulfill()
                }
            }
        )
        recorder.setDecoder(decoder)

        let f1 = ComputerViewerFrame(seq: 1, width: 640, height: 420, capturedAt: 100, jpeg: Data([0x01]))
        let f2 = ComputerViewerFrame(seq: 2, width: 640, height: 420, capturedAt: 200, jpeg: Data([0x02]))
        let f3 = ComputerViewerFrame(seq: 3, width: 640, height: 420, capturedAt: 300, jpeg: Data([0x03]))

        decoder.enqueue(f1, deviceID: "mac-a")
        XCTAssertEqual(frame1Started.wait(timeout: .now() + 2), .success)

        // While frame 1 is still decoding, frames 2 and 3 arrive: frame 2 must be coalesced away,
        // and frame 1 must STILL be delivered once decoded (no starvation!).
        decoder.enqueue(f2, deviceID: "mac-a")
        decoder.enqueue(f3, deviceID: "mac-a")
        releaseFrame1.signal()

        wait(for: [allDelivered], timeout: 3.0)
        XCTAssertEqual(recorder.decodedSeqs(), [1, 3])
        XCTAssertEqual(recorder.committedSeqs(), [1, 3])
        decoder.cancel()
    }

    func testLatestFrameDecoderRejectsOutOfOrderAndCrossInstanceCollisions() {
        let f1 = ComputerViewerFrame(seq: 1, width: 640, height: 420, capturedAt: 100, jpeg: Data([0x01]))
        let f2 = ComputerViewerFrame(seq: 2, width: 640, height: 420, capturedAt: 200, jpeg: Data([0x02]))

        let decoderA = LatestFrameDecoder<UInt32>(decode: { $0.seq }, onDecoded: { _ in })
        let decoderB = LatestFrameDecoder<UInt32>(decode: { $0.seq }, onDecoded: { _ in })

        let dA1 = LatestFrameDecoder<UInt32>.DecodedFrame(
            decoderID: decoderA.id,
            generation: 1,
            deviceID: "mac-a",
            frame: f1,
            image: 1
        )
        let dA3 = LatestFrameDecoder<UInt32>.DecodedFrame(
            decoderID: decoderA.id,
            generation: 3,
            deviceID: "mac-a",
            frame: f2,
            image: 2
        )

        // Cross-instance collision: decoderB has displayedGeneration == 0, yet must reject decoderA's generation 1.
        XCTAssertFalse(decoderB.commit(dA1))

        // Out-of-order main-thread delivery: committing gen 3 then late gen 1 must reject gen 1.
        XCTAssertTrue(decoderA.commit(dA3))
        XCTAssertFalse(decoderA.commit(dA1))

        // After cancel, even a higher generation from the same decoder is rejected.
        decoderA.cancel()
        let dA4 = LatestFrameDecoder<UInt32>.DecodedFrame(
            decoderID: decoderA.id,
            generation: 4,
            deviceID: "mac-a",
            frame: f2,
            image: 2
        )
        XCTAssertFalse(decoderA.commit(dA4))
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
        var authState = ComputerPreviewState(taskId: "t2", linkPhase: .connecting, stopError: "网络失败")
        authState.apply(linkPhase: .closed(code: ComputerPreviewStream.unauthorizedCode), now: 60)
        XCTAssertTrue(authState.isEnded)
        XCTAssertFalse(authState.shouldReconnect)
        XCTAssertEqual(authState.endReason, .sessionLost)
        XCTAssertNil(authState.stopError)
    }

    func testStateDeviceSwitchAndWaitingClearMediaAndRejectStaleInFlightFrames() {
        var state = ComputerPreviewState(taskId: "t1", deviceId: "mac-a", deviceName: "Mac A", linkPhase: .open)
        state.apply(.state(ComputerViewerStateMessage(
            taskId: "t1",
            status: .live,
            deviceId: "mac-a",
            deviceName: "Mac A",
            app: "Safari",
            title: "GitHub"
        )), now: 100)
        let frameA = ComputerViewerFrame(seq: 1, width: 640, height: 420, capturedAt: 1000, jpeg: Data([0xFF, 0xD8]))
        state.apply(frame: frameA, now: 101)
        state.apply(.step(ComputerViewerStep(
            callId: "c1",
            text: "点击",
            status: .done,
            at: 100,
            pointer: ComputerViewerPointer(x: 0.4, y: 0.5)
        )), now: 101)
        XCTAssertTrue(state.hasFrame)
        XCTAssertEqual(state.windowSubtitle, "Safari · GitHub")
        XCTAssertNotNil(state.pointerMark)

        // Switching to Mac B in waiting clears old frame metadata, subtitle, and pointerMark
        state.apply(.state(ComputerViewerStateMessage(
            taskId: "t1",
            status: .waiting,
            deviceId: "mac-b",
            deviceName: "Mac B"
        )), now: 105)
        XCTAssertEqual(state.viewerStatus, .waiting)
        XCTAssertEqual(state.deviceId, "mac-b")
        XCTAssertEqual(state.deviceName, "Mac B")
        XCTAssertNil(state.app)
        XCTAssertNil(state.title)
        XCTAssertNil(state.windowSubtitle)
        XCTAssertFalse(state.hasFrame)
        XCTAssertNil(state.lastFrameSeq)
        XCTAssertNil(state.pointerMark)

        // Late in-flight frame from Mac A must be rejected and MUST NOT flip waiting back to live
        XCTAssertFalse(state.canAcceptDecodedFrame(deviceID: "mac-a"))
        XCTAssertFalse(state.canAcceptDecodedFrame(deviceID: "mac-b"))
        state.apply(frame: frameA, now: 106)
        XCTAssertEqual(state.viewerStatus, .waiting)
        XCTAssertFalse(state.hasFrame)

        // Even once Mac B enters live, a stale decoded frame from Mac A is still rejected
        state.apply(.state(ComputerViewerStateMessage(
            taskId: "t1",
            status: .live,
            deviceId: "mac-b",
            deviceName: "Mac B",
            app: "Terminal",
            title: "zsh"
        )), now: 107)
        XCTAssertFalse(state.canAcceptDecodedFrame(deviceID: "mac-a"))
        XCTAssertTrue(state.canAcceptDecodedFrame(deviceID: "mac-b"))

        let frameB = ComputerViewerFrame(seq: 2, width: 800, height: 500, capturedAt: 2000, jpeg: Data([0xFF, 0xD8]))
        state.apply(frame: frameB, now: 108)
        XCTAssertTrue(state.hasFrame)
        XCTAssertEqual(state.lastFrameSeq, 2)

        // Re-entering waiting on the same device also clears window subtitle, frame metadata, and pointerMark
        state.apply(.step(ComputerViewerStep(
            callId: "c2",
            text: "点击",
            status: .done,
            at: 200,
            pointer: ComputerViewerPointer(x: 0.2, y: 0.3)
        )), now: 108.5)
        XCTAssertNotNil(state.pointerMark)
        state.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .waiting, deviceId: "mac-b")), now: 109)
        XCTAssertEqual(state.viewerStatus, .waiting)
        XCTAssertNil(state.app)
        XCTAssertNil(state.title)
        XCTAssertFalse(state.hasFrame)
        XCTAssertNil(state.pointerMark)

        // Direct device switch (mac-b -> mac-c live without deviceName) clears stale deviceName & frame metadata
        state.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .live, deviceId: "mac-b", deviceName: "Mac B", app: "Notes", title: "Draft")), now: 110)
        state.apply(frame: frameB, now: 111)
        state.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .live, deviceId: "mac-c", app: "Finder", title: "Home")), now: 112)
        XCTAssertEqual(state.deviceId, "mac-c")
        XCTAssertNil(state.deviceName)
        XCTAssertEqual(state.windowSubtitle, "Finder · Home")
        XCTAssertFalse(state.hasFrame)
    }

    func testBackgroundResumeHidesLiveUntilFirstStateOrFrameAndResetsActivityOnReconnect() {
        var state = ComputerPreviewState(taskId: "t1", deviceId: "mac-a", linkPhase: .connecting)
        // Initial connect before any server state: placeholder shows connecting, pill does not show reconnecting
        XCTAssertTrue(state.isInitialConnecting)
        XCTAssertFalse(state.showsReconnectingStatus)

        // First handshake failure enters reconnecting before any viewerStatus: placeholder stays connecting
        state.apply(linkPhase: .reconnecting, now: 95)
        XCTAssertTrue(state.isInitialConnecting)
        XCTAssertTrue(state.showsReconnectingStatus)

        // Connected and live
        state.apply(linkPhase: .open, now: 100)
        state.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .live, deviceId: "mac-a")), now: 100)
        XCTAssertFalse(state.isInitialConnecting)
        XCTAssertFalse(state.showsReconnectingStatus)

        // Background disconnect -> foreground reconnect (> 6s later)
        state.apply(linkPhase: .idle, now: 105)
        XCTAssertTrue(state.showsReconnectingStatus)
        state.apply(linkPhase: .connecting, now: 120)
        XCTAssertTrue(state.showsReconnectingStatus)

        // Socket opens: lastActivityAt resets immediately (no false delay), yet status stays reconnecting until fresh state/frame
        state.apply(linkPhase: .open, now: 121)
        XCTAssertEqual(state.lastActivityAt, 121)
        XCTAssertFalse(state.isDelayed(now: 121))
        XCTAssertFalse(state.isDelayed(now: 126.9))
        XCTAssertTrue(state.isDelayed(now: 127.0))
        XCTAssertTrue(state.showsReconnectingStatus)

        // First server state arrives -> exits reconnecting and refreshes lastActivityAt
        state.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .live, deviceId: "mac-a")), now: 122)
        XCTAssertFalse(state.showsReconnectingStatus)
        XCTAssertEqual(state.lastActivityAt, 122)
        XCTAssertFalse(state.isDelayed(now: 122))

        // Mid-session disconnect >= 6s -> reconnect resets lastActivityAt immediately on open
        state.apply(linkPhase: .reconnecting, now: 130)
        XCTAssertTrue(state.showsReconnectingStatus)
        state.apply(linkPhase: .open, now: 145)
        XCTAssertEqual(state.lastActivityAt, 145)
        XCTAssertFalse(state.isDelayed(now: 145))
        XCTAssertFalse(state.isDelayed(now: 150.9))
        XCTAssertTrue(state.isDelayed(now: 151.0))

        // First frame also clears awaitingResync
        let frame = ComputerViewerFrame(seq: 5, width: 640, height: 420, capturedAt: 5000, jpeg: Data([0xFF, 0xD8]))
        state.apply(frame: frame, now: 146)
        XCTAssertFalse(state.showsReconnectingStatus)
    }

    func testNonLivePointerStepsIgnoredStopErrorClearedAndLandscapeChromePinned() {
        let pointer = ComputerViewerPointer(x: 0.5, y: 0.5)
        let nonLiveStatuses: [ComputerViewerStatus?] = [nil, .waiting, .paused, .unsupported, .ended]
        for (idx, status) in nonLiveStatuses.enumerated() {
            var state = ComputerPreviewState(taskId: "t1", linkPhase: .open, viewerStatus: status)
            state.apply(.step(ComputerViewerStep(
                callId: "nl-\(idx)",
                text: "点击",
                status: .done,
                at: 100 + Double(idx),
                pointer: pointer
            )), now: 50)
            XCTAssertNil(state.pointerMark, "pointerMark must stay nil when viewerStatus is \(String(describing: status))")
        }

        // Landscape chrome pinning and stopError clearing on ended
        var state = ComputerPreviewState(taskId: "t1", linkPhase: .open, viewerStatus: .live)
        XCTAssertFalse(state.keepsChromePinned)
        state.isStopping = true
        XCTAssertTrue(state.keepsChromePinned)
        state.isStopping = false
        state.stopError = "请求失败，请重试"
        XCTAssertTrue(state.keepsChromePinned)

        state.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .ended, reason: "finished")), now: 90)
        XCTAssertNil(state.stopError)
        XCTAssertTrue(state.keepsChromePinned)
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

        // Push an invalid-kind binary frame (ignored) and an oversized (> 1.5 MB) frame (emits frameInvalid) followed by a valid frame
        let validFrame = ComputerViewerFrame(seq: 7, width: 640, height: 420, capturedAt: 2000, jpeg: Self.makeMinimalJPEG(width: 640, height: 420))
        let oversizedFrame = ComputerViewerFrame(
            seq: 8,
            width: 960,
            height: 600,
            capturedAt: 2001,
            jpeg: Data(repeating: 0xAA, count: ComputerPreviewProtocol.maxJpegBytes + 1)
        )
        socket.pushData(Data([0x99, 0x01, 0x02]))
        socket.pushData(oversizedFrame.encode())
        socket.pushData(validFrame.encode())
        await eventually { await log.frames.count == 1 }
        let receivedFrame = await log.frames.first
        XCTAssertEqual(receivedFrame, validFrame)
        let invalidCount = await log.frameInvalidCount
        XCTAssertEqual(invalidCount, 1)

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

    func testStreamSilenceTimeoutTriggersAt35SecondsWithInjectableMonotonicClock() async {
        let first = PreviewFakeSocket()
        let second = PreviewFakeSocket()
        let supply = PreviewSocketSupply([first, second])
        let clock = PreviewManualClock(1_000.0)
        let gate = PreviewSleepGate()
        let request = URLRequest(url: URL(string: "wss://core.test/api/computer/stream?taskId=t1")!)
        let stream = ComputerPreviewStream(
            requestProvider: { request },
            makeSocket: { supply.next($0) },
            shouldReconnect: { true },
            sleep: { try await gate.sleep($0) },
            random: { 0 },
            now: { clock.now() }
        )

        await stream.start()
        await eventually { await stream.currentPhase() == .open }
        await eventually { await gate.silenceWaits() == [ComputerPreviewStream.silenceLimit] }

        // Advance injectable clock by exactly 35s and release silence wait -> cancels socket #1 immediately (not 60s)
        clock.advance(by: ComputerPreviewStream.silenceLimit)
        await gate.releaseSilence()

        await eventually { await gate.reconnectWaits() == [0.5] }
        let phaseWhileReconnecting = await stream.currentPhase()
        XCTAssertEqual(phaseWhileReconnecting, .reconnecting)

        await gate.releaseReconnect()
        await eventually { await stream.currentPhase() == .open }
        XCTAssertEqual(supply.count, 2)
        await stream.finish()
    }

    func testStreamSilenceTimeoutResetsDeadlineOnInboundTraffic() async {
        let first = PreviewFakeSocket()
        let second = PreviewFakeSocket()
        let supply = PreviewSocketSupply([first, second])
        let clock = PreviewManualClock(1_000.0)
        let gate = PreviewSleepGate()
        let request = URLRequest(url: URL(string: "wss://core.test/api/computer/stream?taskId=t1")!)
        let stream = ComputerPreviewStream(
            requestProvider: { request },
            makeSocket: { supply.next($0) },
            shouldReconnect: { true },
            sleep: { try await gate.sleep($0) },
            random: { 0 },
            now: { clock.now() }
        )

        let log = PreviewEventLog()
        let consumer = Task { for await event in stream.events { await log.add(event) } }
        defer { consumer.cancel() }

        await stream.start()
        await eventually { await stream.currentPhase() == .open }
        await eventually { await gate.silenceWaits() == [35.0] }

        // Receive pong at t+20s -> resets lastRx so waking at t+35s sleeps the remaining 20s without dropping
        clock.advance(by: 20.0)
        first.pushJSON(["type": "pong"])
        await eventually { await log.pongCount == 1 }

        clock.advance(by: 15.0) // t = 1035.0 (only 15s since pong)
        await gate.releaseSilence()
        await eventually { await gate.silenceWaits() == [35.0, 20.0] }
        let stillOpen = await stream.currentPhase()
        XCTAssertEqual(stillOpen, .open)
        XCTAssertEqual(supply.count, 1)

        // Advance remaining 20s (t = 1055.0 = 35s after pong) -> triggers silence disconnect and reconnect
        clock.advance(by: 20.0)
        await gate.releaseSilence()
        await eventually { await gate.reconnectWaits() == [0.5] }
        await gate.releaseReconnect()
        await eventually { await stream.currentPhase() == .open }
        XCTAssertEqual(supply.count, 2)

        // Default monotonic clock sanity check
        let t1 = ComputerPreviewStream.monotonicNow()
        let t2 = ComputerPreviewStream.monotonicNow()
        XCTAssertTrue(t1.isFinite && t2.isFinite && t2 >= t1)

        await stream.finish()
    }

    func testLatestFrameDecoderInvokesOnDecodeFailedWhenNotCancelled() {
        let failures = PreviewFailureCounter()
        let firstFailed = XCTestExpectation(description: "first failure reported")
        let secondStarted = DispatchSemaphore(value: 0)
        let releaseSecond = DispatchSemaphore(value: 0)
        let secondDone = DispatchSemaphore(value: 0)

        let decoder = LatestFrameDecoder<UInt32>(
            decode: { frame in
                if frame.seq == 2 {
                    secondStarted.signal()
                    releaseSecond.wait()
                    secondDone.signal()
                }
                return nil
            },
            onDecoded: { _ in },
            onDecodeFailed: {
                let count = failures.increment()
                if count == 1 { firstFailed.fulfill() }
            }
        )

        let f1 = ComputerViewerFrame(seq: 1, width: 64, height: 64, capturedAt: 1, jpeg: Data([0x01]))
        let f2 = ComputerViewerFrame(seq: 2, width: 64, height: 64, capturedAt: 2, jpeg: Data([0x02]))
        decoder.enqueue(f1)
        wait(for: [firstFailed], timeout: 2.0)
        XCTAssertEqual(failures.value(), 1)

        // Cancel while frame 2 is decoding -> onDecodeFailed must not fire
        decoder.enqueue(f2)
        XCTAssertEqual(secondStarted.wait(timeout: .now() + 2), .success)
        decoder.cancel()
        releaseSecond.signal()
        XCTAssertEqual(secondDone.wait(timeout: .now() + 2), .success)
        Thread.sleep(forTimeInterval: 0.05)
        XCTAssertEqual(failures.value(), 1)
    }

    func testStreamCoalescesRapidFramesPreservesControlOrderAndDropsStaleFrameOnNonLiveState() async {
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

        var iterator = stream.events.makeAsyncIterator()
        await stream.start()
        await eventually { await stream.currentPhase() == .open }

        let first = await iterator.next()
        guard case .link(.connecting)? = first else { return XCTFail("Expected .connecting, got \(String(describing: first))") }
        let second = await iterator.next()
        guard case .link(.open)? = second else { return XCTFail("Expected .open, got \(String(describing: second))") }

        // Pause consuming while pushing 20 frames and a control message
        let jpeg = Self.makeMinimalJPEG(width: 320, height: 240)
        for seq in UInt32(1)...UInt32(20) {
            socket.pushData(ComputerViewerFrame(seq: seq, width: 320, height: 240, capturedAt: Double(seq), jpeg: jpeg).encode())
        }
        socket.pushJSON(["type": "pong"])
        await eventually { socket.isWaitingForReceive }

        let ctrl = await iterator.next()
        guard case .message(.pong)? = ctrl else { return XCTFail("Expected .pong before coalesced frame, got \(String(describing: ctrl))") }
        let latest = await iterator.next()
        guard case .frame(let frame)? = latest else { return XCTFail("Expected coalesced frame, got \(String(describing: latest))") }
        XCTAssertEqual(frame.seq, 20)

        // Queued frames before a non-live state are dropped
        for seq in UInt32(21)...UInt32(25) {
            socket.pushData(ComputerViewerFrame(seq: seq, width: 320, height: 240, capturedAt: Double(seq), jpeg: jpeg).encode())
        }
        socket.pushJSON(["type": "state", "taskId": "t1", "status": "paused", "reason": "window_hidden"])
        socket.pushJSON(["type": "pong"])
        await eventually { socket.isWaitingForReceive }

        let paused = await iterator.next()
        guard case .message(.state(let pausedState))? = paused, pausedState.status == .paused else {
            return XCTFail("Expected paused state, got \(String(describing: paused))")
        }
        let afterPaused = await iterator.next()
        guard case .message(.pong)? = afterPaused else {
            return XCTFail("Expected stale frame dropped before pong, got \(String(describing: afterPaused))")
        }

        // requestResync sends {"type":"resync"} on the open socket
        await stream.requestResync()
        XCTAssertEqual(socket.sentTypes(), ["resync"])

        await stream.finish()
    }

    func testStreamTryAgainCode1013ClearsFrameAndReconnectsWithoutEnding() async {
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

        let log = PreviewEventLog()
        let consumer = Task { for await event in stream.events { await log.add(event) } }
        defer { consumer.cancel() }

        await stream.start()
        await eventually { await stream.currentPhase() == .open }

        first.pushJSON(["type": "state", "taskId": "t1", "status": "live", "deviceId": "d1", "app": "Safari", "title": "Docs"])
        let frame = ComputerViewerFrame(seq: 1, width: 640, height: 420, capturedAt: 100, jpeg: Self.makeMinimalJPEG(width: 640, height: 420))
        first.pushData(frame.encode())
        await eventually { await log.frames.count == 1 }

        first.finish(code: ComputerPreviewStream.tryAgainCode)
        await eventually { await gate.reconnectWaits() == [0.5] }
        await eventually {
            let phases = await log.linkPhases
            return phases.contains(.closed(code: ComputerPreviewStream.tryAgainCode)) && phases.last == .reconnecting
        }

        let ended = await stream.hasEnded()
        XCTAssertFalse(ended)

        var reducer = ComputerPreviewState(taskId: "t1", deviceId: "d1", deviceName: "Win")
        for event in await log.events {
            switch event {
            case .link(let phase): reducer.apply(linkPhase: phase, now: 1000)
            case .message(let msg): reducer.apply(msg, now: 1000)
            case .frame(let f): reducer.apply(frame: f, now: 1000)
            case .frameInvalid: break
            }
        }
        XCTAssertFalse(reducer.isEnded)
        XCTAssertFalse(reducer.hasFrame)
        XCTAssertNil(reducer.app)
        XCTAssertNil(reducer.title)
        XCTAssertTrue(reducer.awaitingResync)
        XCTAssertTrue(reducer.shouldReconnect)

        await gate.releaseReconnect()
        await eventually { await stream.currentPhase() == .open }
        XCTAssertEqual(supply.count, 2)
        await stream.finish()
    }

    func testStateScrubsOnSessionLostAnd4401AndPrivacyPauseAndUnboundWaiting() {
        var base = ComputerPreviewState(
            taskId: "t1",
            deviceId: "d1",
            deviceName: "Work Mac",
            devicePlatform: "macos",
            linkPhase: .open
        )
        base.apply(.state(ComputerViewerStateMessage(
            taskId: "t1",
            status: .live,
            deviceId: "d1",
            deviceName: "Work Mac",
            devicePlatform: "macos",
            app: "Safari",
            title: "Secret"
        )), now: 100)
        base.apply(frame: ComputerViewerFrame(seq: 5, width: 640, height: 420, capturedAt: 500, jpeg: Data([0xFF, 0xD8])), now: 101)
        base.apply(.step(ComputerViewerStep(
            callId: "c1", text: "输入密码", status: .done, at: 500,
            pointer: ComputerViewerPointer(x: 0.5, y: 0.5)
        )), now: 102)
        base.isStopping = true
        base.stopAccepted = true
        base.stopError = "err"

        func assertScrubbed(_ state: ComputerPreviewState, file: StaticString = #filePath, line: UInt = #line) {
            XCTAssertEqual(state.viewerStatus, .ended, file: file, line: line)
            XCTAssertEqual(state.endReason, .sessionLost, file: file, line: line)
            XCTAssertTrue(state.isPrivacyProtected, file: file, line: line)
            XCTAssertNil(state.deviceId, file: file, line: line)
            XCTAssertNil(state.deviceName, file: file, line: line)
            XCTAssertNil(state.devicePlatform, file: file, line: line)
            XCTAssertNil(state.app, file: file, line: line)
            XCTAssertNil(state.title, file: file, line: line)
            XCTAssertTrue(state.steps.isEmpty, file: file, line: line)
            XCTAssertFalse(state.hasFrame, file: file, line: line)
            XCTAssertNil(state.lastFrameSeq, file: file, line: line)
            XCTAssertNil(state.pointerMark, file: file, line: line)
            XCTAssertNil(state.lastActivityAt, file: file, line: line)
            XCTAssertNil(state.lastCapturedAt, file: file, line: line)
            XCTAssertFalse(state.isStopping, file: file, line: line)
            XCTAssertFalse(state.stopAccepted, file: file, line: line)
            XCTAssertNil(state.stopError, file: file, line: line)
            XCTAssertFalse(state.awaitingResync, file: file, line: line)
        }

        var sessionLost = base
        sessionLost.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .ended, reason: "session_lost")), now: 110)
        assertScrubbed(sessionLost)

        var closed4401 = base
        closed4401.apply(linkPhase: .closed(code: ComputerPreviewStream.unauthorizedCode), now: 110)
        assertScrubbed(closed4401)

        // Already finished task is not overwritten by trailing 4401
        var finished = base
        finished.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .ended, reason: "finished")), now: 110)
        finished.apply(linkPhase: .closed(code: ComputerPreviewStream.unauthorizedCode), now: 111)
        XCTAssertEqual(finished.endReason, .finished)
        XCTAssertFalse(finished.isPrivacyProtected)
        XCTAssertFalse(finished.stopAccepted)

        // Privacy pauses clear frame and app/title and mark privacy-protected
        for reason in ["screen_locked", "permission"] {
            var paused = base
            paused.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .paused, reason: reason)), now: 110)
            XCTAssertTrue(paused.isPrivacyProtected)
            XCTAssertFalse(paused.hasFrame)
            XCTAssertNil(paused.app)
            XCTAssertNil(paused.title)
            XCTAssertNil(paused.pointerMark)
        }

        // Non-privacy pause preserves frame
        var hidden = base
        hidden.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .paused, reason: "window_hidden")), now: 110)
        XCTAssertFalse(hidden.isPrivacyProtected)
        XCTAssertTrue(hidden.hasFrame)

        // Unbound waiting clears device identity and media
        var waiting = base
        waiting.apply(.state(ComputerViewerStateMessage(taskId: "t1", status: .waiting)), now: 110)
        XCTAssertEqual(waiting.viewerStatus, .waiting)
        XCTAssertNil(waiting.deviceId)
        XCTAssertNil(waiting.deviceName)
        XCTAssertNil(waiting.devicePlatform)
        XCTAssertNil(waiting.app)
        XCTAssertNil(waiting.title)
        XCTAssertFalse(waiting.hasFrame)
        XCTAssertNil(waiting.lastActivityAt)
    }

    func testDevicePlatformNormalizationDecodingAndPlaceholderCopy() throws {
        XCTAssertEqual(WorkspaceState.normalizeComputerDevicePlatform("windows"), "windows")
        XCTAssertEqual(WorkspaceState.normalizeComputerDevicePlatform("  MacOS \n"), "macos")
        XCTAssertEqual(WorkspaceState.normalizeComputerDevicePlatform("LINUX"), "linux")
        XCTAssertNil(WorkspaceState.normalizeComputerDevicePlatform("ios"))
        XCTAssertNil(WorkspaceState.normalizeComputerDevicePlatform(""))
        XCTAssertNil(WorkspaceState.normalizeComputerDevicePlatform(nil))

        let winMsg = try XCTUnwrap(ComputerViewerMessage.parse(Data(
            #"{"type":"state","taskId":"t1","status":"live","deviceId":"d1","devicePlatform":" Windows "}"#.utf8
        )))
        guard case .state(let winState) = winMsg else { return XCTFail("Expected state") }
        XCTAssertEqual(winState.devicePlatform, "windows")

        let unknownMsg = try XCTUnwrap(ComputerViewerMessage.parse(Data(
            #"{"type":"state","taskId":"t1","status":"live","deviceId":"d1","devicePlatform":"freebsd"}"#.utf8
        )))
        guard case .state(let unknownState) = unknownMsg else { return XCTFail("Expected state") }
        XCTAssertNil(unknownState.devicePlatform)

        let workspaceJSON = """
        {
          "sync": {"cursor": 1, "privacyEpoch": 0, "coreId": "c", "bootId": "b"},
          "bots": [{"id": "b1", "name": "助手"}],
          "approvals": [],
          "tasks": [
            {"id": "t1", "bot_id": "b1", "status": "running", "computer_device_id": "d1", "computer_device_platform": "Windows", "created_at": 1000, "ended_at": null}
          ],
          "conversations": [], "routines": [], "occurrences": [],
          "devices": [
            {"id": "d1", "name": "Office PC", "status": "bound", "platform": "WINDOWS"},
            {"id": "d2", "name": "Dev Box", "status": "bound", "platform": "linux"},
            {"id": "d3", "name": "Phone", "status": "bound", "platform": "android"}
          ],
          "delegations": [], "onlineDevices": ["d1"], "connectors": [], "memories": [],
          "journal": [], "usage": [], "directory": []
        }
        """
        let workspace = try JSONDecoder().decode(WorkspaceState.self, from: Data(workspaceJSON.utf8))
        XCTAssertEqual(workspace.tasks.first?.computerDevicePlatform, "windows")
        XCTAssertEqual(workspace.devices.first?.platform, "WINDOWS")
        XCTAssertEqual(workspace.devicePlatform(for: "d1"), "windows")
        XCTAssertEqual(workspace.devicePlatform(for: "d2"), "linux")
        XCTAssertNil(workspace.devicePlatform(for: "d3"))
        XCTAssertNil(workspace.devicePlatform(for: "missing"))

        // Only macos mentions Mac Screen Recording settings path
        let macPerm = ComputerPreviewState.placeholderCopy(for: .permission, platform: "macos")
        XCTAssertEqual(macPerm.title, "Mac 未开启录屏权限")
        XCTAssertTrue(macPerm.detail?.contains("录屏与系统录音") == true)

        for other in ["windows", "linux", nil] as [String?] {
            let perm = ComputerPreviewState.placeholderCopy(for: .permission, platform: other)
            XCTAssertFalse(perm.title.contains("Mac"))
            XCTAssertFalse(perm.detail?.contains("录屏与系统录音") == true)
            XCTAssertFalse(perm.detail?.contains("Mac") == true)
        }
        XCTAssertEqual(ComputerPreviewState.placeholderCopy(for: .screenLocked, platform: "macos").title, "Mac 已锁屏")
        XCTAssertEqual(ComputerPreviewState.placeholderCopy(for: .screenLocked, platform: "windows").title, "Windows 已锁屏")
        XCTAssertEqual(ComputerPreviewState.placeholderCopy(for: .screenLocked, platform: "linux").title, "Linux 已锁屏")
        XCTAssertEqual(ComputerPreviewState.placeholderCopy(for: .screenLocked, platform: nil).title, "设备已锁屏")

        XCTAssertEqual(ComputerPreviewState.unsupportedCopy(platform: "macos").detail, "请把 Mac 上的 NexBot 更新到最新版本。")
        XCTAssertEqual(ComputerPreviewState.unsupportedCopy(platform: "windows").detail, "请把 Windows 上的 NexBot 更新到最新版本。")
        XCTAssertEqual(ComputerPreviewState.unsupportedCopy(platform: "linux").detail, "仍可查看操作步骤。")
        XCTAssertEqual(ComputerPreviewState.unsupportedCopy(platform: nil).detail, "仍可查看操作步骤。")
    }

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

    func testActiveComputerTaskIncludesAllOriginsAndMatchesTieBreaking() throws {
        let json = """
        {
          "sync": {"cursor": 3, "privacyEpoch": 0, "coreId": "c", "bootId": "b"},
          "bots": [{"id": "b1", "name": "工作助手"}],
          "approvals": [],
          "tasks": [
            {"id": "t-no-date", "bot_id": "b1", "status": "running", "origin": "job", "computer_device_id": "d1", "ended_at": null},
            {"id": "t-routine", "bot_id": "b1", "status": "running", "origin": "routine", "computer_device_id": "d1", "created_at": 1000, "ended_at": null},
            {"id": "t-delegated-first", "bot_id": "b1", "status": "running", "origin": "delegation", "computer_device_id": "d2", "created_at": 4000, "ended_at": null},
            {"id": "t-owner-tie", "bot_id": "b1", "status": "running", "origin": "owner", "computer_device_id": "d1", "created_at": 4000, "ended_at": null}
          ],
          "conversations": [], "routines": [], "occurrences": [],
          "devices": [], "delegations": [], "onlineDevices": [], "connectors": [],
          "memories": [], "journal": [], "usage": [], "directory": []
        }
        """
        let state = try JSONDecoder().decode(WorkspaceState.self, from: Data(json.utf8))
        let picked = try XCTUnwrap(state.activeComputerTask(botID: "b1"))
        // Non-owner task with newest created_at is eligible, and ties keep the first occurrence in tasks[]
        XCTAssertEqual(picked.id, "t-delegated-first")
        XCTAssertEqual(picked.origin, "delegation")
    }

    // MARK: - BoundedPreviewChannel (hard cap 512, overflow, single waiter)

    func testBoundedPreviewChannelCapsMixedAndStateFloodsAndPreservesPrivacyAndTerminal() async {
        let cap = BoundedPreviewChannel.maxControlEvents
        XCTAssertEqual(cap, 512)

        // Mixed flood (> 600 events): ticks evicted first, privacy pause and ended survive.
        let mixed = BoundedPreviewChannel()
        for i in 0..<250 {
            XCTAssertFalse(mixed.pushControl(.message(.tick(capturedAt: Double(i)))))
            XCTAssertLessThanOrEqual(mixed.controlCount, cap)
        }
        for i in 0..<200 {
            XCTAssertFalse(mixed.pushControl(.message(.step(ComputerViewerStep(callId: "s\(i)", text: "步骤", status: .done, at: Double(i))))))
            XCTAssertLessThanOrEqual(mixed.controlCount, cap)
        }
        for i in 0..<150 {
            XCTAssertFalse(mixed.pushControl(.message(.state(ComputerViewerStateMessage(taskId: "t1", status: .live, title: "L\(i)")))))
            XCTAssertLessThanOrEqual(mixed.controlCount, cap)
        }
        let privacyState = ComputerViewerStateMessage(taskId: "t1", status: .paused, reason: ComputerPreviewPauseReason.screenLocked.rawValue)
        let endedState = ComputerViewerStateMessage(taskId: "t1", status: .ended, reason: ComputerViewerEndReason.finished.rawValue)
        XCTAssertFalse(mixed.pushControl(.message(.state(privacyState))))
        XCTAssertFalse(mixed.pushControl(.message(.state(endedState))))
        XCTAssertEqual(mixed.controlCount, cap)
        mixed.finish()

        var mixedDrained: [ComputerPreviewStream.Event] = []
        while let event = await mixed.next() {
            mixedDrained.append(event)
        }
        XCTAssertEqual(mixedDrained.count, cap)
        let remainingTicks = mixedDrained.filter {
            if case .message(.tick) = $0 { return true }
            return false
        }.count
        let remainingSteps = mixedDrained.filter {
            if case .message(.step) = $0 { return true }
            return false
        }.count
        XCTAssertEqual(remainingTicks, 160)
        XCTAssertEqual(remainingSteps, 200)
        XCTAssertTrue(mixedDrained.contains {
            if case .message(.state(let s)) = $0 { return s == privacyState }
            return false
        })
        XCTAssertTrue(mixedDrained.contains {
            if case .message(.state(let s)) = $0 { return s == endedState }
            return false
        })

        // Replaceable non-high-priority state flood (> 600): coalesces oldest states without overflow.
        let stateFlood = BoundedPreviewChannel()
        for i in 0..<600 {
            XCTAssertFalse(stateFlood.pushControl(.message(.state(ComputerViewerStateMessage(taskId: "t1", status: .live, title: "\(i)")))))
            XCTAssertLessThanOrEqual(stateFlood.controlCount, cap)
        }
        XCTAssertEqual(stateFlood.controlCount, cap)
        // Non-protected events arriving while full of protected events are dropped without evicting states.
        XCTAssertFalse(stateFlood.pushControl(.message(.tick(capturedAt: 999))))
        XCTAssertFalse(stateFlood.pushControl(.message(.pong)))
        XCTAssertFalse(stateFlood.pushControl(.frameInvalid))
        XCTAssertEqual(stateFlood.controlCount, cap)
        stateFlood.finish()

        var liveTitles: [String] = []
        while let event = await stateFlood.next() {
            if case .message(.state(let s)) = event, let title = s.title {
                liveTitles.append(title)
            }
        }
        XCTAssertEqual(liveTitles.count, cap)
        XCTAssertEqual(liveTitles.first, "88")
        XCTAssertEqual(liveTitles.last, "599")

        // Duplicate-category privacy-pause flood (600 alternating): coalesces duplicates, keeping latest per category.
        let privacyFlood = BoundedPreviewChannel()
        for i in 0..<600 {
            let reason: ComputerPreviewPauseReason = (i % 2 == 0) ? .screenLocked : .permission
            XCTAssertFalse(privacyFlood.pushControl(.message(.state(
                ComputerViewerStateMessage(taskId: "t1", status: .paused, reason: reason.rawValue, title: "\(i)")
            ))))
            XCTAssertLessThanOrEqual(privacyFlood.controlCount, cap)
        }
        privacyFlood.finish()
        var privacyTitles: [String] = []
        while let event = await privacyFlood.next() {
            if case .message(.state(let s)) = event, let title = s.title {
                privacyTitles.append(title)
            }
        }
        XCTAssertEqual(privacyTitles.count, cap)
        XCTAssertTrue(privacyTitles.contains("598"))
        XCTAssertTrue(privacyTitles.contains("599"))

        // Uncompressible flood: returns true, clears latestFrame, stays <= 512, keeps ended/4401/privacy and emits 1011.
        let uncompressible = BoundedPreviewChannel()
        XCTAssertFalse(uncompressible.pushControl(.message(.state(endedState))))
        XCTAssertFalse(uncompressible.pushControl(.link(.closed(code: ComputerPreviewStream.unauthorizedCode))))
        XCTAssertFalse(uncompressible.pushControl(.message(.state(privacyState))))
        for _ in 0..<(cap - 3) {
            XCTAssertFalse(uncompressible.pushControl(.link(.closed(code: ComputerPreviewStream.tryAgainCode))))
        }
        let staged = ComputerViewerFrame(seq: 1, width: 64, height: 64, capturedAt: 1, jpeg: Self.makeMinimalJPEG(width: 64, height: 64))
        uncompressible.pushFrame(staged)
        XCTAssertTrue(uncompressible.hasPendingFrame)

        for i in 0..<100 {
            XCTAssertTrue(uncompressible.pushControl(.message(.state(ComputerViewerStateMessage(taskId: "t1", status: .live, title: "X\(i)")))))
            XCTAssertEqual(uncompressible.controlCount, cap)
            XCTAssertFalse(uncompressible.hasPendingFrame)
        }
        uncompressible.finish()

        var overflowDrained: [ComputerPreviewStream.Event] = []
        while let event = await uncompressible.next() {
            overflowDrained.append(event)
        }
        XCTAssertEqual(overflowDrained.count, cap)
        XCTAssertTrue(overflowDrained.contains {
            if case .message(.state(let s)) = $0 { return s == endedState }
            return false
        })
        XCTAssertTrue(overflowDrained.contains {
            if case .link(.closed(let code)) = $0 { return code == ComputerPreviewStream.unauthorizedCode }
            return false
        })
        XCTAssertTrue(overflowDrained.contains {
            if case .message(.state(let s)) = $0 { return s == privacyState }
            return false
        })
        let overflowMarkerCount = overflowDrained.filter {
            if case .link(.closed(let code)) = $0 { return code == ComputerPreviewStream.overflowCode }
            return false
        }.count
        let tryAgainCount = overflowDrained.filter {
            if case .link(.closed(let code)) = $0 { return code == ComputerPreviewStream.tryAgainCode }
            return false
        }.count
        XCTAssertEqual(overflowMarkerCount, 1)
        XCTAssertEqual(tryAgainCount, cap - 4)

        // Overflow close code clears media and awaits resync without ending the session.
        var reducer = ComputerPreviewState(taskId: "t1", deviceId: "d1", app: "Safari", title: "Docs", linkPhase: .open, viewerStatus: .live, hasFrame: true)
        reducer.apply(linkPhase: .closed(code: ComputerPreviewStream.overflowCode), now: 10)
        XCTAssertFalse(reducer.isEnded)
        XCTAssertTrue(reducer.shouldReconnect)
        XCTAssertFalse(reducer.hasFrame)
        XCTAssertNil(reducer.app)
        XCTAssertNil(reducer.title)
        XCTAssertTrue(reducer.awaitingResync)
    }

    func testBoundedPreviewChannelOverflowTriggersStreamReconnectAndClearsFrame() async {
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

        var iterator = stream.events.makeAsyncIterator()
        await stream.start()
        await eventually { await stream.currentPhase() == .open }
        _ = await iterator.next() // .connecting
        _ = await iterator.next() // .open

        let cap = BoundedPreviewChannel.maxControlEvents
        for _ in 0..<cap {
            XCTAssertFalse(stream.channel.pushControl(.link(.closed(code: ComputerPreviewStream.tryAgainCode))))
        }
        let frame = ComputerViewerFrame(seq: 1, width: 64, height: 64, capturedAt: 1, jpeg: Self.makeMinimalJPEG(width: 64, height: 64))
        stream.channel.pushFrame(frame)
        XCTAssertTrue(stream.channel.hasPendingFrame)

        first.pushJSON(["type": "state", "taskId": "t1", "status": "live", "title": "Overflow"])
        await eventually { await gate.reconnectWaits() == [0.5] }
        let phase = await stream.currentPhase()
        XCTAssertEqual(phase, .reconnecting)
        XCTAssertFalse(stream.channel.hasPendingFrame)
        XCTAssertEqual(stream.channel.controlCount, cap)

        var drained: [ComputerPreviewStream.Event] = []
        for _ in 0..<cap {
            if let event = await iterator.next() {
                drained.append(event)
            }
        }
        XCTAssertEqual(drained.count, cap)
        XCTAssertTrue(drained.contains {
            if case .link(.closed(let code)) = $0 { return code == ComputerPreviewStream.overflowCode }
            return false
        })

        await gate.releaseReconnect()
        await eventually { await stream.currentPhase() == .open }
        XCTAssertEqual(supply.count, 2)
        await stream.finish()
    }

    func testBoundedPreviewChannelRejectsConcurrentSecondWaiterAndCancelsCleanly() async {
        let channel = BoundedPreviewChannel()
        let first = Task { await channel.next() }
        await eventually { channel.hasWaiter }

        // Second concurrent waiter gets nil immediately without overwriting or leaking the first waiter.
        let second = await channel.next()
        XCTAssertNil(second)
        XCTAssertTrue(channel.hasWaiter)

        channel.pushControl(.message(.pong))
        let firstEvent = await first.value
        guard case .message(.pong)? = firstEvent else {
            return XCTFail("Expected .pong for first waiter, got \(String(describing: firstEvent))")
        }
        XCTAssertFalse(channel.hasWaiter)
        XCTAssertEqual(channel.cancelledTokenCount, 0)

        // Cancelling a waiting consumer resolves cleanly with nil and leaves no stale cancelled token.
        let third = Task { await channel.next() }
        await eventually { channel.hasWaiter }
        third.cancel()
        let thirdEvent = await third.value
        XCTAssertNil(thirdEvent)
        XCTAssertFalse(channel.hasWaiter)
        XCTAssertEqual(channel.cancelledTokenCount, 0)

        // A pre-cancelled task returns nil immediately without leaking tokens.
        let fourth = Task { () -> ComputerPreviewStream.Event? in
            withUnsafeCurrentTask { $0?.cancel() }
            return await channel.next()
        }
        let fourthEvent = await fourth.value
        XCTAssertNil(fourthEvent)
        XCTAssertEqual(channel.cancelledTokenCount, 0)

        // Channel stays healthy for subsequent events and closes cleanly on finish().
        channel.pushControl(.frameInvalid)
        let fifth = await channel.next()
        guard case .frameInvalid? = fifth else {
            return XCTFail("Expected .frameInvalid, got \(String(describing: fifth))")
        }
        channel.finish()
        let afterFinish = await channel.next()
        XCTAssertNil(afterFinish)
    }

    // MARK: - Stop coordinator & resync backoff

    @MainActor
    func testStopCoordinatorDeduplicatesAndSurvivesCallerCancellation() async {
        let coordinator = ComputerPreviewStopCoordinator()
        let probe = PreviewStopProbe()

        let first = coordinator.enqueue(taskID: "t1") {
            probe.incrementInvocations()
            try await withCheckedThrowingContinuation { (c: CheckedContinuation<Void, Error>) in
                probe.setContinuation(c)
            }
            probe.recordCancelled(Task.isCancelled)
        }
        XCTAssertTrue(coordinator.isInFlight(taskID: "t1"))

        let second = coordinator.enqueue(taskID: "t1") {
            probe.incrementInvocations()
        }
        XCTAssertEqual(first, second)
        XCTAssertEqual(coordinator.inFlightTask(for: "t1"), first)

        await eventually { probe.hasContinuation }
        XCTAssertEqual(probe.invocations, 1)

        // Cancelling a viewer-side observer task must not cancel the underlying stop HTTP task.
        let observer = Task { _ = await first.value }
        observer.cancel()
        XCTAssertFalse(first.isCancelled)
        XCTAssertTrue(coordinator.isInFlight(taskID: "t1"))

        probe.resume(.success(()))
        if case .failure(let error) = await first.value {
            XCTFail("Expected stop success, got \(error)")
        }
        _ = await observer.value
        XCTAssertFalse(probe.sawCancellation)
        XCTAssertFalse(coordinator.isInFlight(taskID: "t1"))
        XCTAssertNil(coordinator.inFlightTask(for: "t1"))

        // After failure, the task is removed from the registry so a retry launches again.
        let failed = coordinator.enqueue(taskID: "t2") {
            probe.incrementInvocations()
            throw URLError(.cannotConnectToHost)
        }
        if case .success = await failed.value {
            XCTFail("Expected stop failure")
        }
        XCTAssertFalse(coordinator.isInFlight(taskID: "t2"))

        let retry = coordinator.enqueue(taskID: "t2") {
            probe.incrementInvocations()
        }
        if case .failure(let error) = await retry.value {
            XCTFail("Expected retry success, got \(error)")
        }
        XCTAssertEqual(probe.invocations, 3)
    }

    func testResyncBackoffLeadingTrailingBoundedAndReset() {
        XCTAssertEqual(
            [0, 1, 2, 3, 4, 100].map(ComputerPreviewResyncBackoff.cooldown(forFailureCount:)),
            [2.0, 2.0, 4.0, 8.0, 8.0, 8.0]
        )

        var backoff = ComputerPreviewResyncBackoff()
        XCTAssertEqual(backoff.decodeFailureCount, 0)
        XCTAssertNil(backoff.lastResyncAt)
        XCTAssertFalse(backoff.resyncPending)

        // Leading resync sends immediately on first failure.
        XCTAssertEqual(backoff.recordFailure(now: 100.0), .sendNow)
        XCTAssertEqual(backoff.decodeFailureCount, 1)
        XCTAssertEqual(backoff.lastResyncAt, 100.0)
        XCTAssertEqual(backoff.currentCooldown, 2.0)

        // Failures during cooldown schedule a single trailing resync for the remaining delay.
        XCTAssertEqual(backoff.recordFailure(now: 100.5), .scheduleAfter(1.5))
        XCTAssertTrue(backoff.resyncPending)
        XCTAssertEqual(backoff.recordFailure(now: 101.0), .alreadyScheduled)

        XCTAssertTrue(backoff.consumePendingResync(now: 102.0))
        XCTAssertFalse(backoff.resyncPending)
        XCTAssertEqual(backoff.decodeFailureCount, 2)
        XCTAssertEqual(backoff.lastResyncAt, 102.0)
        XCTAssertEqual(backoff.currentCooldown, 4.0)

        // Backoff doubles to 4 s, then 8 s, and stays capped at 8 s.
        XCTAssertEqual(backoff.recordFailure(now: 102.5), .scheduleAfter(3.5))
        XCTAssertTrue(backoff.consumePendingResync(now: 106.0))
        XCTAssertEqual(backoff.currentCooldown, 8.0)

        XCTAssertEqual(backoff.recordFailure(now: 106.5), .scheduleAfter(7.5))
        XCTAssertTrue(backoff.consumePendingResync(now: 114.0))
        XCTAssertEqual(backoff.currentCooldown, 8.0)

        XCTAssertEqual(backoff.recordFailure(now: 114.0), .scheduleAfter(8.0))

        // Valid frame resets failure count and clears pending trailing resync while preserving lastResyncAt.
        backoff.reset()
        XCTAssertEqual(backoff.decodeFailureCount, 0)
        XCTAssertFalse(backoff.resyncPending)
        XCTAssertEqual(backoff.currentCooldown, 2.0)
        XCTAssertFalse(backoff.consumePendingResync(now: 114.5))

        // Within 2 s after reset waits for the remaining 2 s window; once >= 2 s elapsed, sends immediately.
        XCTAssertEqual(backoff.recordFailure(now: 115.0), .scheduleAfter(1.0))
        backoff.reset()
        XCTAssertEqual(backoff.recordFailure(now: 116.0), .sendNow)
        XCTAssertEqual(backoff.decodeFailureCount, 1)
        XCTAssertEqual(backoff.currentCooldown, 2.0)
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
    var isWaitingForReceive: Bool { lock.withLock { waiter != nil && queue.isEmpty } }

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

private final class PreviewManualClock: @unchecked Sendable {
    private let lock = NSLock()
    private var current: Double
    init(_ initial: Double) { current = initial }
    func now() -> Double { lock.withLock { current } }
    func advance(by delta: Double) { lock.withLock { current += delta } }
}

private actor PreviewSleepGate {
    private enum Kind { case ping, silence, reconnect }
    private var requested: [(Kind, Double)] = []
    private var reconnectTokens = 0
    private var pingTokens = 0
    private var silenceTokens = 0

    func sleep(_ seconds: Double) async throws {
        let kind: Kind = if seconds == ComputerPreviewStream.pingInterval {
            .ping
        } else if seconds <= 5.0 {
            .reconnect
        } else {
            .silence
        }
        requested.append((kind, seconds))
        while true {
            switch kind {
            case .ping:
                if pingTokens > 0 { pingTokens -= 1; return }
            case .silence:
                if silenceTokens > 0 { silenceTokens -= 1; return }
            case .reconnect:
                if reconnectTokens > 0 { reconnectTokens -= 1; return }
            }
            try await Task.sleep(for: .milliseconds(2))
        }
    }

    func releaseReconnect() { reconnectTokens += 1 }
    func releasePing() { pingTokens += 1 }
    func releaseSilence() { silenceTokens += 1 }
    func reconnectWaits() -> [Double] { requested.compactMap { $0.0 == .reconnect ? $0.1 : nil } }
    func silenceWaits() -> [Double] { requested.compactMap { $0.0 == .silence ? $0.1 : nil } }
}

private final class PreviewDecoderRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var decoder: LatestFrameDecoder<UInt32>?
    private var decoded: [UInt32] = []
    private var committed: [UInt32] = []

    func setDecoder(_ d: LatestFrameDecoder<UInt32>) { lock.withLock { decoder = d } }
    func recordDecoded(_ seq: UInt32) { lock.withLock { decoded.append(seq) } }
    func commit(_ frame: LatestFrameDecoder<UInt32>.DecodedFrame) -> Bool {
        let active = lock.withLock { decoder }
        guard let active, active.commit(frame) else { return false }
        lock.withLock { committed.append(frame.image) }
        return true
    }
    func decodedSeqs() -> [UInt32] { lock.withLock { decoded } }
    func committedSeqs() -> [UInt32] { lock.withLock { committed } }
}

private actor PreviewEventLog {
    private(set) var events: [ComputerPreviewStream.Event] = []
    func add(_ event: ComputerPreviewStream.Event) { events.append(event) }
    var frames: [ComputerViewerFrame] {
        events.compactMap { if case .frame(let f) = $0 { return f } else { return nil } }
    }
    var pongCount: Int {
        events.reduce(0) { acc, ev in
            if case .message(.pong) = ev { return acc + 1 }
            return acc
        }
    }
    var frameInvalidCount: Int {
        events.reduce(0) { acc, ev in
            if case .frameInvalid = ev { return acc + 1 }
            return acc
        }
    }
    var linkPhases: [ComputerPreviewLinkPhase] {
        events.compactMap { if case .link(let p) = $0 { return p } else { return nil } }
    }
}

private final class PreviewFailureCounter: @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0
    @discardableResult
    func increment() -> Int { lock.withLock { count += 1; return count } }
    func value() -> Int { lock.withLock { count } }
}

private final class PreviewStopProbe: @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0
    private var continuation: CheckedContinuation<Void, Error>?
    private var cancelled = false

    func incrementInvocations() { lock.withLock { count += 1 } }
    var invocations: Int { lock.withLock { count } }
    func setContinuation(_ c: CheckedContinuation<Void, Error>) { lock.withLock { continuation = c } }
    var hasContinuation: Bool { lock.withLock { continuation != nil } }
    func recordCancelled(_ value: Bool) { lock.withLock { cancelled = value } }
    var sawCancellation: Bool { lock.withLock { cancelled } }
    func resume(_ result: Result<Void, Error>) {
        let c: CheckedContinuation<Void, Error>? = lock.withLock {
            let current = continuation
            continuation = nil
            return current
        }
        c?.resume(with: result)
    }
}
