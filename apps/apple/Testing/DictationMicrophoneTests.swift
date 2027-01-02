import AVFoundation
import NexClientKit
import XCTest
@testable import NexRenderFixture

final class DictationMicrophoneTests: XCTestCase {
    func testMissingInputRejectsEvenWhenOutputLooksValid() throws {
        let fallback = try XCTUnwrap(AVAudioFormat(standardFormatWithSampleRate: 44_100, channels: 2))
        var outputReads = 0
        func readOutput() -> AVAudioFormat {
            outputReads += 1
            return fallback
        }
        let inputs: [(Double, AVAudioChannelCount)] = [
            (0, 0), (0, 2), (44_100, 0), (-1, 2), (.nan, 2), (.infinity, 2),
        ]
        for (rate, channels) in inputs {
            XCTAssertThrowsError(try DictationMicrophone.checkedTapFormat(
                inputRate: rate, inputChannels: channels, output: readOutput()
            )) { error in
                XCTAssertEqual(error as? DictationMicrophone.StartError, .noInput)
            }
        }
        XCTAssertEqual(outputReads, 0)
    }

    func testHardwareOverridesStaleOutputAndMatchingOutputIsReused() throws {
        let output = try XCTUnwrap(AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 1))
        let stale = try XCTUnwrap(AVAudioFormat(standardFormatWithSampleRate: 44_100, channels: 2))
        for rate in [16_000.0, 44_100, 48_000] {
            let tap = try DictationMicrophone.checkedTapFormat(inputRate: rate, inputChannels: 1, output: stale)
            XCTAssertEqual(tap.sampleRate, rate)
            XCTAssertEqual(tap.channelCount, 1)
            XCTAssertEqual(tap.commonFormat, .pcmFormatFloat32)
            XCTAssertFalse(tap.isInterleaved)
        }
        let layout = try XCTUnwrap(AVAudioChannelLayout(layoutTag: kAudioChannelLayoutTag_Quadraphonic))
        let quad = try DictationMicrophone.checkedTapFormat(
            inputRate: 48_000, inputChannels: 4, inputLayout: layout, output: output
        )
        XCTAssertEqual(quad.channelLayout?.layoutTag, layout.layoutTag)
        XCTAssertThrowsError(try DictationMicrophone.checkedTapFormat(
            inputRate: 48_000, inputChannels: 4, output: output
        ))
        let accepted = try DictationMicrophone.checkedTapFormat(
            inputRate: 48_000, inputChannels: 1, output: output
        )
        XCTAssertTrue(accepted === output)
    }

    #if os(macOS)
    @MainActor
    func testAudioQueueCanRestartAfterRepeatedUnavailableInput() async {
        let mic = DictationMicrophone(makeEngine: { throw DictationMicrophone.StartError.noInput })
        for _ in 0..<3 {
            do {
                _ = try await mic.start { _ in XCTFail("An unavailable device cannot emit levels") }
                XCTFail("Missing input should fail before installing a tap")
            } catch {
                XCTAssertEqual(error as? DictationMicrophone.StartError, .noInput)
            }
            mic.stop()
        }
    }
    #endif

    @MainActor
    func testSyntheticPCMReachesMonoEncoderForOneTwoAndFourChannels() async throws {
        for channels: AVAudioChannelCount in [1, 2, 4] {
            let layout = try XCTUnwrap(AVAudioChannelLayout(layoutTag: kAudioChannelLayoutTag_Quadraphonic))
            let input = try XCTUnwrap(channels == 4
                ? AVAudioFormat(standardFormatWithSampleRate: 48_000, channelLayout: layout)
                : AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: channels))
            let pcm = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: input, frameCapacity: 2048))
            pcm.frameLength = pcm.frameCapacity
            let samples = try XCTUnwrap(pcm.floatChannelData)
            for channel in 0..<Int(channels) {
                for i in 0..<Int(pcm.frameLength) {
                    // Signal only on the last channel so a first-channel shortcut fails.
                    samples[channel][i] = channel == Int(channels) - 1 ? 0.25 : 0
                }
            }
            let (stream, sink) = AsyncThrowingStream<Data, Error>.makeStream()
            let encoder = try XCTUnwrap(DictationTapEncoder(input: input, sink: sink, level: { _ in }))
            encoder.encode(pcm)
            sink.finish()
            var result = Data()
            for try await chunk in stream { result.append(chunk) }
            XCTAssertTrue(result.contains { $0 != 0 })
            XCTAssertEqual(result.count % MemoryLayout<Int16>.size, 0)
            XCTAssertEqual(encoder.output.channelCount, 1)
            XCTAssertEqual(encoder.output.sampleRate, DictationProtocol.sampleRate)
        }
    }

    func testPhoneShowsOnlyLocalStartupErrors() {
        for error: DictationMicrophone.StartError in [.noInput, .permissionDenied, .cannotStart] {
            XCTAssertEqual(DictationMicrophone.StartError.phoneMessage(error.rawValue), error.rawValue)
        }
        XCTAssertEqual(DictationMicrophone.StartError.phoneMessage("remote error"), "语音识别失败")
    }

    @MainActor
    func testFailureRestoresDraftAndAllowsRetryWithoutPermissionPrompt() async throws {
        let mic = CaptureStub()
        let controller = DictationController(mic: mic)
        let client = CoreClient(origin: try CoreOrigin("https://dictation.example.test"))
        XCTAssertNil(client.dictationRequest())
        var draft = "原有文字"
        for mode: DictationController.InputMode in [.tap, .hold, .tap] {
            let error: String = await withCheckedContinuation { result in
                controller.begin(client: client, existingDraft: draft, mode: mode,
                                 readDraft: { draft }, writeDraft: { draft = $0 },
                                 onComplete: { _, _ in XCTFail("No audio was captured") },
                                 onError: { result.resume(returning: $0) })
            }
            XCTAssertEqual(error, DictationMicrophone.StartError.noInput.rawValue)
            XCTAssertEqual(controller.phase, .idle)
            XCTAssertFalse(controller.micReady)
            XCTAssertEqual(draft, "原有文字")
        }
        XCTAssertEqual(mic.stops, 3)
    }

    @MainActor
    func testCancelledStartupCannotStopItsReplacement() async throws {
        let mic = CaptureStub()
        let controller = DictationController(mic: mic)
        let client = CoreClient(origin: try CoreOrigin("https://dictation.example.test"))
        let error: String = await withCheckedContinuation { result in
            mic.beforeSuccess = {
                controller.cancel()
                controller.begin(client: client, existingDraft: "", mode: .hold,
                                 onComplete: { _, _ in XCTFail() }, onError: { result.resume(returning: $0) })
            }
            controller.begin(client: client, existingDraft: "", mode: .tap,
                             onComplete: { _, _ in XCTFail() }, onError: { _ in XCTFail() })
        }
        XCTAssertEqual(error, DictationMicrophone.StartError.noInput.rawValue)
        XCTAssertEqual(mic.stops, 2) // The cancel and the new failure, never the stale success.
        XCTAssertFalse(controller.isActive)
    }
}

@MainActor
private final class CaptureStub: DictationCapture {
    let permission: AVAuthorizationStatus = .authorized
    var beforeSuccess: (() -> Void)?
    var stops = 0

    func requestPermission() async -> Bool {
        XCTFail("A fixture must never prompt")
        return false
    }

    func start(level: @escaping @Sendable (Double) -> Void) async throws -> AsyncThrowingStream<Data, Error> {
        guard let action = beforeSuccess else { throw DictationMicrophone.StartError.noInput }
        beforeSuccess = nil
        action()
        return AsyncThrowingStream { $0.finish() }
    }

    func stop() { stops += 1 }
}
