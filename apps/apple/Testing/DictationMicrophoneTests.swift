import AVFoundation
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

    func testRejectsMismatchedOutputAndAcceptsRetryWithMatchingFormat() throws {
        let output = try XCTUnwrap(AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 1))
        XCTAssertThrowsError(try DictationMicrophone.checkedTapFormat(
            inputRate: 44_100, inputChannels: 1, output: output
        ))
        XCTAssertThrowsError(try DictationMicrophone.checkedTapFormat(
            inputRate: 48_000, inputChannels: 2, output: output
        ))
        let accepted = try DictationMicrophone.checkedTapFormat(
            inputRate: 48_000, inputChannels: 1, output: output
        )
        XCTAssertTrue(accepted === output)
    }
}
